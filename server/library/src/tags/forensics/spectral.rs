//! Sparse 4096-point spectral cutoff and fake-FLAC analysis.
//!
//! Runs only on lossless streams at `>= 44.1 kHz`. Uses a precomputed 4-term
//! Blackman-Harris window (-92 dB sidelobes), alternates non-LFE channels per
//! window to avoid stereo phase cancellation, samples with adaptive sparse
//! strides (`0.75 s -> 1.5 s -> 3.0 s`) and a `-50 dBFS` RMS pre-skip, keeps
//! at most 128 frames in a min-heap ranked by `6-12 kHz` energy, and aggregates
//! each of 68 frequency bands by its 85th percentile.
//!
//! `Suspect` (`LikelyLossy`) searches strictly `14.50..=19.25 kHz` so 44.1/48
//! kHz CD mastering brickwalls (`20-21.5 kHz`) are never false-flagged.
//! `UpsampledHires` (`>= 88.2 kHz`, `19.75..=24.50 kHz`) is a distinct verdict
//! and is DSD-safe via the `-102 dBFS/bin` stopband ceiling.

#[cfg(feature = "spectral-forensics")]
use std::cmp::Ordering;
#[cfg(feature = "spectral-forensics")]
use std::collections::BinaryHeap;
#[cfg(feature = "spectral-forensics")]
use std::sync::Arc;

use super::TranscodeVerdict;
use crate::tags::probe::StreamMeta;

#[cfg(feature = "spectral-forensics")]
const FFT_SIZE: usize = 4096;
#[cfg(feature = "spectral-forensics")]
const FFT_BINS: usize = FFT_SIZE / 2 + 1;
#[cfg(feature = "spectral-forensics")]
const NUM_BANDS: usize = 68;
#[cfg(feature = "spectral-forensics")]
const HEAP_CAP: usize = 128;
#[cfg(feature = "spectral-forensics")]
const MIN_ACTIVE_FRAMES: usize = 8;
/// `-50 dBFS` RMS pre-skip (`10^(-50/10) = 1e-5`).
#[cfg(feature = "spectral-forensics")]
const RMS_SKIP_MEAN_SQ: f32 = 1e-5;
#[cfg(feature = "spectral-forensics")]
const FLOOR_DB: f32 = -180.0;

/// Full per-track spectral analysis outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct SpectralResult {
    pub verdict: Option<TranscodeVerdict>,
    pub cutoff_hz: Option<i64>,
    pub confidence: Option<f64>,
    /// Cliff drop in dB (present when a cliff was detected; used by album consensus).
    pub cliff_drop_db: Option<f64>,
    /// Pre-cliff energy in dBFS/bin (present when a cliff was detected).
    pub pre_cliff_db: Option<f64>,
}

impl SpectralResult {
    #[must_use]
    pub const fn not_applicable() -> Self {
        Self {
            verdict: None,
            cutoff_hz: None,
            confidence: None,
            cliff_drop_db: None,
            pre_cliff_db: None,
        }
    }

    #[must_use]
    pub const fn inconclusive() -> Self {
        Self {
            verdict: Some(TranscodeVerdict::Inconclusive),
            cutoff_hz: None,
            confidence: None,
            cliff_drop_db: None,
            pre_cliff_db: None,
        }
    }
}

/// Album-level consensus over per-track spectral results for Acquire's landing gate.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumTranscodeConsensus {
    pub suspect: bool,
    pub flagged_tracks: usize,
    pub decided_tracks: usize,
    pub median_cutoff_hz: Option<i64>,
    pub confidence: Option<f64>,
}

/// Evaluate album-level transcode consensus from per-track spectral outcomes.
///
/// Rules:
/// - Ignore `None` (lossy/unsupported) and `Inconclusive` tracks when counting
///   decided tracks.
/// - Single flagged track triggers only when `decided_tracks == 1` AND the
///   stricter single-track criteria hold (`drop >= 28 dB`, `E_below >= -78`,
///   `cutoff <= 17.5 kHz`).
/// - Multi-track albums require `flagged >= 2`, `flagged / decided >= 70%`,
///   and `>= 70%` of flagged cutoffs clustered within `+-1,500 Hz` of median.
#[must_use]
pub fn album_transcode_consensus(tracks: &[SpectralResult]) -> AlbumTranscodeConsensus {
    let mut decided = 0usize;
    let mut flagged: Vec<&SpectralResult> = Vec::new();
    for t in tracks {
        match t.verdict {
            Some(TranscodeVerdict::Suspect) => {
                decided += 1;
                flagged.push(t);
            }
            Some(TranscodeVerdict::Clean | TranscodeVerdict::UpsampledHires) => {
                decided += 1;
            }
            Some(TranscodeVerdict::Inconclusive) | None => {}
        }
    }
    if flagged.is_empty() || decided == 0 {
        return AlbumTranscodeConsensus {
            suspect: false,
            flagged_tracks: 0,
            decided_tracks: decided,
            median_cutoff_hz: None,
            confidence: None,
        };
    }

    let mut cutoffs: Vec<i64> = flagged.iter().filter_map(|t| t.cutoff_hz).collect();
    cutoffs.sort_unstable();
    let median_cutoff = if cutoffs.is_empty() {
        None
    } else {
        let mid = cutoffs.len() / 2;
        if cutoffs.len() % 2 == 1 {
            Some(cutoffs[mid])
        } else {
            Some((cutoffs[mid - 1] + cutoffs[mid]) / 2)
        }
    };
    let mean_conf = {
        let vals: Vec<f64> = flagged.iter().filter_map(|t| t.confidence).collect();
        (!vals.is_empty()).then(|| vals.iter().sum::<f64>() / vals.len() as f64)
    };

    if flagged.len() == 1 {
        let strict_single = decided == 1
            && flagged[0].cliff_drop_db.is_some_and(|d| d >= 28.0)
            && flagged[0].pre_cliff_db.is_some_and(|e| e >= -78.0)
            && flagged[0].cutoff_hz.is_some_and(|hz| hz <= 17_500);
        return AlbumTranscodeConsensus {
            suspect: strict_single,
            flagged_tracks: 1,
            decided_tracks: decided,
            median_cutoff_hz: median_cutoff,
            confidence: mean_conf,
        };
    }

    let ratio_ok = (flagged.len() * 100) >= (decided * 70);
    let cluster_ok = match median_cutoff {
        Some(med) if !cutoffs.is_empty() => {
            let clustered = cutoffs
                .iter()
                .filter(|&&hz| (hz - med).abs() <= 1_500)
                .count();
            (clustered * 100) >= (cutoffs.len() * 70)
        }
        _ => false,
    };

    AlbumTranscodeConsensus {
        suspect: flagged.len() >= 2 && ratio_ok && cluster_ok,
        flagged_tracks: flagged.len(),
        decided_tracks: decided,
        median_cutoff_hz: median_cutoff,
        confidence: mean_conf,
    }
}

#[cfg(feature = "spectral-forensics")]
struct FftResources {
    plan: Arc<dyn realfft::RealToComplex<f32>>,
    window: Vec<f32>,
    /// `4.0 / (sum(w)^2)` so a full-scale sine yields `P[k] = 1.0` (`0 dBFS`).
    norm_factor: f64,
}

#[cfg(feature = "spectral-forensics")]
impl FftResources {
    fn new() -> Self {
        let mut planner = realfft::RealFftPlanner::<f32>::new();
        let plan = planner.plan_fft_forward(FFT_SIZE);
        let mut window = vec![0.0f32; FFT_SIZE];
        let mut sum_w = 0.0f64;
        let denom = (FFT_SIZE - 1) as f64;
        for (n, slot) in window.iter_mut().enumerate() {
            let phase = 2.0 * std::f64::consts::PI * n as f64 / denom;
            let w = 0.35875 - 0.48829 * phase.cos() + 0.14128 * (2.0 * phase).cos()
                - 0.01168 * (3.0 * phase).cos();
            *slot = w as f32;
            sum_w += w;
        }
        Self {
            plan,
            window,
            norm_factor: 4.0 / (sum_w * sum_w),
        }
    }

    fn cached() -> Arc<Self> {
        thread_local! {
            static RESOURCES: Arc<FftResources> = Arc::new(FftResources::new());
        }
        RESOURCES.with(Arc::clone)
    }
}

/// Band definition: `[f_lo, f_hi)` in Hz.
#[cfg(feature = "spectral-forensics")]
fn band_edges_hz(band: usize) -> (f64, f64) {
    if band < 8 {
        let lo = 4_000.0 + band as f64 * 1_000.0;
        (lo, lo + 1_000.0)
    } else if band < 56 {
        let lo = 12_000.0 + (band - 8) as f64 * 250.0;
        (lo, lo + 250.0)
    } else {
        let lo = 24_000.0 + (band - 56) as f64 * 2_000.0;
        (lo, lo + 2_000.0)
    }
}

#[cfg(feature = "spectral-forensics")]
struct ScoredFrame {
    score_6_12k: f32,
    bands: [f32; NUM_BANDS],
}

#[cfg(feature = "spectral-forensics")]
impl PartialEq for ScoredFrame {
    fn eq(&self, other: &Self) -> bool {
        self.score_6_12k.to_bits() == other.score_6_12k.to_bits()
    }
}

#[cfg(feature = "spectral-forensics")]
impl Eq for ScoredFrame {}

/// Reverse ordering so `BinaryHeap<ScoredFrame>` acts as a min-heap by `score_6_12k`.
#[cfg(feature = "spectral-forensics")]
impl PartialOrd for ScoredFrame {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(feature = "spectral-forensics")]
impl Ord for ScoredFrame {
    fn cmp(&self, other: &Self) -> Ordering {
        other.score_6_12k.total_cmp(&self.score_6_12k)
    }
}

#[cfg(feature = "spectral-forensics")]
enum CaptureState {
    Skipping { remaining: usize },
    Collecting { ch_idx: usize, filled: usize },
}

/// Streaming sparse spectral cutoff sink.
#[cfg(feature = "spectral-forensics")]
pub(crate) struct SpectralSink {
    inner: SpectralState,
}

#[cfg(feature = "spectral-forensics")]
enum SpectralState {
    Inactive,
    Active(Box<ActiveSpectral>),
}

#[cfg(feature = "spectral-forensics")]
struct ActiveSpectral {
    sample_rate: u32,
    active_channels: Vec<usize>,
    next_channel_pos: usize,
    band_bins: [(usize, usize); NUM_BANDS],
    band_valid: [bool; NUM_BANDS],
    state: CaptureState,
    window_buf: Vec<f32>,
    fft: Arc<FftResources>,
    fft_in: Vec<f32>,
    fft_out: Vec<realfft::num_complex::Complex<f32>>,
    fft_scratch: Vec<realfft::num_complex::Complex<f32>>,
    windows_considered: usize,
    total_active_frames: usize,
    heap: BinaryHeap<ScoredFrame>,
}

#[cfg(feature = "spectral-forensics")]
impl SpectralSink {
    #[must_use]
    pub(crate) fn new(meta: &StreamMeta) -> Self {
        let active = meta.is_lossless() && meta.sample_rate >= 44_100 && meta.channels > 0;
        if !active {
            return Self {
                inner: SpectralState::Inactive,
            };
        }
        let sample_rate = meta.sample_rate;
        let channels = meta.channels as usize;
        let mut active_channels: Vec<usize> = (0..channels)
            .filter(|&c| !((channels == 6 || channels == 8) && c == 3))
            .collect();
        if active_channels.is_empty() {
            active_channels.push(0);
        }

        let mut band_bins = [(0usize, 0usize); NUM_BANDS];
        let mut band_valid = [false; NUM_BANDS];
        let nyquist = f64::from(sample_rate) * 0.5;
        let bin_hz = f64::from(sample_rate) / FFT_SIZE as f64;
        for b in 0..NUM_BANDS {
            let (f_lo, f_hi) = band_edges_hz(b);
            if f_hi > nyquist + 1.0 {
                continue;
            }
            let lo = ((f_lo / bin_hz).ceil() as usize).clamp(1, FFT_BINS - 1);
            let hi = ((f_hi / bin_hz).floor() as usize)
                .saturating_add(1)
                .clamp(lo, FFT_BINS);
            if hi > lo {
                band_bins[b] = (lo, hi);
                band_valid[b] = true;
            }
        }

        let fft = FftResources::cached();
        let fft_out = fft.plan.make_output_vec();
        let fft_scratch = fft.plan.make_scratch_vec();
        let next_channel_pos = 1 % active_channels.len();
        let first_ch = active_channels[0];

        Self {
            inner: SpectralState::Active(Box::new(ActiveSpectral {
                sample_rate,
                active_channels,
                next_channel_pos,
                band_bins,
                band_valid,
                state: CaptureState::Collecting {
                    ch_idx: first_ch,
                    filled: 0,
                },
                window_buf: vec![0.0f32; FFT_SIZE],
                fft,
                fft_in: vec![0.0f32; FFT_SIZE],
                fft_out,
                fft_scratch,
                windows_considered: 0,
                total_active_frames: 0,
                heap: BinaryHeap::with_capacity(HEAP_CAP + 1),
            })),
        }
    }

    /// Feed contiguous planar `f32` samples.
    pub(crate) fn feed_planar(&mut self, planar: &[Vec<f32>]) {
        if let SpectralState::Active(active) = &mut self.inner {
            active.feed_planar(planar);
        }
    }

    /// Conclude spectral analysis.
    #[must_use]
    pub(crate) fn finish(self) -> SpectralResult {
        match self.inner {
            SpectralState::Inactive => SpectralResult::not_applicable(),
            SpectralState::Active(active) => active.finish(),
        }
    }
}

#[cfg(feature = "spectral-forensics")]
impl ActiveSpectral {
    fn stride_frames(&self) -> usize {
        let rate = self.sample_rate as usize;
        let stride = if self.windows_considered < 400 {
            (rate * 3) / 4
        } else if self.windows_considered < 800 {
            (rate * 3) / 2
        } else {
            rate * 3
        };
        stride.max(FFT_SIZE)
    }

    fn feed_planar(&mut self, planar: &[Vec<f32>]) {
        if self.active_channels.is_empty() {
            return;
        }
        let Some(frames) = planar.first().map(Vec::len) else {
            return;
        };
        if frames == 0 {
            return;
        }

        let mut offset = 0usize;
        while offset < frames {
            match self.state {
                CaptureState::Skipping { remaining } => {
                    let skip = remaining.min(frames - offset);
                    offset += skip;
                    if skip == remaining {
                        let ch_idx = self.active_channels[self.next_channel_pos];
                        self.next_channel_pos =
                            (self.next_channel_pos + 1) % self.active_channels.len();
                        self.state = CaptureState::Collecting { ch_idx, filled: 0 };
                    } else {
                        self.state = CaptureState::Skipping {
                            remaining: remaining - skip,
                        };
                    }
                }
                CaptureState::Collecting { ch_idx, filled } => {
                    let Some(plane) = planar.get(ch_idx) else {
                        return;
                    };
                    let need = FFT_SIZE - filled;
                    let take = need.min(frames - offset);
                    self.window_buf[filled..filled + take]
                        .copy_from_slice(&plane[offset..offset + take]);
                    offset += take;
                    let new_filled = filled + take;
                    if new_filled == FFT_SIZE {
                        self.process_window();
                        let stride = self.stride_frames();
                        let skip_after = stride.saturating_sub(FFT_SIZE);
                        if skip_after == 0 {
                            let next_ch = self.active_channels[self.next_channel_pos];
                            self.next_channel_pos =
                                (self.next_channel_pos + 1) % self.active_channels.len();
                            self.state = CaptureState::Collecting {
                                ch_idx: next_ch,
                                filled: 0,
                            };
                        } else {
                            self.state = CaptureState::Skipping {
                                remaining: skip_after,
                            };
                        }
                    } else {
                        self.state = CaptureState::Collecting {
                            ch_idx,
                            filled: new_filled,
                        };
                    }
                }
            }
        }
    }

    fn process_window(&mut self) {
        self.windows_considered += 1;
        let sum_sq: f32 = self.window_buf.iter().map(|&s| s * s).sum();
        if sum_sq / (FFT_SIZE as f32) < RMS_SKIP_MEAN_SQ {
            return;
        }
        self.total_active_frames += 1;

        for i in 0..FFT_SIZE {
            self.fft_in[i] = self.window_buf[i] * self.fft.window[i];
        }
        if self
            .fft
            .plan
            .process_with_scratch(&mut self.fft_in, &mut self.fft_out, &mut self.fft_scratch)
            .is_err()
        {
            return;
        }

        let norm = self.fft.norm_factor;
        let mut bands = [FLOOR_DB; NUM_BANDS];
        for b in 0..NUM_BANDS {
            if !self.band_valid[b] {
                continue;
            }
            let (lo, hi) = self.band_bins[b];
            let mut sum_p = 0.0f64;
            for c in &self.fft_out[lo..hi] {
                let re = f64::from(c.re);
                let im = f64::from(c.im);
                sum_p += (re * re + im * im) * norm;
            }
            let mean_p = sum_p / (hi - lo) as f64;
            let db = (10.0 * mean_p.max(1e-18).log10()) as f32;
            bands[b] = db.max(FLOOR_DB);
        }

        // Rank frames by mean energy across 6-12 kHz (bands 2..8).
        let score_6_12k = bands[2..8].iter().copied().sum::<f32>() / 6.0;
        let frame = ScoredFrame { score_6_12k, bands };
        if self.heap.len() < HEAP_CAP {
            self.heap.push(frame);
        } else if let Some(worst) = self.heap.peek()
            && frame.score_6_12k > worst.score_6_12k
        {
            self.heap.pop();
            self.heap.push(frame);
        }
    }

    fn finish(mut self) -> SpectralResult {
        if self.heap.len() < MIN_ACTIVE_FRAMES {
            return SpectralResult::inconclusive();
        }

        let mut frames: Vec<ScoredFrame> = std::mem::take(&mut self.heap).into_vec();
        frames.sort_by(|a, b| b.score_6_12k.total_cmp(&a.score_6_12k));
        let k = ((self.total_active_frames as f64 * 0.20).ceil() as usize)
            .max(MIN_ACTIVE_FRAMES)
            .min(frames.len());
        let top = &frames[..k];

        // Per-band 85th percentile across the top K frames.
        let mut p85 = [FLOOR_DB; NUM_BANDS];
        let mut scratch = Vec::with_capacity(k);
        let pct_idx = (((k - 1) as f64) * 0.85).round() as usize;
        for b in 0..NUM_BANDS {
            if !self.band_valid[b] {
                continue;
            }
            scratch.clear();
            scratch.extend(top.iter().map(|f| f.bands[b]));
            scratch.sort_by(f32::total_cmp);
            p85[b] = scratch[pct_idx.min(k - 1)];
        }

        // Abstention gate: dark / low-frequency content lacks enough high-mid
        // reference energy to judge a brickwall honestly.
        let mean_8_12: f64 = p85[4..8].iter().map(|&v| f64::from(v)).sum::<f64>() / 4.0;
        if mean_8_12 < -82.0 {
            return SpectralResult::inconclusive();
        }

        // 1. Check lossy transcode cliff strictly in 14.50..=19.25 kHz (bands 18..=37).
        if let Some(cliff) = self.find_cliff(&p85, 18, 37, 21_500.0) {
            return SpectralResult {
                verdict: Some(TranscodeVerdict::Suspect),
                cutoff_hz: Some(cliff.cutoff_hz),
                confidence: Some(cliff.confidence(k)),
                cliff_drop_db: Some(cliff.drop_db),
                pre_cliff_db: Some(cliff.e_below),
            };
        }

        // 2. Check upsampled hi-res strictly on >= 88.2 kHz in 19.75..=24.50 kHz
        //    (bands 39..=56, stopping right at 24.0 kHz + 2 kHz ultrasonic bands).
        if self.sample_rate >= 88_200
            && let Some(cliff) = self.find_cliff(&p85, 39, 56, 44_000.0)
        {
            return SpectralResult {
                verdict: Some(TranscodeVerdict::UpsampledHires),
                cutoff_hz: Some(cliff.cutoff_hz),
                confidence: Some(cliff.confidence(k)),
                cliff_drop_db: Some(cliff.drop_db),
                pre_cliff_db: Some(cliff.e_below),
            };
        }

        // 3. Clean lossless: estimate honest upper bandwidth.
        let measured_bw = self.estimate_clean_bandwidth(&p85, mean_8_12);
        SpectralResult {
            verdict: Some(TranscodeVerdict::Clean),
            cutoff_hz: measured_bw,
            confidence: None,
            cliff_drop_db: None,
            pre_cliff_db: None,
        }
    }

    fn find_cliff(
        &self,
        p85: &[f32; NUM_BANDS],
        start_band: usize,
        end_band: usize,
        max_stopband_hz: f64,
    ) -> Option<CliffMatch> {
        let nyquist = f64::from(self.sample_rate) * 0.5;
        let stop_ceiling = max_stopband_hz.min(nyquist - 500.0);
        let mut best: Option<CliffMatch> = None;

        for c in start_band..=end_band {
            if c < 12 || !self.band_valid[c] {
                continue;
            }
            // 1.0 kHz immediately below candidate cliff (4 x 250 Hz bands).
            let below_lo = c - 4;
            if below_lo < 8 || (below_lo..c).any(|b| !self.band_valid[b]) {
                continue;
            }
            let e_below: f64 = p85[below_lo..c].iter().map(|&v| f64::from(v)).sum::<f64>() / 4.0;
            if e_below < -88.0 {
                continue;
            }
            // The band immediately below the cliff must still carry real energy so
            // we locate the true edge rather than shifting arbitrarily lower.
            if f64::from(p85[c - 1]) < e_below - 10.0 {
                continue;
            }

            // Transition buffer: 500 Hz above c.
            let (f_c, _) = band_edges_hz(c);
            let stop_start_hz = f_c + 500.0;
            let stop_bands: Vec<f64> = (c..NUM_BANDS)
                .filter(|&b| {
                    if !self.band_valid[b] {
                        return false;
                    }
                    let (lo, hi) = band_edges_hz(b);
                    lo >= stop_start_hz - 1.0 && hi <= stop_ceiling + 1.0
                })
                .map(|b| f64::from(p85[b]))
                .collect();

            if stop_bands.len() < 4 {
                continue;
            }

            let e_above = stop_bands.iter().sum::<f64>() / stop_bands.len() as f64;
            let e_above_max = stop_bands.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let drop_db = e_below - e_above;

            if drop_db < 22.0 || e_above > -102.0 || (e_below - e_above_max) < 18.0 {
                continue;
            }

            // Measure prior slope immediately below [f_c - 1 kHz, f_c).
            let pre_slope = if c >= 16 && (c - 8..c - 4).all(|b| self.band_valid[b]) {
                let e_prev: f64 =
                    p85[c - 8..c - 4].iter().map(|&v| f64::from(v)).sum::<f64>() / 4.0;
                (e_prev - e_below).max(0.0)
            } else {
                0.0
            };
            if drop_db / pre_slope.max(2.5) < 4.0 {
                continue;
            }

            // Stopband flatness: reject continuing analog roll-offs while
            // ignoring sub-noise-floor sidelobe dust below -110 dBFS/bin.
            let mid = stop_bands.len() / 2;
            let first_half =
                stop_bands[..mid].iter().map(|v| v.max(-110.0)).sum::<f64>() / mid as f64;
            let second_half = stop_bands[mid..].iter().map(|v| v.max(-110.0)).sum::<f64>()
                / (stop_bands.len() - mid) as f64;
            let shelf_tilt = (first_half - second_half).abs();
            if shelf_tilt > 8.0 {
                continue;
            }

            // Prefer the highest qualifying cliff edge (exact brickwall shoulder).
            let candidate = CliffMatch {
                cutoff_hz: f_c.round() as i64,
                drop_db,
                e_below,
            };
            best = Some(candidate);
        }

        best
    }

    fn estimate_clean_bandwidth(&self, p85: &[f32; NUM_BANDS], mean_8_12: f64) -> Option<i64> {
        let floor = (mean_8_12 - 35.0).max(-96.0);
        for b in (0..NUM_BANDS).rev() {
            if self.band_valid[b] && f64::from(p85[b]) >= floor {
                let (_, hi) = band_edges_hz(b);
                return Some(hi.round() as i64);
            }
        }
        None
    }
}

#[cfg(feature = "spectral-forensics")]
struct CliffMatch {
    cutoff_hz: i64,
    drop_db: f64,
    e_below: f64,
}

#[cfg(feature = "spectral-forensics")]
impl CliffMatch {
    fn confidence(&self, frames: usize) -> f64 {
        let drop_factor = ((self.drop_db - 22.0) / 28.0).clamp(0.0, 1.0);
        let energy_factor = ((self.e_below + 88.0) / 30.0).clamp(0.0, 1.0);
        let frame_factor = (frames as f64 / 32.0).clamp(0.3, 1.0);
        (0.55 + 0.25 * drop_factor + 0.12 * energy_factor + 0.07 * frame_factor).clamp(0.55, 0.99)
    }
}

/// Zero-cost stub when compiled without `spectral-forensics` (e.g. `droppedneedle-tool`).
#[cfg(not(feature = "spectral-forensics"))]
pub(crate) struct SpectralSink;

#[cfg(not(feature = "spectral-forensics"))]
impl SpectralSink {
    #[must_use]
    pub(crate) fn new(_meta: &StreamMeta) -> Self {
        Self
    }

    pub(crate) fn feed_planar(&mut self, _planar: &[Vec<f32>]) {}

    #[must_use]
    pub(crate) fn finish(self) -> SpectralResult {
        SpectralResult::not_applicable()
    }
}
