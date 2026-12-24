//! Wire shapes for the imports and health routes.
//!
//! One shape per concept, all snake_case. Handlers render these as-is.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Admin-configured read-only Lidarr import connection. Not a management
/// integration.
// Debug is hand-written below: the API key never appears in debug output.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LidarrConnectionSettings {
    /// Lidarr base URL, normalised to a bare origin.
    pub url: String,
    /// API key, Fernet-encrypted at rest, masked on read.
    pub api_key: String,
}

impl std::fmt::Debug for LidarrConnectionSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LidarrConnectionSettings")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

/// Result of testing submitted Lidarr credentials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LidarrTestResponse {
    /// True when the probe authenticated.
    pub valid: bool,
    /// Lidarr version from `system/status`, when the probe reached it.
    pub version: Option<String>,
    /// User-safe summary. Never echoes the URL or host.
    pub message: String,
}

/// One monitored Lidarr artist annotated for the requesting user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LidarrArtistCandidate {
    /// MusicBrainz artist MBID (`foreignArtistId`).
    pub mbid: String,
    /// Artist name as Lidarr reports it.
    pub name: String,
    /// Lidarr `monitorNewItems`: `none` or `all`.
    pub monitor_new_items: String,
    /// True when the user already follows this MBID.
    pub already_following: bool,
    /// True when importing would arm auto-download (`all`).
    pub would_auto_download: bool,
}

/// Candidate list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LidarrArtistListResponse {
    /// Monitored artists with valid MBIDs.
    pub artists: Vec<LidarrArtistCandidate>,
    /// Count of `artists`.
    pub total: i64,
}

/// Import selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LidarrImportRequest {
    /// MBIDs to import; unknown or unmonitored entries are ignored.
    pub selected_mbids: Vec<String>,
}

/// Import summary. `imported` counts brand-new
/// follows only; `already_following` is the disjoint pre-existing subset;
/// `auto_download_enabled` counts brand-new auto-download follows only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LidarrImportResponse {
    /// Brand-new follows created.
    pub imported: i64,
    /// Selected MBIDs already followed before this import.
    pub already_following: i64,
    /// Selected entries that were not valid MBIDs.
    pub skipped_invalid: i64,
    /// Brand-new follows with auto-download armed.
    pub auto_download_enabled: i64,
}

/// Admin Spotify app settings (issue #298).
// Debug is hand-written below: the client secret never appears in debug output.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifySettings {
    /// Spotify app client id, returned unmasked.
    pub client_id: String,
    /// Spotify app secret, encrypted at rest, masked on read.
    pub client_secret: String,
    /// Master switch for Spotify OAuth.
    pub enabled: bool,
    /// Optional absolute origin the OAuth redirect URI is built from.
    pub spotify_redirect_origin: String,
}

impl std::fmt::Debug for SpotifySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpotifySettings")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("enabled", &self.enabled)
            .field("spotify_redirect_origin", &self.spotify_redirect_origin)
            .finish()
    }
}

/// The computed OAuth redirect URI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyRedirectUri {
    /// Byte-exact URI registered in the Spotify dashboard.
    pub redirect_uri: String,
}

/// Authorize URL for the caller's Spotify link flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyAuthUrlResponse {
    /// `accounts.spotify.com/authorize` URL with state.
    pub auth_url: String,
}

/// One owned Spotify playlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyPlaylistItem {
    /// Spotify playlist id.
    pub id: String,
    /// Playlist name.
    pub name: String,
    /// Playlist description.
    pub description: String,
    /// Track total from the `items`/`tracks` dict quirk.
    pub track_count: i64,
    /// Picked cover URL, smallest image at least 250 wide.
    pub cover_url: Option<String>,
    /// Owner display name.
    pub owner: String,
    /// Internal playlist id when already imported, else null.
    pub imported_playlist_id: Option<String>,
    /// The imported playlist is kept in sync.
    pub synced: bool,
}

/// Owned playlists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyPlaylistListResponse {
    /// Playlists owned by the caller's Spotify account.
    pub playlists: Vec<SpotifyPlaylistItem>,
    /// The caller's Liked Songs.
    pub liked_songs: SpotifyLikedSongs,
    /// The caller's saved albums.
    pub saved_albums: SpotifySavedAlbums,
    /// The artists the caller follows.
    pub followed_artists: SpotifyFollowedArtists,
}

/// Whether the caller's Spotify link carries the OAuth scope for an import
/// surface. A link made before a scope was added keeps working for other
/// surfaces until the user reconnects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpotifyScopeAccess {
    /// The link carries the required scope.
    Ready,
    /// The link predates the scope; the user must connect Spotify again.
    NeedsReconnect,
}

impl SpotifyScopeAccess {
    /// Access for a link based on whether it carries the required scope.
    pub fn from_ready(ready: bool) -> Self {
        if ready {
            Self::Ready
        } else {
            Self::NeedsReconnect
        }
    }
}

/// The caller's Liked Songs, as the Import page lists them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyLikedSongs {
    /// Whether the link may read them.
    pub access: SpotifyScopeAccess,
    /// How many there are, when the link may read them.
    pub track_count: Option<i64>,
    /// Internal playlist id when already imported, else null.
    pub imported_playlist_id: Option<String>,
    /// The imported playlist is kept in sync.
    pub synced: bool,
}

/// The caller's saved albums, as the Import page lists them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifySavedAlbums {
    /// Whether the link may read them: the permission Liked Songs needs.
    pub access: SpotifyScopeAccess,
    /// How many there are, when the link may read them.
    pub album_count: Option<i64>,
    /// An import of them is queued or running.
    pub importing: bool,
    /// Why the latest import failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<super::jobs::ImportFailureReason>,
}

/// The artists the caller follows on Spotify, as the Import page lists them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyFollowedArtists {
    /// Whether the link may read them (`user-follow-read`).
    pub access: SpotifyScopeAccess,
    /// How many there are, when the link may read them.
    pub artist_count: Option<i64>,
    /// An import of them is queued or running.
    pub importing: bool,
    /// Why the latest import failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<super::jobs::ImportFailureReason>,
}

/// The caller's own Spotify link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyLink {
    /// A link is stored.
    pub linked: bool,
    /// The Spotify account's display name, when linked.
    pub username: Option<String>,
    /// Whether the link may read Liked Songs and saved albums; null when not linked.
    pub liked_songs: Option<SpotifyScopeAccess>,
    /// Whether the link may read followed artists; null when not linked.
    pub followed_artists: Option<SpotifyScopeAccess>,
}

/// Import start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyImportRequest {
    /// Name for the internal playlist record.
    pub name: String,
}

/// Import acknowledgement. The populate runs
/// as the `spotify:import` durable job; the id is usable immediately.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyImportResponse {
    /// Internal playlist id.
    pub playlist_id: String,
}

/// Live slskd client status. The mount check belongs to the downloads
/// module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SlskdStatusResponse {
    /// Credentials/URL present.
    pub configured: bool,
    /// Live probe answered.
    pub reachable: bool,
    /// slskd version, when the probe reached it.
    pub version: Option<String>,
    /// User-safe summary.
    pub message: String,
    /// The downloads mount, once the first probe pass checked it.
    pub mount: Option<DownloadsMountView>,
    /// One plain sentence when the mount looks fine but cannot see slskd's
    /// finished downloads, with what to change.
    pub mount_advisory: Option<String>,
    /// slskd's own downloads folder (in slskd's container), when slskd
    /// reported it.
    pub slskd_downloads_dir: Option<String>,
    /// The folder DroppedNeedle reads: the mount plus the downloads
    /// subfolder.
    pub effective_downloads_path: Option<String>,
}

/// The slskd downloads folder as DroppedNeedle sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DownloadsMountView {
    /// The folder exists and is writable.
    pub ok: bool,
    /// Imports can move files into a library root in one step. When false
    /// they copy and then delete, which is slower but still works.
    pub move_supported: bool,
    pub reason: super::mount::MountReason,
    /// The mount path inside DroppedNeedle's container.
    pub path: String,
}

/// Live Usenet client (SABnzbd or NZBGet) status against the saved config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UsenetStatusResponse {
    /// True when the saved config probes clean.
    pub valid: bool,
    /// Client version, when the probe reached it.
    pub version: Option<String>,
    /// User-safe summary.
    pub message: String,
    /// Category list, when the probe reached it.
    pub categories: Vec<String>,
    /// Completed dir (the mount hint), when the probe reached it.
    pub complete_dir: Option<String>,
}
