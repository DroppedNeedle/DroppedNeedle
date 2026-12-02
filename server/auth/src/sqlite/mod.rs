//! The auth repositories over SQLite.
//!
//! Every repository shares a single [`AuthDb`] handle (the read pools plus
//! the writer lane, cloned out of the database runtime):
//!
//! - [`sessions`]: [`Sessions`], every session over `auth_tokens`;
//! - [`users`]: [`Users`], accounts and their local credentials and
//!   sign-in bindings, over `auth_users` and `auth_providers`, and the
//!   sign-in lookup;
//! - [`federated`]: [`FederatedUsers`] over `auth_users` plus the
//!   federated rows of `auth_providers`;
//! - [`app_passwords`] ([`AppPasswords`]), [`recovery`] ([`RecoveryCodes`]),
//!   [`lastfm`] ([`LastFmLinks`]) and [`oidc`]: one each over their
//!   like-named tables;
//! - [`connections`]: [`UserConnections`], every server write to a user's
//!   links to outside services over `user_connections`.
//!
//! Every statement is in [`sql`]; reads run on the request read pool.
//!
//! Conventions shared by every adapter:
//!
//! - Times are integer milliseconds on disk, whole unix seconds on the
//!   ports ([`super::times::secs_to_ms`] and [`super::times::ms_to_secs`]).
//!   A statement comparing a time binds milliseconds. Auth decisions depend
//!   only on expiry, revocation, and hashes, never on display times.
//! - The local credential is the `local` row's `password_hash` and
//!   `hash_scheme`; a row with both NULL holds no password, and a recovery
//!   code may give it its first one.
//! - Federated `provider_data` is `Crypto` ciphertext of the token JSON,
//!   sealed on every write and never decrypted on read (no port reads it).
//! - A busy database (a lock, a full lane queue, no free reader in time)
//!   is its own error, never the generic failure: the session store, the
//!   login lookup and the repositories answer busy, which the routes
//!   render as a 503 with `Retry-After`. The federated store has no busy
//!   variant, so there a busy database is still the generic failure.

mod api_keys;
mod app_passwords;
mod connections;
mod federated;
mod lastfm;
mod oidc;
mod recovery;
mod sessions;
pub(crate) mod sql;
mod users;

use std::sync::Arc;

use super::federated::FederatedError;
use super::users::stores::StoreError;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};

pub use api_keys::{ApiKeys, MAX_ACTIVE_API_KEYS, NewApiKey, ValidApiKey};
pub use app_passwords::AppPasswords;
pub use connections::UserConnections;
pub use federated::FederatedUsers;
pub use lastfm::{LastFmLinks, parse_lastfm};
pub use oidc::OidcStates;
pub use recovery::RecoveryCodes;
pub use sessions::{LoginWrite, Sessions};
pub use users::Users;

/// What [`forget_sealed`] cleared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForgottenAuth {
    /// App passwords revoked.
    pub app_passwords: usize,
    /// Federated sign-in token sets dropped.
    pub sign_in_tokens: usize,
    /// User links to outside services deleted: one sealed whole (media
    /// servers, ListenBrainz, Spotify) or plain JSON with sealed fields
    /// (Last.fm). The user links the service again.
    pub links: usize,
}

/// Clear what auth holds sealed under a data key that is gone, inside the
/// caller's transaction. An app password is revoked as well as emptied:
/// the Subsonic token sign-in needs its plaintext, and an active row with
/// an empty secret would accept an empty password. A federated binding
/// keeps its row with no tokens, which is how a pre-linked one looks and
/// is refilled at the next sign-in. Local password rows hold no ciphertext.
pub fn forget_sealed(conn: &rusqlite::Connection) -> rusqlite::Result<ForgottenAuth> {
    let app_passwords = conn.execute(sql::FORGET_APP_PASSWORD_SECRETS.text(), [])?;
    let sign_in_tokens = conn.execute(sql::FORGET_SIGN_IN_TOKENS.text(), [])?;
    let links = conn.execute(sql::FORGET_SEALED_LINKS.text(), [])?;
    Ok(ForgottenAuth {
        app_passwords,
        sign_in_tokens,
        links,
    })
}

/// The accounts seen after `since_ms` (unix milliseconds): those whose
/// newest session use or app password use is later, by id. The one answer
/// to "is this person active"; nothing else reads those columns for it.
///
/// # Errors
///
/// The read's failure.
pub async fn seen_since(db: &Db, since_ms: i64) -> Result<Vec<String>, DbError> {
    db.read("auth.seen_since", move |conn| {
        conn.prepare_cached(sql::SEEN_SINCE.text())?
            .query_map([Millis(since_ms)], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()
            .map_err(DbError::from)
    })
    .await
}

/// Shared SQLite handle for every auth adapter, with the clock its rows
/// are stamped by. `Clone` is cheap; clones share the database.
#[derive(Clone)]
pub struct AuthDb {
    db: Db,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for AuthDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthDb")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

impl AuthDb {
    /// Handle over the runtime's database and clock.
    pub fn new(db: &Db, clock: Arc<dyn Clock>) -> Self {
        Self {
            db: db.clone(),
            clock,
        }
    }

    /// One read on the request read pool. A busy database stays busy.
    async fn read<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        F: FnOnce(&rusqlite::Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.db
            .read(name, move |conn| op(conn).map_err(DbError::from))
            .await
            .map_err(store_error)
    }

    /// The writer lane, its closures failing with [`WriteError`].
    fn lane(&self) -> AuthLane<'_> {
        AuthLane(&self.db)
    }

    /// Now, as whole unix seconds.
    fn now_unix(&self) -> i64 {
        self.clock.now_unix()
    }

    /// Now, as unix milliseconds.
    fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }
}

/// The writer lane with the auth closure error pinned, so a closure that
/// only uses `?` needs no annotation.
#[derive(Clone, Copy)]
struct AuthLane<'a>(&'a Db);

impl AuthLane<'_> {
    /// [`Db::write`].
    async fn write<R, F>(self, lane: Lane, name: &'static str, op: F) -> Result<R, WriteError>
    where
        F: FnOnce(&rusqlite::Transaction) -> Result<R, WriteError> + Send + 'static,
        R: Send + 'static,
    {
        self.0.write(lane, name, op).await
    }
}

/// True for SQLite constraint violations (unique, foreign key, check): the
/// caller's domain conflict, never a 500 on its own.
fn is_constraint(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == rusqlite::ffi::ErrorCode::ConstraintViolation
    )
}

/// Log-safe store failure from a lane or pool error. Messages name the
/// operation, never SQL text or row contents.
fn internal(error: impl std::fmt::Display) -> StoreError {
    StoreError::Internal(error.to_string())
}

/// Store failure from a lane or pool error: busy stays busy, the rest is
/// [`internal`]. A conflict reaches here only where the caller does not
/// treat it as its own, so it is internal too.
fn store_error(error: impl Into<WriteError>) -> StoreError {
    match error.into() {
        WriteError::Db(DbError::Busy { .. }) => StoreError::Busy,
        error => internal(error),
    }
}

/// Federated failure from a lane or pool error: busy stays busy, the rest
/// is log-safe text, same rule as [`internal`].
fn store_unavailable(error: impl Into<WriteError>) -> FederatedError {
    match error.into() {
        WriteError::Db(DbError::Busy { .. }) => FederatedError::Busy,
        error => FederatedError::StoreUnavailable(error.to_string()),
    }
}

/// A local row's `(hash_scheme, password_hash)` as `(scheme, hash)`, or
/// `None` when the row holds no password.
fn stored_password(scheme: Option<String>, hash: Option<String>) -> Option<(String, String)> {
    scheme.zip(hash)
}

/// What an auth write fails with, inside the lane or inside a caller's
/// own transaction. The transaction rolls back either way.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// A constraint refused the write: the caller's domain conflict.
    #[error("conflicting state")]
    Conflict,
    /// Any other failure, the lane's own included.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for WriteError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Convert a rusqlite failure inside a write closure: constraint violations
/// become [`WriteError::Conflict`], everything else a database error.
fn op_error(error: rusqlite::Error) -> WriteError {
    if is_constraint(&error) {
        WriteError::Conflict
    } else {
        error.into()
    }
}

/// True when a write failed on a constraint.
fn is_write_conflict(error: &WriteError) -> bool {
    matches!(error, WriteError::Conflict)
}

#[cfg(test)]
mod tests;
