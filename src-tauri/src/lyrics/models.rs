//! Lyrics system data model.
//!
//! Phase 0: foundational Rust model types. No fingerprint normalization,
//! canonical serialization, or hashing is implemented here; those belong
//! to later phases.

use serde::{Deserialize, Serialize};

/// Sync quality of a lyrics result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncLevel {
    /// Plain lyrics, no timestamps.
    None,
    /// Line-level timestamps.
    Line,
    /// Word-level timestamps.
    Word,
    /// Syllable-level timestamps (highest).
    Syllable,
}

impl SyncLevel {
    pub fn rank(self) -> u8 {
        match self {
            SyncLevel::None => 0,
            SyncLevel::Line => 1,
            SyncLevel::Word => 2,
            SyncLevel::Syllable => 3,
        }
    }
}

/// How a track was matched to a lyrics result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MatchConfidence {
    /// Matched by ISRC (highest).
    ExactIsrc,
    /// Title + artist + album + duration + version.
    FullSignature,
    /// Title + artist + duration.
    TitleArtistDuration,
    /// Title + artist only.
    TitleArtist,
    /// Provider did not report a method (lowest).
    Unknown,
}

impl MatchConfidence {
    /// Explicit, declaration-order-independent rank. Higher = stronger match.
    pub fn rank(self) -> u8 {
        match self {
            MatchConfidence::ExactIsrc => 5,
            MatchConfidence::FullSignature => 4,
            MatchConfidence::TitleArtistDuration => 3,
            MatchConfidence::TitleArtist => 2,
            MatchConfidence::Unknown => 1,
        }
    }
}

/// One synchronized syllable within a word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricSyllable {
    pub id: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// One synchronized word within a line. Contains its syllables when available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricWord {
    pub id: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub syllables: Vec<LyricSyllable>,
}

/// One synchronized line of lyrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricLine {
    pub id: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub words: Vec<LyricWord>,
}

/// Stability fingerprint for a track, independent of Noctane's internal track id.
/// Different versions (remix/live/remaster) of the same song produce different
/// fingerprints so they never share incorrect cached lyrics.
/// Constructed by the backend from `TrackMetadataInput`; never by the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackFingerprint {
    pub schema_version: u8,
    pub isrc: Option<String>,
    pub title_normalized: String,
    pub artist_normalized: Option<String>,
    pub album_normalized: Option<String>,
    pub duration_ms: Option<u64>,
    pub version: Option<String>,
}

/// Raw track metadata received from the frontend, before normalization.
/// The frontend supplies these fields as-is; the backend is solely responsible
/// for normalizing them and deriving the canonical `TrackFingerprint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackMetadataInput {
    pub isrc: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub version: Option<String>,
}

/// The unified, provider-independent lyrics result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedLyrics {
    pub fingerprint: TrackFingerprint,
    pub provider: String,
    pub provider_track_id: Option<String>,
    pub sync_level: SyncLevel,
    pub match_confidence: MatchConfidence,
    pub matching_method: String,
    pub plain: Option<String>,
    pub lines: Vec<LyricLine>,
    pub instrumental: bool,
    pub language: Option<String>,
    pub attribution: Option<String>,
    pub fetched_at: i64,
    pub ttl_seconds: Option<i64>,
}

/// Errors raised during lyrics provider resolution.
/// Maps to `AppError::Provider` or `AppError::Network` at the command boundary.
#[derive(Debug)]
pub enum LyricsError {
    /// Provider has no lyrics for this track/fingerprint.
    NotFound,
    /// Transport failure, DNS, TLS, timeout.
    Network(String),
    /// HTTP 429.
    RateLimited { retry_after: Option<u64> },
    /// Malformed or unexpected provider payload.
    InvalidResponse(String),
    /// Provider turned off in settings.
    ProviderDisabled,
    /// Megalobiz when commercial distribution is detected at build time.
    CommercialUseRestricted,
}
