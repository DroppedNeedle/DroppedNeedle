//! Library Management job routes: make a preview from a profile, page
//! through its files, apply or discard it, get a new token for it, read
//! the history and results of applied jobs, and preview an undo.
//!
//! Every route is admin-only. Store and file work runs on a
//! blocking thread.

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::blocking;
use super::operations::{OperationView, ReasonView, job_view};
use crate::jobs::OperationState;
use crate::jobs::{ControlRequest, ManagementPhase};
use crate::management::after_apply::ExternalRefresh;
use crate::management::models::{
    AlbumBucket, AlbumFilter, AlbumRiskTier, ApplySelection, Eligibility, HistoryFilter,
    HistoryItem, ItemFilter, ItemScope, JobDetail, ManagementError, PlannedAlbum, PlannedItem,
    PreviewHandle, ReplanAction, ResultItem, ResultState, Selection, Summary, UndoMode,
    UndoOutcome, UndoRequest,
};
use crate::management::overview::ManagementOverviewResponse;
use crate::management::reasons::ItemReason;
use crate::management::replan::ReplanAlbumResult;
use crate::management::sample::{ManagementSampleReceiptResponse, SamplePreviewRequest};
use crate::management::service::{
    ALBUM_PAGE_DEFAULT, ALBUM_PAGE_MAX, ApplyRequest, DirectOrganizeHandle, DirectOrganizeRequest,
    HISTORY_MAX, Management, PAGE_MAX, PreviewRequest,
};
use crate::wiring::LibraryServices;
use droppedneedle_auth::Admin;
use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootOverrides;

/// Management routes.
pub fn routes() -> Routes<LibraryServices> {
    Routes::new()
        .admin(routes!(get_management_overview))
        .admin(routes!(create_management_preview))
        .admin(routes!(get_management_preview))
        .admin(routes!(list_management_preview_items))
        .admin(routes!(list_management_preview_albums))
        .admin(routes!(replan_management_preview_album))
        .admin(routes!(get_management_preview_artwork))
        .admin(routes!(discard_management_preview))
        .admin(routes!(apply_management_preview))
        .admin(routes!(reissue_management_preview))
        .admin(routes!(replan_failed_management_job))
        .admin(routes!(direct_organize_management))
        .admin(routes!(preview_management_sample))
        .admin(routes!(list_management_operations))
        .admin(routes!(get_management_operation))
        .admin(routes!(list_management_operation_results))
        .admin(routes!(undo_management_operation))
        .admin(routes!(create_management_undo_preview))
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

// ---------------------------------------------------------------------------
// DTOs.
// ---------------------------------------------------------------------------

/// Make a preview.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManagementPreviewCreateBody {
    pub selection: Selection,
    /// Optional explicit profile override. When omitted or null, each folder
    /// uses its own assigned rule set and folder overrides.
    #[serde(default)]
    pub profile_id: Option<String>,
    /// The settings revision the page loaded; refused when it moved.
    pub expected_settings_revision: String,
    /// The library policy revision the page loaded; refused when it moved.
    pub expected_policy_revision: String,
    /// Makes a retried request return the same preview.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Move the files into this library folder instead of their own.
    #[serde(default)]
    pub target_root_id: Option<String>,
    /// Switches for this run only, on top of the profile.
    #[serde(default)]
    pub overrides: Option<LibraryManagementRootOverrides>,
    /// Also plan albums already organized with these settings and
    /// unchanged since. A preview of one album always plans it.
    #[serde(default)]
    pub include_organized: bool,
    /// Fetch uncached online metadata, artwork, lyrics, ReplayGain, and AcoustID
    /// during preview planning. Defaults to false (fast local-cache-only preview).
    #[serde(default)]
    pub fetch_online: bool,
    /// Plan only albums previously organized under older rules (excluding
    /// excluded and taken-over albums).
    #[serde(default)]
    pub stale_rules_only: bool,
}

/// A new preview and the token that applies it. Keep the token: it is
/// shown once (ask for a new one with reissue).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementPreviewCreatedResponse {
    pub job_id: String,
    pub preview_token: String,
    pub created_at: f64,
    pub expires_at: f64,
    /// True when the idempotency key named an existing preview.
    pub existing: bool,
}

impl From<PreviewHandle> for ManagementPreviewCreatedResponse {
    fn from(handle: PreviewHandle) -> Self {
        Self {
            job_id: handle.job_id,
            preview_token: handle.preview_token,
            created_at: handle.created_at,
            expires_at: handle.expires_at,
            existing: handle.existing,
        }
    }
}

/// A new token for a ready preview.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementPreviewReissueResponse {
    pub job_id: String,
    pub preview_token: String,
    pub created_at: f64,
    pub expires_at: f64,
}

/// A management job: a preview, an apply in progress, or a finished one.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementJobView {
    pub job_id: String,
    /// The operation state.
    pub state: OperationState,
    pub phase: ManagementPhase,
    /// `preview`, `apply`, or `undo` (v2 history may show others).
    pub mode: String,
    pub origin: String,
    pub profile_id: String,
    pub profile_name: String,
    pub profile_revision: String,
    pub settings_revision: String,
    pub catalog_revision: i64,
    pub proposed_settings_revision: Option<String>,
    pub target_root_id: Option<String>,
    /// For an undo: the operation it puts back.
    pub linked_job_id: Option<String>,
    #[schema(value_type = Object)]
    pub selection: serde_json::Value,
    pub summary: Summary,
    pub created_at: f64,
    pub updated_at: f64,
    pub expires_at: Option<f64>,
    pub expired: bool,
    /// The preview was never applied and its file list was cleared a day
    /// after it expired; the summary still counts the files.
    pub plan_cleared: bool,
    pub stale: bool,
    /// Why the preview can no longer be applied, in words.
    pub stale_reasons: Vec<String>,
    pub stale_input_count: i64,
    pub stale_sample_relative_paths: Vec<String>,
    pub ready_for_confirmation: bool,
    /// Echo this on apply, discard and undo preview.
    pub operation_row_revision: i64,
    pub operation_event_revision: i64,
    pub terminal_code: Option<String>,
    pub terminal_reason: Option<ReasonView>,
    pub worker_heartbeat_at: Option<f64>,
    pub worker_lease_expires_at: Option<f64>,
    pub worker_stalled: bool,
    pub expected_work_count: i64,
    pub completed_count: i64,
    pub succeeded_count: i64,
    pub failed_count: i64,
    pub skipped_count: i64,
    pub control_request: ControlRequest,
    /// Files whose change can still be undone.
    pub undo_available_count: i64,
    pub undo_expired_count: i64,
    pub undo_expires_at: Option<f64>,
    pub baseline_available_count: i64,
    /// Media servers asked to rescan after the apply, and how it went.
    pub external_refreshes: Vec<ExternalRefresh>,
}

impl From<JobDetail> for ManagementJobView {
    fn from(detail: JobDetail) -> Self {
        let job = detail.job;
        Self {
            job_id: job.id.clone(),
            state: job.state,
            phase: detail.phase,
            mode: detail.mode,
            origin: detail.origin,
            profile_id: detail.profile_id,
            profile_name: detail.profile_name,
            profile_revision: detail.profile_revision,
            settings_revision: detail.settings_revision,
            catalog_revision: detail.catalog_revision,
            proposed_settings_revision: detail.proposed_settings_revision,
            target_root_id: detail.target_root_id,
            linked_job_id: detail.linked_job_id,
            selection: detail.selection,
            summary: detail.summary,
            created_at: job.created_at,
            updated_at: job.updated_at,
            expires_at: detail.expires_at,
            expired: detail.expired,
            plan_cleared: detail.plan_cleared,
            stale: !detail.stale_reasons.is_empty(),
            stale_reasons: detail.stale_reasons,
            stale_input_count: detail.stale_input_count,
            stale_sample_relative_paths: detail.stale_sample_relative_paths,
            ready_for_confirmation: detail.ready_for_confirmation,
            operation_row_revision: job.row_revision,
            operation_event_revision: job.event_revision,
            terminal_reason: job
                .terminal_code
                .as_deref()
                .map(|code| crate::reasons::terminal(code).into()),
            terminal_code: job.terminal_code.clone(),
            worker_heartbeat_at: detail.heartbeat_at,
            worker_lease_expires_at: detail.lease_expires_at,
            worker_stalled: detail.worker_stalled,
            expected_work_count: job.expected_work_count,
            completed_count: job.completed_count,
            succeeded_count: job.succeeded_count,
            failed_count: job.failed_count,
            skipped_count: job.skipped_count,
            control_request: job.control_request,
            undo_available_count: detail.undo_available_count,
            undo_expired_count: detail.undo_expired_count,
            undo_expires_at: detail.undo_expires_at,
            baseline_available_count: detail.baseline_available_count,
            external_refreshes: Vec::new(),
        }
    }
}

/// Why a file is left alone or failed: a stable code, a plain sentence,
/// and what to do about it. v2 history carries only the code.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementReasonView {
    pub code: String,
    pub message: String,
    pub action: String,
}

impl From<ItemReason> for ManagementReasonView {
    fn from(reason: ItemReason) -> Self {
        Self {
            code: reason.code,
            message: reason.message,
            action: reason.action,
        }
    }
}

/// One planned file.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementPlanItemView {
    pub ordinal: i64,
    /// The album this file is planned with; albums apply as a whole.
    pub bundle_ordinal: i64,
    pub local_album_id: Option<String>,
    pub local_artist_id: Option<String>,
    pub local_track_id: Option<String>,
    pub source_root_id: Option<String>,
    pub source_relative_path: Option<String>,
    pub destination_root_id: Option<String>,
    pub destination_relative_path: Option<String>,
    pub eligibility: Eligibility,
    pub reason_code: Option<String>,
    /// The reason in words, with what to do about it.
    pub reason: Option<ManagementReasonView>,
    pub estimated_temporary_bytes: i64,
    /// `fields`: the tags the file ends up with, `[{name, value}]`.
    #[schema(value_type = Object)]
    pub desired_document: serde_json::Value,
    #[schema(value_type = Vec<Object>)]
    pub artwork_choices: Vec<serde_json::Value>,
    /// `field_mutations` (`{name, operation, before, after}`),
    /// `tags_changed`, `path_changed`, `sidecars`.
    #[schema(value_type = Object)]
    pub diff: serde_json::Value,
    /// `audio_format`, `warnings`, `blockers`, and catalog facts.
    #[schema(value_type = Object)]
    pub capability: serde_json::Value,
    #[schema(value_type = Vec<Object>)]
    pub collisions: Vec<serde_json::Value>,
    /// Uncached enrichment sources deferred during fast local-cache-only preview.
    pub will_fetch_on_apply: Vec<String>,
}

impl From<PlannedItem> for ManagementPlanItemView {
    fn from(item: PlannedItem) -> Self {
        let reason = item.facts.reason.clone();
        let fields = serde_json::to_value(&item.desired.fields).unwrap_or_default();
        let artwork_choices = item
            .desired
            .artwork
            .iter()
            .filter_map(|choice| serde_json::to_value(choice).ok())
            .collect();
        let collisions = item
            .facts
            .reason
            .as_ref()
            .and_then(|reason| {
                let classification = match reason.code.as_str() {
                    "PATH_COLLISION_IDENTICAL" => "same_path_same_content",
                    "PATH_COLLISION_DIFFERENT" => "same_path_different_content",
                    "POSITION_COLLISION" => "same_release_position_different_content",
                    "SIDECAR_COLLISION" => "sidecar_collision",
                    _ => return None,
                };
                Some(serde_json::json!({
                    "classification": classification,
                    "code": reason.code,
                    "destination_root_id": item.dest_root,
                    "destination_relative_path": item.dest_rel,
                    "message": reason.message,
                }))
            })
            .into_iter()
            .collect();
        let will_fetch_on_apply = item.diff.deferred_sources.clone();
        Self {
            ordinal: item.ordinal,
            bundle_ordinal: item.bundle_ordinal,
            local_album_id: (!item.album_id.is_empty()).then_some(item.album_id),
            local_artist_id: item.artist_id.filter(|id| !id.is_empty()),
            local_track_id: item.track_id,
            source_root_id: Some(item.source_root),
            source_relative_path: Some(item.source_rel),
            destination_root_id: item.dest_root,
            destination_relative_path: item.dest_rel,
            eligibility: item.eligibility,
            reason_code: reason.as_ref().map(|reason| reason.code.clone()),
            reason: reason
                .filter(|reason| !reason.message.is_empty())
                .map(Into::into),
            estimated_temporary_bytes: i64::try_from(item.estimated_bytes).unwrap_or(i64::MAX),
            desired_document: serde_json::json!({ "fields": fields }),
            artwork_choices,
            diff: serde_json::to_value(&item.diff).unwrap_or_default(),
            capability: serde_json::to_value(&item.facts).unwrap_or_default(),
            collisions,
            will_fetch_on_apply,
        }
    }
}

/// One album bundle in a preview, with display metadata and all of its planned files.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementPlanAlbumView {
    pub bundle_ordinal: i64,
    pub local_album_id: Option<String>,
    pub title: String,
    pub album_artist_name: Option<String>,
    pub year: Option<i64>,
    pub has_cover: bool,
    pub bucket: AlbumBucket,
    pub risk: AlbumRiskTier,
    pub will_fetch_on_apply: Vec<String>,
    pub items: Vec<ManagementPlanItemView>,
}

impl From<PlannedAlbum> for ManagementPlanAlbumView {
    fn from(album: PlannedAlbum) -> Self {
        Self {
            bundle_ordinal: album.bundle_ordinal,
            local_album_id: album.local_album_id,
            title: album.title,
            album_artist_name: album.album_artist_name,
            year: album.year,
            has_cover: album.has_cover,
            bucket: album.bucket,
            risk: album.risk,
            will_fetch_on_apply: album.will_fetch_on_apply,
            items: album.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// One file after apply.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementResultItemView {
    pub plan: ManagementPlanItemView,
    pub work_state: ResultState,
    pub failure_code: Option<String>,
    /// Why the file failed or was not written, with what to do about it.
    pub failure_reason: Option<ManagementReasonView>,
    #[schema(value_type = Object)]
    pub result: serde_json::Value,
    pub journal_states: Vec<String>,
}

impl From<ResultItem> for ManagementResultItemView {
    fn from(item: ResultItem) -> Self {
        Self {
            plan: item.plan.into(),
            work_state: item.work_state,
            failure_code: item.failure.as_ref().map(|reason| reason.code.clone()),
            failure_reason: item
                .failure
                .filter(|reason| !reason.message.is_empty())
                .map(Into::into),
            result: item.result,
            journal_states: item.journal_states,
        }
    }
}

/// One row of management history.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementHistoryItemView {
    pub operation: OperationView,
    pub mode: String,
    pub origin: String,
    pub phase: ManagementPhase,
    pub profile_id: String,
    pub profile_name: String,
    pub profile_revision: String,
    pub target_root_id: Option<String>,
    pub activation_preview: bool,
    #[schema(value_type = Object)]
    pub selection: serde_json::Value,
    pub bundle_count: i64,
    pub eligible_count: i64,
    pub warning_count: i64,
    pub blocked_count: i64,
    pub expires_at: Option<f64>,
    pub undo_available_count: i64,
    pub undo_expires_at: Option<f64>,
}

impl From<HistoryItem> for ManagementHistoryItemView {
    fn from(item: HistoryItem) -> Self {
        Self {
            operation: job_view(&item.job),
            mode: item.mode,
            origin: item.origin,
            phase: item.phase,
            profile_id: item.profile_id,
            profile_name: item.profile_name,
            profile_revision: item.profile_revision,
            target_root_id: item.target_root_id,
            activation_preview: item.activation_preview,
            selection: item.selection,
            bundle_count: item.summary.bundle_count,
            eligible_count: item.summary.eligible_count,
            warning_count: item.summary.warning_count,
            blocked_count: item.summary.blocked_count,
            expires_at: item.expires_at,
            undo_available_count: item.undo_available_count,
            undo_expires_at: item.undo_expires_at,
        }
    }
}

/// Paging through a job's files.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ManagementItemsQuery {
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
    /// Files per page, 1 to 200 (default 100); more is read as 200.
    pub limit: Option<u32>,
    pub eligibility: Option<Eligibility>,
    pub reason_code: Option<String>,
    pub root_id: Option<String>,
    pub album_id: Option<String>,
    /// Files on albums by or credited to this local artist.
    pub artist_id: Option<String>,
    pub audio_format: Option<String>,
    #[param(inline)]
    pub change_kind: Option<ChangeKind>,
    /// Only the files that change, or only the others; all when absent.
    #[param(inline)]
    pub scope: Option<ItemScope>,
}

/// What a planned file changes, to filter by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Tags,
    Path,
    Sidecars,
    Artwork,
    Lyrics,
    Replaygain,
    /// Files with nothing to change.
    NoChange,
}

impl ChangeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tags => "tags",
            Self::Path => "path",
            Self::Sidecars => "sidecars",
            Self::Artwork => "artwork",
            Self::Lyrics => "lyrics",
            Self::Replaygain => "replaygain",
            Self::NoChange => "no_change",
        }
    }
}

/// Paging through a preview's album bundles.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ManagementPreviewAlbumsQuery {
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
    /// Keyset cursor: return album bundles strictly after this `bundle_ordinal`.
    pub after_bundle_ordinal: Option<i64>,
    /// Album bundles per page, 1 to 100 (default 25); more is read as 100.
    pub limit: Option<u32>,
    #[param(inline)]
    pub bucket: Option<AlbumBucket>,
    #[param(inline)]
    pub risk: Option<AlbumRiskTier>,
    pub root_id: Option<String>,
    #[param(inline)]
    pub change_kind: Option<ChangeKind>,
    /// Case-insensitive substring filter on album title or album artist name.
    pub search: Option<String>,
}

/// Paging through a job's results.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ManagementResultsQuery {
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
    /// Files per page, 1 to 200 (default 100); more is read as 200.
    pub limit: Option<u32>,
    /// Only the files that change, or only the others; all when absent.
    #[param(inline)]
    pub scope: Option<ItemScope>,
}

/// History filters.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ManagementHistoryQuery {
    /// Rows per page, 1 to 50 (default 50); more is read as 50.
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
    pub origin: Option<String>,
    pub profile_id: Option<String>,
    pub root_id: Option<String>,
    pub state: Option<String>,
    pub mode: Option<String>,
    pub created_from: Option<f64>,
    pub created_to: Option<f64>,
}

/// Apply a ready preview.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManagementApplyBody {
    pub preview_token: String,
    pub expected_operation_row_revision: i64,
    pub idempotency_key: String,
    /// Must be true: the administrator confirmed the change.
    #[serde(default)]
    pub confirmation: bool,
    /// Optional selective bundle selection (defaults to all writable bundles).
    #[serde(default)]
    pub selection: Option<ApplySelection>,
}

/// Re-plan a single album inline inside a ready preview.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManagementReplanAlbumBody {
    pub expected_operation_row_revision: i64,
    pub action: ReplanAction,
}

/// Outcome of an inline single-album re-plan.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementReplanAlbumResponse {
    pub album: ManagementPlanAlbumView,
    pub summary: Summary,
    pub operation_row_revision: i64,
}

impl From<ReplanAlbumResult> for ManagementReplanAlbumResponse {
    fn from(result: ReplanAlbumResult) -> Self {
        Self {
            album: result.album.into(),
            summary: result.summary,
            operation_row_revision: result.operation_row_revision,
        }
    }
}

/// Spawn a fresh preview containing only the failed live albums of a completed job.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManagementReplanFailedBody {
    pub idempotency_key: String,
}

/// Plan and apply up to `limit` clean confirmed albums directly with automatic safety gates.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManagementDirectOrganizeBody {
    pub selection: Selection,
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Optional cap on how many clean confirmed albums to include in this run.
    #[serde(default)]
    pub limit: Option<usize>,
    pub idempotency_key: String,
    #[serde(default)]
    pub target_root_id: Option<String>,
    #[serde(default)]
    pub overrides: Option<LibraryManagementRootOverrides>,
}

/// Handle returned when a direct-organize run is queued.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementDirectOrganizeResponse {
    pub job_id: String,
    pub selected_album_count: usize,
    pub created_at: f64,
    pub existing: bool,
    pub operation: OperationView,
}

impl From<DirectOrganizeHandle> for ManagementDirectOrganizeResponse {
    fn from(handle: DirectOrganizeHandle) -> Self {
        Self {
            job_id: handle.job_id,
            selected_album_count: handle.selected_album_count,
            created_at: handle.created_at,
            existing: handle.existing,
            operation: job_view(&handle.job),
        }
    }
}

/// Discard a preview.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManagementDiscardBody {
    pub expected_operation_row_revision: i64,
}

/// Preview undoing an applied job.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManagementUndoPreviewBody {
    pub expected_operation_row_revision: i64,
    pub idempotency_key: String,
}

/// Undo an applied job directly when clean, or create an undo preview.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManagementUndoBody {
    pub expected_operation_row_revision: i64,
    pub idempotency_key: String,
    #[serde(default)]
    pub mode: UndoMode,
    #[serde(default)]
    pub bundle_ordinals: Option<Vec<i64>>,
}

/// One clean album bundle that can be undone directly.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementUndoCleanBundleView {
    pub bundle_ordinal: i64,
    pub local_album_id: String,
    pub album_title: String,
    pub artist_name: Option<String>,
}

/// One blocked album bundle preventing a clean direct undo.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementUndoBlockedBundleView {
    pub bundle_ordinal: i64,
    pub local_album_id: String,
    pub album_title: String,
    pub artist_name: Option<String>,
    pub reason_code: String,
    pub reason_detail: String,
}

/// Result of an undo request.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ManagementUndoResponse {
    /// All requested remaining bundles were clean and undo execution was queued.
    Queued {
        job_id: String,
        operation_row_revision: i64,
        bundle_count: usize,
        existing: bool,
    },
    /// Standard undo preview job was queued for manual review and apply.
    Preview {
        job_id: String,
        operation_row_revision: i64,
        bundle_count: usize,
        preview_token: String,
        created_at: f64,
        expires_at: f64,
        existing: bool,
    },
    /// One or more requested bundles are blocked; no undo job was created and
    /// `idempotency_key` was not consumed.
    NeedsReview {
        clean_bundles: Vec<ManagementUndoCleanBundleView>,
        blocked_bundles: Vec<ManagementUndoBlockedBundleView>,
    },
}

impl From<UndoOutcome> for ManagementUndoResponse {
    fn from(outcome: UndoOutcome) -> Self {
        match outcome {
            UndoOutcome::Queued {
                job_id,
                operation_row_revision,
                bundle_count,
                existing,
            } => Self::Queued {
                job_id,
                operation_row_revision,
                bundle_count,
                existing,
            },
            UndoOutcome::Preview {
                handle,
                operation_row_revision,
                bundle_count,
            } => Self::Preview {
                job_id: handle.job_id,
                operation_row_revision,
                bundle_count,
                preview_token: handle.preview_token,
                created_at: handle.created_at,
                expires_at: handle.expires_at,
                existing: handle.existing,
            },
            UndoOutcome::NeedsReview {
                clean_bundles,
                blocked_bundles,
            } => Self::NeedsReview {
                clean_bundles: clean_bundles
                    .into_iter()
                    .map(|bundle| ManagementUndoCleanBundleView {
                        bundle_ordinal: bundle.bundle_ordinal,
                        local_album_id: bundle.local_album_id,
                        album_title: bundle.album_title,
                        artist_name: bundle.artist_name,
                    })
                    .collect(),
                blocked_bundles: blocked_bundles
                    .into_iter()
                    .map(|bundle| ManagementUndoBlockedBundleView {
                        bundle_ordinal: bundle.bundle_ordinal,
                        local_album_id: bundle.local_album_id,
                        album_title: bundle.album_title,
                        artist_name: bundle.artist_name,
                        reason_code: bundle.reason_code,
                        reason_detail: bundle.reason_detail,
                    })
                    .collect(),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Handlers.
// ---------------------------------------------------------------------------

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

/// The cover art one planned file embeds or writes, as the preview lists
/// it by hash.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/previews/{job_id}/items/{ordinal}/artwork/{sha256}",
    params(
        ("job_id" = String, Path, description = "Management job id"),
        ("ordinal" = i64, Path, description = "Planned file ordinal"),
        ("sha256" = String, Path, description = "Artwork hash from artwork_choices"),
    ),
    responses(
        (status = 200, description = "The planned image", content_type = "image/jpeg"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job, file or artwork"),
    )
)]
pub async fn get_management_preview_artwork(
    State(management): State<Management>,
    _caller: Admin,
    Path((job_id, ordinal, sha256)): Path<(String, i64, String)>,
) -> Result<axum::response::Response, ApiError> {
    use axum::http::{HeaderValue, header};
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ApiError::from(ManagementError::NotFound(
            "That artwork is not in the preview.",
        )));
    }
    let (bytes, mime) =
        blocking(move || management.preview_artwork(&job_id, ordinal, &sha256)).await?;
    let mut response = axum::response::Response::new(axum::body::Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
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
    let page = blocking(move || management.results(&job_id, after, limit, scope)).await?;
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

/// Preview undoing an applied operation. Apply the undo preview like any
/// other.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/operations/{job_id}/undo-preview",
    params(("job_id" = String, Path, description = "Management job id")),
    request_body = ManagementUndoPreviewBody,
    responses(
        (status = 200, description = "Undo preview queued", body = ManagementPreviewCreatedResponse),
        (status = 400, description = "Bad body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown job"),
        (status = 409, description = "Not a finished apply, nothing to undo, or the library is off"),
    )
)]
pub async fn create_management_undo_preview(
    State(management): State<Management>,
    caller: Admin,
    Path(job_id): Path<String>,
    ValidJson(body): ValidJson<ManagementUndoPreviewBody>,
) -> Result<Json<ManagementPreviewCreatedResponse>, ApiError> {
    let handle = blocking(move || {
        management.undo_preview(
            &job_id,
            body.expected_operation_row_revision,
            &body.idempotency_key,
            caller.user_id(),
        )
    })
    .await?;
    Ok(Json(handle.into()))
}
