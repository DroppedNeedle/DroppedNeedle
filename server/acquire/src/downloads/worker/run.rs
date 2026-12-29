//! The two loops on the supervisor: the worker pass and the poll rounds.

use std::sync::Arc;
use std::time::Duration;

use super::cleanup::CLEANUP_HEALTH_SERVICE;
use super::{
    ACTIVE_WORKER_INTERVAL, DOWNLOAD_LANDINGS_JOB, DOWNLOAD_POLL_JOB, DOWNLOAD_WORKER_JOB,
    DownloadWorker, LIVE_POLL_INTERVAL, WORKER_INTERVAL,
};
use crate::downloads::state::TaskStatus;
use droppedneedle_kernel::jobs::{
    AlreadyRunning, Next, Schedule, Supervisor, Tick, TickCtx, TickResult, Wakeups,
};

/// Orphan sweep cadence for deterministic [`DownloadWorker::work_once`] passes
/// used by integration tests.
const ORPHAN_EVERY_NTH_PASS: u64 = 120;

/// Elapsed-time cadence for hourly maintenance in the supervised worker loop.
const HOURLY_INTERVAL_SECONDS: f64 = 3600.0;

/// Result of one worker pass: downloads started and the next idle wait cap.
pub(crate) struct WorkOutcome {
    enqueued: usize,
    pub(crate) next: Next,
}

/// Run the worker on the supervisor: a pass at once, then one on every
/// wake or settings change and at least every [`WORKER_INTERVAL`]. Beside it
/// the poll job runs a round whenever it is woken, at most every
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
    let notices = worker.settings.notices();
    supervisor.on_wakeups(
        DOWNLOAD_WORKER_JOB,
        Wakeups::new(vec![wake], notices),
        Schedule::new(WORKER_INTERVAL),
        WorkerTick {
            worker: Arc::clone(&worker),
            last_hourly_at: None,
        },
    )?;
    // Not marked changed: the first worker pass checks the library folder
    // when work exists, then wakes this job if anything downloads.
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

/// One worker pass driven by elapsed kernel clock time for hourly sweeps.
struct WorkerTick {
    worker: Arc<DownloadWorker>,
    last_hourly_at: Option<f64>,
}

impl Tick for WorkerTick {
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        if ctx.token().is_cancelled() {
            return Ok(Next::Finish);
        }
        let now = self.worker.now_unix_f64();
        let (run_hourly, run_leftover) = match self.last_hourly_at {
            None => (true, false),
            Some(last) if now - last >= HOURLY_INTERVAL_SECONDS || now < last => (true, true),
            Some(_) => (false, false),
        };
        if run_hourly {
            self.last_hourly_at = Some(now);
        }
        let outcome = self.worker.work_pass(run_hourly, run_leftover).await;
        Ok(outcome.next)
    }
}

/// Earliest wake delay for upcoming deferred cleanup or auto-retry work.
fn next_due_wake(now: f64, next_cleanup_at: Option<f64>, next_retry_at: Option<f64>) -> Next {
    let earliest = match (next_cleanup_at, next_retry_at) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let Some(at) = earliest else {
        return Next::Continue;
    };
    let secs = (at - now).max(1.0);
    let delay = Duration::from_secs_f64(secs);
    if delay < WORKER_INTERVAL {
        Next::After(delay)
    } else {
        Next::Continue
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
        let run_hourly = pass.is_multiple_of(ORPHAN_EVERY_NTH_PASS);
        let run_leftover = run_hourly && pass > 0;
        self.work_pass(run_hourly, run_leftover).await.enqueued
    }

    /// Internal worker pass shared by `WorkerTick` and `work_once`.
    /// When truly idle (no active tasks, no due cleanup, no due retry, no
    /// active `LibraryWait`), skips `check_library()` (0 NAS probes) and
    /// `CLAIM_CLEANUP` (0 writer-lane writes).
    pub(crate) async fn work_pass(
        self: &Arc<Self>,
        run_hourly: bool,
        run_leftover: bool,
    ) -> WorkOutcome {
        // Settings that do not read stop the whole pass: nothing starts,
        // lands or fails over until they are saved again.
        let Some(config) = self.settings.config() else {
            return WorkOutcome {
                enqueued: 0,
                next: Next::Continue,
            };
        };
        let now = self.now_unix_f64();
        let Some(pending) = self
            .read_step("downloads.pending_work", move |store| {
                store.pending_work(now)
            })
            .await
        else {
            return WorkOutcome {
                enqueued: 0,
                next: Next::After(ACTIVE_WORKER_INTERVAL),
            };
        };
        let (has_due_retry, next_retry_at) = if config.retry.auto_retry_max() > 0 {
            let max = i64::from(config.retry.auto_retry_max());
            match self.journal.read_retryable(max).await {
                Ok(rows) => {
                    let mut has_due = false;
                    let mut earliest: Option<f64> = None;
                    for task in &rows {
                        let anchor = task.completed_at.unwrap_or(task.updated_at);
                        if let Some(at) = config.retry.next_retry_at(
                            u32::try_from(task.retry_count.max(0)).unwrap_or(u32::MAX),
                            anchor,
                            task.status.as_str(),
                            task.outcome_code,
                            task.origin,
                        ) {
                            if at <= now {
                                has_due = true;
                            } else {
                                earliest = Some(earliest.map_or(at, |cur| cur.min(at)));
                            }
                        }
                    }
                    (has_due, earliest)
                }
                Err(error) => {
                    tracing::warn!(%error, "retryable download read failed");
                    (false, None)
                }
            }
        } else {
            (false, None)
        };
        let recovering_library = self.library_wait().is_some();
        let needs_library_check = pending.has_active || has_due_retry || recovering_library;
        let library = if needs_library_check {
            let wait = self.check_library().await;
            self.note_library_wait(wait.as_ref());
            wait
        } else {
            None
        };

        if !pending.has_active && !pending.has_due_cleanup && !has_due_retry && !run_hourly {
            if pending.has_cleanup_warning {
                self.report_cleanup_health().await;
            } else {
                self.health.heal(CLEANUP_HEALTH_SERVICE);
            }
            return WorkOutcome {
                enqueued: 0,
                next: next_due_wake(now, pending.next_cleanup_at, next_retry_at),
            };
        }

        let mut pass_ctx = self.pass(config, library);
        if pending.has_active {
            self.resume_pass(&pass_ctx).await;
            self.give_way_pass(&pass_ctx).await;
        }
        if pending.has_due_cleanup {
            self.cleanup_pass(&pass_ctx).await;
        } else if pending.has_cleanup_warning {
            self.report_cleanup_health().await;
        } else {
            self.health.heal(CLEANUP_HEALTH_SERVICE);
        }
        let enqueued = if pending.has_active {
            self.enqueue_pass(&pass_ctx).await
        } else {
            0
        };
        if has_due_retry {
            pass_ctx.now = self.now_unix_f64();
            self.retry_pass(&pass_ctx).await;
        }
        if run_hourly {
            pass_ctx.now = self.now_unix_f64();
            self.release_kept(&pass_ctx).await;
            self.orphan_pass(&pass_ctx).await;
            if run_leftover {
                self.leftover_pass(&pass_ctx).await;
            }
            self.settle_pass(&pass_ctx).await;
        }

        let next = if pending.has_active || enqueued > 0 || has_due_retry {
            Next::After(ACTIVE_WORKER_INTERVAL)
        } else if pending.has_due_cleanup || run_hourly {
            let after = self.now_unix_f64();
            match self
                .read_step("downloads.pending_work", move |store| {
                    store.pending_work(after)
                })
                .await
            {
                None => Next::After(ACTIVE_WORKER_INTERVAL),
                Some(p) if p.has_active || p.has_due_cleanup => Next::After(ACTIVE_WORKER_INTERVAL),
                Some(p) => next_due_wake(after, p.next_cleanup_at, next_retry_at),
            }
        } else {
            next_due_wake(self.now_unix_f64(), pending.next_cleanup_at, next_retry_at)
        };
        WorkOutcome { enqueued, next }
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
