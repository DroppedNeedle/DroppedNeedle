//! Immutable in-memory [`SoundIndex`] snapshot over analysed library tracks
//! and incrementally maintained album centroids.
//!
//! Per-caller visibility is enforced via [`AlbumAllow`] BEFORE computing dot
//! products, kept strictly separate from session `skip` exclusion so small
//! `Keep::Mine` libraries are never starved and `same_song` dedup stays intact.

use std::collections::{HashMap, HashSet};

use super::models::{
    ALBUM_CUT_OFF, CUT_OFF, Closeness, EMBEDDING, Neighbour, PER_ARTIST, SAME_SOUND,
    SimilarAlbumHit, SoundAlbum, SoundArtist, SoundTrack, TAG_COUNT, TagCount, TaggedTrackHit,
};
use super::path::{self, JourneyPath};
use super::scope::AlbumAllow;
use super::tags::{self, CuratedSoundTag};

#[path = "index_build.rs"]
mod build;

/// Number of curated sound tags in [`CuratedSoundTag::ALL`].
const CURATED_TAG_COUNT: usize = CuratedSoundTag::ALL.len();

/// Deterministic ordering key for choosing an album's first analysed track.
#[inline]
fn sample_sort_key(track: &SoundTrack) -> (u16, u16, &str) {
    (
        if track.disc_number == 0 {
            1
        } else {
            track.disc_number
        },
        if track.track_number == 0 {
            u16::MAX
        } else {
            track.track_number
        },
        track.track_id.as_str(),
    )
}

/// Every analysed track's sound at one version, normalised in contiguous arrays,
/// with interned artists/albums and incrementally maintained album centroids.
///
/// Pure immutable data snapshot (no locks or interior mutability): the shared
/// 2D Sound Map is cached alongside the active snapshot inside
/// [`super::SoundSearch`]'s loaded entry and automatically invalidated on every
/// reload, incremental append, or idle eviction.
#[derive(Clone)]
pub struct SoundIndex {
    analysis_version: i64,
    vectors: Vec<f32>,
    raw_tags: Vec<u8>,
    tracks: Vec<SoundTrack>,
    at: HashMap<String, usize>,
    artists: Vec<SoundArtist>,
    artist_at: HashMap<String, u32>,
    artist_token_at: HashMap<String, u32>,
    /// Interned per-track artist token overrides (tracks whose parsed credit
    /// tokens differ from `artists[track.artist_idx].token_ids`).
    collab_token_sets: Vec<Vec<u32>>,
    collab_set_at: HashMap<Vec<u32>, u32>,
    /// Sparse map from dense track index (`pos as u32`) to `collab_token_sets`.
    track_collab_tokens: HashMap<u32, u32>,
    albums: Vec<SoundAlbum>,
    album_at: HashMap<String, u32>,
    /// Unit centroid vector per album (`A * EMBEDDING`).
    album_centroids: Vec<f32>,
    /// Norm of the un-normalized sum vector per album (`A`), enabling O(200)
    /// incremental updates without a second `A * EMBEDDING` sum buffer.
    album_centroid_norms: Vec<f32>,
    /// Running per-tag byte sums per album (`A * TAG_COUNT`).
    album_tag_sums: Vec<u32>,
    /// Rounded mean tag scores per album (`A * TAG_COUNT`).
    album_mean_tags: Vec<u8>,
    /// Running per-curated-tag track hit counts per album (`A * 14`).
    album_tag_hits: Vec<[u16; CURATED_TAG_COUNT]>,
    /// Cached `CuratedSoundTag` bitmask per album (`A`), computed by hit share.
    album_curated_masks: Vec<u16>,
}

impl std::fmt::Debug for SoundIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoundIndex")
            .field("analysis_version", &self.analysis_version)
            .field("tracks", &self.tracks.len())
            .field("albums", &self.albums.len())
            .field("artists", &self.artists.len())
            .finish()
    }
}

impl SoundIndex {
    /// The analysis version this index was read at.
    #[must_use]
    pub fn analysis_version(&self) -> i64 {
        self.analysis_version
    }

    /// How many analysed tracks it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Whether it holds no track.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// All analysed tracks in index order.
    #[must_use]
    pub fn tracks(&self) -> &[SoundTrack] {
        &self.tracks
    }

    /// One analysed track, when it is in the index.
    #[must_use]
    pub fn track(&self, track_id: &str) -> Option<&SoundTrack> {
        self.at.get(track_id).map(|at| &self.tracks[*at])
    }

    /// Dense track index for `track_id`.
    #[must_use]
    pub(crate) fn track_index(&self, track_id: &str) -> Option<usize> {
        self.at.get(track_id).copied()
    }

    /// All interned artists.
    #[must_use]
    pub fn artists(&self) -> &[SoundArtist] {
        &self.artists
    }

    /// Interned artist entry for `artist_idx`.
    #[must_use]
    pub fn artist(&self, artist_idx: u32) -> &SoundArtist {
        &self.artists[artist_idx as usize]
    }

    /// Interned normalized artist token ids for dense track index `pos`.
    ///
    /// Returns the sparse per-track collab token override when present, falling
    /// back to the track's canonical artist token list.
    #[inline]
    #[must_use]
    pub(crate) fn track_artist_tokens(&self, pos: usize) -> &[u32] {
        if let Some(&set_id) = self.track_collab_tokens.get(&(pos as u32)) {
            &self.collab_token_sets[set_id as usize]
        } else {
            &self.artists[self.tracks[pos].artist_idx as usize].token_ids
        }
    }

    #[cfg(test)]
    pub(in crate::sound) fn storage_capacities(&self) -> (usize, usize, usize) {
        (
            self.vectors.capacity(),
            self.raw_tags.capacity(),
            self.tracks.capacity(),
        )
    }

    /// Lowercased MusicBrainz id of `track`'s interned track artist, when known.
    #[inline]
    #[must_use]
    pub fn track_artist_mbid(&self, track: &SoundTrack) -> Option<&str> {
        self.artists
            .get(track.artist_idx as usize)
            .and_then(|artist| artist.mbid.as_deref())
    }

    /// Interned artist key for `track` (used for per-artist spread rules).
    #[must_use]
    pub fn artist_key_of(&self, track: &SoundTrack) -> &str {
        &self.artists[track.artist_idx as usize].key
    }

    /// O(1) first analysed track id for `album_idx` by `(disc, track, id)`.
    #[inline]
    #[must_use]
    pub fn album_sample_track_id(&self, album_idx: u32) -> Option<&str> {
        let pos = self.albums.get(album_idx as usize)?.sample_track_pos? as usize;
        self.tracks.get(pos).map(|t| t.track_id.as_str())
    }

    /// Ordered hit-share curated tags for `album_idx` matching `album_curated_mask`.
    #[must_use]
    pub fn album_curated_tags(&self, album_idx: usize) -> Vec<CuratedSoundTag> {
        let mask = self.album_curated_masks[album_idx];
        if mask == 0 {
            return Vec::new();
        }
        let hits = &self.album_tag_hits[album_idx];
        let mean = self.album_mean_tags(album_idx);
        let mut out: Vec<(u16, f32, CuratedSoundTag)> = CuratedSoundTag::ALL
            .into_iter()
            .filter(|tag| mask & tag.bit() != 0)
            .map(|tag| {
                (
                    hits[usize::from(tag.bit_index())],
                    tags::curated_lift(tag, mean),
                    tag,
                )
            })
            .collect();
        out.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        out.into_iter().map(|(_, _, tag)| tag).collect()
    }

    /// Number of interned albums.
    #[must_use]
    pub fn album_count(&self) -> usize {
        self.albums.len()
    }

    /// Interned album index for local `album_id`.
    #[must_use]
    pub fn album_index(&self, album_id: &str) -> Option<u32> {
        self.album_at.get(album_id).copied()
    }

    /// Interned album entry for `album_idx`.
    #[must_use]
    pub fn album(&self, album_idx: u32) -> &SoundAlbum {
        &self.albums[album_idx as usize]
    }

    /// All interned albums.
    #[must_use]
    pub fn albums(&self) -> &[SoundAlbum] {
        &self.albums
    }

    /// Normalised 200-dim embedding vector for track `at`.
    #[inline]
    pub(crate) fn vector(&self, at: usize) -> &[f32] {
        &self.vectors[at * EMBEDDING..(at + 1) * EMBEDDING]
    }

    /// Normalised 200-dim embedding vector for dense track index `pos`, when in bounds.
    #[inline]
    #[must_use]
    pub fn vector_at(&self, pos: usize) -> Option<&[f32]> {
        let start = pos.checked_mul(EMBEDDING)?;
        let end = start.checked_add(EMBEDDING)?;
        self.vectors.get(start..end)
    }

    /// Normalised 200-dim embedding vector for `track_id`, when analysed.
    #[must_use]
    pub fn track_vector(&self, track_id: &str) -> Option<&[f32]> {
        self.at.get(track_id).map(|&at| self.vector(at))
    }

    /// Raw 50-byte tag score slice for track `at`.
    #[inline]
    pub(crate) fn raw_tags_of(&self, at: usize) -> &[u8; TAG_COUNT] {
        let start = at * TAG_COUNT;
        self.raw_tags[start..start + TAG_COUNT]
            .try_into()
            .unwrap_or(&[0u8; TAG_COUNT])
    }

    /// Raw 50-byte tag score slice for `track_id`, when analysed.
    #[must_use]
    pub fn track_raw_tags(&self, track_id: &str) -> Option<&[u8; TAG_COUNT]> {
        self.at.get(track_id).map(|&at| self.raw_tags_of(at))
    }

    /// Normalised 200-dim centroid vector for album `album_idx`.
    #[inline]
    pub(crate) fn album_centroid(&self, album_idx: usize) -> &[f32] {
        &self.album_centroids[album_idx * EMBEDDING..(album_idx + 1) * EMBEDDING]
    }

    /// Running norm of album `album_idx`'s centroid (`> 0.0` iff valid).
    #[inline]
    pub(crate) fn album_centroid_norm(&self, album_idx: usize) -> f32 {
        self.album_centroid_norms[album_idx]
    }

    /// Mean 50-byte raw tag scores for album `album_idx`.
    #[inline]
    pub(crate) fn album_mean_tags(&self, album_idx: usize) -> &[u8; TAG_COUNT] {
        let start = album_idx * TAG_COUNT;
        self.album_mean_tags[start..start + TAG_COUNT]
            .try_into()
            .unwrap_or(&[0u8; TAG_COUNT])
    }

    /// Cached 14-bit curated tag bitmask for album `album_idx`.
    #[inline]
    #[must_use]
    pub fn album_curated_mask(&self, album_idx: usize) -> u16 {
        self.album_curated_masks[album_idx]
    }

    /// Cosine distance between two tracks by dense index.
    #[inline]
    pub(crate) fn between_indices(&self, a: usize, b: usize) -> f32 {
        let dot: f32 = self
            .vector(a)
            .iter()
            .zip(self.vector(b))
            .map(|(x, y)| x * y)
            .sum();
        (1.0 - dot).max(0.0)
    }

    /// Cosine distance between two analysed tracks.
    #[must_use]
    pub fn distance(&self, a: &str, b: &str) -> Option<f32> {
        Some(self.between_indices(*self.at.get(a)?, *self.at.get(b)?))
    }

    /// Cosine distance between two analysed tracks.
    #[must_use]
    pub fn distance_between(&self, a: &str, b: &str) -> Option<f32> {
        self.distance(a, b)
    }

    /// The tags among both tracks' strongest, in `a`'s order.
    #[must_use]
    pub fn shared_tags(&self, a: &str, b: &str) -> Vec<&'static str> {
        match (self.track(a), self.track(b)) {
            (Some(a), Some(b)) => a.shared_tags(b),
            _ => Vec::new(),
        }
    }

    /// Up to `n` tracks that sound like `seed` across all albums.
    #[must_use]
    pub fn similar(
        &self,
        seed: &str,
        n: usize,
        skip: &dyn Fn(&SoundTrack) -> bool,
    ) -> Option<Vec<Neighbour>> {
        self.similar_in(seed, &AlbumAllow::Everything, n, skip)
    }

    /// Up to `n` tracks within `allow` that sound like `seed`, nearest first.
    /// `allow` is checked BEFORE dot products so small `Keep::Mine` libraries
    /// never starve behind closer disallowed tracks; session `skip` still keeps
    /// near-copies out of `listed()`.
    #[must_use]
    pub fn similar_in(
        &self,
        seed: &str,
        allow: &AlbumAllow,
        n: usize,
        skip: &dyn Fn(&SoundTrack) -> bool,
    ) -> Option<Vec<Neighbour>> {
        let seed_at = *self.at.get(seed)?;
        if allow.is_empty() || n == 0 {
            return Some(Vec::new());
        }
        let nearest = (0..self.tracks.len())
            .filter(|&at| at != seed_at && allow.allows(self.tracks[at].album_idx))
            .map(|at| (self.between_indices(seed_at, at), at))
            .collect();
        Some(self.listed(nearest, Some(seed_at), n, skip))
    }

    /// Up to `n` tracks that sound like the weighted mean of `members` across all albums.
    #[must_use]
    pub fn near(
        &self,
        members: &[(String, f64)],
        n: usize,
        skip: &dyn Fn(&SoundTrack) -> bool,
    ) -> Option<Vec<Neighbour>> {
        self.near_in(members, &AlbumAllow::Everything, n, skip)
    }

    /// Up to `n` tracks within `allow` that sound like the weighted mean of `members`.
    #[must_use]
    pub fn near_in(
        &self,
        members: &[(String, f64)],
        allow: &AlbumAllow,
        n: usize,
        skip: &dyn Fn(&SoundTrack) -> bool,
    ) -> Option<Vec<Neighbour>> {
        let mut centre = vec![0.0f64; EMBEDDING];
        let mut counted = false;
        for (track_id, weight) in members {
            let Some(at) = self.at.get(track_id) else {
                continue;
            };
            if !weight.is_normal() || *weight < 0.0 {
                continue;
            }
            counted = true;
            for (sum, value) in centre.iter_mut().zip(self.vector(*at)) {
                *sum += weight * f64::from(*value);
            }
        }
        let norm = centre.iter().map(|value| value * value).sum::<f64>().sqrt();
        if !counted || !norm.is_normal() {
            return None;
        }
        if allow.is_empty() || n == 0 {
            return Some(Vec::new());
        }
        let centre: Vec<f32> = centre.iter().map(|value| (value / norm) as f32).collect();
        let nearest = (0..self.tracks.len())
            .filter(|&at| allow.allows(self.tracks[at].album_idx))
            .map(|at| {
                let dot: f32 = centre.iter().zip(self.vector(at)).map(|(x, y)| x * y).sum();
                ((1.0 - dot).max(0.0), at)
            })
            .collect();
        Some(self.listed(nearest, None, n, skip))
    }

    /// The tracks of `nearest` (already filtered by `AlbumAllow`) kept by
    /// `same_song`, near-copy, `skip`, and per-artist spread rules.
    fn listed(
        &self,
        mut nearest: Vec<(f32, usize)>,
        seed: Option<usize>,
        n: usize,
        skip: &dyn Fn(&SoundTrack) -> bool,
    ) -> Vec<Neighbour> {
        let seed_track = seed.map(|at| &self.tracks[at]);
        // Evaluate `skip` only on tracks within `CUT_OFF` so session skips
        // keep their near copies out without inflating `ask` over the whole library.
        let mut skipped_within = HashSet::new();
        for &(distance, at) in &nearest {
            if distance <= CUT_OFF && skip(&self.tracks[at]) {
                skipped_within.insert(at);
            }
        }
        let ask = n + (3 * n).max(20) + 1 + skipped_within.len();
        let by_distance = |a: &(f32, usize), b: &(f32, usize)| {
            a.0.total_cmp(&b.0)
                .then_with(|| self.tracks[a.1].track_id.cmp(&self.tracks[b.1].track_id))
        };
        if nearest.len() > ask {
            nearest.select_nth_unstable_by(ask, by_distance);
            nearest.truncate(ask);
        }
        nearest.sort_by(by_distance);
        let mut kept: Vec<usize> = Vec::new();
        let mut per_artist: HashMap<u32, usize> = HashMap::new();
        let mut found = Vec::new();
        for (distance, at) in nearest {
            if found.len() >= n || distance > CUT_OFF {
                break;
            }
            let track = &self.tracks[at];
            if seed_track.is_some_and(|seed| track.same_song(seed))
                || kept
                    .iter()
                    .any(|other| track.same_song(&self.tracks[*other]))
            {
                continue;
            }
            if let Some(previous) = kept.last().copied().or(seed) {
                let other = &self.tracks[previous];
                let different_pieces = track.recording.is_some() && other.recording.is_some();
                if self.between_indices(at, previous) < SAME_SOUND && !different_pieces {
                    continue;
                }
            }
            if skipped_within.contains(&at) {
                // Kept, not listed: its copies stay out.
                kept.push(at);
                continue;
            }
            let count = per_artist.entry(track.artist_idx).or_default();
            if *count >= PER_ARTIST {
                continue;
            }
            *count += 1;
            kept.push(at);
            found.push(Neighbour {
                track_id: track.track_id.clone(),
                distance,
                closeness: Closeness::of(distance),
                shared_tags: seed_track.map_or_else(Vec::new, |seed| seed.shared_tags(track)),
            });
        }
        found
    }

    /// Hybrid A-to-B Sonic Journey from `start` to `end` of up to `count`
    /// tracks, pre-filtered by `allow` and `skip`.
    #[must_use]
    pub fn journey(
        &self,
        start: &str,
        end: &str,
        allow: &AlbumAllow,
        count: usize,
        skip: &dyn Fn(&SoundTrack) -> bool,
    ) -> Option<JourneyPath> {
        path::journey(self, start, end, allow, count, skip)
    }

    /// Track-id path delegating to [`Self::journey`] across all albums.
    #[must_use]
    pub fn path(
        &self,
        start: &str,
        end: &str,
        count: usize,
        skip: &dyn Fn(&SoundTrack) -> bool,
    ) -> Option<Vec<String>> {
        self.path_in(start, end, &AlbumAllow::Everything, count, skip)
    }

    /// Track-id path delegating to [`Self::journey`] within `allow`.
    #[must_use]
    pub fn path_in(
        &self,
        start: &str,
        end: &str,
        allow: &AlbumAllow,
        count: usize,
        skip: &dyn Fn(&SoundTrack) -> bool,
    ) -> Option<Vec<String>> {
        Some(
            self.journey(start, end, allow, count, skip)?
                .steps
                .into_iter()
                .map(|step| step.track_id)
                .collect(),
        )
    }

    /// Albums most similar by ear to `album_id` within `allow`: linear scan
    /// over `album_centroids` (`< 0.5 ms @ 10k albums`), deduplicating editions
    /// on the same `release_group_mbid`, excluding VA compilations, capping at
    /// `<= 1` same-artist album and `<= 2` per other artist, and strongly
    /// preferring multi-track albums (`analysed_count >= 2`) over 1-track singles.
    #[must_use]
    pub fn similar_albums(
        &self,
        album_id: &str,
        allow: &AlbumAllow,
        limit: usize,
    ) -> Option<Vec<SimilarAlbumHit>> {
        let seed_idx = *self.album_at.get(album_id)? as usize;
        if self.album_centroid_norms[seed_idx] <= 0.0 {
            return None;
        }
        if limit == 0 || allow.is_empty() {
            return Some(Vec::new());
        }
        let seed = &self.albums[seed_idx];
        let seed_vec = self.album_centroid(seed_idx);
        let mut multi_track: Vec<(f32, usize)> = Vec::new();
        let mut singles: Vec<(f32, usize)> = Vec::new();
        for (idx, album) in self.albums.iter().enumerate() {
            if idx == seed_idx || !allow.allows(idx as u32) {
                continue;
            }
            if album.is_various_artists || self.album_centroid_norms[idx] <= 0.0 {
                continue;
            }
            let is_multi = album.analysed_count >= 2;
            let is_single = album.analysed_count == 1 && album.total_tracks <= 1;
            if !is_multi && !is_single {
                continue;
            }
            if seed.release_group_mbid.is_some()
                && album.release_group_mbid == seed.release_group_mbid
            {
                continue;
            }
            let dot: f32 = seed_vec
                .iter()
                .zip(self.album_centroid(idx))
                .map(|(x, y)| x * y)
                .sum();
            let dist = (1.0 - dot).max(0.0);
            if dist <= ALBUM_CUT_OFF {
                if is_multi {
                    multi_track.push((dist, idx));
                } else {
                    singles.push((dist, idx));
                }
            }
        }
        let cmp = |a: &(f32, usize), b: &(f32, usize)| {
            a.0.total_cmp(&b.0)
                .then_with(|| self.albums[a.1].id.cmp(&self.albums[b.1].id))
        };
        multi_track.sort_by(cmp);
        singles.sort_by(cmp);

        let mut seen_groups: HashSet<&str> = HashSet::new();
        let mut per_artist: HashMap<u32, usize> = HashMap::new();
        let mut hits = Vec::with_capacity(limit.min(multi_track.len() + singles.len()));
        for (distance, idx) in multi_track.into_iter().chain(singles) {
            if hits.len() >= limit {
                break;
            }
            let album = &self.albums[idx];
            let artist_cap = if album.artist_idx == seed.artist_idx {
                1
            } else {
                2
            };
            if per_artist.get(&album.artist_idx).copied().unwrap_or(0) >= artist_cap {
                continue;
            }
            if let Some(group) = album.release_group_mbid.as_deref()
                && !seen_groups.insert(group)
            {
                continue;
            }
            *per_artist.entry(album.artist_idx).or_default() += 1;
            hits.push(SimilarAlbumHit {
                album_id: album.id.clone(),
                title: album.title.clone(),
                artist_name: self.artists[album.artist_idx as usize].name.clone(),
                release_group_mbid: album.release_group_mbid.clone(),
                art_missing: album.art_missing,
                analysed_count: album.analysed_count,
                total_tracks: album.total_tracks,
                distance,
                closeness: Closeness::of(distance),
                top_tags: self.album_curated_tags(idx),
            });
        }
        Some(hits)
    }

    /// Multi-tag bitmask intersection + co-occurrence counts for all 14
    /// [`CuratedSoundTag`]s (`< 0.15 ms @ 100k tracks`).
    #[must_use]
    pub fn tag_counts(
        &self,
        selected: &[CuratedSoundTag],
        allow: &AlbumAllow,
    ) -> (u32, Vec<TagCount>) {
        if allow.is_empty() {
            return (
                0,
                CuratedSoundTag::ALL
                    .into_iter()
                    .map(|tag| TagCount { tag, count: 0 })
                    .collect(),
            );
        }
        let selected_mask = selected.iter().fold(0u16, |m, tag| m | tag.bit());
        let mut counts = [0u32; 14];
        let mut matching = 0u32;
        for track in &self.tracks {
            if !allow.allows(track.album_idx) {
                continue;
            }
            if (track.curated_mask & selected_mask) != selected_mask {
                continue;
            }
            matching += 1;
            let mut bits = track.curated_mask;
            while bits != 0 {
                let idx = bits.trailing_zeros() as usize;
                if idx < counts.len() {
                    counts[idx] += 1;
                }
                bits &= bits - 1;
            }
        }
        let tags = CuratedSoundTag::ALL
            .into_iter()
            .map(|tag| TagCount {
                tag,
                count: counts[usize::from(tag.bit_index())],
            })
            .collect();
        (matching, tags)
    }

    /// Multi-tag track query ranked by geometric mean of prior-calibrated lifts,
    /// spread across artists (`PER_ARTIST`) and filtered by `allow` & `skip_rested`.
    #[must_use]
    pub fn track_tags_query(
        &self,
        selected: &[CuratedSoundTag],
        allow: &AlbumAllow,
        skip_rested: &HashSet<String>,
        limit: usize,
    ) -> Vec<TaggedTrackHit> {
        if selected.is_empty() || limit == 0 || allow.is_empty() {
            return Vec::new();
        }
        let selected_mask = selected.iter().fold(0u16, |m, tag| m | tag.bit());
        let inv_k = 1.0 / selected.len() as f32;
        let mut scored: Vec<(f32, usize)> = Vec::new();
        for (at, track) in self.tracks.iter().enumerate() {
            if !allow.allows(track.album_idx)
                || (track.curated_mask & selected_mask) != selected_mask
                || skip_rested.contains(&track.track_id)
            {
                continue;
            }
            let raw = self.raw_tags_of(at);
            let prod = selected
                .iter()
                .map(|&tag| tags::curated_lift(tag, raw).max(1e-3))
                .product::<f32>();
            scored.push((prod.powf(inv_k), at));
        }
        let cmp = |a: &(f32, usize), b: &(f32, usize)| {
            b.0.total_cmp(&a.0)
                .then_with(|| self.tracks[a.1].track_id.cmp(&self.tracks[b.1].track_id))
        };
        // Pre-cap each artist to at most `PER_ARTIST * 2` best tracks in O(N)
        // before `select_nth_unstable_by` so one prolific artist can never
        // starve the top window.
        let ask = (limit * (PER_ARTIST * 2)).max(64);
        let mut candidates = if scored.len() > ask {
            let cap_per_artist = PER_ARTIST * 2;
            let mut per: HashMap<u32, Vec<(f32, usize)>> = HashMap::new();
            for item in scored {
                let bucket = per.entry(self.tracks[item.1].artist_idx).or_default();
                if bucket.len() < cap_per_artist {
                    bucket.push(item);
                } else if let Some((worst_i, worst)) =
                    bucket.iter().enumerate().max_by(|(_, a), (_, b)| cmp(a, b))
                    && cmp(&item, worst) == std::cmp::Ordering::Less
                {
                    bucket[worst_i] = item;
                }
            }
            let mut reduced: Vec<(f32, usize)> = per.into_values().flatten().collect();
            if reduced.len() > ask {
                reduced.select_nth_unstable_by(ask, cmp);
                reduced.truncate(ask);
            }
            reduced.sort_by(cmp);
            reduced
        } else {
            scored.sort_by(cmp);
            scored
        };

        let mut kept: Vec<usize> = Vec::new();
        let mut per_artist: HashMap<u32, usize> = HashMap::new();
        let mut out = Vec::with_capacity(limit.min(candidates.len()));
        for (score, at) in candidates.drain(..) {
            if out.len() >= limit {
                break;
            }
            let track = &self.tracks[at];
            if kept
                .iter()
                .any(|&other| track.same_song(&self.tracks[other]))
            {
                continue;
            }
            let count = per_artist.entry(track.artist_idx).or_default();
            if *count >= PER_ARTIST {
                continue;
            }
            *count += 1;
            kept.push(at);
            let curated_tags = tags::curated_for_raw(self.raw_tags_of(at))
                .into_iter()
                .map(|(tag, _)| tag)
                .collect();
            out.push(TaggedTrackHit {
                track_id: track.track_id.clone(),
                score,
                curated_tags,
            });
        }
        out
    }

    /// Collect up to `limit` analysed track ids belonging to `album_indices`,
    /// ordered deterministically by `(album.id, disc_number, track_number, track_id)`.
    pub(crate) fn tracks_in_albums(
        &self,
        album_indices: &HashSet<u32>,
        limit: usize,
    ) -> Vec<String> {
        let mut by_album: HashMap<u32, Vec<usize>> = HashMap::new();
        for (at, track) in self.tracks.iter().enumerate() {
            if album_indices.contains(&track.album_idx) {
                by_album.entry(track.album_idx).or_default().push(at);
            }
        }
        let mut ordered_albums: Vec<u32> = by_album.keys().copied().collect();
        ordered_albums.sort_by(|a, b| {
            self.albums[*a as usize]
                .id
                .cmp(&self.albums[*b as usize].id)
        });
        for list in by_album.values_mut() {
            list.sort_by(|&a, &b| {
                let ta = &self.tracks[a];
                let tb = &self.tracks[b];
                let da = if ta.disc_number == 0 {
                    1
                } else {
                    ta.disc_number
                };
                let db = if tb.disc_number == 0 {
                    1
                } else {
                    tb.disc_number
                };
                da.cmp(&db)
                    .then_with(|| ta.track_number.cmp(&tb.track_number))
                    .then_with(|| ta.track_id.cmp(&tb.track_id))
            });
        }
        // Round-robin across lassoed albums so large selections sample broadly.
        let mut out = Vec::with_capacity(limit);
        let mut round = 0usize;
        while out.len() < limit {
            let mut added = false;
            for &album_idx in &ordered_albums {
                if let Some(list) = by_album.get(&album_idx)
                    && let Some(&at) = list.get(round)
                {
                    out.push(self.tracks[at].track_id.clone());
                    added = true;
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            if !added {
                break;
            }
            round += 1;
        }
        out
    }
}
