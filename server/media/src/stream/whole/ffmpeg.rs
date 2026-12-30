//! FLAC target selection, codec classification, errors, and the ffmpeg
//! whole-file converter for the speaker audio cache.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use thiserror::Error;
use tokio::io::AsyncReadExt as _;

use super::super::transcode::{INPUT, STDERR_CAPTURE_BYTES};
use super::MAX_WHOLE_FILE_BYTES;

/// FLAC block size matching `transcode.rs` and ALAC.
const FLAC_BLOCK_SAMPLES: &str = "4096";

/// Target FLAC parameters for a converted speaker track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Target {
    /// Target sample rate in Hz (<= 48,000).
    pub sample_rate: u32,
    /// Target bit depth (`16` or `24`).
    pub bit_depth: u8,
}

impl Target {
    /// Compute the cleanest lossless FLAC target within Sonos limits.
    ///
    /// - Sample rate: preserves rates `<= 48 kHz` (`44.1`/`48`/`32`/`22.05`/`16` kHz),
    ///   downsamples multiples of 44.1 kHz (88.2/176.4/352.8 kHz) to `44_100` Hz,
    ///   and other hi-res rates (96/192/384 kHz) to `48_000` Hz.
    /// - Bit depth: `S1` / mixed / unknown (`max_bits < 24`) always caps at `16`;
    ///   `S2` (`max_bits >= 24`) uses `24` ONLY for `>16-bit` lossless sources and
    ///   `16` for `<=16-bit` or lossy sources.
    #[must_use]
    pub fn up_to_48k(
        source_rate: Option<i64>,
        source_bits: Option<i64>,
        source_lossless: bool,
        max_bits: u8,
    ) -> Self {
        let sample_rate = match source_rate {
            Some(r) if r <= 0 => 44_100,
            Some(r) if r <= 48_000 => match r {
                16_000 | 22_050 | 32_000 | 44_100 | 48_000 => r as u32,
                _ if r % 44_100 == 0 => 44_100,
                _ => 48_000,
            },
            Some(r) => {
                if r % 44_100 == 0 {
                    44_100
                } else {
                    48_000
                }
            }
            None => 44_100,
        };
        let bit_depth = if max_bits >= 24 && source_lossless && source_bits.is_some_and(|b| b > 16)
        {
            24
        } else {
            16
        };
        Self {
            sample_rate,
            bit_depth,
        }
    }
}

/// True when `codec` is a lossless audio codec.
#[must_use]
pub fn is_lossless_codec(codec: &str) -> bool {
    matches!(
        codec.to_ascii_lowercase().as_str(),
        "flac" | "alac" | "wav" | "aiff" | "aif" | "pcm" | "wv" | "ape" | "dsf" | "dff"
    )
}

/// Whether a local track must be converted through [`WholeFiles`] before a
/// Sonos room with ceiling `max_bits` (`16` for S1/mixed/unknown, `24` for S2)
/// can play it.
///
/// Inspects actual codec, sample rate, bit depth, and channel count rather
/// than trusting file extensions alone (e.g. `.m4a` holding 24-bit ALAC on S1
/// is detected via `bit_depth` and converted).
#[must_use]
pub fn sonos_needs_conversion(
    codec: &str,
    sample_rate: Option<i64>,
    bit_depth: Option<i64>,
    channels: Option<i64>,
    max_bits: u8,
) -> bool {
    let lower = codec.to_ascii_lowercase();
    let effective_codec = if lower == "m4a" && bit_depth.is_some() {
        "alac"
    } else {
        lower.as_str()
    };
    let rate_ok = sample_rate.is_some_and(|r| r > 0 && r <= 48_000);
    let ch_ok = channels.is_some_and(|c| c > 0 && c <= 2);
    match effective_codec {
        "mp3" => !(rate_ok && ch_ok),
        "aac" | "m4a" => bit_depth.is_some() || !(rate_ok && ch_ok),
        "flac" | "alac" => {
            let bits_ok = bit_depth.is_some_and(|b| b > 0 && b <= i64::from(max_bits));
            !(rate_ok && ch_ok && bits_ok)
        }
        _ => true,
    }
}

/// Errors returned while preparing or serving a cached whole file.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum WholeError {
    /// Server has no ffmpeg binary configured.
    #[error("ffmpeg is not available")]
    NoFfmpeg,
    /// Not enough free disk space on the cache volume.
    #[error("insufficient free disk space for speaker audio cache")]
    DiskFull,
    /// Cache byte budget is currently filled by pinned/in-flight files.
    #[error("speaker audio cache budget is full")]
    CacheFull,
    /// Global or per-user transcode gate is full.
    #[error("transcode capacity exhausted")]
    Capacity,
    /// Converted output exceeded the per-file ceiling.
    #[error("converted track exceeded maximum cached file size")]
    TooLarge,
    /// Conversion exited with an error or did not produce a valid file.
    #[error("audio conversion failed: {0}")]
    ConvertFailed(String),
    /// Filesystem I/O failed (sanitized kind only, never a path).
    #[error("speaker cache I/O failed: {0}")]
    Io(String),
    /// Conversion is still running past the caller's wait deadline.
    #[error("speaker audio conversion still in progress")]
    Timeout,
}

impl WholeError {
    /// True when retrying later may succeed (`503 Retry-After`); false for
    /// permanent conversion/format/size failures that should not loop forever.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::Capacity | Self::CacheFull | Self::DiskFull
        )
    }
}

/// Process seam for converting one open source file into a seekable FLAC file.
pub trait WholeConverter: Send + Sync {
    /// Whether this converter can run conversions (false when ffmpeg is absent).
    fn available(&self) -> bool;

    /// Convert `source` to a seekable FLAC file at `part_path`, writing at
    /// most `max_output_bytes` bytes.
    fn convert(
        &self,
        source: std::fs::File,
        target: Target,
        part_path: PathBuf,
        max_output_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), WholeError>> + Send>>;
}

/// Production ffmpeg whole-file converter.
#[derive(Debug, Clone)]
pub struct FfmpegWholeConverter {
    ffmpeg: Option<PathBuf>,
}

impl FfmpegWholeConverter {
    /// Build over the server's detected ffmpeg binary, if any.
    #[must_use]
    pub fn new(ffmpeg: Option<PathBuf>) -> Self {
        Self { ffmpeg }
    }

    /// Build the exact ffmpeg arguments for writing a seekable FLAC file,
    /// capping output strictly at `min(max_output_bytes, MAX_WHOLE_FILE_BYTES)`.
    #[must_use]
    pub fn build_args(target: Target, part_path: &Path, max_output_bytes: u64) -> Vec<String> {
        let mut args = vec![
            "-hide_banner".to_owned(),
            "-loglevel".to_owned(),
            "error".to_owned(),
            "-nostdin".to_owned(),
            "-i".to_owned(),
            INPUT.to_owned(),
            "-vn".to_owned(),
            "-map".to_owned(),
            "0:a:0".to_owned(),
            "-c:a".to_owned(),
            "flac".to_owned(),
            "-frame_size".to_owned(),
            FLAC_BLOCK_SAMPLES.to_owned(),
            "-ac".to_owned(),
            "2".to_owned(),
            "-ar".to_owned(),
            target.sample_rate.to_string(),
        ];
        if target.bit_depth >= 24 {
            args.push("-sample_fmt".to_owned());
            args.push("s32".to_owned());
            args.push("-bits_per_raw_sample".to_owned());
            args.push("24".to_owned());
        } else {
            args.push("-sample_fmt".to_owned());
            args.push("s16".to_owned());
        }
        // Strict write ceiling: never let ffmpeg write past either the
        // per-file cap or the cache budget left for this conversion.
        let cap = max_output_bytes.clamp(1, MAX_WHOLE_FILE_BYTES);
        args.push("-fs".to_owned());
        args.push(cap.to_string());
        args.push("-f".to_owned());
        args.push("flac".to_owned());
        args.push(part_path.to_string_lossy().into_owned());
        args
    }
}

impl WholeConverter for FfmpegWholeConverter {
    fn available(&self) -> bool {
        self.ffmpeg.is_some()
    }

    fn convert(
        &self,
        source: std::fs::File,
        target: Target,
        part_path: PathBuf,
        max_output_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), WholeError>> + Send>> {
        let ffmpeg = self.ffmpeg.clone();
        Box::pin(async move {
            let Some(bin) = ffmpeg else {
                return Err(WholeError::NoFfmpeg);
            };
            let args = Self::build_args(target, &part_path, max_output_bytes);
            let mut child = tokio::process::Command::new(&bin)
                .args(&args)
                .stdin(std::process::Stdio::from(source))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|err| WholeError::ConvertFailed(err.kind().to_string()))?;
            let stderr_pipe = child.stderr.take();
            let stderr_fut = async move {
                let mut captured = Vec::new();
                if let Some(mut pipe) = stderr_pipe {
                    let mut buf = [0u8; 2048];
                    loop {
                        match pipe.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let take =
                                    n.min(STDERR_CAPTURE_BYTES.saturating_sub(captured.len()));
                                if take > 0 {
                                    captured.extend_from_slice(&buf[..take]);
                                }
                            }
                        }
                    }
                }
                String::from_utf8_lossy(&captured).into_owned()
            };
            let (status_res, stderr_text) = tokio::join!(child.wait(), stderr_fut);
            let status = status_res.map_err(|err| WholeError::Io(err.kind().to_string()))?;
            if status.success() {
                Ok(())
            } else {
                tracing::warn!(
                    exit_code = ?status.code(),
                    stderr = %stderr_text,
                    "speaker whole-file ffmpeg exited nonzero"
                );
                let reason = match status.code() {
                    Some(code) => format!("exited with status {code}"),
                    None => "terminated by signal".to_owned(),
                };
                Err(WholeError::ConvertFailed(reason))
            }
        })
    }
}
