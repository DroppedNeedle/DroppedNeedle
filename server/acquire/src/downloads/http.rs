//! Download queue HTTP: the queue list and task views, the per-task
//! actions (cancel, retry, next source, reimport), the bulk actions
//! (clear, stop all retries, retry all failed), the activity summary, the
//! admin quarantine list, and the quality-upgrade worklist and asks.
//! Manual album searches are in [`super::search_http`]; held files are in
//! [`crate::held`].
//!
//! Every route sits inside the session gate. Admins see and act on every
//! task, everyone else on their own (another user's task answers 403).
//! Reimport and quarantine are admin only. Live
//! updates come over the shared event stream (`downloads.changed` and
//! `download_progress`), not a per-task stream.

use std::sync::Arc;

use axum::{
    Json,
    extract::{FromRef, Path, State},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::journal::Journal;
use super::landing_rows::ImportOutcome;
use super::quarantine::{release_display_name, soulseek_display};
use super::queue::{DownloadQueue, QueueError, TaskView};
use super::queue_rows::{ListFilter, Viewer};
use super::source_tag::SourceTag;
use super::state::TaskStatus;
use super::store::QuarantineRow;
use super::upgrades::{UpgradeAsk, UpgradeError, UpgradeOutcome, Upgrades};
use crate::dispatch::{DispatchOrigin, DispatchTarget};
use crate::downloads::worker::{DownloadWorker, ReimportError};
use crate::probes::{DownloadClientIssue, ProbeCache};
use crate::reason::{Reason, ReasonKind};
use crate::requests::error::RequestsError;
use droppedneedle_auth::{Admin, Curator, Principal, User};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};

/// Reimport outcome: the task as the import left it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReimportResponse {
    /// Whether the files reached the library (`completed` or `partial`).
    pub success: bool,
    /// Task status after the import.
    pub status: TaskStatus,
    /// Why the import did not complete, when it did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<DownloadTaskReason>,
}

/// Why a download task sits where it does: the reason, its kind, one
/// plain sentence and what to do about it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DownloadTaskReason {
    pub code: Reason,
    pub kind: ReasonKind,
    /// What happened, in one sentence.
    pub text: String,
    /// What the person can do about it.
    pub action: String,
}

impl From<Reason> for DownloadTaskReason {
    fn from(reason: Reason) -> Self {
        Self {
            code: reason,
            kind: reason.kind(),
            text: reason.message().to_owned(),
            action: reason.action().to_owned(),
        }
    }
}

/// What the import decided about the task's newest landing.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ImportDecisionView {
    /// `imported`, `partial`, `held`, `rejected` or `deferred`.
    pub outcome: ImportOutcome,
    /// Why, when the landing was not a clean import.
    pub reason_code: Option<Reason>,
    /// The reason as a plain sentence.
    pub reason_text: Option<String>,
    /// What to do about it.
    pub reason_action: Option<String>,
    /// Specifics (which file, which marker), never the explanation.
    pub detail: Option<String>,
    pub files_total: i64,
    pub files_imported: i64,
    pub files_held: i64,
    /// Decision time (unix seconds).
    pub decided_at: f64,
}

/// One download task as the queue shows it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DownloadTaskResponse {
    pub id: String,
    pub user_id: String,
    /// `album` or `track`.
    pub download_type: String,
    /// `soulseek`, `usenet`, `deezer` or `plugin:<key>`.
    pub source: String,
    /// What started the download.
    pub origin: DispatchOrigin,
    pub release_group_mbid: String,
    pub release_mbid: Option<String>,
    /// Whether this album download is explicitly pinned to `release_mbid`.
    pub edition_pinned: bool,
    pub release_track_mbid: Option<String>,
    pub recording_mbid: Option<String>,
    pub artist_mbid: Option<String>,
    pub artist_name: String,
    pub album_title: String,
    pub track_title: Option<String>,
    pub year: Option<i64>,
    pub status: TaskStatus,
    pub progress_percent: i64,
    pub total_size_bytes: Option<i64>,
    pub downloaded_bytes: i64,
    pub files_total: i64,
    pub files_completed: i64,
    pub files_failed: i64,
    pub source_username: Option<String>,
    pub search_job_id: Option<String>,
    pub candidate_index: Option<i64>,
    /// The worker's last outcome. Show `reason` instead.
    pub outcome_code: Option<Reason>,
    pub retry_count: i64,
    pub created_at: f64,
    pub updated_at: f64,
    pub completed_at: Option<f64>,
    /// When the next automatic retry is due, if one will run.
    pub next_retry_at: Option<f64>,
    /// Automatic retries allowed in all (0 when auto-retry is off).
    pub retry_max: i64,
    /// `not_tracked`, `in_use`, `pending`, `complete`, `preserved` or
    /// `needs_attention`: how far cleanup of the source files got.
    pub acquisition_cleanup_state: String,
    pub quality_format: Option<String>,
    pub quality_bitrate: Option<i64>,
    pub quality_bit_depth: Option<i64>,
    pub quality_sample_rate: Option<i64>,
    pub advertised_queue_depth: Option<i64>,
    pub queue_position_start: Option<i64>,
    pub queue_position_end: Option<i64>,
    /// Waiting in the peer's upload queue with no bytes yet.
    pub remote_queued: bool,
    /// Attempts made so far.
    pub attempt_number: i64,
    /// Attempts the task may make in all.
    pub attempt_total: i64,
    /// Whether another source may still be tried.
    pub has_next_source: bool,
    /// Files of this task, or of another task for the same ask, wait in
    /// the held list for a decision.
    pub held_for_review: bool,
    pub wrong_product_verdict_at: Option<f64>,
    pub wrong_product_detail: Option<String>,
    /// Why the task sits where it does, when that needs saying.
    pub reason: Option<DownloadTaskReason>,
    /// The import's decision on the newest landing.
    pub decision: Option<ImportDecisionView>,
    /// A library album whose edition is a guess of this album, though its
    /// files name another: "You may have this".
    pub maybe_have: Option<MaybeHaveView>,
}

/// A library album that may already be the one a download hunts for.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MaybeHaveView {
    pub album_id: String,
    pub title: String,
}

const DECISION_LOG_DETAIL: &str = "The server log has the details.";

fn scrub_decision_detail(reason_code: Option<Reason>, detail: Option<String>) -> Option<String> {
    let raw = detail.filter(|text| !text.trim().is_empty())?;
    let internal = reason_code.is_some_and(|reason| {
        reason.kind() == ReasonKind::Library
            || matches!(
                reason,
                Reason::JournalUnreadable | Reason::SettingsUnreadable
            )
    });
    if internal {
        Some(DECISION_LOG_DETAIL.to_owned())
    } else {
        Some(raw)
    }
}

impl From<TaskView> for DownloadTaskResponse {
    fn from(view: TaskView) -> Self {
        let TaskView {
            row,
            facts,
            next_retry_at,
            retry_max,
            attempt_total,
            reason,
            reason_text,
        } = view;
        let (task, extras) = (row.task, row.extras);
        let will_retry = next_retry_at.is_some();
        let can_reimport = matches!(task.status, TaskStatus::Failed | TaskStatus::Partial)
            && facts.attempts > 0
            && matches!(
                facts.cleanup_state.as_deref(),
                Some("preserved" | "pending")
            );
        let task_status = task.status;
        Self {
            id: task.id,
            user_id: task.user_id,
            download_type: task.download_type,
            source: task.source,
            origin: task.origin,
            release_group_mbid: task.release_group_mbid,
            release_mbid: extras.release_mbid,
            edition_pinned: extras.edition_pinned,
            release_track_mbid: extras.release_track_mbid,
            recording_mbid: task.recording_mbid,
            artist_mbid: extras.artist_mbid,
            artist_name: task.artist_name,
            album_title: task.album_title,
            track_title: extras.track_title,
            year: extras.year,
            status: task.status,
            progress_percent: task.progress_percent,
            total_size_bytes: task.total_size_bytes,
            downloaded_bytes: task.downloaded_bytes,
            files_total: extras.files_total,
            files_completed: extras.files_completed,
            files_failed: extras.files_failed,
            source_username: task.source_username,
            search_job_id: task.search_job_id,
            candidate_index: task.candidate_index,
            outcome_code: task.outcome_code,
            retry_count: task.retry_count,
            created_at: task.created_at,
            updated_at: task.updated_at,
            completed_at: task.completed_at,
            next_retry_at,
            retry_max,
            acquisition_cleanup_state: facts
                .cleanup_state
                .unwrap_or_else(|| "not_tracked".to_owned()),
            quality_format: task.quality_format,
            quality_bitrate: extras.quality_bitrate,
            quality_bit_depth: extras.quality_bit_depth,
            quality_sample_rate: extras.quality_sample_rate,
            advertised_queue_depth: extras.advertised_queue_depth,
            queue_position_start: extras.queue_position_start,
            queue_position_end: extras.queue_position_end,
            remote_queued: extras.remote_queued,
            attempt_number: facts.attempts,
            attempt_total,
            has_next_source: facts.attempts < attempt_total,
            held_for_review: facts.held_for_review,
            wrong_product_verdict_at: extras.wrong_product_verdict_at,
            wrong_product_detail: extras.wrong_product_detail,
            reason: reason.map(|reason| {
                let mut view = DownloadTaskReason::from(reason);
                if let Some(text) = reason_text {
                    view.text = text;
                }
                view.action =
                    super::reasons::task_action(reason, task_status, will_retry, can_reimport)
                        .to_owned();
                view
            }),
            decision: facts.decision.map(|decision| ImportDecisionView {
                outcome: decision.outcome,
                reason_code: decision.reason_code,
                reason_text: decision
                    .reason_code
                    .map(|reason| reason.message().to_owned()),
                reason_action: decision.reason_code.map(|reason| {
                    super::reasons::task_action(reason, task_status, will_retry, can_reimport)
                        .to_owned()
                }),
                detail: scrub_decision_detail(decision.reason_code, decision.detail),
                files_total: decision.files_total,
                files_imported: decision.files_imported,
                files_held: decision.files_held,
                decided_at: decision.decided_at,
            }),
            maybe_have: facts
                .doubted_guess
                .map(|(album_id, title)| MaybeHaveView { album_id, title }),
        }
    }
}

/// One page of the queue.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DownloadListResponse {
    pub items: Vec<DownloadTaskResponse>,
    pub page: i64,
    pub page_size: i64,
    /// Total matching visible tasks across all pages.
    pub total: i64,
    /// True when further pages remain after this one.
    pub has_more: bool,
    /// The whole retry backoff schedule in minutes.
    pub retry_ladder_minutes: Vec<i64>,
    /// Enabled download clients with a blocking issue, admin only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_issues: Vec<DownloadClientIssue>,
    /// True when every enabled download source is blocked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sources_paused: bool,
}

fn deserialize_optional_task_status<'de, D>(deserializer: D) -> Result<Option<TaskStatus>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    match raw.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => serde_json::from_value(serde_json::Value::String(value.to_owned()))
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

/// Queue list filters.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DownloadListQuery {
    /// Only tasks in this status.
    #[serde(default, deserialize_with = "deserialize_optional_task_status")]
    pub status: Option<TaskStatus>,
    /// Only tasks for this release group.
    pub release_group_mbid: Option<String>,
    /// 1-based page (default 1).
    pub page: Option<i64>,
    /// Tasks per page, 1 to 100 (default 20).
    pub page_size: Option<i64>,
}

/// Queue counters for the nav badge and live refresh.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DownloadActivitySummaryResponse {
    /// Moves whenever the viewer's queue changes structurally (not on
    /// byte progress). Refetch the list when it moves.
    pub revision: i64,
    pub active_count: i64,
    pub held_count: i64,
    pub failed_count: i64,
    /// The 20 albums that landed most recently, newest first.
    pub landed_release_group_mbids: Vec<String>,
}

/// Plain success.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DownloadActionResponse {
    pub success: bool,
}

/// Next-source request: the source the page showed, so a stale click
/// cannot skip the source that replaced it.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NextSourceRequest {
    pub expected_candidate_index: i64,
}

/// Next-source outcome: the task after the switch.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NextSourceResponse {
    pub success: bool,
    pub status: TaskStatus,
    pub candidate_index: Option<i64>,
}

/// Retry outcome: the new task carrying the retry.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RetryDownloadResponse {
    pub success: bool,
    pub task_id: String,
}

/// Clear outcome.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ClearDownloadsResponse {
    /// Downloads hidden.
    pub cleared: i64,
}

/// Quarantine clear outcome.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ClearQuarantineResponse {
    /// Blocklist entries removed.
    pub cleared: i64,
}

/// Stop-all-retries outcome.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct StopRetriesResponse {
    /// Scheduled retries stopped.
    pub stopped: i64,
}

/// Retry-all-failed outcome.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RetryAllResponse {
    /// Failed downloads started again.
    pub retried: i64,
}

/// One blocklisted download attempt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct QuarantineEntry {
    /// Representative row id; deleting it frees the whole attempt group.
    pub id: i64,
    /// `soulseek`, `usenet`, `deezer` or `plugin:<key>`.
    pub source: String,
    /// Album title from the release group's newest task, else the release
    /// name, else `"Unknown album"`.
    pub album_title: String,
    /// Artist name from the release group's newest task, when known.
    pub artist_name: Option<String>,
    /// Album release-group MBID, when known.
    pub release_group_mbid: Option<String>,
    /// Release name for a Usenet release, absent for other sources.
    pub release_name: Option<String>,
    /// Soulseek peer, absent for other sources.
    pub username: Option<String>,
    /// Last folder of the blocked Soulseek path, absent for other sources.
    pub folder: Option<String>,
    /// Blocked rows grouped under this attempt (file count for Soulseek).
    pub file_count: i64,
    /// The reason as a plain sentence: the check's when it is recorded.
    pub reason_text: String,
    /// Landing finding or client/plugin failure message, when it adds to the
    /// reason.
    pub detail: Option<String>,
    /// Block time (unix seconds).
    pub quarantined_at: f64,
}

impl From<QuarantineRow> for QuarantineEntry {
    fn from(row: QuarantineRow) -> Self {
        let tag = row.source.parse::<SourceTag>().ok();
        let (username, folder) = match &tag {
            Some(SourceTag::Soulseek) => soulseek_display(&row.identity),
            _ => (None, None),
        };
        let release_name = release_display_name(tag.as_ref(), &row.identity);
        let album_title = row
            .album_title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
            .or_else(|| release_name.clone())
            .unwrap_or_else(|| "Unknown album".to_owned());
        let artist_name = row
            .artist_name
            .as_deref()
            .map(str::trim)
            .filter(|artist| !artist.is_empty())
            .map(str::to_owned);
        let release_group_mbid = row
            .release_group_mbid
            .as_deref()
            .map(str::trim)
            .filter(|mbid| !mbid.is_empty())
            .map(str::to_owned);
        let reason_text = row
            .reason_code
            .map_or_else(|| quarantine_reason_text(&row.reason), Reason::message)
            .to_owned();
        let detail = quarantine_detail(row.reason_code, row.detail);
        Self {
            id: row.id,
            source: row.source,
            album_title,
            artist_name,
            release_group_mbid,
            release_name,
            username,
            folder,
            file_count: row.file_count,
            reason_text,
            detail,
            quarantined_at: row.quarantined_at,
        }
    }
}

/// Keep detail where it adds to `reason_text` (landing findings and client or
/// plugin failure messages); drop it where it only repeats the reason.
fn quarantine_detail(reason_code: Option<Reason>, detail: Option<String>) -> Option<String> {
    if matches!(
        reason_code,
        Some(
            Reason::Stalled
                | Reason::SourceFailed
                | Reason::QueueTimeout
                | Reason::Deadline
                | Reason::TracksMissing
        )
    ) {
        return None;
    }
    detail.filter(|text| !text.trim().is_empty())
}

/// The blocklist reason as a sentence.
fn quarantine_reason_text(code: &str) -> &'static str {
    match code {
        "verify_failed" => "The files failed the import checks.",
        "corrupt" => "The files were damaged or not audio.",
        "fingerprint_mismatch" => "The audio was a different recording than named.",
        "duration_mismatch" => "The track lengths did not match the album.",
        "download_failed" => "The download from this source failed.",
        "manual" => "Blocked by an admin.",
        _ => "Blocked after a failed download.",
    }
}

/// Quarantine paging.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct QuarantineQuery {
    /// The previous page's `next_cursor`.
    pub cursor: Option<String>,
    /// Entries per page, 1 to 200 (default 50); more is read as 200.
    pub limit: Option<u32>,
}

/// Router state: the queue service and the worker it runs on.
#[derive(Clone)]
pub struct DownloadsState {
    queue: DownloadQueue,
    worker: Arc<DownloadWorker>,
}

fn viewer(principal: &Principal) -> Viewer {
    Viewer {
        user_id: principal.user_id().to_owned(),
        admin: principal.is_admin(),
    }
}

impl From<QueueError> for ApiError {
    fn from(error: QueueError) -> Self {
        ApiError::from(match error {
            QueueError::NotFound => RequestsError::NotFound,
            QueueError::Forbidden(message) => RequestsError::Forbidden {
                message: message.to_owned(),
            },
            QueueError::Conflict(message) => RequestsError::Conflict { message },
            QueueError::Unavailable(cause) => RequestsError::internal(&cause),
        })
    }
}

fn page_of(value: Option<i64>, default: i64, max: i64, name: &str) -> Result<i64, ApiError> {
    let value = value.unwrap_or(default);
    if value < 1 || value > max {
        return Err(ApiError::from(RequestsError::InvalidInput {
            message: format!("{name} must be between 1 and {max}"),
        }));
    }
    Ok(value)
}

/// The viewer's download queue, active work ahead of failed/partial and
/// settled history, then newest first. Admins see every user's tasks.
/// `GET /api/v3/downloads/tasks`.
#[utoipa::path(
    get,
    tag = "downloads",
    path = "/api/v3/downloads/tasks",
    params(DownloadListQuery),
    responses((status = 200, body = DownloadListResponse))
)]
pub async fn list_tasks_handler(
    State(state): State<DownloadsState>,
    User(principal): User,
    ValidQuery(query): ValidQuery<DownloadListQuery>,
) -> Result<Json<DownloadListResponse>, ApiError> {
    let filter = ListFilter {
        status: query.status,
        release_group_mbid: query.release_group_mbid.filter(|mbid| !mbid.is_empty()),
        page: page_of(query.page, 1, i64::MAX, "page")?,
        page_size: page_of(query.page_size, 20, 100, "page_size")?,
    };
    let viewer = viewer(&principal);
    let (items, total) = state.queue.list(&viewer, &filter).await?;
    let offset = (filter.page.max(1) - 1).saturating_mul(filter.page_size);
    let has_more = offset.saturating_add(filter.page_size) < total;
    let (client_issues, sources_paused) = state.queue.source_health(&viewer);
    let retry_ladder_minutes = state.queue.retry_ladder_minutes();
    Ok(Json(DownloadListResponse {
        items: items.into_iter().map(Into::into).collect(),
        page: filter.page,
        page_size: filter.page_size,
        total,
        has_more,
        retry_ladder_minutes,
        client_issues,
        sources_paused,
    }))
}

/// Stop a download: a live one is cancelled and its transfer aborted; a
/// failed one stops retrying. The owner's wanted watch on the album stops
/// too. `POST /api/v3/downloads/tasks/{task_id}/cancel`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/tasks/{task_id}/cancel",
    params(("task_id" = String, Path, description = "Download task id")),
    responses((status = 200, body = DownloadActionResponse))
)]
pub async fn cancel_task_handler(
    State(state): State<DownloadsState>,
    User(principal): User,
    Path(task_id): Path<String>,
) -> Result<Json<DownloadActionResponse>, ApiError> {
    state.queue.cancel(&viewer(&principal), &task_id).await?;
    Ok(Json(DownloadActionResponse { success: true }))
}

/// Move a transfer that waits in a Soulseek peer's queue (no bytes yet)
/// to the next ranked source.
/// `POST /api/v3/downloads/tasks/{task_id}/next-source`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/tasks/{task_id}/next-source",
    params(("task_id" = String, Path, description = "Download task id")),
    request_body = NextSourceRequest,
    responses((status = 200, body = NextSourceResponse))
)]
pub async fn next_source_handler(
    State(state): State<DownloadsState>,
    User(principal): User,
    Path(task_id): Path<String>,
    ValidJson(body): ValidJson<NextSourceRequest>,
) -> Result<Json<NextSourceResponse>, ApiError> {
    let task = state
        .queue
        .next_source(&viewer(&principal), &task_id, body.expected_candidate_index)
        .await?;
    Ok(Json(NextSourceResponse {
        success: true,
        status: task.status,
        candidate_index: task.candidate_index,
    }))
}

/// Query parameters for retrying a settled download task.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RetryTaskQuery {
    /// Drop any pinned edition on the retried task so any official edition
    /// of the release group is accepted.
    #[serde(default)]
    pub drop_edition_pin: Option<bool>,
}

/// Retry a failed, cancelled or partial download now. Answers the new
/// task, or the download already fetching the album. An album retry clears
/// the album's blocklist first.
/// `POST /api/v3/downloads/tasks/{task_id}/retry`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/tasks/{task_id}/retry",
    params(
        ("task_id" = String, Path, description = "Download task id"),
        RetryTaskQuery,
    ),
    responses((status = 200, body = RetryDownloadResponse))
)]
pub async fn retry_task_handler(
    State(state): State<DownloadsState>,
    User(principal): User,
    Path(task_id): Path<String>,
    ValidQuery(query): ValidQuery<RetryTaskQuery>,
) -> Result<Json<RetryDownloadResponse>, ApiError> {
    let drop_pin = query.drop_edition_pin.unwrap_or(false);
    let task_id = state
        .queue
        .retry(&viewer(&principal), &task_id, drop_pin)
        .await?;
    Ok(Json(RetryDownloadResponse {
        success: true,
        task_id,
    }))
}

/// Query parameters for hiding settled downloads.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ClearDownloadsQuery {
    /// Hide only settled downloads for this release group. Omit to clear all.
    pub release_group_mbid: Option<String>,
}

/// Hide finished, stopped, partly imported and failed downloads that will
/// not run again from the queue, for one album when `release_group_mbid`
/// is given or for the whole queue otherwise. Downloads that will still
/// retry and downloads with files in Held files stay. Nothing is deleted,
/// and Retry import shows a hidden download again. Answers 409, hiding
/// nothing, while the download settings cannot be read. Admins clear every
/// user's. `POST /api/v3/downloads/clear`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/clear",
    params(ClearDownloadsQuery),
    responses(
        (status = 200, body = ClearDownloadsResponse),
        (status = 400, description = "Blank release_group_mbid"),
    )
)]
pub async fn clear_handler(
    State(state): State<DownloadsState>,
    User(principal): User,
    ValidQuery(query): ValidQuery<ClearDownloadsQuery>,
) -> Result<Json<ClearDownloadsResponse>, ApiError> {
    let release_group_mbid = match query.release_group_mbid {
        None => None,
        Some(value) => {
            if value.trim().is_empty() {
                return Err(ApiError::from(RequestsError::InvalidInput {
                    message: "release_group_mbid must not be empty".to_owned(),
                }));
            }
            Some(value)
        }
    };
    let cleared = state
        .queue
        .clear(&viewer(&principal), release_group_mbid.as_deref())
        .await?;
    Ok(Json(ClearDownloadsResponse { cleared }))
}

/// Stop every scheduled automatic retry.
/// `POST /api/v3/downloads/stop-all-retries`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/stop-all-retries",
    responses((status = 200, body = StopRetriesResponse))
)]
pub async fn stop_all_retries_handler(
    State(state): State<DownloadsState>,
    User(principal): User,
) -> Result<Json<StopRetriesResponse>, ApiError> {
    let stopped = state.queue.stop_all_retries(&viewer(&principal)).await?;
    Ok(Json(StopRetriesResponse { stopped }))
}

/// Retry every failed download that will not retry by itself, once per
/// album or track. `POST /api/v3/downloads/retry-all-failed`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/retry-all-failed",
    responses((status = 200, body = RetryAllResponse))
)]
pub async fn retry_all_failed_handler(
    State(state): State<DownloadsState>,
    User(principal): User,
) -> Result<Json<RetryAllResponse>, ApiError> {
    let retried = state.queue.retry_all_failed(&viewer(&principal)).await?;
    Ok(Json(RetryAllResponse { retried }))
}

/// Queue counters and the revision that tells the page to refetch.
/// `GET /api/v3/downloads/activity-summary`.
#[utoipa::path(
    get,
    tag = "downloads",
    path = "/api/v3/downloads/activity-summary",
    responses((status = 200, body = DownloadActivitySummaryResponse))
)]
pub async fn activity_summary_handler(
    State(state): State<DownloadsState>,
    User(principal): User,
) -> Result<Json<DownloadActivitySummaryResponse>, ApiError> {
    let summary = state.queue.activity(&viewer(&principal)).await?;
    Ok(Json(DownloadActivitySummaryResponse {
        revision: summary.revision,
        active_count: summary.active_count,
        held_count: summary.held_count,
        failed_count: summary.failed_count,
        landed_release_group_mbids: summary.landed_release_group_mbids,
    }))
}

/// The live release blocklist, grouped by blocked copy, newest first.
/// Admin only. `GET /api/v3/downloads/quarantine`.
#[utoipa::path(
    get,
    tag = "downloads",
    path = "/api/v3/downloads/quarantine",
    params(QuarantineQuery),
    responses(
        (status = 200, body = Page<QuarantineEntry>),
        (status = 400, description = "Bad cursor"),
    )
)]
pub async fn list_quarantine_handler(
    State(state): State<DownloadsState>,
    _admin: Admin,
    ValidQuery(query): ValidQuery<QuarantineQuery>,
) -> Result<Json<Page<QuarantineEntry>>, ApiError> {
    let paging = PageRequest::<(i64, i64)>::read(query.limit, query.cursor.as_deref(), 50, 200)?;
    let (rows, total) = state.queue.quarantine(paging.after, paging.limit).await?;
    let page = Page::cut(rows, paging.limit, |last| (last.quarantined_at_ms, last.id))
        .map(QuarantineEntry::from)
        .with_total(total);
    Ok(Json(page))
}

/// Remove one blocklist entry so its release may be tried again. Admin
/// only. `DELETE /api/v3/downloads/quarantine/{quarantine_id}`.
#[utoipa::path(
    delete,
    tag = "downloads",
    path = "/api/v3/downloads/quarantine/{quarantine_id}",
    params(("quarantine_id" = i64, Path, description = "Quarantine entry id")),
    responses((status = 200, body = DownloadActionResponse))
)]
pub async fn delete_quarantine_handler(
    State(state): State<DownloadsState>,
    _admin: Admin,
    Path(quarantine_id): Path<String>,
) -> Result<Json<DownloadActionResponse>, ApiError> {
    // The role check, in the extractor, comes before the id parse, so a
    // non-admin always hears 403 whatever the id.
    let id = quarantine_id
        .parse::<i64>()
        .map_err(|_| ApiError::from(RequestsError::NotFound))?;
    state.queue.delete_quarantine(id).await?;
    Ok(Json(DownloadActionResponse { success: true }))
}

/// Remove every blocklist entry so every release may be tried again.
/// Admin only. `POST /api/v3/downloads/quarantine/clear`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/quarantine/clear",
    responses((status = 200, body = ClearQuarantineResponse))
)]
pub async fn clear_quarantine_handler(
    State(state): State<DownloadsState>,
    _admin: Admin,
) -> Result<Json<ClearQuarantineResponse>, ApiError> {
    let cleared = state.queue.clear_quarantine().await?;
    Ok(Json(ClearQuarantineResponse { cleared }))
}

/// Import a failed or short-landed task's files again, right away, from
/// the files its last download left on disk (no new search or download).
/// `POST /api/v3/downloads/tasks/{task_id}/reimport`. Admin only. Missing
/// tasks and tasks with no files to reimport answer 404; a download client
/// that is no longer configured answers 409.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/tasks/{task_id}/reimport",
    params(("task_id" = String, Path, description = "Download task id")),
    responses((status = 200, body = ReimportResponse))
)]
pub async fn reimport_task_handler(
    State(state): State<DownloadsState>,
    _admin: Admin,
    Path(task_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let row = state
        .worker
        .reimport(&task_id)
        .await
        .map_err(|error| match error {
            ReimportError::Unavailable(message) => RequestsError::Conflict { message },
            ReimportError::Busy(operation) => RequestsError::Busy { operation },
            ReimportError::Journal(cause) => RequestsError::internal(&cause),
        })?;
    let Some(row) = row else {
        return Err(RequestsError::NotFound.into());
    };
    let success = matches!(row.status, TaskStatus::Completed | TaskStatus::Partial);
    Ok(Json(ReimportResponse {
        success,
        status: row.status,
        reason: (!success)
            .then_some(row.outcome_code)
            .flatten()
            .map(DownloadTaskReason::from),
    }))
}

/// One album below the quality cutoff.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CutoffUnmetItem {
    pub release_group_mbid: String,
    /// The album's worst file tier.
    pub current_tier: String,
    pub track_count: i64,
    pub artist_name: Option<String>,
    pub artist_mbid: Option<String>,
    pub album_title: Option<String>,
    pub year: Option<i64>,
}

/// The upgrade worklist.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CutoffUnmetResponse {
    /// Empty while upgrades are switched off.
    pub items: Vec<CutoffUnmetItem>,
    /// The tier albums must reach.
    pub cutoff: String,
    pub upgrade_allowed: bool,
}

/// Upgrade one album.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpgradeAlbumRequest {
    pub release_group_mbid: String,
    pub artist_name: String,
    pub album_title: String,
    pub year: Option<i64>,
    pub artist_mbid: Option<String>,
}

/// Upgrade one track.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpgradeTrackRequest {
    pub recording_mbid: String,
    pub artist_name: String,
    pub track_title: String,
    pub album_title: Option<String>,
    pub duration_seconds: Option<f64>,
    pub release_group_mbid: Option<String>,
    pub artist_mbid: Option<String>,
}

/// What an upgrade ask did.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UpgradeRequestResponse {
    /// `queued`, or `satisfied` when nothing needed queueing (the copy
    /// meets the cutoff, upgrades are off, or it is already downloading).
    pub status: String,
    pub task_id: Option<String>,
}

impl From<UpgradeError> for ApiError {
    fn from(error: UpgradeError) -> Self {
        ApiError::from(match error {
            UpgradeError::Unavailable(cause) => RequestsError::internal(&cause),
        })
    }
}

/// Albums below the quality cutoff, worst first; empty while upgrades are
/// off. Admins and trusted users. `GET /api/v3/downloads/cutoff-unmet`.
#[utoipa::path(
    get,
    tag = "downloads",
    path = "/api/v3/downloads/cutoff-unmet",
    responses((status = 200, body = CutoffUnmetResponse))
)]
pub async fn cutoff_unmet_handler(
    State(upgrades): State<Upgrades>,
    _curator: Curator,
) -> Result<Json<CutoffUnmetResponse>, ApiError> {
    let view = upgrades.cutoff_unmet().await?;
    Ok(Json(CutoffUnmetResponse {
        items: view
            .items
            .into_iter()
            .map(|item| CutoffUnmetItem {
                release_group_mbid: item.rg_mbid,
                current_tier: item.current_tier.to_owned(),
                track_count: item.track_count,
                artist_name: Some(item.artist).filter(|name| !name.is_empty()),
                artist_mbid: item.artist_mbid,
                album_title: Some(item.title),
                year: item.year,
            })
            .collect(),
        cutoff: view.cutoff,
        upgrade_allowed: view.upgrade_allowed,
    }))
}

fn upgrade_response(outcome: UpgradeOutcome) -> UpgradeRequestResponse {
    match outcome {
        UpgradeOutcome::Queued(task_id) => UpgradeRequestResponse {
            status: "queued".to_owned(),
            task_id: Some(task_id),
        },
        UpgradeOutcome::Satisfied => UpgradeRequestResponse {
            status: "satisfied".to_owned(),
            task_id: None,
        },
    }
}

fn required(value: &str, name: &str) -> Result<String, ApiError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(ApiError::from(RequestsError::InvalidInput {
            message: format!("{name} is required"),
        }));
    }
    Ok(value.to_owned())
}

/// Fetch a better copy of an album below the cutoff. Admins and trusted
/// users. `POST /api/v3/downloads/upgrade/album`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/upgrade/album",
    request_body = UpgradeAlbumRequest,
    responses((status = 200, body = UpgradeRequestResponse))
)]
pub async fn upgrade_album_handler(
    State(upgrades): State<Upgrades>,
    curator: Curator,
    ValidJson(body): ValidJson<UpgradeAlbumRequest>,
) -> Result<Json<UpgradeRequestResponse>, ApiError> {
    // Curator (FromRequestParts) runs before ValidJson (FromRequest), so a
    // plain user always hears 403 whatever they sent.
    let outcome = upgrades
        .request(UpgradeAsk {
            user_id: curator.user_id().to_owned(),
            // Lowercase, as every other ask keys an album, so the live-task
            // check finds a download of it whatever the body's case.
            target: DispatchTarget::Album {
                release_group_mbid: required(&body.release_group_mbid, "release_group_mbid")?
                    .to_ascii_lowercase(),
            },
            artist: body.artist_name,
            title: body.album_title,
        })
        .await?;
    Ok(Json(upgrade_response(outcome)))
}

/// Fetch a better copy of one track below the cutoff. Admins and trusted
/// users. `POST /api/v3/downloads/upgrade/track`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/upgrade/track",
    request_body = UpgradeTrackRequest,
    responses((status = 200, body = UpgradeRequestResponse))
)]
pub async fn upgrade_track_handler(
    State(upgrades): State<Upgrades>,
    curator: Curator,
    ValidJson(body): ValidJson<UpgradeTrackRequest>,
) -> Result<Json<UpgradeRequestResponse>, ApiError> {
    // Curator (FromRequestParts) runs before ValidJson (FromRequest), so a
    // plain user always hears 403 whatever they sent.
    let outcome = upgrades
        .request(UpgradeAsk {
            user_id: curator.user_id().to_owned(),
            target: DispatchTarget::Track {
                recording_mbid: required(&body.recording_mbid, "recording_mbid")?,
                album_version: false,
            },
            artist: body.artist_name,
            title: body.track_title,
        })
        .await?;
    Ok(Json(upgrade_response(outcome)))
}

/// What the queue and upgrade routes read, built once.
#[derive(Clone)]
pub struct DownloadsRoutes {
    queue: DownloadsState,
    upgrades: Upgrades,
}

impl DownloadsRoutes {
    /// The queue over `journal` and `worker`, upgrades through `upgrades`,
    /// and client health from `probes`.
    pub fn new(
        journal: Arc<Journal>,
        worker: Arc<DownloadWorker>,
        upgrades: Upgrades,
        probes: Arc<ProbeCache>,
    ) -> Self {
        Self {
            upgrades,
            queue: DownloadsState {
                queue: DownloadQueue::new(journal, worker.clone(), probes),
                worker,
            },
        }
    }
}

impl FromRef<DownloadsRoutes> for DownloadsState {
    fn from_ref(routes: &DownloadsRoutes) -> Self {
        routes.queue.clone()
    }
}

impl FromRef<DownloadsRoutes> for Upgrades {
    fn from_ref(routes: &DownloadsRoutes) -> Self {
        routes.upgrades.clone()
    }
}

/// Queue and upgrade routes, in the group of each handler's caller
/// extractor.
pub fn routes() -> Routes<DownloadsRoutes> {
    Routes::new()
        .curator(routes!(cutoff_unmet_handler))
        .curator(routes!(upgrade_album_handler))
        .curator(routes!(upgrade_track_handler))
        .user(routes!(list_tasks_handler))
        .user(routes!(cancel_task_handler))
        .user(routes!(next_source_handler))
        .user(routes!(retry_task_handler))
        .admin(routes!(reimport_task_handler))
        .user(routes!(clear_handler))
        .user(routes!(stop_all_retries_handler))
        .user(routes!(retry_all_failed_handler))
        .user(routes!(activity_summary_handler))
        .admin(routes!(list_quarantine_handler))
        .admin(routes!(delete_quarantine_handler))
        .admin(routes!(clear_quarantine_handler))
}
