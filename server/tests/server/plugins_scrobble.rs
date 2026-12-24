//! ListenBrainz linking and listening settings: the link lifecycle over
//! HTTP, rejected credentials and refused saves storing nothing, sealed
//! tokens and partial preference saves surviving a reopen of the database,
//! and a saved visibility reaching the live feed.

use crate::common::Probe;
use crate::common::ScratchDir;
use crate::common::auth::{test_principal, with_test_principal};
use crate::common::until;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use droppedneedle_auth::Principal;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_kernel::db::{DbConfig, DbRuntime, Lane, open_runtime};
use droppedneedle_kernel::events::{EventHub, NowPlayingEntry};
use droppedneedle_kernel::runtime_config::crypto::Crypto;
use droppedneedle_media::playback::listening::{ListeningStore, PrefsPatch};
use droppedneedle_media::playback::listening_routes::{
    ListeningDeps, MixGrants, TimezoneHooks, routes,
};
use droppedneedle_media::playback::models::MixGrantState;
use droppedneedle_media::playback::ports::Visibility;
use droppedneedle_media::playback::presence::{PRESENCE_TTL_SECS, PresenceRegistry};
use droppedneedle_providers::listenbrainz::{ListenBrainzVerifier, VerifyOutcome};
use tower::ServiceExt as _;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn test_crypto() -> Arc<Crypto> {
    Arc::new(Crypto::from_key_bytes(&[11u8; 32]).unwrap())
}

fn store_over(runtime: &DbRuntime) -> ListeningStore {
    ListeningStore::new(
        runtime.db().clone(),
        test_crypto(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
}

fn user_session(user_id: &str) -> Principal {
    test_principal(user_id, Role::User, "session-1", SessionKind::Standard)
}

/// A ListenBrainz verifier that gives one answer to every pair.
struct Verifier(Mutex<VerifyOutcome>);

impl ListenBrainzVerifier for Verifier {
    fn verify<'a>(&'a self, _username: &'a str, _token: &'a str) -> BoxFuture<'a, VerifyOutcome> {
        let outcome = self.0.lock().unwrap().clone();
        Box::pin(async move { outcome })
    }
}

/// The grant answered by role alone: no requests side behind it. It
/// remembers that a toggle reached it.
#[derive(Default)]
struct RoleOnlyGrants {
    toggled: AtomicBool,
}

impl MixGrants for RoleOnlyGrants {
    fn on_toggle<'a>(
        &'a self,
        _user_id: &'a str,
        _role: Role,
        _enabled: bool,
    ) -> BoxFuture<'a, ()> {
        self.toggled.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn state<'a>(
        &'a self,
        _user_id: &'a str,
        role: Role,
        toggle_on: bool,
    ) -> BoxFuture<'a, MixGrantState> {
        let state = match (toggle_on, role) {
            (false, _) => MixGrantState::None,
            (true, Role::Admin) => MixGrantState::Approved,
            (true, _) => MixGrantState::Pending,
        };
        Box::pin(async move { state })
    }
}

#[derive(Default)]
struct CountingTimezoneHooks {
    nudges: std::sync::atomic::AtomicUsize,
}

impl TimezoneHooks for CountingTimezoneHooks {
    fn on_timezone_change<'a>(&'a self, _user_id: &'a str) -> BoxFuture<'a, ()> {
        self.nudges.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }
}

struct Rig {
    deps: ListeningDeps,
    verifier: Arc<Verifier>,
    grants: Arc<RoleOnlyGrants>,
    tz_hooks: Arc<CountingTimezoneHooks>,
    runtime: DbRuntime,
    _scratch: ScratchDir,
}

/// The verifier's answer to a good pair.
fn connected() -> VerifyOutcome {
    VerifyOutcome {
        valid: true,
        message: "Successfully connected".to_owned(),
        rate_limited: false,
    }
}

/// The settings over a scratch database that knows `user-1`.
async fn rig() -> Rig {
    let scratch = ScratchDir::new("listening-settings");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    mirror_user(&runtime, "user-1").await;
    let verifier = Arc::new(Verifier(Mutex::new(connected())));
    let grants = Arc::new(RoleOnlyGrants::default());
    let tz_hooks = Arc::new(CountingTimezoneHooks::default());
    let platform = crate::common::platform::TestPlatform::on(runtime.db(), &scratch)
        .build()
        .await;
    let deps = ListeningDeps {
        store: store_over(&runtime),
        verifier: verifier.clone(),
        mix: grants.clone(),
        timezone_hooks: tz_hooks.clone(),
        presence: PresenceRegistry::new(EventHub::new(), platform.clock.clone()),
        history: crate::common::history_store(&platform),
        saves: Arc::default(),
    };
    Rig {
        deps,
        verifier,
        grants,
        tz_hooks,
        runtime,
        _scratch: scratch,
    }
}

/// Mirror a user row so FK-backed prefs and link writes accept it.
async fn mirror_user(runtime: &DbRuntime, user_id: &str) {
    let user_id = user_id.to_owned();
    runtime
        .db()
        .write(Lane::Foreground, "scrobble-test-seed", move |tx| {
            tx.execute(
                "INSERT INTO auth_users (id, display_name, role, created_at)
                 VALUES (?1, ?1, 'user', 0)",
                rusqlite::params![user_id],
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .expect("user row seeds");
}

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// A `PUT` of `body` as JSON.
fn put(uri: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method("PUT")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// The routes over one rig: rejected credentials store nothing, a link
/// connects and disconnects without its token ever on the wire, and a
/// preferences save the database refuses answers an error, never the
/// stored values as if it had landed.
#[tokio::test]
async fn scrobble_routes_over_http() {
    let rig = rig().await;
    let router = with_test_principal(
        routes().with_state(rig.deps.clone()).into_router(),
        user_session("user-1"),
    );

    *rig.verifier.0.lock().unwrap() = VerifyOutcome {
        valid: false,
        message: "Token invalid or expired".to_owned(),
        rate_limited: false,
    };
    let response = router
        .clone()
        .oneshot(put(
            "/api/v3/me/connections/listenbrainz",
            serde_json::json!({"user_token": "bad", "username": "melody"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "rejected");
    assert!(!rig.deps.store.has_listenbrainz_link("user-1").await);

    *rig.verifier.0.lock().unwrap() = connected();
    let response = router
        .clone()
        .oneshot(put(
            "/api/v3/me/connections/listenbrainz",
            serde_json::json!({"user_token": "lb-token-9", "username": "melody"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "connect");
    let status = json_body(response).await;
    assert_eq!(status["service"], "listenbrainz");
    assert_eq!(status["enabled"], true);
    assert_eq!(status["username"], "melody");
    // The token never appears on the wire.
    assert!(!status.to_string().contains("lb-token-9"));

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/v3/me/connections/listenbrainz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "disconnect");
    assert!(rig.deps.store.listenbrainz_link("user-1").await.is_none());

    // Timezone patch semantics on scrobble-preferences: default null, valid IANA saves,
    // absent keeps stored, empty/whitespace clears to null, unknown/invalid/overlong -> 400.
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v3/me/scrobble-preferences")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let initial_prefs = json_body(response).await;
    assert!(
        initial_prefs.as_object().unwrap().contains_key("timezone")
            && initial_prefs["timezone"].is_null(),
        "default timezone must be exposed as null: {initial_prefs}"
    );

    let response = router
        .clone()
        .oneshot(put(
            "/api/v3/me/scrobble-preferences",
            serde_json::json!({"timezone": "America/New_York"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "valid IANA timezone");
    let saved = json_body(response).await;
    assert_eq!(saved["timezone"], "America/New_York", "{saved}");
    assert_eq!(rig.tz_hooks.nudges.load(Ordering::SeqCst), 1);

    // Absent timezone keeps existing value and does NOT nudge mixes again.
    let response = router
        .clone()
        .oneshot(put(
            "/api/v3/me/scrobble-preferences",
            serde_json::json!({"scrobble_to_lastfm": true}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "partial patch keeps tz");
    let kept = json_body(response).await;
    assert_eq!(kept["timezone"], "America/New_York", "{kept}");
    assert_eq!(rig.tz_hooks.nudges.load(Ordering::SeqCst), 1);

    // Sending the exact same timezone does NOT trigger an unnecessary rebuild nudge.
    let response = router
        .clone()
        .oneshot(put(
            "/api/v3/me/scrobble-preferences",
            serde_json::json!({"timezone": "America/New_York"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(rig.tz_hooks.nudges.load(Ordering::SeqCst), 1);

    // Invalid IANA names, Etc/Unknown, and >64 chars return 400 and leave stored timezone intact.
    let overlong = "A".repeat(65);
    for bad in ["Mars/Olympus", "Etc/Unknown", overlong.as_str()] {
        let response = router
            .clone()
            .oneshot(put(
                "/api/v3/me/scrobble-preferences",
                serde_json::json!({"timezone": bad}),
            ))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "reject invalid timezone {bad:?}"
        );
    }
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v3/me/scrobble-preferences")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(json_body(response).await["timezone"], "America/New_York");

    // Empty / whitespace timezone clears back to null.
    let response = router
        .clone()
        .oneshot(put(
            "/api/v3/me/scrobble-preferences",
            serde_json::json!({"timezone": "   "}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "whitespace clears tz");
    let cleared = json_body(response).await;
    assert!(cleared["timezone"].is_null(), "{cleared}");
    assert_eq!(rig.tz_hooks.nudges.load(Ordering::SeqCst), 2);

    // Re-set then clear with empty string "".
    let response = router
        .clone()
        .oneshot(put(
            "/api/v3/me/scrobble-preferences",
            serde_json::json!({"timezone": "Europe/London"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = router
        .clone()
        .oneshot(put(
            "/api/v3/me/scrobble-preferences",
            serde_json::json!({"timezone": ""}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "empty string clears tz");
    assert!(json_body(response).await["timezone"].is_null());

    rig.runtime
        .db()
        .write(Lane::Foreground, "scrobble-test-refuse", |tx| {
            tx.execute_batch(
                "CREATE TRIGGER refuse_prefs BEFORE UPDATE ON user_listening_prefs \
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .expect("trigger installs");
    let response = router
        .oneshot(put(
            "/api/v3/me/scrobble-preferences",
            serde_json::json!({"scrobble_to_listenbrainz": true}),
        ))
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "refused preferences save"
    );
    rig.runtime.shutdown().await;
}

/// Partial preference saves and a sealed ListenBrainz link, written and
/// read back across one reopen of the database file.
#[tokio::test]
async fn scrobble_store_rows_survive_reopen() {
    let scratch = ScratchDir::new("scrobble-store");
    let db_path = scratch.join("app.db");
    let runtime = crate::common::scratch_runtime(&db_path).await;
    mirror_user(&runtime, "user-1").await;
    let store = store_over(&runtime);

    // A user who saved nothing reads the defaults.
    let prefs = store.prefs("user-1").await;
    assert!(!prefs.scrobble_to_lastfm);
    assert!(!prefs.scrobble_to_listenbrainz);
    assert!(prefs.navidrome_handles_external_scrobbles);

    // A partial patch lands; untouched fields keep their values.
    store
        .update_prefs(
            "user-1",
            &PrefsPatch {
                scrobble_to_listenbrainz: Some(true),
                scrobble_to_lastfm: Some(true),
                ..PrefsPatch::default()
            },
        )
        .await
        .expect("prefs save");
    let prefs = store.prefs("user-1").await;
    assert!(prefs.scrobble_to_listenbrainz);
    assert!(prefs.scrobble_to_lastfm);
    assert!(prefs.navidrome_handles_external_scrobbles);
    assert_eq!(prefs.now_playing_visibility, Visibility::Full);

    assert!(!store.has_listenbrainz_link("user-1").await);
    store
        .save_listenbrainz("user-1", "melody", "lb-token-1")
        .await
        .expect("save wins");
    assert!(store.has_listenbrainz_link("user-1").await);
    assert_eq!(
        store
            .listenbrainz_link("user-1")
            .await
            .expect("link reads")
            .username,
        "melody"
    );
    assert_eq!(
        store.listenbrainz_token("user-1").await.as_deref(),
        Some("lb-token-1")
    );
    // The raw row holds ciphertext, never the token.
    let raw: String = runtime.db().one(
        "SELECT connection_data FROM user_connections WHERE user_id = 'user-1'",
        [],
    );
    assert!(!raw.contains("lb-token-1"), "{raw}");
    runtime.shutdown().await;

    // A second boot over the same file reads the merged row and the link
    // back.
    let runtime = open_runtime(&DbConfig::new(
        &db_path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .expect("runtime reopens");
    let store = store_over(&runtime);
    let prefs = store.prefs("user-1").await;
    assert!(prefs.scrobble_to_listenbrainz);
    assert!(prefs.scrobble_to_lastfm);

    // And a later patch merges over the persisted row, not the defaults.
    store
        .update_prefs(
            "user-1",
            &PrefsPatch {
                now_playing_visibility: Some(Visibility::Offline),
                ..PrefsPatch::default()
            },
        )
        .await
        .expect("prefs save");
    let prefs = store.prefs("user-1").await;
    assert_eq!(prefs.now_playing_visibility, Visibility::Offline);
    assert!(prefs.scrobble_to_listenbrainz);

    assert_eq!(
        store
            .listenbrainz_link("user-1")
            .await
            .expect("link reads")
            .username,
        "melody"
    );
    assert!(store.delete_listenbrainz("user-1").await.unwrap());
    assert!(!store.has_listenbrainz_link("user-1").await);
    assert!(!store.delete_listenbrainz("user-1").await.unwrap());
    runtime.shutdown().await;
}

/// Privacy: a user who sets their now-playing visibility to offline drops
/// out of the live feed at once, not after a restart. What a save leads to
/// happens even when the client hangs up while the save waits for its turn.
#[tokio::test]
async fn saved_visibility_reaches_the_live_presence_feed() {
    let rig = rig().await;
    let registry = rig.deps.presence.clone();
    registry.update(
        "user-1",
        NowPlayingEntry {
            id: "user-1:web".to_owned(),
            user_name: "Melody".to_owned(),
            source: "local".to_owned(),
            device_name: "Web".to_owned(),
            track_name: "Roads".to_owned(),
            artist_name: "Portishead".to_owned(),
            album_name: None,
            cover_url: String::new(),
            is_paused: false,
            progress_ms: None,
            duration_ms: None,
            redacted: false,
        },
        None,
        PRESENCE_TTL_SECS,
        |_| Ok("full".to_owned()),
    );
    assert_eq!(registry.snapshot().len(), 1);

    let (entered, inside) = tokio::sync::oneshot::channel();
    let (let_go, release) = std::sync::mpsc::channel::<()>();
    let db = rig.runtime.db().clone();
    let holder = tokio::spawn(async move {
        db.write(Lane::Background, "brief-hold", move |_| {
            let _ = entered.send(());
            let _ = release.recv();
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
    });
    inside.await.expect("the lane is held");
    let router = with_test_principal(
        routes().with_state(rig.deps.clone()).into_router(),
        user_session("user-1"),
    );
    let save = router.oneshot(put(
        "/api/v3/me/scrobble-preferences",
        serde_json::json!({"now_playing_visibility": "offline", "auto_request_personal_mix": true}),
    ));
    let hung_up = tokio::time::timeout(Duration::from_millis(200), save).await;
    assert!(hung_up.is_err(), "the save waits behind the held lane");
    drop(let_go);
    holder.await.unwrap().expect("the hold commits");

    until("the save lands", || async {
        let prefs = rig.deps.store.prefs("user-1").await;
        (prefs.now_playing_visibility == Visibility::Offline).then_some(())
    })
    .await;
    until("offline hides the session", || async {
        registry.snapshot().is_empty().then_some(())
    })
    .await;
    until("the toggle reaches the grant", || async {
        rig.grants.toggled.load(Ordering::SeqCst).then_some(())
    })
    .await;
    rig.runtime.shutdown().await;
}
