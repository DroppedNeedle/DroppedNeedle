//! Built-in outbound notifications and webhooks (ntfy, Discord, generic HMAC webhooks).
//!
//! Owned by `[app]`:
//! - `mod.rs`: domain enums (`spelled!`), wire DTOs (`ToSchema`), and error types.
//! - `sql.rs`: every SQLite query over `app_notification_targets` and `app_notification_outbox`.
//! - `format.rs`: strict parsers (Discord webhook, ntfy topic, webhook URL), coalescing,
//!   formatting, markdown escaping, and HMAC-SHA256 webhook signing.
//! - `store.rs`: user/admin target CRUD with atomic mask-means-keep, serialized
//!   `AtomicU32` active-events gate, and ntfy host-change cleanup.
//! - `outbox.rs`: transactional `AppNotificationSink` and `notify.deliver` outbox/job coordination.
//! - `deliver.rs`: coalescing `notify.deliver` runner, host/target `Rests`, SSRF peer
//!   verification, circuit breaker, and live test sends.
//! - `http.rs`: `/api/v3/settings/notifications*`, `/api/v3/admin/notifications*`, and
//!   `/api/v3/me/notifications*` handlers.
//! - `wiring.rs`: `NotificationsSetup` bundle built from `&Platform` before `AcquireStores`.

pub mod deliver;
pub mod format;
pub mod http;
pub mod outbox;
pub(crate) mod sql;
pub mod store;
pub mod wiring;

use droppedneedle_kernel::runtime_config::secret_sections::NotificationSettings;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use droppedneedle_acquire::notifications_port::{
    ADMIN_EVENTS_MASK, NotificationAudience, NotificationEvent, NotificationEventKind,
    NotificationPayload, NotificationSink, USER_DEFAULT_EVENTS_MASK, USER_EVENTS_MASK,
};

/// Maximum number of admin-configured notification targets.
pub const MAX_ADMIN_TARGETS: u32 = 10;
/// Maximum outbox rows drained into one coalesced delivery batch.
pub const BATCH_LIMIT: usize = 50;
/// Outbox expiration cutoff (24 hours in milliseconds).
pub const OUTBOX_EXPIRY_MS: i64 = 24 * 60 * 60 * 1_000;
/// Quiet-target initial coalescing window (2 seconds in milliseconds).
pub const QUIET_COALESCE_MS: i64 = 2_000;
/// Busy-target / burst pacing cooldown (15 seconds in milliseconds).
pub const BURST_COOLDOWN_MS: i64 = 15_000;
/// Consecutive transient delivery failures before auto-pausing a target.
pub const CIRCUIT_BREAKER_LIMIT: u32 = 10;

/// Target ownership scope. Matches `app_notification_targets.scope` CHECK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationScope {
    User,
    Admin,
}

droppedneedle_kernel::spelled!(NotificationScope {
    User => "user",
    Admin => "admin",
});

/// Delivery channel kind. Matches `app_notification_targets.kind` CHECK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    Ntfy,
    Discord,
    Webhook,
}

droppedneedle_kernel::spelled!(NotificationKind {
    Ntfy => "ntfy",
    Discord => "discord",
    Webhook => "webhook",
});

/// User-facing channel kind (Profile supports personal ntfy + Discord only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserTargetKind {
    Ntfy,
    Discord,
}

impl From<UserTargetKind> for NotificationKind {
    fn from(kind: UserTargetKind) -> Self {
        match kind {
            UserTargetKind::Ntfy => Self::Ntfy,
            UserTargetKind::Discord => Self::Discord,
        }
    }
}

/// Closed set of persisted delivery health error codes.
/// Matches `app_notification_targets.last_error_code` CHECK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryErrorCode {
    AuthRefused,
    EndpointGone,
    AddressWrong,
    BlockedAddress,
    PageAnswer,
    PayloadRefused,
    RateLimited,
    Unreachable,
    SecretUnreadable,
    ServerChanged,
    AutoDisabled,
}

droppedneedle_kernel::spelled!(DeliveryErrorCode {
    AuthRefused => "auth_refused",
    EndpointGone => "endpoint_gone",
    AddressWrong => "address_wrong",
    BlockedAddress => "blocked_address",
    PageAnswer => "page_answer",
    PayloadRefused => "payload_refused",
    RateLimited => "rate_limited",
    Unreachable => "unreachable",
    SecretUnreadable => "secret_unreadable",
    ServerChanged => "server_changed",
    AutoDisabled => "auto_disabled",
});

/// Response of `PUT /api/v3/settings/notifications`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NotificationSettingsSaved {
    /// Saved settings with secrets masked.
    pub settings: NotificationSettings,
    /// Number of user ntfy targets paused because `ntfy_server` changed hosts.
    pub paused_user_ntfy_count: u32,
}

/// Request body for `POST /api/v3/settings/notifications/test`.
#[derive(Clone, Deserialize, ToSchema)]
pub struct TestNtfyServerRequest {
    pub ntfy_server: String,
    #[serde(default)]
    pub ntfy_allow_lan: bool,
    #[serde(default)]
    pub ntfy_token: String,
    #[serde(default)]
    pub topic: Option<String>,
}

impl std::fmt::Debug for TestNtfyServerRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestNtfyServerRequest")
            .field("ntfy_server", &self.ntfy_server)
            .field("ntfy_allow_lan", &self.ntfy_allow_lan)
            .field("ntfy_token", &"[REDACTED]")
            .field("topic", &self.topic)
            .finish()
    }
}

/// Outcome of one live test send.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NotificationTestOutcome {
    pub ok: bool,
    pub error_code: Option<DeliveryErrorCode>,
    pub message: String,
}

/// Per-user event subscriptions (6 user-scoped events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UserEventsView {
    pub request_ready: bool,
    pub request_failed: bool,
    pub request_decided: bool,
    pub wanted_arrived: bool,
    pub follow_release_queued: bool,
    /// A followed artist's release is out today. Off when a body leaves it
    /// out; always present in answers.
    #[serde(default)]
    #[schema(required = true)]
    pub follow_release_out: bool,
}

impl UserEventsView {
    #[must_use]
    pub const fn from_mask(mask: u32) -> Self {
        Self {
            request_ready: (mask & NotificationEventKind::RequestReady.bit()) != 0,
            request_failed: (mask & NotificationEventKind::RequestFailed.bit()) != 0,
            request_decided: (mask & NotificationEventKind::RequestDecided.bit()) != 0,
            wanted_arrived: (mask & NotificationEventKind::WantedArrived.bit()) != 0,
            follow_release_queued: (mask & NotificationEventKind::FollowReleaseQueued.bit()) != 0,
            follow_release_out: (mask & NotificationEventKind::FollowReleaseOut.bit()) != 0,
        }
    }

    #[must_use]
    pub const fn to_mask(self) -> u32 {
        let mut mask = 0_u32;
        if self.request_ready {
            mask |= NotificationEventKind::RequestReady.bit();
        }
        if self.request_failed {
            mask |= NotificationEventKind::RequestFailed.bit();
        }
        if self.request_decided {
            mask |= NotificationEventKind::RequestDecided.bit();
        }
        if self.wanted_arrived {
            mask |= NotificationEventKind::WantedArrived.bit();
        }
        if self.follow_release_queued {
            mask |= NotificationEventKind::FollowReleaseQueued.bit();
        }
        if self.follow_release_out {
            mask |= NotificationEventKind::FollowReleaseOut.bit();
        }
        mask
    }
}

/// One user destination (ntfy or Discord) with delivery health.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserTargetView {
    pub kind: UserTargetKind,
    pub configured: bool,
    pub enabled: bool,
    pub ntfy_topic: Option<String>,
    pub url_display: Option<String>,
    /// Last successful delivery (Unix seconds).
    pub last_sent_at: Option<i64>,
    pub last_error_code: Option<DeliveryErrorCode>,
    /// Last delivery error timestamp (Unix seconds).
    pub last_error_at: Option<i64>,
    pub consecutive_failures: u32,
}

/// Response of `GET /api/v3/me/notifications`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserNotificationsView {
    /// Whether notifications are globally enabled in Settings.
    pub available: bool,
    /// Whether an admin has configured `ntfy_server`.
    pub ntfy_server_configured: bool,
    /// Display host of `ntfy_server` (no path/credentials/token).
    pub ntfy_server_host: Option<String>,
    pub ntfy: UserTargetView,
    pub discord: UserTargetView,
    pub events: UserEventsView,
    pub has_targets: bool,
}

/// Request body for `PUT /api/v3/me/notifications/targets/{kind}`.
#[derive(Clone, Deserialize, ToSchema)]
pub struct PutUserTargetRequest {
    #[serde(default)]
    pub ntfy_topic: Option<String>,
    #[serde(default)]
    pub discord_webhook: Option<String>,
}

impl std::fmt::Debug for PutUserTargetRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PutUserTargetRequest")
            .field("ntfy_topic", &self.ntfy_topic)
            .field(
                "discord_webhook",
                &self.discord_webhook.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Response of `POST /api/v3/me/notifications/test`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserTestResponse {
    pub ntfy: Option<NotificationTestOutcome>,
    pub discord: Option<NotificationTestOutcome>,
}

/// Admin operator event subscriptions (3 admin-scoped events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AdminEventsView {
    pub approval_waiting: bool,
    pub import_held: bool,
    pub album_upgraded: bool,
}

impl AdminEventsView {
    #[must_use]
    pub const fn from_mask(mask: u32) -> Self {
        Self {
            approval_waiting: (mask & NotificationEventKind::ApprovalWaiting.bit()) != 0,
            import_held: (mask & NotificationEventKind::ImportHeld.bit()) != 0,
            album_upgraded: (mask & NotificationEventKind::AlbumUpgraded.bit()) != 0,
        }
    }

    #[must_use]
    pub const fn to_mask(self) -> u32 {
        let mut mask = 0_u32;
        if self.approval_waiting {
            mask |= NotificationEventKind::ApprovalWaiting.bit();
        }
        if self.import_held {
            mask |= NotificationEventKind::ImportHeld.bit();
        }
        if self.album_upgraded {
            mask |= NotificationEventKind::AlbumUpgraded.bit();
        }
        mask
    }
}

/// One admin-configured notification target, secrets masked.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AdminTargetView {
    pub id: String,
    pub name: String,
    pub kind: NotificationKind,
    pub ntfy_topic: Option<String>,
    pub url_display: String,
    pub has_secret: bool,
    pub allow_lan: bool,
    pub enabled: bool,
    pub events: AdminEventsView,
    /// Last successful delivery (Unix seconds).
    pub last_sent_at: Option<i64>,
    pub last_error_code: Option<DeliveryErrorCode>,
    /// Last delivery error timestamp (Unix seconds).
    pub last_error_at: Option<i64>,
    pub consecutive_failures: u32,
}

/// Response of `GET /api/v3/admin/notifications`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AdminTargetsResponse {
    pub targets: Vec<AdminTargetView>,
    pub max_targets: u32,
}

/// Request body for `POST /api/v3/admin/notifications` and `PUT /api/v3/admin/notifications/{id}`.
#[derive(Clone, Deserialize, ToSchema)]
pub struct AdminTargetInput {
    pub name: String,
    pub kind: NotificationKind,
    #[serde(default)]
    pub ntfy_topic: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub allow_lan: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub events: AdminEventsView,
}

impl std::fmt::Debug for AdminTargetInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminTargetInput")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("ntfy_topic", &self.ntfy_topic)
            .field("url", &self.url.as_ref().map(|_| "[REDACTED]"))
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("allow_lan", &self.allow_lan)
            .field("enabled", &self.enabled)
            .field("events", &self.events)
            .finish()
    }
}

const fn default_true() -> bool {
    true
}

/// Typed service error mapped cleanly onto `ApiError` in `http.rs`.
#[derive(Debug)]
pub enum NotificationError {
    InvalidField { field: &'static str, reason: String },
    InvalidInput(String),
    NotFound,
    NotificationsDisabled,
    NoTargetsConfigured,
    Conflict(String),
    LimitReached { max: u32 },
    SettingsUnreadable(String),
    Busy(String),
    Internal(String),
}

impl std::fmt::Display for NotificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidField { field, reason } => write!(f, "invalid {field}: {reason}"),
            Self::InvalidInput(msg) | Self::Conflict(msg) => f.write_str(msg),
            Self::NotFound => f.write_str("notification target not found"),
            Self::NotificationsDisabled => f.write_str("notifications are disabled"),
            Self::NoTargetsConfigured => f.write_str("no notification targets configured"),
            Self::LimitReached { max } => write!(f, "notification target limit reached ({max})"),
            Self::SettingsUnreadable(cause) => {
                write!(f, "notification settings unreadable: {cause}")
            }
            Self::Busy(cause) => write!(f, "database busy: {cause}"),
            Self::Internal(cause) => write!(f, "internal notification error: {cause}"),
        }
    }
}

impl std::error::Error for NotificationError {}
