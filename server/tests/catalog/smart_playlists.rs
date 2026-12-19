//! Saved rule-group smart playlists evaluate live account rules and page independently of library size.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use droppedneedle_auth::{session::store::SessionKind, users::roles::Role};
use droppedneedle_catalog::{
    collections::smart_playlists::{self, SmartSummaryCache},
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

fn rating_at_least(stars: u8) -> Value {
    json!({
        "match": "all",
        "rules": [{"field": "rating", "op": "at_least", "value": stars}]
    })
}

fn rating_body(name: &str, stars: u8) -> Value {
    json!({
        "name": name,
        "rule_group": rating_at_least(stars),
        "sort": "title",
        "order": "asc",
        "limit": null,
    })
}

/// All smart-playlist journeys share one boot using distinct users and clean
/// catalog table cleanup before the 10k-track paging phase.
#[tokio::test]
async fn smart_playlists_scopes_cap_metadata_and_paging() {
    let app = TestApp::start("smart-playlists").await;

    phase_api_key_scopes(&app).await;
    phase_per_user_cap(&app).await;
    phase_batched_track_counts_and_cover_urls(&app).await;
    phase_rule_groups_merges_limits_cache_and_corrupt_rows(&app).await;
    app.seed(
        "DELETE FROM catalog_user_ratings;
         DELETE FROM catalog_user_favorites;
         DELETE FROM local_track_artists;
         DELETE FROM local_track_genres;
         DELETE FROM local_album_artwork;
         DELETE FROM local_album_external_identities;
         DELETE FROM local_tracks;
         UPDATE local_albums SET retired_into_album_id = NULL;
         DELETE FROM local_albums;
         DELETE FROM local_artist_aliases;
         UPDATE local_artists SET retired_into_artist_id = NULL;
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
                Some(json!({
                    "name": "Bad key",
                    "rule_group": rating_at_least(5),
                    "idempotency_key": bad_key
                })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "bad key: {bad_key:?}");
    }

    let key = "ad8c9ec9-6089-4bc5-8818-fe701d38e01e";
    let body = json!({
        "name": "Five stars",
        "rule_group": rating_at_least(5),
        "sort": "title",
        "order": "asc",
        "limit": null,
        "idempotency_key": key
    });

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
    )
    .await;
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
        rating_body(" ", 5),
        json!({"name":"Legacy","min_rating":5}),
        json!({"name":"Empty","rule_group":{"match":"all","rules":[]}}),
        json!({"name":"BadStars","rule_group":{"match":"all","rules":[{"field":"rating","op":"at_least","value":6}]}}),
        json!({"name":"ZeroLimit","rule_group":rating_at_least(5),"limit":0}),
        json!({"name":"HugeLimit","rule_group":rating_at_least(5),"limit":10001}),
        json!({"name":"BadArtist","rule_group":{"match":"all","rules":[{"field":"artist","op":"is","artist_id":"does-not-exist"}]}}),
        json!({"name":"UnknownField","rule_group":rating_at_least(5),"unknown_rule":true}),
    ] {
        let (status, body) = app.call("POST", BASE, &auth, Some(invalid.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {body}");
    }

    let (status, def) = app
        .call("POST", BASE, &auth, Some(rating_body("  Five stars  ", 5)))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{def}");
    assert_eq!(def["name"], "Five stars");
    assert_eq!(def["revision"], 1);
    assert_eq!(def["sort"], "title");
    assert_eq!(def["order"], "asc");
    assert_eq!(def["limit"], Value::Null);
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
        for (method, body) in [("PUT", Some(rating_body("Bad rev", 4))), ("DELETE", None)] {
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
            Some(rating_body("Four and five", 4)),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(changed["id"], def["id"]);
    assert_eq!(changed["revision"], 2);
    for (method, body) in [
        ("PUT", Some(rating_body("Old client", 5))),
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
            Some(rating_body("Renamed", 4)),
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
         INSERT INTO catalog_smart_playlists (id, user_id, name, rules_json)
         SELECT printf('sp-%03d', n), ?1, printf('Rule %03d', n),
                '{\"match\":\"all\",\"rules\":[{\"field\":\"rating\",\"op\":\"at_least\",\"value\":5}]}'
         FROM seq;",
        [&ada.user_id],
    )
    .await;

    // The 100th saved rule succeeds, and retrying its key at the cap returns it.
    let hundredth_key = "5bdf61c2-bbf0-4b34-a8c7-e56a363eb1f0";
    let hundredth_body = json!({
        "name": "Rule 100",
        "rule_group": rating_at_least(5),
        "idempotency_key": hundredth_key
    });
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
        .call("POST", BASE, &ada_auth, Some(rating_body("Rule 101", 5)))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");

    // Updating an existing rule still succeeds at the cap.
    let (status, updated) = app
        .call(
            "PUT",
            &format!("{BASE}/{hundredth_id}"),
            &ada_auth,
            Some(rating_body("Rule 100 edited", 4)),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    // Another user has their own independent cap.
    let (status, bobs) = app
        .call("POST", BASE, &bob_auth, Some(rating_body("Bob rule", 5)))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{bobs}");

    // Deleting one rule frees a slot for Ada.
    let (status, _) = app
        .call("DELETE", &format!("{BASE}/{hundredth_id}"), &ada_auth, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, replacement) = app
        .call("POST", BASE, &ada_auth, Some(rating_body("Replacement", 5)))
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
            Some(rating_body("Admin rule", 5)),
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
        .call("POST", BASE, &ro_auth, Some(rating_body("Blocked", 5)))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = app
        .call(
            "PUT",
            &format!("{BASE}/{id}"),
            &ro_auth,
            Some(rating_body("Blocked", 4)),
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
        ("POST", BASE.to_owned(), Some(rating_body("Blocked", 5))),
        ("GET", format!("{BASE}/{id}"), None),
        ("GET", format!("{BASE}/{id}/tracks"), None),
        (
            "PUT",
            format!("{BASE}/{id}"),
            Some(rating_body("Blocked", 4)),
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
        .call("POST", BASE, &auth, Some(rating_body("Five Stars", 5)))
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
        .call("POST", BASE, &auth, Some(rating_body("Four Plus", 4)))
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
        .call("POST", BASE, &auth, Some(rating_body("Three Plus", 3)))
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
    let by_name: HashMap<&str, &serde_json::Value> = listed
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

    // PUT recalculates track_count & cover_urls for the updated rule_group.
    let five_id = five["id"].as_str().unwrap();
    let (status, updated) = app
        .call(
            "PUT",
            &format!("{BASE}/{five_id}"),
            &auth,
            Some(rating_body("Five Stars", 4)),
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

/// Exercises rule-group smart playlist invariants:
/// - >12 same-album tracks still yield 4 distinct album covers (no 12-track under-sampling)
/// - `limit` clamps both summary `track_count` and multi-page `/tracks` walks (`MatchesCursor.y`)
/// - post-save artist merges resolve via batched `CURRENT_ARTISTS` and hydrate `artist_names`
/// - `SmartSummaryCache` invalidates on rating, favorite, artwork, and rowid-reuse mutations
/// - `v2:` idempotency hash refuses legacy pre-0220 hashes with 409
/// - non-owner and admin receive 404 on private smart playlists
/// - corrupt `rules_json` row is skipped on list, 500 on direct get/tracks, repairable via PUT/DELETE
async fn phase_rule_groups_merges_limits_cache_and_corrupt_rows(app: &TestApp) {
    let ada = app.login_user("rg-ada").await;
    let admin = app.login_admin().await;
    let auth = [("authorization", ada.authorization.as_str())];
    let admin_auth = [("authorization", admin.as_str())];

    // Seed 2 artists (one will merge into the other after playlist creation),
    // 4 albums with art (alb-big has 15 tracks alphabetically before alb-b/c/d),
    // plus genres.
    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
             ('art-old', 'Old Name', 'old name', 'group', 1, 1),
             ('art-new', 'Merged Band', 'merged band', 'group', 1, 1);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id,
             grouping_source, created_at, updated_at) VALUES
             ('rg-alb-1', 'r1', 'rg-g1', 'Big Album', 'big album', 'art-old', 'automatic', 1, 1),
             ('rg-alb-2', 'r1', 'rg-g2', 'Second', 'second', 'art-new', 'automatic', 1, 1),
             ('rg-alb-3', 'r1', 'rg-g3', 'Third', 'third', 'art-new', 'automatic', 1, 1),
             ('rg-alb-4', 'r1', 'rg-g4', 'Fourth', 'fourth', 'art-new', 'automatic', 1, 1);
         INSERT INTO local_album_artwork (local_album_id, source, version, updated_at) VALUES
             ('rg-alb-1', 'folder', 1, 1),
             ('rg-alb-2', 'folder', 1, 1),
             ('rg-alb-3', 'folder', 1, 1),
             ('rg-alb-4', 'folder', 1, 1);
         WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < 15)
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             album_title, album_title_folded, availability, file_format, ingest_source,
             imported_at, membership_source)
         SELECT printf('rg-t1-%02d', n), 'rg-alb-1', 'r1', '/rg/1/'||n, 'rg/1/'||n, 'rgh1-'||n,
             1, 1, 's', printf('Aaa %02d', n), printf('aaa %02d', n), 'Big Album', 'big album',
             'indexed', 'flac', 'scan', 100 + n, 'automatic'
         FROM seq;
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             album_title, album_title_folded, availability, file_format, ingest_source,
             imported_at, membership_source) VALUES
             ('rg-t2', 'rg-alb-2', 'r1', '/rg/2', 'rg/2', 'rgh2', 1, 1, 's', 'Zzz Two', 'zzz two', 'Second', 'second', 'indexed', 'flac', 'scan', 200, 'automatic'),
             ('rg-t3', 'rg-alb-3', 'r1', '/rg/3', 'rg/3', 'rgh3', 1, 1, 's', 'Zzz Three', 'zzz three', 'Third', 'third', 'indexed', 'flac', 'scan', 201, 'automatic'),
             ('rg-t4', 'rg-alb-4', 'r1', '/rg/4', 'rg/4', 'rgh4', 1, 1, 's', 'Zzz Four', 'zzz four', 'Fourth', 'fourth', 'indexed', 'flac', 'scan', 202, 'automatic');
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role)
         SELECT id, 0, 'art-old', 'main' FROM local_tracks WHERE id LIKE 'rg-t1-%';
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES
             ('rg-t2', 0, 'art-new', 'main'),
             ('rg-t3', 0, 'art-new', 'main'),
             ('rg-t4', 0, 'art-new', 'main');
         INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source)
         SELECT id, 0, 'Shoegaze', 'shoegaze', 'local' FROM local_tracks WHERE id LIKE 'rg-t%';",
    )
    .await;

    // 1. Seeded playlist with 15 same-album tracks first still collects all 4 distinct album covers.
    let (status, shoegaze) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({
                "name": "Shoegaze",
                "rule_group": {
                    "match": "all",
                    "rules": [{"field": "genre", "op": "is", "value": "  Shoegaze  "}]
                },
                "sort": "title",
                "order": "asc",
                "limit": null
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{shoegaze}");
    assert_eq!(shoegaze["track_count"], 18, "{shoegaze}");
    assert_eq!(
        shoegaze["cover_urls"],
        json!([
            "/api/v3/covers/album/rg-alb-1?size=250&v=1",
            "/api/v3/covers/album/rg-alb-4?size=250&v=1",
            "/api/v3/covers/album/rg-alb-3?size=250&v=1",
            "/api/v3/covers/album/rg-alb-2?size=250&v=1",
        ]),
        "15 same-album tracks ahead of albums 2-4 must still yield 4 distinct covers: {shoegaze}"
    );
    assert_eq!(
        shoegaze["rule_group"]["rules"][0]["value"], "Shoegaze",
        "genre value normalized on save"
    );

    // Non-owner admin still gets 404 on Ada's private smart playlist.
    let shoegaze_id = shoegaze["id"].as_str().unwrap();
    let (status, _) = app
        .call("GET", &format!("{BASE}/{shoegaze_id}"), &admin_auth, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 2. Limit clamping across pages (`date_added` desc, limit = 5, page size = 2 -> 2 + 2 + 1 = 5).
    let (status, capped) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({
                "name": "Latest 5 Shoegaze",
                "rule_group": {
                    "match": "all",
                    "rules": [{"field": "genre", "op": "is", "value": "Shoegaze"}]
                },
                "sort": "date_added",
                "order": "desc",
                "limit": 5
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{capped}");
    assert_eq!(capped["track_count"], 5, "{capped}");
    assert_eq!(capped["limit"], 5);
    assert_eq!(capped["sort"], "date_added");
    assert_eq!(capped["order"], "desc");
    let capped_id = capped["id"].as_str().unwrap();
    let mut collected = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let url = match &cursor {
            Some(c) => format!("{BASE}/{capped_id}/tracks?limit=2&cursor={c}"),
            None => format!("{BASE}/{capped_id}/tracks?limit=2"),
        };
        let (status, page) = app.call("GET", &url, &auth, None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["total"], 5, "total clamped to playlist limit");
        pages += 1;
        for item in page["items"].as_array().unwrap() {
            collected.push(item["id"].as_str().unwrap().to_owned());
        }
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(
        collected,
        vec!["rg-t4", "rg-t3", "rg-t2", "rg-t1-15", "rg-t1-14"]
    );

    // 3. Post-save artist merge resolution via CURRENT_ARTISTS + artist_names hydration.
    let (status, artist_pl) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({
                "name": "Band Cuts",
                "rule_group": {
                    "match": "all",
                    "rules": [{"field": "artist", "op": "is", "artist_id": "art-old"}]
                }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{artist_pl}");
    assert_eq!(artist_pl["track_count"], 15);
    assert_eq!(artist_pl["artist_names"]["art-old"], "Old Name");
    let artist_pl_id = artist_pl["id"].as_str().unwrap();

    // Retire art-old into art-new and reassign art-old's tracks to art-new (as a merge does).
    app.seed(
        "UPDATE local_artists SET retired_into_artist_id = 'art-new' WHERE id = 'art-old';
         INSERT INTO local_artist_aliases (alias, local_artist_id, kind, created_at)
         VALUES ('art-old', 'art-new', 'merged_artist', 2);
         UPDATE local_track_artists SET local_artist_id = 'art-new' WHERE local_artist_id = 'art-old';"
            .to_owned(),
    )
    .await;

    let (status, merged_get) = app
        .call("GET", &format!("{BASE}/{artist_pl_id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{merged_get}");
    assert_eq!(
        merged_get["track_count"], 18,
        "merged artist resolves to art-new's 18 tracks: {merged_get}"
    );
    assert_eq!(
        merged_get["artist_names"]["art-old"], "Merged Band",
        "artist_names hydrates stored id to live target display_name"
    );
    let (status, merged_tracks) = app
        .call(
            "GET",
            &format!("{BASE}/{artist_pl_id}/tracks?limit=50"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{merged_tracks}");
    assert_eq!(merged_tracks["total"], 18);

    // 3b. Saved smart playlist with a `year` range rule.
    app.seed(
        "UPDATE local_tracks SET year = 1998 WHERE id = 'rg-t2';
         UPDATE local_tracks SET year = 2004 WHERE id = 'rg-t3';
         UPDATE local_tracks SET year = 2015 WHERE id = 'rg-t4';"
            .to_owned(),
    )
    .await;
    let (status, year_pl) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({
                "name": "Late 90s - Early 00s",
                "rule_group": {
                    "match": "all",
                    "rules": [{"field": "year", "op": "between", "min": 1995, "max": 2005}]
                },
                "sort": "title",
                "order": "asc"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{year_pl}");
    assert_eq!(year_pl["track_count"], 2, "{year_pl}");
    let year_pl_id = year_pl["id"].as_str().unwrap();
    let (status, year_tracks) = app
        .call("GET", &format!("{BASE}/{year_pl_id}/tracks"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{year_tracks}");
    assert_eq!(year_tracks["total"], 2);
    let year_ids: Vec<&str> = year_tracks["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(year_ids, vec!["rg-t3", "rg-t2"]);

    // 4. SmartSummaryCache invalidation on favorite, artwork version, and rating rowid-reuse mutations.
    let (status, fav_pl) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({
                "name": "My Favs",
                "rule_group": {
                    "match": "all",
                    "rules": [{"field": "favorite", "value": true}]
                }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{fav_pl}");
    assert_eq!(fav_pl["track_count"], 0);
    let fav_pl_id = fav_pl["id"].as_str().unwrap();

    // Warm cache read, then insert favorite -> commit advances -> cache reflects immediately.
    let (status, warm) = app
        .call("GET", &format!("{BASE}/{fav_pl_id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(warm["track_count"], 0);

    app.seed_with(
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at)
         VALUES (?1, 'track', 'rg-t2', 10);",
        [&ada.user_id],
    )
    .await;
    let (status, after_fav) = app
        .call("GET", &format!("{BASE}/{fav_pl_id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after_fav["track_count"], 1);
    assert_eq!(
        after_fav["cover_urls"],
        json!(["/api/v3/covers/album/rg-alb-2?size=250&v=1"])
    );

    // Artwork version bump invalidates cached cover URL immediately.
    app.seed(
        "UPDATE local_album_artwork SET version = 9 WHERE local_album_id = 'rg-alb-2';".to_owned(),
    )
    .await;
    let (status, after_art) = app
        .call("GET", &format!("{BASE}/{fav_pl_id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        after_art["cover_urls"],
        json!(["/api/v3/covers/album/rg-alb-2?size=250&v=9"])
    );

    // Rowid reuse: delete favorite row and insert a different track at the same rowid -> cache updates.
    app.seed_with(
        "DELETE FROM catalog_user_favorites WHERE user_id = ?1 AND item_id = 'rg-t2'",
        [&ada.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at)
         VALUES (?1, 'track', 'rg-t3', 10)",
        [&ada.user_id],
    )
    .await;
    let (status, after_reuse) = app
        .call("GET", &format!("{BASE}/{fav_pl_id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        after_reuse["cover_urls"],
        json!(["/api/v3/covers/album/rg-alb-3?size=250&v=1"]),
        "rowid reuse must never serve stale cover URLs from cache"
    );

    // 5. Catalog path (complement-only `genre is_not`) counts & streams covers cleanly.
    let (status, not_rock) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({
                "name": "No Holiday",
                "rule_group": {
                    "match": "all",
                    "rules": [{"field": "genre", "op": "is_not", "value": "Holiday"}]
                },
                "sort": "title",
                "order": "asc",
                "limit": 10
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{not_rock}");
    assert_eq!(not_rock["track_count"], 10);
    assert!(!not_rock["cover_urls"].as_array().unwrap().is_empty());

    // 6. Legacy pre-0220 create receipt (no `v2:` prefix) returns 409 Conflict on key reuse.
    let legacy_key = "33333333-3333-4333-8333-333333333333";
    app.seed_with(
        "INSERT INTO catalog_smart_playlist_creates (user_id, idempotency_key, request_hash, playlist_id, created_at)
         VALUES (?1, ?2, 'deadbeeflegacyhash', ?3, 1000);",
        [&ada.user_id, legacy_key, fav_pl_id],
    )
    .await;
    let (status, _) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({
                "name": "My Favs",
                "rule_group": {"match": "all", "rules": [{"field": "favorite", "value": true}]},
                "idempotency_key": legacy_key
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "pre-0220 hash without v2: prefix must not match post-0220 create"
    );

    // 7. Corrupt rules_json row resilience: skipped on list, 500 on get/tracks, repairable/deletable.
    app.seed_with(
        "INSERT INTO catalog_smart_playlists (id, user_id, name, rules_json)
         VALUES ('sp-corrupt', ?1, 'Broken', '{}');",
        [&ada.user_id],
    )
    .await;
    let (status, listed) = app.call("GET", BASE, &auth, None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let ids: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&fav_pl_id), "healthy playlists still list");
    assert!(!ids.contains(&"sp-corrupt"), "corrupt row skipped in list");

    let (status, _) = app
        .call("GET", &format!("{BASE}/sp-corrupt"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let (status, _) = app
        .call("GET", &format!("{BASE}/sp-corrupt/tracks"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let (status, _) = app
        .call(
            "DELETE",
            &format!("{BASE}/sp-corrupt?expected_revision=1"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn deleted_create_key_prunes_after_30_day_ttl() {
    let rig = AuthRig::new("smart-ttl").await;
    let user = rig.seed_user("ttl-ada", Role::User).await;
    let db = &rig.platform.db;
    let catalog = LocalCatalog::new(db.clone());
    let files = LibraryFiles::new(
        db.clone(),
        rig.platform.clock.clone(),
        SharedResolver::default(),
    );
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
        events: rig.platform.events.clone(),
        smart_summaries: Arc::new(SmartSummaryCache::new()),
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
    let deleted_body = json!({
        "name": "Temp list",
        "rule_group": rating_at_least(5),
        "idempotency_key": deleted_key
    });
    let live_body = json!({
        "name": "Kept list",
        "rule_group": rating_at_least(4),
        "idempotency_key": live_key
    });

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
        Some(json!({
            "name": "Different payload",
            "rule_group": rating_at_least(4),
            "idempotency_key": live_key
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Saved smart playlists with `play_count` / `last_played`:
    // - SmartSummaryCache invalidates on 1-second `clock_bucket` ticks AND `db_commit` writes
    // - `MatchesCursor.at` pins the recency cutoff across pages and rejects expired/future cursors
    let t0: i64 = 1_790_000_000_000;
    let day_ms: i64 = 86_400_000;
    rig.clock().set(t0);
    let uid = user.id.clone();
    db.write(
        droppedneedle_kernel::db::Lane::Foreground,
        "seed smart history tracks",
        move |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
            tx.execute_batch(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES \
                  ('ah1', 'Aurora', 'aurora', 'person', 100, 100); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                  album_artist_name, album_artist_name_folded, album_artist_id, year, \
                  grouping_source, created_at, updated_at) VALUES \
                  ('alh1', 'r1', 'gh1', 'History LP', 'history lp', 'Aurora', 'aurora', 'ah1', 2020, 'automatic', 100, 100); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
                  file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, \
                  artist_name_folded, album_title, album_title_folded, album_artist_name, \
                  album_artist_name_folded, disc_number, track_number, year, duration_seconds, \
                  file_format, availability, ingest_source, imported_at, membership_source) VALUES \
                  ('th1', 'alh1', 'r1', '/m/th1.flac', 'th1.flac', 'hth1', 1000, 1, 'sth1', 'Alpha', 'alpha', \
                   'Aurora', 'aurora', 'History LP', 'history lp', 'Aurora', 'aurora', 1, 1, 2020, 180.0, 'flac', 'indexed', 'scan', 100, 'automatic'), \
                  ('th2', 'alh1', 'r1', '/m/th2.flac', 'th2.flac', 'hth2', 1000, 1, 'sth2', 'Beta', 'beta', \
                   'Aurora', 'aurora', 'History LP', 'history lp', 'Aurora', 'aurora', 1, 2, 2020, 180.0, 'flac', 'indexed', 'scan', 100, 'automatic'), \
                  ('th3', 'alh1', 'r1', '/m/th3.flac', 'th3.flac', 'hth3', 1000, 1, 'sth3', 'Gamma', 'gamma', \
                   'Aurora', 'aurora', 'History LP', 'history lp', 'Aurora', 'aurora', 1, 3, 2020, 180.0, 'flac', 'indexed', 'scan', 100, 'automatic'); \
                 INSERT INTO library_play_history \
                  (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) VALUES \
                  ('sh-1', '{uid}', 'th1', 'alh1', 'ah1', 'Alpha', 'Aurora', {p1}), \
                  ('sh-2', '{uid}', 'th1', 'alh1', 'ah1', 'Alpha', 'Aurora', {p2}), \
                  ('sh-3', '{uid}', 'th2', 'alh1', 'ah1', 'Beta', 'Aurora', {p3});",
                p1 = t0 - day_ms,
                p2 = t0 - 2 * day_ms,
                // Expires 501ms after t0 (still cached inside bucket t0/1000, expires on t0+1000 bucket).
                p3 = t0 - 7 * day_ms + 500,
            ))?;
            Ok(())
        },
    )
    .await
    .expect("seed history tracks");

    let (status, plays_pl) = send(
        "POST",
        BASE,
        Some(json!({
            "name": "Played Tracks",
            "rule_group": {"match": "all", "rules": [{"field": "play_count", "op": "at_least", "value": 1}]},
            "sort": "title",
            "order": "asc"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{plays_pl}");
    assert_eq!(plays_pl["track_count"], 2);
    let plays_id = plays_pl["id"].as_str().unwrap().to_owned();

    let (status, recent_pl) = send(
        "POST",
        BASE,
        Some(json!({
            "name": "Recent Week",
            "rule_group": {"match": "all", "rules": [{"field": "last_played", "op": "in_last", "days": 7}]},
            "sort": "title",
            "order": "asc"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{recent_pl}");
    assert_eq!(recent_pl["track_count"], 2);
    let recent_id = recent_pl["id"].as_str().unwrap().to_owned();

    // Within the same 1-second clock bucket (t0 + 600ms), SmartSummaryCache serves the cached snapshot.
    rig.clock().set(t0 + 600);
    let (status, same_bucket) = send("GET", &format!("{BASE}/{recent_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{same_bucket}");
    assert_eq!(
        same_bucket["track_count"], 2,
        "sub-second read reuses 1-second clock_bucket cache"
    );

    // Crossing into the next 1-second clock bucket (t0 + 1000ms) invalidates the cache with zero DB writes.
    rig.clock().set(t0 + 1_000);
    let (status, next_bucket) = send("GET", &format!("{BASE}/{recent_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{next_bucket}");
    assert_eq!(
        next_bucket["track_count"], 1,
        "1-second clock_bucket advance invalidates cached last_played summary"
    );

    // Recording a new play bumps Db::commits(), immediately invalidating both summaries in the same second.
    let t1 = t0 + 1_000;
    let uid2 = user.id.clone();
    db.write(
        droppedneedle_kernel::db::Lane::Foreground,
        "record new plays",
        move |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
            tx.execute_batch(&format!(
                "INSERT INTO library_play_history \
                  (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) VALUES \
                  ('sh-4', '{uid2}', 'th3', 'alh1', 'ah1', 'Gamma', 'Aurora', {t1}), \
                  ('sh-5', '{uid2}', 'th2', 'alh1', 'ah1', 'Beta', 'Aurora', {boundary});",
                boundary = t1 - 7 * day_ms,
            ))?;
            Ok(())
        },
    )
    .await
    .expect("record plays");
    let (status, updated_plays) = send("GET", &format!("{BASE}/{plays_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{updated_plays}");
    assert_eq!(updated_plays["track_count"], 3);
    let (status, updated_recent) = send("GET", &format!("{BASE}/{recent_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{updated_recent}");
    assert_eq!(updated_recent["track_count"], 3);

    // MatchesCursor.at pinning: page 1 pins t1; advancing clock past th2's cutoff keeps page 2 stable.
    let (status, p1) = send("GET", &format!("{BASE}/{recent_id}/tracks?limit=1"), None).await;
    assert_eq!(status, StatusCode::OK, "{p1}");
    assert_eq!(p1["total"], 3);
    assert_eq!(p1["items"][0]["id"], "th1");
    let c1 = p1["next_cursor"].as_str().expect("cursor 1").to_owned();

    rig.clock().set(t1 + 60_000);
    let (status, p2) = send(
        "GET",
        &format!("{BASE}/{recent_id}/tracks?limit=1&cursor={c1}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p2}");
    assert_eq!(
        p2["total"], 3,
        "pinned cursor preserves page 1 snapshot total"
    );
    assert_eq!(p2["items"][0]["id"], "th2");
    let c2 = p2["next_cursor"].as_str().expect("cursor 2").to_owned();

    let (status, p3) = send(
        "GET",
        &format!("{BASE}/{recent_id}/tracks?limit=1&cursor={c2}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p3}");
    assert_eq!(p3["total"], 3);
    assert_eq!(p3["items"][0]["id"], "th3");
    assert!(p3["next_cursor"].is_null());

    // Expired (>24h) and future (at > now) MatchesCursor tokens return 400 INVALID_INPUT.
    rig.clock().set(t1 + day_ms + 1);
    let (status, expired) = send(
        "GET",
        &format!("{BASE}/{recent_id}/tracks?limit=1&cursor={c1}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{expired}");
    assert_eq!(expired["error"]["code"], "INVALID_INPUT");

    rig.clock().set(t1 - 1);
    let (status, future) = send(
        "GET",
        &format!("{BASE}/{recent_id}/tracks?limit=1&cursor={c1}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{future}");
    assert_eq!(future["error"]["code"], "INVALID_INPUT");
}
