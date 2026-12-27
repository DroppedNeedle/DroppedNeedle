//! Playback-reporting and listening-settings request and response shapes.
//!
//! ListenBrainz links never carry the token: the status shape holds the
//! username only.
//!
//! Native shapes for the playback reporting routes. Field names keep the
//! scrobble and now-playing vocabulary the web player already uses; validation
//! (timestamp bounds, non-negative durations) lives in the services, not
//! here, because it needs the clock.

use std::collections::HashMap;

use droppedneedle_kernel::events::StreamHello;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use super::events::PlaySource;
use super::events::{PlayEnd, PlayOrigin};
use super::ports::Visibility;
use crate::remotes::models::SourceName;

/// Default playback source: the local library.
fn default_source() -> String {
    "local".to_owned()
}

/// Where a session's track plays from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSource {
    /// A library track.
    #[default]
    Local,
    /// A YouTube pick standing in for a library track.
    Youtube,
    /// The admin's Jellyfin server.
    Jellyfin,
    /// The admin's Navidrome server.
    Navidrome,
    /// The admin's Plex server.
    Plex,
}

impl PlaybackSource {
    /// Lowercase wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Youtube => "youtube",
            Self::Jellyfin => "jellyfin",
            Self::Navidrome => "navidrome",
            Self::Plex => "plex",
        }
    }

    /// The media server a play from this source is reported to, if any.
    pub fn remote(self) -> Option<SourceName> {
        match self {
            Self::Local | Self::Youtube => None,
            Self::Jellyfin => Some(SourceName::Jellyfin),
            Self::Navidrome => Some(SourceName::Navidrome),
            Self::Plex => Some(SourceName::Plex),
        }
    }
}

/// Default reporting device slug.
fn default_device() -> String {
    "web".to_owned()
}

// ---------------------------------------------------------------------------
// Session lifecycle: start / progress / stop
// ---------------------------------------------------------------------------

/// Open a playback session for one track.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaybackStartRequest {
    /// The library track id for `local` and `youtube`; for a media server,
    /// that server's item id (the Plex rating key).
    pub track_id: String,
    /// Where the track plays from.
    #[serde(default)]
    pub source: PlaybackSource,
    /// Reporting device slug.
    #[serde(default = "default_device")]
    pub device: String,
    /// Where playback starts in milliseconds, when not at the beginning (a
    /// resumed track). Read for media-server plays only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<i64>,
    /// Track length in milliseconds, when the player knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

/// Answer to a session start.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaybackStartResponse {
    /// Always true: reporting never fails the player.
    pub accepted: bool,
    /// Session key (`user_id:device:track_id`), for log correlation.
    pub session: String,
}

/// Heartbeat for a live session: keeps presence alive and the scrubber live.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaybackProgressRequest {
    /// The library track id for `local` and `youtube`; for a media server,
    /// that server's item id (the Plex rating key).
    pub track_id: String,
    /// Where the track plays from.
    #[serde(default)]
    pub source: PlaybackSource,
    /// Reporting device slug.
    #[serde(default = "default_device")]
    pub device: String,
    /// Position in milliseconds, when the player knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<i64>,
    /// Track length in milliseconds, when the player knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// True while paused.
    #[serde(default)]
    pub is_paused: bool,
}

/// Answer to a progress heartbeat.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaybackProgressResponse {
    /// Always true: reporting never fails the player.
    pub accepted: bool,
}

/// Close a session. A library play past the scrobble threshold counts.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaybackStopRequest {
    /// The library track id for `local` and `youtube`; for a media server,
    /// that server's item id (the Plex rating key).
    pub track_id: String,
    /// Where the track plays from.
    #[serde(default)]
    pub source: PlaybackSource,
    /// Reporting device slug.
    #[serde(default = "default_device")]
    pub device: String,
    /// Final position in milliseconds, when the player knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<i64>,
    /// Where this play started in milliseconds, for a resumed track; absent
    /// means the beginning. Read for media-server plays only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_position_ms: Option<i64>,
    /// Track length in milliseconds, when the player knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// Skip the scrobble even past threshold (private session). A media
    /// server counts a play by its own rule.
    #[serde(default)]
    pub ignore_scrobble: bool,
}

/// Answer to a stop report.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaybackStopResponse {
    /// Always true: reporting never fails the player.
    pub accepted: bool,
    /// True when the play counted (history recorded, forwarding attempted).
    /// Always false for a media-server play: the web player's scrobble
    /// submit records that one.
    pub scrobbled: bool,
}

// ---------------------------------------------------------------------------
// How a playback ended
// ---------------------------------------------------------------------------

/// How one web-player playback ended. A record of its own, never a play:
/// what counts as a play is the scrobble submit's.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaybackEventRequest {
    /// The library track played, for a playback from the library. Files the
    /// event under that track, whose own recording and release group
    /// replace any sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
    /// Track title, 1 to 1024 characters.
    pub track_name: String,
    /// Artist name, 1 to 1024 characters.
    pub artist_name: String,
    /// Recording MBID the source gave, for a playback from anywhere else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_mbid: Option<String>,
    /// Where the audio came from.
    pub source: PlaySource,
    /// When the playback started, unix seconds.
    pub started_at: i64,
    /// What the sender's own clock said as it sent this, unix milliseconds.
    /// The server then files the start by its own clock however wrong that
    /// one is. Up to a minute behind, the report may only have been on its
    /// way: that much is left as sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at_ms: Option<i64>,
    /// Time heard in milliseconds, seeks left out.
    pub listened_ms: i64,
    /// Track length in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// How it ended.
    pub ended_by: PlayEnd,
    /// What it was started from.
    pub came_from: PlayOrigin,
    /// The album, playlist or station it was started from, when named: the
    /// id as the page that started the play named it (a library id, a
    /// MusicBrainz id or a media server's id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub came_from_id: Option<String>,
    /// Whether the playback also counted as a play.
    pub counted: bool,
}

// ---------------------------------------------------------------------------
// Native scrobble submit / now-playing forward
// ---------------------------------------------------------------------------

/// Case-insensitive deserializer for optional [`PlaySource`] fields so clients
/// sending `"Navidrome"` or `"Plex"` parse into the typed enum while invalid
/// values still return 400.
fn deserialize_optional_play_source<'de, D>(deserializer: D) -> Result<Option<PlaySource>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<String> = Option::deserialize(deserializer)?;
    match raw {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let lower = trimmed.to_ascii_lowercase();
            serde_json::from_value(serde_json::Value::String(lower))
                .map(Some)
                .map_err(serde::de::Error::custom)
        }
    }
}

/// One native scrobble, by name.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ScrobbleSubmitRequest {
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Play time, unix seconds.
    pub timestamp: i64,
    /// What the sender's own clock said as it sent this, unix milliseconds.
    /// The server then files the start by its own clock however wrong that
    /// one is. Up to a minute behind, the report may only have been on its
    /// way: that much is left as sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at_ms: Option<i64>,
    /// Album title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_name: Option<String>,
    /// Track length in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// Recording MBID, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid: Option<String>,
    /// Release-group MBID, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    /// Playback source.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_play_source"
    )]
    pub source: Option<PlaySource>,
    /// The library track played. Files the play under that track, whose own
    /// recording and release group replace any sent. Only for a play from
    /// the library (source `local` or none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
}

/// One native now-playing forward, by name.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ScrobbleNowPlayingRequest {
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_name: Option<String>,
    /// Track length in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// Recording MBID, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid: Option<String>,
    /// Release-group MBID, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    /// Playback source.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_play_source"
    )]
    pub source: Option<PlaySource>,
}

/// Per-service forwarding outcome. Delivery runs in the background, so this
/// says the report is waiting to be sent, not that the service took it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ServiceResult {
    /// True when the report is waiting for that service. A scrobble waits
    /// in a kept queue and is sent, retried while the service is down,
    /// within two weeks of the play; a now-playing report is sent once.
    pub queued: bool,
    /// Why the report is not waiting (the play was not saved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Answer to a scrobble or now-playing forward.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ScrobbleResponse {
    /// Whether the play counted. Submit is true when history recorded it,
    /// even with no linked account, and false when the play could not be
    /// saved. Quirk (v2): now-playing is true only when at least one service
    /// has it.
    pub accepted: bool,
    /// Per-service outcomes, keyed by service name.
    #[serde(default)]
    pub services: HashMap<String, ServiceResult>,
}

// ---------------------------------------------------------------------------
// Now-playing presence
// ---------------------------------------------------------------------------

/// Native heartbeat.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NowPlayingHeartbeat {
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_name: Option<String>,
    /// Cover art address to report. Kept only when it is one of
    /// DroppedNeedle's own cover routes (a base path before `/api/v3/` is
    /// cut off) or an https image on Spotify, Deezer, Last.fm, TheAudioDB or
    /// YouTube; any other address is dropped.
    #[serde(default)]
    pub cover_url: String,
    /// Playback source.
    #[serde(default = "default_source")]
    pub source: String,
    /// Reporting device slug.
    #[serde(default = "default_device")]
    pub device: String,
    /// True while paused.
    #[serde(default)]
    pub is_paused: bool,
    /// Position in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_ms: Option<i64>,
    /// Track length in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

/// The answer to a heartbeat.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeartbeatAnswer {
    /// Where the event stream has got to for the caller.
    #[serde(flatten)]
    pub newest: StreamHello,
    /// The server's time as it answered, unix milliseconds, so a page that
    /// plays knows how far off its own clock is.
    pub now_ms: i64,
}

/// Query for clearing presence: which device stopped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NowPlayingDeleteQuery {
    /// Device slug. Defaults to `web`.
    #[serde(default)]
    pub device: Option<String>,
}

// ---------------------------------------------------------------------------
// Listening settings: scrobble preferences and the ListenBrainz link
// ---------------------------------------------------------------------------

/// One linked listening account. Never carries the secret, only the name.
/// Named apart from the remotes `ConnectionStatus` in the one OpenAPI
/// document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = ListeningLinkStatus)]
pub struct LinkStatus {
    /// Service name (`listenbrainz` here).
    pub service: String,
    /// Whether the link is active.
    #[serde(default)]
    pub enabled: bool,
    /// Linked username.
    #[serde(default)]
    pub username: String,
}

/// Per-user scrobble preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScrobblePreferences {
    /// Forward plays to Last.fm.
    #[serde(default)]
    pub scrobble_to_lastfm: bool,
    /// Forward plays to ListenBrainz.
    #[serde(default)]
    pub scrobble_to_listenbrainz: bool,
    /// Read-only: at least one admin-listed scrobble server is active for
    /// this caller. Set from the same read as the preferences.
    #[serde(default)]
    pub scrobble_to_servers: bool,
    /// Navidrome owns external forwarding for Navidrome plays.
    #[serde(default = "default_navidrome_delegation")]
    pub navidrome_handles_external_scrobbles: bool,
    /// Who sees what the user plays.
    #[serde(default = "default_visibility")]
    pub now_playing_visibility: Visibility,
    /// Standing intent to auto-request the personal mix.
    #[serde(default)]
    pub auto_request_personal_mix: bool,
    /// Standing-grant state for auto-request.
    #[serde(default = "default_mix_state")]
    pub auto_request_state: MixGrantState,
    /// Opt-in to count imported ListenBrainz listens in Your year.
    #[serde(default)]
    pub year_review_include_listens: bool,
    /// IANA timezone name for Listening Clock bucketing, or null to use the server timezone.
    #[serde(default)]
    pub timezone: Option<String>,
}

/// Where the user's personal-mix auto-request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MixGrantState {
    /// The toggle is off, or on with nothing asked yet.
    None,
    /// Waits for an admin.
    Pending,
    /// Approved, or the user needs no approval.
    Approved,
    /// An admin turned it down.
    Rejected,
    /// Approved once, then withdrawn.
    Revoked,
}

fn default_navidrome_delegation() -> bool {
    true
}

fn default_visibility() -> Visibility {
    Visibility::Full
}

fn default_mix_state() -> MixGrantState {
    MixGrantState::None
}

/// Partial prefs update: absent fields keep their stored values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(default)]
pub struct ScrobblePreferencesUpdate {
    /// New Last.fm forwarding switch.
    pub scrobble_to_lastfm: Option<bool>,
    /// New ListenBrainz forwarding switch.
    pub scrobble_to_listenbrainz: Option<bool>,
    /// New Navidrome delegation switch.
    pub navidrome_handles_external_scrobbles: Option<bool>,
    /// New presence visibility.
    pub now_playing_visibility: Option<Visibility>,
    /// New personal-mix auto-request intent.
    pub auto_request_personal_mix: Option<bool>,
    /// New Your year ListenBrainz opt-in switch.
    pub year_review_include_listens: Option<bool>,
    /// New IANA timezone name (`""` clears to server default; absent keeps existing).
    pub timezone: Option<String>,
}

/// ListenBrainz connect request. The username is required: it drives every
/// per-user read, and without it a "connected" account yields silently
/// empty discovery.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ListenBrainzConnectRequest {
    /// User token.
    pub user_token: String,
    /// ListenBrainz username.
    #[serde(default)]
    pub username: String,
    /// Replace the listening history kept from another ListenBrainz
    /// account with this one's. Without it, a link that would replace one
    /// answers 409 `HISTORY_ACCOUNT_DIFFERS` and stores nothing.
    #[serde(default)]
    pub replace_history: bool,
    /// Also ask ListenBrainz for a data export to import listening history.
    /// Off by default so linking only scrobbles until the person opts in.
    #[serde(default)]
    pub import_history: bool,
}

impl std::fmt::Debug for ListenBrainzConnectRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListenBrainzConnectRequest")
            .field("user_token", &"[REDACTED]")
            .field("username", &self.username)
            .field("replace_history", &self.replace_history)
            .field("import_history", &self.import_history)
            .finish()
    }
}

/// Why a scrobble service needs attention or is waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScrobbleIssue {
    /// The service rejected the user's session or token; reconnecting fixes it.
    SessionDisconnected,
    /// Last.fm rejected the server's API key; plays wait for an admin to fix it.
    ServerKeyRejected,
    /// The user reached Last.fm's daily scrobble limit; plays wait.
    DailyLimit,
    /// The service is temporarily unavailable or rate-limiting; plays wait.
    Retrying,
}

/// Scrobble forwarding health for one service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ServiceScrobbleStatus {
    /// When the last scrobble landed on this service, unix seconds.
    pub last_scrobbled_at: Option<i64>,
    /// Plays waiting in the queue to be sent to this service.
    pub waiting: i64,
    /// Current delivery problem, if any.
    pub issue: Option<ScrobbleIssue>,
}

/// Per-service scrobble forwarding health for the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScrobbleStatus {
    /// Last.fm scrobble health.
    pub lastfm: ServiceScrobbleStatus,
    /// ListenBrainz scrobble health.
    pub listenbrainz: ServiceScrobbleStatus,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deserialize_optional_play_source_handles_blank_mixed_case_null_and_invalid() {
        let parse = |body: serde_json::Value| serde_json::from_value::<ScrobbleSubmitRequest>(body);
        let base = |source: Option<serde_json::Value>| {
            let mut map = serde_json::Map::new();
            map.insert("track_name".into(), json!("Roads"));
            map.insert("artist_name".into(), json!("Portishead"));
            map.insert("timestamp".into(), json!(1_700_000_000));
            if let Some(val) = source {
                map.insert("source".into(), val);
            }
            serde_json::Value::Object(map)
        };

        assert_eq!(parse(base(None)).unwrap().source, None);
        assert_eq!(parse(base(Some(json!(null)))).unwrap().source, None);
        assert_eq!(parse(base(Some(json!("")))).unwrap().source, None);
        assert_eq!(parse(base(Some(json!("   ")))).unwrap().source, None);
        assert_eq!(
            parse(base(Some(json!("Navidrome")))).unwrap().source,
            Some(PlaySource::Navidrome)
        );
        assert_eq!(
            parse(base(Some(json!("Plex")))).unwrap().source,
            Some(PlaySource::Plex)
        );
        assert!(parse(base(Some(json!("not_a_real_source")))).is_err());

        let np: ScrobbleNowPlayingRequest = serde_json::from_value(json!({
            "track_name": "Roads",
            "artist_name": "Portishead",
            "source": "Navidrome"
        }))
        .unwrap();
        assert_eq!(np.source, Some(PlaySource::Navidrome));
    }
}
