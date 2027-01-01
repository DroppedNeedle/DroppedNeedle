//! `place`: from a matched batch to the library, in one import.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::forensics::{self, AnalysisCache, ForensicGateOutcome, OwnedDrCache};
use super::{Deferred, Gate, IntakeBatch, Origin, Outcome, Pairing, Placement};
use crate::held::types::ForensicEvidence;
use crate::landing::ports::{
    ExtraFile, ImportFailure, ImportFile, ImportOrigin, ImportRequest, LandingLibrary,
    LocalOnlyAlbum,
};
use crate::landing::probe::LandedFile;
use crate::landing::quality;
use crate::landing::specs::{self, Check, Rejection, Verdict};
use crate::reason::Reason;
use droppedneedle_kernel::runtime_config::sections::tier_rank;
use droppedneedle_library::identify::sources::{AcoustIdUnavailable, HeardAudio};
use droppedneedle_library::import::ImportJoin;
use droppedneedle_library::loudness::LoudnessOutcome;
use droppedneedle_library::tags::Fingerprint;
use droppedneedle_library::tags::forensics::FlacMd5Status;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::acoustid::AcoustIdEvidence;

/// Place a batch in the library: replace the versions its plan names,
/// compare owned tracks for an upgrade, choose the copy the files join,
/// run the fingerprint gate, then import once. `heard` is AcoustID's
/// answer for every paired file when the door already asked.
///
/// When the library changed under the import (a destination it planned
/// for was taken by the time it published, and everything was put back),
/// the batch is planned again and imported once more at once; a second
/// change defers the whole batch. Nothing is compensated here: the
/// publisher takes replaced copies to the recycle bin with the files that
/// replace them, or puts everything back.
pub async fn place(
    library: &dyn LandingLibrary,
    batch: &IntakeBatch,
    pairing: Pairing,
    heard: Option<HashMap<String, HeardAudio>>,
) -> Result<Placement, Deferred> {
    run(library, batch, &pairing, heard, None).await
}

/// Place a batch nothing identified as the local-only album `local`: every
/// file goes in as an extra under its own title and numbers, its tags as
/// they came, joining and replacing nothing. A live album the library
/// already has of that name, release or release group defers the whole
/// batch as [`Reason::NoAlbumMatch`], the sentence naming that album.
pub async fn place_local(
    library: &dyn LandingLibrary,
    batch: &IntakeBatch,
    local: &LocalOnlyAlbum,
) -> Result<Placement, Deferred> {
    let pairing = Pairing {
        extras: (0..batch.files.len()).collect(),
        ..Pairing::default()
    };
    run(library, batch, &pairing, None, Some(local)).await
}

async fn run(
    library: &dyn LandingLibrary,
    batch: &IntakeBatch,
    pairing: &Pairing,
    heard: Option<HashMap<String, HeardAudio>>,
    local: Option<&LocalOnlyAlbum>,
) -> Result<Placement, Deferred> {
    let mut answers = Answers::new(heard);
    let mut analysis_cache = AnalysisCache::default();
    let mut retried = false;
    loop {
        let planned = plan(library, batch, pairing, &mut answers, &mut analysis_cache).await?;
        if let Some(rejection) = planned.rejected {
            return Ok(Placement {
                outcomes: planned.outcomes,
                held: Vec::new(),
                paths: Vec::new(),
                tags_kept: 0,
                fingerprint: None,
                rejected: Some(rejection),
            });
        }
        let (failure, mut planned) = match import(library, batch, pairing, planned, local).await {
            Ok(placement) => return Ok(placement),
            Err(failed) => *failed,
        };
        match failure {
            ImportFailure::Occupied(detail) | ImportFailure::LibraryChanged(detail) if !retried => {
                tracing::info!(%detail, "the library changed under an import; planning it again");
                retried = true;
            }
            ImportFailure::Occupied(detail) => {
                let imported = std::mem::take(&mut planned.import);
                for (file, track, _) in imported {
                    planned.hold(file, Some(track), Reason::TargetOccupied, detail.clone());
                }
                for &file in &pairing.extras {
                    planned.hold(file, None, Reason::TargetOccupied, detail.clone());
                }
                return Ok(Placement {
                    outcomes: planned.outcomes,
                    held: planned.held,
                    paths: Vec::new(),
                    tags_kept: 0,
                    fingerprint: planned.fingerprint.take(),
                    rejected: None,
                });
            }
            ImportFailure::ReadOnlyTags(detail) => {
                let reason = batch
                    .target
                    .read_only_tag_reason
                    .unwrap_or(Reason::NotChosenEdition);
                let imported = std::mem::take(&mut planned.import);
                for (file, track, _) in imported {
                    planned.hold(file, Some(track), reason, detail.clone());
                }
                return Ok(Placement {
                    outcomes: planned.outcomes,
                    held: planned.held,
                    paths: Vec::new(),
                    tags_kept: 0,
                    fingerprint: planned.fingerprint.take(),
                    rejected: None,
                });
            }
            other => return Err(defer_import_failure(other)),
        }
    }
}

/// Map a terminal [`ImportFailure`] onto its intake [`Deferred`] reason.
fn defer_import_failure(failure: ImportFailure) -> Deferred {
    let deferred = |reason, detail| Deferred {
        reason,
        detail,
        outage: false,
    };
    match failure {
        ImportFailure::Occupied(detail) => deferred(Reason::TargetOccupied, detail),
        ImportFailure::LibraryChanged(detail) => deferred(Reason::LibraryChanged, detail),
        ImportFailure::LocalFault(detail) => deferred(Reason::LocalFault, detail),
        ImportFailure::FolderMissing(folder) => deferred(Reason::LibraryFolderMissing, folder),
        ImportFailure::LibraryOff => {
            deferred(Reason::LibraryOff, "the library is switched off".to_owned())
        }
        ImportFailure::NamingScript(detail) => deferred(Reason::NamingScriptFailed, detail),
        // A busy database waits like an unreadable journal: the caller
        // tries again later without spending a try.
        ImportFailure::Busy(cause) => {
            deferred(Reason::JournalUnreadable, format!("database busy: {cause}"))
        }
        ImportFailure::AlreadyInLibrary(detail) => deferred(Reason::NoAlbumMatch, detail),
        ImportFailure::TagRefused(detail) => deferred(Reason::TagsUnsupported, detail),
        ImportFailure::ReadOnlyTags(detail) => deferred(Reason::NotChosenEdition, detail),
    }
}

/// AcoustID's answers, asked once per file across both tries.
struct Answers {
    known: HashMap<String, Vec<String>>,
    evidence: HashMap<String, AcoustIdEvidence>,
    /// The door asked for every paired file already.
    complete: bool,
    asked: HashSet<usize>,
}

impl Answers {
    fn new(heard: Option<HashMap<String, HeardAudio>>) -> Self {
        let complete = heard.is_some();
        let mut known = HashMap::new();
        let mut evidence = HashMap::new();
        if let Some(heard) = heard {
            for (key, audio) in heard {
                known.insert(key.clone(), audio.recording_ids);
                if let Some(top) = audio.top_evidence {
                    evidence.insert(key, top);
                }
            }
        }
        Self {
            known,
            evidence,
            complete,
            asked: HashSet::new(),
        }
    }

    fn evidence_for(&self, file: usize) -> Option<AcoustIdEvidence> {
        self.evidence.get(&file.to_string()).cloned()
    }

    /// Files in `checked` that still need an AcoustID lookup (not yet heard or
    /// asked on an earlier pass).
    fn unasked(&self, checked: &[(usize, usize)]) -> HashSet<usize> {
        if self.complete {
            return HashSet::new();
        }
        checked
            .iter()
            .filter(|(file, _)| !self.asked.contains(file))
            .map(|(file, _)| *file)
            .collect()
    }

    /// The answers for `files`, keyed by file index as text. Reuses any
    /// Chromaprint fingerprints collected during single-pass landing forensics
    /// before decoding any remaining files. Empty when no AcoustID key is set;
    /// an error when AcoustID could not be reached, and those files are asked
    /// about again on the next try.
    async fn of(
        &mut self,
        library: &dyn LandingLibrary,
        batch: &IntakeBatch,
        files: &[(usize, usize)],
        precomputed: &HashMap<usize, Fingerprint>,
    ) -> Result<HashMap<String, Vec<String>>, AcoustIdUnavailable> {
        if !self.complete {
            let mut by_print: Vec<(String, Fingerprint)> = Vec::new();
            let mut by_path: Vec<(String, PathBuf)> = Vec::new();
            for &(file, _) in files {
                if !self.asked.insert(file) {
                    continue;
                }
                if let Some(fp) = precomputed.get(&file) {
                    by_print.push((file.to_string(), fp.clone()));
                } else {
                    by_path.push((file.to_string(), batch.files[file].file.path.clone()));
                }
            }
            if !by_print.is_empty() || !by_path.is_empty() {
                // A person waits on a Match, not on an automatic landing.
                let priority = match batch.gate {
                    Gate::Automatic | Gate::HeldRetry => RequestPriority::BackgroundSync,
                    Gate::PersonChoseAlbum | Gate::PersonChoseFile => {
                        RequestPriority::UserInitiated
                    }
                };
                if !by_print.is_empty() {
                    match library
                        .lookup_fingerprints_detailed(by_print, priority)
                        .await
                    {
                        Ok(heard) => {
                            for (key, audio) in heard {
                                self.known.insert(key.clone(), audio.recording_ids);
                                if let Some(top) = audio.top_evidence {
                                    self.evidence.insert(key, top);
                                }
                            }
                        }
                        Err(unavailable) => {
                            self.asked
                                .retain(|asked| !files.iter().any(|(file, _)| file == asked));
                            return Err(unavailable);
                        }
                    }
                }
                if !by_path.is_empty() {
                    match library.fingerprints_detailed(by_path, priority).await {
                        Ok(heard) => {
                            for (key, audio) in heard {
                                self.known.insert(key.clone(), audio.recording_ids);
                                if let Some(top) = audio.top_evidence {
                                    self.evidence.insert(key, top);
                                }
                            }
                        }
                        Err(unavailable) => {
                            self.asked
                                .retain(|asked| !files.iter().any(|(file, _)| file == asked));
                            return Err(unavailable);
                        }
                    }
                }
            }
        }
        Ok(files
            .iter()
            .filter_map(|(file, _)| {
                let key = file.to_string();
                self.known.get(&key).map(|heard| (key, heard.clone()))
            })
            .collect())
    }
}

/// One try's plan.
struct Planned {
    outcomes: Vec<Outcome>,
    held: Vec<usize>,
    /// (file, release track, library tracks it replaces).
    import: Vec<(usize, usize, Vec<String>)>,
    join: Option<ImportJoin>,
    fingerprint: Option<Check>,
    rejected: Option<Rejection>,
}

impl Planned {
    fn hold(&mut self, file: usize, track: Option<usize>, reason: Reason, detail: String) {
        self.hold_with_evidence(file, track, reason, detail, None);
    }

    fn hold_with_evidence(
        &mut self,
        file: usize,
        track: Option<usize>,
        reason: Reason,
        detail: String,
        evidence: Option<AcoustIdEvidence>,
    ) {
        self.hold_full(
            file,
            track,
            reason,
            detail,
            evidence,
            ForensicEvidence::default(),
        );
    }

    fn hold_full(
        &mut self,
        file: usize,
        track: Option<usize>,
        reason: Reason,
        detail: String,
        evidence: Option<AcoustIdEvidence>,
        forensics: ForensicEvidence,
    ) {
        self.outcomes[file] = Outcome::Held {
            track,
            reason,
            detail,
            evidence,
            forensics,
        };
        self.held.push(file);
    }

    /// A file on a track the library holds as well or better. A person
    /// who imported it by hand is never answered by dropping it: it stays
    /// held and they are told.
    fn owned(&mut self, gate: Gate, file: usize, track: usize) {
        if gate.imports_held() {
            self.hold(
                file,
                Some(track),
                Reason::NoBetterThanYours,
                "the library already holds this track".to_owned(),
            );
        } else {
            self.outcomes[file] = Outcome::AlreadyOwned { track };
        }
    }
}

/// A library read that failed: never taken as "nothing to replace", so the
/// batch waits and lands on a later pass, as a busy journal read does.
fn library_busy(error: droppedneedle_kernel::db::DbError) -> Deferred {
    tracing::warn!(%error, "the library's copies could not be read; the batch waits");
    Deferred {
        reason: Reason::JournalUnreadable,
        detail: "the library's copies could not be read just now".to_owned(),
        outage: false,
    }
}

/// Whether a hold already asked the person to choose between the file and
/// the library's copy, was about the album or file format and never the
/// pairing, came from a library retry that already cleared identity, or
/// came after a check cleared the file to replace that copy.
fn chose_to_replace(reason: Reason) -> bool {
    matches!(
        reason,
        Reason::NoBetterThanYours
            | Reason::VersionLowerQuality
            | Reason::LowerDynamicRange
            | Reason::SuspectTranscode
            | Reason::Corrupt
            | Reason::FormatNotListed
            | Reason::AlbumNeedsCheck
            | Reason::FingerprintUnconfirmed
            | Reason::TargetOccupied
            | Reason::UpgradeBlocked
            | Reason::LibraryChanged
            | Reason::NamingScriptFailed
            | Reason::LibraryFolderMissing
            | Reason::LibraryOff
            | Reason::LibraryUnavailable
            | Reason::LocalFault
            | Reason::TagsUnsupported
    )
}

/// Steps 1 to 4: versions, upgrades, the join, opt-in forensics/DR guard,
/// and the fingerprint gate.
async fn plan(
    library: &dyn LandingLibrary,
    batch: &IntakeBatch,
    pairing: &Pairing,
    answers: &mut Answers,
    analysis_cache: &mut AnalysisCache,
) -> Result<Planned, Deferred> {
    let release = &batch.target.release;
    let gate = batch.gate;
    let is_health_replace = !batch.target.health_replace_ids.is_empty();
    let held_for = |file: usize| batch.files[file].held_for;
    let tier = |file: usize| batch.files[file].file.tier();
    let mut planned = Planned {
        outcomes: vec![Outcome::Untouched; batch.files.len()],
        held: Vec::new(),
        import: Vec::new(),
        join: None,
        fingerprint: None,
        rejected: None,
    };
    for hold in &pairing.held {
        planned.hold(hold.file, hold.track, hold.reason, hold.detail.clone());
    }
    let mut import: Vec<(usize, usize)> = pairing.import.clone();
    let mut owned: Vec<(usize, usize)> = pairing.owned.clone();
    let mut replaces: HashMap<usize, Vec<String>> = HashMap::new();
    let mut owned_dr: HashMap<String, OwnedDrCache> = HashMap::new();

    // 1. "Replace tracks you have in another version": each file on a
    // release track the planned copy holds in another version replaces
    // that version, while the release is the planned one and the copy
    // still names it. The old track must be on the copy, on no track of
    // the release, its album not held, and not an alias: an indexed one
    // goes to the recycle bin when the new file is as good or better, a
    // missing one is simply replaced. A worse file is held and the old one
    // stays. Otherwise the file is dropped as an owned one is.
    let mut handled: HashSet<usize> = HashSet::new();
    let mut replaced_versions: Vec<(String, String)> = Vec::new();
    if let Some(copy) = batch
        .target
        .join
        .as_ref()
        .filter(|copy| !copy.replace.is_empty() && release.answers_to(&copy.release_mbid))
    {
        for version in &copy.replace {
            let Some(track) = release
                .tracks
                .iter()
                .position(|track| track.id.eq_ignore_ascii_case(&version.release_track_mbid))
            else {
                continue;
            };
            let file = match import.iter().position(|(_, on)| *on == track) {
                Some(at) => import.remove(at).0,
                None => match owned.iter().position(|(_, on)| *on == track) {
                    Some(at) => owned.remove(at).0,
                    None => continue,
                },
            };
            handled.insert(track);
            let old = library
                .version_row(&version.local_track_id, copy, release)
                .await
                .map_err(library_busy)?
                .filter(|row| {
                    row.on_planned
                        && !row.alias
                        && !row.on_release
                        && !row.held
                        && matches!(row.availability.as_str(), "indexed" | "missing")
                });
            let Some(old) = old else {
                if !gate.imports_held() {
                    planned.owned(gate, file, track);
                } else if held_for(file) == Some(Reason::VersionLowerQuality) {
                    planned.hold(
                        file,
                        Some(track),
                        Reason::VersionLowerQuality,
                        "your other version of this track can no longer be replaced".to_owned(),
                    );
                } else {
                    // Held for another reason: compared with the library's
                    // copies like any file a person imports.
                    handled.remove(&track);
                    owned.push((file, track));
                }
                continue;
            };
            let chosen = gate == Gate::PersonChoseFile
                && matches!(
                    held_for(file),
                    Some(Reason::VersionLowerQuality | Reason::LowerDynamicRange)
                );
            if !chosen && quality::beats(old.tier, tier(file)) {
                planned.hold(
                    file,
                    Some(track),
                    Reason::VersionLowerQuality,
                    format!(
                        "the new file is {}, your version is {}",
                        tier(file),
                        old.tier
                    ),
                );
                continue;
            }
            if old.availability == "indexed" && old.replace_refused && gate != Gate::PersonChoseFile
            {
                planned.hold(file, Some(track), Reason::AlbumNeedsCheck, String::new());
                continue;
            }
            if old.availability == "indexed" {
                owned_dr.insert(
                    version.local_track_id.clone(),
                    OwnedDrCache {
                        dr_score: old.dr_score,
                        loudness_outcome: old.loudness_outcome,
                        has_v3_forensics: old.has_v3_forensics,
                    },
                );
                replaces.insert(file, vec![version.local_track_id.clone()]);
            }
            replaced_versions.push((
                release.tracks[track].id.clone(),
                version.local_track_id.clone(),
            ));
            import.push((file, track));
        }
    }

    // 2. The upgrade comparison: a file replaces the library's copies of
    // its track only when it is strictly better than every one of them;
    // they go to the recycle bin in the publish that places it. An upload
    // and a person's import always compare; a download compares on an
    // upgrade or for the owned tracks it asked for again.
    let join_album = batch
        .target
        .join
        .as_ref()
        .map(|copy| copy.album_id.as_str());
    let mut replaced_on: Vec<(String, String)> = Vec::new();
    let mut group_owned: Option<crate::landing::ports::OwnedTracks> = None;
    let compares = |track: usize| {
        let release_track = &release.tracks[track];
        match &batch.origin {
            _ if gate.imports_held() => true,
            Origin::Upload { .. } | Origin::Folder { .. } => true,
            Origin::Download { upgrade, .. } => {
                if is_health_replace {
                    batch
                        .target
                        .asked
                        .contains(&(release_track.disc.max(1), release_track.position))
                } else {
                    *upgrade
                        || batch
                            .target
                            .asked
                            .contains(&(release_track.disc.max(1), release_track.position))
                }
            }
        }
    };
    // A file about to be placed whose track sits on an album that owns
    // nothing because its tags disagree is compared like an owned one, so
    // that album's copy is not joined by a second one unasked.
    if join_album.is_none() {
        let mut placed = Vec::with_capacity(import.len());
        for (file, track) in std::mem::take(&mut import) {
            let release_track = &release.tracks[track];
            let on_mixed_album = !handled.contains(&track)
                && compares(track)
                && library
                    .owned_copies(
                        &release.release_group_id,
                        None,
                        &release.id,
                        &release_track.id,
                        &release_track.recording_id,
                    )
                    .await
                    .map_err(library_busy)?
                    .iter()
                    .any(|copy| copy.replace_refused);
            if on_mixed_album {
                owned.push((file, track));
            } else {
                placed.push((file, track));
            }
        }
        import = placed;
    }
    // An upgrade replaces what the library holds and adds no track it
    // lacks: those files stay out ("Get missing tracks" is a download of
    // its own). A version it replaces is the copy's own track. A person's
    // manual Match or Import on held files still imports what they picked.
    if (matches!(batch.origin, Origin::Download { upgrade: true, .. }) || is_health_replace)
        && gate == Gate::Automatic
    {
        import.retain(|(_, track)| handled.contains(track));
    }
    for (file, track) in owned {
        if handled.contains(&track) {
            planned.owned(gate, file, track);
            continue;
        }
        let release_track = &release.tracks[track];
        if !compares(track) {
            planned.owned(gate, file, track);
            continue;
        }
        let copies = library
            .owned_copies(
                &release.release_group_id,
                join_album,
                &release.id,
                &release_track.id,
                &release_track.recording_id,
            )
            .await
            .map_err(library_busy)?;
        if copies.is_empty() {
            // Owned elsewhere than this release's copy: a person's import
            // is placed as asked, anything else is left as owned. A retry
            // nobody asked for never adds a second copy: the file waits
            // for a person.
            if gate == Gate::HeldRetry {
                let group_owns = match &group_owned {
                    Some(owned) => owned,
                    None => {
                        group_owned.insert(library.owned(&release.release_group_id, None).await)
                    }
                };
                if group_owns
                    .release_tracks
                    .contains(&release_track.id.to_ascii_lowercase())
                    || group_owns
                        .recordings
                        .contains(&release_track.recording_id.to_ascii_lowercase())
                {
                    planned.hold(file, Some(track), Reason::OwnedElsewhere, String::new());
                } else {
                    import.push((file, track));
                }
            } else if gate.imports_held() {
                import.push((file, track));
            } else {
                planned.owned(gate, file, track);
            }
            continue;
        }
        // A copy of the track has turned up on this album since the file
        // was held: a retry nobody asked for never replaces it. Only a file
        // whose replacement was already decided (the recycle bin refused
        // the old copy) goes on to the comparison.
        if gate == Gate::HeldRetry && held_for(file) != Some(Reason::UpgradeBlocked) {
            planned.hold(file, Some(track), Reason::OwnedOnAlbum, String::new());
            continue;
        }
        // `NoBetterThanYours` already confirmed replacing a same/higher tier;
        // `LowerDynamicRange` only confirmed replacing a same/lower tier, so
        // re-check if the library copy was upgraded to a strictly better tier
        // while the file sat in Held.
        let chosen = gate == Gate::PersonChoseFile
            && match held_for(file) {
                Some(Reason::NoBetterThanYours) => true,
                Some(Reason::LowerDynamicRange) => !copies
                    .iter()
                    .any(|copy| quality::beats(copy.tier, tier(file))),
                _ => false,
            };
        let replaces_corrupt = |copy: &crate::landing::ports::OwnedCopy| {
            tier(file) == copy.tier
                && (copy.flac_md5_status == Some(FlacMd5Status::Fail)
                    || copy.loudness_outcome == Some(LoudnessOutcome::Unmeasurable))
        };
        let replaces_health_target = |copy: &crate::landing::ports::OwnedCopy| {
            batch.target.health_replace_ids.contains(&copy.track_id)
                && batch.target.join.is_some()
                && !quality::beats(copy.tier, tier(file))
        };
        if is_health_replace
            && gate == Gate::Automatic
            && !copies
                .iter()
                .any(|copy| batch.target.health_replace_ids.contains(&copy.track_id))
        {
            planned.owned(gate, file, track);
            continue;
        }
        if chosen
            || copies.iter().all(|copy| {
                quality::beats(tier(file), copy.tier)
                    || replaces_corrupt(copy)
                    || replaces_health_target(copy)
            })
        {
            if gate != Gate::PersonChoseFile && copies.iter().any(|copy| copy.replace_refused) {
                planned.hold(file, Some(track), Reason::AlbumNeedsCheck, String::new());
                continue;
            }
            for copy in &copies {
                let on = (copy.album_id.clone(), copy.release_mbid.clone());
                if !replaced_on.contains(&on) {
                    replaced_on.push(on);
                }
                owned_dr.insert(
                    copy.track_id.clone(),
                    OwnedDrCache {
                        dr_score: copy.dr_score,
                        loudness_outcome: copy.loudness_outcome,
                        has_v3_forensics: copy.has_v3_forensics,
                    },
                );
            }
            replaces.insert(file, copies.into_iter().map(|copy| copy.track_id).collect());
            import.push((file, track));
        } else if gate.imports_held() {
            let best = copies
                .iter()
                .map(|copy| copy.tier)
                .max_by_key(|tier| tier_rank(tier).unwrap_or(0))
                .unwrap_or_default();
            planned.hold(
                file,
                Some(track),
                Reason::NoBetterThanYours,
                format!("this file is {}, your copy is {best}", tier(file)),
            );
        } else {
            planned.owned(gate, file, track);
        }
    }

    // 3. The files join the copy they were fetched for, else the one album
    // every replaced copy sat on.
    planned.join = match (&batch.target.join, replaced_on.as_slice()) {
        (Some(copy), _) => Some(ImportJoin {
            album_id: copy.album_id.clone(),
            release_mbid: copy.release_mbid.clone(),
            replaced: replaced_versions,
        }),
        (None, [(album_id, release_mbid)]) if !release_mbid.is_empty() => Some(ImportJoin {
            album_id: album_id.clone(),
            release_mbid: release_mbid.clone(),
            replaced: Vec::new(),
        }),
        _ => None,
    };

    // 4a. Opt-in landing forensics gate and DR upgrade guard (whole-album atomic).
    // Decodes each file at most once and tees first-120s Chromaprint for files
    // that will also pass through the fingerprint gate below.
    let checked: Vec<(usize, usize)> = match gate {
        Gate::Automatic => import.clone(),
        Gate::PersonChoseAlbum => import
            .iter()
            .filter(|(file, _)| replaces.get(file).is_some_and(|old| !old.is_empty()))
            .copied()
            .collect(),
        // A retry never replaces a copy, so it only asks about files that
        // were waiting for this very answer.
        Gate::HeldRetry => import
            .iter()
            .filter(|(file, _)| held_for(*file) == Some(Reason::AcoustidUnavailable))
            .copied()
            .collect(),
        Gate::PersonChoseFile => import
            .iter()
            .filter(|(file, _)| {
                replaces.get(file).is_some_and(|old| !old.is_empty())
                    && !held_for(*file).is_some_and(chose_to_replace)
            })
            .copied()
            .collect(),
    };
    let needs_fp = answers.unasked(&checked);
    let precomputed_prints = match forensics::evaluate(
        library,
        batch,
        &import,
        &replaces,
        &owned_dr,
        &needs_fp,
        analysis_cache,
    )
    .await?
    {
        ForensicGateOutcome::Pass { precomputed_prints } => precomputed_prints,
        ForensicGateOutcome::Hold(holds) => {
            for hold in holds {
                planned.hold_full(
                    hold.file,
                    Some(hold.track),
                    hold.reason,
                    hold.detail,
                    None,
                    hold.forensics,
                );
            }
            return Ok(planned);
        }
        ForensicGateOutcome::Reject(rejection) => {
            planned.rejected = Some(rejection);
            return Ok(planned);
        }
    };

    // 4b. The fingerprint gate.
    if !checked.is_empty() {
        let heard = answers
            .of(library, batch, &checked, &precomputed_prints)
            .await;
        let mut refused: HashSet<usize> = HashSet::new();
        match (gate, heard) {
            // AcoustID could not be reached for an automatic import: nothing
            // moves until it can, and the whole batch waits.
            (Gate::Automatic | Gate::HeldRetry, Err(unavailable)) => {
                return Err(Deferred {
                    reason: Reason::AcoustidUnavailable,
                    detail: unavailable.to_string(),
                    outage: !unavailable.may_never_end(),
                });
            }
            // A person's choice still places what replaces nothing. A file
            // that would replace a copy stays held, and the copy stays.
            (Gate::PersonChoseAlbum, Err(unavailable)) => {
                for (file, track) in &checked {
                    refused.insert(*file);
                    planned.hold(
                        *file,
                        Some(*track),
                        Reason::AcoustidUnavailable,
                        unavailable.to_string(),
                    );
                }
            }
            // A file whose audio AcoustID confidently names other
            // recordings, and whose length does not vouch for the track,
            // is held. AcoustID knowing none of the files holds nothing.
            (Gate::Automatic | Gate::HeldRetry, Ok(heard)) if !heard.is_empty() => {
                for (file, track) in &checked {
                    let release_track = &release.tracks[*track];
                    if specs::fingerprint_disagrees(
                        heard.get(&file.to_string()).map_or(&[], Vec::as_slice),
                        &release_track.recording_id,
                        measured_seconds(&batch.files[*file].file.header),
                        release_track.length_ms.map(|ms| ms as f64 / 1000.0),
                    ) {
                        refused.insert(*file);
                        planned.hold_with_evidence(
                            *file,
                            Some(*track),
                            Reason::FingerprintMismatch,
                            "AcoustID identified a different recording".to_owned(),
                            answers.evidence_for(*file),
                        );
                    }
                }
                planned.fingerprint = Some(Check {
                    spec: "fingerprint_agrees",
                    verdict: Verdict::Accept {
                        note: (!refused.is_empty()).then(|| {
                            format!(
                                "{} file(s) held: AcoustID heard another recording",
                                refused.len()
                            )
                        }),
                    },
                });
            }
            (Gate::Automatic | Gate::HeldRetry, Ok(_)) => {}
            // A person picked the album, so nothing vetted the pairing: a
            // file replaces a library copy only when AcoustID names its
            // recording. Audio that is clearly another recording is held
            // for review; another recording whose length vouches for the
            // track leaves the copy as it is; no answer keeps the file held.
            (Gate::PersonChoseAlbum, Ok(heard)) => {
                for (file, track) in &checked {
                    let release_track = &release.tracks[*track];
                    let recordings = heard.get(&file.to_string()).map_or(&[][..], Vec::as_slice);
                    if recordings.is_empty() {
                        refused.insert(*file);
                        planned.hold_with_evidence(
                            *file,
                            Some(*track),
                            Reason::FingerprintUnconfirmed,
                            "AcoustID could not confirm the recording".to_owned(),
                            answers.evidence_for(*file),
                        );
                    } else if specs::fingerprint_disagrees(
                        recordings,
                        &release_track.recording_id,
                        measured_seconds(&batch.files[*file].file.header),
                        release_track.length_ms.map(|ms| ms as f64 / 1000.0),
                    ) {
                        refused.insert(*file);
                        planned.hold_with_evidence(
                            *file,
                            Some(*track),
                            Reason::FingerprintMismatch,
                            "AcoustID identified a different recording".to_owned(),
                            answers.evidence_for(*file),
                        );
                    } else if !recordings
                        .iter()
                        .any(|heard| heard.eq_ignore_ascii_case(&release_track.recording_id))
                    {
                        refused.insert(*file);
                        planned.owned(gate, *file, *track);
                    }
                }
            }
            // As for a Match, except that every file not confirmed keeps one
            // reason, whose button says it replaces the library's copy.
            (Gate::PersonChoseFile, heard) => {
                for (file, track) in &checked {
                    let recording = &release.tracks[*track].recording_id;
                    let detail = match &heard {
                        Err(unavailable) => unavailable.to_string(),
                        Ok(heard) => match heard.get(&file.to_string()).map(Vec::as_slice) {
                            None | Some([]) => {
                                if library.acoustid_configured() {
                                    "AcoustID could not confirm the recording".to_owned()
                                } else {
                                    "No AcoustID key is set, so DroppedNeedle could not confirm the recording".to_owned()
                                }
                            }
                            Some(names)
                                if names.iter().any(|id| id.eq_ignore_ascii_case(recording)) =>
                            {
                                continue;
                            }
                            Some(_) => "AcoustID identified a different recording".to_owned(),
                        },
                    };
                    refused.insert(*file);
                    planned.hold_with_evidence(
                        *file,
                        Some(*track),
                        Reason::FingerprintUnconfirmed,
                        detail,
                        answers.evidence_for(*file),
                    );
                }
            }
        }
        import.retain(|(file, _)| !refused.contains(file));
    }
    planned.import = import
        .into_iter()
        .map(|(file, track)| (file, track, replaces.remove(&file).unwrap_or_default()))
        .collect();
    Ok(planned)
}

/// Steps 5 and 6: the one library import, and each file's outcome.
async fn import(
    library: &dyn LandingLibrary,
    batch: &IntakeBatch,
    pairing: &Pairing,
    mut planned: Planned,
    local: Option<&LocalOnlyAlbum>,
) -> Result<Placement, Box<(ImportFailure, Planned)>> {
    if planned.import.is_empty() && pairing.extras.is_empty() {
        return Ok(Placement {
            outcomes: planned.outcomes,
            held: planned.held,
            paths: Vec::new(),
            tags_kept: 0,
            fingerprint: planned.fingerprint.take(),
            rejected: None,
        });
    }
    let (task_id, origin, staging, read_beneath) = match &batch.origin {
        Origin::Download {
            task_id,
            staging,
            downloads_folders,
            ..
        } => (
            task_id.clone(),
            ImportOrigin::Download,
            staging.clone(),
            downloads_folders.clone(),
        ),
        Origin::Upload { drop_item_id } => (
            format!("drop-{drop_item_id}"),
            ImportOrigin::Drop,
            None,
            None,
        ),
        Origin::Folder {
            drop_item_id,
            folders,
        } => (
            format!("drop-{drop_item_id}"),
            ImportOrigin::Folder,
            None,
            Some(folders.clone()),
        ),
    };
    let request = ImportRequest {
        task_id: task_id.clone(),
        origin,
        staging,
        read_beneath,
        release: batch.target.release.clone(),
        join: planned.join.clone(),
        files: planned
            .import
            .iter()
            .map(|(file, track, replaces)| ImportFile {
                path: batch.files[*file].file.path.clone(),
                track: *track,
                replaces: replaces.clone(),
                set_aside: batch.files[*file].set_aside,
            })
            .collect(),
        extras: pairing
            .extras
            .iter()
            .map(|file| extra_file(&batch.files[*file].file))
            .collect(),
        actor: batch.owner.clone(),
        holders: batch.holders.clone(),
        sidecars: batch.sidecars.clone(),
        require_tag_write: batch.target.require_tag_write,
    };
    let receipt = match match local {
        Some(local) => library.import_local(request, local.clone()).await,
        None => library.import(request).await,
    } {
        Ok(receipt) => receipt,
        Err(failure) => return Err(Box::new((failure, planned))),
    };
    let skipped: HashMap<usize, String> = receipt.skipped.into_iter().collect();
    let blocked: HashMap<usize, String> = receipt.blocked.into_iter().collect();
    let imported = std::mem::take(&mut planned.import);
    for (index, (file, track, replaces)) in imported.iter().enumerate() {
        match (skipped.get(&index), blocked.get(&index)) {
            (Some(detail), _) => {
                planned.hold(*file, Some(*track), Reason::TargetOccupied, detail.clone());
            }
            (None, Some(detail)) => {
                planned.hold(*file, Some(*track), Reason::UpgradeBlocked, detail.clone());
            }
            (None, None) => {
                planned.outcomes[*file] = Outcome::Imported {
                    track: Some(*track),
                    upgraded: !replaces.is_empty(),
                };
            }
        }
    }
    for (offset, file) in pairing.extras.iter().enumerate() {
        match skipped.get(&(imported.len() + offset)) {
            Some(detail) => planned.hold(*file, None, Reason::TargetOccupied, detail.clone()),
            None => {
                planned.outcomes[*file] = Outcome::Imported {
                    track: None,
                    upgraded: false,
                };
            }
        }
    }
    tracing::info!(
        task_id,
        bundle = %receipt.bundle_id,
        album = %receipt.album_id,
        files = receipt.paths.len(),
        "files imported into the library"
    );
    Ok(Placement {
        outcomes: planned.outcomes,
        held: planned.held,
        paths: receipt.paths,
        tags_kept: receipt.tags_kept,
        fingerprint: planned.fingerprint.take(),
        rejected: None,
    })
}

/// An extra file as the album will carry it: its own title (else the
/// file name) and its own disc and track numbers.
fn extra_file(file: &LandedFile) -> ExtraFile {
    let title = file.tag.title.trim();
    ExtraFile {
        path: file.path.clone(),
        title: if title.is_empty() {
            file.path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            title.to_owned()
        },
        disc: file.tag.disc_number.max(1),
        position: file.tag.track_number,
    }
}

/// A file's length when it was measured; an estimate never vouches for a
/// track against its fingerprint.
fn measured_seconds(header: &droppedneedle_library::tags::read::HeaderInfo) -> Option<f64> {
    header.duration_seconds.filter(|_| header.duration_measured)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_refused_is_unsupported_tags_not_corrupt() {
        let deferred = defer_import_failure(ImportFailure::TagRefused(
            "duplicate conflicting TCON frames".to_owned(),
        ));
        assert_eq!(deferred.reason, Reason::TagsUnsupported);
        assert_ne!(deferred.reason, Reason::Corrupt);
        assert_ne!(deferred.reason, Reason::LocalFault);
        assert_eq!(deferred.detail, "duplicate conflicting TCON frames");
        assert!(!deferred.outage);
    }
}
