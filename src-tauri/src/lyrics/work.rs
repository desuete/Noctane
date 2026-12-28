//! Per-service limits for blocking lyrics work. Only the async caller owns publication.
use futures_util::{future::BoxFuture, stream, StreamExt};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio::task::{self, AbortHandle, JoinHandle};
use tokio::time::{self, Instant};

use super::provider::{FailureKind, ProviderFailure};
use crate::error::{AppError, AppResult};

pub(super) const MAX_PENDING: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Idle,
    Adapter,
    ProviderAdmission,
    DecoderQueue,
    DecoderExecution,
    DatabaseQueue,
    DatabaseExecution,
    CandidateValidationQueue,
    CandidateValidation,
}

#[derive(Clone, Default)]
pub(super) struct PhaseTracker(Arc<Mutex<Phase>>);

impl PhaseTracker {
    fn lock(&self) -> std::sync::MutexGuard<'_, Phase> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn snapshot(&self) -> Phase {
        *self.lock()
    }

    pub(super) fn enter(&self, phase: Phase) -> Phase {
        std::mem::replace(&mut *self.lock(), phase)
    }
}

pub(super) enum JobKind {
    Decode,
    Database,
    Validate,
}

// timeout_at can poll a ready value at the cutoff. Check both sides of the poll.
pub(super) async fn before<F: Future>(deadline: Instant, future: F) -> Option<F::Output> {
    tokio::pin!(future);
    let checked = std::future::poll_fn(|cx| {
        if Instant::now() >= deadline {
            return std::task::Poll::Ready(None);
        }
        future
            .as_mut()
            .poll(cx)
            .map(|result| (Instant::now() < deadline).then_some(result))
    });
    time::timeout_at(deadline, checked).await.ok().flatten()
}

pub(super) struct Pool {
    limit: usize,
    active: Arc<Semaphore>,
    pending: Semaphore,
    supervisor: OnceLock<Supervisor>,
    #[cfg(test)]
    pub(super) commit_hooks: CommitHooks,
    #[cfg(test)]
    pub(super) validation_started: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[cfg(test)]
type CommitHook = Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>>;

#[cfg(test)]
#[derive(Clone, Default)]
pub(super) struct CommitHooks {
    pub(super) before_claim: CommitHook,
    pub(super) after_claim: CommitHook,
    pub(super) after_authorization: CommitHook,
}

#[cfg(test)]
pub(super) fn commit_hook(select: impl FnOnce(&CommitHooks) -> &CommitHook) {
    let hook = JOB.try_with(|job| select(&job.commit_hooks).lock().unwrap().take());
    if let Ok(Some(hook)) = hook {
        hook();
    }
}

// Each registered join owns one active permit until the worker has physically exited.
// The channel and the in-flight futures together therefore never exceed the pool limit.
struct Supervisor {
    jobs: mpsc::Sender<BoxFuture<'static, ()>>,
    task: JoinHandle<()>,
    observed: Arc<Observed>,
}

#[derive(Default)]
struct Observed {
    panics: AtomicUsize,
    #[cfg(test)]
    joined: AtomicUsize,
}

impl Supervisor {
    fn new(limit: usize) -> Self {
        let (jobs, mut receiver) = mpsc::channel::<BoxFuture<'static, ()>>(limit);
        let task = task::spawn(async move {
            stream::poll_fn(|cx| receiver.poll_recv(cx))
                .for_each_concurrent(limit, |join| join)
                .await;
        });
        Self {
            jobs,
            task,
            observed: Arc::default(),
        }
    }
}

struct Job {
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    tracker: PhaseTracker,
    #[cfg(test)]
    commit_hooks: CommitHooks,
}

impl Job {
    fn check(&self) -> Result<(), ProviderFailure> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(cancelled_failure());
        }
        if Instant::now() >= self.deadline {
            return Err(worker_timeout());
        }
        Ok(())
    }

    fn enter(&self, phase: Phase) -> Result<(), ProviderFailure> {
        let mut current = self.tracker.lock();
        self.check()?;
        *current = phase;
        Ok(())
    }
}

tokio::task_local! {
    static JOB: Job;
    static DECODER: (Arc<Pool>, Instant, PhaseTracker);
}

// Abort queued Tokio jobs. A running closure owns its permit through return or unwind.
struct CancelOnDrop {
    cancelled: Arc<AtomicBool>,
    tracker: PhaseTracker,
    handle: AbortHandle,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        // Revoke this job's unique token under the same lock as its phase transitions.
        {
            let _phase = self.tracker.lock();
            self.cancelled.store(true, Ordering::Release);
        }
        self.handle.abort();
    }
}

pub(super) fn stopped() -> bool {
    JOB.try_with(|job| job.check().is_err()).unwrap_or(false)
}

pub(super) fn validating_cached_candidate() {
    let _ = JOB.with(|job| job.enter(Phase::CandidateValidation));
}

pub(super) fn checkpoint() -> AppResult<()> {
    if stopped() {
        return Err(AppError::Network("lyrics work cancelled or expired".into()));
    }
    Ok(())
}

// A provider budget includes local decode waits. Timeout alone is not evidence
// of an upstream timeout and must not be used to penalize the provider.
pub(super) fn timeout() -> ProviderFailure {
    ProviderFailure::new(FailureKind::Timeout, timeout_error())
}

fn timeout_error() -> AppError {
    AppError::Network(format!(
        "lyrics request exceeded provider timeout of {}s",
        super::service::DEFAULT_PROVIDER_TIMEOUT_SECS
    ))
}

// Only this module can construct evidence of a worker deadline expiring.
pub(super) struct WorkerTimeout(());

fn worker_timeout() -> ProviderFailure {
    ProviderFailure::from_worker_timeout(WorkerTimeout(()), timeout_error())
}

fn cancelled_failure() -> ProviderFailure {
    ProviderFailure::new(
        FailureKind::Cancelled,
        AppError::Network("lyrics lookup cancelled".into()),
    )
}

pub(super) fn busy() -> ProviderFailure {
    ProviderFailure::new(
        FailureKind::Unclassified,
        AppError::Provider("lyrics work queue is full".into()),
    )
}

impl Pool {
    #[cfg(test)]
    pub(super) fn available(&self) -> (usize, usize) {
        (
            self.active.available_permits(),
            self.pending.available_permits(),
        )
    }

    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            active: Arc::new(Semaphore::new(limit)),
            pending: Semaphore::new(MAX_PENDING),
            supervisor: OnceLock::new(),
            #[cfg(test)]
            commit_hooks: CommitHooks::default(),
            #[cfg(test)]
            validation_started: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn observed(&self) -> (usize, usize) {
        self.supervisor.get().map_or((0, 0), |s| {
            (
                s.observed.joined.load(Ordering::Acquire),
                s.observed.panics.load(Ordering::Acquire),
            )
        })
    }

    // Closing the final sender also initiates draining on ordinary service drop.
    pub(super) async fn shutdown(self) -> usize {
        let Some(supervisor) = self.supervisor.into_inner() else {
            return 0;
        };
        drop(supervisor.jobs);
        supervisor
            .task
            .await
            .expect("lyrics supervisor stopped unexpectedly");
        supervisor.observed.panics.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) async fn run<T: Send + 'static>(
        &self,
        deadline: Instant,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, ProviderFailure> {
        self.run_tracked(deadline, &PhaseTracker::default(), JobKind::Decode, job)
            .await
    }

    pub(super) async fn run_tracked<T: Send + 'static>(
        &self,
        deadline: Instant,
        tracker: &PhaseTracker,
        kind: JobKind,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, ProviderFailure> {
        let (queued, executing) = match kind {
            JobKind::Decode => (Phase::DecoderQueue, Phase::DecoderExecution),
            JobKind::Database => (Phase::DatabaseQueue, Phase::DatabaseExecution),
            JobKind::Validate => (Phase::CandidateValidationQueue, Phase::CandidateValidation),
        };
        let parent = tracker.enter(queued);
        let permit = match self.active.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let _waiting = self.pending.try_acquire().map_err(|_| busy())?;
                before(deadline, self.active.clone().acquire_owned())
                    .await
                    .ok_or_else(worker_timeout)?
                    .expect("worker pool stays open")
            }
        };
        if Instant::now() >= deadline {
            return Err(worker_timeout());
        }
        // Lazy initialization keeps service construction independent of a Tokio runtime.
        let supervisor = self.supervisor.get_or_init(|| Supervisor::new(self.limit));
        let registration = supervisor.jobs.try_reserve().map_err(|_| busy())?;
        let observed = supervisor.observed.clone();
        let (send, receive) = oneshot::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let state = Job {
            deadline,
            cancelled: cancelled.clone(),
            tracker: tracker.clone(),
            #[cfg(test)]
            commit_hooks: self.commit_hooks.clone(),
        };
        let permit = Arc::new(permit);
        let worker_permit = permit.clone();
        #[cfg(test)]
        let validation_hook = match kind {
            JobKind::Validate => self.validation_started.lock().unwrap().take(),
            _ => None,
        };
        let handle = task::spawn_blocking(move || {
            let _permit = worker_permit;
            JOB.sync_scope(state, || {
                JOB.with(|state| state.enter(executing))?;
                #[cfg(test)]
                if let Some(hook) = validation_hook {
                    hook();
                }
                let result = job();
                JOB.with(|state| state.enter(parent))?;
                Ok(result)
            })
        });
        let _cancel = CancelOnDrop {
            cancelled,
            tracker: tracker.clone(),
            handle: handle.abort_handle(),
        };
        registration.send(Box::pin(async move {
            let result = handle.await;
            if matches!(&result, Err(error) if error.is_panic()) {
                observed.panics.fetch_add(1, Ordering::Release);
            }
            #[cfg(test)]
            observed.joined.fetch_add(1, Ordering::Release);
            drop(permit);
            let _ = send.send(result);
        }));
        match before(deadline, receive).await {
            Some(Ok(Ok(result))) => result,
            Some(Ok(Err(error))) if error.is_panic() => {
                std::panic::resume_unwind(error.into_panic())
            }
            Some(Ok(Err(_))) | Some(Err(_)) => Err(cancelled_failure()),
            None => Err(worker_timeout()),
        }
    }

    pub(super) async fn scope<F: Future>(
        self: &Arc<Self>,
        deadline: Instant,
        tracker: &PhaseTracker,
        future: F,
    ) -> F::Output {
        DECODER
            .scope((self.clone(), deadline, tracker.clone()), future)
            .await
    }
}

// The scope follows each provider future through fallback without changing the public trait.
pub(super) async fn decode<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, ProviderFailure> + Send + 'static,
) -> Result<T, ProviderFailure> {
    match DECODER.try_with(Clone::clone) {
        Ok((pool, deadline, tracker)) => {
            pool.run_tracked(deadline, &tracker, JobKind::Decode, job)
                .await?
        }
        // Standalone adapter calls retain their original contract outside a service.
        Err(_) => job(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::provider::TimeoutProvenance;
    use futures_util::poll;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;
    use tokio::sync::oneshot;

    #[test]
    fn cancelled_grant_passes_to_next_waiter_before_blocking_execution() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (started, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let busy = task::spawn_blocking(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
            });
            ready.await.unwrap();
            let pool = Pool::new(1);
            let held = pool.active.acquire().await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut first = Box::pin(pool.run(deadline, || panic!("cancelled job submitted")));
            let tracker = PhaseTracker::default();
            let probe = tracker.clone();
            let mut next = Box::pin(pool.run_tracked(
                deadline,
                &tracker,
                JobKind::Decode,
                move || probe.snapshot(),
            ));
            assert!(poll!(first.as_mut()).is_pending());
            assert!(poll!(next.as_mut()).is_pending());
            assert_eq!(pool.available(), (0, MAX_PENDING - 2));
            drop(held);
            // Cancel after the semaphore grants the permit, before the waiter polls again.
            drop(first);
            assert!(poll!(next.as_mut()).is_pending());
            assert_eq!(pool.available(), (0, MAX_PENDING));
            assert_eq!(tracker.snapshot(), Phase::DecoderQueue);
            assert_eq!(pool.observed(), (0, 0));
            release.send(()).unwrap();
            busy.await.unwrap();
            assert_eq!(next.await.unwrap(), Phase::DecoderExecution);
            assert_eq!(tracker.snapshot(), Phase::Idle);
            assert_eq!(pool.observed(), (1, 0));
            assert_eq!(pool.available(), (1, MAX_PENDING));
        });
    }

    #[test]
    fn blocking_queue_skips_cancelled_work_before_deadline() {
        check_blocking_queue(false);
    }

    #[test]
    fn blocking_queue_skips_expired_work_without_owner_poll() {
        check_blocking_queue(true);
    }

    fn check_blocking_queue(expire: bool) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (started, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let busy = task::spawn_blocking(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
            });
            ready.await.unwrap();
            let pool = Pool::new(1);
            let calls = Arc::new(AtomicUsize::new(0));
            let probe = calls.clone();
            let deadline = Instant::now() + Duration::from_secs(60);
            let tracker = PhaseTracker::default();
            let mut job =
                Box::pin(
                    pool.run_tracked(deadline, &tracker, JobKind::Decode, move || {
                        probe.fetch_add(1, Ordering::SeqCst);
                    }),
                );
            assert!(poll!(job.as_mut()).is_pending());
            assert_eq!(pool.available(), (0, MAX_PENDING));
            assert_eq!(tracker.snapshot(), Phase::DecoderQueue);
            let expired = if expire {
                time::advance(Duration::from_secs(60)).await;
                Some(job)
            } else {
                drop(job);
                None
            };
            // Do not poll the owner until the supervisor has joined the queued job.
            release.send(()).unwrap();
            busy.await.unwrap();
            let fence = pool.active.acquire().await.unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert_eq!(pool.observed(), (1, 0));
            assert_eq!(tracker.snapshot(), Phase::DecoderQueue);
            if let Some(job) = expired {
                let failure = job.await.unwrap_err();
                assert_eq!(failure.kind, FailureKind::Timeout);
                assert_eq!(
                    failure.timeout_provenance(),
                    Some(&TimeoutProvenance::LocalWorker)
                );
            } else {
                assert!(Instant::now() + Duration::from_secs(30) < deadline);
            }
            drop(fence);
            assert_eq!(pool.available(), (1, MAX_PENDING));
        });
    }

    #[tokio::test(start_paused = true)]
    async fn worker_timeout_is_local_but_forwarded_timeout_stays_unknown() {
        let pool = Arc::new(Pool::new(1));
        let tracker = PhaseTracker::default();
        let deadline = Instant::now() + Duration::from_secs(1);
        let held = pool.active.acquire().await.unwrap();
        let mut queued = Box::pin(pool.run_tracked(deadline, &tracker, JobKind::Database, || ()));
        assert!(poll!(queued.as_mut()).is_pending());
        time::advance(Duration::from_secs(1)).await;
        let failure = queued.await.unwrap_err();
        assert_eq!(tracker.snapshot(), Phase::DatabaseQueue);
        assert_eq!(
            failure.timeout_provenance(),
            Some(&TimeoutProvenance::LocalWorker)
        );
        drop(held);
        let expired = pool
            .run(deadline, || panic!("expired job ran"))
            .await
            .unwrap_err();
        assert_eq!(expired.timeout_provenance(), failure.timeout_provenance());
        assert_eq!(pool.available(), (1, MAX_PENDING));

        let forwarded = pool
            .scope(
                Instant::now() + Duration::from_secs(3),
                &tracker,
                decode::<()>(|| Err(timeout())),
            )
            .await
            .unwrap_err();
        assert_eq!(
            forwarded.timeout_provenance(),
            Some(&TimeoutProvenance::Unknown)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn phase_tracks_permit_wait_physical_execution_and_parent_restoration() {
        let pool = Pool::new(1);
        let deadline = Instant::now() + Duration::from_secs(10);
        for (kind, queue, execution, parent) in [
            (
                JobKind::Decode,
                Phase::DecoderQueue,
                Phase::DecoderExecution,
                Phase::Adapter,
            ),
            (
                JobKind::Database,
                Phase::DatabaseQueue,
                Phase::DatabaseExecution,
                Phase::ProviderAdmission,
            ),
            (
                JobKind::Validate,
                Phase::CandidateValidationQueue,
                Phase::CandidateValidation,
                Phase::Adapter,
            ),
        ] {
            let tracker = PhaseTracker::default();
            tracker.enter(parent);
            let probe = tracker.clone();
            let held = pool.active.acquire().await.unwrap();
            let (started, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let mut job = Box::pin(pool.run_tracked(deadline, &tracker, kind, move || {
                started.send(probe.snapshot()).unwrap();
                wait.recv().unwrap();
            }));
            assert!(poll!(job.as_mut()).is_pending());
            assert_eq!(tracker.snapshot(), queue);
            drop(held);
            assert!(poll!(job.as_mut()).is_pending());
            assert_eq!(ready.await.unwrap(), execution);
            assert_eq!(tracker.snapshot(), execution);
            release.send(()).unwrap();
            job.await.unwrap();
            assert_eq!(tracker.snapshot(), parent);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_worker_cannot_change_reused_tracker_even_on_late_panic() {
        let pool = Pool::new(1);
        let deadline = Instant::now() + Duration::from_secs(10);
        for panic in [false, true] {
            let tracker = PhaseTracker::default();
            let (started, ready) = oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let mut old =
                Box::pin(
                    pool.run_tracked(deadline, &tracker, JobKind::Decode, move || {
                        started.send(()).unwrap();
                        wait.recv().unwrap();
                        validating_cached_candidate();
                        if panic {
                            panic!("late worker");
                        }
                    }),
                );
            assert!(poll!(old.as_mut()).is_pending());
            ready.await.unwrap();
            drop(old);
            assert_eq!(tracker.snapshot(), Phase::DecoderExecution);
            tracker.enter(Phase::ProviderAdmission);
            let database = Pool::new(1);
            let held = database.active.acquire().await.unwrap();
            let mut new =
                Box::pin(database.run_tracked(deadline, &tracker, JobKind::Database, || ()));
            assert!(poll!(new.as_mut()).is_pending());
            assert_eq!(tracker.snapshot(), Phase::DatabaseQueue);
            release.send(()).unwrap();
            // Leave the replacement unpolled until the previous worker has physically exited.
            let _fence = pool.active.acquire().await.unwrap();
            assert_eq!(tracker.snapshot(), Phase::DatabaseQueue);
            assert_eq!(pool.observed().1, usize::from(panic));
            drop(held);
            new.await.unwrap();
            assert_eq!(tracker.snapshot(), Phase::ProviderAdmission);
        }
        assert_eq!(pool.shutdown().await, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn database_work_is_serial_and_waiters_are_bounded_and_cancellable() {
        let pool = Pool::new(1);
        let deadline = Instant::now() + Duration::from_secs(10);
        let (started, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let mut running = Box::pin(pool.run(deadline, move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
        }));
        assert!(poll!(running.as_mut()).is_pending());
        ready.await.unwrap();
        let mut pending = Vec::new();
        for _ in 0..MAX_PENDING {
            let mut queued = Box::pin(pool.run(deadline, || panic!("cancelled job started")));
            assert!(poll!(queued.as_mut()).is_pending());
            pending.push(queued);
        }
        assert_eq!(pool.available(), (0, 0));
        assert_eq!(
            pool.run(deadline, || ()).await.unwrap_err().kind,
            FailureKind::Unclassified
        );
        drop(pending);
        drop(running);
        assert_eq!(pool.available(), (0, MAX_PENDING));
        release.send(()).unwrap();
        let result = pool
            .run(deadline, || {
                Err::<(), _>(AppError::Database("sentinel".into()))
            })
            .await
            .unwrap();
        assert!(matches!(result, Err(AppError::Database(s)) if s == "sentinel"));
        assert_eq!(pool.available(), (1, MAX_PENDING));
    }
}
