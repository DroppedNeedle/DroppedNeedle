//! Customizable page layouts, validation bounds, optimistic concurrency,
//! lenient reads with future-release built-in merging, role-preserving
//! projection, personalization policies, multi-admin shared editing,
//! reset-all gating, and SSE notifications.

use std::time::Duration;

use axum::http::StatusCode;
use droppedneedle::layouts::models::BuiltinHomeWidget;
use droppedneedle_kernel::events::Subscription;
use serde_json::{Value, json};

use crate::common::TestApp;

const ME_HOME: &str = "/api/v3/me/layouts/home";
const ADMIN_HOME: &str = "/api/v3/admin/layouts/home";
const RESET_ALL_HOME: &str = "/api/v3/admin/layouts/home/reset-all";
const POLICY: &str = "/api/v3/settings/personalization";
const INHERITED_HOME: &str = "/api/v3/me/layouts/home/inherited";

async fn call(
    app: &TestApp,
    auth: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    app.state().auth.limits.reset();
    app.call(method, uri, &[("authorization", auth)], body)
        .await
}

fn builtin_item(widget: &str, width: &str, rows: Option<u8>) -> Value {
    let mut obj = json!({
        "kind": "builtin",
        "id": format!("bi_{widget}"),
        "widget": widget,
        "width": width,
    });
    if let Some(r) = rows {
        obj["rows"] = json!(r);
    }
    obj
}

fn all_hidden_except(visible: &[&str]) -> Vec<String> {
    BuiltinHomeWidget::ALL
        .iter()
        .map(|w| w.as_str().to_owned())
        .filter(|name| !visible.contains(&name.as_str()))
        .collect()
}

async fn next_event(sub: &mut Subscription, want: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "timed out waiting for SSE event {want}");
        let frame = tokio::time::timeout(left, sub.next())
            .await
            .expect("SSE frame arrives in time")
            .expect("event hub stays open");
        if frame.seq() > sub.hello().seq && frame.name() == want {
            return serde_json::from_str(frame.data()).expect("SSE data is JSON");
        }
    }
}

/// All personal-layout journeys (CRUD/validation, lenient reads & rollback,
/// role/reference preservation, and desktop grid placement) share one boot
/// using distinct users under default `allow` policy.
#[tokio::test]
async fn personal_layouts_crud_lenient_roles_and_places() {
    let app = TestApp::start("layouts-personal").await;
    let admin = app.login_admin().await;

    phase_personal_crud_concurrency_and_validation(&app, &admin).await;
    phase_lenient_read_and_rollback(&app).await;
    phase_role_preserving_projection_and_refs(&app, &admin).await;
    phase_desktop_places(&app).await;

    app.stop().await;
}

/// All house-layout and policy journeys (inherited preview, policies + SSE +
/// reset-all, and service/source-gone availability) share one boot in order,
/// resetting policy and house layout cleanly between phases.
#[tokio::test]
async fn house_layouts_policies_sse_inherited_and_availability() {
    let app = TestApp::start("layouts-policies").await;
    let admin = app.login_admin().await;

    phase_inherited_layout(&app, &admin).await;
    phase_policies_shared_house_reset_all_and_sse(&app, &admin).await;

    // Reset policy back to `allow` before availability phase.
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        POLICY,
        Some(json!({ "mode": "allow" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    phase_service_and_source_gone_availability(&app, &admin).await;
    app.stop().await;
}

/// Personal CRUD lifecycle, optimistic concurrency (`409 STALE_REVISION`),
/// strict validation bounds, per-widget width/row rules, and role-preserving
/// `import_card` availability.
async fn phase_personal_crud_concurrency_and_validation(app: &TestApp, admin: &str) {
    let ada = app.login_user("crud-ada").await;
    let tia = app.login_user("crud-tia").await;
    let (status, body) = call(
        app,
        admin,
        "PUT",
        &format!("/api/v3/admin/users/{}/role", tia.user_id),
        Some(json!({ "role": "trusted" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Unknown page returns 400 INVALID_INPUT.
    let (status, body) = call(
        app,
        &ada.authorization,
        "GET",
        "/api/v3/me/layouts/nope",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("INVALID_INPUT"));

    // Fresh user sees built-in default in exact order, with import_card marked unavailable by role.
    let (status, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["page"], json!("home"));
    assert_eq!(body["mode"], json!("allow"));
    assert_eq!(body["source"], json!("default"));
    assert_eq!(body["edit_targets"], json!(["own"]));
    assert_eq!(body["has_personal_layout"], json!(false));
    assert_eq!(body["revision"], json!(0));
    assert_eq!(body["updated_at"], Value::Null);
    assert_eq!(body["document"]["version"], json!(1));
    assert_eq!(body["document"]["show_year_in_review"], json!(true));
    assert_eq!(body["document"]["hidden"], json!([]));

    let items = body["document"]["items"].as_array().expect("items array");
    assert_eq!(items.len(), BuiltinHomeWidget::ALL.len());
    assert_eq!(items[0]["widget"], json!("your_music_card"));
    assert_eq!(items[0]["width"], json!("three_quarter"));
    assert_eq!(items[0]["available"], json!(true));
    assert!(items[0].get("unavailable_reason").is_none());
    assert_eq!(items[1]["widget"], json!("import_card"));
    assert_eq!(items[1]["width"], json!("quarter"));
    assert_eq!(items[1]["available"], json!(false));
    assert_eq!(items[1]["unavailable_reason"], json!("role"));
    assert_eq!(items[11]["widget"], json!("genre_list"));
    assert_eq!(items[11]["width"], json!("full"));
    assert_eq!(items[11]["rows"], json!(2));

    // Trusted curator sees import_card available.
    let (status, tia_body) = call(app, &tia.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{tia_body}");
    assert_eq!(tia_body["document"]["items"][1]["available"], json!(true));

    // Stale expected_revision when creating first row -> 409 STALE_REVISION.
    let minimal_doc = json!({
        "version": 1,
        "show_year_in_review": false,
        "items": [builtin_item("your_music_card", "half", None)],
        "hidden": all_hidden_except(&["your_music_card"]),
    });
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 1, "document": minimal_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    assert_eq!(body["error"]["details"]["current_revision"], json!(0));

    // Unknown field rejected by deny_unknown_fields.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [],
                "hidden": [],
                "extra_unknown": true,
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Structural & capability validation matrix.
    let invalid_cases: Vec<(&str, Value)> = vec![
        (
            "bad version",
            json!({ "version": 2, "show_year_in_review": true, "items": [], "hidden": [] }),
        ),
        (
            "overlapping items and hidden",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [builtin_item("popular_albums", "full", None)],
                "hidden": ["popular_albums"],
            }),
        ),
        (
            "duplicate built-in",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [
                    builtin_item("popular_albums", "full", None),
                    {"kind": "builtin", "id": "bi_dup", "widget": "popular_albums", "width": "half"}
                ],
                "hidden": [],
            }),
        ),
        (
            "import_card at full width",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [builtin_item("import_card", "full", None)],
                "hidden": [],
            }),
        ),
        (
            "now_playing_card at quarter width",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [builtin_item("now_playing_card", "quarter", None)],
                "hidden": [],
            }),
        ),
        (
            "new_from_your_artists at quarter width",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [builtin_item("new_from_your_artists", "quarter", None)],
                "hidden": [],
            }),
        ),
        (
            "your_music_card with rows=2",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [builtin_item("your_music_card", "half", Some(2))],
                "hidden": [],
            }),
        ),
        (
            "popular_albums with rows=4",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [builtin_item("popular_albums", "full", Some(4))],
                "hidden": [],
            }),
        ),
        (
            "shortcuts with 1 target",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_sc", "width": "half",
                    "config": {"widget": "shortcuts", "targets": ["library"]}
                }],
                "hidden": [],
            }),
        ),
        (
            "shortcuts with rows=3",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_sc", "width": "half", "rows": 3,
                    "config": {"widget": "shortcuts", "targets": ["library", "discover"]}
                }],
                "hidden": [],
            }),
        ),
        (
            "stat_ticket at full width",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_st", "width": "full",
                    "config": {"widget": "stat_ticket", "metrics": ["albums"]}
                }],
                "hidden": [],
            }),
        ),
        (
            "genre_spotlight at three_quarter width",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_gs", "width": "three_quarter",
                    "config": {"widget": "genre_spotlight", "genre": "Jazz"}
                }],
                "hidden": [],
            }),
        ),
        (
            "library_shelf year_from > year_to",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_ls", "width": "half",
                    "config": {
                        "widget": "library_shelf",
                        "entity": "albums",
                        "sort": "recently_added",
                        "year_from": 2020,
                        "year_to": 2010
                    }
                }],
                "hidden": [],
            }),
        ),
        (
            "library_shelf year_from below 1800",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_ls", "width": "half",
                    "config": {
                        "widget": "library_shelf",
                        "entity": "albums",
                        "sort": "recently_added",
                        "year_from": 1799
                    }
                }],
                "hidden": [],
            }),
        ),
        (
            "library_shelf albums most_played disallowed",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_ls", "width": "half",
                    "config": {
                        "widget": "library_shelf",
                        "entity": "albums",
                        "sort": "most_played"
                    }
                }],
                "hidden": [],
            }),
        ),
        (
            "library_shelf artists release_year_desc disallowed",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_ls", "width": "half",
                    "config": {
                        "widget": "library_shelf",
                        "entity": "artists",
                        "sort": "release_year_desc"
                    }
                }],
                "hidden": [],
            }),
        ),
        (
            "library_shelf artists filters disallowed",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_ls", "width": "half",
                    "config": {
                        "widget": "library_shelf",
                        "entity": "artists",
                        "sort": "most_played",
                        "genre": "Jazz"
                    }
                }],
                "hidden": [],
            }),
        ),
        (
            "library_shelf tracks year filter disallowed",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_ls", "width": "half",
                    "config": {
                        "widget": "library_shelf",
                        "entity": "tracks",
                        "sort": "random",
                        "year_from": 1990
                    }
                }],
                "hidden": [],
            }),
        ),
        (
            "library_shelf tracks rediscover disallowed",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_ls", "width": "half",
                    "config": {
                        "widget": "library_shelf",
                        "entity": "tracks",
                        "sort": "rediscover"
                    }
                }],
                "hidden": [],
            }),
        ),
        (
            "over 12 custom widgets",
            json!({
                "version": 1,
                "show_year_in_review": true,
                "items": (0..13).map(|i| json!({
                    "kind": "custom",
                    "id": format!("cw_{i}"),
                    "width": "quarter",
                    "config": {"widget": "my_requests"}
                })).collect::<Vec<_>>(),
                "hidden": [],
            }),
        ),
    ];
    for (label, doc) in invalid_cases {
        let (status, body) = call(
            app,
            &ada.authorization,
            "PUT",
            ME_HOME,
            Some(json!({ "expected_revision": 0, "document": doc })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
        assert_eq!(
            body["error"]["code"],
            json!("INVALID_LAYOUT"),
            "{label}: {body}"
        );
    }

    // Removed rating_desc sort is rejected by closed LibraryShelfSort enum.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_ls", "width": "half",
                    "config": {"widget": "library_shelf", "entity": "albums", "sort": "rating_desc"}
                }],
                "hidden": []
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Valid personal save with custom widgets (including 1800 year floor, album rediscover,
    // artist most_played, and track genre+lossless filters) -> revision 1.
    let saved_doc = json!({
        "version": 1,
        "show_year_in_review": false,
        "items": [
            builtin_item("your_music_card", "half", None),
            {
                "kind": "custom",
                "id": "cw_links",
                "width": "half",
                "rows": 2,
                "config": {
                    "widget": "shortcuts",
                    "targets": ["library", "listening_room", "your_year"],
                    "title": "Jump to"
                }
            },
            {
                "kind": "custom",
                "id": "cw_stats",
                "width": "three_quarter",
                "config": {
                    "widget": "stat_ticket",
                    "metrics": ["albums", "lossless_tracks", "your_plays"]
                }
            },
            {
                "kind": "custom",
                "id": "cw_shelf",
                "width": "full",
                "rows": 3,
                "config": {
                    "widget": "library_shelf",
                    "entity": "albums",
                    "sort": "release_year_desc",
                    "format": "flac",
                    "lossless": true,
                    "genre": "Post-Rock",
                    "year_from": 1995,
                    "year_to": 2025,
                    "title": "Lossless Post-Rock"
                }
            },
            {
                "kind": "custom",
                "id": "cw_albums_rediscover",
                "width": "full",
                "config": {
                    "widget": "library_shelf",
                    "entity": "albums",
                    "sort": "rediscover",
                    "year_from": 1800,
                    "year_to": 1979
                }
            },
            {
                "kind": "custom",
                "id": "cw_artists_plays",
                "width": "half",
                "config": {
                    "widget": "library_shelf",
                    "entity": "artists",
                    "sort": "most_played"
                }
            },
            {
                "kind": "custom",
                "id": "cw_tracks_jazz",
                "width": "half",
                "config": {
                    "widget": "library_shelf",
                    "entity": "tracks",
                    "sort": "random",
                    "genre": "Jazz",
                    "format": "flac",
                    "lossless": true
                }
            }
        ],
        "hidden": all_hidden_except(&["your_music_card"]),
    });
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": saved_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], json!("own"));
    assert_eq!(body["has_personal_layout"], json!(true));
    assert_eq!(body["revision"], json!(1));
    assert_eq!(body["shared_revision"], json!(0));
    assert!(body["updated_at"].is_i64());
    assert_eq!(body["document"]["items"].as_array().unwrap().len(), 7);

    // Repeating with expected_revision=0 returns 409 STALE_REVISION.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": minimal_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    assert_eq!(body["error"]["details"]["current_revision"], json!(1));

    // Matching expected_revision=1 advances to revision 2.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 1, "document": minimal_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revision"], json!(2));

    // DELETE resets back to built-in default.
    let (status, body) = call(app, &ada.authorization, "DELETE", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], json!("default"));
    assert_eq!(body["has_personal_layout"], json!(false));
    assert_eq!(body["revision"], json!(0));
    assert_eq!(
        body["document"]["items"].as_array().unwrap().len(),
        BuiltinHomeWidget::ALL.len()
    );
}

/// Lenient reads drop unknown/removed widget variants with a warning and
/// auto-merge any registry built-in absent from both `items` and `hidden`
/// into its registry anchor while keeping explicitly hidden built-ins hidden.
async fn phase_lenient_read_and_rollback(app: &TestApp) {
    let ada = app.login_user("lenient-ada").await;

    // Keep your_music_card, popular_albums, recently_added visible; explicitly hide
    // everything else EXCEPT trending_artists (anchor right after popular_albums)
    // and anniversaries (anchor at end). Include unknown/future items and hidden keys.
    let mut hidden: Vec<Value> = all_hidden_except(&[
        "your_music_card",
        "popular_albums",
        "trending_artists",
        "recently_added",
        "anniversaries",
    ])
    .into_iter()
    .map(Value::String)
    .collect();
    hidden.push(json!("removed_legacy_widget"));

    let raw_doc = json!({
        "version": 1,
        "show_year_in_review": true,
        "items": [
            {
                "kind": "builtin",
                "id": "bi_your_music_card",
                "widget": "your_music_card",
                "width": "three_quarter",
                "future_extra_field": 42
            },
            {
                "kind": "builtin",
                "id": "bi_future_removed",
                "widget": "no_longer_exists",
                "width": "full"
            },
            {
                "kind": "plugin",
                "id": "pl_m2",
                "plugin_id": "demo",
                "widget_id": "radar",
                "width": "half"
            },
            builtin_item("popular_albums", "full", None),
            builtin_item("recently_added", "half", Some(2))
        ],
        "hidden": hidden
    });
    let encoded = serde_json::to_string(&raw_doc).unwrap().replace('\'', "''");
    app.seed(format!(
        "INSERT INTO app_page_layouts (user_id, page, revision, document_json, updated_at) \
         VALUES ('{}', 'home', 3, '{encoded}', 12345);",
        ada.user_id
    ))
    .await;

    let (status, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], json!("own"));
    assert_eq!(body["revision"], json!(3));

    let widgets: Vec<&str> = body["document"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["widget"].as_str().unwrap())
        .collect();
    assert_eq!(
        widgets,
        vec![
            "your_music_card",
            "popular_albums",
            "trending_artists",
            "recently_added",
            "anniversaries",
        ],
        "unknown variants dropped, hidden stayed hidden, unmentioned built-ins merged at anchors"
    );
    let hidden_out: Vec<&str> = body["document"]["hidden"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(!hidden_out.contains(&"removed_legacy_widget"));
    assert!(!hidden_out.contains(&"trending_artists"));
    assert!(hidden_out.contains(&"import_card"));

    // Auto-merged built-ins carry `is_new: true` in `builtins`, while already-known ones carry `false`.
    let builtins = body["builtins"].as_array().unwrap();
    assert_eq!(builtins.len(), BuiltinHomeWidget::ALL.len());
    let find_builtin = |name: &str| {
        builtins
            .iter()
            .find(|entry| entry["widget"] == json!(name))
            .unwrap()
    };
    assert_eq!(find_builtin("trending_artists")["is_new"], json!(true));
    assert_eq!(find_builtin("anniversaries")["is_new"], json!(true));
    assert_eq!(find_builtin("popular_albums")["is_new"], json!(false));
    assert_eq!(find_builtin("import_card")["is_new"], json!(false));

    // Rollback safety: future version (99), out-of-range widths/rows, disallowed artist filter,
    // and > 12 custom widgets are normalized on GET so the user can immediately re-save with PUT.
    let mut rollback_items: Vec<Value> = vec![
        json!({
            "kind": "builtin",
            "id": "bi_import_card",
            "widget": "import_card",
            "width": "full",
            "rows": 5
        }),
        json!({
            "kind": "custom",
            "id": "cw_bad_ls",
            "width": "full",
            "rows": 9,
            "config": {
                "widget": "library_shelf",
                "entity": "artists",
                "sort": "release_year_desc",
                "genre": "Rock",
                "year_from": 1990
            }
        }),
    ];
    for idx in 0..14 {
        rollback_items.push(json!({
            "kind": "custom",
            "id": format!("cw_extra_{idx}"),
            "width": "full",
            "rows": 0,
            "config": {"widget": "genre_spotlight", "genre": "Jazz"}
        }));
    }
    let rollback_raw = json!({
        "version": 99,
        "show_year_in_review": true,
        "items": rollback_items,
        "hidden": all_hidden_except(&["import_card"]),
    });
    let rollback_encoded = serde_json::to_string(&rollback_raw)
        .unwrap()
        .replace('\'', "''");
    app.seed(format!(
        "UPDATE app_page_layouts SET revision = 4, document_json = '{rollback_encoded}' \
         WHERE user_id = '{}' AND page = 'home';",
        ada.user_id
    ))
    .await;

    let (status, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["document"]["version"], json!(1));
    let resolved_items = body["document"]["items"].as_array().unwrap();
    let custom_count = resolved_items
        .iter()
        .filter(|i| i["kind"] == json!("custom"))
        .count();
    assert_eq!(custom_count, 12, "custom widgets truncated to 12");
    assert_eq!(resolved_items[0]["width"], json!("quarter"));
    assert_eq!(resolved_items[0]["rows"], json!(1));
    assert_eq!(resolved_items[1]["rows"], json!(3));
    assert_eq!(resolved_items[1]["config"]["sort"], json!("recently_added"));
    assert!(resolved_items[1]["config"].get("genre").is_none());
    assert!(resolved_items[1]["config"].get("year_from").is_none());

    // Strip availability fields and PUT the normalized document back -> must succeed (200 OK).
    let stripped_items: Vec<Value> = resolved_items
        .iter()
        .map(|item| {
            let mut obj = item.as_object().unwrap().clone();
            obj.remove("available");
            obj.remove("unavailable_reason");
            Value::Object(obj)
        })
        .collect();
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 4,
            "document": {
                "version": body["document"]["version"],
                "show_year_in_review": body["document"]["show_year_in_review"],
                "items": stripped_items,
                "hidden": body["document"]["hidden"],
            }
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "normalized rollback doc saves cleanly: {body}"
    );
    assert_eq!(body["revision"], json!(5));
}

/// Newly added role and playlist/smart-playlist checks enforce access on PUT
/// while previously saved slots survive role downgrades or deleted playlists.
async fn phase_role_preserving_projection_and_refs(app: &TestApp, admin_auth: &str) {
    let ada = app.login_user("refs-ada").await;
    let bob = app.login_user("refs-bob").await;
    let ex_admin = app.login_user("refs-exadmin").await;
    let (status, body) = call(
        app,
        admin_auth,
        "PUT",
        &format!("/api/v3/admin/users/{}/role", ex_admin.user_id),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Seed Ada's private, public, shared-with-Bob playlists and Ada's smart playlist.
    app.seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) VALUES
            ('pl_priv', 'Ada Private', 1000, 1000, '{ada}', 0),
            ('pl_pub', 'Ada Public', 1000, 1000, '{ada}', 1),
            ('pl_shared', 'Ada Shared', 1000, 1000, '{ada}', 0);
         INSERT INTO catalog_playlist_members (playlist_id, user_id, can_edit, added_at) VALUES
            ('pl_shared', '{bob}', 0, 1000);
         INSERT INTO catalog_smart_playlists (id, user_id, name, rules_json) VALUES
            ('sp_ada', '{ada}', 'Five Stars', '{{\"match\":\"all\",\"rules\":[{{\"field\":\"rating\",\"op\":\"at_least\",\"value\":5}}]}}');",
        ada = ada.user_id,
        bob = bob.user_id
    ))
    .await;

    // Non-admin cannot add admin_downloads.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_dl", "width": "half",
                    "config": {"widget": "admin_downloads"}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("ADMIN_WIDGET_FORBIDDEN"));

    // Bob cannot pin Ada's private playlist or Ada's smart playlist.
    let (status, body) = call(
        app,
        &bob.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_pl", "width": "half",
                    "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_priv"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("INVALID_WIDGET_REFERENCE"));

    let (status, body) = call(
        app,
        &bob.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_sp", "width": "half",
                    "config": {"widget": "smart_playlist_shelf", "smart_playlist_ids": ["sp_ada"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("INVALID_WIDGET_REFERENCE"));

    // Bob CAN pin Ada's public + shared playlists.
    let (status, body) = call(
        app,
        &bob.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_pl", "width": "half",
                    "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_pub", "pl_shared"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Ada pins her own private playlist and smart playlist, then her private playlist is deleted;
    // rearranging an unrelated item still succeeds because only newly added IDs are checked.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [
                    builtin_item("your_music_card", "half", None),
                    {
                        "kind": "custom", "id": "cw_pl", "width": "half",
                        "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_priv"]}
                    },
                    {
                        "kind": "custom", "id": "cw_sp", "width": "half",
                        "config": {"widget": "smart_playlist_shelf", "smart_playlist_ids": ["sp_ada"]}
                    }
                ],
                "hidden": all_hidden_except(&["your_music_card"])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    app.seed("DELETE FROM catalog_playlists WHERE id = 'pl_priv';".to_owned())
        .await;
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 1,
            "document": {
                "version": 1,
                "show_year_in_review": false,
                "items": [
                    {
                        "kind": "custom", "id": "cw_pl", "width": "half",
                        "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_priv"]}
                    },
                    builtin_item("your_music_card", "full", None),
                    {
                        "kind": "custom", "id": "cw_sp", "width": "half",
                        "config": {"widget": "smart_playlist_shelf", "smart_playlist_ids": ["sp_ada"]}
                    }
                ],
                "hidden": all_hidden_except(&["your_music_card"])
            }
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "existing deleted playlist ref does not brick rearrangement: {body}"
    );

    // Ex-admin saves admin_downloads + import_card, gets downgraded to plain user:
    // GET keeps both slots with available=false, unavailable_reason="role", and
    // rearranging succeeds while adding a NEW admin_downloads is rejected.
    let (status, body) = call(
        app,
        &ex_admin.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [
                    builtin_item("import_card", "quarter", None),
                    {
                        "kind": "custom", "id": "cw_dl", "width": "half", "rows": 2,
                        "config": {"widget": "admin_downloads", "title": "Queue"}
                    }
                ],
                "hidden": all_hidden_except(&["import_card"])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        app,
        admin_auth,
        "PUT",
        &format!("/api/v3/admin/users/{}/role", ex_admin.user_id),
        Some(json!({ "role": "user" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(app, &ex_admin.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["document"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "downgraded user keeps saved slots");
    assert_eq!(items[0]["available"], json!(false));
    assert_eq!(items[0]["unavailable_reason"], json!("role"));
    assert_eq!(items[1]["available"], json!(false));
    assert_eq!(items[1]["unavailable_reason"], json!("role"));

    // Keeping existing cw_dl while resizing works.
    let (status, body) = call(
        app,
        &ex_admin.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 1,
            "document": {
                "version": 1,
                "show_year_in_review": false,
                "items": [
                    {
                        "kind": "custom", "id": "cw_dl", "width": "quarter", "rows": 1,
                        "config": {"widget": "admin_downloads", "title": "Queue"}
                    },
                    builtin_item("import_card", "half", None)
                ],
                "hidden": all_hidden_except(&["import_card"])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Adding a NEW admin_downloads slot is forbidden.
    let (status, body) = call(
        app,
        &ex_admin.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 2,
            "document": {
                "version": 1,
                "show_year_in_review": false,
                "items": [
                    {
                        "kind": "custom", "id": "cw_dl", "width": "quarter",
                        "config": {"widget": "admin_downloads"}
                    },
                    {
                        "kind": "custom", "id": "cw_dl_new", "width": "quarter",
                        "config": {"widget": "admin_downloads"}
                    }
                ],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("ADMIN_WIDGET_FORBIDDEN"));
}

/// Admin personalization policy (`allow` / `house_default` / `force`),
/// multi-admin shared house layout editing, privacy enforcement on shared
/// layouts, `reset-all` mode gating, and SSE event publication.
async fn phase_policies_shared_house_reset_all_and_sse(app: &TestApp, admin1_auth: &str) {
    let admin2 = app.login_user("pol-admin2").await;
    let ada = app.login_user("pol-ada").await;
    let bob = app.login_user("pol-bob").await;

    let (status, body) = call(
        app,
        admin1_auth,
        "PUT",
        &format!("/api/v3/admin/users/{}/role", admin2.user_id),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    app.seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) VALUES
            ('pl_priv', 'Private', 1000, 1000, '{ada}', 0),
            ('pl_pub', 'Public', 1000, 1000, '{ada}', 1);
         INSERT INTO catalog_smart_playlists (id, user_id, name, rules_json) VALUES
            ('sp_ada', '{ada}', 'Top', '{{\"match\":\"all\",\"rules\":[{{\"field\":\"rating\",\"op\":\"at_least\",\"value\":5}}]}}');",
        ada = ada.user_id
    ))
    .await;

    let mut ada_events = app.state().events.subscribe(&ada.user_id);

    // Personalization settings are admin-only and default to `allow`.
    let (status, _) = call(app, &ada.authorization, "GET", POLICY, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = call(app, admin1_auth, "GET", POLICY, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "mode": "allow" }));

    // Shared house layout rejects smart_playlist_shelf and private playlists.
    let (status, body) = call(
        app,
        admin1_auth,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_sp", "width": "full",
                    "config": {"widget": "smart_playlist_shelf", "smart_playlist_ids": ["sp_ada"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("PRIVATE_WIDGET_NOT_SHARED"));

    let (status, body) = call(
        app,
        admin1_auth,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_pl", "width": "full",
                    "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_priv"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("PRIVATE_WIDGET_NOT_SHARED"));

    // Admin 1 saves a house layout with a public playlist and admin_downloads.
    let house_doc = json!({
        "version": 1,
        "show_year_in_review": false,
        "items": [
            builtin_item("your_music_card", "full", None),
            {
                "kind": "custom", "id": "cw_pub", "width": "half",
                "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_pub"], "title": "House Picks"}
            },
            {
                "kind": "custom", "id": "cw_dl", "width": "half",
                "config": {"widget": "admin_downloads"}
            }
        ],
        "hidden": all_hidden_except(&["your_music_card"]),
    });
    let (status, body) = call(
        app,
        admin1_auth,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 0, "document": house_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["is_customized"], json!(true));
    assert_eq!(body["revision"], json!(1));
    assert_eq!(body["personal_override_count"], json!(0));
    let shared_event = next_event(&mut ada_events, "layout.shared_changed").await;
    assert_eq!(shared_event, json!({ "page": "home", "revision": 1 }));

    // Second admin can edit the same house layout with optimistic concurrency.
    let (status, body) = call(
        app,
        &admin2.authorization,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 1, "document": house_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revision"], json!(2));
    assert_eq!(body["updated_by_user_id"], json!(admin2.user_id));
    let shared_event = next_event(&mut ada_events, "layout.shared_changed").await;
    assert_eq!(shared_event, json!({ "page": "home", "revision": 2 }));

    // In `allow` mode: Ada saves her own layout; Bob sees default; admin sees edit_targets=["own"];
    // reset-all is rejected (400).
    let ada_doc = json!({
        "version": 1,
        "show_year_in_review": true,
        "items": [builtin_item("popular_albums", "full", Some(2))],
        "hidden": all_hidden_except(&["popular_albums"]),
    });
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": ada_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, bob_allow) = call(app, &bob.authorization, "GET", ME_HOME, None).await;
    assert_eq!(bob_allow["source"], json!("default"));
    assert_eq!(bob_allow["edit_targets"], json!(["own"]));
    let (_, admin_allow) = call(app, admin1_auth, "GET", ME_HOME, None).await;
    assert_eq!(admin_allow["edit_targets"], json!(["own"]));
    let (status, _) = call(app, admin1_auth, "POST", RESET_ALL_HOME, None).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "reset-all refused in allow mode"
    );

    // Switch to `house_default` -> emits `layout.policy_changed`.
    let (status, body) = call(
        app,
        admin1_auth,
        "PUT",
        POLICY,
        Some(json!({ "mode": "house_default" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let policy_event = next_event(&mut ada_events, "layout.policy_changed").await;
    assert_eq!(
        policy_event,
        json!({ "mode": "house_default", "code_cards_policy": "admins_only" })
    );

    // Ada keeps her personal layout; rowless Bob inherits house with admin_downloads marked unavailable;
    // Admin sees edit_targets=["own", "house"].
    let (_, ada_hd) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_hd["source"], json!("own"));
    assert_eq!(ada_hd["edit_targets"], json!(["own"]));
    let (_, bob_hd) = call(app, &bob.authorization, "GET", ME_HOME, None).await;
    assert_eq!(bob_hd["source"], json!("house"));
    assert_eq!(bob_hd["has_personal_layout"], json!(false));
    assert_eq!(bob_hd["revision"], json!(0));
    assert_eq!(bob_hd["shared_revision"], json!(2));
    assert_eq!(bob_hd["edit_targets"], json!(["own"]));
    assert_eq!(bob_hd["document"]["items"][2]["available"], json!(false));
    assert_eq!(
        bob_hd["document"]["items"][2]["unavailable_reason"],
        json!("role")
    );
    let (_, admin_hd) = call(app, admin1_auth, "GET", ME_HOME, None).await;
    assert_eq!(admin_hd["edit_targets"], json!(["own", "house"]));

    // Bob can save his first personal arrangement starting from the inherited house layout
    // (preserving the inherited admin_downloads slot without a 403).
    let (status, body) = call(
        app,
        &bob.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": house_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], json!("own"));
    assert_eq!(body["revision"], json!(1));

    let (_, shared_view) = call(app, admin1_auth, "GET", ADMIN_HOME, None).await;
    assert_eq!(shared_view["personal_override_count"], json!(2));

    // Switch to `force` -> everyone sees house, personal rows stay preserved, mutations locked.
    let (status, body) = call(
        app,
        admin1_auth,
        "PUT",
        POLICY,
        Some(json!({ "mode": "force" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let policy_event = next_event(&mut ada_events, "layout.policy_changed").await;
    assert_eq!(
        policy_event,
        json!({ "mode": "force", "code_cards_policy": "admins_only" })
    );

    let (_, ada_force) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_force["source"], json!("house"));
    assert_eq!(ada_force["edit_targets"], json!([]));
    assert_eq!(ada_force["has_personal_layout"], json!(true));
    assert_eq!(ada_force["revision"], json!(1));
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 1, "document": ada_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("LAYOUT_LOCKED"));
    let (status, body) = call(app, &ada.authorization, "DELETE", ME_HOME, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("LAYOUT_LOCKED"));

    let (_, admin_force) = call(app, admin1_auth, "GET", ME_HOME, None).await;
    assert_eq!(admin_force["source"], json!("house"));
    assert_eq!(admin_force["edit_targets"], json!(["house"]));
    let (status, _) = call(app, admin1_auth, "POST", RESET_ALL_HOME, None).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "reset-all refused in force mode"
    );

    // Switch back to `house_default`: Ada's saved layout returns untouched, then reset-all clears both.
    let (status, _) = call(
        app,
        admin1_auth,
        "PUT",
        POLICY,
        Some(json!({ "mode": "house_default" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _ = next_event(&mut ada_events, "layout.policy_changed").await;

    let (_, ada_back) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_back["source"], json!("own"));
    assert_eq!(ada_back["revision"], json!(1));

    let (status, body) = call(app, admin1_auth, "POST", RESET_ALL_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "page": "home", "cleared_users": 2 }));
    let shared_event = next_event(&mut ada_events, "layout.shared_changed").await;
    assert_eq!(shared_event, json!({ "page": "home", "revision": 2 }));

    let (_, ada_reset) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_reset["source"], json!("house"));
    assert_eq!(ada_reset["has_personal_layout"], json!(false));
    assert_eq!(ada_reset["revision"], json!(0));

    // DELETE shared layout reverts house to default and notifies clients.
    let (status, body) = call(app, admin1_auth, "DELETE", ADMIN_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["is_customized"], json!(false));
    assert_eq!(body["revision"], json!(0));
    let shared_event = next_event(&mut ada_events, "layout.shared_changed").await;
    assert_eq!(shared_event, json!({ "page": "home", "revision": 0 }));

    let (_, ada_default) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_default["source"], json!("default"));
    assert_eq!(ada_default["shared_revision"], json!(0));
}

/// Built-in service requirements (`Service`), custom source liveness
/// (`SourceGone` for deleted/unshared playlists, deleted smart playlists, and
/// retired artists), and hidden `discover-list:` playlist rejection.
async fn phase_service_and_source_gone_availability(app: &TestApp, admin_auth: &str) {
    let ada = app.login_user("avail-ada").await;

    // Seed a regular playlist, a public playlist (for house), a discover-list:
    // playlist owned by Ada, a smart playlist, and two local artists (one live, one retired).
    app.seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, source_ref, user_id, is_public) VALUES
            ('pl_live', 'Ada Mix', 1000, 1000, NULL, '{ada}', 0),
            ('pl_house', 'House Picks', 1000, 1000, NULL, '{ada}', 1),
            ('pl_disc', 'Discover App List', 1000, 1000, 'discover-list:week-set', '{ada}', 0);
         INSERT INTO catalog_smart_playlists (id, user_id, name, rules_json) VALUES
            ('sp_live', '{ada}', 'Top Rated', '{{\"match\":\"all\",\"rules\":[{{\"field\":\"rating\",\"op\":\"at_least\",\"value\":4}}]}}');
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
            ('art_live', 'Live Artist', 'live artist', 'person', 1000, 1000),
            ('art_target', 'Merged Target', 'merged target', 'person', 1000, 1000);
         INSERT INTO local_artists (id, display_name, folded_name, kind, retired_into_artist_id, created_at, updated_at) VALUES
            ('art_retired', 'Retired Alias', 'retired alias', 'person', 'art_target', 1000, 1000);
         INSERT INTO local_artist_aliases (alias, local_artist_id, kind, created_at) VALUES
            ('art_alias_old', 'art_target', 'merged_artist', 1000);",
        ada = ada.user_id
    ))
    .await;

    // Without a ListenBrainz link, weekly_exploration is unavailable with reason `service`,
    // while library-requiring built-ins are available with requires = "library".
    let (status, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let weekly_item = body["document"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["widget"] == json!("weekly_exploration"))
        .unwrap();
    assert_eq!(weekly_item["available"], json!(false));
    assert_eq!(weekly_item["unavailable_reason"], json!("service"));
    let weekly_info = body["builtins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["widget"] == json!("weekly_exploration"))
        .unwrap();
    assert_eq!(weekly_info["requires"], json!("listenbrainz"));
    assert_eq!(weekly_info["available"], json!(false));
    assert_eq!(weekly_info["unavailable_reason"], json!("service"));
    let recently_added_info = body["builtins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["widget"] == json!("recently_added"))
        .unwrap();
    assert_eq!(recently_added_info["requires"], json!("library"));
    assert_eq!(recently_added_info["available"], json!(true));

    // Link Ada's ListenBrainz account -> weekly_exploration flips to available = true.
    app.seed(format!(
        "INSERT INTO user_connections (user_id, service, connection_data, enabled, created_at, updated_at) \
         VALUES ('{}', 'listenbrainz', '{{}}', 1, 1000, 1000);",
        ada.user_id
    ))
    .await;
    let (_, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    let weekly_item = body["document"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["widget"] == json!("weekly_exploration"))
        .unwrap();
    assert_eq!(weekly_item["available"], json!(true));
    assert!(weekly_item.get("unavailable_reason").is_none());

    // Turning off the admin ListenBrainz reads switch flips it back to unavailable (`service`).
    let (status, _) = call(
        app,
        admin_auth,
        "PUT",
        "/api/v3/settings/listenbrainz",
        Some(json!({ "reads_enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    let weekly_item = body["document"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["widget"] == json!("weekly_exploration"))
        .unwrap();
    assert_eq!(weekly_item["available"], json!(false));
    assert_eq!(weekly_item["unavailable_reason"], json!("service"));
    let (status, _) = call(
        app,
        admin_auth,
        "PUT",
        "/api/v3/settings/listenbrainz",
        Some(json!({ "reads_enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Hidden discover-list: playlists cannot be pinned even by their owner.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_disc", "width": "full",
                    "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_disc"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("INVALID_WIDGET_REFERENCE"));

    // Pin live playlist, smart playlist, live artist, retired/merged artist, aliased artist,
    // and missing artist on Ada's board.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [
                    {
                        "kind": "custom", "id": "cw_pl", "width": "full",
                        "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_live"]}
                    },
                    {
                        "kind": "custom", "id": "cw_sp", "width": "full",
                        "config": {"widget": "smart_playlist_shelf", "smart_playlist_ids": ["sp_live"]}
                    },
                    {
                        "kind": "custom", "id": "cw_art_live", "width": "half",
                        "config": {"widget": "artist_spotlight", "artist_id": "art_live"}
                    },
                    {
                        "kind": "custom", "id": "cw_art_retired", "width": "half",
                        "config": {"widget": "artist_spotlight", "artist_id": "art_retired"}
                    },
                    {
                        "kind": "custom", "id": "cw_art_alias", "width": "half",
                        "config": {"widget": "artist_spotlight", "artist_id": "ART_ALIAS_OLD"}
                    },
                    {
                        "kind": "custom", "id": "cw_art_missing", "width": "half",
                        "config": {"widget": "artist_spotlight", "artist_id": "art_does_not_exist"}
                    }
                ],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["document"]["items"].as_array().unwrap();
    assert_eq!(items[0]["available"], json!(true));
    assert_eq!(items[1]["available"], json!(true));
    assert_eq!(items[2]["available"], json!(true));
    assert_eq!(
        items[3]["available"],
        json!(true),
        "merged/retired artist resolving to live target stays available: {}",
        items[3]
    );
    assert_eq!(
        items[4]["available"],
        json!(true),
        "aliased artist resolving to live target stays available: {}",
        items[4]
    );
    assert_eq!(items[5]["available"], json!(false));
    assert_eq!(items[5]["unavailable_reason"], json!("source_gone"));

    // Delete playlist, smart playlist, and delete live artist -> those become source_gone on GET,
    // while retired/aliased artists pointing to live art_target remain available.
    app.seed(
        "DELETE FROM catalog_playlists WHERE id = 'pl_live';
         DELETE FROM catalog_smart_playlists WHERE id = 'sp_live';
         DELETE FROM local_artists WHERE id = 'art_live';"
            .to_owned(),
    )
    .await;
    let (_, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    let items = body["document"]["items"].as_array().unwrap();
    for idx in [0usize, 1, 2, 5] {
        assert_eq!(items[idx]["available"], json!(false), "{}", items[idx]);
        assert_eq!(
            items[idx]["unavailable_reason"],
            json!("source_gone"),
            "{}",
            items[idx]
        );
    }
    assert_eq!(items[3]["available"], json!(true));
    assert_eq!(items[4]["available"], json!(true));

    // House layout: pinning a public playlist works, and making it private later marks it
    // source_gone on both GET /admin/layouts/home and GET /me/layouts/home (in force mode).
    let (status, body) = call(
        app,
        admin_auth,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": true,
                "items": [{
                    "kind": "custom", "id": "cw_house_pl", "width": "full",
                    "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_house"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["document"]["items"][0]["available"], json!(true));

    let (status, _) = call(
        app,
        admin_auth,
        "PUT",
        POLICY,
        Some(json!({ "mode": "force" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    app.seed("UPDATE catalog_playlists SET is_public = 0 WHERE id = 'pl_house';".to_owned())
        .await;

    let (_, admin_view) = call(app, admin_auth, "GET", ADMIN_HOME, None).await;
    assert_eq!(
        admin_view["document"]["items"][0]["available"],
        json!(false)
    );
    assert_eq!(
        admin_view["document"]["items"][0]["unavailable_reason"],
        json!("source_gone")
    );
    // Even Ada (the playlist owner!) sees source_gone when viewing the house layout because
    // a non-public playlist is no longer eligible on the shared house layout.
    let (_, ada_house_view) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_house_view["source"], json!("house"));
    assert_eq!(
        ada_house_view["document"]["items"][0]["available"],
        json!(false)
    );
    assert_eq!(
        ada_house_view["document"]["items"][0]["unavailable_reason"],
        json!("source_gone")
    );

    // An unrelated drag/resize save on the house layout succeeds even though the previously
    // pinned playlist is now private (only newly added playlists are re-checked on PUT).
    let (status, body) = call(
        app,
        admin_auth,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 1,
            "document": {
                "version": 1,
                "show_year_in_review": false,
                "items": [{
                    "kind": "custom", "id": "cw_house_pl", "width": "half",
                    "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_house"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "unrelated house edit succeeds with previously saved playlist: {body}"
    );
    assert_eq!(body["revision"], json!(2));
    assert_eq!(body["document"]["items"][0]["available"], json!(false));
    assert_eq!(
        body["document"]["items"][0]["unavailable_reason"],
        json!("source_gone")
    );

    // Adding a NEW private playlist on the house layout is still rejected.
    app.seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('pl_new_priv', 'New Private', 1000, 1000, '{}', 0);",
        ada.user_id
    ))
    .await;
    let (status, body) = call(
        app,
        admin_auth,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 2,
            "document": {
                "version": 1,
                "show_year_in_review": false,
                "items": [{
                    "kind": "custom", "id": "cw_house_pl", "width": "half",
                    "config": {"widget": "playlist_shelf", "playlist_ids": ["pl_house", "pl_new_priv"]}
                }],
                "hidden": all_hidden_except(&[])
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("PRIVATE_WIDGET_NOT_SHARED"));
}

/// A person with their own layout reads what they would fall back to, as
/// they would see it, so arranging can show a reset before it is saved: the
/// default under `allow`, the house layout under `house_default`, with an
/// admin-only widget kept and marked for their role. Their own layout stays.
async fn phase_inherited_layout(app: &TestApp, admin: &str) {
    let ada = app.login_user("inh-ada").await;

    let own = json!({
        "version": 1,
        "show_year_in_review": true,
        "items": [builtin_item("genre_list", "full", Some(2))],
        "hidden": all_hidden_except(&["genre_list"]),
    });
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": own })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let house = json!({
        "version": 1,
        "show_year_in_review": false,
        "items": [
            builtin_item("your_music_card", "full", None),
            {
                "kind": "custom", "id": "cw_dl", "width": "half",
                "config": {"widget": "admin_downloads"}
            }
        ],
        "hidden": all_hidden_except(&["your_music_card"]),
    });
    let (status, body) = call(
        app,
        admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 0, "document": house })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Under allow a reset goes back to the built-in default.
    let (status, body) = call(app, &ada.authorization, "GET", INHERITED_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["document"]["items"].as_array().map(Vec::len),
        Some(BuiltinHomeWidget::ALL.len()),
        "{body}"
    );
    assert_eq!(body["document"]["show_year_in_review"], json!(true));

    // Under house_default it goes back to the house layout, projected for Ada.
    let (status, body) = call(
        app,
        admin,
        "PUT",
        POLICY,
        Some(json!({ "mode": "house_default" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(app, &ada.authorization, "GET", INHERITED_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["document"]["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["id"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(ids, ["bi_your_music_card", "cw_dl"], "{body}");
    assert_eq!(body["document"]["items"][1]["available"], json!(false));
    assert_eq!(
        body["document"]["items"][1]["unavailable_reason"],
        json!("role")
    );
    assert_eq!(body["document"]["show_year_in_review"], json!(false));

    // Reading it changes nothing: Ada still has her own layout.
    let (status, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["has_personal_layout"], json!(true));
    assert_eq!(body["source"], json!("own"));
    assert_eq!(body["document"]["items"][0]["id"], json!("bi_genre_list"));

    // Clean up personal layout, shared layout, and policy for the next phase.
    let (status, _) = call(app, &ada.authorization, "DELETE", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(app, admin, "DELETE", ADMIN_HOME, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(app, admin, "PUT", POLICY, Some(json!({ "mode": "allow" }))).await;
    assert_eq!(status, StatusCode::OK);
}

fn placed_item(widget: &str, width: &str, col: u8, row: u16) -> Value {
    let mut item = builtin_item(widget, width, None);
    item["col"] = json!(col);
    item["row"] = json!(row);
    item
}

/// Widgets keep the desktop cell a person put them in, gaps included; the
/// default board comes placed; a place off the grid, too deep, half set or
/// on another widget is refused.
async fn phase_desktop_places(app: &TestApp) {
    let ada = app.login_user("places-ada").await;

    let (status, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let place = |item: &Value| {
        (
            item["widget"].clone(),
            item["col"].clone(),
            item["row"].clone(),
        )
    };
    let items = body["document"]["items"].as_array().expect("items");
    assert_eq!(
        items.iter().take(3).map(place).collect::<Vec<_>>(),
        vec![
            (json!("your_music_card"), json!(0), json!(0)),
            (json!("import_card"), json!(3), json!(0)),
            (json!("now_playing_card"), json!(0), json!(1)),
        ]
    );

    let visible = [
        "your_music_card",
        "popular_albums",
        "trending_artists",
        "recently_added",
    ];
    let doc = |items: Vec<Value>| {
        json!({
            "expected_revision": 0,
            "document": {
                "version": 1,
                "show_year_in_review": false,
                "items": items,
                "hidden": all_hidden_except(&visible),
            }
        })
    };

    for (case, items) in [
        (
            "past the last column",
            vec![placed_item("your_music_card", "half", 3, 0)],
        ),
        (
            "too deep",
            vec![placed_item("your_music_card", "half", 0, 201)],
        ),
        (
            "on another widget",
            vec![
                placed_item("your_music_card", "half", 1, 2),
                placed_item("popular_albums", "half", 2, 2),
            ],
        ),
        ("col without row", {
            let mut item = builtin_item("your_music_card", "half", None);
            item["col"] = json!(0);
            vec![item]
        }),
    ] {
        let (status, body) = call(app, &ada.authorization, "PUT", ME_HOME, Some(doc(items))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {body}");
        assert_eq!(body["error"]["code"], json!("INVALID_LAYOUT"), "{case}");
    }

    // a quarter on the right of an otherwise empty row, a half in the
    // middle, an empty row and a widget the board flows itself
    let sparse = vec![
        placed_item("your_music_card", "quarter", 3, 0),
        placed_item("popular_albums", "half", 1, 1),
        placed_item("trending_artists", "full", 0, 3),
        builtin_item("recently_added", "full", None),
    ];
    let (status, body) = call(app, &ada.authorization, "PUT", ME_HOME, Some(doc(sparse))).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["document"]["items"].as_array().expect("items");
    assert_eq!(
        items.iter().map(place).collect::<Vec<_>>(),
        vec![
            (json!("your_music_card"), json!(3), json!(0)),
            (json!("popular_albums"), json!(1), json!(1)),
            (json!("trending_artists"), json!(0), json!(3)),
            (json!("recently_added"), Value::Null, Value::Null),
        ]
    );
}
