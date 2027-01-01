//! Opt-in landing forensics gate and dynamic-range (DR) upgrade guard.
//!
//! Runs inside [`super::place`] after version/upgrade replacement planning
//! (`replaces` populated) and before AcoustID network lookup and library
//! publish, so every forensic Hold or Reject is whole-album atomic (never
//! producing mixed-master Franken-albums).
//!
//! Single-pass decode sharing:
//! - When all 3 controls are `Off`, zero decoding occurs.
//! - When any control is active and AcoustID is configured for files that have
//!   not been heard yet, the first 120 seconds of PCM are teed into Chromaprint
//!   during the same streaming decode pass.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use droppedneedle_kernel::runtime_config::sections::{DownloadPolicy, ForensicGateMode};
use droppedneedle_library::loudness::LoudnessOutcome;
use droppedneedle_library::tags::forensics::{
    FlacMd5Status, LandingAnalysis, LandingAnalysisOptions, SpectralResult, TrackForensics,
    TranscodeVerdict, album_transcode_consensus,
};
use droppedneedle_library::tags::loudness::Unanalysed;
use droppedneedle_library::tags::{AudioFormat, Fingerprint};

use super::{Deferred, Gate, IntakeBatch, Origin};
use crate::held::types::ForensicEvidence;
use crate::landing::ports::{ForensicConfinement, LandingLibrary};
use crate::landing::probe::LandedFile;
use crate::landing::specs::{Disposition, Rejection};
use crate::reason::Reason;

/// Per-track decode budget for landing forensics and on-the-fly owned DR reads.
const TRACK_FORENSICS_TIMEOUT: Duration = Duration::from_secs(20);
/// Whole-album budget for landing forensics / on-the-fly owned DR reads.
const ALBUM_FORENSICS_TIMEOUT: Duration = Duration::from_secs(120);

/// Opt-in forensic landing controls copied from [`DownloadPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForensicsPolicy {
    pub lossless_transcode_check: ForensicGateMode,
    pub flac_md5_check: ForensicGateMode,
    pub protect_dynamic_range: ForensicGateMode,
    pub dynamic_range_drop_threshold: u8,
}

impl Default for ForensicsPolicy {
    fn default() -> Self {
        Self {
            lossless_transcode_check: ForensicGateMode::Off,
            flac_md5_check: ForensicGateMode::Off,
            protect_dynamic_range: ForensicGateMode::Off,
            dynamic_range_drop_threshold: 3,
        }
    }
}

impl ForensicsPolicy {
    /// Snapshot the forensic toggles from a live [`DownloadPolicy`].
    #[must_use]
    pub fn from_download_policy(policy: &DownloadPolicy) -> Self {
        Self {
            lossless_transcode_check: policy.lossless_transcode_check,
            flac_md5_check: policy.flac_md5_check,
            protect_dynamic_range: policy.protect_dynamic_range,
            dynamic_range_drop_threshold: u8::try_from(
                policy.dynamic_range_drop_threshold.clamp(1, 10),
            )
            .unwrap_or(3),
        }
    }
}

/// Cached v3 DR/outcome facts read for an owned track during Steps 1-2.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct OwnedDrCache {
    pub dr_score: Option<f64>,
    pub loudness_outcome: Option<LoudnessOutcome>,
    pub has_v3_forensics: bool,
}

/// Per-batch decoded landing analysis cache so a library-changed retry never
/// decodes the same landed file twice when all requested checks were already
/// covered, while still re-running if a retry adds new required checks (e.g. DR).
#[derive(Debug, Default)]
pub(super) struct AnalysisCache {
    entries: HashMap<usize, (LandingAnalysisOptions, Result<LandingAnalysis, Unanalysed>)>,
}

impl AnalysisCache {
    fn get(&self, file_idx: usize) -> Option<&Result<LandingAnalysis, Unanalysed>> {
        self.entries.get(&file_idx).map(|(_, res)| res)
    }
}

const fn options_cover(cached: LandingAnalysisOptions, needed: LandingAnalysisOptions) -> bool {
    (!needed.check_md5 || cached.check_md5)
        && (!needed.check_transcode || cached.check_transcode)
        && (!needed.measure_dr || cached.measure_dr)
        && (!needed.verify_decode || cached.needs_full_track())
        && (!needed.fingerprint || cached.fingerprint)
}

/// Effective forensic modes after applying origin and gate scope rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EffectiveModes {
    md5: ForensicGateMode,
    transcode: ForensicGateMode,
    dr: ForensicGateMode,
    strict: bool,
}

impl EffectiveModes {
    fn for_batch(origin: &Origin, gate: Gate, policy: &ForensicsPolicy) -> Self {
        let cap_hold = |mode: ForensicGateMode| match mode {
            ForensicGateMode::Off => ForensicGateMode::Off,
            ForensicGateMode::Hold | ForensicGateMode::Reject => ForensicGateMode::Hold,
        };
        let floor_hold = |mode: ForensicGateMode| match mode {
            ForensicGateMode::Off => ForensicGateMode::Hold,
            other => other,
        };
        let always_hold = |_mode: ForensicGateMode| ForensicGateMode::Hold;
        match gate {
            // Explicit per-file human override ALWAYS bypasses forensic & DR checks.
            Gate::PersonChoseFile | Gate::HeldRetry => Self {
                md5: ForensicGateMode::Off,
                transcode: ForensicGateMode::Off,
                dr: ForensicGateMode::Off,
                strict: false,
            },
            // Curator Match caps all active checks to Hold for downloads so
            // matching an album never silently bypasses MD5 or Fake-FLAC checks,
            // while uploads and import-folder batches only guard DR.
            Gate::PersonChoseAlbum => match origin {
                Origin::Download {
                    strict_forensics: true,
                    ..
                } => Self {
                    md5: always_hold(policy.flac_md5_check),
                    transcode: always_hold(policy.lossless_transcode_check),
                    dr: cap_hold(policy.protect_dynamic_range),
                    strict: true,
                },
                Origin::Download {
                    strict_forensics: false,
                    ..
                } => Self {
                    md5: cap_hold(policy.flac_md5_check),
                    transcode: cap_hold(policy.lossless_transcode_check),
                    dr: cap_hold(policy.protect_dynamic_range),
                    strict: false,
                },
                Origin::Upload { .. } | Origin::Folder { .. } => Self {
                    md5: ForensicGateMode::Off,
                    transcode: ForensicGateMode::Off,
                    dr: cap_hold(policy.protect_dynamic_range),
                    strict: false,
                },
            },
            Gate::Automatic => match origin {
                // Hand-picked sources from "Pick a source" cap forensic and DR
                // guards to Hold so the person's explicit pick is never silently
                // rejected and discarded.
                Origin::Download {
                    picked_by_person: true,
                    strict_forensics: true,
                    ..
                } => Self {
                    md5: always_hold(policy.flac_md5_check),
                    transcode: always_hold(policy.lossless_transcode_check),
                    dr: cap_hold(policy.protect_dynamic_range),
                    strict: true,
                },
                Origin::Download {
                    picked_by_person: true,
                    strict_forensics: false,
                    ..
                } => Self {
                    md5: cap_hold(policy.flac_md5_check),
                    transcode: cap_hold(policy.lossless_transcode_check),
                    dr: cap_hold(policy.protect_dynamic_range),
                    strict: false,
                },
                Origin::Download {
                    picked_by_person: false,
                    strict_forensics: true,
                    ..
                } => Self {
                    md5: floor_hold(policy.flac_md5_check),
                    transcode: floor_hold(policy.lossless_transcode_check),
                    dr: policy.protect_dynamic_range,
                    strict: true,
                },
                Origin::Download {
                    picked_by_person: false,
                    strict_forensics: false,
                    ..
                } => Self {
                    md5: policy.flac_md5_check,
                    transcode: policy.lossless_transcode_check,
                    dr: policy.protect_dynamic_range,
                    strict: false,
                },
                // Uploads and import-folder batches are exempt from download-only
                // Reject policies and keep existing behavior unless explicitly held.
                Origin::Upload { .. } | Origin::Folder { .. } => Self {
                    md5: ForensicGateMode::Off,
                    transcode: ForensicGateMode::Off,
                    dr: ForensicGateMode::Off,
                    strict: false,
                },
            },
        }
    }

    const fn any_active(self, has_replaces: bool) -> bool {
        !matches!(self.md5, ForensicGateMode::Off)
            || !matches!(self.transcode, ForensicGateMode::Off)
            || (!matches!(self.dr, ForensicGateMode::Off) && has_replaces)
    }
}

/// One held file produced by a whole-album forensic hold.
pub(super) struct ForensicHold {
    pub file: usize,
    pub track: usize,
    pub reason: Reason,
    pub detail: String,
    pub forensics: ForensicEvidence,
}

/// Result of running the opt-in landing forensics & DR upgrade guard.
pub(super) enum ForensicGateOutcome {
    /// Batch passed all active forensic checks (or none were active).
    /// Carries any single-pass Chromaprint fingerprints collected along the way.
    Pass {
        precomputed_prints: HashMap<usize, Fingerprint>,
    },
    /// Batch failed in `Hold` mode: hold every file in `import` atomically.
    Hold(Vec<ForensicHold>),
    /// Batch failed in `Reject` mode: permanent rejection without holding files.
    Reject(Rejection),
}

fn is_lossless_for_spectral(file: &LandedFile) -> bool {
    let lossless = matches!(file.format, AudioFormat::Flac | AudioFormat::Wav)
        || (file.format == AudioFormat::M4a && file.header.bit_depth.is_some());
    lossless && file.header.sample_rate.unwrap_or(0) >= 44_100
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn confinement_of(origin: &Origin) -> Option<ForensicConfinement> {
    match origin {
        Origin::Download {
            downloads_folders: Some(folders),
            ..
        } => Some(ForensicConfinement::Real(folders.clone())),
        Origin::Download {
            downloads_folders: None,
            held_dir: Some(dir),
            ..
        } => Some(ForensicConfinement::AppOwned(dir.clone())),
        Origin::Download {
            downloads_folders: None,
            held_dir: None,
            ..
        } => None,
        Origin::Folder { folders, .. } => Some(ForensicConfinement::Real(folders.clone())),
        Origin::Upload { .. } => None,
    }
}

/// Evaluate the opt-in landing forensics gate and DR upgrade guard on `import`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn evaluate(
    library: &dyn LandingLibrary,
    batch: &IntakeBatch,
    import: &[(usize, usize)],
    replaces: &HashMap<usize, Vec<String>>,
    owned_dr: &HashMap<String, OwnedDrCache>,
    needs_fingerprint: &HashSet<usize>,
    cache: &mut AnalysisCache,
) -> Result<ForensicGateOutcome, Deferred> {
    if import.is_empty() {
        return Ok(ForensicGateOutcome::Pass {
            precomputed_prints: HashMap::new(),
        });
    }
    let has_replaces = import
        .iter()
        .any(|(file, _)| replaces.get(file).is_some_and(|ids| !ids.is_empty()));
    let modes = EffectiveModes::for_batch(&batch.origin, batch.gate, &batch.forensics);
    if !modes.any_active(has_replaces) {
        return Ok(ForensicGateOutcome::Pass {
            precomputed_prints: HashMap::new(),
        });
    }

    let acoustid_ready = library.acoustid_configured();
    let confinement = confinement_of(&batch.origin);
    let album_deadline = Instant::now() + ALBUM_FORENSICS_TIMEOUT;

    // Single-pass decode for every file in `import` that needs at least one check.
    for &(file_idx, _) in import {
        let landed = &batch.files[file_idx].file;
        let check_md5 =
            !matches!(modes.md5, ForensicGateMode::Off) && landed.format == AudioFormat::Flac;
        let check_transcode =
            !matches!(modes.transcode, ForensicGateMode::Off) && is_lossless_for_spectral(landed);
        let measure_dr = !matches!(modes.dr, ForensicGateMode::Off)
            && replaces.get(&file_idx).is_some_and(|ids| !ids.is_empty());
        let verify_decode = modes.strict && !(check_md5 || check_transcode || measure_dr);
        if !(check_md5 || check_transcode || measure_dr || verify_decode) {
            continue;
        }
        let options = LandingAnalysisOptions {
            check_md5,
            check_transcode,
            measure_dr,
            verify_decode,
            fingerprint: acoustid_ready && needs_fingerprint.contains(&file_idx),
        };
        let existing_opts = match cache.entries.get(&file_idx) {
            Some((cached_opts, res))
                if !matches!(res, Err(Unanalysed::OutOfTime))
                    && options_cover(*cached_opts, options) =>
            {
                continue;
            }
            Some((cached_opts, _)) => Some(*cached_opts),
            None => None,
        };
        let merged_options = match existing_opts {
            Some(prev) => LandingAnalysisOptions {
                check_md5: prev.check_md5 || options.check_md5,
                check_transcode: prev.check_transcode || options.check_transcode,
                measure_dr: prev.measure_dr || options.measure_dr,
                verify_decode: prev.verify_decode || options.verify_decode,
                fingerprint: prev.fingerprint || options.fingerprint,
            },
            None => options,
        };
        let remaining = album_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            tracing::warn!(
                file = %landed.path.display(),
                "landing forensics album timeout reached; holding batch for review"
            );
            cache
                .entries
                .insert(file_idx, (merged_options, Err(Unanalysed::OutOfTime)));
            return Ok(hold_all_timeout(import));
        }
        let budget = remaining.min(TRACK_FORENSICS_TIMEOUT);
        let result = library
            .analyse_landing_file(
                landed.path.clone(),
                confinement.clone(),
                merged_options,
                budget,
            )
            .await;
        if matches!(result, Err(Unanalysed::Unreadable)) {
            return Err(Deferred {
                reason: Reason::LibraryUnavailable,
                detail: format!(
                    "landed file {} could not be read for verification",
                    landed.file_name()
                ),
                outage: false,
            });
        }
        if matches!(result, Err(Unanalysed::OutOfTime)) {
            cache.entries.insert(file_idx, (merged_options, result));
            return Ok(hold_all_timeout(import));
        }
        cache.entries.insert(file_idx, (merged_options, result));
    }

    // Check 1: Corrupt FLAC MD5 verification (and decode-integrity failures
    // when MD5 is active).
    if !matches!(modes.md5, ForensicGateMode::Off)
        && let Some(outcome) = check_flac_md5(batch, import, cache, modes.md5)
    {
        return Ok(outcome);
    }

    // Check 1b: Truncated or undecodable files must never slip past transcode
    // or DR checks when `flac_md5_check == Off`.
    if let Some(decode_mode) = decode_integrity_mode(modes, has_replaces)
        && let Some(outcome) = check_decode_integrity(import, cache, decode_mode)
    {
        return Ok(outcome);
    }

    // Check 2: Fake-FLAC / suspect lossy transcode consensus.
    if !matches!(modes.transcode, ForensicGateMode::Off)
        && let Some(outcome) =
            check_transcode_consensus(batch, import, cache, modes.transcode, modes.strict)
    {
        return Ok(outcome);
    }

    // Check 3: Dynamic-range upgrade guard.
    if !matches!(modes.dr, ForensicGateMode::Off)
        && has_replaces
        && let Some(outcome) = check_dynamic_range(
            library,
            batch,
            import,
            replaces,
            owned_dr,
            cache,
            modes.dr,
            batch.forensics.dynamic_range_drop_threshold,
        )
        .await?
    {
        return Ok(outcome);
    }

    let mut precomputed_prints = HashMap::new();
    for &(file_idx, _) in import {
        if let Some(Ok(analysis)) = cache.get(file_idx)
            && let Some(fp) = &analysis.fingerprint
        {
            precomputed_prints.insert(file_idx, fp.clone());
        }
    }
    Ok(ForensicGateOutcome::Pass { precomputed_prints })
}

fn hold_all_timeout(import: &[(usize, usize)]) -> ForensicGateOutcome {
    let detail = "Audio verification timed out before every track finished".to_owned();
    let holds = import
        .iter()
        .map(|&(file_idx, track_idx)| ForensicHold {
            file: file_idx,
            track: track_idx,
            reason: Reason::LibraryUnavailable,
            detail: detail.clone(),
            forensics: ForensicEvidence::default(),
        })
        .collect();
    ForensicGateOutcome::Hold(holds)
}

fn decode_integrity_mode(modes: EffectiveModes, has_replaces: bool) -> Option<ForensicGateMode> {
    if modes.strict {
        return Some(modes.md5);
    }
    if !matches!(modes.transcode, ForensicGateMode::Off) {
        Some(modes.transcode)
    } else if has_replaces && !matches!(modes.dr, ForensicGateMode::Off) {
        Some(modes.dr)
    } else {
        None
    }
}

fn check_decode_integrity(
    import: &[(usize, usize)],
    cache: &AnalysisCache,
    mode: ForensicGateMode,
) -> Option<ForensicGateOutcome> {
    let mut bad: HashMap<usize, Unanalysed> = HashMap::new();
    for &(file_idx, _) in import {
        if let Some(Err(reason @ (Unanalysed::Truncated | Unanalysed::Undecodable))) =
            cache.get(file_idx)
        {
            bad.insert(file_idx, reason.clone());
        }
    }
    if bad.is_empty() {
        return None;
    }
    let summary = format!(
        "{} of {} audio file(s) are truncated or undecodable",
        bad.len(),
        import.len()
    );
    match mode {
        ForensicGateMode::Reject => Some(ForensicGateOutcome::Reject(Rejection {
            code: Reason::Corrupt,
            disposition: Disposition::Permanent,
            quarantine: None,
            detail: summary,
        })),
        ForensicGateMode::Hold => {
            let holds = import
                .iter()
                .map(|&(file_idx, track_idx)| {
                    let detail = match bad.get(&file_idx) {
                        Some(Unanalysed::Truncated) => "Audio file is truncated".to_owned(),
                        Some(Unanalysed::Undecodable) => "Audio file is undecodable".to_owned(),
                        _ => format!("Held with album: {summary}"),
                    };
                    ForensicHold {
                        file: file_idx,
                        track: track_idx,
                        reason: Reason::Corrupt,
                        detail,
                        forensics: ForensicEvidence::default(),
                    }
                })
                .collect();
            Some(ForensicGateOutcome::Hold(holds))
        }
        ForensicGateMode::Off => None,
    }
}

fn check_flac_md5(
    batch: &IntakeBatch,
    import: &[(usize, usize)],
    cache: &AnalysisCache,
    mode: ForensicGateMode,
) -> Option<ForensicGateOutcome> {
    let mut flac_count = 0usize;
    let mut md5_failed: HashSet<usize> = HashSet::new();
    let mut decode_failed: HashMap<usize, Unanalysed> = HashMap::new();
    for &(file_idx, _) in import {
        if batch.files[file_idx].file.format != AudioFormat::Flac {
            continue;
        }
        flac_count += 1;
        match cache.get(file_idx) {
            Some(Ok(analysis)) => {
                if analysis.forensics.as_ref().and_then(|f| f.flac_md5_status)
                    == Some(FlacMd5Status::Fail)
                {
                    md5_failed.insert(file_idx);
                }
            }
            Some(Err(reason @ (Unanalysed::Truncated | Unanalysed::Undecodable))) => {
                decode_failed.insert(file_idx, reason.clone());
            }
            _ => {}
        }
    }
    let bad_total = md5_failed.len() + decode_failed.len();
    if bad_total == 0 {
        return None;
    }
    let summary = if md5_failed.is_empty() {
        format!("{bad_total} of {flac_count} FLAC file(s) are truncated or undecodable")
    } else if decode_failed.is_empty() {
        format!("{bad_total} of {flac_count} FLAC file(s) failed STREAMINFO MD5 verification")
    } else {
        format!(
            "{bad_total} of {flac_count} FLAC file(s) failed MD5 verification or could not be decoded"
        )
    };
    match mode {
        ForensicGateMode::Reject => Some(ForensicGateOutcome::Reject(Rejection {
            code: Reason::Corrupt,
            disposition: Disposition::Permanent,
            quarantine: None,
            detail: summary,
        })),
        ForensicGateMode::Hold => {
            let holds = import
                .iter()
                .map(|&(file_idx, track_idx)| {
                    let is_flac = batch.files[file_idx].file.format == AudioFormat::Flac;
                    let is_md5_bad = md5_failed.contains(&file_idx);
                    let decode_err = decode_failed.get(&file_idx);
                    let detail = if is_md5_bad {
                        "FLAC audio failed STREAMINFO MD5 verification".to_owned()
                    } else if let Some(Unanalysed::Truncated) = decode_err {
                        "FLAC audio file is truncated".to_owned()
                    } else if let Some(Unanalysed::Undecodable) = decode_err {
                        "FLAC audio file is undecodable".to_owned()
                    } else {
                        format!("Held with album: {summary}")
                    };
                    let md5_mismatch = if is_md5_bad {
                        Some(true)
                    } else if decode_err.is_some() {
                        None
                    } else {
                        is_flac.then_some(false)
                    };
                    ForensicHold {
                        file: file_idx,
                        track: track_idx,
                        reason: Reason::Corrupt,
                        detail,
                        forensics: ForensicEvidence {
                            md5_mismatch,
                            ..ForensicEvidence::default()
                        },
                    }
                })
                .collect();
            Some(ForensicGateOutcome::Hold(holds))
        }
        ForensicGateMode::Off => None,
    }
}

fn check_transcode_consensus(
    batch: &IntakeBatch,
    import: &[(usize, usize)],
    cache: &AnalysisCache,
    mode: ForensicGateMode,
    strict: bool,
) -> Option<ForensicGateOutcome> {
    let mut results: Vec<SpectralResult> = Vec::new();
    let mut by_file: HashMap<usize, &TrackForensics> = HashMap::new();
    for &(file_idx, _) in import {
        if !is_lossless_for_spectral(&batch.files[file_idx].file) {
            continue;
        }
        if let Some(Ok(analysis)) = cache.get(file_idx)
            && let Some(forensics) = analysis.forensics.as_ref()
        {
            results.push(forensics.spectral_result());
            by_file.insert(file_idx, forensics);
        }
    }
    let consensus = album_transcode_consensus(&results);
    let strict_suspect = strict
        && !consensus.suspect
        && by_file
            .values()
            .any(|forensics| forensics.transcode_verdict == Some(TranscodeVerdict::Suspect));
    if !consensus.suspect && !strict_suspect {
        return None;
    }
    let cutoff_text = if consensus.suspect {
        consensus
            .median_cutoff_hz
            .map(|hz| format!("{:.1} kHz", hz as f64 / 1000.0))
    } else {
        batch
            .files
            .iter()
            .enumerate()
            .filter_map(|(file_idx, _)| by_file.get(&file_idx).copied())
            .find(|forensics| forensics.transcode_verdict == Some(TranscodeVerdict::Suspect))
            .and_then(|forensics| forensics.spectral_cutoff_hz)
            .map(|hz| format!("{:.1} kHz", hz as f64 / 1000.0))
    }
    .unwrap_or_else(|| "below lossless Nyquist".to_owned());
    let summary = if consensus.suspect {
        format!(
            "{} of {} lossless track(s) show a lossy spectral cutoff near {cutoff_text}",
            consensus.flagged_tracks, consensus.decided_tracks
        )
    } else {
        let flagged = by_file
            .values()
            .filter(|forensics| forensics.transcode_verdict == Some(TranscodeVerdict::Suspect))
            .count();
        format!(
            "{flagged} of {} lossless track(s) show a lossy spectral cutoff near {cutoff_text}",
            results.len()
        )
    };
    // Per-track strict suspect is always Hold, never a destructive Reject.
    let mode = if consensus.suspect {
        mode
    } else {
        ForensicGateMode::Hold
    };
    match mode {
        ForensicGateMode::Reject => Some(ForensicGateOutcome::Reject(Rejection {
            code: Reason::SuspectTranscode,
            disposition: Disposition::Permanent,
            quarantine: None,
            detail: summary,
        })),
        ForensicGateMode::Hold => {
            let holds = import
                .iter()
                .map(|&(file_idx, track_idx)| {
                    let analysed = by_file.get(&file_idx).copied();
                    let profile = analysed
                        .filter(|f| !f.spectral_profile.is_empty())
                        .map(|f| f.spectral_profile.clone());
                    let flagged =
                        analysed.filter(|f| f.transcode_verdict == Some(TranscodeVerdict::Suspect));
                    let (detail, forensics) = match flagged {
                        Some(f) => {
                            let track_cutoff = f
                                .spectral_cutoff_hz
                                .map(|hz| format!("{:.1} kHz", hz as f64 / 1000.0))
                                .unwrap_or_else(|| cutoff_text.clone());
                            (
                                format!(
                                    "Spectral cutoff near {track_cutoff} (likely lossy transcode)"
                                ),
                                ForensicEvidence {
                                    cutoff_hz: f.spectral_cutoff_hz,
                                    confidence: f.transcode_confidence.map(round2),
                                    spectral_profile: profile,
                                    ..ForensicEvidence::default()
                                },
                            )
                        }
                        None => (
                            format!("Held with album: {summary}"),
                            ForensicEvidence {
                                spectral_profile: profile,
                                ..ForensicEvidence::default()
                            },
                        ),
                    };
                    ForensicHold {
                        file: file_idx,
                        track: track_idx,
                        reason: Reason::SuspectTranscode,
                        detail,
                        forensics,
                    }
                })
                .collect();
            Some(ForensicGateOutcome::Hold(holds))
        }
        ForensicGateMode::Off => None,
    }
}

struct DrPair {
    file: usize,
    incoming_dr: f64,
    existing_dr: f64,
    delta: f64,
}

#[allow(clippy::too_many_arguments)]
async fn check_dynamic_range(
    library: &dyn LandingLibrary,
    _batch: &IntakeBatch,
    import: &[(usize, usize)],
    replaces: &HashMap<usize, Vec<String>>,
    owned_dr: &HashMap<String, OwnedDrCache>,
    cache: &AnalysisCache,
    mode: ForensicGateMode,
    threshold_dr: u8,
) -> Result<Option<ForensicGateOutcome>, Deferred> {
    let threshold = f64::from(threshold_dr.clamp(1, 10));
    let album_deadline = Instant::now() + ALBUM_FORENSICS_TIMEOUT;
    let mut measured_owned: HashMap<String, Option<f64>> = HashMap::new();
    let mut pairs: Vec<DrPair> = Vec::new();
    let mut incoming_by_file: HashMap<usize, f64> = HashMap::new();

    for &(file_idx, _) in import {
        let Some(old_ids) = replaces.get(&file_idx).filter(|ids| !ids.is_empty()) else {
            continue;
        };
        let Some(incoming_dr) = cache
            .get(file_idx)
            .and_then(|res| res.as_ref().ok())
            .and_then(|a| a.forensics.as_ref())
            .and_then(|f| f.dr_score)
        else {
            continue;
        };
        incoming_by_file.insert(file_idx, incoming_dr);

        let mut max_existing: Option<f64> = None;
        for old_id in old_ids {
            let existing_dr = if let Some(cached) = measured_owned.get(old_id) {
                *cached
            } else {
                let resolved = resolve_owned_dr(
                    library,
                    old_id,
                    owned_dr.get(old_id).copied().unwrap_or_default(),
                    album_deadline,
                )
                .await?;
                measured_owned.insert(old_id.clone(), resolved);
                resolved
            };
            if let Some(dr) = existing_dr {
                max_existing = Some(max_existing.map_or(dr, |prev| prev.max(dr)));
            }
        }
        if let Some(existing_dr) = max_existing {
            pairs.push(DrPair {
                file: file_idx,
                incoming_dr,
                existing_dr,
                delta: existing_dr - incoming_dr,
            });
        }
    }

    if pairs.is_empty() {
        return Ok(None);
    }

    let dropped_count = pairs.iter().filter(|p| p.delta >= threshold).count();
    let median_delta = median(pairs.iter().map(|p| p.delta).collect());
    let triggered = if pairs.len() <= 2 {
        dropped_count > 0
    } else {
        median_delta >= threshold || dropped_count * 10 >= pairs.len() * 3
    };
    if !triggered {
        return Ok(None);
    }

    let threshold_u8 = threshold_dr.clamp(1, 10);
    let summary = if median_delta >= threshold {
        let med_in = median(pairs.iter().map(|p| p.incoming_dr).collect());
        let med_old = median(pairs.iter().map(|p| p.existing_dr).collect());
        format!(
            "Dynamic range drops from DR{med_old:.1} to DR{med_in:.1} (median -{median_delta:.1} DR; threshold {threshold_u8} DR)"
        )
    } else {
        format!(
            "{dropped_count} of {} tracks drop >= {threshold_u8} DR",
            pairs.len()
        )
    };
    match mode {
        ForensicGateMode::Reject => Ok(Some(ForensicGateOutcome::Reject(Rejection {
            code: Reason::LowerDynamicRange,
            disposition: Disposition::Permanent,
            quarantine: None,
            detail: summary,
        }))),
        ForensicGateMode::Hold => {
            let pair_by_file: HashMap<usize, &DrPair> = pairs.iter().map(|p| (p.file, p)).collect();
            let holds = import
                .iter()
                .map(|&(file_idx, track_idx)| {
                    let (detail, forensics) = match pair_by_file.get(&file_idx) {
                        Some(pair) => (
                            format!(
                                "DR{:.1} vs your DR{:.1} ({summary})",
                                pair.incoming_dr, pair.existing_dr
                            ),
                            ForensicEvidence {
                                dr_score: Some(round2(pair.incoming_dr)),
                                existing_dr_score: Some(round2(pair.existing_dr)),
                                ..ForensicEvidence::default()
                            },
                        ),
                        None => (
                            format!("Held with album: {summary}"),
                            ForensicEvidence {
                                dr_score: incoming_by_file.get(&file_idx).map(|v| round2(*v)),
                                ..ForensicEvidence::default()
                            },
                        ),
                    };
                    ForensicHold {
                        file: file_idx,
                        track: track_idx,
                        reason: Reason::LowerDynamicRange,
                        detail,
                        forensics,
                    }
                })
                .collect();
            Ok(Some(ForensicGateOutcome::Hold(holds)))
        }
        ForensicGateMode::Off => Ok(None),
    }
}

async fn resolve_owned_dr(
    library: &dyn LandingLibrary,
    track_id: &str,
    cached: OwnedDrCache,
    album_deadline: Instant,
) -> Result<Option<f64>, Deferred> {
    if cached.loudness_outcome == Some(LoudnessOutcome::Unmeasurable) {
        // Never block replacing a corrupt or unmeasurable library file.
        return Ok(None);
    }
    if let Some(dr) = cached.dr_score {
        return Ok(Some(dr));
    }
    if cached.has_v3_forensics {
        // Already measured at v3 (e.g. too short or silent for DR): no need to re-read.
        return Ok(None);
    }
    let remaining = album_deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Deferred {
            reason: Reason::LibraryUnavailable,
            detail: "timed out measuring existing library tracks for dynamic range check"
                .to_owned(),
            outage: false,
        });
    }
    let budget = remaining.min(TRACK_FORENSICS_TIMEOUT);
    match library.measure_owned_track(track_id, budget).await {
        Ok(Some(summary)) if summary.outcome == LoudnessOutcome::Unmeasurable => Ok(None),
        Ok(Some(summary)) => Ok(summary.dr_score),
        Ok(None) => Ok(None),
        Err(error) => {
            tracing::warn!(
                track_id,
                %error,
                "existing library track unreadable during DR upgrade guard; failing closed"
            );
            Err(Deferred {
                reason: Reason::LibraryUnavailable,
                detail: "existing library copy could not be read for dynamic range verification"
                    .to_owned(),
                outage: false,
            })
        }
    }
}

fn median(mut values: Vec<f64>) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}
