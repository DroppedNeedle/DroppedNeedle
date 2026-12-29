//! Stateless Queue DJ pick engine (`POST /api/v3/sound/dj/picks`) implementing
//! all seven tape personalities (`bridge`, `freeze`, `deep_cut`, `lineage`,
//! `scout`, `arc`, `timepiece`) with ZERO outbound HTTP calls.
//!
//! Fetches `SoundIndex` + `AlbumAllow` + `Feedback` + `SkipProfile` + restricted
//! `may_play_on` ONCE per request, enforcing `Keep::Mine` seed visibility,
//! `Feedback`, `may_play_on` before candidate truncation, `play_unrated`,
//! `drift`, `familiarity`, and Mastering-Aware copy preference.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::sound::path::smoothness_pct;
use droppedneedle_library::sound::{
    AlbumAllow, Closeness, SoundError, SoundIndex, SoundSearch, SoundViewScope, dot200,
};
use rusqlite::params;

use super::dj_extra::{arc_picks, deep_cut_picks, timepiece_picks};
use super::dj_lineage::lineage_picks;
use super::dj_scout::scout_picks;
use super::map::hydrate_tracks;
use super::mastering::{
    is_restricted_unplayable, load_restricted_extra_playable, prefer_best_mastered_copies_where,
};
use super::models::{
    DjDrift, DjFamiliarity, DjPick, DjPickKind, DjPicksRequest, DjPicksResponse, QueueDjMode,
};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::feedback::Feedback;
use crate::discover::skips::SkipProfile;

/// Maximum track/release-group ids accepted in `exclude_track_ids`.
const MAX_EXCLUDE: usize = 200;
/// Maximum trace length in Unicode scalar values.
const MAX_TRACE_CHARS: usize = 48;
/// Maximum blended score accepted by `Freeze` DJ (scaled by `DjDrift`).
const FREEZE_CUT_OFF: f32 = 0.25;
/// Soft penalty in `Freeze` DJ for repeating the current or anchor artist.
const FREEZE_SAME_ARTIST_PENALTY: f32 = 0.03;
/// Soft penalty in `Freeze` DJ for repeating the current or anchor album.
const FREEZE_SAME_ALBUM_PENALTY: f32 = 0.02;
/// Soft penalty across DJ modes for short `1..=75s` skits (`0` = unknown gets `0`).
const DJ_SKIT_PENALTY: f32 = 0.06;
/// Bounded candidate pool size for `Freeze`, `Lineage`, `Arc`, `Timepiece`, and `Scout` Tier 3.
pub(super) const BOUNDED_CANDIDATE_POOL: usize = 200;
/// Same-artist duplicate audio threshold (when neither track has a recording MBID).
const SAME_ARTIST_DUPE_DIST: f32 = 0.008;

/// Single-snapshot request context shared across all DJ modes (zero redundant
/// `SoundSearch::mark()` or `allow_for_principal` calls per request).
pub(super) struct DjCtx {
    pub(super) cur_id: String,
    pub(super) scope: SoundViewScope,
    pub(super) now_ms: i64,
    pub(super) index: Arc<SoundIndex>,
    pub(super) allow: AlbumAllow,
    /// Caller's own `Mine` allow set (always resolved when `scope == Server`
    /// for restricted users, or in `Scout` mode).
    pub(super) own_allow: Option<AlbumAllow>,
    /// Restricted user's `may_play_on`-verified extra track ids outside `own_allow`.
    pub(super) extra_playable: Option<HashSet<String>>,
    pub(super) skips: SkipProfile,
    pub(super) feedback: Feedback,
    pub(super) exclude: HashSet<String>,
    pub(super) drift: DjDrift,
    pub(super) familiarity: DjFamiliarity,
}

/// Radius multiplier for `DjDrift`.
#[inline]
pub(super) const fn drift_scale(drift: DjDrift) -> f32 {
    match drift {
        DjDrift::Tight => 0.72,
        DjDrift::Balanced => 1.0,
        DjDrift::Adventurous => 1.40,
    }
}

/// Soft skit guard for Queue DJ modes (`1..=75s` penalized; unknown `0` gets `0.0`).
#[inline]
pub(super) const fn skit_penalty(duration_s: u16) -> f32 {
    if duration_s >= 1 && duration_s <= 75 {
        DJ_SKIT_PENALTY
    } else {
        0.0
    }
}

/// Cosine distance between two unit-normalized vectors using 8-acc `dot200`.
#[inline]
pub(super) fn unit_distance(a: &[f32], b: &[f32]) -> f32 {
    (1.0 - dot200(a, b)).max(0.0)
}

/// Clip a trace cleanly to at most [`MAX_TRACE_CHARS`] characters.
pub(super) fn clip_trace(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_TRACE_CHARS {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(MAX_TRACE_CHARS - 3).collect();
    format!("{}...", prefix.trim_end())
}

/// Truncate a title or artist name to fit inside a short evidence trace.
pub(super) fn short_label(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars <= 3 {
        return trimmed.chars().take(max_chars).collect();
    }
    let prefix: String = trimmed.chars().take(max_chars - 3).collect();
    format!("{}...", prefix.trim_end())
}

/// Human-readable acoustic closeness phrase for DJ traces.
pub(super) const fn closeness_word(closeness: Closeness) -> &'static str {
    match closeness {
        Closeness::VeryClose => "very close",
        Closeness::Close => "close",
        Closeness::Further => "similar",
    }
}

/// Map a library track's [`LibraryPlace`] to its [`DjPickKind`].
pub(super) const fn local_pick_kind(place: LibraryPlace) -> DjPickKind {
    match place {
        LibraryPlace::Yours => DjPickKind::Local,
        LibraryPlace::OnServer | LibraryPlace::Waiting | LibraryPlace::NotHeld => {
            DjPickKind::ServerTrack
        }
    }
}

/// One bounded PK-indexed check returning tracks among `candidate_ids` excluded
/// by `min_rating` and `play_unrated` (when `play_unrated == Some(false)`,
/// unrated tracks are excluded too, matching `skipByRating`).
pub(super) async fn excluded_by_rating(
    deps: &SoundDeps,
    user_id: &str,
    min_rating: Option<u8>,
    play_unrated: Option<bool>,
    candidate_ids: &[String],
) -> Result<HashSet<String>, SoundApiError> {
    let allow_unrated = play_unrated.unwrap_or(true);
    let floor = min_rating.unwrap_or(1);
    if candidate_ids.is_empty()
        || (min_rating.is_none() && allow_unrated)
        || (floor <= 1 && allow_unrated)
    {
        return Ok(HashSet::new());
    }
    let ids_json =
        serde_json::to_string(candidate_ids).map_err(|e| SoundApiError::Internal(e.to_string()))?;
    let user = user_id.to_owned();
    let floor_i64 = i64::from(floor);

    if allow_unrated {
        let below = deps
            .db
            .read("sound.dj.rated_below", move |conn| {
                conn.prepare_cached(sql::TRACK_RATINGS_BELOW.text())?
                    .query_map(params![user, floor_i64, ids_json], |row| {
                        row.get::<_, String>(0)
                    })?
                    .collect::<rusqlite::Result<HashSet<String>>>()
                    .map_err(DbError::from)
            })
            .await?;
        return Ok(below);
    }

    let rated: HashMap<String, i64> = deps
        .db
        .read("sound.dj.ratings_for_ids", move |conn| {
            let rows = conn
                .prepare_cached(sql::TRACK_RATINGS_FOR_IDS.text())?
                .query_map(params![user, ids_json], sql::TrackRatingRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, DbError>(rows.into_iter().map(|r| (r.item_id, r.rating)).collect())
        })
        .await?;

    let mut excluded = HashSet::new();
    for id in candidate_ids {
        match rated.get(id) {
            Some(&rating) if rating >= floor_i64 => {}
            _ => {
                excluded.insert(id.clone());
            }
        }
    }
    Ok(excluded)
}

/// Filter candidates by `(min_rating, play_unrated)` and optionally re-rank
/// by caller's `DjFamiliarity` (`Favorites` / `DeepCuts`) using 1 bounded
/// `TRACK_PLAY_STATS` read.
pub(super) async fn apply_familiarity_and_rating(
    deps: &SoundDeps,
    user_id: &str,
    min_rating: Option<u8>,
    play_unrated: Option<bool>,
    familiarity: DjFamiliarity,
    mut candidates: Vec<(String, f32, u32, usize)>,
) -> Result<Vec<(String, f32, u32, usize)>, SoundApiError> {
    if candidates.is_empty() {
        return Ok(candidates);
    }
    let cand_ids: Vec<String> = candidates.iter().map(|(id, ..)| id.clone()).collect();
    let excluded = excluded_by_rating(deps, user_id, min_rating, play_unrated, &cand_ids).await?;
    if !excluded.is_empty() {
        candidates.retain(|(id, ..)| !excluded.contains(id));
    }
    if familiarity == DjFamiliarity::Mixed || candidates.is_empty() {
        return Ok(candidates);
    }
    let kept_ids: Vec<String> = candidates.iter().map(|(id, ..)| id.clone()).collect();
    let stats = play_stats(deps, user_id, &kept_ids).await?;
    for (track_id, score, _, _) in &mut candidates {
        let plays = stats.get(track_id).map_or(0, |(c, _)| *c);
        match familiarity {
            DjFamiliarity::Favorites => {
                let bonus = ((plays.max(0) as f32).ln_1p() * 0.025).min(0.06);
                *score = (*score - bonus).max(0.0);
            }
            DjFamiliarity::DeepCuts => {
                if plays > 0 {
                    *score += 0.035 + ((plays as f32).ln_1p() * 0.018).min(0.055);
                }
            }
            DjFamiliarity::Mixed => {}
        }
    }
    candidates.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    Ok(candidates)
}

/// One bounded indexed query fetching play count and last played timestamp for
/// `<= 250` candidate track ids (`idx_play_history_user_track`).
pub(super) async fn play_stats(
    deps: &SoundDeps,
    user_id: &str,
    candidate_ids: &[String],
) -> Result<HashMap<String, (i64, Option<i64>)>, SoundApiError> {
    if candidate_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids_json =
        serde_json::to_string(candidate_ids).map_err(|e| SoundApiError::Internal(e.to_string()))?;
    let user = user_id.to_owned();
    let rows = deps
        .db
        .read("sound.dj.play_stats", move |conn| {
            conn.prepare_cached(sql::TRACK_PLAY_STATS.text())?
                .query_map(params![user, ids_json], sql::TrackPlayStatRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::from)
        })
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.track_id,
                (row.play_count, row.last_played_at.map(|m| m.0)),
            )
        })
        .collect())
}

/// Keep a mastering-aware sibling swap only when the swapped track still clears
/// the caller's `(min_rating, play_unrated)` filter (zero extra DB reads when
/// no swap occurred).
pub(super) async fn guard_swapped_ratings(
    deps: &SoundDeps,
    user_id: &str,
    min_rating: Option<u8>,
    play_unrated: Option<bool>,
    raw_ids: &[String],
    mut upgraded_ids: Vec<String>,
) -> Result<Vec<String>, SoundApiError> {
    let swapped: Vec<String> = raw_ids
        .iter()
        .zip(&upgraded_ids)
        .filter(|(orig, upg)| orig != upg)
        .map(|(_, upg)| upg.clone())
        .collect();
    if swapped.is_empty() {
        return Ok(upgraded_ids);
    }
    let blocked = excluded_by_rating(deps, user_id, min_rating, play_unrated, &swapped).await?;
    if !blocked.is_empty() {
        for (orig, upg) in raw_ids.iter().zip(&mut upgraded_ids) {
            if orig != upg && blocked.contains(upg) {
                *upg = orig.clone();
            }
        }
    }
    Ok(upgraded_ids)
}

/// Dispatch `POST /api/v3/sound/dj/picks` across all seven Queue DJ modes with
/// zero outbound HTTP calls and a single `SoundIndex` + `AlbumAllow` snapshot.
pub(super) async fn dj_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
) -> Result<DjPicksResponse, SoundApiError> {
    let cur_id = req.current_track_id.trim();
    if cur_id.is_empty() {
        return Err(SoundApiError::InvalidInput(
            "current_track_id must be non-empty".to_owned(),
        ));
    }
    if req.exclude_track_ids.len() > MAX_EXCLUDE {
        return Err(SoundApiError::InvalidInput(format!(
            "exclude_track_ids may contain at most {MAX_EXCLUDE} ids"
        )));
    }
    if let Some(floor) = req.min_rating
        && !(1..=5).contains(&floor)
    {
        return Err(SoundApiError::InvalidInput(
            "min_rating must be between 1 and 5".to_owned(),
        ));
    }
    if let Some(limit) = req.limit
        && !(1..=5).contains(&limit)
    {
        return Err(SoundApiError::InvalidInput(
            "limit must be between 1 and 5".to_owned(),
        ));
    }

    deps.require_enabled()?;
    let now_ms = deps.clock.now_ms();
    let scope = req.view.unwrap_or(SoundViewScope::Mine);
    let need_own_allow =
        req.mode == QueueDjMode::Scout || (scope == SoundViewScope::Server && caller.restricted());

    // Fetch `SoundIndex` and `AlbumAllow` ONCE per request (eliminating 2-4x
    // redundant `SoundSearch::mark()` and `allow_for_principal` calls).
    let search_clone = deps.sound_search.clone();
    let caller_owned = caller.clone();
    let snapshot = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let own_allow = if need_own_allow {
                if scope == SoundViewScope::Mine {
                    Some(allow.clone())
                } else {
                    Some(search_clone.allow_for_principal(
                        &caller_owned,
                        SoundViewScope::Mine,
                        index,
                    )?)
                }
            } else {
                None
            };
            Ok::<_, SoundError>((Arc::clone(index), allow.clone(), own_allow))
        })
        .await?
        .ok_or(SoundApiError::SoundOff)??;
    let (index, allow, own_allow) = snapshot;

    // Close `Keep::Mine` seed-visibility leak across all Queue DJ modes:
    // if a referenced seed exists in the server index outside caller's library,
    // refuse with 404 instead of leaking acoustic neighbours of hidden tracks.
    if scope == SoundViewScope::Mine {
        let check_hidden = |tid: &str| -> bool {
            index
                .track(tid)
                .is_some_and(|track| !allow.allows(track.album_idx))
        };
        if check_hidden(cur_id)
            || req
                .anchor_track_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(check_hidden)
            || req
                .next_track_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(check_hidden)
        {
            return Err(SoundApiError::NotFound);
        }
    }

    let skips = SkipProfile::load(&deps.db, caller.user_id(), now_ms).await?;
    let feedback = Feedback::load(&deps.db, caller.user_id(), now_ms).await?;
    let extra_playable = if scope == SoundViewScope::Server || req.mode == QueueDjMode::Scout {
        load_restricted_extra_playable(&deps.db, caller, now_ms).await?
    } else {
        None
    };

    let mut exclude: HashSet<String> = req
        .exclude_track_ids
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    exclude.insert(cur_id.to_owned());

    let ctx = DjCtx {
        cur_id: cur_id.to_owned(),
        scope,
        now_ms,
        index,
        allow,
        own_allow,
        extra_playable,
        skips,
        feedback,
        exclude,
        drift: req.drift.unwrap_or(DjDrift::Balanced),
        familiarity: req.familiarity.unwrap_or(DjFamiliarity::Mixed),
    };

    match req.mode {
        QueueDjMode::Bridge => bridge_picks(deps, caller, req, &ctx).await,
        QueueDjMode::Freeze => freeze_picks(deps, caller, req, &ctx).await,
        QueueDjMode::DeepCut => deep_cut_picks(deps, caller, req, &ctx).await,
        QueueDjMode::Lineage => lineage_picks(deps, caller, req, &ctx).await,
        QueueDjMode::Scout => scout_picks(deps, caller, req, &ctx).await,
        QueueDjMode::Arc => arc_picks(deps, caller, req, &ctx).await,
        QueueDjMode::Timepiece => timepiece_picks(deps, caller, req, &ctx).await,
    }
}

/// Bridge DJ: insert 0..=3 adaptive stepping stones between `current_track_id`
/// and `next_track_id` based on acoustic gap.
async fn bridge_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    ctx: &DjCtx,
) -> Result<DjPicksResponse, SoundApiError> {
    let next_id = req
        .next_track_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            SoundApiError::InvalidInput("bridge mode requires next_track_id".to_owned())
        })?;
    if ctx.cur_id == next_id {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Bridge,
            picks: Vec::new(),
            status_note: Some("Next transition is already smooth (100%)".to_owned()),
        });
    }
    let Some(distance) = ctx.index.distance_between(&ctx.cur_id, next_id) else {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Bridge,
            picks: Vec::new(),
            status_note: Some("Current or upcoming track has not been analysed yet".to_owned()),
        });
    };
    if distance < 0.08 {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Bridge,
            picks: Vec::new(),
            status_note: Some(format!(
                "Next transition is already smooth ({}%)",
                smoothness_pct(distance)
            )),
        });
    }
    let adaptive_hops = if distance < 0.16 {
        1
    } else if distance < 0.28 {
        2
    } else {
        3
    };
    let hops = req
        .limit
        .map_or(adaptive_hops, |cap| adaptive_hops.min(cap));

    let mut extra_blocked: HashSet<String> = HashSet::new();
    let mut interior: Vec<(String, u8)> = Vec::new();
    for _attempt in 0..3 {
        let idx = Arc::clone(&ctx.index);
        let allow = ctx.allow.clone();
        let own_allow = ctx.own_allow.clone();
        let extra_playable = ctx.extra_playable.clone();
        let cur_owned = ctx.cur_id.clone();
        let next_owned = next_id.to_owned();
        let excl = ctx.exclude.clone();
        let rested = ctx.skips.rested.clone();
        let fb = ctx.feedback.clone();
        let blocked = extra_blocked.clone();

        let path = SoundSearch::run_cpu(move || {
            idx.journey(&cur_owned, &next_owned, &allow, hops + 2, &|t| {
                if excl.contains(&*t.track_id)
                    || rested.contains(&*t.track_id)
                    || blocked.contains(&*t.track_id)
                {
                    return true;
                }
                let album = idx.album(t.album_idx);
                let artist_mbid = idx
                    .track_artist_mbid(t)
                    .or_else(|| idx.artist(album.artist_idx).mbid.as_deref());
                if fb.hides_album(album.release_group_mbid.as_deref(), artist_mbid) {
                    return true;
                }
                is_restricted_unplayable(
                    own_allow.as_ref(),
                    extra_playable.as_ref(),
                    t.album_idx,
                    &t.track_id,
                )
            })
        })
        .await?;

        let Some(path) = path else {
            interior.clear();
            break;
        };
        if path.steps.len() <= 2 {
            interior.clear();
            break;
        }
        let step_slice = &path.steps[1..path.steps.len() - 1];
        let ids: Vec<String> = step_slice.iter().map(|s| s.track_id.clone()).collect();
        let below = excluded_by_rating(
            deps,
            caller.user_id(),
            req.min_rating,
            req.play_unrated,
            &ids,
        )
        .await?;
        if below.is_empty() {
            interior = step_slice
                .iter()
                .map(|s| (s.track_id.clone(), s.smoothness_pct.unwrap_or(80)))
                .collect();
            break;
        }
        extra_blocked.extend(below);
        interior = step_slice
            .iter()
            .filter(|s| !extra_blocked.contains(&s.track_id))
            .map(|s| (s.track_id.clone(), s.smoothness_pct.unwrap_or(80)))
            .collect();
    }

    if interior.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Bridge,
            picks: Vec::new(),
            status_note: Some("No bridge tracks found for this transition".to_owned()),
        });
    }

    let ids: Vec<String> = interior.iter().map(|(id, _)| id.clone()).collect();
    let upgraded_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        ctx.scope,
        ctx.now_ms,
        ids.clone(),
        false,
        |cand| {
            !ctx.exclude.contains(cand.candidate_track_id)
                && cand.candidate_track_id != next_id
                && !extra_blocked.contains(cand.candidate_track_id)
                && !ctx.skips.is_rested(cand.candidate_track_id)
                && !ctx
                    .feedback
                    .hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;
    let upgraded_ids = guard_swapped_ratings(
        deps,
        caller.user_id(),
        req.min_rating,
        req.play_unrated,
        &ids,
        upgraded_ids,
    )
    .await?;
    let mut hydrated = hydrate_tracks(deps, caller, ctx.scope, &upgraded_ids).await?;
    let total = interior.len();
    let mut picks = Vec::with_capacity(total);
    for (pos, ((_, smooth), chosen_id)) in interior.into_iter().zip(upgraded_ids).enumerate() {
        let Some(item) = hydrated.remove(&chosen_id) else {
            continue;
        };
        let trace = clip_trace(&format!("Bridge {}/{total} · {smooth}%", pos + 1));
        picks.push(DjPick {
            kind: local_pick_kind(item.place),
            trace,
            track: Some(item),
            discover: None,
        });
    }
    let status_note = picks
        .is_empty()
        .then(|| "No playable bridge tracks available".to_owned());
    Ok(DjPicksResponse {
        mode: QueueDjMode::Bridge,
        picks,
        status_note,
    })
}

/// Freeze DJ: stay locked to the sonic pocket of `anchor_track_id` (or
/// `current_track_id`) with weighted `0.7 * d(cur, c) + 0.3 * d(anchor, c) + skip`.
async fn freeze_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    ctx: &DjCtx,
) -> Result<DjPicksResponse, SoundApiError> {
    let asked_anchor = req
        .anchor_track_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cur_analysed = ctx.index.track(&ctx.cur_id).is_some();
    let valid_anchor = asked_anchor.filter(|a| ctx.index.track(a).is_some());
    let (cur_owned, anchor_id) = match (cur_analysed, valid_anchor) {
        (true, Some(anc)) => (ctx.cur_id.clone(), anc.to_owned()),
        (true, None) => (ctx.cur_id.clone(), ctx.cur_id.clone()),
        (false, Some(anc)) => (anc.to_owned(), anc.to_owned()),
        (false, None) => {
            return Ok(DjPicksResponse {
                mode: QueueDjMode::Freeze,
                picks: Vec::new(),
                status_note: Some("Current track has not been analysed yet".to_owned()),
            });
        }
    };
    let limit = req.limit.unwrap_or(2);
    let cutoff = FREEZE_CUT_OFF * drift_scale(ctx.drift);
    let anc_owned = anchor_id.clone();

    let idx = Arc::clone(&ctx.index);
    let allow = ctx.allow.clone();
    let own_allow = ctx.own_allow.clone();
    let extra_playable = ctx.extra_playable.clone();
    let excl = ctx.exclude.clone();
    let skips_clone = ctx.skips.clone();
    let fb = ctx.feedback.clone();

    let candidates: Vec<(String, f32, u32, usize, f32)> = SoundSearch::run_cpu(move || {
        let (Some(cur_pos), Some(anc_pos)) =
            (idx.track_index(&cur_owned), idx.track_index(&anc_owned))
        else {
            return Vec::new();
        };
        let cur_track = &idx.tracks()[cur_pos];
        let anc_track = &idx.tracks()[anc_pos];
        let (Some(cur_vec), Some(anc_vec)) = (idx.vector_at(cur_pos), idx.vector_at(anc_pos))
        else {
            return Vec::new();
        };
        let mut scored: Vec<(f32, f32, usize)> = Vec::new();
        for (pos, track) in idx.tracks().iter().enumerate() {
            if !allow.allows(track.album_idx)
                || excl.contains(&*track.track_id)
                || *track.track_id == *anc_owned
                || skips_clone.is_rested(&track.track_id)
                || track.same_song(cur_track)
                || track.same_song(anc_track)
            {
                continue;
            }
            if is_restricted_unplayable(
                own_allow.as_ref(),
                extra_playable.as_ref(),
                track.album_idx,
                &track.track_id,
            ) {
                continue;
            }
            let album = idx.album(track.album_idx);
            let artist_mbid = idx
                .track_artist_mbid(track)
                .or_else(|| idx.artist(album.artist_idx).mbid.as_deref());
            if fb.hides_album(album.release_group_mbid.as_deref(), artist_mbid) {
                continue;
            }
            let Some(cand_vec) = idx.vector_at(pos) else {
                continue;
            };
            let d_cur = unit_distance(cur_vec, cand_vec);
            let d_anc = unit_distance(anc_vec, cand_vec);
            let same_artist_dupe = track.artist_idx == cur_track.artist_idx
                && d_cur < SAME_ARTIST_DUPE_DIST
                && !(track.has_recording() && cur_track.has_recording());
            if same_artist_dupe {
                continue;
            }
            let same_artist_pen = if track.artist_idx == cur_track.artist_idx
                || track.artist_idx == anc_track.artist_idx
            {
                FREEZE_SAME_ARTIST_PENALTY
            } else {
                0.0
            };
            let same_album_pen = if track.album_idx == cur_track.album_idx
                || track.album_idx == anc_track.album_idx
            {
                FREEZE_SAME_ALBUM_PENALTY
            } else {
                0.0
            };
            let raw_blend = 0.7 * d_cur
                + 0.3 * d_anc
                + same_artist_pen
                + same_album_pen
                + skit_penalty(track.duration_s)
                + skips_clone.penalty(&track.track_id);
            if raw_blend <= cutoff {
                let csls_blend = 0.7 * idx.csls_track_rank_distance(cur_pos, pos)
                    + 0.3 * idx.csls_track_rank_distance(anc_pos, pos)
                    + same_artist_pen
                    + same_album_pen
                    + skit_penalty(track.duration_s)
                    + skips_clone.penalty(&track.track_id);
                scored.push((csls_blend, d_anc, pos));
            }
        }
        let cmp = |a: &(f32, f32, usize), b: &(f32, f32, usize)| {
            a.0.total_cmp(&b.0)
                .then_with(|| idx.tracks()[a.2].track_id.cmp(&idx.tracks()[b.2].track_id))
        };
        if scored.len() > BOUNDED_CANDIDATE_POOL {
            scored.select_nth_unstable_by(BOUNDED_CANDIDATE_POOL, cmp);
            scored.truncate(BOUNDED_CANDIDATE_POOL);
        }
        scored.sort_by(cmp);
        scored
            .into_iter()
            .map(|(score, d_anc, pos)| {
                let t = &idx.tracks()[pos];
                (t.track_id.to_string(), score, t.artist_idx, pos, d_anc)
            })
            .collect()
    })
    .await?;

    if candidates.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Freeze,
            picks: Vec::new(),
            status_note: Some("No similar tracks left in this pocket".to_owned()),
        });
    }

    let d_anc_by_id: HashMap<String, f32> = candidates
        .iter()
        .map(|(id, _, _, _, d_anc)| (id.clone(), *d_anc))
        .collect();
    let base_cands: Vec<(String, f32, u32, usize)> = candidates
        .into_iter()
        .map(|(id, score, artist_idx, pos, _)| (id, score, artist_idx, pos))
        .collect();
    let filtered = apply_familiarity_and_rating(
        deps,
        caller.user_id(),
        req.min_rating,
        req.play_unrated,
        ctx.familiarity,
        base_cands,
    )
    .await?;

    let mut picked: Vec<(String, f32)> = Vec::with_capacity(limit);
    let mut picked_positions: Vec<usize> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<u32> = HashSet::new();
    for (track_id, _, artist_idx, pos) in filtered {
        if picked.len() >= limit {
            break;
        }
        if seen_artists.contains(&artist_idx) {
            continue;
        }
        let cand = &ctx.index.tracks()[pos];
        if picked_positions
            .iter()
            .any(|&other| cand.same_song(&ctx.index.tracks()[other]))
        {
            continue;
        }
        seen_artists.insert(artist_idx);
        picked_positions.push(pos);
        picked.push((
            track_id.clone(),
            d_anc_by_id.get(&track_id).copied().unwrap_or(0.1),
        ));
    }

    if picked.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Freeze,
            picks: Vec::new(),
            status_note: Some("No matching tracks cleared your rating filter".to_owned()),
        });
    }

    let raw_ids: Vec<String> = picked.iter().map(|(id, _)| id.clone()).collect();
    let upgraded_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        ctx.scope,
        ctx.now_ms,
        raw_ids.clone(),
        false,
        |cand| {
            !ctx.exclude.contains(cand.candidate_track_id)
                && cand.candidate_track_id != anchor_id
                && !ctx.skips.is_rested(cand.candidate_track_id)
                && !ctx
                    .feedback
                    .hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;
    let upgraded_ids = guard_swapped_ratings(
        deps,
        caller.user_id(),
        req.min_rating,
        req.play_unrated,
        &raw_ids,
        upgraded_ids,
    )
    .await?;
    let mut hydrate_ids = upgraded_ids.clone();
    hydrate_ids.push(anchor_id.clone());
    let mut hydrated = hydrate_tracks(deps, caller, ctx.scope, &hydrate_ids).await?;
    let anchor_title = hydrated
        .get(&anchor_id)
        .map(|t| t.title.clone())
        .unwrap_or_else(|| "anchor".to_owned());
    let short_anchor = short_label(&anchor_title, 20);

    let mut picks = Vec::with_capacity(picked.len());
    for ((_, d_anc), chosen_id) in picked.into_iter().zip(upgraded_ids) {
        let Some(item) = hydrated.remove(&chosen_id) else {
            continue;
        };
        let trace = clip_trace(&format!(
            "Locked to {short_anchor} · {}",
            closeness_word(Closeness::of(d_anc))
        ));
        picks.push(DjPick {
            kind: local_pick_kind(item.place),
            trace,
            track: Some(item),
            discover: None,
        });
    }

    Ok(DjPicksResponse {
        mode: QueueDjMode::Freeze,
        picks,
        status_note: None,
    })
}
