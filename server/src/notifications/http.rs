//! Thin HTTP handlers for `/api/v3/settings/notifications*`,
//! `/api/v3/admin/notifications*`, and `/api/v3/me/notifications*`.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::http_client::header_safe_token;
use droppedneedle_kernel::runtime_config::mask::{SaveResolution, resolve_on_save};
use droppedneedle_kernel::runtime_config::secret_sections::NotificationSettings;
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use droppedneedle_kernel::runtime_config::{
    KeepMode, Masked, ORIGIN_CHANGED_REASON, Section, TargetOrigin,
};
use serde_json::json;

use crate::settings::wiring::SettingsSetup;

use super::store::ntfy_host_changed;
use super::wiring::NotificationsSetup;
use super::{
    AdminTargetInput, AdminTargetView, AdminTargetsResponse, MAX_ADMIN_TARGETS, NotificationError,
    NotificationSettingsSaved, NotificationTestOutcome, PutUserTargetRequest,
    TestNtfyServerRequest, UserEventsView, UserNotificationsView, UserTargetKind, UserTestResponse,
};

/// Notifications are globally disabled in Settings.
pub const NOTIFICATIONS_DISABLED: &str = "NOTIFICATIONS_DISABLED";
/// User has no configured notification destinations yet.
pub const NO_NOTIFICATION_TARGETS: &str = "NO_NOTIFICATION_TARGETS";
/// Admin notification target cap reached.
pub const NOTIFICATION_TARGET_LIMIT: &str = "NOTIFICATION_TARGET_LIMIT";

impl From<NotificationError> for ApiError {
    fn from(error: NotificationError) -> Self {
        match error {
            NotificationError::InvalidField { field, reason } => ApiError::invalid_input(&reason)
                .with_details(json!({ "field": field, "reason": reason })),
            NotificationError::InvalidInput(msg) => ApiError::invalid_input(msg),
            NotificationError::NotFound => ApiError::not_found(),
            NotificationError::NotificationsDisabled => ApiError::new(
                StatusCode::CONFLICT,
                NOTIFICATIONS_DISABLED,
                "Notifications are turned off in Settings.",
            ),
            NotificationError::NoTargetsConfigured => ApiError::new(
                StatusCode::CONFLICT,
                NO_NOTIFICATION_TARGETS,
                "Add an ntfy topic or Discord webhook first.",
            ),
            NotificationError::Conflict(msg) => ApiError::conflict(msg),
            NotificationError::LimitReached { max } => ApiError::new(
                StatusCode::BAD_REQUEST,
                NOTIFICATION_TARGET_LIMIT,
                format!("At most {max} admin notification targets may be configured."),
            )
            .with_details(json!({ "max": max })),
            NotificationError::SettingsUnreadable(cause) => {
                ApiError::unavailable(Unavailable::ServerBusy, cause)
            }
            NotificationError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
            NotificationError::Internal(cause) => ApiError::internal(cause),
        }
    }
}

/// Read the instance-wide notification settings (secrets masked).
#[utoipa::path(
    get,
    tag = "notifications",
    path = "/api/v3/settings/notifications",
    responses(
        (status = 200, description = "Notification settings", body = NotificationSettings),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn get_notification_settings(
    State((_setup, settings)): State<(NotificationsSetup, SettingsSetup)>,
    _admin: Admin,
) -> Result<Json<Masked<NotificationSettings>>, ApiError> {
    let section = settings.service().get_masked::<NotificationSettings>()?;
    Ok(Json(section))
}

/// Save instance-wide notification settings with fail-closed `ntfy_server`
/// host-change handling (refuses masked tokens on origin change before mutating
/// state; on explicit token clear/replacement, pauses user ntfy targets, deletes
/// pending ntfy outbox rows, and cancels queued ntfy jobs).
#[utoipa::path(
    put,
    tag = "notifications",
    path = "/api/v3/settings/notifications",
    request_body = NotificationSettings,
    responses(
        (status = 200, description = "Saved notification settings", body = NotificationSettingsSaved),
        (status = 400, description = "Invalid ntfy server address or access token"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn put_notification_settings(
    State((setup, settings)): State<(NotificationsSetup, SettingsSetup)>,
    _admin: Admin,
    ValidJson(incoming): ValidJson<Masked<NotificationSettings>>,
) -> Result<Json<NotificationSettingsSaved>, ApiError> {
    // Step 1: Read old origin and token presence via Live handle; treat unreadable as fail-closed.
    let current = setup.store().current_ntfy_origin_state();

    // Step 2: Validate proposed NotificationSettings, token safety, and origin binding
    // BEFORE pausing user targets or sweeping the outbox.
    let mut host_changed = false;
    let prepared = incoming.try_map(|mut body| -> Result<NotificationSettings, ApiError> {
        body.validate()
            .map_err(|e| ApiError::from(SettingsError::from_config(e)))?;
        body.normalize();

        let old_server = current.as_ref().map(|(server, _)| server.as_str());
        host_changed = ntfy_host_changed(old_server, &body.ntfy_server);

        match resolve_on_save(body.ntfy_token.expose(), true) {
            SaveResolution::KeepStored => match &current {
                None => {
                    return Err(ApiError::from(NotificationError::InvalidField {
                        field: "ntfy_token",
                        reason: ORIGIN_CHANGED_REASON.to_owned(),
                    }));
                }
                Some((stored_server, true)) => {
                    TargetOrigin::check_masked_keep(
                        stored_server,
                        &body.ntfy_server,
                        KeepMode::Save,
                    )
                    .map_err(|reason| {
                        ApiError::from(NotificationError::InvalidField {
                            field: "ntfy_token",
                            reason: reason.to_owned(),
                        })
                    })?;
                }
                Some((_, false)) => {}
            },
            SaveResolution::StoreNew(raw_token) => {
                if !raw_token.is_empty() && !header_safe_token(&raw_token) {
                    return Err(ApiError::from(NotificationError::InvalidField {
                        field: "ntfy_token",
                        reason: "The ntfy access token must contain only printable ASCII characters without spaces or line breaks.".to_owned(),
                    }));
                }
            }
        }
        Ok(body)
    })?;

    // Step 3: On host change, pause user ntfy targets, clear ntfy outbox, and cancel ntfy jobs.
    let paused_user_ntfy_count = if host_changed {
        setup.store().pause_and_sweep_ntfy_on_host_change().await?
    } else {
        0
    };

    // Step 4: Commit ConfigStore save through SettingsService.
    let saved = settings.service().save_masked(prepared).await?;

    // Step 5: Post-save cleanup of any TOCTOU ntfy outbox rows/jobs, clear ntfy rests, refresh mask.
    if host_changed {
        let saved_at_ms = setup.store().clock().now_ms();
        setup.store().post_save_ntfy_cleanup(saved_at_ms).await?;
        setup.deliverer().forget_ntfy_rests();
    }
    setup.store().refresh_mask().await;

    Ok(Json(NotificationSettingsSaved {
        settings: saved.into_inner(),
        paused_user_ntfy_count,
    }))
}

/// Probe a candidate or saved ntfy server configuration (works even while globally off).
#[utoipa::path(
    post,
    tag = "notifications",
    path = "/api/v3/settings/notifications/test",
    request_body = TestNtfyServerRequest,
    responses(
        (status = 200, description = "Live ntfy probe outcome", body = NotificationTestOutcome),
        (status = 400, description = "Invalid ntfy server, topic, or token"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 429, description = "Rate limited"),
    )
)]
pub async fn test_notification_ntfy_server(
    State(setup): State<NotificationsSetup>,
    _admin: Admin,
    ValidJson(body): ValidJson<TestNtfyServerRequest>,
) -> Result<Json<NotificationTestOutcome>, ApiError> {
    let outcome = setup.deliverer().test_ntfy_server(body).await?;
    Ok(Json(outcome))
}

/// List all admin notification targets (secrets masked).
#[utoipa::path(
    get,
    tag = "notifications",
    path = "/api/v3/admin/notifications",
    responses(
        (status = 200, description = "Admin notification targets", body = AdminTargetsResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn list_admin_notifications(
    State(setup): State<NotificationsSetup>,
    _admin: Admin,
) -> Result<Json<AdminTargetsResponse>, ApiError> {
    let targets = setup.store().list_admin_targets().await?;
    Ok(Json(AdminTargetsResponse {
        targets,
        max_targets: MAX_ADMIN_TARGETS,
    }))
}

/// Create one named admin notification target (up to 10).
#[utoipa::path(
    post,
    tag = "notifications",
    path = "/api/v3/admin/notifications",
    request_body = AdminTargetInput,
    responses(
        (status = 201, description = "Admin notification target created", body = AdminTargetView),
        (status = 400, description = "Invalid target configuration or limit reached"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn create_admin_notification(
    State(setup): State<NotificationsSetup>,
    _admin: Admin,
    ValidJson(body): ValidJson<AdminTargetInput>,
) -> Result<(StatusCode, Json<AdminTargetView>), ApiError> {
    let created = setup.store().create_admin_target(body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// Update one named admin notification target (mask-means-keep for URL and signing secret).
#[utoipa::path(
    put,
    tag = "notifications",
    path = "/api/v3/admin/notifications/{id}",
    params(("id" = String, Path, description = "Admin notification target id")),
    request_body = AdminTargetInput,
    responses(
        (status = 200, description = "Admin notification target updated", body = AdminTargetView),
        (status = 400, description = "Invalid target configuration"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Target not found"),
    )
)]
pub async fn update_admin_notification(
    State(setup): State<NotificationsSetup>,
    _admin: Admin,
    Path(id): Path<String>,
    ValidJson(body): ValidJson<AdminTargetInput>,
) -> Result<Json<AdminTargetView>, ApiError> {
    let updated = setup.store().update_admin_target(&id, body).await?;
    setup.deliverer().forget_target_rest(&id);
    Ok(Json(updated))
}

/// Delete one named admin notification target and cancel queued deliveries.
#[utoipa::path(
    delete,
    tag = "notifications",
    path = "/api/v3/admin/notifications/{id}",
    params(("id" = String, Path, description = "Admin notification target id")),
    responses(
        (status = 204, description = "Admin notification target deleted"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Target not found"),
    )
)]
pub async fn delete_admin_notification(
    State(setup): State<NotificationsSetup>,
    _admin: Admin,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    setup.store().delete_admin_target(&id).await?;
    setup.deliverer().forget_target_rest(&id);
    Ok(StatusCode::NO_CONTENT)
}

/// Send a live test notification to one admin target (works even while globally off).
#[utoipa::path(
    post,
    tag = "notifications",
    path = "/api/v3/admin/notifications/test/{id}",
    params(("id" = String, Path, description = "Admin notification target id")),
    responses(
        (status = 200, description = "Live test outcome", body = NotificationTestOutcome),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Target not found"),
        (status = 429, description = "Rate limited"),
    )
)]
pub async fn test_admin_notification(
    State(setup): State<NotificationsSetup>,
    _admin: Admin,
    Path(id): Path<String>,
) -> Result<Json<NotificationTestOutcome>, ApiError> {
    let outcome = setup.deliverer().test_admin_target(&id).await?;
    Ok(Json(outcome))
}

/// Read the signed-in user's personal notification destinations, event switches, and health.
#[utoipa::path(
    get,
    tag = "notifications",
    path = "/api/v3/me/notifications",
    responses(
        (status = 200, description = "Caller notification settings and delivery health", body = UserNotificationsView),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn get_my_notifications(
    State(setup): State<NotificationsSetup>,
    user: User,
) -> Result<Json<UserNotificationsView>, ApiError> {
    let view = setup.store().get_user_view(user.0.user_id()).await?;
    Ok(Json(view))
}

/// Save or clear the signed-in user's personal `ntfy` topic or `discord` webhook.
#[utoipa::path(
    put,
    tag = "notifications",
    path = "/api/v3/me/notifications/targets/{kind}",
    params(("kind" = UserTargetKind, Path, description = "Personal channel kind (ntfy or discord)")),
    request_body = PutUserTargetRequest,
    responses(
        (status = 200, description = "Updated caller notification settings", body = UserNotificationsView),
        (status = 400, description = "Invalid topic or Discord webhook URL"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn put_my_notification_target(
    State(setup): State<NotificationsSetup>,
    user: User,
    Path(kind): Path<UserTargetKind>,
    ValidJson(body): ValidJson<PutUserTargetRequest>,
) -> Result<Json<UserNotificationsView>, ApiError> {
    let (view, target_id) = setup
        .store()
        .put_user_target(user.0.user_id(), kind, body)
        .await?;
    if let Some(id) = target_id {
        setup.deliverer().forget_target_rest(&id);
    }
    Ok(Json(view))
}

/// Instant-save the signed-in user's 5 personal event switches across their configured targets.
#[utoipa::path(
    patch,
    tag = "notifications",
    path = "/api/v3/me/notifications/events",
    request_body = UserEventsView,
    responses(
        (status = 200, description = "Updated caller notification settings", body = UserNotificationsView),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "No notification targets configured yet"),
    )
)]
pub async fn patch_my_notification_events(
    State(setup): State<NotificationsSetup>,
    user: User,
    ValidJson(body): ValidJson<UserEventsView>,
) -> Result<Json<UserNotificationsView>, ApiError> {
    let view = setup
        .store()
        .patch_user_events(user.0.user_id(), body)
        .await?;
    Ok(Json(view))
}

/// Re-enable a paused personal destination (after `server_changed` or `auto_disabled`).
#[utoipa::path(
    post,
    tag = "notifications",
    path = "/api/v3/me/notifications/targets/{kind}/re-enable",
    params(("kind" = UserTargetKind, Path, description = "Personal channel kind (ntfy or discord)")),
    responses(
        (status = 200, description = "Re-enabled caller notification settings", body = UserNotificationsView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Target not configured"),
        (status = 409, description = "ntfy server not configured"),
    )
)]
pub async fn re_enable_my_notification_target(
    State(setup): State<NotificationsSetup>,
    user: User,
    Path(kind): Path<UserTargetKind>,
) -> Result<Json<UserNotificationsView>, ApiError> {
    let (view, target_id) = setup
        .store()
        .re_enable_user_target(user.0.user_id(), kind)
        .await?;
    setup.deliverer().forget_target_rest(&target_id);
    Ok(Json(view))
}

/// Send a live test notification concurrently to all of the caller's configured targets.
/// Refused with `409 NOTIFICATIONS_DISABLED` when notifications are turned off in Settings.
#[utoipa::path(
    post,
    tag = "notifications",
    path = "/api/v3/me/notifications/test",
    responses(
        (status = 200, description = "Live test results per configured target", body = UserTestResponse),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "Notifications are disabled in Settings or no targets are configured"),
        (status = 429, description = "Rate limited"),
    )
)]
pub async fn test_my_notifications(
    State(setup): State<NotificationsSetup>,
    user: User,
) -> Result<Json<UserTestResponse>, ApiError> {
    let resp = setup
        .deliverer()
        .test_user_targets(user.0.user_id())
        .await?;
    Ok(Json(resp))
}
