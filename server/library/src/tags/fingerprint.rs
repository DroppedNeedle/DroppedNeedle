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
    let mut window = Window::new(path);
    let decoded = super::probe::decode_s16_stream(
        at,
        format,
        Some(WINDOW_SECONDS),
        |sample_rate, channels, block| window.push(sample_rate, channels, block),
    )
    .map_err(|error| match error {
        TagsError::Decode { reason, .. } => TagsError::Fingerprint {
            path: path.display().to_string(),
            reason,
        },
        other => other,
    })?;
    let at_target = window.finish()?;
    let quantized = quantize(&at_target);
    let config = Configuration::preset_test2();
    let mut printer = Fingerprinter::new(&config);
    printer
        .start(TARGET_RATE, 1)
        .map_err(|error| TagsError::Fingerprint {
            path: path.display().to_string(),
            reason: format!("chromaprint start failed: {error:?}"),
        })?;
    printer.consume(&quantized);
    printer.finish();
    let raw = printer.fingerprint().to_vec();
    let compressed = FingerprintCompressor::from(&config).compress(&raw);
    let fingerprint = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(compressed);
    Ok(Fingerprint {
        fingerprint,
        duration_seconds: duration_seconds.max(0.0) as u32,
        partial_decode: decoded.partial,
        raw_items: raw.len(),
    })
}

/// The 120 s window at 11025 Hz, built as the audio streams in: each frame
/// is downmixed (the channel mean in f64, the reference downmix) and fed to
/// the reference cubic-256 resampler in [`CHUNK_FRAMES`] chunks, the last
/// one partial. Only a part frame, one chunk and the 11025 Hz output are
/// held, so memory does not grow with the source's rate or length.
struct Window<'a> {
    path: &'a Path,
    resampler: Option<SincFixedIn<f64>>,
    channels: usize,
    /// A frame split across blocks, carried to the next.
    carry: Vec<i16>,
    chunk: Vec<f64>,
    out: Vec<f64>,
    /// The window and the filter's delay are out: the rest is not read.
    full: bool,
    failed: Option<TagsError>,
}

impl<'a> Window<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            resampler: None,
            channels: 1,
            carry: Vec::new(),
            chunk: Vec::with_capacity(CHUNK_FRAMES),
            out: Vec::new(),
            full: false,
            failed: None,
        }
    }

    fn fail(&self, reason: String) -> TagsError {
        TagsError::Fingerprint {
            path: self.path.display().to_string(),
            reason,
        }
    }

    /// Take one block of interleaved samples. False once no more is wanted.
    fn push(&mut self, sample_rate: u32, channels: u32, block: &[i16]) -> bool {
        if self.resampler.is_none() {
            if sample_rate == 0 {
                self.failed = Some(self.fail("nothing to resample".to_owned()));
                return false;
            }
            let params = SincInterpolationParameters {
                sinc_len: 256,
                f_cutoff: 0.95,
                interpolation: SincInterpolationType::Cubic,
                oversampling_factor: 256,
                window: WindowFunction::BlackmanHarris,
            };
            let ratio = f64::from(TARGET_RATE) / f64::from(sample_rate);
            match SincFixedIn::<f64>::new(ratio, 1.0, params, CHUNK_FRAMES, 1) {
                Ok(resampler) => self.resampler = Some(resampler),
                Err(error) => {
                    self.failed = Some(self.fail(format!("resampler setup failed: {error}")));
                    return false;
                }
            }
            self.channels = channels.max(1) as usize;
        }
        let mut rest = block;
        if !self.carry.is_empty() {
            let wanted = (self.channels - self.carry.len()).min(rest.len());
            self.carry.extend_from_slice(&rest[..wanted]);
            rest = &rest[wanted..];
            if self.carry.len() < self.channels {
                return true;
            }
            let frame = std::mem::take(&mut self.carry);
            if !self.take_frame(&frame) {
                return false;
            }
        }
        let mut frames = rest.chunks_exact(self.channels);
        for frame in frames.by_ref() {
            if !self.take_frame(frame) {
                return false;
            }
        }
        self.carry.extend_from_slice(frames.remainder());
        true
    }

    fn take_frame(&mut self, frame: &[i16]) -> bool {
        let sum: f64 = frame.iter().map(|sample| f64::from(*sample)).sum();
        self.chunk.push(sum / self.channels as f64);
        if self.chunk.len() < CHUNK_FRAMES {
            return true;
        }
        self.resample_chunk(false)
    }

    /// Resample the held chunk, full or (the last one) partial.
    fn resample_chunk(&mut self, last: bool) -> bool {
        let Some(resampler) = self.resampler.as_mut() else {
            return false;
        };
        let wave_in = [self.chunk.as_slice()];
        let mut wave_out = resampler.output_buffer_allocate(true);
        let done = if last {
            resampler.process_partial_into_buffer(Some(&wave_in), &mut wave_out, None)
        } else {
            resampler.process_into_buffer(&wave_in, &mut wave_out, None)
        };
        self.chunk.clear();
        match done {
            Ok((_, produced)) => {
                self.out.extend_from_slice(&wave_out[0][..produced]);
                if self.out.len() >= WINDOW_SAMPLES + resampler.output_delay() {
                    self.full = true;
                }
                !self.full
            }
            Err(error) => {
                self.failed = Some(self.fail(format!("resample failed: {error}")));
                false
            }
        }
    }

    /// The window: the last part chunk resampled, the filter's delayed
    /// tail pushed out, truncated to the 120 s window. Short inputs keep
    /// their (over-emitted) tail, exactly like the reference pipe.
    fn finish(mut self) -> Result<Vec<f64>, TagsError> {
        if let Some(error) = self.failed.take() {
            return Err(error);
        }
        if !self.full && !self.carry.is_empty() {
            let sum: f64 = self.carry.iter().map(|sample| f64::from(*sample)).sum();
            self.chunk.push(sum / self.channels as f64);
        }
        if self.resampler.is_none() || (self.out.is_empty() && self.chunk.is_empty()) {
            return Err(self.fail("nothing to resample".to_owned()));
        }
        if !self.full && !self.chunk.is_empty() {
            self.resample_chunk(true);
            if let Some(error) = self.failed.take() {
                return Err(error);
            }
        }
        let Some(mut resampler) = self.resampler.take() else {
            return Err(self.fail("nothing to resample".to_owned()));
        };
        let mut out = self.out;
        let mut drained = 0usize;
        let delay = resampler.output_delay();
        while drained < delay {
            let mut wave_out = resampler.output_buffer_allocate(true);
            let produced = resampler
                .process_partial_into_buffer::<&[f64], Vec<f64>>(None, &mut wave_out, None)
                .map(|(_, produced)| produced)
                .unwrap_or(0);
            if produced == 0 {
                break;
            }
            out.extend_from_slice(&wave_out[0][..produced]);
            drained += produced;
        }
        out.truncate(WINDOW_SAMPLES);
        Ok(out)
    }
}

/// `round(x * 32768)` clipped to s16, the reference quantization.
fn quantize(mono_11k: &[f64]) -> Vec<i16> {
    mono_11k
        .iter()
        .map(|sample| (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::path::PathBuf;

    use super::*;

    /// The pipeline as it was before it streamed: the whole window decoded
    /// to one buffer, downmixed, then resampled. The streamed one must give
    /// the same print, bit for bit.
    fn reference_print(path: &Path) -> (Vec<u32>, bool) {
        let root = path.parent().expect("parent");
        let at = TrackFile::new(root, path);
        let format = format_for_path(path).expect("format");
        let mut samples: Vec<i16> = Vec::new();
        let mut layout = (0, 0);
        let decoded = super::super::probe::decode_s16_stream(
            at,
            format,
            Some(WINDOW_SECONDS),
            |rate, channels, block| {
                layout = (rate, channels);
                samples.extend_from_slice(block);
                true
            },
        )
        .expect("decodes");
        let channels = layout.1.max(1) as usize;
        let mono: Vec<f64> = samples
            .chunks(channels)
            .map(|frame| frame.iter().map(|s| f64::from(*s)).sum::<f64>() / channels as f64)
            .collect();
        let params = SincInterpolationParameters {
            sinc_len: 256,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Cubic,
            oversampling_factor: 256,
            window: WindowFunction::BlackmanHarris,
        };
        let ratio = f64::from(TARGET_RATE) / f64::from(layout.0);
        let mut resampler =
            SincFixedIn::<f64>::new(ratio, 1.0, params, CHUNK_FRAMES, 1).expect("resampler");
        let mut out: Vec<f64> = Vec::new();
        let mut chunks = mono.chunks(CHUNK_FRAMES).peekable();
        while let Some(chunk) = chunks.next() {
            let wave_in = [chunk];
            let mut wave_out = resampler.output_buffer_allocate(true);
            let (_, produced) = if chunks.peek().is_none() && chunk.len() < CHUNK_FRAMES {
                resampler.process_partial_into_buffer(Some(&wave_in), &mut wave_out, None)
            } else {
                resampler.process_into_buffer(&wave_in, &mut wave_out, None)
            }
            .expect("resamples");
            out.extend_from_slice(&wave_out[0][..produced]);
            if out.len() >= WINDOW_SAMPLES + resampler.output_delay() {
                break;
            }
        }
        let mut drained = 0usize;
        let delay = resampler.output_delay();
        while drained < delay {
            let mut wave_out = resampler.output_buffer_allocate(true);
            let produced = resampler
                .process_partial_into_buffer::<&[f64], Vec<f64>>(None, &mut wave_out, None)
                .map(|(_, produced)| produced)
                .unwrap_or(0);
            if produced == 0 {
                break;
            }
            out.extend_from_slice(&wave_out[0][..produced]);
            drained += produced;
        }
        out.truncate(WINDOW_SAMPLES);
        let config = Configuration::preset_test2();
        let mut printer = Fingerprinter::new(&config);
        printer.start(TARGET_RATE, 1).expect("starts");
        printer.consume(&quantize(&out));
        printer.finish();
        (printer.fingerprint().to_vec(), decoded.partial)
    }

    /// A PCM WAV of a gliding tone with a little noise in every channel.
    fn write_wav(path: &Path, rate: u32, channels: u16, bits: u16, frames: u64) {
        let bytes = u32::from(bits / 8);
        let data = frames * u64::from(channels) * u64::from(bytes);
        let mut file = std::io::BufWriter::new(std::fs::File::create(path).expect("creates"));
        let header_bytes = [
            b"RIFF".as_slice(),
            &((36 + data) as u32).to_le_bytes(),
            b"WAVEfmt ",
            &16u32.to_le_bytes(),
            &1u16.to_le_bytes(),
            &channels.to_le_bytes(),
            &rate.to_le_bytes(),
            &(rate * u32::from(channels) * bytes).to_le_bytes(),
            &(channels * (bits / 8)).to_le_bytes(),
            &bits.to_le_bytes(),
            b"data",
            &(data as u32).to_le_bytes(),
        ];
        for part in header_bytes {
            file.write_all(part).expect("writes");
        }
        let mut noise = 0x2545_f491_u32;
        let mut phase = 0.0f64;
        for frame in 0..frames {
            let seconds = frame as f64 / f64::from(rate);
            phase += std::f64::consts::TAU * (220.0 + 40.0 * seconds) / f64::from(rate);
            for channel in 0..channels {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                let jitter = f64::from(noise % 2001) / 1000.0 - 1.0;
                let value = 0.4 * (phase + f64::from(channel)).sin() + 0.02 * jitter;
                let full = (value * f64::from(1u32 << (bits - 1))) as i32;
                file.write_all(&full.to_le_bytes()[..bytes as usize])
                    .expect("writes");
            }
        }
        file.flush().expect("flushes");
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dn-fingerprint-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    /// The streamed print matches the whole-buffer one for every layout:
    /// short, a whole number of chunks, an odd tail, and longer than the
    /// window, at CD and high rates, mono and stereo, 16 and 24 bit.
    #[test]
    fn the_streamed_print_matches_the_whole_buffer_one() {
        let dir = scratch("parity");
        let cases: &[(u32, u16, u16, u64)] = &[
            (44_100, 2, 16, 44_100 * 7 + 333),
            (44_100, 1, 16, CHUNK_FRAMES as u64 * 40),
            (48_000, 2, 24, 48_000 * 125),
            (96_000, 2, 24, 96_000 * 9 + 1),
            (192_000, 2, 24, 192_000 * 3 + 4095),
        ];
        for (index, &(rate, channels, bits, frames)) in cases.iter().enumerate() {
            let path = dir.join(format!("case{index}.wav"));
            write_wav(&path, rate, channels, bits, frames);
            let root = path.parent().expect("parent");
            let streamed = generate_fingerprint(TrackFile::new(root, &path)).expect("prints");
            let (raw, partial) = reference_print(&path);
            let config = Configuration::preset_test2();
            let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(FingerprintCompressor::from(&config).compress(&raw));
            assert_eq!(streamed.fingerprint, expected, "case {index}");
            assert_eq!(streamed.raw_items, raw.len(), "case {index}");
            assert_eq!(streamed.partial_decode, partial, "case {index}");
            assert!(streamed.raw_items > 0, "case {index}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A frame split across the blocks the decoder hands over is downmixed
    /// whole, as one buffer would have it.
    #[test]
    fn a_frame_split_across_blocks_is_downmixed_whole() {
        let path = Path::new("split.wav");
        let samples: Vec<i16> = (0..(CHUNK_FRAMES as i16 / 2) * 6)
            .map(|i| i.wrapping_mul(37))
            .collect();
        let mut whole = Window::new(path);
        assert!(whole.push(44_100, 3, &samples));
        let mut split = Window::new(path);
        for block in samples.chunks(7) {
            assert!(split.push(44_100, 3, block));
        }
        assert_eq!(
            whole.finish().expect("whole"),
            split.finish().expect("split")
        );
    }
}
