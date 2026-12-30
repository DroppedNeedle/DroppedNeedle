//! App passwords and admin API key services.

use super::super::super::session::tokens;
use super::super::error::UsersError;
use super::super::models::{
    API_KEY_PREFIX, AdminAppPasswordView, ApiKeyListResponse, ApiKeySummary, AppPasswordCreate,
    AppPasswordCreatedResponse, AppPasswordListResponse, AppPasswordRecord, AppPasswordView,
    CreateApiKeyRequest, CreateApiKeyResponse,
};
use super::super::roles::{Admin, Principal};
use super::super::{UsersDeps, clock_now};
use super::{fresh_secret, store_internal};
use crate::app_connect::Redeemed;
use crate::sqlite::{MAX_ACTIVE_API_KEYS, NewApiKey};

// ---------------------------------------------------------------------------
// App passwords (+ the compat verification contract)
// ---------------------------------------------------------------------------

/// App-password name cap.
pub const MAX_APP_PASSWORD_NAME_LEN: usize = 128;
/// Live app passwords per user, kept from v2.
pub const MAX_ACTIVE_APP_PASSWORDS: u64 = 25;
/// API key label cap.
pub const MAX_API_KEY_NAME_LEN: usize = 80;

fn app_password_view(row: &AppPasswordRecord) -> AppPasswordView {
    AppPasswordView {
        id: row.id.clone(),
        name: row.name.clone(),
        created_at: row.created_at,
        last_used_at: row.last_used_at,
        last_client: row.last_client.clone(),
    }
}

/// GET /me/app-passwords: own live app passwords, oldest first.
pub async fn list_app_passwords(
    deps: &UsersDeps,
    user_id: &str,
) -> Result<AppPasswordListResponse, UsersError> {
    let rows = deps
        .app_passwords
        .list_active_by_user(user_id)
        .await
        .map_err(store_internal)?;
    Ok(AppPasswordListResponse {
        app_passwords: rows.iter().map(app_password_view).collect(),
    })
}

/// POST /me/app-passwords: create one. The secret returns once, never again.
/// Needs a standard session: a device token must not mint a permanent
/// credential.
pub async fn create_app_password(
    deps: &UsersDeps,
    caller: &Principal,
    body: &AppPasswordCreate,
) -> Result<AppPasswordCreatedResponse, UsersError> {
    caller.require_standard_session()?;
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("App password");
    if name.chars().count() > MAX_APP_PASSWORD_NAME_LEN {
        return Err(UsersError::InvalidInput {
            message: "App-password name is too long".to_owned(),
        });
    }
    let (row, secret) = fresh_app_password(deps, caller.user_id(), name)?;
    // The cap is checked inside the insert transaction, so parallel
    // creates cannot overshoot it.
    let inserted = deps
        .app_passwords
        .insert_capped(row.clone(), MAX_ACTIVE_APP_PASSWORDS)
        .await
        .map_err(store_internal)?;
    if !inserted {
        return Err(UsersError::Conflict {
            message: format!(
                "App-password limit reached ({MAX_ACTIVE_APP_PASSWORDS}). Revoke one before creating another."
            ),
        });
    }
    Ok(AppPasswordCreatedResponse {
        id: row.id,
        name: row.name,
        secret,
        created_at: row.created_at,
    })
}

/// A new app-password row for `user_id` named `name`, and its secret.
fn fresh_app_password(
    deps: &UsersDeps,
    user_id: &str,
    name: &str,
) -> Result<(AppPasswordRecord, String), UsersError> {
    let secret = fresh_secret()?;
    let encrypted = deps
        .crypto
        .encrypt(&secret)
        .map_err(|cause| UsersError::internal(&cause))?;
    let row = AppPasswordRecord {
        id: deps.ids.new_id(),
        user_id: user_id.to_owned(),
        name: name.to_owned(),
        secret_sha256: tokens::hash_token(&secret),
        secret_encrypted: encrypted,
        created_at: clock_now(deps),
        last_used_at: None,
        last_client: None,
    };
    Ok((row, secret))
}

/// Mint an app password for the user who allowed an app connect code, in
/// place of the user's live ones of the same name, which are revoked in the
/// same transaction: an app that signs in again on the same device replaces
/// its old password instead of piling up new ones. Only a redeemed code
/// mints here. `None` when the user holds the most app passwords allowed
/// under other names.
pub(crate) async fn replace_app_password(
    deps: &UsersDeps,
    grant: &Redeemed,
) -> Result<Option<AppPasswordCreatedResponse>, UsersError> {
    let (row, secret) = fresh_app_password(deps, grant.user_id(), grant.password_name())?;
    let replaced = deps
        .app_passwords
        .replace_named(row.clone(), MAX_ACTIVE_APP_PASSWORDS)
        .await
        .map_err(store_internal)?;
    let Some(replaced) = replaced else {
        return Ok(None);
    };
    tracing::info!(
        user_id = grant.user_id(),
        app_password_id = %row.id,
        replaced,
        "app password minted by app connect"
    );
    Ok(Some(AppPasswordCreatedResponse {
        id: row.id,
        name: row.name,
        secret,
        created_at: row.created_at,
    }))
}

/// DELETE /me/app-passwords/{id}: revoke one own app password. Foreign or
/// unknown ids are 404: no cross-user oracle.
pub async fn revoke_app_password(
    deps: &UsersDeps,
    user_id: &str,
    app_password_id: &str,
) -> Result<(), UsersError> {
    let row = deps
        .app_passwords
        .get_by_id(app_password_id)
        .await
        .map_err(store_internal)?;
    match row {
        Some(row) if row.user_id == user_id => {
            deps.app_passwords
                .revoke(app_password_id)
                .await
                .map_err(store_internal)?;
            Ok(())
        }
        _ => Err(UsersError::NotFound),
    }
}

/// GET /admin/app-passwords: every live app password with its owner.
/// Ownerless rows (mid-cascade) are skipped, never shown as ghosts.
pub async fn admin_list_app_passwords(
    deps: &UsersDeps,
    _admin: &Admin,
) -> Result<Vec<AdminAppPasswordView>, UsersError> {
    let rows = deps
        .app_passwords
        .list_all_active()
        .await
        .map_err(store_internal)?;
    let owner_ids: Vec<String> = rows.iter().map(|row| row.user_id.clone()).collect();
    let owners = deps
        .users
        .get_by_ids(&owner_ids)
        .await
        .map_err(store_internal)?;
    let mut views = Vec::new();
    for row in &rows {
        let Some(owner) = owners.iter().find(|user| user.id == row.user_id) else {
            continue;
        };
        let owner_username = owner
            .username_display
            .clone()
            .or_else(|| owner.username.clone())
            .unwrap_or_else(|| owner.display_name.clone());
        views.push(AdminAppPasswordView {
            id: row.id.clone(),
            user_id: row.user_id.clone(),
            owner_username,
            owner_display_name: owner.display_name.clone(),
            name: row.name.clone(),
            created_at: row.created_at,
            last_used_at: row.last_used_at,
            last_client: row.last_client.clone(),
        });
    }
    Ok(views)
}

/// DELETE /admin/app-passwords/{id}: revoke any user's app password.
/// Unknown or already-revoked ids are 404.
pub async fn admin_revoke_app_password(
    deps: &UsersDeps,
    _admin: &Admin,
    app_password_id: &str,
) -> Result<(), UsersError> {
    let revoked = deps
        .app_passwords
        .revoke(app_password_id)
        .await
        .map_err(store_internal)?;
    if revoked {
        Ok(())
    } else {
        Err(UsersError::NotFound)
    }
}

// ---------------------------------------------------------------------------
// Admin API keys
// ---------------------------------------------------------------------------

/// GET /admin/api-keys: every unrevoked admin API key, newest first.
pub async fn list_api_keys(
    deps: &UsersDeps,
    _admin: &Admin,
) -> Result<ApiKeyListResponse, UsersError> {
    let keys = deps.api_keys.list().await.map_err(store_internal)?;
    Ok(ApiKeyListResponse { keys })
}

/// POST /admin/api-keys: create a scoped admin API key. The raw token is
/// returned once. Requires a standard session (companion tokens and API keys
/// cannot mint keys).
pub async fn create_api_key(
    deps: &UsersDeps,
    admin: &Admin,
    body: &CreateApiKeyRequest,
) -> Result<CreateApiKeyResponse, UsersError> {
    admin.require_standard_session()?;
    let name = body.name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_API_KEY_NAME_LEN
        || name.chars().any(char::is_control)
    {
        return Err(UsersError::InvalidInput {
            message: format!("API key name must be 1 to {MAX_API_KEY_NAME_LEN} characters"),
        });
    }
    let suffix = tokens::mint_token()
        .map_err(|cause| UsersError::internal(&format_args!("random generator failed: {cause}")))?;
    let token = format!("{API_KEY_PREFIX}{suffix}");
    let key_prefix: String = token.chars().take(12).collect();
    let token_hash = tokens::hash_token(&token);
    let now = clock_now(deps);
    let expires_at = body.expiry.expires_at(now);
    let id = deps.ids.new_id();
    let inserted = deps
        .api_keys
        .insert_capped(
            NewApiKey {
                id: id.clone(),
                user_id: admin.user_id().to_owned(),
                name: name.to_owned(),
                key_prefix: key_prefix.clone(),
                token_hash,
                scope: body.scope,
                created_at: now,
                expires_at,
            },
            now,
            MAX_ACTIVE_API_KEYS,
        )
        .await
        .map_err(store_internal)?;
    if !inserted {
        return Err(UsersError::Conflict {
            message: format!(
                "API key limit reached ({MAX_ACTIVE_API_KEYS}). Revoke one before creating another."
            ),
        });
    }
    let created_by = match deps
        .users
        .get_by_id(admin.user_id())
        .await
        .map_err(store_internal)?
    {
        Some(user) => user
            .username_display
            .or(user.username)
            .unwrap_or(user.display_name),
        None => admin.username_display().to_owned(),
    };
    Ok(CreateApiKeyResponse {
        key: ApiKeySummary {
            id,
            name: name.to_owned(),
            key_prefix,
            scope: body.scope,
            user_id: admin.user_id().to_owned(),
            created_by,
            created_at: now,
            expires_at,
            last_used_at: None,
            expired: false,
        },
        token,
    })
}

/// DELETE /admin/api-keys/{id}: revoke one admin API key. Requires a standard
/// session. Unknown or already-revoked ids are 404.
pub async fn revoke_api_key(
    deps: &UsersDeps,
    admin: &Admin,
    key_id: &str,
) -> Result<(), UsersError> {
    admin.require_standard_session()?;
    let revoked = deps.api_keys.revoke(key_id).await.map_err(store_internal)?;
    if revoked {
        Ok(())
    } else {
        Err(UsersError::NotFound)
    }
}
