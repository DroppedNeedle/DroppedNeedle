//! The sound analysis loop on the supervisor.
//!
//! It is started by the server's builder, which has both the library and
//! media's transcode count in hand, and hands that count in as `busy`.

use std::time::Duration;

use droppedneedle_kernel::jobs::schedule::SplitMix64;
use droppedneedle_kernel::jobs::{
    AlreadyRunning, Next, Schedule, Supervisor, TickCtx, TickError, TickResult, Wakeups,
};
use tokio::runtime::Handle;

use super::{PACE, SoundAnalysis, SoundEngine, SoundError, Sweep};
use crate::scan::watcher::WorkWakeups;

/// The loop's name on the supervisor, as the admin jobs view shows it.
pub const SOUND_JOB: &str = "library-sound-analysis";

/// Idle ceiling for the loop when caught up or off: wakes immediately on
/// scan/publish wakeups or sound settings changes, and caps its next wait to
/// the exact remaining `IDLE_EVICT` window whenever a search index is loaded.
const DONE_RECHECK: Duration = Duration::from_secs(600);
/// Shorter recheck cadence while an active pass is held back by a scan,
/// transcode, loudness backlog, or missing library folder.
const HELD_BACK_RECHECK: Duration = Duration::from_secs(30);
const FIRST: Duration = Duration::from_secs(60);
const JITTER: Duration = Duration::from_secs(5);
const BUSY_RETRY: Duration = Duration::from_secs(5);
const BUSY_CAP: Duration = Duration::from_secs(300);
/// Row code of a pass that failed.
const SOUND_FAILED: &str = "SOUND_ANALYSIS_FAILED";
/// Row code of a pass that panicked.
const SOUND_PANICKED: &str = "SOUND_ANALYSIS_PANICKED";

/// Start the loop. `engine` works out each file's sound; `busy` answers
/// true while someone plays through a transcode, and the loop waits then.
pub fn spawn_on(
    supervisor: &Supervisor,
    analysis: SoundAnalysis,
    engine: impl SoundEngine + 'static,
    wakeups: &WorkWakeups,
    busy: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<(), AlreadyRunning> {
    let mut asked = wakeups.subscribe(crate::loudness::WAKEUP);
    asked.mark_changed();
    let settings_wake = analysis.settings.subscribe();
    supervisor.on_wakeups_blocking(
        SOUND_JOB,
        Wakeups::new(vec![asked], vec![settings_wake]),
        Schedule::new(DONE_RECHECK)
            .with_initial_delay(FIRST)
            .with_jitter(JITTER)
            .with_backoff(BUSY_RETRY, BUSY_CAP),
        tick(analysis, engine, wakeups.clone(), Handle::current(), busy),
    )
}

/// One turn: a pass, unless the last one found nothing to do and nothing
/// has changed since. A busy database is no failure: the turn waits a few
/// seconds, keeps the results it holds and asks for the next turn.
fn tick(
    analysis: SoundAnalysis,
    mut engine: impl SoundEngine + 'static,
    wakeups: WorkWakeups,
    handle: Handle,
    busy: impl Fn() -> bool + Send + Sync + 'static,
) -> impl FnMut(&TickCtx) -> TickResult + Send + 'static {
    let mut sweep = Sweep::default();
    let mut settings = analysis.settings.subscribe();
    let mut finished: Option<(u64, std::time::Instant)> = None;
    let mut tags_synced = false;
    move |ctx| {
        let idle_next = |evict_in: Option<Duration>| match evict_in {
            Some(remaining) => Next::After(remaining.max(Duration::from_secs(1))),
            None => Next::Continue,
        };
        let evict_in = analysis.search().evict_if_idle(std::time::Instant::now());
        let woken = wakeups.revision(crate::loudness::WAKEUP);
        let changed = settings.has_changed().unwrap_or(true);
        settings.mark_unchanged();
        let stop = ctx.token();
        let heartbeat = || ctx.heartbeat();
        if changed {
            tags_synced = false;
        }
        if !tags_synced {
            match analysis.backfill_curated_tags(&|| stop.is_cancelled(), &heartbeat) {
                Ok(_) if !stop.is_cancelled() => tags_synced = true,
                Ok(_) => {}
                Err(SoundError::Busy(cause)) => {
                    tracing::info!(%cause, "curated sound tag backfill waits: the database is busy");
                }
                Err(error) => return Err(TickError::new(SOUND_FAILED, error)),
            }
        }
        if !changed
            && finished.is_some_and(|(at, when)| at == woken && when.elapsed() < DONE_RECHECK)
        {
            return Ok(idle_next(evict_in));
        }
        let rest = |wait: Duration| {
            ctx.heartbeat();
            matches!(
                droppedneedle_kernel::db::block_on(&handle, "library_sound_rest", ctx.sleep(wait)),
                Ok(true)
            )
        };
        let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            analysis.pass_inner(
                &mut sweep,
                &mut engine,
                &PACE,
                &|| stop.is_cancelled(),
                &busy,
                &rest,
                &heartbeat,
                true,
            )
        }))
        .map_err(|_| TickError::new(SOUND_PANICKED, "sound analysis pass panicked"))?;
        finished = None;
        match pass {
            Ok(report) => {
                if report.finished && report.held_back.is_none() {
                    finished = Some((woken, std::time::Instant::now()));
                }
                let evict_in = analysis.search().evict_if_idle(std::time::Instant::now());
                if report.held_back.is_some() {
                    let delay = evict_in.map_or(HELD_BACK_RECHECK, |rem| {
                        HELD_BACK_RECHECK.min(rem.max(Duration::from_secs(1)))
                    });
                    Ok(Next::After(delay))
                } else {
                    Ok(idle_next(evict_in))
                }
            }
            Err(SoundError::Busy(cause)) => {
                tracing::info!(%cause, "sound analysis waits: the database is busy");
                let jitter =
                    SplitMix64::new(SplitMix64::seed_from_time()).below_duration(BUSY_RETRY);
                Ok(Next::After(BUSY_RETRY + jitter))
            }
            Err(error) => Err(TickError::new(SOUND_FAILED, error)),
        }
    }
}
