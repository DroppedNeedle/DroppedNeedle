//! Thin HTTP handlers for personal and admin shared page layouts.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::db::DbError;
pub use droppedneedle_kernel::error::STALE_REVISION;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::layouts::PageKey;
use serde_json::json;

use super::models::{
    InheritedPageLayoutResponse, LayoutStatMetricsResponse, PageLayoutResponse,
    ResetAllPersonalLayoutsResponse, SavePageLayoutRequest, SharedPageLayoutResponse,
};
use super::service::{LayoutError, LayoutService};
use super::wiring::LayoutsSetup;
use crate::cards::handlers::CODE_CARDS_FORBIDDEN;

/// Structural or per-widget capability violation on a layout document.
pub const INVALID_LAYOUT: &str = "INVALID_LAYOUT";
/// A newly added playlist or smart playlist does not exist or is unreadable.
pub const INVALID_WIDGET_REFERENCE: &str = "INVALID_WIDGET_REFERENCE";
/// A shared house layout tried to include a personal or non-public widget.
pub const PRIVATE_WIDGET_NOT_SHARED: &str = "PRIVATE_WIDGET_NOT_SHARED";
/// Personal layout editing is disabled under `force` personalization policy.
pub const LAYOUT_LOCKED: &str = "LAYOUT_LOCKED";
/// Non-admin attempted to add an admin-only custom widget.
pub const ADMIN_WIDGET_FORBIDDEN: &str = "ADMIN_WIDGET_FORBIDDEN";

impl From<LayoutError> for ApiError {
    fn from(error: LayoutError) -> Self {
        match error {
            LayoutError::UnknownPage(page) => {
                ApiError::invalid_input(format!("Unknown layout page '{page}'."))
            }
            LayoutError::InvalidLayout { message, item_id } => {
                let err = ApiError::new(StatusCode::BAD_REQUEST, INVALID_LAYOUT, message);
                match item_id {
                    Some(id) => err.with_details(json!({ "item_id": id })),
                    None => err,
                }
            }
            LayoutError::InvalidWidgetReference { message, item_id } => {
                ApiError::new(StatusCode::BAD_REQUEST, INVALID_WIDGET_REFERENCE, message)
                    .with_details(json!({ "item_id": item_id }))
            }
            LayoutError::PrivateWidgetNotShared { message, item_id } => {
                ApiError::new(StatusCode::BAD_REQUEST, PRIVATE_WIDGET_NOT_SHARED, message)
                    .with_details(json!({ "item_id": item_id }))
            }
            LayoutError::ResetRequiresHouseDefault => ApiError::invalid_input(
                "Resetting everyone's layout is only allowed while personalization mode is 'house_default'.",
            ),
            LayoutError::LayoutLocked => ApiError::new(
                StatusCode::FORBIDDEN,
                LAYOUT_LOCKED,
                "This page layout is locked by your admin.",
            ),
            LayoutError::PolicyUnavailable => ApiError::unavailable(
                Unavailable::ServerBusy,
                "personalization policy could not be read during a layout write",
            ),
            LayoutError::AdminWidgetForbidden { item_id } => ApiError::new(
                StatusCode::FORBIDDEN,
                ADMIN_WIDGET_FORBIDDEN,
                "Only admins can add the Downloads widget.",
            )
            .with_details(json!({ "item_id": item_id })),
            LayoutError::CodeCardsForbidden { item_id } => ApiError::new(
                StatusCode::FORBIDDEN,
                CODE_CARDS_FORBIDDEN,
                "Code cards are restricted by your server's custom card policy.",
            )
            .with_details(json!({ "item_id": item_id })),
            LayoutError::StaleRevision { current_revision } => ApiError::new(
                StatusCode::CONFLICT,
                STALE_REVISION,
                "This layout was changed elsewhere. Reload and try again.",
            )
            .with_details(json!({ "current_revision": current_revision })),
            LayoutError::Store(error @ DbError::Busy { .. }) => ApiError::unavailable(
                Unavailable::ServerBusy,
                format!("database busy during a page layout request: {error}"),
            ),
            LayoutError::Store(error) => {
                ApiError::internal(format!("page layout store failed: {error}"))
            }
        }
    }
}

/// Sound and mastering figures for Home board `stat_ticket` metrics, scoped to caller's view.
#[utoipa::path(
    get,
    tag = "layouts",
    path = "/api/v3/me/layouts/stat-metrics",
    responses(
        (status = 200, description = "Sound and audio health stat ticket metrics", body = LayoutStatMetricsResponse),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn get_layout_stat_metrics(
    State(setup): State<LayoutsSetup>,
    User(caller): User,
) -> Result<Json<LayoutStatMetricsResponse>, ApiError> {
    setup
        .service()
        .stat_metrics(&caller)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read the caller's effective layout for one page.
#[utoipa::path(
    get,
    tag = "layouts",
    path = "/api/v3/me/layouts/{page}",
    params(
        ("page" = PageKey, Path, description = "Customizable board page"),
    ),
    responses(
        (status = 200, description = "Effective page layout with per-item availability", body = PageLayoutResponse),
        (status = 400, description = "Unknown layout page"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn get_my_layout(
    State(setup): State<LayoutsSetup>,
    User(caller): User,
    Path(page): Path<String>,
) -> Result<Json<PageLayoutResponse>, ApiError> {
    let page = LayoutService::parse_page(&page)?;
    setup
        .service()
        .get_personal(&caller, page)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read the layout the caller falls back to once their own is dropped, so a
/// reset can be shown before it is saved.
#[utoipa::path(
    get,
    tag = "layouts",
    path = "/api/v3/me/layouts/{page}/inherited",
    params(
        ("page" = PageKey, Path, description = "Customizable board page"),
    ),
    responses(
        (status = 200, description = "The house or built-in default layout the caller inherits", body = InheritedPageLayoutResponse),
        (status = 400, description = "Unknown layout page"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn get_inherited_layout(
    State(setup): State<LayoutsSetup>,
    User(caller): User,
    Path(page): Path<String>,
) -> Result<Json<InheritedPageLayoutResponse>, ApiError> {
    let page = LayoutService::parse_page(&page)?;
    setup
        .service()
        .get_inherited(&caller, page)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the caller's personal layout for one page with optimistic concurrency.
#[utoipa::path(
    put,
    tag = "layouts",
    path = "/api/v3/me/layouts/{page}",
    params(
        ("page" = PageKey, Path, description = "Customizable board page"),
    ),
    request_body = SavePageLayoutRequest,
    responses(
        (status = 200, description = "Saved personal page layout", body = PageLayoutResponse),
        (status = 400, description = "Invalid layout document (`INVALID_LAYOUT`) or unreadable widget reference (`INVALID_WIDGET_REFERENCE`)"),
        (status = 403, description = "Layout locked by admin (`LAYOUT_LOCKED`) or admin-only widget forbidden (`ADMIN_WIDGET_FORBIDDEN`)"),
        (status = 409, description = "Stale revision (`STALE_REVISION`)"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn put_my_layout(
    State(setup): State<LayoutsSetup>,
    User(caller): User,
    Path(page): Path<String>,
    ValidJson(body): ValidJson<SavePageLayoutRequest>,
) -> Result<Json<PageLayoutResponse>, ApiError> {
    let page = LayoutService::parse_page(&page)?;
    setup
        .service()
        .save_personal(&caller, page, body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Reset the caller's personal layout for one page back to the inherited house
/// or built-in default.
#[utoipa::path(
    delete,
    tag = "layouts",
    path = "/api/v3/me/layouts/{page}",
    params(
        ("page" = PageKey, Path, description = "Customizable board page"),
    ),
    responses(
        (status = 200, description = "Inherited page layout after clearing the caller's personal override", body = PageLayoutResponse),
        (status = 400, description = "Unknown layout page"),
        (status = 403, description = "Layout locked by admin (`LAYOUT_LOCKED`)"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn delete_my_layout(
    State(setup): State<LayoutsSetup>,
    User(caller): User,
    Path(page): Path<String>,
) -> Result<Json<PageLayoutResponse>, ApiError> {
    let page = LayoutService::parse_page(&page)?;
    setup
        .service()
        .delete_personal(&caller, page)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read the shared admin house layout and personal override count for one page.
#[utoipa::path(
    get,
    tag = "layouts",
    path = "/api/v3/admin/layouts/{page}",
    params(
        ("page" = PageKey, Path, description = "Customizable board page"),
    ),
    responses(
        (status = 200, description = "Shared house layout", body = SharedPageLayoutResponse),
        (status = 400, description = "Unknown layout page"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn get_shared_layout(
    State(setup): State<LayoutsSetup>,
    caller: Admin,
    Path(page): Path<String>,
) -> Result<Json<SharedPageLayoutResponse>, ApiError> {
    let page = LayoutService::parse_page(&page)?;
    setup
        .service()
        .get_shared(&caller, page)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the shared admin house layout for one page and notify connected tabs.
#[utoipa::path(
    put,
    tag = "layouts",
    path = "/api/v3/admin/layouts/{page}",
    params(
        ("page" = PageKey, Path, description = "Customizable board page"),
    ),
    request_body = SavePageLayoutRequest,
    responses(
        (status = 200, description = "Saved shared house layout", body = SharedPageLayoutResponse),
        (status = 400, description = "Invalid layout (`INVALID_LAYOUT`), missing playlist (`INVALID_WIDGET_REFERENCE`), or private/personal widget (`PRIVATE_WIDGET_NOT_SHARED`)"),
        (status = 409, description = "Stale revision (`STALE_REVISION`)"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn put_shared_layout(
    State(setup): State<LayoutsSetup>,
    caller: Admin,
    Path(page): Path<String>,
    ValidJson(body): ValidJson<SavePageLayoutRequest>,
) -> Result<Json<SharedPageLayoutResponse>, ApiError> {
    let page = LayoutService::parse_page(&page)?;
    setup
        .service()
        .save_shared(&caller, page, body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Reset the shared admin house layout for one page back to the built-in default.
#[utoipa::path(
    delete,
    tag = "layouts",
    path = "/api/v3/admin/layouts/{page}",
    params(
        ("page" = PageKey, Path, description = "Customizable board page"),
    ),
    responses(
        (status = 200, description = "Built-in default after clearing the shared house layout", body = SharedPageLayoutResponse),
        (status = 400, description = "Unknown layout page"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn delete_shared_layout(
    State(setup): State<LayoutsSetup>,
    caller: Admin,
    Path(page): Path<String>,
) -> Result<Json<SharedPageLayoutResponse>, ApiError> {
    let page = LayoutService::parse_page(&page)?;
    setup
        .service()
        .delete_shared(&caller, page)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Clear every user's personal layout for one page so everyone starts from the
/// shared house layout. Allowed only while personalization mode is `house_default`.
#[utoipa::path(
    post,
    tag = "layouts",
    path = "/api/v3/admin/layouts/{page}/reset-all",
    params(
        ("page" = PageKey, Path, description = "Customizable board page"),
    ),
    responses(
        (status = 200, description = "Number of users whose personal layouts were cleared", body = ResetAllPersonalLayoutsResponse),
        (status = 400, description = "Unknown layout page or personalization mode is not `house_default`"),
        (status = 503, description = "Server busy (`SERVER_BUSY`)"),
    )
)]
pub async fn reset_all_layouts(
    State(setup): State<LayoutsSetup>,
    caller: Admin,
    Path(page): Path<String>,
) -> Result<Json<ResetAllPersonalLayoutsResponse>, ApiError> {
    let page = LayoutService::parse_page(&page)?;
    setup
        .service()
        .reset_all_personal(&caller, page)
        .await
        .map(Json)
        .map_err(ApiError::from)
}
