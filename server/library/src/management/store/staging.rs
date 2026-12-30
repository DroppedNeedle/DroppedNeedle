//! Boot-scoped staging cursors, bounded chunked writes and deletes,
//! unpublished ready-job staging, and startup crash recovery for management
//! jobs.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use droppedneedle_kernel::db::{Db, Lane};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::sql::{self, StagedJobRow};
use super::{NewJob, Snapshot, insert_items, insert_ready_job, insert_snapshot_row, snapshot};
use crate::jobs::{self, ManagementPhase, NewJob as NewJobRow, OperationJob, OperationKind};
use crate::management::models::{ManagementError, PlannedItem};
use crate::scan::watcher::WorkWakeups;

#[derive(Default)]
struct ActiveStagedState {
    counts: HashMap<String, usize>,
    recover_on_drop: HashSet<String>,
}

/// In-process registry of `job_id`s currently executing multi-chunk staging
/// operations, paired with a latch that wakes the management worker when an
/// operation exits unsettled or when recovery deferred to an active guard
/// (zero DB polling on idle ticks).
#[derive(Clone, Default)]
pub struct ActiveStaged {
    state: Arc<Mutex<ActiveStagedState>>,
    recovery_needed: Arc<AtomicBool>,
    wakeups: WorkWakeups,
}

impl ActiveStaged {
    /// Create a registry wired to wake the management loop when an unsettled
    /// guard drops.
    pub fn with_wakeups(wakeups: WorkWakeups) -> Self {
        Self {
            state: Arc::new(Mutex::new(ActiveStagedState::default())),
            recovery_needed: Arc::new(AtomicBool::new(false)),
            wakeups,
        }
    }

    /// Register `job_id` as actively driven by the current call until the
    /// returned guard drops.
    pub fn enter(&self, job_id: &str) -> ActiveStagedGuard {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state.counts.entry(job_id.to_owned()).or_insert(0) += 1;
        ActiveStagedGuard {
            active: self.clone(),
            job_id: job_id.to_owned(),
            unsettled: false,
        }
    }

    /// Linearized check used by recovery: under the single mutex, if `job_id`
    /// has any live guard, mark it for recovery wake on final drop and return
    /// `true`; otherwise return `false` so recovery can settle it now.
    pub fn defer_if_active(&self, job_id: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.counts.contains_key(job_id) {
            state.recover_on_drop.insert(job_id.to_owned());
            true
        } else {
            false
        }
    }

    /// True while any in-process call holds a live guard for `job_id`.
    #[cfg(test)]
    pub fn is_active(&self, job_id: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .counts
            .contains_key(job_id)
    }

    /// Signal that an unsettled cursor was left behind and recovery should run.
    pub fn mark_recovery_needed(&self) {
        self.recovery_needed.store(true, Ordering::Release);
    }

    /// True when recovery is currently pending (non-consuming).
    #[cfg(test)]
    pub fn is_recovery_needed(&self) -> bool {
        self.recovery_needed.load(Ordering::Acquire)
    }

    /// Atomically read and clear the recovery latch.
    pub fn take_recovery_needed(&self) -> bool {
        self.recovery_needed.swap(false, Ordering::AcqRel)
    }
}

/// RAII guard removing one reference for `job_id` from [`ActiveStaged`].
/// If marked unsettled, panicking, or deferred by recovery, the recovery latch
/// and wakeup fire strictly after the final guard drops and releases the mutex.
pub struct ActiveStagedGuard {
    active: ActiveStaged,
    job_id: String,
    unsettled: bool,
}

impl ActiveStagedGuard {
    /// Mark this operation as leaving an unsettled cursor so recovery latches
    /// and wakes strictly once the final guard for `job_id` drops.
    pub(crate) fn mark_unsettled(&mut self) {
        self.unsettled = true;
    }
}

impl Drop for ActiveStagedGuard {
    fn drop(&mut self) {
        let should_wake = {
            let mut state = self
                .active
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.unsettled || std::thread::panicking() {
                state.recover_on_drop.insert(self.job_id.clone());
            }
            let last = match state.counts.get_mut(&self.job_id) {
                Some(count) if *count <= 1 => {
                    state.counts.remove(&self.job_id);
                    true
                }
                Some(count) => {
                    *count -= 1;
                    false
                }
                None => false,
            };
            if last {
                state.recover_on_drop.remove(&self.job_id)
            } else {
                false
            }
        };
        if should_wake {
            self.active.recovery_needed.store(true, Ordering::Release);
            jobs::wake(&self.active.wakeups, OperationKind::LibraryManagement);
        }
    }
}

/// Most plan items written or deleted in a single SQLite writer-lane turn.
pub const PLAN_ITEM_CHUNK_SIZE: usize = 500;

/// Format the `staging_cursor` marker for an unpublished ready job.
pub fn staged_cursor(boot_id: &str) -> String {
    format!("staged:{boot_id}")
}

/// Format the `staging_cursor` marker for phase 1 of a multi-chunk replan
/// (inserting replacement rows at `ordinal >= next_ordinal`).
pub fn replan_staging_cursor(boot_id: &str, bundle_ordinal: i64, next_ordinal: i64) -> String {
    format!("replan:{boot_id}:{bundle_ordinal}:{next_ordinal}")
}

/// Format the `staging_cursor` marker for phase 2 of a multi-chunk replan
/// (all replacement rows stored; deleting old rows at `ordinal < next_ordinal`).
pub fn replan_swap_cursor(boot_id: &str, bundle_ordinal: i64, next_ordinal: i64) -> String {
    format!("replan_swap:{boot_id}:{bundle_ordinal}:{next_ordinal}")
}

/// Format the `staging_cursor` marker for phase 1 of a multi-chunk fill-in
/// (inserting replacement rows at `ordinal >= next_ordinal`).
pub fn fill_in_staging_cursor(boot_id: &str, bundle_ordinal: i64, next_ordinal: i64) -> String {
    format!("fill_in:{boot_id}:{bundle_ordinal}:{next_ordinal}")
}

/// Format the `staging_cursor` marker for phase 2 of a multi-chunk fill-in
/// (all replacement rows stored; deleting old rows at `ordinal < next_ordinal`).
pub fn fill_in_swap_cursor(boot_id: &str, bundle_ordinal: i64, next_ordinal: i64) -> String {
    format!("fill_in_swap:{boot_id}:{bundle_ordinal}:{next_ordinal}")
}

/// Parsed boot-scoped staging cursor stored on a management job snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagingCursor<'a> {
    Staged {
        boot_id: &'a str,
    },
    Replan {
        boot_id: &'a str,
        bundle_ordinal: i64,
        next_ordinal: i64,
    },
    ReplanSwap {
        boot_id: &'a str,
        bundle_ordinal: i64,
        next_ordinal: i64,
    },
    FillIn {
        boot_id: &'a str,
        bundle_ordinal: i64,
        next_ordinal: i64,
    },
    FillInSwap {
        boot_id: &'a str,
        bundle_ordinal: i64,
        next_ordinal: i64,
    },
}

impl<'a> StagingCursor<'a> {
    /// Boot/instance token that owns this in-flight staging operation.
    pub fn boot_id(self) -> &'a str {
        match self {
            Self::Staged { boot_id }
            | Self::Replan { boot_id, .. }
            | Self::ReplanSwap { boot_id, .. }
            | Self::FillIn { boot_id, .. }
            | Self::FillInSwap { boot_id, .. } => boot_id,
        }
    }

    /// Which slice of `library_management_plan_items` readers must hide while
    /// this cursor is active.
    pub fn hidden_slice(self) -> Option<HiddenItemSlice> {
        match self {
            Self::Staged { .. } => None,
            Self::Replan {
                bundle_ordinal,
                next_ordinal,
                ..
            }
            | Self::FillIn {
                bundle_ordinal,
                next_ordinal,
                ..
            } => Some(HiddenItemSlice {
                bundle_ordinal,
                hide_from: true,
                floor: next_ordinal,
            }),
            Self::ReplanSwap {
                bundle_ordinal,
                next_ordinal,
                ..
            }
            | Self::FillInSwap {
                bundle_ordinal,
                next_ordinal,
                ..
            } => Some(HiddenItemSlice {
                bundle_ordinal,
                hide_from: false,
                floor: next_ordinal,
            }),
        }
    }
}

/// Parse a boot-scoped `staging_cursor`.
pub fn parse_staging_cursor(cursor: &str) -> Option<StagingCursor<'_>> {
    let (kind, rest) = cursor.split_once(':')?;
    if kind == "staged" {
        return (!rest.is_empty() && !rest.contains(':'))
            .then_some(StagingCursor::Staged { boot_id: rest });
    }
    let mut parts = rest.splitn(3, ':');
    let boot_id = parts.next().filter(|id| !id.is_empty())?;
    let bundle_ordinal = parts.next()?.parse::<i64>().ok()?;
    let next_ordinal = parts.next()?.parse::<i64>().ok()?;
    match kind {
        "replan" => Some(StagingCursor::Replan {
            boot_id,
            bundle_ordinal,
            next_ordinal,
        }),
        "replan_swap" => Some(StagingCursor::ReplanSwap {
            boot_id,
            bundle_ordinal,
            next_ordinal,
        }),
        "fill_in" => Some(StagingCursor::FillIn {
            boot_id,
            bundle_ordinal,
            next_ordinal,
        }),
        "fill_in_swap" => Some(StagingCursor::FillInSwap {
            boot_id,
            bundle_ordinal,
            next_ordinal,
        }),
        _ => None,
    }
}

/// True when a snapshot's `staging_cursor` marks an unpublished ready job.
pub fn is_unpublished_staged(cursor: Option<&str>) -> bool {
    cursor.is_some_and(|raw| {
        matches!(
            parse_staging_cursor(raw),
            Some(StagingCursor::Staged { .. })
        )
    })
}

/// Visibility filter preventing readers from seeing half-staged or replaced
/// rows during a two-phase replan or fill-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HiddenItemSlice {
    pub bundle_ordinal: i64,
    /// When `true`, hide `ordinal >= floor`; when `false`, hide `ordinal < floor`.
    pub hide_from: bool,
    pub floor: i64,
}

pub(super) fn hidden_params(slice: Option<HiddenItemSlice>) -> (Option<i64>, i64, i64) {
    match slice {
        Some(slice) => (
            Some(slice.bundle_ordinal),
            i64::from(slice.hide_from),
            slice.floor,
        ),
        None => (None, 0, 0),
    }
}

/// Read the active visibility filter for `job_id`, if any.
pub(super) fn hidden_item_slice(
    conn: &Connection,
    job_id: &str,
) -> rusqlite::Result<Option<HiddenItemSlice>> {
    let cursor: Option<String> = conn
        .prepare_cached(sql::STAGING_CURSOR_OF_JOB.text())?
        .query_row(params![job_id], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(cursor
        .as_deref()
        .and_then(parse_staging_cursor)
        .and_then(StagingCursor::hidden_slice))
}

/// Result of [`commit_ready_job`].
pub enum ReadyJobCommit<R> {
    Existing(String),
    Committed { job: OperationJob, result: R },
}

/// Store context for committing a ready management job: the database, the
/// transaction label, and the boot-scoped staging state.
pub struct ReadyJobStore<'a> {
    pub db: &'a Db,
    pub tx_name: &'static str,
    pub boot_id: &'a str,
    pub active_staged: &'a ActiveStaged,
}

/// Create a ready job and its plan items. Uses one foreground transaction when
/// `items.len() <= PLAN_ITEM_CHUNK_SIZE`; for larger albums it stages the job
/// in `state = 'queued', phase = 'ready'` (unclaimable, no idempotency key, no
/// `linked_operation_job_id`) across `<= 500`-row `Lane::Background` turns and
/// atomically links and publishes it on the final chunk.
pub fn commit_ready_job<R>(
    store: ReadyJobStore<'_>,
    job: &NewJob<'_>,
    items: &[PlannedItem],
    mut precheck: impl FnMut(&Transaction<'_>) -> Result<Option<String>, ManagementError>,
    mut finalize: impl FnMut(&Transaction<'_>) -> Result<R, ManagementError>,
) -> Result<ReadyJobCommit<R>, ManagementError> {
    let ReadyJobStore {
        db,
        tx_name,
        boot_id,
        active_staged,
    } = store;
    if items.len() <= PLAN_ITEM_CHUNK_SIZE {
        return db.write_blocking(Lane::Foreground, tx_name, |tx| {
            if let Some(existing_id) = precheck(tx)? {
                return Ok(ReadyJobCommit::Existing(existing_id));
            }
            insert_ready_job(tx, job, items)?;
            let result = finalize(tx)?;
            let committed = jobs::job(tx, job.id)?.ok_or(ManagementError::NotFound(
                "This management job does not exist.",
            ))?;
            Ok(ReadyJobCommit::Committed {
                job: committed,
                result,
            })
        });
    }

    let mut active_guard = active_staged.enter(job.id);
    let cursor = staged_cursor(boot_id);
    let chunks: Vec<&[PlannedItem]> = items.chunks(PLAN_ITEM_CHUNK_SIZE).collect();
    let last = chunks.len() - 1;
    let mut staged_snap: Option<Snapshot> = None;

    for (idx, chunk) in chunks.into_iter().enumerate() {
        let step_result = if idx == 0 {
            db.write_blocking(Lane::Background, tx_name, |tx| {
                if let Some(existing_id) = precheck(tx)? {
                    return Ok::<_, ManagementError>(Some((existing_id, None)));
                }
                let staged_job = NewJob {
                    id: job.id,
                    requested_by: job.requested_by,
                    idempotency_key: None,
                    mode: job.mode,
                    selection_json: job.selection_json,
                    profile_snapshot_json: job.profile_snapshot_json,
                    revisions: job.revisions,
                    catalog_revision: job.catalog_revision,
                    now: job.now,
                    expires_at: job.expires_at,
                    target_root_id: job.target_root_id,
                    linked_job_id: None,
                    summary: job.summary,
                    origin: job.origin,
                    intent: job.intent,
                    proposed_settings_revision: job.proposed_settings_revision,
                };
                jobs::insert_staged(
                    tx,
                    &NewJobRow {
                        id: job.id,
                        kind: OperationKind::LibraryManagement,
                        requested_by: job.requested_by,
                        idempotency_key: None,
                        catalog_revision: Some(job.catalog_revision),
                        expected_work_count: 0,
                        now: job.now,
                    },
                )?;
                insert_snapshot_row(tx, &staged_job, ManagementPhase::Ready, Some(&cursor))?;
                let snap = snapshot(tx, job.id)?.ok_or_else(|| {
                    ManagementError::Store("inserted staged management job missing".to_owned())
                })?;
                insert_items(tx, job.id, &snap, chunk, job.now)?;
                Ok(Some((String::new(), Some(snap))))
            })
        } else if idx < last {
            let Some(snap) = staged_snap.as_ref() else {
                cleanup_staged_job(db, job.id, &cursor, &mut active_guard);
                return Err(ManagementError::Store(
                    "staged management job snapshot missing".to_owned(),
                ));
            };
            db.write_blocking(Lane::Background, tx_name, |tx| {
                insert_items(tx, job.id, snap, chunk, job.now)?;
                Ok::<_, ManagementError>(None)
            })
        } else {
            let Some(snap) = staged_snap.as_ref() else {
                cleanup_staged_job(db, job.id, &cursor, &mut active_guard);
                return Err(ManagementError::Store(
                    "staged management job snapshot missing".to_owned(),
                ));
            };
            let committed = db.write_blocking(Lane::Background, tx_name, |tx| {
                if let Some(existing_id) = precheck(tx)? {
                    return Ok::<_, ManagementError>(ReadyJobCommit::Existing(existing_id));
                }
                insert_items(tx, job.id, snap, chunk, job.now)?;
                let updated = tx.execute(
                    sql::FINALIZE_STAGED_SNAPSHOT.text(),
                    params![job.id, job.linked_job_id, cursor],
                )?;
                if updated != 1 {
                    return Err(ManagementError::Store(
                        "staged management job snapshot vanished before publish".to_owned(),
                    ));
                }
                if !jobs::finalize_staged(tx, job.id, job.idempotency_key, job.now)? {
                    return Err(ManagementError::Store(
                        "staged management job vanished before publish".to_owned(),
                    ));
                }
                let result = finalize(tx)?;
                let committed = jobs::job(tx, job.id)?.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ))?;
                Ok(ReadyJobCommit::Committed {
                    job: committed,
                    result,
                })
            });
            match committed {
                Ok(ReadyJobCommit::Existing(existing_id)) => {
                    cleanup_staged_job(db, job.id, &cursor, &mut active_guard);
                    return Ok(ReadyJobCommit::Existing(existing_id));
                }
                Ok(done) => return Ok(done),
                Err(error) => {
                    cleanup_staged_job(db, job.id, &cursor, &mut active_guard);
                    return Err(error);
                }
            }
        };

        match step_result {
            Ok(Some((existing_id, None))) => return Ok(ReadyJobCommit::Existing(existing_id)),
            Ok(Some((_, Some(snap)))) => staged_snap = Some(snap),
            Ok(None) => {}
            Err(error) => {
                if idx > 0 {
                    cleanup_staged_job(db, job.id, &cursor, &mut active_guard);
                }
                return Err(error);
            }
        }
    }

    cleanup_staged_job(db, job.id, &cursor, &mut active_guard);
    Err(ManagementError::Store(
        "staged management job had no chunks".to_owned(),
    ))
}

/// Remove an unpublished staged job's plan items in bounded `<= 500`-row turns
/// before deleting the job row itself. Marks the guard unsettled if cleanup fails.
pub fn cleanup_staged_job(
    db: &Db,
    job_id: &str,
    expected_cursor: &str,
    guard: &mut ActiveStagedGuard,
) {
    if let Err(error) = cleanup_staged_job_fallible(db, job_id, expected_cursor) {
        guard.mark_unsettled();
        tracing::warn!(%error, job_id, "failed to delete incomplete staged management job");
    }
}

fn cleanup_staged_job_fallible(
    db: &Db,
    job_id: &str,
    expected_cursor: &str,
) -> Result<bool, ManagementError> {
    loop {
        let deleted =
            db.write_blocking(Lane::Background, "management.cleanup_staged_items", |tx| {
                Ok::<_, ManagementError>(delete_job_items_chunk(
                    tx,
                    job_id,
                    PLAN_ITEM_CHUNK_SIZE,
                    expected_cursor,
                )?)
            })?;
        if deleted < PLAN_ITEM_CHUNK_SIZE {
            break;
        }
    }
    let removed = db.write_blocking(Lane::Background, "management.cleanup_staged_job", |tx| {
        Ok::<_, ManagementError>(jobs::delete_staged(tx, job_id, expected_cursor)?)
    })?;
    Ok(removed > 0)
}

/// Update `staging_cursor` on a management job snapshot.
pub fn set_staging_cursor(
    tx: &Transaction<'_>,
    job_id: &str,
    cursor: Option<&str>,
) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::SET_STAGING_CURSOR.text())?
        .execute(params![job_id, cursor])?;
    Ok(())
}

/// Conditionally transition `staging_cursor` from `expected` to `next`.
pub fn swap_staging_cursor(
    tx: &Transaction<'_>,
    job_id: &str,
    expected: &str,
    next: Option<&str>,
) -> rusqlite::Result<bool> {
    let changed = tx
        .prepare_cached(sql::SWAP_STAGING_CURSOR.text())?
        .execute(params![job_id, next, expected])?;
    Ok(changed == 1)
}

/// True when `job_id` is still held for replan under `expected_row_revision`
/// and `expected_cursor`.
pub fn has_replan_hold(
    tx: &Transaction<'_>,
    job_id: &str,
    expected_row_revision: i64,
    expected_cursor: &str,
) -> rusqlite::Result<bool> {
    let found: Option<i64> = tx
        .prepare_cached(sql::HAS_REPLAN_HOLD.text())?
        .query_row(
            params![job_id, expected_row_revision, expected_cursor],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Delete all plan items for `(job_id, bundle_ordinal)`. Callers must ensure
/// the bundle holds at most [`PLAN_ITEM_CHUNK_SIZE`] rows.
pub fn delete_bundle_items(
    tx: &Transaction<'_>,
    job_id: &str,
    bundle_ordinal: i64,
) -> rusqlite::Result<usize> {
    tx.prepare_cached(sql::DELETE_BUNDLE_ITEMS.text())?
        .execute(params![job_id, bundle_ordinal])
}

/// Delete up to `limit` old plan items for `(job_id, bundle_ordinal)` with
/// `ordinal < before_ordinal`, guarded by `expected_cursor`.
pub fn delete_bundle_items_before_chunk(
    tx: &Transaction<'_>,
    job_id: &str,
    bundle_ordinal: i64,
    before_ordinal: i64,
    limit: usize,
    expected_cursor: &str,
) -> rusqlite::Result<usize> {
    tx.prepare_cached(sql::DELETE_BUNDLE_ITEMS_BEFORE_CHUNK.text())?
        .execute(params![
            job_id,
            bundle_ordinal,
            before_ordinal,
            limit as i64,
            expected_cursor,
        ])
}

/// Delete up to `limit` staged plan items for `(job_id, bundle_ordinal)` with
/// `ordinal >= from_ordinal`, guarded by `expected_cursor`.
pub fn delete_bundle_items_from_chunk(
    tx: &Transaction<'_>,
    job_id: &str,
    bundle_ordinal: i64,
    from_ordinal: i64,
    limit: usize,
    expected_cursor: &str,
) -> rusqlite::Result<usize> {
    tx.prepare_cached(sql::DELETE_BUNDLE_ITEMS_FROM_CHUNK.text())?
        .execute(params![
            job_id,
            bundle_ordinal,
            from_ordinal,
            limit as i64,
            expected_cursor,
        ])
}

/// Delete up to `limit` plan items of an unpublished staged job guarded by
/// `expected_cursor`.
pub fn delete_job_items_chunk(
    tx: &Transaction<'_>,
    job_id: &str,
    limit: usize,
    expected_cursor: &str,
) -> rusqlite::Result<usize> {
    tx.prepare_cached(sql::DELETE_JOB_ITEMS_CHUNK.text())?
        .execute(params![job_id, limit as i64, expected_cursor])
}

/// True when `(job_id, bundle_ordinal)` still has any row with `ordinal < before_ordinal`.
pub fn has_bundle_items_before(
    conn: &Connection,
    job_id: &str,
    bundle_ordinal: i64,
    before_ordinal: i64,
) -> rusqlite::Result<bool> {
    conn.prepare_cached(sql::HAS_BUNDLE_ITEMS_BEFORE.text())?
        .query_row(params![job_id, bundle_ordinal, before_ordinal], |row| {
            row.get::<_, i64>(0)
        })
        .optional()
        .map(|found| found.is_some())
}

/// Recompute review bucket counts on `job_id` into `summary_json` after a
/// crash-recovered swap finishes removing old rows.
fn refresh_summary_buckets(
    tx: &Transaction<'_>,
    job_id: &str,
    now: f64,
) -> Result<(), ManagementError> {
    let Some(snap) = snapshot(tx, job_id)? else {
        return Ok(());
    };
    let mut summary = snap.summary();
    let buckets = super::preview_album_bucket_counts(tx, job_id)?;
    summary.ready_bundle_count = buckets.ready;
    summary.needs_call_bundle_count = buckets.needs_call;
    summary.organized_bundle_count = buckets.organized;
    summary.deferred_bundle_count = buckets.deferred;
    summary.deferred_no_change_bundle_count = buckets.deferred_no_change;
    super::update_snapshot_summary(tx, job_id, &summary, now)?;
    super::bump_plan_changed(tx, job_id)?;
    Ok(())
}

/// Sweep orphaned staging jobs and complete or roll back interrupted two-phase
/// replans and fill-ins whose `boot_id` differs from `current_boot_id` or that
/// hold no live guard in `active_staged`. Safe to run at startup and whenever
/// `active_staged` latches recovery without affecting live in-process jobs.
pub fn recover_staged_jobs(
    db: &Db,
    current_boot_id: &str,
    active_staged: &ActiveStaged,
    now: f64,
) -> Result<(), ManagementError> {
    let rows: Vec<StagedJobRow> = db.read_blocking("management.list_staged_jobs", |conn| {
        let mut stmt = conn.prepare_cached(sql::STAGED_JOBS.text())?;
        let mapped = stmt.query_map([], StagedJobRow::read)?;
        Ok::<_, ManagementError>(mapped.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    for row in rows {
        let Some(parsed) = parse_staging_cursor(&row.staging_cursor) else {
            tracing::warn!(
                job_id = row.job_id,
                cursor = row.staging_cursor,
                "ignoring unrecognized management staging cursor"
            );
            continue;
        };
        if parsed.boot_id() == current_boot_id && active_staged.defer_if_active(&row.job_id) {
            continue;
        }
        let job_id = row.job_id.as_str();
        let cursor = row.staging_cursor.as_str();
        match parsed {
            StagingCursor::Staged { .. } => {
                if cleanup_staged_job_fallible(db, job_id, cursor)? {
                    tracing::info!(job_id, "removed incomplete staged management job");
                }
            }
            StagingCursor::Replan {
                bundle_ordinal,
                next_ordinal,
                ..
            } => {
                loop {
                    let deleted = db.write_blocking(
                        Lane::Background,
                        "management.recover_replan_rollback",
                        |tx| {
                            Ok::<_, ManagementError>(delete_bundle_items_from_chunk(
                                tx,
                                job_id,
                                bundle_ordinal,
                                next_ordinal,
                                PLAN_ITEM_CHUNK_SIZE,
                                cursor,
                            )?)
                        },
                    )?;
                    if deleted < PLAN_ITEM_CHUNK_SIZE {
                        break;
                    }
                }
                db.write_blocking(
                    Lane::Background,
                    "management.recover_replan_restore",
                    |tx| {
                        if jobs::restore_ready_after_replan(tx, job_id, cursor, now)? {
                            swap_staging_cursor(tx, job_id, cursor, None)?;
                        }
                        Ok::<_, ManagementError>(())
                    },
                )?;
                tracing::info!(
                    job_id,
                    bundle_ordinal,
                    next_ordinal,
                    "rolled back incomplete multi-chunk preview replan"
                );
            }
            StagingCursor::ReplanSwap {
                bundle_ordinal,
                next_ordinal,
                ..
            } => {
                loop {
                    let deleted = db.write_blocking(
                        Lane::Background,
                        "management.recover_replan_swap",
                        |tx| {
                            Ok::<_, ManagementError>(delete_bundle_items_before_chunk(
                                tx,
                                job_id,
                                bundle_ordinal,
                                next_ordinal,
                                PLAN_ITEM_CHUNK_SIZE,
                                cursor,
                            )?)
                        },
                    )?;
                    if deleted < PLAN_ITEM_CHUNK_SIZE {
                        break;
                    }
                }
                db.write_blocking(
                    Lane::Background,
                    "management.recover_replan_swap_finish",
                    |tx| {
                        if jobs::restore_ready_after_replan(tx, job_id, cursor, now)? {
                            refresh_summary_buckets(tx, job_id, now)?;
                            swap_staging_cursor(tx, job_id, cursor, None)?;
                        }
                        Ok::<_, ManagementError>(())
                    },
                )?;
                tracing::info!(
                    job_id,
                    bundle_ordinal,
                    next_ordinal,
                    "completed interrupted multi-chunk preview replan swap"
                );
            }
            StagingCursor::FillIn {
                bundle_ordinal,
                next_ordinal,
                ..
            } => {
                loop {
                    let deleted = db.write_blocking(
                        Lane::Background,
                        "management.recover_fill_in_rollback",
                        |tx| {
                            Ok::<_, ManagementError>(delete_bundle_items_from_chunk(
                                tx,
                                job_id,
                                bundle_ordinal,
                                next_ordinal,
                                PLAN_ITEM_CHUNK_SIZE,
                                cursor,
                            )?)
                        },
                    )?;
                    if deleted < PLAN_ITEM_CHUNK_SIZE {
                        break;
                    }
                }
                db.write_blocking(Lane::Background, "management.recover_fill_in_clear", |tx| {
                    swap_staging_cursor(tx, job_id, cursor, None)?;
                    Ok::<_, ManagementError>(())
                })?;
                tracing::info!(
                    job_id,
                    bundle_ordinal,
                    next_ordinal,
                    "rolled back incomplete multi-chunk fill-in staging"
                );
            }
            StagingCursor::FillInSwap {
                bundle_ordinal,
                next_ordinal,
                ..
            } => {
                loop {
                    let deleted = db.write_blocking(
                        Lane::Background,
                        "management.recover_fill_in_swap",
                        |tx| {
                            Ok::<_, ManagementError>(delete_bundle_items_before_chunk(
                                tx,
                                job_id,
                                bundle_ordinal,
                                next_ordinal,
                                PLAN_ITEM_CHUNK_SIZE,
                                cursor,
                            )?)
                        },
                    )?;
                    if deleted < PLAN_ITEM_CHUNK_SIZE {
                        break;
                    }
                }
                db.write_blocking(
                    Lane::Background,
                    "management.recover_fill_in_swap_finish",
                    |tx| {
                        if swap_staging_cursor(tx, job_id, cursor, None)? {
                            refresh_summary_buckets(tx, job_id, now)?;
                        }
                        Ok::<_, ManagementError>(())
                    },
                )?;
                tracing::info!(
                    job_id,
                    bundle_ordinal,
                    next_ordinal,
                    "completed interrupted multi-chunk fill-in swap"
                );
            }
        }
    }
    Ok(())
}
