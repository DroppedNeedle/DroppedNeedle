//! Library Management job routes: make a preview from a profile, page
//! through its files, apply or discard it, get a new token for it, read
//! the history and results of applied jobs, and undo an applied job.
//!
//! Every route is admin-only. Store and file work runs on a
//! blocking thread.

mod dto;
pub use dto::*;

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::Admin;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};

use super::blocking;
use super::operations::{OperationView, job_view};
use crate::management::models::{
    AlbumFilter, HistoryFilter, ItemFilter, ManagementError, UndoRequest,
};
use crate::management::overview::ManagementOverviewResponse;
use crate::management::sample::{ManagementSampleReceiptResponse, SamplePreviewRequest};
use crate::management::service::{
    ALBUM_PAGE_DEFAULT, ALBUM_PAGE_MAX, ApplyRequest, DirectOrganizeRequest, HISTORY_MAX,
    Management, PAGE_MAX, PreviewRequest,
};
use crate::wiring::LibraryServices;

/// Management routes.
pub fn routes() -> Routes<LibraryServices> {
    Routes::new()
        .admin(routes!(get_management_overview))
        .admin(routes!(create_management_preview))
        .admin(routes!(get_management_preview))
        .admin(routes!(list_management_preview_items))
        .admin(routes!(list_management_preview_albums))
        .admin(routes!(replan_management_preview_album))
        .admin(routes!(discard_management_preview))
        .admin(routes!(apply_management_preview))
        .admin(routes!(reissue_management_preview))
        .admin(routes!(replan_failed_management_job))
        .admin(routes!(replan_blocked_management_operation))
        .admin(routes!(direct_organize_management))
        .admin(routes!(preview_management_sample))
        .admin(routes!(list_management_operations))
        .admin(routes!(get_management_operation))
        .admin(routes!(list_management_operation_results))
        .admin(routes!(undo_management_operation))
}

impl From<ManagementError> for ApiError {
    fn from(error: ManagementError) -> Self {
        match error {
            ManagementError::NotFound(_) => ApiError::not_found(),
            ManagementError::Invalid(message) => ApiError::invalid_input(message),
            ManagementError::Conflict(message) => ApiError::conflict(message),
            ManagementError::Forbidden(message) => ApiError::forbidden(message),
            // An apply that would begin past the preview's expiry, a CAS
            // mismatch on inline re-plan, or a wide run selecting only disabled
            // folders is refused with 409 Conflict.
            ManagementError::Refused(reason)
                if reason == crate::management::service::PREVIEW_EXPIRED
                    || reason == crate::management::service::STALE_REVISION
                    || reason == crate::management::service::NO_MANAGED_FOLDERS =>
            {
                super::error::refused(axum::http::StatusCode::CONFLICT, reason)
            }
            ManagementError::Refused(reason) => {
                super::error::refused(axum::http::StatusCode::BAD_REQUEST, reason)
            }
            ManagementError::Store(cause) => ApiError::internal(cause),
            ManagementError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
            error @ ManagementError::BinsUnknown(_) => {
                ApiError::unavailable(Unavailable::ServerBusy, error.to_string())
            }
        }
    }
}

/// Live DB-only overview of Library Management pipeline counts, per-root
/// summaries, active job, and recent undoable apply handle.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/overview",
    responses(
        (status = 200, description = "Library management overview", body = ManagementOverviewResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn get_management_overview(
    State(management): State<Management>,
    _caller: Admin,
) -> Result<Json<ManagementOverviewResponse>, ApiError> {
    let overview = blocking(move || management.overview()).await?;
    Ok(Json(overview))
}

/// Make a management preview. Planning runs in the background; poll the
/// preview until it is ready.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/previews",
    request_body = ManagementPreviewCreateBody,
    responses(
        (status = 200, description = "Preview queued", body = ManagementPreviewCreatedResponse),
        (status = 400, description = "Bad selection, profile or destination"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 409, description = "Settings or library policy changed since the page loaded, the library is off, or no managed folders are enabled (NO_MANAGED_FOLDERS)"),
    )
)]
pub async fn create_management_preview(
    State(management): State<Management>,
    caller: Admin,
    ValidJson(body): ValidJson<ManagementPreviewCreateBody>,
) -> Result<Json<ManagementPreviewCreatedResponse>, ApiError> {
    let request = PreviewRequest {
        selection: body.selection,
        profile_id: body.profile_id.filter(|id| !id.trim().is_empty()),
        expected_settings_revision: body.expected_settings_revision,
        expected_policy_revision: body.expected_policy_revision,
        idempotency_key: body.idempotency_key.filter(|key| !key.trim().is_empty()),
        target_root_id: body.target_root_id.filter(|root| !root.is_empty()),
        overrides: body.overrides,
        include_organized: body.include_organized,
        fetch_online: body.fetch_online,
        stale_rules_only: body.stale_rules_only,
    };
    let handle = blocking(move || management.create_preview(request, caller.user_id())).await?;
    Ok(Json(handle.into()))
}

/// One preview with its summary.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/previews/{job_id}",
    params(("job_id" = String, Path, description = "Management job id")),
    responses(
        (status = 200, description = "Preview", body = ManagementJobView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
    )
)]
pub async fn get_management_preview(
    State(management): State<Management>,
    _caller: Admin,
    Path(job_id): Path<String>,
) -> Result<Json<ManagementJobView>, ApiError> {
    let reader = management.clone();
    let detail = blocking(move || reader.detail(&job_id)).await?;
    let refreshes = management.external_refreshes(&detail.refresh_jobs).await?;
    let mut view = ManagementJobView::from(detail);
    view.external_refreshes = refreshes;
    Ok(Json(view))
}

fn item_filter(query: &ManagementItemsQuery) -> ItemFilter {
    ItemFilter {
        eligibility: query.eligibility,
        reason_code: query.reason_code.clone(),
        root_id: query.root_id.clone(),
        album_id: query.album_id.clone(),
        artist_id: query.artist_id.clone(),
        audio_format: query.audio_format.clone(),
        change_kind: query.change_kind.map(|kind| kind.as_str().to_owned()),
        scope: query.scope,
    }
}

/// A page of the files a preview planned.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/previews/{job_id}/items",
    params(("job_id" = String, Path, description = "Management job id"), ManagementItemsQuery),
    responses(
        (status = 200, description = "Planned files", body = Page<ManagementPlanItemView>),
        (status = 400, description = "Bad filter or cursor"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
    )
)]
pub async fn list_management_preview_items(
    State(management): State<Management>,
    _caller: Admin,
    Path(job_id): Path<String>,
    ValidQuery(query): ValidQuery<ManagementItemsQuery>,
) -> Result<Json<Page<ManagementPlanItemView>>, ApiError> {
    let filter = item_filter(&query);
    let (after, limit) = ordinal_paging(query.limit, query.cursor.as_deref())?;
    let page = blocking(move || management.items(&job_id, after, limit, &filter)).await?;
    Ok(Json(Page::new(
        page.items.into_iter().map(Into::into).collect(),
        page.next_after_ordinal,
    )))
}

/// The ordinal a job's file page starts after, and its size.
fn ordinal_paging(limit: Option<u32>, cursor: Option<&str>) -> Result<(i64, i64), ApiError> {
    let paging = PageRequest::<i64>::read(limit, cursor, 100, PAGE_MAX as usize)?;
    Ok((paging.after.unwrap_or(-1), paging.limit as i64))
}

/// A page of a preview's planned files grouped by album bundle.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/previews/{job_id}/albums",
    params(("job_id" = String, Path, description = "Management job id"), ManagementPreviewAlbumsQuery),
    responses(
        (status = 200, description = "Album-grouped planned files", body = Page<ManagementPlanAlbumView>),
        (status = 400, description = "Bad filter or cursor"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
    )
)]
pub async fn list_management_preview_albums(
    State(management): State<Management>,
    _caller: Admin,
    Path(job_id): Path<String>,
    ValidQuery(query): ValidQuery<ManagementPreviewAlbumsQuery>,
) -> Result<Json<Page<ManagementPlanAlbumView>>, ApiError> {
    let paging = PageRequest::<i64>::read(
        query.limit,
        query.cursor.as_deref(),
        ALBUM_PAGE_DEFAULT,
        ALBUM_PAGE_MAX as usize,
    )?;
    let after = paging.after.or(query.after_bundle_ordinal).unwrap_or(-1);
    let filter = AlbumFilter {
        bucket: query.bucket,
        risk: query.risk,
        root_id: query.root_id.filter(|value| !value.trim().is_empty()),
        change_kind: query.change_kind.map(|kind| kind.as_str().to_owned()),
        search: query.search.filter(|value| !value.trim().is_empty()),
    };
    let limit = paging.limit as i64;
    let page = blocking(move || management.albums(&job_id, after, limit, &filter)).await?;
    Ok(Json(Page::new(
        page.albums.into_iter().map(Into::into).collect(),
        page.next_after_bundle_ordinal,
    )))
}

/// Re-plan a single album in place inside a ready preview.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/previews/{job_id}/albums/{album_id}/replan",
    params(
        ("job_id" = String, Path, description = "Management job id"),
        ("album_id" = String, Path, description = "Local album id"),
    ),
    request_body = ManagementReplanAlbumBody,
    responses(
        (status = 200, description = "Re-planned album bundle", body = ManagementReplanAlbumResponse),
        (status = 400, description = "Bad action or alternate path"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job or album"),
        (status = 409, description = "Stale revision, expired preview, or library off"),
    )
)]
pub async fn replan_management_preview_album(
    State(management): State<Management>,
    _caller: Admin,
    Path((job_id, album_id)): Path<(String, String)>,
    ValidJson(body): ValidJson<ManagementReplanAlbumBody>,
) -> Result<Json<ManagementReplanAlbumResponse>, ApiError> {
    let result = blocking(move || {
        management.replan_preview_album(
            &job_id,
            &album_id,
            body.expected_operation_row_revision,
            body.action,
        )
    })
    .await?;
    Ok(Json(result.into()))
}

/// Set a preview aside without changing any file.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/previews/{job_id}/discard",
    params(("job_id" = String, Path, description = "Management job id")),
    request_body = ManagementDiscardBody,
    responses(
        (status = 200, description = "Discarded preview", body = ManagementJobView),
        (status = 400, description = "Bad body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
        (status = 409, description = "Stale revision or already applying"),
    )
)]
pub async fn discard_management_preview(
    State(management): State<Management>,
    _caller: Admin,
    Path(job_id): Path<String>,
    ValidJson(body): ValidJson<ManagementDiscardBody>,
) -> Result<Json<ManagementJobView>, ApiError> {
    let detail =
        blocking(move || management.discard(&job_id, body.expected_operation_row_revision)).await?;
    Ok(Json(detail.into()))
}

/// Apply a ready preview: its albums are written one at a time in the
/// background. Watch the operation for progress.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/previews/{job_id}/apply",
    params(("job_id" = String, Path, description = "Management job id")),
    request_body = ManagementApplyBody,
    responses(
        (status = 200, description = "Apply queued", body = OperationView),
        (status = 400, description = "Not confirmed, or wrong token"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
        (status = 409, description = "Preview expired, stale, or nothing to write, or the library is off"),
    )
)]
pub async fn apply_management_preview(
    State(management): State<Management>,
    caller: Admin,
    Path(job_id): Path<String>,
    ValidJson(body): ValidJson<ManagementApplyBody>,
) -> Result<Json<OperationView>, ApiError> {
    let request = ApplyRequest {
        preview_token: body.preview_token,
        expected_row_revision: body.expected_operation_row_revision,
        idempotency_key: body.idempotency_key,
        confirmation: body.confirmation,
        selection: body.selection,
    };
    let job = blocking(move || management.apply(&job_id, request, caller.user_id())).await?;
    Ok(Json(job_view(&job)))
}

/// Spawn a fresh preview containing only the live albums that failed in a
/// completed job.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/jobs/{job_id}/replan-failed",
    params(("job_id" = String, Path, description = "Completed management job id")),
    request_body = ManagementReplanFailedBody,
    responses(
        (status = 200, description = "Re-plan preview queued", body = ManagementPreviewCreatedResponse),
        (status = 400, description = "Bad body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
        (status = 409, description = "Job not finished, no failed live albums remain, or library off"),
    )
)]
pub async fn replan_failed_management_job(
    State(management): State<Management>,
    caller: Admin,
    Path(job_id): Path<String>,
    ValidJson(body): ValidJson<ManagementReplanFailedBody>,
) -> Result<Json<ManagementPreviewCreatedResponse>, ApiError> {
    let handle = blocking(move || {
        management.replan_failed(&job_id, &body.idempotency_key, caller.user_id())
    })
    .await?;
    Ok(Json(handle.into()))
}

/// Spawn a fresh editable preview containing only the live albums that were
/// blocked or stale in a management job.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/operations/{job_id}/replan-blocked",
    params(("job_id" = String, Path, description = "Management job id")),
    request_body = ManagementReplanFailedBody,
    responses(
        (status = 200, description = "Re-plan preview queued", body = ManagementPreviewCreatedResponse),
        (status = 400, description = "Bad body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
        (status = 409, description = "Job still running, no blocked live albums remain, or library off"),
    )
)]
pub async fn replan_blocked_management_operation(
    State(management): State<Management>,
    caller: Admin,
    Path(job_id): Path<String>,
    ValidJson(body): ValidJson<ManagementReplanFailedBody>,
) -> Result<Json<ManagementPreviewCreatedResponse>, ApiError> {
    let handle = blocking(move || {
        management.replan_blocked(&job_id, &body.idempotency_key, caller.user_id())
    })
    .await?;
    Ok(Json(handle.into()))
}

/// Plan and directly apply up to `limit` clean confirmed albums with full
/// safety gates and undo journals.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/organize",
    request_body = ManagementDirectOrganizeBody,
    responses(
        (status = 200, description = "Direct organize job queued", body = ManagementDirectOrganizeResponse),
        (status = 400, description = "Bad selection, profile, limit or destination"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 409, description = "No clean albums available, conflicting idempotency key, library off, or no managed folders are enabled (NO_MANAGED_FOLDERS)"),
    )
)]
pub async fn direct_organize_management(
    State(management): State<Management>,
    caller: Admin,
    ValidJson(body): ValidJson<ManagementDirectOrganizeBody>,
) -> Result<Json<ManagementDirectOrganizeResponse>, ApiError> {
    let request = DirectOrganizeRequest {
        selection: body.selection,
        profile_id: body.profile_id,
        limit: body.limit,
        idempotency_key: body.idempotency_key,
        target_root_id: body.target_root_id.filter(|root| !root.is_empty()),
        overrides: body.overrides,
    };
    let handle = blocking(move || management.direct_organize(request, caller.user_id())).await?;
    Ok(Json(handle.into()))
}

/// Stateless draft preview of an unsaved profile and optional scripts against
/// a real matched album (or a built-in example when the library has none).
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/preview-sample",
    request_body = SamplePreviewRequest,
    responses(
        (status = 200, description = "Stateless 9-aspect sample receipt", body = ManagementSampleReceiptResponse),
        (status = 400, description = "Invalid profile or draft script"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Requested album not found"),
    )
)]
pub async fn preview_management_sample(
    State(management): State<Management>,
    _caller: Admin,
    ValidJson(body): ValidJson<SamplePreviewRequest>,
) -> Result<Json<ManagementSampleReceiptResponse>, ApiError> {
    let receipt = blocking(move || management.preview_sample(body)).await?;
    Ok(Json(receipt))
}

/// A new confirmation token for your own ready preview.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/previews/{job_id}/reissue",
    params(("job_id" = String, Path, description = "Management job id")),
    responses(
        (status = 200, description = "New token", body = ManagementPreviewReissueResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required, or another administrator's preview"),
        (status = 404, description = "Unknown job"),
        (status = 409, description = "Preview no longer ready"),
    )
)]
pub async fn reissue_management_preview(
    State(management): State<Management>,
    caller: Admin,
    Path(job_id): Path<String>,
) -> Result<Json<ManagementPreviewReissueResponse>, ApiError> {
    let handle = blocking(move || management.reissue(&job_id, caller.user_id())).await?;
    Ok(Json(ManagementPreviewReissueResponse {
        job_id: handle.job_id,
        preview_token: handle.preview_token,
        created_at: handle.created_at,
        expires_at: handle.expires_at,
    }))
}

/// Management history, newest first.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/operations",
    params(ManagementHistoryQuery),
    responses(
        (status = 200, description = "History page, newest first", body = Page<ManagementHistoryItemView>),
        (status = 400, description = "Bad cursor"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn list_management_operations(
    State(management): State<Management>,
    _caller: Admin,
    ValidQuery(query): ValidQuery<ManagementHistoryQuery>,
) -> Result<Json<Page<ManagementHistoryItemView>>, ApiError> {
    let paging = PageRequest::read(
        query.limit,
        query.cursor.as_deref(),
        HISTORY_MAX as usize,
        HISTORY_MAX as usize,
    )?;
    let filter = HistoryFilter {
        limit: paging.limit as i64,
        cursor: paging.after,
        origin: query.origin,
        profile_id: query.profile_id,
        root_id: query.root_id,
        state: query.state,
        mode: query.mode,
        created_from: query.created_from,
        created_to: query.created_to,
    };
    let (items, next) = blocking(move || management.history(filter)).await?;
    Ok(Json(Page::new(
        items.into_iter().map(Into::into).collect(),
        next,
    )))
}

/// One management operation.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/operations/{job_id}",
    params(("job_id" = String, Path, description = "Management job id")),
    responses(
        (status = 200, description = "Operation", body = ManagementJobView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
    )
)]
pub async fn get_management_operation(
    State(management): State<Management>,
    caller: Admin,
    Path(job_id): Path<String>,
) -> Result<Json<ManagementJobView>, ApiError> {
    get_management_preview(State(management), caller, Path(job_id)).await
}

/// A page of an applied operation's files with their outcome.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/operations/{job_id}/results",
    params(("job_id" = String, Path, description = "Management job id"), ManagementResultsQuery),
    responses(
        (status = 200, description = "Results", body = Page<ManagementResultItemView>),
        (status = 400, description = "Bad scope or cursor"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
    )
)]
pub async fn list_management_operation_results(
    State(management): State<Management>,
    _caller: Admin,
    Path(job_id): Path<String>,
    ValidQuery(query): ValidQuery<ManagementResultsQuery>,
) -> Result<Json<Page<ManagementResultItemView>>, ApiError> {
    let (after, limit) = ordinal_paging(query.limit, query.cursor.as_deref())?;
    let scope = query.scope;
    let failed = query.failed;
    let page = blocking(move || management.results(&job_id, after, limit, scope, failed)).await?;
    Ok(Json(Page::new(
        page.items.into_iter().map(Into::into).collect(),
        page.next_after_ordinal,
    )))
}

/// Undo an applied operation directly when clean, or return a needs-review
/// breakdown when any bundle is blocked; in `preview` mode, queue a standard
/// undo preview.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/operations/{job_id}/undo",
    params(("job_id" = String, Path, description = "Management job id")),
    request_body = ManagementUndoBody,
    responses(
        (status = 200, description = "Undo queued, previewed, or needs review", body = ManagementUndoResponse),
        (status = 400, description = "Bad body or invalid bundle selection"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
        (status = 409, description = "Not a finished apply, already undone, undo in progress, or the library is off"),
    )
)]
pub async fn undo_management_operation(
    State(management): State<Management>,
    caller: Admin,
    Path(job_id): Path<String>,
    ValidJson(body): ValidJson<ManagementUndoBody>,
) -> Result<Json<ManagementUndoResponse>, ApiError> {
    let request = UndoRequest {
        expected_row_revision: body.expected_operation_row_revision,
        idempotency_key: body.idempotency_key,
        mode: body.mode,
        bundle_ordinals: body.bundle_ordinals,
    };
    let outcome = blocking(move || management.undo(&job_id, request, caller.user_id())).await?;
    Ok(Json(outcome.into()))
}
