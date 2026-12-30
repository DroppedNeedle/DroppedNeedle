//! Hybrid A-to-B Sonic Journeys over [`SoundIndex`].
//!
//! Uses a 1-pass 12-band progress corridor (signed-projection progress for
//! close pairs, minimax-pivot two-leg banding for wide gaps `d > 0.25`, capped
//! at `<= 2` tracks per artist per band, `M <= 320`), `M x M` pairwise cosine
//! distances, convex `d^2.5` layered DP (beam `K = 3`) with shared-artist-token
//! diversity caps and endpoint/album/skit penalties, and recursive bisection
//! for OpenSubsonic `count > 30`.

use std::collections::{HashMap, HashSet};

use super::scope::AlbumAllow;
use super::search::{SAME_SOUND, SoundIndex, SoundTrack};
use super::vectors::dot200;

#[path = "path_sculpt.rs"]
mod sculpt;

pub use sculpt::{
    JourneyBias, JourneyOptions, RerollHopHit, reroll_hop, reroll_hop_from_shortlist,
    reroll_hop_shortlist,
};
use sculpt::{LUFS_DELTA_CAP, LUFS_STEP_WEIGHT, LegConstraints, album_spine_tracks};

/// Maximum path length handled directly by one DP pass; longer paths (e.g.
/// OpenSubsonic `findSonicPath` with `count > 30`) bisect recursively.
const MAX_DP_COUNT: usize = 30;
/// Progress corridor bands along `t in [0, 1]`.
const PROGRESS_BANDS: usize = 12;
/// Top off-corridor tracks kept per band (`12 * 22 = 264`).
const PER_BAND: usize = 22;
/// Maximum tracks per normalized artist token inside one corridor band.
const MAX_PER_ARTIST_PER_BAND: usize = 2;
/// Extra stepping stones banded across `start -> pm` and `pm -> end` when `d(start, end) > 0.25`.
const WIDE_BRIDGE_EXTRA: usize = 54;
/// Bands per wide-bridge leg (`6` on `start -> pm`, `6` on `pm -> end`).
const BRIDGE_LEG_BANDS: usize = 6;
/// Distance threshold above which the minimax-pivot wide-bridge guard activates.
const WIDE_BRIDGE_DIST: f32 = 0.25;
/// Distance threshold below which progress uses exact signed projection along `v_e - v_s`.
const CLOSE_PAIR_DIST: f32 = 0.10;
/// Hard cap on DP candidate graph size `M` (including `start` and `end`).
const MAX_CANDIDATES: usize = 320;
/// Beam width per `(layer, node)` in the convex `d^2.5` DP.
const BEAM_WIDTH: usize = 3;
/// Nearest graph neighbors expanded per DP node when `M > 80`.
const NEAREST_FANOUT: usize = 36;
/// Forward-progress neighbors expanded per DP node when `M > 80` so dense
/// clusters can never trap the DP before reaching `end`.
const FORWARD_FANOUT: usize = 28;
/// Extra stepping stones pulled from the album-centroid kNN geodesic spine on wide gaps.
const ALBUM_SPINE_EXTRA: usize = 36;

/// Convex hop exponent: strongly penalizes large sonic jumps while preferring
/// smooth sequences of smaller hops.
const HOP_EXPONENT: f32 = 2.5;
/// Soft penalty for consecutive tracks sharing an artist token.
const PENALTY_CONSECUTIVE_ARTIST: f32 = 0.045;
/// Soft penalty for an interior track sharing an album with an earlier step or `end`.
const PENALTY_SAME_ALBUM: f32 = 0.030;
/// Soft penalty for reusing a non-consecutive artist token already present in the path.
const PENALTY_EARLIER_ARTIST: f32 = 0.025;
/// Strong soft penalty for repeating `start` or `end` artist tokens on interior steps.
const PENALTY_ENDPOINT_ARTIST: f32 = 0.085;
/// Soft penalty for short interior skits (`1..=75` seconds; `0` = unknown gets `0`).
const PENALTY_INTERIOR_SKIT: f32 = 0.035;

/// One step along a sonic journey.
#[derive(Debug, Clone, PartialEq)]
pub struct JourneyStep {
    /// Library track id.
    pub track_id: String,
    /// Cosine distance from the previous step (`None` on step 0).
    pub hop_distance: Option<f32>,
    /// Calibrated transition smoothness `5..=100` (`None` on step 0):
    /// `round(100 * exp(-d / 0.30)).clamp(5, 100)`.
    pub smoothness_pct: Option<u8>,
}

/// Complete A-to-B sonic journey with transition diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct JourneyPath {
    /// Steps in playback order, starting with `start` and ending with `end`.
    pub steps: Vec<JourneyStep>,
    /// Index (`1..steps.len()`) of the largest hop, when `steps.len() >= 2`.
    pub weakest_hop_index: Option<usize>,
    /// Largest cosine distance between consecutive steps, when `steps.len() >= 2`.
    pub max_hop_distance: Option<f32>,
}

/// Calibrated transition smoothness percentage for cosine distance `d`.
#[must_use]
pub fn smoothness_pct(distance: f32) -> u8 {
    (100.0 * (-distance.max(0.0) / 0.30).exp())
        .round()
        .clamp(5.0, 100.0) as u8
}

/// Build a [`JourneyPath`] from `start` to `end` of up to `count` tracks,
/// restricting intermediate tracks by `allow` and `skip`.
#[must_use]
pub fn journey(
    index: &SoundIndex,
    start: &str,
    end: &str,
    allow: &AlbumAllow,
    count: usize,
    skip: &dyn Fn(&SoundTrack) -> bool,
) -> Option<JourneyPath> {
    journey_with_options(
        index,
        start,
        end,
        allow,
        count,
        skip,
        &JourneyOptions::default(),
    )
}

/// Build a sculpted [`JourneyPath`] from `start` to `end` supporting optional
/// midpoint (`via_track_id`), pinned `locked_hops`, `banned_track_ids`,
/// `JourneyBias`, and loudness continuity.
#[must_use]
pub fn journey_with_options(
    index: &SoundIndex,
    start: &str,
    end: &str,
    allow: &AlbumAllow,
    count: usize,
    skip: &dyn Fn(&SoundTrack) -> bool,
    options: &JourneyOptions,
) -> Option<JourneyPath> {
    let start_at = index.track_index(start)?;
    let end_at = index.track_index(end)?;
    if count == 0 {
        return Some(JourneyPath {
            steps: Vec::new(),
            weakest_hop_index: None,
            max_hop_distance: None,
        });
    }
    if start_at == end_at || count == 1 {
        return Some(JourneyPath {
            steps: vec![JourneyStep {
                track_id: start.to_owned(),
                hop_distance: None,
                smoothness_pct: None,
            }],
            weakest_hop_index: None,
            max_hop_distance: None,
        });
    }
    if count == 2 {
        return Some(build_result(index, &[start_at, end_at]));
    }

    // Assemble ordered interior anchors `(step_index, track_at)` from `locked_hops`
    // and optional `via_track_id`.
    let mut anchors: Vec<(usize, usize)> = Vec::new();
    for &(step_idx, ref tid) in &options.locked_hops {
        if step_idx > 0 && step_idx < count - 1 {
            let at = index.track_index(tid)?;
            if at != start_at
                && at != end_at
                && !anchors.iter().any(|&(i, a)| i == step_idx || a == at)
            {
                anchors.push((step_idx, at));
            }
        }
    }
    if let Some(via_id) = options
        .via_track_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let via_at = index.track_index(via_id)?;
        if via_at != start_at && via_at != end_at && !anchors.iter().any(|&(_, at)| at == via_at) {
            let mid = count / 2;
            let chosen_idx = (1..count - 1)
                .min_by_key(|&idx| {
                    let occupied = anchors.iter().any(|&(i, _)| i == idx);
                    (occupied, idx.abs_diff(mid))
                })
                .filter(|idx| !anchors.iter().any(|&(i, _)| i == *idx));
            if let Some(idx) = chosen_idx {
                anchors.push((idx, via_at));
            }
        }
    }
    anchors.sort_by_key(|&(idx, _)| idx);

    let mut constraints = LegConstraints::default();
    for banned in &options.banned_track_ids {
        if let Some(at) = index.track_index(banned)
            && at != start_at
            && at != end_at
            && !anchors.iter().any(|&(_, a)| a == at)
        {
            constraints.blocked_indices.insert(at);
        }
    }

    if anchors.is_empty() {
        let indices = journey_indices(
            index,
            start_at,
            end_at,
            allow,
            count,
            skip,
            options,
            &mut constraints,
        );
        return Some(build_result(index, &indices));
    }

    // Reserve all fixed endpoints/anchors so interior legs never reuse them prematurely.
    let mut chain: Vec<(usize, usize)> = Vec::with_capacity(anchors.len() + 2);
    chain.push((0, start_at));
    chain.extend(anchors);
    chain.push((count - 1, end_at));
    for &(_, at) in &chain {
        constraints.blocked_indices.insert(at);
    }

    let mut combined: Vec<usize> = Vec::with_capacity(count);
    for leg in chain.windows(2) {
        let (idx_a, at_a) = leg[0];
        let (idx_b, at_b) = leg[1];
        let leg_count = idx_b - idx_a + 1;
        constraints.blocked_indices.remove(&at_a);
        constraints.blocked_indices.remove(&at_b);
        let leg_indices = if leg_count <= 2 {
            vec![at_a, at_b]
        } else {
            journey_indices(
                index,
                at_a,
                at_b,
                allow,
                leg_count,
                skip,
                options,
                &mut constraints,
            )
        };
        if combined.is_empty() {
            combined.extend_from_slice(&leg_indices);
        } else {
            combined.extend_from_slice(&leg_indices[1..]);
        }
        // Record chosen interior tracks of this leg so subsequent legs respect
        // `same_song` and artist diversity across the full sculpted journey.
        for &at in leg_indices
            .iter()
            .skip(1)
            .take(leg_indices.len().saturating_sub(2))
        {
            constraints.record_track(index, at);
        }
        constraints.blocked_indices.insert(at_a);
        constraints.blocked_indices.insert(at_b);
    }
    Some(build_result(index, &combined))
}

fn build_result(index: &SoundIndex, indices: &[usize]) -> JourneyPath {
    let mut steps = Vec::with_capacity(indices.len());
    let mut weakest_hop_index = None;
    let mut max_hop_distance: Option<f32> = None;
    for (pos, &at) in indices.iter().enumerate() {
        let (hop_distance, smoothness) = if pos == 0 {
            (None, None)
        } else {
            let d = index.between_indices(indices[pos - 1], at);
            if max_hop_distance.is_none_or(|best| d > best) {
                max_hop_distance = Some(d);
                weakest_hop_index = Some(pos);
            }
            (Some(d), Some(smoothness_pct(d)))
        };
        steps.push(JourneyStep {
            track_id: index.tracks()[at].track_id.to_string(),
            hop_distance,
            smoothness_pct: smoothness,
        });
    }
    JourneyPath {
        steps,
        weakest_hop_index,
        max_hop_distance,
    }
}

#[allow(clippy::too_many_arguments)]
fn journey_indices(
    index: &SoundIndex,
    start_at: usize,
    end_at: usize,
    allow: &AlbumAllow,
    count: usize,
    skip: &dyn Fn(&SoundTrack) -> bool,
    options: &JourneyOptions,
    constraints: &mut LegConstraints,
) -> Vec<usize> {
    if count <= MAX_DP_COUNT {
        return dp_journey(
            index,
            start_at,
            end_at,
            allow,
            count,
            skip,
            options,
            constraints,
        );
    }
    // Recursive bisection for OpenSubsonic `count > 30`: choose a clean midpoint
    // via a small 5-step DP, then solve left and right halves while preserving
    // `same_song` keys and artist token counts across halves.
    let probe = dp_journey(
        index,
        start_at,
        end_at,
        allow,
        5,
        skip,
        options,
        constraints,
    );
    if probe.len() < 3 {
        return dp_journey(
            index,
            start_at,
            end_at,
            allow,
            count.min(MAX_DP_COUNT),
            skip,
            options,
            constraints,
        );
    }
    let mid_at = probe[probe.len() / 2];
    let left_count = count.div_ceil(2);
    let right_count = count - left_count + 1;

    let inserted_end = constraints.blocked_indices.insert(end_at);
    let left = journey_indices(
        index,
        start_at,
        mid_at,
        allow,
        left_count,
        skip,
        options,
        constraints,
    );
    if inserted_end {
        constraints.blocked_indices.remove(&end_at);
    }

    // Preserve left-half tracks (`same_song` + artist token counts) into the right half.
    let prev_used_len = constraints.used_tracks.len();
    let mut added_blocked = Vec::new();
    let mut added_tokens: Vec<u32> = Vec::new();
    for &at in left.iter().take(left.len().saturating_sub(1)) {
        if constraints.blocked_indices.insert(at) {
            added_blocked.push(at);
        }
        constraints.used_tracks.push(at);
        for &tok in index.track_artist_tokens(at) {
            *constraints.artist_token_counts.entry(tok).or_default() += 1;
            added_tokens.push(tok);
        }
    }
    let right = journey_indices(
        index,
        mid_at,
        end_at,
        allow,
        right_count,
        skip,
        options,
        constraints,
    );
    for at in added_blocked {
        constraints.blocked_indices.remove(&at);
    }
    constraints.used_tracks.truncate(prev_used_len);
    for tok in added_tokens {
        if let Some(c) = constraints.artist_token_counts.get_mut(&tok) {
            *c = c.saturating_sub(1);
        }
    }

    let mut combined = left;
    combined.extend_from_slice(&right[1..]);
    combined
}

#[inline]
fn shares_artist(a: &[u32], b: &[u32]) -> bool {
    a.iter().any(|tok| b.contains(tok))
}

/// Progress `t in [0, 1]` along the leg from `a` to `b`. For close pairs
/// (`d_ab < CLOSE_PAIR_DIST`), uses exact signed projection along
/// `(v_b - v_a) / ||v_b - v_a||` (algebraically `((dot_b - dot_a + d_ab) / (2 * d_ab))`
/// on unit vectors) so candidates spread across all bands instead of piling near `0.5`.
#[inline]
fn leg_progress(d_a: f32, d_b: f32, dot_a: f32, dot_b: f32, d_ab: f32) -> f32 {
    if d_ab < CLOSE_PAIR_DIST && d_ab > 1e-6 {
        ((dot_b - dot_a + d_ab) / (2.0 * d_ab)).clamp(0.0, 1.0)
    } else {
        let sum = d_a + d_b;
        if sum > 1e-6 {
            (d_a / sum).clamp(0.0, 1.0)
        } else {
            0.5
        }
    }
}

/// Exact O(1) cosine distance from a candidate to the normalized chord point at `t`.
#[inline]
fn chord_distance(t: f32, dot_a: f32, dot_b: f32, dot_ab: f32) -> f32 {
    let omt = 1.0 - t;
    let norm_sq = (omt * omt + t * t + 2.0 * t * omt * dot_ab).max(1e-12);
    (1.0 - (omt * dot_a + t * dot_b) / norm_sq.sqrt()).max(0.0)
}

/// Pick up to `cap` candidates from one band while enforcing `<= per_artist`
/// tracks per normalized artist token so prolific artists cannot flood a band.
/// Skipped entries are appended to `overflow` only when the caller asks for a
/// sparse-library fallback.
fn pick_diverse_band(
    index: &SoundIndex,
    mut band: Vec<(f32, f32, usize)>,
    cap: usize,
    per_artist: usize,
    mut overflow: Option<&mut Vec<(f32, f32, usize)>>,
) -> Vec<usize> {
    if band.is_empty() || cap == 0 {
        return Vec::new();
    }
    let tracks = index.tracks();
    let cmp = |a: &(f32, f32, usize), b: &(f32, f32, usize)| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| tracks[a.2].track_id.cmp(&tracks[b.2].track_id))
    };

    // O(N) pre-cap per `artist_idx` to `per_artist` best tracks before partial sort
    // so a single prolific artist never monopolizes the top window.
    let mut per_idx: HashMap<u32, Vec<(f32, f32, usize)>> = HashMap::new();
    for item in band.drain(..) {
        let bucket = per_idx.entry(tracks[item.2].artist_idx).or_default();
        if bucket.len() < per_artist {
            bucket.push(item);
        } else if let Some((worst_i, worst)) =
            bucket.iter().enumerate().max_by(|(_, a), (_, b)| cmp(a, b))
            && cmp(&item, worst) == std::cmp::Ordering::Less
        {
            if let Some(ov) = overflow.as_deref_mut() {
                ov.push(*worst);
            }
            bucket[worst_i] = item;
        } else if let Some(ov) = overflow.as_deref_mut() {
            ov.push(item);
        }
    }
    let mut reduced: Vec<(f32, f32, usize)> = per_idx.into_values().flatten().collect();
    let window = (cap * 4).min(reduced.len());
    if reduced.len() > window {
        reduced.select_nth_unstable_by(window, cmp);
    }
    reduced[..window].sort_by(cmp);

    let mut picked = Vec::with_capacity(cap.min(reduced.len()));
    let mut token_counts: HashMap<u32, usize> = HashMap::new();
    let scan = |slice: &[(f32, f32, usize)],
                picked: &mut Vec<usize>,
                token_counts: &mut HashMap<u32, usize>,
                overflow: &mut Option<&mut Vec<(f32, f32, usize)>>| {
        for &item in slice {
            if picked.len() >= cap {
                break;
            }
            let toks = index.track_artist_tokens(item.2);
            if toks
                .iter()
                .any(|tok| token_counts.get(tok).copied().unwrap_or(0) >= per_artist)
            {
                if let Some(ov) = overflow.as_deref_mut() {
                    ov.push(item);
                }
                continue;
            }
            for &tok in toks {
                *token_counts.entry(tok).or_default() += 1;
            }
            picked.push(item.2);
        }
    };
    scan(
        &reduced[..window],
        &mut picked,
        &mut token_counts,
        &mut overflow,
    );
    if picked.len() < cap && window < reduced.len() {
        reduced[window..].sort_by(cmp);
        scan(
            &reduced[window..],
            &mut picked,
            &mut token_counts,
            &mut overflow,
        );
    }
    picked
}

/// 1-pass 12-band progress corridor + album-spine geodesic + minimax-pivot
/// wide-bridge guard (`M <= 320`).
fn select_corridor(
    index: &SoundIndex,
    start_at: usize,
    end_at: usize,
    allow: &AlbumAllow,
    skip: &dyn Fn(&SoundTrack) -> bool,
    constraints: &LegConstraints,
) -> Vec<usize> {
    if allow.is_empty() {
        return vec![start_at, end_at];
    }
    let tracks = index.tracks();
    let start_track = &tracks[start_at];
    let end_track = &tracks[end_at];
    let v_s = index.vector(start_at);
    let v_e = index.vector(end_at);
    let dot_se = dot200(v_s, v_e).clamp(-1.0, 1.0);
    let d_se = (1.0 - dot_se).max(0.0);

    let mut bands: [Vec<(f32, f32, usize)>; PROGRESS_BANDS] = std::array::from_fn(|_| Vec::new());

    // Minimax pivot `pm = argmin max(d_s, d_e)` computed in pass 1 (zero extra scan).
    let mut pivot_m: Option<(f32, f32, usize)> = None;
    let wide = d_se > WIDE_BRIDGE_DIST;
    let mut eligible_count = 0usize;

    for (at, track) in tracks.iter().enumerate() {
        if at == start_at || at == end_at || constraints.blocked_indices.contains(&at) {
            continue;
        }
        if !allow.allows_track_at(at, track.album_idx) {
            continue;
        }
        if skip(track)
            || track.same_song(start_track)
            || track.same_song(end_track)
            || constraints.is_same_song_as_used(index, track)
        {
            continue;
        }
        eligible_count += 1;
        let v = index.vector(at);
        let dot_s = dot200(v_s, v);
        let dot_e = dot200(v_e, v);
        let d_s = (1.0 - dot_s).max(0.0);
        let d_e = (1.0 - dot_e).max(0.0);
        let sum_d = d_s + d_e;

        let t = leg_progress(d_s, d_e, dot_s, dot_e, d_se);
        let d_chord = chord_distance(t, dot_s, dot_e, dot_se);

        let band = ((t * PROGRESS_BANDS as f32).floor() as usize).min(PROGRESS_BANDS - 1);
        bands[band].push((d_chord, sum_d, at));

        if wide {
            let minimax = d_s.max(d_e);
            if pivot_m.is_none_or(|(best_mm, best_sum, best_at)| {
                minimax < best_mm
                    || (minimax == best_mm
                        && (sum_d < best_sum
                            || (sum_d == best_sum && track.track_id < tracks[best_at].track_id)))
            }) {
                pivot_m = Some((minimax, sum_d, at));
            }
        }
    }

    let max_interior = MAX_CANDIDATES - 2;
    let mut nodes: Vec<usize> = Vec::with_capacity(MAX_CANDIDATES);
    let mut seen: HashSet<usize> = HashSet::with_capacity(MAX_CANDIDATES);
    // Lazily allocate overflow only for tiny libraries where artist-diverse
    // bands might yield <= MAX_DP_COUNT total nodes.
    let mut overflow: Option<Vec<(f32, f32, usize)>> =
        (eligible_count <= MAX_DP_COUNT * 4).then(Vec::new);
    nodes.push(start_at);
    seen.insert(start_at);
    seen.insert(end_at);

    for band in bands {
        let picked = pick_diverse_band(
            index,
            band,
            PER_BAND,
            MAX_PER_ARTIST_PER_BAND,
            overflow.as_mut(),
        );
        for at in picked {
            if nodes.len() > max_interior {
                break;
            }
            if seen.insert(at) {
                nodes.push(at);
            }
        }
    }

    // Album-spine geodesic stepping stones for curved multi-genre bridges (`d > 0.25`).
    if wide && nodes.len() - 1 < max_interior {
        let spine_room = (max_interior - (nodes.len() - 1)).min(ALBUM_SPINE_EXTRA);
        let spine = album_spine_tracks(
            index,
            start_at,
            end_at,
            allow,
            skip,
            constraints,
            &seen,
            spine_room,
        );
        for at in spine {
            if nodes.len() > max_interior {
                break;
            }
            if seen.insert(at) {
                nodes.push(at);
            }
        }
    }

    // Wide-bridge two-leg banding (`start -> pm` and `pm -> end`) when `d(start, end) > 0.25`.
    if wide
        && let Some((_, _, pm)) = pivot_m
        && nodes.len() - 1 < max_interior
    {
        if seen.insert(pm) {
            nodes.push(pm);
        }
        let room = (max_interior - (nodes.len() - 1)).min(WIDE_BRIDGE_EXTRA);
        if room > 0 {
            let v_pm = index.vector(pm);
            let dot_spm = dot200(v_s, v_pm).clamp(-1.0, 1.0);
            let d_spm = (1.0 - dot_spm).max(0.0);
            let dot_pme = dot200(v_pm, v_e).clamp(-1.0, 1.0);
            let d_pme = (1.0 - dot_pme).max(0.0);
            let leg1_active = d_spm > 0.02;
            let leg2_active = d_pme > 0.02;

            if leg1_active || leg2_active {
                let mut leg_bands: [Vec<(f32, f32, usize)>; BRIDGE_LEG_BANDS * 2] =
                    std::array::from_fn(|_| Vec::new());
                for (at, track) in tracks.iter().enumerate() {
                    if seen.contains(&at)
                        || constraints.blocked_indices.contains(&at)
                        || !allow.allows_track_at(at, track.album_idx)
                        || skip(track)
                        || track.same_song(start_track)
                        || track.same_song(end_track)
                        || constraints.is_same_song_as_used(index, track)
                    {
                        continue;
                    }
                    let v = index.vector(at);
                    let dot_pm = dot200(v_pm, v);
                    let d_pm = (1.0 - dot_pm).max(0.0);

                    let cand1 = if leg1_active {
                        let dot_s = dot200(v_s, v);
                        let d_s = (1.0 - dot_s).max(0.0);
                        let t1 = leg_progress(d_s, d_pm, dot_s, dot_pm, d_spm);
                        let dc1 = chord_distance(t1, dot_s, dot_pm, dot_spm);
                        let b1 = ((t1 * BRIDGE_LEG_BANDS as f32).floor() as usize)
                            .min(BRIDGE_LEG_BANDS - 1);
                        Some((dc1, d_s + d_pm, b1))
                    } else {
                        None
                    };
                    let cand2 = if leg2_active {
                        let dot_e = dot200(v_e, v);
                        let d_e = (1.0 - dot_e).max(0.0);
                        let t2 = leg_progress(d_pm, d_e, dot_pm, dot_e, d_pme);
                        let dc2 = chord_distance(t2, dot_pm, dot_e, dot_pme);
                        let b2 = BRIDGE_LEG_BANDS
                            + ((t2 * BRIDGE_LEG_BANDS as f32).floor() as usize)
                                .min(BRIDGE_LEG_BANDS - 1);
                        Some((dc2, d_pm + d_e, b2))
                    } else {
                        None
                    };

                    let chosen = match (cand1, cand2) {
                        (Some(a), Some(b)) => {
                            if a.0 <= b.0 {
                                a
                            } else {
                                b
                            }
                        }
                        (Some(a), None) | (None, Some(a)) => a,
                        (None, None) => continue,
                    };
                    leg_bands[chosen.2].push((chosen.0, chosen.1, at));
                }

                let per_leg_band = room.div_ceil(BRIDGE_LEG_BANDS * 2).max(2);
                let picked_legs: Vec<Vec<usize>> = leg_bands
                    .into_iter()
                    .map(|b| {
                        pick_diverse_band(index, b, per_leg_band, MAX_PER_ARTIST_PER_BAND, None)
                    })
                    .collect();
                let mut added = 0usize;
                let mut round = 0usize;
                while added < room {
                    let mut progress = false;
                    for list in &picked_legs {
                        if let Some(&at) = list.get(round) {
                            progress = true;
                            if seen.insert(at) {
                                nodes.push(at);
                                added += 1;
                                if added >= room {
                                    break;
                                }
                            }
                        }
                    }
                    if !progress {
                        break;
                    }
                    round += 1;
                }
            }
        }
    }

    // Tiny single-artist library fallback: only backfill capped overflow tracks
    // when the entire diverse corridor holds fewer than `MAX_DP_COUNT` nodes.
    if nodes.len() <= MAX_DP_COUNT
        && let Some(mut ov) = overflow
        && !ov.is_empty()
    {
        ov.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| tracks[a.2].track_id.cmp(&tracks[b.2].track_id))
        });
        for (_, _, at) in ov {
            if nodes.len() > MAX_DP_COUNT {
                break;
            }
            if seen.insert(at) {
                nodes.push(at);
            }
        }
    }

    nodes.push(end_at);
    nodes
}

#[derive(Clone)]
struct DpState {
    cost: f32,
    steps: Vec<u16>,
}

#[allow(clippy::too_many_arguments)]
fn dp_journey(
    index: &SoundIndex,
    start_at: usize,
    end_at: usize,
    allow: &AlbumAllow,
    count: usize,
    skip: &dyn Fn(&SoundTrack) -> bool,
    options: &JourneyOptions,
    constraints: &LegConstraints,
) -> Vec<usize> {
    let nodes = select_corridor(index, start_at, end_at, allow, skip, constraints);
    let m = nodes.len();
    if m <= 2 {
        return vec![start_at, end_at];
    }
    let end_node = m - 1;
    let waypoints = count.saturating_sub(2).min(m - 2);
    if waypoints == 0 {
        return vec![start_at, end_at];
    }

    // Precompute M x M symmetric cosine distance matrix and penalty-free
    // hop-cost lower bounds (`d^HOP_EXPONENT`).
    let mut dist = vec![0.0f32; m * m];
    let mut dist_pow = vec![0.0f32; m * m];
    for i in 0..m {
        for j in (i + 1)..m {
            let d = index.between_indices(nodes[i], nodes[j]);
            let dp = d.powf(HOP_EXPONENT);
            dist[i * m + j] = d;
            dist[j * m + i] = d;
            dist_pow[i * m + j] = dp;
            dist_pow[j * m + i] = dp;
        }
    }

    // Precompute bounded DP neighbors per node, splitting into `NEAREST_FANOUT`
    // local neighbors + `FORWARD_FANOUT` forward-progress neighbors so dense
    // clusters can never trap the DP before reaching `end_node`.
    let tracks = index.tracks();
    let total_fanout = NEAREST_FANOUT + FORWARD_FANOUT;
    let mut neighbors: Vec<Vec<usize>> = Vec::with_capacity(end_node);
    for u in 0..end_node {
        if m <= 80 || m - 2 <= total_fanout {
            let mut order: Vec<usize> = (1..end_node).filter(|&v| v != u).collect();
            order.sort_by(|&a, &b| {
                dist[u * m + a]
                    .total_cmp(&dist[u * m + b])
                    .then_with(|| tracks[nodes[a]].track_id.cmp(&tracks[nodes[b]].track_id))
            });
            neighbors.push(order);
        } else {
            let mut nearest: Vec<usize> = (1..end_node).filter(|&v| v != u).collect();
            nearest.sort_by(|&a, &b| {
                dist[u * m + a]
                    .total_cmp(&dist[u * m + b])
                    .then_with(|| tracks[nodes[a]].track_id.cmp(&tracks[nodes[b]].track_id))
            });
            let mut picked: Vec<usize> = nearest.iter().copied().take(NEAREST_FANOUT).collect();
            let mut in_picked: HashSet<usize> = picked.iter().copied().collect();

            let mut forward: Vec<usize> = (1..end_node)
                .filter(|&v| v != u && !in_picked.contains(&v))
                .collect();
            forward.sort_by(|&a, &b| {
                let fa = dist[u * m + a] + 0.35 * dist[a * m + end_node];
                let fb = dist[u * m + b] + 0.35 * dist[b * m + end_node];
                fa.total_cmp(&fb)
                    .then_with(|| tracks[nodes[a]].track_id.cmp(&tracks[nodes[b]].track_id))
            });
            for v in forward.into_iter().take(FORWARD_FANOUT) {
                if in_picked.insert(v) {
                    picked.push(v);
                }
            }
            neighbors.push(picked);
        }
    }

    let node_tokens: Vec<&[u32]> = nodes
        .iter()
        .map(|&at| index.track_artist_tokens(at))
        .collect();
    let node_lufs: Vec<Option<f32>> = if options.lufs_by_track.is_empty() {
        vec![None; m]
    } else {
        nodes
            .iter()
            .map(|&at| options.lufs_by_track.get(&*tracks[at].track_id).copied())
            .collect()
    };
    let node_unplayed: Vec<bool> =
        if options.bias == JourneyBias::Unplayed && !options.unplayed_tracks.is_empty() {
            nodes
                .iter()
                .map(|&at| options.unplayed_tracks.contains(&*tracks[at].track_id))
                .collect()
        } else {
            vec![false; m]
        };

    let strict_artist_cap = if count <= 10 {
        1usize
    } else if count <= 25 {
        2usize
    } else {
        3usize
    };

    // Primary pass with interior artist-token cap; fallback pass relaxes hard cap
    // for small libraries while keeping soft penalties intact.
    if let Some(best) = run_dp(
        index,
        &nodes,
        &node_tokens,
        &node_lufs,
        &node_unplayed,
        options.bias,
        constraints,
        &dist,
        &dist_pow,
        &neighbors,
        waypoints,
        strict_artist_cap,
    ) {
        return best;
    }
    if let Some(best) = run_dp(
        index,
        &nodes,
        &node_tokens,
        &node_lufs,
        &node_unplayed,
        options.bias,
        constraints,
        &dist,
        &dist_pow,
        &neighbors,
        waypoints,
        usize::MAX,
    ) {
        return best;
    }
    vec![start_at, end_at]
}

#[allow(clippy::too_many_arguments)]
fn edge_cost(
    index: &SoundIndex,
    nodes: &[usize],
    node_tokens: &[&[u32]],
    node_lufs: &[Option<f32>],
    node_unplayed: &[bool],
    bias: JourneyBias,
    dist: &[f32],
    state: &DpState,
    v: usize,
    is_end: bool,
) -> Option<f32> {
    let m = nodes.len();
    let end_node = m - 1;
    let tracks = index.tracks();
    let prev = usize::from(*state.steps.last()?);
    let track_prev = &tracks[nodes[prev]];
    let track_v = &tracks[nodes[v]];

    let d = dist[prev * m + v];
    if d < SAME_SOUND {
        let different_pieces = track_v.recording.is_some() && track_prev.recording.is_some();
        if !different_pieces {
            return None;
        }
    }

    let mut eff = d;
    if shares_artist(node_tokens[v], node_tokens[prev]) {
        eff += PENALTY_CONSECUTIVE_ARTIST;
    } else if state
        .steps
        .iter()
        .any(|&s| shares_artist(node_tokens[v], node_tokens[usize::from(s)]))
    {
        eff += PENALTY_EARLIER_ARTIST;
    }

    // Soft loudness continuity (`|lufs_u - lufs_v|`) and directional EnergyRise / WindDown bias.
    if let (Some(l_prev), Some(l_v)) = (node_lufs[prev], node_lufs[v]) {
        let delta = l_v - l_prev;
        eff += LUFS_STEP_WEIGHT * delta.abs().min(LUFS_DELTA_CAP);
        match bias {
            JourneyBias::EnergyRise if delta < -1.0 => {
                eff += 0.008 * (-delta).min(8.0);
            }
            JourneyBias::WindDown if delta > 1.0 => {
                eff += 0.008 * delta.min(8.0);
            }
            _ => {}
        }
    }

    if !is_end {
        if shares_artist(node_tokens[v], node_tokens[0])
            || shares_artist(node_tokens[v], node_tokens[end_node])
        {
            eff += PENALTY_ENDPOINT_ARTIST;
        }
        let end_album = tracks[nodes[end_node]].album_idx;
        if track_v.album_idx == end_album
            || state
                .steps
                .iter()
                .any(|&s| tracks[nodes[usize::from(s)]].album_idx == track_v.album_idx)
        {
            eff += PENALTY_SAME_ALBUM;
        }
        if (1..=75).contains(&track_v.duration_s) {
            eff += PENALTY_INTERIOR_SKIT;
        }
        if bias == JourneyBias::Unplayed && !node_unplayed[v] {
            // Non-negative penalty on already-played tracks preserves monotone lower-bound pruning.
            eff += 0.045;
        }
    }

    Some(eff.powf(HOP_EXPONENT))
}

#[allow(clippy::too_many_arguments)]
fn run_dp(
    index: &SoundIndex,
    nodes: &[usize],
    node_tokens: &[&[u32]],
    node_lufs: &[Option<f32>],
    node_unplayed: &[bool],
    bias: JourneyBias,
    constraints: &LegConstraints,
    dist: &[f32],
    dist_pow: &[f32],
    neighbors: &[Vec<usize>],
    waypoints: usize,
    artist_cap: usize,
) -> Option<Vec<usize>> {
    let m = nodes.len();
    let end_node = m - 1;
    let tracks = index.tracks();

    let mut layers: Vec<Vec<Vec<DpState>>> = Vec::with_capacity(waypoints + 1);
    let mut layer0 = vec![Vec::new(); end_node];
    layer0[0].push(DpState {
        cost: 0.0,
        steps: vec![0u16],
    });
    layers.push(layer0);

    for layer in 1..=waypoints {
        let mut next_layer: Vec<Vec<DpState>> = vec![Vec::new(); end_node];
        let prev_layer = &layers[layer - 1];

        for (u, states) in prev_layer.iter().enumerate() {
            if states.is_empty() {
                continue;
            }
            for &v in &neighbors[u] {
                let track_v = &tracks[nodes[v]];
                let min_step_cost = dist_pow[u * m + v];
                for state in states {
                    // Monotone O(1) lower-bound prune before `same_song` / `steps` scans:
                    // penalties are non-negative, and `states` is sorted by ascending `cost`.
                    if next_layer[v].len() == BEAM_WIDTH
                        && next_layer[v]
                            .last()
                            .is_some_and(|worst| state.cost + min_step_cost >= worst.cost)
                    {
                        break;
                    }
                    if state.steps.contains(&(v as u16)) {
                        continue;
                    }
                    if state
                        .steps
                        .iter()
                        .any(|&s| track_v.same_song(&tracks[nodes[usize::from(s)]]))
                    {
                        continue;
                    }
                    if artist_cap < usize::MAX {
                        let cap_hit = node_tokens[v].iter().any(|tok| {
                            let prior = constraints.artist_count_for(*tok);
                            let in_leg = state.steps[1..]
                                .iter()
                                .filter(|&&s| node_tokens[usize::from(s)].contains(tok))
                                .count();
                            prior + in_leg >= artist_cap
                        });
                        if cap_hit {
                            continue;
                        }
                    }
                    let Some(step_cost) = edge_cost(
                        index,
                        nodes,
                        node_tokens,
                        node_lufs,
                        node_unplayed,
                        bias,
                        dist,
                        state,
                        v,
                        false,
                    ) else {
                        continue;
                    };
                    let total_cost = state.cost + step_cost;
                    let bucket = &mut next_layer[v];
                    if bucket.len() == BEAM_WIDTH
                        && bucket.last().is_some_and(|worst| total_cost >= worst.cost)
                    {
                        continue;
                    }
                    let mut steps = Vec::with_capacity(state.steps.len() + 1);
                    steps.extend_from_slice(&state.steps);
                    steps.push(v as u16);
                    bucket.push(DpState {
                        cost: total_cost,
                        steps,
                    });
                    bucket.sort_by(|a, b| {
                        a.cost.total_cmp(&b.cost).then_with(|| {
                            a.steps
                                .iter()
                                .map(|&s| tracks[nodes[usize::from(s)]].track_id.as_ref())
                                .cmp(
                                    b.steps
                                        .iter()
                                        .map(|&s| tracks[nodes[usize::from(s)]].track_id.as_ref()),
                                )
                        })
                    });
                    if bucket.len() > BEAM_WIDTH {
                        bucket.truncate(BEAM_WIDTH);
                    }
                }
            }
        }
        layers.push(next_layer);
    }

    // Try full requested length first, falling back cleanly to the longest
    // reachable shorter path if the library is sparse.
    for layer in (1..=waypoints).rev() {
        let mut best: Option<(f32, Vec<u16>)> = None;
        for states in &layers[layer] {
            for state in states {
                let Some(close_cost) = edge_cost(
                    index,
                    nodes,
                    node_tokens,
                    node_lufs,
                    node_unplayed,
                    bias,
                    dist,
                    state,
                    end_node,
                    true,
                ) else {
                    continue;
                };
                let total = state.cost + close_cost;
                let better = match &best {
                    None => true,
                    Some((best_cost, best_steps)) => {
                        total < *best_cost
                            || (total == *best_cost
                                && state
                                    .steps
                                    .iter()
                                    .map(|&s| tracks[nodes[usize::from(s)]].track_id.as_ref())
                                    .lt(best_steps
                                        .iter()
                                        .map(|&s| tracks[nodes[usize::from(s)]].track_id.as_ref())))
                    }
                };
                if better {
                    best = Some((total, state.steps.clone()));
                }
            }
        }
        if let Some((_, steps)) = best {
            let mut out: Vec<usize> = steps.into_iter().map(|s| nodes[usize::from(s)]).collect();
            out.push(nodes[end_node]);
            return Some(out);
        }
    }
    None
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
