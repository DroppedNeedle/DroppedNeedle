//! Nonlinear 12-NN local-structure 2D force layout (UMAP/PaCMAP-lite) and
//! per-album track 2D expansion around an album centroid.
//!
//! Pure Rust, zero dependencies, 100% deterministic. Starts from the exact 2D
//! PCA coordinates so global orientation stays stable while distinct sonic
//! continents separate cleanly instead of collapsing into a center PCA blob.

use std::f32::consts::TAU;

use crate::sound::index::SoundIndex;
use crate::sound::models::EMBEDDING;
use crate::sound::vectors::dot200;

/// Nearest album-centroid neighbors per node in the kNN layout graph.
const KNN_K: usize = 12;
/// Exact pairwise kNN cutoff; larger libraries use deterministic NN-Descent.
const EXACT_KNN_MAX: usize = 1200;
/// Iterations of attractive/repulsive force layout.
const FORCE_ITERS: usize = 85;
/// Deterministic repulsive negative samples per node per iteration.
const NEG_SAMPLES: usize = 5;

/// Deterministic splitmix-style mixer for negative sampling and tie-breaks.
#[inline]
fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Pairwise acoustic distance between two eligible album centroids.
#[inline]
fn album_pair_dist(index: &SoundIndex, a: u32, b: u32) -> f32 {
    let dot = dot200(
        index.album_centroid(a as usize),
        index.album_centroid(b as usize),
    );
    (1.0 - dot).max(0.0)
}

/// Insert `(dist, neighbor)` into a small fixed-size ascending neighbor list.
#[inline]
fn insert_knn(list: &mut Vec<(f32, usize)>, k: usize, dist: f32, nb: usize) -> bool {
    if list.iter().any(|&(_, existing)| existing == nb) {
        return false;
    }
    if list.len() < k {
        list.push((dist, nb));
        if list.len() == k {
            list.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        }
        return true;
    }
    if let Some(&(worst_d, worst_nb)) = list.last()
        && (dist < worst_d || (dist == worst_d && nb < worst_nb))
    {
        if let Some(slot) = list.last_mut() {
            *slot = (dist, nb);
        }
        list.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        return true;
    }
    false
}

/// Build symmetric weighted 12-NN edges `(i, j, weight)` with `i < j`.
fn build_symmetric_knn_edges(
    index: &SoundIndex,
    eligible: &[u32],
    pca_xs: &[f32],
    pca_ys: &[f32],
) -> Vec<(usize, usize, f32)> {
    let n = eligible.len();
    let k = KNN_K.min(n.saturating_sub(1));
    if k == 0 {
        return Vec::new();
    }

    let mut knn: Vec<Vec<(f32, usize)>> = (0..n).map(|_| Vec::with_capacity(k)).collect();

    if n <= EXACT_KNN_MAX {
        for i in 0..n {
            for j in (i + 1)..n {
                let d = album_pair_dist(index, eligible[i], eligible[j]);
                insert_knn(&mut knn[i], k, d, j);
                insert_knn(&mut knn[j], k, d, i);
            }
        }
        for list in &mut knn {
            list.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        }
    } else {
        // Deterministic NN-Descent seeded from 2D PCA spatial grid + strided peers,
        // tracking `is_new` so each round evaluates only `new x new` and `new x old`
        // pairs with reverse-neighbor lists capped to `k`.
        let mut knn_flagged: Vec<Vec<(f32, usize, bool)>> = knn
            .into_iter()
            .map(|list| list.into_iter().map(|(d, nb)| (d, nb, true)).collect())
            .collect();
        let grid_dim = ((n as f32).sqrt() * 0.5).clamp(16.0, 64.0) as usize;
        let mut cells: Vec<Vec<usize>> = vec![Vec::new(); grid_dim * grid_dim];
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for i in 0..n {
            min_x = min_x.min(pca_xs[i]);
            max_x = max_x.max(pca_xs[i]);
            min_y = min_y.min(pca_ys[i]);
            max_y = max_y.max(pca_ys[i]);
        }
        let span_x = (max_x - min_x).max(1e-6);
        let span_y = (max_y - min_y).max(1e-6);
        let max_c = grid_dim as isize - 1;
        let mut coords: Vec<(isize, isize)> = Vec::with_capacity(n);
        for i in 0..n {
            let cx = (((pca_xs[i] - min_x) / span_x) * grid_dim as f32)
                .floor()
                .clamp(0.0, max_c as f32) as isize;
            let cy = (((pca_ys[i] - min_y) / span_y) * grid_dim as f32)
                .floor()
                .clamp(0.0, max_c as f32) as isize;
            coords.push((cx, cy));
            cells[cy as usize * grid_dim + cx as usize].push(i);
        }

        for i in 0..n {
            let (cx, cy) = coords[i];
            let mut checked = 0usize;
            'grid: for ny in (cy - 1).max(0)..=(cy + 1).min(max_c) {
                for nx in (cx - 1).max(0)..=(cx + 1).min(max_c) {
                    for &j in &cells[ny as usize * grid_dim + nx as usize] {
                        if j == i {
                            continue;
                        }
                        let d = album_pair_dist(index, eligible[i], eligible[j]);
                        insert_knn_flagged(&mut knn_flagged[i], k, d, j);
                        checked += 1;
                        if checked >= k * 3 {
                            break 'grid;
                        }
                    }
                }
            }
            for s in 0..k {
                let h = mix64((i as u64).wrapping_mul(131) ^ (s as u64));
                let j = (h as usize) % n;
                if j != i {
                    let d = album_pair_dist(index, eligible[i], eligible[j]);
                    insert_knn_flagged(&mut knn_flagged[i], k, d, j);
                }
            }
            knn_flagged[i].sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        }

        // Up to 5 deterministic NN-Descent refinement rounds using `is_new` flags.
        for _round in 0..5 {
            let mut new_fwd: Vec<Vec<usize>> = (0..n).map(|_| Vec::with_capacity(k)).collect();
            let mut old_fwd: Vec<Vec<usize>> = (0..n).map(|_| Vec::with_capacity(k)).collect();
            let mut new_rev: Vec<Vec<usize>> = vec![Vec::new(); n];
            let mut old_rev: Vec<Vec<usize>> = vec![Vec::new(); n];

            for i in 0..n {
                for entry in &mut knn_flagged[i] {
                    let nb = entry.1;
                    if entry.2 {
                        entry.2 = false;
                        new_fwd[i].push(nb);
                        if new_rev[nb].len() < k {
                            new_rev[nb].push(i);
                        }
                    } else {
                        old_fwd[i].push(nb);
                        if old_rev[nb].len() < k {
                            old_rev[nb].push(i);
                        }
                    }
                }
            }

            let mut updates = 0usize;
            for i in 0..n {
                let mut new_pool: Vec<usize> = Vec::with_capacity(k * 2);
                for &u in &new_fwd[i] {
                    if !new_pool.contains(&u) {
                        new_pool.push(u);
                    }
                }
                for &u in &new_rev[i] {
                    if !new_pool.contains(&u) {
                        new_pool.push(u);
                    }
                }
                if new_pool.is_empty() {
                    continue;
                }
                let mut old_pool: Vec<usize> = Vec::with_capacity(k * 2);
                for &u in &old_fwd[i] {
                    if !new_pool.contains(&u) && !old_pool.contains(&u) {
                        old_pool.push(u);
                    }
                }
                for &u in &old_rev[i] {
                    if !new_pool.contains(&u) && !old_pool.contains(&u) {
                        old_pool.push(u);
                    }
                }

                // `new x new` pairs
                for a_idx in 0..new_pool.len() {
                    let u = new_pool[a_idx];
                    for &v in new_pool.iter().skip(a_idx + 1) {
                        if u == v {
                            continue;
                        }
                        let d = album_pair_dist(index, eligible[u], eligible[v]);
                        if insert_knn_flagged(&mut knn_flagged[u], k, d, v) {
                            updates += 1;
                        }
                        if insert_knn_flagged(&mut knn_flagged[v], k, d, u) {
                            updates += 1;
                        }
                    }
                    // `new x old` pairs
                    for &v in &old_pool {
                        if u == v {
                            continue;
                        }
                        let d = album_pair_dist(index, eligible[u], eligible[v]);
                        if insert_knn_flagged(&mut knn_flagged[u], k, d, v) {
                            updates += 1;
                        }
                        if insert_knn_flagged(&mut knn_flagged[v], k, d, u) {
                            updates += 1;
                        }
                    }
                }
            }
            if updates < n / 20 {
                break;
            }
        }

        knn = knn_flagged
            .into_iter()
            .map(|mut list| {
                list.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                list.into_iter().map(|(d, nb, _)| (d, nb)).collect()
            })
            .collect();
    }

    // Symmetrize into undirected edges `(min, max, weight)` with local sigma scaling.
    let sigmas: Vec<f32> = knn
        .iter()
        .map(|list| {
            if list.is_empty() {
                0.15
            } else {
                let mean: f32 = list.iter().map(|(d, _)| *d).sum::<f32>() / list.len() as f32;
                mean.max(0.025)
            }
        })
        .collect();

    let mut raw_edges: Vec<(usize, usize, f32)> = Vec::with_capacity(n * k);
    for (i, list) in knn.iter().enumerate() {
        let sigma = sigmas[i];
        let rho = list.first().map_or(0.0, |(d, _)| *d);
        for &(d, j) in list {
            let w = (-((d - rho).max(0.0)) / sigma).exp().clamp(0.15, 1.0);
            let (u, v) = if i < j { (i, j) } else { (j, i) };
            raw_edges.push((u, v, w));
        }
    }
    raw_edges.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut edges: Vec<(usize, usize, f32)> = Vec::with_capacity(raw_edges.len());
    for (u, v, w) in raw_edges {
        if let Some(last) = edges.last_mut()
            && last.0 == u
            && last.1 == v
        {
            // Fuzzy set union: w_u + w_v - w_u * w_v (stronger for mutual neighbors).
            last.2 = (last.2 + w - last.2 * w).clamp(0.15, 1.0);
        } else {
            edges.push((u, v, w));
        }
    }
    edges
}

/// Refine PCA-seeded 2D coordinates `(xs, ys)` with 85 deterministic iterations
/// of attractive/repulsive kNN force layout (UMAP/PaCMAP-lite) so distinct
/// sonic continents separate cleanly instead of forming a dense PCA center blob.
pub(super) fn refine_nonlinear_2d(
    index: &SoundIndex,
    eligible: &[u32],
    xs: &mut [f32],
    ys: &mut [f32],
) {
    let n = eligible.len();
    if n < 6 {
        return;
    }

    let edges = build_symmetric_knn_edges(index, eligible, xs, ys);
    if edges.is_empty() {
        return;
    }

    // Center and scale initial PCA coordinates to `[-1.0, 1.0]` so force
    // parameters stay scale-invariant across libraries.
    let inv_n = 1.0 / n as f32;
    let mx: f32 = xs.iter().sum::<f32>() * inv_n;
    let my: f32 = ys.iter().sum::<f32>() * inv_n;
    let mut scale = 0.0f32;
    for i in 0..n {
        xs[i] -= mx;
        ys[i] -= my;
        scale = scale.max(xs[i].abs()).max(ys[i].abs());
    }
    if scale > 1e-6 {
        let inv_s = 1.0 / scale;
        for i in 0..n {
            xs[i] *= inv_s;
            ys[i] *= inv_s;
        }
    }

    let mut fx = vec![0.0f32; n];
    let mut fy = vec![0.0f32; n];
    let a = 1.6f32;
    let b = 1.0f32;

    for iter in 0..FORCE_ITERS {
        fx.fill(0.0);
        fy.fill(0.0);
        let progress = iter as f32 / FORCE_ITERS as f32;
        let lr = 0.55 * (1.0 - progress).max(0.06);
        let step_cap = 0.14 * lr + 0.02;

        // 1. Attractive pull along kNN edges (stronger between mutual neighbors).
        for &(u, v, w) in &edges {
            let dx = xs[u] - xs[v];
            let dy = ys[u] - ys[v];
            let d2 = dx * dx + dy * dy;
            if d2 < 1e-10 {
                continue;
            }
            let coeff = (-2.0 * a * w * lr) / (1.0 + a * d2);
            let gx = (coeff * dx).clamp(-step_cap, step_cap);
            let gy = (coeff * dy).clamp(-step_cap, step_cap);
            fx[u] += gx;
            fy[u] += gy;
            fx[v] -= gx;
            fy[v] -= gy;
        }

        // 2. Deterministic negative-sample repulsion separating non-neighbor continents.
        let iter_salt = (iter as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        for i in 0..n {
            for s in 0..NEG_SAMPLES {
                let h = mix64(iter_salt ^ ((i as u64) << 8) ^ (s as u64));
                let j = (h as usize) % n;
                if j == i {
                    continue;
                }
                let dx = xs[i] - xs[j];
                let dy = ys[i] - ys[j];
                let d2 = dx * dx + dy * dy;
                let (ux, uy, rep) = if d2 < 1e-10 {
                    let angle = (h & 1023) as f32 * TAU / 1024.0;
                    (angle.cos(), angle.sin(), 0.25 * lr)
                } else {
                    let coeff = (2.0 * b * lr) / ((0.008 + d2) * (1.0 + a * d2));
                    (dx, dy, coeff)
                };
                let gx = (rep * ux).clamp(-step_cap, step_cap);
                let gy = (rep * uy).clamp(-step_cap, step_cap);
                fx[i] += gx;
                fy[i] += gy;
                fx[j] -= gx;
                fy[j] -= gy;
            }
        }

        // 3. Synchronous update with light centering gravity to keep islands compact.
        let gravity = 0.015 * lr;
        for i in 0..n {
            xs[i] = (xs[i] + fx[i] - gravity * xs[i]).clamp(-4.0, 4.0);
            ys[i] = (ys[i] + fy[i] - gravity * ys[i]).clamp(-4.0, 4.0);
        }
    }
}

/// Compute local 2D offsets `(track_id, dx, dy)` in `[-1.0, 1.0]` for every
/// analysed track on `album_idx`, projected around the album's centroid via
/// local 2D PCA over track residuals. Runs in O(k) using CSR `album_track_indices`.
#[must_use]
pub fn album_track_offsets(index: &SoundIndex, album_idx: u32) -> Vec<(String, f32, f32)> {
    let mut positions: Vec<usize> = index
        .album_track_indices(album_idx)
        .iter()
        .map(|&p| p as usize)
        .collect();
    if positions.is_empty() {
        return Vec::new();
    }
    let tracks = index.tracks();
    positions.sort_by(|&a, &b| {
        let ta = &tracks[a];
        let tb = &tracks[b];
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
        let na = if ta.track_number == 0 {
            u16::MAX
        } else {
            ta.track_number
        };
        let nb = if tb.track_number == 0 {
            u16::MAX
        } else {
            tb.track_number
        };
        da.cmp(&db)
            .then_with(|| na.cmp(&nb))
            .then_with(|| ta.track_id.cmp(&tb.track_id))
    });

    let k = positions.len();
    if k == 1 {
        return vec![(tracks[positions[0]].track_id.to_string(), 0.0, 0.0)];
    }
    if k == 2 {
        return vec![
            (tracks[positions[0]].track_id.to_string(), -0.6, 0.0),
            (tracks[positions[1]].track_id.to_string(), 0.6, 0.0),
        ];
    }

    let centroid = index.album_centroid(album_idx as usize);
    let mut max_r = 0.0f32;
    let mut raw_xy: Vec<(f32, f32)> = Vec::with_capacity(k);

    if k <= EMBEDDING {
        // Small `k x k` Gram matrix `R R^T` (`<= 320 KB`); top-2 eigenvectors give exact local 2D PCA.
        let residuals: Vec<[f32; EMBEDDING]> = positions
            .iter()
            .map(|&pos| {
                let v = index.vector(pos);
                std::array::from_fn(|d| v[d] - centroid[d])
            })
            .collect();
        let mut gram = vec![0.0f64; k * k];
        for i in 0..k {
            for j in i..k {
                let g = f64::from(dot200(&residuals[i], &residuals[j]));
                gram[i * k + j] = g;
                gram[j * k + i] = g;
            }
        }
        let (ev1, ev2) = power_top_two(&gram, k);
        for i in 0..k {
            let x = ev1[i] as f32;
            let y = ev2[i] as f32;
            max_r = max_r.max(x.hypot(y));
            raw_xy.push((x, y));
        }
    } else {
        // Large albums (`k > 200`): build fixed `200 x 200` covariance `R^T R`
        // (`<= 320 KB`, O(k) memory and time) instead of a dense `k x k` Gram matrix.
        let mut cov = vec![0.0f64; EMBEDDING * EMBEDDING];
        let mut r_buf = [0.0f64; EMBEDDING];
        for &pos in &positions {
            let v = index.vector(pos);
            for d in 0..EMBEDDING {
                r_buf[d] = f64::from(v[d] - centroid[d]);
            }
            for a in 0..EMBEDDING {
                let ra = r_buf[a];
                let row_a = &mut cov[a * EMBEDDING..(a + 1) * EMBEDDING];
                for b in a..EMBEDDING {
                    row_a[b] += ra * r_buf[b];
                }
            }
        }
        for a in 0..EMBEDDING {
            for b in (a + 1)..EMBEDDING {
                cov[b * EMBEDDING + a] = cov[a * EMBEDDING + b];
            }
        }
        let (_, u1) = power_unit_top_two(&cov, EMBEDDING);
        let (u1, u2) = u1;
        for &pos in &positions {
            let v = index.vector(pos);
            let mut x = 0.0f64;
            let mut y = 0.0f64;
            for d in 0..EMBEDDING {
                let rd = f64::from(v[d] - centroid[d]);
                x += rd * u1[d];
                y += rd * u2[d];
            }
            let xf = x as f32;
            let yf = y as f32;
            max_r = max_r.max(xf.hypot(yf));
            raw_xy.push((xf, yf));
        }
    }

    if max_r <= 1e-5 {
        // Identical track vectors: arrange cleanly on a deterministic ring.
        return positions
            .into_iter()
            .enumerate()
            .map(|(i, pos)| {
                let angle = i as f32 * TAU / k as f32;
                (
                    tracks[pos].track_id.to_string(),
                    0.75 * angle.cos(),
                    0.75 * angle.sin(),
                )
            })
            .collect();
    }

    let inv_r = 0.9 / max_r;
    positions
        .into_iter()
        .zip(raw_xy)
        .map(|(pos, (x, y))| (tracks[pos].track_id.to_string(), x * inv_r, y * inv_r))
        .collect()
}

/// Insert `(dist, nb, true)` into a bounded top-`k` NN-Descent list, returning
/// `true` iff the list improved.
fn insert_knn_flagged(list: &mut Vec<(f32, usize, bool)>, k: usize, dist: f32, nb: usize) -> bool {
    if list.iter().any(|&(_, existing, _)| existing == nb) {
        return false;
    }
    if list.len() < k {
        list.push((dist, nb, true));
        return true;
    }
    if let Some((worst_idx, &(worst_d, worst_nb, _))) = list
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        && (dist < worst_d || (dist == worst_d && nb < worst_nb))
    {
        list[worst_idx] = (dist, nb, true);
        return true;
    }
    false
}

/// Top 2 unit eigenvectors `(u1, u2)` of a symmetric `d x d` covariance matrix.
fn power_unit_top_two(cov: &[f64], d: usize) -> ((f64, f64), (Vec<f64>, Vec<f64>)) {
    let mut v1: Vec<f64> = (0..d).map(|i| ((i + 1) as f64 * 0.713).cos()).collect();
    let (lam1, u1) = power_one(cov, d, &mut v1, None);
    let mut v2: Vec<f64> = (0..d).map(|i| ((i + 1) as f64 * 1.371).sin()).collect();
    let (lam2, u2) = power_one(cov, d, &mut v2, Some(&u1));
    ((lam1, lam2), (u1, u2))
}

/// Top 2 eigenvectors scaled by `sqrt(lambda)` for a small symmetric `k x k` matrix.
fn power_top_two(gram: &[f64], k: usize) -> (Vec<f64>, Vec<f64>) {
    let mut v1: Vec<f64> = (0..k).map(|i| ((i + 1) as f64 * 0.713).cos()).collect();
    let (lam1, v1) = power_one(gram, k, &mut v1, None);
    let mut v2: Vec<f64> = (0..k).map(|i| ((i + 1) as f64 * 1.371).sin()).collect();
    let (lam2, v2) = power_one(gram, k, &mut v2, Some(&v1));
    let s1 = lam1.max(0.0).sqrt();
    let s2 = lam2.max(0.0).sqrt();
    (
        v1.into_iter().map(|x| x * s1).collect(),
        v2.into_iter().map(|x| x * s2).collect(),
    )
}

fn power_one(gram: &[f64], k: usize, v: &mut [f64], orth: Option<&[f64]>) -> (f64, Vec<f64>) {
    let mut cur = v.to_vec();
    let mut next = vec![0.0f64; k];
    for _ in 0..24 {
        if let Some(o) = orth {
            let dot: f64 = cur.iter().zip(o).map(|(a, b)| a * b).sum();
            for i in 0..k {
                cur[i] -= dot * o[i];
            }
        }
        let norm = cur.iter().map(|x| x * x).sum::<f64>().sqrt();
        if norm <= 1e-12 {
            return (0.0, vec![0.0; k]);
        }
        for x in &mut cur {
            *x /= norm;
        }
        for r in 0..k {
            let mut sum = 0.0;
            let row = &gram[r * k..(r + 1) * k];
            for c in 0..k {
                sum += row[c] * cur[c];
            }
            next[r] = sum;
        }
        if let Some(o) = orth {
            let dot: f64 = next.iter().zip(o).map(|(a, b)| a * b).sum();
            for i in 0..k {
                next[i] -= dot * o[i];
            }
        }
        let n2 = next.iter().map(|x| x * x).sum::<f64>().sqrt();
        if n2 <= 1e-12 {
            return (0.0, vec![0.0; k]);
        }
        for i in 0..k {
            cur[i] = next[i] / n2;
        }
    }
    // Canonicalize sign by largest magnitude component.
    if let Some((_, &max_val)) = cur
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
        && max_val < 0.0
    {
        for x in &mut cur {
            *x = -*x;
        }
    }
    let mut lam = 0.0;
    for r in 0..k {
        let mut sum = 0.0;
        let row = &gram[r * k..(r + 1) * k];
        for c in 0..k {
            sum += row[c] * cur[c];
        }
        lam += cur[r] * sum;
    }
    (lam.max(0.0), cur)
}
