//! Thin Axum handlers for the artist and album pages. Each extracts,
//! validates its parameters, calls the catalog, and renders; status
//! mapping lives in `From<CatalogError> for ApiError`.

use axum::{
    Json,
    extract::{Path, State},
};

use droppedneedle_auth::User;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_providers::RequestPriority;

use super::CatalogDeps;
use super::error::CatalogError;
use super::models::{
    AlbumAboutResponse, AlbumArtistQuery, AlbumBasicInfo, AlbumEditionsResponse,
    AlbumTrackPopularityRequest, AlbumTrackPopularityResponse, AlbumTracksInfo, ArtistExtendedInfo,
    ArtistInfo, ArtistPurchaseOptionsResponse, ArtistPurchaseQuery, ArtistReleases, DiscoveryQuery,
    MoreByArtistResponse, OwnedReleases, PluginDetails, PurchaseOptionsResponse, ReleasesQuery,
    ResolveMbidQuery, ResolvedAlbumTarget, SimilarAlbumsResponse, SimilarArtistsResponse,
    TopAlbumsResponse, TopSongsResponse,
};
use crate::local::view::LibraryView;

type Answer<T> = Result<Json<T>, ApiError>;

fn answer<T>(result: Result<T, CatalogError>) -> Answer<T> {
    result.map(Json).map_err(ApiError::from)
}

/// A count within `1..=max`, defaulting when absent.
fn count(value: Option<u32>, default: u32, max: u32) -> Result<u32, ApiError> {
    let value = value.unwrap_or(default);
    if value == 0 || value > max {
        return Err(ApiError::invalid_input(format!(
            "count must be between 1 and {max}"
        )));
    }
    Ok(value)
}

/// The artist header.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/artists/{artist_mbid}",
    params(("artist_mbid" = String, Path, description = "Artist MBID")),
    responses(
        (status = 200, description = "Artist header", body = ArtistInfo),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown artist"),
        (status = 503, description = "MusicBrainz down and the artist is not in the library"),
    )
)]
pub async fn artist(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(mbid): Path<String>,
) -> Answer<ArtistInfo> {
    answer(deps.catalog.artist(&LibraryView::mine(&user), &mbid).await)
}

/// Biography, portrait and artist images.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/artists/{artist_mbid}/extended",
    params(("artist_mbid" = String, Path, description = "Artist MBID")),
    responses(
        (status = 200, description = "Biography and images; fields absent when unknown", body = ArtistExtendedInfo),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn artist_extended(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path(mbid): Path<String>,
) -> Answer<ArtistExtendedInfo> {
    answer(deps.catalog.artist_extended(&mbid).await)
}

/// One page of the discography.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/artists/{artist_mbid}/releases",
    params(("artist_mbid" = String, Path, description = "Artist MBID"), ReleasesQuery),
    responses(
        (status = 200, description = "Discography page", body = ArtistReleases),
        (status = 400, description = "Not a MusicBrainz id or bad paging"),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "MusicBrainz down and the library has no albums by the artist"),
    )
)]
pub async fn artist_releases(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(mbid): Path<String>,
    ValidQuery(query): ValidQuery<ReleasesQuery>,
) -> Answer<ArtistReleases> {
    let limit = count(query.limit, 50, 200)?;
    answer(
        deps.catalog
            .artist_releases(
                &LibraryView::mine(&user),
                &mbid,
                query.offset.unwrap_or(0),
                limit,
            )
            .await,
    )
}

/// The release groups of the artist's discography that the library holds,
/// whatever their type.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/artists/{artist_mbid}/owned-releases",
    params(("artist_mbid" = String, Path, description = "Artist MBID")),
    responses(
        (status = 200, description = "Held release groups", body = OwnedReleases),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn owned_releases(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(mbid): Path<String>,
) -> Answer<OwnedReleases> {
    answer(
        deps.catalog
            .owned_releases(&LibraryView::mine(&user), &mbid)
            .await,
    )
}

/// Similar artists.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/artists/{artist_mbid}/similar",
    params(("artist_mbid" = String, Path, description = "Artist MBID"), DiscoveryQuery),
    responses(
        (status = 200, description = "Similar artists", body = SimilarArtistsResponse),
        (status = 400, description = "Not a MusicBrainz id or bad count"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn similar_artists(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(mbid): Path<String>,
    ValidQuery(query): ValidQuery<DiscoveryQuery>,
) -> Answer<SimilarArtistsResponse> {
    let count = count(query.count, 15, 50)?;
    answer(
        deps.catalog
            .similar_artists(
                &LibraryView::mine(&user),
                &mbid,
                count,
                query.source,
                RequestPriority::UserInitiated,
            )
            .await,
    )
}

/// The artist's most played songs.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/artists/{artist_mbid}/top-songs",
    params(("artist_mbid" = String, Path, description = "Artist MBID"), DiscoveryQuery),
    responses(
        (status = 200, description = "Top songs", body = TopSongsResponse),
        (status = 400, description = "Not a MusicBrainz id or bad count"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn top_songs(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(mbid): Path<String>,
    ValidQuery(query): ValidQuery<DiscoveryQuery>,
) -> Answer<TopSongsResponse> {
    let count = count(query.count, 10, 50)?;
    answer(
        deps.catalog
            .artist_page_top_songs(&LibraryView::mine(&user), &mbid, count, query.source)
            .await,
    )
}

/// The artist's most played albums.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/artists/{artist_mbid}/top-albums",
    params(("artist_mbid" = String, Path, description = "Artist MBID"), DiscoveryQuery),
    responses(
        (status = 200, description = "Top albums", body = TopAlbumsResponse),
        (status = 400, description = "Not a MusicBrainz id or bad count"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn top_albums(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(mbid): Path<String>,
    ValidQuery(query): ValidQuery<DiscoveryQuery>,
) -> Answer<TopAlbumsResponse> {
    let count = count(query.count, 10, 50)?;
    answer(
        deps.catalog
            .top_albums(
                &LibraryView::mine(&user),
                &mbid,
                count,
                query.source,
                RequestPriority::UserInitiated,
            )
            .await,
    )
}

/// The artist's own store pages.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/artists/{artist_mbid}/purchase-options",
    params(("artist_mbid" = String, Path, description = "Artist MBID"), ArtistPurchaseQuery),
    responses(
        (status = 200, description = "Store pages plus a Bandcamp search", body = ArtistPurchaseOptionsResponse),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn artist_purchase_options(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path(mbid): Path<String>,
    ValidQuery(query): ValidQuery<ArtistPurchaseQuery>,
) -> Answer<ArtistPurchaseOptionsResponse> {
    answer(
        deps.catalog
            .artist_purchase_options(&mbid, &query.name)
            .await,
    )
}

/// The album header.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/basic",
    params(("album_id" = String, Path, description = "Release-group MBID, or a library album id identified as one")),
    responses(
        (status = 200, description = "Album header", body = AlbumBasicInfo),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
        (status = 503, description = "MusicBrainz down and the album is not in the library"),
    )
)]
pub async fn album_basic(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(id): Path<String>,
) -> Answer<AlbumBasicInfo> {
    answer(
        deps.catalog
            .album_basic(&LibraryView::mine(&user), &id)
            .await,
    )
}

/// Resolve a MusicBrainz release or release-group URL, or a bare UUID, for
/// manual album matching. Any signed-in user may resolve; edition counts and
/// formats are skipped to save calls.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/resolve-mbid",
    params(ResolveMbidQuery),
    responses(
        (status = 200, description = "Resolved album target", body = ResolvedAlbumTarget),
        (status = 400, description = "Not a MusicBrainz release/release-group URL or UUID"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown MusicBrainz release or release group"),
        (status = 503, description = "MusicBrainz unavailable"),
    )
)]
pub async fn album_resolve_mbid(
    State(deps): State<CatalogDeps>,
    User(user): User,
    ValidQuery(query): ValidQuery<ResolveMbidQuery>,
) -> Answer<ResolvedAlbumTarget> {
    answer(
        deps.catalog
            .resolve_mbid_target(&LibraryView::mine(&user), &query.input, false)
            .await,
    )
}

/// The tracklist of the edition the page shows.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/tracks",
    params(("album_id" = String, Path, description = "Release-group MBID, or a library album id identified as one")),
    responses(
        (status = 200, description = "Tracklist", body = AlbumTracksInfo),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
        (status = 503, description = "MusicBrainz down and the album is not in the library"),
    )
)]
pub async fn album_tracks(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path(id): Path<String>,
) -> Answer<AlbumTracksInfo> {
    answer(deps.catalog.album_tracks(&id).await)
}

/// ListenBrainz counts for the recordings on the displayed tracklist.
#[utoipa::path(
    post,
    tag = "catalog",
    path = "/api/v3/albums/track-popularity",
    request_body = AlbumTrackPopularityRequest,
    responses(
        (status = 200, description = "Counts for the recordings on this tracklist", body = AlbumTrackPopularityResponse),
        (status = 400, description = "Invalid recording MBID or too many recordings"),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "ListenBrainz unavailable"),
    )
)]
pub async fn album_track_popularity(
    State(deps): State<CatalogDeps>,
    _user: User,
    ValidJson(body): ValidJson<AlbumTrackPopularityRequest>,
) -> Answer<AlbumTrackPopularityResponse> {
    answer(
        deps.catalog
            .popular_album_recordings(&body.recording_mbids)
            .await,
    )
}

/// Every edition of the album.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/editions",
    params(("album_id" = String, Path, description = "Release-group MBID, or a library album id identified as one")),
    responses(
        (status = 200, description = "Editions", body = AlbumEditionsResponse),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
        (status = 503, description = "MusicBrainz down"),
    )
)]
pub async fn album_editions(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path(id): Path<String>,
) -> Answer<AlbumEditionsResponse> {
    answer(deps.catalog.album_editions(&id).await)
}

/// The tracklist of one edition, any release, for comparing editions side
/// by side before choosing one.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/editions/{release_mbid}/tracks",
    params(
        ("album_id" = String, Path, description = "Release-group MBID, or a library album id"),
        ("release_mbid" = String, Path, description = "Release MBID"),
    ),
    responses(
        (status = 200, description = "Tracklist", body = AlbumTracksInfo),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown release"),
        (status = 503, description = "MusicBrainz down"),
    )
)]
pub async fn edition_tracks(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path((_album, release)): Path<(String, String)>,
) -> Answer<AlbumTracksInfo> {
    answer(deps.catalog.edition_tracks(&release).await)
}

/// Drop the album's cached upstream answers and rebuild the header.
#[utoipa::path(
    post,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/refresh",
    params(("album_id" = String, Path, description = "Release-group MBID, or a library album id identified as one")),
    responses(
        (status = 200, description = "Fresh album header", body = AlbumBasicInfo),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
        (status = 503, description = "MusicBrainz down and the album is not in the library"),
    )
)]
pub async fn album_refresh(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(id): Path<String>,
) -> Answer<AlbumBasicInfo> {
    answer(
        deps.catalog
            .album_refresh(&LibraryView::mine(&user), &id)
            .await,
    )
}

/// Albums by similar artists.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/similar",
    params(("album_id" = String, Path, description = "Release-group MBID"), AlbumArtistQuery),
    responses(
        (status = 200, description = "Similar albums", body = SimilarAlbumsResponse),
        (status = 400, description = "Not a MusicBrainz id or bad count"),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "ListenBrainz is down (PROVIDER_UNAVAILABLE, with retry_after when known)"),
    )
)]
pub async fn similar_albums(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<AlbumArtistQuery>,
) -> Answer<SimilarAlbumsResponse> {
    let count = count(query.count, 10, 30)?;
    answer(
        deps.catalog
            .similar_albums(&LibraryView::mine(&user), &id, &query.artist_id, count)
            .await,
    )
}

/// The artist's other albums.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/more-by-artist",
    params(("album_id" = String, Path, description = "Release-group MBID"), AlbumArtistQuery),
    responses(
        (status = 200, description = "Other albums by the artist", body = MoreByArtistResponse),
        (status = 400, description = "Not a MusicBrainz id or bad count"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn more_by_artist(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<AlbumArtistQuery>,
) -> Answer<MoreByArtistResponse> {
    let count = count(query.count, 10, 30)?;
    answer(
        deps.catalog
            .more_by_artist(&LibraryView::mine(&user), &id, &query.artist_id, count)
            .await,
    )
}

/// Wikipedia summary and merged MusicBrainz/ListenBrainz tags for the album.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/about",
    params(("album_id" = String, Path, description = "Release-group MBID, or a library album id identified as one")),
    responses(
        (status = 200, description = "Album summary and tags; fields absent when unknown", body = AlbumAboutResponse),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn album_about(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path(id): Path<String>,
) -> Answer<AlbumAboutResponse> {
    answer(deps.catalog.album_about(&id).await)
}

/// What metadata plugins add about the album: notes, tags, links and an
/// image. Empty when no plugin knows the album.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/plugin-details",
    params(("album_id" = String, Path, description = "Release-group MBID, or a library album id identified as one")),
    responses(
        (status = 200, description = "Plugin details; empty when no plugin answers", body = PluginDetails),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "MusicBrainz down"),
    )
)]
pub async fn album_plugin_details(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path(id): Path<String>,
) -> Answer<PluginDetails> {
    answer(deps.catalog.album_plugin_details(&id).await)
}

/// Where to buy the album.
#[utoipa::path(
    get,
    tag = "catalog",
    path = "/api/v3/albums/{album_id}/purchase-options",
    params(("album_id" = String, Path, description = "Release-group MBID, or a library album id identified as one")),
    responses(
        (status = 200, description = "Store links plus a Bandcamp search", body = PurchaseOptionsResponse),
        (status = 400, description = "Not a MusicBrainz id"),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "MusicBrainz down"),
    )
)]
pub async fn album_purchase_options(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path(id): Path<String>,
) -> Answer<PurchaseOptionsResponse> {
    answer(deps.catalog.album_purchase_options(&id).await)
}
