//! Settings handlers for scan schedule, HIBP and remote connection verify
//! probes, and per-user section visibility preferences.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, State},
};

use super::super::models::{
    JellyfinVerifyResponse, LibraryScanScheduleResponse, PlexLibrarySectionInfo,
    PlexVerifyResponse, SectionPrefsResponse, SectionPrefsUpdate, UnheldSongsPreviewQuery,
    UnheldSongsPreviewResponse, VerifyConnectionResponse,
};
use super::super::section_prefs;
use super::super::wiring::SettingsSetup;
use super::JsonResult;
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::runtime_config::Masked;
use droppedneedle_kernel::runtime_config::secret_sections::{
    AdvancedSettings, EventSource, EventsSettings, JellyfinConnection, LastFmSettings,
    NavidromeConnection, OidcConnection, PlexConnection, YouTubeConnection,
};
use droppedneedle_kernel::runtime_config::sections::{
    LibraryManagement, LibraryScanSchedule, SecuritySettings, SoundAnalysisSettings, check_range,
    listenbrainz_reads_on,
};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;

// --- retention preview ------------------------------------------------------------

/// Read-only dry-run preview of songs nobody holds anymore, for the Retention
/// settings card and its confirmation dialog before enabling or shortening the
/// grace period.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/retention/unheld-preview",
    params(UnheldSongsPreviewQuery),
    responses(
        (status = 200, description = "Dry-run counts of unheld and due songs", body = UnheldSongsPreviewResponse),
        (status = 400, description = "Grace period days out of range (1..=3650)")
    )
)]
pub async fn preview_unheld_songs(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidQuery(query): ValidQuery<UnheldSongsPreviewQuery>,
) -> JsonResult<UnheldSongsPreviewResponse> {
    let (tracking_active, default_days) = match settings.service().get_masked::<AdvancedSettings>()
    {
        Ok(stored) => (
            stored.unheld_songs_auto_recycle_enabled,
            stored.unheld_songs_retention_days,
        ),
        Err(_) => (false, 30),
    };
    let days = query.days.unwrap_or(default_days);
    check_range(
        "advanced_settings",
        "unheld_songs_retention_days",
        days,
        1,
        3650,
    )
    .map_err(|err| ApiError::from(SettingsError::from_config(err)))?;
    let now_secs = settings.clock().now_unix();
    let preview = droppedneedle_acquire::flows::unheld::preview_unheld(
        settings.db(),
        now_secs,
        days,
        tracking_active,
    )
    .await
    .map_err(|error| ApiError::internal(format_args!("unheld songs preview failed: {error}")))?;
    let recycle_bin_retention_days = settings
        .service()
        .get::<LibraryManagement>()
        .ok()
        .map(|management| management.recycle_retention_days);
    Ok(Json(UnheldSongsPreviewResponse {
        tracking_active,
        days,
        unheld_tracks: preview.unheld_tracks,
        unheld_albums: preview.unheld_albums,
        unheld_bytes: preview.unheld_bytes,
        due_now_tracks: preview.due_now_tracks,
        due_now_bytes: preview.due_now_bytes,
        whole_library_users: preview.whole_library_users,
        recycle_bin_retention_days,
    }))
}

// --- schedule & security ----------------------------------------------------------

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
    section_prefs::full_response(settings.prefs(), caller.user_id(), masters)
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
        section_prefs::save_page(settings.prefs(), caller.user_id(), &body, masters).await?;
    Ok(Json(SectionPrefsResponse {
        pages: BTreeMap::from([(body.page.as_str().to_owned(), items)]),
    }))
}

/// The admin switches behind section availability. A ListenBrainz or
/// sound analysis section that does not read counts as off.
fn section_masters(settings: &SettingsSetup) -> Result<section_prefs::Masters, ApiError> {
    let service = settings.service();
    Ok(section_prefs::Masters {
        listenbrainz: listenbrainz_reads_on(&service.store.live()),
        sound_analysis: service
            .store
            .live::<SoundAnalysisSettings>()
            .read()
            .is_some_and(|settings| settings.sound_analysis_enabled),
    })
}
