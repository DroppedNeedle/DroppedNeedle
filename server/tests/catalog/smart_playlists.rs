//! Saved rules use live account ratings and page independently of the library size.
use axum::http::StatusCode;
use serde_json::json;
use std::collections::HashSet;

use crate::common::TestApp;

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
    let key = "ad8c9ec9-6089-4bc5-8818-fe701d38e01e";
    let body = json!({"name":"Five stars","min_rating":5,"idempotency_key":key});

    let (left, right) = tokio::join!(
        app.call("POST", BASE, &ada_auth, Some(body.clone())),
        app.call("POST", BASE, &ada_auth, Some(body.clone()))
    );
    let statuses = [left.0, right.0];
    assert!(statuses.contains(&StatusCode::CREATED) && statuses.contains(&StatusCode::OK));
    assert_eq!(left.1["id"], right.1["id"]);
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
    let (status, _) = app.call("POST", BASE, &ada_auth, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

async fn phase_rated_tracks_paging_and_rating_changes(app: &TestApp) {
    let ada = app.login_user("page-ada").await;
    let bob = app.login_user("page-bob").await;
    phase_create_keys_are_account_scoped(app, &ada.authorization, &bob.authorization).await;
    // Deleted playlists still protect their keys. Exhausting one listener's
    // receipt budget cannot block another listener or unkeyed creates.
    app.seed_with(
        "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < 9999)
         INSERT INTO catalog_smart_playlist_creates (user_id, idempotency_key) SELECT ?1, printf('key-%d',n) FROM seq",
        [&bob.user_id],
    ).await;
    let body = json!({"name":"Too many","min_rating":4,"idempotency_key":"5bdf61c2-bbf0-4b34-a8c7-e56a363eb1f0"});
    let (status, _) = app
        .call(
            "POST",
            BASE,
            &[("authorization", bob.authorization.as_str())],
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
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
    let (status, changed) = app
        .call(
            "PUT",
            &format!("{definition}?if_revision=1"),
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
                &format!("{definition}?if_revision=1"),
                &auth,
                body.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = app
            .call(
                method,
                &format!("{definition}?if_revision=2"),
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
    // A portable rule uses the same library evaluator, account and sort as a
    // Tracks filter. The saved result limit is independent of the page size.
    let (status, capabilities) = app
        .call("GET", &format!("{BASE}/capabilities"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(capabilities["version"], 1);
    app.seed_with(
        "INSERT INTO library_play_history
         (id, user_id, local_track_id, track_name, artist_name, played_at)
         VALUES ('first-track-play', ?1, 't00001', 'Song', 'Artist', 1000)",
        [&ada.user_id],
    )
    .await;
    let definition = json!({"version":1,"rules":{"match":"all","rules":[
        {"field":"rating","op":"is","value":5},
        {"field":"plays","op":"is","value":0},
        {"field":"lastPlayed","op":"olderThan","value":90}
    ]},"sort":"title","order":"asc","limit":2});
    // A group can fit the field limits but exceed the wire limit in UTF-8.
    let mut oversized = definition.clone();
    oversized["rules"]["rules"] = json!(vec![
        json!({"field":"genre","op":"is","value":"音".repeat(160)});
        8
    ]);
    let (status, _) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({"name":"Oversized", "definition": oversized})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, unchanged) = app
        .call(
            "GET",
            &format!("{BASE}?include_rule_groups=true"),
            &auth,
            None,
        )
        .await;
    assert_eq!(
        unchanged.as_array().unwrap().len(),
        1,
        "invalid create committed"
    );

    // A portable playlist cannot depend on an administrator's server totals.
    let mut restricted = definition.clone();
    restricted["sort"] = json!("server_plays");
    let (status, _) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({"name":"Restricted", "definition":restricted})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, saved) = app
        .call(
            "POST",
            BASE,
            &auth,
            Some(json!({
                "name":"Portable", "definition": definition
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{saved}");
    assert_eq!(saved["definition"], definition);
    assert!(saved.get("min_rating").is_none());
    assert_eq!(saved["track_count"], 2);
    let item = format!("{BASE}/{}", saved["id"].as_str().unwrap());
    let (status, legacy) = app.call("GET", BASE, &auth, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(legacy.as_array().unwrap().len(), 1);
    assert_eq!(legacy[0]["id"], def["id"]);
    assert_eq!(legacy[0]["min_rating"], 4);
    assert_eq!(legacy[0]["track_count"], 10000);
    let (status, _) = app.call("GET", &item, &auth, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let rule_list = format!("{BASE}?include_rule_groups=true");
    let (status, listed) = app.call("GET", &rule_list, &auth, None).await;
    assert_eq!(status, StatusCode::OK);
    let summary = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == saved["id"])
        .unwrap();
    assert_eq!(summary["definition"], definition);
    assert!(summary.get("track_count").is_none());
    let (status, detail) = app
        .call(
            "GET",
            &format!("{item}?include_rule_groups=true"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["track_count"], 2);
    let (status, first) = app
        .call("GET", &format!("{item}/tracks?limit=1"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 2);
    assert_eq!(first["items"][0]["id"], "t00002");
    let cursor = first["next_cursor"].as_str().unwrap();
    let (status, second) = app
        .call(
            "GET",
            &format!("{item}/tracks?limit=500&cursor={cursor}"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
    assert!(second["next_cursor"].is_null());
    let (status, _) = app
        .call(
            "PUT",
            &item,
            &auth,
            Some(json!({"name":"Old client","min_rating":5})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let bob_auth = [("authorization", bob.authorization.as_str())];
    let (status, _) = app
        .call("GET", &format!("{item}/tracks"), &bob_auth, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    app.seed_with(
        "UPDATE catalog_smart_playlists SET definition = '{}' WHERE id = ?1",
        [saved["id"].as_str().unwrap()],
    )
    .await;
    let (status, listed) = app.call("GET", &rule_list, &auth, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        listed, legacy,
        "an unreadable rule does not hide other playlists"
    );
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

    // The 100th saved rule succeeds.
    let (status, hundredth) = app
        .call(
            "POST",
            BASE,
            &ada_auth,
            Some(json!({"name": "Rule 100", "min_rating": 5})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{hundredth}");
    let hundredth_id = hundredth["id"].as_str().unwrap();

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
