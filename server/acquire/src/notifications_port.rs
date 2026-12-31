//! Cross-area notification port: acquisition emits transactional domain
//! lifecycle events inside its existing SQLite write transactions, and the
//! server's `notifications` area fans them out into `app_notification_outbox`
//! and durable `notify.deliver` jobs.

use droppedneedle_kernel::db::DbError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Bitmask covering all 6 user-scoped notification events (bits 0..=4 and 8).
pub const USER_EVENTS_MASK: u32 = 0b1_0001_1111;
/// Default bitmask for a user's first notification target: bits 0..=3 on,
/// `follow_release_queued` (bit 4) and `follow_release_out` (bit 8) off.
pub const USER_DEFAULT_EVENTS_MASK: u32 = 0b0000_1111;
/// Bitmask covering all 3 admin-scoped notification events (bits 5..=7).
pub const ADMIN_EVENTS_MASK: u32 = 0b1110_0000;

/// Closed list of the 9 core outbound notification event kinds.
/// The `app_notification_outbox.event_kind` CHECK lists these exact values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationEventKind {
    /// A requested album or track entered the requester's playable library.
    RequestReady,
    /// A request failed terminally after automatic retries finished.
    RequestFailed,
    /// An admin approved or declined a request, card, or library add.
    RequestDecided,
    /// A watched album in Wanted arrived in the library.
    WantedArrived,
    /// A new release from a followed artist was queued for download.
    FollowReleaseQueued,
    /// A followed artist's new release came out today; sent once a release,
    /// whether or not it downloads, unless its download was queued.
    FollowReleaseOut,
    /// A request, approval card, or restricted-library add is waiting for admin review.
    ApprovalWaiting,
    /// One or more files were placed in the held queue for review.
    ImportHeld,
    /// An album quality upgrade completed.
    AlbumUpgraded,
}

droppedneedle_kernel::spelled!(NotificationEventKind {
    RequestReady => "request_ready",
    RequestFailed => "request_failed",
    RequestDecided => "request_decided",
    WantedArrived => "wanted_arrived",
    FollowReleaseQueued => "follow_release_queued",
    FollowReleaseOut => "follow_release_out",
    ApprovalWaiting => "approval_waiting",
    ImportHeld => "import_held",
    AlbumUpgraded => "album_upgraded",
});

impl NotificationEventKind {
    /// Bit position in `app_notification_targets.events_mask`.
    #[must_use]
    pub const fn bit(self) -> u32 {
        match self {
            Self::RequestReady => 1 << 0,
            Self::RequestFailed => 1 << 1,
            Self::RequestDecided => 1 << 2,
            Self::WantedArrived => 1 << 3,
            Self::FollowReleaseQueued => 1 << 4,
            Self::ApprovalWaiting => 1 << 5,
            Self::ImportHeld => 1 << 6,
            Self::AlbumUpgraded => 1 << 7,
            Self::FollowReleaseOut => 1 << 8,
        }
    }

    /// True for the 3 admin-scoped events.
    #[must_use]
    pub const fn is_admin(self) -> bool {
        (self.bit() & ADMIN_EVENTS_MASK) != 0
    }
}

/// Who should receive one domain notification event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationAudience {
    /// One or more user IDs (deduplicated by the sink).
    Users(Vec<String>),
    /// Every enabled admin target subscribed to the event's bit.
    Admins,
}

/// Structured event metadata persisted as JSON in `app_notification_outbox.payload_json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_format: Option<String>,
}

/// One transactional domain lifecycle event emitted by acquisition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationEvent {
    pub kind: NotificationEventKind,
    pub audience: NotificationAudience,
    pub dedupe_key: String,
    pub payload: NotificationPayload,
}

/// Port implemented by `server/src/notifications/` and injected into `AcquireStores::open`.
pub trait NotificationSink: Send + Sync {
    /// Fast in-memory check before executing any extra SQL inside a domain write
    /// transaction. Returns `false` when notifications are off or no enabled
    /// target subscribes to `kind`.
    fn accepts(&self, kind: NotificationEventKind) -> bool {
        let _ = kind;
        true
    }

    /// Record one event inside the caller's existing SQLite write transaction.
    /// O(1) indexed writes only; never performs network or slow I/O.
    fn record(
        &self,
        tx: &rusqlite::Transaction<'_>,
        event: NotificationEvent,
    ) -> Result<(), DbError>;
}

/// Quiet sink for unit and integration tests that do not exercise notifications.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopNotificationSink;

impl NotificationSink for NoopNotificationSink {
    fn accepts(&self, _kind: NotificationEventKind) -> bool {
        false
    }

    fn record(
        &self,
        _tx: &rusqlite::Transaction<'_>,
        _event: NotificationEvent,
    ) -> Result<(), DbError> {
        Ok(())
    }
}
