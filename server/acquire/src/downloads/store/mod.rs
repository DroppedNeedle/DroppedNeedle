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

use std::cell::RefCell;

use rusqlite::{Connection, OptionalExtension, Row};

use super::source_tag::SourceTag;
use super::sql;
use super::state::{AttemptDisposition, AttemptState, TaskStatus};
use super::watchdog::RetryPolicy;
use crate::db::secs_f64_from_ms as secs;
use crate::dispatch::DispatchOrigin;
use crate::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
    NotificationSink,
};
use crate::reason::Reason;
use crate::requests::settle::{Fulfilled, SettledTask, on_task_settled, task_request_key};
use droppedneedle_kernel::db::DbError;

mod attempts_and_quarantine;
mod tasks;

/// Policy toggles selecting which past landing rejections and discarded holds
/// [`DownloadStore::album_rejected_copies_filtered`] includes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RejectedCopiesFilter {
    pub not_better: bool,
    pub suspect_transcode: bool,
    pub lower_dynamic_range: bool,
    pub corrupt: bool,
    /// Current `dynamic_range_drop_threshold` when `lower_dynamic_range` is
    /// active; past rejections recorded under a stricter threshold are skipped.
    pub dr_threshold: Option<u8>,
}

impl RejectedCopiesFilter {
    /// Active automatic-blocklist filter for a live [`DownloadPolicy`].
    /// `lower_dynamic_range` is gated on `not_better` (`DispatchOrigin::Upgrade`)
    /// so fresh non-upgrade downloads never stay blocked by an old upgrade's
    /// DR guard after the library copy was deleted.
    #[must_use]
    pub const fn from_policy(
        policy: &droppedneedle_kernel::runtime_config::sections::DownloadPolicy,
        not_better: bool,
    ) -> Self {
        use droppedneedle_kernel::runtime_config::sections::ForensicGateMode;
        let dr_on = not_better && !matches!(policy.protect_dynamic_range, ForensicGateMode::Off);
        let clamped = if policy.dynamic_range_drop_threshold < 1 {
            1
        } else if policy.dynamic_range_drop_threshold > 10 {
            10
        } else {
            policy.dynamic_range_drop_threshold
        };
        Self {
            not_better,
            suspect_transcode: !matches!(policy.lossless_transcode_check, ForensicGateMode::Off),
            lower_dynamic_range: dr_on,
            corrupt: !matches!(policy.flac_md5_check, ForensicGateMode::Off),
            dr_threshold: if dr_on { Some(clamped as u8) } else { None },
        }
    }

    /// Include every rejection reason (used to badge candidates in manual Pick
    /// a source while still keeping them visible).
    #[must_use]
    pub const fn all() -> Self {
        Self {
            not_better: true,
            suspect_transcode: true,
            lower_dynamic_range: true,
            corrupt: true,
            dr_threshold: None,
        }
    }
}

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
    /// Last outcome, typed, when recorded.
    pub outcome_code: Option<Reason>,
    /// Why the task exists.
    pub origin: DispatchOrigin,
}

/// What surgically cancelling one Audio Health replacement target did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NarrowHealthReplaceOutcome {
    /// No live task targets the track.
    NotFound,
    /// The task is already importing and cannot be cancelled.
    Importing,
    /// The last target was removed and the task was cancelled.
    TaskCancelled {
        task_id: String,
        search_job_id: Option<String>,
    },
    /// The track was removed from the task's plan; other targets remain.
    Narrowed {
        task_id: String,
        remaining_tracks: usize,
    },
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
    retry_policy: Option<RetryPolicy>,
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
            retry_policy: None,
        }
    }

    /// Construct a write-side store carrying precomputed notification interest
    /// and the current [`RetryPolicy`].
    pub(crate) fn for_write(
        conn: &'conn Connection,
        notify_mask: u32,
        retry_policy: Option<RetryPolicy>,
    ) -> Self {
        Self {
            conn,
            fulfilled: RefCell::new(Vec::new()),
            notifications: RefCell::new(Vec::new()),
            notify_mask,
            retry_policy,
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
            && let Some(policy) = &self.retry_policy
            && let Some(task_row) = self.get_task(task_id)?
        {
            let effective_reason = outcome.map(|o| o.reason).or(task_row.outcome_code);
            (task_row.retry_count
                >= i64::from(policy.effective_max_attempts(effective_reason, task_row.origin)))
            .then(|| effective_reason.map(Reason::code))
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
}
