//! Authenticated `/api/v3/sonos/*` routes for user playback control and admin
//! local speaker discovery.

use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes as mount_routes};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::sonos_cloud::oauth::{
    __path_sonos_oauth_callback, __path_sonos_oauth_start, sonos_oauth_callback, sonos_oauth_start,
};
use super::transport::{SpeakerError, SpeakerRoom, TransportCommand};
use super::{SonosSessionView, SpeakerService};
use crate::shared::address::base_address;

impl From<SpeakerError> for ApiError {
    fn from(err: SpeakerError) -> Self {
        match err {
            SpeakerError::Disabled => {
                ApiError::new(StatusCode::CONFLICT, "SPEAKERS_DISABLED", err.to_string())
            }
            SpeakerError::Forbidden(msg) => ApiError::forbidden(msg),
            SpeakerError::NotLinked(msg) => {
                ApiError::new(StatusCode::CONFLICT, "SONOS_NOT_LINKED", msg)
            }
            SpeakerError::NotFound(msg) => ApiError::new(StatusCode::NOT_FOUND, "NOT_FOUND", msg),
            SpeakerError::InvalidInput(msg) => ApiError::invalid_input(msg),
            SpeakerError::NoReachableAddress => ApiError::invalid_input(err.to_string()),
            SpeakerError::Unreachable(msg) => {
                ApiError::new(StatusCode::BAD_GATEWAY, "SPEAKER_UNREACHABLE", msg)
            }
            SpeakerError::Capacity(msg) => {
                ApiError::new(StatusCode::TOO_MANY_REQUESTS, "SPEAKER_CAPACITY", msg)
            }
            SpeakerError::Internal(cause) => ApiError::internal(cause),
        }
    }
}

/// Speaker subsystem status and the caller's active session, if any.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SonosStatusResponse {
    /// True when local LAN Sonos playback is enabled.
    pub local_enabled: bool,
    /// True when Sonos Cloud Control is configured and enabled.
    pub cloud_enabled: bool,
    /// True when this caller has linked their Sonos Cloud account.
    pub cloud_linked: bool,
    /// True when this caller is permitted to control local LAN speakers.
    pub can_control_local: bool,
    /// Active speaker session owned by this caller, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_session: Option<SonosSessionView>,
}

/// Discovered selectable speaker rooms.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SonosRoomsResponse {
    /// Available rooms across enabled transports.
    pub rooms: Vec<SpeakerRoom>,
    /// Optional actionable warning when speakers cannot reach the server address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address_warning: Option<String>,
}

/// Admin local-network discovery response.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SonosDiscoverResponse {
    /// Discovered LAN rooms and groups.
    pub rooms: Vec<SpeakerRoom>,
    /// Detected browser/server base address, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_address: Option<String>,
    /// Resolved address speakers will fetch audio from, when valid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_address: Option<String>,
    /// Optional warning when detected address looks like loopback/Docker bridge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address_warning: Option<String>,
}

/// Request to play a list of local tracks on a Sonos room.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SonosPlayRequest {
    /// Target room id (e.g. `lan:<rincon_uuid>`).
    pub room_id: String,
    /// Ordered local library track ids.
    pub track_ids: Vec<String>,
    /// Zero-based index to begin playback at.
    #[serde(default)]
    pub start_index: usize,
    /// Initial seek offset in milliseconds.
    #[serde(default)]
    pub position_ms: u64,
    /// True to start playing immediately, false to load paused.
    #[serde(default = "default_true")]
    pub play: bool,
}

fn default_true() -> bool {
    true
}

/// Request to replace upcoming tracks after the currently playing track.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SonosQueueUpdateRequest {
    /// Ordered local track ids to play after the current track.
    pub upcoming_track_ids: Vec<String>,
}

/// Request to update LAN room grouping membership for an active session.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SonosGroupRequest {
    /// Member room RINCON UUIDs that should be grouped with the coordinator.
    pub member_ids: Vec<String>,
}

/// Request to stop or release control of an active speaker session.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct SonosStopRequest {
    /// When true, drops DroppedNeedle control without stopping the speaker
    /// ("Let room play on by itself"). When false, stops the speaker too.
    #[serde(default)]
    pub release_only: bool,
}

/// Read speaker enablement and the caller's active session, if any.
#[utoipa::path(
    get,
    tag = "speakers",
    path = "/api/v3/sonos/status",
    responses((status = 200, description = "Speaker status and active session", body = SonosStatusResponse))
)]
async fn sonos_status(
    State(service): State<SpeakerService>,
    User(caller): User,
) -> Json<SonosStatusResponse> {
    let cfg = service.sonos_settings();
    let can_control_local = cfg.local_ready() && (!cfg.local_admin_only || caller.is_curator());
    let active_session = service.active_session_for(&caller).await;
    let cloud_linked = service.cloud_linked(caller.user_id()).await;
    Json(SonosStatusResponse {
        local_enabled: cfg.local_ready(),
        cloud_enabled: cfg.cloud_ready(),
        cloud_linked,
        can_control_local,
        active_session,
    })
}

/// List selectable Sonos rooms for the caller.
#[utoipa::path(
    get,
    tag = "speakers",
    path = "/api/v3/sonos/rooms",
    responses((status = 200, description = "Selectable Sonos rooms", body = SonosRoomsResponse))
)]
async fn sonos_rooms(
    State(service): State<SpeakerService>,
    User(caller): User,
    request: Request,
) -> Result<Json<SonosRoomsResponse>, ApiError> {
    let detected = base_address(&request, service.listener(), service.compat_settings());
    let rooms = service
        .list_rooms(&caller, false)
        .await?
        .into_iter()
        .map(|room| room.without_ips())
        .collect();
    let address_warning = service.lan_address_warning(detected.as_deref());
    Ok(Json(SonosRoomsResponse {
        rooms,
        address_warning,
    }))
}

/// Start playback of a local queue on a Sonos room.
#[utoipa::path(
    post,
    tag = "speakers",
    path = "/api/v3/sonos/play",
    request_body = SonosPlayRequest,
    responses(
        (status = 200, description = "Active speaker session", body = SonosSessionView),
        (status = 400, description = "Invalid room, empty local queue, or unreachable server address"),
        (status = 403, description = "Local speakers restricted to admins and curators"),
        (status = 409, description = "Speakers are turned off")
    )
)]
async fn sonos_play(
    State(service): State<SpeakerService>,
    User(caller): User,
    request: Request,
) -> Result<Json<SonosSessionView>, ApiError> {
    let detected = base_address(&request, service.listener(), service.compat_settings());
    let ValidJson(body): ValidJson<SonosPlayRequest> =
        <ValidJson<SonosPlayRequest> as axum::extract::FromRequest<()>>::from_request(request, &())
            .await?;
    let view = service
        .play(
            &caller,
            &body.room_id,
            &body.track_ids,
            body.start_index,
            body.position_ms,
            body.play,
            detected.as_deref(),
        )
        .await?;
    Ok(Json(view))
}

/// Send a transport, seek, volume, or mute command to an active speaker session.
#[utoipa::path(
    post,
    tag = "speakers",
    path = "/api/v3/sonos/sessions/{session_id}/command",
    params(("session_id" = String, Path, description = "Active speaker session id")),
    request_body = TransportCommand,
    responses(
        (status = 200, description = "Updated speaker session", body = SonosSessionView),
        (status = 404, description = "Session not found or not owned by caller")
    )
)]
async fn sonos_command(
    State(service): State<SpeakerService>,
    User(caller): User,
    Path(session_id): Path<String>,
    ValidJson(cmd): ValidJson<TransportCommand>,
) -> Result<Json<SonosSessionView>, ApiError> {
    let view = service.command(&caller, &session_id, cmd).await?;
    Ok(Json(view))
}

/// Replace upcoming tracks after the currently playing track in an active session.
#[utoipa::path(
    put,
    tag = "speakers",
    path = "/api/v3/sonos/sessions/{session_id}/queue",
    params(("session_id" = String, Path, description = "Active speaker session id")),
    request_body = SonosQueueUpdateRequest,
    responses(
        (status = 200, description = "Updated speaker session", body = SonosSessionView),
        (status = 404, description = "Session not found or not owned by caller")
    )
)]
async fn sonos_update_queue(
    State(service): State<SpeakerService>,
    User(caller): User,
    Path(session_id): Path<String>,
    ValidJson(body): ValidJson<SonosQueueUpdateRequest>,
) -> Result<Json<SonosSessionView>, ApiError> {
    let view = service
        .update_queue(&caller, &session_id, &body.upcoming_track_ids)
        .await?;
    Ok(Json(view))
}

/// Update room grouping membership for an active LAN speaker session.
#[utoipa::path(
    put,
    tag = "speakers",
    path = "/api/v3/sonos/sessions/{session_id}/group",
    params(("session_id" = String, Path, description = "Active speaker session id")),
    request_body = SonosGroupRequest,
    responses(
        (status = 200, description = "Updated speaker session", body = SonosSessionView),
        (status = 404, description = "Session not found or not owned by caller")
    )
)]
async fn sonos_set_group(
    State(service): State<SpeakerService>,
    User(caller): User,
    Path(session_id): Path<String>,
    ValidJson(body): ValidJson<SonosGroupRequest>,
) -> Result<Json<SonosSessionView>, ApiError> {
    let view = service
        .set_group(&caller, &session_id, &body.member_ids)
        .await?;
    Ok(Json(view))
}

/// Stop or release an active speaker session, immediately revoking its media tokens.
#[utoipa::path(
    post,
    tag = "speakers",
    path = "/api/v3/sonos/sessions/{session_id}/stop",
    params(("session_id" = String, Path, description = "Active speaker session id")),
    request_body = SonosStopRequest,
    responses(
        (status = 204, description = "Session stopped or released"),
        (status = 404, description = "Session not found or not owned by caller")
    )
)]
async fn sonos_stop(
    State(service): State<SpeakerService>,
    User(caller): User,
    Path(session_id): Path<String>,
    ValidJson(body): ValidJson<SonosStopRequest>,
) -> Result<StatusCode, ApiError> {
    service
        .stop(&caller, &session_id, body.release_only)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Admin-only fresh local network Sonos discovery probe (bypasses room cache).
#[utoipa::path(
    post,
    tag = "speakers",
    path = "/api/v3/sonos/local/discover",
    responses((status = 200, description = "Discovered local Sonos rooms", body = SonosDiscoverResponse))
)]
async fn sonos_local_discover(
    State(service): State<SpeakerService>,
    _admin: Admin,
    request: Request,
) -> Result<Json<SonosDiscoverResponse>, ApiError> {
    let detected = base_address(&request, service.listener(), service.compat_settings());
    let rooms = service.admin_discover_local().await?;
    let resolved = service.resolve_lan_base_url(detected.as_deref()).ok();
    let address_warning = service.lan_address_warning(detected.as_deref());
    Ok(Json(SonosDiscoverResponse {
        rooms,
        detected_address: detected,
        resolved_address: resolved,
        address_warning,
    }))
}

/// Disconnect the caller's Sonos Cloud account and revoke active Cloud sessions.
#[utoipa::path(
    delete,
    tag = "speakers",
    path = "/api/v3/sonos/link",
    responses(
        (status = 204, description = "Sonos account disconnected"),
        (status = 401, description = "Not authenticated")
    )
)]
async fn sonos_disconnect(
    State(service): State<SpeakerService>,
    User(caller): User,
) -> Result<StatusCode, ApiError> {
    service.disconnect_cloud(caller.user_id()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Mounted `/api/v3/sonos/*` routes (user + public OAuth callback + admin).
pub fn routes() -> Routes<SpeakerService> {
    Routes::new()
        .user(mount_routes!(sonos_status))
        .user(mount_routes!(sonos_rooms))
        .user(mount_routes!(sonos_play))
        .user(mount_routes!(sonos_command))
        .user(mount_routes!(sonos_update_queue))
        .user(mount_routes!(sonos_set_group))
        .user(mount_routes!(sonos_stop))
        .user(mount_routes!(sonos_oauth_start))
        .public(mount_routes!(sonos_oauth_callback))
        .user(mount_routes!(sonos_disconnect))
        .admin(mount_routes!(sonos_local_discover))
}
