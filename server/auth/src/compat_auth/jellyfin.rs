//! Jellyfin auth contract: token extraction order, 401s with empty
//! bodies, and the login echo.
//!
//! Tokens arrive as `Token="..."` inside `Authorization` (or the legacy
//! `X-Emby-Authorization`), as `X-Emby-Token` / `X-MediaBrowser-Token`,
//! or as `?ApiKey=` / `?api_key=`, in that order. Unknown or missing
//! tokens fail 401 and never raise. `AuthenticateByName` takes the app
//! password as `Pw` and echoes it verbatim as `AccessToken` alongside a
//! fresh `SessionInfo` and the full non-null user object strict clients
//! (Finamp, Manet) hard-cast on.

use sha2::{Digest, Sha256};

use super::prod::{CompatPasswords, SecretMatch};

/// Stable server id: `sha256("droppedneedle-jellyfin-server")` hex,
/// first 32 chars (v2 `models.py` parity, restart-stable).
pub fn server_id() -> String {
    hex::encode(Sha256::digest(b"droppedneedle-jellyfin-server"))[..32].to_owned()
}

/// Unauthorized, the only auth failure status. Bodies are always empty.
pub const UNAUTHORIZED: u16 = 401;

/// v2 length caps, kept verbatim.
pub const MAX_USERNAME_LENGTH: usize = 256;
/// v2 length caps, kept verbatim.
pub const MAX_AUTH_VALUE_LENGTH: usize = 1024;
/// v2 length caps, kept verbatim.
pub const MAX_CLIENT_NAME_LENGTH: usize = 256;

/// Minimal user view the login echo needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinUser {
    /// `auth_users.id`.
    pub id: String,
    /// Lowercased login identifier.
    pub username: Option<String>,
    /// Preferred casing for display.
    pub username_display: Option<String>,
    /// Display name fallback.
    pub display_name: String,
    /// `user`, `trusted`, or `admin`.
    pub role: String,
    /// The account's library setting, read with the role.
    pub library: crate::LibrarySetting,
    /// When the app password that proved this user was last used, unix
    /// seconds, as stored before this request. `None` before its first
    /// recorded use.
    pub last_used_at: Option<i64>,
}

/// Display name rule: display casing, else username, else display name.
/// Empty strings count as absent (v2 `or`-chain parity).
pub fn effective_name(user: &JellyfinUser) -> &str {
    user.username_display
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| user.username.as_deref().filter(|name| !name.is_empty()))
        .unwrap_or(user.display_name.as_str())
}

/// Auth-relevant request inputs for extraction.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct JellyfinRequest<'a> {
    /// `Authorization` header value.
    pub authorization: Option<&'a str>,
    /// Legacy `X-Emby-Authorization` header value.
    pub emby_authorization: Option<&'a str>,
    /// `X-Emby-Token` header value.
    pub emby_token: Option<&'a str>,
    /// `X-MediaBrowser-Token` header value.
    pub mediabrowser_token: Option<&'a str>,
    /// `?ApiKey=` query value.
    pub query_apikey: Option<&'a str>,
    /// `?api_key=` query value.
    pub query_api_key: Option<&'a str>,
}

impl std::fmt::Debug for JellyfinRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JellyfinRequest")
            .field("authorization", &self.authorization.map(|_| "[REDACTED]"))
            .field(
                "emby_authorization",
                &self.emby_authorization.map(|_| "[REDACTED]"),
            )
            .field("emby_token", &self.emby_token.map(|_| "[REDACTED]"))
            .field(
                "mediabrowser_token",
                &self.mediabrowser_token.map(|_| "[REDACTED]"),
            )
            .field("query_apikey", &self.query_apikey.map(|_| "[REDACTED]"))
            .field("query_api_key", &self.query_api_key.map(|_| "[REDACTED]"))
            .finish()
    }
}

fn media_browser_header<'a>(request: &'a JellyfinRequest<'a>) -> &'a str {
    request
        .authorization
        .filter(|header| !header.is_empty())
        .or_else(|| {
            request
                .emby_authorization
                .filter(|header| !header.is_empty())
        })
        .unwrap_or("")
}

/// Find `Key="value"` in a header (first match, v2 regex parity).
fn find_quoted(header: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let start = header.find(needle.as_str())? + needle.len();
    let end = header[start..].find('"')? + start;
    Some(header[start..end].to_owned())
}

/// Extract the token: header `Token="..."` (non-empty), then the two
/// direct headers, then the two query keys. Empty values fall through.
pub fn extract_token(request: &JellyfinRequest) -> Option<String> {
    let header = media_browser_header(request);
    if !header.is_empty()
        && let Some(token) = find_quoted(header, "Token")
        && !token.is_empty()
    {
        return Some(token);
    }
    for value in [request.emby_token, request.mediabrowser_token]
        .into_iter()
        .flatten()
    {
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    for value in [request.query_apikey, request.query_api_key]
        .into_iter()
        .flatten()
    {
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

/// Extract `Client="..."` from the media-browser header.
pub fn extract_client(request: &JellyfinRequest) -> Option<String> {
    find_quoted(media_browser_header(request), "Client")
}

/// Extract `(Device, DeviceId)` from the media-browser header.
pub fn extract_device(request: &JellyfinRequest) -> (Option<String>, Option<String>) {
    let header = media_browser_header(request);
    (
        find_quoted(header, "Device"),
        find_quoted(header, "DeviceId"),
    )
}

/// Extract `Version="..."`, the app's own version, from the media-browser
/// header.
pub fn extract_version(request: &JellyfinRequest) -> Option<String> {
    find_quoted(media_browser_header(request), "Version")
}

/// Store failure. The router maps this to 500 with an empty body, never
/// to 401: a broken store must not look like bad credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinStoreError;

/// Auth denial: always 401 with an empty body. A revoked app password
/// answers the same on the wire; only [`JellyfinDenied::is_revoked`] tells
/// it apart, so the caller can keep it out of the address's lockout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JellyfinDenied {
    status: u16,
    revoked: bool,
}

impl JellyfinDenied {
    /// The 401 denial.
    pub fn unauthorized() -> Self {
        Self {
            status: UNAUTHORIZED,
            revoked: false,
        }
    }

    /// The 401 denial of an app password that was revoked.
    pub fn revoked() -> Self {
        Self {
            status: UNAUTHORIZED,
            revoked: true,
        }
    }

    /// The credential store failed: 500, never a 401 that would count
    /// toward the caller's lockout.
    pub fn unavailable() -> Self {
        Self {
            status: 500,
            revoked: false,
        }
    }

    /// The wire status (401, or 500 for a store failure).
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Whether the credential was a revoked app password rather than a
    /// guess.
    pub fn is_revoked(&self) -> bool {
        self.revoked
    }

    /// The wire body (always empty).
    pub fn body(&self) -> &'static [u8] {
        b""
    }
}

/// `AuthenticateByName`: check the username plus app password.
pub async fn authenticate_by_name(
    store: &CompatPasswords,
    username: &str,
    password: &str,
    client: Option<&str>,
) -> Result<JellyfinUser, JellyfinDenied> {
    if password.is_empty()
        || password.len() > MAX_AUTH_VALUE_LENGTH
        || username.len() > MAX_USERNAME_LENGTH
        || client.is_some_and(|value| value.len() > MAX_CLIENT_NAME_LENGTH)
    {
        return Err(JellyfinDenied::unauthorized());
    }
    let found = store
        .match_credentials(username, password)
        .await
        .map_err(|_| JellyfinDenied::unavailable())?;
    let user = live_or_denied(found)?;
    store.note_use(password, client).await;
    Ok(user)
}

/// Resolve a request token to its user. `None`, empty, overlong, unknown
/// and revoked tokens all deny identically on the wire.
pub async fn resolve_token(
    store: &CompatPasswords,
    token: Option<&str>,
) -> Result<JellyfinUser, JellyfinDenied> {
    let Some(token) = token else {
        return Err(JellyfinDenied::unauthorized());
    };
    if token.is_empty() || token.len() > MAX_AUTH_VALUE_LENGTH {
        return Err(JellyfinDenied::unauthorized());
    }
    let found = store
        .match_secret(token)
        .await
        .map_err(|_| JellyfinDenied::unavailable())?;
    let user = live_or_denied(found)?;
    store.note_use(token, None).await;
    Ok(user)
}

/// Finish resolving a token whose [`SecretMatch`] was already read by an outer
/// layer (the compat rate limiter). Runs the same length checks, denial
/// mapping, and throttled `last_used_at` stamp as [`resolve_token`].
pub async fn finish_token(
    store: &CompatPasswords,
    token: Option<&str>,
    found: SecretMatch,
) -> Result<JellyfinUser, JellyfinDenied> {
    let Some(token) = token else {
        return Err(JellyfinDenied::unauthorized());
    };
    if token.is_empty() || token.len() > MAX_AUTH_VALUE_LENGTH {
        return Err(JellyfinDenied::unauthorized());
    }
    let user = live_or_denied(found)?;
    store.note_use(token, None).await;
    Ok(user)
}

fn live_or_denied(found: SecretMatch) -> Result<JellyfinUser, JellyfinDenied> {
    match found {
        SecretMatch::Live(user) => Ok(user),
        SecretMatch::Revoked(_) => Err(JellyfinDenied::revoked()),
        SecretMatch::Unknown => Err(JellyfinDenied::unauthorized()),
    }
}

/// Facts for the fresh `SessionInfo` in the login echo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFacts {
    /// Random uuid-hex session id (caller-generated).
    pub id: String,
    /// Client label from the auth header.
    pub client: Option<String>,
    /// Device name from the auth header.
    pub device_name: Option<String>,
    /// Device id from the auth header.
    pub device_id: Option<String>,
    /// The time of this sign-in as Jellyfin writes a date
    /// (`2026-09-28T12:00:00.1234560Z`): the user's `LastLoginDate` and
    /// `LastActivityDate`, and the session's `LastActivityDate`.
    pub signed_in_at: String,
    /// `Version` from the auth header, the app's own version.
    pub application_version: Option<String>,
    /// The caller's own address as the server resolved it, empty when it
    /// could not. Never another caller's.
    pub remote_end_point: String,
}

/// The policy values that are not the same for every user at every moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyFacts {
    /// Transcoding is switched on and ffmpeg is present, so a request for
    /// transcoded audio is served.
    pub audio_transcoding: bool,
    /// The admin's setting for who may download library files admits this
    /// user.
    pub content_downloading: bool,
}

/// The date Jellyfin 10.10.6 sends for "never" (.NET's `DateTime.MinValue`).
const NEVER: &str = "0001-01-01T00:00:00.0000000Z";

/// Render the login echo: full non-null user object, the app password
/// echoed verbatim as `AccessToken`, fresh `SessionInfo`. Key order and
/// `None`-stripping match v2 (`msgspec` struct order, `None` dropped).
///
/// Every key Jellyfin 10.10.6 sends is here (checked against its recorded
/// sign-in answer), each with what is true in this app: a permission is
/// true only when the Jellyfin API here lets this user do it, and a key
/// naming a part the app lacks (a sign-in provider, a cast receiver) is
/// empty. The user object stays in step with `UserDto`, and `UserPolicy`
/// says why each policy value is what it is.
pub fn login_echo_json(
    user: &JellyfinUser,
    access_token: &str,
    session: &SessionFacts,
    policy: PolicyFacts,
) -> String {
    let server_id = server_id();
    let name = effective_name(user);
    let is_admin = user.role == "admin";
    let mut out = String::with_capacity(2048);
    out.push_str("{\"User\":{");
    push_kv(&mut out, true, "Id", &user.id);
    push_kv(&mut out, false, "Name", name);
    push_kv(&mut out, false, "ServerId", &server_id);
    push_bool(&mut out, false, "HasPassword", true);
    push_bool(&mut out, false, "HasConfiguredPassword", true);
    push_bool(&mut out, false, "HasConfiguredEasyPassword", false);
    push_bool(&mut out, false, "EnableAutoLogin", false);
    push_kv(&mut out, false, "LastLoginDate", &session.signed_in_at);
    push_kv(&mut out, false, "LastActivityDate", &session.signed_in_at);
    out.push_str(",\"Configuration\":{");
    push_bool(&mut out, true, "PlayDefaultAudioTrack", true);
    push_kv(&mut out, false, "SubtitleLanguagePreference", "");
    push_bool(&mut out, false, "DisplayMissingEpisodes", false);
    push_raw(&mut out, false, "GroupedFolders", "[]");
    push_kv(&mut out, false, "SubtitleMode", "Default");
    push_bool(&mut out, false, "DisplayCollectionsView", false);
    push_bool(&mut out, false, "EnableLocalPassword", false);
    push_raw(&mut out, false, "OrderedViews", "[]");
    push_raw(&mut out, false, "LatestItemsExcludes", "[]");
    push_raw(&mut out, false, "MyMediaExcludes", "[]");
    push_bool(&mut out, false, "HidePlayedInLatest", true);
    push_bool(&mut out, false, "RememberAudioSelections", true);
    push_bool(&mut out, false, "RememberSubtitleSelections", true);
    push_bool(&mut out, false, "EnableNextEpisodeAutoPlay", true);
    push_kv(&mut out, false, "CastReceiverId", "");
    out.push_str("},\"Policy\":{");
    push_bool(&mut out, true, "IsAdministrator", is_admin);
    push_bool(&mut out, false, "IsHidden", true);
    push_bool(&mut out, false, "IsDisabled", false);
    push_bool(&mut out, false, "EnableAllFolders", true);
    push_raw(&mut out, false, "EnabledFolders", "[]");
    push_bool(&mut out, false, "EnableAllChannels", false);
    push_raw(&mut out, false, "EnabledChannels", "[]");
    push_bool(&mut out, false, "EnableAllDevices", true);
    push_raw(&mut out, false, "EnabledDevices", "[]");
    push_bool(&mut out, false, "EnableMediaPlayback", true);
    push_bool(
        &mut out,
        false,
        "EnableAudioPlaybackTranscoding",
        policy.audio_transcoding,
    );
    push_bool(&mut out, false, "EnableVideoPlaybackTranscoding", false);
    push_bool(&mut out, false, "EnablePlaybackRemuxing", false);
    push_bool(
        &mut out,
        false,
        "EnableContentDownloading",
        policy.content_downloading,
    );
    push_bool(&mut out, false, "EnableRemoteAccess", true);
    push_bool(&mut out, false, "EnableSyncTranscoding", false);
    push_bool(&mut out, false, "EnableUserPreferenceAccess", false);
    push_bool(&mut out, false, "EnableLiveTvAccess", false);
    push_bool(&mut out, false, "EnableLiveTvManagement", false);
    push_bool(&mut out, false, "EnableContentDeletion", false);
    push_bool(&mut out, false, "EnableMediaConversion", false);
    push_bool(&mut out, false, "EnablePublicSharing", false);
    push_bool(&mut out, false, "EnableRemoteControlOfOtherUsers", false);
    push_bool(&mut out, false, "EnableSharedDeviceControl", false);
    push_raw(&mut out, false, "InvalidLoginAttemptCount", "0");
    push_raw(&mut out, false, "RemoteClientBitrateLimit", "0");
    push_kv(&mut out, false, "SyncPlayAccess", "None");
    push_raw(&mut out, false, "BlockedTags", "[]");
    push_raw(&mut out, false, "AllowedTags", "[]");
    push_raw(&mut out, false, "AccessSchedules", "[]");
    push_raw(&mut out, false, "BlockUnratedItems", "[]");
    push_bool(&mut out, false, "EnableCollectionManagement", false);
    push_bool(&mut out, false, "EnableSubtitleManagement", false);
    push_bool(&mut out, false, "EnableLyricManagement", false);
    push_bool(&mut out, false, "ForceRemoteSourceTranscoding", false);
    push_raw(&mut out, false, "EnableContentDeletionFromFolders", "[]");
    push_raw(&mut out, false, "LoginAttemptsBeforeLockout", "-1");
    push_raw(&mut out, false, "MaxActiveSessions", "0");
    push_raw(&mut out, false, "BlockedMediaFolders", "[]");
    push_raw(&mut out, false, "BlockedChannels", "[]");
    push_kv(&mut out, false, "AuthenticationProviderId", "");
    push_kv(&mut out, false, "PasswordResetProviderId", "");
    out.push_str("}},");
    push_kv(&mut out, true, "AccessToken", access_token);
    out.push_str(",\"SessionInfo\":{");
    push_kv(&mut out, true, "Id", &session.id);
    push_kv(&mut out, false, "UserId", &user.id);
    push_kv(&mut out, false, "UserName", name);
    push_kv(&mut out, false, "LastActivityDate", &session.signed_in_at);
    if let Some(client) = session.client.as_deref() {
        push_kv(&mut out, false, "Client", client);
    }
    push_kv(
        &mut out,
        false,
        "DeviceName",
        session.device_name.as_deref().unwrap_or(""),
    );
    if let Some(device_id) = session.device_id.as_deref() {
        push_kv(&mut out, false, "DeviceId", device_id);
    }
    push_bool(&mut out, false, "IsActive", true);
    push_bool(&mut out, false, "SupportsRemoteControl", false);
    push_bool(&mut out, false, "SupportsMediaControl", false);
    push_bool(&mut out, false, "HasCustomDeviceName", false);
    push_kv(&mut out, false, "ServerId", &server_id);
    out.push_str(",\"PlayState\":{");
    push_bool(&mut out, true, "CanSeek", false);
    push_bool(&mut out, false, "IsPaused", false);
    push_bool(&mut out, false, "IsMuted", false);
    push_kv(&mut out, false, "RepeatMode", "RepeatNone");
    push_kv(&mut out, false, "PlaybackOrder", "Default");
    out.push('}');
    push_raw(&mut out, false, "AdditionalUsers", "[]");
    out.push_str(",\"Capabilities\":{");
    push_raw(&mut out, true, "PlayableMediaTypes", "[]");
    push_raw(&mut out, false, "SupportedCommands", "[]");
    push_bool(&mut out, false, "SupportsMediaControl", false);
    let has_device_id = session
        .device_id
        .as_deref()
        .is_some_and(|id| !id.is_empty());
    push_bool(
        &mut out,
        false,
        "SupportsPersistentIdentifier",
        has_device_id,
    );
    out.push('}');
    push_kv(&mut out, false, "RemoteEndPoint", &session.remote_end_point);
    push_raw(&mut out, false, "PlayableMediaTypes", "[]");
    push_kv(&mut out, false, "LastPlaybackCheckIn", NEVER);
    push_kv(
        &mut out,
        false,
        "ApplicationVersion",
        session.application_version.as_deref().unwrap_or(""),
    );
    push_raw(&mut out, false, "NowPlayingQueue", "[]");
    push_raw(&mut out, false, "NowPlayingQueueFullItems", "[]");
    push_raw(&mut out, false, "SupportedCommands", "[]");
    out.push_str("},");
    push_kv(&mut out, true, "ServerId", &server_id);
    out.push('}');
    out
}

fn push_kv(out: &mut String, first: bool, key: &str, value: &str) {
    if !first {
        out.push(',');
    }
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    out.push_str(&serde_json::Value::from(value).to_string());
}

fn push_bool(out: &mut String, first: bool, key: &str, value: bool) {
    if !first {
        out.push(',');
    }
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    out.push_str(if value { "true" } else { "false" });
}

fn push_raw(out: &mut String, first: bool, key: &str, raw: &str) {
    if !first {
        out.push(',');
    }
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    out.push_str(raw);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_id_is_restart_stable_and_pinned() {
        assert_eq!(server_id(), "2f54b621b8fde6d933fab26bd6378f85");
    }

    /// The v2 order: the header's token wins, and an empty capture falls
    /// through to the next source.
    #[test]
    fn token_extraction_order() {
        let header_first = JellyfinRequest {
            authorization: Some("MediaBrowser Token=\"abc\", Client=\"Finamp\""),
            query_apikey: Some("query-wins-never"),
            ..JellyfinRequest::default()
        };
        assert_eq!(
            extract_token(&header_first).as_deref(),
            Some("abc"),
            "header beats the query key"
        );
        assert_eq!(
            extract_client(&header_first).as_deref(),
            Some("Finamp"),
            "header names the client"
        );

        let empty_capture = JellyfinRequest {
            authorization: Some("MediaBrowser Token=\"\""),
            emby_token: Some("direct"),
            ..JellyfinRequest::default()
        };
        assert_eq!(
            extract_token(&empty_capture).as_deref(),
            Some("direct"),
            "an empty header token falls through"
        );
    }
}
