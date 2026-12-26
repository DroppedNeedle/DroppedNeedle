//! Which songs the clean-up takes, and when.

use rusqlite::Connection;

use super::{DAY, note};
use crate::db::AcquireDb;

const START: i64 = 1_700_000_000;

/// Album `a` with songs `a1` to `a3`, and accounts `whole` and `own`
/// that both have all of it.
const LIBRARY: &str = "
    INSERT INTO auth_users (id, display_name, role, created_at, library_mode) VALUES
      ('whole', 'W', 'user', 0, 'whole'), ('own', 'O', 'user', 0, 'own');
    INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
      VALUES ('ar', 'A', 'a', 'person', 0, 0);
    INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
      album_artist_id, album_artist_name, grouping_source, created_at, updated_at)
      VALUES ('a', 'r', 'a', 'T', 't', 'ar', 'A', 'automatic', 0, 0);
    INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
      path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
      album_title, album_title_folded, file_format, ingest_source, imported_at,
      membership_source, availability)
      SELECT value, 'a', 'r', value, value, value, 1, 0, 's', 'T', 't', 'T', 't', 'mp3',
        'scan', 0, 'automatic', 'indexed' FROM json_each('[\"a1\",\"a2\",\"a3\"]');
    INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at)
      VALUES ('own', 'a', 'added', 1);";

fn take_out(user: &str, song: &str) -> String {
    format!(
        "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
         VALUES ('{user}', '{song}', 'removed', 2);"
    )
}

/// What is due on day `day` with a retention of 30 days.
fn due(conn: &Connection, day: i64) -> Vec<String> {
    note(conn, Some(30), START + day * DAY)
        .unwrap()
        .into_iter()
        .flat_map(|(_, songs)| songs)
        .collect()
}

/// Each case takes a song out of both libraries, then keeps it (or not)
/// some other way.
#[tokio::test]
async fn a_song_goes_only_after_nobody_had_it_for_all_the_days() {
    let playlist = |source: &str| {
        format!(
            "INSERT INTO catalog_playlists (id, name, created_at, updated_at, source_ref, \
               user_id) VALUES ('p', 'P', 0, 0, {source}, 'own'); \
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
               artist_name, album_name, source_type, created_at, library_file_id) \
               VALUES ('e', 'p', 0, 'T', 'A', 'T', 'local', 0, 'a1');"
        )
    };
    let share = |until: i64| {
        format!(
            "INSERT INTO compat_shares (id, user_id, created_at, expires_at) \
               VALUES (1, 'own', 0, {until}); \
             INSERT INTO compat_share_tracks VALUES (1, 0, 'a1');"
        )
    };
    let both = take_out("whole", "a1") + &take_out("own", "a1");
    let cases = [
        ("nobody took anything out", String::new(), false),
        (
            "the whole library still has it",
            take_out("own", "a1"),
            false,
        ),
        (
            "the own library still has it",
            take_out("whole", "a1"),
            false,
        ),
        ("both took it out", both.clone(), true),
        (
            "one waits for it",
            both.clone()
                + "UPDATE library_user_track_marks SET state = 'asked' WHERE user_id = 'own';",
            false,
        ),
        (
            "the own library never had it",
            take_out("whole", "a1")
                + "INSERT INTO library_user_track_marks VALUES \
                   ('own', 'a1', 'absent', 0, 0, NULL, NULL);",
            true,
        ),
        (
            "in a person's playlist",
            both.clone() + &playlist("NULL"),
            false,
        ),
        (
            "in the Weekly Mix",
            both.clone() + &playlist("'personal-mix:own'"),
            true,
        ),
        (
            "in a running share",
            both.clone() + &share(START + 99 * DAY),
            false,
        ),
        ("in a share that ended", both.clone() + &share(START), true),
        (
            "someone asked for the song",
            both.clone()
                + "UPDATE local_tracks SET embedded_recording_mbid = 'REC' WHERE id = 'a1'; \
                   INSERT INTO acquire_album_waits VALUES ('track:rec', 'own', 1, 0);",
            false,
        ),
    ];
    for (name, sql, goes) in cases {
        let db = AcquireDb::scratch().unwrap();
        db.write("test", move |tx| {
            tx.execute_batch(LIBRARY)?;
            tx.execute_batch(&sql)?;
            assert!(due(tx, 0).is_empty(), "{name}: it starts today");
            assert!(due(tx, 29).is_empty(), "{name}: not yet");
            let after: &[&str] = if goes { &["a1"] } else { &[] };
            assert_eq!(due(tx, 30), after, "{name}");
            Ok(())
        })
        .await
        .unwrap();
    }
}

/// Someone having the song again, or the clean-up going off, starts its
/// days afresh.
#[tokio::test]
async fn the_days_start_afresh() {
    let db = AcquireDb::scratch().unwrap();
    db.write("test", |tx| {
        tx.execute_batch(LIBRARY)?;
        tx.execute_batch(
            "UPDATE library_user_albums SET state = 'removed';
             INSERT INTO library_user_albums VALUES ('whole', 'a', 'removed', 1);",
        )?;
        assert!(due(tx, 0).is_empty());
        tx.execute_batch("UPDATE library_user_albums SET state = 'added' WHERE user_id = 'own'")?;
        assert!(due(tx, 20).is_empty());
        tx.execute_batch("UPDATE library_user_albums SET state = 'removed'")?;
        assert!(due(tx, 21).is_empty());
        assert!(due(tx, 50).is_empty());
        assert_eq!(due(tx, 51), ["a1", "a2", "a3"]);
        assert!(note(tx, None, START + 52 * DAY)?.is_empty());
        assert!(due(tx, 53).is_empty());
        Ok(())
    })
    .await
    .unwrap();
}
