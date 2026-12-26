use std::sync::Mutex;

use droppedneedle_kernel::db::{Db, DbError, Lane};
use rusqlite::Transaction;

use crate::corrections::continuation::{TrackRetargeter, continue_moved_chunk, continue_replaced};
use crate::corrections::membership;
use crate::corrections::models::{IdentityChoice, MembershipKind, MembershipRequest};
use crate::removal::forget::forget_album_in_tx;

#[derive(Default)]
struct RecordingRetargeter {
    retargeted: Mutex<Vec<(String, String)>>,
    detached: Mutex<Vec<Vec<String>>>,
}

impl TrackRetargeter for RecordingRetargeter {
    fn retarget_track_in_tx(
        &self,
        _tx: &Transaction<'_>,
        old_track_id: &str,
        new_track_id: &str,
    ) -> rusqlite::Result<usize> {
        self.retargeted
            .lock()
            .unwrap()
            .push((old_track_id.to_owned(), new_track_id.to_owned()));
        Ok(1)
    }

    fn detach_tracks_in_tx(
        &self,
        _tx: &Transaction<'_>,
        track_ids_json: &str,
    ) -> rusqlite::Result<usize> {
        let parsed: Vec<String> = serde_json::from_str(track_ids_json).unwrap();
        let len = parsed.len();
        self.detached.lock().unwrap().push(parsed);
        Ok(len)
    }
}

#[test]
fn playlist_album_id_integrity_and_track_retargeter_hooks() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("playlist-retarget").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();

    db.write_blocking(Lane::Foreground, "test.seed_playlist_retarget", |tx| {
        tx.execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('album-a', 'music', 'ka', 'Album A', 'album a', \
              '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0), \
             ('album-b', 'music', 'kb', 'Album B', 'album b', \
              '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source) VALUES \
             ('track-1', 'album-a', 'music', '1.flac', '1.flac', 'h1', 0, 0, '0:0', 'T1', 't1', \
              'Album A', 'album a', 'flac', 'scan', 0, 'automatic'), \
             ('track-2', 'album-a', 'music', '2.flac', '2.flac', 'h2', 0, 0, '0:0', 'T2', 't2', \
              'Album A', 'album a', 'flac', 'scan', 0, 'automatic'), \
             ('track-3', 'album-a', 'music', '3.flac', '3.flac', 'h3', 0, 0, '0:0', 'T3', 't3', \
              'Album A', 'album a', 'flac', 'scan', 0, 'automatic'); \
             INSERT INTO catalog_playlists (id, name, created_at, updated_at) \
             VALUES ('pl1', 'Mix', 0, 0); \
             INSERT INTO catalog_playlist_tracks \
             (id, playlist_id, position, track_name, artist_name, album_name, album_id, \
              source_type, created_at, library_file_id) VALUES \
             ('pt1', 'pl1', 0, 'T1', 'Artist', 'Album A', 'album-a', 'local', 0, 'track-1'), \
             ('pt2', 'pl1', 1, 'T2', 'Artist', 'Album A', 'album-a', 'local', 0, 'track-2'), \
             ('pt3', 'pl1', 2, 'T3', 'Artist', 'Album A', '11111111-1111-4111-8111-111111111111', \
              'local', 0, 'track-3');",
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    let album_of = |row_id: &str| -> String {
        db.read_blocking("test.album_of", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT album_id FROM catalog_playlist_tracks WHERE id = ?1",
                [row_id],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };

    // 1) Partial move of track-1 from album-a -> album-b updates ONLY track-1's
    // playlist row album_id (leaving track-2 on album-a and track-3's MBID untouched).
    db.write_blocking(Lane::Foreground, "test.move_track", |tx| {
        let req = MembershipRequest {
            kind: MembershipKind::Move,
            album_id: None,
            track_ids: vec!["track-1".to_owned()],
            target_album_id: Some("album-b".to_owned()),
            title: None,
            album_artist_name: None,
            identity_choice: IdentityChoice::default(),
            expected_album_revisions: std::collections::BTreeMap::new(),
        };
        membership::regroup(tx, &req, 100.0).unwrap();
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(album_of("pt1"), "album-b");
    assert_eq!(album_of("pt2"), "album-a");
    assert_eq!(
        album_of("pt3"),
        "11111111-1111-4111-8111-111111111111",
        "MBID album_id on playlist row must stay untouched"
    );

    // 2) Full retire of album-a into album-b (manual merge) updates remaining
    // playlist rows whose album_id = 'album-a' to 'album-b'.
    db.write_blocking(Lane::Foreground, "test.retire_album", |tx| {
        membership::retire(tx, "album-a", "album-b", 200.0)?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(album_of("pt2"), "album-b");
    assert_eq!(album_of("pt3"), "11111111-1111-4111-8111-111111111111");

    // 3) continue_replaced invokes TrackRetargeter even when the replaced track
    // has ZERO rows in HOLDING_ALIASES (e.g., referenced only by playback events).
    let retargeter = RecordingRetargeter::default();
    db.write_blocking(Lane::Foreground, "test.continue_replaced", |tx| {
        tx.execute_batch(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source, availability) VALUES \
             ('track-only-events', 'album-b', 'music', 'old.flac', 'old.flac', 'h-old', 0, 0, \
              '0:0', 'Old', 'old', 'Album B', 'album b', 'flac', 'scan', 0, 'automatic', 'missing'), \
             ('track-new', 'album-b', 'music', 'new.flac', 'new.flac', 'h-new', 0, 0, \
              '0:0', 'New', 'new', 'Album B', 'album b', 'flac', 'scan', 0, 'automatic', 'indexed');",
        )?;
        continue_replaced(
            tx,
            "album-b",
            &[("track-only-events".to_owned(), "track-new".to_owned())],
            300.0,
            &retargeter,
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(
        *retargeter.retargeted.lock().unwrap(),
        vec![("track-only-events".to_owned(), "track-new".to_owned())]
    );

    // 3b) A file moved into another album's folder continues there: whoever
    // had the song still has it, over their removal of the new album before
    // it held the song, and an ask still waits.
    db.write_blocking(Lane::Foreground, "test.continue_moved", |tx| {
        tx.execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('album-c', 'music', 'kc', 'Album C', 'album c', \
              '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source, availability) VALUES \
             ('track-gone', 'album-b', 'music', 'b/9.flac', 'b/9.flac', 'h-gone', 0, 0, \
              '0:0', 'Nine', 'nine', 'Album B', 'album b', 'flac', 'scan', 0, 'automatic', 'missing'), \
             ('track-here', 'album-c', 'music', 'c/9.flac', 'c/9.flac', 'h-here', 0, 0, \
              '0:0', 'Nine', 'nine', 'Album C', 'album c', 'flac', 'scan', 0, 'automatic', 'indexed'); \
             INSERT INTO auth_users (id, display_name, created_at) VALUES \
             ('h', 'H', 0), ('q', 'Q', 0), ('r', 'R', 0); \
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES \
             ('h', 'album-b', 'added', 1), ('q', 'album-b', 'asked', 1), \
             ('r', 'album-b', 'added', 1), ('r', 'album-c', 'removed', 1);",
        )?;
        continue_moved_chunk(
            tx,
            &[("track-gone".to_owned(), "track-here".to_owned())],
            350.0,
            &retargeter,
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    let holding_c: Vec<String> = db
        .read_blocking("test.holding_c", |conn| {
            let mut statement = conn.prepare(
                "SELECT user_id || ' ' || state FROM library_user_albums \
                 WHERE local_album_id = 'album-c' ORDER BY user_id",
            )?;
            let rows = statement.query_map([], |row| row.get(0))?;
            Ok::<_, DbError>(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap();
    assert_eq!(holding_c, ["h added", "q asked", "r added"]);

    // 4) forget_album_in_tx invokes TrackRetargeter::detach_tracks_in_tx.
    db.write_blocking(Lane::Foreground, "test.forget_album", |tx| {
        tx.execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('album-forget', 'music', 'kf', 'Forget Me', 'forget me', \
              '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source, availability) VALUES \
             ('track-forget-1', 'album-forget', 'music', 'missing.flac', 'missing.flac', \
              'hash-f1', 0, 0, '0:0', 'F1', 'f1', 'Forget Me', 'forget me', 'flac', 'scan', \
              0, 'automatic', 'missing');",
        )?;
        forget_album_in_tx(tx, "album-forget", None, "admin", 400.0, &retargeter).unwrap();
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(
        *retargeter.detached.lock().unwrap(),
        vec![vec!["track-forget-1".to_owned()]]
    );
}

#[test]
fn reset_grouping_updates_moved_track_playlist_albums() {
    use crate::corrections::reset;

    let dir = droppedneedle_kernel::test_support::ScratchDir::new("reset-playlist-albums").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();

    db.write_blocking(Lane::Foreground, "test.seed_reset_playlist", |tx| {
        tx.execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, \
             grouping_source, grouping_locked, created_at, updated_at) VALUES \
             ('album-manual', 'music', 'manual:album-manual', 'Manual Group', 'manual group', \
              'Alpha', 'alpha', '00000000-0000-4000-8000-000000000002', 'manual', 1, 0, 0), \
             ('album-auto', 'music', 'tag:alpha\x1fauto album', 'Auto Album', 'auto album', \
              'Alpha', 'alpha', '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0, 0); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, album_title_provenance, \
             album_artist_provenance, file_format, ingest_source, imported_at, \
             membership_source, membership_locked) VALUES \
             ('track-move', 'album-manual', 'music', '/m/auto/1.flac', 'auto/1.flac', 'h-m1', \
              100, 1, '100:1', 'T1', 't1', 'Alpha', 'alpha', 'Auto Album', 'auto album', \
              'Alpha', 'alpha', 'tag', 'tag', 'flac', 'scan', 0, 'manual', 1), \
             ('track-stay', 'album-manual', 'music', '/m/stay/2.flac', 'stay/2.flac', 'h-m2', \
              100, 1, '100:1', 'T2', 't2', 'Alpha', 'alpha', 'Other Album', 'other album', \
              'Alpha', 'alpha', 'tag', 'tag', 'flac', 'scan', 0, 'manual', 1), \
             ('track-auto-existing', 'album-auto', 'music', '/m/auto/0.flac', 'auto/0.flac', \
              'h-a0', 100, 1, '100:1', 'T0', 't0', 'Alpha', 'alpha', 'Auto Album', 'auto album', \
              'Alpha', 'alpha', 'tag', 'tag', 'flac', 'scan', 0, 'automatic', 0); \
             INSERT INTO catalog_playlists (id, name, created_at, updated_at) \
             VALUES ('pl-reset', 'Reset Mix', 0, 0); \
             INSERT INTO catalog_playlist_tracks \
             (id, playlist_id, position, track_name, artist_name, album_name, album_id, \
              source_type, created_at, library_file_id) VALUES \
             ('ptr1', 'pl-reset', 0, 'T1', 'Alpha', 'Manual Group', 'album-manual', 'local', 0, 'track-move'), \
             ('ptr2', 'pl-reset', 1, 'T2', 'Alpha', 'Manual Group', 'album-manual', 'local', 0, 'track-stay'), \
             ('ptr3', 'pl-reset', 2, 'T1', 'Alpha', 'Manual Group', '11111111-1111-4111-8111-111111111111', \
              'local', 0, 'track-move');",
        )?;
        let req = MembershipRequest {
            kind: MembershipKind::Reset,
            album_id: Some("album-manual".to_owned()),
            track_ids: vec!["track-move".to_owned()],
            target_album_id: None,
            title: None,
            album_artist_name: None,
            identity_choice: IdentityChoice::default(),
            expected_album_revisions: std::collections::BTreeMap::new(),
        };
        reset::reset(tx, &req, 500.0).unwrap();
        Ok::<_, DbError>(())
    })
    .unwrap();

    let album_of = |row_id: &str| -> String {
        db.read_blocking("test.reset_album_of", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT album_id FROM catalog_playlist_tracks WHERE id = ?1",
                [row_id],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    assert_eq!(album_of("ptr1"), "album-auto");
    assert_eq!(album_of("ptr2"), "album-manual");
    assert_eq!(
        album_of("ptr3"),
        "11111111-1111-4111-8111-111111111111",
        "MBID album_id on playlist row must stay untouched on reset"
    );
}
