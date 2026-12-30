//! What Sonos answers, as far as DroppedNeedle reads it.
//!
//! Every identity field (`access_token`, household `id`, group `id` and
//! `name`, session `sessionId`) is required: an answer missing one fails to
//! decode instead of producing a nameless room or tokenless link.

use serde::Deserialize;

/// A token grant.
#[derive(Deserialize)]
pub struct TokenAnswer {
    /// Fresh access token.
    pub access_token: String,
    /// Rotated refresh token, when the grant carries one.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Lifetime in seconds (default one day, as Sonos documents).
    #[serde(default)]
    pub expires_in: Option<i64>,
}

/// A refused token grant (RFC 6749 section 5.2).
#[derive(Deserialize)]
pub struct TokenRefusal {
    /// OAuth error code (`invalid_grant`, `invalid_client`, ...).
    pub error: String,
}

/// Every household of a login.
#[derive(Deserialize)]
pub struct HouseholdList {
    /// Households the login may control.
    pub households: Vec<Household>,
}

/// One household: the speakers of one home.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Household {
    /// Its id.
    pub id: String,
}

/// The rooms of a household.
#[derive(Deserialize)]
pub struct GroupList {
    /// Rooms and groups in the household.
    pub groups: Vec<Group>,
}

/// Rooms playing together, or one room alone. Its id changes when rooms are
/// grouped anew; the coordinator says which one it was.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    /// Its id, good until the rooms are grouped anew.
    pub id: String,
    /// The name people know, such as `Kitchen + 1`.
    pub name: String,
    /// The speaker that leads the group.
    #[serde(default)]
    pub coordinator_id: String,
    /// What it does now.
    #[serde(default)]
    pub playback_state: PlaybackState,
    /// The speakers in it.
    #[serde(default)]
    pub player_ids: Vec<String>,
}

/// Whether a room plays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum PlaybackState {
    /// Music plays.
    #[serde(rename = "PLAYBACK_STATE_PLAYING")]
    Playing,
    /// Paused, or at the end of its queue.
    #[serde(rename = "PLAYBACK_STATE_PAUSED")]
    Paused,
    /// Loading.
    #[serde(rename = "PLAYBACK_STATE_BUFFERING")]
    Buffering,
    /// Nothing loaded, or a state newer than this server.
    #[default]
    #[serde(rename = "PLAYBACK_STATE_IDLE", other)]
    Idle,
}

/// A room's playback, asked for or sent as an event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaybackStatus {
    /// What it does.
    pub playback_state: PlaybackState,
    /// The version of the queue it plays, as the queue's server named it.
    pub queue_version: Option<String>,
    /// The item it plays.
    pub item_id: Option<String>,
    /// Where in it.
    pub position_millis: i64,
}

/// A room's volume, asked for or sent as an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Volume {
    /// 0 to 100.
    pub volume: u8,
    /// Whether it is muted.
    #[serde(default)]
    pub muted: bool,
    /// Whether the room cannot change it, such as a line-level output.
    #[serde(default)]
    pub fixed: bool,
}

/// A session: this app's hold on a room.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// Its id.
    pub session_id: String,
}
