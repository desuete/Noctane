//! Lyrics provider interface and registry.
//!
//! Phase 1: the `LyricsProvider` trait, supporting types, and
//! `LyricsRegistry` construction from settings. No provider implementations
//! or network requests are implemented here; those belong to later phases.

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::lyrics::models::{SyncLevel, TrackFingerprint, UnifiedLyrics};
use crate::lyrics::providers::lrclib::LrclibProvider;

/// Approved provider fallback order (most preferred first).
///
/// This order is defined by the architecture and reflects capability,
/// trustworthiness, and licensing considerations:
///   1. LRCLIB — line-level + plain, no key, CORS-enabled, documented rate limits
///   2. lrc.red — line + word-level, no key, ISRC matching, credit required
///   3. Lrcmux — line + word-level, no key, aggregates unofficial sources
///   4. Megalobiz — line-level only, optional key, non-commercial only
const PROVIDER_FALLBACK_ORDER: &[&str] = &["lrclib", "lrc_red", "lrcmux", "megalobiz"];

/// Commercial-use status for a lyrics provider.
///
/// LRCLIB's commercial-use permission is unresolved (architecture section 15,
/// question 1). Providers with `Unknown` status must not be assumed safe for
/// commercial distribution without further legal review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommercialStatus {
    /// Provider is cleared for commercial use.
    Allowed,
    /// Provider is restricted to non-commercial use only.
    Restricted,
    /// Commercial-use permission has not been confirmed.
    Unknown,
}

impl CommercialStatus {
    pub(super) fn permits_lookup(self) -> bool {
        !cfg!(feature = "commercial") || self == Self::Allowed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryAfter {
    Delay(Duration),
    Date(SystemTime),
}

#[derive(Debug, PartialEq, Eq)]
pub enum FailureKind {
    Inconclusive,
    RateLimited { retry_after: Option<RetryAfter> },
    Server { status: u16 },
    Network,
    Timeout,
    Cancelled,
    InvalidResponse,
    Ineligible,
    Unclassified,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TimeoutProvenance {
    Unknown,
    ConfirmedTransport,
    LocalWorker,
}

#[derive(Debug)]
struct FailureAttribution {
    timeout: Option<TimeoutProvenance>,
}

#[derive(Debug)]
pub struct ProviderFailure {
    pub kind: FailureKind,
    pub error: AppError,
    attribution: FailureAttribution,
}

impl ProviderFailure {
    pub(super) fn timeout_provenance(&self) -> Option<&TimeoutProvenance> {
        self.attribution.timeout.as_ref()
    }

    pub(super) fn from_worker_timeout(_: super::work::WorkerTimeout, error: AppError) -> Self {
        Self {
            kind: FailureKind::Timeout,
            error,
            attribution: FailureAttribution {
                timeout: Some(TimeoutProvenance::LocalWorker),
            },
        }
    }

    pub(super) fn new(kind: FailureKind, error: AppError) -> Self {
        let timeout = (kind == FailureKind::Timeout).then_some(TimeoutProvenance::Unknown);
        Self {
            kind,
            error,
            attribution: FailureAttribution { timeout },
        }
    }

    pub(super) fn from_transport(
        source: reqwest::Error,
        map_error: impl FnOnce(reqwest::Error) -> AppError,
    ) -> Self {
        // Inspect the typed error before the adapter consumes it for its legacy diagnostic.
        if source.is_timeout() {
            Self {
                kind: FailureKind::Timeout,
                error: map_error(source),
                attribution: FailureAttribution {
                    timeout: Some(TimeoutProvenance::ConfirmedTransport),
                },
            }
        } else {
            Self::new(FailureKind::Network, map_error(source))
        }
    }

    pub(super) fn invalid_response(error: AppError) -> Self {
        Self::new(FailureKind::InvalidResponse, error)
    }
}

pub type ClassifiedLookup = Result<Option<UnifiedLyrics>, ProviderFailure>;

/// Static metadata describing a provider's capabilities and constraints.
pub struct LyricsProviderMeta {
    pub id: &'static str,
    pub name: &'static str,
    /// Maximum synchronization level this provider can ever return.
    /// Used by the resolver to decide whether an in-flight request can
    /// improve on the current best result and may be cancelled.
    pub max_sync_level: SyncLevel,
    /// Commercial-use status. Providers with `Unknown` status require legal
    /// review before inclusion in a commercial distribution build.
    pub commercial_status: CommercialStatus,
    /// Whether an API key or token is required.
    pub requires_key: bool,
    /// Human-readable legal note shown in Settings.
    pub legal_note: Option<&'static str>,
}

/// Configuration resolved from settings + environment per provider.
pub struct LyricsProviderConfig {
    pub enabled: bool,
    pub api_key: Option<String>,
    pub base_url: String,
    pub timeout_seconds: u64,
}

/// All information available for matching a track.
pub struct TrackQuery {
    pub fingerprint: TrackFingerprint,
}

#[async_trait]
pub trait LyricsProvider: Send + Sync {
    fn meta(&self) -> LyricsProviderMeta;

    /// Whether this provider can be used with current settings (enabled, key present,
    /// not commercially restricted, not in cooldown).
    fn is_usable(&self, config: &LyricsProviderConfig) -> bool;

    /// Human-readable configuration problem, if any (shown in Settings).
    fn config_problem(&self, config: &LyricsProviderConfig) -> Option<String>;

    /// Search for lyrics for a track. Returns `None` when the track is not found.
    /// Implementations must populate `match_confidence` and `matching_method` on the
    /// returned `UnifiedLyrics`. Implementations must not cache; caching is the
    /// responsibility of `LyricsService`. Latency is measured externally by the
    /// service, not by the provider implementation.
    async fn lookup(&self, client: &Client, query: &TrackQuery)
        -> AppResult<Option<UnifiedLyrics>>;

    /// Like `lookup`, with failure categories captured at the provider boundary.
    async fn lookup_classified(&self, client: &Client, query: &TrackQuery) -> ClassifiedLookup {
        self.lookup(client, query)
            .await
            .map_err(|error| ProviderFailure::new(FailureKind::Unclassified, error))
    }
}

/// Registry of lyrics providers.
pub struct LyricsRegistry {
    providers: Vec<Arc<dyn LyricsProvider>>,
}

impl LyricsRegistry {
    /// Creates an empty registry (useful for testing).
    pub(crate) fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    #[cfg(all(test, not(feature = "commercial")))]
    pub(crate) fn with_test_provider(provider: impl LyricsProvider + 'static) -> Self {
        Self::with_test_providers(vec![Arc::new(provider)])
    }

    #[cfg(all(test, not(feature = "commercial")))]
    pub(crate) fn with_test_providers(providers: Vec<Arc<dyn LyricsProvider>>) -> Self {
        Self { providers }
    }

    /// Constructs the registry from settings stored in `provider_settings`.
    ///
    /// Phase 2A: registers the LRCLIB provider. Additional providers
    /// (lrc.red, Lrcmux, Megalobiz) are added in later phases.
    ///
    /// Settings keys read:
    ///   - `lyrics.enabled` (global enable flag)
    ///   - `lyrics.providers.lrclib.enabled` (per-provider enable flag)
    pub fn from_settings(db: &Db) -> AppResult<Self> {
        let global_enabled: bool = crate::settings::read(db, "lyrics.enabled")?.unwrap_or(true);

        let lrclib_enabled: bool =
            crate::settings::read(db, "lyrics.providers.lrclib.enabled")?.unwrap_or(true);

        let mut providers: Vec<Arc<dyn LyricsProvider>> = Vec::new();

        if global_enabled && lrclib_enabled {
            providers.push(Arc::new(LrclibProvider::new(
                db.clone(),
                reqwest::Client::new(),
            )));
        }

        Ok(LyricsRegistry { providers })
    }

    /// Providers in fallback preference order, filtered to those that are enabled,
    /// usable, and permitted by build type.
    ///
    /// Providers are sorted according to `PROVIDER_FALLBACK_ORDER`. Providers not
    /// listed in the fallback order are appended after, preserving their insertion
    /// order relative to each other.
    pub fn ordered(&self) -> Vec<&Arc<dyn LyricsProvider>> {
        let mut providers: Vec<&Arc<dyn LyricsProvider>> = self.providers.iter().collect();
        providers.sort_by(|a, b| {
            let a_idx = PROVIDER_FALLBACK_ORDER
                .iter()
                .position(|&id| id == a.meta().id);
            let b_idx = PROVIDER_FALLBACK_ORDER
                .iter()
                .position(|&id| id == b.meta().id);
            match (a_idx, b_idx) {
                (Some(a), Some(b)) => a.cmp(&b),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        });
        providers
    }

    /// Searches `self.providers` for a provider whose `meta().id` matches `id`.
    pub fn by_id(&self, id: &str) -> Option<&Arc<dyn LyricsProvider>> {
        self.providers.iter().find(|p| p.meta().id == id)
    }

    /// Returns the approved fallback order of provider IDs.
    pub fn fallback_order() -> &'static [&'static str] {
        PROVIDER_FALLBACK_ORDER
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_timeout_has_unknown_provenance() {
        let failure = ProviderFailure::new(FailureKind::Timeout, AppError::Network("late".into()));
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert_eq!(
            failure.attribution.timeout,
            Some(TimeoutProvenance::Unknown)
        );
    }

    #[test]
    fn timeout_text_cannot_confirm_transport_evidence() {
        let diagnostic = || AppError::Network("reqwest: operation timed out".into());
        let timeout = ProviderFailure::new(FailureKind::Timeout, diagnostic());
        let network = ProviderFailure::new(FailureKind::Network, diagnostic());
        assert_eq!(
            timeout.attribution.timeout,
            Some(TimeoutProvenance::Unknown)
        );
        assert_eq!(network.attribution.timeout, None);
    }

    #[tokio::test(start_paused = true)]
    async fn typed_reqwest_timeout_confirms_transport_and_preserves_public_error() {
        // Keep the loopback port open without answering the request.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{}", listener.local_addr().unwrap()))
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .unwrap_err();
        assert!(source.is_timeout());
        let expected = format!("invalid JSON: {source}");
        let failure = ProviderFailure::from_transport(source, |error| {
            AppError::Provider(format!("invalid JSON: {error}"))
        });
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert_eq!(
            failure.attribution.timeout,
            Some(TimeoutProvenance::ConfirmedTransport)
        );
        assert!(matches!(&failure.error, AppError::Provider(message) if message == &expected));
        assert_eq!(
            serde_json::to_value(failure.error).unwrap(),
            format!("Provider error: {expected}")
        );
    }

    #[tokio::test]
    async fn interrupted_transport_is_network_without_timeout_evidence() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let request = Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{}", listener.local_addr().unwrap()))
            .timeout(Duration::from_secs(3));
        let (response, ()) = tokio::join!(request.send(), async {
            drop(listener.accept().await.unwrap());
        });
        let source = response.unwrap_err();
        assert!(!source.is_timeout());
        let expected = source.to_string();
        let failure =
            ProviderFailure::from_transport(source, |error| AppError::Network(error.to_string()));
        assert_eq!(failure.kind, FailureKind::Network);
        assert_eq!(failure.attribution.timeout, None);
        assert!(matches!(failure.error, AppError::Network(message) if message == expected));
    }

    #[test]
    fn non_timeout_classifications_preserve_details_without_timeout_evidence() {
        let kinds = || {
            [
                FailureKind::Inconclusive,
                FailureKind::RateLimited {
                    retry_after: Some(RetryAfter::Delay(Duration::from_secs(30))),
                },
                FailureKind::Server { status: 504 },
                FailureKind::Network,
                FailureKind::Cancelled,
                FailureKind::InvalidResponse,
                FailureKind::Ineligible,
                FailureKind::Unclassified,
            ]
        };
        for (kind, expected) in kinds().into_iter().zip(kinds()) {
            let failure = ProviderFailure::new(kind, AppError::Provider("unchanged".into()));
            assert_eq!(failure.kind, expected);
            assert_eq!(failure.attribution.timeout, None);
        }
    }
}
