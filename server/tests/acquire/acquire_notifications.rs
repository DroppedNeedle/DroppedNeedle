//! People's notices: queued when a request they made settles, sent to the
//! ntfy topic and Discord webhook they set, and set on their profile.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::Probe;
use crate::common::auth::{test_principal, with_test_principal};
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::state::TaskStatus;
use droppedneedle_acquire::notifications::jobs::{
    Courier, NOT_WANTED, NOTICES_OFF, Sent, TARGET_REFUSED,
};
use droppedneedle_acquire::notifications::store::{NotificationStore, Targets};
use droppedneedle_acquire::notifications::{Event, Target};
use droppedneedle_acquire::wiring::AcquireSetup;
use droppedneedle_auth::Role;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::secret_sections::NotificationSettings;
use droppedneedle_providers::discord::Webhook;
use droppedneedle_providers::executor::{Body as SentBody, Method as WireMethod};
use droppedneedle_providers::ntfy::Topic;
use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
use droppedneedle_providers::{ProviderEndpoints, Providers, RequestPriority};

/// A signed-in caller: user id, role and display name.
type Who = (&'static str, Role, &'static str);

const ADA: Who = ("u-ada", Role::User, "Ada");
const BOB: Who = ("u-bob", Role::User, "Bob");
const TRIS: Who = ("u-tris", Role::Trusted, "Tris");

const ALBUM: &str = "11111111-1111-4111-8111-111111111111";
const WEBHOOK: &str = "https://discord.com/api/webhooks/42/tok_en";

/// A production acquire bundle on a scratch database with Soulseek on, so
/// asks dispatch at once, and the three test people.
async fn setup() -> (AcquireSetup, AcquireDb, Platform) {
    let db = AcquireDb::scratch().expect("scratch db");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    crate::common::acquire::save_slskd(&platform.settings, "http://127.0.0.1:9");
    let (library, _) = crate::common::library::library_at(&platform);
    let acquire = crate::common::bundles::acquire_at(
        &platform,
        crate::common::auth::AuthRig::on(&platform).deps,
        &library,
        &crate::common::bundles::collections_at(&platform).stores,
    );
    for (id, name, role) in [
        ("u-ada", "Ada", "user"),
        ("u-bob", "Bob", "user"),
        ("u-tris", "Tris", "trusted"),
    ] {
        db.add_user(id, name, role).await.expect("user row");
    }
    (acquire, db, platform)
}

fn router(acquire: &AcquireSetup) -> Router {
    let notifications = droppedneedle_acquire::notifications::http::routes()
        .with_state(acquire.notifications.clone())
        .into_router();
    droppedneedle_acquire::requests::routes()
        .with_state(acquire.requests.clone())
        .into_router()
        .merge(notifications)
}

async fn call(
    acquire: &AcquireSetup,
    method: Method,
    uri: &str,
    who: Who,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (user_id, role, name) = who;
    let principal = test_principal(user_id, role, "sess-test", SessionKind::Standard)
        .with_username_display(name);
    let app = with_test_principal(router(acquire), principal);
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = app.oneshot(builder.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Save `who`'s targets through their profile route.
async fn set_targets(acquire: &AcquireSetup, who: Who, targets: Value) {
    let (status, body) = call(
        acquire,
        Method::PUT,
        "/api/v3/me/notifications",
        who,
        Some(targets),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn ask(acquire: &AcquireSetup, who: Who) {
    let (status, body) = call(
        acquire,
        Method::POST,
        "/api/v3/requests/albums",
        who,
        Some(json!({"musicbrainz_id": ALBUM, "artist": "Artist", "album": "Album"})),
    )
    .await;
    assert!(status.is_success(), "{status}: {body}");
}

/// Settle the one dispatched task as the worker would.
async fn settle(acquire: &AcquireSetup, status: TaskStatus) {
    let ids: Vec<String> = acquire
        .dispatch
        .journal()
        .db()
        .db()
        .column("SELECT id FROM download_tasks", []);
    assert_eq!(ids.len(), 1, "one task for the album");
    let task_id = ids[0].clone();
    acquire
        .dispatch
        .journal()
        .run("test.settle", move |store| {
            store.transition_task(&task_id, status, 1_700_000_000.0, None)
        })
        .await
        .expect("task settles");
}

/// The queued notices: `(kind, user, message)`, by kind then user.
fn queued(db: &AcquireDb) -> Vec<(String, String, String)> {
    let rows: Vec<String> = db.db().column(
        "SELECT kind || '|' || json_extract(payload_json, '$.user_id') || '|' || \
           json_extract(payload_json, '$.message') FROM durable_jobs \
         WHERE kind LIKE 'notify.%' ORDER BY kind, payload_json",
        [],
    );
    rows.iter()
        .map(|row| {
            let mut parts = row.splitn(3, '|').map(str::to_owned);
            (
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            )
        })
        .collect()
}

fn targets(topic: &str, webhook: &str, ready: bool, failed: bool) -> Value {
    json!({
        "ntfy_topic": topic,
        "discord_webhook": webhook,
        "on_request_ready": ready,
        "on_request_failed": failed,
    })
}

// Everyone who asked for the album and wants the notice gets one at each
// target they set, queued as the request settles; a person with no
// targets gets none.
#[tokio::test]
async fn a_request_that_reaches_the_library_queues_each_requesters_notices() {
    let (acquire, db, _platform) = setup().await;
    set_targets(&acquire, TRIS, targets("tris-topic", "", true, true)).await;
    set_targets(&acquire, BOB, targets("", WEBHOOK, true, true)).await;
    ask(&acquire, TRIS).await;
    ask(&acquire, BOB).await;
    ask(&acquire, ADA).await;
    assert!(queued(&db).is_empty(), "nothing before the request settles");

    settle(&acquire, TaskStatus::Completed).await;

    let line = "Album by Artist is in the library.".to_owned();
    assert_eq!(
        queued(&db),
        vec![
            (
                "notify.discord".to_owned(),
                "u-bob".to_owned(),
                line.clone()
            ),
            ("notify.ntfy".to_owned(), "u-tris".to_owned(), line),
        ]
    );
}

// A failed request queues its notice only for those who want that one.
#[tokio::test]
async fn a_failed_request_queues_its_notice_for_those_who_want_it() {
    let (acquire, db, _platform) = setup().await;
    set_targets(&acquire, TRIS, targets("tris-topic", "", true, true)).await;
    set_targets(&acquire, BOB, targets("bob-topic", "", true, false)).await;
    ask(&acquire, TRIS).await;
    ask(&acquire, BOB).await;

    settle(&acquire, TaskStatus::Failed).await;

    assert_eq!(
        queued(&db),
        vec![(
            "notify.ntfy".to_owned(),
            "u-tris".to_owned(),
            "Album by Artist could not be downloaded.".to_owned()
        )]
    );
}

// A followed artist's release and an upgrade were nobody's ask: settling
// them queues nothing.
#[tokio::test]
async fn a_followed_release_or_an_upgrade_queues_no_notice() {
    let (acquire, db, platform) = setup().await;
    set_targets(&acquire, TRIS, targets("tris-topic", "", true, true)).await;
    let queue =
        droppedneedle_kernel::jobs::queue::JobQueue::new(db.db().clone(), platform.clock.clone());
    for origin in ["follow", "upgrade"] {
        let insert = format!("{origin}-album");
        let queue = queue.clone();
        db.db()
            .write(
                droppedneedle_kernel::db::Lane::Foreground,
                "test.notices",
                move |tx| {
                    tx.execute(
                        "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, \
                           artist_name, album_title, requested_at, status, user_id, origin) \
                         VALUES (?1, ?1, 'Artist', 'Album', 1, 'imported', 'u-tris', ?2)",
                        rusqlite::params![insert, origin],
                    )?;
                    droppedneedle_acquire::notifications::queue_settled(&queue, tx, &[], &[insert])
                },
            )
            .await
            .expect("settle writes");
        assert!(queued(&db).is_empty(), "{origin}");
    }
}

/// A courier over a scripted wire: ntfy at `ntfy.example.test`, Discord's
/// webhooks under `discord.example.test`.
fn courier(
    db: &AcquireDb,
    platform: &Platform,
    wire: &Arc<ScriptedWire>,
) -> (Arc<Courier>, NotificationStore) {
    let providers = Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            discord_webhooks: "https://discord.example.test/api/webhooks".to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    let store = NotificationStore::new(db.clone(), platform.crypto.clone());
    let courier = Courier::new(
        store.clone(),
        platform.settings.live(),
        providers.ntfy.clone(),
        providers.discord.clone(),
        platform.clock.clone(),
    );
    (courier, store)
}

fn notices_on(platform: &Platform, enabled: bool) {
    platform
        .settings
        .save_secret_blocking(NotificationSettings {
            enabled,
            ntfy_server: "https://ntfy.example.test".to_owned(),
            ntfy_token: "tk_admin".into(),
        })
        .expect("notification settings save");
}

fn answer(status: u16) -> Scripted {
    Scripted::Answer {
        status,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: b"{}".to_vec(),
    }
}

fn json_body(body: &SentBody) -> Value {
    let SentBody::Json(bytes) = body else {
        panic!("a JSON body: {body:?}");
    };
    serde_json::from_slice(bytes).unwrap()
}

// A notice is published to the person's topic with the admin's token and
// posted through their webhook with mentions off.
#[tokio::test]
async fn a_notice_goes_to_the_topic_and_the_webhook_the_person_set() {
    let (_acquire, db, platform) = setup().await;
    notices_on(&platform, true);
    let wire = Arc::new(ScriptedWire::new());
    wire.on(WireMethod::Post, "https://ntfy.example.test/", answer(200));
    wire.on(
        WireMethod::Post,
        "https://discord.example.test/api/webhooks/42/tok_en",
        answer(204),
    );
    let (courier, store) = courier(&db, &platform, &wire);
    store
        .save(
            "u-tris",
            &Targets {
                ntfy_topic: Topic::parse("tris-topic"),
                discord: Webhook::parse(WEBHOOK),
                ..Targets::default()
            },
        )
        .await
        .unwrap();

    for target in Target::ALL {
        let sent = courier
            .send(
                target,
                "u-tris",
                Some(Event::Ready),
                "Ready to play",
                "Album by Artist is in the library.",
                RequestPriority::BackgroundSync,
            )
            .await;
        assert_eq!(sent, Sent::Sent, "{target:?}");
    }

    let sent = wire.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        json_body(&sent[0].body),
        json!({
            "topic": "tris-topic",
            "title": "Ready to play",
            "message": "Album by Artist is in the library.",
            "tags": ["musical_note"],
        })
    );
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|(name, value)| name == "authorization" && value == "Bearer tk_admin")
    );
    assert_eq!(
        json_body(&sent[1].body),
        json!({
            "content": "**Ready to play**\nAlbum by Artist is in the library.",
            "allowed_mentions": {"parse": []},
            "flags": 4,
        })
    );
}

// Nothing is sent while the admin has notices off, to a target the person
// removed, or for a notice they switched off; a deleted webhook fails for
// good.
#[tokio::test]
async fn a_notice_nobody_wants_is_not_sent_and_a_deleted_webhook_is_refused() {
    let (_acquire, db, platform) = setup().await;
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        WireMethod::Post,
        "https://discord.example.test/api/webhooks/42/tok_en",
        answer(404),
    );
    let (courier, store) = courier(&db, &platform, &wire);
    store
        .save(
            "u-tris",
            &Targets {
                discord: Webhook::parse(WEBHOOK),
                on_request_failed: false,
                ..Targets::default()
            },
        )
        .await
        .unwrap();
    let send = |target, event| {
        let courier = courier.clone();
        async move {
            courier
                .send(
                    target,
                    "u-tris",
                    Some(event),
                    "Title",
                    "Line",
                    RequestPriority::BackgroundSync,
                )
                .await
        }
    };

    notices_on(&platform, false);
    assert_eq!(
        send(Target::Discord, Event::Ready).await,
        Sent::Skipped(NOTICES_OFF)
    );
    notices_on(&platform, true);
    assert_eq!(
        send(Target::Ntfy, Event::Ready).await,
        Sent::Skipped(NOT_WANTED)
    );
    assert_eq!(
        send(Target::Discord, Event::Failed).await,
        Sent::Skipped(NOT_WANTED)
    );
    assert!(wire.sent().is_empty(), "nothing sent so far");
    assert_eq!(
        send(Target::Discord, Event::Ready).await,
        Sent::Refused(TARGET_REFUSED)
    );
}

// A person sets only their own targets; the webhook comes back masked, a
// masked one keeps it, an empty one removes it, and addresses that are not
// Discord webhooks or topics ntfy refuses are turned down.
#[tokio::test]
async fn a_person_sets_their_own_targets_and_the_webhook_stays_hidden() {
    let (acquire, _db, _platform) = setup().await;
    let put = |who: Who, body: Value| {
        let acquire = &acquire;
        async move {
            call(
                acquire,
                Method::PUT,
                "/api/v3/me/notifications",
                who,
                Some(body),
            )
            .await
        }
    };
    for bad in [
        targets("has space", "", true, true),
        targets(
            "",
            "https://discord.com.example.test/api/webhooks/42/tok",
            true,
            true,
        ),
    ] {
        assert_eq!(put(TRIS, bad).await.0, StatusCode::BAD_REQUEST);
    }

    let (status, saved) = put(TRIS, targets("tris-topic", WEBHOOK, true, false)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["ntfy_topic"], "tris-topic");
    assert_eq!(saved["discord_webhook"], "********");
    assert_eq!(saved["on_request_failed"], false);

    let (_, bobs) = call(&acquire, Method::GET, "/api/v3/me/notifications", BOB, None).await;
    assert_eq!(bobs["ntfy_topic"], "");
    assert_eq!(bobs["discord_webhook"], "");

    let (_, kept) = put(TRIS, targets("tris-topic", "********", true, true)).await;
    assert_eq!(kept["discord_webhook"], "********");
    let (_, cleared) = put(TRIS, targets("", "", true, true)).await;
    assert_eq!(cleared["discord_webhook"], "");
    assert_eq!(cleared["ntfy_topic"], "");
}

// A test send says the admin has notices off rather than sending nothing.
#[tokio::test]
async fn a_test_send_while_notices_are_off_says_so() {
    let (acquire, _db, _platform) = setup().await;
    set_targets(&acquire, TRIS, targets("tris-topic", "", true, true)).await;
    let (status, _) = call(
        &acquire,
        Method::POST,
        "/api/v3/me/notifications/test",
        TRIS,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}
