//! One pass of every step, and the loop that runs it on the supervisor.

use std::sync::Arc;
use std::time::Duration;

use super::poll::PollCause;
use super::{DOWNLOAD_LANDINGS_JOB, DOWNLOAD_WORKER_JOB, DownloadWorker, Pass, WORKER_INTERVAL};
use crate::downloads::watchdog::Watchdog;
use droppedneedle_kernel::jobs::{
    AlreadyRunning, Next, Schedule, Supervisor, Tick, TickCtx, TickResult,
};

/// Orphan sweep runs every Nth pass (hourly at the 30s cadence).
const ORPHAN_EVERY_NTH_PASS: u64 = 120;

/// A burst of file events adds at most one client status round per five seconds.
const COMPLETION_POLL_GAP: Duration = Duration::from_secs(5);

/// Run the worker on the supervisor: a pass at once, then one on every
/// wake and at least every [`WORKER_INTERVAL`]. At shutdown the landings it
/// started finish within the grace, under [`DOWNLOAD_LANDINGS_JOB`].
pub fn spawn_download_worker(
    worker: Arc<DownloadWorker>,
    supervisor: &Supervisor,
) -> Result<(), AlreadyRunning> {
    let mut wake = worker.wake.subscribe();
    wake.mark_changed();
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    supervisor.on_wakeup(
        DOWNLOAD_WORKER_JOB,
        wake,
        Schedule::new(WORKER_INTERVAL),
        WorkerTick {
            worker: Arc::clone(&worker),
            gate: Arc::clone(&gate),
            pass: 0,
        },
    )?;
    supervisor.one_shot(DOWNLOAD_LANDINGS_JOB, move |ctx| async move {
        loop {
            tokio::select! {
                biased;
                () = ctx.token().cancelled() => break,
                () = worker.client_finished.notified() => {}
            }
            if let Some(pass) = worker.prepare_pass().await
                && pass.library.is_none()
            {
                worker
                    .poll_transfers(&pass, PollCause::ClientFinished)
                    .await;
            }
            // Notify retains one signal that arrives during a poll or its cooldown.
            if !ctx.sleep(COMPLETION_POLL_GAP).await {
                break;
            }
        }
        // A pass still running may start a landing: wait for it first.
        let _pass = gate.lock().await;
        worker.wait_for_landings().await;
        Ok(())
    })
}

/// One worker pass. The gate keeps a pass and the shutdown wait for
/// landings apart, so no landing starts after that wait began.
struct WorkerTick {
    worker: Arc<DownloadWorker>,
    gate: Arc<tokio::sync::Mutex<()>>,
    pass: u64,
}

impl Tick for WorkerTick {
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        let _pass = self.gate.lock().await;
        if ctx.token().is_cancelled() {
            return Ok(Next::Finish);
        }
        self.worker.run_once(self.pass).await;
        self.pass = self.pass.wrapping_add(1);
        Ok(Next::Continue)
    }
}

impl DownloadWorker {
    /// Run every steady-state pass once, in order. The orphan sweep and the
    /// settling of stale failures only run when `pass` hits its hourly slot.
    /// Landings the poll pass starts run on their own tasks;
    /// [`Self::wait_for_landings`] awaits them.
    pub async fn run_once(self: &Arc<Self>, pass: u64) {
        let Some(mut pass_ctx) = self.prepare_pass().await else {
            return;
        };
        let polled = self.poll_pass(&pass_ctx).await;
        let enqueued = self.enqueue_pass(&pass_ctx, &polled).await;
        if enqueued > 0 {
            pass_ctx.now = self.now_unix_f64();
            let _ = self.poll_pass(&pass_ctx).await;
        }
        self.retry_pass(&pass_ctx).await;
        self.cleanup_pass(&pass_ctx).await;
        if pass.is_multiple_of(ORPHAN_EVERY_NTH_PASS) {
            self.release_kept(&pass_ctx).await;
            self.orphan_pass(&pass_ctx).await;
            self.settle_pass(&pass_ctx).await;
        }
    }

    async fn prepare_pass(&self) -> Option<Pass> {
        let config = self.settings.config()?;
        let library = {
            // Both jobs can wake together. A second caller must see the mount
            // probe's answer before it decides whether a transfer may land.
            let _poll = self.poll_gate.lock().await;
            self.check_library().await
        };
        self.note_library_wait(library.as_ref());
        // Read the revision before resolving sources so a concurrent save cannot
        // stamp a newer revision onto candidates gathered under older sources.
        let policy_revision = self.policy_revision();
        Some(Pass {
            library,
            watchdog: Watchdog::new(config.watchdog.clone()),
            sources: self.settings.sources(),
            policy_revision,
            config,
            now: self.now_unix_f64(),
        })
    }
}
