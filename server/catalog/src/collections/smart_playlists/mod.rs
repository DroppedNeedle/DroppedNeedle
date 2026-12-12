//! Private playlists evaluated against the signed-in listener's library filters.
mod service;
mod store;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use droppedneedle_auth::User;
use droppedneedle_kernel::{
    error::ApiError,
    extract::{ValidJson, ValidQuery},
    mount::{Routes, routes},
    page::{Page, PageRequest},
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use self::service::{SmartPlaylistsService, TracksError};
use super::http::HttpResult;
use crate::local::{
    LibraryDeps,
    models::{ListOrder, TrackListSort, TrackView},
    track_rules::TrackRuleGroup,
};

const MAX_RULE_TRACKS: u32 = 10_000;

/// A portable definition using the same rules as the Tracks library.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SmartPlaylistDefinition {
    /// Rule format version. Currently 1.
    version: u8,
    rules: TrackRuleGroup,
    sort: TrackListSort,
    order: ListOrder,
    #[schema(minimum = 1, maximum = 10000)]
    limit: u32,
}

#[derive(Serialize, ToSchema)]
struct Capabilities {
    version: u8,
    fields: &'static [&'static str],
    sorts: &'static [&'static str],
    max_nodes: u8,
    max_depth: u8,
    max_limit: u32,
}

/// A saved rule. Track membership is evaluated when a client requests a page.
#[derive(Serialize, ToSchema)]
pub struct SmartPlaylist {
    /// Stable playlist id.
    pub id: String,
    /// Current definition revision for conditional edits and deletes.
    pub revision: u64,
    /// Listener-chosen display name.
    pub name: String,
    /// Include tracks this listener rated at least this many stars.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(minimum = 1, maximum = 5)]
    pub min_rating: Option<u8>,
    /// Present for rule groups. When present, this definition governs membership.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<SmartPlaylistDefinition>,
    /// Current number of matching tracks. Rule groups omit this in list responses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_count: Option<u64>,
    /// Up to 4 distinct cover URLs from matching tracks' albums.
    pub cover_urls: Vec<String>,
}

/// Create or replace a private rule.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SmartPlaylistInput {
    /// Display name, up to 200 UTF-8 bytes after trimming.
    pub name: String,
    /// Minimum rating, inclusive. Unrated tracks are excluded.
    #[schema(minimum = 1, maximum = 5)]
    pub min_rating: Option<u8>,
    pub definition: Option<SmartPlaylistDefinition>,
}

/// Create a playlist with an optional key for retrying the same request.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateSmartPlaylist {
    /// Display name, up to 200 UTF-8 bytes after trimming.
    name: String,
    /// Minimum rating, inclusive. Unrated tracks are excluded.
    #[schema(minimum = 1, maximum = 5)]
    min_rating: Option<u8>,
    definition: Option<SmartPlaylistDefinition>,
    /// A client-generated UUID scoped to this listener.
    idempotency_key: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ChangeQuery {
    /// Apply the write only if this is still the current revision.
    if_revision: Option<u64>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct MatchesQuery {
    /// Tracks per page, default 50, clamped to 1-500.
    limit: Option<u32>,
    /// The previous page's opaque `next_cursor`.
    cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct MatchesCursor {
    playlist_id: String,
    revision: u64,
    library_cursor: String,
    #[serde(default)]
    seen: u64,
}

impl From<TracksError> for ApiError {
    fn from(error: TracksError) -> Self {
        match error {
            TracksError::Collections(error) => error.into(),
            TracksError::Library(error) => error.into(),
        }
    }
}

/// Mount the definition and match routes behind the session gate.
pub fn routes() -> Routes<LibraryDeps> {
    Routes::new()
        .user(routes!(list_smart_playlists, create_smart_playlist))
        .user(routes!(capabilities))
        .user(routes!(
            get_smart_playlist,
            update_smart_playlist,
            delete_smart_playlist
        ))
        .user(routes!(smart_playlist_tracks))
}

/// Advertise the supported rule subset to playlist clients.
#[utoipa::path(
    get,
    path = "/api/v3/smart-playlists/capabilities",
    tag = "collections",
    responses((status = 200, description = "Supported portable rules", body = Capabilities))
)]
async fn capabilities(User(_caller): User) -> Json<Capabilities> {
    Json(Capabilities {
        version: 1,
        fields: &[
            "rating",
            "favorite",
            "artist",
            "genre",
            "year",
            "plays",
            "lastPlayed",
        ],
        sorts: &["title", "artist", "album", "date_added"],
        max_nodes: 9,
        max_depth: 1,
        max_limit: MAX_RULE_TRACKS,
    })
}

/// Rule-aware clients opt in to responses that can include a full definition.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct RuleVisibility {
    #[serde(default)]
    include_rule_groups: bool,
}

/// List the caller's private rules, ordered by name.
#[utoipa::path(
    get,
    path = "/api/v3/smart-playlists",
    tag = "collections",
    params(RuleVisibility),
    responses(
        (status = 200, description = "Owned smart playlists", body = [SmartPlaylist]),
        (status = 401, description = "Not authenticated"),
    )
)]
async fn list_smart_playlists(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<RuleVisibility>,
) -> HttpResult<Json<Vec<SmartPlaylist>>> {
    Ok(Json(
        SmartPlaylistsService::new(&deps)
            .list(caller.user_id(), query.include_rule_groups)
            .await?,
    ))
}

/// Save a new private rule.
#[utoipa::path(
    post,
    path = "/api/v3/smart-playlists",
    tag = "collections",
    request_body = CreateSmartPlaylist,
    responses(
        (status = 200, description = "Playlist from an equivalent earlier request", body = SmartPlaylist),
        (status = 201, description = "Created playlist", body = SmartPlaylist),
        (status = 400, description = "Invalid definition"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "Key belongs to another request or a deleted playlist"),
    )
)]
async fn create_smart_playlist(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<CreateSmartPlaylist>,
) -> HttpResult<(StatusCode, Json<SmartPlaylist>)> {
    let (playlist, reused) = SmartPlaylistsService::new(&deps)
        .create(caller.user_id(), body)
        .await?;
    let status = if reused {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(playlist)))
}

/// Get one saved rule.
#[utoipa::path(
    get,
    path = "/api/v3/smart-playlists/{playlist_id}",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id"), RuleVisibility),
    responses(
        (status = 200, description = "Owned smart playlist", body = SmartPlaylist),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such owned playlist"),
    )
)]
async fn get_smart_playlist(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<RuleVisibility>,
) -> HttpResult<Json<SmartPlaylist>> {
    Ok(Json(
        SmartPlaylistsService::new(&deps)
            .get(caller.user_id(), id, query.include_rule_groups)
            .await?,
    ))
}

/// Replace a saved rule without changing its id.
#[utoipa::path(
    put,
    path = "/api/v3/smart-playlists/{playlist_id}",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id"), ChangeQuery),
    request_body = SmartPlaylistInput,
    responses(
        (status = 200, description = "Updated smart playlist", body = SmartPlaylist),
        (status = 400, description = "Invalid definition"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such owned playlist"),
        (status = 409, description = "Definition revision has changed"),
    )
)]
async fn update_smart_playlist(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<ChangeQuery>,
    ValidJson(body): ValidJson<SmartPlaylistInput>,
) -> HttpResult<Json<SmartPlaylist>> {
    Ok(Json(
        SmartPlaylistsService::new(&deps)
            .update(caller.user_id(), id, query.if_revision, body)
            .await?,
    ))
}

/// Delete a saved rule.
#[utoipa::path(
    delete,
    path = "/api/v3/smart-playlists/{playlist_id}",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id"), ChangeQuery),
    responses(
        (status = 204, description = "Deleted"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such owned playlist"),
        (status = 409, description = "Definition revision has changed"),
    )
)]
async fn delete_smart_playlist(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<ChangeQuery>,
) -> HttpResult<StatusCode> {
    SmartPlaylistsService::new(&deps)
        .delete(caller.user_id(), id, query.if_revision)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Page through the current matching library tracks in title order.
#[utoipa::path(
    get,
    path = "/api/v3/smart-playlists/{playlist_id}/tracks",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id"), MatchesQuery),
    responses(
        (status = 200, description = "Matching tracks", body = Page<TrackView>),
        (status = 400, description = "Invalid page"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such owned playlist"),
    )
)]
async fn smart_playlist_tracks(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<MatchesQuery>,
) -> HttpResult<Json<Page<TrackView>>> {
    let page = PageRequest::<MatchesCursor>::read(query.limit, query.cursor.as_deref(), 50, 500)?;
    Ok(Json(
        SmartPlaylistsService::new(&deps)
            .tracks(caller.user_id(), id, page)
            .await?,
    ))
}
