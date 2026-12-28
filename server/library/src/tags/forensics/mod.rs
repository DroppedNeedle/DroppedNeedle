//! Unified single-pass audio forensics & mastering metrics engine.
//!
//! Computes FLAC STREAMINFO MD5 verification, MSB-normalized effective bit
//! depth, EBU R128 LRA, Pleasurize/TT DR14, 4x oversampled BS.1770-4 True Peak,
//! 80-bin waveform peak envelope, and sparse 4096-point spectral cutoff in one
//! streaming decode pass alongside ReplayGain integrated loudness.
//!
//! Also provides [`analyse_for_landing`] so Acquire's intake pipeline can run
//! forensics and optional first-120s Chromaprint fingerprinting in a single
//! decode pass (with zero Chromaprint allocation when disabled, and early
//! 120-second stop when forensics are disabled).

pub mod bit_depth;
pub mod dynamics;
pub mod md5;
pub mod spectral;
pub mod waveform;

#[cfg(test)]
mod tests;

use std::time::Instant;

use droppedneedle_kernel::spelled;
use serde::{Deserialize, Serialize};
use symphonia::core::audio::GenericAudioBufferRef;
use utoipa::ToSchema;

use self::bit_depth::BitDepthSink;
use self::dynamics::{DrMeter, LraMeter, TruePeakMeter};
use self::md5::FlacMd5Sink;
use self::spectral::SpectralSink;
use self::waveform::WaveformSink;
use super::fingerprint::{Fingerprint, StreamingFingerprinter};
use super::loudness::Unanalysed;
use super::probe::{StreamMeta, decode_stream_raw};
use super::{TagsError, TrackFile, format_for_path};

pub use self::spectral::{AlbumTranscodeConsensus, SpectralResult, album_transcode_consensus};
pub use self::waveform::WAVEFORM_BINS;

/// Stored FLAC `STREAMINFO` MD5 verification verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlacMd5Status {
    Pass,
    Fail,
    Unset,
}

spelled!(FlacMd5Status {
    Pass => "pass",
    Fail => "fail",
    Unset => "unset",
});

/// Stored lossless spectral cutoff / transcode analysis verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscodeVerdict {
    Clean,
    Suspect,
    UpsampledHires,
    Inconclusive,
}

spelled!(TranscodeVerdict {
    Clean => "clean",
    Suspect => "suspect",
    UpsampledHires => "upsampled_hires",
    Inconclusive => "inconclusive",
});

/// Typed reason an indexed track was recorded as `outcome = 'unmeasurable'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnmeasurableReason {
    Undecodable,
    Truncated,
    OutOfTime,
    Reshaped,
}

spelled!(UnmeasurableReason {
    Undecodable => "undecodable",
    Truncated => "truncated",
    OutOfTime => "out_of_time",
    Reshaped => "reshaped",
});

/// Compact album-level mastering integrity badge.
///
/// Precedence: `Corrupt > Suspect > Padded > Verified`. Lossy-only or
/// unmeasured lossless albums return `None` (never `Verified`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlbumIntegrityStatus {
    Corrupt,
    Suspect,
    Padded,
    Verified,
}

spelled!(AlbumIntegrityStatus {
    Corrupt => "corrupt",
    Suspect => "suspect",
    Padded => "padded",
    Verified => "verified",
});

/// Shared SQL `CASE` expression computing an album's compact mastering
/// integrity status over indexed tracks alias `t` joined to
/// `library_loudness_measurements lm`.
///
/// Requires ALL indexed tracks on the album to be lossless and v3-verified
/// (never returning `'verified'` for mixed lossless + lossy albums).
#[macro_export]
macro_rules! album_integrity_sql {
    () => {
        "CASE \
         WHEN MAX(CASE WHEN lm.outcome = 'unmeasurable' OR (lm.measure_version >= 3 AND lm.flac_md5_status = 'fail') THEN 1 ELSE 0 END) = 1 THEN 'corrupt' \
         WHEN MAX(CASE WHEN lm.measure_version >= 3 AND lm.transcode_verdict = 'suspect' THEN 1 ELSE 0 END) = 1 THEN 'suspect' \
         WHEN MAX(CASE WHEN lm.measure_version >= 3 AND lm.bit_depth_padded = 1 THEN 1 ELSE 0 END) = 1 THEN 'padded' \
         WHEN COUNT(*) > 0 \
         AND COUNT(*) = SUM(CASE WHEN (t.file_format = 'flac' AND lm.measure_version >= 3 AND lm.outcome = 'measured' AND lm.flac_md5_status = 'pass') \
         OR ((t.file_format = 'wav' OR (t.file_format = 'm4a' AND t.bit_depth IS NOT NULL)) AND lm.measure_version >= 3 AND lm.outcome = 'measured') \
         THEN 1 ELSE 0 END) THEN 'verified' \
         ELSE NULL END"
    };
}

/// Full mastering & forensic measurements captured for one decoded track.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackForensics {
    pub dr_score: Option<f64>,
    pub lra_lu: Option<f64>,
    pub true_peak_linear: f64,
    pub true_peak_dbtp: Option<f64>,
    pub flac_md5_status: Option<FlacMd5Status>,
    pub transcode_verdict: Option<TranscodeVerdict>,
    pub spectral_cutoff_hz: Option<i64>,
    pub transcode_confidence: Option<f64>,
    pub spectral_cliff_drop_db: Option<f64>,
    pub spectral_pre_cliff_db: Option<f64>,
    pub bit_depth_padded: Option<bool>,
    pub effective_bit_depth: Option<u8>,
    pub waveform: Vec<u8>,
}

impl TrackForensics {
    /// Extract the spectral subset for album-level transcode consensus.
    #[must_use]
    pub fn spectral_result(&self) -> SpectralResult {
        SpectralResult {
            verdict: self.transcode_verdict,
            cutoff_hz: self.spectral_cutoff_hz,
            confidence: self.transcode_confidence,
            cliff_drop_db: self.spectral_cliff_drop_db,
            pre_cliff_db: self.spectral_pre_cliff_db,
        }
    }
}

/// Composed streaming collector driven packet-by-packet during one decode pass.
pub(crate) struct ForensicsCollector {
    md5: FlacMd5Sink,
    bit_depth: BitDepthSink,
    lra: Option<LraMeter>,
    dr: Option<DrMeter>,
    true_peak: Option<TruePeakMeter>,
    waveform: Option<WaveformSink>,
    spectral: Option<SpectralSink>,
}

impl ForensicsCollector {
    /// Full v3 library loudness + forensics pass (all sinks enabled).
    #[must_use]
    pub(crate) fn full(meta: &StreamMeta) -> Self {
        Self {
            md5: FlacMd5Sink::new(meta),
            bit_depth: BitDepthSink::new(meta),
            lra: Some(LraMeter::new()),
            dr: Some(DrMeter::new(meta.sample_rate, meta.channels as usize)),
            true_peak: Some(TruePeakMeter::new(meta.sample_rate, meta.channels as usize)),
            waveform: Some(WaveformSink::new()),
            spectral: Some(SpectralSink::new(meta)),
        }
    }

    /// Selective collector for Acquire's landing gate (enables only the sinks
    /// requested by policy).
    #[must_use]
    pub(crate) fn for_landing(meta: &StreamMeta, options: LandingAnalysisOptions) -> Self {
        Self {
            md5: if options.check_md5 {
                FlacMd5Sink::new(meta)
            } else {
                FlacMd5Sink::disabled()
            },
            bit_depth: BitDepthSink::new(meta),
            lra: None,
            dr: options
                .measure_dr
                .then(|| DrMeter::new(meta.sample_rate, meta.channels as usize)),
            true_peak: None,
            waveform: None,
            spectral: options.check_transcode.then(|| SpectralSink::new(meta)),
        }
    }

    /// Push one 100 ms K-weighted sub-block mean energy from `loudness::Meter`.
    pub(crate) fn push_lra_100ms(&mut self, energy: f64) {
        if let Some(lra) = &mut self.lra {
            lra.push_100ms(energy);
        }
    }

    /// Feed raw integer/float buffer + contiguous planar `f32` scratch slices.
    pub(crate) fn feed(&mut self, raw: &GenericAudioBufferRef<'_>, planar: &[Vec<f32>]) {
        self.md5.feed(raw);
        self.bit_depth.feed(raw);
        if let Some(dr) = &mut self.dr {
            dr.feed_planar(planar);
        }
        if let Some(tp) = &mut self.true_peak {
            tp.feed_planar(planar);
        }
        if let Some(wf) = &mut self.waveform {
            wf.feed_planar(planar);
        }
        if let Some(sp) = &mut self.spectral {
            sp.feed_planar(planar);
        }
    }

    #[must_use]
    pub(crate) fn finish(self) -> TrackForensics {
        let flac_md5_status = self.md5.finish();
        let (effective_bit_depth, bit_depth_padded) = self.bit_depth.finish();
        let lra_lu = self.lra.and_then(LraMeter::finish);
        let dr_score = self.dr.and_then(DrMeter::finish);
        let (true_peak_linear, true_peak_dbtp) =
            self.true_peak.map_or((0.0, None), TruePeakMeter::finish);
        let waveform = self.waveform.map_or_else(Vec::new, WaveformSink::finish);
        let spectral = self
            .spectral
            .map_or_else(SpectralResult::not_applicable, SpectralSink::finish);

        TrackForensics {
            dr_score,
            lra_lu,
            true_peak_linear,
            true_peak_dbtp,
            flac_md5_status,
            transcode_verdict: spectral.verdict,
            spectral_cutoff_hz: spectral.cutoff_hz,
            transcode_confidence: spectral.confidence,
            spectral_cliff_drop_db: spectral.cliff_drop_db,
            spectral_pre_cliff_db: spectral.pre_cliff_db,
            bit_depth_padded,
            effective_bit_depth,
            waveform,
        }
    }
}

/// Which checks Acquire's landing intake needs from a single decode pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LandingAnalysisOptions {
    pub check_md5: bool,
    pub check_transcode: bool,
    pub measure_dr: bool,
    pub fingerprint: bool,
}

impl LandingAnalysisOptions {
    /// True when any full-track forensic sink is requested.
    #[must_use]
    pub const fn needs_full_track(self) -> bool {
        self.check_md5 || self.check_transcode || self.measure_dr
    }

    /// True when nothing at all needs decoding.
    #[must_use]
    pub const fn is_noop(self) -> bool {
        !self.needs_full_track() && !self.fingerprint
    }
}

/// Single-pass landing result handed back to Acquire's intake pipeline.
#[derive(Debug, Clone, PartialEq)]
pub struct LandingAnalysis {
    pub forensics: Option<TrackForensics>,
    pub fingerprint: Option<Fingerprint>,
}

/// Decode a landed file once to produce any combination of forensics (FLAC MD5,
/// spectral cutoff, DR14) and optional first-120s Chromaprint fingerprint.
///
/// - When `options.fingerprint` is `false`, zero Chromaprint/resampler memory
///   is allocated.
/// - When `options.needs_full_track()` is `false` and `options.fingerprint` is
///   `true`, decoding stops as soon as the 120-second fingerprint window is
///   filled.
pub fn analyse_for_landing(
    at: TrackFile<'_>,
    options: LandingAnalysisOptions,
    deadline: Instant,
) -> Result<LandingAnalysis, Unanalysed> {
    if options.is_noop() {
        return Ok(LandingAnalysis {
            forensics: None,
            fingerprint: None,
        });
    }
    let format = format_for_path(at.path()).map_err(|_| Unanalysed::Undecodable)?;
    let full_track = options.needs_full_track();

    // Header duration for Chromaprint (matches `generate_fingerprint`).
    let header_duration = if options.fingerprint {
        super::read::read_scan_metadata(at, format)
            .ok()
            .and_then(|(_, header)| header.duration_seconds)
            .filter(|s| *s > 0.0)
    } else {
        None
    };

    struct LandingState {
        meta: StreamMeta,
        collector: Option<ForensicsCollector>,
        fingerprinter: Option<StreamingFingerprinter>,
        initialized: bool,
        sample_rate: u32,
        channels: u32,
        total_frames: u64,
    }

    let mut ended: Option<Unanalysed> = None;
    let mut reshaped = false;
    let mut packets = 0u32;

    let decoded = decode_stream_raw(
        at,
        format,
        |meta| LandingState {
            meta: meta.clone(),
            collector: None,
            fingerprinter: None,
            initialized: false,
            sample_rate: 0,
            channels: 0,
            total_frames: 0,
        },
        |state, rate, ch, raw, planar| {
            if rate == 0 || ch == 0 {
                ended = Some(Unanalysed::Undecodable);
                return false;
            }
            if !state.initialized {
                state.initialized = true;
                state.sample_rate = rate;
                state.channels = ch;
                state.meta.sample_rate = rate;
                state.meta.channels = ch;
                state.collector =
                    full_track.then(|| ForensicsCollector::for_landing(&state.meta, options));
                state.fingerprinter = options
                    .fingerprint
                    .then(|| StreamingFingerprinter::new(rate, ch, at.path()).ok())
                    .flatten();
            } else if rate != state.sample_rate || ch != state.channels {
                reshaped = true;
                return false;
            }
            let frames = planar.first().map_or(0, Vec::len);
            state.total_frames = state.total_frames.saturating_add(frames as u64);

            if let Some(c) = &mut state.collector {
                c.feed(raw, planar);
            }
            if let Some(fp) = &mut state.fingerprinter {
                if !fp.is_full() && fp.feed_planar(planar).is_err() {
                    state.fingerprinter = None;
                } else if !full_track && header_duration.is_some() && fp.is_full() {
                    return false;
                }
            }

            packets += 1;
            if packets.is_multiple_of(64) && Instant::now() > deadline {
                ended = Some(Unanalysed::OutOfTime);
                return false;
            }
            true
        },
    );

    if let Some(ended) = ended {
        return Err(ended);
    }

    match decoded {
        Ok((state, end)) => {
            if reshaped {
                return Err(Unanalysed::Reshaped);
            }
            if full_track {
                if end.transient_io {
                    return Err(Unanalysed::Unreadable);
                }
                if end.truncated && !end.wobbled {
                    return Err(Unanalysed::Truncated);
                }
                if end.wobbled || end.heard_frames == 0 {
                    return Err(Unanalysed::Undecodable);
                }
            } else if end.heard_frames == 0 {
                if end.transient_io {
                    return Err(Unanalysed::Unreadable);
                }
                return Err(Unanalysed::Undecodable);
            }

            let duration_secs = header_duration.unwrap_or_else(|| {
                if state.sample_rate > 0 {
                    state.total_frames as f64 / f64::from(state.sample_rate)
                } else {
                    0.0
                }
            });
            let fingerprint = state
                .fingerprinter
                .and_then(|fp| fp.finish(duration_secs, end.wobbled).ok());
            let forensics = state.collector.map(ForensicsCollector::finish);
            Ok(LandingAnalysis {
                forensics,
                fingerprint,
            })
        }
        Err(TagsError::Io { .. }) => Err(Unanalysed::Unreadable),
        Err(_) => Err(Unanalysed::Undecodable),
    }
}
