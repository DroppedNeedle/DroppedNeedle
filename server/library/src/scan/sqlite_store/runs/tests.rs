use super::*;

fn column<T: rusqlite::types::FromSql>(conn: &rusqlite::Connection, sql: &str) -> Vec<T> {
    conn.prepare(sql)
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn compat_orphans_go_and_the_queue_keeps_its_place() {
    let (_dir, store) = scratch_store();
    let check = |conn: &Connection| -> Result<(), ScanStoreError> {
        conn.execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES
             ('u', 'U', 0), ('v', 'V', 0);
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at,
             updated_at) VALUES ('ar', 'Artist', 'artist', 'person', 1000, 1000);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
             album_artist_name, album_artist_name_folded, album_artist_id, grouping_source,
             created_at, updated_at) VALUES
             ('al', 'r1', 'g1', 'Album', 'album', 'Artist', 'artist', 'ar', 'automatic',
              1000, 1000);
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             album_title, album_title_folded, disc_number, track_number, duration_seconds,
             file_format, availability, ingest_source, imported_at, membership_source) VALUES
             ('a', 'al', 'r1', '/m/a', 'a', 'ha', 1, 1, 'sa', 'A', 'a', 'Album', 'album',
              1, 1, 1.0, 'flac', 'indexed', 'scan', 1000.0, 'automatic'),
             ('c', 'al', 'r1', '/m/c', 'c', 'hc', 1, 1, 'sc', 'C', 'c', 'Album', 'album',
              1, 2, 1.0, 'flac', 'indexed', 'scan', 1000.0, 'automatic'),
             ('d', 'al', 'r1', '/m/d', 'd', 'hd', 1, 1, 'sd', 'D', 'd', 'Album', 'album',
              1, 3, 1.0, 'flac', 'indexed', 'scan', 1000.0, 'automatic');
         INSERT INTO compat_bookmarks (user_id, file_id, position_ms, created_at, changed_at)
             VALUES ('u', 'a', 1, 0, 0), ('u', 'gone', 2, 0, 0);
         INSERT INTO compat_play_queues (user_id, current_index, updated_at)
             VALUES ('u', 1, 0), ('v', 0, 0);
         INSERT INTO compat_play_queue_items (user_id, item_index, file_id) VALUES
             ('u', 0, 'a'), ('u', 1, 'gone'), ('u', 2, 'c'), ('u', 3, 'd'),
             ('v', 0, 'a');",
        )
        .unwrap();
        prune_compat_orphans(conn).unwrap();
        let bookmarks: Vec<String> = column(conn, "SELECT file_id FROM compat_bookmarks");
        assert_eq!(bookmarks, ["a"]);
        let queue: Vec<String> = column(
            conn,
            "SELECT file_id FROM compat_play_queue_items WHERE user_id = 'u' ORDER BY item_index",
        );
        assert_eq!(queue, ["a", "c", "d"]);
        let indexes: Vec<i64> = column(
            conn,
            "SELECT item_index FROM compat_play_queue_items WHERE user_id = 'u' ORDER BY item_index",
        );
        assert_eq!(indexes, [0, 1, 2]);
        let current: Vec<Option<i64>> = column(
            conn,
            "SELECT current_index FROM compat_play_queues ORDER BY user_id",
        );
        // The next surviving track becomes current; other queues are untouched.
        assert_eq!(current, [Some(1), Some(0)]);
        Ok(())
    };
    store
        .write_once(Lane::Foreground, "test", |tx| check(tx))
        .unwrap();
}

/// A chunked write keeps every chunk that committed when a later chunk runs
/// past the lane's budget: the failed chunk is tried again one item at a
/// time from where it stopped, and an item that still runs out of time on
/// its own fails the whole write after its prefix landed.
#[test]
fn write_chunked_by_shrinks_on_timeout_and_preserves_prefix() {
    use std::sync::Arc;
    use std::time::Duration;

    use droppedneedle_kernel::db::{Budget, LaneLimits};
    use droppedneedle_kernel::test_support::ScratchDir;

    let make_store = |tag: &str, limits: LaneLimits| {
        let dir = ScratchDir::new(tag).expect("scratch");
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).expect("template");
        let db = Db::open_for_tests_with(&path, limits).expect("database opens");
        let store = SqliteScanStore::new(
            db.clone(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        );
        (dir, db, store)
    };
    let read_column = |db: &Db, sql: &str| -> Vec<String> {
        let sql = sql.to_owned();
        db.read_blocking("test.read", move |conn| {
            Ok::<_, droppedneedle_kernel::db::DbError>(column::<String>(conn, &sql))
        })
        .expect("read")
    };
    let run_sql = |store: &SqliteScanStore, sql: &str| {
        store
            .write_once(Lane::Foreground, "test_sql", |tx| {
                tx.execute_batch(sql)?;
                Ok(())
            })
            .expect("fixture")
    };
    // Calibrate the spin table size and background abort budget to this host so
    // a single spin fits with 3x headroom while a 4-item slow chunk exceeds
    // abort and forces shrinking, and a 2x-wider table times out even alone.
    let (spin_rows, abort) = {
        let (_cal_dir, cal_db, cal_store) = make_store("chunk-shrink-cal", LaneLimits::default());
        let mut rows = 100_usize;
        let one = loop {
            run_sql(
                &cal_store,
                &format!(
                    "DROP TABLE IF EXISTS spin; \
                     CREATE TABLE spin (v INTEGER); \
                     INSERT INTO spin WITH RECURSIVE n(i) AS \
                     (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows}) SELECT i FROM n;"
                ),
            );
            let elapsed = cal_db
                .read_blocking("test.cal", |conn| {
                    let start = std::time::Instant::now();
                    let _: i64 =
                        conn.query_row("SELECT COUNT(*) FROM spin a, spin b, spin c", [], |row| {
                            row.get(0)
                        })?;
                    Ok::<_, droppedneedle_kernel::db::DbError>(start.elapsed())
                })
                .expect("spin calibration");
            if elapsed >= Duration::from_millis(60) || rows >= 280 {
                break elapsed;
            }
            rows += 20;
        };
        (rows, (one * 3).max(Duration::from_millis(120)))
    };
    let slow_rows = spin_rows * 2;
    let limits = || LaneLimits {
        background: Budget {
            warn: abort / 2,
            abort,
        },
        watch_tick: Duration::from_millis(10),
        ..LaneLimits::default()
    };
    let items: Vec<String> = (0..8).map(|n| format!("i{n}")).collect();
    let (_dir, db, store) = make_store("chunk-shrink", limits());
    run_sql(
        &store,
        &format!(
            "CREATE TABLE hits (item TEXT NOT NULL); \
             CREATE TABLE spin (v INTEGER); \
             INSERT INTO spin WITH RECURSIVE n(i) AS \
             (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {spin_rows}) SELECT i FROM n; \
             CREATE TRIGGER slow_chunk BEFORE INSERT ON hits \
             WHEN NEW.item IN ('i4', 'i5', 'i6', 'i7') \
             BEGIN SELECT (SELECT COUNT(*) FROM spin a, spin b, spin c); END;"
        ),
    );
    let done = store
        .write_chunked_by(&RunStop::never(), "chunk_shrink", &items, 4, |chunk, tx| {
            for item in chunk {
                tx.execute("INSERT INTO hits (item) VALUES (?1)", params![item])?;
            }
            Ok(chunk.len())
        })
        .expect("the write lands after shrinking");
    assert_eq!(done, items.len());
    let mut hits = read_column(&db, "SELECT item FROM hits");
    hits.sort();
    assert_eq!(hits, items, "every item lands");
    let first_count = db
        .read_blocking("test.read", |conn| {
            Ok::<_, droppedneedle_kernel::db::DbError>(column::<i64>(
                conn,
                "SELECT COUNT(*) FROM hits WHERE item = 'i0'",
            ))
        })
        .expect("read");
    assert_eq!(first_count, [1], "the first chunk is not run twice");

    // One item that cannot fit the budget even alone fails the write, and
    // the items before it stay committed.
    let (_dir2, db2, store) = make_store("chunk-shrink-stuck", limits());
    run_sql(
        &store,
        &format!(
            "CREATE TABLE hits (item TEXT NOT NULL); \
             CREATE TABLE spin (v INTEGER); \
             INSERT INTO spin WITH RECURSIVE n(i) AS \
             (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {slow_rows}) SELECT i FROM n; \
             CREATE TRIGGER slow_five BEFORE INSERT ON hits WHEN NEW.item = 'i5' \
             BEGIN SELECT (SELECT COUNT(*) FROM spin a, spin b, spin c); END;"
        ),
    );
    let stuck = store.write_chunked_by(
        &RunStop::never(),
        "chunk_shrink_stuck",
        &items,
        2,
        |chunk, tx| {
            for item in chunk {
                tx.execute("INSERT INTO hits (item) VALUES (?1)", params![item])?;
            }
            Ok(chunk.len())
        },
    );
    assert!(
        matches!(stuck, Err(ScanStoreError::TxTimeout { .. })),
        "a single item out of time fails the write: {stuck:?}"
    );
    let mut landed = read_column(&db2, "SELECT item FROM hits");
    landed.sort();
    assert_eq!(landed, items[..5], "the committed prefix stays");
}

#[test]
fn write_artwork_row_does_not_overwrite_manual_cover() {
    let (_dir, store) = scratch_store();
    store
        .write_once(Lane::Foreground, "test_manual_art_guard", |tx| {
            tx.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                    updated_at) VALUES ('ar1', 'Artist', 'artist', 'person', 1000, 1000); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                    album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
                    created_at, updated_at) VALUES \
                    ('al1', 'r1', 'g1', 'Album', 'album', 'Artist', 'artist', 'ar1', 'automatic', \
                     1000, 1000); \
                 INSERT INTO local_album_artwork (local_album_id, source, source_locator, \
                    content_hash, updated_at, version) VALUES \
                    ('al1', 'manual', 'aa/aaaa', 'manual-hash', 2000, 5);",
            )?;
            let changed = tx.execute(
                crate::scan::sql::WRITE_ARTWORK_ROW.text(),
                params![
                    "al1",
                    crate::scan::models::ArtworkSource::Folder,
                    "/music/cover.jpg",
                    "folder-hash",
                    3000i64
                ],
            )?;
            assert_eq!(changed, 0, "manual artwork row must not be overwritten");
            let brief = tx
                .prepare_cached(crate::covers::sql::ARTWORK_ROW_BRIEF.text())?
                .query_row(params!["al1"], crate::covers::sql::ArtworkRowBrief::read)?;
            assert_eq!(brief.source, "manual");
            assert_eq!(brief.content_hash.as_deref(), Some("manual-hash"));
            assert_eq!(brief.version, 5);
            Ok(())
        })
        .unwrap();
}
