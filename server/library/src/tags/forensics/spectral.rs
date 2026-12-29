//! Sparse spectral cutoff and fake-FLAC analysis with adaptive FFT sizing.
//!
//! Runs only on lossless streams at `>= 44.1 kHz`. Scales FFT length by sample
//! rate (`4096 @ <= 48 kHz`, `8192 @ <= 96 kHz`, `16384 @ > 96 kHz`) so bin
//! resolution stays ~11 Hz across CD and hi-res masters. Uses a precomputed
//! 4-term Blackman-Harris window (-92 dB sidelobes), alternates non-LFE
//! channels per window to avoid stereo phase cancellation, samples with
//! adaptive sparse strides (`0.75 s -> 1.5 s -> 3.0 s`) and a `-50 dBFS` RMS
//! pre-skip, aggregates each of 68 half-open frequency bands via median bin
//! power (rejecting narrowband 15.7/19 kHz pilot tones), keeps at most 128
//! frames in a min-heap ranked by `6-12 kHz` energy, and computes the 85th
//! percentile per band - returning both the verdict and the quantized 68-byte
//! spectral profile (`-120..=0 dBFS` -> `0..=255`).
//!
//! `Suspect` (`LikelyLossy`) searches strictly `14.50..=19.25 kHz` so 44.1/48
//! kHz CD mastering brickwalls (`20-21.5 kHz`) are never false-flagged.
//! `UpsampledHires` (`>= 88.2 kHz`, `19.75..=24.50 kHz`) is a distinct verdict
//! and is DSD-safe via the `-102 dBFS/bin` stopband ceiling.

#[cfg(feature = "spectral-forensics")]
use std::cell::RefCell;
#[cfg(feature = "spectral-forensics")]
use std::cmp::Ordering;
#[cfg(feature = "spectral-forensics")]
use std::collections::BinaryHeap;
#[cfg(feature = "spectral-forensics")]
use std::sync::Arc;

use super::TranscodeVerdict;
use crate::tags::probe::StreamMeta;

/// Number of frequency bands in a stored quantized spectral profile.
pub const SPECTRAL_PROFILE_BANDS: usize = 68;

#[cfg(feature = "spectral-forensics")]
const NUM_BANDS: usize = SPECTRAL_PROFILE_BANDS;
#[cfg(feature = "spectral-forensics")]
const HEAP_CAP: usize = 128;
#[cfg(feature = "spectral-forensics")]
const MIN_ACTIVE_FRAMES: usize = 8;
/// `-50 dBFS` RMS pre-skip (`10^(-50/10) = 1e-5`).
#[cfg(feature = "spectral-forensics")]
const RMS_SKIP_MEAN_SQ: f32 = 1e-5;
#[cfg(feature = "spectral-forensics")]
const FLOOR_DB: f32 = -180.0;
/// Quantization floor (`-120 dBFS -> 0`, `0 dBFS -> 255`) for `spectral_profile`.
#[cfg(feature = "spectral-forensics")]
const PROFILE_MIN_DB: f32 = -120.0;
#[cfg(feature = "spectral-forensics")]
const PROFILE_MAX_DB: f32 = 0.0;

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
    /// Quantized 68-band 85th-percentile measured spectrum (`-120..=0 dBFS` -> `0..=255`).
    pub spectral_profile: Vec<u8>,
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
            spectral_profile: Vec::new(),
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
            spectral_profile: Vec::new(),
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
/// - Single flagged track triggers ONLY when the album itself has a single
///   lossless track (`total_lossless == 1 && decided == 1`, preventing one
///   lo-fi interlude on a 12-track acoustic album from flagging the release)
///   AND the stricter single-track criteria hold (`drop >= 28 dB`,
///   `E_below >= -78`, `cutoff <= 17.5 kHz`).
/// - Multi-track albums require `flagged >= 2`, `flagged / decided >= 70%`,
///   and either `>= 70%` of flagged cutoffs clustered within `+-1,500 Hz` of
///   median OR bimodal fake-FLAC override (`flagged / decided >= 85% && flagged >= 4`).
#[must_use]
pub fn album_transcode_consensus(tracks: &[SpectralResult]) -> AlbumTranscodeConsensus {
    let mut total_lossless = 0usize;
    let mut decided = 0usize;
    let mut flagged: Vec<&SpectralResult> = Vec::new();
    for t in tracks {
        if t.verdict.is_some() {
            total_lossless += 1;
        }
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
        let strict_single = total_lossless == 1
            && decided == 1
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
    // Mixed-bitrate fake-FLAC folders (e.g. half 128k @ 16 kHz, half 192k @ 19 kHz)
    // fail the single-cluster check while overwhelmingly failing lossless checks.
    let bimodal_override = (flagged.len() * 100) >= (decided * 85) && flagged.len() >= 4;

    AlbumTranscodeConsensus {
        suspect: flagged.len() >= 2 && ratio_ok && (cluster_ok || bimodal_override),
        flagged_tracks: flagged.len(),
        decided_tracks: decided,
        median_cutoff_hz: median_cutoff,
        confidence: mean_conf,
    }
}

#[cfg(feature = "spectral-forensics")]
fn fft_size_for_rate(sample_rate: u32) -> (usize, usize) {
    if sample_rate <= 48_000 {
        (0, 4096)
    } else if sample_rate <= 96_000 {
        (1, 8192)
    } else {
        (2, 16_384)
    }
}

#[cfg(feature = "spectral-forensics")]
struct FftResources {
    size: usize,
    plan: Arc<dyn realfft::RealToComplex<f32>>,
    window: Vec<f32>,
    /// `4.0 / (sum(w)^2)` so a full-scale sine yields `P[k] = 1.0` (`0 dBFS`).
    norm_factor: f64,
}

#[cfg(feature = "spectral-forensics")]
impl FftResources {
    fn new(size: usize) -> Self {
        let mut planner = realfft::RealFftPlanner::<f32>::new();
        let plan = planner.plan_fft_forward(size);
        let mut window = vec![0.0f32; size];
        let mut sum_w = 0.0f64;
        let denom = (size - 1) as f64;
        for (n, slot) in window.iter_mut().enumerate() {
            let phase = 2.0 * std::f64::consts::PI * n as f64 / denom;
            let w = 0.35875 - 0.48829 * phase.cos() + 0.14128 * (2.0 * phase).cos()
                - 0.01168 * (3.0 * phase).cos();
            *slot = w as f32;
            sum_w += w;
        }
        Self {
            size,
            plan,
            window,
            norm_factor: 4.0 / (sum_w * sum_w),
        }
    }

    fn cached_for_rate(sample_rate: u32) -> Arc<Self> {
        let (slot, size) = fft_size_for_rate(sample_rate);
        thread_local! {
            static RESOURCES: RefCell<[Option<Arc<FftResources>>; 3]> =
                const { RefCell::new([None, None, None]) };
        }
        RESOURCES.with(|cell| {
            let mut cache = cell.borrow_mut();
            if let Some(existing) = &cache[slot] {
                return Arc::clone(existing);
            }
            let built = Arc::new(FftResources::new(size));
            cache[slot] = Some(Arc::clone(&built));
            built
        })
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
fn quantize_profile(p85: &[f32; NUM_BANDS], band_valid: &[bool; NUM_BANDS]) -> Vec<u8> {
    let span = PROFILE_MAX_DB - PROFILE_MIN_DB;
    (0..NUM_BANDS)
        .map(|b| {
            if !band_valid[b] {
                return 0u8;
            }
            (((p85[b] - PROFILE_MIN_DB) / span) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8
        })
        .collect()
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
    fft_size: usize,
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
    bin_scratch: Vec<f64>,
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

        let fft = FftResources::cached_for_rate(sample_rate);
        let fft_size = fft.size;
        let fft_bins = fft_size / 2 + 1;

        let mut band_bins = [(0usize, 0usize); NUM_BANDS];
        let mut band_valid = [false; NUM_BANDS];
        let nyquist = f64::from(sample_rate) * 0.5;
        let bin_hz = f64::from(sample_rate) / fft_size as f64;
        for b in 0..NUM_BANDS {
            let (f_lo, f_hi) = band_edges_hz(b);
            if f_hi > nyquist + 1.0 {
                continue;
            }
            // Strict half-open `[lo, hi)` using ceil on both edges prevents
            // double-counting bins sitting on exact band boundaries (e.g. 18 kHz @ 48 kHz).
            let lo = ((f_lo / bin_hz).ceil() as usize).clamp(1, fft_bins - 1);
            let hi = ((f_hi / bin_hz).ceil() as usize).clamp(lo, fft_bins);
            if hi > lo {
                band_bins[b] = (lo, hi);
                band_valid[b] = true;
            }
        }

        let fft_out = fft.plan.make_output_vec();
        let fft_scratch = fft.plan.make_scratch_vec();
        let next_channel_pos = 1 % active_channels.len();
        let first_ch = active_channels[0];

        Self {
            inner: SpectralState::Active(Box::new(ActiveSpectral {
                sample_rate,
                fft_size,
                active_channels,
                next_channel_pos,
                band_bins,
                band_valid,
                state: CaptureState::Collecting {
                    ch_idx: first_ch,
                    filled: 0,
                },
                window_buf: vec![0.0f32; fft_size],
                fft,
                fft_in: vec![0.0f32; fft_size],
                fft_out,
                fft_scratch,
                bin_scratch: Vec::with_capacity(256),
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
        stride.max(self.fft_size)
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

        let fft_size = self.fft_size;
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
                    let need = fft_size - filled;
                    let take = need.min(frames - offset);
                    self.window_buf[filled..filled + take]
                        .copy_from_slice(&plane[offset..offset + take]);
                    offset += take;
                    let new_filled = filled + take;
                    if new_filled == fft_size {
                        self.process_window();
                        let stride = self.stride_frames();
                        let skip_after = stride.saturating_sub(fft_size);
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
        let fft_size = self.fft_size;
        let sum_sq: f32 = self.window_buf.iter().map(|&s| s * s).sum();
        if sum_sq / (fft_size as f32) < RMS_SKIP_MEAN_SQ {
            return;
        }
        self.total_active_frames += 1;

        for i in 0..fft_size {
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
            self.bin_scratch.clear();
            for c in &self.fft_out[lo..hi] {
                let re = f64::from(c.re);
                let im = f64::from(c.im);
                self.bin_scratch.push((re * re + im * im) * norm);
            }
            // Median bin power divided by ln(2) is an unbiased estimator of
            // broadband exponential bin energy while completely rejecting
            // narrowband 15.734 kHz CRT / 19 kHz FM stereo pilot-tone spikes.
            self.bin_scratch.sort_by(f64::total_cmp);
            let n = self.bin_scratch.len();
            let median_p = if n % 2 == 1 {
                self.bin_scratch[n / 2]
            } else {
                0.5 * (self.bin_scratch[n / 2 - 1] + self.bin_scratch[n / 2])
            };
            let est_p = median_p / std::f64::consts::LN_2;
            let db = (10.0 * est_p.max(1e-18).log10()) as f32;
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
        let spectral_profile = quantize_profile(&p85, &self.band_valid);

        // Abstention gate: dark / low-frequency content lacks enough high-mid
        // reference energy to judge a brickwall honestly.
        let mean_8_12: f64 = p85[4..8].iter().map(|&v| f64::from(v)).sum::<f64>() / 4.0;
        if mean_8_12 < -82.0 {
            return SpectralResult {
                spectral_profile,
                ..SpectralResult::inconclusive()
            };
        }

        // 1. Check lossy transcode cliff strictly in 14.50..=19.25 kHz (bands 18..=37).
        if let Some(cliff) = self.find_cliff(&p85, 18, 37, 21_500.0) {
            return SpectralResult {
                verdict: Some(TranscodeVerdict::Suspect),
                cutoff_hz: Some(cliff.cutoff_hz),
                confidence: Some(cliff.confidence(k)),
                cliff_drop_db: Some(cliff.drop_db),
                pre_cliff_db: Some(cliff.e_below),
                spectral_profile,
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
                spectral_profile,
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
            spectral_profile,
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

            // Transition buffer: 500 Hz above c. Weight each stopband by its
            // bandwidth (250 Hz vs 2000 Hz) so ultrasonic bands carry fair weight.
            let (f_c, _) = band_edges_hz(c);
            let stop_start_hz = f_c + 500.0;
            let stop_bands: Vec<(f64, f64)> = (c..NUM_BANDS)
                .filter_map(|b| {
                    if !self.band_valid[b] {
                        return None;
                    }
                    let (lo, hi) = band_edges_hz(b);
                    (lo >= stop_start_hz - 1.0 && hi <= stop_ceiling + 1.0)
                        .then_some((f64::from(p85[b]), (hi - lo).max(1.0)))
                })
                .collect();

            if stop_bands.len() < 4 {
                continue;
            }

            let weight_sum: f64 = stop_bands.iter().map(|&(_, w)| w).sum();
            let e_above = stop_bands.iter().map(|&(db, w)| db * w).sum::<f64>() / weight_sum;
            let e_above_max = stop_bands
                .iter()
                .map(|&(db, _)| db)
                .fold(f64::NEG_INFINITY, f64::max);
            let drop_db = e_below - e_above;

            if drop_db < 22.0 || e_above > -102.0 || (e_below - e_above_max) < 18.0 {
                continue;
            }

            // Measure prior slope immediately below [f_c - 1 kHz, f_c).
            // Ratio >= 3.0 catches genuine 128k MP3 brickwalls on warm
            // recordings while rejecting smooth 12-24 dB/oct analog rolloffs.
            let pre_slope = if c >= 16 && (c - 8..c - 4).all(|b| self.band_valid[b]) {
                let e_prev: f64 =
                    p85[c - 8..c - 4].iter().map(|&v| f64::from(v)).sum::<f64>() / 4.0;
                (e_prev - e_below).max(0.0)
            } else {
                0.0
            };
            if drop_db / pre_slope.max(2.5) < 3.0 {
                continue;
            }

            // Stopband flatness: reject continuing analog roll-offs while
            // ignoring sub-noise-floor sidelobe dust below -110 dBFS/bin.
            let mid = stop_bands.len() / 2;
            let w1: f64 = stop_bands[..mid].iter().map(|&(_, w)| w).sum();
            let w2: f64 = stop_bands[mid..].iter().map(|&(_, w)| w).sum();
            let first_half = stop_bands[..mid]
                .iter()
                .map(|&(v, w)| v.max(-110.0) * w)
                .sum::<f64>()
                / w1;
            let second_half = stop_bands[mid..]
                .iter()
                .map(|&(v, w)| v.max(-110.0) * w)
                .sum::<f64>()
                / w2;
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
