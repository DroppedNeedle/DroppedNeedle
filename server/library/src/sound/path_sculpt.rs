//! Album-spine geodesic bridge discovery, sculptable journey options,
//! cross-leg/bisection deduplication state, and single-hop reroll solver.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{JourneyStep, smoothness_pct};
use crate::sound::index::SoundIndex;
use crate::sound::models::SoundTrack;
use crate::sound::scope::AlbumAllow;
use crate::sound::search::SAME_SOUND;
use crate::sound::vectors::dot200;

/// Nearest album centroids expanded per popped node during geodesic spine search.
const SPINE_KNN: usize = 16;
/// Maximum candidate albums admitted into the local Dijkstra corridor graph so
/// 10k-album libraries pre-filter in O(A) before Dijkstra (~80k dot products, < 3 ms).
const SPINE_MAX_CANDIDATE_ALBUMS: usize = 512;
/// Maximum Dijkstra frontier pops over the pre-filtered album corridor graph.
const SPINE_MAX_POPS: usize = 160;
/// Maximum tracks pulled from each geodesic spine album into the DP corridor.
const TRACKS_PER_SPINE_ALBUM: usize = 4;
/// Soft penalty weight per LUFS loudness jump between consecutive journey hops.
pub(super) const LUFS_STEP_WEIGHT: f32 = 0.0035;
/// Maximum LUFS delta considered in the soft continuity penalty.
pub(super) const LUFS_DELTA_CAP: f32 = 12.0;

/// Directional / novelty bias steering Sculptable Journeys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JourneyBias {
    /// Minimize sonic jumps (default).
    #[default]
    Smoothest,
    /// Favor tracks the caller has never played yet.
    Unplayed,
    /// Gently build energy/loudness from start toward destination.
    EnergyRise,
    /// Gently wind down energy/loudness from start toward destination.
    WindDown,
}

/// Optional sculpting controls for [`super::path::journey_with_options`].
#[derive(Debug, Clone, Default)]
pub struct JourneyOptions {
    /// Optional midpoint track id (`start -> via -> end`).
    pub via_track_id: Option<String>,
    /// Interior step indices (`1..count-1`) pinned to specific track ids.
    pub locked_hops: Vec<(usize, String)>,
    /// Track ids banned from all interior steps.
    pub banned_track_ids: HashSet<String>,
    /// Directional or novelty bias.
    pub bias: JourneyBias,
    /// Optional per-track integrated loudness in LUFS for loudness continuity
    /// and EnergyRise / WindDown shaping.
    pub lufs_by_track: HashMap<String, f32>,
    /// Tracks known to be unplayed by the caller (used when `bias == Unplayed`).
    pub unplayed_tracks: HashSet<String>,
}

/// Best single-hop replacement track bridging `prev_track_id` and `next_track_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct RerollHopHit {
    pub step: JourneyStep,
    pub next_hop_distance: f32,
    pub next_smoothness_pct: u8,
}

/// Shared deduplication and artist-diversity state carried across recursive
/// bisection halves (`count > 30`) and multi-leg sculpted journeys (`via` / `locked_hops`).
#[derive(Default)]
pub(super) struct LegConstraints {
    pub(super) blocked_indices: HashSet<usize>,
    pub(super) used_tracks: Vec<usize>,
    pub(super) artist_token_counts: HashMap<u32, usize>,
}

impl LegConstraints {
    pub(super) fn record_track(&mut self, index: &SoundIndex, at: usize) {
        self.blocked_indices.insert(at);
        self.used_tracks.push(at);
        for &tok in index.track_artist_tokens(at) {
            *self.artist_token_counts.entry(tok).or_default() += 1;
        }
    }

    pub(super) fn is_same_song_as_used(&self, index: &SoundIndex, track: &SoundTrack) -> bool {
        let tracks = index.tracks();
        self.used_tracks
            .iter()
            .any(|&used| track.same_song(&tracks[used]))
    }

    pub(super) fn artist_count_for(&self, token: u32) -> usize {
        self.artist_token_counts.get(&token).copied().unwrap_or(0)
    }
}

#[derive(Clone, Copy)]
struct HeapNode {
    cost: f32,
    album: usize,
}

impl PartialEq for HeapNode {
    fn eq(&self, other: &Self) -> bool {
        self.album == other.album && self.cost.to_bits() == other.cost.to_bits()
    }
}

impl Eq for HeapNode {}

impl PartialOrd for HeapNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapNode {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap by cost, tie-broken by album index.
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.album.cmp(&self.album))
    }
}

/// Discover curved multi-genre stepping-stone tracks along an album-centroid
/// kNN geodesic (`A_0 -> A_1 -> ... -> A_L`) from `start_at`'s album to
/// `end_at`'s album, pulling tracks in O(k) via CSR `album_track_indices`.
#[allow(clippy::too_many_arguments)]
pub(super) fn album_spine_tracks(
    index: &SoundIndex,
    start_at: usize,
    end_at: usize,
    allow: &AlbumAllow,
    skip: &dyn Fn(&SoundTrack) -> bool,
    constraints: &LegConstraints,
    seen: &HashSet<usize>,
    budget: usize,
) -> Vec<usize> {
    if budget == 0 || index.album_count() < 4 {
        return Vec::new();
    }
    let tracks = index.tracks();
    let start_track = &tracks[start_at];
    let end_track = &tracks[end_at];
    let start_album = start_track.album_idx as usize;
    let end_album = end_track.album_idx as usize;
    if start_album == end_album
        || index.album_centroid_norm(start_album) <= 0.0
        || index.album_centroid_norm(end_album) <= 0.0
    {
        return Vec::new();
    }

    let mut valid_albums: Vec<usize> = (0..index.album_count())
        .filter(|&a| {
            (a == start_album || a == end_album || allow.allows_album(a as u32))
                && index.album(a as u32).analysed_count >= 1
                && index.album_centroid_norm(a) > 0.0
        })
        .collect();
    if valid_albums.len() < 4 {
        return Vec::new();
    }

    // For large libraries (> 512 albums), pre-filter in a single O(A) pass by
    // endpoint proximity so Dijkstra expands <= 512 corridor-relevant albums
    // instead of scanning all 10k centroids on every pop.
    if valid_albums.len() > SPINE_MAX_CANDIDATE_ALBUMS {
        let s_vec = index.album_centroid(start_album);
        let e_vec = index.album_centroid(end_album);
        let mut interior: Vec<(f32, f32, usize)> = valid_albums
            .iter()
            .copied()
            .filter(|&a| a != start_album && a != end_album)
            .map(|a| {
                let av = index.album_centroid(a);
                let ds = (1.0 - dot200(s_vec, av)).max(0.0);
                let de = (1.0 - dot200(e_vec, av)).max(0.0);
                (ds + de, ds.min(de), a)
            })
            .collect();
        let half = (SPINE_MAX_CANDIDATE_ALBUMS - 2) / 2;
        let mut kept: HashSet<usize> = HashSet::with_capacity(SPINE_MAX_CANDIDATE_ALBUMS);
        kept.insert(start_album);
        kept.insert(end_album);
        if interior.len() > half {
            interior.select_nth_unstable_by(half, |x, y| {
                x.0.total_cmp(&y.0).then_with(|| x.2.cmp(&y.2))
            });
        }
        for &(_, _, a) in interior.iter().take(half) {
            kept.insert(a);
        }
        let rem = SPINE_MAX_CANDIDATE_ALBUMS.saturating_sub(kept.len());
        let tail = if interior.len() > half {
            &mut interior[half..]
        } else {
            &mut interior[0..0]
        };
        if tail.len() > rem {
            tail.select_nth_unstable_by(rem, |x, y| {
                x.1.total_cmp(&y.1).then_with(|| x.2.cmp(&y.2))
            });
        }
        for &(_, _, a) in tail.iter().take(rem) {
            kept.insert(a);
        }
        valid_albums = kept.into_iter().collect();
        valid_albums.sort_unstable();
    }

    let mut best_cost: HashMap<usize, f32> = HashMap::with_capacity(SPINE_MAX_POPS * 4);
    let mut parent: HashMap<usize, usize> = HashMap::with_capacity(SPINE_MAX_POPS * 4);
    let mut heap: BinaryHeap<HeapNode> = BinaryHeap::new();
    let mut visited: HashSet<usize> = HashSet::with_capacity(SPINE_MAX_POPS);
    best_cost.insert(start_album, 0.0);
    heap.push(HeapNode {
        cost: 0.0,
        album: start_album,
    });

    let mut pops = 0usize;
    let mut reached = false;
    let mut top_nb: Vec<(f32, usize)> = Vec::with_capacity(SPINE_KNN + 1);

    while let Some(HeapNode { cost, album: u }) = heap.pop() {
        if u == end_album {
            reached = true;
            break;
        }
        if !visited.insert(u) {
            continue;
        }
        pops += 1;
        if pops > SPINE_MAX_POPS {
            break;
        }

        // Find the `SPINE_KNN` nearest valid album centroids to `u` (plus direct edge to `end_album`).
        top_nb.clear();
        let u_vec = index.album_centroid(u);
        for &v in &valid_albums {
            if v == u || visited.contains(&v) {
                continue;
            }
            let d = (1.0 - dot200(u_vec, index.album_centroid(v))).max(0.0);
            if v == end_album {
                let step = d.powf(2.2);
                let next_cost = cost + step;
                if best_cost.get(&v).is_none_or(|&prev| next_cost < prev) {
                    best_cost.insert(v, next_cost);
                    parent.insert(v, u);
                    heap.push(HeapNode {
                        cost: next_cost,
                        album: v,
                    });
                }
                continue;
            }
            if top_nb.len() < SPINE_KNN {
                top_nb.push((d, v));
                if top_nb.len() == SPINE_KNN {
                    top_nb.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                }
            } else if let Some(&(worst_d, _)) = top_nb.last()
                && d < worst_d
            {
                if let Some(slot) = top_nb.last_mut() {
                    *slot = (d, v);
                }
                top_nb.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            }
        }

        for &(d, v) in &top_nb {
            let next_cost = cost + d.powf(2.2);
            if best_cost.get(&v).is_none_or(|&prev| next_cost < prev) {
                best_cost.insert(v, next_cost);
                parent.insert(v, u);
                heap.push(HeapNode {
                    cost: next_cost,
                    album: v,
                });
            }
        }
    }

    if !reached {
        return Vec::new();
    }

    // Reconstruct interior spine albums `A_1 .. A_{L-1}`.
    let mut spine_albums: Vec<usize> = Vec::new();
    let mut cur = end_album;
    while let Some(&prev) = parent.get(&cur) {
        if prev == start_album {
            break;
        }
        spine_albums.push(prev);
        cur = prev;
    }
    spine_albums.reverse();
    if spine_albums.is_empty() {
        return Vec::new();
    }

    let v_s = index.vector(start_at);
    let v_e = index.vector(end_at);
    let mut picked: Vec<usize> = Vec::with_capacity(budget);
    for album_idx in spine_albums {
        if picked.len() >= budget {
            break;
        }
        let mut album_cands: Vec<(f32, usize)> = index
            .album_track_indices(album_idx as u32)
            .iter()
            .filter_map(|&pos_u32| {
                let at = pos_u32 as usize;
                if at == start_at
                    || at == end_at
                    || seen.contains(&at)
                    || constraints.blocked_indices.contains(&at)
                {
                    return None;
                }
                let track = &tracks[at];
                if !allow.allows_track_at(at, track.album_idx)
                    || skip(track)
                    || track.same_song(start_track)
                    || track.same_song(end_track)
                    || constraints.is_same_song_as_used(index, track)
                {
                    return None;
                }
                let v = index.vector(at);
                let d_s = (1.0 - dot200(v_s, v)).max(0.0);
                let d_e = (1.0 - dot200(v_e, v)).max(0.0);
                let skit = if (1..=75).contains(&track.duration_s) {
                    0.05
                } else {
                    0.0
                };
                Some((d_s + d_e + skit, at))
            })
            .collect();
        album_cands.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| tracks[a.1].track_id.cmp(&tracks[b.1].track_id))
        });
        for (_, at) in album_cands.into_iter().take(TRACKS_PER_SPINE_ALBUM) {
            if picked.len() >= budget {
                break;
            }
            picked.push(at);
        }
    }
    picked
}

/// Pre-rank the top `shortlist_k` geometric replacement candidates bridging
/// `prev_id` and `next_id` so callers can batch-fetch candidate LUFS in one DB
/// query before finalizing with [`reroll_hop_from_shortlist`].
#[must_use]
pub fn reroll_hop_shortlist(
    index: &SoundIndex,
    prev_id: &str,
    next_id: &str,
    allow: &AlbumAllow,
    skip: &dyn Fn(&SoundTrack) -> bool,
    banned_track_ids: &HashSet<String>,
    shortlist_k: usize,
) -> Vec<String> {
    if shortlist_k == 0 || allow.is_empty() {
        return Vec::new();
    }
    let Some(prev_at) = index.track_index(prev_id) else {
        return Vec::new();
    };
    let Some(next_at) = index.track_index(next_id) else {
        return Vec::new();
    };
    let tracks = index.tracks();
    let prev_track = &tracks[prev_at];
    let next_track = &tracks[next_at];
    let prev_tokens = index.track_artist_tokens(prev_at);
    let next_tokens = index.track_artist_tokens(next_at);
    let prev_vec = index.vector(prev_at);
    let next_vec = index.vector(next_at);

    let mut scored: Vec<(f32, usize)> = Vec::new();
    for (at, track) in tracks.iter().enumerate() {
        if at == prev_at
            || at == next_at
            || !allow.allows_track_at(at, track.album_idx)
            || banned_track_ids.contains(&*track.track_id)
            || skip(track)
            || track.same_song(prev_track)
            || track.same_song(next_track)
        {
            continue;
        }
        let v = index.vector(at);
        let d_prev = (1.0 - dot200(prev_vec, v)).max(0.0);
        let d_next = (1.0 - dot200(v, next_vec)).max(0.0);
        let diff_prev = track.recording.is_some() && prev_track.recording.is_some();
        let diff_next = track.recording.is_some() && next_track.recording.is_some();
        if (d_prev < SAME_SOUND && !diff_prev) || (d_next < SAME_SOUND && !diff_next) {
            continue;
        }
        let toks = index.track_artist_tokens(at);
        let mut pen = 0.0f32;
        if toks.iter().any(|t| prev_tokens.contains(t))
            || toks.iter().any(|t| next_tokens.contains(t))
        {
            pen += 0.085;
        }
        if track.album_idx == prev_track.album_idx || track.album_idx == next_track.album_idx {
            pen += 0.030;
        }
        if (1..=75).contains(&track.duration_s) {
            pen += 0.035;
        }
        let cost = (d_prev + pen * 0.5).powf(2.5) + (d_next + pen * 0.5).powf(2.5);
        scored.push((cost, at));
    }

    let cmp = |a: &(f32, usize), b: &(f32, usize)| {
        a.0.total_cmp(&b.0)
            .then_with(|| tracks[a.1].track_id.cmp(&tracks[b.1].track_id))
    };
    if scored.len() > shortlist_k {
        scored.select_nth_unstable_by(shortlist_k, cmp);
        scored.truncate(shortlist_k);
    }
    scored.sort_by(cmp);
    scored
        .into_iter()
        .map(|(_, at)| tracks[at].track_id.to_string())
        .collect()
}

/// Finalize a single-hop reroll over a pre-filtered `shortlist_ids` list once
/// their LUFS measurements have been batch-loaded into `lufs_by_track`.
#[must_use]
pub fn reroll_hop_from_shortlist(
    index: &SoundIndex,
    prev_id: &str,
    next_id: &str,
    shortlist_ids: &[String],
    lufs_by_track: &HashMap<String, f32>,
) -> Option<RerollHopHit> {
    if shortlist_ids.is_empty() {
        return None;
    }
    let prev_at = index.track_index(prev_id)?;
    let next_at = index.track_index(next_id)?;
    let tracks = index.tracks();
    let prev_track = &tracks[prev_at];
    let next_track = &tracks[next_at];
    let prev_tokens = index.track_artist_tokens(prev_at);
    let next_tokens = index.track_artist_tokens(next_at);
    let prev_vec = index.vector(prev_at);
    let next_vec = index.vector(next_at);
    let prev_lufs = lufs_by_track.get(prev_id).copied();
    let next_lufs = lufs_by_track.get(next_id).copied();

    let mut best: Option<(f32, f32, f32, usize)> = None;
    for cand_id in shortlist_ids {
        let Some(at) = index.track_index(cand_id) else {
            continue;
        };
        let track = &tracks[at];
        let v = index.vector(at);
        let d_prev = (1.0 - dot200(prev_vec, v)).max(0.0);
        let d_next = (1.0 - dot200(v, next_vec)).max(0.0);

        let toks = index.track_artist_tokens(at);
        let mut pen = 0.0f32;
        if toks.iter().any(|t| prev_tokens.contains(t))
            || toks.iter().any(|t| next_tokens.contains(t))
        {
            pen += 0.085;
        }
        if track.album_idx == prev_track.album_idx || track.album_idx == next_track.album_idx {
            pen += 0.030;
        }
        if (1..=75).contains(&track.duration_s) {
            pen += 0.035;
        }
        if let Some(&cand_lufs) = lufs_by_track.get(&*track.track_id) {
            if let Some(pl) = prev_lufs {
                pen += LUFS_STEP_WEIGHT * (cand_lufs - pl).abs().min(LUFS_DELTA_CAP);
            }
            if let Some(nl) = next_lufs {
                pen += LUFS_STEP_WEIGHT * (cand_lufs - nl).abs().min(LUFS_DELTA_CAP);
            }
        }

        let cost = (d_prev + pen * 0.5).powf(2.5) + (d_next + pen * 0.5).powf(2.5);
        let better = best.is_none_or(|(best_cost, _, _, best_at)| {
            cost < best_cost || (cost == best_cost && track.track_id < tracks[best_at].track_id)
        });
        if better {
            best = Some((cost, d_prev, d_next, at));
        }
    }

    let (_, d_prev, d_next, at) = best?;
    Some(RerollHopHit {
        step: JourneyStep {
            track_id: tracks[at].track_id.to_string(),
            hop_distance: Some(d_prev),
            smoothness_pct: Some(smoothness_pct(d_prev)),
        },
        next_hop_distance: d_next,
        next_smoothness_pct: smoothness_pct(d_next),
    })
}

/// Solve the best single replacement bridge track between `prev_id` and `next_id`,
/// excluding `banned_track_ids`, `skip`, and `same_song` / near-copy matches.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn reroll_hop(
    index: &SoundIndex,
    prev_id: &str,
    next_id: &str,
    allow: &AlbumAllow,
    skip: &dyn Fn(&SoundTrack) -> bool,
    banned_track_ids: &HashSet<String>,
    lufs_by_track: &HashMap<String, f32>,
) -> Option<RerollHopHit> {
    let prev_at = index.track_index(prev_id)?;
    let next_at = index.track_index(next_id)?;
    if allow.is_empty() {
        return None;
    }
    let tracks = index.tracks();
    let prev_track = &tracks[prev_at];
    let next_track = &tracks[next_at];
    let prev_tokens = index.track_artist_tokens(prev_at);
    let next_tokens = index.track_artist_tokens(next_at);
    let prev_vec = index.vector(prev_at);
    let next_vec = index.vector(next_at);
    let prev_lufs = lufs_by_track.get(prev_id).copied();
    let next_lufs = lufs_by_track.get(next_id).copied();

    let mut best: Option<(f32, f32, f32, usize)> = None;
    for (at, track) in tracks.iter().enumerate() {
        if at == prev_at
            || at == next_at
            || !allow.allows_track_at(at, track.album_idx)
            || banned_track_ids.contains(&*track.track_id)
            || skip(track)
            || track.same_song(prev_track)
            || track.same_song(next_track)
        {
            continue;
        }
        let v = index.vector(at);
        let d_prev = (1.0 - dot200(prev_vec, v)).max(0.0);
        let d_next = (1.0 - dot200(v, next_vec)).max(0.0);

        let diff_prev = track.recording.is_some() && prev_track.recording.is_some();
        let diff_next = track.recording.is_some() && next_track.recording.is_some();
        if (d_prev < SAME_SOUND && !diff_prev) || (d_next < SAME_SOUND && !diff_next) {
            continue;
        }

        let toks = index.track_artist_tokens(at);
        let mut pen = 0.0f32;
        if toks.iter().any(|t| prev_tokens.contains(t))
            || toks.iter().any(|t| next_tokens.contains(t))
        {
            pen += 0.085;
        }
        if track.album_idx == prev_track.album_idx || track.album_idx == next_track.album_idx {
            pen += 0.030;
        }
        if (1..=75).contains(&track.duration_s) {
            pen += 0.035;
        }
        if let Some(&cand_lufs) = lufs_by_track.get(&*track.track_id) {
            if let Some(pl) = prev_lufs {
                pen += LUFS_STEP_WEIGHT * (cand_lufs - pl).abs().min(LUFS_DELTA_CAP);
            }
            if let Some(nl) = next_lufs {
                pen += LUFS_STEP_WEIGHT * (cand_lufs - nl).abs().min(LUFS_DELTA_CAP);
            }
        }

        let cost = (d_prev + pen * 0.5).powf(2.5) + (d_next + pen * 0.5).powf(2.5);
        let better = best.is_none_or(|(best_cost, _, _, best_at)| {
            cost < best_cost || (cost == best_cost && track.track_id < tracks[best_at].track_id)
        });
        if better {
            best = Some((cost, d_prev, d_next, at));
        }
    }

    let (_, d_prev, d_next, at) = best?;
    Some(RerollHopHit {
        step: JourneyStep {
            track_id: tracks[at].track_id.to_string(),
            hop_distance: Some(d_prev),
            smoothness_pct: Some(smoothness_pct(d_prev)),
        },
        next_hop_distance: d_next,
        next_smoothness_pct: smoothness_pct(d_next),
    })
}
