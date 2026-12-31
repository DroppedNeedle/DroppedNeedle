//! The daily sweep that fills the concerts feed.
//!
//! Each enabled source in turn walks the distinct followed artists (plus
//! every library artist in library scope) on its own cursor. Per artist:
//! resolve the source's own artist entity (cached for seven days for
//! search-based sources, negative results included; JamBase probes the MBID
//! first and falls back to a cached name search), fetch upcoming events, map
//! them, drop anything more than a year out, then apply that source's diff in
//! one transaction: upsert what is listed, delete what that source no longer
//! lists. A source switched off keeps its stored rows (hidden on read until
//! re-enabled). Followers of an artist with new gigs get a `concerts_new`
//! event; a listing of a gig another active source already holds is not new.
//!
//! A failing artist is logged and marked on its cursor, then waits for the
//! next sweep; the sweep itself never stops for one artist. Each source has
//! a daily budget of artist checks, less the checks it made in the last 20
//! hours, and catch-up and kicked sweeps skip artists checked recently, so
//! neither a restart nor a settings save spends a day twice, and overlapping
//! triggers are serialized by a run lock. Ticketmaster's free tier allows
//! 5,000 calls a day and a steady-state artist costs about 1.14 calls, hence
//! [`MAX_ARTISTS_PER_DAY`]; JamBase's comes from its monthly quota and is
//! paced by billed calls only, seeded from SQLite after a restart so an
//! unbilled 400 miss never spends the day. Followed artists that have never
//! been checked or are stale (>= 7 days) go first, then the least recently
//! checked rotate into later runs. A source whose budget cannot be read sits
//! the run out.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::jobs::events_watcher::{EventsWatcher, SweepEnd};
use droppedneedle_kernel::jobs::{BoxFuture, CancellationToken};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::{EventsSettings, EventsSweepScope};
use droppedneedle_providers::error::ProviderError;

use super::events::{ConcertsEvents, ConcertsNew};
pub(crate) use super::jambase_sweep::JamBaseCallLog;
use super::matching::{EventRow, SweepArtist, same_gig, strict_name_key};
use super::models::EventSource;
use super::providers::Sources;
use super::store::{ConcertsStore, StoreError};
use super::{ActiveSources, today};

/// Source resolutions older than this many milliseconds are looked up again.
pub const RESOLUTION_TTL_MS: i64 = 7 * 86_400_000;
/// Artists a source with a daily quota checks per day, sized to
/// Ticketmaster's.
pub const MAX_ARTISTS_PER_DAY: usize = 3500;
const DAY_MS: i64 = 86_400_000;
/// Window counted toward today's spent budget (20h, matching
/// `SKIP_RECENT_HOURS` so consecutive daily sweeps 24h apart never collide
/// with yesterday's timestamps).
pub(super) const RECENT_CHECK_WINDOW_MS: i64 = 20 * 3_600_000;
/// Followed artists not checked within this window jump ahead of unfollowed
/// library artists in Library scope.
const FOLLOWED_FRESH_MS: i64 = 7 * DAY_MS;
/// Past gigs stay this many days so late-night shows do not vanish early.
const PRUNE_GRACE_DAYS: i64 = 2;
/// Far-future noise guard. A constant on purpose, not a setting.
const HORIZON_DAYS: i64 = 365;
/// Cap on one source's fetch for one artist.
pub(crate) const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// Pause between artists on one source.
const INTER_ARTIST_DELAY: Duration = Duration::from_secs(1);

/// What one sweep did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepSummary {
    /// Artist checks made, one per artist per source.
    pub artists_swept: usize,
    /// Listings first seen this run.
    pub events_new: usize,
    /// Past rows pruned.
    pub events_pruned: usize,
    /// Artist checks that failed.
    pub errors: usize,
}

impl SweepSummary {
    fn add(&mut self, other: Self) {
        self.artists_swept += other.artists_swept;
        self.events_new += other.events_new;
        self.events_pruned += other.events_pruned;
        self.errors += other.errors;
    }
}

/// Why one artist failed.
pub(super) enum ArtistError {
    /// A source failed or timed out; recorded on the artist's cursor.
    Source(String),
    /// The database failed.
    Store(StoreError),
}

impl From<StoreError> for ArtistError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<ProviderError> for ArtistError {
    fn from(error: ProviderError) -> Self {
        Self::Source(error.to_string())
    }
}

/// The sweep, as the events watcher loop and the settings kick run it.
#[derive(Clone)]
pub struct ConcertsSweep {
    pub(super) store: ConcertsStore,
    settings: Live<EventsSettings>,
    pub(super) sources: Arc<Sources>,
    events: Arc<dyn ConcertsEvents>,
    pub(super) clock: Arc<dyn Clock>,
    run_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) jambase_calls: Arc<Mutex<JamBaseCallLog>>,
    pub(crate) inter_artist_delay: Duration,
}

impl ConcertsSweep {
    /// Sweep over the shared store, settings, sources, event sink, clock,
    /// run lock and JamBase call log.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        store: ConcertsStore,
        settings: Live<EventsSettings>,
        sources: Arc<Sources>,
        events: Arc<dyn ConcertsEvents>,
        clock: Arc<dyn Clock>,
        run_lock: Arc<tokio::sync::Mutex<()>>,
        jambase_calls: Arc<Mutex<JamBaseCallLog>>,
    ) -> Self {
        Self {
            store,
            settings,
            sources,
            events,
            clock,
            run_lock,
            jambase_calls,
            inter_artist_delay: INTER_ARTIST_DELAY,
        }
    }

    /// Run one sweep. Settings and keys are read here, once per run.
    pub async fn run(
        &self,
        skip_recent_hours: Option<f64>,
        stop: &CancellationToken,
    ) -> Result<(SweepEnd, SweepSummary), StoreError> {
        let Ok(_guard) = self.run_lock.try_lock() else {
            tracing::debug!("events sweep already running; skipping overlapping trigger");
            return Ok((SweepEnd::Finished, SweepSummary::default()));
        };
        let Some(active) = ActiveSources::read(&self.settings) else {
            tracing::debug!("events sweep skipped: no enabled source with a key");
            return Ok((SweepEnd::Finished, SweepSummary::default()));
        };
        let active_sources: HashSet<EventSource> =
            active.sources.iter().map(|(source, _)| *source).collect();
        let today = today(self.clock.as_ref());
        let cutoff = today
            .checked_sub(time::Duration::days(PRUNE_GRACE_DAYS))
            .unwrap_or(today);
        let horizon = today
            .checked_add(time::Duration::days(HORIZON_DAYS))
            .unwrap_or(today)
            .to_string();
        let mut summary = SweepSummary {
            events_pruned: self.store.prune_before(cutoff.to_string()).await?,
            ..SweepSummary::default()
        };
        let artists = self.artists(active.scope).await?;
        let mut end = SweepEnd::Finished;
        for (source, key) in &active.sources {
            let (source_end, source_summary) = self
                .sweep_source(
                    *source,
                    key.expose(),
                    &active_sources,
                    &artists,
                    skip_recent_hours,
                    &horizon,
                    stop,
                )
                .await?;
            summary.add(source_summary);
            if source_end == SweepEnd::Stopped {
                end = SweepEnd::Stopped;
                break;
            }
        }
        match end {
            SweepEnd::Finished => tracing::info!(?summary, "events sweep complete"),
            SweepEnd::Stopped => tracing::info!(?summary, "events sweep stopped early"),
        }
        Ok((end, summary))
    }

    /// Every artist in scope, keyed by lowercase MBID.
    async fn artists(&self, scope: EventsSweepScope) -> Result<Vec<SweepArtist>, StoreError> {
        let mut by_mbid: BTreeMap<String, SweepArtist> = self
            .store
            .followed_artists()
            .await?
            .into_iter()
            .map(|artist| (artist.mbid_lower.clone(), artist))
            .collect();
        if scope == EventsSweepScope::Library {
            for artist in self.store.library_artists().await? {
                by_mbid.entry(artist.mbid_lower.clone()).or_insert(artist);
            }
        }
        Ok(by_mbid.into_values().collect())
    }

    /// One source's pass over the artists.
    #[allow(clippy::too_many_arguments)]
    async fn sweep_source(
        &self,
        source: EventSource,
        key: &str,
        active_sources: &HashSet<EventSource>,
        artists: &[SweepArtist],
        skip_recent_hours: Option<f64>,
        horizon: &str,
        stop: &CancellationToken,
    ) -> Result<(SweepEnd, SweepSummary), StoreError> {
        if artists.is_empty() {
            return Ok((SweepEnd::Finished, SweepSummary::default()));
        }
        let budget = match timed(self.sources.daily_budget(source, key, self.clock.now_ms())).await
        {
            Ok(budget) => budget,
            Err(ArtistError::Source(cause)) => {
                tracing::warn!(source = source.as_str(), %cause, "events source skipped: budget unreadable");
                return Ok((
                    SweepEnd::Finished,
                    SweepSummary {
                        errors: 1,
                        ..SweepSummary::default()
                    },
                ));
            }
            Err(ArtistError::Store(error)) => return Err(error),
        };
        if source == EventSource::Jambase {
            return self
                .sweep_jambase_source(
                    key,
                    active_sources,
                    artists,
                    budget,
                    skip_recent_hours,
                    horizon,
                    stop,
                )
                .await;
        }
        let artists = self
            .sweep_set(source, artists, budget.daily, skip_recent_hours)
            .await?;
        let mut summary = SweepSummary::default();
        for (index, artist) in artists.iter().enumerate() {
            let outcome = tokio::select! {
                biased;
                () = stop.cancelled() => return Ok((SweepEnd::Stopped, summary)),
                outcome = self.process_artist(source, key, active_sources, artist, horizon) => outcome,
            };
            let network_calls = match outcome {
                Ok(done) => {
                    summary.artists_swept += 1;
                    summary.events_new += done.new_events;
                    done.network_calls
                }
                Err(ArtistError::Source(cause)) => {
                    tracing::warn!(source = source.as_str(), artist = %artist.mbid_lower, %cause, "events source unavailable");
                    if let Err(error) = self
                        .store
                        .record_failure(source, &artist.mbid_lower, cause, self.clock.now_ms())
                        .await
                    {
                        tracing::error!(source = source.as_str(), artist = %artist.mbid_lower, %error, "events cursor write failed");
                    }
                    summary.artists_swept += 1;
                    summary.errors += 1;
                    1
                }
                Err(ArtistError::Store(error)) => {
                    tracing::error!(source = source.as_str(), artist = %artist.mbid_lower, %error, "events sweep store failure");
                    summary.errors += 1;
                    1
                }
            };
            if index + 1 < artists.len()
                && network_calls > 0
                && !pause(self.inter_artist_delay, stop).await
            {
                return Ok((SweepEnd::Stopped, summary));
            }
        }
        Ok((SweepEnd::Finished, summary))
    }

    /// Artists sorted by priority, with recent checks dropped when
    /// `skip_recent_hours` is set. Returns how many were checked in the
    /// recent budget window.
    pub(super) async fn prioritized_artists(
        &self,
        source: EventSource,
        artists: &[SweepArtist],
        skip_recent_hours: Option<f64>,
    ) -> Result<(Vec<SweepArtist>, usize), StoreError> {
        let now_ms = self.clock.now_ms();
        let ages = self.store.cursor_ages(source).await?;
        let recent_cutoff = now_ms - RECENT_CHECK_WINDOW_MS;
        let checked_today = ages.values().filter(|at| **at > recent_cutoff).count();
        let age = |artist: &SweepArtist| ages.get(&artist.mbid_lower).copied().unwrap_or(0);
        let mut artists = artists.to_vec();
        artists.sort_by_key(|artist| {
            let last = age(artist);
            let priority_followed =
                artist.followed && (last == 0 || now_ms.saturating_sub(last) >= FOLLOWED_FRESH_MS);
            (!priority_followed, last, !artist.followed)
        });
        if let Some(hours) = skip_recent_hours {
            let fresh_after = now_ms - (hours * 3_600_000.0) as i64;
            artists.retain(|artist| age(artist) < fresh_after);
        }
        Ok((artists, checked_today))
    }

    /// The artists `source` checks this run: never-checked or stale (>= 7d)
    /// followed artists first, then least recently checked, up to what is
    /// left of its daily `budget`. `skip_recent_hours` drops artists checked
    /// within the window (catch-up and kicked sweeps).
    async fn sweep_set(
        &self,
        source: EventSource,
        artists: &[SweepArtist],
        budget: usize,
        skip_recent_hours: Option<f64>,
    ) -> Result<Vec<SweepArtist>, StoreError> {
        let (mut artists, checked_today) = self
            .prioritized_artists(source, artists, skip_recent_hours)
            .await?;
        let left = budget.saturating_sub(checked_today);
        if artists.len() > left {
            tracing::info!(
                source = source.as_str(),
                artists = artists.len(),
                budget,
                checked_today,
                "events sweep over budget; the least recently checked go now, the rest next time"
            );
            artists.truncate(left);
        }
        Ok(artists)
    }

    /// Sweep one artist on a search-based source. Returns the new-event
    /// count and whether it made any network call.
    async fn process_artist(
        &self,
        source: EventSource,
        key: &str,
        active_sources: &HashSet<EventSource>,
        artist: &SweepArtist,
        horizon: &str,
    ) -> Result<ArtistDone, ArtistError> {
        let mut network_calls = 0;
        let resolution = match self.store.resolution(source, &artist.mbid_lower).await? {
            Some((resolution, resolved_at))
                if self.clock.now_ms() - resolved_at <= RESOLUTION_TTL_MS =>
            {
                resolution
            }
            _ => {
                if !strict_name_key(&artist.name).is_empty() {
                    network_calls += 1;
                }
                let resolution = timed(self.sources.resolve(source, key, artist)).await?;
                self.store
                    .set_resolution(
                        source,
                        &artist.mbid_lower,
                        resolution.clone(),
                        self.clock.now_ms(),
                    )
                    .await?;
                resolution
            }
        };
        if !resolution.ids.is_empty() {
            network_calls += 1;
        }
        let rows = timed(self.sources.events(source, key, artist, &resolution)).await?;
        let new_events = self
            .apply_artist_rows(source, active_sources, artist, rows, horizon)
            .await?;
        Ok(ArtistDone {
            new_events,
            network_calls,
        })
    }

    /// Apply one source's mapped rows for one artist and notify followers of
    /// new listings.
    pub(super) async fn apply_artist_rows(
        &self,
        source: EventSource,
        active_sources: &HashSet<EventSource>,
        artist: &SweepArtist,
        mut rows: Vec<EventRow>,
        horizon: &str,
    ) -> Result<usize, ArtistError> {
        rows.retain(|row| row.local_date.as_str() <= horizon);
        let (stored, others): (Vec<EventRow>, Vec<EventRow>) = self
            .store
            .artist_events(&artist.mbid_lower)
            .await?
            .into_iter()
            .partition(|row| row.source == source);
        let others: Vec<EventRow> = others
            .into_iter()
            .filter(|row| active_sources.contains(&row.source))
            .collect();
        let stored: HashSet<String> = stored.into_iter().map(|row| row.source_event_id).collect();
        let current: HashSet<&str> = rows
            .iter()
            .map(|row| row.source_event_id.as_str())
            .collect();
        let deletes: Vec<String> = stored
            .iter()
            .filter(|id| !current.contains(id.as_str()))
            .cloned()
            .collect();
        let new_events = rows
            .iter()
            .filter(|row| !stored.contains(&row.source_event_id))
            .filter(|row| !others.iter().any(|other| same_gig(row, other)))
            .count();
        self.store
            .apply_sweep(
                source,
                &artist.mbid_lower,
                rows,
                deletes,
                self.clock.now_ms(),
            )
            .await?;
        if new_events > 0 {
            self.notify_followers(artist, new_events).await;
        }
        Ok(new_events)
    }

    /// Best-effort `concerts_new` fan-out to the artist's followers.
    async fn notify_followers(&self, artist: &SweepArtist, new_events: usize) {
        let followers = match self.store.followers(&artist.mbid_lower).await {
            Ok(followers) => followers,
            Err(error) => {
                tracing::warn!(artist = %artist.mbid_lower, %error, "concerts_new skipped: followers unreadable");
                return;
            }
        };
        let event = ConcertsNew {
            artist_mbid: artist.mbid.clone(),
            artist_name: artist.name.clone(),
            new_events,
        };
        for user_id in &followers {
            self.events.concerts_new(user_id, &event);
        }
    }
}

struct ArtistDone {
    new_events: usize,
    network_calls: usize,
}

/// Wait between artists unless the sweep is stopped first. False once it is.
pub(super) async fn pause(delay: Duration, stop: &CancellationToken) -> bool {
    tokio::select! {
        biased;
        () = stop.cancelled() => false,
        () = tokio::time::sleep(delay) => true,
    }
}

/// Bound one source call for one artist.
pub(super) async fn timed<T>(
    fetch: impl Future<Output = Result<T, ProviderError>>,
) -> Result<T, ArtistError> {
    match tokio::time::timeout(FETCH_TIMEOUT, fetch).await {
        Ok(result) => result.map_err(ArtistError::from),
        Err(_) => Err(ArtistError::Source("timed out".to_owned())),
    }
}

impl EventsWatcher for ConcertsSweep {
    fn run_sweep(
        &self,
        skip_recent_hours: Option<f64>,
        stop: CancellationToken,
    ) -> BoxFuture<'_, Result<SweepEnd, String>> {
        Box::pin(async move {
            self.run(skip_recent_hours, &stop)
                .await
                .map(|(end, _)| end)
                .map_err(|error| error.to_string())
        })
    }
}
