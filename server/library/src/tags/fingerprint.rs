//! AcoustID-style fingerprints through rusty-chromaprint.
//!
//! The pipeline measured against fpcalc: symphonia decode, f64
//! downmix, first-120-seconds window, rubato SincFixedIn (sinc 256,
//! cutoff 0.95, cubic, Blackman-Harris, oversampling 256) to 11025 Hz
//! mono, truncate to the 120 s window, test2 preset, compress, base64
//! with the URL-safe unpadded alphabet (what fpcalc emits and what
//! AcoustID expects).
//!
//! Generation never touches the network; the AcoustID lookup lives in
//! the identify providers. A truncated duration of zero is carried, not
//! rejected: v2 refused to submit those (an empty result set would look
//! like a genuine no-match), and the lookup side must keep that guard.

use std::path::Path;

use base64::Engine as _;
use rubato::{
    Resampler as _, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use rusty_chromaprint::{Configuration, FingerprintCompressor, Fingerprinter};

use super::{TagsError, TrackFile, format_for_path};

/// Chromaprint's native rate: everything is resampled to this.
const TARGET_RATE: u32 = 11025;
/// fpcalc's `-length 120` window, in seconds and in target samples.
const WINDOW_SECONDS: f64 = 120.0;
const WINDOW_SAMPLES: usize = 120 * TARGET_RATE as usize;
/// Resampler input chunk, in frames.
const CHUNK_FRAMES: usize = 4096;

/// A generated fingerprint, ready to submit with its duration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// Compressed test2 print, URL-safe base64 without padding.
    pub fingerprint: String,
    /// Truncated total seconds, matching fpcalc's `DURATION`.
    pub duration_seconds: u32,
    /// True when the decode wobbled mid-stream but still yielded audio.
    pub partial_decode: bool,
    /// Raw u32 items before compression (for parity checks against fpcalc).
    pub raw_items: usize,
}

/// Generate the fingerprint for one file. WMA is rejected outright.
pub fn generate_fingerprint(at: TrackFile<'_>) -> Result<Fingerprint, TagsError> {
    let path = at.path();
    let format = format_for_path(path)?;
    // The container header knows the duration; decoding the whole file
    // for it is the fallback when the header says nothing.
    let header_seconds = super::read::read_scan_metadata(at, format)
        .ok()
        .and_then(|(_, header)| header.duration_seconds)
        .filter(|seconds| *seconds > 0.0);
    let duration_seconds = match header_seconds {
        Some(seconds) => seconds,
        None => {
            super::probe(at)
                .map_err(|error| match error {
                    TagsError::Probe { reason, .. } => TagsError::Fingerprint {
                        path: path.display().to_string(),
                        reason,
                    },
                    other => other,
                })?
                .duration_seconds
        }
    };
    let (printer, end) = super::probe::stream_pcm_s16(
        at,
        format,
        Some(WINDOW_SECONDS),
        |sample_rate, channels| StreamingFingerprinter::new(sample_rate, channels, path),
        |printer, samples| {
            printer.feed_interleaved_s16(samples)?;
            Ok(!printer.is_full())
        },
    )
    .map_err(|error| match error {
        TagsError::Decode { reason, .. } => TagsError::Fingerprint {
            path: path.display().to_string(),
            reason,
        },
        other => other,
    })?;
    printer.finish(duration_seconds, end.partial)
}

/// `round(x * 32768)` clipped to s16, the reference quantization.
#[inline]
fn quantize_sample(sample: f64) -> i16 {
    (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

/// Streaming single-pass Chromaprint fingerprinter driven by either planar
/// `f32` packets in `[-1.0, 1.0]` or interleaved `i16` PCM packets. Stops
/// accepting work once the 120-second window is filled so a full-track
/// forensics pass or standalone fingerprint pays zero extra resampling or
/// PCM-buffering cost past 2 minutes.
pub(crate) struct StreamingFingerprinter {
    channels: usize,
    resampler: SincFixedIn<f64>,
    pending: Vec<f64>,
    wave_out: Vec<Vec<f64>>,
    out: Vec<i16>,
    target_with_delay: usize,
    full: bool,
    path: String,
}

impl StreamingFingerprinter {
    pub(crate) fn new(sample_rate: u32, channels: u32, path: &Path) -> Result<Self, TagsError> {
        let fail = |reason: String| TagsError::Fingerprint {
            path: path.display().to_string(),
            reason,
        };
        if sample_rate == 0 || channels == 0 {
            return Err(fail("invalid audio format for fingerprint".to_owned()));
        }
        let params = SincInterpolationParameters {
            sinc_len: 256,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Cubic,
            oversampling_factor: 256,
            window: WindowFunction::BlackmanHarris,
        };
        let ratio = f64::from(TARGET_RATE) / f64::from(sample_rate);
        let resampler = SincFixedIn::<f64>::new(ratio, 1.0, params, CHUNK_FRAMES, 1)
            .map_err(|error| fail(format!("resampler setup failed: {error}")))?;
        let wave_out = resampler.output_buffer_allocate(true);
        let target_with_delay = WINDOW_SAMPLES + resampler.output_delay();
        Ok(Self {
            channels: channels as usize,
            resampler,
            pending: Vec::with_capacity(CHUNK_FRAMES * 2),
            wave_out,
            out: Vec::new(),
            target_with_delay,
            full: false,
            path: path.display().to_string(),
        })
    }

    #[must_use]
    pub(crate) fn is_full(&self) -> bool {
        self.full
    }

    pub(crate) fn feed_planar(&mut self, planar: &[Vec<f32>]) -> Result<(), TagsError> {
        if self.full {
            return Ok(());
        }
        let Some(frames) = planar.first().map(Vec::len) else {
            return Ok(());
        };
        if frames == 0 || planar.len() < self.channels {
            return Ok(());
        }
        let inv_ch = 1.0 / self.channels as f64;
        for f in 0..frames {
            let mut sum = 0.0f64;
            for plane in &planar[..self.channels] {
                sum += f64::from(plane[f]);
            }
            self.pending.push(sum * inv_ch);
        }
        self.drain_pending()
    }

    /// Feed interleaved s16 PCM frames, downmixing to normalized `[-1.0, 1.0)`
    /// mono f64 matching the reference `round(x * 32768)` pipeline.
    pub(crate) fn feed_interleaved_s16(&mut self, samples: &[i16]) -> Result<(), TagsError> {
        if self.full || samples.is_empty() {
            return Ok(());
        }
        let scale = 1.0 / (self.channels as f64 * 32768.0);
        for frame in samples.chunks_exact(self.channels) {
            let sum: f64 = frame.iter().map(|&sample| f64::from(sample)).sum();
            self.pending.push(sum * scale);
        }
        self.drain_pending()
    }

    fn drain_pending(&mut self) -> Result<(), TagsError> {
        let mut consumed = 0usize;
        while self.pending.len() - consumed >= CHUNK_FRAMES {
            let wave_in = [&self.pending[consumed..consumed + CHUNK_FRAMES]];
            let (_, produced) = self
                .resampler
                .process_into_buffer(&wave_in, &mut self.wave_out, None)
                .map_err(|error| TagsError::Fingerprint {
                    path: self.path.clone(),
                    reason: format!("resample failed: {error}"),
                })?;
            self.out.extend(
                self.wave_out[0][..produced]
                    .iter()
                    .map(|&sample| quantize_sample(sample)),
            );
            consumed += CHUNK_FRAMES;
            if self.out.len() >= self.target_with_delay {
                self.full = true;
                break;
            }
        }
        if consumed > 0 {
            self.pending.drain(..consumed);
        }
        if self.full {
            self.pending.clear();
        }
        Ok(())
    }

    pub(crate) fn finish(
        mut self,
        duration_seconds: f64,
        partial_decode: bool,
    ) -> Result<Fingerprint, TagsError> {
        if !self.full && !self.pending.is_empty() {
            let wave_in = [self.pending.as_slice()];
            let (_, produced) = self
                .resampler
                .process_partial_into_buffer(Some(&wave_in), &mut self.wave_out, None)
                .map_err(|error| TagsError::Fingerprint {
                    path: self.path.clone(),
                    reason: format!("resample failed: {error}"),
                })?;
            self.out.extend(
                self.wave_out[0][..produced]
                    .iter()
                    .map(|&sample| quantize_sample(sample)),
            );
        }
        let mut drained = 0usize;
        let delay = self.resampler.output_delay();
        while drained < delay && self.out.len() < WINDOW_SAMPLES {
            let produced = self
                .resampler
                .process_partial_into_buffer::<&[f64], Vec<f64>>(None, &mut self.wave_out, None)
                .map(|(_, produced)| produced)
                .unwrap_or(0);
            if produced == 0 {
                break;
            }
            self.out.extend(
                self.wave_out[0][..produced]
                    .iter()
                    .map(|&sample| quantize_sample(sample)),
            );
            drained += produced;
        }
        self.out.truncate(WINDOW_SAMPLES);
        if self.out.is_empty() {
            return Err(TagsError::Fingerprint {
                path: self.path,
                reason: "nothing to fingerprint".to_owned(),
            });
        }
        let config = Configuration::preset_test2();
        let mut printer = Fingerprinter::new(&config);
        printer
            .start(TARGET_RATE, 1)
            .map_err(|error| TagsError::Fingerprint {
                path: self.path,
                reason: format!("chromaprint start failed: {error:?}"),
            })?;
        printer.consume(&self.out);
        printer.finish();
        let raw = printer.fingerprint().to_vec();
        let compressed = FingerprintCompressor::from(&config).compress(&raw);
        let fingerprint = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(compressed);
        Ok(Fingerprint {
            fingerprint,
            duration_seconds: duration_seconds.max(0.0) as u32,
            partial_decode,
            raw_items: raw.len(),
        })
    }
}
