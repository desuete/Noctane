//! Leader-owned provider admission, concurrent lookup and candidate ranking.
//! Only LRCLIB is registered outside noncommercial tests.

use futures_util::future::join_all;
use std::cmp::Reverse;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::{watch, Notify, Semaphore, SemaphorePermit};
use tokio::time::{Duration, Instant};

use super::work::{self, JobKind, Phase, PhaseTracker, Pool};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::lyrics::cache::{self, Admission, DedupMap, ResolveResult};
use crate::lyrics::matching::{build_fingerprint, fingerprint_hash};
use crate::lyrics::models::{SyncLevel, TrackFingerprint, TrackMetadataInput, UnifiedLyrics};
use crate::lyrics::provider::{
    ClassifiedLookup, FailureKind, LyricsProvider, LyricsProviderConfig, LyricsRegistry,
    ProviderFailure, RetryAfter, TimeoutProvenance, TrackQuery,
};

const GLOBAL_RESOLUTION_DEADLINE_SECS: u64 = 10;
pub(super) const DEFAULT_PROVIDER_TIMEOUT_SECS: u64 = 3;
pub(super) const DEADLINE_ERROR: &str = "lyrics resolution exceeded global deadline of 10s";
const IDS: [&str; 3] = ["lrclib", "lrc_red", "lrcmux"];
// Optional work gets one short window after required work, with the same margin
// reserved for returning the generation result.
const COOLDOWN_WRITE_BUDGET: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Cache,
    Live(Duration),
    Undispatched,
}

struct Outcome {
    id: &'static str,
    origin: Origin,
    phase: Phase,
    result: ClassifiedLookup,
}

impl Outcome {
    fn observe(
        &self,
        pending: &mut Option<PendingObservation<'_>>,
    ) -> Option<Result<u128, Rejected>> {
        let Origin::Live(latency) = self.origin else {
            return None;
        };
        Some(pending.take()?.accept(&self.result, self.phase, latency))
    }
}

#[derive(Default)]
struct GenerationPhases {
    database: PhaseTracker,
    providers: [PhaseTracker; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObservationOutcome {
    Hit,
    Instrumental,
    Miss,
    Inconclusive,
    RateLimited(Option<RetryAfter>),
    Server(u16),
    Network,
    ConfirmedTransport,
    ProviderBudget,
    LocalTimeout,
    UnknownTimeout,
    Cancelled,
    InvalidCandidate,
    InvalidResponse,
    Ineligible,
    Unclassified,
}

impl ObservationOutcome {
    fn classify(result: &ClassifiedLookup, phase: Phase) -> Self {
        let failure = match result {
            Ok(Some(hit)) if hit.instrumental => return Self::Instrumental,
            Ok(Some(_)) => return Self::Hit,
            Ok(None) => return Self::Miss,
            Err(failure) => failure,
        };
        match failure.kind {
            FailureKind::Timeout => match failure.timeout_provenance() {
                Some(TimeoutProvenance::ConfirmedTransport) => Self::ConfirmedTransport,
                Some(TimeoutProvenance::LocalWorker) => Self::LocalTimeout,
                Some(TimeoutProvenance::Unknown) | None => Self::UnknownTimeout,
            },
            FailureKind::Inconclusive => Self::Inconclusive,
            FailureKind::RateLimited { retry_after } => Self::RateLimited(retry_after),
            FailureKind::Server { status } => Self::Server(status),
            FailureKind::Network => Self::Network,
            FailureKind::Cancelled => Self::Cancelled,
            FailureKind::InvalidResponse if phase == Phase::CandidateValidation => {
                Self::InvalidCandidate
            }
            FailureKind::InvalidResponse => Self::InvalidResponse,
            FailureKind::Ineligible => Self::Ineligible,
            FailureKind::Unclassified => Self::Unclassified,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EvidenceReceipt {
    provider: &'static str,
    ordinal: u128,
    accepted_at: Instant,
    latency: Duration,
    phase: Phase,
    outcome: ObservationOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CooldownReason {
    RateLimited(Option<RetryAfter>),
    Server(u16),
    Network,
    ConsecutiveTimeouts,
    Restored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cooldown {
    reason: CooldownReason,
    started_at: Instant,
    duration: Duration,
    blocked_until: i64,
}

impl Cooldown {
    fn restore(until: i64, wall: SystemTime, at: Instant) -> Option<Self> {
        let expiry = Duration::from_secs(u64::try_from(until).ok()?);
        if expiry.is_zero() {
            return None;
        }
        let duration = match wall.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(elapsed) => expiry.saturating_sub(elapsed),
            Err(before) => expiry.saturating_add(before.duration()),
        };
        (!duration.is_zero()).then_some(Self {
            reason: CooldownReason::Restored,
            started_at: at,
            duration,
            blocked_until: until,
        })
    }

    fn row(self, provider: &'static str) -> cache::ProviderCooldown {
        let (reason, retry_after) = match self.reason {
            CooldownReason::Network => ("network_error".into(), None),
            CooldownReason::Server(status) => (format!("server_{status}"), None),
            CooldownReason::ConsecutiveTimeouts => ("timeout".into(), None),
            CooldownReason::RateLimited(retry) => {
                let requested = match retry {
                    Some(RetryAfter::Date(date)) => Some(Self::unix_expiry(date, Duration::ZERO)),
                    Some(RetryAfter::Delay(delay)) => {
                        Some(i64::try_from(delay.as_secs()).unwrap_or(i64::MAX))
                    }
                    None => None,
                };
                ("rate_limited".into(), requested)
            }
            CooldownReason::Restored => unreachable!("only new transitions can produce writes"),
        };
        cache::ProviderCooldown {
            provider: provider.into(),
            blocked_until: self.blocked_until,
            reason,
            retry_after,
        }
    }

    fn remaining(self, at: Instant) -> Duration {
        // Even a full u64 Retry-After fits without constructing an out-of-range Instant.
        self.duration
            .saturating_sub(at.saturating_duration_since(self.started_at))
    }

    fn unix_expiry(wall: SystemTime, duration: Duration) -> i64 {
        // Round up to whole seconds and saturate only the signed timestamp.
        let elapsed = match wall.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(age) => age.saturating_add(duration),
            Err(before) => match duration.checked_sub(before.duration()) {
                Some(age) => age,
                None => {
                    let left = before.duration().saturating_sub(duration);
                    return i64::try_from(left.as_secs()).map_or(i64::MIN, |s| -s);
                }
            },
        };
        i64::try_from(elapsed.as_secs())
            .unwrap_or(i64::MAX)
            .saturating_add(i64::from(elapsed.subsec_nanos() != 0))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ProviderHealth {
    provider: &'static str,
    pending_timeout: bool,
    cooldown: Option<Cooldown>,
}

impl ProviderHealth {
    fn new(provider: &'static str) -> Self {
        Self {
            provider,
            pending_timeout: false,
            cooldown: None,
        }
    }

    // One state per provider across all fingerprints. Return only new or extended blocks.
    fn transition(
        &mut self,
        outcome: ObservationOutcome,
        at: Instant,
        wall: SystemTime,
    ) -> Option<Cooldown> {
        use ObservationOutcome::*;
        const BACKOFF: Duration = Duration::from_secs(600);
        const RATE_LIMIT_FLOOR: Duration = Duration::from_secs(300);

        if !matches!(self.provider, "lrc_red" | "lrcmux") {
            return None;
        }
        let (reason, duration) = match outcome {
            Hit | Instrumental | Miss => {
                self.pending_timeout = false;
                return None;
            }
            ConfirmedTransport if !self.pending_timeout => {
                self.pending_timeout = true;
                return None;
            }
            ConfirmedTransport => (CooldownReason::ConsecutiveTimeouts, BACKOFF),
            Network => (CooldownReason::Network, BACKOFF),
            Server(status @ 500..=599) => (CooldownReason::Server(status), BACKOFF),
            RateLimited(retry) => {
                let delay = match retry {
                    Some(RetryAfter::Delay(delay)) => delay,
                    Some(RetryAfter::Date(date)) => date.duration_since(wall).unwrap_or_default(),
                    None => Duration::ZERO,
                };
                (
                    CooldownReason::RateLimited(retry),
                    delay.max(RATE_LIMIT_FLOOR),
                )
            }
            Server(_) | Inconclusive | ProviderBudget | LocalTimeout | UnknownTimeout
            | Cancelled | InvalidCandidate | InvalidResponse | Ineligible | Unclassified => {
                return None;
            }
        };
        self.pending_timeout = false;
        if self
            .cooldown
            .is_some_and(|old| old.remaining(at) >= duration)
        {
            return None;
        }
        let decision = Cooldown {
            reason,
            started_at: at,
            duration,
            blocked_until: Cooldown::unix_expiry(wall, duration),
        };
        self.cooldown = Some(decision);
        Some(decision)
    }
}

struct ObservationSlot {
    latest: Option<EvidenceReceipt>,
    health: ProviderHealth,
    // Separate from the health lock. Workers need only this revision at authorization.
    revision: Arc<Mutex<Option<u128>>>,
}

struct CooldownWrite {
    ordinal: u128,
    revision: Arc<Mutex<Option<u128>>>,
    persisted: PersistedRow,
    expected: cache::CooldownSnapshot,
    block: Cooldown,
    provider: &'static str,
}

impl Drop for CooldownWrite {
    fn drop(&mut self) {
        let mut current = self.revision.lock().unwrap_or_else(|e| e.into_inner());
        if *current == Some(self.ordinal) {
            *current = None;
        }
    }
}

// Independent of the latest accepted decision. Only the single DB worker updates
// this snapshot after initialization, including when a COMMIT outlives its caller.
type PersistedRow = Arc<Mutex<PersistedState>>;

#[derive(Default)]
struct PersistedState {
    snapshot: cache::CooldownSnapshot,
    external: Option<Cooldown>,
    last_external: u64,
}

#[derive(Debug)]
struct CooldownValidation {
    changes: watch::Receiver<()>,
    snapshot: cache::CooldownSnapshot,
}

struct ObservationConsumer {
    slots: [Mutex<ObservationSlot>; IDS.len()],
    persisted: [PersistedRow; IDS.len()],
    #[cfg(all(test, not(feature = "commercial")))]
    after_drain: Option<tokio::sync::oneshot::Sender<[Option<EvidenceReceipt>; IDS.len()]>>,
}

struct PendingObservation<'a> {
    slot: &'a Mutex<ObservationSlot>,
    deadline: Instant,
    validation_completed: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Rejected {
    Cancelled,
    Expired,
    OrdinalExhausted,
}

impl Default for ObservationConsumer {
    fn default() -> Self {
        Self {
            persisted: std::array::from_fn(|_| Arc::default()),
            slots: IDS.map(|id| {
                Mutex::new(ObservationSlot {
                    latest: None,
                    health: ProviderHealth::new(id),
                    revision: Arc::default(),
                })
            }),
            #[cfg(all(test, not(feature = "commercial")))]
            after_drain: None,
        }
    }
}

impl ObservationConsumer {
    #[cfg(test)]
    fn write_for(&self, index: usize, ordinal: u128) -> Option<CooldownWrite> {
        let expected = self.persisted[index].lock().unwrap().snapshot.clone();
        self.write_after(index, ordinal, expected)
    }

    fn write_after(
        &self,
        index: usize,
        ordinal: u128,
        expected: cache::CooldownSnapshot,
    ) -> Option<CooldownWrite> {
        let slot = self.slots[index].lock().unwrap_or_else(|e| e.into_inner());
        let block = slot.health.cooldown?;
        let revision = slot.revision.lock().unwrap_or_else(|e| e.into_inner());
        (*revision == Some(ordinal)).then(|| CooldownWrite {
            ordinal,
            revision: slot.revision.clone(),
            persisted: self.persisted[index].clone(),
            expected,
            block,
            provider: slot.health.provider,
        })
    }

    #[cfg(test)]
    fn known_until(&self, index: usize) -> Option<i64> {
        let slot = self.slots[index].lock().unwrap_or_else(|e| e.into_inner());
        slot.health.cooldown.map(|b| b.blocked_until)
    }

    fn pending(&self, index: usize, deadline: Instant) -> PendingObservation<'_> {
        PendingObservation {
            slot: &self.slots[index],
            deadline,
            validation_completed: false,
        }
    }

    #[cfg(test)]
    fn receipt(&self, index: usize) -> Option<EvidenceReceipt> {
        self.slots[index].lock().unwrap().latest
    }

    #[cfg(test)]
    fn health(&self, index: usize) -> (bool, Option<Cooldown>) {
        let slot = self.slots[index].lock().unwrap();
        (slot.health.pending_timeout, slot.health.cooldown)
    }
}

impl PendingObservation<'_> {
    fn accept(
        self,
        result: &ClassifiedLookup,
        phase: Phase,
        latency: Duration,
    ) -> Result<u128, Rejected> {
        if matches!(result, Err(failure) if failure.kind == FailureKind::Cancelled) {
            return Err(Rejected::Cancelled);
        }
        // A completed worker restores its parent phase before returning the validation verdict.
        let phase = if self.validation_completed {
            Phase::CandidateValidation
        } else {
            phase
        };
        let outcome = ObservationOutcome::classify(result, phase);
        let window = ..self.deadline;
        self.store(outcome, phase, latency, window)
    }

    fn store(
        self,
        outcome: ObservationOutcome,
        phase: Phase,
        latency: Duration,
        window: impl std::ops::RangeBounds<Instant>,
    ) -> Result<u128, Rejected> {
        self.store_with_clock(
            outcome,
            phase,
            latency,
            window,
            Instant::now,
            SystemTime::now,
        )
    }

    fn store_with_clock(
        self,
        outcome: ObservationOutcome,
        phase: Phase,
        latency: Duration,
        window: impl std::ops::RangeBounds<Instant>,
        mut monotonic: impl FnMut() -> Instant,
        mut wall_clock: impl FnMut() -> SystemTime,
    ) -> Result<u128, Rejected> {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let ordinal = slot
            .latest
            .as_ref()
            .map_or(0, |r| r.ordinal)
            .checked_add(1)
            .ok_or(Rejected::OrdinalExhausted)?;
        // Exclude authorization of an older revision across the acceptance point.
        let revision = slot.revision.clone();
        let mut current = revision.lock().unwrap_or_else(|e| e.into_inner());
        // Acceptance linearizes here. The owner cannot be dropped during this synchronous poll.
        let accepted_at = monotonic();
        if !window.contains(&accepted_at) {
            return Err(Rejected::Expired);
        }
        let wall = wall_clock();
        // Anchor an absolute date's remaining time *after* reading the wall clock.
        // A scheduling gap can then only extend the wait. Relative delays start at acceptance.
        let start = match outcome {
            ObservationOutcome::RateLimited(Some(RetryAfter::Date(_))) => monotonic(),
            _ => accepted_at,
        };
        // The per-provider ordinal orders both updates, even at equal timestamps.
        // Consume the outcome before another acceptance can replace this receipt.
        if let Some(mut block) = slot.health.transition(outcome, start, wall) {
            if matches!(
                outcome,
                ObservationOutcome::RateLimited(Some(RetryAfter::Date(_)))
            ) {
                // Project the effective wait from a wall sample AFTER the monotonic anchor.
                // Keep the requested HTTP date separately in the reason.
                block.blocked_until = block
                    .blocked_until
                    .max(Cooldown::unix_expiry(wall_clock(), block.duration));
            } else {
                // Project only what remains at a fresh monotonic sample. Reading
                // wall time second makes any gap in this pair conservative.
                let remaining = block.remaining(monotonic());
                block.blocked_until = Cooldown::unix_expiry(wall_clock(), remaining);
            }
            slot.health.cooldown = Some(block);
            *current = Some(ordinal);
        }
        slot.latest = Some(EvidenceReceipt {
            provider: slot.health.provider,
            ordinal,
            accepted_at,
            latency,
            phase,
            outcome,
        });
        Ok(ordinal)
    }
}

fn valid_content(lyrics: &UnifiedLyrics) -> bool {
    let plain = lyrics.plain.as_ref().is_some_and(|s| !s.trim().is_empty());
    if lyrics.instrumental {
        return !plain && lyrics.lines.is_empty() && lyrics.sync_level == SyncLevel::None;
    }
    if lyrics.sync_level == SyncLevel::None {
        return plain;
    }

    // Mixed lines and whitespace tokens are allowed, but only timed text proves a level.
    let mut line_text = false;
    let mut word_text = false;
    let mut syllable_text = false;
    for line in &lyrics.lines {
        if work::stopped() || line.end_ms.is_some_and(|end| end < line.start_ms) {
            return false;
        }
        line_text |= !line.text.trim().is_empty();
        for word in &line.words {
            if word.start_ms < line.start_ms
                || word.end_ms <= word.start_ms
                || line.end_ms.is_some_and(|end| word.end_ms > end)
            {
                return false;
            }
            let usable_word = !word.text.trim().is_empty();
            word_text |= usable_word;
            for syllable in &word.syllables {
                if syllable.start_ms < word.start_ms
                    || syllable.end_ms <= syllable.start_ms
                    || syllable.end_ms > word.end_ms
                {
                    return false;
                }
                syllable_text |= usable_word && !syllable.text.trim().is_empty();
            }
        }
    }
    match lyrics.sync_level {
        SyncLevel::None => plain,
        SyncLevel::Line => line_text,
        SyncLevel::Word => word_text,
        SyncLevel::Syllable => syllable_text,
    }
}

fn validate_candidate(
    id: &str,
    fingerprint: &TrackFingerprint,
    max_sync: SyncLevel,
    lyrics: UnifiedLyrics,
) -> ClassifiedLookup {
    if lyrics.provider != id
        || lyrics.fingerprint != *fingerprint
        || lyrics.sync_level.rank() > max_sync.rank()
        || !valid_content(&lyrics)
    {
        return Err(ProviderFailure::invalid_response(AppError::Provider(
            format!("{id} returned an invalid lyrics candidate"),
        )));
    }
    Ok(Some(lyrics))
}

fn priority(id: &str) -> usize {
    LyricsRegistry::fallback_order()
        .iter()
        .position(|&provider| provider == id)
        .unwrap_or(usize::MAX)
}

fn select(mut outcomes: Vec<Outcome>) -> ResolveResult {
    let candidates = outcomes.iter().enumerate().filter_map(|(index, outcome)| {
        let lyrics = outcome.result.as_ref().ok()?.as_ref()?;
        let latency = match outcome.origin {
            Origin::Cache => None,
            Origin::Live(elapsed) => Some(elapsed),
            Origin::Undispatched => return None,
        };
        Some((index, lyrics, latency))
    });

    // A pairwise instrumental override would make the sync-first ordering non-transitive.
    let floor = candidates
        .clone()
        .filter(|(_, lyrics, _)| lyrics.instrumental)
        .map(|(_, lyrics, _)| lyrics.match_confidence.rank())
        .max()
        .unwrap_or(0);
    let winner = candidates
        .filter(|(_, lyrics, _)| lyrics.instrumental || lyrics.match_confidence.rank() >= floor)
        .max_by_key(|(_, lyrics, latency)| {
            (
                !lyrics.instrumental,
                lyrics.sync_level.rank(),
                lyrics.match_confidence.rank(),
                Reverse(*latency), // Cache precedes even a zero-duration live lookup.
                Reverse(priority(&lyrics.provider)),
            )
        });

    if let Some((index, _, _)) = winner {
        return outcomes
            .swap_remove(index)
            .result
            .map_err(|failure| failure.error);
    }
    let failure = outcomes
        .into_iter()
        .filter_map(|outcome| Some((priority(outcome.id), outcome.result.err()?.error)))
        .min_by_key(|(rank, _)| *rank);
    failure.map_or(Ok(None), |(_, error)| Err(error))
}

// Readiness is only a hint. Never reserve execution capacity while consulting SQLite.
struct Slots {
    permits: Semaphore,
    released: Notify,
}

struct Slot<'a> {
    permit: Option<SemaphorePermit<'a>>,
    released: &'a Notify,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.released.notify_waiters();
    }
}

impl Slots {
    fn new(limit: usize) -> Self {
        Self {
            permits: Semaphore::new(limit),
            released: Notify::new(),
        }
    }

    fn try_acquire(&self) -> Option<Slot<'_>> {
        Some(Slot {
            permit: Some(self.permits.try_acquire().ok()?),
            released: &self.released,
        })
    }

    async fn ready(&self) {
        loop {
            // Register before inspecting capacity so a concurrent release cannot be missed.
            let released = self.released.notified();
            if self.permits.available_permits() != 0 {
                return;
            }
            released.await;
        }
    }

    #[cfg(all(test, not(feature = "commercial")))]
    fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }
}

fn local_error(error: AppError) -> ProviderFailure {
    ProviderFailure::new(FailureKind::Unclassified, error)
}

fn cooldown_error(id: &str, until: i64) -> AppError {
    let name = if id == "lrclib" { "LRCLIB" } else { id };
    AppError::Network(format!("{name} provider is rate-limited until {until}"))
}

fn check_cooldown(
    db: &Db,
    id: &str,
    persisted: Option<&PersistedRow>,
) -> AppResult<CooldownValidation> {
    check_cooldown_at(db, id, persisted, SystemTime::now)
}

fn check_cooldown_at(
    db: &Db,
    id: &str,
    persisted: Option<&PersistedRow>,
    clock: impl FnOnce() -> SystemTime,
) -> AppResult<CooldownValidation> {
    let changes = db.lyrics_cooldown_changes.subscribe();
    let snapshot = cache::cooldown_snapshot(db, id)?;
    if let Some(persisted) = persisted.filter(|_| id != "lrclib") {
        let mut known = persisted.lock().unwrap_or_else(|e| e.into_inner());
        // Anchor an external publication once. Identical bytes can belong to a
        // new generation. A local COMMIT already has its own monotonic block.
        if known.snapshot != snapshot {
            known.external = snapshot
                .row
                .as_ref()
                .and_then(|row| Cooldown::restore(row.blocked_until, clock(), Instant::now()));
            known.last_external = snapshot.generation;
            known.snapshot = snapshot.clone();
        }
        if let Some(block) = known.external {
            if !block.remaining(Instant::now()).is_zero() {
                return Err(cooldown_error(id, block.blocked_until));
            }
        }
    } else if let Some(row) = snapshot.row.as_ref().filter(|row| row.is_blocked(now())) {
        return Err(cooldown_error(id, row.blocked_until));
    }
    Ok(CooldownValidation { changes, snapshot })
}

pub struct LyricsService {
    database: Db,
    client: reqwest::Client,
    registry: LyricsRegistry,
    dedup: DedupMap,
    observations: ObservationConsumer,
    slots: [Slots; 3],
    pending: Semaphore,
    decoder: Arc<Pool>,
    db_worker: Pool,
    diagnostics: tokio::sync::mpsc::Sender<String>,
    diagnostic_rx: Mutex<tokio::sync::mpsc::Receiver<String>>,
}

impl LyricsService {
    pub fn new(database: Db, client: reqwest::Client, registry: LyricsRegistry) -> Self {
        Self::new_with_clock(database, client, registry, SystemTime::now)
    }

    fn new_with_clock(
        database: Db,
        client: reqwest::Client,
        registry: LyricsRegistry,
        wall_clock: impl Fn() -> SystemTime,
    ) -> Self {
        // Best effort only. Full or closed destinations drop the new message.
        let (diagnostics, diagnostic_rx) = tokio::sync::mpsc::channel(8);
        let mut observations = ObservationConsumer::default();
        for (index, id) in IDS.into_iter().enumerate().skip(1) {
            if registry.by_id(id).is_none() {
                continue;
            }
            match cache::cooldown_snapshot(&database, id) {
                Ok(snapshot) => {
                    let wall = wall_clock();
                    let slot = observations.slots[index].get_mut().unwrap();
                    slot.health.cooldown = snapshot
                        .row
                        .as_ref()
                        .and_then(|row| Cooldown::restore(row.blocked_until, wall, Instant::now()));
                    let mut known = observations.persisted[index].lock().unwrap();
                    known.last_external = snapshot.generation;
                    known.snapshot = snapshot;
                }
                Err(error) => {
                    let _ = diagnostics
                        .try_send(format!("lyrics {id} cooldown restoration failed: {error}"));
                }
            }
        }
        Self {
            database,
            client,
            registry,
            dedup: DedupMap::default(),
            observations,
            slots: [Slots::new(2), Slots::new(1), Slots::new(1)],
            pending: Semaphore::new(work::MAX_PENDING),
            decoder: Arc::new(Pool::new(2)),
            db_worker: Pool::new(1),
            diagnostics,
            diagnostic_rx: Mutex::new(diagnostic_rx),
        }
    }

    pub(crate) fn try_take_cooldown_diagnostic(&self) -> Option<String> {
        self.diagnostic_rx.try_lock().ok()?.try_recv().ok()
    }

    /// Drain worker joins after all resolutions have ended. Returns the number of
    /// observed worker panics, including those after a caller left.
    pub async fn shutdown(self) -> usize {
        // Decoder scopes borrow the service and cannot survive its consumption.
        let decoder = Arc::into_inner(self.decoder).expect("decoder scopes have ended");
        let (decode, database) = tokio::join!(decoder.shutdown(), self.db_worker.shutdown());
        #[cfg(all(test, not(feature = "commercial")))]
        if let Some(snapshot) = self.observations.after_drain {
            let _ = snapshot.send(
                self.observations
                    .slots
                    .each_ref()
                    .map(|s| s.lock().unwrap().latest),
            );
        }
        decode + database
    }

    pub async fn resolve(&self, input: &TrackMetadataInput) -> AppResult<Option<UnifiedLyrics>> {
        let deadline = Instant::now() + Duration::from_secs(GLOBAL_RESOLUTION_DEADLINE_SECS);
        let fingerprint = build_fingerprint(input);
        let hash = fingerprint_hash(&fingerprint);
        let result = match self.dedup.join_or_start(&hash) {
            Admission::Follower(entry) => entry.result().await?,
            Admission::Leader(mut guard) => {
                // Dropping the timed future releases provider and queue permits before publication.
                let phases = GenerationPhases::default();
                let work =
                    self.resolve_as_leader(fingerprint, &hash, deadline, &mut guard, &phases);
                let result = work::before(deadline, work)
                    .await
                    .unwrap_or_else(|| Err(AppError::Network(DEADLINE_ERROR.into())));
                let result = Arc::new(result);
                guard.finish(Arc::clone(&result));
                result
            }
        };
        owned_result(result.as_ref())
    }

    async fn resolve_as_leader(
        &self,
        fingerprint: TrackFingerprint,
        hash: &str,
        deadline: Instant,
        guard: &mut cache::DedupGuard<'_>,
        phases: &GenerationPhases,
    ) -> ResolveResult {
        let query = TrackQuery { fingerprint };
        let (mut outcomes, writes) = self.collect(&query, hash, deadline, phases).await?;
        let required = self
            .cache_results(&mut outcomes, deadline, guard, phases)
            .await;
        self.persist_cooldowns(writes, deadline).await;
        required?;
        select(outcomes)
    }

    async fn persist_cooldowns(&self, writes: Vec<CooldownWrite>, deadline: Instant) {
        if !writes.is_empty() {
            let start = Instant::now();
            if deadline.saturating_duration_since(start) > 2 * COOLDOWN_WRITE_BUDGET {
                let cutoff = start + COOLDOWN_WRITE_BUDGET;
                join_all(
                    writes
                        .into_iter()
                        .map(|write| self.persist_cooldown(write, cutoff)),
                )
                .await;
            } else {
                for write in writes {
                    let _ = self.diagnostics.try_send(format!(
                        "lyrics {} cooldown persistence skipped: insufficient generation time",
                        write.provider
                    ));
                }
            }
        }
    }

    async fn persist_cooldown(&self, write: CooldownWrite, cutoff: Instant) {
        let db = self.database.clone();
        let row = write.block.row(write.provider);
        let persisted = write.persisted.clone();
        let expected = write.expected.clone();
        let diagnostics = self.diagnostics.clone();
        let revision = write.revision.clone();
        let ordinal = write.ordinal;
        let result = self
            .db_worker
            .run_tracked(
                cutoff,
                &PhaseTracker::default(),
                JobKind::Database,
                move || {
                    // An earlier authorized local COMMIT can finish after this admission.
                    // Follow only unbroken local succession, never an intervening external write.
                    let expected = {
                        let known = persisted.lock().unwrap_or_else(|e| e.into_inner());
                        if known.last_external <= expected.generation
                            && expected.generation < known.snapshot.generation
                        {
                            known.snapshot.clone()
                        } else {
                            expected
                        }
                    };
                    let result = cache::persist_cooldown(&db, &row, &expected, || {
                        let mut current = revision.lock().unwrap_or_else(|e| e.into_inner());
                        if *current != Some(ordinal) {
                            return Err(AppError::Database(
                                "revoked or superseded cooldown".into(),
                            ));
                        }
                        // Final authorization linearizes at this sample while revocation and
                        // replacement are excluded. Only this transaction can consume it.
                        if Instant::now() >= cutoff {
                            return Err(AppError::Database(
                                "cooldown authorization expired".into(),
                            ));
                        }
                        // The pool may already be cancelling its job as the owner drops.
                        work::checkpoint()?;
                        *current = None;
                        Ok(())
                    });
                    // Still inside the DB worker permit. Never advance on a failed or skipped write.
                    match result {
                        Ok(generation) => {
                            let mut known = persisted.lock().unwrap_or_else(|e| e.into_inner());
                            known.snapshot = cache::CooldownSnapshot {
                                generation,
                                row: Some(row),
                            };
                            known.external = None;
                        }
                        Err(diagnostic) => {
                            let _ = diagnostics.try_send(diagnostic);
                        }
                    }
                },
            )
            .await;
        if let Err(failure) = result {
            let diagnostic = if failure.kind == FailureKind::Timeout {
                format!(
                    "lyrics {} cooldown persistence wait expired after {COOLDOWN_WRITE_BUDGET:?}",
                    write.provider
                )
            } else {
                format!(
                    "lyrics {} cooldown persistence worker: {}",
                    write.provider, failure.error
                )
            };
            let _ = self.diagnostics.try_send(diagnostic);
        }
    }

    async fn cache_results(
        &self,
        outcomes: &mut [Outcome],
        deadline: Instant,
        guard: &mut cache::DedupGuard<'_>,
        phases: &GenerationPhases,
    ) -> AppResult<()> {
        // Move every validated live result through one ticket without cloning lyrics.
        let mut entries = Vec::new();
        let mut destinations = Vec::new();
        for outcome in outcomes {
            if let (Origin::Live(_), Ok(hit)) = (outcome.origin, &mut outcome.result) {
                entries.push((outcome.id, hit.take()));
                destinations.push(hit);
            }
        }
        if !entries.is_empty() {
            let db = self.database.clone();
            let ticket = guard.issue_ticket(deadline, entries)?;
            let committed = self
                .db_worker
                .run_tracked(deadline, &phases.database, JobKind::Database, move || {
                    ticket.commit(&db)
                })
                .await
                .map_err(|failure| failure.error)??;
            // The ticket returns its unchanged entries in input order. No cooldown cleanup.
            for (destination, (_, hit)) in destinations.into_iter().zip(committed) {
                *destination = hit;
            }
        }
        Ok(())
    }

    async fn collect(
        &self,
        query: &TrackQuery,
        hash: &str,
        deadline: Instant,
        phases: &GenerationPhases,
    ) -> AppResult<(Vec<Outcome>, Vec<CooldownWrite>)> {
        // The registry already snapshots enabled settings. LRCLIB retains offline cache access
        // even when disabled or excluded from live commercial lookups.
        let providers = IDS.map(|id| {
            let provider = self.registry.by_id(id)?.as_ref();
            let config = LyricsProviderConfig {
                enabled: true,
                api_key: None,
                base_url: id.into(),
                timeout_seconds: DEFAULT_PROVIDER_TIMEOUT_SECS,
            };
            (provider.meta().commercial_status.permits_lookup() && provider.is_usable(&config))
                .then_some(provider)
        });
        let db = self.database.clone();
        let hash = hash.to_owned();
        let eligible = providers.map(|p| p.is_some());
        let persisted = self.observations.persisted.clone();
        let plans = self
            .db_worker
            .run_tracked(deadline, &phases.database, JobKind::Database, move || {
                let mut plans = Vec::new();
                for (index, id) in IDS.into_iter().enumerate() {
                    if index != 0 && !eligible[index] {
                        continue;
                    }
                    work::checkpoint()?;
                    let row = cache::read_cache(&db, &hash, id)?.filter(|r| !r.is_expired(now()));
                    let cooldown = (row.is_none() && eligible[index])
                        .then(|| check_cooldown(&db, id, Some(&persisted[index])));
                    plans.push((index, id, row, cooldown));
                }
                Ok::<_, AppError>(plans)
            })
            .await
            .map_err(|failure| failure.error)??;

        // One plan per fixed ID, even if a test registry contains duplicate entries.
        let requests = plans.into_iter().map(|(index, id, row, cooldown)| {
            let provider = providers[index];
            let tracker = &phases.providers[index];
            async move {
                // Only LRCLIB can have an offline row without an eligible provider.
                let max_sync = provider.map_or(SyncLevel::Line, |p| p.meta().max_sync_level);
                let fingerprint = query.fingerprint.clone();
                let validate = move |lyrics| validate_candidate(id, &fingerprint, max_sync, lyrics);
                let mut origin = if row.is_some() {
                    Origin::Cache
                } else {
                    Origin::Undispatched
                };
                let mut pending = None;
                let mut predecessor = None;
                let result = match (row, provider, cooldown) {
                    (Some(row), _, _) if row.negative => Ok(None),
                    (Some(row), _, _) => self
                        .decoder
                        .run_tracked(deadline, tracker, JobKind::Decode, move || {
                            serde_json::from_str(&row.synced_json)
                                .map_err(|e| {
                                    local_error(AppError::Provider(format!("cache parse: {e}")))
                                })
                                .and_then(|lyrics| {
                                    work::validating_cached_candidate();
                                    validate(lyrics)
                                })
                        })
                        .await
                        .and_then(|result| result),
                    (_, _, Some(Err(error))) => Err(local_error(error)),
                    (_, Some(provider), Some(Ok(validation))) => {
                        let dispatched = self
                            .dispatch(
                                provider,
                                index,
                                query,
                                deadline,
                                &mut origin,
                                validation,
                                tracker,
                            )
                            .await;
                        match dispatched {
                            Err(error) => Err(error),
                            Ok((mut token, Ok(Some(lyrics)), _)) => {
                                // The adapter met its cutoff. Validation has the remaining global budget.
                                token.deadline = deadline;
                                let validated = self
                                    .decoder
                                    .run_tracked(deadline, tracker, JobKind::Validate, move || {
                                        validate(lyrics)
                                    })
                                    .await;
                                token.validation_completed = validated.is_ok();
                                pending = Some(token);
                                validated.and_then(|result| result)
                            }
                            Ok((token, result, snapshot)) => {
                                predecessor = Some(snapshot);
                                pending = Some(token);
                                result
                            }
                        }
                    }
                    _ => return None,
                };
                let outcome = Outcome {
                    id,
                    origin,
                    phase: tracker.snapshot(),
                    result,
                };
                // A rejected receipt must never change the lookup or cache decision.
                let write =
                    outcome
                        .observe(&mut pending)
                        .and_then(Result::ok)
                        .and_then(|ordinal| {
                            self.observations.write_after(index, ordinal, predecessor?)
                        });
                Some((outcome, write))
            }
        });
        let mut writes = Vec::new();
        let outcomes = join_all(requests)
            .await
            .into_iter()
            .flatten()
            .map(|(outcome, write)| {
                writes.extend(write);
                outcome
            })
            .collect();
        Ok((outcomes, writes))
    }

    fn try_admit(
        &self,
        index: usize,
        validation: &CooldownValidation,
    ) -> Result<Option<Slot<'_>>, ProviderFailure> {
        let state = self.observations.slots[index]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(block) = state.health.cooldown {
            if !block.remaining(Instant::now()).is_zero() {
                return Err(local_error(cooldown_error(IDS[index], block.blocked_until)));
            }
        }
        // Keep both guards through permit acquisition. This orders admission against
        // health acceptance and SQLite invalidation. Later blocks cannot revoke the slot.
        let current = validation.changes.borrow();
        if current.has_changed() {
            return Ok(None);
        }
        Ok(self.slots[index].try_acquire())
    }

    async fn dispatch(
        &self,
        provider: &dyn LyricsProvider,
        index: usize,
        query: &TrackQuery,
        global_deadline: Instant,
        origin: &mut Origin,
        validation: CooldownValidation,
        tracker: &PhaseTracker,
    ) -> Result<
        (
            PendingObservation<'_>,
            ClassifiedLookup,
            cache::CooldownSnapshot,
        ),
        ProviderFailure,
    > {
        let slots = &self.slots[index];
        tracker.enter(Phase::ProviderAdmission);
        let (slot, snapshot) = match self.try_admit(index, &validation)? {
            Some(slot) => (slot, validation.snapshot),
            None => {
                let _waiting = self.pending.try_acquire().map_err(|_| work::busy())?;
                let id = provider.meta().id;
                loop {
                    work::before(global_deadline, slots.ready())
                        .await
                        .ok_or_else(work::timeout)?;
                    let db = self.database.clone();
                    let persisted = self.observations.persisted[index].clone();
                    let validation = self
                        .db_worker
                        .run_tracked(global_deadline, tracker, JobKind::Database, move || {
                            check_cooldown(&db, id, Some(&persisted))
                        })
                        .await?
                        .map_err(local_error)?;
                    // A competing dispatch or cooldown change requires another check.
                    if let Some(slot) = self.try_admit(index, &validation)? {
                        break (slot, validation.snapshot);
                    }
                }
            }
        };
        let start = Instant::now();
        tracker.enter(Phase::Adapter);
        let provider_deadline = start + Duration::from_secs(DEFAULT_PROVIDER_TIMEOUT_SECS);
        let effective_deadline = global_deadline.min(provider_deadline);
        let mut pending = None;
        let lookup = async {
            if Instant::now() >= effective_deadline {
                return Err(work::timeout());
            }
            pending = Some(self.observations.pending(index, effective_deadline));
            self.decoder
                .scope(
                    effective_deadline,
                    tracker,
                    provider.lookup_classified(&self.client, query),
                )
                .await
        };
        let result = work::before(effective_deadline, lookup).await;
        let token = pending.ok_or_else(work::timeout)?;
        let latency = start.elapsed();
        *origin = Origin::Live(latency);
        if let Some(result) = result {
            return Ok((token, result, snapshot));
        }
        if provider_deadline < global_deadline {
            // The lookup has dropped. Record the expired budget independently of the local phase.
            let phase = tracker.snapshot();
            drop(slot);
            let _ = token.store(
                ObservationOutcome::ProviderBudget,
                phase,
                latency,
                provider_deadline..global_deadline,
            );
        }
        Err(work::timeout())
    }

    /// Returns the SHA-256 fingerprint hash for a track's metadata input.
    /// Useful for cache lookups and debugging.
    pub fn compute_fingerprint_hash(&self, input: &TrackMetadataInput) -> String {
        let fingerprint = build_fingerprint(input);
        fingerprint_hash(&fingerprint)
    }

    /// Returns the number of registered providers.
    pub fn provider_count(&self) -> usize {
        self.registry.ordered().len()
    }

    /// Returns whether any providers are registered and usable.
    pub fn has_providers(&self) -> bool {
        self.provider_count() > 0
    }
}

fn owned_result(result: &ResolveResult) -> ResolveResult {
    match result {
        Ok(lyrics) => Ok(lyrics.clone()),
        Err(error) => Err(match error {
            AppError::Database(message) => AppError::Database(message.clone()),
            AppError::Io(message) => AppError::Io(message.clone()),
            AppError::Scan(message) => AppError::Scan(message.clone()),
            AppError::NotFound(message) => AppError::NotFound(message.clone()),
            AppError::Network(message) => AppError::Network(message.clone()),
            AppError::Provider(message) => AppError::Provider(message.clone()),
            AppError::Player(message) => AppError::Player(message.clone()),
        }),
    }
}

/// Current unix timestamp in seconds.
pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod provider_health_tests {
    use super::ObservationOutcome::*;
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn confirmed_pair_is_provider_wide_and_expires_at_exact_boundary() {
        let at = Instant::now();
        let mut red = ProviderHealth::new("lrc_red");
        let mut mux = ProviderHealth::new("lrcmux");
        for state in [&mut red, &mut mux] {
            assert_eq!(state.transition(ConfirmedTransport, at, UNIX_EPOCH), None);
            assert!(state.pending_timeout);
            assert_eq!(state.cooldown, None);
        }
        let second = at + Duration::from_secs(7);
        let block = red
            .transition(
                ConfirmedTransport,
                second,
                UNIX_EPOCH + Duration::from_secs(7),
            )
            .unwrap();
        assert_eq!(block.reason, CooldownReason::ConsecutiveTimeouts);
        assert_eq!(block.started_at, second);
        assert_eq!(block.blocked_until, 607);
        assert!(!red.pending_timeout);
        assert!(mux.pending_timeout);
        assert_eq!(mux.cooldown, None);
        let end = second + Duration::from_secs(600);
        let tick = Duration::from_nanos(1);
        assert_eq!(block.remaining(end - tick), tick);
        assert_eq!(block.remaining(end), Duration::ZERO);
        assert_eq!(block.remaining(end + tick), Duration::ZERO);
        assert_eq!(red.transition(ConfirmedTransport, end, UNIX_EPOCH), None);
        assert!(red.pending_timeout);
    }

    #[test]
    fn live_success_and_miss_reset_only_the_streak() {
        let at = Instant::now();
        for outcome in [Hit, Instrumental, Miss] {
            let mut state = ProviderHealth::new("lrc_red");
            let block = state.transition(Network, at, UNIX_EPOCH).unwrap();
            assert_eq!(state.transition(ConfirmedTransport, at, UNIX_EPOCH), None);
            assert!(state.pending_timeout);
            assert_eq!(state.transition(outcome, at, UNIX_EPOCH), None);
            assert!(!state.pending_timeout);
            assert_eq!(state.cooldown, Some(block));
            assert_eq!(state.transition(ConfirmedTransport, at, UNIX_EPOCH), None);
            assert!(state.pending_timeout);
        }
    }

    #[test]
    fn neutral_outcomes_neither_start_nor_interrupt_a_streak() {
        let at = Instant::now();
        for outcome in [
            UnknownTimeout,
            LocalTimeout,
            ProviderBudget,
            Cancelled,
            Inconclusive,
            InvalidCandidate,
            InvalidResponse,
            Ineligible,
            Unclassified,
            Server(499),
            Server(600),
        ] {
            let mut state = ProviderHealth::new("lrcmux");
            assert_eq!(state.transition(outcome, at, UNIX_EPOCH), None);
            assert_eq!(state, ProviderHealth::new("lrcmux"));
            assert_eq!(state.transition(ConfirmedTransport, at, UNIX_EPOCH), None);
            assert_eq!(state.transition(outcome, at, UNIX_EPOCH), None);
            assert!(state.pending_timeout);
            assert_eq!(state.cooldown, None);
            let block = state
                .transition(ConfirmedTransport, at, UNIX_EPOCH)
                .unwrap();
            assert_eq!(block.reason, CooldownReason::ConsecutiveTimeouts);
        }
    }

    #[test]
    fn server_and_network_failures_block_immediately_and_clear_streak() {
        let at = Instant::now();
        for (outcome, reason) in [
            (Network, CooldownReason::Network),
            (Server(500), CooldownReason::Server(500)),
            (Server(504), CooldownReason::Server(504)),
            (Server(599), CooldownReason::Server(599)),
        ] {
            for pending in [false, true] {
                let mut state = ProviderHealth::new("lrcmux");
                state.pending_timeout = pending;
                let block = state.transition(outcome, at, UNIX_EPOCH).unwrap();
                assert_eq!(block.reason, reason);
                assert_eq!(block.duration, Duration::from_secs(600));
                assert_eq!(block.blocked_until, 600);
                assert!(!state.pending_timeout);
            }
        }
    }

    #[test]
    fn rate_limit_honors_delay_and_date_with_five_minute_floor() {
        let at = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_millis(100_250);
        let delay = |s| Some(RetryAfter::Delay(Duration::from_secs(s)));
        let date = |s| Some(RetryAfter::Date(UNIX_EPOCH + Duration::from_secs(s)));
        for (retry, millis, expiry) in [
            (None, 300_000, 401),
            (delay(0), 300_000, 401),
            (delay(60), 300_000, 401),
            (delay(300), 300_000, 401),
            (delay(900), 900_000, 1001),
            (date(99), 300_000, 401),
            (date(400), 300_000, 401),
            (date(901), 800_750, 901),
        ] {
            let mut state = ProviderHealth::new("lrc_red");
            assert_eq!(state.transition(ConfirmedTransport, at, wall), None);
            let block = state.transition(RateLimited(retry), at, wall).unwrap();
            assert_eq!(block.reason, CooldownReason::RateLimited(retry));
            assert_eq!(block.duration, Duration::from_millis(millis));
            assert_eq!(block.blocked_until, expiry);
            assert!(!state.pending_timeout);
        }
    }

    #[test]
    fn extreme_retry_after_saturates_only_the_unix_timestamp() {
        let at = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(1);
        for delay in [Duration::from_secs(u64::MAX), Duration::MAX] {
            let mut state = ProviderHealth::new("lrcmux");
            let retry = Some(RetryAfter::Delay(delay));
            let block = state.transition(RateLimited(retry), at, wall).unwrap();
            assert_eq!(block.blocked_until, i64::MAX);
            assert_eq!(block.remaining(at), delay);
            let later = Duration::from_secs(600);
            assert_eq!(block.remaining(at + later), delay - later);
            assert_eq!(state.transition(Network, at + later, wall), None);
            assert_eq!(state.cooldown, Some(block));
        }
        let before = UNIX_EPOCH - Duration::from_millis(1500);
        assert_eq!(Cooldown::unix_expiry(before, Duration::ZERO), -1);
        assert_eq!(Cooldown::unix_expiry(before, Duration::from_secs(2)), 1);
    }

    #[test]
    fn only_a_later_monotonic_expiry_replaces_an_existing_decision() {
        let at = Instant::now();
        let mut state = ProviderHealth::new("lrc_red");
        let first = state.transition(Network, at, UNIX_EPOCH).unwrap();
        let later = at + Duration::from_secs(300);
        let wall = UNIX_EPOCH + Duration::from_secs(300);
        assert_eq!(state.transition(RateLimited(None), at, UNIX_EPOCH), None);
        assert_eq!(state.transition(RateLimited(None), later, wall), None);
        assert_eq!(state.cooldown, Some(first));
        let extended = state.transition(Server(503), later, wall).unwrap();
        assert_eq!(extended.blocked_until, 900);
        assert_eq!(extended.reason, CooldownReason::Server(503));
        assert_eq!(state.cooldown, Some(extended));
    }

    #[test]
    fn lrclib_and_unrecognized_providers_are_excluded() {
        for id in ["lrclib", "other"] {
            let mut state = ProviderHealth::new(id);
            for outcome in [
                ConfirmedTransport,
                ConfirmedTransport,
                RateLimited(None),
                Network,
                Server(503),
            ] {
                assert_eq!(state.transition(outcome, Instant::now(), UNIX_EPOCH), None);
                assert_eq!(state, ProviderHealth::new(id));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::models::{MatchConfidence, SyncLevel};

    pub(super) fn test_db() -> Db {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn).unwrap();
        Db::new(conn)
    }

    #[test]
    fn cancelled_observation_consumes_capability_without_a_receipt() {
        let consumer = ObservationConsumer::default();
        let mut pending = Some(consumer.pending(0, Instant::now() + Duration::from_secs(3)));
        let outcome = Outcome {
            id: "lrclib",
            origin: Origin::Live(Duration::ZERO),
            phase: Phase::DecoderExecution,
            result: Err(ProviderFailure::new(
                FailureKind::Cancelled,
                AppError::Network("lyrics lookup cancelled".into()),
            )),
        };
        assert_eq!(
            outcome.observe(&mut pending),
            Some(Err(Rejected::Cancelled))
        );
        assert_eq!(outcome.observe(&mut pending), None);
        assert_eq!(consumer.receipt(0), None);
    }

    #[tokio::test(start_paused = true)]
    async fn observation_single_use_equal_times_bounded_replacement_and_exhaustion() {
        let consumer = ObservationConsumer::default();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(3);
        let mut outcome = Outcome {
            id: "lrclib",
            origin: Origin::Live(Duration::from_millis(12)),
            phase: Phase::Adapter,
            result: Ok(None),
        };
        let mut pending = Some(consumer.pending(0, deadline));
        assert_eq!(outcome.observe(&mut pending), Some(Ok(1)));
        assert_eq!(outcome.observe(&mut pending), None);
        let first = consumer.receipt(0).unwrap();
        assert_eq!(first.provider, outcome.id);
        assert_eq!(first.outcome, ObservationOutcome::Miss);
        assert_eq!(first.latency, Duration::from_millis(12));
        assert_eq!(consumer.receipt(1), None);
        assert_eq!(consumer.receipt(2), None);
        outcome.result = Err(work::timeout());
        for ordinal in 2..=10_000 {
            let mut pending = Some(consumer.pending(0, deadline));
            assert_eq!(outcome.observe(&mut pending), Some(Ok(ordinal)));
        }
        let last = consumer.receipt(0).unwrap();
        assert_eq!(last.ordinal, 10_000);
        assert_eq!(last.accepted_at, first.accepted_at);
        assert_eq!(last.outcome, ObservationOutcome::UnknownTimeout);
        assert_eq!(consumer.slots.len(), 3);
        assert!(!std::mem::needs_drop::<EvidenceReceipt>());
        let mut expired = Some(consumer.pending(0, deadline));
        tokio::time::advance(Duration::from_secs(3)).await;
        assert_eq!(outcome.observe(&mut expired), Some(Err(Rejected::Expired)));
        assert_eq!(consumer.receipt(0), Some(last));
        let full = EvidenceReceipt {
            ordinal: u128::MAX,
            ..last
        };
        consumer.slots[0].lock().unwrap().latest = Some(full);
        let mut pending = Some(consumer.pending(0, deadline + Duration::from_secs(1)));
        assert_eq!(
            outcome.observe(&mut pending),
            Some(Err(Rejected::OrdinalExhausted))
        );
        assert_eq!(consumer.receipt(0), Some(full));
    }

    #[test]
    fn observation_local_phases_and_classified_metadata_are_preserved() {
        let consumer = ObservationConsumer::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        for phase in [
            Phase::Idle,
            Phase::Adapter,
            Phase::ProviderAdmission,
            Phase::DecoderQueue,
            Phase::DecoderExecution,
            Phase::DatabaseQueue,
            Phase::DatabaseExecution,
            Phase::CandidateValidationQueue,
            Phase::CandidateValidation,
        ] {
            consumer
                .pending(1, deadline)
                .accept(&Err(work::timeout()), phase, Duration::ZERO)
                .unwrap();
            let receipt = consumer.receipt(1).unwrap();
            assert_eq!(receipt.phase, phase);
            assert_eq!(receipt.outcome, ObservationOutcome::UnknownTimeout);
        }
        let retry = Some(RetryAfter::Delay(Duration::from_secs(42)));
        for (kind, expected) in [
            (
                FailureKind::RateLimited { retry_after: retry },
                ObservationOutcome::RateLimited(retry),
            ),
            (
                FailureKind::Server { status: 504 },
                ObservationOutcome::Server(504),
            ),
            (FailureKind::Network, ObservationOutcome::Network),
            (
                FailureKind::InvalidResponse,
                ObservationOutcome::InvalidResponse,
            ),
        ] {
            let result = Err(ProviderFailure::new(
                kind,
                AppError::Network("timed out".into()),
            ));
            consumer
                .pending(2, deadline)
                .accept(&result, Phase::Adapter, Duration::ZERO)
                .unwrap();
            assert_eq!(consumer.receipt(2).unwrap().outcome, expected);
        }
        assert_eq!(consumer.receipt(1).unwrap().ordinal, 9);
        assert_eq!(consumer.receipt(2).unwrap().ordinal, 4);
    }

    #[tokio::test(start_paused = true)]
    async fn health_admission_pairs_absolute_dates_conservatively_and_keeps_relative_origin() {
        let accepted = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        let delay = Duration::from_secs(900);
        for retry in [RetryAfter::Date(wall + delay), RetryAfter::Delay(delay)] {
            let consumer = ObservationConsumer::default();
            let deadline = accepted + Duration::from_secs(1);
            // Delays of 2s before the wall sample and 3s after it must not backdate expiry.
            let sampled = std::cell::Cell::new(false);
            let ordinal = consumer.pending(1, deadline).store_with_clock(
                ObservationOutcome::RateLimited(Some(retry)),
                Phase::Adapter,
                Duration::ZERO,
                ..deadline,
                || {
                    if sampled.get() {
                        accepted + Duration::from_secs(5)
                    } else {
                        accepted
                    }
                },
                || {
                    sampled.set(true);
                    wall + Duration::from_secs(2)
                },
            );
            assert_eq!(ordinal, Ok(1));
            assert_eq!(consumer.receipt(1).unwrap().accepted_at, accepted);
            let block = consumer.health(1).1.unwrap();
            let end = match retry {
                RetryAfter::Date(_) => {
                    assert_eq!(block.blocked_until, 900);
                    assert_eq!(block.remaining(accepted + delay), Duration::from_secs(3));
                    accepted + Duration::from_secs(903)
                }
                RetryAfter::Delay(_) => {
                    assert_eq!(block.started_at, accepted);
                    assert_eq!(block.duration, delay);
                    accepted + delay
                }
            };
            let tick = Duration::from_nanos(1);
            assert_eq!(block.remaining(end - tick), tick);
            assert_eq!(block.remaining(end), Duration::ZERO);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_relative_projection_excludes_two_second_sample_delay() {
        let consumer = ObservationConsumer::default();
        let accepted = Instant::now();
        let delay = Duration::from_secs(900);
        let gap = Duration::from_secs(2);
        let wall = SystemTime::UNIX_EPOCH + gap;
        let mut sample = accepted;
        let ordinal = consumer
            .pending(1, accepted + Duration::from_secs(1))
            .store_with_clock(
                ObservationOutcome::RateLimited(Some(RetryAfter::Delay(delay))),
                Phase::Adapter,
                Duration::ZERO,
                ..accepted + Duration::from_secs(1),
                || std::mem::replace(&mut sample, accepted + gap),
                || wall,
            )
            .unwrap();
        let write = consumer.write_for(1, ordinal).unwrap();
        let row = write.block.row(write.provider);
        assert_eq!(row.blocked_until, 900);
        let restored = Cooldown::restore(row.blocked_until, wall, accepted + gap).unwrap();
        let tick = Duration::from_nanos(1);
        for block in [write.block, restored] {
            assert_eq!(block.remaining(accepted + delay - tick), tick);
            assert_eq!(block.remaining(accepted + delay), Duration::ZERO);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_projects_absolute_and_relative_deadlines_across_restart() {
        let at = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        let tick = Duration::from_nanos(1);
        let seconds = Duration::from_secs;
        for (retry, until) in [
            (RetryAfter::Date(wall + seconds(900)), 903),
            (RetryAfter::Delay(seconds(900)), 900),
        ] {
            let consumer = ObservationConsumer::default();
            let mut times = match retry {
                RetryAfter::Date(_) => [at, at + seconds(5)],
                RetryAfter::Delay(_) => [at, at],
            }
            .into_iter();
            let mut walls = match retry {
                RetryAfter::Date(_) => [wall + seconds(2), wall + seconds(5)],
                RetryAfter::Delay(_) => [wall, wall],
            }
            .into_iter();
            let n = consumer
                .pending(1, at + seconds(1))
                .store_with_clock(
                    ObservationOutcome::RateLimited(Some(retry)),
                    Phase::Adapter,
                    Duration::ZERO,
                    ..at + seconds(1),
                    || times.next().unwrap(),
                    || walls.next().unwrap(),
                )
                .unwrap();
            let write = consumer.write_for(1, n).unwrap();
            let row = write.block.row(write.provider);
            assert_eq!(row.retry_after, Some(900));
            assert_eq!(row.blocked_until, until);
            let end = seconds(until as u64);
            let restored = Cooldown::restore(until, wall + seconds(12), at + seconds(13)).unwrap();
            assert_eq!(restored.remaining(at + end + seconds(1) - tick), tick);
            assert_eq!(restored.remaining(at + end + seconds(1)), Duration::ZERO);
            assert_eq!(Cooldown::restore(until, wall + end, at), None);
            assert_eq!(Cooldown::restore(until, wall + end + tick, at), None);
        }
        assert_eq!(Cooldown::restore(0, wall - tick, at), None);
        assert_eq!(Cooldown::restore(i64::MIN, wall, at), None);
        assert_eq!(
            Cooldown::restore(i64::MAX, wall - seconds(1), at)
                .unwrap()
                .remaining(at),
            seconds(i64::MAX as u64 + 1)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn health_acceptance_is_synchronous_and_preserves_a_stronger_decision() {
        let consumer = ObservationConsumer::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        let earlier = consumer.pending(1, deadline);
        let retry = Some(RetryAfter::Delay(Duration::from_secs(900)));
        let limited = Err(ProviderFailure::new(
            FailureKind::RateLimited { retry_after: retry },
            AppError::Network("limited".into()),
        ));
        assert_eq!(
            consumer
                .pending(1, deadline)
                .accept(&limited, Phase::Adapter, Duration::ZERO),
            Ok(1)
        );
        let (pending, block) = consumer.health(1);
        let block = block.unwrap();
        assert!(!pending);
        assert_eq!(block.reason, CooldownReason::RateLimited(retry));
        assert_eq!(block.duration, Duration::from_secs(900));
        assert_eq!(block.started_at, consumer.receipt(1).unwrap().accepted_at);
        let weaker = Err(ProviderFailure::new(
            FailureKind::Network,
            AppError::Network("interrupted".into()),
        ));
        assert_eq!(
            earlier.accept(&weaker, Phase::Adapter, Duration::ZERO),
            Ok(2)
        );
        assert_eq!(
            consumer.receipt(1).unwrap().outcome,
            ObservationOutcome::Network
        );
        assert_eq!(consumer.health(1), (false, Some(block)));
        assert_eq!(consumer.health(2), (false, None));
        assert_eq!(ObservationConsumer::default().health(1), (false, None));
    }

    #[tokio::test(start_paused = true)]
    async fn health_acceptance_rejections_cannot_establish_a_block() {
        let consumer = ObservationConsumer::default();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(3);
        let accept = |at, kind| {
            let result = Err(ProviderFailure::new(
                kind,
                AppError::Network("error".into()),
            ));
            consumer
                .pending(2, at)
                .accept(&result, Phase::Adapter, Duration::ZERO)
        };
        assert_eq!(accept(now, FailureKind::Network), Err(Rejected::Expired));
        assert_eq!(
            accept(deadline, FailureKind::Cancelled),
            Err(Rejected::Cancelled)
        );
        assert_eq!(consumer.receipt(2), None);
        assert_eq!(consumer.health(2), (false, None));
        let full = EvidenceReceipt {
            provider: "lrcmux",
            ordinal: u128::MAX,
            accepted_at: now,
            latency: Duration::ZERO,
            phase: Phase::Adapter,
            outcome: ObservationOutcome::Miss,
        };
        consumer.slots[2].lock().unwrap().latest = Some(full);
        assert_eq!(
            accept(deadline, FailureKind::Network),
            Err(Rejected::OrdinalExhausted)
        );
        assert_eq!(consumer.receipt(2), Some(full));
        assert_eq!(consumer.health(2), (false, None));
    }

    #[test]
    fn observation_concurrent_acceptance_serializes_one_provider() {
        let consumer = ObservationConsumer::default();
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let pending = consumer.pending(0, Instant::now() + Duration::from_secs(10));
                        start.wait();
                        pending
                            .accept(&Ok(None), Phase::Adapter, Duration::ZERO)
                            .unwrap()
                    })
                })
                .collect();
            let mut ordinals: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            ordinals.sort_unstable();
            assert_eq!(ordinals, [1, 2, 3, 4, 5, 6, 7, 8]);
        });
        assert_eq!(consumer.receipt(0).unwrap().ordinal, 8);
    }

    pub(super) fn assert_error(result: ResolveResult, expected: &AppError) {
        let actual = result.unwrap_err();
        assert_eq!(
            std::mem::discriminant(&actual),
            std::mem::discriminant(expected)
        );
        assert_eq!(actual.message(), expected.message());
    }

    #[test]
    fn owned_result_preserves_every_app_error_variant_and_message() {
        for error in [
            AppError::Database("database detail".into()),
            AppError::Io("io detail".into()),
            AppError::Scan("scan detail".into()),
            AppError::NotFound("not found detail".into()),
            AppError::Network("network detail".into()),
            AppError::Provider("provider detail".into()),
            AppError::Player("player detail".into()),
        ] {
            let result = Err(error);
            assert_error(owned_result(&result), result.as_ref().unwrap_err());
        }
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
    fn service_has_one_provider_in_phase2a() {
        let client = reqwest::Client::new();
        let registry = crate::lyrics::provider::LyricsRegistry::from_settings(&test_db())
            .expect("registry from_settings should succeed");
        let service = LyricsService::new(test_db(), client, registry);
        assert!(service.has_providers());
        assert_eq!(service.provider_count(), 1);
    }

    #[test]
    fn fingerprint_hash_is_deterministic() {
        let client = reqwest::Client::new();
        let registry = crate::lyrics::provider::LyricsRegistry::from_settings(&test_db())
            .expect("registry from_settings should succeed");
        let service = LyricsService::new(test_db(), client, registry);

        let input = crate::lyrics::models::TrackMetadataInput {
            isrc: Some("USUM70824409".to_string()),
            title: "Never Gonna Give You Up".to_string(),
            artist: Some("Rick Astley".to_string()),
            album: Some("Whenever You Need Somebody".to_string()),
            duration_ms: Some(213000),
            version: None,
        };

        let hash1 = service.compute_fingerprint_hash(&input);
        let hash2 = service.compute_fingerprint_hash(&input);
        assert_eq!(hash1, hash2);
        assert_eq!(hash1.len(), 64);
    }

    #[test]
    fn nfc_equivalent_inputs_produce_same_hash() {
        let client = reqwest::Client::new();
        let registry = crate::lyrics::provider::LyricsRegistry::from_settings(&test_db())
            .expect("registry from_settings should succeed");
        let service = LyricsService::new(test_db(), client, registry);

        let precomposed = crate::lyrics::models::TrackMetadataInput {
            isrc: None,
            title: "Caf\u{00e9}".to_string(),
            artist: None,
            album: None,
            duration_ms: None,
            version: None,
        };
        let decomposed = crate::lyrics::models::TrackMetadataInput {
            isrc: None,
            title: "Cafe\u{0301}".to_string(),
            artist: None,
            album: None,
            duration_ms: None,
            version: None,
        };

        assert_eq!(
            service.compute_fingerprint_hash(&precomposed),
            service.compute_fingerprint_hash(&decomposed)
        );
    }

    #[test]
    fn sync_level_rank_ordering() {
        assert!(SyncLevel::None.rank() < SyncLevel::Line.rank());
        assert!(SyncLevel::Line.rank() < SyncLevel::Word.rank());
        assert!(SyncLevel::Word.rank() < SyncLevel::Syllable.rank());
        assert_eq!(SyncLevel::Syllable.rank(), 3);
    }

    #[test]
    fn match_confidence_rank_ordering() {
        assert!(MatchConfidence::Unknown.rank() < MatchConfidence::TitleArtist.rank());
        assert!(MatchConfidence::TitleArtist.rank() < MatchConfidence::TitleArtistDuration.rank());
        assert!(
            MatchConfidence::TitleArtistDuration.rank() < MatchConfidence::FullSignature.rank()
        );
        assert!(MatchConfidence::FullSignature.rank() < MatchConfidence::ExactIsrc.rank());
        assert_eq!(MatchConfidence::ExactIsrc.rank(), 5);
    }

    #[tokio::test]
    async fn service_cache_hit_returns_cached_lyrics() {
        let client = reqwest::Client::new();
        let registry = crate::lyrics::provider::LyricsRegistry::from_settings(&test_db())
            .expect("registry from_settings should succeed");
        let db = test_db();
        let service = LyricsService::new(db.clone(), client, registry);

        let input = crate::lyrics::models::TrackMetadataInput {
            isrc: Some("USUM70824409".to_string()),
            title: "Never Gonna Give You Up".to_string(),
            artist: Some("Rick Astley".to_string()),
            album: Some("Whenever You Need Somebody".to_string()),
            duration_ms: Some(213000),
            version: None,
        };

        let fingerprint = crate::lyrics::matching::build_fingerprint(&input);
        let fingerprint_hash = crate::lyrics::matching::fingerprint_hash(&fingerprint);

        // Pre-populate cache with expected lyrics.
        let expected = crate::lyrics::models::UnifiedLyrics {
            fingerprint: fingerprint.clone(),
            provider: "lrclib".to_string(),
            provider_track_id: Some("42".to_string()),
            sync_level: crate::lyrics::models::SyncLevel::None,
            match_confidence: crate::lyrics::models::MatchConfidence::TitleArtist,
            matching_method: "title_artist".to_string(),
            plain: Some("Test lyrics".to_string()),
            lines: vec![],
            instrumental: false,
            language: None,
            attribution: None,
            fetched_at: 0,
            ttl_seconds: Some(3600),
        };
        crate::lyrics::cache::write_cache(&db, &fingerprint_hash, "lrclib", &expected, Some(3600))
            .unwrap();

        let result = service.resolve(&input).await.unwrap();
        assert!(result.is_some());
        let lyrics = result.unwrap();
        assert_eq!(lyrics.plain, Some("Test lyrics".to_string()));
        assert_eq!(lyrics.provider, "lrclib");
        assert_eq!(service.observations.receipt(0), None);
        #[cfg(feature = "commercial")]
        {
            let mut cold = input;
            cold.title.push_str(" (uncached)");
            assert_eq!(service.provider_count(), 1);
            assert_eq!(service.resolve(&cold).await.unwrap(), None);
            for index in 0..IDS.len() {
                assert_eq!(service.observations.receipt(index), None);
            }
        }
    }

    #[tokio::test]
    async fn service_cache_miss_no_provider_returns_none() {
        let client = reqwest::Client::new();
        let registry = crate::lyrics::provider::LyricsRegistry::new();
        let service = LyricsService::new(test_db(), client, registry);

        let input = crate::lyrics::models::TrackMetadataInput {
            isrc: Some("USUM70824409".to_string()),
            title: "No Provider Track".to_string(),
            artist: Some("No Provider Artist".to_string()),
            album: None,
            duration_ms: None,
            version: None,
        };

        let result = service.resolve(&input).await.unwrap();
        assert_eq!(result, None);
        assert_eq!(service.observations.receipt(0), None);
        assert_eq!(service.dedup.len(), 0);
    }
}

#[cfg(all(test, not(feature = "commercial")))]
mod dedup_tests {
    use super::tests::{assert_error, test_db};
    use super::*;
    use crate::lyrics::models::{LyricLine, LyricSyllable, LyricWord, MatchConfidence, SyncLevel};
    use crate::lyrics::provider::{
        CommercialStatus, LyricsProvider, LyricsProviderMeta, RetryAfter, TrackQuery,
    };
    use async_trait::async_trait;
    use futures_util::poll;
    use std::future::Future;
    use std::pin::pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{mpsc, oneshot};
    use tokio::time;

    #[derive(Default)]
    struct LookupCounts {
        started: AtomicUsize,
        dropped: AtomicUsize,
    }

    struct DropProbe<'a>(&'a AtomicUsize);

    impl Drop for DropProbe<'_> {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    enum Reply {
        Decode(Box<dyn FnOnce() -> ClassifiedLookup + Send>),
        Result(ClassifiedLookup),
        AdapterTimeout,
        Panic,
    }

    struct Lookup {
        id: &'static str,
        fingerprint: TrackFingerprint,
        reply: oneshot::Sender<Reply>,
    }

    impl Lookup {
        fn complete(self, result: ResolveResult) {
            assert!(self
                .reply
                .send(Reply::Result(result.map_err(local_error)))
                .is_ok());
        }
    }

    struct ControlledProvider {
        id: &'static str,
        lookups: mpsc::UnboundedSender<Lookup>,
        counts: Arc<LookupCounts>,
    }

    #[async_trait]
    impl LyricsProvider for ControlledProvider {
        fn meta(&self) -> LyricsProviderMeta {
            LyricsProviderMeta {
                id: self.id,
                name: "Controlled lyrics provider",
                max_sync_level: SyncLevel::Line,
                commercial_status: CommercialStatus::Unknown,
                requires_key: false,
                legal_note: None,
            }
        }

        fn is_usable(&self, config: &LyricsProviderConfig) -> bool {
            config.enabled
        }

        fn config_problem(&self, _config: &LyricsProviderConfig) -> Option<String> {
            None
        }

        async fn lookup(&self, _client: &reqwest::Client, _query: &TrackQuery) -> ResolveResult {
            panic!("orchestration must request classified outcomes")
        }

        async fn lookup_classified(
            &self,
            _client: &reqwest::Client,
            query: &TrackQuery,
        ) -> ClassifiedLookup {
            self.counts.started.fetch_add(1, Ordering::SeqCst);
            let _drop_probe = DropProbe(&self.counts.dropped);
            let (reply, response) = oneshot::channel();
            assert!(self
                .lookups
                .send(Lookup {
                    id: self.id,
                    fingerprint: query.fingerprint.clone(),
                    reply,
                })
                .is_ok());
            match response.await.expect("test dropped the provider reply") {
                Reply::Decode(job) => work::decode(job).await,
                Reply::Result(result) => result,
                Reply::AdapterTimeout => {
                    time::timeout(Duration::from_secs(1), std::future::pending())
                        .await
                        .map_err(|_| {
                            ProviderFailure::new(
                                FailureKind::Timeout,
                                AppError::Network("timeout".into()),
                            )
                        })?
                }
                Reply::Panic => panic!("controlled provider panic"),
            }
        }
    }

    type Fixture = (
        Arc<LyricsService>,
        mpsc::UnboundedReceiver<Lookup>,
        Arc<LookupCounts>,
    );

    fn controlled_service() -> Fixture {
        controlled_providers(&["lrclib"])
    }

    fn receipts(service: &LyricsService) -> [Option<EvidenceReceipt>; 3] {
        std::array::from_fn(|i| service.observations.receipt(i))
    }

    fn assert_batch_receipts(
        service: &LyricsService,
        expected: [Option<ObservationOutcome>; 3],
    ) -> [Option<EvidenceReceipt>; 3] {
        let accepted = receipts(service);
        for (i, outcome) in expected.into_iter().enumerate() {
            assert_eq!(
                accepted[i].map(|r| (r.provider, r.outcome, r.ordinal)),
                outcome.map(|o| (IDS[i], o, 1))
            );
        }
        accepted
    }

    fn assert_released(service: &LyricsService) {
        assert_eq!(service.dedup.len(), 0);
        assert_eq!(service.pending.available_permits(), work::MAX_PENDING);
        assert_eq!(
            service.slots.each_ref().map(Slots::available_permits),
            [2, 1, 1]
        );
    }

    // SQLite counts completed statements even if their transaction later rolls back.
    fn total_changes(db: &Db) -> i64 {
        db.with(|conn| Ok(conn.query_row("SELECT total_changes()", [], |row| row.get(0))?))
            .unwrap()
    }

    fn controlled_providers(ids: &[&'static str]) -> Fixture {
        controlled_with_db(test_db(), ids)
    }

    fn controlled_with_db(db: Db, ids: &[&'static str]) -> Fixture {
        controlled_with_clock(db, ids, SystemTime::now)
    }

    fn controlled_with_clock(
        db: Db,
        ids: &[&'static str],
        wall: impl Fn() -> SystemTime,
    ) -> Fixture {
        let (sender, receiver) = mpsc::unbounded_channel();
        let counts = Arc::new(LookupCounts::default());
        let registry = LyricsRegistry::with_test_providers(
            ids.iter()
                .map(|&id| {
                    Arc::new(ControlledProvider {
                        id,
                        lookups: sender.clone(),
                        counts: Arc::clone(&counts),
                    }) as Arc<dyn LyricsProvider>
                })
                .collect(),
        );
        let service = LyricsService::new_with_clock(db, reqwest::Client::new(), registry, wall);
        (Arc::new(service), receiver, counts)
    }

    fn metadata(title: &str) -> TrackMetadataInput {
        TrackMetadataInput {
            isrc: None,
            title: title.into(),
            artist: Some("Artist".into()),
            album: None,
            duration_ms: None,
            version: None,
        }
    }

    fn lyrics(input: &TrackMetadataInput) -> UnifiedLyrics {
        UnifiedLyrics {
            fingerprint: build_fingerprint(input),
            provider: "lrclib".into(),
            provider_track_id: Some(input.title.clone()),
            sync_level: SyncLevel::None,
            match_confidence: MatchConfidence::TitleArtist,
            matching_method: "title_artist".into(),
            plain: Some(format!("Lyrics for {}", input.title)),
            lines: Vec::new(),
            instrumental: false,
            language: None,
            attribution: None,
            fetched_at: 123,
            ttl_seconds: Some(3600),
        }
    }

    fn timed(input: &TrackMetadataInput, id: &str, level: SyncLevel) -> UnifiedLyrics {
        let mut hit = lyrics(input);
        hit.provider = id.into();
        hit.plain = None;
        hit.sync_level = level;
        let mut line = LyricLine {
            id: "line".into(),
            text: "Hello".into(),
            start_ms: 100,
            end_ms: Some(500),
            words: vec![],
        };
        if matches!(level, SyncLevel::Word | SyncLevel::Syllable) {
            let mut word = LyricWord {
                id: "word".into(),
                text: "Hello".into(),
                start_ms: 120,
                end_ms: 450,
                syllables: vec![],
            };
            if level == SyncLevel::Syllable {
                word.syllables.push(LyricSyllable {
                    id: "syllable".into(),
                    text: "Hel".into(),
                    start_ms: 120,
                    end_ms: 250,
                });
            }
            line.words.push(word);
        }
        hit.lines.push(line);
        hit
    }

    fn candidate(id: &'static str, origin: Origin, hit: &UnifiedLyrics) -> Outcome {
        Outcome {
            id,
            origin,
            phase: Phase::Adapter,
            result: validate_candidate(id, &hit.fingerprint, SyncLevel::Syllable, hit.clone()),
        }
    }

    #[test]
    fn instrumental_confidence_filters_vocals_before_ranking_in_every_permutation() {
        let input = metadata("three-way conflict");
        let weak = timed(&input, "lrc_red", SyncLevel::Word);
        let mut strong = timed(&input, "lrclib", SyncLevel::Line);
        strong.match_confidence = MatchConfidence::ExactIsrc;
        // Without instrumental evidence the weaker word match must win on sync.
        let vocals = vec![
            candidate("lrc_red", Origin::Cache, &weak),
            candidate("lrclib", Origin::Cache, &strong),
        ];
        assert_eq!(select(vocals).unwrap().as_ref(), Some(&weak));
        let mut instrumental = lyrics(&input);
        instrumental.provider = "lrcmux".into();
        instrumental.instrumental = true;
        instrumental.plain = None;
        instrumental.match_confidence = MatchConfidence::FullSignature;
        for (confidence, vocal_wins) in [
            (MatchConfidence::ExactIsrc, true),
            (MatchConfidence::FullSignature, true),
            (MatchConfidence::TitleArtistDuration, false),
        ] {
            strong.match_confidence = confidence;
            let hits = [
                ("lrc_red", &weak),
                ("lrclib", &strong),
                ("lrcmux", &instrumental),
            ];
            let expected = if vocal_wins { &strong } else { &instrumental };
            for order in [
                [0, 1, 2],
                [0, 2, 1],
                [1, 0, 2],
                [1, 2, 0],
                [2, 0, 1],
                [2, 1, 0],
            ] {
                let outcomes = order.map(|i| candidate(hits[i].0, Origin::Cache, hits[i].1));
                assert_eq!(select(outcomes.into()).unwrap().as_ref(), Some(expected));
            }
        }
    }

    #[test]
    fn strongest_instrumental_sets_the_floor_and_contradictory_hits_are_excluded() {
        let input = metadata("instrumental");
        let mut vocal = lyrics(&input);
        vocal.match_confidence = MatchConfidence::TitleArtistDuration;
        let mut weak = lyrics(&input);
        weak.provider = "lrc_red".into();
        weak.instrumental = true;
        weak.plain = None;
        let mut strong = weak.clone();
        strong.provider = "lrcmux".into();
        strong.match_confidence = MatchConfidence::FullSignature;
        let choose = |hit: &UnifiedLyrics| {
            select(vec![
                candidate("lrcmux", Origin::Live(Duration::ZERO), hit),
                candidate("lrclib", Origin::Cache, &vocal),
                candidate("lrc_red", Origin::Cache, &weak),
            ])
            .unwrap()
            .unwrap()
        };
        assert_eq!(choose(&strong), strong);
        strong.plain = Some("contradiction".into());
        assert_eq!(choose(&strong), vocal);
        strong.plain = None;
        strong.lines = timed(&input, "lrcmux", SyncLevel::Line).lines;
        assert_eq!(choose(&strong), vocal);
    }

    #[test]
    fn rejects_wrong_identity_capability_and_unsubstantiated_sync_levels() {
        let input = metadata("validation");
        let fingerprint = build_fingerprint(&input);
        let reject = |hit, max| {
            let error = validate_candidate("lrclib", &fingerprint, max, hit).unwrap_err();
            assert_eq!(error.kind, FailureKind::InvalidResponse);
        };
        reject(lyrics(&metadata("other")), SyncLevel::Line);
        reject(timed(&input, "lrcmux", SyncLevel::Line), SyncLevel::Line);
        let mut empty = lyrics(&input);
        empty.plain = Some("   ".into());
        reject(empty.clone(), SyncLevel::Line);
        empty.sync_level = SyncLevel::Line;
        empty.plain = Some("plain only".into());
        reject(empty, SyncLevel::Line);
        let mut line = timed(&input, "lrclib", SyncLevel::Line);
        line.lines[0].end_ms = Some(99);
        reject(line, SyncLevel::Line);

        let mut word = timed(&input, "lrclib", SyncLevel::Word);
        reject(word.clone(), SyncLevel::Line);
        for (text, start, end) in [
            (" ", 120, 200),
            ("a", 99, 200),
            ("a", 220, 200),
            ("a", 120, 501),
        ] {
            let token = &mut word.lines[0].words[0];
            token.text = text.into();
            token.start_ms = start;
            token.end_ms = end;
            reject(word.clone(), SyncLevel::Word);
        }
        word.lines[0].words.clear();
        reject(word, SyncLevel::Word);
        let mut nested = timed(&input, "lrclib", SyncLevel::Syllable);
        reject(nested.clone(), SyncLevel::Word);
        for (text, start, end) in [
            (" ", 120, 200),
            ("a", 119, 200),
            ("a", 220, 220),
            ("a", 120, 451),
        ] {
            let token = &mut nested.lines[0].words[0].syllables[0];
            token.text = text.into();
            token.start_ms = start;
            token.end_ms = end;
            reject(nested.clone(), SyncLevel::Syllable);
        }
        nested.lines[0].words[0].syllables.clear();
        reject(nested, SyncLevel::Syllable);
    }

    #[test]
    fn ranks_sync_confidence_cache_latency_then_registry_priority() {
        let input = metadata("ties");
        let mut first = timed(&input, "lrc_red", SyncLevel::Word);
        let mut last = timed(&input, "lrcmux", SyncLevel::Syllable);
        let fast = Origin::Live(Duration::ZERO);
        let slow = Origin::Live(Duration::from_millis(1));
        let winner = |a, b, first: &UnifiedLyrics, last: &UnifiedLyrics| {
            let left = || candidate("lrc_red", a, first);
            let right = || candidate("lrcmux", b, last);
            let result = select(vec![left(), right()]).unwrap().unwrap();
            assert_eq!(select(vec![right(), left()]).unwrap().unwrap(), result);
            result
        };
        last.match_confidence = MatchConfidence::Unknown;
        assert_eq!(winner(Origin::Cache, slow, &first, &last), last);
        first = timed(&input, "lrc_red", SyncLevel::Syllable);
        assert_eq!(winner(slow, Origin::Cache, &first, &last), first);
        first.match_confidence = MatchConfidence::Unknown;
        assert_eq!(winner(fast, Origin::Cache, &first, &last), last);
        assert_eq!(winner(slow, fast, &first, &last), last);
        assert_eq!(winner(fast, fast, &first, &last), first);
        assert_eq!(winner(Origin::Cache, Origin::Cache, &first, &last), first);
    }

    // Drive the real async cache preflight, stopping as soon as the provider is pending.
    async fn next_lookup(
        leader: impl Future<Output = ResolveResult>,
        lookups: &mut mpsc::UnboundedReceiver<Lookup>,
    ) -> Lookup {
        tokio::select! {
            result = leader => panic!("leader completed before provider admission: {result:?}"),
            request = lookups.recv() => request.unwrap(),
        }
    }

    async fn within_deadline<F: Future>(future: F) -> F::Output {
        time::timeout(Duration::from_secs(1), future)
            .await
            .expect("test operation did not complete")
    }

    #[tokio::test(start_paused = true)]
    async fn observation_ordinal_rejection_preserves_lookup_and_cache() {
        let (service, mut requests, counts) = controlled_service();
        let input = metadata("full receipt");
        let full = EvidenceReceipt {
            provider: "lrclib",
            ordinal: u128::MAX,
            accepted_at: Instant::now(),
            latency: Duration::ZERO,
            phase: Phase::Adapter,
            outcome: ObservationOutcome::Miss,
        };
        service.observations.slots[0].lock().unwrap().latest = Some(full);
        let mut leader = pin!(service.resolve(&input));
        let hit = lyrics(&input);
        next_lookup(leader.as_mut(), &mut requests)
            .await
            .complete(Ok(Some(hit.clone())));
        assert_eq!(leader.await.unwrap(), Some(hit.clone()));
        assert_eq!(
            within_deadline(service.resolve(&input)).await.unwrap(),
            Some(hit)
        );
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(receipts(&service), [Some(full), None, None]);
    }

    #[tokio::test(start_paused = true)]
    async fn observation_dropping_leader_before_acceptance_discards_ready_reply() {
        let (service, mut requests, counts) = controlled_providers(&["lrclib", "lrcmux"]);
        let input = metadata("abandoned");
        let mut leader = Box::pin(service.resolve(&input));
        let first = next_lookup(leader.as_mut(), &mut requests).await;
        let other = requests.try_recv().unwrap();
        first.complete(Ok(None));
        drop(leader);
        assert!(other.reply.is_closed());
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 2);
        assert_eq!(receipts(&service), [None; 3]);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn observation_survives_direct_leader_drop_without_followers() {
        let (service, mut requests, _) = controlled_providers(&["lrclib", "lrcmux"]);
        let input = metadata("drop leader");
        let mut leader = Box::pin(service.resolve(&input));
        let first = next_lookup(leader.as_mut(), &mut requests).await;
        let unfinished = requests.try_recv().unwrap();
        first.complete(Ok(None));
        assert!(poll!(leader.as_mut()).is_pending());
        let accepted = service.observations.receipt(0).unwrap();
        assert_eq!(accepted.outcome, ObservationOutcome::Miss);
        assert_eq!(accepted.ordinal, 1);
        assert!(!unfinished.reply.is_closed());
        drop(leader);
        assert!(unfinished.reply.is_closed());
        assert_eq!(receipts(&service), [Some(accepted), None, None]);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn observation_survives_spawned_leader_abort_without_followers() {
        let (service, mut requests, _) = controlled_providers(&["lrclib", "lrcmux"]);
        let leader = spawn_lookup(&service, "abort leader");
        let first = requests.recv().await.unwrap();
        let unfinished = requests.recv().await.unwrap();
        first.complete(Ok(Some(lyrics(&metadata("abort leader")))));
        wait_until(|| service.observations.receipt(0).is_some()).await;
        let accepted = service.observations.receipt(0).unwrap();
        assert_eq!(accepted.outcome, ObservationOutcome::Hit);
        assert_eq!(accepted.ordinal, 1);
        assert!(!unfinished.reply.is_closed());
        assert!(!leader.is_finished());
        leader.abort();
        assert!(leader.await.unwrap_err().is_cancelled());
        assert!(unfinished.reply.is_closed());
        assert_eq!(receipts(&service), [Some(accepted), None, None]);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn observation_survives_global_expiry_while_other_provider_waits() {
        let (service, mut requests, counts) = controlled_providers(&["lrclib", "lrcmux"]);
        let _held = service.slots[2].try_acquire().unwrap();
        let input = metadata("expire leader");
        let mut leader = Box::pin(service.resolve(&input));
        next_lookup(leader.as_mut(), &mut requests)
            .await
            .complete(Ok(None));
        assert!(poll!(leader.as_mut()).is_pending());
        let accepted = service.observations.receipt(0).unwrap();
        time::advance(Duration::from_secs(10)).await;
        assert_error(leader.await, &AppError::Network(DEADLINE_ERROR.into()));
        assert_eq!(service.observations.receipt(0), Some(accepted));
        assert_eq!(service.observations.receipt(2), None);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
    }

    async fn transport_timeout() -> ProviderFailure {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{}", listener.local_addr().unwrap()))
            .timeout(Duration::from_secs(1))
            .send()
            .await
            .unwrap_err();
        assert!(source.is_timeout());
        ProviderFailure::from_transport(source, |_| AppError::Network("timeout".into()))
    }

    #[tokio::test(start_paused = true)]
    async fn health_acceptance_accumulates_before_receipt_replacement_and_survives_late_hit() {
        let timeout = Err(transport_timeout().await);
        let consumer = ObservationConsumer::default();
        let at = Instant::now();
        let deadline = at + Duration::from_secs(3);
        let late = consumer.pending(2, deadline);
        let accept = |result: &ClassifiedLookup| {
            consumer
                .pending(2, deadline)
                .accept(result, Phase::Adapter, Duration::ZERO)
        };
        assert_eq!(accept(&timeout), Ok(1));
        assert_eq!(consumer.health(2), (true, None));
        assert_eq!(accept(&Err(work::timeout())), Ok(2));
        assert_eq!(consumer.health(2), (true, None));
        assert_eq!(accept(&timeout), Ok(3));
        let (pending, block) = consumer.health(2);
        let block = block.unwrap();
        assert!(!pending);
        assert_eq!(block.reason, CooldownReason::ConsecutiveTimeouts);
        assert_eq!(block.started_at, at);
        assert_eq!(block.duration, Duration::from_secs(600));
        let hit = Ok(Some(timed(&metadata("late"), "lrcmux", SyncLevel::Line)));
        assert_eq!(
            late.accept(&hit, Phase::CandidateValidation, Duration::ZERO),
            Ok(4)
        );
        let receipt = consumer.receipt(2).unwrap();
        assert_eq!(receipt.outcome, ObservationOutcome::Hit);
        assert_eq!(receipt.ordinal, 4);
        assert_eq!(consumer.health(2), (false, Some(block)));
    }

    #[tokio::test(start_paused = true)]
    async fn health_acceptance_serializes_concurrent_transitions_by_ordinal() {
        let timeout = Err(transport_timeout().await);
        let hit = Ok(Some(timed(&metadata("race"), "lrc_red", SyncLevel::Line)));
        for mixed in [false, true] {
            let consumer = ObservationConsumer::default();
            let start = std::sync::Barrier::new(2);
            let accept = |result: &ClassifiedLookup| {
                consumer
                    .pending(1, Instant::now() + Duration::from_secs(10))
                    .accept(result, Phase::Adapter, Duration::ZERO)
                    .unwrap()
            };
            if mixed {
                assert_eq!(accept(&timeout), 1);
            }
            let (first, second) = std::thread::scope(|scope| {
                let a = scope.spawn(|| {
                    start.wait();
                    accept(&timeout)
                });
                let b = scope.spawn(|| {
                    start.wait();
                    accept(if mixed { &hit } else { &timeout })
                });
                (a.join().unwrap(), b.join().unwrap())
            });
            let last = if mixed { 3 } else { 2 };
            assert_eq!((first.min(second), first.max(second)), (last - 1, last));
            let receipt = consumer.receipt(1).unwrap();
            assert_eq!(receipt.ordinal, last);
            let hit_last = mixed && second == last;
            assert_eq!(
                receipt.outcome,
                if hit_last {
                    ObservationOutcome::Hit
                } else {
                    ObservationOutcome::ConfirmedTransport
                }
            );
            let (pending, block) = consumer.health(1);
            // Only a hit ordered between the two timeouts breaks the pair.
            if mixed && !hit_last {
                assert!(pending);
                assert_eq!(block, None);
            } else {
                assert!(!pending);
                assert_eq!(block.unwrap().reason, CooldownReason::ConsecutiveTimeouts);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn health_acceptance_survives_leader_drop_and_abort_across_fingerprints() {
        let first = transport_timeout().await;
        let second = transport_timeout().await;
        let (service, mut requests, counts) = controlled_providers(&["lrc_red", "lrcmux"]);
        let input = metadata("first fingerprint");
        let mut leader = Box::pin(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        let unfinished = requests.try_recv().unwrap();
        assert_eq!((request.id, unfinished.id), ("lrc_red", "lrcmux"));
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        assert!(request.reply.send(Reply::Result(Err(first))).is_ok());
        assert!(poll!(leader.as_mut()).is_pending());
        assert_eq!(service.observations.health(1), (true, None));
        drop(leader);
        assert_error(
            follower.await,
            &AppError::Network("lyrics lookup cancelled".into()),
        );
        assert!(unfinished.reply.is_closed());
        assert_eq!(service.observations.receipt(1).unwrap().ordinal, 1);
        assert_eq!(service.observations.health(1), (true, None));
        assert_released(&service);

        let leader = spawn_lookup(&service, "second fingerprint");
        let request = requests.recv().await.unwrap();
        let unfinished = requests.recv().await.unwrap();
        assert_eq!(request.id, "lrc_red");
        assert!(request.reply.send(Reply::Result(Err(second))).is_ok());
        wait_until(|| service.observations.receipt(1).unwrap().ordinal == 2).await;
        let block = service.observations.health(1).1.unwrap();
        assert_eq!(block.reason, CooldownReason::ConsecutiveTimeouts);
        assert!(!leader.is_finished());
        leader.abort();
        assert!(leader.await.unwrap_err().is_cancelled());
        assert!(unfinished.reply.is_closed());
        assert_eq!(service.observations.health(1), (false, Some(block)));
        assert_eq!(service.observations.receipt(2), None);
        assert_eq!(service.observations.health(2), (false, None));
        assert_eq!(counts.started.load(Ordering::SeqCst), 4);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn health_acceptance_excludes_lrclib_and_skips_unknown_provider() {
        let (service, mut requests, counts) = controlled_providers(&["unknown", "lrclib"]);
        let leader = spawn_lookup(&service, "excluded");
        let request = requests.recv().await.unwrap();
        assert_eq!(request.id, "lrclib");
        let failure =
            ProviderFailure::new(FailureKind::Network, AppError::Network("offline".into()));
        assert!(request.reply.send(Reply::Result(Err(failure))).is_ok());
        assert_error(leader.await.unwrap(), &AppError::Network("offline".into()));
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_batch_receipts(&service, [Some(ObservationOutcome::Network), None, None]);
        assert_eq!(service.observations.health(0), (false, None));
    }

    #[tokio::test(start_paused = true)]
    async fn observation_distinguishes_typed_reqwest_and_generic_timeouts() {
        let typed = transport_timeout().await;
        let generic =
            ProviderFailure::new(FailureKind::Timeout, AppError::Network("timeout".into()));
        let (service, mut requests, _) = controlled_service();
        for (failure, expected) in [
            (typed, ObservationOutcome::ConfirmedTransport),
            (generic, ObservationOutcome::UnknownTimeout),
        ] {
            let leader = spawn_lookup(&service, "timeout");
            let request = requests.recv().await.unwrap();
            assert!(request.reply.send(Reply::Result(Err(failure))).is_ok());
            assert_error(leader.await.unwrap(), &AppError::Network("timeout".into()));
            let receipt = service.observations.receipt(0).unwrap();
            assert_eq!(receipt.provider, "lrclib");
            assert_eq!(receipt.outcome, expected);
            assert_eq!(receipt.phase, Phase::Adapter);
        }
        assert_eq!(service.observations.receipt(0).unwrap().ordinal, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_attribution_observation_requires_poll_before_provider_cutoff() {
        for millis in [2999, 3000] {
            let typed = transport_timeout().await;
            let (service, mut requests, _) = controlled_service();
            let input = metadata("ready timeout");
            let before = total_changes(&service.database);
            let mut leader = pin!(service.resolve(&input));
            let request = next_lookup(leader.as_mut(), &mut requests).await;
            let start = Instant::now();
            assert!(request.reply.send(Reply::Result(Err(typed))).is_ok());
            assert_eq!(service.observations.receipt(0), None);
            let latency = Duration::from_millis(millis);
            time::advance(latency).await;
            let expected = if millis == 2999 {
                assert_error(leader.await, &AppError::Network("timeout".into()));
                ObservationOutcome::ConfirmedTransport
            } else {
                assert_error(leader.await, &work::timeout().error);
                ObservationOutcome::ProviderBudget
            };
            let receipt = service.observations.receipt(0).unwrap();
            assert_eq!(receipt.outcome, expected);
            assert_eq!(receipt.ordinal, 1);
            assert_eq!(receipt.latency, latency);
            assert_eq!(receipt.accepted_at, start + latency);
            assert_eq!(total_changes(&service.database), before);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn adapter_tokio_timeout_is_unknown_and_shared_with_followers() {
        let (service, mut requests, counts) = controlled_service();
        let input = metadata("adapter timer");
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        let start = Instant::now();
        assert!(request.reply.send(Reply::AdapterTimeout).is_ok());
        assert!(poll!(leader.as_mut()).is_pending());
        assert_eq!(service.observations.receipt(0), None);
        time::advance(Duration::from_secs(1)).await;
        let expected = AppError::Network("timeout".into());
        assert_error(leader.await, &expected);
        assert_error(follower.await, &expected);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(
            service.observations.receipt(0),
            Some(EvidenceReceipt {
                provider: "lrclib",
                ordinal: 1,
                accepted_at: start + Duration::from_secs(1),
                latency: Duration::from_secs(1),
                phase: Phase::Adapter,
                outcome: ObservationOutcome::UnknownTimeout,
            })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn local_worker_timeout_preserves_other_provider_hit() {
        let (service, mut requests, counts) = controlled_providers(&["lrclib", "lrcmux"]);
        let input = metadata("worker timer");
        let mut leader = pin!(service.resolve(&input));
        let first = next_lookup(leader.as_mut(), &mut requests).await;
        let other = requests.try_recv().unwrap();
        assert_eq!((first.id, other.id), ("lrclib", "lrcmux"));

        // Expire real decoder work inside the still-open provider budget.
        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut worker = pin!(service.decoder.run(deadline, move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
        }));
        assert!(poll!(worker.as_mut()).is_pending());
        ready.await.unwrap();
        time::advance(Duration::from_secs(1)).await;
        let failure = worker.await.unwrap_err();
        assert_eq!(failure.error.message(), work::timeout().error.message());
        assert!(first.reply.send(Reply::Result(Err(failure))).is_ok());
        assert!(poll!(leader.as_mut()).is_pending());
        let receipt = service.observations.receipt(0).unwrap();
        assert_eq!(receipt.outcome, ObservationOutcome::LocalTimeout);
        assert_eq!(receipt.phase, Phase::Adapter);
        assert_eq!(receipt.latency, Duration::from_secs(1));
        assert_eq!(receipt.ordinal, 1);
        assert_eq!(service.observations.receipt(2), None);
        release.send(()).unwrap();
        let mut hit = lyrics(&input);
        hit.provider = other.id.into();
        other.complete(Ok(Some(hit.clone())));
        assert_eq!(leader.await.unwrap(), Some(hit));
        assert_eq!(service.observations.receipt(0), Some(receipt));
        let other = service.observations.receipt(2).unwrap();
        assert_eq!(other.outcome, ObservationOutcome::Hit);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn timeout_attribution_http_server_errors_have_no_timeout_evidence() {
        use crate::lyrics::providers::lrclib::LrclibProvider;
        use mockito::{Matcher, Server};

        for status in [500u16, 504] {
            let mut server = Server::new_async().await;
            let mock = server
                .mock("GET", "/api/get")
                .match_query(Matcher::Any)
                .with_status(status.into())
                .expect(1)
                .create_async()
                .await;
            let query = TrackQuery {
                fingerprint: build_fingerprint(&metadata("server failure")),
            };
            let result = LrclibProvider::for_loopback(&server.url())
                .lookup_classified(&reqwest::Client::new(), &query)
                .await;
            let failure = result.as_ref().unwrap_err();
            assert_eq!(failure.kind, FailureKind::Server { status });
            assert_eq!(failure.timeout_provenance(), None);
            assert_eq!(
                ObservationOutcome::classify(&result, Phase::Adapter),
                ObservationOutcome::Server(status)
            );
            mock.assert_async().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn observation_lrc_red_fallback_has_one_terminal_boundary() {
        use crate::lyrics::providers::lrc_red_for_loopback;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::{TcpListener, TcpStream};

        enum Finish {
            Hit,
            ServerError,
            Cancel,
            ProviderExpiry,
            GlobalExpiry,
        }

        async fn request(listener: &TcpListener, extension: &str) -> TcpStream {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut headers = BufReader::new(&mut socket).lines();
            let line = headers.next_line().await.unwrap().unwrap();
            let path = format!("/s/ZZABC2300001.{extension}");
            assert!(
                line == format!("GET {path} HTTP/1.1") || line == format!("GET {path}? HTTP/1.1")
            );
            while !headers.next_line().await.unwrap().unwrap().is_empty() {}
            socket
        }

        async fn respond(mut socket: TcpStream, status: &str, body: &str) {
            let response = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }

        async fn run(finish: Finish) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let registry = LyricsRegistry::with_test_provider(lrc_red_for_loopback(&base));
            let service = LyricsService::new(test_db(), reqwest::Client::new(), registry);
            let mut input = metadata("Fallback");
            input.isrc = Some("ZZABC2300001".into());
            let hash = service.compute_fingerprint_hash(&input);
            let start = Instant::now();
            let mut leader = Box::pin(service.resolve(&input));
            let fallback = async {
                for (ext, status, body) in [
                    (
                        "json",
                        "200 OK",
                        r#"{"isrc":"ZZABC2300001","title":"Fallback","artist":"Artist"}"#,
                    ),
                    ("ttml", "404 Not Found", ""),
                    ("lyricsfile.yaml", "200 OK", "version: '2.0'\n"),
                ] {
                    let socket = request(&listener, ext).await;
                    assert_eq!(receipts(&service), [None; 3]);
                    time::advance(Duration::from_millis(25)).await;
                    respond(socket, status, body).await;
                }
                request(&listener, "lrc").await
            };
            let socket = tokio::select! {
                result = &mut leader => panic!("finished before LRC: {result:?}"),
                socket = fallback => socket,
            };
            let mut follower = pin!(service.resolve(&input));
            assert!(poll!(follower.as_mut()).is_pending());
            assert_eq!(receipts(&service), [None; 3]);
            time::advance(Duration::from_millis(25)).await;
            let latency = Duration::from_millis(100);
            let mut cached = None;
            let expected = match finish {
                Finish::Hit => {
                    let (entered, ready) = oneshot::channel();
                    let (release, wait) = std::sync::mpsc::channel();
                    *service.decoder.validation_started.lock().unwrap() =
                        Some(Box::new(move || {
                            entered.send(()).unwrap();
                            wait.recv().unwrap();
                        }));
                    respond(socket, "200 OK", "[00:01.50]Found\n").await;
                    tokio::select! {
                        result = &mut leader => panic!("skipped validation: {result:?}"),
                        started = ready => started.unwrap(),
                    }
                    assert_eq!(receipts(&service), [None; 3]);
                    time::advance(Duration::from_millis(20)).await;
                    release.send(()).unwrap();
                    let hit = leader.await.unwrap().unwrap();
                    assert_eq!(hit.provider, "lrc_red");
                    assert_eq!(hit.match_confidence, MatchConfidence::ExactIsrc);
                    assert_eq!(hit.sync_level, SyncLevel::Line);
                    assert_eq!(hit.lines[0].text, "Found");
                    assert_eq!(hit.lines[0].start_ms, 1500);
                    assert_eq!(follower.await.unwrap().as_ref(), Some(&hit));
                    cached = Some(hit);
                    Some((
                        ObservationOutcome::Hit,
                        Phase::CandidateValidation,
                        latency,
                        120,
                    ))
                }
                Finish::ServerError => {
                    respond(socket, "503 Service Unavailable", "").await;
                    let error = AppError::Network("lrc.red: HTTP 503 Service Unavailable".into());
                    assert_error(leader.await, &error);
                    assert_error(follower.await, &error);
                    Some((
                        ObservationOutcome::Server(503),
                        Phase::Adapter,
                        latency,
                        100,
                    ))
                }
                Finish::Cancel => {
                    drop(leader);
                    assert_error(
                        follower.await,
                        &AppError::Network("lyrics lookup cancelled".into()),
                    );
                    None
                }
                Finish::ProviderExpiry | Finish::GlobalExpiry => {
                    let global = matches!(finish, Finish::GlobalExpiry);
                    let deadline = Duration::from_secs(if global { 10 } else { 3 });
                    time::advance(deadline - start.elapsed()).await;
                    let error = if global {
                        AppError::Network(DEADLINE_ERROR.into())
                    } else {
                        work::timeout().error
                    };
                    assert_error(leader.await, &error);
                    assert_error(follower.await, &error);
                    (!global).then_some((
                        ObservationOutcome::ProviderBudget,
                        Phase::Adapter,
                        deadline,
                        3000,
                    ))
                }
            };
            let receipt = expected.map(|(outcome, phase, latency, millis)| EvidenceReceipt {
                provider: "lrc_red",
                ordinal: 1,
                accepted_at: start + Duration::from_millis(millis),
                latency,
                phase,
                outcome,
            });
            assert_eq!(receipts(&service), [None, receipt, None]);
            let (pending, block) = service.observations.health(1);
            assert!(!pending);
            assert_eq!(
                block.map(|b| b.reason),
                matches!(finish, Finish::ServerError).then_some(CooldownReason::Server(503))
            );
            if let Some(block) = block {
                // A new resolution must stop before even the first request of the fallback chain.
                tokio::select! {
                    biased;
                    _ = listener.accept() => panic!("cooldown allowed a new lrc.red connection"),
                    result = service.resolve(&input) => assert_error(
                        result,
                        &AppError::Network(format!("lrc_red provider is rate-limited until {}", block.blocked_until)),
                    ),
                }
                assert_eq!(receipts(&service), [None, receipt, None]);
            }
            let row = cache::read_cache(&service.database, &hash, "lrc_red").unwrap();
            assert_eq!(
                row.map(|r| serde_json::from_str::<UnifiedLyrics>(&r.synced_json).unwrap()),
                cached
            );
            assert_released(&service);
        }

        // Keep paused time stationary while waiting for socket I/O.
        for finish in [
            Finish::Hit,
            Finish::ServerError,
            Finish::Cancel,
            Finish::ProviderExpiry,
            Finish::GlobalExpiry,
        ] {
            let watchdog = std::time::Instant::now() + Duration::from_secs(10);
            tokio::select! {
                () = run(finish) => {}
                () = async { while std::time::Instant::now() < watchdog { tokio::task::yield_now().await; } } => panic!("lrc.red fallback stalled"),
            }
        }
    }

    #[tokio::test]
    async fn observation_lrclib_get_search_fallback_is_one_live_operation() {
        use crate::lyrics::providers::lrclib::LrclibProvider;
        use mockito::{Matcher, Server};

        let mut server = Server::new_async().await;
        let get = server
            .mock("GET", "/api/get")
            .match_query(Matcher::Any)
            .with_status(404)
            .expect(1)
            .create_async()
            .await;
        let search = server.mock("GET", "/api/search").match_query(Matcher::Any)
            .with_body(r#"[{"id":42,"trackName":"Fallback","artistName":"Artist","instrumental":false,"plainLyrics":"Found"}]"#)
            .expect(1).create_async().await;
        let registry =
            LyricsRegistry::with_test_provider(LrclibProvider::for_loopback(&server.url()));
        let service = LyricsService::new(test_db(), reqwest::Client::new(), registry);
        let input = metadata("Fallback");
        let hit = service.resolve(&input).await.unwrap().unwrap();
        assert_eq!(hit.plain.as_deref(), Some("Found"));
        let accepted = service.observations.receipt(0).unwrap();
        assert_eq!(accepted.ordinal, 1);
        assert_eq!(accepted.outcome, ObservationOutcome::Hit);
        assert_eq!(service.resolve(&input).await.unwrap(), Some(hit));
        assert_eq!(service.observations.receipt(0), Some(accepted));
        get.assert_async().await;
        search.assert_async().await;
    }

    #[tokio::test(start_paused = true)]
    async fn same_fingerprint_shares_one_provider_result_and_then_hits_cache() {
        let (service, mut lookups, counts) = controlled_service();
        let input = metadata("Same track");
        let expected = lyrics(&input);
        let mut leader = pin!(service.resolve(&input));
        assert!(poll!(leader.as_mut()).is_pending());
        let lookup = next_lookup(leader.as_mut(), &mut lookups).await;
        assert_eq!(lookup.fingerprint, expected.fingerprint);
        let mut followers: Vec<_> = (0..8).map(|_| Box::pin(service.resolve(&input))).collect();
        for follower in &mut followers {
            assert!(poll!(follower.as_mut()).is_pending());
        }
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.dedup.len(), 1);

        lookup.complete(Ok(Some(expected.clone())));
        assert_eq!(
            within_deadline(leader).await.unwrap(),
            Some(expected.clone())
        );
        assert_eq!(service.dedup.len(), 0);
        for follower in followers {
            assert_eq!(
                within_deadline(follower).await.unwrap(),
                Some(expected.clone())
            );
        }
        let receipt = service.observations.receipt(0).unwrap();
        assert_eq!(receipt.ordinal, 1);
        assert_eq!(receipt.outcome, ObservationOutcome::Hit);
        assert_eq!(
            within_deadline(service.resolve(&input)).await.unwrap(),
            Some(expected)
        );
        assert_eq!(service.observations.receipt(0), Some(receipt));
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn observation_order_for_independent_fingerprints_follows_acceptance() {
        for gap in [Duration::ZERO, Duration::from_millis(25)] {
            different_fingerprints_can_finish_independently(gap).await;
        }
    }

    async fn different_fingerprints_can_finish_independently(gap: Duration) {
        let (service, mut lookups, counts) = controlled_service();
        let first = metadata("First track");
        let second = metadata("Second track");
        let first_result = lyrics(&first);
        let mut second_result = lyrics(&second);
        second_result.instrumental = true;
        second_result.plain = None;
        let mut first_leader = pin!(service.resolve(&first));
        let mut second_leader = pin!(service.resolve(&second));
        assert!(poll!(first_leader.as_mut()).is_pending());
        assert!(poll!(second_leader.as_mut()).is_pending());
        let first_lookup = next_lookup(first_leader.as_mut(), &mut lookups).await;
        let second_lookup = next_lookup(second_leader.as_mut(), &mut lookups).await;
        assert_eq!(first_lookup.fingerprint, first_result.fingerprint);
        assert_eq!(second_lookup.fingerprint, second_result.fingerprint);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_eq!(service.dedup.len(), 2);

        // Make the first response ready first, but poll its owner last.
        first_lookup.complete(Ok(Some(first_result.clone())));
        second_lookup.complete(Ok(Some(second_result.clone())));
        assert_eq!(
            within_deadline(second_leader).await.unwrap(),
            Some(second_result)
        );
        assert_eq!(service.dedup.len(), 1);
        let earlier = service.observations.receipt(0).unwrap();
        assert_eq!(earlier.ordinal, 1);
        assert_eq!(earlier.outcome, ObservationOutcome::Instrumental);
        time::advance(gap).await;
        assert_eq!(
            within_deadline(first_leader).await.unwrap(),
            Some(first_result)
        );
        let later = service.observations.receipt(0).unwrap();
        assert_eq!(later.ordinal, 2);
        assert_eq!(later.outcome, ObservationOutcome::Hit);
        assert_eq!(later.accepted_at, earlier.accepted_at + gap);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn old_followers_keep_the_provider_error_while_a_new_generation_runs() {
        let (service, mut lookups, counts) = controlled_service();
        let input = metadata("Retry track");
        let mut leader = pin!(service.resolve(&input));
        let mut first_follower = pin!(service.resolve(&input));
        let mut second_follower = pin!(service.resolve(&input));
        assert!(poll!(leader.as_mut()).is_pending());
        let lookup = next_lookup(leader.as_mut(), &mut lookups).await;
        assert!(poll!(first_follower.as_mut()).is_pending());
        assert!(poll!(second_follower.as_mut()).is_pending());
        lookup.complete(Err(AppError::Provider("first lookup failed".into())));
        let expected_error = AppError::Provider("first lookup failed".into());
        assert_error(within_deadline(leader).await, &expected_error);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.dedup.len(), 0);
        let hash = service.compute_fingerprint_hash(&input);
        assert!(cache::read_cache(&service.database, &hash, "lrclib")
            .unwrap()
            .is_none());

        let mut retry = pin!(service.resolve(&input));
        let mut retry_follower = pin!(service.resolve(&input));
        assert!(poll!(retry.as_mut()).is_pending());
        let retry_lookup = next_lookup(retry.as_mut(), &mut lookups).await;
        assert!(poll!(retry_follower.as_mut()).is_pending());
        assert_error(within_deadline(first_follower).await, &expected_error);
        assert_error(within_deadline(second_follower).await, &expected_error);
        assert_eq!(service.dedup.len(), 1);

        let expected = lyrics(&input);
        retry_lookup.complete(Ok(Some(expected.clone())));
        assert_eq!(
            within_deadline(retry).await.unwrap(),
            Some(expected.clone())
        );
        assert_eq!(
            within_deadline(retry_follower).await.unwrap(),
            Some(expected)
        );
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn provider_miss_is_shared_and_negative_cached() {
        let (service, mut lookups, counts) = controlled_service();
        let input = metadata("Missing track");
        let mut leader = pin!(service.resolve(&input));
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(leader.as_mut()).is_pending());
        let lookup = next_lookup(leader.as_mut(), &mut lookups).await;
        assert!(poll!(follower.as_mut()).is_pending());

        lookup.complete(Ok(None));
        assert_eq!(within_deadline(leader).await.unwrap(), None);
        assert_eq!(within_deadline(follower).await.unwrap(), None);
        let receipt = service.observations.receipt(0).unwrap();
        assert_eq!(receipt.outcome, ObservationOutcome::Miss);
        assert_eq!(receipt.ordinal, 1);
        let hash = service.compute_fingerprint_hash(&input);
        assert!(
            cache::read_cache(&service.database, &hash, "lrclib")
                .unwrap()
                .unwrap()
                .negative
        );
        assert_eq!(
            within_deadline(service.resolve(&input)).await.unwrap(),
            None
        );
        assert_eq!(service.observations.receipt(0), Some(receipt));
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn positive_and_negative_cache_write_errors_are_shared() {
        let input = metadata("Unwritable track");
        for provider_result in [Some(lyrics(&input)), None] {
            let (service, mut lookups, counts) = controlled_service();
            service
                .database
                .with(|connection| {
                    connection.execute_batch(
                        "CREATE TEMP TRIGGER fail_lyrics_write BEFORE INSERT ON lyrics_cache
                     BEGIN SELECT RAISE(ABORT, 'dedup cache write failed'); END;",
                    )?;
                    Ok(())
                })
                .unwrap();
            let mut leader = pin!(service.resolve(&input));
            let mut follower = pin!(service.resolve(&input));
            assert!(poll!(leader.as_mut()).is_pending());
            let lookup = next_lookup(leader.as_mut(), &mut lookups).await;
            assert!(poll!(follower.as_mut()).is_pending());

            let observed = if provider_result.is_some() {
                ObservationOutcome::Hit
            } else {
                ObservationOutcome::Miss
            };
            lookup.complete(Ok(provider_result));
            let expected = AppError::Database("dedup cache write failed".into());
            assert_error(within_deadline(leader).await, &expected);
            assert_error(within_deadline(follower).await, &expected);
            let receipt = service.observations.receipt(0).unwrap();
            assert_eq!(receipt.outcome, observed);
            assert_eq!(receipt.ordinal, 1);
            let hash = service.compute_fingerprint_hash(&input);
            assert!(cache::read_cache(&service.database, &hash, "lrclib")
                .unwrap()
                .is_none());
            assert_eq!(counts.started.load(Ordering::SeqCst), 1);
            assert_eq!(service.dedup.len(), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn provider_timeout_drops_work_and_publishes_the_same_error() {
        let (service, mut lookups, counts) = controlled_service();
        let input = metadata("Slow track");
        let mut leader = pin!(service.resolve(&input));
        let mut follower = pin!(service.resolve(&input));
        let mut delayed = pin!(service.resolve(&input));
        assert!(poll!(leader.as_mut()).is_pending());
        let lookup = next_lookup(leader.as_mut(), &mut lookups).await;
        assert!(poll!(follower.as_mut()).is_pending());
        assert!(poll!(delayed.as_mut()).is_pending());

        let start = Instant::now();
        time::advance(Duration::from_millis(2999)).await;
        assert!(poll!(leader.as_mut()).is_pending());
        assert_eq!(service.observations.receipt(0), None);
        time::advance(Duration::from_millis(1)).await;
        let expected = AppError::Network("lyrics request exceeded provider timeout of 3s".into());
        assert_error(within_deadline(leader).await, &expected);
        let receipt = service.observations.receipt(0).unwrap();
        assert_eq!(receipt.ordinal, 1);
        assert_eq!(receipt.outcome, ObservationOutcome::ProviderBudget);
        assert_eq!(receipt.phase, Phase::Adapter);
        assert_eq!(receipt.accepted_at, start + Duration::from_secs(3));
        assert_error(within_deadline(follower).await, &expected);
        assert_error(within_deadline(delayed).await, &expected);
        assert_eq!(service.observations.receipt(0), Some(receipt));
        assert!(lookup.reply.is_closed());
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn aborted_leader_drops_provider_work_and_releases_followers() {
        let (service, mut lookups, counts) = controlled_service();
        let input = metadata("Aborted track");
        let leader = {
            let service = Arc::clone(&service);
            let input = input.clone();
            tokio::spawn(async move { service.resolve(&input).await })
        };
        let lookup = within_deadline(lookups.recv()).await.unwrap();
        let mut first_follower = pin!(service.resolve(&input));
        let mut second_follower = pin!(service.resolve(&input));
        assert!(poll!(first_follower.as_mut()).is_pending());
        assert!(poll!(second_follower.as_mut()).is_pending());

        leader.abort();
        let result = within_deadline(first_follower).await;
        assert!(lookup.reply.is_closed());
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 1);
        let expected = AppError::Network("lyrics lookup cancelled".into());
        assert_error(result, &expected);
        assert_error(within_deadline(second_follower).await, &expected);
        assert!(within_deadline(leader).await.unwrap_err().is_cancelled());
        assert_eq!(service.observations.receipt(0), None);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.dedup.len(), 0);

        let mut retry = pin!(service.resolve(&input));
        assert!(poll!(retry.as_mut()).is_pending());
        let lookup = next_lookup(retry.as_mut(), &mut lookups).await;
        let expected = lyrics(&input);
        lookup.complete(Ok(Some(expected.clone())));
        assert_eq!(within_deadline(retry).await.unwrap(), Some(expected));
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn provider_panic_propagates_and_releases_followers() {
        let (service, mut lookups, counts) = controlled_providers(&["lrclib", "lrcmux"]);
        let input = metadata("Panicking track");
        let leader = {
            let service = Arc::clone(&service);
            let input = input.clone();
            tokio::spawn(async move { service.resolve(&input).await })
        };
        let lookup = within_deadline(lookups.recv()).await.unwrap();
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());

        let sibling = lookups.try_recv().unwrap();
        lookup.complete(Ok(None));
        wait_until(|| service.observations.receipt(0).is_some()).await;
        let before = receipts(&service);
        assert_eq!(before[0].unwrap().outcome, ObservationOutcome::Miss);
        assert_eq!(before[2], None);
        assert!(sibling.reply.send(Reply::Panic).is_ok());
        let error = within_deadline(leader).await.unwrap_err();
        assert!(error.is_panic());
        assert_eq!(
            error.into_panic().downcast_ref::<&str>(),
            Some(&"controlled provider panic")
        );
        assert_error(
            within_deadline(follower).await,
            &AppError::Provider("lyrics resolution panicked".into()),
        );
        assert_eq!(receipts(&service), before);
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 2);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_a_follower_keeps_the_leader_and_other_followers_running() {
        let (service, mut lookups, counts) = controlled_service();
        let input = metadata("Shared track");
        let mut leader = pin!(service.resolve(&input));
        let mut surviving_follower = pin!(service.resolve(&input));
        assert!(poll!(leader.as_mut()).is_pending());
        let lookup = next_lookup(leader.as_mut(), &mut lookups).await;
        assert!(poll!(surviving_follower.as_mut()).is_pending());
        {
            let mut cancelled_follower = pin!(service.resolve(&input));
            assert!(poll!(cancelled_follower.as_mut()).is_pending());
        }
        assert_eq!(receipts(&service), [None; 3]);
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 0);
        assert_eq!(service.dedup.len(), 1);

        let expected = lyrics(&input);
        lookup.complete(Ok(Some(expected.clone())));
        assert_eq!(
            within_deadline(leader).await.unwrap(),
            Some(expected.clone())
        );
        let accepted = service.observations.receipt(0).unwrap();
        assert_eq!(accepted.ordinal, 1);
        assert_eq!(
            within_deadline(surviving_follower).await.unwrap(),
            Some(expected)
        );
        assert_eq!(service.observations.receipt(0), Some(accepted));
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn fresh_cache_hit_makes_no_provider_call() {
        let (service, mut lookups, counts) = controlled_service();
        let input = metadata("Cached track");
        let expected = lyrics(&input);
        let hash = service.compute_fingerprint_hash(&input);
        cache::write_cache(
            &service.database,
            &hash,
            "lrclib",
            &expected,
            expected.ttl_seconds,
        )
        .unwrap();

        assert_eq!(
            within_deadline(service.resolve(&input)).await.unwrap(),
            Some(expected)
        );
        assert!(lookups.try_recv().is_err());
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        assert_eq!(service.dedup.len(), 0);
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        // Keep paused time stationary while an OS worker or spawned leader is scheduled.
        let watchdog = std::time::Instant::now() + Duration::from_secs(10);
        while !condition() {
            assert!(
                std::time::Instant::now() < watchdog,
                "condition never became true"
            );
            tokio::task::yield_now().await;
        }
    }

    fn spawn_lookup(
        service: &Arc<LyricsService>,
        title: &str,
    ) -> tokio::task::JoinHandle<ResolveResult> {
        let service = service.clone();
        let input = metadata(title);
        tokio::spawn(async move { service.resolve(&input).await })
    }

    #[tokio::test(start_paused = true)]
    async fn one_generation_dispatches_all_in_order_and_waits_for_every_provider() {
        let (service, mut requests, counts) =
            controlled_providers(&["lrcmux", "lrc_red", "lrclib"]);
        let input = metadata("ensemble");
        let mut leader = pin!(service.resolve(&input));
        let first = next_lookup(leader.as_mut(), &mut requests).await;
        let second = requests.try_recv().unwrap();
        let third = requests.try_recv().unwrap();
        assert_eq!(
            [first.id, second.id, third.id],
            ["lrclib", "lrc_red", "lrcmux"]
        );
        assert_eq!(
            service.slots.each_ref().map(Slots::available_permits),
            [1, 0, 0]
        );
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        let expected = lyrics(&input);
        first.complete(Ok(Some(expected.clone())));
        third.complete(Ok(None));
        assert!(poll!(leader.as_mut()).is_pending());
        assert!(poll!(follower.as_mut()).is_pending());
        second.complete(Err(AppError::Network("temporary".into())));
        assert_eq!(leader.await.unwrap(), Some(expected.clone()));
        assert_eq!(follower.await.unwrap(), Some(expected));
        let hash = service.compute_fingerprint_hash(&input);
        let row = |id| cache::read_cache(&service.database, &hash, id).unwrap();
        assert!(!row("lrclib").unwrap().negative);
        assert!(row("lrc_red").is_none());
        let miss = row("lrcmux").unwrap();
        assert!(miss.negative);
        assert_eq!(miss.ttl_seconds, Some(3600));
        assert_eq!(service.db_worker.observed(), (2, 0));
        assert_eq!(counts.started.load(Ordering::SeqCst), 3);
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 3);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn ranked_winner_is_shared_intact_and_losing_lrclib_hit_is_persisted() {
        for reverse in [false, true] {
            let (service, mut requests, counts) =
                controlled_providers(&["lrc_red", "lrclib", "lrc_red"]);
            let input = metadata("shared winner");
            let hash = service.compute_fingerprint_hash(&input);
            let expired = now() - 1;
            cache::write_cooldown(&service.database, "lrclib", expired, "expired", None).unwrap();
            let changes = service.database.lyrics_cooldown_changes.subscribe();
            let before = total_changes(&service.database);
            let mut winner = timed(&input, "lrc_red", SyncLevel::Line);
            winner.ttl_seconds = Some(7200);
            winner.language = Some("en".into());
            winner.attribution = Some("original credit".into());
            winner.provider_track_id = Some("recording-42".into());
            winner.match_confidence = MatchConfidence::Unknown;
            winner.matching_method = "unspecified".into();
            let other = lyrics(&input);
            let mut leader = pin!(service.resolve(&input));
            let first = next_lookup(leader.as_mut(), &mut requests).await;
            let second = requests.try_recv().unwrap();
            assert_eq!([first.id, second.id], ["lrclib", "lrc_red"]);
            let mut follower = pin!(service.resolve(&input));
            assert!(poll!(follower.as_mut()).is_pending());
            let mut replies = [(first, &other), (second, &winner)];
            if reverse {
                replies.reverse();
            }
            let [(early, a), (late, b)] = replies;
            early.complete(Ok(Some(a.clone())));
            assert!(poll!(leader.as_mut()).is_pending());
            let early_index = usize::from(reverse);
            tokio::select! {
                _ = &mut leader => panic!("generation finished before the second reply"),
                _ = wait_until(|| service.observations.receipt(early_index).is_some()) => {}
            }
            let accepted = service.observations.receipt(early_index).unwrap();
            assert_eq!(accepted.provider, a.provider);
            assert_eq!(accepted.outcome, ObservationOutcome::Hit);
            assert_eq!(accepted.phase, Phase::CandidateValidation);
            assert_eq!(accepted.ordinal, 1);
            assert_eq!(service.observations.receipt(1 - early_index), None);
            time::advance(Duration::from_millis(50)).await;
            late.complete(Ok(Some(b.clone())));
            assert_eq!(leader.await.unwrap(), Some(winner.clone()));
            assert_eq!(service.observations.receipt(early_index), Some(accepted));
            let later = service.observations.receipt(1 - early_index).unwrap();
            assert_eq!(later.provider, b.provider);
            assert_eq!(later.outcome, ObservationOutcome::Hit);
            assert_eq!(later.phase, Phase::CandidateValidation);
            assert_eq!(later.ordinal, 1);
            let row = cache::read_cache(&service.database, &hash, "lrclib")
                .unwrap()
                .unwrap();
            assert_eq!(
                serde_json::from_str::<UnifiedLyrics>(&row.synced_json).unwrap(),
                other
            );
            let winning_row = cache::read_cache(&service.database, &hash, "lrc_red")
                .unwrap()
                .unwrap();
            assert!(!winning_row.negative);
            assert_eq!(winning_row.fetched_at, row.fetched_at);
            assert_eq!(winning_row.ttl_seconds, Some(7200));
            assert_eq!(winning_row.sync_level, "Line");
            assert_eq!(winning_row.match_confidence.as_deref(), Some("Unknown"));
            assert_eq!(winning_row.matching_method.as_deref(), Some("unspecified"));
            assert_eq!(
                serde_json::from_str::<UnifiedLyrics>(&winning_row.synced_json).unwrap(),
                winner
            );
            assert_eq!(total_changes(&service.database) - before, 2);
            assert_eq!(service.db_worker.observed(), (2, 0));
            assert!(!changes.has_changed().unwrap());
            assert_eq!(
                cache::read_cooldown(&service.database, "lrclib")
                    .unwrap()
                    .unwrap()
                    .blocked_until,
                expired
            );
            assert!(check_cooldown(&service.database, "lrclib", None).is_ok());
            assert_eq!(follower.await.unwrap(), Some(winner.clone()));
            assert_eq!(service.resolve(&input).await.unwrap(), Some(winner));
            assert_eq!(total_changes(&service.database) - before, 2);
            assert_eq!(service.db_worker.observed(), (3, 0));
            assert_eq!(counts.started.load(Ordering::SeqCst), 2);
            assert_eq!(service.dedup.len(), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn batch_caches_instrumental_but_skips_invalid_and_inconclusive_results() {
        let (service, mut requests, _) = controlled_providers(&["lrclib", "lrc_red", "lrcmux"]);
        let input = metadata("instrumental");
        let hash = service.compute_fingerprint_hash(&input);
        let mut leader = pin!(service.resolve(&input));
        let invalid = next_lookup(leader.as_mut(), &mut requests).await;
        let hit = requests.try_recv().unwrap();
        let ambiguous = requests.try_recv().unwrap();
        let mut instrumental = lyrics(&input);
        instrumental.provider = hit.id.into();
        instrumental.instrumental = true;
        instrumental.plain = None;
        invalid.complete(Ok(Some(lyrics(&metadata("wrong recording")))));
        hit.complete(Ok(Some(instrumental.clone())));
        let failure = ProviderFailure::new(
            FailureKind::Inconclusive,
            AppError::Provider("ambiguous".into()),
        );
        assert!(ambiguous.reply.send(Reply::Result(Err(failure))).is_ok());
        assert_eq!(leader.await.unwrap(), Some(instrumental.clone()));
        for (index, expected) in [
            ObservationOutcome::InvalidCandidate,
            ObservationOutcome::Instrumental,
            ObservationOutcome::Inconclusive,
        ]
        .into_iter()
        .enumerate()
        {
            let receipt = service.observations.receipt(index).unwrap();
            assert_eq!(receipt.provider, IDS[index]);
            assert_eq!(receipt.outcome, expected);
            assert_eq!(receipt.ordinal, 1);
        }
        assert_eq!(
            service.observations.receipt(0).unwrap().phase,
            Phase::CandidateValidation
        );
        let row = |id| cache::read_cache(&service.database, &hash, id).unwrap();
        assert!(row("lrclib").is_none());
        assert!(row("lrcmux").is_none());
        let hit = row("lrc_red").unwrap();
        assert!(!hit.negative);
        assert_eq!(
            serde_json::from_str::<UnifiedLyrics>(&hit.synced_json).unwrap(),
            instrumental
        );
    }

    #[tokio::test(start_paused = true)]
    async fn batch_first_middle_and_final_write_failures_are_shared_and_atomic() {
        let ids = ["lrclib", "lrc_red", "lrcmux"];
        for (index, id) in ids.iter().enumerate() {
            let (service, mut requests, counts) = controlled_providers(&ids);
            let input = metadata("atomic rollback");
            let hash = service.compute_fingerprint_hash(&input);
            service
                .database
                .with(|conn| {
                    conn.execute_batch(&format!(
                        "CREATE TEMP TRIGGER fail_batch BEFORE INSERT ON lyrics_cache
                     WHEN NEW.provider = '{id}' AND (SELECT count(*) FROM lyrics_cache) = {index}
                     BEGIN SELECT RAISE(ABORT, 'failed {id}'); END;"
                    ))?;
                    Ok(())
                })
                .unwrap();
            let before = total_changes(&service.database);
            let mut leader = pin!(service.resolve(&input));
            let other = next_lookup(leader.as_mut(), &mut requests).await;
            let winner = requests.try_recv().unwrap();
            let miss = requests.try_recv().unwrap();
            let mut follower = pin!(service.resolve(&input));
            let mut delayed = pin!(service.resolve(&input));
            assert!(poll!(follower.as_mut()).is_pending());
            assert!(poll!(delayed.as_mut()).is_pending());
            other.complete(Ok(Some(lyrics(&input))));
            winner.complete(Ok(Some(timed(&input, "lrc_red", SyncLevel::Line))));
            miss.complete(Ok(None));
            let error = AppError::Database(format!("failed {id}"));
            assert_error(leader.await, &error);
            assert_error(follower.await, &error);
            assert_error(delayed.await, &error);
            assert_eq!(total_changes(&service.database) - before, index as i64);
            assert_batch_receipts(
                &service,
                [
                    Some(ObservationOutcome::Hit),
                    Some(ObservationOutcome::Hit),
                    Some(ObservationOutcome::Miss),
                ],
            );
            for provider in ids {
                assert!(cache::read_cache(&service.database, &hash, provider)
                    .unwrap()
                    .is_none());
            }
            assert_eq!(service.db_worker.observed(), (2, 0));
            assert_eq!(counts.started.load(Ordering::SeqCst), 3);
            assert_eq!(service.dedup.len(), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn caches_and_skipped_providers_have_no_live_latency() {
        let (service, mut requests, counts) =
            controlled_providers(&["lrclib", "lrc_red", "lrcmux"]);
        let input = metadata("origins");
        let hash = service.compute_fingerprint_hash(&input);
        let mut cached = lyrics(&input);
        cached.provider = "lrcmux".into();
        cache::write_cache(&service.database, &hash, "lrcmux", &cached, None).unwrap();
        cache::write_cooldown(&service.database, "lrc_red", now() + 600, "limited", None).unwrap();
        let query = TrackQuery {
            fingerprint: build_fingerprint(&input),
        };
        let phases = GenerationPhases::default();
        let mut collect = pin!(service.collect(
            &query,
            &hash,
            Instant::now() + Duration::from_secs(10),
            &phases
        ));
        let request = tokio::select! {
            _ = &mut collect => panic!("missing dispatch"),
            request = requests.recv() => request.unwrap(),
        };
        assert_eq!(request.id, "lrclib");
        request.complete(Ok(Some(lyrics(&input))));
        let (outcomes, _) = collect.await.unwrap();
        assert_eq!(outcomes.len(), 3);
        assert_eq!(outcomes[0].origin, Origin::Live(Duration::ZERO));
        assert_eq!(outcomes[1].origin, Origin::Undispatched);
        assert!(outcomes[1].result.is_err());
        assert_eq!(outcomes[2].origin, Origin::Cache);
        assert_eq!(select(outcomes).unwrap(), Some(cached));
        assert_eq!(
            service.observations.receipt(0).unwrap().outcome,
            ObservationOutcome::Hit
        );
        assert_eq!(service.observations.receipt(1), None);
        assert_eq!(service.observations.receipt(2), None);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn invalid_live_and_cached_hits_are_failures_not_misses() {
        let (service, mut requests, counts) = controlled_service();
        let input = metadata("invalid");
        let hash = service.compute_fingerprint_hash(&input);
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        request.complete(Ok(Some(timed(&input, "lrclib", SyncLevel::Word))));
        let error = AppError::Provider("lrclib returned an invalid lyrics candidate".into());
        assert_error(leader.await, &error);
        assert!(cache::read_cache(&service.database, &hash, "lrclib")
            .unwrap()
            .is_none());
        cache::write_cache(
            &service.database,
            &hash,
            "lrclib",
            &lyrics(&metadata("wrong")),
            None,
        )
        .unwrap();
        assert_error(service.resolve(&input).await, &error);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn failure_selection_uses_registry_priority_even_with_misses_and_reordered_results() {
        let failure = |id: &'static str| Outcome {
            id,
            origin: Origin::Live(Duration::from_secs(1)),
            phase: Phase::Adapter,
            result: Err(local_error(AppError::Network(id.into()))),
        };
        for reverse in [true, false] {
            let mut outcomes = vec![
                failure("lrcmux"),
                Outcome {
                    id: "lrclib",
                    origin: Origin::Cache,
                    phase: Phase::Adapter,
                    result: Ok(None),
                },
                failure("lrc_red"),
            ];
            if reverse {
                outcomes.reverse();
            }
            assert_error(select(outcomes), &AppError::Network("lrc_red".into()));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn collection_preserves_provider_identity_latency_and_error() {
        let (service, mut requests, _) = controlled_providers(&["lrcmux", "lrclib"]);
        let query = TrackQuery {
            fingerprint: build_fingerprint(&metadata("timed")),
        };
        let phases = GenerationPhases::default();
        let collect = service.collect(
            &query,
            "timed",
            Instant::now() + Duration::from_secs(10),
            &phases,
        );
        tokio::pin!(collect);
        let first = tokio::select! {
            _ = &mut collect => panic!("missing dispatch"),
            request = requests.recv() => request.unwrap(),
        };
        let last = requests.try_recv().unwrap();
        time::advance(Duration::from_millis(50)).await;
        last.complete(Ok(None));
        assert!(poll!(collect.as_mut()).is_pending());
        let miss = service.observations.receipt(2).unwrap();
        assert_eq!(miss.provider, "lrcmux");
        assert_eq!(miss.outcome, ObservationOutcome::Miss);
        assert_eq!(miss.ordinal, 1);
        assert_eq!(service.observations.receipt(0), None);
        time::advance(Duration::from_millis(25)).await;
        let limited = || FailureKind::RateLimited {
            retry_after: Some(RetryAfter::Delay(Duration::from_secs(60))),
        };
        let failure = ProviderFailure::new(limited(), AppError::Network("limited".into()));
        assert!(first.reply.send(Reply::Result(Err(failure))).is_ok());
        let (results, _) = collect.await.unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].id, "lrclib");
        assert_eq!(results[0].origin, Origin::Live(Duration::from_millis(75)));
        let failure = results[0].result.as_ref().unwrap_err();
        assert_eq!(failure.kind, limited());
        assert_eq!(failure.error.message(), "limited");
        assert_eq!(service.observations.receipt(2), Some(miss));
        let receipt = service.observations.receipt(0).unwrap();
        assert_eq!(receipt.latency, Duration::from_millis(75));
        assert_eq!(
            receipt.outcome,
            ObservationOutcome::RateLimited(Some(RetryAfter::Delay(Duration::from_secs(60))))
        );
        assert_eq!(results[1].id, "lrcmux");
        assert_eq!(results[1].origin, Origin::Live(Duration::from_millis(50)));
        assert!(matches!(results[1].result, Ok(None)));
    }

    fn cancelled_lookup() -> ClassifiedLookup {
        Err(ProviderFailure::new(
            FailureKind::Cancelled,
            AppError::Network("lyrics lookup cancelled".into()),
        ))
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_lookup_preserves_miss_receipt_and_shared_error() {
        let (service, mut requests, counts) = controlled_service();
        let prior = spawn_lookup(&service, "prior miss");
        requests.recv().await.unwrap().complete(Ok(None));
        assert_eq!(prior.await.unwrap().unwrap(), None);
        let receipt = service.observations.receipt(0).unwrap();
        assert_eq!(receipt.outcome, ObservationOutcome::Miss);
        assert_eq!(receipt.ordinal, 1);
        let before = total_changes(&service.database);

        let input = metadata("cancelled");
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        assert!(request
            .reply
            .send(Reply::Result(cancelled_lookup()))
            .is_ok());
        let expected = AppError::Network("lyrics lookup cancelled".into());
        assert_error(leader.await, &expected);
        assert_error(follower.await, &expected);
        assert_eq!(service.observations.receipt(0), Some(receipt));
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_eq!(service.dedup.len(), 0);
        let hash = service.compute_fingerprint_hash(&input);
        assert!(cache::read_cache(&service.database, &hash, "lrclib")
            .unwrap()
            .is_none());
        assert!(cache::read_cooldown(&service.database, "lrclib")
            .unwrap()
            .is_none());
        assert_eq!(total_changes(&service.database), before);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_decoder_result_leaves_receipt_empty() {
        let (service, mut requests, counts) = controlled_service();
        let leader = spawn_lookup(&service, "decoder");
        let request = requests.recv().await.unwrap();
        assert!(request
            .reply
            .send(Reply::Decode(Box::new(cancelled_lookup)))
            .is_ok());
        assert_error(
            leader.await.unwrap(),
            &AppError::Network("lyrics lookup cancelled".into()),
        );
        assert_eq!(service.decoder.observed(), (1, 0));
        assert_eq!(service.decoder.available(), (2, 8));
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.observations.receipt(0), None);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_validation_preserves_previous_receipt() {
        let (service, mut requests, _) = controlled_service();
        let prior = spawn_lookup(&service, "prior miss");
        requests.recv().await.unwrap().complete(Ok(None));
        assert_eq!(prior.await.unwrap().unwrap(), None);
        let receipt = service.observations.receipt(0).unwrap();
        let input = metadata("validation");
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        request.complete(Ok(Some(lyrics(&input))));

        // Park the validation supervisor on a separate runtime. Dropping it closes the
        // worker result channel while the generation remains alive on the test runtime.
        let validation = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        {
            let _entered = validation.enter();
            assert!(poll!(leader.as_mut()).is_pending());
        }
        assert_eq!(service.decoder.available(), (1, 8));
        tokio::task::spawn_blocking(move || drop(validation))
            .await
            .unwrap();
        assert_eq!(service.dedup.len(), 1);
        assert_error(
            leader.await,
            &AppError::Network("lyrics lookup cancelled".into()),
        );
        assert_eq!(service.decoder.available(), (2, 8));
        assert_eq!(service.observations.receipt(0), Some(receipt));
        assert_eq!(service.dedup.len(), 0);
        let hash = service.compute_fingerprint_hash(&input);
        assert!(cache::read_cache(&service.database, &hash, "lrclib")
            .unwrap()
            .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_provider_does_not_suppress_another_providers_hit() {
        let (service, mut requests, counts) = controlled_providers(&["lrclib", "lrcmux"]);
        let input = metadata("partial");
        let mut leader = pin!(service.resolve(&input));
        let first = next_lookup(leader.as_mut(), &mut requests).await;
        let other = requests.try_recv().unwrap();
        assert_eq!((first.id, other.id), ("lrclib", "lrcmux"));
        assert!(first.reply.send(Reply::Result(cancelled_lookup())).is_ok());
        assert!(poll!(leader.as_mut()).is_pending());
        assert_eq!(service.observations.receipt(0), None);
        let mut hit = lyrics(&input);
        hit.provider = other.id.into();
        other.complete(Ok(Some(hit.clone())));
        assert_eq!(leader.await.unwrap(), Some(hit));
        assert_eq!(service.observations.receipt(0), None);
        let receipt = service.observations.receipt(2).unwrap();
        assert_eq!(receipt.outcome, ObservationOutcome::Hit);
        assert_eq!(receipt.ordinal, 1);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn classified_failures_do_not_create_misses_or_cooldowns() {
        let (service, mut requests, counts) = controlled_service();
        let input = metadata("unconfirmed");
        let hash = service.compute_fingerprint_hash(&input);
        let failures = [
            FailureKind::Inconclusive,
            FailureKind::RateLimited { retry_after: None },
            FailureKind::Server { status: 503 },
            FailureKind::Network,
            FailureKind::Timeout,
            FailureKind::Cancelled,
            FailureKind::InvalidResponse,
        ];
        let expected = failures.len();
        for kind in failures {
            let previous = service.observations.receipt(0);
            let cancelled = kind == FailureKind::Cancelled;
            let mut leader = pin!(service.resolve(&input));
            let request = next_lookup(leader.as_mut(), &mut requests).await;
            let failure = ProviderFailure::new(kind, AppError::Provider("unconfirmed".into()));
            assert!(request.reply.send(Reply::Result(Err(failure))).is_ok());
            assert_error(leader.await, &AppError::Provider("unconfirmed".into()));
            if cancelled {
                assert!(previous.is_some());
                assert_eq!(service.observations.receipt(0), previous);
            }
            assert!(cache::read_cache(&service.database, &hash, "lrclib")
                .unwrap()
                .is_none());
            assert!(cache::read_cooldown(&service.database, "lrclib")
                .unwrap()
                .is_none());
        }
        assert_eq!(counts.started.load(Ordering::SeqCst), expected);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn provider_limits_and_shared_pending_cap_release_on_abort() {
        let (service, mut requests, counts) =
            controlled_providers(&["lrclib", "lrc_red", "lrcmux"]);
        let a = spawn_lookup(&service, "a");
        let mut active = Vec::new();
        for _ in 0..3 {
            active.push(within_deadline(requests.recv()).await.unwrap());
        }
        let b = spawn_lookup(&service, "b");
        active.push(within_deadline(requests.recv()).await.unwrap());
        assert_eq!(active.last().unwrap().id, "lrclib");
        wait_until(|| service.pending.available_permits() == 6).await;
        assert_eq!(
            service.slots.each_ref().map(Slots::available_permits),
            [0, 0, 0]
        );
        let c = spawn_lookup(&service, "c");
        wait_until(|| service.pending.available_permits() == 3).await;
        let d = spawn_lookup(&service, "d");
        wait_until(|| service.pending.available_permits() == 0).await;
        let excess = service.resolve(&metadata("overflow")).await;
        assert_error(
            excess,
            &AppError::Provider("lyrics work queue is full".into()),
        );
        assert_eq!(counts.started.load(Ordering::SeqCst), 4);
        for task in [d, c, b, a] {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        }
        assert_eq!(service.pending.available_permits(), 8);
        assert_eq!(
            service.slots.each_ref().map(Slots::available_permits),
            [2, 1, 1]
        );
        assert!(active.iter().all(|l| l.reply.is_closed()));
        for index in 0..3 {
            assert_eq!(service.observations.receipt(index), None);
        }
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 4);
        assert_eq!(service.dedup.len(), 0);
    }

    fn accept_network_failure(service: &LyricsService, index: usize) -> Cooldown {
        let result = Err(ProviderFailure::new(
            FailureKind::Network,
            AppError::Network("offline".into()),
        ));
        service
            .observations
            .pending(index, Instant::now() + Duration::from_secs(3))
            .accept(&result, Phase::Adapter, Duration::ZERO)
            .unwrap();
        service.observations.health(index).1.unwrap()
    }

    fn fail_lookup(request: Lookup, kind: FailureKind) {
        let failure = ProviderFailure::new(kind, AppError::Network("original outcome".into()));
        assert!(request.reply.send(Reply::Result(Err(failure))).is_ok());
    }

    fn pause_cooldown(
        service: &LyricsService,
        authorized: bool,
    ) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let hooks = &service.db_worker.commit_hooks;
        let gate = if authorized {
            &hooks.after_authorization
        } else {
            &hooks.before_claim
        };
        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        *gate.lock().unwrap() = Some(Box::new(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
        }));
        (ready, release)
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_only_established_timeouts_survive_restart() {
        let (service, mut requests, _) = controlled_providers(&["lrc_red"]);
        let db = service.database.clone();
        for i in 1..=2 {
            let failure = transport_timeout().await;
            let leader = spawn_lookup(&service, "transport");
            let request = requests.recv().await.unwrap();
            assert!(request.reply.send(Reply::Result(Err(failure))).is_ok());
            assert_error(leader.await.unwrap(), &AppError::Network("timeout".into()));
            let row = cache::read_cooldown(&db, "lrc_red").unwrap();
            if i == 1 {
                assert!(row.is_none());
                assert_eq!(service.observations.health(1), (true, None));
            } else {
                let row = row.unwrap();
                assert_eq!(row.reason, "timeout");
                assert_eq!(
                    row.blocked_until,
                    service.observations.known_until(1).unwrap()
                );
            }
        }
        assert_eq!(Arc::into_inner(service).unwrap().shutdown().await, 0);
        let (restored, mut requests, counts) = controlled_with_db(db, &["lrc_red"]);
        let (streak, block) = restored.observations.health(1);
        let block = block.unwrap();
        assert!(!streak);
        assert_eq!(restored.observations.receipt(1), None);
        let end = block.started_at + block.duration;
        time::advance(end - Instant::now() - Duration::from_nanos(1)).await;
        assert_error(
            restored.resolve(&metadata("blocked")).await,
            &cooldown_error("lrc_red", block.blocked_until),
        );
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        time::advance(Duration::from_nanos(1)).await;
        let next = spawn_lookup(&restored, "eligible");
        requests.recv().await.unwrap().complete(Ok(None));
        assert_eq!(next.await.unwrap().unwrap(), None);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_released(&restored);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_expired_rows_and_lrclib_keep_legacy_behavior() {
        let db = test_db();
        cache::write_cooldown(&db, "lrcmux", now() - 1, "timeout", None).unwrap();
        let until = now() + 600;
        cache::write_cooldown(&db, "lrclib", until, "legacy", None).unwrap();
        let (service, mut requests, counts) = controlled_with_db(db.clone(), &["lrclib", "lrcmux"]);
        assert_eq!(service.observations.health(0), (false, None));
        assert_eq!(service.observations.health(2), (false, None));
        let leader = spawn_lookup(&service, "legacy");
        let lookup = requests.recv().await.unwrap();
        assert_eq!(lookup.id, "lrcmux");
        lookup.complete(Ok(None));
        assert_error(leader.await.unwrap(), &cooldown_error("lrclib", until));
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(
            cache::read_cooldown(&db, "lrclib").unwrap().unwrap().reason,
            "legacy"
        );
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_clear_preserves_startup_block_but_revokes_runtime_publication() {
        let db = test_db();
        let seconds = Duration::from_secs;
        let wall = || SystemTime::UNIX_EPOCH + seconds(10_000);
        let (runtime, _, _) = controlled_with_clock(db.clone(), &["lrc_red"], wall);
        cache::write_cooldown(&db, "lrc_red", 10_600, "network_error", None).unwrap();
        let (restored, _, _) = controlled_with_clock(db.clone(), &["lrc_red"], wall);
        let check = |service: &LyricsService| {
            check_cooldown_at(
                &service.database,
                "lrc_red",
                Some(&service.observations.persisted[1]),
                wall,
            )
        };
        assert!(check(&runtime).is_err());
        let old = check(&restored).unwrap();
        assert!(restored.try_admit(1, &old).is_err());
        cache::clear_cooldown(&db, "lrc_red").unwrap();
        assert!(old.changes.has_changed().unwrap());
        assert!(runtime
            .try_admit(1, &check(&runtime).unwrap())
            .unwrap()
            .is_some());
        // N1: startup restoration currently becomes local health, unlike a runtime read.
        let fresh = check(&restored).unwrap();
        assert_eq!(fresh.snapshot.generation, 2);
        assert!(fresh.snapshot.row.is_none());
        assert!(restored.try_admit(1, &fresh).is_err());
        let tick = Duration::from_nanos(1);
        time::advance(seconds(600) - tick).await;
        assert!(restored.try_admit(1, &fresh).is_err());
        time::advance(tick).await;
        assert!(restored.try_admit(1, &fresh).unwrap().is_some());
        assert_released(&runtime);
        assert_released(&restored);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_shared_services_reject_stale_admission_snapshot() {
        let db = test_db();
        let (a, mut first, a_counts) = controlled_with_db(db.clone(), &["lrc_red"]);
        let (b, mut second, b_counts) = controlled_with_db(db.clone(), &["lrc_red"]);
        let one = spawn_lookup(&a, "one");
        let two = spawn_lookup(&b, "two");
        // Both operations have passed admission at generation zero.
        let request_a = first.recv().await.unwrap();
        let request_b = second.recv().await.unwrap();
        fail_lookup(request_a, FailureKind::Server { status: 503 });
        let original = AppError::Network("original outcome".into());
        assert_error(one.await.unwrap(), &original);
        let committed = cache::cooldown_snapshot(&db, "lrc_red").unwrap();
        assert_eq!(committed.generation, 1);
        let until = committed.row.as_ref().unwrap().blocked_until;
        // A fresh lookup sees A's publication while B is still in flight.
        assert_error(
            b.resolve(&metadata("blocked")).await,
            &cooldown_error("lrc_red", until),
        );
        fail_lookup(request_b, FailureKind::Network);
        assert_error(two.await.unwrap(), &original);
        assert!(b
            .try_take_cooldown_diagnostic()
            .unwrap()
            .contains("generation changed"));
        assert_eq!(cache::cooldown_snapshot(&db, "lrc_red").unwrap(), committed);
        assert_eq!(
            a.observations.health(1).1.unwrap().reason,
            CooldownReason::Server(503)
        );
        assert_eq!(
            b.observations.health(1).1.unwrap().reason,
            CooldownReason::Network
        );
        assert_eq!(a_counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(b_counts.started.load(Ordering::SeqCst), 1);
        assert_released(&a);
        assert_released(&b);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_begin_and_deferred_commit_failures_preserve_shared_result() {
        for at_commit in [false, true] {
            let (service, mut requests, counts) = controlled_providers(&["lrc_red"]);
            let input = metadata("failed transaction");
            let mut leader = pin!(service.resolve(&input));
            let request = next_lookup(leader.as_mut(), &mut requests).await;
            let mut follower = pin!(service.resolve(&input));
            assert!(poll!(follower.as_mut()).is_pending());
            let db = &service.database;
            db.with(|conn| {
                if at_commit {
                    conn.execute_batch(
                        "PRAGMA foreign_keys = ON;
                         CREATE TABLE parent(id INTEGER PRIMARY KEY);
                         CREATE TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
                         CREATE TRIGGER break_commit AFTER INSERT ON lyrics_provider_cooldown
                         BEGIN INSERT INTO child VALUES (1); END;",
                    )?;
                } else {
                    // SQLite rejects the worker's BEGIN inside this transaction.
                    conn.execute_batch("BEGIN")?;
                }
                Ok(())
            }).unwrap();
            let before = total_changes(db);
            let (send, mut authorized) = oneshot::channel();
            *service
                .db_worker
                .commit_hooks
                .after_authorization
                .lock()
                .unwrap() = Some(Box::new(move || send.send(()).unwrap()));
            fail_lookup(request, FailureKind::Network);
            let original = AppError::Network("original outcome".into());
            assert_error(leader.await, &original);
            assert_error(follower.await, &original);
            let diagnostic = service.try_take_cooldown_diagnostic().unwrap();
            assert!(diagnostic.contains("lrc_red cooldown persistence failed"));
            if at_commit {
                authorized.try_recv().unwrap();
                assert!(diagnostic.contains("FOREIGN KEY constraint failed"));
                assert_eq!(total_changes(db) - before, 2);
            } else {
                assert!(matches!(
                    authorized.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ));
                assert!(diagnostic.contains("within a transaction"));
                assert_eq!(total_changes(db), before);
            }
            db.with(|conn| {
                if !at_commit {
                    conn.execute_batch("ROLLBACK")?;
                }
                assert!(conn.is_autocommit());
                Ok(())
            })
            .unwrap();
            let empty = cache::CooldownSnapshot::default();
            assert_eq!(cache::cooldown_snapshot(db, "lrc_red").unwrap(), empty);
            assert_eq!(
                service.observations.persisted[1].lock().unwrap().snapshot,
                empty
            );
            let block = service.observations.health(1).1.unwrap();
            assert_eq!(block.reason, CooldownReason::Network);
            assert_error(
                service.resolve(&metadata("still blocked")).await,
                &cooldown_error("lrc_red", block.blocked_until),
            );
            assert_eq!(counts.started.load(Ordering::SeqCst), 1);
            assert_eq!(service.db_worker.observed(), (3, 0));
            assert_eq!(service.db_worker.available(), (1, 8));
            assert_released(&service);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_independent_providers_and_failure_preserve_cached_winner() {
        let (service, mut requests, _) = controlled_providers(&IDS);
        let input = metadata("winner");
        let hit = lyrics(&input);
        service
            .database
            .with(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER reject_red BEFORE INSERT ON lyrics_provider_cooldown
                WHEN NEW.provider='lrc_red' BEGIN SELECT RAISE(ABORT, 'red unavailable'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let leader = spawn_lookup(&service, &input.title);
        requests
            .recv()
            .await
            .unwrap()
            .complete(Ok(Some(hit.clone())));
        fail_lookup(
            requests.recv().await.unwrap(),
            FailureKind::Server { status: 504 },
        );
        fail_lookup(
            requests.recv().await.unwrap(),
            FailureKind::RateLimited {
                retry_after: Some(RetryAfter::Delay(Duration::from_secs(901))),
            },
        );
        assert_eq!(leader.await.unwrap().unwrap(), Some(hit.clone()));
        let db = &service.database;
        assert_eq!(
            service.observations.health(1).1.unwrap().reason,
            CooldownReason::Server(504)
        );
        assert!(cache::read_cooldown(db, "lrc_red").unwrap().is_none());
        let diagnostic = service.try_take_cooldown_diagnostic().unwrap();
        assert!(diagnostic.contains("lrc_red cooldown persistence failed"));
        assert!(diagnostic.contains("red unavailable"));
        let row = cache::read_cooldown(db, "lrcmux").unwrap().unwrap();
        assert_eq!(row.retry_after, Some(901));
        assert_eq!(
            row.blocked_until,
            service.observations.known_until(2).unwrap()
        );
        assert_eq!(service.resolve(&input).await.unwrap(), Some(hit));
        assert_released(&service);
    }

    fn fill_diagnostics(service: &LyricsService) {
        for _ in 0..service.diagnostics.max_capacity() {
            service.diagnostics.try_send("queued".into()).unwrap();
        }
        assert_eq!(service.diagnostics.capacity(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_closed_and_full_diagnostics_preserve_cached_hit() {
        for closed in [true, false] {
            let (service, mut requests, _) = controlled_providers(&["lrc_red"]);
            if closed {
                service.diagnostic_rx.lock().unwrap().close();
                assert!(service.diagnostics.is_closed());
            } else {
                fill_diagnostics(&service);
            }
            let input = metadata("already cached");
            let hit = lyrics(&input);
            let db = &service.database;
            cache::write_cache(
                db,
                &service.compute_fingerprint_hash(&input),
                "lrclib",
                &hit,
                None,
            )
            .unwrap();
            db.with(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER reject_write BEFORE INSERT ON lyrics_provider_cooldown
                    BEGIN SELECT RAISE(ABORT, 'diagnostic sink test'); END;",
                )?;
                Ok(())
            })
            .unwrap();
            let leader = spawn_lookup(&service, &input.title);
            fail_lookup(requests.recv().await.unwrap(), FailureKind::Network);
            assert_eq!(leader.await.unwrap().unwrap(), Some(hit));
            assert!(cache::read_cooldown(db, "lrc_red").unwrap().is_none());
            assert_eq!(
                service.observations.health(1).1.unwrap().reason,
                CooldownReason::Network
            );
            assert_eq!(service.db_worker.observed(), (2, 0));
            assert_eq!(service.db_worker.available(), (1, work::MAX_PENDING));
            assert_eq!(service.decoder.available(), (2, work::MAX_PENDING));
            assert_released(&service);
            assert_eq!(Arc::into_inner(service).unwrap().shutdown().await, 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_cancellation_and_shutdown_revoke_unfinished_sql() {
        for authorized in [false, true] {
            let (service, mut requests, _) = controlled_providers(&["lrcmux"]);
            let db = service.database.clone();
            let (ready, release) = pause_cooldown(&service, authorized);
            let leader = spawn_lookup(&service, "cancel");
            let request = requests.recv().await.unwrap();
            let input = metadata("cancel");
            let mut follower = Box::pin(service.resolve(&input));
            assert!(poll!(follower.as_mut()).is_pending());
            fail_lookup(request, FailureKind::Network);
            ready.await.unwrap();
            let until = service.observations.known_until(2).unwrap();
            leader.abort();
            assert!(leader.await.unwrap_err().is_cancelled());
            assert_error(
                follower.await,
                &AppError::Network("lyrics lookup cancelled".into()),
            );
            assert_released(&service);
            let mut shutdown = pin!(Arc::into_inner(service).unwrap().shutdown());
            assert!(poll!(shutdown.as_mut()).is_pending());
            release.send(()).unwrap();
            assert_eq!(shutdown.await, 0);
            let row = cache::read_cooldown(&db, "lrcmux").unwrap();
            assert_eq!(row.map(|r| r.blocked_until), authorized.then_some(until));
            assert_eq!(
                cache::cooldown_snapshot(&db, "lrcmux").unwrap().generation,
                u64::from(authorized)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_deadline_fences_unpolled_owner_and_allows_late_commit() {
        for authorized in [false, true] {
            let (service, mut requests, _) = controlled_providers(&["lrc_red"]);
            let (ready, release) = pause_cooldown(&service, authorized);
            let input = metadata("deadline");
            let mut leader = pin!(service.resolve(&input));
            let lookup = next_lookup(leader.as_mut(), &mut requests).await;
            fail_lookup(lookup, FailureKind::Network);
            let start = Instant::now();
            assert!(poll!(leader.as_mut()).is_pending());
            ready.await.unwrap();
            let receipt = service.observations.receipt(1).unwrap();
            let until = service.observations.known_until(1).unwrap();
            time::advance(COOLDOWN_WRITE_BUDGET).await;
            if !authorized {
                // Keep the owner alive and unpolled. The worker must check its own cutoff.
                release.send(()).unwrap();
                wait_until(|| service.db_worker.available() == (1, 8)).await;
            }
            assert_error(leader.await, &AppError::Network("original outcome".into()));
            assert_eq!(start.elapsed(), COOLDOWN_WRITE_BUDGET);
            if authorized {
                assert_eq!(service.db_worker.available(), (0, 8));
                time::advance(Duration::from_secs(11)).await;
                release.send(()).unwrap();
                wait_until(|| service.db_worker.available() == (1, 8)).await;
            }
            let row = cache::read_cooldown(&service.database, "lrc_red").unwrap();
            assert_eq!(
                service.observations.persisted[1].lock().unwrap().snapshot,
                cache::cooldown_snapshot(&service.database, "lrc_red").unwrap()
            );
            assert_eq!(row.map(|r| r.blocked_until), authorized.then_some(until));
            assert_eq!(service.observations.receipt(1), Some(receipt));
            assert_released(&service);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_queue_saturation_and_queued_owner_drop_release_capacity() {
        for saturated in [false, true] {
            let (service, mut requests, _) = controlled_providers(&["lrc_red"]);
            let db = service.database.clone();
            let input = metadata("queued persistence");
            let mut leader = Box::pin(service.resolve(&input));
            let request = next_lookup(leader.as_mut(), &mut requests).await;
            let pool = &service.db_worker;
            let deadline = Instant::now() + Duration::from_secs(10);
            let (started, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let mut active = Box::pin(pool.run(deadline, move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
            }));
            assert!(poll!(active.as_mut()).is_pending());
            ready.await.unwrap();
            let mut queued = Vec::new();
            if saturated {
                for _ in 0..8 {
                    let mut job = Box::pin(pool.run(deadline, || panic!("cancelled job ran")));
                    assert!(poll!(job.as_mut()).is_pending());
                    queued.push(job);
                }
                assert_eq!(pool.available(), (0, 0));
            }
            fail_lookup(request, FailureKind::Network);
            if saturated {
                assert_error(leader.await, &AppError::Network("original outcome".into()));
                let diagnostic = service.try_take_cooldown_diagnostic().unwrap();
                assert!(diagnostic.contains("lrc_red cooldown persistence worker"));
                assert!(diagnostic.contains("queue is full"));
            } else {
                assert!(poll!(leader.as_mut()).is_pending());
                assert_eq!(pool.available(), (0, 7));
                drop(leader);
            }
            drop(queued);
            assert_eq!(pool.available(), (0, 8));
            assert_eq!(
                service.observations.health(1).1.unwrap().reason,
                CooldownReason::Network
            );
            assert!(service.observations.write_for(1, 1).is_none());
            assert_released(&service);
            release.send(()).unwrap();
            active.await.unwrap();
            assert_eq!(pool.observed(), (2, 0));
            assert_eq!(pool.available(), (1, 8));
            assert_eq!(Arc::into_inner(service).unwrap().shutdown().await, 0);
            assert_eq!(
                cache::cooldown_snapshot(&db, "lrc_red").unwrap(),
                cache::CooldownSnapshot::default()
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_skips_optional_work_near_global_deadline() {
        let (service, mut requests, _) = controlled_providers(&["lrc_red", "lrcmux"]);
        fill_diagnostics(&service);
        let occupied = service.slots[2].try_acquire().unwrap();
        let start = Instant::now();
        let input = metadata("minimal time left");
        let mut leader = pin!(service.resolve(&input));
        let first = next_lookup(leader.as_mut(), &mut requests).await;
        fail_lookup(first, FailureKind::Network);
        assert!(poll!(leader.as_mut()).is_pending());
        assert!(service.observations.known_until(1).is_some());
        time::advance(Duration::from_millis(9900)).await;
        drop(occupied);
        let last = next_lookup(leader.as_mut(), &mut requests).await;
        fail_lookup(last, FailureKind::Inconclusive);
        assert_error(leader.await, &AppError::Network("original outcome".into()));
        assert_eq!(start.elapsed(), Duration::from_millis(9900));
        assert_eq!(service.diagnostics.capacity(), 0);
        assert_eq!(service.db_worker.available(), (1, work::MAX_PENDING));
        assert_eq!(service.db_worker.observed(), (2, 0));
        assert!(cache::read_cooldown(&service.database, "lrc_red")
            .unwrap()
            .is_none());
        assert_released(&service);
    }

    fn network_decision_at(service: &LyricsService, wall: u64) -> CooldownWrite {
        let at = Instant::now();
        let deadline = at + Duration::from_secs(3);
        let n = service
            .observations
            .pending(1, deadline)
            .store_with_clock(
                ObservationOutcome::Network,
                Phase::Adapter,
                Duration::ZERO,
                ..deadline,
                || at,
                || SystemTime::UNIX_EPOCH + Duration::from_secs(wall),
            )
            .unwrap();
        service.observations.write_for(1, n).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_requires_strictly_more_than_200ms() {
        let boundary = Duration::from_millis(200);
        let tick = Duration::from_nanos(1);
        for (remaining, started) in [
            (boundary - tick, false),
            (boundary, false),
            (boundary + tick, true),
        ] {
            let (service, _, _) = controlled_providers(&["lrc_red"]);
            let write = network_decision_at(&service, 10_000);
            let block = write.block;
            service
                .persist_cooldowns(vec![write], Instant::now() + remaining)
                .await;
            assert_eq!(service.db_worker.observed(), (usize::from(started), 0));
            assert_eq!(service.db_worker.available(), (1, 8));
            let snapshot = cache::cooldown_snapshot(&service.database, "lrc_red").unwrap();
            assert_eq!(snapshot.generation, u64::from(started));
            assert_eq!(snapshot.row, started.then(|| block.row("lrc_red")));
            assert_eq!(service.observations.health(1).1, Some(block));
            assert_eq!(service.try_take_cooldown_diagnostic().is_none(), started);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_wall_rollback_replacement_failure_and_skip() {
        #[derive(Clone, Copy, PartialEq)]
        enum Replacement {
            Commit,
            Fail,
            Skip,
        }
        let seconds = Duration::from_secs;
        let tick = Duration::from_nanos(1);
        for mode in [Replacement::Commit, Replacement::Fail, Replacement::Skip] {
            let (service, _, _) = controlled_providers(&["lrc_red"]);
            let db = service.database.clone();
            let known = &service.observations.persisted[1];
            let check = |wall| {
                check_cooldown_at(&db, "lrc_red", Some(known), || {
                    SystemTime::UNIX_EPOCH + seconds(wall)
                })
                .unwrap()
            };
            let old = network_decision_at(&service, 10_000);
            assert_eq!(old.block.blocked_until, 10_600);
            service
                .persist_cooldowns(vec![old], Instant::now() + seconds(10))
                .await;
            let durable = || cache::read_cooldown(&db, "lrc_red").unwrap().unwrap();
            assert_eq!(durable().blocked_until, 10_600);
            time::advance(seconds(600)).await;
            let validation = check(7000);
            assert!(service.try_admit(1, &validation).unwrap().is_some());

            if mode == Replacement::Fail {
                db.with(|conn| {
                    conn.execute_batch(
                        "CREATE TRIGGER reject_update BEFORE UPDATE ON lyrics_provider_cooldown
                        BEGIN SELECT RAISE(ABORT, 'replacement failed'); END;",
                    )?;
                    Ok(())
                })
                .unwrap();
            }
            let new = network_decision_at(&service, 7000);
            assert_eq!(new.block.blocked_until, 7600);
            let budget = if mode == Replacement::Skip {
                COOLDOWN_WRITE_BUDGET
            } else {
                seconds(10)
            };
            service
                .persist_cooldowns(vec![new], Instant::now() + budget)
                .await;
            assert_eq!(
                validation.changes.has_changed().unwrap(),
                mode != Replacement::Skip
            );
            assert_eq!(
                durable().blocked_until,
                if mode == Replacement::Commit {
                    7600
                } else {
                    10_600
                }
            );
            assert_eq!(
                known.lock().unwrap().snapshot.row.as_ref(),
                Some(&durable())
            );
            assert_eq!(
                cache::cooldown_snapshot(&db, "lrc_red").unwrap().generation,
                if mode == Replacement::Commit { 2 } else { 1 }
            );
            let diagnostic = service.try_take_cooldown_diagnostic();
            match mode {
                Replacement::Commit => assert!(diagnostic.is_none()),
                Replacement::Fail => assert!(diagnostic.unwrap().contains("replacement failed")),
                Replacement::Skip => {
                    assert!(diagnostic.unwrap().contains("insufficient generation time"))
                }
            }
            time::advance(seconds(600) - tick).await;
            assert!(service.try_admit(1, &check(7599)).is_err());
            time::advance(tick).await;
            if mode != Replacement::Skip {
                assert!(service.try_admit(1, &validation).unwrap().is_none());
            }
            assert!(service.try_admit(1, &check(7600)).unwrap().is_some());
            assert_released(&service);
            assert_eq!(Arc::into_inner(service).unwrap().shutdown().await, 0);
            if mode == Replacement::Commit {
                let (restarted, _, _) = controlled_with_clock(db.clone(), &["lrc_red"], || {
                    SystemTime::UNIX_EPOCH + seconds(7600)
                });
                assert_eq!(restarted.observations.health(1), (false, None));
                let fresh = check_cooldown_at(
                    &db,
                    "lrc_red",
                    Some(&restarted.observations.persisted[1]),
                    || SystemTime::UNIX_EPOCH + seconds(7600),
                )
                .unwrap();
                assert!(restarted.try_admit(1, &fresh).unwrap().is_some());
                assert_released(&restarted);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_f2_clear_after_acceptance_fences_pending_replacement() {
        let (service, mut requests, _) = controlled_providers(&["lrc_red", "lrcmux"]);
        let db = service.database.clone();
        let old = network_decision_at(&service, 10_000);
        service
            .persist_cooldowns(vec![old], Instant::now() + Duration::from_secs(10))
            .await;
        time::advance(Duration::from_secs(600)).await;
        let input = metadata("pending replacement");
        let mut leader = pin!(service.resolve(&input));
        let red = next_lookup(leader.as_mut(), &mut requests).await;
        assert_eq!(red.id, "lrc_red");
        let mux = requests.try_recv().unwrap();
        fail_lookup(red, FailureKind::Network);
        // Keep collect pending on Lrcmux after B has captured A as its predecessor.
        assert!(poll!(leader.as_mut()).is_pending());
        let block = service.observations.health(1).1.unwrap();
        assert_eq!(block.started_at, Instant::now());
        assert_eq!(
            cache::read_cooldown(&db, "lrc_red")
                .unwrap()
                .unwrap()
                .blocked_until,
            10600
        );
        cache::clear_cooldown(&db, "lrc_red").unwrap();
        let cleared = cache::cooldown_snapshot(&db, "lrc_red").unwrap();
        assert_eq!(cleared.generation, 2);
        assert!(cleared.row.is_none());
        let fresh =
            || check_cooldown(&db, "lrc_red", Some(&service.observations.persisted[1])).unwrap();
        // Another validation must not rebase B on the now-absent row.
        assert!(service.try_admit(1, &fresh()).is_err());
        fail_lookup(mux, FailureKind::Inconclusive);
        assert_error(leader.await, &AppError::Network("original outcome".into()));
        assert!(service
            .try_take_cooldown_diagnostic()
            .unwrap()
            .contains("generation changed"));
        assert_eq!(cache::cooldown_snapshot(&db, "lrc_red").unwrap(), cleared);
        assert_eq!(service.observations.health(1).1, Some(block));
        assert!(service.try_admit(1, &fresh()).is_err());
        time::advance(block.duration).await;
        assert!(service.try_admit(1, &fresh()).unwrap().is_some());
        assert_eq!(service.db_worker.available(), (1, 8));
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_f2_identical_republication_has_its_own_monotonic_expiry() {
        let (service, _, _) = controlled_providers(&["lrc_red"]);
        let db = service.database.clone();
        let seconds = Duration::from_secs;
        let old = network_decision_at(&service, 10_000);
        service
            .persist_cooldowns(vec![old], Instant::now() + seconds(10))
            .await;
        let a = cache::cooldown_snapshot(&db, "lrc_red").unwrap();
        time::advance(seconds(600)).await;
        let check = |wall| {
            check_cooldown_at(
                &db,
                "lrc_red",
                Some(&service.observations.persisted[1]),
                || SystemTime::UNIX_EPOCH + seconds(wall),
            )
        };
        let stale = check(7000).unwrap();
        assert!(service.try_admit(1, &stale).unwrap().is_some());
        let publish =
            || cache::write_cooldown(&db, "lrc_red", 10600, "network_error", None).unwrap();
        publish();
        let b = cache::cooldown_snapshot(&db, "lrc_red").unwrap();
        assert_eq!(a.row, b.row);
        assert_eq!(b.generation, a.generation + 1);
        assert!(stale.changes.has_changed().unwrap());
        assert_error(
            Err(check(7000).unwrap_err()),
            &cooldown_error("lrc_red", 10600),
        );
        assert!(service.try_admit(1, &stale).unwrap().is_none());
        let tick = Duration::from_nanos(1);
        time::advance(seconds(3600) - tick).await;
        assert!(service.try_admit(1, &stale).unwrap().is_none());
        assert!(check(12000).is_err());
        time::advance(tick).await;
        assert!(service
            .try_admit(1, &check(7000).unwrap())
            .unwrap()
            .is_some());
        let pending = network_decision_at(&service, 7000);
        cache::clear_cooldown(&db, "lrc_red").unwrap();
        cache::clear_cooldown(&db, "lrc_red").unwrap();
        publish();
        service
            .persist_cooldowns(vec![pending], Instant::now() + seconds(10))
            .await;
        assert_eq!(
            cache::cooldown_snapshot(&db, "lrc_red").unwrap().generation,
            b.generation + 3
        );
        assert!(check(7000).is_err());
        time::advance(seconds(600)).await;
        cache::clear_cooldown(&db, "lrc_red").unwrap();
        assert!(service
            .try_admit(1, &check(7000).unwrap())
            .unwrap()
            .is_some());
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_f2_newer_local_decision_follows_authorized_commit() {
        let (service, _, _) = controlled_providers(&["lrc_red"]);
        let first = network_decision_at(&service, 10_000);
        let (ready, release) = pause_cooldown(&service, true);
        let cutoff = Instant::now() + COOLDOWN_WRITE_BUDGET;
        let mut old = pin!(service.persist_cooldown(first, cutoff));
        assert!(poll!(old.as_mut()).is_pending());
        ready.await.unwrap();
        let ordinal = service
            .observations
            .pending(1, cutoff)
            .store(
                ObservationOutcome::RateLimited(Some(RetryAfter::Delay(Duration::from_secs(1200)))),
                Phase::Adapter,
                Duration::ZERO,
                ..cutoff,
            )
            .unwrap();
        let newer = service.observations.write_for(1, ordinal).unwrap();
        assert_eq!(newer.expected.generation, 0);
        let mut next = pin!(service.persist_cooldown(newer, cutoff));
        assert!(poll!(next.as_mut()).is_pending());
        release.send(()).unwrap();
        old.await;
        next.await;
        let snapshot = cache::cooldown_snapshot(&service.database, "lrc_red").unwrap();
        assert_eq!(snapshot.generation, 2);
        assert_eq!(snapshot.row.unwrap().retry_after, Some(1200));
        assert_eq!(service.db_worker.available(), (1, 8));
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_f2_external_writer_serializes_after_prepared_transaction() {
        for authorized in [false, true] {
            external_writer_during_local_transaction(authorized).await;
        }
    }

    async fn external_writer_during_local_transaction(authorized: bool) {
        let (service, _, _) = controlled_providers(&["lrc_red"]);
        let db = service.database.clone();
        let write = network_decision_at(&service, 10_000);
        cache::clear_cooldown(&db, "lrcmux").unwrap();
        let (ready, release) = pause_cooldown(&service, authorized);
        let mut local =
            pin!(service.persist_cooldown(write, Instant::now() + COOLDOWN_WRITE_BUDGET));
        assert!(poll!(local.as_mut()).is_pending());
        ready.await.unwrap();
        let (started, waiting) = oneshot::channel();
        let writer = tokio::task::spawn_blocking(move || {
            db.assert_connection_contended();
            assert_eq!(db.lyrics_cooldown_generations[0].load(Ordering::Relaxed), 0);
            started.send(()).unwrap();
            cache::write_cooldown(&db, "lrc_red", 12000, "external", Some(42))
        });
        waiting.await.unwrap();
        assert!(!writer.is_finished());
        release.send(()).unwrap();
        local.await;
        writer.await.unwrap().unwrap();
        let db = &service.database;
        let known = &service.observations.persisted[1];
        assert_eq!(known.lock().unwrap().snapshot.generation, 1);
        let last = cache::cooldown_snapshot(db, "lrc_red").unwrap();
        assert_eq!(last.generation, 2);
        assert_eq!(last.row.unwrap().reason, "external");
        assert_eq!(
            cache::cooldown_snapshot(db, "lrcmux").unwrap().generation,
            1
        );
        time::advance(Duration::from_secs(600)).await;
        assert!(
            check_cooldown_at(db, "lrc_red", Some(known), || SystemTime::UNIX_EPOCH
                + Duration::from_secs(10600))
            .is_err()
        );
        assert_eq!(service.db_worker.available(), (1, 8));
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_zero_row_conflict_preserves_external_invalidation() {
        let (service, _, _) = controlled_providers(&["lrc_red"]);
        let db = &service.database;
        let known = &service.observations.persisted[1];
        let old = network_decision_at(&service, 10_000);
        service
            .persist_cooldowns(vec![old], Instant::now() + Duration::from_secs(10))
            .await;
        time::advance(Duration::from_secs(600)).await;
        let check = || {
            check_cooldown_at(db, "lrc_red", Some(known), || {
                SystemTime::UNIX_EPOCH + Duration::from_secs(7600)
            })
        };
        let validation = check().unwrap();
        let new = network_decision_at(&service, 7000);
        // Same wall expiry as the previous row, different writer and payload.
        cache::write_cooldown(db, "lrc_red", 10_600, "external", Some(12)).unwrap();
        service
            .persist_cooldowns(vec![new], Instant::now() + Duration::from_secs(10))
            .await;
        assert!(service
            .try_take_cooldown_diagnostic()
            .unwrap()
            .contains("cooldown row unchanged or replaced"));
        assert_eq!(
            known.lock().unwrap().snapshot.row.as_ref().unwrap().reason,
            "network_error"
        );
        assert_eq!(
            cache::read_cooldown(db, "lrc_red").unwrap().unwrap().reason,
            "external"
        );
        time::advance(Duration::from_secs(600)).await;
        assert!(service.try_admit(1, &validation).unwrap().is_none());
        assert_eq!(
            check().unwrap_err().message(),
            cooldown_error("lrc_red", 10_600).message()
        );
        cache::clear_cooldown(db, "lrc_red").unwrap();
        assert!(service.try_admit(1, &check().unwrap()).unwrap().is_some());
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_persistence_newer_revision_fences_prepared_and_delayed_writes() {
        for prepared in [false, true] {
            let (service, _, _) = controlled_providers(&["lrc_red"]);
            let cutoff = Instant::now() + COOLDOWN_WRITE_BUDGET;
            accept_network_failure(&service, 1);
            let old = service.observations.write_for(1, 1).unwrap();
            let mut first = pin!(service.persist_cooldown(old, cutoff));
            let release = if prepared {
                let (ready, release) = pause_cooldown(&service, false);
                assert!(poll!(first.as_mut()).is_pending());
                ready.await.unwrap();
                Some(release)
            } else {
                None
            };
            let retry = Some(RetryAfter::Delay(Duration::from_secs(1200)));
            let failure = ProviderFailure::new(
                FailureKind::RateLimited { retry_after: retry },
                AppError::Network("limited".into()),
            );
            let n = service
                .observations
                .pending(1, cutoff)
                .accept(&Err(failure), Phase::Adapter, Duration::ZERO)
                .unwrap();
            let new = service.observations.write_for(1, n).unwrap();
            let until = new.block.blocked_until;
            if let Some(release) = release {
                release.send(()).unwrap();
                first.await;
                assert!(cache::read_cooldown(&service.database, "lrc_red")
                    .unwrap()
                    .is_none());
                service.persist_cooldown(new, cutoff).await;
            } else {
                service.persist_cooldown(new, cutoff).await;
                first.await;
            }
            let row = cache::read_cooldown(&service.database, "lrc_red")
                .unwrap()
                .unwrap();
            assert_eq!(row.blocked_until, until);
            assert_eq!(row.retry_after, Some(1200));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn health_admission_blocks_until_exact_relative_expiry_without_sql() {
        let (service, mut requests, counts) = controlled_providers(&["lrc_red"]);
        service
            .database
            .with(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER reject_cooldown BEFORE INSERT ON lyrics_provider_cooldown
                BEGIN SELECT RAISE(ABORT, 'injected cooldown failure'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let first = spawn_lookup(&service, "limited");
        let request = requests.recv().await.unwrap();
        let delay = Duration::from_secs(900);
        let failure = ProviderFailure::new(
            FailureKind::RateLimited {
                retry_after: Some(RetryAfter::Delay(delay)),
            },
            AppError::Network("limited".into()),
        );
        assert!(request.reply.send(Reply::Result(Err(failure))).is_ok());
        assert_error(first.await.unwrap(), &AppError::Network("limited".into()));
        let prior = service.observations.receipt(1).unwrap();
        let block = service.observations.health(1).1.unwrap();
        assert_eq!(block.started_at, prior.accepted_at);
        assert!(cache::read_cooldown(&service.database, "lrc_red")
            .unwrap()
            .is_none());
        let tick = Duration::from_nanos(1);
        time::advance(delay - tick).await;
        let input = metadata("another track");
        let blocked = service.resolve(&input).await;
        assert_error(
            blocked,
            &AppError::Network(format!(
                "lrc_red provider is rate-limited until {}",
                block.blocked_until
            )),
        );
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.observations.receipt(1), Some(prior));
        assert!(cache::read_cache(
            &service.database,
            &service.compute_fingerprint_hash(&input),
            "lrc_red"
        )
        .unwrap()
        .is_none());
        assert_released(&service);
        time::advance(tick).await;
        assert_eq!(Instant::now(), prior.accepted_at + delay);
        let mut next = pin!(service.resolve(&input));
        let request = next_lookup(next.as_mut(), &mut requests).await;
        assert_eq!(Instant::now(), prior.accepted_at + delay);
        request.complete(Ok(None));
        assert_eq!(next.await.unwrap(), None);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_eq!(service.observations.receipt(1).unwrap().ordinal, 2);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn health_admission_rechecks_after_preflight_before_taking_a_free_slot() {
        let (service, mut requests, counts) = controlled_providers(&["lrcmux"]);
        let input = metadata("preflight");
        let mut leader = pin!(service.resolve(&input));
        assert!(poll!(leader.as_mut()).is_pending());
        wait_until(|| service.db_worker.observed().0 == 1).await;
        let block = accept_network_failure(&service, 2);
        assert_eq!(service.slots[2].available_permits(), 1);
        let std::task::Poll::Ready(result) = poll!(leader.as_mut()) else {
            panic!("a blocked provider must not dispatch or queue");
        };
        assert_error(result, &cooldown_error("lrcmux", block.blocked_until));
        assert!(requests.try_recv().is_err());
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn health_admission_protects_existing_execution_and_rejects_queued_work() {
        let (service, mut requests, counts) = controlled_providers(&["lrc_red"]);
        let input = metadata("admitted");
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        let queued = spawn_lookup(&service, "waiting");
        wait_until(|| service.pending.available_permits() == 7).await;
        let block = accept_network_failure(&service, 1);
        let error = cooldown_error("lrc_red", block.blocked_until);
        assert_error(
            service.resolve(&metadata("blocked immediately")).await,
            &error,
        );
        assert_eq!(service.pending.available_permits(), 7);
        assert!(!request.reply.is_closed());
        let hit = timed(&input, "lrc_red", SyncLevel::Line);
        request.complete(Ok(Some(hit.clone())));
        assert_eq!(leader.await.unwrap(), Some(hit.clone()));
        assert_error(queued.await.unwrap(), &error);
        let receipt = service.observations.receipt(1).unwrap();
        assert_eq!(receipt.outcome, ObservationOutcome::Hit);
        assert_eq!(service.observations.health(1), (false, Some(block)));
        assert_eq!(service.resolve(&input).await.unwrap(), Some(hit));
        assert_eq!(service.observations.receipt(1), Some(receipt));
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn health_admission_is_provider_specific_and_preserves_lrclib_exclusion() {
        let (service, mut requests, counts) = controlled_providers(&IDS);
        accept_network_failure(&service, 1);
        for title in ["first", "second"] {
            let input = metadata(title);
            let mut leader = pin!(service.resolve(&input));
            let lrclib = next_lookup(leader.as_mut(), &mut requests).await;
            let mux = requests.try_recv().unwrap();
            assert_eq!((lrclib.id, mux.id), ("lrclib", "lrcmux"));
            assert!(requests.try_recv().is_err());
            let failure =
                ProviderFailure::new(FailureKind::Network, AppError::Network("offline".into()));
            assert!(lrclib.reply.send(Reply::Result(Err(failure))).is_ok());
            let hit = timed(&input, "lrcmux", SyncLevel::Line);
            mux.complete(Ok(Some(hit.clone())));
            assert_eq!(leader.await.unwrap(), Some(hit));
            assert_eq!(service.observations.health(0), (false, None));
        }
        assert_eq!(counts.started.load(Ordering::SeqCst), 4);
        assert_eq!(receipts(&service).map(|r| r.unwrap().ordinal), [2, 1, 2]);
        assert_released(&service);
    }

    #[test]
    fn health_admission_and_acceptance_agree_on_permit_order_under_contention() {
        let (service, _, _) = controlled_providers(&["lrcmux"]);
        let validation = check_cooldown(&service.database, "lrcmux", None).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let publisher = scope.spawn(|| {
                let mut free = None;
                let token = service
                    .observations
                    .pending(2, Instant::now() + Duration::from_secs(3));
                barrier.wait();
                token
                    .store_with_clock(
                        ObservationOutcome::Network,
                        Phase::Adapter,
                        Duration::ZERO,
                        ..,
                        || {
                            // Sample capacity at acceptance, under the actual provider mutex.
                            free = Some(service.slots[2].available_permits());
                            Instant::now()
                        },
                        SystemTime::now,
                    )
                    .unwrap();
                free.unwrap()
            });
            barrier.wait();
            // Hold any admitted permit until the publisher has sampled it.
            let admission = service.try_admit(2, &validation);
            let free = publisher.join().unwrap();
            match admission {
                Ok(Some(_permit)) => assert_eq!(free, 0),
                Err(failure) => {
                    assert_eq!(free, 1);
                    assert_eq!(failure.kind, FailureKind::Unclassified);
                }
                Ok(None) => panic!("no competing slot or SQLite writer"),
            }
        });
        assert!(service.observations.health(2).1.is_some());
        assert!(service.try_admit(2, &validation).is_err());
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_skips_full_slots_and_is_rechecked_after_queueing() {
        let (service, _requests, counts) = controlled_service();
        let slots = [(); 2].map(|_| service.slots[0].try_acquire().unwrap());
        let queued = spawn_lookup(&service, "queued");
        wait_until(|| service.pending.available_permits() == 7).await;
        let until = now() + 600;
        cache::write_cooldown(&service.database, "lrclib", until, "limited", None).unwrap();
        let expected = AppError::Network(format!("LRCLIB provider is rate-limited until {until}"));
        assert_error(
            within_deadline(service.resolve(&metadata("blocked"))).await,
            &expected,
        );
        assert_eq!(service.pending.available_permits(), 7);
        drop(slots);
        assert_error(within_deadline(queued).await.unwrap(), &expected);
        assert_eq!(service.slots[0].available_permits(), 2);
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        assert_eq!(receipts(&service), [None; 3]);
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_cooldown_recheck_uses_only_pending_and_global_budget() {
        let (service, mut requests, counts) = controlled_providers(&["lrc_red"]);
        let slot = service.slots[1].try_acquire().unwrap();
        let queued = spawn_lookup(&service, "queued cooldown");
        wait_until(|| service.pending.available_permits() == 7).await;
        let until = now() + 600;
        cache::write_cooldown(&service.database, "lrc_red", until, "limited", None).unwrap();

        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let mut blocker = Box::pin(service.db_worker.run(
            Instant::now() + Duration::from_secs(20),
            move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
            },
        ));
        assert!(poll!(blocker.as_mut()).is_pending());
        ready.await.unwrap();
        drop(slot);
        wait_until(|| service.db_worker.available() == (0, 7)).await;
        assert_eq!(service.slots[1].available_permits(), 1);
        assert_eq!(service.pending.available_permits(), 7);
        time::advance(Duration::from_secs(4)).await;
        assert!(!queued.is_finished());
        assert_eq!(service.slots[1].available_permits(), 1);
        release.send(()).unwrap();
        blocker.await.unwrap();
        assert_error(
            queued.await.unwrap(),
            &AppError::Network(format!("lrc_red provider is rate-limited until {until}")),
        );
        assert!(requests.try_recv().is_err());
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        assert_eq!(service.db_worker.available(), (1, 8));
        assert_eq!(service.pending.available_permits(), 8);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn competing_waiters_revalidate_again_after_losing_the_slot() {
        competing_waiters(true).await;
    }

    #[tokio::test(start_paused = true)]
    async fn stale_waiter_resuming_after_slot_release_observes_new_cooldown() {
        competing_waiters(false).await;
    }

    async fn competing_waiters(poll_while_occupied: bool) {
        let (service, mut requests, counts) = controlled_providers(&["lrc_red"]);
        let held = service.slots[1].try_acquire().unwrap();
        let a = metadata("first waiter");
        let b = metadata("second waiter");
        let mut first = pin!(service.resolve(&a));
        let mut second = pin!(service.resolve(&b));
        tokio::select! {
            _ = &mut first => panic!("first waiter finished before admission"),
            _ = &mut second => panic!("second waiter finished before admission"),
            _ = wait_until(|| service.pending.available_permits() == 6) => (),
        }
        drop(held);
        // Both pass the DB check before either can attempt the final acquisition.
        assert!(poll!(first.as_mut()).is_pending());
        wait_until(|| service.db_worker.observed().0 == 3).await;
        assert!(poll!(second.as_mut()).is_pending());
        wait_until(|| service.db_worker.observed().0 == 4).await;
        let request = next_lookup(first.as_mut(), &mut requests).await;
        if poll_while_occupied {
            assert!(poll!(second.as_mut()).is_pending());
        }
        assert_eq!(service.pending.available_permits(), 7);
        assert_eq!(service.slots[1].available_permits(), 0);
        let until = now() + 600;
        cache::write_cooldown(&service.database, "lrc_red", until, "limited", None).unwrap();
        request.complete(Ok(None));
        assert_eq!(first.await.unwrap(), None);
        // In the delayed case B has not been polled since its DB check completed.
        // A stale admission would dispatch immediately into the now-free slot.
        assert_eq!(service.slots[1].available_permits(), 1);
        // A's confirmed lrc.red miss adds one batch write after both validations.
        assert_eq!(service.db_worker.observed().0, 5);
        assert!(poll!(second.as_mut()).is_pending());
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_error(
            within_deadline(second).await,
            &AppError::Network(format!("lrc_red provider is rate-limited until {until}")),
        );
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.pending.available_permits(), 8);
        assert_eq!(service.slots[1].available_permits(), 1);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_published_after_preflight_prevents_immediate_admission() {
        let (service, _requests, counts) = controlled_service();
        let input = metadata("delayed preflight");
        let mut leader = pin!(service.resolve(&input));
        assert!(poll!(leader.as_mut()).is_pending());
        wait_until(|| service.db_worker.observed().0 == 1).await;
        let until = now() + 600;
        cache::write_cooldown(&service.database.clone(), "lrclib", until, "limited", None).unwrap();
        assert!(poll!(leader.as_mut()).is_pending());
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        assert_error(
            within_deadline(leader).await,
            &AppError::Network(format!("LRCLIB provider is rate-limited until {until}")),
        );
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        assert_eq!(service.pending.available_permits(), 8);
        assert_eq!(service.slots[0].available_permits(), 2);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_cooldown_clear_invalidates_admission_before_commit() {
        let (service, _, _) = controlled_service();
        let db = service.database.clone();
        cache::write_cooldown(&db, "lrclib", now() - 1, "expired", None).unwrap();
        let validation = check_cooldown(&db, "lrclib", None).unwrap();
        let slots = &service.slots[0];
        let pool = Pool::new(1);
        let (authorized, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        *pool.commit_hooks.after_authorization.lock().unwrap() = Some(Box::new(move || {
            authorized.send(()).unwrap();
            wait.recv().unwrap();
        }));
        let writer = db.clone();
        let mut clear = pin!(pool.run(Instant::now() + Duration::from_secs(10), move || {
            cache::clear_cooldown(&writer, "lrclib")
        }));
        assert!(poll!(clear.as_mut()).is_pending());
        ready.await.unwrap();
        // SQLite is still locked by the writer. Admission must reject the old check now.
        assert!(service.try_admit(0, &validation).unwrap().is_none());
        assert_eq!(slots.available_permits(), 2);
        release.send(()).unwrap();
        clear.await.unwrap().unwrap();
        let fresh = check_cooldown(&db, "lrclib", None).unwrap();
        assert!(service.try_admit(0, &fresh).unwrap().is_some());
        assert_eq!(slots.available_permits(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn queued_time_is_global_only_and_provider_cutoff_rejects_ready_result() {
        let (service, mut requests, counts) = controlled_service();
        let slots = [(); 2].map(|_| service.slots[0].try_acquire().unwrap());
        let start = Instant::now();
        let leader = spawn_lookup(&service, "delayed");
        wait_until(|| service.pending.available_permits() == 7).await;
        time::advance(Duration::from_secs(5)).await;
        assert_eq!(counts.started.load(Ordering::SeqCst), 0);
        drop(slots);
        let request = within_deadline(requests.recv()).await.unwrap();
        time::advance(Duration::from_millis(2999)).await;
        assert!(!request.reply.is_closed());
        assert_eq!(service.observations.receipt(0), None);
        time::advance(Duration::from_millis(1)).await;
        assert_error(
            leader.await.unwrap(),
            &AppError::Network("lyrics request exceeded provider timeout of 3s".into()),
        );
        assert!(request.reply.is_closed());
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        let first = service.observations.receipt(0).unwrap();
        assert_eq!(first.ordinal, 1);
        assert_eq!(first.outcome, ObservationOutcome::ProviderBudget);
        assert_eq!(first.phase, Phase::Adapter);
        assert_eq!(first.accepted_at, start + Duration::from_secs(8));
        assert_eq!(first.latency, Duration::from_secs(3));

        // A ready reply left unobserved until the cutoff must lose even if polled first.
        let input = metadata("ready");
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        request.complete(Ok(Some(lyrics(&input))));
        time::advance(Duration::from_secs(3)).await;
        assert_error(
            leader.await,
            &AppError::Network("lyrics request exceeded provider timeout of 3s".into()),
        );
        let second = service.observations.receipt(0).unwrap();
        assert_eq!(second.ordinal, 2);
        assert_eq!(second.outcome, ObservationOutcome::ProviderBudget);
        assert_eq!(second.phase, Phase::Adapter);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert!(cache::read_cache(
            &service.database,
            &service.compute_fingerprint_hash(&input),
            "lrclib"
        )
        .unwrap()
        .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn provider_budget_requires_an_open_global_window_at_acceptance() {
        // Drive collection directly so the outer generation timer cannot mask dispatch behavior.
        for (global_secs, resume_secs) in [(2, 2), (3, 3), (10, 4), (10, 10), (10, 11)] {
            let (service, mut requests, counts) = controlled_service();
            let query = TrackQuery {
                fingerprint: build_fingerprint(&metadata("window")),
            };
            let phases = GenerationPhases::default();
            let start = Instant::now();
            let deadline = start + Duration::from_secs(global_secs);
            let mut collect = pin!(service.collect(&query, "window", deadline, &phases));
            let request = tokio::select! {
                _ = &mut collect => panic!("missing dispatch"),
                request = requests.recv() => request.unwrap(),
            };
            time::advance(Duration::from_secs(resume_secs)).await;
            let (outcomes, _) = collect.await.unwrap();
            assert_eq!(outcomes.len(), 1);
            assert_eq!(
                outcomes[0].result.as_ref().unwrap_err().kind,
                FailureKind::Timeout
            );
            assert!(request.reply.is_closed());
            assert_eq!(counts.started.load(Ordering::SeqCst), 1);
            if resume_secs < global_secs {
                let receipt = service.observations.receipt(0).unwrap();
                assert_eq!(receipt.outcome, ObservationOutcome::ProviderBudget);
                assert_eq!(receipt.accepted_at, start + Duration::from_secs(4));
                assert_eq!(receipt.ordinal, 1);
            } else {
                assert_eq!(service.observations.receipt(0), None);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn global_cutoff_prevents_retrospective_provider_budget_receipt() {
        let (service, mut requests, counts) = controlled_service();
        let input = metadata("unpolled");
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        time::advance(Duration::from_secs(11)).await;
        assert_error(leader.await, &AppError::Network(DEADLINE_ERROR.into()));
        assert!(request.reply.is_closed());
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.observations.receipt(0), None);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn global_cutoff_drops_active_and_queued_work_before_shared_publication() {
        let (service, mut requests, counts) = controlled_providers(&["lrclib", "lrcmux"]);
        let slots = [(); 2].map(|_| service.slots[0].try_acquire().unwrap());
        let other = service.slots[2].try_acquire().unwrap();
        let input = metadata("global");
        let leader = spawn_lookup(&service, "global");
        wait_until(|| service.pending.available_permits() == 6).await;
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        time::advance(Duration::from_secs(8)).await;
        drop(slots);
        let request = within_deadline(requests.recv()).await.unwrap();
        time::advance(Duration::from_millis(1999)).await;
        assert!(!request.reply.is_closed());
        assert!(poll!(follower.as_mut()).is_pending());
        time::advance(Duration::from_millis(1)).await;
        let error = AppError::Network(DEADLINE_ERROR.into());
        assert_error(follower.await, &error);
        assert!(request.reply.is_closed());
        assert_eq!(service.slots[0].available_permits(), 2);
        assert_eq!(service.pending.available_permits(), 8);
        assert_error(leader.await.unwrap(), &error);
        assert_eq!(service.observations.receipt(0), None);
        assert_eq!(service.observations.receipt(2), None);
        drop(other);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn global_cutoff_rejects_ready_reply_and_does_not_dispatch_queued_provider() {
        let (service, mut requests, counts) = controlled_providers(&["lrc_red", "lrclib"]);
        let full = [(); 2].map(|_| service.slots[0].try_acquire().unwrap());
        let other = service.slots[1].try_acquire().unwrap();
        let input = metadata("cutoff");
        let mut leader = pin!(service.resolve(&input));
        tokio::select! {
            _ = &mut leader => panic!("leader completed before admission"),
            _ = wait_until(|| service.pending.available_permits() == 6) => (),
        }
        time::advance(Duration::from_secs(7)).await;
        drop(full);
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        request.complete(Ok(Some(lyrics(&input))));
        time::advance(Duration::from_secs(3)).await;
        drop(other);
        assert_error(leader.await, &AppError::Network(DEADLINE_ERROR.into()));
        assert_eq!(service.observations.receipt(0), None);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(service.pending.available_permits(), 8);
        assert!(cache::read_cache(
            &service.database,
            &service.compute_fingerprint_hash(&input),
            "lrclib"
        )
        .unwrap()
        .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn cached_provider_does_not_take_a_slot_or_suppress_other_providers() {
        let (service, mut requests, counts) =
            controlled_providers(&["lrclib", "lrc_red", "lrcmux"]);
        let input = metadata("cached mix");
        let hash = service.compute_fingerprint_hash(&input);
        let hit = lyrics(&input);
        cache::write_cache(&service.database, &hash, "lrclib", &hit, Some(3600)).unwrap();
        cache::write_negative_cache(&service.database, &hash, "lrc_red").unwrap();
        let before = total_changes(&service.database);
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        assert_eq!(request.id, "lrcmux");
        assert_eq!(
            service.slots.each_ref().map(Slots::available_permits),
            [2, 1, 0]
        );
        request.complete(Err(AppError::Network("offline".into())));
        assert_eq!(leader.await.unwrap(), Some(hit));
        assert_eq!(service.observations.receipt(0), None);
        assert_eq!(service.observations.receipt(1), None);
        assert_eq!(total_changes(&service.database), before);
        assert_eq!(service.db_worker.observed(), (1, 0));
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert!(cache::read_cache(&service.database, &hash, "lrcmux")
            .unwrap()
            .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_provider_phases_survive_provider_timeout_and_late_decode() {
        let (service, mut requests, _) = controlled_providers(&["lrclib", "lrc_red", "lrcmux"]);
        let held = service.slots[1].try_acquire().unwrap();
        let phases = GenerationPhases::default();
        let query = TrackQuery {
            fingerprint: build_fingerprint(&metadata("phases")),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut collect = pin!(service.collect(&query, "phases", deadline, &phases));
        let first = tokio::select! {
            _ = &mut collect => panic!("missing dispatch"),
            request = requests.recv() => request.unwrap(),
        };
        let last = requests.try_recv().unwrap();
        assert_eq!((first.id, last.id), ("lrclib", "lrcmux"));
        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        assert!(first
            .reply
            .send(Reply::Decode(Box::new(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
                Ok(None)
            })))
            .is_ok());
        assert!(poll!(collect.as_mut()).is_pending());
        ready.await.unwrap();
        let snapshot = || phases.providers.each_ref().map(PhaseTracker::snapshot);
        let active = [
            Phase::DecoderExecution,
            Phase::ProviderAdmission,
            Phase::Adapter,
        ];
        assert_eq!(snapshot(), active);
        assert_eq!(receipts(&service), [None; 3]);
        time::advance(Duration::from_secs(3)).await;
        assert!(poll!(collect.as_mut()).is_pending());
        assert!(last.reply.is_closed());
        assert_eq!(snapshot(), active);
        let accepted = receipts(&service);
        assert_eq!(accepted[1], None);
        for i in [0, 2] {
            let receipt = accepted[i].unwrap();
            assert_eq!(receipt.phase, active[i]);
            assert_eq!(receipt.outcome, ObservationOutcome::ProviderBudget);
        }
        release.send(()).unwrap();
        wait_until(|| service.decoder.available().0 == 2).await;
        assert_eq!(snapshot(), active);
        assert_eq!(receipts(&service), accepted);
        drop(held);
        let queued = tokio::select! {
            _ = &mut collect => panic!("missing queued dispatch"),
            request = requests.recv() => request.unwrap(),
        };
        assert_eq!(queued.id, "lrc_red");
        queued.complete(Ok(None));
        let (outcomes, _) = collect.await.unwrap();
        assert_eq!(outcomes[0].phase, Phase::DecoderExecution);
        assert_eq!(outcomes[1].phase, Phase::Adapter);
        assert_eq!(outcomes[2].phase, Phase::Adapter);
        for index in [0, 2] {
            let failure = outcomes[index].result.as_ref().unwrap_err();
            assert_eq!(failure.kind, FailureKind::Timeout);
            assert_eq!(format!("{failure:?}"), format!("{:?}", work::timeout()));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn global_cutoff_keeps_validation_queue_and_running_decoder_phases() {
        let (service, mut requests, _) = controlled_providers(&["lrclib", "lrc_red", "lrcmux"]);
        let input = metadata("global phases");
        let query = TrackQuery {
            fingerprint: build_fingerprint(&input),
        };
        let phases = GenerationPhases::default();
        // Less generation time remains than a provider's three-second budget.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut timed = Box::pin(work::before(
            deadline,
            service.collect(&query, "global", deadline, &phases),
        ));
        let first = tokio::select! {
            _ = &mut timed => panic!("missing dispatch"),
            request = requests.recv() => request.unwrap(),
        };
        let second = requests.try_recv().unwrap();
        let third = requests.try_recv().unwrap();
        let mut releases = Vec::new();
        for request in [first, second] {
            let (started, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            assert!(request
                .reply
                .send(Reply::Decode(Box::new(move || {
                    started.send(()).unwrap();
                    wait.recv().unwrap();
                    Ok(None)
                })))
                .is_ok());
            assert!(poll!(timed.as_mut()).is_pending());
            ready.await.unwrap();
            releases.push(release);
        }
        let mut candidate = lyrics(&input);
        candidate.provider = third.id.into();
        third.complete(Ok(Some(candidate)));
        assert!(poll!(timed.as_mut()).is_pending());
        assert_eq!(service.decoder.available(), (0, 7));
        time::advance(Duration::from_secs(2)).await;
        assert!(timed.await.is_none());
        let expected = [
            Phase::DecoderExecution,
            Phase::DecoderExecution,
            Phase::CandidateValidationQueue,
        ];
        assert_eq!(
            phases.providers.each_ref().map(PhaseTracker::snapshot),
            expected
        );
        assert_eq!(service.decoder.available(), (0, 8));
        for release in releases {
            release.send(()).unwrap();
        }
        wait_until(|| service.decoder.available().0 == 2).await;
        assert_eq!(
            phases.providers.each_ref().map(PhaseTracker::snapshot),
            expected
        );
        assert_eq!(service.decoder.observed(), (2, 0));
        assert_eq!(receipts(&service), [None; 3]);
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_attribution_observation_validation_uses_remaining_global_budget() {
        for global_expiry in [false, true] {
            let (service, mut requests, _) = controlled_service();
            let input = metadata("validation boundary");
            let start = Instant::now();
            let mut leader = pin!(service.resolve(&input));
            let request = next_lookup(leader.as_mut(), &mut requests).await;
            let (entered, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            *service.decoder.validation_started.lock().unwrap() = Some(Box::new(move || {
                entered.send(()).unwrap();
                wait.recv().unwrap();
            }));
            let latency = Duration::from_millis(2999);
            time::advance(latency).await;
            let hit = lyrics(&input);
            request.complete(Ok(Some(hit.clone())));
            assert!(poll!(leader.as_mut()).is_pending());
            ready.await.unwrap();
            time::advance(Duration::from_millis(2)).await;
            assert!(poll!(leader.as_mut()).is_pending());
            assert_eq!(receipts(&service), [None; 3]);
            if global_expiry {
                time::advance(Duration::from_millis(6999)).await;
                assert_error(leader.await, &AppError::Network(DEADLINE_ERROR.into()));
                assert_eq!(service.decoder.available(), (1, 8));
                release.send(()).unwrap();
                wait_until(|| service.decoder.observed() == (1, 0)).await;
                assert_eq!(receipts(&service), [None; 3]);
                assert_eq!(service.db_worker.observed(), (1, 0));
            } else {
                release.send(()).unwrap();
                assert_eq!(leader.await.unwrap(), Some(hit));
                let receipt = service.observations.receipt(0).unwrap();
                assert_eq!(receipt.outcome, ObservationOutcome::Hit);
                assert_eq!(receipt.phase, Phase::CandidateValidation);
                assert_eq!(receipt.latency, latency);
                assert_eq!(receipt.accepted_at, start + Duration::from_millis(3001));
            }
            assert_released(&service);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn provider_timeout_includes_decode_queue_and_cancels_waiter() {
        let (service, mut requests, counts) = controlled_service();
        let mut blockers = Vec::new();
        for _ in 0..2 {
            let (started, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let pool = service.decoder.clone();
            let job = tokio::spawn(async move {
                pool.run(Instant::now() + Duration::from_secs(10), move || {
                    started.send(()).unwrap();
                    wait.recv().unwrap();
                })
                .await
                .unwrap()
            });
            ready.await.unwrap();
            blockers.push((release, job));
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let decode = |request: Lookup| {
            let probe = calls.clone();
            assert!(request
                .reply
                .send(Reply::Decode(Box::new(move || {
                    probe.fetch_add(1, Ordering::SeqCst);
                    Ok(None)
                })))
                .is_ok());
        };
        let cancelled = spawn_lookup(&service, "cancel queued decode");
        decode(requests.recv().await.unwrap());
        wait_until(|| service.decoder.available() == (0, 7)).await;
        cancelled.abort();
        assert!(cancelled.await.unwrap_err().is_cancelled());
        assert_eq!(service.decoder.available(), (0, 8));
        assert_released(&service);
        assert_eq!(receipts(&service), [None; 3]);

        let leader = spawn_lookup(&service, "queued decode");
        decode(requests.recv().await.unwrap());
        wait_until(|| service.decoder.available() == (0, 7)).await;
        time::advance(Duration::from_millis(2999)).await;
        assert!(!leader.is_finished());
        time::advance(Duration::from_millis(1)).await;
        wait_until(|| leader.is_finished()).await;
        assert_error(
            leader.await.unwrap(),
            &AppError::Network("lyrics request exceeded provider timeout of 3s".into()),
        );
        assert_eq!(service.decoder.available(), (0, 8));
        let receipt = service.observations.receipt(0).unwrap();
        assert_eq!(receipt.ordinal, 1);
        assert_eq!(receipt.outcome, ObservationOutcome::ProviderBudget);
        assert_eq!(receipt.phase, Phase::DecoderQueue);
        for (release, job) in blockers {
            release.send(()).unwrap();
            job.await.unwrap();
        }
        assert_eq!(service.decoder.available(), (2, 8));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_eq!(service.observations.receipt(0), Some(receipt));
    }

    #[tokio::test(start_paused = true)]
    async fn late_decode_holds_permit_without_publishing_or_mutating_cache() {
        let (service, mut requests, counts) = controlled_service();
        let held = [(); 2].map(|_| service.slots[0].try_acquire().unwrap());
        let input = metadata("late decode");
        let start = Instant::now();
        let leader = spawn_lookup(&service, "late decode");
        wait_until(|| service.pending.available_permits() == 7).await;
        time::advance(Duration::from_secs(8)).await;
        drop(held);
        let request = requests.recv().await.unwrap();
        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let late = lyrics(&input);
        assert!(request
            .reply
            .send(Reply::Decode(Box::new(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
                Ok(Some(late))
            })))
            .is_ok());
        ready.await.unwrap();
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        let until = now() + 600;
        cache::write_cooldown(&service.database, "lrclib", until, "limited", None).unwrap();
        time::advance(Duration::from_secs(2)).await;
        wait_until(|| leader.is_finished()).await;
        assert_eq!(start.elapsed(), Duration::from_secs(10));
        assert_error(
            leader.await.unwrap(),
            &AppError::Network(DEADLINE_ERROR.into()),
        );
        assert_eq!(service.decoder.available(), (1, 8));
        assert_eq!(service.dedup.len(), 0);
        release.send(()).unwrap();
        wait_until(|| service.decoder.available() == (2, 8)).await;
        assert_error(follower.await, &AppError::Network(DEADLINE_ERROR.into()));
        assert_eq!(receipts(&service), [None; 3]);
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 1);
        assert!(cache::read_cache(
            &service.database,
            &service.compute_fingerprint_hash(&input),
            "lrclib"
        )
        .unwrap()
        .is_none());
        assert_eq!(
            cache::read_cooldown(&service.database, "lrclib")
                .unwrap()
                .unwrap()
                .blocked_until,
            until
        );
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_timeouts_leave_late_decodes_and_panics_owned_until_joined() {
        let (service, mut requests, counts) = controlled_service();
        let prior = spawn_lookup(&service, "prior");
        requests.recv().await.unwrap().complete(Ok(None));
        assert_eq!(prior.await.unwrap().unwrap(), None);
        let receipt = service.observations.receipt(0).unwrap();
        assert_eq!(receipt.ordinal, 1);
        assert_eq!(receipt.outcome, ObservationOutcome::Miss);
        let input = metadata("supervised");
        let timeout = AppError::Network("lyrics request exceeded provider timeout of 3s".into());
        for round in 0..6 {
            let leader = spawn_lookup(&service, "supervised");
            let request = requests.recv().await.unwrap();
            let mut follower = pin!(service.resolve(&input));
            let mut delayed = pin!(service.resolve(&input));
            assert!(poll!(follower.as_mut()).is_pending());
            assert!(poll!(delayed.as_mut()).is_pending());
            let (started, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            assert!(request
                .reply
                .send(Reply::Decode(Box::new(move || {
                    started.send(()).unwrap();
                    wait.recv().unwrap();
                    if round % 2 == 1 {
                        panic!("late decoder panic");
                    }
                    Ok(None)
                })))
                .is_ok());
            ready.await.unwrap();
            time::advance(Duration::from_secs(3)).await;
            wait_until(|| leader.is_finished()).await;
            assert_error(leader.await.unwrap(), &timeout);
            assert_error(follower.await, &timeout);
            assert_eq!(service.dedup.len(), 0);
            assert_eq!(service.decoder.available(), (1, 8));
            assert_eq!(service.decoder.observed(), (round, round / 2));
            let receipt = service.observations.receipt(0).unwrap();
            assert_eq!(receipt.ordinal, round as u128 + 2);
            assert_eq!(receipt.outcome, ObservationOutcome::ProviderBudget);
            assert_eq!(receipt.phase, Phase::DecoderExecution);
            release.send(()).unwrap();
            wait_until(|| service.decoder.available() == (2, 8)).await;
            assert_eq!(service.decoder.observed(), (round + 1, (round + 1) / 2));
            assert_eq!(service.observations.receipt(0), Some(receipt));
            assert_error(delayed.await, &timeout);
        }
        assert_eq!(counts.started.load(Ordering::SeqCst), 7);
        assert_eq!(counts.dropped.load(Ordering::SeqCst), 7);
        assert_eq!(Arc::into_inner(service).unwrap().shutdown().await, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn observation_cancelled_decoder_checkpoint_cannot_replace_new_generation() {
        let (service, mut requests, counts) = controlled_service();
        let input = metadata("replacement");
        let mut leader = Box::pin(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (checked, checkpoint) = oneshot::channel();
        assert!(request
            .reply
            .send(Reply::Decode(Box::new(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
                checked.send(work::checkpoint()).unwrap();
                Ok(None)
            })))
            .is_ok());
        assert!(poll!(leader.as_mut()).is_pending());
        ready.await.unwrap();
        drop(leader);
        assert_released(&service);
        assert_eq!(service.decoder.available(), (1, 8));
        assert_eq!(receipts(&service), [None; 3]);

        let mut replacement = pin!(service.resolve(&input));
        let hit = lyrics(&input);
        next_lookup(replacement.as_mut(), &mut requests)
            .await
            .complete(Ok(Some(hit.clone())));
        assert_eq!(replacement.await.unwrap(), Some(hit.clone()));
        let accepted = receipts(&service);
        assert_eq!(accepted[0].unwrap().ordinal, 1);
        assert_eq!(accepted[0].unwrap().outcome, ObservationOutcome::Hit);
        release.send(()).unwrap();
        assert!(
            matches!(checkpoint.await.unwrap(), Err(AppError::Network(message))
            if message == "lyrics work cancelled or expired")
        );
        wait_until(|| service.decoder.observed() == (2, 0)).await;
        assert_eq!(service.decoder.available(), (2, 8));
        assert_eq!(service.resolve(&input).await.unwrap(), Some(hit));
        assert_eq!(receipts(&service), accepted);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert_released(&service);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_drains_worker_after_leader_cancellation() {
        let (service, mut requests, _) = controlled_service();
        let leader = spawn_lookup(&service, "shutdown");
        let request = requests.recv().await.unwrap();
        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        assert!(request
            .reply
            .send(Reply::Decode(Box::new(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
                panic!("panic during drain")
            })))
            .is_ok());
        ready.await.unwrap();
        let input = metadata("shutdown");
        let mut follower = Box::pin(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        leader.abort();
        assert!(leader.await.unwrap_err().is_cancelled());
        assert_error(
            follower.await,
            &AppError::Network("lyrics lookup cancelled".into()),
        );
        assert_eq!(service.decoder.available(), (1, 8));
        assert_eq!(service.decoder.observed(), (0, 0));
        assert_eq!(receipts(&service), [None; 3]);
        assert_released(&service);
        let mut service = Arc::into_inner(service).unwrap();
        let (snapshot, mut drained) = oneshot::channel();
        service.observations.after_drain = Some(snapshot);
        let mut draining = pin!(service.shutdown());
        assert!(poll!(draining.as_mut()).is_pending());
        assert_eq!(drained.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        release.send(()).unwrap();
        assert_eq!(draining.await, 1);
        assert_eq!(drained.await.unwrap(), [None; 3]);
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_before_claim_rolls_back_prepared_sql() {
        cancel_cache_write(CancelAt::BeforeClaim, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_after_claim_before_final_authorization_rolls_back() {
        cancel_cache_write(CancelAt::AfterClaim, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn batch_deadline_after_claim_rolls_back_all_prepared_rows() {
        cancel_cache_write(CancelAt::DeadlineAfterClaim, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_after_authorization_does_not_wait_for_commit() {
        cancel_cache_write(CancelAt::AfterAuthorization, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn late_authorized_worker_panic_is_joined_without_republication() {
        cancel_cache_write(CancelAt::AfterAuthorization, true).await;
    }

    enum CancelAt {
        BeforeClaim,
        AfterClaim,
        DeadlineAfterClaim,
        AfterAuthorization,
    }

    async fn cancel_cache_write(point: CancelAt, panic_after_release: bool) {
        let (service, mut requests, counts) = controlled_providers(&["lrclib", "lrcmux"]);
        let input = metadata("cancel write");
        let hash = service.compute_fingerprint_hash(&input);
        let leader = spawn_lookup(&service, &input.title);
        let request = requests.recv().await.unwrap();
        let miss = requests.recv().await.unwrap();
        let mut follower = Box::pin(service.resolve(&input));
        let mut delayed = Box::pin(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        assert!(poll!(delayed.as_mut()).is_pending());
        let until = now() + 600;
        cache::write_cooldown(&service.database, "lrclib", until, "new", None).unwrap();
        let before = total_changes(&service.database);
        let changes = service.database.lyrics_cooldown_changes.subscribe();
        let hooks = &service.db_worker.commit_hooks;
        let (gate, authorized) = match point {
            CancelAt::BeforeClaim => (&hooks.before_claim, false),
            CancelAt::AfterClaim | CancelAt::DeadlineAfterClaim => (&hooks.after_claim, false),
            CancelAt::AfterAuthorization => (&hooks.after_authorization, true),
        };
        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        *gate.lock().unwrap() = Some(Box::new(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            if panic_after_release {
                panic!("late cache worker panic");
            }
        }));
        let expected = lyrics(&input);
        request.complete(Ok(Some(expected.clone())));
        miss.complete(Ok(None));
        ready.await.unwrap();
        let accepted = assert_batch_receipts(
            &service,
            [
                Some(ObservationOutcome::Hit),
                None,
                Some(ObservationOutcome::Miss),
            ],
        );
        let cancelled = if matches!(point, CancelAt::DeadlineAfterClaim) {
            time::advance(Duration::from_secs(10)).await;
            wait_until(|| leader.is_finished()).await;
            let error = AppError::Network(DEADLINE_ERROR.into());
            assert_error(leader.await.unwrap(), &error);
            error
        } else {
            leader.abort();
            wait_until(|| leader.is_finished()).await;
            assert!(leader.await.unwrap_err().is_cancelled());
            AppError::Network("lyrics lookup cancelled".into())
        };
        assert_error(follower.await, &cancelled);
        assert_eq!(service.dedup.len(), 0);
        assert_eq!(service.db_worker.available(), (0, 8));
        assert_eq!(service.db_worker.observed(), (1, 0));
        assert_eq!(receipts(&service), accepted);
        release.send(()).unwrap();
        wait_until(|| service.db_worker.available() == (1, 8)).await;
        let panics = usize::from(panic_after_release);
        assert_eq!(service.db_worker.observed(), (2, panics));
        assert_error(delayed.await, &cancelled);
        assert_eq!(receipts(&service), accepted);
        assert_eq!(service.dedup.len(), 0);
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        assert!(!changes.has_changed().unwrap());
        if panic_after_release {
            // Unwinding through Db::with poisons the shared connection mutex.
            assert!(
                matches!(cache::read_cache(&service.database, &hash, "lrclib"),
                Err(AppError::Database(message)) if message == "database lock was poisoned")
            );
        } else {
            let row = cache::read_cache(&service.database, &hash, "lrclib").unwrap();
            let stored =
                row.map(|row| serde_json::from_str::<UnifiedLyrics>(&row.synced_json).unwrap());
            assert_eq!(stored, authorized.then_some(expected));
            let miss = cache::read_cache(&service.database, &hash, "lrcmux").unwrap();
            assert_eq!(miss.map(|row| row.negative), authorized.then_some(true));
            assert_eq!(total_changes(&service.database) - before, 2);
            assert_eq!(
                cache::read_cooldown(&service.database, "lrclib")
                    .unwrap()
                    .unwrap()
                    .blocked_until,
                until
            );
        }
        assert_eq!(Arc::into_inner(service).unwrap().shutdown().await, panics);
    }

    #[tokio::test(start_paused = true)]
    async fn deferred_commit_failure_is_shared_and_never_retried() {
        let (service, mut requests, counts) = controlled_providers(&["lrclib", "lrcmux"]);
        service
            .database
            .with(|conn| {
                conn.execute_batch(
                    "PRAGMA foreign_keys = ON;
                 CREATE TABLE parent(id INTEGER PRIMARY KEY);
                 CREATE TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
                 CREATE TRIGGER break_commit AFTER INSERT ON lyrics_cache
                 WHEN NEW.provider = 'lrcmux'
                 BEGIN INSERT INTO child VALUES (1); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let input = metadata("commit failure");
        let before = total_changes(&service.database);
        let mut leader = pin!(service.resolve(&input));
        let request = next_lookup(leader.as_mut(), &mut requests).await;
        let miss = requests.try_recv().unwrap();
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        let (send, mut authorized) = oneshot::channel();
        *service
            .db_worker
            .commit_hooks
            .after_authorization
            .lock()
            .unwrap() = Some(Box::new(move || send.send(()).unwrap()));
        request.complete(Ok(Some(lyrics(&input))));
        miss.complete(Ok(None));
        let expected = AppError::Database("FOREIGN KEY constraint failed".into());
        assert_error(leader.await, &expected);
        authorized.try_recv().unwrap();
        assert_error(follower.await, &expected);
        assert_batch_receipts(
            &service,
            [
                Some(ObservationOutcome::Hit),
                None,
                Some(ObservationOutcome::Miss),
            ],
        );
        assert_eq!(service.db_worker.observed(), (2, 0));
        assert_eq!(counts.started.load(Ordering::SeqCst), 2);
        // Two cache writes and one deferred FK violation, with no second attempt.
        assert_eq!(total_changes(&service.database) - before, 3);
        assert_eq!(service.dedup.len(), 0);
        service
            .database
            .with(|conn| {
                assert!(conn.is_autocommit());
                assert_eq!(
                    conn.query_row("SELECT count(*) FROM lyrics_cache", [], |row| row
                        .get::<_, i64>(0))?,
                    0
                );
                Ok(())
            })
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn authorized_commit_can_finish_after_shared_expiry_without_clearing_cooldown() {
        let (service, mut requests, counts) = controlled_providers(&["lrclib", "lrc_red"]);
        let input = metadata("authorized");
        let hash = service.compute_fingerprint_hash(&input);
        let start = Instant::now();
        let leader = spawn_lookup(&service, "authorized");
        let request = requests.recv().await.unwrap();
        let other = requests.recv().await.unwrap();
        let mut follower = pin!(service.resolve(&input));
        let mut delayed = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        assert!(poll!(delayed.as_mut()).is_pending());
        let until = now() + 600;
        cache::write_cooldown(&service.database, "lrclib", until, "limited", None).unwrap();
        let changes = service.database.lyrics_cooldown_changes.subscribe();
        let (authorized, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let hook = &service.db_worker.commit_hooks.after_authorization;
        *hook.lock().unwrap() = Some(Box::new(move || {
            authorized.send(Instant::now()).unwrap();
            wait.recv().unwrap();
        }));
        let expected = lyrics(&input);
        request.complete(Ok(Some(expected.clone())));
        // Only this provider needs refreshing when the replacement finally reads SQLite.
        let mut expired = timed(&input, "lrc_red", SyncLevel::Line);
        expired.ttl_seconds = Some(0);
        other.complete(Ok(Some(expired.clone())));
        assert!(ready.await.unwrap() < start + Duration::from_secs(10));
        let accepted = assert_batch_receipts(
            &service,
            [
                Some(ObservationOutcome::Hit),
                Some(ObservationOutcome::Hit),
                None,
            ],
        );
        time::advance(Duration::from_secs(10)).await;
        wait_until(|| leader.is_finished()).await;
        assert_eq!(start.elapsed(), Duration::from_secs(10));
        let error = AppError::Network(DEADLINE_ERROR.into());
        assert_error(leader.await.unwrap(), &error);
        assert_error(follower.await, &error);
        assert_eq!(service.dedup.len(), 0);
        assert_eq!(service.db_worker.available(), (0, 8));

        // Register a replacement before the old COMMIT can finish.
        assert_eq!(receipts(&service), accepted);
        let mut replacement = pin!(service.resolve(&input));
        assert!(poll!(replacement.as_mut()).is_pending());
        assert_eq!(service.db_worker.available(), (0, 7));
        release.send(()).unwrap();
        wait_until(|| service.db_worker.observed().0 == 2).await;
        assert_error(delayed.await, &error);
        assert_eq!(receipts(&service), accepted);
        assert_eq!(service.dedup.len(), 1);
        assert_eq!(
            cache::read_cooldown(&service.database, "lrclib")
                .unwrap()
                .unwrap()
                .blocked_until,
            until
        );
        let row = cache::read_cache(&service.database, &hash, "lrclib")
            .unwrap()
            .unwrap();
        assert!(!row.negative);
        assert_eq!(
            serde_json::from_str::<UnifiedLyrics>(&row.synced_json).unwrap(),
            expected
        );
        let read_red = || {
            let row = cache::read_cache(&service.database, &hash, "lrc_red")
                .unwrap()
                .unwrap();
            serde_json::from_str::<UnifiedLyrics>(&row.synced_json).unwrap()
        };
        assert_eq!(read_red(), expired);
        let refresh = next_lookup(replacement.as_mut(), &mut requests).await;
        assert_eq!(refresh.id, "lrc_red");
        let mut newer = timed(&input, "lrc_red", SyncLevel::Line);
        newer.lines[0].text = "replacement".into();
        refresh.complete(Ok(Some(newer.clone())));
        assert_eq!(replacement.await.unwrap(), Some(newer.clone()));
        assert_eq!(read_red(), newer);
        assert_eq!(service.observations.receipt(0), accepted[0]);
        assert_eq!(service.observations.receipt(1).unwrap().ordinal, 2);
        assert!(!changes.has_changed().unwrap());
        assert_eq!(counts.started.load(Ordering::SeqCst), 3);
        assert_eq!(service.db_worker.observed(), (4, 0));
        assert_eq!(service.db_worker.available(), (1, 8));
        assert_eq!(service.dedup.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn global_deadline_covers_cache_read_and_blocked_write() {
        for write in [false, true] {
            let (service, mut requests, counts) = controlled_service();
            let input = metadata("locked");
            let hash = service.compute_fingerprint_hash(&input);
            let start = Instant::now();
            let leader = write.then(|| spawn_lookup(&service, "locked"));
            let response = if write {
                Some(requests.recv().await.unwrap())
            } else {
                None
            };
            let (locked, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let db = service.database.clone();
            let lock = tokio::task::spawn_blocking(move || {
                db.with(|_| {
                    locked.send(()).unwrap();
                    wait.recv().unwrap();
                    Ok(())
                })
            });
            ready.await.unwrap();
            let leader = leader.unwrap_or_else(|| spawn_lookup(&service, "locked"));
            if let Some(response) = response {
                response.complete(Ok(Some(lyrics(&input))));
            }
            wait_until(|| service.db_worker.available().0 == 0).await;
            let mut follower = pin!(service.resolve(&input));
            assert!(poll!(follower.as_mut()).is_pending());
            time::advance(Duration::from_millis(9999)).await;
            assert!(!leader.is_finished());
            time::advance(Duration::from_millis(1)).await;
            wait_until(|| leader.is_finished()).await;
            assert_eq!(start.elapsed(), Duration::from_secs(10));
            assert_error(
                leader.await.unwrap(),
                &AppError::Network(DEADLINE_ERROR.into()),
            );
            assert_error(follower.await, &AppError::Network(DEADLINE_ERROR.into()));
            release.send(()).unwrap();
            lock.await.unwrap().unwrap();
            wait_until(|| service.db_worker.available().0 == 1).await;
            assert_eq!(counts.started.load(Ordering::SeqCst), usize::from(write));
            assert!(cache::read_cache(&service.database, &hash, "lrclib")
                .unwrap()
                .is_none());
            assert_eq!(service.dedup.len(), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn decode_panic_unwinds_leader_and_releases_followers_and_permits() {
        let (service, mut requests, counts) = controlled_service();
        let input = metadata("panic decode");
        let leader = spawn_lookup(&service, "panic decode");
        let request = requests.recv().await.unwrap();
        let mut follower = pin!(service.resolve(&input));
        assert!(poll!(follower.as_mut()).is_pending());
        assert!(request
            .reply
            .send(Reply::Decode(Box::new(|| panic!("decoder failed"))))
            .is_ok());
        let error = leader.await.unwrap_err();
        assert_eq!(
            error.into_panic().downcast_ref::<&str>(),
            Some(&"decoder failed")
        );
        assert_error(
            follower.await,
            &AppError::Provider("lyrics resolution panicked".into()),
        );
        assert_eq!(counts.started.load(Ordering::SeqCst), 1);
        assert_eq!(service.decoder.available(), (2, 8));
        assert_eq!(service.slots[0].available_permits(), 2);
        assert_eq!(service.dedup.len(), 0);
    }
}
