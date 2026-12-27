//! The download journal: tasks, attempts, keys, and sweeps on SQLite.
//!
//! The durable store plus the lifecycle bits the orchestrator leans on: task
//! transitions, the attempt journal with revision-CAS and leases, idempotency
//! keys, quarantine rows, held-import retry, the newest-per-target retryable
//! sweep, and the stale-task query. Table shapes mirror the `download_*`
//! tables of the schema baseline.
//!
//! [`DownloadStore`] runs over whatever connection it is given: a writer
//! transaction for writes, a read-pool connection for reads (see
//! [`super::journal::Journal`]). Its statements live in [`super::sql`].

use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::db::statement::ListLen;
use std::cell::RefCell;
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, Row};

use super::plan::TaskPlan;
use super::quarantine::{QUARANTINE_TTL_SECONDS, RejectedCopies};
use super::source_tag::SourceTag;
use super::sql;
use super::state::{AttemptDisposition, AttemptState, TaskStatus};
use crate::db::{ms_from_secs_f64 as ms, secs_f64_from_ms as secs};
use crate::dispatch::DispatchOrigin;
use crate::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
    NotificationSink,
};
use crate::reason::Reason;
use crate::requests::settle::{Fulfilled, SettledTask, on_task_settled, task_request_key};

/// Journal failures: the database's own, or a lifecycle write the journal
/// refuses. A write closure over the journal fails with this type, so a
/// refusal rolls the whole transaction back.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The database failed, or a stored value did not decode.
    #[error("download journal: {0}")]
    Db(#[from] DbError),
    /// Out of a terminal status, or finalizing into a non-terminal one.
    #[error("invalid download transition: {0}")]
    InvalidTransition(String),
    /// A task's stored plan does not decode, or a plan does not encode.
    #[error("download plan of task {task_id}: {detail}")]
    Plan {
        /// The task the plan belongs to.
        task_id: String,
        /// What serde said.
        detail: String,
    },
    /// An attempt's stored landed paths do not decode, or the paths given
    /// do not encode.
    #[error("landed paths of job {job_name}: {detail}")]
    StoredPaths {
        /// The client job the paths belong to.
        job_name: String,
        /// What serde said.
        detail: String,
    },
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(DbError::from(error))
    }
}

/// Task row fields the durable core reads and writes.
#[derive(Debug, Clone)]
pub struct TaskRow {
    /// Task id (`droppedneedle` job prefix source for usenet).
    pub id: String,
    /// Owning user id.
    pub user_id: String,
    /// Artist name the task searches for.
    pub artist_name: String,
    /// Album (or track) title the task searches for.
    pub album_title: String,
    /// Current persisted status.
    pub status: TaskStatus,
    /// Why the task exists.
    pub origin: DispatchOrigin,
    /// `album` or `track`.
    pub download_type: String,
    /// Target release-group MBID.
    pub release_group_mbid: String,
    /// Target recording MBID for track retries.
    pub recording_mbid: Option<String>,
    /// How many retries this task already is.
    pub retry_count: i64,
    /// Selected candidate index, once picked.
    pub candidate_index: Option<i64>,
    /// Progress percent (0-100) the worker last reported.
    pub progress_percent: i64,
    /// Total transfer bytes, once known.
    pub total_size_bytes: Option<i64>,
    /// Bytes transferred so far.
    pub downloaded_bytes: i64,
    /// Picked candidate quality (format label), once picked.
    pub quality_format: Option<String>,
    /// Fetch source: `soulseek`, `usenet`, `deezer` or `plugin:<key>`. A
    /// pick names it, and each attempt moves it to the attempt's source.
    pub source: String,
    /// Download client that owns the transfer (`slskd`, `sabnzbd`).
    pub download_client: String,
    /// The Soulseek peer of the copy the task fetches: the picked one,
    /// then each attempt's own. None on any other source.
    pub source_username: Option<String>,
    /// Search job id that produced the picked candidate, once linked.
    pub search_job_id: Option<String>,
    /// A person picked the linked candidate (not the automatic review).
    pub picked_by_person: bool,
    /// Last outcome, as the worker logged it.
    pub error_message: Option<String>,
    /// Last outcome, typed: what the queue explains.
    pub outcome_code: Option<Reason>,
    /// Creation time (unix seconds).
    pub created_at: f64,
    /// First enqueue time, once started.
    pub started_at: Option<f64>,
    /// Last watchdog poll time.
    pub last_polled_at: Option<f64>,
    /// Terminal time, once terminal.
    pub completed_at: Option<f64>,
    /// Last write time.
    pub updated_at: f64,
}

/// What the worker records when a task moves for a reason: the typed
/// reason the queue explains, and the text its log keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskOutcome<'a> {
    pub reason: Reason,
    pub text: &'a str,
}

impl<'a> TaskOutcome<'a> {
    pub fn new(reason: Reason, text: &'a str) -> Self {
        Self { reason, text }
    }
}

fn unknown_value(column: &str, value: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        format!("unknown {column} value: {value}").into(),
    )
}

impl TaskRow {
    /// The key people wait for this download under: the stored key of a
    /// request for what it fetches, or the download itself when a search
    /// pick names no album. `None` for a song with no recording.
    pub(crate) fn request_key(&self) -> Option<String> {
        task_request_key(
            &self.id,
            &self.download_type,
            &self.release_group_mbid,
            self.recording_mbid.as_deref(),
        )
    }

    /// Decode one `download_tasks` row: the one mapper for the table.
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let status_text: String = row.get("status")?;
        let status =
            TaskStatus::parse(&status_text).ok_or_else(|| unknown_value("status", status_text))?;
        Ok(Self {
            id: row.get("id")?,
            user_id: row.get("user_id")?,
            artist_name: row.get("artist_name")?,
            album_title: row.get("album_title")?,
            status,
            origin: row.get("origin")?,
            download_type: row.get("download_type")?,
            release_group_mbid: row.get("release_group_mbid")?,
            recording_mbid: row.get("recording_mbid")?,
            retry_count: row.get("retry_count")?,
            candidate_index: row.get("candidate_index")?,
            progress_percent: row.get("progress_percent")?,
            total_size_bytes: row.get("total_size_bytes")?,
            downloaded_bytes: row.get("downloaded_bytes")?,
            quality_format: row.get("quality_format")?,
            source: row.get("source")?,
            download_client: row.get("download_client")?,
            source_username: row.get("source_username")?,
            search_job_id: row.get("search_job_id")?,
            picked_by_person: row.get("picked_by_person")?,
            error_message: row.get("error_message")?,
            outcome_code: row
                .get::<_, Option<String>>("outcome_code")?
                .map(|code| Reason::from_stored(&code)),
            created_at: secs(row.get("created_at")?),
            started_at: row.get::<_, Option<i64>>("started_at")?.map(secs),
            last_polled_at: row.get::<_, Option<i64>>("last_polled_at")?.map(secs),
            completed_at: row.get::<_, Option<i64>>("completed_at")?.map(secs),
            updated_at: secs(row.get("updated_at")?),
        })
    }
}

/// Optional task detail columns, stamped after insert.
#[derive(Debug, Clone, Default)]
pub struct TaskDetails {
    /// Pinned edition release MBID, when the ask pinned one.
    pub release_mbid: Option<String>,
    /// Artist MBID, when known.
    pub artist_mbid: Option<String>,
    /// Release year, when known.
    pub year: Option<i32>,
    /// Track title for exact-track rows.
    pub track_title: Option<String>,
}

/// The album a single-track task resolved to, as task columns.
#[derive(Debug, Clone, Default)]
pub struct TrackAlbumColumns {
    /// Release group of the album.
    pub release_group_mbid: String,
    /// The edition the track is taken from.
    pub release_mbid: String,
    /// Album title.
    pub album_title: String,
    /// Release-track MBID of the wanted track.
    pub release_track_mbid: Option<String>,
    /// Position of the wanted track on its disc.
    pub track_number: i64,
    /// Disc of the wanted track.
    pub disc_number: i64,
    /// Tracks on the edition.
    pub track_count: i64,
    /// Canonical length of the wanted track in seconds.
    pub duration_seconds: Option<f64>,
    /// Album year.
    pub year: Option<i32>,
}

/// Fields for a brand-new task row.
#[derive(Debug, Clone)]
pub struct NewTask {
    /// Task id.
    pub id: String,
    /// Owning user id (must exist in `auth_users`).
    pub user_id: String,
    /// Artist display name.
    pub artist_name: String,
    /// Album title.
    pub album_title: String,
    /// Target release-group MBID.
    pub release_group_mbid: String,
    /// Why the task exists: a `DispatchOrigin` as stored text.
    pub origin: String,
    /// Retry generation (0 for a fresh request).
    pub retry_count: i64,
}

/// Attempt-journal row fields the cleanup worker reads and writes.
#[derive(Debug, Clone)]
pub struct AttemptRow {
    /// Attempt id.
    pub id: String,
    /// Owning task id (no FK by design: deleting queue rows must not
    /// erase cleanup debt).
    pub task_id: String,
    /// The source the attempt ran on.
    pub source: SourceTag,
    /// Candidate position within the task.
    pub candidate_index: i64,
    /// Client job name (unsuffixed; SABnzbd may add `.<N>` on disk).
    pub job_name: String,
    /// Journal state.
    pub state: AttemptState,
    /// What cleanup does with the files.
    pub disposition: AttemptDisposition,
    /// Consecutive cleanup failures.
    pub cleanup_failures: i64,
    /// Earliest next cleanup attempt (unix seconds).
    pub next_retry_at: f64,
    /// Current lease holder, while claimed.
    pub lease_owner: Option<String>,
    /// Lease expiry (unix seconds), while claimed.
    pub lease_expires_at: Option<f64>,
    /// Last error code.
    pub error_code: Option<String>,
    /// Optimistic-concurrency revision; every transition bumps it.
    pub row_revision: i64,
    /// Whether the client handle was journaled with the attempt.
    pub handle_journaled: bool,
    /// When the attempt was queued (unix seconds).
    pub created_at: f64,
}

impl AttemptRow {
    /// Decode one `download_attempts` row: the one mapper for the table.
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let state_text: String = row.get("state")?;
        let state =
            AttemptState::parse(&state_text).ok_or_else(|| unknown_value("state", state_text))?;
        Ok(Self {
            id: row.get("id")?,
            task_id: row.get("task_id")?,
            source: row.get("source")?,
            candidate_index: row.get("candidate_index")?,
            job_name: row.get("job_name")?,
            state,
            disposition: row.get("disposition")?,
            cleanup_failures: row.get("cleanup_failures")?,
            next_retry_at: secs(row.get("next_retry_at")?),
            lease_owner: row.get("lease_owner")?,
            lease_expires_at: row.get::<_, Option<i64>>("lease_expires_at")?.map(secs),
            error_code: row.get("error_code")?,
            row_revision: row.get("row_revision")?,
            handle_journaled: !row.get::<_, String>("handle_json")?.is_empty(),
            created_at: secs(row.get("created_at")?),
        })
    }
}

/// An attempt and its client handle as stored.
#[derive(Debug, Clone)]
pub struct StoredAttempt {
    /// The attempt.
    pub row: AttemptRow,
    /// The handle's JSON, empty when the attempt has none.
    pub handle_json: String,
}

impl StoredAttempt {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            row: AttemptRow::from_row(row)?,
            handle_json: row.get("handle_json")?,
        })
    }
}

/// One grouped quarantine (blocklist) attempt, with album metadata when a
/// matching download task exists.
#[derive(Debug, Clone)]
pub struct QuarantineRow {
    /// Representative row id (used to delete the whole group).
    pub id: i64,
    /// `soulseek`, `usenet`, `deezer` or `plugin:<key>`.
    pub source: String,
    /// Representative stored identity (never sent on the wire).
    pub identity: String,
    /// Album scope for retry-clearing, when set.
    pub release_group_mbid: Option<String>,
    /// Why it was blocklisted.
    pub reason: String,
    /// The check that blocklisted it, when it was recorded.
    pub reason_code: Option<Reason>,
    /// What that check found, when it was recorded.
    pub detail: Option<String>,
    /// Block time (unix milliseconds, for exact keyset cursors).
    pub quarantined_at_ms: i64,
    /// Block time (unix seconds; stored as milliseconds).
    pub quarantined_at: f64,
    /// Blocked rows grouped under this attempt (file count for Soulseek).
    pub file_count: i64,
    /// Album title from the newest `download_tasks` row of this release group.
    pub album_title: Option<String>,
    /// Artist name from the newest `download_tasks` row of this release group.
    pub artist_name: Option<String>,
}

impl From<sql::QuarantinePageRow> for QuarantineRow {
    fn from(row: sql::QuarantinePageRow) -> Self {
        Self {
            id: row.id,
            source: row.source,
            identity: row.identity,
            release_group_mbid: row.release_group_mbid,
            reason: row.reason,
            reason_code: row.reason_code.and_then(|code| Reason::from_code(&code)),
            detail: row.detail,
            quarantined_at_ms: row.quarantined_at,
            quarantined_at: secs(row.quarantined_at),
            file_count: row.file_count,
            album_title: row.album_title,
            artist_name: row.artist_name,
        }
    }
}

/// An attempt on a client item that some other task holds: while one
/// exists, nothing else adds, removes or lands that item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemHolder {
    /// The holding attempt's client job name.
    pub job_name: String,
    /// The holding attempt's state.
    pub state: AttemptState,
    /// The task the attempt belongs to.
    pub task_id: String,
    /// That task's status, while its row exists.
    pub task_status: Option<TaskStatus>,
}

impl ItemHolder {
    fn from_row(row: sql::ItemAttemptRow) -> rusqlite::Result<Self> {
        let state = AttemptState::parse(&row.state)
            .ok_or_else(|| unknown_value("state", row.state.clone()))?;
        let task_status = match row.task_status {
            Some(text) => {
                Some(TaskStatus::parse(&text).ok_or_else(|| unknown_value("status", text))?)
            }
            None => None,
        };
        Ok(Self {
            job_name: row.job_name,
            state,
            task_id: row.task_id,
            task_status,
        })
    }

    /// Whether this attempt holds its item against `caller_task_id`: it
    /// belongs to another task, and it is still fetching or in use, or its
    /// task is landing and its own cleanup is not done.
    fn holds_against(&self, caller_task_id: &str) -> bool {
        self.task_id != caller_task_id
            && (matches!(self.state, AttemptState::Acquiring | AttemptState::InUse)
                || (self.task_status == Some(TaskStatus::Processing)
                    && !matches!(
                        self.state,
                        AttemptState::Complete | AttemptState::WorkspaceRemoved
                    )))
    }
}

/// The least text above every text that starts with `prefix`: the prefix
/// with its last character raised by one, which orders right because
/// SQLite compares text as UTF-8 bytes. `None` for an empty prefix, or one
/// whose last character has no next one.
fn prefix_end(prefix: &str) -> Option<String> {
    let last = prefix.chars().next_back()?;
    let next = char::from_u32(u32::from(last) + 1)?;
    let mut end = prefix[..prefix.len() - last.len_utf8()].to_owned();
    end.push(next);
    Some(end)
}

/// Cheap read-only snapshot of pending download worker activity.
#[derive(Debug, Clone, Copy, Default)]
pub struct PendingWork {
    /// At least one task is `queued`, `downloading`, or `processing`.
    pub has_active: bool,
    /// At least one cleanup row is due and unleased (or has an expired lease).
    pub has_due_cleanup: bool,
    /// Earliest future cleanup retry timestamp, unix seconds.
    pub next_cleanup_at: Option<f64>,
    /// Whether any download currently qualifies for the cleanup health warning.
    pub has_cleanup_warning: bool,
}

/// When a failed task's next automatic retry is anchored.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryAnchor {
    /// The task's status wire string.
    pub status: String,
    /// Retries the task already is.
    pub retry_count: i64,
    /// Terminal time, once terminal.
    pub completed_at: Option<f64>,
    /// Last write time.
    pub updated_at: f64,
}

/// What starting a reimport did.
#[derive(Debug, Clone)]
pub enum ReimportStart {
    /// The task is processing and its attempt's files are kept for it.
    Begun {
        /// Refreshed task row after transitioning to `processing`.
        task: Box<TaskRow>,
        /// Refreshed attempt row after reclaiming its files.
        attempt: Box<AttemptRow>,
        /// True when the claimed task was `partial` (not `failed`) right
        /// before transitioning to `processing`.
        was_partial: bool,
    },
    /// The task is missing, or not failed or partial.
    NotReimportable,
    /// Cleanup took the attempt's files first.
    FilesGone,
}

/// Precompute the active notification event bitmask relevant to download writes.
pub(crate) fn compute_notify_mask(sink: &dyn NotificationSink) -> u32 {
    let mut mask = 0_u32;
    for kind in [
        NotificationEventKind::RequestReady,
        NotificationEventKind::RequestFailed,
        NotificationEventKind::WantedArrived,
        NotificationEventKind::ApprovalWaiting,
        NotificationEventKind::AlbumUpgraded,
    ] {
        if sink.accepts(kind) {
            mask |= kind.bit();
        }
    }
    mask
}

/// The download journal over one SQLite connection.
///
/// A write that settles a task also settles the requests linked to it, in
/// the same transaction; the requests that reached the library are kept
/// here until the transaction commits (see [`Self::take_fulfilled`]).
pub struct DownloadStore<'conn> {
    pub(super) conn: &'conn Connection,
    fulfilled: RefCell<Vec<Fulfilled>>,
    pub(super) notifications: RefCell<Vec<NotificationEvent>>,
    pub(super) notify_mask: u32,
    auto_retry_max: Option<i64>,
}

impl<'conn> DownloadStore<'conn> {
    /// The connection the store runs on, for the held list's rows in the
    /// same transaction.
    pub(crate) fn conn(&self) -> &'conn Connection {
        self.conn
    }

    /// Borrow a connection as a download journal.
    pub fn new(conn: &'conn Connection) -> Self {
        Self {
            conn,
            fulfilled: RefCell::new(Vec::new()),
            notifications: RefCell::new(Vec::new()),
            notify_mask: 0,
            auto_retry_max: None,
        }
    }

    /// Construct a write-side store carrying precomputed notification interest
    /// and the current `auto_retry_max` ceiling.
    pub(crate) fn for_write(
        conn: &'conn Connection,
        notify_mask: u32,
        auto_retry_max: Option<i64>,
    ) -> Self {
        Self {
            conn,
            fulfilled: RefCell::new(Vec::new()),
            notifications: RefCell::new(Vec::new()),
            notify_mask,
            auto_retry_max,
        }
    }

    /// The requests this store's writes brought to the library, to be
    /// announced once the transaction commits.
    pub(crate) fn take_fulfilled(&self) -> Vec<Fulfilled> {
        self.fulfilled.take()
    }

    /// Buffered notification events to flush inside the write transaction before commit.
    pub(crate) fn take_notifications(&self) -> Vec<NotificationEvent> {
        self.notifications.take()
    }

    /// Settle the requests linked to `task_id`, which settled as `status`
    /// at `now` (epoch seconds), and land what it placed for whoever waits
    /// for it (see [`on_task_settled`]). The journal's own terminal
    /// writes call this; the status sweep calls it for a task whose
    /// requests did not follow it.
    pub fn settle_requests(
        &self,
        task_id: &str,
        status: TaskStatus,
        now: f64,
    ) -> Result<(), StoreError> {
        self.settle_requests_with_outcome(task_id, status, now, None)
    }

    fn settle_requests_with_outcome(
        &self,
        task_id: &str,
        status: TaskStatus,
        now: f64,
        outcome: Option<TaskOutcome<'_>>,
    ) -> Result<(), StoreError> {
        let at_ms = (now * 1000.0).round() as i64;
        let Some(row) = self
            .conn
            .prepare_cached(sql::TASK_SETTLE_KEY.text())?
            .query_row([task_id], sql::TaskSettleKey::read)
            .optional()?
        else {
            return Ok(());
        };
        let terminal_failure_reason = if status == TaskStatus::Failed
            && (self.notify_mask & NotificationEventKind::RequestFailed.bit()) != 0
            && let Some(max_retries) = self.auto_retry_max
            && let Some(task_row) = self.get_task(task_id)?
            && task_row.retry_count >= max_retries
        {
            Some(outcome.map(|o| o.reason.code()))
        } else {
            None
        };
        let task = SettledTask::from_key(task_id, &row);
        let mut events = Vec::new();
        let moved = on_task_settled(
            self.conn,
            &task,
            status,
            at_ms,
            terminal_failure_reason,
            &mut events,
            self.notify_mask,
        )?;
        self.fulfilled.borrow_mut().extend(moved);
        self.notifications.borrow_mut().extend(events);
        Ok(())
    }

    /// Record an admin `album_upgraded` alert when an `Upgrade` task completes
    /// (including manual held imports). Does zero SQL when no target subscribes.
    pub(super) fn record_upgrade_notification(
        &self,
        task_id: &str,
        status: TaskStatus,
    ) -> Result<(), StoreError> {
        if status != TaskStatus::Completed
            || (self.notify_mask & NotificationEventKind::AlbumUpgraded.bit()) == 0
        {
            return Ok(());
        }
        let Some(task) = self.get_task(task_id)? else {
            return Ok(());
        };
        if task.origin == DispatchOrigin::Upgrade {
            self.notifications.borrow_mut().push(NotificationEvent {
                kind: NotificationEventKind::AlbumUpgraded,
                audience: NotificationAudience::Admins,
                dedupe_key: format!("album_upgraded:{task_id}"),
                payload: NotificationPayload {
                    artist: Some(task.artist_name.clone()),
                    title: Some(task.album_title.clone()),
                    release_group_mbid: (!task.release_group_mbid.is_empty())
                        .then(|| task.release_group_mbid.clone()),
                    quality_format: task.quality_format.clone(),
                    ..Default::default()
                },
            });
        }
        Ok(())
    }

    /// Rows of one prepared statement, decoded by `map`.
    fn rows<T>(
        &self,
        text: &str,
        params: impl rusqlite::Params,
        map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>, StoreError> {
        let mut stmt = self.conn.prepare_cached(text)?;
        let rows = stmt.query_map(params, map)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Insert a queued task row.
    pub fn insert_task(&self, task: &NewTask, now: f64) -> Result<(), StoreError> {
        self.conn.execute(
            sql::INSERT_TASK.text(),
            rusqlite::params![
                task.id,
                task.user_id,
                task.artist_name,
                task.album_title,
                task.release_group_mbid,
                task.origin,
                task.retry_count,
                ms(now),
            ],
        )?;
        Ok(())
    }

    /// Insert a queued exact-track task row. The release-group column keeps
    /// the containing group when known (else empty); the recording MBID is
    /// the lookup key and `download_type` reads `track`.
    pub fn insert_track_task(
        &self,
        task: &NewTask,
        recording_mbid: &str,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::INSERT_TRACK_TASK.text(),
            rusqlite::params![
                task.id,
                task.user_id,
                task.artist_name,
                task.album_title,
                task.release_group_mbid,
                recording_mbid,
                task.origin,
                task.retry_count,
                ms(now),
            ],
        )?;
        Ok(())
    }

    /// Newest still-active task for one album. Queued rows count as active: a queued task is a live
    /// download-in-progress from the request's view.
    pub fn newest_active_for_album(
        &self,
        release_group_mbid: &str,
    ) -> Result<Option<TaskRow>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::NEWEST_ACTIVE_FOR_ALBUM.text(),
                rusqlite::params![release_group_mbid],
                TaskRow::from_row,
            )
            .optional()?)
    }

    /// Any live task, album or track, in one release group.
    pub fn live_task_in_group(
        &self,
        release_group_mbid: &str,
    ) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::LIVE_IN_GROUP.text(),
                rusqlite::params![release_group_mbid.to_ascii_lowercase()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Stamp optional task detail columns after insert (edition pins,
    /// artist identity, track titles). `None` leaves the column as-is.
    pub fn set_task_details(
        &self,
        task_id: &str,
        details: &TaskDetails,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::SET_TASK_DETAILS.text(),
            rusqlite::params![
                details.release_mbid,
                details.artist_mbid,
                details.year,
                details.track_title,
                ms(now),
                task_id,
            ],
        )?;
        Ok(())
    }

    /// Record the album a single-track task was resolved to: the release
    /// group and edition it is fetched as part of, the album title, and
    /// the track's place on that edition. The landing reads these to check
    /// the file against the album's tracklist.
    pub fn set_track_album(
        &self,
        task_id: &str,
        album: &TrackAlbumColumns,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::SET_TRACK_ALBUM.text(),
            rusqlite::params![
                album.release_group_mbid,
                album.release_mbid,
                album.album_title,
                album.release_track_mbid,
                album.track_number,
                album.disc_number,
                album.track_count,
                album.duration_seconds,
                album.year,
                ms(now),
                task_id,
            ],
        )?;
        Ok(())
    }

    /// Optional detail columns for one task (edition pins, artist
    /// identity, track titles). Missing rows read as all-`None` so a retry
    /// successor copies whatever the original carried.
    pub fn task_details(&self, task_id: &str) -> Result<TaskDetails, StoreError> {
        type DetailColumns = (Option<String>, Option<String>, Option<i32>, Option<String>);
        let row: Option<DetailColumns> = self
            .conn
            .query_row(
                sql::TASK_DETAILS.text(),
                rusqlite::params![task_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let (release_mbid, artist_mbid, year, track_title) =
            row.unwrap_or((None, None, None, None));
        Ok(TaskDetails {
            release_mbid,
            artist_mbid,
            year,
            track_title,
        })
    }

    /// One task's plan. A task with no row reads as the empty plan; a
    /// stored plan that does not decode is an error, never an empty plan.
    pub fn task_plan(&self, task_id: &str) -> Result<TaskPlan, StoreError> {
        let stored: Option<String> = self
            .conn
            .query_row(sql::TASK_PLAN.text(), rusqlite::params![task_id], |row| {
                row.get(0)
            })
            .optional()?;
        let Some(json) = stored else {
            return Ok(TaskPlan::default());
        };
        TaskPlan::decode(&json).map_err(|error| StoreError::Plan {
            task_id: task_id.to_owned(),
            detail: error.to_string(),
        })
    }

    /// Replace one task's plan.
    pub fn set_task_plan(
        &self,
        task_id: &str,
        plan: &TaskPlan,
        now: f64,
    ) -> Result<(), StoreError> {
        let json = plan.encode().map_err(|error| StoreError::Plan {
            task_id: task_id.to_owned(),
            detail: error.to_string(),
        })?;
        self.conn.execute(
            sql::SET_TASK_PLAN.text(),
            rusqlite::params![json, ms(now), task_id],
        )?;
        Ok(())
    }

    /// Fetch one task row, if it exists.
    pub fn get_task(&self, task_id: &str) -> Result<Option<TaskRow>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::TASK_BY_ID.text(),
                rusqlite::params![task_id],
                TaskRow::from_row,
            )
            .optional()?)
    }

    /// Tasks matching any id in `task_ids` (caller chunks to <= 200).
    /// Uses `prepare` instead of `prepare_cached` because `IN (?, ...)`
    /// length varies across calls.
    pub fn get_tasks_by_ids(&self, task_ids: &[String]) -> Result<Vec<TaskRow>, StoreError> {
        if task_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self
            .conn
            .prepare(&sql::tasks_by_ids(ListLen::new(task_ids.len())))?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(task_ids), TaskRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The worker's admission order. Other queue views keep their own sort.
    pub(super) fn queued_for_worker(&self) -> Result<Vec<TaskRow>, StoreError> {
        self.rows(sql::QUEUED_FOR_WORKER.text(), [], TaskRow::from_row)
    }

    /// Every task currently in one of the given statuses.
    pub fn list_active(&self, statuses: &[TaskStatus]) -> Result<Vec<TaskRow>, StoreError> {
        if statuses.is_empty() {
            return Ok(Vec::new());
        }
        let text = sql::tasks_in(ListLen::new(statuses.len()));
        let wires = statuses.iter().map(|status| status.as_str());
        self.rows(&text, rusqlite::params_from_iter(wires), TaskRow::from_row)
    }

    /// Move a task to a new status, stamping poll and terminal times.
    ///
    /// Terminal statuses also set `completed_at`; every transition bumps
    /// `updated_at` so the landed projection and activity revisions fire.
    pub fn transition_task(
        &self,
        task_id: &str,
        status: TaskStatus,
        now: f64,
        outcome: Option<TaskOutcome<'_>>,
    ) -> Result<(), StoreError> {
        // Terminal rows never move: a retry spawns a successor task while
        // the original stays settled for audit.
        let changed = self.conn.execute(
            sql::TRANSITION_TASK.text(),
            rusqlite::params![
                status.as_str(),
                outcome.map(|outcome| outcome.text),
                ms(now),
                status.is_terminal(),
                task_id,
                outcome.map(|outcome| outcome.reason.code()),
            ],
        )?;
        if changed > 0 && status.is_terminal() {
            self.settle_requests_with_outcome(task_id, status, now, outcome)?;
            self.record_upgrade_notification(task_id, status)?;
        }
        if changed > 0 && matches!(status, TaskStatus::Completed | TaskStatus::Partial) {
            self.conn
                .execute(sql::SETTLE_FILE_COUNTS.text(), rusqlite::params![task_id])?;
        }
        if changed == 0
            && self
                .get_task(task_id)?
                .is_some_and(|row| row.status.is_terminal())
        {
            return Err(StoreError::InvalidTransition(format!(
                "task {task_id} is terminal"
            )));
        }
        Ok(())
    }

    /// Record a watchdog poll without changing status.
    pub fn touch_poll(&self, task_id: &str, now: f64) -> Result<(), StoreError> {
        self.conn
            .execute(sql::TOUCH_POLL.text(), rusqlite::params![ms(now), task_id])?;
        Ok(())
    }

    /// Zero a live task's progress and remote-queue counters on failover or
    /// fresh enqueue so stale numbers never bleed across attempts.
    pub fn reset_task_progress(&self, task_id: &str, now: f64) -> Result<(), StoreError> {
        self.conn.execute(
            sql::RESET_TASK_PROGRESS.text(),
            rusqlite::params![ms(now), task_id],
        )?;
        Ok(())
    }

    /// Link one task to the candidate picked from a search, by a person or
    /// by the automatic search review (`picked_by_person` says which): the
    /// source, the peer, the search job and the position in its list. The
    /// worker fetches exactly that candidate first; the reimport guard
    /// reads these columns back to tell linked tasks from never-started
    /// ones.
    #[allow(clippy::too_many_arguments)]
    pub fn link_candidate(
        &self,
        task_id: &str,
        source: &str,
        source_username: Option<&str>,
        search_job_id: &str,
        candidate_index: i64,
        picked_by_person: bool,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::LINK_CANDIDATE.text(),
            rusqlite::params![
                source,
                source_username,
                search_job_id,
                candidate_index,
                ms(now),
                task_id,
                picked_by_person
            ],
        )?;
        Ok(())
    }

    /// Name the source the task's newest attempt is on and that attempt's
    /// Soulseek peer (`None` on any other source), so the task reads what
    /// it is really fetching from.
    pub fn set_task_source(
        &self,
        task_id: &str,
        source: &str,
        peer: Option<&str>,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::SET_TASK_SOURCE.text(),
            rusqlite::params![source, peer, ms(now), task_id],
        )?;
        Ok(())
    }

    /// Whether one task can be reimported: failed or short-landed, with
    /// an attempt whose client handle still names its files (kept on a
    /// failure, or settled without removing the files). Keyed on the
    /// attempt journal, not on the never-written candidate link.
    pub fn is_reimportable(&self, task_id: &str) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            sql::REIMPORTABLE.text(),
            rusqlite::params![task_id],
            |row| row.get(0),
        )?)
    }

    /// Start a reimport: the attempt whose files it reads (`attempt_id`)
    /// is taken back from cleanup, then a failed or
    /// short-landed task goes back to `processing` with its error and
    /// completion cleared, so the import can run against the files already
    /// on disk. This is the one write out of a terminal status;
    /// `transition_task` still refuses all others. Both moves compare and
    /// set in one transaction, so cleanup and a reimport never both act
    /// on one attempt.
    pub fn begin_reimport(
        &self,
        task_id: &str,
        attempt_id: &str,
        now: f64,
    ) -> Result<ReimportStart, StoreError> {
        self.begin_reimport_with(task_id, attempt_id, now, sql::BEGIN_REIMPORT.text())
    }

    /// Start an automatic retry reimport: same atomic claim as
    /// [`Self::begin_reimport`], while advancing `retry_count` so automatic
    /// reimports stay bounded by the retry ceiling.
    pub fn begin_auto_reimport(
        &self,
        task_id: &str,
        attempt_id: &str,
        now: f64,
    ) -> Result<ReimportStart, StoreError> {
        self.begin_reimport_with(task_id, attempt_id, now, sql::BEGIN_AUTO_REIMPORT.text())
    }

    fn begin_reimport_with(
        &self,
        task_id: &str,
        attempt_id: &str,
        now: f64,
        update_sql: &str,
    ) -> Result<ReimportStart, StoreError> {
        let Some(pre_task) = self.get_task(task_id)? else {
            return Ok(ReimportStart::NotReimportable);
        };
        if !matches!(pre_task.status, TaskStatus::Failed | TaskStatus::Partial) {
            return Ok(ReimportStart::NotReimportable);
        }
        let was_partial = pre_task.status == TaskStatus::Partial;
        let claimed = self.conn.execute(
            sql::CLAIM_REIMPORT.text(),
            rusqlite::params![ms(now), attempt_id],
        )?;
        if claimed == 0 {
            return Ok(ReimportStart::FilesGone);
        }
        self.conn
            .execute(update_sql, rusqlite::params![ms(now), task_id])?;
        let task = self.get_task(task_id)?.ok_or_else(|| {
            StoreError::InvalidTransition(format!("task {task_id} disappeared during reimport"))
        })?;
        let attempt = self.get_attempt(attempt_id)?.ok_or_else(|| {
            StoreError::InvalidTransition(format!(
                "attempt {attempt_id} disappeared during reimport"
            ))
        })?;
        Ok(ReimportStart::Begun {
            task: Box::new(task),
            attempt: Box::new(attempt),
            was_partial,
        })
    }

    /// Hand one task's kept files to cleanup (discard): the task was
    /// stopped or its album removed.
    pub fn release_task_kept(&self, task_id: &str, now: f64) -> Result<(), StoreError> {
        self.conn.execute(
            sql::RELEASE_TASK_KEPT.text(),
            rusqlite::params![ms(now), task_id],
        )?;
        Ok(())
    }

    /// Hand kept files to cleanup (discard): those of cancelled or removed
    /// tasks, and those kept since before `kept_before` whose task is not
    /// running. Answers each moved attempt as (attempt id, task id).
    pub fn release_kept(
        &self,
        now: f64,
        kept_before: f64,
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.rows(
            sql::RELEASE_KEPT.text(),
            rusqlite::params![ms(now), ms(kept_before)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Claim an idempotency key. Returns true on first claim; a repeat
    /// claim returns false and must not trigger a second fetch.
    pub fn claim_key(
        &self,
        key: &str,
        task_id: &str,
        operation: &str,
        now: f64,
    ) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            sql::CLAIM_KEY.text(),
            rusqlite::params![key, task_id, operation, ms(now)],
        )?;
        Ok(changed == 1)
    }

    /// Task id behind an idempotency key, if the key was claimed before.
    /// Lets a repeat dispatch answer the original task instead of minting
    /// a duplicate.
    pub fn task_id_for_key(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(sql::TASK_FOR_KEY.text(), rusqlite::params![key], |row| {
                row.get::<_, String>(0)
            })
            .optional()?)
    }

    /// Release an idempotency key claimed by a dispatch whose insert then
    /// failed. Without this the key would dangle, pointing a repeat at a
    /// task id that was never written.
    pub fn release_key(&self, key: &str) -> Result<(), StoreError> {
        self.conn
            .execute(sql::RELEASE_KEY.text(), rusqlite::params![key])?;
        Ok(())
    }

    /// Insert an attempt-journal row for one candidate hand-off.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_attempt(
        &self,
        attempt_id: &str,
        task_id: &str,
        source: &str,
        candidate_index: i64,
        job_name: &str,
        handle_json: &str,
        state: AttemptState,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::INSERT_ATTEMPT.text(),
            rusqlite::params![
                attempt_id,
                task_id,
                source,
                candidate_index,
                job_name,
                handle_json,
                state.as_str(),
                ms(now),
            ],
        )?;
        Ok(())
    }

    /// Fetch one attempt row, if it exists.
    pub fn get_attempt(&self, attempt_id: &str) -> Result<Option<AttemptRow>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::ATTEMPT_BY_ID.text(),
                rusqlite::params![attempt_id],
                AttemptRow::from_row,
            )
            .optional()?)
    }

    /// The journaled client handle for one attempt, if any. Empty means
    /// the attempt never reached the client (a crash between journaling
    /// and enqueue); the worker re-enqueues rather than polling it.
    pub fn attempt_handle_json(&self, attempt_id: &str) -> Result<Option<String>, StoreError> {
        let handle = self
            .conn
            .query_row(
                sql::ATTEMPT_HANDLE.text(),
                rusqlite::params![attempt_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(handle.filter(|text| !text.is_empty()))
    }

    /// Stored handles of a task's attempts on one source.
    pub fn source_handles(&self, task_id: &str, source: &str) -> Result<Vec<String>, StoreError> {
        self.rows(
            sql::SOURCE_HANDLES.text(),
            rusqlite::params![task_id, source],
            |row| row.get(0),
        )
    }

    /// Stored handles and materialized path lists of active or preserved
    /// Soulseek attempts excluding `exclude_job_name` (when non-empty).
    pub fn active_slskd_handles(
        &self,
        exclude_job_name: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        let rows = self.rows(
            sql::ACTIVE_SLSKD_HANDLES.text(),
            rusqlite::params![exclude_job_name],
            sql::ActiveSlskdHandle::read,
        )?;
        Ok(rows
            .into_iter()
            .map(|row| (row.handle_json, row.materialized_paths_json))
            .collect())
    }

    /// Stored handles of active or preserved Soulseek attempts excluding
    /// attempt id `exclude_attempt_id`.
    pub fn active_slskd_handles_except_attempt(
        &self,
        exclude_attempt_id: &str,
    ) -> Result<Vec<String>, StoreError> {
        self.rows(
            sql::ACTIVE_SLSKD_HANDLES_EXCEPT_ATTEMPT.text(),
            rusqlite::params![exclude_attempt_id],
            |row| row.get(0),
        )
    }

    /// Count wait-spending deferred landing decisions for one attempt so
    /// landing wait budgets survive restarts without counting busy/outage rows.
    pub fn deferred_decision_count(
        &self,
        task_id: &str,
        attempt_id: &str,
    ) -> Result<u32, StoreError> {
        let refused =
            droppedneedle_library::identify::sources::AcoustIdUnavailable::Refused.to_string();
        let count: i64 = self.conn.query_row(
            sql::DEFERRED_DECISIONS_FOR_ATTEMPT.text(),
            rusqlite::params![task_id, attempt_id, refused],
            |row| row.get(0),
        )?;
        Ok(u32::try_from(count.max(0)).unwrap_or(u32::MAX))
    }

    /// Every attempt for a task, oldest first.
    pub fn list_attempts(&self, task_id: &str) -> Result<Vec<AttemptRow>, StoreError> {
        self.rows(
            sql::ATTEMPTS_FOR_TASK.text(),
            rusqlite::params![task_id],
            AttemptRow::from_row,
        )
    }

    /// [`Self::list_attempts`], each with its stored client handle.
    pub fn attempts_with_handles(&self, task_id: &str) -> Result<Vec<StoredAttempt>, StoreError> {
        self.rows(
            sql::ATTEMPTS_FOR_TASK.text(),
            rusqlite::params![task_id],
            StoredAttempt::from_row,
        )
    }

    /// The tasks in any of `statuses` and every attempt of theirs with its
    /// stored client handle, oldest first within each task. Both reads
    /// share one snapshot, so every listed task has all its attempts.
    pub fn live_with_attempts(
        &self,
        statuses: &[TaskStatus],
    ) -> Result<(Vec<TaskRow>, Vec<StoredAttempt>), StoreError> {
        let tasks = self.list_active(statuses)?;
        if tasks.is_empty() {
            return Ok((tasks, Vec::new()));
        }
        let text = sql::attempts_of_tasks_in(ListLen::new(statuses.len()));
        let wires = statuses.iter().map(|status| status.as_str());
        let attempts = self.rows(
            &text,
            rusqlite::params_from_iter(wires),
            StoredAttempt::from_row,
        )?;
        Ok((tasks, attempts))
    }

    /// Transition an attempt guarded by its revision (compare-and-swap).
    ///
    /// Returns the refreshed row, or `None` when the revision moved under
    /// the caller (another worker owns it now). The revision always bumps
    /// on success so a lost update is impossible.
    #[allow(clippy::too_many_arguments)]
    pub fn transition_attempt(
        &self,
        attempt_id: &str,
        expected_revision: i64,
        state: AttemptState,
        now: f64,
        disposition: Option<AttemptDisposition>,
        error_code: Option<&str>,
        clear_lease: bool,
    ) -> Result<Option<AttemptRow>, StoreError> {
        let changed = self.conn.execute(
            sql::TRANSITION_ATTEMPT.text(),
            rusqlite::params![
                state.as_str(),
                disposition,
                error_code,
                clear_lease,
                ms(now),
                attempt_id,
                expected_revision,
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_attempt(attempt_id)
    }

    /// The attempts on `source` whose job name starts with `prefix` (one
    /// client item, any bitrate) that hold it against `caller_task_id`. An
    /// empty prefix names no item and finds none.
    ///
    /// The prefix is `album_<id>_` or `track_<id>_`, trailing underscore
    /// included: `album_1` would also match `album_12_`.
    pub fn item_holders(
        &self,
        source: &SourceTag,
        prefix: &str,
        caller_task_id: &str,
    ) -> Result<Vec<ItemHolder>, StoreError> {
        let Some(end) = prefix_end(prefix) else {
            return Ok(Vec::new());
        };
        debug_assert!(
            prefix.ends_with('_'),
            "item prefix {prefix} lacks its trailing _"
        );
        let rows = self.rows(
            sql::ITEM_ATTEMPTS.text(),
            rusqlite::params![source, prefix, end],
            sql::ItemAttemptRow::read,
        )?;
        let mut holders = Vec::new();
        for row in rows {
            let attempt = ItemHolder::from_row(row)?;
            if attempt.holds_against(caller_task_id) {
                holders.push(attempt);
            }
        }
        Ok(holders)
    }

    /// The landed paths stored on the attempt with `source` and
    /// `job_name`. `None` when there is no such attempt or it stores none.
    pub fn stored_paths(
        &self,
        source: &SourceTag,
        job_name: &str,
    ) -> Result<Option<Vec<PathBuf>>, StoreError> {
        let stored: Option<String> = self
            .conn
            .query_row(
                sql::STORED_PATHS.text(),
                rusqlite::params![source, job_name],
                |row| row.get(0),
            )
            .optional()?;
        let Some(json) = stored else {
            return Ok(None);
        };
        let paths: Vec<PathBuf> =
            serde_json::from_str(&json).map_err(|error| StoreError::StoredPaths {
                job_name: job_name.to_owned(),
                detail: error.to_string(),
            })?;
        Ok((!paths.is_empty()).then_some(paths))
    }

    /// Store the landed paths of the attempt with `source` and `job_name`,
    /// so a later landing reads the same files. False when no attempt has
    /// that name.
    pub fn store_paths(
        &self,
        source: &SourceTag,
        job_name: &str,
        paths: &[PathBuf],
        now: f64,
    ) -> Result<bool, StoreError> {
        let json = serde_json::to_string(paths).map_err(|error| StoreError::StoredPaths {
            job_name: job_name.to_owned(),
            detail: error.to_string(),
        })?;
        let changed = self.conn.execute(
            sql::SET_STORED_PATHS.text(),
            rusqlite::params![source, job_name, json, ms(now)],
        )?;
        Ok(changed > 0)
    }

    /// Point a live attempt at a new client job in place, guarded by its
    /// revision. The refreshed row, or `None` when the revision moved under
    /// the caller or the attempt is no longer live: then nothing changed.
    ///
    /// `job_name` must equal the `job_name` inside `handle_json`: polls and
    /// cleanup read the handle, the holder and path reads the column.
    pub fn rewrite_handle(
        &self,
        attempt_id: &str,
        expected_revision: i64,
        job_name: &str,
        handle_json: &str,
        now: f64,
    ) -> Result<Option<AttemptRow>, StoreError> {
        debug_assert_eq!(
            serde_json::from_str::<serde_json::Value>(handle_json)
                .ok()
                .as_ref()
                .and_then(|handle| handle.get("job_name"))
                .and_then(serde_json::Value::as_str),
            Some(job_name),
            "the handle names another job"
        );
        let changed = self.conn.execute(
            sql::REWRITE_HANDLE.text(),
            rusqlite::params![
                job_name,
                handle_json,
                ms(now),
                attempt_id,
                expected_revision
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_attempt(attempt_id)
    }

    /// Read whether the download worker has any active task, due cleanup,
    /// upcoming cleanup retry, or cleanup warning. Runs on the read pool with
    /// indexed short-circuit lookups and zero writes.
    pub fn pending_work(&self, now: f64) -> Result<PendingWork, StoreError> {
        let row = self
            .conn
            .prepare_cached(sql::HAS_ACTIVE_OR_DUE_CLEANUP.text())?
            .query_row(rusqlite::params![ms(now)], sql::PendingWorkRow::read)?;
        Ok(PendingWork {
            has_active: row.has_active,
            has_due_cleanup: row.has_due_cleanup,
            next_cleanup_at: row.next_cleanup_at.map(secs),
            has_cleanup_warning: row.has_cleanup_warning,
        })
    }

    /// Claim due cleanup attempts for one worker.
    ///
    /// Claimable rows are
    /// `cleanup_pending`/`workspace_removed` (plus due `needs_attention`
    /// rechecks) whose retry time passed and whose lease is absent or
    /// expired. Claiming stamps owner plus expiry so a second worker -
    /// or a second orchestrator after failover - cannot take the same
    /// row until the lease lapses.
    pub fn claim_cleanup_attempts(
        &self,
        worker_id: &str,
        now: f64,
        limit: i64,
        lease_seconds: f64,
    ) -> Result<Vec<AttemptRow>, StoreError> {
        let expires = now + lease_seconds;
        let mut claimed = self.rows(
            sql::CLAIM_CLEANUP.text(),
            rusqlite::params![worker_id, ms(expires), ms(now), limit],
            AttemptRow::from_row,
        )?;
        claimed.sort_by(|a, b| {
            a.next_retry_at
                .total_cmp(&b.next_retry_at)
                .then_with(|| a.created_at.total_cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(claimed)
    }

    /// Record a deferred cleanup: bump failures, stamp the error, and push
    /// the next retry out with the cleanup backoff's growth.
    pub fn record_cleanup_failure(
        &self,
        attempt_id: &str,
        expected_revision: i64,
        error_code: &str,
        now: f64,
    ) -> Result<Option<AttemptRow>, StoreError> {
        let current = self.get_attempt(attempt_id)?;
        let Some(row) = current else {
            return Ok(None);
        };
        if row.row_revision != expected_revision {
            return Ok(None);
        }
        let backoff = 300.0 * 2_f64.powi(row.cleanup_failures.min(6) as i32);
        let changed = self.conn.execute(
            sql::RECORD_CLEANUP_FAILURE.text(),
            rusqlite::params![
                error_code,
                ms(now + backoff),
                ms(now),
                attempt_id,
                expected_revision,
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_attempt(attempt_id)
    }

    /// Postpone a cleanup retry without incrementing `cleanup_failures`.
    pub fn postpone_cleanup(
        &self,
        attempt_id: &str,
        expected_revision: i64,
        next_retry_at: f64,
        now: f64,
    ) -> Result<Option<AttemptRow>, StoreError> {
        let changed = self.conn.execute(
            sql::POSTPONE_CLEANUP.text(),
            rusqlite::params![ms(next_retry_at), ms(now), attempt_id, expected_revision],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_attempt(attempt_id)
    }

    /// Downloads whose source files cleanup could not remove: tasks with a
    /// row needing attention or a retried cleanup that failed three times.
    /// Fewer failures are a blip the next retry usually clears.
    pub fn cleanup_warning_count(&self) -> Result<u64, StoreError> {
        let count: i64 = self
            .conn
            .query_row(sql::CLEANUP_WARNING_COUNT.text(), [], |row| row.get(0))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// True when any journal row other than a completed one still
    /// references this job, kept files included. The orphan reconciler
    /// treats "any row" as owned; only a clean lookup with zero rows lets
    /// a folder be considered debris.
    pub fn has_cleanup_debt(
        &self,
        source: &str,
        task_id: &str,
        job_name: &str,
    ) -> Result<bool, StoreError> {
        let count: i64 = self.conn.query_row(
            sql::CLEANUP_DEBT.text(),
            rusqlite::params![source, task_id, job_name],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Settle a task terminal while keeping its attempt for audit.
    ///
    /// The task goes terminal but
    /// the attempt row survives (marked preserved or cleanup-pending), so
    /// a reaped or failed download never loses its cleanup evidence.
    pub fn finalize_task_and_attempt(
        &self,
        task_id: &str,
        status: TaskStatus,
        now: f64,
        outcome: Option<TaskOutcome<'_>>,
        attempt_id: Option<&str>,
        preserve_attempt: bool,
    ) -> Result<(), StoreError> {
        if !status.is_terminal() {
            return Err(StoreError::InvalidTransition(format!(
                "finalize of {task_id} needs a terminal status, got {}",
                status.as_str()
            )));
        }
        self.transition_task(task_id, status, now, outcome)?;
        if let Some(id) = attempt_id
            && let Some(row) = self.get_attempt(id)?
        {
            let state = if preserve_attempt {
                AttemptState::Preserved
            } else {
                AttemptState::CleanupPending
            };
            let moved = self.transition_attempt(
                id,
                row.row_revision,
                state,
                now,
                Some(if preserve_attempt {
                    AttemptDisposition::Preserve
                } else {
                    AttemptDisposition::Discard
                }),
                None,
                true,
            )?;
            if moved.is_none() {
                // Another writer moved the attempt between the read and the
                // write. Refuse, so the caller's transaction rolls back the
                // task settle too instead of leaving a terminal task with an
                // in-use attempt.
                return Err(StoreError::InvalidTransition(format!(
                    "attempt {id} changed while settling task {task_id}"
                )));
            }
        }
        Ok(())
    }

    /// Cancel one task: a live task goes `cancelled` and every attempt still
    /// acquiring or in use moves to `cleanup_pending` with a discard
    /// disposition, so the cleanup pass aborts the client transfer and
    /// drops its records. A task that failed or fell short just before the
    /// cancel reached it is marked cancelled too, so its automatic retry
    /// never starts, and its kept files go to cleanup. Answers false when
    /// the task is missing, completed or already cancelled.
    pub fn cancel_task(&self, task_id: &str, now: f64) -> Result<bool, StoreError> {
        let changed = self
            .conn
            .execute(sql::CANCEL_TASK.text(), rusqlite::params![ms(now), task_id])?;
        if changed == 0 {
            let stopped = self.conn.execute(
                sql::STOP_RETRIES.text(),
                rusqlite::params![task_id, ms(now)],
            )?;
            if stopped == 0 {
                return Ok(false);
            }
            self.release_task_kept(task_id, now)?;
            self.settle_requests(task_id, TaskStatus::Cancelled, now)?;
            return Ok(true);
        }
        self.conn.execute(
            sql::CANCEL_ATTEMPTS.text(),
            rusqlite::params![ms(now), task_id],
        )?;
        self.settle_requests(task_id, TaskStatus::Cancelled, now)?;
        Ok(true)
    }

    /// Blocklist a release by source identity, pruning expired rows first,
    /// with the outcome that blocklisted it when there is one.
    ///
    /// The prune-on-write keeps the table small
    /// and the TTL self-heal lands on disk, not just filtered on read.
    #[allow(clippy::too_many_arguments)]
    pub fn record_quarantine(
        &self,
        source: &str,
        identity: &str,
        reason: &str,
        outcome: Option<TaskOutcome<'_>>,
        release_group_mbid: Option<&str>,
        now: f64,
        ttl_seconds: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::PRUNE_QUARANTINE.text(),
            rusqlite::params![ms(now - ttl_seconds)],
        )?;
        self.conn.execute(
            sql::INSERT_QUARANTINE.text(),
            rusqlite::params![
                source,
                identity,
                release_group_mbid,
                reason,
                ms(now),
                outcome.map(|outcome| outcome.reason.code()),
                outcome.map(|outcome| outcome.text),
            ],
        )?;
        Ok(())
    }

    /// Live `(source, identity)` blocklist pairs for fast scorer lookup.
    pub fn load_quarantine_set(
        &self,
        now: f64,
        ttl_seconds: f64,
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.rows(
            sql::QUARANTINE_SET.text(),
            rusqlite::params![ms(now - ttl_seconds)],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
    }

    /// The copies a landing turned down for one album: as the wrong track,
    /// and with `not_better` also as not better than the library's copy.
    pub fn album_rejected_copies(
        &self,
        release_group_mbid: &str,
        not_better: bool,
    ) -> Result<RejectedCopies, StoreError> {
        if release_group_mbid.trim().is_empty() {
            return Ok(RejectedCopies::default());
        }
        let rows = self.rows(
            sql::ALBUM_REJECTED_COPIES.text(),
            rusqlite::params![release_group_mbid.trim(), not_better],
            sql::RejectedCopyRow::read,
        )?;
        Ok(RejectedCopies::from_handles(rows.into_iter().map(|row| {
            (row.handle_json, Reason::from_stored(&row.reason_code))
        })))
    }

    /// The stored handles of Soulseek copies a landing turned down as the
    /// wrong album for one album.
    pub fn album_wrong_album_copies(
        &self,
        release_group_mbid: &str,
    ) -> Result<Vec<String>, StoreError> {
        if release_group_mbid.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.rows(
            sql::ALBUM_WRONG_ALBUM_COPIES.text(),
            [release_group_mbid.trim()],
            |row| row.get(0),
        )
    }

    /// The stored handles of Soulseek copies the landings of one task held
    /// as a weak match.
    pub fn task_weak_match_copies(&self, task_id: &str) -> Result<Vec<String>, StoreError> {
        self.rows(sql::TASK_WEAK_MATCH_COPIES.text(), [task_id], |row| {
            row.get(0)
        })
    }

    /// Stored handles of Soulseek attempts whose files are cleaned up (at or
    /// before `completed_before`, seconds) and whose landing decided on them
    /// (not one that never started) that the leftover sweep has not checked
    /// through, with their row ids, in row order after `after`, at most
    /// `limit`.
    pub fn slskd_settled_handles(
        &self,
        after: i64,
        limit: i64,
        completed_before: f64,
    ) -> Result<Vec<(i64, String)>, StoreError> {
        let rows = self.rows(
            sql::SLSKD_SETTLED_HANDLES.text(),
            rusqlite::params![after, limit, ms(completed_before)],
            sql::SettledHandleRow::read,
        )?;
        Ok(rows
            .into_iter()
            .map(|row| (row.rowid, row.handle_json))
            .collect())
    }

    /// Mark the finished Soulseek attempts at `rows` as checked by the
    /// leftover sweep, so it never reads their files again. Sets one key in
    /// each stored handle and leaves the others as they are.
    pub fn mark_leftovers_checked(&self, rows: &[i64]) -> Result<(), StoreError> {
        let mut mark = self
            .conn
            .prepare_cached(sql::MARK_LEFTOVERS_CHECKED.text())?;
        for row in rows {
            mark.execute(rusqlite::params![row])?;
        }
        Ok(())
    }

    /// Stored handles and materialized path lists of the Soulseek attempts
    /// that are not cleaned up.
    pub fn slskd_claiming_handles(&self) -> Result<Vec<(String, String)>, StoreError> {
        let rows = self.rows(
            sql::SLSKD_CLAIMING_HANDLES.text(),
            [],
            sql::ClaimingHandleRow::read,
        )?;
        Ok(rows
            .into_iter()
            .map(|row| (row.handle_json, row.materialized_paths_json))
            .collect())
    }

    /// One page of live quarantine groups inside the 7-day blocklist window,
    /// newest first, after keyset cursor `(quarantined_at_ms, id)`, fetching up
    /// to `limit + 1` rows for `Page::cut`, plus the total count of live
    /// groups from the same pass.
    pub fn quarantine_page(
        &self,
        now: f64,
        after: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<(Vec<QuarantineRow>, u64), StoreError> {
        let cutoff = ms(now - QUARANTINE_TTL_SECONDS);
        let (before_ms, before_id) = after.unwrap_or((i64::MAX, i64::MAX));
        let fetch = i64::try_from(limit.max(1)).unwrap_or(200).saturating_add(1);
        let raw = self.rows(
            sql::QUARANTINE_PAGE.text(),
            rusqlite::params![cutoff, before_ms, before_id, fetch],
            sql::QuarantinePageRow::read,
        )?;
        let total: i64 = if let Some(first) = raw.first() {
            first.total_groups
        } else if after.is_some() {
            self.conn.query_row(
                sql::QUARANTINE_GROUP_COUNT.text(),
                rusqlite::params![cutoff],
                |row| row.get(0),
            )?
        } else {
            0
        };
        let rows = raw.into_iter().map(QuarantineRow::from).collect();
        Ok((rows, u64::try_from(total).unwrap_or(0)))
    }

    /// Clear an album's blocklist on manual retry: an explicit "try again"
    /// reconsiders releases the failed attempt quarantined. Album scope
    /// only - a per-track retry must not wipe the album's blocklist, and
    /// auto-retry never clears it.
    pub fn delete_quarantine_for_album(&self, release_group_mbid: &str) -> Result<i64, StoreError> {
        let removed = self.conn.execute(
            sql::DELETE_QUARANTINE_FOR_ALBUM.text(),
            rusqlite::params![release_group_mbid],
        )?;
        Ok(removed as i64)
    }

    /// Lift the album's blocklist entries for another edition (a song may
    /// be taken from any edition of its album) and for a quality outside the
    /// range (the person may have widened it).
    pub fn delete_refusals_for_album(&self, release_group_mbid: &str) -> Result<i64, StoreError> {
        let removed = self.conn.execute(
            sql::DELETE_REFUSALS_FOR_ALBUM.text(),
            rusqlite::params![release_group_mbid],
        )?;
        Ok(removed as i64)
    }

    /// Every distinct reason spelling the journal stores.
    pub fn stored_reason_spellings(&self) -> Result<Vec<String>, StoreError> {
        self.rows(sql::STORED_REASONS.text(), [], |row| row.get(0))
    }

    /// Retryable tasks: the newest task per target (album, or track plus
    /// user) when that newest task is terminal `failed`/`partial` under
    /// the retry ceiling and not hidden by Clear; a hidden newer task still
    /// counts as the newest. Oldest first so the most overdue retry goes
    /// first. Upgrades are excluded on both sides: a failed upgrade never
    /// auto-retries, and a newer upgrade cannot suppress a user task's
    /// legitimate retry.
    pub fn list_retryable(&self, max_retry_count: i64) -> Result<Vec<TaskRow>, StoreError> {
        self.rows(
            sql::RETRYABLE.text(),
            rusqlite::params![max_retry_count],
            TaskRow::from_row,
        )
    }

    /// Failed album tasks the retry pass never looks at again: past the retry
    /// ceiling, or superseded by a newer task for the same ask. Upgrades are
    /// excluded, as in [`Self::list_retryable`].
    pub fn list_settleable(&self, max_retry_count: i64) -> Result<Vec<TaskRow>, StoreError> {
        self.rows(
            sql::SETTLEABLE.text(),
            rusqlite::params![max_retry_count],
            TaskRow::from_row,
        )
    }

    /// The retry anchor of one task while it is still the newest task for
    /// its target, so the wanted view can show when its retry is due.
    /// `None` once a successor exists or for an upgrade.
    pub fn retry_anchor(&self, task_id: &str) -> Result<Option<RetryAnchor>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::RETRY_ANCHOR.text(),
                rusqlite::params![task_id],
                |row| {
                    Ok(RetryAnchor {
                        status: row.get(0)?,
                        retry_count: row.get(1)?,
                        completed_at: row.get::<_, Option<i64>>(2)?.map(secs),
                        updated_at: secs(row.get(3)?),
                    })
                },
            )
            .optional()?)
    }

    /// Newest task one owner started for an album or recording since a
    /// time (epoch seconds).
    pub fn task_since(
        &self,
        owner: &str,
        kind: &str,
        key: &str,
        since: f64,
    ) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::TASK_SINCE.text(),
                rusqlite::params![owner, kind, key, ms(since)],
                |row| row.get(0),
            )
            .optional()?)
    }
}
