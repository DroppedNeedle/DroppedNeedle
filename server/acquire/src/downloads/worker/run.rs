//! The two loops on the supervisor: the worker pass and the poll rounds.

use std::sync::Arc;
use std::time::Duration;

use super::{
    DOWNLOAD_LANDINGS_JOB, DOWNLOAD_POLL_JOB, DOWNLOAD_WORKER_JOB, DownloadWorker,
    LIVE_POLL_INTERVAL, WORKER_INTERVAL,
};
use crate::downloads::state::TaskStatus;
use droppedneedle_kernel::jobs::{
    AlreadyRunning, Next, Schedule, Supervisor, Tick, TickCtx, TickResult,
};

/// Orphan sweep runs every Nth pass (hourly at the 30s cadence).
const ORPHAN_EVERY_NTH_PASS: u64 = 120;

/// Run the worker on the supervisor: a pass at once, then one on every
/// wake and at least every [`WORKER_INTERVAL`]. Beside it the poll job
/// runs a round whenever it is woken, at most every
/// [`LIVE_POLL_INTERVAL`], and keeps itself awake while anything
/// downloads; it has no timer of its own, so nothing wakes it while
/// nothing downloads. At shutdown the landing list closes and the
/// landings already started finish within the grace, under
/// [`DOWNLOAD_LANDINGS_JOB`].
pub fn spawn_download_worker(
    worker: Arc<DownloadWorker>,
    supervisor: &Supervisor,
) -> Result<(), AlreadyRunning> {
    let mut wake = worker.journal.worker_wakes();
    wake.mark_changed();
    supervisor.on_wakeup(
        DOWNLOAD_WORKER_JOB,
        wake,
        Schedule::new(WORKER_INTERVAL),
        WorkerTick {
            worker: Arc::clone(&worker),
            pass: 0,
        },
    )?;
    // Not marked changed: the first worker pass checks the library folder,
    // then wakes this job if anything downloads.
    supervisor.on_wakeup(
        DOWNLOAD_POLL_JOB,
        worker.poll_wake.subscribe(),
        Schedule::new(Duration::MAX).with_min_delay(LIVE_POLL_INTERVAL),
        PollTick {
            worker: Arc::clone(&worker),
        },
    )?;
    supervisor.one_shot(DOWNLOAD_LANDINGS_JOB, move |ctx| async move {
        ctx.token().cancelled().await;
        worker.close_landings();
        worker.wait_for_landings().await;
        Ok(())
    })
}

/// One worker pass.
struct WorkerTick {
    worker: Arc<DownloadWorker>,
    pass: u64,
}

impl Tick for WorkerTick {
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        if ctx.token().is_cancelled() {
            return Ok(Next::Finish);
        }
        self.worker.work_once(self.pass).await;
        self.pass = self.pass.wrapping_add(1);
        Ok(Next::Continue)
    }
}

/// One poll round; a round that should run again soon wakes the next.
struct PollTick {
    worker: Arc<DownloadWorker>,
}

impl Tick for PollTick {
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        if ctx.token().is_cancelled() {
            return Ok(Next::Finish);
        }
        if self.worker.poll_once().await {
            self.worker.wake_poll();
        }
        Ok(Next::Continue)
    }
}

impl DownloadWorker {
    /// Run one worker pass and the polls around it, one after the other:
    /// a poll round, the pass, and another round when the pass started a
    /// download. As in the jobs, no round runs before a library folder
    /// check. Landings run on their own tasks; [`Self::wait_for_landings`]
    /// awaits them.
    pub async fn run_once(self: &Arc<Self>, pass: u64) {
        self.check_library().await;
        self.poll_once().await;
        if self.work_once(pass).await > 0 {
            self.poll_once().await;
        }
    }

    /// One worker pass: every step but polling, in order. The orphan sweep
    /// and the settling of stale failures only run when `pass` hits its
    /// hourly slot. Answers how many downloads it started.
    pub async fn work_once(self: &Arc<Self>, pass: u64) -> usize {
        // Settings that do not read stop the whole pass: nothing starts,
        // lands or fails over until they are saved again.
        let Some(config) = self.settings.config() else {
            return 0;
        };
        let library = self.check_library().await;
        self.note_library_wait(library.as_ref());
        let mut pass_ctx = self.pass(config, library);
        self.resume_pass(&pass_ctx).await;
        self.give_way_pass(&pass_ctx).await;
        self.cleanup_pass(&pass_ctx).await;
        let enqueued = self.enqueue_pass(&pass_ctx).await;
        pass_ctx.now = self.now_unix_f64();
        self.retry_pass(&pass_ctx).await;
        if pass.is_multiple_of(ORPHAN_EVERY_NTH_PASS) {
            self.release_kept(&pass_ctx).await;
            self.orphan_pass(&pass_ctx).await;
            if pass > 0 {
                self.leftover_pass(&pass_ctx).await;
            }
            self.settle_pass(&pass_ctx).await;
        }
        enqueued
    }

    /// One poll round over every `downloading` task, with the library
    /// folder answer the last worker pass found. Answers whether another
    /// round should follow soon: something downloads and the folder can
    /// take finished files, or the read failed (it is no answer that
    /// nothing downloads). Nothing downloading means no probe and no
    /// writes.
    pub async fn poll_once(self: &Arc<Self>) -> bool {
        let Some(config) = self.settings.config() else {
            return false;
        };
        let Some((tasks, attempts)) = self.live_view(&[TaskStatus::Downloading]).await else {
            return true;
        };
        if tasks.is_empty() {
            if let Ok(mut cache) = self.poll_cache.lock() {
                cache.clear();
            }
            return false;
        }
        let pass = self.pass(config, self.library_wait());
        self.poll_pass(&pass, &tasks, attempts).await;
        pass.library.is_none()
    }
}
