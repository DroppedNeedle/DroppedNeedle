//! Request, query, and response DTOs for the Library Management HTTP API.

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::http::operations::{OperationView, ReasonView, job_view};
use crate::jobs::{ControlRequest, ManagementPhase, OperationState};
use crate::management::after_apply::ExternalRefresh;
use crate::management::models::{
    AlbumBucket, AlbumRiskTier, ApplySelection, Eligibility, HistoryItem, ItemScope, JobDetail,
    PlannedAlbum, PlannedItem, PreviewHandle, ReplanAction, ResultItem, ResultState, Selection,
    Summary, UndoMode, UndoOutcome,
};
use crate::management::reasons::ItemReason;
use crate::management::replan::ReplanAlbumResult;
use crate::management::service::DirectOrganizeHandle;
use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootOverrides;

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
    /// True for a manual cache-only preview whose uncached sources Apply looks up.
    pub fills_in_on_apply: bool,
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
            fills_in_on_apply: detail.fills_in_on_apply,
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
                let dest_rel = if reason.code == "SIDECAR_COLLISION" {
                    item.facts.collision_relative_path.clone()
                } else {
                    item.facts
                        .collision_relative_path
                        .clone()
                        .or_else(|| item.dest_rel.clone())
                };
                Some(serde_json::json!({
                    "classification": classification,
                    "code": reason.code,
                    "destination_root_id": item.dest_root,
                    "destination_relative_path": dest_rel,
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
    pub(super) fn as_str(self) -> &'static str {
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
    /// Only files of failed albums; when true, `scope` is ignored.
    #[serde(default)]
    pub failed: bool,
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
