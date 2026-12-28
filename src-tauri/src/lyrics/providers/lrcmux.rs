use crate::lyrics::work;
use async_trait::async_trait;
use reqwest::{header::HeaderMap, Client, StatusCode, Url};
use serde::Deserialize;

use super::isolated::*;
use crate::error::{AppError, AppResult};
use crate::lyrics::{
    matching::build_fingerprint,
    models::{LyricLine, LyricWord, SyncLevel, TrackMetadataInput, UnifiedLyrics},
    provider::{
        ClassifiedLookup, CommercialStatus, FailureKind, LyricsProvider, LyricsProviderConfig,
        LyricsProviderMeta, ProviderFailure, TrackQuery,
    },
};

const NAME: &str = "lrcmux";
const ORIGIN: &str = "https://api.lrcmux.dev";

pub(super) struct Lrcmux {
    http: Client,
    origin: Url,
}

impl Lrcmux {
    fn new() -> AppResult<Self> {
        Ok(Self {
            http: client(concat!("Noctane/", env!("CARGO_PKG_VERSION")))?,
            origin: Url::parse(ORIGIN).expect("fixed Lrcmux origin"),
        })
    }

    pub(super) fn for_loopback(base: &str) -> Self {
        Self {
            origin: loopback(base),
            ..Self::new().unwrap()
        }
    }

    async fn get(&self, query: &TrackQuery) -> Result<UnifiedLyrics, ProviderFailure> {
        let track = &query.fingerprint;
        let mut params = vec![
            ("format", "json".to_owned()),
            ("level", "word".to_owned()),
            ("strict", "false".to_owned()),
        ];
        if let Some(isrc) = query_isrc(NAME, track).map_err(ProviderFailure::invalid_response)? {
            params.push(("isrc", isrc));
        } else {
            let artist = nonempty(track.artist_normalized.as_deref())
                .ok_or_else(|| invalid("an ISRC or artist and title are required"))?;
            let title = nonempty(Some(&track.title_normalized))
                .ok_or_else(|| invalid("an ISRC or artist and title are required"))?;
            params.extend([("artist", artist.to_owned()), ("title", title.to_owned())]);
            if let Some(album) = nonempty(track.album_normalized.as_deref()) {
                params.push(("album", album.to_owned()));
            }
            if let Some(duration) = track.duration_ms {
                params.push(("duration", (duration / 1_000).to_string()));
            }
        }
        let response = self
            .http
            .get(self.origin.join("/get").expect("fixed Lrcmux path"))
            .query(&params)
            .send()
            .await
            .map_err(|error| network(NAME, error))?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => {
                return Err(inconclusive("HTTP 404: gateway lookup inconclusive"))
            }
            _ => return Err(status_error(NAME, &response)),
        }
        let headers = response.headers().clone();
        let bytes = body(NAME, response).await?;
        let query = TrackQuery {
            fingerprint: query.fingerprint.clone(),
        };
        work::decode(move || {
            let reply: Reply = json(NAME, &bytes)?;
            reply.normalize(&query, &headers)
        })
        .await
    }
}

#[async_trait]
impl LyricsProvider for Lrcmux {
    fn meta(&self) -> LyricsProviderMeta {
        LyricsProviderMeta {
            id: NAME,
            name: "Lrcmux",
            max_sync_level: SyncLevel::Word,
            commercial_status: CommercialStatus::Unknown,
            requires_key: false,
            legal_note: Some(
                "Commercial permission for lyrics from upstream sources is unverified.",
            ),
        }
    }

    fn is_usable(&self, config: &LyricsProviderConfig) -> bool {
        config.enabled && self.config_problem(config).is_none()
    }

    fn config_problem(&self, _config: &LyricsProviderConfig) -> Option<String> {
        None
    }

    async fn lookup(
        &self,
        client: &Client,
        query: &TrackQuery,
    ) -> AppResult<Option<UnifiedLyrics>> {
        self.lookup_classified(client, query)
            .await
            .map_err(|failure| failure.error)
    }

    async fn lookup_classified(&self, _client: &Client, query: &TrackQuery) -> ClassifiedLookup {
        tokio::time::timeout(TIMEOUT, self.get(query))
            .await
            .map_err(|_| {
                ProviderFailure::new(
                    FailureKind::Timeout,
                    AppError::Network(format!("{NAME}: lookup timed out")),
                )
            })?
            .map(Some)
    }
}

fn invalid(message: &str) -> ProviderFailure {
    ProviderFailure::invalid_response(AppError::Provider(format!("{NAME}: {message}")))
}

fn inconclusive(message: &str) -> ProviderFailure {
    ProviderFailure::new(
        FailureKind::Inconclusive,
        AppError::Provider(format!("{NAME}: {message}")),
    )
}

#[derive(Deserialize)]
struct Reply {
    track: Track,
    meta: Meta,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    lines: Option<Vec<Line>>,
}

#[derive(Deserialize)]
struct Track {
    isrc: String,
    title: String,
    artist: String,
    album: String,
    duration: u64,
}

#[derive(Deserialize)]
struct Meta {
    level: Level,
    #[serde(default)]
    instrumental: bool,
    source: Option<Source>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    None,
    Line,
    Word,
}

impl Level {
    fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Line => "line",
            Self::Word => "word",
        }
    }
}

#[derive(Deserialize)]
struct Source {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct Line {
    text: String,
    start: Option<u64>,
    end: Option<u64>,
    words: Option<Vec<Word>>,
}

#[derive(Deserialize)]
struct Word {
    text: String,
    start: u64,
    end: u64,
}

impl Reply {
    fn normalize(
        self,
        query: &TrackQuery,
        headers: &HeaderMap,
    ) -> Result<UnifiedLyrics, ProviderFailure> {
        let isrc =
            canonical_isrc(&self.track.isrc).ok_or_else(|| invalid("invalid recording ISRC"))?;
        let candidate = build_fingerprint(&TrackMetadataInput {
            isrc: Some(isrc.clone()),
            title: self.track.title,
            artist: Some(self.track.artist),
            album: Some(self.track.album),
            duration_ms: Some(
                self.track
                    .duration
                    .checked_mul(1_000)
                    .ok_or_else(|| invalid("recording duration overflow"))?,
            ),
            version: None,
        });
        if candidate.title_normalized.is_empty()
            || nonempty(candidate.artist_normalized.as_deref()).is_none()
        {
            return Err(invalid("incomplete recording metadata"));
        }
        // The gateway copies its catalog track into the response after selecting the lyrics.
        let confidence = confidence(&query.fingerprint, &candidate, false)
            .ok_or_else(|| invalid("recording metadata conflicts with the request"))?;
        let attribution = self.meta.attribution(headers)?;
        let (sync_level, plain, lines) = normalize_lines(
            self.meta.level,
            self.meta.instrumental,
            self.lines.unwrap_or_default(),
        )?;

        Ok(UnifiedLyrics {
            fingerprint: query.fingerprint.clone(),
            provider: NAME.to_owned(),
            provider_track_id: Some(isrc),
            sync_level,
            match_confidence: confidence,
            matching_method: matching_method(confidence).to_owned(),
            plain,
            lines,
            instrumental: self.meta.instrumental,
            language: None,
            attribution: Some(attribution),
            fetched_at: chrono::Utc::now().timestamp(),
            ttl_seconds: None,
        })
    }
}

impl Meta {
    fn attribution(&self, headers: &HeaderMap) -> Result<String, ProviderFailure> {
        let header = |name| {
            headers
                .get(name)
                .map(|value| {
                    value
                        .to_str()
                        .ok()
                        .and_then(|value| nonempty(Some(value)))
                        .ok_or_else(|| invalid("invalid provenance header"))
                })
                .transpose()
        };
        if header("x-sync-level")?.is_some_and(|level| level != self.level.as_str()) {
            return Err(invalid("X-Sync-Level conflicts with the JSON body"));
        }
        let source_id = header("x-source")?;
        if let Some(source) = &self.source {
            if source.id.trim().is_empty()
                || source.name.trim().is_empty()
                || source_id.is_some_and(|id| id != source.id)
            {
                return Err(invalid("invalid or conflicting source attribution"));
            }
            return Ok(format!("{NAME} · {} ({})", source.name, source.id));
        }
        Ok(source_id.map_or_else(|| NAME.to_owned(), |id| format!("{NAME} · {id}")))
    }
}

fn normalize_lines(
    level: Level,
    instrumental: bool,
    wire_lines: Vec<Line>,
) -> Result<(SyncLevel, Option<String>, Vec<LyricLine>), ProviderFailure> {
    let has_text = wire_lines.iter().any(|line| !line.text.trim().is_empty());
    let has_data = wire_lines.iter().any(|line| {
        !line.text.trim().is_empty()
            || line.start.is_some()
            || line.end.is_some()
            || line.words.as_ref().is_some_and(|words| !words.is_empty())
    });
    if instrumental {
        if has_data || !matches!(level, Level::None) {
            return Err(invalid("instrumental payload contains lyrics or timing"));
        }
        return Ok((SyncLevel::None, None, Vec::new()));
    }
    if !has_text {
        return Err(inconclusive(
            "empty non-instrumental payload is inconclusive",
        ));
    }

    let plain = wire_lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut lines = Vec::new();
    for line in wire_lines {
        if work::stopped() {
            return Err(work::timeout());
        }
        let words = line.words.unwrap_or_default();
        match (line.start, line.end, &level) {
            (None, None, Level::None) if words.is_empty() => continue,
            (None, None, _) if words.is_empty() && line.text.trim().is_empty() => continue,
            (Some(start), end, Level::Line | Level::Word) if end.is_none_or(|end| end >= start) => {
                if matches!(level, Level::Line) && !words.is_empty() {
                    return Err(invalid("line-level payload contains word timing"));
                }
                let words = words
                    .into_iter()
                    .map(|word| {
                        if word.start < start
                            || word.end < word.start
                            || end.is_some_and(|end| word.end > end)
                        {
                            return Err(invalid("invalid word interval"));
                        }
                        Ok(LyricWord {
                            id: String::new(),
                            text: word.text,
                            start_ms: word.start,
                            end_ms: word.end,
                            syllables: Vec::new(),
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                lines.push(LyricLine {
                    id: String::new(),
                    text: line.text,
                    start_ms: start,
                    end_ms: end,
                    words,
                });
            }
            _ => return Err(invalid("invalid line interval or sync level")),
        }
    }
    let sync = match level {
        Level::None => SyncLevel::None,
        Level::Line => SyncLevel::Line,
        Level::Word
            if lines
                .iter()
                .any(|line| line.words.iter().any(|word| !word.text.trim().is_empty())) =>
        {
            SyncLevel::Word
        }
        Level::Word => return Err(invalid("word-level payload has no timed words")),
    };
    order_lines(&mut lines);
    Ok((sync, Some(plain), lines))
}

#[test]
fn metadata_and_fixed_origin() {
    let provider = Lrcmux::new().unwrap();
    let config = LyricsProviderConfig {
        enabled: false,
        api_key: None,
        base_url: "https://example.invalid".to_owned(),
        timeout_seconds: 900,
    };
    assert_eq!(provider.origin.as_str(), "https://api.lrcmux.dev/");
    assert_eq!(provider.meta().commercial_status, CommercialStatus::Unknown);
    assert_eq!(provider.meta().max_sync_level, SyncLevel::Word);
    assert!(!provider.meta().requires_key);
    assert!(!provider.is_usable(&config));
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::{Matcher, Server};
    use serde_json::{json, Value};
    use tokio::io::AsyncWriteExt;

    fn query(isrc: Option<&str>) -> TrackQuery {
        TrackQuery {
            fingerprint: build_fingerprint(&TrackMetadataInput {
                isrc: isrc.map(str::to_owned),
                title: "Test Track".to_owned(),
                artist: Some("Test Artist".to_owned()),
                album: Some("Test Album".to_owned()),
                duration_ms: Some(200_123),
                version: None,
            }),
        }
    }

    fn reply(level: &str, lines: Value) -> Value {
        json!({
            "track": {"isrc":"ZZABC2300001","title":"Test Track","artist":"Test Artist",
                      "album":"Test Album","duration":200,"cover":{"source":"https://unused.invalid/"}},
            "meta": {"level":level},
            "lines":lines
        })
    }

    fn request(server: &mut Server, identity: &str) -> mockito::Mock {
        let options = "format=json&level=word&strict=false";
        server
            .mock("GET", "/get")
            .match_query(format!("{options}&{identity}").as_str())
            .match_header("user-agent", concat!("Noctane/", env!("CARGO_PKG_VERSION")))
            .match_header("authorization", Matcher::Missing)
            .match_header("x-client-id", Matcher::Missing)
    }

    #[tokio::test]
    async fn get_isrc_preserves_word_timing_and_source() {
        let mut server = Server::new_async().await;
        let mut value = reply(
            "word",
            json!([
                {"text":"Later", "start":2600,"end":3600,"words":[{"text":"Later","start":2650,"end":3350}]},
                {"text":""},
                {"text":"Zero & one", "start":0,"end":3000,"words":[
                    {"text":"one","start":820,"end":1000},{"text":"Zero & ","start":0,"end":910}
                ]}
            ]),
        );
        value["meta"]["source"] =
            json!({"id":"fixture","name":"Fixture Source","url":"https://unused.invalid"});
        let get = request(&mut server, "isrc=ZZABC2300001")
            .with_status(200)
            .with_header("x-source", "fixture")
            .with_header("x-sync-level", "word")
            .with_body(value.to_string())
            .create_async()
            .await;

        let result = Lrcmux::for_loopback(&server.url())
            .lookup(&Client::new(), &query(Some("zz-abc-23-00001")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.provider_track_id.as_deref(), Some("ZZABC2300001"));
        assert_eq!(
            result.match_confidence,
            crate::lyrics::models::MatchConfidence::TitleArtistDuration
        );
        assert_eq!(result.sync_level, SyncLevel::Word);
        assert_eq!(
            result.attribution.as_deref(),
            Some("lrcmux · Fixture Source (fixture)")
        );
        assert_eq!(result.lines[0].start_ms, 0);
        assert_eq!(result.lines[0].end_ms, Some(3000));
        assert_eq!(
            result.lines[0]
                .words
                .iter()
                .map(|word| (word.text.as_str(), word.start_ms, word.end_ms))
                .collect::<Vec<_>>(),
            [("Zero & ", 0, 910), ("one", 820, 1000)]
        );
        assert_eq!(result.lines[1].start_ms, 2600);
        assert_eq!(result.plain.as_deref(), Some("Later\n\nZero & one"));
        assert!(!result.instrumental);
        get.assert_async().await;
    }

    #[tokio::test]
    async fn get_metadata_accepts_line_plain_and_explicit_instrumental() {
        let mut server = Server::new_async().await;
        let api = Lrcmux::for_loopback(&server.url());
        let client = Client::new();
        let identity = "artist=test+artist&title=test+track&album=test+album&duration=200";
        let line = reply(
            "line",
            json!([{"text":"First","start":0}, {"text":""}, {"text":"Last","start":900,"end":1000,"words":null}]),
        );
        let plain = reply(
            "none",
            json!([{"text":"First"}, {"text":""}, {"text":"Last"}]),
        );
        let mut instrumental = reply("none", Value::Null);
        instrumental["meta"]["instrumental"] = json!(true);

        for (value, level, instrumental) in [
            (line, SyncLevel::Line, false),
            (plain, SyncLevel::None, false),
            (instrumental, SyncLevel::None, true),
        ] {
            let mock = request(&mut server, identity)
                .with_status(200)
                .with_header("x-source", "fixture")
                .with_body(value.to_string())
                .create_async()
                .await;
            let resolved = api.lookup(&client, &query(None)).await.unwrap().unwrap();
            assert_eq!(resolved.sync_level, level);
            assert_eq!(resolved.instrumental, instrumental);
            assert_eq!(resolved.attribution.as_deref(), Some("lrcmux · fixture"));
            if level == SyncLevel::Line {
                assert_eq!(resolved.lines.len(), 2);
                assert_eq!(resolved.lines[0].end_ms, None);
                assert_eq!(resolved.lines[1].end_ms, Some(1000));
            } else {
                assert!(resolved.lines.is_empty());
            }
            assert_eq!(
                resolved.plain.as_deref(),
                (!instrumental).then_some("First\n\nLast")
            );
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn get_rejects_malformed_empty_conflicting_and_invalid_timing() {
        let mut server = Server::new_async().await;
        let api = Lrcmux::for_loopback(&server.url());
        let client = Client::new();
        let mut missing = reply("none", Value::Null);
        missing.as_object_mut().unwrap().remove("lines");
        let mut conflicting = reply("none", json!([{"text":"Wrong track"}]));
        conflicting["track"]["isrc"] = json!("ZZABC2300002");
        let mut artist = reply("none", json!([{"text":"Wrong artist"}]));
        artist["track"]["artist"] = json!("Another Artist");
        let mut album = reply("none", json!([{"text":"Wrong album"}]));
        album["track"]["album"] = json!("Another Album");
        let mut implausible = reply("none", json!([{"text":"Wrong duration"}]));
        implausible["track"]["duration"] = json!(204);
        let mut overflow = reply("none", json!([{"text":"Impossible duration"}]));
        overflow["track"]["duration"] = json!(u64::MAX);
        let mut contradictory = reply("none", json!([{"text":"Has vocals"}]));
        contradictory["meta"]["instrumental"] = json!(true);
        let mut source = reply("none", json!([{"text":"Has vocals"}]));
        source["meta"]["source"] = json!({"id":"not_fixture","name":"Another Source"});

        let bodies = [
            "{".to_owned(), String::new(), missing.to_string(), conflicting.to_string(),
            artist.to_string(), album.to_string(), implausible.to_string(), overflow.to_string(),
            contradictory.to_string(), source.to_string(),
            reply("none", Value::Null).to_string(),
            reply("line", json!([])).to_string(),
            reply("line", json!([{"text":"Bad","start":-1}])).to_string(),
            reply("line", json!([{"text":"Bad","start":88,"end":8}])).to_string(),
            reply("line", json!([{"text":"Bad","end":8}])).to_string(),
            reply("word", json!([{"text":"Bad","start":0,"end":8,"words":[{"text":"Bad","start":1,"end":9}]}])).to_string(),
            reply("word", json!([{"text":"Bad","start":0,"words":[{"text":"Bad","start":1}]}])).to_string(),
        ];
        for body in bodies {
            let mock = request(&mut server, "isrc=ZZABC2300001")
                .with_status(200)
                .with_header("x-source", "fixture")
                .with_body(&body)
                .create_async()
                .await;
            assert!(
                matches!(
                    api.lookup(&client, &query(Some("ZZABC2300001"))).await,
                    Err(AppError::Provider(_))
                ),
                "{body}"
            );
            mock.assert_async().await;
        }
        let mock = request(&mut server, "isrc=ZZABC2300001")
            .with_status(200)
            .with_header("x-sync-level", "line")
            .with_body(reply("none", json!([{"text":"Text"}])).to_string())
            .create_async()
            .await;
        assert!(
            matches!(api.lookup(&client, &query(Some("ZZABC2300001"))).await, Err(AppError::Provider(message)) if message.contains("X-Sync-Level"))
        );
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn get_statuses_are_single_attempt_and_404_is_inconclusive() {
        use crate::lyrics::provider::RetryAfter;
        use std::time::{Duration, UNIX_EPOCH};

        let mut server = Server::new_async().await;
        let api = Lrcmux::for_loopback(&server.url());
        let client = Client::new();
        for (status, retry) in [
            (404, None),
            (400, None),
            (429, None),
            (429, Some("29")),
            (429, Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            (503, None),
            (504, None),
        ] {
            let mut mock = request(&mut server, "isrc=ZZABC2300001").with_status(status);
            if let Some(retry) = retry {
                mock = mock.with_header("Retry-After", retry);
            }
            let mock = mock.create_async().await;
            let error = api
                .lookup_classified(&client, &query(Some("ZZABC2300001")))
                .await
                .unwrap_err();
            assert_attribution(&error, "None");
            match status {
                404 => assert_eq!(error.kind, FailureKind::Inconclusive),
                400 => assert_eq!(error.kind, FailureKind::InvalidResponse),
                429 => {
                    let retry_after = retry.map(|value| match value {
                        "29" => RetryAfter::Delay(Duration::from_secs(29)),
                        _ => RetryAfter::Date(UNIX_EPOCH + Duration::from_secs(1_445_412_480)),
                    });
                    assert_eq!(error.kind, FailureKind::RateLimited { retry_after });
                }
                _ => assert_eq!(
                    error.kind,
                    FailureKind::Server {
                        status: status as u16
                    }
                ),
            }
            match status {
                404 => assert!(
                    matches!(error.error, AppError::Provider(message) if message.contains("inconclusive"))
                ),
                400 => assert!(matches!(error.error, AppError::Provider(_))),
                _ => assert!(matches!(error.error, AppError::Network(message)
                    if message.contains(&status.to_string()) && retry.is_none_or(|value| message.contains(value)))),
            }
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn url_like_metadata_is_escaped_and_redirects_are_blocked() {
        let mut server = Server::new_async().await;
        let mut other = Server::new_async().await;
        let target = other
            .mock("GET", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let api = Lrcmux::for_loopback(&server.url());
        let client = Client::new();
        let mut track = query(None);
        let title = format!("{}/unexpected?isrc=ZZABC2300002&extra=yes", other.url());
        track.fingerprint.title_normalized = title.clone();
        let get = server
            .mock("GET", "/get")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("title".to_owned(), title.clone()),
                Matcher::UrlEncoded("artist".to_owned(), "test artist".to_owned()),
            ]))
            .with_status(307)
            .with_header("location", &title)
            .create_async()
            .await;
        assert!(
            matches!(api.lookup(&client, &track).await, Err(AppError::Provider(message)) if message.contains("307"))
        );
        track.fingerprint.isrc = Some(title);
        assert!(
            matches!(api.lookup(&client, &track).await, Err(AppError::Provider(message)) if message.contains("invalid requested ISRC"))
        );
        get.assert_async().await;
        target.assert_async().await;
    }

    #[tokio::test]
    async fn get_transport_drop_and_streaming_body_limit() {
        use super::super::isolated::read_request;
        let client = Client::new();
        for oversized in [false, true] {
            let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let api = Lrcmux::for_loopback(&format!("http://{}", server.local_addr().unwrap()));
            let handler = tokio::spawn(async move {
                let (mut socket, _) = server.accept().await.unwrap();
                assert!(read_request(&mut socket).await.starts_with("GET /get?"));
                if oversized {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n100001\r\n",
                        )
                        .await
                        .unwrap();
                    socket.write_all(&vec![b'x'; MAX_BODY + 1]).await.unwrap();
                    let _ = socket.write_all(b"\r\n0\r\n\r\n").await;
                }
            });
            let error = api
                .lookup(&client, &query(Some("ZZABC2300001")))
                .await
                .unwrap_err();
            if oversized {
                assert!(matches!(error, AppError::Provider(message) if message.contains("1 MiB")));
            } else {
                assert!(matches!(error, AppError::Network(_)));
            }
            handler.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn get_times_out_at_lookup_deadline() {
        use super::super::isolated::read_request;
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = Lrcmux::for_loopback(&format!("http://{}", server.local_addr().unwrap()));
        // Keep paused time under explicit test control while waiting for socket I/O.
        let clock = tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
        let task = tokio::spawn(async move {
            api.lookup_classified(&Client::new(), &query(Some("ZZABC2300001")))
                .await
        });
        let (mut socket, _) = server.accept().await.unwrap();
        assert!(read_request(&mut socket).await.starts_with("GET /get?"));
        tokio::time::advance(TIMEOUT - std::time::Duration::from_millis(1)).await;
        assert!(!task.is_finished());
        tokio::time::advance(std::time::Duration::from_millis(1)).await;
        let failure = task.await.unwrap().unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert_attribution(&failure, "Some(Unknown)");
        assert!(
            matches!(failure.error, AppError::Network(message) if message.contains("timed out"))
        );
        clock.abort();
    }
}
