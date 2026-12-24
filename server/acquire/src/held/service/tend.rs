//! Held-list background recovery, tending, retry/expiry loops, and shared helpers.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use droppedneedle_kernel::jobs::{AlreadyRunning, FnTick, Next, Schedule, Supervisor, TickCtx};
use droppedneedle_library::matching::Release;
use droppedneedle_providers::RequestPriority;

use super::{Acted, HELD_ACTIONS_JOB, HeldError, HeldService, PRUNE_JOB};
use crate::downloads::queue_rows::Viewer;
use crate::drop_import::store::DropJobSource;
use crate::held::store::{
    Entry, EntryOrigin, EntryState, FileState, HeldFile, HeldRoot, Pairing, local_only_reason,
};
use crate::intake::Gate;
use crate::landing::ports::LandingLibrary;
use crate::landing::probe::{self, LandedFile, Landing};
use crate::landing::{canonical_dirs, confine};
use crate::reason::{Reason, ReasonKind};

/// Entries one prune pass expires at most; the rest wait for the next.
const PRUNE_BATCH: i64 = 200;

/// Entries one pass retries at most; the rest wait for the next.
const RETRY_BATCH: i64 = 20;

impl HeldService {
    /// Startup, before any action can run: remember the entries an action
    /// had claimed when the server stopped, and remove copies in the held
    /// folder that no open entry names (a copy made just before a stop,
    /// before its row). The drop staging folder is left to its own job
    /// clean-up.
    pub async fn recover(&self) {
        match self.read("held.placing", |rows| rows.placing()).await {
            Ok(entries) => {
                for entry in entries {
                    self.remember_cut_off(entry.id);
                }
            }
            Err(error) => tracing::warn!(%error, "held entries unreadable at start"),
        }
        let named = match self
            .read("held.folder", |rows| rows.held_folder_paths())
            .await
        {
            Ok(named) => named,
            Err(error) => {
                tracing::warn!(%error, "held files unreadable; the held folder is left as is");
                return;
            }
        };
        let dir = self.folders.held.clone();
        let swept = tokio::task::spawn_blocking(move || {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return 0;
            };
            let mut removed = 0;
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if named.contains(&name) {
                    continue;
                }
                let path = entry.path();
                let gone = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                };
                match gone {
                    Ok(()) => removed += 1,
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "stray held copy not removed");
                    }
                }
            }
            removed
        })
        .await;
        match swept {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "stray held copies removed"),
            Err(error) => tracing::warn!(%error, "held folder sweep did not run"),
        }
    }

    /// One pass of the prune loop: finish actions a restart cut off,
    /// remove the held copies of entries past their expiry, drop
    /// import-folder files that left the folder, then retry the files our
    /// side could not take where their next try is due. Answers how many
    /// entries expired.
    pub async fn tend(&self) -> usize {
        self.finish_cut_off().await;
        let expired = self.expire_due().await;
        self.forget_vanished().await;
        self.retry_due().await;
        expired
    }

    /// Import-folder files a person moved away or deleted leave the list,
    /// as an action on them would: each held file of an entry waiting for a
    /// person is looked for beneath the import folder without following
    /// links, and one the filesystem says is absent is resolved as
    /// discarded. A folder that cannot be used, a file that cannot be
    /// checked or an entry a person is acting on is left as it is.
    async fn forget_vanished(&self) {
        let entries = match self
            .read("held.import_folder_entries", |rows| {
                rows.list(None, true, None, None)
            })
            .await
        {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(%error, "held import-folder entries unreadable; the check waits");
                return;
            }
        };
        for entry in entries.into_iter().filter(|entry| {
            entry.origin == EntryOrigin::ImportFolder && entry.state == EntryState::Held
        }) {
            let folder = match self.import_folder_now(&entry).await {
                Ok(Ok(folder)) => folder,
                // No longer the import folder, or not usable now: its
                // leftovers stay as they are.
                Ok(Err(_)) => continue,
                Err(error) => {
                    tracing::warn!(entry_id = entry.id, %error, "held entry's import folder unreadable");
                    continue;
                }
            };
            let candidates: Vec<(i64, PathBuf)> = entry
                .files
                .iter()
                .filter(|file| file.root == HeldRoot::Import)
                .filter_map(|file| Some((file.id, crate::held::below(&folder, &file.path)?)))
                .collect();
            if candidates.is_empty() {
                continue;
            }
            let gone = match tokio::task::spawn_blocking(move || {
                let mut gone = Vec::new();
                for (file_id, path) in candidates {
                    match confine::exists_beneath(std::slice::from_ref(&folder), &path) {
                        Ok(true) => {}
                        Ok(false) => gone.push(file_id),
                        Err(error) => {
                            tracing::warn!(file_id, %error, "held file could not be checked");
                        }
                    }
                }
                gone
            })
            .await
            {
                Ok(gone) => gone,
                Err(error) => {
                    tracing::warn!(entry_id = entry.id, %error, "held file check did not run");
                    continue;
                }
            };
            if gone.is_empty() {
                continue;
            }
            let (entry_id, now) = (entry.id, self.now());
            match self
                .write("held.vanished", move |rows, _| {
                    if !rows.claim(entry_id)? {
                        return Ok(0);
                    }
                    let moved = rows.resolve(entry_id, &gone, FileState::Discarded, now)?;
                    rows.release(entry_id, now)?;
                    Ok(moved)
                })
                .await
            {
                Ok(0) => {}
                Ok(moved) => {
                    tracing::info!(
                        entry_id,
                        files = moved,
                        "vanished import-folder files taken off the held list"
                    );
                }
                Err(error) => {
                    tracing::warn!(entry_id, %error, "vanished import-folder files stay listed");
                }
            }
        }
    }

    /// Retry each due entry's files held for a library reason, exactly as
    /// its owner pressing Retry would, and give an upload or import-folder
    /// album held before local-only albums existed, as no album could be
    /// told, its one look by that rule. An entry whose files still cannot
    /// go in waits longer before its next try; a busy database, imports
    /// not set up yet, or a person acting on the entry spend no try.
    async fn retry_due(&self) {
        let now = self.now();
        let due = match self
            .read("held.retry_due", move |rows| {
                rows.due_retries(now, RETRY_BATCH)
            })
            .await
        {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(%error, "held entries to retry unreadable; the retry waits");
                return;
            }
        };
        for (entry_id, owner) in due {
            // Work of no user is retried as an admin's view of it.
            // The entry and whether it waits for its look are read in one
            // snapshot, so the files chosen are the ones the look is for.
            let (files, again) = match self
                .read("held.retry_files", move |rows| {
                    let Some(entry) = rows.entry(entry_id)? else {
                        return Ok(None);
                    };
                    Ok(Some((rows.look_due(entry_id)?, entry)))
                })
                .await
            {
                Ok(Some((look, entry))) => {
                    // An upload or import-folder album put off with no file
                    // on a track goes through drop import's steps again.
                    // The entry lists only held files, and DUE_RETRIES
                    // lists one with none paired only while none went in.
                    // So does one held as no album match, or for tags
                    // naming an album the files don't fit, once only: a
                    // hold from before local-only albums existed.
                    let again = is_unpaired_local_retry_entry(&entry);
                    let files = entry
                        .files
                        .iter()
                        .filter(|file| {
                            if again {
                                is_retry(file.reason) || (look && local_only_reason(file.reason))
                            } else {
                                retries_by_itself(&entry, file)
                            }
                        })
                        .map(|file| file.id)
                        .collect::<Vec<_>>();
                    (files, again)
                }
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(entry_id, %error, "held entry to retry unreadable");
                    continue;
                }
            };
            if files.is_empty() {
                continue;
            }
            let viewer = Viewer {
                user_id: owner.clone().unwrap_or_default(),
                admin: owner.is_none(),
            };
            let retried = if again {
                self.again_for(&viewer, entry_id, files).await
            } else {
                self.import_for(
                    &viewer,
                    entry_id,
                    Some(files),
                    owner.as_deref(),
                    Asker::Loop,
                )
                .await
            };
            match retried {
                Ok(acted) => {
                    tracing::info!(entry_id, imported = acted.imported, "held files retried");
                }
                Err(HeldError::Busy(operation)) => {
                    tracing::info!(entry_id, operation, "held retry waits for a busy database");
                    continue;
                }
                Err(HeldError::InUse | HeldError::NotFound(_)) => continue,
                Err(HeldError::Refused(message) | HeldError::Invalid(message)) => {
                    tracing::info!(entry_id, message, "held files still held after a retry");
                }
                Err(HeldError::Unavailable(cause) | HeldError::ProviderUnavailable(cause)) => {
                    tracing::warn!(entry_id, %cause, "held retry failed");
                }
            }
            let now = self.now();
            if let Err(error) = self
                .write("held.retry_schedule", move |rows, _| {
                    Ok(rows.schedule_retry(entry_id, now)?)
                })
                .await
            {
                tracing::warn!(entry_id, %error, "held retry not rescheduled; the next pass tries again");
            }
        }
    }

    /// Retry an upload's or import-folder album's unpaired files through
    /// drop import's steps ([`DropImports::retry_entry`]), under the entry's
    /// claim.
    async fn again_for(
        &self,
        viewer: &Viewer,
        entry_id: i64,
        file_ids: Vec<i64>,
    ) -> Result<Acted, HeldError> {
        let entry = self.claim(viewer, entry_id).await?;
        let result = match Self::chosen(&entry, Some(&file_ids)) {
            Ok(files) if files.is_empty() => Ok(Acted::default()),
            Ok(files) => self
                .drops
                .retry_entry(&entry, &files)
                .await
                .map(|matched| Acted {
                    imported: matched.imported,
                    owned: matched.owned,
                    held: matched.held_reasons,
                    ..Acted::default()
                })
                .map_err(HeldError::from),
            Err(error) => Err(error),
        };
        self.release(entry_id).await;
        result
    }

    /// An action a restart cut off: once every library write from its
    /// staging folder is over, each file that went in is marked imported
    /// there and then (so nobody places it twice), and the entry waits
    /// again with the rest.
    async fn finish_cut_off(&self) {
        let pending: Vec<i64> = self
            .cut_off
            .lock()
            .map(|cut_off| cut_off.clone())
            .unwrap_or_default();
        if pending.is_empty() {
            return;
        }
        let library = self.library();
        for entry_id in pending {
            let entry = match self
                .read("held.cut_off", move |rows| rows.entry(entry_id))
                .await
            {
                Ok(Some(entry)) if entry.state == crate::held::store::EntryState::Placing => entry,
                Ok(_) => {
                    self.forget_cut_off(entry_id);
                    continue;
                }
                Err(error) => {
                    tracing::warn!(entry_id, %error, "cut-off held entry unreadable");
                    continue;
                }
            };
            let placed = match library.placed_sources(&staging_name(&entry)).await {
                Ok(Some(placed)) => placed,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(entry_id, %error, "cut-off held entry waits for the library");
                    continue;
                }
            };
            let mut committed = Vec::new();
            let mut absent = Vec::new();
            for file in &entry.files {
                let Ok(Some((root_dir, path))) = self.located_with_root(&entry, file).await else {
                    continue;
                };
                // A discard cut off after it removed the copy: the row goes
                // too. A folder that is not there says nothing about a file.
                let folder_there = match self.folders.dir(file.root) {
                    Some(dir) => tokio::fs::try_exists(dir).await.unwrap_or(false),
                    None => true,
                };
                let checked = tokio::task::spawn_blocking(move || {
                    let opened = droppedneedle_kernel::beneath::open_file_beneath(
                        &root_dir,
                        &path,
                        droppedneedle_kernel::beneath::RootLinks::Follow,
                    )?;
                    let before = confine::Identity::of(&opened.metadata()?);
                    let (sha, _) = droppedneedle_kernel::db::backup::read_sha256(&opened)?;
                    if confine::Identity::of(&opened.metadata()?) != before {
                        return Err(std::io::Error::other("the file changed while it was read"));
                    }
                    Ok::<_, std::io::Error>(sha)
                })
                .await;
                match checked {
                    Ok(Ok(sha)) if placed.contains(&sha) => committed.push(file.clone()),
                    Ok(Err(error))
                        if folder_there && error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        absent.push(file.id);
                    }
                    _ => {}
                }
            }
            let sidecar_rels: Vec<String> =
                if entry.origin == EntryOrigin::ImportFolder && !committed.is_empty() {
                    let shared = match entry.drop_item_id {
                        Some(item_id) => self.drops.shares_folder(item_id).await,
                        None => true,
                    };
                    if shared {
                        Vec::new()
                    } else if let Ok(folder) = self.import_folder_of(&entry).await {
                        let albums = committed
                            .iter()
                            .map(|file| crate::import_folder::walk::album_folder(&file.path))
                            .collect();
                        crate::import_folder::walk::collect_sidecars(folder.clone(), albums)
                            .await
                            .into_iter()
                            .filter_map(|sidecar| {
                                sidecar
                                    .path
                                    .strip_prefix(&folder)
                                    .ok()
                                    .map(|rel| rel.to_string_lossy().into_owned())
                            })
                            .collect()
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };
            let ids: Vec<i64> = committed.iter().map(|file| file.id).collect();
            let mut pending_removals: Vec<String> =
                if entry.origin == EntryOrigin::ImportFolder && !committed.is_empty() {
                    committed.iter().map(|file| file.path.clone()).collect()
                } else {
                    Vec::new()
                };
            if entry.origin == EntryOrigin::ImportFolder && !committed.is_empty() {
                for rel in &sidecar_rels {
                    if !pending_removals.contains(rel) {
                        pending_removals.push(rel.clone());
                    }
                }
            }
            let (item, now, entry_origin) = (entry.drop_item_id, self.now(), entry.origin);
            let had_absent = !absent.is_empty();
            let written = self
                .write("held.finish_cut_off", move |rows, _| {
                    if let Some(item) = item {
                        rows.add_item_imports(item, ids.len())?;
                        if entry_origin == EntryOrigin::ImportFolder && !pending_removals.is_empty()
                        {
                            rows.append_item_removals(item, &pending_removals, now)?;
                        }
                    }
                    rows.resolve(entry_id, &ids, FileState::Imported, now)?;
                    rows.resolve(entry_id, &absent, FileState::Discarded, now)?;
                    rows.release(entry_id, now)?;
                    Ok(())
                })
                .await;
            match written {
                Ok(()) => {
                    tracing::info!(
                        entry_id,
                        imported = committed.len(),
                        "held action cut off by a restart finished"
                    );
                    self.consume(&entry, &committed, &sidecar_rels).await;
                    if let Some(item) = item {
                        self.drops.tidy_item(item).await;
                    }
                    if entry_origin == EntryOrigin::Download
                        && (!committed.is_empty() || had_absent)
                    {
                        self.worker.wake();
                    }
                    self.forget_cut_off(entry_id);
                }
                Err(error) => tracing::warn!(entry_id, %error, "cut-off held entry not finished"),
            }
        }
    }

    fn forget_cut_off(&self, entry_id: i64) {
        if let Ok(mut cut_off) = self.cut_off.lock() {
            cut_off.retain(|id| *id != entry_id);
        }
    }

    /// Expire every entry past its expiry: each is claimed first (`held`
    /// to `placing`, so one being acted on is skipped), then its held
    /// copies are removed, and only the files whose copies are gone are
    /// discarded. An entry with a copy that could not be removed stays
    /// listed and the next prune tries again. Nothing else is deleted.
    async fn expire_due(&self) -> usize {
        let now = self.now();
        let due = match self
            .read("held.due", move |rows| rows.due(now, PRUNE_BATCH))
            .await
        {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(%error, "expired held entries unreadable; the prune waits");
                return 0;
            }
        };
        let mut expired = 0;
        let mut expired_download = false;
        for entry_id in due {
            let claimed = self
                .write("held.expire_claim", move |rows, _| {
                    let entry = rows.entry(entry_id)?;
                    let origin = entry.as_ref().map(|entry| entry.origin);
                    let item = entry.and_then(|entry| entry.drop_item_id);
                    Ok(rows
                        .claim_expired(entry_id, now)?
                        .map(|copies| (copies, item, origin)))
                })
                .await;
            let (copies, item, origin) = match claimed {
                Ok(Some(claimed)) => claimed,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(entry_id, %error, "expired held entry not claimed");
                    continue;
                }
            };
            let mut gone = Vec::with_capacity(copies.len());
            for (file_id, root, path) in &copies {
                let Some(dir) = self.folders.dir(*root) else {
                    continue;
                };
                if crate::held::remove_copy(dir, path).await {
                    gone.push(*file_id);
                }
            }
            let files = copies.len();
            let finished = self
                .write("held.expire", move |rows, _| {
                    Ok(rows.expire(entry_id, &gone, now)?)
                })
                .await;
            match finished {
                Ok(true) => {
                    if let Some(item) = item {
                        self.drops.tidy_item(item).await;
                    }
                    if origin == Some(EntryOrigin::Download) {
                        expired_download = true;
                    }
                    tracing::info!(entry_id, files, "held entry expired after 90 days");
                    expired += 1;
                }
                Ok(false) => {
                    tracing::warn!(entry_id, "expired held entry kept: a copy was not removed");
                }
                Err(error) => {
                    tracing::warn!(entry_id, %error, "expired held entry not finished; the prune finishes it");
                    self.remember_cut_off(entry_id);
                }
            }
        }
        if expired_download {
            self.worker.wake();
        }
        expired
    }
}

/// What a match decided for one held file: resolved, or held again with
/// its reason, detail, new pairing, AcoustID heard evidence, and forensic
/// evidence.
pub(super) type Decided = (
    i64,
    Option<FileState>,
    Option<(
        Reason,
        String,
        Pairing,
        Option<droppedneedle_providers::acoustid::AcoustIdEvidence>,
        crate::held::store::ForensicEvidence,
    )>,
);

/// The staging folder name an entry's imports are written under, which is
/// how a restart finds what an action placed.
pub(super) fn staging_name(entry: &Entry) -> String {
    match (entry.origin, entry.drop_item_id) {
        (EntryOrigin::Upload | EntryOrigin::ImportFolder, Some(item)) => format!("drop-{item}"),
        _ => format!("held-{}", entry.id),
    }
}

/// The drop job source an entry's files came from, for plugins.
pub(super) fn job_source(entry: &Entry) -> DropJobSource {
    match entry.origin {
        EntryOrigin::ImportFolder => DropJobSource::ImportFolder,
        EntryOrigin::Upload | EntryOrigin::Download => DropJobSource::Upload,
    }
}

/// Who asked for `entry`'s files by handing them over, and when (ms). A
/// download's owner is not asked: whoever asked for the album waits for it.
pub(super) fn asking_owner(entry: &Entry) -> Option<(&str, i64)> {
    if entry.origin == EntryOrigin::Download {
        return None;
    }
    let owner = entry.user_id.as_deref()?;
    Some((owner, entry.created_at))
}

/// Whether `viewer` may see and act on an entry of `owner`: work of no
/// user (the import folder's) is an admin's.
pub(super) fn touches(viewer: &Viewer, owner: Option<&str>) -> bool {
    match owner {
        Some(owner) => viewer.may_touch(owner),
        None => viewer.admin,
    }
}

/// Who asked for an import: a person pressing a button, or the held loop
/// retrying by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Asker {
    /// `admin` when the person pressing is an admin, whose press approves
    /// the album for everyone it lands for. `overrules` when the press is
    /// one file's own button, which takes a file AcoustID doubted over the
    /// library's copy; importing several at once and Re-check do not.
    Person {
        admin: bool,
        overrules: bool,
    },
    Loop,
}

impl Asker {
    /// A person waits on the answer; the loop is background work.
    pub(super) fn priority(self) -> RequestPriority {
        match self {
            Self::Person { .. } => RequestPriority::UserInitiated,
            Self::Loop => RequestPriority::BackgroundSync,
        }
    }

    /// The same press on `files` files: one that takes several says
    /// nothing about each.
    pub(super) fn taking(self, files: usize) -> Self {
        match self {
            Self::Person { admin, overrules } => Self::Person {
                admin,
                overrules: overrules && files == 1,
            },
            Self::Loop => Self::Loop,
        }
    }

    /// Whether the press answers what a file was held for.
    pub(super) fn answers(self, reason: Reason) -> bool {
        !matches!(
            (self, reason),
            (
                Self::Person {
                    overrules: false,
                    ..
                },
                Reason::FingerprintMismatch | Reason::FingerprintUnconfirmed
            )
        )
    }

    /// The intake gate: the loop never places a second copy of a track
    /// the library already holds.
    pub(super) fn gate(self) -> Gate {
        match self {
            Self::Person { .. } => Gate::PersonChoseFile,
            Self::Loop => Gate::HeldRetry,
        }
    }
}

/// One release's tracklist, or the refusal that says why it cannot be read.
pub(super) async fn read_release(
    library: &Arc<dyn LandingLibrary>,
    entry: &Entry,
    release_mbid: &str,
    priority: RequestPriority,
) -> Result<Release, HeldError> {
    match library.release(release_mbid, priority).await {
        Ok(Some(release)) => Ok(release),
        Ok(None) => Err(HeldError::Refused(
            "The album's edition is no longer on MusicBrainz. Choose another edition \
             on the album page, then import again."
                .to_owned(),
        )),
        Err(error) => {
            tracing::warn!(entry_id = entry.id, ?error, "release lookup failed");
            Err(HeldError::Refused(
                "MusicBrainz could not be reached to read the album's tracklist. \
                 Try again in a minute."
                    .to_owned(),
            ))
        }
    }
}

/// Whether a file's hold is one AcoustID can settle on a second ask.
pub fn rechecks(file: &HeldFile) -> bool {
    match file.reason {
        Reason::FingerprintMismatch | Reason::FingerprintUnconfirmed => true,
        // With no track to check against, only Match can settle it.
        Reason::AcoustidUnavailable => file.is_paired(),
        _ => false,
    }
}

/// What a Re-check found out about one file.
pub(super) enum Checked {
    Confirmed,
    NotConfirmed,
    /// Placed as an automatic import is, which asks AcoustID itself.
    AsAutomatic,
}

/// The answer for a file that stays held.
pub(super) fn refused(reason: Reason) -> HeldError {
    HeldError::Refused(format!("{} {}", reason.message(), reason.action()))
}

/// Read files off the async workers, never entering the library.
pub(super) async fn probe_files(library: &dyn LandingLibrary, paths: Vec<PathBuf>) -> Landing {
    let library_dirs = library.library_dirs();
    match tokio::task::spawn_blocking(move || {
        let libraries = canonical_dirs(&library_dirs);
        probe::probe(&paths, &libraries)
    })
    .await
    {
        Ok(landing) => landing,
        Err(error) => {
            tracing::error!(%error, "held file probe did not run");
            Landing::default()
        }
    }
}

/// A held file as the intake reads it. `None` when it cannot be read as
/// audio.
pub(super) async fn probe_held(path: &Path) -> Option<LandedFile> {
    let paths = vec![path.to_path_buf()];
    match tokio::task::spawn_blocking(move || probe::probe(&paths, &[])).await {
        Ok(landing) => landing.audio.into_iter().next(),
        Err(error) => {
            tracing::warn!(%error, "held file probe failed");
            None
        }
    }
}

/// The track of `release` a held file was paired to: by release track,
/// else by recording.
pub(super) fn track_on(release: &Release, pairing: &Pairing) -> Option<usize> {
    let same = |left: &str, right: Option<&str>| {
        right.is_some_and(|right| !right.is_empty() && left.eq_ignore_ascii_case(right))
    };
    release
        .tracks
        .iter()
        .position(|track| same(&track.id, pairing.release_track_mbid.as_deref()))
        .or_else(|| {
            release
                .tracks
                .iter()
                .position(|track| same(&track.recording_id, pairing.recording_mbid.as_deref()))
        })
}

/// Whether `entry` is an upload or import-folder entry with no paired files
/// and no resolved sibling files (a local-only album put off), matching
/// `sql::RETRIES`.
pub fn is_unpaired_local_retry_entry(entry: &Entry) -> bool {
    matches!(
        entry.origin,
        EntryOrigin::Upload | EntryOrigin::ImportFolder
    ) && !entry.has_resolved_files
        && !entry.files.is_empty()
        && entry.files.iter().all(|file| !file.is_paired())
}

/// Whether bulk Import takes a file: one its entry offers Import or Retry
/// for, or that is no better than yours. A lower-quality version, a file
/// AcoustID could not confirm, a single found only on its album, forensic
/// holds and an unpaired file not retried by itself wait for their own button.
pub fn imports_in_bulk(entry: &Entry, file: &HeldFile) -> bool {
    match file.reason {
        Reason::AlbumVersionOnly
        | Reason::VersionLowerQuality
        | Reason::SuspectTranscode
        | Reason::LowerDynamicRange
        | Reason::Corrupt
        | Reason::FingerprintUnconfirmed => false,
        Reason::NoBetterThanYours => true,
        _ => file.is_paired() || retries_by_itself(entry, file),
    }
}

/// Whether a reason's hold is retried as it is ("Retry") rather than
/// imported past the check that held it.
pub fn is_retry(reason: Reason) -> bool {
    reason.kind() == ReasonKind::Library
}

/// An upload waiting for AcoustID with a track to go to: it settles as an
/// automatic import does, through [`Gate::HeldRetry`], which never replaces a
/// library copy.
pub(super) fn settles_as_automatic(file: &HeldFile) -> bool {
    file.reason == Reason::AcoustidUnavailable
        && matches!(file.root, HeldRoot::Drop | HeldRoot::Import)
        && file.is_paired()
}

/// Whether a held file is retried by itself: paired with a track and held
/// for a library reason or waiting for AcoustID as an upload, or an unpaired
/// upload/import-folder file held for a library reason in an entry where
/// nothing is paired and nothing has resolved yet.
pub fn retries_by_itself(entry: &Entry, file: &HeldFile) -> bool {
    if file.is_paired() {
        is_retry(file.reason) || settles_as_automatic(file)
    } else {
        is_retry(file.reason)
            && matches!(file.root, HeldRoot::Drop | HeldRoot::Import)
            && is_unpaired_local_retry_entry(entry)
    }
}

/// The held list's loop runs every five minutes, the first pass a minute
/// after start: often enough for the first automatic retry, five minutes
/// after a hold.
const HELD_PRUNE_INTERVAL: Duration = Duration::from_secs(300);
const HELD_PRUNE_DELAY: Duration = Duration::from_secs(60);

/// The held list's loop: a minute after start, then every five
/// minutes, it finishes actions a restart cut off, removes the held
/// copies of entries past their expiry, drops import-folder files that
/// left the folder and retries the files our side could not take whose
/// next try is due.
pub(crate) fn spawn_held_prune(
    supervisor: &Supervisor,
    held: Arc<HeldService>,
) -> Result<(), AlreadyRunning> {
    let drain_held = Arc::clone(&held);
    supervisor.periodic(
        PRUNE_JOB,
        Schedule::new(HELD_PRUNE_INTERVAL).with_initial_delay(HELD_PRUNE_DELAY),
        FnTick(move |ctx: TickCtx| {
            let held = held.clone();
            async move {
                tokio::select! {
                    () = ctx.token().cancelled() => {}
                    _ = held.tend() => {}
                }
                Ok(Next::Continue)
            }
        }),
    )?;
    supervisor.one_shot(HELD_ACTIONS_JOB, move |ctx| async move {
        ctx.token().cancelled().await;
        drain_held.close_actions();
        drain_held.wait_for_actions().await;
        Ok(())
    })
}
