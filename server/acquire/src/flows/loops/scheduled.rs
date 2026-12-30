//! Zero-polling release-day scheduler for pre-requested upcoming albums.
//!
//! Runs on [`Supervisor::on_wakeup`] with `Schedule::new(Duration::MAX)`: when
//! no scheduled requests exist, the loop sleeps on `std::future::pending()`
//! (zero idle ticks, zero CPU, zero SQLite reads or writes) until woken by
//! `RequestsState::scheduled_wake`. When future rows exist, it wakes once per
//! day at most (capped at 24h for NTP/wall-clock resilience) and admits due
//! rows in bounded 50-row batches on release day (`00:00 UTC`).

use std::sync::Arc;
use std::time::Duration;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::jobs::{
    AlreadyRunning, Next, Schedule, Supervisor, Tick, TickCtx, TickError, TickResult,
};
use tokio::sync::watch;

use super::epoch;
use crate::requests::service::{RequestsService, parse_utc_midnight, today_utc};

/// Registry name for the scheduled-requests loop.
pub const SCHEDULED_REQUESTS_JOB: &str = "scheduled-requests";
/// Maximum sleep ceiling when future scheduled requests exist (24h cap for
/// wall-clock step / NTP resilience).
const MAX_WAIT_SECS: u64 = 86_400;
/// Maximum due rows admitted per tick turn to keep writer-lane turns short.
const DUE_BATCH_LIMIT: usize = 50;
/// Backoff when a due row could not be cleared in a single turn.
const RETRY_WAIT_SECS: u64 = 60;

/// Dependencies for the scheduled-requests loop.
pub struct ScheduledDeps {
    /// Request ledger & admission service.
    pub requests: Arc<RequestsService>,
    /// Clock used to compute UTC today and sleep durations.
    pub clock: Arc<dyn Clock>,
}

/// Supervisor tick driving [`scheduled_tick`].
pub struct ScheduledTick {
    deps: Arc<ScheduledDeps>,
}

impl ScheduledTick {
    /// Wrap dependencies into a supervisor [`Tick`].
    pub fn new(deps: Arc<ScheduledDeps>) -> Self {
        Self { deps }
    }
}

impl Tick for ScheduledTick {
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        if ctx.token().is_cancelled() {
            return Ok(Next::Finish);
        }
        scheduled_tick(&self.deps).await
    }
}

/// Run one pass of the release-day scheduler:
/// - If no active scheduled rows exist, returns [`Next::Continue`] so
///   [`Supervisor::on_wakeup`] parks with zero timers and zero SQLite work.
/// - If rows are due (`scheduled_for <= today_utc`), admits up to
///   [`DUE_BATCH_LIMIT`] rows and yields [`Next::After(Duration::ZERO)`] if
///   more due rows remain.
/// - If the earliest scheduled row is still in the future, returns
///   [`Next::After`] until its `00:00:00 UTC` release midnight, capped at 24h.
pub async fn scheduled_tick(deps: &ScheduledDeps) -> TickResult {
    let now_unix = deps.clock.now_unix();
    let now_u64 = epoch(now_unix);
    let today = today_utc(now_unix);

    let Some(min_date) = deps
        .requests
        .next_scheduled_date()
        .await
        .map_err(|error| TickError::new("SCHEDULED_READ_FAILED", format!("{error:?}")))?
    else {
        return Ok(Next::Continue);
    };

    let next_date = if min_date.as_str() <= today.as_str() {
        let processed = deps
            .requests
            .start_due_scheduled(&today, now_u64, DUE_BATCH_LIMIT)
            .await
            .map_err(|error| TickError::new("SCHEDULED_ADMIT_FAILED", format!("{error:?}")))?;
        let remaining = deps
            .requests
            .next_scheduled_date()
            .await
            .map_err(|error| TickError::new("SCHEDULED_READ_FAILED", format!("{error:?}")))?;
        match remaining {
            None => return Ok(Next::Continue),
            Some(date) if date.as_str() <= today.as_str() => {
                let delay = if processed > 0 {
                    Duration::ZERO
                } else {
                    Duration::from_secs(RETRY_WAIT_SECS)
                };
                return Ok(Next::After(delay));
            }
            Some(date) => date,
        }
    } else {
        min_date
    };

    let wait_secs = parse_utc_midnight(&next_date)
        .map(|target_unix| target_unix.saturating_sub(now_unix).max(1) as u64)
        .unwrap_or(MAX_WAIT_SECS)
        .min(MAX_WAIT_SECS);
    Ok(Next::After(Duration::from_secs(wait_secs)))
}

/// Spawn the zero-polling scheduled-requests loop on `supervisor`.
pub fn spawn_scheduled_requests_loop(
    supervisor: &Supervisor,
    wake: watch::Receiver<u64>,
    deps: Arc<ScheduledDeps>,
) -> Result<(), AlreadyRunning> {
    supervisor.on_wakeup(
        SCHEDULED_REQUESTS_JOB,
        wake,
        Schedule::new(Duration::MAX),
        ScheduledTick::new(deps),
    )
}
