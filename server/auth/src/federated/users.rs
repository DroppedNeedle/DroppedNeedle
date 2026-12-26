//! Shared federated user import: find-or-create plus username derivation.
//!
//! All three providers (OIDC, Jellyfin, Plex) run the same steps as v2:
//! an existing `(provider, provider_uid)` binding refreshes its tokens and
//! returns the linked user; otherwise a matching email links the provider
//! to that user; otherwise a new user is created (admin when the instance
//! is empty, `user` otherwise, unless first-admin setup still requires its
//! code) with an auto-derived username so a local password can be set
//! later without a choose-username step.
//!
//! Four rules tighten v2: an email links accounts (and is stored) only when
//! the provider says it verified it, so nobody can claim an existing
//! account by typing its address into an IdP profile; the store decides
//! the first-user admin role inside the insert, so two first logins racing
//! on an empty instance cannot both become admin; a new user is written
//! together with its provider binding, so a crash between the two cannot
//! leave an account the next sign-in would not find; and that same insert
//! refuses to create the first admin while setup's code is required.

use super::FederatedError;
use crate::sqlite::FederatedUsers;
use crate::users::roles::Role;

/// Continuous role-sync policy for an existing `(oidc, sub)` binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleSyncPolicy {
    /// Target role resolved from verified OIDC claims.
    pub target: Role,
    /// True when `admin_groups` is non-empty (allows demoting an existing admin).
    pub manage_admin: bool,
    /// True when `trusted_groups` is non-empty (allows demoting an existing trusted user to user).
    pub manage_trusted: bool,
}

/// Role assignment instructions derived from verified OIDC claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OidcRoleDirective {
    /// Role assigned when creating a new non-first user.
    pub initial_role: Role,
    /// When `Some`, sync the account's role on every sign-in for an existing `(oidc, sub)` binding.
    pub sync: Option<RoleSyncPolicy>,
}

/// New-user role for the first user on the instance.
pub const ROLE_ADMIN: &str = "admin";

/// Provider names, v2 `auth_providers.provider` values kept verbatim.
pub const PROVIDER_OIDC: &str = "oidc";
/// Provider names, v2 `auth_providers.provider` values kept verbatim.
pub const PROVIDER_JELLYFIN: &str = "jellyfin";
/// Provider names, v2 `auth_providers.provider` values kept verbatim.
pub const PROVIDER_PLEX: &str = "plex";

/// Insert/create races retry this many times before giving up (v2 parity).
pub const CREATE_RETRIES: u32 = 20;

/// Minimal user view the federated flows need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredUser {
    /// `auth_users.id`.
    pub id: String,
    /// Display name from the provider.
    pub display_name: String,
    /// `user`, `trusted`, or `admin`.
    pub role: String,
    /// Lowercased email, when the provider supplies one.
    pub email: Option<String>,
    /// Avatar URL from the provider.
    pub avatar_url: Option<String>,
    /// Lowercased login identifier.
    pub username: String,
    /// Preferred casing for display.
    pub username_display: String,
}

/// One `(provider, provider_uid)` binding row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderBinding {
    /// `auth_providers.id`.
    pub id: String,
    /// Owning user.
    pub user_id: String,
    /// `oidc`, `jellyfin`, or `plex`.
    pub provider: String,
    /// Provider-side user id (`sub`, Jellyfin id, Plex uuid).
    pub provider_uid: String,
}

/// Fields for creating a user from a federated profile, with the provider
/// binding written in the same transaction. The store picks the role:
/// [`ROLE_ADMIN`] when the instance has no users at insert time, else
/// `initial_role`; a first create refuses with
/// [`FederatedError::SetupRequired`] while first-admin setup asks for the
/// code logged at boot.
#[derive(Clone, PartialEq, Eq)]
pub struct NewFederatedUser {
    /// `oidc`, `jellyfin`, or `plex`.
    pub provider: String,
    /// Provider-side user id.
    pub provider_uid: String,
    /// Plaintext token JSON; the store seals it before writing.
    pub token_json: String,
    /// Display name from the provider.
    pub display_name: String,
    /// Lowercased, provider-verified email, when there is one.
    pub email: Option<String>,
    /// Avatar URL from the provider.
    pub avatar_url: Option<String>,
    /// Derived lowercased login identifier.
    pub username: String,
    /// Derived preferred casing for display.
    pub username_display: String,
    /// Initial role when the instance already has users (first user is always admin).
    pub initial_role: Role,
}

impl std::fmt::Debug for NewFederatedUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewFederatedUser")
            .field("provider", &self.provider)
            .field("provider_uid", &self.provider_uid)
            .field("token_json", &"[REDACTED]")
            .field("display_name", &self.display_name)
            .field("email", &self.email)
            .field("avatar_url", &self.avatar_url)
            .field("username", &self.username)
            .field("username_display", &self.username_display)
            .field("initial_role", &self.initial_role)
            .finish()
    }
}

/// Provider-agnostic profile handed to [`find_or_create_federated_user`].
#[derive(Clone, PartialEq, Eq)]
pub struct FederatedProfile {
    /// Provider-side user id.
    pub provider_uid: String,
    /// Display name from the provider.
    pub display_name: String,
    /// Lowercased email, when the provider supplies one.
    pub email: Option<String>,
    /// Whether the provider vouches that the email belongs to this user.
    pub email_verified: bool,
    /// Avatar URL from the provider.
    pub avatar_url: Option<String>,
    /// Plaintext token JSON, e.g. `{"access_token":"..."}`. The store seals
    /// it with the deployment key before persisting it as `provider_data`.
    pub token_json: String,
}

impl std::fmt::Debug for FederatedProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FederatedProfile")
            .field("provider_uid", &self.provider_uid)
            .field("display_name", &self.display_name)
            .field("email", &self.email)
            .field("email_verified", &self.email_verified)
            .field("avatar_url", &self.avatar_url)
            .field("token_json", &"[REDACTED]")
            .finish()
    }
}

/// Run the shared import: existing binding, email link, or fresh create.
pub async fn find_or_create_federated_user(
    store: &FederatedUsers,
    provider: &str,
    profile: &FederatedProfile,
) -> Result<StoredUser, FederatedError> {
    let (user, _) = find_or_create_inner(store, provider, profile, None).await?;
    Ok(user)
}

/// Run the OIDC import with optional claim-based role assignment and
/// continuous role sync. Returns the user and whether an existing binding's
/// role was changed during this sign-in.
///
/// Verified-email auto-linking never promotes or syncs the matched account's
/// role, preventing unverified email squatting from escalating privileges.
pub async fn find_or_create_oidc_user(
    store: &FederatedUsers,
    profile: &FederatedProfile,
    role_directive: Option<OidcRoleDirective>,
) -> Result<(StoredUser, bool), FederatedError> {
    find_or_create_inner(store, PROVIDER_OIDC, profile, role_directive).await
}

async fn find_or_create_inner(
    store: &FederatedUsers,
    provider: &str,
    profile: &FederatedProfile,
    role_directive: Option<OidcRoleDirective>,
) -> Result<(StoredUser, bool), FederatedError> {
    if let Some(binding) = store.get_provider(provider, &profile.provider_uid).await? {
        if let Some(sync) = role_directive.and_then(|directive| directive.sync) {
            return store
                .rotate_tokens_and_sync_role(
                    &binding.id,
                    &binding.user_id,
                    &profile.token_json,
                    sync,
                )
                .await?
                .ok_or_else(|| {
                    FederatedError::Authentication("Linked account not found".to_owned())
                });
        }
        store
            .update_provider_tokens(&binding.id, &profile.token_json)
            .await?;
        let user = store
            .get_user_by_id(&binding.user_id)
            .await?
            .ok_or_else(|| FederatedError::Authentication("Linked account not found".to_owned()))?;
        return Ok((user, false));
    }

    // An unverified address neither links nor sticks to the new account.
    // Verified-email auto-link attaches the provider keeping the existing
    // account's current role untouched (no OIDC promotion on email link).
    let email = profile.email.as_deref().filter(|_| profile.email_verified);
    if let Some(email) = email
        && let Some(user) = store.get_user_by_email(email).await?
    {
        store
            .create_provider(
                &user.id,
                provider,
                &profile.provider_uid,
                &profile.token_json,
            )
            .await?;
        return Ok((user, false));
    }

    let initial_role = role_directive
        .map(|directive| directive.initial_role)
        .unwrap_or(Role::User);
    for _ in 0..CREATE_RETRIES {
        let (username, username_display) =
            derive_username(store, profile.email.as_deref(), &profile.display_name).await?;
        let created = store
            .create_user(NewFederatedUser {
                provider: provider.to_owned(),
                provider_uid: profile.provider_uid.clone(),
                token_json: profile.token_json.clone(),
                display_name: profile.display_name.clone(),
                email: email.map(str::to_owned),
                avatar_url: profile.avatar_url.clone(),
                username,
                username_display,
                initial_role,
            })
            .await;
        match created {
            Ok(user) => return Ok((user, false)),
            Err(FederatedError::UsernameTaken) => {
                // The same account signing in twice at once: the other
                // request created it, so this one signs into that user.
                if let Some(binding) = store.get_provider(provider, &profile.provider_uid).await? {
                    let user = store
                        .get_user_by_id(&binding.user_id)
                        .await?
                        .ok_or_else(|| {
                            FederatedError::Authentication("Linked account not found".to_owned())
                        })?;
                    return Ok((user, false));
                }
                // Or an account with this verified email appeared meanwhile:
                // link to it without promoting, as the first lookup would have.
                if let Some(email) = email
                    && let Some(user) = store.get_user_by_email(email).await?
                {
                    store
                        .create_provider(
                            &user.id,
                            provider,
                            &profile.provider_uid,
                            &profile.token_json,
                        )
                        .await?;
                    return Ok((user, false));
                }
            }
            Err(other) => return Err(other),
        }
    }
    Err(FederatedError::Authentication(
        "Could not create an account from this provider".to_owned(),
    ))
}

/// Derive a unique `(username, username_display)` pair: email local-part,
/// else display name, else `user`, de-duped with a numeric suffix
/// (`jane`, `jane-2`, ...). An intended unification: v2 SSO passed
/// display-name-only while bulk import passed email-first; v3 runs every
/// provider through the email-first rule (fresh assignment, no continuity
/// impact).
pub async fn derive_username(
    store: &FederatedUsers,
    email: Option<&str>,
    display_name: &str,
) -> Result<(String, String), FederatedError> {
    let base = username_base(email, display_name);
    let mut n = 1u32;
    loop {
        let (username, display) = if n == 1 {
            (base.to_lowercase(), base.clone())
        } else {
            (
                format!("{}-{n}", base.to_lowercase()),
                format!("{base}-{n}"),
            )
        };
        if store.get_user_by_username(&username).await?.is_none() {
            return Ok((username, display));
        }
        n += 1;
    }
}

/// Pick the base candidate: email local-part, else display name, else `user`.
pub fn username_base(email: Option<&str>, display_name: &str) -> String {
    let local_part = email
        .and_then(|address| address.split('@').next())
        .filter(|_| email.is_some_and(|address| address.contains('@')))
        .unwrap_or("");
    let slug = slugify(local_part);
    if !slug.is_empty() {
        return slug;
    }
    let slug = slugify(display_name);
    if !slug.is_empty() {
        return slug;
    }
    "user".to_owned()
}

/// Reduce a string to `[a-zA-Z0-9._-]`: disallowed runs become `-`,
/// repeated `-` collapse, leading/trailing `-._` trimmed. v2 `_slugify`
/// parity (case preserved; the caller lowercases for storage).
pub fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.trim().bytes() {
        let ok = byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-');
        let c = if ok { byte as char } else { '-' };
        if c != '-' || !out.ends_with('-') {
            out.push(c);
        }
    }
    out.trim_matches(['-', '.', '_']).to_owned()
}
