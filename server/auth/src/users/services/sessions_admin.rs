//! Sessions, user directory, first-admin setup, and admin user management.

use droppedneedle_kernel::events::{
    Event, LibraryChangeReason, LibraryChanged, ProfileDisplayNameChanged, UserNotice, new_event_id,
};

use super::super::super::session::store::NewSession;
use super::super::super::session::tokens;
use super::super::error::UsersError;
use super::super::models::{
    AdminUserListResponse, DeviceSessionMint, DeviceSessionResponse, LibrarySetting,
    LocalCredential, SessionListResponse, SessionView, UserDirectoryResponse, UserRecord,
    UserResponse,
};
use super::super::roles::{Admin, Principal, Role};
use super::super::stores::{RoleChange, StoreError, UserDeletion};
use super::super::{UsersDeps, clock_now};
use super::profile::{
    MAX_DISPLAY_NAME_LEN, normalize_email, validate_device_label, validate_display_name,
    validate_password, validate_username,
};
use super::{
    fresh_secret, hash_password, native_scheme, own_user, response_of, screen_password,
    store_internal, user_response,
};

// ---------------------------------------------------------------------------
// Sessions (session-list UI backend)
// ---------------------------------------------------------------------------

/// Prefix marking companion rows in the shared token table, kept from v2.
pub const COMPANION_LABEL_PREFIX: &str = "DroppedNeedle companion \u{b7} ";

/// Strip the companion marker prefix back to the device label for display.
pub fn companion_label(user_agent: &str) -> &str {
    user_agent
        .strip_prefix(COMPANION_LABEL_PREFIX)
        .unwrap_or(user_agent)
}

/// GET /users/directory: the id and display name of every user who set a
/// display name, by name, for picking whom to share with. Nothing else
/// about them, and never a login name.
pub async fn user_directory(deps: &UsersDeps) -> Result<UserDirectoryResponse, UsersError> {
    let users = deps.users.directory().await.map_err(store_internal)?;
    Ok(UserDirectoryResponse { users })
}

/// GET /auth/sessions: own sessions, current first, then newest first.
pub async fn list_sessions(
    deps: &UsersDeps,
    caller: &Principal,
) -> Result<SessionListResponse, UsersError> {
    let mut rows = deps
        .sessions
        .list_for_user(caller.user_id())
        .await
        .map_err(store_internal)?;
    rows.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    let mut views: Vec<SessionView> = rows
        .iter()
        .map(|row| SessionView {
            id: row.id.clone(),
            kind: row.kind,
            label: companion_label(&row.label).to_owned(),
            created_at: row.created_at,
            last_seen_at: row.last_seen_at,
            expires_at: row.expires_at,
            current: row.id == caller.session_id(),
        })
        .collect();
    views.sort_by_key(|a| std::cmp::Reverse(a.current));
    Ok(SessionListResponse { sessions: views })
}

/// POST /auth/device-sessions: mint a named companion token. Reminting a
/// label atomically revokes the prior same-label token. Companions cannot
/// mint (403), so token trees stay one level deep.
pub async fn mint_device_session(
    deps: &UsersDeps,
    caller: &Principal,
    body: &DeviceSessionMint,
) -> Result<DeviceSessionResponse, UsersError> {
    caller.require_standard_session()?;
    let label = validate_device_label(&body.label)?;
    own_user(deps, caller).await?;
    let token = fresh_secret()?;
    let now = clock_now(deps);
    let row = deps
        .sessions
        .replace_companion(
            caller.user_id(),
            &tokens::hash_token(&token),
            &label,
            now,
            tokens::expires_at(now),
        )
        .await
        .map_err(store_internal)?;
    Ok(DeviceSessionResponse {
        id: row.id,
        label,
        token,
        expires_at: row.expires_at,
    })
}

/// DELETE /auth/sessions/{id}: revoke one own session. Foreign or unknown
/// ids are 404, never 403: no cross-user oracle.
pub async fn revoke_session(
    deps: &UsersDeps,
    caller: &Principal,
    session_id: &str,
) -> Result<(), UsersError> {
    let revoked = deps
        .sessions
        .revoke_scoped(caller.user_id(), session_id)
        .await
        .map_err(store_internal)?;
    if revoked {
        Ok(())
    } else {
        Err(UsersError::NotFound)
    }
}

/// POST /auth/logout-all: revoke every own session.
pub async fn logout_all(deps: &UsersDeps, caller: &Principal) -> Result<(), UsersError> {
    deps.sessions
        .revoke_all_for_user(caller.user_id())
        .await
        .map_err(store_internal)?;
    Ok(())
}

/// DELETE /admin/users/{id}/sessions: revoke every session of one user.
pub async fn admin_revoke_user_sessions(
    deps: &UsersDeps,
    _admin: &Admin,
    user_id: &str,
) -> Result<(), UsersError> {
    let user = deps
        .users
        .get_by_id(user_id)
        .await
        .map_err(store_internal)?;
    if user.is_none() {
        return Err(UsersError::NotFound);
    }
    deps.sessions
        .revoke_all_for_user(user_id)
        .await
        .map_err(store_internal)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Admin users
// ---------------------------------------------------------------------------

/// Clamp admin list pagination to the v2 page shape.
pub fn clamp_admin_page(limit: Option<u64>, offset: Option<u64>) -> (u64, u64) {
    let limit = limit.unwrap_or(100).clamp(1, 100);
    let offset = offset.unwrap_or(0);
    (limit, offset)
}

/// GET /admin/users: one page plus the total.
pub async fn admin_list_users(
    deps: &UsersDeps,
    _admin: &Admin,
    limit: u64,
    offset: u64,
) -> Result<AdminUserListResponse, UsersError> {
    let (users, total) = deps
        .users
        .list(limit, offset)
        .await
        .map_err(store_internal)?;
    let mut views = Vec::with_capacity(users.len());
    for user in &users {
        views.push(user_response(deps, user).await?);
    }
    Ok(AdminUserListResponse {
        users: views,
        total,
    })
}

/// POST /admin/users: create a local account. Conflicts stay vague on
/// purpose (no username/email oracle for admins either).
pub async fn admin_create_user(
    deps: &UsersDeps,
    _admin: &Admin,
    username: &str,
    password: &str,
    display_name: Option<&str>,
    email: Option<&str>,
    role: Role,
) -> Result<UserResponse, UsersError> {
    create_local_user(deps, username, password, display_name, email, role, None).await
}

/// The provider name of a local password account.
const LOCAL_PROVIDER: &str = "local";

/// The session first-run setup signs the new admin in with.
pub struct SetupSession {
    /// SHA-256 hex of the raw token.
    pub token_hash: String,
    /// Client label from the request.
    pub user_agent: Option<String>,
}

/// First-run setup: create the first admin signed in with `session`, or
/// [`UsersError::Conflict`] with `setup_done` when any user already exists.
/// The account, its password, the session and the sign-in time are one
/// write, so a failure leaves nothing behind. Emptiness is decided in that
/// transaction, so a concurrent setup or first federated login cannot leave
/// two admins.
pub async fn create_first_admin(
    deps: &UsersDeps,
    username: &str,
    password: &str,
    display_name: Option<&str>,
    email: Option<&str>,
    session: SetupSession,
    setup_done: &str,
) -> Result<UserResponse, UsersError> {
    create_local_user(
        deps,
        username,
        password,
        display_name,
        email,
        Role::Admin,
        Some(session),
    )
    .await
    .map_err(|error| match error {
        UsersError::Conflict { .. } => UsersError::Conflict {
            message: setup_done.to_owned(),
        },
        other => other,
    })
}

async fn create_local_user(
    deps: &UsersDeps,
    username: &str,
    password: &str,
    display_name: Option<&str>,
    email: Option<&str>,
    role: Role,
    setup: Option<SetupSession>,
) -> Result<UserResponse, UsersError> {
    let (lower, display) = validate_username(username)?;
    validate_password(password, deps.min_password_length())?;
    screen_password(deps, password).await?;
    let normalized_email = normalize_email(email)?;
    if deps
        .users
        .get_by_username(&lower)
        .await
        .map_err(store_internal)?
        .is_some()
    {
        return Err(vague_create_conflict());
    }
    if let Some(candidate) = normalized_email.as_deref()
        && deps
            .users
            .get_by_email(candidate)
            .await
            .map_err(store_internal)?
            .is_some()
    {
        return Err(vague_create_conflict());
    }
    let name = display_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&display)
        .to_owned();
    if name.chars().count() > MAX_DISPLAY_NAME_LEN {
        return Err(UsersError::InvalidInput {
            message: "Display name is too long".to_owned(),
        });
    }
    // The first admin sees the whole library, so a scanned folder is never
    // hidden from everyone; anyone else starts as the defaults say, and
    // defaults that do not read refuse the account.
    let library = if setup.is_some() {
        LibrarySetting::WHOLE
    } else {
        let defaults = deps
            .new_accounts
            .read()
            .ok_or_else(|| UsersError::internal(&"new account defaults unreadable"))?;
        LibrarySetting::from_stored(defaults.library_mode, defaults.adds_need_approval)
    };
    let hash = hash_password(deps, password).await?;
    let user_id = deps.ids.new_id();
    let now = clock_now(deps);
    let user = UserRecord {
        id: user_id.clone(),
        username: Some(lower),
        username_display: Some(display),
        display_name: name,
        email: normalized_email,
        avatar_url: None,
        role,
        created_at: now,
        last_login_at: None,
        library,
    };
    // One transaction for the account and its password: a crash between
    // two writes would leave a passwordless account (fatal for first setup).
    let credential = LocalCredential {
        id: deps.ids.new_id(),
        user_id,
        scheme: native_scheme().to_owned(),
        hash,
    };
    if let Some(setup) = setup {
        let session = deps.sessions.standard_row(NewSession {
            user_id: user.id.clone(),
            token_hash: setup.token_hash,
            issued_at: now,
            user_agent: setup.user_agent,
        });
        let created = deps
            .users
            .insert_first_user(user.clone(), credential, session)
            .await
            .map_err(create_insert_error)?;
        if !created {
            return Err(vague_create_conflict());
        }
        // Committed: the answer is built from what was written, since a
        // read failing now would report a failed setup that happened.
        let mut user = user;
        user.last_login_at = Some(now);
        return Ok(response_of(&user, vec![LOCAL_PROVIDER.to_owned()]));
    }
    deps.users
        .insert_with_local_credential(user.clone(), credential)
        .await
        .map_err(create_insert_error)?;
    user_response(deps, &user).await
}

/// Creation-write faults: conflicts stay vague (no username/email oracle),
/// store faults are fixed 500s with a log line. Never confused: a 500
/// reported as 409 would hide an outage behind "try another name".
fn create_insert_error(error: StoreError) -> UsersError {
    match error {
        StoreError::Conflict => vague_create_conflict(),
        StoreError::Internal(cause) => UsersError::internal(&cause),
        StoreError::Busy => UsersError::Busy,
    }
}

fn vague_create_conflict() -> UsersError {
    UsersError::Conflict {
        message: "Could not create user".to_owned(),
    }
}

/// PUT /admin/users/{id}/role: change a role. Self-demotion is 403; removing
/// the last admin is 409.
pub async fn admin_set_role(
    deps: &UsersDeps,
    admin: &Admin,
    user_id: &str,
    role: Role,
) -> Result<UserResponse, UsersError> {
    if admin.user_id() == user_id && !role.is_admin() {
        return Err(UsersError::Forbidden {
            message: "Cannot remove your own admin privileges".to_owned(),
        });
    }
    // The last-admin guard runs inside the role write, so two admins
    // demoting each other at once cannot both pass it.
    match deps
        .users
        .set_role(user_id, role)
        .await
        .map_err(store_internal)?
    {
        // A new role can change whether the person's adds wait and what
        // they may play.
        RoleChange::Changed => deps.events.notify(
            user_id,
            UserNotice::LibraryChanged(LibraryChanged {
                event_id: new_event_id(),
                reason: LibraryChangeReason::SettingChanged,
                added: 0,
                declined: 0,
                album_id: None,
                album_title: None,
            }),
        ),
        RoleChange::NotFound => return Err(UsersError::NotFound),
        RoleChange::LastAdmin => {
            return Err(UsersError::Conflict {
                message: "Cannot remove the last admin account".to_owned(),
            });
        }
    }
    let updated = deps
        .users
        .get_by_id(user_id)
        .await
        .map_err(store_internal)?
        .ok_or(UsersError::NotFound)?;
    user_response(deps, &updated).await
}

/// PUT /admin/users/{id}/display-name: name another account, as at
/// creation. The name counts as chosen, as one the person saves does, so
/// the share directory lists them; they can still change it in Profile.
pub async fn admin_set_display_name(
    deps: &UsersDeps,
    admin: &Admin,
    user_id: &str,
    display_name: &str,
) -> Result<UserResponse, UsersError> {
    let name = validate_display_name(display_name)?;
    let found = deps
        .users
        .update_profile(user_id, Some(&name), None)
        .await
        .map_err(store_internal)?;
    if !found {
        return Err(UsersError::NotFound);
    }
    deps.events.publish(Event::ProfileDisplayNameChanged(
        ProfileDisplayNameChanged {
            user_id: user_id.to_owned(),
            display_name: name,
        },
    ));
    tracing::info!(
        admin = admin.user_id(),
        user = user_id,
        "admin set a display name"
    );
    let updated = deps
        .users
        .get_by_id(user_id)
        .await
        .map_err(store_internal)?
        .ok_or(UsersError::NotFound)?;
    user_response(deps, &updated).await
}

/// DELETE /admin/users/{id}: delete an account. Self-deletion is 403;
/// deleting the last admin, or an account library history still names, is
/// 409.
pub async fn admin_delete_user(
    deps: &UsersDeps,
    admin: &Admin,
    user_id: &str,
) -> Result<(), UsersError> {
    if admin.user_id() == user_id {
        return Err(UsersError::Forbidden {
            message: "Cannot delete your own account".to_owned(),
        });
    }
    match deps.users.delete(user_id).await.map_err(store_internal)? {
        UserDeletion::Deleted => {
            deps.events.publish_user_deleted(user_id);
            Ok(())
        }
        UserDeletion::NotFound => Err(UsersError::NotFound),
        UserDeletion::LastAdmin => Err(UsersError::Conflict {
            message: "Cannot delete the last admin account".to_owned(),
        }),
        UserDeletion::Referenced(records) => Err(UsersError::Conflict {
            message: format!(
                "This account is recorded on {} and cannot be deleted. Change its role instead.",
                records.join(", ")
            ),
        }),
    }
}
