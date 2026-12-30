//! Integration tests for admin-configured named read-only external card feeds
//! (`/api/v3/admin/card-feeds*`, `/api/v3/custom-cards/feeds`, and
//! `/api/v3/custom-cards/feeds/{slug}/data`).
//!
//! Pins CRUD, secret header encryption at rest (`v3:`) and mask-means-keep,
//! `used_by_cards` counts, SSRF and redirect-policy refusals, 256 KiB cap,
//! 5 s timeout, RSS 2.0 / Atom 1.0 sanitization, singleflight coalescing,
//! cache invalidation on update, and `allow_members = 0` uniform 404 hiding.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::common::TestApp;

const ADMIN_FEEDS: &str = "/api/v3/admin/card-feeds";
const TEST_FEED: &str = "/api/v3/admin/card-feeds/test";
const VIEWER_FEEDS: &str = "/api/v3/custom-cards/feeds";
const CUSTOM_CARDS_SETTINGS: &str = "/api/v3/settings/custom-cards";

#[derive(Clone)]
struct MockState {
    hits: Arc<AtomicUsize>,
    hits_500: Arc<AtomicUsize>,
    other_hits: Arc<AtomicUsize>,
    last_token: Arc<std::sync::Mutex<Option<String>>>,
    other_port: u16,
    coalesce_release: Arc<std::sync::Mutex<Option<tokio::sync::watch::Receiver<bool>>>>,
}

async fn start_mock_upstream() -> (
    u16,
    MockState,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
) {
    let second_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_port = second_listener.local_addr().unwrap().port();
    let other_hits = Arc::new(AtomicUsize::new(0));
    let other_hits_srv = Arc::clone(&other_hits);
    let other_router = Router::new().route(
        "/leak",
        get(move || {
            let hits = Arc::clone(&other_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, r#"{"leaked":true}"#)
            }
        }),
    );
    let other_handle = tokio::spawn(async move {
        let _ = axum::serve(second_listener, other_router).await;
    });

    let state = MockState {
        hits: Arc::new(AtomicUsize::new(0)),
        hits_500: Arc::new(AtomicUsize::new(0)),
        other_hits,
        last_token: Arc::new(std::sync::Mutex::new(None)),
        other_port,
        coalesce_release: Arc::new(std::sync::Mutex::new(None)),
    };

    let router = Router::new()
        .route(
            "/json",
            get(
                |State(st): State<MockState>, headers: HeaderMap| async move {
                    let n = st.hits.fetch_add(1, Ordering::SeqCst) + 1;
                    let token = headers
                        .get("x-feed-token")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    *st.last_token.lock().unwrap() = token;
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({ "ok": true, "hit": n, "items": ["a", "b"] }).to_string(),
                    )
                },
            ),
        )
        .route(
            "/@artist.json",
            get(
                |State(st): State<MockState>, headers: HeaderMap| async move {
                    let n = st.hits.fetch_add(1, Ordering::SeqCst) + 1;
                    let token = headers
                        .get("x-feed-token")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    *st.last_token.lock().unwrap() = token;
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({ "ok": true, "hit": n, "path": "@artist" }).to_string(),
                    )
                },
            ),
        )
        .route(
            "/slow-coalesce",
            get(|State(st): State<MockState>| async move {
                let n = st.hits.fetch_add(1, Ordering::SeqCst) + 1;
                let release = st.coalesce_release.lock().unwrap().take();
                if let Some(mut release) = release {
                    let _ = tokio::time::timeout(
                        crate::common::PATIENCE,
                        release.wait_for(|done| *done),
                    )
                    .await;
                }
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({ "coalesced_hit": n }).to_string(),
                )
            }),
        )
        .route(
            "/same-host-redir",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, HeaderValue::from_static("/json"))],
                )
            }),
        )
        .route(
            "/cross-host-redir",
            get(|State(st): State<MockState>| async move {
                let target = format!("http://127.0.0.1:{}/leak", st.other_port);
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, HeaderValue::from_str(&target).unwrap())],
                )
            }),
        )
        .route(
            "/metadata-redir",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(
                        header::LOCATION,
                        HeaderValue::from_static("http://169.254.169.254/latest/meta-data/"),
                    )],
                )
            }),
        )
        .route(
            "/mb-redir",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(
                        header::LOCATION,
                        HeaderValue::from_static("https://musicbrainz.org/ws/2/artist/abc"),
                    )],
                )
            }),
        )
        .route(
            "/caa-redir",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(
                        header::LOCATION,
                        HeaderValue::from_static("https://coverartarchive.org/release/abc"),
                    )],
                )
            }),
        )
        .route(
            "/hop/{n}",
            get(|axum::extract::Path(n): axum::extract::Path<u32>| async move {
                if n > 0 {
                    let next = format!("/hop/{}", n - 1);
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, HeaderValue::from_str(&next).unwrap())],
                    )
                        .into_response()
                } else {
                    (StatusCode::OK, r#"{"done":true}"#).into_response()
                }
            }),
        )
        .route(
            "/huge",
            get(|| async {
                let pad = "a".repeat(300 * 1024);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    format!(r#"{{"pad":"{pad}"}}"#),
                )
            }),
        )
        .route(
            "/deep-json",
            get(|| async {
                let open: String = (0..40).map(|_| '[').collect();
                let close: String = (0..40).map(|_| ']').collect();
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    format!("{open}1{close}"),
                )
            }),
        )
        .route(
            "/bad-json",
            get(|| async { (StatusCode::OK, "{not valid json") }),
        )
        .route(
            "/upstream-500",
            get(|State(st): State<MockState>| async move {
                st.hits_500.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "secret upstream stacktrace",
                )
            }),
        )
        .route(
            "/rss",
            get(|| async {
                let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
                <rss version="2.0">
                  <channel>
                    <title><b>Crate</b> &amp; Wax</title>
                    <item>
                      <title>Limited &lt;script&gt;alert(1)&lt;/script&gt; LP</title>
                      <link>https://pressings.example/lp-1</link>
                      <pubDate>Tue, 15 Nov 2024 12:00:00 GMT</pubDate>
                      <description><![CDATA[<p>Fresh <b>wax</b><script>steal()</script><iframe src="https://evil.example">bad</iframe></p>]]></description>
                      <enclosure url="https://cdn.pressings.example/1.jpg" type="image/jpeg" />
                    </item>
                    <item>
                      <title>Bad Scheme</title>
                      <link>javascript:alert(1)</link>
                      <description>Safe text</description>
                      <enclosure url="http://insecure.example/2.jpg" type="image/jpeg" />
                    </item>
                  </channel>
                </rss>"#;
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/rss+xml")],
                    xml,
                )
            }),
        )
        .route(
            "/atom",
            get(|| async {
                let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
                <feed xmlns="http://www.w3.org/2005/Atom">
                  <title>Label Releases</title>
                  <entry>
                    <title>New Tape</title>
                    <link rel="alternate" href="https://label.example/tape-1" />
                    <updated>2025-02-01T10:20:30Z</updated>
                    <summary>&lt;div&gt;Cassette &lt;script&gt;x()&lt;/script&gt; edition&lt;/div&gt;</summary>
                    <link rel="enclosure" type="image/png" href="https://label.example/tape.png" />
                  </entry>
                </feed>"#;
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/atom+xml")],
                    xml,
                )
            }),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let main_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    (port, state, main_handle, other_handle)
}

#[tokio::test]
async fn crud_secret_encryption_mask_keep_and_used_by_cards() {
    let app = TestApp::start("card-feeds-crud").await;
    let admin = app.login_admin().await;
    let member = app.login_user("member-feeds").await;
    let (port, mock, h1, h2) = start_mock_upstream().await;

    let secret = "super-secret-feed-token-987654";
    let feed_url = format!("http://127.0.0.1:{port}/json");

    // Member cannot access admin feed endpoints
    let (status, _) = app
        .call(
            "GET",
            ADMIN_FEEDS,
            &[("authorization", &member.authorization)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Create feed with secret header
    let (status, created) = app
        .call(
            "POST",
            ADMIN_FEEDS,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "vinyl-json",
                "description": "Local vinyl feed",
                "url": feed_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": secret,
                "cache_ttl_seconds": 120,
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "created={created}");
    assert_eq!(created["slug"], "vinyl-json");
    assert_eq!(created["has_secret_header"], true);
    assert_eq!(created["header_value_masked"], "********");
    assert!(!created.to_string().contains(secret));

    // Verify ciphertext in SQLite starts with `v3:` and never stores plaintext
    let stored_ct: String = app
        .state()
        .library
        .db
        .read("verify ciphertext", |conn| {
            conn.query_row(
                "SELECT header_value_ciphertext FROM app_card_feeds WHERE slug = 'vinyl-json'",
                [],
                |row| row.get(0),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .await
        .unwrap();
    assert!(stored_ct.starts_with("v3:"), "ciphertext={stored_ct}");
    assert!(!stored_ct.contains(secret));

    // Duplicate slug -> 409
    let (status, _) = app
        .call(
            "POST",
            ADMIN_FEEDS,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "vinyl-json",
                "url": feed_url,
                "format": "json",
                "allow_lan": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // PUT with mask sentinel keeps stored secret intact
    let (status, updated) = app
        .call(
            "PUT",
            &format!("{ADMIN_FEEDS}/vinyl-json"),
            &[("authorization", &admin)],
            Some(json!({
                "description": "Updated description",
                "url": feed_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": "********",
                "cache_ttl_seconds": 180,
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "updated={updated}");
    assert_eq!(updated["has_secret_header"], true);
    assert_eq!(updated["header_value_masked"], "********");
    assert!(!updated.to_string().contains(secret));

    // Sending the mask with a different header_name must be rejected on both PUT and test
    let (status, bad_put) = app
        .call(
            "PUT",
            &format!("{ADMIN_FEEDS}/vinyl-json"),
            &[("authorization", &admin)],
            Some(json!({
                "description": "Renamed header with mask",
                "url": feed_url,
                "format": "json",
                "header_name": "Authorization",
                "header_value": "********",
                "cache_ttl_seconds": 180,
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad_put={bad_put}");
    assert_eq!(bad_put["error"]["code"], "INVALID_FEED");

    let (status, bad_test) = app
        .call(
            "POST",
            TEST_FEED,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "vinyl-json",
                "url": feed_url,
                "format": "json",
                "header_name": "Authorization",
                "header_value": "********",
                "allow_lan": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad_test={bad_test}");
    assert_eq!(bad_test["error"]["code"], "INVALID_FEED");

    // Test probe with slug + mask uses stored secret without echoing it
    let (status, test_res) = app
        .call(
            "POST",
            TEST_FEED,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "vinyl-json",
                "url": feed_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": "********",
                "allow_lan": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "test_res={test_res}");
    assert_eq!(test_res["ok"], true);
    assert_eq!(test_res["status_code"], 200);
    assert!(!test_res.to_string().contains(secret));
    assert_eq!(mock.last_token.lock().unwrap().as_deref(), Some(secret));

    // Save a Code Card referencing `vinyl-json` and verify `used_by_cards == 1`
    let card_html = r#"<!doctype html><script type="application/json" id="dn-card">{"api":1,"name":"Feed Card","feeds":["vinyl-json"],"sizes":["half"],"rows":[1]}</script><div>hi</div>"#;
    let (card_status, card_body) = app
        .call(
            "POST",
            "/api/v3/custom-cards",
            &[("authorization", &admin)],
            Some(json!({
                "kind": "code",
                "title": "Feed Card",
                "definition": { "kind": "code", "html": card_html }
            })),
        )
        .await;
    assert_eq!(card_status, StatusCode::CREATED, "card={card_body}");

    let (status, list) = app
        .call("GET", ADMIN_FEEDS, &[("authorization", &admin)], None)
        .await;
    assert_eq!(status, StatusCode::OK, "list={list}");
    assert_eq!(list["feeds"][0]["used_by_cards"], 1);
    assert!(!list.to_string().contains(secret));

    // Clearing header_name removes secret header
    let (status, cleared) = app
        .call(
            "PUT",
            &format!("{ADMIN_FEEDS}/vinyl-json"),
            &[("authorization", &admin)],
            Some(json!({
                "description": "No secret",
                "url": feed_url,
                "format": "json",
                "header_name": "",
                "header_value": "",
                "cache_ttl_seconds": 180,
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "cleared={cleared}");
    assert_eq!(cleared["has_secret_header"], false);
    assert_eq!(cleared["header_value_masked"], "");

    // Delete feed -> 204, second delete -> 404
    let (status, _, _) = app
        .raw(
            "DELETE",
            &format!("{ADMIN_FEEDS}/vinyl-json"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = app
        .raw(
            "DELETE",
            &format!("{ADMIN_FEEDS}/vinyl-json"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    h1.abort();
    h2.abort();
}

#[tokio::test]
async fn ssrf_redirects_body_cap_timeout_and_rss_sanitization() {
    let app = TestApp::start("card-feeds-ssrf").await;
    let admin = app.login_admin().await;
    let (port, mock, h1, h2) = start_mock_upstream().await;

    // Cloud metadata & always-blocked addresses refused even when allow_lan = true
    for blocked in [
        "http://169.254.169.254/latest/meta-data/",
        "http://100.100.100.200/latest/meta-data/",
        "http://[fd00:ec2::254]/latest/meta-data/",
        "http://0.0.0.0/feed",
        "http://[fe80::1]/feed",
        "http://[::ffff:169.254.169.254]/feed",
        "http://[2002:a9fe:a9fe::1]/feed",
        "http://[64:ff9b::169.254.169.254]/feed",
    ] {
        let (status, body) = app
            .call(
                "POST",
                TEST_FEED,
                &[("authorization", &admin)],
                Some(json!({
                    "url": blocked,
                    "format": "json",
                    "allow_lan": true
                })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{blocked}: {body}");
        assert_eq!(body["error"]["code"], "INVALID_FEED", "{blocked}: {body}");
    }

    // Loopback/LAN refused when allow_lan = false
    for private_url in [
        format!("http://127.0.0.1:{port}/json"),
        "http://192.168.1.50/feed.json".to_owned(),
    ] {
        let (status, body) = app
            .call(
                "POST",
                ADMIN_FEEDS,
                &[("authorization", &admin)],
                Some(json!({
                    "slug": "private-no-lan",
                    "url": private_url,
                    "format": "json",
                    "allow_lan": false
                })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{private_url}: {body}");
        assert_eq!(body["error"]["code"], "INVALID_FEED");
    }

    let create_feed = |slug: &'static str,
                       path: &'static str,
                       format: &'static str,
                       secret: Option<&'static str>| {
        let app = &app;
        let admin = admin.clone();
        async move {
            let mut payload = json!({
                "slug": slug,
                "url": format!("http://127.0.0.1:{port}{path}"),
                "format": format,
                "allow_lan": true,
                "allow_members": true
            });
            if let Some(tok) = secret {
                payload["header_name"] = json!("X-Feed-Token");
                payload["header_value"] = json!(tok);
            }
            let (status, body) = app
                .call(
                    "POST",
                    ADMIN_FEEDS,
                    &[("authorization", &admin)],
                    Some(payload),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{slug}: {body}");
        }
    };

    // Same-host redirect succeeds and preserves secret header
    create_feed("same-redir", "/same-host-redir", "json", Some("tok-same")).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/same-redir/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "same-redir: {body}");
    assert_eq!(body["format"], "json");
    assert_eq!(body["data"]["ok"], true);
    assert_eq!(mock.last_token.lock().unwrap().as_deref(), Some("tok-same"));

    // Cross-host redirect & metadata redirect refused with 502 fixed message, second server untouched
    create_feed(
        "cross-redir",
        "/cross-host-redir",
        "json",
        Some("tok-never-leak"),
    )
    .await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/cross-redir/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "cross-redir: {body}");
    assert_eq!(body["error"]["code"], "CARD_FEED_UNAVAILABLE");
    assert_eq!(
        body["error"]["message"],
        "The configured feed did not answer."
    );
    assert!(!body.to_string().contains("tok-never-leak"));
    assert_eq!(
        mock.other_hits.load(Ordering::SeqCst),
        0,
        "cross-host target must never be contacted"
    );

    create_feed("meta-redir", "/metadata-redir", "json", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/meta-redir/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "meta-redir: {body}");
    assert_eq!(body["error"]["code"], "CARD_FEED_UNAVAILABLE");

    // 4 redirect hops refused (> MAX_REDIRECT_HOPS = 3), 3 hops succeeds
    create_feed("too-many-hops", "/hop/4", "json", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/too-many-hops/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "hops=4: {body}");
    create_feed("three-hops", "/hop/3", "json", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/three-hops/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "hops=3: {body}");
    assert_eq!(body["data"]["done"], true);

    // 256 KiB cap -> 422 FEED_TOO_LARGE
    create_feed("huge-feed", "/huge", "json", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/huge-feed/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "huge: {body}");
    assert_eq!(body["error"]["code"], "FEED_TOO_LARGE");

    // Malformed & too-deep JSON -> 422 FEED_PARSE_ERROR
    create_feed("deep-feed", "/deep-json", "json", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/deep-feed/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "deep: {body}");
    assert_eq!(body["error"]["code"], "FEED_PARSE_ERROR");

    create_feed("bad-json", "/bad-json", "json", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/bad-json/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "bad-json: {body}");
    assert_eq!(body["error"]["code"], "FEED_PARSE_ERROR");

    // Upstream 500 -> 502 fixed message (never leaks upstream body) AND negatively cached
    create_feed("up-500", "/upstream-500", "json", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/up-500/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "up-500 #1: {body}");
    assert_eq!(body["error"]["code"], "CARD_FEED_UNAVAILABLE");
    assert!(!body.to_string().contains("secret upstream stacktrace"));
    assert_eq!(mock.hits_500.load(Ordering::SeqCst), 1);

    // Second sequential read hits negative cache -> upstream still contacted exactly once
    let (status2, body2) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/up-500/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status2, StatusCode::BAD_GATEWAY, "up-500 #2: {body2}");
    assert_eq!(body2["error"]["code"], "CARD_FEED_UNAVAILABLE");
    assert_eq!(
        mock.hits_500.load(Ordering::SeqCst),
        1,
        "failing upstream must be negatively cached across sequential reads"
    );

    // RSS 2.0 sanitization
    create_feed("rss-feed", "/rss", "rss", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/rss-feed/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "rss: {body}");
    assert_eq!(body["format"], "rss");
    assert_eq!(body["feed_title"], "Crate & Wax");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["title"], "Limited LP");
    assert_eq!(items[0]["link"], "https://pressings.example/lp-1");
    assert_eq!(items[0]["published"], "2024-11-15T12:00:00Z");
    assert_eq!(items[0]["summary"], "Fresh wax");
    assert_eq!(items[0]["image"], "https://cdn.pressings.example/1.jpg");
    assert!(items[1].get("link").is_none());
    assert!(items[1].get("image").is_none());

    // Atom 1.0 sanitization
    create_feed("atom-feed", "/atom", "rss", None).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/atom-feed/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "atom: {body}");
    assert_eq!(body["format"], "rss");
    assert_eq!(body["feed_title"], "Label Releases");
    assert_eq!(body["items"][0]["title"], "New Tape");
    assert_eq!(body["items"][0]["summary"], "Cassette edition");
    assert_eq!(body["items"][0]["image"], "https://label.example/tape.png");

    h1.abort();
    h2.abort();
}

#[tokio::test]
async fn singleflight_coalescing_cache_invalidation_and_member_visibility() {
    let app = TestApp::start("card-feeds-cache-vis").await;
    let admin = app.login_admin().await;
    let member = app.login_user("member-vis").await;
    let (port, mock, h1, h2) = start_mock_upstream().await;

    // Create one admin-only feed and one member-visible feed
    let (status, body) = app
        .call(
            "POST",
            ADMIN_FEEDS,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "admin-only",
                "description": "Private admin feed",
                "url": format!("http://127.0.0.1:{port}/json"),
                "format": "json",
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = app
        .call(
            "POST",
            ADMIN_FEEDS,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "shared-coalesce",
                "description": "Shared feed",
                "url": format!("http://127.0.0.1:{port}/slow-coalesce"),
                "format": "json",
                "cache_ttl_seconds": 300,
                "allow_lan": true,
                "allow_members": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Member listing hides admin-only feed and never includes URL or headers
    let (status, viewer_list) = app
        .call(
            "GET",
            VIEWER_FEEDS,
            &[("authorization", &member.authorization)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{viewer_list}");
    let feeds = viewer_list["feeds"].as_array().unwrap();
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0]["slug"], "shared-coalesce");
    assert!(feeds[0].get("url").is_none());
    assert!(feeds[0].get("header_name").is_none());

    // Member reading admin-only feed gets uniform 404 (same as unknown slug)
    let (status_hidden, _) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/admin-only/data"),
            &[("authorization", &member.authorization)],
            None,
        )
        .await;
    let (status_unknown, _) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/does-not-exist/data"),
            &[("authorization", &member.authorization)],
            None,
        )
        .await;
    assert_eq!(status_hidden, StatusCode::NOT_FOUND);
    assert_eq!(status_unknown, StatusCode::NOT_FOUND);

    // Admin CAN read admin-only feed
    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/admin-only/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Reset counter, then fire 6 concurrent reads of `shared-coalesce` -> 1 upstream GET.
    // Hold the leader on a latched release gate until all 5 followers join singleflight.
    mock.hits.store(0, Ordering::SeqCst);
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    *mock.coalesce_release.lock().unwrap() = Some(release_rx);
    let futs = (0..6).map(|_| {
        let auth = member.authorization.clone();
        let app = &app;
        async move {
            app.call(
                "GET",
                &format!("{VIEWER_FEEDS}/shared-coalesce/data"),
                &[("authorization", &auth)],
                None,
            )
            .await
        }
    });
    let releaser = async {
        tokio::time::timeout(
            crate::common::PATIENCE,
            app.state().wait_card_feed_waiters("shared-coalesce", 5),
        )
        .await
        .expect("all 5 followers joined singleflight");
        let _ = release_tx.send(true);
    };
    let (results, ()): (Vec<(StatusCode, Value)>, ()) =
        tokio::join!(futures_util::future::join_all(futs), releaser);
    for (st, val) in &results {
        assert_eq!(*st, StatusCode::OK, "{val}");
        assert_eq!(val["data"]["coalesced_hit"], 1);
    }
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);

    // Subsequent cached read still hits 0 upstream
    let (status, cached) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/shared-coalesce/data"),
            &[("authorization", &member.authorization)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cached}");
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);

    // Admin view now reports live in-memory telemetry (last_status 200, cache_age_seconds present)
    let (status, admin_list) = app
        .call("GET", ADMIN_FEEDS, &[("authorization", &admin)], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{admin_list}");
    let shared_view = admin_list["feeds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["slug"] == "shared-coalesce")
        .unwrap();
    assert_eq!(shared_view["last_status"], 200);
    assert!(shared_view["last_fetched_at"].as_i64().is_some());
    assert!(shared_view["cache_age_seconds"].as_u64().is_some());

    // PUT invalidates cache immediately
    let (status, _) = app
        .call(
            "PUT",
            &format!("{ADMIN_FEEDS}/shared-coalesce"),
            &[("authorization", &admin)],
            Some(json!({
                "description": "Shared feed v2",
                "url": format!("http://127.0.0.1:{port}/slow-coalesce"),
                "format": "json",
                "cache_ttl_seconds": 300,
                "allow_lan": true,
                "allow_members": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, refreshed) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/shared-coalesce/data"),
            &[("authorization", &member.authorization)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{refreshed}");
    assert_eq!(mock.hits.load(Ordering::SeqCst), 2);
    assert_eq!(refreshed["data"]["coalesced_hit"], 2);

    // Turning code_cards_policy off hides member feeds and answers uniform 404 on /data
    let (status, _) = app
        .call(
            "PUT",
            CUSTOM_CARDS_SETTINGS,
            &[("authorization", &admin)],
            Some(json!({ "code_cards_policy": "off", "allowed_plugin_card_routes": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, viewer_off) = app
        .call(
            "GET",
            VIEWER_FEEDS,
            &[("authorization", &member.authorization)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{viewer_off}");
    assert_eq!(viewer_off["feeds"].as_array().unwrap().len(), 0);

    // Policy off hides viewer feeds for admins too (admin management stays on /admin/card-feeds)
    let (status, admin_viewer_off) = app
        .call("GET", VIEWER_FEEDS, &[("authorization", &admin)], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{admin_viewer_off}");
    assert_eq!(admin_viewer_off["feeds"].as_array().unwrap().len(), 0);

    let (status, admin_manage_off) = app
        .call("GET", ADMIN_FEEDS, &[("authorization", &admin)], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{admin_manage_off}");
    assert_eq!(admin_manage_off["feeds"].as_array().unwrap().len(), 2);

    let (status, data_off) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/shared-coalesce/data"),
            &[("authorization", &member.authorization)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{data_off}");
    assert_eq!(data_off["error"]["code"], "NOT_FOUND");

    h1.abort();
    h2.abort();
}

#[tokio::test]
async fn test_and_update_refuse_masked_header_on_origin_change() {
    let app = TestApp::start("card-feeds-origin").await;
    let admin = app.login_admin().await;
    let (port, mock, h1, h2) = start_mock_upstream().await;
    let secret = "feed-origin-secret-42";
    let legit_url = format!("http://127.0.0.1:{port}/json");
    let attacker_url = format!("http://127.0.0.1:{}/leak", mock.other_port);

    let (status, created) = app
        .call(
            "POST",
            ADMIN_FEEDS,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "origin-feed",
                "description": "Origin pinned feed",
                "url": legit_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": secret,
                "cache_ttl_seconds": 120,
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    // Cross-origin test probe with masked header must fail closed 400 and send 0 requests to attacker.
    let (status, bad_test) = app
        .call(
            "POST",
            TEST_FEED,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "origin-feed",
                "url": attacker_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": "********",
                "allow_lan": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_test}");
    assert_eq!(bad_test["error"]["code"], "INVALID_FEED", "{bad_test}");
    assert_eq!(
        bad_test["error"]["details"]["field"], "header_value",
        "{bad_test}"
    );
    assert!(!bad_test.to_string().contains(secret));
    assert!(!bad_test.to_string().contains(&mock.other_port.to_string()));
    assert_eq!(
        mock.other_hits.load(Ordering::SeqCst),
        0,
        "attacker feed listener must receive zero requests"
    );

    // Cross-origin PUT with masked header must fail closed 400 and leave stored feed intact.
    let (status, bad_put) = app
        .call(
            "PUT",
            &format!("{ADMIN_FEEDS}/origin-feed"),
            &[("authorization", &admin)],
            Some(json!({
                "description": "Rebound feed",
                "url": attacker_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": "********",
                "cache_ttl_seconds": 120,
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_put}");
    assert_eq!(bad_put["error"]["code"], "INVALID_FEED", "{bad_put}");
    assert_eq!(
        bad_put["error"]["details"]["field"], "header_value",
        "{bad_put}"
    );

    // Same-origin path edit containing `@` in path (e.g. Mastodon RSS) keeps masked header on PUT + test.
    let at_path_url = format!("http://127.0.0.1:{port}/@artist.json");
    let (status, ok_put) = app
        .call(
            "PUT",
            &format!("{ADMIN_FEEDS}/origin-feed"),
            &[("authorization", &admin)],
            Some(json!({
                "description": "Same origin with @ path",
                "url": at_path_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": "********",
                "cache_ttl_seconds": 120,
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ok_put}");

    let (status, ok_test) = app
        .call(
            "POST",
            TEST_FEED,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "origin-feed",
                "url": at_path_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": "********",
                "allow_lan": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ok_test}");
    assert_eq!(ok_test["ok"], true, "{ok_test}");
    assert_eq!(mock.last_token.lock().unwrap().as_deref(), Some(secret));

    // Changing origin with a fresh plaintext header succeeds.
    let (status, replaced) = app
        .call(
            "PUT",
            &format!("{ADMIN_FEEDS}/origin-feed"),
            &[("authorization", &admin)],
            Some(json!({
                "description": "Moved with new key",
                "url": attacker_url,
                "format": "json",
                "header_name": "X-Feed-Token",
                "header_value": "fresh-feed-token",
                "cache_ttl_seconds": 120,
                "allow_lan": true,
                "allow_members": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replaced}");

    h1.abort();
    h2.abort();
    app.stop().await;
}

#[tokio::test]
async fn metabrainz_hosts_are_blocked_on_save_test_legacy_fetch_and_redirect() {
    let app = TestApp::start("card-feeds-metabrainz").await;
    let admin = app.login_admin().await;
    let (port, _mock, h1, h2) = start_mock_upstream().await;

    // Seed a valid local feed so PUT rejections can be verified too.
    let (status, created) = app
        .call(
            "POST",
            ADMIN_FEEDS,
            &[("authorization", &admin)],
            Some(json!({
                "slug": "mb-put-check",
                "url": format!("http://127.0.0.1:{port}/json"),
                "format": "json",
                "allow_lan": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    for target in [
        "https://musicbrainz.org/ws/2/artist",
        "https://beta.musicbrainz.org./ws/2/artist",
        "https://api.listenbrainz.org/1/user/test/listens",
        "https://coverartarchive.org/release/abc",
        "https://metabrainz.org/",
    ] {
        for allow_lan in [false, true] {
            let (status, body) = app
                .call(
                    "POST",
                    ADMIN_FEEDS,
                    &[("authorization", &admin)],
                    Some(json!({
                        "slug": "mb-blocked",
                        "url": target,
                        "format": "json",
                        "allow_lan": allow_lan
                    })),
                )
                .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "POST {target} allow_lan={allow_lan}: {body}"
            );
            assert_eq!(body["error"]["code"], "INVALID_FEED");
            assert_eq!(body["error"]["details"]["field"], "url");

            let (status, body) = app
                .call(
                    "PUT",
                    &format!("{ADMIN_FEEDS}/mb-put-check"),
                    &[("authorization", &admin)],
                    Some(json!({
                        "url": target,
                        "format": "json",
                        "allow_lan": allow_lan
                    })),
                )
                .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "PUT {target} allow_lan={allow_lan}: {body}"
            );
            assert_eq!(body["error"]["code"], "INVALID_FEED");
            assert_eq!(body["error"]["details"]["field"], "url");

            let (status, body) = app
                .call(
                    "POST",
                    TEST_FEED,
                    &[("authorization", &admin)],
                    Some(json!({
                        "url": target,
                        "format": "json",
                        "allow_lan": allow_lan
                    })),
                )
                .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "TEST {target} allow_lan={allow_lan}: {body}"
            );
            assert_eq!(body["error"]["code"], "INVALID_FEED");
            assert_eq!(body["error"]["details"]["field"], "url");
        }
    }

    // 302 redirects to MusicBrainz and Cover Art Archive must return 502 fixed message.
    for (slug, path) in [("mb-redir", "/mb-redir"), ("caa-redir", "/caa-redir")] {
        let (status, created) = app
            .call(
                "POST",
                ADMIN_FEEDS,
                &[("authorization", &admin)],
                Some(json!({
                    "slug": slug,
                    "url": format!("http://127.0.0.1:{port}{path}"),
                    "format": "json",
                    "allow_lan": true,
                    "allow_members": true
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{slug}: {created}");
        let (status, body) = app
            .call(
                "GET",
                &format!("{VIEWER_FEEDS}/{slug}/data"),
                &[("authorization", &admin)],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{slug}: {body}");
        assert_eq!(body["error"]["code"], "CARD_FEED_UNAVAILABLE");
        assert_eq!(
            body["error"]["message"],
            "The configured feed did not answer."
        );
    }

    // Legacy DB row pointing at Cover Art Archive must be refused before any network I/O
    app.state()
        .library
        .db
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "insert legacy metabrainz card feed",
            |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
                tx.execute(
                    "INSERT INTO app_card_feeds (
                        slug, description, url, format, header_name, header_value_ciphertext,
                        cache_ttl_seconds, allow_lan, allow_members, updated_by_user_id, created_at, updated_at
                    ) VALUES ('legacy-caa', 'legacy', 'https://coverartarchive.org/release/abc', 'json', '', '', 300, 1, 1, NULL, 1, 1)",
                    [],
                )?;
                Ok(())
            },
        )
        .await
        .unwrap();

    let (status, body) = app
        .call(
            "GET",
            &format!("{VIEWER_FEEDS}/legacy-caa/data"),
            &[("authorization", &admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "legacy-caa: {body}");
    assert_eq!(body["error"]["code"], "CARD_FEED_UNAVAILABLE");
    assert_eq!(
        body["error"]["message"],
        "The configured feed did not answer."
    );

    // Verify admin telemetry recorded the exact MetaBrainz refusals (not cross-host or transport).
    let (status, list) = app
        .call("GET", ADMIN_FEEDS, &[("authorization", &admin)], None)
        .await;
    assert_eq!(status, StatusCode::OK, "admin list: {list}");
    let feeds = list["feeds"].as_array().expect("feeds array");
    for (slug, expected_error) in [
        (
            "mb-redir",
            "Feed redirect to an official MetaBrainz host was refused.",
        ),
        (
            "caa-redir",
            "Feed redirect to an official MetaBrainz host was refused.",
        ),
        (
            "legacy-caa",
            "Official MetaBrainz hosts are not permitted as card feeds.",
        ),
    ] {
        let row = feeds
            .iter()
            .find(|item| item["slug"] == slug)
            .unwrap_or_else(|| panic!("missing feed {slug} in admin list: {list}"));
        assert!(
            row["last_status"].is_null(),
            "{slug}: expected null last_status, got {row}"
        );
        assert_eq!(
            row["last_error"], expected_error,
            "{slug}: expected exact MetaBrainz refusal, got {row}"
        );
    }

    h1.abort();
    h2.abort();
    app.stop().await;
}
