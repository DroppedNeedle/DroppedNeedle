//! Cost-control enforcement.
//!
//! Two layers on purpose, not one choke point:
//!
//! - Layer 1, request-count quota, at submit. The ask lands in history long
//!   before any download task exists, so the count gate runs where the ask is
//!   made: [`QuotaLedger::request_gate`] builds the limit and the request
//!   store counts the asker's window inside the same write that admits the
//!   ask. Rolling window; pending asks count.
//! - Layer 2, byte caps, at dispatch. The global library cap binds every
//!   role; the per-user storage quota binds plain users only. Usage is read
//!   from the library tables at check time.
//!
//! `admin` and `trusted` skip the per-user quotas; the global cap binds
//! everyone; `upgrade`/`retry`/`wanted` origins skip both (already admitted
//! or size-neutral). Caps block at/over and never evict. Zero means unlimited.
//! The policy is read fresh on every check, so saved settings bite at once.

use std::collections::HashMap;
use std::sync::RwLock;

use serde_json::json;

use super::error::RequestsError;
use super::ledger::{QuotaGate, QuotaRefusal};
use super::sql;
use super::sqlite::RequestStore;
use crate::db::{AcquireDb, to_u64};
use crate::dispatch::DispatchOrigin;
use droppedneedle_auth::Role;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::DownloadPolicy;
use rusqlite::OptionalExtension as _;

/// Global download-policy quota knobs.
#[derive(Debug, Clone)]
pub struct QuotaPolicy {
    /// Plain-user asks allowed per window (0 = unlimited).
    pub request_count: u32,
    /// Window length in days.
    pub request_days: u32,
    /// Plain-user library bytes in GiB (0 = unlimited).
    pub storage_gb_per_user: u64,
    /// Whole-library bytes in GiB (0 = unlimited).
    pub max_library_gb: u64,
}

impl QuotaPolicy {
    /// The limits the download-policy section sets.
    pub fn from_policy(policy: &DownloadPolicy) -> Self {
        use crate::settings::{clamp_u32, clamp_u64};
        Self {
            request_count: clamp_u32(policy.default_request_quota_count),
            request_days: clamp_u32(policy.default_request_quota_days).max(1),
            storage_gb_per_user: clamp_u64(policy.default_storage_quota_gb),
            max_library_gb: clamp_u64(policy.max_library_size_gb),
        }
    }
}

impl Default for QuotaPolicy {
    fn default() -> Self {
        Self {
            request_count: 0,
            request_days: 7,
            storage_gb_per_user: 0,
            max_library_gb: 0,
        }
    }
}

/// Per-user override; `None` fields inherit the policy.
#[derive(Debug, Clone, Default)]
pub struct QuotaOverride {
    /// Asks allowed per window.
    pub request_count: Option<u32>,
    /// Window length in days.
    pub request_days: Option<u32>,
    /// Library bytes in GiB.
    pub storage_gb: Option<u64>,
}

/// Effective limits after overrides.
#[derive(Debug, Clone)]
pub struct EffectiveQuota {
    /// Asks allowed per window (0 = unlimited).
    pub request_count: u32,
    /// Window length in days.
    pub request_days: u32,
    /// Library bytes in GiB (0 = unlimited).
    pub storage_gb: u64,
}

/// Quota decisions over the live policy, the admin overrides and the
/// durable request and library rows.
pub struct QuotaLedger {
    /// The download-policy section the limits come from.
    policy: Live<DownloadPolicy>,
    /// Per-user overrides. The admin face persists them in `user_quotas`
    /// and reloads them at boot.
    overrides: RwLock<HashMap<String, QuotaOverride>>,
    /// Request rows, for window counts.
    requests: RequestStore,
    /// Library rows, for storage usage.
    db: AcquireDb,
}

impl QuotaLedger {
    /// Ledger over the live download policy and the database.
    pub fn new(policy: Live<DownloadPolicy>, db: AcquireDb) -> Self {
        Self {
            policy,
            overrides: RwLock::new(HashMap::new()),
            requests: RequestStore::new(db.clone()),
            db,
        }
    }

    /// The limits as saved right now. A download policy that does not read
    /// is never "unlimited": every check fails until it is saved again.
    fn policy(&self) -> Result<QuotaPolicy, RequestsError> {
        self.policy
            .read()
            .map(|policy| QuotaPolicy::from_policy(&policy))
            .ok_or_else(|| RequestsError::internal(&"download settings cannot be read"))
    }

    /// Set one user's override in the ledger only, within the bounds.
    pub fn set_override(&self, user_id: &str, quota: QuotaOverride) -> Result<(), RequestsError> {
        check_override(&quota)?;
        self.overrides
            .write()
            .map_err(|cause| {
                RequestsError::internal(&format_args!("quota overrides write failed: {cause}"))
            })?
            .insert(user_id.to_owned(), quota);
        Ok(())
    }

    /// One user's saved override, or `None` when the user inherits fully.
    pub async fn saved_override(
        &self,
        user_id: &str,
    ) -> Result<Option<QuotaOverride>, RequestsError> {
        let user_id = user_id.to_owned();
        let row = self
            .db
            .db()
            .read("quota.override", move |conn| {
                conn.prepare_cached(sql::QUOTA_OVERRIDE.text())?
                    .query_row([user_id], sql::QuotaOverrideRow::read)
                    .optional()
                    .map_err(DbError::from)
            })
            .await
            .map_err(|error| quota_store_error("quota.override", error))?;
        Ok(row.map(stored_override))
    }

    /// Save one user's override and apply it at once; all `None` deletes
    /// the row back to pure inherit. Out-of-bounds values are refused
    /// before anything is written, and the row is written before the
    /// ledger moves, so a failed write leaves both as they were. An
    /// unknown user is `NotFound`.
    pub async fn save_override(
        &self,
        user_id: &str,
        quota: QuotaOverride,
    ) -> Result<(), RequestsError> {
        check_override(&quota)?;
        let (row_user, row) = (user_id.to_owned(), quota.clone());
        self.db
            .db()
            .write(Lane::Foreground, "quota.override.save", move |tx| {
                if row.request_count.is_none()
                    && row.request_days.is_none()
                    && row.storage_gb.is_none()
                {
                    tx.execute(sql::DELETE_QUOTA_OVERRIDE.text(), [&row_user])?;
                    return Ok(());
                }
                tx.execute(
                    sql::UPSERT_QUOTA_OVERRIDE.text(),
                    rusqlite::params![
                        row_user,
                        row.request_count.map(i64::from),
                        row.request_days.map(i64::from),
                        row.storage_gb.and_then(|value| i64::try_from(value).ok()),
                    ],
                )?;
                Ok(())
            })
            .await
            .map_err(|error| match error {
                OverrideWriteError::UnknownUser => RequestsError::NotFound,
                OverrideWriteError::Db(error) => quota_store_error("quota.override.save", error),
            })?;
        self.set_override(user_id, quota)
    }

    /// Load every saved override into the ledger. Boot calls this so
    /// saved overrides survive restarts. A row that no longer passes the
    /// bounds (edited behind the API's back) is skipped with a warning:
    /// one bad row must not stop the boot.
    pub async fn reload_overrides(&self) -> Result<usize, DbError> {
        let rows = self
            .db
            .db()
            .read("quota.overrides", |conn| {
                conn.prepare_cached(sql::QUOTA_OVERRIDES.text())?
                    .query_map([], sql::QuotaOverrideRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(DbError::from)
            })
            .await?;
        let mut loaded = 0;
        for row in rows {
            let user_id = row.user_id.clone();
            if self.set_override(&user_id, stored_override(row)).is_err() {
                tracing::warn!(user_id, "stored quota override fails bounds; skipping");
                continue;
            }
            loaded += 1;
        }
        Ok(loaded)
    }

    /// One user's effective limits: override where set, else policy default.
    pub fn effective_quota(&self, user_id: &str) -> Result<EffectiveQuota, RequestsError> {
        let policy = self.policy()?;
        let row = self
            .overrides
            .read()
            .map_err(|cause| {
                RequestsError::internal(&format_args!("quota overrides read failed: {cause}"))
            })?
            .get(user_id)
            .cloned()
            .unwrap_or_default();
        Ok(EffectiveQuota {
            request_count: row.request_count.unwrap_or(policy.request_count),
            request_days: row.request_days.unwrap_or(policy.request_days).max(1),
            storage_gb: row.storage_gb.unwrap_or(policy.storage_gb_per_user),
        })
    }

    /// Layer 1 limit for one ask, or `None` when nothing limits it
    /// (curators, or a zero count). The request store enforces it inside
    /// the write that admits the ask.
    pub fn request_gate(
        &self,
        user_id: &str,
        role: Role,
        new_requests: u32,
    ) -> Result<Option<QuotaGate>, RequestsError> {
        if role.is_curator() {
            return Ok(None);
        }
        let quota = self.effective_quota(user_id)?;
        if quota.request_count == 0 {
            return Ok(None);
        }
        Ok(Some(QuotaGate {
            limit: quota.request_count,
            window_days: quota.request_days,
            new_requests,
        }))
    }

    /// The error a refused gate answers with.
    pub fn refusal(refusal: &QuotaRefusal) -> RequestsError {
        RequestsError::QuotaExceeded {
            message: format!(
                "Request limit reached ({} per {} days - you've used {})",
                refusal.limit, refusal.window_days, refusal.used,
            ),
            details: json!({
                "used": refusal.used,
                "limit": refusal.limit,
                "window_days": refusal.window_days,
            }),
        }
    }

    /// Asks by one user inside the trailing window. Every history ask counts
    /// once, pending approvals included.
    pub async fn count_in_window(
        &self,
        user_id: &str,
        window_days: u32,
        now_epoch: u64,
    ) -> Result<u32, RequestsError> {
        let since = now_epoch.saturating_sub(u64::from(window_days.max(1)) * 86_400);
        self.requests.count_asks_since(user_id, since).await
    }

    /// Layer 2 (dispatch-time). Global cap first (all roles), then the
    /// per-user budget (role-gated, trusted/admin exempt). Upgrade, retry,
    /// and wanted origins skip both; caps block at/over.
    pub async fn check_storage_admission(
        &self,
        user_id: &str,
        role: Role,
        origin: DispatchOrigin,
    ) -> Result<(), RequestsError> {
        if matches!(
            origin,
            DispatchOrigin::Upgrade | DispatchOrigin::Retry | DispatchOrigin::Wanted
        ) {
            return Ok(());
        }
        let policy = self.policy()?;
        if policy.max_library_gb > 0 {
            let total = self.library_bytes().await?;
            if total >= policy.max_library_gb * gib() {
                return Err(RequestsError::StorageFull {
                    message: format!(
                        "Library storage limit reached ({})",
                        gb_label(total, policy.max_library_gb),
                    ),
                    details: json!({
                        "used_bytes": total,
                        "limit_gb": policy.max_library_gb,
                    }),
                });
            }
        }
        if role.is_curator() {
            return Ok(());
        }
        let quota = self.effective_quota(user_id)?;
        if quota.storage_gb == 0 {
            return Ok(());
        }
        let used = self.user_bytes(user_id).await?;
        if used >= quota.storage_gb * gib() {
            return Err(RequestsError::StorageFull {
                message: format!(
                    "Your storage budget is full ({})",
                    gb_label(used, quota.storage_gb),
                ),
                details: json!({
                    "used_bytes": used,
                    "limit_gb": quota.storage_gb,
                }),
            });
        }
        Ok(())
    }

    /// One account's role, or `None` when the account does not exist.
    pub async fn role_of(&self, user_id: &str) -> Result<Option<Role>, RequestsError> {
        Ok(self
            .requests
            .account_of(user_id)
            .await?
            .map(|account| account.role()))
    }

    /// Whole-library indexed bytes.
    async fn library_bytes(&self) -> Result<u64, RequestsError> {
        let total: i64 = self
            .db
            .db()
            .read("quota.library_bytes", |conn| {
                conn.query_row(sql::LIBRARY_BYTES.text(), [], |row| row.get(0))
                    .map_err(DbError::from)
            })
            .await
            .map_err(|error| {
                RequestsError::internal(&format_args!("library bytes read: {error}"))
            })?;
        Ok(to_u64(total))
    }

    /// Indexed bytes landed by one user's download tasks: the figure the
    /// storage quota holds the user to. Scanned files have no task and
    /// count only toward the global cap.
    pub async fn user_bytes(&self, user_id: &str) -> Result<u64, RequestsError> {
        let user_id = user_id.to_owned();
        let total: i64 = self
            .db
            .db()
            .read("quota.user_bytes", move |conn| {
                conn.query_row(sql::USER_BYTES.text(), [user_id], |row| row.get(0))
                    .map_err(DbError::from)
            })
            .await
            .map_err(|error| RequestsError::internal(&format_args!("user bytes read: {error}")))?;
        Ok(to_u64(total))
    }
}

/// The bounds on an override: count 0-1M, days 1-1M, storage 0-1M.
fn check_override(quota: &QuotaOverride) -> Result<(), RequestsError> {
    let bounds = [
        (
            "request_quota_count",
            quota.request_count.map(u64::from),
            0_u64,
        ),
        (
            "request_quota_days",
            quota.request_days.map(u64::from),
            1_u64,
        ),
        ("storage_quota_gb", quota.storage_gb, 0_u64),
    ];
    for (name, value, low) in bounds {
        if let Some(value) = value
            && (value < low || value > 1_000_000)
        {
            return Err(RequestsError::InvalidInput {
                message: format!("{name} must be between {low} and 1000000"),
            });
        }
    }
    Ok(())
}

/// A stored override row as the ledger holds it. A value that does not
/// fit is read as unset.
fn stored_override(row: sql::QuotaOverrideRow) -> QuotaOverride {
    QuotaOverride {
        request_count: row
            .request_quota_count
            .and_then(|value| u32::try_from(value).ok()),
        request_days: row
            .request_quota_days
            .and_then(|value| u32::try_from(value).ok()),
        storage_gb: row
            .storage_quota_gb
            .and_then(|value| u64::try_from(value).ok()),
    }
}

/// Why an override write failed.
#[derive(Debug, thiserror::Error)]
enum OverrideWriteError {
    /// No account to hang the override on: the foreign key refused it.
    #[error("no such user")]
    UnknownUser,
    /// Any other failure, the lane's own included.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for OverrideWriteError {
    fn from(error: rusqlite::Error) -> Self {
        match &error {
            rusqlite::Error::SqliteFailure(failure, _)
                if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY =>
            {
                Self::UnknownUser
            }
            _ => Self::Db(error.into()),
        }
    }
}

/// A busy database stays busy; anything else is a server fault.
fn quota_store_error(operation: &str, error: DbError) -> RequestsError {
    match error {
        DbError::Busy { .. } => RequestsError::Busy {
            operation: operation.to_owned(),
        },
        other => RequestsError::internal(&format_args!("{operation}: {other}")),
    }
}

/// Bytes in a GiB.
fn gib() -> u64 {
    1024 * 1024 * 1024
}

/// `used / cap GB` label, one decimal on the used side.
fn gb_label(bytes_used: u64, cap_gb: u64) -> String {
    format!("{:.1} / {cap_gb} GB", bytes_used as f64 / gib() as f64)
}

#[cfg(test)]
mod tests {
    use droppedneedle_kernel::db::{Db, DbError, Lane};

    use super::sql;

    #[test]
    fn library_bytes_matches_indexed_sum_across_codec_and_availability_transitions() {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new("quota-library-bytes")
            .expect("scratch dir");
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).expect("template copies");
        let db = Db::open_for_tests(&path).expect("db opens");

        let assert_parity = |step: &str| {
            let (via_stats, via_tracks): (i64, i64) = db
                .read_blocking("test.library_bytes_parity", |conn| {
                    let stats: i64 =
                        conn.query_row(sql::LIBRARY_BYTES.text(), [], |row| row.get(0))?;
                    let tracks: i64 = conn.query_row(
                        "SELECT COALESCE(SUM(file_size_bytes), 0) FROM local_tracks \
                         WHERE availability = 'indexed'",
                        [],
                        |row| row.get(0),
                    )?;
                    Ok::<_, DbError>((stats, tracks))
                })
                .expect("parity read");
            assert_eq!(via_stats, via_tracks, "LIBRARY_BYTES mismatch at: {step}");
        };

        // 1. Empty database -> 0.
        assert_parity("empty");

        // 2. Insert mixed codecs (FLAC, lossy m4a with NULL bit_depth, ALAC M4A with bit_depth=16).
        db.write_blocking(Lane::Foreground, "seed.tracks", |tx| {
            tx.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                   VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, grouping_source, created_at, updated_at)
                   VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'automatic', 1, 1);
                 INSERT INTO local_tracks
                   (id, local_album_id, root_id, file_path, relative_path, path_hash,
                    file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                    album_title, album_title_folded, file_format, bit_depth, ingest_source,
                    imported_at, membership_source, availability)
                   VALUES
                   ('t1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 30000000, 1, 'sr1', 'One', 'one',
                    'Album', 'album', 'FLAC', 16, 'scan', 1, 'automatic', 'indexed'),
                   ('t2', 'al1', 'r1', 'b.m4a', 'b.m4a', 'h2', 8000000, 1, 'sr1', 'Two', 'two',
                    'Album', 'album', 'm4a', NULL, 'scan', 1, 'automatic', 'indexed'),
                   ('t3', 'al1', 'r1', 'c.m4a', 'c.m4a', 'h3', 25000000, 1, 'sr1', 'Three', 'three',
                    'Album', 'album', 'M4A', 16, 'scan', 1, 'automatic', 'indexed');",
            )?;
            Ok::<_, DbError>(())
        })
        .expect("seed");
        assert_parity("mixed codecs");

        // 3. Single-track size shrink, case-only format update, and ALAC <-> lossy m4a transition.
        db.write_blocking(Lane::Foreground, "mutate.codecs", |tx| {
            tx.execute_batch(
                "UPDATE local_tracks SET file_size_bytes = 12000000 WHERE id = 't1';
                 UPDATE local_tracks SET file_format = 'flac' WHERE id = 't1';
                 UPDATE local_tracks SET bit_depth = NULL WHERE id = 't3';
                 UPDATE local_tracks SET bit_depth = 24 WHERE id = 't2';",
            )?;
            Ok::<_, DbError>(())
        })
        .expect("mutate codecs");
        assert_parity("size shrink + codec/case transitions");

        // 4. Availability transitions: indexed -> missing, indexed -> excluded, excluded -> indexed.
        db.write_blocking(Lane::Foreground, "mutate.avail", |tx| {
            tx.execute_batch(
                "UPDATE local_tracks SET availability = 'missing' WHERE id = 't1';
                 UPDATE local_tracks SET availability = 'excluded' WHERE id = 't2';",
            )?;
            Ok::<_, DbError>(())
        })
        .expect("missing/excluded");
        assert_parity("missing and excluded");

        db.write_blocking(Lane::Foreground, "restore.avail", |tx| {
            tx.execute_batch("UPDATE local_tracks SET availability = 'indexed' WHERE id = 't2';")?;
            Ok::<_, DbError>(())
        })
        .expect("restore");
        assert_parity("excluded -> indexed");

        // 5. Delete one track and mark remaining missing -> zero state.
        db.write_blocking(Lane::Foreground, "delete.and.zero", |tx| {
            tx.execute_batch(
                "DELETE FROM local_tracks WHERE id = 't2';
                 UPDATE local_tracks SET availability = 'missing' WHERE id = 't3';",
            )?;
            Ok::<_, DbError>(())
        })
        .expect("delete and zero");
        assert_parity("all missing zero state");
    }
}
