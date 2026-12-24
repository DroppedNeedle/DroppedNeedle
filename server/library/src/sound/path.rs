//! Hybrid A-to-B Sonic Journeys over [`SoundIndex`].
//!
//! Uses a 1-pass 12-band progress corridor + 2-pivot wide-bridge guard
//! (`d(start, end) > 0.25`, `M <= 320`), `M x M` pairwise cosine distances,
//! convex `d^2.5` layered DP (beam `K = 3`) with soft artist/album/skit
//! diversity penalties, and recursive bisection for OpenSubsonic `count > 30`.

use std::collections::HashSet;

use super::scope::AlbumAllow;
use super::search::{SAME_SOUND, SoundIndex, SoundTrack};

/// Maximum path length handled directly by one DP pass; longer paths (e.g.
/// OpenSubsonic `findSonicPath` with `count > 30`) bisect recursively.
const MAX_DP_COUNT: usize = 30;
/// Progress corridor bands along `t in [0, 1]`.
const PROGRESS_BANDS: usize = 12;
/// Top off-corridor tracks kept per band (`12 * 22 = 264`).
const PER_BAND: usize = 22;
/// Extra stepping stones pulled around the 2-pivot bridge when `d(start, end) > 0.25`.
const WIDE_BRIDGE_EXTRA: usize = 54;
/// Distance threshold above which the 2-pivot wide-bridge guard activates.
const WIDE_BRIDGE_DIST: f32 = 0.25;
/// Hard cap on DP candidate graph size `M` (including `start` and `end`).
const MAX_CANDIDATES: usize = 320;
/// Beam width per `(layer, node)` in the convex `d^2.5` DP.
const BEAM_WIDTH: usize = 3;
/// Nearest graph neighbors expanded per DP node when `M > 80`.
const NEIGHBOR_FANOUT: usize = 64;

/// Convex hop exponent: strongly penalizes large sonic jumps while preferring
/// smooth sequences of smaller hops.
const HOP_EXPONENT: f32 = 2.5;
/// Soft penalty for consecutive tracks by the same artist.
const PENALTY_CONSECUTIVE_ARTIST: f32 = 0.045;
/// Soft penalty for an interior track sharing an album with an earlier step or `end`.
const PENALTY_SAME_ALBUM: f32 = 0.030;
/// Soft penalty for reusing a non-consecutive artist already present in the path.
const PENALTY_EARLIER_ARTIST: f32 = 0.025;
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
    /// `round(100 * exp(-d / 0.22)).clamp(5, 100)`.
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
    (100.0 * (-distance.max(0.0) / 0.22).exp())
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
    let mut blocked: HashSet<usize> = HashSet::new();
    let indices = journey_indices(index, start_at, end_at, allow, count, skip, &mut blocked);
    Some(build_result(index, &indices))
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
            track_id: index.tracks()[at].track_id.clone(),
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

fn journey_indices(
    index: &SoundIndex,
    start_at: usize,
    end_at: usize,
    allow: &AlbumAllow,
    count: usize,
    skip: &dyn Fn(&SoundTrack) -> bool,
    blocked: &mut HashSet<usize>,
) -> Vec<usize> {
    if count <= MAX_DP_COUNT {
        return dp_journey(index, start_at, end_at, allow, count, skip, blocked);
    }
    // Recursive bisection for OpenSubsonic `count > 30`: choose a clean midpoint
    // via a small 5-step DP, then solve left and right halves without repeats.
    let probe = dp_journey(index, start_at, end_at, allow, 5, skip, blocked);
    if probe.len() < 3 {
        return dp_journey(
            index,
            start_at,
            end_at,
            allow,
            count.min(MAX_DP_COUNT),
            skip,
            blocked,
        );
    }
    let mid_at = probe[probe.len() / 2];
    let left_count = count.div_ceil(2);
    let right_count = count - left_count + 1;

    blocked.insert(end_at);
    let left = journey_indices(index, start_at, mid_at, allow, left_count, skip, blocked);
    blocked.remove(&end_at);

    for &at in left.iter().take(left.len().saturating_sub(1)) {
        blocked.insert(at);
    }
    let right = journey_indices(index, mid_at, end_at, allow, right_count, skip, blocked);
    for &at in left.iter().take(left.len().saturating_sub(1)) {
        blocked.remove(&at);
    }

    let mut combined = left;
    combined.extend_from_slice(&right[1..]);
    combined
}

#[inline]
fn dot200(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// 1-pass 12-band progress corridor + 2-pivot wide-bridge guard (`M <= 320`).
fn select_corridor(
    index: &SoundIndex,
    start_at: usize,
    end_at: usize,
    allow: &AlbumAllow,
    skip: &dyn Fn(&SoundTrack) -> bool,
    blocked: &HashSet<usize>,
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

    // Best pivot leaning toward `start` and leaning toward `end` for wide gaps.
    let mut pivot_a: Option<(f32, usize)> = None;
    let mut pivot_b: Option<(f32, usize)> = None;
    let wide = d_se > WIDE_BRIDGE_DIST;

    for (at, track) in tracks.iter().enumerate() {
        if at == start_at || at == end_at || blocked.contains(&at) {
            continue;
        }
        if !allow.allows(track.album_idx) {
            continue;
        }
        if skip(track) || track.same_song(start_track) || track.same_song(end_track) {
            continue;
        }
        let v = index.vector(at);
        let dot_s = dot200(v_s, v);
        let dot_e = dot200(v_e, v);
        let d_s = (1.0 - dot_s).max(0.0);
        let d_e = (1.0 - dot_e).max(0.0);

        let sum_d = d_s + d_e;
        let t = if sum_d > 1e-6 {
            (d_s / sum_d).clamp(0.0, 1.0)
        } else {
            0.5
        };
        // Exact O(1) distance to unit chord point at progress `t`.
        let one_minus_t = 1.0 - t;
        let chord_norm_sq =
            (one_minus_t * one_minus_t + t * t + 2.0 * t * one_minus_t * dot_se).max(1e-12);
        let chord_dot = (one_minus_t * dot_s + t * dot_e) / chord_norm_sq.sqrt();
        let d_chord = (1.0 - chord_dot).max(0.0);

        let band = ((t * PROGRESS_BANDS as f32).floor() as usize).min(PROGRESS_BANDS - 1);
        bands[band].push((d_chord, sum_d, at));

        if wide {
            if d_s >= 0.03 && d_e < d_se {
                let score_a = d_s + 0.45 * d_e;
                if pivot_a.is_none_or(|(best, best_at)| {
                    score_a < best || (score_a == best && track.track_id < tracks[best_at].track_id)
                }) {
                    pivot_a = Some((score_a, at));
                }
            }
            if d_e >= 0.03 && d_s < d_se {
                let score_b = 0.45 * d_s + d_e;
                if pivot_b.is_none_or(|(best, best_at)| {
                    score_b < best || (score_b == best && track.track_id < tracks[best_at].track_id)
                }) {
                    pivot_b = Some((score_b, at));
                }
            }
        }
    }

    let max_interior = MAX_CANDIDATES - 2;
    let mut nodes: Vec<usize> = Vec::with_capacity(MAX_CANDIDATES);
    let mut seen: HashSet<usize> = HashSet::with_capacity(MAX_CANDIDATES);
    nodes.push(start_at);
    seen.insert(start_at);
    seen.insert(end_at);

    for band in &mut bands {
        let cmp = |a: &(f32, f32, usize), b: &(f32, f32, usize)| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| tracks[a.2].track_id.cmp(&tracks[b.2].track_id))
        };
        if band.len() > PER_BAND {
            band.select_nth_unstable_by(PER_BAND, cmp);
            band.truncate(PER_BAND);
        }
        band.sort_by(cmp);
        for &(_, _, at) in band.iter() {
            if nodes.len() - 1 >= max_interior {
                break;
            }
            if seen.insert(at) {
                nodes.push(at);
            }
        }
    }

    // Wide-bridge 2-pivot pull when `d(start, end) > 0.25`.
    if wide
        && let (Some((_, pa)), Some((_, pb))) = (pivot_a, pivot_b)
        && pa != pb
        && nodes.len() - 1 < max_interior
    {
        let v_pa = index.vector(pa);
        let v_pb = index.vector(pb);
        let dot_ab = dot200(v_pa, v_pb).clamp(-1.0, 1.0);
        if (1.0 - dot_ab) > 0.02 {
            let mut extra: Vec<(f32, usize)> = Vec::new();
            for (at, track) in tracks.iter().enumerate() {
                if seen.contains(&at)
                    || blocked.contains(&at)
                    || !allow.allows(track.album_idx)
                    || skip(track)
                    || track.same_song(start_track)
                    || track.same_song(end_track)
                {
                    continue;
                }
                let v = index.vector(at);
                let dot_a = dot200(v_pa, v);
                let dot_b = dot200(v_pb, v);
                let d_a = (1.0 - dot_a).max(0.0);
                let d_b = (1.0 - dot_b).max(0.0);
                let sum = d_a + d_b;
                let t = if sum > 1e-6 {
                    (d_a / sum).clamp(0.0, 1.0)
                } else {
                    0.5
                };
                let omt = 1.0 - t;
                let norm = (omt * omt + t * t + 2.0 * t * omt * dot_ab)
                    .max(1e-12)
                    .sqrt();
                let d_bridge = (1.0 - (omt * dot_a + t * dot_b) / norm).max(0.0);
                extra.push((d_bridge, at));
            }
            let room = (max_interior - (nodes.len() - 1)).min(WIDE_BRIDGE_EXTRA);
            let cmp = |a: &(f32, usize), b: &(f32, usize)| {
                a.0.total_cmp(&b.0)
                    .then_with(|| tracks[a.1].track_id.cmp(&tracks[b.1].track_id))
            };
            if extra.len() > room {
                extra.select_nth_unstable_by(room, cmp);
                extra.truncate(room);
            }
            extra.sort_by(cmp);
            for (_, at) in extra {
                if seen.insert(at) {
                    nodes.push(at);
                }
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

fn dp_journey(
    index: &SoundIndex,
    start_at: usize,
    end_at: usize,
    allow: &AlbumAllow,
    count: usize,
    skip: &dyn Fn(&SoundTrack) -> bool,
    blocked: &HashSet<usize>,
) -> Vec<usize> {
    let nodes = select_corridor(index, start_at, end_at, allow, skip, blocked);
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

    // Precompute nearest interior neighbors per node for bounded-fanout DP.
    let tracks = index.tracks();
    let fanout = if m <= 80 {
        m - 2
    } else {
        NEIGHBOR_FANOUT.min(m - 2)
    };
    let mut neighbors: Vec<Vec<usize>> = Vec::with_capacity(end_node);
    for u in 0..end_node {
        let mut order: Vec<usize> = (1..end_node).filter(|&v| v != u).collect();
        order.sort_by(|&a, &b| {
            dist[u * m + a]
                .total_cmp(&dist[u * m + b])
                .then_with(|| tracks[nodes[a]].track_id.cmp(&tracks[nodes[b]].track_id))
        });
        order.truncate(fanout);
        neighbors.push(order);
    }

    let strict_artist_cap = if count <= 10 {
        1usize
    } else if count <= 25 {
        2usize
    } else {
        3usize
    };

    // Primary pass with interior artist cap; fallback pass relaxes hard cap for
    // small libraries while keeping soft penalties intact.
    if let Some(best) = run_dp(
        index,
        &nodes,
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

fn edge_cost(
    index: &SoundIndex,
    nodes: &[usize],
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
    if track_v.artist_idx == track_prev.artist_idx {
        eff += PENALTY_CONSECUTIVE_ARTIST;
    } else if state
        .steps
        .iter()
        .any(|&s| tracks[nodes[usize::from(s)]].artist_idx == track_v.artist_idx)
    {
        eff += PENALTY_EARLIER_ARTIST;
    }

    if !is_end {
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
    }

    Some(eff.powf(HOP_EXPONENT))
}

#[allow(clippy::too_many_arguments)]
fn run_dp(
    index: &SoundIndex,
    nodes: &[usize],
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
                        let used = state.steps[1..]
                            .iter()
                            .filter(|&&s| {
                                tracks[nodes[usize::from(s)]].artist_idx == track_v.artist_idx
                            })
                            .count();
                        if used >= artist_cap {
                            continue;
                        }
                    }
                    let Some(step_cost) = edge_cost(index, nodes, dist, state, v, false) else {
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
                                .map(|&s| tracks[nodes[usize::from(s)]].track_id.as_str())
                                .cmp(
                                    b.steps
                                        .iter()
                                        .map(|&s| tracks[nodes[usize::from(s)]].track_id.as_str()),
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
                let Some(close_cost) = edge_cost(index, nodes, dist, state, end_node, true) else {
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
                                    .map(|&s| tracks[nodes[usize::from(s)]].track_id.as_str())
                                    .lt(best_steps
                                        .iter()
                                        .map(|&s| tracks[nodes[usize::from(s)]].track_id.as_str())))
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
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::sound::{EMBEDDING, TAG_COUNT, sql};

    fn unit_vec(coords: &[f32]) -> Vec<u8> {
        let mut v = vec![0.0f32; EMBEDDING];
        for (slot, &val) in v.iter_mut().zip(coords.iter()) {
            *slot = val;
        }
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn row(
        id: &str,
        album: &str,
        artist: &str,
        recording: Option<&str>,
        duration_s: Option<f64>,
        coords: &[f32],
    ) -> sql::SearchTrack {
        sql::SearchTrack {
            track_id: id.to_owned(),
            vector: unit_vec(coords),
            tags: vec![10u8; TAG_COUNT],
            title: format!("Title {id}"),
            artist_name: artist.to_owned(),
            artist_id: Some(artist.to_owned()),
            artist_mbid: None,
            recording_mbid: recording.map(str::to_owned),
            album_id: album.to_owned(),
            album_title: format!("Album {album}"),
            album_artist_name: artist.to_owned(),
            album_artist_id: artist.to_owned(),
            album_artist_mbid: None,
            release_group_mbid: None,
            is_various_artists: false,
            album_total_tracks: 10,
            art_missing: false,
            duration_seconds: duration_s,
            disc_number: 1,
            track_number: 1,
        }
    }

    #[test]
    fn journey_bridges_genre_gap_and_respects_album_allow() {
        // 1. Wide genre gap: start = (1, 0, 0), end = (0, 1, 0) -> d = 1.0.
        //    Straight SLERP chord (cos t, sin t, 0) has NO tracks within CUT_OFF=0.15!
        //    A curved 3-step bridge passes smoothly through z > 0.
        let mut rows = vec![
            row(
                "start",
                "al_start",
                "ar_start",
                None,
                Some(210.0),
                &[1.0, 0.0, 0.0],
            ),
            row(
                "end",
                "al_end",
                "ar_end",
                None,
                Some(220.0),
                &[0.0, 1.0, 0.0],
            ),
            row(
                "b1",
                "al_b1",
                "ar_b1",
                None,
                Some(200.0),
                &[0.85, 0.05, 0.52],
            ),
            row(
                "b2",
                "al_b2",
                "ar_b2",
                None,
                Some(210.0),
                &[0.45, 0.45, 0.77],
            ),
            row(
                "b3",
                "al_b3",
                "ar_b3",
                None,
                Some(205.0),
                &[0.05, 0.85, 0.52],
            ),
            // Skit at identical position as b2 (should lose to full-length b2).
            row(
                "b2_skit",
                "al_b2s",
                "ar_b2s",
                None,
                Some(30.0),
                &[0.45, 0.45, 0.77],
            ),
            // Same artist as start at identical position as b1 (should lose to fresh artist b1).
            row(
                "b1_same",
                "al_b1s",
                "ar_start",
                None,
                Some(200.0),
                &[0.85, 0.05, 0.52],
            ),
        ];

        // 2. Plant 50 disallowed decoy tracks right on the straight chord (al_other)
        //    plus 3 allowed tracks (al_mine) slightly further off-chord to verify
        //    AlbumAllow pre-filtering prevents Keep::Mine starvation.
        for i in 0..50 {
            let t = (i as f32 + 1.0) / 51.0;
            let angle = t * std::f32::consts::FRAC_PI_2;
            rows.push(row(
                &format!("decoy_{i:02}"),
                "al_other",
                &format!("ar_decoy_{i:02}"),
                None,
                Some(200.0),
                &[angle.cos(), angle.sin(), 0.0],
            ));
        }

        let index = SoundIndex::build_for_test(1, rows);

        // Allow only the curved bridge albums (exclude al_other decoys).
        let allowed: HashSet<String> = [
            "al_start", "al_b1", "al_b2", "al_b3", "al_b2s", "al_b1s", "al_end",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let allow = AlbumAllow::from_album_ids(&index, &allowed);

        let path =
            journey(&index, "start", "end", &allow, 5, &|_| false).expect("journey succeeds");
        let ids: Vec<&str> = path.steps.iter().map(|s| s.track_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["start", "b1", "b2", "b3", "end"],
            "corridor DP must bridge curved gap, skip decoys outside AlbumAllow, avoid skit & same-artist stall"
        );
        assert_eq!(path.steps[0].hop_distance, None);
        assert_eq!(path.steps[0].smoothness_pct, None);
        let max_hop = path.max_hop_distance.expect("max hop");
        assert!(max_hop < 0.25, "all hops should be smooth, got {max_hop}");
        assert!(path.weakest_hop_index.is_some());
        for step in &path.steps[1..] {
            let d = step.hop_distance.expect("hop distance");
            assert_eq!(step.smoothness_pct, Some(smoothness_pct(d)));
        }

        // Verify similar_in with AlbumAllow is never starved by closer disallowed tracks.
        let near_rows = {
            let mut v = vec![
                row(
                    "seed",
                    "al_seed",
                    "ar_seed",
                    None,
                    Some(200.0),
                    &[1.0, 0.0, 0.0, 0.0],
                ),
                row(
                    "mine_1",
                    "al_mine",
                    "ar_m1",
                    None,
                    Some(200.0),
                    &[0.95, 0.312, 0.0, 0.0],
                ),
                row(
                    "mine_2",
                    "al_mine",
                    "ar_m2",
                    None,
                    Some(200.0),
                    &[0.94, 0.0, 0.341, 0.0],
                ),
                row(
                    "mine_3",
                    "al_mine",
                    "ar_m3",
                    None,
                    Some(200.0),
                    &[0.93, 0.0, 0.0, 0.367],
                ),
            ];
            for i in 0..45 {
                v.push(row(
                    &format!("other_{i:02}"),
                    "al_other",
                    &format!("ar_o_{i:02}"),
                    None,
                    Some(200.0),
                    &[0.999, 0.044 + i as f32 * 0.001, 0.0],
                ));
            }
            v
        };
        let near_idx = SoundIndex::build_for_test(1, near_rows);
        let allow_mine =
            AlbumAllow::from_album_ids(&near_idx, &["al_mine".to_owned()].into_iter().collect());
        let hits = near_idx
            .similar_in("seed", &allow_mine, 3, &|_| false)
            .expect("similar_in");
        assert_eq!(
            hits.iter().map(|h| h.track_id.as_str()).collect::<Vec<_>>(),
            vec!["mine_1", "mine_2", "mine_3"],
            "AlbumAllow pre-filter must never starve Keep::Mine behind closer server tracks"
        );

        // 3. different_pieces recording-MBID rule: two tracks at d = 0.0 (< SAME_SOUND).
        let dup_rows = vec![
            row(
                "s",
                "al1",
                "ar1",
                Some("rec-s"),
                Some(200.0),
                &[1.0, 0.0, 0.0],
            ),
            row(
                "e",
                "al2",
                "ar2",
                Some("rec-e"),
                Some(200.0),
                &[0.92, 0.39, 0.0],
            ),
            row(
                "same_no_rec",
                "al3",
                "ar3",
                None,
                Some(200.0),
                &[1.0, 0.0, 0.0],
            ),
            row(
                "same_with_rec",
                "al4",
                "ar4",
                Some("rec-mid"),
                Some(200.0),
                &[1.0, 0.0, 0.0],
            ),
        ];
        let dup_idx = SoundIndex::build_for_test(1, dup_rows);
        let dup_path = journey(&dup_idx, "s", "e", &AlbumAllow::Everything, 3, &|_| false)
            .expect("dup journey");
        assert_eq!(
            dup_path
                .steps
                .iter()
                .map(|s| s.track_id.as_str())
                .collect::<Vec<_>>(),
            vec!["s", "same_with_rec", "e"],
            "different_pieces allows distinct recordings at d < SAME_SOUND while skipping un-identified copies"
        );

        // 4. Degenerate cases & recursive bisection (count > 30).
        let same = journey(
            &index,
            "start",
            "start",
            &AlbumAllow::Everything,
            5,
            &|_| false,
        )
        .expect("same");
        assert_eq!(same.steps.len(), 1);
        let pair = journey(&index, "start", "end", &AlbumAllow::Everything, 2, &|_| {
            false
        })
        .expect("pair");
        assert_eq!(pair.steps.len(), 2);

        let long_path = journey(&index, "start", "end", &AlbumAllow::Everything, 35, &|_| {
            false
        })
        .expect("bisection journey");
        assert_eq!(long_path.steps.first().unwrap().track_id, "start");
        assert_eq!(long_path.steps.last().unwrap().track_id, "end");
        assert!(
            long_path.steps.len() > 30,
            "recursive bisection should support count > 30, got {}",
            long_path.steps.len()
        );
    }
}
