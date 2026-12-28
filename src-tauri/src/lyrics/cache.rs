//! SQLite cache for lyrics results and provider cooldown state.
//!
//! Phase 2A: cache layer backed by the existing `Db` connection.
//! No separate database connection or persistence mechanism is introduced.

use chrono::Utc;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::lyrics::models::UnifiedLyrics;

/// Cache entry read from `lyrics_cache`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedLyrics {
    pub fingerprint_hash: String,
    pub provider: String,
    pub sync_level: String,
    pub match_confidence: Option<String>,
    pub matching_method: Option<String>,
    pub plain_lyrics: Option<String>,
    pub synced_json: String,
    pub fetched_at: i64,
    pub ttl_seconds: Option<i64>,
    pub negative: bool,
}

/// Provider cooldown state read from `lyrics_provider_cooldown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCooldown {
    pub provider: String,
    pub blocked_until: i64,
    pub reason: String,
    pub retry_after: Option<i64>,
}

pub(super) type ResolveResult = AppResult<Option<UnifiedLyrics>>;
pub(super) type SharedResult = Arc<ResolveResult>;

pub(super) struct DedupEntry {
    result: watch::Sender<Option<SharedResult>>,
}

impl DedupEntry {
    pub(super) async fn result(&self) -> AppResult<SharedResult> {
        let mut receiver = self.result.subscribe();
        receiver
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|result| result.as_ref().cloned())
            .ok_or_else(|| AppError::Provider("lyrics lookup ended without a result".into()))
    }
}

#[derive(Default)]
pub(super) struct DedupMap {
    entries: Mutex<HashMap<String, Arc<DedupEntry>>>,
}

pub(super) enum Admission<'a> {
    Leader(DedupGuard<'a>),
    Follower(Arc<DedupEntry>),
}

impl DedupMap {
    pub(super) fn join_or_start(&self, key: &str) -> Admission<'_> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = entries.get(key) {
            return Admission::Follower(Arc::clone(entry));
        }

        let key = key.to_owned();
        let entry = Arc::new(DedupEntry {
            result: watch::Sender::new(None),
        });
        entries.insert(key.clone(), Arc::clone(&entry));
        Admission::Leader(DedupGuard {
            map: self,
            registration: Some((key, entry)),
            commit: None,
        })
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

pub(super) struct DedupGuard<'a> {
    map: &'a DedupMap,
    registration: Option<(String, Arc<DedupEntry>)>,
    commit: Option<Arc<CommitState>>,
}

impl DedupGuard<'_> {
    pub(super) fn issue_ticket(
        &mut self,
        deadline: Instant,
        entries: LiveEntries,
    ) -> AppResult<CommitTicket> {
        let Some((hash, _)) = &self.registration else {
            return Err(AppError::Database(
                "lyrics generation already closed".into(),
            ));
        };
        if self.commit.is_some() {
            return Err(AppError::Database(
                "lyrics commit ticket already issued".into(),
            ));
        }
        let state = Arc::new(CommitState(Mutex::new(CommitPhase::Pending)));
        self.commit = Some(state.clone());
        Ok(CommitTicket {
            state,
            deadline,
            hash: hash.clone(),
            entries,
        })
    }

    pub(super) fn finish(mut self, result: SharedResult) {
        self.complete(result);
    }

    fn complete(&mut self, result: SharedResult) {
        let Some((key, entry)) = self.registration.take() else {
            return;
        };
        // Revoke before replacement admission. Cleanup never takes the SQLite lock.
        if let Some(state) = self.commit.take() {
            state.revoke();
        }
        let mut entries = self
            .map
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if entries
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &entry))
        {
            entries.remove(&key);
        }
        // Publish before another leader can register, including when no receiver has subscribed.
        entry.result.send_replace(Some(result));
    }
}

impl Drop for DedupGuard<'_> {
    fn drop(&mut self) {
        if self.registration.is_none() {
            return;
        }
        let error = if std::thread::panicking() {
            AppError::Provider("lyrics resolution panicked".into())
        } else {
            AppError::Network("lyrics lookup cancelled".into())
        };
        self.complete(Arc::new(Err(error)));
    }
}

/// Default TTL for successful cache entries: 7 days.
pub(crate) const DEFAULT_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;

/// Default TTL for negative cache entries: 1 hour.
const NEGATIVE_TTL_SECONDS: i64 = 60 * 60;

/// Default cooldown backoff for network errors/timeouts: 10 minutes.
pub(crate) const NETWORK_COOLDOWN_SECONDS: i64 = 10 * 60;

/// Minimum cooldown for rate-limited (429) responses: 5 minutes.
pub(crate) const RATE_LIMIT_MIN_COOLDOWN_SECONDS: i64 = 5 * 60;

impl CachedLyrics {
    /// Returns `true` if the entry has expired based on its TTL.
    pub fn is_expired(&self, now: i64) -> bool {
        let ttl = self.ttl_seconds.unwrap_or(DEFAULT_TTL_SECONDS);
        now >= self.fetched_at + ttl
    }
}

impl ProviderCooldown {
    /// Returns `true` if the provider is still blocked.
    pub fn is_blocked(&self, now: i64) -> bool {
        now < self.blocked_until
    }
}

/// Read a cached lyrics entry for a fingerprint+provider.
pub fn read_cache(
    db: &Db,
    fingerprint_hash: &str,
    provider: &str,
) -> AppResult<Option<CachedLyrics>> {
    db.with(|conn| {
        let row: Option<CachedLyrics> = conn
            .query_row(
                "SELECT fingerprint_hash, provider, sync_level, match_confidence,
                        matching_method, plain_lyrics, synced_json, fetched_at,
                        ttl_seconds, negative
                 FROM lyrics_cache
                 WHERE fingerprint_hash = ?1 AND provider = ?2",
                [fingerprint_hash, provider],
                |r| {
                    Ok(CachedLyrics {
                        fingerprint_hash: r.get(0)?,
                        provider: r.get(1)?,
                        sync_level: r.get(2)?,
                        match_confidence: r.get(3)?,
                        matching_method: r.get(4)?,
                        plain_lyrics: r.get(5)?,
                        synced_json: r.get(6)?,
                        fetched_at: r.get(7)?,
                        ttl_seconds: r.get(8)?,
                        negative: r.get::<_, i32>(9)? != 0,
                    })
                },
            )
            .optional()?;
        Ok(row)
    })
}

#[derive(Debug, PartialEq, Eq)]
enum CommitPhase {
    Pending,
    Claimed,
    Authorized,
    Revoked,
}

// The worker already holds SQLite. Release this lock before COMMIT or map cleanup.
struct CommitState(Mutex<CommitPhase>);

impl CommitState {
    fn lock(&self) -> std::sync::MutexGuard<'_, CommitPhase> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn claim(&self) -> bool {
        let mut phase = self.lock();
        if *phase != CommitPhase::Pending {
            return false;
        }
        *phase = CommitPhase::Claimed;
        true
    }

    fn revoke(&self) {
        let mut phase = self.lock();
        if matches!(*phase, CommitPhase::Pending | CommitPhase::Claimed) {
            *phase = CommitPhase::Revoked;
        }
    }

    fn authorize(&self, deadline: Instant) -> AppResult<()> {
        let mut phase = self.lock();
        if *phase != CommitPhase::Claimed {
            return Err(AppError::Network("lyrics lookup cancelled".into()));
        }
        // Authorization linearizes at this clock sample. Revocation uses the same
        // lock, so it either wins before the sample or sees an irrevocable decision.
        if Instant::now() >= deadline {
            *phase = CommitPhase::Revoked;
            return Err(AppError::Network(super::service::DEADLINE_ERROR.into()));
        }
        *phase = CommitPhase::Authorized;
        Ok(())
    }
}

// Only validated live hits and confirmed misses (None) enter the transaction.
type LiveEntries = Vec<(&'static str, Option<UnifiedLyrics>)>;

pub(super) struct CommitTicket {
    state: Arc<CommitState>,
    deadline: Instant,
    hash: String,
    entries: LiveEntries,
}

impl CommitTicket {
    pub(super) fn commit(self, db: &Db) -> AppResult<LiveEntries> {
        let now = Utc::now().timestamp();
        let mut mutations = Vec::with_capacity(self.entries.len());
        for (provider, hit) in &self.entries {
            super::work::checkpoint()?;
            let mutation = match hit {
                Some(lyrics) => CacheMutation::positive(lyrics, lyrics.ttl_seconds)?,
                None => CacheMutation::Negative,
            };
            mutations.push((*provider, mutation));
        }
        let batch = CacheBatch::new(&self.hash, &mutations)?;
        // SQLite stays locked through the decision and COMMIT. Never consult the dedup map here.
        transaction(
            db,
            |tx| batch.apply(tx, now),
            || {
                #[cfg(test)]
                super::work::commit_hook(|hooks| &hooks.before_claim);
                if Instant::now() >= self.deadline {
                    self.state.revoke();
                    return Err(AppError::Network(super::service::DEADLINE_ERROR.into()));
                }
                if !self.state.claim() {
                    return Err(AppError::Network("lyrics lookup cancelled".into()));
                }
                #[cfg(test)]
                super::work::commit_hook(|hooks| &hooks.after_claim);
                self.state.authorize(self.deadline)
            },
        )?;
        Ok(self.entries)
    }
}

fn write(
    db: &Db,
    statement: impl FnOnce(&rusqlite::Transaction<'_>) -> AppResult<()>,
) -> AppResult<()> {
    transaction(db, statement, super::work::checkpoint)
}

fn transaction(
    db: &Db,
    statement: impl FnOnce(&rusqlite::Transaction<'_>) -> AppResult<()>,
    authorize: impl FnOnce() -> AppResult<()>,
) -> AppResult<()> {
    db.with(|conn| {
        super::work::checkpoint()?;
        let tx = conn.transaction()?;
        statement(&tx)?;
        authorize()?;
        #[cfg(test)]
        super::work::commit_hook(|hooks| &hooks.after_authorization);
        tx.commit()?;
        Ok(())
    })
}

enum CacheMutation<'a> {
    Positive {
        lyrics: &'a UnifiedLyrics,
        synced_json: String,
        ttl_seconds: Option<i64>,
    },
    Negative,
}

impl<'a> CacheMutation<'a> {
    fn positive(lyrics: &'a UnifiedLyrics, ttl_seconds: Option<i64>) -> AppResult<Self> {
        let synced_json = serde_json::to_string(lyrics)
            .map_err(|e| AppError::Provider(format!("serialization failed: {e}")))?;
        Ok(Self::Positive {
            lyrics,
            synced_json,
            ttl_seconds,
        })
    }
}

struct CacheBatch<'a> {
    fingerprint_hash: &'a str,
    mutations: &'a [(&'a str, CacheMutation<'a>)],
}

impl<'a> CacheBatch<'a> {
    fn new(
        fingerprint_hash: &'a str,
        mutations: &'a [(&'a str, CacheMutation<'a>)],
    ) -> AppResult<Self> {
        for (i, (provider, _)) in mutations.iter().enumerate() {
            if mutations[..i].iter().any(|(id, _)| id == provider) {
                return Err(AppError::Database(format!(
                    "duplicate lyrics provider: {provider}"
                )));
            }
        }
        Ok(Self {
            fingerprint_hash,
            mutations,
        })
    }

    fn apply(&self, tx: &rusqlite::Transaction<'_>, now: i64) -> AppResult<()> {
        for (provider, mutation) in self.mutations {
            let changed = match mutation {
                CacheMutation::Positive {
                    lyrics,
                    synced_json,
                    ttl_seconds,
                } => upsert_positive(
                    tx,
                    self.fingerprint_hash,
                    provider,
                    lyrics,
                    synced_json,
                    *ttl_seconds,
                    now,
                )?,
                CacheMutation::Negative => {
                    upsert_negative(tx, self.fingerprint_hash, provider, now)?
                }
            };
            if changed != 1 {
                return Err(AppError::Database(format!(
                    "expected one lyrics row for {provider}"
                )));
            }
        }
        Ok(())
    }
}

fn upsert_positive(
    conn: &rusqlite::Connection,
    fingerprint_hash: &str,
    provider: &str,
    lyrics: &UnifiedLyrics,
    synced_json: &str,
    ttl_seconds: Option<i64>,
    now: i64,
) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO lyrics_cache
            (fingerprint_hash, provider, sync_level, match_confidence,
             matching_method, plain_lyrics, synced_json, fetched_at,
             ttl_seconds, negative, lookup_attempted, last_attempt_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, 0, ?8)
         ON CONFLICT(fingerprint_hash, provider) DO UPDATE SET
            sync_level = excluded.sync_level,
            match_confidence = excluded.match_confidence,
            matching_method = excluded.matching_method,
            plain_lyrics = excluded.plain_lyrics,
            synced_json = excluded.synced_json,
            fetched_at = excluded.fetched_at,
            ttl_seconds = excluded.ttl_seconds,
            negative = 0,
            last_attempt_at = excluded.last_attempt_at",
        rusqlite::params![
            fingerprint_hash,
            provider,
            format!("{:?}", lyrics.sync_level),
            format!("{:?}", lyrics.match_confidence),
            lyrics.matching_method,
            lyrics.plain.as_deref(),
            synced_json,
            now,
            ttl_seconds,
        ],
    )
}

fn upsert_negative(
    conn: &rusqlite::Connection,
    fingerprint_hash: &str,
    provider: &str,
    now: i64,
) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO lyrics_cache
            (fingerprint_hash, provider, sync_level, match_confidence,
             matching_method, plain_lyrics, synced_json, fetched_at,
             ttl_seconds, negative, lookup_attempted, last_attempt_at)
         VALUES (?1, ?2, 'none', NULL, NULL, NULL, '', ?3, ?4, 1, 0, ?3)
         ON CONFLICT(fingerprint_hash, provider) DO UPDATE SET
            sync_level = 'none',
            match_confidence = NULL,
            matching_method = NULL,
            plain_lyrics = NULL,
            synced_json = '',
            fetched_at = excluded.fetched_at,
            ttl_seconds = excluded.ttl_seconds,
            negative = 1,
            last_attempt_at = excluded.last_attempt_at",
        rusqlite::params![fingerprint_hash, provider, now, NEGATIVE_TTL_SECONDS],
    )
}

/// Write (or upsert) a positive cache entry.
pub fn write_cache(
    db: &Db,
    fingerprint_hash: &str,
    provider: &str,
    lyrics: &UnifiedLyrics,
    ttl_seconds: Option<i64>,
) -> AppResult<()> {
    let now = Utc::now().timestamp();
    let mutations = [(provider, CacheMutation::positive(lyrics, ttl_seconds)?)];
    let batch = CacheBatch::new(fingerprint_hash, &mutations)?;
    write(db, |conn| batch.apply(conn, now))
}

/// Write a negative cache entry (provider reports not found).
pub fn write_negative_cache(db: &Db, fingerprint_hash: &str, provider: &str) -> AppResult<()> {
    let now = Utc::now().timestamp();
    let mutations = [(provider, CacheMutation::Negative)];
    let batch = CacheBatch::new(fingerprint_hash, &mutations)?;
    write(db, |conn| batch.apply(conn, now))
}

/// Read provider cooldown state.
pub fn read_cooldown(db: &Db, provider: &str) -> AppResult<Option<ProviderCooldown>> {
    Ok(cooldown_snapshot(db, provider)?.row)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CooldownSnapshot {
    pub generation: u64,
    pub row: Option<ProviderCooldown>,
}

fn generation<'a>(db: &'a Db, provider: &str) -> Option<&'a std::sync::atomic::AtomicU64> {
    match provider {
        "lrc_red" => Some(&db.lyrics_cooldown_generations[0]),
        "lrcmux" => Some(&db.lyrics_cooldown_generations[1]),
        _ => None,
    }
}

pub(super) fn cooldown_snapshot(db: &Db, provider: &str) -> AppResult<CooldownSnapshot> {
    db.with(|conn| {
        let row: Option<ProviderCooldown> = conn
            .query_row(
                "SELECT provider, blocked_until, reason, retry_after
                 FROM lyrics_provider_cooldown
                 WHERE provider = ?1",
                [provider],
                |r| {
                    Ok(ProviderCooldown {
                        provider: r.get(0)?,
                        blocked_until: r.get(1)?,
                        reason: r.get(2)?,
                        retry_after: r.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(CooldownSnapshot {
            row,
            generation: generation(db, provider)
                .map_or(0, |g| g.load(std::sync::atomic::Ordering::Relaxed)),
        })
    })
}

// Only helper mutations on this shared connection participate. Keep comparison,
// SQL and publication under the same connection lock, including no-op clears.
fn mutate_cooldown(
    db: &Db,
    provider: &str,
    expected: Option<u64>,
    commit: impl FnOnce(&mut rusqlite::Connection) -> AppResult<()>,
) -> AppResult<u64> {
    use std::sync::atomic::Ordering::Relaxed;
    db.with(|conn| {
        let counter = generation(db, provider);
        let current = counter.map_or(0, |g| g.load(Relaxed));
        if expected.is_some_and(|version| version != current) {
            return Err(AppError::Database(
                "cooldown row unchanged or replaced: generation changed".into(),
            ));
        }
        let next = current
            .checked_add(1)
            .ok_or_else(|| AppError::Database("cooldown generation exhausted".into()))?;
        db.lyrics_cooldown_changes.send_replace(());
        commit(conn)?;
        if let Some(counter) = counter {
            counter.store(next, Relaxed);
        }
        Ok(next)
    })
}

/// Set (or upsert) provider cooldown state.
pub fn write_cooldown(
    db: &Db,
    provider: &str,
    blocked_until: i64,
    reason: &str,
    retry_after: Option<i64>,
) -> AppResult<()> {
    mutate_cooldown(db, provider, None, |conn| {
        let changed = conn.execute(
            "INSERT INTO lyrics_provider_cooldown (provider, blocked_until, reason, retry_after)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(provider) DO UPDATE SET
                blocked_until = excluded.blocked_until,
                reason = excluded.reason,
                retry_after = excluded.retry_after",
            rusqlite::params![provider, blocked_until, reason, retry_after],
        )?;
        if changed != 1 && generation(db, provider).is_some() {
            return Err(AppError::Database("cooldown publication ignored".into()));
        }
        Ok(())
    })
    .map(|_| ())
}

/// Only the owner of this particular health decision can authorize its transaction.
pub(super) fn persist_cooldown(
    db: &Db,
    row: &ProviderCooldown,
    expected: &CooldownSnapshot,
    authorize: impl FnOnce() -> AppResult<()>,
) -> Result<u64, String> {
    mutate_cooldown(db, &row.provider, Some(expected.generation), |conn| {
        super::work::checkpoint()?;
        let tx = conn.transaction()?;
        let changed = if let Some(previous) = &expected.row {
            tx.execute(
                "UPDATE lyrics_provider_cooldown SET blocked_until = ?2, reason = ?3, retry_after = ?4
                 WHERE provider = ?1 AND blocked_until IS ?5 AND reason IS ?6 AND retry_after IS ?7",
                rusqlite::params![row.provider, row.blocked_until, row.reason, row.retry_after,
                    previous.blocked_until, previous.reason, previous.retry_after],
            )?
        } else {
            tx.execute(
                "INSERT INTO lyrics_provider_cooldown (provider, blocked_until, reason, retry_after)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT(provider) DO NOTHING",
                rusqlite::params![row.provider, row.blocked_until, row.reason, row.retry_after],
            )?
        };
        if changed != 1 {
            return Err(AppError::Database(
                "cooldown row unchanged or replaced".into(),
            ));
        }
        #[cfg(test)]
        super::work::commit_hook(|hooks| &hooks.before_claim);
        authorize()?;
        #[cfg(test)]
        super::work::commit_hook(|hooks| &hooks.after_authorization);
        tx.commit()?;
        Ok(())
    })
    .map_err(|error| {
        format!(
            "lyrics {} cooldown persistence failed: {error}",
            row.provider
        )
    })
}

/// Clear a provider cooldown (e.g. after successful fetch).
pub fn clear_cooldown(db: &Db, provider: &str) -> AppResult<()> {
    mutate_cooldown(db, provider, None, |conn| {
        super::work::checkpoint()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM lyrics_provider_cooldown WHERE provider = ?1",
            [provider],
        )?;
        super::work::checkpoint()?;
        #[cfg(test)]
        super::work::commit_hook(|hooks| &hooks.after_authorization);
        tx.commit()?;
        Ok(())
    })
    .map(|_| ())
}

/// Update lookup_attempted and last_attempt_at for a cache entry.
pub fn record_attempt(db: &Db, fingerprint_hash: &str, provider: &str) -> AppResult<()> {
    let now = Utc::now().timestamp();

    db.with(|conn| {
        conn.execute(
            "UPDATE lyrics_cache
             SET lookup_attempted = lookup_attempted + 1,
                 last_attempt_at = ?1
             WHERE fingerprint_hash = ?2 AND provider = ?3",
            rusqlite::params![now, fingerprint_hash, provider],
        )?;
        Ok(())
    })
}

/// Increment lookup_attempted on a negative cache entry.
pub fn record_negative_attempt(db: &Db, fingerprint_hash: &str, provider: &str) -> AppResult<()> {
    record_attempt(db, fingerprint_hash, provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::matching::fingerprint_hash;
    use crate::lyrics::models::{LyricLine, MatchConfidence, SyncLevel, TrackFingerprint};

    fn test_db() -> Db {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn).unwrap();
        Db::new(conn)
    }

    #[tokio::test(start_paused = true)]
    async fn interrupted_database_job_rolls_back_before_commit() {
        use crate::lyrics::work::Pool;
        use futures_util::poll;
        use tokio::time::{self, Duration, Instant};

        for expire in [true, false] {
            let db = test_db();
            write_cooldown(&db, "lrclib", 2000, "limited", None).unwrap();
            let worker_db = db.clone();
            let pool = Pool::new(1);
            let deadline = Instant::now() + Duration::from_secs(10);
            let (started, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let mut work = Box::pin(pool.run(deadline, move || {
                write(&worker_db, |conn| {
                    assert_eq!(conn.execute("DELETE FROM lyrics_provider_cooldown", [])?, 1);
                    started.send(()).unwrap();
                    wait.recv().unwrap();
                    Ok(())
                })
            }));
            assert!(poll!(work.as_mut()).is_pending());
            ready.await.unwrap();
            if expire {
                time::advance(Duration::from_secs(10)).await;
                // The worker must enforce the deadline even before the async owner polls again.
            } else {
                drop(work);
            }
            release.send(()).unwrap();
            assert_eq!(
                read_cooldown(&db, "lrclib").unwrap().unwrap().blocked_until,
                2000
            );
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

    fn test_lyrics() -> UnifiedLyrics {
        UnifiedLyrics {
            fingerprint: test_fingerprint(),
            provider: "lrclib".to_string(),
            provider_track_id: Some("123".to_string()),
            sync_level: SyncLevel::Line,
            match_confidence: MatchConfidence::TitleArtistDuration,
            matching_method: "title_artist_album_duration".to_string(),
            plain: Some("Never gonna give you up".to_string()),
            lines: vec![LyricLine {
                id: "line_0".to_string(),
                text: "Never gonna give you up".to_string(),
                start_ms: 0,
                end_ms: Some(5000),
                words: vec![],
            }],
            instrumental: false,
            language: Some("en".to_string()),
            attribution: Some("LRCLIB".to_string()),
            fetched_at: 0,
            ttl_seconds: Some(DEFAULT_TTL_SECONDS),
        }
    }

    #[test]
    fn cache_insert_and_retrieval() {
        let db = test_db();
        let fingerprint = test_fingerprint();
        let fingerprint_hash = fingerprint_hash(&fingerprint);
        let lyrics = test_lyrics();

        write_cache(
            &db,
            &fingerprint_hash,
            "lrclib",
            &lyrics,
            Some(DEFAULT_TTL_SECONDS),
        )
        .unwrap();

        let cached = read_cache(&db, &fingerprint_hash, "lrclib").unwrap();
        assert!(cached.is_some());
        let cached = cached.unwrap();
        assert_eq!(cached.provider, "lrclib");
        assert_eq!(cached.negative, false);
        assert_eq!(cached.sync_level, "Line");
    }

    fn attempts(db: &Db, hash: &str) -> (i64, i64) {
        db.with(|conn| {
            Ok(conn.query_row(
                "SELECT lookup_attempted, last_attempt_at FROM lyrics_cache
                 WHERE fingerprint_hash = ?1 AND provider = 'lrclib'",
                [hash],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap()
    }

    #[test]
    fn mixed_batch_round_trips_metadata_and_ttl_boundaries() {
        use crate::lyrics::models::{LyricSyllable, LyricWord};

        let db = test_db();
        let mut lyrics = test_lyrics();
        let hash = fingerprint_hash(&lyrics.fingerprint);
        lyrics.provider = "timed".into();
        lyrics.sync_level = SyncLevel::Syllable;
        lyrics.ttl_seconds = None;
        lyrics.lines[0].words.push(LyricWord {
            id: "w".into(),
            text: "Never".into(),
            start_ms: 0,
            end_ms: 500,
            syllables: vec![LyricSyllable {
                id: "s".into(),
                text: "Nev".into(),
                start_ms: 0,
                end_ms: 250,
            }],
        });
        let mutations = [
            (
                "timed",
                CacheMutation::positive(&lyrics, Some(DEFAULT_TTL_SECONDS)).unwrap(),
            ),
            ("lrclib", CacheMutation::Negative),
        ];
        let batch = CacheBatch::new(&hash, &mutations).unwrap();
        write(&db, |conn| batch.apply(conn, 1000)).unwrap();
        let hit = read_cache(&db, &hash, "timed").unwrap().unwrap();
        let miss = read_cache(&db, &hash, "lrclib").unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<UnifiedLyrics>(&hit.synced_json).unwrap(),
            lyrics
        );
        assert!(!hit.negative && miss.negative);
        for (row, ttl) in [(hit, 604800), (miss, 3600)] {
            assert_eq!(row.ttl_seconds, Some(ttl));
            assert_eq!(row.fetched_at, 1000);
            assert!(!row.is_expired(1000 + ttl - 1));
            assert!(row.is_expired(1000 + ttl));
        }
        assert_eq!(attempts(&db, &hash), (0, 1000));
    }

    #[test]
    fn positive_negative_replacements_preserve_attempts_and_replace_payload() {
        let db = test_db();
        let mut lyrics = test_lyrics();
        let hash = fingerprint_hash(&lyrics.fingerprint);
        write_cache(&db, &hash, "lrclib", &lyrics, None).unwrap();
        record_attempt(&db, &hash, "lrclib").unwrap();
        let mutations = [("lrclib", CacheMutation::Negative)];
        let batch = CacheBatch::new(&hash, &mutations).unwrap();
        write(&db, |conn| batch.apply(conn, 1234)).unwrap();
        let miss = read_cache(&db, &hash, "lrclib").unwrap().unwrap();
        assert!(miss.negative);
        assert_eq!(miss.sync_level, "none");
        assert_eq!(miss.match_confidence, None);
        assert_eq!(miss.matching_method, None);
        assert_eq!(miss.plain_lyrics, None);
        assert_eq!(miss.synced_json, "");
        assert_eq!(miss.ttl_seconds, Some(3600));
        assert_eq!(miss.fetched_at, 1234);
        assert_eq!(attempts(&db, &hash), (1, 1234));

        lyrics.plain = Some("replacement".into());
        write_cache(&db, &hash, "lrclib", &lyrics, Some(7200)).unwrap();
        let hit = read_cache(&db, &hash, "lrclib").unwrap().unwrap();
        assert!(!hit.negative);
        assert_eq!(hit.sync_level, "Line");
        assert_eq!(hit.match_confidence.as_deref(), Some("TitleArtistDuration"));
        assert_eq!(hit.matching_method.as_ref(), Some(&lyrics.matching_method));
        assert_eq!(hit.plain_lyrics, lyrics.plain);
        assert_eq!(hit.ttl_seconds, Some(7200));
        assert_eq!(attempts(&db, &hash), (1, hit.fetched_at));
        assert_eq!(
            serde_json::from_str::<UnifiedLyrics>(&hit.synced_json).unwrap(),
            lyrics
        );
    }

    #[test]
    fn batch_rejects_duplicate_providers() {
        let lyrics = test_lyrics();
        let mutations = [
            ("lrclib", CacheMutation::positive(&lyrics, None).unwrap()),
            ("lrclib", CacheMutation::Negative),
        ];
        assert!(matches!(
            CacheBatch::new("hash", &mutations),
            Err(AppError::Database(_))
        ));

        let db = test_db();
        let map = DedupMap::default();
        let mut leader = admit_leader(&map);
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let ticket = leader
            .issue_ticket(deadline, vec![("lrclib", Some(lyrics)), ("lrclib", None)])
            .unwrap();
        let state = ticket.state.clone();
        assert!(
            matches!(ticket.commit(&db), Err(AppError::Database(message))
            if message == "duplicate lyrics provider: lrclib")
        );
        assert_eq!(*state.lock(), CommitPhase::Pending);
        assert!(cache_rows(&db).is_empty());
    }

    fn cache_rows(db: &Db) -> Vec<Vec<rusqlite::types::Value>> {
        db.with(|conn| {
            assert!(conn.is_autocommit());
            let mut query =
                conn.prepare("SELECT * FROM lyrics_cache ORDER BY fingerprint_hash, provider")?;
            let columns = query.column_count();
            let rows = query.query_map([], |row| {
                (0..columns)
                    .map(|i| row.get(i))
                    .collect::<rusqlite::Result<Vec<_>>>()
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap()
    }

    #[test]
    fn first_middle_and_final_failures_roll_back_every_row() {
        let mut lyrics = test_lyrics();
        let hash = fingerprint_hash(&lyrics.fingerprint);
        lyrics.provider = "lrc_red".into();
        let mutations = [
            ("lrclib", CacheMutation::Negative),
            ("lrc_red", CacheMutation::positive(&lyrics, None).unwrap()),
            ("lrcmux", CacheMutation::Negative),
        ];
        let batch = CacheBatch::new(&hash, &mutations).unwrap();
        for (index, (provider, _)) in mutations.iter().enumerate() {
            let db = test_db();
            write_cache(&db, &hash, "lrclib", &test_lyrics(), None).unwrap();
            record_attempt(&db, &hash, "lrclib").unwrap();
            let before = cache_rows(&db);
            // Fire only after the preceding mutations are visible inside this transaction.
            db.with(|conn| {
                conn.execute_batch(&format!(
                    "CREATE TEMP TRIGGER fail_write BEFORE INSERT ON lyrics_cache
                     WHEN NEW.provider = '{provider}'
                       AND (SELECT count(*) FROM lyrics_cache WHERE fetched_at = 42) = {index}
                     BEGIN SELECT RAISE(ABORT, 'forced write failure'); END;"
                ))?;
                Ok(())
            })
            .unwrap();
            let error = write(&db, |conn| batch.apply(conn, 42)).unwrap_err();
            assert!(
                matches!(error, AppError::Database(message) if message == "forced write failure")
            );
            assert_eq!(cache_rows(&db), before, "failure at {provider}");
        }
    }

    #[test]
    fn ignored_mutation_rolls_back_the_batch() {
        let db = test_db();
        db.with(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER skip_write BEFORE INSERT ON lyrics_cache
                 WHEN NEW.provider = 'second' BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            Ok(())
        })
        .unwrap();
        let mutations = [
            ("first", CacheMutation::Negative),
            ("second", CacheMutation::Negative),
        ];
        let batch = CacheBatch::new("hash", &mutations).unwrap();
        let error = write(&db, |tx| batch.apply(tx, 42)).unwrap_err();
        assert_eq!(error.message(), "expected one lyrics row for second");
        assert!(cache_rows(&db).is_empty());
    }

    #[test]
    fn cache_ttl_expiration() {
        let lyrics = CachedLyrics {
            fingerprint_hash: "hash".to_string(),
            provider: "lrclib".to_string(),
            sync_level: "Line".to_string(),
            match_confidence: None,
            matching_method: None,
            plain_lyrics: None,
            synced_json: "{}".to_string(),
            fetched_at: 1000,
            ttl_seconds: Some(1),
            negative: false,
        };

        assert!(!lyrics.is_expired(1000));
        assert!(lyrics.is_expired(1001));
    }

    #[test]
    fn negative_cache_insert_and_retrieval() {
        let db = test_db();
        let fingerprint = test_fingerprint();
        let fingerprint_hash = fingerprint_hash(&fingerprint);

        write_negative_cache(&db, &fingerprint_hash, "lrclib").unwrap();

        let cached = read_cache(&db, &fingerprint_hash, "lrclib").unwrap();
        assert!(cached.is_some());
        let cached = cached.unwrap();
        assert_eq!(cached.negative, true);
        assert_eq!(cached.sync_level, "none");
    }

    #[test]
    fn negative_cache_ttl_expiration() {
        let lyrics = CachedLyrics {
            fingerprint_hash: "hash".to_string(),
            provider: "lrclib".to_string(),
            sync_level: "none".to_string(),
            match_confidence: None,
            matching_method: None,
            plain_lyrics: None,
            synced_json: "".to_string(),
            fetched_at: 1000,
            ttl_seconds: Some(NEGATIVE_TTL_SECONDS),
            negative: true,
        };

        assert!(!lyrics.is_expired(1000));
        assert!(lyrics.is_expired(1000 + NEGATIVE_TTL_SECONDS + 1));
    }

    #[test]
    fn cooldown_persistence_f2_absent_clear_and_zero_row_conflicts_never_authorize() {
        let db = test_db();
        let id = "lrc_red";
        let snapshot = || cooldown_snapshot(&db, id).unwrap();
        let row = ProviderCooldown {
            provider: id.into(),
            blocked_until: 7600,
            reason: "network_error".into(),
            retry_after: None,
        };
        let reject = |expected: &CooldownSnapshot| {
            let before = snapshot();
            let error = persist_cooldown(&db, &row, expected, || {
                panic!("stale SQL reached authorization")
            })
            .unwrap_err();
            assert!(error.contains("cooldown row unchanged or replaced"));
            assert_eq!(snapshot(), before);
        };
        let absent = snapshot();
        clear_cooldown(&db, id).unwrap();
        reject(&absent);
        let empty = snapshot();
        write_cooldown(&db, id, 10600, "network_error", None).unwrap();
        let present = snapshot();
        // Bypass helper generations deliberately to exercise both SQL predicates.
        db.with(|conn| {
            conn.execute("UPDATE lyrics_provider_cooldown SET reason='different'", [])?;
            Ok(())
        })
        .unwrap();
        reject(&present);
        reject(&CooldownSnapshot {
            generation: present.generation,
            ..empty
        });
        db.with(|conn| {
            conn.execute("DELETE FROM lyrics_provider_cooldown", [])?;
            Ok(())
        })
        .unwrap();
        reject(&present);
    }

    #[test]
    fn cooldown_persistence_generation_exhaustion_fails_before_sql_or_authorization() {
        use std::sync::atomic::Ordering::Relaxed;

        let db = test_db();
        let peer = db.clone();
        let id = "lrc_red";
        generation(&db, id).unwrap().store(u64::MAX - 1, Relaxed);
        write_cooldown(&peer, id, 10600, "network_error", None).unwrap();
        let last = cooldown_snapshot(&db, id).unwrap();
        assert_eq!(last.generation, u64::MAX);
        let changes = db.lyrics_cooldown_changes.subscribe();
        let mut row = last.row.clone().unwrap();
        row.blocked_until = 7600;
        let error =
            persist_cooldown(&peer, &row, &last, || panic!("unexpected grant")).unwrap_err();
        assert!(error.contains("generation exhausted"));
        assert!(clear_cooldown(&db, id)
            .unwrap_err()
            .message()
            .contains("generation exhausted"));
        assert!(write_cooldown(&peer, id, 7600, "timeout", None)
            .unwrap_err()
            .message()
            .contains("generation exhausted"));
        assert!(!changes.has_changed().unwrap());
        write_cooldown(&peer, "lrcmux", 7600, "timeout", None).unwrap();
        assert_eq!(cooldown_snapshot(&db, "lrcmux").unwrap().generation, 1);
        assert_eq!(cooldown_snapshot(&db, id).unwrap(), last);
    }

    #[test]
    fn cooldown_persistence_f2_failed_helpers_preserve_generation() {
        let db = test_db();
        let id = "lrc_red";
        write_cooldown(&db, id, 10600, "network_error", None).unwrap();
        let before = cooldown_snapshot(&db, id).unwrap();
        db.with(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_delete BEFORE DELETE ON lyrics_provider_cooldown
                BEGIN SELECT RAISE(ABORT,'clear rejected'); END;
                CREATE TRIGGER fail_update BEFORE UPDATE ON lyrics_provider_cooldown
                BEGIN SELECT RAISE(ABORT,'update rejected'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        assert!(clear_cooldown(&db, id).is_err());
        assert!(write_cooldown(&db, id, 7600, "network_error", None).is_err());
        db.with(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER ignore_insert BEFORE INSERT ON lyrics_provider_cooldown
                BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            Ok(())
        })
        .unwrap();
        assert!(write_cooldown(&db, id, 7600, "network_error", None).is_err());
        assert_eq!(cooldown_snapshot(&db, id).unwrap(), before);
    }

    #[test]
    fn cooldown_persistence_sql_failure_identifies_provider_and_cause() {
        let db = test_db();
        db.with(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_write BEFORE INSERT ON lyrics_provider_cooldown
                BEGIN SELECT RAISE(ABORT, 'injected SQL failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        let row = ProviderCooldown {
            provider: "lrc_red".into(),
            blocked_until: 123,
            reason: "network_error".into(),
            retry_after: None,
        };
        let diagnostic = persist_cooldown(&db, &row, &CooldownSnapshot::default(), || {
            panic!("failed SQL reached authorization")
        })
        .unwrap_err();
        assert!(diagnostic.contains("lrc_red cooldown persistence failed"));
        assert!(diagnostic.contains("injected SQL failure"));
        assert!(read_cooldown(&db, "lrc_red").unwrap().is_none());
    }

    #[test]
    fn cooldown_insert_and_retrieval() {
        let db = test_db();
        let now = 1000;
        let blocked_until = now + 600;

        write_cooldown(&db, "lrclib", blocked_until, "rate_limited", Some(600)).unwrap();

        let cooldown = read_cooldown(&db, "lrclib").unwrap();
        assert!(cooldown.is_some());
        let cooldown = cooldown.unwrap();
        assert_eq!(cooldown.provider, "lrclib");
        assert_eq!(cooldown.blocked_until, blocked_until);
        assert_eq!(cooldown.reason, "rate_limited");
        assert!(cooldown.is_blocked(now));
        assert!(!cooldown.is_blocked(blocked_until + 1));
    }

    #[test]
    fn cooldown_clear() {
        let db = test_db();

        write_cooldown(&db, "lrclib", 2000, "rate_limited", Some(1000)).unwrap();
        assert!(read_cooldown(&db, "lrclib").unwrap().is_some());

        clear_cooldown(&db, "lrclib").unwrap();
        assert!(read_cooldown(&db, "lrclib").unwrap().is_none());
    }

    fn admit_leader(map: &DedupMap) -> DedupGuard<'_> {
        let Admission::Leader(guard) = map.join_or_start("track") else {
            panic!("expected a new generation");
        };
        guard
    }

    fn admit_follower(map: &DedupMap) -> Arc<DedupEntry> {
        let Admission::Follower(entry) = map.join_or_start("track") else {
            panic!("expected to join an active generation");
        };
        entry
    }

    async fn terminal_result(entry: &DedupEntry) -> SharedResult {
        tokio::time::timeout(tokio::time::Duration::from_secs(1), entry.result())
            .await
            .expect("generation did not publish")
            .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_cancellation_and_final_authorization_have_exactly_one_winner() {
        let db = test_db();
        let map = DedupMap::default();
        let mut leader = admit_leader(&map);
        let follower = admit_follower(&map);
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let ticket = leader
            .issue_ticket(deadline, vec![("lrclib", None)])
            .unwrap();
        let state = ticket.state.clone();
        let pool = crate::lyrics::work::Pool::new(1);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let worker_barrier = barrier.clone();
        let (started, ready) = tokio::sync::oneshot::channel();
        *pool.commit_hooks.after_claim.lock().unwrap() = Some(Box::new(move || {
            started.send(()).unwrap();
            worker_barrier.wait();
        }));
        let worker_db = db.clone();
        let mut job = std::pin::pin!(pool.run(deadline, move || ticket.commit(&worker_db)));
        assert!(futures_util::poll!(job.as_mut()).is_pending());
        ready.await.unwrap();
        barrier.wait();
        drop(leader);

        let result = job.await.unwrap();
        let row = read_cache(&db, "track", "lrclib").unwrap();
        match *state.lock() {
            CommitPhase::Authorized => {
                assert_eq!(result.unwrap(), vec![("lrclib", None)]);
                assert!(row.unwrap().negative);
            }
            CommitPhase::Revoked => {
                assert!(
                    matches!(result, Err(AppError::Network(message)) if message == "lyrics lookup cancelled")
                );
                assert!(row.is_none());
            }
            ref phase => panic!("undecided ticket: {phase:?}"),
        }
        assert!(!state.claim());
        assert!(state.authorize(deadline).is_err());
        assert_eq!(map.len(), 0);
        assert!(matches!(terminal_result(&follower).await.as_ref(),
            Err(AppError::Network(message)) if message == "lyrics lookup cancelled"));
        assert_eq!(pool.observed(), (1, 0));
    }

    #[test]
    fn generation_issues_and_claims_only_one_ticket() {
        let db = test_db();
        let map = DedupMap::default();
        let mut leader = admit_leader(&map);
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let ticket = leader
            .issue_ticket(deadline, vec![("lrclib", None)])
            .unwrap();
        let state = ticket.state.clone();
        assert!(leader
            .issue_ticket(deadline, vec![("lrclib", None)])
            .is_err());
        assert_eq!(ticket.commit(&db).unwrap(), vec![("lrclib", None)]);
        assert!(
            read_cache(&db, "track", "lrclib")
                .unwrap()
                .unwrap()
                .negative
        );
        assert!(!state.claim());
        assert!(leader
            .issue_ticket(deadline, vec![("lrclib", None)])
            .is_err());
        leader.finish(Arc::new(Ok(None)));
        assert_eq!(*state.lock(), CommitPhase::Authorized);
    }

    #[test]
    fn revoked_ticket_cannot_overwrite_replacement_or_clear_cooldown() {
        let db = test_db();
        let map = DedupMap::default();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let mut old = admit_leader(&map);
        let stale = old
            .issue_ticket(deadline, vec![("lrclib", None), ("lrcmux", None)])
            .unwrap();
        drop(old);
        assert_eq!(*stale.state.lock(), CommitPhase::Revoked);

        let mut current = admit_leader(&map);
        let lyrics = test_lyrics();
        let ticket = current
            .issue_ticket(deadline, vec![("lrclib", Some(lyrics.clone()))])
            .unwrap();
        assert_eq!(ticket.commit(&db).unwrap(), vec![("lrclib", Some(lyrics))]);
        write_cooldown(&db, "lrclib", 2000, "new", None).unwrap();
        let changes = db.lyrics_cooldown_changes.subscribe();
        let before = cache_rows(&db);
        assert!(matches!(stale.commit(&db), Err(AppError::Network(_))));
        assert_eq!(cache_rows(&db), before);
        assert!(!changes.has_changed().unwrap());
        assert_eq!(
            read_cooldown(&db, "lrclib").unwrap().unwrap().blocked_until,
            2000
        );
        assert_eq!(map.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn ticket_expires_before_claim_or_between_claim_and_clock_check_without_owner_poll() {
        use crate::lyrics::work::Pool;
        use futures_util::poll;
        use tokio::time::{self, Duration};

        for after_claim in [false, true] {
            let db = test_db();
            let map = DedupMap::default();
            let mut leader = admit_leader(&map);
            let deadline = Instant::now() + Duration::from_secs(10);
            let ticket = leader
                .issue_ticket(
                    deadline,
                    vec![("lrclib", Some(test_lyrics())), ("lrcmux", None)],
                )
                .unwrap();
            let state = ticket.state.clone();
            let pool = Pool::new(1);
            let hook = if after_claim {
                &pool.commit_hooks.after_claim
            } else {
                &pool.commit_hooks.before_claim
            };
            let (started, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            *hook.lock().unwrap() = Some(Box::new(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
            }));
            let worker_db = db.clone();
            let (finished, done) = tokio::sync::oneshot::channel();
            // Give the pool a longer budget so only the ticket can reject the transaction.
            let mut job = std::pin::pin!(pool.run(deadline + Duration::from_secs(10), move || {
                let result = ticket.commit(&worker_db);
                finished.send(()).unwrap();
                result
            }));
            assert!(poll!(job.as_mut()).is_pending());
            ready.await.unwrap();
            assert_eq!(
                *state.lock(),
                if after_claim {
                    CommitPhase::Claimed
                } else {
                    CommitPhase::Pending
                }
            );
            time::advance(Duration::from_secs(10)).await;
            assert_eq!(Instant::now(), deadline);
            release.send(()).unwrap();
            done.await.unwrap();
            assert!(cache_rows(&db).is_empty());
            assert_eq!(*state.lock(), CommitPhase::Revoked);
            assert!(!state.claim());
            let error = job.await.unwrap().unwrap_err();
            assert_eq!(error.message(), crate::lyrics::service::DEADLINE_ERROR);
        }
    }

    #[tokio::test]
    async fn leader_unwind_revokes_pending_ticket_before_replacement() {
        let map = Arc::new(DedupMap::default());
        let (send, receive) = tokio::sync::oneshot::channel();
        let other = map.clone();
        let task = tokio::spawn(async move {
            let mut leader = admit_leader(&other);
            let follower = admit_follower(&other);
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            let ticket = leader
                .issue_ticket(deadline, vec![("lrclib", None)])
                .unwrap();
            assert!(send.send((ticket, follower)).is_ok());
            panic!("abandoned generation");
        });
        let (ticket, follower) = receive.await.unwrap();
        assert!(task.await.unwrap_err().is_panic());
        assert_eq!(map.len(), 0);
        assert_eq!(*ticket.state.lock(), CommitPhase::Revoked);
        assert!(matches!(terminal_result(&follower).await.as_ref(),
            Err(AppError::Provider(message)) if message == "lyrics resolution panicked"));
        let db = test_db();
        assert!(ticket.commit(&db).is_err());
        assert!(cache_rows(&db).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn dedup_retains_completion_before_subscription() {
        let map = DedupMap::default();
        let leader = admit_leader(&map);
        let follower = admit_follower(&map);
        assert_eq!(follower.result.receiver_count(), 0);

        let expected = Arc::new(Ok(None));
        leader.finish(Arc::clone(&expected));
        assert_eq!(map.len(), 0);
        assert!(Arc::ptr_eq(&terminal_result(&follower).await, &expected));
    }

    #[tokio::test(start_paused = true)]
    async fn dedup_stale_guard_keeps_replacement_registered() {
        let map = DedupMap::default();
        let old_leader = admit_leader(&map);
        let old_follower = admit_follower(&map);

        // Simulate a stale guard so the generation-identity check is exercised directly.
        map.entries.lock().unwrap().remove("track");
        let new_leader = admit_leader(&map);
        let new_follower = admit_follower(&map);

        let old_result = Arc::new(Err(AppError::Provider("old generation".into())));
        old_leader.finish(Arc::clone(&old_result));
        assert!(Arc::ptr_eq(
            &terminal_result(&old_follower).await,
            &old_result
        ));
        assert_eq!(map.len(), 1);
        assert!(Arc::ptr_eq(&admit_follower(&map), &new_follower));
        assert!(new_follower.result.borrow().is_none());

        let new_result = Arc::new(Ok(None));
        new_leader.finish(Arc::clone(&new_result));
        assert!(Arc::ptr_eq(
            &terminal_result(&new_follower).await,
            &new_result
        ));
        assert_eq!(map.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn dedup_cancellation_recovers_poisoned_map() {
        let map = Arc::new(DedupMap::default());
        let leader = admit_leader(&map);
        let follower = admit_follower(&map);
        let poison = Arc::clone(&map);
        let task = tokio::spawn(async move {
            let _lock = poison.entries.lock().unwrap();
            panic!("poison dedup map for cleanup test");
        });
        assert!(task.await.unwrap_err().is_panic());
        assert!(map.entries.is_poisoned());

        drop(leader);
        assert!(matches!(
            terminal_result(&follower).await.as_ref(),
            Err(AppError::Network(message)) if message == "lyrics lookup cancelled"
        ));
        assert_eq!(map.len(), 0);
        admit_leader(&map).finish(Arc::new(Ok(None)));
        assert_eq!(map.len(), 0);
    }

    #[test]
    fn is_expired_boundary() {
        let lyrics = CachedLyrics {
            fingerprint_hash: "hash".to_string(),
            provider: "lrclib".to_string(),
            sync_level: "Line".to_string(),
            match_confidence: None,
            matching_method: None,
            plain_lyrics: None,
            synced_json: "{}".to_string(),
            fetched_at: 1000,
            ttl_seconds: Some(500),
            negative: false,
        };

        assert!(lyrics.is_expired(1500));
        assert!(!lyrics.is_expired(1499));

        let no_ttl = CachedLyrics {
            ttl_seconds: None,
            ..lyrics.clone()
        };
        assert!(no_ttl.is_expired(1000 + DEFAULT_TTL_SECONDS));
        assert!(!no_ttl.is_expired(1000 + DEFAULT_TTL_SECONDS - 1));
    }
}
