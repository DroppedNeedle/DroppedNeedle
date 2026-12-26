use std::sync::atomic::{AtomicUsize, Ordering};

use droppedneedle_library::matching::ReleaseMedium;
use droppedneedle_library::tags::TagField;
use droppedneedle_library::tags::save::TagEdit;
use droppedneedle_library::test_support::save_tags;
use rusqlite::params;

use super::helpers::*;

const GROUP_STUNT: &str = "33333333-3333-4333-8333-333333333333";
const REL_US: &str = "44444444-4444-4444-8444-444444444441";
const REL_EU: &str = "44444444-4444-4444-8444-444444444442";
const ARTIST_ID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const REC_1: &str = "55555555-5555-4555-8555-555555555501";
const REC_2: &str = "55555555-5555-4555-8555-555555555502";

fn tag(field: TagField, value: impl Into<String>) -> TagEdit {
    TagEdit::new(field, vec![value.into()])
}

/// Plant one FLAC file under `folder/0n.flac` with clean tags and no
/// MusicBrainz release ID (optional recording ID so single-track albums
/// pass the lone-candidate quorum cleanly).
fn plant_track(
    root: &Path,
    folder: &str,
    fixture: &str,
    file_name: &str,
    title: &str,
    track_number: u32,
    recording_mbid: Option<&str>,
) -> String {
    let rel = format!("{folder}/{file_name}");
    let path = plant(root, &rel, fixture);
    let mut tags = vec![
        tag(TagField::AlbumArtist, "The Lanterns"),
        tag(TagField::Artist, "The Lanterns"),
        tag(TagField::Album, "Night Shift"),
        tag(TagField::Title, title),
        tag(TagField::TrackNumber, track_number.to_string()),
        tag(TagField::DiscNumber, "1"),
        // Clear any fixture MusicBrainz IDs so the test controls identity.
        TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
        TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        TagEdit::new(TagField::MusicBrainzAlbumArtistId, Vec::new()),
        TagEdit::new(TagField::MusicBrainzArtistId, Vec::new()),
    ];
    if let Some(rec) = recording_mbid {
        tags.push(tag(TagField::MusicBrainzRecordingId, rec));
    } else {
        tags.push(TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()));
    }
    save_tags(&path, &tags).expect("tags saved");
    rel
}

/// Build a 2-track release in `GROUP_STUNT` with the given id, country,
/// and per-track lengths in milliseconds.
fn two_track_release(id: &str, country: &str, len1_ms: u64, len2_ms: u64) -> Release {
    Release {
        id: id.to_owned(),
        release_group_id: GROUP_STUNT.to_owned(),
        title: "Night Shift".to_owned(),
        artists: vec![CreditedArtist {
            id: ARTIST_ID.to_owned(),
            name: "The Lanterns".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2019-05-01".to_owned()),
        country: Some(country.to_owned()),
        status: Some("Official".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 2,
        }],
        tracks: vec![
            ReleaseTrack {
                id: format!("{id}-t1"),
                recording_id: REC_1.to_owned(),
                title: "Lamplight".to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(len1_ms),
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
            ReleaseTrack {
                id: format!("{id}-t2"),
                recording_id: REC_2.to_owned(),
                title: "Blue Hour".to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: 2,
                absolute_position: 2,
                length_ms: Some(len2_ms),
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
        ],
        ..Release::default()
    }
}

fn track_len_ms(store: &SqliteIdentifyStore, album_id: &str) -> u64 {
    let facts = store.album_facts(album_id).unwrap().expect("album facts");
    let secs = facts.tracks[0]
        .duration_exact
        .or_else(|| facts.tracks[0].duration_secs.map(|s| s as f64))
        .unwrap_or(1.0);
    (secs * 1000.0).round() as u64
}

fn retired_into(app: &TestApp, album_id: &str) -> Option<String> {
    app.db()
        .query_row(
            "SELECT retired_into_album_id FROM local_albums WHERE id = ?1",
            params![album_id],
            |row| row.get(0),
        )
        .expect("album row")
}

fn indexed_track_count(app: &TestApp, album_id: &str) -> i64 {
    app.db()
        .query_row(
            "SELECT COUNT(*) FROM local_tracks \
             WHERE local_album_id = ?1 AND availability = 'indexed'",
            params![album_id],
            |row| row.get(0),
        )
        .expect("track count")
}

/// Two 1-track partial copies of the same release group identified one
/// after the other pick the same edition (loading the sibling's stored
/// release document strictly from SQLite with 0 extra MusicBrainz calls)
/// and immediately join into one 2-track album during identification with
/// no second scan and no retired album left in the automatic management
/// queue.
#[tokio::test]
async fn two_partial_copies_align_on_sibling_edition_and_join_during_identification() {
    let rig = Rig::start("lib-auto-copy-join-identify").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");

    // Plant two 1-track partial copies in separate folders so the scan
    // files them as two separate albums.
    let rel_a = plant_track(
        &music,
        "copy-a",
        "flac_full_01.flac",
        "01.flac",
        "Lamplight",
        1,
        Some(REC_1),
    );
    let rel_b = plant_track(
        &music,
        "copy-b",
        "flac_full_02.flac",
        "02.flac",
        "Blue Hour",
        2,
        Some(REC_2),
    );

    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track_a = rig
        .scan_store
        .track_at("music", &rel_a)
        .unwrap()
        .expect("a");
    let track_b = rig
        .scan_store
        .track_at("music", &rel_b)
        .unwrap()
        .expect("b");
    let album_a = track_album(app, &headers, &track_a).await;
    let album_b = track_album(app, &headers, &track_b).await;
    assert_ne!(album_a, album_b, "scan files separate folders apart");

    // Make album_a the older copy so it is the deterministic survivor.
    app.seed_with(
        "UPDATE local_albums SET created_at = 100 WHERE id = ?1",
        params![album_a],
    )
    .await;
    app.seed_with(
        "UPDATE local_albums SET created_at = 200 WHERE id = ?1",
        params![album_b],
    )
    .await;

    let len1 = track_len_ms(&rig.identify_store, &album_a);
    let len2 = track_len_ms(&rig.identify_store, &album_b);
    let rel_us = two_track_release(REL_US, "US", len1, len2);
    // Europe pressing omits US from copy_b's recall so copy_b can ONLY see
    // REL_US by loading copy_a's stored release document locally from SQLite.
    let rel_eu = two_track_release(REL_EU, "XE", len1, len2);

    // Pause copy_b's job briefly so copy_a identifies first and stores
    // REL_US before copy_b runs.
    app.seed_with(
        "UPDATE library_identify_jobs SET not_before_at = 9999999999999 \
         WHERE local_album_id = ?1",
        params![album_b],
    )
    .await;

    let recall_calls = Arc::new(AtomicUsize::new(0));
    let calls_seen = recall_calls.clone();
    let album_a_id = album_a.clone();
    rig.identify.recall_from(move |facts| {
        calls_seen.fetch_add(1, Ordering::SeqCst);
        if facts.local_album_id == album_a_id {
            RecallResult {
                releases: vec![rel_us.clone()],
                ..RecallResult::default()
            }
        } else {
            // Deliberately omit REL_US from MusicBrainz recall: copy_b
            // must load REL_US strictly from local SQLite, 0 extra calls.
            RecallResult {
                releases: vec![rel_eu.clone()],
                ..RecallResult::default()
            }
        }
    });

    rig.release_identification();
    rig.identified(&album_a, 1).await;

    // Wait for the identify loop to finish album_a's post-attempt tick
    // (artist linking + automatic management queueing) and advance past
    // its heartbeat timestamp so we can wait deterministically for
    // album_b's tick to finish before asserting queue state.
    let job_a_done: i64 = app
        .db()
        .query_row(
            "SELECT updated_at FROM library_identify_jobs WHERE local_album_id = ?1",
            params![album_a],
            |row| row.get(0),
        )
        .expect("album_a job updated_at");
    let hb_after_a = app
        .until("identify tick settles after copy_a", || {
            let hb = app
                .state()
                .jobs
                .supervisor()
                .loops()
                .into_iter()
                .find(|entry| entry.name == "library-identify")
                .and_then(|entry| entry.last_heartbeat_at);
            async move { hb.filter(|&ts| ts >= job_a_done) }
        })
        .await;
    app.until("clock advances past copy_a identify heartbeat", || {
        let now = app.state().jobs.supervisor().clock().now_ms();
        async move { (now > hb_after_a).then_some(()) }
    })
    .await;

    // Now release copy_b's queued identify job.
    app.seed_with(
        "UPDATE library_identify_jobs SET not_before_at = 0 WHERE local_album_id = ?1",
        params![album_b],
    )
    .await;
    app.state()
        .library_services
        .setup
        .wakeups
        .notify("identification");
    rig.identified(&album_b, 1).await;

    // Wait for the identify loop to finish post-attempt work for copy_b
    // (link_and_merge_album_artists + queue_automatic_management) before
    // asserting the retired copy was not re-queued.
    app.until(
        "identify tick finishes post-attempt work after copy_b",
        || {
            let hb = app
                .state()
                .jobs
                .supervisor()
                .loops()
                .into_iter()
                .find(|entry| entry.name == "library-identify")
                .and_then(|entry| entry.last_heartbeat_at);
            async move { hb.filter(|&ts| ts > hb_after_a) }
        },
    )
    .await;

    assert_eq!(
        recall_calls.load(Ordering::SeqCst),
        2,
        "exactly one recall per album, 0 extra MusicBrainz calls for sibling doc"
    );
    assert!(
        rig.identify.documents_asked().is_empty(),
        "0 extra release_document MusicBrainz lookups"
    );
    assert_eq!(
        retired_into(app, &album_b),
        Some(album_a.clone()),
        "copy_b immediately joined into copy_a during identification with no second scan"
    );
    assert_eq!(
        indexed_track_count(app, &album_a),
        2,
        "survivor holds both tracks"
    );
    let survivor_queued: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_management_automatic_queue WHERE local_album_id = ?1",
            params![album_a],
            |row| row.get(0),
        )
        .expect("survivor queue count");
    assert_eq!(
        survivor_queued, 1,
        "survivor copy is queued for automatic management"
    );
    let retired_queued: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_management_automatic_queue WHERE local_album_id = ?1",
            params![album_b],
            |row| row.get(0),
        )
        .expect("queue count");
    assert_eq!(
        retired_queued, 0,
        "retired copy must not be left in library_management_automatic_queue"
    );

    rig.stop().await;
}

/// Two split copies on different editions: choosing the same edition on
/// the second copy immediately merges it into the survivor in the same
/// request, settles pending reviews before retiring, returns the
/// survivor's album_id and join metadata with status.undo_available =
/// false, and keeps undo_copy_join working on the survivor's History.
#[tokio::test]
async fn choosing_same_edition_immediately_joins_copies_and_keeps_undo_copy_join() {
    let rig = Rig::start("lib-choose-immediate-copy-join").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");

    let rel_a = plant_track(
        &music,
        "copy-a",
        "flac_full_01.flac",
        "01.flac",
        "Lamplight",
        1,
        Some(REC_1),
    );
    let rel_b = plant_track(
        &music,
        "copy-b",
        "flac_full_02.flac",
        "02.flac",
        "Blue Hour",
        2,
        Some(REC_2),
    );

    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track_a = rig
        .scan_store
        .track_at("music", &rel_a)
        .unwrap()
        .expect("a");
    let track_b = rig
        .scan_store
        .track_at("music", &rel_b)
        .unwrap()
        .expect("b");
    let album_a = track_album(app, &headers, &track_a).await;
    let album_b = track_album(app, &headers, &track_b).await;

    app.seed_with(
        "UPDATE local_albums SET created_at = 100 WHERE id = ?1",
        params![album_a],
    )
    .await;
    app.seed_with(
        "UPDATE local_albums SET created_at = 200 WHERE id = ?1",
        params![album_b],
    )
    .await;

    let len1 = track_len_ms(&rig.identify_store, &album_a);
    let len2 = track_len_ms(&rig.identify_store, &album_b);
    let rel_us = two_track_release(REL_US, "US", len1, len2);
    let rel_eu = two_track_release(REL_EU, "XE", len1, len2);
    rig.identify.set_recall(RecallResult {
        releases: vec![rel_us.clone(), rel_eu.clone()],
        ..RecallResult::default()
    });

    // Choose REL_US on copy_a and REL_EU on copy_b so they sit on
    // different editions.
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album_a}/edition"),
            &headers,
            Some(json!({
                "release_mbid": REL_US,
                "expected_identity_revision": edition_revision(app, &headers, &album_a).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["joined_copy_count"], json!(0), "{body}");
    assert_eq!(body["joined_into_album_id"], json!(null), "{body}");
    assert_eq!(body["copy_join_blocked"], json!(null), "{body}");

    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album_b}/edition"),
            &headers,
            Some(json!({
                "release_mbid": REL_EU,
                "expected_identity_revision": edition_revision(app, &headers, &album_b).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(retired_into(app, &album_b), None);

    // Seed a pending review on copy_b to verify settle_reviews runs before
    // copy_b retires into copy_a.
    app.seed_with(
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) \
         VALUES ('rev-b', ?1, 'AMBIGUOUS_CANDIDATES', '[]', 'pending', 1, 1)",
        params![album_b],
    )
    .await;
    // One person added copy_a; another added copy_b and a third removed it.
    app.seed(&format!(
        "{} INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('w', '{album_a}', 'added', 10), ('k', '{album_b}', 'added', 10), \
         ('z', '{album_b}', 'removed', 10); \
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at, \
           by_album) SELECT 'z', id, 'removed', 10, 1 FROM local_tracks \
           WHERE local_album_id = '{album_b}';",
        people(&["k", "w", "z"])
    ))
    .await;

    // Now choose REL_US on copy_b: it must immediately join into copy_a!
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album_b}/edition"),
            &headers,
            Some(json!({
                "release_mbid": REL_US,
                "expected_identity_revision": edition_revision(app, &headers, &album_b).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], json!(album_a), "{body}");
    assert_eq!(body["joined_into_album_id"], json!(album_a), "{body}");
    assert_eq!(body["joined_copy_count"], json!(1), "{body}");
    assert_eq!(body["copy_join_blocked"], json!(null), "{body}");
    assert_eq!(body["status"]["album_id"], json!(album_a), "{body}");
    assert_eq!(body["status"]["undo_available"], json!(false), "{body}");

    assert_eq!(retired_into(app, &album_b), Some(album_a.clone()));
    assert_eq!(indexed_track_count(app, &album_a), 2);
    assert_eq!(
        libraries_holding(&app.db(), &album_a),
        ["k added", "w added"]
    );
    assert_eq!(
        libraries_holding(&app.db(), &album_b),
        ["k added", "z removed"],
        "the joined copy keeps its rows for the undo"
    );

    // Pending review on copy_b was settled as approved before retiring.
    let review_state: String = app
        .db()
        .query_row(
            "SELECT state FROM library_identify_reviews WHERE id = 'rev-b'",
            [],
            |row| row.get(0),
        )
        .expect("review row");
    assert_eq!(review_state, "approved", "review settled before retiring");

    // Survivor's History has SAME_EDITION_COPIES_JOINED with a working undo.
    let (status, history) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album_a}/history"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let join_entry = history["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|entry| entry["kind"] == json!("copies_joined"))
        .expect("copies_joined history entry");
    let undo_id = join_entry["undo_id"]
        .as_str()
        .expect("copies_joined undo_id")
        .to_owned();

    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/folds/{undo_id}/undo"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(retired_into(app, &album_b), None, "copy_b restored by undo");
    assert_eq!(indexed_track_count(app, &album_a), 1);
    assert_eq!(indexed_track_count(app, &album_b), 1);
    assert_eq!(
        libraries_holding(&app.db(), &album_b),
        ["k added", "w added", "z removed"],
        "copy_b comes back with its rows; its song carries copy_a's holders"
    );

    rig.stop().await;
}

/// Choosing the same edition when copies share a track (even with an extra
/// unplaced file), have a hands-off mismatch, or have an album override
/// keeps them apart and reports the matching copy_join_blocked reason.
#[tokio::test]
async fn choosing_same_edition_reports_copy_join_blocked_reasons() {
    let rig = Rig::start("lib-choose-copy-join-blocked").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");

    // Case 1: overlapping track + extra unplaced file -> overlapping_tracks
    let ov_a = plant_track(
        &music,
        "ov-a",
        "flac_full_01.flac",
        "01.flac",
        "Lamplight",
        1,
        Some(REC_1),
    );
    let ov_b1 = plant_track(
        &music,
        "ov-b",
        "flac_full_01.flac",
        "01.flac",
        "Lamplight",
        1,
        Some(REC_1),
    );
    let _ov_b_extra = plant_track(
        &music,
        "ov-b",
        "flac_full_02.flac",
        "99.flac",
        "Totally Unrelated Bonus Cut",
        9,
        None,
    );

    // Case 2: hands-off mismatch (one left unmanaged, one managed) -> hands_off_mismatch
    let ho_a = plant_track(
        &music,
        "ho-a",
        "flac_full_01.flac",
        "01.flac",
        "Lamplight",
        1,
        Some(REC_1),
    );
    let ho_b = plant_track(
        &music,
        "ho-b",
        "flac_full_02.flac",
        "02.flac",
        "Blue Hour",
        2,
        Some(REC_2),
    );

    // Case 3: album-level tag override -> album_override
    let ed_a = plant_track(
        &music,
        "ed-a",
        "flac_full_01.flac",
        "01.flac",
        "Lamplight",
        1,
        Some(REC_1),
    );
    let ed_b = plant_track(
        &music,
        "ed-b",
        "flac_full_02.flac",
        "02.flac",
        "Blue Hour",
        2,
        Some(REC_2),
    );

    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;

    let album_for = |rel: &str| {
        let track = rig
            .scan_store
            .track_at("music", rel)
            .unwrap()
            .expect("track");
        async move { track_album(app, &headers, &track).await }
    };
    let ov_album_a = album_for(&ov_a).await;
    let ov_album_b = album_for(&ov_b1).await;
    let ho_album_a = album_for(&ho_a).await;
    let ho_album_b = album_for(&ho_b).await;
    let ed_album_a = album_for(&ed_a).await;
    let ed_album_b = album_for(&ed_b).await;

    let len1 = track_len_ms(&rig.identify_store, &ov_album_a);
    let len2 = track_len_ms(&rig.identify_store, &ho_album_b);
    let rel_ov = two_track_release("44444444-4444-4444-8444-444444444411", "US", len1, len2);
    let rel_ho = two_track_release("44444444-4444-4444-8444-444444444412", "US", len1, len2);
    let rel_ed = two_track_release("44444444-4444-4444-8444-444444444413", "US", len1, len2);
    rig.identify.set_recall(RecallResult {
        releases: vec![rel_ov.clone(), rel_ho.clone(), rel_ed.clone()],
        ..RecallResult::default()
    });

    // Helper: choose release on album via HTTP.
    let choose = |album: String, release_id: &'static str| async move {
        let rev = edition_revision(app, &headers, &album).await;
        let (status, body) = app
            .call(
                "PUT",
                &format!("/api/v3/library/albums/{album}/edition"),
                &headers,
                Some(json!({
                    "release_mbid": release_id,
                    "expected_identity_revision": rev,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };

    // Case 1: Overlapping tracks (plus extra unplaced file on ov_album_b).
    choose(ov_album_a.clone(), "44444444-4444-4444-8444-444444444411").await;
    let body = choose(ov_album_b.clone(), "44444444-4444-4444-8444-444444444411").await;
    assert_eq!(body["album_id"], json!(ov_album_b), "{body}");
    assert_eq!(body["joined_into_album_id"], json!(null), "{body}");
    assert_eq!(body["joined_copy_count"], json!(0), "{body}");
    assert_eq!(
        body["copy_join_blocked"],
        json!("overlapping_tracks"),
        "{body}"
    );
    assert_eq!(retired_into(app, &ov_album_b), None);

    // Case 2: Hands-off mismatch (ho_album_a has an exclusion row).
    choose(ho_album_a.clone(), "44444444-4444-4444-8444-444444444412").await;
    app.seed_with(
        "INSERT INTO library_management_exclusions \
         (local_album_id, reason, excluded_by_user_id, excluded_at, row_revision) \
         VALUES (?1, 'administrator_choice', NULL, 1, 1)",
        params![ho_album_a],
    )
    .await;
    let body = choose(ho_album_b.clone(), "44444444-4444-4444-8444-444444444412").await;
    assert_eq!(body["album_id"], json!(ho_album_b), "{body}");
    assert_eq!(body["joined_copy_count"], json!(0), "{body}");
    assert_eq!(
        body["copy_join_blocked"],
        json!("hands_off_mismatch"),
        "{body}"
    );
    assert_eq!(retired_into(app, &ho_album_b), None);

    // Case 3: Album-level tag override on ed_album_a.
    choose(ed_album_a.clone(), "44444444-4444-4444-8444-444444444413").await;
    app.seed_with(
        "INSERT INTO library_management_overrides \
         (id, subject_kind, local_album_id, field_name, value_json, mode, \
          subject_revision, created_at, updated_at) \
         VALUES ('ov-1', 'album', ?1, 'title', '\"Custom Title\"', 'replace', 1, 1, 1)",
        params![ed_album_a],
    )
    .await;
    let body = choose(ed_album_b.clone(), "44444444-4444-4444-8444-444444444413").await;
    assert_eq!(body["album_id"], json!(ed_album_b), "{body}");
    assert_eq!(body["joined_copy_count"], json!(0), "{body}");
    assert_eq!(body["copy_join_blocked"], json!("album_override"), "{body}");
    assert_eq!(retired_into(app, &ed_album_b), None);

    rig.stop().await;
}

/// Confirming a best guess (POST /edition/confirm) on a second copy
/// immediately joins it into the survivor and returns the survivor's
/// EditionStatusView.
#[tokio::test]
async fn confirming_guess_immediately_joins_copy_and_returns_survivor_status() {
    let rig = Rig::start("lib-confirm-immediate-copy-join").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");

    let rel_a = plant_track(
        &music,
        "copy-a",
        "flac_full_01.flac",
        "01.flac",
        "Lamplight",
        1,
        Some(REC_1),
    );
    let rel_b = plant_track(
        &music,
        "copy-b",
        "flac_full_02.flac",
        "02.flac",
        "Blue Hour",
        2,
        Some(REC_2),
    );

    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track_a = rig
        .scan_store
        .track_at("music", &rel_a)
        .unwrap()
        .expect("a");
    let track_b = rig
        .scan_store
        .track_at("music", &rel_b)
        .unwrap()
        .expect("b");
    let album_a = track_album(app, &headers, &track_a).await;
    let album_b = track_album(app, &headers, &track_b).await;

    app.seed_with(
        "UPDATE local_albums SET created_at = 100 WHERE id = ?1",
        params![album_a],
    )
    .await;
    app.seed_with(
        "UPDATE local_albums SET created_at = 200 WHERE id = ?1",
        params![album_b],
    )
    .await;

    let len1 = track_len_ms(&rig.identify_store, &album_a);
    let len2 = track_len_ms(&rig.identify_store, &album_b);
    let rel_us = two_track_release(REL_US, "US", len1, len2);
    rig.identify.set_recall(RecallResult {
        releases: vec![rel_us.clone()],
        ..RecallResult::default()
    });

    // Copy A holds REL_US as a person's choice.
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album_a}/edition"),
            &headers,
            Some(json!({
                "release_mbid": REL_US,
                "expected_identity_revision": edition_revision(app, &headers, &album_a).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Seed Copy B as an unconfirmed best guess on REL_US with track_b placed.
    app.seed_with(
        "INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, release_mbid, decision_source, \
          selected_at, row_revision) \
         VALUES (?1, 'musicbrainz', ?2, ?3, 'automatic', 1, 2)",
        params![album_b, GROUP_STUNT, REL_US],
    )
    .await;
    app.seed_with(
        "INSERT INTO local_track_external_identities \
         (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid, \
          medium_position, release_track_position, decision_source, selected_at, row_revision) \
         VALUES (?1, 'musicbrainz', ?2, ?3, ?4, 1, 2, 'automatic', 1, 1)",
        params![track_b, REC_2, REL_US, format!("{REL_US}-t2")],
    )
    .await;
    app.seed_with(
        "INSERT INTO library_album_match_state \
         (local_album_id, state, reason_code, release_mbid, candidates_json, updated_at) \
         VALUES (?1, 'unconfirmed', 'WEAK_MATCH', ?2, '[]', 1)",
        params![album_b, REL_US],
    )
    .await;

    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album_b}/edition/confirm"),
            &headers,
            Some(json!({
                "expected_identity_revision": edition_revision(app, &headers, &album_b).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["album_id"],
        json!(album_a),
        "confirm returns the survivor's EditionStatusView: {body}"
    );
    assert_eq!(body["state"], json!("chosen"), "{body}");
    assert_eq!(retired_into(app, &album_b), Some(album_a.clone()));
    assert_eq!(indexed_track_count(app, &album_a), 2);

    rig.stop().await;
}

/// When the requested album itself survives (person's choice beating an
/// older automatic copy on the same release), PUT /edition absorbs the
/// automatic copy, keeps album_id == requested, reports
/// joined_into_album_id = null, and sets joined_copy_count = 1.
#[tokio::test]
async fn choosing_same_edition_when_requested_copy_survives_absorbs_automatic_copy() {
    let rig = Rig::start("lib-choose-survivor-absorbs-auto").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");

    let rel_a = plant_track(
        &music,
        "copy-a",
        "flac_full_01.flac",
        "01.flac",
        "Lamplight",
        1,
        Some(REC_1),
    );
    let rel_b = plant_track(
        &music,
        "copy-b",
        "flac_full_02.flac",
        "02.flac",
        "Blue Hour",
        2,
        Some(REC_2),
    );

    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track_a = rig
        .scan_store
        .track_at("music", &rel_a)
        .unwrap()
        .expect("a");
    let track_b = rig
        .scan_store
        .track_at("music", &rel_b)
        .unwrap()
        .expect("b");
    let album_a = track_album(app, &headers, &track_a).await;
    let album_b = track_album(app, &headers, &track_b).await;

    // Make copy_a older than copy_b so copy_b only survives because a
    // person's choice outranks an automatic copy.
    app.seed_with(
        "UPDATE local_albums SET created_at = 100 WHERE id = ?1",
        params![album_a],
    )
    .await;
    app.seed_with(
        "UPDATE local_albums SET created_at = 200 WHERE id = ?1",
        params![album_b],
    )
    .await;
    app.seed_with(
        "UPDATE library_identify_jobs SET not_before_at = 9999999999999 \
         WHERE local_album_id = ?1",
        params![album_b],
    )
    .await;

    let len1 = track_len_ms(&rig.identify_store, &album_a);
    let len2 = track_len_ms(&rig.identify_store, &album_b);
    let rel_us = two_track_release(REL_US, "US", len1, len2);
    rig.identify.set_recall(RecallResult {
        releases: vec![rel_us.clone()],
        ..RecallResult::default()
    });

    // Identify copy_a automatically on REL_US while copy_b stays held.
    rig.release_identification();
    rig.identified(&album_a, 1).await;
    rig.hold_identification().await;

    // Choose REL_US on newer copy_b: copy_b becomes a person's choice,
    // survives, and absorbs the older automatic copy_a.
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album_b}/edition"),
            &headers,
            Some(json!({
                "release_mbid": REL_US,
                "expected_identity_revision": edition_revision(app, &headers, &album_b).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], json!(album_b), "{body}");
    assert_eq!(body["joined_into_album_id"], json!(null), "{body}");
    assert_eq!(body["joined_copy_count"], json!(1), "{body}");
    assert_eq!(body["copy_join_blocked"], json!(null), "{body}");
    assert_eq!(body["status"]["album_id"], json!(album_b), "{body}");
    assert_eq!(retired_into(app, &album_a), Some(album_b.clone()));
    assert_eq!(retired_into(app, &album_b), None);
    assert_eq!(indexed_track_count(app, &album_b), 2);

    rig.stop().await;
}
