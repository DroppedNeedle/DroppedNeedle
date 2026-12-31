//! JamBase's single-artist sweep path: MBID probe, cached name-search
//! fallback, billed-call pacing seeded from SQLite after a restart, and
//! tombstone handling (merged one-hop follow, deleted invalidation).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::jobs::events_watcher::SweepEnd;
use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::jambase::{JbArtist, SOURCE as JAMBASE_SOURCE};

use super::matching::{Confidence, EventRow, MatchBasis, SweepArtist, strict_name_key};
use super::models::EventSource;
use super::providers::jambase::{
    ArtistAnswer, classify_artist, map_events, normalize_jambase_id, pick_search_artist,
    search_query,
};
use super::providers::{DailyBudget, Resolution};
use super::store::{CheckOutcome, CheckState, ResolutionState, StoreError};
use super::sweep::{
    ArtistError, ConcertsSweep, RECENT_CHECK_WINDOW_MS, RESOLUTION_TTL_MS, SweepSummary, pause,
    timed,
};

/// How long an unfollowed library artist's JamBase "no match" is cached.
const JAMBASE_LIBRARY_NONE_TTL_MS: i64 = 30 * 86_400_000;

/// Bounded timestamps of JamBase billed calls inside the recent budget
/// window, seeded once from SQLite when a setup instance first sweeps.
#[derive(Debug, Default)]
pub(crate) struct JamBaseCallLog {
    calls: VecDeque<i64>,
    seeded: bool,
}

impl JamBaseCallLog {
    const CAP: usize = 1024;

    /// An unseeded empty log.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn prune(&mut self, now_ms: i64) {
        let cutoff = now_ms - RECENT_CHECK_WINDOW_MS;
        self.calls.retain(|at| *at > cutoff);
    }

    fn record(&mut self, now_ms: i64) {
        self.prune(now_ms);
        while self.calls.len() >= Self::CAP {
            self.calls.pop_front();
        }
        self.calls.push_back(now_ms);
    }

    fn billed_recent(&self, now_ms: i64) -> usize {
        let cutoff = now_ms - RECENT_CHECK_WINDOW_MS;
        self.calls.iter().filter(|at| **at > cutoff).count()
    }

    fn seed(&mut self, now_ms: i64, checks: &[CheckState], resolutions: &[ResolutionState]) {
        let cutoff = now_ms - RECENT_CHECK_WINDOW_MS;
        let mut seed_calls: Vec<i64> = Vec::new();
        let checks_by_artist: HashMap<&str, &CheckState> = checks
            .iter()
            .map(|check| (check.artist_mbid_lower.as_str(), check))
            .collect();
        let mut with_resolution: HashSet<&str> = HashSet::new();
        for resolution in resolutions {
            let artist = resolution.artist_mbid_lower.as_str();
            with_resolution.insert(artist);
            let check = checks_by_artist.get(artist).copied();
            let res_fresh = resolution.resolved_at > cutoff;
            let ok_check_fresh = check.is_some_and(|check| {
                check.last_status == Some(CheckOutcome::Ok) && check.last_checked_at > cutoff
            });
            let error_check_fresh = check.is_some_and(|check| {
                check.last_status == Some(CheckOutcome::Error) && check.last_checked_at > cutoff
            });
            match resolution.basis {
                MatchBasis::None => {
                    if res_fresh {
                        seed_calls.push(resolution.resolved_at);
                    } else if error_check_fresh && let Some(check) = check {
                        seed_calls.push(check.last_checked_at);
                    }
                }
                MatchBasis::Mbid => {
                    if res_fresh {
                        seed_calls.push(resolution.resolved_at);
                    } else if (ok_check_fresh || error_check_fresh)
                        && let Some(check) = check
                    {
                        seed_calls.push(check.last_checked_at);
                    }
                }
                MatchBasis::ExactName => match (res_fresh, ok_check_fresh) {
                    (true, true) => {
                        seed_calls.push(resolution.resolved_at);
                        if let Some(check) = check {
                            seed_calls.push(check.last_checked_at);
                        }
                    }
                    (true, false) => seed_calls.push(resolution.resolved_at),
                    (false, true) => {
                        if let Some(check) = check {
                            seed_calls.push(check.last_checked_at);
                        }
                    }
                    (false, false) => {
                        if error_check_fresh && let Some(check) = check {
                            seed_calls.push(check.last_checked_at);
                        }
                    }
                },
            }
        }
        for check in checks {
            if with_resolution.contains(check.artist_mbid_lower.as_str()) {
                continue;
            }
            if check.last_status.is_some() && check.last_checked_at > cutoff {
                seed_calls.push(check.last_checked_at);
            }
        }
        seed_calls.sort_unstable();
        for at in seed_calls {
            while self.calls.len() >= Self::CAP {
                self.calls.pop_front();
            }
            self.calls.push_back(at);
        }
    }
}

impl ConcertsSweep {
    /// JamBase's pass: billed calls are paced from the shared in-memory call
    /// log (seeded once from SQLite), and artists are walked until the day's
    /// billed allowance runs out rather than truncated up front.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn sweep_jambase_source(
        &self,
        key: &str,
        active_sources: &HashSet<EventSource>,
        artists: &[SweepArtist],
        budget: DailyBudget,
        skip_recent_hours: Option<f64>,
        horizon: &str,
        stop: &CancellationToken,
    ) -> Result<(SweepEnd, SweepSummary), StoreError> {
        let now_ms = self.clock.now_ms();
        self.seed_jambase_calls_once(now_ms).await?;
        let billed_today = {
            let log = self
                .jambase_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            log.billed_recent(now_ms)
        };
        let calls_left = budget
            .daily
            .saturating_sub(billed_today)
            .min(budget.remaining_spendable);
        if calls_left == 0 {
            return Ok((SweepEnd::Finished, SweepSummary::default()));
        }
        let artists = self
            .prioritized_artists(EventSource::Jambase, artists, skip_recent_hours)
            .await?
            .0;
        if artists.is_empty() {
            return Ok((SweepEnd::Finished, SweepSummary::default()));
        }
        let initial_calls_left = calls_left;
        let mut state = JamBaseSweepState {
            calls_left,
            log: Arc::clone(&self.jambase_calls),
            now_ms,
            stats: JamBaseSweepStats::default(),
        };
        let mut summary = SweepSummary::default();
        for (index, artist) in artists.iter().enumerate() {
            if state.calls_left == 0 {
                break;
            }
            let outcome = tokio::select! {
                biased;
                () = stop.cancelled() => return Ok((SweepEnd::Stopped, summary)),
                outcome = self.process_jambase_artist(
                    key,
                    active_sources,
                    artist,
                    &mut state,
                    horizon,
                ) => outcome,
            };
            let network_calls = match outcome {
                Ok(JamBaseArtistOutcome::Done {
                    new_events,
                    network_calls,
                }) => {
                    summary.artists_swept += 1;
                    summary.events_new += new_events;
                    network_calls
                }
                Ok(JamBaseArtistOutcome::BudgetExhausted) => break,
                Err(ArtistError::Source(cause)) => {
                    tracing::warn!(source = "jambase", artist = %artist.mbid_lower, %cause, "events source unavailable");
                    if let Err(error) = self
                        .store
                        .record_failure(
                            EventSource::Jambase,
                            &artist.mbid_lower,
                            cause,
                            self.clock.now_ms(),
                        )
                        .await
                    {
                        tracing::error!(source = "jambase", artist = %artist.mbid_lower, %error, "events cursor write failed");
                    }
                    summary.artists_swept += 1;
                    summary.errors += 1;
                    1
                }
                Err(ArtistError::Store(error)) => {
                    tracing::error!(source = "jambase", artist = %artist.mbid_lower, %error, "events sweep store failure");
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
        tracing::info!(
            source = "jambase",
            artists = summary.artists_swept,
            mbid_misses = state.stats.mbid_misses,
            name_searches = state.stats.name_searches,
            billed_calls = initial_calls_left.saturating_sub(state.calls_left),
            "jambase sweep complete"
        );
        Ok((SweepEnd::Finished, summary))
    }

    /// Seed the JamBase call log once per setup instance from SQLite's
    /// recent checks and resolutions, so a restart never spends the window
    /// twice.
    async fn seed_jambase_calls_once(&self, now_ms: i64) -> Result<(), StoreError> {
        {
            let log = self
                .jambase_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if log.seeded {
                return Ok(());
            }
        }
        let cutoff = now_ms - RECENT_CHECK_WINDOW_MS;
        let checks = self
            .store
            .check_states(EventSource::Jambase, cutoff)
            .await?;
        let resolutions = self
            .store
            .resolution_states(EventSource::Jambase, cutoff)
            .await?;
        let mut log = self
            .jambase_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !log.seeded {
            log.seed(now_ms, &checks, &resolutions);
            log.seeded = true;
        }
        Ok(())
    }

    /// Sweep one artist on JamBase through the MBID-probe and cached
    /// name-search path, tracking billed calls against the day's budget.
    async fn process_jambase_artist(
        &self,
        key: &str,
        active_sources: &HashSet<EventSource>,
        artist: &SweepArtist,
        state: &mut JamBaseSweepState,
        horizon: &str,
    ) -> Result<JamBaseArtistOutcome, ArtistError> {
        let cached = self
            .store
            .resolution(EventSource::Jambase, &artist.mbid_lower)
            .await?;
        let now_ms = state.now_ms;
        let (fresh, expired_exact) = match &cached {
            Some((resolution, resolved_at)) => {
                let ttl = match resolution.basis {
                    MatchBasis::None if !artist.followed => JAMBASE_LIBRARY_NONE_TTL_MS,
                    _ => RESOLUTION_TTL_MS,
                };
                if now_ms - resolved_at <= ttl {
                    (Some(resolution.clone()), None)
                } else if resolution.basis == MatchBasis::ExactName {
                    (
                        None,
                        resolution
                            .ids
                            .first()
                            .and_then(|id| normalize_jambase_id(id)),
                    )
                } else {
                    (None, None)
                }
            }
            None => (None, None),
        };
        let mut ctx = JamBaseArtistCtx {
            key,
            artist,
            state,
            network_calls: 0,
            reprobed: false,
        };
        let mut phase = match fresh {
            Some(resolution) => Phase::Fresh(resolution),
            None => Phase::Uncached { expired_exact },
        };
        loop {
            let result = match &phase {
                Phase::Fresh(resolution) => {
                    self.attempt_jambase_fresh(&mut ctx, resolution).await?
                }
                Phase::Uncached { expired_exact } => {
                    self.attempt_jambase_uncached(&mut ctx, expired_exact.as_deref())
                        .await?
                }
                Phase::Reprobe => self.attempt_jambase_uncached(&mut ctx, None).await?,
            };
            match result {
                AttemptResult::Complete(rows) => {
                    let new_events = self
                        .apply_artist_rows(
                            EventSource::Jambase,
                            active_sources,
                            artist,
                            rows,
                            horizon,
                        )
                        .await?;
                    return Ok(JamBaseArtistOutcome::Done {
                        new_events,
                        network_calls: ctx.network_calls,
                    });
                }
                AttemptResult::BudgetExhausted => {
                    return Ok(JamBaseArtistOutcome::BudgetExhausted);
                }
                AttemptResult::TombstoneRemoved => {
                    if ctx.reprobed {
                        return Err(ProviderError::Invalid {
                            provider: JAMBASE_SOURCE,
                            reason: "the artist is still a tombstone after one re-probe",
                        }
                        .into());
                    }
                    ctx.reprobed = true;
                    phase = Phase::Reprobe;
                }
            }
        }
    }

    /// One JamBase artist-by-id call, charging the call log when billed.
    async fn jambase_artist_by_id(
        &self,
        ctx: &mut JamBaseArtistCtx<'_>,
        qualified_id: &str,
    ) -> Result<Option<JbArtist>, ArtistError> {
        ctx.network_calls += 1;
        let outcome = timed(self.sources.jambase_artist_by_id(ctx.key, qualified_id)).await?;
        ctx.state.record(outcome.billed);
        outcome.result.map_err(ArtistError::from)
    }

    /// One JamBase name-search call, charging the call log when billed.
    async fn jambase_search_artists(
        &self,
        ctx: &mut JamBaseArtistCtx<'_>,
        name: &str,
    ) -> Result<Vec<JbArtist>, ArtistError> {
        ctx.network_calls += 1;
        ctx.state.stats.name_searches += 1;
        let outcome = timed(self.sources.jambase_search_artists(ctx.key, name)).await?;
        ctx.state.record(outcome.billed);
        outcome.result.map_err(ArtistError::from)
    }

    /// Look up one JamBase artist id, handling tombstones (persist a merge
    /// target and follow at most one hop; delete a removed resolution).
    async fn lookup_jambase_artist(
        &self,
        ctx: &mut JamBaseArtistCtx<'_>,
        qualified_id: &str,
        direct_basis: MatchBasis,
        refresh_exact: bool,
        persist_mbid: bool,
    ) -> Result<ArtistLookup, ArtistError> {
        let Some(found) = self.jambase_artist_by_id(ctx, qualified_id).await? else {
            return Ok(ArtistLookup::Absent);
        };
        match classify_artist(found)? {
            ArtistAnswer::Live { artist, id } => {
                if direct_basis == MatchBasis::ExactName {
                    self.exact_name_live(ctx, artist, id, refresh_exact).await
                } else {
                    if persist_mbid {
                        let resolution = Resolution {
                            basis: MatchBasis::Mbid,
                            ids: vec![ctx.artist.mbid_lower.clone()],
                        };
                        self.store
                            .set_resolution(
                                EventSource::Jambase,
                                &ctx.artist.mbid_lower,
                                resolution,
                                ctx.state.now_ms,
                            )
                            .await?;
                    }
                    Ok(ArtistLookup::Live {
                        artist,
                        id,
                        basis: MatchBasis::Mbid,
                    })
                }
            }
            ArtistAnswer::Removed => {
                self.store
                    .delete_resolution(EventSource::Jambase, &ctx.artist.mbid_lower)
                    .await?;
                if ctx.state.calls_left == 0 {
                    return Ok(ArtistLookup::BudgetExhausted);
                }
                Ok(ArtistLookup::Removed)
            }
            ArtistAnswer::Merged { target_id } => {
                let resolution = Resolution {
                    basis: MatchBasis::ExactName,
                    ids: vec![target_id.clone()],
                };
                self.store
                    .set_resolution(
                        EventSource::Jambase,
                        &ctx.artist.mbid_lower,
                        resolution,
                        ctx.state.now_ms,
                    )
                    .await?;
                if ctx.state.calls_left == 0 {
                    return Ok(ArtistLookup::BudgetExhausted);
                }
                let Some(found) = self.jambase_artist_by_id(ctx, &target_id).await? else {
                    self.store
                        .delete_resolution(EventSource::Jambase, &ctx.artist.mbid_lower)
                        .await?;
                    return Ok(ArtistLookup::Absent);
                };
                match classify_artist(found)? {
                    ArtistAnswer::Live { artist, id } => {
                        self.exact_name_live(ctx, artist, id, false).await
                    }
                    ArtistAnswer::Merged { .. } | ArtistAnswer::Removed => {
                        Err(ProviderError::Invalid {
                            provider: JAMBASE_SOURCE,
                            reason: "the merged artist is another tombstone",
                        }
                        .into())
                    }
                }
            }
        }
    }

    /// Apply the exact-name live rules: upgrade to MBID when the entity
    /// carries ours, veto a conflicting MBID into a `None` resolution, or
    /// keep/refresh the exact-name resolution.
    async fn exact_name_live(
        &self,
        ctx: &mut JamBaseArtistCtx<'_>,
        artist: JbArtist,
        id: String,
        refresh_exact: bool,
    ) -> Result<ArtistLookup, ArtistError> {
        let mbids = artist.musicbrainz_ids();
        if mbids.iter().any(|mbid| mbid == &ctx.artist.mbid_lower) {
            let resolution = Resolution {
                basis: MatchBasis::Mbid,
                ids: vec![ctx.artist.mbid_lower.clone()],
            };
            self.store
                .set_resolution(
                    EventSource::Jambase,
                    &ctx.artist.mbid_lower,
                    resolution,
                    ctx.state.now_ms,
                )
                .await?;
            return Ok(ArtistLookup::Live {
                artist,
                id,
                basis: MatchBasis::Mbid,
            });
        }
        if !mbids.is_empty() {
            self.store
                .set_resolution(
                    EventSource::Jambase,
                    &ctx.artist.mbid_lower,
                    Resolution {
                        basis: MatchBasis::None,
                        ids: Vec::new(),
                    },
                    ctx.state.now_ms,
                )
                .await?;
            return Ok(ArtistLookup::Vetoed);
        }
        if refresh_exact {
            let resolution = Resolution {
                basis: MatchBasis::ExactName,
                ids: vec![id.clone()],
            };
            self.store
                .set_resolution(
                    EventSource::Jambase,
                    &ctx.artist.mbid_lower,
                    resolution,
                    ctx.state.now_ms,
                )
                .await?;
        }
        Ok(ArtistLookup::Live {
            artist,
            id,
            basis: MatchBasis::ExactName,
        })
    }

    /// Resolve a fresh cached JamBase resolution.
    async fn attempt_jambase_fresh(
        &self,
        ctx: &mut JamBaseArtistCtx<'_>,
        resolution: &Resolution,
    ) -> Result<AttemptResult, ArtistError> {
        match resolution.basis {
            MatchBasis::None => Ok(AttemptResult::Complete(Vec::new())),
            MatchBasis::Mbid => {
                if ctx.state.calls_left == 0 {
                    return Ok(AttemptResult::BudgetExhausted);
                }
                let qualified_id = resolution
                    .ids
                    .first()
                    .and_then(|id| normalize_jambase_id(id))
                    .unwrap_or_else(|| format!("musicbrainz:{}", ctx.artist.mbid_lower));
                let lookup = self
                    .lookup_jambase_artist(ctx, &qualified_id, MatchBasis::Mbid, false, false)
                    .await?;
                match lookup {
                    ArtistLookup::Live { artist, id, basis } => Ok(AttemptResult::Complete(
                        map_events(&artist, ctx.artist, &id, confidence_for(basis)),
                    )),
                    ArtistLookup::Vetoed => Ok(AttemptResult::Complete(Vec::new())),
                    ArtistLookup::Absent => {
                        record_mbid_miss(ctx);
                        self.attempt_jambase_name_search(ctx).await
                    }
                    ArtistLookup::Removed => Ok(AttemptResult::TombstoneRemoved),
                    ArtistLookup::BudgetExhausted => Ok(AttemptResult::BudgetExhausted),
                }
            }
            MatchBasis::ExactName => {
                let Some(id) = resolution
                    .ids
                    .first()
                    .and_then(|id| normalize_jambase_id(id))
                else {
                    return self.attempt_jambase_uncached(ctx, None).await;
                };
                if ctx.state.calls_left == 0 {
                    return Ok(AttemptResult::BudgetExhausted);
                }
                let lookup = self
                    .lookup_jambase_artist(ctx, &id, MatchBasis::ExactName, false, false)
                    .await?;
                match lookup {
                    ArtistLookup::Live { artist, id, basis } => Ok(AttemptResult::Complete(
                        map_events(&artist, ctx.artist, &id, confidence_for(basis)),
                    )),
                    ArtistLookup::Vetoed => Ok(AttemptResult::Complete(Vec::new())),
                    ArtistLookup::Absent => self.attempt_jambase_uncached(ctx, None).await,
                    ArtistLookup::Removed => Ok(AttemptResult::TombstoneRemoved),
                    ArtistLookup::BudgetExhausted => Ok(AttemptResult::BudgetExhausted),
                }
            }
        }
    }

    /// Resolve an uncached or expired JamBase artist: probe the MBID first,
    /// optionally retry a previously cached exact-name JamBase id, then fall
    /// back to a name search.
    async fn attempt_jambase_uncached(
        &self,
        ctx: &mut JamBaseArtistCtx<'_>,
        expired_exact: Option<&str>,
    ) -> Result<AttemptResult, ArtistError> {
        if ctx.state.calls_left == 0 {
            return Ok(AttemptResult::BudgetExhausted);
        }
        let mbid_id = format!("musicbrainz:{}", ctx.artist.mbid_lower);
        let lookup = self
            .lookup_jambase_artist(ctx, &mbid_id, MatchBasis::Mbid, false, true)
            .await?;
        match lookup {
            ArtistLookup::Live { artist, id, basis } => {
                return Ok(AttemptResult::Complete(map_events(
                    &artist,
                    ctx.artist,
                    &id,
                    confidence_for(basis),
                )));
            }
            ArtistLookup::Vetoed => return Ok(AttemptResult::Complete(Vec::new())),
            ArtistLookup::BudgetExhausted => return Ok(AttemptResult::BudgetExhausted),
            ArtistLookup::Removed => return Ok(AttemptResult::TombstoneRemoved),
            ArtistLookup::Absent => record_mbid_miss(ctx),
        }
        if let Some(old_id) = expired_exact {
            if ctx.state.calls_left == 0 {
                return Ok(AttemptResult::BudgetExhausted);
            }
            let lookup = self
                .lookup_jambase_artist(ctx, old_id, MatchBasis::ExactName, true, false)
                .await?;
            match lookup {
                ArtistLookup::Live { artist, id, basis } => {
                    return Ok(AttemptResult::Complete(map_events(
                        &artist,
                        ctx.artist,
                        &id,
                        confidence_for(basis),
                    )));
                }
                ArtistLookup::Vetoed => return Ok(AttemptResult::Complete(Vec::new())),
                ArtistLookup::Absent => {}
                ArtistLookup::Removed => return Ok(AttemptResult::TombstoneRemoved),
                ArtistLookup::BudgetExhausted => return Ok(AttemptResult::BudgetExhausted),
            }
        }
        self.attempt_jambase_name_search(ctx).await
    }

    /// Search JamBase by artist name, accept a unique match, persist the
    /// resolution immediately and fetch its events when needed.
    async fn attempt_jambase_name_search(
        &self,
        ctx: &mut JamBaseArtistCtx<'_>,
    ) -> Result<AttemptResult, ArtistError> {
        let query = search_query(&ctx.artist.name);
        if strict_name_key(&ctx.artist.name).is_empty() || query.is_empty() {
            self.store
                .set_resolution(
                    EventSource::Jambase,
                    &ctx.artist.mbid_lower,
                    Resolution {
                        basis: MatchBasis::None,
                        ids: Vec::new(),
                    },
                    ctx.state.now_ms,
                )
                .await?;
            return Ok(AttemptResult::Complete(Vec::new()));
        }
        if ctx.state.calls_left == 0 {
            return Ok(AttemptResult::BudgetExhausted);
        }
        let candidates = self.jambase_search_artists(ctx, &query).await?;
        let Some(picked) = pick_search_artist(&candidates, ctx.artist) else {
            self.store
                .set_resolution(
                    EventSource::Jambase,
                    &ctx.artist.mbid_lower,
                    Resolution {
                        basis: MatchBasis::None,
                        ids: Vec::new(),
                    },
                    ctx.state.now_ms,
                )
                .await?;
            return Ok(AttemptResult::Complete(Vec::new()));
        };
        let resolution = match picked.basis {
            MatchBasis::Mbid => Resolution {
                basis: MatchBasis::Mbid,
                ids: vec![picked.id.clone()],
            },
            _ => Resolution {
                basis: MatchBasis::ExactName,
                ids: vec![picked.id.clone()],
            },
        };
        self.store
            .set_resolution(
                EventSource::Jambase,
                &ctx.artist.mbid_lower,
                resolution,
                ctx.state.now_ms,
            )
            .await?;
        if picked.artist.upcoming_events == Some(0)
            && !self.has_stored_jambase_rows(&ctx.artist.mbid_lower).await?
        {
            return Ok(AttemptResult::Complete(Vec::new()));
        }
        if ctx.state.calls_left == 0 {
            return Ok(AttemptResult::BudgetExhausted);
        }
        let lookup = self
            .lookup_jambase_artist(ctx, &picked.id, picked.basis, false, false)
            .await?;
        match lookup {
            ArtistLookup::Live { artist, id, basis } => Ok(AttemptResult::Complete(map_events(
                &artist,
                ctx.artist,
                &id,
                confidence_for(basis),
            ))),
            ArtistLookup::Vetoed => Ok(AttemptResult::Complete(Vec::new())),
            ArtistLookup::Absent => {
                self.store
                    .set_resolution(
                        EventSource::Jambase,
                        &ctx.artist.mbid_lower,
                        Resolution {
                            basis: MatchBasis::None,
                            ids: Vec::new(),
                        },
                        ctx.state.now_ms,
                    )
                    .await?;
                Ok(AttemptResult::Complete(Vec::new()))
            }
            ArtistLookup::Removed => Ok(AttemptResult::TombstoneRemoved),
            ArtistLookup::BudgetExhausted => Ok(AttemptResult::BudgetExhausted),
        }
    }

    /// Whether the artist has any stored JamBase feed row.
    async fn has_stored_jambase_rows(&self, artist_mbid_lower: &str) -> Result<bool, StoreError> {
        Ok(self
            .store
            .artist_events(artist_mbid_lower)
            .await?
            .iter()
            .any(|row| row.source == EventSource::Jambase))
    }
}

enum JamBaseArtistOutcome {
    Done {
        new_events: usize,
        network_calls: usize,
    },
    BudgetExhausted,
}

enum Phase {
    Fresh(Resolution),
    Uncached { expired_exact: Option<String> },
    Reprobe,
}

enum AttemptResult {
    Complete(Vec<EventRow>),
    BudgetExhausted,
    TombstoneRemoved,
}

enum ArtistLookup {
    Live {
        artist: JbArtist,
        id: String,
        basis: MatchBasis,
    },
    Vetoed,
    Absent,
    Removed,
    BudgetExhausted,
}

#[derive(Default)]
struct JamBaseSweepStats {
    mbid_misses: usize,
    name_searches: usize,
}

struct JamBaseSweepState {
    calls_left: usize,
    log: Arc<Mutex<JamBaseCallLog>>,
    now_ms: i64,
    stats: JamBaseSweepStats,
}

impl JamBaseSweepState {
    fn record(&mut self, billed: bool) {
        if billed {
            self.calls_left = self.calls_left.saturating_sub(1);
            let mut log = self
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            log.record(self.now_ms);
        }
    }
}

struct JamBaseArtistCtx<'a> {
    key: &'a str,
    artist: &'a SweepArtist,
    state: &'a mut JamBaseSweepState,
    network_calls: usize,
    reprobed: bool,
}

fn confidence_for(basis: MatchBasis) -> Confidence {
    if basis == MatchBasis::Mbid {
        Confidence::Mbid
    } else {
        Confidence::Name
    }
}

fn record_mbid_miss(ctx: &mut JamBaseArtistCtx<'_>) {
    ctx.state.stats.mbid_misses += 1;
    tracing::debug!(
        artist = %ctx.artist.mbid_lower,
        "jambase mbid lookup missed; falling back to name search"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(artist: &str, at: i64, status: CheckOutcome) -> CheckState {
        CheckState {
            artist_mbid_lower: artist.to_owned(),
            last_checked_at: at,
            last_status: Some(status),
        }
    }

    fn resolution(artist: &str, basis: MatchBasis, at: i64) -> ResolutionState {
        ResolutionState {
            artist_mbid_lower: artist.to_owned(),
            basis,
            resolved_at: at,
        }
    }

    #[test]
    fn seed_counts_recent_billed_calls_by_resolution_and_check_state() {
        let now = 100_000_000;
        let fresh = now - 1_000_000;
        let old = now - RECENT_CHECK_WINDOW_MS - 1_000_000;
        let resolutions = vec![
            resolution("none-fresh", MatchBasis::None, fresh),
            resolution("none-old", MatchBasis::None, old),
            resolution("none-error", MatchBasis::None, old),
            resolution("mbid-res", MatchBasis::Mbid, fresh),
            resolution("mbid-check", MatchBasis::Mbid, old),
            resolution("mbid-error", MatchBasis::Mbid, old),
            resolution("name-both", MatchBasis::ExactName, fresh),
            resolution("name-res", MatchBasis::ExactName, fresh),
            resolution("name-check", MatchBasis::ExactName, old),
            resolution("name-old", MatchBasis::ExactName, old),
            resolution("name-error", MatchBasis::ExactName, old),
        ];
        let checks = vec![
            check("none-fresh", fresh, CheckOutcome::Ok),
            check("none-old", fresh, CheckOutcome::Ok),
            check("none-error", fresh, CheckOutcome::Error),
            check("mbid-res", old, CheckOutcome::Ok),
            check("mbid-check", fresh, CheckOutcome::Ok),
            check("mbid-error", fresh, CheckOutcome::Error),
            check("name-both", fresh, CheckOutcome::Ok),
            check("name-res", old, CheckOutcome::Ok),
            check("name-check", fresh, CheckOutcome::Ok),
            check("name-old", old, CheckOutcome::Ok),
            check("name-error", fresh, CheckOutcome::Error),
            check("legacy-ok", fresh, CheckOutcome::Ok),
            check("legacy-error", fresh, CheckOutcome::Error),
            check("legacy-old", old, CheckOutcome::Ok),
        ];
        let mut log = JamBaseCallLog::new();
        log.seed(now, &checks, &resolutions);
        // none-fresh 1, none-old 0, none-error 1, mbid-res 1, mbid-check 1,
        // mbid-error 1, name-both 2, name-res 1, name-check 1, name-old 0,
        // name-error 1, legacy-ok 1, legacy-error 1.
        assert_eq!(log.billed_recent(now), 12);
        log.seeded = true;
    }

    #[test]
    fn call_log_is_bounded_and_ages_out_of_the_window() {
        let now = 100_000_000;
        let mut log = JamBaseCallLog::new();
        for _ in 0..(JamBaseCallLog::CAP + 10) {
            log.record(now);
        }
        assert_eq!(log.calls.len(), JamBaseCallLog::CAP);
        assert_eq!(log.billed_recent(now), JamBaseCallLog::CAP);
        assert_eq!(log.billed_recent(now + RECENT_CHECK_WINDOW_MS + 1), 0);
    }
}
