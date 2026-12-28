//! Admin Audio Health routes under `/api/v3/library/management/audio-health`.
//!
//! - `GET /api/v3/library/management/audio-health`: backfill progress, category
//!   counts, and keyset-paged track findings. Read-only.
//! - `POST /api/v3/library/management/audio-health/remeasure`: clear stored
//!   measurements for selected tracks or all unmeasurable tracks and wake the
//!   background loudness worker.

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
    AudioHealth, AudioHealthCategory, AudioHealthCounts, AudioHealthCursor, AudioHealthError,
    AudioHealthItem, AudioHealthProgress,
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
}

impl From<AudioHealthError> for ApiError {
    fn from(error: AudioHealthError) -> Self {
        match error {
            AudioHealthError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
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

/// Read-only admin Audio Health report: v3 measurement backfill progress,
/// category counts, and keyset-paged track findings.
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
    let result = blocking(move || health.list(category, paging.limit, paging.after)).await?;
    Ok(Json(AudioHealthResponse {
        page: Page::new(result.items, result.next),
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
