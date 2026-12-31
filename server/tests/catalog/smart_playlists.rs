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
    phase_narrow_rules_nested_sorts_and_nsp_import(&app).await;
    app.seed(
        "DELETE FROM library_play_history;
         DELETE FROM catalog_user_ratings;
         DELETE FROM catalog_user_favorites;
         DELETE FROM local_track_artists;
         DELETE FROM local_track_genres;
         DELETE FROM local_album_artwork;
         DELETE FROM local_album_external_identities;
         DELETE FROM local_album_artists;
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

    // Saved smart playlists with no Jellyfin id yet are found by a scan of
    // the small playlist table and a probe of the playlist-kind partial
    // index, not a scan of every stored Jellyfin id.
    {
        use droppedneedle_kernel::db::statement::Declared;
        let text = droppedneedle_compat::test_support::statement_files()
            .into_iter()
            .flat_map(|file| file.declared)
            .find_map(|declared| match declared {
                Declared::Statement(one)
                    if one
                        .name()
                        .ends_with("::jellyfin::ids::sql::NEW_SMART_PLAYLISTS") =>
                {
                    Some(one.text())
                }
                _ => None,
            })
            .expect("NEW_SMART_PLAYLISTS is registered");
        let plan: Vec<String> = app
            .db()
            .prepare(&format!("EXPLAIN QUERY PLAN {text}"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|line| line.contains("idx_compat_jellyfin_ids_current")),
            "NEW_SMART_PLAYLISTS must probe the playlist-kind index: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.starts_with("SCAN j")
                    || line.starts_with("SCAN compat_jellyfin_ids")),
            "NEW_SMART_PLAYLISTS must never scan compat_jellyfin_ids: {plan:?}"
        );
    }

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
    let (status, _) = app
        .call(
            "POST",
            &format!("{BASE}/import"),
            &ro_auth,
            Some(json!({"content": "{\"all\":[]}", "file_name": "x.nsp"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // stats_health denies all smart playlist routes.
    for (method, path, body) in [
        ("GET", BASE.to_owned(), None),
        ("POST", BASE.to_owned(), Some(rating_body("Blocked", 5))),
        (
            "POST",
            format!("{BASE}/import"),
            Some(json!({"content": "{\"all\":[]}", "file_name": "x.nsp"})),
        ),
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

async fn phase_narrow_rules_nested_sorts_and_nsp_import(app: &TestApp) {
    app.seed(
        "DELETE FROM library_play_history;
         DELETE FROM catalog_user_ratings;
         DELETE FROM catalog_user_favorites;
         DELETE FROM local_track_artists;
         DELETE FROM local_track_genres;
         DELETE FROM local_album_artwork;
         DELETE FROM local_album_external_identities;
         DELETE FROM local_album_artists;
         DELETE FROM local_tracks;
         UPDATE local_albums SET retired_into_album_id = NULL;
         DELETE FROM local_albums;
         DELETE FROM local_artist_aliases;
         UPDATE local_artists SET retired_into_artist_id = NULL;
         DELETE FROM local_artists;"
            .to_owned(),
    )
    .await;
    let ada = app.login_user("rules-nested").await;
    let auth = [("authorization", ada.authorization.as_str())];
    let now_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let day_ms = 86_400_000_i64;
    let artists = [
        ("nsp-art-a", "Aurora Test", "aurora test", "person"),
        ("nsp-art-b", "Merged Band", "merged band", "person"),
        ("nsp-art-old", "Old Name", "old name", "person"),
        ("nsp-duo-1", "Duo Test", "duo test", "person"),
        ("nsp-duo-2", "Duo Test", "duo test", "person"),
        ("nsp-crowd-1", "Crowd", "crowd", "person"),
        ("nsp-crowd-2", "Crowd", "crowd", "person"),
        ("nsp-crowd-3", "Crowd", "crowd", "person"),
        ("nsp-crowd-4", "Crowd", "crowd", "person"),
        ("nsp-crowd-5", "Crowd", "crowd", "person"),
    ];
    let artist_values = artists
        .iter()
        .map(|(id, display, folded, kind)| {
            format!("('{id}', '{display}', '{folded}', '{kind}', 1, 1)")
        })
        .collect::<Vec<_>>()
        .join(",");
    let albums = [
        ("nsp-alb-1", "First", "first", "nsp-art-a", 2020),
        ("nsp-alb-2", "Second", "second", "nsp-art-a", 2021),
        ("nsp-alb-3", "Third", "third", "nsp-art-old", 2004),
        ("nsp-alb-4", "Fourth", "fourth", "nsp-art-b", 1995),
        ("nsp-alb-5", "Fifth", "fifth", "nsp-art-a", 2020),
    ];
    let album_values = albums
        .iter()
        .map(|(id, title, folded, artist, year)| {
            format!("('{id}', 'r1', '{id}', '{title}', '{folded}', '{artist}', 'automatic', 1, 1, {year})")
        })
        .collect::<Vec<_>>()
        .join(",");
    let track_artist_roles = "('nsp-t3', 1, 'nsp-duo-1', 'guest'),
         ('nsp-t5', 1, 'nsp-duo-2', 'guest'),
         ('nsp-t6', 2, 'nsp-crowd-1', 'guest'),
         ('nsp-t6', 3, 'nsp-crowd-2', 'guest'),
         ('nsp-t6', 4, 'nsp-crowd-3', 'guest'),
         ('nsp-t6', 5, 'nsp-crowd-4', 'guest'),
         ('nsp-t6', 6, 'nsp-crowd-5', 'guest')";
    let artwork = albums
        .iter()
        .map(|(id, ..)| format!("('{id}', 'folder', 1, 1)"))
        .collect::<Vec<_>>()
        .join(",");
    let album_artists = [
        ("nsp-alb-1", 0, "nsp-art-a"),
        ("nsp-alb-2", 0, "nsp-art-a"),
        ("nsp-alb-2", 1, "nsp-art-b"),
        ("nsp-alb-3", 0, "nsp-art-old"),
        ("nsp-alb-4", 0, "nsp-art-b"),
        ("nsp-alb-5", 0, "nsp-art-a"),
    ]
    .iter()
    .map(|(album, position, artist)| format!("('{album}', {position}, '{artist}', 'main')"))
    .collect::<Vec<_>>()
    .join(",");
    let tracks = [
        (
            "nsp-t1",
            "nsp-alb-1",
            "Alpha",
            "Aurora Test",
            "First",
            "nsp-art-a",
            2020,
            180.0_f64,
            "flac",
            "NULL",
            now_ms - 40 * day_ms,
        ),
        (
            "nsp-t2",
            "nsp-alb-1",
            "Beta",
            "Aurora Test",
            "First",
            "nsp-art-a",
            2020,
            180.0,
            "m4a",
            "24",
            now_ms - 50 * day_ms,
        ),
        (
            "nsp-t3",
            "nsp-alb-2",
            "Gamma",
            "Duo Test",
            "Second",
            "nsp-art-b",
            2021,
            180.7,
            "m4a",
            "NULL",
            now_ms - 2 * day_ms,
        ),
        (
            "nsp-t4",
            "nsp-alb-3",
            "Delta",
            "Old Name",
            "Third",
            "nsp-art-old",
            2004,
            240.0,
            "mp3",
            "NULL",
            now_ms - 5 * day_ms,
        ),
        (
            "nsp-t5",
            "nsp-alb-4",
            "Epsilon",
            "Duo Test",
            "Fourth",
            "nsp-art-b",
            1995,
            600.0,
            "flac",
            "NULL",
            now_ms - 10 * day_ms,
        ),
        (
            "nsp-t6",
            "nsp-alb-5",
            "Zeta",
            "Aurora Test",
            "Fifth",
            "nsp-art-a",
            2020,
            60.0,
            "aac",
            "NULL",
            now_ms - 90 * day_ms,
        ),
    ];
    let track_values = tracks
        .iter()
        .map(
            |(
                id,
                album,
                title,
                artist,
                album_title,
                _credit,
                year,
                duration,
                format,
                bit_depth,
                imported,
            )| {
                let folded = title.to_ascii_lowercase();
                format!(
                    "('{id}', '{album}', 'r1', '/m/{id}', '{id}', 'h-{id}', 1000, 1, 's-{id}', \
                 '{title}', '{folded}', '{artist}', '{folded}', '{album_title}', \
                 '{album_folded}', '{artist}', '{folded}', 1, 1, {year}, {duration}, \
                 '{format}', {bit_depth}, 'indexed', 'scan', {imported}, 'automatic')",
                    album_folded = album_title.to_ascii_lowercase(),
                )
            },
        )
        .collect::<Vec<_>>()
        .join(",");
    let track_artists = format!(
        "{},{}",
        tracks
            .iter()
            .map(|(id, _album, _title, _artist, _album_title, credit, ..)| {
                format!("('{id}', 0, '{credit}', 'main')")
            })
            .collect::<Vec<_>>()
            .join(","),
        track_artist_roles
    );
    let genres = [
        ("nsp-t1", "NspOne"),
        ("nsp-t2", "NspTwo"),
        ("nsp-t3", "NspOne"),
        ("nsp-t4", "NspTwo"),
        ("nsp-t5", "NspThree"),
        ("nsp-t6", "NspOne"),
    ]
    .iter()
    .map(|(track, genre)| {
        format!(
            "('{track}', 0, '{genre}', '{genre_lower}', 'local')",
            genre_lower = genre.to_ascii_lowercase()
        )
    })
    .collect::<Vec<_>>()
    .join(",");
    app.seed(&format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES {artist_values};
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at, year)
         VALUES {album_values};
         INSERT INTO local_album_artwork (local_album_id, source, version, updated_at) VALUES {artwork};
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES {album_artists};
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash,
             file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name,
             artist_name_folded, album_title, album_title_folded, album_artist_name,
             album_artist_name_folded, disc_number, track_number, year, duration_seconds,
             file_format, bit_depth, availability, ingest_source, imported_at, membership_source)
         VALUES {track_values};
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES {track_artists};
         INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) VALUES {genres};"
    ))
    .await;
    app.seed_with(
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES
             (?1, 'track', 'nsp-t1', 5, 1),
             (?1, 'track', 'nsp-t2', 4, 1),
             (?1, 'track', 'nsp-t3', 4, 2),
             (?1, 'track', 'nsp-t4', 5, 3),
             (?1, 'track', 'nsp-t5', 3, 4);",
        [&ada.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES
             (?1, 'track', 'nsp-t1', 1);",
        [&ada.user_id],
    )
    .await;
    let plays = [
        ("ph-nsp-1", "nsp-t1", now_ms - 10_000),
        ("ph-nsp-2", "nsp-t1", now_ms - 9_000),
        ("ph-nsp-3", "nsp-t1", now_ms - 8_000),
        ("ph-nsp-4", "nsp-t2", now_ms - 7_000),
        ("ph-nsp-5", "nsp-t3", now_ms - 6_000),
        ("ph-nsp-6", "nsp-t3", now_ms - 5_000),
        ("ph-nsp-7", "nsp-t4", now_ms - 4_000),
        ("ph-nsp-8", "nsp-t4", now_ms - 3_000),
        ("ph-nsp-9", "nsp-t4", now_ms - 2_000),
        ("ph-nsp-10", "nsp-t4", now_ms - 1_000),
        ("ph-nsp-11", "nsp-t4", now_ms - 500),
    ];
    let play_values = plays
        .iter()
        .map(|(id, track, played)| {
            let row = tracks.iter().find(|t| t.0 == *track).unwrap();
            format!(
                "('{id}', '{}', '{track}', '{}', '{}', 'Song', 'Artist', {played})",
                ada.user_id, row.1, row.5
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    app.seed(&format!(
        "INSERT INTO library_play_history
             (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at)
         VALUES {play_values};"
    ))
    .await;

    let create = |body: Value| {
        let auth = [("authorization", ada.authorization.as_str())];
        async move {
            let (status, saved) = app.call("POST", BASE, &auth, Some(body)).await;
            (status, saved)
        }
    };
    let track_ids = |page: &Value| -> Vec<String> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    };

    // 1. Nested CNF (all of an any group with a 0-count member) and DNF.
    let (status, cnf) = create(json!({
        "name": "Nested CNF",
        "rule_group": {
            "match": "all",
            "rules": [{"field": "rating", "op": "at_least", "value": 4}],
            "groups": [{"match": "any", "rules": [
                {"field": "genre", "op": "is", "value": "NoSuchGenre"},
                {"field": "genre", "op": "is", "value": "NspOne"}
            ]}]
        },
        "sort": "title",
        "order": "asc"
    }))
    .await;
    assert_eq!(status, StatusCode::CREATED, "{cnf}");
    assert_eq!(cnf["track_count"], 2, "{cnf}"); // t1, t3 (rated at least 4, genre NspOne)
    let cnf_id = cnf["id"].as_str().unwrap();
    let (status, cnf_tracks) = app
        .call(
            "GET",
            &format!("{BASE}/{cnf_id}/tracks?limit=50"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cnf_tracks}");
    assert_eq!(track_ids(&cnf_tracks), vec!["nsp-t1", "nsp-t3"]);

    let (status, cnf_broad) = create(json!({
        "name": "Nested CNF only any candidate",
        "rule_group": {
            "match": "all",
            "rules": [{"field": "genre", "op": "is_not", "value": "NoSuchGenre"}],
            "groups": [{"match": "any", "rules": [
                {"field": "genre", "op": "is", "value": "NoSuchGenre"},
                {"field": "genre", "op": "is", "value": "NspOne"}
            ]}]
        },
        "sort": "title",
        "order": "asc"
    }))
    .await;
    assert_eq!(status, StatusCode::CREATED, "{cnf_broad}");
    assert_eq!(cnf_broad["track_count"], 3, "{cnf_broad}");
    let cnf_broad_id = cnf_broad["id"].as_str().unwrap();
    let (status, cnf_broad_tracks) = app
        .call(
            "GET",
            &format!("{BASE}/{cnf_broad_id}/tracks?limit=50"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cnf_broad_tracks}");
    assert_eq!(
        track_ids(&cnf_broad_tracks),
        vec!["nsp-t1", "nsp-t3", "nsp-t6"]
    );

    let (status, dnf) = create(json!({
        "name": "Nested DNF",
        "rule_group": {
            "match": "any",
            "rules": [{"field": "artist", "op": "is", "artist_id": "nsp-art-b"}],
            "groups": [{"match": "all", "rules": [
                {"field": "genre", "op": "is", "value": "NspOne"},
                {"field": "year", "op": "is", "value": 2020}
            ]}]
        },
        "sort": "title",
        "order": "asc"
    }))
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dnf}");
    assert_eq!(dnf["track_count"], 4, "{dnf}"); // t1,t6 from any group + t3,t5 artist b
    let dnf_id = dnf["id"].as_str().unwrap();
    let (status, dnf_tracks) = app
        .call(
            "GET",
            &format!("{BASE}/{dnf_id}/tracks?limit=50"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{dnf_tracks}");
    let mut dnf_ids = track_ids(&dnf_tracks);
    dnf_ids.sort();
    assert_eq!(dnf_ids, vec!["nsp-t1", "nsp-t3", "nsp-t5", "nsp-t6"]);
    assert!(
        dnf["rule_group"]["groups"].as_array().unwrap().len() == 1,
        "nested group survives normalization: {dnf}"
    );

    // 2. date_added, duration inclusive edges, lossless (ALAC vs AAC), album_artist.
    let rule_ids = |body: Value| {
        let auth = [("authorization", ada.authorization.as_str())];
        async move {
            let (status, saved) = app.call("POST", BASE, &auth, Some(body)).await;
            assert_eq!(status, StatusCode::CREATED, "{saved}");
            let id = saved["id"].as_str().unwrap().to_owned();
            let (status, page) = app
                .call("GET", &format!("{BASE}/{id}/tracks?limit=50"), &auth, None)
                .await;
            assert_eq!(status, StatusCode::OK, "{page}");
            (saved, track_ids(&page))
        }
    };
    let (_saved, recent) = rule_ids(json!({
        "name": "Added recently",
        "rule_group": {"match": "all", "rules": [{"field": "date_added", "op": "in_last", "days": 30}]}
    }))
    .await;
    assert_eq!(recent, vec!["nsp-t4", "nsp-t5", "nsp-t3"]);
    let (_saved, older) = rule_ids(json!({
        "name": "Added older",
        "rule_group": {"match": "all", "rules": [{"field": "date_added", "op": "not_in_last", "days": 30}]}
    }))
    .await;
    assert_eq!(older, vec!["nsp-t1", "nsp-t2", "nsp-t6"]);

    let (_saved, at_least) = rule_ids(json!({
        "name": "At least 180s",
        "rule_group": {"match": "all", "rules": [{"field": "duration", "op": "at_least", "value": 180}]}
    }))
    .await;
    assert_eq!(
        at_least,
        vec!["nsp-t1", "nsp-t2", "nsp-t4", "nsp-t5", "nsp-t3"],
        "at_least includes 180.0, 180.7, 240 and 600 second tracks"
    );
    let (_saved, at_most) = rule_ids(json!({
        "name": "At most 180s",
        "rule_group": {"match": "all", "rules": [{"field": "duration", "op": "at_most", "value": 180}]}
    }))
    .await;
    assert_eq!(
        at_most,
        vec!["nsp-t1", "nsp-t2", "nsp-t6"],
        "at_most includes 60 and both exactly-180 second tracks"
    );
    let (_saved, between) = rule_ids(json!({
        "name": "180 to 240s",
        "rule_group": {"match": "all", "rules": [{"field": "duration", "op": "between", "min": 180, "max": 240}]}
    }))
    .await;
    assert_eq!(
        between,
        vec!["nsp-t1", "nsp-t2", "nsp-t4", "nsp-t3"],
        "inclusive duration edges include 180.7 and 240"
    );

    let (_saved, lossless) = rule_ids(json!({
        "name": "Lossless",
        "rule_group": {"match": "all", "rules": [{"field": "lossless", "value": true}]}
    }))
    .await;
    assert_eq!(
        lossless,
        vec!["nsp-t1", "nsp-t2", "nsp-t5"],
        "ALAC is lossless, AAC is not"
    );
    let (_saved, lossy) = rule_ids(json!({
        "name": "Lossy",
        "rule_group": {"match": "all", "rules": [{"field": "lossless", "value": false}]}
    }))
    .await;
    assert_eq!(lossy, vec!["nsp-t4", "nsp-t3", "nsp-t6"]);

    let (status, album_artist) = create(json!({
        "name": "Album artist",
        "rule_group": {"match": "all", "rules": [{"field": "album_artist", "op": "is", "artist_id": "nsp-art-old"}]},
        "sort": "title",
        "order": "asc"
    }))
    .await;
    assert_eq!(status, StatusCode::CREATED, "{album_artist}");
    assert_eq!(album_artist["track_count"], 1, "{album_artist}");
    let album_artist_id = album_artist["id"].as_str().unwrap().to_owned();
    app.seed(
        "UPDATE local_artists SET retired_into_artist_id = 'nsp-art-b' WHERE id = 'nsp-art-old';
         INSERT INTO local_artist_aliases (alias, local_artist_id, kind, created_at)
         VALUES ('nsp-art-old', 'nsp-art-b', 'merged_artist', 2);
         UPDATE local_album_artists SET local_artist_id = 'nsp-art-b' WHERE local_artist_id = 'nsp-art-old';
         UPDATE local_albums SET album_artist_id = 'nsp-art-b' WHERE album_artist_id = 'nsp-art-old';
         UPDATE local_track_artists SET local_artist_id = 'nsp-art-b' WHERE local_artist_id = 'nsp-art-old';"
            .to_owned(),
    )
    .await;
    let (status, merged_album_artist) = app
        .call("GET", &format!("{BASE}/{album_artist_id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{merged_album_artist}");
    assert_eq!(
        merged_album_artist["track_count"], 3,
        "{merged_album_artist}"
    );
    assert_eq!(
        merged_album_artist["artist_names"]["nsp-art-old"], "Merged Band",
        "album artist ids hydrate through merges: {merged_album_artist}"
    );

    // 3. Random paging seed stability and disjoint pages.
    let (status, random) = create(json!({
        "name": "Random One genre",
        "rule_group": {"match": "all", "rules": [{"field": "genre", "op": "is", "value": "NspOne"}]},
        "sort": "random",
        "order": "asc"
    }))
    .await;
    assert_eq!(status, StatusCode::CREATED, "{random}");
    let random_id = random["id"].as_str().unwrap();
    let (status, p1a) = app
        .call(
            "GET",
            &format!("{BASE}/{random_id}/tracks?limit=1&seed=424242"),
            &auth,
            None,
        )
        .await;
    let (status2, p1b) = app
        .call(
            "GET",
            &format!("{BASE}/{random_id}/tracks?limit=1&seed=424242"),
            &auth,
            None,
        )
        .await;
    assert_eq!((status, status2), (StatusCode::OK, StatusCode::OK));
    assert_eq!(
        p1a["items"], p1b["items"],
        "same seed gives same first page"
    );
    let (status, seed_a) = app
        .call(
            "GET",
            &format!("{BASE}/{random_id}/tracks?limit=3&seed=424242"),
            &auth,
            None,
        )
        .await;
    let (status2, seed_b) = app
        .call(
            "GET",
            &format!("{BASE}/{random_id}/tracks?limit=3&seed=7"),
            &auth,
            None,
        )
        .await;
    assert_eq!((status, status2), (StatusCode::OK, StatusCode::OK));
    assert_ne!(
        track_ids(&seed_a),
        track_ids(&seed_b),
        "different seeds shuffle differently"
    );
    let mut seen = track_ids(&p1a);
    let mut cursor = p1a["next_cursor"].as_str().map(str::to_owned);
    while let Some(next) = cursor {
        let (status, page) = app
            .call(
                "GET",
                &format!("{BASE}/{random_id}/tracks?limit=1&cursor={next}"),
                &auth,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        for id in track_ids(&page) {
            assert!(
                !seen.contains(&id),
                "random pages are disjoint: {seen:?} {id}"
            );
            seen.push(id);
        }
        cursor = page["next_cursor"].as_str().map(str::to_owned);
    }
    seen.sort();
    assert_eq!(seen, vec!["nsp-t1", "nsp-t3", "nsp-t6"]);

    // 4. Personal play-count sort with a limit; covers and paging.
    let (status, plays_pl) = create(json!({
        "name": "Top plays",
        "rule_group": {"match": "all", "rules": [{"field": "genre", "op": "is_not", "value": "NoSuchGenre"}]},
        "sort": "play_count",
        "order": "desc",
        "limit": 3
    }))
    .await;
    assert_eq!(status, StatusCode::CREATED, "{plays_pl}");
    assert_eq!(plays_pl["track_count"], 3, "{plays_pl}");
    let cover_urls = plays_pl["cover_urls"].as_array().unwrap();
    assert_eq!(
        cover_urls[0].as_str().unwrap(),
        "/api/v3/covers/album/nsp-alb-3?size=250&v=1",
        "limited personal-sort covers follow the playlist's top tracks: {plays_pl}"
    );
    let plays_id = plays_pl["id"].as_str().unwrap();
    let (status, page1) = app
        .call(
            "GET",
            &format!("{BASE}/{plays_id}/tracks?limit=2"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(track_ids(&page1), vec!["nsp-t4", "nsp-t1"]);
    let cursor1 = page1["next_cursor"]
        .as_str()
        .expect("page 2 cursor")
        .to_owned();
    let (status, page2) = app
        .call(
            "GET",
            &format!("{BASE}/{plays_id}/tracks?limit=2&cursor={cursor1}"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(page2["total"], 3, "limited personal sort total");
    assert_eq!(
        track_ids(&page2),
        vec!["nsp-t3"],
        "limited personal sort second page: {page2}"
    );

    // 5. Navidrome .nsp import reports and drafts.
    let import = |content: &str, file_name: Option<&str>| {
        let auth = [("authorization", ada.authorization.as_str())];
        let body = json!({"content": content, "file_name": file_name});
        async move {
            app.call("POST", &format!("{BASE}/import"), &auth, Some(body))
                .await
        }
    };
    let nsp_file = r#"{
        "name": "late-night",
        "all": [
            {"inTheLast": {"dateadded": 90}},
            {"is": {"filetype": "flac"}},
            {"is": {"artist": "Aurora Test"}},
            {"lt": {"bpm": 110}}
        ],
        "sort": "-rating,title",
        "limit": 25
    }"#;
    let (status, imported) = import(nsp_file, Some("late-night.nsp")).await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert_eq!(imported["kept"], 3, "{imported}");
    assert_eq!(imported["total"], 4, "{imported}");
    assert_eq!(imported["direction"], "mixed", "{imported}");
    assert_eq!(imported["artist_names"]["nsp-art-a"], "Aurora Test");
    assert!(imported["draft"].is_object(), "{imported}");
    assert_eq!(imported["draft"]["name"], "late-night");
    assert_eq!(imported["draft"]["sort"], "rating");
    assert_eq!(imported["draft"]["order"], "desc");
    assert_eq!(imported["draft"]["limit"], 25);
    let notes = imported["notes"].as_array().unwrap();
    assert!(notes.iter().any(|note| note["reason"] == "unknown_field"));
    assert!(
        notes
            .iter()
            .any(|note| note["reason"] == "format_approximated")
    );
    assert!(
        notes
            .iter()
            .any(|note| note["reason"] == "sort_keys_dropped")
    );
    let draft_input = json!({
        "name": imported["draft"]["name"],
        "rule_group": imported["draft"]["rule_group"],
        "sort": imported["draft"]["sort"],
        "order": imported["draft"]["order"],
        "limit": imported["draft"]["limit"]
    });
    let (status, saved) = create(draft_input).await;
    assert_eq!(status, StatusCode::CREATED, "{saved}");
    assert_eq!(
        saved["rule_group"], imported["draft"]["rule_group"],
        "saved draft round-trips"
    );
    let (status, saved_tracks) = app
        .call(
            "GET",
            &format!("{BASE}/{}/tracks?limit=50", saved["id"].as_str().unwrap()),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved_tracks}");
    assert_eq!(track_ids(&saved_tracks), vec!["nsp-t1", "nsp-t2"]);

    let ambiguous = r#"{"all":[{"is":{"artist":"Duo Test"}}]}"#;
    let (status, imported) = import(ambiguous, Some("duo.nsp")).await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert_eq!(imported["draft"]["rule_group"]["match"], "any");
    assert_eq!(
        imported["draft"]["rule_group"]["rules"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(imported["artist_names"]["nsp-duo-1"], "Duo Test");
    assert_eq!(imported["artist_names"]["nsp-duo-2"], "Duo Test");

    let unknown_artist = r#"{"all":[{"is":{"artist":"Nobody Here"}}]}"#;
    let (status, imported) = import(unknown_artist, None).await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert!(imported["draft"].is_null());
    assert_eq!(imported["direction"], "exact");
    assert_eq!(imported["kept"], 0);
    assert_eq!(imported["total"], 1);
    assert!(
        imported["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note["reason"] == "artist_not_found")
    );

    let crowd = r#"{"all":[{"is":{"artist":"Crowd"}}]}"#;
    let (status, imported) = import(crowd, None).await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert!(imported["draft"].is_null());
    assert!(
        imported["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note["reason"] == "artist_ambiguous")
    );

    let unsupported_file = r#"{"all":[{"is":{"bpm":110}},{"is":{"comment":"x"}}]}"#;
    let (status, imported) = import(unsupported_file, None).await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert!(imported["draft"].is_null());
    assert_eq!(imported["kept"], 0);
    assert_eq!(imported["total"], 2);

    let (status, malformed) = import("{not json", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{malformed}");
    let huge = format!(
        r#"{{"all":[{{"is":{{"genre":"{}"}}}}]}}"#,
        "a".repeat(70_000)
    );
    let (status, oversized) = import(&huge, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{oversized}");
    assert!(
        oversized["error"]["message"]
            .as_str()
            .unwrap()
            .contains("64 KB")
    );
    let (status, missing_roots) = import(r#"{"name":"none"}"#, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_roots}");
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
        sound_analysis: rig.config.live(),
        sound: droppedneedle_library::sound::SoundSearch::new(db.clone(), rig.config.live()),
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
                   'Aurora', 'aurora', 'History LP', 'history lp', 'Aurora', 'aurora', 1, 3, 2020, 180.0, 'flac', 'indexed', 'scan', 100, 'automatic'), \
                  ('th4', 'alh1', 'r1', '/m/th4.flac', 'th4.flac', 'hth4', 1000, 1, 'sth4', 'Delta', 'delta', \
                   'Aurora', 'aurora', 'History LP', 'history lp', 'Aurora', 'aurora', 1, 4, 2020, 180.0, 'flac', 'indexed', 'scan', {p3}, 'automatic'), \
                  ('th5', 'alh1', 'r1', '/m/th5.flac', 'th5.flac', 'hth5', 1000, 1, 'sth5', 'Echo', 'echo', \
                   'Aurora', 'aurora', 'History LP', 'history lp', 'Aurora', 'aurora', 1, 5, 2020, 180.0, 'flac', 'indexed', 'scan', {p2}, 'automatic'); \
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

    let (status, added_pl) = send(
        "POST",
        BASE,
        Some(json!({
            "name": "Added This Week",
            "rule_group": {"match": "all", "rules": [{"field": "date_added", "op": "in_last", "days": 7}]},
            "sort": "title",
            "order": "asc"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{added_pl}");
    assert_eq!(added_pl["track_count"], 2, "{added_pl}");
    let added_id = added_pl["id"].as_str().unwrap().to_owned();
    let (status, added_page) =
        send("GET", &format!("{BASE}/{added_id}/tracks?limit=1"), None).await;
    assert_eq!(status, StatusCode::OK, "{added_page}");
    assert_eq!(added_page["total"], 2);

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
    let (status, added_later) =
        send("GET", &format!("{BASE}/{added_id}/tracks?limit=1"), None).await;
    assert_eq!(status, StatusCode::OK, "{added_later}");
    assert_eq!(
        added_later["total"], 1,
        "clock-dependent rule total is never memoized stale across time"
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

    // Personal play-count order pins its play snapshot across pages: a play
    // landing after page 1 must not reorder page 2.
    rig.clock().set(t1);
    let (status, pinned_pl) = send(
        "POST",
        BASE,
        Some(json!({
            "name": "Pinned plays",
            "rule_group": {"match": "all", "rules": [{"field": "year", "op": "is", "value": 2020}]},
            "sort": "play_count",
            "order": "desc"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{pinned_pl}");
    assert_eq!(pinned_pl["track_count"], 5, "{pinned_pl}");
    let pinned_id = pinned_pl["id"].as_str().unwrap().to_owned();
    let (status, pin_page1) =
        send("GET", &format!("{BASE}/{pinned_id}/tracks?limit=1"), None).await;
    assert_eq!(status, StatusCode::OK, "{pin_page1}");
    assert_eq!(pin_page1["items"][0]["id"], "th1", "{pin_page1}");
    let pin_cursor = pin_page1["next_cursor"]
        .as_str()
        .expect("pin cursor")
        .to_owned();

    let pin_later = t1 + 60_000;
    rig.clock().set(pin_later);
    let uid3 = user.id.clone();
    db.write(
        droppedneedle_kernel::db::Lane::Foreground,
        "record pinned play",
        move |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
            tx.execute_batch(&format!(
                "INSERT INTO library_play_history \
                  (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) VALUES \
                  ('sh-6', '{uid3}', 'th2', 'alh1', 'ah1', 'Beta', 'Aurora', {pin_later});"
            ))?;
            Ok(())
        },
    )
    .await
    .expect("record pinned play");
    let (status, pin_page2) = send(
        "GET",
        &format!("{BASE}/{pinned_id}/tracks?limit=1&cursor={pin_cursor}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pin_page2}");
    assert_eq!(
        pin_page2["items"][0]["id"], "th2",
        "a play landing mid-walk does not reorder the pinned personal sort: {pin_page2}"
    );
}

#[tokio::test]
async fn sound_tag_rule_uses_covering_index_and_respects_off_state() {
    use droppedneedle_kernel::db::Lane;
    use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;

    let rig = AuthRig::new("smart-sound-tag").await;
    let user = rig.seed_user("sound-ada", Role::User).await;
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
        sound_analysis: rig.config.live(),
        sound: droppedneedle_library::sound::SoundSearch::new(db.clone(), rig.config.live()),
    };

    // Seed 3 live tracks:
    // - st1: live ambient tag (matching stat_revision)
    // - st2: STALE ambient tag (stat_revision mismatch -> must NOT match `is`, MUST match `is_not`)
    // - st3: live guitar tag (no ambient tag -> must NOT match `is`, MUST match `is_not`)
    db.write(
        Lane::Foreground,
        "seed sound tag smart playlist test",
        |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
            let vector = vec![0u8; 200 * 4];
            let tags = vec![0u8; 50];
            tx.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
                  VALUES ('sa1', 'Sonic Artist', 'sonic artist', 'person', 1, 1); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                  album_artist_name, album_artist_name_folded, album_artist_id, year, \
                  grouping_source, created_at, updated_at) \
                  VALUES ('sal1', 'r1', 'sal1', 'Sonic Album', 'sonic album', 'Sonic Artist', \
                  'sonic artist', 'sa1', 2022, 'automatic', 1000, 1000); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                  path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                  artist_name, artist_name_folded, album_title, album_title_folded, \
                  album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
                  duration_seconds, file_format, availability, ingest_source, imported_at, \
                  membership_source) VALUES \
                  ('st1', 'sal1', 'r1', '/m/st1.flac', 'st1.flac', 'hst1', 1000, 1, 'rev-live-1', \
                   'Drift', 'drift', 'Sonic Artist', 'sonic artist', 'Sonic Album', 'sonic album', \
                   'Sonic Artist', 'sonic artist', 1, 1, 2022, 200.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
                  ('st2', 'sal1', 'r1', '/m/st2.flac', 'st2.flac', 'hst2', 1000, 1, 'rev-live-2', \
                   'Echo', 'echo', 'Sonic Artist', 'sonic artist', 'Sonic Album', 'sonic album', \
                   'Sonic Artist', 'sonic artist', 1, 2, 2022, 210.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
                  ('st3', 'sal1', 'r1', '/m/st3.flac', 'st3.flac', 'hst3', 1000, 1, 'rev-live-3', \
                   'Pulse', 'pulse', 'Sonic Artist', 'sonic artist', 'Sonic Album', 'sonic album', \
                   'Sonic Artist', 'sonic artist', 1, 3, 2022, 220.0, 'flac', 'indexed', 'scan', 1000, 'automatic');",
            )?;
            for (tid, rev) in [("st1", "rev-live-1"), ("st2", "rev-live-2"), ("st3", "rev-live-3")]
            {
                tx.execute(
                    "INSERT INTO library_sound_analyses (local_track_id, analysis_version, \
                     stat_revision, model, outcome, vector, tags, analysed_seconds, analysed_at, \
                     tags_indexed_version) VALUES (?1, 1, ?2, 'MSD_musicnn', 'analysed', ?3, ?4, 1.0, 1000, 1)",
                    rusqlite::params![tid, rev, &vector, &tags],
                )?;
            }
            tx.execute_batch(
                "INSERT INTO library_track_sound_tags (local_track_id, analysis_version, tag_slug, score, stat_revision) VALUES \
                  ('st1', 1, 'ambient', 200, 'rev-live-1'), \
                  ('st2', 1, 'ambient', 200, 'rev-stale-old'), \
                  ('st3', 1, 'guitar', 190, 'rev-live-3');",
            )?;
            Ok(())
        },
    )
    .await
    .expect("seed sound tag fixtures");

    // Start with sound analysis OFF.
    rig.config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: false,
            sound_analysis_paused: false,
        })
        .expect("save off");

    let router = request_scope(with_test_principal(
        smart_playlists::routes()
            .with_state(deps.clone())
            .into_router()
            .merge(
                droppedneedle_catalog::local::routes()
                    .with_state(deps)
                    .into_router(),
            ),
        test_principal(&user.id, Role::User, "s-sound", SessionKind::Standard),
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

    // Unknown sound tag must be rejected with 400.
    let (status, _) = send(
        "POST",
        BASE,
        Some(json!({
            "name": "Bad tag",
            "rule_group": {"match": "all", "rules": [{"field": "sound_tag", "op": "is", "value": "not_a_tag"}]}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown tag rejected");

    // Create both `is` and `is_not` sound_tag playlists while sound analysis is OFF.
    let (status, pl_is) = send(
        "POST",
        BASE,
        Some(json!({
            "name": "Ambient Is",
            "rule_group": {"match": "all", "rules": [{"field": "sound_tag", "op": "is", "value": "ambient"}]},
            "sort": "title",
            "order": "asc"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create is playlist: {pl_is}");
    assert_eq!(
        pl_is["track_count"], 0,
        "sound_tag `is` must return 0 when sound analysis is OFF: {pl_is}"
    );
    let is_id = pl_is["id"].as_str().unwrap().to_owned();

    let (status, pl_not) = send(
        "POST",
        BASE,
        Some(json!({
            "name": "Ambient IsNot",
            "rule_group": {"match": "all", "rules": [{"field": "sound_tag", "op": "is_not", "value": "ambient"}]},
            "sort": "title",
            "order": "asc"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "create is_not playlist: {pl_not}"
    );
    assert_eq!(
        pl_not["track_count"], 0,
        "sound_tag `is_not` must ALSO return 0 when sound analysis is OFF (never complement live_total): {pl_not}"
    );
    let not_id = pl_not["id"].as_str().unwrap().to_owned();

    // Direct library track list with `rule_group` also returns 0 for both when OFF.
    let encode_query = |raw: &str| -> String {
        let mut out = String::with_capacity(raw.len() * 2);
        for byte in raw.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                out.push(byte as char);
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        out
    };
    let is_q = encode_query(
        &serde_json::to_string(&json!({
            "match": "all",
            "rules": [{"field": "sound_tag", "op": "is", "value": "ambient"}]
        }))
        .unwrap(),
    );
    let not_q = encode_query(
        &serde_json::to_string(&json!({
            "match": "all",
            "rules": [{"field": "sound_tag", "op": "is_not", "value": "ambient"}]
        }))
        .unwrap(),
    );
    let (status, off_list_is) = send(
        "GET",
        &format!("/api/v3/library/tracks?rule_group={is_q}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off_list_is}");
    assert_eq!(off_list_is["total"], 0, "library tracks is while off");
    let (status, off_list_not) = send(
        "GET",
        &format!("/api/v3/library/tracks?rule_group={not_q}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off_list_not}");
    assert_eq!(off_list_not["total"], 0, "library tracks is_not while off");

    // Flip sound analysis ON without bumping `catalog_revision`: both CatalogMemo AND SmartSummaryCache
    // must immediately reflect the live sound tags (no stale 0 cached!).
    rig.config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: true,
            sound_analysis_paused: false,
        })
        .expect("save on");

    // Saved smart playlist summaries:
    // - `is ambient`: ONLY `st1` (excludes stale `st2`!)
    // - `is_not ambient`: `st2` and `st3` (complement fast-path ALSO excludes stale `st2` from ambient!)
    let (status, on_is) = send("GET", &format!("{BASE}/{is_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{on_is}");
    assert_eq!(
        on_is["track_count"], 1,
        "Seeded summary must exclude stale stat_revision row st2: {on_is}"
    );
    let (status, on_is_tracks) = send("GET", &format!("{BASE}/{is_id}/tracks"), None).await;
    assert_eq!(status, StatusCode::OK, "{on_is_tracks}");
    let is_ids: Vec<&str> = on_is_tracks["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(is_ids, vec!["st1"], "Seeded tracks: {on_is_tracks}");

    let (status, on_not) = send("GET", &format!("{BASE}/{not_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{on_not}");
    assert_eq!(
        on_not["track_count"], 2,
        "Complement fast-path summary must count st2 + st3 (excluding stale st2 from ambient): {on_not}"
    );
    let (status, on_not_tracks) = send("GET", &format!("{BASE}/{not_id}/tracks"), None).await;
    assert_eq!(status, StatusCode::OK, "{on_not_tracks}");
    let not_ids: Vec<&str> = on_not_tracks["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        not_ids,
        vec!["st2", "st3"],
        "Catalog residual tracks: {on_not_tracks}"
    );

    // Direct library tracks query also bypasses CatalogMemo and returns 1 / 2 immediately.
    let (status, on_list_is) = send(
        "GET",
        &format!("/api/v3/library/tracks?rule_group={is_q}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{on_list_is}");
    assert_eq!(
        on_list_is["total"], 1,
        "CatalogMemo bypassed for sound_tag is"
    );
    let (status, on_list_not) = send(
        "GET",
        &format!("/api/v3/library/tracks?rule_group={not_q}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{on_list_not}");
    assert_eq!(
        on_list_not["total"], 2,
        "CatalogMemo bypassed for sound_tag is_not"
    );

    // Flip sound analysis back OFF without touching catalog_revision -> returns 0 again.
    rig.config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: false,
            sound_analysis_paused: false,
        })
        .expect("save off again");
    let (status, off_again) = send("GET", &format!("{BASE}/{not_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{off_again}");
    assert_eq!(
        off_again["track_count"], 0,
        "summary invalidates when flipped off"
    );

    // EXPLAIN QUERY PLAN check: smart_track_sound_tag_count uses covering index
    // `idx_library_track_sound_tags_lookup` + PK lookup with zero full-table scans,
    // both before and after ANALYZE populates `sqlite_stat1`.
    let count_sql = droppedneedle_catalog::test_support::perf::rules::smart_track_sound_tag_count(
        droppedneedle_catalog::test_support::perf::view_sql::ViewRule::Everything,
    );
    for with_stats in [false, true] {
        if with_stats {
            db.write(
                Lane::Foreground,
                "analyze for sound tag plan check",
                |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
                    tx.execute_batch("ANALYZE;")?;
                    Ok(())
                },
            )
            .await
            .expect("analyze runs");
        }
        let sql_text = count_sql.clone();
        let plan = db
            .read("explain smart_track_sound_tag_count", move |conn| {
                let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql_text}"))?;
                let lines = stmt
                    .query_map(rusqlite::params![1i64, "ambient"], |row| {
                        row.get::<_, String>(3)
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, droppedneedle_kernel::db::DbError>(lines)
            })
            .await
            .expect("explain runs");
        assert!(
            plan.iter()
                .any(|line| line.contains("COVERING INDEX idx_library_track_sound_tags_lookup")),
            "with_stats={with_stats}: expected COVERING INDEX idx_library_track_sound_tags_lookup in {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| line.starts_with("SCAN ")),
            "with_stats={with_stats}: unexpected full-table SCAN in {plan:?}"
        );
    }
}

#[tokio::test]
async fn sound_tag_memo_skips_stale_snapshot_after_sound_revision_advances() {
    use droppedneedle_catalog::local::{
        rules::TrackRuleGroup,
        stores::{After, TrackFilter, TrackRulesFilter, TrackSort},
        view::LibraryView,
    };
    use droppedneedle_catalog::test_support::perf::{
        CatalogMemoPerfExt as _, LocalCatalogPerfExt as _, Seen,
        rules::{SmartSort, list_smart_tracks_on_conn, smart_track_letters_on_conn},
    };
    use droppedneedle_kernel::db::{Lane, notify_on_commit, topics};

    let rig = AuthRig::new("smart-sound-memo-race").await;
    let user = rig.seed_user("race-ada", Role::User).await;
    let db = &rig.platform.db;
    let catalog = LocalCatalog::new(db.clone());

    // Seed 3 live tracks on a live album + 1 indexed track on a retired album.
    // Initially t1, t2 (live) and t_ret (retired album) carry `ambient`.
    db.write(
        Lane::Foreground,
        "seed sound memo race fixtures",
        |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
            let vector = vec![0u8; 200 * 4];
            let tags = vec![0u8; 50];
            tx.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
                  VALUES ('ra1', 'Race Artist', 'race artist', 'person', 1, 1); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                  album_artist_name, album_artist_name_folded, album_artist_id, year, \
                  grouping_source, created_at, updated_at) VALUES \
                  ('ral1', 'r1', 'ral1', 'Live Album', 'live album', 'Race Artist', \
                   'race artist', 'ra1', 2022, 'automatic', 1000, 1000), \
                  ('ral_ret', 'r1', 'ral_ret', 'Retired Album', 'retired album', 'Race Artist', \
                   'race artist', 'ra1', 2022, 'automatic', 1000, 1000); \
                 UPDATE local_albums SET retired_into_album_id = 'ral1' WHERE id = 'ral_ret'; \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                  path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                  artist_name, artist_name_folded, album_title, album_title_folded, \
                  album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
                  duration_seconds, file_format, availability, ingest_source, imported_at, \
                  membership_source) VALUES \
                  ('rt1', 'ral1', 'r1', '/m/rt1.flac', 'rt1.flac', 'hrt1', 1000, 1, 'rev-1', \
                   'Alpha', 'alpha', 'Race Artist', 'race artist', 'Live Album', 'live album', \
                   'Race Artist', 'race artist', 1, 1, 2022, 200.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
                  ('rt2', 'ral1', 'r1', '/m/rt2.flac', 'rt2.flac', 'hrt2', 1000, 1, 'rev-2', \
                   'Beta', 'beta', 'Race Artist', 'race artist', 'Live Album', 'live album', \
                   'Race Artist', 'race artist', 1, 2, 2022, 200.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
                  ('rt3', 'ral1', 'r1', '/m/rt3.flac', 'rt3.flac', 'hrt3', 1000, 1, 'rev-3', \
                   'Gamma', 'gamma', 'Race Artist', 'race artist', 'Live Album', 'live album', \
                   'Race Artist', 'race artist', 1, 3, 2022, 200.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
                  ('rt_ret', 'ral_ret', 'r1', '/m/rt_ret.flac', 'rt_ret.flac', 'hrt_ret', 1000, 1, 'rev-ret', \
                   'Ghost', 'ghost', 'Race Artist', 'race artist', 'Retired Album', 'retired album', \
                   'Race Artist', 'race artist', 1, 1, 2022, 200.0, 'flac', 'indexed', 'scan', 1000, 'automatic');",
            )?;
            for (tid, rev) in [
                ("rt1", "rev-1"),
                ("rt2", "rev-2"),
                ("rt3", "rev-3"),
                ("rt_ret", "rev-ret"),
            ] {
                tx.execute(
                    "INSERT INTO library_sound_analyses (local_track_id, analysis_version, \
                     stat_revision, model, outcome, vector, tags, analysed_seconds, analysed_at, \
                     tags_indexed_version) VALUES (?1, 1, ?2, 'MSD_musicnn', 'analysed', ?3, ?4, 1.0, 1000, 1)",
                    rusqlite::params![tid, rev, &vector, &tags],
                )?;
            }
            tx.execute_batch(
                "INSERT INTO library_track_sound_tags (local_track_id, analysis_version, tag_slug, score, stat_revision) VALUES \
                  ('rt1', 1, 'ambient', 220, 'rev-1'), \
                  ('rt2', 1, 'ambient', 220, 'rev-2'), \
                  ('rt_ret', 1, 'ambient', 220, 'rev-ret');",
            )?;
            notify_on_commit(topics::SOUND);
            Ok(())
        },
    )
    .await
    .expect("seed fixtures");

    let group: TrackRuleGroup = serde_json::from_value(json!({
        "match": "all",
        "rules": [{"field": "sound_tag", "op": "is", "value": "ambient"}]
    }))
    .expect("valid sound_tag group");
    let filter = TrackFilter {
        rules: Some(TrackRulesFilter {
            user_id: user.id.clone(),
            group,
            now_ms: 1_000,
            sound_enabled: true,
        }),
        ..TrackFilter::default()
    };
    let (short, filter_values) = catalog
        .track_filter(&filter)
        .await
        .expect("track_filter")
        .expect("non-empty search");

    let memo = catalog.catalog_memo();
    let sound_rev_before = memo.sound_revision();
    assert!(
        sound_rev_before.is_some(),
        "catalog memo tracks topics::SOUND"
    );

    // Pin a WAL read snapshot at T0 (2 live ambient tracks; rt_ret on retired album is excluded).
    let (snap_tx, snap_rx) = tokio::sync::oneshot::channel::<()>();
    let (write_tx, write_rx) = std::sync::mpsc::channel::<()>();

    let db_reader = db.clone();
    let memo_reader = memo.clone();
    let filter_reader = filter.clone();
    let user_reader = user.id.clone();
    let reader = tokio::spawn(async move {
        db_reader
            .read("pin wal snapshot for sound memo race", move |conn| {
                // First SQL statement opens and pins the BEGIN DEFERRED WAL snapshot at T0.
                let _: i64 =
                    conn.query_row("SELECT COUNT(*) FROM local_tracks", [], |row| row.get(0))?;
                let seen = Seen::everything();
                let _ = snap_tx.send(());
                write_rx
                    .recv()
                    .expect("writer signals commit while T0 snapshot is open");
                let page = list_smart_tracks_on_conn(
                    conn,
                    &seen,
                    &memo_reader,
                    sound_rev_before,
                    &user_reader,
                    &filter_reader,
                    short,
                    filter_values.clone(),
                    SmartSort::Title,
                    false,
                    1,
                    &After::default(),
                )?;
                let letters = smart_track_letters_on_conn(
                    conn,
                    &seen,
                    &memo_reader,
                    sound_rev_before,
                    &user_reader,
                    &filter_reader,
                    short,
                    filter_values,
                    TrackSort::Title,
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>((page.total, letters))
            })
            .await
            .expect("pinned T0 read succeeds")
    });

    snap_rx.await.expect("T0 WAL snapshot pinned");

    // While the T0 snapshot is open, commit a 3rd live ambient tag and advance topics::SOUND.
    db.write(
        Lane::Foreground,
        "advance sound tag while T0 snapshot open",
        |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
            tx.execute(
                "INSERT INTO library_track_sound_tags (local_track_id, analysis_version, tag_slug, score, stat_revision) \
                 VALUES ('rt3', 1, 'ambient', 220, 'rev-3')",
                [],
            )?;
            notify_on_commit(topics::SOUND);
            Ok(())
        },
    )
    .await
    .expect("commit T1 sound tag");

    assert_ne!(
        memo.sound_revision(),
        sound_rev_before,
        "topics::SOUND must advance after T1 commit"
    );
    write_tx.send(()).expect("release T0 reader");

    let (t0_total, t0_letters) = reader.await.expect("reader task completes");
    assert_eq!(
        t0_total, 2,
        "T0 snapshot sees 2 live ambient tracks (excluding rt_ret on retired album)"
    );
    assert_eq!(
        t0_letters.iter().sum::<u64>(),
        2,
        "T0 snapshot letters sum to 2"
    );
    assert_eq!(
        memo.counted_len(),
        0,
        "stale T0 snapshot must NOT populate CatalogMemo after topics::SOUND advanced"
    );

    // Subsequent normal reads at T1 must see all 3 live ambient tracks (not poisoned 2!)
    // and populate CatalogMemo cleanly under the T1 sound revision.
    let t1_page = catalog
        .list_tracks(
            &LibraryView::everything(),
            &filter,
            TrackSort::Title,
            false,
            1,
            &After::default(),
        )
        .await
        .expect("T1 list_tracks");
    assert_eq!(
        t1_page.total, 3,
        "T1 list_tracks must see all 3 live ambient tracks (no cache poisoning)"
    );
    let t1_letters = catalog
        .track_letters(&LibraryView::everything(), &filter, TrackSort::Title)
        .await
        .expect("T1 track_letters");
    assert_eq!(
        t1_letters.iter().sum::<u64>(),
        3,
        "T1 track_letters must see all 3 live ambient tracks"
    );
    assert_eq!(
        memo.counted_len(),
        2,
        "T1 reads cache both track total and track letters in CatalogMemo"
    );
}

/// Mastering Smart Playlist rules (`dynamic_range`, `loudness_range`, `true_peak`,
/// `plr`, `audio_health`), `DynamicRange` sort (NULLs last), `SoundTag` summary
/// fast-path, and audio specs on `SuggestionTrack` + `SearchTrackDetail`.
#[tokio::test]
async fn mastering_rules_dynamic_range_sort_sound_tag_summary_and_audio_specs() {
    let app = TestApp::start("mastering-smart-playlists").await;
    app.state()
        .settings
        .service()
        .save(
            droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings {
                sound_analysis_enabled: true,
                ..Default::default()
            },
        )
        .await
        .expect("enable sound analysis");
    let ada = app.login_user("mastering-ada").await;
    let auth = [("authorization", ada.authorization.as_str())];

    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
         VALUES ('m-art', 'Mastering Artist', 'mastering artist', 'group', 1, 1);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id,
             album_artist_name, album_artist_name_folded, grouping_source, created_at, updated_at)
         VALUES ('m-alb', 'r1', 'm-alb', 'Mastering Album', 'mastering album', 'm-art',
             'Mastering Artist', 'mastering artist', 'automatic', 1, 1);
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role)
         VALUES ('m-alb', 0, 'm-art', 'main');
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             artist_name, artist_name_folded, album_title, album_title_folded,
             availability, file_format, bit_depth, bit_rate, sample_rate, channels,
             ingest_source, imported_at, membership_source)
         VALUES
             ('mt-hi', 'm-alb', 'r1', '/m/hi.flac', 'hi.flac', 'mh1', 1000, 1, 'r1',
              'Dynamic Jewel', 'dynamic jewel', 'Mastering Artist', 'mastering artist',
              'Mastering Album', 'mastering album', 'indexed', 'flac', 24, 2400, 96000, 2, 'scan', 1000, 'automatic'),
             ('mt-lo', 'm-alb', 'r1', '/m/lo.flac', 'lo.flac', 'mh2', 1000, 1, 'r2',
              'Loud Master', 'loud master', 'Mastering Artist', 'mastering artist',
              'Mastering Album', 'mastering album', 'indexed', 'flac', 16, 900, 44100, 2, 'scan', 1000, 'automatic'),
             ('mt-aiff', 'm-alb', 'r1', '/m/aiff.aiff', 'aiff.aiff', 'mh3', 1000, 1, 'r3',
              'Unmeasured AIFF', 'unmeasured aiff', 'Mastering Artist', 'mastering artist',
              'Mastering Album', 'mastering album', 'indexed', 'aiff', 16, 1411, 44100, 2, 'scan', 1000, 'automatic'),
             ('mt-tie', 'm-alb', 'r1', '/m/tie.flac', 'tie.flac', 'mh4', 1000, 1, 'r4',
              'Dynamic Tie', 'dynamic tie', 'Mastering Artist', 'mastering artist',
              'Mastering Album', 'mastering album', 'indexed', 'flac', 16, 900, 44100, 2, 'scan', 1000, 'automatic'),
             ('mt-quiet', 'm-alb', 'r1', '/m/quiet.flac', 'quiet.flac', 'mh5', 1000, 1, 'r5',
              'Whisper Quiet', 'whisper quiet', 'Mastering Artist', 'mastering artist',
              'Mastering Album', 'mastering album', 'indexed', 'flac', 16, 900, 44100, 2, 'scan', 1000, 'automatic');
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role)
         VALUES ('mt-hi', 0, 'm-art', 'main'), ('mt-lo', 0, 'm-art', 'main'), ('mt-aiff', 0, 'm-art', 'main'),
                ('mt-tie', 0, 'm-art', 'main'), ('mt-quiet', 0, 'm-art', 'main');
         INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome,
             peak, blocks, measure_version, measured_at, dr_score, lra_lu, true_peak_dbtp,
             plr_db, flac_md5_status, transcode_verdict, bit_depth_padded)
         VALUES
             ('mt-hi', 'r1', 'measured', 0.85, X'01', 3, 2000, 14.2, 9.5, -1.2, 15.8, 'pass', 'clean', 0),
             ('mt-lo', 'r2', 'measured', 0.99, X'01', 3, 2000, 4.5, 3.1, 0.3, -3.0, 'pass', 'suspect', 1),
             ('mt-tie', 'r4', 'measured', 0.85, X'01', 3, 2000, 14.2, 7.0, -2.0, 72.0, 'pass', 'clean', 0),
             ('mt-quiet', 'r5', 'measured', 0.001, X'01', 3, 2000, 9.0, 4.0, -75.0, 10.0, 'pass', 'clean', 0);
         INSERT INTO library_track_sound_tags (local_track_id, analysis_version, tag_slug, score, stat_revision)
         VALUES ('mt-hi', 1, 'acoustic', 240, 'r1');"
            .to_owned(),
    )
    .await;

    // 1. DynamicRange + PLR + TruePeak + LoudnessRange + AudioHealth rules.
    for (name, rule, expected_ids) in [
        (
            "High DR",
            json!({"field": "dynamic_range", "op": "at_least", "value": 12}),
            vec!["mt-hi", "mt-tie"],
        ),
        (
            "Wide LRA",
            json!({"field": "loudness_range", "op": "at_least", "value": 8}),
            vec!["mt-hi"],
        ),
        (
            "Clipping True Peak",
            json!({"field": "true_peak", "op": "at_least", "value": 0}),
            vec!["mt-lo"],
        ),
        (
            "Quiet True Peak Below UI Floor",
            json!({"field": "true_peak", "op": "at_most", "value": -10}),
            vec!["mt-quiet"],
        ),
        (
            "High PLR Above UI Ceiling",
            json!({"field": "plr", "op": "at_least", "value": 50}),
            vec!["mt-tie"],
        ),
        (
            "Low PLR Below Zero",
            json!({"field": "plr", "op": "at_most", "value": 5}),
            vec!["mt-lo"],
        ),
        (
            "Verified Lossless",
            json!({"field": "audio_health", "value": "verified_lossless"}),
            vec!["mt-hi", "mt-tie", "mt-quiet"],
        ),
        (
            "Suspect Transcode",
            json!({"field": "audio_health", "value": "suspect_transcode"}),
            vec!["mt-lo"],
        ),
        (
            "Padded Bit Depth",
            json!({"field": "audio_health", "value": "padded_bit_depth"}),
            vec!["mt-lo"],
        ),
        (
            "Lossless includes AIFF",
            json!({"field": "lossless", "value": true}),
            vec!["mt-hi", "mt-tie", "mt-quiet", "mt-lo", "mt-aiff"],
        ),
        (
            "SoundTag summary fast-path",
            json!({"field": "sound_tag", "op": "is", "value": "acoustic"}),
            vec!["mt-hi"],
        ),
    ] {
        let (st, created) = app
            .call(
                "POST",
                BASE,
                &auth,
                Some(json!({
                    "name": name,
                    "rule_group": { "match": "all", "rules": [rule] },
                    "sort": "dynamic_range",
                    "order": "desc",
                    "limit": null,
                })),
            )
            .await;
        assert_eq!(st, StatusCode::CREATED, "{name}: {created}");
        let id = created["id"].as_str().unwrap();
        let (st, tracks) = app
            .call("GET", &format!("{BASE}/{id}/tracks"), &auth, None)
            .await;
        assert_eq!(st, StatusCode::OK, "{name}: {tracks}");
        let got: Vec<&str> = tracks["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap())
            .collect();
        assert_eq!(got, expected_ids, "rule {name} ordering/match");
        // Check summary count (exercises SoundTag fast-path too).
        let (st, listed) = app.call("GET", BASE, &auth, None).await;
        assert_eq!(st, StatusCode::OK, "{listed}");
        let summary = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .expect("summary present");
        assert_eq!(
            summary["track_count"].as_u64(),
            Some(expected_ids.len() as u64),
            "summary count for {name}"
        );
    }

    // 1b. Multi-page limit=1 cursor walk across DR ties (`14.2`, `14.2`) and
    // NULL (`mt-aiff`) in BOTH `desc` and `asc` for `SmartPlaylistSort::DynamicRange`.
    for (order, expected) in [
        (
            "desc",
            vec!["mt-hi", "mt-tie", "mt-quiet", "mt-lo", "mt-aiff"],
        ),
        (
            "asc",
            vec!["mt-lo", "mt-quiet", "mt-hi", "mt-tie", "mt-aiff"],
        ),
    ] {
        let (st, created) = app
            .call(
                "POST",
                BASE,
                &auth,
                Some(json!({
                    "name": format!("DR Cursor Walk {order}"),
                    "rule_group": { "match": "all", "rules": [{"field": "lossless", "value": true}] },
                    "sort": "dynamic_range",
                    "order": order,
                    "limit": null,
                })),
            )
            .await;
        assert_eq!(st, StatusCode::CREATED, "{order}: {created}");
        let id = created["id"].as_str().unwrap();
        let mut collected = Vec::new();
        let mut cursor: Option<String> = None;
        for step in 0..10 {
            let uri = match &cursor {
                Some(c) => format!("{BASE}/{id}/tracks?limit=1&cursor={c}"),
                None => format!("{BASE}/{id}/tracks?limit=1"),
            };
            let (st, page) = app.call("GET", &uri, &auth, None).await;
            assert_eq!(st, StatusCode::OK, "order={order} step={step}: {page}");
            let items = page["items"].as_array().unwrap();
            assert_eq!(items.len(), 1, "order={order} step={step} page={page}");
            collected.push(items[0]["id"].as_str().unwrap().to_owned());
            cursor = page["next_cursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        let expected_owned: Vec<String> = expected.into_iter().map(str::to_owned).collect();
        assert_eq!(
            collected, expected_owned,
            "DR limit=1 cursor walk ({order}) must walk ties cleanly with NULLs last"
        );
    }

    // 2. Audio specs on SearchTrackDetail and SuggestionTrack.
    let (st, search) = app
        .call("GET", "/api/v3/search?q=Dynamic%20Jewel", &auth, None)
        .await;
    assert_eq!(st, StatusCode::OK, "{search}");
    let hit = search["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "mt-hi")
        .expect("search hit mt-hi");
    assert_eq!(hit["track"]["bit_depth"], 24);
    assert_eq!(hit["track"]["bit_rate"], 2400);
    assert_eq!(hit["track"]["sample_rate"], 96000);
    assert_eq!(hit["track"]["channels"], 2);

    let (st, sug) = app
        .call("GET", "/api/v3/library/suggestions?limit=10", &auth, None)
        .await;
    assert_eq!(st, StatusCode::OK, "{sug}");
    if let Some(item) = sug["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "mt-hi")
    {
        assert_eq!(item["bit_depth"], 24);
        assert_eq!(item["bit_rate"], 2400);
        assert_eq!(item["sample_rate"], 96000);
        assert_eq!(item["channels"], 2);
    }

    app.stop().await;
}

/// "Artist: in my taste" follows whoever views the list: the artists
/// Discover counts as theirs and their close artists the library holds,
/// less one they marked "Not this artist". `is_not` takes the rest, and a
/// viewer with no taste yet has none in it.
#[tokio::test]
async fn artist_taste_rule_follows_each_viewers_taste() {
    use droppedneedle_kernel::db::Lane;

    let rig = AuthRig::new("smart-artist-taste").await;
    let ada = rig.seed_user("taste-ada", Role::User).await;
    let bob = rig.seed_user("taste-bob", Role::User).await;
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
        sound_analysis: rig.config.live(),
        sound: droppedneedle_library::sound::SoundSearch::new(db.clone(), rig.config.live()),
    };

    // Four artists, one song each. Ada's seed is `mine`; `near` and
    // `shunned` are its neighbours, and she marked `shunned` "Not this
    // artist"; `other` is unrelated.
    let (ada_id, bob_id) = (ada.id.clone(), bob.id.clone());
    db.write(
        Lane::Foreground,
        "seed artist taste smart rule test",
        move |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
            let artists = [
                ("mine", "aaaaaaaa-0000-4000-8000-000000000001"),
                ("near", "aaaaaaaa-0000-4000-8000-000000000002"),
                ("shunned", "aaaaaaaa-0000-4000-8000-000000000003"),
                ("other", "aaaaaaaa-0000-4000-8000-000000000004"),
            ];
            for (artist, mbid) in artists {
                tx.execute(
                    "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                     updated_at, converged_mbid) VALUES (?1, ?1, ?1, 'person', 1, 1, ?2)",
                    rusqlite::params![artist, mbid],
                )?;
            }
            tx.execute_batch(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                  album_artist_name, album_artist_name_folded, album_artist_id, year, \
                  grouping_source, created_at, updated_at) \
                  VALUES ('tal1', 'r1', 'tal1', 'Harbour Lights', 'harbour lights', \
                  'other', 'other', 'other', 2022, 'automatic', 1000, 1000);",
            )?;
            for (n, (artist, _)) in artists.into_iter().enumerate() {
                tx.execute(
                    "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                     relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                     title, title_folded, artist_name, artist_name_folded, album_title, \
                     album_title_folded, disc_number, track_number, year, duration_seconds, \
                     file_format, availability, ingest_source, imported_at, membership_source) \
                     VALUES (?1, 'tal1', 'r1', ?2, ?2, ?2, 1000, 1, 'rev', ?1, ?1, ?3, ?3, \
                     'Harbour Lights', 'harbour lights', 1, ?4, 2022, 200.0, 'flac', 'indexed', \
                     'scan', 1000, 'automatic')",
                    rusqlite::params![
                        format!("t-{artist}"),
                        format!("/m/{artist}.flac"),
                        artist,
                        n + 1
                    ],
                )?;
                tx.execute(
                    "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, \
                     role) VALUES (?1, 0, ?2, 'primary')",
                    rusqlite::params![format!("t-{artist}"), artist],
                )?;
            }
            tx.execute(
                "INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
                 plays, imported_listens, months_active, weight, is_seed, group_no) \
                 VALUES (?1, 'aaaaaaaa-0000-4000-8000-000000000001', \
                 'aaaaaaaa-0000-4000-8000-000000000001', 'mine', 12, 0, 3, 1.0, 1, 0)",
                [&ada_id],
            )?;
            tx.execute_batch(
                "INSERT INTO catalog_artist_neighbours (artist_mbid, source, rank, neighbour_mbid, \
                  neighbour_name, score) VALUES \
                  ('aaaaaaaa-0000-4000-8000-000000000001', 'listenbrainz_labs', 0, \
                   'aaaaaaaa-0000-4000-8000-000000000002', 'near', 0.9), \
                  ('aaaaaaaa-0000-4000-8000-000000000001', 'listenbrainz_labs', 1, \
                   'aaaaaaaa-0000-4000-8000-000000000003', 'shunned', 0.8);",
            )?;
            tx.execute(
                "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
                 created_at) VALUES (?1, 'artist', 'aaaaaaaa-0000-4000-8000-000000000003', \
                 'not_artist', 1)",
                [&ada_id],
            )?;
            let _ = bob_id;
            Ok(())
        },
    )
    .await
    .expect("seed artist taste fixtures");

    let encode = |raw: &str| -> String {
        raw.bytes()
            .map(|byte| {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                    (byte as char).to_string()
                } else {
                    format!("%{byte:02X}")
                }
            })
            .collect()
    };
    let listed = |user_id: String, rules: Value| {
        let deps = deps.clone();
        let query = encode(&json!({"match": "all", "rules": rules}).to_string());
        async move {
            let router = request_scope(with_test_principal(
                droppedneedle_catalog::local::routes()
                    .with_state(deps)
                    .into_router(),
                test_principal(&user_id, Role::User, "s-taste", SessionKind::Standard),
            ));
            let request = Request::builder()
                .uri(format!(
                    "/api/v3/library/tracks?rule_group={query}&sort=title"
                ))
                .body(Body::empty())
                .unwrap();
            let res = router.oneshot(request).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let mut ids: Vec<String> = body["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap().to_owned())
                .collect();
            ids.sort();
            ids
        }
    };

    let taste = |op: &str| json!([{"field": "artist_taste", "op": op}]);
    assert_eq!(
        listed(ada.id.clone(), taste("is")).await,
        ["t-mine", "t-near"],
        "her artists and their close artists, not one she turned down"
    );
    assert_eq!(
        listed(ada.id.clone(), taste("is_not")).await,
        ["t-other", "t-shunned"]
    );
    assert!(
        listed(bob.id.clone(), taste("is")).await.is_empty(),
        "no taste yet, nobody in it"
    );
    assert_eq!(
        listed(bob.id.clone(), taste("is_not")).await,
        ["t-mine", "t-near", "t-other", "t-shunned"]
    );
    // Beside a rule with no seed of its own, the taste is a residual test
    // on each song of the library.
    let lossless_too = |op: &str| json!([{"field": "artist_taste", "op": op}, {"field": "lossless", "value": true}]);
    assert_eq!(
        listed(ada.id.clone(), lossless_too("is_not")).await,
        ["t-other", "t-shunned"]
    );
    assert_eq!(
        listed(bob.id.clone(), lossless_too("is")).await,
        Vec::<String>::new()
    );
}
