//! Spotify OAuth: the redirect URI, browser-bound authorize states and the
//! per-user link. The authorize page's address and scopes are the providers'
//! Spotify client's.
//!
//! The redirect URI has a single source (issue #298). Authorize starts mint
//! two independent 32-byte CSPRNG tokens (`state` for Spotify's authorize URL
//! and `nonce` kept only in an `HttpOnly` cookie), bind both with the cookie's
//! transport slot (`__Secure-` vs plain) into a SHA-256 storage key in
//! `spotify_auth_requests`, and verify the cookie's `state` digest in constant
//! time in memory before touching SQLite. Links and states persist in SQLite
//! (see [`super::spotify_store`]); the admin app settings live in the
//! `spotify_settings` section ([`crate::settings::ConfigSpotifySettings`]).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use droppedneedle_auth::session::tokens::{hash_token, secret_eq};

/// OAuth callback path, as the callback's route annotation names it.
pub const SPOTIFY_CALLBACK_PATH: &str = "/api/v3/acquire/spotify/auth/callback";

/// How long an authorize state stays valid.
pub const STATE_TTL_SECS: i64 = 600;

/// Raw random bytes per minted OAuth `state` or cookie `nonce`.
const STATE_TOKEN_BYTES: usize = 32;
/// Unpadded base64url length for 32 random bytes (`ceil(32 * 4 / 3)`).
pub const STATE_TOKEN_LEN: usize = 43;
/// Lowercase SHA-256 hex digest length.
const STATE_HASH_LEN: usize = 64;
/// Upper bound on `query.state` hashed during in-memory verification.
const MAX_STATE_QUERY_LEN: usize = 128;

/// Which cookie slot carried the browser-binding token (`__Secure-` vs plain).
/// Including the slot in [`state_storage_key`] prevents a plain-HTTP cookie
/// tossed on the same host from satisfying an HTTPS-started OAuth flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieSlot {
    /// Plain `droppedneedle_spotify_state` cookie.
    Plain,
    /// `Secure`-marked `__Secure-droppedneedle_spotify_state` cookie.
    Secure,
}

impl CookieSlot {
    /// Slot corresponding to a `Secure` flag (`SecureMark::is_secure` or
    /// `CookieName::read_marked`).
    #[must_use]
    pub const fn from_secure(is_secure: bool) -> Self {
        if is_secure { Self::Secure } else { Self::Plain }
    }

    const fn tag(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Secure => "sec",
        }
    }
}

/// Exact cookie `Path` for `SPOTIFY_STATE_COOKIE`, normalized so `""`, `"/"`,
/// `"/music"`, and `"/music/"` all produce a single-slash path.
#[must_use]
pub fn spotify_state_cookie_path(base_path: &str) -> String {
    format!("{}{SPOTIFY_CALLBACK_PATH}", base_path.trim_end_matches('/'))
}

/// Mint one 32-byte CSPRNG token encoded as unpadded base64url (43 chars).
/// Fails closed if the OS random source is unavailable.
pub fn mint_oauth_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; STATE_TOKEN_BYTES];
    getrandom::fill(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Storage key for `spotify_auth_requests.state`: SHA-256 over the cookie
/// slot, OAuth `state`, and `HttpOnly` cookie `nonce`.
#[must_use]
pub fn state_storage_key(slot: CookieSlot, state: &str, nonce: &str) -> String {
    hash_token(&format!("spotify-v1:{}:{state}:{nonce}", slot.tag()))
}

/// Format the `HttpOnly` binding cookie value (`<sha256(state)>.<nonce>`).
#[must_use]
pub fn format_binding_cookie(state: &str, nonce: &str) -> String {
    format!("{}.{nonce}", hash_token(state))
}

/// Verify that `raw_cookie` binds `query_state` in constant time, returning
/// the cookie's secret `nonce` on success. Runs purely in memory so missing,
/// malformed, or mismatched callbacks never touch SQLite.
#[must_use]
pub fn verify_binding_cookie<'a>(raw_cookie: &'a str, query_state: &str) -> Option<&'a str> {
    if query_state.is_empty() || query_state.len() > MAX_STATE_QUERY_LEN {
        return None;
    }
    let (cookie_state_hash, cookie_nonce) = raw_cookie.split_once('.')?;
    if cookie_state_hash.len() != STATE_HASH_LEN
        || cookie_nonce.len() != STATE_TOKEN_LEN
        || !cookie_nonce
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return None;
    }
    let expected_hash = hash_token(query_state);
    secret_eq(cookie_state_hash, &expected_hash).then_some(cookie_nonce)
}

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
    let base_path = base_path.trim_end_matches('/');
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_path_and_redirect_uri_normalize_base_path() {
        assert_eq!(
            spotify_state_cookie_path(""),
            "/api/v3/acquire/spotify/auth/callback"
        );
        assert_eq!(
            spotify_state_cookie_path("/"),
            "/api/v3/acquire/spotify/auth/callback"
        );
        assert_eq!(
            spotify_state_cookie_path("/music"),
            "/music/api/v3/acquire/spotify/auth/callback"
        );
        assert_eq!(
            spotify_state_cookie_path("/music/"),
            "/music/api/v3/acquire/spotify/auth/callback"
        );
        assert_eq!(
            redirect_uri(
                SPOTIFY_CALLBACK_PATH,
                "",
                "https://music.example",
                "/music/"
            ),
            "https://music.example/music/api/v3/acquire/spotify/auth/callback"
        );
        assert_eq!(
            redirect_uri(SPOTIFY_CALLBACK_PATH, "", "https://music.example/", "/"),
            "https://music.example/api/v3/acquire/spotify/auth/callback"
        );
    }

    #[test]
    fn binding_cookie_round_trips_and_rejects_malformed_or_mismatched_values() {
        let state = mint_oauth_token().unwrap();
        let nonce = mint_oauth_token().unwrap();
        assert_eq!(state.len(), STATE_TOKEN_LEN);
        assert_eq!(nonce.len(), STATE_TOKEN_LEN);
        assert_ne!(state, nonce);

        let cookie = format_binding_cookie(&state, &nonce);
        assert_eq!(verify_binding_cookie(&cookie, &state), Some(nonce.as_str()));

        // Wrong state fails constant-time check.
        let other_state = mint_oauth_token().unwrap();
        assert_eq!(verify_binding_cookie(&cookie, &other_state), None);

        // Tampered hash character fails.
        let mut tampered = cookie.clone();
        let replacement = if tampered.starts_with('a') { 'b' } else { 'a' };
        tampered.replace_range(0..1, &replacement.to_string());
        assert_eq!(verify_binding_cookie(&tampered, &state), None);

        // Structural failures: missing dot, extra dot, empty nonce, wrong lengths, bad chars.
        let state_hash = hash_token(&state);
        assert_eq!(verify_binding_cookie(&state_hash, &state), None);
        assert_eq!(
            verify_binding_cookie(&format!("{state_hash}."), &state),
            None
        );
        assert_eq!(
            verify_binding_cookie(&format!("{state_hash}.{nonce}.extra"), &state),
            None
        );
        assert_eq!(
            verify_binding_cookie(&format!("{state_hash}.short"), &state),
            None
        );
        assert_eq!(
            verify_binding_cookie(&format!("short.{nonce}"), &state),
            None
        );
        let mut bad_char_nonce = nonce.clone();
        bad_char_nonce.replace_range(0..1, "!");
        assert_eq!(
            verify_binding_cookie(&format!("{state_hash}.{bad_char_nonce}"), &state),
            None
        );
        assert_eq!(verify_binding_cookie(&cookie, ""), None);
        let huge = "a".repeat(MAX_STATE_QUERY_LEN + 1);
        assert_eq!(verify_binding_cookie(&cookie, &huge), None);
    }

    #[test]
    fn state_storage_key_binds_slot_state_and_nonce() {
        let state = mint_oauth_token().unwrap();
        let nonce_a = mint_oauth_token().unwrap();
        let nonce_b = mint_oauth_token().unwrap();
        let other_state = mint_oauth_token().unwrap();

        let sec_a = state_storage_key(CookieSlot::Secure, &state, &nonce_a);
        let plain_a = state_storage_key(CookieSlot::Plain, &state, &nonce_a);
        let sec_b = state_storage_key(CookieSlot::Secure, &state, &nonce_b);
        let sec_other = state_storage_key(CookieSlot::Secure, &other_state, &nonce_a);

        assert_eq!(sec_a.len(), STATE_HASH_LEN);
        assert_eq!(
            sec_a,
            state_storage_key(CookieSlot::Secure, &state, &nonce_a)
        );
        assert_ne!(sec_a, plain_a, "slot must separate __Secure- and plain");
        assert_ne!(sec_a, sec_b, "nonce must separate storage keys");
        assert_ne!(sec_a, sec_other, "state must separate storage keys");
        assert_eq!(CookieSlot::from_secure(true), CookieSlot::Secure);
        assert_eq!(CookieSlot::from_secure(false), CookieSlot::Plain);
    }
}
