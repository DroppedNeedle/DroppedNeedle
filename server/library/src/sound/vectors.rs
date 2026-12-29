//! Low-level vector storage, auto-vectorized dot products, CSR adjacency
//! indexes, and mean-centering + CSLS hubness statistics for [`super::SoundIndex`].

use std::sync::Arc;

use super::models::{EMBEDDING, SoundAlbum, SoundTrack};

/// Tracks stored per immutable `Arc<[f32]>` slab (`2048 * 200 * 4 = 1.6 MiB`).
///
/// Contended incremental appends clone only ~50 `Arc` pointers (~400 bytes)
/// plus at most one partial tail slab instead of copying the entire ~80-115 MB
/// embedding matrix.
pub(crate) const SLAB_TRACKS: usize = 2048;
const SLAB_FLOATS: usize = SLAB_TRACKS * EMBEDDING;
/// Maximum deterministic album prototypes sampled for O(N * P) CSLS hubness.
const MAX_CSLS_PROTOTYPES: usize = 48;
/// Top-K prototype similarities averaged for local hubness density `r_k(x)`.
const CSLS_K: usize = 8;

/// Zero-unsafe 8-accumulator dot product over 200-dim vectors, enabling LLVM
/// SIMD auto-vectorization (3-5x faster than a serial `.sum()` loop).
#[inline]
#[must_use]
pub fn dot200(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 8];
    let (a_chunks, a_rem) = a.as_chunks::<8>();
    let (b_chunks, b_rem) = b.as_chunks::<8>();
    for (ca, cb) in a_chunks.iter().zip(b_chunks.iter()) {
        acc[0] += ca[0] * cb[0];
        acc[1] += ca[1] * cb[1];
        acc[2] += ca[2] * cb[2];
        acc[3] += ca[3] * cb[3];
        acc[4] += ca[4] * cb[4];
        acc[5] += ca[5] * cb[5];
        acc[6] += ca[6] * cb[6];
        acc[7] += ca[7] * cb[7];
    }
    let mut sum = (acc[0] + acc[1]) + (acc[2] + acc[3]) + (acc[4] + acc[5]) + (acc[6] + acc[7]);
    for (&x, &y) in a_rem.iter().zip(b_rem.iter()) {
        sum += x * y;
    }
    sum
}

/// Slabbed 200-dim unit embedding matrix (`Vec<Arc<[f32]>>` + active tail slab).
#[derive(Clone, Default)]
pub(crate) struct SlabbedVectors {
    full_slabs: Vec<Arc<[f32]>>,
    tail: Vec<f32>,
}

impl SlabbedVectors {
    pub(crate) fn with_track_capacity(tracks: usize) -> Self {
        let full_count = tracks / SLAB_TRACKS;
        let tail_tracks = tracks % SLAB_TRACKS;
        let tail_cap = if full_count > 0 && tail_tracks == 0 {
            0
        } else {
            tail_tracks.min(SLAB_TRACKS) * EMBEDDING
        };
        Self {
            full_slabs: Vec::with_capacity(full_count),
            tail: Vec::with_capacity(tail_cap),
        }
    }

    pub(crate) fn reserve_additional_tracks(&mut self, additional: usize) {
        if additional == 0 {
            return;
        }
        let tail_tracks = self.tail.len() / EMBEDDING;
        let space_in_tail = SLAB_TRACKS - tail_tracks;
        let into_tail = additional.min(space_in_tail);
        self.tail.reserve(into_tail * EMBEDDING);
        if additional > space_in_tail {
            let extra_slabs = (additional - space_in_tail).div_ceil(SLAB_TRACKS);
            self.full_slabs.reserve(extra_slabs);
        }
    }

    #[inline]
    pub(crate) fn push_unit(&mut self, unit: &[f32]) {
        self.tail.extend_from_slice(unit);
        if self.tail.len() == SLAB_FLOATS {
            let frozen = std::mem::take(&mut self.tail);
            self.full_slabs.push(Arc::from(frozen));
        }
    }

    pub(crate) fn overwrite_unit(&mut self, at: usize, unit: &[f32]) {
        let slab_idx = at / SLAB_TRACKS;
        let offset = (at % SLAB_TRACKS) * EMBEDDING;
        if slab_idx < self.full_slabs.len() {
            let mut copy = self.full_slabs[slab_idx].to_vec();
            copy[offset..offset + EMBEDDING].copy_from_slice(unit);
            self.full_slabs[slab_idx] = Arc::from(copy);
        } else {
            self.tail[offset..offset + EMBEDDING].copy_from_slice(unit);
        }
    }

    #[inline]
    pub(crate) fn get(&self, at: usize) -> &[f32] {
        let slab_idx = at / SLAB_TRACKS;
        let offset = (at % SLAB_TRACKS) * EMBEDDING;
        if slab_idx < self.full_slabs.len() {
            &self.full_slabs[slab_idx][offset..offset + EMBEDDING]
        } else {
            &self.tail[offset..offset + EMBEDDING]
        }
    }

    #[inline]
    pub(crate) fn get_checked(&self, at: usize) -> Option<&[f32]> {
        let slab_idx = at / SLAB_TRACKS;
        let offset = (at % SLAB_TRACKS) * EMBEDDING;
        if slab_idx < self.full_slabs.len() {
            self.full_slabs[slab_idx].get(offset..offset + EMBEDDING)
        } else if slab_idx == self.full_slabs.len() {
            self.tail.get(offset..offset + EMBEDDING)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn full_slab_count(&self) -> usize {
        self.full_slabs.len()
    }

    #[cfg(test)]
    pub(crate) fn slab_ptr_eq(&self, other: &Self, slab_idx: usize) -> bool {
        match (
            self.full_slabs.get(slab_idx),
            other.full_slabs.get(slab_idx),
        ) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity_floats(&self) -> usize {
        self.full_slabs.iter().map(|s| s.len()).sum::<usize>() + self.tail.capacity()
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.full_slabs.shrink_to_fit();
        self.tail.shrink_to_fit();
    }
}

/// Compact Compressed Sparse Row (CSR) lookup from bucket id (`album_idx` or
/// `artist_idx`) to dense track/album indices (`O(1)` slice access, ~4 bytes per entry).
#[derive(Clone, Default)]
pub(crate) struct CsrIndex {
    offsets: Vec<u32>,
    indices: Vec<u32>,
}

impl CsrIndex {
    pub(crate) fn build(
        bucket_count: usize,
        item_count: usize,
        bucket_of: impl Fn(usize) -> u32,
    ) -> Self {
        let mut counts = vec![0u32; bucket_count];
        for i in 0..item_count {
            let b = bucket_of(i) as usize;
            if b < bucket_count {
                counts[b] = counts[b].saturating_add(1);
            }
        }
        let mut offsets = Vec::with_capacity(bucket_count + 1);
        let mut total = 0u32;
        offsets.push(0);
        for c in &counts {
            total = total.saturating_add(*c);
            offsets.push(total);
        }
        let mut indices = vec![0u32; total as usize];
        let mut cursor = offsets[..bucket_count].to_vec();
        for i in 0..item_count {
            let b = bucket_of(i) as usize;
            if b < bucket_count {
                let slot = cursor[b] as usize;
                if slot < indices.len() {
                    indices[slot] = i as u32;
                    cursor[b] += 1;
                }
            }
        }
        Self { offsets, indices }
    }

    #[inline]
    pub(crate) fn slice(&self, bucket: u32) -> &[u32] {
        let b = bucket as usize;
        if b + 1 >= self.offsets.len() {
            return &[];
        }
        let start = self.offsets[b] as usize;
        let end = self.offsets[b + 1] as usize;
        self.indices.get(start..end).unwrap_or(&[])
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.offsets.shrink_to_fit();
        self.indices.shrink_to_fit();
    }
}

/// Mean-centering + CSLS local hubness density statistics computed over
/// [`super::SoundIndex`] with zero extra embedding matrices (~1.2 MB @ 100k tracks).
///
/// Uses the algebraic identity `(x - mu) . (y - mu) = x.y - x.mu - y.mu + ||mu||^2`
/// so mean-centered cosine similarity costs O(1) extra FLOPs on top of `dot200(x, y)`.
#[derive(Clone)]
pub(crate) struct CslsStats {
    global_mean: [f32; EMBEDDING],
    global_mean_norm_sq: f32,
    active: bool,
    track_dot_mean: Vec<f32>,
    track_centered_inv_norm: Vec<f32>,
    track_hub_r: Vec<f32>,
    hub_r_mean: f32,
    album_dot_mean: Vec<f32>,
    album_centered_inv_norm: Vec<f32>,
    album_hub_r: Vec<f32>,
}

impl Default for CslsStats {
    fn default() -> Self {
        Self {
            global_mean: [0.0; EMBEDDING],
            global_mean_norm_sq: 0.0,
            active: false,
            track_dot_mean: Vec::new(),
            track_centered_inv_norm: Vec::new(),
            track_hub_r: Vec::new(),
            hub_r_mean: 0.0,
            album_dot_mean: Vec::new(),
            album_centered_inv_norm: Vec::new(),
            album_hub_r: Vec::new(),
        }
    }
}

impl CslsStats {
    /// Recompute global mean, centered norms, and prototype-based CSLS local
    /// hubness density `r_k(x)` across all tracks and album centroids.
    pub(crate) fn compute(
        vectors: &SlabbedVectors,
        tracks: &[SoundTrack],
        albums: &[SoundAlbum],
        album_centroids: &[f32],
        album_centroid_norms: &[f32],
    ) -> Self {
        let n = tracks.len();
        let a_count = albums.len();
        if n == 0 {
            return Self::default();
        }

        let mut mean_f64 = [0.0f64; EMBEDDING];
        for i in 0..n {
            let v = vectors.get(i);
            for (acc, &x) in mean_f64.iter_mut().zip(v.iter()) {
                *acc += f64::from(x);
            }
        }
        let inv_n = 1.0 / n as f64;
        let global_mean: [f32; EMBEDDING] = std::array::from_fn(|k| (mean_f64[k] * inv_n) as f32);
        let global_mean_norm_sq = dot200(&global_mean, &global_mean);

        let mut valid_albums: Vec<usize> = (0..a_count)
            .filter(|&a| albums[a].analysed_count >= 1 && album_centroid_norms[a] > 0.0)
            .collect();
        // Activate mean-centering + CSLS when embeddings exhibit real
        // cone anisotropy (`||mu||^2 >= 0.30`, e.g. MusiCNN's narrow cone
        // where `||mu|| ~ 0.80-0.95`), avoiding distortion on tiny orthogonal
        // test fixtures where global mean has no cone bias.
        let active = n >= 12 && valid_albums.len() >= 4 && global_mean_norm_sq >= 0.30;
        if !active {
            return Self {
                global_mean,
                global_mean_norm_sq,
                active: false,
                ..Self::default()
            };
        }

        // Deterministic stratified album prototypes sorted by album id.
        valid_albums.sort_by(|&a, &b| albums[a].id.cmp(&albums[b].id));
        let proto_albums: Vec<usize> = if valid_albums.len() <= MAX_CSLS_PROTOTYPES {
            valid_albums
        } else {
            let len = valid_albums.len();
            (0..MAX_CSLS_PROTOTYPES)
                .map(|i| valid_albums[(i * len) / MAX_CSLS_PROTOTYPES])
                .collect()
        };

        let mut album_dot_mean = vec![0.0f32; a_count];
        let mut album_centered_inv_norm = vec![1.0f32; a_count];
        for a in 0..a_count {
            if album_centroid_norms[a] > 0.0 {
                let c = &album_centroids[a * EMBEDDING..(a + 1) * EMBEDDING];
                let dm = dot200(c, &global_mean);
                let norm_sq = (1.0 - 2.0 * dm + global_mean_norm_sq).max(1e-6);
                album_dot_mean[a] = dm;
                album_centered_inv_norm[a] = norm_sq.sqrt().recip();
            }
        }

        // Precompute centered unit prototype vectors for fast inner loop.
        let proto_vecs: Vec<(usize, [f32; EMBEDDING])> = proto_albums
            .iter()
            .map(|&a| {
                let c = &album_centroids[a * EMBEDDING..(a + 1) * EMBEDDING];
                let inv = album_centered_inv_norm[a];
                let centered: [f32; EMBEDDING] =
                    std::array::from_fn(|k| (c[k] - global_mean[k]) * inv);
                (a, centered)
            })
            .collect();
        let k_top = CSLS_K.min(proto_vecs.len().saturating_sub(1)).max(1);

        let mut track_dot_mean = Vec::with_capacity(n);
        let mut track_centered_inv_norm = Vec::with_capacity(n);
        let mut track_hub_r = Vec::with_capacity(n);
        let mut hub_r_sum = 0.0f64;
        let mut top_buf = [f32::NEG_INFINITY; CSLS_K];
        let mut v_centered = [0.0f32; EMBEDDING];

        for (i, track) in tracks.iter().enumerate() {
            let v = vectors.get(i);
            let dm = dot200(v, &global_mean);
            let norm_sq = (1.0 - 2.0 * dm + global_mean_norm_sq).max(1e-6);
            let inv = norm_sq.sqrt().recip();
            track_dot_mean.push(dm);
            track_centered_inv_norm.push(inv);

            for k in 0..EMBEDDING {
                v_centered[k] = (v[k] - global_mean[k]) * inv;
            }
            let own_album = track.album_idx as usize;
            let r = mean_top_k_proto_cos(&v_centered, own_album, &proto_vecs, k_top, &mut top_buf);
            track_hub_r.push(r);
            hub_r_sum += f64::from(r);
        }
        let hub_r_mean = (hub_r_sum / n as f64) as f32;

        let mut album_hub_r = vec![0.0f32; a_count];
        for a in 0..a_count {
            if album_centroid_norms[a] <= 0.0 {
                continue;
            }
            let c = &album_centroids[a * EMBEDDING..(a + 1) * EMBEDDING];
            let inv = album_centered_inv_norm[a];
            for k in 0..EMBEDDING {
                v_centered[k] = (c[k] - global_mean[k]) * inv;
            }
            album_hub_r[a] = mean_top_k_proto_cos(&v_centered, a, &proto_vecs, k_top, &mut top_buf);
        }

        Self {
            global_mean,
            global_mean_norm_sq,
            active: true,
            track_dot_mean,
            track_centered_inv_norm,
            track_hub_r,
            hub_r_mean,
            album_dot_mean,
            album_centered_inv_norm,
            album_hub_r,
        }
    }

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    /// Precompute `(dot(q, mu), 1 / ||q - mu||)` once for a unit query vector `q`.
    #[inline]
    pub(crate) fn prepare_query(&self, query_unit: &[f32]) -> (f32, f32) {
        if !self.active {
            return (0.0, 1.0);
        }
        let dm = dot200(query_unit, &self.global_mean);
        let norm_sq = (1.0 - 2.0 * dm + self.global_mean_norm_sq).max(1e-6);
        (dm, norm_sq.sqrt().recip())
    }

    /// Anisotropy-scaled CSLS blend factor (`0.0` at `||mu||^2 <= 0.30`,
    /// ramping smoothly up to `0.70` for narrow MusiCNN cones `||mu||^2 >= 0.545`).
    #[inline]
    fn csls_weight(&self) -> f32 {
        ((self.global_mean_norm_sq - 0.30) / 0.35).clamp(0.0, 0.70)
    }

    /// Hubness-reduced ranking distance between indexed tracks `a` and `b`,
    /// given their raw cosine dot product `raw_dot`.
    #[inline]
    pub(crate) fn track_rank_distance(&self, a: usize, b: usize, raw_dot: f32) -> f32 {
        let d_raw = (1.0 - raw_dot).max(0.0);
        if !self.active || a >= self.track_dot_mean.len() || b >= self.track_dot_mean.len() {
            return d_raw;
        }
        let cos_c = ((raw_dot - self.track_dot_mean[a] - self.track_dot_mean[b]
            + self.global_mean_norm_sq)
            * self.track_centered_inv_norm[a]
            * self.track_centered_inv_norm[b])
            .clamp(-1.0, 1.0);
        let csls_sim = 2.0 * cos_c - self.track_hub_r[a] - self.track_hub_r[b];
        let d_csls = (1.0 - 0.5 * csls_sim).max(0.0);
        let alpha = self.csls_weight();
        (1.0 - alpha) * d_raw + alpha * d_csls
    }

    /// Hubness-reduced ranking distance between an arbitrary unit query
    /// `(query_dm, query_inv_norm)` and indexed track `target`.
    #[inline]
    pub(crate) fn query_rank_distance(
        &self,
        query_dm: f32,
        query_inv_norm: f32,
        target: usize,
        raw_dot: f32,
    ) -> f32 {
        let d_raw = (1.0 - raw_dot).max(0.0);
        if !self.active || target >= self.track_dot_mean.len() {
            return d_raw;
        }
        let cos_c = ((raw_dot - query_dm - self.track_dot_mean[target] + self.global_mean_norm_sq)
            * query_inv_norm
            * self.track_centered_inv_norm[target])
            .clamp(-1.0, 1.0);
        let d_csls = (1.0 - cos_c + 0.5 * (self.track_hub_r[target] - self.hub_r_mean)).max(0.0);
        let alpha = self.csls_weight();
        (1.0 - alpha) * d_raw + alpha * d_csls
    }

    /// Hubness-reduced ranking distance between album centroids `a` and `b`.
    #[inline]
    pub(crate) fn album_rank_distance(&self, a: usize, b: usize, raw_dot: f32) -> f32 {
        let d_raw = (1.0 - raw_dot).max(0.0);
        if !self.active || a >= self.album_dot_mean.len() || b >= self.album_dot_mean.len() {
            return d_raw;
        }
        let cos_c = ((raw_dot - self.album_dot_mean[a] - self.album_dot_mean[b]
            + self.global_mean_norm_sq)
            * self.album_centered_inv_norm[a]
            * self.album_centered_inv_norm[b])
            .clamp(-1.0, 1.0);
        let csls_sim = 2.0 * cos_c - self.album_hub_r[a] - self.album_hub_r[b];
        let d_csls = (1.0 - 0.5 * csls_sim).max(0.0);
        let alpha = self.csls_weight();
        (1.0 - alpha) * d_raw + alpha * d_csls
    }

    #[cfg(test)]
    pub(crate) fn track_hub_density(&self, pos: usize) -> f32 {
        self.track_hub_r.get(pos).copied().unwrap_or(0.0)
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.track_dot_mean.shrink_to_fit();
        self.track_centered_inv_norm.shrink_to_fit();
        self.track_hub_r.shrink_to_fit();
        self.album_dot_mean.shrink_to_fit();
        self.album_centered_inv_norm.shrink_to_fit();
        self.album_hub_r.shrink_to_fit();
    }
}

/// Mean of the `k_top` highest centered cosine similarities between centered
/// unit vector `v_centered` and prototype centered unit vectors `proto_vecs`,
/// skipping `own_album` whenever other prototypes exist.
#[inline]
fn mean_top_k_proto_cos(
    v_centered: &[f32; EMBEDDING],
    own_album: usize,
    proto_vecs: &[(usize, [f32; EMBEDDING])],
    k_top: usize,
    top_buf: &mut [f32; CSLS_K],
) -> f32 {
    let mut filled = 0usize;
    let mut min_idx = 0usize;
    let mut min_val = f32::INFINITY;
    for &(proto_album, ref proto_vec) in proto_vecs {
        if proto_album == own_album && proto_vecs.len() > 1 {
            continue;
        }
        let sim = dot200(v_centered, proto_vec).clamp(-1.0, 1.0);
        if filled < k_top {
            top_buf[filled] = sim;
            if sim < min_val {
                min_val = sim;
                min_idx = filled;
            }
            filled += 1;
        } else if sim > min_val {
            top_buf[min_idx] = sim;
            min_val = top_buf[0];
            min_idx = 0;
            for (idx, &val) in top_buf[..k_top].iter().enumerate().skip(1) {
                if val < min_val {
                    min_val = val;
                    min_idx = idx;
                }
            }
        }
    }
    if filled == 0 {
        return 0.0;
    }
    let sum: f32 = top_buf[..filled].iter().sum();
    sum / filled as f32
}
