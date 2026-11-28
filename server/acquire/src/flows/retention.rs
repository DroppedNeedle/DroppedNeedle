//! Daily operational retention sweeps for closed acquire history tables.
//!
//! Prunes terminal, non-held rows older than [`RETENTION_DAYS`] plus any
//! orphaned `complete` download attempts, in bounded 500-row
//! [`Lane::Background`] chunks.

use droppedneedle_kernel::db::{DbError, Lane};
use rusqlite::params;

use super::sql;
use crate::db::AcquireDb;
use crate::downloads::sql::PRUNE_ORPHANED_COMPLETE_ATTEMPTS_CHUNK;

/// Age after which closed acquire feed and drop-import history is pruned.
pub const RETENTION_DAYS: i64 = 180;
/// Milliseconds in one day.
const DAY_MS: i64 = 86_400_000;
/// Maximum rows deleted per background transaction.
const CHUNK_LIMIT: usize = 500;

/// Counts removed by one acquire operational retention pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AcquireRetention {
    /// Orphaned `complete` download attempts removed.
    pub orphaned_download_attempts: u64,
    /// Old new-release feed rows removed.
    pub new_release_feed: u64,
    /// Old terminal drop-import jobs removed (cascading their items).
    pub drop_import_jobs: u64,
}

/// Delete orphaned `complete` download attempts and closed acquire operational
/// history older than [`RETENTION_DAYS`] before `now_secs` (unix seconds), in
/// 500-row [`Lane::Background`] chunks.
pub async fn prune_operational_history(
    db: &AcquireDb,
    now_secs: i64,
) -> Result<AcquireRetention, DbError> {
    let now_ms = now_secs.saturating_mul(1_000);
    let cutoff_ms = now_ms.saturating_sub(RETENTION_DAYS * DAY_MS);
    let orphaned_download_attempts = drain_chunks_no_params(
        db,
        "acquire.retention.download_attempts",
        PRUNE_ORPHANED_COMPLETE_ATTEMPTS_CHUNK.text(),
    )
    .await?;
    let new_release_feed = drain_chunks_ms(
        db,
        "acquire.retention.new_release_feed",
        sql::PRUNE_NEW_RELEASE_FEED_CHUNK.text(),
        cutoff_ms,
    )
    .await?;
    let drop_import_jobs = drain_chunks_ms(
        db,
        "acquire.retention.drop_import_jobs",
        sql::PRUNE_DROP_IMPORT_JOBS_CHUNK.text(),
        cutoff_ms,
    )
    .await?;
    Ok(AcquireRetention {
        orphaned_download_attempts,
        new_release_feed,
        drop_import_jobs,
    })
}

async fn drain_chunks_no_params(
    db: &AcquireDb,
    op: &'static str,
    sql: &'static str,
) -> Result<u64, DbError> {
    let mut total = 0u64;
    loop {
        let deleted = db
            .db()
            .write(Lane::Background, op, move |tx| {
                Ok::<_, DbError>(tx.prepare_cached(sql)?.execute([])?)
            })
            .await?;
        total += deleted as u64;
        if deleted < CHUNK_LIMIT {
            return Ok(total);
        }
    }
}

async fn drain_chunks_ms(
    db: &AcquireDb,
    op: &'static str,
    sql: &'static str,
    cutoff_ms: i64,
) -> Result<u64, DbError> {
    let mut total = 0u64;
    loop {
        let deleted = db
            .db()
            .write(Lane::Background, op, move |tx| {
                Ok::<_, DbError>(tx.prepare_cached(sql)?.execute(params![cutoff_ms])?)
            })
            .await?;
        total += deleted as u64;
        if deleted < CHUNK_LIMIT {
            return Ok(total);
        }
    }
}
