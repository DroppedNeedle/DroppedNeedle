//! Thin HTTP handlers for admin-configured named card feeds and viewer feed reads.

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use serde_json::json;

use super::models::{
    CardFeedAdminView, CardFeedDataResponse, CardFeedListResponse, CreateCardFeedRequest,
    TestCardFeedRequest, TestCardFeedResponse, UpdateCardFeedRequest, ViewerCardFeedListResponse,
};
use super::service::FeedError;
use crate::cards::wiring::CardsSetup;

/// Invalid feed slug, URL, TTL, or header configuration.
pub const INVALID_FEED: &str = "INVALID_FEED";
/// Instance reached the 32 named feed cap.
pub const CARD_FEED_LIMIT_REACHED: &str = "CARD_FEED_LIMIT_REACHED";
/// Upstream feed body exceeded 256 KiB.
pub const FEED_TOO_LARGE: &str = "FEED_TOO_LARGE";
/// Upstream feed body failed JSON/depth or RSS/Atom parsing.
pub const FEED_PARSE_ERROR: &str = "FEED_PARSE_ERROR";

impl From<FeedError> for ApiError {
    fn from(error: FeedError) -> Self {
        match error {
            FeedError::NotFound => ApiError::not_found(),
            FeedError::Invalid { field, message } => {
                ApiError::new(StatusCode::BAD_REQUEST, INVALID_FEED, message)
                    .with_details(json!({ "field": field }))
            }
            FeedError::DuplicateSlug(slug) => {
                ApiError::conflict(format!("A named feed with slug '{slug}' already exists."))
            }
            FeedError::LimitReached { max } => ApiError::new(
                StatusCode::BAD_REQUEST,
                CARD_FEED_LIMIT_REACHED,
                format!("At most {max} named card feeds may be configured."),
            )
            .with_details(json!({ "max": max })),
            FeedError::TooLarge => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                FEED_TOO_LARGE,
                "The configured feed exceeded the 256 KiB response size limit.",
            ),
            FeedError::ParseError(message) => {
                ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, FEED_PARSE_ERROR, message)
            }
            FeedError::UpstreamUnavailable(cause) => {
                ApiError::unavailable(Unavailable::CardFeed, cause)
            }
            FeedError::PolicyUnavailable => ApiError::unavailable(
                Unavailable::ServerBusy,
                "custom cards policy could not be read during a feed request",
            ),
            FeedError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
            FeedError::Internal(cause) => ApiError::internal(cause),
        }
    }
}

/// List all admin-configured named card feeds, secrets masked.
#[utoipa::path(
    get,
    tag = "cards",
    path = "/api/v3/admin/card-feeds",
    responses(
        (status = 200, description = "Configured named card feeds", body = CardFeedListResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn list_card_feeds(
    State(setup): State<CardsSetup>,
    _admin: Admin,
) -> Result<Json<CardFeedListResponse>, ApiError> {
    let response = setup.feeds().list_admin().await?;
    Ok(Json(response))
}

/// Create one named read-only external card feed.
#[utoipa::path(
    post,
    tag = "cards",
    path = "/api/v3/admin/card-feeds",
    request_body = CreateCardFeedRequest,
    responses(
        (status = 201, description = "Named feed created", body = CardFeedAdminView),
        (status = 400, description = "Invalid feed configuration or limit reached"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 409, description = "Feed slug already exists"),
    )
)]
pub async fn create_card_feed(
    State(setup): State<CardsSetup>,
    admin: Admin,
    ValidJson(body): ValidJson<CreateCardFeedRequest>,
) -> Result<(StatusCode, Json<CardFeedAdminView>), ApiError> {
    let created = setup.feeds().create(admin.user_id(), body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// Probe a candidate or existing named feed without saving or caching it.
#[utoipa::path(
    post,
    tag = "cards",
    path = "/api/v3/admin/card-feeds/test",
    request_body = TestCardFeedRequest,
    responses(
        (status = 200, description = "Live feed probe outcome", body = TestCardFeedResponse),
        (status = 400, description = "Invalid feed URL or header configuration"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Referenced feed slug not found"),
    )
)]
pub async fn test_card_feed(
    State(setup): State<CardsSetup>,
    _admin: Admin,
    ValidJson(body): ValidJson<TestCardFeedRequest>,
) -> Result<Json<TestCardFeedResponse>, ApiError> {
    let report = setup.feeds().test_feed(body).await?;
    Ok(Json(report))
}

/// Update one configured named feed by slug. Sending `"********"` as
/// `header_value` preserves the stored encrypted secret header when
/// `header_name` is unchanged.
#[utoipa::path(
    put,
    tag = "cards",
    path = "/api/v3/admin/card-feeds/{slug}",
    params(("slug" = String, Path, description = "Feed slug")),
    request_body = UpdateCardFeedRequest,
    responses(
        (status = 200, description = "Named feed updated", body = CardFeedAdminView),
        (status = 400, description = "Invalid feed configuration"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Feed not found"),
    )
)]
pub async fn update_card_feed(
    State(setup): State<CardsSetup>,
    admin: Admin,
    Path(slug): Path<String>,
    ValidJson(body): ValidJson<UpdateCardFeedRequest>,
) -> Result<Json<CardFeedAdminView>, ApiError> {
    let updated = setup.feeds().update(admin.user_id(), &slug, body).await?;
    Ok(Json(updated))
}

/// Delete one configured named feed by slug.
#[utoipa::path(
    delete,
    tag = "cards",
    path = "/api/v3/admin/card-feeds/{slug}",
    params(("slug" = String, Path, description = "Feed slug")),
    responses(
        (status = 204, description = "Named feed deleted"),
        (status = 400, description = "Invalid feed slug"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Feed not found"),
    )
)]
pub async fn delete_card_feed(
    State(setup): State<CardsSetup>,
    _admin: Admin,
    Path(slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    setup.feeds().delete(&slug).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// List named feeds visible to the signed-in caller (never includes URLs or secrets).
#[utoipa::path(
    get,
    tag = "cards",
    path = "/api/v3/custom-cards/feeds",
    responses(
        (status = 200, description = "Visible named card feeds", body = ViewerCardFeedListResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_viewer_card_feeds(
    State(setup): State<CardsSetup>,
    User(caller): User,
) -> Result<Json<ViewerCardFeedListResponse>, ApiError> {
    let response = setup.feeds().list_viewer(&caller).await?;
    Ok(Json(response))
}

/// Read the cached, parsed JSON or sanitized RSS payload of one named feed.
#[utoipa::path(
    get,
    tag = "cards",
    path = "/api/v3/custom-cards/feeds/{slug}/data",
    params(("slug" = String, Path, description = "Configured feed slug")),
    responses(
        (status = 200, description = "Parsed feed data", body = CardFeedDataResponse),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Feed not found or not available to this user"),
        (status = 422, description = "Feed body too large or unparseable"),
        (status = 502, description = "Upstream feed unavailable"),
    )
)]
pub async fn get_card_feed_data(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    let bytes = setup.feeds().read_data(&caller, &slug).await?;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )
        .header(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        )
        .body(Body::from(bytes))
        .map_err(|err| ApiError::internal(format!("card feed response build failed: {err}")))?;
    Ok(response)
}
