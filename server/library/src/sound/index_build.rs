//! Streaming row ingestion, artist/album interning, incremental album
//! centroids, hit-share curated masks, and O(1) sample-track tracking for
//! [`SoundIndex`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_kernel::text::normalize_mbid;

use super::{CURATED_TAG_COUNT, SoundIndex, sample_sort_key};
use crate::matching::strings::split_featuring_boundary;
use crate::scan::naming::artist_name_key;
use crate::sound::models::{
    EMBEDDING, RecordingKey, SoundAlbum, SoundArtist, SoundTrack, TAG_COUNT, TOP_TAGS,
    decode_unit_into, title_key_hash,
};
use crate::sound::sql;
use crate::sound::tags::{self, CuratedSoundTag, TagStats};
use crate::sound::vectors::{CslsStats, CsrIndex, SlabbedVectors};

/// The indexes of the [`TOP_TAGS`] highest scores, highest first.
fn top_tags(scores: &[u8]) -> [u8; TOP_TAGS] {
    let mut order: [u8; TAG_COUNT] = std::array::from_fn(|idx| idx as u8);
    order.sort_by_key(|tag| (std::cmp::Reverse(scores[usize::from(*tag)]), *tag));
    std::array::from_fn(|idx| order[idx])
}

fn clamp_duration_s(duration: Option<f64>) -> u16 {
    match duration {
        Some(secs) if secs.is_finite() && secs > 0.0 => {
            secs.round().clamp(1.0, f64::from(u16::MAX)) as u16
        }
        _ => 0,
    }
}

fn clamp_pos_u16(value: i64) -> u16 {
    if value <= 0 {
        0
    } else {
        u16::try_from(value).unwrap_or(u16::MAX)
    }
}

/// If `trimmed` begins with a featuring marker (enclosed in `(...)`/`[...]` or
/// a bare `feat.`/`ft.`/`featuring` prefix), return `(guest, remainder)`.
fn split_leading_featuring(trimmed: &str) -> Option<(&str, &str)> {
    let (inner, remainder, bracketed) = if let Some(rest) = trimmed.strip_prefix('(') {
        if let Some(close) = rest.find(')') {
            (rest[..close].trim(), rest[close + 1..].trim(), true)
        } else {
            (rest.trim(), "", true)
        }
    } else if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(close) = rest.find(']') {
            (rest[..close].trim(), rest[close + 1..].trim(), true)
        } else {
            (rest.trim(), "", true)
        }
    } else {
        (trimmed, "", false)
    };
    let markers: &[&str] = if bracketed {
        &[
            "featuring:",
            "featuring",
            "feat.",
            "feat:",
            "feat",
            "ft.",
            "ft:",
            "ft",
        ]
    } else {
        &["featuring:", "featuring", "feat.", "feat:", "ft.", "ft:"]
    };
    for marker in markers {
        if inner.len() > marker.len()
            && inner
                .get(..marker.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(marker))
        {
            let tail = &inner[marker.len()..];
            if tail.chars().next().is_some_and(char::is_whitespace) {
                let guest = tail.trim();
                if !guest.is_empty() {
                    return Some((guest, remainder));
                }
            }
        }
    }
    None
}

/// Split an artist credit string on featuring markers (`feat.`, `ft.`,
/// `featuring`), consecutive bracketed featuring tags, and `;` - never `&`, so
/// bands like `"Simon & Garfunkel"` stay whole - and fold each piece with
/// [`artist_name_key`].
pub(crate) fn artist_tokens(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut stack: Vec<&str> = vec![name];
    while let Some(part) = stack.pop() {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((guest, remainder)) = split_leading_featuring(trimmed) {
            if !remainder.is_empty() {
                stack.push(remainder);
            }
            stack.push(guest);
            continue;
        }
        if let Some((prefix, guest, remainder)) = split_featuring_boundary(trimmed) {
            if !remainder.is_empty() {
                stack.push(remainder);
            }
            stack.push(guest);
            stack.push(prefix);
            continue;
        }
        if trimmed.contains(';') {
            for piece in trimmed.rsplit(';') {
                let p = piece.trim();
                if !p.is_empty() {
                    stack.push(p);
                }
            }
            continue;
        }
        let folded = artist_name_key(trimmed);
        if !folded.is_empty() && !out.contains(&folded) {
            out.push(folded);
        }
    }
    out
}

/// Fast O(len) check for whether an artist display name might split into
/// multiple collaboration tokens (`;`, brackets, `feat`, `ft.`, `ft:`).
/// Returning `false` guarantees `artist_tokens(name)` yields at most one token.
fn may_have_collab_tokens(name: &str) -> bool {
    let bytes = name.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(b, b';' | b'(' | b'[') {
            return true;
        }
        if (b == b'f' || b == b'F') && i + 2 < bytes.len() {
            if bytes[i..].len() >= 4 && bytes[i..i + 4].eq_ignore_ascii_case(b"feat") {
                return true;
            }
            if bytes[i + 1].eq_ignore_ascii_case(&b't')
                && matches!(bytes[i + 2], b'.' | b':' | b' ')
            {
                return true;
            }
        }
    }
    false
}

/// Scratch accumulators held across a streaming cold load or incremental
/// append into [`SoundIndex`].
pub(in crate::sound) struct AppendState {
    /// Contiguous `dirty_slots.len() * EMBEDDING` sum buffer so cold loads
    /// allocate one large mmap block (immediately returned to the OS on drop)
    /// instead of thousands of small heap `Vec<f64>`s retained in VmRSS.
    dirty_sums_buf: Vec<f64>,
    dirty_slots: HashMap<u32, usize>,
    stale_sample_albums: HashSet<u32>,
    unit: Vec<f32>,
    artist_key_buf: String,
}

impl AppendState {
    fn dirty_sum_slot(
        &mut self,
        album_idx: u32,
        album_centroids: &[f32],
        album_centroid_norms: &[f32],
    ) -> usize {
        *self.dirty_slots.entry(album_idx).or_insert_with(|| {
            let slot = self.dirty_sums_buf.len();
            let a = album_idx as usize;
            let scale = f64::from(album_centroid_norms[a]);
            if scale == 0.0 {
                self.dirty_sums_buf.resize(slot + EMBEDDING, 0.0);
            } else {
                self.dirty_sums_buf.extend(
                    album_centroids[a * EMBEDDING..(a + 1) * EMBEDDING]
                        .iter()
                        .map(|&v| f64::from(v) * scale),
                );
            }
            slot
        })
    }
}

impl SoundIndex {
    pub(in crate::sound) fn empty(analysis_version: i64, capacity: usize) -> Self {
        let album_cap = if capacity == 0 {
            0
        } else {
            (capacity / 8).max(16)
        };
        Self {
            analysis_version,
            vectors: SlabbedVectors::with_track_capacity(capacity),
            raw_tags: Vec::with_capacity(capacity * TAG_COUNT),
            tracks: Vec::with_capacity(capacity),
            at: HashMap::with_capacity(capacity),
            artists: Vec::new(),
            artist_at: HashMap::new(),
            artist_token_at: HashMap::new(),
            collab_token_sets: Vec::new(),
            collab_set_at: HashMap::new(),
            track_collab_tokens: HashMap::new(),
            albums: Vec::with_capacity(album_cap),
            album_at: HashMap::with_capacity(album_cap),
            album_centroids: Vec::with_capacity(album_cap * EMBEDDING),
            album_centroid_norms: Vec::with_capacity(album_cap),
            album_tag_sums: Vec::with_capacity(album_cap * TAG_COUNT),
            album_mean_tags: Vec::with_capacity(album_cap * TAG_COUNT),
            album_tag_hits: Vec::with_capacity(album_cap),
            album_curated_masks: Vec::with_capacity(album_cap),
            album_tracks: CsrIndex::default(),
            artist_tracks: CsrIndex::default(),
            artist_albums: CsrIndex::default(),
            csls: CslsStats::default(),
            tag_stats: TagStats::default(),
        }
    }

    #[cfg(test)]
    pub(in crate::sound) fn build_for_test(
        analysis_version: i64,
        rows: Vec<sql::SearchTrack>,
    ) -> Self {
        let mut index = Self::empty(analysis_version, rows.len());
        index.append_rows(rows);
        index
    }

    #[cfg(test)]
    pub(in crate::sound) fn append_rows_for_test(&mut self, rows: Vec<sql::SearchTrack>) {
        self.append_rows(rows);
    }

    fn intern_token(&mut self, token: String) -> u32 {
        if let Some(&id) = self.artist_token_at.get(&token) {
            return id;
        }
        let id = self.artist_token_at.len() as u32;
        self.artist_token_at.insert(token, id);
        id
    }

    fn intern_collab_tokens(&mut self, token_ids: Vec<u32>) -> u32 {
        if let Some(&id) = self.collab_set_at.get(&token_ids) {
            return id;
        }
        let id = self.collab_token_sets.len() as u32;
        self.collab_set_at.insert(token_ids.clone(), id);
        self.collab_token_sets.push(token_ids);
        id
    }

    fn artist_token_ids(&mut self, key: &str, name: &str, first_token_only: bool) -> Vec<u32> {
        let mut parsed = artist_tokens(name);
        if first_token_only && parsed.len() > 1 {
            parsed.truncate(1);
        }
        let mut token_ids = if parsed.is_empty() {
            vec![self.intern_token(key.to_owned())]
        } else {
            parsed
                .into_iter()
                .map(|tok| self.intern_token(tok))
                .collect()
        };
        token_ids.sort_unstable();
        token_ids.dedup();
        token_ids
    }

    fn intern_artist_ref(
        &mut self,
        key: &str,
        name: String,
        mbid: Option<String>,
        first_token_only: bool,
        canonical: bool,
    ) -> u32 {
        if let Some(&idx) = self.artist_at.get(key) {
            let slot = idx as usize;
            if self.artists[slot].mbid.is_none() && mbid.is_some() {
                self.artists[slot].mbid = mbid;
            }
            // Upgrade an earlier blank or non-canonical collab placeholder once a
            // non-empty canonical display name (or any non-empty name over blank) arrives.
            if !self.artists[slot].canonical && !name.trim().is_empty() {
                let replace = canonical || self.artists[slot].name.trim().is_empty();
                if replace {
                    let token_ids = self.artist_token_ids(key, &name, first_token_only);
                    self.artists[slot].name = name;
                    self.artists[slot].token_ids = token_ids;
                    self.artists[slot].canonical = canonical;
                }
            }
            return idx;
        }
        let key_owned = key.to_owned();
        let has_name = !name.trim().is_empty();
        let token_ids = self.artist_token_ids(&key_owned, &name, first_token_only);
        let idx = self.artists.len() as u32;
        self.artist_at.insert(key_owned.clone(), idx);
        self.artists.push(SoundArtist {
            key: key_owned,
            name,
            mbid,
            token_ids,
            canonical: canonical && has_name,
        });
        idx
    }

    #[allow(clippy::too_many_arguments)]
    fn intern_album(
        &mut self,
        album_id: String,
        title: String,
        artist_idx: u32,
        release_group_mbid: Option<String>,
        year: Option<i16>,
        is_various_artists: bool,
        total_tracks: u32,
        art_missing: bool,
    ) -> u32 {
        if let Some(&idx) = self.album_at.get(&album_id) {
            let album = &mut self.albums[idx as usize];
            album.total_tracks = total_tracks;
            album.art_missing = art_missing;
            album.is_various_artists = is_various_artists;
            if album.release_group_mbid.is_none() && release_group_mbid.is_some() {
                album.release_group_mbid = release_group_mbid;
            }
            if album.year.is_none() && year.is_some() {
                album.year = year;
            }
            return idx;
        }
        let idx = self.albums.len() as u32;
        self.album_at.insert(album_id.clone(), idx);
        self.albums.push(SoundAlbum {
            id: album_id,
            title,
            artist_idx,
            release_group_mbid,
            year,
            is_various_artists,
            analysed_count: 0,
            total_tracks,
            art_missing,
            sample_track_pos: None,
        });
        self.album_centroids
            .resize((idx as usize + 1) * EMBEDDING, 0.0);
        self.album_centroid_norms.push(0.0);
        self.album_tag_sums
            .resize((idx as usize + 1) * TAG_COUNT, 0);
        self.album_mean_tags
            .resize((idx as usize + 1) * TAG_COUNT, 0);
        self.album_tag_hits.push([0u16; CURATED_TAG_COUNT]);
        self.album_curated_masks.push(0);
        idx
    }

    /// Begin a streaming ingest batch (cold load or incremental delta).
    pub(in crate::sound) fn begin_append(&self) -> AppendState {
        let album_cap = if self.albums.is_empty() {
            self.albums.capacity()
        } else {
            0
        };
        AppendState {
            dirty_sums_buf: Vec::with_capacity(album_cap * EMBEDDING),
            dirty_slots: HashMap::with_capacity(album_cap),
            stale_sample_albums: HashSet::new(),
            unit: vec![0.0f32; EMBEDDING],
            artist_key_buf: String::with_capacity(64),
        }
    }

    /// Stream one SQL row into this index, accumulating dirty album centroids,
    /// tag hit counts, and O(1) album sample track positions.
    pub(in crate::sound) fn push_row(&mut self, state: &mut AppendState, row: sql::SearchTrack) {
        if row.vector.len() != EMBEDDING * 4 {
            tracing::warn!(
                track_id = row.track_id,
                "a stored track sound does not read; it is left out"
            );
            return;
        }
        if row.tags.len() != TAG_COUNT || !decode_unit_into(&row.vector, &mut state.unit) {
            tracing::warn!(
                track_id = row.track_id,
                "a stored track sound cannot be compared; it is left out"
            );
            return;
        }
        let raw_arr: [u8; TAG_COUNT] = match row.tags.as_slice().try_into() {
            Ok(arr) => arr,
            Err(_) => return,
        };

        // Intern the canonical album artist first so its `local_artists.display_name`
        // initializes `artist:<id>` whenever a track artist shares that id.
        state.artist_key_buf.clear();
        state.artist_key_buf.push_str("artist:");
        state.artist_key_buf.push_str(&row.album_artist_id);
        let album_artist_idx = self.intern_artist_ref(
            &state.artist_key_buf,
            row.album_artist_name,
            row.album_artist_mbid.as_deref().and_then(normalize_mbid),
            true,
            true,
        );

        let track_artist_mbid = row.artist_mbid.as_deref().and_then(normalize_mbid);
        let (artist_idx, collab_override): (u32, Option<Vec<u32>>) =
            if let Some(id) = row.artist_id.as_deref() {
                state.artist_key_buf.clear();
                state.artist_key_buf.push_str("artist:");
                state.artist_key_buf.push_str(id);
                if let Some(&idx) = self.artist_at.get(state.artist_key_buf.as_str())
                    && self.artists[idx as usize].canonical
                    && row.artist_name == self.artists[idx as usize].name
                    && !may_have_collab_tokens(&row.artist_name)
                {
                    let slot = idx as usize;
                    if self.artists[slot].mbid.is_none() && track_artist_mbid.is_some() {
                        self.artists[slot].mbid = track_artist_mbid;
                    }
                    (idx, None)
                } else {
                    let track_tokens = artist_tokens(&row.artist_name);
                    let canonical_track_name = row
                        .artist_canonical_name
                        .filter(|name| !name.trim().is_empty());
                    let (track_artist_display, track_is_canonical) = match canonical_track_name {
                        Some(canon) => (canon, true),
                        None => (row.artist_name.clone(), track_tokens.len() <= 1),
                    };
                    let idx = self.intern_artist_ref(
                        &state.artist_key_buf,
                        track_artist_display,
                        track_artist_mbid,
                        true,
                        track_is_canonical,
                    );
                    let mut track_token_ids: Vec<u32> = if track_tokens.is_empty() {
                        vec![self.intern_token(self.artists[idx as usize].key.clone())]
                    } else {
                        track_tokens
                            .into_iter()
                            .map(|tok| self.intern_token(tok))
                            .collect()
                    };
                    track_token_ids.sort_unstable();
                    track_token_ids.dedup();
                    let override_ids = (track_token_ids != self.artists[idx as usize].token_ids)
                        .then_some(track_token_ids);
                    (idx, override_ids)
                }
            } else {
                let track_tokens = artist_tokens(&row.artist_name);
                state.artist_key_buf.clear();
                state.artist_key_buf.push_str("name:");
                state
                    .artist_key_buf
                    .push_str(&artist_name_key(&row.artist_name));
                let idx = self.intern_artist_ref(
                    &state.artist_key_buf,
                    row.artist_name.clone(),
                    track_artist_mbid,
                    false,
                    track_tokens.len() <= 1,
                );
                let mut track_token_ids: Vec<u32> = if track_tokens.is_empty() {
                    vec![self.intern_token(self.artists[idx as usize].key.clone())]
                } else {
                    track_tokens
                        .into_iter()
                        .map(|tok| self.intern_token(tok))
                        .collect()
                };
                track_token_ids.sort_unstable();
                track_token_ids.dedup();
                let override_ids = (track_token_ids != self.artists[idx as usize].token_ids)
                    .then_some(track_token_ids);
                (idx, override_ids)
            };
        let album_year = row
            .album_year
            .filter(|&y| (1000..=3000).contains(&y))
            .and_then(|y| i16::try_from(y).ok());
        let album_idx = self.intern_album(
            row.album_id,
            row.album_title,
            album_artist_idx,
            row.release_group_mbid.as_deref().and_then(normalize_mbid),
            album_year,
            row.is_various_artists,
            u32::try_from(row.album_total_tracks.max(0)).unwrap_or(u32::MAX),
            row.art_missing,
        );

        let curated_mask = tags::curated_mask(&raw_arr);
        let track_id: Arc<str> = Arc::from(row.track_id);
        let track = SoundTrack {
            title_key_hash: title_key_hash(&row.title),
            artist_idx,
            album_idx,
            recording: row.recording_mbid.as_deref().and_then(RecordingKey::parse),
            duration_s: clamp_duration_s(row.duration_seconds),
            curated_mask,
            track_number: clamp_pos_u16(row.track_number),
            disc_number: clamp_pos_u16(row.disc_number),
            top_tags: top_tags(&raw_arr),
            track_id,
        };

        let (pos, overwrote) = if let Some(&pos) = self.at.get(&*track.track_id) {
            let old_album_idx = self.tracks[pos].album_idx;
            let old_mask = self.tracks[pos].curated_mask;
            let old_tag_start = pos * TAG_COUNT;
            let old_slot = state.dirty_sum_slot(
                old_album_idx,
                &self.album_centroids,
                &self.album_centroid_norms,
            );
            for (acc, &old_v) in state.dirty_sums_buf[old_slot..old_slot + EMBEDDING]
                .iter_mut()
                .zip(self.vectors.get(pos).iter())
            {
                *acc -= f64::from(old_v);
            }
            let old_t_start = old_album_idx as usize * TAG_COUNT;
            for (acc, &old_t) in self.album_tag_sums[old_t_start..old_t_start + TAG_COUNT]
                .iter_mut()
                .zip(&self.raw_tags[old_tag_start..old_tag_start + TAG_COUNT])
            {
                *acc = acc.saturating_sub(u32::from(old_t));
            }
            let mut old_bits = old_mask;
            while old_bits != 0 {
                let bit_idx = old_bits.trailing_zeros() as usize;
                if bit_idx < CURATED_TAG_COUNT {
                    self.album_tag_hits[old_album_idx as usize][bit_idx] =
                        self.album_tag_hits[old_album_idx as usize][bit_idx].saturating_sub(1);
                }
                old_bits &= old_bits - 1;
            }
            self.albums[old_album_idx as usize].analysed_count = self.albums
                [old_album_idx as usize]
                .analysed_count
                .saturating_sub(1);
            if self.albums[old_album_idx as usize].sample_track_pos == Some(pos as u32) {
                state.stale_sample_albums.insert(old_album_idx);
            }

            self.vectors.overwrite_unit(pos, &state.unit);
            self.raw_tags[old_tag_start..old_tag_start + TAG_COUNT].copy_from_slice(&raw_arr);
            self.tracks[pos] = track;
            (pos, true)
        } else {
            self.vectors.push_unit(&state.unit);
            self.raw_tags.extend_from_slice(&raw_arr);
            let pos = self.tracks.len();
            self.at.insert(Arc::clone(&track.track_id), pos);
            self.tracks.push(track);
            (pos, false)
        };

        let pos_u32 = pos as u32;
        if let Some(track_token_ids) = collab_override {
            let set_id = self.intern_collab_tokens(track_token_ids);
            self.track_collab_tokens.insert(pos_u32, set_id);
        } else if overwrote {
            self.track_collab_tokens.remove(&pos_u32);
        }

        let replace_sample = match self.albums[album_idx as usize].sample_track_pos {
            None => true,
            Some(cur_pos) => {
                sample_sort_key(&self.tracks[pos]) < sample_sort_key(&self.tracks[cur_pos as usize])
            }
        };
        if replace_sample {
            self.albums[album_idx as usize].sample_track_pos = Some(pos as u32);
        }

        let slot =
            state.dirty_sum_slot(album_idx, &self.album_centroids, &self.album_centroid_norms);
        for (acc, &v) in state.dirty_sums_buf[slot..slot + EMBEDDING]
            .iter_mut()
            .zip(state.unit.iter())
        {
            *acc += f64::from(v);
        }
        let a_tag_start = album_idx as usize * TAG_COUNT;
        for (acc, &t) in self.album_tag_sums[a_tag_start..a_tag_start + TAG_COUNT]
            .iter_mut()
            .zip(raw_arr.iter())
        {
            *acc += u32::from(t);
        }
        let mut new_bits = curated_mask;
        while new_bits != 0 {
            let bit_idx = new_bits.trailing_zeros() as usize;
            if bit_idx < CURATED_TAG_COUNT {
                self.album_tag_hits[album_idx as usize][bit_idx] =
                    self.album_tag_hits[album_idx as usize][bit_idx].saturating_add(1);
            }
            new_bits &= new_bits - 1;
        }
        self.albums[album_idx as usize].analysed_count += 1;
    }

    /// Normalize every album centroid touched in `state` and recompute its
    /// mean tags and hit-share curated mask (`hits >= 1 && hits * 4 >= analysed_count`,
    /// capped to top 4 by hit share, tie-broken by mean-tag lift).
    pub(in crate::sound) fn finish_append(&mut self, state: AppendState) {
        for (album_idx, slot) in state.dirty_slots {
            let sum = &state.dirty_sums_buf[slot..slot + EMBEDDING];
            let a = album_idx as usize;
            let count = self.albums[a].analysed_count;
            let c_start = a * EMBEDDING;
            let t_start = a * TAG_COUNT;
            if count == 0 {
                self.album_centroids[c_start..c_start + EMBEDDING].fill(0.0);
                self.album_centroid_norms[a] = 0.0;
                self.album_mean_tags[t_start..t_start + TAG_COUNT].fill(0);
                self.album_tag_hits[a] = [0u16; CURATED_TAG_COUNT];
                self.album_curated_masks[a] = 0;
                self.albums[a].sample_track_pos = None;
                continue;
            }
            let norm = sum.iter().map(|v| v * v).sum::<f64>().sqrt();
            if norm.is_normal() {
                for (slot, &val) in self.album_centroids[c_start..c_start + EMBEDDING]
                    .iter_mut()
                    .zip(sum.iter())
                {
                    *slot = (val / norm) as f32;
                }
                self.album_centroid_norms[a] = norm as f32;
            } else {
                self.album_centroids[c_start..c_start + EMBEDDING].fill(0.0);
                self.album_centroid_norms[a] = 0.0;
            }
            let half = count / 2;
            let mut mean = [0u8; TAG_COUNT];
            for (i, slot) in mean.iter_mut().enumerate() {
                *slot = ((self.album_tag_sums[t_start + i] + half) / count).min(255) as u8;
            }
            self.album_mean_tags[t_start..t_start + TAG_COUNT].copy_from_slice(&mean);
            self.album_curated_masks[a] =
                Self::compute_album_mask(&self.album_tag_hits[a], count, &mean);
        }

        if !state.stale_sample_albums.is_empty() {
            for &album_idx in &state.stale_sample_albums {
                self.albums[album_idx as usize].sample_track_pos = None;
            }
            for (pos, track) in self.tracks.iter().enumerate() {
                if !state.stale_sample_albums.contains(&track.album_idx) {
                    continue;
                }
                let album = &mut self.albums[track.album_idx as usize];
                let replace = match album.sample_track_pos {
                    None => true,
                    Some(cur) => {
                        sample_sort_key(track) < sample_sort_key(&self.tracks[cur as usize])
                    }
                };
                if replace {
                    album.sample_track_pos = Some(pos as u32);
                }
            }
        }

        // Rebuild CSR adjacency indexes in O(N) counting sort (~1 ms @ 100k tracks).
        self.album_tracks = CsrIndex::build(self.albums.len(), self.tracks.len(), |i| {
            self.tracks[i].album_idx
        });
        self.artist_tracks = CsrIndex::build(self.artists.len(), self.tracks.len(), |i| {
            self.tracks[i].artist_idx
        });
        self.artist_albums = CsrIndex::build(self.artists.len(), self.albums.len(), |i| {
            self.albums[i].artist_idx
        });

        // Recompute mean-centering + CSLS hubness stats and library-wide tag stats.
        self.csls = CslsStats::compute(
            &self.vectors,
            &self.tracks,
            &self.albums,
            &self.album_centroids,
            &self.album_centroid_norms,
        );
        self.tag_stats = TagStats::compute((0..self.tracks.len()).map(|i| self.raw_tags_of(i)));
    }

    fn compute_album_mask(
        hits: &[u16; CURATED_TAG_COUNT],
        analysed_count: u32,
        mean: &[u8; TAG_COUNT],
    ) -> u16 {
        let mut eligible: Vec<(u16, f32, CuratedSoundTag)> = CuratedSoundTag::ALL
            .into_iter()
            .filter_map(|tag| {
                let h = hits[usize::from(tag.bit_index())];
                (h >= 1 && u32::from(h) * 4 >= analysed_count)
                    .then(|| (h, tags::curated_lift(tag, mean), tag))
            })
            .collect();
        eligible.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        eligible
            .into_iter()
            .take(tags::MAX_CURATED_PER_TRACK)
            .fold(0u16, |mask, (_, _, tag)| mask | tag.bit())
    }

    /// Reclaim Vec-doubling capacity slack retained after a streaming cold load
    /// without churning allocations during incremental appends.
    pub(in crate::sound) fn shrink_after_cold_load(&mut self) {
        self.vectors.shrink_to_fit();
        self.raw_tags.shrink_to_fit();
        self.tracks.shrink_to_fit();
        self.at.shrink_to_fit();
        self.artists.shrink_to_fit();
        self.artist_at.shrink_to_fit();
        self.artist_token_at.shrink_to_fit();
        self.albums.shrink_to_fit();
        self.album_at.shrink_to_fit();
        self.album_centroids.shrink_to_fit();
        self.album_centroid_norms.shrink_to_fit();
        self.album_tag_sums.shrink_to_fit();
        self.album_mean_tags.shrink_to_fit();
        self.album_tag_hits.shrink_to_fit();
        self.album_curated_masks.shrink_to_fit();
        self.album_tracks.shrink_to_fit();
        self.artist_tracks.shrink_to_fit();
        self.artist_albums.shrink_to_fit();
        self.csls.shrink_to_fit();
    }

    /// Merge newly analysed rows into this index, updating album centroids,
    /// mean tag vectors, hit-share curated masks, and sample track positions.
    pub(in crate::sound) fn append_rows(&mut self, rows: Vec<sql::SearchTrack>) {
        if rows.is_empty() {
            return;
        }
        self.vectors.reserve_additional_tracks(rows.len());
        self.raw_tags.reserve(rows.len() * TAG_COUNT);
        self.tracks.reserve(rows.len());
        self.at.reserve(rows.len());

        let mut state = self.begin_append();
        for row in rows {
            self.push_row(&mut state, row);
        }
        self.finish_append(state);
    }
}
