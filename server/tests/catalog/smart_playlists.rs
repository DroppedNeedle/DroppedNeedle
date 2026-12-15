//! Saved rules use live account ratings and page independently of the library size.
use std::collections::HashSet;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use droppedneedle_auth::{session::store::SessionKind, users::roles::Role};
use droppedneedle_catalog::{
    collections::smart_playlists,
    local::{LibraryDeps, store::LocalCatalog},
    lyrics::LyricsService,
};
use droppedneedle_library::scan::coordinator::SharedResolver;
use droppedneedle_media::stream::local_files::LibraryFiles;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::{
    TestApp,
    auth::{AuthRig, test_principal, with_test_principal},
    bundles::NoOnlineLyrics,
    request_scope,
};

const BASE: &str = "/api/v3/smart-playlists";

/// All smart-playlist journeys (API key scopes, 100-rule per-user cap, batched
/// track counts & distinct cover URLs, and 10k-track cursor paging) share one
/// boot using distinct users and clean catalog table cleanup before paging.
#[tokio::test]
async fn smart_playlists_scopes_cap_metadata_and_paging() {
    let app = TestApp::start("smart-playlists").await;

    phase_api_key_scopes(&app).await;
    phase_per_user_cap(&app).await;
    phase_batched_track_counts_and_cover_urls(&app).await;
    app.seed(
        "DELETE FROM catalog_user_ratings;
         DELETE FROM local_album_artwork;
         DELETE FROM local_album_external_identities;
         DELETE FROM local_tracks;
         UPDATE local_albums SET retired_into_album_id = NULL;
         DELETE FROM local_albums;
         DELETE FROM local_artists;"
            .to_owned(),
    )
    .await;
    phase_rated_tracks_paging_and_rating_changes(&app).await;

    app.stop().await;
}

async fn phase_create_keys_are_account_scoped(app: &TestApp, ada: &str, bob: &str) {
    let ada_auth = [("authorization", ada)];
    let bob_auth = [("authorization", bob)];
    for bad_key in ["", "   ", "not-a-uuid"] {
        let (status, _) = app
            .call(
                "POST",
                BASE,
                &ada_auth,
                Some(json!({"name": "Bad key", "min_rating": 5, "idempotency_key": bad_key})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "bad key: {bad_key:?}");
    }

    let key = "ad8c9ec9-6089-4bc5-8818-fe701d38e01e";
    let body = json!({"name":"Five stars","min_rating":5,"idempotency_key":key});

    let (left, right) = tokio::join!(
        app.call("POST", BASE, &ada_auth, Some(body.clone())),
        app.call("POST", BASE, &ada_auth, Some(body.clone()))
    );
    let statuses = [left.0, right.0];
    assert!(
        statuses.contains(&StatusCode::CREATED) && statuses.contains(&StatusCode::OK),
        "expected one 201 and one 200, got {statuses:?}"
    );
    assert_eq!(left.1["id"], right.1["id"]);
    assert_eq!(left.1["revision"], 1);

    let (status, separate) = app.call("POST", BASE, &bob_auth, Some(body.clone())).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(left.1["id"], separate["id"]);
    let separate_id = separate["id"].as_str().unwrap();
    let (status, _) = app
        .call("DELETE", &format!("{BASE}/{separate_id}"), &bob_auth, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let mut changed = body.clone();
    changed["name"] = json!("Other rule");
    let (status, _) = app.call("POST", BASE, &ada_auth, Some(changed)).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let id = left.1["id"].as_str().unwrap();
    let (status, _) = app
        .call("DELETE", &format!("{BASE}/{id}"), &ada_auth, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Deleted tombstone blocks resurrection within the 30-day TTL.
    let (status, _) = app.call("POST", BASE, &ada_auth, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

async fn phase_rated_tracks_paging_and_rating_changes(app: &TestApp) {
    let ada = app.login_user("page-ada").await;
    let bob = app.login_user("page-bob").await;
    phase_create_keys_are_account_scoped(app, &ada.authorization, &bob.authorization).await;
    let auth = [("authorization", ada.authorization.as_str())];
    // Equal titles throughout exercise the file-id tie breaker at every boundary.
    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
         VALUES ('artist', 'Artist', 'artist', 'group', 1, 1);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id,
             grouping_source, created_at, updated_at)
         VALUES ('alb', 'r1', 'alb', 'Album', 'album', 'artist', 'automatic', 1, 1);
         WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < 10002)
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded,
             availability, file_format, ingest_source, imported_at, membership_source)
         SELECT printf('t%05d',n), 'alb','r1','/music/'||n,n,n,1,1,'s','Song','song','Album','album',
             CASE WHEN n=10002 THEN 'missing' ELSE 'indexed' END,'flac','scan',1,'automatic'
         FROM seq;",
    ).await;
    app.seed_with(
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
         SELECT ?1, 'track', id, 5, 1 FROM local_tracks WHERE id <> 't10001'",
        [&ada.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
         VALUES (?1, 'track', 't10001', 5, 1)",
        [&bob.user_id],
    )
    .await;

    for invalid in [
        json!({"name":" ","min_rating":5}),
        json!({"name":"Stars","min_rating":0}),
        json!({"name":"Stars","min_rating":6}),
        json!({"name":"Stars","min_rating":5,"unknown_rule":true}),
    ] {
        let (status, _) = app.call("POST", BASE, &auth, Some(invalid)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, def) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({"name":"  Five stars  ","min_rating":5})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{def}");
    assert_eq!(def["name"], "Five stars");
    assert_eq!(def["revision"], 1);
    let (status, others) = app
        .call("GET", BASE, &[("authorization", &bob.authorization)], None)
        .await;
    assert_eq!((status, others), (StatusCode::OK, json!([])));
    let path = format!("{BASE}/{}/tracks", def["id"].as_str().unwrap());
    let (status, _) = app
        .call("GET", &format!("{path}?cursor=malformed!"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, first_page) = app
        .call("GET", &format!("{path}?limit=501"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first_page["items"].as_array().unwrap().len(), 500);
    let first_cursor = first_page["next_cursor"].as_str().unwrap();
    let mut url = format!("{path}?limit=500");
    let mut seen = HashSet::new();
    loop {
        let (status, page) = app.call("GET", &url, &auth, None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        if seen.is_empty() {
            assert_eq!(page["total"], 10000);
        }
        for track in page["items"].as_array().unwrap() {
            let id = track["id"].as_str().unwrap();
            assert!(seen.insert(id.to_owned()), "Duplicate {id}");
        }
        let Some(next) = page["next_cursor"].as_str() else {
            break;
        };
        url = format!("{path}?limit=500&cursor={next}");
    }
    assert_eq!(seen.len(), 10000);
    assert!(!seen.contains("t10001"), "Another user's rating");
    assert!(!seen.contains("t10002"), "A missing file");

    app.seed_with(
        "UPDATE catalog_user_ratings SET rating=4 WHERE user_id=?1 AND item_id='t00001'",
        [&ada.user_id],
    )
    .await;
    let (status, page) = app
        .call("GET", &format!("{path}?limit=1"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 9999);
    assert_eq!(page["items"][0]["id"], "t00002");

    let definition = format!("{BASE}/{}", def["id"].as_str().unwrap());
    for bad in [0_i64, -1] {
        for (method, body) in [
            ("PUT", Some(json!({"name":"Bad rev", "min_rating":4}))),
            ("DELETE", None),
        ] {
            let (status, _) = app
                .call(
                    method,
                    &format!("{definition}?expected_revision={bad}"),
                    &auth,
                    body,
                )
                .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{method} expected_revision={bad}"
            );
        }
    }

    let (status, changed) = app
        .call(
            "PUT",
            &format!("{definition}?expected_revision=1"),
            &auth,
            Some(json!({"name":"Four and five", "min_rating":4})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(changed["id"], def["id"]);
    assert_eq!(changed["revision"], 2);
    for (method, body) in [
        ("PUT", Some(json!({"name":"Old client", "min_rating":5}))),
        ("DELETE", None),
    ] {
        let (status, _) = app
            .call(
                method,
                &format!("{definition}?expected_revision=1"),
                &auth,
                body.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = app
            .call(
                method,
                &format!("{definition}?expected_revision=2"),
                &[("authorization", &bob.authorization)],
                body,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, unchanged) = app.call("GET", &definition, &auth, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unchanged, changed);
    let (status, _) = app
        .call("GET", &format!("{path}?cursor={first_cursor}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, page) = app
        .call("GET", &format!("{path}?limit=1"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 10000);
    assert_eq!(page["items"][0]["id"], "t00001");
    let rev2_cursor = page["next_cursor"].as_str().unwrap();

    // Editing only the name bumps revision and invalidates the previous cursor.
    let (status, renamed) = app
        .call(
            "PUT",
            &format!("{definition}?expected_revision=2"),
            &auth,
            Some(json!({"name":"Renamed", "min_rating":4})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["revision"], 3);
    let (status, _) = app
        .call("GET", &format!("{path}?cursor={rev2_cursor}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = app
        .call(
            "DELETE",
            &format!("{definition}?expected_revision=3"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

async fn phase_per_user_cap(app: &TestApp) {
    let ada = app.login_user("cap-ada").await;
    let bob = app.login_user("cap-bob").await;
    let ada_auth = [("authorization", ada.authorization.as_str())];
    let bob_auth = [("authorization", bob.authorization.as_str())];

    app.seed_with(
        "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < 99)
         INSERT INTO catalog_smart_playlists (id, user_id, name, min_rating)
         SELECT printf('sp-%03d', n), ?1, printf('Rule %03d', n), 5 FROM seq;",
        [&ada.user_id],
    )
    .await;

    // The 100th saved rule succeeds, and retrying its key at the cap returns it.
    let hundredth_key = "5bdf61c2-bbf0-4b34-a8c7-e56a363eb1f0";
    let hundredth_body =
        json!({"name": "Rule 100", "min_rating": 5, "idempotency_key": hundredth_key});
    let (status, hundredth) = app
        .call("POST", BASE, &ada_auth, Some(hundredth_body.clone()))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{hundredth}");
    let hundredth_id = hundredth["id"].as_str().unwrap();

    let (status, retried) = app
        .call("POST", BASE, &ada_auth, Some(hundredth_body))
        .await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(retried["id"], hundredth["id"]);

    // The 101st is rejected with 400.
    let (status, rejected) = app
        .call(
            "POST",
            BASE,
            &ada_auth,
            Some(json!({"name": "Rule 101", "min_rating": 5})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");

    // Updating an existing rule still succeeds at the cap.
    let (status, updated) = app
        .call(
            "PUT",
            &format!("{BASE}/{hundredth_id}"),
            &ada_auth,
            Some(json!({"name": "Rule 100 edited", "min_rating": 4})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    // Another user has their own independent cap.
    let (status, bobs) = app
        .call(
            "POST",
            BASE,
            &bob_auth,
            Some(json!({"name": "Bob rule", "min_rating": 5})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{bobs}");

    // Deleting one rule frees a slot for Ada.
    let (status, _) = app
        .call("DELETE", &format!("{BASE}/{hundredth_id}"), &ada_auth, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, replacement) = app
        .call(
            "POST",
            BASE,
            &ada_auth,
            Some(json!({"name": "Replacement", "min_rating": 5})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{replacement}");
}

async fn phase_api_key_scopes(app: &TestApp) {
    let admin = app.login_admin().await;
    let admin_auth = [("authorization", admin.as_str())];

    let (status, created) = app
        .call(
            "POST",
            BASE,
            &admin_auth,
            Some(json!({"name": "Admin rule", "min_rating": 5})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().unwrap();

    let (status, ro_res) = app
        .call(
            "POST",
            "/api/v3/admin/api-keys",
            &admin_auth,
            Some(json!({"name": "ro", "scope": "read_only", "expiry": "never"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{ro_res}");
    let ro_key = ro_res["token"].as_str().unwrap();
    let ro_auth = [("x-api-key", ro_key)];

    let (status, sh_res) = app
        .call(
            "POST",
            "/api/v3/admin/api-keys",
            &admin_auth,
            Some(json!({"name": "sh", "scope": "stats_health", "expiry": "never"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{sh_res}");
    let sh_key = sh_res["token"].as_str().unwrap();
    let sh_auth = [("x-api-key", sh_key)];

    // read_only allows GET on list, single rule, and tracks.
    for path in [
        BASE.to_owned(),
        format!("{BASE}/{id}"),
        format!("{BASE}/{id}/tracks"),
    ] {
        let (status, body) = app.call("GET", &path, &ro_auth, None).await;
        assert_eq!(status, StatusCode::OK, "read_only GET {path}: {body}");
    }

    // read_only denies POST, PUT, DELETE.
    let (status, _) = app
        .call(
            "POST",
            BASE,
            &ro_auth,
            Some(json!({"name": "Blocked", "min_rating": 5})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = app
        .call(
            "PUT",
            &format!("{BASE}/{id}"),
            &ro_auth,
            Some(json!({"name": "Blocked", "min_rating": 4})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = app
        .call("DELETE", &format!("{BASE}/{id}"), &ro_auth, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // stats_health denies all smart playlist routes.
    for (method, path, body) in [
        ("GET", BASE.to_owned(), None),
        (
            "POST",
            BASE.to_owned(),
            Some(json!({"name": "Blocked", "min_rating": 5})),
        ),
        ("GET", format!("{BASE}/{id}"), None),
        ("GET", format!("{BASE}/{id}/tracks"), None),
        (
            "PUT",
            format!("{BASE}/{id}"),
            Some(json!({"name": "Blocked", "min_rating": 4})),
        ),
        ("DELETE", format!("{BASE}/{id}"), None),
    ] {
        let (status, _) = app.call(method, &path, &sh_auth, body).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "stats_health {method} {path}"
        );
    }
}

async fn phase_batched_track_counts_and_cover_urls(app: &TestApp) {
    let ada = app.login_user("meta-ada").await;
    let bob = app.login_user("meta-bob").await;
    let auth = [("authorization", ada.authorization.as_str())];

    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
         VALUES ('a1', 'Artist', 'artist', 'group', 1, 1);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id,
             grouping_source, created_at, updated_at, retired_into_album_id) VALUES
             ('alb1', 'r1', 'g1', 'One', 'one', 'a1', 'automatic', 1, 1, NULL),
             ('alb2', 'r1', 'g2', 'Two', 'two', 'a1', 'automatic', 1, 1, NULL),
             ('alb3', 'r1', 'g3', 'Three', 'three', 'a1', 'automatic', 1, 1, NULL),
             ('alb4', 'r1', 'g4', 'Four', 'four', 'a1', 'automatic', 1, 1, NULL),
             ('alb5', 'r1', 'g5', 'Five', 'five', 'a1', 'automatic', 1, 1, NULL),
             ('alb-noart', 'r1', 'g6', 'NoArt', 'noart', 'a1', 'automatic', 1, 1, NULL),
             ('alb-dead-rg', 'r1', 'g8', 'DeadRg', 'deadrg', 'a1', 'automatic', 1, 1, NULL),
             ('alb-ret', 'r1', 'g7', 'Retired', 'retired', 'a1', 'automatic', 1, 1, 'alb1');
         INSERT INTO local_album_artwork (local_album_id, source, version, updated_at) VALUES
             ('alb1', 'folder', 2, 1),
             ('alb2', 'embedded', 5, 1),
             ('alb4', 'folder', 1, 1),
             ('alb5', 'folder', 1, 1);
         INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid,
             decision_source, selected_at) VALUES
             ('alb1', 'musicbrainz', '11111111-1111-1111-1111-111111111111', 'manual', 1),
             ('alb3', 'musicbrainz', '33333333-3333-3333-3333-333333333333', 'manual', 1),
             ('alb-dead-rg', 'musicbrainz', '44444444-4444-4444-4444-444444444444', 'manual', 1);
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             album_title, album_title_folded, availability, file_format, ingest_source,
             imported_at, membership_source) VALUES
             ('t-dead', 'alb-dead-rg', 'r1', '/m/0', '0', 'h0', 1, 1, 's', 'AaaDead', 'aaadead', 'DeadRg', 'deadrg', 'indexed', 'flac', 'scan', 1, 'automatic'),
             ('t1a', 'alb1', 'r1', '/m/1a', '1a', 'h1a', 1, 1, 's', 'Alpha', 'alpha', 'One', 'one', 'indexed', 'flac', 'scan', 1, 'automatic'),
             ('t1b', 'alb1', 'r1', '/m/1b', '1b', 'h1b', 1, 1, 's', 'Beta', 'beta', 'One', 'one', 'indexed', 'flac', 'scan', 1, 'automatic'),
             ('t2',  'alb2', 'r1', '/m/2',  '2',  'h2',  1, 1, 's', 'Gamma', 'gamma', 'Two', 'two', 'indexed', 'flac', 'scan', 1, 'automatic'),
             ('t3',  'alb3', 'r1', '/m/3',  '3',  'h3',  1, 1, 's', 'Delta', 'delta', 'Three', 'three', 'indexed', 'flac', 'scan', 1, 'automatic'),
             ('t4',  'alb4', 'r1', '/m/4',  '4',  'h4',  1, 1, 's', 'Epsilon', 'epsilon', 'Four', 'four', 'indexed', 'flac', 'scan', 1, 'automatic'),
             ('t5',  'alb5', 'r1', '/m/5',  '5',  'h5',  1, 1, 's', 'Zeta', 'zeta', 'Five', 'five', 'indexed', 'flac', 'scan', 1, 'automatic'),
             ('t6',  'alb-noart', 'r1', '/m/6', '6', 'h6', 1, 1, 's', 'Eta', 'eta', 'NoArt', 'noart', 'indexed', 'flac', 'scan', 1, 'automatic'),
             ('t-miss', 'alb1', 'r1', '/m/m', 'm', 'hm', 1, 1, 's', 'Miss', 'miss', 'One', 'one', 'missing', 'flac', 'scan', 1, 'automatic'),
             ('t-ret', 'alb-ret', 'r1', '/m/r', 'r', 'hr', 1, 1, 's', 'Ret', 'ret', 'Retired', 'retired', 'indexed', 'flac', 'scan', 1, 'automatic');",
    )
    .await;

    // Mark alb-dead-rg's release-group cover as known missing so its dead URL
    // is skipped and cannot steal one of the 4 collage slots.
    app.state()
        .catalog
        .artwork
        .cache()
        .put_miss(
            "caa:release-group:44444444-4444-4444-4444-444444444444:500",
            3600,
        )
        .await;

    // Ada rates: t-dead=5 (known-missing RG cover), t1a=5, t1b=5 (same album -> 1 distinct cover),
    // t2=5, t3=4 (valid RG cover), t4=3, t5=3, t6=5 (no art), t-miss=5 (missing), t-ret=5 (retired album).
    // Bob rates t5=5.
    app.seed_with(
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES
             (?1, 'track', 't-dead', 5, 1),
             (?1, 'track', 't1a', 5, 1),
             (?1, 'track', 't1b', 5, 1),
             (?1, 'track', 't2', 5, 1),
             (?1, 'track', 't6', 5, 1),
             (?1, 'track', 't-miss', 5, 1),
             (?1, 'track', 't-ret', 5, 1),
             (?1, 'track', 't3', 4, 1),
             (?1, 'track', 't4', 3, 1),
             (?1, 'track', 't5', 3, 1),
             (?2, 'track', 't5', 5, 1);",
        [&ada.user_id, &bob.user_id],
    )
    .await;

    let (status, five) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({"name": "Five Stars", "min_rating": 5})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{five}");
    assert_eq!(
        five["track_count"], 5,
        "t-dead, t1a, t1b, t2, t6 only: {five}"
    );
    assert_eq!(
        five["cover_urls"],
        json!([
            "/api/v3/covers/album/alb1?size=250&v=2",
            "/api/v3/covers/album/alb2?size=250&v=5",
        ]),
        "known-missing RG cover is excluded, local artwork preferred and deduped per album: {five}"
    );

    let (status, four) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({"name": "Four Plus", "min_rating": 4})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{four}");
    assert_eq!(four["track_count"], 6, "{four}");
    assert_eq!(
        four["cover_urls"],
        json!([
            "/api/v3/covers/album/alb1?size=250&v=2",
            "/api/v3/covers/album/alb3?size=250",
            "/api/v3/covers/album/alb2?size=250&v=5",
        ]),
        "{four}"
    );

    let (status, three) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({"name": "Three Plus", "min_rating": 3})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{three}");
    assert_eq!(three["track_count"], 8, "{three}");
    let three_covers = three["cover_urls"].as_array().unwrap();
    assert_eq!(
        three_covers.len(),
        4,
        "capped at 4 valid distinct covers after skipping known-missing cover: {three}"
    );
    assert!(
        !three_covers
            .iter()
            .any(|v| v.as_str().unwrap().contains("/alb-dead-rg?")),
        "known-missing RG cover must not occupy any slot: {three}"
    );
    let unique: HashSet<&str> = three_covers.iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(unique.len(), 4);

    let (status, listed) = app.call("GET", BASE, &auth, None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let by_name: std::collections::HashMap<&str, &serde_json::Value> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["name"].as_str().unwrap(), row))
        .collect();
    assert_eq!(by_name["Five Stars"]["track_count"], 5);
    assert_eq!(by_name["Four Plus"]["track_count"], 6);
    assert_eq!(by_name["Three Plus"]["track_count"], 8);
    assert_eq!(
        by_name["Three Plus"]["cover_urls"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    // PUT recalculates track_count & cover_urls for the updated min_rating (outside the write tx).
    let five_id = five["id"].as_str().unwrap();
    let (status, updated) = app
        .call(
            "PUT",
            &format!("{BASE}/{five_id}"),
            &auth,
            Some(json!({"name": "Five Stars", "min_rating": 4})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["track_count"], 6, "{updated}");
    assert_eq!(updated["cover_urls"].as_array().unwrap().len(), 3);

    // GET /tracks reads only the playlist definition and returns matching tracks cleanly.
    let (status, matches) = app
        .call("GET", &format!("{BASE}/{five_id}/tracks"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{matches}");
    assert_eq!(matches["total"], 6, "{matches}");
}

#[tokio::test]
async fn deleted_create_key_prunes_after_30_day_ttl() {
    let rig = AuthRig::new("smart-ttl").await;
    let user = rig.seed_user("ttl-ada", Role::User).await;
    let db = &rig.platform.db;
    let catalog = LocalCatalog::new(db.clone());
    let files = LibraryFiles::new(db.clone(), SharedResolver::default());
    let releases = crate::common::bundles::offline_catalog(db, rig.deps.clone());
    let covers = droppedneedle_catalog::wiring::artwork(
        &rig.platform,
        &crate::common::catalog_inputs(&rig.platform),
        releases.clone(),
    );
    let deps = LibraryDeps {
        lyrics: Arc::new(LyricsService::new(
            catalog.clone(),
            files,
            Arc::new(NoOnlineLyrics),
            Arc::clone(&rig.platform.clock),
        )),
        catalog,
        upgrade_policy: rig.config.live(),
        covers,
        releases,
        clock: Arc::clone(&rig.platform.clock),
    };
    let router = request_scope(with_test_principal(
        smart_playlists::routes().with_state(deps).into_router(),
        test_principal(&user.id, Role::User, "s1", SessionKind::Standard),
    ));

    let send = |method: &str, uri: &str, body: Option<Value>| {
        let router = router.clone();
        let method = method.to_owned();
        let uri = uri.to_owned();
        async move {
            let mut builder = Request::builder().method(method.as_str()).uri(&uri);
            let body = match body {
                Some(json) => {
                    builder = builder.header("content-type", "application/json");
                    Body::from(serde_json::to_vec(&json).unwrap())
                }
                None => Body::empty(),
            };
            let res = router.oneshot(builder.body(body).unwrap()).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let json = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            };
            (status, json)
        }
    };

    let deleted_key = "11111111-1111-4111-8111-111111111111";
    let live_key = "22222222-2222-4222-8222-222222222222";
    let deleted_body =
        json!({"name": "Temp list", "min_rating": 5, "idempotency_key": deleted_key});
    let live_body = json!({"name": "Kept list", "min_rating": 4, "idempotency_key": live_key});

    let (status, created) = send("POST", BASE, Some(deleted_body.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let first_id = created["id"].as_str().unwrap().to_owned();

    let (status, live) = send("POST", BASE, Some(live_body.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{live}");
    let live_id = live["id"].as_str().unwrap().to_owned();

    let (status, _) = send("DELETE", &format!("{BASE}/{first_id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Within 30 days, the deleted tombstone refuses resurrection.
    rig.clock().advance(29 * 86_400_000);
    let (status, _) = send("POST", BASE, Some(deleted_body.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Once 30 days have elapsed, the deleted tombstone prunes and creation succeeds.
    rig.clock().advance(86_400_000);
    let (status, recreated) = send("POST", BASE, Some(deleted_body)).await;
    assert_eq!(status, StatusCode::CREATED, "{recreated}");
    assert_ne!(recreated["id"], first_id);

    // Live playlist receipts are never pruned by age.
    let (status, reused_live) = send("POST", BASE, Some(live_body)).await;
    assert_eq!(status, StatusCode::OK, "{reused_live}");
    assert_eq!(reused_live["id"], live_id);

    let (status, _) = send(
        "POST",
        BASE,
        Some(json!({"name": "Different payload", "min_rating": 4, "idempotency_key": live_key})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}
