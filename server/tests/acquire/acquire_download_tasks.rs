//! Download tasks: the admin reimport guard behind the request history
//! card, the dispatch seam's journal reads and writes, and the worker's
//! retry pass. Scratch journal only; the reimport landing itself is covered
//! by the download import journey.

use crate::common::Probe;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::dispatch::{
    DispatchOrigin, DispatchOutcome, DispatchRequest, DispatchTarget, DownloadDispatch,
};
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::worker::{DownloadWorker, run_startup_recovery};
use droppedneedle_acquire::downloads::{
    state::{AttemptDisposition, AttemptState, TaskStatus},
    store::{DownloadStore, NewTask, StoreError, TaskOutcome},
};
use droppedneedle_acquire::reason::Reason;
use droppedneedle_acquire::test_support::downloads_router;
use droppedneedle_auth::Role;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::ids::UuidGenerator;
use serde_json::Value;
use tower::ServiceExt as _;

use crate::common::acquire::{
    FixedAlbums, PEER_FILE, review_off_in, save_slskd, soulseek_peer, worker_over,
};
use crate::common::auth::{test_principal, with_test_principal};
use crate::common::bundles::quiet_ticks;
use droppedneedle_testkit::slskd::MockSlskd;
use serde_json::json;

/// A signed-in caller: user id and role.
type Who = (&'static str, Role);

const ADMIN: Who = ("u-root", Role::Admin);
const USER: Who = ("u-ada", Role::User);

fn task(id: &str) -> NewTask {
    NewTask {
        id: id.to_owned(),
        user_id: "u-ada".to_owned(),
        artist_name: "artist".to_owned(),
        album_title: "album".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        origin: "user".to_owned(),
        retry_count: 0,
    }
}

fn now_f64() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|span| span.as_secs_f64())
        .unwrap_or(0.0)
}

/// Scratch journal with one failed task whose download left its files
/// (`t-linked`, a preserved soulseek attempt), one failed task that never
/// downloaded (`t-bare`), and one live task (`t-live`).
async fn journal() -> Arc<Journal> {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    journal
        .run("test.seed", |store| {
            let now = now_f64();
            for id in ["t-linked", "t-bare", "t-live"] {
                store.insert_task(&task(id), now)?;
            }
            store.insert_attempt(
                "t-linked-a0",
                "t-linked",
                "soulseek",
                0,
                "",
                r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":""}"#,
                AttemptState::Preserved,
                now,
            )?;
            store.transition_task(
                "t-linked",
                TaskStatus::Failed,
                now,
                Some(TaskOutcome::new(Reason::DownloadFailed, "mount gone")),
            )?;
            store.transition_task(
                "t-bare",
                TaskStatus::Failed,
                now,
                Some(TaskOutcome::new(Reason::DownloadFailed, "mount gone")),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    journal
}

fn post(uri: &str, who: Who) -> (Request<Body>, Who) {
    let request = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::empty())
        .unwrap();
    (request, who)
}

fn delete(uri: &str, who: Who) -> (Request<Body>, Who) {
    let request = Request::builder()
        .method(Method::DELETE)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    (request, who)
}

/// The production worker over `journal`, its settings beside the scratch
/// database, with no download client set up.
async fn idle_worker(journal: &Arc<Journal>) -> Arc<DownloadWorker> {
    let (worker, _) = worker_over(
        journal.db(),
        journal.clone(),
        &settings_beside(journal),
        staging_for(journal).join("slskd"),
        Arc::new(FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;
    worker
}

/// The production worker over `journal` with Soulseek on, at `mock`, and
/// the search review off.
async fn soulseek_worker(journal: &Arc<Journal>, mock: &MockSlskd) -> Arc<DownloadWorker> {
    let settings = settings_beside(journal);
    save_slskd(&settings, &mock.base_url());
    review_off_in(&settings);
    let (worker, _) = worker_over(
        journal.db(),
        journal.clone(),
        &settings,
        staging_for(journal).join("slskd"),
        Arc::new(FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;
    worker
}

async fn send(journal: &Arc<Journal>, request: (Request<Body>, Who)) -> (StatusCode, Value) {
    send_to(idle_worker(journal).await, request).await
}

/// [`send`] through the routes over `worker`.
async fn send_to(
    worker: Arc<DownloadWorker>,
    (req, who): (Request<Body>, Who),
) -> (StatusCode, Value) {
    let principal = test_principal(who.0, who.1, "sess-test", SessionKind::Standard);
    let router = downloads_router(worker).expect("router builds");
    let response = with_test_principal(router, principal)
        .oneshot(req)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

/// The dispatch seam reads a task's progress and the reimport guard from
/// the journal. The route refuses non-admins, answers 404 for missing,
/// never-downloaded and live tasks, and 409 for a reimportable task whose
/// download client is gone, which stays failed.
#[tokio::test]
async fn reimport_guard_and_task_snapshot() {
    let journal = journal().await;
    let dispatch = dispatch_over(journal.clone());

    let snapshot = dispatch.task("t-linked").await.unwrap().unwrap();
    assert_eq!(snapshot.status, TaskStatus::Failed);
    assert_eq!(snapshot.error_message.as_deref(), Some("mount gone"));
    assert_eq!(snapshot.progress_percent, 0);
    assert!(dispatch.task("nope").await.unwrap().is_none());

    assert!(dispatch.reimportable("t-linked").await.unwrap());
    assert!(!dispatch.reimportable("t-bare").await.unwrap());
    assert!(!dispatch.reimportable("t-live").await.unwrap());
    assert!(!dispatch.reimportable("nope").await.unwrap());

    let (status, _) = send(
        &journal,
        post("/api/v3/downloads/tasks/t-linked/reimport", USER),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    for id in ["t-bare", "t-live", "nope"] {
        let (status, _) = send(
            &journal,
            post(&format!("/api/v3/downloads/tasks/{id}/reimport"), ADMIN),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
    }

    let (status, _) = send(
        &journal,
        post("/api/v3/downloads/tasks/t-linked/reimport", ADMIN),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let row = journal
        .run("test.read", |store| store.get_task("t-linked"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, TaskStatus::Failed);
}

/// Dispatch over `journal`, with settings beside its scratch database.
fn dispatch_over(journal: Arc<Journal>) -> DownloadDispatch {
    let policy = settings_beside(&journal).live();
    DownloadDispatch::new(journal, Arc::new(UuidGenerator), policy)
}

/// Default settings beside the journal's scratch database.
fn settings_beside(journal: &Journal) -> droppedneedle_kernel::runtime_config::ConfigStore {
    let dir = journal
        .db()
        .path()
        .parent()
        .expect("scratch dir")
        .join("settings");
    droppedneedle_acquire::test_support::scratch_settings(&dir).expect("settings open")
}

fn staging_for(journal: &Journal) -> std::path::PathBuf {
    journal
        .db()
        .path()
        .parent()
        .expect("scratch database directory")
        .join("staging")
}

fn task_count(db: &AcquireDb) -> i64 {
    db.db().one("SELECT COUNT(*) FROM download_tasks", [])
}

// A dispatch whose task insert fails keeps no idempotency key, so the
// next dispatch with that key starts a real task instead of answering a
// task id that was never written.
#[tokio::test]
async fn failed_dispatch_keeps_no_key() {
    let db = AcquireDb::scratch().unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let dispatch = dispatch_over(journal.clone());
    let request = DispatchRequest {
        user_id: "u-new".to_owned(),
        target: DispatchTarget::Album {
            release_group_mbid: "rg-1".to_owned(),
        },
        artist_name: "artist".to_owned(),
        title: "album".to_owned(),
        origin: DispatchOrigin::User,
        release_mbid: None,
        wanted: Vec::new(),
        planned_album: None,
        idempotency_key: Some("ask-1".to_owned()),
        health_replace: None,
    };
    // No such user yet: the task insert fails on its foreign key.
    assert!(dispatch.dispatch(&request).await.is_err());

    db.add_user("u-new", "New", "user").await.unwrap();
    let DispatchOutcome::Dispatched { task_id } = dispatch.dispatch(&request).await.unwrap() else {
        panic!("dispatch starts a task");
    };
    let row = journal
        .run("test.read", move |store| store.get_task(&task_id))
        .await
        .unwrap();
    assert!(row.is_some(), "the answered task exists");
}

// Cancel marks the live transfer for discard in the same write that
// cancels the task, so the cleanup pass stops the client transfer.
#[tokio::test]
async fn cancel_hands_the_transfer_to_cleanup() {
    let journal = journal().await;
    journal
        .run("test.attempt", |store| {
            store.insert_attempt(
                "t-live-a0",
                "t-live",
                "usenet",
                0,
                "job-1",
                "{}",
                AttemptState::Acquiring,
                now_f64(),
            )
        })
        .await
        .unwrap();
    dispatch_over(journal.clone())
        .cancel("t-live")
        .await
        .unwrap();

    let (task, attempt) = journal
        .run("test.read", |store| {
            Ok((store.get_task("t-live")?, store.get_attempt("t-live-a0")?))
        })
        .await
        .unwrap();
    assert_eq!(task.unwrap().status, TaskStatus::Cancelled);
    let attempt = attempt.unwrap();
    assert_eq!(attempt.state, AttemptState::CleanupPending);
    assert_eq!(attempt.disposition, AttemptDisposition::Discard);
}

// An auto-retry whose successor insert fails is tried again on the next
// pass instead of being suppressed for good.
#[tokio::test]
async fn failed_retry_insert_retries_next_pass() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(&task("t-failed"), 1_000.0)?;
            store.transition_task(
                "t-failed",
                TaskStatus::Failed,
                1_000.0,
                Some(TaskOutcome::new(Reason::NoSource, "no peers")),
            )
        })
        .await
        .unwrap();
    db.write("test.trigger", |tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_retry BEFORE INSERT ON download_tasks \
             WHEN NEW.retry_count > 0 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let worker = idle_worker(&journal).await;

    worker.run_once(1).await;
    assert_eq!(task_count(&db), 1, "the injected failure blocks the insert");

    db.write("test.untrigger", |tx| {
        tx.execute_batch("DROP TRIGGER fail_retry;")?;
        Ok(())
    })
    .await
    .unwrap();
    worker.run_once(2).await;
    assert_eq!(task_count(&db), 2, "the next pass spawns the successor");
}

// One live download per album, retries included: a failed task whose
// album another user's download already fetches, or the library already
// holds, spawns no retry. It stops, and its row says why. A failed task
// with neither still retries.
#[tokio::test]
async fn a_retry_stops_once_the_album_is_on_its_way_or_in() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    db.add_user("u-bob", "Bob", "user").await.unwrap();
    db.write("test.seed_library", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'A', 'a', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, album_artist_name, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'A', 'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, bit_rate, ingest_source,
               imported_at, membership_source, availability)
               VALUES ('tr1', 'al1', 'r1', 'a.mp3', 'a.mp3', 'h', 1, 0, 's', 'T', 't', 'T', 't',
                 'mp3', 320, 'scan', 0, 'automatic', 'indexed');
             INSERT INTO local_album_external_identities
               (local_album_id, release_group_mbid, decision_source, selected_at)
               VALUES ('al1', 'rg-held', 'automatic', 0);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            for (id, group) in [
                ("t-busy", "rg-busy"),
                ("t-held", "rg-held"),
                ("t-plain", "rg-plain"),
            ] {
                let row = NewTask {
                    release_group_mbid: group.to_owned(),
                    ..task(id)
                };
                store.insert_task(&row, 1_000.0)?;
                store.transition_task(
                    id,
                    TaskStatus::Failed,
                    1_000.0,
                    Some(TaskOutcome::new(Reason::NoSource, "no peers")),
                )?;
            }
            // Bob asked for the busy album since, in another case.
            let live = NewTask {
                user_id: "u-bob".to_owned(),
                release_group_mbid: "RG-BUSY".to_owned(),
                ..task("t-bob")
            };
            store.insert_task(&live, 2_000.0)
        })
        .await
        .unwrap();
    let worker = idle_worker(&journal).await;

    worker.run_once(1).await;

    assert_eq!(task_count(&db), 5, "only the plain failure retried");
    let (_, body) = send(&journal, get("/api/v3/downloads/tasks", USER)).await;
    let items = body["items"].as_array().cloned().unwrap_or_default();
    let row = |id: &str| {
        items
            .iter()
            .find(|item| item["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} listed: {body}"))
    };
    for (id, code, text) in [
        ("t-busy", "already_downloading", "Already downloading."),
        ("t-held", "already_in_library", "Already in your library."),
    ] {
        let row = row(id);
        assert_eq!(row["status"], "cancelled", "{id}: {row}");
        assert_eq!(row["reason"]["code"], code, "{id}: {row}");
        assert_eq!(row["reason"]["text"], text, "{id}: {row}");
        assert!(row["next_retry_at"].is_null(), "{id}: no retry is due");
    }
    assert_eq!(row("t-plain")["status"], "failed");
}

// A failed task the retry pass never looks at again, past the retry ceiling or
// superseded by a newer task of the same ask, is settled in the hourly slot once
// the library holds its album. One whose album the library lacks stays failed.
#[tokio::test]
async fn failed_tasks_no_retry_will_touch_settle_once_the_library_holds_the_album() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    db.add_user("u-bob", "Bob", "user").await.unwrap();
    db.write("test.seed_library", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'A', 'a', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, album_artist_name, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'A', 'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, bit_rate, ingest_source,
               imported_at, membership_source, availability)
               VALUES ('tr1', 'al1', 'r1', 'a.mp3', 'a.mp3', 'h', 1, 0, 's', 'T', 't', 'T', 't',
                 'mp3', 320, 'scan', 0, 'automatic', 'indexed');
             INSERT INTO local_album_external_identities
               (local_album_id, release_group_mbid, decision_source, selected_at)
               VALUES ('al1', 'rg-held', 'automatic', 0);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            // Ada's two asks ran past any retry ceiling: one for the album
            // the library holds, one for an album it lacks.
            for (id, group) in [("t-exhausted", "rg-held"), ("t-lost", "rg-lost")] {
                let row = NewTask {
                    release_group_mbid: group.to_owned(),
                    retry_count: 99,
                    ..task(id)
                };
                store.insert_task(&row, 1_000.0)?;
                store.transition_task(
                    id,
                    TaskStatus::Failed,
                    1_000.0,
                    Some(TaskOutcome::new(Reason::NoSource, "no peers")),
                )?;
            }
            // Bob's ask for the held album failed, then failed again on a retry.
            for (id, count, at) in [("t-old", 0, 1_000.0), ("t-new", 1, 2_000.0)] {
                let row = NewTask {
                    user_id: "u-bob".to_owned(),
                    release_group_mbid: "rg-held".to_owned(),
                    retry_count: count,
                    ..task(id)
                };
                store.insert_task(&row, at)?;
                store.transition_task(
                    id,
                    TaskStatus::Failed,
                    at,
                    Some(TaskOutcome::new(Reason::NoSource, "no peers")),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let worker = idle_worker(&journal).await;

    // Off the hourly slot nothing settles: the retry pass stops the newest of
    // Bob's two itself, and the rest stay as they were.
    worker.run_once(1).await;
    let (_, body) = send(&journal, get("/api/v3/downloads/tasks", ADMIN)).await;
    let status = |body: &Value, id: &str| {
        body["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id))
            .map(|item| item["status"].clone())
            .unwrap_or_else(|| panic!("{id} listed: {body}"))
    };
    assert_eq!(status(&body, "t-exhausted"), "failed");
    assert_eq!(status(&body, "t-old"), "failed");

    worker.run_once(120).await;

    let (_, body) = send(&journal, get("/api/v3/downloads/tasks", ADMIN)).await;
    let items = body["items"].as_array().cloned().unwrap_or_default();
    for id in ["t-exhausted", "t-old"] {
        let row = items
            .iter()
            .find(|item| item["id"] == id)
            .unwrap_or_else(|| panic!("{id} listed: {body}"));
        assert_eq!(row["status"], "cancelled", "{id}: {row}");
        assert_eq!(row["reason"]["code"], "already_in_library", "{id}: {row}");
        assert_eq!(
            row["reason"]["text"], "Already in your library.",
            "{id}: {row}"
        );
    }
    assert_eq!(
        status(&body, "t-lost"),
        "failed",
        "the library lacks its album"
    );
}

fn get(uri: &str, who: Who) -> (Request<Body>, Who) {
    let request = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    (request, who)
}

// The queue journey: a user sees only their own tasks, each failure
// carries one plain reason from the import decision, a retry clears the
// album's blocklist and starts a successor, cancel stops it, clear removes
// what won't run again, the blocklist stays admin only and an admin clears
// it.
#[tokio::test]
async fn queue_journey_scopes_explains_retries_and_clears() {
    use droppedneedle_acquire::downloads::QUARANTINE_TTL_SECONDS;
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    db.add_user("u-bob", "Bob", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    journal
        .run("test.seed", |store| {
            let now = now_f64();
            store.insert_task(&task("q-failed"), now)?;
            store.insert_task(&task("q-done"), now - 10.0)?;
            store.insert_task(
                &NewTask {
                    user_id: "u-bob".to_owned(),
                    // Another album: a live download of Ada's would turn
                    // her retry into that download.
                    release_group_mbid: "rg-bob".to_owned(),
                    ..task("q-bob")
                },
                now,
            )?;
            store.transition_task(
                "q-failed",
                TaskStatus::Failed,
                now,
                Some(TaskOutcome::new(Reason::DownloadFailed, "x")),
            )?;
            store.transition_task("q-done", TaskStatus::Completed, now, None)?;
            store.record_import_decision(&ImportDecisionRow {
                task_id: "q-failed".to_owned(),
                outcome: ImportOutcome::Rejected,
                reason_code: Some(Reason::WrongAlbum),
                checks_json: "[]".to_owned(),
                missing_positions: "[]".to_owned(),
                decided_at: now,
                ..Default::default()
            })?;
            store.record_quarantine(
                "soulseek",
                "peer/a.flac",
                "download_failed",
                None,
                Some("rg-1"),
                now,
                QUARANTINE_TTL_SECONDS,
            )
        })
        .await
        .unwrap();

    let (status, body) = send(&journal, get("/api/v3/downloads/tasks", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "own tasks only: {body}");
    let failed = items.iter().find(|item| item["id"] == "q-failed").unwrap();
    assert_eq!(failed["reason"]["code"], "wrong_album");
    assert!(failed["reason"]["action"].as_str().unwrap().len() > 10);
    assert_eq!(failed["decision"]["outcome"], "rejected");
    let (status, _) = send(&journal, get("/api/v3/downloads/quarantine", USER)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, body) = send(&journal, get("/api/v3/downloads/quarantine", ADMIN)).await;
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["username"], "peer");
    assert_eq!(body["items"][0]["album_title"], "album");
    assert_eq!(body["items"][0]["artist_name"], "artist");

    let (status, body) = send(
        &journal,
        post("/api/v3/downloads/tasks/q-failed/retry", USER),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let successor = body["task_id"].as_str().unwrap().to_owned();
    let (_, body) = send(&journal, get("/api/v3/downloads/quarantine", ADMIN)).await;
    assert_eq!(body["items"].as_array().map(Vec::len), Some(0));
    assert_eq!(body["total"], 0);

    journal
        .run("test.seed", |store| {
            let blocked = |identity: &str, album: Option<&str>| {
                store.record_quarantine(
                    "soulseek",
                    identity,
                    "download_failed",
                    None,
                    album,
                    now_f64(),
                    QUARANTINE_TTL_SECONDS,
                )
            };
            blocked("peer/b.flac", Some("rg-2"))?;
            blocked("peer/c.flac", None)
        })
        .await
        .unwrap();
    let clear = "/api/v3/downloads/quarantine/clear";
    let (status, _) = send(&journal, post(clear, USER)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = send(&journal, post(clear, ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 2, "every entry, whatever its album");
    let (_, body) = send(&journal, get("/api/v3/downloads/quarantine", ADMIN)).await;
    assert_eq!(body["items"].as_array().map(Vec::len), Some(0));
    assert_eq!(body["total"], 0);

    let uri = format!("/api/v3/downloads/tasks/{successor}/cancel");
    let (status, _) = send(&journal, post(&uri, USER)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = send(&journal, post("/api/v3/downloads/clear", USER)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["cleared"], 3,
        "the done task, the cancelled retry and the failure it retried"
    );

    let now_ms = (now_f64() * 1000.0) as i64;
    journal
        .db()
        .write("test.seed_held", move |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
                   release_group_mbid, state, created_at, expires_at) \
                 VALUES (1, 'u-bob', 'download', 'album:rg-bob-held', 'rg-bob-held', 'held', \
                   {now_ms}, {now_ms} + 86400000);"
            ))?;
            Ok(())
        })
        .await
        .unwrap();

    let (_, body) = send(&journal, get("/api/v3/downloads/activity-summary", USER)).await;
    assert_eq!(body["failed_count"], 0);
    assert_eq!(body["active_count"], 0);
    assert_eq!(
        body["held_count"], 0,
        "a non-admin's held count excludes another user's held entry: {body}"
    );
    let (_, body) = send(&journal, get("/api/v3/downloads/activity-summary", ADMIN)).await;
    assert_eq!(
        body["held_count"], 1,
        "an admin's held count includes another user's held entry: {body}"
    );
}

// Quarantine grouping, opaque plugin identities, keyset paging and group
// delete: Soulseek groups by (release_group, user) across timestamps and discs
// or by (user, folder) with no release group; other sources never group; plugin
// identities (even `<text>\x1f<digits>`) never leak; keyset paging neither
// repeats nor skips when rows arrive between pages.
#[tokio::test]
async fn quarantine_list_groups_pages_and_hides_identities() {
    use droppedneedle_acquire::downloads::QUARANTINE_TTL_SECONDS;

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let now = now_f64();
    let expired_ms = ((now - QUARANTINE_TTL_SECONDS - 3600.0) * 1000.0) as i64;
    let json_payload = r#"{"url":"https://secret.example/tracks/86330326","track_count":13}"#;
    let delim_payload = "opaque-plugin-token\u{1f}340";

    journal
        .run("test.seed", move |store| {
            store.insert_task(
                &NewTask {
                    artist_name: "Old Artist".to_owned(),
                    album_title: "Old Title".to_owned(),
                    release_group_mbid: "rg-plugin".to_owned(),
                    ..task("qp-old")
                },
                now - 600.0,
            )?;
            store.insert_task(
                &NewTask {
                    artist_name: "Halcyon Press".to_owned(),
                    album_title: "Copper & Static".to_owned(),
                    release_group_mbid: "rg-plugin".to_owned(),
                    ..task("qp-new")
                },
                now - 5.0,
            )?;
            store.insert_task(&task("qs-album"), now - 10.0)?;
            // 1. Plugin JSON payload with known release group.
            store.record_quarantine(
                "plugin:qobuz-dl",
                json_payload,
                "download_failed",
                Some(TaskOutcome::new(
                    Reason::DownloadFailed,
                    "upstream stream link expired (HTTP 410)",
                )),
                Some("rg-plugin"),
                now - 10.0,
                QUARANTINE_TTL_SECONDS,
            )?;
            // 2. Plugin `<text>0x1F<digits>` identity with no release group.
            store.record_quarantine(
                "plugin:qobuz-dl",
                delim_payload,
                "download_failed",
                Some(TaskOutcome::new(Reason::DownloadFailed, "plugin failed")),
                None,
                now - 15.0,
                QUARANTINE_TTL_SECONDS,
            )?;
            // 3. Soulseek: 01.flac blocked earlier, then the whole multi-disc
            // folder fails later (INSERT OR IGNORE keeps 01.flac's older row).
            store.record_quarantine(
                "soulseek",
                "vinylhoarder/Music/CD1/01.flac",
                "download_failed",
                Some(TaskOutcome::new(Reason::Stalled, "stalled earlier")),
                Some("rg-1"),
                now - 3600.0,
                QUARANTINE_TTL_SECONDS,
            )?;
            for path in [
                "vinylhoarder/Music/CD1/01.flac",
                "vinylhoarder/Music/CD1/02.flac",
                "vinylhoarder/Music/CD2/03.flac",
            ] {
                store.record_quarantine(
                    "soulseek",
                    path,
                    "download_failed",
                    Some(TaskOutcome::new(Reason::Stalled, "stalled after 180s")),
                    Some("rg-1"),
                    now - 20.0,
                    QUARANTINE_TTL_SECONDS,
                )?;
            }
            // 4. Legacy 0x1F Soulseek row of another peer for rg-1.
            store.record_quarantine(
                "soulseek",
                "oldpeer\u{1f}Music\\Saltwater Live\\01.flac",
                "verify_failed",
                Some(TaskOutcome::new(
                    Reason::WrongAlbum,
                    "the files' tags name a different album",
                )),
                Some("rg-1"),
                now - 30.0,
                QUARANTINE_TTL_SECONDS,
            )?;
            // 5 & 6. Two Usenet releases, same source, no release group, same timestamp.
            store.record_quarantine(
                "usenet",
                "album.one.flac\u{1f}320",
                "verify_failed",
                Some(TaskOutcome::new(Reason::NoAudio, "no audio tracks")),
                None,
                now - 40.0,
                QUARANTINE_TTL_SECONDS,
            )?;
            store.record_quarantine(
                "usenet",
                "album.two.flac\u{1f}410",
                "verify_failed",
                Some(TaskOutcome::new(Reason::NoAudio, "no audio tracks")),
                None,
                now - 40.0,
                QUARANTINE_TTL_SECONDS,
            )?;
            // 7 & 8. Two Soulseek folders, same peer, no release group, same timestamp.
            // Album A mixes NULL and '' (v2 carry-over) release_group_mbid and
            // whitespace around the username: both belong to one group and must be
            // deleted together.
            for (path, rg) in [
                ("folderpeer/Music/Album A/01.flac", None),
                ("  folderpeer /Music/Album A/02.flac", Some("")),
                ("folderpeer/Music/Album B/01.flac", None),
            ] {
                store.record_quarantine(
                    "soulseek",
                    path,
                    "download_failed",
                    None,
                    rg,
                    now - 50.0,
                    QUARANTINE_TTL_SECONDS,
                )?;
            }
            // 9. Deezer with no release group.
            store.record_quarantine(
                "deezer",
                "deezer:album:999",
                "download_failed",
                Some(TaskOutcome::new(Reason::AccountRefused, "")),
                None,
                now - 60.0,
                QUARANTINE_TTL_SECONDS,
            )?;
            // 10 & 11. Blank-user Soulseek rows stay ungrouped and delete by id.
            for path in ["   /Music/Blank/01.flac", "   /Music/Blank/02.flac"] {
                store.record_quarantine(
                    "soulseek",
                    path,
                    "download_failed",
                    None,
                    None,
                    now - 70.0,
                    QUARANTINE_TTL_SECONDS,
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    // Expired rows inserted directly: one standalone, one belonging to vinylhoarder/rg-1.
    db.write("test.seed_expired", move |tx| {
        tx.execute(
            "INSERT INTO download_quarantine (source, identity, release_group_mbid, reason, quarantined_at) \
             VALUES ('usenet', 'expired.release\u{1f}100', NULL, 'download_failed', ?1), \
                    ('soulseek', 'vinylhoarder/Music/CD1/00.flac', 'rg-1', 'download_failed', ?1)",
            rusqlite::params![expired_ms],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let (status, body) = send(&journal, get("/api/v3/downloads/quarantine", ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body_text = body.to_string();
    for secret in [
        "secret.example",
        "86330326",
        "opaque-plugin-token",
        "expired.release",
    ] {
        assert!(!body_text.contains(secret), "leaked {secret}: {body_text}");
    }
    assert_eq!(body["total"], 11, "eleven live groups: {body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 11, "{body}");

    // Plugin with JSON payload + known album; no removed wire fields.
    assert_eq!(items[0]["album_title"], "Copper & Static");
    assert_eq!(items[0]["artist_name"], "Halcyon Press");
    assert_eq!(
        items[0]["detail"],
        "upstream stream link expired (HTTP 410)"
    );
    for removed in ["identity", "client_id", "filename", "reason", "reason_code"] {
        assert!(
            items[0].get(removed).is_none(),
            "removed field {removed} present"
        );
    }
    // Plugin with `<text>0x1F<digits>` identity never exposes its text.
    assert_eq!(items[1]["album_title"], "Unknown album");
    assert!(items[1]["release_name"].is_null());

    // Multi-timestamp, multi-disc Soulseek group: 3 live files (expired 00.flac not counted).
    assert_eq!(items[2]["username"], "vinylhoarder");
    assert_eq!(items[2]["folder"], "CD2");
    assert_eq!(items[2]["file_count"], 3);
    assert!(items[2]["detail"].is_null(), "stalled detail dropped");
    let slsk_group_id = items[2]["id"].as_i64().unwrap();

    // Legacy 0x1F Soulseek row.
    assert_eq!(items[3]["username"], "oldpeer");
    assert_eq!(items[3]["folder"], "Saltwater Live");
    assert_eq!(items[3]["detail"], "the files' tags name a different album");

    // Two Usenet releases at identical timestamp stay separate.
    let usenet_titles: Vec<&str> = items[4..6]
        .iter()
        .map(|row| row["album_title"].as_str().unwrap())
        .collect();
    assert!(usenet_titles.contains(&"album.one.flac") && usenet_titles.contains(&"album.two.flac"));
    let usenet_one_id = items[4]["id"].as_i64().unwrap();
    let usenet_two_title = items[5]["album_title"].as_str().unwrap().to_owned();

    // Two Soulseek folders at identical timestamp with no release group stay separate.
    let folder_a = items[6..8]
        .iter()
        .find(|r| r["folder"] == "Album A")
        .expect("Album A");
    let folder_b = items[6..8]
        .iter()
        .find(|r| r["folder"] == "Album B")
        .expect("Album B");
    assert_eq!(folder_a["file_count"], 2);
    assert_eq!(folder_b["file_count"], 1);
    let folder_a_id = folder_a["id"].as_i64().unwrap();
    assert_eq!(items[8]["album_title"], "Unknown album");
    // Blank-user Soulseek rows stay ungrouped (two separate 1-file rows).
    assert_eq!(items[9]["file_count"], 1);
    assert_eq!(items[10]["file_count"], 1);
    let blank_one_id = items[9]["id"].as_i64().unwrap();

    // Keyset paging: inserting a brand-new row between page 1 and page 2
    // neither repeats nor skips any existing group.
    let (_, p1) = send(&journal, get("/api/v3/downloads/quarantine?limit=3", ADMIN)).await;
    assert_eq!(p1["total"], 11);
    let mut seen_ids: Vec<i64> = p1["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    let mut cursor = p1["next_cursor"].as_str().map(str::to_owned);
    assert!(cursor.is_some());
    journal
        .run("test.insert_between_pages", move |store| {
            store.record_quarantine(
                "usenet",
                "arrived.mid.page\u{1f}200",
                "download_failed",
                None,
                None,
                now - 1.0,
                QUARANTINE_TTL_SECONDS,
            )
        })
        .await
        .unwrap();
    while let Some(next) = cursor {
        let uri = format!("/api/v3/downloads/quarantine?limit=3&cursor={next}");
        let (status, page) = send(&journal, get(&uri, ADMIN)).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["total"], 12, "total reflects newly added row");
        for row in page["items"].as_array().unwrap() {
            seen_ids.push(row["id"].as_i64().unwrap());
        }
        cursor = page["next_cursor"].as_str().map(str::to_owned);
    }
    let original_ids: Vec<i64> = items.iter().map(|r| r["id"].as_i64().unwrap()).collect();
    assert_eq!(
        seen_ids, original_ids,
        "keyset paging repeats and skips nothing"
    );
    let (status, _) = send(
        &journal,
        get("/api/v3/downloads/quarantine?cursor=bad", ADMIN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Deleting vinylhoarder's group removes ALL 4 rows (earlier, later, and expired).
    let (status, _) = send(
        &journal,
        delete(
            &format!("/api/v3/downloads/quarantine/{slsk_group_id}"),
            ADMIN,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(
        &journal,
        delete(
            &format!("/api/v3/downloads/quarantine/{slsk_group_id}"),
            ADMIN,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let vinyl_left: i64 = db.db().one(
        "SELECT COUNT(*) FROM download_quarantine WHERE identity LIKE 'vinylhoarder%'",
        [],
    );
    assert_eq!(
        vinyl_left, 0,
        "deleting a group removes older and expired rows too"
    );

    // Deleting one same-timestamp Usenet release leaves the other blocked.
    let (status, _) = send(
        &journal,
        delete(
            &format!("/api/v3/downloads/quarantine/{usenet_one_id}"),
            ADMIN,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, after_usenet) = send(&journal, get("/api/v3/downloads/quarantine", ADMIN)).await;
    assert!(after_usenet.to_string().contains(&usenet_two_title));

    // Deleting Album A frees both its NULL and '' rows and leaves Album B blocked.
    let (status, _) = send(
        &journal,
        delete(
            &format!("/api/v3/downloads/quarantine/{folder_a_id}"),
            ADMIN,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let album_a_left: i64 = db.db().one(
        "SELECT COUNT(*) FROM download_quarantine WHERE identity LIKE '%/Music/Album A/%'",
        [],
    );
    assert_eq!(
        album_a_left, 0,
        "deleting a no-RG group removes both NULL and empty-string rows"
    );
    let (_, after_folder) = send(&journal, get("/api/v3/downloads/quarantine", ADMIN)).await;
    let text = after_folder.to_string();
    assert!(!text.contains("Album A") && text.contains("Album B"));

    // Deleting one blank-user Soulseek row removes only that row.
    let (status, _) = send(
        &journal,
        delete(
            &format!("/api/v3/downloads/quarantine/{blank_one_id}"),
            ADMIN,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let blank_left: i64 = db.db().one(
        "SELECT COUNT(*) FROM download_quarantine WHERE identity LIKE '   /Music/Blank/%'",
        [],
    );
    assert_eq!(blank_left, 1, "blank-user row deletes only by id");
}

// Clear hides what History lists that won't run again: a failure out of
// retries, a partial download, a stopped one, a finished one and a failed
// upgrade. A failure the retry pass will retry, a failure whose files wait
// in Held files, live downloads and other people's stay shown. Hidden tasks
// leave the list, its album filter and the failed count, and Retry all
// failed skips them, but nothing is deleted: a hidden failure's turned-down
// copy is still remembered and its kept files stay. Retry import shows a
// hidden task again. An admin's Clear covers everyone.
#[tokio::test]
async fn clear_hides_what_will_not_run_again() {
    use TaskStatus::{Cancelled, Completed, Failed, Partial};
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    db.add_user("u-bob", "Bob", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let now = now_f64();
    journal
        .run("test.seed", move |store| {
            for (id, user, group, origin, retries, age, status) in [
                (
                    "c-dismiss-0",
                    "u-ada",
                    "rg-dismiss",
                    "user",
                    0,
                    70.0,
                    Failed,
                ),
                (
                    "c-dismiss-1",
                    "u-ada",
                    "rg-dismiss",
                    "user",
                    1,
                    65.0,
                    Failed,
                ),
                (
                    "c-dismiss-2",
                    "u-ada",
                    "rg-dismiss",
                    "user",
                    99,
                    60.0,
                    Failed,
                ),
                (
                    "c-dismiss-bob",
                    "u-bob",
                    "rg-dismiss",
                    "user",
                    99,
                    58.0,
                    Failed,
                ),
                ("c-spent", "u-ada", "rg-spent", "user", 99, 50.0, Failed),
                ("c-short", "u-ada", "rg-short", "user", 99, 45.0, Partial),
                ("c-stopped", "u-ada", "rg-stop", "user", 0, 40.0, Cancelled),
                ("c-done", "u-ada", "rg-done", "user", 0, 35.0, Completed),
                ("c-upgrade", "u-ada", "rg-up", "upgrade", 99, 30.0, Failed),
                ("c-hunting", "u-ada", "rg-chain", "user", 1, 20.0, Failed),
                ("c-held", "u-ada", "rg-held", "user", 99, 10.0, Failed),
                ("c-bob", "u-bob", "rg-bob", "user", 99, 10.0, Failed),
            ] {
                let row = NewTask {
                    user_id: user.to_owned(),
                    release_group_mbid: group.to_owned(),
                    origin: origin.to_owned(),
                    retry_count: retries,
                    ..task(id)
                };
                store.insert_task(&row, now - age)?;
                store.transition_task(
                    id,
                    status,
                    now - age,
                    Some(TaskOutcome::new(Reason::DownloadFailed, "x")),
                )?;
            }
            store.insert_task(
                &NewTask {
                    release_group_mbid: "rg-live".to_owned(),
                    ..task("c-live")
                },
                now,
            )?;
            // The failure out of retries kept its files and turned down the
            // copy as the wrong track.
            store.insert_attempt(
                "a-kept",
                "c-spent",
                "soulseek",
                0,
                "",
                r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":""}"#,
                AttemptState::Preserved,
                now - 50.0,
            )?;
            store.record_import_decision(&ImportDecisionRow {
                task_id: "c-spent".to_owned(),
                attempt_id: Some("a-kept".to_owned()),
                outcome: ImportOutcome::Rejected,
                reason_code: Some(Reason::WrongTrack),
                checks_json: "[]".to_owned(),
                missing_positions: "[]".to_owned(),
                decided_at: now - 50.0,
                ..Default::default()
            })
        })
        .await
        .unwrap();
    let now_ms = (now * 1000.0) as i64;
    db.write("test.seed_held", move |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
               release_group_mbid, state, created_at, expires_at) \
             VALUES (1, 'u-ada', 'download', 'album:rg-held', 'rg-held', 'held', \
               {now_ms}, {now_ms} + 86400000); \
             INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, \
               reason, state, created_at, source_task_id) \
             VALUES (1, 'held', 'h.flac', '01.flac', 'soulseek', 'weak_match', 'held', \
               {now_ms}, 'c-held'); \
             INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, user_id, \
               artist_name, album_title, kind, state, created_at, next_check_at) \
             VALUES ('rg-dismiss', 'rg-dismiss', 'u-ada', 'Band', 'Album', 'missing', \
               'watching', {now_ms}, {now_ms} + 86400000);"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
    let listed = |body: &Value| {
        let mut ids: Vec<String> = body["items"]
            .as_array()
            .unwrap_or_else(|| panic!("a list: {body}"))
            .iter()
            .map(|item| item["id"].as_str().unwrap_or_default().to_owned())
            .collect();
        ids.sort();
        ids
    };

    // Single-album clear (dismiss): a blank filter answers 400 and hides nothing.
    for blank in ["", "%20%20"] {
        let uri = format!("/api/v3/downloads/clear?release_group_mbid={blank}");
        let (status, body) = send(&journal, post(&uri, USER)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "blank filter: {body}");
    }
    let (_, body) = send(
        &journal,
        get(
            "/api/v3/downloads/tasks?release_group_mbid=rg-dismiss",
            USER,
        ),
    )
    .await;
    assert_eq!(
        listed(&body),
        ["c-dismiss-0", "c-dismiss-1", "c-dismiss-2"],
        "blank filter must never clear rows"
    );

    // A retrying or held album stays when dismissed by release group.
    let (status, body) = send(
        &journal,
        post("/api/v3/downloads/clear?release_group_mbid=rg-chain", USER),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 0, "retrying album stays: {body}");
    let (status, body) = send(
        &journal,
        post("/api/v3/downloads/clear?release_group_mbid=rg-held", USER),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 0, "held album stays: {body}");

    // Dismissing one album hides its whole retry chain for the caller, leaves
    // other albums, other users' rows and the Wanted watch alone.
    let (status, body) = send(
        &journal,
        post(
            "/api/v3/downloads/clear?release_group_mbid=rg-dismiss",
            USER,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 3, "every retry row of the album: {body}");
    let (_, body) = send(
        &journal,
        get(
            "/api/v3/downloads/tasks?release_group_mbid=rg-dismiss",
            USER,
        ),
    )
    .await;
    assert!(
        listed(&body).is_empty(),
        "earlier retries do not peek through: {body}"
    );
    let (_, body) = send(
        &journal,
        get("/api/v3/downloads/tasks?release_group_mbid=rg-spent", USER),
    )
    .await;
    assert_eq!(listed(&body), ["c-spent"], "other albums stay");
    let (_, body) = send(
        &journal,
        get(
            "/api/v3/downloads/tasks?release_group_mbid=rg-dismiss",
            ADMIN,
        ),
    )
    .await;
    assert_eq!(listed(&body), ["c-dismiss-bob"], "another user's row stays");
    let watch_state: String = db.db().one(
        "SELECT state FROM wanted_watches WHERE release_group_mbid_lower = 'rg-dismiss'",
        [],
    );
    assert_eq!(watch_state, "watching", "wanted watch carries on");

    // An admin dismissing the album hides the other user's row on it too,
    // without touching that user's other albums.
    let (status, body) = send(
        &journal,
        post(
            "/api/v3/downloads/clear?release_group_mbid=rg-dismiss",
            ADMIN,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 1, "Bob's row on rg-dismiss: {body}");

    let (status, body) = send(&journal, post("/api/v3/downloads/clear", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 5, "{body}");
    let (_, body) = send(&journal, get("/api/v3/downloads/tasks", USER)).await;
    assert_eq!(listed(&body), ["c-held", "c-hunting", "c-live"]);
    let uri = "/api/v3/downloads/tasks?release_group_mbid=rg-spent";
    let (_, body) = send(&journal, get(uri, USER)).await;
    assert!(listed(&body).is_empty(), "the album filter hides it too");
    let (_, body) = send(&journal, get("/api/v3/downloads/activity-summary", USER)).await;
    assert_eq!(body["failed_count"], 2, "{body}");
    assert_eq!(task_count(&db), 13, "nothing deleted");
    let remembered = journal
        .run("test.rejected", |store| {
            Ok(store
                .album_rejected_copies("rg-spent", false)?
                .pairs()
                .count())
        })
        .await
        .unwrap();
    assert_eq!(remembered, 1, "the turned-down copy is still remembered");
    let released = journal
        .run("test.release_kept", |store| {
            store.release_kept(now_f64(), 0.0)
        })
        .await
        .unwrap();
    assert!(released.is_empty(), "the kept files stay: {released:?}");
    let (status, body) = send(&journal, post("/api/v3/downloads/retry-all-failed", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["retried"], 0,
        "hidden failures are not retried: {body}"
    );

    journal
        .run("test.reimport", move |store| {
            store.begin_reimport("c-spent", "a-kept", now_f64())
        })
        .await
        .unwrap();
    let (_, body) = send(&journal, get("/api/v3/downloads/tasks", USER)).await;
    assert!(
        listed(&body).contains(&"c-spent".to_owned()),
        "Retry import shows it again: {body}"
    );

    let (status, body) = send(&journal, post("/api/v3/downloads/clear", ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], 1, "Bob's failure: {body}");
}

// A hidden retry still masks the failure it retried: with only the newer
// retry hidden, the older failure stays off the retry pass's list, shows no
// retry due, and the pass starts nothing. A hidden failure of its own shows
// no retry due either, even with auto-retry on.
#[tokio::test]
async fn a_hidden_retry_still_masks_the_failure_it_retried() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            for (id, group, retries, at, status) in [
                ("r-first", "rg-1", 0, 1_000.0, TaskStatus::Failed),
                ("r-retry", "rg-1", 1, 2_000.0, TaskStatus::Cancelled),
                ("r-hidden", "rg-2", 0, 1_000.0, TaskStatus::Failed),
            ] {
                let row = NewTask {
                    release_group_mbid: group.to_owned(),
                    retry_count: retries,
                    ..task(id)
                };
                store.insert_task(&row, at)?;
                store.transition_task(
                    id,
                    status,
                    at,
                    Some(TaskOutcome::new(Reason::NoSource, "no peers")),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    db.write("test.hide", |tx| {
        tx.execute_batch(
            "UPDATE download_tasks SET cleared_at = 3000000 \
             WHERE id IN ('r-retry', 'r-hidden')",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let worker = idle_worker(&journal).await;
    let dispatch = dispatch_over(journal.clone());

    let retryable = journal
        .run("test.retryable", |store| store.list_retryable(6))
        .await
        .unwrap();
    let ids: Vec<&str> = retryable.iter().map(|task| task.id.as_str()).collect();
    assert!(ids.is_empty(), "nothing is retryable: {ids:?}");
    assert!(
        dispatch.retry_schedule("r-first").await.unwrap().is_none(),
        "the masked failure shows no retry due"
    );
    assert!(
        dispatch.retry_schedule("r-hidden").await.unwrap().is_none(),
        "a hidden failure shows no retry due"
    );
    worker.run_once(1).await;
    assert_eq!(task_count(&db), 3, "the retry pass starts nothing");
}

// A failure waiting on a held file stays due until a person decides, so the
// retry pass's read leaves it out: hundreds of them must not each take a
// turn on the writer every pass. Once the file is decided it is back.
#[tokio::test]
async fn a_held_failure_stays_off_the_retry_pass() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            for (id, recording) in [("r-held", "rec-1"), ("r-free", "rec-2")] {
                store.insert_track_task(&task(id), recording, 1_000.0)?;
                store.transition_task(id, TaskStatus::Failed, 1_000.0, None)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    db.write("test.hold", |tx| {
        tx.execute_batch(
            "INSERT INTO acquire_held_entries \
             (id, user_id, origin, group_key, state, created_at, expires_at) \
             VALUES (1, 'u-ada', 'download', 'held-song', 'held', 1, 2000000000000); \
             INSERT INTO acquire_held_files \
             (entry_id, root, path, original_name, source, source_task_id, reason, state, \
              created_at) \
             VALUES (1, 'held', 'a.flac', 'a.flac', 'soulseek', 'r-held', 'weak_match', \
              'held', 1)",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let retryable = async || -> Vec<String> {
        let tasks = journal.read_retryable(6).await.unwrap();
        tasks.into_iter().map(|task| task.id).collect()
    };
    assert_eq!(retryable().await, ["r-free"]);

    db.write("test.decide", |tx| {
        tx.execute_batch(
            "UPDATE acquire_held_files SET state = 'discarded'; \
             UPDATE acquire_held_entries SET state = 'resolved'",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(retryable().await, ["r-held", "r-free"]);
}

// While the download settings don't read, Clear refuses and hides nothing:
// which failures still retry can't be told.
#[tokio::test]
async fn clear_refuses_while_the_download_settings_do_not_read() {
    let journal = journal().await;
    journal
        .run("test.seed_done", |store| {
            store.insert_task(&task("t-done"), now_f64())?;
            store.transition_task("t-done", TaskStatus::Completed, now_f64(), None)
        })
        .await
        .unwrap();
    let dir = staging_for(&journal).with_file_name("broken-settings");
    let broken = crate::acquire_requests::unreadable_policy_store(&dir);
    let (worker, _) = worker_over(
        journal.db(),
        journal.clone(),
        &broken,
        staging_for(&journal).join("slskd"),
        Arc::new(FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;

    let (status, body) = send_to(worker, post("/api/v3/downloads/clear", USER)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let hidden: i64 = journal.db().db().one(
        "SELECT COUNT(*) FROM download_tasks WHERE cleared_at IS NOT NULL",
        [],
    );
    assert_eq!((task_count(journal.db()), hidden), (4, 0), "nothing hidden");
}

// A settled task's file counts say what landed, not what the last poll
// saw: the files imported, out of those plus what is still missing.
// A task that imported nothing keeps its poll's counts.
#[tokio::test]
async fn a_settled_task_counts_what_landed() {
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
    use droppedneedle_acquire::downloads::queue_rows::ProgressColumns;

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    journal
        .run("test.seed", |store| {
            let now = now_f64();
            for (id, album) in [("c-short", "rg-1"), ("c-whole", "rg-2"), ("c-none", "rg-3")] {
                let row = NewTask {
                    release_group_mbid: album.to_owned(),
                    ..task(id)
                };
                store.insert_task(&row, now)?;
                store.transition_task(id, TaskStatus::Downloading, now, None)?;
                // The last poll saw the first file still queued.
                let poll = ProgressColumns {
                    files_total: 1,
                    ..Default::default()
                };
                store.record_progress(id, &poll, now)?;
            }
            let landed = |id: &str, outcome, imported, missing: &str| {
                store.record_import_decision(&ImportDecisionRow {
                    task_id: id.to_owned(),
                    outcome,
                    files_imported: imported,
                    checks_json: "[]".to_owned(),
                    missing_positions: missing.to_owned(),
                    decided_at: now,
                    ..Default::default()
                })
            };
            landed(
                "c-short",
                ImportOutcome::Partial,
                12,
                "[[1,13],[1,14],[1,15]]",
            )?;
            landed("c-short", ImportOutcome::Partial, 2, "[[1,15]]")?;
            landed("c-whole", ImportOutcome::Imported, 10, "[]")?;
            landed("c-none", ImportOutcome::Held, 0, "[]")?;
            store.transition_task("c-short", TaskStatus::Partial, now, None)?;
            store.transition_task("c-whole", TaskStatus::Completed, now, None)?;
            store.transition_task("c-none", TaskStatus::Completed, now, None)
        })
        .await
        .unwrap();

    let (status, body) = send(&journal, get("/api/v3/downloads/tasks", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let counts = |id: &str| {
        let item = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap();
        (item["files_completed"].clone(), item["files_total"].clone())
    };
    assert_eq!(
        counts("c-short"),
        (json!(14), json!(15)),
        "both landings, one missing"
    );
    assert_eq!(counts("c-whole"), (json!(10), json!(10)));
    assert_eq!(
        counts("c-none"),
        (json!(0), json!(1)),
        "the poll's counts stay"
    );

    // Importing the held rest by hand makes the album whole.
    journal
        .run("test.seed", |store| {
            store.complete_after_manual_import("c-short", now_f64())
        })
        .await
        .unwrap();
    let (_, body) = send(&journal, get("/api/v3/downloads/tasks", USER)).await;
    let short = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "c-short")
        .unwrap();
    assert_eq!(
        (&short["files_completed"], &short["files_total"]),
        (&json!(15), &json!(15))
    );
}

// A long write on the lane does not hold up the journal's reads: startup
// recovery lists the live tasks on the read pool while a write is open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journal_reads_do_not_wait_for_a_held_write() {
    let journal = journal().await;
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let db = journal.db().db().clone();
    let held = tokio::spawn(async move {
        db.write(Lane::Background, "test.hold", move |_tx| {
            let _ = started_tx.send(());
            // Held until recovery is done, or for longer than recovery may
            // take: a read behind this write cannot finish in time.
            Ok::<_, DbError>(release_rx.recv_timeout(Duration::from_secs(30)).is_ok())
        })
        .await
    });
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)))
        .await
        .unwrap()
        .expect("the held write started");

    let recovery =
        tokio::time::timeout(Duration::from_secs(20), run_startup_recovery(&journal)).await;
    let _ = release_tx.send(());
    let released = held.await.unwrap().unwrap();
    let report = recovery
        .expect("the live-task read waited for the held write")
        .unwrap();
    assert!(released, "the write stayed open while recovery read");
    assert_eq!(report.redispatched, 1);
}

// A task no source can serve any more is never settled as a plain failure
// while its landing history cannot be read: the tracks it already imported
// would be lost from its outcome. It waits for the next pass instead.
#[tokio::test]
async fn unreadable_history_never_fails_a_partly_imported_task() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(&task("t-short"), 1_000.0)?;
            for index in 0..3 {
                store.insert_attempt(
                    &format!("t-short-a{index}"),
                    "t-short",
                    "soulseek",
                    index,
                    "",
                    r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":""}"#,
                    AttemptState::Preserved,
                    1_000.0,
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    db.write("test.history", |tx| {
        tx.execute_batch(
            "INSERT INTO download_import_decisions \
             (task_id, outcome, files_total, files_imported, decided_at) \
             VALUES ('t-short', 'partial', 2, 1, 1000.0); \
             ALTER TABLE download_import_decisions RENAME TO download_import_decisions_away;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    // A source that is on, so the pass reaches the task: with its three
    // attempts used it would settle, but the history does not read.
    let mock = MockSlskd::start().await.expect("mock starts");
    let worker = soulseek_worker(&journal, &mock).await;

    worker.run_once(1).await;
    let row = journal.read_task("t-short").await.unwrap().unwrap();
    assert_eq!(
        row.status,
        TaskStatus::Queued,
        "an unread history settles nothing"
    );
}

/// How the album's first copy was chosen.
#[derive(Clone, Copy)]
enum Chosen {
    /// Searched for by the worker.
    Searched,
    /// Taken by the automatic search review.
    Reviewed,
    /// Picked by a person from a search.
    Picked,
}

/// One queued Soulseek album polled past the 15-minute preferred-quality
/// wait (still under the queued timeout). Answers each attempt's index and
/// state, the task's last outcome and the blocklist size.
async fn queued_past_the_wait(
    copies: i64,
    chosen: Chosen,
    discards_fail: bool,
) -> (Vec<(i64, String)>, Option<Reason>, usize) {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::search_jobs::store::{
        JobPayload, JobStore, NewJob, PickedTask, ReviewOutcome,
    };
    use droppedneedle_kernel::test_support::ManualClock;

    let scratch = AcquireDb::scratch().unwrap();
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let db = AcquireDb::new(scratch.db().clone(), clock.clone());
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(&task("t-slow"), 1_800_000_000.0)
        })
        .await
        .unwrap();
    let job = || NewJob {
        id: "job-1".to_owned(),
        user_id: "u-ada".to_owned(),
        artist_name: "artist".to_owned(),
        album_title: "album".to_owned(),
        year: None,
        release_group_mbid: Some("rg-1".to_owned()),
        release_mbid: None,
    };
    // The search listed peer-0's folder, the copy a pick fetches.
    let listed = json!({
        "view": {
            "candidate_index": 0, "source": "soulseek", "title": "album",
            "tier": "recommended", "note": {"code": "complete", "text": "album"},
            "username": "peer-0", "files": [], "file_count": 1, "size_bytes": 30_000_000,
        },
        "pin": {
            "kind": "soulseek", "username": "peer-0", "folder": "@@music\\artist\\album",
            "files": [{"filename": PEER_FILE, "size": 30_000_000}],
        },
    });
    let payload = || JobPayload {
        release_mbid: None,
        release_preferred: false,
        edition_mode: None,
        tracks_total: None,
        policy_revision: None,
        candidates: vec![serde_json::from_value(listed.clone()).expect("candidate decodes")],
    };
    let jobs = JobStore::new(db);
    let peer = Some("peer-0".to_owned());
    match chosen {
        Chosen::Searched => {}
        Chosen::Reviewed => {
            let take = ReviewOutcome::Take(0, "soulseek".to_owned(), peer);
            assert!(
                jobs.record_review(job(), payload(), "t-slow", take, None)
                    .await
                    .unwrap()
            );
        }
        Chosen::Picked => {
            let park = ReviewOutcome::Park;
            assert!(
                jobs.record_review(job(), payload(), "t-slow", park, None)
                    .await
                    .unwrap()
            );
            let picked = PickedTask {
                task: task("t-unused"),
                details: TaskDetails::default(),
                preferred_release: None,
                source: "soulseek".to_owned(),
                username: peer,
                candidate_index: 0,
                quality_waived: false,
                picker: droppedneedle_acquire::downloads::queue_rows::Viewer {
                    user_id: "u1".to_owned(),
                    admin: false,
                },
                searched_at: 1_000.0,
            };
            let linked = jobs.pick("job-1", picked).await.unwrap().unwrap();
            assert_eq!(linked, "t-slow", "the parked download takes the pick");
        }
    }
    // Each of `copies` peers has the album; an enqueued copy waits in its
    // peer's queue.
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses((0..copies).map(soulseek_peer).collect());
    mock.queue_enqueued(true);
    mock.fail_removals(discards_fail);
    let worker = soulseek_worker(&journal, &mock).await;
    worker.run_once(1).await;
    // Inside the wait the first copy keeps its place.
    clock.advance(14 * 60 * 1000);
    worker.run_once(2).await;
    let waiting = journal
        .read("test.read", |store| store.list_attempts("t-slow"))
        .await
        .unwrap();
    let waiting: Vec<_> = waiting
        .into_iter()
        .map(|attempt| (attempt.candidate_index, attempt.state.as_str().to_owned()))
        .collect();
    assert_eq!(
        waiting,
        vec![(0, "acquiring".to_owned())],
        "a copy inside the wait keeps its place"
    );
    clock.advance(2 * 60 * 1000);
    worker.run_once(3).await;
    clock.advance(60 * 1000);
    worker.run_once(4).await;
    let attempts = journal
        .read("test.read", move |store| store.list_attempts("t-slow"))
        .await
        .unwrap();
    let quarantined: usize = usize::try_from(
        journal
            .db()
            .db()
            .one::<i64>("SELECT COUNT(*) FROM download_quarantine", []),
    )
    .unwrap();
    let task = journal.read_task("t-slow").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Downloading);
    let attempts = attempts
        .into_iter()
        .map(|attempt| (attempt.candidate_index, attempt.state.as_str().to_owned()))
        .collect();
    drop(scratch);
    (attempts, task.outcome_code, quarantined)
}

// A Soulseek copy queued at its peer past the preferred-quality wait gives
// way only once the next copy is queued: with a second peer it moves, the
// slow copy is cleaned up (or kept for cleanup while slskd refuses to drop
// it) and nothing is blocklisted; with one peer it keeps its place. A first
// copy the automatic review took gives way; one a person picked does not.
#[tokio::test]
async fn a_queued_copy_gives_way_only_to_a_copy_that_is_queued() {
    let waiting = |index: i64| (index, "acquiring".to_owned());
    let moved = vec![(0, "complete".to_owned()), waiting(1)];

    let (attempts, outcome, quarantined) = queued_past_the_wait(2, Chosen::Searched, false).await;
    assert_eq!(
        attempts, moved,
        "the next copy is queued, the slow one discarded"
    );
    assert_eq!(outcome, Some(Reason::QueueGaveWay));
    assert_eq!(quarantined, 0, "a slow peer is not blocklisted");

    let (attempts, outcome, quarantined) = queued_past_the_wait(2, Chosen::Searched, true).await;
    assert_eq!(
        attempts,
        vec![(0, "cleanup_pending".to_owned()), waiting(1)],
        "a slow copy slskd will not drop stays for cleanup"
    );
    assert_eq!(outcome, Some(Reason::QueueGaveWay));
    assert_eq!(quarantined, 0, "a slow peer is not blocklisted");

    let (attempts, outcome, _) = queued_past_the_wait(1, Chosen::Searched, false).await;
    assert_eq!(attempts, vec![waiting(0)], "the only peer keeps its place");
    assert_eq!(outcome, None);

    let (attempts, outcome, _) = queued_past_the_wait(2, Chosen::Reviewed, false).await;
    assert_eq!(attempts, moved, "an automatic pick gives way");
    assert_eq!(outcome, Some(Reason::QueueGaveWay));

    let (attempts, outcome, _) = queued_past_the_wait(2, Chosen::Picked, false).await;
    assert_eq!(attempts, vec![waiting(0)], "a person's pick stays");
    assert_eq!(outcome, None);
}

// A restart measures a copy from its own enqueue, not from the task's
// creation. A copy queued ten minutes ago and moving bytes stays downloading
// on a fresh worker's first poll, though its task is seven hours old; the
// deadline would blocklist it.
#[tokio::test]
async fn a_restart_measures_a_copy_from_its_own_enqueue() {
    use droppedneedle_kernel::test_support::ManualClock;

    let now = 1_800_000_000.0;
    let scratch = AcquireDb::scratch().unwrap();
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let db = AcquireDb::new(scratch.db().clone(), clock.clone());
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    journal
        .run("test.seed", move |store| {
            store.insert_task(&task("t-old"), now - 7.0 * 3600.0)?;
            store.insert_attempt(
                "t-old-a0",
                "t-old",
                "soulseek",
                0,
                "",
                &json!({"source": "soulseek", "username": "peer-0", "filenames": [PEER_FILE],
                    "job_name": "t-old-0"})
                .to_string(),
                AttemptState::Acquiring,
                now - 600.0,
            )?;
            store.transition_task("t-old", TaskStatus::Downloading, now, None)
        })
        .await
        .unwrap();
    // The copy is moving bytes at its peer.
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![soulseek_peer(0)]);
    mock.inject_transfer_progress(
        "peer-0",
        PEER_FILE,
        30_000_000,
        12_000_000,
        "InProgress",
        None,
        None,
    );
    // A new worker has an empty poll cache, as after a restart.
    let worker = soulseek_worker(&journal, &mock).await;
    worker.run_once(1).await;
    let task = journal.read_task("t-old").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Downloading);
    let quarantined: usize = usize::try_from(
        journal
            .db()
            .db()
            .one::<i64>("SELECT COUNT(*) FROM download_quarantine", []),
    )
    .unwrap();
    assert_eq!(quarantined, 0, "a copy that is moving is not blocklisted");
}

/// An album ask without a release fetches the album's chosen edition. A
/// busy read of that edition queues nothing and answers busy, so the ask
/// waits for a later pass, which fetches the chosen edition: the album is
/// never queued without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_edition_read_defers_the_dispatch_until_the_edition_reads() {
    use droppedneedle_acquire::dispatch::DispatchError;
    use droppedneedle_kernel::db::{DbConfig, LaneLimits, open_runtime};

    let dir = crate::common::ScratchDir::new("dispatch-busy-edition");
    let path = dir.join("journal.db");
    crate::common::migrated_db(&path);
    let mut config = DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_read_wait(Duration::from_millis(200))
    .with_lane_limits(LaneLimits {
        watch_tick: Duration::from_millis(10),
        ..LaneLimits::default()
    });
    config.readers = 1;
    let runtime = open_runtime(&config).await.expect("runtime opens");
    let db = AcquireDb::new(
        runtime.db().clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    db.write("test.seed_edition", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'A', 'a', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, bit_rate, ingest_source,
               imported_at, membership_source, availability)
               VALUES ('tr1', 'al1', 'r1', 'a.mp3', 'a.mp3', 'h', 1, 0, 's', 'T', 't', 'T', 't',
                 'mp3', 320, 'scan', 0, 'automatic', 'indexed');
             INSERT INTO local_album_external_identities (local_album_id, provider,
               release_group_mbid, release_mbid, decision_source, selected_at, row_revision)
               VALUES ('al1', 'musicbrainz', 'rg-1', 'rel-chosen', 'manual', 5, 1);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
        .expect("settings open");
    let dispatch = DownloadDispatch::new(journal.clone(), Arc::new(UuidGenerator), settings.live());
    let request = DispatchRequest {
        user_id: "u-ada".to_owned(),
        target: DispatchTarget::Album {
            release_group_mbid: "rg-1".to_owned(),
        },
        artist_name: "artist".to_owned(),
        title: "album".to_owned(),
        origin: DispatchOrigin::User,
        release_mbid: None,
        wanted: Vec::new(),
        planned_album: None,
        idempotency_key: None,
        health_replace: None,
    };

    // The one reader is taken, so the edition read hears busy.
    let (entered, inside) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel::<()>();
    let reader = {
        let db = runtime.db().clone();
        std::thread::spawn(move || {
            db.read_blocking("test.hold", move |_| {
                let _ = entered.send(());
                let _ = release.recv();
                Ok::<_, DbError>(())
            })
        })
    };
    inside
        .recv_timeout(Duration::from_secs(10))
        .expect("the reader is held");
    let busy = dispatch.dispatch(&request).await;
    drop(let_go);
    reader
        .join()
        .expect("reader joins")
        .expect("held read ends");
    assert!(
        matches!(busy, Err(DispatchError::Busy { .. })),
        "a busy edition read is put back, got {busy:?}"
    );
    assert_eq!(task_count(&db), 0, "nothing is queued");

    let DispatchOutcome::Dispatched { task_id } = dispatch.dispatch(&request).await.unwrap() else {
        panic!("the next pass dispatches");
    };
    let details = journal
        .read("test.details", move |store| store.task_details(&task_id))
        .await
        .unwrap();
    assert_eq!(details.release_mbid.as_deref(), Some("rel-chosen"));
    runtime.shutdown().await;
}

/// MusicBrainz answers `asked` with the release it was merged into, and
/// counts how often it is asked.
struct Redirecting {
    asked: &'static str,
    found: droppedneedle_acquire::target::lookup::AlbumRelease,
    calls: std::sync::atomic::AtomicUsize,
}

impl droppedneedle_acquire::target::lookup::AlbumLookup for Redirecting {
    fn recording_releases<'a>(
        &'a self,
        _recording_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<
            Option<Vec<droppedneedle_acquire::target::lookup::ReleaseCandidate>>,
            droppedneedle_acquire::target::lookup::LookupError,
        >,
    > {
        Box::pin(async { Ok(None) })
    }

    fn release<'a>(
        &'a self,
        release_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<
            Option<droppedneedle_acquire::target::lookup::AlbumRelease>,
            droppedneedle_acquire::target::lookup::LookupError,
        >,
    > {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let found = (release_mbid == self.asked).then(|| self.found.clone());
        Box::pin(async move { Ok(found) })
    }

    fn first_release_date<'a>(
        &'a self,
        _release_group_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<String>, droppedneedle_acquire::target::lookup::LookupError>,
    > {
        Box::pin(async { Ok(None) })
    }
}

/// "Get missing tracks" asks for some positions of one edition. When
/// MusicBrainz redirects that edition to the release it was merged into,
/// the plan keeps the tracklist under the found release, and every later
/// target (another source, a retry of the search) reuses it with the same
/// positions, without asking MusicBrainz again.
#[tokio::test]
async fn a_redirected_edition_keeps_its_plan_for_later_targets() {
    use droppedneedle_acquire::downloads::TrackPosition;
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_acquire::target::lookup::{AlbumRelease, AlbumTrack};

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let dispatch = dispatch_over(journal.clone());
    let DispatchOutcome::Dispatched { task_id } = dispatch
        .dispatch(&DispatchRequest {
            user_id: "u-ada".to_owned(),
            target: DispatchTarget::Album {
                release_group_mbid: "rg-1".to_owned(),
            },
            artist_name: "artist".to_owned(),
            title: "album".to_owned(),
            origin: DispatchOrigin::User,
            release_mbid: Some("rel-asked".to_owned()),
            wanted: vec![(1, 2)],
            planned_album: None,
            idempotency_key: None,
            health_replace: None,
        })
        .await
        .unwrap()
    else {
        panic!("the album dispatches");
    };
    let lookup = Arc::new(Redirecting {
        asked: "rel-asked",
        found: AlbumRelease {
            id: "rel-found".to_owned(),
            title: "album".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            artist: "artist".to_owned(),
            various_artists: false,
            year: Some(1994),
            barcode: None,
            tracks: (1..=3)
                .map(|position| AlbumTrack {
                    disc: 1,
                    position,
                    title: format!("track {position}"),
                    duration_seconds: Some(200.0),
                    recording_mbid: format!("rec-{position}"),
                    release_track_mbid: format!("rt-{position}"),
                    isrcs: Vec::new(),
                })
                .collect(),
        },
        calls: 0.into(),
    });
    let targets = Targets::new(
        journal.clone(),
        lookup.clone(),
        crate::common::bundles::closed_catalog(journal.db().db()).await,
    );
    let task = journal.read_task(&task_id).await.unwrap().unwrap();
    let wanted = [TrackPosition { disc: 1, track: 2 }];

    let first = targets.target(&task).await.expect("first target");
    assert_eq!(
        (first.tracklist.len(), first.wanted.as_slice()),
        (3, &wanted[..])
    );
    let later = targets.target(&task).await.expect("later target");
    assert_eq!(later, first, "a later target is the planned one");
    assert_eq!(
        lookup.calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "MusicBrainz is asked once"
    );
}

const PAGE_GROUP: &str = "7a1f0c3e-2b4d-4e6f-8a9b-0c1d2e3f4a5b";
const PAGE_RELEASE: &str = "8b2a1d4f-3c5e-4f70-9bac-1d2e3f4a5b6c";

/// A catalog over `db` whose MusicBrainz answers one release group with one
/// release, read through `settings`.
fn page_catalog(
    db: &droppedneedle_kernel::db::Db,
    users: droppedneedle_auth::users::UsersDeps,
    edition_prefs: bool,
) -> droppedneedle_catalog::metadata::Catalog {
    use droppedneedle_catalog::metadata::{Catalog, library::LocalCatalog, upstream::Upstream};
    let settings =
        crate::common::bundles::TestCatalogSettings::mirror("http://127.0.0.1:9/mb/ws/2")
            .with_advanced(droppedneedle_catalog::metadata::upstream::audiodb_off())
            .with_edition_preferences(edition_prefs);
    let wire = Arc::new(droppedneedle_providers::test_support::ScriptedWire::new());
    wire.answer(
        &format!("http://127.0.0.1:9/mb/ws/2/release-group/{PAGE_GROUP}"),
        200,
        &[("content-type", "application/json")],
        json!({
            "id": PAGE_GROUP,
            "title": "album",
            "primary-type": "Album",
            "secondary-types": [],
            "first-release-date": "1994-08-22",
            "artist-credit": [{"name": "artist", "joinphrase": "", "artist": {
                "id": "9c3b2e1f-4d5a-4b6c-8d7e-2f3a4b5c6d7e",
                "name": "artist", "sort-name": "artist"}}],
            "releases": [{
                "id": PAGE_RELEASE,
                "title": "album",
                "status": "Official",
                "date": "1994-08-22",
                "country": "GB",
                "media": [{"position": 1, "format": "CD", "track-count": 3}]
            }],
            "relations": []
        })
        .to_string(),
    );
    let listening = droppedneedle_media::playback::listening::ListeningStore::new(
        db.clone(),
        users.crypto.clone(),
        users.clock.clone(),
    );
    Catalog::new(
        Upstream::new(
            Arc::new(droppedneedle_providers::Providers::unpaced(wire)),
            Arc::new(settings),
            listening,
        ),
        LocalCatalog::new(db.clone()),
        crate::common::bundles::quiet_page_sources(
            db,
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
    )
}

/// The page edition's tracklist; asking for it first writes `meanwhile`
/// (a task id) a release of its own, as a person's pick landing between
/// the read and the write would.
struct PageTracks {
    meanwhile: Option<(Arc<Journal>, String)>,
}

impl droppedneedle_acquire::target::lookup::AlbumLookup for PageTracks {
    fn recording_releases<'a>(
        &'a self,
        _recording_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<
            Option<Vec<droppedneedle_acquire::target::lookup::ReleaseCandidate>>,
            droppedneedle_acquire::target::lookup::LookupError,
        >,
    > {
        Box::pin(async { Ok(None) })
    }

    fn release<'a>(
        &'a self,
        release_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<
            Option<droppedneedle_acquire::target::lookup::AlbumRelease>,
            droppedneedle_acquire::target::lookup::LookupError,
        >,
    > {
        use droppedneedle_acquire::target::lookup::{AlbumRelease, AlbumTrack};
        Box::pin(async move {
            if let Some((journal, task_id)) = &self.meanwhile {
                let task_id = task_id.clone();
                journal
                    .run("test.pick", move |store| {
                        store.set_task_details(
                            &task_id,
                            &droppedneedle_acquire::downloads::store::TaskDetails {
                                release_mbid: Some("rel-picked".to_owned()),
                                ..Default::default()
                            },
                            2.0,
                        )
                    })
                    .await
                    .unwrap();
            }
            Ok((release_mbid == PAGE_RELEASE).then(|| AlbumRelease {
                id: PAGE_RELEASE.to_owned(),
                title: "album".to_owned(),
                release_group_mbid: PAGE_GROUP.to_owned(),
                artist: "artist".to_owned(),
                various_artists: false,
                year: Some(1994),
                barcode: None,
                tracks: (1..=3)
                    .map(|position| AlbumTrack {
                        disc: 1,
                        position,
                        title: format!("track {position}"),
                        duration_seconds: Some(200.0),
                        recording_mbid: format!("rec-{position}"),
                        release_track_mbid: format!("rt-{position}"),
                        isrcs: Vec::new(),
                    })
                    .collect(),
            }))
        })
    }

    fn first_release_date<'a>(
        &'a self,
        _release_group_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<String>, droppedneedle_acquire::target::lookup::LookupError>,
    > {
        Box::pin(async { Ok(None) })
    }
}

/// An album download that asks for no edition prefers the one its album
/// page shows, kept in its plan with the tracklist. It prefers none while
/// the library holds the album or the edition preferences do not read, and
/// a release the task was given meanwhile stands.
#[tokio::test]
async fn an_album_asked_without_an_edition_prefers_the_page_edition() {
    use droppedneedle_acquire::target::Targets;

    let auth = crate::common::auth::AuthRig::new("page-edition").await;
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let seed = |id: &'static str| {
        let journal = journal.clone();
        async move {
            journal
                .run("test.seed", move |store| {
                    store.insert_task(
                        &NewTask {
                            release_group_mbid: PAGE_GROUP.to_owned(),
                            ..task(id)
                        },
                        1.0,
                    )
                })
                .await
                .unwrap();
            journal.read_task(id).await.unwrap().unwrap()
        }
    };
    let plan = |id: &'static str| {
        let journal = journal.clone();
        async move {
            journal
                .read("test.plan", move |store| store.task_plan(id))
                .await
                .unwrap()
        }
    };
    let targets = |prefs: bool, meanwhile: Option<&'static str>| {
        Targets::new(
            journal.clone(),
            Arc::new(PageTracks {
                meanwhile: meanwhile.map(|id| (journal.clone(), id.to_owned())),
            }),
            page_catalog(db.db(), auth.deps.clone(), prefs),
        )
    };

    let row = seed("t-page").await;
    let target = targets(true, None).target(&row).await.expect("target");
    assert_eq!(target.tracklist.len(), 3);
    let kept = plan("t-page").await;
    assert_eq!(
        (kept.release_mbid.as_deref(), kept.release_preferred),
        (Some(PAGE_RELEASE), true)
    );
    assert_eq!(kept.expected_tracks.len(), 3);

    let row = seed("t-unread").await;
    let target = targets(false, None).target(&row).await.expect("target");
    assert!(target.tracklist.is_empty());
    assert_eq!(plan("t-unread").await, Default::default());

    let row = seed("t-meanwhile").await;
    targets(true, Some("t-meanwhile"))
        .target(&row)
        .await
        .expect("target");
    let kept = plan("t-meanwhile").await;
    assert_eq!((kept.release_mbid, kept.release_preferred), (None, false));

    db.write("test.seed_held", |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'A', 'a', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'automatic', 0, 0);
             INSERT INTO local_album_external_identities (local_album_id, provider,
               release_group_mbid, release_mbid, decision_source, selected_at, row_revision)
               VALUES ('al1', 'musicbrainz', '{PAGE_GROUP}', NULL, 'automatic', 5, 1);
             UPDATE local_albums SET has_indexed_track = 1 WHERE id = 'al1';"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
    let row = seed("t-held").await;
    let target = targets(true, None).target(&row).await.expect("target");
    assert!(target.tracklist.is_empty());
    assert_eq!(plan("t-held").await, Default::default());
}

/// Acquire operational retention prunes orphaned `complete` attempts, >180d
/// feed rows, and >180d settled drop-import jobs without touching active or
/// held work.
#[tokio::test]
async fn retention_cleans_orphaned_attempts_feed_and_drop_jobs() {
    use droppedneedle_acquire::flows::retention::{RETENTION_DAYS, prune_operational_history};

    const DAY_MS: i64 = 86_400_000;
    let now_secs: i64 = 1_800_000_000;
    let now_ms: i64 = now_secs * 1_000;
    let old_ms: i64 = now_ms - (RETENTION_DAYS + 5) * DAY_MS;
    let recent_ms: i64 = now_ms - (RETENTION_DAYS - 5) * DAY_MS;

    let journal = journal().await;
    let db = journal.db();
    let seed_attempt = move |id: &str, task_id: &str, state: &str| {
        format!(
            "INSERT INTO download_attempts
             (id, task_id, source, candidate_index, handle_json, state, created_at, updated_at)
             VALUES ('{id}', '{task_id}', 'soulseek', 0, '{{}}', '{state}', {old_ms}, {old_ms});"
        )
    };
    db.write("seed.attempts_and_retention", move |tx| {
        tx.execute_batch(&format!(
            "INSERT OR IGNORE INTO auth_users (id, display_name, created_at)
               VALUES ('u-1', 'User', 1);
             {}{}{}
             INSERT INTO acquire_new_release_feed
               (release_group_mbid_lower, release_group_mbid, artist_mbid_lower, artist_name,
                title, discovered_at)
             VALUES
               ('rg-old', 'rg-old', 'ar-1', 'Band', 'Old', {old_ms}),
               ('rg-new', 'rg-new', 'ar-1', 'Band', 'New', {recent_ms});
             INSERT INTO drop_import_jobs
               (id, user_id, status, created_at, upload_name, staging_dir)
             VALUES
               ('dj-old-done', 'u-1', 'completed', {old_ms}, 'a.zip', '/tmp/a'),
               ('dj-old-held', 'u-1', 'completed', {old_ms}, 'b.zip', '/tmp/b'),
               ('dj-old-live', 'u-1', 'processing', {old_ms}, 'c.zip', '/tmp/c'),
               ('dj-recent', 'u-1', 'completed', {recent_ms}, 'd.zip', '/tmp/d');
             INSERT INTO drop_import_items
               (id, job_id, folder_name, status, updated_at)
             VALUES
               (101, 'dj-old-done', 'a', 'imported', {old_ms}),
               (102, 'dj-old-held', 'b', 'needs_review', {old_ms}),
               (103, 'dj-old-live', 'c', 'processing', {old_ms}),
               (104, 'dj-recent', 'd', 'imported', {recent_ms});
             INSERT INTO acquire_held_entries
               (id, user_id, origin, group_key, drop_item_id, state, created_at, expires_at)
             VALUES
               (201, 'u-1', 'upload', 'g-held', 102, 'held', {old_ms}, {now_ms});",
            // On live task `t-live`: a complete attempt retention keeps.
            seed_attempt("att-live-keep", "t-live", "complete"),
            // With no task: complete is swept, needs_attention stays.
            seed_attempt("att-orphan-done", "t-gone", "complete"),
            seed_attempt("att-orphan-attn", "t-gone", "needs_attention"),
        ))?;
        Ok(())
    })
    .await
    .unwrap();

    let report = prune_operational_history(db, now_secs).await.unwrap();
    assert_eq!(report.orphaned_download_attempts, 1);
    assert_eq!(report.new_release_feed, 1);
    assert_eq!(report.drop_import_jobs, 1);

    let (attempts, feed, jobs, items): (Vec<String>, Vec<String>, Vec<String>, i64) = db
        .db()
        .read("verify.acquire.retention", |c| {
            let list = |sql: &str| -> rusqlite::Result<Vec<String>> {
                let mut stmt = c.prepare(sql)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            };
            Ok::<_, droppedneedle_kernel::db::DbError>((
                list("SELECT id FROM download_attempts ORDER BY id")?,
                list("SELECT release_group_mbid_lower FROM acquire_new_release_feed ORDER BY 1")?,
                list("SELECT id FROM drop_import_jobs ORDER BY id")?,
                c.query_row("SELECT COUNT(*) FROM drop_import_items", [], |r| r.get(0))?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(
        attempts,
        vec!["att-live-keep", "att-orphan-attn", "t-linked-a0"]
    );
    assert_eq!(feed, vec!["rg-new"]);
    assert_eq!(jobs, vec!["dj-old-held", "dj-old-live", "dj-recent"]);
    assert_eq!(items, 3);
}

#[tokio::test]
async fn download_task_reason_action_reflects_retry_exhaustion_and_reimport() {
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let now = now_f64();
    let handle =
        r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":"j1"}"#;

    journal
        .run("test.seed_reason_actions", move |store| {
            let specs = [
                ("t-ex-pres", "rg-1", 6, Reason::LibraryChanged, true),
                ("t-ex-bare", "rg-2", 6, Reason::LibraryChanged, false),
                ("t-st-pres", "rg-3", 6, Reason::Stalled, true),
                ("t-st-bare", "rg-4", 6, Reason::Stalled, false),
                ("t-will-retry", "rg-5", 0, Reason::LibraryChanged, true),
            ];
            for (id, rg, retry_count, reason, preserved) in specs {
                store.insert_task(
                    &NewTask {
                        release_group_mbid: rg.to_owned(),
                        retry_count,
                        ..task(id)
                    },
                    now,
                )?;
                if preserved {
                    store.insert_attempt(
                        &format!("{id}-a0"),
                        id,
                        "soulseek",
                        0,
                        "j1",
                        handle,
                        AttemptState::Preserved,
                        now,
                    )?;
                }
                store.transition_task(
                    id,
                    TaskStatus::Failed,
                    now,
                    Some(TaskOutcome::new(reason, "failed")),
                )?;
            }
            store.record_import_decision(&ImportDecisionRow {
                task_id: "t-ex-pres".to_owned(),
                attempt_id: Some("t-ex-pres-a0".to_owned()),
                outcome: ImportOutcome::Deferred,
                reason_code: Some(Reason::LibraryChanged),
                detail: Some("changed".to_owned()),
                files_total: 1,
                decided_at: now,
                ..ImportDecisionRow::default()
            })?;
            Ok(())
        })
        .await
        .unwrap();

    let (status, body) = send(&journal, get("/api/v3/downloads/tasks", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items array");
    let item_of = |id: &str| {
        items
            .iter()
            .find(|item| item["id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in {body}"))
    };

    // Exhausted + preserved LibraryChanged -> reimport wording, never auto-retry wording.
    let ex_pres = item_of("t-ex-pres");
    assert!(ex_pres["next_retry_at"].is_null(), "{ex_pres}");
    assert_eq!(
        ex_pres["reason"]["action"],
        "Retry import, or start a new download."
    );
    assert_eq!(
        ex_pres["decision"]["reason_action"],
        "Retry import, or start a new download."
    );
    assert!(
        !ex_pres["reason"]["action"]
            .as_str()
            .unwrap()
            .contains("DroppedNeedle tries again by itself")
    );

    // Exhausted + NOT preserved LibraryChanged -> retry download wording.
    let ex_bare = item_of("t-ex-bare");
    assert!(ex_bare["next_retry_at"].is_null(), "{ex_bare}");
    assert_eq!(ex_bare["reason"]["action"], "Retry this download now.");

    // Exhausted Stalled: preserved vs bare.
    let st_pres = item_of("t-st-pres");
    assert!(st_pres["next_retry_at"].is_null(), "{st_pres}");
    assert_eq!(
        st_pres["reason"]["action"],
        "Retry import, or retry this download to try another source."
    );
    let st_bare = item_of("t-st-bare");
    assert!(st_bare["next_retry_at"].is_null(), "{st_bare}");
    assert_eq!(
        st_bare["reason"]["action"],
        "Retry this download, or pick a source by hand."
    );

    // Not exhausted (next_retry_at is Some) -> keeps auto-retry wording.
    let will_retry = item_of("t-will-retry");
    assert!(!will_retry["next_retry_at"].is_null(), "{will_retry}");
    assert_eq!(
        will_retry["reason"]["action"],
        "Nothing to do: DroppedNeedle tries again by itself."
    );
}

#[tokio::test]
async fn best_fit_intake_never_stamps_pin_while_edition_refill_and_settled_upgrade_stay_pinned() {
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_acquire::requests::models::{
        AlbumIntake, BatchIntake, BatchItem, RequestKind,
    };
    use droppedneedle_acquire::requests::service::RequestsService;

    const RG_BEST_FIT: &str = "11111111-1111-4111-8111-111111111111";
    const RG_MANUAL: &str = "22222222-2222-4222-8222-222222222222";
    const RG_GROUP_ONLY: &str = "33333333-3333-4333-8333-333333333333";
    const RG_BATCH: &str = "44444444-4444-4444-8444-444444444444";
    const REL_BEST_FIT: &str = "aaaa0000-0000-4000-8000-000000000001";
    const REL_MANUAL: &str = "aaaa0000-0000-4000-8000-000000000002";
    const REL_BATCH_BF: &str = "aaaa0000-0000-4000-8000-000000000004";

    let (state, db, dispatch) = crate::acquire_requests::requests_state().await;
    db.add_user("u-tris", "Tris", "trusted").await.unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let trusted = test_principal("u-tris", Role::Trusted, "s-tris", SessionKind::Standard);
    let plain = test_principal("u-ada", Role::User, "s-ada", SessionKind::Standard);
    let service = RequestsService::new(&state);

    // Seed three library albums:
    // - al-bf: BestFit (automatic) settled release on RG_BEST_FIT
    // - al-man: Manual settled release on RG_MANUAL
    // - al-grp: group-only (release_mbid IS NULL) on RG_GROUP_ONLY
    // - al-batch: BestFit on RG_BATCH
    db.write("test.seed_library_editions", move |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, album_artist_name, created_at, updated_at)
               VALUES ('al-bf', 'r1', 'g-bf', 'BestFit Album', 'bestfit album', 'ar1', 'automatic', 'Artist', 0, 0),
                      ('al-man', 'r1', 'g-man', 'Manual Album', 'manual album', 'ar1', 'automatic', 'Artist', 0, 0),
                      ('al-grp', 'r1', 'g-grp', 'GroupOnly Album', 'grouponly album', 'ar1', 'automatic', 'Artist', 0, 0),
                      ('al-batch', 'r1', 'g-batch', 'Batch Album', 'batch album', 'ar1', 'automatic', 'Artist', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, bit_rate, ingest_source, imported_at,
               membership_source)
               VALUES ('t-bf', 'al-bf', 'r1', '/music/bf.mp3', 'bf.mp3', 'h-bf', 1, 0, 's', 'T', 't', 'BestFit Album', 'bestfit album', 'mp3', 192, 'scan', 0, 'automatic'),
                      ('t-man', 'al-man', 'r1', '/music/man.mp3', 'man.mp3', 'h-man', 1, 0, 's', 'T', 't', 'Manual Album', 'manual album', 'mp3', 192, 'scan', 0, 'automatic'),
                      ('t-grp', 'al-grp', 'r1', '/music/grp.mp3', 'grp.mp3', 'h-grp', 1, 0, 's', 'T', 't', 'GroupOnly Album', 'grouponly album', 'mp3', 192, 'scan', 0, 'automatic'),
                      ('t-batch', 'al-batch', 'r1', '/music/batch.mp3', 'batch.mp3', 'h-batch', 1, 0, 's', 'T', 't', 'Batch Album', 'batch album', 'mp3', 192, 'scan', 0, 'automatic');
             INSERT INTO local_album_external_identities (local_album_id, provider,
               release_group_mbid, release_mbid, decision_source, selected_at, row_revision)
               VALUES ('al-bf', 'musicbrainz', '{RG_BEST_FIT}', '{REL_BEST_FIT}', 'automatic', 0, 1),
                      ('al-man', 'musicbrainz', '{RG_MANUAL}', '{REL_MANUAL}', 'manual', 0, 1),
                      ('al-grp', 'musicbrainz', '{RG_GROUP_ONLY}', NULL, 'automatic', 0, 1),
                      ('al-batch', 'musicbrainz', '{RG_BATCH}', '{REL_BATCH_BF}', 'automatic', 0, 1);"
        ))?;
        Ok(())
    })
    .await
    .unwrap();

    // 1) Album intake over BestFit leaves request_history.release_mbid == None, and
    //    dispatches AnyOfGroup (with REL_BEST_FIT as preferred reference in plan).
    let res_bf = service
        .request_album(
            &trusted,
            &AlbumIntake {
                musicbrainz_id: RG_BEST_FIT.to_owned(),
                artist: Some("Artist".to_owned()),
                album: Some("BestFit Album".to_owned()),
                year: None,
                artist_mbid: None,
                release_mbid: None,
                monitor_artist: false,
                auto_download_artist: false,
                made_from: None,
                release_date: None,
                search_now: false,
            },
        )
        .await
        .expect("best_fit intake");
    let row_bf = state
        .store
        .get(RequestKind::Album, RG_BEST_FIT)
        .await
        .unwrap()
        .expect("row_bf");
    assert_eq!(
        row_bf.release_mbid, None,
        "BestFit album intake must NOT stamp request_history.release_mbid"
    );
    let task_bf_id = res_bf.task_id.expect("task_bf");
    let (details_bf, plan_bf) = dispatch
        .journal()
        .read("test.bf_plan", {
            let id = task_bf_id.clone();
            move |store| Ok((store.task_details(&id)?, store.task_plan(&id)?))
        })
        .await
        .unwrap();
    assert_eq!(details_bf.release_mbid, None);
    assert_eq!(plan_bf.edition_mode, Some(EditionMode::AnyOfGroup));
    assert!(plan_bf.release_preferred);
    assert_eq!(plan_bf.release_mbid.as_deref(), Some(REL_BEST_FIT));

    // 2) Album intake over Manual stamps request_history.release_mbid and dispatches Pinned.
    let res_man = service
        .request_album(
            &trusted,
            &AlbumIntake {
                musicbrainz_id: RG_MANUAL.to_owned(),
                artist: Some("Artist".to_owned()),
                album: Some("Manual Album".to_owned()),
                year: None,
                artist_mbid: None,
                release_mbid: None,
                monitor_artist: false,
                auto_download_artist: false,
                made_from: None,
                release_date: None,
                search_now: false,
            },
        )
        .await
        .expect("manual intake");
    let row_man = state
        .store
        .get(RequestKind::Album, RG_MANUAL)
        .await
        .unwrap()
        .expect("row_man");
    assert_eq!(row_man.release_mbid.as_deref(), Some(REL_MANUAL));
    let task_man_id = res_man.task_id.expect("task_man");
    let (details_man, plan_man) = dispatch
        .journal()
        .read("test.man_plan", {
            let id = task_man_id.clone();
            move |store| Ok((store.task_details(&id)?, store.task_plan(&id)?))
        })
        .await
        .unwrap();
    assert_eq!(details_man.release_mbid.as_deref(), Some(REL_MANUAL));
    assert_eq!(plan_man.edition_mode, Some(EditionMode::Pinned));

    // 3) Batch intake over BestFit (plain user awaiting approval) leaves release_mbid == None,
    //    AND curator edition_switch on BestFit row IS allowed (not blocked by BestFit).
    service
        .request_batch(
            &plain,
            &BatchIntake {
                items: vec![BatchItem {
                    musicbrainz_id: RG_BATCH.to_owned(),
                    artist_name: Some("Artist".to_owned()),
                    album_title: Some("Batch Album".to_owned()),
                    artist_mbid: None,
                    year: None,
                }],
                monitor_artist: false,
                auto_download_artist: false,
            },
        )
        .await
        .expect("batch intake");
    let row_batch = state
        .store
        .get(RequestKind::Album, RG_BATCH)
        .await
        .unwrap()
        .expect("row_batch");
    assert_eq!(
        row_batch.release_mbid, None,
        "batch intake over BestFit must NOT stamp request_history.release_mbid"
    );
    let explicit_pick = "bbbb0000-0000-4000-8000-000000000099";
    service
        .request_album(
            &trusted,
            &AlbumIntake {
                musicbrainz_id: RG_BATCH.to_owned(),
                artist: Some("Artist".to_owned()),
                album: Some("Batch Album".to_owned()),
                year: None,
                artist_mbid: None,
                release_mbid: Some(explicit_pick.to_owned()),
                monitor_artist: false,
                auto_download_artist: false,
                made_from: None,
                release_date: None,
                search_now: false,
            },
        )
        .await
        .expect("curator switch over BestFit");
    let row_batch_after = state
        .store
        .get(RequestKind::Album, RG_BATCH)
        .await
        .unwrap()
        .expect("row_batch_after");
    assert_eq!(
        row_batch_after.release_mbid.as_deref(),
        Some(explicit_pick),
        "curator edition_switch must work when library only has BestFit"
    );

    // 4) Clear active tasks so we can test Edition refill & Upgrade dispatch directly.
    dispatch
        .journal()
        .run("test.clear_live", move |store| {
            store.transition_task(&task_bf_id, TaskStatus::Cancelled, 2.0, None)?;
            store.transition_task(&task_man_id, TaskStatus::Cancelled, 2.0, None)
        })
        .await
        .unwrap();

    // 5) DispatchOrigin::Edition ("Get missing tracks") over BestFit stays Pinned!
    let ed_out = dispatch
        .dispatch(&DispatchRequest {
            user_id: "u-tris".to_owned(),
            artist_name: "Artist".to_owned(),
            title: "BestFit Album".to_owned(),
            target: DispatchTarget::Album {
                release_group_mbid: RG_BEST_FIT.to_owned(),
            },
            origin: DispatchOrigin::Edition,
            idempotency_key: None,
            release_mbid: None,
            wanted: Vec::new(),
            planned_album: None,
            health_replace: None,
        })
        .await
        .expect("edition dispatch");
    let ed_id = ed_out.task_id().to_owned();
    let (ed_details, ed_plan) = dispatch
        .journal()
        .read("test.ed_plan", {
            let id = ed_id.clone();
            move |store| Ok((store.task_details(&id)?, store.task_plan(&id)?))
        })
        .await
        .unwrap();
    assert_eq!(ed_details.release_mbid.as_deref(), Some(REL_BEST_FIT));
    assert_eq!(ed_plan.edition_mode, Some(EditionMode::Pinned));
    dispatch
        .journal()
        .run("test.cancel_ed", move |store| {
            store.transition_task(&ed_id, TaskStatus::Cancelled, 3.0, None)
        })
        .await
        .unwrap();

    // 6) DispatchOrigin::Upgrade over settled BestFit stays Pinned!
    let up_bf = dispatch
        .dispatch(&DispatchRequest {
            user_id: "u-tris".to_owned(),
            artist_name: "Artist".to_owned(),
            title: "BestFit Album".to_owned(),
            target: DispatchTarget::Album {
                release_group_mbid: RG_BEST_FIT.to_owned(),
            },
            origin: DispatchOrigin::Upgrade,
            idempotency_key: None,
            release_mbid: None,
            wanted: Vec::new(),
            planned_album: None,
            health_replace: None,
        })
        .await
        .expect("upgrade best_fit");
    let (up_bf_details, up_bf_plan) = dispatch
        .journal()
        .read("test.up_bf_plan", {
            let id = up_bf.task_id().to_owned();
            move |store| Ok((store.task_details(&id)?, store.task_plan(&id)?))
        })
        .await
        .unwrap();
    assert_eq!(up_bf_details.release_mbid.as_deref(), Some(REL_BEST_FIT));
    assert_eq!(up_bf_plan.edition_mode, Some(EditionMode::Pinned));

    // 7) DispatchOrigin::Upgrade over group-only copy (no settled release) uses AnyOfGroup!
    let up_grp = dispatch
        .dispatch(&DispatchRequest {
            user_id: "u-tris".to_owned(),
            artist_name: "Artist".to_owned(),
            title: "GroupOnly Album".to_owned(),
            target: DispatchTarget::Album {
                release_group_mbid: RG_GROUP_ONLY.to_owned(),
            },
            origin: DispatchOrigin::Upgrade,
            idempotency_key: None,
            release_mbid: None,
            wanted: Vec::new(),
            planned_album: None,
            health_replace: None,
        })
        .await
        .expect("upgrade group_only");
    let (up_grp_details, up_grp_plan) = dispatch
        .journal()
        .read("test.up_grp_plan", {
            let id = up_grp.task_id().to_owned();
            move |store| Ok((store.task_details(&id)?, store.task_plan(&id)?))
        })
        .await
        .unwrap();
    assert_eq!(up_grp_details.release_mbid, None);
    assert_eq!(up_grp_plan.edition_mode, Some(EditionMode::AnyOfGroup));
    assert!(up_grp_plan.release_preferred);
}

#[tokio::test]
async fn retry_task_drop_edition_pin_clears_pin_and_request_history_and_passes_gates() {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::downloads::{PlannedAlbum, TaskPlan, TrackPosition};
    use droppedneedle_acquire::edition::EditionMode;

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let now = now_f64();

    // Seed:
    // - t-pinned-drop: failed pinned user album task linked to request_history with release_mbid
    // - t-pinned-keep: failed pinned user album task for plain zero-query retry
    // - t-track: failed track task
    // - t-edition: failed DispatchOrigin::Edition task
    // - t-upgrade: failed DispatchOrigin::Upgrade task
    // - t-retried-refill: failed DispatchOrigin::Retry task carrying planned_album / album_wanted
    journal
        .run("test.seed_drop_pin", move |store| {
            let pin_details = TaskDetails {
                release_mbid: Some("rel-pin-1".to_owned()),
                ..Default::default()
            };
            let pin_plan = TaskPlan {
                release_mbid: Some("rel-pin-1".to_owned()),
                edition_mode: Some(EditionMode::Pinned),
                ..Default::default()
            };

            for (id, rg, origin) in [
                ("t-pinned-drop", "rg-drop", "user"),
                ("t-pinned-keep", "rg-keep", "user"),
                ("t-edition", "rg-ed", "edition"),
                ("t-upgrade", "rg-up", "upgrade"),
                ("t-retried-refill", "rg-refill", "retry"),
            ] {
                store.insert_task(
                    &NewTask {
                        release_group_mbid: rg.to_owned(),
                        origin: origin.to_owned(),
                        ..task(id)
                    },
                    now,
                )?;
                store.set_task_details(id, &pin_details, now)?;
                let plan = if id == "t-retried-refill" {
                    TaskPlan {
                        planned_album: Some(PlannedAlbum {
                            album_id: "al-1".to_owned(),
                            release_mbid: "rel-pin-1".to_owned(),
                            replace: Vec::new(),
                        }),
                        album_wanted: vec![TrackPosition { disc: 1, track: 2 }],
                        ..pin_plan.clone()
                    }
                } else {
                    pin_plan.clone()
                };
                store.set_task_plan(id, &plan, now)?;
                store.transition_task(
                    id,
                    TaskStatus::Failed,
                    now,
                    Some(TaskOutcome::new(Reason::NotPinnedEdition, "mismatch")),
                )?;
            }

            store.insert_track_task(
                &NewTask {
                    release_group_mbid: "rg-track".to_owned(),
                    origin: "user".to_owned(),
                    ..task("t-track")
                },
                "rec-1",
                now,
            )?;
            store.transition_task(
                "t-track",
                TaskStatus::Failed,
                now,
                Some(TaskOutcome::new(Reason::DownloadFailed, "failed")),
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // Seed request_history rows linked to t-pinned-drop and t-pinned-keep.
    journal
        .db()
        .write("test.seed_requests", |tx| {
            tx.execute_batch(
                "INSERT INTO request_history (musicbrainz_id, musicbrainz_id_lower, request_kind,
                   artist_name, album_title, user_id, requested_by_name, status, release_mbid,
                   download_task_id, origin, requested_at, generation)
                 VALUES
                   ('rg-drop', 'rg-drop', 'album', 'artist', 'album', 'u-ada', 'Ada', 'failed',
                    'rel-pin-1', 't-pinned-drop', 'user', 1, 1),
                   ('rg-keep', 'rg-keep', 'album', 'artist', 'album', 'u-ada', 'Ada', 'failed',
                    'rel-pin-1', 't-pinned-keep', 'user', 1, 1);",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // 1) POST .../retry?drop_edition_pin=true succeeds, clears pin & request_history.release_mbid!
    let (status, body) = send(
        &journal,
        post(
            "/api/v3/downloads/tasks/t-pinned-drop/retry?drop_edition_pin=true",
            USER,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let successor_id = body["task_id"]
        .as_str()
        .expect("successor task_id")
        .to_owned();
    let (succ_details, succ_plan) = journal
        .read("test.read_succ", {
            let id = successor_id.clone();
            move |store| Ok((store.task_details(&id)?, store.task_plan(&id)?))
        })
        .await
        .unwrap();
    assert_eq!(succ_details.release_mbid, None);
    assert_eq!(succ_plan.release_mbid, None);
    assert_eq!(succ_plan.redirected_from, None);
    assert_eq!(succ_plan.planned_album, None);
    assert!(succ_plan.album_wanted.is_empty());
    assert_eq!(succ_plan.edition_mode, Some(EditionMode::AnyOfGroup));
    assert!(succ_plan.release_preferred);

    let (req_task_id, req_release): (Option<String>, Option<String>) = journal
        .db()
        .db()
        .read("test.req_drop", |conn| {
            conn.query_row(
                "SELECT download_task_id, release_mbid FROM request_history \
                 WHERE musicbrainz_id_lower = 'rg-drop'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(DbError::from)
        })
        .await
        .unwrap();
    assert_eq!(req_task_id.as_deref(), Some(successor_id.as_str()));
    assert_eq!(
        req_release, None,
        "drop_edition_pin=true must clear request_history.release_mbid on the relinked row"
    );

    // Verify API task list exposes edition_pinned == false on the unpinned successor.
    let (list_status, list_body) = send(&journal, get("/api/v3/downloads/tasks", USER)).await;
    assert_eq!(list_status, StatusCode::OK, "{list_body}");
    let succ_item = list_body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == successor_id)
        .expect("successor in list");
    assert_eq!(succ_item["edition_pinned"], false);

    // 2) Zero-query POST .../retry remains 100% compatible and preserves pin + request release!
    let (status_keep, body_keep) = send(
        &journal,
        post("/api/v3/downloads/tasks/t-pinned-keep/retry", USER),
    )
    .await;
    assert_eq!(status_keep, StatusCode::OK, "{body_keep}");
    let keep_succ = body_keep["task_id"].as_str().unwrap().to_owned();
    let (keep_task_id, keep_release): (Option<String>, Option<String>) = journal
        .db()
        .db()
        .read("test.req_keep", |conn| {
            conn.query_row(
                "SELECT download_task_id, release_mbid FROM request_history \
                 WHERE musicbrainz_id_lower = 'rg-keep'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(DbError::from)
        })
        .await
        .unwrap();
    assert_eq!(keep_task_id.as_deref(), Some(keep_succ.as_str()));
    assert_eq!(keep_release.as_deref(), Some("rel-pin-1"));

    // 3) 409 Conflict guard for track, Edition, Upgrade, and retried refill tasks!
    for blocked in ["t-track", "t-edition", "t-upgrade", "t-retried-refill"] {
        let uri = format!("/api/v3/downloads/tasks/{blocked}/retry?drop_edition_pin=true");
        let (st, err_body) = send(&journal, post(&uri, USER)).await;
        assert_eq!(
            st,
            StatusCode::CONFLICT,
            "drop_edition_pin=true must return 409 Conflict for {blocked}: {err_body}"
        );
    }
}

/// A finished slskd attempt in the journal: its task completed, the attempt
/// cleaned up (`complete`, `discard`) at `done_at`, and, when `decided`, a
/// landing that read its files.
fn seed_finished(
    store: &DownloadStore<'_>,
    id: &str,
    handle_json: &str,
    done_at: f64,
    decided: bool,
) -> Result<(), StoreError> {
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};

    let task_id = format!("t-{id}");
    let job = format!("slskd-{id}");
    store.insert_task(&task(&task_id), done_at)?;
    store.transition_task(&task_id, TaskStatus::Completed, done_at, None)?;
    store.insert_attempt(
        id,
        &task_id,
        "soulseek",
        0,
        &job,
        handle_json,
        AttemptState::InUse,
        done_at,
    )?;
    store.transition_attempt(
        id,
        1,
        AttemptState::Complete,
        done_at,
        Some(AttemptDisposition::Discard),
        None,
        true,
    )?;
    if decided {
        store.record_import_decision(&ImportDecisionRow {
            task_id,
            attempt_id: Some(id.to_owned()),
            outcome: ImportOutcome::Imported,
            files_total: 1,
            files_imported: 1,
            decided_at: done_at,
            ..ImportDecisionRow::default()
        })?;
    }
    Ok(())
}

/// A slskd handle of `peer` for `names`, each nine bytes.
fn slskd_handle(
    peer: &str,
    job: &str,
    names: &[String],
) -> droppedneedle_acquire::downloads::SourceHandle {
    use droppedneedle_acquire::downloads::{SourceHandle, SourceTag};

    SourceHandle {
        username: peer.to_owned(),
        filenames: names.to_vec(),
        sizes: names.iter().map(|_| 9).collect(),
        job_name: job.to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    }
}

/// Set a file's modification time.
fn touch_at(path: &std::path::Path, at: std::time::SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(at))
        .unwrap();
}

/// A handle as the journal stores it.
fn stored_handle(db: &AcquireDb, id: &str) -> String {
    db.db().one(
        &format!("SELECT handle_json FROM download_attempts WHERE id = '{id}'"),
        [],
    )
}

/// slskd files a repeated download as a numbered copy (`{name}_{ticks}{ext}`)
/// beside the first, and a finished attempt's cleanup removes only the copy
/// its landing read. The hourly sweep skips boot (`pass == 0`), waits until
/// both the attempt and the files are six hours old, removes only numbered
/// copies that another copy makes unneeded, marks each checked handle once
/// without moving revisions or touching other fields, and protects files named
/// or materialized (`materialized_paths_json`) by any unfinished or kept
/// attempt until those attempts finish (#897).
#[tokio::test]
async fn the_hourly_sweep_removes_only_numbered_copies_that_another_copy_makes_unneeded() {
    use droppedneedle_acquire::downloads::{SourceHandle, SourceTag};
    use std::path::Path;
    use std::time::SystemTime;

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let remote = |name: &str| format!(r"@@music\Dummy (1994)\{name}");
    let json = |handle: &SourceHandle| serde_json::to_string(handle).unwrap();
    let done_handle = SourceHandle {
        pinned: true,
        enqueued_at_ms: Some(1_700_000_000_000),
        ..slskd_handle(
            "peer",
            "slskd-a-done",
            &[remote("01 Mysterons.flac"), remote("03 Glory Box.flac")],
        )
    };
    let done = json(&done_handle);
    // Names three other attempts hold, one in other letter case, one with no
    // folder in its path (saved straight in the downloads folder), and one
    // nobody holds: nothing of it is read while the others are not done.
    let held = json(&slskd_handle(
        "peer",
        "slskd-a-held",
        &[
            remote("02 Strangers.flac"),
            remote("04 Sour Times.flac"),
            "05 Roads.flac".to_owned(),
            remote("07 Free.flac"),
        ],
    ));
    let kept = json(&slskd_handle(
        "peer-2",
        "slskd-a-kept",
        &[remote("02 STRANGERS.flac")],
    ));
    let live = json(&slskd_handle(
        "peer-3",
        "slskd-a-live",
        &[remote("04 Sour Times.flac"), "05 Roads.flac".to_owned()],
    ));
    // Cleaned up, but never started: slskd made no transfer, so nothing was
    // read and nothing was removed, and the folder may hold a person's own
    // copies of the file.
    let never = json(&slskd_handle(
        "peer-4",
        "slskd-a-never",
        &[remote("06 Never Started.flac")],
    ));
    // Finished only an hour ago: left alone until six hours old.
    let young_handle = json(&slskd_handle(
        "peer",
        "slskd-a-young",
        &[remote("08 Wandering Star.flac")],
    ));
    // Finished download whose extra copy is materialized on disk by a
    // preserved attempt whose remote handle names a different folder/file.
    let mat_done = json(&slskd_handle(
        "peer",
        "slskd-a-mat-done",
        &[remote("09 Pedestal.flac")],
    ));
    let mat_claim = json(&slskd_handle(
        "peer-5",
        "slskd-a-mat",
        &[r"@@music\Other Folder\Different Name.flac".to_owned()],
    ));

    let downloads = staging_for(&journal).join("slskd");
    let album = downloads.join("Dummy (1994)");
    std::fs::create_dir_all(&album).unwrap();
    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    let young = SystemTime::now() - Duration::from_secs(3600);
    let put_in = |folder: &Path, name: &str, bytes: &[u8], at: SystemTime| {
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        touch_at(&path, at);
        path
    };
    let put = |name: &str, bytes: &[u8], at: SystemTime| put_in(&album, name, bytes, at);
    let audio = b"flac-data";
    let copy = |name: &str, n: u8| format!("{name}_63900000000000000{n}.flac");
    // Two numbered copies with the same bytes, one with other bytes of the
    // same size, one that is only an hour old.
    let first = put(&copy("01 Mysterons", 1), audio, old);
    let second = put(&copy("01 Mysterons", 2), audio, old);
    let other_bytes = put(&copy("01 Mysterons", 3), b"flac-DATA", old);
    let recent = put(&copy("01 Mysterons", 4), audio, young);
    // The same two copies of each name another attempt holds, and of a name
    // nobody holds that sits in the same download.
    let strangers = [
        put(&copy("02 Strangers", 1), audio, old),
        put(&copy("02 Strangers", 2), audio, old),
    ];
    let sour_times = [
        put(&copy("04 Sour Times", 1), audio, old),
        put(&copy("04 Sour Times", 2), audio, old),
    ];
    let roads = [
        put_in(&downloads, &copy("05 Roads", 1), audio, old),
        put_in(&downloads, &copy("05 Roads", 2), audio, old),
    ];
    let free = [
        put(&copy("07 Free", 1), audio, old),
        put(&copy("07 Free", 2), audio, old),
    ];
    // The file's own name stays, and its numbered copy goes.
    let plain = put("03 Glory Box.flac", audio, old);
    let glory_box = put(&copy("03 Glory Box", 1), audio, old);
    // Two copies of the file of an attempt that never started: both stay.
    let never_copies = [
        put(&copy("06 Never Started", 1), audio, old),
        put(&copy("06 Never Started", 2), audio, old),
    ];
    // Two copies of a download finished an hour ago: both stay until aged 6h.
    let young_copies = [
        put(&copy("08 Wandering Star", 1), audio, old),
        put(&copy("08 Wandering Star", 2), audio, old),
    ];
    // Two copies where the second is recorded in `materialized_paths_json` of `a-mat`.
    let mat_copies = [
        put(&copy("09 Pedestal", 1), audio, old),
        put(&copy("09 Pedestal", 2), audio, old),
    ];
    let mat_protected = vec![mat_copies[1].clone()];

    {
        let (done, live) = (done.clone(), live.clone());
        journal
            .run("test.seed", move |store| {
                let now = now_f64();
                let long_ago = now - 7.0 * 3600.0;
                seed_finished(store, "a-done", &done, long_ago, true)?;
                seed_finished(store, "a-held", &held, long_ago, true)?;
                seed_finished(store, "a-never", &never, long_ago, false)?;
                seed_finished(store, "a-young", &young_handle, now - 3600.0, true)?;
                seed_finished(store, "a-mat-done", &mat_done, long_ago, true)?;
                // Files kept for Retry import: not cleaned up, so its names are held.
                store.insert_task(&task("t-kept"), now)?;
                store.transition_task("t-kept", TaskStatus::Completed, now, None)?;
                store.insert_attempt(
                    "a-kept",
                    "t-kept",
                    "soulseek",
                    0,
                    "slskd-a-kept",
                    &kept,
                    AttemptState::Preserved,
                    now,
                )?;
                // A download still fetching: the names it will read are held.
                store.insert_task(&task("t-live"), now)?;
                store.transition_task("t-live", TaskStatus::Completed, now, None)?;
                store.insert_attempt(
                    "a-live",
                    "t-live",
                    "soulseek",
                    0,
                    "slskd-a-live",
                    &live,
                    AttemptState::Acquiring,
                    now,
                )?;
                // A preserved attempt holding `mat_copies[1]` via materialized_paths_json.
                store.insert_task(&task("t-mat"), now)?;
                store.transition_task("t-mat", TaskStatus::Completed, now, None)?;
                store.insert_attempt(
                    "a-mat",
                    "t-mat",
                    "soulseek",
                    0,
                    "slskd-a-mat",
                    &mat_claim,
                    AttemptState::Preserved,
                    now,
                )?;
                store.store_paths(&SourceTag::Soulseek, "slskd-a-mat", &mat_protected, now)?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let revision = |id: &str| -> String {
        journal.db().db().one(
            &format!(
                "SELECT row_revision || ':' || updated_at FROM download_attempts WHERE id = '{id}'"
            ),
            [],
        )
    };
    let done_revision_before = revision("a-done");

    let mock = MockSlskd::start().await.expect("mock starts");
    let worker = soulseek_worker(&journal, &mock).await;

    // Startup pass (pass == 0) defers the leftover sweep past boot.
    worker.run_once(0).await;
    assert!(second.is_file(), "boot pass must not run leftover sweep");
    assert!(!stored_handle(journal.db(), "a-done").contains("leftovers_checked"));

    worker.run_once(120).await;

    assert!(!second.exists(), "the copy that equals a copy staying goes");
    assert!(
        !glory_box.exists(),
        "a numbered copy of the plain file goes"
    );
    assert!(plain.is_file(), "the file's own name stays");
    assert!(first.is_file(), "the copy that stays");
    assert!(other_bytes.is_file(), "a copy with other bytes stays");
    assert!(recent.is_file(), "a copy changed an hour ago stays");
    for path in strangers
        .iter()
        .chain(&sour_times)
        .chain(&roads)
        .chain(&free)
    {
        assert!(
            path.is_file(),
            "nothing of a download that names a held name is read: {}",
            path.display()
        );
    }
    for path in &never_copies {
        assert!(
            path.is_file(),
            "a copy beside the file of an attempt whose landing read nothing stays"
        );
    }
    assert!(
        young_copies[1].is_file(),
        "a download finished an hour ago is not looked at"
    );
    assert!(
        mat_copies[1].is_file(),
        "a copy materialized by a claiming attempt must not be deleted"
    );
    let marked = |id: &str| stored_handle(journal.db(), id).contains("leftovers_checked");
    assert!(marked("a-done"), "a download looked at through is marked");
    assert!(!marked("a-held"), "one with held names is not");
    assert!(!marked("a-never"), "one no landing read is not");
    assert!(!marked("a-young"), "one younger than 6h is not");
    assert!(
        !marked("a-mat-done"),
        "one with a materialized-protected copy is not marked checked"
    );

    // The mark adds only `leftovers_checked: true`, leaves every other field
    // and revision untouched, and never touches live attempts.
    let done_marked = stored_handle(journal.db(), "a-done");
    let mut expected: serde_json::Value = serde_json::from_str(&done).unwrap();
    expected["leftovers_checked"] = serde_json::Value::Bool(true);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&done_marked).unwrap(),
        expected
    );
    assert_eq!(
        serde_json::from_str::<SourceHandle>(&done_marked).unwrap(),
        done_handle
    );
    assert_eq!(stored_handle(journal.db(), "a-live"), live);
    assert_eq!(
        revision("a-done"),
        done_revision_before,
        "no revision moves"
    );

    // A late copy for already-checked `a-done` stays untouched on later passes,
    // while `a-held`, `a-mat-done` (once claimants settle), and `a-young` (once
    // aged past 6h) are cleared and marked.
    let late = put(&copy("01 Mysterons", 5), audio, old);
    journal.db().db().exec_batch(
        "UPDATE download_attempts SET state = 'complete', disposition = 'discard' \
             WHERE id IN ('a-kept', 'a-live', 'a-mat'); \
         UPDATE download_attempts SET completed_at = completed_at - 21600000 \
             WHERE id = 'a-young'",
    );
    worker.run_once(240).await;
    for pair in [
        &strangers,
        &sour_times,
        &roads,
        &free,
        &young_copies,
        &mat_copies,
    ] {
        assert!(pair[0].is_file(), "the copy that stays");
        assert!(
            !pair[1].exists(),
            "the extra copy goes once eligible and unheld"
        );
    }
    assert!(marked("a-held"), "a-held is marked");
    assert!(marked("a-young"), "a-young is marked");
    assert!(marked("a-mat-done"), "a-mat-done is marked");
    assert!(late.is_file(), "a checked download is not read again");
    assert!(
        !marked("a-never"),
        "a download no landing read stays unmarked"
    );
    for path in &never_copies {
        assert!(path.is_file());
    }
}

/// A download whose extra copy cannot be removed (the folder takes no
/// writes) has had its files read: they are not read again every hour, which
/// would cost the same reads for nothing, but once the server starts anew
/// (#897).
#[cfg(unix)]
#[tokio::test]
async fn the_hourly_sweep_does_not_read_again_a_download_it_could_not_clear() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::SystemTime;

    /// Gives the folder its write permission back, whatever the test does.
    struct Writable(std::path::PathBuf);
    impl Writable {
        fn set(&self, mode: u32) {
            std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    }
    impl Drop for Writable {
        fn drop(&mut self) {
            self.set(0o755);
        }
    }

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let handle = serde_json::to_string(&slskd_handle(
        "peer",
        "slskd-a-stuck",
        &[r"@@music\Dummy (1994)\01 Mysterons.flac".to_owned()],
    ))
    .unwrap();
    journal
        .run("test.seed", move |store| {
            seed_finished(store, "a-stuck", &handle, now_f64() - 7.0 * 3600.0, true)
        })
        .await
        .unwrap();
    let album = staging_for(&journal).join("slskd").join("Dummy (1994)");
    std::fs::create_dir_all(&album).unwrap();
    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    let put = |n: u8| {
        let path = album.join(format!("01 Mysterons_63900000000000000{n}.flac"));
        std::fs::write(&path, b"flac-data").unwrap();
        touch_at(&path, old);
        path
    };
    let (first, second) = (put(1), put(2));
    let folder = Writable(album.clone());
    folder.set(0o555);
    if std::fs::File::create(album.join("probe")).is_ok() {
        // Running as root: the folder is writable whatever its mode says.
        return;
    }

    let mock = MockSlskd::start().await.expect("mock starts");
    let worker = soulseek_worker(&journal, &mock).await;
    worker.run_once(120).await;
    assert!(second.is_file(), "the copy could not be removed");
    assert!(
        !stored_handle(journal.db(), "a-stuck").contains("leftovers_checked"),
        "and the download is not marked"
    );

    // Writable again: the next hour does not read the download again.
    folder.set(0o755);
    worker.run_once(240).await;
    assert!(second.is_file(), "its files are not read again");

    // After a restart it is read, and cleared.
    let restarted = soulseek_worker(&journal, &mock).await;
    restarted.run_once(120).await;
    assert!(first.is_file(), "the copy that stays");
    assert!(!second.exists(), "the extra copy goes");
    assert!(stored_handle(journal.db(), "a-stuck").contains("leftovers_checked"));
}

/// Queue pages put active work ahead of failed/partial and settled history,
/// report `total` and `has_more` accurately on partial, exact-multiple, and
/// past-the-end pages, and exclude cleared rows from both items and total.
#[tokio::test]
async fn queue_list_orders_active_first_and_reports_totals() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    journal
        .run("test.seed_order", |store| {
            let specs = [
                (
                    "t-downloading",
                    "user",
                    100.0,
                    Some(TaskStatus::Downloading),
                ),
                ("t-processing", "user", 200.0, Some(TaskStatus::Processing)),
                ("t-needs-you", "user", 300.0, None),
                ("t-queued", "user", 400.0, None),
                ("t-failed", "user", 500.0, Some(TaskStatus::Failed)),
                ("t-partial", "user", 550.0, Some(TaskStatus::Partial)),
                (
                    "t-upgrade-failed",
                    "upgrade",
                    600.0,
                    Some(TaskStatus::Failed),
                ),
                ("t-completed", "user", 700.0, Some(TaskStatus::Completed)),
                ("t-cleared", "user", 800.0, Some(TaskStatus::Completed)),
            ];
            for (id, origin, at, status) in specs {
                let row = NewTask {
                    release_group_mbid: format!("rg-{id}"),
                    origin: origin.to_owned(),
                    ..task(id)
                };
                store.insert_task(&row, at)?;
                if let Some(target) = status {
                    store.transition_task(id, target, at, None)?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    journal.db().db().exec_batch(
        "UPDATE download_tasks SET search_job_id = 'job-1', candidate_index = NULL \
             WHERE id = 't-needs-you'; \
         UPDATE download_tasks SET cleared_at = 800000 WHERE id = 't-cleared'",
    );

    let ids = |body: &Value| -> Vec<String> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    };

    // Exact-multiple paging (8 visible rows, page_size = 4).
    let (status, page1) = send(
        &journal,
        get("/api/v3/downloads/tasks?page=1&page_size=4", USER),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(
        ids(&page1),
        ["t-processing", "t-downloading", "t-needs-you", "t-queued"],
        "active tasks come first in tier then recency order: {page1}"
    );
    assert_eq!(page1["total"], 8);
    assert_eq!(page1["has_more"], true);

    let (status, page2) = send(
        &journal,
        get("/api/v3/downloads/tasks?page=2&page_size=4", USER),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(
        ids(&page2),
        ["t-partial", "t-failed", "t-completed", "t-upgrade-failed"],
        "failed/partial non-upgrades precede completed and upgrade failures: {page2}"
    );
    assert_eq!(page2["total"], 8);
    assert_eq!(
        page2["has_more"], false,
        "exact page multiple ends with has_more=false"
    );

    // Past-the-end empty page preserves total via QUEUE_COUNT fallback.
    let (status, page3) = send(
        &journal,
        get("/api/v3/downloads/tasks?page=3&page_size=4", USER),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page3}");
    assert!(ids(&page3).is_empty());
    assert_eq!(page3["total"], 8);
    assert_eq!(page3["has_more"], false);

    // Partial last page (8 visible rows, page_size = 5).
    let (status, partial_last) = send(
        &journal,
        get("/api/v3/downloads/tasks?page=2&page_size=5", USER),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{partial_last}");
    assert_eq!(
        ids(&partial_last),
        ["t-failed", "t-completed", "t-upgrade-failed"]
    );
    assert_eq!(partial_last["total"], 8);
    assert_eq!(partial_last["has_more"], false);

    // Filtered past-the-end empty page preserves filtered total.
    let (status, filtered_empty) = send(
        &journal,
        get(
            "/api/v3/downloads/tasks?status=queued&page=2&page_size=10",
            USER,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered_empty}");
    assert!(ids(&filtered_empty).is_empty());
    assert_eq!(filtered_empty["total"], 2);
    assert_eq!(filtered_empty["has_more"], false);
}

// Two-phase Clear history and Purge album re-check candidate state by primary
// key inside the writer turn so races between read_long and write never hide a
// task that gained a held file, resumed processing, or became retryable, nor
// cancel a task that left failed/partial status.
#[tokio::test]
async fn clear_history_and_purge_album_recheck_state_races_by_pk() {
    use TaskStatus::{Completed, Failed, Partial};
    use droppedneedle_acquire::downloads::watchdog::RetryPolicy;

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let now = now_f64();
    let policy = RetryPolicy::default();

    journal
        .run("test.seed_races", move |store| {
            for (id, group, retries, status) in [
                ("r-hide", "rg-hide", 99, Completed),
                ("r-held", "rg-held", 99, Failed),
                ("r-proc", "rg-proc", 99, Failed),
                ("r-retry", "rg-retry", 99, Failed),
                ("r-already", "rg-already", 99, Failed),
                ("p-cancel", "rg-purge", 0, Failed),
                ("p-partial", "rg-purge", 0, Partial),
                ("p-resumed", "rg-purge", 0, Failed),
            ] {
                let row = NewTask {
                    user_id: "u-ada".to_owned(),
                    release_group_mbid: group.to_owned(),
                    retry_count: retries,
                    ..task(id)
                };
                store.insert_task(&row, now - 60.0)?;
                store.transition_task(
                    id,
                    status,
                    now - 50.0,
                    Some(TaskOutcome::new(Reason::DownloadFailed, "x")),
                )?;
            }
            for (attempt, task_id) in [("a-cancel", "p-cancel"), ("a-resumed", "p-resumed")] {
                store.insert_attempt(
                    attempt,
                    task_id,
                    "soulseek",
                    0,
                    "",
                    r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":""}"#,
                    AttemptState::Preserved,
                    now - 50.0,
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

    // 1. Read clear candidates on read_long (r-hide, r-held, r-proc, r-retry, r-already).
    let read_policy = policy.clone();
    let clear_candidates = journal
        .read_long("test.clear_candidates", move |store| {
            store.clear_history_candidates(Some("u-ada"), None, &read_policy)
        })
        .await
        .unwrap();
    for id in ["r-hide", "r-held", "r-proc", "r-retry", "r-already"] {
        assert!(
            clear_candidates.iter().any(|c| c == id),
            "expected {id} in candidates: {clear_candidates:?}"
        );
    }

    // 2. Simulate concurrent state changes BEFORE hide_cleared_candidates runs.
    let now_ms = (now * 1000.0).round() as i64;
    db.write("test.clear_races", move |tx| {
        // Held file lands for r-held's ask.
        tx.execute_batch(&format!(
            "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, release_group_mbid, \
               state, created_at, expires_at) \
               VALUES (10, 'u-ada', 'download', 'album:rg-held', 'rg-held', 'held', {now_ms}, {exp}); \
             INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, reason, \
               state, created_at, source_task_id) \
               VALUES (10, 'held', 'race.flac', '01.flac', 'soulseek', 'weak_match', 'held', {now_ms}, 'r-held');",
            exp = now_ms + 60_000,
        ))?;
        // r-proc resumes processing (e.g. reimport).
        tx.execute(
            "UPDATE download_tasks SET status = 'processing' WHERE id = 'r-proc'",
            [],
        )?;
        // r-retry becomes retryable (retry_count drops under retry_max).
        tx.execute(
            "UPDATE download_tasks SET retry_count = 0 WHERE id = 'r-retry'",
            [],
        )?;
        // r-already was cleared concurrently.
        tx.execute(
            "UPDATE download_tasks SET cleared_at = ?1 WHERE id = 'r-already'",
            [now_ms - 1000],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    // Only the clear-test subset (exclude purge tasks) is passed to hide_cleared_candidates.
    let raced_ids: Vec<String> = ["r-hide", "r-held", "r-proc", "r-retry", "r-already"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let write_policy = policy.clone();
    let hidden = journal
        .run_foreground("test.hide_cleared", move |store| {
            store.hide_cleared_candidates(&raced_ids, &write_policy, now)
        })
        .await
        .unwrap();
    assert_eq!(
        hidden, 1,
        "only r-hide should be hidden after race re-check"
    );

    let cleared_map: std::collections::HashMap<String, Option<i64>> = db
        .db()
        .read("test.check_cleared", |conn| {
            let mut stmt =
                conn.prepare("SELECT id, cleared_at FROM download_tasks WHERE id LIKE 'r-%'")?;
            let map = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok::<_, droppedneedle_kernel::db::DbError>(map)
        })
        .await
        .unwrap();
    assert!(cleared_map["r-hide"].is_some(), "r-hide was hidden");
    assert!(
        cleared_map["r-held"].is_none(),
        "held task must stay visible"
    );
    assert!(
        cleared_map["r-proc"].is_none(),
        "processing task must stay visible"
    );
    assert!(
        cleared_map["r-retry"].is_none(),
        "retryable task must stay visible"
    );
    assert_eq!(cleared_map["r-already"], Some(now_ms - 1000));
    assert_eq!(
        task_count(&db),
        8,
        "clear must never delete download_tasks rows"
    );

    // 3. Purge album: pre-read candidates on read_long, transition p-resumed to
    // processing before purge_album, assert only p-cancel and p-partial cancel
    // and p-resumed keeps its status and preserved attempt.
    let purge_ids = journal
        .read_long("test.purge_ids", move |store| {
            store.purge_album_task_ids("rg-purge", now)
        })
        .await
        .unwrap();
    assert_eq!(purge_ids.len(), 3);

    db.write("test.purge_race", |tx| {
        tx.execute(
            "UPDATE download_tasks SET status = 'processing' WHERE id = 'p-resumed'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let purge = journal
        .run("test.purge_album", move |store| {
            store.purge_album("rg-purge", now, &purge_ids, &[], &[], now)
        })
        .await
        .unwrap();
    assert_eq!(purge.retries_cancelled, 2);

    let (p_cancel, p_partial, p_resumed, a_cancel, a_resumed): (
        String,
        String,
        String,
        String,
        String,
    ) = db
        .db()
        .read("test.check_purge", |conn| {
            let s = |q: &str| conn.query_row(q, [], |r| r.get::<_, String>(0));
            Ok::<_, droppedneedle_kernel::db::DbError>((
                s("SELECT status FROM download_tasks WHERE id = 'p-cancel'")?,
                s("SELECT status FROM download_tasks WHERE id = 'p-partial'")?,
                s("SELECT status FROM download_tasks WHERE id = 'p-resumed'")?,
                s("SELECT state FROM download_attempts WHERE id = 'a-cancel'")?,
                s("SELECT state FROM download_attempts WHERE id = 'a-resumed'")?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(p_cancel, "cancelled");
    assert_eq!(p_partial, "cancelled");
    assert_eq!(p_resumed, "processing");
    assert_ne!(
        a_cancel, "preserved",
        "cancelled task's kept files released"
    );
    assert_eq!(
        a_resumed, "preserved",
        "resumed task keeps its preserved files"
    );
}

#[tokio::test]
async fn clear_history_chunks_over_500_settled_rows_and_idle_retention_skips_writer_lane() {
    use droppedneedle_acquire::flows::retention::prune_operational_history;

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let now = now_f64();
    let now_ms = (now * 1000.0).round() as i64;

    // 1. Idle acquire retention sweep with 0 candidates must not touch the writer lane.
    let commits_idle = *db.db().commits().borrow();
    let ret = prune_operational_history(&db, now as i64).await.unwrap();
    assert_eq!(ret.orphaned_download_attempts, 0);
    assert_eq!(ret.new_release_feed, 0);
    assert_eq!(ret.drop_import_jobs, 0);
    assert_eq!(
        *db.db().commits().borrow(),
        commits_idle,
        "idle acquire retention must advance Db::commits() by 0"
    );

    // 2. Seed 1,150 settled tasks + 1 held task + 1 retryable failure.
    const SETTLED: usize = 1_150;
    db.write("test.seed_clear_1150", move |tx| {
        let mut ins = tx.prepare(
            "INSERT INTO download_tasks
               (id, user_id, download_type, release_group_mbid, artist_name, album_title,
                status, retry_count, created_at, updated_at, completed_at)
             VALUES (?1, 'u-ada', 'album', ?2, 'Artist', 'Album', ?3, ?4, ?5, ?5, ?5)",
        )?;
        for i in 0..SETTLED {
            let status = match i % 3 {
                0 => "completed",
                1 => "cancelled",
                _ => "failed",
            };
            let retries = if status == "failed" { 99 } else { 0 };
            ins.execute(rusqlite::params![
                format!("t-settled-{i:04}"),
                format!("rg-s-{i:04}"),
                status,
                retries,
                now_ms - 10_000,
            ])?;
        }
        ins.execute(rusqlite::params![
            "t-held",
            "rg-held",
            "completed",
            0,
            now_ms - 5_000
        ])?;
        ins.execute(rusqlite::params![
            "t-retry",
            "rg-retry",
            "failed",
            0,
            now_ms - 5_000
        ])?;
        tx.execute_batch(&format!(
            "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, release_group_mbid,
               state, created_at, expires_at)
               VALUES (77, 'u-ada', 'download', 'album:rg-held', 'rg-held', 'held', {now_ms}, {exp});
             INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, reason,
               state, created_at, source_task_id)
               VALUES (77, 'held', '01.flac', '01.flac', 'soulseek', 'weak_match', 'held', {now_ms}, 't-held');",
            exp = now_ms + 60_000,
        ))?;
        Ok(())
    })
    .await
    .unwrap();

    let commits_before = *db.db().commits().borrow();
    let (status, body) = send(&journal, post("/api/v3/downloads/clear", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cleared"], SETTLED as i64, "{body}");
    let commits_used = *db.db().commits().borrow() - commits_before;
    assert!(
        commits_used >= 3,
        "clearing 1,150 settled rows must span >= 3 bounded 500-row chunks, got {commits_used}"
    );

    let (total_rows, hidden_rows, held_cleared, retry_cleared): (
        i64,
        i64,
        Option<i64>,
        Option<i64>,
    ) = db
        .db()
        .read("test.verify_clear_1150", |conn| {
            Ok::<_, droppedneedle_kernel::db::DbError>((
                conn.query_row("SELECT COUNT(*) FROM download_tasks", [], |r| r.get(0))?,
                conn.query_row(
                    "SELECT COUNT(*) FROM download_tasks WHERE cleared_at IS NOT NULL",
                    [],
                    |r| r.get(0),
                )?,
                conn.query_row(
                    "SELECT cleared_at FROM download_tasks WHERE id = 't-held'",
                    [],
                    |r| r.get(0),
                )?,
                conn.query_row(
                    "SELECT cleared_at FROM download_tasks WHERE id = 't-retry'",
                    [],
                    |r| r.get(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(
        total_rows,
        (SETTLED + 2) as i64,
        "clear must never delete download_tasks rows"
    );
    assert_eq!(hidden_rows, SETTLED as i64);
    assert!(held_cleared.is_none(), "held task must remain unhidden");
    assert!(
        retry_cleared.is_none(),
        "retryable task must remain unhidden"
    );
}

/// `LANDED_ALBUMS` streams off `idx_download_tasks_landed_recent` and
/// deduplicates the first 20 distinct `release_group_mbid` values in Rust:
/// multiple tasks per album collapse to their newest `COALESCE(completed_at,
/// updated_at)`, timestamp ties break by `release_group_mbid ASC`, per-user
/// views isolate each viewer's tasks, and >20 distinct groups truncate at 20.
#[tokio::test]
async fn landed_albums_streaming_matches_group_by_tie_breaking_and_cap() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    db.add_user("u-bob", "Bob", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));

    db.write("test.seed_landed", |tx| {
        let mut ins = tx.prepare(
            "INSERT INTO download_tasks (id, user_id, download_type, release_group_mbid, \
             artist_name, album_title, status, created_at, updated_at, completed_at) \
             VALUES (?1, ?2, 'album', ?3, 'Artist', 'Album', ?4, ?5, ?6, ?7)",
        )?;
        // 22 distinct albums for u-ada with descending timestamps (rg-00..rg-21),
        // where rg-01 and rg-02 tie at timestamp 50_000 (rg-01 must precede rg-02),
        // rg-03 has NULL completed_at and falls back to updated_at = 49_000,
        // and rg-04 has an older completed task (10_000) and a newer partial task (48_000).
        ins.execute(rusqlite::params![
            "t-00",
            "u-ada",
            "rg-00",
            "completed",
            1000,
            60_000,
            60_000
        ])?;
        ins.execute(rusqlite::params![
            "t-02",
            "u-ada",
            "rg-02",
            "completed",
            1000,
            50_000,
            50_000
        ])?;
        ins.execute(rusqlite::params![
            "t-01", "u-ada", "rg-01", "partial", 1000, 50_000, 50_000
        ])?;
        ins.execute(rusqlite::params![
            "t-03",
            "u-ada",
            "rg-03",
            "completed",
            1000,
            49_000,
            None::<i64>
        ])?;
        ins.execute(rusqlite::params![
            "t-04-old",
            "u-ada",
            "rg-04",
            "completed",
            1000,
            10_000,
            10_000
        ])?;
        ins.execute(rusqlite::params![
            "t-04-new", "u-ada", "rg-04", "partial", 2000, 48_000, 48_000
        ])?;
        for i in 5..22_i64 {
            let ts = 40_000 - i * 100;
            ins.execute(rusqlite::params![
                format!("t-{i:02}"),
                "u-ada",
                format!("rg-{i:02}"),
                "completed",
                1000,
                ts,
                ts
            ])?;
        }
        // Excluded rows: empty mbid and non-landed statuses.
        ins.execute(rusqlite::params![
            "t-empty",
            "u-ada",
            "",
            "completed",
            1000,
            99_000,
            99_000
        ])?;
        ins.execute(rusqlite::params![
            "t-failed", "u-ada", "rg-fail", "failed", 1000, 99_000, 99_000
        ])?;
        // Another user (u-bob) lands rg-05 even newer (70_000), plus their own rg-bob (65_000).
        ins.execute(rusqlite::params![
            "t-bob-05",
            "u-bob",
            "rg-05",
            "completed",
            1000,
            70_000,
            70_000
        ])?;
        ins.execute(rusqlite::params![
            "t-bob-own",
            "u-bob",
            "rg-bob",
            "completed",
            1000,
            65_000,
            65_000
        ])?;
        Ok(())
    })
    .await
    .unwrap();

    let (ada_summary, bob_summary, admin_summary) = journal
        .run("test.activity_summaries", |store| {
            let ada = droppedneedle_acquire::downloads::queue_rows::Viewer {
                user_id: "u-ada".to_owned(),
                admin: false,
            };
            let bob = droppedneedle_acquire::downloads::queue_rows::Viewer {
                user_id: "u-bob".to_owned(),
                admin: false,
            };
            let admin = droppedneedle_acquire::downloads::queue_rows::Viewer {
                user_id: "u-root".to_owned(),
                admin: true,
            };
            Ok((
                store.activity_summary(&ada)?,
                store.activity_summary(&bob)?,
                store.activity_summary(&admin)?,
            ))
        })
        .await
        .unwrap();

    // Ada sees her top 20 in exact max-ts DESC, mbid ASC order (rg-20, rg-21 truncated).
    let mut expected_ada = vec![
        "rg-00".to_owned(),
        "rg-01".to_owned(),
        "rg-02".to_owned(),
        "rg-03".to_owned(),
        "rg-04".to_owned(),
    ];
    for i in 5..20 {
        expected_ada.push(format!("rg-{i:02}"));
    }
    assert_eq!(ada_summary.landed_release_group_mbids, expected_ada);
    assert_eq!(ada_summary.landed_release_group_mbids.len(), 20);

    // Bob sees only Bob's two landed albums, newest first.
    assert_eq!(
        bob_summary.landed_release_group_mbids,
        vec!["rg-05", "rg-bob"]
    );

    // Admin sees global top 20 with Bob's newer rg-05 promoted to #1 and never duplicated.
    let mut expected_admin = vec![
        "rg-05".to_owned(),
        "rg-bob".to_owned(),
        "rg-00".to_owned(),
        "rg-01".to_owned(),
        "rg-02".to_owned(),
        "rg-03".to_owned(),
        "rg-04".to_owned(),
    ];
    for i in 6..19 {
        expected_admin.push(format!("rg-{i:02}"));
    }
    assert_eq!(admin_summary.landed_release_group_mbids, expected_admin);
    assert_eq!(admin_summary.landed_release_group_mbids.len(), 20);
}

/// An idle download-worker pass with no active tasks, no due cleanup, and no
/// due retries performs zero writer-lane commits and skips `check_library()`
/// (0 NAS probes). Active work runs `check_library()` and records a missing
/// folder; once the folder returns, an idle recovery pass clears `LibraryWait`.
#[tokio::test]
async fn idle_worker_pass_skips_writer_lane_and_library_check() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    let (library, _) = crate::common::library::library_at(&platform);
    let library_folder = dir.join("music-idle-test");
    std::fs::create_dir_all(&library_folder).expect("create library folder");
    library
        .scans
        .add_root(
            Some("music".to_owned()),
            library_folder.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .expect("add library root");

    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let worker = crate::common::acquire::worker_with_newznab(
        &platform,
        journal.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        &platform.settings,
        &dir,
    )
    .await;
    assert_eq!(
        worker.landing().library().import_folder(),
        Some(library_folder.clone())
    );

    // Remove the library folder so `check_library()` would record `Some(LibraryWait::...)`.
    std::fs::remove_dir_all(&library_folder).expect("remove library folder");
    assert!(!library_folder.exists());

    // Idle pass with a missing folder must do 0 writer-lane commits and skip
    // `check_library()` (leaving `library_wait()` as `None`).
    let commits_before = *journal.db().db().commits().borrow();
    assert_eq!(worker.work_once(1).await, 0);
    assert_eq!(
        *journal.db().db().commits().borrow(),
        commits_before,
        "idle download-worker pass must not commit any writer-lane transaction"
    );
    assert_eq!(
        worker.library_wait(),
        None,
        "idle download-worker pass must skip check_library()"
    );

    // Active work must run `check_library()` and record the missing folder.
    journal
        .run("test.seed_active", |store| {
            store.insert_task(&task("t-idle-check"), now_f64())
        })
        .await
        .unwrap();
    assert_eq!(worker.work_once(1).await, 0);
    assert!(
        worker.library_wait().is_some(),
        "active download-worker pass must probe the library folder and record LibraryWait"
    );

    // Cancel the task so the queue is idle again, restore the folder, and run
    // an idle pass: recovery must probe once and clear `LibraryWait`.
    journal
        .run("test.cancel_active", |store| {
            store.cancel_task("t-idle-check", now_f64())
        })
        .await
        .unwrap();
    std::fs::create_dir_all(&library_folder).expect("restore library folder");
    assert_eq!(worker.work_once(1).await, 0);
    assert_eq!(
        worker.library_wait(),
        None,
        "idle recovery pass must clear LibraryWait once the folder returns"
    );
}

#[tokio::test]
async fn list_tasks_hoists_retry_ladder_and_validates_status_enum() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(&task("t-1"), 1_000.0)
        })
        .await
        .unwrap();

    let (status, body) = send(&journal, get("/api/v3/downloads/tasks?status=queued", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["retry_ladder_minutes"].is_array(),
        "retry_ladder_minutes hoisted onto DownloadListResponse: {body}"
    );
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    assert!(
        body["items"][0].get("retry_ladder_minutes").is_none(),
        "retry_ladder_minutes must not be duplicated on per-row DownloadTaskResponse: {body}"
    );

    let (empty_status, empty_body) =
        send(&journal, get("/api/v3/downloads/tasks?status=", USER)).await;
    assert_eq!(empty_status, StatusCode::OK, "{empty_body}");
    assert_eq!(empty_body["items"].as_array().unwrap().len(), 1);

    let (bad_status, bad_body) = send(
        &journal,
        get("/api/v3/downloads/tasks?status=not_a_real_status", USER),
    )
    .await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST, "{bad_body}");
}

// Outcome-aware retry ceiling: unavailable sources and Wanted dispatches retry
// once (retry_count 0 -> 1) then stop across queue views, retry_schedule,
// RequestFailed notifications, Clear, stop-all-retries, retry-all-failed,
// manual retry, and hourly settle_pass. Transient outcomes (including
// WeakMatch) keep the full ladder past retry_count = 1.
#[tokio::test]
async fn unavailable_sources_and_wanted_cap_at_one_retry_everywhere() {
    use droppedneedle_acquire::notifications_port::{
        NotificationEvent, NotificationEventKind, NotificationSink,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingSink {
        events: Mutex<Vec<NotificationEvent>>,
    }

    impl NotificationSink for RecordingSink {
        fn accepts(&self, kind: NotificationEventKind) -> bool {
            kind == NotificationEventKind::RequestFailed
        }

        fn record(
            &self,
            _tx: &rusqlite::Transaction<'_>,
            event: NotificationEvent,
        ) -> Result<(), DbError> {
            self.events.lock().expect("lock").push(event);
            Ok(())
        }
    }

    let base = AcquireDb::scratch().unwrap();
    let sink = Arc::new(RecordingSink::default());
    let db = AcquireDb::open(base.db().clone(), base.clock().clone(), sink.clone());
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let settings_dir = db.path().parent().expect("scratch dir").join("settings");
    let settings = droppedneedle_acquire::test_support::scratch_settings(&settings_dir).unwrap();
    let journal = Arc::new(Journal::open(db.clone(), quiet_ticks(), settings.live()));
    let worker = idle_worker(&journal).await;
    let dispatch = DownloadDispatch::new(journal.clone(), Arc::new(UuidGenerator), settings.live());
    let now = now_f64();
    let past = now - 7_200.0;

    let capped_cases = [
        ("c-no-source", "rg-c-ns", "user", Reason::NoSource),
        (
            "c-nothing-allowed",
            "rg-c-na",
            "user",
            Reason::NothingAllowed,
        ),
        (
            "c-track-not-found",
            "rg-c-tnf",
            "user",
            Reason::TrackNotFound,
        ),
        (
            "c-releases-exhausted",
            "rg-c-re",
            "user",
            Reason::AlbumReleasesExhausted,
        ),
        ("c-wanted", "rg-c-w", "wanted", Reason::DownloadFailed),
    ];
    let transient_cases = [
        ("t-unanswered", "rg-t-su", Reason::SourceUnanswered),
        ("t-download-failed", "rg-t-df", Reason::DownloadFailed),
        ("t-weak-match", "rg-t-wm", Reason::WeakMatch),
    ];

    // Seed capped tasks at retry_count = 0 with linked user requests.
    journal
        .run("test.seed_capped_0", move |store| {
            for (id, group, origin, _) in capped_cases {
                let row = NewTask {
                    release_group_mbid: group.to_owned(),
                    origin: origin.to_owned(),
                    retry_count: 0,
                    ..task(id)
                };
                store.insert_task(&row, past - 60.0)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    db.write("test.seed_capped_0_reqs", move |tx| {
        for (id, group, _, _) in capped_cases {
            tx.execute(
                "INSERT INTO request_history \
                 (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, \
                  album_title, status, user_id, download_task_id, requested_at) \
                 VALUES (?1, ?1, 'album', 'user', 'artist', 'album', 'downloading', 'u-ada', ?2, 1)",
                [group, id],
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    journal
        .run("test.fail_capped_0", move |store| {
            for (id, _, _, reason) in capped_cases {
                store.transition_task(
                    id,
                    TaskStatus::Failed,
                    past,
                    Some(TaskOutcome::new(reason, "fail-0")),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

    assert!(
        sink.events.lock().unwrap().is_empty(),
        "retry_count = 0 must not emit RequestFailed before its single retry"
    );
    let (status, body) = send_to(worker.clone(), get("/api/v3/downloads/tasks", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (id, _, _, _) in capped_cases {
        let item = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}: {body}"));
        assert!(!item["next_retry_at"].is_null(), "{id}: retries once");
        assert_eq!(item["retry_max"], 1, "{id}: retry_max must be 1: {item}");
        let sched = dispatch.retry_schedule(id).await.unwrap().expect(id);
        assert_eq!(sched.max_attempts, 1, "{id}: schedule max_attempts");
    }

    // Backoff elapsed: worker spawns retry_count = 1 for every capped case, and
    // Wanted preserves its origin so a transient retry cannot start a storm.
    worker.run_once(1).await;
    let mut r1_ids = Vec::new();
    for (id, group, origin, reason) in capped_cases {
        let r1_id: String = db
            .db()
            .read("test.r1", move |conn| {
                Ok::<_, DbError>(conn.query_row(
                    "SELECT id FROM download_tasks WHERE release_group_mbid = ?1 AND retry_count = 1",
                    [group],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        let r1_task = journal.read_task(&r1_id).await.unwrap().unwrap();
        let expected_origin = if origin == "wanted" {
            "wanted"
        } else {
            "retry"
        };
        assert_eq!(
            r1_task.origin.as_str(),
            expected_origin,
            "{id}: successor origin"
        );
        r1_ids.push((r1_id, group, origin, reason));
    }

    // link_task / RETRY_HEAD must follow a preserved-Wanted retry successor
    // instead of linking back to the already-failed retry_count = 0 Wanted task.
    let request_store = droppedneedle_acquire::requests::sqlite::RequestStore::new(db.clone());
    assert!(
        request_store
            .link_task(
                droppedneedle_acquire::requests::models::RequestKind::Album,
                "rg-c-w",
                "c-wanted",
                None,
            )
            .await
            .unwrap()
            .is_some()
    );
    let linked_wanted_task: String = db
        .db()
        .read("test.linked_wanted_task", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT download_task_id FROM request_history WHERE musicbrainz_id_lower = 'rg-c-w'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        linked_wanted_task, r1_ids[4].0,
        "RETRY_HEAD must follow preserved-Wanted retry successor"
    );

    // Fail every retry_count = 1 capped task terminally: RequestFailed fires
    // immediately for all 5, queue shows null next_retry_at and retry_max 1,
    // and worker spawns zero retry_count = 2 successors.
    let r1_for_reqs = r1_ids.clone();
    db.write("test.relink_capped_1_reqs", move |tx| {
        for (r1_id, group, _, _) in r1_for_reqs {
            tx.execute(
                "UPDATE request_history SET download_task_id = ?1, status = 'downloading' \
                 WHERE musicbrainz_id_lower = ?2",
                [r1_id.as_str(), group],
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let r1_for_write = r1_ids.clone();
    journal
        .run("test.fail_capped_1", move |store| {
            for (r1_id, _, _, reason) in r1_for_write {
                store.transition_task(
                    &r1_id,
                    TaskStatus::Failed,
                    past,
                    Some(TaskOutcome::new(reason, "fail-1")),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

    let emitted: Vec<String> = sink
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.kind == NotificationEventKind::RequestFailed)
        .map(|e| e.dedupe_key.clone())
        .collect();
    assert_eq!(
        emitted.len(),
        capped_cases.len(),
        "terminal capped failures must notify immediately: {emitted:?}"
    );
    let (status, body) = send_to(worker.clone(), get("/api/v3/downloads/tasks", USER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (r1_id, _, _, _) in &r1_ids {
        let item = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == r1_id.as_str())
            .unwrap_or_else(|| panic!("missing {r1_id}: {body}"));
        assert!(
            item["next_retry_at"].is_null(),
            "{r1_id}: stopped at 1: {item}"
        );
        assert_eq!(item["retry_max"], 1, "{r1_id}: retry_max 1: {item}");
        assert!(
            dispatch.retry_schedule(r1_id).await.unwrap().is_none(),
            "{r1_id}: no retry schedule"
        );
    }

    worker.run_once(2).await;
    let r2_count: i64 = db
        .db()
        .read("test.r2_count", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT COUNT(*) FROM download_tasks WHERE retry_count >= 2",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(r2_count, 0, "capped tasks must never spawn retry_count = 2");

    // Transient failures (including WeakMatch) at retry_count = 1 still retry
    // up to 6 and do NOT notify at retry_count = 1.
    sink.events.lock().unwrap().clear();
    journal
        .run("test.seed_transient_1", move |store| {
            for (id, group, _) in transient_cases {
                let row = NewTask {
                    release_group_mbid: group.to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 1,
                    ..task(id)
                };
                store.insert_task(&row, past - 60.0)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    db.write("test.seed_transient_1_reqs", move |tx| {
        for (id, group, _) in transient_cases {
            tx.execute(
                "INSERT INTO request_history \
                 (musicbrainz_id_lower, musicbrainz_id, request_kind, origin, artist_name, \
                  album_title, status, user_id, download_task_id, requested_at) \
                 VALUES (?1, ?1, 'album', 'user', 'artist', 'album', 'downloading', 'u-ada', ?2, 1)",
                [group, id],
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    journal
        .run("test.fail_transient_1", move |store| {
            for (id, _, reason) in transient_cases {
                store.transition_task(
                    id,
                    TaskStatus::Failed,
                    past,
                    Some(TaskOutcome::new(reason, "transient-1")),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        sink.events.lock().unwrap().is_empty(),
        "transient retry_count = 1 failures must not emit RequestFailed"
    );
    let (_, body) = send_to(worker.clone(), get("/api/v3/downloads/tasks", USER)).await;
    for (id, _, _) in transient_cases {
        let item = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap();
        assert!(!item["next_retry_at"].is_null(), "{id}: keeps retrying");
        assert_eq!(item["retry_max"], 6, "{id}: full retry_max 6");
        assert_eq!(
            dispatch
                .retry_schedule(id)
                .await
                .unwrap()
                .unwrap()
                .max_attempts,
            6,
            "{id}: schedule max_attempts 6"
        );
    }

    // stop-all-retries stops only the 3 transient tasks, skipping stopped capped
    // and Wanted tasks (preserving the Wanted watch).
    db.write("test.seed_watch", |tx| {
        tx.execute(
            "INSERT INTO wanted_watches \
             (release_group_mbid_lower, release_group_mbid, artist_name, album_title, user_id, kind, state, created_at, next_check_at) \
             VALUES ('rg-c-w', 'rg-c-w', 'artist', 'album', 'u-ada', 'missing', 'watching', 1, 1)",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (status, stopped_body) = send_to(
        worker.clone(),
        post("/api/v3/downloads/stop-all-retries", USER),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped_body}");
    assert_eq!(
        stopped_body["stopped"], 3,
        "only transient tasks should be stopped: {stopped_body}"
    );
    let watch_state: String = db
        .db()
        .read("test.watch_state", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT state FROM wanted_watches WHERE release_group_mbid_lower = 'rg-c-w'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(watch_state, "watching", "Wanted watch must stay watching");

    // Re-seed one transient task with past completed_at and prove worker spawns retry_count = 2.
    journal
        .run("test.seed_transient_spawn", move |store| {
            let row = NewTask {
                release_group_mbid: "rg-t-spawn".to_owned(),
                origin: "retry".to_owned(),
                retry_count: 1,
                ..task("t-spawn-1")
            };
            store.insert_task(&row, past - 60.0)?;
            store.transition_task(
                "t-spawn-1",
                TaskStatus::Failed,
                past,
                Some(TaskOutcome::new(Reason::WeakMatch, "weak")),
            )
        })
        .await
        .unwrap();
    worker.run_once(3).await;
    let t_r2: i64 = db
        .db()
        .read("test.t_r2", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT COUNT(*) FROM download_tasks WHERE release_group_mbid = 'rg-t-spawn' AND retry_count = 2",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(t_r2, 1, "WeakMatch must continue past retry_count = 1");

    // Manual retry and retry-all-failed both still retry stopped capped tasks.
    let (manual_status, _) = send_to(
        worker.clone(),
        post(
            &format!("/api/v3/downloads/tasks/{}/retry", r1_ids[0].0),
            USER,
        ),
    )
    .await;
    assert_eq!(manual_status, StatusCode::OK);
    // Clear hides stopped capped tasks (the 4 remaining capped r1 tasks + stopped transient tasks, not active retry task).
    let (clear_status, clear_body) =
        send_to(worker.clone(), post("/api/v3/downloads/clear", USER)).await;
    assert_eq!(clear_status, StatusCode::OK, "{clear_body}");
    let wanted_r1_id = r1_ids[4].0.clone();
    let cleared_wanted: Option<i64> = db
        .db()
        .read("test.cleared_wanted", move |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT cleared_at FROM download_tasks WHERE id = ?1",
                [wanted_r1_id.as_str()],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        cleared_wanted.is_some(),
        "Clear must hide stopped capped Wanted task"
    );

    // Seed an uncleared stopped capped task for retry-all-failed, plus settle_pass tasks.
    // Give each settle_pass task its own held album so none is superseded by another row.
    db.write("test.seed_lib_settled", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar-s', 'A', 'a', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, album_artist_name, grouping_source, created_at, updated_at)
               VALUES ('al-s1', 'r1', 'g1', 'T1', 't1', 'ar-s', 'A', 'automatic', 0, 0),
                      ('al-s2', 'r1', 'g2', 'T2', 't2', 'ar-s', 'A', 'automatic', 0, 0),
                      ('al-s3', 'r1', 'g3', 'T3', 't3', 'ar-s', 'A', 'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, bit_rate, ingest_source,
               imported_at, membership_source, availability)
               VALUES ('tr-s1', 'al-s1', 'r1', 's1.mp3', 's1.mp3', 'hs1', 1, 0, 's', 'T1', 't1', 'T1', 't1',
                 'mp3', 320, 'scan', 0, 'automatic', 'indexed'),
                      ('tr-s2', 'al-s2', 'r1', 's2.mp3', 's2.mp3', 'hs2', 1, 0, 's', 'T2', 't2', 'T2', 't2',
                 'mp3', 320, 'scan', 0, 'automatic', 'indexed'),
                      ('tr-s3', 'al-s3', 'r1', 's3.mp3', 's3.mp3', 'hs3', 1, 0, 's', 'T3', 't3', 'T3', 't3',
                 'mp3', 320, 'scan', 0, 'automatic', 'indexed');
             INSERT INTO local_album_external_identities
               (local_album_id, release_group_mbid, decision_source, selected_at)
               VALUES ('al-s1', 'rg-settle-cap', 'automatic', 0),
                      ('al-s2', 'rg-settle-wanted', 'automatic', 0),
                      ('al-s3', 'rg-keep-transient', 'automatic', 0);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    journal
        .run("test.seed_bulk_and_settle", move |store| {
            for (id, group, origin, reason, at) in [
                ("bulk-cap", "rg-bulk-cap", "user", Reason::NoSource, past),
                (
                    "settle-cap",
                    "rg-settle-cap",
                    "user",
                    Reason::NoSource,
                    past,
                ),
                (
                    "settle-wanted",
                    "rg-settle-wanted",
                    "wanted",
                    Reason::DownloadFailed,
                    past,
                ),
                (
                    "keep-transient",
                    "rg-keep-transient",
                    "user",
                    Reason::SourceUnanswered,
                    now,
                ),
            ] {
                let row = NewTask {
                    release_group_mbid: group.to_owned(),
                    origin: origin.to_owned(),
                    retry_count: 1,
                    ..task(id)
                };
                store.insert_task(&row, at - 60.0)?;
                store.transition_task(
                    id,
                    TaskStatus::Failed,
                    at,
                    Some(TaskOutcome::new(reason, "done")),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

    worker.run_once(120).await;
    assert_eq!(
        journal
            .read_task("settle-cap")
            .await
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Cancelled,
        "settle_pass must settle stopped capped album task"
    );
    assert_eq!(
        journal
            .read_task("settle-wanted")
            .await
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Cancelled,
        "settle_pass must settle stopped Wanted album task"
    );
    assert_eq!(
        journal
            .read_task("keep-transient")
            .await
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Failed,
        "settle_pass must leave active transient retry task alone"
    );

    let (bulk_status, bulk_body) = send_to(
        worker.clone(),
        post("/api/v3/downloads/retry-all-failed", USER),
    )
    .await;
    assert_eq!(bulk_status, StatusCode::OK, "{bulk_body}");
    assert_eq!(
        bulk_body["retried"], 1,
        "retry-all-failed must retry bulk-cap only: {bulk_body}"
    );

    // Separate idle DB with only a stopped capped task and a deleted library
    // root: work_pass returns Next::Continue (no 30s ACTIVE_WORKER_INTERVAL
    // spin) and skips check_library() (leaving library_wait() as None).
    let idle_db = AcquireDb::scratch().unwrap();
    idle_db.add_user("u-ada", "Ada", "user").await.unwrap();
    let idle_dir = idle_db.path().parent().expect("scratch dir").to_path_buf();
    let idle_platform = crate::common::TestPlatform::on(idle_db.db(), &idle_dir)
        .build()
        .await;
    let (idle_library, _) = crate::common::library::library_at(&idle_platform);
    let idle_library_folder = idle_dir.join("music-capped-idle-test");
    std::fs::create_dir_all(&idle_library_folder).expect("create library folder");
    idle_library
        .scans
        .add_root(
            Some("music".to_owned()),
            idle_library_folder.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .expect("add library root");
    let idle_journal = Arc::new(Journal::new(idle_db, quiet_ticks()));
    idle_journal
        .run("test.seed_idle_capped", move |store| {
            let row = NewTask {
                release_group_mbid: "rg-idle-cap".to_owned(),
                origin: "user".to_owned(),
                retry_count: 1,
                ..task("idle-cap")
            };
            store.insert_task(&row, past - 60.0)?;
            store.transition_task(
                "idle-cap",
                TaskStatus::Failed,
                past,
                Some(TaskOutcome::new(Reason::NoSource, "absent")),
            )
        })
        .await
        .unwrap();
    let quiet_worker = crate::common::acquire::worker_with_newznab(
        &idle_platform,
        idle_journal.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        &idle_platform.settings,
        &idle_dir,
    )
    .await;
    assert_eq!(
        quiet_worker.landing().library().import_folder(),
        Some(idle_library_folder.clone())
    );
    std::fs::remove_dir_all(&idle_library_folder).expect("remove library folder");
    assert!(!idle_library_folder.exists());
    assert_eq!(
        quiet_worker.work_pass_next(false, false).await,
        droppedneedle_kernel::jobs::Next::Continue,
        "stopped capped task must not trigger 30s active worker spin"
    );
    assert!(
        quiet_worker.library_wait().is_none(),
        "stopped capped task must not trigger an idle library probe"
    );
}
