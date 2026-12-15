//! DroppedNeedle v3 endpoints for the signed-in person's saved queues.
use super::{SaveQueueRequest, SavedQueue, SavedQueueList};
use crate::collections::CollectionsState;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use droppedneedle_auth::User;
use droppedneedle_kernel::{
    error::ApiError,
    extract::{ValidJson, ValidQuery},
};
use serde::Deserialize;

/// List the signed-in listener's saved queue names, sizes and collection revision.
#[utoipa::path(get,
    tag = "playback",
    path = "/api/v3/playback/queues",
    responses(
        (status = 200, description = "Saved queues on your account", body = SavedQueueList),
        (status = 401, description = "Not signed in")
    )
)]
pub(crate) async fn list_saved_queues(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> Result<Json<SavedQueueList>, ApiError> {
    Ok(Json(super::list(&state.db, caller.user_id().into()).await?))
}

/// Save a private snapshot of the queue and its position.
#[utoipa::path(post,
    tag = "playback",
    path = "/api/v3/playback/queues",
    request_body = SaveQueueRequest,
    responses(
        (status = 204, description = "Snapshot saved or previously saved unchanged"),
        (status = 400, description = "Invalid snapshot"),
        (status = 401, description = "Not signed in"),
        (status = 409, description = "Queue list changed, ID already in use or snapshot limit reached")
    )
)]
pub(crate) async fn save_queue(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(queue): ValidJson<SaveQueueRequest>,
) -> Result<StatusCode, ApiError> {
    super::save(&state.db, caller.user_id().into(), queue).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Read a saved queue's track IDs and position without resolving track metadata.
#[utoipa::path(get,
    tag = "playback",
    path = "/api/v3/playback/queues/{queue_id}",
    params(("queue_id" = String, Path, description = "Saved queue ID")),
    responses(
        (status = 200, description = "Saved queue and playback position", body = SavedQueue),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "Saved queue unavailable")
    )
)]
pub(crate) async fn get_saved_queue(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(queue_id): Path<String>,
) -> Result<Json<SavedQueue>, ApiError> {
    Ok(Json(
        super::get(&state, caller.user_id().into(), queue_id).await?,
    ))
}

#[derive(Deserialize)]
pub(crate) struct QueueRevision {
    expected_revision: i64,
}

/// Delete a snapshot at the queue list revision the listener saw.
#[utoipa::path(delete,
    tag = "playback",
    path = "/api/v3/playback/queues/{queue_id}",
    params(("queue_id" = String, Path, description = "Saved queue ID"), ("expected_revision" = i64, Query, description = "Revision read from the queue list")),
    responses(
        (status = 204, description = "Saved queue deleted"),
        (status = 400, description = "Missing or invalid revision"),
        (status = 409, description = "Queue list has changed"),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "Saved queue unavailable")
    )
)]
pub(crate) async fn delete_saved_queue(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(queue_id): Path<String>,
    ValidQuery(rev): ValidQuery<QueueRevision>,
) -> Result<StatusCode, ApiError> {
    super::delete(
        &state.db,
        caller.user_id().into(),
        queue_id,
        rev.expected_revision,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Read a page of occurrences in playback order at its own saved revision.
#[utoipa::path(get, tag = "playback", path = "/api/v3/playback/queues/{queue_id}/entries",
    params(("queue_id" = String, Path, description = "Saved queue ID"), super::pages::QueuePageQuery),
    responses(
        (status = 200, description = "Up to 100 occurrences with current metadata", body = super::pages::QueuePage),
        (status = 400, description = "Invalid page or metadata exceeds the page limit"),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "Saved queue unavailable"),
        (status = 409, description = "Snapshot revision changed")
    )
)]
pub(crate) async fn get_saved_queue_entries(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<super::pages::QueuePageQuery>,
) -> Result<Json<super::pages::QueuePage>, ApiError> {
    Ok(Json(
        super::pages::read(&state, caller.user_id().into(), id, query).await?,
    ))
}
