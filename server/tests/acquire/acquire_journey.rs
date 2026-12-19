//! Acquire journeys through the whole app: request, approve, land, then
//! follow toggle, approval, armed follow; who an album lands for; a request
//! held until a source is added.
//! The app starts with no download client, so the worker holds the queue
//! and the first journey simulates landing through the journal.

use std::{path::Path, sync::Arc, time::Duration};

use axum::http::StatusCode;
use serde_json::{Value, json};

use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::queue_rows::{RetryStop, Viewer};
use droppedneedle_acquire::downloads::state::TaskStatus;
use droppedneedle_acquire::downloads::store::{NewTask, TaskDetails};
use droppedneedle_acquire::search_jobs::store::{
    JobPayload, JobStatus, JobStore, NewJob, PickedTask,
};

use crate::common::TestApp;

const RG_MBID: &str = "123e4567-e89b-12d3-a456-426614174000";
const ARTIST_MBID: &str = "223e4567-e89b-12d3-a456-426614174001";

/// Each person's place for `album` in their library, as `user state`.
fn libraries_holding(db_path: &Path, album: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(db_path).expect("library opens");
    crate::common::library::libraries_holding(&conn, album)
}

/// Now, in epoch seconds, as the server's own writes stamp it.
fn now_s() -> f64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .expect("after 1970")
        .as_secs_f64()
}

/// Download `task` settles as `status`, as the worker settles it.
async fn settle(journal: Arc<Journal>, task: String, status: TaskStatus) {
    journal
        .run("test.settle", move |store| {
            store.transition_task(&task, status, now_s(), None)
        })
        .await
        .expect("task settles");
}

/// One album, and one of its files placed by download `task`.
fn placed(album: &str, track: &str, task: &str) -> String {
    format!(
        "INSERT OR IGNORE INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) VALUES ('{album}', 'r', \
         '{album}', 'Blue Lines', 'blue lines', '00000000-0000-4000-8000-000000000002', \
         'automatic', 1, 1); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, ingest_source, imported_at, \
         membership_source, download_task_id) VALUES ('{track}', '{album}', 'r', '/m/{track}', \
         '{track}', '{track}', 1, 1, '1:1', 'T', 't', 'Blue Lines', 'blue lines', 'flac', \
         'download', 1, 'automatic', '{task}');"
    )
}

/// `(task id, status)` rows in the scratch download journal.
fn journal_tasks(db_path: &Path) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(db_path).expect("journal opens");
    let mut stmt = conn
        .prepare("SELECT id, status FROM download_tasks ORDER BY created_at")
        .expect("tasks query prepares");
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("tasks query runs")
        .collect::<Result<Vec<_>, _>>()
        .expect("task rows read")
}

// ---------------------------------------------------------------------------
// Journey 1, on one app: a user requests an album, an admin approves, the
// download lands. The scan picks the files up later: the journey asserts the
// staged state (journal row completed, ask imported), and the libraries the
// files it placed land in (seeded as placed). Then
// the follow toggle, the approval queue and the armed follow: the
// collections legs and the requests mutations share one approval store
// through the wiring bridges.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acquire_request_and_follow_approvals() {
    let app = TestApp::start("request").await;
    let admin = app.login_admin().await;
    let molly = app.login_user("Molly").await;
    let (molly, molly_id) = (molly.authorization, molly.user_id);
    let db_path = app.config.library_db_path.clone();
    let (status, body) = app
        .call(
            "PATCH",
            "/api/v3/me",
            &[("authorization", molly.as_str())],
            Some(json!({"display_name": "M. Profile"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Molly asks; a plain user needs approval.
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/requests/albums",
            &[("authorization", molly.as_str())],
            Some(json!({
                "musicbrainz_id": RG_MBID,
                "artist": "Massive Attack",
                "album": "Blue Lines",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["status"], "awaiting_approval");

    // The request carries the name the session gate read with her token:
    // her login as she typed it, not the lowercase login or her profile
    // name.
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/requests/approvals",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["requested_by_name"], "Molly", "{body}");

    // The admin approves: one queued download task lands in the journal.
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/requests/approvals/{RG_MBID}/approve"),
            &[("authorization", admin.as_str())],
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    let tasks = journal_tasks(&db_path);
    assert_eq!(tasks.len(), 1, "approval dispatches one task");
    let (task_id, status_text) = &tasks[0];
    assert_eq!(status_text, "queued");
    assert_eq!(task_id.len(), 32, "task ids are 32 hex chars");

    // Two more people ask while it downloads: Nina, and Rita, whose
    // library is her own and whose adds wait for an admin, as Molly's do.
    let nina = app.login_user("Nina").await;
    let rita = app.login_user("Rita").await;
    let gus = app.login_user("Gus").await;
    app.seed(format!(
        "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 \
         WHERE id IN ('{molly_id}', '{}', '{}')",
        rita.user_id, gus.user_id
    ))
    .await;
    for who in [&nina.authorization, &rita.authorization] {
        let (status, body) = app
            .call(
                "POST",
                "/api/v3/requests/albums",
                &[("authorization", who.as_str())],
                Some(json!({
                    "musicbrainz_id": RG_MBID,
                    "artist": "Massive Attack",
                    "album": "Blue Lines",
                })),
            )
            .await;
        assert_eq!(body["success"], true, "{status} {body}");
    }

    // The worker lands part of the download (simulated through the
    // journal: the loop settles the task the same way). The requests
    // follow in the same write, and the album the file went to lands in
    // the askers' libraries: Molly's approved ask and Nina's whole library
    // as theirs, Rita's unapproved ask as an ask. Nina had removed the
    // album before she asked for it, so her ask brings it back.
    let journal = app.state().acquire.journal.clone();
    let land = |task: String, status: TaskStatus| settle(journal.clone(), task, status);
    app.seed(format!(
        "{} INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('{}', 'alb-landed', 'removed', 1);",
        placed("alb-landed", "trk-1", task_id),
        nina.user_id
    ))
    .await;
    land(task_id.clone(), TaskStatus::Partial).await;
    let mut held = vec![
        format!("{molly_id} added"),
        format!("{} added", nina.user_id),
        format!("{} asked", rita.user_id),
    ];
    held.sort();
    assert_eq!(libraries_holding(&db_path, "alb-landed"), held);

    // Molly takes the album out of her library just after her ask. The
    // retry that finishes it lands for the same people, and her removal
    // stands. Gus, restricted like Rita, asks plainly, then under a
    // standing grant, then plainly again: the grant stands, so his ask
    // needs no admin.
    app.seed(format!(
        "UPDATE library_user_albums SET state = 'removed', changed_at = (SELECT \
         requested_at + 1 FROM request_history_requesters WHERE user_id = '{molly_id}') \
         WHERE user_id = '{molly_id}'"
    ))
    .await;
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/downloads/tasks/{task_id}/retry"),
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let retried = body["task_id"].as_str().expect("retry task").to_owned();
    let ask_plainly = || async {
        let (status, body) = app
            .call(
                "POST",
                "/api/v3/requests/albums",
                &[("authorization", gus.authorization.as_str())],
                Some(json!({
                    "musicbrainz_id": RG_MBID,
                    "artist": "Massive Attack",
                    "album": "Blue Lines",
                })),
            )
            .await;
        assert_eq!(body["success"], true, "{status} {body}");
    };
    ask_plainly().await;
    let granted = droppedneedle_acquire::requests::service::RequestsService::new(
        &app.state().acquire.requests,
    )
    .request_album_granted(
        &droppedneedle_auth::Principal::acting_for(
            gus.user_id.as_str(),
            droppedneedle_auth::Role::User,
            droppedneedle_auth::LibrarySetting::from_stored(
                droppedneedle_auth::LibraryMode::Own,
                true,
            ),
            None,
        ),
        &serde_json::from_value(json!({
            "musicbrainz_id": RG_MBID,
            "artist": "Massive Attack",
            "album": "Blue Lines",
        }))
        .expect("intake"),
    )
    .await
    .expect("granted join");
    assert!(granted.success, "{}", granted.message);
    ask_plainly().await;
    app.seed(placed("alb-landed", "trk-2", &retried)).await;
    land(retried.clone(), TaskStatus::Completed).await;
    held = vec![
        format!("{molly_id} removed"),
        format!("{} added", gus.user_id),
        format!("{} added", nina.user_id),
        format!("{} asked", rita.user_id),
    ];
    held.sort();
    assert_eq!(libraries_holding(&db_path, "alb-landed"), held);

    // Molly's history shows the ask imported.
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/requests/history",
            &[("authorization", molly.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("history items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "imported");
    assert_eq!(items[0]["task_id"], Value::String(retried));

    // Molly follows, then asks for auto-download (pending for a plain user).
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/artists/{ARTIST_MBID}/follow"),
            &[("authorization", molly.as_str())],
            Some(json!({"followed": true, "artist_name": "Massive Attack"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/artists/{ARTIST_MBID}/auto-download"),
            &[("authorization", molly.as_str())],
            Some(json!({"enabled": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["auto_download_state"], "pending");

    // The collections read leg shows the ask from the shared store.
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/requests/auto-download-approvals",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1);
    assert_eq!(body["items"][0]["user_id"], molly_id);

    // The admin approves through the requests mutation; the follow arms.
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/requests/auto-download-approvals/{molly_id}/{ARTIST_MBID}/approve"),
            &[("authorization", admin.as_str())],
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/artists/{ARTIST_MBID}/follow-status"),
            &[("authorization", molly.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["auto_download_state"], "approved");

    // Revoking flips the intent off and the verdict shows.
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/requests/auto-download-approvals/{molly_id}/{ARTIST_MBID}/revoke"),
            &[("authorization", admin.as_str())],
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = app
        .call(
            "GET",
            &format!("/api/v3/artists/{ARTIST_MBID}/follow-status"),
            &[("authorization", molly.as_str())],
            None,
        )
        .await;
    assert_eq!(
        (
            body["auto_download"].as_bool(),
            body["auto_download_state"].as_str()
        ),
        (Some(false), Some("revoked"))
    );
    app.stop().await;
}

// ---------------------------------------------------------------------------
// Who an album lands for, on one app: search picks, requests, retries,
// cancels, watches and songs, each settled through the journal as the worker
// does. Nina sees the whole library. Rita and Gus keep their own, and their
// adds wait for an admin. Tess is trusted.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_album_lands_for_whoever_waits_for_it() {
    let app = TestApp::start("waits").await;
    let admin = app.login_admin().await;
    let db_path = app.config.library_db_path.clone();
    let nina = app.login_user("Nina").await;
    let rita = app.login_user("Rita").await;
    let gus = app.login_user("Gus").await;
    let tess = app.login_user("Tess").await;
    let (nina_token, nina) = (&nina.authorization, &nina.user_id);
    let (rita_token, rita) = (&rita.authorization, &rita.user_id);
    let (gus_token, gus) = (&gus.authorization, &gus.user_id);
    let (tess_token, tess) = (&tess.authorization, &tess.user_id);
    app.seed(format!(
        "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 \
         WHERE id IN ('{rita}', '{gus}'); \
         UPDATE auth_users SET role = 'trusted' WHERE id = '{tess}';"
    ))
    .await;
    let journal = app.state().acquire.journal.clone();
    let land = |task: String, status: TaskStatus| settle(journal.clone(), task, status);

    // A search pick lands for whoever picked: the half its first try
    // placed, and the rest, which an automatic retry puts on another album
    // row. Rita's own is an ask that waits for an admin. An admin's pick
    // for her lands as hers, and so does one that names no album. An
    // upgrade lands for nobody.
    let store = JobStore::new(app.state().acquire.db.clone());
    let pick = |who: &str, group: &str, approved: bool| {
        let (store, who, group) = (store.clone(), who.to_owned(), group.to_owned());
        async move {
            // Sorts before the id of any retry.
            let id = format!("-pick-{group}-{who}");
            let job = NewJob {
                id: format!("job{id}"),
                user_id: who.clone(),
                artist_name: "A".to_owned(),
                album_title: "B".to_owned(),
                year: None,
                release_group_mbid: (!group.is_empty()).then(|| group.clone()),
                release_mbid: None,
            };
            let job_id = job.id.clone();
            store.insert(job).await.expect("job inserts");
            store
                .finish(&job_id, JobStatus::Completed, JobPayload::default(), None)
                .await
                .expect("job finishes");
            let picker = Viewer {
                user_id: if approved { "an-admin" } else { &who }.to_owned(),
                admin: approved,
            };
            let picked = PickedTask {
                task: NewTask {
                    id: id.clone(),
                    user_id: who,
                    artist_name: "A".to_owned(),
                    album_title: "B".to_owned(),
                    release_group_mbid: group,
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                details: TaskDetails::default(),
                preferred_release: None,
                source: "soulseek".to_owned(),
                username: Some("peer".to_owned()),
                candidate_index: 0,
                quality_waived: false,
                picker,
                searched_at: now_s(),
            };
            store.pick(&job_id, picked).await.unwrap().unwrap()
        }
    };
    // The failed download's automatic retry, as the worker starts it.
    let retry = |from: &str| {
        let (journal, from) = (journal.clone(), from.to_owned());
        async move {
            let to = format!("retry-of{from}");
            let id = to.clone();
            journal
                .run("test.retry", move |store| {
                    let source = store.get_task(&from)?.expect("failed download");
                    let next = NewTask {
                        id: to,
                        user_id: source.user_id.clone(),
                        artist_name: source.artist_name.clone(),
                        album_title: source.album_title.clone(),
                        release_group_mbid: source.release_group_mbid.clone(),
                        origin: "retry".to_owned(),
                        retry_count: 1,
                    };
                    store.spawn_successor(&source, &next, now_s(), false)
                })
                .await
                .expect("retry starts");
            id
        }
    };
    let press_retry = |task: String, who: &str| {
        let (app, who) = (&app, who.to_owned());
        async move {
            let (status, body) = app
                .call(
                    "POST",
                    &format!("/api/v3/downloads/tasks/{task}/retry"),
                    &[("authorization", who.as_str())],
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["task_id"].as_str().expect("retry task").to_owned()
        }
    };
    let waiting = || -> Vec<String> {
        let conn = rusqlite::Connection::open(&db_path).expect("library opens");
        let mut rows = conn
            .prepare(
                "SELECT user_id || ' ' || request_key FROM acquire_album_waits \
                 ORDER BY 1",
            )
            .expect("waits prepare");
        rows.query_map([], |row| row.get(0))
            .expect("waits read")
            .collect::<Result<_, _>>()
            .expect("waits decode")
    };

    app.seed(format!(
        "INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, \
         album_title, status, origin, retry_count, created_at, updated_at) VALUES \
         ('task-upgrade', '{nina}', 'rg-up', 'A', 'B', 'downloading', 'upgrade', 0, 1, 1); {}",
        placed("alb-upgraded", "trk-up", "task-upgrade"),
    ))
    .await;
    land("task-upgrade".to_owned(), TaskStatus::Completed).await;
    assert!(libraries_holding(&db_path, "alb-upgraded").is_empty());

    for (group, approved, state) in [
        ("rg-pick", false, "asked"),
        ("RG-Admin", true, "added"),
        ("", true, "added"),
    ] {
        let album = format!("alb-picked-{group}");
        let picked = pick(rita, group, approved).await;
        let part = format!("{album}-part");
        app.seed(placed(&part, &format!("trk-{part}"), &picked))
            .await;
        land(picked.clone(), TaskStatus::Partial).await;
        assert_eq!(waiting().len(), 1, "{group:?}: she waits for the rest");
        let retried = retry(&picked).await;
        app.seed(placed(&album, &format!("trk-{album}"), &retried))
            .await;
        land(retried, TaskStatus::Completed).await;
        for album in [part, album] {
            assert_eq!(
                libraries_holding(&db_path, &album),
                [format!("{rita} {state}")],
                "{group:?} on {album}"
            );
        }
        assert!(waiting().is_empty(), "{group:?}: the wait ended");
    }

    // Requests go through the routes, as `who`; `download_of` is what their
    // request follows.
    let call = |method: &'static str, path: String, who: &str, body: Option<Value>| {
        let (app, who) = (&app, who.to_owned());
        async move {
            let (status, body) = app
                .call(method, &path, &[("authorization", who.as_str())], body)
                .await;
            assert!(status.is_success(), "{method} {path}: {status} {body}");
            body
        }
    };
    let ask = |who: &str, group: &str| {
        let body = json!({"musicbrainz_id": group, "artist": "A", "album": "B"});
        call(
            "POST",
            "/api/v3/requests/albums".to_owned(),
            who,
            Some(body),
        )
    };
    let approve = |group: &str| {
        let path = format!("/api/v3/requests/approvals/{group}/approve");
        call("POST", path, &admin, Some(json!({})))
    };
    let cancel_request = |group: &str| {
        let path = format!("/api/v3/requests/active/{group}");
        call("DELETE", path, &admin, None)
    };
    let stop = |who: &str, task: &str| {
        let path = format!("/api/v3/downloads/tasks/{task}/cancel");
        call("POST", path, who, None)
    };
    // Nina takes the album out between her failed pick and its retry: her
    // removal is the newer word. So it is after she stops that retry and an
    // admin presses Retry on it: the retry's own time is not her ask.
    for (group, admin_retries) in [("rg-left", false), ("rg-left-again", true)] {
        let album = format!("alb-{group}");
        let picked = pick(nina, group, false).await;
        land(picked.clone(), TaskStatus::Failed).await;
        app.seed(format!(
            "{} INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             SELECT user_id, '{album}', 'removed', asked_at + 1 FROM acquire_album_waits \
             WHERE request_key = '{group}';",
            placed(&album, &format!("trk-{group}-1"), "task-other"),
        ))
        .await;
        let mut finished = retry(&picked).await;
        if admin_retries {
            stop(nina_token, &finished).await;
            app.seed(format!(
                "UPDATE download_tasks SET created_at = created_at + 1 WHERE id = '{finished}'"
            ))
            .await;
            finished = press_retry(finished, &admin).await;
        }
        app.seed(placed(&album, &format!("trk-{group}-2"), &finished))
            .await;
        land(finished, TaskStatus::Completed).await;
        assert_eq!(
            libraries_holding(&db_path, &album),
            [format!("{nina} removed")],
            "an admin retries: {admin_retries}"
        );
    }
    let download_of = |key: &str| -> String {
        rusqlite::Connection::open(&db_path)
            .expect("library opens")
            .query_row(
                "SELECT download_task_id FROM request_history WHERE musicbrainz_id_lower = ?1",
                [key],
                |row| row.get(0),
            )
            .expect("the request's download")
    };
    let group = |n: u32| format!("523e4567-e89b-12d3-a456-{n:012}");
    // The library's copy of `group`, with a song download `by` placed.
    let copy = |group: &str, by: &str| {
        format!(
            "{} INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) \
             VALUES ('alb-{group}', 'musicbrainz', '{group}', 'automatic', 1);",
            placed(&format!("alb-{group}"), &format!("trk-{group}"), by),
        )
    };
    let holding = |group: &str| libraries_holding(&db_path, &format!("alb-{group}"));
    let sorted = |mut rows: Vec<String>| {
        rows.sort();
        rows
    };

    // Gus's approved request fails. However the album comes after that, he
    // gets it: by Nina's pick; by her own request, which replaces his and
    // places nothing, as the library already held every song; or his
    // retries stop because the library holds it, also for a stopped download
    // while an upgrade runs, which may place nothing.
    for (n, how) in ["pick", "request", "in library", "upgrade"]
        .into_iter()
        .enumerate()
    {
        let group = group(u32::try_from(n).expect("few cases"));
        ask(gus_token, &group).await;
        approve(&group).await;
        let failed = download_of(&group);
        land(failed.clone(), TaskStatus::Failed).await;
        let mut got = vec![format!("{gus} added")];
        let stop_why = match how {
            "pick" => {
                let picked = pick(nina, &group, false).await;
                app.seed(copy(&group, &picked)).await;
                land(picked, TaskStatus::Completed).await;
                got.push(format!("{nina} added"));
                None
            }
            "request" => {
                ask(nina_token, &group).await;
                approve(&group).await;
                app.seed(copy(&group, "task-other")).await;
                land(download_of(&group), TaskStatus::Completed).await;
                got.push(format!("{nina} added"));
                None
            }
            "in library" => Some(RetryStop::InLibrary),
            _ => Some(RetryStop::Downloading("task-upgrade".to_owned())),
        };
        if let Some(why) = stop_why {
            let stopped = how == "upgrade";
            app.seed(format!(
                "{} UPDATE download_tasks SET status = 'cancelled' \
                 WHERE id = '{failed}' AND {stopped};",
                copy(&group, "task-other")
            ))
            .await;
            journal
                .run("test.stop", move |store| {
                    let task = store.get_task(&failed)?.expect("failed download");
                    store.stop_retries(&task, &why, now_s())
                })
                .await
                .expect("retries stop");
        }
        assert_eq!(holding(&group), sorted(got), "{how}");
        assert!(waiting().is_empty(), "{how}");
    }

    // Gus and Rita are on one request. An admin cancels it, or stops its
    // download: nobody waits any more.
    for (n, on_downloads) in [(10, false), (11, true)] {
        let group = group(n);
        ask(gus_token, &group).await;
        ask(rita_token, &group).await;
        approve(&group).await;
        assert_eq!(waiting().len(), 2);
        if on_downloads {
            stop(&admin, &download_of(&group)).await;
        } else {
            cancel_request(&group).await;
        }
        assert!(waiting().is_empty(), "on downloads: {on_downloads}");
    }

    // Gus's request follows Nina's pick. An admin cancelling his request
    // ends his wait and not hers; she stopping her pick ends both. Her
    // Retry is for both again, his approval gone with the cancel.
    for (n, she_stops) in [(20, false), (21, true)] {
        let group = group(n);
        let picked = pick(nina, &group, false).await;
        ask(gus_token, &group).await;
        approve(&group).await;
        assert_eq!(download_of(&group), picked);
        if she_stops {
            stop(nina_token, &picked).await;
            assert!(waiting().is_empty());
        } else {
            cancel_request(&group).await;
            assert_eq!(waiting(), [format!("{nina} {group}")]);
        }
        let retried = press_retry(picked, nina_token).await;
        app.seed(copy(&group, &retried)).await;
        land(retried, TaskStatus::Completed).await;
        assert_eq!(
            holding(&group),
            sorted(vec![format!("{gus} asked"), format!("{nina} added")]),
            "she stops: {she_stops}"
        );
    }

    // An admin cancels Rita's request. Trusted Tess, who is on it too,
    // retries it: it downloads, and for Rita it is still an ask. An
    // admin's Retry approves it, and is no ask of the admin's own.
    for (n, who, state) in [(30, tess_token, "asked"), (31, &admin, "added")] {
        let group = group(n);
        ask(rita_token, &group).await;
        ask(tess_token, &group).await;
        cancel_request(&group).await;
        let path = format!("/api/v3/requests/retry/{group}");
        call("POST", path, who, None).await;
        let retried = download_of(&group);
        app.seed(copy(&group, &retried)).await;
        land(retried, TaskStatus::Completed).await;
        assert_eq!(
            holding(&group),
            sorted(vec![format!("{rita} {state}"), format!("{tess} added")])
        );
    }

    // A song lands for whoever asked for it.
    let song = group(40);
    let body = json!({"recording_mbid": song, "artist_name": "A", "track_title": "T"});
    let path = "/api/v3/requests/tracks".to_owned();
    call("POST", path, tess_token, Some(body)).await;
    assert_eq!(waiting(), [format!("{tess} track:{song}")]);
    let download = download_of(&format!("track:{song}"));
    app.seed(placed("alb-song", "trk-song", &download)).await;
    land(download, TaskStatus::Completed).await;
    assert_eq!(
        libraries_holding(&db_path, "alb-song"),
        [format!("{tess} added")]
    );

    // An admin's Retry on one stopped pick approves it. On an upgrade it
    // asks for nobody, and "Retry all failed" approves nothing.
    app.seed(format!(
        "INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, \
         album_title, status, origin, retry_count, created_at, updated_at) VALUES \
         ('task-upgrade-2', '{nina}', 'rg-up', 'A', 'B', 'failed', 'upgrade', 9, 1, 1);"
    ))
    .await;
    let stopped = pick(rita, "rg-stopped", false).await;
    stop(rita_token, &stopped).await;
    let pressed = press_retry(stopped, &admin).await;
    press_retry("task-upgrade-2".to_owned(), &admin).await;
    app.seed(placed("alb-stopped", "trk-stopped", &pressed))
        .await;
    land(pressed, TaskStatus::Completed).await;
    assert_eq!(
        libraries_holding(&db_path, "alb-stopped"),
        [format!("{rita} added")]
    );
    assert!(waiting().is_empty(), "nobody waits for anything any more");

    // Gus's request fails and he retries it, so a new download runs. The
    // old one still shows as failed, and the Wanted list still has the
    // album: stopping both is tidying up, not leaving his request.
    let watch = |who: &str, group: &str, state: &str| {
        format!(
            "INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, \
             user_id, artist_name, album_title, kind, state, created_at, next_check_at) \
             VALUES ('{group}', '{group}', '{who}', 'A', 'B', 'missing', '{state}', 1, \
             4102444800000);"
        )
    };
    let on_watch = |method: &'static str, who: &str, group: &str, action: &str| {
        let path = format!("/api/v3/requests/wanted/{group}{action}");
        call(method, path, who, None)
    };
    let tidied = group(50);
    ask(gus_token, &tidied).await;
    approve(&tidied).await;
    let failed = download_of(&tidied);
    land(failed.clone(), TaskStatus::Failed).await;
    app.seed(watch(gus, &tidied, "watching")).await;
    let path = format!("/api/v3/requests/retry/{tidied}");
    call("POST", path, gus_token, None).await;
    let running = download_of(&tidied);
    assert_ne!(running, failed);
    let his = [format!("{gus} {tidied}")];
    stop(gus_token, &failed).await;
    assert_eq!(waiting(), his, "his request runs on");
    on_watch("POST", gus_token, &tidied, "/stop").await;
    assert_eq!(waiting(), his);
    on_watch("DELETE", gus_token, &tidied, "").await;
    app.seed(copy(&tidied, &running)).await;
    land(running, TaskStatus::Completed).await;
    assert_eq!(holding(&tidied), [format!("{gus} added")]);

    // Nina watches the album Gus asked for. An admin cancelling his request
    // stops her watch, and clearing the finished ones is her word on it. A
    // stopped watch beside a request of hers that runs changes nothing.
    let (cleared, asked) = (group(51), group(52));
    ask(gus_token, &cleared).await;
    app.seed(watch(nina, &cleared, "watching")).await;
    on_watch("POST", nina_token, &cleared, "/resume").await;
    cancel_request(&cleared).await;
    assert_eq!(waiting(), [format!("{nina} {cleared}")]);
    ask(nina_token, &asked).await;
    app.seed(watch(nina, &asked, "stopped")).await;
    let path = "/api/v3/requests/wanted/clear-finished".to_owned();
    call("POST", path, nina_token, None).await;
    assert_eq!(waiting(), [format!("{nina} {asked}")]);
    cancel_request(&asked).await;
    ask(tess_token, &cleared).await;
    let download = download_of(&cleared);
    app.seed(copy(&cleared, &download)).await;
    land(download, TaskStatus::Completed).await;
    assert_eq!(holding(&cleared), [format!("{tess} added")]);

    // Gus and Rita's request is cancelled. Resuming its watch starts it
    // again, so both wait again; a rejected one does not start again. When
    // Gus cancelled it himself, an admin's resume brings back only Rita: he
    // comes back by his own press.
    for (n, how) in [(53, "cancel"), (54, "reject"), (55, "his cancel")] {
        let group = group(n);
        ask(gus_token, &group).await;
        ask(rita_token, &group).await;
        app.seed(watch(gus, &group, "watching")).await;
        match how {
            "reject" => {
                let path = format!("/api/v3/requests/approvals/{group}/reject");
                call("POST", path, &admin, Some(json!({}))).await;
            }
            "his cancel" => {
                let path = format!("/api/v3/requests/active/{group}");
                call("DELETE", path, gus_token, None).await;
            }
            _ => {
                cancel_request(&group).await;
            }
        }
        assert!(waiting().is_empty(), "{how}");
        let (his, hers) = (format!("{gus} {group}"), format!("{rita} {group}"));
        if how == "his cancel" {
            on_watch("POST", &admin, &group, "/resume").await;
            assert_eq!(waiting(), std::slice::from_ref(&hers), "{how}");
        }
        on_watch("POST", gus_token, &group, "/resume").await;
        let again = match how {
            "reject" => vec![his],
            _ => sorted(vec![his, hers]),
        };
        assert_eq!(waiting(), again, "{how}");
        app.seed("DELETE FROM acquire_album_waits; DELETE FROM wanted_watches;".to_owned())
            .await;
    }

    // Gus and Rita's request fails, so both still wait. Gus hiding it from
    // his list is his word on it; an admin clearing it ends everyone's.
    let hidden = group(56);
    ask(gus_token, &hidden).await;
    ask(rita_token, &hidden).await;
    approve(&hidden).await;
    land(download_of(&hidden), TaskStatus::Failed).await;
    let path = format!("/api/v3/requests/history/{hidden}");
    call("DELETE", path.clone(), gus_token, None).await;
    assert_eq!(waiting(), [format!("{rita} {hidden}")]);
    call("DELETE", path, &admin, None).await;
    assert!(waiting().is_empty(), "the row and its waits are gone");

    // Picking a copy for an edition fill asks for nobody. A download whose
    // plan does not read can still be stopped; its wait is left alone.
    app.seed(format!(
        "INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, \
         album_title, status, origin, search_job_id, retry_count, created_at, updated_at) \
         VALUES ('task-fill', '{nina}', 'rg-fill', 'A', 'B', 'queued', 'edition', \
         'job-pick-rg-fill-{nina}', 0, 1, 1);"
    ))
    .await;
    assert_eq!(pick(nina, "rg-fill", false).await, "task-fill");
    assert!(waiting().is_empty(), "nobody asked for a fill");
    let damaged = pick(rita, "rg-damaged", false).await;
    app.seed(format!(
        "UPDATE download_tasks SET plan_json = 'not a plan' WHERE id = '{damaged}'"
    ))
    .await;
    stop(rita_token, &damaged).await;
    assert_eq!(waiting(), [format!("{rita} rg-damaged")]);

    let failed = pick(rita, "rg-all", false).await;
    land(failed.clone(), TaskStatus::Failed).await;
    app.seed(format!(
        "UPDATE download_tasks SET retry_count = 99 WHERE id = '{failed}'"
    ))
    .await;
    let path = "/api/v3/downloads/retry-all-failed".to_owned();
    let body = call("POST", path, &admin, None).await;
    assert!(body["retried"].as_i64() >= Some(1), "{body}");
    let approved: bool = rusqlite::Connection::open(&db_path)
        .expect("library opens")
        .query_row(
            "SELECT approved FROM acquire_album_waits WHERE request_key = 'rg-all'",
            [],
            |row| row.get(0),
        )
        .expect("she waits");
    assert!(!approved, "one press for every failure decides on no album");
    app.stop().await;
}

// ---------------------------------------------------------------------------
// Journey 2: no download source → the request is accepted and says it is
// waiting → the admin saves the slskd connection → the request starts.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acquire_held_request_starts_when_a_source_is_saved() {
    let app = TestApp::start("held").await;
    let admin = app.login_admin().await;
    let molly = app.login_user("molly").await.authorization;

    let (status, body) = app
        .call(
            "POST",
            "/api/v3/requests/albums",
            &[("authorization", molly.as_str())],
            Some(json!({
                "musicbrainz_id": RG_MBID,
                "artist": "Massive Attack",
                "album": "Blue Lines",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/requests/approvals/{RG_MBID}/approve"),
            &[("authorization", admin.as_str())],
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Approved, with nowhere to download from: Molly sees why it waits.
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/requests/active",
            &[("authorization", molly.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1, "{body}");
    assert_eq!(body["items"][0]["waiting_reason"], "no_download_source");
    let slskd = app.slskd().await;
    assert!(slskd.search_texts().is_empty());

    // The admin turns slskd on in Settings.
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/download-client/config",
            &[("authorization", admin.as_str())],
            Some(json!({
                "enabled": true,
                "url": slskd.base_url(),
                "api_key": "slskd-key",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The save itself starts the request: slskd is searched for the album
    // long before the worker's next pass on its own would come round.
    let searched = async {
        while slskd.search_texts().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), searched)
        .await
        .expect("saving a source starts the held request");
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/requests/active",
            &[("authorization", molly.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1, "{body}");
    assert_eq!(body["items"][0]["waiting_reason"], Value::Null);
    app.stop().await;
}
