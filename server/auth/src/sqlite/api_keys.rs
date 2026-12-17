//! Admin-managed scoped API keys over `auth_api_keys`.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::OptionalExtension as _;

use super::{AuthDb, WriteError, is_write_conflict, op_error, sql, store_error};
use crate::session::store::SessionStoreError;
use crate::session::tokens::secret_eq;
use crate::times::{ms_to_secs, secs_to_ms};
use crate::users::models::{ApiKeyScope, ApiKeySummary, LibraryMode};
use crate::users::roles::Role;
use crate::users::stores::StoreError;
use droppedneedle_kernel::db::{DbError, Lane};

/// Install-wide cap on active (unrevoked, unexpired) API keys.
pub const MAX_ACTIVE_API_KEYS: u64 = 50;

/// How stale `last_used_at` must be before a lookup rewrites it (5 minutes).
const LAST_USED_TOUCH_SECS: i64 = 5 * 60;

/// Fields needed to insert a new API key row.
#[derive(Debug, Clone)]
pub struct NewApiKey {
    /// Row id.
    pub id: String,
    /// Owning admin user id.
    pub user_id: String,
    /// User-given label.
    pub name: String,
    /// Display prefix (`dnk_` + 8 chars).
    pub key_prefix: String,
    /// Lowercase SHA-256 hex of the raw token.
    pub token_hash: String,
    /// Enforced scope.
    pub scope: ApiKeyScope,
    /// Issue time, unix seconds.
    pub created_at: i64,
    /// Optional expiry time, unix seconds.
    pub expires_at: Option<i64>,
}

/// Verified API key and its owning admin, returned by [`ApiKeys::lookup_valid`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidApiKey {
    /// Row id.
    pub id: String,
    /// Owning admin user id.
    pub user_id: String,
    /// Owning user's login username, if any.
    pub username: Option<String>,
    /// Owning user's display username, if any.
    pub username_display: Option<String>,
    /// Enforced scope.
    pub scope: ApiKeyScope,
    /// Owning user's library mode; an admin's adds never wait.
    pub library_mode: LibraryMode,
}

/// Admin-managed API keys over `auth_api_keys`.
///
/// Verification compares `token_hash` in constant time, checks revocation,
/// expiry, and that the owning account still holds the `admin` role in one
/// joined read. Last-use updates are throttled to once per 5 minutes in a
/// background write that the request never waits for.
#[derive(Clone)]
pub struct ApiKeys {
    db: AuthDb,
    touching: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for ApiKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiKeys")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

impl ApiKeys {
    /// Repository over one handle.
    pub fn new(db: &AuthDb) -> Self {
        Self {
            db: db.clone(),
            touching: Arc::default(),
        }
    }

    /// Insert a new key unless the install already holds `max_active` active
    /// (unrevoked, unexpired) keys. The count and insert share one transaction.
    /// Returns `Ok(false)` when the cap refused it.
    pub async fn insert_capped(
        &self,
        row: NewApiKey,
        now_unix: i64,
        max_active: u64,
    ) -> Result<bool, StoreError> {
        let cap = i64::try_from(max_active).unwrap_or(i64::MAX);
        let outcome = self
            .db
            .lane()
            .write(Lane::Foreground, "auth.api_keys.insert", move |tx| {
                let active: i64 = tx
                    .query_row(
                        sql::ACTIVE_API_KEY_COUNT.text(),
                        rusqlite::params![secs_to_ms(now_unix)],
                        |found| found.get(0),
                    )
                    .map_err(op_error)?;
                if active >= cap {
                    return Ok(false);
                }
                tx.execute(
                    sql::INSERT_API_KEY.text(),
                    rusqlite::params![
                        row.id,
                        row.user_id,
                        row.name,
                        row.key_prefix,
                        row.token_hash,
                        row.scope.as_str(),
                        secs_to_ms(row.created_at),
                        row.expires_at.map(secs_to_ms),
                    ],
                )
                .map_err(op_error)?;
                Ok(true)
            })
            .await;
        match outcome {
            Ok(inserted) => Ok(inserted),
            Err(error) if is_write_conflict(&error) => Err(StoreError::Conflict),
            Err(error) => Err(store_error(error)),
        }
    }

    /// Look up by storage hash, joining the owning user in one read.
    /// Returns `None` for unknown, revoked, expired, malformed-scope, or
    /// non-admin-owned keys. Starts a throttled background `last_used_at`
    /// refresh when stale.
    pub async fn lookup_valid(
        &self,
        token_hash: &str,
        now_unix: i64,
    ) -> Result<Option<ValidApiKey>, SessionStoreError> {
        let hash = token_hash.to_owned();
        let row = self
            .db
            .db
            .read("auth.api_keys.lookup", move |conn| {
                conn.prepare_cached(sql::API_KEY_BY_HASH.text())?
                    .query_row([hash], sql::ApiKeyLookupRow::read)
                    .optional()
                    .map_err(DbError::from)
            })
            .await
            .map_err(|error: DbError| lookup_error("auth.api_keys.lookup", error))?;
        let Some(row) = row else {
            return Ok(None);
        };
        if !secret_eq(&row.token_hash, token_hash) {
            return Ok(None);
        }
        if row.revoked {
            return Ok(None);
        }
        if row
            .expires_at
            .is_some_and(|exp| ms_to_secs(exp.0) <= now_unix)
        {
            return Ok(None);
        }
        let Some(scope) = ApiKeyScope::parse(&row.scope) else {
            return Ok(None);
        };
        if !Role::from_stored(&row.role).is_admin() {
            return Ok(None);
        }
        let needs_touch = row
            .last_used_at
            .is_none_or(|at| now_unix - ms_to_secs(at.0) >= LAST_USED_TOUCH_SECS);
        if needs_touch {
            self.touch_later(row.id.clone(), now_unix);
        }
        Ok(Some(ValidApiKey {
            id: row.id,
            user_id: row.user_id,
            username: row.username,
            username_display: row.username_display,
            scope,
            library_mode: row.library_mode,
        }))
    }

    /// Refresh one key's `last_used_at` in a background write that nothing
    /// waits for. A key with a refresh still in flight gets no second one.
    fn touch_later(&self, id: String, now_unix: i64) {
        if !lock(&self.touching).insert(id.clone()) {
            return;
        }
        let (db, touching) = (self.db.clone(), Arc::clone(&self.touching));
        tokio::spawn(async move {
            let (row, touched) = (id.clone(), secs_to_ms(now_unix));
            let outcome = db
                .lane()
                .write(Lane::Background, "auth.api_keys.touch", move |tx| {
                    tx.execute(sql::TOUCH_API_KEY.text(), rusqlite::params![touched, row])?;
                    Ok(())
                })
                .await;
            lock(&touching).remove(&id);
            if let Err(error) = outcome {
                tracing::warn!(%error, "api key last_used touch failed");
            }
        });
    }

    /// Every unrevoked key, newest first, with creator display name and live
    /// expiry flag.
    pub async fn list(&self) -> Result<Vec<ApiKeySummary>, StoreError> {
        let rows = self
            .db
            .read("auth.api_keys.list", |conn| {
                conn.prepare_cached(sql::LIST_API_KEYS.text())?
                    .query_map([], sql::ApiKeyListRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await?;
        let now = self.db.now_unix();
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let scope = ApiKeyScope::parse(&row.scope)?;
                let expires_at = row.expires_at.map(|at| ms_to_secs(at.0));
                let expired = expires_at.is_some_and(|exp| exp <= now);
                Some(ApiKeySummary {
                    id: row.id,
                    name: row.name,
                    key_prefix: row.key_prefix,
                    scope,
                    user_id: row.user_id,
                    created_by: row.created_by,
                    created_at: ms_to_secs(row.created_at.0),
                    expires_at,
                    last_used_at: row.last_used_at.map(|at| ms_to_secs(at.0)),
                    expired,
                })
            })
            .collect())
    }

    /// Soft-revoke one key. Returns `false` when unknown or already revoked.
    pub async fn revoke(&self, id: &str) -> Result<bool, StoreError> {
        let id = id.to_owned();
        let changed: usize = self
            .db
            .lane()
            .write(Lane::Foreground, "auth.api_keys.revoke", move |tx| {
                tx.execute(sql::REVOKE_API_KEY.text(), rusqlite::params![id])
                    .map_err(op_error)
            })
            .await
            .map_err(store_error)?;
        Ok(changed > 0)
    }
}

fn lock(touching: &Mutex<HashSet<String>>) -> MutexGuard<'_, HashSet<String>> {
    touching
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lookup_error(operation: &str, error: impl Into<WriteError>) -> SessionStoreError {
    let error = error.into();
    if matches!(error, WriteError::Db(DbError::Busy { .. })) {
        return SessionStoreError::Busy;
    }
    tracing::error!(operation, %error, "api key store lookup failed");
    SessionStoreError::Unavailable
}
