//! Reusable custom cards (personal & house, visual & code), manifest and stock
//! validation, ETags and content-hash invalidation, KV state caps and overwrite
//! accounting, transactional delete spot stripping, code cards policy across
//! personal/inherited/shared layouts, house privacy checks, export/import, and
//! usage counts.

use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use droppedneedle::layouts::models::BuiltinHomeWidget;
use droppedneedle_kernel::events::Subscription;
use serde_json::{Value, json};

use crate::common::TestApp;

const CARDS: &str = "/api/v3/custom-cards";
const ADMIN_CARDS: &str = "/api/v3/admin/custom-cards";
const CARDS_USAGE: &str = "/api/v3/admin/custom-cards/usage";
const CARDS_POLICY: &str = "/api/v3/settings/custom-cards";
const PERSONALIZATION: &str = "/api/v3/settings/personalization";
const SECURITY: &str = "/api/v3/settings/security";
const ME_HOME: &str = "/api/v3/me/layouts/home";
const INHERITED_HOME: &str = "/api/v3/me/layouts/home/inherited";
const ADMIN_HOME: &str = "/api/v3/admin/layouts/home";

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

async fn raw_call(
    app: &TestApp,
    auth: &str,
    method: &str,
    uri: &str,
    extra_headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    app.state().auth.limits.reset();
    let mut headers = Vec::with_capacity(extra_headers.len() + 1);
    headers.push(("authorization", auth));
    headers.extend_from_slice(extra_headers);
    let (status, map, bytes) = app.raw(method, uri, &headers, body).await;
    (
        status,
        map,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn next_event(sub: &mut Subscription, want: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "timed out waiting for SSE event {want}");
        let frame = tokio::time::timeout(left, sub.next())
            .await
            .expect("SSE timeout")
            .expect("SSE channel closed");
        if frame.name() == want {
            return serde_json::from_str(frame.data()).expect("valid event json");
        }
    }
}

fn visual_def(headline: &str) -> Value {
    json!({
        "kind": "visual",
        "version": 1,
        "sources": [
            {
                "id": "recent",
                "read": "listening.recent",
                "params": { "limit": 4 }
            }
        ],
        "bands": [
            {
                "id": "b1",
                "ratio": "1",
                "columns": [
                    {
                        "blocks": [
                            { "id": "h1", "kind": "headline", "text": headline }
                        ]
                    }
                ]
            }
        ]
    })
}

fn code_html(title: &str, reads: &[&str], body_text: &str) -> String {
    let manifest = json!({
        "api": 1,
        "name": title,
        "reads": reads,
        "does": ["play"],
        "storage": true,
        "sizes": ["quarter", "half", "three_quarter"],
        "rows": [1, 2],
        "settings": [
            { "id": "limit", "label": "Limit", "type": "number", "default": 4, "min": 1, "max": 12 }
        ]
    });
    format!(
        "<!doctype html>\n<html>\n<head>\n<script type=\"application/json\" id=\"dn-card\">\n{}\n</script>\n</head>\n<body><main>{}</main></body>\n</html>",
        serde_json::to_string_pretty(&manifest).expect("manifest json"),
        body_text,
    )
}

fn code_def(title: &str, reads: &[&str], body_text: &str) -> Value {
    json!({
        "kind": "code",
        "html": code_html(title, reads, body_text),
    })
}

fn visual_create_body(title: &str) -> Value {
    json!({
        "kind": "visual",
        "title": title,
        "description": "Visual card copy",
        "stock": "plain",
        "default_width": "half",
        "default_rows": 1,
        "definition": visual_def(title),
    })
}

fn code_create_body(title: &str, reads: &[&str]) -> Value {
    json!({
        "kind": "code",
        "title": title,
        "description": "Code card copy",
        "stock": "bordered",
        "default_width": "half",
        "default_rows": 1,
        "definition": code_def(title, reads, title),
    })
}

fn all_hidden_except(visible: &[&str]) -> Vec<String> {
    BuiltinHomeWidget::ALL
        .iter()
        .map(|w| w.as_str().to_owned())
        .filter(|name| !visible.contains(&name.as_str()))
        .collect()
}

fn board_doc_with_cards(items: Vec<Value>) -> Value {
    let visible: Vec<&str> = items
        .iter()
        .filter(|item| item["kind"] == json!("builtin"))
        .filter_map(|item| item["widget"].as_str())
        .collect();
    json!({
        "version": 1,
        "show_year_in_review": true,
        "items": items,
        "hidden": all_hidden_except(&visible)
    })
}

fn card_spot(id: &str, card_id: &str, width: &str, rows: u8) -> Value {
    json!({
        "kind": "card",
        "id": id,
        "card_id": card_id,
        "width": width,
        "rows": rows,
        "settings": { "limit": 6 }
    })
}

#[tokio::test]
async fn personal_card_crud_etag_revision_and_validation() {
    let app = TestApp::start("cards-crud-etag").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;

    // Member creates a visual card.
    let (status, created) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_create_body("Sunday Spins")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let card_id = created["id"].as_str().expect("card id").to_owned();
    let hash_v1 = created["content_hash"].as_str().expect("hash").to_owned();
    assert_eq!(hash_v1.len(), 64);
    assert_eq!(created["revision"], json!(1));
    assert_eq!(created["scope"], json!("personal"));
    assert_eq!(created["kind"], json!("visual"));
    assert_eq!(
        created["capabilities"]["reads"],
        json!(["listening.recent"])
    );

    // List omits `definition` and includes `limits`.
    let (status, listed) = call(
        &app,
        &ada.authorization,
        "GET",
        &format!("{CARDS}?scope=personal"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let items = listed["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], json!(card_id));
    assert!(
        items[0].get("definition").is_none(),
        "list must omit definition"
    );
    assert_eq!(listed["limits"]["max_personal"], json!(20));
    assert_eq!(listed["limits"]["max_house"], json!(20));
    assert_eq!(listed["limits"]["max_code_per_board"], json!(4));
    assert_eq!(listed["limits"]["max_definition_bytes"], json!(65_536));

    // Detail returns ETag + Cache-Control and honors If-None-Match -> 304.
    let detail_uri = format!("{CARDS}/{card_id}");
    let (status, headers, detail) =
        raw_call(&app, &ada.authorization, "GET", &detail_uri, &[], None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let etag = headers
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .expect("ETag header")
        .to_owned();
    assert_eq!(etag, format!("\"{hash_v1}\""));
    assert_eq!(
        headers.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("private, no-cache")
    );
    let (status_304, headers_304, _) = raw_call(
        &app,
        &ada.authorization,
        "GET",
        &detail_uri,
        &[("if-none-match", etag.as_str())],
        None,
    )
    .await;
    assert_eq!(status_304, StatusCode::NOT_MODIFIED);
    assert_eq!(
        headers_304.get("etag").and_then(|v| v.to_str().ok()),
        Some(etag.as_str())
    );

    // Updating metadata ONLY (title + stock, identical definition) bumps revision and changes content_hash/ETag.
    let (status, updated) = call(
        &app,
        &ada.authorization,
        "PUT",
        &detail_uri,
        Some(json!({
            "expected_revision": 1,
            "title": "Weekend Spins",
            "description": "Updated subtitle",
            "stock": "bordered",
            "default_width": "half",
            "default_rows": 1,
            "definition": visual_def("Sunday Spins"),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["revision"], json!(2));
    let hash_v2 = updated["content_hash"]
        .as_str()
        .expect("hash v2")
        .to_owned();
    assert_ne!(hash_v1, hash_v2, "metadata edit must bust content_hash");

    // Old If-None-Match now returns 200 with the new ETag.
    let (status_fresh, headers_fresh, _) = raw_call(
        &app,
        &ada.authorization,
        "GET",
        &detail_uri,
        &[("if-none-match", etag.as_str())],
        None,
    )
    .await;
    assert_eq!(status_fresh, StatusCode::OK);
    assert_eq!(
        headers_fresh.get("etag").and_then(|v| v.to_str().ok()),
        Some(format!("\"{hash_v2}\"").as_str())
    );

    // Stale expected_revision returns 409 STALE_REVISION.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        &detail_uri,
        Some(json!({
            "expected_revision": 1,
            "title": "Stale",
            "description": "",
            "stock": "plain",
            "default_width": "half",
            "default_rows": 1,
            "definition": visual_def("Stale"),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["error"]["code"], json!("STALE_REVISION"));

    // Kind is immutable on PUT (visual -> code rejected even for admin).
    let (status, admin_vis) = call(
        &app,
        &admin,
        "POST",
        CARDS,
        Some(visual_create_body("Admin Visual")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{admin_vis}");
    let admin_vis_id = admin_vis["id"].as_str().expect("id");
    let (status, err) = call(
        &app,
        &admin,
        "PUT",
        &format!("{CARDS}/{admin_vis_id}"),
        Some(json!({
            "expected_revision": 1,
            "title": "Admin Visual",
            "description": "",
            "stock": "plain",
            "default_width": "half",
            "default_rows": 1,
            "definition": code_def("Admin Visual", &["library.stats"], "hi"),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_CARD"));

    // Validation rules: Full + paper/torn refused; torn on code card refused; missing manifest / unknown read / control chars / >64 KiB HTML refused.
    let bad_payloads = [
        (
            "full width with paper stock",
            json!({
                "kind": "visual",
                "title": "Too wide paper",
                "stock": "paper",
                "default_width": "full",
                "default_rows": 1,
                "definition": visual_def("X"),
            }),
        ),
        (
            "full width with torn stock",
            json!({
                "kind": "visual",
                "title": "Too wide torn",
                "stock": "torn",
                "default_width": "full",
                "default_rows": 1,
                "definition": visual_def("X"),
            }),
        ),
        (
            "torn stock on code card",
            json!({
                "kind": "code",
                "title": "Torn code",
                "stock": "torn",
                "default_width": "half",
                "default_rows": 1,
                "definition": code_def("Torn code", &["library.stats"], "hi"),
            }),
        ),
        (
            "missing dn-card manifest",
            json!({
                "kind": "code",
                "title": "No manifest",
                "stock": "plain",
                "default_width": "half",
                "default_rows": 1,
                "definition": { "kind": "code", "html": "<div>no manifest</div>" },
            }),
        ),
        (
            "unknown read id in manifest",
            json!({
                "kind": "code",
                "title": "Bad read",
                "stock": "plain",
                "default_width": "half",
                "default_rows": 1,
                "definition": code_def("Bad read", &["not_a_real_read"], "hi"),
            }),
        ),
        (
            "control byte in html",
            json!({
                "kind": "code",
                "title": "Ctrl byte",
                "stock": "plain",
                "default_width": "half",
                "default_rows": 1,
                "definition": code_def("Ctrl byte", &["library.stats"], "bad\u{0007}bell"),
            }),
        ),
        (
            "oversized raw html over 64 KiB",
            json!({
                "kind": "code",
                "title": "Huge html",
                "stock": "plain",
                "default_width": "half",
                "default_rows": 1,
                "definition": code_def("Huge html", &["library.stats"], &"a".repeat(66_000)),
            }),
        ),
    ];
    for (label, payload) in bad_payloads {
        let (status, err) = call(&app, &admin, "POST", CARDS, Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {err}");
        assert_eq!(
            err["error"]["code"],
            json!("INVALID_CARD"),
            "{label}: {err}"
        );
    }

    // Duplicate personal card produces a new personal card.
    let (status, dup) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/{card_id}/duplicate"),
        Some(json!({ "title": "Weekend Spins Copy" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dup}");
    assert_ne!(dup["id"], json!(card_id));
    assert_eq!(dup["title"], json!("Weekend Spins Copy"));
    assert_eq!(dup["scope"], json!("personal"));

    app.stop().await;
}

#[tokio::test]
async fn card_limits_enforced_for_personal_house_and_board_spots() {
    let app = TestApp::start("cards-limits").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;

    // 20 personal card cap.
    for i in 1..=20 {
        let (status, body) = call(
            &app,
            &ada.authorization,
            "POST",
            CARDS,
            Some(visual_create_body(&format!("Personal {i}"))),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "personal #{i}: {body}");
    }
    let (status, err) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_create_body("Personal 21")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("CARD_LIMIT_REACHED"));

    // 20 house card cap.
    let mut house_code_ids = Vec::new();
    for i in 1..=5 {
        let (status, body) = call(
            &app,
            &admin,
            "POST",
            ADMIN_CARDS,
            Some(code_create_body(
                &format!("House Code {i}"),
                &["library.stats"],
            )),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "house code #{i}: {body}");
        house_code_ids.push(body["id"].as_str().expect("id").to_owned());
    }
    let mut paper_house_id = String::new();
    for i in 6..=20 {
        let mut payload = visual_create_body(&format!("House Visual {i}"));
        if i == 6 {
            payload["stock"] = json!("paper");
        }
        let (status, body) = call(&app, &admin, "POST", ADMIN_CARDS, Some(payload)).await;
        assert_eq!(status, StatusCode::CREATED, "house visual #{i}: {body}");
        if i == 6 {
            paper_house_id = body["id"].as_str().expect("id").to_owned();
        }
    }
    let (status, err) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(visual_create_body("House 21")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("CARD_LIMIT_REACHED"));

    // Paper card placed with width = full is rejected on both personal and shared layouts.
    let full_paper_doc =
        board_doc_with_cards(vec![card_spot("cc_paper", &paper_house_id, "full", 1)]);
    let (status, err) = call(
        &app,
        &admin,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": full_paper_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_LAYOUT"));

    let (status, err) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 0, "document": full_paper_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_LAYOUT"));

    // 4-code-card-spot cap on board: 5 code spots rejected, 4 succeeds.
    let five_code_doc = board_doc_with_cards(
        house_code_ids
            .iter()
            .enumerate()
            .map(|(idx, cid)| card_spot(&format!("cc_{idx}"), cid, "half", 1))
            .collect(),
    );
    let (status, err) = call(
        &app,
        &admin,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": five_code_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_LAYOUT"));

    let (status, err) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 0, "document": five_code_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_LAYOUT"));

    let four_code_doc = board_doc_with_cards(
        house_code_ids[..4]
            .iter()
            .enumerate()
            .map(|(idx, cid)| card_spot(&format!("cc_{idx}"), cid, "half", 1))
            .collect(),
    );
    let (status, saved) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 0, "document": four_code_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["document"]["items"].as_array().expect("items").len(),
        4
    );

    app.stop().await;
}

#[tokio::test]
async fn kv_state_limits_and_overwrite_accounting() {
    let app = TestApp::start("cards-kv-state").await;
    let ada = app.login_user("ada").await;

    let (status, created) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_create_body("KV Card")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let card_id = created["id"].as_str().expect("id");
    let state_uri = format!("{CARDS}/{card_id}/state");

    // Invalid key rejected.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{state_uri}/bad$key"),
        Some(json!({ "value": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    // Single value > 16 KiB rejected.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{state_uri}/huge"),
        Some(json!({ "value": "x".repeat(16_400) })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    // Fill ~60 KiB across four 15 KiB keys -> adding a 5th 6 KiB key fails (over 64 KiB),
    // but OVERWRITING one of the existing 15 KiB keys with another 15 KiB value succeeds!
    let chunk_15k = "a".repeat(15_360);
    for idx in 1..=4 {
        let (status, body) = call(
            &app,
            &ada.authorization,
            "PUT",
            &format!("{state_uri}/big_{idx}"),
            Some(json!({ "value": chunk_15k })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "big_{idx}: {body}");
    }
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{state_uri}/big_5"),
        Some(json!({ "value": "b".repeat(6_000) })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "5th key exceeds 64 KiB: {err}"
    );

    let chunk_15k_alt = "z".repeat(15_360);
    let (status, overwritten) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{state_uri}/big_1"),
        Some(json!({ "value": chunk_15k_alt })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "overwriting existing 15 KiB key near 64 KiB cap must subtract old bytes: {overwritten}"
    );
    assert_eq!(overwritten["key_count"], json!(4));

    // Clear and verify 32-key cap subtracting existing key count on overwrite.
    let (status, _) = call(&app, &ada.authorization, "DELETE", &state_uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    for idx in 1..=32 {
        let (status, body) = call(
            &app,
            &ada.authorization,
            "PUT",
            &format!("{state_uri}/k_{idx}"),
            Some(json!({ "value": idx })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "k_{idx}: {body}");
    }
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{state_uri}/k_33"),
        Some(json!({ "value": 33 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "33rd key exceeds cap: {err}"
    );

    let (status, updated_32) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{state_uri}/k_32"),
        Some(json!({ "value": 320 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "overwriting 32nd key at cap must succeed: {updated_32}"
    );
    assert_eq!(updated_32["key_count"], json!(32));
    assert_eq!(updated_32["value"], json!(320));

    // Delete one key then read full state.
    let (status, _) = call(
        &app,
        &ada.authorization,
        "DELETE",
        &format!("{state_uri}/k_1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, state) = call(&app, &ada.authorization, "GET", &state_uri, None).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(state["key_count"], json!(31));
    assert_eq!(state["max_keys"], json!(32));
    assert_eq!(state["max_total_bytes"], json!(65_536));
    assert!(state["entries"].get("k_1").is_none());
    assert_eq!(state["entries"]["k_32"], json!(320));

    app.stop().await;
}

#[tokio::test]
async fn transactional_delete_strips_board_placements_and_broadcasts() {
    let app = TestApp::start("cards-delete-strip").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;
    let bob = app.login_user("bob").await;

    // 1. Personal card delete strips owner's personal Home layout and bumps revision.
    let (status, pcard) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_create_body("Temp Personal")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{pcard}");
    let pcard_id = pcard["id"].as_str().expect("id").to_owned();

    let (status, saved_ada) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![
                json!({ "kind": "builtin", "id": "bi_your_music_card", "widget": "your_music_card", "width": "full" }),
                card_spot("cc_personal", &pcard_id, "half", 1),
            ])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved_ada}");
    assert_eq!(saved_ada["revision"], json!(1));
    assert_eq!(
        saved_ada["document"]["items"]
            .as_array()
            .expect("items")
            .len(),
        2
    );

    let (status, _) = call(
        &app,
        &ada.authorization,
        "DELETE",
        &format!("{CARDS}/{pcard_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, ada_after) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(status, StatusCode::OK, "{ada_after}");
    assert_eq!(
        ada_after["revision"],
        json!(2),
        "personal layout revision must bump"
    );
    let items = ada_after["document"]["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        1,
        "personal card spot must be stripped: {ada_after}"
    );
    assert_eq!(items[0]["id"], json!("bi_your_music_card"));

    // 2. House card delete strips shared house layout AND all members' personal layouts, bumping revisions & emitting layout.shared_changed.
    let mut events = app.state().events.subscribe(&ada.user_id);
    let (status, hcard) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(visual_create_body("House Banner")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{hcard}");
    let hcard_id = hcard["id"].as_str().expect("id").to_owned();

    let (status, saved_house) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![
                json!({ "kind": "builtin", "id": "bi_your_music_card", "widget": "your_music_card", "width": "full" }),
                card_spot("cc_house_1", &hcard_id, "half", 1),
            ])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved_house}");
    assert_eq!(saved_house["revision"], json!(1));
    let initial_shared_event = next_event(&mut events, "layout.shared_changed").await;
    assert_eq!(initial_shared_event["revision"], json!(1));

    // Both Ada (rev 2) and Bob (rev 0) place the house card on their personal Home layouts.
    let (status, _) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 2,
            "document": board_doc_with_cards(vec![card_spot("cc_ada_house", &hcard_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        &bob.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![card_spot("cc_bob_house", &hcard_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Admin list shows exact placement counts (1 house spot, 2 member homes); non-admin omits them.
    let (status, admin_list) =
        call(&app, &admin, "GET", &format!("{CARDS}?scope=house"), None).await;
    assert_eq!(status, StatusCode::OK, "{admin_list}");
    assert_eq!(admin_list["items"][0]["placed_house_spots"], json!(1));
    assert_eq!(admin_list["items"][0]["placed_member_homes"], json!(2));

    let (status, member_list) = call(
        &app,
        &ada.authorization,
        "GET",
        &format!("{CARDS}?scope=house"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{member_list}");
    assert!(member_list["items"][0].get("placed_house_spots").is_none());
    assert!(member_list["items"][0].get("placed_member_homes").is_none());

    // Delete the house card and assert the revision-2 broadcast arrives.
    let (status, _) = call(
        &app,
        &admin,
        "DELETE",
        &format!("{ADMIN_CARDS}/{hcard_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let shared_event = next_event(&mut events, "layout.shared_changed").await;
    assert_eq!(shared_event["page"], json!("home"));
    assert_eq!(shared_event["revision"], json!(2));

    let (_, house_after) = call(&app, &admin, "GET", ADMIN_HOME, None).await;
    assert_eq!(house_after["revision"], json!(2));
    assert_eq!(
        house_after["document"]["items"]
            .as_array()
            .expect("items")
            .len(),
        1
    );

    let (_, ada_after) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_after["revision"], json!(4));
    assert_eq!(ada_after["document"]["items"], json!([]));

    let (_, bob_after) = call(&app, &bob.authorization, "GET", ME_HOME, None).await;
    assert_eq!(bob_after["revision"], json!(2));
    assert_eq!(bob_after["document"]["items"], json!([]));

    app.stop().await;
}

#[tokio::test]
async fn code_cards_policy_admins_only_all_users_and_off() {
    let app = TestApp::start("cards-policy").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;
    let mut events = app.state().events.subscribe(&ada.user_id);

    // Default custom_cards policy is `admins_only`.
    let (status, settings) = call(&app, &admin, "GET", CARDS_POLICY, None).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["code_cards_policy"], json!("admins_only"));

    // PageLayoutResponse reflects policy + authorship + CSP enforcement.
    let (_, ada_home) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_home["code_cards_policy"], json!("admins_only"));
    assert_eq!(ada_home["can_author_code_cards"], json!(false));
    assert_eq!(ada_home["csp_enforced"], json!(true));
    let (_, admin_home) = call(&app, &admin, "GET", ME_HOME, None).await;
    assert_eq!(admin_home["code_cards_policy"], json!("admins_only"));
    assert_eq!(admin_home["can_author_code_cards"], json!(true));
    assert_eq!(admin_home["csp_enforced"], json!(true));

    // Under `admins_only`, member cannot create or import a code card, while admin can.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(code_create_body("Member Code", &["library.stats"])),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    let (status, err) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/import"),
        Some(json!({ "content": code_html("Imported", &["library.stats"], "hi") })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // Admin creates two house code cards: one placed on the shared house layout, one NOT placed on it.
    let (status, placed_house) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(code_create_body("House Live Code", &["library.stats"])),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{placed_house}");
    let placed_house_id = placed_house["id"].as_str().expect("id").to_owned();

    let (status, unplaced_house) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(code_create_body("House Draft Code", &["library.stats"])),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{unplaced_house}");
    let unplaced_house_id = unplaced_house["id"].as_str().expect("id").to_owned();

    // Member cannot duplicate a house code card under `admins_only`.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/{placed_house_id}/duplicate"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // Admin switches personalization to `house_default` and puts `placed_house_id` on the shared house layout.
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        PERSONALIZATION,
        Some(json!({ "mode": "house_default" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _ = next_event(&mut events, "layout.policy_changed").await;

    let house_doc = board_doc_with_cards(vec![card_spot("cc_house", &placed_house_id, "half", 1)]);
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 0, "document": house_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Under `admins_only`, member sees the house code card as `available: true` on BOTH
    // `/me/layouts/home` AND `/me/layouts/home/inherited`!
    for uri in [ME_HOME, INHERITED_HOME] {
        let (status, resp) = call(&app, &ada.authorization, "GET", uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {resp}");
        let item = &resp["document"]["items"][0];
        assert_eq!(item["kind"], json!("card"), "{uri}: {item}");
        assert_eq!(item["card_scope"], json!("house"), "{uri}: {item}");
        assert_eq!(item["card_kind"], json!("code"), "{uri}: {item}");
        assert_eq!(item["available"], json!(true), "{uri}: {item}");
        assert!(item.get("unavailable_reason").is_none(), "{uri}: {item}");
    }

    // Member cannot newly place the UNPLACED house code card under `admins_only`.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![card_spot("cc_unplaced", &unplaced_house_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // Member CAN save her first personal Home layout preserving the inherited house code card.
    let (status, saved) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": house_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["document"]["items"][0]["available"], json!(true));

    // Switch to `all_users` -> emits `layout.policy_changed` with `code_cards_policy: "all_users"`.
    let (status, body) = call(
        &app,
        &admin,
        "PUT",
        CARDS_POLICY,
        Some(json!({ "code_cards_policy": "all_users" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ev = next_event(&mut events, "layout.policy_changed").await;
    assert_eq!(
        ev,
        json!({ "mode": "house_default", "code_cards_policy": "all_users" })
    );

    // Member can now author and place a personal code card.
    let (status, ada_code) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(code_create_body("Ada Synth Meter", &["library.stats"])),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ada_code}");
    let ada_code_id = ada_code["id"].as_str().expect("id").to_owned();

    let ada_two_cards = board_doc_with_cards(vec![
        card_spot("cc_house", &placed_house_id, "half", 1),
        card_spot("cc_ada", &ada_code_id, "half", 1),
    ]);
    let (status, saved) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 1, "document": ada_two_cards })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["document"]["items"][1]["available"], json!(true));

    // Switch back to `admins_only`:
    // - Ada's personal code card resolves `available: false, unavailable_reason: "policy_off"`.
    // - The house code card stays `available: true`.
    // - Ada cannot edit her personal code card (`403`), yet CAN still save unrelated changes on Home!
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        CARDS_POLICY,
        Some(json!({ "code_cards_policy": "admins_only" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _ = next_event(&mut events, "layout.policy_changed").await;

    let (_, ada_view) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_view["document"]["items"][0]["available"], json!(true));
    assert_eq!(ada_view["document"]["items"][1]["available"], json!(false));
    assert_eq!(
        ada_view["document"]["items"][1]["unavailable_reason"],
        json!("policy_off")
    );

    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{CARDS}/{ada_code_id}"),
        Some(json!({
            "expected_revision": 1,
            "title": "Blocked edit",
            "stock": "plain",
            "default_width": "half",
            "default_rows": 1,
            "definition": code_def("Blocked edit", &["library.stats"], "nope"),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // Unrelated layout save (toggling show_year_in_review while keeping existing card spots) succeeds.
    let mut unrelated = ada_two_cards;
    unrelated["show_year_in_review"] = json!(false);
    let (status, saved_unrelated) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 2, "document": unrelated })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved_unrelated}");
    assert_eq!(saved_unrelated["revision"], json!(3));

    // Switch to `off`: ALL code cards (including house) resolve `policy_off` on BOTH home and inherited,
    // and admin cannot create new code cards.
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        CARDS_POLICY,
        Some(json!({ "code_cards_policy": "off" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ev_off = next_event(&mut events, "layout.policy_changed").await;
    assert_eq!(ev_off["code_cards_policy"], json!("off"));

    for uri in [ME_HOME, INHERITED_HOME] {
        let (_, view) = call(&app, &ada.authorization, "GET", uri, None).await;
        for item in view["document"]["items"].as_array().expect("items") {
            assert_eq!(item["available"], json!(false), "{uri}: {item}");
            assert_eq!(
                item["unavailable_reason"],
                json!("policy_off"),
                "{uri}: {item}"
            );
        }
    }
    let (status, err) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(code_create_body("Blocked Under Off", &["library.stats"])),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // Verify `csp_enforced` tracks SecuritySettings.content_security_policy (`report_only` -> true, `off` -> false).
    let (status, mut sec) = call(&app, &admin, "GET", SECURITY, None).await;
    assert_eq!(status, StatusCode::OK, "{sec}");
    sec["content_security_policy"] = json!("report_only");
    let (status, body) = call(&app, &admin, "PUT", SECURITY, Some(sec.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, home_ro) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(home_ro["csp_enforced"], json!(true));

    sec["content_security_policy"] = json!("off");
    let (status, body) = call(&app, &admin, "PUT", SECURITY, Some(sec)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, home_csp_off) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(home_csp_off["csp_enforced"], json!(false));

    app.stop().await;
}

#[tokio::test]
async fn house_scope_privacy_clone_usage_and_export_import() {
    let app = TestApp::start("cards-privacy-usage-export").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;

    // Enable `all_users` so both admin and member can create code cards for usage counting.
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        CARDS_POLICY,
        Some(json!({ "code_cards_policy": "all_users" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 1. Personal cards cannot be placed on the shared house layout.
    let (status, admin_personal) = call(
        &app,
        &admin,
        "POST",
        CARDS,
        Some(code_create_body("Admin Personal Code", &["library.stats"])),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{admin_personal}");
    let admin_personal_id = admin_personal["id"].as_str().expect("id").to_owned();

    let (status, err) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![card_spot("cc_priv", &admin_personal_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("PRIVATE_WIDGET_NOT_SHARED"));

    // 2. House cards refuse personal-only `smart_playlists.*` reads/sources on create and clone-to-house.
    let (status, err) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(code_create_body("House Smart", &["smart_playlists.list"])),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("PRIVATE_WIDGET_NOT_SHARED"));

    let (status, smart_personal) = call(
        &app,
        &admin,
        "POST",
        CARDS,
        Some(json!({
            "kind": "visual",
            "title": "My Smart Mix",
            "stock": "plain",
            "default_width": "half",
            "default_rows": 1,
            "definition": {
                "kind": "visual",
                "version": 1,
                "sources": [{
                    "id": "sp",
                    "read": "smart_playlists.tracks",
                    "params": { "smart_playlist_id": "sp-secret-123" }
                }],
                "bands": [{
                    "id": "b1",
                    "ratio": "1",
                    "columns": [{ "blocks": [{ "id": "k1", "kind": "headline", "text": "Mix" }] }]
                }]
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{smart_personal}");
    let smart_personal_id = smart_personal["id"].as_str().expect("id").to_owned();
    assert_eq!(
        smart_personal["capabilities"]["uses_personal_sources"],
        json!(true)
    );

    let (status, err) = call(
        &app,
        &admin,
        "POST",
        &format!("{ADMIN_CARDS}/{smart_personal_id}/clone-to-house"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("PRIVATE_WIDGET_NOT_SHARED"));

    // 3. clone-to-house refuses another user's personal card with 404, succeeds on admin's own card.
    let (status, ada_vis) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_create_body("Ada Visual")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ada_vis}");
    let ada_vis_id = ada_vis["id"].as_str().expect("id").to_owned();

    let (status, err) = call(
        &app,
        &admin,
        "POST",
        &format!("{ADMIN_CARDS}/{ada_vis_id}/clone-to-house"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{err}");

    let (status, cloned_house) = call(
        &app,
        &admin,
        "POST",
        &format!("{ADMIN_CARDS}/{admin_personal_id}/clone-to-house"),
        Some(json!({ "title": "House Promoted Code" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{cloned_house}");
    assert_eq!(cloned_house["scope"], json!("house"));
    assert_eq!(cloned_house["source_kind"], json!("house_copy"));
    assert_eq!(cloned_house["title"], json!("House Promoted Code"));
    let cloned_house_id = cloned_house["id"].as_str().expect("id").to_owned();

    // 4. Export & import round-trip for `.dncard.html` and `.dncard.json` (sanitizing local IDs).
    let (status, exported_vis) = call(
        &app,
        &admin,
        "GET",
        &format!("{CARDS}/{smart_personal_id}/export"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exported_vis}");
    assert!(
        exported_vis["filename"]
            .as_str()
            .expect("filename")
            .ends_with(".dncard.json"),
        "{exported_vis}"
    );
    let vis_content = exported_vis["content"].as_str().expect("content");
    assert!(
        !vis_content.contains("sp-secret-123"),
        "local smart_playlist_id must be stripped from portable export: {vis_content}"
    );
    assert!(!vis_content.contains("owner_user_id"), "{vis_content}");

    let (status, imported_vis) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/import"),
        Some(json!({ "content": vis_content })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{imported_vis}");
    assert_eq!(imported_vis["kind"], json!("visual"));
    assert_eq!(imported_vis["source_kind"], json!("imported"));
    assert_eq!(imported_vis["title"], json!("My Smart Mix"));

    let (status, exported_code) = call(
        &app,
        &admin,
        "GET",
        &format!("{CARDS}/{admin_personal_id}/export"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exported_code}");
    assert!(
        exported_code["filename"]
            .as_str()
            .expect("filename")
            .ends_with(".dncard.html"),
        "{exported_code}"
    );
    let code_content = exported_code["content"].as_str().expect("content");
    let (status, imported_code) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/import"),
        Some(json!({ "content": code_content })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{imported_code}");
    assert_eq!(imported_code["kind"], json!("code"));
    assert_eq!(imported_code["source_kind"], json!("imported"));
    let ada_code_id = imported_code["id"].as_str().expect("id").to_owned();

    // 5. Usage endpoint counts code spots across admin Homes, member Homes, and house layouts + card totals.
    // Also create one house visual card to verify non-zero house_visual_cards.
    let (status, _) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(visual_create_body("House Vis")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Place 1 house code spot on shared house layout, 2 code spots on admin Home, 1 code spot on Ada Home.
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![card_spot("cc_h1", &cloned_house_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![
                card_spot("cc_a1", &admin_personal_id, "half", 1),
                card_spot("cc_a2", &cloned_house_id, "half", 1),
            ])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![card_spot("cc_m1", &ada_code_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, usage) = call(&app, &admin, "GET", CARDS_USAGE, None).await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(
        usage,
        json!({
            "code_spots_admin_homes": 2,
            "code_spots_member_homes": 1,
            "code_spots_house": 1,
            "personal_visual_cards": 3,
            "personal_code_cards": 2,
            "house_visual_cards": 1,
            "house_code_cards": 1,
        })
    );

    // 6. House card `updated_by_user_id` is visible to admins and omitted for non-admins
    // on both summary and detail responses.
    let (status, admin_house_list) =
        call(&app, &admin, "GET", &format!("{CARDS}?scope=house"), None).await;
    assert_eq!(status, StatusCode::OK, "{admin_house_list}");
    assert!(
        admin_house_list["items"]
            .as_array()
            .expect("items")
            .iter()
            .all(|item| item["updated_by_user_id"].is_string()),
        "admin sees updated_by_user_id on house card summaries: {admin_house_list}"
    );
    let (status, admin_house_detail) = call(
        &app,
        &admin,
        "GET",
        &format!("{CARDS}/{cloned_house_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{admin_house_detail}");
    assert!(admin_house_detail["updated_by_user_id"].is_string());

    let (status, member_house_list) = call(
        &app,
        &ada.authorization,
        "GET",
        &format!("{CARDS}?scope=house"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{member_house_list}");
    assert!(
        member_house_list["items"]
            .as_array()
            .expect("items")
            .iter()
            .all(|item| item.get("updated_by_user_id").is_none()),
        "member must not see updated_by_user_id on house card summaries: {member_house_list}"
    );
    let (status, member_house_detail) = call(
        &app,
        &ada.authorization,
        "GET",
        &format!("{CARDS}/{cloned_house_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{member_house_detail}");
    assert!(member_house_detail.get("updated_by_user_id").is_none());

    app.stop().await;
}

#[tokio::test]
async fn placed_card_stock_and_size_narrowing_never_bricks_layout_saves() {
    let app = TestApp::start("cards-stock-narrow-prior").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;
    let mut events = app.state().events.subscribe(&ada.user_id);

    // 1. Forged `source_kind` values (`imported` / `house_copy`) are refused on create.
    for forged in ["imported", "house_copy"] {
        let mut payload = visual_create_body("Forged source");
        payload["source_kind"] = json!(forged);
        let (status, err) = call(&app, &ada.authorization, "POST", CARDS, Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "forged {forged}: {err}");
    }

    // 2. Paper code card omitting manifest `sizes` defaults cleanly to half + three_quarter.
    let paper_no_sizes_html = r#"<!doctype html>
<html>
<head>
<script type="application/json" id="dn-card">
{"api": 1, "name": "Paper Note", "reads": ["library.stats"]}
</script>
</head>
<body><main>Note</main></body>
</html>"#;
    let (status, paper_code) = call(
        &app,
        &admin,
        "POST",
        CARDS,
        Some(json!({
            "kind": "code",
            "title": "Paper Note",
            "stock": "paper",
            "default_width": "half",
            "default_rows": 1,
            "definition": { "kind": "code", "html": paper_no_sizes_html }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{paper_code}");
    assert_eq!(
        paper_code["capabilities"]["sizes"],
        json!(["half", "three_quarter"])
    );

    // Default width / rows outside declared manifest sizes / rows are rejected with the exact field.
    let (status, err) = call(
        &app,
        &admin,
        "POST",
        CARDS,
        Some(json!({
            "kind": "code",
            "title": "Bad Default Width",
            "stock": "paper",
            "default_width": "quarter",
            "default_rows": 1,
            "definition": { "kind": "code", "html": paper_no_sizes_html }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_CARD"));
    assert_eq!(err["error"]["details"]["field"], json!("default_width"));

    let (status, err) = call(
        &app,
        &admin,
        "POST",
        CARDS,
        Some(json!({
            "kind": "code",
            "title": "Bad Default Rows",
            "stock": "paper",
            "default_width": "half",
            "default_rows": 2,
            "definition": { "kind": "code", "html": paper_no_sizes_html }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_CARD"));
    assert_eq!(err["error"]["details"]["field"], json!("default_rows"));

    // Placing a card at an undeclared width or row height is rejected on new spots.
    let paper_code_id = paper_code["id"].as_str().expect("id").to_owned();
    for (label, width, rows) in [
        ("undeclared width quarter", "quarter", 1),
        ("undeclared row height 2", "half", 2),
    ] {
        let (status, err) = call(
            &app,
            &admin,
            "PUT",
            ME_HOME,
            Some(json!({
                "expected_revision": 0,
                "document": board_doc_with_cards(vec![card_spot("cc_bad", &paper_code_id, width, rows)])
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {err}");
        assert_eq!(
            err["error"]["code"],
            json!("INVALID_LAYOUT"),
            "{label}: {err}"
        );
    }

    // 3. M1 regression: place a plain house card at `full` width, edit its stock to `paper`,
    // then save unrelated changes on BOTH the shared house layout and a `house_default` member's
    // first personal save (`expected_revision == 0`).
    let (status, house_card) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(visual_create_body("Wide Banner")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{house_card}");
    let house_card_id = house_card["id"].as_str().expect("id").to_owned();

    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        PERSONALIZATION,
        Some(json!({ "mode": "house_default" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let full_spot_doc = board_doc_with_cards(vec![card_spot("cc_wide", &house_card_id, "full", 1)]);
    let (status, saved_house) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 0, "document": full_spot_doc })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved_house}");
    assert_eq!(saved_house["revision"], json!(1));
    let ev1 = next_event(&mut events, "layout.shared_changed").await;
    assert_eq!(ev1["revision"], json!(1));

    // Narrow the placed house card from `plain` to `paper` (now disallows `full` for new spots).
    let (status, narrowed) = call(
        &app,
        &admin,
        "PUT",
        &format!("{ADMIN_CARDS}/{house_card_id}"),
        Some(json!({
            "expected_revision": 1,
            "title": "Wide Banner",
            "description": "Now on paper stock",
            "stock": "paper",
            "default_width": "half",
            "default_rows": 1,
            "definition": visual_def("Wide Banner"),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{narrowed}");

    // Unrelated edit on the shared house layout keeps the untouched `full` spot and succeeds.
    let mut house_unrelated = full_spot_doc.clone();
    house_unrelated["show_year_in_review"] = json!(false);
    let (status, saved_house_v2) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({ "expected_revision": 1, "document": house_unrelated })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "unrelated house layout save must not be bricked by stock narrowing: {saved_house_v2}"
    );
    assert_eq!(saved_house_v2["revision"], json!(2));
    let ev2 = next_event(&mut events, "layout.shared_changed").await;
    assert_eq!(ev2["revision"], json!(2));

    // Member's first personal save (`expected_revision: 0`) inheriting that house layout also succeeds.
    let mut member_first = house_unrelated.clone();
    member_first["show_year_in_review"] = json!(true);
    let (status, saved_ada) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({ "expected_revision": 0, "document": member_first })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "member's first save inheriting narrowed full-width spot must succeed: {saved_ada}"
    );
    assert_eq!(saved_ada["revision"], json!(1));

    // Adding a NEW spot of that paper card at `full` width is still refused.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 1,
            "document": board_doc_with_cards(vec![
                card_spot("cc_wide", &house_card_id, "full", 1),
                card_spot("cc_wide_second", &house_card_id, "full", 1),
            ])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_LAYOUT"));

    // 4. Deleting a house card that is placed ONLY on a member's personal layout (not on the
    // shared house layout) still emits `layout.shared_changed` for that page so open tabs refresh.
    let (status, personal_only_house_card) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(visual_create_body("Personal-Placed House Card")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{personal_only_house_card}");
    let personal_only_id = personal_only_house_card["id"]
        .as_str()
        .expect("id")
        .to_owned();

    let (status, _) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 1,
            "document": board_doc_with_cards(vec![card_spot("cc_personal_only", &personal_only_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call(
        &app,
        &admin,
        "DELETE",
        &format!("{ADMIN_CARDS}/{personal_only_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let ev_after_delete = next_event(&mut events, "layout.shared_changed").await;
    assert_eq!(ev_after_delete["page"], json!("home"));
    assert_eq!(ev_after_delete["revision"], json!(2));

    let (_, ada_after) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    assert_eq!(ada_after["revision"], json!(3));
    assert_eq!(ada_after["document"]["items"], json!([]));

    app.stop().await;
}

fn visual_with_custom_code_def(title: &str, reads: &[&str]) -> Value {
    json!({
        "kind": "visual",
        "version": 1,
        "sources": [
            {
                "id": "recent",
                "read": "listening.recent",
                "params": { "limit": 4 }
            }
        ],
        "bands": [
            {
                "id": "b1",
                "ratio": "1",
                "columns": [
                    {
                        "blocks": [
                            { "id": "h1", "kind": "headline", "text": title },
                            {
                                "id": "c1",
                                "kind": "custom",
                                "code": {
                                    "html": format!("<div>{title}</div>"),
                                    "height": 120,
                                    "reads": reads,
                                    "does": ["play"],
                                    "storage": true,
                                    "feeds": ["living-room-amp"]
                                }
                            }
                        ]
                    }
                ]
            }
        ]
    })
}

fn visual_custom_create_body(title: &str, reads: &[&str]) -> Value {
    json!({
        "kind": "visual",
        "title": title,
        "description": "Studio card with custom block",
        "stock": "plain",
        "default_width": "half",
        "default_rows": 1,
        "definition": visual_with_custom_code_def(title, reads),
    })
}

#[tokio::test]
async fn visual_custom_code_blocks_enforce_policy_board_caps_and_usage() {
    let app = TestApp::start("cards-visual-custom-blocks").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;

    // 1. Under default `admins_only`, member cannot create, import, or add custom code to a visual card.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_custom_create_body(
            "Member Custom Block",
            &["player.now"],
        )),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // Member can create a pure visual card, then trying to update it with a custom block is refused.
    let (status, ada_pure) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_create_body("Ada Pure Visual")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ada_pure}");
    assert_eq!(ada_pure["capabilities"]["has_custom_code"], json!(false));
    let ada_pure_id = ada_pure["id"].as_str().expect("id").to_owned();

    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{CARDS}/{ada_pure_id}"),
        Some(json!({
            "expected_revision": 1,
            "title": "Ada Pure Visual",
            "description": "Adding custom block",
            "stock": "plain",
            "default_width": "half",
            "default_rows": 1,
            "definition": visual_with_custom_code_def("Ada Pure Visual", &["player.now"]),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // Admin creates a house visual card with custom block; capabilities roll up cleanly.
    let (status, house_custom) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(visual_custom_create_body(
            "House Studio Code",
            &["player.now"],
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{house_custom}");
    assert_eq!(house_custom["capabilities"]["has_custom_code"], json!(true));
    assert_eq!(house_custom["capabilities"]["storage"], json!(true));
    assert_eq!(
        house_custom["capabilities"]["reads"],
        json!(["listening.recent", "player.now"])
    );
    assert_eq!(house_custom["capabilities"]["does"], json!(["play"]));
    assert_eq!(
        house_custom["capabilities"]["feeds"],
        json!(["living-room-amp"])
    );
    let house_custom_id = house_custom["id"].as_str().expect("id").to_owned();

    // House visual card with custom block declaring `smart_playlists.*` is refused as personal-only.
    let (status, err) = call(
        &app,
        &admin,
        "POST",
        ADMIN_CARDS,
        Some(visual_custom_create_body(
            "House Personal Smart",
            &["smart_playlists.list"],
        )),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("PRIVATE_WIDGET_NOT_SHARED"));

    // Member cannot duplicate a house visual card containing a custom block under `admins_only`.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/{house_custom_id}/duplicate"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // Export house visual card with custom block; member cannot import it under `admins_only`.
    let (status, exported) = call(
        &app,
        &ada.authorization,
        "GET",
        &format!("{CARDS}/{house_custom_id}/export"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    let portable_json = exported["content"].as_str().expect("content").to_owned();

    let (status, err) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/import"),
        Some(json!({ "content": portable_json })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    // 2. Switch policy to `all_users`: member can create, import, and duplicate visual cards with custom blocks.
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        CARDS_POLICY,
        Some(json!({ "code_cards_policy": "all_users" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, ada_custom) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_custom_create_body(
            "Ada Custom Studio",
            &["player.now"],
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ada_custom}");
    assert_eq!(ada_custom["capabilities"]["has_custom_code"], json!(true));
    let ada_custom_id = ada_custom["id"].as_str().expect("id").to_owned();

    let (status, imported_custom) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/import"),
        Some(json!({ "content": portable_json })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{imported_custom}");
    assert_eq!(
        imported_custom["capabilities"]["has_custom_code"],
        json!(true)
    );

    let (status, duplicated_custom) = call(
        &app,
        &ada.authorization,
        "POST",
        &format!("{CARDS}/{house_custom_id}/duplicate"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{duplicated_custom}");
    assert_eq!(
        duplicated_custom["capabilities"]["has_custom_code"],
        json!(true)
    );

    // 3. Board cap (`MAX_CODE_CARDS_PER_BOARD = 4`) counts visual cards with custom blocks together with Code Cards.
    let (status, ada_code) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(code_create_body("Ada Full Code", &["library.stats"])),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ada_code}");
    let ada_code_id = ada_code["id"].as_str().expect("id").to_owned();

    // 4 combined code spots + 1 pure visual spot succeeds; adding a 5th code spot (visual custom) fails.
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![
                card_spot("s1", &ada_code_id, "half", 1),
                card_spot("s2", &ada_custom_id, "half", 1),
                card_spot("s3", &ada_custom_id, "half", 1),
                card_spot("s4", &ada_custom_id, "half", 1),
                card_spot("s5", &house_custom_id, "half", 1),
            ])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_LAYOUT"));

    // Placing 1 pure visual + 1 personal visual-custom + 1 house visual-custom succeeds.
    let (status, saved_ada_home) = call(
        &app,
        &ada.authorization,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![
                card_spot("pure_1", &ada_pure_id, "half", 1),
                card_spot("custom_personal_1", &ada_custom_id, "half", 1),
                card_spot("custom_house_1", &house_custom_id, "half", 1),
            ])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved_ada_home}");

    // Admin places house visual-custom on shared layout and personal layout; 5th spot on shared fails.
    let (status, err) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![
                card_spot("h1", &house_custom_id, "half", 1),
                card_spot("h2", &house_custom_id, "half", 1),
                card_spot("h3", &house_custom_id, "half", 1),
                card_spot("h4", &house_custom_id, "half", 1),
                card_spot("h5", &house_custom_id, "half", 1),
            ])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], json!("INVALID_LAYOUT"));

    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        ADMIN_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![card_spot("h1", &house_custom_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        ME_HOME,
        Some(json!({
            "expected_revision": 0,
            "document": board_doc_with_cards(vec![card_spot("a1", &house_custom_id, "half", 1)])
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Admin usage counts placed visual-with-custom-code spots in `code_spots_*`
    // while keeping card totals counted by `kind`.
    let (status, usage) = call(&app, &admin, "GET", CARDS_USAGE, None).await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["code_spots_admin_homes"], json!(1));
    assert_eq!(usage["code_spots_member_homes"], json!(2));
    assert_eq!(usage["code_spots_house"], json!(1));
    assert_eq!(usage["personal_visual_cards"], json!(4));
    assert_eq!(usage["personal_code_cards"], json!(1));
    assert_eq!(usage["house_visual_cards"], json!(1));
    assert_eq!(usage["house_code_cards"], json!(0));

    // 4. Switch policy back to `admins_only`: Ada's personal visual-custom spot gets `policy_off`,
    // while the house visual-custom spot and her pure visual spot remain available.
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        CARDS_POLICY,
        Some(json!({ "code_cards_policy": "admins_only" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, ada_view) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    let items = ada_view["document"]["items"].as_array().expect("items");
    let item_by_id = |id: &str| {
        items
            .iter()
            .find(|item| item["id"] == json!(id))
            .expect("item present")
    };
    assert_eq!(item_by_id("pure_1")["available"], json!(true));
    assert_eq!(item_by_id("custom_personal_1")["available"], json!(false));
    assert_eq!(
        item_by_id("custom_personal_1")["unavailable_reason"],
        json!("policy_off")
    );
    assert_eq!(item_by_id("custom_house_1")["available"], json!(true));

    // 5. Switch policy to `off`: both custom-code visual spots get `policy_off`, pure visual stays available.
    let (status, _) = call(
        &app,
        &admin,
        "PUT",
        CARDS_POLICY,
        Some(json!({ "code_cards_policy": "off" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, ada_off) = call(&app, &ada.authorization, "GET", ME_HOME, None).await;
    let off_items = ada_off["document"]["items"].as_array().expect("items");
    let off_by_id = |id: &str| {
        off_items
            .iter()
            .find(|item| item["id"] == json!(id))
            .expect("item present")
    };
    assert_eq!(off_by_id("pure_1")["available"], json!(true));
    assert_eq!(off_by_id("custom_personal_1")["available"], json!(false));
    assert_eq!(
        off_by_id("custom_personal_1")["unavailable_reason"],
        json!("policy_off")
    );
    assert_eq!(off_by_id("custom_house_1")["available"], json!(false));
    assert_eq!(
        off_by_id("custom_house_1")["unavailable_reason"],
        json!("policy_off")
    );

    // Under `off`, admin cannot create, house-create, or clone-to-house a visual card with custom block.
    for (label, uri, body) in [
        (
            "admin personal create",
            CARDS.to_owned(),
            visual_custom_create_body("Blocked Admin Personal", &["player.now"]),
        ),
        (
            "admin house create",
            ADMIN_CARDS.to_owned(),
            visual_custom_create_body("Blocked Admin House", &["player.now"]),
        ),
        (
            "admin clone-to-house",
            format!("{ADMIN_CARDS}/{house_custom_id}/clone-to-house"),
            json!({ "title": "Blocked Clone" }),
        ),
    ] {
        let (status, err) = call(&app, &admin, "POST", &uri, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}: {err}");
        assert_eq!(
            err["error"]["code"],
            json!("CODE_CARDS_FORBIDDEN"),
            "{label}: {err}"
        );
    }

    // Pure visual cards are STILL allowed under `off` for both admin and member.
    let (status, pure_under_off) = call(
        &app,
        &ada.authorization,
        "POST",
        CARDS,
        Some(visual_create_body("Pure Still Works Under Off")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{pure_under_off}");

    // Keeping a custom block on update fails under `off`, while stripping custom blocks out succeeds!
    let (status, err) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{CARDS}/{ada_custom_id}"),
        Some(json!({
            "expected_revision": 1,
            "title": "Still Has Custom",
            "description": "",
            "stock": "plain",
            "default_width": "half",
            "default_rows": 1,
            "definition": visual_with_custom_code_def("Still Has Custom", &["player.now"]),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"]["code"], json!("CODE_CARDS_FORBIDDEN"));

    let (status, stripped) = call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("{CARDS}/{ada_custom_id}"),
        Some(json!({
            "expected_revision": 1,
            "title": "Stripped To Pure Visual",
            "description": "",
            "stock": "plain",
            "default_width": "half",
            "default_rows": 1,
            "definition": visual_def("Stripped To Pure Visual"),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stripped}");
    assert_eq!(stripped["capabilities"]["has_custom_code"], json!(false));

    app.stop().await;
}
