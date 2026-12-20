//! Thin HTTP handlers for admin-listed scrobble servers and each person's
//! links to them.

use std::sync::Arc;

use axum::{
    Json,
    extract::{FromRef, Path, State},
    http::StatusCode,
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::jobs::queue::JobError;
use droppedneedle_kernel::mount::{Routes, routes};
use serde_json::json;

use super::client::{ScrobblerClient, TokenAnswer, normalize_base, token_is_sendable};
use super::courier::ServerCourier;
use super::models::{
    MyScrobbleServer, ScrobbleServerInput, ScrobbleServerLink, ScrobbleServerLinked,
    ScrobbleServerSaved, ScrobbleServerToggle, ScrobbleServerView, TokenCheck,
};
use super::store::{AdminError, LinkError, ScrobblerStore};

/// Invalid server name or address field.
pub const SCROBBLE_SERVER_ADDRESS: &str = "SCROBBLE_SERVER_ADDRESS";
/// The install already holds ten servers.
pub const SCROBBLE_SERVER_LIMIT: &str = "SCROBBLE_SERVER_LIMIT";
/// Another server already has the name, case-insensitively.
pub const SCROBBLE_SERVER_NAME_TAKEN: &str = "SCROBBLE_SERVER_NAME_TAKEN";
/// The server's address changed while a token was being checked.
pub const SCROBBLE_SERVER_CHANGED: &str = "SCROBBLE_SERVER_CHANGED";
/// The server refused the token.
pub const SCROBBLE_TOKEN_INVALID: &str = "SCROBBLE_TOKEN_INVALID";
/// The address is not a ListenBrainz-compatible API.
pub const SCROBBLE_SERVER_NOT_API: &str = "SCROBBLE_SERVER_NOT_API";

/// What the scrobble server routes need.
#[derive(Clone)]
pub struct ScrobblersDeps {
    /// The server and link store.
    pub store: Arc<ScrobblerStore>,
    /// The outbound client.
    pub client: ScrobblerClient,
    /// The job and Now Playing courier.
    pub courier: Arc<ServerCourier>,
}

fn store_error(error: DbError) -> ApiError {
    match error {
        DbError::Busy { .. } | DbError::LaneClosed => {
            ApiError::unavailable(Unavailable::ServerBusy, error)
        }
        other => ApiError::internal(other),
    }
}

fn job_error(error: JobError) -> ApiError {
    match error {
        JobError::Db(error) => store_error(error),
        other => ApiError::internal(other),
    }
}

fn admin_error(error: AdminError) -> ApiError {
    match error {
        AdminError::NotFound => ApiError::not_found(),
        AdminError::NameTaken => ApiError::new(
            StatusCode::CONFLICT,
            SCROBBLE_SERVER_NAME_TAKEN,
            "Another scrobble server already has that name.",
        )
        .with_details(json!({ "field": "name" })),
        AdminError::Limit => ApiError::new(
            StatusCode::CONFLICT,
            SCROBBLE_SERVER_LIMIT,
            "At most 10 scrobble servers may be configured.",
        )
        .with_details(json!({ "max": 10 })),
        AdminError::Db(error) => store_error(error),
    }
}

fn link_error(error: LinkError) -> ApiError {
    match error {
        LinkError::NotFound => ApiError::not_found(),
        LinkError::AddressChanged => ApiError::new(
            StatusCode::CONFLICT,
            SCROBBLE_SERVER_CHANGED,
            "The server's address just changed; connect again.",
        ),
        LinkError::Seal(error) => ApiError::internal(error),
        LinkError::Job(error) => job_error(error),
        LinkError::Db(error) => store_error(error),
    }
}

fn validate_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 48 || name.chars().any(char::is_control) {
        return Err(
            ApiError::invalid_input("The name must be 1 to 48 characters.")
                .with_details(json!({ "field": "name" })),
        );
    }
    Ok(name.to_owned())
}

fn validate_base(raw: &str) -> Result<String, ApiError> {
    normalize_base(raw).map_err(|reason| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            SCROBBLE_SERVER_ADDRESS,
            reason.to_string(),
        )
        .with_details(json!({ "field": "base_url" }))
    })
}

/// Every admin-configured scrobble server.
#[utoipa::path(
    get,
    tag = "listening",
    path = "/api/v3/admin/scrobble-servers",
    responses(
        (status = 200, description = "Configured scrobble servers", body = Vec<ScrobbleServerView>),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn list_scrobble_servers(
    State(deps): State<ScrobblersDeps>,
    _admin: Admin,
) -> Result<Json<Vec<ScrobbleServerView>>, ApiError> {
    deps.store.list_admin().await.map(Json).map_err(store_error)
}

/// Create one admin-listed scrobble server.
#[utoipa::path(
    post,
    tag = "listening",
    path = "/api/v3/admin/scrobble-servers",
    request_body = ScrobbleServerInput,
    responses(
        (status = 201, description = "Scrobble server created", body = ScrobbleServerSaved),
        (status = 400, description = "Invalid name or address"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 409, description = "Server limit reached or name already taken"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn create_scrobble_server(
    State(deps): State<ScrobblersDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<ScrobbleServerInput>,
) -> Result<(StatusCode, Json<ScrobbleServerSaved>), ApiError> {
    let name = validate_name(&body.name)?;
    let base_url = validate_base(&body.base_url)?;
    let server = deps
        .store
        .create_server(&name, &base_url, body.enabled)
        .await
        .map_err(admin_error)?;
    let check = Some(deps.client.probe(&server.base_url).await);
    Ok((
        StatusCode::CREATED,
        Json(ScrobbleServerSaved {
            server,
            check,
            links_reset: 0,
        }),
    ))
}

/// Replace one admin-listed scrobble server.
#[utoipa::path(
    put,
    tag = "listening",
    path = "/api/v3/admin/scrobble-servers/{id}",
    params(("id" = String, Path, description = "Scrobble server id")),
    request_body = ScrobbleServerInput,
    responses(
        (status = 200, description = "Scrobble server saved", body = ScrobbleServerSaved),
        (status = 400, description = "Invalid name or address"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Server not found"),
        (status = 409, description = "Name already taken"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn update_scrobble_server(
    State(deps): State<ScrobblersDeps>,
    _admin: Admin,
    Path(id): Path<String>,
    ValidJson(body): ValidJson<ScrobbleServerInput>,
) -> Result<Json<ScrobbleServerSaved>, ApiError> {
    let name = validate_name(&body.name)?;
    let base_url = validate_base(&body.base_url)?;
    let updated = deps
        .store
        .update_server(&id, &name, &base_url, body.enabled)
        .await
        .map_err(admin_error)?;
    if updated.address_changed || !updated.server.enabled {
        deps.courier.forget_rests(&id);
    }
    let check = if updated.address_changed {
        Some(deps.client.probe(&updated.server.base_url).await)
    } else {
        None
    };
    Ok(Json(ScrobbleServerSaved {
        server: updated.server,
        check,
        links_reset: updated.links_reset,
    }))
}

/// Delete one admin-listed scrobble server.
#[utoipa::path(
    delete,
    tag = "listening",
    path = "/api/v3/admin/scrobble-servers/{id}",
    params(("id" = String, Path, description = "Scrobble server id")),
    responses(
        (status = 204, description = "Scrobble server deleted"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Server not found"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn delete_scrobble_server(
    State(deps): State<ScrobblersDeps>,
    _admin: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if deps.store.delete_server(&id).await.map_err(store_error)? {
        deps.courier.forget_rests(&id);
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

/// The caller's scrobble server roster.
#[utoipa::path(
    get,
    tag = "listening",
    path = "/api/v3/me/connections/scrobble-servers",
    responses(
        (status = 200, description = "Scrobble servers for the caller", body = Vec<MyScrobbleServer>),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn list_my_scrobble_servers(
    State(deps): State<ScrobblersDeps>,
    User(user): User,
) -> Result<Json<Vec<MyScrobbleServer>>, ApiError> {
    deps.store
        .my_servers(user.user_id())
        .await
        .map(Json)
        .map_err(store_error)
}

/// Link the caller's token to one admin-listed server.
#[utoipa::path(
    put,
    tag = "listening",
    path = "/api/v3/me/connections/scrobble-servers/{id}",
    params(("id" = String, Path, description = "Scrobble server id")),
    request_body = ScrobbleServerLink,
    responses(
        (status = 200, description = "Scrobble server linked", body = ScrobbleServerLinked),
        (status = 400, description = "Token refused or address is not an API"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Server not found or off"),
        (status = 409, description = "Server address changed; connect again"),
        (status = 503, description = "The scrobble server is not answering or the server is busy"),
    )
)]
pub async fn link_scrobble_server(
    State(deps): State<ScrobblersDeps>,
    User(user): User,
    Path(id): Path<String>,
    ValidJson(body): ValidJson<ScrobbleServerLink>,
) -> Result<Json<ScrobbleServerLinked>, ApiError> {
    let token = body.user_token.trim().to_owned();
    if !token_is_sendable(&token) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            SCROBBLE_TOKEN_INVALID,
            "That token cannot be sent in a request.",
        )
        .with_details(json!({ "field": "user_token" })));
    }
    let Some(server) = deps.store.server_for_link(&id).await.map_err(store_error)? else {
        return Err(ApiError::not_found());
    };
    if !server.enabled {
        return Err(ApiError::not_found());
    }
    let (confirmed, token_check) = match deps.client.validate_token(&server.base_url, &token).await
    {
        TokenAnswer::Verified => (true, TokenCheck::Verified),
        TokenAnswer::Unchecked => (false, TokenCheck::Unchecked),
        TokenAnswer::Invalid => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                SCROBBLE_TOKEN_INVALID,
                "The server refused that token.",
            )
            .with_details(json!({ "field": "user_token" })));
        }
        TokenAnswer::NotApi => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                SCROBBLE_SERVER_NOT_API,
                "That address is not a ListenBrainz-compatible API.",
            ));
        }
        TokenAnswer::Unavailable { retry_after } => {
            return Err(ApiError::unavailable(
                Unavailable::Provider {
                    provider: "scrobble_server",
                    retry_after,
                },
                "the scrobble server did not answer",
            ));
        }
    };
    let saved = deps
        .store
        .save_link(user.user_id(), &id, &server.base_url, &token, confirmed)
        .await
        .map_err(link_error)?;
    Ok(Json(ScrobbleServerLinked {
        server: saved,
        token_check,
    }))
}

/// Switch one linked scrobble server on or off.
#[utoipa::path(
    patch,
    tag = "listening",
    path = "/api/v3/me/connections/scrobble-servers/{id}",
    params(("id" = String, Path, description = "Scrobble server id")),
    request_body = ScrobbleServerToggle,
    responses(
        (status = 200, description = "Scrobble server link", body = MyScrobbleServer),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No link to that server"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn toggle_my_scrobble_server(
    State(deps): State<ScrobblersDeps>,
    User(user): User,
    Path(id): Path<String>,
    ValidJson(body): ValidJson<ScrobbleServerToggle>,
) -> Result<Json<MyScrobbleServer>, ApiError> {
    deps.store
        .set_link_enabled(user.user_id(), &id, body.scrobbling)
        .await
        .map(Json)
        .map_err(link_error)
}

/// Remove the caller's link to one scrobble server.
#[utoipa::path(
    delete,
    tag = "listening",
    path = "/api/v3/me/connections/scrobble-servers/{id}",
    params(("id" = String, Path, description = "Scrobble server id")),
    responses(
        (status = 204, description = "Scrobble server unlinked"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No link to that server"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn unlink_scrobble_server(
    State(deps): State<ScrobblersDeps>,
    User(user): User,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if deps
        .store
        .delete_link(user.user_id(), &id)
        .await
        .map_err(store_error)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

/// Every scrobble server route: admin CRUD and each person's links.
pub fn routes<S>() -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    ScrobblersDeps: FromRef<S>,
{
    Routes::new()
        .admin(routes!(list_scrobble_servers, create_scrobble_server))
        .admin(routes!(update_scrobble_server, delete_scrobble_server))
        .user(routes!(list_my_scrobble_servers))
        .user(routes!(
            link_scrobble_server,
            toggle_my_scrobble_server,
            unlink_scrobble_server
        ))
}
