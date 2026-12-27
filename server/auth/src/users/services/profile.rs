//! Input validation, own profile updates, local password changes, and avatars.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use droppedneedle_kernel::events::{Event, ProfileDisplayNameChanged};

use super::super::error::UsersError;
use super::super::models::{LocalCredential, ProfileResponse, UserResponse};
use super::super::roles::Principal;
use super::super::stores::StoreError;
use super::super::{UsersDeps, clock_now};
use super::{
    check_password, hash_password, native_scheme, own_user, random_bytes, screen_password,
    store_internal, user_response,
};

// ---------------------------------------------------------------------------
// Validation constants and helpers
// ---------------------------------------------------------------------------

/// Maximum password size. v2 capped at 72 UTF-8 bytes (a bcrypt ceiling);
/// v3 hashes with Argon2id, so the cap only bounds abuse.
pub const MAX_PASSWORD_BYTES: usize = 512;
/// Companion device label cap, kept from v2.
pub const MAX_DEVICE_LABEL_LEN: usize = 80;
/// Display name cap.
pub const MAX_DISPLAY_NAME_LEN: usize = 64;
/// Avatar image cap: 5 MiB decoded, kept from v2.
pub const MAX_AVATAR_BYTES: usize = 5 * 1024 * 1024;
/// Allowed avatar image types, kept from v2.
pub const ALLOWED_AVATAR_TYPES: &[&str] = &["image/jpeg", "image/png", "image/webp", "image/gif"];

/// Validate a username: 3-32 chars of letters, digits, `.`, `_`, `-`.
/// Returns (lowercased, display casing).
pub fn validate_username(raw: &str) -> Result<(String, String), UsersError> {
    let candidate = raw.trim();
    let ok_len = (3..=32).contains(&candidate.len());
    let ok_chars = candidate
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-');
    if !ok_len || !ok_chars {
        return Err(UsersError::InvalidInput {
            message: "Invalid username".to_owned(),
        });
    }
    Ok((candidate.to_lowercase(), candidate.to_owned()))
}

/// Normalize an optional email: blank/None clears to None.
pub fn normalize_email(raw: Option<&str>) -> Result<Option<String>, UsersError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim().to_lowercase();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() < 5 || !trimmed.contains('@') {
        return Err(UsersError::InvalidInput {
            message: "Invalid email address".to_owned(),
        });
    }
    Ok(Some(trimmed))
}

/// Validate a display name: 1-64 chars after trimming.
pub fn validate_display_name(raw: &str) -> Result<String, UsersError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(UsersError::InvalidInput {
            message: "Display name cannot be empty".to_owned(),
        });
    }
    if name.chars().count() > MAX_DISPLAY_NAME_LEN {
        return Err(UsersError::InvalidInput {
            message: "Display name is too long".to_owned(),
        });
    }
    Ok(name.to_owned())
}

/// Validate a password: at least `min_len` chars, at most 512 UTF-8 bytes.
pub fn validate_password(raw: &str, min_len: usize) -> Result<(), UsersError> {
    if raw.chars().count() < min_len {
        return Err(UsersError::InvalidInput {
            message: format!("Password must be at least {min_len} characters"),
        });
    }
    if raw.len() > MAX_PASSWORD_BYTES {
        return Err(UsersError::InvalidInput {
            message: "Password is too long".to_owned(),
        });
    }
    Ok(())
}

/// Validate a companion device label: collapse whitespace, 1-80 chars.
pub fn validate_device_label(raw: &str) -> Result<String, UsersError> {
    let label = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if label.is_empty() || label.chars().count() > MAX_DEVICE_LABEL_LEN {
        return Err(UsersError::InvalidInput {
            message: "Invalid device name".to_owned(),
        });
    }
    Ok(label)
}

// ---------------------------------------------------------------------------
// Profile
// ---------------------------------------------------------------------------

/// GET /me: own profile.
pub async fn get_profile(
    deps: &UsersDeps,
    caller: &Principal,
) -> Result<ProfileResponse, UsersError> {
    let user = own_user(deps, caller).await?;
    Ok(ProfileResponse {
        user: user_response(deps, &user).await?,
    })
}

/// PATCH /me: change display name.
pub async fn update_display_name(
    deps: &UsersDeps,
    caller: &Principal,
    display_name: &str,
) -> Result<UserResponse, UsersError> {
    let name = validate_display_name(display_name)?;
    deps.users
        .update_profile(caller.user_id(), Some(&name), None)
        .await
        .map_err(store_internal)?;
    deps.events.publish(Event::ProfileDisplayNameChanged(
        ProfileDisplayNameChanged {
            user_id: caller.user_id().to_owned(),
            display_name: name,
        },
    ));
    user_response(deps, &own_user(deps, caller).await?).await
}

/// PUT /me/username: rename self. Taken names are a 409.
pub async fn update_username(
    deps: &UsersDeps,
    caller: &Principal,
    username: &str,
) -> Result<UserResponse, UsersError> {
    let (lower, display) = validate_username(username)?;
    deps.users
        .update_username(caller.user_id(), &lower, &display)
        .await
        .map_err(|error| match error {
            StoreError::Conflict => UsersError::Conflict {
                message: "Username already taken".to_owned(),
            },
            StoreError::Internal(cause) => UsersError::internal(&cause),
            StoreError::Busy => UsersError::Busy,
        })?;
    user_response(deps, &own_user(deps, caller).await?).await
}

/// PUT /me/email: set or clear the email. Taken addresses are a 409.
pub async fn update_email(
    deps: &UsersDeps,
    caller: &Principal,
    email: Option<&str>,
) -> Result<UserResponse, UsersError> {
    let normalized = normalize_email(email)?;
    if let Some(candidate) = normalized.as_deref() {
        let existing = deps
            .users
            .get_by_email(candidate)
            .await
            .map_err(store_internal)?;
        if existing
            .as_ref()
            .is_some_and(|row| row.id != caller.user_id())
        {
            return Err(UsersError::Conflict {
                message: "Email already in use".to_owned(),
            });
        }
    }
    deps.users
        .update_email(caller.user_id(), normalized.as_deref())
        .await
        .map_err(|error| match error {
            StoreError::Conflict => UsersError::Conflict {
                message: "Email already in use".to_owned(),
            },
            StoreError::Internal(cause) => UsersError::internal(&cause),
            StoreError::Busy => UsersError::Busy,
        })?;
    user_response(deps, &own_user(deps, caller).await?).await
}

/// POST /me/password: change password, proving the current one.
pub async fn change_password(
    deps: &UsersDeps,
    caller: &Principal,
    current_password: &str,
    new_password: &str,
) -> Result<UserResponse, UsersError> {
    deps.require_password_login()?;
    let local = deps
        .users
        .local_credential(caller.user_id())
        .await
        .map_err(store_internal)?
        .ok_or_else(|| UsersError::Conflict {
            message: "No local password is set for this account".to_owned(),
        })?;
    if !check_password(deps, current_password, &local.scheme, &local.hash).await? {
        // Not a 401: the session is fine, and the web UI signs out on a 401.
        return Err(UsersError::InvalidInput {
            message: "Current password is incorrect".to_owned(),
        });
    }
    validate_password(new_password, deps.min_password_length())?;
    screen_password(deps, new_password).await?;
    let hash = hash_password(deps, new_password).await?;
    // One write: the new hash lands and every other session of the account
    // dies with the old password. The session making the change stays.
    let replaced = deps
        .users
        .change_local_hash(
            caller.user_id(),
            &local.hash,
            native_scheme(),
            &hash,
            caller.session_id(),
        )
        .await
        .map_err(store_internal)?;
    if !replaced {
        return Err(UsersError::Conflict {
            message: "Your password changed while this request was running. Try again.".to_owned(),
        });
    }
    user_response(deps, &own_user(deps, caller).await?).await
}

/// POST /me/local-password: set the first local password on an account
/// without one (SSO-created accounts). Needs a standard session.
pub async fn set_local_password(
    deps: &UsersDeps,
    caller: &Principal,
    new_password: &str,
) -> Result<UserResponse, UsersError> {
    deps.require_password_login()?;
    caller.require_standard_session()?;
    let existing = deps
        .users
        .local_credential(caller.user_id())
        .await
        .map_err(store_internal)?;
    if existing.is_some() {
        return Err(UsersError::Conflict {
            message: "A local password already exists; use change password instead".to_owned(),
        });
    }
    let user = own_user(deps, caller).await?;
    if user.username.is_none() {
        return Err(UsersError::InvalidInput {
            message: "Choose a username first".to_owned(),
        });
    }
    validate_password(new_password, deps.min_password_length())?;
    screen_password(deps, new_password).await?;
    let hash = hash_password(deps, new_password).await?;
    deps.users
        .insert_local_credential(LocalCredential {
            id: deps.ids.new_id(),
            user_id: caller.user_id().to_owned(),
            scheme: native_scheme().to_owned(),
            hash,
        })
        .await
        .map_err(|error| match error {
            StoreError::Conflict => UsersError::Conflict {
                message: "Could not set a local password".to_owned(),
            },
            StoreError::Internal(cause) => UsersError::internal(&cause),
            StoreError::Busy => UsersError::Busy,
        })?;
    user_response(deps, &own_user(deps, caller).await?).await
}

/// Served avatar path for one user. The version query busts image caches
/// after a re-upload; the route ignores it when serving.
pub fn avatar_url(user_id: &str, version: &str) -> String {
    format!("/api/v3/users/{user_id}/avatar?v={version}")
}

/// POST /me/avatar: store a new avatar from a JSON base64 upload.
pub async fn upload_avatar(
    deps: &UsersDeps,
    caller: &Principal,
    content_type: &str,
    image_base64: &str,
) -> Result<UserResponse, UsersError> {
    if !ALLOWED_AVATAR_TYPES.contains(&content_type) {
        return Err(UsersError::InvalidInput {
            message: "Invalid image type. Allowed: JPEG, PNG, WebP, GIF".to_owned(),
        });
    }
    let bytes = B64
        .decode(image_base64.trim())
        .map_err(|_| UsersError::InvalidInput {
            message: "Invalid image data".to_owned(),
        })?;
    if bytes.len() > MAX_AVATAR_BYTES {
        return Err(UsersError::InvalidInput {
            message: "Image too large. Maximum size is 5 MB".to_owned(),
        });
    }
    deps.avatars
        .save(caller.user_id(), content_type, &bytes)
        .await
        .map_err(store_internal)?;
    let nonce = hex::encode(random_bytes::<3>()?);
    let version = format!("{}-{nonce}", clock_now(deps));
    let url = avatar_url(caller.user_id(), &version);
    deps.users
        .update_profile(caller.user_id(), None, Some(&url))
        .await
        .map_err(store_internal)?;
    user_response(deps, &own_user(deps, caller).await?).await
}

/// GET /users/{id}/avatar: self-or-admin read; admins need every avatar so
/// the admin user list renders.
pub async fn get_avatar(
    deps: &UsersDeps,
    caller: &Principal,
    user_id: &str,
) -> Result<(Vec<u8>, String), UsersError> {
    if caller.user_id() != user_id && !caller.is_admin() {
        return Err(UsersError::Forbidden {
            message: "Forbidden".to_owned(),
        });
    }
    deps.avatars
        .load(user_id)
        .await
        .map_err(store_internal)?
        .ok_or(UsersError::NotFound)
}
