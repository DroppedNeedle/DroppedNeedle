//! Library Management genre routes: live library genre catalog audit, draft
//! rule preview, curated starter packs, and JSON/YAML rule import and export.
//!
//! Every route is admin-only. Database-backed routes run on the blocking pool.

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::Admin;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};
use droppedneedle_kernel::runtime_config::sections::GenreManagementSettings;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::blocking;
use crate::management::genre::{self, GenreListPreview};
use crate::management::genre_catalog::LibraryGenreCatalogResponse;
use crate::management::genre_editor::{
    AlbumGenreEditorResponse, AlbumGenreSuggestionsResponse, ApplyAlbumGenresRequest,
    ApplyAlbumGenresResponse, GenreAlbumQueueFilter, GenreCleanupAlbumRow, GenreCleanupQueueQuery,
    GenreQueueCursor,
};
use crate::management::genre_io::{
    GenreExportFormat, GenreExportKind, GenreImportMode, GenreRulesImportResult,
    export_library_genres, export_profile_rules, import_genre_rules,
};
use crate::management::genre_starters::{GenreStarterPack, starter_packs};
use crate::management::models::ManagementError;
use crate::management::service::Management;
use crate::wiring::LibraryServices;

const MAX_PREVIEW_GENRES: usize = 500;

/// Management genre routes.
pub fn routes() -> Routes<LibraryServices> {
    Routes::new()
        .admin(routes!(get_management_genres_catalog))
        .admin(routes!(list_management_genre_albums))
        .admin(routes!(get_album_genre_editor))
        .admin(routes!(fetch_album_genre_suggestions))
        .admin(routes!(apply_album_genres))
        .admin(routes!(preview_management_genres))
        .admin(routes!(list_management_genre_starters))
        .admin(routes!(import_management_genre_rules))
        .admin(routes!(export_management_genre_rules))
}

/// Query parameters for the library genre catalog audit.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GenreCatalogQuery {
    /// Evaluate under this profile id (overrides `root_id`'s assigned profile).
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Limit the library genre audit to tracks inside this library folder.
    #[serde(default)]
    pub root_id: Option<String>,
}

/// Request body to preview draft genre rules against a pasted list and/or library catalog.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct GenrePreviewRequest {
    pub settings: GenreManagementSettings,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub include_catalog: bool,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub root_id: Option<String>,
}

/// Preview response for draft genre rules.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct GenrePreviewResponse {
    pub preview: GenreListPreview,
    pub catalog: Option<LibraryGenreCatalogResponse>,
}

/// Curated editable starter packs.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct GenreStarterPacksResponse {
    pub packs: Vec<GenreStarterPack>,
}

/// Request body to parse JSON or YAML genre rules (DroppedNeedle v1, beets tree, or flat map).
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct GenreImportRequest {
    pub content: String,
    #[serde(default)]
    pub mode: GenreImportMode,
}

/// Request body to export genre rules or a library genre template.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct GenreExportRequest {
    #[serde(default)]
    pub kind: GenreExportKind,
    #[serde(default)]
    pub format: GenreExportFormat,
    /// Optional unsaved draft settings to export instead of the saved profile.
    #[serde(default)]
    pub settings: Option<GenreManagementSettings>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub root_id: Option<String>,
}

/// Exported genre rules or library genre template text.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct GenreExportResponse {
    pub filename: String,
    pub content_type: String,
    pub content: String,
}

/// Query parameters for the album genre cleanup queue.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GenreAlbumQueueParams {
    /// Filter bucket (`needs_review`, `all`, `untagged`, `unmapped`, `mixed`, `overridden`).
    #[serde(default)]
    #[param(inline)]
    pub filter: GenreAlbumQueueFilter,
    /// Optional case-insensitive substring search over album title or artist name.
    #[serde(default)]
    pub search: Option<String>,
    /// Limit to albums inside this library folder.
    #[serde(default)]
    pub root_id: Option<String>,
    /// Evaluate unmapped status under this profile id.
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Maximum albums per page (1..=100, default 50).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Opaque keyset cursor returned as `next_cursor` by the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Keyset-paged album genre cleanup queue for Library Management -> Genres.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/genres/albums",
    params(GenreAlbumQueueParams),
    responses(
        (status = 200, description = "Album genre cleanup queue page", body = Page<GenreCleanupAlbumRow>),
        (status = 400, description = "Invalid cursor or unknown profile"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn list_management_genre_albums(
    State(management): State<Management>,
    _caller: Admin,
    ValidQuery(params): ValidQuery<GenreAlbumQueueParams>,
) -> Result<Json<Page<GenreCleanupAlbumRow>>, ApiError> {
    let page_req =
        PageRequest::<GenreQueueCursor>::read(params.limit, params.cursor.as_deref(), 50, 100)?;
    let query = GenreCleanupQueueQuery {
        filter: params.filter,
        search: params.search,
        root_id: params.root_id,
        profile_id: params.profile_id,
    };
    let page = blocking(move || management.genre_cleanup_albums(&query, &page_req)).await?;
    Ok(Json(page))
}

/// Read the assisted album genre editor context for one local album without
/// making any outbound network requests.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/albums/{local_album_id}/genre-editor",
    params(("local_album_id" = String, Path, description = "Local album id")),
    responses(
        (status = 200, description = "Album genre editor context", body = AlbumGenreEditorResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Album not found"),
    )
)]
pub async fn get_album_genre_editor(
    State(management): State<Management>,
    _caller: Admin,
    Path(local_album_id): Path<String>,
) -> Result<Json<AlbumGenreEditorResponse>, ApiError> {
    let local = blocking({
        let management = management.clone();
        move || management.load_album_genre_editor_local(&local_album_id)
    })
    .await?;
    let editor = management.finish_album_genre_editor(local).await;
    Ok(Json(editor))
}

/// Explicitly fetch uncached MusicBrainz and ListenBrainz genre suggestions for
/// one local album at user-initiated priority.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/albums/{local_album_id}/genre-editor/fetch-suggestions",
    params(("local_album_id" = String, Path, description = "Local album id")),
    responses(
        (status = 200, description = "Refreshed MB and LB genre suggestions", body = AlbumGenreSuggestionsResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Album not found"),
    )
)]
pub async fn fetch_album_genre_suggestions(
    State(management): State<Management>,
    _caller: Admin,
    Path(local_album_id): Path<String>,
) -> Result<Json<AlbumGenreSuggestionsResponse>, ApiError> {
    let ctx = blocking({
        let management = management.clone();
        move || management.load_album_genre_suggestions_context(&local_album_id)
    })
    .await?;
    let suggestions = management.finish_fetch_album_genre_suggestions(ctx).await;
    Ok(Json(suggestions))
}

/// Apply ordered genres (or reset saved overrides) to one album or across all
/// writable albums by its album artist.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/albums/{local_album_id}/genre-editor/apply",
    params(("local_album_id" = String, Path, description = "Local album id")),
    request_body = ApplyAlbumGenresRequest,
    responses(
        (status = 200, description = "Album or artist genre apply started or completed", body = ApplyAlbumGenresResponse),
        (status = 400, description = "Invalid genre edit request"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Album not found"),
        (status = 409, description = "Stale revision or album cannot be written"),
    )
)]
pub async fn apply_album_genres(
    State(management): State<Management>,
    caller: Admin,
    Path(local_album_id): Path<String>,
    ValidJson(body): ValidJson<ApplyAlbumGenresRequest>,
) -> Result<Json<ApplyAlbumGenresResponse>, ApiError> {
    let actor = caller.user_id().to_owned();
    let outcome =
        blocking(move || management.apply_album_genres(&local_album_id, body, &actor)).await?;
    Ok(Json(outcome))
}

/// Audit every distinct genre tag currently in the library and show what the
/// evaluating profile's rules produce for each tag.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/genres/catalog",
    params(GenreCatalogQuery),
    responses(
        (status = 200, description = "Library genre catalog audit", body = LibraryGenreCatalogResponse),
        (status = 400, description = "Unknown profile"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn get_management_genres_catalog(
    State(management): State<Management>,
    _caller: Admin,
    ValidQuery(query): ValidQuery<GenreCatalogQuery>,
) -> Result<Json<LibraryGenreCatalogResponse>, ApiError> {
    let catalog = blocking(move || {
        management.genre_catalog(query.profile_id.as_deref(), query.root_id.as_deref(), None)
    })
    .await?;
    Ok(Json(catalog))
}

/// Evaluate draft genre rules on a pasted genre list and optionally against
/// the live library genre catalog without writing anything.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/genres/preview",
    request_body = GenrePreviewRequest,
    responses(
        (status = 200, description = "Draft genre rules preview", body = GenrePreviewResponse),
        (status = 400, description = "Invalid preview request"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn preview_management_genres(
    State(management): State<Management>,
    _caller: Admin,
    ValidJson(body): ValidJson<GenrePreviewRequest>,
) -> Result<Json<GenrePreviewResponse>, ApiError> {
    if body.genres.len() > MAX_PREVIEW_GENRES {
        return Err(ApiError::invalid_input(format!(
            "Preview accepts at most {MAX_PREVIEW_GENRES} input genres at once."
        )));
    }
    crate::management::settings::validate_genre_limits(&body.settings)
        .map_err(|err| ApiError::invalid_input(err.to_string()))?;
    let response = blocking(move || -> Result<GenrePreviewResponse, ManagementError> {
        let preview = genre::preview_list(&body.settings, &body.genres);
        let catalog = if body.include_catalog {
            Some(management.genre_catalog(
                body.profile_id.as_deref(),
                body.root_id.as_deref(),
                Some(&body.settings),
            )?)
        } else {
            None
        };
        Ok(GenrePreviewResponse { preview, catalog })
    })
    .await?;
    Ok(Json(response))
}

/// List curated editable starter packs for genre collapsing and mapping.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/genres/starters",
    responses(
        (status = 200, description = "Curated genre starter packs", body = GenreStarterPacksResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn list_management_genre_starters(
    _caller: Admin,
) -> Result<Json<GenreStarterPacksResponse>, ApiError> {
    Ok(Json(GenreStarterPacksResponse {
        packs: starter_packs(),
    }))
}

/// Parse JSON or YAML genre rules (DroppedNeedle v1, beets `genres-tree.yaml`,
/// or flat source/group maps) into normalized rules ready for the draft editor.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/genres/import",
    request_body = GenreImportRequest,
    responses(
        (status = 200, description = "Parsed genre rules", body = GenreRulesImportResult),
        (status = 400, description = "Invalid JSON or YAML rules"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn import_management_genre_rules(
    _caller: Admin,
    ValidJson(body): ValidJson<GenreImportRequest>,
) -> Result<Json<GenreRulesImportResult>, ApiError> {
    let parsed = blocking(move || import_genre_rules(&body.content, body.mode)).await?;
    Ok(Json(parsed))
}

/// Export either the profile's genre rules or the library's current genre list
/// as a JSON or YAML file.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/genres/export",
    request_body = GenreExportRequest,
    responses(
        (status = 200, description = "Exported genre rules or library template", body = GenreExportResponse),
        (status = 400, description = "Unknown profile or invalid export request"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn export_management_genre_rules(
    State(management): State<Management>,
    _caller: Admin,
    ValidJson(body): ValidJson<GenreExportRequest>,
) -> Result<Json<GenreExportResponse>, ApiError> {
    let response = blocking(move || -> Result<GenreExportResponse, ManagementError> {
        let (ext, content_type) = match body.format {
            GenreExportFormat::Yaml => ("yaml", "application/yaml"),
            GenreExportFormat::Json => ("json", "application/json"),
        };
        let (filename, content) = match body.kind {
            GenreExportKind::ProfileRules => {
                let settings = match body.settings {
                    Some(draft) => draft,
                    None => {
                        management
                            .resolve_genre_profile(
                                body.profile_id.as_deref(),
                                body.root_id.as_deref(),
                            )?
                            .genres
                    }
                };
                (
                    format!("genre-rules.{ext}"),
                    export_profile_rules(&settings, body.format)?,
                )
            }
            GenreExportKind::LibraryGenres => {
                let genres = management.library_genre_names(body.root_id.as_deref())?;
                (
                    format!("library-genres.{ext}"),
                    export_library_genres(&genres, body.format)?,
                )
            }
        };
        Ok(GenreExportResponse {
            filename,
            content_type: content_type.to_owned(),
            content,
        })
    })
    .await?;
    Ok(Json(response))
}
