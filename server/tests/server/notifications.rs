//! Integration journeys for outbound notifications and webhooks:
//! - Settings validation, SSRF guards, live tests, rate limiting, and host-change fail-closed safety
//! - Admin target CRUD, encryption at rest, atomic mask-means-keep, HMAC-SHA256 signing, 10-target cap
//! - Coalescing outbox delivery, 200-row cap, 24h expiry, burst pacing, 429 rest, 404/401/500 circuit breaker
//! - Transactional acquire hooks across all 8 notification event kinds

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::routing::post;
use droppedneedle::notifications::format::sign_webhook_body;
use droppedneedle::notifications::store::NOTIFY_DELIVER_KIND;
use droppedneedle_acquire::dispatch::DispatchOrigin;
use droppedneedle_acquire::downloads::state::TaskStatus;
use droppedneedle_acquire::downloads::store::NewTask;
use droppedneedle_acquire::held::store::{
    EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile, record_import_held,
};
use droppedneedle_acquire::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
};
use droppedneedle_acquire::reason::Reason;
use droppedneedle_acquire::requests::ledger::{RequestRecord, RequestStatus, WatchOutcome};
use droppedneedle_acquire::requests::models::RequestKind;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::jobs::queue::State as JobState;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::common::TestApp;

#[derive(Debug, Clone)]
struct RecordedPost {
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Clone)]
struct MockReceiver {
    posts: Arc<Mutex<Vec<RecordedPost>>>,
    next_status: Arc<Mutex<StatusCode>>,
    retry_after: Arc<Mutex<Option<String>>>,
    content_type: Arc<Mutex<&'static str>>,
}

impl MockReceiver {
    fn new() -> Self {
        Self {
            posts: Arc::new(Mutex::new(Vec::new())),
            next_status: Arc::new(Mutex::new(StatusCode::OK)),
            retry_after: Arc::new(Mutex::new(None)),
            content_type: Arc::new(Mutex::new("application/json")),
        }
    }

    fn set_response(
        &self,
        status: StatusCode,
        content_type: &'static str,
        retry_after: Option<&str>,
    ) {
        *self.next_status.lock().unwrap() = status;
        *self.content_type.lock().unwrap() = content_type;
        *self.retry_after.lock().unwrap() = retry_after.map(str::to_owned);
    }

    fn take_posts(&self) -> Vec<RecordedPost> {
        std::mem::take(&mut *self.posts.lock().unwrap())
    }

    fn count(&self) -> usize {
        self.posts.lock().unwrap().len()
    }
}

async fn start_mock_receiver() -> (u16, MockReceiver, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = MockReceiver::new();
    let router = Router::new()
        .route(
            "/{*path}",
            post(
                |State(st): State<MockReceiver>,
                 AxumPath(path): AxumPath<String>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    st.posts.lock().unwrap().push(RecordedPost {
                        path: format!("/{path}"),
                        headers,
                        body: body.to_vec(),
                    });
                    let status = *st.next_status.lock().unwrap();
                    let ct = *st.content_type.lock().unwrap();
                    let ra = st.retry_after.lock().unwrap().clone();
                    let mut resp_headers = HeaderMap::new();
                    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
                    if let Some(secs) = ra {
                        resp_headers
                            .insert(header::RETRY_AFTER, HeaderValue::from_str(&secs).unwrap());
                    }
                    (status, resp_headers, "{}")
                },
            ),
        )
        .with_state(state.clone());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (port, state, handle)
}

#[tokio::test]
async fn journey_settings_admin_crud_ssrf_and_live_tests() {
    let (port1, mock1, h1) = start_mock_receiver().await;
    let (port2, mock2, h2) = start_mock_receiver().await;
    let app = TestApp::start_configured("notify-crud", |c| c.with_test_hooks()).await;

    let admin = app.login_admin().await;
    let admin_h = [("authorization", admin.as_str())];
    let alice = app.login_user("alice").await;
    let alice_h = [("authorization", alice.authorization.as_str())];

    // 1. Default settings are off and blank.
    let (status, body) = app
        .call("GET", "/api/v3/settings/notifications", &admin_h, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["ntfy_server"], "");
    assert_eq!(body["ntfy_token"], "");

    // 2. SSRF & header-safety refusals on ntfy_server / ntfy_token.
    for (server, allow_lan, token, expected_field) in [
        (
            format!("http://127.0.0.1:{port1}"),
            false,
            "",
            "ntfy_server",
        ),
        ("http://169.254.169.254".to_owned(), true, "", "ntfy_server"),
        (
            "https://musicbrainz.org".to_owned(),
            true,
            "",
            "ntfy_server",
        ),
        (
            format!("http://127.0.0.1:{port1}"),
            true,
            "bad\r\ntoken",
            "ntfy_token",
        ),
    ] {
        let (st, err) = app
            .call(
                "PUT",
                "/api/v3/settings/notifications",
                &admin_h,
                Some(json!({
                    "enabled": false,
                    "ntfy_server": server,
                    "ntfy_allow_lan": allow_lan,
                    "ntfy_token": token,
                })),
            )
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
        assert_eq!(err["error"]["details"]["field"], expected_field, "{err}");
    }

    // 3. Settings ntfy probe works even while globally disabled.
    let (st, probe) = app
        .call(
            "POST",
            "/api/v3/settings/notifications/test",
            &admin_h,
            Some(json!({
                "ntfy_server": format!("http://127.0.0.1:{port1}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "tok-alpha",
                "topic": "probe-topic",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{probe}");
    assert_eq!(probe["ok"], true, "{probe}");
    let posts = mock1.take_posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].path, "/probe-topic");
    assert_eq!(
        posts[0].headers.get(header::AUTHORIZATION).unwrap(),
        "Bearer tok-alpha"
    );

    // 4. Save ntfy_server while keeping notifications globally off.
    let (st, saved) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": false,
                "ntfy_server": format!("http://127.0.0.1:{port1}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "tok-alpha",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["settings"]["ntfy_token"], "********");
    assert_eq!(saved["paused_user_ntfy_count"], 0);

    // 4b. Probing a different/unsaved ntfy host with SECRET_MASK must fail closed 400 and never dial it.
    let (st, probe_other) = app
        .call(
            "POST",
            "/api/v3/settings/notifications/test",
            &admin_h,
            Some(json!({
                "ntfy_server": format!("http://127.0.0.1:{port2}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "********",
                "topic": "host-check"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{probe_other}");
    assert_eq!(
        probe_other["error"]["details"]["field"], "ntfy_token",
        "{probe_other}"
    );
    assert!(
        mock2.take_posts().is_empty(),
        "stored ntfy_token must never be sent to an unsaved different host"
    );

    // 5. Alice configures her ntfy topic; user test is refused with 409 while globally off.
    let (st, view) = app
        .call(
            "PUT",
            "/api/v3/me/notifications/targets/ntfy",
            &alice_h,
            Some(json!({ "ntfy_topic": "alice-topic" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["available"], false);
    assert_eq!(view["ntfy_server_configured"], true);
    assert_eq!(view["ntfy_server_host"], format!("127.0.0.1:{port1}"));
    assert_eq!(view["has_targets"], true);

    let (st, err) = app
        .call("POST", "/api/v3/me/notifications/test", &alice_h, None)
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{err}");
    assert_eq!(err["error"]["code"], "NOTIFICATIONS_DISABLED");

    // 6. Admin CRUD: SSRF check on webhook, encryption at rest, HMAC-SHA256 signing, mask-means-keep.
    let (st, err) = app
        .call(
            "POST",
            "/api/v3/admin/notifications",
            &admin_h,
            Some(json!({
                "name": "LAN denied",
                "kind": "webhook",
                "url": format!("http://127.0.0.1:{port1}/hook"),
                "allow_lan": false,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": true, "album_upgraded": false }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["details"]["field"], "url");

    let (st, created) = app
        .call(
            "POST",
            "/api/v3/admin/notifications",
            &admin_h,
            Some(json!({
                "name": "Ops Hook",
                "kind": "webhook",
                "url": format!("http://127.0.0.1:{port1}/ops-hook"),
                "secret": "hmac-secret-1",
                "allow_lan": true,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": true, "album_upgraded": true }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let hook_id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["has_secret"], true);
    assert_eq!(
        created["url_display"],
        format!("http://127.0.0.1:{port1}/...")
    );

    // Ciphertext is encrypted at rest (`v3:`).
    let (url_sealed, secret_sealed): (String, String) = app
        .db()
        .query_row(
            "SELECT url_sealed, secret_sealed FROM app_notification_targets WHERE id = ?1",
            [&hook_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(url_sealed.starts_with("v3:"), "{url_sealed}");
    assert!(secret_sealed.starts_with("v3:"), "{secret_sealed}");

    // Admin live test works while globally off and sends exact HMAC-SHA256 signature.
    app.state().auth.limits.reset();
    let (st, outcome) = app
        .call(
            "POST",
            &format!("/api/v3/admin/notifications/test/{hook_id}"),
            &admin_h,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["ok"], true, "{outcome}");
    let posts = mock1.take_posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].path, "/ops-hook");
    let expected_sig = sign_webhook_body("hmac-secret-1", &posts[0].body).unwrap();
    assert_eq!(
        posts[0]
            .headers
            .get("x-droppedneedle-signature")
            .unwrap()
            .to_str()
            .unwrap(),
        expected_sig
    );
    let parsed_body: Value = serde_json::from_slice(&posts[0].body).unwrap();
    assert_eq!(parsed_body["schema_version"], 1);
    assert_eq!(parsed_body["event"], "test");
    assert_eq!(parsed_body["total_count"], 1);
    assert_eq!(parsed_body["items"], json!([]));

    // Mask-means-keep preserves URL and secret; tightening allow_lan refuses LAN URL.
    let (st, err) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/notifications/{hook_id}"),
            &admin_h,
            Some(json!({
                "name": "Ops Hook",
                "kind": "webhook",
                "url": "********",
                "secret": "********",
                "allow_lan": false,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": true, "album_upgraded": true }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["details"]["field"], "url");

    let (st, updated) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/notifications/{hook_id}"),
            &admin_h,
            Some(json!({
                "name": "Ops Hook Renamed",
                "kind": "webhook",
                "url": "********",
                "secret": "********",
                "allow_lan": true,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": false, "album_upgraded": true }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "Ops Hook Renamed");
    assert_eq!(updated["has_secret"], true);

    // 7. 10-target admin cap.
    for i in 2..=10 {
        let (st, resp) = app
            .call(
                "POST",
                "/api/v3/admin/notifications",
                &admin_h,
                Some(json!({
                    "name": format!("Target {i}"),
                    "kind": "ntfy",
                    "ntfy_topic": format!("admin-topic-{i}"),
                    "enabled": true,
                    "events": { "approval_waiting": true, "import_held": false, "album_upgraded": false }
                })),
            )
            .await;
        assert_eq!(st, StatusCode::CREATED, "{resp}");
    }
    let (st, cap_err) = app
        .call(
            "POST",
            "/api/v3/admin/notifications",
            &admin_h,
            Some(json!({
                "name": "Target 11",
                "kind": "ntfy",
                "ntfy_topic": "admin-topic-11",
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": false, "album_upgraded": false }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{cap_err}");
    assert_eq!(cap_err["error"]["code"], "NOTIFICATION_TARGET_LIMIT");

    // 8. Enable notifications globally; alice's live test succeeds and 3rd burst hits 429 rate limit.
    let (st, _) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": true,
                "ntfy_server": format!("http://127.0.0.1:{port1}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "********",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    app.state().auth.limits.reset();
    let (st1, r1) = app
        .call("POST", "/api/v3/me/notifications/test", &alice_h, None)
        .await;
    assert_eq!(st1, StatusCode::OK, "{r1}");
    assert_eq!(r1["ntfy"]["ok"], true);
    let (st2, _) = app
        .call("POST", "/api/v3/me/notifications/test", &alice_h, None)
        .await;
    assert_eq!(st2, StatusCode::OK);
    let (st3, r3) = app
        .call("POST", "/api/v3/me/notifications/test", &alice_h, None)
        .await;
    assert_eq!(st3, StatusCode::TOO_MANY_REQUESTS, "{r3}");
    let _ = mock1.take_posts();

    // 9. Host-change fail-closed safety: switches host -> clears masked token, pauses user ntfy, sweeps outbox.
    let sink = app.state().notifications.sink();
    let uid = alice.user_id.clone();
    app.state()
        .library
        .db
        .write(Lane::Foreground, "test.enqueue_before_switch", move |tx| {
            sink.record(
                tx,
                NotificationEvent {
                    kind: NotificationEventKind::RequestReady,
                    audience: NotificationAudience::Users(vec![uid]),
                    dedupe_key: "before-host-switch".to_owned(),
                    payload: NotificationPayload {
                        artist: Some("Miles Davis".to_owned()),
                        title: Some("Kind of Blue".to_owned()),
                        ..Default::default()
                    },
                },
            )
        })
        .await
        .unwrap();

    // Switching host with masked token fails closed 400 without pausing Alice or sweeping outbox.
    let (st, refused) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": true,
                "ntfy_server": format!("http://127.0.0.1:{port2}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "********",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(
        refused["error"]["details"]["field"], "ntfy_token",
        "{refused}"
    );
    let (st, alice_untouched) = app
        .call("GET", "/api/v3/me/notifications", &alice_h, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(alice_untouched["ntfy"]["enabled"], true);

    // Explicitly clearing the token allows switching host, pauses user ntfy, and sweeps outbox.
    let (st, switched) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": true,
                "ntfy_server": format!("http://127.0.0.1:{port2}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{switched}");
    assert_eq!(switched["paused_user_ntfy_count"], 1);
    assert_eq!(switched["settings"]["ntfy_token"], "");

    let (st, alice_after) = app
        .call("GET", "/api/v3/me/notifications", &alice_h, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(alice_after["ntfy"]["enabled"], false);
    assert_eq!(alice_after["ntfy"]["last_error_code"], "server_changed");
    let remaining_outbox: i64 = app
        .db()
        .query_row("SELECT COUNT(*) FROM app_notification_outbox", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(remaining_outbox, 0);

    // Testing while paused for server_changed must NOT send outbound HTTP to the new ntfy host.
    app.state().auth.limits.reset();
    let _ = mock2.take_posts();
    let (st, paused_test) = app
        .call("POST", "/api/v3/me/notifications/test", &alice_h, None)
        .await;
    assert_eq!(st, StatusCode::OK, "{paused_test}");
    assert_eq!(paused_test["ntfy"]["ok"], false);
    assert_eq!(paused_test["ntfy"]["error_code"], "server_changed");
    assert!(
        mock2.take_posts().is_empty(),
        "paused server_changed ntfy target must not post to the new host during live test"
    );

    // Re-enable clears server_changed.
    let (st, reenabled) = app
        .call(
            "POST",
            "/api/v3/me/notifications/targets/ntfy/re-enable",
            &alice_h,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{reenabled}");
    assert_eq!(reenabled["ntfy"]["enabled"], true);
    assert!(reenabled["ntfy"]["last_error_code"].is_null());

    h1.abort();
    h2.abort();
    app.stop().await;
}

#[tokio::test]
async fn journey_outbox_coalescing_delivery_errors_and_circuit_breaker() {
    let (port, mock, handle) = start_mock_receiver().await;
    let app = TestApp::start_configured("notify-deliver", |c| c.with_test_hooks()).await;
    let admin = app.login_admin().await;
    let admin_h = [("authorization", admin.as_str())];
    let alice = app.login_user("alice").await;
    let alice_h = [("authorization", alice.authorization.as_str())];

    let (st, _) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": true,
                "ntfy_server": format!("http://127.0.0.1:{port}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = app
        .call(
            "PUT",
            "/api/v3/me/notifications/targets/ntfy",
            &alice_h,
            Some(json!({ "ntfy_topic": "alice-burst" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    let alice_target_id: String = app
        .db()
        .query_row(
            "SELECT id FROM app_notification_targets WHERE scope = 'user' AND user_id = ?1",
            [&alice.user_id],
            |r| r.get(0),
        )
        .unwrap();

    // 1. Burst of 210 unique items + 5 duplicate dedupe_keys: cap holds 200 and dupes don't evict.
    let sink = app.state().notifications.sink();
    let uid = alice.user_id.clone();
    app.state()
        .library
        .db
        .write(Lane::Foreground, "test.burst", move |tx| {
            for i in 0..210 {
                sink.record(
                    tx,
                    NotificationEvent {
                        kind: NotificationEventKind::RequestReady,
                        audience: NotificationAudience::Users(vec![uid.clone()]),
                        dedupe_key: format!("burst-{i}"),
                        payload: NotificationPayload {
                            artist: Some("Artist".to_owned()),
                            title: Some(format!("Album {i}")),
                            ..Default::default()
                        },
                    },
                )?;
            }
            for i in 205..210 {
                sink.record(
                    tx,
                    NotificationEvent {
                        kind: NotificationEventKind::RequestReady,
                        audience: NotificationAudience::Users(vec![uid.clone()]),
                        dedupe_key: format!("burst-{i}"),
                        payload: NotificationPayload::default(),
                    },
                )?;
            }
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();

    let queued_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1",
            [&alice_target_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(queued_count, 200);

    // Advance clock past 2s quiet coalesce window -> first batch of 50 delivers as 1 HTTP POST.
    let kit = app.state().jobs.scripted().unwrap();
    let queue = app.state().jobs.queue().clone();
    kit.clock().set(kit.clock().now_ms() + 3_000);
    queue.wake();

    app.until("first coalesced batch delivers", || async {
        (mock.count() >= 1).then_some(())
    })
    .await;
    let posts = mock.take_posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].path, "/alice-burst");
    let title_str = posts[0].headers.get("title").unwrap().to_str().unwrap();
    let body_str = String::from_utf8_lossy(&posts[0].body);
    assert!(
        title_str.contains("50"),
        "expected 50 in title: {title_str}"
    );
    assert!(
        body_str.contains("Album 10") && body_str.contains("and 46 more"),
        "expected FIFO-evicted 50-item digest: {body_str}"
    );

    let remaining: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1",
            [&alice_target_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 150);

    // Continuation job is scheduled with 15s burst cooldown and 0 spent attempts.
    let next_job = queue
        .latest(NOTIFY_DELIVER_KIND, &alice_target_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next_job.state, JobState::Queued);
    assert_eq!(next_job.attempts, 0);

    // 2. 429 Retry-After spends 0 attempts and reschedules without disabling.
    mock.set_response(StatusCode::TOO_MANY_REQUESTS, "text/plain", Some("45"));
    kit.clock().set(next_job.not_before_at + 1_000);
    queue.wake();

    app.until("429 rate_limited recorded", || async {
        let code: Option<String> = app
            .db()
            .query_row(
                "SELECT last_error_code FROM app_notification_targets WHERE id = ?1",
                [&alice_target_id],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        (code.as_deref() == Some("rate_limited")).then_some(())
    })
    .await;
    let after_429 = queue
        .latest(NOTIFY_DELIVER_KIND, &alice_target_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_429.state, JobState::Queued);
    assert_eq!(after_429.attempts, 0);

    // 3. 404 immediate pause on an admin webhook target.
    let (st, t_gone) = app
        .call(
            "POST",
            "/api/v3/admin/notifications",
            &admin_h,
            Some(json!({
                "name": "Gone Hook",
                "kind": "webhook",
                "url": format!("http://127.0.0.1:{port}/gone"),
                "allow_lan": true,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": false, "album_upgraded": false }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{t_gone}");
    let gone_id = t_gone["id"].as_str().unwrap().to_owned();

    mock.set_response(StatusCode::NOT_FOUND, "text/plain", None);
    let sink = app.state().notifications.sink();
    app.state()
        .library
        .db
        .write(Lane::Foreground, "test.gone", move |tx| {
            sink.record(
                tx,
                NotificationEvent {
                    kind: NotificationEventKind::ApprovalWaiting,
                    audience: NotificationAudience::Admins,
                    dedupe_key: "gone-1".to_owned(),
                    payload: NotificationPayload::default(),
                },
            )
        })
        .await
        .unwrap();
    kit.clock().set(kit.clock().now_ms() + 3_000);
    queue.wake();

    app.until("404 pauses target immediately", || async {
        let row: (bool, Option<String>) = app
            .db()
            .query_row(
                "SELECT enabled, last_error_code FROM app_notification_targets WHERE id = ?1",
                [&gone_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?;
        (!row.0 && row.1.as_deref() == Some("endpoint_gone")).then_some(())
    })
    .await;

    // 4. 2-strike 401 pause on an admin webhook target.
    let (st, t_auth) = app
        .call(
            "POST",
            "/api/v3/admin/notifications",
            &admin_h,
            Some(json!({
                "name": "Auth Hook",
                "kind": "webhook",
                "url": format!("http://127.0.0.1:{port}/auth"),
                "allow_lan": true,
                "enabled": true,
                "events": { "approval_waiting": false, "import_held": true, "album_upgraded": false }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{t_auth}");
    let auth_id = t_auth["id"].as_str().unwrap().to_owned();

    mock.set_response(StatusCode::UNAUTHORIZED, "application/json", None);
    for strike in 1..=2 {
        let sink = app.state().notifications.sink();
        app.state()
            .library
            .db
            .write(Lane::Foreground, "test.auth_strike", move |tx| {
                sink.record(
                    tx,
                    NotificationEvent {
                        kind: NotificationEventKind::ImportHeld,
                        audience: NotificationAudience::Admins,
                        dedupe_key: format!("auth-strike-{strike}"),
                        payload: NotificationPayload::default(),
                    },
                )
            })
            .await
            .unwrap();
        kit.clock().set(kit.clock().now_ms() + 3_000);
        queue.wake();
        app.until("auth strike recorded", || async {
            let fails: i64 = app
                .db()
                .query_row(
                    "SELECT consecutive_failures FROM app_notification_targets WHERE id = ?1",
                    [&auth_id],
                    |r| r.get(0),
                )
                .ok()?;
            (fails >= strike).then_some(())
        })
        .await;
        let (enabled, code): (bool, Option<String>) = app
            .db()
            .query_row(
                "SELECT enabled, last_error_code FROM app_notification_targets WHERE id = ?1",
                [&auth_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(code.as_deref(), Some("auth_refused"));
        assert_eq!(enabled, strike == 1);
    }

    handle.abort();
    app.stop().await;
}

#[tokio::test]
async fn journey_acquire_transactional_event_hooks() {
    let (port, _mock, handle) = start_mock_receiver().await;
    let app = TestApp::start_configured("notify-hooks", |c| c.with_test_hooks()).await;
    let admin = app.login_admin().await;
    let admin_h = [("authorization", admin.as_str())];
    let alice = app.login_user("alice").await;
    let alice_h = [("authorization", alice.authorization.as_str())];
    let bob = app.login_user("bob").await;
    let bob_h = [("authorization", bob.authorization.as_str())];
    let carol = app.login_user("carol").await;
    let carol_h = [("authorization", carol.authorization.as_str())];
    app.seed_with(
        "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = ?1",
        [&carol.user_id],
    )
    .await;

    // Fast path: when disabled, sink.accepts() is false.
    assert!(
        !app.state()
            .notifications
            .sink()
            .accepts(NotificationEventKind::ApprovalWaiting)
    );

    // Enable notifications + configure ntfy + 1 admin target subscribed to all 3 admin events + alice subscribed to all 5 user events.
    let (st, _) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": true,
                "ntfy_server": format!("http://127.0.0.1:{port}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    let (st, admin_t) = app
        .call(
            "POST",
            "/api/v3/admin/notifications",
            &admin_h,
            Some(json!({
                "name": "Admin All",
                "kind": "ntfy",
                "ntfy_topic": "admin-all",
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": true, "album_upgraded": true }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{admin_t}");
    let admin_target_id = admin_t["id"].as_str().unwrap().to_owned();

    let (st, _) = app
        .call(
            "PUT",
            "/api/v3/me/notifications/targets/ntfy",
            &alice_h,
            Some(json!({ "ntfy_topic": "alice-all" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = app
        .call(
            "PATCH",
            "/api/v3/me/notifications/events",
            &alice_h,
            Some(json!({
                "request_ready": true,
                "request_failed": true,
                "request_decided": true,
                "wanted_arrived": true,
                "follow_release_queued": true,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    let alice_target_id: String = app
        .db()
        .query_row(
            "SELECT id FROM app_notification_targets WHERE scope = 'user' AND user_id = ?1",
            [&alice.user_id],
            |r| r.get(0),
        )
        .unwrap();

    // Configure bob and restricted user carol with all 5 user events as well.
    for (hdr, topic) in [(&bob_h, "bob-all"), (&carol_h, "carol-all")] {
        let (st, _) = app
            .call(
                "PUT",
                "/api/v3/me/notifications/targets/ntfy",
                hdr,
                Some(json!({ "ntfy_topic": topic })),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = app
            .call(
                "PATCH",
                "/api/v3/me/notifications/events",
                hdr,
                Some(json!({
                    "request_ready": true,
                    "request_failed": true,
                    "request_decided": true,
                    "wanted_arrived": true,
                    "follow_release_queued": true,
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
    }
    let bob_target_id: String = app
        .db()
        .query_row(
            "SELECT id FROM app_notification_targets WHERE scope = 'user' AND user_id = ?1",
            [&bob.user_id],
            |r| r.get(0),
        )
        .unwrap();
    let carol_target_id: String = app
        .db()
        .query_row(
            "SELECT id FROM app_notification_targets WHERE scope = 'user' AND user_id = ?1",
            [&carol.user_id],
            |r| r.get(0),
        )
        .unwrap();

    let count_outbox = |target: &str, kind: &str| -> i64 {
        app.db()
            .query_row(
                "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1 AND event_kind = ?2",
                [target, kind],
                |r| r.get(0),
            )
            .unwrap()
    };

    // Verify fast-path mask is now active for both admin and user events.
    assert!(
        app.state()
            .notifications
            .sink()
            .accepts(NotificationEventKind::ApprovalWaiting)
    );
    assert!(
        app.state()
            .notifications
            .sink()
            .accepts(NotificationEventKind::FollowReleaseQueued)
    );

    // 1. album_upgraded via Journal::write transitioning an upgrade task to Completed.
    let uid = alice.user_id.clone();
    app.state()
        .acquire
        .journal
        .run("test.upgrade_complete", move |store| {
            store.insert_task(
                &NewTask {
                    id: "task-upgrade-1".to_owned(),
                    user_id: uid,
                    artist_name: "Miles Davis".to_owned(),
                    album_title: "Bitches Brew".to_owned(),
                    release_group_mbid: "rg-upg-1".to_owned(),
                    origin: "upgrade".to_owned(),
                    retry_count: 0,
                },
                1.0,
            )?;
            store.transition_task("task-upgrade-1", TaskStatus::Completed, 2.0, None)
        })
        .await
        .unwrap();
    let upg_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1 AND event_kind = 'album_upgraded'",
            [&admin_target_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(upg_count, 1);

    // 1b. album_upgraded also fires on complete_after_manual_import for an Upgrade task.
    let uid = alice.user_id.clone();
    app.state()
        .acquire
        .journal
        .run("test.upgrade_manual_complete", move |store| {
            store.insert_task(
                &NewTask {
                    id: "task-upgrade-manual".to_owned(),
                    user_id: uid,
                    artist_name: "Miles Davis".to_owned(),
                    album_title: "In a Silent Way".to_owned(),
                    release_group_mbid: "rg-upg-manual".to_owned(),
                    origin: "upgrade".to_owned(),
                    retry_count: 0,
                },
                1.0,
            )?;
            store.transition_task("task-upgrade-manual", TaskStatus::Partial, 2.0, None)?;
            assert!(store.complete_after_manual_import("task-upgrade-manual", 3.0)?);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(count_outbox(&admin_target_id, "album_upgraded"), 2);

    // 2. request_failed invariants:
    // - retry_count = 0 with retries remaining -> suppressed
    // - download_tasks.origin = 'retry' checks request_history.origin (user emits, follow suppressed)
    // - already-imported / cancelled rows linked to failing task -> suppressed
    // - mark_dispatch_failed emits; non-notifying update_status does not.
    app.seed_with(
        "INSERT INTO request_history \
         (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, album_title, status, user_id, download_task_id, requested_at) \
         VALUES ('rg-fail-nonterm', 'rg-fail-nonterm', 'album', 'user', 'Radiohead', 'Amnesiac', 'downloading', ?1, 'task-fail-nonterm', 1), \
                ('rg-fail-term', 'rg-fail-term', 'album', 'user', 'Radiohead', 'Kid A', 'downloading', ?1, 'task-fail-term', 1), \
                ('rg-fail-follow', 'rg-fail-follow', 'album', 'follow', 'Radiohead', 'Pablo Honey', 'downloading', ?1, 'task-fail-term', 1), \
                ('rg-fail-already-imp', 'rg-fail-already-imp', 'album', 'user', 'Radiohead', 'OK Computer', 'imported', ?1, 'task-fail-term', 1), \
                ('rg-fail-already-can', 'rg-fail-already-can', 'album', 'user', 'Radiohead', 'The Bends', 'cancelled', ?1, 'task-fail-term', 1), \
                ('rg-fail-dispatch', 'rg-fail-dispatch', 'album', 'user', 'Radiohead', 'In Rainbows', 'queued', ?1, NULL, 1), \
                ('rg-fail-silent', 'rg-fail-silent', 'album', 'user', 'Radiohead', 'Hail to the Thief', 'queued', ?1, NULL, 1)",
        [&alice.user_id],
    )
    .await;
    let uid = alice.user_id.clone();
    app.state()
        .acquire
        .journal
        .run("test.fail_invariants", move |store| {
            // retry_count = 0 with retries remaining must NOT notify.
            store.insert_task(
                &NewTask {
                    id: "task-fail-nonterm".to_owned(),
                    user_id: uid.clone(),
                    artist_name: "Radiohead".to_owned(),
                    album_title: "Amnesiac".to_owned(),
                    release_group_mbid: "rg-fail-nonterm".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1.0,
            )?;
            store.transition_task("task-fail-nonterm", TaskStatus::Failed, 2.0, None)?;

            // Terminal retry task (origin='retry'): only active user-origin row notifies.
            store.insert_task(
                &NewTask {
                    id: "task-fail-term".to_owned(),
                    user_id: uid,
                    artist_name: "Radiohead".to_owned(),
                    album_title: "Kid A".to_owned(),
                    release_group_mbid: "rg-fail-term".to_owned(),
                    origin: "retry".to_owned(),
                    retry_count: 99,
                },
                1.0,
            )?;
            store.transition_task("task-fail-term", TaskStatus::Failed, 2.0, None)
        })
        .await
        .unwrap();
    assert_eq!(count_outbox(&alice_target_id, "request_failed"), 1);

    // mark_dispatch_failed notifies; non-notifying update_status does not.
    assert!(
        app.state()
            .acquire
            .requests
            .store
            .mark_dispatch_failed(RequestKind::Album, "rg-fail-dispatch", 3, None)
            .await
            .unwrap()
    );
    assert!(
        app.state()
            .acquire
            .requests
            .store
            .update_status(
                RequestKind::Album,
                "rg-fail-silent",
                RequestStatus::Failed,
                Some(3),
                None,
            )
            .await
            .unwrap()
    );
    assert_eq!(count_outbox(&alice_target_id, "request_failed"), 2);

    // 3. wanted_arrived + request_ready via settle_in_library.
    app.seed_with(
        "INSERT INTO wanted_watches \
         (release_group_mbid_lower, release_group_mbid, artist_name, album_title, user_id, kind, state, created_at, next_check_at) \
         VALUES ('rg-wanted-1', 'rg-wanted-1', 'Bjork', 'Homogenic', ?1, 'missing', 'watching', 1, 1)",
        [&alice.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO request_history \
         (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, album_title, status, user_id, requested_at) \
         VALUES ('rg-wanted-1', 'rg-wanted-1', 'album', 'user', 'Bjork', 'Homogenic', 'downloading', ?1, 1)",
        [&alice.user_id],
    )
    .await;
    app.state()
        .acquire
        .requests
        .store
        .settle_in_library("rg-wanted-1", WatchOutcome::Found, 2)
        .await
        .unwrap();
    let wanted_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1 AND event_kind = 'wanted_arrived'",
            [&alice_target_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wanted_count, 1);
    let ready_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1 AND event_kind = 'request_ready'",
            [&alice_target_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ready_count, 1);

    // 4. follow_release_queued via link_task on prior-NULL origin='follow' (not on retry!).
    app.seed_with(
        "INSERT INTO request_history \
         (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, album_title, status, user_id, requested_at) \
         VALUES ('rg-follow-1', 'rg-follow-1', 'album', 'follow', 'Daft Punk', 'Discovery', 'queued', ?1, 1)",
        [&alice.user_id],
    )
    .await;
    app.state()
        .acquire
        .requests
        .store
        .link_task(RequestKind::Album, "rg-follow-1", "task-follow-1", None)
        .await
        .unwrap();
    app.state()
        .acquire
        .requests
        .store
        .link_task(RequestKind::Album, "rg-follow-1", "task-follow-2", None)
        .await
        .unwrap();
    let follow_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1 AND event_kind = 'follow_release_queued'",
            [&alice_target_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(follow_count, 1);

    // 5. request_decided via claim_rejection on an awaiting_approval request.
    app.seed_with(
        "INSERT INTO request_history \
         (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, album_title, status, user_id, generation, requested_at) \
         VALUES ('rg-decide-1', 'rg-decide-1', 'album', 'user', 'Aphex Twin', 'SAW 85-92', 'awaiting_approval', ?1, 0, 1)",
        [&alice.user_id],
    )
    .await;
    let claimed = app
        .state()
        .acquire
        .requests
        .store
        .claim_rejection(
            RequestKind::Album,
            "rg-decide-1",
            Some("admin".to_owned()),
            2,
            0,
        )
        .await
        .unwrap();
    assert!(claimed);
    let decided_count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1 AND event_kind = 'request_decided'",
            [&alice_target_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(decided_count, 1);

    // 6. retry_door (settle_in_library_quiet suppresses request_ready while emitting wanted_arrived),
    // background origins exclusion, dismissal exclusion, and co-requester fan-out.
    app.seed_with(
        "INSERT INTO wanted_watches \
         (release_group_mbid_lower, release_group_mbid, artist_name, album_title, user_id, kind, state, created_at, next_check_at) \
         VALUES ('rg-quiet-1', 'rg-quiet-1', 'Boards of Canada', 'Geogaddi', ?1, 'missing', 'watching', 1, 1)",
        [&alice.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO request_history \
         (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, album_title, status, user_id, requested_at) \
         VALUES ('rg-quiet-1', 'rg-quiet-1', 'album', 'user', 'Boards of Canada', 'Geogaddi', 'downloading', ?1, 1), \
                ('rg-origin-follow', 'rg-origin-follow', 'album', 'follow', 'Autechre', 'Tri Repetae', 'downloading', ?1, 1), \
                ('rg-origin-upgrade', 'rg-origin-upgrade', 'album', 'upgrade', 'Autechre', 'Amber', 'downloading', ?1, 1), \
                ('rg-origin-edition', 'rg-origin-edition', 'album', 'edition', 'Autechre', 'LP5', 'downloading', ?1, 1), \
                ('rg-shared-1', 'rg-shared-1', 'album', 'user', 'Portishead', 'Dummy', 'downloading', ?1, 1), \
                ('rg-dismiss-1', 'rg-dismiss-1', 'album', 'user', 'Massive Attack', 'Mezzanine', 'downloading', ?1, 1)",
        [&alice.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO request_history_requesters (musicbrainz_id_lower, user_id, requested_by_name, requested_at) \
         VALUES ('rg-shared-1', ?1, 'bob', 2), ('rg-dismiss-1', ?1, 'bob', 2)",
        [&bob.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO request_history_dismissals (musicbrainz_id_lower, user_id, dismissed_at) \
         VALUES ('rg-dismiss-1', ?1, 3)",
        [&alice.user_id],
    )
    .await;

    let alice_ready_before = count_outbox(&alice_target_id, "request_ready");
    let alice_wanted_before = count_outbox(&alice_target_id, "wanted_arrived");
    let bob_ready_before = count_outbox(&bob_target_id, "request_ready");

    app.state()
        .acquire
        .requests
        .store
        .settle_in_library_quiet("rg-quiet-1", WatchOutcome::InLibrary, 4)
        .await
        .unwrap();
    assert_eq!(
        count_outbox(&alice_target_id, "wanted_arrived"),
        alice_wanted_before + 1
    );
    assert_eq!(
        count_outbox(&alice_target_id, "request_ready"),
        alice_ready_before
    );

    for bg_rg in ["rg-origin-follow", "rg-origin-upgrade", "rg-origin-edition"] {
        app.state()
            .acquire
            .requests
            .store
            .settle_in_library(bg_rg, WatchOutcome::Found, 5)
            .await
            .unwrap();
    }
    assert_eq!(
        count_outbox(&alice_target_id, "request_ready"),
        alice_ready_before
    );

    // Co-requester fan-out notifies both alice and bob.
    app.state()
        .acquire
        .requests
        .store
        .settle_in_library("rg-shared-1", WatchOutcome::Found, 6)
        .await
        .unwrap();
    assert_eq!(
        count_outbox(&alice_target_id, "request_ready"),
        alice_ready_before + 1
    );
    assert_eq!(
        count_outbox(&bob_target_id, "request_ready"),
        bob_ready_before + 1
    );

    // Dismissed primary requester (alice) excluded; non-dismissed co-requester (bob) still notified.
    app.state()
        .acquire
        .requests
        .store
        .settle_in_library("rg-dismiss-1", WatchOutcome::Found, 7)
        .await
        .unwrap();
    assert_eq!(
        count_outbox(&alice_target_id, "request_ready"),
        alice_ready_before + 1
    );
    assert_eq!(
        count_outbox(&bob_target_id, "request_ready"),
        bob_ready_before + 2
    );

    // 7. approval_waiting across begin_following, claim_retry, file_batch (create_batch),
    // add_held (POST /api/v3/me/library/albums), and holdings::land (restricted user).
    let approval_before = count_outbox(&admin_target_id, "approval_waiting");
    let _ = app
        .state()
        .acquire
        .requests
        .store
        .begin_following(
            vec![(
                RequestRecord {
                    direct_at: None,
                    kind: RequestKind::Album,
                    key: "11111111-1111-4111-8111-111111111111".to_owned(),
                    artist_name: "Burial".to_owned(),
                    album_title: "Untrue".to_owned(),
                    artist_mbid: None,
                    year: None,
                    track_title: None,
                    duration_seconds: None,
                    track_release_group_mbid: None,
                    status: RequestStatus::AwaitingApproval,
                    requested_at: 10,
                    completed_at: None,
                    user_id: Some(alice.user_id.clone()),
                    requested_by_name: Some("alice".to_owned()),
                    requesters: Vec::new(),
                    origin: DispatchOrigin::User,
                    release_mbid: None,
                    task_id: None,
                    generation: 0,
                    dispatch_authorized: false,
                    monitor_artist: false,
                    auto_download_artist: false,
                    reviewed_by_name: None,
                    reviewed_at: None,
                    scheduled_for: None,
                },
                None,
            )],
            &alice.user_id,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        count_outbox(&admin_target_id, "approval_waiting"),
        approval_before + 1
    );

    // claim_retry back into awaiting_approval emits approval_waiting.
    app.seed_with(
        "INSERT INTO request_history \
         (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, album_title, status, user_id, generation, requested_at) \
         VALUES ('22222222-2222-4222-8222-222222222222', '22222222-2222-4222-8222-222222222222', 'album', 'user', 'Four Tet', 'Rounds', 'failed', ?1, 0, 10)",
        [&alice.user_id],
    )
    .await;
    let _ = app
        .state()
        .acquire
        .requests
        .store
        .claim_retry(
            RequestKind::Album,
            "22222222-2222-4222-8222-222222222222",
            &alice.user_id,
            RequestStatus::AwaitingApproval,
            false,
            false,
            11,
            0,
        )
        .await
        .unwrap();
    assert_eq!(
        count_outbox(&admin_target_id, "approval_waiting"),
        approval_before + 2
    );

    // file_batch (POST /api/v3/discover/batches) emits approval_waiting, then decide_card emits request_decided.
    let (st, batch_resp) = app
        .call(
            "POST",
            "/api/v3/discover/batches",
            &alice_h,
            Some(json!({
                "name": "Late Night Picks",
                "source_section": "discover",
                "items": [{
                    "musicbrainz_id": "33333333-3333-4333-8333-333333333333",
                    "artist_id": "44444444-4444-4444-8444-444444444444",
                    "title": "Selected Ambient Works",
                    "artist_name": "Aphex Twin"
                }]
            })),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{batch_resp}");
    let batch_id = batch_resp["id"].as_str().unwrap().to_owned();
    assert_eq!(
        count_outbox(&admin_target_id, "approval_waiting"),
        approval_before + 3
    );

    let decided_before = count_outbox(&alice_target_id, "request_decided");
    app.seed_with(
        "UPDATE acquire_discovery_batches SET source = 'playlist' WHERE id = ?1",
        [&batch_id],
    )
    .await;
    let (st, card_res) = app
        .call(
            "POST",
            &format!("/api/v3/requests/approvals/batches/{batch_id}/decide"),
            &admin_h,
            Some(json!({ "approve": [] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{card_res}");
    assert_eq!(
        count_outbox(&alice_target_id, "request_decided"),
        decided_before + 1
    );

    // 8. Restricted-library request_ready gating + add_held + holdings::land + decide_library_adds.
    app.seed(
        "INSERT INTO local_albums \
         (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('alb-carol-1', 'r', 'gk-carol-1', 'Moon Safari', 'moon safari', '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1), \
                ('alb-carol-2', 'r', 'gk-carol-2', 'Talkie Walkie', 'talkie walkie', '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1); \
         INSERT INTO local_tracks \
         (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, \
          stat_revision, title, title_folded, album_title, album_title_folded, file_format, ingest_source, \
          imported_at, membership_source, availability) \
         VALUES ('trk-carol-1', 'alb-carol-1', 'r', '/m/c1.flac', 'c1.flac', 'hc1', 1, 1, 's', 'T1', 't1', 'Moon Safari', 'moon safari', 'flac', 'scan', 1, 'automatic', 'indexed'), \
                ('trk-carol-2', 'alb-carol-2', 'r', '/m/c2.flac', 'c2.flac', 'hc2', 1, 1, 's', 'T2', 't2', 'Talkie Walkie', 'talkie walkie', 'flac', 'scan', 1, 'automatic', 'indexed'); \
         INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, release_mbid, decision_source, selected_at) \
         VALUES ('alb-carol-1', 'musicbrainz', '55555555-5555-4555-8555-555555555555', 'rel-c1', 'automatic', 1), \
                ('alb-carol-2', 'musicbrainz', '66666666-6666-4666-8666-666666666666', 'rel-c2', 'automatic', 1);",
    )
    .await;

    // add_held: carol asks to add existing server album 'alb-carol-1' -> lands as 'asked', emits approval_waiting.
    let approval_before_held = count_outbox(&admin_target_id, "approval_waiting");
    let (st, add_res) = app
        .call(
            "POST",
            "/api/v3/me/library/albums",
            &carol_h,
            Some(json!({ "album_ids": ["alb-carol-1"] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{add_res}");
    assert_eq!(
        count_outbox(&admin_target_id, "approval_waiting"),
        approval_before_held + 1
    );

    // A single song asked for alerts once, and asking for it again does not.
    app.seed(
        "INSERT INTO local_albums \
         (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('alb-carol-3', 'r', 'gk-carol-3', 'Premiers', 'premiers', '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1); \
         INSERT INTO local_tracks \
         (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, \
          stat_revision, title, title_folded, album_title, album_title_folded, file_format, ingest_source, \
          imported_at, membership_source, availability) \
         VALUES ('trk-carol-3', 'alb-carol-3', 'r', '/m/c3.flac', 'c3.flac', 'hc3', 1, 1, 's', 'T3', 't3', 'Premiers', 'premiers', 'flac', 'scan', 1, 'automatic', 'indexed');",
    )
    .await;
    let approval_before_song = count_outbox(&admin_target_id, "approval_waiting");
    for _ in 0..2 {
        let (st, res) = app
            .call(
                "POST",
                "/api/v3/me/library/tracks",
                &carol_h,
                Some(json!({ "track_ids": ["trk-carol-3"] })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "{res}");
        assert_eq!(res["tracks"][0]["place"], "waiting", "{res}");
        assert_eq!(
            count_outbox(&admin_target_id, "approval_waiting"),
            approval_before_song + 1
        );
    }
    let approval_before_held = count_outbox(&admin_target_id, "approval_waiting") - 1;

    // holdings::land via on_task_settled for restricted user carol:
    // Partial -> Completed lands 'alb-carol-2' as 'asked', suppresses request_ready, emits approval_waiting.
    app.seed_with(
        "INSERT INTO request_history \
         (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, album_title, status, user_id, download_task_id, requested_at) \
         VALUES ('66666666-6666-4666-8666-666666666666', '66666666-6666-4666-8666-666666666666', 'album', 'user', 'Air', 'Talkie Walkie', 'downloading', ?1, 'task-carol-2', 1)",
        [&carol.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO acquire_album_waits (request_key, user_id, approved, asked_at) \
         VALUES ('66666666-6666-4666-8666-666666666666', ?1, 0, 1000)",
        [&carol.user_id],
    )
    .await;
    let uid = carol.user_id.clone();
    app.state()
        .acquire
        .journal
        .run("test.carol_restricted_land", move |store| {
            store.insert_task(
                &NewTask {
                    id: "task-carol-2".to_owned(),
                    user_id: uid,
                    artist_name: "Air".to_owned(),
                    album_title: "Talkie Walkie".to_owned(),
                    release_group_mbid: "66666666-6666-4666-8666-666666666666".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1.0,
            )?;
            store.transition_task("task-carol-2", TaskStatus::Partial, 2.0, None)?;
            assert!(store.complete_after_manual_import("task-carol-2", 3.0)?);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        count_outbox(&carol_target_id, "request_ready"),
        0,
        "restricted user with asked holding must NOT receive request_ready before admin approval"
    );
    assert_eq!(
        count_outbox(&admin_target_id, "approval_waiting"),
        approval_before_held + 2
    );

    // decide_library_adds: approve alb-carol-2 -> emits request_ready; reject alb-carol-1 -> emits request_decided.
    let (st, dec_adds) = app
        .call(
            "POST",
            &format!(
                "/api/v3/requests/approvals/library-adds/{}/decide",
                carol.user_id
            ),
            &admin_h,
            Some(json!({
                "approve_ids": ["alb-carol-2"],
                "reject_ids": ["alb-carol-1"]
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{dec_adds}");
    assert_eq!(count_outbox(&carol_target_id, "request_ready"), 1);
    assert_eq!(count_outbox(&carol_target_id, "request_decided"), 1);

    // 9. import_held via HeldRows::hold + record_import_held.
    let notifications = app.state().notifications.sink();
    let held_uid = alice.user_id.clone();
    app.state()
        .library
        .db
        .write(Lane::Background, "test.import_held", move |tx| {
            let entry = NewEntry {
                user_id: Some(held_uid),
                origin: EntryOrigin::Download,
                key: GroupKey::Task("task-held-1".to_owned()),
                release_group_mbid: Some("rg-held-1".to_owned()),
                recording_mbid: None,
                drop_item_id: None,
                artist_name: Some("Boards of Canada".to_owned()),
                album_title: Some("Music Has the Right to Children".to_owned()),
            };
            let files = vec![NewFile::new(
                HeldRoot::Held,
                "01.flac",
                Reason::WeakMatch,
                "soulseek",
            )];
            let (entry_id, recorded) = HeldRows::new(tx).hold(&entry, &files, 1_000)?;
            record_import_held(
                tx,
                notifications.as_ref(),
                entry_id,
                &entry,
                &files,
                &recorded,
            )
        })
        .await
        .unwrap();
    assert_eq!(count_outbox(&admin_target_id, "import_held"), 1);

    // 8. follow_release_out: a followed artist's release is told once, on
    // its day, to each follower who switched it on, but not to one whose
    // follow asked for its download. A release dated later waits for its
    // day, and one out more than a week before is never told.
    for (hdr, on) in [(&alice_h, true), (&bob_h, false), (&carol_h, true)] {
        let (st, _) = app
            .call(
                "PATCH",
                "/api/v3/me/notifications/events",
                hdr,
                Some(json!({
                    "request_ready": true,
                    "request_failed": true,
                    "request_decided": true,
                    "wanted_arrived": true,
                    "follow_release_queued": true,
                    "follow_release_out": on,
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
    }
    for who in [&alice.user_id, &bob.user_id, &carol.user_id] {
        app.seed_with(
            "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
             artist_name, auto_download, followed_at, updated_at) \
             VALUES (?1, 'ar-out', 'ar-out', 'Willow Fen', 0, 1, 1)",
            [who],
        )
        .await;
    }
    app.seed_with(
        "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, \
         artist_name, album_title, status, user_id, requested_at) \
         VALUES ('rg-out-today', 'rg-out-today', 'album', 'follow', 'Willow Fen', \
         'Harbour Lights', 'queued', ?1, 1)",
        [&carol.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO acquire_new_release_feed (release_group_mbid_lower, release_group_mbid, \
         artist_mbid_lower, artist_name, title, primary_type, first_release_date, discovered_at) \
         VALUES ('rg-out-today', 'rg-out-today', 'ar-out', 'Willow Fen', 'Harbour Lights', \
                 'Album', '2026-07-01', 1), \
                ('rg-out-later', 'rg-out-later', 'ar-out', 'Willow Fen', 'Salt Road', \
                 'Single', '2026-07-02', 1), \
                ('rg-out-old', 'rg-out-old', 'ar-out', 'Willow Fen', 'Copper Sky', \
                 'Album', '2026-06-20', 1)",
        [] as [&str; 0],
    )
    .await;
    let follows = &app.state().acquire.requests.follows;
    assert_eq!(follows.announce_released("2026-07-01").await.unwrap(), 1);
    assert_eq!(
        follows.announce_released("2026-07-01").await.unwrap(),
        0,
        "told once"
    );
    assert_eq!(count_outbox(&alice_target_id, "follow_release_out"), 1);
    assert_eq!(
        count_outbox(&bob_target_id, "follow_release_out"),
        0,
        "switched off"
    );
    assert_eq!(
        count_outbox(&carol_target_id, "follow_release_out"),
        0,
        "the follow that asked for it hears follow_release_queued"
    );
    let payload: String = app
        .db()
        .query_row(
            "SELECT payload_json FROM app_notification_outbox \
             WHERE target_id = ?1 AND event_kind = 'follow_release_out'",
            [&alice_target_id],
            |r| r.get(0),
        )
        .unwrap();
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(
        (&payload["artist"], &payload["title"], &payload["detail"]),
        (
            &json!("Willow Fen"),
            &json!("Harbour Lights"),
            &json!("album")
        )
    );
    assert_eq!(follows.announce_released("2026-07-02").await.unwrap(), 1);
    assert_eq!(count_outbox(&alice_target_id, "follow_release_out"), 2);
    assert_eq!(count_outbox(&carol_target_id, "follow_release_out"), 1);
    let unannounced: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM acquire_new_release_feed \
             WHERE release_group_mbid_lower LIKE 'rg-out-%' AND announced_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        unannounced, 1,
        "a release out more than a week before is left"
    );

    handle.abort();
    app.stop().await;
}

#[tokio::test]
async fn ntfy_and_webhook_refuse_masked_secret_on_origin_change() {
    let (port1, mock1, h1) = start_mock_receiver().await;
    let (port2, mock2, h2) = start_mock_receiver().await;
    let app = TestApp::start_configured("notify-origin-guard", |c| c.with_test_hooks()).await;
    let admin = app.login_admin().await;
    let admin_h = [("authorization", admin.as_str())];
    let alice = app.login_user("alice").await;
    let alice_h = [("authorization", alice.authorization.as_str())];

    let ntfy_secret = "tok-ntfy-origin-secret";
    let (st, saved) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": true,
                "ntfy_server": format!("http://127.0.0.1:{port1}"),
                "ntfy_allow_lan": true,
                "ntfy_token": ntfy_secret,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{saved}");

    // Configure Alice's ntfy target and enqueue an outbox row.
    let (st, view) = app
        .call(
            "PUT",
            "/api/v3/me/notifications/targets/ntfy",
            &alice_h,
            Some(json!({ "ntfy_topic": "alice-origin-topic" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let sink = app.state().notifications.sink();
    let uid = alice.user_id.clone();
    app.state()
        .library
        .db
        .write(Lane::Foreground, "test.enqueue_origin_guard", move |tx| {
            sink.record(
                tx,
                NotificationEvent {
                    kind: NotificationEventKind::RequestReady,
                    audience: NotificationAudience::Users(vec![uid]),
                    dedupe_key: "origin-guard-row".to_owned(),
                    payload: NotificationPayload {
                        artist: Some("Sun Ra".to_owned()),
                        title: Some("Lanquidity".to_owned()),
                        ..Default::default()
                    },
                },
            )
        })
        .await
        .unwrap();

    // Cross-origin ntfy probe with mask (and padded mask) must fail closed 400 with 0 hits on port2.
    for masked in ["********", "  ********  "] {
        let (st, err) = app
            .call(
                "POST",
                "/api/v3/settings/notifications/test",
                &admin_h,
                Some(json!({
                    "ntfy_server": format!("http://127.0.0.1:{port2}"),
                    "ntfy_allow_lan": true,
                    "ntfy_token": masked,
                    "topic": "probe-topic",
                })),
            )
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
        assert_eq!(err["error"]["details"]["field"], "ntfy_token", "{err}");
        assert!(!err.to_string().contains(ntfy_secret));
        assert!(!err.to_string().contains(&port2.to_string()));
    }
    assert!(
        mock2.take_posts().is_empty(),
        "attacker ntfy host must receive zero HTTP requests"
    );

    // Cross-origin ntfy save with mask must fail closed 400 and NEVER pause Alice's target or sweep outbox.
    let (st, err) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": true,
                "ntfy_server": format!("http://127.0.0.1:{port2}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "********",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["details"]["field"], "ntfy_token", "{err}");
    let (st, alice_view) = app
        .call("GET", "/api/v3/me/notifications", &alice_h, None)
        .await;
    assert_eq!(st, StatusCode::OK, "{alice_view}");
    assert_eq!(
        alice_view["ntfy"]["enabled"], true,
        "rejected 400 save must not pause user ntfy targets"
    );
    let outbox_rows: i64 = app
        .db()
        .query_row("SELECT COUNT(*) FROM app_notification_outbox", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        outbox_rows, 1,
        "rejected 400 save must not sweep pending ntfy outbox"
    );

    // Same-origin ntfy probe with mask succeeds and sends the stored Bearer token.
    app.state().auth.limits.reset();
    let (st, ok_probe) = app
        .call(
            "POST",
            "/api/v3/settings/notifications/test",
            &admin_h,
            Some(json!({
                "ntfy_server": format!("http://127.0.0.1:{port1}/"),
                "ntfy_allow_lan": true,
                "ntfy_token": "********",
                "topic": "same-origin",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{ok_probe}");
    assert_eq!(ok_probe["ok"], true, "{ok_probe}");
    let posts = mock1.take_posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].headers.get(header::AUTHORIZATION).unwrap(),
        &format!("Bearer {ntfy_secret}")
    );

    // Admin webhook: cross-origin URL update with masked signing secret must fail closed 400.
    let hook_secret = "hmac-origin-secret-1";
    let (st, created) = app
        .call(
            "POST",
            "/api/v3/admin/notifications",
            &admin_h,
            Some(json!({
                "name": "Signed Hook",
                "kind": "webhook",
                "url": format!("http://127.0.0.1:{port1}/ops"),
                "secret": hook_secret,
                "allow_lan": true,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": false, "album_upgraded": false }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let hook_id = created["id"].as_str().unwrap().to_owned();

    let (st, err) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/notifications/{hook_id}"),
            &admin_h,
            Some(json!({
                "name": "Signed Hook",
                "kind": "webhook",
                "url": format!("http://127.0.0.1:{port2}/steal"),
                "secret": "********",
                "allow_lan": true,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": false, "album_upgraded": false }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["details"]["field"], "secret", "{err}");
    assert!(!err.to_string().contains(hook_secret));
    assert!(!err.to_string().contains(&port2.to_string()));

    // Same-origin webhook path update with masked secret succeeds and preserves HMAC signing.
    let (st, updated) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/notifications/{hook_id}"),
            &admin_h,
            Some(json!({
                "name": "Signed Hook",
                "kind": "webhook",
                "url": format!("http://127.0.0.1:{port1}/ops-v2"),
                "secret": "********",
                "allow_lan": true,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": false, "album_upgraded": false }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{updated}");
    assert_eq!(updated["has_secret"], true);

    let (st, test_hook) = app
        .call(
            "POST",
            &format!("/api/v3/admin/notifications/test/{hook_id}"),
            &admin_h,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{test_hook}");
    assert_eq!(test_hook["ok"], true, "{test_hook}");
    let hook_posts = mock1.take_posts();
    assert_eq!(hook_posts.len(), 1);
    assert_eq!(hook_posts[0].path, "/ops-v2");
    assert!(
        hook_posts[0]
            .headers
            .contains_key("x-droppedneedle-signature")
    );

    // Cross-origin webhook update clearing the secret succeeds.
    let (st, moved) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/notifications/{hook_id}"),
            &admin_h,
            Some(json!({
                "name": "Signed Hook",
                "kind": "webhook",
                "url": format!("http://127.0.0.1:{port2}/moved"),
                "secret": "",
                "allow_lan": true,
                "enabled": true,
                "events": { "approval_waiting": true, "import_held": false, "album_upgraded": false }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{moved}");
    assert_eq!(moved["has_secret"], false);

    h1.abort();
    h2.abort();
    app.stop().await;
}

/// Verifies notification store error hygiene:
/// 1. Non-busy DB failure in commit_delivered after HTTP 200 fails with
///    DELIVERY_COMMIT_FAILED and never re-POSTs duplicate webhooks.
/// 2. record_failure errors on 404/401 propagate instead of silently dropping
///    strikes/auto-pause while marking the job TARGET_REFUSED.
/// 3. jobs.cancel errors during target deletion roll back the transaction so
///    the target is not deleted while leaving an orphaned live job.
#[tokio::test]
async fn deliver_preserves_busy_record_failure_and_avoids_non_busy_spin() {
    let (port, mock, handle) = start_mock_receiver().await;
    let app = TestApp::start_configured("notify-hygiene", |c| c.with_test_hooks()).await;
    let admin = app.login_admin().await;
    let admin_h = [("authorization", admin.as_str())];

    let (st, _) = app
        .call(
            "PUT",
            "/api/v3/settings/notifications",
            &admin_h,
            Some(json!({
                "enabled": true,
                "ntfy_server": format!("http://127.0.0.1:{port}"),
                "ntfy_allow_lan": true,
                "ntfy_token": "",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    // Helper to create an admin webhook target.
    let create_hook = |name: &'static str, path: &'static str| {
        let app = &app;
        async move {
            let (st, body) = app
                .call(
                    "POST",
                    "/api/v3/admin/notifications",
                    &admin_h,
                    Some(json!({
                        "name": name,
                        "kind": "webhook",
                        "url": format!("http://127.0.0.1:{port}{path}"),
                        "allow_lan": true,
                        "enabled": true,
                        "events": {
                            "approval_waiting": true,
                            "import_held": false,
                            "album_upgraded": false
                        }
                    })),
                )
                .await;
            assert_eq!(st, StatusCode::CREATED, "{body}");
            body["id"].as_str().unwrap().to_owned()
        }
    };

    let kit = app.state().jobs.scripted().unwrap();
    let queue = app.state().jobs.queue().clone();
    let exec_sql = |sql: &'static str| {
        let db = app.state().library.db.clone();
        async move {
            db.write(Lane::Foreground, "test.ddl", move |tx| {
                tx.execute_batch(sql)?;
                Ok::<_, DbError>(())
            })
            .await
            .unwrap();
        }
    };

    // Case 1: Non-busy error during commit_delivered after HTTP 200 halts retries
    // with DELIVERY_COMMIT_FAILED and sends only 1 HTTP POST.
    let commit_id = create_hook("Commit Fail Hook", "/commit-fail").await;
    exec_sql(
        "CREATE TRIGGER test_fail_commit_delivered \
         BEFORE UPDATE OF last_sent_at ON app_notification_targets \
         WHEN NEW.id = (SELECT id FROM app_notification_targets WHERE name = 'Commit Fail Hook') \
         BEGIN SELECT RAISE(ABORT, 'simulated commit failure'); END;",
    )
    .await;

    mock.set_response(StatusCode::OK, "application/json", None);
    let sink = app.state().notifications.sink();
    app.state()
        .library
        .db
        .write(Lane::Foreground, "test.commit_fail", move |tx| {
            sink.record(
                tx,
                NotificationEvent {
                    kind: NotificationEventKind::ApprovalWaiting,
                    audience: NotificationAudience::Admins,
                    dedupe_key: "commit-fail-1".to_owned(),
                    payload: NotificationPayload::default(),
                },
            )
        })
        .await
        .unwrap();

    kit.clock().set(kit.clock().now_ms() + 3_000);
    queue.wake();

    app.until(
        "commit failure halts job with DELIVERY_COMMIT_FAILED",
        || async {
            let status = queue
                .latest(NOTIFY_DELIVER_KIND, &commit_id)
                .await
                .ok()
                .flatten()?;
            (status.state == JobState::Failed).then_some(status)
        },
    )
    .await;
    let failed_job = queue
        .latest(NOTIFY_DELIVER_KIND, &commit_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        failed_job.last_error.as_deref(),
        Some("DELIVERY_COMMIT_FAILED")
    );
    assert_eq!(
        mock.take_posts().len(),
        1,
        "non-busy commit error after HTTP 200 must never re-POST duplicate webhooks"
    );
    exec_sql("DROP TRIGGER test_fail_commit_delivered;").await;
    let (st, _) = app
        .call(
            "DELETE",
            &format!("/api/v3/admin/notifications/{commit_id}"),
            &admin_h,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Case 2: record_failure error on HTTP 404 must not be swallowed into
    // TARGET_REFUSED while leaving the target enabled.
    let fail_rec_id = create_hook("Record Fail Hook", "/record-fail").await;
    exec_sql(
        "CREATE TRIGGER test_fail_record_failure \
         BEFORE UPDATE OF consecutive_failures ON app_notification_targets \
         WHEN NEW.id = (SELECT id FROM app_notification_targets WHERE name = 'Record Fail Hook') \
         BEGIN SELECT RAISE(ABORT, 'simulated record_failure error'); END;",
    )
    .await;

    mock.set_response(StatusCode::NOT_FOUND, "text/plain", None);
    let sink = app.state().notifications.sink();
    app.state()
        .library
        .db
        .write(Lane::Foreground, "test.record_fail", move |tx| {
            sink.record(
                tx,
                NotificationEvent {
                    kind: NotificationEventKind::ApprovalWaiting,
                    audience: NotificationAudience::Admins,
                    dedupe_key: "record-fail-1".to_owned(),
                    payload: NotificationPayload::default(),
                },
            )
        })
        .await
        .unwrap();

    kit.clock().set(kit.clock().now_ms() + 3_000);
    queue.wake();

    app.until(
        "record_failure error surfaces as STORE_ERROR retry",
        || async {
            let status = queue
                .latest(NOTIFY_DELIVER_KIND, &fail_rec_id)
                .await
                .ok()
                .flatten()?;
            (status.attempts >= 1 && status.last_error.is_some()).then_some(status)
        },
    )
    .await;
    let after_err = queue
        .latest(NOTIFY_DELIVER_KIND, &fail_rec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after_err.state,
        JobState::Queued,
        "propagated record_failure error must retry rather than silently finishing as TARGET_REFUSED: {after_err:?}"
    );
    assert_eq!(
        after_err.last_error.as_deref(),
        Some("STORE_ERROR"),
        "non-busy record_failure error must spend bounded retry attempt: {after_err:?}"
    );
    exec_sql("DROP TRIGGER test_fail_record_failure;").await;

    // Case 3: jobs.cancel failure during delete_admin_target must roll back
    // the transaction rather than deleting the target with a live orphaned job.
    exec_sql(
        "CREATE TRIGGER test_fail_job_cancel \
         BEFORE DELETE ON durable_jobs \
         BEGIN SELECT RAISE(ABORT, 'simulated cancel failure'); END;",
    )
    .await;
    let (st, _) = app
        .call(
            "DELETE",
            &format!("/api/v3/admin/notifications/{fail_rec_id}"),
            &admin_h,
            None,
        )
        .await;
    assert_eq!(
        st,
        StatusCode::INTERNAL_SERVER_ERROR,
        "jobs.cancel error must fail target deletion instead of being ignored"
    );
    let still_present: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM app_notification_targets WHERE id = ?1",
            [&fail_rec_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        still_present, 1,
        "failed jobs.cancel must roll back target deletion"
    );
    exec_sql("DROP TRIGGER test_fail_job_cancel;").await;

    handle.abort();
    app.stop().await;
}

/// `ImportHeld` notifications surface the forensic hold reason and detail
/// across ntfy, Discord, and generic webhook payloads.
#[test]
fn import_held_notification_includes_forensic_reason_and_detail() {
    use droppedneedle::notifications::format::{
        DecodedOutboxItem, format_discord, format_ntfy, format_webhook,
    };

    let item = DecodedOutboxItem {
        kind: NotificationEventKind::ImportHeld,
        payload: NotificationPayload {
            artist: Some("Test Artist".to_owned()),
            title: Some("Forensics Album".to_owned()),
            reason: Some("suspect_transcode".to_owned()),
            detail: Some("cutoff around 16.0 kHz (88% confidence)".to_owned()),
            ..Default::default()
        },
    };
    let ntfy = format_ntfy(std::slice::from_ref(&item));
    assert!(
        ntfy.body.contains("suspect lossy transcode") && ntfy.body.contains("16.0 kHz"),
        "ntfy body must include forensic reason and detail: {}",
        ntfy.body
    );

    let discord = format_discord(std::slice::from_ref(&item));
    assert!(
        discord.content.contains("suspect lossy transcode") && discord.content.contains("16.0 kHz"),
        "discord content must include forensic reason and detail: {}",
        discord.content
    );

    let webhook = format_webhook(&[item], 1_700_000_000);
    let summary = webhook["summary"].as_str().unwrap_or_default();
    assert!(
        summary.contains("suspect lossy transcode") && summary.contains("16.0 kHz"),
        "webhook summary must include forensic reason and detail: {summary}"
    );
}
