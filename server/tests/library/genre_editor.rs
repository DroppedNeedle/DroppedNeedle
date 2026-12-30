//! Integration tests for Stage 2 assisted album genre editor, artist-wide
//! background apply, per-album Undo, cache-first MB/LB suggestions, ID3v2.3
//! detection, and keyset-paged album genre cleanup queue.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{Router, http::StatusCode, routing::get};
use droppedneedle::bootstrap::Port;
use droppedneedle_library::identify::models::RecallResult;
use droppedneedle_library::matching::{CreditedArtist, Genre, Release, ReleaseTrack};
use droppedneedle_library::tags::{TagEdit, TagField, read_fields};
use droppedneedle_library::test_support::save_tags;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::common::library::ScriptedIdentify;
use crate::common::{TestApp, closed_outbound, track_file};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/library")
}

fn plant(root: &Path, relative: &str, fixture: &str) -> PathBuf {
    let dest = root.join(relative);
    std::fs::create_dir_all(dest.parent().expect("parent")).expect("mkdir");
    std::fs::copy(fixtures_dir().join(fixture), &dest).expect("copy fixture");
    dest
}

async fn wait_job_terminal(app: &TestApp, headers: &[(&str, &str)], job_id: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let (status, body) = app
            .call(
                "GET",
                &format!("/api/v3/library/management/operations/{job_id}"),
                headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let state = body["state"].as_str().unwrap_or("");
        if matches!(
            state,
            "succeeded" | "failed" | "stopped" | "cancelled" | "discarded"
        ) {
            return body;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "management job {job_id} did not reach terminal state: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_identified(app: &TestApp, headers: &[(&str, &str)], album_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (status, body) = app
            .call(
                "GET",
                &format!("/api/v3/library/albums/{album_id}/edition"),
                headers,
                None,
            )
            .await;
        if status == StatusCode::OK
            && matches!(body["state"].as_str(), Some("confirmed" | "chosen"))
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "album {album_id} not identified in time: {status} {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn start_mock_provider(
    mb_hits: Arc<AtomicUsize>,
    lb_hits: Arc<AtomicUsize>,
    rg_mbid: String,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");
    let mb_rg = rg_mbid.clone();
    let lb_rg = rg_mbid;
    let router = Router::new()
        .route(
            "/ws/2/release-group/{id}",
            get(move || {
                let hits = mb_hits.clone();
                let rg = mb_rg.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({
                        "id": rg,
                        "title": "Test Album",
                        "primary-type": "Album",
                        "genres": [
                            { "id": "11111111-1111-4111-8111-111111111111", "name": "post-rock", "count": 9 },
                            { "id": "22222222-2222-4222-8222-222222222222", "name": "shoegaze", "count": 4 }
                        ]
                    }))
                }
            }),
        )
        .route(
            "/1/metadata/release_group/",
            get(move || {
                let hits = lb_hits.clone();
                let rg = lb_rg.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({
                        rg: {
                            "tag": {
                                "release_group": [
                                    { "tag": "ambient", "count": 12, "genre_mbid": "33333333-3333-4333-8333-333333333333" },
                                    { "tag": "dream pop", "count": 6, "genre_mbid": null }
                                ]
                            }
                        }
                    }))
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

/// Album genre override writes ordered genres, clears & snapshots track-level
/// genre overrides, surfaces album override in track tag editor, wins over
/// subsequent Organize, restores files + track overrides on Undo, and supports
/// ResetCanonical for both matched (even FillMissing) and unmatched albums.
#[tokio::test]
async fn album_genre_override_clears_track_overrides_and_undoes_cleanly() {
    let identify = ScriptedIdentify::new();
    let release_mbid = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let rg_mbid = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let artist_mbid = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    identify.recall_from(move |facts| {
        if facts.title != "Matched Album" {
            return RecallResult::default();
        }
        RecallResult {
            releases: vec![Release {
                id: release_mbid.to_owned(),
                release_group_id: rg_mbid.to_owned(),
                title: "Matched Album".to_owned(),
                artists: vec![CreditedArtist {
                    id: artist_mbid.to_owned(),
                    name: "Matched Band".to_owned(),
                    sort_name: Some("Matched Band".to_owned()),
                    join: String::new(),
                    disambiguation: None,
                }],
                date: Some("2020-01-01".to_owned()),
                original_date: Some("2020-01-01".to_owned()),
                genres: vec![
                    Genre {
                        name: "Indie Rock".to_owned(),
                        count: Some(10),
                    },
                    Genre {
                        name: "Alternative Rock".to_owned(),
                        count: Some(5),
                    },
                ],
                tracks: facts
                    .tracks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| ReleaseTrack {
                        id: format!("rt-{}", i + 1),
                        recording_id: format!("rec-{}", i + 1),
                        title: t.title.clone(),
                        artists: vec![CreditedArtist {
                            id: artist_mbid.to_owned(),
                            name: "Matched Band".to_owned(),
                            sort_name: Some("Matched Band".to_owned()),
                            join: String::new(),
                            disambiguation: None,
                        }],
                        disc: 1,
                        position: (i + 1) as u32,
                        absolute_position: (i + 1) as u32,
                        length_ms: t.duration_secs.map(|s| s * 1000),
                        isrcs: vec![],
                        genres: vec![],
                    })
                    .collect(),
                ..Release::default()
            }],
            ..RecallResult::default()
        }
    });

    let mut outbound = closed_outbound();
    outbound.identify_providers = Port::given(identify);
    let app = TestApp::start_with("genre-ed-override", outbound).await;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];

    let music = app.config.root_app_dir.join("music");
    let m1 = plant(&music, "Matched/01.flac", "management_full.flac");
    let m2 = plant(&music, "Matched/02.flac", "management_full.flac");
    for (idx, p) in [&m1, &m2].iter().enumerate() {
        save_tags(
            p,
            &[
                TagEdit::new(TagField::Title, vec![format!("Song {}", idx + 1)]),
                TagEdit::new(TagField::Album, vec!["Matched Album".to_owned()]),
                TagEdit::new(TagField::Artist, vec!["Matched Band".to_owned()]),
                TagEdit::new(TagField::AlbumArtist, vec!["Matched Band".to_owned()]),
                TagEdit::new(TagField::TrackNumber, vec![(idx + 1).to_string()]),
                TagEdit::new(TagField::Genre, vec!["Rock".to_owned()]),
                TagEdit::new(
                    TagField::MusicBrainzReleaseId,
                    vec![release_mbid.to_owned()],
                ),
                TagEdit::new(
                    TagField::MusicBrainzReleaseGroupId,
                    vec![rg_mbid.to_owned()],
                ),
                TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
            ],
        )
        .expect("tag matched");
    }
    let u1 = plant(&music, "Unmatched/01.flac", "management_full.flac");
    save_tags(
        &u1,
        &[
            TagEdit::new(TagField::Title, vec!["Local Song".to_owned()]),
            TagEdit::new(TagField::Album, vec!["Local Only Album".to_owned()]),
            TagEdit::new(TagField::Artist, vec!["Local Artist".to_owned()]),
            TagEdit::new(TagField::AlbumArtist, vec!["Local Artist".to_owned()]),
            TagEdit::new(TagField::TrackNumber, vec!["1".to_owned()]),
            TagEdit::new(TagField::Genre, vec!["Synthwave".to_owned()]),
            TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
        ],
    )
    .expect("tag unmatched");

    app.add_library_folder("music", &music).await;

    let (matched_album_id, matched_track1_id): (String, String) = app
        .db()
        .query_row(
            "SELECT local_album_id, id FROM local_tracks WHERE relative_path = 'Matched/01.flac'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("matched track");
    let unmatched_album_id: String = app
        .db()
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE relative_path = 'Unmatched/01.flac'",
            [],
            |row| row.get(0),
        )
        .expect("unmatched album");

    wait_identified(&app, &headers, &matched_album_id).await;

    // Enable genres in FillMissing mode (with MB only, no LB) on default profile to prove
    // ResetCanonical forces Replace mode even under FillMissing!
    let (code, saved) = app
        .call("GET", "/api/v3/settings/library-management", &headers, None)
        .await;
    assert_eq!(code, StatusCode::OK, "{saved}");
    let mut settings = saved.clone();
    settings
        .as_object_mut()
        .unwrap()
        .remove("settings_revision");
    let default_id = settings["default_profile_id"].as_str().unwrap().to_owned();
    for profile in settings["profiles"].as_array_mut().unwrap() {
        if profile["id"] == default_id {
            profile["genres"]["enabled"] = json!(true);
            profile["genres"]["mode"] = json!("fill_missing");
            profile["genres"]["sources"] = json!(["musicbrainz"]);
        }
    }
    let (code, body) = app
        .call(
            "PUT",
            "/api/v3/settings/library-management",
            &headers,
            Some(json!({
                "settings": settings,
                "expected_settings_revision": saved["settings_revision"],
            })),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");

    // Seed a track-level genre override on track 1 before editing album genres.
    app.seed_with(
        "INSERT INTO library_management_overrides \
         (id, subject_kind, local_track_id, field_name, value_json, mode, reason, subject_revision, created_at, updated_at) \
         VALUES ('tr-ov-1', 'track', ?1, 'genre', '\"Legacy Track Genre\"', 'replace', 'tag_editor', 1, 1000, 1000)",
        rusqlite::params![matched_track1_id],
    )
    .await;

    // 1. Open album genre editor read model.
    let (status, editor) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/albums/{matched_album_id}/genre-editor"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editor}");
    assert_eq!(editor["track_override_count"], json!(1), "{editor}");
    assert_eq!(editor["can_reset_to_rules"], json!(true), "{editor}");
    assert_eq!(editor["current_genres"], json!(["Rock"]), "{editor}");
    assert_eq!(
        editor["musicbrainz_cache_state"],
        json!("cached"),
        "stored Release genres must report cached rather than uncached: {editor}"
    );
    assert!(
        !editor["musicbrainz_suggestions"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{editor}"
    );

    // 2. Apply album genre override (clears track override, writes files).
    let (status, applied) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/albums/{matched_album_id}/genre-editor/apply"),
            &headers,
            Some(json!({
                "genres": ["Post-Rock", "Ambient"],
                "mode": "save_override",
                "scope": "album",
                "expected_settings_revision": editor["settings_revision"],
                "expected_policy_revision": editor["policy_revision"],
                "idempotency_key": "apply-matched-album-1"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let job_id = applied["job_id"].as_str().expect("job_id").to_owned();
    let op = wait_job_terminal(&app, &headers, &job_id).await;
    assert_eq!(op["state"], json!("succeeded"), "{op}");

    assert_eq!(
        read_fields(track_file(&m1))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Post-Rock".to_owned(), "Ambient".to_owned()]
    );
    assert_eq!(
        read_fields(track_file(&m2))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Post-Rock".to_owned(), "Ambient".to_owned()]
    );

    // Track-level genre override was cleared, album-level override exists.
    let (album_ov_count, track_ov_count): (i64, i64) = app
        .db()
        .query_row(
            "SELECT \
             (SELECT COUNT(*) FROM library_management_overrides WHERE subject_kind = 'album' AND local_album_id = ?1 AND field_name = 'genre'), \
             (SELECT COUNT(*) FROM library_management_overrides WHERE subject_kind = 'track' AND local_track_id = ?2 AND field_name = 'genre')",
            rusqlite::params![matched_album_id, matched_track1_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("override counts");
    assert_eq!(album_ov_count, 1);
    assert_eq!(track_ov_count, 0);

    // Track tag editor surfaces the active album-level genre override.
    let (status, track_ed) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/tracks/{matched_track1_id}/tag-editor"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{track_ed}");
    let genre_field = track_ed["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["field_name"] == "genre")
        .expect("genre field");
    assert_eq!(genre_field["scope"], json!("album"), "{genre_field}");
    assert!(
        genre_field["override_id"].as_str().is_some(),
        "track tag editor must surface active album genre override: {genre_field}"
    );

    // Organize preview with genres.mode = "replace" must honor the album genre
    // override over MusicBrainz's ["indie rock", "alternative rock"].
    let (status, mgmt_resp) = app
        .call("GET", "/api/v3/settings/library-management", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{mgmt_resp}");
    let mgmt_rev = mgmt_resp["settings_revision"].clone();
    let mut mgmt_settings = mgmt_resp.clone();
    mgmt_settings
        .as_object_mut()
        .unwrap()
        .remove("settings_revision");
    let default_prof_id = mgmt_settings["default_profile_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let set_genre_profile = |cfg: &mut Value, mode: &str, sources: Value| {
        for profile in cfg["profiles"].as_array_mut().unwrap() {
            if profile["id"] == default_prof_id {
                profile["genres"]["enabled"] = json!(true);
                profile["genres"]["mode"] = json!(mode);
                profile["genres"]["sources"] = sources.clone();
            }
        }
    };
    let mut replace_settings = mgmt_settings.clone();
    set_genre_profile(&mut replace_settings, "replace", json!(["musicbrainz"]));
    let (status, saved_replace) = app
        .call(
            "PUT",
            "/api/v3/settings/library-management",
            &headers,
            Some(json!({
                "settings": replace_settings,
                "expected_settings_revision": mgmt_rev
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved_replace}");
    let replace_rev = saved_replace["settings_revision"].clone();

    let (status, org_prev) = app
        .call(
            "POST",
            "/api/v3/library/management/previews",
            &headers,
            Some(json!({
                "selection": { "kind": "albums", "ids": [matched_album_id] },
                "expected_settings_revision": replace_rev,
                "expected_policy_revision": editor["policy_revision"],
                "idempotency_key": "organize-override-precedence-1"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{org_prev}");
    let org_job_id = org_prev["job_id"].as_str().expect("org preview job_id");
    // Wait until planning finishes (phase == ready or terminal).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (st, op_body) = app
            .call(
                "GET",
                &format!("/api/v3/library/management/operations/{org_job_id}"),
                &headers,
                None,
            )
            .await;
        assert_eq!(st, StatusCode::OK, "{op_body}");
        if op_body["phase"].as_str() == Some("ready")
            || op_body["state"].as_str() == Some("succeeded")
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "preview timed out: {op_body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (status, org_items) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/previews/{org_job_id}/items?limit=10"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{org_items}");
    for item in org_items["items"].as_array().expect("org items") {
        let genre_change = item["plan"]["diff"]["tag_changes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["field"] == "genre");
        assert!(
            genre_change.is_none(),
            "album genre override must win over Organize replace mode: {item}"
        );
    }

    // Restore FillMissing mode (with ListenBrainz in sources) for Step 4.
    set_genre_profile(
        &mut mgmt_settings,
        "fill_missing",
        json!(["musicbrainz", "listenbrainz"]),
    );
    let (status, restored_settings) = app
        .call(
            "PUT",
            "/api/v3/settings/library-management",
            &headers,
            Some(json!({
                "settings": mgmt_settings,
                "expected_settings_revision": replace_rev
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{restored_settings}");
    let fill_lb_rev = restored_settings["settings_revision"].clone();

    // 3. Undo restores original file genres AND restores track 1's snapshotted track override.
    let (status, undo_res) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/operations/{job_id}/undo"),
            &headers,
            Some(json!({
                "expected_operation_row_revision": op["operation_row_revision"],
                "idempotency_key": "undo-matched-album-1",
                "mode": "direct"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{undo_res}");
    let undo_job_id = undo_res["job_id"].as_str().expect("undo job_id");
    let undo_op = wait_job_terminal(&app, &headers, undo_job_id).await;
    assert_eq!(undo_op["state"], json!("succeeded"), "{undo_op}");

    assert_eq!(
        read_fields(track_file(&m1))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Rock".to_owned()]
    );
    let (album_ov_after, restored_track_ov): (i64, Option<String>) = app
        .db()
        .query_row(
            "SELECT \
             (SELECT COUNT(*) FROM library_management_overrides WHERE subject_kind = 'album' AND local_album_id = ?1 AND field_name = 'genre'), \
             (SELECT value_json FROM library_management_overrides WHERE id = 'tr-ov-1' AND subject_kind = 'track' AND local_track_id = ?2 AND field_name = 'genre')",
            rusqlite::params![matched_album_id, matched_track1_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("after undo");
    assert_eq!(album_ov_after, 0);
    assert_eq!(restored_track_ov.as_deref(), Some("\"Legacy Track Genre\""));

    // 4. ResetCanonical on matched album with an active album override:
    //    (a) When ListenBrainz is enabled in sources but unreachable, fail closed
    //        (409 Conflict) and keep the album override intact.
    app.seed_with(
        "INSERT INTO library_management_overrides \
         (id, subject_kind, local_album_id, field_name, value_json, mode, reason, subject_revision, created_at, updated_at) \
         VALUES ('alb-ov-reset', 'album', ?1, 'genre', '[\"Custom Keep\"]', 'replace', 'tag_editor', 1, 1000, 1000)",
        rusqlite::params![matched_album_id],
    )
    .await;
    let (status, deferred_reset) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/albums/{matched_album_id}/genre-editor/apply"),
            &headers,
            Some(json!({
                "genres": [],
                "mode": "reset_canonical",
                "scope": "album",
                "expected_settings_revision": fill_lb_rev,
                "expected_policy_revision": editor["policy_revision"],
                "idempotency_key": "reset-matched-deferred-1"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{deferred_reset}");
    let kept_ov_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_management_overrides WHERE id = 'alb-ov-reset'",
            [],
            |row| row.get(0),
        )
        .expect("kept_ov_count");
    assert_eq!(kept_ov_count, 1, "deferred ListenBrainz must keep override");

    //    (b) With MusicBrainz-only FillMissing profile, ResetCanonical forces
    //        Replace mode onto disk for both tracks and deletes all genre overrides.
    set_genre_profile(&mut mgmt_settings, "fill_missing", json!(["musicbrainz"]));
    let (status, mb_only_settings) = app
        .call(
            "PUT",
            "/api/v3/settings/library-management",
            &headers,
            Some(json!({
                "settings": mgmt_settings,
                "expected_settings_revision": fill_lb_rev
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{mb_only_settings}");
    let mb_only_rev = mb_only_settings["settings_revision"].clone();

    let (status, reset_res) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/albums/{matched_album_id}/genre-editor/apply"),
            &headers,
            Some(json!({
                "genres": [],
                "mode": "reset_canonical",
                "scope": "album",
                "expected_settings_revision": mb_only_rev,
                "expected_policy_revision": editor["policy_revision"],
                "idempotency_key": "reset-matched-1"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reset_res}");
    let reset_op = wait_job_terminal(&app, &headers, reset_res["job_id"].as_str().unwrap()).await;
    assert_eq!(reset_op["state"], json!("succeeded"), "{reset_op}");
    assert_eq!(
        read_fields(track_file(&m1))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["indie rock".to_owned(), "alternative rock".to_owned()]
    );
    assert_eq!(
        read_fields(track_file(&m2))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["indie rock".to_owned(), "alternative rock".to_owned()]
    );
    let remaining_ov_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_management_overrides \
             WHERE field_name = 'genre' \
               AND (local_album_id = ?1 OR local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?1))",
            [&matched_album_id],
            |row| row.get(0),
        )
        .expect("remaining_ov_count");
    assert_eq!(
        remaining_ov_count, 0,
        "ResetCanonical must delete both album and track genre overrides"
    );

    //    (c) Track TagEditor ResetCanonical on a promoted album-level genre
    //        override supports idempotent replay with the same key (no 409)
    //        and snapshots sibling track overrides for Undo.
    let matched_track2_id: String = app
        .db()
        .query_row(
            "SELECT id FROM local_tracks WHERE relative_path = 'Matched/02.flac'",
            [],
            |row| row.get(0),
        )
        .expect("matched track2");
    app.seed_with(
        "INSERT INTO library_management_overrides \
         (id, subject_kind, local_album_id, field_name, value_json, mode, reason, subject_revision, created_at, updated_at) \
         VALUES ('alb-ov-te', 'album', ?1, 'genre', '[\"Dream Pop\"]', 'replace', 'tag_editor', 1, 1000, 1000)",
        rusqlite::params![matched_album_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO library_management_overrides \
         (id, subject_kind, local_track_id, field_name, value_json, mode, reason, subject_revision, created_at, updated_at) \
         VALUES ('tr-ov-te2', 'track', ?1, 'genre', '\"Sibling Genre\"', 'replace', 'tag_editor', 1, 1000, 1000)",
        rusqlite::params![matched_track2_id],
    )
    .await;
    let te_reset_body = json!({
        "local_track_id": matched_track1_id,
        "mode": "reset_canonical",
        "apply_immediately": true,
        "expected_settings_revision": mb_only_rev,
        "expected_policy_revision": editor["policy_revision"],
        "fields": [{ "field_name": "genre", "value": null }],
        "idempotency_key": "track-reset-alb-genre-1"
    });
    let (status, te_res1) = app
        .call(
            "POST",
            "/api/v3/library/management/tag-edits",
            &headers,
            Some(te_reset_body.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{te_res1}");
    let te_job_id = te_res1["job_id"].as_str().expect("te job_id").to_owned();
    let te_op = wait_job_terminal(&app, &headers, &te_job_id).await;
    assert_eq!(te_op["state"], json!("succeeded"), "{te_op}");
    // Idempotent retry after album override deletion must succeed (not 409).
    let (status, te_res2) = app
        .call(
            "POST",
            "/api/v3/library/management/tag-edits",
            &headers,
            Some(te_reset_body),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{te_res2}");
    assert_eq!(te_res2["job_id"], json!(te_job_id));
    assert_eq!(te_res2["existing"], json!(true));
    // Sibling track override was cleared by the promoted album reset.
    let sibling_after_te: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_management_overrides WHERE id = 'tr-ov-te2'",
            [],
            |row| row.get(0),
        )
        .expect("sibling_after_te");
    assert_eq!(sibling_after_te, 0);

    // 5. Unmatched album ResetCanonical clears DB override without touching audio files.
    app.seed_with(
        "INSERT INTO library_management_overrides \
         (id, subject_kind, local_album_id, field_name, value_json, mode, reason, subject_revision, created_at, updated_at) \
         VALUES ('alb-ov-u', 'album', ?1, 'genre', '[\"Custom\"]', 'replace', 'tag_editor', 1, 1000, 1000)",
        rusqlite::params![unmatched_album_id],
    )
    .await;
    let (status, u_editor) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/albums/{unmatched_album_id}/genre-editor"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{u_editor}");
    assert_eq!(u_editor["can_reset_to_rules"], json!(false), "{u_editor}");

    let (status, clear_res) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/albums/{unmatched_album_id}/genre-editor/apply"),
            &headers,
            Some(json!({
                "genres": [],
                "mode": "reset_canonical",
                "scope": "album",
                "expected_settings_revision": u_editor["settings_revision"],
                "expected_policy_revision": u_editor["policy_revision"],
                "idempotency_key": "clear-unmatched-1"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{clear_res}");
    assert_eq!(clear_res["state"], json!("succeeded"), "{clear_res}");
    let u_ov_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_management_overrides WHERE local_album_id = ?1 AND field_name = 'genre'",
            [&unmatched_album_id],
            |row| row.get(0),
        )
        .expect("u_ov_count");
    assert_eq!(u_ov_count, 0);
    // File on disk untouched.
    assert_eq!(
        read_fields(track_file(&u1))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Synthwave".to_owned()]
    );

    app.stop().await;
}

/// Artist-wide apply preserves existing `library_track_management_state`, saves
/// overrides for both changed and already-matching albums, skips read-only/local
/// metadata albums cleanly, and supports per-album Undo without touching siblings.
#[tokio::test]
async fn artist_genre_apply_preserves_organized_state_and_per_album_undo() {
    let app = TestApp::start("genre-ed-artist").await;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];

    let music = app.config.root_app_dir.join("music");
    let local_only = app.config.root_app_dir.join("local_only");
    let a1 = plant(&music, "Artist/Alpha/01.flac", "management_full.flac");
    let a2 = plant(&music, "Artist/Beta/01.flac", "management_full.flac");
    let a3 = plant(&local_only, "Artist/Gamma/01.flac", "management_full.flac");
    let a4 = plant(&music, "Artist/Delta/01.flac", "management_full.flac");

    for (path, album, genres) in [
        (&a1, "Alpha", vec!["Rock".to_owned()]),
        (&a2, "Beta", vec!["Jazz".to_owned(), "Fusion".to_owned()]),
        (&a3, "Gamma", vec!["Blues".to_owned()]),
        (&a4, "Delta", vec!["Metal".to_owned()]),
    ] {
        save_tags(
            path,
            &[
                TagEdit::new(TagField::Title, vec![format!("{album} Track")]),
                TagEdit::new(TagField::Album, vec![album.to_owned()]),
                TagEdit::new(TagField::Artist, vec!["Shared Artist".to_owned()]),
                TagEdit::new(TagField::AlbumArtist, vec!["Shared Artist".to_owned()]),
                TagEdit::new(TagField::TrackNumber, vec!["1".to_owned()]),
                TagEdit::new(TagField::Genre, genres),
                TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
            ],
        )
        .expect("tag artist albums");
    }

    app.add_library_folder("music", &music).await;
    // Add second root with local_metadata policy (keeps own tags -> must be skipped).
    let (status, mut lib_settings) = app
        .call("GET", "/api/v3/settings/library", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{lib_settings}");
    let pol_rev = lib_settings["policy_revision"].clone();
    lib_settings["library_roots"]
        .as_array_mut()
        .expect("library_roots")
        .push(json!({
            "id": "local_only",
            "path": local_only.to_string_lossy(),
            "label": "Local Only",
            "policy": "local_metadata",
            "enabled": true
        }));
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/library",
            &headers,
            Some(json!({
                "settings": lib_settings,
                "expected_policy_revision": pol_rev
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run = app.scan_library().await;
    app.scan_ended(&run).await;

    let (album1_id, track1_id): (String, String) = app
        .db()
        .query_row(
            "SELECT local_album_id, id FROM local_tracks WHERE relative_path = 'Artist/Alpha/01.flac'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("album1");
    let (album2_id, track2_id): (String, String) = app
        .db()
        .query_row(
            "SELECT local_album_id, id FROM local_tracks WHERE relative_path = 'Artist/Beta/01.flac'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("album2");
    let album3_id: String = app
        .db()
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE relative_path = 'Artist/Gamma/01.flac'",
            [],
            |row| row.get(0),
        )
        .expect("album3");
    let album4_id: String = app
        .db()
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE relative_path = 'Artist/Delta/01.flac'",
            [],
            |row| row.get(0),
        )
        .expect("album4");

    // Seed existing organized management state on BOTH Alpha (changed) and Beta
    // (unchanged) to verify tag edits NEVER corrupt library_track_management_state.
    for track_id in [&track1_id, &track2_id] {
        app.seed_with(
            "INSERT INTO library_track_management_state \
             (local_track_id, applied_profile_id, applied_profile_revision, last_outcome, last_managed_at) \
             VALUES (?1, 'real-profile', 'real-rev-42', 'succeeded', 1000)",
            rusqlite::params![track_id],
        )
        .await;
    }
    // Seed a prior album override on Delta (non-anchor album) so per-album Undo
    // proves non-anchor override restoration without touching Alpha or Beta.
    app.seed_with(
        "INSERT INTO library_management_overrides \
         (id, subject_kind, local_album_id, field_name, value_json, mode, reason, subject_revision, created_at, updated_at) \
         VALUES ('alb-ov-delta', 'album', ?1, 'genre', '\"Prior Delta Genre\"', 'replace', 'tag_editor', 1, 1000, 1000)",
        rusqlite::params![album4_id],
    )
    .await;

    let (status, editor) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/albums/{album1_id}/genre-editor"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editor}");
    assert_eq!(editor["artist_album_count"], json!(4), "{editor}");
    assert_eq!(editor["artist_writable_album_count"], json!(3), "{editor}");
    assert_eq!(editor["artist_skipped_album_count"], json!(1), "{editor}");

    // Apply artist-wide genres ("Jazz", "Fusion") -> Alpha & Delta change, Beta matches, Gamma skipped.
    let (status, applied) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/albums/{album1_id}/genre-editor/apply"),
            &headers,
            Some(json!({
                "genres": ["Jazz", "Fusion"],
                "mode": "save_override",
                "scope": "artist",
                "expected_settings_revision": editor["settings_revision"],
                "expected_policy_revision": editor["policy_revision"],
                "idempotency_key": "apply-artist-1"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["affected_album_count"], json!(3), "{applied}");
    assert_eq!(
        applied["skipped_albums"].as_array().unwrap().len(),
        1,
        "{applied}"
    );
    assert_eq!(
        applied["skipped_albums"][0]["local_album_id"],
        json!(album3_id)
    );
    assert_eq!(
        applied["skipped_albums"][0]["reason_code"],
        json!("keeps_own_tags")
    );

    let job_id = applied["job_id"].as_str().unwrap().to_owned();
    let op = wait_job_terminal(&app, &headers, &job_id).await;
    assert_eq!(op["state"], json!("succeeded"), "{op}");

    // Alpha & Delta written on disk; Gamma untouched.
    assert_eq!(
        read_fields(track_file(&a1))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Jazz".to_owned(), "Fusion".to_owned()]
    );
    assert_eq!(
        read_fields(track_file(&a4))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Jazz".to_owned(), "Fusion".to_owned()]
    );
    assert_eq!(
        read_fields(track_file(&a3))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Blues".to_owned()]
    );

    // Alpha (changed), Beta (unchanged), and Delta (changed) all have overrides; Gamma does not.
    let ov_count = |alb: &str| -> i64 {
        app.db()
            .query_row(
                "SELECT COUNT(*) FROM library_management_overrides WHERE subject_kind = 'album' AND local_album_id = ?1 AND field_name = 'genre'",
                [alb],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        ov_count(&album1_id),
        1,
        "changed anchor album must have override"
    );
    assert_eq!(
        ov_count(&album2_id),
        1,
        "unchanged album must have override"
    );
    assert_eq!(
        ov_count(&album4_id),
        1,
        "changed non-anchor album must have override"
    );
    assert_eq!(
        ov_count(&album3_id),
        0,
        "skipped album must not have override"
    );

    // Existing organized management state on BOTH Alpha (changed) and Beta (unchanged) MUST remain untouched.
    for track_id in [&track1_id, &track2_id] {
        let (prof_id, prof_rev): (Option<String>, Option<String>) = app
            .db()
            .query_row(
                "SELECT applied_profile_id, applied_profile_revision FROM library_track_management_state WHERE local_track_id = ?1",
                [track_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("track state");
        assert_eq!(prof_id.as_deref(), Some("real-profile"));
        assert_eq!(prof_rev.as_deref(), Some("real-rev-42"));
    }

    // Undo Delta (non-anchor bundle where album_id != edit.local_album_id) ->
    // reverts ONLY Delta's file & prior override, leaving Alpha & Beta intact.
    let delta_ordinal: i64 = app
        .db()
        .query_row(
            "SELECT bundle_ordinal FROM library_management_plan_items WHERE job_id = ?1 AND local_album_id = ?2 LIMIT 1",
            rusqlite::params![job_id, album4_id],
            |row| row.get(0),
        )
        .expect("delta bundle ordinal");
    let (status, undo_res) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/operations/{job_id}/undo"),
            &headers,
            Some(json!({
                "expected_operation_row_revision": op["operation_row_revision"],
                "idempotency_key": "undo-artist-delta",
                "mode": "direct",
                "bundle_ordinals": [delta_ordinal]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{undo_res}");
    let undo_op = wait_job_terminal(&app, &headers, undo_res["job_id"].as_str().unwrap()).await;
    assert_eq!(undo_op["state"], json!("succeeded"), "{undo_op}");

    assert_eq!(
        read_fields(track_file(&a4))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Metal".to_owned()]
    );
    let delta_restored_val: String = app
        .db()
        .query_row(
            "SELECT value_json FROM library_management_overrides WHERE subject_kind = 'album' AND local_album_id = ?1 AND field_name = 'genre'",
            [&album4_id],
            |row| row.get(0),
        )
        .expect("delta restored override");
    assert_eq!(delta_restored_val, "\"Prior Delta Genre\"");
    // Anchor Alpha & unchanged Beta stay updated.
    assert_eq!(
        read_fields(track_file(&a1))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Jazz".to_owned(), "Fusion".to_owned()]
    );
    assert_eq!(ov_count(&album1_id), 1, "anchor album override preserved");
    assert_eq!(ov_count(&album2_id), 1, "sibling album override preserved");

    // Artist-wide ResetCanonical across unmatched local albums succeeds cleanly,
    // clearing DB overrides without blocking on UNMATCHED_ALBUM or rewriting files.
    let (status, artist_reset) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/albums/{album1_id}/genre-editor/apply"),
            &headers,
            Some(json!({
                "genres": [],
                "mode": "reset_canonical",
                "scope": "artist",
                "expected_settings_revision": editor["settings_revision"],
                "expected_policy_revision": editor["policy_revision"],
                "idempotency_key": "reset-artist-unmatched-1"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{artist_reset}");
    let artist_reset_op =
        wait_job_terminal(&app, &headers, artist_reset["job_id"].as_str().unwrap()).await;
    assert_eq!(
        artist_reset_op["state"],
        json!("succeeded"),
        "{artist_reset_op}"
    );
    assert_eq!(ov_count(&album1_id), 0);
    assert_eq!(ov_count(&album2_id), 0);
    assert_eq!(ov_count(&album4_id), 0);
    assert_eq!(
        read_fields(track_file(&a4))
            .unwrap()
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default(),
        vec!["Metal".to_owned()],
        "unmatched album file untouched during artist-wide ResetCanonical"
    );

    app.stop().await;
}

/// `GET .../genre-editor` makes zero outbound HTTP calls and detects ID3v2.3 MP3s;
/// explicit `POST .../fetch-suggestions` dials only uncached MB/LB sources and caches
/// the result; `GET .../genres/albums` keyset-pages albums by filter cleanly.
#[tokio::test]
async fn album_genre_editor_reads_cache_only_and_fetches_on_demand() {
    let mb_hits = Arc::new(AtomicUsize::new(0));
    let lb_hits = Arc::new(AtomicUsize::new(0));
    let v23_fixture = fixtures_dir().join("management_full_v23.mp3");
    let v23_tags = read_fields(track_file(&v23_fixture)).expect("read v23 fixture");
    let v23_album = v23_tags
        .get(&TagField::Album)
        .and_then(|v| v.first())
        .cloned()
        .expect("v23 album");
    let v23_artist = v23_tags
        .get(&TagField::AlbumArtist)
        .or_else(|| v23_tags.get(&TagField::Artist))
        .and_then(|v| v.first())
        .cloned()
        .expect("v23 artist");
    let v23_release_mbid = v23_tags
        .get(&TagField::MusicBrainzReleaseId)
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_else(|| "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee".to_owned());
    let v23_rg_mbid = v23_tags
        .get(&TagField::MusicBrainzReleaseGroupId)
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_else(|| "dddddddd-dddd-4ddd-8ddd-dddddddddddd".to_owned());
    let v23_artist_mbid = v23_tags
        .get(&TagField::MusicBrainzAlbumArtistId)
        .or_else(|| v23_tags.get(&TagField::MusicBrainzArtistId))
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_else(|| "ffffffff-ffff-4fff-8fff-ffffffffffff".to_owned());
    let v23_recording_mbid = v23_tags
        .get(&TagField::MusicBrainzRecordingId)
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_else(|| "mp3-rec-1".to_owned());
    let v23_rt_mbid = v23_tags
        .get(&TagField::MusicBrainzReleaseTrackId)
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_else(|| "mp3-rt-1".to_owned());
    let v23_date = v23_tags
        .get(&TagField::Date)
        .and_then(|v| v.first())
        .cloned();
    let mock_base =
        start_mock_provider(mb_hits.clone(), lb_hits.clone(), v23_rg_mbid.clone()).await;

    let identify = ScriptedIdentify::new();
    let match_album = v23_album.clone();
    let match_artist = v23_artist.clone();
    let match_rel = v23_release_mbid.clone();
    let match_rg = v23_rg_mbid.clone();
    let match_art_id = v23_artist_mbid.clone();
    let match_rec = v23_recording_mbid.clone();
    let match_rt = v23_rt_mbid.clone();
    let match_date = v23_date.clone();
    identify.recall_from(move |facts| {
        if facts.title != match_album {
            return RecallResult::default();
        }
        RecallResult {
            releases: vec![Release {
                id: match_rel.clone(),
                release_group_id: match_rg.clone(),
                title: match_album.clone(),
                artists: vec![CreditedArtist {
                    id: match_art_id.clone(),
                    name: match_artist.clone(),
                    sort_name: Some(match_artist.clone()),
                    join: String::new(),
                    disambiguation: None,
                }],
                date: match_date.clone(),
                original_date: match_date.clone(),
                genres: vec![],
                tracks: facts
                    .tracks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| ReleaseTrack {
                        id: match_rt.clone(),
                        recording_id: match_rec.clone(),
                        title: t.title.clone(),
                        artists: vec![CreditedArtist {
                            id: match_art_id.clone(),
                            name: match_artist.clone(),
                            sort_name: Some(match_artist.clone()),
                            join: String::new(),
                            disambiguation: None,
                        }],
                        disc: 1,
                        position: (i + 1) as u32,
                        absolute_position: (i + 1) as u32,
                        length_ms: t.duration_secs.map(|s| s * 1000),
                        isrcs: vec![],
                        genres: vec![],
                    })
                    .collect(),
                ..Release::default()
            }],
            ..RecallResult::default()
        }
    });

    let mut outbound = closed_outbound();
    outbound.musicbrainz = format!("{mock_base}/ws/2");
    outbound.brainzmash = format!("{mock_base}/ws/2");
    outbound.listenbrainz = mock_base;
    outbound.identify_providers = Port::given(identify);
    let app = TestApp::start_with("genre-ed-cache", outbound).await;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];

    let music = app.config.root_app_dir.join("music");
    // Keep management_full_v23.mp3 byte-for-byte untouched so its ID3v2.3 header is genuine.
    let _mp3 = plant(
        &music,
        "CacheBand/MP3Album/01.mp3",
        "management_full_v23.mp3",
    );

    // Plant an untagged album for filter=untagged in the album cleanup queue.
    let untagged = plant(
        &music,
        "UntaggedBand/ZeroGenre/01.flac",
        "management_full.flac",
    );
    save_tags(
        &untagged,
        &[
            TagEdit::new(TagField::Title, vec!["Plain Song".to_owned()]),
            TagEdit::new(TagField::Album, vec!["Zero Genre".to_owned()]),
            TagEdit::new(TagField::Artist, vec!["Untagged Band".to_owned()]),
            TagEdit::new(TagField::AlbumArtist, vec!["Untagged Band".to_owned()]),
            TagEdit::new(TagField::TrackNumber, vec!["1".to_owned()]),
            TagEdit::new(TagField::Genre, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        ],
    )
    .expect("tag untagged");

    // Also plant a mixed-genre album for the album cleanup queue.
    let mix1 = plant(&music, "MixBand/MixAlbum/01.flac", "management_full.flac");
    let mix2 = plant(&music, "MixBand/MixAlbum/02.flac", "management_full.flac");
    save_tags(
        &mix1,
        &[
            TagEdit::new(TagField::Title, vec!["Mix 1".to_owned()]),
            TagEdit::new(TagField::Album, vec!["Mix Album".to_owned()]),
            TagEdit::new(TagField::Artist, vec!["Mix Band".to_owned()]),
            TagEdit::new(TagField::AlbumArtist, vec!["Mix Band".to_owned()]),
            TagEdit::new(TagField::TrackNumber, vec!["1".to_owned()]),
            TagEdit::new(TagField::Genre, vec!["Rock".to_owned()]),
            TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        ],
    )
    .expect("tag mix1");
    save_tags(
        &mix2,
        &[
            TagEdit::new(TagField::Title, vec!["Mix 2".to_owned()]),
            TagEdit::new(TagField::Album, vec!["Mix Album".to_owned()]),
            TagEdit::new(TagField::Artist, vec!["Mix Band".to_owned()]),
            TagEdit::new(TagField::AlbumArtist, vec!["Mix Band".to_owned()]),
            TagEdit::new(TagField::TrackNumber, vec!["2".to_owned()]),
            TagEdit::new(TagField::Genre, vec!["Electronic".to_owned()]),
            TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        ],
    )
    .expect("tag mix2");

    app.add_library_folder("music", &music).await;

    let mp3_album_id: String = app
        .db()
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE relative_path = 'CacheBand/MP3Album/01.mp3'",
            [],
            |row| row.get(0),
        )
        .expect("mp3 album");
    let untagged_album_id: String = app
        .db()
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE relative_path = 'UntaggedBand/ZeroGenre/01.flac'",
            [],
            |row| row.get(0),
        )
        .expect("untagged album");
    let mix_album_id: String = app
        .db()
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE relative_path = 'MixBand/MixAlbum/01.flac'",
            [],
            |row| row.get(0),
        )
        .expect("mix album");

    wait_identified(&app, &headers, &mp3_album_id).await;

    // 1. Opening genre editor makes ZERO outbound HTTP calls and detects ID3v2.3 MP3.
    let mb_before = mb_hits.load(Ordering::SeqCst);
    let lb_before = lb_hits.load(Ordering::SeqCst);
    let (status, editor) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/albums/{mp3_album_id}/genre-editor"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editor}");
    assert_eq!(
        mb_hits.load(Ordering::SeqCst),
        mb_before,
        "GET genre-editor must make 0 MusicBrainz HTTP calls"
    );
    assert_eq!(
        lb_hits.load(Ordering::SeqCst),
        lb_before,
        "GET genre-editor must make 0 ListenBrainz HTTP calls"
    );
    assert_eq!(editor["has_id3v23_mp3"], json!(true), "{editor}");
    assert!(editor["proposed_genres"].is_array(), "{editor}");
    assert!(editor["excluded_by_limit"].is_array(), "{editor}");
    assert_eq!(
        editor["musicbrainz_cache_state"],
        json!("uncached"),
        "{editor}"
    );
    assert_eq!(
        editor["listenbrainz_cache_state"],
        json!("uncached"),
        "{editor}"
    );

    // 2. Explicit fetch-suggestions dials MB + LB once and caches both.
    let (status, fetched) = app
        .call(
            "POST",
            &format!(
                "/api/v3/library/management/albums/{mp3_album_id}/genre-editor/fetch-suggestions"
            ),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(mb_hits.load(Ordering::SeqCst), mb_before + 1);
    assert_eq!(lb_hits.load(Ordering::SeqCst), lb_before + 1);
    assert_eq!(
        fetched["musicbrainz_cache_state"],
        json!("cached"),
        "{fetched}"
    );
    assert_eq!(
        fetched["listenbrainz_cache_state"],
        json!("cached"),
        "{fetched}"
    );
    assert!(
        !fetched["musicbrainz_suggestions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !fetched["listenbrainz_suggestions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 3. Repeat POST fetch-suggestions AND re-opening GET genre-editor both hit
    //    local cache with 0 extra outbound HTTP calls.
    let (status, fetched2) = app
        .call(
            "POST",
            &format!(
                "/api/v3/library/management/albums/{mp3_album_id}/genre-editor/fetch-suggestions"
            ),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fetched2}");
    assert_eq!(mb_hits.load(Ordering::SeqCst), mb_before + 1);
    assert_eq!(lb_hits.load(Ordering::SeqCst), lb_before + 1);
    assert_eq!(
        fetched2["musicbrainz_cache_state"],
        json!("cached"),
        "{fetched2}"
    );
    assert_eq!(
        fetched2["listenbrainz_cache_state"],
        json!("cached"),
        "{fetched2}"
    );

    let (status, editor2) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/albums/{mp3_album_id}/genre-editor"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editor2}");
    assert_eq!(mb_hits.load(Ordering::SeqCst), mb_before + 1);
    assert_eq!(lb_hits.load(Ordering::SeqCst), lb_before + 1);
    assert_eq!(
        editor2["musicbrainz_cache_state"],
        json!("cached"),
        "{editor2}"
    );
    assert_eq!(
        editor2["listenbrainz_cache_state"],
        json!("cached"),
        "{editor2}"
    );

    // 4. Album cleanup queue filters & keyset cursor paging.
    let (status, untagged_page) = app
        .call(
            "GET",
            "/api/v3/library/management/genres/albums?filter=untagged&limit=10",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{untagged_page}");
    assert_eq!(untagged_page["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        untagged_page["items"][0]["local_album_id"],
        json!(untagged_album_id)
    );

    let (status, mixed_page) = app
        .call(
            "GET",
            "/api/v3/library/management/genres/albums?filter=mixed&limit=10",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{mixed_page}");
    assert_eq!(mixed_page["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        mixed_page["items"][0]["local_album_id"],
        json!(mix_album_id)
    );
    assert_eq!(mixed_page["items"][0]["mixed_across_tracks"], json!(true));

    // Cursor paging with limit=2 then 1 across 3 albums (filter=all).
    let (status, page1) = app
        .call(
            "GET",
            "/api/v3/library/management/genres/albums?filter=all&limit=2",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(page1["items"].as_array().unwrap().len(), 2);
    let cursor = page1["next_cursor"].as_str().expect("next_cursor");
    let (status, page2) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/genres/albums?filter=all&limit=2&cursor={cursor}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    let collected: Vec<String> = page1["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page2["items"].as_array().unwrap().iter())
        .map(|row| {
            assert!(row["proposed_genres"].is_array(), "{row}");
            assert!(row["excluded_by_limit"].is_array(), "{row}");
            row["local_album_id"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        collected.len(),
        3,
        "expected 3 albums across pages: {collected:?}"
    );
    let unique: std::collections::BTreeSet<String> = collected.into_iter().collect();
    let expected: std::collections::BTreeSet<String> =
        [mp3_album_id, untagged_album_id, mix_album_id]
            .into_iter()
            .collect();
    assert_eq!(
        unique, expected,
        "keyset paging must cover exact set with zero duplicates"
    );
    assert!(page2["next_cursor"].is_null(), "{page2}");

    app.stop().await;
}
