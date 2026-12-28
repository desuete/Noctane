//! LRCLIB lyrics provider.
//!
//! Phase 2A: LRCLIB HTTP provider implementation.
//!
//! LRCLIB is a free, community-run lyrics database with no API key required.
//! It provides plain lyrics and line-synchronized LRC lyrics.
//!
//! Commercial-use permission is UNRESOLVED — see architecture section 15,
//! question 1. This provider is registered but its commercial-use status
//! must be confirmed before shipping in a commercial distribution.
//!
//! API contract (verified against lrclib.net/docs):
//!   GET /api/get?track_name=&artist_name=&album_name=&duration=
//!   GET /api/search?q=&track_name=&artist_name=&album_name=&duration=

use async_trait::async_trait;
use reqwest::{Client, Response, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize};
use std::time::Duration;

use super::http_failure_kind;
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::lyrics::models::{
    LyricLine, MatchConfidence, SyncLevel, TrackFingerprint, TrackMetadataInput, UnifiedLyrics,
};
use crate::lyrics::provider::{
    ClassifiedLookup, CommercialStatus, FailureKind, LyricsProvider, LyricsProviderConfig,
    LyricsProviderMeta, ProviderFailure,
};
use crate::lyrics::service::now;
use crate::lyrics::work;

/// LRCLIB base URL.
const LRCLIB_BASE_URL: &str = "https://lrclib.net";

/// User-Agent header value for LRCLIB requests.
const LRCLIB_USER_AGENT: &str = "Noctane/0.1.0 (+https://github.com/noctane/noctane)";

/// Per-provider request timeout in seconds.
const LRCLIB_TIMEOUT_SECS: u64 = 3;

/// LRCLIB API response (camelCase fields as returned by the API).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibTrack {
    id: i64,
    #[allow(dead_code)]
    name: Option<String>,
    track_name: String,
    artist_name: String,
    #[allow(dead_code)]
    album_name: Option<String>,
    #[allow(dead_code)]
    duration: Option<f64>,
    instrumental: bool,
    #[allow(dead_code)]
    has_word_sync: Option<bool>,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
    #[allow(dead_code)]
    lyricsfile: Option<String>,
}

/// LRCLIB provider implementation.
pub struct LrclibProvider {
    client: Client,
    base_url: Url,
}

impl LrclibProvider {
    #[cfg(all(test, not(feature = "commercial")))]
    pub(in crate::lyrics) fn for_loopback(base: &str) -> Self {
        Self {
            base_url: super::isolated::loopback(base),
            client: super::isolated::client(LRCLIB_USER_AGENT).unwrap(),
        }
    }

    pub fn new(db: Db, client: Client) -> Self {
        let _ = db; // db no longer needed by provider; cache is owned by service
        Self {
            client,
            base_url: LRCLIB_BASE_URL.parse().expect("valid LRCLIB base URL"),
        }
    }

    fn endpoint(&self, path: &str) -> Url {
        let mut url = self.base_url.clone();
        url.set_path(path);
        url
    }

    /// Build the query parameters for /api/get from a TrackMetadataInput.
    fn build_get_params(&self, input: &TrackMetadataInput) -> Vec<(&str, String)> {
        let mut params = Vec::new();
        params.push(("track_name", input.title.clone()));
        if let Some(artist) = &input.artist {
            params.push(("artist_name", artist.clone()));
        }
        if let Some(album) = &input.album {
            params.push(("album_name", album.clone()));
        }
        if let Some(duration_ms) = input.duration_ms {
            params.push(("duration", (duration_ms as f64 / 1000.0).to_string()));
        }
        params
    }

    /// Build the query parameters for /api/search from a TrackMetadataInput.
    ///
    /// Search uses free-text `q` plus optional structured fields.
    fn build_search_params(&self, input: &TrackMetadataInput) -> Vec<(&str, String)> {
        let mut params = Vec::new();
        // Free-text query combining title and artist for best recall.
        if let Some(artist) = &input.artist {
            params.push(("q", format!("{} {}", input.title, artist)));
        } else {
            params.push(("q", input.title.clone()));
        }
        if let Some(album) = &input.album {
            params.push(("album_name", album.clone()));
        }
        if let Some(duration_ms) = input.duration_ms {
            params.push(("duration", (duration_ms as f64 / 1000.0).to_string()));
        }
        params
    }

    /// Parse LRC-formatted synced lyrics into Vec<LyricLine>.
    ///
    /// Supports standard LRC format: [mm:ss.xx] text
    /// Handles fractional timestamps with varying digit counts.
    /// Returns empty Vec if no valid timed lines are found.
    fn parse_lrc(synced_lyrics: &str) -> Vec<LyricLine> {
        let mut lines: Vec<LyricLine> = Vec::new();

        for (idx, raw_line) in synced_lyrics.lines().enumerate() {
            if idx % 128 == 0 && work::stopped() {
                return Vec::new();
            }
            let raw_line = raw_line.trim();
            if raw_line.is_empty() {
                continue;
            }

            // LRC format: [mm:ss.xx] text
            if let Some(rest) = raw_line.strip_prefix('[') {
                if let Some(close_bracket) = rest.find(']') {
                    let timestamp_str = &rest[..close_bracket];
                    let text = rest[close_bracket + 1..].trim();
                    if text.is_empty() {
                        continue;
                    }

                    if let Some(start_ms) = Self::parse_lrc_timestamp(timestamp_str) {
                        lines.push(LyricLine {
                            id: format!("line_{idx}"),
                            text: text.to_string(),
                            start_ms,
                            end_ms: None, // Set below based on next line
                            words: Vec::new(),
                        });
                    }
                }
            }
        }

        // Set end_ms for each line to the next line's start_ms.
        for i in 0..lines.len() {
            if i + 1 < lines.len() {
                lines[i].end_ms = Some(lines[i + 1].start_ms);
            }
        }

        lines
    }

    /// Parse an LRC timestamp `[mm:ss.xx]` into milliseconds.
    ///
    /// Supports:
    ///   - [mm:ss.xx] with fractional seconds
    ///   - [mm:ss] without fractional seconds
    ///   - Variable digit counts for fractional seconds
    ///
    /// Returns None for invalid timestamps.
    fn parse_lrc_timestamp(ts: &str) -> Option<u64> {
        // Format: mm:ss.xx or mm:ss
        let parts: Vec<&str> = ts.split(':').collect();
        if parts.len() != 2 {
            return None;
        }

        let minutes: u64 = parts[0].parse().ok()?;
        let seconds_part: &str = parts[1];

        let (seconds, centis) = if let Some(dot_pos) = seconds_part.find('.') {
            let secs: u64 = seconds_part[..dot_pos].parse().ok()?;
            let cents_str = &seconds_part[dot_pos + 1..];
            // Parse fractional seconds as centiseconds (2 digits), truncating/padding as needed
            let cents: u64 = if cents_str.is_empty() {
                0
            } else {
                let cents_padded = format!("{cents_str:<02}")
                    .chars()
                    .take(2)
                    .collect::<String>();
                cents_padded.parse().unwrap_or(0)
            };
            (secs, cents)
        } else {
            let secs: u64 = seconds_part.parse().ok()?;
            (secs, 0)
        };

        Some(minutes * 60 * 1000 + seconds * 1000 + centis * 10)
    }

    /// Convert an LrclibTrack response into UnifiedLyrics.
    ///
    /// Sets SyncLevel::Line only when valid synchronized lyric lines exist.
    /// Sets SyncLevel::None for plain lyrics only or instrumental tracks.
    fn track_to_lyrics(
        track: LrclibTrack,
        fingerprint: &TrackFingerprint,
        matching_method: &str,
        match_confidence: MatchConfidence,
    ) -> UnifiedLyrics {
        let now = now();

        // Instrumental tracks never have lyrics
        if track.instrumental {
            return UnifiedLyrics {
                fingerprint: fingerprint.clone(),
                provider: "lrclib".to_string(),
                provider_track_id: Some(track.id.to_string()),
                sync_level: SyncLevel::None,
                match_confidence,
                matching_method: matching_method.to_string(),
                plain: None,
                lines: Vec::new(),
                instrumental: true,
                language: None,
                attribution: Some("LRCLIB".to_string()),
                fetched_at: now,
                ttl_seconds: None,
            };
        }

        let synced = track.synced_lyrics.as_deref();
        let has_synced_lines = synced
            .map(|s| !Self::parse_lrc(s).is_empty())
            .unwrap_or(false);

        let sync_level = if has_synced_lines {
            SyncLevel::Line
        } else {
            SyncLevel::None
        };

        let lines = synced.map_or(Vec::new(), |s| Self::parse_lrc(s));

        UnifiedLyrics {
            fingerprint: fingerprint.clone(),
            provider: "lrclib".to_string(),
            provider_track_id: Some(track.id.to_string()),
            sync_level,
            match_confidence,
            matching_method: matching_method.to_string(),
            plain: track.plain_lyrics,
            lines,
            instrumental: track.instrumental,
            language: None,
            attribution: Some("LRCLIB".to_string()),
            fetched_at: now,
            ttl_seconds: None,
        }
    }

    /// Validate that a search result track matches the requested fingerprint.
    ///
    /// A search result is considered valid if:
    /// - Track title matches (case-insensitive, trimmed)
    /// - Artist name matches (case-insensitive, trimmed) if provided
    /// - Duration is within 5 seconds if provided
    fn validate_search_match(track: &LrclibTrack, input: &TrackMetadataInput) -> bool {
        let title_match = track
            .track_name
            .trim()
            .eq_ignore_ascii_case(input.title.trim());
        if !title_match {
            return false;
        }

        if let Some(artist) = &input.artist {
            let artist_match = track.artist_name.trim().eq_ignore_ascii_case(artist.trim());
            if !artist_match {
                return false;
            }
        }

        if let Some(duration_ms) = input.duration_ms {
            let track_duration_ms = track.duration.map(|d| (d * 1000.0) as u64);
            if let Some(track_dur) = track_duration_ms {
                if (track_dur as i64 - duration_ms as i64).abs() > 5000 {
                    return false;
                }
            }
        }

        true
    }

    /// Perform an HTTP GET to /api/get and return the parsed track or None on 404.
    async fn fetch_get(
        &self,
        params: &[(&str, String)],
    ) -> Result<Option<LrclibTrack>, ProviderFailure> {
        let response = self
            .client
            .get(self.endpoint("/api/get"))
            .query(params)
            .header(reqwest::header::USER_AGENT, LRCLIB_USER_AGENT)
            .timeout(Duration::from_secs(LRCLIB_TIMEOUT_SECS))
            .send()
            .await
            .map_err(Self::transport_error)?;

        let status = response.status();

        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }

        if !status.is_success() {
            return Err(Self::http_error(&response));
        }

        Self::read_json(response).await.map(Some)
    }

    /// Perform an HTTP GET to /api/search and return matching tracks.
    ///
    /// Search results are less precise than /api/get, so results are ranked
    /// lower in match confidence. Returns an empty Vec when no tracks match.
    async fn fetch_search(
        &self,
        params: &[(&str, String)],
    ) -> Result<Vec<LrclibTrack>, ProviderFailure> {
        let response = self
            .client
            .get(self.endpoint("/api/search"))
            .query(params)
            .header(reqwest::header::USER_AGENT, LRCLIB_USER_AGENT)
            .timeout(Duration::from_secs(LRCLIB_TIMEOUT_SECS))
            .send()
            .await
            .map_err(Self::transport_error)?;

        let status = response.status();

        if status == StatusCode::NOT_FOUND {
            // Search found no results - not an error
            return Ok(Vec::new());
        }

        if !status.is_success() {
            return Err(Self::http_error(&response));
        }

        Self::read_json(response).await
    }

    fn transport_error(error: reqwest::Error) -> ProviderFailure {
        ProviderFailure::from_transport(error, |error| AppError::Network(error.to_string()))
    }

    async fn read_json<T: DeserializeOwned + Send + 'static>(
        response: Response,
    ) -> Result<T, ProviderFailure> {
        // reqwest wraps both body I/O and JSON errors as decode errors.
        let bytes = response.bytes().await.map_err(|error| {
            ProviderFailure::from_transport(error, |error| {
                AppError::Provider(format!("invalid JSON: {error}"))
            })
        })?;
        work::decode(move || {
            serde_json::from_slice(&bytes).map_err(|_| {
                ProviderFailure::invalid_response(AppError::Provider(
                    "invalid JSON: error decoding response body".into(),
                ))
            })
        })
        .await
    }

    fn http_error(response: &Response) -> ProviderFailure {
        let status = response.status();
        let error = if status == StatusCode::TOO_MANY_REQUESTS {
            // Keep the legacy diagnostic even when classification carries an HTTP date.
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            AppError::Network(format!("LRCLIB rate-limited, retry-after: {retry_after:?}"))
        } else if status.is_client_error() {
            AppError::Provider(format!("LRCLIB returned HTTP {status}"))
        } else {
            AppError::Network(format!("LRCLIB returned HTTP {status}"))
        };
        ProviderFailure::new(http_failure_kind(response), error)
    }
}

#[async_trait]
impl LyricsProvider for LrclibProvider {
    fn meta(&self) -> LyricsProviderMeta {
        LyricsProviderMeta {
            id: "lrclib",
            name: "LRCLIB",
            max_sync_level: SyncLevel::Line,
            commercial_status: CommercialStatus::Unknown,
            requires_key: false,
            legal_note: Some(
                "LRCLIB is a community-run lyrics database. Commercial-use permission is \
                 unresolved — see architecture section 15, question 1.",
            ),
        }
    }

    fn is_usable(&self, config: &LyricsProviderConfig) -> bool {
        config.enabled && self.meta().commercial_status.permits_lookup()
    }

    fn config_problem(&self, config: &LyricsProviderConfig) -> Option<String> {
        if !config.enabled {
            return Some("LRCLIB provider is disabled in settings".to_string());
        }
        if !self.meta().commercial_status.permits_lookup() {
            return Some(format!(
                "LRCLIB commercial-use status is {:?}; not cleared for commercial distribution",
                self.meta().commercial_status
            ));
        }
        None
    }

    async fn lookup(
        &self,
        _client: &Client,
        query: &crate::lyrics::provider::TrackQuery,
    ) -> AppResult<Option<UnifiedLyrics>> {
        self.lookup_track(query)
            .await
            .map_err(|failure| failure.error)
    }

    async fn lookup_classified(
        &self,
        _client: &Client,
        query: &crate::lyrics::provider::TrackQuery,
    ) -> ClassifiedLookup {
        let Some(lyrics) = self.lookup_track(query).await? else {
            return Ok(None);
        };
        if !lyrics.instrumental
            && lyrics.lines.is_empty()
            && lyrics
                .plain
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
        {
            return Err(ProviderFailure::new(
                FailureKind::Inconclusive,
                AppError::Provider("LRCLIB returned no usable lyrics".into()),
            ));
        }
        Ok(Some(lyrics))
    }
}

impl LrclibProvider {
    async fn lookup_track(&self, query: &crate::lyrics::provider::TrackQuery) -> ClassifiedLookup {
        let commercial_status = self.meta().commercial_status;
        if !commercial_status.permits_lookup() {
            return Err(ProviderFailure::new(
                FailureKind::Ineligible,
                AppError::Provider(format!(
                    "LRCLIB commercial-use status is {commercial_status:?}; not cleared for commercial distribution"
                )),
            ));
        }
        let fingerprint = &query.fingerprint;

        // Build query params from fingerprint
        let input = TrackMetadataInput {
            isrc: fingerprint.isrc.clone(),
            title: fingerprint.title_normalized.clone(),
            artist: fingerprint.artist_normalized.clone(),
            album: fingerprint.album_normalized.clone(),
            duration_ms: fingerprint.duration_ms,
            version: fingerprint.version.clone(),
        };

        let params = self.build_get_params(&input);

        // Determine match confidence and matching method
        let (match_confidence, matching_method) =
            if fingerprint.duration_ms.is_some() && input.artist.is_some() {
                (
                    MatchConfidence::TitleArtistDuration,
                    "title_artist_album_duration",
                )
            } else {
                (MatchConfidence::TitleArtist, "title_artist")
            };

        // Fetch from LRCLIB /api/get first
        let fingerprint = fingerprint.clone();
        let track = self.fetch_get(&params).await?;
        let search = if track.is_none() {
            self.fetch_search(&self.build_search_params(&input)).await?
        } else {
            Vec::new()
        };
        work::decode(move || {
            if let Some(track) = track {
                return Ok(Some(Self::track_to_lyrics(
                    track,
                    &fingerprint,
                    matching_method,
                    match_confidence,
                )));
            }
            for candidate in search {
                if work::stopped() {
                    return Err(work::timeout());
                }
                if Self::validate_search_match(&candidate, &input) {
                    return Ok(Some(Self::track_to_lyrics(
                        candidate,
                        &fingerprint,
                        "title_artist",
                        MatchConfidence::TitleArtist,
                    )));
                }
            }
            Ok(None)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(feature = "commercial"))]
    use super::super::isolated::assert_attribution;
    use super::*;
    use crate::lyrics::matching::build_fingerprint;
    use crate::lyrics::provider::TrackQuery;
    #[cfg(not(feature = "commercial"))]
    use mockito::{Matcher, Server};
    #[cfg(not(feature = "commercial"))]
    use serde_json::{json, Value};

    #[cfg(not(feature = "commercial"))]
    const GET_QUERY: &str =
        "track_name=song+%26+dance&artist_name=test+artist&album_name=test+album&duration=213.5";

    fn http_metadata() -> TrackMetadataInput {
        TrackMetadataInput {
            isrc: None,
            title: "song & dance".into(),
            artist: Some("test artist".into()),
            album: Some("test album".into()),
            duration_ms: Some(213_500),
            version: None,
        }
    }

    #[cfg(not(feature = "commercial"))]
    fn http_track() -> Value {
        json!({
            "id": 42,
            "name": "Song & Dance",
            "trackName": "Song & Dance",
            "artistName": "Test Artist",
            "albumName": "Test Album",
            "duration": 213.5,
            "instrumental": false,
            "hasWordSync": false,
            "plainLyrics": "First line\nSecond line",
            "syncedLyrics": "[00:01.00]First line\n[00:02.50]Second line",
            "lyricsfile": "version: '1.0'\n"
        })
    }

    #[cfg(not(feature = "commercial"))]
    fn http_provider(server: &Server) -> LrclibProvider {
        LrclibProvider {
            client: Client::builder().no_proxy().build().unwrap(),
            base_url: server.url().parse().unwrap(),
        }
    }

    #[cfg(not(feature = "commercial"))]
    async fn lookup_mock(server: &Server) -> AppResult<Option<UnifiedLyrics>> {
        let provider = http_provider(server);
        let query = TrackQuery {
            fingerprint: build_fingerprint(&http_metadata()),
        };
        provider.lookup(&provider.client, &query).await
    }

    #[cfg(not(feature = "commercial"))]
    fn assert_synced_http_lyrics(lyrics: &UnifiedLyrics) {
        assert_eq!(lyrics.fingerprint, build_fingerprint(&http_metadata()));
        assert_eq!(lyrics.provider, "lrclib");
        assert_eq!(lyrics.provider_track_id.as_deref(), Some("42"));
        assert_eq!(lyrics.attribution.as_deref(), Some("LRCLIB"));
        assert_eq!(lyrics.plain.as_deref(), Some("First line\nSecond line"));
        assert!(!lyrics.instrumental);
        assert_eq!(lyrics.sync_level, SyncLevel::Line);
        let lines: Vec<_> = lyrics
            .lines
            .iter()
            .map(|line| (line.text.as_str(), line.start_ms, line.end_ms))
            .collect();
        assert_eq!(
            lines,
            [
                ("First line", 1000, Some(2500)),
                ("Second line", 2500, None)
            ]
        );
    }

    #[test]
    fn lrclib_production_endpoint_urls() {
        let db = Db::new(rusqlite::Connection::open_in_memory().unwrap());
        let provider = LrclibProvider::new(db, Client::new());

        assert_eq!(
            provider.endpoint("/api/get").as_str(),
            "https://lrclib.net/api/get"
        );
        assert_eq!(
            provider.endpoint("/api/search").as_str(),
            "https://lrclib.net/api/search"
        );
    }

    #[cfg(feature = "commercial")]
    #[tokio::test]
    async fn lrclib_commercial_lookups_make_no_http_requests() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let provider = LrclibProvider {
            client: Client::builder().no_proxy().build().unwrap(),
            base_url: format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap(),
        };
        let query = TrackQuery {
            fingerprint: build_fingerprint(&http_metadata()),
        };
        assert!(matches!(provider.lookup(&provider.client, &query).await,
            Err(AppError::Provider(message)) if message.contains("not cleared for commercial distribution")));
        assert!(matches!(
            provider.lookup_classified(&provider.client, &query).await,
            Err(ProviderFailure {
                kind: FailureKind::Ineligible,
                ..
            })
        ));
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_http_get_deserializes_track_and_lyrics() {
        let mut server = Server::new_async().await;
        let get = server
            .mock("GET", "/api/get")
            .match_query(GET_QUERY)
            .match_header("user-agent", LRCLIB_USER_AGENT)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(http_track().to_string())
            .create_async()
            .await;

        let provider = http_provider(&server);
        let input = http_metadata();
        let track = provider
            .fetch_get(&provider.build_get_params(&input))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(track.id, 42);
        assert_eq!(track.name.as_deref(), Some("Song & Dance"));
        assert_eq!(track.track_name, "Song & Dance");
        assert_eq!(track.artist_name, "Test Artist");
        assert_eq!(track.album_name.as_deref(), Some("Test Album"));
        assert_eq!(track.duration, Some(213.5));
        assert_eq!(track.has_word_sync, Some(false));
        assert_eq!(track.lyricsfile.as_deref(), Some("version: '1.0'\n"));

        let lyrics = LrclibProvider::track_to_lyrics(
            track,
            &build_fingerprint(&input),
            "title_artist_album_duration",
            MatchConfidence::TitleArtistDuration,
        );
        assert_synced_http_lyrics(&lyrics);
        get.assert_async().await;
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_http_get_preserves_instrumental() {
        let mut server = Server::new_async().await;
        let mut track = http_track();
        track["instrumental"] = json!(true);
        track["plainLyrics"] = Value::Null;
        track["syncedLyrics"] = Value::Null;
        let get = server
            .mock("GET", "/api/get")
            .match_query(GET_QUERY)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(track.to_string())
            .create_async()
            .await;

        let lyrics = lookup_mock(&server).await.unwrap().unwrap();
        assert_eq!(lyrics.provider_track_id.as_deref(), Some("42"));
        assert!(lyrics.instrumental);
        assert_eq!(lyrics.sync_level, SyncLevel::None);
        assert!(lyrics.plain.is_none());
        assert!(lyrics.lines.is_empty());
        get.assert_async().await;
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_http_get_404_falls_back_to_search() {
        let mut server = Server::new_async().await;
        let get = server
            .mock("GET", "/api/get")
            .match_query(GET_QUERY)
            .with_status(404)
            .expect(1)
            .create_async()
            .await;
        let mut wrong_duration = http_track();
        wrong_duration["id"] = json!(99);
        wrong_duration["duration"] = json!(250);
        let search = server
            .mock("GET", "/api/search")
            .match_query(Matcher::UrlEncoded(
                "q".into(),
                "song & dance test artist".into(),
            ))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!([wrong_duration, http_track()]).to_string())
            .expect(1)
            .create_async()
            .await;

        let lyrics = lookup_mock(&server).await.unwrap().unwrap();
        assert_synced_http_lyrics(&lyrics);
        assert_eq!(lyrics.match_confidence, MatchConfidence::TitleArtist);
        assert_eq!(lyrics.matching_method, "title_artist");
        get.assert_async().await;
        search.assert_async().await;
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_http_empty_search_returns_none() {
        let mut server = Server::new_async().await;
        let get = server
            .mock("GET", "/api/get")
            .match_query(GET_QUERY)
            .with_status(404)
            .create_async()
            .await;
        let search = server
            .mock("GET", "/api/search")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body("[]")
            .create_async()
            .await;

        assert_eq!(lookup_mock(&server).await.unwrap(), None);
        get.assert_async().await;
        search.assert_async().await;
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_http_invalid_json_is_provider_error() {
        let mut server = Server::new_async().await;
        let provider = http_provider(&server);
        let input = http_metadata();
        let get = server
            .mock("GET", "/api/get")
            .match_query(GET_QUERY)
            .with_header("content-type", "application/json")
            .with_body("{invalid")
            .create_async()
            .await;
        let search = server
            .mock("GET", "/api/search")
            .match_query(Matcher::Any)
            .with_header("content-type", "application/json")
            .with_body("{}")
            .create_async()
            .await;

        let get_result = provider.fetch_get(&provider.build_get_params(&input)).await;
        let search_result = provider
            .fetch_search(&provider.build_search_params(&input))
            .await;
        assert!(
            matches!(get_result, Err(ProviderFailure {kind: FailureKind::InvalidResponse, error: AppError::Provider(message), ..}) if message.contains("invalid JSON"))
        );
        assert!(
            matches!(search_result, Err(ProviderFailure {kind: FailureKind::InvalidResponse, error: AppError::Provider(message), ..}) if message.contains("invalid JSON"))
        );
        get.assert_async().await;
        search.assert_async().await;
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_classifies_stalled_truncated_and_invalid_bodies() {
        use super::super::isolated::read_request;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        async fn check(path: &str, classified: bool) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let provider = LrclibProvider {
                client: Client::builder().no_proxy().build().unwrap(),
                base_url: format!("http://{}", listener.local_addr().unwrap())
                    .parse()
                    .unwrap(),
            };
            let query = TrackQuery {
                fingerprint: build_fingerprint(&http_metadata()),
            };
            // Withhold headers for a send timeout, or vary framing for the same body byte.
            for (length, keep_open, expected) in [
                (Some(1), false, FailureKind::InvalidResponse),
                (Some(2), false, FailureKind::Network),
                (Some(2), true, FailureKind::Timeout),
                (None, true, FailureKind::Timeout),
            ] {
                let serve = async {
                    if path == "/api/search" {
                        let (mut socket, _) = listener.accept().await.unwrap();
                        assert!(read_request(&mut socket).await.starts_with("GET /api/get?"));
                        socket
                            .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                            .await
                            .unwrap();
                    }
                    let (mut socket, _) = listener.accept().await.unwrap();
                    assert!(read_request(&mut socket)
                        .await
                        .starts_with(&format!("GET {path}?")));
                    if let Some(length) = length {
                        let response = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{{");
                        socket.write_all(response.as_bytes()).await.unwrap();
                    }
                    keep_open.then_some(socket)
                };
                let lookup = async {
                    if classified {
                        let failure = provider
                            .lookup_classified(&provider.client, &query)
                            .await
                            .unwrap_err();
                        assert_eq!(failure.kind, expected, "{path}");
                        assert_attribution(
                            &failure,
                            if keep_open {
                                "Some(ConfirmedTransport)"
                            } else {
                                "None"
                            },
                        );
                        failure.error
                    } else {
                        provider.lookup(&provider.client, &query).await.unwrap_err()
                    }
                };
                let (error, _socket) = tokio::join!(lookup, serve);
                if length.is_none() {
                    assert!(matches!(error, AppError::Network(message)
                        if message.contains("error sending request") && message.contains(path)));
                } else {
                    assert!(matches!(error, AppError::Provider(message)
                        if message == "invalid JSON: error decoding response body"));
                }
            }
        }

        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(
                check("/api/get", true),
                check("/api/get", false),
                check("/api/search", true),
                check("/api/search", false),
            );
        })
        .await
        .unwrap();
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_only_classified_lookup_rejects_empty_noninstrumental_tracks() {
        for (plain, synced, instrumental, expected) in [
            (None, None, false, None),
            (Some(" \t"), Some("[00:01.00]  \ninvalid"), false, None),
            (Some("Plain"), None, false, Some(SyncLevel::None)),
            (None, Some("[00:01.00]Timed"), false, Some(SyncLevel::Line)),
            (None, None, true, Some(SyncLevel::None)),
        ] {
            let mut track = http_track();
            track["plainLyrics"] = json!(plain);
            track["syncedLyrics"] = json!(synced);
            track["instrumental"] = json!(instrumental);
            for path in ["/api/get", "/api/search"] {
                let mut server = Server::new_async().await;
                let fallback = if path == "/api/search" {
                    Some(
                        server
                            .mock("GET", "/api/get")
                            .match_query(GET_QUERY)
                            .with_status(404)
                            .expect(2)
                            .create_async()
                            .await,
                    )
                } else {
                    None
                };
                let response = server
                    .mock("GET", path)
                    .match_query(Matcher::Any)
                    .with_body(if fallback.is_some() {
                        json!([track]).to_string()
                    } else {
                        track.to_string()
                    })
                    .expect(2)
                    .create_async()
                    .await;
                let provider = http_provider(&server);
                let query = TrackQuery {
                    fingerprint: build_fingerprint(&http_metadata()),
                };
                let legacy = provider
                    .lookup(&provider.client, &query)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(legacy.instrumental, instrumental);
                assert_eq!(legacy.plain.as_deref(), plain);
                let result = provider.lookup_classified(&provider.client, &query).await;
                if let Some(level) = expected {
                    let hit = result.unwrap().unwrap();
                    assert_eq!(hit.sync_level, level);
                    assert_eq!(hit.instrumental, instrumental);
                    assert_eq!(hit.plain, legacy.plain);
                    assert_eq!(hit.lines, legacy.lines);
                } else {
                    assert!(legacy.lines.is_empty());
                    assert_eq!(result.unwrap_err().kind, FailureKind::Inconclusive);
                }
                response.assert_async().await;
                if let Some(get) = fallback {
                    get.assert_async().await;
                }
            }
        }
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_http_status_errors_are_classified() {
        for (status, path) in [
            (400, "/api/get"),
            (429, "/api/get"),
            (429, "/api/search"),
            (503, "/api/search"),
        ] {
            let mut server = Server::new_async().await;
            let get_miss = if path == "/api/search" {
                Some(
                    server
                        .mock("GET", "/api/get")
                        .match_query(GET_QUERY)
                        .with_status(404)
                        .create_async()
                        .await,
                )
            } else {
                None
            };
            let failure = server
                .mock("GET", path)
                .match_query(Matcher::Any)
                .with_status(status)
                .with_header("retry-after", "120")
                .with_body("not JSON")
                .create_async()
                .await;

            let error = lookup_mock(&server).await.unwrap_err();
            match (status, error) {
                (400, AppError::Provider(message)) => assert!(message.contains("400")),
                (429, AppError::Network(message)) => {
                    assert!(message.contains("retry-after: Some(120)"))
                }
                (503, AppError::Network(message)) => assert!(message.contains("503")),
                (_, error) => panic!("unexpected error for HTTP {status}: {error}"),
            }
            failure.assert_async().await;
            if let Some(get_miss) = get_miss {
                get_miss.assert_async().await;
            }
        }
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn lrclib_classified_429_preserves_http_date_and_legacy_error() {
        use crate::lyrics::provider::RetryAfter;

        let mut server = Server::new_async().await;
        let failure = server
            .mock("GET", "/api/get")
            .match_query(GET_QUERY)
            .with_status(429)
            .with_header("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT")
            .create_async()
            .await;
        let provider = http_provider(&server);
        let query = TrackQuery {
            fingerprint: build_fingerprint(&http_metadata()),
        };
        let error = provider
            .lookup_classified(&provider.client, &query)
            .await
            .unwrap_err();
        let expected = std::time::UNIX_EPOCH + Duration::from_secs(1_445_412_480);
        assert_attribution(&error, "None");
        assert_eq!(
            error.kind,
            FailureKind::RateLimited {
                retry_after: Some(RetryAfter::Date(expected))
            }
        );
        assert!(matches!(error.error, AppError::Network(message)
            if message == "LRCLIB rate-limited, retry-after: None"));
        failure.assert_async().await;
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn service_lrclib_http_fetch_populates_cache() {
        use crate::lyrics::{cache, provider::LyricsRegistry, service::LyricsService};

        let mut server = Server::new_async().await;
        let get = server
            .mock("GET", "/api/get")
            .match_query(GET_QUERY)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(http_track().to_string())
            .expect(1)
            .create_async()
            .await;
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&connection).unwrap();
        let db = Db::new(connection);
        let provider = http_provider(&server);
        let client = provider.client.clone();
        let registry = LyricsRegistry::with_test_provider(provider);
        let service = LyricsService::new(db.clone(), client, registry);
        let input = http_metadata();
        let hash = service.compute_fingerprint_hash(&input);
        assert!(cache::read_cache(&db, &hash, "lrclib").unwrap().is_none());

        let fetched = service.resolve(&input).await.unwrap().unwrap();
        assert_synced_http_lyrics(&fetched);
        assert_eq!(
            fetched.match_confidence,
            MatchConfidence::TitleArtistDuration
        );
        let cached = cache::read_cache(&db, &hash, "lrclib").unwrap().unwrap();
        assert!(!cached.negative);
        let stored: UnifiedLyrics = serde_json::from_str(&cached.synced_json).unwrap();
        assert_eq!(stored, fetched);
        assert_eq!(service.resolve(&input).await.unwrap(), Some(fetched));
        get.assert_async().await;
    }

    fn test_fingerprint() -> TrackFingerprint {
        TrackFingerprint {
            schema_version: 1,
            isrc: Some("USUM70824409".to_string()),
            title_normalized: "never gonna give you up".to_string(),
            artist_normalized: Some("rick astley".to_string()),
            album_normalized: Some("whenever you need somebody".to_string()),
            duration_ms: Some(213000),
            version: None,
        }
    }

    #[test]
    fn commercial_status_is_unknown() {
        let provider = LrclibProvider::new(
            crate::db::Db::new(rusqlite::Connection::open_in_memory().unwrap()),
            reqwest::Client::new(),
        );
        assert_eq!(
            provider.meta().commercial_status,
            CommercialStatus::Unknown,
            "LRCLIB commercial-use permission is unresolved; must not be treated as commercially licensed"
        );
    }

    #[cfg(not(feature = "commercial"))]
    #[test]
    fn is_usable_non_commercial_build_allows_unknown_status() {
        let provider = LrclibProvider::new(
            crate::db::Db::new(rusqlite::Connection::open_in_memory().unwrap()),
            reqwest::Client::new(),
        );
        let config = LyricsProviderConfig {
            enabled: true,
            api_key: None,
            base_url: LRCLIB_BASE_URL.to_string(),
            timeout_seconds: LRCLIB_TIMEOUT_SECS,
        };
        assert!(provider.is_usable(&config));

        let disabled_config = LyricsProviderConfig {
            enabled: false,
            api_key: None,
            base_url: LRCLIB_BASE_URL.to_string(),
            timeout_seconds: LRCLIB_TIMEOUT_SECS,
        };
        assert!(!provider.is_usable(&disabled_config));
    }

    #[cfg(feature = "commercial")]
    #[test]
    fn is_usable_commercial_build_blocks_unknown_status() {
        let provider = LrclibProvider::new(
            crate::db::Db::new(rusqlite::Connection::open_in_memory().unwrap()),
            reqwest::Client::new(),
        );
        let config = LyricsProviderConfig {
            enabled: true,
            api_key: None,
            base_url: LRCLIB_BASE_URL.to_string(),
            timeout_seconds: LRCLIB_TIMEOUT_SECS,
        };
        assert!(!provider.is_usable(&config));
    }

    #[test]
    fn build_get_params_constructs_correct_query() {
        let provider = LrclibProvider::new(
            crate::db::Db::new(rusqlite::Connection::open_in_memory().unwrap()),
            reqwest::Client::new(),
        );

        let input = TrackMetadataInput {
            isrc: Some("USUM70824409".to_string()),
            title: "Never Gonna Give You Up".to_string(),
            artist: Some("Rick Astley".to_string()),
            album: Some("Whenever You Need Somebody".to_string()),
            duration_ms: Some(213000),
            version: None,
        };

        let params = provider.build_get_params(&input);
        let mut found_track = false;
        let mut found_artist = false;
        let mut found_album = false;
        let mut found_duration = false;
        for (k, v) in &params {
            match *k {
                "track_name" => {
                    assert_eq!(v, "Never Gonna Give You Up");
                    found_track = true;
                }
                "artist_name" => {
                    assert_eq!(v, "Rick Astley");
                    found_artist = true;
                }
                "album_name" => {
                    assert_eq!(v, "Whenever You Need Somebody");
                    found_album = true;
                }
                "duration" => {
                    assert_eq!(v, "213");
                    found_duration = true;
                }
                _ => panic!("unexpected param key: {}", k),
            }
        }
        assert!(found_track, "missing track_name param");
        assert!(found_artist, "missing artist_name param");
        assert!(found_album, "missing album_name param");
        assert!(found_duration, "missing duration param");
    }

    #[test]
    fn build_search_params_constructs_correct_query() {
        let provider = LrclibProvider::new(
            crate::db::Db::new(rusqlite::Connection::open_in_memory().unwrap()),
            reqwest::Client::new(),
        );

        let input = TrackMetadataInput {
            isrc: Some("USUM70824409".to_string()),
            title: "Never Gonna Give You Up".to_string(),
            artist: Some("Rick Astley".to_string()),
            album: Some("Whenever You Need Somebody".to_string()),
            duration_ms: Some(213000),
            version: None,
        };

        let params = provider.build_search_params(&input);
        let mut found_q = false;
        let mut found_album = false;
        let mut found_duration = false;
        for (k, v) in &params {
            match *k {
                "q" => {
                    assert_eq!(v, "Never Gonna Give You Up Rick Astley");
                    found_q = true;
                }
                "album_name" => {
                    assert_eq!(v, "Whenever You Need Somebody");
                    found_album = true;
                }
                "duration" => {
                    assert_eq!(v, "213");
                    found_duration = true;
                }
                _ => panic!("unexpected param key: {}", k),
            }
        }
        assert!(found_q, "missing q param");
        assert!(found_album, "missing album_name param");
        assert!(found_duration, "missing duration param");
    }

    #[test]
    fn parse_lrc_timestamps() {
        let lrc = "[00:12.34]Never gonna give you up\n[00:15.67]Never gonna let you down\n";
        let lines = LrclibProvider::parse_lrc(lrc);

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Never gonna give you up");
        assert_eq!(lines[0].start_ms, 12340);
        assert_eq!(lines[0].end_ms, Some(15670));
        assert_eq!(lines[1].text, "Never gonna let you down");
        assert_eq!(lines[1].start_ms, 15670);
        assert_eq!(lines[1].end_ms, None);
    }

    #[test]
    fn parse_lrc_timestamp_various_formats() {
        assert_eq!(LrclibProvider::parse_lrc_timestamp("00:12.34"), Some(12340));
        assert_eq!(LrclibProvider::parse_lrc_timestamp("01:05.50"), Some(65500));
        assert_eq!(LrclibProvider::parse_lrc_timestamp("00:00.00"), Some(0));
        assert_eq!(LrclibProvider::parse_lrc_timestamp("00:12"), Some(12000));
        assert_eq!(LrclibProvider::parse_lrc_timestamp("invalid"), None);
        assert_eq!(LrclibProvider::parse_lrc_timestamp(""), None);
    }

    #[test]
    fn parse_lrc_empty_returns_empty() {
        let lines = LrclibProvider::parse_lrc("");
        assert_eq!(lines.len(), 0);

        let lines = LrclibProvider::parse_lrc("[00:00.00]");
        assert_eq!(lines.len(), 0);
    }

    #[test]
    fn track_to_lyrics_plain_only() {
        let track = LrclibTrack {
            id: 42,
            name: Some("Test".to_string()),
            track_name: "Test Song".to_string(),
            artist_name: "Test Artist".to_string(),
            album_name: Some("Test Album".to_string()),
            duration: Some(200.0),
            instrumental: false,
            has_word_sync: None,
            plain_lyrics: Some("Test lyrics".to_string()),
            synced_lyrics: None,
            lyricsfile: None,
        };

        let fingerprint = test_fingerprint();
        let lyrics = LrclibProvider::track_to_lyrics(
            track,
            &fingerprint,
            "title_artist",
            MatchConfidence::TitleArtist,
        );

        assert_eq!(lyrics.sync_level, SyncLevel::None);
        assert_eq!(lyrics.plain, Some("Test lyrics".to_string()));
        assert_eq!(lyrics.lines.len(), 0);
        assert_eq!(lyrics.instrumental, false);
        assert_eq!(lyrics.provider_track_id, Some("42".to_string()));
    }

    #[test]
    fn track_to_lyrics_synced() {
        let track = LrclibTrack {
            id: 42,
            name: Some("Test".to_string()),
            track_name: "Test Song".to_string(),
            artist_name: "Test Artist".to_string(),
            album_name: None,
            duration: None,
            instrumental: false,
            has_word_sync: None,
            plain_lyrics: None,
            synced_lyrics: Some("[00:01.00]Line one\n[00:02.00]Line two".to_string()),
            lyricsfile: None,
        };

        let fingerprint = test_fingerprint();
        let lyrics = LrclibProvider::track_to_lyrics(
            track,
            &fingerprint,
            "title_artist",
            MatchConfidence::TitleArtist,
        );

        assert_eq!(lyrics.sync_level, SyncLevel::Line);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].text, "Line one");
        assert_eq!(lyrics.lines[0].start_ms, 1000);
        assert_eq!(lyrics.lines[0].end_ms, Some(2000));
        assert_eq!(lyrics.lines[1].text, "Line two");
        assert_eq!(lyrics.lines[1].start_ms, 2000);
        assert_eq!(lyrics.lines[1].end_ms, None);
    }

    #[test]
    fn track_to_lyrics_instrumental() {
        let track = LrclibTrack {
            id: 42,
            name: Some("Test".to_string()),
            track_name: "Test Song".to_string(),
            artist_name: "Test Artist".to_string(),
            album_name: None,
            duration: None,
            instrumental: true,
            has_word_sync: None,
            plain_lyrics: None,
            synced_lyrics: Some("[00:01.00]Line one".to_string()),
            lyricsfile: None,
        };

        let fingerprint = test_fingerprint();
        let lyrics = LrclibProvider::track_to_lyrics(
            track,
            &fingerprint,
            "title_artist",
            MatchConfidence::TitleArtist,
        );

        assert_eq!(lyrics.sync_level, SyncLevel::None);
        assert_eq!(lyrics.lines.len(), 0);
        assert_eq!(lyrics.instrumental, true);
    }

    #[test]
    fn validate_search_match_works() {
        let provider = LrclibProvider::new(
            crate::db::Db::new(rusqlite::Connection::open_in_memory().unwrap()),
            reqwest::Client::new(),
        );

        let input = TrackMetadataInput {
            isrc: Some("USUM70824409".to_string()),
            title: "Never Gonna Give You Up".to_string(),
            artist: Some("Rick Astley".to_string()),
            album: Some("Whenever You Need Somebody".to_string()),
            duration_ms: Some(213000),
            version: None,
        };

        // Exact match should pass
        let track = LrclibTrack {
            id: 42,
            name: Some("Never Gonna Give You Up".to_string()),
            track_name: "Never Gonna Give You Up".to_string(),
            artist_name: "Rick Astley".to_string(),
            album_name: Some("Whenever You Need Somebody".to_string()),
            duration: Some(213.0),
            instrumental: false,
            has_word_sync: None,
            plain_lyrics: Some("Test lyrics".to_string()),
            synced_lyrics: None,
            lyricsfile: None,
        };
        assert!(LrclibProvider::validate_search_match(&track, &input));

        // Wrong title should fail
        let track = LrclibTrack {
            id: 43,
            name: Some("Different Song".to_string()),
            track_name: "Different Song".to_string(),
            artist_name: "Rick Astley".to_string(),
            album_name: Some("Whenever You Need Somebody".to_string()),
            duration: Some(213.0),
            instrumental: false,
            has_word_sync: None,
            plain_lyrics: Some("Test lyrics".to_string()),
            synced_lyrics: None,
            lyricsfile: None,
        };
        assert!(!LrclibProvider::validate_search_match(&track, &input));

        // Wrong artist should fail
        let track = LrclibTrack {
            id: 44,
            name: Some("Never Gonna Give You Up".to_string()),
            track_name: "Never Gonna Give You Up".to_string(),
            artist_name: "Different Artist".to_string(),
            album_name: Some("Whenever You Need Somebody".to_string()),
            duration: Some(213.0),
            instrumental: false,
            has_word_sync: None,
            plain_lyrics: Some("Test lyrics".to_string()),
            synced_lyrics: None,
            lyricsfile: None,
        };
        assert!(!LrclibProvider::validate_search_match(&track, &input));

        // Wrong duration (more than 5 seconds off) should fail
        let track = LrclibTrack {
            id: 45,
            name: Some("Never Gonna Give You Up".to_string()),
            track_name: "Never Gonna Give You Up".to_string(),
            artist_name: "Rick Astley".to_string(),
            album_name: Some("Whenever You Need Somebody".to_string()),
            duration: Some(220.0),
            instrumental: false,
            has_word_sync: None,
            plain_lyrics: Some("Test lyrics".to_string()),
            synced_lyrics: None,
            lyricsfile: None,
        };
        assert!(!LrclibProvider::validate_search_match(&track, &input));
    }
}
