//! Home shelves, integration status, genre detail, and chart Axum handlers.

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::User;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidQuery;
use serde::Deserialize;

use crate::local::view::LibraryView;

use super::super::{
    models::{
        AlbumRef, ArtistRef, ChartPage, GenreDetailResponse, HomeResponse, IntegrationStatus,
        ListenSource, StatsRange,
    },
    services::{self, DiscoverDeps},
};

// ---------------------------------------------------------------------------
// Query shapes
// ---------------------------------------------------------------------------

/// Chart page params shared by the three range routes.
#[derive(Debug, Deserialize)]
pub struct ChartQuery {
    /// Range (`this_week` default).
    pub range: Option<StatsRange>,
    /// Page size.
    pub limit: Option<i64>,
    /// Page offset.
    pub offset: Option<i64>,
    /// Provider preference (`listenbrainz` default).
    pub source: Option<ListenSource>,
}

/// Genre detail params.
#[derive(Debug, Deserialize)]
pub struct GenreQuery {
    /// Rows per lane.
    pub limit: Option<i64>,
    /// Artist lane offset.
    pub artist_offset: Option<i64>,
    /// Album lane offset.
    pub album_offset: Option<i64>,
}

// ---------------------------------------------------------------------------
// Home
// ---------------------------------------------------------------------------

/// Cached home shelves for the caller.
#[utoipa::path(
    get,
    tag = "discover",
    path = "/api/v3/home",
    responses(
        (status = 200, description = "Home shelves", body = HomeResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn get_home(
    State(deps): State<DiscoverDeps>,
    User(user): User,
) -> Result<Json<HomeResponse>, ApiError> {
    services::home(&deps, &LibraryView::mine(&user), user.is_curator())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Integration availability behind the shelves.
#[utoipa::path(
    get,
    tag = "discover",
    path = "/api/v3/home/integration-status",
    responses(
        (status = 200, description = "Integration availability", body = IntegrationStatus),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn integration_status(
    State(deps): State<DiscoverDeps>,
    User(user): User,
) -> Result<Json<IntegrationStatus>, ApiError> {
    services::integration_status(&deps, user.is_curator())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Genre detail with owned and popular rows.
#[utoipa::path(
    get,
    tag = "discover",
    path = "/api/v3/home/genre/{genre_name}",
    params(
        ("genre_name" = String, Path, description = "Genre name"),
        ("limit" = Option<i64>, Query, description = "Rows per lane"),
        ("artist_offset" = Option<i64>, Query, description = "Artist lane offset"),
        ("album_offset" = Option<i64>, Query, description = "Album lane offset"),
    ),
    responses(
        (status = 200, description = "Genre detail", body = GenreDetailResponse),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "A source is down (PROVIDER_UNAVAILABLE names an outside one, with retry_after when known)"),
    )
)]
pub async fn genre_detail(
    State(deps): State<DiscoverDeps>,
    User(user): User,
    Path(genre_name): Path<String>,
    ValidQuery(query): ValidQuery<GenreQuery>,
) -> Result<Json<GenreDetailResponse>, ApiError> {
    services::genre_detail(
        &deps,
        &LibraryView::mine(&user),
        &genre_name,
        query.limit,
        query.artist_offset,
        query.album_offset,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// One trending-artists page. Range rides the `range` query param.
#[utoipa::path(
    get,
    tag = "discover",
    path = "/api/v3/home/trending/artists",
    params(
        ("range" = Option<StatsRange>, Query, description = "Range, this_week default"),
        ("limit" = Option<i64>, Query, description = "Page size"),
        ("offset" = Option<i64>, Query, description = "Page offset"),
        ("source" = Option<ListenSource>, Query, description = "Provider, listenbrainz default"),
    ),
    responses(
        (status = 200, description = "Trending artists page", body = ChartPage<ArtistRef>),
        (status = 400, description = "Bad range or source"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "Not configured (PROVIDER_NOT_CONFIGURED)"),
        (status = 503, description = "A source is down (PROVIDER_UNAVAILABLE names an outside one, with retry_after when known)"),
    )
)]
pub async fn trending_artists(
    State(deps): State<DiscoverDeps>,
    User(user): User,
    ValidQuery(query): ValidQuery<ChartQuery>,
) -> Result<Json<ChartPage<ArtistRef>>, ApiError> {
    services::trending_artists(
        &deps,
        &LibraryView::mine(&user),
        query.range,
        query.limit,
        query.offset,
        query.source,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// One popular-albums page, with the range param.
#[utoipa::path(
    get,
    tag = "discover",
    path = "/api/v3/home/popular/albums",
    params(
        ("range" = Option<StatsRange>, Query, description = "Range, this_week default"),
        ("limit" = Option<i64>, Query, description = "Page size"),
        ("offset" = Option<i64>, Query, description = "Page offset"),
        ("source" = Option<ListenSource>, Query, description = "Provider, listenbrainz default"),
    ),
    responses(
        (status = 200, description = "Popular albums page", body = ChartPage<AlbumRef>),
        (status = 400, description = "Bad range or source"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "Not configured (PROVIDER_NOT_CONFIGURED)"),
        (status = 503, description = "A source is down (PROVIDER_UNAVAILABLE names an outside one, with retry_after when known)"),
    )
)]
pub async fn popular_albums(
    State(deps): State<DiscoverDeps>,
    User(user): User,
    ValidQuery(query): ValidQuery<ChartQuery>,
) -> Result<Json<ChartPage<AlbumRef>>, ApiError> {
    services::popular_albums(
        &deps,
        &LibraryView::mine(&user),
        query.range,
        query.limit,
        query.offset,
        query.source,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// One your-top-albums page for the caller.
#[utoipa::path(
    get,
    tag = "discover",
    path = "/api/v3/home/your-top/albums",
    params(
        ("range" = Option<StatsRange>, Query, description = "Range, this_week default"),
        ("limit" = Option<i64>, Query, description = "Page size"),
        ("offset" = Option<i64>, Query, description = "Page offset"),
        ("source" = Option<ListenSource>, Query, description = "Provider, listenbrainz default"),
    ),
    responses(
        (status = 200, description = "Your-top albums page", body = ChartPage<AlbumRef>),
        (status = 400, description = "Bad range or source"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "Not configured (PROVIDER_NOT_CONFIGURED)"),
        (status = 503, description = "A source is down (PROVIDER_UNAVAILABLE names an outside one, with retry_after when known)"),
    )
)]
pub async fn your_top_albums(
    State(deps): State<DiscoverDeps>,
    User(user): User,
    ValidQuery(query): ValidQuery<ChartQuery>,
) -> Result<Json<ChartPage<AlbumRef>>, ApiError> {
    services::your_top_albums(
        &deps,
        &LibraryView::mine(&user),
        query.range,
        query.limit,
        query.offset,
        query.source,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}
