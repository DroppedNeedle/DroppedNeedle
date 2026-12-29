//! Admin Audio Health routes.
//!
//! - `GET /api/v3/library/management/audio-health`: backfill progress, distinct
//!   category counts, and keyset-paged track findings (or album-grouped view).
//! - `POST /api/v3/library/management/audio-health/remeasure`: clear stored
//!   measurements for selected tracks or all unmeasurable tracks and wake the
//!   background loudness worker.
//! - `POST /api/v3/library/audio-health/dismissals`: dismiss a track or album
//!   finding ("Known lo-fi / accepted master") or clear playback failures.
//! - `DELETE /api/v3/library/audio-health/dismissals`: restore a dismissed
//!   track or album finding.

use axum::{Json, extract::State};
use droppedneedle_auth::Admin;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::blocking;
use crate::audio_health::{
    AudioHealth, AudioHealthAlbumGroup, AudioHealthCategory, AudioHealthCounts, AudioHealthCursor,
    AudioHealthDismissalCategory, AudioHealthError, AudioHealthGroupBy, AudioHealthItem,
    AudioHealthProgress, DismissalTarget,
};
use crate::loudness::Loudness;
use crate::wiring::LibraryServices;

const PAGE_DEFAULT: usize = 50;
const PAGE_MAX: usize = 100;
const MAX_REMEASURE_TRACK_IDS: usize = 500;

pub fn routes() -> Routes<LibraryServices> {
    Routes::new()
        .admin(routes!(get_audio_health))
        .admin(routes!(remeasure_audio_health))
        .admin(routes!(create_audio_health_dismissal))
        .admin(routes!(delete_audio_health_dismissal))
}

impl From<AudioHealthError> for ApiError {
    fn from(error: AudioHealthError) -> Self {
        match error {
            AudioHealthError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
            AudioHealthError::NotFound => ApiError::not_found(),
            AudioHealthError::Failed(cause) => ApiError::internal(cause),
        }
    }
}

/// Query parameters for `GET /api/v3/library/management/audio-health`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AudioHealthQuery {
    /// Category filter (`all` by default).
    #[serde(default)]
    pub category: AudioHealthCategory,
    /// Optional grouping (`track` by default, or `album`).
    #[serde(default)]
    pub group_by: AudioHealthGroupBy,
    /// Cursor from the previous page's `next_cursor`.
    pub cursor: Option<String>,
    /// Items per page, 1 to 100 (50 by default).
    pub limit: Option<u32>,
}

/// One page of Audio Health findings plus backfill progress and category counts.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AudioHealthResponse {
    #[serde(flatten)]
    pub page: Page<AudioHealthItem>,
    /// Album-grouped view when `group_by=album`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub albums: Option<Vec<AudioHealthAlbumGroup>>,
    pub progress: AudioHealthProgress,
    pub counts: AudioHealthCounts,
}

/// Request body for `POST /api/v3/library/management/audio-health/remeasure`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RemeasureRequest {
    /// Specific local track ids to clear and re-measure (at most 500 per call).
    #[serde(default)]
    pub track_ids: Vec<String>,
    /// When true, also clear all rows currently marked `unmeasurable`.
    #[serde(default)]
    pub all_unmeasurable: bool,
}

/// Response body for `POST /api/v3/library/management/audio-health/remeasure`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RemeasureResponse {
    /// Number of stored measurement rows cleared for re-measurement.
    pub cleared: usize,
}

/// Request body for `POST /api/v3/library/audio-health/dismissals`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct AudioHealthDismissalRequest {
    /// Local track id to dismiss (mutually exclusive with `album_id`).
    pub track_id: Option<String>,
    /// Local album id to dismiss (mutually exclusive with `track_id`).
    pub album_id: Option<String>,
    /// Finding category to dismiss or clear.
    pub category: AudioHealthDismissalCategory,
}

/// Query parameters for `DELETE /api/v3/library/audio-health/dismissals`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AudioHealthDismissalDeleteQuery {
    /// Local track id whose dismissal to remove (mutually exclusive with `album_id`).
    pub track_id: Option<String>,
    /// Local album id whose dismissal to remove (mutually exclusive with `track_id`).
    pub album_id: Option<String>,
    /// Finding category whose dismissal to remove.
    pub category: AudioHealthDismissalCategory,
}

/// Response body for `POST /api/v3/library/audio-health/dismissals`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AudioHealthDismissalResponse {
    /// Unix milliseconds when the dismissal was recorded.
    pub dismissed_at: i64,
}

/// Response body for `DELETE /api/v3/library/audio-health/dismissals`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AudioHealthDismissalDeleteResponse {
    /// True when an existing dismissal was removed.
    pub removed: bool,
}

fn parse_target(
    track_id: Option<String>,
    album_id: Option<String>,
) -> Result<DismissalTarget, ApiError> {
    let track = track_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let album = album_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    match (track, album) {
        (Some(id), None) => Ok(DismissalTarget::Track(id)),
        (None, Some(id)) => Ok(DismissalTarget::Album(id)),
        _ => Err(ApiError::invalid_input(
            "Provide exactly one of track_id or album_id.",
        )),
    }
}

/// Read-only admin Audio Health report: v3 measurement backfill progress,
/// distinct category counts, and keyset-paged track findings (or album groups).
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/audio-health",
    params(AudioHealthQuery),
    responses(
        (status = 200, description = "Audio health findings, backfill progress, and counts", body = AudioHealthResponse),
        (status = 400, description = "Bad cursor"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn get_audio_health(
    State(health): State<AudioHealth>,
    _caller: Admin,
    ValidQuery(query): ValidQuery<AudioHealthQuery>,
) -> Result<Json<AudioHealthResponse>, ApiError> {
    let paging = PageRequest::<AudioHealthCursor>::read(
        query.limit,
        query.cursor.as_deref(),
        PAGE_DEFAULT,
        PAGE_MAX,
    )?;
    let category = query.category;
    let group_by = query.group_by;
    let result =
        blocking(move || health.list(category, group_by, paging.limit, paging.after)).await?;
    Ok(Json(AudioHealthResponse {
        page: Page::new(result.items, result.next),
        albums: result.albums,
        progress: result.progress,
        counts: result.counts,
    }))
}

/// Clear stored loudness/forensics measurements for selected tracks or all
/// unmeasurable tracks and wake the background worker to re-measure them.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/audio-health/remeasure",
    request_body = RemeasureRequest,
    responses(
        (status = 200, description = "Cleared measurements queued for re-measurement", body = RemeasureResponse),
        (status = 400, description = "Empty request or too many track ids"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn remeasure_audio_health(
    State(loudness): State<Loudness>,
    admin: Admin,
    ValidJson(body): ValidJson<RemeasureRequest>,
) -> Result<Json<RemeasureResponse>, ApiError> {
    if body.track_ids.is_empty() && !body.all_unmeasurable {
        return Err(ApiError::invalid_input(
            "Provide at least one track id or set all_unmeasurable to true.",
        ));
    }
    if body.track_ids.len() > MAX_REMEASURE_TRACK_IDS {
        return Err(ApiError::invalid_input(format!(
            "At most {MAX_REMEASURE_TRACK_IDS} track ids may be requested at once."
        )));
    }
    let cleared =
        blocking(move || loudness.remeasure_tracks(&admin, &body.track_ids, body.all_unmeasurable))
            .await?;
    Ok(Json(RemeasureResponse { cleared }))
}

/// Dismiss a track or album Audio Health finding (known lo-fi / accepted
/// master) or clear recorded playback failures up to now.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/audio-health/dismissals",
    request_body = AudioHealthDismissalRequest,
    responses(
        (status = 200, description = "Dismissal recorded", body = AudioHealthDismissalResponse),
        (status = 400, description = "Must provide exactly one of track_id or album_id"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Track or album not found"),
    )
)]
pub async fn create_audio_health_dismissal(
    State(health): State<AudioHealth>,
    admin: Admin,
    ValidJson(body): ValidJson<AudioHealthDismissalRequest>,
) -> Result<Json<AudioHealthDismissalResponse>, ApiError> {
    let target = parse_target(body.track_id, body.album_id)?;
    let category = body.category;
    let dismissed_at = blocking(move || health.dismiss(&admin, &target, category)).await?;
    Ok(Json(AudioHealthDismissalResponse { dismissed_at }))
}

/// Restore a previously dismissed track or album Audio Health finding.
#[utoipa::path(
    delete,
    tag = "library management",
    path = "/api/v3/library/audio-health/dismissals",
    params(AudioHealthDismissalDeleteQuery),
    responses(
        (status = 200, description = "Dismissal removal result", body = AudioHealthDismissalDeleteResponse),
        (status = 400, description = "Must provide exactly one of track_id or album_id"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn delete_audio_health_dismissal(
    State(health): State<AudioHealth>,
    admin: Admin,
    ValidQuery(query): ValidQuery<AudioHealthDismissalDeleteQuery>,
) -> Result<Json<AudioHealthDismissalDeleteResponse>, ApiError> {
    let target = parse_target(query.track_id, query.album_id)?;
    let category = query.category;
    let removed = blocking(move || health.undismiss(&admin, &target, category)).await?;
    Ok(Json(AudioHealthDismissalDeleteResponse { removed }))
}
