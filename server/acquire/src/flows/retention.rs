//! Daily operational retention sweeps for closed acquire history tables.
//!
//! Pre-reads candidate primary keys on `read_long_async` and skips the writer
//! lane completely when zero candidates exist, then deletes eligible rows by
//! primary key in bounded 500-row [`Lane::Background`] chunks while
//! re-verifying every eligibility guard.

use droppedneedle_kernel::db::{DbError, Lane};
use rusqlite::params;

use super::sql;
use crate::db::AcquireDb;
use crate::downloads::sql::{
    DELETE_ORPHANED_COMPLETE_ATTEMPTS_BY_IDS, ORPHANED_COMPLETE_ATTEMPT_CANDIDATES,
};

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
/// 500-row [`Lane::Background`] chunks. Takes zero writer locks when nothing
/// qualifies.
pub async fn prune_operational_history(
    db: &AcquireDb,
    now_secs: i64,
) -> Result<AcquireRetention, DbError> {
    let now_ms = now_secs.saturating_mul(1_000);
    let cutoff_ms = now_ms.saturating_sub(RETENTION_DAYS * DAY_MS);
    let orphaned_download_attempts = prune_by_ids(
        db,
        "acquire.retention.download_attempts.candidates",
        "acquire.retention.download_attempts",
        |conn| {
            conn.prepare_cached(ORPHANED_COMPLETE_ATTEMPT_CANDIDATES.text())?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect()
        },
        |tx, ids_json| {
            tx.prepare_cached(DELETE_ORPHANED_COMPLETE_ATTEMPTS_BY_IDS.text())?
                .execute(params![ids_json])
        },
    )
    .await?;
    let today = crate::requests::service::today_utc(now_secs);
    let today_read = today.clone();
    let new_release_feed = prune_by_ids(
        db,
        "acquire.retention.new_release_feed.candidates",
        "acquire.retention.new_release_feed",
        move |conn| {
            conn.prepare_cached(sql::NEW_RELEASE_FEED_CANDIDATES.text())?
                .query_map(params![cutoff_ms, &today_read], |row| {
                    row.get::<_, String>(0)
                })?
                .collect()
        },
        move |tx, ids_json| {
            tx.prepare_cached(sql::DELETE_NEW_RELEASE_FEED_BY_IDS.text())?
                .execute(params![ids_json, cutoff_ms, &today])
        },
    )
    .await?;
    let drop_import_jobs = prune_by_ids(
        db,
        "acquire.retention.drop_import_jobs.candidates",
        "acquire.retention.drop_import_jobs",
        move |conn| {
            conn.prepare_cached(sql::DROP_IMPORT_JOB_CANDIDATES.text())?
                .query_map(params![cutoff_ms], |row| row.get::<_, String>(0))?
                .collect()
        },
        move |tx, ids_json| {
            tx.prepare_cached(sql::DELETE_DROP_IMPORT_JOBS_BY_IDS.text())?
                .execute(params![ids_json, cutoff_ms])
        },
    )
    .await?;
    Ok(AcquireRetention {
        orphaned_download_attempts,
        new_release_feed,
        drop_import_jobs,
    })
}

async fn prune_by_ids<R, W>(
    db: &AcquireDb,
    read_op: &'static str,
    write_op: &'static str,
    read_candidates: R,
    delete_by_ids: W,
) -> Result<u64, DbError>
where
    R: Fn(&rusqlite::Connection) -> rusqlite::Result<Vec<String>> + Clone + Send + 'static,
    W: Fn(&rusqlite::Transaction<'_>, &str) -> rusqlite::Result<usize> + Clone + Send + 'static,
{
    let mut total = 0u64;
    loop {
        let read_fn = read_candidates.clone();
        let ids = db
            .db()
            .read_long_async(read_op, move |conn| Ok::<_, DbError>(read_fn(conn)?))
            .await?;
        if ids.is_empty() {
            return Ok(total);
        }
        let fetched = ids.len();
        let ids_json = serde_json::to_string(&ids).map_err(|error| {
            DbError::from(rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
        })?;
        let delete_fn = delete_by_ids.clone();
        let deleted = db
            .db()
            .write(Lane::Background, write_op, move |tx| {
                Ok::<_, DbError>(delete_fn(tx, &ids_json)?)
            })
            .await?;
        total += deleted as u64;
        if fetched < CHUNK_LIMIT || deleted == 0 {
            return Ok(total);
        }
    }
}
