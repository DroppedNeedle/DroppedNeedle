//! Thin HTTP handlers for custom Home cards, admin house cards, and
//! card-private KV state.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse as _, Response},
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use serde_json::json;

use super::models::{
    CardStateResponse, CreateCustomCardRequest, CustomCardDetail, CustomCardListResponse,
    CustomCardScope, CustomCardUsageResponse, DuplicateCustomCardRequest, ExportCustomCardResponse,
    ImportCustomCardRequest, ListCardsQuery, SetCardStateRequest, SetCardStateResponse,
    UpdateCustomCardRequest,
};
use super::service::CardError;
use super::wiring::CardsSetup;
use crate::layouts::handlers::{PRIVATE_WIDGET_NOT_SHARED, STALE_REVISION};

/// Invalid card metadata, manifest, visual schema, or import file.
pub const INVALID_CARD: &str = "INVALID_CARD";
/// Caller or instance reached the 20-card library cap.
pub const CARD_LIMIT_REACHED: &str = "CARD_LIMIT_REACHED";
/// Server policy forbids authoring, importing, or placing Code Cards.
pub const CODE_CARDS_FORBIDDEN: &str = "CODE_CARDS_FORBIDDEN";
/// Invalid KV key or value exceeding the single-value limit.
pub const INVALID_CARD_STATE: &str = "INVALID_CARD_STATE";
/// Per-(user, card) KV storage exceeded 32 keys or 64 KiB total.
pub const CARD_STATE_LIMIT_EXCEEDED: &str = "CARD_STATE_LIMIT_EXCEEDED";

const CARD_DETAIL_CACHE_CONTROL: &str = "private, no-cache";

impl From<CardError> for ApiError {
    fn from(error: CardError) -> Self {
        match error {
            CardError::NotFound => ApiError::not_found(),
            CardError::Invalid { message, field } => {
                let err = ApiError::new(StatusCode::BAD_REQUEST, INVALID_CARD, message);
                match field {
                    Some(field) => err.with_details(json!({ "field": field })),
                    None => err,
                }
            }
            CardError::LimitReached { scope, max } => {
                let label = match scope {
                    CustomCardScope::Personal => "personal",
                    CustomCardScope::House => "house",
                };
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    CARD_LIMIT_REACHED,
                    format!("You can save at most {max} {label} cards."),
                )
                .with_details(json!({ "scope": scope.as_str(), "max": max }))
            }
            CardError::CodeCardsForbidden => ApiError::new(
                StatusCode::FORBIDDEN,
                CODE_CARDS_FORBIDDEN,
                "Code cards are restricted by your server's custom card policy.",
            ),
            CardError::PrivateWidgetNotShared => ApiError::new(
                StatusCode::BAD_REQUEST,
                PRIVATE_WIDGET_NOT_SHARED,
                "Smart playlists are personal and cannot be saved on a shared house card.",
            ),
            CardError::StaleRevision { current_revision } => ApiError::new(
                StatusCode::CONFLICT,
                STALE_REVISION,
                "This card was changed elsewhere. Reload and try again.",
            )
            .with_details(json!({ "current_revision": current_revision })),
            CardError::InvalidState { message, field } => {
                let err = ApiError::new(StatusCode::BAD_REQUEST, INVALID_CARD_STATE, message);
                match field {
                    Some(field) => err.with_details(json!({ "field": field })),
                    None => err,
                }
            }
            CardError::StateLimitExceeded(message) => {
                ApiError::new(StatusCode::BAD_REQUEST, CARD_STATE_LIMIT_EXCEEDED, message)
            }
            CardError::PolicyUnavailable => ApiError::unavailable(
                Unavailable::ServerBusy,
                "custom cards policy could not be read during a card write",
            ),
            CardError::CorruptDefinition(detail) => {
                ApiError::internal(format!("custom card definition failed to decode: {detail}"))
            }
            CardError::Store(error @ DbError::Busy { .. }) => ApiError::unavailable(
                Unavailable::ServerBusy,
                format!("database busy during a custom card request: {error}"),
            ),
            CardError::Store(error) => {
                ApiError::internal(format!("custom card store failed: {error}"))
            }
        }
    }
}

fn etag_matches(if_none_match: Option<&str>, etag: &str) -> bool {
    let Some(header) = if_none_match else {
        return false;
    };
    let trimmed = header.trim();
    if trimmed == "*" {
        return true;
    }
    trimmed.split(',').any(|candidate| {
        let token = candidate.trim();
        let normalized = token.strip_prefix("W/").unwrap_or(token);
        normalized == etag
    })
}

/// List caller's personal cards and/or shared house cards (without definitions).
#[utoipa::path(
    get,
    tag = "cards",
    path = "/api/v3/custom-cards",
    params(ListCardsQuery),
    responses(
        (status = 200, description = "Custom card summaries and limits", body = CustomCardListResponse),
        (status = 400, description = "Invalid scope filter"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn list_custom_cards(
    State(setup): State<CardsSetup>,
    User(caller): User,
    ValidQuery(query): ValidQuery<ListCardsQuery>,
) -> Result<Json<CustomCardListResponse>, ApiError> {
    setup
        .service()
        .list(&caller, query.scope)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Create a new personal custom card (`scope = 'personal'`).
#[utoipa::path(
    post,
    tag = "cards",
    path = "/api/v3/custom-cards",
    request_body = CreateCustomCardRequest,
    responses(
        (status = 201, description = "Created personal custom card", body = CustomCardDetail),
        (status = 400, description = "Invalid card (`INVALID_CARD`) or personal card limit reached (`CARD_LIMIT_REACHED`)"),
        (status = 403, description = "Code cards forbidden (`CODE_CARDS_FORBIDDEN`)"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn create_custom_card(
    State(setup): State<CardsSetup>,
    User(caller): User,
    ValidJson(body): ValidJson<CreateCustomCardRequest>,
) -> Result<(StatusCode, Json<CustomCardDetail>), ApiError> {
    setup
        .service()
        .create_personal(&caller, body)
        .await
        .map(|card| (StatusCode::CREATED, Json(card)))
        .map_err(ApiError::from)
}

/// Read one custom card (personal card owned by caller, or any house card)
/// with `ETag` and `If-None-Match` (`304 Not Modified`) support.
#[utoipa::path(
    get,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}",
    params(
        ("card_id" = String, Path, description = "Custom card identifier"),
    ),
    responses(
        (status = 200, description = "Full custom card detail", body = CustomCardDetail),
        (status = 304, description = "Not modified (matching ETag)"),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn get_custom_card(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path(card_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let card = setup.service().get(&caller, &card_id).await?;
    let etag = format!("\"{}\"", card.content_hash);
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    if etag_matches(if_none_match, &etag) {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        let resp_headers = response.headers_mut();
        resp_headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(CARD_DETAIL_CACHE_CONTROL),
        );
        if let Ok(tag) = HeaderValue::from_str(&etag) {
            resp_headers.insert(header::ETAG, tag);
        }
        return Ok(response);
    }

    let mut response = (StatusCode::OK, Json(card)).into_response();
    let resp_headers = response.headers_mut();
    resp_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CARD_DETAIL_CACHE_CONTROL),
    );
    if let Ok(tag) = HeaderValue::from_str(&etag) {
        resp_headers.insert(header::ETAG, tag);
    }
    Ok(response)
}

/// Update an existing personal custom card owned by the caller.
#[utoipa::path(
    put,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}",
    params(
        ("card_id" = String, Path, description = "Custom card identifier"),
    ),
    request_body = UpdateCustomCardRequest,
    responses(
        (status = 200, description = "Updated personal custom card", body = CustomCardDetail),
        (status = 400, description = "Invalid card (`INVALID_CARD`)"),
        (status = 403, description = "Code cards forbidden (`CODE_CARDS_FORBIDDEN`)"),
        (status = 404, description = "Card not found"),
        (status = 409, description = "Stale revision (`STALE_REVISION`)"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn update_custom_card(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path(card_id): Path<String>,
    ValidJson(body): ValidJson<UpdateCustomCardRequest>,
) -> Result<Json<CustomCardDetail>, ApiError> {
    setup
        .service()
        .update_personal(&caller, &card_id, body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Delete a personal custom card owned by the caller, cascading KV state and
/// stripping placements from the owner's layouts atomically.
#[utoipa::path(
    delete,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}",
    params(
        ("card_id" = String, Path, description = "Custom card identifier"),
    ),
    responses(
        (status = 204, description = "Custom card deleted"),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn delete_custom_card(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path(card_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    setup.service().delete_personal(&caller, &card_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Duplicate a caller's personal card or any shared house card into a new
/// personal card.
#[utoipa::path(
    post,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}/duplicate",
    params(
        ("card_id" = String, Path, description = "Source custom card identifier"),
    ),
    request_body = DuplicateCustomCardRequest,
    responses(
        (status = 201, description = "Duplicated personal custom card", body = CustomCardDetail),
        (status = 400, description = "Invalid title (`INVALID_CARD`) or personal card limit reached (`CARD_LIMIT_REACHED`)"),
        (status = 403, description = "Code cards forbidden (`CODE_CARDS_FORBIDDEN`)"),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn duplicate_custom_card(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path(card_id): Path<String>,
    ValidJson(body): ValidJson<DuplicateCustomCardRequest>,
) -> Result<(StatusCode, Json<CustomCardDetail>), ApiError> {
    setup
        .service()
        .duplicate(&caller, &card_id, body)
        .await
        .map(|card| (StatusCode::CREATED, Json(card)))
        .map_err(ApiError::from)
}

/// Export a readable custom card as a portable `.dncard.html` or `.dncard.json`
/// file containing no host secrets or user IDs.
#[utoipa::path(
    get,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}/export",
    params(
        ("card_id" = String, Path, description = "Custom card identifier"),
    ),
    responses(
        (status = 200, description = "Portable custom card export", body = ExportCustomCardResponse),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn export_custom_card(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path(card_id): Path<String>,
) -> Result<Json<ExportCustomCardResponse>, ApiError> {
    setup
        .service()
        .export(&caller, &card_id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Import a `.dncard.html` or `.dncard.json` file or paste into the caller's
/// personal card library.
#[utoipa::path(
    post,
    tag = "cards",
    path = "/api/v3/custom-cards/import",
    request_body = ImportCustomCardRequest,
    responses(
        (status = 201, description = "Imported personal custom card", body = CustomCardDetail),
        (status = 400, description = "Invalid card (`INVALID_CARD`) or personal card limit reached (`CARD_LIMIT_REACHED`)"),
        (status = 403, description = "Code cards forbidden (`CODE_CARDS_FORBIDDEN`)"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn import_custom_card(
    State(setup): State<CardsSetup>,
    User(caller): User,
    ValidJson(body): ValidJson<ImportCustomCardRequest>,
) -> Result<(StatusCode, Json<CustomCardDetail>), ApiError> {
    setup
        .service()
        .import(&caller, body)
        .await
        .map(|card| (StatusCode::CREATED, Json(card)))
        .map_err(ApiError::from)
}

// ---------------------------------------------------------------------------
// Admin house cards & usage
// ---------------------------------------------------------------------------

/// Create a shared house card directly (`scope = 'house'`, admin only).
#[utoipa::path(
    post,
    tag = "cards",
    path = "/api/v3/admin/custom-cards",
    request_body = CreateCustomCardRequest,
    responses(
        (status = 201, description = "Created shared house card", body = CustomCardDetail),
        (status = 400, description = "Invalid card (`INVALID_CARD`), personal source refused (`PRIVATE_WIDGET_NOT_SHARED`), or house cap reached (`CARD_LIMIT_REACHED`)"),
        (status = 403, description = "Code cards turned off (`CODE_CARDS_FORBIDDEN`)"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn create_house_card(
    State(setup): State<CardsSetup>,
    admin: Admin,
    ValidJson(body): ValidJson<CreateCustomCardRequest>,
) -> Result<(StatusCode, Json<CustomCardDetail>), ApiError> {
    setup
        .service()
        .create_house(&admin, body)
        .await
        .map(|card| (StatusCode::CREATED, Json(card)))
        .map_err(ApiError::from)
}

/// Update an existing shared house card (`scope = 'house'`, admin only).
#[utoipa::path(
    put,
    tag = "cards",
    path = "/api/v3/admin/custom-cards/{card_id}",
    params(
        ("card_id" = String, Path, description = "House card identifier"),
    ),
    request_body = UpdateCustomCardRequest,
    responses(
        (status = 200, description = "Updated shared house card", body = CustomCardDetail),
        (status = 400, description = "Invalid card (`INVALID_CARD`) or personal source refused (`PRIVATE_WIDGET_NOT_SHARED`)"),
        (status = 403, description = "Code cards turned off (`CODE_CARDS_FORBIDDEN`)"),
        (status = 404, description = "House card not found"),
        (status = 409, description = "Stale revision (`STALE_REVISION`)"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn update_house_card(
    State(setup): State<CardsSetup>,
    admin: Admin,
    Path(card_id): Path<String>,
    ValidJson(body): ValidJson<UpdateCustomCardRequest>,
) -> Result<Json<CustomCardDetail>, ApiError> {
    setup
        .service()
        .update_house(&admin, &card_id, body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Delete a shared house card (admin only), cascading KV state and stripping
/// placements from shared house layouts and all personal layouts atomically.
#[utoipa::path(
    delete,
    tag = "cards",
    path = "/api/v3/admin/custom-cards/{card_id}",
    params(
        ("card_id" = String, Path, description = "House card identifier"),
    ),
    responses(
        (status = 204, description = "House card deleted"),
        (status = 404, description = "House card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn delete_house_card(
    State(setup): State<CardsSetup>,
    admin: Admin,
    Path(card_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    setup.service().delete_house(&admin, &card_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Snapshot an admin's own personal card (or an existing house card) into a
/// new shared `scope = 'house'` card (`source_kind = 'house_copy'`).
#[utoipa::path(
    post,
    tag = "cards",
    path = "/api/v3/admin/custom-cards/{card_id}/clone-to-house",
    params(
        ("card_id" = String, Path, description = "Source card identifier (admin's own personal card or house card)"),
    ),
    request_body = DuplicateCustomCardRequest,
    responses(
        (status = 201, description = "Created shared house snapshot", body = CustomCardDetail),
        (status = 400, description = "Invalid title (`INVALID_CARD`), personal source refused (`PRIVATE_WIDGET_NOT_SHARED`), or house cap reached (`CARD_LIMIT_REACHED`)"),
        (status = 403, description = "Code cards turned off (`CODE_CARDS_FORBIDDEN`)"),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn clone_card_to_house(
    State(setup): State<CardsSetup>,
    admin: Admin,
    Path(card_id): Path<String>,
    ValidJson(body): ValidJson<DuplicateCustomCardRequest>,
) -> Result<(StatusCode, Json<CustomCardDetail>), ApiError> {
    setup
        .service()
        .clone_to_house(&admin, &card_id, body)
        .await
        .map(|card| (StatusCode::CREATED, Json(card)))
        .map_err(ApiError::from)
}

/// Read instance-wide custom card counts and placed Code Card spot counts
/// across admin Homes, member Homes, and shared house layouts (admin only).
#[utoipa::path(
    get,
    tag = "cards",
    path = "/api/v3/admin/custom-cards/usage",
    responses(
        (status = 200, description = "Custom card library and spot usage counts", body = CustomCardUsageResponse),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn get_custom_card_usage(
    State(setup): State<CardsSetup>,
    admin: Admin,
) -> Result<Json<CustomCardUsageResponse>, ApiError> {
    setup
        .service()
        .usage(&admin)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

// ---------------------------------------------------------------------------
// Per-(user, card) KV state routes
// ---------------------------------------------------------------------------

/// Read all KV state entries stored by the caller for one custom card.
#[utoipa::path(
    get,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}/state",
    params(
        ("card_id" = String, Path, description = "Custom card identifier"),
    ),
    responses(
        (status = 200, description = "Caller's KV state entries and quota usage", body = CardStateResponse),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn get_card_state(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path(card_id): Path<String>,
) -> Result<Json<CardStateResponse>, ApiError> {
    setup
        .service()
        .get_state(&caller, &card_id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Insert or overwrite one KV state entry for `(caller, card_id, key)`.
#[utoipa::path(
    put,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}/state/{key}",
    params(
        ("card_id" = String, Path, description = "Custom card identifier"),
        ("key" = String, Path, description = "State key (`^[A-Za-z0-9_.:-]{1,64}$`)"),
    ),
    request_body = SetCardStateRequest,
    responses(
        (status = 200, description = "Saved KV entry and updated quota usage", body = SetCardStateResponse),
        (status = 400, description = "Invalid key/value (`INVALID_CARD_STATE`) or quota exceeded (`CARD_STATE_LIMIT_EXCEEDED`)"),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn put_card_state_key(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path((card_id, key)): Path<(String, String)>,
    ValidJson(body): ValidJson<SetCardStateRequest>,
) -> Result<Json<SetCardStateResponse>, ApiError> {
    setup
        .service()
        .set_state_key(&caller, &card_id, &key, body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Delete one KV state key for `(caller, card_id)`.
#[utoipa::path(
    delete,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}/state/{key}",
    params(
        ("card_id" = String, Path, description = "Custom card identifier"),
        ("key" = String, Path, description = "State key"),
    ),
    responses(
        (status = 204, description = "State key removed"),
        (status = 400, description = "Invalid key (`INVALID_CARD_STATE`)"),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn delete_card_state_key(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path((card_id, key)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    setup
        .service()
        .delete_state_key(&caller, &card_id, &key)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Clear all KV state entries for `(caller, card_id)`.
#[utoipa::path(
    delete,
    tag = "cards",
    path = "/api/v3/custom-cards/{card_id}/state",
    params(
        ("card_id" = String, Path, description = "Custom card identifier"),
    ),
    responses(
        (status = 204, description = "Card state cleared"),
        (status = 404, description = "Card not found"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn clear_card_state(
    State(setup): State<CardsSetup>,
    User(caller): User,
    Path(card_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    setup.service().clear_state(&caller, &card_id).await?;
    Ok(StatusCode::NO_CONTENT)
}
