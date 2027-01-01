//! Target construction, confinement, AcoustID hearing decisions, and hold-item helpers.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::confine::{Landed, Place, place};
use super::decision::{Decision, Outcome, decide};
use super::hold::HoldItem;
use super::matching::{FilePlan, FoundRelease, MatchSummary};
use super::ports::LandingLibrary;
use super::probe::{LandedFile, Landing};
use super::specs::{Check, Disposition, QualityPolicy, Rejection, Target, Verdict};
use super::{Reported, acoustid_unavailable, lexical_absolute, matching, specs};
use crate::downloads::plan::{PlannedAlbum, TaskPlan};
use crate::downloads::sources::SourceHandle;
use crate::downloads::store::{TaskDetails, TaskRow};
use crate::edition::EditionMode;
use crate::held::store::{ForensicEvidence, HeldRoot, NewFile, Pairing as HeldPairing};
use crate::reason::Reason;
use droppedneedle_library::identify::sources::AcoustIdUnavailable;
use droppedneedle_library::identify::sources::HeardAudio;
use droppedneedle_library::matching::score::{MERGE_LOOKUPS, TrackPair};
use droppedneedle_providers::acoustid::AcoustIdEvidence;

/// What the task asked for, from its row, details, and plan.
pub fn target_for(task: &TaskRow, details: &TaskDetails, plan: &TaskPlan) -> Target {
    let release_mbid = details
        .release_mbid
        .clone()
        .or_else(|| plan.release_mbid.clone())
        .map(|mbid| mbid.trim().to_ascii_lowercase())
        .filter(|mbid| !mbid.is_empty());
    let edition_mode = if task.download_type == "album" {
        plan.edition_mode(details.release_mbid.as_deref())
    } else {
        EditionMode::Pinned
    };
    let expected_track_count =
        (!plan.expected_tracks.is_empty()).then_some(plan.expected_tracks.len());
    let expected_single_title = (plan.expected_tracks.len() == 1)
        .then(|| plan.expected_tracks[0].title.clone())
        .flatten()
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty());
    Target {
        artist_name: task.artist_name.clone(),
        album_title: task.album_title.clone(),
        release_group_mbid: task.release_group_mbid.trim().to_ascii_lowercase(),
        release_mbid,
        edition_mode,
        year: details.year,
        is_track: task.download_type == "track",
        recording_mbid: task
            .recording_mbid
            .as_deref()
            .map(str::trim)
            .filter(|mbid| !mbid.is_empty())
            .map(str::to_ascii_lowercase),
        track_title: details.track_title.clone(),
        origin: task.origin.as_str().to_owned(),
        album_version: task.download_type == "track" && plan.album_version,
        album_copy_proven: false,
        album_positions: plan.track_album.as_ref().map(|album| {
            (
                plan.release_mbid
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase(),
                album.wanted.clone(),
            )
        }),
        expected_sizes: HashMap::new(),
        wait_for_files: false,
        album_wanted: plan
            .album_wanted
            .iter()
            .map(|at| (at.disc.max(1), at.track))
            .collect(),
        planned_album: planned_album(details, plan),
        quality_waived: false,
        picked_by_person: false,
        writes_tags: false,
        expected_track_count,
        expected_single_title,
        health_replace_ids: plan
            .health_replace
            .as_ref()
            .map(|health| {
                health
                    .targets
                    .iter()
                    .map(|target| target.local_track_id.clone())
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default(),
    }
}

/// The copy the download joins, only while the plan's release is the one
/// asked for.
pub(super) fn planned_album(details: &TaskDetails, plan: &TaskPlan) -> Option<PlannedAlbum> {
    let planned = plan.planned_album.clone()?;
    let asked = details
        .release_mbid
        .as_deref()
        .or(plan.release_mbid.as_deref())?
        .trim();
    let same = [
        Some(planned.release_mbid.as_str()),
        plan.release_mbid.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|held| held.trim().eq_ignore_ascii_case(asked));
    same.then_some(planned)
}

/// The reported paths as they sit inside the client's downloads folders,
/// without anything inside the library: a download client (or plugin)
/// naming library files must never have them imported, held, or removed as
/// download sources. One path outside the folders, or reached through a
/// link, refuses the whole landing before anything is read. A path whose
/// folder cannot be resolved right now is left out, so the landing reads
/// as missing files and waits like any other. Blocking.
pub(super) fn confine(landed: Landed, libraries: &[PathBuf]) -> Result<Vec<Reported>, Rejection> {
    let mut kept = Vec::with_capacity(landed.files.len());
    let mut refused = 0usize;
    for file in landed.files {
        let resolved = match place(&file.path, &landed.mounts) {
            Place::Inside(resolved) => resolved,
            Place::Outside => {
                tracing::warn!(
                    path = %file.path.display(),
                    "reported path is outside the client's downloads folder or behind a link; refused"
                );
                refused += 1;
                continue;
            }
            Place::Unknown => {
                tracing::warn!(
                    path = %file.path.display(),
                    "the client's downloads folder cannot be resolved right now; path not read"
                );
                continue;
            }
        };
        if libraries.iter().any(|dir| resolved.starts_with(dir)) {
            tracing::warn!(
                path = %file.path.display(),
                "download client reported a path inside the library; ignored"
            );
            continue;
        }
        kept.push(Reported {
            path: resolved,
            size: file.size,
        });
    }
    if refused > 0 {
        return Err(Rejection {
            code: Reason::OutsideDownloadsFolder,
            disposition: Disposition::LocalFault,
            quarantine: None,
            detail: format!(
                "{refused} reported path(s) are outside the client's downloads folder or reached through a link"
            ),
        });
    }
    Ok(kept)
}

/// Whether this attempt fetched exactly the candidate a person picked, as
/// its journaled handle records. A handle that does not decode is not.
pub(super) fn attempt_pinned(task_id: &str, handle: Option<&str>) -> bool {
    let Some(json) = handle.filter(|json| !json.is_empty()) else {
        return false;
    };
    match serde_json::from_str::<SourceHandle>(json) {
        Ok(handle) => handle.pinned,
        Err(error) => {
            tracing::warn!(task_id, %error, "attempt handle does not decode; not a pinned pick");
            false
        }
    }
}

/// The file names the client reported for this attempt, as it named them
/// in the attempt's journaled handle.
pub(super) fn remote_names(task_id: &str, handle: Option<&str>) -> Vec<String> {
    let Some(json) = handle.filter(|json| !json.is_empty()) else {
        return Vec::new();
    };
    match serde_json::from_str::<SourceHandle>(json) {
        Ok(handle) => {
            let mut names = handle.filenames;
            names.sort();
            names.dedup();
            names
        }
        Err(error) => {
            tracing::warn!(task_id, %error, "attempt handle does not decode; no remote names");
            Vec::new()
        }
    }
}

/// For a single taken from its album as the person chose: AcoustID hearing
/// the recording the file's own tags name (the album's copy of the song)
/// counts as hearing the requested one. Every file about to import is
/// asked, once; another recording still holds a file unless its measured
/// length vouches for the track. `heard` unchanged when no file is such a
/// copy. An error when AcoustID could not be reached.
pub(super) async fn own_album_recording_agrees(
    landing: &Landing,
    matched: &MatchSummary,
    plan: &FilePlan,
    heard: Option<HashMap<String, HeardAudio>>,
    library: &dyn LandingLibrary,
) -> Result<Option<HashMap<String, HeardAudio>>, AcoustIdUnavailable> {
    let Some(found) = matched.best() else {
        return Ok(heard);
    };
    let needs_parent_check = plan.import.iter().any(|(file, _)| {
        matched.album_copies.contains_key(file)
            || (*file == 0
                && matches!(
                    matched.single_from_parent,
                    Some(matching::SingleFromParent::Retag {
                        parent_recording_id: Some(_),
                        ..
                    })
                ))
    });
    if !needs_parent_check {
        return Ok(heard);
    }
    let mut heard = match heard {
        Some(heard) => heard,
        None => {
            let files = plan
                .import
                .iter()
                .map(|(file, _)| (file.to_string(), landing.audio[*file].path.clone()))
                .collect();
            library
                .fingerprints_detailed(
                    files,
                    droppedneedle_providers::RequestPriority::BackgroundSync,
                )
                .await?
        }
    };
    for (file, track) in &plan.import {
        let key = file.to_string();
        let Some(audio) = heard.get_mut(&key) else {
            continue;
        };
        if matching::heard_own_album_recording(matched, *file, &audio.recording_ids) {
            audio
                .recording_ids
                .push(found.release.tracks[*track].recording_id.clone());
        }
    }
    Ok(Some(heard))
}

/// Most merged-recording lookups per artist-mismatch landing.
const HEARD_MERGE_LOOKUPS: usize = 15;

/// Why [`decide_hearing`] asked AcoustID for the landed files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HearingReason {
    /// Untagged files waiting for audio proof of who they are by.
    ArtistEvidence,
    /// Artist-credit mismatch waiting for audio confirmation of the recording(s).
    ArtistMismatch,
    /// 1-track single landed from a parent album/EP with a differing recording
    /// MBID, waiting for AcoustID confirmation.
    SingleFromParent,
}

/// The decision, and AcoustID's resolved answer when it was asked. Audio is
/// decoded only when it can change the decision: untagged files whose only
/// hold is `artist_evidence`, or an artist-credit mismatch whose only hold is
/// `close_album_match` with [`Reason::WeakMatch`] and [`specs::artist_only_mismatch`].
/// Then a fingerprint is the last evidence that can let them import, and an
/// outage waits.
pub(super) async fn decide_hearing(
    target: &Target,
    landing: &Landing,
    policy: &QualityPolicy,
    matched: &MatchSummary,
    checks: Vec<Check>,
    library: &dyn LandingLibrary,
) -> (Decision, Option<HashMap<String, HeardAudio>>) {
    let mut unheard = decide(target, landing, policy, matched, None, checks.clone());
    let mut holding = unheard
        .checks
        .iter()
        .filter(|check| !matches!(check.verdict, Verdict::Accept { .. }));
    let sole_check = match (holding.next(), holding.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    };
    let Some(found) = matched.best() else {
        return (unheard, None);
    };
    let reason = match sole_check {
        Some(check) if check.spec == "artist_evidence" => HearingReason::ArtistEvidence,
        Some(check)
            if check.spec == "close_album_match"
                && matches!(
                    check.verdict,
                    Verdict::Hold {
                        code: Reason::WeakMatch,
                        ..
                    }
                ) =>
        {
            if matches!(
                matched.single_from_parent,
                Some(matching::SingleFromParent::NeedsHearing { .. })
            ) {
                HearingReason::SingleFromParent
            } else if specs::artist_only_mismatch(target, landing, found) {
                HearingReason::ArtistMismatch
            } else {
                return (unheard, None);
            }
        }
        _ => return (unheard, None),
    };
    let pairs: Vec<&TrackPair> = match reason {
        HearingReason::ArtistEvidence | HearingReason::SingleFromParent => {
            found.scored.pairs.iter().collect()
        }
        HearingReason::ArtistMismatch => specs::checked_pairs(target, landing, found),
    };
    let files: Vec<(String, PathBuf)> = pairs
        .iter()
        .filter_map(|pair| {
            landing
                .audio
                .get(pair.local)
                .map(|file| (pair.local.to_string(), file.path.clone()))
        })
        .collect();
    let heard_detailed = match library
        .fingerprints_detailed(
            files,
            droppedneedle_providers::RequestPriority::BackgroundSync,
        )
        .await
    {
        Ok(heard) => heard,
        Err(unavailable) => {
            unheard.outcome = Outcome::Reject(acoustid_unavailable(unavailable));
            return (unheard, None);
        }
    };
    let heard_ids: HashMap<String, Vec<String>> = heard_detailed
        .iter()
        .map(|(key, audio)| (key.clone(), audio.recording_ids.clone()))
        .collect();
    let Some(proof) =
        heard_through_merges(target, landing, found, &pairs, &heard_ids, reason, library).await
    else {
        unheard.outcome = Outcome::Reject(Rejection {
            code: Reason::MusicbrainzUnavailable,
            disposition: Disposition::Temporary,
            quarantine: None,
            detail: "MusicBrainz could not be reached to follow a merged recording".to_owned(),
        });
        return (unheard, None);
    };
    let decision = decide(target, landing, policy, matched, Some(&proof), checks);
    let detailed_proof: HashMap<String, HeardAudio> = proof
        .into_iter()
        .map(|(key, recording_ids)| {
            let top_evidence = heard_detailed
                .get(&key)
                .and_then(|audio| audio.top_evidence.clone());
            (
                key,
                HeardAudio {
                    recording_ids,
                    top_evidence,
                },
            )
        })
        .collect();
    (decision, Some(detailed_proof))
}

/// `heard` with merged recordings resolved for `pairs`: a heard id MusicBrainz
/// merged into that paired track's recording counts as that recording, both for
/// the landing proof and for the import fingerprint check on that same pairing.
/// Already-matched pairs are skipped; lookups are capped per reason (each id
/// once) and stop early when an artist-mismatch strict majority becomes
/// impossible. `None` when a lookup failed and the proof still falls short: an
/// outage is not evidence against the files, so they wait.
async fn heard_through_merges(
    target: &Target,
    landing: &Landing,
    found: &FoundRelease,
    pairs: &[&TrackPair],
    heard: &HashMap<String, Vec<String>>,
    reason: HearingReason,
    library: &dyn LandingLibrary,
) -> Option<HashMap<String, Vec<String>>> {
    let proved = |proof: &HashMap<String, Vec<String>>| match reason {
        HearingReason::ArtistEvidence => {
            specs::artist_proof(target, landing, found, Some(proof)).is_some()
        }
        HearingReason::ArtistMismatch => {
            specs::artist_mismatch_proof(target, landing, found, Some(proof)).is_some()
        }
        HearingReason::SingleFromParent => proof.get("0").is_some_and(|recs| {
            found.release.tracks.first().is_some_and(|track| {
                !track.recording_id.is_empty()
                    && recs
                        .iter()
                        .any(|rec| rec.eq_ignore_ascii_case(&track.recording_id))
            })
        }),
    };
    let mut proof = heard.clone();
    if proved(&proof) {
        return Some(proof);
    }
    let lookup_cap = match reason {
        HearingReason::ArtistEvidence | HearingReason::SingleFromParent => MERGE_LOOKUPS,
        HearingReason::ArtistMismatch => HEARD_MERGE_LOOKUPS,
    };
    let mut answered = 0usize;
    let mut agreed = 0usize;
    let mut unresolved: Vec<&TrackPair> = Vec::new();
    for &pair in pairs {
        let Some(track) = found.release.tracks.get(pair.track) else {
            continue;
        };
        let Some(recordings) = proof
            .get(&pair.local.to_string())
            .filter(|recordings| !recordings.is_empty())
        else {
            continue;
        };
        answered += 1;
        if recordings
            .iter()
            .any(|recording| recording.eq_ignore_ascii_case(&track.recording_id))
        {
            agreed += 1;
        } else {
            unresolved.push(pair);
        }
    }
    let mut remaining_unresolved = unresolved.len();
    let mut failed = false;
    let mut canonical: HashMap<String, Option<String>> = HashMap::new();
    for pair in unresolved {
        if reason == HearingReason::ArtistMismatch && agreed + remaining_unresolved <= answered / 2
        {
            break;
        }
        remaining_unresolved -= 1;
        let Some(track) = found.release.tracks.get(pair.track) else {
            continue;
        };
        let wanted = &track.recording_id;
        let Some(recordings) = proof.get_mut(&pair.local.to_string()) else {
            continue;
        };
        for recording in recordings.clone() {
            let id = recording.to_ascii_lowercase();
            if !canonical.contains_key(&id) {
                if canonical.len() >= lookup_cap {
                    break;
                }
                let answer = library
                    .canonical_recording(&id, droppedneedle_providers::RequestPriority::BackgroundSync)
                    .await
                    .unwrap_or_else(|error| {
                        tracing::info!(error = %error.0, recording = id, "merged recording not looked up");
                        failed = true;
                        None
                    });
                canonical.insert(id.clone(), answer);
            }
            if canonical
                .get(&id)
                .and_then(Option::as_deref)
                .is_some_and(|merged| merged.eq_ignore_ascii_case(wanted))
            {
                recordings.push(wanted.clone());
                agreed += 1;
                break;
            }
        }
    }
    (!failed || proved(&proof)).then_some(proof)
}

/// The real path of `path`: its longest existing ancestor resolved through
/// any symlinks, with any non-existent trailing components added back.
pub(crate) fn resolve_existing(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let normalized = lexical_absolute(path).unwrap_or_else(|| path.to_path_buf());
    let mut missing = Vec::new();
    let mut existing = normalized.as_path();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(real) => {
                return missing
                    .iter()
                    .rev()
                    .fold(real, |path: PathBuf, part| path.join(part));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                    break;
                };
                missing.push(name.to_owned());
                existing = parent;
            }
            Err(_) => break,
        }
    }
    normalized
}

/// Library and neighbour folders as the filesystem resolves them, including
/// existing symlinked ancestors of folders not yet created.
pub(crate) fn canonical_dirs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    dirs.iter().map(|dir| resolve_existing(dir)).collect()
}

/// The deepest folder holding every landed audio file.
pub(super) fn common_parent(files: &[LandedFile]) -> PathBuf {
    let mut parents = files.iter().filter_map(|file| file.path.parent());
    let Some(first) = parents.next() else {
        return PathBuf::new();
    };
    let mut common = first.to_path_buf();
    for parent in parents {
        while !parent.starts_with(&common) {
            if !common.pop() {
                return PathBuf::new();
            }
        }
    }
    common
}

pub(super) fn local_fault(detail: String) -> Rejection {
    Rejection {
        code: Reason::LocalFault,
        disposition: Disposition::LocalFault,
        quarantine: None,
        detail,
    }
}

/// Every check's verdict as JSON; a hold or reject also carries its plain
/// sentence (`message`) and suggested `action` from its reason.
pub(super) fn checks_json(checks: &[Check]) -> String {
    let explained: Vec<serde_json::Value> = checks
        .iter()
        .map(|check| {
            let mut value = serde_json::to_value(check).unwrap_or_default();
            let code = match &check.verdict {
                Verdict::Hold { code, .. } => Some(*code),
                Verdict::Reject(rejection) => Some(rejection.code),
                Verdict::Accept { .. } => None,
            };
            if let (Some(code), Some(fields)) = (code, value.as_object_mut()) {
                fields.insert("message".into(), code.message().into());
                fields.insert("action".into(), code.action().into());
            }
            value
        })
        .collect();
    serde_json::to_string(&explained).unwrap_or_else(|error| {
        tracing::warn!(%error, "import checks not serialized");
        "[]".to_owned()
    })
}

/// Apply the album's chosen edition to a landing target.
pub(super) fn apply_chosen_edition(
    target: &mut Target,
    pin: crate::edition::ChosenEdition,
    task_id: &str,
) {
    let is_upgrade = target.origin == "upgrade";
    let manual = pin.basis == crate::edition::EditionBasis::Manual;
    if is_upgrade || manual {
        if target
            .release_mbid
            .as_deref()
            .is_some_and(|asked| asked != pin.release_mbid)
        {
            tracing::info!(
                task_id = %task_id,
                pin = %pin.release_mbid,
                "landing follows the album's chosen edition"
            );
        }
        target.release_mbid = Some(pin.release_mbid);
        target.edition_mode = EditionMode::Pinned;
    } else if target.edition_mode == EditionMode::Pinned && target.release_mbid.is_some() {
        // Explicit user pin on a non-upgrade download over an automatic
        // BestFit library match: preserve the person's pin.
    } else {
        if target.release_mbid.is_none() {
            target.release_mbid = Some(pin.release_mbid);
        }
        target.edition_mode = EditionMode::AnyOfGroup;
    }
}

pub(crate) fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Evidence columns `(title, artist, score)` for a held file: fingerprint
/// holds keep only AcoustID's heard metadata (never falling back to file
/// tags), while other holds carry the file's trimmed tag title and artist.
pub(crate) fn held_evidence(
    reason: Reason,
    evidence: Option<&AcoustIdEvidence>,
    tag_title: Option<&str>,
    tag_artist: Option<&str>,
) -> (Option<String>, Option<String>, Option<f64>) {
    match (reason, evidence) {
        (Reason::FingerprintMismatch | Reason::FingerprintUnconfirmed, Some(heard)) => {
            (heard.title.clone(), heard.artist.clone(), Some(heard.score))
        }
        (Reason::FingerprintMismatch | Reason::FingerprintUnconfirmed, None) => (None, None, None),
        _ => (
            tag_title.and_then(non_empty),
            tag_artist.and_then(non_empty),
            None,
        ),
    }
}

/// The held file for one landed file, with the release track it was
/// paired to when there is one. The file is named by its path inside the
/// download, so two discs' `01.flac` stay apart.
#[allow(clippy::too_many_arguments)]
pub(super) fn hold_item(
    task: &TaskRow,
    target: &Target,
    file: &LandedFile,
    paired: Option<(&FoundRelease, usize)>,
    root: &Path,
    code: Reason,
    detail: &str,
    evidence: Option<&AcoustIdEvidence>,
    forensics: ForensicEvidence,
) -> HoldItem {
    let track = paired.map(|(found, index)| (&found.release, &found.release.tracks[index]));
    let tag = &file.tag;
    let relative = file
        .path
        .strip_prefix(root)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.file_name());
    let (evidence_title, evidence_artist, evidence_score) =
        held_evidence(code, evidence, Some(&tag.title), Some(&tag.artist));
    HoldItem {
        source: file.path.clone(),
        file: NewFile {
            root: HeldRoot::Held,
            path: String::new(),
            original_name: relative,
            pairing: HeldPairing {
                release_mbid: track
                    .map(|(release, _)| release.id.clone())
                    .or_else(|| target.release_mbid.clone()),
                release_track_mbid: track.map(|(_, track)| track.id.clone()),
                recording_mbid: track
                    .map(|(_, track)| track.recording_id.clone())
                    .or_else(|| tag.musicbrainz_recording_id.clone()),
                disc_number: Some(i64::from(
                    track.map_or(tag.disc_number.max(1), |(_, track)| track.disc.max(1)),
                )),
                track_number: Some(i64::from(
                    track.map_or(tag.track_number, |(_, track)| track.position),
                ))
                .filter(|number| *number > 0),
                track_title: track
                    .map(|(_, track)| track.title.clone())
                    .or_else(|| non_empty(&tag.title)),
                expected_duration_seconds: track
                    .and_then(|(_, track)| track.length_ms)
                    .map(|ms| ms as f64 / 1000.0),
            },
            file_format: Some(file.format.as_str().to_owned()),
            duration_seconds: file.header.duration_seconds,
            sample_rate: file.header.sample_rate.map(i64::from),
            bit_depth: file.header.bit_depth.map(i64::from),
            bit_rate: file.header.bitrate_kbps.map(i64::from),
            evidence_title,
            evidence_artist,
            evidence_score,
            forensics,
            source: task.source.clone(),
            source_task_id: Some(task.id.clone()),
            reason: code,
            reason_detail: Some(detail.to_owned()).filter(|detail| !detail.is_empty()),
            file_size: None,
            file_modified_at: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edition::{ChosenEdition, EditionBasis};

    #[test]
    fn upgrade_release_preferred_never_bypasses_manual_edition_pin() {
        let manual_pin = ChosenEdition {
            release_mbid: "manual-release-mbid".to_owned(),
            basis: EditionBasis::Manual,
        };
        let mut target = Target {
            origin: "upgrade".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            release_mbid: Some("other-release-mbid".to_owned()),
            edition_mode: EditionMode::AnyOfGroup,
            ..Target::default()
        };
        apply_chosen_edition(&mut target, manual_pin, "task-1");
        assert_eq!(
            target.edition_mode,
            EditionMode::Pinned,
            "manual pin must enforce strict EditionMode::Pinned on upgrade"
        );
        assert_eq!(
            target.release_mbid.as_deref(),
            Some("manual-release-mbid"),
            "manual pin must override the upgrade target's release_mbid"
        );

        let auto_pin = ChosenEdition {
            release_mbid: "auto-release-mbid".to_owned(),
            basis: EditionBasis::BestFit,
        };
        // Settled-release upgrades stay Pinned (equivalent sibling pressings
        // still pass via content-equivalence + retag).
        let mut auto_upgrade = Target {
            origin: "upgrade".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            release_mbid: None,
            edition_mode: EditionMode::AnyOfGroup,
            ..Target::default()
        };
        apply_chosen_edition(&mut auto_upgrade, auto_pin.clone(), "task-2");
        assert_eq!(auto_upgrade.edition_mode, EditionMode::Pinned);
        assert_eq!(
            auto_upgrade.release_mbid.as_deref(),
            Some("auto-release-mbid")
        );

        // Non-upgrade album downloads over an automatic BestFit match stay
        // AnyOfGroup, using the library's release only as a preferred reference.
        let mut auto_user = Target {
            origin: "user".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            release_mbid: None,
            edition_mode: EditionMode::Pinned,
            ..Target::default()
        };
        apply_chosen_edition(&mut auto_user, auto_pin, "task-3");
        assert_eq!(auto_user.edition_mode, EditionMode::AnyOfGroup);
        assert_eq!(auto_user.release_mbid.as_deref(), Some("auto-release-mbid"));
    }
}
