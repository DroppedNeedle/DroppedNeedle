//! Sonos Cloud Control integration tests:
//! - Browser-bound OAuth (`SONOS_STATE_COOKIE` cross-user CSRF rejection,
//!   missing cookie, single-use state replay, `Cache-Control: no-store` on
//!   start and callback), sealed `user_connections` storage never plaintext
//!   JSON, lost-key rows treated as unlinked, and disconnect revocation.
//! - Cloud Queue v2.3 (`context`, `itemWindow`, `version`, `timePlayed`,
//!   `media`, `cover`), short-TTL singleflight room cache, S2 24-bit ceiling,
//!   `MAY_PLAY` revocation and unavailable-item tombstones, TTL expiry,
//!   kill-switch revocation, and singleflight token refresh.
//! - Exact SHA-256 `X-Sonos-Event-Signature` webhook verification (valid and
//!   tampered), event updates and SSE broadcasts, plus `/sonos/q/*`
//!   query-token log redaction and `503 Retry-After` preservation.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use base64::Engine as _;
use droppedneedle::middleware::{Boundary, request_scope};
use droppedneedle_auth::Principal;
use droppedneedle_auth::users::models::{LibraryMode, LibrarySetting};
use droppedneedle_auth::users::roles::Role;
use droppedneedle_compat::speakers::media_routes::sign_item_token;
use droppedneedle_compat::speakers::sonos_cloud::cloud_queue;
use droppedneedle_compat::speakers::sonos_cloud::{MAX_PENDING_STATES, STATE_TTL_MS};
use droppedneedle_compat::speakers::transport::{SpeakerError, SpeakerTransportKind};
use droppedneedle_compat::speakers::{PAUSED_IDLE_TTL_MS, SpeakerService};
use droppedneedle_compat::test_support::{
    active_session_count, backdate_sonos_session_activity, consume_sonos_pending,
    expire_sonos_session, invalidate_cloud_room_cache, link_sonos_cloud, seed_sonos_cloud_session,
    session_first_item_secret, set_session_first_track_with_album, set_sonos_session_playing,
    sonos_session_last_activity, store_sonos_pending, with_broken_user_reads,
};
use droppedneedle_kernel::events::Subscription;
use droppedneedle_providers::sonos::TokenGrant;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use tower::ServiceExt as _;
use tracing_subscriber::layer::SubscriberExt as _;

use crate::common::TestApp;

const KEY: &str = "sonos-key";
const SECRET: &str = "sonos-secret";
const SPEAKER_ORIGIN: &str = "https://speakers.example.com";

#[derive(Clone)]
struct LoadGate {
    reached: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
}

#[derive(Clone, Default)]
struct MockCloud {
    calls: Arc<Mutex<Vec<(String, String, Value)>>>,
    exchange_count: Arc<AtomicUsize>,
    refresh_count: Arc<AtomicUsize>,
    token_count: Arc<AtomicUsize>,
    session_count: Arc<AtomicUsize>,
    group_requests: Arc<AtomicUsize>,
    last_authorization: Arc<Mutex<String>>,
    fail_load_queue: Arc<AtomicBool>,
    fail_subscription: Arc<AtomicBool>,
    load_gate: Arc<Mutex<Option<LoadGate>>>,
}

impl MockCloud {
    fn calls(&self) -> Vec<(String, String, Value)> {
        self.calls.lock().expect("calls lock").clone()
    }

    fn reset(&self) {
        self.calls.lock().expect("calls lock").clear();
        self.group_requests.store(0, Ordering::SeqCst);
        self.fail_load_queue.store(false, Ordering::SeqCst);
        self.fail_subscription.store(false, Ordering::SeqCst);
        *self.load_gate.lock().expect("gate lock") = None;
    }

    fn count(&self, method: &str, path_contains: &str) -> usize {
        self.calls()
            .iter()
            .filter(|(m, p, _)| m == method && p.contains(path_contains))
            .count()
    }

    fn find_body(&self, path_contains: &str) -> Option<Value> {
        self.calls()
            .into_iter()
            .find(|(_, p, _)| p.contains(path_contains))
            .map(|(_, _, body)| body)
    }

    fn authorization(&self) -> String {
        self.last_authorization.lock().expect("auth lock").clone()
    }
}

async fn mock_cloud(State(cloud): State<MockCloud>, request: Request) -> Response {
    let method = request.method().to_string();
    let path = request.uri().path().to_owned();
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    *cloud.last_authorization.lock().expect("auth lock") = authorization.clone();
    let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    if path.ends_with("/oauth/access") {
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{KEY}:{SECRET}"))
        );
        if authorization != expected {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        cloud.exchange_count.fetch_add(1, Ordering::SeqCst);
        let form: Vec<(String, String)> = url::form_urlencoded::parse(&body).into_owned().collect();
        let grant_type = form
            .iter()
            .find(|(key, _)| key == "grant_type")
            .map_or("", |(_, value)| value.as_str());
        if grant_type == "refresh_token" {
            cloud.refresh_count.fetch_add(1, Ordering::SeqCst);
        }
        let n = cloud.token_count.fetch_add(1, Ordering::SeqCst) + 1;
        return axum::Json(json!({
            "access_token": format!("token-{n}"),
            "refresh_token": format!("refresh-{n}"),
            "expires_in": 86_400,
        }))
        .into_response();
    }
    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let relative = path
        .split_once("/control/api/v1")
        .map_or(path.as_str(), |(_, rest)| rest)
        .replace("%3A", ":")
        .replace("%3a", ":");
    cloud
        .calls
        .lock()
        .expect("calls lock")
        .push((method.clone(), relative.clone(), json.clone()));
    if !authorization.starts_with("Bearer token-") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if relative == "/households" {
        cloud.group_requests.fetch_add(1, Ordering::SeqCst);
        return axum::Json(json!({"households": [{"id": "home"}]})).into_response();
    }
    if relative == "/households/home/groups" {
        cloud.group_requests.fetch_add(1, Ordering::SeqCst);
        return axum::Json(json!({
            "groups": [
                {
                    "id": "RINCON_TV:1",
                    "name": "TV",
                    "coordinatorId": "RINCON_TV",
                    "playbackState": "PLAYBACK_STATE_IDLE",
                    "playerIds": ["RINCON_TV"]
                },
                {
                    "id": "RINCON_KITCHEN:1",
                    "name": "Kitchen",
                    "coordinatorId": "RINCON_KITCHEN",
                    "playbackState": "PLAYBACK_STATE_IDLE",
                    "playerIds": ["RINCON_KITCHEN"]
                }
            ]
        }))
        .into_response();
    }
    if method == "POST"
        && relative.starts_with("/groups/")
        && relative.ends_with("/playbackSession")
    {
        let n = cloud.session_count.fetch_add(1, Ordering::SeqCst) + 1;
        return axum::Json(json!({"sessionId": format!("ps-{n}")})).into_response();
    }
    if method == "POST" && relative.ends_with("/subscription") {
        if cloud.fail_subscription.load(Ordering::SeqCst) {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        return axum::Json(json!({})).into_response();
    }
    if relative.ends_with("/loadCloudQueue") {
        if cloud.fail_load_queue.load(Ordering::SeqCst) {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let gate = cloud.load_gate.lock().expect("gate lock").clone();
        if let Some(gate) = gate {
            gate.reached.add_permits(1);
            let _ = gate.release.acquire().await;
        }
        return axum::Json(json!({})).into_response();
    }
    axum::Json(json!({})).into_response()
}

async fn spawn_mock_cloud() -> (String, MockCloud) {
    let cloud = MockCloud::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("mock binds");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let router = Router::new().fallback(mock_cloud).with_state(cloud.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (origin, cloud)
}

fn outbound_with(origin: &str) -> droppedneedle::bootstrap::Outbound {
    droppedneedle::bootstrap::Outbound {
        sonos_control: format!("{origin}/control/api/v1"),
        sonos_login: format!("{origin}/login/v3"),
        ..crate::common::closed_outbound()
    }
}

async fn enable_cloud(app: &TestApp, admin_auth: &str, enabled: bool) {
    let (status, _, body) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth)],
            Some(json!({
                "local_enabled": false,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "",
                "cloud_enabled": enabled,
                "client_id": KEY,
                "client_secret": SECRET,
                "speaker_address": SPEAKER_ORIGIN
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "save sonos cloud settings: {}",
        String::from_utf8_lossy(&body)
    );
}

async fn start_oauth(app: &TestApp, auth: &str) -> (String, String) {
    let (status, headers, body) = app
        .raw(
            "POST",
            "/api/v3/sonos/oauth/start",
            &[("authorization", auth)],
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "start oauth: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers.get(header::PRAGMA).and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    let set_cookies: Vec<String> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect();
    let cookie_pair = set_cookies
        .iter()
        .find(|c| c.starts_with("droppedneedle_sonos_state="))
        .expect("plain sonos state cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned();
    assert!(
        set_cookies
            .iter()
            .any(|c| c.contains("droppedneedle_sonos_state=") && c.contains("HttpOnly")),
        "state cookie must be HttpOnly: {set_cookies:?}"
    );
    let json: Value = serde_json::from_slice(&body).expect("json");
    let auth_url = url::Url::parse(json["auth_url"].as_str().expect("auth_url")).expect("url");
    let state = auth_url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .expect("state query")
        .1
        .into_owned();
    (state, cookie_pair)
}

fn nonce_from_cookie(cookie_pair: &str) -> String {
    cookie_pair
        .split_once('=')
        .and_then(|(_, value)| value.split_once('.'))
        .map(|(_, nonce)| nonce.to_owned())
        .expect("binding cookie carries a nonce")
}

async fn sonos_row(app: &TestApp, user_id: &str) -> Option<String> {
    use droppedneedle_kernel::db::DbError;
    use rusqlite::OptionalExtension as _;
    let user_id = user_id.to_owned();
    app.state()
        .library
        .db
        .read("test.sonos.link", move |conn| {
            conn.query_row(
                "SELECT connection_data FROM user_connections \
                 WHERE user_id = ?1 AND service = 'sonos'",
                [user_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
        .expect("read sonos link")
}

async fn seed_local_track(
    app: &TestApp,
    id: &str,
    filename: &str,
    album_id: &str,
    format: &str,
    sample_rate: i64,
    bit_depth: i64,
) {
    let music_dir = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music_dir).expect("music dir");
    let fixture = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/library/flac_full_01.flac"
    ))
    .expect("flac fixture");
    let file_path = music_dir.join(filename);
    std::fs::write(&file_path, &fixture).expect("write flac");
    let file_size = fixture.len() as i64;
    let abs = file_path.to_string_lossy().into_owned();
    app.seed(format!(
        "INSERT OR IGNORE INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('art-sonos', 'Boards of Canada', 'boards of canada', 'group', 0, 0); \
         INSERT OR IGNORE INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, \
         grouping_source, created_at, updated_at) \
         VALUES ('{album_id}', 'root-1', 'g-{album_id}', 'Geogaddi', 'geogaddi', 'art-sonos', 'manual', 0, 0); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, \
         file_format, sample_rate, bit_depth, channels, duration_seconds, ingest_source, imported_at, \
         membership_source, availability) \
         VALUES ('{id}', '{album_id}', 'root-1', '{abs}', '{filename}', 'h-{id}', {file_size}, 0, 's', \
         'Music & <Math>', 'music math', 'Geogaddi', 'geogaddi', '{format}', {sample_rate}, {bit_depth}, 2, 180.0, \
         'scan', 0, 'automatic', 'indexed');"
    ))
    .await;
}

fn tiny_jpeg() -> &'static [u8] {
    &[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06,
        0x05, 0x08, 0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0A, 0x0C, 0x14, 0x0D, 0x0C, 0x0B, 0x0B,
        0x0C, 0x19, 0x12, 0x13, 0x0F, 0x14, 0x1D, 0x1A, 0x1F, 0x1E, 0x1D, 0x1A, 0x1C, 0x1C, 0x20,
        0x24, 0x2E, 0x27, 0x20, 0x22, 0x2C, 0x23, 0x1C, 0x1C, 0x28, 0x37, 0x29, 0x2C, 0x30, 0x31,
        0x34, 0x34, 0x34, 0x1F, 0x27, 0x39, 0x3D, 0x38, 0x32, 0x3C, 0x2E, 0x33, 0x34, 0x32, 0xFF,
        0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00,
        0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x09, 0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x08,
        0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xD2, 0xCF, 0x20, 0xFF, 0xD9,
    ]
}

async fn saw_event(sub: &mut Subscription, name: &str, needle: &str) -> bool {
    while let Ok(Some(frame)) =
        tokio::time::timeout(std::time::Duration::from_millis(100), sub.next()).await
    {
        if frame.name() == name && frame.data().contains(needle) {
            return true;
        }
    }
    false
}

fn event_signature(
    seq: &str,
    namespace: &str,
    kind: &str,
    target_kind: &str,
    target: &str,
) -> String {
    let mut hash = Sha256::new();
    for value in [seq, namespace, kind, target_kind, target] {
        hash.update(value.as_bytes());
    }
    hash.update(KEY.as_bytes());
    hash.update(SECRET.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash.finalize())
}

fn assert_sonos_state_cookie_cleared(headers: &HeaderMap) {
    let set_cookies: Vec<&str> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert!(
        set_cookies.iter().any(|cookie| {
            cookie.starts_with("droppedneedle_sonos_state=;") && cookie.contains("Max-Age=0")
        }),
        "plain Sonos state cookie must clear: {set_cookies:?}"
    );
    assert!(
        set_cookies.iter().any(|cookie| {
            cookie.starts_with("__Secure-droppedneedle_sonos_state=;")
                && cookie.contains("Max-Age=0")
        }),
        "secure Sonos state cookie must clear: {set_cookies:?}"
    );
}

async fn wait_no_active_sessions(service: &SpeakerService) {
    for _ in 0..200 {
        if active_session_count(service).await == 0 {
            return;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(active_session_count(service).await, 0);
}

#[tokio::test]
async fn sonos_cloud_oauth_csrf_no_store_sealed_tokens_and_disconnect() {
    let (origin, cloud) = spawn_mock_cloud().await;
    let app = TestApp::start_with("sonos-cloud-oauth", outbound_with(&origin)).await;
    let admin = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let bob = app.login_user("bob").await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();
    let alice_principal = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    assert!(
        service
            .list_rooms(&alice_principal, false)
            .await
            .expect("unlinked rooms")
            .is_empty()
    );

    // Browser origin mismatch is refused before any state is stored.
    let (status, _, _) = app
        .raw(
            "POST",
            "/api/v3/sonos/oauth/start",
            &[
                ("authorization", alice.authorization.as_str()),
                ("origin", "https://evil.example"),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A mismatched Referer alone is validated too, not skipped.
    let (status, _, _) = app
        .raw(
            "POST",
            "/api/v3/sonos/oauth/start",
            &[
                ("authorization", alice.authorization.as_str()),
                ("referer", "https://evil.example/start"),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Unparseable Origin and Referer headers fail closed instead of skipping
    // the cookie-jar preflight.
    for (name, value) in [("origin", "null"), ("referer", "null")] {
        let (status, _, _) = app
            .raw(
                "POST",
                "/api/v3/sonos/oauth/start",
                &[
                    ("authorization", alice.authorization.as_str()),
                    (name, value),
                ],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {value}");
    }

    let (alice_state, alice_cookie) = start_oauth(&app, &alice.authorization).await;
    let (_bob_state, bob_cookie) = start_oauth(&app, &bob.authorization).await;
    assert_eq!(cloud.exchange_count.load(Ordering::SeqCst), 0);

    // Cross-user CSRF: Alice's state with Bob's cookie must fail before Sonos.
    let uri = format!("/api/v3/sonos/oauth/callback?code=code-1&state={alice_state}");
    let (status, headers, _) = app
        .raw("GET", &uri, &[("cookie", bob_cookie.as_str())], None)
        .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/profile?sonos=error&reason=state")
    );
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(cloud.exchange_count.load(Ordering::SeqCst), 0);

    // Missing cookie is rejected the same way.
    let (status, headers, _) = app.raw("GET", &uri, &[], None).await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/profile?sonos=error&reason=state")
    );

    // Valid browser-bound callback exchanges once and seals the tokens.
    let (status, headers, _) = app
        .raw("GET", &uri, &[("cookie", alice_cookie.as_str())], None)
        .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/profile?sonos=connected")
    );
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers.get(header::PRAGMA).and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    assert_sonos_state_cookie_cleared(&headers);
    assert_eq!(cloud.exchange_count.load(Ordering::SeqCst), 1);
    assert!(cloud.authorization().starts_with("Basic "));

    // Saving the link invalidates Alice's cached unlinked room list.
    let rooms = service
        .list_rooms(&alice_principal, false)
        .await
        .expect("linked rooms");
    assert_eq!(
        rooms.len(),
        2,
        "saving a Sonos link must drop the cached room list"
    );

    let raw = sonos_row(&app, &alice.user_id)
        .await
        .expect("sealed sonos link row");
    assert!(
        raw.starts_with("v3:"),
        "sealed row must use instance encryption: {raw}"
    );
    for plaintext in ["access_token", "token-1", "refresh-1", "refresh_token"] {
        assert!(
            !raw.contains(plaintext),
            "raw connection_data leaked plaintext {plaintext}: {raw}"
        );
    }
    assert!(!raw.trim_start().starts_with('{'));

    // Replaying the same state/cookie is single-use and does not exchange again.
    let (status, headers, _) = app
        .raw("GET", &uri, &[("cookie", alice_cookie.as_str())], None)
        .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/profile?sonos=error&reason=state")
    );
    assert_sonos_state_cookie_cleared(&headers);
    assert_eq!(cloud.exchange_count.load(Ordering::SeqCst), 1);

    // Status reports linked for Alice, not Bob.
    let (status, _, body) = app
        .raw(
            "GET",
            "/api/v3/sonos/status",
            &[("authorization", alice.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let status_json: Value = serde_json::from_slice(&body).expect("status json");
    assert_eq!(status_json["cloud_enabled"], json!(true));
    assert_eq!(status_json["cloud_linked"], json!(true));
    assert_eq!(status_json["local_enabled"], json!(false));
    assert_eq!(status_json["can_control_local"], json!(false));
    assert!(status_json["active_session"].is_null());
    let (status, _, body) = app
        .raw(
            "GET",
            "/api/v3/sonos/status",
            &[("authorization", bob.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let bob_status: Value = serde_json::from_slice(&body).expect("status json");
    assert_eq!(bob_status["cloud_linked"], json!(false));

    // A row sealed under a lost key (or damaged) reads as unlinked.
    app.seed(format!(
        "INSERT OR REPLACE INTO user_connections \
         (user_id, service, connection_data, enabled, created_at, updated_at) \
         VALUES ('{}', 'sonos', 'v3:not-a-valid-ciphertext', 1, 0, 0);",
        bob.user_id
    ))
    .await;
    let (_, _, body) = app
        .raw(
            "GET",
            "/api/v3/sonos/status",
            &[("authorization", bob.authorization.as_str())],
            None,
        )
        .await;
    let bob_status: Value = serde_json::from_slice(&body).expect("status json");
    assert_eq!(bob_status["cloud_linked"], json!(false));

    // Disconnect deletes the row and reports unlinked.
    let (status, _, _) = app
        .raw(
            "DELETE",
            "/api/v3/sonos/link",
            &[("authorization", alice.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(sonos_row(&app, &alice.user_id).await.is_none());
    assert!(
        service
            .list_rooms(&alice_principal, false)
            .await
            .expect("rooms after disconnect")
            .is_empty(),
        "disconnect must drop the cached linked room list"
    );
    let (_, _, body) = app
        .raw(
            "GET",
            "/api/v3/sonos/status",
            &[("authorization", alice.authorization.as_str())],
            None,
        )
        .await;
    let status_json: Value = serde_json::from_slice(&body).expect("status json");
    assert_eq!(status_json["cloud_linked"], json!(false));

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_play_queue_v23_media_cover_reports_cache_refresh_and_disconnect() {
    let (origin, cloud) = spawn_mock_cloud().await;
    let app = TestApp::start_with("sonos-cloud-queue", outbound_with(&origin)).await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-c1", "c1.flac", "alb-cloud", "flac", 44100, 16).await;
    seed_local_track(&app, "trk-c2", "c2.flac", "alb-cloud", "flac", 44100, 16).await;
    let cover_path = music.join("cover.jpg");
    std::fs::write(&cover_path, tiny_jpeg()).expect("write cover");
    let cover_abs = cover_path.to_string_lossy().into_owned();
    app.seed(format!(
        "INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, version, updated_at) \
         VALUES ('alb-cloud', 'folder', '{cover_abs}', 'h-cloud', 1, 0);"
    ))
    .await;

    let admin = app.login_admin().await;
    let alice = app.login_user("alice").await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();
    let principal = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    // Seed an expired access token so the first call exercises refresh.
    link_sonos_cloud(
        &service,
        &alice.user_id,
        TokenGrant {
            access_token: "expired-token".to_owned(),
            refresh_token: Some("refresh-seed".to_owned()),
            expires_in_secs: 0,
        },
    )
    .await
    .expect("seed sealed sonos link");

    // Two concurrent operations that bypass the room cache share one token refresh.
    cloud.reset();
    invalidate_cloud_room_cache(&service);
    let (first, second) = tokio::join!(
        service.list_rooms(&principal, true),
        service.list_rooms(&principal, true)
    );
    let first = first.expect("rooms one");
    let second = second.expect("rooms two");
    assert_eq!(first.len(), 2);
    assert_eq!(second.len(), 2);
    assert_eq!(cloud.refresh_count.load(Ordering::SeqCst), 1);
    assert_eq!(cloud.group_requests.load(Ordering::SeqCst), 4);
    let tv = first
        .iter()
        .find(|room| room.coordinator_id == "RINCON_TV:1")
        .expect("TV room");
    assert_eq!(tv.id, "cloud:home:RINCON_TV:1");
    assert_eq!(tv.transport, SpeakerTransportKind::SonosCloud);
    assert_eq!(tv.max_bit_depth, 24);
    assert_eq!(tv.generation.as_deref(), Some("S2"));
    assert!(!tv.can_group);

    // Short TTL cache: a second open hits no Sonos Cloud endpoint.
    cloud.reset();
    let cached = service.list_rooms(&principal, false).await.expect("cached");
    assert_eq!(cached.len(), 2);
    assert_eq!(cloud.group_requests.load(Ordering::SeqCst), 0);

    // Play on the cloud room.
    cloud.reset();
    let view = service
        .play(
            &principal,
            &tv.id,
            &["trk-c1".to_owned(), "trk-c2".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .expect("play cloud room");
    assert_eq!(view.transport, SpeakerTransportKind::SonosCloud);
    assert_eq!(view.room_name, "TV");
    assert_eq!(view.max_bit_depth, 24);
    let session_id = view.session_id.clone();
    let create_body = cloud
        .find_body("/playbackSession")
        .expect("create session call");
    assert_eq!(create_body["appId"], json!("org.droppedneedle"));
    assert_eq!(create_body["appContext"], json!(session_id));
    let load = cloud
        .find_body("loadCloudQueue")
        .expect("load cloud queue call");
    assert_eq!(
        load["queueBaseUrl"],
        json!(format!("{SPEAKER_ORIGIN}/sonos/q/{session_id}/v2.3/"))
    );
    assert!(
        load["httpAuthorization"]
            .as_str()
            .expect("auth")
            .starts_with("Bearer ")
    );
    assert_eq!(load["useHttpAuthorizationForMedia"], json!(true));
    assert_eq!(load["playOnCompletion"], json!(true));
    assert_eq!(load["positionMillis"], json!(0));
    let queue_version = load["queueVersion"].as_str().expect("version").to_owned();
    assert!(queue_version.starts_with(&format!("{}-", &session_id[..12])));
    assert_eq!(cloud.count("POST", "/playback/subscription"), 1);
    assert_eq!(cloud.count("POST", "/groupVolume/subscription"), 1);
    assert_eq!(cloud.count("POST", "/playbackMetadata/subscription"), 1);
    assert_eq!(cloud.count("POST", "/playbackSession/subscription"), 1);

    let (secret, item1) = session_first_item_secret(&service, &session_id)
        .await
        .expect("session secret");
    let queue_token = sign_item_token(&secret, &session_id, "queue", "queue");
    let auth_header = format!("Bearer {queue_token}");
    let headers = [("authorization", auth_header.as_str())];

    // context / version / itemWindow with the queue Bearer token.
    let (status, hdrs, body) = app
        .raw(
            "GET",
            &format!("/sonos/q/{session_id}/v2.3/context"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        hdrs.get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store, no-transform")
    );
    let context: Value = serde_json::from_slice(&body).expect("context json");
    assert_eq!(context["contextVersion"], json!("1"));
    assert_eq!(context["queueVersion"], json!(queue_version));
    assert_eq!(context["container"]["type"], json!("playlist"));
    assert_eq!(
        context["container"]["service"]["name"],
        json!("DroppedNeedle")
    );
    assert_eq!(context["reports"]["sendPlaybackActions"], json!(false));
    assert_eq!(context["playbackPolicies"]["canSkip"], json!(true));

    let (status, _, body) = app
        .raw(
            "GET",
            &format!("/sonos/q/{session_id}/v2.3/version?t={queue_token}"),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let version: Value = serde_json::from_slice(&body).expect("version json");
    assert_eq!(version["queueVersion"], json!(queue_version));

    let (status, _, body) = app
        .raw(
            "GET",
            &format!("/sonos/q/{session_id}/v2.3/itemWindow?itemId={item1}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let window: Value = serde_json::from_slice(&body).expect("window json");
    assert_eq!(window["includesBeginningOfQueue"], json!(true));
    assert_eq!(window["includesEndOfQueue"], json!(true));
    assert_eq!(window["queueVersion"], json!(queue_version));
    let items = window["items"].as_array().expect("items");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], json!(item1));
    assert_eq!(items[0]["deleted"], json!(false));
    assert_eq!(items[0]["track"]["name"], json!("Music & <Math>"));
    assert_eq!(items[0]["track"]["contentType"], json!("audio/flac"));
    let media_url = items[0]["track"]["mediaUrl"].as_str().expect("mediaUrl");
    assert!(media_url.contains(&format!("/sonos/q/{session_id}/media/{item1}.flac?t=")));
    let image_url = items[0]["track"]["imageUrl"].as_str().expect("imageUrl");
    assert!(image_url.contains(&format!("/sonos/q/{session_id}/cover/{item1}?t=")));

    // Media and cover serve through the query-string token.
    let media = url::Url::parse(media_url).expect("media url");
    let media_uri = format!(
        "{}{}",
        media.path(),
        media.query().map_or_else(String::new, |q| format!("?{q}"))
    );
    let (status, hdrs, bytes) = app.raw("GET", &media_uri, &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        hdrs.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("audio/flac")
    );
    assert!(!bytes.is_empty());
    let (status, hdrs, _) = app
        .raw("GET", &media_uri, &[("range", "bytes=0-3")], None)
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert!(hdrs.contains_key(header::CONTENT_RANGE));
    let (status, _, _) = app
        .raw(
            "GET",
            &format!("/sonos/q/{session_id}/media/{item1}.flac"),
            &[],
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "missing query token rejected"
    );
    let (status, _, _) = app
        .raw(
            "GET",
            &format!("/sonos/q/{session_id}/media/{item1}.flac?t=bad"),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "tampered token rejected");

    let cover = url::Url::parse(image_url).expect("cover url");
    let cover_uri = format!(
        "{}{}",
        cover.path(),
        cover.query().map_or_else(String::new, |q| format!("?{q}"))
    );
    let (status, hdrs, bytes) = app.raw("GET", &cover_uri, &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        hdrs.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/jpeg")
    );
    assert_eq!(
        hdrs.get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert!(!bytes.is_empty());
    let (status, _, _) = app
        .raw(
            "GET",
            &format!("/sonos/q/{session_id}/cover/{item1}?t=bad"),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // timePlayed updates position/current track and counts the play.
    let mut alice_events = app.state().events.subscribe(&alice.user_id);
    let (status, _, _) = app
        .raw(
            "POST",
            &format!("/sonos/q/{session_id}/v2.3/timePlayed"),
            &headers,
            Some(json!({
                "items": [{
                    "reportId": "report-1",
                    "id": item1,
                    "type": "update",
                    "positionMillis": 12_000,
                    "durationPlayedMillis": 120_000,
                    "timeSincePlaybackMillis": 0
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let active = service
        .active_session_for(&principal)
        .await
        .expect("active cloud session");
    assert_eq!(active.position_ms, 12_000);
    assert!(saw_event(&mut alice_events, "sonos_changed", "\"position_ms\":12000").await);
    let play_count: i64 = {
        use droppedneedle_kernel::db::DbError;
        app.state()
            .library
            .db
            .read("test.play.count", move |conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM library_play_history WHERE local_track_id = 'trk-c1'",
                    [],
                    |row| row.get(0),
                )
                .map_err(DbError::from)
            })
            .await
            .expect("count plays")
    };
    assert!(play_count >= 1, "timePlayed must count the play");

    // Disconnect deletes the sealed link, revokes the cloud session, and
    // calls Sonos unsubscribe + pause.
    cloud.reset();
    let mut alice_events = app.state().events.subscribe(&alice.user_id);
    let (status, _, _) = app
        .raw(
            "DELETE",
            "/api/v3/sonos/link",
            &[("authorization", alice.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(active_session_count(&service).await, 0);
    assert!(sonos_row(&app, &alice.user_id).await.is_none());
    assert_eq!(cloud.count("DELETE", "/playback/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/groupVolume/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/playbackMetadata/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/playbackSession/subscription"), 1);
    assert_eq!(cloud.count("POST", "/playback/pause"), 1);
    assert!(
        saw_event(
            &mut alice_events,
            "sonos_end",
            "\"reason\":\"disconnected\""
        )
        .await,
        "disconnect must emit SonosEnd(disconnected)"
    );
    let (status, _, _) = app
        .raw(
            "GET",
            &format!("/sonos/q/{session_id}/v2.3/context"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_may_play_ttl_kill_switch_and_webhook_signature() {
    let (origin, _cloud) = spawn_mock_cloud().await;
    let app = TestApp::start_with("sonos-cloud-security", outbound_with(&origin)).await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(
        &app,
        "trk-allow",
        "allow.flac",
        "alb-allow",
        "flac",
        44100,
        16,
    )
    .await;
    seed_local_track(&app, "trk-deny", "deny.flac", "alb-deny", "flac", 44100, 16).await;
    let cover_path = music.join("cover.jpg");
    std::fs::write(&cover_path, tiny_jpeg()).expect("write cover");
    let cover_abs = cover_path.to_string_lossy().into_owned();
    app.seed(format!(
        "INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, version, updated_at) \
         VALUES ('alb-allow', 'folder', '{cover_abs}', 'h-allow', 1, 0), \
                ('alb-deny', 'folder', '{cover_abs}', 'h-deny', 1, 0);"
    ))
    .await;

    let admin = app.login_admin().await;
    let restricted = app.login_user("restricted_listener").await;
    app.seed(format!(
        "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{}'; \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('{}', 'alb-allow', 'added', 0);",
        restricted.user_id, restricted.user_id
    ))
    .await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();
    let principal = Principal::acting_for(
        &restricted.user_id,
        Role::User,
        LibrarySetting::from_stored(LibraryMode::Own, true),
        Some("restricted_listener".to_owned()),
    );
    seed_sonos_cloud_session(
        &service,
        &restricted.user_id,
        "cloud-allow",
        "cloud:home:RINCON_TV:1",
        SPEAKER_ORIGIN,
        1,
    )
    .await;
    let (secret, item) =
        set_session_first_track_with_album(&service, "cloud-allow", "trk-allow", "alb-allow")
            .await
            .expect("allow track");
    let queue_token = sign_item_token(&secret, "cloud-allow", "queue", "queue");
    let auth_header = format!("Bearer {queue_token}");
    let headers = [("authorization", auth_header.as_str())];

    let (status, _, body) = app
        .raw(
            "GET",
            "/sonos/q/cloud-allow/v2.3/itemWindow",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let window: Value = serde_json::from_slice(&body).expect("window");
    assert_eq!(window["items"][0]["deleted"], json!(false));
    assert_eq!(window["items"][0]["track"]["name"], json!("Track 0"));

    let media_uri = format!(
        "/sonos/q/cloud-allow/media/{item}.flac?t={}",
        sign_item_token(&secret, "cloud-allow", &item, "media")
    );
    let cover_uri = format!(
        "/sonos/q/cloud-allow/cover/{item}?t={}",
        sign_item_token(&secret, "cloud-allow", &item, "cover")
    );
    assert_eq!(
        app.raw("GET", &media_uri, &[], None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        app.raw("GET", &cover_uri, &[], None).await.0,
        StatusCode::OK
    );

    // Revoke MAY_PLAY: itemWindow tombstones the item without metadata and
    // media/cover answer 404.
    app.seed(format!(
        "DELETE FROM library_user_albums WHERE user_id = '{}' AND local_album_id = 'alb-allow';",
        restricted.user_id
    ))
    .await;
    let (status, _, body) = app
        .raw(
            "GET",
            "/sonos/q/cloud-allow/v2.3/itemWindow",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let window: Value = serde_json::from_slice(&body).expect("window");
    assert_eq!(window["items"][0]["deleted"], json!(true));
    assert!(
        window["items"][0]["track"]["name"]
            .as_str()
            .is_none_or(str::is_empty),
        "revoked item must not leak title metadata: {window}"
    );
    assert_eq!(
        app.raw("GET", &media_uri, &[], None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.raw("GET", &cover_uri, &[], None).await.0,
        StatusCode::NOT_FOUND
    );

    // A revoked track's late timePlayed update neither records a play nor
    // resets session activity.
    let before_late = sonos_session_last_activity(&service, "cloud-allow")
        .await
        .expect("cloud session activity");
    let (status, _, _) = app
        .raw(
            "POST",
            "/sonos/q/cloud-allow/v2.3/timePlayed",
            &headers,
            Some(json!({
                "items": [{
                    "reportId": "report-revoked",
                    "id": item,
                    "type": "update",
                    "positionMillis": 12_000,
                    "durationPlayedMillis": 120_000,
                    "timeSincePlaybackMillis": 0
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let revoked_plays: i64 = {
        use droppedneedle_kernel::db::DbError;
        app.state()
            .library
            .db
            .read("test.play.revoked", move |conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM library_play_history WHERE local_track_id = 'trk-allow'",
                    [],
                    |row| row.get(0),
                )
                .map_err(DbError::from)
            })
            .await
            .expect("count revoked plays")
    };
    assert_eq!(revoked_plays, 0, "revoked track must not record a play");
    assert_eq!(
        sonos_session_last_activity(&service, "cloud-allow").await,
        Some(before_late),
        "revoked track report must not reset session activity"
    );

    // TTL expiry revokes the queue URL and emits SonosEnd(expired).
    app.seed(format!(
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('{}', 'alb-allow', 'added', 0);",
        restricted.user_id
    ))
    .await;
    let mut events = app.state().events.subscribe(&restricted.user_id);
    expire_sonos_session(&service, "cloud-allow").await;
    assert_eq!(
        app.raw("GET", "/sonos/q/cloud-allow/v2.3/context", &headers, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(active_session_count(&service).await, 0);
    assert!(saw_event(&mut events, "sonos_end", "\"reason\":\"expired\"").await);

    // Kill-switch: disabling Cloud revokes active sessions via settings effect.
    seed_sonos_cloud_session(
        &service,
        &restricted.user_id,
        "cloud-kill",
        "cloud:home:RINCON_TV:1",
        SPEAKER_ORIGIN,
        1,
    )
    .await;
    enable_cloud(&app, &admin, false).await;
    assert_eq!(active_session_count(&service).await, 0);
    assert_eq!(
        app.raw("GET", "/sonos/q/cloud-kill/v2.3/context", &headers, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // Webhook signature verification and event updates.
    enable_cloud(&app, &admin, true).await;
    seed_sonos_cloud_session(
        &service,
        &restricted.user_id,
        "cloud-hook",
        "cloud:home:RINCON_TV:1",
        SPEAKER_ORIGIN,
        2,
    )
    .await;
    let mut events = app.state().events.subscribe(&restricted.user_id);
    let seq = "100";
    let namespace = "playback";
    let kind = "playbackStatus";
    let target_kind = "groupId";
    let target = "RINCON_CLOUD:1";
    let signature = event_signature(seq, namespace, kind, target_kind, target);
    let hook_headers = [
        ("x-sonos-event-seq-id", seq),
        ("x-sonos-namespace", namespace),
        ("x-sonos-type", kind),
        ("x-sonos-target-type", target_kind),
        ("x-sonos-target-value", target),
        ("x-sonos-event-signature", signature.as_str()),
    ];
    let (status, _, _) = app
        .raw(
            "POST",
            "/sonos/events",
            &hook_headers,
            Some(json!({
                "playbackState": "PLAYBACK_STATE_PAUSED",
                "itemId": "item-cloud-hook-1",
                "positionMillis": 5000
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let active = service
        .active_session_for(&principal)
        .await
        .expect("hooked session");
    assert!(!active.playing);
    assert_eq!(active.position_ms, 5000);
    assert_eq!(active.current_index, 1);
    assert!(
        saw_event(&mut events, "sonos_changed", "\"playing\":false").await,
        "webhook playback update must broadcast SonosChanged"
    );

    // Tampered signature and missing signature are rejected with an empty 401.
    let tampered = event_signature(seq, namespace, kind, target_kind, "RINCON_OTHER:1");
    let (status, _, body) = app
        .raw(
            "POST",
            "/sonos/events",
            &[
                ("x-sonos-event-seq-id", seq),
                ("x-sonos-namespace", namespace),
                ("x-sonos-type", kind),
                ("x-sonos-target-type", target_kind),
                ("x-sonos-target-value", target),
                ("x-sonos-event-signature", tampered.as_str()),
            ],
            Some(json!({"playbackState": "PLAYBACK_STATE_PLAYING"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.is_empty());
    let (status, _, body) = app
        .raw(
            "POST",
            "/sonos/events",
            &hook_headers[..5],
            Some(json!({"playbackState": "PLAYBACK_STATE_PLAYING"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.is_empty());

    // groupVolume event updates volume/mute.
    let volume_sig = event_signature("101", "groupVolume", "groupVolume", target_kind, target);
    let (status, _, _) = app
        .raw(
            "POST",
            "/sonos/events",
            &[
                ("x-sonos-event-seq-id", "101"),
                ("x-sonos-namespace", "groupVolume"),
                ("x-sonos-type", "groupVolume"),
                ("x-sonos-target-type", target_kind),
                ("x-sonos-target-value", target),
                ("x-sonos-event-signature", volume_sig.as_str()),
            ],
            Some(json!({"volume": 73, "muted": true, "fixed": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let active = service
        .active_session_for(&principal)
        .await
        .expect("session after volume");
    assert_eq!(active.volume, 73);
    assert!(active.muted);

    // sessionError evicted ends the session.
    let session_sig = event_signature(
        "102",
        "playbackSession",
        "sessionError",
        "sessionId",
        "ps-cloud-hook",
    );
    let (status, _, _) = app
        .raw(
            "POST",
            "/sonos/events",
            &[
                ("x-sonos-event-seq-id", "102"),
                ("x-sonos-namespace", "playbackSession"),
                ("x-sonos-type", "sessionError"),
                ("x-sonos-target-type", "sessionId"),
                ("x-sonos-target-value", "ps-cloud-hook"),
                ("x-sonos-event-signature", session_sig.as_str()),
            ],
            Some(json!({"errorCode": "ERROR_SESSION_EVICTED"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(active_session_count(&service).await, 0);
    assert!(saw_event(&mut events, "sonos_end", "\"reason\":\"taken_over\"").await);

    // Oversized webhook bodies are rejected with an empty 413 after signature verification.
    let big_body = json!({"pad": "x".repeat(64 * 1024)});
    let (status, _, body) = app
        .raw("POST", "/sonos/events", &hook_headers, Some(big_body))
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(body.is_empty());

    // Kill-switch also closes /sonos/events.
    enable_cloud(&app, &admin, false).await;
    let (status, _, _) = app
        .raw(
            "POST",
            "/sonos/events",
            &hook_headers,
            Some(json!({"playbackState": "PLAYBACK_STATE_PAUSED"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_failed_or_cancelled_start_rolls_back_playback_session() {
    let (origin, cloud) = spawn_mock_cloud().await;
    let app = TestApp::start_with("sonos-cloud-rollback", outbound_with(&origin)).await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-rb1", "rb1.flac", "alb-rb", "flac", 44100, 16).await;
    let admin = app.login_admin().await;
    let alice = app.login_user("alice").await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();
    let principal = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    link_sonos_cloud(
        &service,
        &alice.user_id,
        TokenGrant {
            access_token: "token-seed".to_owned(),
            refresh_token: Some("refresh-seed".to_owned()),
            expires_in_secs: 86_400,
        },
    )
    .await
    .expect("seed sealed sonos link");
    invalidate_cloud_room_cache(&service);
    let rooms = service.list_rooms(&principal, true).await.expect("rooms");
    let tv = rooms
        .iter()
        .find(|room| room.coordinator_id == "RINCON_TV:1")
        .expect("TV room");
    let room_id = tv.id.clone();
    let track_ids = ["trk-rb1".to_owned()];

    let assert_rolled_back = |cloud: &MockCloud| {
        assert_eq!(cloud.count("DELETE", "/playback/subscription"), 1);
        assert_eq!(cloud.count("DELETE", "/groupVolume/subscription"), 1);
        assert_eq!(cloud.count("DELETE", "/playbackMetadata/subscription"), 1);
        assert_eq!(cloud.count("DELETE", "/playbackSession/subscription"), 1);
        assert_eq!(cloud.count("POST", "/playback/pause"), 1);
    };

    // loadCloudQueue failure after create_session rolls back the remote session.
    cloud.reset();
    cloud.fail_load_queue.store(true, Ordering::SeqCst);
    let err = service
        .play(&principal, &room_id, &track_ids, 0, 0, true, None)
        .await
        .expect_err("load failure");
    assert!(matches!(err, SpeakerError::Unreachable(_)), "{err:?}");
    wait_no_active_sessions(&service).await;
    assert_rolled_back(&cloud);

    // Subscription failure after create_session fails closed and rolls back.
    cloud.reset();
    cloud.fail_subscription.store(true, Ordering::SeqCst);
    let err = service
        .play(&principal, &room_id, &track_ids, 0, 0, true, None)
        .await
        .expect_err("subscription failure");
    assert!(matches!(err, SpeakerError::Unreachable(_)), "{err:?}");
    wait_no_active_sessions(&service).await;
    assert_rolled_back(&cloud);

    // Cancellation while loadCloudQueue is in flight also rolls back.
    cloud.reset();
    let gate = LoadGate {
        reached: Arc::new(tokio::sync::Semaphore::new(0)),
        release: Arc::new(tokio::sync::Semaphore::new(0)),
    };
    *cloud.load_gate.lock().expect("gate lock") = Some(gate.clone());
    let play_service = service.clone();
    let play_principal = principal.clone();
    let play_room = room_id.clone();
    let play_tracks = track_ids.clone();
    let task = tokio::spawn(async move {
        play_service
            .play(&play_principal, &play_room, &play_tracks, 0, 0, true, None)
            .await
    });
    gate.reached
        .acquire()
        .await
        .expect("load queue reached")
        .forget();
    enable_cloud(&app, &admin, false).await;
    gate.release.add_permits(1);
    let result = task.await.expect("play task joins");
    assert_eq!(result.expect_err("cancelled start"), SpeakerError::Disabled);
    wait_no_active_sessions(&service).await;
    assert_rolled_back(&cloud);

    // Dropping the play future while loadCloudQueue is in flight also rolls back.
    enable_cloud(&app, &admin, true).await;
    cloud.reset();
    let gate = LoadGate {
        reached: Arc::new(tokio::sync::Semaphore::new(0)),
        release: Arc::new(tokio::sync::Semaphore::new(0)),
    };
    *cloud.load_gate.lock().expect("gate lock") = Some(gate.clone());
    let play_service = service.clone();
    let play_principal = principal.clone();
    let play_room = room_id.clone();
    let play_tracks = track_ids.clone();
    let task = tokio::spawn(async move {
        play_service
            .play(&play_principal, &play_room, &play_tracks, 0, 0, true, None)
            .await
    });
    gate.reached
        .acquire()
        .await
        .expect("load queue reached")
        .forget();
    task.abort();
    let _ = task.await;
    gate.release.add_permits(1);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while active_session_count(&service).await != 0
        || cloud.count("DELETE", "/playbackSession/subscription") != 1
        || cloud.count("POST", "/playback/pause") != 1
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "dropped play future must roll back the Cloud session"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_rolled_back(&cloud);

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_disconnect_during_gated_start_rolls_back_with_captured_token() {
    let (origin, cloud) = spawn_mock_cloud().await;
    let app = TestApp::start_with("sonos-cloud-disconnect-gate", outbound_with(&origin)).await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-dg1", "dg1.flac", "alb-dg", "flac", 44100, 16).await;
    let admin = app.login_admin().await;
    let alice = app.login_user("alice").await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();
    let principal = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    link_sonos_cloud(
        &service,
        &alice.user_id,
        TokenGrant {
            access_token: "token-seed".to_owned(),
            refresh_token: Some("refresh-seed".to_owned()),
            expires_in_secs: 86_400,
        },
    )
    .await
    .expect("seed sealed sonos link");
    invalidate_cloud_room_cache(&service);
    let rooms = service.list_rooms(&principal, true).await.expect("rooms");
    let room_id = rooms
        .iter()
        .find(|room| room.coordinator_id == "RINCON_TV:1")
        .expect("TV room")
        .id
        .clone();

    cloud.reset();
    let gate = LoadGate {
        reached: Arc::new(tokio::sync::Semaphore::new(0)),
        release: Arc::new(tokio::sync::Semaphore::new(0)),
    };
    *cloud.load_gate.lock().expect("gate lock") = Some(gate.clone());
    let play_service = service.clone();
    let play_principal = principal.clone();
    let play_room = room_id.clone();
    let task = tokio::spawn(async move {
        play_service
            .play(
                &play_principal,
                &play_room,
                &["trk-dg1".to_owned()],
                0,
                0,
                true,
                None,
            )
            .await
    });
    gate.reached
        .acquire()
        .await
        .expect("load queue reached")
        .forget();

    let (status, _, _) = app
        .raw(
            "DELETE",
            "/api/v3/sonos/link",
            &[("authorization", alice.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(sonos_row(&app, &alice.user_id).await.is_none());

    gate.release.add_permits(1);
    let result = task.await.expect("play task joins");
    assert!(matches!(result, Err(SpeakerError::Disabled)), "{result:?}");
    wait_no_active_sessions(&service).await;
    assert_eq!(cloud.count("DELETE", "/playback/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/groupVolume/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/playbackMetadata/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/playbackSession/subscription"), 1);
    assert_eq!(cloud.count("POST", "/playback/pause"), 1);
    assert_eq!(cloud.authorization(), "Bearer token-seed");

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_concurrent_same_room_start_does_not_stomp_newer_session() {
    let (origin, cloud) = spawn_mock_cloud().await;
    let app = TestApp::start_with("sonos-cloud-same-room-race", outbound_with(&origin)).await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-race", "race.flac", "alb-race", "flac", 44100, 16).await;
    let admin = app.login_admin().await;
    let alice = app.login_user("alice").await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();
    let principal = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    link_sonos_cloud(
        &service,
        &alice.user_id,
        TokenGrant {
            access_token: "token-seed".to_owned(),
            refresh_token: Some("refresh-seed".to_owned()),
            expires_in_secs: 86_400,
        },
    )
    .await
    .expect("seed sealed sonos link");
    invalidate_cloud_room_cache(&service);
    let rooms = service.list_rooms(&principal, true).await.expect("rooms");
    let room_id = rooms
        .iter()
        .find(|room| room.coordinator_id == "RINCON_TV:1")
        .expect("TV room")
        .id
        .clone();

    cloud.reset();
    let gate = LoadGate {
        reached: Arc::new(tokio::sync::Semaphore::new(0)),
        release: Arc::new(tokio::sync::Semaphore::new(0)),
    };
    *cloud.load_gate.lock().expect("gate lock") = Some(gate.clone());
    let play_service = service.clone();
    let play_principal = principal.clone();
    let play_room = room_id.clone();
    let task_a = tokio::spawn(async move {
        play_service
            .play(
                &play_principal,
                &play_room,
                &["trk-race".to_owned()],
                0,
                0,
                true,
                None,
            )
            .await
    });
    gate.reached
        .acquire()
        .await
        .expect("play A load queue reached")
        .forget();
    *cloud.load_gate.lock().expect("gate lock") = None;

    let view_b = service
        .play(
            &principal,
            &room_id,
            &["trk-race".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .expect("play B completes first");
    assert_eq!(view_b.room_id, "cloud:home:RINCON_TV:1");
    assert_eq!(cloud.count("POST", "/subscription"), 4);
    let calls_after_b = cloud.calls().len();

    gate.release.add_permits(1);
    let result_a = task_a.await.expect("play A joins");
    assert!(
        matches!(result_a, Err(SpeakerError::Disabled)),
        "{result_a:?}"
    );
    let calls_after_a = cloud.calls();
    let late_calls: Vec<_> = calls_after_a.iter().skip(calls_after_b).collect();
    assert!(
        late_calls
            .iter()
            .all(|(method, path, _)| { method != "DELETE" && !path.contains("/playback/pause") }),
        "released play A must not stomp B's subscriptions or playback: {late_calls:?}"
    );
    assert_eq!(cloud.count("DELETE", "/subscription"), 0);
    assert_eq!(cloud.count("POST", "/playback/pause"), 0);
    assert_eq!(active_session_count(&service).await, 1);
    let active = service
        .active_session_for(&principal)
        .await
        .expect("B remains active");
    assert_eq!(active.session_id, view_b.session_id);
    assert_eq!(active.room_id, "cloud:home:RINCON_TV:1");
    assert!(active.playing);

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_token_is_rejected_on_lan_media_route() {
    let app = TestApp::start("sonos-cloud-cross-transport").await;
    let service = app.state().compat.speakers();
    seed_sonos_cloud_session(
        &service,
        "alice",
        "cloud-cross",
        "cloud:home:RINCON_TV:1",
        SPEAKER_ORIGIN,
        1,
    )
    .await;
    let (secret, item) = session_first_item_secret(&service, "cloud-cross")
        .await
        .expect("cloud session secret");
    let token = sign_item_token(&secret, "cloud-cross", &item, "media");
    assert!(
        service
            .verify_session_item("cloud-cross", &item, "media", &token)
            .await
            .is_none(),
        "Cloud session tokens must not verify on the LAN media path"
    );
    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_local_only_settings_save_preserves_pending_oauth() {
    let app = TestApp::start("sonos-cloud-pending-settings").await;
    let admin = app.login_admin().await;
    let alice = app.login_user("alice").await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();

    let (state, cookie) = start_oauth(&app, &alice.authorization).await;
    let nonce = nonce_from_cookie(&cookie);
    let (status, _, body) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": ["192.168.1.42"],
                "local_server_url": "http://192.168.1.10:8688",
                "cloud_enabled": true,
                "client_id": KEY,
                "client_secret": SECRET,
                "speaker_address": SPEAKER_ORIGIN
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "save local-only sonos settings: {}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        consume_sonos_pending(&service, &state, &nonce),
        "local-only LAN save must preserve pending OAuth state"
    );

    let (state2, cookie2) = start_oauth(&app, &alice.authorization).await;
    let nonce2 = nonce_from_cookie(&cookie2);
    let (status, _, body) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": ["192.168.1.42"],
                "local_server_url": "http://192.168.1.10:8688",
                "cloud_enabled": true,
                "client_id": KEY,
                "client_secret": SECRET,
                "speaker_address": "https://speakers2.example.com"
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "save cloud sonos settings: {}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        !consume_sonos_pending(&service, &state2, &nonce2),
        "Cloud settings change must clear pending OAuth state"
    );

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_paused_idle_ttl_not_reset_by_metadata_or_denied_requests() {
    let (origin, cloud) = spawn_mock_cloud().await;
    let app = TestApp::start_with("sonos-cloud-paused-ttl", outbound_with(&origin)).await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(
        &app,
        "trk-allow",
        "allow.flac",
        "alb-allow",
        "flac",
        44100,
        16,
    )
    .await;
    let cover_path = music.join("cover.jpg");
    std::fs::write(&cover_path, tiny_jpeg()).expect("write cover");
    let cover_abs = cover_path.to_string_lossy().into_owned();
    app.seed(format!(
        "INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, version, updated_at) \
         VALUES ('alb-allow', 'folder', '{cover_abs}', 'h-allow', 1, 0);"
    ))
    .await;
    let admin = app.login_admin().await;
    let restricted = app.login_user("paused_listener").await;
    app.seed(format!(
        "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{}'; \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('{}', 'alb-allow', 'added', 0);",
        restricted.user_id, restricted.user_id
    ))
    .await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();
    link_sonos_cloud(
        &service,
        &restricted.user_id,
        TokenGrant {
            access_token: "token-seed".to_owned(),
            refresh_token: Some("refresh-seed".to_owned()),
            expires_in_secs: 86_400,
        },
    )
    .await
    .expect("link cloud");
    seed_sonos_cloud_session(
        &service,
        &restricted.user_id,
        "cloud-paused",
        "cloud:home:RINCON_TV:1",
        SPEAKER_ORIGIN,
        1,
    )
    .await;
    let (secret, item) =
        set_session_first_track_with_album(&service, "cloud-paused", "trk-allow", "alb-allow")
            .await
            .expect("allow track");
    set_sonos_session_playing(&service, "cloud-paused", false).await;
    backdate_sonos_session_activity(&service, "cloud-paused", PAUSED_IDLE_TTL_MS - 1_000).await;
    let before = sonos_session_last_activity(&service, "cloud-paused")
        .await
        .expect("activity");
    let queue_token = sign_item_token(&secret, "cloud-paused", "queue", "queue");
    let auth_header = format!("Bearer {queue_token}");
    let headers = [("authorization", auth_header.as_str())];
    let cover_uri = format!(
        "/sonos/q/cloud-paused/cover/{item}?t={}",
        sign_item_token(&secret, "cloud-paused", &item, "cover")
    );
    let media_uri = format!(
        "/sonos/q/cloud-paused/media/{item}.flac?t={}",
        sign_item_token(&secret, "cloud-paused", &item, "media")
    );

    assert_eq!(
        app.raw("GET", &cover_uri, &[], None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        app.raw("GET", &media_uri, &[], None).await.0,
        StatusCode::OK
    );
    for path in [
        "/sonos/q/cloud-paused/v2.3/version",
        "/sonos/q/cloud-paused/v2.3/context",
        "/sonos/q/cloud-paused/v2.3/itemWindow",
    ] {
        assert_eq!(
            app.raw("GET", path, &headers, None).await.0,
            StatusCode::OK,
            "{path}"
        );
    }
    // A zero-duration timePlayed update must not flip the paused session to playing.
    let (status, _, _) = app
        .raw(
            "POST",
            "/sonos/q/cloud-paused/v2.3/timePlayed",
            &headers,
            Some(json!({
                "items": [{
                    "reportId": "report-zero",
                    "id": item,
                    "type": "update",
                    "positionMillis": 9_000,
                    "durationPlayedMillis": 0,
                    "timeSincePlaybackMillis": 0
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        sonos_session_last_activity(&service, "cloud-paused").await,
        Some(before),
        "zero-duration timePlayed update must not reset the paused idle timer"
    );
    let paused_principal = Principal::acting_for(
        &restricted.user_id,
        Role::User,
        LibrarySetting::from_stored(LibraryMode::Own, true),
        Some("paused_listener".to_owned()),
    );
    let paused = service
        .active_session_for(&paused_principal)
        .await
        .expect("paused cloud session");
    assert!(
        !paused.playing,
        "zero-duration update must not mark playing"
    );
    assert_eq!(paused.position_ms, 0);
    app.seed(format!(
        "DELETE FROM library_user_albums WHERE user_id = '{}' AND local_album_id = 'alb-allow';",
        restricted.user_id
    ))
    .await;
    assert_eq!(
        app.raw("GET", &media_uri, &[], None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.raw("GET", &cover_uri, &[], None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        sonos_session_last_activity(&service, "cloud-paused").await,
        Some(before),
        "paused metadata, cover, and denied media requests must not reset the idle timer"
    );

    let mut events = app.state().events.subscribe(&restricted.user_id);
    cloud.reset();
    backdate_sonos_session_activity(&service, "cloud-paused", PAUSED_IDLE_TTL_MS + 1_000).await;
    service.sweep_expired().await;
    assert_eq!(active_session_count(&service).await, 0);
    assert_eq!(cloud.count("DELETE", "/playback/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/groupVolume/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/playbackMetadata/subscription"), 1);
    assert_eq!(cloud.count("DELETE", "/playbackSession/subscription"), 1);
    assert!(saw_event(&mut events, "sonos_end", "\"reason\":\"expired\"").await);

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_pending_state_cap_and_expiry() {
    let app = TestApp::start("sonos-pending-cap").await;
    let service = app.state().compat.speakers();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    let future = now_ms + STATE_TTL_MS;
    let expired = now_ms - STATE_TTL_MS - 1_000;

    for i in 0..MAX_PENDING_STATES {
        store_sonos_pending(
            &service,
            &format!("state-{i}"),
            &format!("nonce-{i}"),
            future,
        )
        .expect("pending within cap");
    }
    let err = store_sonos_pending(&service, "state-over", "nonce-over", future)
        .expect_err("pending cap enforced");
    assert!(matches!(err, SpeakerError::Capacity(_)));
    assert!(consume_sonos_pending(&service, "state-0", "nonce-0"));
    store_sonos_pending(&service, "state-expired", "nonce-expired", expired)
        .expect("expired pending stores below cap");
    store_sonos_pending(&service, "state-after", "nonce-after", future)
        .expect("expired entry swept before cap check");
    assert!(!consume_sonos_pending(
        &service,
        "state-expired",
        "nonce-expired"
    ));
    assert!(consume_sonos_pending(
        &service,
        "state-after",
        "nonce-after"
    ));
    store_sonos_pending(&service, "state-expired-2", "nonce-expired-2", expired)
        .expect("expired pending stores below cap");
    assert!(!consume_sonos_pending(
        &service,
        "state-expired-2",
        "nonce-expired-2"
    ));

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_deleted_user_404_vs_transient_db_error_503() {
    let (origin, _cloud) = spawn_mock_cloud().await;
    let app = TestApp::start_with("sonos-cloud-user-check", outbound_with(&origin)).await;
    let admin = app.login_admin().await;
    enable_cloud(&app, &admin, true).await;
    let service = app.state().compat.speakers();

    seed_sonos_cloud_session(
        &service,
        "ghost-user",
        "cloud-ghost",
        "cloud:home:RINCON_TV:1",
        SPEAKER_ORIGIN,
        1,
    )
    .await;
    let (secret, _) = session_first_item_secret(&service, "cloud-ghost")
        .await
        .expect("ghost secret");
    let token = sign_item_token(&secret, "cloud-ghost", "queue", "queue");
    let auth_header = format!("Bearer {token}");
    let (status, _, _) = app
        .raw(
            "GET",
            "/sonos/q/cloud-ghost/v2.3/context",
            &[("authorization", auth_header.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(active_session_count(&service).await, 0);

    let broken = with_broken_user_reads(&service, &app.config.root_app_dir.join("broken-users.db"))
        .expect("broken user reads service");
    seed_sonos_cloud_session(
        &broken,
        "some-user",
        "cloud-broken",
        "cloud:home:RINCON_TV:1",
        SPEAKER_ORIGIN,
        1,
    )
    .await;
    let (secret, _) = session_first_item_secret(&broken, "cloud-broken")
        .await
        .expect("broken secret");
    let token = sign_item_token(&secret, "cloud-broken", "queue", "queue");
    let router = cloud_queue::routes(broken.clone()).into_parts().0;
    let response = router
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/sonos/q/cloud-broken/v2.3/context?t={token}"))
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()),
        Some("2")
    );
    assert_eq!(active_session_count(&broken).await, 1);

    app.stop().await;
}

#[tokio::test]
async fn sonos_disabled_when_both_transports_off_returns_409_and_status_stays_200() {
    let app = TestApp::start("sonos-disabled-contract").await;
    let admin = app.login_admin().await;
    let alice = app.login_user("alice").await;
    enable_cloud(&app, &admin, false).await;
    let auth = [("authorization", alice.authorization.as_str())];

    let (status, _, body) = app.raw("GET", "/api/v3/sonos/rooms", &auth, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let json: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["error"]["code"], json!("SPEAKERS_DISABLED"));

    for (method, path, body) in [
        (
            "POST",
            "/api/v3/sonos/play",
            Some(json!({"room_id": "lan:RINCON_X", "track_ids": ["trk-1"]})),
        ),
        (
            "POST",
            "/api/v3/sonos/sessions/sess/command",
            Some(json!({"action": "pause"})),
        ),
        (
            "PUT",
            "/api/v3/sonos/sessions/sess/queue",
            Some(json!({"upcoming_track_ids": []})),
        ),
        (
            "PUT",
            "/api/v3/sonos/sessions/sess/group",
            Some(json!({"member_ids": ["RINCON_X"]})),
        ),
    ] {
        let (status, _, body) = app.raw(method, path, &auth, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{method} {path}");
        let json: Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["error"]["code"], json!("SPEAKERS_DISABLED"), "{path}");
    }

    let (status, _, body) = app.raw("GET", "/api/v3/sonos/status", &auth, None).await;
    assert_eq!(status, StatusCode::OK);
    let json: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["local_enabled"], json!(false));
    assert_eq!(json["cloud_enabled"], json!(false));
    assert_eq!(json["cloud_linked"], json!(false));

    app.stop().await;
}

#[tokio::test]
async fn sonos_cloud_middleware_redacts_query_token_and_preserves_503() {
    #[derive(Clone, Default)]
    struct LogSink(Arc<Mutex<String>>);
    struct FieldCapture<'a>(&'a mut String);
    impl tracing::field::Visit for FieldCapture<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(&format!("{}={:?} ", field.name(), value));
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push_str(&format!("{}={} ", field.name(), value));
        }
    }
    struct CaptureLayer(LogSink);
    impl<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>>
        tracing_subscriber::Layer<S> for CaptureLayer
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            _id: &tracing::span::Id,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut out = self.0.0.lock().expect("sink");
            attrs.record(&mut FieldCapture(&mut out));
        }
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut out = self.0.0.lock().expect("sink");
            event.record(&mut FieldCapture(&mut out));
        }
    }
    let sink = LogSink::default();
    let subscriber = tracing_subscriber::registry().with(CaptureLayer(sink.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);
    let boundary = Boundary::new(
        Arc::new(crate::common::FixedIdGenerator::new("req-sonos-cloud-1")),
        Arc::new(|| Some(0)),
        |_, _, _, _, _| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    );
    let router = Router::new()
        .route(
            "/sonos/q/sess1/v2.3/context",
            get(|| async {
                let mut resp = StatusCode::SERVICE_UNAVAILABLE.into_response();
                resp.headers_mut()
                    .insert(header::RETRY_AFTER, header::HeaderValue::from_static("2"));
                resp
            }),
        )
        .layer(from_fn_with_state(boundary, request_scope));
    let secret_token = "CLOUD_QUERY_SECRET_TOKEN_12345";
    let uri = format!("/sonos/q/sess1/v2.3/context?t={secret_token}");
    let resp = router
        .oneshot(
            axum::http::Request::builder()
                .uri(&uri)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );
    let body = axum::body::to_bytes(resp.into_body(), 1024)
        .await
        .expect("body");
    assert!(body.is_empty(), "503 on /sonos/q/* must have empty body");
    let captured = sink.0.lock().expect("sink").clone();
    assert!(
        !captured.contains(secret_token),
        "cloud query token leaked into logs: {captured}"
    );
    assert!(
        captured.contains("/sonos/q/sess1/v2.3/context"),
        "path should still be logged: {captured}"
    );
}
