use super::helpers::*;

// ---------------------------------------------------------------------------
// A track retagged and renamed keeps what people made of it.
// ---------------------------------------------------------------------------

/// Retag `album/NN.flac` to the album `title`, with or without its
/// MusicBrainz ids, and when `rename` give it a new name in its folder.
/// Returns where it is now.
fn retag_outside(music: &Path, number: usize, title: &str, keep_ids: bool, rename: bool) -> String {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let from = format!("album/{number:02}.flac");
    let mut edits = vec![TagEdit::verbatim(TagField::Album, vec![title.to_owned()])];
    if !keep_ids {
        edits.extend(
            [
                TagField::MusicBrainzReleaseId,
                TagField::MusicBrainzReleaseGroupId,
                TagField::MusicBrainzReleaseTrackId,
                TagField::MusicBrainzRecordingId,
            ]
            .map(|field| TagEdit::verbatim(field, Vec::new())),
        );
    }
    save_tags(&music.join(&from), &edits).expect("retagged outside the app");
    if !rename {
        return from;
    }
    let to = format!("album/{number:02} renamed.flac");
    std::fs::rename(music.join(&from), music.join(&to)).expect("renamed outside the app");
    to
}

/// The old row's own record: id, path, availability, when it went
/// missing, and its management and identity rows.
type OldRow = (String, String, String, Option<f64>, i64);

fn old_row(db: &rusqlite::Connection, track: &str) -> OldRow {
    db.query_row(
        "SELECT id, relative_path, availability, missing_at, \
         (SELECT COUNT(*) FROM library_track_management_state s WHERE s.local_track_id = t.id) \
         + (SELECT COUNT(*) FROM local_track_external_identities i WHERE i.local_track_id = t.id) \
         FROM local_tracks t WHERE id = ?1",
        [track],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )
    .expect("old row reads")
}

/// An album whose edition a person chose is retagged to a new name with
/// its release ids removed: three files in place, two also renamed. The
/// scan after next joins the album and the app places the new files on
/// the edition; then what people made on each old track is on the track
/// that took its place: plays, stars (a star a person already had on the
/// new track keeps its date, the old one goes), a playlist entry,
/// bookmarks (the later of two stays), played marks (two merge, the later
/// of each time kept), a saved queue in its order and at its place, and
/// track overrides (the new track's own for a field wins).
/// The old rows keep their ids, paths, the day they went missing and
/// their records, and one audit row tells it, with every row it deleted.
/// An album marked played or unplayed afterwards leaves the old rows
/// alone. A second scan moves nothing more; a star and a playlist entry a
/// stale client writes against an old id move at the next scan's end.
#[tokio::test]
async fn a_retagged_and_renamed_album_keeps_what_people_made() {
    let (scratch, library, music, album, tracks) = album_at_rest("lib-continue-chosen", 5).await;
    let db = scratch_db(&scratch);
    db.execute_batch(&format!(
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
         ('curator', 'Curator', 'admin', 0), \
         ('listener', 'Listener', 'user', 0); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
         selected_at, row_revision) VALUES ('{album}', 'musicbrainz', 'rg-1', '{REL_1}', \
         'manual', 'curator', 1234500, 7);"
    ))
    .expect("edition chosen");
    queue_remap_row(&library, &album, "place_only");
    remap_once(
        &library,
        &scratch.identify,
        fitting_release(&library, &album),
    )
    .await;
    for track in &tracks {
        assert_eq!(placement(&db, track).0.as_deref(), Some(REL_1), "placed");
    }
    let (o3, o4, o5) = (&tracks[2], &tracks[3], &tracks[4]);
    db.execute_batch(&format!(
        "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         track_name, artist_name, played_at) VALUES \
         ('p1', 'curator', '{o4}', '{album}', 'Four', 'A', 1767225600000), \
         ('p2', 'curator', '{o4}', '{album}', 'Four', 'A', 1767312000000); \
         INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1), ('curator', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES \
         ('curator', 'track', '{o4}', 10000), ('listener', 'track', '{o4}', 11000); \
         INSERT INTO catalog_user_favorite_names (user_id, item_kind, item_id, display_name) \
         VALUES ('curator', 'track', '{o4}', 'Four'), ('listener', 'track', '{o4}', 'Four'); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at) VALUES ('list', 'List', 0, 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, track_source_id, library_file_id, source_type, created_at) \
         VALUES ('entry', 'list', 0, 'Five', 'A', 'B', '{album}', '{o5}', '{o5}', 'local', 0); \
         INSERT INTO compat_bookmarks (user_id, file_id, position_ms, comment, created_at, \
         changed_at) VALUES ('curator', '{o4}', 1000, 'mine', 1, 1), \
         ('listener', '{o4}', 2000, 'later', 1, 30); \
         INSERT INTO compat_play_queues (user_id, current_index, position_ms, updated_at) \
         VALUES ('curator', 1, 500, 1); \
         INSERT INTO compat_play_queue_items (user_id, item_index, file_id) VALUES \
         ('curator', 0, '{o3}'), ('curator', 1, '{o4}'), ('curator', 2, '{o5}'); \
         INSERT INTO library_management_overrides (id, subject_kind, local_track_id, \
         field_name, value_json, mode, subject_revision, created_at, updated_at) VALUES \
         ('ov-title', 'track', '{o4}', 'title', '\"Mine\"', 'replace', 1, 1000, 1000), \
         ('ov-old', 'track', '{o5}', 'comment', '\"Old\"', 'replace', 1, 1, 1); \
         INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_played_at, \
         marked_unplayed_at) VALUES ('curator', '{o4}', 100, NULL), ('listener', '{o4}', 10, 5);"
    ))
    .expect("people made things");

    for number in 1..=3 {
        retag_outside(&music, number, "Renamed", false, false);
    }
    let renamed: Vec<String> = (4..=5)
        .map(|number| retag_outside(&music, number, "Renamed", false, true))
        .collect();
    rescan(&library).await;
    rescan(&library).await;
    let (n4, n5) = (
        indexed_at(&library, &renamed[0]),
        indexed_at(&library, &renamed[1]),
    );
    let joined = album_row(&db, &n4);
    for track in [o4, o5, &n5] {
        assert_eq!(album_row(&db, track), joined, "the album is joined");
    }
    assert_eq!(choice_row(&db, &joined).0, "manual");
    assert_eq!(continuations(&db), 0, "unplaced files carry nothing");
    db.execute_batch(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES \
         ('listener', 'track', '{n4}', 99); \
         INSERT INTO compat_bookmarks (user_id, file_id, position_ms, comment, created_at, \
         changed_at) VALUES ('listener', '{n4}', 3000, 'earlier', 1, 20); \
         INSERT INTO library_management_overrides (id, subject_kind, local_track_id, \
         field_name, value_json, mode, subject_revision, created_at, updated_at) VALUES \
         ('ov-new', 'track', '{n5}', 'comment', '\"New\"', 'replace', 1, 1, 1); \
         INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_played_at, \
         marked_unplayed_at) VALUES ('listener', '{n4}', 60, NULL);"
    ))
    .expect("the listener starred, bookmarked and marked the new track");
    let records = [old_row(&db, o4), old_row(&db, o5)];
    remap_once(
        &library,
        &scratch.identify,
        fitting_release(&library, &joined),
    )
    .await;

    for track in [&n4, &n5] {
        assert_eq!(placement(&db, track).0.as_deref(), Some(REL_1), "placed");
    }
    assert_eq!(holdings(&db, &n4), [2, 2, 0, 2, 1, 1]);
    assert_eq!(holdings(&db, &n5), [0, 0, 1, 0, 1, 1]);
    assert_eq!(holdings(&db, o4), [0; 6]);
    assert_eq!(
        holdings(&db, o5),
        [0, 0, 0, 0, 0, 1],
        "the losing override stays"
    );
    assert_eq!(
        holdings(&db, o3)[4],
        1,
        "a track kept in place keeps its own"
    );
    let stars: Vec<(String, f64, Option<String>)> = db
        .prepare(
            "SELECT f.user_id, f.created_at, n.display_name FROM catalog_user_favorites f \
             LEFT JOIN catalog_user_favorite_names n ON n.user_id = f.user_id \
             AND n.item_kind = f.item_kind AND n.item_id = f.item_id \
             WHERE f.item_id = ?1 ORDER BY f.user_id",
        )
        .expect("prepare")
        .query_map([&n4], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("stars")
        .collect::<Result<_, _>>()
        .expect("stars read");
    assert_eq!(
        stars,
        vec![
            ("curator".to_owned(), 10000.0, Some("Four".to_owned())),
            ("listener".to_owned(), 99.0, Some("Four".to_owned()))
        ]
    );
    let bookmarks: Vec<(String, String)> = db
        .prepare("SELECT user_id, comment FROM compat_bookmarks ORDER BY user_id")
        .expect("prepare")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("bookmarks")
        .collect::<Result<_, _>>()
        .expect("bookmarks read");
    assert_eq!(
        bookmarks,
        vec![
            ("curator".to_owned(), "mine".to_owned()),
            ("listener".to_owned(), "later".to_owned())
        ]
    );
    let marks: Vec<(String, String, Option<i64>, Option<i64>)> = db
        .prepare(
            "SELECT user_id, local_track_id, marked_played_at, marked_unplayed_at \
             FROM catalog_user_play_marks ORDER BY user_id",
        )
        .expect("prepare")
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("marks")
        .collect::<Result<_, _>>()
        .expect("marks read");
    assert_eq!(
        marks,
        vec![
            ("curator".to_owned(), n4.clone(), Some(100), None),
            ("listener".to_owned(), n4.clone(), Some(60), Some(5))
        ],
        "marks on both rows merge, the later of each time kept"
    );
    let queue: Vec<String> = db
        .prepare("SELECT file_id FROM compat_play_queue_items ORDER BY item_index")
        .expect("prepare")
        .query_map([], |row| row.get(0))
        .expect("queue")
        .collect::<Result<_, _>>()
        .expect("queue read");
    assert_eq!(queue, vec![o3.clone(), n4.clone(), n5.clone()]);
    let current: i64 = db
        .query_row("SELECT current_index FROM compat_play_queues", [], |row| {
            row.get(0)
        })
        .expect("queue index");
    assert_eq!(current, 1);
    let comment: String = db
        .query_row(
            "SELECT value_json FROM library_management_overrides WHERE local_track_id = ?1",
            [&n5],
            |row| row.get(0),
        )
        .expect("override");
    assert_eq!(comment, "\"New\"");
    assert_eq!(
        [old_row(&db, o4), old_row(&db, o5)],
        records,
        "the old rows keep their ids, paths, days and records"
    );
    assert_eq!(continuations(&db), 1);
    let audit: String = db
        .query_row(
            "SELECT after_json FROM library_catalog_actions WHERE action_kind = 'continue_tracks'",
            [],
            |row| row.get(0),
        )
        .expect("audit row");
    let audit: Value = serde_json::from_str(&audit).expect("audit json");
    assert_eq!(audit["new_pairs"], json!(2), "{audit}");
    let pair = audit["pairs"]
        .as_array()
        .expect("pairs")
        .iter()
        .find(|pair| pair["old_track_id"] == json!(o4))
        .expect("pair of track four")
        .clone();
    assert_eq!(pair["new_track_id"], json!(n4), "{audit}");
    assert_eq!(
        pair["moved"]["play_history_ids"],
        json!(["p1", "p2"]),
        "{audit}"
    );
    assert_eq!(
        pair["deleted"]["stars"][0]["created_at"],
        json!(11.0),
        "{audit}"
    );
    assert_eq!(
        pair["deleted"]["stars"][0]["display_name"],
        json!("Four"),
        "{audit}"
    );
    assert_eq!(
        pair["deleted"]["bookmarks"][0]["comment"],
        json!("earlier"),
        "{audit}"
    );
    assert_eq!(
        pair["moved"]["star_names_copied"],
        json!([{"user_id": "listener", "display_name": "Four"}]),
        "{audit}"
    );
    assert_eq!(
        pair["moved"]["overrides"],
        json!([{"id": "ov-title", "updated_at": 1.0, "row_revision": 1}]),
        "{audit}"
    );
    assert_eq!(
        pair["moved"]["play_mark_user_ids"],
        json!(["curator"]),
        "{audit}"
    );
    assert_eq!(
        pair["moved"]["play_marks_merged_into"],
        json!([{"user_id": "listener", "local_track_id": n4, "marked_played_at": 60,
                "marked_unplayed_at": null}]),
        "{audit}"
    );
    assert_eq!(
        pair["deleted"]["play_marks"],
        json!([{"user_id": "listener", "local_track_id": o4, "marked_played_at": 10,
                "marked_unplayed_at": 5}]),
        "{audit}"
    );
    assert_eq!(
        audit["moved"]["catalog_user_play_marks"],
        json!(2),
        "{audit}"
    );

    let titles: Vec<String> = db
        .prepare(
            "SELECT title FROM local_tracks WHERE id IN (?1, ?2) \
             ORDER BY disc_number, track_number",
        )
        .expect("prepare")
        .query_map([&n4, &n5], |row| row.get(0))
        .expect("titles")
        .collect::<Result<_, _>>()
        .expect("titles read");
    // Newest first: the move, then the scan's join of the retagged half
    // and its first half left as it was.
    let history = album_history(&library, &joined, "listener");
    assert_eq!(
        history["items"][0],
        json!({"kind": "tracks_continued", "at": history["items"][0]["at"], "by": null,
               "track_count": 2, "track_titles": titles, "other_album_title": null,
               "undo_id": null}),
        "{history}"
    );
    assert_eq!(
        history_kinds(&history),
        ["tracks_continued", "retag_joined", "retag_half_left_alone"],
        "{history}"
    );
    assert!(history["items"][0]["at"].as_i64().is_some(), "{history}");
    let sent = history.to_string();
    for private in [
        "curator", "listener", "Curator", "Listener", "mine", "later", "earlier", "p1", o4, o5,
        &n4, &n5, &album, &joined,
    ] {
        assert!(!sent.contains(private), "{private} in {sent}");
    }

    // An album, or an album artist, marked from a player app marks the
    // tracks that answer for it, never an old row that continued into one.
    let path = scratch.join("app.db");
    let marks = PlayMarkStore::new(CollectionsDb::new(
        droppedneedle_kernel::db::Db::open_for_tests(&path).expect("database opens"),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ));
    let artist: String = db
        .query_row(
            "SELECT album_artist_id FROM local_albums WHERE id = ?1",
            [&joined],
            |row| row.get(0),
        )
        .expect("the album's artist");
    for scope in [MarkScope::Album(&joined), MarkScope::AlbumArtist(&artist)] {
        marks
            .mark("listener", scope, false)
            .await
            .expect("the scope is marked");
        let on_old_rows: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM catalog_user_play_marks WHERE local_track_id IN (?1, ?2)",
                [o4, o5],
                |row| row.get(0),
            )
            .expect("marks count");
        assert_eq!(on_old_rows, 0, "a mark skips the continued rows");
    }

    rescan(&library).await;
    assert_eq!(continuations(&db), 1, "a second scan moves nothing");

    db.execute_batch(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('stale', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES \
         ('stale', 'track', '{o5}', 5); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, track_source_id, library_file_id, source_type, created_at) \
         VALUES ('late', 'list', 1, 'Five', 'A', 'B', '{o5}', '{o5}', 'local', 0);"
    ))
    .expect("a stale client wrote against an old id");
    rescan(&library).await;
    assert_eq!(holdings(&db, o5)[..3], [0, 0, 0]);
    assert_eq!(holdings(&db, &n5)[1..3], [1, 2]);
    assert_eq!(
        history_kinds(&album_history(&library, &joined, "listener")),
        ["tracks_continued", "retag_joined", "retag_half_left_alone"],
        "a sweep adds no entry"
    );
}

/// A track nobody played but people rated continues into the track that
/// took its place with its ratings: a rating the user already gave the
/// new track stays, the old one goes, and the audit row lists both.
#[tokio::test]
async fn a_rated_track_continues_with_its_ratings() {
    let (scratch, library, music, album, tracks) = album_at_rest("lib-continue-rated", 3).await;
    let db = scratch_db(&scratch);
    db.execute_batch(&format!(
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
         ('curator', 'Curator', 'admin', 0), \
         ('listener', 'Listener', 'user', 0); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
         selected_at, row_revision) VALUES ('{album}', 'musicbrainz', 'rg-1', '{REL_1}', \
         'manual', 'curator', 1234500, 7);"
    ))
    .expect("edition chosen");
    queue_remap_row(&library, &album, "place_only");
    remap_once(
        &library,
        &scratch.identify,
        fitting_release(&library, &album),
    )
    .await;
    let old = &tracks[2];
    db.execute_batch(&format!(
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
         VALUES ('listener', 'track', '{old}', 4, 1000), ('curator', 'track', '{old}', 2, 2000);"
    ))
    .expect("rated");

    for number in 1..=2 {
        retag_outside(&music, number, "Renamed", false, false);
    }
    let renamed = retag_outside(&music, 3, "Renamed", false, true);
    rescan(&library).await;
    rescan(&library).await;
    let new = indexed_at(&library, &renamed);
    let joined = album_row(&db, &new);
    assert_eq!(album_row(&db, old), joined, "the album is joined");
    db.execute(
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
         VALUES ('curator', 'track', ?1, 5, 3000)",
        [&new],
    )
    .expect("the curator rated the new track");
    remap_once(
        &library,
        &scratch.identify,
        fitting_release(&library, &joined),
    )
    .await;

    let ratings = |track: &str| -> Vec<(String, i64, i64)> {
        db.prepare(
            "SELECT user_id, rating, rated_at FROM catalog_user_ratings \
             WHERE item_kind = 'track' AND item_id = ?1 ORDER BY user_id",
        )
        .expect("prepare")
        .query_map([track], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("ratings")
        .collect::<Result<_, _>>()
        .expect("ratings read")
    };
    assert_eq!(
        ratings(&new),
        vec![
            ("curator".to_owned(), 5, 3000),
            ("listener".to_owned(), 4, 1000)
        ]
    );
    assert!(ratings(old).is_empty());
    let audit: String = db
        .query_row(
            "SELECT after_json FROM library_catalog_actions WHERE action_kind = 'continue_tracks'",
            [],
            |row| row.get(0),
        )
        .expect("audit row");
    let audit: Value = serde_json::from_str(&audit).expect("audit json");
    let pair = audit["pairs"]
        .as_array()
        .expect("pairs")
        .iter()
        .find(|pair| pair["old_track_id"] == json!(old))
        .expect("pair of the rated track")
        .clone();
    assert_eq!(pair["new_track_id"], json!(new), "{audit}");
    assert_eq!(
        pair["moved"]["rating_user_ids"],
        json!(["listener"]),
        "{audit}"
    );
    assert_eq!(
        pair["deleted"]["ratings"],
        json!([{"user_id": "curator", "rating": 2, "rated_at": 2000}]),
        "{audit}"
    );
    assert_eq!(audit["moved"]["catalog_user_ratings"], json!(2), "{audit}");
}

fn history_kinds(history: &Value) -> Vec<String> {
    history["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["kind"].as_str().expect("kind").to_owned())
        .collect()
}

/// An album the app chose by itself, retagged to a new name with its
/// release kept and renamed: the new files land beside the old ones, one
/// identification pass maps them, and their history is on them without
/// another scan.
#[tokio::test]
async fn an_automatic_album_retagged_and_renamed_keeps_its_history() {
    let (scratch, library, music, album, old) = album_at_rest("lib-continue-automatic", 3).await;
    let db = scratch_db(&scratch);
    let providers = &scratch.identify;
    providers.set_recall(fitting_release(&library, &album));
    while library.identification.identify_tick().await > 0 {}
    assert_eq!(choice_row(&db, &album).0, "automatic");
    assert_eq!(placement(&db, &old[0]).0.as_deref(), Some(REL_1));
    db.execute_batch(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'track', '{}', 1);",
        old[0]
    ))
    .expect("starred");

    let renamed: Vec<String> = (1..=3)
        .map(|number| retag_outside(&music, number, "Renamed", true, true))
        .collect();
    rescan(&library).await;
    let new = indexed_at(&library, &renamed[0]);
    assert_eq!(
        library.scan_store.album_for_track(&new).unwrap().as_deref(),
        Some(album.as_str())
    );
    assert_eq!(
        holdings(&db, &new)[1],
        0,
        "nothing before the files are mapped"
    );
    providers.set_recall(fitting_release(&library, &album));
    library.identification.identify_tick().await;
    assert_eq!(holdings(&db, &new)[1], 1);
    assert_eq!(holdings(&db, &old[0])[1], 0);
}

/// An album whose `count` tracks the app identified by itself, the first
/// starred, retagged outside the app to a new name with its MusicBrainz
/// ids removed and renamed, and scanned: the new files make an album row
/// of their own. Returns the scratch folder, the library, the old album
/// and its rows, and the new album and its rows.
async fn retagged_without_ids(
    tag: &str,
) -> (
    Scratch,
    LibrarySetup,
    String,
    Vec<String>,
    String,
    Vec<String>,
) {
    let (scratch, library, music, album, old) = album_at_rest(tag, 3).await;
    let db = scratch_db(&scratch);
    scratch
        .identify
        .set_recall(fitting_release(&library, &album));
    while library.identification.identify_tick().await > 0 {}
    db.execute_batch(&format!(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator', 'Curator', 'admin', 0); \
         INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'track', '{}', 1);",
        old[0]
    ))
    .expect("starred");
    let renamed: Vec<String> = (1..=3)
        .map(|number| retag_outside(&music, number, "Renamed", false, true))
        .collect();
    rescan(&library).await;
    let new: Vec<String> = renamed
        .iter()
        .map(|path| indexed_at(&library, path))
        .collect();
    let own_row = library
        .scan_store
        .album_for_track(&new[0])
        .unwrap()
        .expect("album");
    assert_ne!(own_row, album, "an album row of its own");
    (scratch, library, album, old, own_row, new)
}

/// The new album identified as a best guess, or as another edition, is
/// not joined to the album it replaced. A person approving the guess, or
/// choosing the old album's edition for it, joins them in that request,
/// and so does the app placing the files on an edition a person chose.
/// The old album's "leave unmanaged" goes, as the new album holds a
/// person's match.
#[tokio::test]
async fn a_persons_match_joins_an_album_retagged_without_its_ids() {
    use droppedneedle_library::identify::models::{
        CandidateEvidence, EvidenceClass, TrackEvidence,
    };

    // A best guess, approved.
    let (scratch, library, album, old, own_row, new) =
        retagged_without_ids("lib-join-approve").await;
    let db = scratch_db(&scratch);
    let providers = &scratch.identify;
    let mut tied = fitting_release(&library, &own_row);
    let mut sibling = tied.releases[0].clone();
    sibling.id = REL_2.to_owned();
    sibling.release_group_id = "rg-2".to_owned();
    tied.releases.push(sibling);
    providers.set_recall(tied);
    library.identification.identify_tick().await;
    assert!(match_state(&db, &own_row).is_some(), "a best guess");
    assert_eq!(retired_into(&db, &album), None);
    exclude_by_hand(&db, &album);
    let key = format!("rg-1:{REL_1}");
    droppedneedle_library::test_support::file_review(
        &library.identify_store,
        "rev-join",
        &own_row,
        "EDITION_UNCERTAIN",
        vec![CandidateEvidence {
            candidate_key: key.clone(),
            release_group_mbid: "rg-1".to_owned(),
            release_mbid: Some(REL_1.to_owned()),
            album_title: "Renamed".to_owned(),
            album_artist_name: String::new(),
            track_evidence: new
                .iter()
                .enumerate()
                .map(|(index, track)| TrackEvidence {
                    local_track_id: track.clone(),
                    classification: EvidenceClass::Supported,
                    evidence_kinds: Vec::new(),
                    recording_mbid: Some(format!("rec-{}", index + 1)),
                    release_track_mbid: Some(format!("rt-{}", index + 1)),
                    diff: None,
                })
                .collect(),
            score: 1.0,
            reason_code: "EDITION_UNCERTAIN".to_owned(),
            distance: 0.0,
            penalties: Vec::new(),
            release_date: None,
            country: None,
            media_formats: Vec::new(),
            disambiguation: None,
            total_tracks: None,
        }],
    )
    .unwrap();
    approve(&library, "rev-join", &key);
    assert_eq!(retired_into(&db, &album), Some(own_row.clone()));
    assert_eq!(
        (holdings(&db, &old[0])[1], holdings(&db, &new[0])[1]),
        (0, 1)
    );
    let held: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_management_exclusions \
             WHERE local_album_id IN (?1, ?2)",
            [&album, &own_row],
            |row| row.get(0),
        )
        .expect("exclusions read");
    assert_eq!(held, 0, "the new album's person's match stands");

    // Another edition, then the old album's edition chosen for it.
    let (scratch, library, album, old, own_row, new) =
        retagged_without_ids("lib-join-choose").await;
    let db = scratch_db(&scratch);
    let providers = &scratch.identify;
    let mut both = fitting_release(&library, &own_row);
    let mut sibling = both.releases[0].clone();
    sibling.id = REL_2.to_owned();
    sibling.release_group_id = "rg-2".to_owned();
    providers.set_recall(RecallResult {
        releases: vec![sibling.clone()],
        ..RecallResult::default()
    });
    library.identification.identify_tick().await;
    let (source, release, ..) = choice_row(&db, &own_row);
    assert_eq!(
        (source.as_str(), release.as_deref()),
        ("automatic", Some(REL_2))
    );
    assert_eq!(retired_into(&db, &album), None);
    both.releases.push(sibling);
    providers.set_recall(both);
    crate::common::library::operations(&library)
        .choose_edition(
            &own_row,
            REL_1,
            shown_revision(&library, &own_row),
            Some("curator"),
            false,
        )
        .await
        .expect("edition chosen");
    assert_eq!(retired_into(&db, &album), Some(own_row.clone()));
    assert_eq!(
        (holdings(&db, &old[0])[1], holdings(&db, &new[0])[1]),
        (0, 1)
    );

    // A person's edition placed on the files later.
    let (scratch, library, album, old, own_row, new) = retagged_without_ids("lib-join-remap").await;
    let db = scratch_db(&scratch);
    db.execute_batch(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
         selected_at) VALUES ('{own_row}', 'musicbrainz', 'rg-1', '{REL_1}', 'manual', \
         'curator', 1);"
    ))
    .expect("edition chosen");
    queue_remap_row(&library, &own_row, "place_only");
    assert_eq!(retired_into(&db, &album), None);
    remap_once(
        &library,
        &scratch.identify,
        fitting_release(&library, &own_row),
    )
    .await;
    assert_eq!(retired_into(&db, &album), Some(own_row));
    assert_eq!(
        (holdings(&db, &old[0])[1], holdings(&db, &new[0])[1]),
        (0, 1)
    );
}

/// An album the app identified and wrote by itself, retagged outside the
/// app to a new name with its MusicBrainz ids removed and renamed in one
/// go: the files come back as a new album, and the identification pass
/// that matches it to the same edition joins the two. The new album keeps
/// its id and name, the old one opens it, its rows sit on it missing as
/// they were, and what people made moves to the new tracks with no second
/// scan. Automatic management then finds the files changed outside the
/// app and writes nothing.
#[tokio::test]
async fn an_automatic_album_retagged_without_its_ids_is_joined_at_the_seal() {
    let managed = ManagedLibrary::start("lib-join-seal", |_| {}).await;
    let (album, old) = managed.add_album("first", 2).await;
    let db = managed.db();
    db.execute_batch(&format!(
        "UPDATE local_album_external_identities SET decision_source = 'automatic', \
         selected_by_user_id = NULL WHERE local_album_id = '{album}'; \
         UPDATE local_track_external_identities SET decision_source = 'automatic' \
         WHERE local_track_id IN ('{}', '{}');",
        old[0], old[1]
    ))
    .expect("the app's own match");
    managed.activate().await;
    managed.look(&album).await;
    rescan(&managed.library).await;
    managed.worker_looks().await;
    assert!(
        managed.recorded(&old[0]).is_some(),
        "the app wrote the files"
    );
    db.execute_batch(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         track_name, artist_name, played_at) VALUES ('p1', 'listener', '{o1}', '{album}', \
         'T', 'A', 1767225600000); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'track', '{o1}', 1), ('listener', 'album', '{album}', 1); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at) \
         VALUES ('list', 'List', 0, 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, track_source_id, library_file_id, source_type, created_at) \
         VALUES ('entry', 'list', 0, 'T', 'A', 'B', '{album}', '{o2}', '{o2}', 'local', 0);",
        o1 = old[0],
        o2 = old[1]
    ))
    .expect("a listener's history");

    let new = managed.retag_without_ids(&old).await;
    let own_row = managed.album_of(&new[0]);
    assert_ne!(own_row, album, "an album row of its own");
    let gone: Vec<_> = old.iter().map(|track| where_gone(&db, track)).collect();
    let bytes: Vec<String> = new
        .iter()
        .map(|track| file_sha256(&managed.path(track)))
        .collect();
    managed.identify_as(&own_row, &album).await;

    assert_eq!(retired_into(&db, &album), Some(own_row.clone()));
    let title: String = db
        .query_row(
            "SELECT title FROM local_albums WHERE id = ?1",
            [&own_row],
            |row| row.get(0),
        )
        .expect("album");
    assert_eq!(title, "Retagged");
    let opens: String = db
        .query_row(
            "SELECT local_album_id FROM local_album_aliases WHERE alias = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("the old id is an alias");
    assert_eq!(opens, own_row);
    for (track, was) in old.iter().zip(&gone) {
        assert_eq!(managed.album_of(track), own_row);
        assert_eq!(&where_gone(&db, track), was, "kept as it was");
    }
    assert_eq!(holdings(&db, &new[0])[..2], [1, 1]);
    assert_eq!(holdings(&db, &new[1])[2], 1);
    assert_eq!(holdings(&db, &old[0])[..2], [0, 0]);
    let album_star: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_favorites WHERE item_kind = 'album' \
             AND item_id = ?1",
            [&own_row],
            |row| row.get(0),
        )
        .expect("stars read");
    assert_eq!(album_star, 1);
    let joins: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_catalog_actions WHERE action_kind = 'merge_album' \
             AND reason_code = 'RETAG_JOINED_SAME_RELEASE'",
            [],
            |row| row.get(0),
        )
        .expect("actions read");
    assert_eq!((joins, continuations(&db)), (1, 1));
    let waiting: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = ?1 \
             AND state IN ('queued', 'running', 'deferred')",
            [&own_row],
            |row| row.get(0),
        )
        .expect("jobs read");
    assert_eq!(waiting, 0, "not offered again");

    managed.look(&own_row).await;
    assert_eq!(managed.mark(&own_row).as_deref(), Some("files_changed"));
    let after: Vec<String> = new
        .iter()
        .map(|track| file_sha256(&managed.path(track)))
        .collect();
    assert_eq!(after, bytes, "nothing written");

    rescan(&managed.library).await;
    let actions = |kind: &str| -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM library_catalog_actions WHERE action_kind = ?1",
            [kind],
            |row| row.get(0),
        )
        .expect("actions read")
    };
    assert_eq!(
        (actions("merge_album"), actions("continue_tracks")),
        (1, 1),
        "a second scan writes nothing more"
    );
}

/// An album the app wrote, retagged and renamed outside it in a pass that
/// also moves a file out of the folder for a while: the scan holds the
/// folder back, so the old rows stay and nothing can tell the new album
/// replaced them. Automatic management writes none of the new files and
/// says why. The next scan finds the folder as expected and marks the old
/// rows missing: at its end the new albums, matched to the old albums'
/// editions, are left unmanaged as the person's retag. The join waits a
/// scan, and so does the hold. The scan after joins the old albums into the
/// new ones (one of them lost an extra file in the retag), the hold lifts,
/// and the new albums stay unmanaged.
#[tokio::test]
async fn new_files_wait_while_a_scan_holds_their_folder_back() {
    let managed = ManagedLibrary::start("lib-held-scope", |_| {}).await;
    let (album, old) = managed.add_album("first", 2).await;
    let (album_two, old_two) = managed.add_album("second", 3).await;
    let (_, others) = managed.add_album("third", 11).await;
    let db = managed.db();
    for (id, tracks) in [(&album, &old), (&album_two, &old_two)] {
        db.execute(
            "UPDATE local_album_external_identities SET decision_source = 'automatic', \
             selected_by_user_id = NULL WHERE local_album_id = ?1",
            rusqlite::params![id],
        )
        .expect("the app's own match");
        for track in tracks.iter() {
            db.execute(
                "UPDATE local_track_external_identities SET decision_source = 'automatic' \
                 WHERE local_track_id = ?1",
                [track],
            )
            .expect("the app's own match");
        }
    }
    managed.activate().await;
    managed.look(&album).await;
    managed.look(&album_two).await;
    rescan(&managed.library).await;
    managed.worker_looks().await;
    assert!(
        managed.recorded(&old[0]).is_some(),
        "the app wrote the files"
    );
    assert!(managed.recorded(&old_two[0]).is_some());

    // One pass of a tagger: both albums retagged and renamed, the second
    // one's extra file deleted, and another album's files still away.
    let paths = managed.retag_into(&old, "Retagged", "new");
    let paths_two = managed.retag_into(&old_two[..2], "Retagged Two", "new-two");
    std::fs::remove_file(managed.path(&old_two[2])).expect("extra deleted");
    let away = managed.scratch.to_path_buf().join("away");
    std::fs::create_dir_all(&away).expect("away");
    let moved: Vec<(PathBuf, PathBuf)> = others
        .iter()
        .enumerate()
        .map(|(index, track)| (managed.path(track), away.join(format!("{index}.flac"))))
        .collect();
    for (from, to) in &moved {
        std::fs::rename(from, to).expect("moved away");
    }
    rescan(&managed.library).await;
    assert!(managed.latest_scan_held_back(), "16 gone of 20");
    let indexed = |album: &str| {
        db.query_row(
            "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = ?1 \
             AND availability = 'indexed'",
            [album],
            |row| row.get::<_, i64>(0),
        )
        .expect("rows read")
    };
    assert_eq!(indexed(&album), 2, "nothing marked missing");
    let new: Vec<String> = paths
        .iter()
        .map(|path| indexed_at(&managed.library, path))
        .collect();
    let new_two: Vec<String> = paths_two
        .iter()
        .map(|path| indexed_at(&managed.library, path))
        .collect();
    let own_row = managed.album_of(&new[0]);
    let own_row_two = managed.album_of(&new_two[0]);
    assert_ne!(own_row, album);
    let defer_two = |not_before: i64| {
        db.execute(
            "UPDATE library_identify_jobs SET not_before_at = ?2 WHERE local_album_id = ?1 \
             AND state IN ('queued', 'deferred')",
            rusqlite::params![own_row_two, not_before],
        )
        .expect("job deferred")
    };
    defer_two(i64::MAX);
    managed.identify_as(&own_row, &album).await;
    defer_two(0);
    managed.identify_as(&own_row_two, &album_two).await;
    assert_eq!(retired_into(&db, &album), None, "the old rows still stand");
    let bytes = |tracks: &[String]| -> Vec<String> {
        tracks
            .iter()
            .map(|track| file_sha256(&managed.path(track)))
            .collect()
    };
    let (before, before_two) = (bytes(&new), bytes(&new_two));

    managed.look(&own_row).await;
    managed.look(&own_row_two).await;
    assert_eq!(
        (managed.runs_for(&own_row), managed.runs_for(&own_row_two)),
        (0, 0),
        "no run started while held"
    );
    assert_eq!(bytes(&new), before, "nothing written while held");
    assert_eq!(bytes(&new_two), before_two);
    assert_eq!(managed.held_scopes().len(), 1);
    let skipped = managed.management().automatic_skipped(50).expect("skipped");
    let held = skipped
        .iter()
        .find(|skipped| skipped.album_id == own_row)
        .expect("listed");
    let reason = droppedneedle_library::management::automatic::skip_reason("SCAN_HELD_BACK");
    assert_eq!(
        (held.reason.code.as_str(), held.reason.message.as_str()),
        ("SCAN_HELD_BACK", reason.message.as_str())
    );

    // The files come back: the scan walks the folder as expected and
    // marks the old rows missing. The new rows were there before that scan
    // began, so the join waits a scan, and the hold waits for the join.
    for (to, from) in &moved {
        std::fs::rename(from, to).expect("moved back");
    }
    rescan(&managed.library).await;
    assert!(!managed.latest_scan_held_back());
    assert_eq!(indexed(&album), 0, "the old rows are missing");
    assert_eq!(retired_into(&db, &album), None);
    assert_eq!(retired_into(&db, &album_two), None);
    assert_eq!(managed.held_scopes().len(), 1, "held until the join");
    managed.look(&own_row).await;
    managed.look(&own_row_two).await;
    let codes = managed.skipped_codes();
    for new_album in [&own_row, &own_row_two] {
        assert_eq!(managed.mark(new_album).as_deref(), Some("files_changed"));
        assert!(codes.contains(&(new_album.clone(), "TAKEN_OVER".to_owned())));
    }
    assert_eq!(bytes(&new), before);
    assert_eq!(bytes(&new_two), before_two);

    // One more scan joins both albums and lets the folder go.
    rescan(&managed.library).await;
    assert_eq!(retired_into(&db, &album), Some(own_row.clone()));
    assert_eq!(retired_into(&db, &album_two), Some(own_row_two.clone()));
    assert_eq!(managed.held_scopes(), Vec::new());
    managed.worker_looks().await;
    assert_eq!(managed.mark(&own_row).as_deref(), Some("files_changed"));
    assert_eq!(managed.mark(&own_row_two).as_deref(), Some("files_changed"));
    assert_eq!(bytes(&new), before);
    assert_eq!(bytes(&new_two), before_two);
    assert!(
        managed
            .skipped_codes()
            .iter()
            .all(|(_, code)| code != "SCAN_HELD_BACK")
    );
}

/// Who a held folder holds: an album with a scanned file first indexed in
/// it since the hold began. Files from before the hold, downloads, other
/// folders and other roots are looked at as before. An album also taken
/// over says so first, and a held album is still one the app writes by
/// itself, just not now.
#[tokio::test]
async fn a_held_folder_holds_only_files_scanned_into_it_since() {
    let managed = ManagedLibrary::start("lib-held-who", |_| {}).await;
    let (album, tracks) = managed.add_album("p", 2).await;
    managed.activate().await;
    managed.set_automatic(true, true);
    managed.look(&album).await;
    assert!(managed.recorded(&tracks[0]).is_some(), "written");
    let relative = managed.relative(&tracks[0]);
    let (folder, _) = relative.rsplit_once('/').expect("in a folder");
    let db = managed.db();
    let look = |held: &[(&str, &str)], imported_at: f64, source: &str| {
        db.execute_batch(
            "DELETE FROM library_scan_held_scopes; \
             DELETE FROM library_management_automatic_queue;",
        )
        .expect("reset");
        for (root, path) in held {
            db.execute(
                "INSERT INTO library_scan_held_scopes (root_id, relative_path, held_at) \
                 VALUES (?1, ?2, 2000000)",
                rusqlite::params![root, path],
            )
            .expect("held");
        }
        db.execute(
            "UPDATE local_tracks SET imported_at = ?2, ingest_source = ?3 \
             WHERE local_album_id = ?1",
            rusqlite::params![album, (imported_at * 1000.0) as i64, source],
        )
        .expect("rows set");
        managed
            .library
            .identification
            .queue_automatic_management(&album);
        assert!(managed.management().automatic_next().expect("looked"));
        db.query_row(
            "SELECT last_reason_code FROM library_management_automatic_queue \
             WHERE local_album_id = ?1",
            [&album],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap_or(None)
    };
    let held = Some("SCAN_HELD_BACK".to_owned());
    for (case, scopes, imported_at, source, expected) in [
        (
            "whole root, after",
            &[("music", ".")][..],
            3000.0,
            "scan",
            &held,
        ),
        (
            "its folder, after",
            &[("music", folder)][..],
            3000.0,
            "scan",
            &held,
        ),
        (
            "whole root, before",
            &[("music", ".")][..],
            1000.0,
            "scan",
            &None,
        ),
        (
            "its folder, before",
            &[("music", folder)][..],
            1000.0,
            "scan",
            &None,
        ),
        (
            "a download",
            &[("music", ".")][..],
            3000.0,
            "download",
            &None,
        ),
        (
            "another folder",
            &[("music", "other")][..],
            3000.0,
            "scan",
            &None,
        ),
        (
            "another root",
            &[("elsewhere", ".")][..],
            3000.0,
            "scan",
            &None,
        ),
    ] {
        assert_eq!(&look(scopes, imported_at, source), expected, "{case}");
    }

    db.execute(
        "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
         VALUES (?1, 'files_changed', 1)",
        [&album],
    )
    .expect("taken over");
    assert_eq!(
        look(&[("music", ".")], 3000.0, "scan").as_deref(),
        Some("TAKEN_OVER")
    );
    db.execute(
        "DELETE FROM library_album_takeovers WHERE local_album_id = ?1",
        [&album],
    )
    .expect("handed back");
    assert_eq!(look(&[("music", ".")], 3000.0, "scan"), held);
    let writes = managed
        .management()
        .writes_by_itself(&album)
        .expect("writes read");
    assert!(writes.by_itself && !writes.pending, "{writes:?}");
}

/// An album the app wrote, retagged and renamed outside it with one file
/// deleted for good: every scan finds most of the folder gone, so the
/// guard trips at every scan and the old rows stay. The scan after the new
/// album is matched to the old album's edition leaves it unmanaged as the
/// person's retag, without waiting for the folder. Removing the old album,
/// as the scan advises, lets the folder go and writes nothing; "Manage it
/// again" then writes the new album.
#[tokio::test]
async fn a_retag_that_deleted_a_file_is_left_alone_while_its_folder_stays_held() {
    use droppedneedle_library::removal::Mutations;

    let managed = ManagedLibrary::start("lib-held-gone", |_| {}).await;
    let (album, old) = managed.add_album("first", 12).await;
    managed.match_by_the_app(&album);
    managed.activate().await;
    managed.look(&album).await;
    assert!(
        managed.recorded(&old[0]).is_some(),
        "the app wrote the files"
    );

    let mut paths = managed.retag_into(&old, "Retagged", "new");
    let deleted = paths.pop().expect("twelve files");
    std::fs::remove_file(managed.music.join(deleted)).expect("deleted for good");
    rescan(&managed.library).await;
    assert!(managed.latest_scan_held_back(), "12 gone of 23");
    let new: Vec<String> = paths
        .iter()
        .map(|path| indexed_at(&managed.library, path))
        .collect();
    let replacement = managed.album_of(&new[0]);
    assert_ne!(replacement, album);
    // The match is a weak one, so a person confirms it.
    managed.identify_as(&replacement, &album).await;
    crate::common::library::operations(&managed.library)
        .confirm_match(
            &replacement,
            shown_revision(&managed.library, &replacement),
            "admin",
        )
        .expect("match confirmed");
    managed.look(&replacement).await;
    assert!(
        managed
            .skipped_codes()
            .contains(&(replacement.clone(), "SCAN_HELD_BACK".to_owned()))
    );
    let before = managed.bytes(&new);
    let held = managed.held_scopes();
    assert_eq!(held.len(), 1);
    let indexed = || {
        managed.count(&format!(
            "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = '{album}' \
             AND availability = 'indexed'"
        ))
    };

    // Nothing changed: the guard trips again, and the new album is judged
    // at this run's end.
    rescan(&managed.library).await;
    assert!(managed.latest_scan_held_back(), "still 12 gone of 23");
    assert_eq!(
        managed.mark(&replacement).as_deref(),
        Some("files_changed"),
        "left to the person at the run end"
    );
    assert_eq!(indexed(), 12, "nothing marked missing");
    assert_eq!(managed.held_scopes(), held, "the hold keeps its start");
    managed.worker_looks().await;
    assert_eq!(managed.runs_for(&replacement), 0);
    assert_eq!(managed.bytes(&new), before, "nothing written");

    // The scan's advice: remove the old album. The next scan is clean and
    // lets the folder go, and the new album stays the person's.
    Mutations::new(&managed.library)
        .remove_album(&album, false, true, "admin")
        .expect("removed in the app");
    rescan(&managed.library).await;
    assert!(!managed.latest_scan_held_back());
    assert_eq!(managed.held_scopes(), Vec::new());
    assert_eq!(managed.mark(&replacement).as_deref(), Some("files_changed"));
    managed.worker_looks().await;
    assert_eq!(managed.runs_for(&replacement), 0);
    assert_eq!(managed.bytes(&new), before, "still nothing written");

    assert!(
        Mutations::new(&managed.library)
            .hand_back_management(&replacement, "admin")
            .expect("handed back")
    );
    managed.worker_looks().await;
    assert_eq!(managed.mark(&replacement), None);
    assert_eq!(managed.runs_for(&replacement), 1, "written once");
    assert_ne!(managed.bytes(&new), before, "written");
}

/// Which new albums in a held folder a run end leaves unmanaged: one
/// matched to the edition of an album whose files went since the hold
/// began, where the retag join would leave it so (the old album written by
/// the app or taken over: `files_changed`; its edition a person's choice:
/// `retag_followed`). An old album the app never wrote and nobody chose,
/// one gone before the hold, another edition, a new album not matched yet
/// and one with a file the app has a record of are left as they were. A
/// held album matched after its folder is let go is judged at its first
/// look.
#[tokio::test]
async fn a_held_album_is_left_alone_where_the_retag_join_would_leave_it() {
    use droppedneedle_library::removal::Mutations;

    let managed = ManagedLibrary::start("lib-held-judged", |_| {}).await;
    let cases = [
        ("written", Some("files_changed")),
        ("taken over", Some("files_changed")),
        ("chosen", Some("retag_followed")),
        ("automatic", None),
        ("gone before the hold", None),
        ("not matched yet", None),
        ("another edition", None),
        ("handed back", None),
    ];
    let mut olds = Vec::new();
    for index in 0..cases.len() {
        olds.push(managed.add_album(&format!("p{index}"), 3).await);
    }
    let db = managed.db();
    managed.match_by_the_app(&olds[3].0);
    managed.activate().await;
    for (album, tracks) in &olds {
        managed.look(album).await;
        assert!(managed.recorded(&tracks[0]).is_some(), "written");
    }

    // Each album retagged and renamed beside itself and removed in the
    // app, then the new album scanned and matched.
    let mut news = Vec::new();
    for (index, (album, tracks)) in olds.iter().enumerate() {
        let paths = managed.retag_into(
            tracks,
            &format!("Retagged {index}"),
            &format!("p{index}/new"),
        );
        Mutations::new(&managed.library)
            .remove_album(album, false, true, "admin")
            .expect("removed in the app");
        rescan(&managed.library).await;
        let new: Vec<String> = paths
            .iter()
            .map(|path| indexed_at(&managed.library, path))
            .collect();
        let replacement = managed.album_of(&new[0]);
        match cases[index].0 {
            "not matched yet" => {
                db.execute(
                    "UPDATE library_identify_jobs SET not_before_at = ?2 \
                     WHERE local_album_id = ?1 AND state IN ('queued', 'deferred')",
                    rusqlite::params![replacement, i64::MAX],
                )
                .expect("job left queued");
            }
            "another edition" => {
                let mut recall = fitting_release(&managed.library, &replacement);
                recall.releases[0].id = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee".to_owned();
                recall.releases[0].release_group_id = "rg-elsewhere".to_owned();
                managed.scratch.identify.set_recall(recall);
                while managed.library.identification.identify_tick().await > 0 {}
            }
            _ => managed.identify_as(&replacement, album).await,
        }
        news.push((replacement, new));
    }

    // Each pair under a hold of its own folder, set before the old album
    // was removed, and the old albums changed as each case says.
    let gone_at = |album: &str, edge: &str| -> i64 {
        db.query_row(
            &format!(
                "SELECT {edge}(missing_at) FROM local_tracks \
                 WHERE local_album_id = ?1"
            ),
            [album],
            |row| row.get(0),
        )
        .expect("missing since")
    };
    for (index, ((album, _), (replacement, new))) in olds.iter().zip(&news).enumerate() {
        let held_at = if cases[index].0 == "gone before the hold" {
            let held_at = gone_at(album, "MAX") + 1;
            let scanned: i64 = db
                .query_row(
                    "SELECT MIN(imported_at) FROM local_tracks \
                     WHERE local_album_id = ?1",
                    [replacement],
                    |row| row.get(0),
                )
                .expect("first indexed");
            assert!(held_at <= scanned, "held before the new files came");
            held_at
        } else {
            gone_at(album, "MIN") - 1
        };
        db.execute(
            "INSERT INTO library_scan_held_scopes (root_id, relative_path, held_at) \
             VALUES ('music', ?1, ?2)",
            rusqlite::params![format!("p{index}"), held_at],
        )
        .expect("held");
        let clear_records = || {
            db.execute(
                "UPDATE library_track_management_state SET written_sha256 = NULL \
                 WHERE local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?1)",
                [album],
            )
            .expect("records cleared")
        };
        match cases[index].0 {
            "taken over" => {
                clear_records();
                db.execute(
                    "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
                     VALUES (?1, 'files_changed', 1)",
                    [album],
                )
                .expect("taken over");
            }
            "chosen" | "automatic" => {
                clear_records();
            }
            "handed back" => {
                db.execute(
                    "INSERT INTO library_track_management_state (local_track_id, written_sha256) \
                     VALUES (?1, 'recorded at hand-back') ON CONFLICT (local_track_id) \
                     DO UPDATE SET written_sha256 = excluded.written_sha256",
                    [&new[0]],
                )
                .expect("recorded");
            }
            _ => {}
        }
    }

    rescan(&managed.library).await;
    for ((case, mark), (replacement, _)) in cases.iter().zip(&news) {
        assert_eq!(managed.mark(replacement).as_deref(), *mark, "{case}");
    }
    assert_eq!(
        managed
            .held_scopes()
            .into_iter()
            .map(|(_, path, _)| path)
            .collect::<Vec<_>>(),
        Vec::<String>::new(),
        "every folder is let go, the album waiting for its match too"
    );

    let (waiting, _) = &news[5];
    db.execute(
        "UPDATE library_identify_jobs SET not_before_at = 0 WHERE local_album_id = ?1",
        [waiting],
    )
    .expect("job due");
    managed.identify_as(waiting, &olds[5].0).await;
    managed.look(waiting).await;
    assert_eq!(managed.mark(waiting).as_deref(), Some("files_changed"));
    assert_eq!(managed.runs_for(waiting), 0);
    assert_eq!(managed.held_scopes(), Vec::new());
}

/// A retag that deleted a file, whose new album is only a best guess while
/// the folder is held: no scan's end can judge it. Removing the old album
/// lets the folder go and writes nothing. When a person confirms the match,
/// the first look leaves the album unmanaged as the person's retag before
/// anything is written; "Manage it again" then writes it.
#[tokio::test]
async fn a_best_guess_confirmed_after_its_folder_is_let_go_is_left_alone() {
    use droppedneedle_library::removal::Mutations;

    let managed = ManagedLibrary::start("lib-held-later", |_| {}).await;
    let (album, old) = managed.add_album("first", 12).await;
    managed.match_by_the_app(&album);
    managed.activate().await;
    managed.look(&album).await;
    assert!(
        managed.recorded(&old[0]).is_some(),
        "the app wrote the files"
    );

    let mut paths = managed.retag_into(&old, "Retagged", "new");
    let deleted = paths.pop().expect("twelve files");
    std::fs::remove_file(managed.music.join(deleted)).expect("deleted for good");
    rescan(&managed.library).await;
    assert!(managed.latest_scan_held_back(), "12 gone of 23");
    let new: Vec<String> = paths
        .iter()
        .map(|path| indexed_at(&managed.library, path))
        .collect();
    let replacement = managed.album_of(&new[0]);
    assert_ne!(replacement, album);
    managed.identify_as(&replacement, &album).await;
    let state: String = managed
        .db()
        .query_row(
            "SELECT state FROM library_album_match_state WHERE local_album_id = ?1",
            [&replacement],
            |row| row.get(0),
        )
        .expect("a best guess");
    assert_eq!(state, "unconfirmed");
    let before = managed.bytes(&new);

    rescan(&managed.library).await;
    assert!(managed.latest_scan_held_back(), "still 12 gone of 23");
    assert_eq!(managed.mark(&replacement), None, "nothing to judge on yet");

    Mutations::new(&managed.library)
        .remove_album(&album, false, true, "admin")
        .expect("removed in the app");
    rescan(&managed.library).await;
    assert!(!managed.latest_scan_held_back());
    assert_eq!(managed.held_scopes(), Vec::new(), "the folder is let go");
    assert_eq!(managed.mark(&replacement), None);
    managed.look(&replacement).await;
    assert_eq!(managed.runs_for(&replacement), 0);
    assert_eq!(managed.bytes(&new), before, "nothing written");
    assert!(
        managed
            .skipped_codes()
            .contains(&(replacement.clone(), "UNCONFIRMED_MATCH".to_owned()))
    );

    crate::common::library::operations(&managed.library)
        .confirm_match(
            &replacement,
            shown_revision(&managed.library, &replacement),
            "admin",
        )
        .expect("match confirmed");
    managed.worker_looks().await;
    assert_eq!(
        managed.mark(&replacement).as_deref(),
        Some("files_changed"),
        "left to the person at its first look"
    );
    assert_eq!(managed.runs_for(&replacement), 0);
    assert_eq!(managed.bytes(&new), before, "still nothing written");

    assert!(
        Mutations::new(&managed.library)
            .hand_back_management(&replacement, "admin")
            .expect("handed back")
    );
    managed.worker_looks().await;
    assert_eq!(managed.mark(&replacement), None);
    assert_eq!(managed.runs_for(&replacement), 1, "written once");
    assert_ne!(managed.bytes(&new), before, "written");
}

/// Which new albums from a held folder the first look leaves unmanaged when
/// their match settled only after the folder was let go: the same ones a
/// scan's end would, judged on the edition the look is about to write. The
/// old album written by the app gives `files_changed`; one left unmanaged
/// gives `retag_followed` unless the new album's match is a person's; a
/// person's match on both, or another edition, is written. A best guess is
/// judged once unconfirmed matches are managed, and an album in a folder
/// managed by hand is judged too, so a preview of the whole folder leaves
/// it out.
#[tokio::test]
async fn a_held_album_matched_after_its_folder_is_let_go_is_judged_at_its_look() {
    use droppedneedle_kernel::runtime_config::sections::EditionPreferences;
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::removal::Mutations;

    let managed = ManagedLibrary::start("lib-held-look", |_| {}).await;
    // (case, the new album's mark, its runs)
    let cases = [
        ("written", Some("files_changed"), 0),
        ("left unmanaged", Some("retag_followed"), 0),
        ("left unmanaged, new chosen", None, 1),
        ("both chosen", None, 1),
        ("another edition", None, 1),
        ("best guess", Some("files_changed"), 0),
        ("folder by hand", Some("files_changed"), 0),
    ];
    let mut olds = Vec::new();
    for index in 0..cases.len() {
        olds.push(managed.add_album(&format!("p{index}"), 3).await);
    }
    let db = managed.db();
    managed.activate().await;
    for (album, tracks) in &olds {
        managed.look(album).await;
        assert!(managed.recorded(&tracks[0]).is_some(), "written");
    }

    // Each album retagged and renamed beside itself and removed in the
    // app, then the new album scanned, its match still to come.
    let mut news = Vec::new();
    for (index, (album, tracks)) in olds.iter().enumerate() {
        let paths = managed.retag_into(
            tracks,
            &format!("Retagged {index}"),
            &format!("p{index}/new"),
        );
        Mutations::new(&managed.library)
            .remove_album(album, false, true, "admin")
            .expect("removed in the app");
        rescan(&managed.library).await;
        let new = indexed_at(&managed.library, &paths[0]);
        let replacement = managed.album_of(&new);
        db.execute(
            "UPDATE library_identify_jobs SET not_before_at = ?2 \
             WHERE local_album_id = ?1 AND state IN ('queued', 'deferred')",
            rusqlite::params![replacement, i64::MAX],
        )
        .expect("job left queued");
        news.push(replacement);
    }

    // Each pair held from before the old album was removed, the first pair
    // under two holds. One clean scan lets every folder go and has nothing
    // to judge on.
    for (index, (album, _)) in olds.iter().enumerate() {
        let held_at: i64 = db
            .query_row(
                "SELECT MIN(missing_at) - 1 FROM local_tracks \
                 WHERE local_album_id = ?1",
                [album],
                |row| row.get(0),
            )
            .expect("missing since");
        let mut folders = vec![format!("p{index}")];
        if index == 0 {
            folders.push("p0/new".to_owned());
        }
        for folder in folders {
            db.execute(
                "INSERT INTO library_scan_held_scopes (root_id, relative_path, held_at) \
                 VALUES ('music', ?1, ?2)",
                rusqlite::params![folder, held_at],
            )
            .expect("held");
        }
    }
    rescan(&managed.library).await;
    assert_eq!(managed.held_scopes(), Vec::new(), "every folder let go");
    for replacement in &news {
        assert_eq!(managed.mark(replacement), None, "nothing to judge on");
    }

    let clear_records = |album: &str| {
        db.execute(
            "UPDATE library_track_management_state SET written_sha256 = NULL \
             WHERE local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?1)",
            [album],
        )
        .expect("records cleared");
    };
    let leave_unmanaged = |album: &str| {
        clear_records(album);
        managed.match_by_the_app(album);
        db.execute(
            "INSERT INTO library_management_exclusions (local_album_id, reason, \
             excluded_by_user_id, excluded_at) VALUES (?1, 'leave unmanaged', 'admin', 1)",
            [album],
        )
        .expect("left unmanaged");
    };
    let chosen_by_a_person = |album: &str| {
        db.execute(
            "UPDATE local_album_external_identities SET decision_source = 'manual', \
             selected_by_user_id = 'admin' WHERE local_album_id = ?1",
            [album],
        )
        .expect("a person's match");
    };
    for (index, ((album, _), replacement)) in olds.iter().zip(&news).enumerate() {
        let (case, mark, runs) = cases[index];
        db.execute(
            "UPDATE library_identify_jobs SET not_before_at = 0 WHERE local_album_id = ?1",
            [replacement],
        )
        .expect("job due");
        match case {
            "another edition" => {
                let mut recall = fitting_release(&managed.library, replacement);
                recall.releases[0].id = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee".to_owned();
                recall.releases[0].release_group_id = "rg-elsewhere".to_owned();
                managed.scratch.identify.set_recall(recall);
                while managed.library.identification.identify_tick().await > 0 {}
            }
            "folder by hand" => {
                managed.set_automatic(false, false);
                managed.identify_as(replacement, album).await;
            }
            _ => managed.identify_as(replacement, album).await,
        }
        match case {
            "left unmanaged" => leave_unmanaged(album),
            "left unmanaged, new chosen" => {
                leave_unmanaged(album);
                chosen_by_a_person(replacement);
            }
            "both chosen" => {
                clear_records(album);
                chosen_by_a_person(replacement);
            }
            "best guess" => {
                db.execute(
                    "INSERT INTO library_album_match_state (local_album_id, state, \
                     reason_code, updated_at) VALUES (?1, 'unconfirmed', 'LOW_CONFIDENCE', 0) \
                     ON CONFLICT (local_album_id) DO UPDATE SET state = excluded.state",
                    [replacement],
                )
                .expect("a best guess");
                managed.look(replacement).await;
                assert_eq!(managed.mark(replacement), None, "{case}");
                assert_eq!(managed.runs_for(replacement), 0, "{case}");
                assert!(
                    managed
                        .skipped_codes()
                        .contains(&(replacement.clone(), "UNCONFIRMED_MATCH".to_owned())),
                    "{case}"
                );
                let mut preferences = managed
                    .library
                    .settings
                    .store()
                    .get::<EditionPreferences>()
                    .expect("preferences read");
                preferences.manage_unconfirmed = true;
                managed
                    .library
                    .settings
                    .store()
                    .save_blocking(preferences)
                    .expect("preferences saved");
            }
            _ => {}
        }
        managed.look(replacement).await;
        assert_eq!(managed.mark(replacement).as_deref(), mark, "{case}");
        assert_eq!(managed.runs_for(replacement), runs, "{case}");
    }

    let by_hand = &news[6];
    let (_, items) = managed
        .preview(SelectionKind::Roots, &["music"], "whole folder")
        .await;
    let left_out: Vec<_> = items
        .iter()
        .filter(|item| &item.album_id == by_hand)
        .collect();
    assert!(!left_out.is_empty(), "in the preview");
    for item in left_out {
        assert_eq!(item.eligibility, Eligibility::Blocked);
        assert_eq!(item.reason().expect("a reason").code, "TAKEN_OVER");
    }
}

/// An album whose edition a person chose, never written by the app,
/// retagged without its ids and renamed: joined at the seal, the person's
/// match moves to the new album in place of the app's, which loses its
/// automatic undo, and automatic management leaves the album alone.
#[tokio::test]
async fn a_persons_edition_retagged_without_its_ids_is_left_alone_after_the_join() {
    let managed = ManagedLibrary::start("lib-join-chosen", |_| {}).await;
    let (album, old) = managed.add_album("first", 2).await;
    managed.activate().await;
    let db = managed.db();
    let chosen = choice_row(&db, &album);
    assert_eq!(chosen.0, "manual");
    assert!(managed.recorded(&old[0]).is_none(), "never written");

    let new = managed.retag_without_ids(&old).await;
    let own_row = managed.album_of(&new[0]);
    let bytes: Vec<String> = new
        .iter()
        .map(|track| file_sha256(&managed.path(track)))
        .collect();
    managed.identify_as(&own_row, &album).await;

    assert_eq!(retired_into(&db, &album), Some(own_row.clone()));
    let moved = choice_row(&db, &own_row);
    assert_eq!(
        (moved.0.as_str(), &moved.1, &moved.2),
        ("manual", &chosen.1, &chosen.2)
    );
    let undo: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_automatic_edition_undo WHERE local_album_id = ?1",
            [&own_row],
            |row| row.get(0),
        )
        .expect("undo read");
    assert_eq!(undo, 0);
    assert!(managed.stamped(&own_row));

    managed.look(&own_row).await;
    assert_eq!(managed.mark(&own_row).as_deref(), Some("retag_followed"));
    let after: Vec<String> = new
        .iter()
        .map(|track| file_sha256(&managed.path(track)))
        .collect();
    assert_eq!(after, bytes, "nothing written");
}

/// Two copies of a track, both mapped to its release track (as an import
/// maps a download beside the old file): nothing moves while both are
/// there. The original deleted, its history is on the copy at that scan's
/// end.
#[tokio::test]
async fn a_deleted_copy_leaves_its_history_with_the_copy_that_stays() {
    let (scratch, library, music, album, old) = album_at_rest("lib-continue-copy", 3).await;
    let db = scratch_db(&scratch);
    scratch
        .identify
        .set_recall(fitting_release(&library, &album));
    while library.identification.identify_tick().await > 0 {}
    let release_track = placement(&db, &old[1]).1.expect("original mapped");
    std::fs::copy(
        music.join("album/02.flac"),
        music.join("album/02 copy.flac"),
    )
    .expect("copied");
    rescan(&library).await;
    let copy = indexed_at(&library, "album/02 copy.flac");
    assert_eq!(
        library
            .scan_store
            .album_for_track(&copy)
            .unwrap()
            .as_deref(),
        Some(album.as_str())
    );
    db.execute_batch(&format!(
        "INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_track_mbid, decision_source, selected_at) VALUES \
         ('{copy}', 'musicbrainz', 'rec-copy', '{release_track}', 'automatic', 1) \
         ON CONFLICT (local_track_id, provider) DO UPDATE SET \
         release_track_mbid = excluded.release_track_mbid; \
         INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'track', '{}', 1);",
        old[1]
    ))
    .expect("both copies mapped");
    rescan(&library).await;
    assert_eq!(holdings(&db, &old[1])[1], 1, "both there: nothing moves");

    std::fs::remove_file(music.join("album/02.flac")).expect("original deleted");
    rescan(&library).await;
    assert_eq!(holdings(&db, &copy)[1], 1);
    assert_eq!(holdings(&db, &old[1])[1], 0);
}

/// A tag reader that holds the scan's first file read until the test lets
/// it go, then reads the file as the app does.
struct HoldFirstRead {
    armed: std::sync::atomic::AtomicBool,
    reached: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl droppedneedle_library::scan::TagReader for HoldFirstRead {
    fn read_tags(
        &self,
        file: droppedneedle_library::tags::TrackFile<'_>,
    ) -> Result<droppedneedle_library::scan::ScannedTags, droppedneedle_library::scan::TagReadError>
    {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            if let Ok(reached) = self.reached.lock() {
                let _ = reached.send(());
            }
            if let Ok(release) = self.release.lock() {
                let _ = release.recv_timeout(std::time::Duration::from_secs(60));
            }
        }
        droppedneedle_library::scan::TagReader::read_tags(
            &droppedneedle_library::adapters::LoftyTagReader,
            file,
        )
    }
}

/// Scan `music` once, held in its index phase: once the walk is over and
/// the first file read waits, `during` runs, then the scan finishes. A
/// new file is planted first so the index phase has a file to read.
async fn scan_held_while(
    library: &LibrarySetup,
    music: &Path,
    during: impl FnOnce() + Send + 'static,
) {
    use droppedneedle_library::scan::{
        BlockingPool, LibraryScanCoordinator, ScanKind, ScanRequest, ScanTrigger,
    };
    plant(music, "zz-new/01.flac", "flac_no_tags.flac");
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let coordinator = Arc::new(LibraryScanCoordinator::new(
        library.scan_store.clone(),
        BlockingPool::new(4),
        Arc::new(HoldFirstRead {
            armed: std::sync::atomic::AtomicBool::new(true),
            reached: std::sync::Mutex::new(reached_tx),
            release: std::sync::Mutex::new(release_rx),
        }),
        library.registry.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        droppedneedle_library::scan::ScanEventPublisher::new(Arc::new(|_| {})),
        droppedneedle_library::scan::watcher::WorkWakeups::new(),
    ));
    let registry = library.core.live_registry();
    coordinator
        .request_run(&ScanRequest {
            kind: ScanKind::Incremental,
            trigger: ScanTrigger::Manual,
            scopes: registry.scheduled_root_scopes(),
            requested_by_user_id: None,
            policy_revision: registry.fingerprint().to_owned(),
        })
        .expect("scan requested");
    let paths = HashMap::from([("music".to_owned(), music.to_owned())]);
    let driver = {
        let coordinator = coordinator.clone();
        tokio::spawn(async move {
            while let Some(run) = coordinator.run_once(&paths).await {
                if run.terminal_at.is_some() {
                    break;
                }
            }
            coordinator.run_once(&paths).await;
        })
    };
    tokio::task::spawn_blocking(move || {
        reached
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the scan's first read is reached after its walk");
        during();
        release.send(()).expect("released");
    })
    .await
    .expect("the write runs");
    tokio::time::timeout(std::time::Duration::from_secs(60), driver)
        .await
        .expect("the scan finishes")
        .expect("the scan task");
}

/// `count` untagged files in `filler/`, scanned, so the scope holds
/// plenty of tracks the walk sees and the mass-missing guard never holds
/// it back.
async fn plant_filler(library: &LibrarySetup, music: &Path, count: usize) {
    for number in 1..=count {
        plant(
            music,
            &format!("filler/{number:02}.flac"),
            "flac_no_tags.flac",
        );
    }
    rescan(library).await;
}

/// An album at rest with a second copy of its second track, both mapped
/// to the one release track, and plenty of other tracks in the folder.
/// Returns the library, the album, the original and the copy.
async fn album_with_a_copy(tag: &str) -> (Scratch, LibrarySetup, PathBuf, String, String, String) {
    let (scratch, library, music, album, old) = album_at_rest(tag, 3).await;
    let db = scratch_db(&scratch);
    scratch
        .identify
        .set_recall(fitting_release(&library, &album));
    while library.identification.identify_tick().await > 0 {}
    let release_track = placement(&db, &old[1]).1.expect("original mapped");
    std::fs::copy(
        music.join("album/02.flac"),
        music.join("album/02 copy.flac"),
    )
    .expect("copied");
    plant_filler(&library, &music, 20).await;
    let copy = indexed_at(&library, "album/02 copy.flac");
    db.execute(
        "INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_track_mbid, decision_source, selected_at) VALUES \
         (?1, 'musicbrainz', 'rec-copy', ?2, 'automatic', 1) \
         ON CONFLICT (local_track_id, provider) DO UPDATE SET \
         release_track_mbid = excluded.release_track_mbid",
        rusqlite::params![copy, release_track],
    )
    .expect("both copies mapped");
    let original = old[1].clone();
    (scratch, library, music, album, original, copy)
}

/// Give `track` one play, one favourite and one playlist entry.
fn give_history(db: &rusqlite::Connection, album: &str, track: &str) {
    db.execute_batch(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         track_name, artist_name, played_at) VALUES \
         ('play-{track}', 'listener', '{track}', '{album}', 'Two', 'A', 1767225600000); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'track', '{track}', 1); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at) \
         VALUES ('list-{track}', 'List', 0, 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, track_source_id, library_file_id, source_type, created_at) \
         VALUES ('entry-{track}', 'list-{track}', 0, 'Two', 'A', 'B', '{album}', '{track}', \
         '{track}', 'local', 0);"
    ))
    .expect("history given");
}

fn track_aliases(db: &rusqlite::Connection) -> i64 {
    db.query_row("SELECT COUNT(*) FROM local_track_aliases", [], |row| {
        row.get(0)
    })
    .expect("aliases read")
}

/// A download imported while a scan sits in its index phase, into a folder
/// the walk already passed, is never judged gone by that scan: its tracks
/// stay listed on their own album, and the next scan keeps them.
#[tokio::test]
async fn an_import_during_a_scan_is_not_judged_gone() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};

    let (scratch, library, music, album, _) = album_at_rest("lib-fence-import", 3).await;
    let db = scratch_db(&scratch);
    scratch
        .identify
        .set_recall(fitting_release(&library, &album));
    while library.identification.identify_tick().await > 0 {}
    plant_filler(&library, &music, 20).await;
    let release = library
        .identify_store
        .release(REL_1, None)
        .unwrap()
        .expect("release stored");
    let files: Vec<ImportSource> = [0usize, 1]
        .iter()
        .map(|&track| {
            let source = scratch
                .to_path_buf()
                .join(format!("incoming/task/{track}.flac"));
            std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
            std::fs::copy(fixtures_dir().join("flac_full_02.flac"), &source)
                .expect("download planted");
            ImportSource {
                path: source,
                track,
                replaces: Vec::new(),
                set_aside: false,
            }
        })
        .collect();
    let imported = Arc::new(std::sync::Mutex::new(None));
    {
        let (library, imported) = (library.clone(), imported.clone());
        scan_held_while(&library.clone(), &music, move || {
            let done = library
                .imports
                .import_download_joined(
                    &DownloadImport {
                        task_id: "task".to_owned(),
                        origin: ImportOrigin::Download,
                        staging: None,
                        release,
                        files,
                        extras: Vec::new(),
                        actor: None,
                        holders: Vec::new(),
                        require_tag_write: false,
                    },
                    None,
                )
                .expect("imported");
            *imported.lock().expect("lock") = Some(done);
        })
        .await;
    }
    let imported = imported.lock().expect("lock").take().expect("import ran");
    let tracks: Vec<(String, String)> = imported
        .paths
        .iter()
        .map(|path| {
            let relative = path
                .strip_prefix(&music)
                .expect("under the root")
                .to_string_lossy()
                .into_owned();
            db.query_row(
                "SELECT id, availability FROM local_tracks \
                 WHERE root_id = 'music' AND relative_path = ?1",
                [&relative],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("imported track row")
        })
        .collect();
    for (track, availability) in &tracks {
        assert_eq!(availability, "indexed", "imported track {track} is listed");
        assert_eq!(
            library
                .scan_store
                .album_for_track(track)
                .unwrap()
                .as_deref(),
            Some(imported.album_id.as_str()),
            "imported track {track} keeps its album"
        );
    }

    rescan(&library).await;
    for (track, _) in &tracks {
        assert_eq!(
            availability_of(&db, track),
            "indexed",
            "{track} after the next scan"
        );
        assert_eq!(
            library
                .scan_store
                .album_for_track(track)
                .unwrap()
                .as_deref(),
            Some(imported.album_id.as_str())
        );
    }
}

/// A person's rename of one of two copies of a release track, applied
/// while a scan sits in its index phase, keeps the track: it is listed at
/// its new path, keeps its plays, favourite and playlist entry, and no
/// alias hands it to the other copy.
#[tokio::test]
async fn a_rename_during_a_scan_keeps_the_tracks_history() {
    use droppedneedle_library::publish::planner::PlanKind;

    let (scratch, library, music, album, original, copy) =
        album_with_a_copy("lib-fence-rename").await;
    let db = scratch_db(&scratch);
    give_history(&db, &album, &original);
    assert_eq!(holdings(&db, &original)[..3], [1, 1, 1]);
    {
        let (library, album) = (library.clone(), album.clone());
        scan_held_while(&library.clone(), &music, move || {
            publish_one(
                &library,
                PlanKind::Move,
                &album,
                "album/02.flac",
                Some("moved/02.flac"),
                &[],
            );
        })
        .await;
    }

    let row = old_row(&db, &original);
    assert_eq!(
        (row.1.as_str(), row.2.as_str()),
        ("moved/02.flac", "indexed"),
        "the renamed track is listed at its new path"
    );
    assert_eq!(
        holdings(&db, &original)[..3],
        [1, 1, 1],
        "its history stays"
    );
    assert_eq!(holdings(&db, &copy)[..3], [0, 0, 0]);
    assert_eq!(track_aliases(&db), 0, "nothing hands it to the copy");
}

/// A removal of one copy of a release track, stopped after its file was
/// set aside and before its commit, stays open while a scan walks past
/// the empty path. Put back by recovery before the scan's end, the copy
/// is not marked missing and keeps its favourite.
#[tokio::test]
async fn a_removal_open_across_a_walk_is_not_judged_gone() {
    use droppedneedle_library::publish::CrashPoint;
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music, album, original, copy) =
        album_with_a_copy("lib-fence-removal").await;
    add_admin(&library);
    let db = scratch_db(&scratch);
    give_history(&db, &album, &copy);
    let home = music.join("album/02 copy.flac");

    library
        .publishing
        .arm_publish_crash(Some(CrashPoint::BeforeCatalogCommit));
    let answer = Mutations::new(&library).remove_track_now(
        &copy,
        seen_track(&library, &copy),
        true,
        "admin",
    );
    library.publishing.arm_publish_crash(None);
    assert!(answer.is_err(), "the removal stopped before its commit");
    assert!(!home.exists(), "its file is set aside");
    {
        let library = library.clone();
        let copy = copy.clone();
        scan_held_while(&library.clone(), &music, move || {
            // The copy's row changed while the removal waited, so recovery
            // puts its file back.
            library
                .scan_store
                .db()
                .run_sql(&format!(
                    "UPDATE local_tracks SET stat_revision = 'changed' WHERE id = '{copy}'"
                ))
                .expect("row changes");
            library.publishing.publish_tick().expect("recovery runs");
        })
        .await;
    }

    assert!(home.exists(), "recovery put the file back");
    assert_eq!(availability_of(&db, &copy), "indexed", "the copy is listed");
    assert_eq!(holdings(&db, &copy)[..3], [1, 1, 1], "its history stays");
    assert_eq!(holdings(&db, &original)[..3], [0, 0, 0]);
    assert_eq!(track_aliases(&db), 0);
}

/// Preview and apply one managed write of `track`, stopped after its files
/// are placed and before its catalog commit. Returns its bundle id.
fn publish_stopped(
    library: &LibrarySetup,
    db: &rusqlite::Connection,
    track: &str,
    kind: droppedneedle_library::publish::planner::PlanKind,
    album: &str,
    dest_rel: Option<&str>,
    updates: &[(&str, &str)],
) -> String {
    use droppedneedle_library::publish::CrashPoint;
    use droppedneedle_library::publish::session::PreviewItemInput;
    let rel_path: String = db
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [track],
            |row| row.get(0),
        )
        .expect("track row");
    let sealed = library
        .publishing
        .plan_preview(
            kind,
            album,
            vec![PreviewItemInput {
                root_id: "music".to_owned(),
                rel_path,
                dest_rel: dest_rel.map(str::to_owned),
                managed_updates: updates
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), vec![(*value).to_owned()]))
                    .collect(),
            }],
        )
        .expect("preview seals");
    library
        .publishing
        .arm_publish_crash(Some(CrashPoint::BeforeCatalogCommit));
    let applied = library.publishing.apply_preview(&sealed.token, None);
    library.publishing.arm_publish_crash(None);
    assert!(applied.is_err(), "the write stopped before its commit");
    db.query_row(
        "SELECT bundle_id FROM library_publish_journal WHERE track_id = ?1",
        [track],
        |row| row.get(0),
    )
    .expect("the write is journaled")
}

/// A track row as a scan would write it: path, availability, stat
/// revision, size and title.
fn scanned_row(db: &rusqlite::Connection, track: &str) -> (String, String, String, i64, String) {
    db.query_row(
        "SELECT relative_path, availability, stat_revision, file_size_bytes, title \
         FROM local_tracks WHERE id = ?1",
        [track],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )
    .expect("track row")
}

/// A tag write on one of two copies of a release track, left needing
/// attention with the copy's file under its hidden backup name, holds the
/// track back from being judged gone: a scan keeps it listed with its
/// history and hands nothing to the other copy. Once an administrator
/// marks the write handled, the next scan finds the file gone.
#[tokio::test]
async fn a_write_needing_attention_keeps_its_track_until_handled() {
    use droppedneedle_library::publish::planner::PlanKind;

    let (scratch, library, music, album, original, copy) =
        album_with_a_copy("lib-fence-attention").await;
    let db = scratch_db(&scratch);
    give_history(&db, &album, &original);
    let bundle = publish_stopped(
        &library,
        &db,
        &original,
        PlanKind::SamePath,
        &album,
        None,
        &[("title", "Retitled")],
    );
    // As an unwind that could not finish leaves it: the written file is
    // off the name, the original is under its backup name.
    std::fs::remove_file(music.join("album/02.flac")).expect("written file removed");
    assert!(
        !no_hidden_files(&music.join("album")),
        "the original is set aside"
    );
    db.execute(
        "UPDATE library_publish_journal SET state = 'needs_attention' WHERE bundle_id = ?1",
        [&bundle],
    )
    .expect("the write needs attention");

    rescan(&library).await;
    assert_eq!(
        availability_of(&db, &original),
        "indexed",
        "the track stays listed"
    );
    assert_eq!(
        holdings(&db, &original)[..3],
        [1, 1, 1],
        "its history stays"
    );
    assert_eq!(holdings(&db, &copy)[..3], [0, 0, 0]);
    assert_eq!(track_aliases(&db), 0, "nothing hands it to the copy");

    db.execute(
        "INSERT INTO library_publish_resolutions (bundle_id, resolved_by_user_id, \
         verified_files, resolved_at) VALUES (?1, NULL, 1, 1)",
        [&bundle],
    )
    .expect("the write is marked handled");
    rescan(&library).await;
    assert_eq!(
        availability_of(&db, &original),
        "missing",
        "once handled, the scan finds the file gone"
    );
}

/// A tag write and a move, each stopped after placing its file and before
/// its commit, keep their track to themselves: a scan run while they are
/// open leaves the track's row as it was and lists nothing at the move's
/// new path, so recovery finishes each write.
#[tokio::test]
async fn a_scan_leaves_the_rows_of_open_writes_alone() {
    use droppedneedle_library::publish::planner::PlanKind;

    type Case<'a> = (&'a str, PlanKind, Option<&'a str>, &'a [(&'a str, &'a str)]);
    let cases: [Case; 2] = [
        (
            "lib-fence-open-tags",
            PlanKind::SamePath,
            None,
            &[("title", "Retitled")],
        ),
        (
            "lib-fence-open-move",
            PlanKind::Move,
            Some("moved/02.flac"),
            &[],
        ),
    ];
    for (tag, kind, dest_rel, updates) in cases {
        let (scratch, library, _, album, original, _) = album_with_a_copy(tag).await;
        let db = scratch_db(&scratch);
        let before = scanned_row(&db, &original);
        let bundle = publish_stopped(&library, &db, &original, kind, &album, dest_rel, updates);

        rescan(&library).await;
        assert_eq!(
            scanned_row(&db, &original),
            before,
            "{tag}: the scan leaves the row"
        );
        if let Some(dest_rel) = dest_rel {
            let listed: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM local_tracks WHERE root_id = 'music' \
                     AND relative_path = ?1",
                    [dest_rel],
                    |row| row.get(0),
                )
                .expect("rows read");
            assert_eq!(listed, 0, "{tag}: nothing is listed at the new path");
        }

        library.publishing.publish_tick().expect("recovery runs");
        let states: Vec<String> = db
            .prepare("SELECT state FROM library_publish_journal WHERE bundle_id = ?1")
            .expect("prepared")
            .query_map([&bundle], |row| row.get(0))
            .expect("states read")
            .collect::<Result<_, _>>()
            .expect("states");
        assert!(
            !states.is_empty() && states.iter().all(|state| state == "cleaned"),
            "{tag}: recovery finished the write: {states:?}"
        );
    }
}

/// A move left needing attention with its file only at the new path lists
/// no second track there: the track stays as it was, history and all.
/// Once an administrator marks the write handled, the next scan continues
/// the track at the new path, its history with it.
#[tokio::test]
async fn a_move_needing_attention_continues_its_track_once_handled() {
    use droppedneedle_library::publish::planner::PlanKind;

    let (scratch, library, music, album, old) = album_at_rest("lib-fence-attention-move", 3).await;
    let db = scratch_db(&scratch);
    scratch
        .identify
        .set_recall(fitting_release(&library, &album));
    while library.identification.identify_tick().await > 0 {}
    plant_filler(&library, &music, 20).await;
    let track = old[1].clone();
    give_history(&db, &album, &track);
    let bundle = publish_stopped(
        &library,
        &db,
        &track,
        PlanKind::Move,
        &album,
        Some("moved/02.flac"),
        &[],
    );
    assert!(music.join("moved/02.flac").exists(), "the file was placed");
    if music.join("album/02.flac").exists() {
        std::fs::remove_file(music.join("album/02.flac")).expect("old path emptied");
    }
    db.execute(
        "UPDATE library_publish_journal SET state = 'needs_attention' WHERE bundle_id = ?1",
        [&bundle],
    )
    .expect("the write needs attention");
    let at_new_path = || -> Vec<String> {
        db.prepare(
            "SELECT id FROM local_tracks WHERE root_id = 'music' \
             AND relative_path = 'moved/02.flac'",
        )
        .expect("prepared")
        .query_map([], |row| row.get(0))
        .expect("rows read")
        .collect::<Result<_, _>>()
        .expect("ids")
    };

    rescan(&library).await;
    let (_, path, availability, _, _) = old_row(&db, &track);
    assert_eq!(
        (path.as_str(), availability.as_str()),
        ("album/02.flac", "indexed"),
        "the track stays as it was"
    );
    assert_eq!(holdings(&db, &track)[..3], [1, 1, 1], "its history stays");
    assert!(
        at_new_path().is_empty(),
        "nothing is listed at the new path"
    );

    db.execute(
        "INSERT INTO library_publish_resolutions (bundle_id, resolved_by_user_id, \
         verified_files, resolved_at) VALUES (?1, NULL, 1, 1)",
        [&bundle],
    )
    .expect("the write is marked handled");
    rescan(&library).await;
    let moved = at_new_path();
    assert_eq!(moved.len(), 1, "one track at the new path: {moved:?}");
    assert_eq!(
        holdings(&db, &moved[0])[..3],
        [1, 1, 1],
        "the history went with it"
    );
}

/// Reads tags, and after reading the file whose path ends with `target`
/// holds that read once until released.
struct HoldAfterRead {
    target: &'static str,
    armed: std::sync::atomic::AtomicBool,
    reached: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl droppedneedle_library::scan::TagReader for HoldAfterRead {
    fn read_tags(
        &self,
        file: droppedneedle_library::tags::TrackFile<'_>,
    ) -> Result<droppedneedle_library::scan::ScannedTags, droppedneedle_library::scan::TagReadError>
    {
        let tags = droppedneedle_library::scan::TagReader::read_tags(
            &droppedneedle_library::adapters::LoftyTagReader,
            file,
        );
        if file.path().ends_with(self.target)
            && self.armed.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            if let Ok(reached) = self.reached.lock() {
                let _ = reached.send(());
            }
            if let Ok(release) = self.release.lock() {
                let _ = release.recv_timeout(std::time::Duration::from_secs(60));
            }
        }
        tags
    }
}

/// A scan that read a track's file just before a person's rename moved
/// it lists no second track at the old path: the rename's old path is
/// fenced as well as its new one.
#[tokio::test]
async fn a_file_read_before_its_rename_is_not_listed_twice() {
    use droppedneedle_library::publish::planner::PlanKind;
    use droppedneedle_library::scan::{
        BlockingPool, LibraryScanCoordinator, ScanKind, ScanRequest, ScanTrigger,
    };

    let (scratch, library, music, album, original, _) =
        album_with_a_copy("lib-fence-old-path").await;
    let db = scratch_db(&scratch);
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let coordinator = Arc::new(LibraryScanCoordinator::new(
        library.scan_store.clone(),
        BlockingPool::new(4),
        Arc::new(HoldAfterRead {
            target: "album/02.flac",
            armed: std::sync::atomic::AtomicBool::new(true),
            reached: std::sync::Mutex::new(reached_tx),
            release: std::sync::Mutex::new(release_rx),
        }),
        library.registry.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        droppedneedle_library::scan::ScanEventPublisher::new(Arc::new(|_| {})),
        droppedneedle_library::scan::watcher::WorkWakeups::new(),
    ));
    let registry = library.core.live_registry();
    coordinator
        .request_run(&ScanRequest {
            kind: ScanKind::RescanFiles,
            trigger: ScanTrigger::Manual,
            scopes: registry.scheduled_root_scopes(),
            requested_by_user_id: None,
            policy_revision: registry.fingerprint().to_owned(),
        })
        .expect("scan requested");
    let paths = HashMap::from([("music".to_owned(), music.to_owned())]);
    let driver = {
        let coordinator = coordinator.clone();
        tokio::spawn(async move {
            while let Some(run) = coordinator.run_once(&paths).await {
                if run.terminal_at.is_some() {
                    break;
                }
            }
            coordinator.run_once(&paths).await;
        })
    };
    {
        let (library, album) = (library.clone(), album.clone());
        tokio::task::spawn_blocking(move || {
            reached
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("the scan read the file");
            publish_one(
                &library,
                PlanKind::Move,
                &album,
                "album/02.flac",
                Some("moved/02.flac"),
                &[],
            );
            release.send(()).expect("released");
        })
        .await
        .expect("the rename runs");
    }
    tokio::time::timeout(std::time::Duration::from_secs(60), driver)
        .await
        .expect("the scan finishes")
        .expect("the scan task");

    assert_eq!(
        old_row(&db, &original).1,
        "moved/02.flac",
        "the track is at its new path"
    );
    let listed: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM local_tracks WHERE root_id = 'music' \
             AND relative_path = 'album/02.flac'",
            [],
            |row| row.get(0),
        )
        .expect("rows read");
    assert_eq!(listed, 0, "nothing is listed at the old path");
}

/// A download that brings back a track whose file was deleted maps the
/// new file in the import itself, and the old track's history is on it
/// without a scan.
#[tokio::test]
async fn an_imported_track_takes_the_history_of_the_one_it_replaces() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};

    let (scratch, library, _, album, _) = album_at_rest("lib-continue-import", 3).await;
    let db = scratch_db(&scratch);
    scratch
        .identify
        .set_recall(fitting_release(&library, &album));
    while library.identification.identify_tick().await > 0 {}
    let release = library
        .identify_store
        .release(REL_1, None)
        .unwrap()
        .expect("release stored");
    let import = |task: &str, tracks: &[usize], fixture: &str| {
        let extension = Path::new(fixture).extension().expect("extension");
        let files = tracks
            .iter()
            .map(|&track| {
                let source = scratch
                    .to_path_buf()
                    .join(format!("incoming/{task}/{track}"))
                    .with_extension(extension);
                std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
                std::fs::copy(fixtures_dir().join(fixture), &source).expect("download planted");
                ImportSource {
                    path: source,
                    track,
                    replaces: Vec::new(),
                    set_aside: false,
                }
            })
            .collect();
        library
            .imports
            .import_download_joined(
                &DownloadImport {
                    task_id: task.to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release: release.clone(),
                    files,
                    extras: Vec::new(),
                    actor: None,
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
            )
            .expect("imported")
    };
    let first = import("task-1", &[0, 1, 2], "flac_full_02.flac");
    let tracks: Vec<String> = first
        .paths
        .iter()
        .map(|path| {
            let relative = path
                .strip_prefix(scratch.to_path_buf().join("music"))
                .expect("under the root")
                .to_string_lossy()
                .into_owned();
            indexed_at(&library, &relative)
        })
        .collect();
    std::fs::remove_file(&first.paths[1]).expect("file deleted");
    rescan(&library).await;
    db.execute_batch(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'track', '{}', 1);",
        tracks[1]
    ))
    .expect("starred");

    // In another format, so the new file has a path of its own.
    let again = import("task-2", &[1], "mp3_full_01.mp3");
    assert_eq!(
        again.album_id, first.album_id,
        "the download joins the album"
    );
    let relative = again.paths[0]
        .strip_prefix(scratch.to_path_buf().join("music"))
        .expect("under the root")
        .to_string_lossy()
        .into_owned();
    let new = indexed_at(&library, &relative);
    assert_ne!(new, tracks[1]);
    assert_eq!(holdings(&db, &new)[1], 1);
    assert_eq!(holdings(&db, &tracks[1])[1], 0);
}

/// A review approval of the release a copy of a gone track belongs to
/// moves the original's history to the copy once the files are placed on
/// that release, with no scan. The copy lands on the original's release
/// track, with the release.
#[tokio::test]
async fn an_approval_continues_a_track_once_its_files_are_placed() {
    use droppedneedle_library::identify::models::{
        CandidateEvidence, EvidenceClass, TrackEvidence,
    };

    let (scratch, library, music, album, old) = album_at_rest("lib-continue-approve", 3).await;
    let db = scratch_db(&scratch);
    scratch
        .identify
        .set_recall(fitting_release(&library, &album));
    while library.identification.identify_tick().await > 0 {}
    let release_track = placement(&db, &old[1]).1.expect("original mapped");
    std::fs::copy(
        music.join("album/02.flac"),
        music.join("album/02 copy.flac"),
    )
    .expect("copied");
    rescan(&library).await;
    std::fs::remove_file(music.join("album/02.flac")).expect("original deleted");
    rescan(&library).await;
    let copy = indexed_at(&library, "album/02 copy.flac");
    assert_eq!(album_row(&db, &copy), album);
    assert_eq!(placement(&db, &copy).1, None, "the copy is not mapped yet");
    db.execute_batch(&format!(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator', 'Curator', 'admin', 0); \
         INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'track', '{}', 1);",
        old[1]
    ))
    .expect("starred");

    let key = format!("rg-1:{REL_1}");
    droppedneedle_library::test_support::file_review(
        &library.identify_store,
        "rev-approve",
        &album,
        "EDITION_CLEARED_CONFLICT",
        vec![CandidateEvidence {
            candidate_key: key.clone(),
            release_group_mbid: "rg-1".to_owned(),
            release_mbid: Some(REL_1.to_owned()),
            album_title: "Album".to_owned(),
            album_artist_name: String::new(),
            track_evidence: vec![TrackEvidence {
                local_track_id: copy.clone(),
                classification: EvidenceClass::Supported,
                evidence_kinds: Vec::new(),
                recording_mbid: Some("rec-copy".to_owned()),
                release_track_mbid: Some(release_track.clone()),
                diff: None,
            }],
            score: 1.0,
            reason_code: "EDITION_CLEARED_CONFLICT".to_owned(),
            distance: 0.0,
            penalties: Vec::new(),
            release_date: None,
            country: None,
            media_formats: Vec::new(),
            disambiguation: None,
            total_tracks: None,
        }],
    )
    .unwrap();
    approve(&library, "rev-approve", &key);
    remap_once(
        &library,
        &scratch.identify,
        fitting_release(&library, &album),
    )
    .await;
    let (release, mapped, _) = placement(&db, &copy);
    assert_eq!(
        (release.as_deref(), mapped),
        (Some(REL_1), Some(release_track)),
        "placed on the approved release"
    );
    assert_eq!(holdings(&db, &copy)[1], 1);
    assert_eq!(holdings(&db, &old[1])[1], 0);
}

// ---------------------------------------------------------------------------
// Album rows a scan would not join: a person joins or dismisses them.
// ---------------------------------------------------------------------------

/// Both albums of a pair and the pair row, to show nothing changed.
fn pair_snapshot(db: &rusqlite::Connection, old: &str, new: &str) -> String {
    use rusqlite::OptionalExtension as _;
    let mut out = String::new();
    for album in [old, new] {
        let row: (i64, Option<String>) = db
            .query_row(
                "SELECT row_revision, retired_into_album_id FROM local_albums WHERE id = ?1",
                [album],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("album row");
        let identity: Option<ChoiceRow> = db
            .query_row(
                "SELECT decision_source, release_mbid, selected_by_user_id, selected_at, \
                 row_revision FROM local_album_external_identities WHERE local_album_id = ?1",
                [album],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .expect("identity reads");
        let custom: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM library_custom_edition_active WHERE local_album_id = ?1",
                [album],
                |row| row.get(0),
            )
            .expect("custom reads");
        out.push_str(&format!("{row:?} {identity:?} {custom};"));
    }
    let pair: Option<(String, String, i64)> = db
        .query_row(
            "SELECT reason, state, updated_at FROM library_retag_pairs \
             WHERE old_album_id = ?1 AND new_album_id = ?2",
            [old, new],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .expect("pair reads");
    format!("{out} {pair:?}")
}

/// The pairs a scan left apart for a person: the read lists the ones a
/// person decides on, a join drops a custom edition and the chosen
/// edition not kept (each with a review on the album that stays) and
/// merges the two, a refusal changes nothing, and a dismissed pair is no
/// longer listed. Only an admin reaches them.
#[tokio::test]
async fn retag_pairs_list_join_and_dismiss() {
    let rig = Rig::start("lib-retag-pairs").await;
    let app = &rig.app;
    let admin = app.login_admin().await;
    let headers = [("authorization", admin.as_str())];
    let music = app.config.root_app_dir.join("music");
    let folders = [
        "a-old", "a-new", "b-old", "b-new", "c-old", "c-new", "d-old", "d-new", "e-old", "e-new",
        "f-old", "f-new", "f-third", "g-one", "g-two", "h-old", "h-new", "i-old", "i-new",
    ];
    for folder in folders {
        plant(&music, &format!("{folder}/01.flac"), "flac_full_01.flac");
    }
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    app.scan_library().await;
    let track = |folder: &str| {
        rig.scan_store
            .track_at("music", &format!("{folder}/01.flac"))
            .unwrap()
            .expect("track indexed")
    };
    let ids: std::collections::BTreeMap<&str, String> = folders
        .iter()
        .map(|folder| {
            let album = rig
                .scan_store
                .album_for_track(&track(folder))
                .unwrap()
                .expect("album");
            (*folder, album)
        })
        .collect();
    let id = |folder: &str| ids[folder].clone();
    assert_eq!(
        ids.values()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        folders.len(),
        "each folder is an album"
    );
    let choose = |folder: &str, group: &str, release: &str| {
        format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
             selected_at, row_revision) VALUES ('{}', 'musicbrainz', '{group}', {release}, \
             'manual', 'curator', 1234500, 3);",
            id(folder)
        )
    };
    let pair = |old: &str, new: &str, reason: &str, at: i64| {
        format!(
            "INSERT INTO library_retag_pairs (old_album_id, new_album_id, reason, state, \
             recorded_at, updated_at) VALUES ('{}', '{}', '{reason}', 'open', {at}, {at});",
            id(old),
            id(new)
        )
    };
    let db = app.db();
    // The edition token a card shows for an album, from its stored row.
    let token = |album: &str| -> String {
        use rusqlite::OptionalExtension as _;
        db.query_row(
            "SELECT row_revision || ':' || decision_source || ':' || release_group_mbid || ':' \
             || COALESCE(release_mbid, '') || ':' || EXISTS(SELECT 1 FROM \
             library_custom_edition_active c WHERE c.local_album_id = ?1) \
             FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .optional()
        .expect("identity reads")
        .unwrap_or_else(|| "0".to_owned())
    };
    app.seed(
        &[
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('curator', 'Curator', 'admin', 0);"
                .to_owned(),
            choose("a-old", "rg-a", "'rel-a-old'"),
            choose("a-new", "rg-a", "'rel-a-new'"),
            choose("b-old", "rg-b", "'rel-b-old'"),
            choose("b-new", "rg-b", "'rel-b-new'"),
            choose("d-old", "rg-d", "NULL"),
            choose("d-new", "rg-d", "'rel-d-new'"),
            choose("e-old", "rg-e", "'rel-e-old'"),
            choose("e-new", "rg-e", "'rel-e-new'"),
            format!(
                "INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
                 release_group_mbid, album_title, album_artist_name, source_album_revision, \
                 input_revision, content_hash, sealed_by_user_id, sealed_at) \
                 VALUES ('custom-d', '{d}', 1, 'rg-d', 'T', 'A', 1, 'i', 'h', 'curator', 0); \
                 INSERT INTO library_custom_edition_active (local_album_id, manifest_id, \
                 activated_at) VALUES ('{d}', 'custom-d', 0);",
                d = id("d-old")
            ),
            format!(
                "INSERT INTO local_track_external_identities (local_track_id, provider, \
                 recording_mbid, release_mbid, release_track_mbid, decision_source, \
                 selected_at) VALUES ('{}', 'musicbrainz', 'rec-a', 'rel-a-new', 'rt-a', \
                 'manual', 0);",
                track("a-new")
            ),
            format!(
                "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('curator', 'Person', 'user', 1); \
                 INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
                 VALUES ('curator', 'album', '{a}', 1); \
                 INSERT INTO library_play_history (id, user_id, local_album_id, track_name, \
                 artist_name, played_at) VALUES ('play-a', 'curator', '{a}', 'Song', 'Artist', \
                 1767225600000); \
                 INSERT INTO catalog_playlists (id, name, created_at, updated_at) \
                 VALUES ('list', 'List', 0, 0); \
                 INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
                 artist_name, album_name, album_id, source_type, created_at) \
                 VALUES ('entry', 'list', 0, 'Song', 'Artist', 'Old', '{a}', 'local', 0); \
                 INSERT INTO library_management_exclusions (local_album_id, reason, \
                 excluded_by_user_id, excluded_at) VALUES ('{a}', 'by hand', 'curator', 5); \
                 INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
                 VALUES ('{a}', 'files_changed', 1234);",
                a = id("a-old")
            ),
            format!(
                "INSERT INTO library_contribution_drafts (id, local_album_id, \
                 created_by_user_id, state, album_row_revision, input_revision, \
                 local_snapshot_json, resolved_draft_json, source_selection_json, created_at, \
                 updated_at) VALUES ('draft-c', '{}', 'curator', 'ready', 1, 'r1', '{{}}', \
                 '{{}}', '{{}}', 1, 1);",
                id("c-old")
            ),
            pair("a-old", "a-new", "chosen_matches_differ", 1000),
            pair("b-old", "b-new", "chosen_matches_differ", 2000),
            pair("c-old", "c-new", "tracks_elsewhere", 3000),
            pair("d-old", "d-new", "custom_edition", 4000),
            pair("e-old", "e-new", "chosen_matches_differ", 5000),
            pair("f-old", "f-new", "tracks_elsewhere", 6000),
            pair("g-one", "g-two", "live_work", 7000),
            pair("g-two", "g-one", "mostly_missing", 8000),
            // The worker takes a queued row at once, so each is noted here.
            "CREATE TABLE test_remaps (local_album_id TEXT, origin TEXT); \
             CREATE TRIGGER test_remap_queued AFTER INSERT ON library_edition_remap_queue \
             BEGIN INSERT INTO test_remaps VALUES (NEW.local_album_id, NEW.origin); END;"
                .to_owned(),
        ]
        .join("\n"),
    )
    .await;

    // Only an admin reaches the routes.
    let (a_old, a_new) = (id("a-old"), id("a-new"));
    let join_a = format!("/api/v3/library/retag-pairs/{a_old}/{a_new}/join");
    let routes = [
        ("GET", "/api/v3/library/retag-pairs".to_owned(), None),
        (
            "POST",
            join_a.clone(),
            Some(json!({"expected_identity_tokens": {}})),
        ),
        (
            "POST",
            format!("/api/v3/library/retag-pairs/{a_old}/{a_new}/dismiss"),
            None,
        ),
    ];
    let user = app.login_user("plain").await;
    let trusted = app.login_user("trusty").await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/users/{}/role", trusted.user_id),
            &headers,
            Some(json!({"role": "trusted"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (method, path, body) in &routes {
        let (status, _) = app.call(method, path, &[], body.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        for caller in [&user, &trusted] {
            let (status, _) = app
                .call(
                    method,
                    path,
                    &[("authorization", caller.authorization.as_str())],
                    body.clone(),
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        }
    }

    // The read: open pairs a person decides on, newest first.
    let list = || async {
        let (status, body) = app
            .call("GET", "/api/v3/library/retag-pairs", &headers, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let listed = list().await;
    assert_eq!(listed["total"], json!(6), "{listed}");
    let order: Vec<(String, String, String, bool)> = listed["items"]
        .as_array()
        .expect("pairs")
        .iter()
        .map(|pair| {
            (
                pair["old_album"]["id"].as_str().expect("old").to_owned(),
                pair["new_album"]["id"].as_str().expect("new").to_owned(),
                pair["reason"].as_str().expect("reason").to_owned(),
                pair["editions_differ"].as_bool().expect("differ"),
            )
        })
        .collect();
    let expect = |old: &str, new: &str, reason: &str, differ: bool| {
        (id(old), id(new), reason.to_owned(), differ)
    };
    assert_eq!(
        order,
        vec![
            expect("f-old", "f-new", "tracks_elsewhere", false),
            expect("e-old", "e-new", "chosen_matches_differ", true),
            expect("d-old", "d-new", "custom_edition", false),
            expect("c-old", "c-new", "tracks_elsewhere", false),
            expect("b-old", "b-new", "chosen_matches_differ", true),
            expect("a-old", "a-new", "chosen_matches_differ", true),
        ]
    );
    let shown_a = &listed["items"][5];
    assert_eq!(
        shown_a["old_album"]["edition"],
        json!({"release_group_mbid": "rg-a", "release_mbid": "rel-a-old", "chosen": true,
               "custom": false})
    );
    assert_eq!(
        shown_a["old_album"]["identity_token"],
        json!("3:manual:rg-a:rel-a-old:0")
    );
    assert_eq!(shown_a["old_album"]["track_count"], json!(1));
    assert_eq!(
        listed["items"][2]["old_album"]["edition"]["custom"],
        json!(true)
    );
    // An album's own pairs, a page at a time.
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/retag-pairs?album_id={a_new}&limit=1"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1), "{body}");
    assert_eq!(body["items"][0]["old_album"]["id"], json!(a_old));
    assert_eq!(body["next_cursor"], json!(null));

    // Refusals change nothing.
    let before = pair_snapshot(&db, &a_old, &a_new);
    let refusals = [
        (
            json!({"keep_edition_of": a_new, "expected_identity_tokens": {&a_old: token(&a_old)}}),
            StatusCode::BAD_REQUEST,
            "RETAG_PAIR_REVISIONS_REQUIRED",
        ),
        (
            json!({"expected_identity_tokens": {&a_old: token(&a_old), &a_new: token(&a_new)}}),
            StatusCode::BAD_REQUEST,
            "KEEP_EDITION_REQUIRED",
        ),
        (
            json!({"keep_edition_of": a_old,
                   "expected_identity_tokens": {&a_old: "2", &a_new: token(&a_new)}}),
            StatusCode::CONFLICT,
            "STALE_REVISION",
        ),
    ];
    for (body, status, code) in refusals {
        let (got, answer) = app.call("POST", &join_a, &headers, Some(body)).await;
        assert_eq!(got, status, "{answer}");
        assert_eq!(answer["error"]["code"], json!(code));
        assert_eq!(pair_snapshot(&db, &a_old, &a_new), before, "{code}");
    }

    // An edition dropped and another chosen at the same revision since the
    // card was shown: the card's token no longer matches.
    let shown = json!({"keep_edition_of": a_old,
                       "expected_identity_tokens": {&a_old: token(&a_old), &a_new: token(&a_new)}});
    let swap = |release: &str| {
        format!(
            "DELETE FROM local_album_external_identities WHERE local_album_id = '{a_old}'; {}",
            choose("a-old", "rg-a", release)
        )
    };
    app.seed(swap("'rel-a-other'")).await;
    let (status, body) = app.call("POST", &join_a, &headers, Some(shown)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    app.seed(swap("'rel-a-old'")).await;
    assert_eq!(pair_snapshot(&db, &a_old, &a_new), before);

    // Keep the old album's edition: it lands on the new album, which
    // takes the old album's id, people's marks and history.
    let keep_old = json!({"keep_edition_of": a_old,
                          "expected_identity_tokens": {&a_old: token(&a_old), &a_new: token(&a_new)}});
    for _ in 0..2 {
        let (status, body) = app
            .call("POST", &join_a, &headers, Some(keep_old.clone()))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!({"album_id": a_new}), "a retry answers the same");
    }
    let alias: String = db
        .query_row(
            "SELECT local_album_id FROM local_album_aliases WHERE alias = ?1",
            [&a_old],
            |row| row.get(0),
        )
        .expect("the old id is an alias");
    assert_eq!(alias, a_new, "the old id names the album");
    let chosen = choice_row(&db, &a_new);
    assert_eq!(
        (
            chosen.0.as_str(),
            chosen.1.as_deref(),
            chosen.2.as_deref(),
            chosen.3
        ),
        ("manual", Some("rel-a-old"), Some("curator"), 1234500.0)
    );
    let reviews = pending_reviews(&db, &a_new);
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0].0, "EDITION_KEPT_BY_JOIN");
    assert!(reviews[0].1.contains("rel-a-new"), "{}", reviews[0].1);
    let queued: String = db
        .query_row(
            "SELECT origin FROM test_remaps WHERE local_album_id = ?1",
            [&a_new],
            |row| row.get(0),
        )
        .expect("the join asks for the files to be placed");
    assert_eq!(queued, "place_only");
    let count = |sql: &str| -> i64 {
        db.query_row(sql, [&a_new], |row| row.get(0))
            .expect("count")
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM library_retag_pairs WHERE new_album_id = ?1"),
        0
    );
    for sql in [
        "SELECT COUNT(*) FROM catalog_user_favorites WHERE item_id = ?1",
        "SELECT COUNT(*) FROM library_play_history WHERE local_album_id = ?1",
        "SELECT COUNT(*) FROM catalog_playlist_tracks WHERE album_id = ?1",
        "SELECT COUNT(*) FROM library_management_exclusions WHERE local_album_id = ?1",
        "SELECT COUNT(*) FROM library_album_takeovers WHERE local_album_id = ?1",
    ] {
        assert_eq!(count(sql), 1, "{sql}");
    }

    // The album's history tells the join, and who asked as each caller
    // may know it; the old id is no album of its own any more.
    let old_title: String = db
        .query_row(
            "SELECT title FROM local_albums WHERE id = ?1",
            [&a_old],
            |row| row.get(0),
        )
        .expect("old title");
    let history_a = format!("/api/v3/library/albums/{a_new}/history");
    for (auth, by) in [
        (admin.as_str(), "you"),
        (user.authorization.as_str(), "person"),
    ] {
        let (status, body) = app
            .call("GET", &history_a, &[("authorization", auth)], None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["items"],
            json!([{"kind": "retag_joined", "at": body["items"][0]["at"], "by": by,
                    "track_count": 0, "track_titles": [], "other_album_title": old_title,
                    "undo_id": null}]),
            "{body}"
        );
    }
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{a_old}/history"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("ALBUM_NOT_FOUND"));

    // Keep the new album's: the mirror case.
    let (b_old, b_new) = (id("b-old"), id("b-new"));
    let b_chosen = choice_row(&db, &b_new);
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/retag-pairs/{b_old}/{b_new}/join"),
            &headers,
            Some(json!({"keep_edition_of": b_new,
                        "expected_identity_tokens": {&b_old: token(&b_old), &b_new: token(&b_new)}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], json!(b_new));
    assert_eq!(
        choice_row(&db, &b_new),
        b_chosen,
        "the kept edition is as it was"
    );
    let reviews = pending_reviews(&db, &b_new);
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0].0, "EDITION_KEPT_BY_JOIN");
    assert!(reviews[0].1.contains("rel-b-old"), "{}", reviews[0].1);

    // Open work on the old album holds the join back, changing nothing;
    // once it is gone the split joins without an edition to choose.
    let (c_old, c_new) = (id("c-old"), id("c-new"));
    let join_c = format!("/api/v3/library/retag-pairs/{c_old}/{c_new}/join");
    let plain = json!({"expected_identity_tokens": {&c_old: token(&c_old), &c_new: token(&c_new)}});
    let before = pair_snapshot(&db, &c_old, &c_new);
    let (status, body) = app
        .call("POST", &join_c, &headers, Some(plain.clone()))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["message"],
        json!(
            "One of these albums has an open preview or a running operation. Finish or \
             discard it, then merge."
        )
    );
    assert_eq!(pair_snapshot(&db, &c_old, &c_new), before);
    app.seed("UPDATE library_contribution_drafts SET state = 'cancelled' WHERE id = 'draft-c'")
        .await;
    let (status, body) = app.call("POST", &join_c, &headers, Some(plain)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], json!(c_new));

    // A custom edition on the old album does not carry over; the new
    // album's chosen edition stays and the manifest is kept.
    let (d_old, d_new) = (id("d-old"), id("d-new"));
    let d_chosen = choice_row(&db, &d_new);
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/retag-pairs/{d_old}/{d_new}/join"),
            &headers,
            Some(
                json!({"expected_identity_tokens": {&d_old: token(&d_old), &d_new: token(&d_new)}}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(choice_row(&db, &d_new), d_chosen);
    let reviews = pending_reviews(&db, &d_new);
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0].0, "EDITION_CLEARED_CUSTOM");
    let total = |sql: &str| -> i64 { db.query_row(sql, [], |row| row.get(0)).expect("count") };
    assert_eq!(
        total("SELECT COUNT(*) FROM library_custom_edition_active"),
        0
    );
    assert_eq!(
        total("SELECT COUNT(*) FROM library_custom_edition_manifests WHERE id = 'custom-d'"),
        1
    );

    // Dismiss: once, then already; the pair is no longer listed or joined.
    let (e_old, e_new) = (id("e-old"), id("e-new"));
    let dismiss_e = format!("/api/v3/library/retag-pairs/{e_old}/{e_new}/dismiss");
    for dismissed in [true, false] {
        let (status, body) = app.call("POST", &dismiss_e, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!({"dismissed": dismissed}));
    }
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/retag-pairs/{e_old}/{e_new}/join"),
            &headers,
            Some(json!({"keep_edition_of": e_old,
                        "expected_identity_tokens": {&e_old: token(&e_old), &e_new: token(&e_new)}})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("RETAG_PAIR_DISMISSED"));

    // The new album merged into a third by the album tools: the pair
    // stands for the third album, and the join merges into it.
    let (f_old, f_third) = (id("f-old"), id("f-third"));
    let selection = json!({"track_ids": [track("f-new")], "target_album_id": f_third});
    let (status, preview) = app
        .call(
            "POST",
            "/api/v3/library/albums/merge-preview",
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/albums/merge",
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = list().await;
    assert_eq!(listed["total"], json!(1), "{listed}");
    assert_eq!(listed["items"][0]["old_album"]["id"], json!(f_old));
    assert_eq!(listed["items"][0]["new_album"]["id"], json!(f_third));
    let f_new = id("f-new");
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/retag-pairs/{f_old}/{f_new}/join"),
            &headers,
            Some(
                json!({"expected_identity_tokens": {&f_old: token(&f_old), &f_new: token(&f_new)}}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "a card shown before: {body}");
    assert_eq!(body["error"]["code"], json!("RETAG_PAIR_ALBUM_GONE"));
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/retag-pairs/{f_old}/{f_third}/join"),
            &headers,
            Some(json!({"expected_identity_tokens": {&f_old: token(&f_old), &f_third: token(&f_third)}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], json!(f_third));
    let retired: Option<String> = db
        .query_row(
            "SELECT retired_into_album_id FROM local_albums WHERE id = ?1",
            [&f_old],
            |row| row.get(0),
        )
        .expect("album row");
    assert_eq!(retired, Some(f_third));

    // A custom edition on the new album, dropped for the old album's
    // chosen release, leaves the custom edition's review. A refusal after
    // an edition was dropped puts the edition back.
    let (h_old, h_new, i_old, i_new) = (id("h-old"), id("h-new"), id("i-old"), id("i-new"));
    app.seed(
        &[
            choose("h-old", "rg-h", "'rel-h-old'"),
            choose("h-new", "rg-h", "NULL"),
            format!(
                "INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
                 release_group_mbid, album_title, album_artist_name, source_album_revision, \
                 input_revision, content_hash, sealed_by_user_id, sealed_at) \
                 VALUES ('custom-h', '{h_new}', 1, 'rg-h', 'T', 'A', 1, 'i', 'h', 'curator', \
                 0); INSERT INTO library_custom_edition_active (local_album_id, manifest_id, \
                 activated_at) VALUES ('{h_new}', 'custom-h', 0);"
            ),
            choose("i-old", "rg-i", "'rel-i-old'"),
            choose("i-new", "rg-i", "'rel-i-new'"),
            format!(
                "INSERT INTO library_contribution_drafts (id, local_album_id, \
                 created_by_user_id, state, album_row_revision, input_revision, \
                 local_snapshot_json, resolved_draft_json, source_selection_json, created_at, \
                 updated_at) VALUES ('draft-i', '{i_old}', 'curator', 'ready', 1, 'r1', \
                 '{{}}', '{{}}', '{{}}', 1, 1);"
            ),
            pair("h-old", "h-new", "chosen_matches_differ", 9000),
            pair("i-old", "i-new", "chosen_matches_differ", 9100),
        ]
        .join("\n"),
    )
    .await;
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/retag-pairs/{h_old}/{h_new}/join"),
            &headers,
            Some(json!({"keep_edition_of": h_old,
                        "expected_identity_tokens": {&h_old: token(&h_old), &h_new: token(&h_new)}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reviews = pending_reviews(&db, &h_new);
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0].0, "EDITION_CLEARED_CUSTOM");
    let join_i = format!("/api/v3/library/retag-pairs/{i_old}/{i_new}/join");
    let before = pair_snapshot(&db, &i_old, &i_new);
    let (status, body) = app
        .call(
            "POST",
            &join_i,
            &headers,
            Some(json!({"keep_edition_of": i_old,
                        "expected_identity_tokens": {&i_old: token(&i_old), &i_new: token(&i_new)}})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("RETAG_PAIR_LIVE_WORK"));
    assert_eq!(
        pair_snapshot(&db, &i_old, &i_new),
        before,
        "the dropped edition is back"
    );
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/retag-pairs/{i_old}/{i_new}/dismiss"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // No such pair.
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/retag-pairs/{}/{b_new}/join", id("g-one")),
            &headers,
            Some(json!({"expected_identity_tokens": {}})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let listed = list().await;
    assert_eq!(
        listed,
        json!({"items": [], "next_cursor": null, "total": 0})
    );
    rig.stop().await;
}

/// A person took the match off an album and then retagged its files, which
/// a scan put on a new row that identification matched by itself. Joining
/// the two keeps the person's decline: the automatic match and its track
/// rows go, the join's record names the match it dropped, and
/// identification leaves the album alone. A match a person chose on the
/// new row ends the decline.
#[tokio::test]
async fn a_retag_join_keeps_a_persons_decline() {
    let rig = Rig::start("lib-retag-decline").await;
    let app = &rig.app;
    let admin = app.login_admin().await;
    let headers = [("authorization", admin.as_str())];
    let music = app.config.root_app_dir.join("music");
    for folder in ["a-old", "a-new", "b-old", "b-new"] {
        plant(&music, &format!("{folder}/01.flac"), "flac_full_01.flac");
    }
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    app.scan_library().await;
    let track = |folder: &str| {
        rig.scan_store
            .track_at("music", &format!("{folder}/01.flac"))
            .unwrap()
            .expect("track indexed")
    };
    let id = |folder: &str| {
        rig.scan_store
            .album_for_track(&track(folder))
            .unwrap()
            .expect("album")
    };
    let declined = |folder: &str| {
        format!(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             updated_at) VALUES ('{}', 'unmatched', 'DETACHED_BY_PERSON', 1);",
            id(folder)
        )
    };
    let matched = |folder: &str, source: &str| {
        format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
             VALUES ('{}', 'musicbrainz', 'rg-{folder}', 'rel-{folder}', '{source}', 1, 3); \
             INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
             VALUES ('{}', 'musicbrainz', 'rec-{folder}', 'rel-{folder}', 'rt-{folder}', \
             '{source}', 0);",
            id(folder),
            track(folder)
        )
    };
    let pair = |old: &str, new: &str| {
        format!(
            "INSERT INTO library_retag_pairs (old_album_id, new_album_id, reason, state, \
             recorded_at, updated_at) VALUES ('{}', '{}', 'tracks_elsewhere', 'open', 1, 1);",
            id(old),
            id(new)
        )
    };
    app.seed(
        [
            declined("a-old"),
            matched("a-new", "automatic"),
            pair("a-old", "a-new"),
            declined("b-old"),
            matched("b-new", "manual"),
            pair("b-old", "b-new"),
        ]
        .join("\n"),
    )
    .await;
    let db = app.db();
    // The edition token a card shows for an album, from its stored row.
    let token = |album: &str| -> String {
        use rusqlite::OptionalExtension as _;
        db.query_row(
            "SELECT row_revision || ':' || decision_source || ':' || release_group_mbid || ':' \
             || COALESCE(release_mbid, '') || ':0' \
             FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .optional()
        .expect("identity reads")
        .unwrap_or_else(|| "0".to_owned())
    };
    // The album's flag, its edition, and how many of its files have a match.
    let state = |album: &str| -> (Option<String>, Option<String>, i64) {
        use rusqlite::OptionalExtension as _;
        let flag = db
            .query_row(
                "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
                [album],
                |row| row.get(0),
            )
            .optional()
            .expect("flag reads");
        let edition = db
            .query_row(
                "SELECT decision_source || ' ' || release_mbid \
                 FROM local_album_external_identities WHERE local_album_id = ?1",
                [album],
                |row| row.get(0),
            )
            .optional()
            .expect("edition reads");
        let track_rows = db
            .query_row(
                "SELECT COUNT(*) FROM local_track_external_identities i \
                 JOIN local_tracks t ON t.id = i.local_track_id WHERE t.local_album_id = ?1",
                [album],
                |row| row.get(0),
            )
            .expect("track rows read");
        (flag, edition, track_rows)
    };
    let join = |old: &str, new: &str| {
        let (old, new) = (id(old), id(new));
        let body = json!({"expected_identity_tokens": {&old: token(&old), &new: token(&new)}});
        async move {
            let (status, answer) = app
                .call(
                    "POST",
                    &format!("/api/v3/library/retag-pairs/{old}/{new}/join"),
                    &headers,
                    Some(body),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(answer, json!({"album_id": new}));
        }
    };

    let a_new = id("a-new");
    join("a-old", "a-new").await;
    assert_eq!(
        state(&a_new),
        (Some("DETACHED_BY_PERSON".to_owned()), None, 0),
        "the decline follows the files and the automatic match goes"
    );
    let after: String = db
        .query_row(
            "SELECT after_json FROM library_catalog_actions \
             WHERE local_album_id = ?1 AND action_kind = 'merge_album'",
            [&a_new],
            |row| row.get(0),
        )
        .expect("the join is recorded");
    let after: Value = serde_json::from_str(&after).expect("after reads");
    assert_eq!(after["decline_carried"], json!(true), "{after}");
    assert_eq!(
        after["dropped_match"],
        json!({"release_group_mbid": "rg-a-new", "release_mbid": "rel-a-new"}),
        "{after}"
    );

    let b_new = id("b-new");
    join("b-old", "b-new").await;
    assert_eq!(
        state(&b_new),
        (None, Some("manual rel-b-new".to_owned()), 1),
        "a person's match on the new row ends the decline"
    );

    rig.release_identification();
    rig.identification_idle(&a_new).await;
    assert_eq!(
        state(&a_new),
        (Some("DETACHED_BY_PERSON".to_owned()), None, 0),
        "identification leaves a declined album alone"
    );
    rig.stop().await;
}
