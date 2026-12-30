//! The sync rows in `acquire_playlist_syncs`, and the writes that queue or
//! cancel a playlist's pass in the same transaction.

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::{OptionalExtension, Transaction, params};

use super::models::{SyncFailure, SyncHold, SyncSource};
use super::{KIND, SyncJob, sql, sync_key};
use crate::imports::jobs as imports;
use crate::requests::ledger::ApprovalState;
use droppedneedle_auth::Principal;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::jobs::queue::{JobCtx, JobError, JobQueue, State};

/// One playlist's sync, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRow {
    /// Sync is on.
    pub enabled: bool,
    /// New songs are asked for as whole albums.
    pub whole_albums: bool,
    /// The source's version of the playlist at the last full read, when it
    /// keeps one.
    pub snapshot_id: Option<String>,
    /// When the songs were last read in full, unix ms.
    pub read_at: Option<i64>,
    /// When the last pass finished, unix ms.
    pub checked_at: Option<i64>,
    /// When the next pass is due, unix ms.
    pub next_check_at: i64,
    /// Passes failed in a row.
    pub failures: i64,
    /// Why the last pass failed.
    pub failure: Option<SyncFailure>,
    /// Why requests wait.
    pub hold: Option<SyncHold>,
    /// A plain user's grant.
    pub grant: Option<ApprovalState>,
}

impl From<sql::SyncColumns> for SyncRow {
    fn from(row: sql::SyncColumns) -> Self {
        Self {
            enabled: row.enabled,
            whole_albums: row.whole_albums,
            snapshot_id: row.snapshot_id,
            read_at: row.read_at,
            checked_at: row.checked_at,
            next_check_at: row.next_check_at,
            failures: row.failures,
            failure: row.failure,
            hold: row.hold,
            grant: row.grant_state,
        }
    }
}

/// Queue playlist `playlist_id`'s pass now, on the caller's transaction.
pub(super) fn enqueue(
    queue: &JobQueue,
    tx: &Transaction,
    playlist_id: &str,
) -> Result<(), JobError> {
    let job = SyncJob {
        playlist_id: playlist_id.to_owned(),
    };
    queue.enqueue(tx, KIND, &sync_key(playlist_id), &job)?;
    Ok(())
}

/// Queue playlist `playlist_id`'s pass now on `tx`, while its sync is on.
/// Answers whether it is on.
fn wake_tx(
    tx: &Transaction,
    queue: &JobQueue,
    playlist_id: &str,
    now: i64,
) -> Result<bool, JobError> {
    let on = tx
        .query_row(
            sql::SYNC_ROW.text(),
            params![playlist_id],
            sql::SyncColumns::read,
        )
        .optional()?
        .is_some_and(|row| row.enabled);
    if on {
        tx.execute(sql::SET_NEXT_CHECK.text(), params![playlist_id, now])?;
        enqueue(queue, tx, playlist_id)?;
    }
    Ok(on)
}

/// The sync rows and the queue their passes run on.
#[derive(Clone)]
pub struct SyncStore {
    db: Db,
    clock: Arc<dyn Clock>,
    queue: JobQueue,
}

impl std::fmt::Debug for SyncStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SyncStore").finish_non_exhaustive()
    }
}

impl SyncStore {
    /// The rows on `db`, stamped by `clock`, with passes queued on `queue`.
    pub fn new(db: Db, clock: Arc<dyn Clock>, queue: JobQueue) -> Self {
        Self { db, clock, queue }
    }

    /// Wall time, unix ms.
    pub fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    pub(super) fn db(&self) -> &Db {
        &self.db
    }

    pub(super) fn queue(&self) -> &JobQueue {
        &self.queue
    }

    /// Whether user `owner`'s import of Spotify playlist `spotify_id` is
    /// queued or running.
    pub(super) async fn import_waiting(
        &self,
        owner: &str,
        spotify_id: &str,
    ) -> Result<bool, DbError> {
        Ok(self
            .queue
            .latest(imports::KIND, &imports::import_job_key(owner, spotify_id))
            .await?
            .is_some_and(|job| matches!(job.state, State::Queued | State::Running)))
    }

    /// Playlist `playlist_id`'s sync, or none when it never had one.
    pub async fn get(&self, playlist_id: &str) -> Result<Option<SyncRow>, DbError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("spotify_sync.get", move |conn| {
                Ok(conn
                    .query_row(
                        sql::SYNC_ROW.text(),
                        params![playlist_id],
                        sql::SyncColumns::read,
                    )
                    .optional()?
                    .map(SyncRow::from))
            })
            .await
    }

    /// Turn sync on, or change whole albums while it is on, in one write.
    /// Turning it on from off, or whole albums on while it is on, queues a
    /// pass due at once. Turning it on from off with `ask_grant` asks an
    /// admin again unless the grant waits or stands.
    pub async fn turn_on(
        &self,
        playlist_id: &str,
        whole_albums: bool,
        ask_grant: bool,
    ) -> Result<(), JobError> {
        let (playlist_id, now, queue) = (playlist_id.to_owned(), self.now_ms(), self.queue.clone());
        self.db
            .write(Lane::Foreground, "spotify_sync.turn_on", move |tx| {
                let row = tx
                    .query_row(
                        sql::SYNC_ROW.text(),
                        params![playlist_id],
                        sql::SyncColumns::read,
                    )
                    .optional()?
                    .map(SyncRow::from);
                match &row {
                    None => {
                        tx.execute(
                            sql::INSERT_SYNC.text(),
                            params![playlist_id, whole_albums, now],
                        )?;
                    }
                    Some(row) if row.enabled => {
                        tx.execute(
                            sql::SET_WHOLE_ALBUMS.text(),
                            params![playlist_id, whole_albums],
                        )?;
                        // Open songs are asked for as albums from now on,
                        // so the next pass runs now.
                        if whole_albums && !row.whole_albums {
                            tx.execute(sql::SET_NEXT_CHECK.text(), params![playlist_id, now])?;
                            enqueue(&queue, tx, &playlist_id)?;
                        }
                        return Ok(());
                    }
                    Some(_) => {
                        tx.execute(sql::TURN_ON.text(), params![playlist_id, whole_albums, now])?;
                    }
                }
                let standing = row.as_ref().and_then(|row| row.grant).is_some_and(|grant| {
                    matches!(grant, ApprovalState::Pending | ApprovalState::Approved)
                });
                if ask_grant && !standing {
                    tx.execute(sql::ASK_GRANT.text(), params![playlist_id, now])?;
                }
                enqueue(&queue, tx, &playlist_id)
            })
            .await
    }

    /// Queue playlist `playlist_id`'s pass again at `due_at`, unix ms.
    pub(super) async fn queue_at(&self, playlist_id: &str, due_at: i64) -> Result<(), JobError> {
        let (playlist_id, queue) = (playlist_id.to_owned(), self.queue.clone());
        self.db
            .write(Lane::Background, "spotify_sync.queue_at", move |tx| {
                let job = SyncJob {
                    playlist_id: playlist_id.clone(),
                };
                queue.enqueue_at(tx, KIND, &sync_key(&playlist_id), &job, due_at)?;
                Ok(())
            })
            .await
    }

    /// Turn sync off and cancel a queued or running pass, in one write.
    /// The grant stays.
    pub async fn turn_off(&self, playlist_id: &str) -> Result<(), JobError> {
        let (playlist_id, queue) = (playlist_id.to_owned(), self.queue.clone());
        self.db
            .write(Lane::Foreground, "spotify_sync.turn_off", move |tx| {
                tx.execute(sql::TURN_OFF.text(), params![playlist_id])?;
                queue.cancel(tx, KIND, &sync_key(&playlist_id))?;
                Ok(())
            })
            .await
    }

    /// Queue playlist `playlist_id`'s pass now, while its sync is on.
    /// Answers whether it is on.
    pub async fn wake(&self, playlist_id: &str) -> Result<bool, JobError> {
        let (playlist_id, now, queue) = (playlist_id.to_owned(), self.now_ms(), self.queue.clone());
        self.db
            .write(Lane::Foreground, "spotify_sync.wake", move |tx| {
                wake_tx(tx, &queue, &playlist_id, now)
            })
            .await
    }

    /// Queue playlist `playlist_id`'s pass now on the caller's write
    /// transaction, while its sync is on. Answers whether it is on.
    pub(crate) fn wake_in_tx(
        &self,
        tx: &Transaction,
        playlist_id: &str,
        now: i64,
    ) -> Result<bool, JobError> {
        wake_tx(tx, &self.queue, playlist_id, now)
    }

    /// Queue a pass now for each of user `user_id`'s `source` syncs that
    /// failed for want of a working link: they just connected again.
    pub async fn wake_unlinked(
        &self,
        user_id: &str,
        source: SyncSource,
    ) -> Result<usize, JobError> {
        let (user_id, now, queue) = (user_id.to_owned(), self.now_ms(), self.queue.clone());
        let (lo, hi) = source.ref_range();
        self.db
            .write(Lane::Foreground, "spotify_sync.wake_unlinked", move |tx| {
                let woken: Vec<String> = tx
                    .prepare_cached(sql::WAKE_UNLINKED.text())?
                    .query_map(params![user_id, now, lo, hi], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                for playlist_id in &woken {
                    enqueue(&queue, tx, playlist_id)?;
                }
                Ok(woken.len())
            })
            .await
    }

    /// The synced playlists due by `now` for the enabled sources.
    pub async fn due(
        &self,
        now: i64,
        spotify: bool,
        listenbrainz: bool,
    ) -> Result<Vec<String>, DbError> {
        self.db
            .read("spotify_sync.due", move |conn| {
                Ok(conn
                    .prepare_cached(sql::DUE.text())?
                    .query_map(params![now, spotify, listenbrainz], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Queue a pass of each of `playlist_ids`, in one write. A key whose
    /// pass is already queued joins it.
    pub async fn enqueue_all(&self, playlist_ids: Vec<String>) -> Result<(), JobError> {
        let queue = self.queue.clone();
        self.db
            .write(Lane::Background, "spotify_sync.enqueue_due", move |tx| {
                for playlist_id in &playlist_ids {
                    enqueue(&queue, tx, playlist_id)?;
                }
                Ok(())
            })
            .await
    }

    /// The next pass of `playlist_id` is due at `at`.
    pub async fn set_next_check(&self, playlist_id: &str, at: i64) -> Result<(), DbError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .write(Lane::Background, "spotify_sync.next_check", move |tx| {
                tx.execute(sql::SET_NEXT_CHECK.text(), params![playlist_id, at])?;
                Ok(())
            })
            .await
    }

    /// The songs of `playlist_id` were read in full now, at source version
    /// `snapshot` (none for Liked Songs or ListenBrainz).
    pub async fn set_read(
        &self,
        playlist_id: &str,
        snapshot: Option<String>,
    ) -> Result<(), DbError> {
        let (playlist_id, now) = (playlist_id.to_owned(), self.now_ms());
        self.db
            .write(Lane::Background, "spotify_sync.read", move |tx| {
                tx.execute(sql::SET_READ.text(), params![playlist_id, snapshot, now])?;
                Ok(())
            })
            .await
    }

    /// The pass of `playlist_id` finished, its requests waiting for `hold`
    /// when set; the job completes in the same write.
    pub async fn finish(
        &self,
        job: &JobCtx,
        playlist_id: &str,
        hold: Option<SyncHold>,
    ) -> Result<(), JobError> {
        let (job, playlist_id, now) = (job.clone(), playlist_id.to_owned(), self.now_ms());
        self.db
            .write(Lane::Background, "spotify_sync.finish", move |tx| {
                tx.execute(sql::FINISH_PASS.text(), params![playlist_id, now, hold])?;
                job.complete(tx)
            })
            .await
    }

    /// The pass of `playlist_id` failed with `failure`; the next is due at
    /// `next_at`, and the job completes in the same write.
    pub async fn fail(
        &self,
        job: &JobCtx,
        playlist_id: &str,
        failure: SyncFailure,
        next_at: i64,
    ) -> Result<(), JobError> {
        let (job, playlist_id) = (job.clone(), playlist_id.to_owned());
        self.db
            .write(Lane::Background, "spotify_sync.fail", move |tx| {
                tx.execute(
                    sql::FAIL_PASS.text(),
                    params![playlist_id, failure, next_at],
                )?;
                job.complete(tx)
            })
            .await
    }

    /// The Spotify sources (`spotify:{id}`, `spotify:liked`) of user
    /// `user_id`'s synced playlists.
    pub async fn synced_sources(&self, user_id: &str) -> Result<HashSet<String>, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .read("spotify_sync.synced_sources", move |conn| {
                Ok(conn
                    .prepare_cached(sql::SYNCED_SOURCES.text())?
                    .query_map(params![user_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// User `user_id`'s account, read fresh so a promotion, a demotion or
    /// a library change counts at once; none when the account is gone.
    pub async fn owner(&self, user_id: &str) -> Result<Option<Principal>, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .read("spotify_sync.owner", move |conn| {
                Ok(droppedneedle_library::holdings::account(conn, &user_id)?)
            })
            .await
    }
}

/// How many sync asks wait for an admin, for the approvals badge.
pub(crate) async fn pending_grant_count(db: &Db) -> Result<u32, DbError> {
    db.read("spotify_sync.pending_grant_count", move |conn| {
        let count: i64 = conn.query_row(sql::PENDING_GRANT_COUNT.text(), [], |row| row.get(0))?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    })
    .await
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    fn explain(conn: &rusqlite::Connection, sql: &str, params: &[&dyn rusqlite::ToSql]) -> String {
        let plan_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = conn.prepare(&plan_sql).unwrap();
        stmt.query_map(params, |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n")
    }

    #[tokio::test]
    async fn due_and_wake_unlinked_stay_indexed_and_scoped() {
        let dir =
            std::env::temp_dir().join(format!("dn-spotify-sync-plan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sync-plan.db");
        droppedneedle_kernel::db::migrate::migrate_file(
            &path,
            &droppedneedle_kernel::schema::CHAIN,
        )
        .unwrap();
        let runtime = droppedneedle_kernel::db::factory::open_runtime(
            &droppedneedle_kernel::db::factory::DbConfig::new(
                &path,
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
        )
        .await
        .unwrap();
        runtime
            .db()
            .write(Lane::Foreground, "test.plan.seed_syncs", |tx| {
                tx.execute_batch(
                    "INSERT INTO auth_users (id, display_name, role, created_at) \
                     VALUES ('u1', 'Ada', 'user', 1); \
                     INSERT INTO catalog_playlists \
                     (id, user_id, name, source_ref, is_public, created_at, updated_at) \
                     VALUES ('pl-sp', 'u1', 'SP', 'spotify:sp1', 0, 1, 1), \
                            ('pl-lb', 'u1', 'LB', 'listenbrainz:lb1', 0, 1, 1), \
                            ('pl-jf', 'u1', 'JF', 'jellyfin:x', 0, 1, 1), \
                            ('pl-loc', 'u1', 'Local', NULL, 0, 1, 1); \
                     INSERT INTO acquire_playlist_syncs \
                     (playlist_id, enabled, whole_albums, enabled_at, next_check_at, failure) \
                     VALUES ('pl-sp', 1, 0, 1, 2, 'not_linked'), \
                            ('pl-lb', 1, 0, 1, 1, 'not_linked'), \
                            ('pl-jf', 1, 0, 1, 1, 'not_linked');",
                )?;
                // Add other users with future synced playlists so ANALYZE reflects
                // realistic per-user selectivity rather than a single-user table.
                for i in 0..30 {
                    let user = format!("u{}", i + 2);
                    let playlist = format!("pl-u-{i}");
                    tx.execute(
                        "INSERT INTO auth_users (id, display_name, role, created_at) \
                         VALUES (?1, ?1, 'user', 1)",
                        params![user],
                    )?;
                    tx.execute(
                        "INSERT INTO catalog_playlists \
                         (id, user_id, name, source_ref, is_public, created_at, updated_at) \
                         VALUES (?1, ?2, ?1, ?3, 0, 1, 1)",
                        params![playlist, user, format!("spotify:u-{i}")],
                    )?;
                    tx.execute(
                        "INSERT INTO acquire_playlist_syncs \
                         (playlist_id, enabled, whole_albums, enabled_at, next_check_at, failure) \
                         VALUES (?1, 1, 0, 1, 9999, 'not_linked')",
                        params![playlist],
                    )?;
                }
                Ok::<_, DbError>(())
            })
            .await
            .unwrap();
        for analyzed in [false, true] {
            if analyzed {
                runtime
                    .db()
                    .write(Lane::Foreground, "test.plan.analyze", |tx| {
                        tx.execute_batch("ANALYZE")?;
                        Ok::<_, DbError>(())
                    })
                    .await
                    .unwrap();
            }
            for (spotify, listenbrainz, expected) in [
                (true, true, vec!["pl-lb", "pl-sp"]),
                (true, false, vec!["pl-sp"]),
                (false, true, vec!["pl-lb"]),
            ] {
                let (plan, rows) = runtime
                    .db()
                    .read("test.plan.due", move |conn| {
                        let plan =
                            explain(conn, sql::DUE.text(), &[&10_i64, &spotify, &listenbrainz]);
                        let rows = conn
                            .prepare(sql::DUE.text())?
                            .query_map(params![10_i64, spotify, listenbrainz], |row| {
                                row.get::<_, String>(0)
                            })?
                            .collect::<Result<Vec<_>, _>>()?;
                        Ok::<_, DbError>((plan, rows))
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    rows, expected,
                    "DUE rows (analyzed={analyzed}, sp={spotify}, lb={listenbrainz})"
                );
                assert!(
                    plan.contains("idx_acquire_playlist_syncs_due")
                        && !plan.contains("SCAN s")
                        && !plan.contains("SCAN p")
                        && !plan.contains("TEMP B-TREE"),
                    "DUE (analyzed={analyzed}, sp={spotify}, lb={listenbrainz}) must stay index-driven:\n{plan}"
                );
            }
            for source in [SyncSource::Spotify, SyncSource::Listenbrainz] {
                let (lo, hi) = source.ref_range();
                let plan = runtime
                    .db()
                    .read("test.plan.wake_unlinked", move |conn| {
                        Ok::<_, DbError>(explain(
                            conn,
                            sql::WAKE_UNLINKED.text(),
                            &[&"u1", &500_i64, &lo, &hi],
                        ))
                    })
                    .await
                    .unwrap();
                assert!(
                    plan.contains("idx_catalog_playlists_user_source_ref")
                        && !plan.contains("SCAN p")
                        && !plan.contains("SCAN catalog_playlists")
                        && !plan.contains("SCAN acquire_playlist_syncs")
                        && !plan.contains("TEMP B-TREE"),
                    "WAKE_UNLINKED (analyzed={analyzed}, source={source:?}) must stay index-driven:\n{plan}"
                );
            }
        }
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
