//! Collections handlers. Thin: extract, call the service, render.
//!
//! Utoipa annotations carry the full `/api/v3` paths for the contract
//! document and for [`super::routes`], which mounts them.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use droppedneedle_auth::User;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_media::stream::download::attachment_headers;

use super::{
    error::CollectionsError,
    http::{HttpResult, playlist_private},
    models::{
        AddTracksBody, AddTracksResponse, CheckTracksBody, CheckTracksResponse, CoverUploadBody,
        CoverUploadResponse, CreateFolderBody, CreatePlaylistBody, ExportFormat, ExportQuery,
        FavoriteStatusResponse, FollowStatusResponse, FollowedArtistListResponse,
        ImportPlaylistBody, ImportPlaylistResponse, MembersBody, MembersResponse, MovePlaylistBody,
        NewReleaseListResponse, PlaylistDetail, PlaylistFoldersResponse, PlaylistListResponse,
        PlaylistSummary, PlaylistTrack, RatingLookupBody, RatingLookupResponse,
        RatingStatusResponse, RecentReleasesQuery, RemoveTracksBody, RemoveTracksResponse,
        ReorderBody, ReorderResponse, ResolveSourcesResponse, RotationPinBody, RotationStatus,
        RotationSwitchBody, SetFavoriteBody, SetRatingBody, StatusResponse, UnseenCountResponse,
        UpdateFolderBody, UpdatePlaylistBody, UpdateTrackBody, VisibilityBody,
    },
    service::CollectionsService,
    state::CollectionsState,
};

/// A plain "ok" receipt.
fn ok(message: &str) -> StatusResponse {
    StatusResponse {
        status: "ok".to_owned(),
        message: message.to_owned(),
    }
}

/// List visible playlists.
#[utoipa::path(
    get,
    path = "/api/v3/playlists",
    tag = "collections",
    responses(
        (status = 200, description = "Visible playlists", body = PlaylistListResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_playlists_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<PlaylistListResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .list_playlists(caller.user_id(), caller.is_admin())
            .await?,
    ))
}

/// Create a playlist.
#[utoipa::path(
    post,
    path = "/api/v3/playlists",
    tag = "collections",
    request_body = CreatePlaylistBody,
    responses(
        (status = 201, description = "Created playlist", body = PlaylistDetail),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn create_playlist_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(body): ValidJson<CreatePlaylistBody>,
) -> HttpResult<(StatusCode, Json<PlaylistDetail>)> {
    let detail = CollectionsService::new(&state)
        .create_playlist(caller.user_id(), &body)
        .await?;
    Ok((StatusCode::CREATED, Json(detail)))
}

/// Import a playlist from an M3U or CSV file.
#[utoipa::path(
    post,
    path = "/api/v3/playlists/import",
    tag = "collections",
    request_body = ImportPlaylistBody,
    responses(
        (status = 201, description = "The new playlist and the match report", body = ImportPlaylistResponse),
        (status = 400, description = "Bad body, blank name, or a file over 2 MB"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn import_playlist_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(body): ValidJson<ImportPlaylistBody>,
) -> HttpResult<(StatusCode, Json<ImportPlaylistResponse>)> {
    let imported = CollectionsService::new(&state)
        .import_playlist_file(caller.user_id(), &body)
        .await?;
    Ok((StatusCode::CREATED, Json(imported)))
}

/// Read one playlist.
#[utoipa::path(
    get,
    path = "/api/v3/playlists/{playlist_id}",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    responses(
        (status = 200, description = "Playlist detail", body = PlaylistDetail),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "PLAYLIST_PRIVATE: another user's private playlist, with a RedactedPlaylist in error.details"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn get_playlist_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
) -> HttpResult<Json<PlaylistDetail>> {
    let service = CollectionsService::new(&state);
    let admin = caller.is_admin();
    match service
        .get_playlist(caller.user_id(), admin, &playlist_id)
        .await
    {
        Err(CollectionsError::NotFound) => {
            let stub = service
                .private_stub(caller.user_id(), admin, &playlist_id)
                .await?;
            Err(stub.map_or_else(ApiError::not_found, |stub| playlist_private(&stub)))
        }
        detail => Ok(Json(detail?)),
    }
}

/// Rename a playlist.
#[utoipa::path(
    put,
    path = "/api/v3/playlists/{playlist_id}",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = UpdatePlaylistBody,
    responses(
        (status = 200, description = "Renamed playlist", body = PlaylistDetail),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn update_playlist_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<UpdatePlaylistBody>,
) -> HttpResult<Json<PlaylistDetail>> {
    Ok(Json(
        CollectionsService::new(&state)
            .update_playlist(caller.user_id(), &playlist_id, &body)
            .await?,
    ))
}

/// Delete a playlist.
#[utoipa::path(
    delete,
    path = "/api/v3/playlists/{playlist_id}",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    responses(
        (status = 200, description = "Deletion receipt", body = StatusResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn delete_playlist_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
) -> HttpResult<Json<StatusResponse>> {
    CollectionsService::new(&state)
        .delete_as_caller(&caller, &playlist_id)
        .await?;
    Ok(Json(ok("Playlist deleted")))
}

/// Entries an export leaves out, because they have no local file.
const SKIPPED_TRACKS_HEADER: &str = "x-droppedneedle-skipped-tracks";

/// Export one playlist as extended M3U or CSV.
///
/// Entries with no local file are left out of either format; the
/// `X-DroppedNeedle-Skipped-Tracks` header counts them.
#[utoipa::path(
    get,
    path = "/api/v3/playlists/{playlist_id}/export",
    tag = "collections",
    params(
        ("playlist_id" = String, Path, description = "Playlist id"),
        ExportQuery
    ),
    responses(
        (status = 200, description = "The playlist as extended M3U (`audio/x-mpegurl`) or CSV (`text/csv; charset=utf-8`), named in Content-Disposition",
            headers(("x-droppedneedle-skipped-tracks" = usize, description = "Entries left out because they have no local file"))),
        (status = 400, description = "Unknown format"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown playlist id, or one the caller may not read"),
    )
)]
pub async fn export_playlist_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidQuery(query): ValidQuery<ExportQuery>,
) -> HttpResult<Response> {
    let format = query.format.unwrap_or_default();
    let export = CollectionsService::new(&state)
        .export_playlist(
            caller.user_id(),
            &playlist_id,
            format,
            query.prefix.as_deref(),
        )
        .await?;
    let (extension, content_type) = match format {
        ExportFormat::M3u8 => (".m3u8", "audio/x-mpegurl"),
        ExportFormat::Csv => (".csv", "text/csv; charset=utf-8"),
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    attachment_headers(&mut headers, &format!("{}{extension}", export.file_stem));
    headers.insert(SKIPPED_TRACKS_HEADER, HeaderValue::from(export.skipped));
    Ok((headers, export.body).into_response())
}

/// Flip playlist visibility.
#[utoipa::path(
    patch,
    path = "/api/v3/playlists/{playlist_id}/visibility",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = VisibilityBody,
    responses(
        (status = 200, description = "Updated summary", body = PlaylistSummary),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn set_visibility_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<VisibilityBody>,
) -> HttpResult<Json<PlaylistSummary>> {
    Ok(Json(
        CollectionsService::new(&state)
            .set_visibility(caller.user_id(), &playlist_id, body.is_public)
            .await?,
    ))
}

/// The people a playlist is shared with.
#[utoipa::path(
    get,
    path = "/api/v3/playlists/{playlist_id}/members",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    responses(
        (status = 200, description = "Members", body = MembersResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn list_members_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
) -> HttpResult<Json<MembersResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .members(caller.user_id(), &playlist_id)
            .await?,
    ))
}

/// Share a playlist with exactly these people.
#[utoipa::path(
    put,
    path = "/api/v3/playlists/{playlist_id}/members",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = MembersBody,
    responses(
        (status = 200, description = "Members now", body = MembersResponse),
        (status = 400, description = "Bad request body, or an id that names no other user"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn set_members_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<MembersBody>,
) -> HttpResult<Json<MembersResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .set_members(
                caller.user_id(),
                &playlist_id,
                body.user_ids,
                &body.editor_ids,
            )
            .await?,
    ))
}

/// Leave a playlist shared with the caller.
#[utoipa::path(
    delete,
    path = "/api/v3/playlists/{playlist_id}/members/me",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    responses(
        (status = 200, description = "Left", body = StatusResponse),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Not shared with the caller"),
    )
)]
pub async fn leave_playlist_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
) -> HttpResult<Json<StatusResponse>> {
    CollectionsService::new(&state)
        .leave(caller.user_id(), &playlist_id)
        .await?;
    Ok(Json(ok("Left the playlist")))
}

/// Add tracks to a playlist.
#[utoipa::path(
    post,
    path = "/api/v3/playlists/{playlist_id}/tracks",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = AddTracksBody,
    responses(
        (status = 200, description = "Added tracks", body = AddTracksResponse),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn add_tracks_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<AddTracksBody>,
) -> HttpResult<Json<AddTracksResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .add_tracks(caller.user_id(), &playlist_id, &body)
            .await?,
    ))
}

/// Bulk-remove tracks from a playlist.
#[utoipa::path(
    post,
    path = "/api/v3/playlists/{playlist_id}/tracks/remove",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = RemoveTracksBody,
    responses(
        (status = 200, description = "Removal receipt", body = RemoveTracksResponse),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn remove_tracks_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<RemoveTracksBody>,
) -> HttpResult<Json<RemoveTracksResponse>> {
    let removed = CollectionsService::new(&state)
        .remove_entries(caller.user_id(), &playlist_id, &body.track_ids)
        .await?;
    Ok(Json(RemoveTracksResponse {
        status: "ok".to_owned(),
        message: format!("Removed {removed} track(s)"),
        removed,
    }))
}

/// Remove one track from a playlist.
#[utoipa::path(
    delete,
    path = "/api/v3/playlists/{playlist_id}/tracks/{track_id}",
    tag = "collections",
    params(
        ("playlist_id" = String, Path, description = "Playlist id"),
        ("track_id" = String, Path, description = "Track row id")
    ),
    responses(
        (status = 200, description = "Removal receipt", body = StatusResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist or track id"),
    )
)]
pub async fn remove_track_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path((playlist_id, track_id)): Path<(String, String)>,
) -> HttpResult<Json<StatusResponse>> {
    CollectionsService::new(&state)
        .remove_entry(caller.user_id(), &playlist_id, &track_id)
        .await?;
    Ok(Json(ok("Track removed")))
}

/// Reorder one track inside a playlist.
#[utoipa::path(
    patch,
    path = "/api/v3/playlists/{playlist_id}/tracks/reorder",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = ReorderBody,
    responses(
        (status = 200, description = "Reorder receipt", body = ReorderResponse),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist or track id"),
    )
)]
pub async fn reorder_track_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<ReorderBody>,
) -> HttpResult<Json<ReorderResponse>> {
    let actual_position = CollectionsService::new(&state)
        .move_entry(
            caller.user_id(),
            &playlist_id,
            &body.track_id,
            body.new_position,
        )
        .await?;
    Ok(Json(ReorderResponse {
        status: "ok".to_owned(),
        message: "Track reordered".to_owned(),
        actual_position,
    }))
}

/// Update one track's source fields.
#[utoipa::path(
    patch,
    path = "/api/v3/playlists/{playlist_id}/tracks/{track_id}",
    tag = "collections",
    params(
        ("playlist_id" = String, Path, description = "Playlist id"),
        ("track_id" = String, Path, description = "Track row id")
    ),
    request_body = UpdateTrackBody,
    responses(
        (status = 200, description = "Updated track", body = PlaylistTrack),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist or track id"),
    )
)]
pub async fn update_track_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path((playlist_id, track_id)): Path<(String, String)>,
    ValidJson(body): ValidJson<UpdateTrackBody>,
) -> HttpResult<Json<PlaylistTrack>> {
    Ok(Json(
        CollectionsService::new(&state)
            .update_track(caller.user_id(), &playlist_id, &track_id, &body)
            .await?,
    ))
}

/// Check which visible playlists hold each queried track.
#[utoipa::path(
    post,
    path = "/api/v3/playlists/check-tracks",
    tag = "collections",
    request_body = CheckTracksBody,
    responses(
        (status = 200, description = "Membership map", body = CheckTracksResponse),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn check_tracks_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(body): ValidJson<CheckTracksBody>,
) -> HttpResult<Json<CheckTracksResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .check_track_membership(caller.user_id(), &body)
            .await?,
    ))
}

/// Resolve each track's known sources.
#[utoipa::path(
    post,
    path = "/api/v3/playlists/{playlist_id}/resolve-sources",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    responses(
        (status = 200, description = "Source map", body = ResolveSourcesResponse),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn resolve_sources_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
) -> HttpResult<Json<ResolveSourcesResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .resolve_sources(caller.user_id(), &playlist_id)
            .await?,
    ))
}

/// Upload a playlist cover.
#[utoipa::path(
    post,
    path = "/api/v3/playlists/{playlist_id}/cover",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = CoverUploadBody,
    responses(
        (status = 200, description = "Cover URL", body = CoverUploadResponse),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn upload_cover_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<CoverUploadBody>,
) -> HttpResult<Json<CoverUploadResponse>> {
    let cover_url = CollectionsService::new(&state)
        .upload_cover(caller.user_id(), &playlist_id, &body)
        .await?;
    Ok(Json(CoverUploadResponse { cover_url }))
}

/// Serve playlist cover bytes.
#[utoipa::path(
    get,
    path = "/api/v3/playlists/{playlist_id}/cover",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    responses(
        (status = 200, description = "Cover bytes"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn get_cover_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
) -> HttpResult<Response> {
    let cover = CollectionsService::new(&state)
        .cover(caller.user_id(), &playlist_id)
        .await?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, cover.content_type),
            (header::CACHE_CONTROL, "private".to_owned()),
        ],
        cover.bytes,
    )
        .into_response())
}

/// Delete a playlist cover.
#[utoipa::path(
    delete,
    path = "/api/v3/playlists/{playlist_id}/cover",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    responses(
        (status = 200, description = "Removal receipt", body = StatusResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
    )
)]
pub async fn remove_cover_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
) -> HttpResult<Json<StatusResponse>> {
    CollectionsService::new(&state)
        .remove_cover(caller.user_id(), &playlist_id)
        .await?;
    Ok(Json(ok("Cover removed")))
}

/// Favorite or unfavorite one item.
///
/// Acts on the caller's own favourites, the ones Subsonic apps star and
/// Jellyfin apps mark. The old id of a merged item acts on the item it went
/// into, and the answer names that id.
#[utoipa::path(
    put,
    path = "/api/v3/favorites/{kind}/{item_id}",
    tag = "collections",
    params(
        ("kind" = String, Path, description = "Kind: album, artist, or track"),
        ("item_id" = String, Path, description = "Local id of the item")
    ),
    request_body = SetFavoriteBody,
    responses(
        (status = 200, description = "Favorite status", body = FavoriteStatusResponse),
        (status = 400, description = "Bad kind or body"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No live item holds the id"),
    )
)]
pub async fn set_favorite_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path((kind, item_id)): Path<(String, String)>,
    ValidJson(body): ValidJson<SetFavoriteBody>,
) -> HttpResult<Json<FavoriteStatusResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .set_favorite(caller.user_id(), &kind, &item_id, body.favorited, body.name)
            .await?,
    ))
}

/// Rate an album, track or artist, or clear the rating.
///
/// Acts on the caller's own rating, the one Subsonic apps show and set.
/// 1 to 5 stars, 0 clears. The old id of a merged item rates the item it
/// went into, and the answer names that id.
#[utoipa::path(
    put,
    path = "/api/v3/ratings/{kind}/{item_id}",
    tag = "collections",
    params(
        ("kind" = String, Path, description = "Kind: album, artist, or track"),
        ("item_id" = String, Path, description = "Local id of the rated item")
    ),
    request_body = SetRatingBody,
    responses(
        (status = 200, description = "The caller's rating now", body = RatingStatusResponse),
        (status = 400, description = "Bad kind, rating or body"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No live item holds the id"),
    )
)]
pub async fn set_rating_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path((kind, item_id)): Path<(String, String)>,
    ValidJson(body): ValidJson<SetRatingBody>,
) -> HttpResult<Json<RatingStatusResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .rate(caller.user_id(), &kind, &item_id, body)
            .await?,
    ))
}

/// Read the signed-in listener's recording rating preference.
#[utoipa::path(
    get,
    path = "/api/v3/me/recording-ratings",
    tag = "collections",
    responses((status = 200, description = "Recording rating preference", body = super::models::RecordingRatingPreference))
)]
pub async fn get_recording_ratings_preference(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<super::models::RecordingRatingPreference>> {
    Ok(Json(
        CollectionsService::new(&state)
            .recording_rating_preference(caller.user_id())
            .await?,
    ))
}

/// Change the signed-in listener's recording rating preference.
#[utoipa::path(
    put,
    path = "/api/v3/me/recording-ratings",
    tag = "collections",
    request_body = super::models::RecordingRatingPreference,
    responses((status = 200, description = "Saved recording rating preference", body = super::models::RecordingRatingPreference))
)]
pub async fn put_recording_ratings_preference(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(body): ValidJson<super::models::RecordingRatingPreference>,
) -> HttpResult<Json<super::models::RecordingRatingPreference>> {
    CollectionsService::new(&state)
        .set_recording_rating_preference(caller.user_id(), body.enabled)
        .await?;
    Ok(Json(body))
}

/// The caller's ratings of the given albums, tracks and artists.
///
/// A read that takes its ids in a body, at most 1000 of each kind. Only
/// rated ids are listed.
#[utoipa::path(
    post,
    path = "/api/v3/ratings/lookup",
    tag = "collections",
    request_body = RatingLookupBody,
    responses(
        (status = 200, description = "The caller's ratings", body = RatingLookupResponse),
        (status = 400, description = "Bad body or too many ids"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn rating_lookup_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(body): ValidJson<RatingLookupBody>,
) -> HttpResult<Json<RatingLookupResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .rating_lookup(caller.user_id(), &body)
            .await?,
    ))
}

/// Read one artist's follow status.
#[utoipa::path(
    get,
    path = "/api/v3/artists/{artist_mbid}/follow-status",
    tag = "collections",
    params(("artist_mbid" = String, Path, description = "Artist MBID")),
    responses(
        (status = 200, description = "Follow status", body = FollowStatusResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn get_follow_status_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(artist_mbid): Path<String>,
) -> HttpResult<Json<FollowStatusResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .follow_status(caller.user_id(), &artist_mbid)
            .await?,
    ))
}

/// List the caller's followed artists.
#[utoipa::path(
    get,
    path = "/api/v3/following/artists",
    tag = "collections",
    responses(
        (status = 200, description = "Followed artists", body = FollowedArtistListResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_followed_artists_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<FollowedArtistListResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .list_followed(caller.user_id())
            .await?,
    ))
}

/// List recent-window sightings for followed artists.
#[utoipa::path(
    get,
    path = "/api/v3/following/new-releases/recent",
    tag = "collections",
    params(RecentReleasesQuery),
    responses(
        (status = 200, description = "Recent releases", body = NewReleaseListResponse),
        (status = 400, description = "Bad window or limit"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_recent_releases_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidQuery(query): ValidQuery<RecentReleasesQuery>,
) -> HttpResult<Json<NewReleaseListResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .recent_releases(caller.user_id(), &query)
            .await?,
    ))
}

/// Count unseen sightings for the caller.
#[utoipa::path(
    get,
    path = "/api/v3/following/new-releases/unseen-count",
    tag = "collections",
    responses(
        (status = 200, description = "Unseen count", body = UnseenCountResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn unseen_count_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<UnseenCountResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .unseen_count(caller.user_id())
            .await?,
    ))
}

/// Mark the caller's sightings seen.
#[utoipa::path(
    post,
    path = "/api/v3/following/new-releases/seen",
    tag = "collections",
    responses(
        (status = 200, description = "Zeroed count", body = UnseenCountResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn mark_seen_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<UnseenCountResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .mark_seen(caller.user_id())
            .await?,
    ))
}

/// The caller's lists on rotation: the switch, when they next change and
/// the ideas waiting their turn.
#[utoipa::path(
    get,
    path = "/api/v3/me/rotation",
    tag = "collections",
    responses(
        (status = 200, description = "Lists on rotation", body = RotationStatus),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn get_rotation_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<RotationStatus>> {
    Ok(Json(
        CollectionsService::new(&state)
            .rotation_status(caller.user_id())
            .await?,
    ))
}

/// Turn the caller's lists on rotation on or off. Off deletes them.
#[utoipa::path(
    put,
    path = "/api/v3/me/rotation",
    tag = "collections",
    request_body = RotationSwitchBody,
    responses(
        (status = 200, description = "Lists on rotation", body = RotationStatus),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn set_rotation_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(body): ValidJson<RotationSwitchBody>,
) -> HttpResult<Json<RotationStatus>> {
    Ok(Json(
        CollectionsService::new(&state)
            .set_rotation(caller.user_id(), body.enabled)
            .await?,
    ))
}

/// Keep one of the caller's lists on rotation on past Monday, or let it go.
#[utoipa::path(
    put,
    path = "/api/v3/playlists/{playlist_id}/rotation",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = RotationPinBody,
    responses(
        (status = 200, description = "Updated summary", body = PlaylistSummary),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
        (status = 409, description = "Not on rotation, or always on"),
    )
)]
pub async fn pin_rotation_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<RotationPinBody>,
) -> HttpResult<Json<PlaylistSummary>> {
    Ok(Json(
        CollectionsService::new(&state)
            .pin_rotation(caller.user_id(), &playlist_id, body.pinned)
            .await?,
    ))
}

/// Save one of the caller's lists on rotation as an ordinary playlist.
#[utoipa::path(
    post,
    path = "/api/v3/playlists/{playlist_id}/rotation/copy",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    responses(
        (status = 201, description = "The copy", body = PlaylistDetail),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Owner only"),
        (status = 404, description = "Unknown playlist id"),
        (status = 409, description = "Not on rotation"),
    )
)]
pub async fn copy_rotation_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
) -> HttpResult<(StatusCode, Json<PlaylistDetail>)> {
    let copy = CollectionsService::new(&state)
        .copy_rotation(caller.user_id(), &playlist_id)
        .await?;
    Ok((StatusCode::CREATED, Json(copy)))
}

/// The caller's playlist folders and where they filed their playlists.
#[utoipa::path(
    get,
    path = "/api/v3/playlist-folders",
    tag = "collections",
    responses(
        (status = 200, description = "Folders and placements", body = PlaylistFoldersResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_folders_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
) -> HttpResult<Json<PlaylistFoldersResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .folders(caller.user_id())
            .await?,
    ))
}

/// Make a playlist folder.
#[utoipa::path(
    post,
    path = "/api/v3/playlist-folders",
    tag = "collections",
    request_body = CreateFolderBody,
    responses(
        (status = 200, description = "Folders and placements now", body = PlaylistFoldersResponse),
        (status = 400, description = "Bad name"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown parent folder"),
    )
)]
pub async fn create_folder_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    ValidJson(body): ValidJson<CreateFolderBody>,
) -> HttpResult<Json<PlaylistFoldersResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .create_folder(caller.user_id(), &body.name, body.parent_id)
            .await?,
    ))
}

/// Rename a playlist folder, move it, or both.
#[utoipa::path(
    patch,
    path = "/api/v3/playlist-folders/{folder_id}",
    tag = "collections",
    params(("folder_id" = String, Path, description = "Folder id")),
    request_body = UpdateFolderBody,
    responses(
        (status = 200, description = "Folders and placements now", body = PlaylistFoldersResponse),
        (status = 400, description = "Bad name, or nothing to change"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown folder or parent folder"),
        (status = 409, description = "The move would put the folder inside itself"),
    )
)]
pub async fn update_folder_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(folder_id): Path<String>,
    ValidJson(body): ValidJson<UpdateFolderBody>,
) -> HttpResult<Json<PlaylistFoldersResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .update_folder(caller.user_id(), &folder_id, body.name, body.parent_id)
            .await?,
    ))
}

/// Delete a playlist folder. Its folders move up a level; no playlist is
/// touched.
#[utoipa::path(
    delete,
    path = "/api/v3/playlist-folders/{folder_id}",
    tag = "collections",
    params(("folder_id" = String, Path, description = "Folder id")),
    responses(
        (status = 200, description = "Folders and placements now", body = PlaylistFoldersResponse),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown folder"),
    )
)]
pub async fn delete_folder_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(folder_id): Path<String>,
) -> HttpResult<Json<PlaylistFoldersResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .delete_folder(caller.user_id(), &folder_id)
            .await?,
    ))
}

/// File a playlist the caller may read in one of their folders, or at the
/// top, out of any other folder.
#[utoipa::path(
    put,
    path = "/api/v3/playlists/{playlist_id}/folder",
    tag = "collections",
    params(("playlist_id" = String, Path, description = "Playlist id")),
    request_body = MovePlaylistBody,
    responses(
        (status = 200, description = "Folders and placements now", body = PlaylistFoldersResponse),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown playlist or folder"),
    )
)]
pub async fn move_playlist_handler(
    State(state): State<CollectionsState>,
    User(caller): User,
    Path(playlist_id): Path<String>,
    ValidJson(body): ValidJson<MovePlaylistBody>,
) -> HttpResult<Json<PlaylistFoldersResponse>> {
    Ok(Json(
        CollectionsService::new(&state)
            .move_playlist(caller.user_id(), &playlist_id, body.folder_id)
            .await?,
    ))
}
