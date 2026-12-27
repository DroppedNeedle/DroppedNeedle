//! Settings handlers for acquisition sources, download clients, download
//! policy, Newznab indexers, and MusicBrainz / BrainzMash lifecycle routes.

use axum::{
    Json,
    extract::{Path, State},
};

use super::super::models::{
    DownloadPolicyView, IndexerReorderRequest, IndexerSavedResponse, IndexerTestResponse,
    MusicBrainzBindingRequest, MusicBrainzSettingsUpdate, MusicBrainzSettingsView,
    MusicBrainzVerifyRequest, OperationResult, ProwlarrTestResponse, SourcePriorityOrder,
    TestConnectionResponse, UsenetClientTestResponse, UsenetSearchBackend,
};
use super::super::wiring::SettingsSetup;
use super::JsonResult;
use droppedneedle_acquire::imports::health::DeemixStatusResponse;
use droppedneedle_auth::Admin;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::runtime_config::Masked;
use droppedneedle_kernel::runtime_config::secret_sections::{
    NewznabIndexer, NzbgetConnection, ProwlarrConnection, SabnzbdConnection, SlskdConnection,
};
use droppedneedle_kernel::runtime_config::sections::{DeemixConnection, DownloadPolicy};

// --- source choices ---------------------------------------------------------------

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

// --- download clients -------------------------------------------------------------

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
