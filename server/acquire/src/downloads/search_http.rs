//! Manual album search HTTP: start a search, inspect its candidates, pick
//! one, dismiss to the watchlist, or cancel.
//!
//! Every route sits inside the session gate for any signed-in user. Users
//! see and act only on their own searches (another user's answers 403).

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::http::DownloadActionResponse;
use crate::requests::error::RequestsError;
use crate::search_jobs::candidates::SearchCandidateView;
use crate::search_jobs::{AlbumSearch, JobView, SearchJobError, SearchJobs, StartOutcome};
use droppedneedle_auth::User;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};

/// Why a manual search failed or found nothing: one stable code, one
/// plain sentence and what to do about it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DownloadReason {
    /// Stable machine code.
    pub code: String,
    /// What happened, in one sentence.
    pub text: String,
    /// What the person can do about it.
    pub action: String,
}

/// Start a manual search for one album.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SearchAlbumRequest {
    /// Album artist.
    pub artist_name: String,
    /// Album title.
    pub album_title: String,
    /// Release year, when known.
    #[serde(default)]
    pub year: Option<i32>,
    /// Release group. An album the library already holds is not searched.
    #[serde(default)]
    pub release_group_mbid: Option<String>,
    /// The edition to rank folders against (its tracklist).
    #[serde(default)]
    pub release_mbid: Option<String>,
}

/// What starting a search did.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SearchAlbumResponse {
    /// `searching`, or `already_in_library` when nothing was searched: the
    /// server already held the album and it joined the caller's library.
    pub status: String,
    /// The job to follow, while searching.
    pub job_id: Option<String>,
    /// Where the album stands in the caller's library when the server
    /// already held it (`yours`, or `waiting` for an admin).
    pub place: Option<droppedneedle_catalog::local::models::LibraryPlace>,
}

/// One manual search and what it found.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SearchJobResponse {
    pub job_id: String,
    /// `searching`, `completed`, `failed`, `matched` (a download started)
    /// or `cancelled`.
    pub status: String,
    pub artist_name: String,
    pub album_title: String,
    pub year: Option<i32>,
    pub release_group_mbid: Option<String>,
    /// The edition the candidates were ranked against.
    pub release_mbid: Option<String>,
    /// Whether this search is explicitly pinned to `release_mbid`.
    pub edition_pinned: bool,
    /// Tracks on that edition, when its tracklist could be read.
    pub tracks_total: Option<usize>,
    pub candidate_count: usize,
    /// Best first within each source; sources in the configured order.
    pub candidates: Vec<SearchCandidateView>,
    /// Why the search failed or found nothing, and what to do.
    pub reason: Option<DownloadReason>,
    /// The download a pick started.
    pub task_id: Option<String>,
}

/// Pick one candidate.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PickRequest {
    /// `candidate_index` of the candidate to download.
    pub candidate_index: usize,
    /// Download it even though an automatic pick would not (its `refusal` is
    /// not empty). Without it such a pick answers 409.
    #[serde(default)]
    pub confirm_policy_break: bool,
}

/// The download a pick started.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PickResponse {
    pub task_id: String,
}

/// "None of these": the album is on the watchlist.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DismissSearchResponse {
    pub success: bool,
    /// The album's watch state (`watching` normally).
    pub state: String,
}

impl From<SearchJobError> for ApiError {
    fn from(error: SearchJobError) -> Self {
        ApiError::from(match error {
            SearchJobError::NotFound => RequestsError::NotFound,
            SearchJobError::Forbidden => RequestsError::Forbidden {
                message: "You can only use your own searches.".to_owned(),
            },
            SearchJobError::Invalid(message) => RequestsError::InvalidInput { message },
            SearchJobError::Conflict(message) => RequestsError::Conflict { message },
            SearchJobError::PolicyBreak(refusal) => {
                return ApiError::conflict(format!(
                    "DroppedNeedle would not pick this candidate by itself: {}. Confirm to download it anyway.",
                    refusal.text()
                ))
                .with_details(serde_json::json!({ "refusal": refusal }));
            }
            SearchJobError::Refused(error) => error,
            SearchJobError::Internal(cause) => RequestsError::internal(&cause),
        })
    }
}

impl From<JobView> for SearchJobResponse {
    fn from(view: JobView) -> Self {
        let reason = view.reason().map(|reason| DownloadReason {
            code: reason.code().to_owned(),
            text: reason.text().to_owned(),
            action: reason.action().to_owned(),
        });
        let edition_pinned = view.edition_pinned();
        let payload = view.payload.unwrap_or_default();
        let candidates: Vec<SearchCandidateView> = payload
            .candidates
            .into_iter()
            .map(|candidate| candidate.view)
            .collect();
        Self {
            job_id: view.row.id,
            status: view.row.status.as_str().to_owned(),
            artist_name: view.row.artist_name,
            album_title: view.row.album_title,
            year: view.row.year,
            release_group_mbid: view.row.release_group_mbid,
            release_mbid: payload.release_mbid,
            edition_pinned,
            tracks_total: payload.tracks_total,
            candidate_count: candidates.len(),
            candidates,
            reason,
            task_id: view.task_id,
        }
    }
}

/// Search every download source for one album. The search runs in the
/// background; follow it with `search_job_updated` events or by reading
/// the job. `POST /api/v3/downloads/search/album`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/search/album",
    request_body = SearchAlbumRequest,
    responses((status = 200, body = SearchAlbumResponse))
)]
pub async fn search_album_handler(
    State(search): State<Arc<SearchJobs>>,
    User(principal): User,
    ValidJson(body): ValidJson<SearchAlbumRequest>,
) -> Result<Json<SearchAlbumResponse>, ApiError> {
    let ask = AlbumSearch {
        artist_name: body.artist_name,
        album_title: body.album_title,
        year: body.year,
        release_group_mbid: body.release_group_mbid,
        release_mbid: body.release_mbid,
    };
    Ok(Json(match search.start(&principal, ask).await? {
        StartOutcome::Searching(job_id) => SearchAlbumResponse {
            status: "searching".to_owned(),
            job_id: Some(job_id),
            place: None,
        },
        StartOutcome::AlreadyInLibrary(place) => SearchAlbumResponse {
            status: "already_in_library".to_owned(),
            job_id: None,
            place: Some(place),
        },
    }))
}

/// One of your manual searches and its candidates.
/// `GET /api/v3/downloads/search/{job_id}`.
#[utoipa::path(
    get,
    tag = "downloads",
    path = "/api/v3/downloads/search/{job_id}",
    params(("job_id" = String, Path, description = "Search job id")),
    responses((status = 200, body = SearchJobResponse))
)]
pub async fn search_job_handler(
    State(search): State<Arc<SearchJobs>>,
    User(principal): User,
    Path(job_id): Path<String>,
) -> Result<Json<SearchJobResponse>, ApiError> {
    Ok(Json(search.get(&principal, &job_id).await?.into()))
}

/// Download one candidate. The download fetches exactly that candidate
/// first. `POST /api/v3/downloads/search/{job_id}/pick`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/search/{job_id}/pick",
    params(("job_id" = String, Path, description = "Search job id")),
    request_body = PickRequest,
    responses((status = 200, body = PickResponse))
)]
pub async fn pick_candidate_handler(
    State(search): State<Arc<SearchJobs>>,
    User(principal): User,
    Path(job_id): Path<String>,
    ValidJson(body): ValidJson<PickRequest>,
) -> Result<Json<PickResponse>, ApiError> {
    let task_id = search
        .pick(
            &principal,
            &job_id,
            body.candidate_index,
            body.confirm_policy_break,
        )
        .await?;
    Ok(Json(PickResponse { task_id }))
}

/// "None of these, keep watching": close the search and put the album on
/// the wanted watchlist. `POST /api/v3/downloads/search/{job_id}/dismiss`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/search/{job_id}/dismiss",
    params(("job_id" = String, Path, description = "Search job id")),
    responses((status = 200, body = DismissSearchResponse))
)]
pub async fn dismiss_search_handler(
    State(search): State<Arc<SearchJobs>>,
    User(principal): User,
    Path(job_id): Path<String>,
) -> Result<Json<DismissSearchResponse>, ApiError> {
    let state = search.dismiss(&principal, &job_id).await?;
    Ok(Json(DismissSearchResponse {
        success: true,
        state,
    }))
}

/// Close a search without downloading anything.
/// `POST /api/v3/downloads/search/{job_id}/cancel`.
#[utoipa::path(
    post,
    tag = "downloads",
    path = "/api/v3/downloads/search/{job_id}/cancel",
    params(("job_id" = String, Path, description = "Search job id")),
    responses((status = 200, body = DownloadActionResponse))
)]
pub async fn cancel_search_handler(
    State(search): State<Arc<SearchJobs>>,
    User(principal): User,
    Path(job_id): Path<String>,
) -> Result<Json<DownloadActionResponse>, ApiError> {
    search.cancel(&principal, &job_id).await?;
    Ok(Json(DownloadActionResponse { success: true }))
}

/// Manual search routes, for any signed-in user.
pub fn search_routes() -> Routes<Arc<SearchJobs>> {
    Routes::new()
        .user(routes!(search_album_handler))
        .user(routes!(search_job_handler))
        .user(routes!(pick_candidate_handler))
        .user(routes!(dismiss_search_handler))
        .user(routes!(cancel_search_handler))
}
