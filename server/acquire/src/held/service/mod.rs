//! What a person can do with an entry of the held list, and the loop that
//! keeps the list tidy.
//!
//! Import places files as a person's choice through the one intake, with
//! the plan of the download they came from: the check that held a file is
//! skipped, the comparison with your copy still runs, and a file no better
//! than it, or one AcoustID does not confirm is the track it would replace,
//! stays held until "Use this file" says to replace yours. Match
//! places them on an album a curator picked. Re-check asks AcoustID again.
//! Discard deletes the held copies. Each acts on the whole entry or the
//! files named, one batch per download they came from, and claims the
//! entry first (`held` to `placing`), so a second action, or the prune,
//! never runs on it at once. The loop also presses Retry by itself on
//! files our side could not take, at growing gaps.
//!
//! An import-folder file is read where it is, beneath the import folder,
//! and only while that is still the import folder. Discard deletes it from
//! there; once it went in, it is removed only while it still has the
//! exact bytes the library took.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_catalog::metadata::{Catalog, error::CatalogError};
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::jobs::queue::JobQueue;
use droppedneedle_library::tags::forensics::spectrogram::SpectrogramCache;

use super::HeldFolders;
use super::bulk_job::HeldBulkTracker;
use super::store::{Entry, EntryOrigin, HeldFile, HeldRows};
use crate::db::AcquireDb;
use crate::downloads::journal::Journal;
use crate::downloads::queue_rows::Viewer;
use crate::downloads::store::DownloadStore;
use crate::downloads::worker::DownloadWorker;
use crate::drop_import::{DropError, DropImports};
use crate::import_folder::site::ImportSite;
use crate::landing::ports::LandingLibrary;
use crate::reason::Reason;

mod bulk;
mod recheck_exec;
mod tend;

pub(crate) use tend::spawn_held_prune;
use tend::{Asker, refused, touches};
pub use tend::{
    imports_in_bulk, is_retry, is_unpaired_local_retry_entry, rechecks, retries_by_itself,
};

/// Job name of the loop that removes expired entries' copies, finishes
/// actions a restart cut off and retries files our side could not take.
pub const PRUNE_JOB: &str = "acquire-held-prune";

/// Job name of the shutdown hook that waits for in-flight held actions to
/// finish before SQLite closes.
pub const HELD_ACTIONS_JOB: &str = "held-actions";

/// Fingerprint checks one bulk re-check runs at most. Skipped files do
/// not count.
pub const BULK_RECHECK_LIMIT: usize = 25;

/// Entries one bulk import or discard takes at most.
pub const BULK_ACTION_LIMIT: usize = 25;

/// Bulk imports up to this count stay synchronous (`200 OK`); larger batches
/// enqueue on [`JobQueue`] and return `202 Accepted`.
pub const BULK_SYNC_IMPORT_LIMIT: usize = 5;

/// Why an action on the held list did not happen. The sentences are shown
/// as they are.
#[derive(Debug, thiserror::Error)]
pub enum HeldError {
    /// No such entry or file the caller may see.
    #[error("{0}")]
    NotFound(&'static str),
    /// The action cannot run now; the sentence says what to do.
    #[error("{0}")]
    Refused(String),
    /// Another action runs on the entry now.
    #[error("This entry is already being handled. Wait a moment and refresh.")]
    InUse,
    /// The request asked for something that cannot be: the sentence says
    /// what.
    #[error("{0}")]
    Invalid(String),
    /// The database was busy; nothing was changed and the action can run
    /// again.
    #[error("held list busy: {0}")]
    Busy(String),
    /// The store or the library could not be read or written.
    #[error("held list unavailable: {0}")]
    Unavailable(String),
    /// An outside metadata provider (MusicBrainz) could not answer.
    #[error("metadata provider unavailable: {0}")]
    ProviderUnavailable(String),
}

impl HeldError {
    /// User-safe message for 200-body per-item outcomes and single-entry recheck
    /// refusals. Logs internal `Unavailable` and `Busy` causes at `warn` and
    /// substitutes fixed plain sentences.
    pub(crate) fn public_message(
        &self,
        entry_id: i64,
        context: &'static str,
        unavailable_message: &'static str,
    ) -> String {
        match self {
            Self::Unavailable(cause) | Self::ProviderUnavailable(cause) => {
                tracing::warn!(entry_id, %cause, "{context}");
                unavailable_message.to_owned()
            }
            Self::Busy(operation) => {
                tracing::warn!(entry_id, %operation, "{context}: server busy");
                "The server was busy. Try this entry again.".to_owned()
            }
            Self::NotFound(message) => (*message).to_owned(),
            Self::Refused(message) | Self::Invalid(message) => message.clone(),
            Self::InUse => self.to_string(),
        }
    }
}

impl From<DbError> for HeldError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { operation } => Self::Busy(operation),
            DbError::LaneClosed => Self::Busy("lane closed".to_owned()),
            other => Self::Unavailable(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for HeldError {
    fn from(error: rusqlite::Error) -> Self {
        Self::from(DbError::from(error))
    }
}

impl From<crate::downloads::store::StoreError> for HeldError {
    fn from(error: crate::downloads::store::StoreError) -> Self {
        match error {
            crate::downloads::store::StoreError::Db(error) => Self::from(error),
            other => Self::Unavailable(other.to_string()),
        }
    }
}

impl From<DropError> for HeldError {
    fn from(error: DropError) -> Self {
        match error {
            DropError::Invalid(message) => Self::Invalid(message),
            DropError::NotFound => Self::NotFound(GONE),
            DropError::Conflict(message) => Self::Refused(message),
            DropError::Unavailable(cause) => Self::Unavailable(cause),
            DropError::Busy(operation) => Self::Busy(operation),
        }
    }
}

pub(super) const GONE: &str = "That held entry was not found. It may have been handled already.";

/// What an action did with the files it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Acted {
    /// Files now in the library.
    pub imported: usize,
    /// Files the library already held, so nothing was added.
    pub owned: usize,
    /// Files deleted.
    pub discarded: usize,
    /// Files still held, with why.
    pub held: Vec<Reason>,
    /// What went wrong with the files still held, when it was not their
    /// hold reason (a copy Discard could not delete).
    pub message: Option<String>,
}

/// What a bulk action does to each entry: the same as its own button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkAction {
    Import,
    Discard,
}

/// One file of a bulk re-check.
#[derive(Debug, Clone)]
pub struct Rechecked {
    pub entry_id: i64,
    pub file_id: i64,
    pub outcome: Result<bool, String>,
}

/// Active HTTP-started held actions and whether new ones may still begin.
#[derive(Default)]
struct HeldActions {
    closed: bool,
    active: usize,
}

fn try_begin_action(actions: &Mutex<HeldActions>) -> Result<(), HeldError> {
    let mut state = actions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.closed {
        return Err(HeldError::Busy("server is shutting down".to_owned()));
    }
    state.active = state.active.saturating_add(1);
    Ok(())
}

fn finish_action(actions: &Mutex<HeldActions>, done: &tokio::sync::Notify) {
    let mut state = actions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.active = state.active.saturating_sub(1);
    if state.active == 0 {
        done.notify_waiters();
    }
}

async fn wait_actions_idle(actions: &Mutex<HeldActions>, done: &tokio::sync::Notify) {
    loop {
        let notified = done.notified();
        tokio::pin!(notified);
        // Register waiter before reading `active` to prevent lost wakeups.
        notified.as_mut().enable();
        if actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active
            == 0
        {
            return;
        }
        notified.await;
    }
}

/// RAII tracker for one in-flight held HTTP action so shutdown drains it
/// before closing SQLite.
pub(crate) struct HeldActionGuard {
    held: Arc<HeldService>,
}

impl Drop for HeldActionGuard {
    fn drop(&mut self) {
        finish_action(&self.held.actions, &self.held.actions_done);
    }
}

/// Resolved MusicBrainz match target for curator MBID/URL paste.
pub use droppedneedle_catalog::metadata::models::ResolvedAlbumTarget as ResolvedMatchTarget;

/// The held list's actions and its prune.
pub struct HeldService {
    pub(super) db: AcquireDb,
    pub(super) journal: Arc<Journal>,
    pub(super) worker: Arc<DownloadWorker>,
    pub(super) drops: Arc<DropImports>,
    pub(super) folders: HeldFolders,
    /// The import folder, which its entries' files are read beneath.
    pub(super) site: Arc<ImportSite>,
    pub(super) catalog: Catalog,
    pub(super) queue: JobQueue,
    pub(super) bulk_tracker: HeldBulkTracker,
    /// Entries a restart found claimed: the action on them stopped part
    /// way, and the prune finishes them once the library's writes settle.
    pub(super) cut_off: Mutex<Vec<i64>>,
    /// In-flight detached HTTP held actions tracked for graceful shutdown.
    actions: Mutex<HeldActions>,
    /// Signalled when `actions.active` reaches zero.
    actions_done: tokio::sync::Notify,
    /// Bounded 16-entry in-memory LRU cache for on-demand held-file spectrograms.
    pub(super) spectrogram_cache: SpectrogramCache,
}

impl HeldService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        journal: Arc<Journal>,
        worker: Arc<DownloadWorker>,
        drops: Arc<DropImports>,
        folders: HeldFolders,
        site: Arc<ImportSite>,
        catalog: Catalog,
        queue: JobQueue,
    ) -> Self {
        Self {
            db: journal.db().clone(),
            journal,
            worker,
            drops,
            folders,
            site,
            catalog,
            queue,
            bulk_tracker: HeldBulkTracker::default(),
            cut_off: Mutex::new(Vec::new()),
            actions: Mutex::new(HeldActions::default()),
            actions_done: tokio::sync::Notify::new(),
            spectrogram_cache: SpectrogramCache::new(),
        }
    }

    /// Bounded live progress tracker shared with [`super::bulk_job::HeldBulkJobs`].
    pub(crate) fn bulk_tracker(&self) -> &HeldBulkTracker {
        &self.bulk_tracker
    }

    /// Claim an active-action slot for a detached HTTP held action; refuses
    /// with `Busy` (HTTP 503) once shutdown has closed held actions.
    pub(crate) fn begin_action(self: &Arc<Self>) -> Result<HeldActionGuard, HeldError> {
        try_begin_action(&self.actions)?;
        Ok(HeldActionGuard {
            held: Arc::clone(self),
        })
    }

    /// Stop admitting new HTTP held actions (shutdown, tests).
    pub fn close_actions(&self) {
        let mut state = self
            .actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed = true;
    }

    /// Wait until all admitted detached HTTP held actions finish (shutdown, tests).
    pub async fn wait_for_actions(&self) {
        wait_actions_idle(&self.actions, &self.actions_done).await;
    }

    /// The two folders held copies live in.
    pub fn folders(&self) -> &HeldFolders {
        &self.folders
    }

    pub(super) fn now(&self) -> i64 {
        self.db.clock().now_ms()
    }

    pub(super) async fn read<R, F>(&self, name: &'static str, op: F) -> Result<R, HeldError>
    where
        R: Send + 'static,
        F: FnOnce(&HeldRows<'_>) -> rusqlite::Result<R> + Send + 'static,
    {
        self.db
            .db()
            .read(name, move |conn| {
                Ok::<_, HeldError>(op(&HeldRows::new(conn))?)
            })
            .await
    }

    pub(super) async fn write<R, F>(&self, name: &'static str, op: F) -> Result<R, HeldError>
    where
        R: Send + 'static,
        F: FnOnce(&HeldRows<'_>, &DownloadStore<'_>) -> Result<R, HeldError> + Send + 'static,
    {
        self.db
            .db()
            .write(Lane::Foreground, name, move |tx| {
                op(&HeldRows::new(tx), &DownloadStore::new(tx))
            })
            .await
    }

    pub(super) fn library(&self) -> Arc<dyn LandingLibrary> {
        self.worker.landing().library().clone()
    }

    /// Open entries with their held files, newest first: the viewer's own,
    /// or everyone's for an admin who asks for `all`.
    pub async fn list(
        &self,
        viewer: &Viewer,
        release_group_mbid: Option<String>,
        task_id: Option<String>,
        all: bool,
    ) -> Result<Vec<Entry>, HeldError> {
        let owner = (!(all && viewer.admin)).then(|| viewer.user_id.clone());
        let admin = viewer.admin;
        self.read("held.list", move |rows| {
            rows.list(
                owner.as_deref(),
                admin,
                release_group_mbid.as_deref(),
                task_id.as_deref(),
            )
        })
        .await
    }

    /// One page of open entries with their held files, newest first, plus the
    /// total matching open entry count. `entry_id` narrows to one open entry
    /// without loosening the owner/admin visibility guard.
    pub async fn list_page(
        &self,
        viewer: &Viewer,
        release_group_mbid: Option<String>,
        task_id: Option<String>,
        entry_id: Option<i64>,
        all: bool,
        after: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<(Vec<Entry>, u64), HeldError> {
        let owner = (!(all && viewer.admin)).then(|| viewer.user_id.clone());
        let admin = viewer.admin;
        self.read("held.list_page", move |rows| {
            // One WAL snapshot so the page rows and total count agree.
            rows.list_page(
                owner.as_deref(),
                admin,
                release_group_mbid.as_deref(),
                task_id.as_deref(),
                entry_id,
                after,
                limit,
            )
        })
        .await
    }

    /// For each entry holding a better copy that waits on an album's match,
    /// the library album to check: the first copy of a held track whose
    /// album still refuses the replacement. An entry whose album has been
    /// checked since, or whose copies cannot be read, has none.
    pub async fn albums_to_check(&self, entries: &[Entry]) -> HashMap<i64, String> {
        let mut found = HashMap::new();
        let library = self.library();
        for entry in entries {
            let Some(group) = entry.release_group_mbid.as_deref() else {
                continue;
            };
            for file in &entry.files {
                let pairing = &file.pairing;
                let (Some(release), Some(track), Some(recording)) = (
                    pairing.release_mbid.as_deref(),
                    pairing.release_track_mbid.as_deref(),
                    pairing.recording_mbid.as_deref(),
                ) else {
                    continue;
                };
                if file.reason != Reason::AlbumNeedsCheck {
                    continue;
                }
                match library
                    .owned_copies(group, None, release, track, recording)
                    .await
                {
                    Ok(copies) => {
                        if let Some(copy) = copies.into_iter().find(|copy| copy.replace_refused) {
                            found.insert(entry.id, copy.album_id);
                            break;
                        }
                    }
                    Err(error) => {
                        tracing::warn!(entry_id = entry.id, %error, "the album to check could not be read");
                    }
                }
            }
        }
        found
    }

    /// One open entry the viewer may act on. Someone else's answers not
    /// found.
    pub async fn get(&self, viewer: &Viewer, entry_id: i64) -> Result<Entry, HeldError> {
        self.read("held.entry", move |rows| rows.entry(entry_id))
            .await?
            .filter(|entry| entry.state.is_open() && touches(viewer, entry.user_id.as_deref()))
            .ok_or(HeldError::NotFound(GONE))
    }

    /// Claim an entry for one action and answer it as it is now.
    pub(super) async fn claim(&self, viewer: &Viewer, entry_id: i64) -> Result<Entry, HeldError> {
        self.get(viewer, entry_id).await?;
        let claimed = self
            .write("held.claim", move |rows, _| {
                if !rows.claim(entry_id)? {
                    return Ok(None);
                }
                Ok(rows.entry(entry_id)?)
            })
            .await?;
        claimed.ok_or(HeldError::InUse)
    }

    /// Give an entry back after an action: waiting again, or resolved
    /// when none of its files is held any more.
    pub(super) async fn release(&self, entry_id: i64) {
        // An entry whose placed files could not be recorded stays claimed
        // for the prune, which settles it by what the library holds.
        if self.is_cut_off(entry_id) {
            return;
        }
        let now = self.now();
        if let Err(error) = self
            .write("held.release", move |rows, _| {
                Ok(rows.release(entry_id, now)?)
            })
            .await
        {
            tracing::warn!(entry_id, %error, "held entry not given back; the prune finishes it");
            self.remember_cut_off(entry_id);
        }
    }

    pub(super) fn is_cut_off(&self, entry_id: i64) -> bool {
        self.cut_off
            .lock()
            .is_ok_and(|cut_off| cut_off.contains(&entry_id))
    }

    /// The library took files but what became of them could not be
    /// written: the entry stays claimed and the prune settles it from the
    /// library's own record, so no file is placed twice.
    pub(super) fn record_failed(&self, entry_id: i64, error: HeldError) -> HeldError {
        tracing::warn!(entry_id, %error, "placed held files not recorded; the prune settles them");
        self.remember_cut_off(entry_id);
        error
    }

    pub(super) fn remember_cut_off(&self, entry_id: i64) {
        if let Ok(mut cut_off) = self.cut_off.lock()
            && !cut_off.contains(&entry_id)
        {
            cut_off.push(entry_id);
        }
    }

    /// The entry's held files an action takes: the ones named, or all. An
    /// entry with no held file left takes none, and the action's release
    /// resolves it.
    fn chosen(entry: &Entry, file_ids: Option<&[i64]>) -> Result<Vec<HeldFile>, HeldError> {
        if entry.files.is_empty() {
            return Ok(Vec::new());
        }
        let files: Vec<HeldFile> = match file_ids {
            None => entry.files.clone(),
            Some(ids) => entry
                .files
                .iter()
                .filter(|file| ids.contains(&file.id))
                .cloned()
                .collect(),
        };
        if files.is_empty() {
            return Err(HeldError::NotFound(
                "None of those files is held here any more. Refresh the list.",
            ));
        }
        Ok(files)
    }

    /// Import held files as a person's choice. A file held because our
    /// side could not take it is simply tried again. When none went in,
    /// the answer says why the first stays held.
    pub async fn import(
        &self,
        viewer: &Viewer,
        entry_id: i64,
        file_ids: Option<Vec<i64>>,
        actor: &str,
    ) -> Result<Acted, HeldError> {
        let asker = Asker::Person {
            admin: viewer.admin,
            overrules: true,
        };
        self.import_for(viewer, entry_id, file_ids, Some(actor), asker)
            .await
    }

    /// [`Self::import`] for a person or for the held loop's retry; `actor`
    /// is `None` for work that belongs to no user.
    async fn import_for(
        &self,
        viewer: &Viewer,
        entry_id: i64,
        file_ids: Option<Vec<i64>>,
        actor: Option<&str>,
        asker: Asker,
    ) -> Result<Acted, HeldError> {
        let entry = self.claim(viewer, entry_id).await?;
        let chosen = Self::chosen(&entry, file_ids.as_deref());
        // A person's explicit file pick may overrule AcoustID's doubt only
        // when every named file is one such an override covers. An empty
        // body or a mixed selection does not.
        let asker = match (&chosen, asker) {
            (
                Ok(files),
                Asker::Person {
                    admin,
                    overrules: true,
                },
            ) => Asker::Person {
                admin,
                overrules: file_ids.is_some()
                    && !files.is_empty()
                    && files.iter().all(|file| {
                        matches!(
                            file.reason,
                            Reason::FingerprintUnconfirmed
                                | Reason::NoBetterThanYours
                                | Reason::LowerDynamicRange
                        )
                    }),
            },
            (_, asker) => asker,
        };
        let result = match chosen {
            Ok(files)
                if !files.is_empty()
                    && is_unpaired_local_retry_entry(&entry)
                    && files.iter().all(|file| retries_by_itself(&entry, file)) =>
            {
                self.drops
                    .retry_entry(&entry, &files)
                    .await
                    .map(|matched| Acted {
                        imported: matched.imported,
                        owned: matched.owned,
                        held: matched.held_reasons,
                        ..Acted::default()
                    })
                    .map_err(HeldError::from)
            }
            Ok(files) => self.place(&entry, files, actor, asker, None).await,
            Err(error) => Err(error),
        };
        self.release(entry_id).await;
        let acted = result?;
        match acted.held.first() {
            Some(reason) if acted.imported == 0 => Err(refused(*reason)),
            _ => Ok(acted),
        }
    }

    /// Place an entry on the album a curator picked: its files are paired
    /// by the app, and a file that would replace a library copy needs
    /// AcoustID to confirm it.
    pub async fn match_album(
        &self,
        viewer: &Viewer,
        entry_id: i64,
        release_group_mbid: &str,
        file_ids: Option<Vec<i64>>,
        actor: &str,
    ) -> Result<Acted, HeldError> {
        let group = release_group_mbid.trim().to_ascii_lowercase();
        if group.is_empty() {
            return Err(HeldError::Invalid("Pick an album to match.".to_owned()));
        }
        let entry = self.claim(viewer, entry_id).await?;
        let result = match Self::chosen(&entry, file_ids.as_deref()) {
            Ok(files) if files.is_empty() => Ok(Acted::default()),
            Ok(files) => match entry.origin {
                EntryOrigin::Upload | EntryOrigin::ImportFolder => self
                    .drops
                    .match_entry(&entry, &files, &group)
                    .await
                    .map(|matched| Acted {
                        imported: matched.imported,
                        owned: matched.owned,
                        held: matched.held_reasons,
                        ..Acted::default()
                    })
                    .map_err(HeldError::from),
                EntryOrigin::Download => {
                    self.match_download(&entry, files, &group, actor, viewer.admin)
                        .await
                }
            },
            Err(error) => Err(error),
        };
        self.release(entry_id).await;
        result
    }

    /// Ask AcoustID again about files it heard as another recording or
    /// could not confirm; a file it now confirms is imported.
    pub async fn recheck(
        &self,
        viewer: &Viewer,
        entry_id: i64,
        file_ids: Option<Vec<i64>>,
        actor: &str,
    ) -> Result<Acted, HeldError> {
        let entry = self.claim(viewer, entry_id).await?;
        let result = match Self::chosen(&entry, file_ids.as_deref()) {
            Ok(files) if files.is_empty() => Ok(Acted::default()),
            Ok(files) => {
                let files: Vec<HeldFile> = files.into_iter().filter(rechecks).collect();
                if files.is_empty() {
                    Err(HeldError::Refused(
                        "Only files AcoustID heard as another recording, or could not confirm, \
                         can be re-checked."
                            .to_owned(),
                    ))
                } else {
                    self.recheck_files(&entry, files, Some(actor), viewer.admin)
                        .await
                }
            }
            Err(error) => Err(error),
        };
        self.release(entry_id).await;
        result
    }

    /// Resolve a curator's pasted MusicBrainz release URL, release-group URL,
    /// or bare UUID into canonical release-group metadata and edition fit hints.
    pub async fn resolve_match_target(
        &self,
        view: &LibraryView,
        raw_input: &str,
    ) -> Result<ResolvedMatchTarget, HeldError> {
        self.catalog
            .resolve_mbid_target(view, raw_input, true)
            .await
            .map_err(map_catalog_error)
    }
}

fn map_catalog_error(error: CatalogError) -> HeldError {
    match error {
        CatalogError::NotFound | CatalogError::Missing(_) => {
            HeldError::NotFound("No MusicBrainz album matched that ID.")
        }
        CatalogError::Invalid(message) => HeldError::Invalid(message),
        CatalogError::Unavailable(provider) => HeldError::ProviderUnavailable(provider.to_string()),
        CatalogError::Internal(cause) => HeldError::Unavailable(cause),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt as _;

    #[tokio::test]
    async fn held_actions_drain_blocks_until_inflight_finishes_and_rejects_after_close() {
        let actions = Arc::new(Mutex::new(HeldActions::default()));
        let done = Arc::new(tokio::sync::Notify::new());

        try_begin_action(&actions).expect("admits before close");
        actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .closed = true;
        assert!(
            matches!(try_begin_action(&actions), Err(HeldError::Busy(_))),
            "post-close action must be refused with Busy"
        );

        let wait = wait_actions_idle(&actions, &done);
        tokio::pin!(wait);
        assert!(
            wait.as_mut().now_or_never().is_none(),
            "wait_actions_idle must stay pending while an action is active"
        );
        tokio::task::yield_now().await;
        assert!(
            wait.as_mut().now_or_never().is_none(),
            "wait_actions_idle must remain pending across yields while active > 0"
        );

        finish_action(&actions, &done);
        assert!(
            wait.as_mut().now_or_never().is_some(),
            "wait_actions_idle resolves immediately once active hits 0"
        );
    }

    #[test]
    fn held_error_public_message_scrubs_unavailable_and_busy() {
        let unavailable = HeldError::Unavailable("sqlite disk I/O at /srv/secret/dn.db".to_owned());
        let msg = unavailable.public_message(7, "test context", "The re-check failed.");
        assert_eq!(msg, "The re-check failed.");

        let busy = HeldError::Busy("held.claim".to_owned());
        let msg = busy.public_message(7, "test context", "The re-check failed.");
        assert_eq!(msg, "The server was busy. Try this entry again.");
        assert!(!msg.contains("held.claim"));
    }
}
