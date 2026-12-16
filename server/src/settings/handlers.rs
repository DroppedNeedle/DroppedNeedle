//! Thin settings handlers for the routes the section registry does not
//! build: verify probes, sections with their own wire shapes or checks,
//! indexers, the library policy, Library Management and the section
//! prefs. Each answers one route: decode, call the service, return its
//! typed result. Secret values cross the wire as [`Masked`], so a
//! decrypted section cannot be returned by accident.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, State},
};

use super::models::{
    DownloadPolicyView, DropRemovedRootTracksRequest, DropRemovedRootTracksResponse,
    IndexerReorderRequest, IndexerSavedResponse, IndexerTestResponse, JellyfinVerifyResponse,
    LibraryManagementProfileCopyRequest, LibraryManagementProfileDeleteRequest,
    LibraryManagementProfileExportRequest, LibraryManagementProfileImportPreviewRequest,
    LibraryManagementProfileImportRequest, LibraryManagementSaveRequest,
    LibraryManagementSettingsImpactRequest, LibraryPolicyApplyRequest, LibraryPolicyImpactRequest,
    LibraryRemovedRootsResponse, LibraryRestorableRootsResponse, LibraryRestoreRootsRequest,
    LibraryScanScheduleResponse, LibrarySettingsSaveRequest, MusicBrainzBindingRequest,
    MusicBrainzSettingsUpdate, MusicBrainzSettingsView, MusicBrainzVerifyRequest, OperationResult,
    PlexLibrarySectionInfo, PlexVerifyResponse, ProwlarrTestResponse, SectionPrefsResponse,
    SectionPrefsUpdate, SourcePriorityOrder, TestConnectionResponse, UsenetClientTestResponse,
    UsenetSearchBackend, VerifyConnectionResponse,
};
use super::wiring::SettingsSetup;
use droppedneedle_acquire::imports::health::DeemixStatusResponse;
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::runtime_config::Masked;
use droppedneedle_kernel::runtime_config::secret_sections::{
    EventSource, EventsSettings, JellyfinConnection, LastFmSettings, NavidromeConnection,
    NewznabIndexer, NzbgetConnection, OidcConnection, PlexConnection, ProwlarrConnection,
    SabnzbdConnection, SlskdConnection, YouTubeConnection,
};
use droppedneedle_kernel::runtime_config::sections::{
    DeemixConnection, DownloadPolicy, LibraryScanSchedule, SecuritySettings, SoundAnalysisSettings,
    listenbrainz_reads_on,
};
use droppedneedle_library::management::script_preview::{
    self, NamingRulesPreviewRequest, NamingRulesPreviewResponse, ScriptPreviewRequest,
    ScriptPreviewResponse,
};
use droppedneedle_library::management::settings::{ActivationHealth, ChangeImpact, PresetDiff};
use droppedneedle_library::settings_models::{
    LibraryManagementProfileExportResponse, LibraryManagementProfileImportPreviewResponse,
    LibraryManagementProfileImportResponse, LibraryManagementProfileMutationResponse,
    LibraryManagementSettingsResponse, LibraryPolicyApplyPreviewResponse,
    LibraryPolicyImpactResponse, LibraryPolicyTreeResponse, LibrarySettingsResponse,
};

type JsonResult<T> = Result<Json<T>, ApiError>;

// --- schedule, security, source choices ------------------------------------------

/// Read the scan schedule plus the server timezone label.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/library/schedule",
    responses((status = 200, description = "Scan schedule", body = LibraryScanScheduleResponse))
)]
pub async fn get_schedule(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<LibraryScanScheduleResponse> {
    let schedule = settings.service().get_schedule()?;
    Ok(Json(settings.with_last_scan(schedule).await))
}

/// Save the scan schedule.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/library/schedule",
    request_body = LibraryScanSchedule,
    responses((status = 200, description = "Saved schedule", body = LibraryScanScheduleResponse))
)]
pub async fn put_schedule(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryScanSchedule>,
) -> JsonResult<LibraryScanScheduleResponse> {
    let schedule = settings.service().save_schedule(body).await?;
    Ok(Json(settings.with_last_scan(schedule).await))
}

/// Check the submitted HIBP hash-list path (must exist and start with
/// a `40-char-SHA1:count` line).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/security/verify-hibp",
    request_body = SecuritySettings,
    responses((status = 200, description = "Verify verdict", body = VerifyConnectionResponse))
)]
pub async fn verify_hibp(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<SecuritySettings>,
) -> JsonResult<VerifyConnectionResponse> {
    settings
        .service()
        .verify_hibp(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read the acquisition source try-order.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/download-clients/source-priority",
    responses((status = 200, description = "Source try-order", body = SourcePriorityOrder))
)]
pub async fn get_source_priority(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<SourcePriorityOrder> {
    settings
        .service()
        .get_source_priority()
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the acquisition source try-order.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/download-clients/source-priority",
    request_body = SourcePriorityOrder,
    responses((status = 200, description = "Saved try-order", body = SourcePriorityOrder))
)]
pub async fn put_source_priority(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<SourcePriorityOrder>,
) -> JsonResult<SourcePriorityOrder> {
    settings
        .service()
        .save_source_priority(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read the active Usenet search backend.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/indexers/search-backend",
    responses((status = 200, description = "Search backend", body = UsenetSearchBackend))
)]
pub async fn get_search_backend(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<UsenetSearchBackend> {
    settings
        .service()
        .get_usenet_backend()
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the active Usenet search backend. Unknown values are a 400.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/indexers/search-backend",
    request_body = UsenetSearchBackend,
    responses((status = 200, description = "Saved backend", body = UsenetSearchBackend))
)]
pub async fn put_search_backend(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<UsenetSearchBackend>,
) -> JsonResult<UsenetSearchBackend> {
    settings
        .service()
        .save_usenet_backend(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

// --- library settings -------------------------------------------------------------

/// Read the typed library settings with the policy revision.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/library",
    responses((status = 200, description = "Library settings", body = LibrarySettingsResponse))
)]
pub async fn get_library(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<LibrarySettingsResponse> {
    let response = settings.service().get_library().await?;
    Ok(Json(settings.with_folder_warnings(response).await))
}

/// Save the typed library settings. The expected revision must match
/// the stored one or the save is a 409. Dropping every root while the
/// catalog holds tracks is a 400.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/library",
    request_body = LibrarySettingsSaveRequest,
    responses(
        (status = 200, description = "Saved library settings", body = LibrarySettingsResponse),
        (status = 400, description = "Invalid settings, or every root removed while the catalog holds tracks"),
        (status = 409, description = "Expected revision is stale")
    )
)]
pub async fn put_library(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibrarySettingsSaveRequest>,
) -> JsonResult<LibrarySettingsResponse> {
    let response = settings.library_policy().save(body).await?;
    Ok(Json(settings.with_folder_warnings(response).await))
}

/// The saved roots and their path rules as a tree, with catalog file
/// counts per node.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/library/policy-tree",
    responses((status = 200, description = "Policy tree", body = LibraryPolicyTreeResponse))
)]
pub async fn get_library_policy_tree(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<LibraryPolicyTreeResponse> {
    settings
        .library_policy()
        .policy_tree()
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Show a naming or tagging script on the built-in example albums while
/// it is written. Nothing is saved; a script that fails answers why in
/// the 200 body.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library/script-preview",
    request_body = ScriptPreviewRequest,
    responses(
        (status = 200, description = "The script on each example album", body = ScriptPreviewResponse),
        (status = 400, description = "The script is too long")
    )
)]
pub async fn preview_library_script(
    _caller: Admin,
    ValidJson(body): ValidJson<ScriptPreviewRequest>,
) -> JsonResult<ScriptPreviewResponse> {
    script_preview::preview(&body)
        .map(Json)
        .map_err(|error| ApiError::invalid_input(error.to_string()))
}

/// Preview candidate Library Management naming scripts and conditional path
/// rules across the built-in release-type examples. Nothing is saved; script
/// and rule faults answer in the 200 body.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library/naming-rules-preview",
    request_body = NamingRulesPreviewRequest,
    responses(
        (status = 200, description = "Preview across example release types", body = NamingRulesPreviewResponse),
        (status = 400, description = "Too many rules, oversized script, or invalid compatibility settings")
    )
)]
pub async fn preview_library_naming_rules(
    _caller: Admin,
    ValidJson(body): ValidJson<NamingRulesPreviewRequest>,
) -> JsonResult<NamingRulesPreviewResponse> {
    script_preview::preview_naming_rules(&body)
        .map(Json)
        .map_err(|error| ApiError::invalid_input(error.to_string()))
}

/// Preview what saving candidate library settings would change. Nothing
/// is saved; a stale expected revision only sets `stale`.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library/policy-impact",
    request_body = LibraryPolicyImpactRequest,
    responses(
        (status = 200, description = "Impact preview", body = LibraryPolicyImpactResponse),
        (status = 400, description = "Candidate settings are invalid")
    )
)]
pub async fn preview_library_policy_impact(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryPolicyImpactRequest>,
) -> JsonResult<LibraryPolicyImpactResponse> {
    let candidate = body.settings.clone().into_inner();
    let mut response = settings.library_policy().preview_impact(body).await?;
    response
        .warnings
        .extend(settings.folder_warnings(candidate).await);
    Ok(Json(response))
}

/// Preview a reconcile of saved policy scopes: how many catalog files
/// it would revisit.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library/policy-apply-preview",
    request_body = LibraryPolicyApplyRequest,
    responses(
        (status = 200, description = "Apply preview", body = LibraryPolicyApplyPreviewResponse),
        (status = 400, description = "A scope id no longer exists"),
        (status = 409, description = "Expected revision is stale")
    )
)]
pub async fn preview_library_policy_apply(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryPolicyApplyRequest>,
) -> JsonResult<LibraryPolicyApplyPreviewResponse> {
    settings
        .library_policy()
        .preview_apply(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Roots the catalog still holds tracks for that the settings no longer
/// list.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/library/restorable-roots",
    responses(
        (status = 200, description = "Restorable roots", body = LibraryRestorableRootsResponse)
    )
)]
pub async fn get_restorable_library_roots(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<LibraryRestorableRootsResponse> {
    settings
        .library_policy()
        .restorable_roots()
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Put every removed root back into the settings.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library/restore-roots",
    request_body = LibraryRestoreRootsRequest,
    responses(
        (status = 200, description = "Saved library settings", body = LibrarySettingsResponse),
        (status = 400, description = "Nothing to restore, or a restored path is invalid"),
        (status = 409, description = "Expected revision is stale")
    )
)]
pub async fn restore_library_roots(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryRestoreRootsRequest>,
) -> JsonResult<LibrarySettingsResponse> {
    let response = settings.library_policy().restore_roots(body).await?;
    Ok(Json(settings.with_folder_warnings(response).await))
}

/// Removed library roots that still hold indexed tracks in the catalog.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/library/removed-roots",
    responses(
        (status = 200, description = "Removed roots with indexed tracks", body = LibraryRemovedRootsResponse)
    )
)]
pub async fn get_removed_library_roots(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<LibraryRemovedRootsResponse> {
    settings
        .library_policy()
        .removed_roots()
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Mark every indexed catalog track under one removed library root as missing,
/// keeping play history, favorites, and ratings intact without touching disk.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library/removed-roots/drop-tracks",
    request_body = DropRemovedRootTracksRequest,
    responses(
        (status = 200, description = "Tracks marked missing", body = DropRemovedRootTracksResponse),
        (status = 400, description = "Root id is empty or currently configured"),
        (status = 409, description = "Expected revision is stale, or a library scan is active")
    )
)]
pub async fn drop_removed_library_root_tracks(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<DropRemovedRootTracksRequest>,
) -> JsonResult<DropRemovedRootTracksResponse> {
    settings
        .library_policy()
        .drop_removed_root_tracks(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

// --- connection probes ---------------------------------------------------------------

/// Test the submitted Jellyfin values (a masked key tests the stored
/// one). The user list rides along on success for the admin picker.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/jellyfin/verify",
    request_body = JellyfinConnection,
    responses((status = 200, description = "Verify verdict", body = JellyfinVerifyResponse))
)]
pub async fn verify_jellyfin(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<JellyfinConnection>>,
) -> JsonResult<JellyfinVerifyResponse> {
    settings
        .service()
        .verify_jellyfin(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted Navidrome values (a masked password tests the
/// stored one).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/navidrome/verify",
    request_body = NavidromeConnection,
    responses((status = 200, description = "Verify verdict", body = VerifyConnectionResponse))
)]
pub async fn verify_navidrome(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<NavidromeConnection>>,
) -> JsonResult<VerifyConnectionResponse> {
    settings
        .service()
        .verify_navidrome(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted Plex values (a masked token tests the stored
/// one). Music libraries ride along on success.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/plex/verify",
    request_body = PlexConnection,
    responses((status = 200, description = "Verify verdict", body = PlexVerifyResponse))
)]
pub async fn verify_plex(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<PlexConnection>>,
) -> JsonResult<PlexVerifyResponse> {
    settings
        .service()
        .verify_plex(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// List Plex music libraries over the stored connection. Unconfigured
/// is a 400; an unreachable Plex is a 502.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/plex/libraries",
    responses(
        (status = 200, description = "Music libraries", body = Vec<PlexLibrarySectionInfo>),
        (status = 400, description = "Plex is not configured"),
        (status = 502, description = "Plex is unreachable")
    )
)]
pub async fn get_plex_libraries(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<Vec<PlexLibrarySectionInfo>> {
    settings
        .service()
        .plex_libraries()
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted Last.fm key pair (a masked value tests the stored one).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/lastfm/verify",
    request_body = LastFmSettings,
    responses((status = 200, description = "Verify verdict", body = VerifyConnectionResponse))
)]
pub async fn verify_lastfm(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<LastFmSettings>>,
) -> JsonResult<VerifyConnectionResponse> {
    settings
        .service()
        .verify_lastfm(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted YouTube key (a masked key tests the stored one).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/youtube/verify",
    request_body = YouTubeConnection,
    responses((status = 200, description = "Verify verdict", body = VerifyConnectionResponse))
)]
pub async fn verify_youtube(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<YouTubeConnection>>,
) -> JsonResult<VerifyConnectionResponse> {
    settings
        .service()
        .verify_youtube(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted key of one live-events source (a masked key tests
/// the stored one).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/events/test/{source}",
    params(("source" = EventSource, Path, description = "Events source")),
    request_body = EventsSettings,
    responses((status = 200, description = "Verify verdict", body = VerifyConnectionResponse))
)]
pub async fn test_events_source(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    Path(source): Path<String>,
    ValidJson(body): ValidJson<Masked<EventsSettings>>,
) -> JsonResult<VerifyConnectionResponse> {
    let source = source
        .parse::<EventSource>()
        .map_err(|()| ApiError::invalid_input("Unknown live events source."))?;
    settings
        .service()
        .verify_events_source(source, body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted OIDC issuer (fetches its discovery document).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/oidc/verify",
    request_body = OidcConnection,
    responses((status = 200, description = "Verify verdict", body = VerifyConnectionResponse))
)]
pub async fn verify_oidc(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<OidcConnection>>,
) -> JsonResult<VerifyConnectionResponse> {
    settings
        .service()
        .verify_oidc(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted slskd values (a masked key tests the stored one).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/download-client/test",
    request_body = SlskdConnection,
    responses((status = 200, description = "Verify verdict", body = TestConnectionResponse))
)]
pub async fn test_slskd(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<SlskdConnection>>,
) -> JsonResult<TestConnectionResponse> {
    settings
        .service()
        .verify_slskd(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read the SABnzbd connection (key masked unless unset).
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/download-clients/sabnzbd",
    responses((status = 200, description = "SABnzbd connection", body = SabnzbdConnection))
)]
pub async fn get_sabnzbd(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<Masked<SabnzbdConnection>> {
    settings
        .service()
        .get_sabnzbd()
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the SABnzbd connection (a masked key keeps the stored one).
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/download-clients/sabnzbd",
    request_body = SabnzbdConnection,
    responses((status = 200, description = "Saved connection", body = SabnzbdConnection))
)]
pub async fn put_sabnzbd(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<SabnzbdConnection>>,
) -> JsonResult<Masked<SabnzbdConnection>> {
    settings
        .service()
        .save_sabnzbd(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted SABnzbd values (a masked key tests the stored
/// one). The submitted downloads mount is diagnosed, not the stored one.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/download-clients/sabnzbd/test",
    request_body = SabnzbdConnection,
    responses((status = 200, description = "Verify verdict", body = UsenetClientTestResponse))
)]
pub async fn test_sabnzbd(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<SabnzbdConnection>>,
) -> JsonResult<UsenetClientTestResponse> {
    settings
        .service()
        .verify_sabnzbd(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Check the submitted Deemix values: whether Deemix answers, its Deezer
/// sign-in and the quality that gives, and what to change. The saved
/// address is read on the session DroppedNeedle keeps with Deemix; another
/// address on a new one. Nothing signs in.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/download-clients/deemix/test",
    request_body = DeemixConnection,
    responses((status = 200, description = "Deemix check", body = DeemixStatusResponse))
)]
pub async fn test_deemix(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<DeemixConnection>,
) -> JsonResult<DeemixStatusResponse> {
    settings
        .service()
        .verify_deemix(body, settings.deemix())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read the NZBGet connection (password masked unless unset).
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/download-clients/nzbget",
    responses((status = 200, description = "NZBGet connection", body = NzbgetConnection))
)]
pub async fn get_nzbget(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<Masked<NzbgetConnection>> {
    settings
        .service()
        .get_nzbget()
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the NZBGet connection (a masked password keeps the stored one).
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/download-clients/nzbget",
    request_body = NzbgetConnection,
    responses((status = 200, description = "Saved connection", body = NzbgetConnection))
)]
pub async fn put_nzbget(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<NzbgetConnection>>,
) -> JsonResult<Masked<NzbgetConnection>> {
    settings
        .service()
        .save_nzbget(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted NZBGet values (a masked password tests the stored
/// one). The submitted downloads mount is diagnosed, not the stored one.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/download-clients/nzbget/test",
    request_body = NzbgetConnection,
    responses((status = 200, description = "Verify verdict", body = UsenetClientTestResponse))
)]
pub async fn test_nzbget(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<NzbgetConnection>>,
) -> JsonResult<UsenetClientTestResponse> {
    settings
        .service()
        .verify_nzbget(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Test the submitted Prowlarr values (a masked key tests the stored one).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/prowlarr/test",
    request_body = ProwlarrConnection,
    responses((status = 200, description = "Verify verdict", body = ProwlarrTestResponse))
)]
pub async fn test_prowlarr(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<ProwlarrConnection>>,
) -> JsonResult<ProwlarrTestResponse> {
    settings
        .service()
        .verify_prowlarr(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

// --- download policy --------------------------------------------------------------

/// Read the acquisition policy plus its recipe verdict.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/download-clients/policy",
    responses((status = 200, description = "Acquisition policy", body = DownloadPolicyView))
)]
pub async fn get_policy(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<DownloadPolicyView> {
    Ok(Json(settings.service().get_policy()?))
}

/// Save the acquisition policy. Read-only verdict fields in the body are
/// ignored.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/download-clients/policy",
    request_body = DownloadPolicy,
    responses((status = 200, description = "Saved policy", body = DownloadPolicyView))
)]
pub async fn put_policy(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<DownloadPolicy>,
) -> JsonResult<DownloadPolicyView> {
    Ok(Json(settings.service().save_policy(body).await?))
}

// --- indexers ---------------------------------------------------------------------

/// List the configured Newznab indexers (keys masked unless unset).
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/indexers",
    responses((status = 200, description = "Configured indexers", body = Vec<NewznabIndexer>))
)]
pub async fn list_indexers(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<Vec<Masked<NewznabIndexer>>> {
    settings
        .service()
        .list_indexers()
        .map(Json)
        .map_err(ApiError::from)
}

/// Save one indexer (create when the id is blank, else update).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/indexers",
    request_body = NewznabIndexer,
    responses((status = 200, description = "Saved indexer id", body = IndexerSavedResponse))
)]
pub async fn create_indexer(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<NewznabIndexer>>,
) -> JsonResult<IndexerSavedResponse> {
    settings
        .service()
        .save_indexer(body, None)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Save one indexer; the path id wins over the body id.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/indexers/{id}",
    params(("id" = String, Path, description = "Indexer id")),
    request_body = NewznabIndexer,
    responses((status = 200, description = "Saved indexer id", body = IndexerSavedResponse))
)]
pub async fn update_indexer(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    Path(id): Path<String>,
    ValidJson(body): ValidJson<Masked<NewznabIndexer>>,
) -> JsonResult<IndexerSavedResponse> {
    settings
        .service()
        .save_indexer(body, Some(id))
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Delete one indexer. Unknown ids are a silent no-op.
#[utoipa::path(
    delete,
    tag = "settings",
    path = "/api/v3/settings/indexers/{id}",
    params(("id" = String, Path, description = "Indexer id")),
    responses((status = 200, description = "Deleted", body = OperationResult))
)]
pub async fn delete_indexer(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    Path(id): Path<String>,
) -> JsonResult<OperationResult> {
    settings.service().delete_indexer(&id).await?;
    Ok(Json(OperationResult { success: true }))
}

/// Persist a dragged-card priority order.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/indexers/reorder",
    request_body = IndexerReorderRequest,
    responses((status = 200, description = "Reordered", body = OperationResult))
)]
pub async fn reorder_indexers(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<IndexerReorderRequest>,
) -> JsonResult<OperationResult> {
    settings
        .service()
        .reorder_indexers(body.ordered_ids)
        .await?;
    Ok(Json(OperationResult { success: true }))
}

/// Test one indexer's caps with the submitted URL and key (a masked key
/// tests the stored one).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/indexers/test",
    request_body = NewznabIndexer,
    responses((status = 200, description = "Caps verdict", body = IndexerTestResponse))
)]
pub async fn test_indexer(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Masked<NewznabIndexer>>,
) -> JsonResult<IndexerTestResponse> {
    settings
        .service()
        .verify_indexer(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

// --- musicbrainz + brainzmash -------------------------------------------------------

/// Read the settled MusicBrainz connection plus the transient pending echo.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/musicbrainz",
    responses((status = 200, description = "MusicBrainz settings", body = MusicBrainzSettingsView))
)]
pub async fn get_musicbrainz(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<MusicBrainzSettingsView> {
    settings.lifecycle().get().map(Json).map_err(ApiError::from)
}

/// Persist one normalized source change (BrainzMash moves through the
/// consent-bound flow, never a direct update).
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/musicbrainz",
    request_body = MusicBrainzSettingsUpdate,
    responses((status = 200, description = "Saved settings", body = MusicBrainzSettingsView))
)]
pub async fn put_musicbrainz(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<MusicBrainzSettingsUpdate>,
) -> JsonResult<MusicBrainzSettingsView> {
    settings
        .lifecycle()
        .save_update(&body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Stage a BrainzMash proposal without probing upstream.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/musicbrainz/brainzmash/stage",
    responses((status = 200, description = "Staged settings", body = MusicBrainzSettingsView))
)]
pub async fn stage_brainzmash(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<MusicBrainzSettingsView> {
    settings
        .lifecycle()
        .stage()
        .await
        .map(|(view, _)| Json(view))
        .map_err(ApiError::from)
}

/// Record consent for the exact staged proposal. A stale proposal or
/// an outdated disclosure is a 409.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/musicbrainz/brainzmash/consent",
    request_body = MusicBrainzBindingRequest,
    responses(
        (status = 200, description = "Consented settings", body = MusicBrainzSettingsView),
        (status = 409, description = "Proposal is stale or outdated")
    )
)]
pub async fn consent_brainzmash(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<MusicBrainzBindingRequest>,
) -> JsonResult<MusicBrainzSettingsView> {
    settings
        .lifecycle()
        .consent(&body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Verify a BrainzMash binding or probe a plain tier. A failed probe is
/// a 502; alternative probes are a 409 while BrainzMash is active.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/musicbrainz/verify",
    request_body = MusicBrainzVerifyRequest,
    responses(
        (status = 200, description = "Verified settings", body = MusicBrainzSettingsView),
        (status = 409, description = "Proposal is stale, or BrainzMash is active"),
        (status = 502, description = "Probe failed"),
        (status = 503, description = "MusicBrainz is down (PROVIDER_UNAVAILABLE, with retry_after when known)")
    )
)]
pub async fn verify_musicbrainz(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<MusicBrainzVerifyRequest>,
) -> JsonResult<MusicBrainzSettingsView> {
    settings
        .lifecycle()
        .verify(settings.service().probes(), &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Promote the exact verified proposal to the active binding.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/musicbrainz/activate",
    request_body = MusicBrainzBindingRequest,
    responses(
        (status = 200, description = "Activated settings", body = MusicBrainzSettingsView),
        (status = 409, description = "Proposal is stale, unconsented, or unverified")
    )
)]
pub async fn activate_brainzmash(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<MusicBrainzBindingRequest>,
) -> JsonResult<MusicBrainzSettingsView> {
    settings
        .lifecycle()
        .activate(&body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

// --- library management -------------------------------------------------------------

/// Read the Library Management settings with their revision.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/library-management",
    responses((status = 200, description = "Library Management settings", body = LibraryManagementSettingsResponse))
)]
pub async fn get_library_management(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<LibraryManagementSettingsResponse> {
    let response = settings
        .management(|service| service.get_settings())
        .await?;
    Ok(Json(settings.with_bin_warning(response).await))
}

/// Save the Library Management settings under CAS. Giving an automatic
/// root new write scope needs a current confirmed dry run.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/library-management",
    request_body = LibraryManagementSaveRequest,
    responses(
        (status = 200, description = "Saved settings", body = LibraryManagementSettingsResponse),
        (status = 400, description = "Invalid settings, or a dry run is required"),
        (status = 409, description = "Expected revision is stale")
    )
)]
pub async fn put_library_management(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryManagementSaveRequest>,
) -> JsonResult<LibraryManagementSettingsResponse> {
    let response = settings
        .management(move |service| {
            service.save_settings(body.settings, &body.expected_settings_revision)
        })
        .await?;
    Ok(Json(settings.with_bin_warning(response).await))
}

/// Dry-run activation health for the active automatic roots.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/library-management/activation-health",
    responses((status = 200, description = "Activation health", body = ActivationHealth))
)]
pub async fn get_library_management_activation_health(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
) -> JsonResult<ActivationHealth> {
    settings
        .management(|service| service.activation_health())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Classify a candidate without saving it.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library-management/impact",
    request_body = LibraryManagementSettingsImpactRequest,
    responses((status = 200, description = "Change impact", body = ChangeImpact))
)]
pub async fn preview_library_management_impact(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryManagementSettingsImpactRequest>,
) -> JsonResult<ChangeImpact> {
    settings
        .management(move |service| {
            service.preview_impact(body.settings, body.expected_settings_revision.as_deref())
        })
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Validate a candidate: the same check and verdict as the impact
/// preview (v2 serves both paths).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library-management/validate",
    request_body = LibraryManagementSettingsImpactRequest,
    responses((status = 200, description = "Change impact", body = ChangeImpact))
)]
pub async fn validate_library_management(
    State(settings): State<SettingsSetup>,
    caller: Admin,
    ValidJson(body): ValidJson<LibraryManagementSettingsImpactRequest>,
) -> JsonResult<ChangeImpact> {
    preview_library_management_impact(State(settings), caller, ValidJson(body)).await
}

/// Copy one profile under a new name.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library-management/profiles/{profile_id}/copy",
    params(("profile_id" = String, Path, description = "Profile id")),
    request_body = LibraryManagementProfileCopyRequest,
    responses((status = 200, description = "Copied profile", body = LibraryManagementProfileMutationResponse))
)]
pub async fn copy_library_management_profile(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    Path(profile_id): Path<String>,
    ValidJson(body): ValidJson<LibraryManagementProfileCopyRequest>,
) -> JsonResult<LibraryManagementProfileMutationResponse> {
    settings
        .management(move |service| {
            service.copy_profile(&profile_id, &body.name, &body.expected_settings_revision)
        })
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Delete one custom profile that is neither the default nor assigned.
#[utoipa::path(
    delete,
    tag = "settings",
    path = "/api/v3/settings/library-management/profiles/{profile_id}",
    params(("profile_id" = String, Path, description = "Profile id")),
    request_body = LibraryManagementProfileDeleteRequest,
    responses((status = 200, description = "Settings after the delete", body = LibraryManagementSettingsResponse))
)]
pub async fn delete_library_management_profile(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    Path(profile_id): Path<String>,
    ValidJson(body): ValidJson<LibraryManagementProfileDeleteRequest>,
) -> JsonResult<LibraryManagementSettingsResponse> {
    settings
        .management(move |service| {
            service.delete_profile(&profile_id, &body.expected_settings_revision)
        })
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Which groups of a preset-tracking profile differ from the preset.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/library-management/profiles/{profile_id}/preset-diff",
    params(("profile_id" = String, Path, description = "Profile id")),
    responses((status = 200, description = "Preset diff", body = PresetDiff))
)]
pub async fn get_library_management_preset_diff(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    Path(profile_id): Path<String>,
) -> JsonResult<PresetDiff> {
    settings
        .management(move |service| service.preset_diff(&profile_id))
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Export one profile as a share bundle.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library-management/profiles/{profile_id}/export",
    params(("profile_id" = String, Path, description = "Profile id")),
    request_body = LibraryManagementProfileExportRequest,
    responses((status = 200, description = "Share bundle", body = LibraryManagementProfileExportResponse))
)]
pub async fn export_library_management_profile(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    Path(profile_id): Path<String>,
    ValidJson(body): ValidJson<LibraryManagementProfileExportRequest>,
) -> JsonResult<LibraryManagementProfileExportResponse> {
    settings
        .management(move |service| {
            service.export_profile(&profile_id, &body.expected_settings_revision)
        })
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Preview importing a shared profile (document or share code).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library-management/profile-imports/preview",
    request_body = LibraryManagementProfileImportPreviewRequest,
    responses((status = 200, description = "Import preview", body = LibraryManagementProfileImportPreviewResponse))
)]
pub async fn preview_library_management_profile_import(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryManagementProfileImportPreviewRequest>,
) -> JsonResult<LibraryManagementProfileImportPreviewResponse> {
    settings
        .management(move |service| {
            service.preview_profile_import(&body.content, &body.expected_settings_revision)
        })
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Import a reviewed shared profile.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library-management/profile-imports",
    request_body = LibraryManagementProfileImportRequest,
    responses(
        (status = 200, description = "Imported profile", body = LibraryManagementProfileImportResponse),
        (status = 409, description = "Settings or the bundle changed since review")
    )
)]
pub async fn import_library_management_profile(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryManagementProfileImportRequest>,
) -> JsonResult<LibraryManagementProfileImportResponse> {
    settings
        .management(move |service| {
            service.import_profile(
                &body.content,
                &body.reviewed_bundle_hash,
                &body.name,
                &body.expected_settings_revision,
            )
        })
        .await
        .map(Json)
        .map_err(ApiError::from)
}

// --- section prefs (per-user) ------------------------------------------------------

/// Read the caller's section visibility prefs (Discover and the sidebar).
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/me/section-prefs",
    responses((status = 200, description = "Section prefs", body = SectionPrefsResponse))
)]
pub async fn get_section_prefs(
    State(settings): State<SettingsSetup>,
    User(caller): User,
) -> JsonResult<SectionPrefsResponse> {
    let masters = section_masters(&settings)?;
    super::section_prefs::full_response(settings.prefs(), caller.user_id(), masters)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Replace one page of the caller's section prefs. Unknown pages and
/// unknown keys are a 400; only the updated page is returned.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/me/section-prefs",
    request_body = SectionPrefsUpdate,
    responses(
        (status = 200, description = "Updated page", body = SectionPrefsResponse)
    )
)]
pub async fn put_section_prefs(
    State(settings): State<SettingsSetup>,
    User(caller): User,
    ValidJson(body): ValidJson<SectionPrefsUpdate>,
) -> JsonResult<SectionPrefsResponse> {
    let masters = section_masters(&settings)?;
    let items =
        super::section_prefs::save_page(settings.prefs(), caller.user_id(), &body, masters).await?;
    Ok(Json(SectionPrefsResponse {
        pages: BTreeMap::from([(body.page.as_str().to_owned(), items)]),
    }))
}

/// The admin switches behind section availability. A ListenBrainz or
/// sound analysis section that does not read counts as off.
fn section_masters(settings: &SettingsSetup) -> Result<super::section_prefs::Masters, ApiError> {
    let service = settings.service();
    Ok(super::section_prefs::Masters {
        listenbrainz: listenbrainz_reads_on(&service.store.live()),
        sound_analysis: service
            .store
            .live::<SoundAnalysisSettings>()
            .read()
            .is_some_and(|settings| settings.sound_analysis_enabled),
    })
}
