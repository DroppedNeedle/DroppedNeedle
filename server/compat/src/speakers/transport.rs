//! Unified speaker transport seam and shared wire DTOs.
//!
//! [`SpeakerService`](super::SpeakerService) owns cross-cutting session state,
//! kill-switches, revocable tokens, TTL expiry, `MAY_PLAY`, `WholeFiles`
//! conversion, scrobbling, presence, and SSE broadcasts. Concrete drivers
//! (`LocalSonosTransport` in Phase 1; `CloudSonosTransport` in Phase 2) only
//! implement [`SpeakerTransport`].

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Weak;

use droppedneedle_kernel::jobs::CancellationToken;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::RwLock;
use utoipa::ToSchema;

use super::sonos_cloud::rollback::CloudRollbackSlot;

/// Boxed future used across the `SpeakerTransport` trait boundary.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Transport backing a discovered or active speaker room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerTransportKind {
    /// Local network UPnP/SOAP over port 1400 (S1 and S2, native grouping).
    SonosLan,
    /// Sonos Cloud Control API (remote servers, per-user OAuth).
    SonosCloud,
}

impl SpeakerTransportKind {
    /// Wire spelling for SSE payloads.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SonosLan => "sonos_lan",
            Self::SonosCloud => "sonos_cloud",
        }
    }
}

/// Hardware/firmware generation of a Sonos speaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "UPPERCASE")]
pub enum RoomGeneration {
    /// Sonos S1 firmware (max 16-bit / 48 kHz).
    S1,
    /// Sonos S2 firmware (max 24-bit / 48 kHz).
    S2,
    /// Unknown generation (treated conservatively as 16-bit / 48 kHz).
    #[default]
    Unknown,
}

impl RoomGeneration {
    /// Maximum safe PCM/FLAC bit depth for this generation.
    #[must_use]
    pub fn max_bit_depth(self) -> u8 {
        match self {
            Self::S2 => 24,
            Self::S1 | Self::Unknown => 16,
        }
    }

    /// Display label when known (`"S1"` or `"S2"`).
    #[must_use]
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::S1 => Some("S1"),
            Self::S2 => Some("S2"),
            Self::Unknown => None,
        }
    }
}

/// One individual speaker belonging to a room or group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RoomMember {
    /// Speaker RINCON UUID (LAN) or player id (Cloud).
    pub id: String,
    /// Human-readable room name (e.g. `Kitchen`).
    pub name: String,
    /// Private LAN IP address when discovered on the local network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    /// Firmware generation (`S1`, `S2`, or `UNKNOWN`).
    pub generation: RoomGeneration,
    /// True when this speaker is the coordinator of its group.
    pub is_coordinator: bool,
}

/// A selectable speaker room or coordinator group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SpeakerRoom {
    /// Stable prefixed room id (`lan:<rincon_uuid>` or `cloud:<household>:<group>`).
    pub id: String,
    /// Transport that owns this room.
    pub transport: SpeakerTransportKind,
    /// Display name (e.g. `Living Room` or `Living Room + 1`).
    pub name: String,
    /// Coordinator id (`RINCON_...` on LAN, `groupId` on Cloud).
    pub coordinator_id: String,
    /// Coordinator LAN IP when known (internal routing; also shown in admin discover).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_ip: Option<String>,
    /// Individual rooms currently in this group.
    pub members: Vec<RoomMember>,
    /// True when the speaker reported active playback at discovery time.
    pub playing: bool,
    /// Whether this room supports grouping/ungrouping from DroppedNeedle.
    pub can_group: bool,
    /// `"S1"` or `"S2"` when known; `"S1"` if a group mixes S1 and S2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// Maximum supported bit depth for this room/group (`16` or `24`).
    pub max_bit_depth: u8,
}

impl SpeakerRoom {
    /// Return a copy of this room with all private LAN IP addresses omitted
    /// (for non-admin `/api/v3/sonos/rooms` responses).
    #[must_use]
    pub fn without_ips(&self) -> Self {
        let mut copy = self.clone();
        copy.coordinator_ip = None;
        for member in &mut copy.members {
            member.ip = None;
        }
        copy
    }
}

/// Authenticated caller context passed into every transport call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserContext {
    /// Authenticated user id.
    pub user_id: String,
    /// True when the caller is an admin or trusted curator (`Principal::is_curator()`).
    pub is_curator: bool,
    /// True when the caller's library is restricted (`Principal::restricted()`).
    pub restricted: bool,
}

/// One local track queued in an active speaker session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpeakerTrack {
    /// Unique slot id within the session queue (allows duplicate tracks).
    pub item_id: String,
    /// Local library track id.
    pub track_id: String,
    /// Track title.
    pub title: String,
    /// Artist display name.
    pub artist_name: String,
    /// Owning local album id.
    pub album_id: String,
    /// Album title.
    pub album_title: String,
    /// Duration in milliseconds (0 when unknown).
    pub duration_ms: u64,
    /// Source file format / container (e.g. `flac`, `mp3`, `m4a`).
    pub format: String,
    /// Effective codec (e.g. `alac` for ALAC-in-m4a, else `format`).
    pub codec: String,
    /// Source sample rate in Hz, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i64>,
    /// Source bit depth, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<i64>,
    /// Source channel count, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<i64>,
    /// Source bitrate in kbps, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<i64>,
    /// Whether the album has cover art available.
    pub cover_available: bool,
    /// True when this track is converted through `WholeFiles` for this room.
    pub converted: bool,
    /// Delivered sample rate in Hz (source rate if direct, target rate if converted).
    pub target_rate: u32,
    /// Delivered bit depth (source depth if direct, target depth if converted).
    pub target_bits: u8,
}

impl SpeakerTrack {
    /// File extension advertised to the speaker in the media URL.
    #[must_use]
    pub fn delivery_extension(&self) -> &'static str {
        if self.converted {
            return "flac";
        }
        match self.format.to_ascii_lowercase().as_str() {
            "mp3" => "mp3",
            "m4a" | "aac" => "m4a",
            _ => "flac",
        }
    }

    /// MIME type advertised in DIDL-Lite `protocolInfo` and HTTP responses.
    #[must_use]
    pub fn delivery_mime(&self) -> &'static str {
        if self.converted {
            return "audio/flac";
        }
        match self.format.to_ascii_lowercase().as_str() {
            "mp3" => "audio/mpeg",
            "m4a" | "aac" => "audio/mp4",
            _ => "audio/flac",
        }
    }
}

/// Transport-level playback command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum TransportCommand {
    /// Resume or start playback.
    Play,
    /// Pause playback.
    Pause,
    /// Skip to next queued track.
    Next,
    /// Return to previous queued track.
    Previous,
    /// Seek within the current track.
    Seek {
        /// Position in milliseconds.
        position_ms: u64,
    },
    /// Jump to a zero-based track index in the queue.
    Jump {
        /// Zero-based index in the session queue.
        track_index: usize,
    },
    /// Set room or group volume (0..=100).
    SetVolume {
        /// Volume percentage (0..=100).
        volume: u8,
    },
    /// Mute or unmute the room or group.
    SetMute {
        /// True to mute, false to unmute.
        muted: bool,
    },
}

/// Active transport binding returned by `SpeakerTransport::load_and_play`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportBinding {
    /// Transport owning this session.
    pub transport: SpeakerTransportKind,
    /// Room id (`lan:<rincon>` or `cloud:...`).
    pub room_id: String,
    /// Room or group display name.
    pub room_name: String,
    /// Coordinator RINCON UUID or Cloud group id.
    pub coordinator_id: String,
    /// Validated coordinator LAN IP (for LAN UPnP sessions).
    pub coordinator_ip: Option<IpAddr>,
    /// Maximum supported bit depth for this group (`16` or `24`).
    pub max_bit_depth: u8,
    /// Speaker-reachable base URL (including base_path, no trailing slash).
    pub base_url: String,
    /// Coordinator/member IDs currently grouped together.
    pub member_ids: Vec<String>,
    /// Sonos Cloud playback session id when this binding is a cloud session.
    pub remote_session_id: Option<String>,
}

/// Immutable snapshot of a session passed into [`SpeakerTransport`] calls.
#[derive(Clone)]
pub struct SessionHandle {
    /// Unique session id.
    pub session_id: String,
    /// Random 256-bit revocable HMAC key for this session's media/cover URLs.
    pub session_secret: [u8; 32],
    /// Owning user context.
    pub user: UserContext,
    /// Speaker-reachable base URL (including base_path, no trailing slash).
    pub base_url: String,
    /// Room maximum bit depth ceiling (`16` or `24`).
    pub max_bit_depth: u8,
    /// Current queued tracks.
    pub tracks: Vec<SpeakerTrack>,
    /// Zero-based index of the current track in `tracks`.
    pub current_index: usize,
    /// Current playback position in milliseconds.
    pub position_ms: u64,
    /// Monotonic queue version.
    pub queue_version: u64,
    /// Cancelled when the session is revoked or torn down.
    pub cancel: CancellationToken,
    /// Shared registry for checking newer room owners during teardown (internal).
    pub(crate) sessions: Weak<RwLock<super::SessionRegistry>>,
    /// Shared rollback state for a pending Cloud start (internal).
    pub(crate) cloud_rollback: CloudRollbackSlot,
}

impl std::fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionHandle")
            .field("session_id", &self.session_id)
            .field("session_secret", &"[REDACTED]")
            .field("user", &self.user)
            .field("base_url", &self.base_url)
            .field("max_bit_depth", &self.max_bit_depth)
            .field("tracks_len", &self.tracks.len())
            .field("current_index", &self.current_index)
            .field("position_ms", &self.position_ms)
            .field("queue_version", &self.queue_version)
            .finish()
    }
}

/// Failures surfaced by speaker transports and [`SpeakerService`](super::SpeakerService).
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum SpeakerError {
    /// Speaker playback is disabled in Settings.
    #[error("Sonos speaker playback is turned off in Settings")]
    Disabled,
    /// Caller does not have permission to control speakers or this session.
    #[error("{0}")]
    Forbidden(String),
    /// The caller's Sonos account is not linked or needs reconnecting.
    #[error("{0}")]
    NotLinked(String),
    /// Session or room does not exist.
    #[error("{0}")]
    NotFound(String),
    /// Caller sent invalid parameters.
    #[error("{0}")]
    InvalidInput(String),
    /// Could not determine a LAN address speakers can reach.
    #[error(
        "Speakers cannot reach this server at its current address. Set Local server address in Settings > Hardware > Sonos (for example http://192.168.1.10:8688)."
    )]
    NoReachableAddress,
    /// Speaker or network did not respond as expected.
    #[error("{0}")]
    Unreachable(String),
    /// Too many active speaker sessions or queued tracks.
    #[error("{0}")]
    Capacity(String),
    /// Internal failure.
    #[error("{0}")]
    Internal(String),
}

/// Driver boundary implemented once per speaker transport (`SonosLan`, and
/// `SonosCloud` in Phase 2).
pub trait SpeakerTransport: Send + Sync {
    /// Which transport this driver implements.
    fn kind(&self) -> SpeakerTransportKind;

    /// Discover or fetch selectable rooms for `user`. When `bypass_cache` is
    /// true (admin discover), performs a fresh probe.
    fn list_rooms(
        &self,
        user: &UserContext,
        bypass_cache: bool,
    ) -> BoxFuture<'_, Result<Vec<SpeakerRoom>, SpeakerError>>;

    /// Load `session`'s queue onto `room` starting at `start_idx` and `pos_ms`.
    fn load_and_play(
        &self,
        session: &SessionHandle,
        room: &SpeakerRoom,
        start_idx: usize,
        pos_ms: u64,
        play: bool,
    ) -> BoxFuture<'_, Result<TransportBinding, SpeakerError>>;

    /// Execute a transport command (play/pause/skip/seek/volume/mute/jump).
    fn send_command(
        &self,
        session: &SessionHandle,
        binding: &TransportBinding,
        cmd: TransportCommand,
    ) -> BoxFuture<'_, Result<(), SpeakerError>>;

    /// Synchronize queue edits after `current_index` without interrupting playback.
    fn sync_queue(
        &self,
        session: &SessionHandle,
        binding: &TransportBinding,
        current_index: usize,
    ) -> BoxFuture<'_, Result<(), SpeakerError>>;

    /// Update room grouping membership around `coordinator_id`.
    fn set_group_members(
        &self,
        user: &UserContext,
        session: &SessionHandle,
        coordinator_id: &str,
        member_ids: &[String],
    ) -> BoxFuture<'_, Result<Vec<String>, SpeakerError>>;

    /// End control of `binding`. When `stop_speaker` is true, stops playback on
    /// the device; when false, lets the speaker play out its loaded queue.
    fn teardown(
        &self,
        session: &SessionHandle,
        binding: &TransportBinding,
        stop_speaker: bool,
    ) -> BoxFuture<'_, Result<(), SpeakerError>>;
}
