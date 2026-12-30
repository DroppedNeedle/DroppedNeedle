//! Bounded blocking pools with per-root wedged-I/O isolation.
//!
//! At most `max_workers` active jobs of one pool run at once, and every job
//! rides `spawn_blocking`, so the async executor never stalls on disk or CPU
//! work. The library builds two: one for walks, watcher snapshots and tag
//! reads ([`IO_WORKERS`]), one for Chromaprint and release matching
//! ([`cpu_workers`]). Kept apart, identification cannot hold the permits a
//! scan waits on.
//!
//! Root-scoped filesystem operations ([`BlockingPool::start_root`],
//! [`BlockingPool::run_root_timeout`], [`BlockingPool::run_root_with_progress`])
//! track one slot per configured root path. The async [`RootHandle`] owns the
//! semaphore permit while the blocking thread owns only a [`ThreadGuard`]: if a
//! network mount hangs past its deadline or the caller is cancelled, the permit
//! is released immediately so healthy roots keep running, while the hung root
//! path stays fenced (at most 1 thread per path, [`DEFAULT_MAX_WEDGED_ROOTS`]
//! detached threads process-wide) until its OS syscall unwinds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use droppedneedle_kernel::jobs::CancellationToken;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

/// Jobs the IO pool runs at once: walks, watcher snapshots, tag reads.
pub const IO_WORKERS: usize = 4;

/// Maximum number of detached (wedged or cancelled-in-flight) root I/O OS
/// threads permitted process-wide per pool. Well below Tokio's 512 blocking
/// thread ceiling while tolerating multiple simultaneously hung shares.
pub const DEFAULT_MAX_WEDGED_ROOTS: usize = 16;

/// Jobs the CPU pool runs at once: one fewer than the cores, so a scan
/// and the request path keep one, and never fewer than one.
pub fn cpu_workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |cores| cores.get().saturating_sub(1))
        .max(1)
}

/// How a root-scoped I/O call handles an operation already in flight on the
/// same configured root path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootWait {
    /// Fail immediately with [`RootIoError::Busy`] when the root already has
    /// an active or unwinding operation.
    SkipIfBusy,
    /// Wait up to this duration (without holding a semaphore permit) for the
    /// in-flight operation on this root to finish or wedge.
    Until(Duration),
}

/// Why a root-scoped blocking pool call did not produce a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RootIoError {
    #[error("library root I/O timed out")]
    TimedOut,
    #[error("library root is already wedged")]
    AlreadyWedged,
    #[error("library root already has an operation in flight")]
    Busy,
    #[error("blocking pool has no free worker before deadline")]
    PoolBusy,
    #[error("too many wedged library root operations are in flight")]
    CapacityExhausted,
    #[error("library root I/O was cancelled")]
    Cancelled,
    #[error("library root I/O job panicked")]
    Panicked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootOpPhase {
    Running,
    Wedged,
    Cancelled,
}

#[derive(Debug)]
struct RootSlot {
    op_id: u64,
    phase: RootOpPhase,
    finished: Arc<Notify>,
}

#[derive(Debug)]
struct TrackerState {
    next_op_id: u64,
    slots: HashMap<PathBuf, RootSlot>,
    /// Number of slots currently in `Wedged` or `Cancelled` phase.
    detached_count: usize,
}

#[derive(Debug)]
struct RootTracker {
    max_detached: usize,
    state: Mutex<TrackerState>,
}

impl RootTracker {
    fn new(max_detached: usize) -> Self {
        Self {
            max_detached: max_detached.max(1),
            state: Mutex::new(TrackerState {
                next_op_id: 1,
                slots: HashMap::new(),
                detached_count: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TrackerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Upgrade a `Cancelled` slot whose OS thread has not unwound before a
    /// waiting caller's deadline into `Wedged`. Returns `true` if the slot
    /// is now `Wedged` (either freshly upgraded or already wedged).
    fn upgrade_cancelled_to_wedged(
        &self,
        root_key: &Path,
        op_id: u64,
        root_id: &str,
        op_name: &'static str,
    ) -> bool {
        let mut upgraded = false;
        let mut is_wedged = false;
        let mut finished = None;
        {
            let mut state = self.lock();
            if let Some(slot) = state.slots.get_mut(root_key)
                && slot.op_id == op_id
            {
                match slot.phase {
                    RootOpPhase::Cancelled => {
                        // Already counted in `detached_count` when it became `Cancelled`.
                        slot.phase = RootOpPhase::Wedged;
                        upgraded = true;
                        is_wedged = true;
                        finished = Some(Arc::clone(&slot.finished));
                    }
                    RootOpPhase::Wedged => {
                        is_wedged = true;
                    }
                    RootOpPhase::Running => {}
                }
            }
        }
        if let Some(finished) = finished {
            finished.notify_waiters();
        }
        if upgraded {
            tracing::warn!(
                root_id,
                op = op_name,
                "cancelled library root I/O did not return before deadline; isolating root until filesystem responds"
            );
        }
        is_wedged
    }
}

/// Lexically normalize a configured root path without touching the filesystem
/// so trailing slashes or redundant `.` components share one tracker slot.
fn normalize_root_key(path: &Path) -> PathBuf {
    path.components().collect()
}

enum StopSignal<'a> {
    Never,
    Token(&'a CancellationToken),
}

impl StopSignal<'_> {
    fn is_cancelled(&self) -> bool {
        match self {
            Self::Never => false,
            Self::Token(token) => token.is_cancelled(),
        }
    }

    async fn cancelled(&self) {
        match self {
            Self::Never => std::future::pending::<()>().await,
            Self::Token(token) => token.cancelled().await,
        }
    }
}

/// Bounded pool over `spawn_blocking`. Clone is cheap; all clones share one
/// semaphore and one per-root wedged tracker, so the bounds hold process-wide
/// per pool.
#[derive(Debug, Clone)]
pub struct BlockingPool {
    semaphore: Arc<Semaphore>,
    max_workers: usize,
    in_flight: Arc<AtomicUsize>,
    completed: Arc<AtomicUsize>,
    roots: Arc<RootTracker>,
}

impl BlockingPool {
    pub fn new(max_workers: usize) -> Self {
        let max_workers = max_workers.max(1);
        Self {
            semaphore: Arc::new(Semaphore::new(max_workers)),
            max_workers,
            in_flight: Arc::new(AtomicUsize::new(0)),
            completed: Arc::new(AtomicUsize::new(0)),
            roots: Arc::new(RootTracker::new(DEFAULT_MAX_WEDGED_ROOTS)),
        }
    }

    /// Override the global cap on detached (wedged or cancelled-in-flight)
    /// root operations for this pool.
    #[must_use]
    pub fn with_max_detached(mut self, max_detached: usize) -> Self {
        self.roots = Arc::new(RootTracker::new(max_detached));
        self
    }

    pub fn max_workers(&self) -> usize {
        self.max_workers
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    pub fn completed(&self) -> usize {
        self.completed.load(Ordering::Relaxed)
    }

    /// Number of root I/O operations currently detached from their callers
    /// while their OS threads unwind.
    pub fn detached_count(&self) -> usize {
        self.roots.lock().detached_count
    }

    /// True when `root_path` currently has a wedged operation in flight.
    /// Non-blocking: touches no filesystem.
    pub fn is_root_wedged(&self, root_path: &Path) -> bool {
        let key = normalize_root_key(root_path);
        self.roots
            .lock()
            .slots
            .get(&key)
            .is_some_and(|slot| slot.phase == RootOpPhase::Wedged)
    }

    /// Wait until no operation is tracked for `root_path`. Returns immediately
    /// when `root_path` is clear. Holds no semaphore permit while waiting.
    pub async fn wait_root_clear(&self, root_path: &Path) {
        let key = normalize_root_key(root_path);
        loop {
            let entry = {
                let state = self.roots.lock();
                state
                    .slots
                    .get(&key)
                    .map(|slot| (slot.op_id, Arc::clone(&slot.finished)))
            };
            let Some((op_id, finished)) = entry else {
                return;
            };
            let notified = finished.notified();
            tokio::pin!(notified);
            // Register as a waiter before re-checking under the mutex so a
            // concurrent `ThreadGuard::drop` cannot drop its wakeup.
            notified.as_mut().enable();
            let still_present = self
                .roots
                .lock()
                .slots
                .get(&key)
                .is_some_and(|slot| slot.op_id == op_id);
            if !still_present {
                continue;
            }
            notified.await;
        }
    }

    /// Run `job` on a blocking thread, waiting for a free permit first.
    /// The permit is held for the whole job, so at most `max_workers` jobs
    /// ever run concurrently. A job that panics comes back as an error
    /// the caller records, so one bad file never parks the worker.
    pub async fn run<F, R>(&self, job: F) -> Result<R, PoolError>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let _permit = self.semaphore.acquire().await.map_err(|error| {
            tracing::error!(%error, "blocking pool semaphore closed");
            PoolError
        })?;
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        let in_flight = Arc::clone(&self.in_flight);
        let joined = tokio::task::spawn_blocking(move || {
            let _guard = InFlightGuard(in_flight);
            job()
        })
        .await;
        self.completed.fetch_add(1, Ordering::Relaxed);
        joined.map_err(|error| {
            tracing::error!(%error, "blocking pool job panicked");
            PoolError
        })
    }

    /// Start one root-scoped blocking job and return its permit-owning
    /// [`RootHandle`]. Checks the per-root tracker before acquiring a
    /// semaphore permit so waiting on another operation never deadlocks
    /// single-worker pools.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_root<F, R>(
        &self,
        root_path: PathBuf,
        root_id: &str,
        op_name: &'static str,
        wait: RootWait,
        acquire_bound: Duration,
        cancel_flag: Option<Arc<AtomicBool>>,
        job: F,
    ) -> Result<RootHandle<R>, RootIoError>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.start_root_inner(
            root_path,
            root_id,
            op_name,
            wait,
            acquire_bound,
            StopSignal::Never,
            cancel_flag,
            job,
        )
        .await
    }

    /// Run one root-scoped blocking job bounded by `timeout`. Releases the
    /// worker permit immediately on timeout while fencing `root_path` until
    /// the blocking syscall returns.
    pub async fn run_root_timeout<F, R>(
        &self,
        root_path: PathBuf,
        root_id: &str,
        op_name: &'static str,
        wait: RootWait,
        timeout: Duration,
        job: F,
    ) -> Result<R, RootIoError>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let handle = self
            .start_root_inner(
                root_path,
                root_id,
                op_name,
                wait,
                timeout,
                StopSignal::Never,
                None,
                job,
            )
            .await?;
        handle.wait_timeout(timeout).await
    }

    /// Run one root-scoped blocking job that reports forward progress via an
    /// atomic counter. Completes regardless of total duration as long as the
    /// counter advances within each `stall_deadline` window; isolates the root
    /// and releases the permit immediately if progress stalls or `stop` fires.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_root_with_progress<F, R>(
        &self,
        root_path: PathBuf,
        root_id: &str,
        op_name: &'static str,
        wait: RootWait,
        stall_deadline: Duration,
        stop: &CancellationToken,
        job: F,
    ) -> Result<R, RootIoError>
    where
        F: FnOnce(Arc<AtomicBool>, Arc<AtomicU64>) -> R + Send + 'static,
        R: Send + 'static,
    {
        let pass_stop = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        let job_stop = Arc::clone(&pass_stop);
        let job_progress = Arc::clone(&progress);
        let handle = self
            .start_root_inner(
                root_path,
                root_id,
                op_name,
                wait,
                stall_deadline,
                StopSignal::Token(stop),
                Some(pass_stop),
                move || job(job_stop, job_progress),
            )
            .await?;
        handle
            .wait_with_progress(stall_deadline, progress, stop)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_root_inner<F, R>(
        &self,
        root_path: PathBuf,
        root_id: &str,
        op_name: &'static str,
        wait: RootWait,
        acquire_bound: Duration,
        stop: StopSignal<'_>,
        cancel_flag: Option<Arc<AtomicBool>>,
        job: F,
    ) -> Result<RootHandle<R>, RootIoError>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let root_key = normalize_root_key(&root_path);
        let now = tokio::time::Instant::now();
        let wait_deadline = match wait {
            RootWait::SkipIfBusy => None,
            RootWait::Until(limit) => Some(now + limit),
        };
        let acquire_deadline = now + acquire_bound;

        loop {
            if stop.is_cancelled() {
                return Err(RootIoError::Cancelled);
            }

            // Phase 1: check per-root state BEFORE taking any semaphore permit.
            let wait_target = {
                let state = self.roots.lock();
                match state.slots.get(&root_key) {
                    None => {
                        if state.detached_count >= self.roots.max_detached {
                            return Err(RootIoError::CapacityExhausted);
                        }
                        None
                    }
                    Some(slot) if slot.phase == RootOpPhase::Wedged => {
                        return Err(RootIoError::AlreadyWedged);
                    }
                    Some(slot) => match wait_deadline {
                        None => return Err(RootIoError::Busy),
                        Some(_) => Some((slot.op_id, slot.phase, Arc::clone(&slot.finished))),
                    },
                }
            };

            if let Some((op_id, phase_seen, finished)) = wait_target {
                let Some(deadline) = wait_deadline else {
                    return Err(RootIoError::Busy);
                };
                let notified = finished.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let still_same = self
                    .roots
                    .lock()
                    .slots
                    .get(&root_key)
                    .is_some_and(|slot| slot.op_id == op_id && slot.phase == phase_seen);
                if !still_same {
                    continue;
                }
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    if self
                        .roots
                        .upgrade_cancelled_to_wedged(&root_key, op_id, root_id, op_name)
                    {
                        return Err(RootIoError::TimedOut);
                    }
                    return Err(RootIoError::Busy);
                }
                let waited = tokio::select! {
                    biased;
                    () = stop.cancelled() => return Err(RootIoError::Cancelled),
                    waited = tokio::time::timeout(remaining, notified) => waited,
                };
                match waited {
                    Ok(()) => continue,
                    Err(_) => {
                        if self
                            .roots
                            .upgrade_cancelled_to_wedged(&root_key, op_id, root_id, op_name)
                        {
                            return Err(RootIoError::TimedOut);
                        }
                        return Err(RootIoError::Busy);
                    }
                }
            }

            // Phase 2: acquire a worker permit bounded by `acquire_deadline`.
            let acquire_remaining =
                acquire_deadline.saturating_duration_since(tokio::time::Instant::now());
            let permit = tokio::select! {
                biased;
                () = stop.cancelled() => return Err(RootIoError::Cancelled),
                acquired = tokio::time::timeout(
                    acquire_remaining,
                    Arc::clone(&self.semaphore).acquire_owned(),
                ) => match acquired {
                    Ok(Ok(permit)) => permit,
                    Ok(Err(error)) => {
                        tracing::error!(%error, "blocking pool semaphore closed");
                        return Err(RootIoError::PoolBusy);
                    }
                    Err(_) => return Err(RootIoError::PoolBusy),
                }
            };

            // Phase 3: re-check per-root slot and capacity under the lock.
            // If another caller raced into `root_key`, drop `permit` BEFORE
            // looping back to wait so we never hold a permit across `Notify`.
            let op_id = {
                let mut state = self.roots.lock();
                if state.slots.contains_key(&root_key) {
                    drop(state);
                    drop(permit);
                    continue;
                }
                if state.detached_count >= self.roots.max_detached {
                    drop(state);
                    drop(permit);
                    return Err(RootIoError::CapacityExhausted);
                }
                let op_id = state.next_op_id;
                state.next_op_id = state.next_op_id.wrapping_add(1);
                state.slots.insert(
                    root_key.clone(),
                    RootSlot {
                        op_id,
                        phase: RootOpPhase::Running,
                        finished: Arc::new(Notify::new()),
                    },
                );
                op_id
            };

            self.in_flight.fetch_add(1, Ordering::Relaxed);
            let thread_guard = ThreadGuard {
                roots: Arc::clone(&self.roots),
                in_flight: Arc::clone(&self.in_flight),
                completed: Arc::clone(&self.completed),
                root_key: root_key.clone(),
                root_id: root_id.to_owned(),
                op_name,
                op_id,
            };
            let caller = CallerGuard {
                roots: Arc::clone(&self.roots),
                root_key,
                root_id: root_id.to_owned(),
                op_name,
                op_id,
                cancel_flag,
                armed: true,
            };
            let join = tokio::task::spawn_blocking(move || {
                let _guard = thread_guard;
                job()
            });
            return Ok(RootHandle {
                join,
                _permit: permit,
                caller,
            });
        }
    }
}

/// Async handle to one running root-scoped blocking job.
///
/// Owns the [`OwnedSemaphorePermit`] on the async side so timing out,
/// explicitly detaching, or dropping the handle immediately returns the worker
/// permit to [`BlockingPool`] while [`ThreadGuard`] keeps the root path fenced
/// until its blocking syscall unwinds.
pub struct RootHandle<R> {
    join: tokio::task::JoinHandle<R>,
    // Drop `caller` before `_permit` so `RootOpPhase::Cancelled`, `cancel_flag`,
    // and `detached_count += 1` publish before releasing the worker permit.
    caller: CallerGuard,
    _permit: OwnedSemaphorePermit,
}

impl<R> RootHandle<R> {
    /// Mark this operation wedged, detach the blocking thread, and release
    /// the pool's worker permit immediately.
    pub fn mark_wedged_and_detach(mut self) {
        self.caller.mark_wedged();
    }

    /// Wait for the blocking job to finish cleanly.
    pub async fn join(mut self) -> Result<R, RootIoError> {
        match (&mut self.join).await {
            Ok(value) => {
                self.caller.disarm();
                Ok(value)
            }
            Err(error) => {
                self.caller.disarm();
                tracing::error!(
                    %error,
                    root_id = %self.caller.root_id,
                    op = self.caller.op_name,
                    "blocking pool root job panicked"
                );
                Err(RootIoError::Panicked)
            }
        }
    }

    /// Wait up to `timeout` for the job to finish; on timeout, mark the root
    /// wedged and drop the permit immediately.
    pub async fn wait_timeout(mut self, timeout: Duration) -> Result<R, RootIoError> {
        match tokio::time::timeout(timeout, &mut self.join).await {
            Ok(Ok(value)) => {
                self.caller.disarm();
                Ok(value)
            }
            Ok(Err(error)) => {
                self.caller.disarm();
                tracing::error!(
                    %error,
                    root_id = %self.caller.root_id,
                    op = self.caller.op_name,
                    "blocking pool root job panicked"
                );
                Err(RootIoError::Panicked)
            }
            Err(_) => {
                self.caller.mark_wedged();
                Err(RootIoError::TimedOut)
            }
        }
    }

    /// Wait for the job while `progress` advances at least once every
    /// `stall_deadline`, stopping cleanly on `stop`.
    pub async fn wait_with_progress(
        mut self,
        stall_deadline: Duration,
        progress: Arc<AtomicU64>,
        stop: &CancellationToken,
    ) -> Result<R, RootIoError> {
        let mut last_progress = progress.load(Ordering::Relaxed);
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => {
                    // Drop `self` with `caller` still armed so it marks
                    // `Cancelled` (no false wedged warning) and frees `_permit`.
                    return Err(RootIoError::Cancelled);
                }
                step = tokio::time::timeout(stall_deadline, &mut self.join) => match step {
                    Ok(Ok(value)) => {
                        self.caller.disarm();
                        return Ok(value);
                    }
                    Ok(Err(error)) => {
                        self.caller.disarm();
                        tracing::error!(
                            %error,
                            root_id = %self.caller.root_id,
                            op = self.caller.op_name,
                            "blocking pool root job panicked"
                        );
                        return Err(RootIoError::Panicked);
                    }
                    Err(_) => {
                        let current = progress.load(Ordering::Relaxed);
                        if current != last_progress {
                            last_progress = current;
                            continue;
                        }
                        self.caller.mark_wedged();
                        return Err(RootIoError::TimedOut);
                    }
                }
            }
        }
    }
}

struct ThreadGuard {
    roots: Arc<RootTracker>,
    in_flight: Arc<AtomicUsize>,
    completed: Arc<AtomicUsize>,
    root_key: PathBuf,
    root_id: String,
    op_name: &'static str,
    op_id: u64,
}

impl Drop for ThreadGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::Relaxed);
        self.completed.fetch_add(1, Ordering::Relaxed);
        let mut was_wedged = false;
        let mut finished = None;
        {
            let mut state = self.roots.lock();
            if state
                .slots
                .get(&self.root_key)
                .is_some_and(|slot| slot.op_id == self.op_id)
                && let Some(slot) = state.slots.remove(&self.root_key)
            {
                if matches!(slot.phase, RootOpPhase::Wedged | RootOpPhase::Cancelled) {
                    state.detached_count = state.detached_count.saturating_sub(1);
                }
                was_wedged = slot.phase == RootOpPhase::Wedged;
                finished = Some(slot.finished);
            }
        }
        if let Some(finished) = finished {
            finished.notify_waiters();
        }
        if was_wedged {
            tracing::info!(
                root_id = %self.root_id,
                op = self.op_name,
                "wedged library root I/O returned; root is available again"
            );
        }
    }
}

struct CallerGuard {
    roots: Arc<RootTracker>,
    root_key: PathBuf,
    root_id: String,
    op_name: &'static str,
    op_id: u64,
    cancel_flag: Option<Arc<AtomicBool>>,
    armed: bool,
}

impl CallerGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }

    fn mark_wedged(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
        let mut became_wedged = false;
        let mut finished = None;
        {
            let mut state = self.roots.lock();
            if let Some(slot) = state.slots.get_mut(&self.root_key)
                && slot.op_id == self.op_id
                && slot.phase == RootOpPhase::Running
            {
                slot.phase = RootOpPhase::Wedged;
                finished = Some(Arc::clone(&slot.finished));
                state.detached_count += 1;
                became_wedged = true;
            }
        }
        if let Some(finished) = finished {
            finished.notify_waiters();
        }
        if became_wedged {
            tracing::warn!(
                root_id = %self.root_id,
                op = self.op_name,
                "library root I/O timed out; isolating root until filesystem responds"
            );
        }
    }
}

impl Drop for CallerGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
        let mut finished = None;
        {
            let mut state = self.roots.lock();
            if let Some(slot) = state.slots.get_mut(&self.root_key)
                && slot.op_id == self.op_id
                && slot.phase == RootOpPhase::Running
            {
                slot.phase = RootOpPhase::Cancelled;
                finished = Some(Arc::clone(&slot.finished));
                state.detached_count += 1;
            }
        }
        if let Some(finished) = finished {
            finished.notify_waiters();
        }
    }
}

/// A pool job that panicked or could not start. The cause is logged where
/// it happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("blocking pool job failed")]
pub struct PoolError;

struct InFlightGuard(Arc<AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, mpsc};
    use std::time::Duration;

    /// Drive a root operation past its paused-time deadline once its OS thread
    /// has entered the barrier.
    async fn wedge_root(
        pool: &BlockingPool,
        root_path: PathBuf,
        root_id: &str,
        deadline: Duration,
    ) -> mpsc::Sender<()> {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let mut fut = std::pin::pin!(pool.run_root_timeout(
            root_path,
            root_id,
            "test_op",
            RootWait::SkipIfBusy,
            deadline,
            move || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            },
        ));
        // Poll once to spawn the blocking job, then wait for the OS thread to park.
        let entered = tokio::select! {
            res = fut.as_mut() => panic!("expected wedged op to stay pending, got {res:?}"),
            entered = entered_rx => entered,
        };
        entered.expect("worker entered barrier");
        assert!(futures_util::poll!(fut.as_mut()).is_pending());
        tokio::time::advance(deadline + Duration::from_secs(1)).await;
        assert_eq!(fut.await, Err(RootIoError::TimedOut));
        release_tx
    }

    /// The bound keeps a scan off every core, and a job that panics (a tag
    /// parser on a bad file) answers an error and frees its place.
    #[tokio::test]
    async fn pool_bounds_work_and_survives_a_panic() {
        let pool = BlockingPool::new(2);
        let peak = Arc::new(AtomicUsize::new(0));
        let current = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let pool = pool.clone();
            let peak = Arc::clone(&peak);
            let current = Arc::clone(&current);
            handles.push(tokio::spawn(async move {
                pool.run(move || {
                    let now = current.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(10));
                    current.fetch_sub(1, Ordering::SeqCst);
                })
                .await
                .expect("job runs");
            }));
        }
        for handle in handles {
            handle.await.expect("job joins");
        }
        assert!(peak.load(Ordering::SeqCst) <= 2, "peak exceeded the bound");
        assert_eq!(pool.completed(), 8);

        let pool = BlockingPool::new(1);
        let outcome = pool.run(|| -> u8 { panic!("bad file") }).await;
        assert_eq!(outcome, Err(PoolError));
        assert_eq!(pool.run(|| 7u8).await, Ok(7));
    }

    /// A wedged root releases its semaphore permit immediately on
    /// timeout, deduplicates repeated attempts in 0ms without spawning, and
    /// recovers cleanly once the OS syscall unwinds.
    #[tokio::test(start_paused = true)]
    async fn wedged_root_releases_permit_dedups_and_recovers() {
        let pool = BlockingPool::new(4);
        let root_a = PathBuf::from("/mnt/nfs-a");
        let started = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let started_first = Arc::clone(&started);

        let mut first = std::pin::pin!(pool.run_root_timeout(
            root_a.clone(),
            "root-a",
            "scan_probe",
            RootWait::Until(Duration::from_secs(30)),
            Duration::from_secs(30),
            move || {
                started_first.fetch_add(1, Ordering::SeqCst);
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                1u32
            },
        ));
        tokio::select! {
            res = first.as_mut() => panic!("first op must stay parked, got {res:?}"),
            entered = entered_rx => entered.expect("entered"),
        };
        assert!(futures_util::poll!(first.as_mut()).is_pending());
        tokio::time::advance(Duration::from_secs(31)).await;
        assert_eq!(first.await, Err(RootIoError::TimedOut));
        assert!(pool.is_root_wedged(&root_a));
        assert_eq!(pool.detached_count(), 1);

        // 2nd..10th calls return AlreadyWedged immediately without spawning.
        for _ in 0..9 {
            let started_dup = Arc::clone(&started);
            let res = pool
                .run_root_timeout(
                    root_a.clone(),
                    "root-a",
                    "scan_probe",
                    RootWait::Until(Duration::from_secs(30)),
                    Duration::from_secs(30),
                    move || {
                        started_dup.fetch_add(1, Ordering::SeqCst);
                        2u32
                    },
                )
                .await;
            assert_eq!(res, Err(RootIoError::AlreadyWedged));
        }
        assert_eq!(started.load(Ordering::SeqCst), 1);

        // All 4 permits are free: 4 healthy jobs meet simultaneously on a barrier.
        let barrier = Arc::new(Barrier::new(4));
        let mut healthy = Vec::new();
        for idx in 0..4 {
            let pool = pool.clone();
            let barrier = Arc::clone(&barrier);
            healthy.push(tokio::spawn(async move {
                pool.run(move || {
                    barrier.wait();
                    idx
                })
                .await
                .expect("healthy job succeeds")
            }));
        }
        for handle in healthy {
            handle.await.expect("healthy task joins");
        }

        // Unblock the wedged OS thread and confirm automatic recovery.
        release_tx.send(()).expect("release");
        pool.wait_root_clear(&root_a).await;
        assert!(!pool.is_root_wedged(&root_a));
        assert_eq!(pool.detached_count(), 0);

        let started_next = Arc::clone(&started);
        let recovered = pool
            .run_root_timeout(
                root_a,
                "root-a",
                "scan_probe",
                RootWait::Until(Duration::from_secs(30)),
                Duration::from_secs(30),
                move || {
                    started_next.fetch_add(1, Ordering::SeqCst);
                    99u32
                },
            )
            .await;
        assert_eq!(recovered, Ok(99));
        assert_eq!(started.load(Ordering::SeqCst), 2);
    }

    /// Four simultaneously hung NFS roots never starve a 5th healthy
    /// root on a 4-worker pool.
    #[tokio::test(start_paused = true)]
    async fn four_hung_roots_never_starve_fifth_healthy_root() {
        let pool = BlockingPool::new(4);
        let mut releases = Vec::new();
        for idx in 1..=4 {
            let root = PathBuf::from(format!("/mnt/nas-{idx}"));
            let tx = wedge_root(&pool, root, &format!("nas-{idx}"), Duration::from_secs(30)).await;
            releases.push(tx);
        }
        assert_eq!(pool.detached_count(), 4);

        // All 4 permits are still free for the 5th healthy root.
        let barrier = Arc::new(Barrier::new(4));
        let mut healthy = Vec::new();
        for idx in 0..4 {
            let pool = pool.clone();
            let barrier = Arc::clone(&barrier);
            healthy.push(tokio::spawn(async move {
                pool.run(move || {
                    barrier.wait();
                    idx
                })
                .await
                .expect("healthy job runs")
            }));
        }
        for handle in healthy {
            handle.await.expect("joins");
        }

        for tx in releases {
            tx.send(()).expect("release");
        }
        for idx in 1..=4 {
            pool.wait_root_clear(Path::new(&format!("/mnt/nas-{idx}")))
                .await;
        }
        assert_eq!(pool.detached_count(), 0);
    }

    /// The global detached cap rejects further roots with
    /// `CapacityExhausted` without spawning, and panics release both the
    /// worker permit and the root slot immediately.
    #[tokio::test(start_paused = true)]
    async fn global_detached_cap_and_panic_safety() {
        let pool = BlockingPool::new(2).with_max_detached(2);
        let r1 = wedge_root(
            &pool,
            PathBuf::from("/mnt/cap-1"),
            "cap-1",
            Duration::from_secs(10),
        )
        .await;
        let r2 = wedge_root(
            &pool,
            PathBuf::from("/mnt/cap-2"),
            "cap-2",
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(pool.detached_count(), 2);

        let spawned = Arc::new(AtomicBool::new(false));
        let spawned_cb = Arc::clone(&spawned);
        let over_cap = pool
            .run_root_timeout(
                PathBuf::from("/mnt/cap-3"),
                "cap-3",
                "scan_probe",
                RootWait::SkipIfBusy,
                Duration::from_secs(10),
                move || {
                    spawned_cb.store(true, Ordering::SeqCst);
                },
            )
            .await;
        assert_eq!(over_cap, Err(RootIoError::CapacityExhausted));
        assert!(!spawned.load(Ordering::SeqCst));

        r1.send(()).expect("release 1");
        r2.send(()).expect("release 2");
        pool.wait_root_clear(Path::new("/mnt/cap-1")).await;
        pool.wait_root_clear(Path::new("/mnt/cap-2")).await;
        assert_eq!(pool.detached_count(), 0);

        // Panic inside a root job clears the slot and frees the permit.
        let panic_root = PathBuf::from("/mnt/panic-root");
        let panicked = pool
            .run_root_timeout(
                panic_root.clone(),
                "panic-root",
                "scan_probe",
                RootWait::SkipIfBusy,
                Duration::from_secs(10),
                || -> u32 { panic!("boom") },
            )
            .await;
        assert_eq!(panicked, Err(RootIoError::Panicked));
        assert!(!pool.is_root_wedged(&panic_root));
        assert_eq!(pool.detached_count(), 0);
        let after = pool
            .run_root_timeout(
                panic_root,
                "panic-root",
                "scan_probe",
                RootWait::SkipIfBusy,
                Duration::from_secs(10),
                || 7u32,
            )
            .await;
        assert_eq!(after, Ok(7));
    }

    /// Async drop marks `Cancelled` without wedging and frees the
    /// permit immediately; `RootWait::Until` wakes on completion or wedge
    /// without holding a semaphore permit (verified on a 1-worker pool).
    #[tokio::test(start_paused = true)]
    async fn async_drop_cancellation_and_until_wakeup_on_single_worker() {
        let pool = BlockingPool::new(1);
        let root = PathBuf::from("/mnt/cancel-root");

        // (a) Drop an in-flight `run_root_timeout` future while blocked on a barrier.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        {
            let mut fut = std::pin::pin!(pool.run_root_timeout(
                root.clone(),
                "cancel-root",
                "watcher_pass",
                RootWait::SkipIfBusy,
                Duration::from_secs(30),
                move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                },
            ));
            tokio::select! {
                res = fut.as_mut() => panic!("must stay pending, got {res:?}"),
                entered = entered_rx => entered.expect("entered"),
            };
            // Dropping `fut` drops `RootHandle` -> permit freed, phase = Cancelled.
        }
        assert!(
            !pool.is_root_wedged(&root),
            "async drop must not falsely wedge"
        );
        assert_eq!(pool.detached_count(), 1);
        // The sole worker permit is already free for healthy work.
        assert_eq!(pool.run(|| 11u32).await, Ok(11));
        // Duplicate SkipIfBusy on the cancelled root is rejected without spawning.
        let dup = pool
            .run_root_timeout(
                root.clone(),
                "cancel-root",
                "watcher_pass",
                RootWait::SkipIfBusy,
                Duration::from_secs(5),
                || 12u32,
            )
            .await;
        assert_eq!(dup, Err(RootIoError::Busy));

        // Start a `RootWait::Until` waiter on the 1-worker pool; releasing the
        // cancelled op wakes it immediately without deadlocking the 1 permit.
        let waiter_pool = pool.clone();
        let waiter_root = root.clone();
        let waiter = tokio::spawn(async move {
            waiter_pool
                .run_root_timeout(
                    waiter_root,
                    "cancel-root",
                    "scan_probe",
                    RootWait::Until(Duration::from_secs(30)),
                    Duration::from_secs(30),
                    || 42u32,
                )
                .await
        });
        tokio::task::yield_now().await;
        release_tx.send(()).expect("release cancelled op");
        assert_eq!(waiter.await.expect("waiter joins"), Ok(42));
        assert_eq!(pool.detached_count(), 0);

        // (b) `RootWait::Until` wakes immediately when a `Running` op wedges on a 1-worker pool.
        let root_b = PathBuf::from("/mnt/wedge-wake");
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let mut runner = std::pin::pin!(pool.run_root_timeout(
            root_b.clone(),
            "wedge-wake",
            "watcher_pass",
            RootWait::SkipIfBusy,
            Duration::from_secs(10),
            move || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            },
        ));
        tokio::select! {
            res = runner.as_mut() => panic!("must stay pending, got {res:?}"),
            entered = entered_rx => entered.expect("entered"),
        };
        let waiter_pool = pool.clone();
        let waiter_root = root_b.clone();
        let waiter = tokio::spawn(async move {
            waiter_pool
                .run_root_timeout(
                    waiter_root,
                    "wedge-wake",
                    "scan_probe",
                    RootWait::Until(Duration::from_secs(30)),
                    Duration::from_secs(30),
                    || 7u32,
                )
                .await
        });
        tokio::task::yield_now().await;
        assert!(futures_util::poll!(runner.as_mut()).is_pending());
        tokio::time::advance(Duration::from_secs(11)).await;
        assert_eq!(runner.await, Err(RootIoError::TimedOut));
        assert_eq!(
            waiter.await.expect("joins"),
            Err(RootIoError::AlreadyWedged)
        );
        release_tx.send(()).expect("release");
        pool.wait_root_clear(&root_b).await;
    }

    /// A slow healthy operation that advances progress ticks across
    /// multiple stall windows completes without timing out or wedging.
    #[tokio::test(start_paused = true)]
    async fn progress_ticking_walk_never_falsely_times_out() {
        let pool = BlockingPool::new(1);
        let root = PathBuf::from("/mnt/large-healthy");
        let stop = CancellationToken::new();
        let (step_tx, step_rx) = mpsc::channel::<()>();
        let (ack_tx, mut ack_rx) = tokio::sync::mpsc::unbounded_channel::<u64>();

        let mut fut = std::pin::pin!(pool.run_root_with_progress(
            root.clone(),
            "large",
            "watcher_pass",
            RootWait::SkipIfBusy,
            Duration::from_secs(30),
            &stop,
            move |_pass_stop, progress| {
                for step in 1..=4 {
                    progress.fetch_add(1, Ordering::Relaxed);
                    let _ = ack_tx.send(step);
                    let _ = step_rx.recv();
                }
                123u32
            },
        ));

        for expected in 1..=4 {
            let seen = tokio::select! {
                res = fut.as_mut() => panic!("walk ended early at step {expected}: {res:?}"),
                seen = ack_rx.recv() => seen.expect("ack"),
            };
            assert_eq!(seen, expected);
            assert!(futures_util::poll!(fut.as_mut()).is_pending());
            // Advance 20s per step (80s total > 30s stall deadline).
            tokio::time::advance(Duration::from_secs(20)).await;
            assert!(futures_util::poll!(fut.as_mut()).is_pending());
            step_tx.send(()).expect("continue step");
        }
        assert_eq!(fut.await, Ok(123));
        assert!(!pool.is_root_wedged(&root));
        assert_eq!(pool.detached_count(), 0);
    }
}
