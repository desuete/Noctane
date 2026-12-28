use std::{collections::BTreeMap, time::Duration};

use crate::lyrics::work;
use async_trait::async_trait;
use quick_xml::{events::Event, name::ResolveResult, reader::NsReader};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;

use super::isolated::*;
use crate::error::{AppError, AppResult};
use crate::lyrics::{
    matching::build_fingerprint,
    models::{
        LyricLine, LyricWord, MatchConfidence, SyncLevel, TrackFingerprint, TrackMetadataInput,
        UnifiedLyrics,
    },
    provider::{
        ClassifiedLookup, CommercialStatus, FailureKind, LyricsProvider, LyricsProviderConfig,
        LyricsProviderMeta, ProviderFailure, TrackQuery,
    },
};

const NAME: &str = "lrc.red";
const ID: &str = "lrc_red";
const ORIGIN: &str = "https://lrc.red";
const SEARCH_PAGES: usize = 2;
const MAX_LRC_OUTPUT: usize = 2 * 1024 * 1024;

pub(super) struct LrcRed {
    http: Client,
    origin: Url,
}

impl LrcRed {
    fn new(project: &str, contact: &str) -> AppResult<Self> {
        let project_url = Url::parse(project).map_err(|_| invalid("invalid project link"))?;
        if project_url.scheme() != "https"
            || project_url.host().is_none()
            || !contact.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && domain.contains('.') && !contact.contains(char::is_whitespace)
            })
        {
            return Err(invalid(
                "an HTTPS project link and contact email are required",
            ));
        }
        let user_agent = format!(
            "Noctane/{} ({project}; {contact})",
            env!("CARGO_PKG_VERSION")
        );
        Ok(Self {
            http: client(&user_agent)?,
            origin: Url::parse(ORIGIN).expect("fixed lrc.red origin"),
        })
    }

    pub(super) fn for_loopback(base: &str) -> Self {
        Self {
            origin: loopback(base),
            ..Self::new("https://noctane.example", "lyrics@noctane.example").unwrap()
        }
    }

    async fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Response, ProviderFailure> {
        self.http
            .get(
                self.origin
                    .join(path)
                    .expect("fixed path and validated ISRC"),
            )
            .query(params)
            .send()
            .await
            .map_err(|error| network(NAME, error))
    }

    async fn search(
        &self,
        query: &TrackFingerprint,
    ) -> Result<Option<TrackFingerprint>, ProviderFailure> {
        let artist = nonempty(query.artist_normalized.as_deref()).ok_or_else(|| {
            ProviderFailure::invalid_response(invalid("an ISRC or artist and title are required"))
        })?;
        let title = nonempty(Some(&query.title_normalized)).ok_or_else(|| {
            ProviderFailure::invalid_response(invalid("an ISRC or artist and title are required"))
        })?;
        let text = format!("{title} {artist}");
        let mut cursor: Option<String> = None;
        let mut matches = BTreeMap::new();

        for _ in 0..SEARCH_PAGES {
            let mut params = vec![("q", text.as_str())];
            if let Some(after) = &cursor {
                params.push(("after", after));
            }
            let response = self.get("/search.json", &params).await?;
            if response.status() != StatusCode::OK {
                return Err(status_error(NAME, &response));
            }
            let bytes = body(NAME, response).await?;
            let (updated, next) = work::decode(move || {
                let page: Search = json(NAME, &bytes)?;
                for hit in page.hits {
                    if work::stopped() {
                        return Err(work::timeout());
                    }
                    let (id, candidate) =
                        hit.recording().map_err(ProviderFailure::invalid_response)?;
                    if matches
                        .get(&id)
                        .is_some_and(|previous| previous != &candidate)
                    {
                        return Err(ProviderFailure::invalid_response(invalid(
                            "search hits disagree about one recording",
                        )));
                    }
                    matches.insert(id, candidate);
                }
                Ok((matches, page.next))
            })
            .await?;
            matches = updated;
            match next {
                None => {
                    let query = query.clone();
                    return work::decode(move || {
                        let mut eligible = matches
                            .into_values()
                            .filter_map(|recording| {
                                confidence(&query, &recording, false)
                                    .map(|score| (recording, score.rank()))
                            })
                            .collect::<Vec<_>>();
                        eligible.sort_by_key(|(_, rank)| std::cmp::Reverse(*rank));
                        if eligible.len() > 1 && eligible[0].1 == eligible[1].1 {
                            return Err(inconclusive("search matches more than one recording"));
                        }
                        Ok(eligible.into_iter().next().map(|(recording, _)| recording))
                    })
                    .await;
                }
                Some(next) if next.trim().is_empty() || cursor.as_ref() == Some(&next) => {
                    return Err(ProviderFailure::invalid_response(invalid(
                        "invalid or repeated search cursor",
                    )));
                }
                Some(next) => cursor = Some(next),
            }
        }
        Err(inconclusive(
            "search page limit reached before results were exhausted",
        ))
    }

    async fn lookup_recording(&self, query: &TrackFingerprint) -> ClassifiedLookup {
        let requested_id = query_isrc(NAME, query).map_err(ProviderFailure::invalid_response)?;
        let hit = if requested_id.is_none() {
            let Some(hit) = self.search(query).await? else {
                return Ok(None);
            };
            Some(hit)
        } else {
            None
        };
        let id = requested_id
            .as_deref()
            .or_else(|| hit.as_ref().and_then(|hit| hit.isrc.as_deref()))
            .expect("validated requested or matching search ISRC");

        let response = self.get(&format!("/s/{id}.json"), &[]).await?;
        if response.status() == StatusCode::NOT_FOUND {
            if requested_id.is_some() {
                let bytes = body(NAME, response).await?;
                let miss = work::decode(move || json::<Miss>(NAME, &bytes)).await?;
                if miss.error == "No lyrics with that ISRC." {
                    return Ok(None);
                }
            }
            return Err(inconclusive(
                "HTTP 404: recording metadata lookup inconclusive",
            ));
        }
        if response.status() != StatusCode::OK {
            return Err(status_error(NAME, &response));
        }
        let bytes = body(NAME, response).await?;
        let (actual_id, recording) = work::decode(move || {
            json::<Track>(NAME, &bytes)?
                .recording()
                .map_err(ProviderFailure::invalid_response)
        })
        .await?;
        if actual_id != id
            || hit
                .as_ref()
                .is_some_and(|hit| confidence(hit, &recording, false).is_none())
        {
            return Err(ProviderFailure::invalid_response(invalid(
                "canonical metadata conflicts with the selected recording",
            )));
        }
        let confidence =
            confidence(query, &recording, requested_id.is_some()).ok_or_else(|| {
                ProviderFailure::invalid_response(invalid(
                    "canonical metadata conflicts with the request",
                ))
            })?;

        for extension in ["ttml", "lyricsfile.yaml", "lrc"] {
            let response = self.get(&format!("/s/{id}.{extension}"), &[]).await?;
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            if response.status() != StatusCode::OK {
                return Err(status_error(NAME, &response));
            }
            let bytes = body(NAME, response).await?;
            let recording = recording.clone();
            let request = query.clone();
            let parsed = work::decode(move || {
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    ProviderFailure::invalid_response(invalid("lyrics are not UTF-8"))
                })?;
                let parsed = match extension {
                    "ttml" => parse_ttml(text),
                    "lyricsfile.yaml" => parse_lyricsfile(text, &recording, &request),
                    _ => parse_lrc(text, &recording, &request),
                }
                .map_err(ProviderFailure::invalid_response)?;
                Ok(parsed.map(|mut lyrics| {
                    order_lines(&mut lyrics.lines);
                    lyrics
                }))
            })
            .await?;
            if let Some(parsed) = parsed {
                return Ok(Some(UnifiedLyrics {
                    fingerprint: query.clone(),
                    provider: ID.to_owned(),
                    provider_track_id: Some(actual_id),
                    sync_level: parsed.level(),
                    match_confidence: confidence,
                    matching_method: matching_method(confidence).to_owned(),
                    plain: parsed.plain,
                    lines: parsed.lines,
                    instrumental: parsed.instrumental,
                    language: parsed.language,
                    attribution: Some(format!("{NAME} ({ORIGIN})")),
                    fetched_at: chrono::Utc::now().timestamp(),
                    ttl_seconds: None,
                }));
            }
        }
        Err(inconclusive(
            "no supported lyric representation for the verified recording",
        ))
    }
}

#[async_trait]
impl LyricsProvider for LrcRed {
    fn meta(&self) -> LyricsProviderMeta {
        LyricsProviderMeta {
            id: ID,
            name: NAME,
            max_sync_level: SyncLevel::Word,
            commercial_status: CommercialStatus::Unknown,
            requires_key: false,
            legal_note: Some("Credit and link to lrc.red wherever its lyrics are shown."),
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
        tokio::time::timeout(TIMEOUT, self.lookup_recording(&query.fingerprint))
            .await
            .map_err(|_| {
                ProviderFailure::new(
                    FailureKind::Timeout,
                    AppError::Network(format!("{NAME}: lookup timed out")),
                )
            })?
    }
}

fn invalid(message: &str) -> AppError {
    AppError::Provider(format!("{NAME}: {message}"))
}

fn inconclusive(message: &str) -> ProviderFailure {
    ProviderFailure::new(FailureKind::Inconclusive, invalid(message))
}

#[derive(Deserialize)]
struct Search {
    hits: Vec<Track>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next: Option<String>,
}

#[derive(Deserialize)]
struct Track {
    isrc: String,
    title: String,
    artist: String,
    album: Option<String>,
    duration: Option<f64>,
}

#[derive(Deserialize)]
struct Miss {
    error: String,
}

impl Track {
    fn recording(self) -> AppResult<(String, TrackFingerprint)> {
        let id = canonical_isrc(&self.isrc).ok_or_else(|| invalid("invalid recording ISRC"))?;
        let duration_ms = self
            .duration
            .map(|seconds| {
                Duration::try_from_secs_f64(seconds)
                    .ok()
                    .and_then(|duration| u64::try_from(duration.as_millis()).ok())
                    .ok_or_else(|| invalid("invalid recording duration"))
            })
            .transpose()?;
        let fingerprint = build_fingerprint(&TrackMetadataInput {
            isrc: Some(id.clone()),
            title: self.title,
            artist: Some(self.artist),
            album: self.album,
            duration_ms,
            version: None,
        });
        if fingerprint.title_normalized.is_empty()
            || nonempty(fingerprint.artist_normalized.as_deref()).is_none()
        {
            return Err(invalid("incomplete recording metadata"));
        }
        Ok((id, fingerprint))
    }
}

#[derive(Default)]
struct Lyrics {
    lines: Vec<LyricLine>,
    plain: Option<String>,
    instrumental: bool,
    language: Option<String>,
}

impl Lyrics {
    fn level(&self) -> SyncLevel {
        if self.lines.iter().any(|line| !line.words.is_empty()) {
            SyncLevel::Word
        } else if !self.lines.is_empty() {
            SyncLevel::Line
        } else {
            SyncLevel::None
        }
    }
}

fn line(text: String, start_ms: u64, end_ms: Option<u64>, words: Vec<LyricWord>) -> LyricLine {
    LyricLine {
        id: String::new(),
        text,
        start_ms,
        end_ms,
        words,
    }
}

fn word(text: String, start_ms: u64, end_ms: u64) -> LyricWord {
    LyricWord {
        id: String::new(),
        text,
        start_ms,
        end_ms,
        syllables: Vec::new(),
    }
}

#[derive(Deserialize)]
struct Lyricsfile {
    metadata: FileMetadata,
    #[serde(default)]
    lines: Vec<FileLine>,
    plain: Option<String>,
}

#[derive(Deserialize)]
struct FileMetadata {
    title: String,
    artist: String,
    album: Option<String>,
    duration_ms: Option<u64>,
    offset_ms: Option<i64>,
    language: Option<String>,
    #[serde(default)]
    instrumental: bool,
}

#[derive(Deserialize)]
struct FileLine {
    text: String,
    start_ms: u64,
    end_ms: Option<u64>,
    #[serde(default)]
    words: Vec<FileWord>,
}

#[derive(Deserialize)]
struct FileWord {
    text: String,
    start_ms: u64,
    end_ms: Option<u64>,
}

fn parse_lyricsfile(
    input: &str,
    recording: &TrackFingerprint,
    query: &TrackFingerprint,
) -> AppResult<Option<Lyrics>> {
    let opts = serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_documents: 1,
            max_aliases: 0,
            max_anchors: 0,
            max_depth: 16,
            max_events: 100_000,
        },
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        reject_unsupported_tags: true,
    };
    let envelope: serde_json::Value = serde_saphyr::from_str_with_options(input, opts)
        .map_err(|error| invalid(&format!("malformed Lyricsfile YAML: {error}")))?;
    let Some(version) = envelope.get("version").and_then(serde_json::Value::as_str) else {
        return Err(invalid("Lyricsfile version must be a string"));
    };
    if version != "1.0" {
        return Ok(None);
    }
    let file: Lyricsfile = serde_json::from_value(envelope)
        .map_err(|error| invalid(&format!("malformed Lyricsfile: {error}")))?;
    let meta = file.metadata;
    let fingerprint = build_fingerprint(&TrackMetadataInput {
        isrc: recording.isrc.clone(),
        title: meta.title,
        artist: Some(meta.artist),
        album: meta.album,
        duration_ms: meta.duration_ms,
        version: None,
    });
    check_format_identity(recording, query, &fingerprint)?;
    if meta.offset_ms.is_some_and(|offset| offset != 0) {
        return Ok(None);
    }

    let plain = file.plain.filter(|plain| !plain.trim().is_empty());
    if meta.instrumental && (plain.is_some() || !file.lines.is_empty()) {
        return Err(invalid("instrumental Lyricsfile contains lyrics"));
    }
    let mut lines = Vec::new();
    for cue in file.lines {
        work::checkpoint()?;
        if cue.end_ms.is_some_and(|end| end < cue.start_ms) {
            return Err(invalid("invalid Lyricsfile line interval"));
        }
        let mut words = Vec::new();
        let mut missing_end = false;
        for token in cue.words {
            if token.start_ms < cue.start_ms
                || cue.end_ms.is_some_and(|end| token.start_ms > end)
                || token.end_ms.is_some_and(|end| {
                    end < token.start_ms || cue.end_ms.is_some_and(|line_end| end > line_end)
                })
            {
                return Err(invalid("invalid Lyricsfile word interval"));
            }
            if token.text.trim().is_empty() {
                continue;
            }
            if let Some(end) = token.end_ms {
                words.push(word(token.text, token.start_ms, end));
            } else {
                missing_end = true;
            }
        }
        if missing_end {
            words.clear();
        }
        lines.push(line(cue.text, cue.start_ms, cue.end_ms, words));
    }
    if !meta.instrumental
        && plain.is_none()
        && !lines.iter().any(|line| !line.text.trim().is_empty())
    {
        return Err(invalid("empty non-instrumental Lyricsfile"));
    }
    Ok(Some(Lyrics {
        lines,
        plain,
        instrumental: meta.instrumental,
        language: meta.language,
    }))
}

fn check_format_identity(
    recording: &TrackFingerprint,
    query: &TrackFingerprint,
    embedded: &TrackFingerprint,
) -> AppResult<()> {
    for expected in [recording, query] {
        let mut expected = expected.clone();
        // The lyric resource inherits the ISRC from the verified endpoint.
        expected.isrc.clone_from(&recording.isrc);
        if confidence(&expected, embedded, false).is_none() {
            return Err(invalid("lyric metadata conflicts with the recording"));
        }
    }
    Ok(())
}

fn decimal_seconds(text: &str) -> Option<u64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || text.ends_with('.')
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.len() > 3
    {
        return None;
    }
    let ms = match fraction.len() {
        0 => 0,
        width => fraction
            .parse::<u64>()
            .ok()?
            .checked_mul(10_u64.pow(3 - width as u32))?,
    };
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1_000)?
        .checked_add(ms)
}

fn lrc_timestamp(text: &str) -> Option<u64> {
    let (minutes, seconds) = text.split_once(':')?;
    if minutes.is_empty() || !minutes.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let seconds = decimal_seconds(seconds)?;
    (seconds < 60_000).then_some(())?;
    minutes
        .parse::<u64>()
        .ok()?
        .checked_mul(60_000)?
        .checked_add(seconds)
}

fn checked_lrc_output_bytes(used: usize, text_bytes: usize, timestamps: usize) -> AppResult<usize> {
    std::mem::size_of::<LyricLine>()
        .checked_add(text_bytes)
        .and_then(|cue_bytes| cue_bytes.checked_mul(timestamps))
        .and_then(|row_bytes| used.checked_add(row_bytes))
        .filter(|&total| total <= MAX_LRC_OUTPUT)
        .ok_or_else(|| invalid("expanded LRC output exceeds the 2 MiB budget"))
}

fn parse_lrc(
    input: &str,
    recording: &TrackFingerprint,
    query: &TrackFingerprint,
) -> AppResult<Option<Lyrics>> {
    let mut cues = Vec::new();
    let mut output_bytes = 0;
    let mut metadata = TrackMetadataInput {
        isrc: recording.isrc.clone(),
        title: String::new(),
        artist: None,
        album: None,
        duration_ms: None,
        version: None,
    };
    let mut unsupported = false;

    for row in input.trim_start_matches('\u{feff}').lines().map(str::trim) {
        work::checkpoint()?;
        if row.is_empty() {
            continue;
        }
        let mut tail = row;
        let mut starts = Vec::new();
        while let Some(rest) = tail.strip_prefix('[') {
            let (tag, after) = rest
                .split_once(']')
                .ok_or_else(|| invalid("unclosed LRC tag"))?;
            if let Some(start) = lrc_timestamp(tag) {
                starts.push(start);
                tail = after;
                if !after.starts_with('[')
                    || !after
                        .as_bytes()
                        .get(1)
                        .is_some_and(|byte| byte.is_ascii_digit())
                {
                    break;
                }
                continue;
            }
            let (key, value) = tag
                .split_once(':')
                .ok_or_else(|| invalid("malformed LRC tag"))?;
            if !starts.is_empty() || !after.trim().is_empty() {
                return Err(invalid("malformed LRC timestamp"));
            }
            match key {
                "ti" if metadata.title.is_empty() => metadata.title = value.to_owned(),
                "ar" if metadata.artist.is_none() => metadata.artist = Some(value.to_owned()),
                "al" if metadata.album.is_none() => metadata.album = Some(value.to_owned()),
                "length" if metadata.duration_ms.is_none() => {
                    metadata.duration_ms =
                        Some(lrc_timestamp(value).ok_or_else(|| invalid("invalid LRC duration"))?);
                }
                "by" | "re" | "ve" => {}
                "offset" => {
                    unsupported |= value
                        .parse::<i64>()
                        .map_err(|_| invalid("invalid LRC offset"))?
                        != 0;
                }
                _ => return Err(invalid("invalid or duplicate LRC tag")),
            }
            tail = after;
            break;
        }
        if starts.is_empty() && !tail.trim().is_empty() {
            return Err(invalid("un-timestamped line in timed LRC"));
        }
        // A single row can repeat its text once per timestamp.
        output_bytes = checked_lrc_output_bytes(output_bytes, tail.len(), starts.len())?;
        cues.extend(
            starts
                .into_iter()
                .map(|start| line(tail.to_owned(), start, None, Vec::new())),
        );
    }

    check_format_identity(recording, query, &build_fingerprint(&metadata))?;
    if unsupported {
        return Ok(None);
    }
    if !cues.iter().any(|line| !line.text.trim().is_empty()) {
        return Err(invalid("empty timed LRC"));
    }
    Ok(Some(Lyrics {
        lines: cues,
        ..Lyrics::default()
    }))
}

const TTML: &str = "http://www.w3.org/ns/ttml";
const LRC_TTML: &str = "http://lrc.red/lyric-ttml-internal";
const XML: &str = "http://www.w3.org/XML/1998/namespace";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Element {
    Root,
    Head,
    Body,
    Div,
    Paragraph,
    Span,
    Other,
}

struct Cue {
    text: String,
    start: Option<u64>,
    end: Option<u64>,
}

fn xml_error(error: impl std::fmt::Display) -> AppError {
    invalid(&format!("malformed TTML: {error}"))
}

fn ttml_time(value: &str) -> Option<u64> {
    let value = value.trim();
    if let Some((hours, rest)) = value.split_once(':') {
        if hours.is_empty() || !hours.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let (minutes, _) = rest.split_once(':')?;
        if minutes.parse::<u64>().ok()? >= 60 {
            return None;
        }
        return hours
            .parse::<u64>()
            .ok()?
            .checked_mul(3_600_000)?
            .checked_add(lrc_timestamp(rest)?);
    }
    if let Some(milliseconds) = value.strip_suffix("ms") {
        return milliseconds
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| milliseconds.parse().ok())
            .flatten();
    }
    decimal_seconds(value.strip_suffix('s').unwrap_or(value))
}

fn parse_ttml(input: &str) -> AppResult<Option<Lyrics>> {
    let mut reader = NsReader::from_str(input);
    reader.config_mut().expand_empty_elements = true;
    reader.config_mut().check_comments = true;
    let mut stack = Vec::new();
    let mut seen_root = false;
    let mut seen_body = false;
    let mut unsupported = false;
    let mut timing = None;
    let mut lyrics = Lyrics::default();
    let mut plain = Vec::new();
    let mut paragraph: Option<Cue> = None;
    let mut token: Option<Cue> = None;
    let mut words = Vec::new();

    loop {
        work::checkpoint()?;
        let event = reader.read_event().map_err(xml_error)?;
        let text = match event {
            Event::Start(start) => {
                if stack.len() >= 32 {
                    return Err(xml_error("element nesting exceeds 32 levels"));
                }
                let (namespace, local) = reader.resolver().resolve_element(start.name());
                if matches!(namespace, ResolveResult::Unknown(_)) {
                    return Err(xml_error("unbound element prefix"));
                }
                let kind = if matches!(namespace, ResolveResult::Bound(ns) if ns.as_ref() == TTML) {
                    match local.as_ref() {
                        "tt" => Element::Root,
                        "head" => Element::Head,
                        "body" => Element::Body,
                        "div" => Element::Div,
                        "p" => Element::Paragraph,
                        "span" => Element::Span,
                        _ => Element::Other,
                    }
                } else {
                    Element::Other
                };
                let parent = stack.last().copied();
                if parent.is_none() {
                    if seen_root || kind != Element::Root {
                        return Err(xml_error("expected exactly one namespaced tt root"));
                    }
                    seen_root = true;
                }
                let mut begin = None;
                let mut end = None;
                for attr in start.attributes() {
                    let attr = attr.map_err(xml_error)?;
                    let (ns, name) = reader.resolver().resolve_attribute(attr.key);
                    if matches!(ns, ResolveResult::Unknown(_)) {
                        return Err(xml_error("unbound attribute prefix"));
                    }
                    let value = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map_err(xml_error)?;
                    match (ns, name.as_ref()) {
                        (ResolveResult::Bound(ns), "timing")
                            if ns.as_ref() == LRC_TTML && kind == Element::Root =>
                        {
                            timing = Some(value.into_owned());
                        }
                        (ResolveResult::Bound(ns), "lang")
                            if ns.as_ref() == XML && kind == Element::Root =>
                        {
                            lyrics.language = Some(value.into_owned());
                        }
                        (ResolveResult::Unbound, key @ ("begin" | "end"))
                            if matches!(
                                kind,
                                Element::Body | Element::Div | Element::Paragraph | Element::Span
                            ) =>
                        {
                            let parsed = ttml_time(&value);
                            if parsed.is_none() {
                                if value.ends_with('f')
                                    || value.ends_with('t')
                                    || value.matches(':').count() == 3
                                {
                                    unsupported = true;
                                } else {
                                    return Err(xml_error("invalid time expression"));
                                }
                            }
                            if key == "begin" {
                                begin = parsed;
                            } else {
                                end = parsed;
                            }
                        }
                        (ResolveResult::Unbound, "dur" | "timeContainer") => unsupported = true,
                        (
                            ResolveResult::Bound(_),
                            "timeBase" | "frameRate" | "tickRate" | "role",
                        ) if kind != Element::Head && !stack.contains(&Element::Head) => {
                            unsupported = true;
                        }
                        _ => {}
                    }
                }
                if begin.zip(end).is_some_and(|(start, end)| end < start) {
                    return Err(xml_error("reversed interval"));
                }
                match (parent, kind) {
                    _ if stack.contains(&Element::Head) => {}
                    (None, Element::Root) | (Some(Element::Root), Element::Head) => {}
                    (Some(Element::Root), Element::Body) if !seen_body => seen_body = true,
                    (Some(Element::Body | Element::Div), Element::Div) => {}
                    (Some(Element::Body | Element::Div), Element::Paragraph) => {
                        paragraph = Some(Cue {
                            text: String::new(),
                            start: begin,
                            end,
                        });
                    }
                    (Some(Element::Paragraph), Element::Span) => {
                        token = Some(Cue {
                            text: String::new(),
                            start: begin,
                            end,
                        });
                    }
                    // shortcut: the observed lrc.red profile has flat timed spans, extend when nested grouping is verified.
                    _ => unsupported = true,
                }
                stack.push(kind);
                continue;
            }
            Event::End(_) => {
                let kind = stack
                    .pop()
                    .ok_or_else(|| xml_error("unexpected closing tag"))?;
                if kind == Element::Span && stack.last() == Some(&Element::Paragraph) {
                    if let Some(cue) = token.take() {
                        if let (Some(start), Some(end)) = (cue.start, cue.end) {
                            if !cue.text.trim().is_empty() {
                                words.push(word(cue.text, start, end));
                            }
                        } else if cue.start.is_some() || cue.end.is_some() {
                            unsupported = true;
                        }
                    }
                }
                if kind == Element::Paragraph
                    && matches!(stack.last(), Some(Element::Div | Element::Body))
                {
                    if let Some(cue) = paragraph.take() {
                        let tokens = std::mem::take(&mut words);
                        if !cue.text.trim().is_empty() {
                            plain.push(cue.text.clone());
                            if let Some(start) = cue.start {
                                if tokens.iter().any(|token| {
                                    token.start_ms < start
                                        || cue.end.is_some_and(|end| token.end_ms > end)
                                }) {
                                    return Err(xml_error("word outside its line interval"));
                                }
                                lyrics.lines.push(line(cue.text, start, cue.end, tokens));
                            } else if cue.end.is_some() || !tokens.is_empty() {
                                unsupported = true;
                            }
                        }
                    }
                }
                continue;
            }
            Event::Text(text) => text.xml10_content().into_owned(),
            Event::CData(text) => text.xml10_content().into_owned(),
            Event::GeneralRef(reference) => {
                if let Some(character) = reference.resolve_char_ref().map_err(xml_error)? {
                    character.to_string()
                } else {
                    let entity = reference.xml10_content();
                    quick_xml::escape::resolve_xml_entity(&entity)
                        .ok_or_else(|| xml_error("unrecognized entity"))?
                        .to_owned()
                }
            }
            Event::DocType(_) => return Err(xml_error("DOCTYPE is forbidden")),
            Event::Eof => break,
            _ => continue,
        };
        if let Some(cue) = &mut paragraph {
            cue.text.push_str(&text);
            if let Some(token) = &mut token {
                token.text.push_str(&text);
            }
        } else if !text.trim().is_empty() {
            if stack.is_empty() {
                return Err(xml_error("text outside document root"));
            }
            if !stack.contains(&Element::Head) {
                unsupported = true;
            }
        }
    }

    if !stack.is_empty() || !seen_root || !seen_body {
        return Err(xml_error("incomplete document"));
    }
    if unsupported {
        return Ok(None);
    }
    match timing.as_deref() {
        Some("None") if lyrics.lines.is_empty() => {}
        Some("Line") if lyrics.level() == SyncLevel::Line && lyrics.lines.len() == plain.len() => {}
        Some("Word") if lyrics.level() == SyncLevel::Word && lyrics.lines.len() == plain.len() => {}
        Some("None" | "Line" | "Word") => {
            return Err(xml_error("timing does not match the advertised level"))
        }
        _ => return Ok(None),
    }
    if plain.is_empty() {
        return Err(invalid("empty TTML lyrics"));
    }
    lyrics.plain = Some(plain.join("\n"));
    Ok(Some(lyrics))
}

#[test]
fn metadata_and_fixed_origin() {
    let provider = LrcRed::new("https://noctane.example", "lyrics@noctane.example").unwrap();
    let config = LyricsProviderConfig {
        enabled: false,
        api_key: None,
        base_url: "https://example.invalid".to_owned(),
        timeout_seconds: 900,
    };
    assert_eq!(provider.origin.as_str(), "https://lrc.red/");
    assert_eq!(provider.meta().commercial_status, CommercialStatus::Unknown);
    assert_eq!(provider.meta().max_sync_level, SyncLevel::Word);
    assert!(!provider.meta().requires_key);
    assert!(!provider.is_usable(&config));
    assert!(LrcRed::new("http://noctane.example", "lyrics@noctane.example").is_err());
    assert!(LrcRed::new("https://noctane.example", "missing-contact").is_err());
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use mockito::{Matcher, Server};
    use serde_json::{json, Value};
    use tokio::io::AsyncWriteExt;

    const META: &str = "/s/ZZABC2300001.json";
    const TTML_PATH: &str = "/s/ZZABC2300001.ttml";
    const YAML_PATH: &str = "/s/ZZABC2300001.lyricsfile.yaml";
    const LRC_PATH: &str = "/s/ZZABC2300001.lrc";
    const UA: &str = concat!(
        "Noctane/",
        env!("CARGO_PKG_VERSION"),
        " (https://noctane.example; lyrics@noctane.example)"
    );
    // The top-level metadata, flat absolute-second spans, and timed LRC tags
    // are based on the lrc.red API page's example ISRC GBAYE9200070.
    const TTML_WORDS: &str = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:lrc="http://lrc.red/lyric-ttml-internal"
            xmlns:ttm="http://www.w3.org/ns/ttml#metadata" lrc:timing="Word" xml:lang="en">
        <head><metadata><ttm:agent xml:id="v"><ttm:name>Fixture</ttm:name></ttm:agent></metadata></head>
        <body><div begin="0.000" end="4.250" lrc:songPart="verse">
            <p begin="2.500" end="4.250" ttm:agent="v"><span begin="2.500" end="4.250">Later</span></p>
            <p begin="0.000" end="2.600"><span begin="0.000" end="1.200">Zero &amp; </span><span begin="1.100" end="2.600">one</span></p>
        </div></body></tt>"#;
    const TIMED_LRC: &str = "[ti:Test Track]\n[ar:Test Artist]\n[al:Test Album]\n[length:03:20]\n[00:02.5]Later\n[00:01.5][00:01.500]Repeated\n[00:01.50]Same time\n[00:01.60]\n";
    const YAML_PLAIN: &str = "version: '1.0'\nmetadata: { title: Test Track, artist: Test Artist, language: en }\nplain: |\n  Untimed\n\n  Verse\n";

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

    fn track(id: &str) -> Value {
        json!({"title":"Test Track","artist":"Test Artist","album":"Test Album","duration":200.123,"isrc":id})
    }

    fn page(hits: Vec<Value>, next: Option<&str>) -> String {
        json!({"hits":hits,"next":next}).to_string()
    }

    fn get(server: &mut Server, path: &str) -> mockito::Mock {
        server
            .mock("GET", path)
            .match_header("user-agent", UA)
            .match_header("x-client-id", Matcher::Missing)
            .match_header("authorization", Matcher::Missing)
    }

    fn search(server: &mut Server, after: Option<&str>) -> mockito::Mock {
        let q = "q=test+track+test+artist";
        let mock = get(server, "/search.json");
        match after {
            None => mock.match_query(q),
            Some(cursor) => {
                let expected = url::form_urlencoded::Serializer::new(q.to_owned())
                    .append_pair("after", cursor)
                    .finish();
                mock.match_query(expected.as_str())
            }
        }
    }

    async fn canonical(server: &mut Server) -> mockito::Mock {
        get(server, META)
            .with_status(200)
            .with_body(track("ZZABC2300001").to_string())
            .create_async()
            .await
    }

    #[tokio::test]
    async fn direct_isrc_skips_search_and_normalizes_provider_ttml() {
        let mut server = Server::new_async().await;
        let unexpected = server
            .mock("GET", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let meta = canonical(&mut server).await;
        let lyrics = get(&mut server, TTML_PATH)
            .with_status(200)
            .with_body(TTML_WORDS)
            .create_async()
            .await;
        let resolved = LrcRed::for_loopback(&server.url())
            .lookup(&Client::new(), &query(Some("zz-abc-23-00001")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolved.match_confidence, MatchConfidence::ExactIsrc);
        assert_eq!(resolved.matching_method, "isrc");
        assert_eq!(resolved.provider_track_id.as_deref(), Some("ZZABC2300001"));
        assert_eq!(
            resolved.attribution.as_deref(),
            Some("lrc.red (https://lrc.red)")
        );
        assert_eq!(resolved.language.as_deref(), Some("en"));
        assert_eq!(resolved.sync_level, SyncLevel::Word);
        assert_eq!(resolved.lines[0].text, "Zero & one");
        assert_eq!(resolved.lines[0].start_ms, 0);
        assert_eq!(resolved.lines[0].end_ms, Some(2600));
        assert_eq!(resolved.lines[1].start_ms, 2500);
        assert_eq!(
            resolved.lines[0]
                .words
                .iter()
                .map(|word| (word.start_ms, word.end_ms, word.syllables.len()))
                .collect::<Vec<_>>(),
            [(0, 1200, 0), (1100, 2600, 0)]
        );
        for mock in [unexpected, meta, lyrics] {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn follows_opaque_cursor_and_bounds_format_fallback() {
        let mut server = Server::new_async().await;
        let mut other = Server::new_async().await;
        let outside = other
            .mock("GET", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let cursor = format!("{}/outside?a=1&b=2", other.url());
        let first = search(&mut server, None)
            .with_status(200)
            .with_body(page(vec![track("ZZABC2300001")], Some(&cursor)))
            .create_async()
            .await;
        let second = search(&mut server, Some(&cursor))
            .with_status(200)
            .with_body(page(vec![track("ZZABC2300001")], None))
            .create_async()
            .await;
        let meta = canonical(&mut server).await;
        let ttml = get(&mut server, TTML_PATH)
            .with_status(404)
            .create_async()
            .await;
        let yaml = get(&mut server, YAML_PATH)
            .with_status(200)
            .with_body("version: '2.0'\n")
            .create_async()
            .await;
        let lrc = get(&mut server, LRC_PATH)
            .with_status(200)
            .with_body(TIMED_LRC)
            .create_async()
            .await;
        let found = LrcRed::for_loopback(&server.url())
            .lookup(&Client::new(), &query(None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.match_confidence, MatchConfidence::TitleArtistDuration);
        assert_eq!(found.sync_level, SyncLevel::Line);
        assert_eq!(
            found
                .lines
                .iter()
                .map(|line| (line.start_ms, line.end_ms, line.text.as_str()))
                .collect::<Vec<_>>(),
            [
                (1500, None, "Repeated"),
                (1500, None, "Repeated"),
                (1500, None, "Same time"),
                (1600, None, ""),
                (2500, None, "Later")
            ]
        );
        for mock in [first, second, meta, ttml, yaml, lrc, outside] {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn ttml_line_and_untimed_profiles_and_duration_boundary() {
        let mut server = Server::new_async().await;
        let api = LrcRed::for_loopback(&server.url());
        let client = Client::new();
        let mut metadata = track("ZZABC2300001");
        metadata["duration"] = json!(203.123);
        for (profile, paragraph, sync) in [
            (
                "Line",
                r#"<p begin="0.500" end="2.000">Line</p>"#,
                SyncLevel::Line,
            ),
            ("None", "<p>Line</p>", SyncLevel::None),
        ] {
            let meta = get(&mut server, META)
                .with_status(200)
                .with_body(metadata.to_string())
                .create_async()
                .await;
            let ttml = format!(
                r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:lrc="http://lrc.red/lyric-ttml-internal" lrc:timing="{profile}"><body>{paragraph}</body></tt>"#
            );
            let result = get(&mut server, TTML_PATH)
                .with_status(200)
                .with_body(ttml)
                .create_async()
                .await;
            let found = api
                .lookup(&client, &query(Some("ZZABC2300001")))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(found.match_confidence, MatchConfidence::ExactIsrc);
            assert_eq!(found.sync_level, sync);
            assert!(!found.instrumental);
            assert_eq!(found.plain.as_deref(), Some("Line"));
            if sync == SyncLevel::Line {
                assert_eq!(
                    (found.lines[0].start_ms, found.lines[0].end_ms),
                    (500, Some(2_000))
                );
            } else {
                assert!(found.lines.is_empty());
            }
            meta.assert_async().await;
            result.assert_async().await;
        }
    }

    #[tokio::test]
    async fn format_absences_do_not_turn_a_verified_recording_into_a_miss() {
        let mut server = Server::new_async().await;
        let meta = canonical(&mut server).await;
        let ttml = get(&mut server, TTML_PATH)
            .with_status(404)
            .create_async()
            .await;
        let yaml = get(&mut server, YAML_PATH)
            .with_status(404)
            .create_async()
            .await;
        let lrc = get(&mut server, LRC_PATH)
            .with_status(404)
            .create_async()
            .await;
        assert!(matches!(LrcRed::for_loopback(&server.url())
            .lookup(&Client::new(), &query(Some("ZZABC2300001"))).await,
            Err(AppError::Provider(message)) if message.contains("no supported lyric representation")));
        for mock in [meta, ttml, yaml, lrc] {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn verified_misses_and_inconclusive_searches_keep_distinct_outcomes() {
        let mut server = Server::new_async().await;
        let api = LrcRed::for_loopback(&server.url());
        let client = Client::new();
        let miss = get(&mut server, META)
            .with_status(404)
            .with_body(r#"{"error":"No lyrics with that ISRC."}"#)
            .create_async()
            .await;
        let no_hit = search(&mut server, None)
            .with_status(200)
            .with_body(page(vec![], None))
            .create_async()
            .await;
        assert!(api
            .lookup(&client, &query(Some("ZZABC2300001")))
            .await
            .unwrap()
            .is_none());
        assert!(api.lookup(&client, &query(None)).await.unwrap().is_none());
        miss.assert_async().await;
        no_hit.assert_async().await;
        drop((miss, no_hit));

        let unexpected = get(&mut server, META).expect(0).create_async().await;
        for next in ["cursor", "different"] {
            let first = search(&mut server, None)
                .with_status(200)
                .with_body(page(vec![], Some("cursor")))
                .create_async()
                .await;
            let second = search(&mut server, Some("cursor"))
                .with_status(200)
                .with_body(page(vec![track("ZZABC2300001")], Some(next)))
                .create_async()
                .await;
            assert!(
                matches!(api.lookup(&client, &query(None)).await, Err(AppError::Provider(message))
                if message.contains("cursor") || message.contains("page limit"))
            );
            first.assert_async().await;
            second.assert_async().await;
        }
        let tied = search(&mut server, None)
            .with_status(200)
            .with_body(page(
                vec![track("ZZABC2300001"), track("ZZABC2300002")],
                None,
            ))
            .create_async()
            .await;
        assert!(
            matches!(api.lookup(&client, &query(None)).await, Err(AppError::Provider(message)) if message.contains("more than one"))
        );
        tied.assert_async().await;
        unexpected.assert_async().await;
    }

    #[tokio::test]
    async fn wrong_or_conflicting_recording_never_reaches_lyrics() {
        let mut server = Server::new_async().await;
        let api = LrcRed::for_loopback(&server.url());
        let client = Client::new();
        let no_lyrics = get(&mut server, TTML_PATH).expect(0).create_async().await;
        let mut version = track("ZZABC2300001");
        version["title"] = json!("Test Track (Live)");
        let mut far = track("ZZABC2300001");
        far["duration"] = json!(203.124);
        for value in [
            track("ZZABC2300002"),
            version,
            far,
            json!({"track": track("ZZABC2300001")}),
        ] {
            let mock = get(&mut server, META)
                .with_status(200)
                .with_body(value.to_string())
                .create_async()
                .await;
            assert!(matches!(
                api.lookup(&client, &query(Some("ZZABC2300001"))).await,
                Err(AppError::Provider(_))
            ));
            mock.assert_async().await;
        }
        let mut duplicate = track("ZZABC2300001");
        duplicate["album"] = json!("Different Release");
        let mock = search(&mut server, None)
            .with_status(200)
            .with_body(page(vec![track("ZZABC2300001"), duplicate], None))
            .create_async()
            .await;
        assert!(
            matches!(api.lookup(&client, &query(None)).await, Err(AppError::Provider(message)) if message.contains("disagree"))
        );
        mock.assert_async().await;
        no_lyrics.assert_async().await;
    }

    #[tokio::test]
    async fn lyricsfile_preserves_plain_line_word_and_instrumental_profiles() {
        let mut server = Server::new_async().await;
        let api = LrcRed::for_loopback(&server.url());
        let client = Client::new();
        let word_profile = "version: '1.0'\nmetadata: {title: Test Track, artist: Test Artist}\nlines:\n  - {text: later, start_ms: 2000, end_ms: 3000}\n  - text: Zero and one\n    start_ms: 0\n    words:\n      - {text: one, start_ms: 350, end_ms: 560}\n      - {text: 'Zero and ', start_ms: 0, end_ms: 350}\n      - {text: ' ', start_ms: 560}\n";
        let line_profile = "version: '1.0'\nmetadata: {title: Test Track, artist: Test Artist}\nlines:\n  - text: line\n    start_ms: 1000\n    words: [{text: line, start_ms: 1000}]\n";
        let blank_words = "version: '1.0'\nmetadata: {title: Test Track, artist: Test Artist}\nlines:\n  - text: line\n    start_ms: 1000\n    words: [{text: '', start_ms: 1000, end_ms: 1200}, {text: '   ', start_ms: 1200, end_ms: 1400}]\n";
        let instrumental = "version: '1.0'\nmetadata: {title: Test Track, artist: Test Artist, instrumental: true}\n";
        for (text, level, instrumental) in [
            (YAML_PLAIN, SyncLevel::None, false),
            (word_profile, SyncLevel::Word, false),
            (line_profile, SyncLevel::Line, false),
            (blank_words, SyncLevel::Line, false),
            (instrumental, SyncLevel::None, true),
        ] {
            let meta = canonical(&mut server).await;
            let ttml = get(&mut server, TTML_PATH)
                .with_status(404)
                .create_async()
                .await;
            let yaml = get(&mut server, YAML_PATH)
                .with_status(200)
                .with_body(text)
                .create_async()
                .await;
            let found = api
                .lookup(&client, &query(Some("ZZABC2300001")))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(found.sync_level, level);
            assert_eq!(found.instrumental, instrumental);
            match level {
                SyncLevel::Word => {
                    assert_eq!(found.lines[0].start_ms, 0);
                    assert_eq!(found.lines[0].end_ms, None);
                    assert_eq!(found.lines[0].words.len(), 2);
                    assert_eq!(found.lines[0].words[0].text, "Zero and ");
                    assert_eq!(found.lines[0].words[1].end_ms, 560);
                }
                SyncLevel::Line => {
                    assert_eq!(found.lines[0].start_ms, 1000);
                    assert!(found.lines[0].words.is_empty());
                }
                SyncLevel::None if !instrumental => {
                    assert_eq!(found.plain.as_deref(), Some("Untimed\n\nVerse\n"))
                }
                SyncLevel::None => assert!(found.plain.is_none()),
                SyncLevel::Syllable => unreachable!(),
            }
            for mock in [meta, ttml, yaml] {
                mock.assert_async().await;
            }
        }
    }

    #[tokio::test]
    async fn nonzero_lyricsfile_offset_falls_back_to_unshifted_lrc() {
        let mut server = Server::new_async().await;
        let meta = canonical(&mut server).await;
        let ttml = get(&mut server, TTML_PATH)
            .with_status(404)
            .create_async()
            .await;
        let yaml = get(&mut server, YAML_PATH)
            .with_status(200)
            .with_body("version: '1.0'\nmetadata: {title: Test Track, artist: Test Artist, offset_ms: 800}\nlines: [{text: Lyricsfile, start_ms: 700}]\n")
            .create_async()
            .await;
        let lrc = get(&mut server, LRC_PATH)
            .with_status(200)
            .with_body("[00:01.500]LRC fallback")
            .create_async()
            .await;

        let found = LrcRed::for_loopback(&server.url())
            .lookup(&Client::new(), &query(Some("ZZABC2300001")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.sync_level, SyncLevel::Line);
        assert_eq!(found.lines.len(), 1);
        assert_eq!(found.lines[0].text, "LRC fallback");
        assert_eq!(found.lines[0].start_ms, 1500);
        for mock in [meta, ttml, yaml, lrc] {
            mock.assert_async().await;
        }
    }

    #[test]
    fn lrc_expansion_budget_rejects_large_projection_and_overflow() {
        let text = "a".repeat(4096);
        let timestamps = MAX_LRC_OUTPUT / text.len() + 1;
        let input = format!("{}{text}", "[00:01.00]".repeat(timestamps));
        assert!(input.len() < MAX_BODY);
        let track = query(Some("ZZABC2300001")).fingerprint;
        assert!(
            matches!(parse_lrc(&input, &track, &track), Err(AppError::Provider(message))
            if message.contains("expanded LRC output"))
        );

        for (used, bytes, count) in [
            (MAX_LRC_OUTPUT, 0, 1),
            (0, usize::MAX, 1),
            (0, 1, usize::MAX),
            (usize::MAX, 1, 1),
        ] {
            assert!(
                matches!(checked_lrc_output_bytes(used, bytes, count), Err(AppError::Provider(message))
                if message.contains("expanded LRC output"))
            );
        }
    }

    #[test]
    fn ttml_rejects_dtd_on_otherwise_valid_namespaced_document() {
        assert!(parse_ttml(TTML_WORDS).unwrap().is_some());
        let namespaced =
            format!(r#"<!DOCTYPE tt [<!ENTITY x SYSTEM "file:///unused">]>{TTML_WORDS}"#);
        assert!(
            matches!(parse_ttml(&namespaced), Err(AppError::Provider(message))
            if message.contains("DOCTYPE is forbidden"))
        );
    }

    #[test]
    fn ttml_rejects_malformed_comments() {
        let malformed = TTML_WORDS.replace("<head>", "<head><!-- invalid -- comment -->");
        assert!(
            matches!(parse_ttml(&malformed), Err(AppError::Provider(message))
            if message.contains("comment"))
        );
    }

    #[test]
    fn ttml_enforces_element_depth_limit() {
        let document = |divs: usize| {
            format!(
                r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:lrc="http://lrc.red/lyric-ttml-internal" lrc:timing="Line"><body>{}<p begin="0.000">Line</p>{}</body></tt>"#,
                "<div>".repeat(divs),
                "</div>".repeat(divs)
            )
        };
        assert!(parse_ttml(&document(29)).unwrap().is_some());
        assert!(
            matches!(parse_ttml(&document(30)), Err(AppError::Provider(message))
            if message.contains("element nesting exceeds 32 levels"))
        );
    }

    #[tokio::test]
    async fn unsupported_nested_ttml_falls_back_without_claiming_syllables() {
        let mut server = Server::new_async().await;
        let meta = canonical(&mut server).await;
        let nested = TTML_WORDS.replace(
            "Later</span>",
            r#"<span begin="2.500" end="3.100">La</span>ter</span>"#,
        );
        let ttml = get(&mut server, TTML_PATH)
            .with_status(200)
            .with_body(nested)
            .create_async()
            .await;
        let yaml = get(&mut server, YAML_PATH)
            .with_status(200)
            .with_body(YAML_PLAIN)
            .create_async()
            .await;
        let found = LrcRed::for_loopback(&server.url())
            .lookup(&Client::new(), &query(Some("ZZABC2300001")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.sync_level, SyncLevel::None);
        assert!(!found.instrumental);
        assert_eq!(found.plain.as_deref(), Some("Untimed\n\nVerse\n"));
        for mock in [meta, ttml, yaml] {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn malformed_supported_formats_are_errors_without_extra_requests() {
        let mut server = Server::new_async().await;
        let api = LrcRed::for_loopback(&server.url());
        let client = Client::new();
        for (path, payload) in [
            (TTML_PATH, "<tt>"),
            (TTML_PATH, &TTML_WORDS.replace("4.250", "0.001")),
            (YAML_PATH, "version: '1.0'\nmetadata: []\n"),
            (YAML_PATH, "version: '1.0'\nversion: '1.0'\n"),
            (YAML_PATH, "version: !app '1.0'\nmetadata: {}\n"),
            (YAML_PATH, "version: &version '1.0'\nmetadata: {title: *version}\n"),
            (YAML_PATH, "version: '1.0'\n---\nversion: '1.0'\n"),
            (YAML_PATH, "version: '1.0'\nmetadata: {title: Another Track, artist: Test Artist}\nplain: Test\n"),
            (YAML_PATH, "version: '1.0'\nmetadata: {title: Test Track, artist: Test Artist, instrumental: true}\nplain: Test\n"),
            (YAML_PATH, "version: '1.0'\nmetadata: {title: Test Track, artist: Test Artist}\nlines: [{text: Test, start_ms: -1}]\n"),
            (LRC_PATH, "[00:60.0]Not a valid timestamp"),
            (LRC_PATH, "[+01:05]Invalid minute"),
            (LRC_PATH, "[ti:Another Track]\n[00:01.00]Wrong lyric metadata"),
            (LRC_PATH, ""),
        ] {
            let meta = canonical(&mut server).await;
            let mut metrics = Vec::new();
            for route in [TTML_PATH, YAML_PATH, LRC_PATH] {
                let mock = get(&mut server, route);
                let mock = if route == path {
                    mock.with_status(200).with_body(payload)
                } else if route == TTML_PATH || (route == YAML_PATH && path == LRC_PATH) {
                    mock.with_status(404)
                } else {
                    mock.expect(0)
                };
                metrics.push(mock.create_async().await);
            }
            let failure = api.lookup_classified(&client, &query(Some("ZZABC2300001"))).await.unwrap_err();
            assert_eq!(failure.kind, FailureKind::InvalidResponse, "{path}: {payload}");
            assert_attribution(&failure, "None");
            assert!(matches!(failure.error, AppError::Provider(_)), "{path}: {payload}");
            meta.assert_async().await;
            for mock in metrics { mock.assert_async().await; }
        }
    }

    #[tokio::test]
    async fn status_errors_stop_without_format_fallback_or_retries() {
        let mut server = Server::new_async().await;
        let api = LrcRed::for_loopback(&server.url());
        let client = Client::new();
        let search_404 = search(&mut server, None)
            .with_status(404)
            .create_async()
            .await;
        assert!(
            matches!(api.lookup(&client, &query(None)).await, Err(AppError::Provider(message)) if message.contains("404"))
        );
        search_404.assert_async().await;
        drop(search_404);
        let unexpected = get(&mut server, YAML_PATH).expect(0).create_async().await;
        for (status, retry) in [(429, Some("17")), (429, None), (503, None)] {
            let meta = canonical(&mut server).await;
            let mut ttml = get(&mut server, TTML_PATH).with_status(status);
            if let Some(retry) = retry {
                ttml = ttml.with_header("Retry-After", retry);
            }
            let ttml = ttml.create_async().await;
            assert!(
                matches!(api.lookup(&client, &query(Some("ZZABC2300001"))).await,
                Err(AppError::Network(message)) if message.contains(&status.to_string()) && retry.is_none_or(|value| message.contains(value)))
            );
            meta.assert_async().await;
            ttml.assert_async().await;
        }
        unexpected.assert_async().await;
    }

    #[tokio::test]
    async fn refuses_unsafe_isrcs_redirects_and_oversized_bodies() {
        let mut server = Server::new_async().await;
        let mut other = Server::new_async().await;
        let outside = other
            .mock("GET", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let target = format!("{}/outside?isrc=ZZABC2300002", other.url());
        let api = LrcRed::for_loopback(&server.url());
        let client = Client::new();
        let get_bad = get(&mut server, META).expect(0).create_async().await;
        assert!(
            matches!(api.lookup(&client, &query(Some(&target))).await, Err(AppError::Provider(message)) if message.contains("invalid requested ISRC"))
        );
        get_bad.assert_async().await;
        drop(get_bad);

        let from_search = search(&mut server, None)
            .with_status(200)
            .with_body(page(vec![track(&target)], None))
            .create_async()
            .await;
        assert!(
            matches!(api.lookup(&client, &query(None)).await, Err(AppError::Provider(message)) if message.contains("invalid recording ISRC"))
        );
        from_search.assert_async().await;

        let redirect = get(&mut server, META)
            .with_status(302)
            .with_header("location", &target)
            .create_async()
            .await;
        assert!(
            matches!(api.lookup(&client, &query(Some("ZZABC2300001"))).await, Err(AppError::Provider(message)) if message.contains("302"))
        );
        redirect.assert_async().await;
        drop(redirect);
        let large = get(&mut server, META)
            .with_status(200)
            .with_body("x".repeat(MAX_BODY + 1))
            .create_async()
            .await;
        assert!(
            matches!(api.lookup(&client, &query(Some("ZZABC2300001"))).await, Err(AppError::Provider(message)) if message.contains("1 MiB"))
        );
        large.assert_async().await;
        outside.assert_async().await;
    }

    #[tokio::test(start_paused = true)]
    async fn followup_uses_remaining_lookup_budget() {
        use super::super::isolated::read_request;
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = LrcRed::for_loopback(&format!("http://{}", server.local_addr().unwrap()));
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
        assert!(read_request(&mut socket)
            .await
            .starts_with(&format!("GET {META} ")));
        tokio::time::advance(Duration::from_secs(2)).await;
        let data = track("ZZABC2300001").to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{data}",
                    data.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        drop(socket);
        let (mut next, _) = server.accept().await.unwrap();
        assert!(read_request(&mut next)
            .await
            .starts_with(&format!("GET {TTML_PATH} ")));
        tokio::time::advance(Duration::from_millis(999)).await;
        assert!(!task.is_finished());
        tokio::time::advance(Duration::from_millis(1)).await;
        let failure = task.await.unwrap().unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert_attribution(&failure, "Some(Unknown)");
        assert!(
            matches!(failure.error, AppError::Network(message) if message.contains("timed out"))
        );
        assert!(server.accept().now_or_never().is_none());
        clock.abort();
    }

    #[tokio::test]
    async fn terminated_transport_is_not_retried() {
        use super::super::isolated::read_request;
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = LrcRed::for_loopback(&format!("http://{}", server.local_addr().unwrap()));
        let task = tokio::spawn(async move {
            api.lookup_classified(&Client::new(), &query(Some("ZZABC2300001")))
                .await
        });
        let (mut socket, _) = server.accept().await.unwrap();
        assert!(read_request(&mut socket)
            .await
            .starts_with(&format!("GET {META} ")));
        drop(socket);
        let failure = task.await.unwrap().unwrap_err();
        assert_eq!(failure.kind, FailureKind::Network);
        assert_attribution(&failure, "None");
        assert!(
            matches!(failure.error, AppError::Network(message) if !message.contains("timed out"))
        );
        assert!(server.accept().now_or_never().is_none());
    }
}
