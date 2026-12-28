//! Streaming mastering dynamics meters:
//! - EBU R128 Loudness Range (LRA, Tech 3342) via 30x100 ms ring buffer and
//!   0.05-LU O(1) histogram (`-70 LUFS` abs / `-20 LU` rel gate).
//! - Pleasurize / TT Dynamic Range (DR14) over unweighted 3.0 s non-overlapping
//!   blocks with the `2.0 *` AES17 factor (full-scale sine = `DR0`), O(1)
//!   second-highest peak tracking, and LFE exclusion on 5.1/7.1.
//! - ITU-R BS.1770-4 4x oversampled True Peak (dBTP) using a 65-tap Type I
//!   Kaiser-windowed sinc (`beta = 5.5`), rate scaling (`<88.2k` 4x,
//!   `88.2-96k` 2x, `>=176.4k` 1x), EOF 8-zero flush, and exact Holder
//!   L1-norm chunk skipping.

/// Minimum LRA histogram edge (EBU R128 absolute gate).
const LRA_FLOOR_LUFS: f64 = -70.0;
/// EBU Tech 3342 relative gate (distinct from integrated loudness's -10 LU).
const LRA_RELATIVE_GATE_LU: f64 = -20.0;
/// 0.05 LU per bin over `[-70.0, +20.0)` = 1,800 bins (7.2 KB fixed RAM).
const LRA_BINS: usize = 1800;
const LRA_BINS_PER_LU: f64 = 20.0;

/// Streaming EBU R128 Loudness Range (LRA) meter driven by 100 ms K-weighted
/// sub-block mean energies.
pub(crate) struct LraMeter {
    ring: [f64; 30],
    pos: usize,
    filled: usize,
    running_sum: f64,
    pushes: u64,
    hist: Box<[u32; LRA_BINS]>,
    gated_count: u64,
    gated_energy_sum: f64,
}

impl LraMeter {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            ring: [0.0; 30],
            pos: 0,
            filled: 0,
            running_sum: 0.0,
            pushes: 0,
            hist: Box::new([0u32; LRA_BINS]),
            gated_count: 0,
            gated_energy_sum: 0.0,
        }
    }

    /// Push one 100 ms K-weighted sub-block mean energy.
    pub(crate) fn push_100ms(&mut self, energy: f64) {
        if self.filled < 30 {
            self.ring[self.filled] = energy;
            self.running_sum += energy;
            self.filled += 1;
            if self.filled == 30 {
                self.pos = 0;
            }
        } else {
            self.running_sum += energy - self.ring[self.pos];
            self.ring[self.pos] = energy;
            self.pos = (self.pos + 1) % 30;
        }
        self.pushes += 1;
        // Periodically re-sum to prevent floating-point drift on long tracks.
        if self.pushes.is_multiple_of(1024) {
            self.running_sum = self.ring[..self.filled].iter().sum();
        }
        if self.filled == 30 {
            let mean_3s = self.running_sum / 30.0;
            if mean_3s > 0.0 {
                let lufs = -0.691 + 10.0 * mean_3s.log10();
                if lufs >= LRA_FLOOR_LUFS {
                    let bin = (((lufs - LRA_FLOOR_LUFS) * LRA_BINS_PER_LU).floor() as isize)
                        .clamp(0, (LRA_BINS - 1) as isize) as usize;
                    self.hist[bin] = self.hist[bin].saturating_add(1);
                    self.gated_count += 1;
                    self.gated_energy_sum += mean_3s;
                }
            }
        }
    }

    /// Conclude LRA in LU. Returns `None` for `< 3.1 s` or silence, and
    /// `Some(0.0)` for a constant-level tone.
    #[must_use]
    pub(crate) fn finish(self) -> Option<f64> {
        if self.pushes < 31 || self.gated_count < 2 || self.gated_energy_sum <= 0.0 {
            return None;
        }
        let mean_lufs = -0.691 + 10.0 * (self.gated_energy_sum / self.gated_count as f64).log10();
        let rel_gate = mean_lufs + LRA_RELATIVE_GATE_LU;
        let mut start_bin = (((rel_gate - LRA_FLOOR_LUFS) * LRA_BINS_PER_LU).floor() as isize)
            .clamp(0, (LRA_BINS - 1) as isize) as usize;
        while start_bin < LRA_BINS && bin_center(start_bin) < rel_gate {
            start_bin += 1;
        }
        let total: u64 = self.hist[start_bin..].iter().map(|&c| u64::from(c)).sum();
        if total < 2 {
            return None;
        }
        let low_rank = (0.10 * total as f64).max(1.0);
        let high_rank = (0.95 * total as f64).max(1.0);
        let mut cum = 0u64;
        let mut p10 = None;
        let mut p95 = None;
        for (offset, &count) in self.hist[start_bin..].iter().enumerate() {
            if count == 0 {
                continue;
            }
            cum += u64::from(count);
            let center = bin_center(start_bin + offset);
            if p10.is_none() && (cum as f64) >= low_rank {
                p10 = Some(center);
            }
            if p95.is_none() && (cum as f64) >= high_rank {
                p95 = Some(center);
                break;
            }
        }
        let (Some(lo), Some(hi)) = (p10, p95) else {
            return None;
        };
        Some((hi - lo).clamp(0.0, 100.0))
    }
}

#[inline]
fn bin_center(bin: usize) -> f64 {
    LRA_FLOOR_LUFS + (bin as f64 + 0.5) / LRA_BINS_PER_LU
}

/// Canonical Pleasurize / TT Dynamic Range (DR14) meter.
pub(crate) struct DrMeter {
    block_frames: usize,
    filled: usize,
    active_channels: Vec<usize>,
    channels: Vec<DrChannel>,
}

struct DrChannel {
    sum_sq: f64,
    block_peak: f32,
    block_mean_sqs: Vec<f64>,
    max1: f64,
    max2: f64,
}

impl DrMeter {
    #[must_use]
    pub(crate) fn new(rate: u32, channel_count: usize) -> Self {
        let active_channels: Vec<usize> = (0..channel_count)
            .filter(|&ch| !(ch == 3 && (channel_count == 6 || channel_count == 8)))
            .collect();
        let channels = (0..active_channels.len())
            .map(|_| DrChannel {
                sum_sq: 0.0,
                block_peak: 0.0,
                block_mean_sqs: Vec::new(),
                max1: 0.0,
                max2: 0.0,
            })
            .collect();
        Self {
            block_frames: (3 * rate as usize).max(1),
            filled: 0,
            active_channels,
            channels,
        }
    }

    /// Feed contiguous planar `f32` samples.
    pub(crate) fn feed_planar(&mut self, planar: &[Vec<f32>]) {
        let Some(total_frames) = planar.first().map(Vec::len) else {
            return;
        };
        let mut offset = 0;
        while offset < total_frames {
            let need = self.block_frames - self.filled;
            let take = need.min(total_frames - offset);
            let end = offset + take;
            for (slot, &ch_idx) in self.channels.iter_mut().zip(&self.active_channels) {
                if let Some(plane) = planar.get(ch_idx) {
                    let mut sum_sq = slot.sum_sq;
                    let mut peak = slot.block_peak;
                    for &s in &plane[offset..end] {
                        let a = s.abs();
                        if a > peak {
                            peak = a;
                        }
                        let v = f64::from(s);
                        sum_sq += v * v;
                    }
                    slot.sum_sq = sum_sq;
                    slot.block_peak = peak;
                }
            }
            self.filled += take;
            offset = end;
            if self.filled == self.block_frames {
                let denom = self.block_frames as f64;
                for slot in &mut self.channels {
                    let mean_sq = slot.sum_sq / denom;
                    slot.block_mean_sqs.push(mean_sq);
                    let peak = f64::from(slot.block_peak);
                    if peak >= slot.max1 {
                        slot.max2 = slot.max1;
                        slot.max1 = peak;
                    } else if peak > slot.max2 {
                        slot.max2 = peak;
                    }
                    slot.sum_sq = 0.0;
                    slot.block_peak = 0.0;
                }
                self.filled = 0;
            }
        }
    }

    /// Conclude DR14 score as unrounded `f64` (`None` when `< 6 s` or silent).
    #[must_use]
    pub(crate) fn finish(self) -> Option<f64> {
        let blocks = self.channels.first()?.block_mean_sqs.len();
        if blocks < 2 {
            return None;
        }
        let k = ((blocks as f64 * 0.20).floor() as usize).max(1);
        let mut dr_sum = 0.0;
        let mut dr_count = 0usize;
        for mut ch in self.channels {
            if ch.max2 <= 0.0 {
                continue;
            }
            ch.block_mean_sqs.sort_unstable_by(|a, b| b.total_cmp(a));
            let top_k_sum: f64 = ch.block_mean_sqs[..k].iter().sum();
            if top_k_sum <= 0.0 {
                continue;
            }
            // Critical 2.0 * AES17 factor: a full-scale sine reads DR0.
            let rms_20 = ((2.0 / k as f64) * top_k_sum).sqrt();
            let dr_c = 20.0 * (ch.max2 / rms_20).log10();
            if dr_c.is_finite() {
                dr_sum += dr_c.clamp(0.0, 60.0);
                dr_count += 1;
            }
        }
        (dr_count > 0).then(|| (dr_sum / dr_count as f64).clamp(0.0, 60.0))
    }
}

/// 65-tap Type I Kaiser polyphase filter (`beta = 5.5`, 16 taps/phase).
/// Phase 0 is exact identity `x[n - 8]`, Phase 2 is symmetric (8 folded MACs),
/// and Phase 3 is the exact reverse of Phase 1.
#[derive(Clone, Copy)]
struct PolyphaseKernel {
    /// Phase 1 (`p = 1/4`) taps `k = 0..16` (Phase 3 uses `k = 15..0`).
    p1: [f32; 16],
    /// Half of symmetric Phase 2 (`p = 2/4`) taps `k = 0..8`.
    p2_half: [f32; 8],
    /// Exact Holder L1 norm ceiling for 4x mode: `max(||p1||_1, ||p2||_1)`.
    l1_4x: f32,
    /// Exact Holder L1 norm ceiling for 2x mode: `||p2||_1`.
    l1_2x: f32,
}

impl PolyphaseKernel {
    fn new() -> Self {
        const BETA: f64 = 5.5;
        let denom = bessel_i0(BETA);
        let build_phase = |offset: f64| -> [f64; 16] {
            let mut taps = [0.0f64; 16];
            let mut sum = 0.0f64;
            for (k, tap) in taps.iter_mut().enumerate() {
                let d = k as f64 - 8.0 + offset;
                let u = d / 8.0;
                let w = bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) / denom;
                let sinc = if d.abs() < 1e-12 {
                    1.0
                } else {
                    let x = std::f64::consts::PI * d;
                    x.sin() / x
                };
                *tap = sinc * w;
                sum += *tap;
            }
            for tap in &mut taps {
                *tap /= sum;
            }
            taps
        };
        let p1_f64 = build_phase(0.25);
        let p2_f64 = build_phase(0.50);
        let mut p1 = [0.0f32; 16];
        for (dst, &src) in p1.iter_mut().zip(&p1_f64) {
            *dst = src as f32;
        }
        let mut p2_half = [0.0f32; 8];
        for k in 0..8 {
            p2_half[k] = p2_f64[k] as f32;
        }
        // Add a tiny 1e-5 safety margin to the L1 norm for f32 rounding so the
        // Holder skip can never miss a peak by even 1 ULP.
        let l1_p1: f32 = p1.iter().map(|v| v.abs()).sum::<f32>() + 1e-5;
        let l1_p2: f32 = 2.0 * p2_half.iter().map(|v| v.abs()).sum::<f32>() + 1e-5;
        PolyphaseKernel {
            p1,
            p2_half,
            l1_4x: l1_p1.max(l1_p2),
            l1_2x: l1_p2,
        }
    }

    fn cached() -> Self {
        thread_local! {
            static KERNEL: PolyphaseKernel = PolyphaseKernel::new();
        }
        KERNEL.with(|k| *k)
    }
}

/// Modified Bessel function of the first kind, order 0 (`I_0(x)`).
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half_x_sq = (x * 0.5) * (x * 0.5);
    for k in 1..=25 {
        term *= half_x_sq / ((k * k) as f64);
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OversampleMode {
    X4,
    X2,
    X1,
}

/// Streaming ITU-R BS.1770-4 True Peak meter.
pub(crate) struct TruePeakMeter {
    mode: OversampleMode,
    kernel: PolyphaseKernel,
    history: Vec<[f32; 15]>,
    peak: f32,
}

impl TruePeakMeter {
    #[must_use]
    pub(crate) fn new(rate: u32, channels: usize) -> Self {
        let mode = if rate < 88_200 {
            OversampleMode::X4
        } else if rate < 176_400 {
            OversampleMode::X2
        } else {
            OversampleMode::X1
        };
        Self {
            mode,
            kernel: PolyphaseKernel::cached(),
            history: vec![[0.0; 15]; channels],
            peak: 0.0,
        }
    }

    /// Feed contiguous planar `f32` samples.
    pub(crate) fn feed_planar(&mut self, planar: &[Vec<f32>]) {
        self.feed_planar_inner(planar, true);
    }

    /// Unskipped reference path (for parity tests).
    #[cfg(test)]
    pub(crate) fn feed_planar_no_skip(&mut self, planar: &[Vec<f32>]) {
        self.feed_planar_inner(planar, false);
    }

    fn feed_planar_inner(&mut self, planar: &[Vec<f32>], allow_skip: bool) {
        let kernel = &self.kernel;
        let l1 = match self.mode {
            OversampleMode::X4 => kernel.l1_4x,
            OversampleMode::X2 => kernel.l1_2x,
            OversampleMode::X1 => 1.0,
        };
        for (hist, plane) in self.history.iter_mut().zip(planar.iter()) {
            if plane.is_empty() {
                continue;
            }
            if self.mode == OversampleMode::X1 {
                for &s in plane {
                    let a = s.abs();
                    if a > self.peak {
                        self.peak = a;
                    }
                }
                continue;
            }
            // Process in 256-sample sub-chunks so the Holder L1-norm skip fires
            // per quiet sub-chunk without delaying peak updates.
            for chunk in plane.chunks(256) {
                let mut local_max = 0.0f32;
                for &s in chunk {
                    let a = s.abs();
                    if a > local_max {
                        local_max = a;
                    }
                }
                if local_max > self.peak {
                    self.peak = local_max;
                }
                if allow_skip {
                    let mut hist_max = local_max;
                    for &h in hist.iter() {
                        let a = h.abs();
                        if a > hist_max {
                            hist_max = a;
                        }
                    }
                    if hist_max * l1 <= self.peak {
                        update_history(hist, chunk);
                        continue;
                    }
                }
                self.peak = self.peak.max(eval_chunk(hist, chunk, self.mode, kernel));
            }
        }
    }

    /// Flush 8 trailing zeros per channel so the final 8 samples cross the
    /// center tap, then return `(true_peak_linear, true_peak_dbtp)`.
    #[must_use]
    pub(crate) fn finish(mut self) -> (f64, Option<f64>) {
        if self.mode != OversampleMode::X1 {
            let zeros = vec![vec![0.0f32; 8]; self.history.len()];
            self.feed_planar_inner(&zeros, true);
        }
        let linear = f64::from(self.peak);
        let dbtp = if linear > 0.0 {
            Some((20.0 * linear.log10()).clamp(-120.0, 24.0))
        } else {
            None
        };
        (linear, dbtp)
    }
}

#[inline]
fn update_history(hist: &mut [f32; 15], chunk: &[f32]) {
    let n = chunk.len();
    if n >= 15 {
        hist.copy_from_slice(&chunk[n - 15..]);
    } else {
        hist.copy_within(n..15, 0);
        hist[15 - n..].copy_from_slice(chunk);
    }
}

#[inline]
fn eval_chunk(
    hist: &mut [f32; 15],
    chunk: &[f32],
    mode: OversampleMode,
    kernel: &PolyphaseKernel,
) -> f32 {
    // Copy history + chunk into a small stack buffer (15 + 256 = 271 f32s)
    // so the inner loop has zero boundary branches.
    let mut buf = [0.0f32; 15 + 256];
    let n = chunk.len();
    buf[..15].copy_from_slice(hist);
    buf[15..15 + n].copy_from_slice(chunk);
    let mut peak = 0.0f32;
    let p1 = &kernel.p1;
    let p2 = &kernel.p2_half;
    match mode {
        OversampleMode::X4 => {
            for i in 0..n {
                // Window w[0..16] holds x[n-15], ..., x[n], so x[n-k] = w[15 - k].
                let w = &buf[i..i + 16];
                // Phase 2: symmetric 8 folded MACs.
                let mut y2 = 0.0f32;
                for k in 0..8 {
                    y2 += p2[k] * (w[15 - k] + w[k]);
                }
                peak = peak.max(y2.abs());
                // Phase 1 and Phase 3 (mirror of Phase 1).
                let mut y1 = 0.0f32;
                let mut y3 = 0.0f32;
                for k in 0..16 {
                    let s = w[15 - k];
                    y1 += p1[k] * s;
                    y3 += p1[15 - k] * s;
                }
                peak = peak.max(y1.abs()).max(y3.abs());
            }
        }
        OversampleMode::X2 => {
            for i in 0..n {
                let w = &buf[i..i + 16];
                let mut y2 = 0.0f32;
                for k in 0..8 {
                    y2 += p2[k] * (w[15 - k] + w[k]);
                }
                peak = peak.max(y2.abs());
            }
        }
        OversampleMode::X1 => {}
    }
    hist.copy_from_slice(&buf[n..n + 15]);
    peak
}
