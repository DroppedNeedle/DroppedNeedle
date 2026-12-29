//! Power-of-2 doubling 512-bin dual-envelope (Peak + RMS) waveform compactor.
//!
//! Holds 4 KB of fixed O(1) RAM regardless of track length, requires no
//! advance duration knowledge (works for unknown-length streams), and
//! resamples at finish to 160 track-normalized `u8` bytes:
//! - bytes `0..80`: peak envelope (`0..=255`)
//! - bytes `80..160`: perceptual RMS envelope (`0..=255`, normalized to the
//!   same peak scale so RMS <= peak everywhere)
//!
//! Tracks with `global_max < 1e-5` (`-100 dBFS`, e.g. digital silence or
//! lossy decoder float dust) emit `[0u8; 160]`. Legacy 80-byte rows stored
//! before dual-envelope compaction remain readable via [`split_waveform`].

/// Number of output bars per envelope stored in `library_loudness_measurements.waveform`.
pub const WAVEFORM_BINS: usize = 80;

/// Total byte length of a dual-envelope waveform (`80` peak + `80` RMS).
pub const WAVEFORM_DUAL_LEN: usize = WAVEFORM_BINS * 2;

const MICRO_BINS: usize = 512;

/// Noise floor below which a file is treated as digital silence (`-100 dBFS`),
/// preventing lossy float dust from amplifying to full-scale bars.
const SILENCE_PEAK_FLOOR: f32 = 1e-5;

/// Split a stored waveform blob into `(peaks, rms)`.
///
/// Supports both legacy 80-byte peak-only rows and 160-byte dual-envelope rows.
#[must_use]
pub fn split_waveform(raw: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    if raw.len() == WAVEFORM_DUAL_LEN {
        (
            Some(raw[..WAVEFORM_BINS].to_vec()),
            Some(raw[WAVEFORM_BINS..WAVEFORM_DUAL_LEN].to_vec()),
        )
    } else if !raw.is_empty() {
        (Some(raw.to_vec()), None)
    } else {
        (None, None)
    }
}

/// Streaming dual-envelope (peak + RMS) waveform compactor.
pub(crate) struct WaveformSink {
    peak_bins: [f32; MICRO_BINS],
    mean_sq_bins: [f32; MICRO_BINS],
    bin_count: usize,
    frames_per_bin: u64,
    current_peak: f32,
    current_sum_sq: f64,
    current_samples: u64,
    current_frames: u64,
}

impl WaveformSink {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            peak_bins: [0.0; MICRO_BINS],
            mean_sq_bins: [0.0; MICRO_BINS],
            bin_count: 0,
            frames_per_bin: 1,
            current_peak: 0.0,
            current_sum_sq: 0.0,
            current_samples: 0,
            current_frames: 0,
        }
    }

    /// Feed contiguous planar `f32` samples.
    pub(crate) fn feed_planar(&mut self, planar: &[Vec<f32>]) {
        let Some(frames) = planar.first().map(Vec::len) else {
            return;
        };
        if frames == 0 || planar.is_empty() {
            return;
        }
        let channels = planar.len() as u64;
        let mut offset = 0usize;
        while offset < frames {
            let remaining_in_bin = (self.frames_per_bin - self.current_frames) as usize;
            let take = remaining_in_bin.min(frames - offset);
            let end = offset + take;
            let mut local_peak = self.current_peak;
            let mut local_sum_sq = self.current_sum_sq;
            for plane in planar {
                for &s in &plane[offset..end] {
                    let a = s.abs();
                    if a > local_peak {
                        local_peak = a;
                    }
                    let v = f64::from(s);
                    local_sum_sq += v * v;
                }
            }
            self.current_peak = local_peak;
            self.current_sum_sq = local_sum_sq;
            self.current_samples = self
                .current_samples
                .saturating_add((take as u64).saturating_mul(channels));
            self.current_frames += take as u64;
            offset = end;
            if self.current_frames == self.frames_per_bin {
                self.peak_bins[self.bin_count] = self.current_peak;
                self.mean_sq_bins[self.bin_count] = if self.current_samples > 0 {
                    (self.current_sum_sq / self.current_samples as f64) as f32
                } else {
                    0.0
                };
                self.bin_count += 1;
                self.current_peak = 0.0;
                self.current_sum_sq = 0.0;
                self.current_samples = 0;
                self.current_frames = 0;
                if self.bin_count == MICRO_BINS {
                    for i in 0..(MICRO_BINS / 2) {
                        self.peak_bins[i] = self.peak_bins[2 * i].max(self.peak_bins[2 * i + 1]);
                        self.mean_sq_bins[i] =
                            0.5 * (self.mean_sq_bins[2 * i] + self.mean_sq_bins[2 * i + 1]);
                    }
                    self.bin_count = MICRO_BINS / 2;
                    self.frames_per_bin = self.frames_per_bin.saturating_mul(2);
                }
            }
        }
    }

    /// Conclude and emit a 160-byte track-normalized dual-envelope waveform
    /// (`[80 peak bytes, 80 RMS bytes]`, each `0..=255`).
    #[must_use]
    pub(crate) fn finish(self) -> Vec<u8> {
        let full_frames = (self.bin_count as u64).saturating_mul(self.frames_per_bin);
        let total_frames = full_frames.saturating_add(self.current_frames);
        if total_frames == 0 {
            return vec![0u8; WAVEFORM_DUAL_LEN];
        }
        let micro_total = self.bin_count + usize::from(self.current_frames > 0);
        let partial_mean_sq = if self.current_samples > 0 {
            (self.current_sum_sq / self.current_samples as f64) as f32
        } else {
            0.0
        };
        let mut out_peak = [0.0f32; WAVEFORM_BINS];
        let mut out_rms = [0.0f32; WAVEFORM_BINS];
        for i in 0..WAVEFORM_BINS {
            let start_frame = (i as u128 * u128::from(total_frames) / WAVEFORM_BINS as u128) as u64;
            let mut end_frame =
                (((i + 1) as u128 * u128::from(total_frames)) / WAVEFORM_BINS as u128) as u64;
            if end_frame <= start_frame {
                end_frame = (start_frame + 1).min(total_frames);
            }
            let first_bin = (start_frame / self.frames_per_bin) as usize;
            let last_bin = ((end_frame - 1) / self.frames_per_bin) as usize;
            let mut peak = 0.0f32;
            let mut weighted_sq = 0.0f64;
            let mut weight_sum = 0.0f64;
            for b in first_bin..=last_bin.min(micro_total - 1) {
                let (p, msq, w) = if b < self.bin_count {
                    (
                        self.peak_bins[b],
                        self.mean_sq_bins[b],
                        self.frames_per_bin as f64,
                    )
                } else {
                    (
                        self.current_peak,
                        partial_mean_sq,
                        self.current_frames.max(1) as f64,
                    )
                };
                if p > peak {
                    peak = p;
                }
                weighted_sq += f64::from(msq) * w;
                weight_sum += w;
            }
            out_peak[i] = peak;
            out_rms[i] = if weight_sum > 0.0 {
                (weighted_sq / weight_sum)
                    .max(0.0)
                    .sqrt()
                    .min(f64::from(peak)) as f32
            } else {
                0.0
            };
        }
        let global_max = out_peak.iter().copied().fold(0.0f32, f32::max);
        if global_max < SILENCE_PEAK_FLOOR {
            return vec![0u8; WAVEFORM_DUAL_LEN];
        }
        let scale = 255.0 / global_max;
        let mut bytes = Vec::with_capacity(WAVEFORM_DUAL_LEN);
        for &v in &out_peak {
            bytes.push((v * scale).round().clamp(0.0, 255.0) as u8);
        }
        for (&rms, &pk) in out_rms.iter().zip(&out_peak) {
            let pk_u8 = (pk * scale).round().clamp(0.0, 255.0) as u8;
            let rms_u8 = ((rms * scale).round().clamp(0.0, 255.0) as u8).min(pk_u8);
            bytes.push(rms_u8);
        }
        bytes
    }
}
