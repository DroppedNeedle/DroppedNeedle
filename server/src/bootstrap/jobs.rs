//! Jobs bundle: the loop supervisor plus the loops this crate starts on it.
//!
//! [`JobsSetup`] is the one `AppState` field the jobs loops add. It holds the
//! [`Supervisor`] every loop runs on: the always-on boot loops, the events
//! kick one-shot, precache runs and the post-scan wait before one, and the
//! plugin tick loops (via the plugins bundle, which runs them on this same
//! supervisor). One supervisor, one rebuild choke point (`sync_ticks`), no
//! duplicate loop mechanics.
//!
//! The jobs table's runners start here too: [`QueueSetup`] builds the one
//! [`JobQueue`] beside the supervisor, areas take it to enqueue, and each
//! registered kind's handler gets a supervised runner at boot.
//!
//! Every loop runs on its real backend: checkpoint passes, planner
//! statistics, the now-playing feed and its upstream session pollers, the
//! media servers' MBID warmups, the Navidrome playlist export, events
//! settings reads, the concerts sweep, library precache and the personal
//! mix.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use tokio::sync::watch;

use droppedneedle_catalog::concerts::ConcertsSweep;
use droppedneedle_kernel::db::cache::CacheError;
use droppedneedle_kernel::db::{AnalyzeService, CheckpointService};
use droppedneedle_kernel::jobs::cache_sync::CacheSyncStatus;
use droppedneedle_kernel::jobs::checkpoint;
use droppedneedle_kernel::jobs::discovery_demand::{self, DemandTick};
use droppedneedle_kernel::jobs::events_kick::{self, EventsKick, FnKick, KickOutcome};
use droppedneedle_kernel::jobs::events_watcher::{self, PollTimeSource};
use droppedneedle_kernel::jobs::personal_mix::{self, PersonalMixer};
use droppedneedle_kernel::jobs::planner_stats;
use droppedneedle_kernel::jobs::playlist_export::M3uPlaylistExporter;
use droppedneedle_kernel::jobs::playlist_sync;
use droppedneedle_kernel::jobs::precache::{self, PrecacheLimits};
use droppedneedle_kernel::jobs::precache_phases::{LibraryPrecache, PrecacheSources};
use droppedneedle_kernel::jobs::presence;
use droppedneedle_kernel::jobs::queue::{self, Handlers, JobQueue};
use droppedneedle_kernel::jobs::{
    AlreadyRunning, FnTick, Next, Schedule, Supervisor, Tick, TickCtx, TickError, TickResult,
};
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::secret_sections::EventsSettings;
use droppedneedle_kernel::runtime_config::secret_sections::NavidromeConnection;
use droppedneedle_kernel::runtime_config::{ConfigStore, Live};
use droppedneedle_media::remotes::playlist_sync::{PlaylistSyncState, ProdPlaylistSync};
use droppedneedle_media::remotes::presence_feed::{MediaJobs, RegistryFeed, RemoteSessionPollers};
use droppedneedle_media::remotes::warmup::{self, Warmups};
use droppedneedle_providers::ProviderCacheStore;

/// How long a cancel waits for the run to stop before aborting it (v2
/// waited 30 seconds for the sync task).
pub const PRECACHE_CANCEL_GRACE: Duration = Duration::from_secs(30);

/// Quiet time after the last completed scan before the automatic library
/// image refresh starts. It lets identification of new files settle and
/// folds a burst of scans (one per root, or a watcher storm) into one run.
pub const SCAN_PRECACHE_DEBOUNCE: Duration = Duration::from_secs(120);

/// Library scans that ended having changed something, counted. The
/// library bumps the count, as v2 refreshed after every library sync; the
/// [`precache::AFTER_SCAN_JOB`] loop waits on it, and each bump restarts
/// its [`SCAN_PRECACHE_DEBOUNCE`] wait before a run with no user (so no
/// discovery phase, like v2's automatic syncs). Safe to bump from any
/// thread.
#[derive(Clone)]
pub struct ScansEnded(Arc<watch::Sender<u64>>);

impl Default for ScansEnded {
    fn default() -> Self {
        Self(Arc::new(watch::channel(0).0))
    }
}

impl ScansEnded {
    /// Count one more ended scan.
    pub fn bump(&self) {
        self.0.send_modify(|count| *count = count.wrapping_add(1));
    }
}

/// A precache run with no progress for this long is stopped. Fixed, not a
/// setting: a healthy run beats far more often than this.
const PRECACHE_STALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// A precache run is stopped after this long whatever it is doing. Fixed,
/// not a setting: long enough for a large library's first warm.
const PRECACHE_MAX_TIMEOUT: Duration = Duration::from_secs(8 * 3600);

/// The production precache trigger: one supervised run per call, under the
/// fixed watchdog limits.
#[derive(Clone)]
pub struct PrecacheTrigger {
    supervisor: Supervisor,
    status: CacheSyncStatus,
    sources: Arc<dyn PrecacheSources>,
    scans: ScansEnded,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
}

impl PrecacheTrigger {
    /// Start one supervised full-library run, started by `user_id` when a
    /// person asked for it. Rejected while a run is live, like any duplicate
    /// job name. The status settles when the run lands, however it ends.
    pub async fn run(
        &self,
        user_id: Option<String>,
    ) -> Result<precache::PrecacheHandle, AlreadyRunning> {
        let work = LibraryPrecache::new(self.sources.clone(), self.status.clone(), user_id);
        let settler = work.settler();
        precache::spawn_run(&self.supervisor, work, self.limits(), move |outcome| {
            settler.settle(outcome);
        })
    }

    /// Start one supervised automatic post-scan run scoped only to artists
    /// and albums added or identified at or after `since_ms` (unix ms).
    /// Advances `watermark` to `next_watermark` only when the run finishes
    /// cleanly (`PrecacheOutcome::Done`).
    async fn run_since(
        &self,
        since_ms: i64,
        watermark: Arc<AtomicI64>,
        next_watermark: i64,
    ) -> Result<precache::PrecacheHandle, AlreadyRunning> {
        let work = LibraryPrecache::new_since(self.sources.clone(), self.status.clone(), since_ms);
        let settler = work.settler();
        precache::spawn_run(&self.supervisor, work, self.limits(), move |outcome| {
            if matches!(outcome, precache::PrecacheOutcome::Done) {
                watermark.fetch_max(next_watermark, Ordering::SeqCst);
            }
            settler.settle(outcome);
        })
    }

    /// Where the current run stands.
    pub fn status(&self) -> &CacheSyncStatus {
        &self.status
    }

    /// Stop the live run, if any: the status goes idle at once, then the
    /// run gets [`PRECACHE_CANCEL_GRACE`] to stop before it is aborted.
    /// Work already cached stays cached, so the next run carries on.
    pub async fn cancel(&self) {
        self.status.cancel();
        self.supervisor
            .cancel(precache::JOB_NAME, PRECACHE_CANCEL_GRACE)
            .await;
    }

    /// Watchdog limits for the next run.
    fn limits(&self) -> PrecacheLimits {
        PrecacheLimits::new(PRECACHE_STALL_TIMEOUT, PRECACHE_MAX_TIMEOUT)
    }

    /// Start the loop that turns scan completions into one run each time
    /// scans go quiet for [`SCAN_PRECACHE_DEBOUNCE`]. A run already going
    /// is left alone.
    pub fn spawn_after_scan(&self) -> Result<(), AlreadyRunning> {
        let watermark_ms = Arc::new(AtomicI64::new(self.clock.now_ms()));
        self.supervisor.on_wakeup(
            precache::AFTER_SCAN_JOB,
            self.scans.0.subscribe(),
            Schedule::new(Duration::MAX),
            AfterScanTick {
                trigger: self.clone(),
                folded: *self.scans.0.borrow(),
                watermark_ms,
            },
        )
    }
}

/// One turn of the post-scan wait. `folded` is the scan count the last run
/// already covered: scans that ended during a quiet wait restart that wait
/// and leave the loop woken, and the turn that follows finds nothing new.
/// `watermark_ms` scopes each automatic run to artists and albums added or
/// identified since the last run that completed cleanly (initialized at boot
/// so a restart does not re-precache an existing library).
struct AfterScanTick {
    trigger: PrecacheTrigger,
    folded: u64,
    watermark_ms: Arc<AtomicI64>,
}

impl Tick for AfterScanTick {
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        let mut later = self.trigger.scans.0.subscribe();
        if *later.borrow_and_update() == self.folded {
            return Ok(Next::Continue);
        }
        // Each scan in the wait starts it again.
        loop {
            tokio::select! {
                biased;
                () = ctx.token().cancelled() => return Ok(Next::Finish),
                changed = later.changed() => {
                    if changed.is_err() {
                        return Ok(Next::Finish);
                    }
                }
                () = tokio::time::sleep(SCAN_PRECACHE_DEBOUNCE) => break,
            }
        }
        self.folded = *later.borrow_and_update();
        let since_ms = self.watermark_ms.load(Ordering::SeqCst);
        let next_watermark = self.trigger.clock.now_ms();
        match self
            .trigger
            .run_since(since_ms, Arc::clone(&self.watermark_ms), next_watermark)
            .await
        {
            Ok(_) => tracing::info!("library image refresh started after a scan"),
            Err(_) => tracing::debug!("library image refresh already running; scan kick skipped"),
        }
        Ok(Next::Continue)
    }
}

/// The admin's events `poll_time`, re-read every scheduler tick. An
/// unreadable section falls back to 06:00, the watcher's own fallback for
/// garbage values.
#[derive(Clone, Debug)]
pub struct EventsPollTime {
    events: Live<EventsSettings>,
}

impl PollTimeSource for EventsPollTime {
    fn poll_time(&self) -> String {
        self.events
            .get()
            .map(|settings| settings.poll_time.clone())
            .unwrap_or_else(|_| "06:00".to_owned())
    }
}

/// The lookups library precache warms: the catalog bundle's artist and
/// album pages and its artwork service.
pub fn catalog_precache(
    catalog_setup: &droppedneedle_catalog::wiring::CatalogSetup,
    config: &Arc<ConfigStore>,
) -> Arc<dyn PrecacheSources> {
    Arc::new(
        droppedneedle_catalog::metadata::precache::CatalogPrecache::new(
            catalog_setup.metadata.catalog.clone(),
            catalog_setup.artwork.clone(),
            config.live(),
        ),
    )
}

/// Everything `create_app` and `serve` need for jobs: the supervisor, the
/// playlist route state, and the boot-loop inputs.
#[derive(Clone)]
pub struct JobsSetup {
    supervisor: Supervisor,
    checkpoint: CheckpointService,
    analyze: AnalyzeService,
    playlist: ProdPlaylistSync,
    presence: (RegistryFeed, RemoteSessionPollers),
    warmups: Warmups,
    poll_time: EventsPollTime,
    watcher: ConcertsSweep,
    mixer: Arc<dyn PersonalMixer>,
    demand: Arc<dyn DemandTick>,
    cache_sync: CacheSyncStatus,
    precache_sources: Arc<dyn PrecacheSources>,
    scans: ScansEnded,
    queues: QueueSetup,
    handlers: Handlers,
}

/// The jobs table handle the areas enqueue through, built once beside the
/// supervisor. Under test hooks its clock is a manual one and it carries
/// the scripted test kind.
#[derive(Clone)]
pub struct QueueSetup {
    queue: JobQueue,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    #[cfg(any(test, feature = "test-support"))]
    scripted: Option<scripted::ScriptedJobs>,
}

impl std::fmt::Debug for QueueSetup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("QueueSetup").finish_non_exhaustive()
    }
}

impl QueueSetup {
    /// The jobs table on the platform's database and clock. Under test
    /// hooks it runs on a manual clock instead.
    pub fn new(platform: &Platform) -> Self {
        let db = platform.db.clone();
        #[cfg(any(test, feature = "test-support"))]
        if platform.config.test_hooks {
            use droppedneedle_kernel::clock::{Clock, SystemClock};
            use droppedneedle_kernel::test_support::ManualClock;
            let clock = ManualClock::at(SystemClock.now_ms());
            return Self {
                queue: JobQueue::new(db, Arc::new(clock.clone())),
                clock: Arc::new(clock.clone()),
                scripted: Some(scripted::ScriptedJobs::new(clock)),
            };
        }
        Self {
            queue: JobQueue::new(db, platform.clock.clone()),
            clock: platform.clock.clone(),
            #[cfg(any(test, feature = "test-support"))]
            scripted: None,
        }
    }

    /// The jobs table.
    pub fn queue(&self) -> &JobQueue {
        &self.queue
    }

    /// The clock the jobs table runs on, for a handler that measures time
    /// against its jobs' due times.
    pub fn clock(&self) -> Arc<dyn droppedneedle_kernel::clock::Clock> {
        self.clock.clone()
    }
}

/// The backends the always-on loops drive, built before the jobs bundle.
pub struct LoopBackends {
    /// The checkpoint passes.
    pub checkpoint: CheckpointService,
    /// The media feeds: presence and the MBID warmups.
    pub media: MediaJobs,
    /// The concerts sweep.
    pub watcher: ConcertsSweep,
    /// The lookups library precache warms.
    pub precache_sources: Arc<dyn PrecacheSources>,
    /// The personal-mix builder the daily refresh loop drives.
    pub mixer: Arc<dyn PersonalMixer>,
    /// The discover warm pass the warm-cycle loop drives.
    pub demand: Arc<dyn DemandTick>,
}

impl JobsSetup {
    /// Bind `loops` over the platform's supervisor, settings and event
    /// hub, with the playlist export, the jobs table, the count of ended
    /// scans the after-scan refresh waits on, and `handlers`, each of
    /// whose kinds gets a runner at boot. Every kind that can be enqueued
    /// is in `handlers`, so none waits with nothing to run it.
    pub fn build(
        platform: &Platform,
        loops: LoopBackends,
        queues: QueueSetup,
        scans: ScansEnded,
        handlers: Handlers,
    ) -> Self {
        let LoopBackends {
            checkpoint,
            media,
            watcher,
            precache_sources,
            mixer,
            demand,
        } = loops;
        let config = platform.settings.clone();
        Self {
            supervisor: platform.supervisor.clone(),
            checkpoint,
            analyze: AnalyzeService::new(platform.db.clone(), platform.clock.clone()),
            playlist: PlaylistSyncState {
                connection: config.live::<NavidromeConnection>(),
                exporter: M3uPlaylistExporter::new(platform.db.clone()),
            },
            presence: (media.feed(), media.pollers()),
            warmups: media.warmups(),
            poll_time: EventsPollTime {
                events: config.live(),
            },
            watcher,
            mixer,
            demand,
            cache_sync: CacheSyncStatus::new(platform.events.clone(), platform.clock.clone()),
            precache_sources,
            scans,
            queues,
            handlers,
        }
    }

    /// The jobs table.
    pub fn queue(&self) -> &JobQueue {
        self.queues.queue()
    }

    /// The scripted test kind, when the app was built with test hooks.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scripted(&self) -> Option<&scripted::ScriptedJobs> {
        self.queues.scripted.as_ref()
    }

    /// The supervisor every loop runs on. The plugins bundle takes a clone so
    /// tick loops (`plugin-tick:{name}`) run on this same mechanism, and
    /// shutdown stops everything through it.
    pub fn supervisor(&self) -> &Supervisor {
        &self.supervisor
    }

    /// The precache trigger: one supervised run per call. The admin route
    /// owns the only production caller.
    pub fn precache_trigger(&self) -> PrecacheTrigger {
        PrecacheTrigger {
            supervisor: self.supervisor.clone(),
            status: self.cache_sync.clone(),
            sources: Arc::clone(&self.precache_sources),
            scans: self.scans.clone(),
            clock: self.queues.clock(),
        }
    }

    /// The playlist sync route's state, shared with the sync loop.
    pub fn playlist_sync(&self) -> ProdPlaylistSync {
        self.playlist.clone()
    }

    /// The settings-save kick: one immediate events sweep on the supervisor,
    /// started off the save path so the save never waits on it. Overlapping
    /// kicks collapse (the sweep is idempotent).
    pub fn events_kick(&self) -> Arc<dyn EventsKick> {
        let supervisor = self.supervisor.clone();
        let watcher = self.watcher.clone();
        Arc::new(FnKick {
            kick_fn: move || {
                if events_kick::kick(&supervisor, watcher.clone()) == KickOutcome::Started {
                    tracing::debug!("kicked events sweep started");
                }
            },
        })
    }

    /// Start the always-on loops ([`droppedneedle_kernel::jobs::BOOT_JOBS`]
    /// and the media servers' MBID warmups), the post-scan precache wait
    /// and a runner for each registered job kind. Boot is the only caller,
    /// so a name collision fails the boot loudly instead of running half
    /// the loops.
    pub fn spawn_loops(&self) -> Result<(), String> {
        checkpoint::spawn_on(
            &self.supervisor,
            self.checkpoint.clone(),
            checkpoint::default_schedule(),
        )
        .map_err(already_running(checkpoint::JOB_NAME))?;
        planner_stats::spawn_on(
            &self.supervisor,
            self.analyze.clone(),
            planner_stats::default_schedule(),
        )
        .map_err(already_running(planner_stats::JOB_NAME))?;
        presence::spawn_on(
            &self.supervisor,
            self.presence.0.clone(),
            self.presence.1.clone(),
            presence::default_schedule(),
        )
        .map_err(already_running(presence::JOB_NAME))?;
        personal_mix::spawn_on(
            &self.supervisor,
            Arc::clone(&self.mixer),
            personal_mix::default_schedule(),
        )
        .map_err(already_running(personal_mix::JOB_NAME))?;
        playlist_sync::spawn_on(
            &self.supervisor,
            self.playlist.connection.clone(),
            self.playlist.exporter.clone(),
            playlist_sync::default_schedule(),
        )
        .map_err(already_running(playlist_sync::JOB_NAME))?;
        events_watcher::spawn_on(
            &self.supervisor,
            self.watcher.clone(),
            self.poll_time.clone(),
            events_watcher::default_schedule(),
        )
        .map_err(already_running(events_watcher::JOB_NAME))?;
        discovery_demand::spawn_on(
            &self.supervisor,
            Arc::clone(&self.demand),
            discovery_demand::default_schedule(),
        )
        .map_err(already_running(discovery_demand::JOB_NAME))?;
        warmup::start_all(&self.supervisor, &self.warmups)
            .map_err(|_| "a remotes warmup is already running".to_owned())?;
        self.precache_trigger()
            .spawn_after_scan()
            .map_err(already_running(precache::AFTER_SCAN_JOB))?;
        #[cfg_attr(not(any(test, feature = "test-support")), allow(unused_mut))]
        let mut handlers = self.handlers.clone();
        #[cfg(any(test, feature = "test-support"))]
        if let Some(kit) = &self.queues.scripted {
            handlers = handlers.with(scripted::ScriptedJobs::spec(), Arc::new(kit.clone()));
        }
        queue::start_runners(&self.queues.queue, &self.supervisor, handlers)
            .map_err(|_| "a job runner is already running".to_owned())?;
        Ok(())
    }
}

/// The test kind the builder registers under test hooks: its payload says
/// how each run answers, and the kit counts runs per key.
#[cfg(any(test, feature = "test-support"))]
pub mod scripted {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use droppedneedle_kernel::jobs::BoxFuture;
    use droppedneedle_kernel::jobs::queue::{
        JobCtx, JobHandler, JobKind, KindSpec, Outcome, PAYLOAD_INVALID,
    };
    use droppedneedle_kernel::test_support::ManualClock;
    use serde::Deserialize;
    use tokio::sync::Semaphore;

    /// The scripted kind.
    pub const SCRIPTED: JobKind = JobKind::new("test.scripted");
    /// The code a scripted retry answers with.
    pub const RETRY_CODE: &str = "TEST_RETRY";
    /// The code a scripted failure answers with.
    pub const FAIL_CODE: &str = "TEST_FAILED";

    /// How one run answers.
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Answer {
        Done,
        Retry,
        Fail,
    }

    #[derive(Debug, Deserialize)]
    struct Script {
        answer: Answer,
        #[serde(default)]
        gate: bool,
        #[serde(default)]
        at: Option<i64>,
    }

    /// The jobs table's manual clock, the run counts and the gate.
    #[derive(Clone, Debug)]
    pub struct ScriptedJobs {
        clock: ManualClock,
        runs: Arc<Mutex<HashMap<String, u32>>>,
        gate: Arc<Semaphore>,
    }

    impl ScriptedJobs {
        pub(super) fn new(clock: ManualClock) -> Self {
            Self {
                clock,
                runs: Arc::default(),
                gate: Arc::new(Semaphore::new(0)),
            }
        }

        /// How the scripted kind runs: three attempts, the other defaults.
        pub const fn spec() -> KindSpec {
            KindSpec::new(SCRIPTED).max_attempts(3)
        }

        /// The jobs table's clock.
        pub fn clock(&self) -> &ManualClock {
            &self.clock
        }

        /// Runs started for `key` since this boot.
        pub fn runs(&self, key: &str) -> u32 {
            self.lock().get(key).copied().unwrap_or(0)
        }

        /// Let one gated run through.
        pub fn open_gate(&self) {
            self.gate.add_permits(1);
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, u32>> {
            self.runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }
    }

    impl JobHandler for ScriptedJobs {
        fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
            let kit = self.clone();
            Box::pin(async move {
                let Ok(script) = job.payload::<Script>() else {
                    return Outcome::Fail {
                        code: PAYLOAD_INVALID,
                    };
                };
                *kit.lock().entry(job.key().to_owned()).or_default() += 1;
                if script.gate {
                    tokio::select! {
                        permit = kit.gate.acquire() => {
                            if let Ok(permit) = permit {
                                permit.forget();
                            }
                        }
                        () = job.token().cancelled() => return Outcome::Busy,
                    }
                }
                match script.answer {
                    Answer::Done => Outcome::Done,
                    Answer::Retry => Outcome::Retry {
                        code: RETRY_CODE,
                        at: script.at,
                    },
                    Answer::Fail => Outcome::Fail { code: FAIL_CODE },
                }
            })
        }
    }
}

/// The boot error for a loop name that is already taken.
fn already_running(name: &'static str) -> impl FnOnce(AlreadyRunning) -> String {
    move |_| format!("{name} is already running")
}

/// The provider cache sweep's loop name.
pub const PROVIDER_CACHE_SWEEP: &str = "provider-cache-sweep";
/// How often rows past their keep time are deleted: once a day, so an idle
/// install's disk is left alone between passes.
pub const PROVIDER_CACHE_SWEEP_EVERY: Duration = Duration::from_secs(24 * 3_600);
/// The wait before the first sweep after a start.
pub const PROVIDER_CACHE_SWEEP_FIRST: Duration = Duration::from_secs(3_600);

/// Start the daily sweep of the provider cache file: rows past their keep
/// time go, then the file's journal is cut back. The first pass runs an
/// hour after start, so boot never pays for it and an install that
/// restarts every night still sweeps.
pub fn spawn_provider_cache_sweep(
    supervisor: &Supervisor,
    cache: ProviderCacheStore,
) -> Result<(), AlreadyRunning> {
    supervisor.periodic(
        PROVIDER_CACHE_SWEEP,
        Schedule::new(PROVIDER_CACHE_SWEEP_EVERY)
            .with_initial_delay(PROVIDER_CACHE_SWEEP_FIRST)
            .with_jitter(Duration::from_secs(60))
            .with_jittered_start(),
        FnTick(move |_| {
            let cache = cache.clone();
            async move {
                match cache.sweep().await {
                    Ok(swept) => {
                        tracing::debug!(swept, "provider cache swept");
                        Ok(Next::Continue)
                    }
                    // The cache is off for this run: nothing to sweep.
                    Err(CacheError::Off) => Ok(Next::Finish),
                    Err(error) => Err(TickError::new(
                        "PROVIDER_CACHE_SWEEP_FAILED",
                        error.to_string(),
                    )),
                }
            }
        }),
    )
}

/// Start the sound analysis loop over the library's service and wakeups,
/// waiting while `transcodes` (media's count of running ffmpeg jobs) is
/// above zero. It starts here, where both areas are in hand: the library
/// sits below media and cannot ask it.
pub fn spawn_sound_analysis(
    supervisor: &Supervisor,
    library: &droppedneedle_library::wiring::LibraryServices,
    transcodes: impl Fn() -> usize + Send + Sync + 'static,
) -> Result<(), AlreadyRunning> {
    droppedneedle_library::sound::spawn_on(
        supervisor,
        library.sound.clone(),
        droppedneedle_sound::MusicnnEngine::new(),
        &library.setup.wakeups,
        move || transcodes() > 0,
    )
}
