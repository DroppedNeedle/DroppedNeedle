//! One in-progress transfer, one worker and one slot, with a controlled finish time.

use super::*;
use crate::common::acquire::save_sabnzbd;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use droppedneedle_acquire::downloads::worker::spawn_download_worker;
use droppedneedle_acquire::test_support::downloads_router;
use droppedneedle_auth::{Role, session::store::SessionKind};
use droppedneedle_testkit::usenet::{SabnzbdMock, serve_loopback};
use std::time::{Duration, Instant};
use tower::ServiceExt as _;

const TASK: &str = "4c8f966a16cd4cf780d8a2fa66a7821a";
const NZO: &str = "SABnzbd_nzo_example";
const JOB: &str = "droppedneedle-4c8f966a16cd4cf780d8a2fa66a7821a-0";

fn queue_reads(mock: &SabnzbdMock) -> usize {
    mock.state()
        .api_calls
        .iter()
        .filter(|call| {
            call.params.iter().any(|(k, v)| k == "mode" && v == "queue")
                && !call.params.iter().any(|(k, _)| k == "name")
        })
        .count()
}

async fn post(router: &Router) -> StatusCode {
    router
        .clone()
        .oneshot(
            Request::post("/api/v3/downloads/client-complete")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"type":"DownloadFileComplete"}"#))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Periodic,
    OnTime,
    EarlyBurst,
}

async fn measure(delivery: Delivery) {
    let e = editions(17, &fixture_lengths());
    let rig = join_rig(vec![e.new.clone()]).await;
    let recording = &e.new.tracks[1].recording_id;
    let song = stage_song(
        &rig,
        TASK,
        &e,
        (&e.new.id, &e.group),
        Some(recording),
        "user",
    )
    .await;
    std::fs::rename(song.parent().unwrap(), rig.downloads.join(JOB)).unwrap();
    let worker = rig.acquire.worker.clone();
    let platform = &rig._grounds.0;
    save_policy(&platform.settings, |p| p.max_concurrent_downloads = 1);
    let mock = SabnzbdMock::new();
    mock.queue_job(NZO, JOB, "Downloading", "10", "5", "50");
    let (base, _server) = serve_loopback(mock.router()).await.unwrap();
    save_sabnzbd(&platform.settings, &base, &rig.downloads);
    // Resume exactly one real journal handle, at the same point in each run.
    let now = platform.clock.now_secs();
    let handle = SourceHandle {
        job_name: JOB.to_owned(),
        nzo_id: NZO.to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    rig.acquire
        .journal
        .run("test.live_transfer", move |store| {
            store.insert_attempt(
                "completion-a0",
                TASK,
                "usenet",
                0,
                JOB,
                &serde_json::to_string(&handle).unwrap(),
                AttemptState::Acquiring,
                now,
            )?;
            store.set_task_source(TASK, "usenet", None, now)?;
            store.transition_task(TASK, TaskStatus::Downloading, now, None)
        })
        .await
        .unwrap();
    let routes = downloads_router(worker.clone()).unwrap();
    let caller = |role| {
        with_test_principal(
            routes.clone(),
            test_principal("u-ada", role, "completion-session", SessionKind::Standard),
        )
    };
    let admin = caller(Role::Admin);
    if delivery != Delivery::Periodic {
        assert_eq!(post(&caller(Role::User)).await, StatusCode::FORBIDDEN);
    }
    spawn_download_worker(worker.clone(), &platform.supervisor).unwrap();
    let wait_for_polls = |n| {
        let mock = &mock;
        async move {
            tokio::time::timeout(Duration::from_secs(8), async {
                while queue_reads(mock) < n {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("worker reached client status")
        }
    };
    wait_for_polls(1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let initial = queue_reads(&mock);
    if delivery == Delivery::EarlyBurst {
        assert_eq!(post(&admin).await, StatusCode::ACCEPTED);
        wait_for_polls(initial + 1).await;
        for _ in 0..15 {
            assert_eq!(post(&admin).await, StatusCode::ACCEPTED);
        }
        assert_eq!(queue_reads(&mock), initial + 1);
        assert!(decisions(&rig.acquire, TASK).is_empty());
    }
    let finish = Instant::now();
    mock.history_job(
        NZO,
        JOB,
        "Completed",
        &format!("/data/Downloads/complete/{JOB}"),
        1024,
        "",
    );
    mock.state().queue_slots.clear();
    if delivery == Delivery::OnTime {
        assert_eq!(post(&admin).await, StatusCode::ACCEPTED);
    }
    // In the burst case only an early trailing event can wake the next check.
    let deadline = if delivery == Delivery::Periodic {
        45
    } else {
        12
    };
    tokio::time::timeout(Duration::from_secs(deadline), async {
        while decisions(&rig.acquire, TASK).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker recorded its import decision");
    let elapsed = finish.elapsed();
    worker.wait_for_landings().await;
    platform.supervisor.shutdown(Duration::from_secs(5)).await;
    assert_eq!(decisions(&rig.acquire, TASK), imported());
    assert_eq!(rig.task(TASK).await.status, TaskStatus::Completed);
    let paths: Vec<String> = rig.acquire.db.db().column(
        "SELECT t.relative_path FROM local_tracks t JOIN local_track_external_identities i
         ON t.id=i.local_track_id WHERE i.recording_mbid=?1 AND t.availability='indexed'",
        rusqlite::params![recording],
    );
    let [relative] = paths.as_slice() else {
        panic!("expected one indexed recording: {paths:?}")
    };
    let path = rig.music.join(relative);
    let (tags, _) = droppedneedle_library::tags::read::read_scan_metadata(
        track_file(&path),
        droppedneedle_library::tags::format_for_path(&path).unwrap(),
    )
    .unwrap();
    assert_eq!(tags.musicbrainz_recording_id.as_ref(), Some(recording));
    assert_eq!(
        rig.acquire.journal.read_attempts(TASK).await.unwrap().len(),
        1
    );
    let state = mock.state();
    let adds = state.add_file_requests.len() + state.add_url_requests.len();
    assert_eq!(
        adds, 0,
        "a status check must not re-add the existing transfer"
    );
    println!(
        "completion-timing delivery={delivery:?} finish_to_verified_ms={} downloader_http_calls={} history_reads={} additional_client_adds={adds} indexed=1",
        elapsed.as_millis(),
        state.api_calls.len(),
        state.history_requests.len()
    );
}

#[tokio::test]
async fn early_file_events_coalesce_and_import_the_confirmed_recording_once() {
    measure(Delivery::EarlyBurst).await;
}

/// Repeat on the same host with the same client, one worker and one transfer slot.
#[tokio::test]
#[ignore = "wall-clock comparison against the normal polling interval"]
async fn compare_periodic_completion() {
    measure(Delivery::Periodic).await;
}

#[tokio::test]
#[ignore = "paired with compare_periodic_completion"]
async fn compare_notified_completion() {
    measure(Delivery::OnTime).await;
}
