//! Daily operational retention sweeps for closed library history tables and
//! expired unreferenced metadata snapshots.
//!
//! Prunes terminal, non-undoable operational rows older than [`RETENTION_DAYS`]
//! in bounded 500-row [`Lane::Background`] chunks, and expired unreferenced
//! metadata snapshots in bounded 100-row chunks, so no sweep can hold the
//! write lane for long or touch anything still eligible for undo or recovery.
//!
//! `library_catalog_actions` is deliberately NOT pruned here: it is the durable
//! decision and undo ledger read by edition choices, album/artist merge and
//! fold undo, management hand-backs, and recycle-bin put-back.

use droppedneedle_kernel::db::{Db, DbError, Lane};
use rusqlite::params;

use crate::identify::models::ReviewState;
use crate::identity::reads::RELEASE_KIND;
use crate::sql;

/// Age after which closed, non-undoable library operational rows are pruned.
pub const RETENTION_DAYS: i64 = 180;
/// Milliseconds in one day.
const DAY_MS: i64 = 86_400_000;
/// Maximum rows deleted per background transaction for closed history tables.
const CHUNK_LIMIT: usize = 500;
/// Maximum expired metadata snapshots deleted per background transaction.
/// Each snapshot carries a large JSON payload (~40 KB of overflow pages), so
/// chunks stay smaller to remain well inside the background write budget even
/// on cold spinning disks.
const METADATA_SNAPSHOT_CHUNK_LIMIT: usize = 100;
/// Provider under which identification stores release documents.
const RELEASE_PROVIDER: &str = "musicbrainz";

/// Counts removed by one operational retention pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// Settled publish journal rows removed.
    pub publish_journal: u64,
    /// Unreferenced publish operation rows removed.
    pub publish_operations: u64,
    /// Terminal operation job rows removed (cascading their work/snapshots/plan items).
    pub operation_jobs: u64,
    /// Unreferenced identification attempt rows removed.
    pub identification_attempts: u64,
    /// Expired, unreferenced metadata snapshot rows removed.
    pub expired_metadata_snapshots: u64,
}

impl RetentionReport {
    /// Total rows removed across all tables in this pass.
    pub fn total(&self) -> u64 {
        self.publish_journal
            + self.publish_operations
            + self.operation_jobs
            + self.identification_attempts
            + self.expired_metadata_snapshots
    }
}

/// Delete closed, non-undoable operational rows older than [`RETENTION_DAYS`]
/// before `now_ms` (unix ms) and expired, unreferenced metadata snapshots
/// before `now_ms`, in bounded [`Lane::Background`] chunks. Blocking.
pub fn prune_operational_history(db: &Db, now_ms: i64) -> Result<RetentionReport, DbError> {
    prune_operational_history_until(db, now_ms, &|| true).map(|(report, _)| report)
}

/// Same as [`prune_operational_history`], checking `go_on` before each chunk
/// so a supervisor loop can heartbeat and stop cleanly on shutdown.
///
/// Returns `(report, completed)`. `completed` is `true` only when every table
/// drained without `go_on` returning `false`.
pub fn prune_operational_history_until(
    db: &Db,
    now_ms: i64,
    go_on: &dyn Fn() -> bool,
) -> Result<(RetentionReport, bool), DbError> {
    let cutoff_ms = now_ms.saturating_sub(RETENTION_DAYS * DAY_MS);
    let mut report = RetentionReport::default();

    let (count, completed) = drain_chunks(
        db,
        "library.retention.publish_journal",
        CHUNK_LIMIT,
        go_on,
        |tx| {
            tx.prepare_cached(sql::PRUNE_PUBLISH_JOURNAL_CHUNK.text())?
                .execute(params![cutoff_ms, now_ms])
        },
    )?;
    report.publish_journal = count;
    if !completed {
        return Ok((report, false));
    }

    let (count, completed) = drain_chunks(
        db,
        "library.retention.publish_operations",
        CHUNK_LIMIT,
        go_on,
        |tx| {
            tx.prepare_cached(sql::PRUNE_PUBLISH_OPERATIONS_CHUNK.text())?
                .execute(params![cutoff_ms])
        },
    )?;
    report.publish_operations = count;
    if !completed {
        return Ok((report, false));
    }

    let (count, completed) = drain_chunks(
        db,
        "library.retention.operation_jobs",
        CHUNK_LIMIT,
        go_on,
        |tx| {
            tx.prepare_cached(sql::PRUNE_OPERATION_JOBS_CHUNK.text())?
                .execute(params![cutoff_ms, now_ms])
        },
    )?;
    report.operation_jobs = count;
    if !completed {
        return Ok((report, false));
    }

    let (count, completed) = drain_chunks(
        db,
        "library.retention.identification_attempts",
        CHUNK_LIMIT,
        go_on,
        |tx| {
            tx.prepare_cached(sql::PRUNE_IDENTIFICATION_ATTEMPTS_CHUNK.text())?
                .execute(params![cutoff_ms])
        },
    )?;
    report.identification_attempts = count;
    if !completed {
        return Ok((report, false));
    }

    let (count, completed) = drain_chunks(
        db,
        "library.retention.expired_metadata_snapshots",
        METADATA_SNAPSHOT_CHUNK_LIMIT,
        go_on,
        |tx| {
            tx.prepare_cached(sql::PRUNE_EXPIRED_METADATA_SNAPSHOTS_CHUNK.text())?
                .execute(params![
                    RELEASE_PROVIDER,
                    RELEASE_KIND,
                    now_ms,
                    ReviewState::Pending,
                ])
        },
    )?;
    report.expired_metadata_snapshots = count;
    Ok((report, completed))
}

fn drain_chunks<F>(
    db: &Db,
    op: &'static str,
    limit: usize,
    go_on: &dyn Fn() -> bool,
    mut delete_chunk: F,
) -> Result<(u64, bool), DbError>
where
    F: FnMut(&rusqlite::Transaction<'_>) -> rusqlite::Result<usize>,
{
    let mut total = 0u64;
    loop {
        if !go_on() {
            return Ok((total, false));
        }
        let deleted = db.write_blocking(Lane::Background, op, |tx| {
            Ok::<_, DbError>(delete_chunk(tx)?)
        })?;
        total += deleted as u64;
        if deleted < limit {
            return Ok((total, true));
        }
    }
}
