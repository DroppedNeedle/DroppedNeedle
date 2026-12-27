//! Daily operational retention sweeps for closed library history tables and
//! expired unreferenced metadata snapshots.
//!
//! Pre-reads candidate primary keys on `read_long` so idle sweeps never enter
//! the writer lane, then deletes eligible rows by primary key in bounded
//! [`Lane::Background`] chunks (500 rows for operational history, 100 rows for
//! metadata snapshots) while re-verifying every eligibility and TOCTOU guard.
//!
//! `library_catalog_actions` is deliberately NOT pruned here: it is the durable
//! decision and undo ledger read by edition choices, album/artist merge and
//! fold undo, management hand-backs, and recycle-bin put-back.

use std::collections::{BTreeSet, HashMap, HashSet};

use droppedneedle_kernel::db::{CancelFlag, Db, DbError, Lane};
use rusqlite::params;

use crate::identify::models::ReviewState;
use crate::identity::reads::RELEASE_KIND;
use crate::sql;

/// Age after which closed, non-undoable library operational rows are pruned.
pub const RETENTION_DAYS: i64 = 180;
/// Milliseconds in one day.
const DAY_MS: i64 = 86_400_000;
/// Maximum rows deleted per background transaction for closed history tables.
const CHUNK_LIMIT: usize = 500;
/// Maximum expired metadata snapshots deleted per background transaction.
/// Each snapshot carries a large JSON payload (~40 KB of overflow pages), so
/// chunks stay smaller to remain well inside the background write budget even
/// on cold spinning disks.
const METADATA_SNAPSHOT_CHUNK_LIMIT: usize = 100;
/// Provider under which identification stores release documents.
const RELEASE_PROVIDER: &str = "musicbrainz";

/// Counts removed by one operational retention pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// Settled publish journal rows removed.
    pub publish_journal: u64,
    /// Unreferenced publish operation rows removed.
    pub publish_operations: u64,
    /// Terminal operation job rows removed (cascading their work/snapshots/plan items).
    pub operation_jobs: u64,
    /// Unreferenced identification attempt rows removed.
    pub identification_attempts: u64,
    /// Expired, unreferenced metadata snapshot rows removed.
    pub expired_metadata_snapshots: u64,
}

impl RetentionReport {
    /// Total rows removed across all tables in this pass.
    pub fn total(&self) -> u64 {
        self.publish_journal
            + self.publish_operations
            + self.operation_jobs
            + self.identification_attempts
            + self.expired_metadata_snapshots
    }
}

/// Delete closed, non-undoable operational rows older than [`RETENTION_DAYS`]
/// before `now_ms` (unix ms) and expired, unreferenced metadata snapshots
/// before `now_ms`, in bounded [`Lane::Background`] chunks. Takes zero writer
/// locks when nothing qualifies. Blocking.
pub fn prune_operational_history(db: &Db, now_ms: i64) -> Result<RetentionReport, DbError> {
    prune_operational_history_until(db, now_ms, &|| true).map(|(report, _)| report)
}

/// Same as [`prune_operational_history`], checking `go_on` before each chunk
/// so a supervisor loop can heartbeat and stop cleanly on shutdown.
///
/// Returns `(report, completed)`. `completed` is `true` only when every table
/// drained without `go_on` returning `false`.
pub fn prune_operational_history_until(
    db: &Db,
    now_ms: i64,
    go_on: &dyn Fn() -> bool,
) -> Result<(RetentionReport, bool), DbError> {
    let cutoff_ms = now_ms.saturating_sub(RETENTION_DAYS * DAY_MS);
    let mut report = RetentionReport::default();

    let (count, completed) = prune_by_ids(
        db,
        "library.retention.publish_journal.candidates",
        "library.retention.publish_journal",
        CHUNK_LIMIT,
        go_on,
        |conn| {
            conn.prepare_cached(sql::PUBLISH_JOURNAL_CANDIDATES.text())?
                .query_map(params![cutoff_ms, now_ms], |row| row.get::<_, String>(0))?
                .collect()
        },
        |tx, ids_json| {
            tx.prepare_cached(sql::DELETE_PUBLISH_JOURNAL_BY_IDS.text())?
                .execute(params![ids_json, cutoff_ms, now_ms])
        },
    )?;
    report.publish_journal = count;
    if !completed {
        return Ok((report, false));
    }

    let (count, completed) = prune_by_ids(
        db,
        "library.retention.publish_operations.candidates",
        "library.retention.publish_operations",
        CHUNK_LIMIT,
        go_on,
        |conn| {
            conn.prepare_cached(sql::PUBLISH_OPERATIONS_CANDIDATES.text())?
                .query_map(params![cutoff_ms], |row| row.get::<_, String>(0))?
                .collect()
        },
        |tx, ids_json| {
            tx.prepare_cached(sql::DELETE_PUBLISH_OPERATIONS_BY_IDS.text())?
                .execute(params![ids_json, cutoff_ms])
        },
    )?;
    report.publish_operations = count;
    if !completed {
        return Ok((report, false));
    }

    let (count, completed) = prune_by_ids(
        db,
        "library.retention.operation_jobs.candidates",
        "library.retention.operation_jobs",
        CHUNK_LIMIT,
        go_on,
        |conn| {
            conn.prepare_cached(sql::OPERATION_JOBS_CANDIDATES.text())?
                .query_map(params![cutoff_ms, now_ms], |row| row.get::<_, String>(0))?
                .collect()
        },
        |tx, ids_json| {
            tx.prepare_cached(sql::DELETE_OPERATION_JOBS_BY_IDS.text())?
                .execute(params![ids_json, cutoff_ms, now_ms])
        },
    )?;
    report.operation_jobs = count;
    if !completed {
        return Ok((report, false));
    }

    let (count, completed) = prune_by_ids(
        db,
        "library.retention.identification_attempts.candidates",
        "library.retention.identification_attempts",
        CHUNK_LIMIT,
        go_on,
        |conn| {
            conn.prepare_cached(sql::IDENTIFICATION_ATTEMPTS_CANDIDATES.text())?
                .query_map(params![cutoff_ms], |row| row.get::<_, String>(0))?
                .collect()
        },
        |tx, ids_json| {
            tx.prepare_cached(sql::DELETE_IDENTIFICATION_ATTEMPTS_BY_IDS.text())?
                .execute(params![ids_json, cutoff_ms])
        },
    )?;
    report.identification_attempts = count;
    if !completed {
        return Ok((report, false));
    }

    let (count, completed) = prune_expired_metadata_snapshots(db, now_ms, go_on)?;
    report.expired_metadata_snapshots = count;
    Ok((report, completed))
}

fn prune_by_ids<R, W>(
    db: &Db,
    read_op: &'static str,
    write_op: &'static str,
    limit: usize,
    go_on: &dyn Fn() -> bool,
    mut read_candidates: R,
    mut delete_by_ids: W,
) -> Result<(u64, bool), DbError>
where
    R: FnMut(&rusqlite::Connection) -> rusqlite::Result<Vec<String>>,
    W: FnMut(&rusqlite::Transaction<'_>, &str) -> rusqlite::Result<usize>,
{
    let mut total = 0u64;
    loop {
        if !go_on() {
            return Ok((total, false));
        }
        let ids = db.read_long(read_op, &CancelFlag::never(), |conn| {
            Ok::<_, DbError>(read_candidates(conn)?)
        })?;
        if ids.is_empty() {
            return Ok((total, true));
        }
        let fetched = ids.len();
        let ids_json = serde_json::to_string(&ids).map_err(|error| {
            DbError::from(rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
        })?;
        let deleted = db.write_blocking(Lane::Background, write_op, |tx| {
            Ok::<_, DbError>(delete_by_ids(tx, &ids_json)?)
        })?;
        total += deleted as u64;
        if fetched < limit || deleted == 0 {
            return Ok((total, true));
        }
    }
}

/// Phase 1: compute kept snapshot `payload_sha256`s ONCE per sweep on
/// `read_long` together with `snap_max_rowid` and sibling entity aliases.
/// Phase 2: delete candidates in 100-rowid `Lane::Background` chunks while
/// re-verifying sibling references and checking `rowid > snap_max_rowid`
/// for concurrently inserted snapshots sharing the same `payload_sha256`.
fn prune_expired_metadata_snapshots(
    db: &Db,
    now_ms: i64,
    go_on: &dyn Fn() -> bool,
) -> Result<(u64, bool), DbError> {
    if !go_on() {
        return Ok((0, false));
    }
    let (snap_max_rowid, candidates, siblings_by_hash) = db.read_long(
        "library.retention.expired_metadata_snapshots.candidates",
        &CancelFlag::never(),
        // Single WAL snapshot so `snap_max_rowid`, candidate rowids, and
        // sibling `(payload_sha256, entity_id)` pairs agree.
        |conn| {
            let max_rowid: i64 = conn
                .prepare_cached(sql::METADATA_SNAPSHOT_MAX_ROWID.text())?
                .query_row([], |row| row.get(0))?;
            let candidates: Vec<sql::ExpiredSnapshotCandidate> = conn
                .prepare_cached(sql::EXPIRED_METADATA_SNAPSHOT_CANDIDATES.text())?
                .query_map(
                    params![RELEASE_PROVIDER, RELEASE_KIND, now_ms, ReviewState::Pending],
                    sql::ExpiredSnapshotCandidate::read,
                )?
                .collect::<rusqlite::Result<_>>()?;
            if candidates.is_empty() {
                return Ok::<_, DbError>((max_rowid, candidates, HashMap::new()));
            }
            let candidate_hashes: HashSet<&str> = candidates
                .iter()
                .map(|c| c.payload_sha256.as_str())
                .collect();
            let mut siblings: HashMap<String, BTreeSet<String>> = HashMap::new();
            let mut sib_stmt =
                conn.prepare_cached(sql::METADATA_SNAPSHOT_SIBLING_ENTITIES.text())?;
            for row in sib_stmt.query_map(
                params![RELEASE_PROVIDER, RELEASE_KIND, max_rowid],
                sql::SnapshotSiblingEntity::read,
            )? {
                let row = row?;
                if candidate_hashes.contains(row.payload_sha256.as_str()) {
                    siblings
                        .entry(row.payload_sha256)
                        .or_default()
                        .insert(row.entity_id.to_ascii_lowercase());
                }
            }
            Ok((max_rowid, candidates, siblings))
        },
    )?;

    if candidates.is_empty() {
        return Ok((0, true));
    }

    let mut total = 0u64;
    for chunk in candidates.chunks(METADATA_SNAPSHOT_CHUNK_LIMIT) {
        if !go_on() {
            return Ok((total, false));
        }
        let rowids: Vec<i64> = chunk.iter().map(|c| c.rowid).collect();
        let rowids_json = serde_json::to_string(&rowids).map_err(|error| {
            DbError::from(rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
        })?;
        let chunk_hashes: BTreeSet<&str> =
            chunk.iter().map(|c| c.payload_sha256.as_str()).collect();
        let sib_pairs: Vec<(&str, &str)> = chunk_hashes
            .into_iter()
            .flat_map(|hash| {
                siblings_by_hash
                    .get(hash)
                    .into_iter()
                    .flatten()
                    .map(move |entity_id| (hash, entity_id.as_str()))
            })
            .collect();
        let sib_json = serde_json::to_string(&sib_pairs).map_err(|error| {
            DbError::from(rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
        })?;
        let deleted = db.write_blocking(
            Lane::Background,
            "library.retention.expired_metadata_snapshots",
            |tx| {
                Ok::<_, DbError>(
                    tx.prepare_cached(sql::DELETE_EXPIRED_METADATA_SNAPSHOTS_BY_ROWIDS.text())?
                        .execute(params![
                            rowids_json,
                            RELEASE_PROVIDER,
                            RELEASE_KIND,
                            now_ms,
                            ReviewState::Pending,
                            sib_json,
                            snap_max_rowid,
                        ])?,
                )
            },
        )?;
        total += deleted as u64;
    }
    Ok((total, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db(label: &str) -> (droppedneedle_kernel::test_support::ScratchDir, Db) {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new(label).unwrap();
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
        let db = Db::open_for_tests(&path).unwrap();
        (dir, db)
    }

    fn hex64(seed: u8) -> String {
        format!("{seed:02x}").repeat(32)
    }

    #[test]
    fn idle_retention_sweep_takes_zero_writer_commits() {
        let (_dir, db) = test_db("retention-idle-zero-writes");
        let now_ms = 2_000_000_000_000i64;
        let commits_before = *db.commits().borrow();
        let report = prune_operational_history(&db, now_ms).unwrap();
        assert_eq!(report.total(), 0);
        assert_eq!(
            *db.commits().borrow(),
            commits_before,
            "idle retention must never enter the writer lane"
        );
    }

    #[test]
    fn expired_metadata_snapshot_delete_blocks_concurrent_sibling_and_new_row_toctou() {
        let (_dir, db) = test_db("retention-snapshot-toctou");
        let now_ms = 2_000_000_000_000i64;
        let expired_ms = now_ms - 60_000;
        let input_hash = hex64(1);
        let h_sib = hex64(10);
        let h_new = hex64(11);
        let h_drop = hex64(12);

        db.write_blocking(Lane::Foreground, "test.seed_toctou", |tx| {
            tx.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                   VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, grouping_source, created_at, updated_at)
                   VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'automatic', 1, 1);",
            )?;
            let mut ins = tx.prepare(
                "INSERT INTO library_management_metadata_snapshots
                 (id, provider, entity_kind, entity_id, input_hash, canonical_payload_json,
                  payload_sha256, fetched_at, expires_at)
                 VALUES (?1, 'musicbrainz', 'release', ?2, ?3, '{}', ?4, ?5, ?6)",
            )?;
            // S + merged-ID sibling S_sib sharing h_sib (both expired, initially unreferenced).
            ins.execute(params!["snap-s", "rel-s", input_hash, h_sib, expired_ms - 10, expired_ms])?;
            ins.execute(params!["snap-s-sib", "rel-s-sib", input_hash, h_sib, expired_ms - 10, expired_ms])?;
            // S2 expired, sharing h_new with a row that will arrive concurrently after read_long.
            ins.execute(params!["snap-s2", "rel-s2", input_hash, h_new, expired_ms - 10, expired_ms])?;
            // S3 genuinely unreferenced expired snapshot (must be pruned).
            ins.execute(params!["snap-s3", "rel-s3", input_hash, h_drop, expired_ms - 10, expired_ms])?;
            Ok::<_, DbError>(())
        })
        .unwrap();

        // Phase 1 snapshot read on read_long.
        let (snap_max_rowid, candidates, siblings) = db
            .read_long("test.toctou_read", &CancelFlag::never(), |conn| {
                let max_rowid: i64 = conn
                    .prepare_cached(sql::METADATA_SNAPSHOT_MAX_ROWID.text())?
                    .query_row([], |r| r.get(0))?;
                let cands: Vec<sql::ExpiredSnapshotCandidate> = conn
                    .prepare_cached(sql::EXPIRED_METADATA_SNAPSHOT_CANDIDATES.text())?
                    .query_map(
                        params![RELEASE_PROVIDER, RELEASE_KIND, now_ms, ReviewState::Pending],
                        sql::ExpiredSnapshotCandidate::read,
                    )?
                    .collect::<rusqlite::Result<_>>()?;
                let hashes: HashSet<&str> =
                    cands.iter().map(|c| c.payload_sha256.as_str()).collect();
                let mut sibs: Vec<(String, String)> = Vec::new();
                for row in conn
                    .prepare_cached(sql::METADATA_SNAPSHOT_SIBLING_ENTITIES.text())?
                    .query_map(
                        params![RELEASE_PROVIDER, RELEASE_KIND, max_rowid],
                        sql::SnapshotSiblingEntity::read,
                    )?
                {
                    let r = row?;
                    if hashes.contains(r.payload_sha256.as_str()) {
                        sibs.push((r.payload_sha256, r.entity_id.to_ascii_lowercase()));
                    }
                }
                Ok::<_, DbError>((max_rowid, cands, sibs))
            })
            .unwrap();
        assert_eq!(candidates.len(), 4);

        // Concurrent mutations BEFORE Phase 2 write runs:
        // (a) album identity links to merged sibling `REL-S-SIB` (case-insensitive)
        // (b) brand-new snapshot row (`rowid > snap_max_rowid`) shares `h_new`
        db.write_blocking(Lane::Foreground, "test.toctou_race", |tx| {
            tx.execute(
                "INSERT INTO local_album_external_identities
                 (local_album_id, provider, release_group_mbid, release_mbid,
                  decision_source, selected_at)
                 VALUES ('al1', 'musicbrainz', 'rg-1', 'REL-S-SIB', 'automatic', ?1)",
                params![now_ms],
            )?;
            tx.execute(
                "INSERT INTO library_management_metadata_snapshots
                 (id, provider, entity_kind, entity_id, input_hash, canonical_payload_json,
                  payload_sha256, fetched_at, expires_at)
                 VALUES ('snap-s2-new', 'musicbrainz', 'release', 'rel-s2-new', ?1, '{}', ?2, ?3, ?4)",
                params![input_hash, h_new, now_ms, now_ms + 86_400_000],
            )?;
            Ok::<_, DbError>(())
        })
        .unwrap();

        let rowids: Vec<i64> = candidates.iter().map(|c| c.rowid).collect();
        let rowids_json = serde_json::to_string(&rowids).unwrap();
        let sib_json = serde_json::to_string(&siblings).unwrap();
        let deleted = db
            .write_blocking(Lane::Background, "test.toctou_delete", |tx| {
                Ok::<_, DbError>(
                    tx.prepare_cached(sql::DELETE_EXPIRED_METADATA_SNAPSHOTS_BY_ROWIDS.text())?
                        .execute(params![
                            rowids_json,
                            RELEASE_PROVIDER,
                            RELEASE_KIND,
                            now_ms,
                            ReviewState::Pending,
                            sib_json,
                            snap_max_rowid,
                        ])?,
                )
            })
            .unwrap();
        assert_eq!(deleted, 1, "only snap-s3 may be deleted");

        let remaining: Vec<String> = db
            .read_blocking("test.toctou_remaining", |conn| {
                let mut stmt = conn
                    .prepare("SELECT id FROM library_management_metadata_snapshots ORDER BY id")?;
                let rows = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok::<_, DbError>(rows)
            })
            .unwrap();
        assert_eq!(
            remaining,
            vec!["snap-s", "snap-s-sib", "snap-s2", "snap-s2-new"]
        );
    }
}
