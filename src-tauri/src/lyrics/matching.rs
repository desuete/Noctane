//! Track fingerprint normalization, canonical byte generation, and SHA-256 hashing.
//!
//! Phase 1: fingerprint normalization and hashing. All canonicalization is done
//! exclusively in the Rust backend; the frontend never constructs or supplies a
//! trusted `TrackFingerprint`.

use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::lyrics::models::{TrackFingerprint, TrackMetadataInput};

/// Current fingerprint format version.
const FINGERPRINT_SCHEMA_VERSION: u8 = 1;

/// Field separator used in the canonical byte stream.
const FIELD_SEP: u8 = b'\n';

/// Literal encoding for an absent (`None`) field.
const NULL_ENCODING: &[u8] = b"null\n";

/// Normalize a raw text field for fingerprinting.
///
/// Applies Unicode NFC normalization, lowercases, trims leading/trailing
/// whitespace, and collapses internal runs of whitespace to a single space.
/// Punctuation and diacritics are retained.
fn normalize_text(value: &str) -> String {
    let nfced: String = value.nfc().collect();
    let lowercased = nfced.to_lowercase();
    let trimmed = lowercased.trim();
    let collapsed: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
}

/// Normalize an optional text field. `None` stays `None`; `Some("")` stays `Some("")`.
fn normalize_optional_text(value: &Option<String>) -> Option<String> {
    value.as_ref().map(|v| normalize_text(v))
}

/// Encode a field into the canonical byte stream.
///
/// - `None` fields are encoded as the literal bytes `null\n`.
/// - `Some("")` (empty string) is encoded as just `\n` (field terminator with no content).
/// - `Some(non-empty)` is encoded as the normalized UTF-8 text followed by `\n`.
fn encode_text_field(buf: &mut Vec<u8>, value: &Option<String>) {
    match value {
        Some(v) if !v.is_empty() => {
            buf.extend_from_slice(v.as_bytes());
            buf.push(FIELD_SEP);
        }
        Some(_) => {
            buf.push(FIELD_SEP);
        }
        None => {
            buf.extend_from_slice(NULL_ENCODING);
        }
    }
}

/// Encode an optional u64 field into the canonical byte stream.
///
/// `None` fields are encoded as `null\n`. `Some(n)` is encoded as the base-10
/// ASCII representation of `n` followed by `\n`.
fn encode_u64_field(buf: &mut Vec<u8>, value: &Option<u64>) {
    match value {
        Some(n) => {
            buf.extend_from_slice(n.to_string().as_bytes());
            buf.push(FIELD_SEP);
        }
        None => {
            buf.extend_from_slice(NULL_ENCODING);
        }
    }
}

/// Encode the schema version (u8) into the canonical byte stream.
fn encode_schema_version(buf: &mut Vec<u8>, version: u8) {
    buf.extend_from_slice(version.to_string().as_bytes());
    buf.push(FIELD_SEP);
}

/// Build the canonical byte representation of a `TrackFingerprint`.
///
/// Fields are emitted in fixed order:
///   1. schema_version (u8)
///   2. isrc (Option<String>)
///   3. title_normalized (String)
///   4. artist_normalized (Option<String>)
///   5. album_normalized (Option<String>)
///   6. duration_ms (Option<u64>)
///   7. version (Option<String>)
///
/// Each field is terminated by a single `\n` byte, including the last field.
/// Absent `Option` fields are encoded as the literal bytes `null\n`.
/// Empty strings are distinct from null and encoded as just `\n`.
///
/// The same track metadata always produces the same fingerprint hash.
pub fn canonical_bytes(fingerprint: &TrackFingerprint) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::with_capacity(256);

    encode_schema_version(&mut buf, fingerprint.schema_version);
    encode_text_field(&mut buf, &fingerprint.isrc);
    encode_text_field(&mut buf, &Some(fingerprint.title_normalized.clone()));
    encode_text_field(&mut buf, &fingerprint.artist_normalized);
    encode_text_field(&mut buf, &fingerprint.album_normalized);
    encode_u64_field(&mut buf, &fingerprint.duration_ms);
    encode_text_field(&mut buf, &fingerprint.version);

    buf
}

/// Compute the SHA-256 hash of a `TrackFingerprint`'s canonical bytes.
pub fn fingerprint_hash(fingerprint: &TrackFingerprint) -> String {
    let bytes = canonical_bytes(fingerprint);
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let result = hasher.finalize();
    encode_hex(&result)
}

/// Lowercase hexadecimal encoding of a byte slice.
fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// Build a `TrackFingerprint` from raw `TrackMetadataInput`.
///
/// Normalization is authoritative in the Rust backend. The frontend supplies
/// raw metadata; this function applies NFC normalization, lowercasing, and
/// whitespace collapsing to produce the canonical fingerprint.
pub fn build_fingerprint(input: &TrackMetadataInput) -> TrackFingerprint {
    TrackFingerprint {
        schema_version: FINGERPRINT_SCHEMA_VERSION,
        isrc: input.isrc.clone(),
        title_normalized: normalize_text(&input.title),
        artist_normalized: normalize_optional_text(&input.artist),
        album_normalized: normalize_optional_text(&input.album),
        duration_ms: input.duration_ms,
        version: input.version.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_input(
        isrc: Option<&str>,
        title: &str,
        artist: Option<&str>,
        album: Option<&str>,
        duration_ms: Option<u64>,
        version: Option<&str>,
    ) -> TrackMetadataInput {
        TrackMetadataInput {
            isrc: isrc.map(|s| s.to_string()),
            title: title.to_string(),
            artist: artist.map(|s| s.to_string()),
            album: album.map(|s| s.to_string()),
            duration_ms,
            version: version.map(|s| s.to_string()),
        }
    }

    #[test]
    fn canonical_bytes_deterministic() {
        let input = make_input(
            Some("USUM70824409"),
            "Never Gonna Give You Up",
            Some("Rick Astley"),
            Some("Whenever You Need Somebody"),
            Some(213000),
            None,
        );
        let fp = build_fingerprint(&input);
        let bytes1 = canonical_bytes(&fp);
        let bytes2 = canonical_bytes(&fp);
        assert_eq!(bytes1, bytes2);
    }

    #[test]
    fn canonical_bytes_known_layout() {
        let input = make_input(
            Some("USUM70824409"),
            "Never Gonna Give You Up",
            Some("Rick Astley"),
            Some("Whenever You Need Somebody"),
            Some(213000),
            None,
        );
        let fp = build_fingerprint(&input);
        let bytes = canonical_bytes(&fp);
        let expected = b"1\nUSUM70824409\nnever gonna give you up\nrick astley\nwhenever you need somebody\n213000\nnull\n";
        assert_eq!(bytes, expected);
    }

    #[test]
    fn fingerprint_hash_deterministic() {
        let input = make_input(
            Some("USUM70824409"),
            "Never Gonna Give You Up",
            Some("Rick Astley"),
            Some("Whenever You Need Somebody"),
            Some(213000),
            None,
        );
        let fp = build_fingerprint(&input);
        let hash1 = fingerprint_hash(&fp);
        let hash2 = fingerprint_hash(&fp);
        assert_eq!(hash1, hash2);
        assert_eq!(hash1.len(), 64); // SHA-256 hex = 64 chars
    }

    #[test]
    fn nfc_normalization_produces_same_hash() {
        // Precomposed é (U+00E9) vs decomposed e + combining acute (U+0065 U+0301)
        let precomposed = make_input(None, "Caf\u{00e9}", None, None, None, None);
        let decomposed = make_input(None, "Cafe\u{0301}", None, None, None, None);

        let fp1 = build_fingerprint(&precomposed);
        let fp2 = build_fingerprint(&decomposed);

        assert_eq!(
            fp1.title_normalized, fp2.title_normalized,
            "NFC normalization must make canonically equivalent strings identical"
        );
        assert_eq!(
            fingerprint_hash(&fp1),
            fingerprint_hash(&fp2),
            "NFC-normalized fingerprints must hash identically"
        );
    }

    #[test]
    fn null_vs_empty_string_produce_different_hashes() {
        // isrc = None vs isrc = Some("")
        let null_isrc = make_input(None, "Title", None, None, None, None);
        let empty_isrc = make_input(Some(""), "Title", None, None, None, None);

        let fp_null = build_fingerprint(&null_isrc);
        let fp_empty = build_fingerprint(&empty_isrc);

        assert_ne!(
            fingerprint_hash(&fp_null),
            fingerprint_hash(&fp_empty),
            "null and empty-string ISRC must produce different fingerprints"
        );
    }

    #[test]
    fn different_versions_produce_different_fingerprints() {
        let studio = make_input(
            Some("ISRC123"),
            "Song",
            Some("Artist"),
            None,
            Some(200000),
            None,
        );
        let live = make_input(
            Some("ISRC123"),
            "Song",
            Some("Artist"),
            None,
            Some(200000),
            Some("live"),
        );

        let fp_studio = build_fingerprint(&studio);
        let fp_live = build_fingerprint(&live);

        assert_ne!(
            fingerprint_hash(&fp_studio),
            fingerprint_hash(&fp_live),
            "different versions must produce different fingerprints"
        );
    }

    #[test]
    fn whitespace_collapsed_in_normalization() {
        let input = make_input(None, "  The   Beatles  ", None, None, None, None);
        let fp = build_fingerprint(&input);
        assert_eq!(fp.title_normalized, "the beatles");
    }

    #[test]
    fn lowercase_normalization() {
        let input = make_input(None, "HELLO WORLD", None, None, None, None);
        let fp = build_fingerprint(&input);
        assert_eq!(fp.title_normalized, "hello world");
    }
}
