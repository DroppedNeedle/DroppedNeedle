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

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use self::confine::{DownloadsFolder, Landed};
use self::confine::{Place, place};
use self::decision::{Decision, Outcome, check_files, decide};
use self::hold::HoldItem;
use self::matching::{FilePlan, FoundRelease, MatchSummary, find};
use self::ports::LandingLibrary;
use self::probe::{LandedFile, Landing};
use self::specs::{Check, Disposition, QualityPolicy, Rejection, Target, Verdict};
use super::downloads::journal::Journal;
use super::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
use super::downloads::plan::{PlannedAlbum, TaskPlan};
use super::downloads::sources::SourceHandle;
use super::downloads::store::{StoreError, TaskDetails, TaskRow};
use crate::edition::EditionMode;
use crate::held::store::{
    EntryOrigin, FileState, GroupKey, HeldFile, HeldRoot, HeldRows, NewEntry, NewFile,
    Pairing as HeldPairing,
};
use crate::intake;
use crate::reason::Reason;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{
    DownloadPolicy, ImportFolder, LibraryManagement,
};
use droppedneedle_library::identify::sources::AcoustIdUnavailable;
use droppedneedle_library::matching::decide::ACCEPT_TRACK;
use droppedneedle_library::matching::score::{MERGE_LOOKUPS, TrackPair};
use droppedneedle_providers::RequestPriority;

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
        };
        if target.origin == "upgrade" && !target.release_group_mbid.is_empty() {
            policy.held_tier = library
                .held_tier(&target.release_group_mbid, target.planned_album_id())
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
                        self.act(
                            task, &target, &landing, &matched, heard, decision, plan, &library,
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

    /// Carry out an import plan through the one intake: place the files,
    /// hold what must be held, and work out what is still missing. `heard`
    /// is what AcoustID already said about the paired files, when it was
    /// asked.
    #[allow(clippy::too_many_arguments)]
    async fn act(
        &self,
        task: &TaskRow,
        target: &Target,
        landing: &Landing,
        matched: &MatchSummary,
        heard: Option<HashMap<String, Vec<String>>>,
        mut decision: Decision,
        plan: FilePlan,
        library: &Arc<dyn LandingLibrary>,
    ) -> Acted {
        let Some(found) = matched.best() else {
            return Acted::decided(decision, 0);
        };
        let heard = match own_album_recording_agrees(
            landing,
            matched,
            &plan,
            heard,
            library.as_ref(),
        )
        .await
        {
            Ok(heard) => heard,
            Err(unavailable) => {
                decision.outcome = Outcome::Reject(acoustid_unavailable(unavailable));
                return Acted::decided(decision, 0);
            }
        };
        let held: Vec<intake::Hold> = plan
            .held
            .iter()
            .map(|(file, track)| intake::Hold {
                file: *file,
                track: Some(*track),
                reason: Reason::TagMismatch,
                detail: found
                    .scored
                    .pair_for(*file)
                    .and_then(|pair| specs::artist_conflict(target, landing, found, pair))
                    .unwrap_or_else(|| {
                        "the file's tags name a different track than the release has here"
                            .to_owned()
                    }),
            })
            .collect();
        let pairing = intake::Pairing {
            import: plan.import.clone(),
            owned: plan
                .owned
                .iter()
                .filter_map(|file| Some((*file, found.scored.pair_for(*file)?.track)))
                .collect(),
            held,
            // Files the release does not list are left out of a download.
            extras: Vec::new(),
        };
        let upgrade = target.origin == "upgrade";
        let single_retag = matches!(
            matched.single_from_parent,
            Some(
                matching::SingleFromParent::Retag { .. }
                    | matching::SingleFromParent::NeedsHearing { .. }
            )
        );
        let sibling_retag = matches!(
            matched.sibling_check,
            matching::SiblingCheck::EquivalentRetag { .. }
        );
        let require_tag_write = sibling_retag || single_retag;
        let read_only_tag_reason = if single_retag {
            Some(Reason::AlbumVersionOnly)
        } else if sibling_retag {
            Some(Reason::NotChosenEdition)
        } else {
            None
        };
        let batch = intake::IntakeBatch {
            files: landing
                .audio
                .iter()
                .enumerate()
                .map(|(index, file)| intake::IntakeFile {
                    file: file.clone(),
                    held_for: None,
                    set_aside: matched.set_aside.contains_key(&index),
                })
                .collect(),
            target: intake::Target {
                release: found.release.clone(),
                join: target.planned_album.clone(),
                asked: target.album_wanted.clone(),
                require_tag_write,
                read_only_tag_reason,
            },
            origin: intake::Origin::Download {
                task_id: task.id.clone(),
                upgrade,
                staging: None,
                downloads_folders: Some(landing.downloads_folders.clone()),
            },
            gate: intake::Gate::Automatic,
            owner: Some(task.user_id.clone()),
            holders: Vec::new(),
            sidecars: Vec::new(),
        };
        let placed = match intake::place(library.as_ref(), &batch, pairing, heard).await {
            Ok(placed) => placed,
            Err(deferred) => {
                decision.outcome = Outcome::Reject(match deferred.reason {
                    // The library changed under the import twice; the next
                    // pass decides file by file again.
                    Reason::LibraryChanged => Rejection {
                        code: Reason::LibraryChanged,
                        disposition: Disposition::Temporary,
                        quarantine: None,
                        detail: deferred.detail,
                    },
                    // A busy database waits without using up the landing's
                    // waits; the next pass lands again.
                    Reason::JournalUnreadable => Rejection {
                        detail: deferred.detail,
                        ..journal_unreadable()
                    },
                    Reason::AcoustidUnavailable => Rejection {
                        code: Reason::AcoustidUnavailable,
                        disposition: if deferred.outage {
                            Disposition::Outage
                        } else {
                            Disposition::Temporary
                        },
                        quarantine: None,
                        detail: deferred.detail,
                    },
                    code => Rejection {
                        code,
                        ..local_fault(deferred.detail)
                    },
                });
                return Acted::decided(decision, 0);
            }
        };
        decision.checks.extend(placed.fingerprint.clone());

        let held: Vec<Held<'_>> = placed
            .held
            .iter()
            .filter_map(|file| match &placed.outcomes[*file] {
                intake::Outcome::Held {
                    track,
                    reason,
                    detail,
                } => Some(Held {
                    file: &landing.audio[*file],
                    track: *track,
                    code: *reason,
                    detail: detail.clone(),
                }),
                _ => None,
            })
            .collect();
        let mut imported_tracks: Vec<usize> = Vec::new();
        let mut imported_sources = Vec::new();
        let mut owned_tracks: HashSet<usize> = HashSet::new();
        for (file, outcome) in placed.outcomes.iter().enumerate() {
            match outcome {
                intake::Outcome::Imported {
                    track: Some(track), ..
                } => {
                    imported_tracks.push(*track);
                    imported_sources.push(landing.audio[file].path.clone());
                }
                intake::Outcome::AlreadyOwned { track } => {
                    owned_tracks.insert(*track);
                }
                _ => {}
            }
        }
        let first_hold = held.first().map(|item| (item.code, item.detail.clone()));
        // Tracks held for a reason on our side: a new source would bring
        // the same files to the same taken destination, so they are not
        // asked for again.
        let locally_held: HashSet<usize> = held
            .iter()
            .filter(|item| !item.code.against_source())
            .filter_map(|item| item.track)
            .collect();
        let any_local = held.iter().any(|item| !item.code.against_source());
        self.record_wrong_product(task, target, &held, imported_tracks.len())
            .await;
        let attempted_hold = held.len();
        let held_count = self.hold(task, target, landing, Some(found), held).await;
        let unheld = attempted_hold.saturating_sub(held_count);

        // What the release still lacks after this landing: the next
        // candidate is asked for these positions only. A track the person
        // asked for by position ("get missing tracks", replacing other
        // versions) is lacking until the library holds that release track,
        // from this landing or an earlier source's: a copy of the same
        // recording elsewhere does not count.
        let covered: HashSet<usize> = imported_tracks.iter().copied().collect();
        let asked = |track: &droppedneedle_library::matching::ReleaseTrack| {
            target
                .album_wanted
                .contains(&(track.disc.max(1), track.position))
        };
        // Tracks on a video medium (DVD-Video, Blu-ray and the like) are
        // never downloaded, so they are never lacking either.
        let lacking: Vec<usize> = if target.is_track {
            Vec::new()
        } else {
            found
                .release
                .audio_tracks()
                .filter(|(index, track)| {
                    !covered.contains(index)
                        && !owned_tracks.contains(index)
                        && if asked(track) {
                            !matched
                                .owned
                                .release_tracks
                                .contains(&track.id.to_ascii_lowercase())
                        } else {
                            // An upgrade adds no track, so none it lacks
                            // is asked of the next source.
                            !upgrade && !matched.owns(track)
                        }
                })
                .map(|(index, _)| index)
                .collect()
        };
        let missing: Vec<(u32, u32)> = lacking
            .iter()
            .filter(|index| !locally_held.contains(index))
            .map(|index| {
                let track = &found.release.tracks[*index];
                (track.disc.max(1), track.position)
            })
            .collect();
        let requested_landed = if target.is_track {
            found.requested_pair(target).is_some_and(|pair| {
                covered.contains(&pair.track)
                    || (!upgrade && matched.owns(&found.release.tracks[pair.track]))
            })
        } else {
            lacking.is_empty()
        };
        // Short only for local reasons when nothing is left to ask a source
        // for: every track still lacking sits behind a local hold, so
        // another source would bring the same files to the same place.
        let local_only = if target.is_track {
            !requested_landed
                && found
                    .requested_pair(target)
                    .is_some_and(|pair| locally_held.contains(&pair.track))
        } else {
            any_local && missing.is_empty()
        };
        // The release's tracks an upgrade left out (the library lacks them).
        let partial_upgrade = upgrade
            && !target.is_track
            && found.release.audio_tracks().any(|(index, track)| {
                !covered.contains(&index) && !owned_tracks.contains(&index) && !matched.owns(track)
            });
        let anything_landed = !imported_tracks.is_empty() || (!upgrade && !owned_tracks.is_empty());
        decision.outcome = if anything_landed {
            Outcome::Import(FilePlan {
                complete: requested_landed,
                ..plan
            })
        } else if let Some((code, detail)) = first_hold {
            Outcome::Hold { code, detail }
        } else if upgrade {
            Outcome::Reject(Rejection {
                code: Reason::NotAnUpgrade,
                disposition: Disposition::Permanent,
                quarantine: None,
                detail: "no file beats the copy the library holds".to_owned(),
            })
        } else {
            Outcome::Hold {
                code: Reason::NoTracks,
                detail: "no file could be imported".to_owned(),
            }
        };
        Acted {
            decision,
            imported: imported_tracks.len(),
            held: held_count,
            unheld,
            missing,
            local_only,
            imported_sources,
            format_set_held: false,
            note: None,
            partial_upgrade,
        }
    }

    /// The wrong-product verdict: an album whose files all failed on
    /// their own tags is a different product than asked for. Recorded on
    /// the task once, for the review card.
    async fn record_wrong_product(
        &self,
        task: &TaskRow,
        target: &Target,
        held: &[Held<'_>],
        imported: usize,
    ) {
        if target.is_track
            || imported > 0
            || held.len() < 2
            || held.iter().any(|item| item.code != Reason::TagMismatch)
        {
            return;
        }
        let folder = held
            .first()
            .and_then(|item| item.file.path.parent())
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let task_id = task.id.clone();
        let clock = self.journal.db().clock().clone();
        if let Err(error) = self
            .journal
            .run("downloads.wrong_product", move |store| {
                let now = crate::db::unix_secs_f64(clock.as_ref());
                store.record_wrong_product_verdict(&task_id, &folder, now)
            })
            .await
        {
            tracing::warn!(task_id = %task.id, %error, "wrong-product verdict not recorded");
        }
    }

    /// Hold files, each with the release track it was paired to, in the
    /// download's entry of the held list.
    async fn hold(
        &self,
        task: &TaskRow,
        target: &Target,
        landing: &Landing,
        found: Option<&FoundRelease>,
        held: Vec<Held<'_>>,
    ) -> usize {
        if held.is_empty() {
            return 0;
        }
        let root = common_parent(&landing.audio);
        let items = held
            .iter()
            .map(|item| {
                let paired = found.zip(item.track);
                hold_item(
                    task,
                    target,
                    item.file,
                    paired,
                    &root,
                    item.code,
                    &item.detail,
                )
            })
            .collect();
        let entry = NewEntry {
            user_id: Some(task.user_id.clone()),
            origin: EntryOrigin::Download,
            key: Self::hold_key(task, target),
            release_group_mbid: non_empty(&target.release_group_mbid),
            recording_mbid: (task.download_type == "track")
                .then(|| task.recording_mbid.clone())
                .flatten(),
            drop_item_id: None,
            artist_name: non_empty(&target.artist_name),
            album_title: non_empty(&target.album_title),
        };
        hold::hold(
            self.journal.db(),
            &self.held_dir,
            &landing.downloads_folders,
            &entry,
            items,
        )
        .await
    }

    /// Record the decision, then remove imported sources, and report.
    async fn finish(
        &self,
        task: &TaskRow,
        attempt_id: Option<&str>,
        acted: Acted,
        landing: &Landing,
    ) -> LandingReport {
        let Acted {
            decision,
            imported,
            held,
            unheld,
            missing,
            local_only,
            imported_sources,
            format_set_held,
            note,
            partial_upgrade: _,
        } = acted;
        let result = match &decision.outcome {
            Outcome::Import(plan) => LandingResult::Imported {
                complete: plan.complete,
            },
            Outcome::Hold { code, detail } => LandingResult::Held {
                code: *code,
                detail: detail.clone(),
            },
            Outcome::Reject(rejection) => LandingResult::Rejected(rejection.clone()),
        };
        let (outcome, reason_code, detail) = match &result {
            LandingResult::Imported { complete: true } => (ImportOutcome::Imported, None, note),
            LandingResult::Imported { complete: false } => {
                (ImportOutcome::Partial, Some(Reason::TracksMissing), None)
            }
            LandingResult::Held { code, detail } => {
                (ImportOutcome::Held, Some(*code), Some(detail.clone()))
            }
            LandingResult::Rejected(rejection) => (
                if matches!(
                    rejection.disposition,
                    Disposition::Temporary | Disposition::Outage
                ) {
                    ImportOutcome::Deferred
                } else {
                    ImportOutcome::Rejected
                },
                Some(rejection.code),
                Some(rejection.detail.clone()),
            ),
        };
        let row = ImportDecisionRow {
            task_id: task.id.clone(),
            attempt_id: attempt_id.map(str::to_owned),
            outcome,
            reason_code,
            detail,
            release_mbid: decision.release_mbid.clone(),
            distance: decision.distance,
            files_total: landing.audio.len() as i64,
            files_imported: imported as i64,
            files_held: held as i64,
            checks_json: checks_json(&decision.checks),
            missing_positions: serde_json::to_string(&missing).unwrap_or_else(|_| "[]".into()),
            decided_at: self.journal.db().now_unix_f64(),
        };
        // A landing that was not a clean import logs which check said so.
        let code = row.reason_code.map(Reason::code);
        let detail = code.and(row.detail.clone());
        // A long outage lands every pass: it records the wait once.
        let waiting = matches!(
            &result,
            LandingResult::Rejected(rejection) if rejection.disposition == Disposition::Outage
        );
        let repeated = waiting && {
            let task_id = task.id.clone();
            self.journal
                .read("downloads.landing.latest", move |store| {
                    store.latest_import_decision(&task_id)
                })
                .await
                .ok()
                .flatten()
                .is_some_and(|last| {
                    last.attempt_id == row.attempt_id
                        && last.outcome == row.outcome
                        && last.reason_code == row.reason_code
                        && last.detail == row.detail
                        && last.release_mbid == row.release_mbid
                })
        };
        if !repeated
            && let Err(error) = self
                .journal
                .run("downloads.landing.decision", move |store| {
                    store.record_import_decision(&row)
                })
                .await
        {
            tracing::warn!(task_id = %task.id, %error, "import decision not recorded");
        }
        // Only after the decision is durable: a restart in between then
        // still finds the files, sees them in the library, and lands again.
        intake::dispose::remove_downloaded(imported_sources, landing.downloads_folders.clone())
            .await;
        tracing::info!(
            task_id = %task.id,
            outcome = outcome.as_str(),
            imported,
            held,
            code,
            detail = detail.as_deref(),
            "download landing decided"
        );
        LandingReport {
            result,
            files_imported: imported,
            files_held: held,
            files_unheld: unheld,
            local_only,
            format_set_held,
        }
    }
}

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
    }
}

/// The copy the download joins, only while the plan's release is the one
/// asked for.
fn planned_album(details: &TaskDetails, plan: &TaskPlan) -> Option<PlannedAlbum> {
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
fn confine(landed: Landed, libraries: &[PathBuf]) -> Result<Vec<Reported>, Rejection> {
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
fn attempt_pinned(task_id: &str, handle: Option<&str>) -> bool {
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
fn remote_names(task_id: &str, handle: Option<&str>) -> Vec<String> {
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
async fn own_album_recording_agrees(
    landing: &Landing,
    matched: &MatchSummary,
    plan: &FilePlan,
    heard: Option<HashMap<String, Vec<String>>>,
    library: &dyn LandingLibrary,
) -> Result<Option<HashMap<String, Vec<String>>>, AcoustIdUnavailable> {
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
                .fingerprints(files, RequestPriority::BackgroundSync)
                .await?
        }
    };
    for (file, track) in &plan.import {
        let key = file.to_string();
        let Some(recordings) = heard.get_mut(&key) else {
            continue;
        };
        if matching::heard_own_album_recording(matched, *file, recordings) {
            recordings.push(found.release.tracks[*track].recording_id.clone());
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
async fn decide_hearing(
    target: &Target,
    landing: &Landing,
    policy: &QualityPolicy,
    matched: &MatchSummary,
    checks: Vec<Check>,
    library: &dyn LandingLibrary,
) -> (Decision, Option<HashMap<String, Vec<String>>>) {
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
    let heard = match library
        .fingerprints(files, RequestPriority::BackgroundSync)
        .await
    {
        Ok(heard) => heard,
        Err(unavailable) => {
            unheard.outcome = Outcome::Reject(acoustid_unavailable(unavailable));
            return (unheard, None);
        }
    };
    let Some(proof) =
        heard_through_merges(target, landing, found, &pairs, &heard, reason, library).await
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
    (decision, Some(proof))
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
                    .canonical_recording(&id, RequestPriority::BackgroundSync)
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
fn common_parent(files: &[LandedFile]) -> PathBuf {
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

fn local_fault(detail: String) -> Rejection {
    Rejection {
        code: Reason::LocalFault,
        disposition: Disposition::LocalFault,
        quarantine: None,
        detail,
    }
}

/// Every check's verdict as JSON; a hold or reject also carries its plain
/// sentence (`message`) and suggested `action` from its reason.
fn checks_json(checks: &[Check]) -> String {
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
fn apply_chosen_edition(target: &mut Target, pin: crate::edition::ChosenEdition, task_id: &str) {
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

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// The held file for one landed file, with the release track it was
/// paired to when there is one. The file is named by its path inside the
/// download, so two discs' `01.flac` stay apart.
fn hold_item(
    task: &TaskRow,
    target: &Target,
    file: &LandedFile,
    paired: Option<(&FoundRelease, usize)>,
    root: &Path,
    code: Reason,
    detail: &str,
) -> HoldItem {
    let track = paired.map(|(found, index)| (&found.release, &found.release.tracks[index]));
    let tag = &file.tag;
    let relative = file
        .path
        .strip_prefix(root)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.file_name());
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
            evidence_title: non_empty(&tag.title),
            evidence_artist: non_empty(&tag.artist),
            evidence_score: None,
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
