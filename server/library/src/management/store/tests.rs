use super::*;
use droppedneedle_kernel::db::{Db, DbError, Lane};

#[test]
fn load_overrides_for_albums_matches_planner_overrides_byte_for_byte() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("mgmt-overrides-parity").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();

    db.write_blocking(Lane::Foreground, "test.seed_overrides", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES
                 ('al1', 'r1', 'g1', 'Album 1', 'album 1', 'ar1', 'automatic', 1, 1),
                 ('al2', 'r1', 'g2', 'Album 2', 'album 2', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, ingest_source, imported_at,
               membership_source, availability)
               VALUES
                 ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 10, 1, 'sr1', 'S1', 's1',
                  'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic', 'indexed'),
                 ('t2', 'al1', 'r1', '/m/2.flac', '2.flac', 'h2', 10, 1, 'sr2', 'S2', 's2',
                  'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic', 'missing'),
                 ('t3', 'al2', 'r1', '/m/3.flac', '3.flac', 'h3', 10, 1, 'sr3', 'S3', 's3',
                  'Album 2', 'album 2', 'flac', 'scan', 1, 'automatic', 'indexed');
             INSERT INTO library_management_overrides
               (id, subject_kind, local_album_id, local_track_id, field_name, value_json,
                mode, reason, subject_revision, row_revision, created_at, updated_at)
               VALUES
                 ('ov-a2', 'album', 'al1', NULL, 'genre', '[\"Shoegaze\",\"Dream Pop\"]',
                  'replace', 'tag_editor', 1, 3, 10, 10),
                 ('ov-a1', 'album', 'al1', NULL, 'year', '\"1994\"',
                  'preserve', 'tag_editor', 1, 2, 10, 10),
                 ('ov-t1', 'track', NULL, 't1', 'title', '\"Override Title\"',
                  'replace', 'tag_editor', 1, 5, 10, 10),
                 ('ov-t2', 'track', NULL, 't2', 'genre', '[]',
                  'clear', 'tag_editor', 1, 7, 10, 10);",
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    db.read_blocking("test.compare_overrides", |conn| {
        let album_ids = vec!["al1".to_owned(), "al2".to_owned(), "al1".to_owned()];
        let track_ids = vec![
            "t1".to_owned(),
            "t2".to_owned(),
            "t3".to_owned(),
            "t1".to_owned(),
        ];
        let batch = load_overrides_for_albums(conn, &album_ids, &track_ids)?;
        for (album_id, track_id) in [("al1", "t1"), ("al1", "t2"), ("al2", "t3")] {
            let single = super::super::planner::overrides(conn, album_id, track_id)?;
            let batched = batch.for_track(album_id, track_id);
            assert_eq!(
                batched.fields, single.fields,
                "{album_id}/{track_id} fields"
            );
            assert_eq!(
                batched.revision, single.revision,
                "{album_id}/{track_id} revision"
            );
            assert_eq!(
                batch.revision_for(album_id, track_id),
                single.revision,
                "{album_id}/{track_id} revision_for"
            );
        }
        Ok::<_, DbError>(())
    })
    .unwrap();
}
