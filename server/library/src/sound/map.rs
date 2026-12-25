//! Pure-Rust deterministic 2D Sound Map over [`SoundIndex`] album centroids.
//!
//! Computes exact `200 x 200` covariance PCA on unit-normalized album
//! centroids (mathematically identical to exact Classical MDS on squared
//! Euclidean distances without landmark outlier distortion), deterministic axis
//! sign canonicalization, `[p2, p98]` scaling, and 15-iteration adaptive
//! spatial-grid overlap repulsion. Cached lazily alongside the resident
//! [`SoundIndex`] in `SoundSearch` (zero SQLite writes, automatically dropped
//! on reload, incremental append, or idle eviction); filtered and TF-IDF
//! labeled per caller's [`AlbumAllow`].

use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;
use std::sync::Arc;

use super::EMBEDDING;
use super::scope::AlbumAllow;
use super::search::SoundIndex;
use super::tags::MapLabelTag;

/// Overlap repulsion iterations.
const REPULSION_ITERS: usize = 15;
/// Spatial grid resolution for per-caller TF-IDF region labels (`6 x 6`).
const LABEL_GRID: usize = 6;
/// Maximum collision-culled organic region labels per caller view.
const MAX_REGION_LABELS: usize = 12;
/// Minimum normalized distance between accepted region label centers (`~0.16`).
const MIN_LABEL_SEPARATION: f64 = 10_500.0;

/// One album placed in the shared normalized 2D map (`0..=65535`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MapPoint {
    pub(crate) album_idx: u32,
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) primary_tag: u8,
}

/// Shared immutable 2D layout cached alongside the resident `SoundIndex`.
/// Backed by `Arc<[MapPoint]>` so cache hits clone in O(1) with zero allocation.
#[derive(Debug, Clone)]
pub struct AlbumMap2D {
    pub(crate) points: Arc<[MapPoint]>,
}

/// One organic spatial region label computed per caller via TF-IDF over
/// [`MapLabelTag`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapRegionLabel {
    pub tag: MapLabelTag,
    pub label: &'static str,
    pub x: u16,
    pub y: u16,
    pub album_count: u32,
}

/// Compact per-caller 2D Sound Map payload (`~160 KB` gzipped @ 10k albums).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundMapProjection {
    pub analysis_version: i64,
    pub album_ids: Vec<String>,
    pub xs: Vec<u16>,
    pub ys: Vec<u16>,
    /// Index into `MapLabelTag::ALL` (`0..26`, or `255` = none).
    pub primary_tags: Vec<u8>,
    /// 14-bit `CuratedSoundTag` bitmask per album.
    pub curated_masks: Vec<u16>,
    /// Dense per-caller artist group id (`0..G`) for Artist Footprint Spotlight.
    pub artist_groups: Vec<u32>,
    /// Analysed track count per album (capped at `u16::MAX`).
    pub track_counts: Vec<u16>,
    /// Collision-culled TF-IDF region labels over caller-visible albums only.
    pub labels: Vec<MapRegionLabel>,
}

impl AlbumMap2D {
    /// Build the shared deterministic 2D layout over all eligible albums in `index`.
    #[must_use]
    pub fn build(index: &SoundIndex) -> Self {
        let mut eligible: Vec<u32> = (0..index.album_count())
            .filter(|&a| {
                index.album(a as u32).analysed_count >= 1 && index.album_centroid_norm(a) > 0.0
            })
            .map(|a| a as u32)
            .collect();
        // Sort deterministically by local album id so layout never depends on SQL/append order.
        eligible.sort_by(|&a, &b| index.album(a).id.cmp(&index.album(b).id));

        let n = eligible.len();
        if n == 0 {
            return Self {
                points: Arc::from([]),
            };
        }
        if n == 1 {
            let a = eligible[0];
            return Self {
                points: Arc::from([MapPoint {
                    album_idx: a,
                    x: 32_768,
                    y: 32_768,
                    primary_tag: MapLabelTag::primary_for_raw(index.album_mean_tags(a as usize)),
                }]),
            };
        }
        if n == 2 {
            let a0 = eligible[0];
            let a1 = eligible[1];
            return Self {
                points: Arc::from([
                    MapPoint {
                        album_idx: a0,
                        x: 16_384,
                        y: 32_768,
                        primary_tag: MapLabelTag::primary_for_raw(
                            index.album_mean_tags(a0 as usize),
                        ),
                    },
                    MapPoint {
                        album_idx: a1,
                        x: 49_151,
                        y: 32_768,
                        primary_tag: MapLabelTag::primary_for_raw(
                            index.album_mean_tags(a1 as usize),
                        ),
                    },
                ]),
            };
        }

        // 1. Exact 200 x 200 centered covariance matrix `C = X_c^T X_c` (320 KB scratch).
        //    On unit vectors in R^200, top-2 eigenvectors of `C` equal exact
        //    Classical MDS on squared Euclidean distances with zero landmark distortion.
        let mut mean = [0.0f64; EMBEDDING];
        for &a in &eligible {
            for (acc, &v) in mean.iter_mut().zip(index.album_centroid(a as usize)) {
                *acc += f64::from(v);
            }
        }
        let inv_n = 1.0 / n as f64;
        for m in &mut mean {
            *m *= inv_n;
        }

        let mut cov = vec![0.0f64; EMBEDDING * EMBEDDING];
        let mut centered = [0.0f64; EMBEDDING];
        for &a in &eligible {
            let c = index.album_centroid(a as usize);
            for k in 0..EMBEDDING {
                centered[k] = f64::from(c[k]) - mean[k];
            }
            for r in 0..EMBEDDING {
                let xr = centered[r];
                let row = &mut cov[r * EMBEDDING..(r + 1) * EMBEDDING];
                for col in r..EMBEDDING {
                    row[col] += xr * centered[col];
                }
            }
        }
        for r in 0..EMBEDDING {
            for col in (r + 1)..EMBEDDING {
                cov[col * EMBEDDING + r] = cov[r * EMBEDDING + col];
            }
        }

        // 2. Top 2 eigenvectors via deterministic block-4 subspace iteration + Jacobi.
        let ((lam1, u1), (lam2, u2)) = top_two_eigenpairs(&cov, EMBEDDING);
        let use1 = lam1 > 1e-12;
        let use2 = lam2 > 1e-12;

        // 3. Direct centered projection for all N albums.
        let mut xs = vec![0.0f32; n];
        let mut ys = vec![0.0f32; n];
        for (i, &a) in eligible.iter().enumerate() {
            let c = index.album_centroid(a as usize);
            let mut s1 = 0.0f64;
            let mut s2 = 0.0f64;
            for k in 0..EMBEDDING {
                let d = f64::from(c[k]) - mean[k];
                if use1 {
                    s1 += d * u1[k];
                }
                if use2 {
                    s2 += d * u2[k];
                }
            }
            xs[i] = s1 as f32;
            ys[i] = s2 as f32;
        }

        // 4. Deterministic axis sign canonicalization.
        canonicalize_axis_sign(&mut xs, &eligible, index, true);
        canonicalize_axis_sign(&mut ys, &eligible, index, false);

        // 5. [p2, p98] percentile scaling into [0.05, 0.95].
        normalize_percentile(&mut xs);
        normalize_percentile(&mut ys);

        // 6. 15-iteration adaptive spatial-grid overlap repulsion.
        repel_overlaps(&mut xs, &mut ys);

        let points: Vec<MapPoint> = eligible
            .into_iter()
            .enumerate()
            .map(|(i, album_idx)| MapPoint {
                album_idx,
                x: (xs[i].clamp(0.0, 1.0) * 65_535.0).round() as u16,
                y: (ys[i].clamp(0.0, 1.0) * 65_535.0).round() as u16,
                primary_tag: MapLabelTag::primary_for_raw(
                    index.album_mean_tags(album_idx as usize),
                ),
            })
            .collect();

        Self {
            points: Arc::from(points),
        }
    }
}

/// Top 2 eigenpairs `(lambda, eigenvector)` of symmetric `m x m` matrix `a`
/// using deterministic block-4 subspace iteration + exact symmetric Jacobi.
fn top_two_eigenpairs(a: &[f64], m: usize) -> ((f64, Vec<f64>), (f64, Vec<f64>)) {
    if m <= 4 {
        let (vals, vecs) = jacobi_symmetric(a, m);
        let first = (vals[0].max(0.0), vecs[0].clone());
        let second = if m >= 2 {
            (vals[1].max(0.0), vecs[1].clone())
        } else {
            (0.0, vec![0.0; m])
        };
        return (first, second);
    }

    let k = 4usize.min(m);
    let mut q: Vec<Vec<f64>> = (0..k)
        .map(|col| {
            (0..m)
                .map(|row| {
                    ((row + 1) as f64 * (col + 1) as f64 * 0.731_9).cos()
                        + 0.1 * ((row % (col + 2)) as f64)
                })
                .collect()
        })
        .collect();
    orthonormalize(&mut q, m);

    let mut z = vec![vec![0.0f64; m]; k];
    for _ in 0..40 {
        for col in 0..k {
            for row in 0..m {
                let mut sum = 0.0f64;
                let a_row = &a[row * m..(row + 1) * m];
                for j in 0..m {
                    sum += a_row[j] * q[col][j];
                }
                z[col][row] = sum;
            }
        }
        orthonormalize(&mut z, m);
        std::mem::swap(&mut q, &mut z);
    }

    // Solve k x k Rayleigh quotient H = Q^T A Q via exact Jacobi.
    let mut aq = vec![vec![0.0f64; m]; k];
    for col in 0..k {
        for row in 0..m {
            let mut sum = 0.0f64;
            let a_row = &a[row * m..(row + 1) * m];
            for j in 0..m {
                sum += a_row[j] * q[col][j];
            }
            aq[col][row] = sum;
        }
    }
    let mut h = vec![0.0f64; k * k];
    for i in 0..k {
        for j in i..k {
            let dot: f64 = q[i].iter().zip(&aq[j]).map(|(x, y)| x * y).sum();
            h[i * k + j] = dot;
            h[j * k + i] = dot;
        }
    }
    let (h_vals, h_vecs) = jacobi_symmetric(&h, k);

    let lift = |eig_idx: usize| -> Vec<f64> {
        let mut out = vec![0.0f64; m];
        for c in 0..k {
            let w = h_vecs[eig_idx][c];
            for r in 0..m {
                out[r] += w * q[c][r];
            }
        }
        let norm = out.iter().map(|v| v * v).sum::<f64>().sqrt();
        if norm > 1e-12 {
            for v in &mut out {
                *v /= norm;
            }
        }
        out
    };

    ((h_vals[0].max(0.0), lift(0)), (h_vals[1].max(0.0), lift(1)))
}

fn orthonormalize(cols: &mut [Vec<f64>], m: usize) {
    for i in 0..cols.len() {
        for prev in 0..i {
            let dot: f64 = cols[i].iter().zip(&cols[prev]).map(|(a, b)| a * b).sum();
            for r in 0..m {
                cols[i][r] -= dot * cols[prev][r];
            }
        }
        let norm = cols[i].iter().map(|v| v * v).sum::<f64>().sqrt();
        if norm > 1e-12 {
            for v in &mut cols[i] {
                *v /= norm;
            }
        } else {
            // Deterministic fallback basis vector orthogonal to earlier ones.
            cols[i].fill(0.0);
            cols[i][i % m] = 1.0;
            for prev in 0..i {
                let dot: f64 = cols[i].iter().zip(&cols[prev]).map(|(a, b)| a * b).sum();
                for r in 0..m {
                    cols[i][r] -= dot * cols[prev][r];
                }
            }
            let n2 = cols[i].iter().map(|v| v * v).sum::<f64>().sqrt();
            if n2 > 1e-12 {
                for v in &mut cols[i] {
                    *v /= n2;
                }
            }
        }
    }
}

/// Exact cyclic Jacobi eigensolver for tiny symmetric `k x k` (`k <= 4`) matrices.
/// Returns eigenvalues sorted descending with matching unit eigenvectors.
fn jacobi_symmetric(mat: &[f64], k: usize) -> (Vec<f64>, Vec<Vec<f64>>) {
    let mut a = mat.to_vec();
    let mut v = vec![0.0f64; k * k];
    for i in 0..k {
        v[i * k + i] = 1.0;
    }
    for _ in 0..32 {
        let mut max_off = 0.0f64;
        for p in 0..k {
            for q in (p + 1)..k {
                let apq = a[p * k + q];
                max_off = max_off.max(apq.abs());
                if apq.abs() < 1e-14 {
                    continue;
                }
                let app = a[p * k + p];
                let aqq = a[q * k + q];
                let tau = (aqq - app) / (2.0 * apq);
                let t = if tau >= 0.0 {
                    1.0 / (tau + (1.0 + tau * tau).sqrt())
                } else {
                    -1.0 / (-tau + (1.0 + tau * tau).sqrt())
                };
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = t * c;
                a[p * k + p] = app - t * apq;
                a[q * k + q] = aqq + t * apq;
                a[p * k + q] = 0.0;
                a[q * k + p] = 0.0;
                for r in 0..k {
                    if r != p && r != q {
                        let arp = a[r * k + p];
                        let arq = a[r * k + q];
                        a[r * k + p] = c * arp - s * arq;
                        a[p * k + r] = a[r * k + p];
                        a[r * k + q] = s * arp + c * arq;
                        a[q * k + r] = a[r * k + q];
                    }
                }
                for r in 0..k {
                    let vrp = v[r * k + p];
                    let vrq = v[r * k + q];
                    v[r * k + p] = c * vrp - s * vrq;
                    v[r * k + q] = s * vrp + c * vrq;
                }
            }
        }
        if max_off < 1e-13 {
            break;
        }
    }
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by(|&i, &j| {
        a[j * k + j]
            .total_cmp(&a[i * k + i])
            .then_with(|| i.cmp(&j))
    });
    let vals = order.iter().map(|&i| a[i * k + i]).collect();
    let vecs = order
        .iter()
        .map(|&col| (0..k).map(|row| v[row * k + col]).collect())
        .collect();
    (vals, vecs)
}

/// Deterministic sign canonicalization: orient X toward electronic-vs-acoustic
/// and Y toward lively-vs-calm, falling back to the earliest sorted album with
/// clear magnitude so the map never randomly mirrors across builds.
fn canonicalize_axis_sign(coords: &mut [f32], eligible: &[u32], index: &SoundIndex, is_x: bool) {
    let mut bias = 0.0f64;
    for (i, &album_idx) in eligible.iter().enumerate() {
        let raw = index.album_mean_tags(album_idx as usize);
        let weight = if is_x {
            f64::from(MapLabelTag::Electronic.raw_score(raw))
                + f64::from(MapLabelTag::Dance.raw_score(raw))
                - f64::from(MapLabelTag::Acoustic.raw_score(raw))
                - f64::from(MapLabelTag::Folk.raw_score(raw))
        } else {
            f64::from(MapLabelTag::Rock.raw_score(raw))
                + f64::from(MapLabelTag::Metal.raw_score(raw))
                + f64::from(MapLabelTag::Party.raw_score(raw))
                - f64::from(MapLabelTag::Mellow.raw_score(raw))
                - f64::from(MapLabelTag::Chill.raw_score(raw))
                - f64::from(MapLabelTag::Ambient.raw_score(raw))
        };
        bias += f64::from(coords[i]) * weight;
    }
    let flip = if bias.abs() > 1e-3 {
        bias < 0.0
    } else {
        let max_abs = coords.iter().map(|v| v.abs()).fold(0.0f32, f32::max);
        coords
            .iter()
            .find(|v| v.abs() >= 0.25 * max_abs && v.abs() > 1e-6)
            .is_some_and(|v| *v < 0.0)
    };
    if flip {
        for v in coords {
            *v = -*v;
        }
    }
}

/// Scale coordinates using `[p2, p98]` percentiles into `[0.05, 0.95]`.
fn normalize_percentile(coords: &mut [f32]) {
    if coords.is_empty() {
        return;
    }
    let mut sorted = coords.to_vec();
    sorted.sort_by(f32::total_cmp);
    let n = sorted.len();
    let (lo, hi) = if n < 10 {
        (sorted[0], sorted[n - 1])
    } else {
        let p2 = ((n - 1) as f32 * 0.02).floor() as usize;
        let p98 = ((n - 1) as f32 * 0.98).ceil() as usize;
        (sorted[p2], sorted[p98.min(n - 1)])
    };
    let span = hi - lo;
    if span <= 1e-9 {
        coords.fill(0.5);
        return;
    }
    for v in coords {
        let u = ((*v - lo) / span).clamp(0.0, 1.0);
        *v = 0.05 + 0.90 * u;
    }
}

/// 15-iteration adaptive spatial-grid overlap repulsion in `[0.03, 0.97]^2`.
/// Uses squared-distance filtering (`sqrt` only on true overlaps) and a cell
/// size matched to `r_min` (`grid_dim in 16..=128`).
fn repel_overlaps(xs: &mut [f32], ys: &mut [f32]) {
    let n = xs.len();
    if n <= 1 {
        return;
    }
    let r_min = (0.65 / (n as f32).sqrt()).clamp(0.008, 0.055);
    let r_min_sq = r_min * r_min;
    // Floor ensures `cell_size = 1 / grid_dim >= r_min`, so every overlapping
    // pair sits inside the 3 x 3 cell neighborhood (`grid_dim = 125` at 10k).
    let grid_dim = (1.0 / r_min).floor().clamp(16.0, 128.0) as usize;
    let grid_f = grid_dim as f32;
    let grid_max = grid_dim as isize - 1;
    let mut cells: Vec<Vec<usize>> = vec![Vec::new(); grid_dim * grid_dim];
    let mut dx_acc = vec![0.0f32; n];
    let mut dy_acc = vec![0.0f32; n];

    for iter in 0..REPULSION_ITERS {
        for cell in &mut cells {
            cell.clear();
        }
        for i in 0..n {
            let cx = ((xs[i] * grid_f).floor() as isize).clamp(0, grid_max) as usize;
            let cy = ((ys[i] * grid_f).floor() as isize).clamp(0, grid_max) as usize;
            cells[cy * grid_dim + cx].push(i);
        }
        dx_acc.fill(0.0);
        dy_acc.fill(0.0);
        let alpha = 0.35 * (1.0 - iter as f32 / REPULSION_ITERS as f32);

        for i in 0..n {
            let cx = ((xs[i] * grid_f).floor() as isize).clamp(0, grid_max);
            let cy = ((ys[i] * grid_f).floor() as isize).clamp(0, grid_max);
            for ny in (cy - 1).max(0)..=(cy + 1).min(grid_max) {
                for nx in (cx - 1).max(0)..=(cx + 1).min(grid_max) {
                    for &j in &cells[ny as usize * grid_dim + nx as usize] {
                        if i == j {
                            continue;
                        }
                        let dx = xs[i] - xs[j];
                        let dy = ys[i] - ys[j];
                        let d2 = dx * dx + dy * dy;
                        if d2 < r_min_sq {
                            let (ux, uy, dist) = if d2 < 1e-12 {
                                let hash = (i.wrapping_mul(2_654_435_761) ^ j) & 1023;
                                let angle = hash as f32 * TAU / 1024.0;
                                (angle.cos(), angle.sin(), 0.0)
                            } else {
                                let dist = d2.sqrt();
                                (dx / dist, dy / dist, dist)
                            };
                            let push = (r_min - dist) * 0.5 * alpha;
                            dx_acc[i] += ux * push;
                            dy_acc[i] += uy * push;
                        }
                    }
                }
            }
        }

        for i in 0..n {
            xs[i] = (xs[i] + dx_acc[i]).clamp(0.03, 0.97);
            ys[i] = (ys[i] + dy_acc[i]).clamp(0.03, 0.97);
        }
    }
}

/// Build and filter the 2D map by `allow`, pack compact parallel arrays, and
/// compute caller-visible TF-IDF region labels.
#[must_use]
pub fn project_for_caller(index: &SoundIndex, allow: &AlbumAllow) -> SoundMapProjection {
    if allow.is_empty() {
        return empty_projection(index.analysis_version());
    }
    let map = AlbumMap2D::build(index);
    project_with_map(index, &map, allow)
}

/// Filter a pre-built shared [`AlbumMap2D`] by `allow`, pack compact parallel
/// arrays, and compute caller-visible TF-IDF region labels.
#[must_use]
pub fn project_with_map(
    index: &SoundIndex,
    map: &AlbumMap2D,
    allow: &AlbumAllow,
) -> SoundMapProjection {
    if allow.is_empty() {
        return empty_projection(index.analysis_version());
    }
    let cap = map.points.len();
    let mut album_ids = Vec::with_capacity(cap);
    let mut xs = Vec::with_capacity(cap);
    let mut ys = Vec::with_capacity(cap);
    let mut primary_tags = Vec::with_capacity(cap);
    let mut curated_masks = Vec::with_capacity(cap);
    let mut artist_groups = Vec::with_capacity(cap);
    let mut track_counts = Vec::with_capacity(cap);
    let mut visible_points: Vec<MapPoint> = Vec::with_capacity(cap);
    let mut artist_remap: HashMap<u32, u32> = HashMap::new();

    for &pt in map.points.iter() {
        if !allow.allows(pt.album_idx) {
            continue;
        }
        let album = index.album(pt.album_idx);
        let next_group = artist_remap.len() as u32;
        let group = *artist_remap.entry(album.artist_idx).or_insert(next_group);
        album_ids.push(album.id.clone());
        xs.push(pt.x);
        ys.push(pt.y);
        primary_tags.push(pt.primary_tag);
        curated_masks.push(index.album_curated_mask(pt.album_idx as usize));
        artist_groups.push(group);
        track_counts.push(u16::try_from(album.analysed_count).unwrap_or(u16::MAX));
        visible_points.push(pt);
    }

    let labels = compute_region_labels(index, &visible_points);

    SoundMapProjection {
        analysis_version: index.analysis_version(),
        album_ids,
        xs,
        ys,
        primary_tags,
        curated_masks,
        artist_groups,
        track_counts,
        labels,
    }
}

fn empty_projection(analysis_version: i64) -> SoundMapProjection {
    SoundMapProjection {
        analysis_version,
        album_ids: Vec::new(),
        xs: Vec::new(),
        ys: Vec::new(),
        primary_tags: Vec::new(),
        curated_masks: Vec::new(),
        artist_groups: Vec::new(),
        track_counts: Vec::new(),
        labels: Vec::new(),
    }
}

/// Compute organic collision-culled region labels via spatial TF-IDF over ONLY
/// the caller's visible albums.
fn compute_region_labels(index: &SoundIndex, points: &[MapPoint]) -> Vec<MapRegionLabel> {
    if points.len() < 5 {
        return Vec::new();
    }
    let n = points.len() as f32;
    let mut global_sums = [0.0f32; 26];
    let mut cell_points: Vec<Vec<&MapPoint>> = vec![Vec::new(); LABEL_GRID * LABEL_GRID];

    for pt in points {
        let raw = index.album_mean_tags(pt.album_idx as usize);
        for tag in MapLabelTag::ALL {
            if tag.is_vocal_gender() {
                continue;
            }
            global_sums[usize::from(tag.index())] += f32::from(tag.raw_score(raw));
        }
        let cx =
            ((u32::from(pt.x) * LABEL_GRID as u32) / 65_536).min(LABEL_GRID as u32 - 1) as usize;
        let cy =
            ((u32::from(pt.y) * LABEL_GRID as u32) / 65_536).min(LABEL_GRID as u32 - 1) as usize;
        cell_points[cy * LABEL_GRID + cx].push(pt);
    }
    let global_mean: [f32; 26] = std::array::from_fn(|i| global_sums[i] / n);
    let min_cell_count = if points.len() < 20 { 2usize } else { 3usize };

    let mut candidates: Vec<(f32, u32, MapLabelTag, u16, u16)> = Vec::new();
    for cell in &cell_points {
        if cell.len() < min_cell_count {
            continue;
        }
        let count = cell.len() as f32;
        let mut cell_sums = [0.0f32; 26];
        for pt in cell {
            let raw = index.album_mean_tags(pt.album_idx as usize);
            for tag in MapLabelTag::ALL {
                if tag.is_vocal_gender() {
                    continue;
                }
                cell_sums[usize::from(tag.index())] += f32::from(tag.raw_score(raw));
            }
        }
        let mut best: Option<(f32, MapLabelTag)> = None;
        for tag in MapLabelTag::ALL {
            if tag.is_vocal_gender() {
                continue;
            }
            let idx = usize::from(tag.index());
            let cell_mean = cell_sums[idx] / count;
            if cell_mean < tag.min_label_score() {
                continue;
            }
            let tfidf = cell_mean * (cell_mean / (global_mean[idx] + 8.0));
            if best.is_none_or(|(s, t)| tfidf > s || (tfidf == s && tag < t)) {
                best = Some((tfidf, tag));
            }
        }
        if let Some((score, tag)) = best {
            // Weight the cell centroid by `tag.raw_score` so region labels
            // land on the core of the genre island rather than cell midpoints.
            let mut w_sum = 0.0f64;
            let mut wx = 0.0f64;
            let mut wy = 0.0f64;
            for pt in cell {
                let w = f64::from(tag.raw_score(index.album_mean_tags(pt.album_idx as usize)));
                w_sum += w;
                wx += w * f64::from(pt.x);
                wy += w * f64::from(pt.y);
            }
            let (cx, cy) = if w_sum > 0.0 {
                (
                    (wx / w_sum).round().clamp(0.0, 65_535.0) as u16,
                    (wy / w_sum).round().clamp(0.0, 65_535.0) as u16,
                )
            } else {
                let inv = 1.0 / cell.len() as f64;
                (
                    (cell.iter().map(|p| f64::from(p.x)).sum::<f64>() * inv)
                        .round()
                        .clamp(0.0, 65_535.0) as u16,
                    (cell.iter().map(|p| f64::from(p.y)).sum::<f64>() * inv)
                        .round()
                        .clamp(0.0, 65_535.0) as u16,
                )
            };
            candidates.push((score, cell.len() as u32, tag, cx, cy));
        }
    }

    candidates.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut labels: Vec<MapRegionLabel> = Vec::with_capacity(MAX_REGION_LABELS);
    let mut used_tags: HashSet<MapLabelTag> = HashSet::new();
    for (_, album_count, tag, x, y) in candidates {
        if labels.len() >= MAX_REGION_LABELS {
            break;
        }
        if used_tags.contains(&tag) {
            continue;
        }
        let collides = labels.iter().any(|existing| {
            let dx = f64::from(existing.x) - f64::from(x);
            let dy = f64::from(existing.y) - f64::from(y);
            dx.hypot(dy) < MIN_LABEL_SEPARATION
        });
        if collides {
            continue;
        }
        used_tags.insert(tag);
        labels.push(MapRegionLabel {
            tag,
            label: tag.label(),
            x,
            y,
            album_count,
        });
    }
    labels
}

/// Return album ids whose projected `(x, y)` lies inside `polygon` (ray casting).
#[must_use]
pub fn albums_in_polygon(proj: &SoundMapProjection, polygon: &[(u16, u16)]) -> Vec<String> {
    if polygon.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..proj.album_ids.len() {
        let px = f64::from(proj.xs[i]);
        let py = f64::from(proj.ys[i]);
        let mut inside = false;
        let mut j = polygon.len() - 1;
        for k in 0..polygon.len() {
            let (xi, yi) = (f64::from(polygon[k].0), f64::from(polygon[k].1));
            let (xj, yj) = (f64::from(polygon[j].0), f64::from(polygon[j].1));
            let intersects =
                ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
            if intersects {
                inside = !inside;
            }
            j = k;
        }
        if inside {
            out.push(proj.album_ids[i].clone());
        }
    }
    out
}

/// Collect up to `limit` analysed track ids belonging to `album_ids` permitted
/// by `allow`, spread across albums in disc/track order.
#[must_use]
pub fn tracks_for_albums(
    index: &SoundIndex,
    album_ids: &[String],
    allow: &AlbumAllow,
    limit: usize,
) -> Vec<String> {
    if album_ids.is_empty() || limit == 0 {
        return Vec::new();
    }
    let wanted: HashSet<u32> = album_ids
        .iter()
        .filter_map(|id| index.album_index(id))
        .filter(|&idx| allow.allows(idx))
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    index.tracks_in_albums(&wanted, limit)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::sound::tags::CuratedSoundTag;
    use crate::sound::{EMBEDDING, TAG_COUNT, sql};

    fn synth_row(
        track_id: &str,
        album_id: &str,
        artist_id: &str,
        cluster: usize,
        offset: usize,
    ) -> sql::SearchTrack {
        let mut v = vec![0.0f32; EMBEDDING];
        let base = cluster * 3;
        let jitter = (offset as f32) * 0.03;
        v[base] = 1.0 - jitter * 0.1;
        v[base + 1] = 0.2 + jitter;
        v[base + 2] = 0.1 + ((offset % 3) as f32) * 0.05;
        let mut tags = vec![5u8; TAG_COUNT];
        match cluster {
            0 => {
                tags[4] = 150; // electronic
                tags[6] = 110; // dance
            }
            1 => {
                tags[29] = 150; // acoustic
                tags[20] = 130; // folk
                tags[17] = 90; // mellow
            }
            _ => {
                tags[11] = 160; // metal
                tags[0] = 140; // rock
                tags[32] = 110; // guitar
            }
        }
        sql::SearchTrack {
            track_id: track_id.to_owned(),
            vector: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            tags,
            title: format!("Track {track_id}"),
            artist_name: format!("Artist {artist_id}"),
            artist_id: Some(artist_id.to_owned()),
            artist_canonical_name: None,
            artist_mbid: None,
            recording_mbid: None,
            album_id: album_id.to_owned(),
            album_title: format!("Album {album_id}"),
            album_artist_name: format!("Artist {artist_id}"),
            album_artist_id: artist_id.to_owned(),
            album_artist_mbid: None,
            release_group_mbid: None,
            is_various_artists: false,
            album_total_tracks: 4,
            art_missing: false,
            duration_seconds: Some(200.0),
            disc_number: 1,
            track_number: 1,
        }
    }

    #[test]
    fn map_is_deterministic_and_filters_by_album_allow() {
        let make_rows = || {
            let mut rows = Vec::new();
            for cluster in 0..3 {
                for k in 0..8 {
                    let n = cluster * 8 + k;
                    let artist = format!("ar_{}", cluster * 4 + (k / 2));
                    rows.push(synth_row(
                        &format!("tr_{n:02}"),
                        &format!("al_{n:02}"),
                        &artist,
                        cluster,
                        k,
                    ));
                }
            }
            rows
        };

        // 1. Determinism even when rows arrive in reversed order.
        let idx_fwd = SoundIndex::build_for_test(1, make_rows());
        let mut rev_rows = make_rows();
        rev_rows.reverse();
        let idx_rev = SoundIndex::build_for_test(1, rev_rows);

        let proj_fwd = project_for_caller(&idx_fwd, &AlbumAllow::Everything);
        let proj_rev = project_for_caller(&idx_rev, &AlbumAllow::Everything);
        assert_eq!(proj_fwd.album_ids.len(), 24);
        assert_eq!(proj_fwd, proj_rev, "2D map must be 100% deterministic");
        assert!(
            !proj_fwd.labels.is_empty(),
            "3-cluster map must produce TF-IDF region labels"
        );

        // Curated masks match cluster tags.
        let pos0 = proj_fwd
            .album_ids
            .iter()
            .position(|id| id == "al_00")
            .unwrap();
        assert_ne!(
            proj_fwd.curated_masks[pos0] & CuratedSoundTag::Electronic.bit(),
            0
        );

        // 2. Cloning and appending rows produces an updated map with the new album count
        //    without affecting the original immutable snapshot.
        let mut idx_cloned = idx_fwd.clone();
        idx_cloned.append_rows_for_test(vec![synth_row("tr_24", "al_24", "ar_new", 0, 9)]);
        let proj_old = project_for_caller(&idx_fwd, &AlbumAllow::Everything);
        let proj_new = project_for_caller(&idx_cloned, &AlbumAllow::Everything);
        assert_eq!(proj_old.album_ids.len(), 24);
        assert_eq!(proj_new.album_ids.len(), 25);

        // 3. AlbumAllow filtering: only visible albums, dense artist_groups (0..G),
        //    and labels strictly over visible albums.
        let visible: HashSet<String> = (0..10).map(|i| format!("al_{i:02}")).collect();
        let allow = AlbumAllow::from_album_ids(&idx_fwd, &visible);
        let filtered = project_for_caller(&idx_fwd, &allow);
        assert_eq!(filtered.album_ids.len(), 10);
        for id in &filtered.album_ids {
            assert!(visible.contains(id), "hidden album leaked: {id}");
        }
        let max_group = filtered.artist_groups.iter().copied().max().unwrap_or(0);
        let distinct_groups: HashSet<u32> = filtered.artist_groups.iter().copied().collect();
        assert_eq!(
            max_group as usize + 1,
            distinct_groups.len(),
            "artist_groups must be densely remapped 0..G per caller"
        );

        // 4. Polygon lasso selects points inside full bounding box and none inside empty corner.
        let all_box = [(0, 0), (65535, 0), (65535, 65535), (0, 65535)];
        assert_eq!(albums_in_polygon(&filtered, &all_box).len(), 10);
        let tiny_box = [(0, 0), (10, 0), (10, 10), (0, 10)];
        assert!(albums_in_polygon(&filtered, &tiny_box).is_empty());
    }

    #[test]
    fn map_excludes_vocal_gender_and_pca_ignores_single_outlier() {
        // 1. Vocal-gender scores (250) must never appear in primary_tags or region labels.
        let mut rows = Vec::new();
        for cluster in 0..3 {
            for k in 0..8 {
                let n = cluster * 8 + k;
                let mut r = synth_row(
                    &format!("v_tr_{n:02}"),
                    &format!("v_al_{n:02}"),
                    &format!("v_ar_{n:02}"),
                    cluster,
                    k,
                );
                r.tags[5] = 250; // female vocalists
                r.tags[13] = 250; // male vocalists
                rows.push(r);
            }
        }
        let idx = SoundIndex::build_for_test(1, rows);
        let proj = project_for_caller(&idx, &AlbumAllow::Everything);
        for &ptag in &proj.primary_tags {
            assert_ne!(ptag, MapLabelTag::FemaleVocals.index());
            assert_ne!(ptag, MapLabelTag::MaleVocals.index());
        }
        for label in &proj.labels {
            assert_ne!(label.tag, MapLabelTag::FemaleVocals);
            assert_ne!(label.tag, MapLabelTag::MaleVocals);
        }

        // 2. Exact 200x200 PCA is deterministic for > 200 albums even with a single
        //    orthogonal test-tone outlier and reversed input order.
        let make_big_rows = || {
            let mut big_rows = Vec::with_capacity(211);
            for cluster in 0..3 {
                for k in 0..70 {
                    let n = cluster * 70 + k;
                    big_rows.push(synth_row(
                        &format!("b_tr_{n:03}"),
                        &format!("b_al_{n:03}"),
                        &format!("b_ar_{n:03}"),
                        cluster,
                        k % 10,
                    ));
                }
            }
            let mut outlier = synth_row("b_tone", "b_al_tone", "b_ar_tone", 0, 0);
            let mut tone_vec = vec![0.0f32; EMBEDDING];
            tone_vec[199] = 1.0;
            outlier.vector = tone_vec.iter().flat_map(|x| x.to_le_bytes()).collect();
            big_rows.push(outlier);
            big_rows
        };

        let idx_a = SoundIndex::build_for_test(1, make_big_rows());
        let mut rev_big = make_big_rows();
        rev_big.reverse();
        let idx_b = SoundIndex::build_for_test(1, rev_big);
        let proj_a = project_for_caller(&idx_a, &AlbumAllow::Everything);
        let proj_b = project_for_caller(&idx_b, &AlbumAllow::Everything);
        assert_eq!(proj_a, proj_b, "PCA projection must be 100% deterministic");
        assert_eq!(proj_a.album_ids.len(), 211);

        // 3. Adaptive grid + squared-distance repulsion separates 2,500 tightly packed points
        //    cleanly inside `[0.03, 0.97]^2` without NaNs.
        let mut rx: Vec<f32> = (0..2500)
            .map(|i| 0.1 + 0.8 * ((i % 50) as f32 / 50.0))
            .collect();
        let mut ry: Vec<f32> = (0..2500)
            .map(|i| 0.1 + 0.8 * ((i / 50) as f32 / 50.0))
            .collect();
        // Force two coincident points to verify hash jitter separates them cleanly.
        rx[1] = rx[0];
        ry[1] = ry[0];
        repel_overlaps(&mut rx, &mut ry);
        assert!(
            rx.iter()
                .all(|v| v.is_finite() && (0.03..=0.97).contains(v))
        );
        assert!(
            ry.iter()
                .all(|v| v.is_finite() && (0.03..=0.97).contains(v))
        );
        assert!(
            (rx[0] - rx[1]).hypot(ry[0] - ry[1]) > 1e-4,
            "coincident points must be separated by overlap repulsion"
        );
    }
}
