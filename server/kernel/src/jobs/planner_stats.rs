//! Planner statistics loop: every ten minutes, start a pass of
//! [`crate::db::analyze`] when the statistics are stale, or go on with a
//! paused one.
//!
//! A pass reads every index once, which on a slow disk takes many minutes,
//! so the tick beats its heart before each step and stops between steps
//! when the loop is stopped. A failed check fails the tick, so the loop
//! backs off until checks succeed again.

use crate::db::analyze::{AnalyzeService, CHECK_INTERVAL};

use super::schedule::Schedule;
use super::supervisor::{AlreadyRunning, FnTick, Next, Supervisor, TickCtx, TickError};

/// Loop name.
pub const JOB_NAME: &str = "planner-statistics";

/// Row code of a failed check.
pub const FAILED: &str = "PLANNER_STATS_FAILED";

/// Default pacing: a check every ten minutes, the first at boot.
pub fn default_schedule() -> Schedule {
    Schedule::new(CHECK_INTERVAL)
}

/// Start the loop: a check at once, then one per schedule turn.
pub fn spawn_on(
    supervisor: &Supervisor,
    service: AnalyzeService,
    schedule: Schedule,
) -> Result<(), AlreadyRunning> {
    supervisor.periodic(
        JOB_NAME,
        schedule,
        FnTick(move |ctx: TickCtx| {
            let service = service.clone();
            async move {
                let keep_going = || {
                    ctx.heartbeat();
                    !ctx.token().is_cancelled()
                };
                service
                    .run_if_due(&keep_going)
                    .await
                    .map(|_| Next::Continue)
                    .map_err(|error| {
                        TickError::new(
                            FAILED,
                            format!("planner statistics refresh failed: {error}"),
                        )
                    })
            }
        }),
    )
}
