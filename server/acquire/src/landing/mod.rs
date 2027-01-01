//! Landing: from a finished download to the library.
//!
//! When the download worker sees a transfer finish, the landing takes the
//! files from there, the way Lidarr's completed-download handling does:
//!
//! 1. [`probe`] walks what landed and reads tags and stream headers.
//! 2. The file checks in [`specs`] judge the files alone: present and
//!    complete on disk, audio, not samples, not a different edition or
//!    album, quality inside the policy band, an upgrade that really is one.
//! 3. [`matching`] scores the files against the requested release group
//!    with the library's matching engine, the pinned edition first.
//! 4. The match checks decide whether the match is close enough
//!    ([`decision`]); the file plan says which files import, which the
//!    library already holds, which are held, and which the release does
//!    not account for. When an AcoustID key is set, files about to import
//!    are fingerprinted and one whose audio is clearly another recording
//!    is held on its own.
//! 5. Verified files go to the library through the [`ports`] seam (the
//!    staged publisher does the writing); files that are not confident
//!    enough are held for a person ([`hold`]).
//!
//! Every landing records its decision, each check's verdict, and the
//! release tracks still missing in `download_import_decisions`. The worker
//! turns the result into the task status: completed, a failover to the
//! next candidate for what is still missing, partial or held once the
//! candidates run out, or a wait.

pub mod confine;
pub mod decision;
pub mod hold;
pub mod library;
pub mod matching;
pub mod ports;
pub mod probe;
pub mod quality;
pub mod specs;
pub(crate) mod sql;

mod settle;
mod target;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use self::confine::{DownloadsFolder, Landed};
use self::decision::{Decision, Outcome, check_files};
use self::matching::{MatchSummary, find};
use self::ports::LandingLibrary;
use self::probe::{LandedFile, Landing};
use self::specs::{Disposition, QualityPolicy, Rejection, Target};
pub use self::target::target_for;
use self::target::{
    apply_chosen_edition, attempt_pinned, confine, decide_hearing, local_fault, remote_names,
};
pub(crate) use self::target::{canonical_dirs, held_evidence, non_empty, resolve_existing};
use super::downloads::journal::Journal;
use super::downloads::landing_rows::ImportOutcome;
use super::downloads::store::{StoreError, TaskRow};
use crate::edition::EditionMode;
use crate::held::store::{FileState, ForensicEvidence, GroupKey, HeldFile, HeldRows};
use crate::intake::ForensicsPolicy;
use crate::reason::Reason;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{
    DownloadPolicy, ImportFolder, LibraryManagement,
};
use droppedneedle_library::identify::sources::AcoustIdUnavailable;
use droppedneedle_library::matching::decide::ACCEPT_TRACK;

/// The rejection a landing answers when AcoustID could not be reached: the
/// files wait and land by themselves once it answers.
fn acoustid_unavailable(unavailable: AcoustIdUnavailable) -> Rejection {
    Rejection {
        code: Reason::AcoustidUnavailable,
        disposition: if unavailable.may_never_end() {
            Disposition::Temporary
        } else {
            Disposition::Outage
        },
        quarantine: None,
        detail: unavailable.to_string(),
    }
}

/// The rejection a landing answers when its task records cannot be read.
fn journal_unreadable() -> Rejection {
    Rejection {
        code: Reason::JournalUnreadable,
        disposition: Disposition::Temporary,
        quarantine: None,
        detail: "the download's records cannot be read".to_owned(),
    }
}

/// One file or folder a download client reported, with the byte size it
/// advertised for that exact file when it did (Soulseek does).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reported {
    pub path: PathBuf,
    pub size: Option<u64>,
}

impl Reported {
    /// A path with no advertised size.
    pub fn path(path: PathBuf) -> Self {
        Self { path, size: None }
    }
}

/// `path` with `.` and `..` resolved by name alone, for paths that do not
/// exist (yet) and so cannot be canonicalized. `None` for a relative path
/// or one whose `..` climbs above the root.
pub fn lexical_absolute(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !path.is_absolute() {
        return None;
    }
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                resolved.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    return None;
                }
            }
        }
    }
    Some(resolved)
}

/// What became of one landing.
#[derive(Debug, Clone, PartialEq)]
pub enum LandingResult {
    /// Files are in the library. `complete` when every requested track is
    /// there now; otherwise the download landed short.
    Imported { complete: bool },
    /// Nothing imported; the files are held for a person.
    Held { code: Reason, detail: String },
    /// Not importable; the disposition says what the worker does next.
    Rejected(Rejection),
}

/// The landing outcome plus counts for the task row and the log.
#[derive(Debug, Clone, PartialEq)]
pub struct LandingReport {
    pub result: LandingResult,
    pub files_imported: usize,
    pub files_held: usize,
    /// Files the landing tried to copy into the held area that failed to
    /// copy or record, so their source files must stay preserved.
    pub files_unheld: usize,
    /// The landing fell short only for reasons on our side (a destination
    /// already taken, an upgrade waiting): another source would not help,
    /// so the task settles without blocklisting this one.
    pub local_only: bool,
    /// Files the recipe does not list were not copied because the album
    /// already holds a set of them.
    pub format_set_held: bool,
}

/// What an import that discarded the album's held set of unlisted files says.
const FORMAT_SET_DISCARDED: &str = "Removed the held copy not in your quality settings";

/// The landing service the worker calls.
pub struct LandingService {
    journal: Arc<Journal>,
    /// The library files land in.
    library: Arc<dyn LandingLibrary>,
    /// The quality band landed files must sit in, read per landing.
    policy: Live<DownloadPolicy>,
    held_dir: PathBuf,
    /// The import folder and the recycle bin, which a landing never reads
    /// from, read per landing.
    import_folder: Live<ImportFolder>,
    management: Live<LibraryManagement>,
}

/// What one landing did, before it is recorded.
struct Acted {
    decision: Decision,
    imported: usize,
    held: usize,
    unheld: usize,
    missing: Vec<(u32, u32)>,
    /// Short only for local reasons (see [`LandingReport::local_only`]).
    local_only: bool,
    /// Imported source files, removed once the decision is recorded.
    imported_sources: Vec<PathBuf>,
    /// See [`LandingReport::format_set_held`].
    format_set_held: bool,
    /// What a person reads about a clean import.
    note: Option<String>,
    /// An upgrade that left tracks of the release out (it adds none the
    /// library lacks): what it brought is no complete copy.
    partial_upgrade: bool,
    /// Positions of Audio Health targets replaced by this landing.
    replaced_positions: HashSet<(u32, u32)>,
}

impl Acted {
    fn decided(decision: Decision, held: usize) -> Self {
        Self {
            decision,
            imported: 0,
            held,
            unheld: 0,
            missing: Vec::new(),
            local_only: false,
            imported_sources: Vec::new(),
            format_set_held: false,
            note: None,
            partial_upgrade: false,
            replaced_positions: HashSet::new(),
        }
    }

    /// Decided by a hold of [`LandingService::hold_decided`].
    fn holding(decision: Decision, (held, unheld, format_set_held): (usize, usize, bool)) -> Self {
        let local_only = matches!(
            &decision.outcome,
            Outcome::Hold { code, .. } if !code.against_source()
        );
        Self {
            unheld,
            local_only,
            format_set_held,
            ..Self::decided(decision, held)
        }
    }
}

/// One file that is held, with what it was paired to.
struct Held<'a> {
    file: &'a LandedFile,
    track: Option<usize>,
    code: Reason,
    detail: String,
    evidence: Option<droppedneedle_providers::acoustid::AcoustIdEvidence>,
    forensics: ForensicEvidence,
}

impl LandingService {
    pub fn new(
        journal: Arc<Journal>,
        library: Arc<dyn LandingLibrary>,
        policy: Live<DownloadPolicy>,
        held_dir: PathBuf,
        import_folder: Live<ImportFolder>,
        management: Live<LibraryManagement>,
    ) -> Self {
        Self {
            journal,
            library,
            policy,
            held_dir,
            import_folder,
            management,
        }
    }

    /// The person's folders a download never reads from, as set: the
    /// import folder and the recycle bin, returned separately so overlap
    /// rules match each folder's own guard. `None` while either setting
    /// cannot be read.
    fn kept_out(&self) -> Option<(Option<PathBuf>, Option<PathBuf>)> {
        let import_folder = self.import_folder.read()?;
        let management = self.management.read()?;
        let non_empty = |path: &str| {
            let trimmed = path.trim();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        };
        Some((
            non_empty(&import_folder.path),
            non_empty(&management.recycle_bin_path),
        ))
    }

    /// The library files land in.
    pub fn library(&self) -> &Arc<dyn LandingLibrary> {
        &self.library
    }

    /// Land one task's files: confine, probe, check, match, then import,
    /// hold, or reject. Never fails: every problem becomes a result the
    /// worker can act on, and the decision is recorded. `patient` lets
    /// missing files wait for another pass (a transfer that just finished
    /// may not be visible on the mount yet).
    pub async fn land(
        &self,
        task: &TaskRow,
        attempt_id: Option<&str>,
        landed: Landed,
        patient: bool,
    ) -> LandingReport {
        let library = self.library.clone();
        let library_dirs = library.library_dirs();
        let Some((import_folder, recycle_bin)) = self.kept_out() else {
            let rejection = Rejection {
                code: Reason::SettingsUnreadable,
                disposition: Disposition::Temporary,
                quarantine: None,
                detail: "the import folder or recycle bin settings cannot be read".to_owned(),
            };
            return self.reject_unprobed(task, attempt_id, rejection).await;
        };
        let confined = tokio::task::spawn_blocking(move || {
            let libraries = canonical_dirs(&library_dirs);
            let folders: Vec<PathBuf> = landed
                .mounts
                .iter()
                .filter_map(|mount| mount.resolve().ok())
                .collect();
            let confined = confine(landed, &libraries);
            // The probe enters neither the library nor the person's own
            // folders inside a client's folder. An import folder overlapping
            // a client's folder in either direction is refused by its own
            // guard, so skipping it would drop every download there. A
            // recycle bin inside a client's folder may already hold recycled
            // copies, so only a bin that is or holds a client's folder is
            // dropped from `skipped`.
            let mut skipped = libraries;
            if let Some(import) = import_folder
                .and_then(|dir| canonical_dirs(&[dir]).into_iter().next())
                .filter(|kept| {
                    !folders
                        .iter()
                        .any(|folder| crate::folder_overlap::overlaps(folder, kept))
                })
            {
                skipped.push(import);
            }
            if let Some(bin) = recycle_bin
                .and_then(|dir| canonical_dirs(&[dir]).into_iter().next())
                .filter(|kept| !folders.iter().any(|folder| folder.starts_with(kept)))
            {
                skipped.push(bin);
            }
            (confined, skipped, folders)
        })
        .await;
        let (reported, skipped, folders) = match confined {
            Ok((Ok(reported), skipped, folders)) => (reported, skipped, folders),
            Ok((Err(rejection), _, _)) => {
                return self.reject_unprobed(task, attempt_id, rejection).await;
            }
            Err(error) => {
                let rejection = local_fault(format!("path check failed: {error}"));
                return self.reject_unprobed(task, attempt_id, rejection).await;
            }
        };
        // Details or a plan that do not read are never taken as empty: that
        // would drop the task's edition pin or the copy it joins. The
        // landing waits instead.
        let records = {
            let task_id = task.id.clone();
            let attempt = attempt_id.map(str::to_owned);
            self.journal
                .read("downloads.landing.records", move |store| {
                    let details = store.task_details(&task_id)?;
                    let plan = store.task_plan(&task_id)?;
                    let handle = match &attempt {
                        Some(attempt) => store.attempt_handle_json(attempt)?,
                        None => None,
                    };
                    Ok((details, plan, handle))
                })
                .await
        };
        let (details, plan, handle) = match records {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "task records unreadable");
                return self
                    .reject_unprobed(task, attempt_id, journal_unreadable())
                    .await;
            }
        };
        let mut target = target_for(task, &details, &plan);
        target.wait_for_files = patient;
        // A waiver and a person-picked hold cover only the attempt that
        // fetched the candidate the person confirmed, never a failover or a
        // fallback search.
        let pinned_attempt = attempt_pinned(&task.id, handle.as_deref());
        target.quality_waived = plan.quality_waived && pinned_attempt;
        target.picked_by_person = task.picked_by_person && pinned_attempt;
        // A download fetched for one planned copy stays pinned to that copy's
        // release. Otherwise, consult the library's chosen edition for the
        // group: Manual copies and settled-release upgrades stay Pinned, while
        // non-upgrade downloads over an automatic BestFit copy stay AnyOfGroup
        // (unless the user explicitly pinned an edition). An edition that does
        // not read is never taken as none: the landing waits.
        if let Some(planned) = &target.planned_album {
            target.release_mbid = Some(planned.release_mbid.trim().to_ascii_lowercase());
            target.edition_mode = EditionMode::Pinned;
        } else if !target.release_group_mbid.is_empty() {
            let pin = match library
                .chosen_edition_with_basis(&target.release_group_mbid)
                .await
            {
                Ok(pin) => pin,
                Err(error) => {
                    tracing::warn!(task_id = %task.id, %error, "chosen edition unreadable");
                    let rejection = Rejection {
                        detail: "the album's chosen edition cannot be read".to_owned(),
                        ..journal_unreadable()
                    };
                    return self.reject_unprobed(task, attempt_id, rejection).await;
                }
            };
            if let Some(pin) = pin {
                if target.is_track
                    && target.origin != "upgrade"
                    && target.release_mbid.as_deref() != Some(pin.release_mbid.as_str())
                    && let Some(recording) = target.recording_mbid.as_deref()
                {
                    match library
                        .release(
                            &pin.release_mbid,
                            droppedneedle_providers::RequestPriority::BackgroundSync,
                        )
                        .await
                    {
                        Err(error) => {
                            tracing::warn!(
                                task_id = %task.id,
                                pin = %pin.release_mbid,
                                ?error,
                                "library chosen edition unreadable for track landing"
                            );
                            let rejection = Rejection {
                                code: Reason::MusicbrainzUnavailable,
                                disposition: Disposition::Temporary,
                                quarantine: None,
                                detail:
                                    "the album's chosen edition could not be checked on MusicBrainz"
                                        .to_owned(),
                            };
                            return self.reject_unprobed(task, attempt_id, rejection).await;
                        }
                        Ok(Some(release))
                            if release.tracks.iter().any(|track| {
                                track.recording_id.eq_ignore_ascii_case(recording)
                            }) =>
                        {
                            apply_chosen_edition(&mut target, pin, &task.id);
                        }
                        Ok(_) => {
                            tracing::info!(
                                task_id = %task.id,
                                pin = %pin.release_mbid,
                                recording = %recording,
                                "keeping track edition: library copy's edition lacks requested recording"
                            );
                            target.edition_mode = if target.release_mbid.is_some() {
                                EditionMode::Pinned
                            } else {
                                EditionMode::AnyOfGroup
                            };
                        }
                    }
                } else {
                    apply_chosen_edition(&mut target, pin, &task.id);
                }
            }
        }
        // Sizes key on the exact reported file, never on a bare name: two
        // discs can each hold a `01 - Intro.flac`.
        target.expected_sizes = reported
            .iter()
            .filter_map(|file| Some((file.path.clone(), file.size.filter(|size| *size > 0)?)))
            .collect();
        // A band or tag-writing setting that does not read is never taken as
        // a default: the landing waits, the files stay and the source is not
        // blamed.
        let Some(settings) = self.policy.read() else {
            let rejection = Rejection {
                code: Reason::SettingsUnreadable,
                disposition: Disposition::Temporary,
                quarantine: None,
                detail: "the download settings cannot be read".to_owned(),
            };
            return self.reject_unprobed(task, attempt_id, rejection).await;
        };
        let Some(writes_tags) = library.import_writes_tags() else {
            let rejection = Rejection {
                code: Reason::SettingsUnreadable,
                disposition: Disposition::Temporary,
                quarantine: None,
                detail: "the library settings cannot be read".to_owned(),
            };
            return self.reject_unprobed(task, attempt_id, rejection).await;
        };
        target.writes_tags = writes_tags;
        let paths: Vec<PathBuf> = reported.into_iter().map(|file| file.path).collect();
        let probed =
            tokio::task::spawn_blocking(move || probe::probe_landed(&paths, &skipped)).await;
        let landing = match probed {
            Ok(landing) => Landing {
                downloads_folders: folders,
                remote_names: remote_names(&task.id, handle.as_deref()),
                ..landing
            },
            Err(error) => {
                let rejection = local_fault(format!("probe failed: {error}"));
                return self.reject_unprobed(task, attempt_id, rejection).await;
            }
        };
        if landing.nothing_found() {
            match self.already_landed(task, attempt_id).await {
                Ok(Some(report)) => return report,
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(task_id = %task.id, %error, "last landing unreadable");
                    return self
                        .reject_unprobed(task, attempt_id, journal_unreadable())
                        .await;
                }
            }
        }
        let mut policy = QualityPolicy {
            quality_min: settings.quality_min.clone(),
            quality_max: settings.quality_max.clone(),
            quality_recipe: settings.quality_recipe.clone(),
            held_tier: None,
            has_corrupt_owned: false,
        };
        if target.origin == "upgrade" && !target.release_group_mbid.is_empty() {
            policy.held_tier = library
                .held_tier(&target.release_group_mbid, target.planned_album_id())
                .await;
            policy.has_corrupt_owned = library
                .has_corrupt_owned(&target.release_group_mbid, target.planned_album_id())
                .await;
        }
        let (checks, early) = check_files(&target, &landing, &policy);
        let acted = match early {
            Some(outcome) => {
                let decision = Decision {
                    checks,
                    outcome,
                    release_mbid: None,
                    distance: None,
                };
                let held = self
                    .hold_decided(task, &target, &landing, &decision, None)
                    .await;
                Acted::holding(decision, held)
            }
            None => {
                let matched = find(library.as_ref(), &target, &landing).await;
                target.album_copy_proven =
                    matching::album_copy_proven(library.as_ref(), &target, &landing, &matched)
                        .await;
                let (decision, heard) = decide_hearing(
                    &target,
                    &landing,
                    &policy,
                    &matched,
                    checks,
                    library.as_ref(),
                )
                .await;
                match &decision.outcome {
                    Outcome::Import(plan) => {
                        let plan = plan.clone();
                        let forensics = ForensicsPolicy::from_download_policy(&settings);
                        self.act(
                            task, &target, &landing, &matched, heard, decision, plan, forensics,
                            &library,
                        )
                        .await
                    }
                    _ => {
                        let held = self
                            .hold_decided(task, &target, &landing, &decision, Some(&matched))
                            .await;
                        Acted::holding(decision, held)
                    }
                }
            }
        };
        let mut acted = acted;
        // A complete allowed copy ends the album's held set of files the
        // recipe does not list, and the import says so. A subset of the
        // album ("get missing tracks", an upgrade of a copy with gaps) is
        // not a complete copy.
        if target.album_wanted.is_empty()
            && !acted.partial_upgrade
            && matches!(&acted.decision.outcome, Outcome::Import(plan) if plan.complete)
            && self.discard_format_holds(task, &target).await > 0
        {
            acted.note = Some(FORMAT_SET_DISCARDED.to_owned());
        }
        let report = self.finish(task, attempt_id, acted, &landing).await;
        if target.album_version && matches!(report.result, LandingResult::Imported { .. }) {
            self.discard_album_version_holds(task).await;
        }
        report
    }

    /// The group a task's held files are kept under.
    fn hold_key(task: &TaskRow, target: &Target) -> GroupKey {
        GroupKey::for_download(
            &task.download_type,
            task.recording_mbid.as_deref(),
            Some(target.release_group_mbid.as_str()),
            &task.id,
        )
    }

    /// A complete allowed copy came in: the copies held because the recipe
    /// does not list them have nothing left to decide. Answers how many
    /// were discarded.
    async fn discard_format_holds(&self, task: &TaskRow, target: &Target) -> usize {
        let (user_id, key) = (task.user_id.clone(), Self::hold_key(task, target).text());
        self.discard_holds(task, move |rows| rows.format_set_files(&user_id, &key))
            .await
    }

    /// The song came in from its album: the copies earlier downloads held
    /// as "only the album version" have nothing left to decide, so they
    /// are discarded. Each entry is claimed first, as a person's action
    /// claims one, so an entry a person is acting on is left alone; the
    /// copies go outside the write, only the rows whose copies are gone
    /// are discarded, and the entries are given back. Best effort: what
    /// fails stays held.
    async fn discard_album_version_holds(&self, task: &TaskRow) {
        let Some(recording) = task.recording_mbid.clone() else {
            return;
        };
        let (user_id, task_id) = (task.user_id.clone(), task.id.clone());
        self.discard_holds(task, move |rows| {
            rows.album_version_files(&user_id, &recording, &task_id)
        })
        .await;
    }

    /// Discard the held files `select` names, leaving alone any entry a
    /// person is acting on. Answers how many were discarded.
    async fn discard_holds(
        &self,
        task: &TaskRow,
        select: impl FnOnce(&HeldRows<'_>) -> rusqlite::Result<Vec<HeldFile>> + Send + 'static,
    ) -> usize {
        let db = self.journal.db();
        let claimed = db
            .write_background("downloads.held_discard_claim", move |tx| {
                let rows = HeldRows::new(tx);
                let files = select(&rows)?;
                let mut claimed: Vec<i64> = Vec::new();
                let mut in_use: Vec<i64> = Vec::new();
                for file in &files {
                    if claimed.contains(&file.entry_id) || in_use.contains(&file.entry_id) {
                        continue;
                    }
                    if rows.claim(file.entry_id)? {
                        claimed.push(file.entry_id);
                    } else {
                        in_use.push(file.entry_id);
                    }
                }
                let files: Vec<(i64, String)> = files
                    .into_iter()
                    .filter(|file| claimed.contains(&file.entry_id))
                    .map(|file| (file.id, file.path))
                    .collect();
                Ok::<_, droppedneedle_kernel::db::DbError>((claimed, files, in_use.len()))
            })
            .await;
        let (claimed, files, in_use) = match claimed {
            Ok(claimed) => claimed,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "held files not discarded");
                return 0;
            }
        };
        if in_use > 0 {
            tracing::info!(task_id = %task.id, in_use, "held files in use are left to the person");
        }
        if claimed.is_empty() {
            return 0;
        }
        let mut gone: Vec<i64> = Vec::with_capacity(files.len());
        for (file, path) in &files {
            if super::held::remove_copy(&self.held_dir, path).await {
                gone.push(*file);
            }
        }
        let discarded = gone.len();
        let clock = db.clock().clone();
        let entries = claimed.clone();
        let settled = db
            .write_background("downloads.held_discard", move |tx| {
                let rows = HeldRows::new(tx);
                let now = clock.now_ms();
                for file in &gone {
                    rows.resolve_claimed(*file, FileState::Discarded, now)?;
                }
                for entry in &entries {
                    rows.release(*entry, now)?;
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .await;
        if let Err(error) = settled {
            tracing::warn!(task_id = %task.id, %error, "held files not discarded");
            let clock = db.clock().clone();
            let released = db
                .write_background("downloads.held_discard_release", move |tx| {
                    let rows = HeldRows::new(tx);
                    let now = clock.now_ms();
                    for entry in &claimed {
                        rows.release(*entry, now)?;
                    }
                    Ok::<_, droppedneedle_kernel::db::DbError>(())
                })
                .await;
            if let Err(error) = released {
                tracing::warn!(task_id = %task.id, %error, "held files stay claimed until the next start");
            }
            return 0;
        }
        discarded
    }

    /// Record a rejection made before anything on disk was read.
    async fn reject_unprobed(
        &self,
        task: &TaskRow,
        attempt_id: Option<&str>,
        rejection: Rejection,
    ) -> LandingReport {
        let decision = Decision {
            checks: Vec::new(),
            outcome: Outcome::Reject(rejection),
            release_mbid: None,
            distance: None,
        };
        self.finish(
            task,
            attempt_id,
            Acted::decided(decision, 0),
            &Landing::default(),
        )
        .await
    }

    /// Hold every audio file of a decision that holds, each with the track
    /// of the closest release matching paired it with, when that pair is
    /// within the track gate. A file paired further off stays unpaired, so
    /// it offers no Import and claims no track in the held list.
    /// Answers `(held, unheld, format_set_held)`: how many were held, how
    /// many failed to copy or record, and whether none were copied because
    /// the album already holds its one set of files the recipe does not list.
    async fn hold_decided(
        &self,
        task: &TaskRow,
        target: &Target,
        landing: &Landing,
        decision: &Decision,
        matched: Option<&MatchSummary>,
    ) -> (usize, usize, bool) {
        let Outcome::Hold { code, detail } = &decision.outcome else {
            return (0, 0, false);
        };
        if *code == Reason::FormatNotListed && self.format_set_held(task, target).await {
            return (0, 0, true);
        }
        let found = matched.and_then(MatchSummary::best);
        let held: Vec<Held<'_>> = landing
            .audio
            .iter()
            .enumerate()
            .map(|(index, file)| Held {
                file,
                track: found
                    .and_then(|found| found.scored.pair_for(index))
                    .filter(|pair| pair.distance <= ACCEPT_TRACK)
                    .map(|pair| pair.track),
                code: *code,
                detail: detail.clone(),
                evidence: None,
                forensics: ForensicEvidence::default(),
            })
            .collect();
        let attempted = held.len();
        let held_count = self.hold(task, target, landing, found, held).await;
        (held_count, attempted.saturating_sub(held_count), false)
    }

    /// Whether this album's open entry already holds copies the recipe does
    /// not list. One that cannot be read counts as none, so nothing is lost.
    async fn format_set_held(&self, task: &TaskRow, target: &Target) -> bool {
        let (user_id, key) = (task.user_id.clone(), Self::hold_key(task, target).text());
        let held = self
            .journal
            .db()
            .db()
            .read("downloads.format_set_held", move |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(
                    HeldRows::new(conn).format_set_files(&user_id, &key)?,
                )
            })
            .await;
        match held {
            Ok(files) => !files.is_empty(),
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "held set unreadable; holding this copy");
                false
            }
        }
    }

    /// A landing that finds no files because this attempt already imported
    /// them (the process stopped between recording the import and settling
    /// the task): answer the recorded result again instead of failing.
    async fn already_landed(
        &self,
        task: &TaskRow,
        attempt_id: Option<&str>,
    ) -> Result<Option<LandingReport>, StoreError> {
        let task_id = task.id.clone();
        let attempt = attempt_id.map(str::to_owned);
        let last = self
            .journal
            .read("downloads.landing.last", move |store| {
                store.last_landing_of_attempt(&task_id, attempt.as_deref())
            })
            .await?;
        let Some(last) = last else {
            return Ok(None);
        };
        let complete = match last.outcome {
            ImportOutcome::Imported => true,
            ImportOutcome::Partial => false,
            _ => return Ok(None),
        };
        tracing::info!(task_id = %task.id, "landing already imported this attempt");
        Ok(Some(LandingReport {
            result: LandingResult::Imported { complete },
            files_imported: usize::try_from(last.files_imported).unwrap_or(0),
            files_held: usize::try_from(last.files_held).unwrap_or(0),
            files_unheld: 0,
            // Short with nothing left to ask a source for: local holds.
            local_only: !complete && last.missing_positions.trim() == "[]",
            format_set_held: false,
        }))
    }
}
