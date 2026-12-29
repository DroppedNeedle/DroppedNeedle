//! Drop import: music a person bought elsewhere, uploaded straight into
//! the library.
//!
//! An upload (loose files, folders, zips) becomes one job. The job is
//! unpacked and split into album-shaped items ([`extract`]), each item is
//! identified the way the scanner would ([`identify`]), and the files that
//! match go into the library through the same intake a finished download
//! uses ([`crate::intake`]): an upload better than the library's copy
//! replaces it (the old file goes to the recycle bin), and files the
//! release does not list go alongside the album. Files that did not go
//! in wait as `needs_review`, in the item's entry of the held list
//! ([`crate::held`]), where a person picks the album (Match), imports a
//! paired file, or throws them away.
//!
//! Every item that stops short carries one reason. A fully imported album
//! resolves its open request and wanted watch and tells everyone who asked
//! for it. Progress reaches the person's open tabs as
//! `drop_import_updated`.
//!
//! Jobs and items live in SQLite ([`store`]); a restart fails the jobs it
//! cut off (their staged files wait in the held list) instead of importing
//! anything twice.
//!
//! The import folder ([`crate::import_folder`]) runs its albums through the
//! same steps, one at a time, reading them where they are: its jobs belong
//! to no user, a file the library already holds as well waits for a person
//! rather than being consumed, the album's sidecars go with it, and what
//! went in leaves the folder only once the library holds its exact bytes.

pub mod extract;
pub mod http;
pub mod identify;
pub(crate) mod loose;
pub(crate) mod sql;
pub mod store;

mod outcomes;
mod place_and_record;
mod runner;

pub(crate) use outcomes::album_pairing;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use self::identify::Outcome;
use self::outcomes::{plugin_source, stage};
use self::store::{DropItemStatus, DropJobSource, DropStore, ItemRecord, JobRecord, StoreError};
use crate::flows::seams::{FlowEvent, TickSink};
use crate::held::store::{Entry, HeldFile, Pairing as HeldPairing, local_only_reason};
use crate::import_folder::site::ImportSite;
use crate::landing::ports::LandingLibrary;
use crate::landing::probe::{LandedFile, Landing};
use crate::reason::Reason;
use crate::requests::sqlite::RequestStore;
use crate::target::lookup::AlbumLookup;
use droppedneedle_kernel::events::EventHub;

/// Most files one upload may carry.
pub const MAX_FILES_PER_DROP: usize = 25;
/// More audio than this under one album is not one album.
pub(super) const MAX_FILES_PER_UNIT: usize = 60;
/// Jobs listed per page.
const LIST_LIMIT: i64 = 50;
/// Where uploads stream before a job exists.
const INCOMING_DIR: &str = "_incoming";

/// How one item's run ended.
pub(super) enum Ran {
    Done,
    /// Its files name several albums: each is an item of its own now, still
    /// to run.
    Split(Vec<(i64, extract::Unit)>),
    /// The database closed for a shutdown; the job goes no further.
    Stopped,
}

/// How one album of the import folder's run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FolderRun {
    /// Its outcome is recorded.
    Done,
    /// It was split into per-album items still to run in this pass.
    Split,
    /// It waits on something of its own (an earlier publish of it still
    /// being recovered): it stays queued and the albums after it go on.
    PassOver,
    /// The database was transiently busy: retry briefly inside this pass,
    /// never escalating to outage backoff or creating a leftover.
    Busy,
    /// Something every album needs is not there now (MusicBrainz, AcoustID,
    /// the library folder, disk full, unreadable library): nothing was
    /// recorded and it stays queued, spending no try.
    Waits,
    /// The library was switched off mid-pass.
    LibraryOff,
    /// The database closed for a shutdown.
    Stopped,
}

/// Who is asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    pub user_id: String,
    pub admin: bool,
}

/// Why a drop-import call was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropError {
    /// Bad input; the message is safe to show.
    Invalid(String),
    /// No such job or item for this person.
    NotFound,
    /// The item is not in a state that allows this.
    Conflict(String),
    /// Storage or the library failed; the cause is logged, not shown.
    Unavailable(String),
    /// The database was busy during the operation; nothing changed and
    /// the call can run again.
    Busy(String),
}

impl From<StoreError> for DropError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Busy { operation } => Self::Busy(operation),
            StoreError::Failed(_) => Self::Unavailable(error.to_string()),
        }
    }
}

/// How the startup sweep ends after a failed step, already logged: a busy
/// database is handed back so the sweep runs again, anything else stops
/// it for the next start.
pub(super) fn sweep_stopped(error: StoreError) -> Result<(), StoreError> {
    match error {
        StoreError::Busy { .. } => Err(error),
        StoreError::Failed(_) => Ok(()),
    }
}

/// One grouped folder as a stored item: its name and its files' paths.
pub(super) fn item_paths(unit: &extract::Unit) -> (String, Vec<String>) {
    let paths = unit
        .files
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    (unit.folder_name.clone(), paths)
}

/// Probed audio properties, and the title and artist the file's tags name,
/// carried onto a held file row.
#[derive(Debug, Clone, Default)]
pub(super) struct HeldAudio {
    pub(super) title: Option<String>,
    pub(super) artist: Option<String>,
    pub(super) file_format: Option<String>,
    pub(super) duration_seconds: Option<f64>,
    pub(super) sample_rate: Option<i64>,
    pub(super) bit_depth: Option<i64>,
    pub(super) bit_rate: Option<i64>,
}

impl HeldAudio {
    pub(super) fn from_landed(file: &LandedFile) -> Self {
        Self {
            title: crate::landing::non_empty(&file.tag.title),
            artist: crate::landing::non_empty(&file.tag.artist),
            file_format: Some(file.format.as_str().to_owned()),
            duration_seconds: file.header.duration_seconds,
            sample_rate: file.header.sample_rate.map(i64::from),
            bit_depth: file.header.bit_depth.map(i64::from),
            bit_rate: file.header.bitrate_kbps.map(i64::from),
        }
    }
}

/// What became of one file of an item.
#[derive(Debug, Clone)]
pub(super) struct Fate {
    pub(super) path: PathBuf,
    /// The release track it was paired to, when it was.
    pub(super) pairing: Option<HeldPairing>,
    pub(super) audio: HeldAudio,
    pub(super) outcome: FileFate,
    pub(super) evidence: Option<droppedneedle_providers::acoustid::AcoustIdEvidence>,
}

#[derive(Debug, Clone)]
pub(super) enum FileFate {
    /// In the library now.
    Imported,
    /// The library already holds it as well or better.
    Owned,
    /// Waits for a person, for this reason and detail.
    Held(Reason, String),
}

impl Fate {
    pub(super) fn held(path: PathBuf, reason: Reason, detail: &str) -> Self {
        Self {
            path,
            pairing: None,
            audio: HeldAudio::default(),
            outcome: FileFate::Held(reason, detail.to_owned()),
            evidence: None,
        }
    }

    pub(super) fn held_file(file: &LandedFile, reason: Reason, detail: &str) -> Self {
        Self {
            path: file.path.clone(),
            pairing: None,
            audio: HeldAudio::from_landed(file),
            outcome: FileFate::Held(reason, detail.to_owned()),
            evidence: None,
        }
    }
}

/// A held entry's item claimed for an action, with its job and its files
/// as read now.
struct ClaimedEntry {
    item: ItemRecord,
    job: JobRecord,
    landing: Landing,
}

impl ClaimedEntry {
    /// The item as the action works on it.
    fn working(&self) -> ItemRecord {
        ItemRecord {
            status: DropItemStatus::Processing,
            ..self.item.clone()
        }
    }
}

/// What a hand match of an upload's held files did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Matched {
    /// Files now in the library.
    pub imported: usize,
    /// Files the library already held.
    pub owned: usize,
    /// Files still waiting.
    pub held: usize,
    /// Why each still-held file waits, in order.
    pub held_reasons: Vec<Reason>,
}

/// Outcome of recording one item transaction.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RecordOutcome {
    pub(super) written: bool,
    pub(super) entry_resolved: bool,
}

/// What organising one item counted.
#[derive(Debug, Default)]
pub(super) struct Counts {
    pub(super) imported: usize,
    /// Of `imported`, files that replaced a worse library copy.
    pub(super) upgraded: usize,
    /// Extra files kept alongside the album.
    pub(super) bonus: usize,
    pub(super) owned: usize,
    pub(super) occupied: usize,
    /// Better copies kept for review because the library's copy could not
    /// go to the recycle bin.
    pub(super) blocked: usize,
    /// Of `imported` and `bonus`, files placed in a folder that keeps its
    /// own tags, as they came.
    pub(super) tags_kept: usize,
    /// Files that wait for review.
    pub(super) waiting: usize,
    /// Release tracks now in the library, out of the edition's tracks.
    pub(super) covered: usize,
    pub(super) expected: usize,
    /// The files went in as a local-only album, with no release.
    pub(super) local: bool,
}

/// One item organised: its settled row and each file's fate, written
/// together by [`DropImports::record`].
pub(super) struct Organised {
    pub(super) item: ItemRecord,
    pub(super) fates: Vec<Fate>,
    /// Files to remove once the record is written.
    pub(super) consumed: Vec<PathBuf>,
    /// Upload sidecars to remove from staging only once the entry resolves.
    pub(super) upload_sidecars: Vec<PathBuf>,
    pub(super) release: droppedneedle_library::matching::Release,
    pub(super) placed: usize,
    pub(super) fulfills: bool,
    /// The library put the whole import off, so nothing ran: why.
    pub(super) deferred: Option<Reason>,
}

/// The drop-import service.
pub struct DropImports {
    pub(super) store: DropStore,
    pub(super) library: Arc<dyn LandingLibrary>,
    pub(super) root: PathBuf,
    pub(super) events: EventHub,
    pub(super) ticks: Arc<dyn TickSink>,
    pub(super) ledger: RequestStore,
    pub(super) site: Arc<ImportSite>,
    pub(super) albums: Arc<dyn AlbumLookup>,
}

impl DropImports {
    /// Service over its store, the library port, a staging folder of its
    /// own, the event sink, the request stores it resolves, the import
    /// folder its folder jobs read, and the shared MusicBrainz album lookup.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: DropStore,
        library: Arc<dyn LandingLibrary>,
        root: PathBuf,
        events: EventHub,
        ticks: Arc<dyn TickSink>,
        ledger: RequestStore,
        site: Arc<ImportSite>,
        albums: Arc<dyn AlbumLookup>,
    ) -> Self {
        Self {
            store,
            library,
            root,
            events,
            ticks,
            ledger,
            site,
            albums,
        }
    }

    /// The jobs and items.
    pub(crate) fn store(&self) -> &DropStore {
        &self.store
    }

    /// Where uploads stream before a job exists: the same disk as the job
    /// folders, so adopting them is a rename.
    pub fn incoming_dir(&self) -> PathBuf {
        self.root.join(INCOMING_DIR)
    }

    /// Register an upload as a job and start working on it in the
    /// background. `uploads` are (original name, file already on disk)
    /// pairs; they move into the job's staging folder.
    pub async fn create_job(
        self: &Arc<Self>,
        user_id: &str,
        user_name: &str,
        uploads: Vec<(String, PathBuf)>,
    ) -> Result<JobRecord, DropError> {
        if uploads.is_empty() {
            return Err(DropError::Invalid("No files were uploaded.".into()));
        }
        if self.library.library_dirs().is_empty() {
            return Err(DropError::Invalid(
                "Set a library folder before importing.".into(),
            ));
        }
        let job_id = uuid::Uuid::new_v4().simple().to_string();
        let staging_dir = self.root.join(&job_id);
        let upload_name = match uploads.as_slice() {
            [only] => only.0.clone(),
            [first, rest @ ..] => format!("{} +{} more", first.0, rest.len()),
            [] => String::new(),
        };
        let dir = staging_dir.clone();
        tokio::task::spawn_blocking(move || stage(&dir, &uploads))
            .await
            .map_err(|error| DropError::Unavailable(format!("staging did not run: {error}")))?
            .map_err(|error| DropError::Unavailable(format!("staging failed: {error}")))?;
        self.store
            .create_job(
                &job_id,
                user_id,
                user_name,
                &upload_name,
                &staging_dir.to_string_lossy(),
            )
            .await?;
        let runner = self.clone();
        let spawned = job_id.clone();
        tokio::spawn(async move { runner.run_job(&spawned).await });
        self.publish(Some(user_id), &job_id);
        self.store
            .get_job(&job_id)
            .await?
            .ok_or(DropError::NotFound)
    }

    /// The person's newest jobs; admins may ask for everyone's.
    pub async fn list_jobs(&self, viewer: &Viewer, all: bool) -> Result<Vec<JobRecord>, DropError> {
        let user = (!(all && viewer.admin)).then_some(viewer.user_id.as_str());
        Ok(self.store.list_jobs(user, LIST_LIMIT).await?)
    }

    /// The staging folder uploads wait in: the held list's `drop` root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A curator picked the album for an upload's held files: they are
    /// paired with that album's tracks without the closeness check and
    /// placed, a file that would replace a library copy only once AcoustID
    /// confirms it. The caller holds the entry's claim; files that do not
    /// go in stay in the entry with why.
    pub(crate) async fn match_entry(
        &self,
        entry: &Entry,
        files: &[HeldFile],
        release_group_mbid: &str,
    ) -> Result<Matched, DropError> {
        let group = release_group_mbid.trim();
        if group.is_empty() {
            return Err(DropError::Invalid("Pick an album to match.".into()));
        }
        let claimed = self.claim_entry(entry, files, "matched").await?;
        let library = self.library.clone();
        let summary = match identify::assigned(library.as_ref(), &claimed.landing, group).await {
            Outcome::Matched(summary) => summary,
            Outcome::Busy | Outcome::Closed => {
                self.give_back(&claimed.item).await?;
                return Err(DropError::Busy("drop match edition read".to_owned()));
            }
            other => {
                let reason = match other {
                    Outcome::Unavailable(detail) => {
                        tracing::warn!(item_id = claimed.item.id, %detail, "drop match: MusicBrainz unavailable");
                        Reason::MusicbrainzUnavailable
                    }
                    Outcome::AcoustidUnavailable => Reason::AcoustidUnavailable,
                    Outcome::Review { reason, .. } => reason,
                    Outcome::Matched(_) | Outcome::Busy | Outcome::Closed => Reason::ImportFailed,
                };
                self.give_back(&claimed.item).await?;
                return Err(DropError::Invalid(format!(
                    "{} {}",
                    reason.message(),
                    reason.action()
                )));
            }
        };
        let shared_folder = entry.group_key.starts_with("import-loose:")
            || self.item_shares_folder(&claimed.job, &claimed.item).await;
        let organised = self
            .organise(
                &claimed.job,
                claimed.working(),
                library.as_ref(),
                &claimed.landing,
                &summary,
                true,
                shared_folder,
            )
            .await;
        // The library put the import off: the files stay held as they
        // were, with their reason and pairing, so nothing retried later
        // goes onto the album this Match replaced.
        self.settle_claimed(&claimed, organised, entry, "drop match import", true)
            .await
    }

    /// The held list retries, by itself, an upload's or import-folder
    /// album's files the library could not take when no track was paired
    /// to them (a local-only album put off), and gives files held before
    /// local-only albums existed, as no album could be told, one look.
    /// They are placed as a local-only album straight from their tags, with
    /// no identification (the look-again sweep matches the album later), or
    /// left held with the reason they now wait for. The caller holds the
    /// entry's claim. Nothing changes while the library still cannot take
    /// them, or while it has the album their tags name.
    pub(crate) async fn retry_entry(
        &self,
        entry: &Entry,
        files: &[HeldFile],
    ) -> Result<Matched, DropError> {
        let claimed = self.claim_entry(entry, files, "retried").await?;
        // Files held for tags naming an album they don't fit go in only
        // while the library doesn't have that album, as on the first pass.
        if files.iter().any(|file| file.reason == Reason::TagsDisagree)
            && !identify::places_local(
                self.library.as_ref(),
                &claimed.landing,
                Reason::TagsDisagree,
            )
            .await
        {
            self.give_back(&claimed.item).await?;
            return Ok(Matched {
                held: files.len(),
                held_reasons: files.iter().map(|file| file.reason).collect(),
                ..Matched::default()
            });
        }
        let shared_folder = entry.group_key.starts_with("import-loose:")
            || self.item_shares_folder(&claimed.job, &claimed.item).await;
        let folder = if shared_folder {
            extract::LOOSE_UNIT_NAME.to_owned()
        } else {
            match claimed.job.source {
                DropJobSource::Upload => claimed.item.folder_name.clone(),
                DropJobSource::ImportFolder => match claimed.item.folder_name.rsplit('/').next() {
                    Some(name) if !name.is_empty() => name.to_owned(),
                    _ => extract::LOOSE_UNIT_NAME.to_owned(),
                },
            }
        };
        let library = self.library.clone();
        let organised = self
            .place_local(
                &claimed.job,
                claimed.working(),
                library.as_ref(),
                &claimed.landing,
                &folder,
                shared_folder,
            )
            .await;
        // Files having their look that the library puts off now wait for
        // the library, retried by themselves as any local-only album put
        // off is; files held for the library already stay as they were.
        let put_off = organised
            .deferred
            .is_some_and(|reason| reason != Reason::JournalUnreadable);
        if put_off && files.iter().all(|file| local_only_reason(file.reason)) {
            let held_reasons: Vec<Reason> = organised
                .fates
                .iter()
                .filter_map(|fate| match fate.outcome {
                    FileFate::Held(reason, _) => Some(reason),
                    _ => None,
                })
                .collect();
            self.finish(&claimed.job, organised, Some(entry), false)
                .await;
            return Ok(Matched {
                held: files.len(),
                held_reasons,
                ..Matched::default()
            });
        }
        self.settle_claimed(&claimed, organised, entry, "drop retry import", false)
            .await
    }

    /// The item, job and readable files of a held entry a person or the
    /// held loop acts on, the item claimed for it. `verb` says what is
    /// being done, for the refusal of an item not waiting for review.
    async fn claim_entry(
        &self,
        entry: &Entry,
        files: &[HeldFile],
        verb: &str,
    ) -> Result<ClaimedEntry, DropError> {
        let item_id = entry.drop_item_id.ok_or(DropError::NotFound)?;
        let item = self
            .store
            .get_item(item_id)
            .await?
            .ok_or(DropError::NotFound)?;
        let job = self
            .store
            .get_job(&item.job_id)
            .await?
            .ok_or(DropError::NotFound)?;
        if item.status != DropItemStatus::NeedsReview {
            return Err(DropError::Conflict(format!(
                "Only files awaiting review can be {verb}."
            )));
        }
        let beneath = self.folder_of(&job).await?;
        let root_dir = beneath.clone().unwrap_or_else(|| self.root.clone());
        let is_import_folder = beneath.is_some();
        let candidates: Vec<(PathBuf, HeldFile)> = files
            .iter()
            .filter_map(|file| Some((crate::held::below(&root_dir, &file.path)?, file.clone())))
            .collect();
        let paths = tokio::task::spawn_blocking(move || {
            let mut paths = Vec::with_capacity(candidates.len());
            for (path, file) in candidates {
                let Ok(opened) = droppedneedle_kernel::beneath::open_file_beneath(
                    &root_dir,
                    &path,
                    droppedneedle_kernel::beneath::RootLinks::Follow,
                ) else {
                    continue;
                };
                let Ok(meta) = opened.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                // A file of the import folder that changed since it was listed
                // is not the one that was held.
                if is_import_folder && !crate::held::as_listed(&file, &meta) {
                    return Err(DropError::Conflict(
                        "A file in the import folder changed since it was listed. \
                         DroppedNeedle looks at it again by itself."
                            .into(),
                    ));
                }
                paths.push(path);
            }
            Ok(paths)
        })
        .await
        .map_err(|error| DropError::Unavailable(format!("entry check did not run: {error}")))??;
        if paths.is_empty() {
            return Err(DropError::Invalid(match job.source {
                DropJobSource::Upload => {
                    "The uploaded files are no longer on disk. Drop them in again.".into()
                }
                DropJobSource::ImportFolder => {
                    "These files are no longer in the import folder.".into()
                }
            }));
        }
        if !self.store.claim_review(item.id).await? {
            return Err(DropError::Conflict(
                "This item is already being handled.".into(),
            ));
        }
        let landing = self
            .probe(self.library.as_ref(), paths, beneath.as_deref())
            .await;
        Ok(ClaimedEntry { item, job, landing })
    }

    /// A claimed item goes back to waiting for review, as it was.
    async fn give_back(&self, item: &ItemRecord) -> Result<bool, DropError> {
        let mut back = item.clone();
        back.status = DropItemStatus::NeedsReview;
        Ok(self
            .store
            .save_item(&back, DropItemStatus::Processing)
            .await?)
    }

    /// Record what acting on a claimed entry did. A library that put the
    /// import off leaves the item and its files as they were.
    async fn settle_claimed(
        &self,
        claimed: &ClaimedEntry,
        organised: Organised,
        entry: &Entry,
        busy: &str,
        update_entry_identity: bool,
    ) -> Result<Matched, DropError> {
        if let Some(reason) = organised.deferred {
            self.give_back(&claimed.item).await?;
            if reason == Reason::JournalUnreadable {
                return Err(DropError::Busy(busy.to_owned()));
            }
            return Err(DropError::Conflict(format!(
                "{} {}",
                reason.message(),
                reason.action()
            )));
        }
        let mut matched = Matched::default();
        for fate in &organised.fates {
            match fate.outcome {
                FileFate::Imported => matched.imported += 1,
                FileFate::Owned => matched.owned += 1,
                FileFate::Held(reason, _) => {
                    matched.held += 1;
                    matched.held_reasons.push(reason);
                }
            }
        }
        self.finish(&claimed.job, organised, Some(entry), update_entry_identity)
            .await;
        Ok(matched)
    }

    /// The import folder's real path for an import-folder job, checked now;
    /// `None` for an upload. Refused while the job's folder is no longer the
    /// import folder, or cannot be used.
    async fn folder_of(&self, job: &JobRecord) -> Result<Option<PathBuf>, DropError> {
        if job.source != DropJobSource::ImportFolder {
            return Ok(None);
        }
        let site = self.site.clone();
        let dir = job.staging_dir.clone();
        let found = tokio::task::spawn_blocking(move || site.folder_of(&dir))
            .await
            .map_err(|error| {
                DropError::Unavailable(format!("folder check did not run: {error}"))
            })?;
        match found {
            Ok(folder) => Ok(Some(folder)),
            Err(crate::import_folder::site::Unusable::Off) => Err(DropError::Conflict(
                "These files are in an import folder that is no longer set.".into(),
            )),
            Err(_) => Err(DropError::Conflict(
                "The import folder can't be used right now. Check its status in Settings.".into(),
            )),
        }
    }

    /// Tidy an upload item's staging folder: removes empty subfolders while
    /// work or open held entries remain, or the confined staging folder whole
    /// once the job closes.
    pub(crate) async fn tidy_item(&self, item_id: i64) {
        match self.store.get_item(item_id).await {
            Ok(Some(item)) => match self.store.get_job(&item.job_id).await {
                Ok(Some(job)) => {
                    self.tidy(&job).await;
                    self.publish(job.user_id.as_deref(), &job.id);
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(item_id, %error, "drop job unreadable for tidying"),
            },
            Ok(None) => {}
            Err(error) => tracing::warn!(item_id, %error, "drop item unreadable for tidying"),
        }
    }

    /// Whether `item` shares its folder with sibling split items (or was split
    /// off as loose tracks). Falls back to `true` on read error so shared
    /// sidecars stay untouched.
    async fn item_shares_folder(&self, job: &JobRecord, item: &ItemRecord) -> bool {
        match job.source {
            DropJobSource::ImportFolder => self.shares_folder(item.id).await,
            DropJobSource::Upload => self.upload_shares_staging_dir(item.id).await,
        }
    }

    /// Whether an import-folder item shares its folder with sibling split
    /// items. Falls back to `true` on read error so shared sidecars stay
    /// untouched.
    pub(crate) async fn shares_folder(&self, item_id: i64) -> bool {
        self.store
            .shares_folder(item_id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    item_id,
                    %error,
                    "import folder: whether the folder was split does not read; its sidecars stay"
                );
                true
            })
    }

    /// Whether an upload item shares its staging album folder with sibling
    /// split items (or was split off as loose tracks). Falls back to `true` on
    /// read error so shared sidecars stay untouched.
    pub(crate) async fn upload_shares_staging_dir(&self, item_id: i64) -> bool {
        self.store
            .upload_shares_staging_dir(item_id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    item_id,
                    %error,
                    "drop import: whether the upload folder was split does not read; its sidecars stay"
                );
                true
            })
    }

    /// Files of an upload or the import folder a person imported from the
    /// held list reached the library: tell plugins.
    pub(crate) fn announce_import(
        &self,
        release_group_mbid: &str,
        imported: usize,
        source: DropJobSource,
    ) {
        self.ticks.announce(FlowEvent::ImportFinished {
            release_group_mbid: release_group_mbid.to_owned(),
            track_count: i64::try_from(imported).unwrap_or(i64::MAX),
            source: plugin_source(source).to_owned(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::outcomes::put_off;
    use crate::intake;
    use crate::reason::Reason;

    #[test]
    fn put_off_says_why_the_tags_were_refused_without_leaking_temp_path() {
        let (reason, specifics, told) = put_off(intake::Deferred {
            reason: Reason::TagsUnsupported,
            detail: "no byte inventory possible: comment 'COMMENT' is not UTF-8".to_owned(),
            outage: false,
        });
        assert_eq!(reason, Reason::TagsUnsupported);
        assert_eq!(
            specifics.as_deref(),
            Some("no byte inventory possible: comment 'COMMENT' is not UTF-8")
        );
        assert_eq!(told, Reason::TagsUnsupported);

        let (empty_reason, empty_specifics, empty_told) = put_off(intake::Deferred {
            reason: Reason::TagsUnsupported,
            detail: String::new(),
            outage: false,
        });
        assert_eq!(empty_reason, Reason::TagsUnsupported);
        assert_eq!(empty_specifics, None);
        assert_eq!(empty_told, Reason::TagsUnsupported);
    }
}
