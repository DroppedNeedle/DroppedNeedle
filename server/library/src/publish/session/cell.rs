//! Publish session cell, sandbox roots, placement tracking, held bundles, and
//! leftover file checks.
//!
//! One [`PublishCell`] holds the open publisher over the live sandbox and
//! reopens (with reconciliation) whenever usable library roots or recycle bins
//! change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::adapters::FsSpaceProbe;
use crate::publish::journal::{JournalState, JournalStore};
use crate::publish::paths::{ResolvedRoot, Root, left_out, resolve_roots};
use crate::publish::publisher::{Publisher, locate};
use crate::publish::recovery::{LEFTOVER_LIST_MAX, Leftover, LeftoverReport};
use crate::publish::snapshots::BlobStore;
use crate::publish::{PlacementMode, PublishError, Sandbox};
use crate::scan::models::EffectivePolicy;
use crate::scan::roots::RootRegistry;
use crate::wiring::RootDirs;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{CancelFlag, Db, DbError, Lane};
use droppedneedle_kernel::jobs::queue::JobQueue;

/// Open publisher plus the sandbox it runs under.
pub(crate) struct OpenPublish {
    pub(crate) sandbox: Sandbox,
    pub(crate) publisher: Publisher<FsSpaceProbe>,
    session: SessionRoots,
}

/// What a publish session is open over: the usable library roots and the
/// recycle bins, each by id and folder (`Err` with the cause while the
/// bins are unknown), and the real folder each root resolves to now. A
/// change to any of them reopens the session, so a library folder whose
/// link is pointed somewhere else is probed and given its bins afresh. A
/// caller works it out once and refreshes to that one answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionRoots {
    library: Vec<Root>,
    /// Excluded library folders: files in their included subfolders are
    /// in the catalog, and only a removal may take them out.
    remove_only: Vec<Root>,
    /// Each root's real folder by id; `None` while it does not resolve.
    resolved: Vec<(String, Option<PathBuf>)>,
    bins: Result<Vec<Root>, crate::publish::bin::BinsUnknown>,
}

impl SessionRoots {
    /// Build a session snapshot from already-resolved roots, `left_out` ids,
    /// and resolved recycle bins (computed lock-free outside `PublishCell`).
    pub(crate) fn build(
        registry: &RootRegistry,
        resolved: Vec<ResolvedRoot>,
        left_out: &[String],
        bins: Result<Vec<Root>, crate::publish::bin::BinsUnknown>,
    ) -> Self {
        let kept = |root: &Root| !left_out.contains(&root.id);
        Self {
            library: PublishCell::root_dirs(registry)
                .into_iter()
                .filter(kept)
                .collect(),
            remove_only: PublishCell::remove_only_dirs(registry)
                .into_iter()
                .filter(kept)
                .collect(),
            resolved: resolved
                .into_iter()
                .filter(|root| !left_out.contains(&root.id))
                .map(|root| (root.id, root.real))
                .collect(),
            bins,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.library.is_empty() && self.remove_only.is_empty()
    }
}

/// Publish state. Empty until the first usable root is configured;
/// reopened (with reconciliation) whenever the usable roots or the
/// recycle bins change. Session preparation (`resolve_roots`, recycle-bin
/// checks/marking) runs lock-free on [`crate::wiring::LibraryCore`] before
/// acquiring this cell's `RwLock`. No database read or write closure takes
/// that lock, so holding it across a database call cannot deadlock the lane.
pub struct PublishCell {
    db: Db,
    /// Wall time for the publisher and its recovery.
    clock: Arc<dyn Clock>,
    /// The jobs table a commit queues its follow-up work on.
    jobs: JobQueue,
    /// The undo folder each publisher keeps before-states in.
    blobs: BlobStore,
    /// Live post-cleanup folder digest channel to the folder watcher.
    watcher_sync: crate::scan::watcher::WatcherSync,
    /// Roots marked dirty for follow-up scan when recovery finishes an
    /// unsynced bundle.
    dirty: crate::scan::watcher::DirtyScopes,
    /// Work wakeups notified when recovery marks roots dirty for scan.
    wakeups: crate::scan::watcher::WorkWakeups,
    /// Cross-area port keeping playback events aligned on continuation.
    track_retargeter: Arc<dyn crate::corrections::continuation::TrackRetargeter>,
    pub(crate) cell: Option<OpenPublish>,
    placement: RootPlacement,
    /// Monotonic `(registry_epoch, management_rev)` of the last session
    /// installed into `cell`, preventing stale lock-free preparations from
    /// downgrading a newer session.
    applied_revs: Option<(u64, i64)>,
    /// The (bundle, root) pairs recovery last found waiting for their
    /// library folder, so each change is logged once.
    waiting: BTreeSet<(String, String)>,
}

/// How files can be placed under each root of the open publisher session,
/// as its probes found. Kept beside the cell so a read never waits on a
/// publish holding it, and never probes: only a publish or an
/// administrator's "Check again" does.
#[derive(Clone, Default)]
pub struct RootPlacement {
    pub(crate) open: std::sync::Arc<std::sync::Mutex<Option<Sandbox>>>,
}

impl RootPlacement {
    /// The mode of one root as last probed. `Unknown` for a root the open
    /// session does not hold, and while no session is open.
    pub fn mode(&self, root_id: &str) -> PlacementMode {
        self.open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map_or(PlacementMode::Unknown, |sandbox| {
                sandbox.placement_mode(root_id)
            })
    }

    fn follow(&self, session: Option<Sandbox>) {
        *self
            .open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = session;
    }
}

/// What a placement check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacementCheck {
    /// The root's mode now.
    pub mode: PlacementMode,
    /// False when the probe could not tell (a full or read-only disk, a
    /// share that did not answer). `mode` is then what was known before.
    pub answered: bool,
}

/// Unsettled publish bundles as the journal records them: anything not
/// cleaned, compensated, or flagged for an administrator. Its reads never
/// wait on a publish holding the cell. `committed` and `unsettled` decide
/// a job's next step, so they wait for a connection instead of answering
/// busy; `list` is a status read on the request pool.
#[derive(Clone)]
pub struct HeldBundles {
    pub(super) db: Db,
}

impl HeldBundles {
    pub(crate) fn new(db: Db) -> Self {
        Self { db }
    }

    /// True when the publisher committed `bundle_id`: its files changed
    /// even if whoever asked never heard back. Blocking.
    pub fn committed(&self, bundle_id: &str) -> Result<bool, PublishError> {
        use crate::publish::JournalState;
        self.db
            .read_long("publish.held_committed", &CancelFlag::never(), |conn| {
                let journals = JournalStore::new(conn).bundle(bundle_id)?;
                if journals.iter().any(|journal| {
                    matches!(
                        journal.state,
                        JournalState::Committed
                            | JournalState::Cleaned
                            | JournalState::CleanupPending
                    )
                }) {
                    return Ok(true);
                }
                // A journal flagged for an administrator after the commit: the
                // catalog already points at the bytes this bundle published.
                for journal in journals
                    .iter()
                    .filter(|journal| journal.state == JournalState::NeedsAttention)
                {
                    let Some(track_id) = journal.track_id.as_deref() else {
                        continue;
                    };
                    if let Some(located) = locate(conn, track_id)?
                        && located.root_id == journal.dest_root
                        && located.rel_path == journal.dest_rel
                        && located.published_sha256 == journal.staged_sha256
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
    }

    /// True while `bundle_id` has journals neither committed nor settled:
    /// recovery has not decided yet whether it finishes or unwinds.
    /// Blocking.
    pub fn unsettled(&self, bundle_id: &str) -> Result<bool, PublishError> {
        use crate::publish::JournalState;
        let journals =
            self.db
                .read_long("publish.held_unsettled", &CancelFlag::never(), |conn| {
                    JournalStore::new(conn).bundle(bundle_id)
                })?;
        Ok(journals.iter().any(|journal| {
            !journal.state.is_terminal()
                && !matches!(
                    journal.state,
                    JournalState::Committed | JournalState::CleanupPending
                )
        }))
    }

    /// Bundle ids with unsettled journals. Blocking.
    pub fn list(&self) -> Result<Vec<String>, PublishError> {
        self.db.read_blocking("publish.held_list", |conn| {
            JournalStore::new(conn).active_bundles()
        })
    }
}

/// How long a root's leftover check stands before the root is looked
/// through again. A hidden file counts only once it is a day old.
const LEFTOVER_RECHECK_MS: i64 = 6 * 60 * 60 * 1000;

/// Hidden files under the library roots that no journal row names, as the
/// last look through each root found them, kept in the database. Nothing
/// here removes or adopts one.
#[derive(Clone)]
pub struct LeftoverFiles {
    db: Db,
    clock: Arc<dyn Clock>,
}

/// One root's kept check.
struct KeptCheck {
    checked_at: i64,
    count: usize,
    files: Vec<String>,
}

impl LeftoverFiles {
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    /// Bring the kept checks up to date: look through each root never
    /// checked, or not for [`LEFTOVER_RECHECK_MS`], and drop from the
    /// others' lists each file that is gone from a folder still there. A
    /// root the look holds back (its folder, or a mount in it, cannot be
    /// listed or lists nothing) is treated as not due and looked through on
    /// a later call. A root no longer set is forgotten, unless no root is
    /// set: the settings may not have been readable.
    /// Returns how many leftovers the roots looked through hold; `None`,
    /// with nothing written, when `cancelled` turned true. Blocking.
    pub fn check(
        &self,
        registry: &RootRegistry,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<usize>, PublishError> {
        let roots = PublishCell::root_dirs(registry);
        let now = self.clock.now_ms();
        let kept = self.kept()?;
        let mounts = self.mounts()?;
        let due: Vec<Root> = roots
            .iter()
            .filter(|root| {
                kept.get(&root.id)
                    .is_none_or(|check| now - check.checked_at >= LEFTOVER_RECHECK_MS)
            })
            .cloned()
            .collect();
        let Some(found) = crate::publish::recovery::find_leftovers(
            &self.db,
            &due,
            &mounts,
            self.clock.now_system(),
            cancelled,
        )?
        else {
            return Ok(None);
        };
        let total = found.iter().map(|root| root.count).sum();
        let looked: BTreeSet<String> = found.iter().map(|root| root.root_id.clone()).collect();
        let mut writes: Vec<(String, i64, usize, Vec<String>)> = found
            .into_iter()
            .map(|root| (root.root_id, now, root.count, root.files))
            .collect();
        for root in roots.iter().filter(|root| !looked.contains(&root.id)) {
            let Some(check) = kept.get(&root.id) else {
                continue;
            };
            let files: Vec<String> = check
                .files
                .iter()
                .filter(|rel| !cleared(&root.dir.join(rel)))
                .cloned()
                .collect();
            let cleared = check.files.len() - files.len();
            if cleared > 0 {
                let count = check.count.saturating_sub(cleared);
                writes.push((root.id.clone(), check.checked_at, count, files));
            }
        }
        let set: BTreeSet<&str> = roots.iter().map(|root| root.id.as_str()).collect();
        let forget = !set.is_empty() && kept.keys().any(|id| !set.contains(id.as_str()));
        if writes.is_empty() && !forget {
            return Ok(Some(total));
        }
        let set = serde_json::to_string(&set)
            .map_err(|error| PublishError::Journal(error.to_string().into()))?;
        self.db
            .write_blocking(Lane::Background, "publish.leftover_keep", |tx| {
                for (root_id, checked_at, count, files) in &writes {
                    let files = serde_json::to_string(files)
                        .map_err(|error| PublishError::Journal(error.to_string().into()))?;
                    tx.prepare_cached(crate::publish::sql::LEFTOVER_KEEP.text())?
                        .execute(rusqlite::params![
                            root_id,
                            checked_at,
                            i64::try_from(*count).unwrap_or(i64::MAX),
                            files
                        ])?;
                }
                if forget {
                    tx.prepare_cached(crate::publish::sql::LEFTOVER_FORGET.text())?
                        .execute(rusqlite::params![set])?;
                }
                Ok::<_, PublishError>(())
            })?;
        Ok(Some(total))
    }

    /// The kept checks of the roots set now, with each root's folder as
    /// the settings name it. Blocking.
    pub fn report(&self, registry: &RootRegistry) -> Result<LeftoverReport, DbError> {
        let kept = self.kept()?;
        let mut report = LeftoverReport::default();
        for root in PublishCell::root_dirs(registry) {
            let Some(check) = kept.get(&root.id) else {
                continue;
            };
            report.count += check.count;
            report.files.extend(check.files.iter().map(|rel| Leftover {
                root_id: root.id.clone(),
                root_path: root.dir.to_string_lossy().into_owned(),
                rel_path: rel.clone(),
            }));
        }
        report.files.truncate(LEFTOVER_LIST_MAX);
        Ok(report)
    }

    /// The folders the scan found to be drives or shares of their own, as
    /// paths under their root, by root id.
    fn mounts(&self) -> Result<BTreeMap<String, BTreeSet<String>>, DbError> {
        self.db.read_blocking("publish.leftover_mounts", |conn| {
            let mut mounts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut statement = conn.prepare_cached(crate::publish::sql::SCAN_MOUNTS.text())?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let row = crate::publish::sql::ScanMount::read(row)?;
                mounts
                    .entry(row.root_id)
                    .or_default()
                    .insert(row.relative_path);
            }
            Ok::<_, DbError>(mounts)
        })
    }

    /// Every root's kept check, by root id.
    fn kept(&self) -> Result<BTreeMap<String, KeptCheck>, DbError> {
        self.db.read_blocking("publish.leftover_checks", |conn| {
            let mut checks = BTreeMap::new();
            let mut statement =
                conn.prepare_cached(crate::publish::sql::LEFTOVER_CHECKS.text())?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let row = crate::publish::sql::LeftoverCheck::read(row)?;
                let root_id = row.root_id;
                let mut checked_at = row.checked_at;
                let files = serde_json::from_str(&row.files_json).unwrap_or_else(|error| {
                    tracing::warn!(root = root_id, %error, "a kept leftover list does not read; it is checked again");
                    checked_at = 0;
                    Vec::new()
                });
                checks.insert(
                    root_id,
                    KeptCheck {
                        checked_at,
                        count: usize::try_from(row.file_count).unwrap_or(0),
                        files,
                    },
                );
            }
            Ok::<_, DbError>(checks)
        })
    }
}

/// Whether a listed leftover was cleared: the file is gone from a folder
/// that is still there. A folder that is gone too may be a library on a
/// disk not mounted now, so its files stay listed.
fn cleared(path: &std::path::Path) -> bool {
    let gone = |path: &std::path::Path| matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound);
    gone(path) && path.parent().is_some_and(|folder| folder.is_dir())
}

/// Whether the library-wide switch is off while folders are set. With no
/// folder nothing can be written anyway, and other answers say why.
pub(crate) fn switched_off(registry: &RootRegistry) -> bool {
    !registry.enabled() && !registry.roots().is_empty()
}

/// The saved roots that take no file changes now, as [`left_out`] decides
/// over the folders they resolve to. Blocking: it reads the disk.
pub(crate) fn left_out_now(registry: &RootRegistry) -> Vec<String> {
    left_out(&resolve_roots(registry))
}

impl PublishCell {
    /// An unopened cell over the application database, queueing a commit's
    /// follow-up work on `jobs`, with before-states kept in `blobs`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        db: Db,
        jobs: JobQueue,
        clock: Arc<dyn Clock>,
        blobs: BlobStore,
        watcher_sync: crate::scan::watcher::WatcherSync,
        dirty: crate::scan::watcher::DirtyScopes,
        wakeups: crate::scan::watcher::WorkWakeups,
        track_retargeter: Arc<dyn crate::corrections::continuation::TrackRetargeter>,
    ) -> Self {
        Self {
            db,
            clock,
            jobs,
            blobs,
            watcher_sync,
            dirty,
            wakeups,
            track_retargeter,
            cell: None,
            placement: RootPlacement::default(),
            applied_revs: None,
            waiting: BTreeSet::new(),
        }
    }

    /// The placement modes of whatever session this cell has open.
    pub(crate) fn placement(&self) -> RootPlacement {
        self.placement.clone()
    }

    /// Probe one root of the open session now. `None` for a root the
    /// session does not hold. The caller holds the cell, so no publish is
    /// placing files under the root meanwhile.
    pub(super) fn recheck_placement(
        &self,
        root_id: &str,
    ) -> Result<Option<PlacementCheck>, PublishError> {
        let Some(open) = self.cell.as_ref() else {
            return Ok(None);
        };
        if !open.session.library.iter().any(|root| root.id == root_id) {
            return Ok(None);
        }
        let probed = open.sandbox.recheck_placement(root_id)?;
        Ok(Some(PlacementCheck {
            mode: open.sandbox.placement_mode(root_id),
            answered: probed != PlacementMode::Unknown,
        }))
    }

    /// True while the journal holds an unsettled bundle (cleanup still
    /// pending, a deferred recovery, a compensation that did not finish).
    /// The cell lock keeps any publish out, so none of them is in flight.
    pub(crate) fn has_held(&self) -> Result<bool, PublishError> {
        if self.cell.is_none() {
            return Ok(false);
        }
        self.db
            .read_long("publish.held", &CancelFlag::never(), |conn| {
                Ok(conn
                    .prepare_cached(crate::publish::sql::ANY_ACTIVE.text())?
                    .query_row(
                        rusqlite::params![
                            JournalState::Cleaned,
                            JournalState::Compensated,
                            JournalState::NeedsAttention,
                        ],
                        |row| row.get(0),
                    )?)
            })
    }

    /// Reconcile again under the open sandbox: the maintenance tick's
    /// retry for held bundles. No-op while no usable root exists.
    pub(crate) fn retry_held(
        &mut self,
    ) -> Result<Vec<crate::publish::recovery::BundleRecovery>, PublishError> {
        let Some(open) = self.cell.as_ref() else {
            return Ok(Vec::new());
        };
        let results = crate::publish::recovery::reconcile_synced(
            &self.db,
            &open.sandbox,
            &self.jobs,
            &*self.clock,
            &self.watcher_sync,
            self.track_retargeter.as_ref(),
        )?;
        self.log_waiting(&results);
        self.notify_recovery_rescans(&results);
        Ok(results)
    }

    /// Mark roots dirty and wake the scan loop whenever recovery settled a
    /// bundle whose watcher digest was skipped, and wake loudness/sound when
    /// recovery committed any resumed bundle.
    fn notify_recovery_rescans(&self, results: &[crate::publish::recovery::BundleRecovery]) {
        let mut marked = false;
        let mut resumed_committed = false;
        for result in results {
            if result.action == crate::publish::recovery::RecoveryAction::ResumedCommitted {
                resumed_committed = true;
            }
            for root in &result.rescan_roots {
                self.dirty.mark(root);
                marked = true;
            }
        }
        if marked {
            self.wakeups.notify("scan");
        }
        if resumed_committed {
            self.wakeups.notify(crate::loudness::WAKEUP);
        }
    }

    /// Warn once for each bundle that starts waiting for its library
    /// folder, rather than on every pass while the folder stays away.
    fn log_waiting(&mut self, results: &[crate::publish::recovery::BundleRecovery]) {
        let waiting: BTreeSet<(String, String)> = results
            .iter()
            .filter_map(|result| {
                result
                    .waiting_root
                    .clone()
                    .map(|root| (result.bundle_id.clone(), root))
            })
            .collect();
        for (bundle_id, root) in waiting.difference(&self.waiting) {
            tracing::warn!(bundle_id, root, "publish bundle waits for its root");
        }
        self.waiting = waiting;
    }

    fn root_dirs(registry: &RootRegistry) -> Vec<Root> {
        registry
            .roots()
            .iter()
            .filter(|root| root.policy != EffectivePolicy::Excluded)
            .map(|root| Root::library(root.id.clone(), root.path.clone()))
            .collect()
    }

    fn remove_only_dirs(registry: &RootRegistry) -> Vec<Root> {
        registry
            .roots()
            .iter()
            .filter(|root| root.policy == EffectivePolicy::Excluded)
            .map(|root| Root::remove_only(root.id.clone(), root.path.clone()))
            .collect()
    }

    /// True when the cell already matches `session` (closed if `session` is
    /// empty, or open over an equal `SessionRoots`).
    pub(crate) fn matches_session(&self, session: &SessionRoots) -> bool {
        if session.is_empty() {
            self.cell.is_none()
        } else {
            self.cell.as_ref().map(|open| &open.session) == Some(session)
        }
    }

    pub(crate) fn applied_revs(&self) -> Option<(u64, i64)> {
        self.applied_revs
    }

    pub(crate) fn merge_applied_revs(&mut self, revs: (u64, i64)) {
        self.applied_revs = Some(match self.applied_revs {
            Some(applied) => (applied.0.max(revs.0), applied.1.max(revs.1)),
            None => revs,
        });
    }

    /// Reconcile and (re)open when `session` differs from the open one:
    /// the usable roots or the bins changed, by id or by folder. Returns
    /// the bundle recoveries from the reconcile, if any.
    pub(crate) fn refresh_to(
        &mut self,
        session: SessionRoots,
        space_roots: &RootDirs,
    ) -> Result<Vec<crate::publish::recovery::BundleRecovery>, PublishError> {
        if session.is_empty() {
            self.cell = None;
            self.placement.follow(None);
            return Ok(Vec::new());
        }
        if let Some(open) = self.cell.as_ref()
            && open.session == session
        {
            return Ok(Vec::new());
        }
        let mut roots = session.library.clone();
        roots.extend(session.remove_only.iter().cloned());
        roots.extend(session.bins.iter().flatten().cloned());
        let mut sandbox = Sandbox::new(roots)?;
        if let Err(cause) = session.bins {
            sandbox = sandbox.with_bins_unknown(cause);
        }
        // Recovery runs before the new session takes publishes. The
        // journal lives in the application database, so root order never
        // decides where it is.
        let recoveries = crate::publish::recovery::reconcile_synced(
            &self.db,
            &sandbox,
            &self.jobs,
            &*self.clock,
            &self.watcher_sync,
            self.track_retargeter.as_ref(),
        )?;
        self.log_waiting(&recoveries);
        self.notify_recovery_rescans(&recoveries);
        let publisher = Publisher::new_synced(
            sandbox.clone(),
            self.db.clone(),
            FsSpaceProbe::for_library(space_roots.clone(), self.blobs.dir().path().to_path_buf()),
            self.jobs.clone(),
            Arc::clone(&self.clock),
            self.blobs.clone(),
            self.watcher_sync.clone(),
            self.track_retargeter.clone(),
        );
        self.placement.follow(Some(sandbox.clone()));
        self.cell = Some(OpenPublish {
            sandbox,
            publisher,
            session,
        });
        Ok(recoveries)
    }

    pub(crate) fn open(&mut self) -> Result<&mut OpenPublish, PublishError> {
        self.cell
            .as_mut()
            .ok_or_else(|| PublishError::Journal("no usable library root is configured".into()))
    }

    pub(crate) fn open_ref(&self) -> Result<&OpenPublish, PublishError> {
        self.cell
            .as_ref()
            .ok_or_else(|| PublishError::Journal("no usable library root is configured".into()))
    }

    /// Library root ids a refresh would open under.
    pub(crate) fn pending_ids(registry: &RootRegistry) -> Vec<String> {
        Self::root_dirs(registry)
            .iter()
            .map(|root| root.id.clone())
            .collect()
    }

    /// True when refreshing to `session` would reopen (and reconcile):
    /// exactly the case where reconcile can write.
    pub(crate) fn needs_refresh(&self, session: &SessionRoots) -> bool {
        if session.is_empty() {
            return false;
        }
        self.cell.as_ref().map(|open| &open.session) != Some(session)
    }
}
