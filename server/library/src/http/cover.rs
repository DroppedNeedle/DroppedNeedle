//! Curator Cover Picker HTTP routes under `/api/v3/library/albums/{id}/cover*`.
//!
//! All five routes require the [`Curator`] extractor (trusted user or admin).
//! Plain users receive 403 and unauthenticated callers receive 401.

use axum::{
    Json,
    extract::{
        DefaultBodyLimit, Multipart, Path, State,
        multipart::{MultipartError, MultipartRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use droppedneedle_auth::Curator;
use droppedneedle_kernel::error::{ApiError, ErrorEnvelope, PAYLOAD_TOO_LARGE, Unavailable};
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_providers::coverart::EntityKind;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::covers::{
    ActiveCoverSource, ActiveCoverSummary, AlbumCoverState, AlbumCovers, ArchiveCandidateStatus,
    ArchiveCoverCandidate, CoverCandidates, CoverError, CoverPick, LocalCoverCandidate,
    LocalCoverKind, validate::MAX_UPLOAD_BYTES,
};
use crate::wiring::LibraryServices;

/// Multipart overhead allowance above the 10 MiB raw image limit.
const UPLOAD_BODY_LIMIT: usize = MAX_UPLOAD_BYTES + 256 * 1024;

/// Mount all five curator cover picker routes.
pub fn routes() -> Routes<LibraryServices> {
    let (upload_schemas, upload_paths, upload_router) = routes!(upload_album_cover);
    let upload_router = upload_router.layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT));
    Routes::new()
        .curator(routes!(list_album_cover_candidates))
        .curator(routes!(preview_album_cover_candidate))
        .curator(routes!(set_album_cover, reset_album_cover))
        .curator((upload_schemas, upload_paths, upload_router))
}

/// Query parameters for `GET /api/v3/library/albums/{id}/cover-candidates`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CoverCandidatesQuery {
    /// When true, also load Cover Art Archive candidates for linked albums.
    #[serde(default)]
    pub include_archive: bool,
}

/// Which local candidate group a preview request targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LocalCoverKindParam {
    /// Embedded picture inside a track of the album.
    Embedded,
    /// Image file inside an unshared folder of the album.
    Folder,
}

impl From<LocalCoverKindParam> for LocalCoverKind {
    fn from(value: LocalCoverKindParam) -> Self {
        match value {
            LocalCoverKindParam::Embedded => Self::Embedded,
            LocalCoverKindParam::Folder => Self::Folder,
        }
    }
}

/// Query parameters for `GET /api/v3/library/albums/{id}/cover-candidates/preview`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CoverPreviewQuery {
    /// Candidate kind (`embedded` or `folder`).
    #[param(inline)]
    pub kind: LocalCoverKindParam,
    /// Server-issued candidate identifier (`track_id` or `"{dir_idx}:{filename}"`).
    pub locator: String,
}

/// Which artwork source currently provides an album's cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActiveCoverSourceView {
    /// Curator-selected manual cover pinned under `manual-covers/`.
    Manual,
    /// Folder image discovered during library scan.
    Folder,
    /// Embedded track picture discovered during library scan.
    Embedded,
    /// Served from Cover Art Archive for a linked album.
    Remote,
    /// No local art and unlinked.
    None,
}

impl From<ActiveCoverSource> for ActiveCoverSourceView {
    fn from(value: ActiveCoverSource) -> Self {
        match value {
            ActiveCoverSource::Manual => Self::Manual,
            ActiveCoverSource::Folder => Self::Folder,
            ActiveCoverSource::Embedded => Self::Embedded,
            ActiveCoverSource::Remote => Self::Remote,
            ActiveCoverSource::None => Self::None,
        }
    }
}

/// Current active cover summary returned by `cover-candidates`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ActiveCoverView {
    pub source: ActiveCoverSourceView,
    pub is_manual: bool,
    pub cover_version: Option<i64>,
    pub content_hash: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub format: Option<String>,
    pub byte_size: Option<u64>,
    pub locator_label: Option<String>,
}

impl From<ActiveCoverSummary> for ActiveCoverView {
    fn from(value: ActiveCoverSummary) -> Self {
        Self {
            source: value.source.into(),
            is_manual: value.is_manual,
            cover_version: value.cover_version,
            content_hash: value.content_hash,
            width: value.width,
            height: value.height,
            format: value.format,
            byte_size: value.byte_size,
            locator_label: value.locator_label,
        }
    }
}

/// One local cover candidate (embedded picture or unshared album folder image).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LocalCoverCandidateView {
    pub id: String,
    pub label: String,
    pub track_count: usize,
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub byte_size: u64,
    pub content_hash: String,
    pub is_active: bool,
}

impl From<LocalCoverCandidate> for LocalCoverCandidateView {
    fn from(value: LocalCoverCandidate) -> Self {
        Self {
            id: value.id,
            label: value.label,
            track_count: value.track_count,
            width: value.width,
            height: value.height,
            format: value.format,
            byte_size: value.byte_size,
            content_hash: value.content_hash,
            is_active: value.is_active,
        }
    }
}

/// Status of Cover Art Archive candidate loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveCandidateStatusView {
    Loaded,
    Empty,
    Unlinked,
    Unavailable,
    Skipped,
}

impl From<ArchiveCandidateStatus> for ArchiveCandidateStatusView {
    fn from(value: ArchiveCandidateStatus) -> Self {
        match value {
            ArchiveCandidateStatus::Loaded => Self::Loaded,
            ArchiveCandidateStatus::Empty => Self::Empty,
            ArchiveCandidateStatus::Unlinked => Self::Unlinked,
            ArchiveCandidateStatus::Unavailable => Self::Unavailable,
            ArchiveCandidateStatus::Skipped => Self::Skipped,
        }
    }
}

/// MusicBrainz entity kind for a Cover Art Archive candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveEntityKindView {
    Release,
    ReleaseGroup,
}

impl From<EntityKind> for ArchiveEntityKindView {
    fn from(value: EntityKind) -> Self {
        match value {
            EntityKind::Release => Self::Release,
            EntityKind::ReleaseGroup => Self::ReleaseGroup,
        }
    }
}

impl From<ArchiveEntityKindView> for EntityKind {
    fn from(value: ArchiveEntityKindView) -> Self {
        match value {
            ArchiveEntityKindView::Release => Self::Release,
            ArchiveEntityKindView::ReleaseGroup => Self::ReleaseGroup,
        }
    }
}

/// One Cover Art Archive image candidate.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ArchiveCoverCandidateView {
    pub entity: ArchiveEntityKindView,
    pub image_id: String,
    pub thumbnail_url: String,
    pub front: bool,
    pub back: bool,
    pub types: Vec<String>,
    pub comment: String,
}

impl From<ArchiveCoverCandidate> for ArchiveCoverCandidateView {
    fn from(value: ArchiveCoverCandidate) -> Self {
        Self {
            entity: value.entity.into(),
            image_id: value.image_id,
            thumbnail_url: value.thumbnail_url,
            front: value.front,
            back: value.back,
            types: value.types,
            comment: value.comment,
        }
    }
}

/// Response for `GET /api/v3/library/albums/{id}/cover-candidates`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CoverCandidatesResponse {
    pub album_id: String,
    pub active: ActiveCoverView,
    pub embedded: Vec<LocalCoverCandidateView>,
    pub folder: Vec<LocalCoverCandidateView>,
    pub archive_status: ArchiveCandidateStatusView,
    pub archive: Vec<ArchiveCoverCandidateView>,
}

impl From<CoverCandidates> for CoverCandidatesResponse {
    fn from(value: CoverCandidates) -> Self {
        Self {
            album_id: value.album_id,
            active: value.active.into(),
            embedded: value.embedded.into_iter().map(Into::into).collect(),
            folder: value.folder.into_iter().map(Into::into).collect(),
            archive_status: value.archive_status.into(),
            archive: value.archive.into_iter().map(Into::into).collect(),
        }
    }
}

/// Request body for `PUT /api/v3/library/albums/{id}/cover`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SetAlbumCoverRequest {
    /// Pin an embedded picture from one of this album's indexed tracks.
    Embedded { track_id: String },
    /// Pin an image file from one of this album's unshared folders.
    Folder { candidate_id: String },
    /// Download and pin a verified Cover Art Archive candidate.
    Archive {
        entity: ArchiveEntityKindView,
        image_id: String,
    },
}

impl From<SetAlbumCoverRequest> for CoverPick {
    fn from(value: SetAlbumCoverRequest) -> Self {
        match value {
            SetAlbumCoverRequest::Embedded { track_id } => Self::Embedded { track_id },
            SetAlbumCoverRequest::Folder { candidate_id } => Self::Folder { candidate_id },
            SetAlbumCoverRequest::Archive { entity, image_id } => Self::Archive {
                entity: entity.into(),
                image_id,
            },
        }
    }
}

/// Multipart upload schema for `POST /api/v3/library/albums/{id}/cover/upload`.
#[derive(Debug, ToSchema)]
pub struct CoverUploadForm {
    /// Image file (`JPEG`, `PNG`, or `WebP`, up to 10 MiB).
    #[schema(value_type = String, format = Binary)]
    pub file: Vec<u8>,
}

/// Response for cover set, upload, and reset mutations.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AlbumCoverMutationResponse {
    pub album_id: String,
    pub source: ActiveCoverSourceView,
    pub is_manual: bool,
    pub cover_version: Option<i64>,
    pub content_hash: Option<String>,
}

impl From<AlbumCoverState> for AlbumCoverMutationResponse {
    fn from(value: AlbumCoverState) -> Self {
        Self {
            album_id: value.album_id,
            source: value.source.into(),
            is_manual: value.is_manual,
            cover_version: value.cover_version,
            content_hash: value.content_hash,
        }
    }
}

fn map_cover_error(error: CoverError) -> ApiError {
    match error {
        CoverError::NotFound => ApiError::not_found(),
        CoverError::InvalidInput(message) => ApiError::invalid_input(message),
        CoverError::ArchiveUnavailable(cause) => ApiError::unavailable(
            Unavailable::Provider {
                provider: "coverartarchive",
                retry_after: None,
            },
            cause,
        ),
        CoverError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
        CoverError::Internal(cause) => ApiError::internal(cause),
    }
}

fn too_large() -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        PAYLOAD_TOO_LARGE,
        "Cover image is too large. Maximum size is 10 MB.",
    )
}

fn unreadable_upload(error: MultipartError) -> ApiError {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        too_large()
    } else {
        ApiError::invalid_input("The cover upload was cut off or malformed.")
    }
}

/// List available cover candidates (embedded, album folder, and optionally
/// Cover Art Archive) alongside the active cover summary.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/{id}/cover-candidates",
    params(
        ("id" = String, Path, description = "Local library album id"),
        CoverCandidatesQuery
    ),
    responses(
        (status = 200, body = CoverCandidatesResponse),
        (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)
    )
)]
pub async fn list_album_cover_candidates(
    State(covers): State<AlbumCovers>,
    _curator: Curator,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<CoverCandidatesQuery>,
) -> Result<Json<CoverCandidatesResponse>, ApiError> {
    let candidates = covers
        .list_candidates(&id, query.include_archive)
        .await
        .map_err(map_cover_error)?;
    Ok(Json(candidates.into()))
}

/// Preview raw image bytes of one validated local cover candidate (`embedded`
/// or `folder`).
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/{id}/cover-candidates/preview",
    params(
        ("id" = String, Path, description = "Local library album id"),
        CoverPreviewQuery
    ),
    responses(
        (status = 200, description = "Candidate cover image bytes"),
        (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)
    )
)]
pub async fn preview_album_cover_candidate(
    State(covers): State<AlbumCovers>,
    _curator: Curator,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<CoverPreviewQuery>,
) -> Result<Response, ApiError> {
    let preview = covers
        .preview_local_candidate(&id, query.kind.into(), &query.locator)
        .await
        .map_err(map_cover_error)?;
    let etag = format!("\"{}\"", preview.content_hash);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(preview.content_type),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(val) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, val);
    }
    Ok((StatusCode::OK, headers, preview.bytes).into_response())
}

/// Pin a chosen embedded, folder, or Cover Art Archive candidate as the
/// album's manual cover (`ArtworkSource::Manual`).
#[utoipa::path(
    put,
    tag = "library",
    path = "/api/v3/library/albums/{id}/cover",
    params(("id" = String, Path, description = "Local library album id")),
    request_body = SetAlbumCoverRequest,
    responses(
        (status = 200, body = AlbumCoverMutationResponse),
        (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope),
        (status = 503, body = ErrorEnvelope)
    )
)]
pub async fn set_album_cover(
    State(covers): State<AlbumCovers>,
    _curator: Curator,
    Path(id): Path<String>,
    ValidJson(body): ValidJson<SetAlbumCoverRequest>,
) -> Result<Json<AlbumCoverMutationResponse>, ApiError> {
    let state = covers
        .pick_candidate(&id, body.into())
        .await
        .map_err(map_cover_error)?;
    Ok(Json(state.into()))
}

/// Upload a custom JPEG, PNG, or WebP cover image (max 10 MiB) and pin it as
/// the album's manual cover (`ArtworkSource::Manual`).
#[utoipa::path(
    post,
    tag = "library",
    path = "/api/v3/library/albums/{id}/cover/upload",
    params(("id" = String, Path, description = "Local library album id")),
    request_body(content = CoverUploadForm, content_type = "multipart/form-data"),
    responses(
        (status = 200, body = AlbumCoverMutationResponse),
        (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope),
        (status = 413, body = ErrorEnvelope)
    )
)]
pub async fn upload_album_cover(
    State(covers): State<AlbumCovers>,
    _curator: Curator,
    Path(id): Path<String>,
    headers: HeaderMap,
    multipart: Result<Multipart, MultipartRejection>,
) -> Result<Json<AlbumCoverMutationResponse>, ApiError> {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > UPLOAD_BODY_LIMIT as u64) {
        return Err(too_large());
    }
    let mut multipart =
        multipart.map_err(|_| ApiError::invalid_input("Send the image as a multipart form."))?;

    let mut image_bytes: Option<Vec<u8>> = None;
    while let Some(mut field) = multipart.next_field().await.map_err(unreadable_upload)? {
        if field.name() != Some("file") {
            continue;
        }
        let mut buf = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(unreadable_upload)? {
            if buf.len().saturating_add(chunk.len()) > MAX_UPLOAD_BYTES {
                return Err(too_large());
            }
            buf.extend_from_slice(&chunk);
        }
        image_bytes = Some(buf);
        break;
    }

    let bytes =
        image_bytes.ok_or_else(|| ApiError::invalid_input("Choose an image file to upload."))?;
    let state = covers
        .upload_cover(&id, bytes)
        .await
        .map_err(map_cover_error)?;
    Ok(Json(state.into()))
}

/// Remove a manual cover override and immediately restore automatic local or
/// archive artwork precedence with a bumped version.
#[utoipa::path(
    delete,
    tag = "library",
    path = "/api/v3/library/albums/{id}/cover",
    params(("id" = String, Path, description = "Local library album id")),
    responses(
        (status = 200, body = AlbumCoverMutationResponse),
        (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)
    )
)]
pub async fn reset_album_cover(
    State(covers): State<AlbumCovers>,
    _curator: Curator,
    Path(id): Path<String>,
) -> Result<Json<AlbumCoverMutationResponse>, ApiError> {
    let state = covers
        .reset_to_automatic(&id)
        .await
        .map_err(map_cover_error)?;
    Ok(Json(state.into()))
}
