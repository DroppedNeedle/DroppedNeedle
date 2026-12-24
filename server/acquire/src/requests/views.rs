//! View and approval handlers: active, history, wanted, the request and
//! personal-mix approval queues, and the personal-mix refresh route. The
//! auto-download approvals are the follows' routes.
//!
//! Route posture: reads need any authenticated principal (admins see every
//! row, anyone else sees their own); every approval verb needs an admin;
//! refresh needs any authenticated principal. Handler docs name the full
//! `/api/v3` path for the contract document.

use axum::{
    Json,
    extract::{Path, State},
    response::IntoResponse,
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};

use super::batches::models::{
    ApprovalCardListResponse, CardDecision, CardDecisionResult, LibraryAddsDecision,
};
use super::error::RequestsError;
use super::http::{decided_reply, mix_reply};
use super::models::{
    ActionResponse, ActiveCountResponse, ActiveRequestsQuery, ActiveRequestsResponse, HistoryQuery,
    HistoryResponse, KindQuery, ListenBrainzImportResponse, ListenBrainzPlaylistsResponse,
    PersonalMixApprovalsResponse, RefreshResponse, RequestKind, WantedActionResponse,
    WantedRemovalResponse, WantedResponse,
};
use super::service::RequestsService;
use super::state::{MixRoutes, RequestsState};

/// Resolve the `kind` query to a request kind. Unknown values are 400.
fn resolve_kind(query: &KindQuery) -> Result<RequestKind, RequestsError> {
    match query.kind.as_deref() {
        None => Ok(RequestKind::Album),
        Some(value) => RequestKind::parse(value).ok_or_else(|| RequestsError::InvalidInput {
            message: "kind must be album or track".to_owned(),
        }),
    }
}

/// Live asks. `GET /api/v3/requests/active`. Admins see every row unless
/// `mine_only=true` is passed.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/active",
    params(ActiveRequestsQuery),
    responses((status = 200, body = ActiveRequestsResponse))
)]
pub async fn active_handler(
    State(state): State<RequestsState>,
    User(principal): User,
    ValidQuery(query): ValidQuery<ActiveRequestsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .active(&principal, query.mine_only.unwrap_or(false))
            .await?,
    ))
}

/// Live-ask count. `GET /api/v3/requests/active/count`.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/active/count",
    responses((status = 200, body = ActiveCountResponse))
)]
pub async fn active_count_handler(
    State(state): State<RequestsState>,
    User(principal): User,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .active_count(&principal)
            .await?,
    ))
}

/// Paged history. `GET /api/v3/requests/history`. Admins see every row.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/history",
    params(HistoryQuery),
    responses((status = 200, body = HistoryResponse))
)]
pub async fn history_handler(
    State(state): State<RequestsState>,
    User(principal): User,
    ValidQuery(query): ValidQuery<HistoryQuery>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .history(&principal, &query)
            .await?,
    ))
}

/// Rows waiting for review. `GET /api/v3/requests/approvals`. Admin only.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/approvals",
    responses((status = 200, body = ActiveRequestsResponse))
)]
pub async fn approvals_handler(
    State(state): State<RequestsState>,
    admin: Admin,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .pending_approvals(&admin)
            .await?,
    ))
}

/// Pending-review badge count across all three queues.
/// `GET /api/v3/requests/approvals/count`. Admin only.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/approvals/count",
    responses((status = 200, body = ActiveCountResponse))
)]
pub async fn approvals_count_handler(
    State(state): State<RequestsState>,
    admin: Admin,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .pending_approval_count(&admin)
            .await?,
    ))
}

/// The approval cards: each playlist press of a plain user whose albums
/// wait for approval, decided as one. `GET /api/v3/requests/approvals/batches`.
/// Admin only.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/approvals/batches",
    responses((status = 200, body = ApprovalCardListResponse))
)]
pub async fn approval_cards_handler(
    State(state): State<RequestsState>,
    admin: Admin,
) -> Result<Json<ApprovalCardListResponse>, ApiError> {
    Ok(Json(
        RequestsService::new(&state).approval_cards(&admin).await?,
    ))
}

/// Decide one approval card: approve the albums named, reject every other
/// album still waiting on it, in one write.
/// `POST /api/v3/requests/approvals/batches/{batch_id}/decide`. Admin only.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/approvals/batches/{batch_id}/decide",
    params(("batch_id" = String, Path, description = "Approval card id")),
    request_body = CardDecision,
    responses(
        (status = 200, body = CardDecisionResult),
        (status = 404, description = "No such approval card"),
    )
)]
pub async fn decide_card_handler(
    State(state): State<RequestsState>,
    admin: Admin,
    Path(batch_id): Path<String>,
    ValidJson(body): ValidJson<CardDecision>,
) -> Result<Json<CardDecisionResult>, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .decide_card(&admin, &batch_id, &body.approve)
            .await?,
    ))
}

/// Decide one person's "Add from the server" card: the albums named in
/// `approve_ids` join their library, those in `reject_ids` go back on the
/// server to ask for again, and any other ask on the card keeps waiting.
/// Nothing downloads. `POST /api/v3/requests/approvals/library-adds/{user_id}/decide`.
/// Admin only.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/approvals/library-adds/{user_id}/decide",
    params(("user_id" = String, Path, description = "The asker's account id")),
    request_body = LibraryAddsDecision,
    responses(
        (status = 200, body = CardDecisionResult),
        (status = 400, description = "No ids, or more than 50,000 (INVALID_INPUT)"),
    )
)]
pub async fn decide_library_adds_handler(
    State(state): State<RequestsState>,
    admin: Admin,
    Path(user_id): Path<String>,
    ValidJson(body): ValidJson<LibraryAddsDecision>,
) -> Result<Json<CardDecisionResult>, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .decide_library_adds(&admin, &user_id, &body)
            .await?,
    ))
}

/// Approve one waiting ask and dispatch it.
/// `POST /api/v3/requests/approvals/{musicbrainz_id}/approve`. Admin only.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/approvals/{musicbrainz_id}/approve",
    params(("musicbrainz_id" = String, Path, description = "Album or recording MBID"), KindQuery),
    responses((status = 200, body = ActionResponse))
)]
pub async fn approve_handler(
    State(state): State<RequestsState>,
    admin: Admin,
    Path(musicbrainz_id): Path<String>,
    ValidQuery(query): ValidQuery<KindQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let kind = resolve_kind(&query)?;
    Ok(Json(decided_reply(
        RequestsService::new(&state)
            .approve_request(&admin, &musicbrainz_id, kind)
            .await?,
    )))
}

/// Reject one waiting ask.
/// `POST /api/v3/requests/approvals/{musicbrainz_id}/reject`. Admin only.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/approvals/{musicbrainz_id}/reject",
    params(("musicbrainz_id" = String, Path, description = "Album or recording MBID"), KindQuery),
    responses((status = 200, body = ActionResponse))
)]
pub async fn reject_handler(
    State(state): State<RequestsState>,
    admin: Admin,
    Path(musicbrainz_id): Path<String>,
    ValidQuery(query): ValidQuery<KindQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let kind = resolve_kind(&query)?;
    Ok(Json(decided_reply(
        RequestsService::new(&state)
            .reject_request(&admin, &musicbrainz_id, kind)
            .await?,
    )))
}

/// Wanted watches plus the still-retrying set.
/// `GET /api/v3/requests/wanted`. Admins see every row.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/wanted",
    responses((status = 200, body = WantedResponse))
)]
pub async fn wanted_handler(
    State(state): State<RequestsState>,
    User(principal): User,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(RequestsService::new(&state).wanted(&principal).await?))
}

/// Pause one wanted watch. `POST /api/v3/requests/wanted/{musicbrainz_id}/stop`.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/wanted/{musicbrainz_id}/stop",
    params(("musicbrainz_id" = String, Path, description = "Release-group MBID")),
    responses((status = 200, body = WantedActionResponse))
)]
pub async fn wanted_stop_handler(
    State(state): State<RequestsState>,
    User(principal): User,
    Path(musicbrainz_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .wanted_stop(&principal, &musicbrainz_id)
            .await?,
    ))
}

/// Resume one wanted watch.
/// `POST /api/v3/requests/wanted/{musicbrainz_id}/resume`.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/wanted/{musicbrainz_id}/resume",
    params(("musicbrainz_id" = String, Path, description = "Release-group MBID")),
    responses((status = 200, body = WantedActionResponse))
)]
pub async fn wanted_resume_handler(
    State(state): State<RequestsState>,
    User(principal): User,
    Path(musicbrainz_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .wanted_resume(&principal, &musicbrainz_id)
            .await?,
    ))
}

/// Clear one watch's unseen candidates.
/// `POST /api/v3/requests/wanted/{musicbrainz_id}/seen`.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/wanted/{musicbrainz_id}/seen",
    params(("musicbrainz_id" = String, Path, description = "Release-group MBID")),
    responses((status = 200, body = WantedActionResponse))
)]
pub async fn wanted_seen_handler(
    State(state): State<RequestsState>,
    User(principal): User,
    Path(musicbrainz_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .wanted_seen(&principal, &musicbrainz_id)
            .await?,
    ))
}

/// Remove one wanted watch, stopping it first if it is active.
/// `DELETE /api/v3/requests/wanted/{musicbrainz_id}`.
#[utoipa::path(
    delete,
    tag = "requests",
    path = "/api/v3/requests/wanted/{musicbrainz_id}",
    params(("musicbrainz_id" = String, Path, description = "Release-group MBID")),
    responses((status = 200, body = WantedRemovalResponse))
)]
pub async fn wanted_remove_handler(
    State(state): State<RequestsState>,
    User(principal): User,
    Path(musicbrainz_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .wanted_remove(&principal, &musicbrainz_id)
            .await?,
    ))
}

/// Remove every stopped or fulfilled watch the caller can see.
/// `POST /api/v3/requests/wanted/clear-finished`. An admin's covers everyone's.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/wanted/clear-finished",
    responses((status = 200, body = WantedRemovalResponse))
)]
pub async fn wanted_clear_finished_handler(
    State(state): State<RequestsState>,
    User(principal): User,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state)
            .wanted_clear_finished(&principal)
            .await?,
    ))
}

/// Pending personal-mix approvals.
/// `GET /api/v3/requests/personal-mix-approvals`. Admin only.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/personal-mix-approvals",
    responses((status = 200, body = PersonalMixApprovalsResponse))
)]
pub async fn mix_approvals_handler(
    State(state): State<RequestsState>,
    admin: Admin,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state).mix_approvals(&admin).await?,
    ))
}

/// Approve one mix auto-request grant.
/// `POST /api/v3/requests/personal-mix-approvals/{user_id}/approve`.
/// Admin only.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/personal-mix-approvals/{user_id}/approve",
    params(("user_id" = String, Path, description = "Requesting user id")),
    responses((status = 200, body = ActionResponse))
)]
pub async fn approve_mix_handler(
    State(state): State<RequestsState>,
    admin: Admin,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(mix_reply(
        RequestsService::new(&state)
            .approve_mix(&admin, &user_id)
            .await?,
    )))
}

/// Reject one mix auto-request ask.
/// `POST /api/v3/requests/personal-mix-approvals/{user_id}/reject`.
/// Admin only.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/personal-mix-approvals/{user_id}/reject",
    params(("user_id" = String, Path, description = "Requesting user id")),
    responses((status = 200, body = ActionResponse))
)]
pub async fn reject_mix_handler(
    State(state): State<MixRoutes>,
    admin: Admin,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(mix_reply(
        RequestsService::new(&state.requests)
            .reject_mix(&admin, &user_id, &state.mixer)
            .await?,
    )))
}

/// Revoke one mix auto-request grant.
/// `POST /api/v3/requests/personal-mix-approvals/{user_id}/revoke`.
/// Admin only.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/personal-mix-approvals/{user_id}/revoke",
    params(("user_id" = String, Path, description = "Requesting user id")),
    responses((status = 200, body = ActionResponse))
)]
pub async fn revoke_mix_handler(
    State(state): State<MixRoutes>,
    admin: Admin,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(mix_reply(
        RequestsService::new(&state.requests)
            .revoke_mix(&admin, &user_id, &state.mixer)
            .await?,
    )))
}

/// Refresh one user's personal mix.
/// `POST /api/v3/requests/personal-mix/refresh`. Repeat calls while a build
/// runs answer `already_running`; unlinked users get 400.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/personal-mix/refresh",
    responses(
        (status = 200, body = RefreshResponse),
        (status = 400, description = "ListenBrainz is not connected"),
    )
)]
pub async fn refresh_mix_handler(
    State(state): State<MixRoutes>,
    User(principal): User,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        RequestsService::new(&state.requests)
            .refresh_personal_mix(&principal, &state.mixer)
            .await?,
    ))
}

/// The caller's own ListenBrainz playlists, each with the playlist here it
/// was imported to. `GET /api/v3/acquire/listenbrainz/playlists`.
#[utoipa::path(
    get,
    tag = "imports",
    path = "/api/v3/acquire/listenbrainz/playlists",
    responses(
        (status = 200, body = ListenBrainzPlaylistsResponse),
        (status = 400, description = "ListenBrainz is off or not connected"),
        (status = 409, description = "ListenBrainz rejected the caller's token"),
        (status = 503, description = "ListenBrainz did not answer"),
    )
)]
pub async fn listenbrainz_playlists_handler(
    State(state): State<MixRoutes>,
    User(principal): User,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        state
            .mixer
            .listenbrainz_playlists(principal.user_id())
            .await?,
    ))
}

/// Import or re-import one of the caller's ListenBrainz playlists in place;
/// an already-imported playlist keeps its id, custom name, folder placement,
/// sharing, and cover while replacing its entries.
/// `POST /api/v3/acquire/listenbrainz/playlists/{id}/import`.
#[utoipa::path(
    post,
    tag = "imports",
    path = "/api/v3/acquire/listenbrainz/playlists/{id}/import",
    params(("id" = String, Path, description = "ListenBrainz playlist id")),
    responses(
        (status = 200, body = ListenBrainzImportResponse),
        (status = 400, description = "Not a playlist the caller can import"),
        (status = 409, description = "ListenBrainz rejected the caller's token"),
        (status = 503, description = "ListenBrainz did not answer"),
    )
)]
pub async fn import_listenbrainz_playlist_handler(
    State(state): State<MixRoutes>,
    User(principal): User,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let playlist_id = state
        .mixer
        .import_listenbrainz_playlist(principal.user_id(), &id)
        .await?;
    Ok(Json(ListenBrainzImportResponse { playlist_id }))
}
