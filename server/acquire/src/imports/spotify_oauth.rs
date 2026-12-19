//! Spotify OAuth: the redirect URI, authorize states and the per-user
//! link. The authorize page's address and scopes are the providers'
//! Spotify client's.
//!
//! The redirect URI has a single source (issue #298). Links and states persist
//! in SQLite (see
//! [`super::spotify_store`]); the admin app settings live in the
//! `spotify_settings` section ([`crate::settings::ConfigSpotifySettings`]).

/// OAuth callback path, as the callback's route annotation names it.
pub const SPOTIFY_CALLBACK_PATH: &str = "/api/v3/acquire/spotify/auth/callback";

/// How long an authorize state stays valid.
pub const STATE_TTL_SECS: i64 = 600;

/// Build the Spotify OAuth redirect URI, the single source of truth
/// (issue #298). The authorize call,
/// the token exchange, and the admin display endpoint all derive through
/// here so the value matches the dashboard byte-for-byte. An
/// admin-configured origin wins; empty keeps the request-derived base. The
/// deployment base path lands between origin and callback exactly once.
/// `callback_path` is [`SPOTIFY_CALLBACK_PATH`]; the upgrade tool also
/// builds v2's address with it.
pub fn redirect_uri(
    callback_path: &str,
    configured_origin: &str,
    request_base_url: &str,
    base_path: &str,
) -> String {
    let origin = configured_origin.trim();
    let base = if origin.is_empty() {
        request_base_url.trim_end_matches('/').to_owned()
    } else {
        origin.trim_end_matches('/').to_owned()
    };
    if base_path.is_empty() || base.ends_with(base_path) {
        format!("{base}{callback_path}")
    } else {
        format!("{base}{base_path}{callback_path}")
    }
}

/// One stored per-user Spotify link.
/// Debug is hand-written: the tokens never appear in debug output.
#[derive(Clone, PartialEq)]
pub struct SpotifyConnection {
    /// OAuth access token.
    pub access_token: String,
    /// OAuth refresh token.
    pub refresh_token: String,
    /// Expiry as Unix seconds.
    pub expires_at_unix: i64,
    /// Display name (`display_name`, else id, else `Spotify`).
    pub username: String,
    /// Spotify user id, seeding the owner filter.
    pub spotify_user_id: String,
    /// The scopes Spotify granted, space separated. Empty on a link made
    /// before they were kept, which was granted the older list without
    /// Liked Songs.
    pub scopes: String,
}

impl SpotifyConnection {
    /// Whether the link may read the user's Liked Songs.
    pub fn reads_liked_songs(&self) -> bool {
        self.has_scope(droppedneedle_providers::spotify::LIKED_SONGS_SCOPE)
    }

    /// Whether the link may read the artists the user follows.
    pub fn reads_followed_artists(&self) -> bool {
        self.has_scope(droppedneedle_providers::spotify::FOLLOWED_ARTISTS_SCOPE)
    }

    fn has_scope(&self, wanted: &str) -> bool {
        self.scopes.split_whitespace().any(|scope| scope == wanted)
    }
}

impl std::fmt::Debug for SpotifyConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpotifyConnection")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at_unix", &self.expires_at_unix)
            .field("username", &self.username)
            .field("spotify_user_id", &self.spotify_user_id)
            .field("scopes", &self.scopes)
            .finish()
    }
}

/// One pending authorization: who asked, and the exact redirect URI the
/// authorize step sent, which the token exchange must repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAuth {
    /// The user linking their account.
    pub user_id: String,
    /// Redirect URI sent to Spotify's authorize page.
    pub redirect_uri: String,
}
