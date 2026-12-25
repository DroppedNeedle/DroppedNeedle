//! Singleflight request coalescing.
//!
//! When several tasks ask for the same upstream object at once (a page load
//! fanning out the same artist lookup, a stampede after a cache sweep),
//! [`Singleflight`] runs the fetch once and shares the result. Followers get
//! a clone of the leader's `Arc`'d value or error; a new key, or a key whose
//! flight already landed, starts a fresh flight. `clear()` drops every
//! flight for endpoint changes.
//!
//! Cancellation is safe: every flight runs on its own task, so it finishes
//! (and lets go of whatever it holds, such as a semaphore permit) even when
//! every caller stopped waiting; followers never inherit a cancellation,
//! and latecomers start a new flight rather than reading a finished one.

use std::{
    collections::HashMap,
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use futures_util::{
    FutureExt as _,
    future::{BoxFuture, Shared},
};
use tokio::sync::Mutex;
#[cfg(test)]
use tokio::sync::Notify;

use super::error::ProviderError;

type FlightResult<T, E> = Result<Arc<T>, Arc<E>>;
pub(crate) type Flight<T, E> = Shared<BoxFuture<'static, FlightResult<T, E>>>;

/// A flight in the table: the shared result, and whether its task finished
/// (a flight nobody awaits any more never shows as done through `peek`).
pub(crate) struct Entry<T, E> {
    pub(crate) flight: Flight<T, E>,
    done: Arc<AtomicBool>,
    #[cfg(test)]
    followers: usize,
}

impl<T, E> Entry<T, E> {
    pub(crate) fn running(&self) -> bool {
        !self.done.load(Ordering::Acquire) && self.flight.peek().is_none()
    }
}

/// Coalesces concurrent identical fetches. `Clone` shares the flight table;
/// each provider client holds one per response shape it coalesces. The
/// error type defaults to the core [`ProviderError`]; services that
/// coalesce whole page builds share their own typed error instead.
pub struct Singleflight<T, E = ProviderError> {
    pub(crate) pending: Arc<Mutex<HashMap<String, Entry<T, E>>>>,
    #[cfg(test)]
    follower_joined: Arc<Notify>,
}

impl<T, E> Clone for Singleflight<T, E> {
    fn clone(&self) -> Self {
        Self {
            pending: Arc::clone(&self.pending),
            #[cfg(test)]
            follower_joined: Arc::clone(&self.follower_joined),
        }
    }
}

impl<T, E> std::fmt::Debug for Singleflight<T, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Singleflight").finish_non_exhaustive()
    }
}

impl<T: Send + Sync + 'static, E: Send + Sync + 'static> Singleflight<T, E> {
    /// An empty flight table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pending: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(test)]
            follower_joined: Arc::new(Notify::new()),
        }
    }

    /// Run `factory` under `key`, coalescing with any flight already in the
    /// air for that key. The result (value or typed error) is shared with
    /// every follower.
    pub async fn run<F, Fut>(&self, key: &str, factory: F) -> FlightResult<T, E>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
    {
        let flight = {
            let mut pending = self.pending.lock().await;
            match pending.get_mut(key) {
                Some(existing) if existing.running() => {
                    #[cfg(test)]
                    {
                        existing.followers += 1;
                        self.follower_joined.notify_waiters();
                    }
                    existing.flight.clone()
                }
                _ => {
                    // No flight, or a finished one nobody collected: this
                    // caller becomes the leader. The fetch runs on its own
                    // task: a shared future only advances while someone
                    // awaits it, so one whose callers all went away would
                    // stop mid-way, holding what it holds, for good.
                    let done = Arc::new(AtomicBool::new(false));
                    let finished = Arc::clone(&done);
                    let name = key.to_owned();
                    let task = tokio::spawn(async move {
                        let outcome = AssertUnwindSafe(async move { factory().await })
                            .catch_unwind()
                            .await
                            .map(|result| result.map(Arc::new).map_err(Arc::new));
                        finished.store(true, Ordering::Release);
                        if outcome.is_err() {
                            tracing::error!(key = name.as_str(), "a coalesced flight panicked");
                        }
                        outcome
                    });
                    let flight = async move {
                        match task.await {
                            Ok(Ok(outcome)) => outcome,
                            // The fetch panicked: its callers panic too, as
                            // they did when they drove it themselves.
                            Ok(Err(payload)) => std::panic::resume_unwind(payload),
                            // Cancelled: only the runtime shutting down does
                            // that, and its callers go with it.
                            Err(_) => std::future::pending().await,
                        }
                    }
                    .boxed()
                    .shared();
                    pending.insert(
                        key.to_owned(),
                        Entry {
                            flight: flight.clone(),
                            done,
                            #[cfg(test)]
                            followers: 0,
                        },
                    );
                    flight
                }
            }
        };
        let outcome = flight.clone().await;
        // Whoever lands first cleans up, but only its own flight: after a
        // clear() the key may already hold a newer one. A `try_lock` miss
        // just leaves the entry for the peek check above to sweep.
        if let Ok(mut pending) = self.pending.try_lock()
            && pending
                .get(key)
                .is_some_and(|current| current.flight.ptr_eq(&flight))
        {
            pending.remove(key);
        }
        outcome
    }

    /// Drop every in-flight entry (for endpoint or credential changes).
    /// Current waiters still receive their flight's result; new callers
    /// start fresh flights.
    pub async fn clear(&self) {
        self.pending.lock().await.clear();
    }

    /// Whether a flight for `key` is in the air.
    pub async fn is_running(&self, key: &str) -> bool {
        self.pending
            .lock()
            .await
            .get(key)
            .is_some_and(Entry::running)
    }

    /// Whether any flight whose key starts with `prefix` is in the air.
    pub async fn any_running(&self, prefix: &str) -> bool {
        self.pending
            .lock()
            .await
            .iter()
            .any(|(key, entry)| key.starts_with(prefix) && entry.running())
    }

    /// Flights currently in the air.
    pub async fn pending_count(&self) -> usize {
        self.pending.lock().await.len()
    }
}

impl<T: Send + Sync + 'static, E: Send + Sync + 'static> Default for Singleflight<T, E> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct ReleaseOnDrop(Arc<Notify>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.notify_waiters();
        }
    }

    async fn wait_followers<T, E>(flights: &Singleflight<T, E>, key: &str, min_followers: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let notified = flights.follower_joined.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                {
                    let pending = flights.pending.lock().await;
                    if pending
                        .get(key)
                        .is_some_and(|entry| entry.running() && entry.followers >= min_followers)
                    {
                        return;
                    }
                }
                notified.await;
            }
        })
        .await
        .expect("followers joined singleflight within timeout");
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_flight() {
        let flights = Singleflight::<String>::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let _release_guard = ReleaseOnDrop(Arc::clone(&release));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let flights = flights.clone();
            let runs = Arc::clone(&runs);
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            handles.push(tokio::spawn(async move {
                let owned = runs;
                flights
                    .run("mb:rg:detail:x", move || {
                        let runs = owned;
                        async move {
                            runs.fetch_add(1, Ordering::SeqCst);
                            let released = release.notified();
                            tokio::pin!(released);
                            released.as_mut().enable();
                            entered.notify_one();
                            tokio::time::timeout(Duration::from_secs(5), released)
                                .await
                                .expect("test released leader flight");
                            Ok::<_, ProviderError>("album".to_owned())
                        }
                    })
                    .await
            }));
        }
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("leader entered flight");
        wait_followers(&flights, "mb:rg:detail:x", 7).await;
        release.notify_waiters();
        for handle in handles {
            let outcome = handle.await.expect("joins");
            assert_eq!(outcome.as_deref().map(String::as_str), Ok("album"));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(flights.pending_count().await, 0);
    }

    #[tokio::test]
    async fn failures_are_shared_not_retried_per_follower() {
        let flights = Singleflight::<String>::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let _release_guard = ReleaseOnDrop(Arc::clone(&release));
        let counter = Arc::clone(&runs);
        let first = {
            let flights = flights.clone();
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                let owned = Arc::clone(&counter);
                flights
                    .run("lfm:x", move || {
                        let runs = owned;
                        async move {
                            runs.fetch_add(1, Ordering::SeqCst);
                            let released = release.notified();
                            tokio::pin!(released);
                            released.as_mut().enable();
                            entered.notify_one();
                            tokio::time::timeout(Duration::from_secs(5), released)
                                .await
                                .expect("test released failing leader flight");
                            Err::<String, _>(ProviderError::Transport {
                                provider: "lastfm",
                                kind: crate::error::TransportKind::Other,
                            })
                        }
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("leader entered failing flight");
        let second = tokio::spawn({
            let flights = flights.clone();
            async move {
                flights
                    .run("lfm:x", || async {
                        Ok::<_, ProviderError>("must-not-run".to_owned())
                    })
                    .await
            }
        });
        wait_followers(&flights, "lfm:x", 1).await;
        release.notify_waiters();
        let (first, second) = tokio::join!(first, second);
        let first = first.expect("joins");
        let second = second.expect("joins");
        assert!(first.is_err());
        assert!(second.is_err());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn different_keys_fly_separately_and_landed_keys_refly() {
        let flights = Singleflight::<u32>::new();
        let (left, right) = tokio::join!(
            flights.run("a", || async { Ok::<_, ProviderError>(1) }),
            flights.run("b", || async { Ok::<_, ProviderError>(2) }),
        );
        assert_eq!(left.as_deref(), Ok(&1));
        assert_eq!(right.as_deref(), Ok(&2));
        // After landing, the same key runs again instead of replaying.
        let runs = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let runs = Arc::clone(&runs);
            flights
                .run("a", || async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, ProviderError>(3)
                })
                .await
                .expect("refly succeeds");
        }
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    /// A flight whose callers all stop waiting still runs to its end and
    /// gives back what it holds: the artwork resizes share three permits,
    /// and a browser abandoning a cover mid-resize once kept its permit
    /// for good, until every later resize hung (music.xarif.de, 2026-10-31).
    #[tokio::test(start_paused = true)]
    async fn a_flight_nobody_waits_for_still_finishes_and_lets_go() {
        let flights = Singleflight::<u32>::new();
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let held = Arc::clone(&permits);
        let gave_up = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            flights.run("resize:a", move || async move {
                let _permit = held.acquire_owned().await.expect("permit");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                Ok(1)
            }),
        )
        .await;
        assert!(gave_up.is_err(), "the caller stops waiting mid-flight");
        let freed =
            tokio::time::timeout(std::time::Duration::from_secs(2), permits.acquire()).await;
        assert!(freed.is_ok(), "the abandoned flight gave its permit back");
        assert!(!flights.is_running("resize:a").await);

        let again = flights.run("resize:a", || async { Ok(2) }).await;
        assert_eq!(again.as_deref().copied(), Ok(2), "a latecomer flies anew");
    }
}
