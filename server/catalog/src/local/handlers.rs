//! Thin Axum handlers for the library reads.
//!
//! Every handler answers one route: extract, call the service, render.
//! Status mapping lives in `From<LibraryFailure> for ApiError` (`super::error`).

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use droppedneedle_auth::{Admin, Principal, User};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};

use super::LibraryDeps;
use super::models::{
    AlbumDetailView, AlbumFormatCounts, AlbumPage, AlbumQuery, ArtistGapQuery, ArtistGapResponse,
    ArtistPage, ArtistQuery, ArtistView, CursorQuery, DecadesResponse, GenresResponse, LetterIndex,
    LibraryAlbumStatus, LibraryMembershipRequest, LibraryMembershipResponse, ListPageQuery,
    LyricsView, PageQuery, PlayStatsQuery, RecentQuery, ResolveTracksRequest,
    ResolveTracksResponse, ServerPlaysQuery, StatsView, SuggestionsQuery, SuggestionsResponse,
    TrackCopies, TrackListPage, TrackPage, TrackQuery, TrackView, UnlinkedCopies,
    UnlinkedCopiesQuery, ViewQuery,
};
use super::services;
use super::view::LibraryView;

/// A lookup's answer, or 204 when there is nothing to find. Not a 404: a page
/// asks these about music the library may not hold, and intrusion tools such
/// as CrowdSec ban a client for a run of 404s.
fn found_or_empty<T: serde::Serialize>(found: Option<T>) -> Response {
    match found {
        Some(found) => Json(found).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}

fn server_plays_access(caller: &Principal, requested: bool) -> Result<Option<Admin>, ApiError> {
    requested
        .then(|| Admin::try_from(caller.clone()))
        .transpose()
        .map_err(ApiError::from)
}

/// One page of catalog albums: the first, the one after a cursor, or the
/// one at a position.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums",
    params(ListPageQuery, AlbumQuery, ServerPlaysQuery),
    responses(
        (status = 200, description = "Album page", body = AlbumPage),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn list_albums(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(paging): ValidQuery<ListPageQuery>,
    ValidQuery(query): ValidQuery<AlbumQuery>,
    ValidQuery(server_plays): ValidQuery<ServerPlaysQuery>,
) -> Result<Json<AlbumPage>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    let server_plays_admin = server_plays_access(
        &caller,
        server_plays.include_server_plays
            || query.sort == Some(super::models::AlbumListSort::ServerPlays),
    )?;
    services::list_albums(&deps, &view, &paging, &query, server_plays_admin.as_ref())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// The album list's letter index: where each first letter's rows start.
///
/// Takes the list's filters, sort and order. Sorted by title (`name`) or
/// album artist (`artist`), it answers each letter's first position and
/// count in the list's own order, the letter read from the folded text the
/// list sorts on; any other sort has no letters.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/letters",
    params(AlbumQuery),
    responses(
        (status = 200, description = "Letter index", body = LetterIndex),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn album_letters(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<AlbumQuery>,
) -> Result<Json<LetterIndex>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    services::album_letters(&deps, &view, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// How many albums each primary format has, for the format filter.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/formats",
    params(ViewQuery),
    responses(
        (status = 200, description = "Album counts per format", body = AlbumFormatCounts),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn album_format_counts(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<ViewQuery>,
) -> Result<Json<AlbumFormatCounts>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    services::album_format_counts(&deps, &view)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Library albums with no MusicBrainz match sharing an album's name.
///
/// Live albums with files whose folded title and album artist equal the
/// ones given and that have no MusicBrainz match, oldest first, three at
/// most. The album page shows them as copies a person may already hold;
/// nothing is linked by name.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/unlinked-copies",
    params(UnlinkedCopiesQuery),
    responses(
        (status = 200, description = "Unlinked copies", body = UnlinkedCopies),
        (status = 400, description = "Missing or blank title or artist"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn unlinked_copies(
    State(deps): State<LibraryDeps>,
    User(_caller): User,
    ValidQuery(query): ValidQuery<UnlinkedCopiesQuery>,
) -> Result<Json<UnlinkedCopies>, ApiError> {
    services::unlinked_copies(&deps, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// One catalog album.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/{id}",
    params(("id" = String, Path, description = "Local album id")),
    responses(
        (status = 200, description = "Album", body = AlbumDetailView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album id"),
    )
)]
pub async fn get_album(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
) -> Result<Json<AlbumDetailView>, ApiError> {
    services::get_album(&deps, &LibraryView::mine(&caller), &id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// One page of an album's streamable tracks.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/{id}/tracks",
    params(("id" = String, Path, description = "Local album id"), PageQuery),
    responses(
        (status = 200, description = "Track page", body = TrackPage),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album id"),
    )
)]
pub async fn list_album_tracks(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<PageQuery>,
) -> Result<Json<TrackPage>, ApiError> {
    services::album_tracks(&deps, &LibraryView::mine(&caller), &id, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Other local albums sharing the album's release group.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/{id}/copies",
    params(("id" = String, Path, description = "Local album id")),
    responses(
        (status = 200, description = "Sibling albums", body = AlbumPage),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album id"),
    )
)]
pub async fn list_album_copies(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
) -> Result<Json<AlbumPage>, ApiError> {
    services::album_copies(&deps, &LibraryView::mine(&caller), &id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// One playable track, as the track list answers it.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks/{id}",
    params(("id" = String, Path, description = "Local track id")),
    responses(
        (status = 200, description = "The track", body = TrackView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown track id"),
    )
)]
pub async fn get_track(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
) -> Result<Json<TrackView>, ApiError> {
    services::track(&deps, &LibraryView::mine(&caller), &id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// The playable copies of the recording a track is verified as, the track
/// itself first. An unverified track answers no recording and no copies.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks/{id}/copies",
    params(("id" = String, Path, description = "Local track id")),
    responses(
        (status = 200, description = "The recording's copies", body = TrackCopies),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown track id"),
    )
)]
pub async fn list_track_copies(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
) -> Result<Json<TrackCopies>, ApiError> {
    super::copies::track_copies(&deps, &LibraryView::mine(&caller), &id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// One page of catalog artists: the first, the one after a cursor, or the
/// one at a position.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/artists",
    params(ListPageQuery, ArtistQuery, PlayStatsQuery),
    responses(
        (status = 200, description = "Artist page", body = ArtistPage),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn list_artists(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(paging): ValidQuery<ListPageQuery>,
    ValidQuery(query): ValidQuery<ArtistQuery>,
    ValidQuery(stats): ValidQuery<PlayStatsQuery>,
) -> Result<Json<ArtistPage>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    let server_plays_admin = server_plays_access(
        &caller,
        stats.include_server_plays
            || query.sort == Some(super::models::ArtistListSort::ServerPlays),
    )?;
    services::list_artists(
        &deps,
        &view,
        &paging,
        &query,
        stats.include_play_stats,
        server_plays_admin.as_ref(),
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// The artist list's letter index: where each first letter's rows start.
///
/// Takes the list's filters, sort and order. Sorted by name, it answers
/// each letter's first position and count in the list's own order, the
/// letter read from the folded text the list sorts on; any other sort has
/// no letters.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/artists/letters",
    params(ArtistQuery),
    responses(
        (status = 200, description = "Letter index", body = LetterIndex),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn artist_letters(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<ArtistQuery>,
) -> Result<Json<LetterIndex>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    services::artist_letters(&deps, &view, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// One catalog artist. 204 when the library holds no artist by the id.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/artists/{id}",
    params(("id" = String, Path, description = "Local artist id or linked MusicBrainz artist id")),
    responses(
        (status = 200, description = "Artist", body = ArtistView),
        (status = 204, description = "No library artist has the id"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn get_artist(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    services::get_artist(&deps, &LibraryView::mine(&caller), &id)
        .await
        .map(found_or_empty)
        .map_err(ApiError::from)
}

/// One page of albums led by the artist.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/artists/{id}/albums",
    params(("id" = String, Path, description = "Local artist id or linked MusicBrainz artist id"), CursorQuery),
    responses(
        (status = 200, description = "Led albums", body = AlbumPage),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown artist id"),
    )
)]
pub async fn list_artist_albums(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<CursorQuery>,
) -> Result<Json<AlbumPage>, ApiError> {
    services::artist_albums(&deps, &LibraryView::mine(&caller), &id, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// One page of albums where the artist appears without leading.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/artists/{id}/appearances",
    params(("id" = String, Path, description = "Local artist id or linked MusicBrainz artist id"), CursorQuery),
    responses(
        (status = 200, description = "Appearance albums", body = AlbumPage),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown artist id"),
    )
)]
pub async fn list_artist_appearances(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<CursorQuery>,
) -> Result<Json<AlbumPage>, ApiError> {
    services::artist_appearances(&deps, &LibraryView::mine(&caller), &id, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Cached missing release groups for one catalog artist, read strictly from
/// local SQLite with zero MusicBrainz requests.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/artists/{id}/gap",
    params(
        ("id" = String, Path, description = "Local artist id, alias, or linked MusicBrainz artist id"),
        ArtistGapQuery
    ),
    responses(
        (status = 200, description = "Cached missing release groups", body = ArtistGapResponse),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown artist id"),
    )
)]
pub async fn artist_gap(
    State(deps): State<LibraryDeps>,
    _caller: User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<ArtistGapQuery>,
) -> Result<Json<ArtistGapResponse>, ApiError> {
    services::artist_gap(&deps, &id, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// One page of streamable tracks: the first, the one after a cursor, or
/// the one at a position.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks",
    params(ListPageQuery, TrackQuery, PlayStatsQuery),
    responses(
        (status = 200, description = "Track page", body = TrackListPage),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn list_tracks(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(paging): ValidQuery<ListPageQuery>,
    ValidQuery(query): ValidQuery<TrackQuery>,
    ValidQuery(stats): ValidQuery<PlayStatsQuery>,
) -> Result<Json<TrackListPage>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    let server_plays_admin = server_plays_access(
        &caller,
        stats.include_server_plays || query.sort == Some(super::models::TrackListSort::ServerPlays),
    )?;
    services::list_tracks(
        &deps,
        &view,
        &paging,
        &query,
        stats.include_play_stats,
        server_plays_admin.as_ref(),
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// The track list's letter index: where each first letter's rows start.
///
/// Takes the list's filters, sort and order. Sorted by title, artist or
/// album, it answers each letter's first position and count in the list's
/// own order, the letter read from the folded text the list sorts on; any
/// other sort has no letters.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks/letters",
    params(TrackQuery),
    responses(
        (status = 200, description = "Letter index", body = LetterIndex),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn track_letters(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<TrackQuery>,
) -> Result<Json<LetterIndex>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    services::track_letters(&deps, &view, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Stored lyrics for one track. 204 when it has none.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks/{id}/lyrics",
    params(("id" = String, Path, description = "Local track id")),
    responses(
        (status = 200, description = "Lyrics", body = LyricsView),
        (status = 204, description = "The track has no lyrics"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown track id"),
    )
)]
pub async fn get_lyrics(
    State(deps): State<LibraryDeps>,
    _caller: User,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    services::lyrics(&deps, &id)
        .await
        .map(found_or_empty)
        .map_err(ApiError::from)
}

/// The caller's library totals and favorite counts, with the server's
/// review and identification counts.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/stats",
    responses(
        (status = 200, description = "Library totals", body = StatsView),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn get_stats(
    State(deps): State<LibraryDeps>,
    User(caller): User,
) -> Result<Json<StatsView>, ApiError> {
    services::stats(&deps, &LibraryView::mine(&caller))
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// The caller's newest albums first, capped: by import for a whole library,
/// by when each joined it for a library of their own.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/recently-added",
    params(RecentQuery),
    responses(
        (status = 200, description = "Recent albums", body = AlbumPage),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_recently_added(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<RecentQuery>,
) -> Result<Json<AlbumPage>, ApiError> {
    services::recently_added(&deps, &LibraryView::mine(&caller), &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Genres present in the library, most tracks first.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/genres",
    params(ViewQuery),
    responses(
        (status = 200, description = "Local library genres", body = GenresResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn list_genres(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<ViewQuery>,
) -> Result<Json<GenresResponse>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    services::genres(&deps, &view)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Decade shelves, oldest first.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/decades",
    params(ViewQuery),
    responses(
        (status = 200, description = "Decades", body = DecadesResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub async fn list_decades(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<ViewQuery>,
) -> Result<Json<DecadesResponse>, ApiError> {
    let view = LibraryView::of(&caller, query.view.unwrap_or_default())?;
    services::decades(&deps, &view)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// One page of an album's streamable tracks by release-group mbid or
/// local album id. 204 when the library holds no such album.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/match/{mbid}",
    params(
        ("mbid" = String, Path, description = "Release-group mbid or local album id"),
        PageQuery
    ),
    responses(
        (status = 200, description = "Track page", body = TrackPage),
        (status = 204, description = "No library album has the mbid or id"),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn match_album(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(mbid): Path<String>,
    ValidQuery(query): ValidQuery<PageQuery>,
) -> Result<Response, ApiError> {
    services::album_match(&deps, &LibraryView::mine(&caller), &mbid, &query)
        .await
        .map(found_or_empty)
        .map_err(ApiError::from)
}

/// Reason-tagged track suggestions.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/suggestions",
    params(SuggestionsQuery),
    responses(
        (status = 200, description = "Suggestions", body = SuggestionsResponse),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_suggestions(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<SuggestionsQuery>,
) -> Result<Json<SuggestionsResponse>, ApiError> {
    services::suggestions(&deps, &LibraryView::mine(&caller), &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Which MusicBrainz album ids the library holds or has requested.
#[utoipa::path(
    post,
    tag = "library",
    path = "/api/v3/library/membership",
    request_body = LibraryMembershipRequest,
    responses(
        (status = 200, description = "Owned and requested ids", body = LibraryMembershipResponse),
        (status = 400, description = "Bad body or more than 500 ids"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn membership(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<LibraryMembershipRequest>,
) -> Result<Json<LibraryMembershipResponse>, ApiError> {
    services::membership(&deps, &LibraryView::mine(&caller), &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// What the library holds for one album, by local id or MusicBrainz id,
/// with each track's quality tier against the upgrade cutoff.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/{id}/status",
    params(("id" = String, Path, description = "Local album id, or a release-group or release mbid")),
    responses(
        (status = 200, description = "Album status", body = LibraryAlbumStatus),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn album_status(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    Path(id): Path<String>,
) -> Result<Json<LibraryAlbumStatus>, ApiError> {
    services::album_status(&deps, &LibraryView::mine(&caller), &id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Resolve track positions to playable local files.
#[utoipa::path(
    post,
    tag = "library",
    path = "/api/v3/library/resolve-tracks",
    request_body = ResolveTracksRequest,
    responses(
        (status = 200, description = "Resolved positions", body = ResolveTracksResponse),
        (status = 400, description = "Bad body"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn resolve_tracks(
    State(deps): State<LibraryDeps>,
    _caller: User,
    ValidJson(body): ValidJson<ResolveTracksRequest>,
) -> Result<Json<ResolveTracksResponse>, ApiError> {
    services::resolve_tracks(&deps, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}
