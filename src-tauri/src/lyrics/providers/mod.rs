//! Lyrics provider submodule.
//!
use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDateTime, Utc, Weekday};
use reqwest::{header::RETRY_AFTER, Response, StatusCode};

use super::provider::{FailureKind, RetryAfter};

pub mod lrclib;

#[cfg(all(test, not(feature = "commercial")))]
mod lrc_red;
#[cfg(all(test, not(feature = "commercial")))]
mod lrcmux;

#[cfg(all(test, not(feature = "commercial")))]
pub(super) fn lrc_red_for_loopback(base: &str) -> impl super::provider::LyricsProvider {
    lrc_red::LrcRed::for_loopback(base)
}

fn retry_after(value: &str, now: DateTime<Utc>) -> Option<RetryAfter> {
    let value = value.trim_matches([' ', '\t']);
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value
            .parse()
            .ok()
            .map(Duration::from_secs)
            .map(RetryAfter::Delay);
    }

    let date = http_date(value, now)?;
    // HTTP dates start in 1900. Earlier years can underflow SystemTime on Windows.
    if date.year() < 1900 {
        return None;
    }
    Some(RetryAfter::Date(date.and_utc().into()))
}

// Chrono accepts signs, variable-width numbers and flexible whitespace. Check RFC 9110 first.
fn http_date(value: &str, now: DateTime<Utc>) -> Option<NaiveDateTime> {
    if !(24..=33).contains(&value.len()) {
        return None;
    }
    let digits = |s: &str, width| s.len() == width && s.bytes().all(|b| b.is_ascii_digit());
    let short_day =
        |day: &str| matches!(day, "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun");
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let valid_time = |time: &str| time.len() == 8 && time.split(':').all(|field| digits(field, 2));
    let fields = value.split(' ').collect::<Vec<_>>();
    match fields.as_slice() {
        [name, day, month, year, time, "GMT"]
            if short_day(name.strip_suffix(',')?)
                && digits(day, 2)
                && MONTHS.contains(month)
                && digits(year, 4)
                && valid_time(time) =>
        {
            NaiveDateTime::parse_from_str(value, "%a, %d %b %Y %H:%M:%S GMT").ok()
        }
        [name, month, day @ .., time, year]
            if short_day(name) && MONTHS.contains(month) && valid_time(time) && digits(year, 4) =>
        {
            match day {
                [d] if digits(d, 2) => (),
                ["", d] if digits(d, 1) => (),
                _ => return None,
            }
            NaiveDateTime::parse_from_str(value, "%a %b %e %H:%M:%S %Y").ok()
        }
        [name, date, time, "GMT"] if valid_time(time) => {
            let weekday = name.strip_suffix(',')?;
            let (day, rest) = date.split_once('-')?;
            let (month, year) = rest.split_once('-')?;
            if !matches!(
                weekday,
                "Monday" | "Tuesday" | "Wednesday" | "Thursday" | "Friday" | "Saturday" | "Sunday"
            ) || !digits(day, 2)
                || !MONTHS.contains(&month)
                || !digits(year, 2)
            {
                return None;
            }
            obsolete_http_date(value, now)
        }
        _ => None,
    }
}

fn obsolete_http_date(value: &str, now: DateTime<Utc>) -> Option<NaiveDateTime> {
    let (weekday, rest) = value.split_once(", ")?;
    let date = NaiveDateTime::parse_from_str(rest, "%d-%b-%y %H:%M:%S GMT").ok()?;
    // Choose the century before checking the weekday, using RFC 850's 50-year cutoff.
    let after_anniversary =
        (date.month(), date.day(), date.time()) > (now.month(), now.day(), now.time());
    let latest_year = now.year() + 50 - i32::from(after_anniversary);
    let year = latest_year - (latest_year - date.year()).rem_euclid(100);
    let date = date.with_year(year)?;
    (weekday.parse::<Weekday>().ok()? == date.weekday()).then_some(date)
}

fn http_failure_kind(response: &Response) -> FailureKind {
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let mut values = response.headers().get_all(RETRY_AFTER).iter();
        let value = values.next().and_then(|value| value.to_str().ok());
        return FailureKind::RateLimited {
            retry_after: value
                .filter(|_| values.next().is_none())
                .and_then(|value| retry_after(value, Utc::now())),
        };
    }
    if status.is_server_error() {
        FailureKind::Server {
            status: status.as_u16(),
        }
    } else {
        FailureKind::InvalidResponse
    }
}

#[cfg(all(test, not(feature = "commercial")))]
mod isolated {
    use std::time::Duration;

    use reqwest::{Client, Response, StatusCode, Url};
    use serde::de::DeserializeOwned;

    use crate::error::{AppError, AppResult};
    use crate::lyrics::models::{LyricLine, MatchConfidence, TrackFingerprint};
    use crate::lyrics::provider::{FailureKind, ProviderFailure};

    use super::http_failure_kind;

    pub(super) const MAX_BODY: usize = 1024 * 1024;
    pub(super) const TIMEOUT: Duration = Duration::from_secs(3);

    pub(super) fn client(user_agent: &str) -> AppResult<Client> {
        Client::builder()
            .user_agent(user_agent)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .build()
            .map_err(|error| AppError::Provider(format!("Invalid provider HTTP client: {error}")))
    }

    pub(super) fn loopback(base: &str) -> Url {
        let url = Url::parse(base).unwrap();
        assert_eq!(url.scheme(), "http");
        assert!(matches!(url.host_str(), Some("127.0.0.1" | "[::1]")));
        assert_eq!(url.path(), "/");
        assert!(url.query().is_none() && url.fragment().is_none());
        url
    }

    pub(super) fn network(provider: &str, error: reqwest::Error) -> ProviderFailure {
        ProviderFailure::from_transport(error, |error| {
            AppError::Network(format!("{provider}: {}", error.without_url()))
        })
    }

    // Attribution is private to provider.rs. Snapshot it independently of the diagnostic.
    pub(super) fn assert_attribution(failure: &ProviderFailure, timeout: &str) {
        assert_eq!(
            format!("{failure:?}"),
            format!(
                "ProviderFailure {{ kind: {:?}, error: {:?}, attribution: FailureAttribution {{ timeout: {timeout} }} }}",
                failure.kind, failure.error
            )
        );
    }

    pub(super) fn status_error(provider: &str, response: &Response) -> ProviderFailure {
        let kind = http_failure_kind(response);
        let status = response.status();
        let error = if let FailureKind::RateLimited { retry_after } = &kind {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|_| retry_after.is_some());
            let detail = retry_after
                .map(|value| format!(" (Retry-After: {value})"))
                .unwrap_or_default();
            AppError::Network(format!("{provider}: HTTP {status}{detail}"))
        } else if status.is_server_error() {
            AppError::Network(format!("{provider}: HTTP {status}"))
        } else {
            AppError::Provider(format!("{provider}: HTTP {status}"))
        };
        ProviderFailure::new(kind, error)
    }

    pub(super) async fn body(
        provider: &str,
        mut response: Response,
    ) -> Result<Vec<u8>, ProviderFailure> {
        let oversized = || {
            ProviderFailure::invalid_response(AppError::Provider(format!(
                "{provider}: response exceeds 1 MiB"
            )))
        };
        if response
            .content_length()
            .is_some_and(|len| len > MAX_BODY as u64)
        {
            return Err(oversized());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| network(provider, error))?
        {
            if chunk.len() > MAX_BODY - bytes.len() {
                return Err(oversized());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    pub(super) fn json<T: DeserializeOwned>(
        provider: &str,
        bytes: &[u8],
    ) -> Result<T, ProviderFailure> {
        serde_json::from_slice(bytes).map_err(|error| {
            ProviderFailure::invalid_response(AppError::Provider(format!(
                "{provider}: invalid JSON: {error}"
            )))
        })
    }

    pub(super) fn canonical_isrc(input: &str) -> Option<String> {
        let input = input.trim().as_bytes();
        let code = match input {
            [a, b, b'-', c, d, e, b'-', f, g, b'-', h, i, j, k, l] => {
                vec![*a, *b, *c, *d, *e, *f, *g, *h, *i, *j, *k, *l]
            }
            _ => input.to_vec(),
        };
        let (country, registrant, digits) = match code.as_slice() {
            [a, b, c, d, e, digits @ ..] if digits.len() == 7 => ([*a, *b], [*c, *d, *e], digits),
            _ => return None,
        };
        if country.iter().all(u8::is_ascii_alphabetic)
            && registrant.iter().all(u8::is_ascii_alphanumeric)
            && digits.iter().all(u8::is_ascii_digit)
        {
            Some(
                code.into_iter()
                    .map(|byte| char::from(byte.to_ascii_uppercase()))
                    .collect(),
            )
        } else {
            None
        }
    }

    pub(super) fn query_isrc(
        provider: &str,
        track: &TrackFingerprint,
    ) -> AppResult<Option<String>> {
        track
            .isrc
            .as_deref()
            .map(|isrc| {
                canonical_isrc(isrc).ok_or_else(|| {
                    AppError::Provider(format!("{provider}: invalid requested ISRC"))
                })
            })
            .transpose()
    }

    pub(super) fn nonempty(value: Option<&str>) -> Option<&str> {
        value.filter(|value| !value.trim().is_empty())
    }

    pub(super) fn confidence(
        query: &TrackFingerprint,
        candidate: &TrackFingerprint,
        exact_isrc: bool,
    ) -> Option<MatchConfidence> {
        let agreed =
            |left, right| matches!((nonempty(left), nonempty(right)), (Some(a), Some(b)) if a == b);
        let conflict =
            |left, right| matches!((nonempty(left), nonempty(right)), (Some(a), Some(b)) if a != b);
        let title = Some(query.title_normalized.as_str());
        let other_title = Some(candidate.title_normalized.as_str());
        let artist = query.artist_normalized.as_deref();
        let other_artist = candidate.artist_normalized.as_deref();
        let album = query.album_normalized.as_deref();
        let other_album = candidate.album_normalized.as_deref();
        let version = query.version.as_deref();
        let other_version = candidate.version.as_deref();
        let duration_diff = query
            .duration_ms
            .zip(candidate.duration_ms)
            .map(|(a, b)| a.abs_diff(b));
        let id = query.isrc.as_deref().and_then(canonical_isrc);
        if id
            .as_ref()
            .is_some_and(|id| candidate.isrc.as_ref() != Some(id))
            || conflict(title, other_title)
            || conflict(artist, other_artist)
            || conflict(album, other_album)
            || conflict(version, other_version)
            || duration_diff.is_some_and(|diff| diff > 3_000)
        {
            return None;
        }
        if exact_isrc && id.is_some() {
            return Some(MatchConfidence::ExactIsrc);
        }
        if agreed(title, other_title) && agreed(artist, other_artist) {
            return Some(match duration_diff {
                Some(_) if agreed(album, other_album) && agreed(version, other_version) => {
                    MatchConfidence::FullSignature
                }
                Some(_) => MatchConfidence::TitleArtistDuration,
                None => MatchConfidence::TitleArtist,
            });
        }
        id.map(|_| MatchConfidence::Unknown)
    }

    pub(super) fn matching_method(confidence: MatchConfidence) -> &'static str {
        match confidence {
            MatchConfidence::ExactIsrc => "isrc",
            MatchConfidence::FullSignature => "full_signature",
            MatchConfidence::TitleArtistDuration => "title_artist_duration",
            MatchConfidence::TitleArtist => "title_artist",
            MatchConfidence::Unknown => "catalog_isrc",
        }
    }

    pub(super) fn order_lines(lines: &mut [LyricLine]) {
        lines.sort_by_key(|line| line.start_ms);
        for (i, line) in lines.iter_mut().enumerate() {
            line.id = i.to_string();
            line.words.sort_by_key(|word| word.start_ms);
            for (j, word) in line.words.iter_mut().enumerate() {
                word.id = format!("{i}:{j}");
            }
        }
    }

    #[cfg(not(feature = "commercial"))]
    pub(super) async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;

        let mut bytes = Vec::new();
        let mut chunk = [0; 1024];
        while !bytes.ends_with(b"\r\n\r\n") {
            let count = socket.read(&mut chunk).await.unwrap();
            assert_ne!(count, 0, "client closed before sending request headers");
            bytes.extend_from_slice(&chunk[..count]);
            assert!(bytes.len() <= 8192);
        }
        String::from_utf8(bytes).unwrap()
    }

    #[tokio::test]
    async fn stalled_chunk_after_headers_preserves_transport_timeout() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/lyrics", listener.local_addr().unwrap());
        let request = client("test").unwrap().get(&url).timeout(TIMEOUT);
        let (response, _socket) = tokio::join!(request.send(), async {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(read_request(&mut socket).await.starts_with("GET /lyrics "));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{")
                .await
                .unwrap();
            socket
        });
        let failure = body("fixture", response.unwrap()).await.unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert_attribution(&failure, "Some(ConfirmedTransport)");
        assert!(matches!(failure.error, AppError::Network(message)
            if message.starts_with("fixture: ") && !message.contains(&url)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::lyrics::provider::{CommercialStatus, LyricsRegistry};

    #[test]
    fn retry_after_classifies_delays_and_all_http_date_formats() {
        let now = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            retry_after(" 120 ", now),
            Some(RetryAfter::Delay(Duration::from_secs(120)))
        );
        assert_eq!(
            retry_after("0", now),
            Some(RetryAfter::Delay(Duration::ZERO))
        );
        let expected = RetryAfter::Date(std::time::UNIX_EPOCH + Duration::from_secs(784_111_777));
        for date in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(retry_after(date, now), Some(expected), "{date}");
        }
        let boundary = DateTime::parse_from_rfc3339("2044-11-06T08:49:37Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            retry_after(
                "Sunday, 06-Nov-94 08:49:37 GMT",
                boundary - chrono::Duration::seconds(1)
            ),
            Some(expected)
        );
        let future: std::time::SystemTime = DateTime::parse_from_rfc3339("2094-11-06T08:49:37Z")
            .unwrap()
            .into();
        assert_eq!(
            retry_after("Saturday, 06-Nov-94 08:49:37 GMT", boundary),
            Some(RetryAfter::Date(future))
        );
        for invalid in [
            "",
            "+120",
            "-1",
            "18446744073709551616",
            "tomorrow",
            "Mon, 06 Nov 1994 08:49:37 GMT",
        ] {
            assert_eq!(retry_after(invalid, now), None, "{invalid}");
        }
    }

    #[test]
    fn retry_after_requires_exact_http_date_syntax() {
        let now = DateTime::parse_from_rfc3339("2010-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let past = RetryAfter::Date(std::time::UNIX_EPOCH - Duration::from_secs(1));
        for date in [
            "Wed, 31 Dec 1969 23:59:59 GMT",
            "Wednesday, 31-Dec-69 23:59:59 GMT",
            "Wed Dec 31 23:59:59 1969",
        ] {
            assert_eq!(retry_after(date, now), Some(past), "{date}");
        }
        // The two-digit year resolves to leap year 2000, not 2100.
        let cutoff = now.with_year(2050).unwrap();
        let leap_day = DateTime::parse_from_rfc3339("2000-02-29T00:00:00Z").unwrap();
        assert_eq!(
            retry_after("Tuesday, 29-Feb-00 00:00:00 GMT", cutoff),
            Some(RetryAfter::Date(leap_day.into()))
        );
        for invalid in [
            "Sun, 06 Nov +1994 08:49:37 GMT",
            "Mon, 06 Nov -1994 08:49:37 GMT",
            "Sun, 06 Nov 11994 08:49:37 GMT",
            "Sun, 06 Nov +11994 08:49:37 GMT",
            "Thu, 06 Nov +994 08:49:37 GMT",
            "Sun Nov  6 08:49:37 +1994",
            "Sun Nov  6 08:49:37 11994",
            "Thu Nov  6 08:49:37 -994",
            "Sun, 6 Nov 1994 08:49:37 GMT",
            "Sun, 06 nov 1994 08:49:37 GMT",
            "sun, 06 Nov 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994  08:49:37 GMT",
            "Sun, 06 Nov 1994 8:49:37 GMT",
            "Sun Nov 6 08:49:37 1994",
            "Sunday, 06-Nov-1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 8:49:37 GMT",
            "sunday, 06-Nov-94 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 UTC",
        ] {
            assert_eq!(retry_after(invalid, now), None, "{invalid}");
        }
    }

    #[test]
    fn retry_after_enforces_the_resolved_year_boundary() {
        // Resolve RFC 850 years 99 and 00 to 1899 and 1900 respectively.
        let now = DateTime::parse_from_rfc3339("1948-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        for date in [
            "Sat, 01 Jan 1600 00:00:00 GMT",
            "Sun, 01 Jan 1899 00:00:00 GMT",
            "Sun Jan  1 00:00:00 1899",
            "Sunday, 01-Jan-99 00:00:00 GMT",
        ] {
            assert_eq!(retry_after(date, now), None, "{date}");
        }
        let first = std::time::UNIX_EPOCH - Duration::from_secs(2_208_988_800);
        for date in [
            "Mon, 01 Jan 1900 00:00:00 GMT",
            "Mon Jan  1 00:00:00 1900",
            "Monday, 01-Jan-00 00:00:00 GMT",
        ] {
            assert_eq!(
                retry_after(date, now),
                Some(RetryAfter::Date(first)),
                "{date}"
            );
        }
    }

    #[tokio::test]
    async fn retry_after_429_ignores_historical_and_duplicate_headers() {
        let mut server = mockito::Server::new_async().await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for headers in [&["Sat, 01 Jan 1600 00:00:00 GMT"][..], &["60", "120"]] {
            let mut mock = server.mock("GET", "/").with_status(429);
            for value in headers {
                mock = mock.with_header("Retry-After", value);
            }
            let mock = mock.create_async().await;
            let response = client.get(server.url()).send().await.unwrap();
            assert_eq!(
                response.headers().get_all(RETRY_AFTER).iter().count(),
                headers.len()
            );
            assert_eq!(
                http_failure_kind(&response),
                FailureKind::RateLimited { retry_after: None }
            );
            mock.assert_async().await;
        }
    }

    #[test]
    fn provider_preferences_cannot_register_test_adapters() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn).unwrap();
        let db = Db::new(conn);
        for id in ["lrclib", "lrc_red", "lrcmux"] {
            crate::settings::write(&db, &format!("lyrics.providers.{id}.enabled"), &true).unwrap();
        }
        let registry = LyricsRegistry::from_settings(&db).unwrap();
        assert_eq!(
            registry
                .ordered()
                .iter()
                .map(|provider| provider.meta().id)
                .collect::<Vec<_>>(),
            ["lrclib"]
        );
        assert!(CommercialStatus::Allowed.permits_lookup());
        assert_eq!(
            CommercialStatus::Unknown.permits_lookup(),
            !cfg!(feature = "commercial")
        );
        assert_eq!(
            CommercialStatus::Restricted.permits_lookup(),
            !cfg!(feature = "commercial")
        );
    }

    #[cfg(not(feature = "commercial"))]
    #[tokio::test]
    async fn test_registry_accepts_both_loopback_adapters_in_provider_order() {
        use std::sync::Arc;

        let server = mockito::Server::new_async().await;
        let registry = LyricsRegistry::with_test_providers(vec![
            Arc::new(lrcmux::Lrcmux::for_loopback(&server.url())),
            Arc::new(lrc_red::LrcRed::for_loopback(&server.url())),
        ]);
        assert_eq!(
            registry
                .ordered()
                .iter()
                .map(|provider| provider.meta().id)
                .collect::<Vec<_>>(),
            ["lrc_red", "lrcmux"]
        );
    }
}
