use super::*;

/// Two rows of one album each hold a release a person chose, and the
/// two differ. Settling them is refused before anything is written:
/// neither match and no review changes.
#[test]
fn settling_two_different_chosen_matches_is_refused() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("settle-match").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    let seed = |tx: &Transaction<'_>| {
        tx.execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) VALUES \
         ('old', 'r', 'old', 'T', 't', '00000000-0000-4000-8000-000000000002', \
          'automatic', 1, 1), \
         ('new', 'r', 'new', 'T', 't', '00000000-0000-4000-8000-000000000002', \
          'automatic', 1, 1); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('old', 'musicbrainz', 'rg', 'rel-1', 'manual', 0), \
         ('new', 'musicbrainz', 'rg', 'rel-2', 'legacy_import', 0); \
         INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) VALUES \
         ('waiting', 'new', 'R', '[]', 'pending', 0, 0), \
         ('closed', 'new', 'R', '[]', 'dismissed', 0, 0);",
        )
    };
    db.write_blocking(Lane::Background, "test.seed", |tx| {
        Ok::<_, droppedneedle_kernel::db::DbError>(seed(tx)?)
    })
    .unwrap();
    let state = |conn: &Connection| -> Vec<(String, String)> {
        conn.prepare(
            "SELECT local_album_id, release_mbid || ' ' || decision_source || ' ' \
             || row_revision FROM local_album_external_identities \
             UNION ALL SELECT local_album_id, id FROM library_identify_reviews ORDER BY 1, 2",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    };
    let before = db
        .read_blocking("test.before", |conn| {
            Ok::<_, droppedneedle_kernel::db::DbError>(state(conn))
        })
        .unwrap();
    assert_eq!(before.len(), 4);

    db.write_blocking(Lane::Background, "test.settle", |tx| {
        assert!(settle_followed_match(tx, "new", "old", 1.0).is_err());
        assert_eq!(state(tx), before);
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .unwrap();
}

/// A scan follows the retagged files of an album a person took the match
/// off back from the row it made for them. An automatic match that row
/// picked up meanwhile goes, with the files' automatic rows on its
/// release, and the decline stays. A person's match made on the new row
/// ends the decline and is carried.
#[test]
fn a_followed_retag_keeps_a_persons_decline() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("settle-decline").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    db.write_blocking(Lane::Background, "test.seed", |tx| {
        tx.execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('old', 'r', 'old', 'T', 't', '00000000-0000-4000-8000-000000000002', \
              'automatic', 1, 1), \
             ('new', 'r', 'new', 'T', 't', '00000000-0000-4000-8000-000000000002', \
              'automatic', 1, 1), \
             ('old-2', 'r', 'old-2', 'T', 't', '00000000-0000-4000-8000-000000000002', \
              'automatic', 1, 1), \
             ('new-2', 'r', 'new-2', 'T', 't', '00000000-0000-4000-8000-000000000002', \
              'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source) VALUES \
             ('track', 'old', 'r', '1.flac', '1.flac', 'h1', 0, 0, '0:0', 'S', 's', 'T', 't', \
              'flac', 'scan', 0, 'automatic'), \
             ('track-2', 'old-2', 'r', '2.flac', '2.flac', 'h2', 0, 0, '0:0', 'S', 's', 'T', \
              't', 'flac', 'scan', 0, 'automatic'); \
             INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
             VALUES ('track', 'musicbrainz', 'rec', 'rel-1', 'rt-1', 'automatic', 0); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
             ('new', 'musicbrainz', 'rg', 'rel-1', 'automatic', 0), \
             ('new-2', 'musicbrainz', 'rg', 'rel-1', 'manual', 0); \
             INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             updated_at) VALUES ('old', 'unmatched', 'DETACHED_BY_PERSON', 0), \
             ('old-2', 'unmatched', 'DETACHED_BY_PERSON', 0);",
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .unwrap();
    let flag = |conn: &Connection, album: &str| -> Option<String> {
        conn.query_row(
            "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
    };
    let matched = |conn: &Connection, album: &str| -> Option<String> {
        conn.query_row(
            "SELECT decision_source || ' ' || release_mbid \
             FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
    };

    db.write_blocking(Lane::Background, "test.settle", |tx| {
        settle_followed_match(tx, "new", "old", 1.0)?;
        assert_eq!(flag(tx, "old").as_deref(), Some("DETACHED_BY_PERSON"));
        assert_eq!(matched(tx, "old"), None);
        assert_eq!(matched(tx, "new"), None);
        let track_rows: i64 = tx.query_row(
            "SELECT COUNT(*) FROM local_track_external_identities WHERE local_track_id = 'track'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            track_rows, 0,
            "the automatic row on the dropped release goes"
        );

        settle_followed_match(tx, "new-2", "old-2", 1.0)?;
        assert_eq!(flag(tx, "old-2"), None);
        assert_eq!(matched(tx, "old-2").as_deref(), Some("manual rel-1"));
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .unwrap();
}

/// Saving a release document does not scan or prune unrelated expired
/// metadata snapshots synchronously; the daily retention sweep handles them.
#[test]
fn save_release_leaves_expired_snapshots_for_retention() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("save-release-no-prune").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_800_000_000_000,
    ));
    let store = SqliteIdentifyStore::new(db.clone(), clock.clone());

    let expired = Release {
        id: "rel-expired".to_owned(),
        title: "Expired".to_owned(),
        ..Release::default()
    };
    store.save_release(&expired, Lane::Background).unwrap();

    clock.advance((RELEASE_FRESH_SECS as i64 + 60) * 1000);

    let fresh = Release {
        id: "rel-fresh".to_owned(),
        title: "Fresh".to_owned(),
        ..Release::default()
    };
    store.save_release(&fresh, Lane::Background).unwrap();

    let entity_ids: Vec<String> = db
        .read_blocking("test.snapshots", |conn| {
            let mut stmt = conn.prepare(
                "SELECT entity_id FROM library_management_metadata_snapshots ORDER BY entity_id",
            )?;
            let rows = stmt
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok::<_, droppedneedle_kernel::db::DbError>(rows)
        })
        .unwrap();
    assert_eq!(entity_ids, vec!["rel-expired", "rel-fresh"]);
}
