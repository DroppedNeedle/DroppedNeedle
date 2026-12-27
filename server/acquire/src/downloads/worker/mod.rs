//! Download worker: startup recovery plus two loops.
//!
//! [`run_startup_recovery`] classifies every active task before serving
//! traffic (queued tasks re-dispatch through the first worker pass,
//! landings and live attempts resume, the rest restart clean under the
//! same idempotency keys, so a double resume cannot double-enqueue).
//! [`DownloadWorker`] then runs two jobs on the loop supervisor.
//!
//! `download-worker` runs a pass on every queue change and at least every
//! [`WORKER_INTERVAL`], in this order:
//!
//! - resume: landings left `processing` (deferred, or cut off by a
//!   restart) start again; a pass that finds anything downloading wakes
//!   the poll job;
//! - give way: copies the polls found waiting in a peer's queue past the
//!   preferred-quality wait move on to the next copy;
//! - cleanup: claimed journal rows abort and discard client records and
//!   settle; downloads whose cleanup keeps failing show on service health.
//!   It runs before enqueue, so a failed copy is cleaned up before its
//!   successor is added;
//! - enqueue: queued tasks below the concurrency cap search and enqueue
//!   through the source order, journaling each attempt; nothing starts,
//!   and no finished download lands, while the library folder downloads
//!   go to is missing, read-only or not answering ([`crate::library_ready`],
//!   checked once a pass under a timeout, by this job only);
//! - retry: terminal tasks whose backoff elapsed spawn successors;
//! - orphans (hourly): files kept for "Retry import" that are 90 days old,
//!   or whose task was cancelled or cleared, go to cleanup; complete-dir
//!   debris with no owner is removed.
//!
//! `download-poll` checks live downloads every [`LIVE_POLL_INTERVAL`]
//! while any task is downloading and the library folder is ready, and
//! never wakes while none is. Live attempts report progress through the
//! [`Watchdog`], whose verdicts start landings or fail tasks over. Each
//! source is polled side by side with the others, and a client that fails
//! a poll is polled again only after a jittered backoff. It never adds a
//! client job: only the worker pass (and the HTTP controls) do.
//!
//! The two jobs share no lock around network work. One task has one
//! actor at a time: polls act only on `downloading` tasks, enqueue only on
//! `queued` ones, landings hold the in-flight slot, and every attempt
//! write is a compare-and-swap on its revision. In-memory state sits
//! behind short locks never held across an await.
//!
//! Sources and tuning are resolved at the start of every pass and poll
//! round, so saved settings take effect without a restart. Journal
//! failures are logged and skip the affected item; a read error never
//! stands in for "no rows".

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::downloads::journal::Journal;
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{DownloadSource, SoulseekScope, SourceHandle};
use crate::downloads::state::{AttemptState, TaskStatus};
use crate::downloads::store::{AttemptRow, StoreError, StoredAttempt, TaskRow};
use crate::downloads::watchdog::{RetryPolicy, Watchdog, WatchdogConfig};
use crate::landing::LandingService;
use crate::library_ready::LibraryWait;
use crate::readiness::SourceReadiness;
use crate::search_jobs::review::ReviewMode;
use crate::sources::JournalOwnership;
use crate::target::Targets;
use droppedneedle_providers::health::ServiceHealth;

mod cleanup;
mod controls;
mod enqueue;
mod landings;
mod orphans;
mod poll;
mod recovery;
mod retry;
mod review;
mod run;
mod settings;

pub use controls::{NextSourceError, RetryError};
pub use landings::ReimportError;
pub use recovery::{RecoveryReport, run_startup_recovery};
pub use run::spawn_download_worker;
pub use settings::WorkerSettings;
pub(crate) use settings::usenet_mounts;

use landings::Landings;
use poll::{PollBackoff, PollLane, PollMemory};

/// Job name of the worker loop.
pub const DOWNLOAD_WORKER_JOB: &str = "download-worker";

/// Job name of the loop that checks live downloads.
pub const DOWNLOAD_POLL_JOB: &str = "download-poll";

/// Job name of the wait, at shutdown, for the landings the worker started.
pub const DOWNLOAD_LANDINGS_JOB: &str = "download-landings";

/// Longest gap between passes when nothing wakes the worker.
pub const WORKER_INTERVAL: Duration = Duration::from_secs(600);

/// Gap between passes while tasks are active, queued, processing, or retrying.
const ACTIVE_WORKER_INTERVAL: Duration = Duration::from_secs(30);

/// Gap between poll rounds while anything downloads.
const LIVE_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// How long a pass waits for the library folder check before it counts
/// the folder as not answering.
const LIBRARY_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Shortest gap between worker-triggered probe refreshes.
const PROBE_WAKE_COOLDOWN_SECONDS: f64 = 30.0;

/// A journal step's value, or `None` after logging why it failed.
fn logged<R>(name: &'static str, result: Result<R, StoreError>) -> Option<R> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(step = name, %error, "download journal step failed");
            None
        }
    }
}

/// Worker tuning, read at the start of every pass.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// Concurrent live downloads.
    pub max_concurrent_downloads: usize,
    /// Failover attempts per task across all sources.
    pub max_failover_attempts: i64,
    /// Auto-retry timing.
    pub retry: RetryPolicy,
    /// Watchdog timing.
    pub watchdog: WatchdogConfig,
    /// Sources in try order.
    pub source_order: Vec<SourceTag>,
    /// Complete dirs to walk as `(journal source, dir)`.
    pub orphan_roots: Vec<(SourceTag, PathBuf)>,
    /// Lease owner name for cleanup claims.
    pub worker_id: String,
    /// When an album waits for a hand pick instead of the best guess.
    pub review: ReviewMode,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            max_concurrent_downloads: 3,
            max_failover_attempts: 3,
            retry: RetryPolicy::default(),
            watchdog: WatchdogConfig::default(),
            source_order: vec![SourceTag::Soulseek, SourceTag::Usenet],
            orphan_roots: Vec::new(),
            worker_id: "download-worker".to_owned(),
            review: ReviewMode::default(),
        }
    }
}

/// The configured sources for one pass.
pub type SourceSet = Arc<Vec<Arc<dyn DownloadSource>>>;

/// Everything one pass or poll round works with: settings and sources
/// resolved once at its start.
struct Pass {
    /// Why downloads wait for the library this pass: none starts or lands.
    library: Option<LibraryWait>,
    config: WorkerConfig,
    sources: SourceSet,
    policy_revision: i64,
    /// Sum of the watched settings revisions and plugin generation.
    settings_stamp: i64,
    watchdog: Watchdog,
    now: f64,
}

impl Pass {
    /// Sources in configured try order.
    fn ordered_sources(&self) -> Vec<&Arc<dyn DownloadSource>> {
        in_try_order(&self.sources, &self.config.source_order)
    }

    /// The adapter for one source.
    fn source_for(&self, tag: &SourceTag) -> Option<&Arc<dyn DownloadSource>> {
        self.sources.iter().find(|source| source.tag() == *tag)
    }
}

/// Sources in the configured try order; any the order does not name
/// come last.
pub(crate) fn in_try_order<'a>(
    sources: &'a [Arc<dyn DownloadSource>],
    order: &[SourceTag],
) -> Vec<&'a Arc<dyn DownloadSource>> {
    let mut ordered = Vec::with_capacity(sources.len());
    for wanted in order {
        for source in sources {
            if source.tag() == *wanted {
                ordered.push(source);
            }
        }
    }
    for source in sources {
        if !ordered.iter().any(|placed| std::ptr::eq(*placed, source)) {
            ordered.push(source);
        }
    }
    ordered
}

/// One attempt plus its decoded client handle, when it has one.
#[derive(Debug, Clone)]
struct Attempt {
    row: AttemptRow,
    handle: Option<SourceHandle>,
}

impl Attempt {
    /// A stored attempt; an empty or unreadable handle reads as none.
    fn decoded(stored: StoredAttempt) -> Self {
        Self {
            handle: serde_json::from_str(&stored.handle_json).ok(),
            row: stored.row,
        }
    }
}

/// The steady-state worker. All passes are idempotent and per-item
/// isolated: one bad task never stops its siblings.
pub struct DownloadWorker {
    journal: Arc<Journal>,
    /// Sources and tuning, read once per pass.
    pub(crate) settings: Arc<WorkerSettings>,
    ownership: JournalOwnership,
    /// Poll memory per live attempt id.
    poll_cache: Mutex<HashMap<String, PollMemory>>,
    /// Wakes the poll job.
    poll_wake: tokio::sync::watch::Sender<u64>,
    /// Asks the probe loop for a pass when a client will not answer.
    probe_wake: Arc<tokio::sync::watch::Sender<u64>>,
    /// When the worker last woke the probe loop, unix seconds.
    last_probe_wake: Mutex<Option<f64>>,
    /// Clients that stopped answering, polled again only once their
    /// backoff lapses.
    poll_backoff: Mutex<HashMap<PollLane, PollBackoff>>,
    /// Per-task enqueue wait and fresh refusals from sources that already
    /// answered nothing while another source was away.
    enqueue_wait: Mutex<HashMap<String, enqueue::Waiting>>,
    unsearchable_warned: Mutex<HashSet<String>>,
    /// Download starts, completions and failures go to `subscriber`
    /// plugins through this host.
    plugins: Arc<droppedneedle_plugins::host::PluginHost>,
    /// Finished downloads are imported through the landing.
    landing: Arc<LandingService>,
    /// Wait-spending deferred landing passes per attempt id, seeded from
    /// `download_import_decisions` on cache miss so budgets survive restarts.
    landing_waits: Mutex<HashMap<String, u32>>,
    /// Tasks whose landing runs right now, off the pass, mapped to any
    /// normalized Soulseek scopes they hold. Polls, cleanup and enqueue leave
    /// them alone.
    in_flight: Arc<Mutex<HashMap<String, Vec<SoulseekScope>>>>,
    /// Spawned landings, awaited on shutdown, and whether new ones may
    /// still start.
    landings: Mutex<Landings>,
    /// Live progress for the web UI (`download_progress`).
    events: droppedneedle_kernel::events::EventHub,
    /// Album targets for the look before an automatic grab.
    targets: Arc<Targets>,
    /// Looks running off the pass, and tasks already looked at.
    reviews: review::Reviews,
    /// Where the cleanup warning is shown.
    health: Arc<ServiceHealth>,
    /// Whether a download source is on, over the same sources.
    readiness: SourceReadiness,
    /// The library folder check: its last answer, and whether one runs.
    library_check: Arc<Mutex<LibraryCheck>>,
    /// The library wait last logged, so each change is logged once.
    library_wait_logged: Mutex<Option<LibraryWait>>,
    /// Cursor and session-scoped failure skip set for the hourly slskd
    /// leftover sweep.
    leftover: Mutex<LeftoverState>,
}

/// Session-scoped progress and failure memory for the hourly slskd leftover
/// sweep.
#[derive(Debug, Default)]
pub(super) struct LeftoverState {
    /// The last attempt row the leftover sweep looked at (checked or left
    /// out, so left-out ones do not hold up the rest); 0 starts over.
    pub(super) cursor: i64,
    /// Finished attempts the leftover sweep does not hand to its source again
    /// until the server restarts: undecodable handles (logged once) and
    /// attempts whose files were read but could not be cleared.
    pub(super) given_up: HashSet<i64>,
}

pub(super) fn lock_leftover(
    state: &Mutex<LeftoverState>,
) -> std::sync::MutexGuard<'_, LeftoverState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The kept answer of the library folder check.
#[derive(Debug, Default)]
struct LibraryCheck {
    /// A check runs (or hangs) now; no second one starts beside it.
    running: bool,
    /// The folder the last finished check looked at.
    folder: Option<PathBuf>,
    /// Why downloads wait, as last found.
    wait: Option<LibraryWait>,
}

fn lock_check(check: &Mutex<LibraryCheck>) -> std::sync::MutexGuard<'_, LibraryCheck> {
    check
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Newest attempt with a client handle that is still acquiring or in use.
fn live_attempt(attempts: &[Attempt]) -> Option<&Attempt> {
    attempts.iter().rev().find(|attempt| {
        matches!(
            attempt.row.state,
            AttemptState::Acquiring | AttemptState::InUse
        ) && attempt.handle.is_some()
    })
}

/// Attempts with a client handle, optionally for one source only.
/// Handle-less rows never reached the client and do not consume a slot.
fn handled_count(attempts: &[Attempt], source: Option<&SourceTag>) -> i64 {
    attempts
        .iter()
        .filter(|attempt| attempt.handle.is_some())
        .filter(|attempt| source.is_none_or(|tag| attempt.row.source == *tag))
        .count() as i64
}

/// Whether the failover walk is spent: `max` attempts occupy indices
/// `0..max`, so a next index at or past `max` fails the task.
fn failover_exhausted(handled: i64, max: i64) -> bool {
    handled >= max
}

/// What the worker reaches outside the journal and its settings.
pub struct WorkerPorts {
    /// Finished downloads are imported through this.
    pub landing: Arc<LandingService>,
    /// Download starts, completions and failures go to `subscriber`
    /// plugins through this host.
    pub plugins: Arc<droppedneedle_plugins::host::PluginHost>,
    /// Album targets for the search review before an automatic grab.
    pub targets: Arc<Targets>,
    /// Asks the probe loop for a pass, when a client fails.
    pub probe_wake: Arc<tokio::sync::watch::Sender<u64>>,
}

impl DownloadWorker {
    /// Now, as the float unix seconds the journal stores.
    fn now_unix_f64(&self) -> f64 {
        self.journal.db().now_unix_f64()
    }

    /// Wire the worker over the shared journal and the saved settings,
    /// sending live progress to `events` and the cleanup warning to
    /// `health`. `readiness` reads the same settings.
    pub fn new(
        journal: Arc<Journal>,
        settings: Arc<WorkerSettings>,
        readiness: SourceReadiness,
        events: droppedneedle_kernel::events::EventHub,
        health: Arc<ServiceHealth>,
        ports: WorkerPorts,
    ) -> Self {
        let ownership = JournalOwnership::new(journal.clone(), ports.landing.library().clone());
        Self {
            readiness,
            journal,
            settings,
            ownership,
            poll_cache: Mutex::new(HashMap::new()),
            poll_wake: tokio::sync::watch::Sender::new(0),
            probe_wake: ports.probe_wake,
            last_probe_wake: Mutex::new(None),
            poll_backoff: Mutex::new(HashMap::new()),
            enqueue_wait: Mutex::new(HashMap::new()),
            unsearchable_warned: Mutex::new(HashSet::new()),
            plugins: ports.plugins,
            landing: ports.landing,
            landing_waits: Mutex::new(HashMap::new()),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            landings: Mutex::new(Landings::default()),
            events,
            targets: ports.targets,
            reviews: review::Reviews::default(),
            health,
            library_check: Arc::new(Mutex::new(LibraryCheck::default())),
            library_wait_logged: Mutex::new(None),
            leftover: Mutex::new(LeftoverState::default()),
        }
    }

    /// The download journal the worker writes.
    pub fn journal(&self) -> &Arc<Journal> {
        &self.journal
    }

    /// The worker tuning as saved right now, or `None` while the download
    /// settings do not read.
    pub fn current_config(&self) -> Option<WorkerConfig> {
        self.settings.config()
    }

    /// Whether the download settings read. While they do not, no pass runs
    /// and [`Self::sources_now`] is empty.
    pub fn settings_readable(&self) -> bool {
        self.settings.readable()
    }

    /// Whether a download source is on: the answer requests and Discover
    /// read too.
    pub fn readiness(&self) -> &SourceReadiness {
        &self.readiness
    }

    /// Why downloads wait for the library, as the last pass found it.
    /// `None` when they may go ahead.
    pub fn library_wait(&self) -> Option<LibraryWait> {
        lock_check(&self.library_check).wait.clone()
    }

    /// Check the library folder downloads go to, at most one check at a
    /// time and bounded by [`LIBRARY_CHECK_TIMEOUT`]. A check that does
    /// not finish in time counts as not answering, and the next pass
    /// starts none until it ends.
    async fn check_library(&self) -> Option<LibraryWait> {
        let library = self.landing.library().clone();
        {
            let mut state = lock_check(&self.library_check);
            if state.running {
                return state.wait.clone();
            }
            state.running = true;
        }
        let shared = self.library_check.clone();
        let check = tokio::task::spawn_blocking(move || {
            let folder = library.import_folder();
            let wait = if library.library_off() {
                Some(LibraryWait::Off)
            } else {
                folder.as_deref().and_then(crate::library_ready::check)
            };
            let mut state = lock_check(&shared);
            state.running = false;
            state.folder = folder;
            state.wait = wait;
        });
        let finished = tokio::time::timeout(LIBRARY_CHECK_TIMEOUT, check).await;
        let mut state = lock_check(&self.library_check);
        match finished {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "library folder check did not run");
                state.running = false;
                state.wait = Some(LibraryWait::NotAnswering(state.folder.clone()));
            }
            Err(_) if state.running => {
                state.wait = Some(LibraryWait::NotAnswering(state.folder.clone()));
            }
            Err(_) => {}
        }
        state.wait.clone()
    }

    /// Log a change of the library wait once.
    fn note_library_wait(&self, wait: Option<&LibraryWait>) {
        let Ok(mut logged) = self.library_wait_logged.lock() else {
            return;
        };
        if logged.as_ref() == wait {
            return;
        }
        match wait {
            Some(wait) => tracing::warn!("downloads wait for the library: {}", wait.sentence()),
            None => tracing::info!("the library is back; downloads start again"),
        }
        *logged = wait.cloned();
    }

    /// The sources turned on right now, in the configured try order.
    pub fn sources_now(&self) -> Vec<Arc<dyn DownloadSource>> {
        let Some(config) = self.settings.config() else {
            return Vec::new();
        };
        let sources = self.settings.sources();
        let order = config.source_order;
        in_try_order(&sources, &order)
            .into_iter()
            .cloned()
            .collect()
    }

    /// The stored revision of the download policy section.
    pub fn policy_revision(&self) -> i64 {
        self.settings.policy_revision()
    }

    /// Run the next pass now instead of at the next interval.
    pub fn wake(&self) {
        self.journal.wake_worker();
    }

    /// Run the next poll round as soon as the poll job's pacing allows.
    fn wake_poll(&self) {
        self.poll_wake
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Ask the probe loop for a pass now, at most once per
    /// [`PROBE_WAKE_COOLDOWN_SECONDS`] so failing downloads cannot storm it.
    pub(super) fn wake_probes(&self) {
        let now = self.now_unix_f64();
        let mut last = match self.last_probe_wake.lock() {
            Ok(last) => last,
            Err(poisoned) => poisoned.into_inner(),
        };
        if last.is_some_and(|at| now - at < PROBE_WAKE_COOLDOWN_SECONDS) {
            return;
        }
        *last = Some(now);
        self.probe_wake
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Clear the in-memory enqueue and poll backoffs and wake both loops,
    /// so stalled downloads resume once a blocked client recovers.
    pub fn clear_source_waits(&self) {
        if let Ok(mut waits) = self.enqueue_wait.lock() {
            waits.clear();
        }
        if let Ok(mut backoff) = self.poll_backoff.lock() {
            backoff.clear();
        }
        self.wake();
        self.wake_poll();
    }

    /// One pass's or poll round's view of the settings. The revisions and
    /// plugin generation are read before the sources, so a concurrent save
    /// cannot stamp a newer value onto answers gathered under older ones.
    fn pass(&self, config: WorkerConfig, library: Option<LibraryWait>) -> Pass {
        let policy_revision = self.policy_revision();
        let settings_stamp = self
            .settings
            .notices()
            .into_iter()
            .fold(self.plugins.generation() as i64, |sum, notice| {
                sum.wrapping_add(*notice.borrow())
            });
        Pass {
            library,
            watchdog: Watchdog::new(config.watchdog.clone()),
            sources: self.settings.sources(),
            policy_revision,
            settings_stamp,
            config,
            now: self.now_unix_f64(),
        }
    }

    /// The landing finished downloads are imported through.
    pub fn landing(&self) -> &Arc<LandingService> {
        &self.landing
    }

    /// Run one journal write step, logging a failure with its name.
    async fn step<R, F>(&self, name: &'static str, op: F) -> Option<R>
    where
        R: Send + 'static,
        F: for<'a, 'b> FnOnce(
                &'a crate::downloads::store::DownloadStore<'b>,
            ) -> Result<R, StoreError>
            + Send
            + 'static,
    {
        logged(name, self.journal.run(name, op).await)
    }

    /// Record a poll that changed nothing.
    async fn touch_poll(&self, task_id: &str, now: f64) {
        let task_id = task_id.to_owned();
        self.step("downloads.touch_poll", move |store| {
            store.touch_poll(&task_id, now)
        })
        .await;
    }

    /// Run one journal read on the read pool, logging a failure with its
    /// name.
    async fn read_step<R, F>(&self, name: &'static str, op: F) -> Option<R>
    where
        R: Send + 'static,
        F: for<'a, 'b> FnOnce(
                &'a crate::downloads::store::DownloadStore<'b>,
            ) -> Result<R, StoreError>
            + Send
            + 'static,
    {
        logged(name, self.journal.read(name, op).await)
    }

    /// A task's attempts with their decoded handles, in one read.
    async fn attempts(&self, task_id: &str) -> Option<Vec<Attempt>> {
        let task_id = task_id.to_owned();
        let rows = self
            .read_step("downloads.attempts", move |store| {
                store.attempts_with_handles(&task_id)
            })
            .await?;
        Some(rows.into_iter().map(Attempt::decoded).collect())
    }

    /// The tasks in `statuses` and their attempts, in one read.
    async fn live_view(
        &self,
        statuses: &'static [TaskStatus],
    ) -> Option<(Vec<TaskRow>, HashMap<String, Vec<Attempt>>)> {
        let (tasks, attempts) = self
            .read_step("downloads.live", move |store| {
                store.live_with_attempts(statuses)
            })
            .await?;
        // Attempts with their handles, by task id, each task's in read order.
        let mut by_task: HashMap<String, Vec<Attempt>> = HashMap::new();
        for attempt in attempts.into_iter().map(Attempt::decoded) {
            by_task
                .entry(attempt.row.task_id.clone())
                .or_default()
                .push(attempt);
        }
        Some((tasks, by_task))
    }
}
