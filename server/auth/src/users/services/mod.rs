//! Domain logic: validation, minting, verification, and orchestration.
//!
//! Services compose stores and return [`UsersError`] directly; handlers stay
//! thin. Nothing here touches HTTP types.

mod credentials;
mod profile;
mod recovery_and_links;
mod sessions_admin;

pub(crate) use self::credentials::replace_app_password;
pub use self::credentials::{
    MAX_ACTIVE_APP_PASSWORDS, MAX_API_KEY_NAME_LEN, MAX_APP_PASSWORD_NAME_LEN,
    admin_list_app_passwords, admin_revoke_app_password, create_api_key, create_app_password,
    list_api_keys, list_app_passwords, revoke_api_key, revoke_app_password,
};
pub use self::profile::{
    ALLOWED_AVATAR_TYPES, MAX_AVATAR_BYTES, MAX_DEVICE_LABEL_LEN, MAX_DISPLAY_NAME_LEN,
    MAX_PASSWORD_BYTES, avatar_url, change_password, get_avatar, get_profile, normalize_email,
    set_local_password, update_display_name, update_email, update_username, upload_avatar,
    validate_device_label, validate_display_name, validate_password, validate_username,
};
pub use self::recovery_and_links::{
    IssuedRecoveryCode, LastFmLinkError, RECOVERY_ALPHABET, RECOVERY_LEN, RECOVERY_TTL_SECS,
    RecoveryIssueError, RecoveryReach, admin_mint_recovery_code, canonicalize_recovery_code,
    issue_recovery_code, lastfm_exchange_session, lastfm_request_token, lastfm_set_credentials,
    lastfm_unlink, reset_password,
};
pub use self::sessions_admin::{
    COMPANION_LABEL_PREFIX, SetupSession, admin_create_user, admin_delete_user, admin_list_users,
    admin_revoke_user_sessions, admin_set_display_name, admin_set_role, clamp_admin_page,
    companion_label, create_first_admin, list_sessions, logout_all, mint_device_session,
    revoke_session, user_directory,
};

use super::super::federated::password_import::HashScheme;
use super::super::passwords::{SlotError, StoredPassword, Verdict};
use super::super::session::tokens;
use super::UsersDeps;
use super::error::UsersError;
use super::models::{UserRecord, UserResponse};
use super::roles::Principal;
use super::stores::StoreError;

/// Fill a buffer from the OS generator. Failure is a 500, never a fallback.
pub(super) fn random_bytes<const N: usize>() -> Result<[u8; N], UsersError> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf)
        .map_err(|cause| UsersError::internal(&format_args!("random generator failed: {cause}")))?;
    Ok(buf)
}

/// A fresh opaque secret from the session token mint (32 random bytes,
/// urlsafe base64, v2 format kept byte for byte).
pub(super) fn fresh_secret() -> Result<String, UsersError> {
    tokens::mint_token().map_err(|cause| UsersError::internal(&cause))
}

/// Run the breach screen. A corpus hit is a 400; the screen itself fails
/// open, so only hits surface here.
pub(super) async fn screen_password(deps: &UsersDeps, password: &str) -> Result<(), UsersError> {
    if deps.screen.screen(password).await {
        return Err(UsersError::InvalidInput {
            message: "This password has appeared in a known data breach. Please choose a different password."
                .to_owned(),
        });
    }
    Ok(())
}

/// Hash off the IO loop under a hashing slot: Argon2id is slow and large
/// by design. No slot in time is busy (503); a hashing failure fails the
/// request (fixed 500); no sentinel hash is ever persisted.
pub(super) async fn hash_password(deps: &UsersDeps, password: &str) -> Result<String, UsersError> {
    deps.passwords
        .hash_bounded(password.to_owned())
        .await
        .map_err(slot_error)?
        .map_err(|cause| UsersError::internal(&cause))
}

/// Verify off the IO loop, for the same reason. Unknown scheme tags fail
/// closed (dummy work, then false).
pub(super) async fn check_password(
    deps: &UsersDeps,
    password: &str,
    scheme: &str,
    hash: &str,
) -> Result<bool, UsersError> {
    let stored = StoredPassword {
        scheme: scheme.to_owned(),
        hash: hash.to_owned(),
    };
    let verdict = deps
        .passwords
        .verify_bounded(password.to_owned(), Some(stored))
        .await
        .map_err(slot_error)?;
    Ok(matches!(verdict, Verdict::Verified { .. }))
}

/// No hashing slot in time is busy; a failed hashing task is a fault.
fn slot_error(error: SlotError) -> UsersError {
    match error {
        SlotError::Busy => UsersError::HashingBusy,
        SlotError::Failed => UsersError::internal(&error),
    }
}

/// Scheme tag written on every new hash row.
pub(super) fn native_scheme() -> &'static str {
    HashScheme::Argon2id.as_tag()
}

/// Map a store failure: busy to a 503, the rest to a 500. Callers map
/// `Conflict` themselves first.
pub(crate) fn store_internal(error: StoreError) -> UsersError {
    match error {
        StoreError::Conflict => UsersError::Conflict {
            message: "Conflicting state".to_owned(),
        },
        StoreError::Internal(cause) => UsersError::internal(&cause),
        StoreError::Busy => UsersError::Busy,
    }
}

/// Load the caller's own user row. A stale principal (row gone) is a 401:
///
/// the session outlived the account.
pub(super) async fn own_user(
    deps: &UsersDeps,
    caller: &Principal,
) -> Result<UserRecord, UsersError> {
    deps.users
        .get_by_id(caller.user_id())
        .await
        .map_err(store_internal)?
        .ok_or_else(|| UsersError::Unauthorized {
            message: "Authentication required".to_owned(),
        })
}

/// Render a user row plus its providers into the public shape.
pub(crate) async fn user_response(
    deps: &UsersDeps,
    user: &UserRecord,
) -> Result<UserResponse, UsersError> {
    let providers = deps
        .users
        .provider_names(&user.id)
        .await
        .map_err(store_internal)?;
    Ok(response_of(user, providers))
}

/// The answer for `user` bound to `providers`.
pub(crate) fn response_of(user: &UserRecord, providers: Vec<String>) -> UserResponse {
    UserResponse {
        id: user.id.clone(),
        username: user.username.clone(),
        username_display: user.username_display.clone(),
        display_name: user.display_name.clone(),
        email: user.email.clone(),
        avatar_url: user.avatar_url.clone(),
        role: user.role,
        providers,
        created_at: user.created_at,
        last_login_at: user.last_login_at,
        library_mode: user.library.mode,
        adds_need_approval: user.library.adds_need_approval,
    }
}
