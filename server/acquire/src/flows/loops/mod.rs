//! The acquire flow loops: wanted watcher, follow poll, upgrade sweep,
//! request-status sweep and store prune.
//!
//! Each loop is a `*_tick` function that runs one pass at an explicit
//! `now`, so tests call it directly, plus a `spawn_*` function that runs it
//! on the loop supervisor under its job name. The supervisor owns the
//! waiting, jitter, liveness rows and stop; every wake runs a pass.
//!
//! The wanted and follow loops spread each wait over 0.8 to 1.2 of the
//! interval; the sync and prune loops wait the exact interval.

mod follow;
mod scheduled;
mod sweep_sync_prune;
mod wanted;

pub use follow::{FollowDeps, FollowSummary, follow_tick};
pub use scheduled::{
    SCHEDULED_REQUESTS_JOB, ScheduledDeps, ScheduledTick, scheduled_tick,
    spawn_scheduled_requests_loop,
};
pub use sweep_sync_prune::{
    PruneDeps, PruneSettings, PruneSummary, SweepDeps, SweepSummary, SyncDeps, SyncSummary,
    prune_tick, prune_tick_with_cancel, sweep_tick, sync_tick,
};
pub use wanted::{
    QUIET_DOUBLING_STREAK, WantedDeps, WantedSettings, WantedSummary, WatchDate, interval_seconds,
    wanted_tick, watch_date,
};

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::jobs::{
    AlreadyRunning, Next, Schedule, Supervisor, Tick, TickCtx, TickError, TickResult,
};

use super::stores::UpgradePolicy;

/// Wanted-watcher sweep cadence in seconds.
pub const WANTED_INTERVAL: Duration = Duration::from_secs(900);
/// Wanted-watcher startup delay in seconds.
pub const WANTED_INITIAL_DELAY: Duration = Duration::from_secs(240);
/// How long a watch waits for MusicBrainz before it is tried again.
const UNREAD_RETRY: Duration = Duration::from_secs(86_400);
/// Follow poll wake-up cadence in seconds;
/// each wake polls only the artists that are due.
pub const FOLLOW_INTERVAL: Duration = Duration::from_secs(60);
/// Follow poll startup delay in seconds.
pub const FOLLOW_INITIAL_DELAY: Duration = Duration::from_secs(300);
/// Follow poll due-driven cap: provider work happens only for due artists,
/// at most this many per tick.
pub const FOLLOW_MAX_ARTISTS_PER_TICK: usize = 10;
/// How long after a successful poll an artist is due again: a day.
pub const FOLLOW_ARTIST_REPOLL: Duration = Duration::from_secs(86_400);
/// How long after a failed poll an artist is tried again.
pub const FOLLOW_ARTIST_RETRY: Duration = Duration::from_secs(3_600);
/// Upgrade-scan startup delay in seconds.
pub const UPGRADE_INITIAL_DELAY: Duration = Duration::from_secs(900);
/// Request-status-sweep cadence in seconds.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(60);
/// Status-sweep startup delay in seconds.
pub const SYNC_INITIAL_DELAY: Duration = Duration::from_secs(15);

/// Registry name for the wanted-watcher loop.
pub const WANTED_JOB: &str = "wanted-watcher";
/// Registry name for the follow new-release poll.
pub const FOLLOW_JOB: &str = "follow-new-release-poll";
/// Registry name for the background upgrade scan.
pub const UPGRADE_JOB: &str = "background-upgrade-scan";
/// Registry name for the request-status sweep.
pub const SYNC_JOB: &str = "request-status-sync";
/// Registry name for the store prune.
pub const PRUNE_JOB: &str = "store-prune";
/// Store-prune startup delay.
pub const PRUNE_INITIAL_DELAY: Duration = Duration::from_secs(600);
/// How often the prune loop checks whether its configured interval passed.
pub const PRUNE_TICK: Duration = Duration::from_secs(3600);
/// How often the upgrade loop checks whether its configured interval
/// passed; the interval itself is read on every check.
pub const UPGRADE_TICK: Duration = Duration::from_secs(3600);

/// Epoch seconds as the watch store keeps them.
fn epoch(now: i64) -> u64 {
    u64::try_from(now).unwrap_or(0)
}

/// Waits of 0.8 to 1.2 times `base`, drawn fresh each time.
fn spread(base: Duration) -> Schedule {
    Schedule::new(base.mul_f64(0.8)).with_jitter(base.mul_f64(0.4))
}

/// One pass per tick, at the supervisor clock's `now`.
struct PassTick<D, F> {
    clock: Arc<dyn Clock>,
    deps: Arc<D>,
    pass: F,
}

impl<D, F, Fut> Tick for PassTick<D, F>
where
    D: Send + Sync + 'static,
    F: Fn(i64, Arc<D>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    async fn tick(&mut self, _ctx: &TickCtx) -> TickResult {
        (self.pass)(self.clock.now_unix(), Arc::clone(&self.deps)).await;
        Ok(Next::Continue)
    }
}

/// A pass that runs once its configured interval, read on every check, has
/// passed since the last one that finished.
struct IntervalTick<D> {
    clock: Arc<dyn Clock>,
    deps: Arc<D>,
    last: Option<i64>,
}

impl<D> IntervalTick<D> {
    fn new(supervisor: &Supervisor, deps: Arc<D>) -> Self {
        Self {
            clock: Arc::clone(supervisor.clock()),
            deps,
            last: None,
        }
    }

    /// `now` when a pass is due after `hours`, else `None`.
    fn due(&self, hours: u64) -> Option<i64> {
        let now = self.clock.now_unix();
        let interval = i64::try_from(hours.saturating_mul(3600)).unwrap_or(i64::MAX);
        self.last
            .is_none_or(|last| now - last >= interval)
            .then_some(now)
    }
}

impl Tick for IntervalTick<PruneDeps> {
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        let Some(section) = self.deps.settings.read() else {
            return Ok(Next::Continue);
        };
        let hours = PruneSettings::from_section(&section)
            .interval_hours
            .clamp(1, 168);
        let Some(now) = self.due(hours) else {
            return Ok(Next::Continue);
        };
        let summary = prune_tick_with_cancel(now, &self.deps, ctx.token())
            .await
            .map_err(|error| TickError::new("STORE_PRUNE_FAILED", format!("{error:?}")))?;
        self.last = Some(now);
        tracing::info!(?summary, "store prune finished");
        Ok(Next::Continue)
    }
}

impl Tick for IntervalTick<SweepDeps> {
    async fn tick(&mut self, _ctx: &TickCtx) -> TickResult {
        let Some(policy) = self.deps.policy.read() else {
            return Ok(Next::Continue);
        };
        let hours = UpgradePolicy::from_policy(&policy).interval_hours.max(1);
        if self.last.is_none() {
            match self.deps.worklist.newest_upgrade_at().await {
                Ok(last) => self.last = last,
                Err(error) => {
                    tracing::warn!(?error, "upgrade sweep could not read its last run");
                    return Ok(Next::Continue);
                }
            }
        }
        let Some(now) = self.due(hours) else {
            return Ok(Next::Continue);
        };
        self.last = Some(now);
        let summary = sweep_tick(now, &self.deps).await;
        if summary.errors > 0 {
            tracing::warn!(?summary, "upgrade sweep finished with errors");
        }
        Ok(Next::Continue)
    }
}

fn pass_tick<D, F, Fut>(supervisor: &Supervisor, deps: Arc<D>, pass: F) -> PassTick<D, F>
where
    F: Fn(i64, Arc<D>) -> Fut,
{
    PassTick {
        clock: Arc::clone(supervisor.clock()),
        deps,
        pass,
    }
}

/// Run the wanted watcher: a startup delay, then a jittered 15-minute
/// cadence.
pub fn spawn_wanted_loop(
    supervisor: &Supervisor,
    deps: Arc<WantedDeps>,
) -> Result<(), AlreadyRunning> {
    supervisor.periodic(
        WANTED_JOB,
        spread(WANTED_INTERVAL).with_initial_delay(WANTED_INITIAL_DELAY),
        pass_tick(supervisor, deps, |now, deps| async move {
            let summary = wanted_tick(now, &deps).await;
            if summary.errors > 0 {
                tracing::warn!(?summary, "wanted sweep finished with errors");
            }
        }),
    )
}

/// Run the follow new-release poll: a startup delay, then a jittered
/// 1-minute due-driven cadence.
pub fn spawn_follow_loop(
    supervisor: &Supervisor,
    deps: Arc<FollowDeps>,
) -> Result<(), AlreadyRunning> {
    supervisor.periodic(
        FOLLOW_JOB,
        spread(FOLLOW_INTERVAL).with_initial_delay(FOLLOW_INITIAL_DELAY),
        pass_tick(supervisor, deps, |now, deps| async move {
            let summary = follow_tick(now, &deps).await;
            if summary.errors > 0 {
                tracing::warn!(?summary, "follow poll finished with errors");
            }
        }),
    )
}

/// Run the background upgrade sweep: a startup delay, then an hourly check
/// that sweeps once the policy's interval (default 12h) has passed since
/// the last sweep, which a restart reads from the newest upgrade task.
pub fn spawn_sweep_loop(
    supervisor: &Supervisor,
    deps: Arc<SweepDeps>,
) -> Result<(), AlreadyRunning> {
    supervisor.periodic(
        UPGRADE_JOB,
        Schedule::new(UPGRADE_TICK).with_initial_delay(UPGRADE_INITIAL_DELAY),
        IntervalTick::new(supervisor, deps),
    )
}

/// Run the request-status sweep: a startup delay, then a plain 1-minute
/// cadence.
pub fn spawn_sync_loop(supervisor: &Supervisor, deps: Arc<SyncDeps>) -> Result<(), AlreadyRunning> {
    supervisor.periodic(
        SYNC_JOB,
        Schedule::new(SYNC_INTERVAL).with_initial_delay(SYNC_INITIAL_DELAY),
        pass_tick(supervisor, deps, |now, deps| async move {
            let summary = sync_tick(now, &deps).await;
            if summary.errors > 0 {
                tracing::warn!(?summary, "status sweep finished with errors");
            }
        }),
    )
}

/// Run the store prune: a startup delay, then an hourly check that prunes
/// once the configured interval has passed.
pub fn spawn_prune_loop(
    supervisor: &Supervisor,
    deps: Arc<PruneDeps>,
) -> Result<(), AlreadyRunning> {
    supervisor.periodic(
        PRUNE_JOB,
        Schedule::new(PRUNE_TICK).with_initial_delay(PRUNE_INITIAL_DELAY),
        IntervalTick::new(supervisor, deps),
    )
}

#[cfg(test)]
mod tests {
    use super::{QUIET_DOUBLING_STREAK, interval_seconds};

    /// A release's age picks its recheck band from the start of its
    /// partial date; a date that does not exist reads as unknown, so old.
    #[test]
    fn release_age_picks_the_recheck_band() {
        const DAY: i64 = 86_400;
        // 2026-03-11T00:00:00Z.
        let now = 1_773_187_200;
        assert_eq!(interval_seconds(Some("2026-03-01"), 0, now), 2 * DAY);
        assert_eq!(interval_seconds(Some("2026-01"), 0, now), 4 * DAY);
        assert_eq!(interval_seconds(Some("2025-06-01"), 0, now), 7 * DAY);
        assert_eq!(interval_seconds(Some("2026"), 0, now), 4 * DAY);
        assert_eq!(interval_seconds(Some("2026-02-30"), 0, now), 14 * DAY);
        assert_eq!(
            interval_seconds(Some("1999"), QUIET_DOUBLING_STREAK, now),
            28 * DAY
        );
    }
}
