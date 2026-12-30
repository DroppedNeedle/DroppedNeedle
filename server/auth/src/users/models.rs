//! Domain records and `/api/v3` transport shapes.
//!
//! Wire format is snake_case. Times are unix epoch seconds (UTC). No shape
//! here carries a secret: raw tokens and recovery codes appear only in the
//! single create/mint response that issues them.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::roles::{Role, SessionKind};

/// One account row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    /// Primary key.
    pub id: String,
    /// Lowercased login identifier, when the account has one.
    pub username: Option<String>,
    /// Preferred username casing.
    pub username_display: Option<String>,
    /// Display name.
    pub display_name: String,
    /// Lowercased email, when set.
    pub email: Option<String>,
    /// Served avatar URL, when an avatar is set.
    pub avatar_url: Option<String>,
    /// Account role.
    pub role: Role,
    /// Creation time, unix seconds.
    pub created_at: i64,
    /// Last login time, unix seconds.
    pub last_login_at: Option<i64>,
    /// The account's library setting.
    pub library: LibrarySetting,
}

pub use droppedneedle_kernel::runtime_config::sections::LibraryMode;

/// An account's library setting, read with its role wherever a principal
/// is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibrarySetting {
    /// Which albums the library shows.
    pub mode: LibraryMode,
    /// Whether the account's adds wait for an admin; only a `user` role
    /// keeps it (see [`super::roles::Principal::adds_wait`]).
    pub adds_need_approval: bool,
}

impl LibrarySetting {
    /// The setting of an account made before libraries were per person:
    /// the whole library, adds never waiting.
    pub const WHOLE: Self = Self {
        mode: LibraryMode::Whole,
        adds_need_approval: false,
    };

    /// The setting as stored in `auth_users.library_mode` and
    /// `auth_users.adds_need_approval`.
    pub fn from_stored(mode: LibraryMode, adds_need_approval: bool) -> Self {
        Self {
            mode,
            adds_need_approval,
        }
    }

    /// Whether the adds of an account with this setting and `role` wait for
    /// an admin: the account's switch, which only a `user` role keeps.
    /// Trusted and admin never wait, and a demotion brings the switch back.
    pub fn adds_wait(self, role: Role) -> bool {
        self.adds_need_approval && role == Role::User
    }

    /// Whether the account's asks read as its own: always in a whole
    /// library, and in an own one when its adds need no approval.
    pub fn asks_open(self, role: Role) -> bool {
        self.mode == LibraryMode::Whole || !self.adds_wait(role)
    }

    /// Whether the account may play only what its own library holds
    /// approved (the playback rule): an own library whose adds wait. Its
    /// SQL form is `droppedneedle_library::restricted_account!`; the two
    /// change together.
    pub fn restricted(self, role: Role) -> bool {
        !self.asks_open(role)
    }
}

/// A local-password credential row (the `local` auth provider).
#[derive(Clone, PartialEq, Eq)]
pub struct LocalCredential {
    /// Provider row id.
    pub id: String,
    /// Owning user id.
    pub user_id: String,
    /// Scheme tag: `bcrypt` for imports, `argon2id` for new hashes.
    pub scheme: String,
    /// Scheme-specific encoded hash. Never leaves the store except to the
    /// hasher.
    pub hash: String,
}

impl std::fmt::Debug for LocalCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalCredential")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("scheme", &self.scheme)
            .field("hash", &"[REDACTED]")
            .finish()
    }
}

/// One session row as the management surface sees it. No token hash:
/// listings must never expose credential material. The session module
/// owns the full row (with hash) for middleware and login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedSession {
    /// Session id.
    pub id: String,
    /// Owning user id.
    pub user_id: String,
    /// Standard or companion.
    pub kind: SessionKind,
    /// Human label: the companion device name, or the browser user agent.
    pub label: String,
    /// Issue time, unix seconds.
    pub created_at: i64,
    /// Last use time, unix seconds.
    pub last_seen_at: i64,
    /// Absolute expiry, unix seconds.
    pub expires_at: i64,
}

/// What the native session lookup resolves a token hash to. The session
/// middleware resolves through its own store; this shape exists so the
/// management port can pin native/compat credential separation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOwner {
    /// Session id.
    pub session_id: String,
    /// Owning user id.
    pub user_id: String,
    /// Standard or companion.
    pub kind: SessionKind,
}

/// One app-password row.
#[derive(Clone, PartialEq, Eq)]
pub struct AppPasswordRecord {
    /// Row id.
    pub id: String,
    /// Owning user id.
    pub user_id: String,
    /// User-given name.
    pub name: String,
    /// SHA-256 hex of the secret. Decrypt-free verification key.
    pub secret_sha256: String,
    /// `v3:` ciphertext of the secret, for export-time re-encryption.
    pub secret_encrypted: String,
    /// Creation time, unix seconds.
    pub created_at: i64,
    /// Last verification time, unix seconds.
    pub last_used_at: Option<i64>,
    /// Client label from the last verification, when the protocol sent one.
    pub last_client: Option<String>,
}

impl std::fmt::Debug for AppPasswordRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppPasswordRecord")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("name", &self.name)
            .field("secret_sha256", &"[REDACTED]")
            .field("secret_encrypted", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .field("last_used_at", &self.last_used_at)
            .field("last_client", &self.last_client)
            .finish()
    }
}

/// A per-user Last.fm link: own API credentials plus the linked session.
/// Session keys are ciphertext at rest; plaintext exists only in memory.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct LastFmConnection {
    /// Whether the user stored API credentials.
    pub configured: bool,
    /// `v3:` ciphertext of the user's Last.fm API key, when configured.
    pub api_key_encrypted: Option<String>,
    /// `v3:` ciphertext of the user's Last.fm shared secret, when configured.
    pub shared_secret_encrypted: Option<String>,
    /// Linked Last.fm username, when a session was exchanged.
    pub username: Option<String>,
    /// `v3:` ciphertext of the session key, when linked.
    pub session_key_encrypted: Option<String>,
}

impl std::fmt::Debug for LastFmConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastFmConnection")
            .field("configured", &self.configured)
            .field(
                "api_key_encrypted",
                &self.api_key_encrypted.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "shared_secret_encrypted",
                &self.shared_secret_encrypted.as_ref().map(|_| "[REDACTED]"),
            )
            .field("username", &self.username)
            .field(
                "session_key_encrypted",
                &self.session_key_encrypted.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// A pending recovery code row.
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryCode {
    /// Owning user id (single active code per user).
    pub user_id: String,
    /// SHA-256 hex of the canonical code.
    pub code_hash: String,
    /// Issue time, unix seconds.
    pub created_at: i64,
    /// Expiry time, unix seconds.
    pub expires_at: i64,
}

impl std::fmt::Debug for RecoveryCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryCode")
            .field("user_id", &self.user_id)
            .field("code_hash", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Public account shape.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct UserResponse {
    /// User id.
    pub id: String,
    /// Lowercased login identifier, when set.
    pub username: Option<String>,
    /// Preferred username casing, when set.
    pub username_display: Option<String>,
    /// Display name.
    pub display_name: String,
    /// Email, when set.
    pub email: Option<String>,
    /// Served avatar URL, when an avatar is set.
    pub avatar_url: Option<String>,
    /// Account role.
    pub role: Role,
    /// Bound provider names (e.g. `local`).
    pub providers: Vec<String>,
    /// Creation time, unix seconds.
    pub created_at: i64,
    /// Last login time, unix seconds.
    pub last_login_at: Option<i64>,
    /// Which albums the account's library shows.
    pub library_mode: LibraryMode,
    /// The account's switch for whether an album it adds from the server
    /// waits for an administrator, as stored. A trusted person's and an
    /// administrator's adds never wait, whatever it says.
    pub adds_need_approval: bool,
}

/// Own profile. Identity only; connected services and library stats belong
/// to the connections and library routes.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ProfileResponse {
    /// The account.
    #[serde(flatten)]
    pub user: UserResponse,
}

/// Change display name.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DisplayNameUpdate {
    /// New display name, 1-64 chars after trimming.
    pub display_name: String,
}

/// Change username.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsernameUpdate {
    /// New username: 3-32 chars of letters, digits, `.`, `_`, `-`.
    pub username: String,
}

/// Change email. Null or blank clears it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EmailUpdate {
    /// New email, or null to clear.
    pub email: Option<String>,
}

/// Change password on an account that already has one.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct PasswordChange {
    /// Current password, proving ownership.
    pub current_password: String,
    /// New password (meets the configured minimum length).
    pub new_password: String,
}

impl std::fmt::Debug for PasswordChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordChange")
            .field("current_password", &"[REDACTED]")
            .field("new_password", &"[REDACTED]")
            .finish()
    }
}

/// Set the first local password on an account without one.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct LocalPasswordSet {
    /// New password (meets the configured minimum length).
    pub new_password: String,
}

impl std::fmt::Debug for LocalPasswordSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPasswordSet")
            .field("new_password", &"[REDACTED]")
            .finish()
    }
}

/// One session row for the sessions UI.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct SessionView {
    /// Session id.
    pub id: String,
    /// Browser or companion-device session.
    pub kind: SessionKind,
    /// Companion device name, or the browser user agent.
    pub label: String,
    /// Issue time, unix seconds.
    pub created_at: i64,
    /// Last use time, unix seconds.
    pub last_seen_at: i64,
    /// Absolute expiry, unix seconds.
    pub expires_at: i64,
    /// True for the session making this request.
    pub current: bool,
}

/// One user as everyone signed in may see them: enough to pick them
/// when sharing.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct UserDirectoryEntry {
    /// User id.
    pub id: String,
    /// Display name.
    pub display_name: String,
}

/// Every user who set a display name, by that name.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct UserDirectoryResponse {
    /// Users.
    pub users: Vec<UserDirectoryEntry>,
}

/// Own sessions.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct SessionListResponse {
    /// All live sessions, current first.
    pub sessions: Vec<SessionView>,
}

/// Mint a named companion token.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeviceSessionMint {
    /// Device label, 1-80 chars. Reminting a label revokes the prior token.
    pub label: String,
}

/// A minted companion token. The raw token appears here once, never again.
#[derive(Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct DeviceSessionResponse {
    /// Session id.
    pub id: String,
    /// Device label.
    pub label: String,
    /// Raw Bearer token. Shown once.
    pub token: String,
    /// Absolute expiry, unix seconds.
    pub expires_at: i64,
}

impl std::fmt::Debug for DeviceSessionResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceSessionResponse")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Admin user creation.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct AdminUserCreate {
    /// Login username, 3-32 chars.
    pub username: String,
    /// Initial password (meets the configured minimum length).
    pub password: String,
    /// Display name; defaults to the username casing.
    pub display_name: Option<String>,
    /// Optional email.
    pub email: Option<String>,
    /// Defaults to `user`.
    pub role: Option<Role>,
}

impl std::fmt::Debug for AdminUserCreate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminUserCreate")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("display_name", &self.display_name)
            .field("email", &self.email)
            .field("role", &self.role)
            .finish()
    }
}

/// Admin user listing.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct AdminUserListResponse {
    /// One page of users.
    pub users: Vec<UserResponse>,
    /// Total user count.
    pub total: u64,
}

/// Admin role change.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RoleUpdate {
    /// New role.
    pub role: Role,
}

/// A minted recovery code. The code appears here once, never again.
#[derive(Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct RecoveryCodeResponse {
    /// Display code (`XXXX-XXXX-XXXX-XXXX-XXXX`).
    pub recovery_code: String,
    /// Expiry time, unix seconds.
    pub expires_at: i64,
}

impl std::fmt::Debug for RecoveryCodeResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryCodeResponse")
            .field("recovery_code", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Public password reset with a recovery code.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct PasswordReset {
    /// Account username.
    pub username: String,
    /// Recovery code from the admin (dashes and case ignored).
    pub recovery_code: String,
    /// New password (meets the configured minimum length).
    pub new_password: String,
}

impl std::fmt::Debug for PasswordReset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordReset")
            .field("username", &self.username)
            .field("recovery_code", &"[REDACTED]")
            .field("new_password", &"[REDACTED]")
            .finish()
    }
}

/// Store per-user Last.fm API credentials. Either field may be the
/// `********` mask, meaning keep the stored value.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct LastFmCredentialsSet {
    /// Last.fm API key, or the mask sentinel to keep it.
    pub api_key: String,
    /// Last.fm shared secret, or the mask sentinel to keep it.
    pub shared_secret: String,
}

impl std::fmt::Debug for LastFmCredentialsSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastFmCredentialsSet")
            .field("api_key", &"[REDACTED]")
            .field("shared_secret", &"[REDACTED]")
            .finish()
    }
}

/// Confirmation that credentials were stored.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct LastFmConfiguredResponse {
    /// Always true when this response is returned.
    pub configured: bool,
    /// Whether a session is still linked (a key change unlinks).
    pub linked: bool,
}

/// A Last.fm sign-in token plus the URL to approve it at.
#[derive(Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct LastFmTokenResponse {
    /// Single-use token for the session exchange.
    pub token: String,
    /// Approval URL to open in a browser.
    pub auth_url: String,
}

impl std::fmt::Debug for LastFmTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastFmTokenResponse")
            .field("token", &"[REDACTED]")
            .field("auth_url", &"[REDACTED]")
            .finish()
    }
}

/// Exchange an approved token for a session.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct LastFmSessionExchange {
    /// The token from the token step, after browser approval.
    pub token: String,
}

impl std::fmt::Debug for LastFmSessionExchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastFmSessionExchange")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// A linked Last.fm session.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct LastFmSessionResponse {
    /// Linked Last.fm username.
    pub username: String,
    /// Always true when this response is returned.
    pub linked: bool,
}

/// One app password, without secret material.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct AppPasswordView {
    /// Row id.
    pub id: String,
    /// User-given name.
    pub name: String,
    /// Creation time, unix seconds.
    pub created_at: i64,
    /// Last verification time, unix seconds.
    pub last_used_at: Option<i64>,
    /// Client label from the last verification, when sent.
    pub last_client: Option<String>,
}

/// Own app passwords.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct AppPasswordListResponse {
    /// Active app passwords, oldest first.
    pub app_passwords: Vec<AppPasswordView>,
}

/// Create an app password.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AppPasswordCreate {
    /// Name; defaults to `App password`.
    pub name: Option<String>,
}

/// A created app password. The secret appears here once, never again.
#[derive(Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct AppPasswordCreatedResponse {
    /// Row id.
    pub id: String,
    /// Name.
    pub name: String,
    /// Raw secret. Shown once.
    pub secret: String,
    /// Creation time, unix seconds.
    pub created_at: i64,
}

impl std::fmt::Debug for AppPasswordCreatedResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppPasswordCreatedResponse")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("secret", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// One app password with its owner, for admin oversight.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct AdminAppPasswordView {
    /// Row id.
    pub id: String,
    /// Owning user id.
    pub user_id: String,
    /// Owner username or display fallback.
    pub owner_username: String,
    /// Owner display name.
    pub owner_display_name: String,
    /// Name.
    pub name: String,
    /// Creation time, unix seconds.
    pub created_at: i64,
    /// Last verification time, unix seconds.
    pub last_used_at: Option<i64>,
    /// Client label from the last verification, when sent.
    pub last_client: Option<String>,
}

/// Every active app password across users.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct AdminAppPasswordListResponse {
    /// Active app passwords, by owner then age.
    pub app_passwords: Vec<AdminAppPasswordView>,
}

/// One media-server account offered for import. Display only: the import
/// re-reads the directory server-side and never trusts echoed fields.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ImportCandidateView {
    /// `jellyfin` or `plex`.
    pub provider: String,
    /// Provider-side id (Jellyfin user id, Plex account uuid).
    pub provider_uid: String,
    /// Display name on the provider.
    pub display_name: String,
    /// Account image URL, when the provider exposes one.
    pub avatar_url: Option<String>,
    /// Account email, when the provider exposes one.
    pub email: Option<String>,
    /// True when a binding for this `(provider, provider_uid)` exists.
    pub already_imported: bool,
}

/// Importable accounts on one provider.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ImportCandidateListResponse {
    /// Every account the directory enumerated.
    pub candidates: Vec<ImportCandidateView>,
}

/// Import a batch of accounts from one provider.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportUsersRequest {
    /// `jellyfin` or `plex`.
    pub provider: String,
    /// Provider uids to import, matched against a fresh directory listing.
    pub provider_uids: Vec<String>,
}

/// A finished import batch.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ImportUsersResponse {
    /// Newly created accounts, in request order.
    pub imported: Vec<UserResponse>,
    /// Uids not imported because their email already belongs to an
    /// account. They are never linked to it automatically.
    pub conflicts: Vec<String>,
    /// Uids skipped: unknown, already bound, or failed.
    pub skipped: Vec<String>,
    /// Count of `imported`, for the admin summary line.
    pub total_imported: u64,
}

/// Prefix carried by every admin-managed API key token.
pub const API_KEY_PREFIX: &str = "dnk_";

/// Access level of an admin-managed API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyScope {
    /// Library totals, queue counts, and system health endpoints only.
    StatsHealth,
    /// Read-only GET/HEAD access, excluding settings, plugins, and sensitive routes.
    ReadOnly,
    /// Full admin API access, excluding account, auth, security, plugin, and key management.
    FullAccess,
}

droppedneedle_kernel::spelled!(ApiKeyScope {
    StatsHealth => "stats_health",
    ReadOnly => "read_only",
    FullAccess => "full_access",
});

/// Preset expiry duration for a newly created API key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyExpiry {
    /// Never expires.
    #[default]
    Never,
    /// Expires 30 days after creation.
    Days30,
    /// Expires 90 days after creation.
    Days90,
    /// Expires 365 days after creation.
    Year1,
}

impl ApiKeyExpiry {
    /// Expiry unix timestamp in seconds from `now_unix`, or `None` when it never expires.
    #[must_use]
    pub const fn expires_at(self, now_unix: i64) -> Option<i64> {
        match self {
            Self::Never => None,
            Self::Days30 => Some(now_unix + 30 * 86_400),
            Self::Days90 => Some(now_unix + 90 * 86_400),
            Self::Year1 => Some(now_unix + 365 * 86_400),
        }
    }
}

/// Create an admin API key.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateApiKeyRequest {
    /// Key label, 1-80 chars.
    pub name: String,
    /// Access level for the key.
    pub scope: ApiKeyScope,
    /// Preset expiry duration (defaults to `never`).
    #[serde(default)]
    pub expiry: ApiKeyExpiry,
}

/// One API key, without secret material.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ApiKeySummary {
    /// Key id.
    pub id: String,
    /// Key label.
    pub name: String,
    /// Display prefix (`dnk_` plus 8 characters).
    pub key_prefix: String,
    /// Access level.
    pub scope: ApiKeyScope,
    /// Owning admin user id.
    pub user_id: String,
    /// Creator display name.
    pub created_by: String,
    /// Creation time, unix seconds.
    pub created_at: i64,
    /// Expiry time, unix seconds, or null if it never expires.
    pub expires_at: Option<i64>,
    /// Last use time, unix seconds, or null if never used.
    pub last_used_at: Option<i64>,
    /// Whether the key has passed its expiry time.
    pub expired: bool,
}

/// Every unrevoked admin API key, newest first.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ApiKeyListResponse {
    /// Unrevoked API keys, newest first.
    pub keys: Vec<ApiKeySummary>,
}

/// A newly created API key. The raw token appears here once, never again.
#[derive(Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct CreateApiKeyResponse {
    /// Summary of the stored key.
    pub key: ApiKeySummary,
    /// Raw API key (`dnk_...`). Shown once.
    pub token: String,
}

impl std::fmt::Debug for CreateApiKeyResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateApiKeyResponse")
            .field("key", &self.key)
            .field("token", &"[REDACTED]")
            .finish()
    }
}
