//! Slim live-event payloads for Sonos speaker playback.
//!
//! Sent to the owning user's open tabs whenever a remote speaker session
//! changes state (`sonos_changed`) or finishes (`sonos_end`), so controls stay
//! synchronized across tabs and devices without polling.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// `sonos_changed`: active speaker playback state changed for this user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SonosChanged {
    /// Active server-side speaker session id.
    pub session_id: String,
    /// Room id (e.g. `lan:<rincon_uuid>`).
    pub room_id: String,
    /// Display name of the room or group (e.g. `Living Room + 1`).
    pub room_name: String,
    /// Transport kind (`sonos_lan` or `sonos_cloud`).
    pub transport: String,
    /// Whether the speaker is currently playing.
    pub playing: bool,
    /// Current local track id, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
    /// Current zero-based index in the speaker queue.
    pub track_index: usize,
    /// Current playback position in milliseconds.
    pub position_ms: u64,
    /// Current room or group volume (0..=100).
    pub volume: u8,
    /// Whether the room or group is muted.
    pub muted: bool,
    /// Monotonic queue revision; tabs refetch full queue details when this moves.
    pub queue_version: u64,
    /// Coordinator ids of rooms currently grouped together.
    #[serde(default)]
    pub member_ids: Vec<String>,
}

/// `sonos_end`: an active speaker session ended for this user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SonosEnd {
    /// Ended session id.
    pub session_id: String,
    /// Room id the session controlled.
    pub room_id: String,
    /// Short fixed reason code (`stopped`, `released`, `taken_over`, `replaced`, `disabled`, `expired`, `external`, `disconnected`, `revoked`).
    pub reason: String,
}
