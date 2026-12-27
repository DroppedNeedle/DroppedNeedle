//! Stateless Queue DJ pick engine (`POST /api/v3/sound/dj/picks`) implementing
//! all five tape personalities (`bridge`, `freeze`, `deep_cut`, `lineage`,
//! `scout`) with ZERO outbound HTTP calls.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::sound::path::smoothness_pct;
use droppedneedle_library::sound::{Closeness, SoundIndex, SoundViewScope};
use rusqlite::params;

use super::dj_lineage::lineage_picks;
use super::dj_scout::scout_picks;
use super::map::hydrate_tracks;
use super::models::{DjPick, DjPickKind, DjPicksRequest, DjPicksResponse, QueueDjMode};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::skips::SkipProfile;

/// Maximum track/release-group ids accepted in `exclude_track_ids`.
const MAX_EXCLUDE: usize = 200;
/// Maximum trace length in Unicode scalar values.
const MAX_TRACE_CHARS: usize = 48;
/// Maximum blended score accepted by `Freeze` DJ.
const FREEZE_CUT_OFF: f32 = 0.25;
/// Soft penalty in `Freeze` DJ for repeating the current or anchor artist.
const FREEZE_SAME_ARTIST_PENALTY: f32 = 0.03;
/// Soft penalty in `Freeze` DJ for repeating the current or anchor album.
const FREEZE_SAME_ALBUM_PENALTY: f32 = 0.02;
/// Soft penalty across DJ modes for short `1..=75s` skits (`0` = unknown gets `0`).
const DJ_SKIT_PENALTY: f32 = 0.06;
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
/// Bounded candidate pool size for `Freeze`, `Lineage`, and `Scout` Tier 3.
pub(super) const BOUNDED_CANDIDATE_POOL: usize = 200;
/// Same-artist duplicate audio threshold (when neither track has a recording MBID).
const SAME_ARTIST_DUPE_DIST: f32 = 0.008;

/// Soft skit guard for Queue DJ modes (`1..=75s` penalized; unknown `0` gets `0.0`).
#[inline]
pub(super) const fn skit_penalty(duration_s: u16) -> f32 {
    if duration_s >= 1 && duration_s <= 75 {
        DJ_SKIT_PENALTY
    } else {
        0.0
    }
}

/// Cosine distance between two unit-normalized vectors.
#[inline]
pub(super) fn unit_distance(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    (1.0 - dot).max(0.0)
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

/// One bounded PK-indexed `json_each` check returning tracks among
/// `candidate_ids` that `user_id` rated strictly below `min_rating`.
pub(super) async fn rated_below(
    deps: &SoundDeps,
    user_id: &str,
    min_rating: Option<u8>,
    candidate_ids: &[String],
) -> Result<HashSet<String>, SoundApiError> {
    let Some(floor) = min_rating else {
        return Ok(HashSet::new());
    };
    if floor <= 1 || candidate_ids.is_empty() {
        return Ok(HashSet::new());
    }
    let ids_json =
        serde_json::to_string(candidate_ids).map_err(|e| SoundApiError::Internal(e.to_string()))?;
    let user = user_id.to_owned();
    let floor_i64 = i64::from(floor);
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
    Ok(below)
}

/// One bounded indexed query fetching play count and last played timestamp for
/// `<= 250` Deep Cut candidate track ids (`idx_play_history_user_track`).
async fn play_stats(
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

/// Dispatch `POST /api/v3/sound/dj/picks` across all five Queue DJ modes with
/// zero outbound HTTP calls.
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
        && !(1..=4).contains(&limit)
    {
        return Err(SoundApiError::InvalidInput(
            "limit must be between 1 and 4".to_owned(),
        ));
    }

    deps.require_enabled()?;
    let index = deps
        .sound_search
        .index_snapshot()
        .await?
        .ok_or(SoundApiError::SoundOff)?;
    let skips = SkipProfile::load(&deps.db, caller.user_id(), deps.clock.now_ms()).await?;
    let scope = req.view.unwrap_or(SoundViewScope::Mine);

    let mut exclude: HashSet<String> = req
        .exclude_track_ids
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    exclude.insert(cur_id.to_owned());

    match req.mode {
        QueueDjMode::Bridge => {
            bridge_picks(deps, caller, req, scope, cur_id, index, &skips, &exclude).await
        }
        QueueDjMode::Freeze => {
            freeze_picks(deps, caller, req, scope, cur_id, index, &skips, &exclude).await
        }
        QueueDjMode::DeepCut => {
            deep_cut_picks(deps, caller, req, scope, cur_id, index, &skips, &exclude).await
        }
        QueueDjMode::Lineage => {
            lineage_picks(deps, caller, req, scope, cur_id, index, &skips, &exclude).await
        }
        QueueDjMode::Scout => scout_picks(deps, caller, req, cur_id, index, &skips, &exclude).await,
    }
}

/// Bridge DJ: insert 0..=3 adaptive stepping stones between `current_track_id`
/// and `next_track_id` based on acoustic gap.
#[allow(clippy::too_many_arguments)]
async fn bridge_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    scope: SoundViewScope,
    cur_id: &str,
    index: Arc<SoundIndex>,
    skips: &SkipProfile,
    exclude: &HashSet<String>,
) -> Result<DjPicksResponse, SoundApiError> {
    let next_id = req
        .next_track_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            SoundApiError::InvalidInput("bridge mode requires next_track_id".to_owned())
        })?;
    if cur_id == next_id {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Bridge,
            picks: Vec::new(),
            status_note: Some("Next transition is already smooth (100%)".to_owned()),
        });
    }
    let Some(distance) = index.distance_between(cur_id, next_id) else {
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
        let cur_owned = cur_id.to_owned();
        let next_owned = next_id.to_owned();
        let excl = exclude.clone();
        let rested = skips.rested.clone();
        let blocked = extra_blocked.clone();

        let path = deps
            .sound_search
            .query_index_for(caller, scope, move |idx, allow| {
                idx.journey(&cur_owned, &next_owned, allow, hops + 2, &|t| {
                    excl.contains(&*t.track_id)
                        || rested.contains(&*t.track_id)
                        || blocked.contains(&*t.track_id)
                })
            })
            .await?
            .ok_or(SoundApiError::SoundOff)?;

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
        let below = rated_below(deps, caller.user_id(), req.min_rating, &ids).await?;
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
    let mut hydrated = hydrate_tracks(deps, caller, scope, &ids).await?;
    let total = interior.len();
    let mut picks = Vec::with_capacity(total);
    for (pos, (track_id, smooth)) in interior.into_iter().enumerate() {
        let Some(item) = hydrated.remove(&track_id) else {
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
#[allow(clippy::too_many_arguments)]
async fn freeze_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    scope: SoundViewScope,
    cur_id: &str,
    index: Arc<SoundIndex>,
    skips: &SkipProfile,
    exclude: &HashSet<String>,
) -> Result<DjPicksResponse, SoundApiError> {
    let asked_anchor = req
        .anchor_track_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cur_analysed = index.track(cur_id).is_some();
    let valid_anchor = asked_anchor.filter(|a| index.track(a).is_some());
    let (cur_owned, anchor_id) = match (cur_analysed, valid_anchor) {
        (true, Some(anc)) => (cur_id.to_owned(), anc.to_owned()),
        (true, None) => (cur_id.to_owned(), cur_id.to_owned()),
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
    let anc_owned = anchor_id.clone();
    let excl = exclude.clone();
    let skips_clone = skips.clone();

    // Returns `(snapshot, Vec<(track_id, anchor_distance, artist_idx, track_pos)>)`.
    let (index, candidates) = deps
        .sound_search
        .query_index_for(caller, scope, move |idx, allow| {
            let (Some(cur_vec), Some(anc_vec), Some(cur_track), Some(anc_track)) = (
                idx.track_vector(&cur_owned),
                idx.track_vector(&anc_owned),
                idx.track(&cur_owned),
                idx.track(&anc_owned),
            ) else {
                return (Arc::clone(idx), Vec::new());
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
                let score = 0.7 * d_cur
                    + 0.3 * d_anc
                    + same_artist_pen
                    + same_album_pen
                    + skit_penalty(track.duration_s)
                    + skips_clone.penalty(&track.track_id);
                if score <= FREEZE_CUT_OFF {
                    scored.push((score, d_anc, pos));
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
            let out = scored
                .into_iter()
                .map(|(_, d_anc, pos)| {
                    let t = &idx.tracks()[pos];
                    (t.track_id.to_string(), d_anc, t.artist_idx, pos)
                })
                .collect();
            (Arc::clone(idx), out)
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    if candidates.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Freeze,
            picks: Vec::new(),
            status_note: Some("No similar tracks left in this pocket".to_owned()),
        });
    }

    let cand_ids: Vec<String> = candidates.iter().map(|(id, ..)| id.clone()).collect();
    let below = rated_below(deps, caller.user_id(), req.min_rating, &cand_ids).await?;

    let mut picked: Vec<(String, f32)> = Vec::with_capacity(limit);
    let mut picked_positions: Vec<usize> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<u32> = HashSet::new();
    for (track_id, d_anc, artist_idx, pos) in candidates {
        if picked.len() >= limit {
            break;
        }
        if below.contains(&track_id) || seen_artists.contains(&artist_idx) {
            continue;
        }
        let cand = &index.tracks()[pos];
        if picked_positions
            .iter()
            .any(|&other| cand.same_song(&index.tracks()[other]))
        {
            continue;
        }
        seen_artists.insert(artist_idx);
        picked_positions.push(pos);
        picked.push((track_id, d_anc));
    }

    if picked.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Freeze,
            picks: Vec::new(),
            status_note: Some("No matching tracks cleared your rating filter".to_owned()),
        });
    }

    let mut hydrate_ids: Vec<String> = picked.iter().map(|(id, _)| id.clone()).collect();
    hydrate_ids.push(anchor_id.clone());
    let mut hydrated = hydrate_tracks(deps, caller, scope, &hydrate_ids).await?;
    let anchor_title = hydrated
        .get(&anchor_id)
        .map(|t| t.title.clone())
        .unwrap_or_else(|| "anchor".to_owned());
    let short_anchor = short_label(&anchor_title, 20);

    let mut picks = Vec::with_capacity(picked.len());
    for (track_id, d_anc) in picked {
        let Some(item) = hydrated.remove(&track_id) else {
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

/// Deep Cut DJ: surface unplayed or long-untouched tracks matching the current
/// sonic feel, filtering skits (`1..=75s` & `> 900s`), same album, rested and
/// demoted skips, and `min_rating`.
#[allow(clippy::too_many_arguments)]
async fn deep_cut_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    scope: SoundViewScope,
    cur_id: &str,
    index: Arc<SoundIndex>,
    skips: &SkipProfile,
    exclude: &HashSet<String>,
) -> Result<DjPicksResponse, SoundApiError> {
    if index.track(cur_id).is_none() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::DeepCut,
            picks: Vec::new(),
            status_note: Some("Current track has not been analysed yet".to_owned()),
        });
    }
    let limit = req.limit.unwrap_or(2);
    let now_ms = deps.clock.now_ms();

    let cur_owned = cur_id.to_owned();
    let excl = exclude.clone();
    let skips_clone = skips.clone();

    let (index, primary_pool, skit_fallback_pool) = deps
        .sound_search
        .query_index_for(caller, scope, move |idx, allow| {
            let (Some(cur_vec), Some(cur_track)) =
                (idx.track_vector(&cur_owned), idx.track(&cur_owned))
            else {
                return (Arc::clone(idx), Vec::new(), Vec::new());
            };
            let mut normal: Vec<(f32, usize)> = Vec::new();
            let mut skits: Vec<(f32, usize)> = Vec::new();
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
                let Some(cand_vec) = idx.vector_at(pos) else {
                    continue;
                };
                let dist = unit_distance(cur_vec, cand_vec);
                if dist > DEEP_CUT_FALLBACK {
                    continue;
                }
                let is_skit_or_long =
                    track.duration_s > 0 && (track.duration_s <= 75 || track.duration_s > 900);
                if is_skit_or_long {
                    skits.push((dist, pos));
                } else {
                    normal.push((dist, pos));
                }
            }
            let cap_pool = |items: Vec<(f32, usize)>, limit: usize| -> Vec<(String, usize, f32)> {
                let cmp = |a: &(f32, usize), b: &(f32, usize)| {
                    a.0.total_cmp(&b.0)
                        .then_with(|| idx.tracks()[a.1].track_id.cmp(&idx.tracks()[b.1].track_id))
                };
                // Keep at most `DEEP_CUT_MAX_PER_ARTIST` closest tracks per artist
                // before O(N) top-K selection so >= 50 artists reach SQLite.
                let mut per_artist: HashMap<u32, Vec<(f32, usize)>> = HashMap::new();
                for item in items {
                    let bucket = per_artist
                        .entry(idx.tracks()[item.1].artist_idx)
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
                let mut capped: Vec<(f32, usize)> = per_artist.into_values().flatten().collect();
                if capped.len() > limit {
                    capped.select_nth_unstable_by(limit, cmp);
                    capped.truncate(limit);
                }
                capped.sort_by(cmp);
                capped
                    .into_iter()
                    .map(|(dist, pos)| (idx.tracks()[pos].track_id.to_string(), pos, dist))
                    .collect()
            };
            (
                Arc::clone(idx),
                cap_pool(normal, DEEP_CUT_POOL),
                cap_pool(skits, DEEP_CUT_SKIT_FALLBACK_POOL),
            )
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    let mut picked = select_deep_cuts(
        deps,
        caller,
        req.min_rating,
        &index,
        &primary_pool,
        now_ms,
        limit,
    )
    .await?;
    if picked.is_empty() && !skit_fallback_pool.is_empty() {
        picked = select_deep_cuts(
            deps,
            caller,
            req.min_rating,
            &index,
            &skit_fallback_pool,
            now_ms,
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

    let ids: Vec<String> = picked.iter().map(|(id, _)| id.clone()).collect();
    let mut hydrated = hydrate_tracks(deps, caller, scope, &ids).await?;
    let mut picks = Vec::with_capacity(picked.len());
    for (track_id, trace) in picked {
        let Some(item) = hydrated.remove(&track_id) else {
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
async fn select_deep_cuts(
    deps: &SoundDeps,
    caller: &Principal,
    min_rating: Option<u8>,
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
    let below = rated_below(deps, caller.user_id(), min_rating, &cand_ids).await?;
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
                clip_trace(&format!("Untouched {months}m · {word}")),
            ));
        }
    }

    Ok(picked)
}
