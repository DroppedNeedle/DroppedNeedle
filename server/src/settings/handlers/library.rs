//! Settings handlers for library folders/policy, script previews, restorable
//! and removed roots, and Library Management settings and profiles.

use axum::{
    Json,
    extract::{Path, State},
};

use super::super::models::{
    DropRemovedRootTracksRequest, DropRemovedRootTracksResponse,
    LibraryManagementProfileCopyRequest, LibraryManagementProfileDeleteRequest,
    LibraryManagementProfileExportRequest, LibraryManagementProfileImportPreviewRequest,
    LibraryManagementProfileImportRequest, LibraryManagementSaveRequest,
    LibraryManagementSettingsImpactRequest, LibraryPolicyApplyRequest, LibraryPolicyImpactRequest,
    LibraryRemovedRootsResponse, LibraryRestorableRootsResponse, LibraryRestoreRootsRequest,
    LibrarySettingsSaveRequest,
};
use super::super::wiring::SettingsSetup;
use super::JsonResult;
use droppedneedle_auth::Admin;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_library::management::script_preview::{
    self, NamingRulesPreviewRequest, NamingRulesPreviewResponse, ScriptPreviewRequest,
    ScriptPreviewResponse,
};
use droppedneedle_library::management::settings::{ActivationHealth, ChangeImpact, PresetDiff};
use droppedneedle_library::settings_models::{
    LibraryManagementDriftResponse, LibraryManagementProfileExportResponse,
    LibraryManagementProfileImportPreviewResponse, LibraryManagementProfileImportResponse,
    LibraryManagementProfileMutationResponse, LibraryManagementSettingsResponse,
    LibraryPolicyApplyPreviewResponse, LibraryPolicyImpactResponse, LibraryPolicyTreeResponse,
    LibrarySettingsResponse,
};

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

/// Classify per-root automatic write-scope drift for an unsaved candidate
/// without probing library folders on disk or saving anything.
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/library-management/classify-drift",
    request_body = LibraryManagementSettingsImpactRequest,
    responses(
        (status = 200, description = "Per-root drift classification", body = LibraryManagementDriftResponse),
        (status = 400, description = "Candidate settings are invalid")
    )
)]
pub async fn classify_library_management_drift(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LibraryManagementSettingsImpactRequest>,
) -> JsonResult<LibraryManagementDriftResponse> {
    settings
        .management(move |service| {
            service.classify_drift(body.settings, body.expected_settings_revision.as_deref())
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
