//! `search_jobs` rows. Reads go through the reader pool, writes through
//! the writer lane. The candidate list is one JSON document per job
//! (`candidates_blob`), written once when the search finishes.

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::candidates::{Candidate, mark_turned_down};
use super::sql;
use crate::db::{AcquireDb, ms_from_secs_f64 as ms};
use crate::downloads::TaskPlan;
use crate::downloads::queue_rows::Viewer;
use crate::downloads::store::{DownloadStore, NewTask, StoreError, TaskDetails};
use crate::edition::EditionMode;
use crate::requests::waits;
use droppedneedle_kernel::db::{DbError, Lane};

/// Where a search job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    /// The search runs.
    Searching,
    /// A candidate was picked and a download started.
    Matched,
    /// The search finished; candidates can be picked.
    Completed,
    /// The search could not run.
    Failed,
    /// The person cancelled or dismissed it.
    Cancelled,
}

droppedneedle_kernel::spelled!(JobStatus {
    Searching => "searching",
    Matched => "matched",
    Completed => "completed",
    Failed => "failed",
    Cancelled => "cancelled",
});

/// What a job stores besides its columns.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobPayload {
    /// The edition searched for, when known.
    pub release_mbid: Option<String>,
    /// `release_mbid` is the album page's edition, not one asked for: a
    /// pick only prefers it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub release_preferred: bool,
    /// Explicit edition-targeting mode for this search job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edition_mode: Option<EditionMode>,
    /// Tracks on that edition, once read.
    pub tracks_total: Option<usize>,
    /// Stored `DownloadPolicy` revision at the time the search ran, used to
    /// invalidate cached failover candidates after a policy edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_revision: Option<i64>,
    /// Ranked candidates, Soulseek first, then Usenet, then plugins.
    pub candidates: Vec<Candidate>,
}

impl JobPayload {
    /// Decode a stored document. A v2 job stored a bare list in another
    /// shape; it reads as `None` and the job as expired.
    pub fn decode(blob: &str) -> Option<Self> {
        serde_json::from_str(blob).ok()
    }

    /// Resolve this job's edition mode from `edition_mode`, falling back to
    /// legacy `release_preferred` / `release_mbid` presence when absent.
    pub fn edition_mode(&self) -> EditionMode {
        if let Some(mode) = self.edition_mode {
            return mode;
        }
        if self.release_preferred {
            EditionMode::AnyOfGroup
        } else if self
            .release_mbid
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            EditionMode::Pinned
        } else {
            EditionMode::AnyOfGroup
        }
    }

    /// Whether this search job is explicitly pinned to a release MBID.
    pub fn edition_pinned(&self) -> bool {
        self.edition_mode() == EditionMode::Pinned
            && self
                .release_mbid
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    fn encode(&self) -> Result<String, DbError> {
        Ok(serde_json::to_string(self)?)
    }
}

/// One job row.
#[derive(Debug, Clone)]
pub struct JobRow {
    pub id: String,
    pub user_id: String,
    pub artist_name: String,
    pub album_title: String,
    pub year: Option<i32>,
    pub release_group_mbid: Option<String>,
    pub status: JobStatus,
    pub blob: String,
    /// Reason code when the job failed.
    pub error_message: Option<String>,
    /// When the job was made, unix seconds.
    pub created_at: f64,
    /// When the job finished searching, unix seconds.
    pub completed_at: Option<f64>,
    /// When the job row last changed, unix seconds.
    pub updated_at: f64,
}

impl From<sql::StoredJobRow> for JobRow {
    /// Decode one row of `sql::JOB_BY_ID`. An empty release group reads
    /// as none, and a year outside `i32` as unknown.
    fn from(row: sql::StoredJobRow) -> Self {
        Self {
            id: row.id,
            user_id: row.user_id,
            artist_name: row.artist_name,
            album_title: row.album_title,
            year: row.year.and_then(|year| i32::try_from(year).ok()),
            release_group_mbid: row.release_group_mbid.filter(|mbid| !mbid.is_empty()),
            status: row.status,
            blob: row.candidates_blob,
            error_message: row.error_message,
            created_at: crate::db::secs_f64_from_ms(row.created_at.0),
            completed_at: row
                .completed_at
                .map(|millis| crate::db::secs_f64_from_ms(millis.0)),
            updated_at: crate::db::secs_f64_from_ms(row.updated_at.0),
        }
    }
}

/// A new job.
#[derive(Debug, Clone)]
pub struct NewJob {
    pub id: String,
    pub user_id: String,
    pub artist_name: String,
    pub album_title: String,
    pub year: Option<i32>,
    pub release_group_mbid: Option<String>,
    pub release_mbid: Option<String>,
}

/// The download a pick starts.
#[derive(Debug, Clone)]
pub struct PickedTask {
    pub task: NewTask,
    pub details: TaskDetails,
    /// The release the new task only prefers, kept in its plan.
    pub preferred_release: Option<String>,
    pub source: String,
    pub username: Option<String>,
    pub candidate_index: i64,
    /// The person confirmed a candidate outside the quality band: the
    /// task's plan keeps its files whatever their quality.
    pub quality_waived: bool,
    /// Who picked. An admin's pick approves the album for the job's owner.
    pub picker: Viewer,
    /// When the job was made, unix seconds: its owner's own ask when
    /// someone else picks.
    pub searched_at: f64,
}

/// Why a pick was refused inside its transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickRefusal {
    /// The job is no longer open for picks; carries its status.
    NotOpen(Option<JobStatus>),
    /// The album is already downloading.
    AlbumBusy,
}

/// What the pick transaction fails with. A refusal rolls back like any
/// other failure, and the caller answers it.
#[derive(Debug, thiserror::Error)]
enum PickError {
    #[error("pick refused: {0:?}")]
    Refused(PickRefusal),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for PickError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

/// A download-store failure inside a job write. The text goes to the log.
fn store_failed(operation: &str, error: StoreError) -> DbError {
    DbError::WriteFailed {
        operation: operation.to_owned(),
        cause: error.to_string(),
    }
}

/// Make `release` the preferred edition of a task that only prefers one:
/// the edition the copy a review took holds whole, so the landing checks
/// it first and still accepts another edition of the album. A release in
/// the task's details or a pin in its plan stands, and so does a plan for
/// a library copy. The tracklist is read again for the new edition.
fn prefer_edition(
    store: &DownloadStore<'_>,
    task_id: &str,
    release: &str,
    at: f64,
) -> Result<(), StoreError> {
    let asked_release = store.task_details(task_id)?.release_mbid;
    let asked = asked_release
        .as_deref()
        .is_some_and(|release| !release.trim().is_empty());
    let mut plan = store.task_plan(task_id)?;
    let pinned = plan.edition_mode(asked_release.as_deref()) == EditionMode::Pinned;
    if asked || pinned || plan.planned_album.is_some() || plan.is_for(release) {
        return Ok(());
    }
    plan.release_mbid = Some(release.to_ascii_lowercase());
    plan.redirected_from = None;
    plan.expected_tracks = Vec::new();
    plan.barcode = None;
    plan.edition_mode = Some(EditionMode::AnyOfGroup);
    plan.release_preferred = true;
    store.set_task_plan(task_id, &plan, at)
}

/// Mark the candidates a landing turned down for the job's album before
/// (see [`mark_turned_down`]), in the write that stores them.
fn mark_turned_down_copies(
    conn: &rusqlite::Connection,
    group: Option<&str>,
    payload: &mut JobPayload,
) -> Result<(), DbError> {
    let Some(group) = group.filter(|group| !group.is_empty()) else {
        return Ok(());
    };
    let turned_down = DownloadStore::new(conn)
        .album_rejected_copies_filtered(group, crate::downloads::store::RejectedCopiesFilter::all())
        .map_err(|error| store_failed("search_jobs.turned_down", error))?;
    mark_turned_down(&mut payload.candidates, &turned_down);
    Ok(())
}

/// What the automatic downloader decided about its search.
#[derive(Debug, Clone)]
pub enum ReviewOutcome {
    /// Take this candidate: `(index, source, username)`.
    Take(i64, String, Option<String>),
    /// Wait for a pick.
    Park,
}

/// How long an unpicked job is kept after it last changed: a week.
pub const PRUNE_AFTER_SECONDS: f64 = 7.0 * 86_400.0;

/// Queue the new download a pick starts.
fn start_picked(store: &DownloadStore<'_>, picked: &PickedTask, at: f64) -> Result<(), StoreError> {
    let id = &picked.task.id;
    store.insert_task(&picked.task, at)?;
    store.set_task_details(id, &picked.details, at)?;
    if let Some(release) = picked.preferred_release.clone() {
        let plan = TaskPlan {
            release_mbid: Some(release),
            edition_mode: Some(EditionMode::AnyOfGroup),
            release_preferred: true,
            ..TaskPlan::default()
        };
        store.set_task_plan(id, &plan, at)?;
    }
    Ok(())
}

/// Search jobs over the acquisition database.
#[derive(Clone)]
pub struct JobStore {
    db: AcquireDb,
}

impl JobStore {
    pub fn new(db: AcquireDb) -> Self {
        Self { db }
    }

    /// The database handle (for the wanted store).
    pub fn db(&self) -> &AcquireDb {
        &self.db
    }

    /// Insert a job in `searching`.
    pub async fn insert(&self, job: NewJob) -> Result<(), String> {
        let mode = if job
            .release_mbid
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            EditionMode::Pinned
        } else {
            EditionMode::AnyOfGroup
        };
        let payload = JobPayload {
            release_mbid: job.release_mbid.clone(),
            edition_mode: Some(mode),
            release_preferred: mode == EditionMode::AnyOfGroup,
            ..JobPayload::default()
        };
        let clock = self.db.clock().clone();
        self.db
            .write("search_jobs.insert", move |tx| {
                let at = crate::db::unix_secs_f64(clock.as_ref());
                tx.execute(
                    sql::INSERT_JOB.text(),
                    params![
                        job.id,
                        job.user_id,
                        job.artist_name,
                        job.album_title,
                        job.year,
                        job.release_group_mbid,
                        format!("{} - {}", job.artist_name, job.album_title),
                        JobStatus::Searching,
                        payload.encode()?,
                        ms(at),
                    ],
                )?;
                Ok(())
            })
            .await
            .map_err(|error| error.to_string())
    }

    /// One job.
    pub async fn get(&self, job_id: &str) -> Result<Option<JobRow>, String> {
        let job_id = job_id.to_owned();
        self.read("search_jobs.get", move |conn| {
            conn.query_row(
                sql::JOB_BY_ID.text(),
                params![job_id],
                sql::StoredJobRow::read,
            )
            .optional()
            .map(|row| row.map(JobRow::from))
        })
        .await
    }

    /// The download a pick started from this job, if any.
    pub async fn picked_task(&self, job_id: &str) -> Result<Option<String>, String> {
        let job_id = job_id.to_owned();
        self.read("search_jobs.picked_task", move |conn| {
            conn.query_row(sql::PICKED_TASK.text(), params![job_id], |row| row.get(0))
                .optional()
        })
        .await
    }

    /// One read on the read pool. The text goes to the log.
    async fn read<R, F>(&self, name: &'static str, op: F) -> Result<R, String>
    where
        F: FnOnce(&rusqlite::Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.db
            .db()
            .read(name, move |conn| op(conn).map_err(DbError::from))
            .await
            .map_err(|error| error.to_string())
    }

    /// Store the outcome of a search that is still running, its candidates
    /// turned down before for the album marked. Answers false when the job
    /// moved meanwhile (cancelled), so nothing is overwritten.
    pub async fn finish(
        &self,
        job_id: &str,
        status: JobStatus,
        mut payload: JobPayload,
        reason: Option<&'static str>,
    ) -> Result<bool, String> {
        let job_id = job_id.to_owned();
        let clock = self.db.clock().clone();
        self.db
            .write_background("search_jobs.finish", move |tx| {
                let at = crate::db::unix_secs_f64(clock.as_ref());
                let group: Option<String> = tx
                    .query_row(sql::JOB_GROUP.text(), params![job_id], |row| row.get(0))
                    .optional()?
                    .flatten();
                mark_turned_down_copies(tx, group.as_deref(), &mut payload)?;
                let changed = tx.execute(
                    sql::FINISH_JOB.text(),
                    params![
                        job_id,
                        status,
                        payload.encode()?,
                        reason,
                        ms(at),
                        JobStatus::Searching
                    ],
                )?;
                Ok(changed > 0)
            })
            .await
            .map_err(|error| error.to_string())
    }

    /// Record the automatic downloader's search for one queued task, in
    /// one transaction: the finished job with its candidates, then either
    /// the taken candidate linked to the task (the job reads `matched`) or
    /// the task parked on the job until someone picks. Answers false, and
    /// writes nothing, when the task is no longer queued and unlinked
    /// (cancelled or picked meanwhile). A look again at a task parked on
    /// job `replaces` needs it still parked there, and closes that job, so
    /// a pick from its list never names a candidate of the new one.
    pub async fn record_review(
        &self,
        job: NewJob,
        mut payload: JobPayload,
        task_id: &str,
        outcome: ReviewOutcome,
        replaces: Option<&str>,
    ) -> Result<bool, String> {
        let task_id = task_id.to_owned();
        let replaces = replaces.map(str::to_owned);
        let clock = self.db.clock().clone();
        self.db
            .write("search_jobs.review", move |tx| {
                let at = crate::db::unix_secs_f64(clock.as_ref());
                let open: bool = match &replaces {
                    None => {
                        tx.query_row(sql::TASK_OPEN_FOR_REVIEW.text(), params![task_id], |row| {
                            row.get(0)
                        })?
                    }
                    Some(old) => {
                        tx.query_row(sql::TASK_PARKED_ON.text(), params![task_id, old], |row| {
                            row.get(0)
                        })?
                    }
                };
                if !open {
                    return Ok(false);
                }
                if let Some(old) = &replaces {
                    tx.execute(
                        sql::SET_JOB_STATUS.text(),
                        params![old, JobStatus::Cancelled, ms(at)],
                    )?;
                }
                mark_turned_down_copies(tx, job.release_group_mbid.as_deref(), &mut payload)?;
                let status = match outcome {
                    ReviewOutcome::Take(..) => JobStatus::Matched,
                    ReviewOutcome::Park => JobStatus::Completed,
                };
                tx.execute(
                    sql::INSERT_REVIEWED_JOB.text(),
                    params![
                        job.id,
                        job.user_id,
                        job.artist_name,
                        job.album_title,
                        job.year,
                        job.release_group_mbid,
                        format!("{} - {}", job.artist_name, job.album_title),
                        status,
                        payload.encode()?,
                        ms(at),
                    ],
                )?;
                match outcome {
                    ReviewOutcome::Take(index, source, username) => {
                        let store = DownloadStore::new(tx);
                        store
                            .link_candidate(
                                &task_id,
                                &source,
                                username.as_deref(),
                                &job.id,
                                index,
                                false,
                                at,
                            )
                            .map_err(|error| store_failed("search_jobs.review", error))?;
                        if let Some(release) = payload
                            .release_mbid
                            .as_deref()
                            .filter(|_| payload.edition_mode() == EditionMode::AnyOfGroup)
                        {
                            prefer_edition(&store, &task_id, release, at)
                                .map_err(|error| store_failed("search_jobs.review", error))?;
                        }
                    }
                    ReviewOutcome::Park => {
                        tx.execute(sql::PARK_TASK.text(), params![task_id, job.id, ms(at)])?;
                    }
                }
                Ok(true)
            })
            .await
            .map_err(|error| error.to_string())
    }

    /// Note a look again at a task parked on job `job_id` that keeps it
    /// there with that job's list: the next look waits from now. Writes
    /// nothing once the task left the job (picked, cancelled or looked at
    /// again meanwhile).
    pub async fn keep_parked(&self, task_id: &str, job_id: &str) -> Result<(), String> {
        let task_id = task_id.to_owned();
        let job_id = job_id.to_owned();
        let clock = self.db.clock().clone();
        self.db
            .write_background("search_jobs.keep_parked", move |tx| {
                let at = crate::db::unix_secs_f64(clock.as_ref());
                tx.execute(sql::TOUCH_PARKED.text(), params![task_id, job_id, ms(at)])?;
                Ok(())
            })
            .await
            .map_err(|error| error.to_string())
    }

    /// Close a job (cancel or dismiss): it moves to `cancelled` from
    /// searching, completed or failed, and a download parked on it waiting
    /// for a pick is cancelled with it, so it never waits forever. Answers
    /// whether the job moved.
    pub async fn close(&self, job_id: &str) -> Result<bool, String> {
        let job_id = job_id.to_owned();
        let clock = self.db.clock().clone();
        self.db
            .write("search_jobs.close", move |tx| {
                let at = crate::db::unix_secs_f64(clock.as_ref());
                let moved = tx.execute(
                    sql::CLOSE_JOB.text(),
                    params![
                        job_id,
                        JobStatus::Cancelled,
                        ms(at),
                        JobStatus::Searching,
                        JobStatus::Completed,
                        JobStatus::Failed
                    ],
                )?;
                let parked: Option<String> = tx
                    .query_row(sql::PARKED_TASK.text(), params![job_id], |row| row.get(0))
                    .optional()?;
                if let Some(task_id) = parked {
                    let store = DownloadStore::new(tx);
                    store
                        .get_task(&task_id)
                        .and_then(|task| {
                            store.cancel_task(&task_id, at)?;
                            task.map_or(Ok(()), |task| waits::end_for_owner(&store, &task))
                        })
                        .map_err(|error| store_failed("search_jobs.close", error))?;
                }
                Ok(moved > 0)
            })
            .await
            .map_err(|error| error.to_string())
    }

    /// Move a job to `to` when its status is one of `from`. Answers
    /// whether it moved.
    pub async fn transition(
        &self,
        job_id: &str,
        to: JobStatus,
        from: &'static [JobStatus],
        reason: Option<&'static str>,
    ) -> Result<bool, String> {
        let job_id = job_id.to_owned();
        let clock = self.db.clock().clone();
        self.db
            .write("search_jobs.transition", move |tx| {
                let at = crate::db::unix_secs_f64(clock.as_ref());
                let mut moved = 0;
                for status in from {
                    moved += tx.execute(
                        sql::TRANSITION_JOB.text(),
                        params![job_id, to, reason, ms(at), status],
                    )?;
                }
                Ok(moved > 0)
            })
            .await
            .map_err(|error| error.to_string())
    }

    /// Delete jobs nobody needs any more: unpicked ones (searching,
    /// completed, failed, cancelled) last touched more than
    /// [`PRUNE_AFTER_SECONDS`] before `now`, and picked ones whose download
    /// finished or was removed. A job a download is parked on stays for as
    /// long as the download waits. A picked task that outlives its job just
    /// searches as usual on failover. Answers how many rows went.
    pub async fn prune(&self, now: f64) -> Result<u64, String> {
        let cutoff = now - PRUNE_AFTER_SECONDS;
        self.db
            .write_background("search_jobs.prune", move |tx| {
                let stale = tx.execute(
                    sql::PRUNE_STALE.text(),
                    params![
                        JobStatus::Searching,
                        JobStatus::Completed,
                        JobStatus::Failed,
                        JobStatus::Cancelled,
                        ms(cutoff)
                    ],
                )?;
                let picked = tx.execute(sql::PRUNE_PICKED.text(), params![JobStatus::Matched])?;
                Ok(u64::try_from(stale + picked).unwrap_or(u64::MAX))
            })
            .await
            .map_err(|error| error.to_string())
    }

    /// Start the picked download in one transaction: the job must still be
    /// `completed`. A download parked on this job waiting for a pick is
    /// linked to the candidate and resumes; otherwise no download of the
    /// album may be running and a new task is queued, linked to the
    /// candidate. The job becomes `matched`, and its owner waits for the
    /// album ([`waits::ask_for_owner`]). A quality waiver is set on the
    /// task's plan in the same transaction, changing nothing else in it.
    /// Answers the task's id.
    pub async fn pick(
        &self,
        job_id: &str,
        picked: PickedTask,
    ) -> Result<Result<String, PickRefusal>, String> {
        let job_id = job_id.to_owned();
        let clock = self.db.clock().clone();
        let outcome = self
            .db
            .db()
            .write(Lane::Foreground, "search_jobs.pick", move |tx| {
                let at = crate::db::unix_secs_f64(clock.as_ref());
                let status: Option<JobStatus> = tx
                    .query_row(sql::JOB_STATUS.text(), params![job_id], |row| row.get(0))
                    .optional()?;
                if status != Some(JobStatus::Completed) {
                    return Err(PickError::Refused(PickRefusal::NotOpen(status)));
                }
                let parked: Option<String> = tx
                    .query_row(sql::PARKED_TASK.text(), params![job_id], |row| row.get(0))
                    .optional()?;
                let store = DownloadStore::new(tx);
                let store_error = |error| PickError::Db(store_failed("search_jobs.pick", error));
                let task_id = match parked {
                    Some(task_id) => task_id,
                    None => {
                        if !picked.task.release_group_mbid.is_empty()
                            && store
                                .newest_active_for_album(&picked.task.release_group_mbid)
                                .map_err(store_error)?
                                .is_some()
                        {
                            return Err(PickError::Refused(PickRefusal::AlbumBusy));
                        }
                        start_picked(&store, &picked, at).map_err(store_error)?;
                        picked.task.id.clone()
                    }
                };
                store
                    .link_candidate(
                        &task_id,
                        &picked.source,
                        picked.username.as_deref(),
                        &job_id,
                        picked.candidate_index,
                        true,
                        at,
                    )
                    .map_err(store_error)?;
                let loaded_plan = if picked.quality_waived {
                    let mut plan = store.task_plan(&task_id).map_err(store_error)?;
                    plan.quality_waived = true;
                    store
                        .set_task_plan(&task_id, &plan, at)
                        .map_err(store_error)?;
                    Some(plan)
                } else {
                    None
                };
                if let Some(task) = store.get_task(&task_id).map_err(store_error)? {
                    let since = ms(task.created_at.min(picked.searched_at));
                    waits::ask_for_owner(
                        &store,
                        &task,
                        loaded_plan.as_ref(),
                        &picked.picker,
                        ms(at),
                        since,
                    )
                    .map_err(store_error)?;
                }
                tx.execute(
                    sql::SET_JOB_STATUS.text(),
                    params![job_id, JobStatus::Matched, ms(at)],
                )?;
                Ok(task_id)
            })
            .await;
        match outcome {
            Ok(task_id) => Ok(Ok(task_id)),
            Err(PickError::Refused(refusal)) => Ok(Err(refusal)),
            Err(PickError::Db(error)) => Err(error.to_string()),
        }
    }
}
