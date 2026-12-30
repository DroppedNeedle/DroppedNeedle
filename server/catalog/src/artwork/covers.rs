//! Cover art routes: release-group, release and artist images by MBID, and
//! an album's own art by local id.
//!
//! Size validation against a fixed list of sizes, with `original` aliases,
//! ETag + `If-None-Match` handling
//! (strong, weak, and `*`), and the 202 warming answer while art resolves in
//! the background. An item with no art answers 204, and the web UI draws its
//! own fallback. That is an ordinary answer and not a 404: a page of albums
//! without art would otherwise look like a scan to a tool that reads the
//! proxy's log, such as CrowdSec, and get the person's address banned.
//! Library views carry `art_missing` when the server already knows a route
//! here has no art, so the web UI does not ask. The debug route is absent
//! here on purpose (it lives in `covers_debug`).
//!
//! Caching follows Navidrome: the ETag is the content hash the art already
//! carries (no hashing per request), `immutable` is sent only when the
//! request names the art's current version (`?v=`), and misses are never
//! cached, so art that turns up later shows at once.
//! Art keyed by a MusicBrainz id is kept for a day (`PRIVATE_DAY_CACHE`),
//! unless it is the library's own art, which a person can replace at any
//! time: that keeps the five-minute window below, then revalidates.
//! Album art requested without a version gets the five-minute window, then
//! revalidates.
//!
//! Bytes come from the [`CoverArt`] port; production runs
//! [`ArtworkService`](super::ArtworkService).

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::cache::ImageCredit;
use crate::local::stores::StoreError;

/// Sizes the release cover routes accept.
const ALLOWED_SIZES: &[&str] = &["250", "375", "500", "1200"];
/// Aliases meaning "full size".
const SIZE_ALIAS_ORIGINAL: &[&str] = &["", "original", "full", "max", "largest"];
/// Default release cover size.
const DEFAULT_SIZE: &str = "500";

/// Misses and warming answers are never stored, so a cover that turns up
/// later shows on the next view.
const NO_STORE: &str = "no-store";
/// Remote art keyed by a MusicBrainz id. A warm grid draws from the browser cache
/// with no revalidation trips. `private` because the routes need a session;
/// a changed cover shows within a day.
const PRIVATE_DAY_CACHE: &str = "private, max-age=86400, stale-while-revalidate=604800";
/// The request named an older version: revalidate every time.
const REVALIDATE_CACHE: &str = "private, no-cache";
/// An album's own art at its current version, per user.
const PRIVATE_IMMUTABLE_CACHE: &str = "private, max-age=31536000, immutable";
/// An album's own art requested without a version, and library art
/// answered under a MusicBrainz id.
const PRIVATE_SHORT_CACHE: &str = "private, max-age=300";

/// Cover bytes with their identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverBytes {
    /// Image bytes served to the client.
    pub bytes: Vec<u8>,
    /// MIME type of the bytes.
    pub content_type: String,
    /// Where the art came from, echoed in `X-Cover-Source`.
    pub source: String,
    /// Whether the art is the library's own or fetched from outside.
    pub origin: CoverOrigin,
    /// Hex SHA-256 of the bytes: the ETag and cache identity.
    pub hash: String,
    /// Local art version, when the art is the album's own.
    pub version: Option<i64>,
}

/// Where cover bytes came from, which decides how long a browser keeps
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverOrigin {
    /// A file in the library (a folder image, an embedded picture, or a
    /// mosaic drawn from them), which can change under the same id.
    Local,
    /// Fetched from an outside source.
    Remote,
}

/// Outcome of a cover lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverLookup {
    /// Art found.
    Found(CoverBytes),
    /// A fetch is still running; ask again shortly.
    Warming,
    /// No art anywhere.
    Missing,
}

/// Which album to refresh from Cover Art Archive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshCoverTarget {
    /// Local library album id, when owned.
    pub local_album_id: Option<String>,
    /// Explicit MusicBrainz release id.
    pub release_mbid: Option<String>,
    /// Explicit MusicBrainz release-group id.
    pub release_group_mbid: Option<String>,
}

/// Outcome of refreshing one album's cover from Cover Art Archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoverRefreshOutcome {
    /// Fresh archive art was fetched and stored.
    Found,
    /// Cover Art Archive answered that no front cover exists yet.
    Missing,
    /// Cover Art Archive did not answer in time or returned an outage.
    Unavailable,
    /// The album is not linked to MusicBrainz; nothing was fetched.
    Unlinked,
}

/// Result of `POST /api/v3/covers/refresh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RefreshCoverResult {
    /// What the refresh found.
    pub outcome: CoverRefreshOutcome,
    /// Whether the album currently has servable local art (folder or embedded).
    pub has_local_art: bool,
    /// Whether the server currently prefers local cover art over archive art.
    pub prefer_local_cover_art: bool,
    /// Hex SHA-256 of the fetched cover bytes, when `outcome` is `found`.
    #[schema(required = true)]
    pub cover_hash: Option<String>,
}

/// Errors returned by [`CoverArt::refresh_album_cover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshCoverError {
    /// The requested `local_album_id` does not exist or has been retired.
    NotFound,
    /// The request had no valid target or carried a malformed MBID.
    InvalidInput(String),
    /// The local database could not be read.
    Store(StoreError),
}

/// Cover art port.
pub trait CoverArt: Send + Sync + 'static {
    /// Release-group cover by MBID.
    fn release_group_cover<'a>(
        &'a self,
        release_group_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, CoverLookup>;
    /// Release cover by MBID.
    fn release_cover<'a>(
        &'a self,
        release_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, CoverLookup>;
    /// Artist image by MBID.
    fn artist_image<'a>(
        &'a self,
        artist_id: &'a str,
        size_px: Option<u32>,
    ) -> BoxFuture<'a, CoverLookup>;
    /// The credit stored with the artist's image, while the image is held.
    fn artist_image_credit<'a>(&'a self, artist_id: &'a str) -> BoxFuture<'a, Option<ImageCredit>>;
    /// Art for a local album by any source, waiting for a network fetch to
    /// finish (compat clients cannot poll a 202). An error when the album
    /// could not be read, so a passing failure is not answered as "no art".
    fn album_cover<'a>(
        &'a self,
        album_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<CoverBytes>, StoreError>>;
    /// The preferred cover of a local album, with the web cover warming deadline.
    fn preferred_album_cover<'a>(
        &'a self,
        album_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, Result<CoverLookup, StoreError>>;
    /// The album's own art (folder or embedded) at `size` (`None` is full
    /// size), with its version.
    fn local_album_art<'a>(
        &'a self,
        album_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, Option<CoverBytes>>;
    /// A library artist's picture at `size`: a mosaic of their own albums'
    /// art (see
    /// [`LocalArtwork::by_artist`](super::local::LocalArtwork::by_artist)),
    /// or the one cover when only one has art.
    fn local_artist_art<'a>(
        &'a self,
        artist_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, Option<CoverBytes>>;
    /// Evict cached Cover Art Archive entries for one album and fetch fresh
    /// front art at user priority.
    fn refresh_album_cover<'a>(
        &'a self,
        target: RefreshCoverTarget,
    ) -> BoxFuture<'a, Result<RefreshCoverResult, RefreshCoverError>>;
}

/// Handler state: the art port behind an `Arc` so handlers stay non-generic
/// for utoipa.
#[derive(Clone)]
pub struct CoversState {
    /// Art source.
    pub covers: std::sync::Arc<dyn CoverArt>,
}

impl CoversState {
    /// Wire the state from any port implementation.
    pub fn new(covers: std::sync::Arc<dyn CoverArt>) -> Self {
        Self { covers }
    }
}

/// Cover routes: cover reads for any signed-in user, and per-album
/// archive refresh for admins.
pub fn routes() -> Routes<CoversState> {
    Routes::new()
        .user(routes!(cover_from_release_group))
        .user(routes!(cover_from_release))
        .user(routes!(artist_cover))
        .user(routes!(artist_cover_credit))
        .user(routes!(album_artwork))
        .user(routes!(preferred_album_cover))
        .user(routes!(library_artist_artwork))
        .admin(routes!(refresh_album_cover))
}

/// Who made an artist's picture and under which licence. Plain text.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PhotoCredit {
    /// The author, when the source names one.
    pub author: Option<String>,
    /// The licence's short name, such as `CC BY-SA 4.0`.
    pub licence: Option<String>,
    /// The licence's page, http or https.
    pub licence_url: Option<String>,
    /// The picture's page at its source, http or https.
    pub file_url: String,
}

/// The credit an artist's picture asks for.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ArtistImageCredit {
    /// `null` when the picture asks for none, or no picture is held.
    #[schema(required = true)]
    pub credit: Option<PhotoCredit>,
}

/// `size` query for the release cover routes.
#[derive(Debug, Deserialize)]
pub struct SizeQuery {
    /// Preferred size: 250, 375, 500, 1200, or `original` for full size.
    #[serde(default = "default_size_param")]
    pub size: String,
}

fn default_size_param() -> String {
    DEFAULT_SIZE.to_owned()
}

/// `size` query for the artist route: a pixel width, or absent.
#[derive(Debug, Deserialize)]
pub struct ArtistSizeQuery {
    /// Preferred width in pixels.
    pub size: Option<u32>,
}

/// Query for the album artwork route.
#[derive(Debug, Deserialize)]
pub struct AlbumArtQuery {
    /// Art version the caller holds (`cover_version`).
    pub v: Option<i64>,
    /// 250, 375, 500, 1200, or absent / `original` for full size.
    #[serde(default)]
    pub size: String,
}

/// Query for the library artist artwork route.
#[derive(Debug, Deserialize)]
pub struct ArtistArtQuery {
    /// 250, 375, 500, 1200, or absent / `original` for full size.
    #[serde(default)]
    pub size: String,
}

/// Request body for `POST /api/v3/covers/refresh`.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RefreshCoverRequest {
    /// Local library album id.
    pub local_album_id: Option<String>,
    /// MusicBrainz release id.
    pub release_mbid: Option<String>,
    /// MusicBrainz release-group id.
    pub release_group_mbid: Option<String>,
}

/// Validate a release-cover `size` value. `Ok(None)` means full size;
/// `Err` carries the user-facing message. Quirk (v2): the wording is v2's.
fn normalize_size(size: &str) -> Result<Option<String>, String> {
    let normalized = size.trim().to_ascii_lowercase();
    if SIZE_ALIAS_ORIGINAL.contains(&normalized.as_str()) {
        return Ok(None);
    }
    if ALLOWED_SIZES.contains(&normalized.as_str()) {
        return Ok(Some(normalized));
    }
    Err(format!(
        "Unsupported size '{size}'. Choose one of 250, 375, 500, 1200 or original."
    ))
}

/// `If-None-Match` matching: `*` matches anything, and both the strong tag
/// and its `W/` weak form match.
fn etag_matches(if_none_match: Option<&str>, etag: &str) -> bool {
    let Some(header_value) = if_none_match else {
        return false;
    };
    let candidates: Vec<&str> = header_value.split(',').map(str::trim).collect();
    if candidates.contains(&"*") || candidates.contains(&etag) {
        return true;
    }
    let weak = format!("W/{etag}");
    candidates.contains(&weak.as_str())
}

/// Warming answer: 202 with an empty body so `<img>` fires `onerror`, which
/// the frontend treats as "still warming" (keep the fallback, poll) rather
/// than a settled miss. `no-store` so each poll re-requests.
fn warming_response() -> Response {
    (
        StatusCode::ACCEPTED,
        [
            (header::CACHE_CONTROL, NO_STORE),
            (header::HeaderName::from_static("x-cover-source"), "warming"),
        ],
        Vec::<u8>::new(),
    )
        .into_response()
}

/// No art: a 204, which has no body, so the browser draws nothing and the
/// web UI keeps its own fallback.
fn missing_response() -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (header::CACHE_CONTROL, NO_STORE),
            (header::HeaderName::from_static("x-cover-state"), "missing"),
        ],
    )
        .into_response()
}

/// Serve art with its ETag, or 304 when the client already has it.
fn art_response(art: CoverBytes, headers: &HeaderMap, cache: &'static str) -> Response {
    let etag = format!("\"{}\"", art.hash);
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    if etag_matches(if_none_match, &etag) {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::CACHE_CONTROL, cache),
                (header::ETAG, etag.as_str()),
            ],
        )
            .into_response();
    }
    let mut response = (StatusCode::OK, art.bytes).into_response();
    let response_headers = response.headers_mut();
    if let Ok(content_type) = art.content_type.parse() {
        response_headers.insert(header::CONTENT_TYPE, content_type);
    }
    response_headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static(cache),
    );
    if let Ok(source) = art.source.parse() {
        response_headers.insert(header::HeaderName::from_static("x-cover-source"), source);
    }
    if let Ok(tag) = etag.parse() {
        response_headers.insert(header::ETAG, tag);
    }
    response
}

fn lookup_response(lookup: CoverLookup, headers: &HeaderMap) -> Response {
    match lookup {
        CoverLookup::Found(art) => {
            let cache = match art.origin {
                CoverOrigin::Local => PRIVATE_SHORT_CACHE,
                CoverOrigin::Remote => PRIVATE_DAY_CACHE,
            };
            art_response(art, headers, cache)
        }
        CoverLookup::Warming => warming_response(),
        CoverLookup::Missing => missing_response(),
    }
}

/// Preferred cover URL for a local library album at `size`, carrying
/// `version` (`v=`) when the album has local art so cache revalidation stays
/// accurate across local art edits.
pub(crate) fn preferred_album_cover_url(album_id: &str, size: u32, version: Option<i64>) -> String {
    let mut url = format!("/api/v3/covers/album/{album_id}?size={size}");
    if let Some(version) = version {
        url.push_str(&format!("&v={version}"));
    }
    url
}

/// The cover for a local album, selected using the server's artwork preference.
///
/// Pass the album's `cover_version` as `v`: local art gets the short private
/// cache window unless `v` names an older version (which revalidates), and
/// remote archive art gets the one-day private cache window.
#[utoipa::path(
    get,
    tag = "platform",
    path = "/api/v3/covers/album/{album_id}",
    params(
        ("album_id" = String, Path, description = "Local library album id"),
        ("v" = Option<i64>, Query, description = "Optional local artwork version for cache revalidation"),
        ("size" = Option<String>, Query, description = "Preferred size: 250, 375, 500, 1200, or original for full size"),
    ),
    responses(
        (status = 200, description = "Cover bytes"),
        (status = 202, description = "Cover is warming; poll again"),
        (status = 204, description = "No art for this album"),
        (status = 304, description = "Cover unchanged"),
        (status = 400, description = "Unsupported size"),
        (status = 401, description = "Not authenticated"),
        (status = 500, description = "Album lookup failed"),
        (status = 503, description = "Album lookup is busy"),
    )
)]
pub async fn preferred_album_cover(
    State(state): State<CoversState>,
    _user: User,
    Path(album_id): Path<String>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<AlbumArtQuery>,
) -> Result<Response, ApiError> {
    let size = normalize_size(&query.size).map_err(ApiError::invalid_input)?;
    let lookup = state
        .covers
        .preferred_album_cover(&album_id, size.as_deref())
        .await
        .map_err(|error| match error {
            StoreError::Busy(operation) => {
                ApiError::unavailable(Unavailable::ServerBusy, operation)
            }
            error => ApiError::internal(error),
        })?;
    Ok(match lookup {
        CoverLookup::Found(art) => {
            let cache = match art.origin {
                CoverOrigin::Local => match (query.v, art.version) {
                    (Some(asked), Some(current)) if asked != current => REVALIDATE_CACHE,
                    _ => PRIVATE_SHORT_CACHE,
                },
                CoverOrigin::Remote => PRIVATE_DAY_CACHE,
            };
            art_response(art, &headers, cache)
        }
        CoverLookup::Warming => warming_response(),
        CoverLookup::Missing => missing_response(),
    })
}

/// Release-group cover art.
#[utoipa::path(
    get,
    tag = "platform",
    path = "/api/v3/covers/release-group/{release_group_id}",
    params(
        ("release_group_id" = String, Path, description = "MusicBrainz release group id"),
        ("size" = Option<String>, Query, description = "Preferred size: 250, 375, 500, 1200, or original for full size"),
    ),
    responses(
        (status = 200, description = "Cover bytes"),
        (status = 202, description = "Cover is warming; poll again"),
        (status = 204, description = "No art for this release group"),
        (status = 304, description = "Cover unchanged"),
        (status = 400, description = "Unsupported size"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn cover_from_release_group(
    State(state): State<CoversState>,
    _user: User,
    Path(release_group_id): Path<String>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<SizeQuery>,
) -> Response {
    let desired_size = match normalize_size(&query.size) {
        Ok(size) => size,
        Err(message) => return ApiError::invalid_input(message).into_response(),
    };
    let lookup = state
        .covers
        .release_group_cover(&release_group_id, desired_size.as_deref())
        .await;
    lookup_response(lookup, &headers)
}

/// Release cover art.
#[utoipa::path(
    get,
    tag = "platform",
    path = "/api/v3/covers/release/{release_id}",
    params(
        ("release_id" = String, Path, description = "MusicBrainz release id"),
        ("size" = Option<String>, Query, description = "Preferred size: 250, 375, 500, 1200, or original for full size"),
    ),
    responses(
        (status = 200, description = "Cover bytes"),
        (status = 202, description = "Cover is warming; poll again"),
        (status = 204, description = "No art for this release"),
        (status = 304, description = "Cover unchanged"),
        (status = 400, description = "Unsupported size"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn cover_from_release(
    State(state): State<CoversState>,
    _user: User,
    Path(release_id): Path<String>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<SizeQuery>,
) -> Response {
    let desired_size = match normalize_size(&query.size) {
        Ok(size) => size,
        Err(message) => return ApiError::invalid_input(message).into_response(),
    };
    let lookup = state
        .covers
        .release_cover(&release_id, desired_size.as_deref())
        .await;
    lookup_response(lookup, &headers)
}

/// Artist image.
#[utoipa::path(
    get,
    tag = "platform",
    path = "/api/v3/covers/artist/{artist_id}",
    params(
        ("artist_id" = String, Path, description = "MusicBrainz artist id"),
        ("size" = Option<u32>, Query, description = "Preferred width in pixels"),
    ),
    responses(
        (status = 200, description = "Image bytes"),
        (status = 202, description = "Image is warming; poll again"),
        (status = 204, description = "No image for this artist"),
        (status = 304, description = "Image unchanged"),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn artist_cover(
    State(state): State<CoversState>,
    _user: User,
    Path(artist_id): Path<String>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<ArtistSizeQuery>,
) -> Response {
    let lookup = state.covers.artist_image(&artist_id, query.size).await;
    lookup_response(lookup, &headers)
}

/// Artist image credit: the author and licence of a Commons picture.
///
/// Read from the stored image, so it is there exactly while the picture is.
#[utoipa::path(
    get,
    tag = "platform",
    path = "/api/v3/covers/artist/{artist_id}/credit",
    params(
        ("artist_id" = String, Path, description = "MusicBrainz artist id"),
    ),
    responses(
        (status = 200, description = "The credit, or null", body = ArtistImageCredit),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn artist_cover_credit(
    State(state): State<CoversState>,
    _user: User,
    Path(artist_id): Path<String>,
) -> axum::Json<ArtistImageCredit> {
    let credit = state
        .covers
        .artist_image_credit(&artist_id)
        .await
        .map(|credit| PhotoCredit {
            author: credit.author,
            licence: credit.licence,
            licence_url: credit.licence_url,
            file_url: credit.file_url,
        });
    axum::Json(ArtistImageCredit { credit })
}

/// An album's own art: the folder image or embedded picture the library
/// scan found. Never reaches out to the network. Pass the album's
/// `cover_version` as `v`: a matching version is cached for good, an older
/// one revalidates.
#[utoipa::path(
    get,
    tag = "platform",
    path = "/api/v3/library/albums/{id}/artwork",
    params(
        ("id" = String, Path, description = "Local album id"),
        ("v" = Option<i64>, Query, description = "Art version the caller holds"),
        ("size" = Option<String>, Query, description = "250, 375, 500, 1200, or original (the default) for full size"),
    ),
    responses(
        (status = 200, description = "Image bytes"),
        (status = 204, description = "The album has no local art"),
        (status = 304, description = "Image unchanged"),
        (status = 400, description = "Bad query string or unsupported size"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn album_artwork(
    State(state): State<CoversState>,
    _user: User,
    Path(album_id): Path<String>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<AlbumArtQuery>,
) -> Response {
    let size = match normalize_size(&query.size) {
        Ok(size) => size,
        Err(message) => return ApiError::invalid_input(message).into_response(),
    };
    let Some(art) = state
        .covers
        .local_album_art(&album_id, size.as_deref())
        .await
    else {
        return missing_response();
    };
    let cache = match (query.v, art.version) {
        (Some(asked), Some(current)) if asked == current => PRIVATE_IMMUTABLE_CACHE,
        (Some(_), _) => REVALIDATE_CACHE,
        (None, _) => PRIVATE_SHORT_CACHE,
    };
    art_response(art, &headers, cache)
}

/// A library artist's picture, a mosaic of the art of their own albums.
///
/// For artists the library holds with no MusicBrainz link, which have no
/// picture of their own. Never reaches out to the network. Albums under
/// the artist's name with the newest release come first, studio albums
/// before compilations. Four or more covers give a 2x2 of the first four,
/// two or three the first two crosswise, and one that cover alone. A
/// mosaic is a JPEG; full size draws it at 1200 pixels.
#[utoipa::path(
    get,
    tag = "platform",
    path = "/api/v3/library/artists/{id}/artwork",
    params(
        ("id" = String, Path, description = "Local artist id"),
        ("size" = Option<String>, Query, description = "250, 375, 500, 1200, or original (the default) for full size"),
    ),
    responses(
        (status = 200, description = "Image bytes"),
        (status = 204, description = "None of the artist's albums has art"),
        (status = 304, description = "Image unchanged"),
        (status = 400, description = "Bad query string or unsupported size"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn library_artist_artwork(
    State(state): State<CoversState>,
    _user: User,
    Path(artist_id): Path<String>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<ArtistArtQuery>,
) -> Response {
    let size = match normalize_size(&query.size) {
        Ok(size) => size,
        Err(message) => return ApiError::invalid_input(message).into_response(),
    };
    match state
        .covers
        .local_artist_art(&artist_id, size.as_deref())
        .await
    {
        Some(art) => art_response(art, &headers, PRIVATE_SHORT_CACHE),
        None => missing_response(),
    }
}

fn trimmed_non_empty(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn validate_optional_mbid(value: Option<String>, field: &str) -> Result<Option<String>, ApiError> {
    let Some(mbid) = trimmed_non_empty(value) else {
        return Ok(None);
    };
    let lower = mbid.to_ascii_lowercase();
    if !is_valid_mbid(&lower) {
        return Err(ApiError::invalid_input(format!(
            "{field} must be a valid MusicBrainz UUID."
        )));
    }
    Ok(Some(lower))
}

/// Refresh one album's cover from Cover Art Archive.
///
/// Clears only this album's cached Cover Art Archive entries and miss markers,
/// then fetches a fresh front cover at user priority.
#[utoipa::path(
    post,
    tag = "platform",
    path = "/api/v3/covers/refresh",
    request_body = RefreshCoverRequest,
    responses(
        (status = 200, description = "Cover refresh outcome", body = RefreshCoverResult),
        (status = 400, description = "Missing target or malformed MBID"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin required"),
        (status = 404, description = "Local album not found"),
        (status = 503, description = "Server busy"),
    )
)]
pub async fn refresh_album_cover(
    State(state): State<CoversState>,
    _admin: Admin,
    ValidJson(body): ValidJson<RefreshCoverRequest>,
) -> Result<axum::Json<RefreshCoverResult>, ApiError> {
    let local_album_id = trimmed_non_empty(body.local_album_id);
    let release_mbid = validate_optional_mbid(body.release_mbid, "release_mbid")?;
    let release_group_mbid = validate_optional_mbid(body.release_group_mbid, "release_group_mbid")?;
    if local_album_id.is_none() && release_mbid.is_none() && release_group_mbid.is_none() {
        return Err(ApiError::invalid_input(
            "Provide at least one of local_album_id, release_mbid, or release_group_mbid.",
        ));
    }
    let result = state
        .covers
        .refresh_album_cover(RefreshCoverTarget {
            local_album_id,
            release_mbid,
            release_group_mbid,
        })
        .await
        .map_err(|error| match error {
            RefreshCoverError::NotFound => ApiError::not_found(),
            RefreshCoverError::InvalidInput(message) => ApiError::invalid_input(message),
            RefreshCoverError::Store(StoreError::Busy(operation)) => {
                ApiError::unavailable(Unavailable::ServerBusy, operation)
            }
            RefreshCoverError::Store(error) => ApiError::internal(error),
        })?;
    Ok(axum::Json(result))
}
