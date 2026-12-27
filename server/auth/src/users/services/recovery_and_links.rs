//! Password recovery codes and per-user Last.fm account linking.

use super::super::super::session::tokens;
use super::super::error::UsersError;
use super::super::models::{
    LastFmConnection, LastFmSessionResponse, LastFmTokenResponse, LocalCredential, PasswordReset,
    RecoveryCode, RecoveryCodeResponse,
};
use super::super::roles::Admin;
use super::super::stores::{LastFmError, LastFmKeys, StoreError};
use super::super::{UsersDeps, clock_now};
use super::profile::validate_password;
use super::{hash_password, native_scheme, screen_password, store_internal};
use crate::sqlite::{RecoveryCodes, Users};

// ---------------------------------------------------------------------------
// Password recovery (no live mail; codes travel out of band)
// ---------------------------------------------------------------------------

/// Recovery code lifetime: 15 minutes, kept from v2.
pub const RECOVERY_TTL_SECS: i64 = 15 * 60;
/// Recovery code alphabet (no ambiguous chars), kept from v2.
pub const RECOVERY_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Recovery code length, kept from v2.
pub const RECOVERY_LEN: usize = 20;

/// A fresh code as (display form, hash at rest): 20 alphabet chars shown in
/// groups of four, stored as SHA-256.
fn new_recovery_code() -> Result<(String, String), getrandom::Error> {
    let mut bytes = [0u8; RECOVERY_LEN];
    getrandom::fill(&mut bytes)?;
    let canonical: String = bytes
        .iter()
        .map(|byte| RECOVERY_ALPHABET[(usize::from(*byte)) % RECOVERY_ALPHABET.len()] as char)
        .collect();
    let display = canonical
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("-");
    Ok((display, tokens::hash_token(&canonical)))
}

/// Canonicalize a submitted code: ignore dashes, spaces, and case.
pub fn canonicalize_recovery_code(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '-')
        .collect::<String>()
        .to_uppercase()
}

/// Why a recovery code was not issued.
#[derive(Debug, thiserror::Error)]
pub enum RecoveryIssueError {
    /// No user has this id.
    #[error("no such user")]
    UnknownUser,
    /// The account signs in through another service only, and the caller
    /// may not hand out a first password.
    #[error("the account has no local password")]
    NoLocalPassword,
    /// The account has no username, so it could not sign in with a
    /// password or name itself on the reset page.
    #[error("the account has no username")]
    NoUsername,
    /// The OS random generator failed.
    #[error("random generator failed: {0}")]
    Random(String),
    /// A store read or write failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Which accounts a caller may issue a recovery code for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryReach {
    /// Accounts that already have a local password. The admin route: an
    /// admin must not be able to put a password on someone else's
    /// single-sign-on account.
    LocalPasswordOnly,
    /// Also accounts with none, whose reset then creates the password.
    /// The offline tool only: access to the data directory is the proof.
    AnyAccount,
}

/// A code just issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedRecoveryCode {
    /// The code (shown once) and its expiry.
    pub code: RecoveryCodeResponse,
    /// False when using the code will create the account's first password.
    pub has_local_password: bool,
}

/// Issue a recovery code for one user: 15-minute TTL, one live code per
/// user (a new one replaces the last), only the hash stored. The admin
/// route and the offline tool both issue through here.
pub async fn issue_recovery_code(
    users: &Users,
    recovery: &RecoveryCodes,
    user_id: &str,
    reach: RecoveryReach,
    now: i64,
) -> Result<IssuedRecoveryCode, RecoveryIssueError> {
    let user = users
        .get_by_id(user_id)
        .await?
        .ok_or(RecoveryIssueError::UnknownUser)?;
    let has_local_password = users.local_credential(&user.id).await?.is_some();
    if !has_local_password {
        if reach == RecoveryReach::LocalPasswordOnly {
            return Err(RecoveryIssueError::NoLocalPassword);
        }
        if user.username.is_none() {
            return Err(RecoveryIssueError::NoUsername);
        }
    }
    let (display, code_hash) =
        new_recovery_code().map_err(|cause| RecoveryIssueError::Random(cause.to_string()))?;
    let expires_at = now + RECOVERY_TTL_SECS;
    recovery
        .store(RecoveryCode {
            user_id: user.id,
            code_hash,
            created_at: now,
            expires_at,
        })
        .await?;
    Ok(IssuedRecoveryCode {
        code: RecoveryCodeResponse {
            recovery_code: display,
            expires_at,
        },
        has_local_password,
    })
}

/// POST /admin/users/{id}/recovery-code: mint a code for a local account.
/// The code returns once; delivery is out of band (shown to the admin).
pub async fn admin_mint_recovery_code(
    deps: &UsersDeps,
    _admin: &Admin,
    user_id: &str,
) -> Result<RecoveryCodeResponse, UsersError> {
    deps.require_password_login()?;
    issue_recovery_code(
        &deps.users,
        &deps.recovery,
        user_id,
        RecoveryReach::LocalPasswordOnly,
        clock_now(deps),
    )
    .await
    .map(|issued| issued.code)
    .map_err(|error| match error {
        RecoveryIssueError::UnknownUser => UsersError::NotFound,
        RecoveryIssueError::NoLocalPassword | RecoveryIssueError::NoUsername => {
            UsersError::Conflict {
                message: "Local password recovery is not available for this account".to_owned(),
            }
        }
        RecoveryIssueError::Random(cause) => {
            UsersError::internal(&format_args!("random generator failed: {cause}"))
        }
        RecoveryIssueError::Store(error) => store_internal(error),
    })
}

/// POST /auth/password-recovery/reset (public): consume a code to set a new
/// password. Failures share one message: no username/code oracle.
///
/// A code for an account with no local password creates one, so what
/// keeps this route from putting a password on a single-sign-on account
/// is who writes code rows. The admin route refuses an account without a
/// local password. The offline tool issues for any account, and running
/// it takes access to the data directory. The v2 importer copies v2's
/// rows with their expiry; v2 issued none for a passwordless account, and
/// an import file comes from whoever already holds the database. Any
/// future path that removes a local password must delete the account's
/// pending codes in the same transaction.
pub async fn reset_password(deps: &UsersDeps, body: &PasswordReset) -> Result<(), UsersError> {
    deps.require_password_login()?;
    validate_password(&body.new_password, deps.min_password_length())?;
    let canonical = canonicalize_recovery_code(&body.recovery_code);
    let now = clock_now(deps);
    let found = deps
        .recovery
        .find_live_by_hash(&tokens::hash_token(&canonical), now)
        .await
        .map_err(store_internal)?;
    let invalid = || UsersError::Unauthorized {
        message: "Invalid or expired recovery code".to_owned(),
    };
    let Some(code) = found else {
        return Err(invalid());
    };
    let owner = deps
        .users
        .get_by_id(&code.user_id)
        .await
        .map_err(store_internal)?;
    let matches = owner.as_ref().and_then(|row| row.username.as_deref())
        == Some(body.username.trim().to_lowercase().as_str());
    if !matches {
        return Err(invalid());
    }
    let local = deps
        .users
        .local_credential(&code.user_id)
        .await
        .map_err(store_internal)?;
    // Only a caller holding a live code reaches the breach screen, so the
    // public reset route cannot be used to probe the HIBP service.
    screen_password(deps, &body.new_password).await?;
    let hash = hash_password(deps, &body.new_password).await?;
    // One atomic write: the new hash lands, every prior session dies, and
    // the code is consumed. A reset that left sessions live would hand the
    // account to whoever holds an old token.
    let replaced = match local {
        Some(local) => {
            deps.users
                .complete_recovery_reset(&code.user_id, &local.hash, native_scheme(), &hash)
                .await
        }
        None => {
            deps.users
                .complete_recovery_first_password(
                    LocalCredential {
                        id: deps.ids.new_id(),
                        user_id: code.user_id.clone(),
                        scheme: native_scheme().to_owned(),
                        hash,
                    },
                    &code.code_hash,
                    now,
                )
                .await
        }
    }
    .map_err(store_internal)?;
    if !replaced {
        return Err(invalid());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-user Last.fm (v3 has no admin-global pair)
// ---------------------------------------------------------------------------

/// Why a Last.fm link route refused. The two 409s get their own codes so
/// the web UI offers the key form only when a key pair is missing.
#[derive(Debug)]
pub enum LastFmLinkError {
    /// The admin left Last.fm switched off on this server.
    Off,
    /// Neither the server nor the user has a key pair to sign with.
    NoKeyPair,
    /// Any other users failure.
    Users(UsersError),
}

impl From<UsersError> for LastFmLinkError {
    fn from(error: UsersError) -> Self {
        Self::Users(error)
    }
}

/// Last.fm master-switch guard. Reads live on every call.
fn require_lastfm_enabled(deps: &UsersDeps) -> Result<(), LastFmLinkError> {
    if deps.lastfm_switch.enabled() {
        Ok(())
    } else {
        Err(LastFmLinkError::Off)
    }
}

/// Map a Last.fm client failure. Transport faults are fixed-body 502s;
/// unapproved tokens are a 409 (user action pending, not an outage);
/// rejections are a 400 naming no secret material.
fn lastfm_error(error: LastFmError) -> UsersError {
    match error {
        LastFmError::Transport => UsersError::upstream(&"last.fm unreachable"),
        LastFmError::TokenNotAuthorized => UsersError::Conflict {
            message: "Last.fm access hasn't been approved yet. Approve it, then try again."
                .to_owned(),
        },
        LastFmError::Configuration => UsersError::InvalidInput {
            message: "Last.fm rejected the request. Check the stored credentials and try again."
                .to_owned(),
        },
    }
}

/// PUT /me/connections/lastfm: store the user's own API credentials, which
/// override the instance pair for this user.
/// The `********` mask keeps the stored value per field; storing
/// a new key unlinks the old session.
pub async fn lastfm_set_credentials(
    deps: &UsersDeps,
    user_id: &str,
    api_key: &str,
    shared_secret: &str,
) -> Result<LastFmConnection, LastFmLinkError> {
    require_lastfm_enabled(deps)?;
    let mask = droppedneedle_kernel::runtime_config::SECRET_MASK;
    let current = deps.lastfm.get(user_id).await.map_err(store_internal)?;
    // Resolves one field to its stored ciphertext plus whether the plaintext
    // changed. The comparison decrypts first: ciphertext never compares
    // equal (fresh nonce per seal), so comparing it would unlink on every
    // resubmit. An undecryptable stored value counts as changed.
    let resolve =
        |raw: &str, stored: Option<String>, what: &str| -> Result<(String, bool), UsersError> {
            if raw == mask {
                let cipher = stored.ok_or_else(|| UsersError::InvalidInput {
                    message: format!("Last.fm {what} is required"),
                })?;
                return Ok((cipher, false));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(UsersError::InvalidInput {
                    message: format!("Last.fm {what} is required"),
                });
            }
            let unchanged = stored
                .as_deref()
                .and_then(|cipher| deps.crypto.decrypt(cipher).ok())
                .as_deref()
                == Some(trimmed);
            let cipher = deps
                .crypto
                .encrypt(trimmed)
                .map_err(|cause| UsersError::internal(&cause))?;
            Ok((cipher, !unchanged))
        };
    let (key_cipher, key_changed) = resolve(
        api_key,
        current
            .as_ref()
            .and_then(|link| link.api_key_encrypted.clone()),
        "API key",
    )?;
    let (secret_cipher, secret_changed) = resolve(
        shared_secret,
        current
            .as_ref()
            .and_then(|link| link.shared_secret_encrypted.clone()),
        "shared secret",
    )?;
    let link = LastFmConnection {
        configured: true,
        api_key_encrypted: Some(key_cipher),
        shared_secret_encrypted: Some(secret_cipher),
        username: if key_changed || secret_changed {
            None
        } else {
            current.as_ref().and_then(|link| link.username.clone())
        },
        session_key_encrypted: if key_changed || secret_changed {
            None
        } else {
            current
                .as_ref()
                .and_then(|link| link.session_key_encrypted.clone())
        },
    };
    deps.lastfm
        .upsert(user_id, link.clone())
        .await
        .map_err(store_internal)?;
    Ok(link)
}

/// Decrypt one user's own key pair. Decrypt failure is a 500: the row is
/// corrupt or the install was re-keyed.
fn own_lastfm_keys(
    deps: &UsersDeps,
    link: &LastFmConnection,
) -> Result<LastFmKeys, LastFmLinkError> {
    let (Some(key_cipher), Some(secret_cipher)) = (
        link.api_key_encrypted.as_deref(),
        link.shared_secret_encrypted.as_deref(),
    ) else {
        return Err(LastFmLinkError::NoKeyPair);
    };
    let decrypt = |cipher: &str| {
        deps.crypto
            .decrypt(cipher)
            .map_err(|cause| UsersError::internal(&cause))
    };
    Ok(LastFmKeys {
        api_key: decrypt(key_cipher)?,
        shared_secret: decrypt(secret_cipher)?,
    })
}

/// The key pair one user signs with: their own pair when they stored one,
/// else the instance pair the admin saved (v2 parity).
fn lastfm_keys_for(
    deps: &UsersDeps,
    link: Option<&LastFmConnection>,
) -> Result<LastFmKeys, LastFmLinkError> {
    match link.filter(|link| link.configured) {
        Some(link) => own_lastfm_keys(deps, link),
        None => deps
            .lastfm_switch
            .instance_keys()
            .ok_or(LastFmLinkError::NoKeyPair),
    }
}

/// POST /me/connections/lastfm/token: fetch a sign-in token + approval URL.
pub async fn lastfm_request_token(
    deps: &UsersDeps,
    user_id: &str,
) -> Result<LastFmTokenResponse, LastFmLinkError> {
    require_lastfm_enabled(deps)?;
    let link = deps.lastfm.get(user_id).await.map_err(store_internal)?;
    let keys = lastfm_keys_for(deps, link.as_ref())?;
    let (token, auth_url) = deps
        .lastfm_client
        .request_token(&keys.api_key, &keys.shared_secret)
        .await
        .map_err(lastfm_error)?;
    deps.lastfm_pending.remember(user_id, &token);
    Ok(LastFmTokenResponse { token, auth_url })
}

/// POST /me/connections/lastfm/session: exchange an approved token. The
/// session key is stored sealed; a user without their own pair keeps none
/// and signs with the instance pair.
pub async fn lastfm_exchange_session(
    deps: &UsersDeps,
    user_id: &str,
    token: &str,
) -> Result<LastFmSessionResponse, LastFmLinkError> {
    require_lastfm_enabled(deps)?;
    // Only the user who asked for this token may exchange it.
    if !deps.lastfm_pending.is_pending_for(user_id, token) {
        return Err(UsersError::Conflict {
            message: "This Last.fm sign-in has expired or was not started here. Start again."
                .to_owned(),
        }
        .into());
    }
    let link = deps.lastfm.get(user_id).await.map_err(store_internal)?;
    let keys = lastfm_keys_for(deps, link.as_ref())?;
    let (username, session_key) = deps
        .lastfm_client
        .exchange_session(&keys.api_key, &keys.shared_secret, token)
        .await
        .map_err(lastfm_error)?;
    let session_cipher = deps
        .crypto
        .encrypt(&session_key)
        .map_err(|cause| UsersError::internal(&cause))?;
    let base = link.unwrap_or(LastFmConnection {
        configured: false,
        api_key_encrypted: None,
        shared_secret_encrypted: None,
        username: None,
        session_key_encrypted: None,
    });
    deps.lastfm
        .upsert(
            user_id,
            LastFmConnection {
                username: Some(username.clone()),
                session_key_encrypted: Some(session_cipher),
                ..base
            },
        )
        .await
        .map_err(store_internal)?;
    deps.lastfm_pending.forget(token);
    Ok(LastFmSessionResponse {
        username,
        linked: true,
    })
}

/// DELETE /me/connections/lastfm: unlink (drops credentials and session).
/// Idempotent: unlinking twice still succeeds.
pub async fn lastfm_unlink(deps: &UsersDeps, user_id: &str) -> Result<(), UsersError> {
    deps.lastfm.delete(user_id).await.map_err(store_internal)?;
    Ok(())
}
