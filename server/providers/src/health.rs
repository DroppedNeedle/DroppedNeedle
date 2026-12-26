//! Process-wide registry of degraded external services.
//!
//! One answer to "is this service having trouble right now?", read by
//! `GET /api/v3/system/health` to drive the header status dot. Entries
//! expire on their own after a TTL that each fresh failure slides forward,
//! so a service heals without a reset or a sweeper once the failures stop.
//!
//! The executor reports every call: each failure that says something about
//! the service counts, each answered request clears the count, and a run
//! of failures inside a short window marks the service. One blip never
//! flags a service; a sustained outage does.
//!
//! A loop that counts its own trouble (the download cleanup) reports its
//! entry directly with [`ServiceHealth::report`], each pass, and heals it
//! once the count is back to zero. Newznab indexers do the same, by name:
//! one is called too rarely for a run of failures, so a single failed
//! search or caps call shows it until it answers again.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

/// How long a degraded entry lives after its latest failure (v2 default).
pub const ENTRY_TTL: Duration = Duration::from_secs(300);
/// The default window the failure threshold counts inside. Wide enough for
/// five sequential 15-second timeouts with small gaps between calls, while
/// keeping spread-out blips (e.g. 30 seconds apart) from tripping degraded
/// status.
pub const FAILURE_WINDOW: Duration = Duration::from_secs(90);
/// ListenBrainz's failure window: covers five sequential 2-attempt
/// `BackgroundSync` timeouts (~30.5 s each, ~122 s span) with headroom.
const LISTENBRAINZ_FAILURE_WINDOW: Duration = Duration::from_secs(180);

/// A source the provider clients report on, with what a run of failures
/// means for the user.
struct Watched {
    source: &'static str,
    capability: &'static str,
    message: &'static str,
    threshold: usize,
    failure_window: Duration,
}

const WATCHED: &[Watched] = &[
    Watched {
        source: "musicbrainz",
        capability: "metadata",
        message: "MusicBrainz, our main source for music data, is having trouble - \
                  search and album or artist details may be incomplete for now.",
        threshold: 5,
        failure_window: FAILURE_WINDOW,
    },
    Watched {
        source: "musicbrainz-brainzmash",
        capability: "metadata",
        message: "BrainzMash, our community source for music data, is having trouble - \
                  search and album or artist details may be incomplete for now.",
        threshold: 5,
        failure_window: FAILURE_WINDOW,
    },
    Watched {
        source: "listenbrainz",
        capability: "music data",
        message: "ListenBrainz music data is temporarily unavailable.",
        threshold: 5,
        failure_window: LISTENBRAINZ_FAILURE_WINDOW,
    },
    Watched {
        source: "lastfm",
        capability: "scrobbling",
        message: "Last.fm is temporarily unavailable - scrobbling and Now Playing updates \
                  may be delayed.",
        threshold: 5,
        failure_window: FAILURE_WINDOW,
    },
    Watched {
        source: "audiodb",
        capability: "artist info",
        message: "Extra artist artwork (TheAudioDB) is temporarily unavailable.",
        threshold: 5,
        failure_window: FAILURE_WINDOW,
    },
    Watched {
        source: "wikidata",
        capability: "artist info",
        message: "Artist bios and images (Wikipedia) are temporarily unavailable.",
        threshold: 5,
        failure_window: FAILURE_WINDOW,
    },
    Watched {
        source: "acoustid",
        capability: "metadata",
        message: "AcoustID, our fingerprint identification source, is having trouble - \
                  identification falls back to review for now.",
        threshold: 5,
        failure_window: FAILURE_WINDOW,
    },
];

/// How many failures in a row mark `source` degraded, or `None` for a
/// source nobody watches.
#[must_use]
pub fn threshold(source: &str) -> Option<usize> {
    WATCHED
        .iter()
        .find(|watched| watched.source == source)
        .map(|watched| watched.threshold)
}

/// A live degraded entry, as the health route reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DegradedService {
    /// Lowercase service key.
    pub service: &'static str,
    /// What is affected.
    pub capability: &'static str,
    /// One user-facing line.
    pub message: String,
    /// How long it has been degraded.
    pub degraded_for: Duration,
}

#[derive(Debug)]
struct Entry {
    capability: &'static str,
    message: String,
    since: Instant,
    until: Instant,
}

#[derive(Debug, Default)]
struct State {
    degraded: BTreeMap<&'static str, Entry>,
    failures: HashMap<&'static str, VecDeque<Instant>>,
}

/// The registry. One per process, held by the shared provider deps.
#[derive(Debug, Default)]
pub struct ServiceHealth {
    state: Mutex<State>,
}

impl ServiceHealth {
    /// An empty registry: every service healthy.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Count one failed call to `source`. Once the source's threshold is
    /// reached inside [`FAILURE_WINDOW`], it is marked degraded for
    /// [`ENTRY_TTL`], and each further failure keeps it so. Sources nobody
    /// watches are ignored.
    pub fn record_failure(&self, source: &str, now: Instant) {
        let Some(watched) = WATCHED.iter().find(|watched| watched.source == source) else {
            return;
        };
        let mut state = self.lock();
        let recent = state.failures.entry(watched.source).or_default();
        recent.push_back(now);
        while recent.len() > watched.threshold {
            recent.pop_front();
        }
        let sustained = recent.len() == watched.threshold
            && recent.front().is_some_and(|first| {
                now.saturating_duration_since(*first) <= watched.failure_window
            });
        if sustained {
            state.mark(
                watched.source,
                watched.capability,
                watched.message.to_owned(),
                now + ENTRY_TTL,
                now,
            );
        }
    }

    /// Mark `service` degraded with a message built by the caller, until
    /// `ttl` from `now`. A caller that stops reporting lets it lapse.
    pub fn report(
        &self,
        service: &'static str,
        capability: &'static str,
        message: String,
        ttl: Duration,
        now: Instant,
    ) {
        self.lock()
            .mark(service, capability, message, now + ttl, now);
    }

    /// Clear a reported entry now.
    pub fn heal(&self, service: &str) {
        self.lock().degraded.remove(service);
    }

    /// `source` answered: its run of failures starts over. A live entry
    /// stays until its TTL runs out, so one lucky call does not hide an
    /// outage.
    pub fn record_success(&self, source: &str) {
        let mut state = self.lock();
        if let Some(recent) = state.failures.get_mut(source) {
            recent.clear();
        }
    }

    /// Live degraded entries, sorted by service. Expired entries are
    /// dropped as a side effect.
    #[must_use]
    pub fn current(&self, now: Instant) -> Vec<DegradedService> {
        let mut state = self.lock();
        state.degraded.retain(|_, entry| entry.until >= now);
        state
            .degraded
            .iter()
            .map(|(service, entry)| DegradedService {
                service,
                capability: entry.capability,
                message: entry.message.clone(),
                degraded_for: now.saturating_duration_since(entry.since),
            })
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl State {
    /// Insert or refresh an entry, keeping when it first went degraded.
    fn mark(
        &mut self,
        service: &'static str,
        capability: &'static str,
        message: String,
        until: Instant,
        now: Instant,
    ) {
        let since = self.degraded.get(service).map_or(now, |entry| entry.since);
        self.degraded.insert(
            service,
            Entry {
                capability,
                message,
                since,
                until,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run of failures inside the window degrades a source until its
    /// entry expires; failures spread out or broken by a success never do.
    #[test]
    fn only_a_tight_run_of_failures_degrades() {
        let health = ServiceHealth::new();
        let start = Instant::now();
        for second in 0..4 {
            health.record_failure("lastfm", start + Duration::from_secs(second));
        }
        assert!(
            health.current(start).is_empty(),
            "tight run: four blips are not an outage"
        );

        health.record_failure("lastfm", start + Duration::from_secs(4));
        let live = health.current(start + Duration::from_secs(5));
        assert_eq!(live.len(), 1, "tight run: degraded");
        assert_eq!(live[0].service, "lastfm", "tight run: service");
        assert_eq!(live[0].capability, "scrobbling", "tight run: capability");
        assert_eq!(
            live[0].degraded_for,
            Duration::from_secs(1),
            "tight run: degraded for"
        );

        let later = start + Duration::from_secs(4) + ENTRY_TTL + Duration::from_secs(1);
        assert!(
            health.current(later).is_empty(),
            "tight run: heals once failures stop"
        );

        let health = ServiceHealth::new();
        for step in 0..10 {
            health.record_failure("musicbrainz", start + Duration::from_secs(step * 30));
        }
        for second in 0..8 {
            if second == 4 {
                health.record_success("audiodb");
            }
            health.record_failure("audiodb", start + Duration::from_secs(second));
        }
        assert!(
            health.current(start + Duration::from_secs(300)).is_empty(),
            "spread out or interrupted: never degraded"
        );
    }

    /// Five sequential ListenBrainz timeouts reliably trip degraded status
    /// for both single-attempt (`UserInitiated`, 15s-spaced) and 2-attempt
    /// (`BackgroundSync`, 31s-spaced, 124s span) cadences while MusicBrainz
    /// still ignores 30s-spaced blips; cancelling `Executor::send` mid-retry
    /// after attempt 1 timed out records the failure, while cancelling during
    /// attempt 1 before any error does not falsely record one.
    #[tokio::test(start_paused = true)]
    async fn listenbrainz_timeouts_trip_service_health() {
        use std::sync::Arc;

        use droppedneedle_kernel::clock::SystemClock;
        use reqwest::Url;

        use crate::executor::{Executor, Prepared, Request, Wire, WireAnswer, WireError};
        use crate::limiter::{RateLimiter, RatePolicy};
        use crate::{RequestPriority, listenbrainz};

        // 1. UserInitiated cadence: 5 sequential 15s-spaced timeouts.
        let health = ServiceHealth::new();
        let start = Instant::now();
        for step in 0..5 {
            health.record_failure("listenbrainz", start + Duration::from_millis(step * 15_200));
        }
        let degraded = health.current(start + Duration::from_secs(65));
        assert_eq!(
            degraded.len(),
            1,
            "5 sequential 15s ListenBrainz timeouts must trip degraded status: {degraded:?}"
        );
        assert_eq!(degraded[0].service, "listenbrainz");

        // 2. BackgroundSync cadence: 5 sequential 2-attempt timeouts spaced
        //    31s apart (124s span) trip ListenBrainz, while MusicBrainz still
        //    ignores 30s-spaced blips (120s span > 90s).
        let bg_health = ServiceHealth::new();
        for step in 0..5 {
            bg_health.record_failure("listenbrainz", start + Duration::from_secs(step * 31));
            bg_health.record_failure("musicbrainz", start + Duration::from_secs(step * 30));
        }
        let bg_degraded = bg_health.current(start + Duration::from_secs(130));
        assert_eq!(
            bg_degraded.len(),
            1,
            "5 sequential 31s ListenBrainz BackgroundSync timeouts must trip degraded status while MusicBrainz stays healthy: {bg_degraded:?}"
        );
        assert_eq!(bg_degraded[0].service, "listenbrainz");

        // 3. Executor::send Drop guard:
        //    (a) Cancelling during attempt 1 before any timeout/error must NOT
        //        record a spurious failure.
        //    (b) Cancelling mid-retry AFTER attempt 1 timed out MUST record a
        //        failure so 5 such calls trip ServiceHealth.
        struct HangingWire;
        impl Wire for HangingWire {
            fn send<'a>(
                &'a self,
                _: Prepared<'a>,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<WireAnswer, WireError>> + Send + 'a>,
            > {
                Box::pin(std::future::pending())
            }
        }

        let exec_health = Arc::new(ServiceHealth::new());
        let executor = Executor::new(
            &listenbrainz::SPEC,
            Arc::new(RateLimiter::new(RatePolicy::new(10.0, 10))),
            Arc::new(HangingWire),
            exec_health.clone(),
            Arc::new(SystemClock),
        );
        let url = Url::parse("https://api.listenbrainz.org/1/user/test/listens").unwrap();
        for _ in 0..5 {
            let req = Request::get(&url, &[], &[]).unwrap();
            // Outer 5s deadline drops send() during attempt 1 (< 15s spec timeout).
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                executor.send(req, RequestPriority::BackgroundSync),
            )
            .await;
        }
        assert!(
            exec_health.current(Instant::now()).is_empty(),
            "cancelling during attempt 1 before any error must not falsely trip ServiceHealth"
        );

        for _ in 0..5 {
            let req = Request::get(&url, &[], &[]).unwrap();
            // Outer 20s deadline drops send() after attempt 1's 15s timeout
            // while attempt 2 is in flight or backing off.
            let _ = tokio::time::timeout(
                Duration::from_secs(20),
                executor.send(req, RequestPriority::BackgroundSync),
            )
            .await;
        }
        let live = exec_health.current(Instant::now());
        assert_eq!(
            live.len(),
            1,
            "dropped timed-out ListenBrainz calls must still trip ServiceHealth: {live:?}"
        );
        assert_eq!(live[0].service, "listenbrainz");
    }
}
