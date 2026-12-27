//! The job that converges a person's rated copies when they turn rating
//! sharing on.
//!
//! One job per switch-on, keyed by person and `enabled_at`. It reads the
//! verified recordings the person rated a copy of, then converges them 500
//! at a time; each chunk writes only while that same switch-on is still in
//! place, so a switch-off or a quick off and on leaves the rest a no-op.
//! Every committed prefix is a valid state, and running it twice changes
//! nothing more.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use droppedneedle_kernel::db::{CancelFlag, ChunkedError};
use droppedneedle_kernel::jobs::queue::{
    JobCtx, JobError, JobHandler, JobKind, JobQueue, KindSpec, Outcome, PAYLOAD_INVALID,
};

use super::sql;
use crate::collections::db::StoreError;
use crate::collections::state::CollectionsState;

/// The converge job kind.
pub const SHARE: JobKind = JobKind::new("ratings.share");

/// Tries before a job is failed for good.
const ATTEMPTS: u32 = 5;

/// How converge jobs run: reads and chunked writes on this database, no
/// outside call, so a few tries a minute apart are enough.
pub const SPEC: KindSpec = KindSpec::new(SHARE)
    .max_attempts(ATTEMPTS)
    .backoff(Duration::from_secs(60), Duration::from_secs(3600))
    .run_timeout(Duration::from_secs(10 * 60))
    .keep_done(Duration::from_secs(2 * 24 * 3600))
    .keep_failed(Duration::from_secs(7 * 24 * 3600));

/// Recordings converged per write.
const CHUNK_RECORDINGS: usize = 500;

/// What one converge job carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareJob {
    /// The person who turned sharing on.
    pub user_id: String,
    /// When they did, ms: the job does nothing once sharing is off or was
    /// turned on again since.
    pub enabled_at: i64,
}

/// The job key of one switch-on.
pub fn share_key(user_id: &str, enabled_at: i64) -> String {
    format!("{user_id}:{enabled_at}")
}

/// Queue the converge of the switch-on at `enabled_at`, on the caller's
/// transaction.
pub(crate) fn queue_share(
    queue: &JobQueue,
    tx: &Transaction,
    user_id: &str,
    enabled_at: i64,
) -> Result<(), JobError> {
    let job = ShareJob {
        user_id: user_id.to_owned(),
        enabled_at,
    };
    queue.enqueue(tx, SHARE, &share_key(user_id, enabled_at), &job)?;
    Ok(())
}

/// Runs converge jobs.
#[derive(Clone)]
pub struct ShareJobs {
    state: CollectionsState,
}

impl ShareJobs {
    /// The handler over the collections state.
    pub fn new(state: CollectionsState) -> Arc<Self> {
        Arc::new(Self { state })
    }
}

impl JobHandler for ShareJobs {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let state = self.state.clone();
        Box::pin(async move {
            let Ok(share) = job.payload::<ShareJob>() else {
                return Outcome::Fail {
                    code: PAYLOAD_INVALID,
                };
            };
            // The job's token trips the chunked write's flag, so a stop
            // ends it at a chunk boundary.
            let stop = CancelFlag::default();
            let write = converge(&state, &share, &stop);
            tokio::pin!(write);
            let converged = tokio::select! {
                converged = &mut write => converged,
                () = job.token().cancelled() => {
                    stop.cancel();
                    write.await
                }
            };
            match converged {
                // Every chunk is idempotent and guarded by enabled_at, so
                // finishing outside the last chunk's transaction is safe.
                Ok(()) => Outcome::Done,
                // Back in the queue: a later run picks up where the stale
                // check and the chunk guard let it.
                Err(ChunkedError::Cancelled { .. })
                | Err(ChunkedError::Failed {
                    error: StoreError::Busy(_),
                    ..
                }) => Outcome::Busy,
                Err(ChunkedError::Failed { rows, error }) => {
                    let attempt = job.attempt();
                    if attempt >= ATTEMPTS {
                        tracing::warn!(%error, rows, attempt, "rated copies not converged; giving up");
                    } else {
                        tracing::warn!(%error, rows, attempt, "rated copies not converged; trying again");
                    }
                    Outcome::Retry {
                        code: "RATING_SHARE_FAILED",
                        at: None,
                    }
                }
            }
        })
    }
}

/// Converge every verified recording the job's person rated a copy of,
/// while the sharing they turned on at its `enabled_at` stays on. `stop`
/// ends it at a chunk boundary.
pub async fn converge(
    state: &CollectionsState,
    job: &ShareJob,
    stop: &CancelFlag,
) -> Result<(), ChunkedError<StoreError>> {
    let failed = |error| ChunkedError::Failed { rows: 0, error };
    let (user_id, enabled_at) = (job.user_id.clone(), job.enabled_at);
    let user = user_id.clone();
    let since = state
        .db
        .read("ratings.share.since", move |conn| {
            Ok(conn
                .query_row(sql::SHARING_SINCE.text(), [&user], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?)
        })
        .await
        .map_err(failed)?;
    if since != Some(enabled_at) {
        return Ok(());
    }
    let user = user_id.clone();
    let recordings = state
        .db
        .read_long("ratings.share.recordings", move |conn| {
            let recordings = conn
                .prepare_cached(sql::RATED_RECORDINGS.text())?
                .query_map([&user], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(recordings)
        })
        .await
        .map_err(failed)?;
    state
        .db
        .database()
        .write_chunked(
            "ratings.share.converge",
            recordings,
            CHUNK_RECORDINGS,
            stop,
            move |chunk: &[String], tx: &Transaction| {
                let listed = serde_json::json!(chunk).to_string();
                tx.execute(
                    sql::CONVERGE_CHUNK.text(),
                    params![user_id, listed, enabled_at],
                )?;
                Ok::<_, StoreError>(())
            },
        )
        .await?;
    Ok(())
}
