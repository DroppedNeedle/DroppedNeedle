//! Power-of-2 doubling 512-bin micro-bin waveform compactor.
//!
//! Holds 2 KB of fixed O(1) RAM regardless of track length, requires no
//! advance duration knowledge (works for unknown-length streams), and
//! resamples at finish to 80 track-normalized `u8` peak bins (`[0u8; 80]`
//! for digital silence).

/// Number of output bars stored in `library_loudness_measurements.waveform`.
pub const WAVEFORM_BINS: usize = 80;

const MICRO_BINS: usize = 512;

/// Streaming peak envelope compactor.
pub(crate) struct WaveformSink {
    bins: [f32; MICRO_BINS],
    bin_count: usize,
    frames_per_bin: u64,
    current_peak: f32,
    current_frames: u64,
}

impl WaveformSink {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            bins: [0.0; MICRO_BINS],
            bin_count: 0,
            frames_per_bin: 1,
            current_peak: 0.0,
            current_frames: 0,
        }
    }

    /// Feed contiguous planar `f32` samples.
    pub(crate) fn feed_planar(&mut self, planar: &[Vec<f32>]) {
        let Some(frames) = planar.first().map(Vec::len) else {
            return;
        };
        if frames == 0 {
            return;
        }
        let mut offset = 0usize;
        while offset < frames {
            let remaining_in_bin = (self.frames_per_bin - self.current_frames) as usize;
            let take = remaining_in_bin.min(frames - offset);
            let end = offset + take;
            let mut local_peak = self.current_peak;
            for plane in planar {
                for &s in &plane[offset..end] {
                    let a = s.abs();
                    if a > local_peak {
                        local_peak = a;
                    }
                }
            }
            self.current_peak = local_peak;
            self.current_frames += take as u64;
            offset = end;
            if self.current_frames == self.frames_per_bin {
                self.bins[self.bin_count] = self.current_peak;
                self.bin_count += 1;
                self.current_peak = 0.0;
                self.current_frames = 0;
                if self.bin_count == MICRO_BINS {
                    for i in 0..(MICRO_BINS / 2) {
                        self.bins[i] = self.bins[2 * i].max(self.bins[2 * i + 1]);
                    }
                    self.bin_count = MICRO_BINS / 2;
                    self.frames_per_bin = self.frames_per_bin.saturating_mul(2);
                }
            }
        }
    }

    /// Conclude and emit an 80-byte track-normalized peak envelope (`0..=255`).
    #[must_use]
    pub(crate) fn finish(self) -> Vec<u8> {
        let full_frames = (self.bin_count as u64).saturating_mul(self.frames_per_bin);
        let total_frames = full_frames.saturating_add(self.current_frames);
        if total_frames == 0 {
            return vec![0u8; WAVEFORM_BINS];
        }
        let micro_total = self.bin_count + usize::from(self.current_frames > 0);
        let mut out = [0.0f32; WAVEFORM_BINS];
        for (i, slot) in out.iter_mut().enumerate() {
            let start_frame = (i as u128 * u128::from(total_frames) / WAVEFORM_BINS as u128) as u64;
            let mut end_frame =
                (((i + 1) as u128 * u128::from(total_frames)) / WAVEFORM_BINS as u128) as u64;
            if end_frame <= start_frame {
                end_frame = (start_frame + 1).min(total_frames);
            }
            let first_bin = (start_frame / self.frames_per_bin) as usize;
            let last_bin = ((end_frame - 1) / self.frames_per_bin) as usize;
            let mut peak = 0.0f32;
            for b in first_bin..=last_bin.min(micro_total - 1) {
                let v = if b < self.bin_count {
                    self.bins[b]
                } else {
                    self.current_peak
                };
                if v > peak {
                    peak = v;
                }
            }
            *slot = peak;
        }
        let global_max = out.iter().copied().fold(0.0f32, f32::max);
        if global_max <= 0.0 {
            return vec![0u8; WAVEFORM_BINS];
        }
        let scale = 255.0 / global_max;
        out.iter()
            .map(|&v| (v * scale).round().clamp(0.0, 255.0) as u8)
            .collect()
    }
}
