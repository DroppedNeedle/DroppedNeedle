use super::helpers::*;
use droppedneedle_kernel::test_support::ManualClock;

const RG_1: &str = "33333333-3333-4333-8333-333333333333";

/// Forgetting an empty album deletes its catalog rows (plus retired
/// predecessors, tracks, identities, custom edition and album-scoped actions),
/// leaves plays unlinked, unlinks playlist entries (preserving hybrid sources
/// and setting album_id to the release group), preserves artist-scoped catalog
/// actions, and never touches files on disk.
#[tokio::test]
async fn manual_forget_empty_album_deletes_rows_preserves_plays_and_unlinks_playlists() {
    let rig = Rig::start("lib-forget-happy").await;
    let auth = rig.app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let admin_id: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE role = 'admin'",
            [],
            |row| row.get(0),
        )
        .expect("admin id");

    let disk_file = rig
        .app
        .config
        .library_db_path
        .parent()
        .expect("data dir")
        .join("untouched.flac");
    std::fs::write(&disk_file, b"untouched-bytes").expect("disk file");

    rig.scan_store
        .db()
        .run_sql(&format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar1', 'Artist', 'artist', 'person', 1000, 1000);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
             album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('al-live', 'r1', 'g-live', 'Empty Album', 'empty album', 'ar1', 'automatic', 1000, 1000),
                    ('al-prev', 'r1', 'g-prev', 'Old Album', 'old album', 'ar1', 'automatic', 900, 900);
         UPDATE local_albums SET retired_into_album_id = 'al-live' WHERE id = 'al-prev';
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             album_title, album_title_folded, file_format, ingest_source, imported_at,
             membership_source, availability, missing_at)
             VALUES ('tr-1', 'al-live', 'r1', '{disk}', 'a/01.flac', 'h1', 15, 0, 's1',
                 'Track One', 'track one', 'Empty Album', 'empty album', 'flac', 'scan', 1000,
                 'automatic', 'missing', 1000),
                    ('tr-prev', 'al-prev', 'r1', '{disk}.prev', 'a/00.flac', 'h0', 15, 0, 's0',
                 'Track Zero', 'track zero', 'Old Album', 'old album', 'flac', 'scan', 900,
                 'automatic', 'missing', 900);
         INSERT INTO library_identification_attempts (id, local_album_id, trigger,
             input_tag_revision, input_policy_revision, input_file_revision,
             matcher_version, state, terminal_reason_code, started_at, completed_at)
             VALUES ('att-1', 'al-live', 'scan', 't', 'p', 'f', 'm', 'identified', 'OK', 1000, 1001);
         INSERT INTO local_artist_external_identities (local_artist_id, provider, provider_artist_id,
             decision_source, attempt_id, selected_at)
             VALUES ('ar1', 'musicbrainz', '55555555-5555-4555-8555-555555555555',
                 'automatic', 'att-1', 1000);
         INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid,
             release_mbid, decision_source, attempt_id, selected_at)
             VALUES ('al-live', 'musicbrainz', '{RG_1}', '{REL_1}', 'manual', 'att-1', 1000);
         INSERT INTO local_track_external_identities (local_track_id, provider, recording_mbid,
             release_mbid, release_track_mbid, decision_source, attempt_id, selected_at)
             VALUES ('tr-1', 'musicbrainz', '66666666-6666-4666-8666-666666666666',
                 '{REL_1}', '77777777-7777-4777-8777-777777777777', 'manual', 'att-1', 1000);
         INSERT INTO library_custom_edition_manifests (id, local_album_id, version,
             release_group_mbid, album_title, album_artist_name, source_album_revision,
             input_revision, content_hash, sealed_by_user_id, sealed_at)
             VALUES ('cm-1', 'al-live', 1, '{RG_1}', 'Empty Album', 'Artist', 1, 'i', 'h', '{admin_id}', 1000);
         INSERT INTO library_custom_edition_tracks (manifest_id, ordinal, local_track_id,
             source_track_revision, stat_revision, tag_revision, title, artist_name,
             album_title, album_artist_name, disc_number, track_number)
             VALUES ('cm-1', 0, 'tr-1', 1, 's1', 'tg1', 'Track One', 'Artist', 'Empty Album', 'Artist', 1, 1);
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at)
             VALUES ('al-live', 'cm-1', 1000);
         INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id,
             local_artist_id, track_name, artist_name, album_name, played_at)
             VALUES ('play-1', '{admin_id}', 'tr-1', 'al-live', 'ar1',
                 'Track One', 'Artist', 'Empty Album', 2000);
         INSERT INTO catalog_playlists (id, user_id, name, created_at, updated_at)
             VALUES ('pl-1', '{admin_id}', 'Mix', 1000, 1000);
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name,
             album_name, album_id, track_source_id, cover_url, source_type, available_sources,
             library_file_id, created_at)
             VALUES ('pt-local', 'pl-1', 0, 'Track One', 'Artist', 'Empty Album', 'al-live',
                 'tr-1', '/api/v3/library/albums/al-live/cover', 'local', '[\"local\"]', 'tr-1', 1000),
                    ('pt-hybrid', 'pl-1', 1, 'Track One', 'Artist', 'Empty Album', 'al-live',
                 'jf-99', 'https://example.com/keep.jpg', 'jellyfin', '[\"local\",\"jellyfin\"]', 'tr-1', 1001),
                    ('pt-art', 'pl-1', 2, 'Track Art', 'Artist', 'Empty Album', 'al-other',
                 'jf-98', '/api/v3/library/albums/al-live/artwork?size=250', 'jellyfin', '[\"jellyfin\"]', NULL, 1002),
                    ('pt-sib-zero', 'pl-1', 3, 'Sibling Zero', 'Artist', 'Other', 'al-live0',
                 'jf-97', '/api/v3/library/albums/al-live0/artwork', 'jellyfin', '[\"jellyfin\"]', NULL, 1003),
                    ('pt-sib-two', 'pl-1', 4, 'Sibling Two', 'Artist', 'Other', 'al-live2',
                 'jf-96', '/api/v3/library/albums/al-live2/artwork', 'jellyfin', '[\"jellyfin\"]', NULL, 1004),
                    ('pt-no-slash', 'pl-1', 5, 'No Slash', 'Artist', 'Other', 'al-other',
                 'jf-95', '/api/v3/library/albums/al-live', 'jellyfin', '[\"jellyfin\"]', NULL, 1005);
         INSERT INTO library_catalog_actions (id, actor_user_id, action_kind, local_artist_id,
             local_album_id, local_track_id, before_json, after_json, reason_code, created_at)
             VALUES ('act-artist', '{admin_id}', 'artist_link_set', 'ar1', 'al-live', 'tr-1', '{{}}', '{{}}', 'LINK', 1000),
                    ('act-album', '{admin_id}', 'edition_choice', NULL, 'al-live', NULL, '{{}}', '{{}}', 'CHOSEN', 1000);
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at)
             VALUES ('{admin_id}', 'album', 'al-live', 1000),
                    ('{admin_id}', 'track', 'tr-1', 1000);
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
             VALUES ('{admin_id}', 'album', 'al-live', 4, 1000),
                    ('{admin_id}', 'track', 'tr-1', 5, 1000);",
        disk = disk_file.display(),
    ))
        .expect("seed");

    let (status, detail) = rig
        .app
        .call("GET", "/api/v3/library/albums/al-live", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["can_forget"], true,
        "empty album should be forgettable: {detail}"
    );
    let rev = detail["row_revision"].as_i64().expect("row_revision");
    let list_rev = detail["listing_revision"]
        .as_i64()
        .expect("listing_revision");

    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-live/forget",
            &headers,
            Some(json!({
                "expected_revision": rev,
                "expected_listing_revision": list_rev,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "al-live");
    let mut tracks: Vec<&str> = body["forgotten_track_ids"]
        .as_array()
        .expect("forgotten_track_ids")
        .iter()
        .map(|v| v.as_str().expect("id"))
        .collect();
    tracks.sort();
    assert_eq!(tracks, vec!["tr-1", "tr-prev"]);

    let db = rig.app.db();
    let albums_left: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM local_albums WHERE id IN ('al-live', 'al-prev')",
            [],
            |r| r.get(0),
        )
        .expect("albums");
    assert_eq!(albums_left, 0);
    let tracks_left: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM local_tracks WHERE id IN ('tr-1', 'tr-prev')",
            [],
            |r| r.get(0),
        )
        .expect("tracks");
    assert_eq!(tracks_left, 0);

    let (play_track, play_album, play_artist): (Option<String>, Option<String>, Option<String>) = db
        .query_row(
            "SELECT local_track_id, local_album_id, local_artist_id FROM library_play_history WHERE id = 'play-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("play row kept");
    assert_eq!(play_track, None);
    assert_eq!(play_album, None);
    assert_eq!(play_artist.as_deref(), Some("ar1"));

    struct PlaylistTrackRow {
        source_type: String,
        library_file_id: Option<String>,
        track_source_id: Option<String>,
        available_sources: Option<String>,
        album_id: Option<String>,
        cover_url: Option<String>,
    }
    let local_row = db
        .query_row(
            "SELECT source_type, library_file_id, track_source_id, available_sources, album_id, cover_url \
             FROM catalog_playlist_tracks WHERE id = 'pt-local'",
            [],
            |r| {
                Ok(PlaylistTrackRow {
                    source_type: r.get(0)?,
                    library_file_id: r.get(1)?,
                    track_source_id: r.get(2)?,
                    available_sources: r.get(3)?,
                    album_id: r.get(4)?,
                    cover_url: r.get(5)?,
                })
            },
        )
        .expect("local playlist row");
    assert_eq!(local_row.source_type, "");
    assert_eq!(local_row.library_file_id, None);
    assert_eq!(local_row.track_source_id, None);
    assert_eq!(local_row.available_sources.as_deref(), Some("[]"));
    assert_eq!(local_row.album_id.as_deref(), Some(RG_1));
    assert_eq!(local_row.cover_url, None);

    let (h_src, h_lib_file, h_avail, h_alb, h_cover): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = db
        .query_row(
            "SELECT source_type, library_file_id, available_sources, album_id, cover_url \
             FROM catalog_playlist_tracks WHERE id = 'pt-hybrid'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .expect("hybrid playlist row");
    assert_eq!(h_src, "jellyfin");
    assert_eq!(h_lib_file, None);
    assert_eq!(h_avail.as_deref(), Some("[\"jellyfin\"]"));
    assert_eq!(h_alb.as_deref(), Some(RG_1));
    assert_eq!(h_cover.as_deref(), Some("https://example.com/keep.jpg"));

    for (entry_id, expected_cover) in [
        ("pt-art", None),
        (
            "pt-sib-zero",
            Some("/api/v3/library/albums/al-live0/artwork"),
        ),
        (
            "pt-sib-two",
            Some("/api/v3/library/albums/al-live2/artwork"),
        ),
        ("pt-no-slash", Some("/api/v3/library/albums/al-live")),
    ] {
        let cover: Option<String> = db
            .query_row(
                "SELECT cover_url FROM catalog_playlist_tracks WHERE id = ?1",
                [entry_id],
                |r| r.get(0),
            )
            .expect("boundary playlist row");
        assert_eq!(
            cover.as_deref(),
            expected_cover,
            "CLEAR_PLAYLIST_ALBUM_COVERS boundary for {entry_id}"
        );
    }

    let (act_artist, act_album, act_track): (Option<String>, Option<String>, Option<String>) = db
        .query_row(
            "SELECT local_artist_id, local_album_id, local_track_id FROM library_catalog_actions WHERE id = 'act-artist'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("artist action preserved");
    assert_eq!(act_artist.as_deref(), Some("ar1"));
    assert_eq!(act_album, None);
    assert_eq!(act_track, None);
    let album_action_left: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_catalog_actions WHERE id = 'act-album'",
            [],
            |r| r.get(0),
        )
        .expect("album action gone");
    assert_eq!(album_action_left, 0);

    let artist_attempt: Option<String> = db
        .query_row(
            "SELECT attempt_id FROM local_artist_external_identities WHERE local_artist_id = 'ar1'",
            [],
            |r| r.get(0),
        )
        .expect("artist identity kept");
    assert_eq!(artist_attempt, None);
    let favs_left: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_favorites \
             WHERE (item_kind = 'album' AND item_id = 'al-live') \
             OR (item_kind = 'track' AND item_id = 'tr-1')",
            [],
            |r| r.get(0),
        )
        .expect("favorites gone");
    let ratings_left: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_ratings \
             WHERE (item_kind = 'album' AND item_id = 'al-live') \
             OR (item_kind = 'track' AND item_id = 'tr-1')",
            [],
            |r| r.get(0),
        )
        .expect("ratings gone");
    assert_eq!(favs_left, 0);
    assert_eq!(ratings_left, 0);
    assert_eq!(
        std::fs::read(&disk_file).expect("disk file untouched"),
        b"untouched-bytes"
    );

    drop(db);
    rig.stop().await;
}

/// Forgetting refuses indexed albums, albums with recycle-bin put-back still
/// offered, albums with unsettled publish journal rows (including via
/// replaced_track_id), albums referenced by another album's custom edition,
/// stale revisions, non-canonical MBIDs, and non-admins; once resolved or
/// compensated it succeeds and moves album marks to an accepted live sibling.
#[tokio::test]
async fn manual_forget_refusals_and_mark_transfer() {
    let rig = Rig::start("lib-forget-refuse").await;
    let auth = rig.app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let user = rig.app.login_user("listener").await;
    let user_headers = [("authorization", user.authorization.as_str())];
    let admin_id: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE role = 'admin'",
            [],
            |row| row.get(0),
        )
        .expect("admin id");

    rig.scan_store
        .db()
        .run_sql(&format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar1', 'Artist', 'artist', 'person', 1000, 1000);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
             album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('al-empty', 'r1', 'g-empty', 'Album', 'album', 'ar1', 'automatic', 1000, 1000),
                    ('al-live', 'r1', 'g-live', 'Album', 'album', 'ar1', 'automatic', 2000, 2000);
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             album_title, album_title_folded, file_format, ingest_source, imported_at,
             membership_source, availability, missing_at)
             VALUES ('tr-empty', 'al-empty', 'r1', '/m/e/01.flac', 'e/01.flac', 'h1', 10, 0, 's1',
                 'One', 'one', 'Album', 'album', 'flac', 'scan', 1000, 'automatic', 'indexed', NULL),
                    ('tr-live', 'al-live', 'r1', '/m/l/01.flac', 'l/01.flac', 'h2', 10, 0, 's2',
                 'One', 'one', 'Album', 'album', 'flac', 'scan', 2000, 'automatic', 'indexed', NULL);
         INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid,
             release_mbid, decision_source, selected_at)
             VALUES ('al-empty', 'musicbrainz', '{RG_1}', '{REL_1}', 'manual', 1000),
                    ('al-live', 'musicbrainz', '{RG_1}', '{REL_2}', 'manual', 2000);
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at)
             VALUES ('{admin_id}', 'album', 'al-empty', 1000);
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
             VALUES ('{admin_id}', 'album', 'al-empty', 5, 1000);
         {people}
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at)
             VALUES ('h', 'al-empty', 'added', 1000), ('q', 'al-empty', 'asked', 1000),
                    ('r', 'al-empty', 'removed', 1000);",
        people = people(&["h", "q", "r"]),
    ))
        .expect("seed");

    let read_revs = |app: &TestApp| {
        let db = app.db();
        db.query_row(
            "SELECT row_revision, listing_revision FROM local_albums WHERE id = 'al-empty'",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .expect("revs")
    };

    // 1. Plain user gets 403.
    let (rev, list_rev) = read_revs(&rig.app);
    let (status, _) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-empty/forget",
            &user_headers,
            Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 2. Indexed track -> can_forget false, 409 ALBUM_HAS_FILES.
    let (status, detail) = rig
        .app
        .call("GET", "/api/v3/library/albums/al-empty", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["can_forget"], false);
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-empty/forget",
            &headers,
            Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "ALBUM_HAS_FILES", "{body}");

    // Mark track missing so album is empty.
    rig.scan_store
        .db()
        .run_sql(
            "UPDATE local_tracks SET availability = 'missing', missing_at = 1000 WHERE id = 'tr-empty'",
        )
        .expect("mark missing");

    // 3. Stale revision -> 409 STALE_REVISION.
    let (rev, list_rev) = read_revs(&rig.app);
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-empty/forget",
            &headers,
            Some(json!({ "expected_revision": rev + 99, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "STALE_REVISION", "{body}");

    // 4. Non-canonical release-group MBID -> 409 STALE_REVISION.
    let (status, body) = rig
        .app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{RG_1}/forget"),
            &headers,
            Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "STALE_REVISION", "{body}");

    // 5. Recycle bin put-back still offered -> can_forget false, 409 FORGET_HAS_RECYCLED_FILES.
    rig.scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO library_catalog_actions (id, actor_user_id, action_kind, local_album_id,
                 before_json, after_json, reason_code, created_at)
                 VALUES ('rem-1', '{admin_id}', 'files_recycled', 'al-empty', '{{}}', '{{}}', 'ALBUM_FILES_RECYCLED', 1000);
             INSERT INTO library_publish_journal (id, bundle_id, kind, dest_root, dest_rel,
                 staged, staged_sha256, track_id, state)
                 VALUES ('j-rem', 'rem-1', 'remove', 'r1', 'e/01.flac', 's', 'h', 'tr-empty', 'cleaned');
             INSERT INTO library_publish_replacements (journal_id, replaced_rel, replaced_sha256,
                 replaced_track_id, recycle_to, recycled_at)
                 VALUES ('j-rem', 'e/01.flac', 'h', 'tr-empty', '/bin/1', 1000);"
        ))
        .expect("seed recycle");
    let (_, detail) = rig
        .app
        .call("GET", "/api/v3/library/albums/al-empty", &headers, None)
        .await;
    assert_eq!(detail["can_forget"], false);
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-empty/forget",
            &headers,
            Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "FORGET_HAS_RECYCLED_FILES", "{body}");

    // Expire recycle bin copy.
    rig.scan_store
        .db()
        .run_sql(
            "UPDATE library_publish_replacements SET expired_at = 2000 WHERE journal_id = 'j-rem'",
        )
        .expect("expire bin");

    // 6. Unsettled publish journal via replaced_track_id (needs_attention unresolved) -> 409 FORGET_PUBLISH_IN_FLIGHT.
    rig.scan_store
        .db()
        .run_sql(
            "INSERT INTO library_publish_journal (id, bundle_id, kind, dest_root, dest_rel,
                 staged, staged_sha256, track_id, state)
                 VALUES ('j-unsettled', 'b-unsettled', 'audio', 'r1', 'l/01.flac', 's', 'h', 'tr-live', 'needs_attention');
             INSERT INTO library_publish_replacements (journal_id, replaced_rel, replaced_sha256,
                 replaced_track_id, recycle_to)
                 VALUES ('j-unsettled', 'e/01.flac', 'h', 'tr-empty', '/bin/2');",
        )
        .expect("seed unsettled");
    let (_, detail) = rig
        .app
        .call("GET", "/api/v3/library/albums/al-empty", &headers, None)
        .await;
    assert_eq!(detail["can_forget"], false);
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-empty/forget",
            &headers,
            Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "FORGET_PUBLISH_IN_FLIGHT", "{body}");

    // Resolve the bundle -> unblocks that check.
    rig.scan_store
        .db()
        .run_sql(
            "INSERT INTO library_publish_resolutions (bundle_id, verified_files, resolved_at) \
             VALUES ('b-unsettled', 1, 3000)",
        )
        .expect("resolve bundle");

    // 6b. Unsettled publish journal via direct track_id (committed / cleanup_pending) -> 409 FORGET_PUBLISH_IN_FLIGHT.
    for state in ["committed", "cleanup_pending"] {
        rig.scan_store
            .db()
            .run_sql(&format!(
                "INSERT INTO library_publish_journal (id, bundle_id, kind, dest_root, dest_rel,
                     staged, staged_sha256, track_id, state)
                     VALUES ('j-direct-{state}', 'b-direct-{state}', 'audio', 'r1', 'e/01.flac',
                         's', 'h', 'tr-empty', '{state}')"
            ))
            .expect("seed direct unsettled");
        let (_, detail) = rig
            .app
            .call("GET", "/api/v3/library/albums/al-empty", &headers, None)
            .await;
        assert_eq!(detail["can_forget"], false, "state={state}");
        let (status, body) = rig
            .app
            .call(
                "POST",
                "/api/v3/library/albums/al-empty/forget",
                &headers,
                Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "FORGET_PUBLISH_IN_FLIGHT", "{body}");
        rig.scan_store
            .db()
            .run_sql(&format!(
                "UPDATE library_publish_journal SET state = 'cleaned' WHERE id = 'j-direct-{state}'"
            ))
            .expect("clean direct unsettled");
    }

    // Also add a compensated journal row to ensure compensated does not block.
    rig.scan_store
        .db()
        .run_sql(
            "INSERT INTO library_publish_journal (id, bundle_id, kind, dest_root, dest_rel,
                 staged, staged_sha256, track_id, state)
                 VALUES ('j-comp', 'b-comp', 'audio', 'r1', 'e/01.flac', 's', 'h', 'tr-empty', 'compensated')",
        )
        .expect("compensated row");

    // 6c. Active live work (contribution draft) -> 409 FORGET_HAS_LIVE_WORK.
    rig.scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO library_contribution_drafts (id, local_album_id, created_by_user_id,
                 state, album_row_revision, input_revision, local_snapshot_json,
                 resolved_draft_json, source_selection_json, created_at, updated_at)
                 VALUES ('cd-1', 'al-empty', '{admin_id}', 'draft', 1, 'i', '{{}}', '{{}}', '{{}}', 1000, 1000)"
        ))
        .expect("seed active draft");
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-empty/forget",
            &headers,
            Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "FORGET_HAS_LIVE_WORK", "{body}");
    rig.scan_store
        .db()
        .run_sql("UPDATE library_contribution_drafts SET state = 'cancelled' WHERE id = 'cd-1'")
        .expect("cancel draft");

    // 7. Surviving album's custom edition references tr-empty -> can_forget false, 409 FORGET_CUSTOM_EDITION_IN_USE.
    rig.scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO library_custom_edition_manifests (id, local_album_id, version,
                 release_group_mbid, album_title, album_artist_name, source_album_revision,
                 input_revision, content_hash, sealed_by_user_id, sealed_at)
                 VALUES ('cm-other', 'al-live', 1, '{RG_1}', 'Album', 'Artist', 1, 'i', 'h', '{admin_id}', 1000);
             INSERT INTO library_custom_edition_tracks (manifest_id, ordinal, local_track_id,
                 source_track_revision, stat_revision, tag_revision, title, artist_name,
                 album_title, album_artist_name, disc_number, track_number)
                 VALUES ('cm-other', 0, 'tr-empty', 1, 's1', 't1', 'One', 'Artist', 'Album', 'Artist', 1, 1);"
        ))
        .expect("seed cross custom edition");
    let (_, detail) = rig
        .app
        .call("GET", "/api/v3/library/albums/al-empty", &headers, None)
        .await;
    assert_eq!(detail["can_forget"], false);
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-empty/forget",
            &headers,
            Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["code"], "FORGET_CUSTOM_EDITION_IN_USE",
        "{body}"
    );

    // Drop the cross-album custom edition ref -> now can_forget is true and forget succeeds!
    rig.scan_store
        .db()
        .run_sql(
            "DELETE FROM library_custom_edition_tracks WHERE manifest_id = 'cm-other';
             DELETE FROM library_custom_edition_manifests WHERE id = 'cm-other';",
        )
        .expect("clear cross custom edition");
    let (_, detail) = rig
        .app
        .call("GET", "/api/v3/library/albums/al-empty", &headers, None)
        .await;
    assert_eq!(detail["can_forget"], true);

    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/al-empty/forget",
            &headers,
            Some(json!({ "expected_revision": rev, "expected_listing_revision": list_rev })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Album favorite & rating moved to al-live with a MARKS_FOLLOWED_TO_COPY audit row.
    let db = rig.app.db();
    let fav_on_live: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_favorites \
             WHERE user_id = ?1 AND item_kind = 'album' AND item_id = 'al-live'",
            [&admin_id],
            |r| r.get(0),
        )
        .expect("fav");
    let rating_on_live: i64 = db
        .query_row(
            "SELECT rating FROM catalog_user_ratings \
             WHERE user_id = ?1 AND item_kind = 'album' AND item_id = 'al-live'",
            [&admin_id],
            |r| r.get(0),
        )
        .expect("rating");
    let audit_rows: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_catalog_actions \
             WHERE local_album_id = 'al-live' AND reason_code = 'MARKS_FOLLOWED_TO_COPY'",
            [],
            |r| r.get(0),
        )
        .expect("audit");
    assert_eq!(fav_on_live, 1);
    assert_eq!(rating_on_live, 5);
    assert_eq!(audit_rows, 1);
    assert_eq!(
        libraries_holding(&db, "al-live"),
        ["h added", "q asked"],
        "the copy joins the libraries that held the forgotten album; a removal stays behind"
    );
    assert!(
        libraries_holding(&db, "al-empty").is_empty(),
        "rows go with the album"
    );

    drop(db);
    rig.stop().await;
}

/// The repairs worker auto-prunes empty duplicate copies when both are
/// accepted on the same release group: waiting 24h for an active root, pruning
/// immediately when the root was removed, moving album marks first, and
/// refusing excluded tracks, unconfirmed/doubted matches, offered recycle-bin
/// removals, or unreadable library settings.
#[tokio::test]
async fn auto_prune_empty_duplicate_copies_respects_guards_and_moves_marks() {
    let now_ms: i64 = 1_700_000_000_000;
    let clock = Arc::new(ManualClock::at(now_ms));
    let (_scratch, library, music) = bare_library_at("lib-auto-prune", None, clock.clone()).await;
    std::fs::create_dir_all(&music).expect("music dir");
    add_music_root(&library, &music).await;
    add_admin(&library);

    let db = library.scan_store.db();
    db.run_sql(&format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar1', 'Artist', 'artist', 'person', 1000, 1000);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
             album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('al-live', 'music', 'g-live', 'Album', 'album', 'ar1', 'automatic', 1000, 1000),
                    ('al-recent', 'music', 'g-recent', 'Album', 'album', 'ar1', 'automatic', 1001, 1001),
                    ('al-removed-root', 'old-root', 'g-old', 'Album', 'album', 'ar1', 'automatic', 1002, 1002),
                    ('al-excluded', 'music', 'g-excl', 'Album', 'album', 'ar1', 'automatic', 1003, 1003),
                    ('al-doubted', 'music', 'g-doubt', 'Album', 'album', 'ar1', 'automatic', 1004, 1004),
                    ('al-binned', 'music', 'g-bin', 'Album', 'album', 'ar1', 'automatic', 1005, 1005);
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             album_title, album_title_folded, file_format, ingest_source, imported_at,
             membership_source, availability, missing_at)
             VALUES ('t-live', 'al-live', 'music', '/m/l/01.flac', 'l/01.flac', 'hl', 10, 0, 'sl',
                 'One', 'one', 'Album', 'album', 'flac', 'scan', 1000, 'automatic', 'indexed', NULL),
                    ('t-recent', 'al-recent', 'music', '/m/r/01.flac', 'r/01.flac', 'hr', 10, 0, 'sr',
                 'One', 'one', 'Album', 'album', 'flac', 'scan', 1001, 'automatic', 'missing', {now_ms}),
                    ('t-old', 'al-removed-root', 'old-root', '/o/01.flac', 'o/01.flac', 'ho', 10, 0, 'so',
                 'One', 'one', 'Album', 'album', 'flac', 'scan', 1002, 'automatic', 'missing', {now_ms}),
                    ('t-excl', 'al-excluded', 'music', '/m/x/01.flac', 'x/01.flac', 'hx', 10, 0, 'sx',
                 'One', 'one', 'Album', 'album', 'flac', 'scan', 1003, 'automatic', 'excluded', NULL),
                    ('t-doubt', 'al-doubted', 'music', '/m/d/01.flac', 'd/01.flac', 'hd', 10, 0, 'sd',
                 'One', 'one', 'Album', 'album', 'flac', 'scan', 1004, 'automatic', 'missing', 1000),
                    ('t-bin', 'al-binned', 'music', '/m/b/01.flac', 'b/01.flac', 'hb', 10, 0, 'sb',
                 'One', 'one', 'Album', 'album', 'flac', 'scan', 1005, 'automatic', 'missing', 1000);
         INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid,
             release_mbid, decision_source, selected_at)
             VALUES ('al-live', 'musicbrainz', '{RG_1}', '{REL_1}', 'manual', 1000),
                    ('al-recent', 'musicbrainz', '{RG_1}', '{REL_2}', 'manual', 1001),
                    ('al-removed-root', 'musicbrainz', '{RG_1}', '{REL_2}', 'manual', 1002),
                    ('al-excluded', 'musicbrainz', '{RG_1}', '{REL_2}', 'manual', 1003),
                    ('al-doubted', 'musicbrainz', '{RG_1}', '{REL_2}', 'automatic', 1004),
                    ('al-binned', 'musicbrainz', '{RG_1}', '{REL_2}', 'manual', 1005);
         INSERT INTO library_album_match_state (local_album_id, state, reason_code,
             release_mbid, candidates_json, updated_at)
             VALUES ('al-doubted', 'unconfirmed', 'NAMED_GROUP_DIFFERS', '{REL_2}', '[]', 1004);
         INSERT INTO library_catalog_actions (id, actor_user_id, action_kind, local_album_id,
             before_json, after_json, reason_code, created_at)
             VALUES ('rem-bin', 'admin', 'files_recycled', 'al-binned', '{{}}', '{{}}', 'ALBUM_FILES_RECYCLED', 1005);
         INSERT INTO library_publish_journal (id, bundle_id, kind, dest_root, dest_rel,
             staged, staged_sha256, track_id, state)
             VALUES ('j-bin', 'rem-bin', 'remove', 'music', 'b/01.flac', 's', 'h', 't-bin', 'cleaned');
         INSERT INTO library_publish_replacements (journal_id, replaced_rel, replaced_sha256,
             replaced_track_id, recycle_to, recycled_at)
             VALUES ('j-bin', 'b/01.flac', 'h', 't-bin', '/bin/b1', 1005);
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at)
             VALUES ('admin', 'album', 'al-recent', 1001);
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
             VALUES ('admin', 'album', 'al-recent', 4, 1001);",
    ))
    .expect("seed");

    let exists = |id: &str| -> bool {
        db.query_i64(&format!(
            "SELECT COUNT(*) FROM local_albums WHERE id = '{id}'"
        ))
        .expect("exists")
            > 0
    };

    let worker = crate::common::library::repair_worker(&library);
    // Pass 1 (at t=0): removed-root duplicate is pruned immediately; recent (<24h),
    // excluded, doubted, and binned duplicates all stay.
    worker.run_next("worker").await.expect("run 1");
    assert!(
        !exists("al-removed-root"),
        "removed-root empty duplicate pruned immediately"
    );
    assert!(exists("al-recent"), "active-root empty duplicate waits 24h");
    assert!(exists("al-excluded"), "excluded album kept");
    assert!(exists("al-doubted"), "doubted match kept");
    assert!(exists("al-binned"), "offered recycle bin removal kept");

    // Advance 25 hours, but corrupt library settings first -> pass must skip pruning!
    clock.advance(25 * 3600 * 1000);
    let saved_json = library
        .settings
        .store()
        .stored_text("library_settings")
        .expect("stored library_settings");
    library
        .settings
        .store()
        .replace_stored_for_test("library_settings", "{\"library_roots\":\"corrupt\"}")
        .expect("corrupt config");
    worker.run_next("worker").await.expect("run broken");
    assert!(
        exists("al-recent"),
        "unreadable library settings must skip auto-prune"
    );

    // Restore library settings -> now al-recent (>24h missing) is pruned and its
    // album heart and rating move to al-live.
    library
        .settings
        .store()
        .replace_stored_for_test("library_settings", &saved_json)
        .expect("restore config");
    worker.run_next("worker").await.expect("run 2");
    assert!(
        !exists("al-recent"),
        "active-root empty duplicate pruned after 24h"
    );
    assert!(exists("al-live"), "live copy remains");
    assert!(exists("al-excluded"), "excluded album still kept");
    assert!(exists("al-doubted"), "doubted match still kept");
    assert!(
        exists("al-binned"),
        "offered recycle bin removal still kept"
    );

    let fav_moved: i64 = db
        .query_i64(
            "SELECT COUNT(*) FROM catalog_user_favorites \
             WHERE user_id = 'admin' AND item_kind = 'album' AND item_id = 'al-live'",
        )
        .expect("fav");
    let rating_moved: i64 = db
        .query_i64(
            "SELECT rating FROM catalog_user_ratings \
             WHERE user_id = 'admin' AND item_kind = 'album' AND item_id = 'al-live'",
        )
        .expect("rating");
    let audit_rows: i64 = db
        .query_i64(
            "SELECT COUNT(*) FROM library_catalog_actions \
             WHERE local_album_id = 'al-live' AND reason_code = 'MARKS_FOLLOWED_TO_COPY'",
        )
        .expect("audit");
    assert_eq!(fav_moved, 1);
    assert_eq!(rating_moved, 4);
    assert_eq!(audit_rows, 1);
}
