//! Acquisition's side of an album removal (download cleanup plus the
//! wanted follow-up), run as the library's `library.album_removed`
//! job, which the removal queues in its own commit: the album's failed
//! downloads stop retrying, its held downloads are discarded with their
//! copies, its blocklist entries go, and its wanted watch stops or rearms.
//! Uploads waiting in the held list are not touched.
//!
//! Safe to run again: only rows made at or before the removal are
//! touched, so a request made since keeps its task, held files and watch.
//! The entries holding the album's copies are claimed first, as a
//! person's action claims one, so an entry a person is acting on is left
//! to that action and nobody takes one up while its copies go. Only then
//! are the copies deleted, and the one write that finishes the job
//! discards the rows whose copies are gone and gives the entries back: a
//! copy that could not be deleted keeps its row, still listed. A run that
//! stops after the claim leaves the entries claimed until the next start
//! gives them back. While any of the album's entries is in use (a
//! person's action, or a claim a stopped run left), the job does what it
//! can and runs again later, so their copies go once they are free. Its
//! tries last a few hours: an entry in use for longer keeps its copy listed
//! until the 90-day prune or a person's discard.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::jobs::queue::{
    JobCtx, JobError, JobHandler, KindSpec, Outcome, PAYLOAD_INVALID,
};
use droppedneedle_library::removal::{ALBUM_REMOVED, AlbumRemovedJob};

use super::downloads::store::{DownloadStore, StoreError};
use super::held::store::HeldRows;
use super::requests::sqlite::{rearm_after_removal, stop_after_removal};

/// How the clean-up runs: the queue's defaults, with enough tries that an
/// entry a person is acting on is waited out (about five hours of
/// backoff) rather than left to the held list's 90-day prune.
pub const SPEC: KindSpec = KindSpec::new(ALBUM_REMOVED).max_attempts(12);

/// A clean-up write that did not finish.
const CLEANUP_FAILED: &str = "CLEANUP_FAILED";
/// Some of the album's held entries were in use, so their copies wait.
const ENTRIES_IN_USE: &str = "HELD_ENTRIES_IN_USE";
/// Maximum failed/partial tasks cancelled per background write transaction.
const PURGE_TASK_CHUNK: usize = 500;

/// Cleans up download and wanted state for removed albums.
pub struct AcquireAlbumCleanup {
    db: Db,
    clock: Arc<dyn Clock>,
    held_dir: PathBuf,
}

impl AcquireAlbumCleanup {
    /// Cleanup over the download journal and the wanted watches the
    /// acquisition bundle is built on.
    pub fn new(stores: &super::wiring::AcquireStores) -> Self {
        Self {
            db: stores.db.db().clone(),
            clock: stores.db.clock().clone(),
            held_dir: stores.folders.held.clone(),
        }
    }
}

/// What the clean-up's write did.
struct Cleaned {
    retries_cancelled: usize,
    held_removed: usize,
    wanted_changed: bool,
}

/// How a clean-up run ended.
enum Finished {
    Done,
    /// Entries in use were left; the job runs again.
    EntriesInUse,
}

#[derive(Debug, thiserror::Error)]
enum CleanupError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Job(#[from] JobError),
}

impl From<rusqlite::Error> for CleanupError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(DbError::from(error))
    }
}

impl CleanupError {
    fn is_busy(&self) -> bool {
        match self {
            Self::Db(error) => matches!(error, DbError::Busy { .. } | DbError::LaneClosed),
            Self::Job(error) => error.is_busy(),
            Self::Store(_) => false,
        }
    }
}

impl JobHandler for AcquireAlbumCleanup {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let db = self.db.clone();
        let clock = self.clock.clone();
        let held_dir = self.held_dir.clone();
        Box::pin(async move {
            let Ok(removed) = job.payload::<AlbumRemovedJob>() else {
                return Outcome::Fail {
                    code: PAYLOAD_INVALID,
                };
            };
            match clean_up(&db, clock, &held_dir, job, &removed).await {
                Ok(Finished::Done) => Outcome::Done,
                Ok(Finished::EntriesInUse) => Outcome::Retry {
                    code: ENTRIES_IN_USE,
                    at: None,
                },
                Err(error) if error.is_busy() => Outcome::Busy,
                Err(error) => {
                    tracing::warn!(%error, "clean-up after an album removal did not finish");
                    Outcome::Retry {
                        code: CLEANUP_FAILED,
                        at: None,
                    }
                }
            }
        })
    }
}

async fn clean_up(
    db: &Db,
    clock: Arc<dyn Clock>,
    held_dir: &std::path::Path,
    job: JobCtx,
    removed: &AlbumRemovedJob,
) -> Result<Finished, CleanupError> {
    let clock_back = clock.clone();
    let group_read = removed.release_group_mbid.clone();
    let removed_at = removed.removed_at;
    let mut candidate_ids: Vec<String> = db
        .read_long_async("downloads.removed_album_tasks", move |conn| {
            Ok::<_, CleanupError>(
                DownloadStore::new(conn).purge_album_task_ids(&group_read, removed_at)?,
            )
        })
        .await?;
    let tail_len = if candidate_ids.is_empty() {
        0
    } else {
        ((candidate_ids.len() - 1) % PURGE_TASK_CHUNK) + 1
    };
    let tail_ids = candidate_ids.split_off(candidate_ids.len() - tail_len);
    let leading_ids = candidate_ids;

    let group = removed.release_group_mbid.clone();
    let before = crate::db::ms_from_secs_f64(removed.removed_at);
    let claim = db
        .write(
            Lane::Background,
            "downloads.removed_album_claim",
            move |tx| Ok::<_, CleanupError>(HeldRows::new(tx).claim_removed_album(&group, before)?),
        )
        .await?;
    let (claimed, held, in_use) = (claim.claimed, claim.files, claim.in_use);
    let given_back = claimed.clone();
    let cleaned: Result<Cleaned, CleanupError> = async {
        let mut gone: Vec<i64> = Vec::with_capacity(held.len());
        for (file, _, path) in &held {
            if super::held::remove_copy(held_dir, path).await {
                gone.push(*file);
            }
        }
        let mut leading_cancelled = 0usize;
        for chunk in leading_ids.chunks(PURGE_TASK_CHUNK) {
            let chunk_ids = chunk.to_vec();
            let chunk_clock = clock.clone();
            leading_cancelled += db
                .write(
                    Lane::Background,
                    "downloads.removed_album_tasks_chunk",
                    move |tx| {
                        let now = crate::db::unix_secs_f64(chunk_clock.as_ref());
                        Ok::<_, CleanupError>(
                            DownloadStore::new(tx)
                                .cancel_purged_tasks(&chunk_ids, removed_at, now)?,
                        )
                    },
                )
                .await?;
        }
        let job_removed = removed.clone();
        let mut final_cleaned = db
            .write(Lane::Background, "downloads.removed_album", move |tx| {
                let removed = job_removed;
                let group = removed.release_group_mbid.as_str();
                let now = crate::db::unix_secs_f64(clock.as_ref());
                let purge = DownloadStore::new(tx).purge_album(
                    group,
                    removed.removed_at,
                    &tail_ids,
                    &gone,
                    &claimed,
                    now,
                )?;
                let wanted_changed = if removed.stop_wanted {
                    stop_after_removal(tx, group, removed.removed_at)?
                } else {
                    let album = removed.local_album_id.as_deref();
                    rearm_after_removal(tx, group, album, removed.removed_at, now)?
                };
                // An entry left in use still holds copies: the job stays open
                // to run again for them.
                if in_use == 0 {
                    job.complete(tx)?;
                }
                Ok::<_, CleanupError>(Cleaned {
                    retries_cancelled: purge.retries_cancelled,
                    held_removed: purge.held_removed,
                    wanted_changed,
                })
            })
            .await?;
        final_cleaned.retries_cancelled += leading_cancelled;
        Ok(final_cleaned)
    }
    .await;
    let cleaned = match cleaned {
        Ok(cleaned) => cleaned,
        Err(error) => {
            if !given_back.is_empty() {
                // The next run claims them again; a copy already deleted then
                // reads as gone.
                let now = clock_back.now_ms();
                let released = db
                    .write(
                        Lane::Background,
                        "downloads.removed_album_release",
                        move |tx| {
                            let rows = HeldRows::new(tx);
                            for entry in &given_back {
                                rows.release(*entry, now)?;
                            }
                            Ok::<_, CleanupError>(())
                        },
                    )
                    .await;
                if let Err(released) = released {
                    tracing::warn!(%released, "held entries of a removed album stay claimed until the next start");
                }
            }
            return Err(error);
        }
    };
    tracing::info!(
        release_group_mbid = removed.release_group_mbid,
        retries_cancelled = cleaned.retries_cancelled,
        held_files = cleaned.held_removed,
        wanted_changed = cleaned.wanted_changed,
        entries_in_use = in_use,
        "download state of a removed album cleaned up"
    );
    Ok(if in_use == 0 {
        Finished::Done
    } else {
        Finished::EntriesInUse
    })
}
