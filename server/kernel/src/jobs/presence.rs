//! Now-playing presence loop: fold upstream sessions into one feed.
//!
//! Every [`POLL_INTERVAL`] the loop sweeps stale native sessions, then
//! reconciles each upstream integration (Jellyfin, Navidrome, Plex)
//! independently. A disabled source clears its own sessions; a failing
//! source logs and keeps its last sessions, and never breaks the cycle or the
//! other sources; the sweep failing just logs and carries on. That
//! per-source isolation is the v2 contract from `now_playing_poller.py`,
//! kept verbatim.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use super::BoxFuture;
use super::schedule::Schedule;
use super::supervisor::{
    AlreadyRunning, FnTick, Next, Supervisor, Tick, TickCtx, TickError, TickResult,
};

/// Name of the presence loop.
pub const JOB_NAME: &str = "now-playing-presence";

/// v2 poll cadence, unchanged.
pub const POLL_INTERVAL: Duration = Duration::from_secs(4);

/// Idle sweep cadence when no SSE clients are connected (matches
/// `PRESENCE_TTL_SECS` so expired remote sessions clear promptly without
/// making any upstream HTTP polls).
pub const IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(45);

/// Default spread so presence polls drift against other 4 s timers.
pub const DEFAULT_JITTER: Duration = Duration::from_secs(1);

/// One upstream listening session, mapped into feed shape.
#[derive(Debug, Clone, PartialEq)]
pub struct PresenceSession {
    /// Stable per-source key (`jellyfin:{id}`, `navidrome:{user}:{player}...`,
    /// `plex:{id}`) so reconcile can diff.
    pub key: String,
    /// Who is listening, when the source names them.
    pub user_name: String,
    /// Player or device label.
    pub device_name: String,
    /// Track title; empty means the entry is skipped upstream of here.
    pub track_name: String,
    /// Track artist, empty when unknown.
    pub artist_name: String,
    /// Album title, when the source reports one.
    pub album_name: Option<String>,
    /// Cover URL in feed space (Navidrome entries point at the cover route).
    pub cover_url: String,
    /// True when paused (Navidrome never reports pause, so always false).
    pub is_paused: bool,
    /// Playback position in milliseconds.
    pub progress_ms: i64,
    /// Track length in milliseconds.
    pub duration_ms: i64,
}

/// Which upstream integrations are currently feeding presence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceStatus {
    /// Jellyfin sessions enabled.
    pub jellyfin: bool,
    /// Navidrome now-playing enabled.
    pub navidrome: bool,
    /// Plex sessions enabled.
    pub plex: bool,
}

/// The presence feed itself: stale-session sweep plus per-source reconcile.
pub trait PresenceStore: Send + Sync + 'static {
    /// Drop expired native and compat sessions.
    fn sweep(&self) -> BoxFuture<'_, ()>;
    /// Replace one source's sessions with the freshly polled ones.
    fn reconcile(&self, source: &str, sessions: Vec<PresenceSession>) -> BoxFuture<'_, ()>;
    /// Whether any client is actively watching live presence updates.
    /// Defaults to `true` for test stores that do not track SSE clients.
    fn has_watchers(&self) -> bool {
        true
    }
    /// Optional wakeup channel fired when a new SSE client connects.
    fn watcher_arrivals(&self) -> Option<watch::Receiver<u64>> {
        None
    }
}

/// Upstream integrations behind one seam.
pub trait PresenceSources: Send + Sync + 'static {
    /// Current enablement per source, re-read every cycle.
    fn status(&self) -> BoxFuture<'_, SourceStatus>;
    /// Current Jellyfin sessions, mapped. `Err` carries the cause for the log.
    fn poll_jellyfin(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>>;
    /// Current Navidrome entries, mapped.
    fn poll_navidrome(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>>;
    /// Current Plex sessions, mapped.
    fn poll_plex(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>>;
}

/// The cadence: v2's 4 s with a 1 s spread.
pub fn default_schedule() -> Schedule {
    Schedule::new(POLL_INTERVAL)
        .with_jitter(DEFAULT_JITTER)
        .with_backoff(Duration::from_secs(1), Duration::from_secs(30))
}

/// One full cycle: sweep, then each enabled source polled and reconciled in
/// isolation. Returns the cycle outcome for backoff accounting: a sweep picks
/// up no failures (it cannot fail loudly), so only source polls count, and a
/// cycle with every source failing still schedules the next one.
pub async fn run_once<T, P>(store: &T, sources: &P) -> Result<(), TickError>
where
    T: PresenceStore,
    P: PresenceSources,
{
    store.sweep().await;
    if !store.has_watchers() {
        return Ok(());
    }
    let status = sources.status().await;
    let mut failures = 0_u32;
    if status.jellyfin {
        match sources.poll_jellyfin().await {
            Ok(sessions) => store.reconcile("jellyfin", sessions).await,
            Err(cause) => {
                failures += 1;
                tracing::debug!(source = "jellyfin", %cause, "presence poll failed");
            }
        }
    } else {
        store.reconcile("jellyfin", Vec::new()).await;
    }
    if status.navidrome {
        match sources.poll_navidrome().await {
            Ok(sessions) => store.reconcile("navidrome", sessions).await,
            Err(cause) => {
                failures += 1;
                tracing::debug!(source = "navidrome", %cause, "presence poll failed");
            }
        }
    } else {
        store.reconcile("navidrome", Vec::new()).await;
    }
    if status.plex {
        match sources.poll_plex().await {
            Ok(sessions) => store.reconcile("plex", sessions).await,
            Err(cause) => {
                failures += 1;
                tracing::debug!(source = "plex", %cause, "presence poll failed");
            }
        }
    } else {
        store.reconcile("plex", Vec::new()).await;
    }
    if failures == 0 {
        Ok(())
    } else {
        Err(TickError::new(FAILED, "a presence source failed"))
    }
}

/// Row code of a cycle where a source failed.
pub const FAILED: &str = "PRESENCE_SOURCE_FAILED";

struct GatedPresenceTick<T, P> {
    store: Arc<T>,
    sources: Arc<P>,
    arrivals: watch::Receiver<u64>,
}

impl<T, P> Tick for GatedPresenceTick<T, P>
where
    T: PresenceStore,
    P: PresenceSources,
{
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        if !self.store.has_watchers() {
            // Drain any stale arrival tick before waiting.
            let _ = self.arrivals.borrow_and_update();
            if !self.store.has_watchers() {
                tokio::select! {
                    biased;
                    () = ctx.token().cancelled() => return Ok(Next::Finish),
                    changed = self.arrivals.changed() => {
                        if changed.is_err() {
                            return Ok(Next::Finish);
                        }
                    }
                    () = tokio::time::sleep(IDLE_SWEEP_INTERVAL) => {
                        self.store.sweep().await;
                        return Ok(Next::Continue);
                    }
                }
            }
        }
        run_once(self.store.as_ref(), self.sources.as_ref())
            .await
            .map(|()| Next::Continue)
    }
}

/// Start the loop. Failures back the schedule off; they never end it.
pub fn spawn_on<T, P>(
    supervisor: &Supervisor,
    store: T,
    sources: P,
    schedule: Schedule,
) -> Result<(), AlreadyRunning>
where
    T: PresenceStore,
    P: PresenceSources,
{
    let arrivals = store.watcher_arrivals();
    let store = Arc::new(store);
    let sources = Arc::new(sources);
    if let Some(arrivals) = arrivals {
        return supervisor.periodic(
            JOB_NAME,
            schedule,
            GatedPresenceTick {
                store,
                sources,
                arrivals,
            },
        );
    }
    supervisor.periodic(
        JOB_NAME,
        schedule,
        FnTick(move |_| {
            let store = Arc::clone(&store);
            let sources = Arc::clone(&sources);
            async move {
                run_once(store.as_ref(), sources.as_ref())
                    .await
                    .map(|()| Next::Continue)
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventHub;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct HubStore {
        hub: EventHub,
        sweeps: Arc<AtomicUsize>,
    }

    impl PresenceStore for HubStore {
        fn sweep(&self) -> BoxFuture<'_, ()> {
            self.sweeps.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }

        fn reconcile(&self, _source: &str, _sessions: Vec<PresenceSession>) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }

        fn has_watchers(&self) -> bool {
            self.hub.subscriber_count() > 0
        }

        fn watcher_arrivals(&self) -> Option<watch::Receiver<u64>> {
            Some(self.hub.subscriber_arrivals())
        }
    }

    struct CountingSources {
        polls: Arc<AtomicUsize>,
    }

    impl PresenceSources for CountingSources {
        fn status(&self) -> BoxFuture<'_, SourceStatus> {
            Box::pin(async {
                SourceStatus {
                    jellyfin: true,
                    navidrome: false,
                    plex: false,
                }
            })
        }

        fn poll_jellyfin(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>> {
            self.polls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        }

        fn poll_navidrome(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn poll_plex(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[tokio::test]
    async fn presence_skips_remote_polls_when_no_sse_clients_connected() {
        let hub = EventHub::new();
        let sweeps = Arc::new(AtomicUsize::new(0));
        let polls = Arc::new(AtomicUsize::new(0));
        let store = HubStore {
            hub: hub.clone(),
            sweeps: Arc::clone(&sweeps),
        };
        let sources = CountingSources {
            polls: Arc::clone(&polls),
        };

        // With zero SSE subscribers, sweep runs but no upstream HTTP polls fire.
        run_once(&store, &sources).await.unwrap();
        assert_eq!(sweeps.load(Ordering::SeqCst), 1);
        assert_eq!(polls.load(Ordering::SeqCst), 0);

        // Once a subscriber connects, arrival channel moves and polls run.
        let arrivals = store.watcher_arrivals().unwrap();
        let _sub = hub.subscribe("u1");
        assert!(arrivals.has_changed().unwrap());
        run_once(&store, &sources).await.unwrap();
        assert_eq!(polls.load(Ordering::SeqCst), 1);
    }
}
