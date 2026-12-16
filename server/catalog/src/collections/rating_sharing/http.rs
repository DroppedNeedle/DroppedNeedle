//! Rating sharing handlers. Thin: extract, call the module, render.

use axum::{Json, extract::State};

use droppedneedle_auth::User;
use droppedneedle_kernel::extract::ValidJson;

use super::{RatingSharing, RatingSharingBody, RatingSharingConflicts};
use crate::collections::http::HttpResult;
use crate::collections::state::CollectionsState;

/// Whether the caller shares ratings across copies.
#[utoipa::path(
    get,
    path = "/api/v3/me/rating-sharing",
    tag = "collections",
    responses(
        (status = 200, description = "Rating sharing", body = RatingSharing),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn get_rating_sharing_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<RatingSharing>> {
    Ok(Json(super::status(&state, caller.user_id()).await?))
}

/// Turn sharing ratings across copies on or off. On converges the copies
/// the caller already rated in the background; off keeps every copy's
/// current stars.
#[utoipa::path(
    put,
    path = "/api/v3/me/rating-sharing",
    tag = "collections",
    request_body = RatingSharingBody,
    responses(
        (status = 200, description = "Rating sharing", body = RatingSharing),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn set_rating_sharing_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(body): ValidJson<RatingSharingBody>,
) -> HttpResult<Json<RatingSharing>> {
    Ok(Json(
        super::set(&state, caller.user_id(), body.enabled).await?,
    ))
}

/// How many recordings the caller rated copies of differently, which
/// turning sharing on would settle.
#[utoipa::path(
    get,
    path = "/api/v3/me/rating-sharing/conflicts",
    tag = "collections",
    responses(
        (status = 200, description = "Recordings with differing ratings", body = RatingSharingConflicts),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn rating_sharing_conflicts_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<RatingSharingConflicts>> {
    Ok(Json(super::conflicts(&state, caller.user_id()).await?))
}
