//! The publisher session and the service calls over it.
//!
//! One publish cell holds the open publisher; placement, removals, the
//! management stack and plugin files publish through it. Beside it sit
//! sealed previews and their apply, bundle undo and baseline restore:
//! `POST /library/manage/undo` (a plugin file's take-back) uses the undo,
//! and the tests drive single-file publishes through the rest.

use crate::identity::ReleaseIdentity;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::adapters::FsSpaceProbe;
use crate::management::models::JobMode;
use crate::publish::journal::{JournalState, JournalStore};
use crate::publish::paths::{ResolvedRoot, Root, left_out, resolve_roots};
use crate::publish::planner::{
    Capability, CollisionGate, DiskPreflight, FileFingerprint, GeneratedOutput, PlanBundle,
    PlanItem, PlanKind, STAGED_HEADROOM_BYTES, SealRecheck, SealedPreview,
};
use crate::publish::publisher::{PublishOutcome, Publisher, locate};
use crate::publish::recovery::{LEFTOVER_LIST_MAX, Leftover, LeftoverReport};
use crate::publish::snapshots::{BaselineStore, BlobStore, SnapshotStore, sha256_hex};
use crate::publish::tags_seam::{TagDocument, TagUpdates};
use crate::publish::{PlacementMode, PublishError, Sandbox};
use crate::scan::models::EffectivePolicy;
use crate::scan::roots::RootRegistry;
use crate::service::ServiceError;
use crate::tags::AudioFormat;
use crate::tags::TrackFile;
use crate::wiring::{ApplyPrepared, RootDirs};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{CancelFlag, Db, DbError, Lane};
use droppedneedle_kernel::jobs::queue::JobQueue;

/// Preview seals live until the next unix day.
const PREVIEW_TTL_DAYS: i64 = 1;

/// Profile/naming/settings revisions while those settings have no store.
/// All pinned at 1 so seal rechecks compare against constants.
const PINNED_REVISION: u64 = 1;

/// Override revision while overrides have no store.
const PINNED_OVERRIDE: u64 = 0;

/// Policy revision as the seal's u64: the registry fingerprint is
/// 16 hex chars by construction.
pub(crate) fn policy_revision_u64(registry: &RootRegistry) -> u64 {
    u64::from_str_radix(registry.fingerprint(), 16).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Publish cell: one publisher over the live sandbox, reopened on change.
// ---------------------------------------------------------------------------

/// One sealed preview awaiting apply.
pub struct PreviewEntry {
    sealed: SealedPreview,
    docs: BTreeMap<String, TagDocument>,
}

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
    db: Db,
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
    fn recheck_placement(&self, root_id: &str) -> Result<Option<PlacementCheck>, PublishError> {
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

/// A file a plugin added: where it is, and the bundle that added it.
#[derive(Debug, Clone)]
pub struct AddedPluginFile {
    pub path: PathBuf,
    pub bundle_id: String,
}

/// Why a plugin's file was not added.
#[derive(Debug)]
pub enum PluginFileRefusal {
    /// The library stayed busy until the deadline. Nothing was added.
    Busy,
    /// Whoever asked stopped waiting. Nothing was added.
    Cancelled,
    /// No library folder is set up.
    NoFolder,
    /// The first library folder takes no plugin files; the sentence says
    /// why.
    FolderUnusable(&'static str),
    /// Another file has the name.
    Taken,
    /// Another file's name differs from it only in letter case or Unicode
    /// form (the gate compares NFC with full case folding).
    Lookalike,
    /// The caller's admit read refused it before anything waited. A caller
    /// also names a refusal from its own record hook this way: that
    /// commit rolled back, so nothing was written.
    NotAdmitted,
    /// The write stopped partway; it finishes or is undone by itself.
    Pending,
    /// The publish refused or failed. Nothing was added.
    Publish(PublishError),
}

/// A read a plugin write runs before it waits for the publish lock, with
/// the time in unix milliseconds: `false` refuses the write at once.
pub type AdmitPluginFile<'a> = &'a dyn Fn(&rusqlite::Connection, i64) -> Result<bool, PublishError>;

/// How long a plugin write pauses between tries for a busy library.
const PLUGIN_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

impl crate::wiring::LibraryCore {
    /// Whether the library-wide switch is off, so nothing may be written
    /// to a library folder. Blocking: it reads the folders.
    pub fn switched_off(&self) -> bool {
        switched_off(&self.live_registry())
    }

    /// Add `bytes` as the new file `relative_path` under the first library
    /// folder for plugin `plugin`, as one publisher bundle with one add
    /// row. It waits for the publish lock and then the folder until
    /// `deadline`, never waiting on a folder while it holds the lock, and
    /// stops once `cancelled` is set; nothing is recorded until both are
    /// held and the write is still wanted, and the file is never placed
    /// past the deadline or once `cancelled` is set. `admit` runs first,
    /// on a read, so a write it refuses never waits for the lock;
    /// `on_record` runs in the transaction that records the change.
    /// Blocking.
    #[allow(clippy::too_many_arguments)]
    pub fn add_plugin_file(
        &self,
        plugin: &str,
        relative_path: &str,
        bytes: Vec<u8>,
        deadline: std::time::Instant,
        cancelled: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        admit: AdmitPluginFile<'_>,
        on_record: crate::publish::publisher::OnRecord<'_>,
    ) -> Result<AddedPluginFile, PluginFileRefusal> {
        use std::sync::atomic::Ordering;
        let now_ms = self.clock.now_ms();
        match self
            .held_bundles
            .db
            .read_blocking("publish.plugin_admit", |conn| admit(conn, now_ms))
        {
            Ok(true) => {}
            Ok(false) => return Err(PluginFileRefusal::NotAdmitted),
            // The record's own check still runs in its transaction.
            Err(error) => {
                tracing::warn!(%error, plugin, "a plugin write's first check could not read");
            }
        }
        let library = self
            .library
            .get()
            .map_err(|_| PluginFileRefusal::FolderUnusable("the library settings can't be read"))?;
        let first = library
            .library_roots
            .iter()
            .find(|root| !root.id.is_empty() && !root.path.trim().is_empty())
            .map(|root| root.id.clone())
            .ok_or(PluginFileRefusal::NoFolder)?;
        let mut bytes = Some(bytes);
        loop {
            if cancelled.load(Ordering::SeqCst) {
                return Err(PluginFileRefusal::Cancelled);
            }
            let terms = || crate::publish::publisher::AddTerms {
                deadline,
                cancelled: cancelled.clone(),
                on_record,
            };
            if let Some(done) =
                self.try_add_plugin_file(plugin, relative_path, &first, &mut bytes, terms)
            {
                return done;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(PluginFileRefusal::Busy);
            }
            std::thread::sleep(PLUGIN_RETRY_PAUSE.min(deadline - now));
        }
    }

    /// One try of [`Self::add_plugin_file`]: `None` while the lock is
    /// taken.
    fn try_add_plugin_file<'a>(
        &self,
        plugin: &str,
        relative_path: &str,
        first: &str,
        bytes: &mut Option<Vec<u8>>,
        terms: impl FnOnce() -> crate::publish::publisher::AddTerms<'a>,
    ) -> Option<Result<AddedPluginFile, PluginFileRefusal>> {
        use std::sync::atomic::Ordering;
        let _root_guard = self.root_activity.enter_publish([first.to_owned()]);
        // Fast contention pre-check before lock-free session preparation.
        match self.publish.try_write() {
            Ok(cell) => drop(cell),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => drop(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
        let terms = terms();
        loop {
            if terms.cancelled.load(Ordering::SeqCst) {
                return Some(Err(PluginFileRefusal::Cancelled));
            }
            let lib_rev = self.library.revision();
            let registry = self.refresh_registry();
            // The registry leaves out a root it cannot use; the plugin's file
            // never goes to the one after it instead.
            match registry.roots().first() {
                Some(root) if root.id == first => {
                    if root.policy == EffectivePolicy::Excluded {
                        return Some(Err(PluginFileRefusal::FolderUnusable(
                            "the first library folder is excluded from the library",
                        )));
                    }
                    if root.policy_for(&root.path.join(relative_path)) == EffectivePolicy::Excluded
                    {
                        return Some(Err(PluginFileRefusal::FolderUnusable(
                            "that path is excluded from the library by a path rule",
                        )));
                    }
                }
                _ => {
                    return Some(Err(PluginFileRefusal::FolderUnusable(
                        "the first library folder isn't usable; check it in the library settings",
                    )));
                }
            }
            if switched_off(&registry) {
                return Some(Err(PluginFileRefusal::FolderUnusable(
                    "the library is switched off; try again once it is on",
                )));
            }
            let prep = self.prepare_session(&registry);
            let mut cell = match self.publish.try_write() {
                Ok(cell) => cell,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return None,
            };
            if self.library.revision() != lib_rev || self.bins.management_revision() != prep.revs.1
            {
                drop(cell);
                if std::time::Instant::now() >= terms.deadline {
                    return Some(Err(PluginFileRefusal::Busy));
                }
                continue;
            }
            match self.apply_prepared_session(&mut cell, &prep) {
                Ok(ApplyPrepared::Matched | ApplyPrepared::Installed { .. }) => {}
                Ok(ApplyPrepared::Stale) => {
                    drop(cell);
                    if std::time::Instant::now() >= terms.deadline {
                        return Some(Err(PluginFileRefusal::Busy));
                    }
                    continue;
                }
                Err(error) => return Some(Err(PluginFileRefusal::Publish(error))),
            }
            if terms.cancelled.load(Ordering::SeqCst) {
                return Some(Err(PluginFileRefusal::Cancelled));
            }
            let bytes = bytes.take()?;
            return Some(self.publish_plugin_file(
                &mut cell,
                &registry,
                (plugin, relative_path, first),
                bytes,
                terms,
            ));
        }
    }

    /// Publish the plugin's file under the cell the caller holds. `file` is the plugin, the path and the root id.
    fn publish_plugin_file(
        &self,
        cell: &mut PublishCell,
        registry: &RootRegistry,
        (plugin, relative_path, first): (&str, &str, &str),
        bytes: Vec<u8>,
        terms: crate::publish::publisher::AddTerms<'_>,
    ) -> Result<AddedPluginFile, PluginFileRefusal> {
        use crate::publish::add::{Added, AddedFile, Origin};
        let unusable = PluginFileRefusal::FolderUnusable(
            "the library folder is reached through a link into another library folder",
        );
        let Ok(open) = cell.open() else {
            return Err(unusable);
        };
        if open.sandbox.root_dir(first).is_err() {
            return Err(unusable);
        }
        let path = open
            .sandbox
            .resolve(first, relative_path)
            .map_err(PluginFileRefusal::Publish)?;
        let policy_revision = policy_revision_u64(registry);
        let bundle = PlanBundle {
            id: self.ids.new_id(),
            items: Vec::new(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision,
            removal: None,
            put_back: None,
            added: Some(Added {
                origin: Origin::Plugin(plugin.to_owned()),
                file: AddedFile {
                    root_id: first.to_owned(),
                    relative_path: relative_path.to_owned(),
                    sha256: sha256_hex(&bytes),
                    size: bytes.len() as u64,
                },
                undoes: None,
            }),
            from_match: false,
            commit_as_undone: false,
        };
        let (sealed, live) = seal_pinned(
            bundle,
            &self.ids.new_id(),
            policy_revision,
            self.clock.today_day(),
        );
        let bundle_id = sealed.bundle.id.clone();
        let (deadline, cancelled) = (terms.deadline, terms.cancelled.clone());
        let Err(error) = open
            .publisher
            .publish_add_within(&sealed, &live, bytes, terms)
        else {
            self.rescan(first);
            return Ok(AddedPluginFile { path, bundle_id });
        };
        let committed = self
            .held_bundles
            .committed(&bundle_id)
            .unwrap_or_else(|read| {
                tracing::warn!(%read, bundle_id, "could not tell whether a failed plugin write committed");
                false
            });
        if committed {
            tracing::warn!(%error, bundle_id, "plugin write committed; recovery finishes the rest");
            self.rescan(first);
            return Ok(AddedPluginFile { path, bundle_id });
        }
        let unsettled = self.held_bundles.unsettled(&bundle_id).unwrap_or(true);
        let out_of_time = matches!(error, PublishError::TimedOut(_));
        Err(if unsettled {
            tracing::warn!(%error, bundle_id, "plugin write stopped partway; recovery settles it");
            PluginFileRefusal::Pending
        } else if out_of_time && cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            PluginFileRefusal::Cancelled
        } else if out_of_time && std::time::Instant::now() >= deadline {
            PluginFileRefusal::Busy
        } else if matches!(error, PublishError::Collision(_)) {
            // The name itself is free when the other file is a lookalike.
            if path.symlink_metadata().is_ok() {
                PluginFileRefusal::Taken
            } else if path.parent().is_some_and(std::path::Path::is_dir) {
                PluginFileRefusal::Lookalike
            } else {
                PluginFileRefusal::Publish(error)
            }
        } else {
            PluginFileRefusal::Publish(error)
        })
    }

    /// Have the scan walk library folder `root_id` again soon, so a file
    /// added or taken away there shows in the library.
    fn rescan(&self, root_id: &str) {
        self.dirty.mark(root_id);
        self.wakeups.notify("scan");
    }
}

/// True when a committed publish bundle may have changed album art, lyrics
/// marks, file paths (which can leave folder art or sidecar lyrics stale),
/// or track presence/audio, so the album sweep / loudness / scan loops should
/// wake. Same-path text-only tag edits refresh `local_tracks` inline and carry
/// forward cached analyses, so they need no sweep wakeup when cleanup
/// completed cleanly.
pub(crate) fn bundle_needs_sweep(bundle: &PlanBundle, outcome: &PublishOutcome) -> bool {
    if *outcome == PublishOutcome::CleanupPending
        || bundle.removal.is_some()
        || bundle.put_back.is_some()
        || bundle.added.is_some()
    {
        return true;
    }
    bundle.items.iter().any(|item| {
        item.adopt.is_some()
            || item.replaces.is_some()
            || item.source_root != item.dest_root
            || item.source_rel != item.dest_rel
            || !item.outputs.is_empty()
            || !item.removals.is_empty()
            || !item.sidecars.is_empty()
            || item.managed_updates.iter().any(|update| {
                matches!(
                    update,
                    crate::publish::tags_seam::TagUpdate::Pictures(_)
                        | crate::publish::tags_seam::TagUpdate::Field {
                            field: crate::tags::TagField::Lyrics,
                            ..
                        }
                        | crate::publish::tags_seam::TagUpdate::Spelling {
                            field: crate::tags::TagField::Lyrics,
                            ..
                        }
                )
            })
    })
}

/// True when a committed publish bundle still needs a follow-up scan: cleanup
/// stayed pending, a file was added, or any non-adopted audio row was left
/// unsynced (so `commit_bundle` did not advance `stat_revision` and
/// `sync_watcher_after_cleanup` skipped `WatcherSync`). Fails closed on
/// unreadable operation or journal state.
pub(crate) fn bundle_needs_rescan(db: &Db, bundle: &PlanBundle, outcome: &PublishOutcome) -> bool {
    if *outcome == PublishOutcome::CleanupPending || bundle.added.is_some() {
        return true;
    }
    if !bundle.items.iter().any(|item| item.adopt.is_none()) {
        return false;
    }
    match db.read_blocking("publish.bundle_needs_rescan", |conn| {
        let rows = JournalStore::new(conn).bundle(&bundle.id)?;
        Ok::<_, PublishError>(crate::publish::planner::recorded_bundle_has_unsynced_audio(
            conn, &bundle.id, &rows,
        ))
    }) {
        Ok(unsynced) => unsynced,
        Err(error) => {
            tracing::warn!(
                bundle_id = bundle.id,
                %error,
                "recorded publish state unreadable; scheduling scan"
            );
            true
        }
    }
}

/// A bundle sealed with the pinned revisions, for a publish no person
/// previewed, with the recheck that matches it.
fn seal_pinned(
    bundle: PlanBundle,
    token: &str,
    policy_revision: u64,
    today_day: i64,
) -> (SealedPreview, SealRecheck) {
    let token_hash = sha256_hex(token.as_bytes());
    let sealed = SealedPreview::seal(
        bundle,
        token_hash.clone(),
        PINNED_REVISION,
        today_day + PREVIEW_TTL_DAYS,
    );
    let live = SealRecheck {
        fingerprints: BTreeMap::new(),
        identities: BTreeMap::new(),
        overrides: BTreeMap::new(),
        profile_revision: PINNED_REVISION,
        naming_revision: PINNED_REVISION,
        policy_revision,
        settings_revision: PINNED_REVISION,
        today_day,
        token_hash,
    };
    (sealed, live)
}

/// How a removal takes the publish lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemovalEntry {
    /// A person is waiting: a lock another write holds answers busy at
    /// once.
    Now,
    /// Background work: it waits its turn, as other background publishes
    /// do, so busy never fails it.
    Wait,
}

/// What a removal took out of the library.
#[derive(Debug, Clone, Default)]
pub(crate) struct RemovalDone {
    pub track_ids: Vec<String>,
    /// Each file as (where it was, where it is now): its bin entry, or its
    /// hidden name while its move into the bin waits.
    pub recycled: Vec<(PathBuf, PathBuf)>,
    /// The removal's id, when it wrote an undo record Put back names.
    pub removal_id: Option<String>,
}

/// Revisions a publish is sealed with: the job's pins, which the live
/// side must repeat for the seal to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SealPins {
    pub profile: u64,
    pub naming: u64,
    pub settings: u64,
}

impl SealPins {
    /// The per-file preview flow, which has no stored settings to pin.
    fn constant() -> Self {
        Self {
            profile: PINNED_REVISION,
            naming: PINNED_REVISION,
            settings: PINNED_REVISION,
        }
    }
}

/// Why undo leaves one file of a bundle alone.
#[derive(Debug, Clone)]
pub(crate) enum UndoSkip {
    Plan(crate::publish::undo::UndoBlock),
    /// The file is no longer in the library, unreadable, or unmatched.
    Gone,
    /// The saved copy of its earlier tags is missing or damaged.
    CopyMissing,
}

/// One file undo would restore, with its tags as they are now.
#[derive(Debug, Clone)]
pub(crate) struct UndoFile {
    pub plan: PlanItem,
    /// The file's tags now, by stored name.
    pub current: BTreeMap<String, Vec<String>>,
    /// Sidecars that changed or whose old path is taken: they stay put.
    pub sidecars_left: Vec<String>,
}

/// A generated output owned by a blocked track that cannot be undone or restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputLeft {
    pub track_id: String,
    pub dest_rel: String,
}

/// What undoing one bundle would do.
#[derive(Debug, Clone, Default)]
pub(crate) struct UndoFiles {
    pub eligible: Vec<UndoFile>,
    pub blocked: Vec<(String, UndoSkip)>,
    /// Generated outputs owned by blocked tracks that cannot be undone or restored.
    pub outputs_left: Vec<OutputLeft>,
}

/// Why a baseline restore leaves one file alone.
#[derive(Debug, Clone)]
pub(crate) enum BaselineSkip {
    Plan(crate::publish::undo::BaselineBlock),
    /// The file is no longer in the library, unreadable, or unmatched.
    Gone,
    /// The saved copy of its original tags is missing or damaged.
    CopyMissing,
}

/// What restoring files to their originals would do.
#[derive(Debug, Clone, Default)]
pub(crate) struct BaselineFiles {
    pub eligible: Vec<UndoFile>,
    pub blocked: Vec<(String, BaselineSkip)>,
}

/// One file inside a sealed preview request.
pub struct PreviewItemInput {
    /// Source root id.
    pub root_id: String,
    /// Source path relative to the root.
    pub rel_path: String,
    /// Destination rel path (organize only).
    pub dest_rel: Option<String>,
    /// Managed-field updates, as the request names them.
    pub managed_updates: BTreeMap<String, Vec<String>>,
}

/// One planned file inside a sealed preview.
pub struct PreviewFile {
    /// Stable local track id.
    pub track_id: String,
    /// Source `root/rel`.
    pub source: String,
    /// Destination `root/rel`.
    pub dest: String,
    /// Write in place or move.
    pub kind: PlanKind,
}

/// Sealed preview awaiting apply.
pub struct PreviewSealed {
    /// Single-use confirmation token.
    pub token: String,
    /// Expiry day (unix day, exclusive).
    pub expires_day: i64,
    /// Bundle id the apply will publish under.
    pub bundle_id: String,
    /// Planned files.
    pub files: Vec<PreviewFile>,
}

/// One applied file.
pub struct AppliedFile {
    /// Stable local track id.
    pub track_id: String,
    /// Adopted root id.
    pub root_id: String,
    /// Adopted path relative to the root.
    pub rel_path: String,
}

/// Published bundle answer.
pub struct AppliedBundle {
    /// Published bundle id.
    pub bundle_id: String,
    /// Whether cleanup finished.
    pub outcome: PublishOutcome,
    /// Applied files.
    pub files: Vec<AppliedFile>,
}

/// Map a publisher failure onto HTTP. Collisions, stale state, and
/// capability blocks are 409s (valid input against the wrong
/// state); unsafe paths are 400s; store and I/O faults are 5xx.
pub fn publish_error(error: PublishError) -> ServiceError {
    match error {
        PublishError::Collision(detail)
        | PublishError::Validation(detail)
        | PublishError::JoinChanged(detail)
        | PublishError::Snapshot(detail)
        | PublishError::Journal(detail)
        | PublishError::Catalog(detail)
        | PublishError::Capability(detail)
        | PublishError::TagRefused(detail)
        | PublishError::NoSafePlacement(detail)
        | PublishError::NotLinkable(detail)
        | PublishError::Cleanup(detail) => ServiceError::Conflict {
            message: detail.message,
        },
        PublishError::VerifyMismatch(detail) => {
            tracing::warn!(%detail, "publish blocked by tag write verification mismatch");
            ServiceError::Conflict {
                message: "The file was left untouched because post-write verification detected an unexpected change outside the planned tags.".to_owned(),
            }
        }
        PublishError::Space {
            root_id,
            needed,
            free,
        } => {
            tracing::warn!(%root_id, needed, free, "publish blocked by insufficient disk space");
            ServiceError::Conflict {
                message: "There is not enough free disk space in the library folder to finish this change.".to_owned(),
            }
        }
        PublishError::UnsafePath(detail) | PublishError::Archive(detail) => {
            ServiceError::InvalidInput {
                message: detail.message,
            }
        }
        PublishError::FolderMissing => ServiceError::Conflict {
            message: "The library folder isn't there. Check that its drive or share is mounted."
                .to_owned(),
        },
        PublishError::Interrupted(cause) => ServiceError::Busy { cause },
        PublishError::BinsUnknown(cause) => ServiceError::Conflict {
            message: crate::removal::bins_unknown(cause, crate::removal::BinUse::Change)
                .message
                .to_owned(),
        },
        PublishError::Store(message) | PublishError::TimedOut(message) => {
            ServiceError::internal(&message)
        }
        PublishError::Io(detail) => ServiceError::internal(&detail.message),
        PublishError::InjectedCrash(point) => ServiceError::internal(&point),
    }
}

/// Managed writes: sealed previews and their apply, undo, baseline
/// restore, removals and put-backs, and the publish session they all run
/// under, plus its upkeep (snapshot purge, recycle-bin expiry, startup
/// recovery).
#[derive(Clone)]
pub struct Publishing {
    pub(crate) db: Db,
    /// The publish cell, the roots and the recycle bins.
    pub core: crate::wiring::LibraryCore,
    pub(crate) identify_store: Arc<crate::identify::sqlite::SqliteIdentifyStore>,
    pub(crate) scan_store: Arc<crate::scan::sqlite_store::SqliteScanStore>,
    pub(crate) settings: crate::settings::LibrarySettings,
    /// Sealed previews awaiting apply, keyed by token hash.
    pub(crate) previews: Arc<std::sync::Mutex<HashMap<String, PreviewEntry>>>,
    /// What recycle-bin expiry remembers between passes.
    pub(crate) expiry: Arc<crate::publish::expiry::ExpiryMemory>,
    /// The jobs table: a removed album's clean-up is queued here in the
    /// removal's own commit, and emptying the recycle bin is a job.
    pub(crate) jobs: JobQueue,
}

impl Publishing {
    /// Reconcile the publish journal at startup: resume or compensate
    /// every unsettled bundle, never half-apply, and sweep what an
    /// interrupted import left once nothing waits on it. Answers each
    /// bundle's recovery. Never fails: a journal that cannot be
    /// reconciled is logged and managed writes stay closed until it
    /// clears.
    pub(crate) async fn recover(&self) -> Vec<(String, String)> {
        // Recovery waits on the database and holds the cell's mutex, so it
        // runs off the async runtime.
        let core = self.core.clone();
        let recovered = tokio::task::spawn_blocking(move || {
            let (cell, registry, recoveries) = match core.write_open_live_publish() {
                Ok(opened) => (opened.guard, opened.registry, opened.recoveries),
                Err(error) => {
                    tracing::error!(%error, "publish recovery did not run; managed writes stay closed");
                    let registry = core.live_registry();
                    let cell = core
                        .publish
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    (cell, registry, Vec::new())
                }
            };
            // Copies an interrupted download import left in the hidden
            // import folders, once no bundle still waits on them.
            let roots: Vec<PathBuf> = registry
                .roots()
                .iter()
                .map(|root| root.path.clone())
                .collect();
            let held = cell.has_held().unwrap_or_else(|error| {
                tracing::warn!(%error, "publish journal unreadable; import leftovers kept");
                true
            });
            let settled = cell.cell.is_some() && !held;
            crate::publish::import_staging::sweep_import_leftovers(&roots, settled);
            recoveries
        })
        .await;
        recovered
            .unwrap_or_else(|error| {
                tracing::error!(%error, "publish recovery panicked; managed writes stay closed");
                Vec::new()
            })
            .into_iter()
            .map(|recovery| (recovery.bundle_id, format!("{:?}", recovery.action)))
            .collect()
    }

    /// One page of the files plugin `plugin` added, newest first. Blocking.
    pub fn plugin_files(
        &self,
        plugin: &str,
        before: Option<(i64, String)>,
        limit: u32,
    ) -> Result<Vec<crate::publish::add::PluginFile>, ServiceError> {
        self.db
            .read_blocking("publish.plugin_files", |conn| {
                crate::publish::add::plugin_files(
                    conn,
                    plugin,
                    before.as_ref().map(|(at, id)| (*at, id.as_str())),
                    limit,
                )
            })
            .map_err(publish_error)
    }

    /// Drop expired preview seals.
    pub(crate) fn sweep_previews(&self) {
        let today = self.core.clock.today_day();
        let mut previews = self
            .previews
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        previews.retain(|_, entry| entry.sealed.expires_day > today);
    }

    /// Album id for one track through the scan-fed join.
    fn track_album(&self, track_id: &str) -> Result<String, ServiceError> {
        self.scan_store
            .album_for_track(track_id)
            .map_err(crate::scans::store_error)?
            .ok_or_else(|| ServiceError::Conflict {
                message: format!("Track {track_id} is not in the catalog"),
            })
    }

    /// File management waits for an album whose match is a best guess
    /// (or matches nothing) until someone confirms it, unless the edition
    /// preferences let it manage unconfirmed matches.
    fn unconfirmed_gate(&self, album_id: &str) -> Result<(), ServiceError> {
        let allowed = self.settings.editions.manage_unconfirmed();
        let reason = self
            .db
            .read_blocking("management.match_gate", |conn| {
                Ok::<_, DbError>(crate::management::planner::match_gate(
                    conn, album_id, allowed,
                )?)
            })
            .map_err(|error| {
                tracing::error!(%error, album = album_id, "match state unreadable; management refused");
                gate_error(error)
            })?;
        match reason {
            Some(reason) => Err(ServiceError::Conflict {
                message: format!("{}: {} {}", reason.code, reason.message, reason.action),
            }),
            None => Ok(()),
        }
    }

    /// An album whose chosen edition is still being placed has files that
    /// are about to move, so no preview of them is made until that is done.
    fn remap_gate(&self, album_id: &str) -> Result<(), ServiceError> {
        let reason = self
            .db
            .read_blocking("management.remap_gate", |conn| {
                Ok::<_, DbError>(crate::management::planner::remap_gate(conn, album_id)?)
            })
            .map_err(|error| {
                tracing::error!(%error, album = album_id, "edition remap state unreadable; management refused");
                gate_error(error)
            })?;
        match reason {
            Some(reason) => Err(ServiceError::Conflict {
                message: format!("{} {}", reason.message, reason.action),
            }),
            None => Ok(()),
        }
    }

    /// Accepted exact identity for one track (management needs an
    /// accepted exact MusicBrainz release plus a full track mapping).
    fn resolve_identity(
        &self,
        album_id: &str,
        track_id: &str,
    ) -> Result<ReleaseIdentity, ServiceError> {
        let missing = |message: String| ServiceError::Conflict { message };
        let album = self
            .identify_store
            .album_identity(album_id)?
            .ok_or_else(|| {
                missing(format!(
                    "Album {album_id} has no accepted identity; identify it first"
                ))
            })?;
        if album.release_mbid.is_none()
            && let Some(release_group_mbid) = album.release_group_mbid.clone()
        {
            // A custom edition: the identity Library Management planned with.
            let custom = self
                .db
                .read_blocking("management.custom_edition", |conn| {
                    Ok::<_, DbError>(crate::management::custom::active(conn, album_id)?)
                })
                .map_err(gate_error)?
                .ok_or_else(|| {
                    missing(format!(
                        "Album {album_id} has no accepted exact release; approve an exact edition"
                    ))
                })?;
            let track = self.identify_store.track_identity(track_id)?;
            return Ok(ReleaseIdentity {
                release_mbid: custom.id,
                release_group_mbid,
                recording_mbid: track
                    .as_ref()
                    .and_then(|track| track.recording_mbid.clone())
                    .unwrap_or_default(),
                release_track_mbid: String::new(),
                album_identity_revision: album.row_revision,
                mapping_revision: track.map_or(0, |track| track.row_revision),
            });
        }
        let release_mbid = album.release_mbid.clone().ok_or_else(|| {
            missing(format!(
                "Album {album_id} has no accepted exact release; approve an exact edition"
            ))
        })?;
        let release_group_mbid = album
            .release_group_mbid
            .clone()
            .ok_or_else(|| missing(format!("Album {album_id} has no accepted release group")))?;
        let track = self
            .identify_store
            .track_identity(track_id)?
            .ok_or_else(|| missing(format!("Track {track_id} has no accepted mapping")))?;
        let recording_mbid = track
            .recording_mbid
            .clone()
            .ok_or_else(|| missing(format!("Track {track_id} has an incomplete mapping")))?;
        let release_track_mbid = track
            .release_track_mbid
            .clone()
            .ok_or_else(|| missing(format!("Track {track_id} has an incomplete mapping")))?;
        Ok(ReleaseIdentity {
            release_mbid,
            release_group_mbid,
            recording_mbid,
            release_track_mbid,
            album_identity_revision: album.row_revision,
            mapping_revision: track.row_revision,
        })
    }

    /// Scan-assigned track id for one catalog file.
    fn scan_track(&self, root_id: &str, rel_path: &str) -> Result<String, ServiceError> {
        self.scan_store
            .track_at(root_id, rel_path)
            .map_err(crate::scans::store_error)?
            .ok_or_else(|| ServiceError::Conflict {
                message: format!("{root_id}/{rel_path} is not indexed; scan the root first"),
            })
    }

    /// Synthetic `local:<album_id>` identity for one track using live album
    /// and track identity revisions.
    fn resolve_local_identity(
        &self,
        album_id: &str,
        track_id: &str,
    ) -> Result<ReleaseIdentity, ServiceError> {
        let album = self.identify_store.album_identity(album_id)?;
        let track = self.identify_store.track_identity(track_id)?;
        Ok(ReleaseIdentity {
            release_mbid: format!("{}{album_id}", crate::management::custom::LOCAL_PREFIX),
            release_group_mbid: String::new(),
            recording_mbid: String::new(),
            release_track_mbid: String::new(),
            album_identity_revision: album.map_or(0, |album| album.row_revision),
            mapping_revision: track.map_or(0, |track| track.row_revision),
        })
    }

    /// Accepted identity for one track, or the synthetic `local:<album_id>`
    /// identity when the album has no accepted MusicBrainz identity or track
    /// mapping.
    fn resolve_identity_or_local(
        &self,
        album_id: &str,
        track_id: &str,
    ) -> Result<ReleaseIdentity, ServiceError> {
        match self.resolve_identity(album_id, track_id) {
            Ok(identity) => Ok(identity),
            Err(ServiceError::Conflict { .. }) => self.resolve_local_identity(album_id, track_id),
            Err(error) => Err(error),
        }
    }

    /// The accepted identity a track's album holds now, or `local:<album_id>`
    /// when the track is still indexed on an unmatched album, or `None` when
    /// the track has left the catalog. A store that could not be read is an
    /// error, never "gone".
    fn live_identity(&self, track_id: &str) -> Result<Option<ReleaseIdentity>, ServiceError> {
        self.live_identity_for(track_id, false)
    }

    /// Live identity for one track, forcing the synthetic `local:<album_id>`
    /// form when `local` is true so `UseLocalTags` undo matches the identity
    /// recorded at apply time even when the album has an accepted MusicBrainz
    /// match.
    fn live_identity_for(
        &self,
        track_id: &str,
        local: bool,
    ) -> Result<Option<ReleaseIdentity>, ServiceError> {
        let gone = |error: &ServiceError| {
            matches!(
                error,
                ServiceError::NotFound
                    | ServiceError::Conflict { .. }
                    | ServiceError::InvalidInput { .. }
            )
        };
        let album_id = match self.track_album(track_id) {
            Ok(album_id) => album_id,
            Err(error) if gone(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let resolved = if local {
            self.resolve_local_identity(&album_id, track_id)
        } else {
            self.resolve_identity_or_local(&album_id, track_id)
        };
        match resolved {
            Ok(identity) => Ok(Some(identity)),
            Err(error) if gone(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Live fingerprint for one sandbox file. Unreadable files are
    /// 409s: valid input against a moved file.
    fn live_fingerprint(
        sandbox: &Sandbox,
        root_id: &str,
        rel_path: &str,
    ) -> Result<FileFingerprint, ServiceError> {
        let path = sandbox
            .resolve_no_symlink(root_id, rel_path)
            .map_err(publish_error)?;
        let hashed =
            crate::publish::paths::hash_regular_file(&path).map_err(|error| match error {
                PublishError::Validation(detail) => ServiceError::Conflict {
                    message: detail.message,
                },
                other => publish_error(other),
            })?;
        Ok(FileFingerprint {
            size: hashed.size,
            sha256: hashed.sha256,
            stat: Some(hashed.stat),
        })
    }

    /// Current semantic tag document for one sandbox file.
    fn live_doc(
        sandbox: &Sandbox,
        root_id: &str,
        rel_path: &str,
    ) -> Result<TagDocument, ServiceError> {
        let path = sandbox
            .resolve_no_symlink(root_id, rel_path)
            .map_err(publish_error)?;
        let root = sandbox.root_dir(root_id).map_err(publish_error)?;
        crate::publish::staging::document_from_file(TrackFile::new(root, &path))
            .map_err(publish_error)
    }

    /// The before-state document for a write: the file's fields plus an
    /// empty entry per field the write adds, so undo removes those.
    fn live_doc_for_write(
        sandbox: &Sandbox,
        root_id: &str,
        rel_path: &str,
        managed_updates: &TagUpdates,
    ) -> Result<TagDocument, ServiceError> {
        let path = sandbox
            .resolve_no_symlink(root_id, rel_path)
            .map_err(publish_error)?;
        let root = sandbox.root_dir(root_id).map_err(publish_error)?;
        crate::publish::staging::document_for_write(
            TrackFile::new(root, &path),
            managed_updates,
            false,
        )
        .map_err(publish_error)
    }

    /// The tags a retag writes: the identified release's full tag set
    /// (when its document is on file and the format is writable), with
    /// the caller's explicit updates on top. A document that cannot be
    /// read fails the plan rather than writing fewer tags.
    fn with_release_tags(
        &self,
        identity: &ReleaseIdentity,
        rel_path: &str,
        explicit: &TagUpdates,
    ) -> Result<TagUpdates, ServiceError> {
        let writable = crate::tags::format_for_path(PathBuf::from(rel_path).as_path())
            .is_ok_and(crate::tags::save::writable);
        if !writable {
            return Ok(explicit.clone());
        }
        let Some(release) = self.identify_store.release(&identity.release_mbid, None)? else {
            tracing::info!(
                release = identity.release_mbid,
                "no stored release document; retag writes only the requested fields"
            );
            return Ok(explicit.clone());
        };
        let Some(track) = release
            .tracks
            .iter()
            .find(|track| track.id.eq_ignore_ascii_case(&identity.release_track_mbid))
        else {
            tracing::info!(
                release = identity.release_mbid,
                track = identity.release_track_mbid,
                "release document lacks the mapped track; retag writes only the requested fields"
            );
            return Ok(explicit.clone());
        };
        let mut tags = crate::tags::picard::release_tags(&release, track);
        // A value the writer would refuse is dropped here, at preview,
        // rather than failing the publish.
        tags.retain(|name, values| {
            crate::tags::TagField::from_name(name).is_some_and(|field| {
                crate::tags::save::accepts(&crate::tags::TagEdit::new(field, values.clone()))
            })
        });
        let mut tags = TagUpdates::from_fields(tags).map_err(publish_error)?;
        tags.extend(explicit.clone());
        Ok(tags)
    }

    /// Lowercase container format for one rel path.
    fn live_format(rel_path: &str) -> Result<AudioFormat, ServiceError> {
        crate::tags::format_for_path(PathBuf::from(rel_path).as_path()).map_err(|_| {
            ServiceError::InvalidInput {
                message: format!("Unsupported audio format for {rel_path}"),
            }
        })
    }

    /// Build and seal a management preview: retag writes in place,
    /// organize moves within the root. The preview dry-runs every
    /// apply gate (capability, collision, disk) so apply only fails
    /// on state that moved underneath. Blocking file and database
    /// work: handlers run this off the async runtime.
    pub fn plan_preview(
        &self,
        kind: PlanKind,
        album_id: &str,
        items: Vec<PreviewItemInput>,
    ) -> Result<PreviewSealed, ServiceError> {
        if items.is_empty() {
            return Err(ServiceError::InvalidInput {
                message: "Preview needs at least one file".to_owned(),
            });
        }
        if items.len() > crate::publish::MAX_PLAN_SUBJECTS {
            return Err(ServiceError::InvalidInput {
                message: "Preview exceeds the per-bundle file limit".to_owned(),
            });
        }
        let registry = self.core.live_registry();
        let sandbox = {
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(publish_error)?;
            cell.open_ref().map_err(publish_error)?.sandbox.clone()
        };
        // Accepted album identity first: without an exact release the
        // whole bundle blocks before any file is touched.
        let album = self
            .identify_store
            .album_identity(album_id)?
            .ok_or_else(|| ServiceError::Conflict {
                message: format!("Album {album_id} has no accepted identity; identify it first"),
            })?;
        if album.release_mbid.is_none() {
            return Err(ServiceError::Conflict {
                message: format!(
                    "Album {album_id} has no accepted exact release; approve an exact edition"
                ),
            });
        }
        self.unconfirmed_gate(album_id)?;
        self.remap_gate(album_id)?;
        let mut plan_items = Vec::with_capacity(items.len());
        let mut docs = BTreeMap::new();
        let mut files = Vec::with_capacity(items.len());
        for item in &items {
            if item.root_id.is_empty() || item.rel_path.is_empty() {
                return Err(ServiceError::InvalidInput {
                    message: "Preview items need a root and a relative path".to_owned(),
                });
            }
            let requested = crate::publish::staging::from_request(&item.managed_updates)
                .map_err(publish_error)?;
            let track_id = self.scan_track(&item.root_id, &item.rel_path)?;
            if self.track_album(&track_id)? != album_id {
                return Err(ServiceError::Conflict {
                    message: format!(
                        "{}/{} is not part of album {album_id}",
                        item.root_id, item.rel_path
                    ),
                });
            }
            let fingerprint = Self::live_fingerprint(&sandbox, &item.root_id, &item.rel_path)?;
            let format = Self::live_format(&item.rel_path)?;
            let identity = self.resolve_identity(album_id, &track_id)?;
            // A retag writes the release's full tag set; explicit
            // updates win over it. Organize moves keep their tags.
            let managed_updates = match kind {
                PlanKind::SamePath => {
                    self.with_release_tags(&identity, &item.rel_path, &requested)?
                }
                PlanKind::Move => requested,
            };
            let (dest_root, dest_rel, item_kind) = match kind {
                PlanKind::SamePath => (
                    item.root_id.clone(),
                    item.rel_path.clone(),
                    PlanKind::SamePath,
                ),
                PlanKind::Move => {
                    let Some(dest_rel) = item.dest_rel.clone() else {
                        return Err(ServiceError::InvalidInput {
                            message: "Organize items need a destination path".to_owned(),
                        });
                    };
                    if dest_rel.is_empty() {
                        return Err(ServiceError::InvalidInput {
                            message: "Organize items need a destination path".to_owned(),
                        });
                    }
                    (item.root_id.clone(), dest_rel, PlanKind::Move)
                }
            };
            let mut capabilities = Vec::new();
            if !managed_updates.is_empty() {
                capabilities.push(Capability::Metadata);
            }
            if item_kind == PlanKind::Move {
                capabilities.push(Capability::SameRootMove);
            }
            let source = sandbox
                .resolve_no_symlink(&item.root_id, &item.rel_path)
                .map_err(publish_error)?;
            let size = std::fs::metadata(&source)
                .map(|meta| meta.len())
                .unwrap_or(fingerprint.size);
            plan_items.push(PlanItem {
                track_id: track_id.clone(),
                source_root: item.root_id.clone(),
                source_rel: item.rel_path.clone(),
                dest_root: dest_root.clone(),
                dest_rel: dest_rel.clone(),
                kind: item_kind,
                fingerprint,
                identity,
                override_revision: PINNED_OVERRIDE,
                capabilities,
                format,
                managed_updates: managed_updates.clone(),
                sidecars: Vec::new(),
                staged_bytes_estimate: size + STAGED_HEADROOM_BYTES,
                adopt: None,
                replaces: None,
                outputs: Vec::new(),
                removals: Vec::new(),
                sealed: None,
                source_stat_revision: None,
                normalize_tags: false,
                raw_header_restore: None,
            });
            let doc = Self::live_doc_for_write(
                &sandbox,
                &item.root_id,
                &item.rel_path,
                &managed_updates,
            )?;
            docs.insert(track_id.clone(), doc);
            files.push(PreviewFile {
                track_id,
                source: format!("{}/{}", item.root_id, item.rel_path),
                dest: format!("{dest_root}/{dest_rel}"),
                kind: item_kind,
            });
        }
        let mut bundle = PlanBundle {
            id: self.core.ids.new_id(),
            items: plan_items,
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision: policy_revision_u64(&registry),
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone: false,
        };
        // The tracks' rows as previewed: Apply is refused if they move.
        crate::publish::planner::seal_rows(&self.db, &mut bundle).map_err(publish_error)?;
        CollisionGate::check_bundle(&sandbox, &bundle).map_err(publish_error)?;
        DiskPreflight::check(
            &bundle,
            &FsSpaceProbe::for_library(
                self.core.root_dirs.clone(),
                self.core.blobs.dir().path().to_path_buf(),
            ),
        )
        .map_err(publish_error)?;
        let token = self.core.ids.new_id();
        let token_hash = sha256_hex(token.as_bytes());
        let expires_day = self.core.clock.today_day() + PREVIEW_TTL_DAYS;
        let sealed = SealedPreview::seal(
            bundle.clone(),
            token_hash.clone(),
            PINNED_REVISION,
            expires_day,
        );
        {
            let mut previews = self
                .previews
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            previews.insert(token_hash, PreviewEntry { sealed, docs });
        }
        Ok(PreviewSealed {
            token,
            expires_day,
            bundle_id: bundle.id,
            files,
        })
    }

    /// Apply a sealed preview exactly once, under the publish lock.
    /// `applied_by` is recorded so that account may undo
    /// it. Blocking: handlers run this off the async runtime.
    pub fn apply_preview(
        &self,
        token: &str,
        applied_by: Option<&str>,
    ) -> Result<AppliedBundle, ServiceError> {
        let retention = self.undo_retention_days().map_err(publish_error)?;
        let token_hash = sha256_hex(token.as_bytes());
        let entry = {
            let mut previews = self
                .previews
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            previews.remove(&token_hash).ok_or(ServiceError::NotFound)?
        };
        if self.core.clock.today_day() >= entry.sealed.expires_day {
            return Err(ServiceError::Conflict {
                message: "Preview expired; plan it again".to_owned(),
            });
        }
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::bundle_roots(&entry.sealed.bundle));
        let _in_flight = self
            .core
            .in_flight
            .try_claim_bundle(&entry.sealed.bundle)
            .map_err(publish_error)?;
        let registry = self.core.live_registry();
        let cell = self
            .core
            .read_open_publish(&registry)
            .map_err(publish_error)?;
        let open = cell.open_ref().map_err(publish_error)?;
        let live = self.seal_live(&open.sandbox, &entry.sealed.bundle, &token_hash)?;
        open.publisher.set_undo_retention_days(retention);
        let outcome = open
            .publisher
            .publish_as(&entry.sealed, &live, &entry.docs, applied_by)
            .map_err(publish_error)?;
        if bundle_needs_rescan(&self.db, &entry.sealed.bundle, &outcome) {
            for item in &entry.sealed.bundle.items {
                self.core.dirty.mark(&item.source_root);
                self.core.dirty.mark(&item.dest_root);
            }
            self.core.wakeups.notify("scan");
        }
        if bundle_needs_sweep(&entry.sealed.bundle, &outcome) {
            self.core.sweep_soon();
        }
        Ok(AppliedBundle {
            bundle_id: entry.sealed.bundle.id.clone(),
            outcome,
            files: entry
                .sealed
                .bundle
                .items
                .iter()
                .map(|item| AppliedFile {
                    track_id: item.track_id.clone(),
                    root_id: item.dest_root.clone(),
                    rel_path: item.dest_rel.clone(),
                })
                .collect(),
        })
    }

    /// Live seal recheck for one bundle: fresh fingerprints,
    /// identities, and revisions under the publish lock.
    fn seal_live(
        &self,
        sandbox: &Sandbox,
        bundle: &PlanBundle,
        token_hash: &str,
    ) -> Result<SealRecheck, ServiceError> {
        self.live_seal(sandbox, bundle, token_hash, SealPins::constant(), &|_| {
            PINNED_OVERRIDE
        })
        .map_err(|error| match error {
            PublishError::Validation(detail) => ServiceError::Conflict {
                message: detail.message,
            },
            other => publish_error(other),
        })
    }

    /// The live state a seal is checked against: fresh fingerprints and
    /// identities, the caller's current revisions and per-file override
    /// revisions.
    fn live_seal(
        &self,
        sandbox: &Sandbox,
        bundle: &PlanBundle,
        token_hash: &str,
        pins: SealPins,
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<SealRecheck, PublishError> {
        let mut fingerprints = BTreeMap::new();
        let mut identities = BTreeMap::new();
        let mut overrides = BTreeMap::new();
        for item in &bundle.items {
            let changed = || {
                PublishError::Validation(
                    format!("Track {} changed under the preview", item.track_id).into(),
                )
            };
            let fp = if item.fingerprint.sha256.is_empty() {
                let Some(expected_stat) = item.fingerprint.stat else {
                    return Err(changed());
                };
                let path = sandbox
                    .resolve_no_symlink(&item.source_root, &item.source_rel)
                    .map_err(|_| changed())?;
                let (_, live_stat) =
                    crate::publish::paths::open_regular(&path).map_err(|_| changed())?;
                if live_stat != expected_stat || live_stat.size != item.fingerprint.size {
                    return Err(changed());
                }
                let hashed =
                    crate::publish::paths::hash_regular_file(&path).map_err(|_| changed())?;
                if hashed.stat != expected_stat || hashed.size != item.fingerprint.size {
                    return Err(changed());
                }
                FileFingerprint {
                    size: hashed.size,
                    sha256: hashed.sha256,
                    stat: Some(hashed.stat),
                }
            } else {
                Self::live_fingerprint(sandbox, &item.source_root, &item.source_rel)
                    .map_err(|_| changed())?
            };
            fingerprints.insert(item.track_id.clone(), fp);
            let album_id = self.track_album(&item.track_id).map_err(|_| changed())?;
            let identity = if item
                .identity
                .release_mbid
                .starts_with(crate::management::custom::LOCAL_PREFIX)
            {
                self.resolve_local_identity(&album_id, &item.track_id)
            } else {
                self.resolve_identity_or_local(&album_id, &item.track_id)
            }
            .map_err(|_| {
                PublishError::Validation(
                    format!("Identity for track {} changed", item.track_id).into(),
                )
            })?;
            identities.insert(item.track_id.clone(), identity);
            overrides.insert(item.track_id.clone(), override_of(&item.track_id));
        }
        Ok(SealRecheck {
            fingerprints,
            identities,
            overrides,
            profile_revision: pins.profile,
            naming_revision: pins.naming,
            policy_revision: policy_revision_u64(&self.core.live_registry()),
            settings_revision: pins.settings,
            today_day: self.core.clock.today_day(),
            token_hash: token_hash.to_owned(),
        })
    }

    /// How long undo keeps before-states, read from the settings per call.
    /// A section that does not read refuses the publish: a default window
    /// could expire before-states the admin chose to keep.
    fn undo_retention_days(&self) -> Result<i64, PublishError> {
        self.settings
            .management
            .read()
            .map(|settings| settings.undo_retention_days)
            .ok_or_else(|| {
                PublishError::Store("library management settings cannot be read".to_owned())
            })
    }

    /// Run publish recovery now: reopen (and reconcile) when the roots
    /// changed, and retry any held bundle, so a bundle a crash left half
    /// way is finished or unwound before anyone asks how it ended.
    /// Blocking.
    pub(crate) fn settle_publishes(&self) -> Result<(), PublishError> {
        let mut opened = self.core.write_open_live_publish()?;
        if !opened.reopened && opened.guard.has_held()? {
            opened.guard.retry_held()?;
        }
        Ok(())
    }

    /// The sandbox over the usable roots, opening the publish cell when
    /// the root set changed. Blocking.
    pub(crate) fn publish_sandbox(&self) -> Result<Sandbox, PublishError> {
        let registry = self.core.live_registry();
        let cell = self.core.read_open_publish(&registry)?;
        Ok(cell.open_ref()?.sandbox.clone())
    }

    /// Probe one root now, under the session the saved library folders
    /// call for: a folder excluded or removed since the session opened is
    /// no longer in it and answers `None`, and nothing is written there.
    /// Waits for a write in flight. Blocking.
    pub(crate) fn check_placement(
        &self,
        root_id: &str,
    ) -> Result<Option<PlacementCheck>, PublishError> {
        // `write_open_live_publish` prepares lock-free and re-checks saved
        // settings under the write lock, so a probe waiting out a write still
        // runs against the folders saved when it gets its turn.
        let opened = self.core.write_open_live_publish()?;
        opened.guard.recheck_placement(root_id)
    }

    /// Take `targets` out of the library and their files to the recycle
    /// bin, as one removal bundle: planned, sealed and published under the
    /// publish lock. With [`RemovalEntry::Now`] a lock another write holds
    /// answers busy at once; with
    /// [`RemovalEntry::Wait`] the removal waits its turn. A removal whose
    /// commit landed answers what it removed even when a later step failed:
    /// recovery finishes it. `sidecars` go with the tracks, those still as
    /// they were read. `album_removed` queues the album's clean-up in the
    /// removal's commit, and the commit refuses once `guard` no longer
    /// holds. Blocking.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn publish_removal(
        &self,
        targets: &[crate::publish::remove::Target],
        sidecars: &[crate::publish::remove::SidecarTarget],
        reason_code: &str,
        actor: Option<&str>,
        undo: Option<crate::publish::planner::UndoRecord>,
        album_removed: Option<crate::publish::planner::AlbumRemoved>,
        guard: Option<crate::publish::remove::Guard>,
        entry: RemovalEntry,
        caller_bundle_id: Option<&str>,
    ) -> Result<RemovalDone, crate::publish::remove::Refusal> {
        use crate::publish::JournalState;
        use crate::publish::remove::{self, Refusal};
        let (bundle, track_ids, policy_revision) = {
            let registry = self.core.live_registry();
            let cell = match entry {
                RemovalEntry::Wait => self.core.read_open_publish(&registry)?,
                RemovalEntry::Now => self
                    .core
                    .try_read_open_publish(&registry)?
                    .ok_or(Refusal::Busy)?,
            };
            if switched_off(&registry) {
                return Err(Refusal::LibraryOff);
            }
            let open = cell.open_ref().map_err(|_| Refusal::OutsideRoot)?;
            let bundle_id = caller_bundle_id
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let mut removal = remove::plan(
                &self.db,
                &open.sandbox,
                &bundle_id,
                targets,
                sidecars,
                reason_code,
                actor,
                undo,
                self.core.clock.now_system(),
            )?;
            removal.album_removed = album_removed;
            removal.guard = guard;
            let track_ids: Vec<String> = removal
                .items
                .iter()
                .map(|item| item.track_id.clone())
                .collect();
            let policy_revision = policy_revision_u64(&registry);
            let bundle = PlanBundle {
                id: bundle_id,
                items: Vec::new(),
                profile_revision: PINNED_REVISION,
                naming_revision: PINNED_REVISION,
                policy_revision,
                put_back: None,
                added: None,
                removal: Some(removal),
                from_match: false,
                commit_as_undone: false,
            };
            (bundle, track_ids, policy_revision)
        };
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::bundle_roots(&bundle));
        let _in_flight = self
            .core
            .in_flight
            .try_claim_bundle(&bundle)
            .map_err(|_| Refusal::Busy)?;
        let registry = self.core.live_registry();
        let cell = match entry {
            RemovalEntry::Wait => self.core.read_open_publish(&registry)?,
            RemovalEntry::Now => self
                .core
                .try_read_open_publish(&registry)?
                .ok_or(Refusal::Busy)?,
        };
        if switched_off(&registry) {
            return Err(Refusal::LibraryOff);
        }
        let open = cell.open_ref().map_err(|_| Refusal::OutsideRoot)?;
        let token_hash = sha256_hex(self.core.ids.new_id().as_bytes());
        let sealed = SealedPreview::seal(
            bundle,
            token_hash.clone(),
            PINNED_REVISION,
            self.core.clock.today_day() + PREVIEW_TTL_DAYS,
        );
        let live = SealRecheck {
            fingerprints: BTreeMap::new(),
            identities: BTreeMap::new(),
            overrides: BTreeMap::new(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision,
            settings_revision: PINNED_REVISION,
            today_day: self.core.clock.today_day(),
            token_hash,
        };
        let published = open
            .publisher
            .publish_as(&sealed, &live, &BTreeMap::new(), None);
        let bundle_id = sealed.bundle.id.as_str();
        let rows = || {
            self.db.read_blocking("publish.removal_rows", |conn| {
                JournalStore::new(conn).bundle(bundle_id)
            })
        };
        if let Err(error) = published {
            let committed = self
                .core.held_bundles
                .committed(bundle_id)
                .unwrap_or_else(|read| {
                    tracing::warn!(%read, bundle_id, "could not tell whether a failed removal committed");
                    false
                });
            if !committed {
                let kept = rows().is_ok_and(|rows| {
                    rows.iter()
                        .any(|row| row.state == JournalState::NeedsAttention)
                });
                return Err(Refusal::Publish { error, kept });
            }
            tracing::warn!(%error, bundle_id, "removal committed; recovery finishes the rest");
        }
        let mut recycled = Vec::new();
        if let Some(removal) = sealed.bundle.removal.as_ref() {
            for row in rows().unwrap_or_default() {
                let (Some(file), Some(replaced)) =
                    (remove::file_of(removal, &row), row.replaces.as_ref())
                else {
                    continue;
                };
                let now_at = if row.state == JournalState::Cleaned {
                    &replaced.recycle_to
                } else {
                    &row.staged
                };
                recycled.push((PathBuf::from(&file.path), PathBuf::from(now_at)));
            }
        }
        let removal_id = sealed
            .bundle
            .removal
            .as_ref()
            .is_some_and(|removal| removal.undo.is_some() && remove::moves_a_file(removal))
            .then(|| bundle_id.to_owned());
        Ok(RemovalDone {
            track_ids,
            recycled,
            removal_id,
        })
    }

    /// Put back what the removal `removal_id` took from album `album_id`,
    /// as one put-back bundle planned, sealed and published under the
    /// publish lock. Each copy is hashed before the lock is taken. A
    /// person is waiting: a lock another write holds answers busy at once. A
    /// put-back whose commit landed answers what did not come back even
    /// when a later step failed: recovery finishes it. Answers the
    /// root-relative paths of the files that did not come back. Blocking.
    pub(crate) fn publish_put_back(
        &self,
        removal_id: &str,
        album_id: &str,
        actor: &str,
    ) -> Result<Vec<String>, crate::publish::put_back::Refusal> {
        use crate::publish::put_back::{self, Refusal};
        let (roots, prehashed) = put_back::prepare(&self.db, removal_id, album_id)?;
        let (bundle, missing, policy_revision) = {
            let registry = self.core.live_registry();
            let cell = self
                .core
                .try_read_open_publish(&registry)?
                .ok_or(Refusal::Busy)?;
            if switched_off(&registry) {
                return Err(Refusal::LibraryOff);
            }
            let open = cell.open_ref().map_err(|_| Refusal::OutsideRoot)?;
            let bundle_id = uuid::Uuid::new_v4().to_string();
            let plan = put_back::plan(
                &self.db,
                &open.sandbox,
                &registry,
                &bundle_id,
                removal_id,
                album_id,
                Some(actor),
                &roots,
                &prehashed,
            )?;
            let missing = plan.missing.clone();
            let policy_revision = policy_revision_u64(&registry);
            let bundle = PlanBundle {
                id: bundle_id,
                items: Vec::new(),
                profile_revision: PINNED_REVISION,
                naming_revision: PINNED_REVISION,
                policy_revision,
                removal: None,
                put_back: Some(plan),
                added: None,
                from_match: false,
                commit_as_undone: false,
            };
            (bundle, missing, policy_revision)
        };
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::bundle_roots(&bundle));
        let _in_flight = self
            .core
            .in_flight
            .try_claim_bundle(&bundle)
            .map_err(|_| Refusal::Busy)?;
        let registry = self.core.live_registry();
        let cell = self
            .core
            .try_read_open_publish(&registry)?
            .ok_or(Refusal::Busy)?;
        if switched_off(&registry) {
            return Err(Refusal::LibraryOff);
        }
        let open = cell.open_ref().map_err(|_| Refusal::OutsideRoot)?;
        let token_hash = sha256_hex(self.core.ids.new_id().as_bytes());
        let sealed = SealedPreview::seal(
            bundle,
            token_hash.clone(),
            PINNED_REVISION,
            self.core.clock.today_day() + PREVIEW_TTL_DAYS,
        );
        let live = SealRecheck {
            fingerprints: BTreeMap::new(),
            identities: BTreeMap::new(),
            overrides: BTreeMap::new(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision,
            settings_revision: PINNED_REVISION,
            today_day: self.core.clock.today_day(),
            token_hash,
        };
        if let Err(error) = open
            .publisher
            .publish_as(&sealed, &live, &BTreeMap::new(), None)
        {
            let bundle_id = sealed.bundle.id.as_str();
            let committed = self
                .core.held_bundles
                .committed(bundle_id)
                .unwrap_or_else(|read| {
                    tracing::warn!(%read, bundle_id, "could not tell whether a failed put-back committed");
                    false
                });
            if !committed {
                return Err(Refusal::Publish(error));
            }
            tracing::warn!(%error, bundle_id, "put-back committed; recovery finishes the rest");
        }
        Ok(missing)
    }

    /// Publish one album a management job planned. The tags to write and
    /// the destinations were fixed at planning; the before-state is read
    /// now, and the seal refuses any file, identity, override or revision
    /// that moved since. `from_match` says a profile run wrote it from the
    /// album's match ([`PlanBundle::from_match`]); per-track source stat
    /// freshness is checked authoritatively inside `Publisher::publish_recorded`.
    /// `mode` is the job's: an undo and a restore put files back. Blocking:
    /// the job worker runs it.
    pub(crate) fn publish_plans(
        &self,
        bundle_id: &str,
        plan_items: Vec<PlanItem>,
        pins: SealPins,
        override_of: &dyn Fn(&str) -> u64,
        from_match: bool,
        mode: Option<JobMode>,
    ) -> Result<AppliedBundle, PublishError> {
        let retention = self.undo_retention_days()?;
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::items_roots(&plan_items));
        let _in_flight = self.core.in_flight.try_claim_items(&plan_items)?;
        let registry = self.core.live_registry();
        let cell = self.core.read_open_publish(&registry)?;
        let open = cell.open_ref()?;
        let mut docs = BTreeMap::new();
        for item in &plan_items {
            let path = open
                .sandbox
                .resolve_no_symlink(&item.source_root, &item.source_rel)?;
            let root = open.sandbox.root_dir(&item.source_root)?;
            let read = crate::publish::staging::document_for_write(
                TrackFile::new(root, &path),
                &item.managed_updates,
                item.normalize_tags,
            );
            let doc = item.before_state(read, mode.is_some_and(JobMode::restores))?;
            docs.insert(item.track_id.clone(), doc);
        }
        open.publisher.set_undo_retention_days(retention);
        let mut bundle = PlanBundle {
            id: bundle_id.to_owned(),
            items: plan_items,
            profile_revision: pins.profile,
            naming_revision: pins.naming,
            policy_revision: policy_revision_u64(&registry),
            put_back: None,
            added: None,
            removal: None,
            from_match,
            commit_as_undone: mode == Some(JobMode::Undo),
        };
        // What moved since planning is caught by the seal recheck below;
        // the rows are sealed now, so the commit refuses only what moves
        // while the album is being saved.
        crate::publish::planner::seal_rows(&self.db, &mut bundle)?;
        let token_hash = sha256_hex(self.core.ids.new_id().as_bytes());
        let sealed = SealedPreview::seal(
            bundle,
            token_hash.clone(),
            pins.settings,
            self.core.clock.today_day() + PREVIEW_TTL_DAYS,
        );
        let live = self.live_seal(
            &open.sandbox,
            &sealed.bundle,
            &token_hash,
            pins,
            override_of,
        )?;
        let outcome = open.publisher.publish(&sealed, &live, &docs)?;
        if bundle_needs_sweep(&sealed.bundle, &outcome) {
            self.core.sweep_soon();
        }
        Ok(AppliedBundle {
            bundle_id: sealed.bundle.id.clone(),
            outcome,
            files: sealed
                .bundle
                .items
                .iter()
                .map(|item| AppliedFile {
                    track_id: item.track_id.clone(),
                    root_id: item.dest_root.clone(),
                    rel_path: item.dest_rel.clone(),
                })
                .collect(),
        })
    }

    /// Undo one published bundle as a new operation over the exact
    /// immediate before state. Blocked files (external edits, moves,
    /// identity drift, expired snapshots, occupied restores) 409 with
    /// per-file reasons; the bundle only writes when every sibling is
    /// eligible. The write guards span the refresh plus the
    /// restoration publish. With `only_by`, a bundle that account did
    /// not apply is not found, so its existence does not leak.
    /// Blocking: handlers run this off the async runtime.
    pub fn undo_bundle(
        &self,
        bundle_id: &str,
        only_by: Option<&str>,
    ) -> Result<AppliedBundle, ServiceError> {
        if let Some(caller) = only_by {
            let applied_by = self
                .db
                .read_blocking("publish.applied_by", |conn| {
                    crate::publish::operations::applied_by(conn, bundle_id)
                })
                .map_err(publish_error)?;
            if applied_by.flatten().as_deref() != Some(caller) {
                return Err(ServiceError::NotFound);
            }
        }
        // A bundle that added a file (a plugin's) is undone by taking the
        // file away; it has no before-states.
        let added = self
            .db
            .read_blocking("publish.undo_added", |conn| {
                crate::publish::add::plan_take_back(conn, bundle_id)
            })
            .map_err(publish_error)?;
        if !matches!(added, Err(crate::publish::add::TakeBackRefusal::NotAnAdd)) {
            let (_root_guard, _in_flight) = match &added {
                Ok(plan) => {
                    let root_guard = self
                        .core
                        .root_activity
                        .enter_publish([plan.file.root_id.clone()]);
                    let in_flight = self
                        .core
                        .in_flight
                        .try_claim(
                            [],
                            [],
                            [crate::publish::paths::collision_key(
                                &plan.file.root_id,
                                &plan.file.relative_path,
                            )],
                        )
                        .map_err(publish_error)?;
                    (Some(root_guard), Some(in_flight))
                }
                Err(_) => (None, None),
            };
            let registry = self.core.live_registry();
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(publish_error)?;
            let open = cell.open_ref().map_err(publish_error)?;
            return self.take_back(open, &registry, added);
        }
        let (plan_items, docs) = {
            let registry = self.core.live_registry();
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(publish_error)?;
            let open = cell.open_ref().map_err(publish_error)?;
            let files = self.undo_files_in(open, bundle_id, &|_| PINNED_OVERRIDE)?;
            // A file whose saved copy is gone can never be undone, so it does
            // not hold the rest of the bundle back.
            let held = files
                .blocked
                .iter()
                .any(|(_, skip)| !matches!(skip, UndoSkip::CopyMissing));
            if held || files.eligible.is_empty() {
                return Err(ServiceError::Conflict {
                    message: format!("Undo blocked: {}", undo_blocks(&files.blocked)),
                });
            }
            let mut plan_items = Vec::new();
            let mut docs = BTreeMap::new();
            for file in files.eligible {
                let path = open
                    .sandbox
                    .resolve_no_symlink(&file.plan.source_root, &file.plan.source_rel)
                    .map_err(publish_error)?;
                let root = open
                    .sandbox
                    .root_dir(&file.plan.source_root)
                    .map_err(publish_error)?;
                let read = crate::publish::staging::document_for_write(
                    TrackFile::new(root, &path),
                    &file.plan.managed_updates,
                    false,
                );
                let doc = file.plan.before_state(read, true).map_err(publish_error)?;
                docs.insert(file.plan.track_id.clone(), doc);
                plan_items.push(file.plan);
            }
            (plan_items, docs)
        };
        self.publish_restoration(plan_items, docs, true)
    }

    /// Undo a bundle that added a file: take the file away while it still
    /// holds the bytes written, in a new bundle. The caller holds the cell
    /// and the guards.
    fn take_back(
        &self,
        open: &OpenPublish,
        registry: &RootRegistry,
        planned: Result<crate::publish::add::Added, crate::publish::add::TakeBackRefusal>,
    ) -> Result<AppliedBundle, ServiceError> {
        use crate::publish::add::TakeBackRefusal;
        let blocked = |why: String| ServiceError::Conflict {
            message: format!("Undo blocked: {why}"),
        };
        let refused = |refusal: TakeBackRefusal| match refusal {
            TakeBackRefusal::NotAnAdd => ServiceError::NotFound,
            TakeBackRefusal::IsATakeBack => {
                blocked("this change took a plugin's file away and can't be undone".to_owned())
            }
            TakeBackRefusal::NotLanded => blocked("the plugin's file was never added".to_owned()),
            TakeBackRefusal::AlreadyTakenBack => {
                blocked("the plugin's file was already taken away".to_owned())
            }
            TakeBackRefusal::FolderUnusable(path) => blocked(format!(
                "the library folder of {path} takes no file changes now"
            )),
            TakeBackRefusal::Gone(path) => blocked(format!("{path} is no longer there")),
            TakeBackRefusal::Changed(path) => {
                blocked(format!("{path} changed since the plugin wrote it"))
            }
        };
        let added = planned.map_err(refused)?;
        crate::publish::add::check_take_back(&open.sandbox, &added.file).map_err(refused)?;
        let root_id = added.file.root_id.clone();
        let policy_revision = policy_revision_u64(registry);
        let bundle = PlanBundle {
            id: self.core.ids.new_id(),
            items: Vec::new(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision,
            removal: None,
            put_back: None,
            added: Some(added),
            from_match: false,
            commit_as_undone: false,
        };
        let (sealed, live) = seal_pinned(
            bundle,
            &self.core.ids.new_id(),
            policy_revision,
            self.core.clock.today_day(),
        );
        let bundle_id = sealed.bundle.id.clone();
        let outcome = match open
            .publisher
            .publish_as(&sealed, &live, &BTreeMap::new(), None)
        {
            Ok(outcome) => outcome,
            Err(error) => {
                if !self
                    .core
                    .held_bundles
                    .committed(&bundle_id)
                    .unwrap_or(false)
                {
                    return Err(publish_error(error));
                }
                tracing::warn!(%error, bundle_id, "plugin file taken away; recovery finishes the rest");
                PublishOutcome::CleanupPending
            }
        };
        // A track the scan made from the file goes missing at the next scan.
        self.core.rescan(&root_id);
        Ok(AppliedBundle {
            bundle_id,
            outcome,
            files: Vec::new(),
        })
    }

    /// What undoing one published bundle would do, file by file. Blocking.
    pub(crate) fn undo_files(
        &self,
        bundle_id: &str,
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<UndoFiles, ServiceError> {
        let registry = self.core.live_registry();
        let cell = self
            .core
            .read_open_publish(&registry)
            .map_err(publish_error)?;
        let open = cell.open_ref().map_err(publish_error)?;
        self.undo_files_in(open, bundle_id, override_of)
    }

    /// Read the per-track management state saved before `bundle_id` ran.
    /// Used after an undo commits to restore the prior profile/naming/override
    /// state (or clear it when the track had not been managed before).
    pub(crate) fn prior_management_states(
        &self,
        bundle_id: &str,
    ) -> Result<HashMap<String, Option<crate::publish::undo::PriorManagementState>>, ServiceError>
    {
        self.db
            .read_blocking("publish.prior_management_states", |conn| {
                let snapshots = SnapshotStore::new(conn).bundle(bundle_id)?;
                let mut states = HashMap::new();
                for (_, track_id, blob_sha, _) in snapshots {
                    let Some(bytes) = self.core.blobs.fetch(conn, &blob_sha)? else {
                        continue;
                    };
                    match crate::publish::undo::BeforeState::from_bytes(&bytes) {
                        Ok(before) => {
                            states.insert(track_id, before.management_state_before);
                        }
                        Err(error) => {
                            tracing::error!(
                                %error,
                                bundle_id,
                                track_id,
                                "undo snapshot unreadable when restoring management state"
                            );
                        }
                    }
                }
                Ok::<_, PublishError>(states)
            })
            .map_err(publish_error)
    }

    /// Sidecars an apply moved or rewrote, moved/restored back: each one
    /// still holding the bytes the apply put there, going to an old path
    /// nothing took since (or freed by a sibling sidecar in the same undo).
    /// The others stay where they are and are named in the second list.
    fn undo_sidecars(
        sandbox: &Sandbox,
        moved: &[crate::publish::planner::SidecarPlan],
        original_blobs: &HashSet<String>,
        freed_paths: &HashSet<PathBuf>,
    ) -> (Vec<crate::publish::planner::SidecarPlan>, Vec<String>) {
        let mut back = Vec::new();
        let mut left = Vec::new();
        for sidecar in moved {
            let expected_live = sidecar.rewritten.as_ref().unwrap_or(&sidecar.fingerprint);
            let live_path = sandbox
                .resolve_no_symlink(&sidecar.dest_root, &sidecar.dest_rel)
                .ok();
            let unchanged = live_path
                .as_ref()
                .is_some_and(|path| crate::publish::paths::holds(path, &expected_live.sha256));
            let original_ready =
                sidecar.rewritten.is_none() || original_blobs.contains(&sidecar.fingerprint.sha256);
            let dest_path = sandbox
                .resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)
                .ok();
            let free = dest_path.as_ref().is_some_and(|path| {
                path.symlink_metadata().is_err()
                    || live_path
                        .as_ref()
                        .is_some_and(|live| crate::publish::paths::same_file(live, path))
                    || freed_paths.contains(path)
                    || freed_paths
                        .iter()
                        .any(|freed| crate::publish::paths::same_file(freed, path))
            });
            if unchanged && original_ready && free {
                back.push(crate::publish::planner::SidecarPlan {
                    source_root: sidecar.dest_root.clone(),
                    source_rel: sidecar.dest_rel.clone(),
                    dest_root: sidecar.source_root.clone(),
                    dest_rel: sidecar.source_rel.clone(),
                    fingerprint: expected_live.clone(),
                    rewritten: sidecar
                        .rewritten
                        .as_ref()
                        .map(|_| sidecar.fingerprint.clone()),
                });
            } else {
                left.push(sidecar.dest_rel.clone());
            }
        }
        (back, left)
    }

    /// [`undo_files`](Self::undo_files) under a publish cell the caller holds.
    fn undo_files_in(
        &self,
        open: &OpenPublish,
        bundle_id: &str,
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<UndoFiles, ServiceError> {
        use crate::publish::undo::{UndoInput, UndoLive, plan_undo};

        // Everything the undo reads from the database, in one read that
        // ends before any file is looked at.
        let (sources, outputs, replaced, sidecar_original_blobs) = self
            .db
            .read_blocking("publish.undo_sources", |conn| {
                let Some(source) = crate::publish::operations::load_operation(conn, bundle_id)?
                else {
                    return Ok(None);
                };
                let snapshots = SnapshotStore::new(conn).bundle(bundle_id)?;
                let journals = JournalStore::new(conn).bundle(bundle_id)?;
                let blobs = &self.core.blobs;
                let mut rows = Vec::new();
                let mut sidecar_original_blobs = HashSet::new();
                for (_, track_id, blob_sha, expires_day) in snapshots {
                    let Some(item) = source.items.iter().find(|item| item.track_id == track_id)
                    else {
                        continue;
                    };
                    let Some(journal) = journals
                        .iter()
                        .find(|journal| journal.track_id.as_deref() == Some(track_id.as_str()))
                    else {
                        continue;
                    };
                    for sidecar in &item.sidecars {
                        if sidecar.rewritten.is_some()
                            && blobs.fetch(conn, &sidecar.fingerprint.sha256)?.is_some()
                        {
                            sidecar_original_blobs.insert(sidecar.fingerprint.sha256.clone());
                        }
                    }
                    let bytes = blobs.fetch(conn, &blob_sha)?;
                    let raw_header_present = match &bytes {
                        Some(raw) => match crate::publish::undo::BeforeState::from_bytes(raw) {
                            Ok(before) => match &before.raw_header_blob {
                                Some(snap) => blobs.fetch(conn, &snap.blob_sha256)?.is_some(),
                                None => true,
                            },
                            Err(_) => true,
                        },
                        None => false,
                    };
                    let located = locate(conn, &track_id)?;
                    rows.push((
                        track_id,
                        item.clone(),
                        journal.clone(),
                        bytes,
                        raw_header_present,
                        expires_day,
                        located,
                    ));
                }
                let mut outputs = crate::publish::operations::outputs_of(conn, bundle_id)?;
                // `library_publish_outputs_rule` excludes `put_back = 1` outputs so
                // undo-restored covers are not misclassified as app-generated files.
                // Supplement landed `put_back` outputs from the committed bundle so
                // undoing an Undo still restores the replaced archive cover.
                let landed_outputs: HashSet<(&str, &str, &str)> = journals
                    .iter()
                    .filter(|journal| {
                        journal.kind == crate::publish::JournalKind::Output
                            && matches!(
                                journal.state,
                                JournalState::Committed
                                    | JournalState::CleanupPending
                                    | JournalState::Cleaned
                            )
                    })
                    .map(|journal| {
                        (
                            journal.dest_root.as_str(),
                            journal.dest_rel.as_str(),
                            journal.staged_sha256.as_str(),
                        )
                    })
                    .collect();
                for item in &source.items {
                    for output in item.outputs.iter().filter(|output| output.put_back) {
                        if !landed_outputs.contains(&(
                            output.dest_root.as_str(),
                            output.dest_rel.as_str(),
                            output.sha256.as_str(),
                        )) {
                            continue;
                        }
                        let entry = outputs.entry(item.track_id.clone()).or_default();
                        let already = entry.iter().any(|existing| {
                            existing.dest_root == output.dest_root
                                && existing.dest_rel == output.dest_rel
                                && existing.sha256 == output.sha256
                        });
                        if !already {
                            entry.push(output.clone());
                        }
                    }
                }
                let replaced = replaced_files(conn, blobs, &source)?;
                Ok::<_, PublishError>(Some((rows, outputs, replaced, sidecar_original_blobs)))
            })
            .map_err(publish_error)?
            .ok_or(ServiceError::NotFound)?;
        let mut inputs = Vec::new();
        let mut locations_read = HashMap::new();
        let mut by_track: HashMap<String, PlanItem> = HashMap::new();
        let mut copies_missing = Vec::new();
        for (track_id, item, journal, bytes, raw_header_present, expires_day, located) in sources {
            let Some(bytes) = bytes else {
                copies_missing.push(track_id);
                continue;
            };
            if !raw_header_present {
                copies_missing.push(track_id);
                continue;
            }
            let before = match crate::publish::undo::BeforeState::from_bytes(&bytes) {
                Ok(before) => before,
                Err(error) => {
                    tracing::error!(%error, bundle_id, track_id, "undo snapshot unreadable");
                    copies_missing.push(track_id);
                    continue;
                }
            };
            locations_read.insert(track_id.clone(), located);
            by_track.insert(track_id.clone(), item.clone());
            let staged_size = crate::publish::paths::FileStat::read(
                &open
                    .sandbox
                    .resolve_no_symlink(&journal.dest_root, &journal.dest_rel)
                    .unwrap_or_else(|_| PathBuf::from(&journal.staged)),
            )
            .map(|stat| stat.size)
            .unwrap_or(item.fingerprint.size);
            inputs.push(UndoInput {
                track_id: track_id.clone(),
                before,
                published: FileFingerprint {
                    size: staged_size,
                    sha256: journal.staged_sha256.clone(),
                    stat: None,
                },
                published_root: journal.dest_root.clone(),
                published_rel: journal.dest_rel.clone(),
                identity: item.identity.clone(),
                override_revision: item.override_revision,
                expires_day,
            });
        }
        let mut files = UndoFiles::default();
        files.blocked.extend(
            copies_missing
                .into_iter()
                .map(|track_id| (track_id, UndoSkip::CopyMissing)),
        );
        let mut fingerprints = BTreeMap::new();
        let mut locations = BTreeMap::new();
        let mut identities = BTreeMap::new();
        let mut overrides = BTreeMap::new();
        let mut live_inputs = Vec::new();
        for input in inputs {
            let located = locations_read.remove(&input.track_id).flatten();
            let live = match located {
                Some(crate::publish::publisher::Located {
                    root_id, rel_path, ..
                }) => match Self::live_fingerprint(&open.sandbox, &root_id, &rel_path) {
                    Ok(fingerprint) => self
                        .live_identity_for(
                            &input.track_id,
                            input
                                .identity
                                .release_mbid
                                .starts_with(crate::management::custom::LOCAL_PREFIX),
                        )?
                        .map(|identity| (root_id, rel_path, fingerprint, identity)),
                    Err(_) => None,
                },
                None => None,
            };
            let Some((root_id, rel_path, fingerprint, identity)) = live else {
                files.blocked.push((input.track_id.clone(), UndoSkip::Gone));
                continue;
            };
            fingerprints.insert(input.track_id.clone(), fingerprint);
            locations.insert(input.track_id.clone(), (root_id, rel_path));
            identities.insert(input.track_id.clone(), identity);
            overrides.insert(input.track_id.clone(), override_of(&input.track_id));
            live_inputs.push(input);
        }
        let live = UndoLive {
            fingerprints,
            locations,
            identities,
            overrides,
            today_day: self.core.clock.today_day(),
        };
        let sandbox = open.sandbox.clone();
        let live_paths: Vec<PathBuf> = live
            .locations
            .values()
            .filter_map(|(root, rel)| sandbox.resolve_no_symlink(root, rel).ok())
            .collect();
        let plan = plan_undo(bundle_id, &live_inputs, &live, &|root_id, rel_path| {
            match sandbox.resolve_no_symlink(root_id, rel_path) {
                // Undoing a case-only rename on a case-folding filesystem
                // reaches the file itself: that is not an occupier.
                Ok(path) => {
                    path.symlink_metadata().is_ok()
                        && !live_paths
                            .iter()
                            .any(|live| crate::publish::paths::same_file(live, &path))
                }
                // An unresolvable restore target fails closed as
                // occupied: undo never writes through a symlink.
                Err(_) => true,
            }
        });
        files.blocked.extend(
            plan.blocked
                .into_iter()
                .map(|(track, block)| (track, UndoSkip::Plan(block))),
        );
        let freed_sidecar_paths: HashSet<PathBuf> = plan
            .eligible
            .iter()
            .filter_map(|item| by_track.get(item.track_id.as_str()))
            .flat_map(|source| source.sidecars.iter())
            .filter_map(|sidecar| {
                let blob_available = sidecar.rewritten.is_none()
                    || sidecar_original_blobs.contains(&sidecar.fingerprint.sha256);
                if !blob_available {
                    return None;
                }
                let expected = sidecar.rewritten.as_ref().unwrap_or(&sidecar.fingerprint);
                let path = open
                    .sandbox
                    .resolve_no_symlink(&sidecar.dest_root, &sidecar.dest_rel)
                    .ok()?;
                crate::publish::paths::holds(&path, &expected.sha256).then_some(path)
            })
            .collect();
        for item in plan.eligible {
            let (Some(live_loc), Some(fingerprint), Some(identity)) = (
                live.locations.get(&item.track_id),
                live.fingerprints.get(&item.track_id),
                live.identities.get(&item.track_id),
            ) else {
                files.blocked.push((item.track_id.clone(), UndoSkip::Gone));
                continue;
            };
            let format = Self::live_format(&live_loc.1)?;
            let same_path = live_loc.0 == item.restore_root && live_loc.1 == item.restore_rel;
            let already_original =
                !item.source_sha256.is_empty() && fingerprint.sha256 == item.source_sha256;
            let managed_updates = if already_original {
                TagUpdates::new()
            } else {
                item.doc.managed.clone()
            };
            let raw_header_restore = (!already_original)
                .then(|| item.raw_header_blob.clone())
                .flatten()
                .map(|snapshot| crate::publish::planner::RawHeaderRestore {
                    snapshot,
                    expected_source_sha256: item.source_sha256.clone(),
                });
            let mut capabilities = Vec::new();
            if !managed_updates.is_empty() || raw_header_restore.is_some() {
                capabilities.push(Capability::Metadata);
            }
            if managed_updates.pictures().is_some() {
                capabilities.push(Capability::Artwork);
            }
            if !same_path {
                capabilities.push(if live_loc.0 == item.restore_root {
                    Capability::SameRootMove
                } else {
                    Capability::CrossRootMove
                });
            }
            let current = if already_original {
                item.doc.managed.named()
            } else {
                Self::live_doc(&open.sandbox, &live_loc.0, &live_loc.1)
                    .map(|doc| doc.managed.named())
                    .unwrap_or_default()
            };
            let (sidecars, mut left) = by_track
                .get(item.track_id.as_str())
                .map(|source| {
                    Self::undo_sidecars(
                        &open.sandbox,
                        &source.sidecars,
                        &sidecar_original_blobs,
                        &freed_sidecar_paths,
                    )
                })
                .unwrap_or_default();
            if !sidecars.is_empty() {
                capabilities.push(Capability::Sidecars);
            }
            // Files the run generated go away, while they are still what it
            // wrote; one that replaced a file gives that file back.
            let mut removals = Vec::new();
            let mut put_back = Vec::new();
            for output in outputs
                .get(item.track_id.as_str())
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                let unchanged = open
                    .sandbox
                    .resolve_no_symlink(&output.dest_root, &output.dest_rel)
                    .is_ok_and(|path| crate::publish::paths::holds(&path, &output.sha256));
                let key = (
                    output.dest_root.clone(),
                    output.dest_rel.clone(),
                    output.sha256.clone(),
                );
                match (unchanged, replaced.get(&key)) {
                    (true, None) => removals.push(output.clone()),
                    (true, Some(Some((sha256, size)))) => {
                        put_back.push(
                            self.giving_back(&open.sandbox, output, sha256, *size)
                                .map_err(publish_error)?,
                        );
                    }
                    // Changed since, or the replaced bytes are gone: it stays.
                    _ => left.push(output.dest_rel.clone()),
                }
            }
            files.eligible.push(UndoFile {
                current,
                sidecars_left: left,
                plan: PlanItem {
                    track_id: item.track_id.clone(),
                    source_root: live_loc.0.clone(),
                    source_rel: live_loc.1.clone(),
                    dest_root: item.restore_root.clone(),
                    dest_rel: item.restore_rel.clone(),
                    kind: if same_path {
                        PlanKind::SamePath
                    } else {
                        PlanKind::Move
                    },
                    fingerprint: fingerprint.clone(),
                    identity: identity.clone(),
                    override_revision: override_of(&item.track_id),
                    capabilities,
                    format,
                    managed_updates,
                    sidecars,
                    staged_bytes_estimate: fingerprint.size + STAGED_HEADROOM_BYTES,
                    adopt: None,
                    replaces: None,
                    outputs: put_back,
                    removals,
                    sealed: None,
                    source_stat_revision: None,
                    normalize_tags: false,
                    raw_header_restore,
                },
            });
        }
        for (track_id, _) in &files.blocked {
            if let Some(track_outputs) = outputs.get(track_id.as_str()) {
                for output in track_outputs {
                    let already = files
                        .outputs_left
                        .iter()
                        .any(|left| left.track_id == *track_id && left.dest_rel == output.dest_rel);
                    if !already {
                        files.outputs_left.push(OutputLeft {
                            track_id: track_id.clone(),
                            dest_rel: output.dest_rel.clone(),
                        });
                    }
                }
            }
        }
        Ok(files)
    }

    /// The file an earlier run replaced at `output`'s place, given back
    /// over it: `sha256` and `size` are the replaced bytes, kept in the
    /// blob store. The generated file goes to a fresh bin entry, which a
    /// management run chooses again at apply.
    fn giving_back(
        &self,
        sandbox: &Sandbox,
        output: &GeneratedOutput,
        sha256: &str,
        size: u64,
    ) -> Result<GeneratedOutput, PublishError> {
        if let Some(cause) = sandbox.bins_unknown() {
            return Err(PublishError::BinsUnknown(cause));
        }
        let name = Path::new(&output.dest_rel)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let bin = sandbox.bin_for(&output.dest_root)?;
        let entry = crate::publish::bin::fresh_entry(&bin.dir, &name, self.core.clock.now_system())
            .ok_or_else(|| {
                PublishError::Cleanup(
                    format!(
                        "could not create a recycle bin entry for {}",
                        output.dest_rel
                    )
                    .into(),
                )
            })?;
        let recycle_to = entry.display().to_string();
        Ok(GeneratedOutput {
            dest_root: output.dest_root.clone(),
            dest_rel: output.dest_rel.clone(),
            sha256: sha256.to_owned(),
            size,
            kind: output.kind,
            replaces: Some(crate::publish::Replacement {
                sha256: output.sha256.clone(),
                track_id: None,
                recycle_to,
            }),
            put_back: true,
        })
    }

    /// Restore tracks to their immutable first-management baselines.
    /// Missing baselines, missing roots, changed files, and occupied
    /// originals 409 with per-file reasons. The write guards span
    /// the refresh plus the restoration publish. Blocking: handlers
    /// run this off the async runtime.
    pub fn baseline_restore(&self, track_ids: &[String]) -> Result<AppliedBundle, ServiceError> {
        if track_ids.is_empty() {
            return Err(ServiceError::InvalidInput {
                message: "Restore needs at least one track".to_owned(),
            });
        }
        let (plan_items, docs) = {
            let registry = self.core.live_registry();
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(publish_error)?;
            let open = cell.open_ref().map_err(publish_error)?;
            let files = self.baseline_files_in(open, track_ids, &|_| PINNED_OVERRIDE)?;
            let held = files
                .blocked
                .iter()
                .any(|(_, skip)| !matches!(skip, BaselineSkip::CopyMissing));
            if held || files.eligible.is_empty() {
                return Err(ServiceError::Conflict {
                    message: format!(
                        "Baseline restore blocked: {}",
                        baseline_blocks(&files.blocked)
                    ),
                });
            }
            let mut plan_items = Vec::new();
            let mut docs = BTreeMap::new();
            for file in files.eligible {
                let read = Self::live_doc_for_write(
                    &open.sandbox,
                    &file.plan.source_root,
                    &file.plan.source_rel,
                    &file.plan.managed_updates,
                );
                let doc = file.plan.before_state(read, true)?;
                docs.insert(file.plan.track_id.clone(), doc);
                plan_items.push(file.plan);
            }
            (plan_items, docs)
        };
        self.publish_restoration(plan_items, docs, false)
    }

    /// What restoring these tracks to their first-management baselines
    /// would do, file by file. Blocking.
    pub(crate) fn baseline_files(
        &self,
        track_ids: &[String],
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<BaselineFiles, ServiceError> {
        let registry = self.core.live_registry();
        let cell = self
            .core
            .read_open_publish(&registry)
            .map_err(publish_error)?;
        let open = cell.open_ref().map_err(publish_error)?;
        self.baseline_files_in(open, track_ids, override_of)
    }

    /// [`baseline_files`](Self::baseline_files) under a publish cell the
    /// caller holds. A file that is gone or unreadable is blocked rather
    /// than failing the others.
    fn baseline_files_in(
        &self,
        open: &OpenPublish,
        track_ids: &[String],
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<BaselineFiles, ServiceError> {
        use crate::publish::undo::{BaselineInput, plan_baseline_restore};

        // Each track's baseline bytes and catalog place, in one read that
        // ends before any file is looked at.
        let sources = self
            .db
            .read_blocking("publish.baseline_sources", |conn| {
                let blobs = &self.core.blobs;
                let baselines = BaselineStore::new(conn);
                track_ids
                    .iter()
                    .map(|track_id| {
                        let bytes = match baselines.get(track_id)? {
                            Some((blob_sha, _, _)) => Some(blobs.fetch(conn, &blob_sha)?),
                            None => None,
                        };
                        let raw_header_present = match &bytes {
                            Some(Some(raw)) => {
                                match crate::publish::undo::BeforeState::from_bytes(raw) {
                                    Ok(before) => match &before.raw_header_blob {
                                        Some(snap) => {
                                            blobs.fetch(conn, &snap.blob_sha256)?.is_some()
                                        }
                                        None => true,
                                    },
                                    Err(_) => true,
                                }
                            }
                            _ => true,
                        };
                        let mut covers = HashMap::new();
                        for (root, rel, sha256) in baselines.covers(track_id)? {
                            let size = blobs.fetch(conn, &sha256)?.map(|bytes| bytes.len() as u64);
                            covers.insert((root, rel), size.map(|size| (sha256, size)));
                        }
                        let mut sidecars = Vec::new();
                        for sidecar in baselines.sidecars(track_id)? {
                            let blob_present = match &sidecar.blob_sha256 {
                                Some(sha) => blobs.fetch(conn, sha)?.is_some(),
                                None => true,
                            };
                            sidecars.push((sidecar, blob_present));
                        }
                        Ok((
                            bytes,
                            raw_header_present,
                            locate(conn, track_id)?,
                            covers,
                            sidecars,
                        ))
                    })
                    .collect::<Result<Vec<_>, PublishError>>()
            })
            .map_err(publish_error)?;
        let mut cover_originals: HashMap<String, CoverOriginals> = HashMap::new();
        let mut sidecar_originals: HashMap<
            String,
            Vec<(crate::publish::snapshots::SidecarBaseline, bool)>,
        > = HashMap::new();
        let mut files = BaselineFiles::default();
        let mut inputs = Vec::new();
        let mut current_locs: HashMap<String, (String, String)> = HashMap::new();
        let mut live: HashMap<String, (FileFingerprint, AudioFormat, ReleaseIdentity)> =
            HashMap::new();
        for (track_id, (bytes, raw_header_present, located, covers, sidecars)) in
            track_ids.iter().zip(sources)
        {
            cover_originals.insert(track_id.clone(), covers);
            sidecar_originals.insert(track_id.clone(), sidecars);
            if !raw_header_present {
                files
                    .blocked
                    .push((track_id.clone(), BaselineSkip::CopyMissing));
                continue;
            }
            let baseline = match bytes {
                Some(Some(bytes)) => match crate::publish::undo::BeforeState::from_bytes(&bytes) {
                    Ok(before) => Some(before),
                    Err(error) => {
                        tracing::error!(%error, track_id, "baseline snapshot unreadable");
                        files
                            .blocked
                            .push((track_id.clone(), BaselineSkip::CopyMissing));
                        continue;
                    }
                },
                Some(None) => {
                    files
                        .blocked
                        .push((track_id.clone(), BaselineSkip::CopyMissing));
                    continue;
                }
                None => None,
            };
            let state = match located {
                Some(crate::publish::publisher::Located {
                    root_id, rel_path, ..
                }) => {
                    match (
                        Self::live_fingerprint(&open.sandbox, &root_id, &rel_path),
                        Self::live_format(&rel_path),
                    ) {
                        (Ok(current), Ok(format)) => self
                            .live_identity(track_id)?
                            .map(|identity| (root_id, rel_path, current, format, identity)),
                        _ => None,
                    }
                }
                None => None,
            };
            let Some((root_id, rel_path, current, format, identity)) = state else {
                files.blocked.push((track_id.clone(), BaselineSkip::Gone));
                continue;
            };
            current_locs.insert(track_id.clone(), (root_id, rel_path));
            live.insert(
                track_id.clone(),
                (current.clone(), format, identity.clone()),
            );
            inputs.push(BaselineInput {
                track_id: track_id.clone(),
                baseline,
                current: current.clone(),
                pinned_current: current,
                identity: identity.clone(),
                pinned_identity: identity,
                format,
                pinned_format: format,
            });
        }
        let sandbox = open.sandbox.clone();
        let registry = self.core.live_registry();
        let live_paths: Vec<PathBuf> = current_locs
            .values()
            .filter_map(|(root, rel)| sandbox.resolve_no_symlink(root, rel).ok())
            .collect();
        // The original counts as occupied only when another file holds
        // it: a same-path, case-only, or intra-album swapped restore
        // reaches a file in this restore bundle, mirroring undo's
        // self-occupancy exemption.
        let plan = plan_baseline_restore(&inputs, &|root_id, rel_path| {
            registry.resolve(root_id)?;
            let path = match sandbox.resolve_no_symlink(root_id, rel_path) {
                Ok(path) => path,
                // An unresolvable original fails closed as occupied:
                // restore never writes through a symlink.
                Err(_) => return Some(true),
            };
            if path.symlink_metadata().is_err() {
                return Some(false);
            }
            let self_held = live_paths
                .iter()
                .any(|live| crate::publish::paths::same_file(live, &path));
            Some(!self_held)
        });
        files.blocked.extend(
            plan.blocked
                .into_iter()
                .map(|(track, block)| (track, BaselineSkip::Plan(block))),
        );
        let freed_sidecar_paths: HashSet<PathBuf> = plan
            .eligible
            .iter()
            .filter_map(|(track_id, _)| sidecar_originals.get(track_id))
            .flat_map(|rows| rows.iter())
            .filter_map(|(sidecar, blob_present)| {
                if !*blob_present {
                    return None;
                }
                let path = sandbox
                    .resolve_no_symlink(&sidecar.current_root, &sidecar.current_rel)
                    .ok()?;
                let valid = if sidecar.blob_sha256.is_some() {
                    path.symlink_metadata().is_ok_and(|meta| meta.is_file())
                } else {
                    crate::publish::paths::holds(&path, &sidecar.original_sha256)
                };
                valid.then_some(path)
            })
            .collect();
        let mut claimed_sidecars: HashSet<crate::publish::paths::CollisionKey> = HashSet::new();
        let mut generated_by_track = self
            .db
            .read_blocking("publish.generated_for_tracks", |conn| {
                let mut map = HashMap::with_capacity(plan.eligible.len());
                for (track_id, _) in &plan.eligible {
                    map.insert(
                        track_id.clone(),
                        crate::publish::operations::generated_for_track(conn, track_id)?,
                    );
                }
                Ok::<_, PublishError>(map)
            })
            .map_err(publish_error)?;
        for (track_id, before) in plan.eligible {
            let (Some(live_loc), Some((fingerprint, format, identity))) =
                (current_locs.get(&track_id), live.get(&track_id))
            else {
                files.blocked.push((track_id, BaselineSkip::Gone));
                continue;
            };
            let already_original =
                !before.source_sha256.is_empty() && fingerprint.sha256 == before.source_sha256;
            let current = if already_original {
                before.doc.clone()
            } else {
                match Self::live_doc(&sandbox, &live_loc.0, &live_loc.1) {
                    Ok(doc) => doc,
                    Err(_) => {
                        files.blocked.push((track_id, BaselineSkip::Gone));
                        continue;
                    }
                }
            };
            let same_path = live_loc.0 == before.source_root && live_loc.1 == before.source_rel;
            let updates = if already_original {
                TagUpdates::new()
            } else {
                crate::publish::staging::restore_updates(&before.doc, &current, &live_loc.1)
            };
            // Files management generated for the track (a cover, an
            // `.lrc`) go too, while they still hold the bytes it wrote; a
            // cover file it replaced comes back over its own.
            let originals = cover_originals.remove(&track_id).unwrap_or_default();
            let mut removals = Vec::new();
            let mut put_back = Vec::new();
            let mut left = Vec::new();
            let generated = generated_by_track.remove(&track_id).unwrap_or_default();
            let mut settled = BTreeSet::new();
            for output in generated {
                let unchanged = sandbox
                    .resolve_no_symlink(&output.dest_root, &output.dest_rel)
                    .is_ok_and(|path| crate::publish::paths::holds(&path, &output.sha256));
                if !unchanged {
                    continue;
                }
                let place = (output.dest_root.clone(), output.dest_rel.clone());
                match originals.get(&place) {
                    None => removals.push(output),
                    Some(Some((sha256, size))) => {
                        put_back.push(
                            self.giving_back(&sandbox, &output, sha256, *size)
                                .map_err(publish_error)?,
                        );
                    }
                    // The original's bytes are gone: the cover stays.
                    Some(None) => left.push(output.dest_rel.clone()),
                }
                settled.insert(place);
            }
            // A kept original whose place holds no cover of ours (it moved
            // with the album, or someone removed or changed it) comes back
            // where nothing stands, and is listed where something else does.
            let mut unsettled: Vec<_> = originals
                .iter()
                .filter(|(place, _)| !settled.contains(*place))
                .collect();
            unsettled.sort();
            for ((root, rel), kept) in unsettled {
                let at = sandbox.resolve_no_symlink(root, rel);
                match (kept, at) {
                    (Some((sha256, _)), Ok(path))
                        if crate::publish::paths::holds(&path, sha256) => {}
                    (Some((sha256, size)), Ok(path))
                        if matches!(
                            std::fs::symlink_metadata(&path),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound
                        ) =>
                    {
                        put_back.push(GeneratedOutput {
                            dest_root: root.clone(),
                            dest_rel: rel.clone(),
                            sha256: sha256.clone(),
                            size: *size,
                            kind: crate::publish::OutputKind::Artwork,
                            replaces: None,
                            put_back: true,
                        });
                    }
                    _ => left.push(rel.clone()),
                }
            }
            // Restore sidecars recorded in `library_publish_sidecar_baselines`.
            let mut sidecars = Vec::new();
            for (sidecar, blob_present) in sidecar_originals.remove(&track_id).unwrap_or_default() {
                let src_key = crate::publish::paths::collision_key(
                    &sidecar.current_root,
                    &sidecar.current_rel,
                );
                if !claimed_sidecars.insert(src_key) {
                    continue;
                }
                let cur_path = sandbox
                    .resolve_no_symlink(&sidecar.current_root, &sidecar.current_rel)
                    .ok();
                let same_sidecar_path = sidecar.current_root == sidecar.original_root
                    && sidecar.current_rel == sidecar.original_rel;
                let dest_path = sandbox
                    .resolve_no_symlink(&sidecar.original_root, &sidecar.original_rel)
                    .ok();
                let free = dest_path.as_ref().is_some_and(|path| {
                    path.symlink_metadata().is_err()
                        || cur_path
                            .as_ref()
                            .is_some_and(|live| crate::publish::paths::same_file(live, path))
                        || freed_sidecar_paths.contains(path)
                        || freed_sidecar_paths
                            .iter()
                            .any(|freed| crate::publish::paths::same_file(freed, path))
                });
                match (&sidecar.blob_sha256, cur_path) {
                    (Some(blob_sha), Some(_)) if blob_present => {
                        let Ok(live_fp) = Self::live_fingerprint(
                            &sandbox,
                            &sidecar.current_root,
                            &sidecar.current_rel,
                        ) else {
                            left.push(sidecar.current_rel);
                            continue;
                        };
                        if same_sidecar_path && live_fp.sha256 == sidecar.original_sha256 {
                            continue;
                        }
                        if free {
                            sidecars.push(crate::publish::planner::SidecarPlan {
                                source_root: sidecar.current_root,
                                source_rel: sidecar.current_rel,
                                dest_root: sidecar.original_root,
                                dest_rel: sidecar.original_rel,
                                fingerprint: live_fp,
                                rewritten: Some(FileFingerprint {
                                    size: sidecar.original_size_bytes,
                                    sha256: blob_sha.clone(),
                                    stat: None,
                                }),
                            });
                        } else {
                            left.push(sidecar.current_rel);
                        }
                    }
                    (None, Some(path)) => {
                        if same_sidecar_path {
                            continue;
                        }
                        if crate::publish::paths::holds(&path, &sidecar.original_sha256) && free {
                            sidecars.push(crate::publish::planner::SidecarPlan {
                                source_root: sidecar.current_root,
                                source_rel: sidecar.current_rel,
                                dest_root: sidecar.original_root,
                                dest_rel: sidecar.original_rel,
                                fingerprint: FileFingerprint {
                                    size: sidecar.original_size_bytes,
                                    sha256: sidecar.original_sha256,
                                    stat: None,
                                },
                                rewritten: None,
                            });
                        } else {
                            left.push(sidecar.current_rel);
                        }
                    }
                    _ => left.push(sidecar.current_rel),
                }
            }
            let raw_header_restore = (!already_original)
                .then(|| before.raw_header_blob.clone())
                .flatten()
                .map(|snapshot| crate::publish::planner::RawHeaderRestore {
                    snapshot,
                    expected_source_sha256: before.source_sha256.clone(),
                });
            let mut capabilities = Vec::new();
            if !updates.is_empty() || raw_header_restore.is_some() {
                capabilities.push(Capability::Metadata);
            }
            if updates.pictures().is_some() {
                capabilities.push(Capability::Artwork);
            }
            if !sidecars.is_empty() {
                capabilities.push(Capability::Sidecars);
            }
            if !same_path {
                capabilities.push(if live_loc.0 == before.source_root {
                    Capability::SameRootMove
                } else {
                    Capability::CrossRootMove
                });
            }
            files.eligible.push(UndoFile {
                current: current.managed.named(),
                sidecars_left: left,
                plan: PlanItem {
                    track_id: track_id.clone(),
                    source_root: live_loc.0.clone(),
                    source_rel: live_loc.1.clone(),
                    dest_root: before.source_root.clone(),
                    dest_rel: before.source_rel.clone(),
                    kind: if same_path {
                        PlanKind::SamePath
                    } else {
                        PlanKind::Move
                    },
                    fingerprint: fingerprint.clone(),
                    identity: identity.clone(),
                    override_revision: override_of(&track_id),
                    capabilities,
                    format: *format,
                    managed_updates: updates,
                    sidecars,
                    staged_bytes_estimate: fingerprint.size + STAGED_HEADROOM_BYTES,
                    adopt: None,
                    replaces: None,
                    outputs: put_back,
                    removals,
                    sealed: None,
                    source_stat_revision: None,
                    normalize_tags: false,
                    raw_header_restore,
                },
            });
        }
        Ok(files)
    }
    /// Seal and publish an internally planned restoration bundle
    /// (undo or baseline restore), claiming the root-activity and
    /// in-flight guards before opening the publish cell.
    fn publish_restoration(
        &self,
        plan_items: Vec<PlanItem>,
        docs: BTreeMap<String, TagDocument>,
        commit_as_undone: bool,
    ) -> Result<AppliedBundle, ServiceError> {
        let retention = self.undo_retention_days().map_err(publish_error)?;
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::items_roots(&plan_items));
        let _in_flight = self
            .core
            .in_flight
            .try_claim_items(&plan_items)
            .map_err(publish_error)?;
        let registry = self.core.live_registry();
        let cell = self
            .core
            .read_open_publish(&registry)
            .map_err(publish_error)?;
        let open = cell.open_ref().map_err(publish_error)?;
        let mut bundle = PlanBundle {
            id: self.core.ids.new_id(),
            items: plan_items,
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision: policy_revision_u64(&registry),
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone,
        };
        crate::publish::planner::seal_rows(&self.db, &mut bundle).map_err(publish_error)?;
        // Restoration bundles re-run the dry-run gates: a restore
        // onto an occupied path blocks instead of overwriting.
        CollisionGate::check_bundle(&open.sandbox, &bundle).map_err(publish_error)?;
        DiskPreflight::check(
            &bundle,
            &FsSpaceProbe::for_library(
                self.core.root_dirs.clone(),
                self.core.blobs.dir().path().to_path_buf(),
            ),
        )
        .map_err(publish_error)?;
        let token = self.core.ids.new_id();
        let token_hash = sha256_hex(token.as_bytes());
        let sealed = SealedPreview::seal(
            bundle,
            token_hash.clone(),
            PINNED_REVISION,
            self.core.clock.today_day() + PREVIEW_TTL_DAYS,
        );
        let live = self.seal_live(&open.sandbox, &sealed.bundle, &token_hash)?;
        open.publisher.set_undo_retention_days(retention);
        let outcome = open
            .publisher
            .publish(&sealed, &live, &docs)
            .map_err(publish_error)?;
        // Clean `from_match` commits and pure moves refreshed `local_tracks`
        // inline and patched the folder watcher after cleanup; bundles with
        // pending cleanup or non-`from_match` tag edits still mark dirty and
        // wake the scan loop so re-identification runs even without a watcher.
        if bundle_needs_rescan(&self.db, &sealed.bundle, &outcome) {
            for item in &sealed.bundle.items {
                self.core.dirty.mark(&item.source_root);
                self.core.dirty.mark(&item.dest_root);
            }
            self.core.wakeups.notify("scan");
        }
        if bundle_needs_sweep(&sealed.bundle, &outcome) {
            self.core.sweep_soon();
        }
        Ok(AppliedBundle {
            bundle_id: sealed.bundle.id.clone(),
            outcome,
            files: sealed
                .bundle
                .items
                .iter()
                .map(|item| AppliedFile {
                    track_id: item.track_id.clone(),
                    root_id: item.dest_root.clone(),
                    rel_path: item.dest_rel.clone(),
                })
                .collect(),
        })
    }
}

/// A track's kept original cover files by place (root, rel): the bytes'
/// hash and size, or `None` when the bytes are gone.
type CoverOriginals = HashMap<(String, String), Option<(String, u64)>>;

/// A generated file's root, rel and bytes, and the replaced bytes' hash
/// and size (`None` when they are no longer kept).
type ReplacedFiles = HashMap<(String, String, String), Option<(String, u64)>>;

/// The files a recorded run's generated files replaced.
fn replaced_files(
    conn: &rusqlite::Connection,
    blobs: &BlobStore,
    source: &PlanBundle,
) -> Result<ReplacedFiles, PublishError> {
    let mut replaced = HashMap::new();
    for output in source.items.iter().flat_map(|item| &item.outputs) {
        let Some(old) = &output.replaces else {
            continue;
        };
        let size = blobs
            .fetch(conn, &old.sha256)?
            .map(|bytes| bytes.len() as u64);
        replaced.insert(
            (
                output.dest_root.clone(),
                output.dest_rel.clone(),
                output.sha256.clone(),
            ),
            size.map(|size| (old.sha256.clone(), size)),
        );
    }
    Ok(replaced)
}

/// Per-file undo blocks as a compact message.
fn undo_blocks(blocked: &[(String, UndoSkip)]) -> String {
    if blocked.is_empty() {
        return "the bundle holds no undoable snapshots".to_owned();
    }
    blocked
        .iter()
        .map(|(track_id, skip)| match skip {
            UndoSkip::Plan(block) => format!("{track_id} {}", undo_block_label(block)),
            UndoSkip::Gone => format!("{track_id} not_managed"),
            UndoSkip::CopyMissing => format!("{track_id} copy_missing"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn undo_block_label(block: &crate::publish::undo::UndoBlock) -> &'static str {
    match block {
        crate::publish::undo::UndoBlock::ExternallyChanged => "externally_changed",
        crate::publish::undo::UndoBlock::Moved => "moved",
        crate::publish::undo::UndoBlock::IdentityChanged => "identity_changed",
        crate::publish::undo::UndoBlock::OverrideChanged => "override_changed",
        crate::publish::undo::UndoBlock::SnapshotExpired => "snapshot_expired",
        crate::publish::undo::UndoBlock::RestoreOccupied => "restore_occupied",
    }
}

/// A management gate read that failed: a busy database answers busy, the
/// rest is a fault.
fn gate_error(error: DbError) -> ServiceError {
    match error {
        DbError::Busy { .. } | DbError::LaneClosed => ServiceError::Busy {
            cause: error.to_string(),
        },
        other => ServiceError::internal(&other),
    }
}

/// Per-file baseline blocks as a compact message.
fn baseline_blocks(blocked: &[(String, BaselineSkip)]) -> String {
    if blocked.is_empty() {
        return "no track has a saved original".to_owned();
    }
    blocked
        .iter()
        .map(|(track_id, skip)| match skip {
            BaselineSkip::Plan(block) => format!("{track_id} {}", baseline_block_label(block)),
            BaselineSkip::Gone => format!("{track_id} not_managed"),
            BaselineSkip::CopyMissing => format!("{track_id} copy_missing"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn baseline_block_label(block: &crate::publish::undo::BaselineBlock) -> &'static str {
    match block {
        crate::publish::undo::BaselineBlock::MissingBaseline => "missing_baseline",
        crate::publish::undo::BaselineBlock::MissingRoot => "missing_root",
        crate::publish::undo::BaselineBlock::FormatMismatch => "format_mismatch",
        crate::publish::undo::BaselineBlock::CurrentChanged => "current_changed",
        crate::publish::undo::BaselineBlock::IdentityChanged => "identity_changed",
        crate::publish::undo::BaselineBlock::OriginalOccupied => "original_occupied",
    }
}
