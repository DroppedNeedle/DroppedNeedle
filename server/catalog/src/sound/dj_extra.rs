//! Steerable Queue DJ modes:
//! - `Arc`: gently ramps integrated loudness / energy up or down over the next picks
//!   while staying acoustically smooth.
//! - `Timepiece`: stays close in both acoustic space and ~5-year release era using
//!   `SoundAlbum::year` directly from `SoundIndex`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_library::sound::{Closeness, SoundIndex, SoundSearch, dot200};

use super::dj::{
    BOUNDED_CANDIDATE_POOL, DjCtx, apply_familiarity_and_rating, clip_trace, closeness_word,
    drift_scale, excluded_by_rating, guard_swapped_ratings, local_pick_kind, play_stats,
    skit_penalty, unit_distance,
};
use super::map::hydrate_tracks;
use super::mastering::{
    is_restricted_unplayable, load_lufs_for_tracks, prefer_best_mastered_copies_where,
};
use super::models::{ArcDirection, DjPick, DjPicksRequest, DjPicksResponse, QueueDjMode};
use super::{SoundApiError, SoundDeps};

/// Base acoustic distance cutoff for `Arc` and `Timepiece` modes.
const EXTRA_BASE_CUTOFF: f32 = 0.25;
/// Target loudness step per pick in `Arc` mode (LUFS).
const ARC_LUFS_STEP: f32 = 2.0;
/// Preferred release-year window around the current track in `Timepiece` mode.
const TIMEPIECE_PRIMARY_WINDOW: i16 = 5;
/// Soft fallback release-year window when the 5-year window is sparse.
const TIMEPIECE_FALLBACK_WINDOW: i16 = 10;
/// Maximum acoustic distance for the `DeepCut` DJ candidate pool.
const DEEP_CUT_FALLBACK: f32 = 0.25;
/// Bounded candidate pool size for `DeepCut` play-history seeks.
const DEEP_CUT_POOL: usize = 250;
/// Maximum candidates per artist kept when building the `DeepCut` pool so
/// at least 50 distinct artists reach SQLite `play_stats`.
const DEEP_CUT_MAX_PER_ARTIST: usize = 5;
/// Bounded fallback pool size when every non-skit candidate was exhausted.
const DEEP_CUT_SKIT_FALLBACK_POOL: usize = 64;
/// Minimum untouched age for Deep Cut Tier 2 (180 days in ms).
const DEEP_CUT_UNTOUCHED_MS: i64 = 180 * 86_400_000;

/// `Arc` DJ: gently ramp loudness/energy up (`Rise`) or down (`WindDown`) over
/// up to `limit` picks (default `5` when `limit` is omitted, capped `1..=5`).
pub(super) async fn arc_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    ctx: &DjCtx,
) -> Result<DjPicksResponse, SoundApiError> {
    if ctx.index.track(&ctx.cur_id).is_none() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Arc,
            picks: Vec::new(),
            status_note: Some("Current track has not been analysed yet".to_owned()),
        });
    }
    let limit = req.limit.unwrap_or(5);
    let direction = req.arc_direction.unwrap_or(ArcDirection::Rise);
    let cutoff = EXTRA_BASE_CUTOFF * drift_scale(ctx.drift);

    let index = Arc::clone(&ctx.index);
    let allow = ctx.allow.clone();
    let own_allow = ctx.own_allow.clone();
    let extra_playable = ctx.extra_playable.clone();
    let exclude = ctx.exclude.clone();
    let skips = ctx.skips.clone();
    let feedback = ctx.feedback.clone();
    let cur_owned = ctx.cur_id.clone();

    let candidates: Vec<(String, f32, u32, usize)> = SoundSearch::run_cpu(move || {
        let Some(cur_pos) = index.track_index(&cur_owned) else {
            return Vec::new();
        };
        let cur_track = &index.tracks()[cur_pos];
        let Some(cur_vec) = index.vector_at(cur_pos) else {
            return Vec::new();
        };
        let mut scored: Vec<(f32, f32, usize)> = Vec::new();
        for (pos, track) in index.tracks().iter().enumerate() {
            if pos == cur_pos
                || !allow.allows(track.album_idx)
                || exclude.contains(&*track.track_id)
                || skips.is_rested(&track.track_id)
                || track.same_song(cur_track)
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
            let album = index.album(track.album_idx);
            let artist_mbid = index
                .track_artist_mbid(track)
                .or_else(|| index.artist(album.artist_idx).mbid.as_deref());
            if feedback.hides_album(album.release_group_mbid.as_deref(), artist_mbid) {
                continue;
            }
            let Some(cand_vec) = index.vector_at(pos) else {
                continue;
            };
            let raw_dist = (1.0 - dot200(cur_vec, cand_vec)).max(0.0);
            if raw_dist > cutoff {
                continue;
            }
            let rank_dist = index.csls_track_rank_distance(cur_pos, pos);
            let same_album_pen = if track.album_idx == cur_track.album_idx {
                0.025
            } else {
                0.0
            };
            let score = rank_dist
                + same_album_pen
                + skit_penalty(track.duration_s)
                + skips.penalty(&track.track_id);
            scored.push((score, raw_dist, pos));
        }
        let cmp = |a: &(f32, f32, usize), b: &(f32, f32, usize)| {
            a.0.total_cmp(&b.0).then_with(|| {
                index.tracks()[a.2]
                    .track_id
                    .cmp(&index.tracks()[b.2].track_id)
            })
        };
        if scored.len() > BOUNDED_CANDIDATE_POOL {
            scored.select_nth_unstable_by(BOUNDED_CANDIDATE_POOL, cmp);
            scored.truncate(BOUNDED_CANDIDATE_POOL);
        }
        scored.sort_by(cmp);
        scored
            .into_iter()
            .map(|(score, _, pos)| {
                let t = &index.tracks()[pos];
                (t.track_id.to_string(), score, t.artist_idx, pos)
            })
            .collect()
    })
    .await?;

    let filtered = apply_familiarity_and_rating(
        deps,
        caller.user_id(),
        req.min_rating,
        req.play_unrated,
        ctx.familiarity,
        candidates,
    )
    .await?;

    if filtered.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Arc,
            picks: Vec::new(),
            status_note: Some("No matching tracks available to build an energy arc".to_owned()),
        });
    }

    // Load LUFS for the current track + bounded pool in one PK read.
    let mut lufs_ids: Vec<String> = Vec::with_capacity(filtered.len() + 1);
    lufs_ids.push(ctx.cur_id.clone());
    lufs_ids.extend(filtered.iter().map(|(id, ..)| id.clone()));
    let lufs = load_lufs_for_tracks(&deps.db, &lufs_ids).await?;
    let base_lufs = lufs.get(&ctx.cur_id).copied().unwrap_or(-14.0);
    let step_sign = match direction {
        ArcDirection::Rise => 1.0f32,
        ArcDirection::WindDown => -1.0f32,
    };

    // Greedily pick `limit` tracks along the target loudness ramp while keeping
    // consecutive acoustic transitions smooth and artists diverse.
    let mut picked: Vec<(String, Option<f32>)> = Vec::with_capacity(limit);
    let mut picked_positions: Vec<usize> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<u32> = HashSet::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut prev_id = ctx.cur_id.clone();

    for step_idx in 0..limit {
        let target_lufs = base_lufs + step_sign * ARC_LUFS_STEP * (step_idx as f32 + 1.0);
        let mut best: Option<(f32, usize)> = None;
        for (cand_idx, (track_id, base_score, artist_idx, pos)) in filtered.iter().enumerate() {
            if used_ids.contains(track_id) || seen_artists.contains(artist_idx) {
                continue;
            }
            let cand = &ctx.index.tracks()[*pos];
            if picked_positions
                .iter()
                .any(|&other| cand.same_song(&ctx.index.tracks()[other]))
            {
                continue;
            }
            let hop = ctx.index.distance(&prev_id, track_id).unwrap_or(0.15);
            let lufs_pen = match lufs.get(track_id) {
                Some(&val) => {
                    let diff = (val - target_lufs).abs();
                    let wrong_dir = match direction {
                        ArcDirection::Rise if val < base_lufs - 1.5 => 0.08,
                        ArcDirection::WindDown if val > base_lufs + 1.5 => 0.08,
                        _ => 0.0,
                    };
                    (diff * 0.018).min(0.18) + wrong_dir
                }
                None => 0.09,
            };
            let total = 0.55 * *base_score + 0.45 * hop + lufs_pen;
            if best.is_none_or(|(b_score, _)| total < b_score) {
                best = Some((total, cand_idx));
            }
        }
        let Some((_, chosen_idx)) = best else {
            break;
        };
        let (track_id, _, artist_idx, pos) = &filtered[chosen_idx];
        used_ids.insert(track_id.clone());
        seen_artists.insert(*artist_idx);
        picked_positions.push(*pos);
        prev_id = track_id.clone();
        picked.push((track_id.clone(), lufs.get(track_id).copied()));
    }

    if picked.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Arc,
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
    let mut hydrated = hydrate_tracks(deps, caller, ctx.scope, &upgraded_ids).await?;
    let dir_label = match direction {
        ArcDirection::Rise => "Energy rise",
        ArcDirection::WindDown => "Wind down",
    };
    let total = picked.len();
    let mut picks = Vec::with_capacity(total);
    for (idx, ((_, maybe_lufs), chosen_id)) in picked.into_iter().zip(upgraded_ids).enumerate() {
        let Some(item) = hydrated.remove(&chosen_id) else {
            continue;
        };
        let trace = match maybe_lufs {
            Some(val) => clip_trace(&format!(
                "{dir_label} {}/{total} · {:.0} LUFS",
                idx + 1,
                val
            )),
            None => clip_trace(&format!("{dir_label} {}/{total}", idx + 1)),
        };
        picks.push(DjPick {
            kind: local_pick_kind(item.place),
            trace,
            track: Some(item),
            discover: None,
        });
    }

    Ok(DjPicksResponse {
        mode: QueueDjMode::Arc,
        picks,
        status_note: None,
    })
}

/// `Timepiece` DJ: stay close in both acoustic space AND ~5-year release era.
pub(super) async fn timepiece_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    ctx: &DjCtx,
) -> Result<DjPicksResponse, SoundApiError> {
    let Some(cur_track) = ctx.index.track(&ctx.cur_id) else {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Timepiece,
            picks: Vec::new(),
            status_note: Some("Current track has not been analysed yet".to_owned()),
        });
    };
    let Some(seed_year) = ctx.index.album(cur_track.album_idx).year else {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Timepiece,
            picks: Vec::new(),
            status_note: Some("Current album has no release year yet".to_owned()),
        });
    };

    let limit = req.limit.unwrap_or(2);
    let cutoff = EXTRA_BASE_CUTOFF * drift_scale(ctx.drift);

    let index = Arc::clone(&ctx.index);
    let allow = ctx.allow.clone();
    let own_allow = ctx.own_allow.clone();
    let extra_playable = ctx.extra_playable.clone();
    let exclude = ctx.exclude.clone();
    let skips = ctx.skips.clone();
    let feedback = ctx.feedback.clone();
    let cur_owned = ctx.cur_id.clone();

    let candidates: Vec<(String, f32, u32, usize, f32, i16)> = SoundSearch::run_cpu(move || {
        let Some(cur_pos) = index.track_index(&cur_owned) else {
            return Vec::new();
        };
        let cur_track = &index.tracks()[cur_pos];
        let Some(cur_vec) = index.vector_at(cur_pos) else {
            return Vec::new();
        };
        let mut primary: Vec<(f32, f32, i16, usize)> = Vec::new();
        let mut fallback: Vec<(f32, f32, i16, usize)> = Vec::new();

        for (pos, track) in index.tracks().iter().enumerate() {
            if pos == cur_pos
                || !allow.allows(track.album_idx)
                || exclude.contains(&*track.track_id)
                || skips.is_rested(&track.track_id)
                || track.same_song(cur_track)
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
            let album = index.album(track.album_idx);
            let Some(cand_year) = album.year else {
                continue;
            };
            let year_gap = (cand_year - seed_year).abs();
            if year_gap > TIMEPIECE_FALLBACK_WINDOW {
                continue;
            }
            let artist_mbid = index
                .track_artist_mbid(track)
                .or_else(|| index.artist(album.artist_idx).mbid.as_deref());
            if feedback.hides_album(album.release_group_mbid.as_deref(), artist_mbid) {
                continue;
            }
            let Some(cand_vec) = index.vector_at(pos) else {
                continue;
            };
            let raw_dist = (1.0 - dot200(cur_vec, cand_vec)).max(0.0);
            if raw_dist > cutoff {
                continue;
            }
            let rank_dist = index.csls_track_rank_distance(cur_pos, pos);
            let era_pen = f32::from(year_gap) * 0.006;
            let same_album_pen = if track.album_idx == cur_track.album_idx {
                0.025
            } else {
                0.0
            };
            let score = rank_dist
                + era_pen
                + same_album_pen
                + skit_penalty(track.duration_s)
                + skips.penalty(&track.track_id);
            if year_gap <= TIMEPIECE_PRIMARY_WINDOW {
                primary.push((score, raw_dist, cand_year, pos));
            } else {
                fallback.push((score + 0.05, raw_dist, cand_year, pos));
            }
        }

        let mut pool = if primary.len() >= limit * 2 {
            primary
        } else {
            primary.extend(fallback);
            primary
        };
        let cmp = |a: &(f32, f32, i16, usize), b: &(f32, f32, i16, usize)| {
            a.0.total_cmp(&b.0).then_with(|| {
                index.tracks()[a.3]
                    .track_id
                    .cmp(&index.tracks()[b.3].track_id)
            })
        };
        if pool.len() > BOUNDED_CANDIDATE_POOL {
            pool.select_nth_unstable_by(BOUNDED_CANDIDATE_POOL, cmp);
            pool.truncate(BOUNDED_CANDIDATE_POOL);
        }
        pool.sort_by(cmp);
        pool.into_iter()
            .map(|(score, raw_dist, year, pos)| {
                let t = &index.tracks()[pos];
                (
                    t.track_id.to_string(),
                    score,
                    t.artist_idx,
                    pos,
                    raw_dist,
                    year,
                )
            })
            .collect()
    })
    .await?;

    if candidates.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Timepiece,
            picks: Vec::new(),
            status_note: Some(format!("No similar tracks found around {seed_year}")),
        });
    }

    let meta_by_id: std::collections::HashMap<String, (f32, i16)> = candidates
        .iter()
        .map(|(id, _, _, _, raw_dist, year)| (id.clone(), (*raw_dist, *year)))
        .collect();
    let base_cands: Vec<(String, f32, u32, usize)> = candidates
        .into_iter()
        .map(|(id, score, artist_idx, pos, _, _)| (id, score, artist_idx, pos))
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

    let mut picked: Vec<(String, f32, i16)> = Vec::with_capacity(limit);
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
        let (raw_dist, year) = meta_by_id
            .get(&track_id)
            .copied()
            .unwrap_or((0.1, seed_year));
        seen_artists.insert(artist_idx);
        picked_positions.push(pos);
        picked.push((track_id, raw_dist, year));
    }

    if picked.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Timepiece,
            picks: Vec::new(),
            status_note: Some("No matching era tracks cleared your rating filter".to_owned()),
        });
    }

    let raw_ids: Vec<String> = picked.iter().map(|(id, ..)| id.clone()).collect();
    let upgraded_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        ctx.scope,
        ctx.now_ms,
        raw_ids.clone(),
        false,
        |cand| {
            !ctx.exclude.contains(cand.candidate_track_id)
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
    let mut hydrated = hydrate_tracks(deps, caller, ctx.scope, &upgraded_ids).await?;
    let mut picks = Vec::with_capacity(picked.len());
    for ((_, raw_dist, year), chosen_id) in picked.into_iter().zip(upgraded_ids) {
        let Some(item) = hydrated.remove(&chosen_id) else {
            continue;
        };
        let trace = clip_trace(&format!(
            "{year} · {}",
            closeness_word(Closeness::of(raw_dist))
        ));
        picks.push(DjPick {
            kind: local_pick_kind(item.place),
            trace,
            track: Some(item),
            discover: None,
        });
    }

    Ok(DjPicksResponse {
        mode: QueueDjMode::Timepiece,
        picks,
        status_note: None,
    })
}

/// Deep Cut DJ: surface unplayed or long-untouched tracks matching the current
/// sonic feel, filtering skits (`1..=75s` & `> 900s`), same album, rested and
/// demoted skips, `Feedback`, `may_play_on`, and `(min_rating, play_unrated)`.
pub(super) async fn deep_cut_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    ctx: &DjCtx,
) -> Result<DjPicksResponse, SoundApiError> {
    if ctx.index.track(&ctx.cur_id).is_none() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::DeepCut,
            picks: Vec::new(),
            status_note: Some("Current track has not been analysed yet".to_owned()),
        });
    }
    let limit = req.limit.unwrap_or(2);
    let cutoff = DEEP_CUT_FALLBACK * drift_scale(ctx.drift);

    let idx = Arc::clone(&ctx.index);
    let allow = ctx.allow.clone();
    let own_allow = ctx.own_allow.clone();
    let extra_playable = ctx.extra_playable.clone();
    let cur_owned = ctx.cur_id.clone();
    let excl = ctx.exclude.clone();
    let skips_clone = ctx.skips.clone();
    let fb = ctx.feedback.clone();

    let (primary_pool, skit_fallback_pool) = SoundSearch::run_cpu(move || {
        let Some(cur_pos) = idx.track_index(&cur_owned) else {
            return (Vec::new(), Vec::new());
        };
        let cur_track = &idx.tracks()[cur_pos];
        let Some(cur_vec) = idx.vector_at(cur_pos) else {
            return (Vec::new(), Vec::new());
        };
        let mut normal: Vec<(f32, f32, usize)> = Vec::new();
        let mut skits: Vec<(f32, f32, usize)> = Vec::new();
        for (pos, track) in idx.tracks().iter().enumerate() {
            if !allow.allows(track.album_idx)
                || track.album_idx == cur_track.album_idx
                || excl.contains(&*track.track_id)
                || skips_clone.is_rested(&track.track_id)
                || skips_clone.demoted.contains_key(&*track.track_id)
                || track.same_song(cur_track)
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
            let dist = unit_distance(cur_vec, cand_vec);
            if dist > cutoff {
                continue;
            }
            let rank = idx.csls_track_rank_distance(cur_pos, pos);
            let is_skit_or_long =
                track.duration_s > 0 && (track.duration_s <= 75 || track.duration_s > 900);
            if is_skit_or_long {
                skits.push((rank, dist, pos));
            } else {
                normal.push((rank, dist, pos));
            }
        }
        let cap_pool = |items: Vec<(f32, f32, usize)>, cap: usize| -> Vec<(String, usize, f32)> {
            let cmp = |a: &(f32, f32, usize), b: &(f32, f32, usize)| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| idx.tracks()[a.2].track_id.cmp(&idx.tracks()[b.2].track_id))
            };
            let mut per_artist: HashMap<u32, Vec<(f32, f32, usize)>> = HashMap::new();
            for item in items {
                let bucket = per_artist
                    .entry(idx.tracks()[item.2].artist_idx)
                    .or_default();
                if bucket.len() < DEEP_CUT_MAX_PER_ARTIST {
                    bucket.push(item);
                } else if let Some((worst_i, worst)) =
                    bucket.iter().enumerate().max_by(|(_, a), (_, b)| cmp(a, b))
                    && cmp(&item, worst) == std::cmp::Ordering::Less
                {
                    bucket[worst_i] = item;
                }
            }
            let mut capped: Vec<(f32, f32, usize)> = per_artist.into_values().flatten().collect();
            if capped.len() > cap {
                capped.select_nth_unstable_by(cap, cmp);
                capped.truncate(cap);
            }
            capped.sort_by(cmp);
            capped
                .into_iter()
                .map(|(_, dist, pos)| (idx.tracks()[pos].track_id.to_string(), pos, dist))
                .collect()
        };
        (
            cap_pool(normal, DEEP_CUT_POOL),
            cap_pool(skits, DEEP_CUT_SKIT_FALLBACK_POOL),
        )
    })
    .await?;

    let mut picked = select_deep_cuts(
        deps,
        caller,
        req.min_rating,
        req.play_unrated,
        &ctx.index,
        &primary_pool,
        ctx.now_ms,
        limit,
    )
    .await?;
    if picked.is_empty() && !skit_fallback_pool.is_empty() {
        picked = select_deep_cuts(
            deps,
            caller,
            req.min_rating,
            req.play_unrated,
            &ctx.index,
            &skit_fallback_pool,
            ctx.now_ms,
            limit,
        )
        .await?;
    }

    if picked.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::DeepCut,
            picks: Vec::new(),
            status_note: Some("No unplayed or untouched deep cuts match this feel".to_owned()),
        });
    }

    let cur_album_id = ctx
        .index
        .track(&ctx.cur_id)
        .map(|t| ctx.index.album(t.album_idx).id.as_str());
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
                && cur_album_id != Some(cand.local_album_id)
                && !ctx.skips.is_rested(cand.candidate_track_id)
                && !ctx.skips.demoted.contains_key(cand.candidate_track_id)
                && !ctx
                    .feedback
                    .hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;
    let mut upgraded_ids = guard_swapped_ratings(
        deps,
        caller.user_id(),
        req.min_rating,
        req.play_unrated,
        &raw_ids,
        upgraded_ids,
    )
    .await?;
    let swapped: Vec<String> = raw_ids
        .iter()
        .zip(&upgraded_ids)
        .filter(|(orig, upg)| orig != upg)
        .map(|(_, upg)| upg.clone())
        .collect();
    if !swapped.is_empty() {
        let stats = play_stats(deps, caller.user_id(), &swapped).await?;
        let untouched_cutoff = ctx.now_ms.saturating_sub(DEEP_CUT_UNTOUCHED_MS);
        for ((orig, trace), upg) in picked.iter().zip(&mut upgraded_ids) {
            if orig != upg {
                let (plays, last_played) = stats.get(upg).copied().unwrap_or((0, None));
                let valid = if trace.starts_with("Unplayed") {
                    plays == 0
                } else {
                    plays == 0 || (plays <= 2 && last_played.is_some_and(|t| t < untouched_cutoff))
                };
                if !valid {
                    *upg = orig.clone();
                }
            }
        }
    }
    let mut hydrated = hydrate_tracks(deps, caller, ctx.scope, &upgraded_ids).await?;
    let mut picks = Vec::with_capacity(picked.len());
    for ((_, trace), chosen_id) in picked.into_iter().zip(upgraded_ids) {
        let Some(item) = hydrated.remove(&chosen_id) else {
            continue;
        };
        picks.push(DjPick {
            kind: local_pick_kind(item.place),
            trace,
            track: Some(item),
            discover: None,
        });
    }

    Ok(DjPicksResponse {
        mode: QueueDjMode::DeepCut,
        picks,
        status_note: None,
    })
}

/// Apply Deep Cut Tier 1 (unplayed) and Tier 2 (`play_count <= 2`, untouched >= 180d)
/// with 1 bounded play-stats read and 1 bounded rating read.
#[allow(clippy::too_many_arguments)]
async fn select_deep_cuts(
    deps: &SoundDeps,
    caller: &Principal,
    min_rating: Option<u8>,
    play_unrated: Option<bool>,
    index: &SoundIndex,
    pool: &[(String, usize, f32)],
    now_ms: i64,
    limit: usize,
) -> Result<Vec<(String, String)>, SoundApiError> {
    if pool.is_empty() {
        return Ok(Vec::new());
    }
    let cand_ids: Vec<String> = pool.iter().map(|(id, _, _)| id.clone()).collect();
    let stats = play_stats(deps, caller.user_id(), &cand_ids).await?;
    let below =
        excluded_by_rating(deps, caller.user_id(), min_rating, play_unrated, &cand_ids).await?;
    let untouched_cutoff = now_ms.saturating_sub(DEEP_CUT_UNTOUCHED_MS);

    let mut picked: Vec<(String, String)> = Vec::with_capacity(limit);
    let mut picked_positions: Vec<usize> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<u32> = HashSet::new();

    // Tier 1: never played.
    for (track_id, pos, dist) in pool {
        if picked.len() >= limit {
            break;
        }
        if below.contains(track_id) {
            continue;
        }
        let play_count = stats.get(track_id).map_or(0, |(c, _)| *c);
        if play_count != 0 {
            continue;
        }
        let cand = &index.tracks()[*pos];
        if seen_artists.contains(&cand.artist_idx)
            || picked_positions
                .iter()
                .any(|&other| cand.same_song(&index.tracks()[other]))
        {
            continue;
        }
        seen_artists.insert(cand.artist_idx);
        picked_positions.push(*pos);
        let word = closeness_word(Closeness::of(*dist));
        picked.push((track_id.clone(), clip_trace(&format!("Unplayed · {word}"))));
    }

    // Tier 2: played at most twice and untouched for 6+ months.
    if picked.len() < limit {
        for (track_id, pos, dist) in pool {
            if picked.len() >= limit {
                break;
            }
            if below.contains(track_id) {
                continue;
            }
            let Some(&(play_count, Some(last_played))) = stats.get(track_id) else {
                continue;
            };
            if play_count == 0 || play_count > 2 || last_played >= untouched_cutoff {
                continue;
            }
            let cand = &index.tracks()[*pos];
            if seen_artists.contains(&cand.artist_idx)
                || picked_positions
                    .iter()
                    .any(|&other| cand.same_song(&index.tracks()[other]))
            {
                continue;
            }
            seen_artists.insert(cand.artist_idx);
            let months = ((now_ms.saturating_sub(last_played)) / (30 * 86_400_000)).max(6);
            let word = closeness_word(Closeness::of(*dist));
            picked_positions.push(*pos);
            picked.push((
                track_id.clone(),
                clip_trace(&format!("Untouched {months}mo · {word}")),
            ));
        }
    }

    Ok(picked)
}
