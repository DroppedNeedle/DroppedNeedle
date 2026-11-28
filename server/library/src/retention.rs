//! Daily operational retention sweeps for closed library history tables.
//!
//! Prunes terminal, non-undoable operational rows older than [`RETENTION_DAYS`]
//! in bounded 500-row [`Lane::Background`] chunks so no sweep can hold the
//! write lane for long or touch anything still eligible for undo or recovery.
//!
//! `library_catalog_actions` is deliberately NOT pruned here: it is the durable
//! decision and undo ledger read by edition choices, album/artist merge and
//! fold undo, management hand-backs, and recycle-bin put-back.

use droppedneedle_kernel::db::{Db, DbError, Lane};
use rusqlite::params;

use crate::sql;

/// Age after which closed, non-undoable library operational rows are pruned.
pub const RETENTION_DAYS: i64 = 180;
/// Milliseconds in one day.
const DAY_MS: i64 = 86_400_000;
/// Maximum rows deleted per background transaction.
const CHUNK_LIMIT: usize = 500;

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
}

impl RetentionReport {
    /// Total rows removed across all tables in this pass.
    pub fn total(&self) -> u64 {
        self.publish_journal
            + self.publish_operations
            + self.operation_jobs
            + self.identification_attempts
    }
}

/// Delete closed, non-undoable operational rows older than [`RETENTION_DAYS`]
/// before `now_ms` (unix ms), in 500-row [`Lane::Background`] chunks. Blocking.
pub fn prune_operational_history(db: &Db, now_ms: i64) -> Result<RetentionReport, DbError> {
    let cutoff_ms = now_ms.saturating_sub(RETENTION_DAYS * DAY_MS);
    let publish_journal = drain_chunks_2(
        db,
        "library.retention.publish_journal",
        sql::PRUNE_PUBLISH_JOURNAL_CHUNK.text(),
        cutoff_ms,
        now_ms,
    )?;
    let publish_operations = drain_chunks_1(
        db,
        "library.retention.publish_operations",
        sql::PRUNE_PUBLISH_OPERATIONS_CHUNK.text(),
        cutoff_ms,
    )?;
    let operation_jobs = drain_chunks_2(
        db,
        "library.retention.operation_jobs",
        sql::PRUNE_OPERATION_JOBS_CHUNK.text(),
        cutoff_ms,
        now_ms,
    )?;
    let identification_attempts = drain_chunks_1(
        db,
        "library.retention.identification_attempts",
        sql::PRUNE_IDENTIFICATION_ATTEMPTS_CHUNK.text(),
        cutoff_ms,
    )?;
    Ok(RetentionReport {
        publish_journal,
        publish_operations,
        operation_jobs,
        identification_attempts,
    })
}

fn drain_chunks_1(db: &Db, op: &'static str, sql: &str, p1: i64) -> Result<u64, DbError> {
    let mut total = 0u64;
    loop {
        let deleted = db.write_blocking(Lane::Background, op, |tx| {
            Ok::<_, DbError>(tx.prepare_cached(sql)?.execute(params![p1])?)
        })?;
        total += deleted as u64;
        if deleted < CHUNK_LIMIT {
            return Ok(total);
        }
    }
}

fn drain_chunks_2(db: &Db, op: &'static str, sql: &str, p1: i64, p2: i64) -> Result<u64, DbError> {
    let mut total = 0u64;
    loop {
        let deleted = db.write_blocking(Lane::Background, op, |tx| {
            Ok::<_, DbError>(tx.prepare_cached(sql)?.execute(params![p1, p2])?)
        })?;
        total += deleted as u64;
        if deleted < CHUNK_LIMIT {
            return Ok(total);
        }
    }
}
