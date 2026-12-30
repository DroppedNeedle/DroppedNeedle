//! A removed album's clean-up, run as the job its removal queued.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::library_removal::{AcquireAlbumCleanup, SPEC};
use droppedneedle_acquire::wiring::AcquireStores;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::jobs::queue::{Handlers, JobQueue, State, start_runners};
use droppedneedle_kernel::platform::Platform;
use droppedneedle_library::removal::{ALBUM_REMOVED, AlbumRemovedJob};

use crate::common::TestPlatform;
use crate::common::bundles::quiet_ticks;

/// The rows the album's clean-up may touch, as one line each.
fn rows(db: &Path) -> Vec<String> {
    let conn = droppedneedle_kernel::db::open_connection(db).expect("db opens");
    let mut lines = Vec::new();
    for sql in [
        "SELECT id || ' ' || status FROM download_tasks ORDER BY id",
        "SELECT path || ' ' || state FROM acquire_held_files ORDER BY path",
        "SELECT identity FROM download_quarantine ORDER BY identity",
        "SELECT state FROM wanted_watches",
    ] {
        let mut statement = conn.prepare(sql).expect("query");
        let found = statement
            .query_map([], |row| row.get::<_, String>(0))
            .expect("rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows read");
        lines.extend(found);
    }
    lines
}

/// Every watch's state, by album.
fn watch_states(conn: &rusqlite::Connection) -> Vec<(String, String)> {
    let mut statement = conn
        .prepare("SELECT release_group_mbid_lower, state FROM wanted_watches ORDER BY 1")
        .expect("query");
    statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .expect("rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows read")
}

/// A platform on `db` with the clean-up's runner started.
async fn start(db: &AcquireDb) -> (Platform, JobQueue) {
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let platform = TestPlatform::on(db.db(), &dir).build().await;
    let queue = JobQueue::new(platform.db.clone(), platform.clock.clone());
    start_runners(
        &queue,
        &platform.supervisor,
        Handlers::default().with(
            SPEC,
            Arc::new(AcquireAlbumCleanup::new(&AcquireStores::open(
                &platform,
                quiet_ticks(),
                Arc::new(droppedneedle_acquire::notifications_port::NoopNotificationSink),
            ))),
        ),
    )
    .expect("runner starts");
    (platform, queue)
}

/// Queue the clean-up under `key`; answers the queued row.
async fn enqueue(
    db: &droppedneedle_kernel::db::Db,
    queue: &JobQueue,
    key: &str,
    job: &AlbumRemovedJob,
) -> i64 {
    let (queue_in, key_in, job_in) = (queue.clone(), key.to_owned(), job.clone());
    db.write(Lane::Foreground, "test.enqueue", move |tx| {
        queue_in.enqueue(tx, ALBUM_REMOVED, &key_in, &job_in)
    })
    .await
    .expect("job queued")
    .id
}

/// Wait for row `id` of `key` to finish.
async fn wait_done(queue: &JobQueue, key: &str, id: i64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let latest = queue
            .latest(ALBUM_REMOVED, key)
            .await
            .expect("job reads")
            .expect("job row");
        if latest.id == id && latest.state == State::Done {
            return;
        }
        assert!(Instant::now() < deadline, "the clean-up never finished");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Queue the clean-up under `key` and wait for that run to finish.
async fn run_job(
    db: &droppedneedle_kernel::db::Db,
    queue: &JobQueue,
    key: &str,
    job: &AlbumRemovedJob,
) {
    let id = enqueue(db, queue, key, job).await;
    wait_done(queue, key, id).await;
}

/// A removal time with a fraction, in a second already past.
fn removal_time() -> f64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_secs_f64();
    now.floor() - 0.5
}

/// A clean-up job acts only on what the album had when it was removed: a
/// request made since keeps its task, held file and watch, even in the
/// same held entry. Run again with
/// the same payload, as a restored backup re-runs a finished job, it
/// changes nothing.
#[tokio::test]
async fn album_cleanup_leaves_what_came_after_the_removal() {
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("fan", "Fan", "user").await.expect("user");
    let (platform, queue) = start(&db).await;

    let removed_at = removal_time();
    let (before, after) = (removed_at - 60.0, removed_at + 60.0);
    let after_ms = millis(after);
    let held_dir = platform.config.cache_dir.join("held");
    std::fs::create_dir_all(&held_dir).expect("held folder");
    let old_held = held_dir.join("held-old.flac");
    let new_held = held_dir.join("held-new.flac");
    std::fs::write(&old_held, b"old").expect("old held file");
    std::fs::write(&new_held, b"new").expect("new held file");
    let conn = droppedneedle_kernel::db::open_connection(db.path()).expect("db opens");
    conn.execute_batch(&format!(
        "INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, album_title, \
         status, created_at, updated_at) VALUES \
         ('task-old', 'fan', 'rg-1', 'Band', 'LP', 'failed', {before_ms}, {before_ms}), \
         ('task-new', 'fan', 'rg-1', 'Band', 'LP', 'failed', {after_ms}, {after_ms}); \
         INSERT INTO acquire_held_entries (id, user_id, origin, group_key, release_group_mbid, \
         state, created_at, expires_at) \
         VALUES (1, 'fan', 'download', 'album:rg-1', 'rg-1', 'held', {before_ms}, {after_ms}); \
         INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, reason, \
         state, created_at) \
         VALUES (1, 'held', 'held-old.flac', '01.flac', 'soulseek', 'weak_match', 'held', \
         {before_ms}), \
         (1, 'held', 'held-new.flac', '01.flac', 'soulseek', 'weak_match', 'held', {after_ms}); \
         INSERT INTO download_quarantine (identity, release_group_mbid, reason, quarantined_at) \
         VALUES ('peer-old', 'rg-1', 'corrupt', {before_ms}), \
         ('peer-new', 'rg-1', 'corrupt', {after_ms}); \
         INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, user_id, \
         artist_name, album_title, kind, state, created_at, next_check_at) \
         VALUES ('rg-1', 'rg-1', 'fan', 'Band', 'LP', 'missing', 'watching', {after_ms}, \
         {after_ms});",
        before_ms = millis(before),
    ))
    .expect("rows seeded");

    let job = AlbumRemovedJob {
        release_group_mbid: "rg-1".to_owned(),
        local_album_id: None,
        stop_wanted: true,
        removed_at,
    };

    run_job(&platform.db, &queue, "removal-1", &job).await;
    let kept = vec![
        "task-new failed".to_owned(),
        "task-old cancelled".to_owned(),
        "held-new.flac held".to_owned(),
        "held-old.flac discarded".to_owned(),
        "peer-new".to_owned(),
        "watching".to_owned(),
    ];
    assert_eq!(rows(db.path()), kept, "only the album's old rows went");
    assert!(!old_held.exists(), "the old held file went");
    assert!(new_held.exists(), "the new request's held file stays");

    run_job(&platform.db, &queue, "removal-1", &job).await;
    assert_eq!(rows(db.path()), kept, "a second run changes nothing");
    assert!(new_held.exists(), "the new request's held file still stays");
}

/// The clean-up claims the entries before it deletes their copies, as a
/// person's action does: an entry a person is acting on keeps its rows and
/// copy, nobody can take up an entry while its copies go, and a file held
/// into a claimed entry after the claim keeps its row and its copy. Only
/// the rows whose copies are gone are discarded. The job is not done while
/// an entry is in use: once it is given back, the run again removes its
/// copy.
#[tokio::test]
async fn album_cleanup_claims_before_it_deletes() {
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("fan", "Fan", "user").await.expect("user");
    let (platform, queue) = start(&db).await;
    let removed_at = removal_time();
    let before_ms = millis(removed_at - 60.0);
    let held_dir = platform.config.cache_dir.join("held");
    std::fs::create_dir_all(&held_dir).expect("held folder");
    // Many old copies keep the handler busy deleting them between its read
    // and its write, so the test can hold a file in that window.
    let old_held: Vec<_> = (0..OLD_COPIES)
        .map(|n| held_dir.join(format!("held-old-{n:04}.flac")))
        .collect();
    for path in &old_held {
        std::fs::write(path, b"old").expect("old held file");
    }
    let late_held = held_dir.join("held-late.flac");
    std::fs::write(&late_held, b"late").expect("late held file");
    let taken_held = held_dir.join("held-taken.flac");
    std::fs::write(&taken_held, b"taken").expect("taken held file");
    let conn = droppedneedle_kernel::db::open_connection(db.path()).expect("db opens");
    conn.execute_batch(&format!(
        "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, release_group_mbid, \
         state, created_at, expires_at) \
         VALUES (1, 'fan', 'download', 'album:rg-1', 'rg-1', 'held', {before_ms}, \
         {expires_ms}), \
         (2, 'fan', 'download', 'album:rg-1:taken', 'rg-1', 'placing', {before_ms}, \
         {expires_ms}); \
         INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, reason, \
         state, created_at) \
         VALUES (2, 'held', 'held-taken.flac', '01.flac', 'soulseek', 'weak_match', 'held', \
         {before_ms}); \
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < {OLD_COPIES}) \
         INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, reason, \
         state, created_at) \
         SELECT 1, 'held', printf('held-old-%04d.flac', i), '01.flac', 'soulseek', \
         'weak_match', 'held', {before_ms} FROM n;",
        expires_ms = millis(removed_at + 86_400.0),
    ))
    .expect("rows seeded");

    let job = AlbumRemovedJob {
        release_group_mbid: "rg-1".to_owned(),
        local_album_id: None,
        stop_wanted: true,
        removed_at,
    };
    let id = enqueue(&platform.db, &queue, "removal-1", &job).await;
    // Once the handler has claimed the first entry, hold the writer (so its
    // last write cannot commit) until it has started deleting the copies,
    // then hold the late file and try to take the entry up as a person would.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let old = old_held.clone();
        let unclaimed = platform
            .db
            .write(Lane::Foreground, "test.hold_late", move |tx| {
                let state: String = tx
                    .query_row(
                        "SELECT state FROM durable_jobs WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(DbError::from)?;
                let claimed: String = tx
                    .query_row(
                        "SELECT state FROM acquire_held_entries WHERE id = 1",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(DbError::from)?;
                if state != "running" || claimed != "placing" {
                    return Ok::<_, DbError>(Some(state));
                }
                let wait = Instant::now() + Duration::from_secs(10);
                while old.iter().all(|path| path.exists()) && Instant::now() < wait {
                    std::thread::sleep(Duration::from_millis(1));
                }
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     source, reason, state, created_at) VALUES (1, 'held', 'held-late.flac', \
                     '02.flac', 'soulseek', 'weak_match', 'held', ?1)",
                    [before_ms],
                )
                .map_err(DbError::from)?;
                let took = tx
                    .execute(
                        "UPDATE acquire_held_entries SET state = 'placing' \
                         WHERE id = 1 AND state = 'held'",
                        [],
                    )
                    .map_err(DbError::from)?;
                assert_eq!(took, 0, "a person took up an entry whose copies were going");
                Ok(None)
            })
            .await
            .expect("test write");
        match unclaimed {
            None => break,
            Some(state) => assert!(
                state == "queued" || state == "running",
                "the job finished before it was held: {state}"
            ),
        }
        assert!(Instant::now() < deadline, "the clean-up was never claimed");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    // The entry in use still holds a copy, so the job is not done: it
    // runs again later.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let latest = queue
            .latest(ALBUM_REMOVED, "removal-1")
            .await
            .expect("job reads")
            .expect("job row");
        assert_ne!(
            latest.state,
            State::Done,
            "the clean-up finished with an entry in use"
        );
        if latest.state == State::Queued && latest.attempts > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the clean-up never ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let states: Vec<(i64, bool, String, i64)> = conn
        .prepare(
            "SELECT entry_id, path = 'held-late.flac', state, COUNT(*) \
             FROM acquire_held_files GROUP BY 1, 2, 3 ORDER BY 1, 2",
        )
        .expect("query")
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("rows read");
    assert_eq!(
        states,
        vec![
            (1, false, "discarded".to_owned(), OLD_COPIES),
            (1, true, "held".to_owned(), 1),
            (2, false, "held".to_owned(), 1),
        ],
        "only the rows whose copies went, of entries it claimed, were discarded"
    );
    let taken: String = conn
        .query_row(
            "SELECT state FROM acquire_held_entries WHERE id = 2",
            [],
            |row| row.get(0),
        )
        .expect("entry reads");
    assert_eq!(
        taken, "placing",
        "the entry a person took up is left to them"
    );
    assert!(
        old_held.iter().all(|path| !path.exists()),
        "the held files read went"
    );
    assert!(late_held.exists(), "the file held since stays");
    assert!(taken_held.exists(), "the copy a person is acting on stays");
    let first: String = conn
        .query_row(
            "SELECT state FROM acquire_held_entries WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .expect("entry reads");
    assert_eq!(first, "held", "the claimed entry is given back");

    // The person's action ends without taking the file; the run again
    // removes the copy it had to leave.
    platform
        .db
        .write(Lane::Foreground, "test.release", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET state = 'held' WHERE id = 2",
                [],
            )?;
            tx.execute(
                "UPDATE durable_jobs SET not_before_at = 0 WHERE id = ?1",
                [id],
            )?;
            Ok::<_, DbError>(())
        })
        .await
        .expect("entry given back");
    queue.wake();
    wait_done(&queue, "removal-1", id).await;
    assert!(
        !taken_held.exists(),
        "the copy left in use went on the run again"
    );
    let taken: String = conn
        .query_row(
            "SELECT state FROM acquire_held_files WHERE entry_id = 2",
            [],
            |row| row.get(0),
        )
        .expect("file reads");
    assert_eq!(taken, "discarded");
}

/// Old held copies in the read-then-write test.
const OLD_COPIES: i64 = 400;

/// A watch is enrolled in whole seconds. A removal that stops watches
/// stops one armed a second before it; one armed in its own second (it may
/// have come after) and one armed a second after keep watching. A removal
/// that wants a replacement rearms a watch fulfilled before it, once; one
/// fulfilled in its own second and a stopped watch stay as they were. The
/// rearm carries everyone whose own library held the removed album.
#[tokio::test]
async fn album_cleanup_settles_watches_by_removal_time() {
    let db = AcquireDb::scratch().expect("scratch db");
    for id in ["fan", "adder", "asker", "remover", "whole"] {
        db.add_user(id, id, "user").await.expect("user");
    }
    let (platform, queue) = start(&db).await;
    let removed_at = removal_time();
    let conn = droppedneedle_kernel::db::open_connection(db.path()).expect("db opens");

    // Case "stop": only a watch armed before the removal stops.
    let (before_ms, same_ms, after_ms) = (
        millis(removed_at.floor() - 1.0),
        millis(removed_at.floor()),
        millis(removed_at.floor() + 1.0),
    );
    conn.execute_batch(&format!(
        "INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, user_id, \
         artist_name, album_title, kind, state, created_at, next_check_at) VALUES \
         ('rg-early', 'rg-early', 'fan', 'Band', 'Early', 'missing', 'watching', {before_ms}, \
         {before_ms}), \
         ('rg-same', 'rg-same', 'fan', 'Band', 'Same', 'missing', 'watching', {same_ms}, \
         {same_ms}), \
         ('rg-late', 'rg-late', 'fan', 'Band', 'Late', 'missing', 'watching', {after_ms}, \
         {after_ms});"
    ))
    .expect("watches seeded");

    for group in ["rg-early", "rg-same", "rg-late"] {
        let job = AlbumRemovedJob {
            release_group_mbid: group.to_owned(),
            local_album_id: None,
            stop_wanted: true,
            removed_at,
        };
        run_job(&platform.db, &queue, &format!("stop-{group}"), &job).await;
    }
    assert_eq!(
        watch_states(&conn),
        vec![
            ("rg-early".to_owned(), "stopped".to_owned()),
            ("rg-late".to_owned(), "watching".to_owned()),
            ("rg-same".to_owned(), "watching".to_owned()),
        ],
        "stop"
    );

    // Case "rearm": a watch fulfilled before the removal is rearmed, and a
    // run again leaves the rearmed watch as it is.
    conn.execute("DELETE FROM wanted_watches", [])
        .expect("stop case cleared");
    let (before_ms, same_ms) = (millis(removed_at - 60.0), millis(removed_at.floor()));
    conn.execute_batch(&format!(
        "INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, user_id, \
         artist_name, album_title, kind, state, created_at, next_check_at, check_count) VALUES \
         ('rg-done', 'rg-done', 'fan', 'Band', 'Done', 'missing', 'fulfilled', {before_ms}, \
         {before_ms}, 4), \
         ('rg-same', 'rg-same', 'fan', 'Band', 'Same', 'missing', 'fulfilled', {same_ms}, \
         {same_ms}, 4), \
         ('rg-stopped', 'rg-stopped', 'fan', 'Band', 'Stopped', 'missing', 'stopped', \
         {before_ms}, {before_ms}, 4);
         INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
         album_title, requested_at, status, user_id) \
         VALUES ('rg-done', 'rg-done', 'Band', 'Done', 7000, 'imported', 'fan');
         INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower, requested_at) \
         VALUES ('fan', 'rg-done', 7000);
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('ar-done', 'Band', 'band', 'group', 0, 0);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, album_artist_name, grouping_source, created_at, updated_at) \
         VALUES ('al-done', 'r1', 'g', 'Done', 'done', 'ar-done', 'Band', 'automatic', 0, 0);
         UPDATE auth_users SET library_mode = 'own' WHERE id IN ('adder', 'asker', 'remover');
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES \
         ('adder', 'al-done', 'added', 111), ('asker', 'al-done', 'asked', 222), \
         ('remover', 'al-done', 'removed', 333), ('whole', 'al-done', 'added', 444);"
    ))
    .expect("watches seeded");

    for group in ["rg-done", "rg-same", "rg-stopped"] {
        let job = AlbumRemovedJob {
            release_group_mbid: group.to_owned(),
            local_album_id: (group == "rg-done").then(|| "al-done".to_owned()),
            stop_wanted: false,
            removed_at,
        };
        run_job(&platform.db, &queue, &format!("rearm-{group}"), &job).await;
    }
    assert_eq!(
        watch_states(&conn),
        vec![
            ("rg-done".to_owned(), "watching".to_owned()),
            ("rg-same".to_owned(), "fulfilled".to_owned()),
            ("rg-stopped".to_owned(), "stopped".to_owned()),
        ],
        "rearm"
    );
    let rearm = |conn: &rusqlite::Connection| -> (i64, i64) {
        conn.query_row(
            "SELECT created_at, check_count FROM wanted_watches \
             WHERE release_group_mbid_lower = 'rg-done'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("watch reads")
    };
    let first = rearm(&conn);
    assert!(first.0 > before_ms, "the rearm stamps the watch");
    assert_eq!(first.1, 0, "the rearm resets the counters");
    let mut waits = conn
        .prepare(
            "SELECT user_id, approved, asked_at FROM acquire_album_waits \
             WHERE request_key = 'rg-done' ORDER BY user_id",
        )
        .expect("query");
    let waits: Vec<(String, bool, i64)> = waits
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("rows read");
    assert_eq!(
        waits,
        [
            ("adder".to_owned(), true, 111),
            ("asker".to_owned(), false, 222),
            ("fan".to_owned(), false, 7000),
        ],
        "the watch's owner as of their own ask, never the watch's time; whoever's \
         own library held the album as of their own change"
    );
    conn.execute(
        "UPDATE wanted_watches SET state = 'fulfilled', check_count = 2 \
         WHERE release_group_mbid_lower = 'rg-done'",
        [],
    )
    .expect("watch fulfilled again");

    let job = AlbumRemovedJob {
        release_group_mbid: "rg-done".to_owned(),
        local_album_id: None,
        stop_wanted: false,
        removed_at,
    };
    run_job(&platform.db, &queue, "rearm-rg-done-again", &job).await;
    assert_eq!(
        rearm(&conn),
        (first.0, 2),
        "a run again does not rearm the watch's own rearm"
    );
}

/// Epoch seconds as a watch stores them.
fn millis(seconds: f64) -> i64 {
    (seconds * 1000.0).round() as i64
}

/// Album removal cleanup cancels >500 historical failed/partial tasks across
/// bounded PK chunks (leaving newer tasks untouched) and always releases
/// claimed held entries if a write fails after `claim_removed_album`.
#[tokio::test]
async fn album_cleanup_chunks_over_500_tasks_and_releases_held_claims_on_error() {
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("fan", "Fan", "user").await.expect("user");
    let (platform, queue) = start(&db).await;

    let removed_at = removal_time();
    let before_ms = millis(removed_at - 60.0);
    let after_ms = millis(removed_at + 60.0);
    let held_dir = platform.config.cache_dir.join("held");
    std::fs::create_dir_all(&held_dir).expect("held folder");
    std::fs::write(held_dir.join("chunk.flac"), b"old").expect("held file");
    std::fs::write(held_dir.join("err.flac"), b"err").expect("err held file");

    let conn = droppedneedle_kernel::db::open_connection(db.path()).expect("db opens");
    conn.execute_batch("BEGIN").expect("begin");
    for n in 0..505 {
        let status = if n % 5 == 0 { "partial" } else { "failed" };
        conn.execute(
            "INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, \
             album_title, status, created_at, updated_at) \
             VALUES (?1, 'fan', 'rg-505', 'Band', 'Big', ?2, ?3, ?3)",
            rusqlite::params![format!("t505-{n:04}"), status, before_ms],
        )
        .expect("seed 505 task");
    }
    conn.execute_batch(&format!(
        "INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, \
           album_title, status, created_at, updated_at) \
           VALUES ('t505-after', 'fan', 'rg-505', 'Band', 'Big', 'failed', {after_ms}, {after_ms}), \
                  ('t-err-old', 'fan', 'rg-err', 'Band', 'Err', 'failed', {before_ms}, {before_ms}); \
         INSERT INTO acquire_held_entries (id, user_id, origin, group_key, release_group_mbid, \
           state, created_at, expires_at) \
           VALUES (101, 'fan', 'download', 'album:rg-505', 'rg-505', 'held', {before_ms}, {after_ms}), \
                  (102, 'fan', 'download', 'album:rg-err', 'rg-err', 'held', {before_ms}, {after_ms}); \
         INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, reason, \
           state, created_at) \
           VALUES (101, 'held', 'chunk.flac', '01.flac', 'soulseek', 'weak_match', 'held', {before_ms}), \
                  (102, 'held', 'err.flac', '01.flac', 'soulseek', 'weak_match', 'held', {before_ms}); \
         INSERT INTO download_quarantine (identity, release_group_mbid, reason, quarantined_at) \
           VALUES ('peer-err', 'rg-err', 'corrupt', {before_ms}); \
         COMMIT;",
    ))
    .expect("seed batch");

    // 1. >500 tasks cancel cleanly across chunked writes; newer task stays failed.
    let job_505 = AlbumRemovedJob {
        release_group_mbid: "rg-505".to_owned(),
        local_album_id: None,
        stop_wanted: true,
        removed_at,
    };
    run_job(&platform.db, &queue, "removal-505", &job_505).await;
    let (cancelled_505, after_status, entry_101_state): (i64, String, String) = (
        conn.query_row(
            "SELECT COUNT(*) FROM download_tasks WHERE release_group_mbid = 'rg-505' \
             AND status = 'cancelled'",
            [],
            |r| r.get(0),
        )
        .expect("cancelled count"),
        conn.query_row(
            "SELECT status FROM download_tasks WHERE id = 't505-after'",
            [],
            |r| r.get(0),
        )
        .expect("after status"),
        conn.query_row(
            "SELECT state FROM acquire_held_entries WHERE id = 101",
            [],
            |r| r.get(0),
        )
        .expect("entry 101 state"),
    );
    assert_eq!(cancelled_505, 505);
    assert_eq!(after_status, "failed");
    assert_ne!(entry_101_state, "placing");

    // 2. Simulated write failure during downloads.removed_album releases claimed
    // held entries back from 'placing' instead of leaking them until restart.
    conn.execute_batch(
        "CREATE TRIGGER test_fail_quarantine_delete \
         BEFORE DELETE ON download_quarantine \
         WHEN OLD.release_group_mbid = 'rg-err' \
         BEGIN \
           SELECT RAISE(ABORT, 'simulated cleanup failure'); \
         END;",
    )
    .expect("install abort trigger");

    let mut commits = platform.db.commits();
    let job_err = AlbumRemovedJob {
        release_group_mbid: "rg-err".to_owned(),
        local_album_id: None,
        stop_wanted: true,
        removed_at,
    };
    let err_id = enqueue(&platform.db, &queue, "removal-err", &job_err).await;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let latest = queue
            .latest(ALBUM_REMOVED, "removal-err")
            .await
            .expect("job reads")
            .expect("job row");
        if latest.id == err_id && latest.attempts >= 1 && latest.state != State::Running {
            assert_eq!(
                latest.state,
                State::Queued,
                "failed cleanup schedules retry"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cleanup error retry never recorded"
        );
        tokio::time::timeout(Duration::from_secs(2), commits.changed())
            .await
            .expect("commit observed before timeout")
            .expect("commit channel open");
    }

    let entry_102_state: String = conn
        .query_row(
            "SELECT state FROM acquire_held_entries WHERE id = 102",
            [],
            |r| r.get(0),
        )
        .expect("entry 102 state");
    assert_eq!(
        entry_102_state, "held",
        "held entry claimed before error must be released back to 'held', not stuck in 'placing'"
    );
}

/// Blocker #5: When an album is removed and re-armed for replacement
/// (`stop_wanted = false`), a restricted own-mode user who holds a partial
/// album (`library_user_albums.state = 'added'`) AND has a pending whole-album
/// ask (`library_user_partial_albums.whole_asked = 1`) must carry an
/// UNAPPROVED wait (`approved = 0`), never auto-approving the whole album.
#[tokio::test]
async fn replacement_rearm_keeps_restricted_partial_whole_ask_unapproved() {
    let db = AcquireDb::scratch().expect("scratch db");
    let (platform, queue) = start(&db).await;
    let conn = droppedneedle_kernel::db::open_connection(db.path()).expect("db opens");
    let removed_at = removal_time();
    let before_ms = millis(removed_at - 60.0);

    conn.execute_batch(&format!(
        "BEGIN; \
         INSERT INTO auth_users (id, display_name, role, created_at, library_mode, adds_need_approval) VALUES \
           ('u_whole_ask', 'WholeAsk', 'user', 0, 'own', 1), \
           ('u_part_only', 'PartOnly', 'user', 0, 'own', 1), \
           ('u_owner', 'Owner', 'user', 0, 'own', 0); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
           album_artist_id, grouping_source, created_at, updated_at) VALUES \
           ('al-old', 'music', 'al-old', 'Old', 'old', '00000000-0000-4000-8000-000000000002', \
            'automatic', 0, 0); \
         INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, user_id, \
           artist_name, album_title, kind, state, created_at, next_check_at, check_count) VALUES \
           ('rg-rep', 'rg-rep', 'u_owner', 'Artist', 'Old', 'missing', 'fulfilled', {before_ms}, \
            {before_ms}, 1); \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES \
           ('u_whole_ask', 'al-old', 'added', {before_ms}), \
           ('u_part_only', 'al-old', 'added', {before_ms}); \
         INSERT INTO library_user_partial_albums (user_id, local_album_id, whole_asked) VALUES \
           ('u_whole_ask', 'al-old', 1), \
           ('u_part_only', 'al-old', 0); \
         COMMIT;"
    ))
    .expect("seed replacement state");

    let job = AlbumRemovedJob {
        release_group_mbid: "rg-rep".to_owned(),
        local_album_id: Some("al-old".to_owned()),
        stop_wanted: false,
        removed_at,
    };
    run_job(&platform.db, &queue, "removal-rep", &job).await;

    let whole_ask_approved: bool = conn
        .query_row(
            "SELECT approved FROM acquire_album_waits \
             WHERE request_key = 'rg-rep' AND user_id = 'u_whole_ask'",
            [],
            |r| r.get(0),
        )
        .expect("u_whole_ask wait row");
    assert!(
        !whole_ask_approved,
        "partial holder with whole_asked = 1 must NOT be auto-approved on replacement"
    );

    let part_only_approved: bool = conn
        .query_row(
            "SELECT approved FROM acquire_album_waits \
             WHERE request_key = 'rg-rep' AND user_id = 'u_part_only'",
            [],
            |r| r.get(0),
        )
        .expect("u_part_only wait row");
    assert!(
        part_only_approved,
        "partial holder without whole_asked carries their existing approved part"
    );
    let carried_from: Option<String> = conn
        .query_row(
            "SELECT carried_from FROM acquire_wait_origins \
             WHERE request_key = 'rg-rep' AND user_id = 'u_part_only'",
            [],
            |r| r.get(0),
        )
        .expect("u_part_only origin");
    assert_eq!(carried_from.as_deref(), Some("al-old"));
}
