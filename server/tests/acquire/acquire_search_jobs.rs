//! A manual album search: start it, read the ranked candidates, pick one
//! that is not the top pick, and the worker fetches exactly that folder
//! without searching again. A folder outside the quality band is listed,
//! picked only with a confirm, and then kept, for that attempt only. Runs
//! the real search service, worker pass and slskd source against the
//! loopback mock with a fixed MusicBrainz tracklist.

use crate::common::Probe;
use std::sync::Arc;

use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::sources::SourceHandle;
use droppedneedle_acquire::downloads::store::{NewTask, TaskDetails};
use droppedneedle_acquire::downloads::worker::DownloadWorker;
use droppedneedle_acquire::flows::stores::UpgradeWorklist;
use droppedneedle_acquire::reason::Reason;
use droppedneedle_acquire::requests::quota::QuotaLedger;
use droppedneedle_acquire::search_jobs::candidates::{
    CandidateNoteCode, CandidateRefusal, CandidateTier,
};
use droppedneedle_acquire::search_jobs::store::{
    JobPayload, JobStatus, JobStore, NewJob, PickRefusal, PickedTask, ReviewOutcome,
};
use droppedneedle_acquire::search_jobs::{AlbumSearch, SearchJobError, SearchJobs, StartOutcome};
use droppedneedle_acquire::target::lookup::{
    AlbumLookup, AlbumRelease, AlbumTrack, LookupError, ReleaseCandidate,
};
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::{Principal, Role};
use droppedneedle_kernel::events::model::names;
use droppedneedle_kernel::events::{EventHub, Subscription};
use droppedneedle_testkit::slskd::MockSlskd;
use serde_json::{Value, json};

use crate::common::acquire::{
    FixedAlbums, review_off_in, save_policy, save_slskd, worker_over_catalog, worker_with,
};
use crate::common::auth::test_principal;
use crate::common::bundles::quiet_ticks;

const RELEASE: &str = "22222222-2222-4222-8222-222222222222";
const GROUP: &str = "33333333-3333-4333-8333-333333333333";
const TITLES: [(&str, f64); 4] = [
    ("Safe From Harm", 331.0),
    ("One Love", 288.0),
    ("Blue Lines", 261.0),
    ("Daydreaming", 249.0),
];

fn peer(username: &str, folder: &str, tracks: &[usize]) -> Value {
    let files: Vec<Value> = tracks
        .iter()
        .map(|&index| {
            let (title, length) = TITLES[index];
            json!({"filename": format!("{folder}\\0{} {title}.flac", index + 1),
                   "size": 30_000_000, "extension": "flac", "bitDepth": 16,
                   "sampleRate": 44100, "length": length})
        })
        .collect();
    json!({"username": username, "hasFreeUploadSlot": true, "uploadSpeed": 1_000_000,
           "queueLength": 0, "fileCount": files.len(), "lockedFileCount": 0,
           "files": files, "lockedFiles": [], "token": 1})
}

fn album() -> AlbumRelease {
    AlbumRelease {
        id: RELEASE.to_owned(),
        title: "Blue Lines".to_owned(),
        release_group_mbid: GROUP.to_owned(),
        artist: "Massive Attack".to_owned(),
        various_artists: false,
        year: Some(1991),
        barcode: None,
        tracks: TITLES
            .iter()
            .enumerate()
            .map(|(index, (title, length))| AlbumTrack {
                disc: 1,
                position: u32::try_from(index + 1).expect("small"),
                title: (*title).to_owned(),
                duration_seconds: Some(*length),
                recording_mbid: format!("aaaaaaaa-0000-4000-8000-00000000000{index}"),
                release_track_mbid: format!("bbbbbbbb-0000-4000-8000-00000000000{index}"),
                isrcs: Vec::new(),
            })
            .collect(),
    }
}

struct Rig {
    db: AcquireDb,
    journal: Arc<Journal>,
    staging: crate::common::ScratchDir,
    /// The saved settings, the download policy's quotas included.
    settings: droppedneedle_kernel::runtime_config::ConfigStore,
    worker: Arc<DownloadWorker>,
    jobs: Arc<SearchJobs>,
    events: EventHub,
}

/// MusicBrainz knowing the album's one release.
fn fixed_albums() -> FixedAlbums {
    let mut albums = FixedAlbums::default();
    albums.releases.insert(RELEASE.to_owned(), album());
    albums
}

/// The search service and a worker over the slskd mock, with a fixed
/// MusicBrainz tracklist. `review` leaves the look before an automatic
/// grab on, as saved by default.
async fn rig(mock: &MockSlskd, review: bool) -> Rig {
    rig_with(
        mock,
        review,
        Arc::new(fixed_albums()),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        None,
    )
    .await
}

/// [`rig`] with MusicBrainz's release reads through `lookup`, time from
/// `clock`, and album pages and editions read from MusicBrainz at
/// [`MIRROR`] through `musicbrainz` (else a catalog that answers nothing).
async fn rig_with(
    mock: &MockSlskd,
    review: bool,
    lookup: Arc<dyn AlbumLookup>,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    musicbrainz: Option<Arc<droppedneedle_providers::test_support::ScriptedWire>>,
) -> Rig {
    let scratch = AcquireDb::scratch().expect("scratch db");
    let db = AcquireDb::new(scratch.db().clone(), clock);
    db.add_user("u1", "U", "user").await.expect("user seeds");
    db.add_user("u2", "V", "user").await.expect("user seeds");
    let staging = crate::common::ScratchDir::new("search-jobs-staging");
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let settings = droppedneedle_acquire::test_support::scratch_settings(&staging.join("settings"))
        .expect("settings open");
    save_slskd(&settings, &mock.base_url());
    if !review {
        review_off_in(&settings);
    }
    let events = EventHub::new();
    let catalog = match musicbrainz {
        Some(wire) => crate::common::bundles::catalog_on_wire(db.db(), wire, MIRROR).await,
        None => crate::common::bundles::closed_catalog(db.db()).await,
    };
    let (worker, targets) = worker_over_catalog(
        &db,
        journal.clone(),
        &settings,
        staging.join("unused-mount"),
        lookup,
        catalog,
        events.clone(),
    )
    .await;
    let jobs = Arc::new(SearchJobs::new(
        JobStore::new(db.clone()),
        worker.clone(),
        targets,
        Arc::new(QuotaLedger::new(settings.live(), db.clone())),
        events.clone(),
    ));
    Rig {
        db,
        journal,
        staging,
        settings,
        worker,
        jobs,
        events,
    }
}

fn principal(user_id: &str) -> Principal {
    test_principal(user_id, Role::User, "sess-test", SessionKind::Standard)
}

/// Wire a ready SABnzbd client and a Prowlarr indexer answering HTTP 500 on
/// `settings`, returning the Prowlarr call log and both server guards.
async fn wire_down_usenet(
    settings: &droppedneedle_kernel::runtime_config::ConfigStore,
    staging: &crate::common::ScratchDir,
) -> (
    droppedneedle_testkit::usenet::ProwlarrMock,
    (
        droppedneedle_testkit::usenet::ServerGuard,
        droppedneedle_testkit::usenet::ServerGuard,
    ),
) {
    use droppedneedle_kernel::runtime_config::secret_sections::ProwlarrConnection;
    use droppedneedle_kernel::runtime_config::sections::{UsenetBackend, UsenetBackendSetting};
    use droppedneedle_testkit::usenet::{
        ProwlarrMock, ProwlarrScenario, SabnzbdMock, serve_loopback,
    };

    let (sab_base, sab_server) = serve_loopback(SabnzbdMock::new().router())
        .await
        .expect("sab");
    let prowlarr = ProwlarrMock::new();
    let scenario = ProwlarrScenario {
        search_500: true,
        ..Default::default()
    };
    let (prowlarr_base, prowlarr_server) = serve_loopback(prowlarr.router(scenario))
        .await
        .expect("prowlarr");
    std::fs::create_dir_all(staging.join("sab")).expect("sab dir");
    crate::common::acquire::save_sabnzbd(settings, &sab_base, &staging.join("sab"));
    settings
        .save_secret_blocking(ProwlarrConnection {
            enabled: true,
            url: prowlarr_base,
            api_key: "PRKEY".into(),
        })
        .expect("prowlarr saves");
    settings
        .save_blocking(UsenetBackendSetting(UsenetBackend::Prowlarr))
        .expect("backend saves");
    (prowlarr, (sab_server, prowlarr_server))
}

/// Wait for the look a pass started: it tells the owner once it parks or
/// takes, and leaves the running set in the same step on this runtime.
async fn look_finishes(updates: &mut Subscription, worker: &DownloadWorker) {
    tokio::time::timeout(crate::common::PATIENCE, async {
        while updates.next().await.expect("the hub stays open").name() != names::SEARCH_JOB_UPDATED
        {
        }
    })
    .await
    .expect("the look tells its owner");
    assert!(!worker.reviews_running(), "the look finished");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_search_ranks_folders_and_fetches_the_picked_one() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let folder = r"@@music\Album";
    let mut complete = peer("complete", folder, &[0, 1, 2, 3]);
    complete["files"].as_array_mut().expect("files").insert(
        0,
        json!({
            "filename": format!("{folder}\\cover.jpg"),
            "size": 1024, "extension": "jpg",
        }),
    );
    complete["fileCount"] = json!(5);
    let mixed_folder = r"@@music\Artist\Album";
    let mut halfway = peer("halfway", mixed_folder, &[0, 1]);
    halfway["files"][1] = json!({
        "filename": format!("{mixed_folder}\\02 {}.mp3", TITLES[1].0),
        "size": 11_000_000, "extension": "mp3", "bitRate": 320, "length": TITLES[1].1,
    });
    mock.script_responses(vec![halfway, complete]);

    let Rig {
        db,
        journal,
        staging,
        settings,
        worker,
        jobs,
        events,
        ..
    } = rig(&mock, false).await;
    let owner = principal("u1");
    let mut updates = events.subscribe(owner.user_id());
    let stranger = principal("u2");

    let started = jobs
        .start(
            &owner,
            AlbumSearch {
                artist_name: "Massive Attack".to_owned(),
                album_title: "Blue Lines".to_owned(),
                year: Some(1991),
                release_group_mbid: Some(GROUP.to_owned()),
                release_mbid: Some(RELEASE.to_owned()),
            },
        )
        .await
        .expect("search starts");
    let StartOutcome::Searching(job_id) = started else {
        panic!("nothing was searched: {started:?}");
    };

    // The job tells its owner about every change of status.
    let view = tokio::time::timeout(crate::common::PATIENCE, async {
        loop {
            let view = jobs.get(&owner, &job_id).await.expect("job reads");
            if view.row.status != JobStatus::Searching {
                break view;
            }
            updates.next().await.expect("the hub stays open");
        }
    })
    .await
    .expect("the search settles");
    assert_eq!(view.row.status, JobStatus::Completed, "{:?}", view.row);
    let payload = view.payload.expect("candidates decode");
    assert_eq!(payload.tracks_total, Some(4));
    assert_eq!(
        payload.candidates[0].view.format.as_deref(),
        Some("FLAC 16-bit"),
        "audio format with a cover first in the folder"
    );
    assert_eq!(
        payload.candidates[1].view.format.as_deref(),
        Some("FLAC / MP3"),
        "mixed folder lists both audio formats"
    );
    let ranked: Vec<_> = payload
        .candidates
        .iter()
        .map(|c| (c.view.candidate_index, c.view.username.clone(), c.view.tier))
        .collect();
    assert_eq!(
        ranked,
        [
            (0, Some("complete".to_owned()), CandidateTier::Recommended),
            (1, Some("halfway".to_owned()), CandidateTier::Possible),
        ]
    );
    assert_eq!(
        payload.candidates[1].view.note.code,
        CandidateNoteCode::Incomplete
    );
    assert!(matches!(
        jobs.get(&stranger, &job_id).await,
        Err(SearchJobError::Forbidden)
    ));

    // Pick the second folder; the worker fetches it without searching.
    let searches_before = mock.search_texts().len();
    let task_id = jobs
        .pick(&owner, &job_id, 1, false)
        .await
        .expect("pick starts a download");
    let waits: (String, String, bool) = db.db().row(
        "SELECT user_id, request_key, approved FROM acquire_album_waits",
        [],
    );
    assert_eq!(
        waits,
        ("u1".to_owned(), GROUP.to_owned(), false),
        "the searcher waits for the album they picked"
    );
    assert!(matches!(
        jobs.pick(&owner, &job_id, 0, false).await,
        Err(SearchJobError::Conflict(_))
    ));
    worker.run_once(1).await;
    assert_eq!(mock.search_texts().len(), searches_before);
    let handles = journal
        .read_source_handles(
            &task_id,
            &droppedneedle_acquire::downloads::SourceTag::Soulseek,
        )
        .await
        .expect("handles read");
    assert_eq!(handles.len(), 1, "one enqueue: {handles:?}");
    let handle: SourceHandle = serde_json::from_str(&handles[0]).expect("handle decodes");
    assert_eq!(handle.username, "halfway");
    assert_eq!(handle.filenames.len(), 2);

    let task = journal
        .read_task(&task_id)
        .await
        .expect("task reads")
        .expect("task exists");
    assert_eq!(task.search_job_id.as_deref(), Some(job_id.as_str()));
    assert_eq!(task.candidate_index, Some(1));
    assert_eq!(task.release_group_mbid, GROUP);
    let plan_task = task_id.clone();
    let plan = journal
        .read("test.plan", move |store| store.task_plan(&plan_task))
        .await
        .expect("plan reads");
    assert_eq!(plan.release_mbid.as_deref(), Some(RELEASE));
    assert_eq!(plan.expected_tracks.len(), 4);

    let view = jobs.get(&owner, &job_id).await.expect("job reads");
    assert_eq!(view.row.status, JobStatus::Matched);
    assert_eq!(view.task_id.as_deref(), Some(task_id.as_str()));
    assert!(matches!(
        jobs.cancel(&owner, &job_id).await,
        Err(SearchJobError::Conflict(_))
    ));

    // A search by hand where every source either answers empty or errors
    // ends Failed with `sources_failed` and still lets the user dismiss it.
    mock.script_responses(Vec::new());
    let (prowlarr_mock, _usenet) = wire_down_usenet(&settings, &staging).await;
    let StartOutcome::Searching(down_job_id) = jobs
        .start(
            &owner,
            AlbumSearch {
                artist_name: "Massive Attack".to_owned(),
                album_title: "Protection".to_owned(),
                year: Some(1994),
                release_group_mbid: Some("6d0b7a1e-0000-4000-8000-0000000000f1".to_owned()),
                release_mbid: None,
            },
        )
        .await
        .expect("down search starts")
    else {
        panic!("expected searching");
    };
    let down_view = tokio::time::timeout(crate::common::PATIENCE, async {
        loop {
            let view = jobs.get(&owner, &down_job_id).await.expect("job reads");
            if view.row.status != JobStatus::Searching {
                break view;
            }
            updates.next().await.expect("hub open");
        }
    })
    .await
    .expect("down search settles");
    assert!(!prowlarr_mock.calls().is_empty(), "search hit Prowlarr");
    assert_eq!(down_view.row.status, JobStatus::Failed);
    let reason = down_view.reason().expect("sources_failed reason");
    assert_eq!(reason.code(), "sources_failed");
    assert_eq!(
        reason.text(),
        "No copy found, and not every download source answered."
    );
    assert_eq!(
        reason.action(),
        "Check that your download clients and indexers are running, then search again."
    );
    // u1 and u3 are on a cancelled request for it, which the watch starts
    // again. The watch is u2's, who stopped it and asked for nothing since.
    db.add_user("u3", "W", "user").await.expect("user seeds");
    db.write("test.waits", |tx| {
        tx.execute_batch(
            "DELETE FROM acquire_album_waits;
             INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name,
                 album_title, requested_at, status, user_id, request_kind)
             SELECT release_group_mbid, release_group_mbid, 'A', 'B', 1, 'cancelled', 'u1',
                 'album' FROM search_jobs WHERE album_title = 'Protection';
             INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower,
                 requested_at)
             SELECT u.id, h.musicbrainz_id_lower, 1 FROM request_history h
                 JOIN auth_users u ON u.id IN ('u1', 'u3');
             INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, user_id,
                 artist_name, album_title, kind, state, created_at, next_check_at)
             SELECT musicbrainz_id_lower, musicbrainz_id, 'u2', 'A', 'B', 'missing', 'stopped',
                 1, 1 FROM request_history;",
        )?;
        Ok(())
    })
    .await
    .expect("earlier asks cleared");
    let watch_state = jobs
        .dismiss(&owner, &down_job_id)
        .await
        .expect("failed search can be dismissed to watchlist");
    assert_eq!(watch_state, "watching");
    let waits: Vec<String> = db.db().column(
        "SELECT user_id FROM acquire_album_waits ORDER BY user_id",
        [],
    );
    assert_eq!(
        waits,
        ["u1", "u3"],
        "who keeps watching waits, and who is on the request; not the watch's owner"
    );
    drop(staging);
}

/// A pick from a search that ranked folders against an edition the
/// album page only prefers starts a download that keeps it as a
/// preference: in its plan, flagged, and not in its details. A search
/// for an edition asked for keeps it in the details, a pin.
#[tokio::test]
async fn a_pick_keeps_a_preferred_edition_as_a_preference() {
    const OTHER_GROUP: &str = "6d0b7a1e-0000-4000-8000-0000000000a1";
    use crate::common::library::TestSql as _;
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![peer(
        "complete",
        "@@music\\MA\\Blue Lines (1991)",
        &[0, 1, 2, 3],
    )]);
    let Rig {
        journal,
        staging: _staging,
        worker: _worker,
        jobs,
        events,
        ..
    } = rig(&mock, false).await;
    let owner = principal("u1");
    let mut updates = events.subscribe(owner.user_id());
    let mut picked = Vec::new();
    // Two albums, so the second pick is not refused as already downloading.
    for (preferred, group) in [(true, GROUP), (false, OTHER_GROUP)] {
        let started = jobs
            .start(
                &owner,
                AlbumSearch {
                    artist_name: "Massive Attack".to_owned(),
                    album_title: "Blue Lines".to_owned(),
                    year: Some(1991),
                    release_group_mbid: Some(group.to_owned()),
                    release_mbid: Some(RELEASE.to_owned()),
                },
            )
            .await
            .expect("search starts");
        let StartOutcome::Searching(job_id) = started else {
            panic!("nothing was searched: {started:?}");
        };
        tokio::time::timeout(crate::common::PATIENCE, async {
            while jobs
                .get(&owner, &job_id)
                .await
                .expect("job reads")
                .row
                .status
                == JobStatus::Searching
            {
                updates.next().await.expect("the hub stays open");
            }
        })
        .await
        .expect("the search settles");
        if preferred {
            journal
                .db()
                .db()
                .run_sql(&format!(
                    "UPDATE search_jobs SET candidates_blob = \
                     json_set(candidates_blob, '$.release_preferred', json('true'), '$.edition_mode', 'any_of_group') \
                     WHERE id = '{job_id}'"
                ))
                .expect("payload marked preferred");
        }
        let task_id = jobs
            .pick(&owner, &job_id, 0, false)
            .await
            .expect("pick starts a download");
        let (details, plan) = journal
            .read("test.task", move |store| {
                Ok((store.task_details(&task_id)?, store.task_plan(&task_id)?))
            })
            .await
            .expect("task reads");
        picked.push((
            details.release_mbid,
            plan.release_mbid,
            plan.release_preferred,
        ));
    }
    assert_eq!(
        picked,
        [
            (None, Some(RELEASE.to_owned()), true),
            (Some(RELEASE.to_owned()), None, false),
        ]
    );
}

/// Search review: an automatic download with no recommended candidate
/// waits on its search instead of grabbing, stays parked across passes,
/// and the owner's pick resumes that same download.
#[tokio::test]
async fn automatic_download_waits_for_a_pick_when_unsure() {
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![peer(
        "halfway",
        "@@music\\Massive Attack\\Blue Lines",
        &[0, 1],
    )]);
    let rig = rig(&mock, true).await;
    let task_id = "0123456789abcdef0123456789abcdef";
    rig.journal
        .run("test.seed", move |store| {
            store.insert_task(
                &NewTask {
                    id: task_id.to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Massive Attack".to_owned(),
                    album_title: "Blue Lines".to_owned(),
                    release_group_mbid: GROUP.to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_000.0,
            )?;
            store.set_task_details(
                task_id,
                &TaskDetails {
                    release_mbid: Some(RELEASE.to_owned()),
                    year: Some(1991),
                    ..TaskDetails::default()
                },
                1_000.0,
            )
        })
        .await
        .expect("task seeds");

    let mut updates = rig.events.subscribe("u1");
    rig.worker.run_once(1).await;
    // The look runs off the pass.
    look_finishes(&mut updates, &rig.worker).await;
    let searched = mock.search_texts().len();
    assert!(searched > 0, "the worker searched before grabbing");
    rig.worker.run_once(2).await;
    let task = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists");
    assert_eq!(task.status.as_str(), "queued");
    assert_eq!(task.candidate_index, None);
    let job_id = task.search_job_id.expect("parked on its search");
    assert_eq!(
        mock.search_texts().len(),
        searched,
        "a parked task is not searched again"
    );
    assert!(
        rig.journal
            .read_source_handles(
                task_id,
                &droppedneedle_acquire::downloads::SourceTag::Soulseek
            )
            .await
            .expect("handles read")
            .is_empty()
    );

    let owner = principal("u1");
    let view = rig.jobs.get(&owner, &job_id).await.expect("job reads");
    assert_eq!(view.row.status, JobStatus::Completed, "{:?}", view.row);
    let payload = view.payload.expect("candidates decode");
    assert_eq!(payload.candidates.len(), 1);
    assert_eq!(payload.candidates[0].view.tier, CandidateTier::Possible);
    assert_eq!(payload.release_mbid.as_deref(), Some(RELEASE));

    let picked = rig
        .jobs
        .pick(&owner, &job_id, 0, false)
        .await
        .expect("pick resumes");
    assert_eq!(picked, task_id, "the parked download resumes");
    rig.worker.run_once(3).await;
    let handles = rig
        .journal
        .read_source_handles(
            task_id,
            &droppedneedle_acquire::downloads::SourceTag::Soulseek,
        )
        .await
        .expect("handles read");
    assert_eq!(handles.len(), 1, "one enqueue: {handles:?}");
    let handle: SourceHandle = serde_json::from_str(&handles[0]).expect("handle decodes");
    assert_eq!(handle.username, "halfway");
    drop(rig.staging);
}

/// An admin reviews another user's parked download: they read its search,
/// and their pick resumes that user's download, which counts against that
/// user's storage quota, not the admin's. Another plain user still reads
/// nothing of it.
#[tokio::test]
async fn an_admin_picks_for_another_users_parked_download() {
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![peer(
        "halfway",
        "@@music\\Massive Attack\\Blue Lines",
        &[0, 1],
    )]);
    let rig = rig(&mock, true).await;
    let task_id = "0123456789abcdef0123456789abcdef";
    seed_album_task(&rig.journal, task_id, "user").await;
    let mut updates = rig.events.subscribe("u1");
    rig.worker.run_once(1).await;
    look_finishes(&mut updates, &rig.worker).await;
    let job_id = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists")
        .search_job_id
        .expect("parked on its search");

    let admin = test_principal("admin-1", Role::Admin, "sess-admin", SessionKind::Standard);
    let view = rig
        .jobs
        .get(&admin, &job_id)
        .await
        .expect("an admin reads it");
    assert_eq!(view.row.user_id, "u1");
    assert!(
        matches!(
            rig.jobs.get(&principal("u2"), &job_id).await,
            Err(SearchJobError::Forbidden)
        ),
        "another plain user reads nothing of it"
    );

    // u1 has 2 GiB in the library from their downloads, over a 1 GB budget.
    save_policy(&rig.settings, |policy| policy.default_storage_quota_gb = 1);
    seed_user_storage(&rig.db, task_id).await;
    let refused = rig.jobs.pick(&admin, &job_id, 0, false).await;
    assert!(
        matches!(refused, Err(SearchJobError::Refused(_))),
        "u1's budget is full, whoever picks: {refused:?}"
    );

    save_policy(&rig.settings, |policy| policy.default_storage_quota_gb = 0);
    let picked = rig
        .jobs
        .pick(&admin, &job_id, 0, false)
        .await
        .expect("an admin's pick resumes it");
    assert_eq!(picked, task_id, "the parked download resumes");
    let task = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists");
    assert_eq!(task.user_id, "u1", "the download stays the requester's");
    assert_eq!(task.candidate_index, Some(0));
    let waits: (String, bool, i64) = rig.db.db().row(
        "SELECT user_id, approved, asked_at FROM acquire_album_waits",
        [],
    );
    assert_eq!(
        waits,
        ("u1".to_owned(), true, 1_000_000),
        "an admin's pick approves the album for the requester, as of their own ask"
    );
    drop(rig.staging);
}

/// An admin cancelling another user's parked search closes the job and
/// cancels the parked download task with it. Another plain user still
/// cannot cancel it.
#[tokio::test]
async fn an_admin_cancels_another_users_parked_download() {
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![peer(
        "halfway",
        "@@music\\Massive Attack\\Blue Lines",
        &[0, 1],
    )]);
    let rig = rig(&mock, true).await;
    let task_id = "0123456789abcdef0123456789abcdef";
    seed_album_task(&rig.journal, task_id, "user").await;
    let mut updates = rig.events.subscribe("u1");
    rig.worker.run_once(1).await;
    look_finishes(&mut updates, &rig.worker).await;
    let job_id = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists")
        .search_job_id
        .expect("parked on its search");

    assert!(
        matches!(
            rig.jobs.cancel(&principal("u2"), &job_id).await,
            Err(SearchJobError::Forbidden)
        ),
        "another plain user cannot cancel it"
    );

    // Its plan no longer reads, which must not keep the search open.
    rig.db
        .write("test.damage", |tx| {
            tx.execute("UPDATE download_tasks SET plan_json = 'not a plan'", [])?;
            Ok(())
        })
        .await
        .expect("plan damaged");
    let admin = test_principal("admin-1", Role::Admin, "sess-admin", SessionKind::Standard);
    rig.jobs
        .cancel(&admin, &job_id)
        .await
        .expect("an admin cancels it");

    let view = rig.jobs.get(&admin, &job_id).await.expect("job reads");
    assert_eq!(view.row.status, JobStatus::Cancelled);
    let task = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists");
    assert_eq!(task.user_id, "u1");
    assert_eq!(task.status.as_str(), "cancelled");
    drop(rig.staging);
}

/// An admin picking a release for a trusted requester over the default
/// storage quota is admitted because the requester's role exemption applies.
#[tokio::test]
async fn an_admin_picks_for_a_trusted_user_over_the_default_quota() {
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![peer(
        "halfway",
        "@@music\\Massive Attack\\Blue Lines",
        &[0, 1],
    )]);
    let rig = rig(&mock, true).await;
    rig.db
        .add_user("trusted-1", "T", "trusted")
        .await
        .expect("trusted user seeds");
    let task_id = "0123456789abcdef0123456789abcdef";
    seed_task_for(
        &rig.journal,
        "trusted-1",
        task_id,
        "user",
        Some(RELEASE),
        1_000.0,
    )
    .await;
    let mut updates = rig.events.subscribe("trusted-1");
    rig.worker.run_once(1).await;
    look_finishes(&mut updates, &rig.worker).await;
    let job_id = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists")
        .search_job_id
        .expect("parked on its search");

    // trusted-1 has 2 GiB in the library, over a 1 GB default quota.
    save_policy(&rig.settings, |policy| policy.default_storage_quota_gb = 1);
    seed_user_storage(&rig.db, task_id).await;

    let admin = test_principal("admin-1", Role::Admin, "sess-admin", SessionKind::Standard);
    let picked = rig
        .jobs
        .pick(&admin, &job_id, 0, false)
        .await
        .expect("trusted requester is exempt from default storage quota");
    assert_eq!(picked, task_id, "the parked download resumes");
    let task = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists");
    assert_eq!(
        task.user_id, "trusted-1",
        "the download stays the requester's"
    );
    assert_eq!(task.candidate_index, Some(0));
    drop(rig.staging);
}

async fn seed_user_storage(db: &AcquireDb, task_id: &'static str) {
    db.write("test.seed_storage", move |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
               updated_at) VALUES ('ar1', 'A', 'a', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
               relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
               title, title_folded, album_title, album_title_folded, file_format, \
               ingest_source, imported_at, membership_source, download_task_id)
               VALUES ('t1', 'al1', 'r1', '/m/a.flac', 'a.flac', 'h', 2147483648, 0, 's', \
               'T', 't', 'T', 't', 'flac', 'scan', 0, 'automatic', '{task_id}');"
        ))?;
        Ok(())
    })
    .await
    .expect("storage seeds");
}

async fn seed_album_task(journal: &Journal, task_id: &'static str, origin: &'static str) {
    seed_task(journal, task_id, origin, Some(RELEASE), 1_000.0).await;
}

/// A queued album download of `release` (none: no edition asked for),
/// made at `at`.
async fn seed_task(
    journal: &Journal,
    task_id: &'static str,
    origin: &'static str,
    release: Option<&'static str>,
    at: f64,
) {
    seed_task_for(journal, "u1", task_id, origin, release, at).await;
}

async fn seed_task_for(
    journal: &Journal,
    user_id: &'static str,
    task_id: &'static str,
    origin: &'static str,
    release: Option<&'static str>,
    at: f64,
) {
    journal
        .run("test.seed", move |store| {
            store.insert_task(
                &NewTask {
                    id: task_id.to_owned(),
                    user_id: user_id.to_owned(),
                    artist_name: "Massive Attack".to_owned(),
                    album_title: "Blue Lines".to_owned(),
                    release_group_mbid: GROUP.to_owned(),
                    origin: origin.to_owned(),
                    retry_count: 0,
                },
                at,
            )?;
            store.set_task_details(
                task_id,
                &TaskDetails {
                    release_mbid: release.map(str::to_owned),
                    year: Some(1991),
                    ..TaskDetails::default()
                },
                at,
            )
        })
        .await
        .expect("task seeds");
}

/// Wait for every look a pass started to finish, whether or not it told
/// the owner anything.
async fn looks_settle(worker: &DownloadWorker) {
    tokio::time::timeout(crate::common::PATIENCE, worker.wait_reviews_idle())
        .await
        .expect("the looks finish");
}

/// MusicBrainz that answers as `albums` does, except for reads of the
/// album's release while `down` is set, which fail.
struct Flaky {
    down: std::sync::atomic::AtomicBool,
    albums: FixedAlbums,
}

impl AlbumLookup for Flaky {
    fn recording_releases<'a>(
        &'a self,
        recording_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<Option<Vec<ReleaseCandidate>>, LookupError>>
    {
        self.albums.recording_releases(recording_mbid)
    }

    fn release<'a>(
        &'a self,
        release_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<Option<AlbumRelease>, LookupError>> {
        if release_mbid == RELEASE && self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Box::pin(async { Err(LookupError("503".to_owned())) });
        }
        self.albums.release(release_mbid)
    }

    fn first_release_date<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, LookupError>> {
        self.albums.first_release_date(release_group_mbid)
    }
}

/// While MusicBrainz cannot be read for the edition's tracklist, the look
/// leaves the album queued and unparked; after the wait it looks again,
/// reads the tracklist and takes the complete folder. An edition
/// MusicBrainz says it does not know parks at once, and so does an album
/// queued more than a day ago. An album with no edition asked for, whose
/// album page edition could not be read, waits as well.
#[tokio::test]
async fn an_unread_tracklist_waits_and_looks_again() {
    use droppedneedle_kernel::test_support::ManualClock;
    use std::sync::atomic::Ordering;

    const UNKNOWN: &str = "44444444-4444-4444-8444-444444444444";
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![peer(
        "complete",
        "@@music\\Massive Attack\\Blue Lines",
        &[0, 1, 2, 3],
    )]);
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let lookup = Arc::new(Flaky {
        down: true.into(),
        albums: fixed_albums(),
    });
    let rig = rig_with(&mock, true, lookup.clone(), clock.clone(), None).await;
    let now = 1_800_000_000.0;
    let waits = "0123456789abcdef0123456789abcd01";
    let unknown = "0123456789abcdef0123456789abcd02";
    seed_task(&rig.journal, waits, "user", Some(RELEASE), now).await;
    seed_task(&rig.journal, unknown, "user", Some(UNKNOWN), now).await;
    let task = |task_id: &'static str| {
        let journal = rig.journal.clone();
        async move {
            journal
                .read_task(task_id)
                .await
                .expect("task reads")
                .expect("task exists")
        }
    };

    rig.worker.run_once(1).await;
    looks_settle(&rig.worker).await;
    let waiting = task(waits).await;
    assert_eq!(waiting.status.as_str(), "queued");
    assert_eq!(waiting.search_job_id, None, "not parked for a pick");
    assert!(
        task(unknown).await.search_job_id.is_some(),
        "parked at once"
    );
    let searched = mock.search_texts().len();

    clock.advance(60 * 1000);
    rig.worker.run_once(2).await;
    looks_settle(&rig.worker).await;
    assert_eq!(
        mock.search_texts().len(),
        searched,
        "it waits before looking again"
    );

    clock.advance(15 * 60 * 1000);
    lookup.down.store(false, Ordering::SeqCst);
    rig.worker.run_once(3).await;
    looks_settle(&rig.worker).await;
    let taken = task(waits).await;
    assert!(taken.search_job_id.is_some(), "looked again");
    assert_eq!(
        taken.candidate_index,
        Some(0),
        "the complete folder is taken"
    );

    // Out of the way, so later passes fetch nothing.
    crate::common::library::TestSql::run_sql(
        rig.journal.db().db(),
        &format!("UPDATE download_tasks SET status = 'cancelled' WHERE id = '{waits}'"),
    )
    .expect("the taken album is cancelled");
    let late = "0123456789abcdef0123456789abcd03";
    seed_task(
        &rig.journal,
        late,
        "user",
        Some(RELEASE),
        now - 25.0 * 3600.0,
    )
    .await;
    let no_edition = "0123456789abcdef0123456789abcd04";
    seed_task(&rig.journal, no_edition, "user", None, now).await;
    lookup.down.store(true, Ordering::SeqCst);
    rig.worker.run_once(4).await;
    looks_settle(&rig.worker).await;
    let parked = task(late).await;
    assert!(parked.search_job_id.is_some(), "past a day it parks");
    assert_eq!(parked.candidate_index, None);
    assert_eq!(
        task(no_edition).await.search_job_id,
        None,
        "an album page edition that could not be read waits too"
    );
    let searched = mock.search_texts().len();
    rig.worker.run_once(5).await;
    looks_settle(&rig.worker).await;
    assert_eq!(mock.search_texts().len(), searched, "it was looked at");
    drop(rig.staging);
}

/// An album parked for a pick is looked at again by itself (#970): not
/// before a day, never while every album waits for a pick, parked again on
/// the new look while no copy fits, with the next wait as long as it had
/// waited, and a copy that fits then is taken. A pick from an earlier
/// look's list is refused, since a look again closes it.
#[tokio::test]
async fn a_parked_album_is_looked_at_again_and_takes_a_copy_that_fits_later() {
    use droppedneedle_kernel::test_support::ManualClock;

    const HOUR: i64 = 3_600 * 1_000;
    let mock = MockSlskd::start().await.expect("mock starts");
    let folder = "@@music\\Massive Attack\\Blue Lines";
    mock.script_responses(vec![peer("halfway", folder, &[0, 1])]);
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let rig = rig_with(&mock, true, Arc::new(fixed_albums()), clock.clone(), None).await;
    let task_id = "0123456789abcdef0123456789abcd11";
    seed_task(
        &rig.journal,
        task_id,
        "user",
        Some(RELEASE),
        1_800_000_000.0,
    )
    .await;
    let task = || {
        let journal = rig.journal.clone();
        async move {
            journal
                .read_task(task_id)
                .await
                .expect("task reads")
                .expect("task exists")
        }
    };
    let mut pass = 0;
    let mut look = || {
        pass += 1;
        let worker = rig.worker.clone();
        async move {
            worker.run_once(pass).await;
            looks_settle(&worker).await;
        }
    };

    look().await;
    let first = task().await.search_job_id.expect("parked on its look");
    let searched = mock.search_texts().len();

    clock.advance(23 * HOUR);
    look().await;
    assert_eq!(mock.search_texts().len(), searched, "not before a day");

    save_policy(&rig.settings, |policy| {
        policy.search_review = "always".to_owned()
    });
    clock.advance(2 * HOUR);
    look().await;
    assert_eq!(mock.search_texts().len(), searched, "left to its owner");

    save_policy(&rig.settings, |policy| {
        policy.search_review = "when_unsure".to_owned();
    });
    look().await;
    let again = task().await;
    let second = again.search_job_id.expect("parked on the new look");
    assert_ne!(second, first, "looked at again");
    assert_eq!(again.candidate_index, None, "no copy fits yet");
    let searched = mock.search_texts().len();

    clock.advance(24 * HOUR);
    look().await;
    assert_eq!(
        mock.search_texts().len(),
        searched,
        "the next wait is as long as it had waited"
    );

    mock.script_responses(vec![peer("complete", folder, &[0, 1, 2, 3])]);
    clock.advance(2 * HOUR);
    look().await;
    let taken = task().await;
    assert_ne!(taken.search_job_id.as_deref(), Some(second.as_str()));
    assert_eq!(taken.candidate_index, Some(0), "the complete copy is taken");
    let stale = rig.jobs.pick(&principal("u1"), &second, 0, false).await;
    assert!(
        matches!(stale, Err(SearchJobError::Conflict(_))),
        "an earlier look is closed: {stale:?}"
    );
    drop(rig.staging);
}

/// A look again that a source does not answer is no evidence: the album
/// stays parked on the earlier list, which can still be picked from, and
/// the next look waits as long again from the failed one.
#[tokio::test]
async fn a_relook_whose_source_fails_keeps_the_earlier_list() {
    use droppedneedle_kernel::test_support::ManualClock;

    const HOUR: i64 = 3_600 * 1_000;
    let mock = MockSlskd::start().await.expect("mock starts");
    let folder = "@@music\\Massive Attack\\Blue Lines";
    mock.script_responses(vec![peer("halfway", folder, &[0, 1])]);
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let rig = rig_with(&mock, true, Arc::new(fixed_albums()), clock.clone(), None).await;
    let task_id = "0123456789abcdef0123456789abcd12";
    seed_task(
        &rig.journal,
        task_id,
        "user",
        Some(RELEASE),
        1_800_000_000.0,
    )
    .await;
    let task = || {
        let journal = rig.journal.clone();
        async move {
            journal
                .read_task(task_id)
                .await
                .expect("task reads")
                .expect("task exists")
        }
    };
    let mut pass = 0;
    let mut look = || {
        pass += 1;
        let worker = rig.worker.clone();
        async move {
            worker.run_once(pass).await;
            looks_settle(&worker).await;
        }
    };

    look().await;
    let first = task().await.search_job_id.expect("parked on its look");

    mock.refuse_while(Some("Disconnected"));
    clock.advance(25 * HOUR);
    look().await;
    let kept = task().await;
    assert_eq!(
        kept.search_job_id.as_deref(),
        Some(first.as_str()),
        "still parked on the earlier list"
    );
    assert_eq!(kept.candidate_index, None);
    let owner = principal("u1");
    let view = rig.jobs.get(&owner, &first).await.expect("job reads");
    assert_eq!(view.row.status, JobStatus::Completed, "the list stays open");

    mock.refuse_while(None);
    let searched = mock.search_texts().len();
    clock.advance(24 * HOUR);
    look().await;
    assert_eq!(
        mock.search_texts().len(),
        searched,
        "the next wait runs from the failed look"
    );

    // When a Usenet indexer goes down on the next look again while slskd
    // answers empty, the look searches both sources and keeps the earlier list.
    mock.script_responses(Vec::new());
    let (prowlarr_mock, _usenet) = wire_down_usenet(&rig.settings, &rig.staging).await;
    clock.advance(2 * HOUR);
    look().await;
    assert!(
        mock.search_texts().len() > searched,
        "look again really searched slskd"
    );
    assert!(
        !prowlarr_mock.calls().is_empty(),
        "look again really searched Prowlarr"
    );
    assert_eq!(
        task().await.search_job_id.as_deref(),
        Some(first.as_str()),
        "down Usenet indexer on look again must keep earlier list"
    );
    assert_eq!(
        rig.jobs
            .get(&owner, &first)
            .await
            .expect("job reads")
            .row
            .status,
        JobStatus::Completed
    );

    let picked = rig.jobs.pick(&owner, &first, 0, true).await;
    assert_eq!(picked.as_deref().ok(), Some(task_id), "{picked:?}");
    assert_eq!(task().await.candidate_index, Some(0));
    drop(rig.staging);
}

/// A look again that records nothing (here the task's plan does not read)
/// holds only the next look again, for a day: a pick from the list the
/// album is still parked on is fetched on the next pass.
#[tokio::test]
async fn a_pick_after_a_look_again_that_recorded_nothing_starts_at_once() {
    use droppedneedle_kernel::test_support::ManualClock;

    const HOUR: i64 = 3_600 * 1_000;
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![peer(
        "halfway",
        "@@music\\Massive Attack\\Blue Lines",
        &[0, 1],
    )]);
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let rig = rig_with(&mock, true, Arc::new(fixed_albums()), clock.clone(), None).await;
    let task_id = "0123456789abcdef0123456789abcd13";
    seed_task(
        &rig.journal,
        task_id,
        "user",
        Some(RELEASE),
        1_800_000_000.0,
    )
    .await;
    rig.worker.run_once(1).await;
    looks_settle(&rig.worker).await;
    let first = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists")
        .search_job_id
        .expect("parked on its look");
    let plan = rig
        .journal
        .read("test.plan", move |store| store.task_plan(task_id))
        .await
        .expect("plan reads");

    crate::common::library::TestSql::run_sql(
        rig.journal.db().db(),
        &format!("UPDATE download_tasks SET plan_json = 'unreadable' WHERE id = '{task_id}'"),
    )
    .expect("the plan is spoiled");
    let searched = mock.search_texts().len();
    clock.advance(25 * HOUR);
    rig.worker.run_once(2).await;
    looks_settle(&rig.worker).await;
    rig.journal
        .run("test.plan", move |store| {
            store.set_task_plan(task_id, &plan, 1_800_000_000.0)
        })
        .await
        .expect("the plan is put back");
    clock.advance(HOUR);
    rig.worker.run_once(3).await;
    looks_settle(&rig.worker).await;
    assert_eq!(
        mock.search_texts().len(),
        searched,
        "the next look again waits a day"
    );

    let owner = principal("u1");
    let picked = rig.jobs.pick(&owner, &first, 0, true).await;
    assert_eq!(picked.as_deref().ok(), Some(task_id), "{picked:?}");
    rig.worker.run_once(4).await;
    let handles = rig
        .journal
        .read_source_handles(
            task_id,
            &droppedneedle_acquire::downloads::SourceTag::Soulseek,
        )
        .await
        .expect("handles read");
    assert_eq!(handles.len(), 1, "the pick is fetched at once: {handles:?}");
    drop(rig.staging);
}

/// The mirror the other-edition test's catalog reads MusicBrainz at.
const MIRROR: &str = "http://mb.test/ws/2";

/// The preferred edition: the album's four tracks and a fifth.
fn preferred_edition(id: &str) -> AlbumRelease {
    let mut release = album();
    release.id = id.to_owned();
    release.tracks.push(AlbumTrack {
        disc: 1,
        position: 5,
        title: "Hymn of the Big Wheel".to_owned(),
        duration_seconds: Some(396.0),
        recording_mbid: "aaaaaaaa-0000-4000-8000-000000000009".to_owned(),
        release_track_mbid: "bbbbbbbb-0000-4000-8000-000000000009".to_owned(),
        isrcs: Vec::new(),
    });
    release
}

/// Script `wire` with release group `group` listing `editions` (id and
/// track count) and no release index, and `fits` as a release holding the
/// album's four tracks.
fn script_group(
    wire: &droppedneedle_providers::test_support::ScriptedWire,
    group: &str,
    editions: &[(&str, u32)],
    fits: &str,
) {
    use droppedneedle_providers::executor::Method;
    use droppedneedle_providers::test_support::Scripted;
    let answer = |body: Value| Scripted::Answer {
        status: 200,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: body.to_string().into_bytes(),
    };
    let releases: Vec<Value> = editions
        .iter()
        .map(|(id, count)| {
            json!({"id": id, "title": "Blue Lines", "status": "Official",
                   "media": [{"position": 1, "format": "CD", "track-count": count}]})
        })
        .collect();
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release-group/{group}"),
        answer(
            json!({"id": group, "title": "Blue Lines", "primary-type": "Album",
                      "releases": releases}),
        ),
    );
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release"),
        answer(json!({"count": 0, "offset": 0, "releases": []})),
    );
    let tracks: Vec<Value> = TITLES
        .iter()
        .enumerate()
        .map(|(index, (title, length))| {
            let ms = (*length * 1000.0) as u64;
            json!({"id": format!("cccccccc-0000-4000-8000-00000000000{index}"),
                   "position": index + 1, "number": (index + 1).to_string(),
                   "title": title, "length": ms,
                   "recording": {"id": format!("aaaaaaaa-0000-4000-8000-00000000000{index}"),
                                 "title": title, "length": ms}})
        })
        .collect();
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release/{fits}"),
        answer(
            json!({"id": fits, "title": "Blue Lines", "status": "Official",
                      "media": [{"position": 1, "format": "CD", "track-count": 4,
                                 "tracks": tracks}]}),
        ),
    );
}

/// One look at a download of the album in group `group`, in a fresh rig
/// whose catalog reads MusicBrainz through `wire`, the slskd mock
/// answering with `folder`. The album prefers `edition`, or a person chose
/// it when `pinned`. Answers the task, its plan and its search.
async fn look_once(
    mock: &MockSlskd,
    wire: &Arc<droppedneedle_providers::test_support::ScriptedWire>,
    folder: Value,
    group: &'static str,
    edition: &'static str,
    pinned: bool,
) -> (
    droppedneedle_acquire::downloads::store::TaskRow,
    droppedneedle_acquire::downloads::TaskPlan,
    Option<JobPayload>,
) {
    let mut albums = fixed_albums();
    albums
        .releases
        .insert(edition.to_owned(), preferred_edition(edition));
    mock.script_responses(vec![folder]);
    let rig = rig_with(
        mock,
        true,
        Arc::new(albums),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        Some(wire.clone()),
    )
    .await;
    let task_id = "0123456789abcdef0123456789abcd11";
    rig.journal
        .run("test.seed", move |store| {
            store.insert_task(
                &NewTask {
                    id: task_id.to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Massive Attack".to_owned(),
                    album_title: "Blue Lines".to_owned(),
                    release_group_mbid: group.to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_000.0,
            )?;
            store.set_task_details(
                task_id,
                &TaskDetails {
                    release_mbid: pinned.then(|| edition.to_owned()),
                    year: Some(1991),
                    ..TaskDetails::default()
                },
                1_000.0,
            )?;
            if pinned {
                return Ok(());
            }
            let plan = droppedneedle_acquire::downloads::TaskPlan {
                release_mbid: Some(edition.to_owned()),
                expected_tracks: droppedneedle_acquire::target::expected_tracks(
                    &preferred_edition(edition),
                ),
                release_preferred: true,
                ..Default::default()
            };
            store.set_task_plan(task_id, &plan, 1_000.0)
        })
        .await
        .expect("task seeds");
    rig.worker.run_once(1).await;
    looks_settle(&rig.worker).await;
    let (task, plan) = rig
        .journal
        .read("test.task", move |store| {
            Ok((
                store.get_task(task_id)?.expect("task exists"),
                store.task_plan(task_id)?,
            ))
        })
        .await
        .expect("task reads");
    let payload = match task.search_job_id.as_deref() {
        Some(job_id) => {
            rig.jobs
                .get(&principal("u1"), job_id)
                .await
                .expect("job reads")
                .payload
        }
        None => None,
    };
    (task, plan, payload)
}

/// With an edition that is only preferred and no folder fitting it, a
/// Soulseek folder that holds every track of another edition of the album
/// is taken by itself, and the download prefers that edition, still as a
/// preference. The same folder parks for an edition a person chose, a
/// folder whose quality the search does not show is not taken, and a look
/// reads at most four other editions' tracklists.
#[tokio::test]
async fn a_folder_holding_another_edition_whole_is_taken_for_a_preference() {
    const PREFERRED: &str = "55555555-5555-4555-8555-555555555555";
    const OTHER: &str = "66666666-6666-4666-8666-666666666666";
    const WIDE: &str = "77777777-7777-4777-8777-777777777777";
    let mock = MockSlskd::start().await.expect("mock starts");
    let wire = Arc::new(droppedneedle_providers::test_support::ScriptedWire::new());
    script_group(&wire, GROUP, &[(PREFERRED, 5), (OTHER, 4)], OTHER);
    let misses: Vec<String> = (0..5)
        .map(|index| format!("88888888-8888-4888-8888-88888888888{index}"))
        .collect();
    let mut wide: Vec<(&str, u32)> = vec![(PREFERRED, 5)];
    wide.extend(misses.iter().map(|id| (id.as_str(), 4)));
    script_group(&wire, WIDE, &wide, OTHER);
    for id in &misses {
        wire.on(
            droppedneedle_providers::executor::Method::Get,
            &format!("{MIRROR}/release/{id}"),
            droppedneedle_providers::test_support::Scripted::Answer {
                status: 404,
                headers: Vec::new(),
                body: br#"{"error": "Not Found"}"#.to_vec(),
            },
        );
    }
    let complete = peer(
        "complete",
        "@@music\\Massive Attack\\Blue Lines",
        &[0, 1, 2, 3],
    );
    let mut unknown_quality = complete.clone();
    for file in unknown_quality["files"].as_array_mut().expect("files") {
        let mp3 = file["filename"]
            .as_str()
            .expect("name")
            .replace(".flac", ".mp3");
        file["filename"] = json!(mp3);
        file["extension"] = json!("mp3");
        file["bitDepth"] = Value::Null;
    }
    let reads = |id: &str| {
        let path = format!("/ws/2/release/{id}");
        wire.sent()
            .iter()
            .filter(|sent| sent.url.path() == path)
            .count()
    };

    let (task, plan, payload) =
        look_once(&mock, &wire, complete.clone(), GROUP, PREFERRED, false).await;
    assert_eq!(task.candidate_index, Some(0), "the folder is taken");
    assert_eq!(
        (plan.release_mbid.as_deref(), plan.release_preferred),
        (Some(OTHER), true),
        "the edition it holds is preferred, not pinned"
    );
    let payload = payload.expect("the search is kept");
    assert_eq!(
        (payload.release_mbid.as_deref(), payload.tracks_total),
        (Some(OTHER), Some(4))
    );
    assert_eq!(payload.candidates[0].view.tier, CandidateTier::Recommended);

    let (task, _, _) = look_once(&mock, &wire, complete.clone(), GROUP, PREFERRED, true).await;
    assert!(
        task.search_job_id.is_some(),
        "a chosen edition waits for a pick"
    );
    assert_eq!(task.candidate_index, None);

    let (task, _, _) = look_once(&mock, &wire, unknown_quality, GROUP, PREFERRED, false).await;
    assert!(
        task.search_job_id.is_some(),
        "an unshown quality waits for a pick"
    );
    assert_eq!(task.candidate_index, None);

    let (task, _, _) = look_once(&mock, &wire, complete, WIDE, PREFERRED, false).await;
    assert_eq!(task.candidate_index, None, "nothing fits the editions read");
    let tried: usize = misses.iter().map(|id| reads(id)).sum();
    assert_eq!(tried, 4, "four other editions are read, no more");
}

/// Park `task_id` on a recorded search `job_id` with nothing picked.
async fn park_on_search(journal: &Journal, task_id: &'static str, job_id: &str) {
    let recorded = JobStore::new(journal.db().clone())
        .record_review(
            NewJob {
                id: job_id.to_owned(),
                user_id: "u1".to_owned(),
                artist_name: "Massive Attack".to_owned(),
                album_title: "Blue Lines".to_owned(),
                year: Some(1991),
                release_group_mbid: Some(GROUP.to_owned()),
                release_mbid: Some(RELEASE.to_owned()),
            },
            JobPayload {
                release_mbid: Some(RELEASE.to_owned()),
                release_preferred: false,
                edition_mode: Some(droppedneedle_acquire::edition::EditionMode::Pinned),
                tracks_total: Some(4),
                policy_revision: None,
                candidates: Vec::new(),
            },
            task_id,
            ReviewOutcome::Park,
            None,
        )
        .await
        .expect("review records");
    assert!(recorded, "{task_id} is parked on its search");
}

/// An upgrade never waits for a pick: when its look finds no recommended
/// copy it stops with "no better copy", nothing is fetched, and the album
/// rests under the upgrade back-off. One parked before this rule settles
/// the same way on the next pass, unless a person's request joined it: that
/// one waits for their pick, as any request does.
#[tokio::test]
async fn an_upgrade_with_no_recommended_copy_settles_instead_of_waiting() {
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![peer(
        "halfway",
        "@@music\\Massive Attack\\Blue Lines",
        &[0, 1],
    )]);
    let rig = rig(&mock, true).await;
    let looked = "0123456789abcdef0123456789abcdea";
    seed_album_task(&rig.journal, looked, "upgrade").await;
    let parked = "0123456789abcdef0123456789abcdeb";
    let joined = "0123456789abcdef0123456789abcdec";
    for (task_id, job_id) in [
        (parked, "fedcba9876543210fedcba9876543210"),
        (joined, "fedcba9876543210fedcba9876543211"),
    ] {
        seed_album_task(&rig.journal, task_id, "upgrade").await;
        park_on_search(&rig.journal, task_id, job_id).await;
    }
    rig.journal
        .db()
        .write("test.request", |tx| {
            tx.execute(
                "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
                 album_title, requested_at, status, user_id, download_task_id, request_kind) \
                 VALUES (?1, ?1, 'Massive Attack', 'Blue Lines', 1, 'downloading', 'u1', ?2, \
                 'album')",
                [GROUP, joined],
            )?;
            Ok(())
        })
        .await
        .expect("a request joins the upgrade");

    let mut updates = rig.events.subscribe("u1");
    rig.worker.run_once(1).await;
    look_finishes(&mut updates, &rig.worker).await;
    rig.worker.run_once(2).await;

    let waiting = rig
        .journal
        .read_task(joined)
        .await
        .expect("task reads")
        .expect("task exists");
    assert_eq!(
        waiting.status.as_str(),
        "queued",
        "a person's request waits"
    );
    let mut finished_at = 0.0_f64;
    for task_id in [looked, parked] {
        let task = rig
            .journal
            .read_task(task_id)
            .await
            .expect("task reads")
            .expect("task exists");
        assert_eq!(task.status.as_str(), "cancelled", "{task_id}");
        assert_eq!(task.outcome_code, Some(Reason::NoBetterCopy), "{task_id}");
        assert!(
            rig.journal
                .read_source_handles(
                    task_id,
                    &droppedneedle_acquire::downloads::SourceTag::Soulseek
                )
                .await
                .expect("handles read")
                .is_empty(),
            "nothing fetched for {task_id}"
        );
        finished_at = finished_at.max(task.completed_at.expect("settled"));
    }
    let now = finished_at as i64 + 60;
    let resting = UpgradeWorklist::new(rig.journal.db().clone())
        .list_resting(now)
        .await
        .expect("worklist reads");
    assert!(resting.contains(GROUP), "the album rests after the settle");
    drop(rig.staging);
}

/// A pick while another download of the same album is running is refused
/// as busy, and nothing of it is kept: the job stays open and no download
/// starts from it.
#[tokio::test]
async fn pick_is_refused_while_the_album_downloads() {
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let store = JobStore::new(db.clone());
    let task = |id: &str| NewTask {
        id: id.to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Massive Attack".to_owned(),
        album_title: "Blue Lines".to_owned(),
        release_group_mbid: GROUP.to_owned(),
        origin: "user".to_owned(),
        retry_count: 0,
    };
    store
        .insert(NewJob {
            id: "job-busy".to_owned(),
            user_id: "u1".to_owned(),
            artist_name: "Massive Attack".to_owned(),
            album_title: "Blue Lines".to_owned(),
            year: Some(1991),
            release_group_mbid: Some(GROUP.to_owned()),
            release_mbid: Some(RELEASE.to_owned()),
        })
        .await
        .expect("job inserts");
    let finished = store
        .finish(
            "job-busy",
            JobStatus::Completed,
            JobPayload::default(),
            None,
        )
        .await
        .expect("job finishes");
    assert!(finished);
    let running = task("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    Journal::new(db.clone(), quiet_ticks())
        .run("test.seed", move |store| {
            store.insert_task(&running, 1_000.0)
        })
        .await
        .expect("running download seeds");

    let refused = store
        .pick(
            "job-busy",
            PickedTask {
                task: task("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
                details: TaskDetails::default(),
                preferred_release: None,
                source: "soulseek".to_owned(),
                username: Some("complete".to_owned()),
                candidate_index: 0,
                quality_waived: false,
                picker: droppedneedle_acquire::downloads::queue_rows::Viewer {
                    user_id: "u1".to_owned(),
                    admin: false,
                },
                searched_at: 1_000.0,
            },
        )
        .await
        .expect("pick answers");
    assert_eq!(refused, Err(PickRefusal::AlbumBusy));
    let job = store
        .get("job-busy")
        .await
        .expect("job reads")
        .expect("job exists");
    assert_eq!(job.status, JobStatus::Completed);
    assert_eq!(
        store.picked_task("job-busy").await.expect("task reads"),
        None
    );
}

const KEPT_GROUP: &str = "6d0b7a1e-0000-4000-8000-000000000041";
const KEPT_RELEASE: &str = "6d0b7a1e-0000-4000-8000-000000000042";

/// One Soulseek peer's copy of the one-track album `Dummy`: the folder it
/// shares, the album its file is tagged with and the bitrate the search
/// shows.
struct Copy {
    username: &'static str,
    folder: &'static str,
    album_tag: &'static str,
    bitrate: Option<i32>,
    file: KeptFile,
}

/// The file a peer shares.
#[derive(Clone, Copy)]
struct KeptFile {
    /// Its name, which says its format.
    name: &'static str,
    fixture: &'static str,
}

impl KeptFile {
    const MP3: Self = Self {
        name: "01 - Mysterons.mp3",
        fixture: "mp3_full_01.mp3",
    };
    /// An MP3 at about 192 kbps, which [`gap_policy`] does not list.
    const GAP_MP3: Self = Self {
        fixture: "management_full.mp3",
        ..Self::MP3
    };
    const OGG: Self = Self {
        name: "01 - Mysterons.ogg",
        fixture: "management_full.ogg",
    };
}

/// The search service and a worker that lands into a real library, over
/// the slskd mock whose peers share `copies` (each already downloaded
/// into the mock's folder), under the download policy `saved`.
struct KeptRig {
    jobs: Arc<SearchJobs>,
    worker: Arc<DownloadWorker>,
    journal: Arc<Journal>,
    db: AcquireDb,
    music: std::path::PathBuf,
    events: EventHub,
    _mock: MockSlskd,
    _platform: droppedneedle_kernel::platform::Platform,
}

async fn kept_rig_with(copies: &[Copy], saved: Value) -> KeptRig {
    use crate::acquire_landing::{Releases, land_file, length_ms, release};
    use crate::common::TestPlatform;
    use crate::common::library::{every_priority, library_at};
    use droppedneedle_acquire::landing::LandingService;
    use droppedneedle_acquire::landing::library::LibraryLanding;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::identify::sources::ReleaseSource;
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let config = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("key"))
            .expect("config"),
    );
    let platform = TestPlatform::on(db.db(), &dir)
        .settings(config)
        .build()
        .await;
    let (library, _) = library_at(&platform);
    let music = dir.join("music");
    std::fs::create_dir_all(&music).expect("music root");
    library
        .scans
        .add_root(
            Some("music".to_owned()),
            music.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("root adds");

    let downloads = dir.join("slskd");
    let mut peers = Vec::new();
    let mut length = None;
    for copy in copies {
        let file = land_file(
            &downloads.join(copy.folder),
            copy.file.name,
            copy.file.fixture,
            "Mysterons",
            1,
        );
        save_tags(
            &file,
            &[TagEdit::new(
                TagField::Album,
                vec![copy.album_tag.to_owned()],
            )],
        )
        .expect("album tag");
        length = length_ms(&file);
        let size = std::fs::metadata(&file).expect("file").len();
        let mut entry = json!({
            "filename": format!("@@music\\Portishead\\{}\\{}", copy.folder, copy.file.name),
            "size": size, "extension": copy.file.name.rsplit('.').next(),
            "length": length.map(|ms| ms as f64 / 1000.0),
        });
        if let Some(bitrate) = copy.bitrate {
            entry["bitRate"] = json!(bitrate);
        }
        peers.push(json!({
            "username": copy.username, "hasFreeUploadSlot": true, "uploadSpeed": 1_000_000,
            "queueLength": 0, "fileCount": 1, "lockedFileCount": 0, "lockedFiles": [],
            "token": 1, "files": [entry],
        }));
    }
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(peers);

    let edition = release(KEPT_RELEASE, KEPT_GROUP, &["Mysterons"], &[length]);
    let mut albums = FixedAlbums::default();
    albums.releases.insert(
        KEPT_RELEASE.to_owned(),
        AlbumRelease {
            id: KEPT_RELEASE.to_owned(),
            title: "Dummy".to_owned(),
            release_group_mbid: KEPT_GROUP.to_owned(),
            artist: "Portishead".to_owned(),
            various_artists: false,
            year: Some(1994),
            barcode: None,
            tracks: vec![AlbumTrack {
                disc: 1,
                position: 1,
                title: "Mysterons".to_owned(),
                duration_seconds: length.map(|ms| ms as f64 / 1000.0),
                recording_mbid: edition.tracks[0].recording_id.clone(),
                release_track_mbid: edition.tracks[0].id.clone(),
                isrcs: Vec::new(),
            }],
        },
    );
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![edition]));

    let band = dir.join("band");
    std::fs::create_dir_all(&band).expect("settings dir");
    std::fs::write(
        band.join("config.json"),
        json!({"download_policy": saved}).to_string(),
    )
    .expect("config.json");
    let settings = droppedneedle_acquire::test_support::scratch_settings(&band).expect("settings");

    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let landing = Arc::new(LandingService::new(
        journal.clone(),
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
        settings.live(),
        dir.join("held"),
        settings.live(),
        settings.live(),
    ));
    let targets = Arc::new(droppedneedle_acquire::target::Targets::new(
        journal.clone(),
        Arc::new(albums),
        crate::common::bundles::closed_catalog(journal.db().db()).await,
    ));
    save_slskd(&settings, &mock.base_url());
    // Each pick is the source's own, on the pass that asks for it.
    review_off_in(&settings);
    let events = EventHub::new();
    let worker = worker_with(
        &platform,
        crate::common::bundles::idle_host(&platform, library.core.clone()),
        journal.clone(),
        &settings,
        downloads,
        targets.clone(),
        landing,
        Default::default(),
        events.clone(),
    );
    let jobs = Arc::new(SearchJobs::new(
        JobStore::new(db.clone()),
        worker.clone(),
        targets,
        Arc::new(QuotaLedger::unlimited(db.clone()).expect("quota ledger")),
        events.clone(),
    ));
    KeptRig {
        jobs,
        worker,
        journal,
        db,
        music,
        events,
        _mock: mock,
        _platform: platform,
    }
}

impl KeptRig {
    /// Search for `Dummy` as `owner` and wait for the search to finish.
    async fn search(&self, owner: &Principal) -> (String, JobPayload) {
        let mut updates = self.events.subscribe(owner.user_id());
        let started = self
            .jobs
            .start(
                owner,
                AlbumSearch {
                    artist_name: "Portishead".to_owned(),
                    album_title: "Dummy".to_owned(),
                    year: Some(1994),
                    release_group_mbid: Some(KEPT_GROUP.to_owned()),
                    release_mbid: Some(KEPT_RELEASE.to_owned()),
                },
            )
            .await
            .expect("search starts");
        let StartOutcome::Searching(job_id) = started else {
            panic!("nothing was searched: {started:?}");
        };
        let view = tokio::time::timeout(crate::common::PATIENCE, async {
            loop {
                let view = self.jobs.get(owner, &job_id).await.expect("job reads");
                if view.row.status != JobStatus::Searching {
                    break view;
                }
                updates.next().await.expect("the hub stays open");
            }
        })
        .await
        .expect("the search settles");
        (job_id, view.payload.expect("candidates decode"))
    }

    /// Run worker passes until the task settles.
    async fn settle(&self, task_id: &str) -> droppedneedle_acquire::downloads::store::TaskRow {
        for pass in 1..12 {
            self.worker.run_once(pass).await;
            self.worker.wait_for_landings().await;
            let task = self
                .journal
                .read_task(task_id)
                .await
                .expect("task reads")
                .expect("task exists");
            if task.status.is_terminal() {
                return task;
            }
        }
        panic!("task {task_id} never settled");
    }

    /// A queued album download nobody picked a copy for.
    async fn automatic_task(&self) -> String {
        let task_id = "0123456789abcdef0123456789abcdef";
        self.journal
            .run("test.seed", move |store| {
                store.insert_task(
                    &NewTask {
                        id: task_id.to_owned(),
                        user_id: "u1".to_owned(),
                        artist_name: "Portishead".to_owned(),
                        album_title: "Dummy".to_owned(),
                        release_group_mbid: KEPT_GROUP.to_owned(),
                        origin: "user".to_owned(),
                        retry_count: 0,
                    },
                    1_000.0,
                )?;
                store.set_task_details(
                    task_id,
                    &TaskDetails {
                        release_mbid: Some(KEPT_RELEASE.to_owned()),
                        year: Some(1994),
                        ..TaskDetails::default()
                    },
                    1_000.0,
                )
            })
            .await
            .expect("task seeds");
        task_id.to_owned()
    }

    /// Each held file's reason and state.
    fn held_files(&self) -> Vec<(String, String)> {
        self.db.db().rows(
            "SELECT reason, state FROM acquire_held_files ORDER BY id",
            [],
        )
    }

    fn task_count(&self) -> i64 {
        self.db.db().one("SELECT COUNT(*) FROM download_tasks", [])
    }
}

/// A copy outside the saved settings (an MP3 outside a lossless-only band,
/// an OGG the default recipe does not list) is listed with its reason.
/// Picking it without a confirm answers 409 and starts nothing; with the
/// confirm, the download fetches it and its files are imported.
#[tokio::test]
async fn a_confirmed_pick_keeps_a_copy_outside_the_settings() {
    let mp3 = Copy {
        username: "mp3peer",
        folder: "Dummy (MP3)",
        album_tag: "Dummy",
        bitrate: Some(320),
        file: KeptFile::MP3,
    };
    let lossless_only = json!({"quality_min": "lossless", "quality_max": "lossless"});
    for (case, copy, policy, extension) in [
        ("an mp3 outside the band", mp3, lossless_only, "mp3"),
        ("an unlisted ogg", OGG_FOLDER, default_policy(), "ogg"),
    ] {
        let username = copy.username;
        let rig = kept_rig_with(&[copy], policy).await;
        let owner = principal("u1");
        let (job_id, payload) = rig.search(&owner).await;
        let listed: Vec<_> = payload
            .candidates
            .iter()
            .map(|c| (c.view.username.clone(), c.view.tier, c.view.refusal.clone()))
            .collect();
        assert_eq!(
            listed,
            [(
                Some(username.to_owned()),
                CandidateTier::Refused,
                vec![CandidateRefusal::QualityOutsideRange]
            )],
            "{case}"
        );

        let refused = rig
            .jobs
            .pick(&owner, &job_id, 0, false)
            .await
            .expect_err("an unconfirmed pick is refused");
        assert!(
            matches!(
                refused,
                SearchJobError::PolicyBreak(CandidateRefusal::QualityOutsideRange)
            ),
            "{case}"
        );
        let answer = droppedneedle_kernel::error::ApiError::from(refused);
        assert_eq!(
            (answer.status().as_u16(), answer.code()),
            (409, "CONFLICT"),
            "{case}"
        );
        assert_eq!(rig.task_count(), 0, "{case}: no download starts");
        let view = rig.jobs.get(&owner, &job_id).await.expect("job reads");
        assert_eq!(
            view.row.status,
            JobStatus::Completed,
            "{case}: the search stays open"
        );

        let task_id = rig
            .jobs
            .pick(&owner, &job_id, 0, true)
            .await
            .expect("a confirmed pick starts");
        let task = rig.settle(&task_id).await;
        assert_eq!(
            task.status.as_str(),
            "completed",
            "{case}: {:?}",
            task.error_message
        );
        assert_eq!(
            crate::acquire_landing::files_under(&rig.music, extension).len(),
            1,
            "{case}: the picked files are in the library"
        );
    }
}

/// A confirmed pick covers only the attempt that fetched it. When that
/// attempt fails, the failover's folder (whose quality the search did not
/// show) lands MP3 files the recipe does not list, and they are held.
#[tokio::test]
async fn a_failover_after_a_confirmed_pick_is_held_to_the_recipe() {
    let rig = kept_rig_with(
        &[
            Copy {
                username: "picked",
                album_tag: "Third",
                ..OGG_FOLDER
            },
            Copy {
                username: "fallback",
                folder: "Dummy (web)",
                album_tag: "Dummy",
                bitrate: None,
                file: KeptFile::GAP_MP3,
            },
        ],
        gap_policy(),
    )
    .await;
    let owner = principal("u1");
    let (job_id, payload) = rig.search(&owner).await;
    let listed: Vec<_> = payload
        .candidates
        .iter()
        .map(|c| (c.view.username.clone(), c.view.tier))
        .collect();
    assert_eq!(
        listed,
        [
            (Some("fallback".to_owned()), CandidateTier::Possible),
            (Some("picked".to_owned()), CandidateTier::Refused),
        ]
    );
    let task_id = rig
        .jobs
        .pick(&owner, &job_id, 1, true)
        .await
        .expect("a confirmed pick starts");
    rig.settle(&task_id).await;

    let handles: Vec<SourceHandle> = rig
        .journal
        .read_source_handles(
            &task_id,
            &droppedneedle_acquire::downloads::SourceTag::Soulseek,
        )
        .await
        .expect("handles read")
        .iter()
        .map(|json| serde_json::from_str(json).expect("handle decodes"))
        .collect();
    let attempts: Vec<_> = handles
        .iter()
        .map(|handle| (handle.username.as_str(), handle.pinned))
        .collect();
    assert_eq!(attempts, [("picked", true), ("fallback", false)]);
    let reasons: Vec<Option<String>> = rig.db.db().column(
        "SELECT reason_code FROM download_import_decisions WHERE task_id = ?1 \
         ORDER BY decided_at",
        rusqlite::params![&task_id],
    );
    assert_eq!(
        reasons.last().cloned().flatten().as_deref(),
        Some("format_not_listed"),
        "{reasons:?}"
    );
    assert!(
        crate::acquire_landing::files_under(&rig.music, "mp3").is_empty(),
        "nothing outside the band was kept"
    );
}

/// A folder whose bitrate the search does not show.
const GAP_FOLDER: Copy = Copy {
    username: "gappeer",
    folder: "Dummy (MP3)",
    album_tag: "Dummy",
    bitrate: None,
    file: KeptFile::GAP_MP3,
};

const OGG_FOLDER: Copy = Copy {
    username: "oggpeer",
    folder: "Dummy (OGG)",
    album_tag: "Dummy",
    bitrate: Some(320),
    file: KeptFile::OGG,
};

/// The default policy lists FLAC and MP3 at 320, which an OGG at 320 reaches
/// by tier alone.
fn default_policy() -> Value {
    json!({"quality_min": "mp3_320", "quality_max": "lossless"})
}

/// MP3 at 320 and above, or below 192: an MP3 at 192 to 319 is inside the
/// band but between the steps. A search that shows no bitrate cannot tell.
fn gap_policy() -> Value {
    json!({"quality_recipe": [
        {"format": "mp3", "quality": "320_plus"},
        {"format": "mp3", "quality": "below_192"},
    ]})
}

/// An automatic download with only an OGG folder to take starts nothing and
/// says why, in the task's own reason.
#[tokio::test]
async fn an_automatic_download_takes_no_format_the_recipe_does_not_list() {
    let rig = kept_rig_with(&[OGG_FOLDER], default_policy()).await;
    let task = rig.automatic_task().await;
    let task = rig.settle(&task).await;

    assert_eq!(task.status.as_str(), "failed", "{:?}", task.error_message);
    assert_eq!(
        task.outcome_code.map(|reason| reason.code()),
        Some("nothing_allowed")
    );
    let attempts: i64 = rig
        .db
        .db()
        .one("SELECT COUNT(*) FROM download_attempts", []);
    assert_eq!(attempts, 0, "nothing was fetched");
}

/// Files that turn out to be a quality the recipe does not list are held,
/// not placed, and the release is not tried again.
#[tokio::test]
async fn an_unlisted_landing_is_held_not_placed() {
    let rig = kept_rig_with(&[GAP_FOLDER], gap_policy()).await;
    let task = rig.automatic_task().await;
    let task = rig.settle(&task).await;

    assert_eq!(task.status.as_str(), "failed", "{:?}", task.error_message);
    assert_eq!(
        task.outcome_code.map(|reason| reason.code()),
        Some("format_not_listed")
    );
    assert!(
        crate::acquire_landing::files_under(&rig.music, "mp3").is_empty(),
        "nothing is placed"
    );
    assert_eq!(rig.held_files(), [("format_not_listed", "held")].map(owned));
    let blocked: i64 = rig
        .db
        .db()
        .one("SELECT COUNT(*) FROM download_quarantine", []);
    assert!(blocked > 0, "the release is not tried again");
}

/// An album keeps one held set of unlisted copies: the second landing copies
/// nothing. A complete allowed import then discards the set and says so.
#[tokio::test]
async fn an_album_holds_one_unlisted_set_until_a_complete_copy_lands() {
    let rig = kept_rig_with(
        &[
            Copy {
                username: "a-gap",
                ..GAP_FOLDER
            },
            Copy {
                username: "b-gap",
                folder: "Dummy (MP3 2)",
                ..GAP_FOLDER
            },
            Copy {
                username: "c-320",
                folder: "Dummy (MP3 320)",
                file: KeptFile::MP3,
                ..GAP_FOLDER
            },
        ],
        gap_policy(),
    )
    .await;
    let task = rig.automatic_task().await;
    let task = rig.settle(&task).await;
    assert_eq!(
        task.status.as_str(),
        "completed",
        "{:?}",
        task.error_message
    );

    let decisions: Vec<(Option<String>, i64, Option<String>)> = rig.db.db().rows(
        "SELECT reason_code, files_held, detail FROM download_import_decisions \
         ORDER BY decided_at",
        [],
    );
    let held: Vec<_> = decisions
        .iter()
        .map(|(code, held, _)| (code.as_deref(), *held))
        .collect();
    assert_eq!(
        held,
        [
            (Some("format_not_listed"), 1),
            (Some("format_not_listed"), 0),
            (None, 0),
        ]
    );
    // The import that ended the held set says so where its download shows.
    assert_eq!(
        decisions[2].2.as_deref(),
        Some("Removed the held copy not in your quality settings")
    );
    assert_eq!(
        crate::acquire_landing::files_under(&rig.music, "mp3").len(),
        1
    );
    assert_eq!(
        rig.held_files(),
        [("format_not_listed", "discarded")].map(owned)
    );
}

fn owned((reason, state): (&str, &str)) -> (String, String) {
    (reason.to_owned(), state.to_owned())
}

#[tokio::test]
async fn fit_other_edition_checks_cached_first_clones_across_editions_and_preserves_full_hits() {
    use droppedneedle_providers::executor::Method;
    use droppedneedle_providers::test_support::Scripted;

    const FIT_GROUP: &str = "99999999-9999-4999-8999-999999999991";
    const ED_INITIAL: &str = "99999999-0000-4000-8000-000000000001";
    const ED_A_MP3: &str = "99999999-0000-4000-8000-000000000002";
    const ED_B_FLAC: &str = "99999999-0000-4000-8000-000000000003";

    let answer = |body: Value| Scripted::Answer {
        status: 200,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: body.to_string().into_bytes(),
    };
    let make_tracks = |count: usize| -> Vec<Value> {
        TITLES[..count]
            .iter()
            .enumerate()
            .map(|(index, (title, length))| {
                let ms = (*length * 1000.0) as u64;
                json!({
                    "id": format!("dddddddd-0000-4000-8000-00000000000{index}"),
                    "position": index + 1,
                    "number": (index + 1).to_string(),
                    "title": title,
                    "length": ms,
                    "recording": {
                        "id": format!("eeeeeeee-0000-4000-8000-00000000000{index}"),
                        "title": title,
                        "length": ms
                    }
                })
            })
            .collect()
    };

    let wire = Arc::new(droppedneedle_providers::test_support::ScriptedWire::new());
    let editions = json!([
        {"id": ED_INITIAL, "title": "Blue Lines", "status": "Official", "country": "US", "date": "1991",
         "release-group": {"id": FIT_GROUP},
         "media": [{"position": 1, "format": "Digital Media", "track-count": 5}]},
        {"id": ED_A_MP3, "title": "Blue Lines", "status": "Official", "country": "US", "date": "1991",
         "release-group": {"id": FIT_GROUP},
         "media": [{"position": 1, "format": "CD", "track-count": 4}]},
        {"id": ED_B_FLAC, "title": "Blue Lines", "status": "Official", "country": "GB", "date": "1991",
         "release-group": {"id": FIT_GROUP},
         "media": [{"position": 1, "format": "CD", "track-count": 3}]}
    ]);
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release-group/{FIT_GROUP}"),
        answer(json!({"id": FIT_GROUP, "title": "Blue Lines", "primary-type": "Album", "releases": editions})),
    );
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release"),
        answer(json!({"count": 3, "offset": 0, "releases": editions})),
    );
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release/{ED_A_MP3}"),
        answer(json!({"id": ED_A_MP3, "title": "Blue Lines", "status": "Official",
                      "media": [{"position": 1, "format": "CD", "track-count": 4, "tracks": make_tracks(4)}]})),
    );
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release/{ED_B_FLAC}"),
        answer(json!({"id": ED_B_FLAC, "title": "Blue Lines", "status": "Official",
                      "media": [{"position": 1, "format": "CD", "track-count": 3, "tracks": make_tracks(3)}]})),
    );

    let mock = MockSlskd::start().await.expect("mock starts");
    // Peer A: 4-track MP3 320 matching ED_A_MP3 (listed first in edition order).
    let mut mp3_peer = peer("peer-mp3", "@@music\\MA\\Blue Lines MP3", &[0, 1, 2, 3]);
    for file in mp3_peer["files"].as_array_mut().unwrap() {
        let name = file["filename"].as_str().unwrap().replace(".flac", ".mp3");
        file["filename"] = json!(name);
        file["extension"] = json!("mp3");
        file["bitDepth"] = Value::Null;
        file["bitRate"] = json!(320);
    }
    // Peer B: 3-track 24-bit FLAC matching ED_B_FLAC (higher recipe quality!).
    let mut flac_peer = peer("peer-flac24", "@@music\\MA\\Blue Lines 24bit", &[0, 1, 2]);
    for file in flac_peer["files"].as_array_mut().unwrap() {
        file["bitDepth"] = json!(24);
        file["sampleRate"] = json!(96_000);
    }
    mock.script_responses(vec![mp3_peer, flac_peer]);

    let mut albums = fixed_albums();
    albums
        .releases
        .insert(ED_INITIAL.to_owned(), preferred_edition(ED_INITIAL));
    let rig = rig_with(
        &mock,
        true,
        Arc::new(albums),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        Some(wire.clone()),
    )
    .await;

    // Manual search (SearchJobs::run) with release_mbid: None must run fit_other_edition,
    // score clones across editions, pick 24-bit FLAC (ED_B_FLAC) over MP3 (ED_A_MP3),
    // re-number candidate_index, and update JobPayload.release_mbid & tracks_total.
    let owner = principal("u1");
    let mut updates = rig.events.subscribe(owner.user_id());
    let StartOutcome::Searching(job_id) = rig
        .jobs
        .start(
            &owner,
            AlbumSearch {
                artist_name: "Massive Attack".to_owned(),
                album_title: "Blue Lines".to_owned(),
                year: Some(1991),
                release_group_mbid: Some(FIT_GROUP.to_owned()),
                release_mbid: None,
            },
        )
        .await
        .expect("manual search starts")
    else {
        panic!("expected Searching");
    };
    tokio::time::timeout(crate::common::PATIENCE, async {
        while rig
            .jobs
            .get(&owner, &job_id)
            .await
            .expect("job reads")
            .row
            .status
            == JobStatus::Searching
        {
            updates.next().await.expect("events open");
        }
    })
    .await
    .expect("manual search finishes");

    let view = rig.jobs.get(&owner, &job_id).await.expect("job reads");
    assert!(
        !view.edition_pinned(),
        "manual search without release_mbid must stay unpinned"
    );
    let payload = view.payload.expect("payload present");
    assert_eq!(
        payload.release_mbid.as_deref(),
        Some(ED_B_FLAC),
        "manual search fit_other_edition must pick the higher-quality 24-bit FLAC edition"
    );
    assert_eq!(
        payload.edition_mode(),
        droppedneedle_acquire::edition::EditionMode::AnyOfGroup
    );
    assert_eq!(payload.tracks_total, Some(3));
    assert_eq!(
        payload.candidates[0].view.username.as_deref(),
        Some("peer-flac24")
    );
    assert_eq!(payload.candidates[0].view.tier, CandidateTier::Recommended);
    for (idx, c) in payload.candidates.iter().enumerate() {
        assert_eq!(
            c.view.candidate_index, idx,
            "candidate_index must be sequential"
        );
    }

    // Re-running a second manual search on the same rig reuses the cached tracklist
    // of ED_B_FLAC (0 extra MusicBrainz release reads for ED_B_FLAC or ED_A_MP3).
    let release_reads = |id: &str| {
        let path = format!("/ws/2/release/{id}");
        wire.sent()
            .iter()
            .filter(|sent| sent.url.path() == path)
            .count()
    };
    let reads_before = release_reads(ED_B_FLAC);
    assert_eq!(reads_before, 1);
    let StartOutcome::Searching(job_id_2) = rig
        .jobs
        .start(
            &owner,
            AlbumSearch {
                artist_name: "Massive Attack".to_owned(),
                album_title: "Blue Lines".to_owned(),
                year: Some(1991),
                release_group_mbid: Some(FIT_GROUP.to_owned()),
                release_mbid: None,
            },
        )
        .await
        .expect("second manual search starts")
    else {
        panic!("expected Searching");
    };
    tokio::time::timeout(crate::common::PATIENCE, async {
        while rig
            .jobs
            .get(&owner, &job_id_2)
            .await
            .expect("job 2 reads")
            .row
            .status
            == JobStatus::Searching
        {
            updates.next().await.expect("events open");
        }
    })
    .await
    .expect("second manual search finishes");
    assert_eq!(
        release_reads(ED_B_FLAC),
        reads_before,
        "cached tracklist pass must spend 0 extra MB calls"
    );
    let view2 = rig.jobs.get(&owner, &job_id_2).await.expect("job 2 reads");
    assert_eq!(
        view2.payload.expect("payload 2").release_mbid.as_deref(),
        Some(ED_B_FLAC)
    );

    // Verify ListedFolder retains full folder_hits even if initial pick.files was
    // trimmed to 1 file (e.g. 1-track only_paired), and fit_edition rebuilds self.pin
    // and self.view.files from Candidate::from_folder(pick).
    {
        use droppedneedle_acquire::downloads::plan::ExpectedTrack;
        use droppedneedle_acquire::edition::EditionMode;
        use droppedneedle_acquire::search_jobs::candidates::{Candidate, Pin};
        use droppedneedle_acquire::slskd::folders::{RankRequest, rank_listing};
        use droppedneedle_acquire::slskd::{DownloadPolicy, SearchResult};

        let four_hits: Vec<SearchResult> = TITLES
            .iter()
            .enumerate()
            .map(|(i, (title, len))| SearchResult {
                username: "full-peer".to_owned(),
                filename: format!("Music\\Blue Lines\\{:02} {title}.flac", i + 1),
                parent_directory: String::new(),
                size: 10_000,
                extension: "flac".to_owned(),
                bitrate: None,
                bit_depth: Some(16),
                sample_rate: Some(44_100),
                duration: Some(*len),
                has_free_slot: true,
                upload_speed: 500,
                queue_length: 0,
            })
            .collect();
        let one_track = [ExpectedTrack {
            track_number: 1,
            disc_number: 1,
            duration_seconds: Some(TITLES[0].1),
            recording_mbid: None,
            title: Some(TITLES[0].0.to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        }];
        let policy = DownloadPolicy::default();
        let no_cooldown = std::collections::HashSet::new();
        // Pinned 1-track initial ranking trims pick.files to 1 file via only_paired,
        // while pick.folder_hits keeps all 4 files!
        let mut pick = rank_listing(
            &four_hits,
            RankRequest {
                tracklist: &one_track,
                wanted: &[],
                single_track: false,
                artist_name: "Massive Attack",
                album_title: "Blue Lines",
                edition_mode: EditionMode::Pinned,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            },
            &policy,
        )
        .remove(0);
        assert_eq!(pick.files.len(), 1, "only_paired trims pick.files to 1");
        assert_eq!(pick.folder_hits.len(), 4, "folder_hits retains all 4 hits");
        // Mark as unfit for a 5-track edition so fit_edition runs against the 4-track edition.
        pick.total = 5;
        let mut candidate = Candidate::from_listed_folder(
            pick,
            &policy,
            "Massive Attack",
            "Blue Lines",
            false,
            None,
        );
        assert_eq!(candidate.listed_audio(), 4);
        assert_eq!(candidate.view.files.len(), 1);
        let four_tracks: Vec<ExpectedTrack> = TITLES
            .iter()
            .enumerate()
            .map(|(i, (title, len))| ExpectedTrack {
                track_number: (i + 1) as i64,
                disc_number: 1,
                duration_seconds: Some(*len),
                recording_mbid: None,
                title: Some((*title).to_owned()),
                release_track_mbid: None,
                isrcs: Vec::new(),
            })
            .collect();
        let quality = candidate.fit_edition(&four_tracks, EditionMode::AnyOfGroup);
        assert!(
            quality.is_some(),
            "4-track edition must fit full folder hits"
        );
        assert_eq!(
            candidate.view.files.len(),
            4,
            "fit_edition must rebuild view.files from Candidate::from_folder"
        );
        let Pin::Soulseek { files, .. } = &candidate.pin else {
            panic!("expected Soulseek pin");
        };
        assert_eq!(
            files.len(),
            4,
            "fit_edition must rebuild Pin::Soulseek.files from Candidate::from_folder"
        );
    }

    // Automatic review that parks on a preferred edition must keep JobPayload.release_mbid
    // populated while remaining AnyOfGroup (unpinned).
    let (_, _, parked_payload) = look_once(
        &mock,
        &wire,
        peer("partial", "@@music\\MA\\Blue Lines", &[0, 1]),
        FIT_GROUP,
        ED_INITIAL,
        false,
    )
    .await;
    let parked_payload = parked_payload.expect("parked payload present");
    assert_eq!(
        parked_payload.release_mbid.as_deref(),
        Some(ED_INITIAL),
        "parked review JobPayload must retain resolved reference release_mbid"
    );
    assert_eq!(
        parked_payload.edition_mode(),
        droppedneedle_acquire::edition::EditionMode::AnyOfGroup,
        "parked preferred review must stay AnyOfGroup"
    );
    assert!(!parked_payload.edition_pinned());
}

fn peer_hires(username: &str, folder: &str, queue_length: i64) -> Value {
    let files: Vec<Value> = TITLES
        .iter()
        .enumerate()
        .map(|(index, (title, length))| {
            json!({
                "filename": format!("{folder}\\0{} {title}.flac", index + 1),
                "size": 50_000_000,
                "extension": "flac",
                "bitDepth": 24,
                "sampleRate": 96_000,
                "length": length,
            })
        })
        .collect();
    json!({
        "username": username,
        "hasFreeUploadSlot": true,
        "uploadSpeed": 1_000_000,
        "queueLength": queue_length,
        "fileCount": files.len(),
        "lockedFileCount": 0,
        "files": files,
        "lockedFiles": [],
        "token": 1,
    })
}

fn peer_lossy(username: &str, folder: &str, ext: &str, bitrate: i32) -> Value {
    let files: Vec<Value> = TITLES
        .iter()
        .enumerate()
        .map(|(index, (title, length))| {
            json!({
                "filename": format!("{folder}\\0{} {title}.{ext}", index + 1),
                "size": 8_000_000,
                "extension": ext,
                "bitRate": bitrate,
                "length": length,
            })
        })
        .collect();
    json!({
        "username": username,
        "hasFreeUploadSlot": true,
        "uploadSpeed": 1_000_000,
        "queueLength": 0,
        "fileCount": files.len(),
        "lockedFileCount": 0,
        "files": files,
        "lockedFiles": [],
        "token": 1,
    })
}

async fn finish_manual_search(
    rig: &Rig,
    owner: &Principal,
    release_mbid: Option<&str>,
) -> (String, JobPayload) {
    let mut updates = rig.events.subscribe(owner.user_id());
    let StartOutcome::Searching(job_id) = rig
        .jobs
        .start(
            owner,
            AlbumSearch {
                artist_name: "Massive Attack".to_owned(),
                album_title: "Blue Lines".to_owned(),
                year: Some(1991),
                release_group_mbid: Some(GROUP.to_owned()),
                release_mbid: release_mbid.map(str::to_owned),
            },
        )
        .await
        .expect("manual search starts")
    else {
        panic!("expected Searching");
    };
    tokio::time::timeout(crate::common::PATIENCE, async {
        while rig
            .jobs
            .get(owner, &job_id)
            .await
            .expect("job reads")
            .row
            .status
            == JobStatus::Searching
        {
            updates.next().await.expect("events open");
        }
    })
    .await
    .expect("manual search finishes");
    let view = rig.jobs.get(owner, &job_id).await.expect("job reads");
    assert_eq!(view.row.status, JobStatus::Completed, "{:?}", view.row);
    (job_id, view.payload.expect("payload decodes"))
}

async fn fail_attempt(
    journal: &Journal,
    attempt_id: &str,
    task_id: &str,
    source: &str,
    candidate_index: i64,
    handle: &SourceHandle,
    at: f64,
) {
    use droppedneedle_acquire::downloads::state::AttemptState;
    let attempt_id = attempt_id.to_owned();
    let task_id = task_id.to_owned();
    let source = source.to_owned();
    let job_name = handle.job_name.clone();
    let handle_json = serde_json::to_string(handle).expect("handle encodes");
    journal
        .run("test.fail_attempt", move |store| {
            store.insert_attempt(
                &attempt_id,
                &task_id,
                &source,
                candidate_index,
                &job_name,
                &handle_json,
                AttemptState::Complete,
                at,
            )
        })
        .await
        .expect("attempt journals");
}

fn slskd_source_from_worker(
    worker: &DownloadWorker,
) -> Arc<dyn droppedneedle_acquire::downloads::sources::DownloadSource> {
    worker
        .sources_now()
        .into_iter()
        .find(|source| source.tag() == droppedneedle_acquire::downloads::SourceTag::Soulseek)
        .expect("slskd source configured")
}

/// A failover attempt within the 15-minute TTL reuses the next ranked
/// candidate from the completed search job with `handle.pinned == false`
/// and zero new slskd searches.
#[tokio::test]
async fn failover_reuses_fresh_search_job_candidates_without_live_search() {
    use droppedneedle_kernel::test_support::ManualClock;

    const MINUTE: i64 = 60 * 1_000;
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![
        peer_hires("peer_a", "@@music\\Massive Attack\\Blue Lines A", 0),
        peer_hires("peer_b", "@@music\\Massive Attack\\Blue Lines B", 2),
    ]);
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let rig = rig_with(&mock, false, Arc::new(fixed_albums()), clock.clone(), None).await;
    let owner = principal("u1");

    let (job_id, payload) = finish_manual_search(&rig, &owner, Some(RELEASE)).await;
    let peers: Vec<_> = payload
        .candidates
        .iter()
        .filter_map(|c| c.view.username.as_deref())
        .collect();
    assert_eq!(peers, ["peer_a", "peer_b"]);

    let task_id = rig
        .jobs
        .pick(&owner, &job_id, 0, false)
        .await
        .expect("pick starts task");
    let source = slskd_source_from_worker(&rig.worker);
    let first = source
        .enqueue(&task_id, 0)
        .await
        .expect("attempt 0 enqueues");
    assert_eq!(first.username, "peer_a");
    assert!(first.pinned);
    fail_attempt(
        &rig.journal,
        "att-0",
        &task_id,
        "soulseek",
        0,
        &first,
        1_800_000_010.0,
    )
    .await;

    // Advance past the 5-minute search cache TTL while staying within the
    // 15-minute job candidate TTL, and clear mock responses so a live search
    // could not succeed.
    clock.advance(6 * MINUTE);
    mock.script_responses(vec![]);
    let searches_before = mock.search_texts().len();

    let second = source
        .enqueue(&task_id, 1)
        .await
        .expect("attempt 1 reuses cached peer_b");
    assert_eq!(second.username, "peer_b");
    assert!(!second.pinned, "failover never sets pinned");
    assert_eq!(
        mock.search_texts().len(),
        searches_before,
        "failover must spend zero new slskd searches"
    );
    drop(rig.staging);
}

/// Tightening `DownloadPolicy` after a search job completes invalidates its
/// cached candidates on failover so a now-forbidden copy is never enqueued.
#[tokio::test]
async fn failover_invalidates_cached_candidates_after_download_policy_edit() {
    use droppedneedle_kernel::runtime_config::sections::recipe_for_range;
    use droppedneedle_kernel::test_support::ManualClock;

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![
        peer(
            "peer_flac",
            "@@music\\Massive Attack\\Blue Lines FLAC",
            &[0, 1, 2, 3],
        ),
        peer_lossy(
            "peer_mp3",
            "@@music\\Massive Attack\\Blue Lines MP3",
            "mp3",
            320,
        ),
    ]);
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let rig = rig_with(&mock, false, Arc::new(fixed_albums()), clock.clone(), None).await;
    let owner = principal("u1");

    let (job_id, payload) = finish_manual_search(&rig, &owner, Some(RELEASE)).await;
    let peers: Vec<_> = payload
        .candidates
        .iter()
        .filter_map(|c| c.view.username.as_deref())
        .collect();
    assert_eq!(peers, ["peer_flac", "peer_mp3"]);

    let task_id = rig
        .jobs
        .pick(&owner, &job_id, 0, false)
        .await
        .expect("pick starts task");
    let source = slskd_source_from_worker(&rig.worker);
    let first = source
        .enqueue(&task_id, 0)
        .await
        .expect("attempt 0 enqueues");
    assert_eq!(first.username, "peer_flac");
    fail_attempt(
        &rig.journal,
        "att-0",
        &task_id,
        "soulseek",
        0,
        &first,
        1_800_000_010.0,
    )
    .await;

    // Tighten DownloadPolicy to lossless-only; peer_mp3 is now forbidden.
    save_policy(&rig.settings, |policy| {
        policy.quality_min = "lossless".to_owned();
        policy.quality_max = "lossless".to_owned();
        policy.quality_recipe = recipe_for_range("lossless", "lossless", &[]);
    });
    mock.script_responses(vec![
        peer_lossy(
            "peer_mp3",
            "@@music\\Massive Attack\\Blue Lines MP3",
            "mp3",
            320,
        ),
        peer(
            "peer_live_flac",
            "@@music\\Massive Attack\\Blue Lines Fresh",
            &[0, 1, 2, 3],
        ),
    ]);
    let searches_before = mock.search_texts().len();

    let live_source = slskd_source_from_worker(&rig.worker);
    let second = live_source
        .enqueue(&task_id, 1)
        .await
        .expect("attempt 1 runs live search and picks lossless peer");
    assert_eq!(second.username, "peer_live_flac");
    assert!(!second.pinned);
    assert!(
        mock.search_texts().len() > searches_before,
        "policy edit must invalidate cached candidates and trigger live search"
    );

    // Layer 2 defense-in-depth when revision proof is absent (`policy_revision: None`):
    // a narrow FLAC recipe (Cd) must fall through to live search so full
    // depth/sample-rate metadata is checked instead of trusting CandidateFile.
    {
        use droppedneedle_acquire::downloads::sources::DownloadSource as _;
        use droppedneedle_acquire::slskd::{
            DownloadPolicy as SlskdPolicy, ReqwestSlskdHttp, SlskdClient, SlskdRepository,
        };
        use droppedneedle_acquire::sources::SlskdSource;
        use droppedneedle_kernel::runtime_config::sections::{
            QualityRecipeEntry, RecipeFormat, RecipeQuality,
        };

        let narrow_policy = SlskdPolicy {
            quality_min: "lossless".to_owned(),
            quality_max: "lossless".to_owned(),
            quality_recipe: vec![QualityRecipeEntry {
                format: RecipeFormat::Flac,
                quality: RecipeQuality::Cd,
                min_bitrate_kbps: None,
                max_bitrate_kbps: None,
                bit_depth: None,
                sample_rate_hz: None,
            }],
            search_timeout: std::time::Duration::from_secs(60),
            completion_grace: std::time::Duration::from_secs(60),
            poll_interval: std::time::Duration::from_millis(10),
            policy_revision: None,
            ..SlskdPolicy::default()
        };
        let repo = Arc::new(SlskdRepository::new(
            SlskdClient::new(ReqwestSlskdHttp::new(
                reqwest::Client::new(),
                &mock.base_url(),
                droppedneedle_testkit::slskd::MOCK_API_KEY,
            )),
            &mock.base_url(),
            droppedneedle_testkit::slskd::MOCK_API_KEY,
            rig.staging.join("unused-narrow-mount"),
            narrow_policy,
            clock.clone(),
        ));
        let narrow_source = SlskdSource::new(
            repo,
            rig.journal.clone(),
            crate::common::acquire::no_targets(&rig.journal).await,
        );
        mock.script_responses(vec![
            peer_hires("peer_24bit", "@@music\\Massive Attack\\Blue Lines 24", 0),
            peer(
                "peer_cd",
                "@@music\\Massive Attack\\Blue Lines CD",
                &[0, 1, 2, 3],
            ),
        ]);
        let before_narrow = mock.search_texts().len();
        let picked_cd = narrow_source
            .enqueue(&task_id, 1)
            .await
            .expect("narrow FLAC recipe without revision proof falls through to live search");
        assert_eq!(picked_cd.username, "peer_cd");
        assert!(
            mock.search_texts().len() > before_narrow,
            "narrow FLAC recipe with no revision proof must run live search"
        );
    }
    drop(rig.staging);
}

/// Failover skips refused candidates, respects TTL expiry (while preserving
/// manual picks on `source_index == 0`), bypasses cached failover on partial
/// refills, skips `candidate_index` even after cross-source hops mutate
/// `task.source`, advances automatic review picks into `Pinned.tail` when the
/// top pin is blocklisted, and never waives quality on Deemix `CachedFailover`.
#[tokio::test]
async fn failover_skips_refused_expired_and_mutated_source_initial_candidate() {
    use droppedneedle_acquire::deemix::client::DeemixClient;
    use droppedneedle_acquire::deemix::session::DeemixSession;
    use droppedneedle_acquire::deemix::source::{DeemixParts, DeemixSource};
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
    use droppedneedle_acquire::downloads::sources::{DownloadSource as _, SourceError};
    use droppedneedle_acquire::downloads::{ExpectedTrack, TaskPlan};
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_testkit::deemix::DeemixMock;
    use droppedneedle_testkit::usenet::serve_loopback;

    const MINUTE: i64 = 60 * 1_000;

    // (a) Candidate #1 is Refused (OGG 320); failover skips it and takes peer_good.
    {
        let mock = MockSlskd::start().await.expect("mock starts");
        mock.script_responses(vec![
            peer_hires("peer_a", "@@music\\Massive Attack\\Blue Lines A", 0),
            peer_lossy(
                "peer_ogg",
                "@@music\\Massive Attack\\Blue Lines OGG",
                "ogg",
                320,
            ),
            peer_hires("peer_good", "@@music\\Massive Attack\\Blue Lines Good", 3),
        ]);
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let rig = rig_with(&mock, false, Arc::new(fixed_albums()), clock.clone(), None).await;
        let owner = principal("u1");
        let (job_id, payload) = finish_manual_search(&rig, &owner, Some(RELEASE)).await;
        // Put the refused candidate at index 1 in the stored payload to verify
        // remaining_for_source filters refused candidates regardless of position.
        let mut reordered = payload.clone();
        let refused_pos = reordered
            .candidates
            .iter()
            .position(|c| c.is_refused())
            .expect("ogg candidate is refused");
        let refused_candidate = reordered.candidates.remove(refused_pos);
        reordered.candidates.insert(1, refused_candidate);
        for (i, c) in reordered.candidates.iter_mut().enumerate() {
            c.view.candidate_index = i;
        }
        let blob = serde_json::to_string(&reordered).expect("payload encodes");
        let job_id_sql = job_id.clone();
        rig.journal
            .db()
            .write("test.reorder", move |tx| {
                tx.execute(
                    "UPDATE search_jobs SET candidates_blob = ?1 WHERE id = ?2",
                    rusqlite::params![blob, job_id_sql],
                )?;
                Ok(())
            })
            .await
            .expect("payload updates");

        let task_id = rig
            .jobs
            .pick(&owner, &job_id, 0, false)
            .await
            .expect("pick starts");
        let source = slskd_source_from_worker(&rig.worker);
        let first = source.enqueue(&task_id, 0).await.expect("attempt 0");
        assert_eq!(first.username, "peer_a");
        fail_attempt(
            &rig.journal,
            "att-0",
            &task_id,
            "soulseek",
            0,
            &first,
            1_800_000_010.0,
        )
        .await;
        clock.advance(6 * MINUTE);
        mock.script_responses(vec![]);
        let searches_before = mock.search_texts().len();
        let second = source.enqueue(&task_id, 1).await.expect("attempt 1");
        assert_eq!(
            second.username, "peer_good",
            "(a) refused candidate skipped"
        );
        assert!(!second.pinned);
        assert_eq!(mock.search_texts().len(), searches_before);
        drop(rig.staging);
    }

    // (b) Advancing ManualClock > 15 min expires cached failover, while a
    // person's explicit pick on source_index == 0 still works after 25 min.
    {
        let mock = MockSlskd::start().await.expect("mock starts");
        mock.script_responses(vec![
            peer_hires("peer_a", "@@music\\Massive Attack\\Blue Lines A", 0),
            peer_hires("peer_b", "@@music\\Massive Attack\\Blue Lines B", 2),
        ]);
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let rig = rig_with(&mock, false, Arc::new(fixed_albums()), clock.clone(), None).await;
        let owner = principal("u1");
        let (job_id, _) = finish_manual_search(&rig, &owner, Some(RELEASE)).await;
        clock.advance(25 * MINUTE);
        mock.script_responses(vec![peer_hires(
            "peer_live",
            "@@music\\Massive Attack\\Blue Lines Fresh",
            0,
        )]);
        let task_id = rig
            .jobs
            .pick(&owner, &job_id, 0, false)
            .await
            .expect("late manual pick starts");
        let source = slskd_source_from_worker(&rig.worker);
        let searches_before_pick = mock.search_texts().len();
        let first = source
            .enqueue(&task_id, 0)
            .await
            .expect("manual pick ignores TTL");
        assert_eq!(first.username, "peer_a");
        assert!(first.pinned);
        assert_eq!(mock.search_texts().len(), searches_before_pick);
        fail_attempt(
            &rig.journal,
            "att-0",
            &task_id,
            "soulseek",
            0,
            &first,
            1_800_001_510.0,
        )
        .await;
        let searches_before_failover = mock.search_texts().len();
        let second = source
            .enqueue(&task_id, 1)
            .await
            .expect("expired failover runs live search");
        assert_eq!(second.username, "peer_live");
        assert!(!second.pinned);
        assert!(
            mock.search_texts().len() > searches_before_failover,
            "(b) >15m expired failover must run live search"
        );
        drop(rig.staging);
    }

    // (c) Partial refill bypasses cached failover and runs a live search.
    {
        let mock = MockSlskd::start().await.expect("mock starts");
        mock.script_responses(vec![
            peer_hires("peer_a", "@@music\\Massive Attack\\Blue Lines A", 0),
            peer_hires("peer_b", "@@music\\Massive Attack\\Blue Lines B", 2),
        ]);
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let rig = rig_with(&mock, false, Arc::new(fixed_albums()), clock.clone(), None).await;
        let owner = principal("u1");
        let (job_id, _) = finish_manual_search(&rig, &owner, Some(RELEASE)).await;
        let task_id = rig
            .jobs
            .pick(&owner, &job_id, 0, false)
            .await
            .expect("pick starts");
        let source = slskd_source_from_worker(&rig.worker);
        let first = source.enqueue(&task_id, 0).await.expect("attempt 0");
        fail_attempt(
            &rig.journal,
            "att-0",
            &task_id,
            "soulseek",
            0,
            &first,
            1_800_000_010.0,
        )
        .await;
        let task_id_refill = task_id.clone();
        rig.journal
            .run("test.partial", move |store| {
                store.record_import_decision(&ImportDecisionRow {
                    task_id: task_id_refill,
                    outcome: ImportOutcome::Partial,
                    files_imported: 2,
                    checks_json: "[]".to_owned(),
                    missing_positions: "[[1,3],[1,4]]".to_owned(),
                    decided_at: 1_800_000_020.0,
                    ..Default::default()
                })
            })
            .await
            .expect("partial records");
        clock.advance(6 * MINUTE);
        mock.script_responses(vec![peer_hires(
            "peer_refill",
            "@@music\\Massive Attack\\Blue Lines Refill",
            0,
        )]);
        let searches_before = mock.search_texts().len();
        let second = source
            .enqueue(&task_id, 1)
            .await
            .expect("refill runs live search");
        assert_eq!(second.username, "peer_refill");
        assert_eq!(
            second.filenames.len(),
            2,
            "refill fetches only missing tracks"
        );
        assert!(
            mock.search_texts().len() > searches_before,
            "(c) partial refill must run live search"
        );
        drop(rig.staging);
    }

    // (d) Cross-source hop mutates task.source away from soulseek; returning to
    // soulseek on source_index > 0 still skips candidate_index (peer_a).
    {
        let mock = MockSlskd::start().await.expect("mock starts");
        mock.script_responses(vec![
            peer_hires("peer_a", "@@music\\Massive Attack\\Blue Lines A", 0),
            peer_hires("peer_b", "@@music\\Massive Attack\\Blue Lines B", 2),
        ]);
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let rig = rig_with(&mock, false, Arc::new(fixed_albums()), clock.clone(), None).await;
        let owner = principal("u1");
        let (job_id, _) = finish_manual_search(&rig, &owner, Some(RELEASE)).await;
        let task_id = rig
            .jobs
            .pick(&owner, &job_id, 0, false)
            .await
            .expect("pick starts");
        let task_id_hop = task_id.clone();
        rig.journal
            .run("test.hop", move |store| {
                store.set_task_source(&task_id_hop, "usenet", None, 1_800_000_010.0)
            })
            .await
            .expect("task.source mutates");
        clock.advance(6 * MINUTE);
        mock.script_responses(vec![]);
        let searches_before = mock.search_texts().len();
        let source = slskd_source_from_worker(&rig.worker);
        // No tried Soulseek attempts recorded in journal: ONLY candidate_index
        // skipping via payload.candidates[0].view.source can prevent re-picking peer_a!
        let second = source
            .enqueue(&task_id, 1)
            .await
            .expect("returns to soulseek skipping candidate 0");
        assert_eq!(
            second.username, "peer_b",
            "(d) mutated task.source must not re-pick initial candidate_index"
        );
        assert!(!second.pinned);
        assert_eq!(mock.search_texts().len(), searches_before);
        drop(rig.staging);
    }

    // (e) Automatic review pick whose pin (#0) is blocklisted advances directly
    // into Pinned.tail (#1) with zero live search.
    {
        let mock = MockSlskd::start().await.expect("mock starts");
        mock.script_responses(vec![
            peer_hires("peer_a", "@@music\\Massive Attack\\Blue Lines A", 0),
            peer_hires("peer_b", "@@music\\Massive Attack\\Blue Lines B", 2),
        ]);
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let rig = rig_with(&mock, true, Arc::new(fixed_albums()), clock.clone(), None).await;
        let task_id = "0123456789abcdef0123456789abcd21";
        seed_task(
            &rig.journal,
            task_id,
            "user",
            Some(RELEASE),
            1_800_000_000.0,
        )
        .await;
        rig.worker.run_once(1).await;
        looks_settle(&rig.worker).await;
        let reviewed = rig
            .journal
            .read_task(task_id)
            .await
            .expect("task reads")
            .expect("task exists");
        assert_eq!(reviewed.candidate_index, Some(0));
        assert!(!reviewed.picked_by_person);

        // Blocklist peer_a's files before enqueueing attempt 0.
        let job_id = reviewed.search_job_id.clone().expect("reviewed job");
        let job_row = JobStore::new(rig.journal.db().clone())
            .get(&job_id)
            .await
            .expect("job reads")
            .expect("job exists");
        let payload = JobPayload::decode(&job_row.blob).expect("payload decodes");
        let droppedneedle_acquire::search_jobs::candidates::Pin::Soulseek {
            username, files, ..
        } = &payload.candidates[0].pin
        else {
            panic!("expected soulseek pin");
        };
        assert_eq!(username, "peer_a");
        let blocked_identities: Vec<String> = files
            .iter()
            .map(|f| {
                droppedneedle_acquire::downloads::quarantine::canonical_soulseek_identity(&format!(
                    "{username}/{}",
                    f.filename
                ))
            })
            .collect();
        rig.journal
            .run("test.block_pin", move |store| {
                for identity in blocked_identities {
                    store.record_quarantine(
                        "soulseek",
                        &identity,
                        "manual",
                        None,
                        Some(GROUP),
                        1_800_000_010.0,
                        86_400.0,
                    )?;
                }
                Ok(())
            })
            .await
            .expect("blocklist seeds");

        clock.advance(6 * MINUTE);
        mock.script_responses(vec![]);
        let searches_before = mock.search_texts().len();
        let source = slskd_source_from_worker(&rig.worker);
        let enqueued = source
            .enqueue(task_id, 0)
            .await
            .expect("(e) blocklisted review pin advances into Pinned.tail");
        assert_eq!(enqueued.username, "peer_b");
        assert!(!enqueued.pinned);
        assert_eq!(mock.search_texts().len(), searches_before);
        drop(rig.staging);
    }

    // (f) Deemix CachedFailover never sets waived = true even when the task was
    // picked_by_person with quality_waived = true on attempt 0.
    {
        let mock = DeemixMock::new();
        mock.offer_saved_login();
        {
            let mut state = mock.state();
            state.connect["settingsData"]["settings"]["overwriteFile"] = json!("y");
            state.connect_signed_in["settingsData"]["settings"]["overwriteFile"] = json!("y");
        }
        let (deemix_base, _deemix_guard) =
            serve_loopback(mock.router()).await.expect("Deemix mock");
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let scratch = AcquireDb::scratch().expect("scratch db");
        let db = AcquireDb::new(scratch.db().clone(), clock.clone());
        db.add_user("u1", "U", "user").await.expect("user seeds");
        let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
        let settings_dir = crate::common::ScratchDir::new("deemix-waive-settings");
        let settings =
            droppedneedle_acquire::test_support::scratch_settings(&settings_dir).expect("settings");
        let mount = crate::common::ScratchDir::new("deemix-waive-mount");
        let factory = HttpClientFactory::new().expect("http factory");
        let client = DeemixClient::new(
            factory.no_redirect().clone(),
            &deemix_base,
            Arc::new(DeemixSession::new()),
            std::time::Duration::from_secs(10),
        )
        .expect("deemix client");
        let source = DeemixSource::new(DeemixParts {
            client,
            journal: journal.clone(),
            targets: crate::common::acquire::no_targets(&journal).await,
            policy: settings.live(),
            downloads_mount: mount.to_path_buf(),
            neighbours: Arc::new(|| Some(Vec::new())),
            clock: clock.clone(),
            memory: Arc::default(),
        });

        let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deemix/tracklist_album.json");
        let tracklist_json: Value =
            serde_json::from_str(&std::fs::read_to_string(fixture_path).expect("fixture"))
                .expect("json");
        let tracks: Vec<ExpectedTrack> = tracklist_json["tracks"]
            .as_array()
            .expect("tracks")
            .iter()
            .map(|t| ExpectedTrack {
                track_number: t["track_position"].as_i64().expect("pos"),
                disc_number: t["disk_number"].as_i64().expect("disc"),
                duration_seconds: t["duration"].as_f64(),
                recording_mbid: None,
                title: t["title_short"].as_str().map(str::to_owned),
                release_track_mbid: None,
                isrcs: vec![t["isrc"].as_str().expect("isrc").to_owned()],
            })
            .collect();
        let task_plan = TaskPlan {
            release_mbid: Some("rel-in-rainbows".to_owned()),
            expected_tracks: tracks,
            quality_waived: true,
            ..TaskPlan::default()
        };
        let task_id = "t-deemix-waive";
        journal
            .run("test.seed_deemix", move |store| {
                store.insert_task(
                    &NewTask {
                        id: task_id.to_owned(),
                        user_id: "u1".to_owned(),
                        artist_name: "Radiohead".to_owned(),
                        album_title: "In Rainbows".to_owned(),
                        release_group_mbid: "rg-in-rainbows".to_owned(),
                        origin: "user".to_owned(),
                        retry_count: 0,
                    },
                    1_800_000_000.0,
                )?;
                store.set_task_plan(task_id, &task_plan, 1_800_000_000.0)
            })
            .await
            .expect("task seeds");
        let cand0: droppedneedle_acquire::search_jobs::candidates::Candidate =
            serde_json::from_value(json!({
                "view": {
                    "candidate_index": 0, "source": "deezer", "title": "Radiohead - In Rainbows",
                    "tier": "refused", "note": {"code": "complete", "text": "complete"},
                    "refusal": ["quality_outside_range"],
                    "files": [], "file_count": 10, "size_bytes": 0,
                },
                "pin": {"kind": "release", "identity": "deezer:album:14880659"},
            }))
            .expect("cand0");
        let cand1: droppedneedle_acquire::search_jobs::candidates::Candidate =
            serde_json::from_value(json!({
                "view": {
                    "candidate_index": 1, "source": "deezer", "title": "Radiohead - In Rainbows",
                    "tier": "recommended", "note": {"code": "complete", "text": "complete"},
                    "refusal": [],
                    "files": [], "file_count": 10, "size_bytes": 0,
                },
                "pin": {"kind": "release", "identity": "deezer:album:14880659"},
            }))
            .expect("cand1");
        let jobs = JobStore::new(db.clone());
        jobs.insert(NewJob {
            id: "job-deemix-waive".to_owned(),
            user_id: "u1".to_owned(),
            artist_name: "Radiohead".to_owned(),
            album_title: "In Rainbows".to_owned(),
            year: Some(2007),
            release_group_mbid: Some("rg-in-rainbows".to_owned()),
            release_mbid: Some("rel-in-rainbows".to_owned()),
        })
        .await
        .expect("job inserts");
        let current_rev = settings.revision("download_policy");
        jobs.finish(
            "job-deemix-waive",
            JobStatus::Completed,
            JobPayload {
                candidates: vec![cand0, cand1],
                policy_revision: Some(current_rev),
                ..JobPayload::default()
            },
            None,
        )
        .await
        .expect("job finishes");
        journal
            .run("test.link_deemix", |store| {
                store.link_candidate(
                    task_id,
                    "deezer",
                    None,
                    "job-deemix-waive",
                    0,
                    true,
                    1_800_000_000.0,
                )
            })
            .await
            .expect("link");

        // Free account only gives MP3 128; default policy requires >= MP3 320.
        // On source_index == 1 (CachedFailover), quality_waived must NOT apply.
        let err = source
            .enqueue(task_id, 1)
            .await
            .expect_err("(f) CachedFailover must not waive quality on Deemix");
        assert!(
            matches!(err, SourceError::Unavailable(_)),
            "expected Unavailable (quality refused), got {err:?}"
        );
        assert_eq!(mock.calls_to("/api/addToQueue").len(), 0);
        drop(settings_dir);
        drop(mount);
    }
}

/// Cross-source failover from Soulseek to Deemix reuses the cached Deezer
/// album ID from the fresh search job without calling `/api/search`.
#[tokio::test]
async fn cross_source_failover_reuses_cached_other_source_candidates() {
    use droppedneedle_acquire::deemix::client::DeemixClient;
    use droppedneedle_acquire::deemix::session::DeemixSession;
    use droppedneedle_acquire::deemix::source::{DeemixParts, DeemixSource};
    use droppedneedle_acquire::downloads::sources::DownloadSource as _;
    use droppedneedle_acquire::downloads::{ExpectedTrack, TaskPlan};
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::runtime_config::sections::{DownloadPolicy, recipe_for_range};
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_testkit::deemix::DeemixMock;
    use droppedneedle_testkit::usenet::serve_loopback;

    let mock = DeemixMock::new();
    mock.offer_saved_login();
    {
        let mut state = mock.state();
        state.connect["settingsData"]["settings"]["overwriteFile"] = json!("y");
        state.connect_signed_in["settingsData"]["settings"]["overwriteFile"] = json!("y");
    }
    let (deemix_base, _deemix_guard) = serve_loopback(mock.router()).await.expect("Deemix mock");
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let scratch = AcquireDb::scratch().expect("scratch db");
    let db = AcquireDb::new(scratch.db().clone(), clock.clone());
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let settings_dir = crate::common::ScratchDir::new("deemix-cross-settings");
    let settings =
        droppedneedle_acquire::test_support::scratch_settings(&settings_dir).expect("settings");
    // Allow MP3 128 for the free Deemix mock account.
    let mut policy = (**settings.live::<DownloadPolicy>().read().expect("policy")).clone();
    policy.quality_min = "low".to_owned();
    policy.quality_recipe = recipe_for_range("low", "lossless", &[]);
    settings.save_blocking(policy).expect("policy saves");

    let mount = crate::common::ScratchDir::new("deemix-cross-mount");
    let factory = HttpClientFactory::new().expect("http factory");
    let client = DeemixClient::new(
        factory.no_redirect().clone(),
        &deemix_base,
        Arc::new(DeemixSession::new()),
        std::time::Duration::from_secs(10),
    )
    .expect("deemix client");
    let source = DeemixSource::new(DeemixParts {
        client,
        journal: journal.clone(),
        targets: crate::common::acquire::no_targets(&journal).await,
        policy: settings.live(),
        downloads_mount: mount.to_path_buf(),
        neighbours: Arc::new(|| Some(Vec::new())),
        clock: clock.clone(),
        memory: Arc::default(),
    });

    let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/deemix/tracklist_album.json");
    let tracklist_json: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_path).expect("fixture"))
            .expect("json");
    let tracks: Vec<ExpectedTrack> = tracklist_json["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|t| ExpectedTrack {
            track_number: t["track_position"].as_i64().expect("pos"),
            disc_number: t["disk_number"].as_i64().expect("disc"),
            duration_seconds: t["duration"].as_f64(),
            recording_mbid: None,
            title: t["title_short"].as_str().map(str::to_owned),
            release_track_mbid: None,
            isrcs: vec![t["isrc"].as_str().expect("isrc").to_owned()],
        })
        .collect();
    let task_plan = TaskPlan {
        release_mbid: Some("rel-in-rainbows".to_owned()),
        expected_tracks: tracks,
        ..TaskPlan::default()
    };
    let task_id = "t-cross-source";
    journal
        .run("test.seed_cross", move |store| {
            store.insert_task(
                &NewTask {
                    id: task_id.to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Radiohead".to_owned(),
                    album_title: "In Rainbows".to_owned(),
                    release_group_mbid: "rg-in-rainbows".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_800_000_000.0,
            )?;
            store.set_task_plan(task_id, &task_plan, 1_800_000_000.0)
        })
        .await
        .expect("task seeds");

    // Search job holds Soulseek (#0) + Deezer (#1).
    let slskd_cand: droppedneedle_acquire::search_jobs::candidates::Candidate =
        serde_json::from_value(json!({
            "view": {
                "candidate_index": 0, "source": "soulseek", "title": "In Rainbows",
                "tier": "recommended", "note": {"code": "complete", "text": "complete"},
                "username": "peer_a", "files": [], "file_count": 10, "size_bytes": 100_000,
            },
            "pin": {
                "kind": "soulseek", "username": "peer_a", "folder": "@@music\\In Rainbows",
                "files": [{"filename": "@@music\\In Rainbows\\01.flac", "size": 10_000}],
            },
        }))
        .expect("slskd cand");
    let deezer_cand: droppedneedle_acquire::search_jobs::candidates::Candidate =
        serde_json::from_value(json!({
            "view": {
                "candidate_index": 1, "source": "deezer", "title": "Radiohead - In Rainbows",
                "tier": "recommended", "note": {"code": "complete", "text": "complete"},
                "files": [], "file_count": 10, "size_bytes": 0,
            },
            "pin": {"kind": "release", "identity": "deezer:album:14880659"},
        }))
        .expect("deezer cand");
    let jobs = JobStore::new(db.clone());
    jobs.insert(NewJob {
        id: "job-cross".to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Radiohead".to_owned(),
        album_title: "In Rainbows".to_owned(),
        year: Some(2007),
        release_group_mbid: Some("rg-in-rainbows".to_owned()),
        release_mbid: Some("rel-in-rainbows".to_owned()),
    })
    .await
    .expect("job inserts");
    let current_rev = settings.revision("download_policy");
    let payload = JobPayload {
        candidates: vec![slskd_cand, deezer_cand],
        policy_revision: Some(current_rev),
        ..JobPayload::default()
    };
    jobs.finish("job-cross", JobStatus::Completed, payload, None)
        .await
        .expect("job finishes");

    journal
        .run("test.link_cross", |store| {
            store.link_candidate(
                task_id,
                "soulseek",
                Some("peer_a"),
                "job-cross",
                0,
                true,
                1_800_000_000.0,
            )
        })
        .await
        .expect("link");

    // Soulseek exhausted -> Deemix enters at source_index == 0 and reuses the
    // cached Deezer album ID without calling /api/search.
    let handle = source
        .enqueue(task_id, 0)
        .await
        .expect("cross-source failover enqueues cached Deezer album");
    assert_eq!(handle.release_identity, "deezer:album:14880659");
    assert!(
        !handle.pinned,
        "cross-source cached failover must not set pinned"
    );
    assert_eq!(
        mock.calls_to("/api/search").len(),
        0,
        "cross-source failover must not re-search Deezer"
    );
    assert_eq!(mock.calls_to("/api/addToQueue").len(), 1);
    drop(settings_dir);
    drop(mount);
}

/// Cached failover advances immediately past an offline peer to the next
/// cached candidate in the same pass without backoff or live search.
#[tokio::test]
async fn cached_failover_advances_past_offline_peer_without_backoff() {
    use droppedneedle_kernel::test_support::ManualClock;

    const MINUTE: i64 = 60 * 1_000;
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![
        peer_hires("peer_a", "@@music\\Massive Attack\\Blue Lines A", 0),
        peer_hires("peer_b", "@@music\\Massive Attack\\Blue Lines B", 1),
        peer_hires("peer_c", "@@music\\Massive Attack\\Blue Lines C", 2),
    ]);
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let rig = rig_with(&mock, false, Arc::new(fixed_albums()), clock.clone(), None).await;
    let owner = principal("u1");

    let (job_id, payload) = finish_manual_search(&rig, &owner, Some(RELEASE)).await;
    let peers: Vec<_> = payload
        .candidates
        .iter()
        .filter_map(|c| c.view.username.as_deref())
        .collect();
    assert_eq!(peers, ["peer_a", "peer_b", "peer_c"]);

    let task_id = rig
        .jobs
        .pick(&owner, &job_id, 0, false)
        .await
        .expect("pick starts");
    let source = slskd_source_from_worker(&rig.worker);
    let first = source.enqueue(&task_id, 0).await.expect("attempt 0");
    assert_eq!(first.username, "peer_a");
    fail_attempt(
        &rig.journal,
        "att-0",
        &task_id,
        "soulseek",
        0,
        &first,
        1_800_000_010.0,
    )
    .await;

    mock.set_offline_peers(&["peer_b"]);
    clock.advance(6 * MINUTE);
    mock.script_responses(vec![]);
    let searches_before = mock.search_texts().len();

    let second = source
        .enqueue(&task_id, 1)
        .await
        .expect("cached failover advances past offline peer_b to peer_c");
    assert_eq!(second.username, "peer_c");
    assert!(!second.pinned);
    assert_eq!(
        mock.search_texts().len(),
        searches_before,
        "advancing past offline cached peer must spend zero new slskd searches"
    );
    drop(rig.staging);
}

/// A failover that walks the cached candidates passes over another peer's
/// folder with the same files as a copy this task's landing held as a weak
/// match, as the live search does (#897).
#[tokio::test]
async fn cached_failover_passes_over_a_copy_of_the_tasks_weak_match_folder() {
    use droppedneedle_acquire::downloads::canonical_soulseek_identity;
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
    use droppedneedle_kernel::test_support::ManualClock;

    const MINUTE: i64 = 60 * 1_000;
    let mock = MockSlskd::start().await.expect("mock starts");
    // peer_b shares the same files (names and sizes) as peer_a; peer_c
    // differs in one file's size.
    let mut peer_c = peer_hires("peer_c", "@@music\\Massive Attack\\Blue Lines C", 2);
    peer_c["files"][1]["size"] = 51_000_000.into();
    mock.script_responses(vec![
        peer_hires("peer_a", "@@music\\Massive Attack\\Blue Lines A", 0),
        peer_hires("peer_b", "@@music\\Massive Attack\\Blue Lines B", 1),
        peer_c,
    ]);
    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let rig = rig_with(&mock, false, Arc::new(fixed_albums()), clock.clone(), None).await;
    let owner = principal("u1");

    let (job_id, payload) = finish_manual_search(&rig, &owner, Some(RELEASE)).await;
    let peers: Vec<_> = payload
        .candidates
        .iter()
        .filter_map(|c| c.view.username.as_deref())
        .collect();
    assert_eq!(peers, ["peer_a", "peer_b", "peer_c"]);

    let task_id = rig
        .jobs
        .pick(&owner, &job_id, 0, false)
        .await
        .expect("pick starts");
    let source = slskd_source_from_worker(&rig.worker);
    let first = source.enqueue(&task_id, 0).await.expect("attempt 0");
    assert_eq!(first.username, "peer_a");
    fail_attempt(
        &rig.journal,
        "att-0",
        &task_id,
        "soulseek",
        0,
        &first,
        1_800_000_010.0,
    )
    .await;
    // The landing held peer_a's folder as a weak match; the worker
    // blocklisted its files.
    let held_task = task_id.clone();
    let held = first.clone();
    rig.journal
        .run("test.weak_match", move |store| {
            store.record_import_decision(&ImportDecisionRow {
                task_id: held_task,
                attempt_id: Some("att-0".to_owned()),
                outcome: ImportOutcome::Held,
                reason_code: Some(Reason::WeakMatch),
                checks_json: "[]".to_owned(),
                missing_positions: "[]".to_owned(),
                decided_at: 1_800_000_020.0,
                ..Default::default()
            })?;
            for file in &held.filenames {
                store.record_quarantine(
                    "soulseek",
                    &canonical_soulseek_identity(&format!("{}/{file}", held.username)),
                    "verify_failed",
                    None,
                    Some(GROUP),
                    1_800_000_020.0,
                    7.0 * 86_400.0,
                )?;
            }
            Ok(())
        })
        .await
        .expect("weak match records");

    clock.advance(6 * MINUTE);
    mock.script_responses(vec![]);
    let searches_before = mock.search_texts().len();

    let second = source
        .enqueue(&task_id, 1)
        .await
        .expect("cached failover goes on to peer_c");
    assert_eq!(
        second.username, "peer_c",
        "peer_b holds the task's weak-match copy"
    );
    assert_eq!(
        mock.search_texts().len(),
        searches_before,
        "the cached list is walked without a new search"
    );
    drop(rig.staging);
}

fn mp3_peer(username: &str, folder: &str, bitrate: i32, upload_speed: i64) -> Value {
    let files: Vec<Value> = TITLES
        .iter()
        .enumerate()
        .map(|(index, (title, length))| {
            json!({
                "filename": format!("{folder}\\0{} {title}.mp3", index + 1),
                "size": 10_000_000,
                "extension": "mp3",
                "bitRate": bitrate,
                "sampleRate": 44_100,
                "length": length,
            })
        })
        .collect();
    json!({
        "username": username,
        "hasFreeUploadSlot": true,
        "uploadSpeed": upload_speed,
        "queueLength": 0,
        "fileCount": files.len(),
        "lockedFileCount": 0,
        "files": files,
        "lockedFiles": [],
        "token": 1,
    })
}

async fn seed_library_held_tier(db: &AcquireDb, group_mbid: &str, format: &str, bitrate: i64) {
    let group_mbid = group_mbid.to_owned();
    let format = format.to_owned();
    db.write("test.seed_library_held_tier", move |tx| {
        tx.execute_batch(
            "INSERT OR IGNORE INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar-ma', 'Massive Attack', 'massive attack', 'group', 0, 0);
             INSERT OR IGNORE INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, album_artist_name, grouping_source, created_at, updated_at)
               VALUES ('al-bl', 'r1', 'al-bl', 'Blue Lines', 'blue lines', 'ar-ma', 'Massive Attack', 'automatic', 0, 0);",
        )?;
        tx.execute(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, bit_rate, ingest_source,
               imported_at, membership_source, availability, embedded_release_group_mbid)
               VALUES ('tr-bl-1', 'al-bl', 'r1', '/m/01.mp3', '01.mp3', 'h-bl-1', 1, 0, 's',
                 'Safe From Harm', 'safe from harm', 'Blue Lines', 'blue lines', ?1, ?2,
                 'scan', 0, 'automatic', 'indexed', ?3)",
            rusqlite::params![format, bitrate, group_mbid],
        )?;
        Ok(())
    })
    .await
    .expect("library seeds");
}

fn recording_plugin_host(
    platform: &droppedneedle_kernel::platform::Platform,
    library: droppedneedle_library::wiring::LibraryCore,
) -> (
    Arc<droppedneedle_plugins::host::PluginHost>,
    Arc<crate::common::plugin_fakes::FakeConnection>,
) {
    let folder = platform.config.plugins_dir().join("recorder");
    std::fs::create_dir_all(&folder).expect("plugin folder");
    std::fs::write(
        folder.join("plugin.toml"),
        "[plugin]\n\
         name = \"recorder\"\n\
         version = \"1.0.0\"\n\
         api_version = 2\n\
         entrypoint = \"plugin:Recorder\"\n\
         capabilities = [\"subscriber\"]\n",
    )
    .expect("manifest");
    let recorder = Arc::new(crate::common::plugin_fakes::FakeConnection::new());
    recorder.answer(
        droppedneedle_plugins::protocol::methods::EVENT,
        Ok(json!({"ok": true})),
    );
    let launcher = Arc::new(crate::common::plugin_fakes::FakeLauncher::new());
    launcher.insert("recorder", recorder.clone());
    let host = droppedneedle_plugins::host::PluginHost::new(
        platform.config.plugins_dir(),
        platform.settings.clone(),
        launcher,
        droppedneedle_plugins::wiring::tick_store(platform),
        library,
    );
    host.load_all();
    assert!(
        host.get("recorder").is_some(),
        "recorder subscriber plugin must load"
    );
    std::fs::create_dir_all(host.data_dir("recorder")).expect("data dir");
    host.update_settings("recorder", true, std::collections::HashMap::new())
        .expect("recorder enabled");
    (host, recorder)
}

fn recorded_event_count(
    recorder: &crate::common::plugin_fakes::FakeConnection,
    kind: &str,
) -> usize {
    recorder
        .calls_to(droppedneedle_plugins::protocol::methods::EVENT)
        .iter()
        .filter(|params| params.get("kind").and_then(Value::as_str) == Some(kind))
        .count()
}

async fn wait_reviews_idle(worker: &DownloadWorker) {
    tokio::time::timeout(crate::common::PATIENCE, worker.wait_reviews_idle())
        .await
        .expect("review finishes");
}

fn newznab_xml_router(items_xml: String) -> axum::Router {
    use axum::extract::Query;
    use axum::http::header;
    use axum::response::IntoResponse;

    axum::Router::new().route(
        "/api",
        axum::routing::get(
            move |Query(params): Query<std::collections::HashMap<String, String>>| {
                let items_xml = items_xml.clone();
                async move {
                    let body = if params.get("t").map(String::as_str) == Some("caps") {
                        r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <searching>
    <search available="yes" supportedParams="q"/>
    <music-search available="yes" supportedParams="q,artist,album,year"/>
  </searching>
  <categories>
    <category id="3000" name="Audio">
      <subcat id="3010" name="MP3"/>
      <subcat id="3040" name="Lossless"/>
    </category>
  </categories>
</caps>"#
                            .to_owned()
                    } else {
                        format!(
                            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
  <channel>{items_xml}</channel>
</rss>"#
                        )
                    };
                    ([(header::CONTENT_TYPE, "application/xml")], body).into_response()
                }
            },
        ),
    )
}

#[tokio::test]
async fn upgrade_review_omits_non_upgrade_candidates_and_settles_unserved_as_no_better_copy_without_download_failed_event()
 {
    use droppedneedle_acquire::clients::LiveClients;
    use droppedneedle_acquire::downloads::worker::{WorkerPorts, WorkerSettings};
    use droppedneedle_acquire::landing::LandingService;
    use droppedneedle_acquire::landing::library::LibraryLanding;
    use droppedneedle_acquire::readiness::SourceReadiness;
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_acquire::usenet::policy::QualityTier;
    use droppedneedle_acquire::wiring::ClientLives;
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::runtime_config::secret_sections::NewznabIndexer as Indexer;
    use droppedneedle_providers::{ProviderEndpoints, Providers, ReqwestWire};
    use droppedneedle_testkit::usenet::{SabnzbdMock, serve_loopback};

    let mock = MockSlskd::start().await.expect("slskd mock");
    mock.script_responses(vec![
        mp3_peer(
            "peer-320",
            "@@music\\Massive Attack\\Blue Lines 320",
            320,
            2_000_000,
        ),
        mp3_peer(
            "peer-256",
            "@@music\\Massive Attack\\Blue Lines 256",
            256,
            2_000_000,
        ),
    ]);
    let sab = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
    let mp3_rss = r#"
    <item>
      <title>Massive Attack - Blue Lines (1991) [MP3 320]</title>
      <guid>mp3-320-guid</guid>
      <enclosure url="http://127.0.0.1/nzb/mp3.nzb" length="120000000" type="application/x-nzb"/>
      <newznab:attr name="category" value="3010"/>
      <newznab:attr name="size" value="120000000"/>
      <newznab:attr name="files" value="4"/>
    </item>"#
        .to_owned();
    let (indexer_base, _indexer_server) = serve_loopback(newznab_xml_router(mp3_rss))
        .await
        .expect("indexer serves");

    let scratch = AcquireDb::scratch().expect("scratch db");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_800_000_000_000,
    ));
    let db = AcquireDb::new(scratch.db().clone(), clock.clone());
    db.add_user("u1", "U", "user").await.expect("user seeds");
    seed_library_held_tier(&db, GROUP, "mp3", 320).await;

    let staging = crate::common::ScratchDir::new("upgrade-review-test");
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let settings = droppedneedle_acquire::test_support::scratch_settings(&staging.join("settings"))
        .expect("settings");
    save_slskd(&settings, &mock.base_url());
    std::fs::create_dir_all(staging.join("sab")).expect("sab dir");
    crate::common::acquire::save_sabnzbd(&settings, &sab_base, &staging.join("sab"));
    settings
        .save_indexer_blocking(Indexer {
            name: "Mp3Indexer".to_owned(),
            url: format!("{indexer_base}/api"),
            api_key: "NZKEY".into(),
            categories: vec![3010, 3040],
            enabled: true,
            ..Default::default()
        })
        .expect("indexer saves");

    let dir = db.path().parent().expect("dir").to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    let (library, _) = crate::common::library::library_at(&platform);
    let (plugins, recorder) = recording_plugin_host(&platform, library.core.clone());

    let mut albums = fixed_albums();
    albums.recordings.insert(
        "aaaaaaaa-0000-4000-8000-000000000000".to_owned(),
        vec![ReleaseCandidate {
            id: RELEASE.to_owned(),
            status: Some("Official".to_owned()),
            date: Some("1991-04-08".to_owned()),
            release_group_mbid: GROUP.to_owned(),
            primary_type: Some("Album".to_owned()),
            secondary_types: Vec::new(),
        }],
    );
    let targets = Arc::new(Targets::new(
        journal.clone(),
        Arc::new(albums),
        crate::common::bundles::closed_catalog(db.db()).await,
    ));
    let landing = Arc::new(LandingService::new(
        journal.clone(),
        Arc::new(LibraryLanding::new(
            &library,
            library.imports.releases.clone(),
        )),
        settings.live(),
        dir.join("held"),
        settings.live(),
        settings.live(),
    ));
    let http = HttpClientFactory::new().expect("http");
    let newznab = Providers::unpaced_on(
        Arc::new(ReqwestWire::new(&http)),
        clock.clone(),
        ProviderEndpoints::closed(),
    )
    .newznab;
    let clients = Arc::new(LiveClients::new(
        http.no_redirect().clone(),
        http.same_host_redirects().clone(),
        http.public_no_redirect().clone(),
        newznab,
        ClientLives::new(&settings),
        staging.join("slskd"),
        journal.clone(),
        targets.clone(),
        plugins.clone(),
        droppedneedle_acquire::test_support::deemix_wiring(&settings, clock.clone())
            .expect("deemix wiring"),
    ));
    let worker_settings = Arc::new(WorkerSettings::new(&settings, clients));
    let plugin_host = plugins.clone();
    let worker = Arc::new(DownloadWorker::new(
        journal.clone(),
        worker_settings.clone(),
        SourceReadiness::new(worker_settings),
        EventHub::new(),
        Default::default(),
        WorkerPorts {
            landing,
            plugins,
            targets: targets.clone(),
            probe_wake: Arc::new(tokio::sync::watch::Sender::new(0)),
        },
    ));

    let task_id = "0123456789abcdef0123456789ab0001";
    seed_album_task(&journal, task_id, "upgrade").await;

    worker.run_once(1).await;
    wait_reviews_idle(&worker).await;
    worker.run_once(2).await;

    tokio::time::timeout(crate::common::PATIENCE, plugin_host.wait_events_idle())
        .await
        .expect("subscriber dispatch finishes");

    let task = journal
        .read_task(task_id)
        .await
        .expect("reads")
        .expect("exists");
    assert_eq!(task.status.as_str(), "cancelled");
    assert_eq!(task.outcome_code, Some(Reason::NoBetterCopy));
    assert!(
        journal
            .read_source_handles(
                task_id,
                &droppedneedle_acquire::downloads::SourceTag::Soulseek,
            )
            .await
            .expect("handles")
            .is_empty(),
        "0 Soulseek downloads enqueued"
    );
    assert!(
        journal
            .read_source_handles(
                task_id,
                &droppedneedle_acquire::downloads::SourceTag::Usenet,
            )
            .await
            .expect("handles")
            .is_empty(),
        "0 Usenet downloads enqueued"
    );
    assert_eq!(
        recorded_event_count(&recorder, "download_failed"),
        0,
        "settling an upgrade as NoBetterCopy must not emit DownloadFailed"
    );

    // Single-track upgrade in Targets::remember resolves held_tier via &release.release_group_mbid.
    let track_task_id = "0123456789abcdef0123456789ab0002";
    journal
        .run("test.seed_track_upgrade", |store| {
            store.insert_track_task(
                &NewTask {
                    id: track_task_id.to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Massive Attack".to_owned(),
                    album_title: "Safe From Harm".to_owned(),
                    release_group_mbid: String::new(),
                    origin: "upgrade".to_owned(),
                    retry_count: 0,
                },
                "aaaaaaaa-0000-4000-8000-000000000000",
                1_800_000_000.0,
            )
        })
        .await
        .expect("track upgrade seeds");
    let track_row = journal
        .read_task(track_task_id)
        .await
        .expect("reads")
        .expect("exists");
    assert!(track_row.release_group_mbid.is_empty());
    let resolved = targets.target(&track_row).await.expect("resolves");
    assert!(resolved.is_upgrade);
    assert_eq!(resolved.held_tier, Some(QualityTier::Mp3_320));
    drop(staging);
}

#[tokio::test]
async fn user_joined_upgrade_with_no_upgrade_candidates_settles_without_wedging_in_queued() {
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![mp3_peer(
        "peer-320",
        "@@music\\Massive Attack\\Blue Lines",
        320,
        2_000_000,
    )]);
    let rig = rig(&mock, true).await;
    seed_library_held_tier(&rig.db, GROUP, "mp3", 320).await;

    let task_id = "0123456789abcdef0123456789ab0010";
    seed_album_task(&rig.journal, task_id, "upgrade").await;
    rig.journal
        .db()
        .write("test.join_request", |tx| {
            tx.execute(
                "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
                 album_title, requested_at, status, user_id, download_task_id, request_kind) \
                 VALUES (?1, ?1, 'Massive Attack', 'Blue Lines', 1, 'downloading', 'u1', ?2, \
                 'album')",
                [GROUP, task_id],
            )?;
            Ok(())
        })
        .await
        .expect("request joins upgrade");

    rig.worker.run_once(1).await;
    wait_reviews_idle(&rig.worker).await;
    rig.worker.run_once(2).await;

    let task = rig
        .journal
        .read_task(task_id)
        .await
        .expect("reads")
        .expect("exists");
    assert_eq!(
        task.search_job_id, None,
        "must not park a 0-candidate search job on a user-joined upgrade"
    );
    assert_eq!(
        task.status.as_str(),
        "failed",
        "user-joined upgrade with no better copy settles honestly instead of wedging in queued"
    );
    assert_eq!(task.outcome_code, Some(Reason::NoBetterCopy));
    assert!(
        rig.journal
            .read_source_handles(
                task_id,
                &droppedneedle_acquire::downloads::SourceTag::Soulseek,
            )
            .await
            .expect("handles")
            .is_empty(),
        "0 downloads enqueued"
    );
    drop(rig.staging);
}

#[tokio::test]
async fn multi_source_rejection_precedence_prefers_nothing_allowed_over_no_better_copy_over_no_source()
 {
    use droppedneedle_acquire::clients::LiveClients;
    use droppedneedle_acquire::downloads::worker::{WorkerPorts, WorkerSettings};
    use droppedneedle_acquire::landing::LandingService;
    use droppedneedle_acquire::landing::library::LibraryLanding;
    use droppedneedle_acquire::readiness::SourceReadiness;
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_acquire::wiring::ClientLives;
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::runtime_config::secret_sections::NewznabIndexer as Indexer;
    use droppedneedle_providers::{ProviderEndpoints, Providers, ReqwestWire};
    use droppedneedle_testkit::usenet::{SabnzbdMock, serve_loopback};

    use axum::{extract::Query, http::StatusCode, routing::get};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct CaseSetup {
        serves_request: bool,
        indexer_down: bool,
        review_on: bool,
        indexer_calls: Option<Arc<AtomicUsize>>,
    }

    async fn run_case(
        case_name: &str,
        slskd_responses: Vec<Value>,
        usenet_rss: String,
        source_order: Vec<&str>,
        cd_only_flac: bool,
        setup: CaseSetup,
    ) -> (String, Option<Reason>, usize) {
        let slskd = MockSlskd::start().await.expect("slskd");
        slskd.script_responses(slskd_responses);
        let (sab_base, _sab_server) = serve_loopback(SabnzbdMock::new().router())
            .await
            .expect("sab");
        let idx_router = if setup.indexer_down {
            let calls = setup.indexer_calls.clone();
            axum::Router::new().route(
                "/api",
                get(move |Query(q): Query<HashMap<String, String>>| {
                    let calls = calls.clone();
                    async move {
                        if q.get("t").map(String::as_str) != Some("caps")
                            && let Some(c) = calls
                        {
                            c.fetch_add(1, Ordering::SeqCst);
                        }
                        (StatusCode::UNAUTHORIZED, "refused")
                    }
                }),
            )
        } else {
            newznab_xml_router(usenet_rss)
        };
        let (idx_base, _idx_server) = serve_loopback(idx_router).await.expect("indexer");

        let scratch = AcquireDb::scratch().expect("scratch");
        let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
            1_800_000_000_000,
        ));
        let db = AcquireDb::new(scratch.db().clone(), clock.clone());
        db.add_user("u1", "U", "user").await.expect("user");
        seed_library_held_tier(&db, GROUP, "mp3", 320).await;

        let staging = crate::common::ScratchDir::new("precedence-test");
        let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
        let settings =
            droppedneedle_acquire::test_support::scratch_settings(&staging.join("settings"))
                .expect("settings");
        save_slskd(&settings, &slskd.base_url());
        std::fs::create_dir_all(staging.join("sab")).expect("sab dir");
        crate::common::acquire::save_sabnzbd(&settings, &sab_base, &staging.join("sab"));
        settings
            .save_indexer_blocking(Indexer {
                name: "PrecIndexer".to_owned(),
                url: format!("{idx_base}/api"),
                api_key: "NZKEY".into(),
                categories: vec![3010, 3040],
                enabled: true,
                ..Default::default()
            })
            .expect("indexer saves");
        settings
            .save_blocking(
                droppedneedle_kernel::runtime_config::sections::SourcePriority(
                    source_order.into_iter().map(str::to_owned).collect(),
                ),
            )
            .expect("source priority saves");
        save_policy(&settings, |policy| {
            policy.search_review = if setup.review_on {
                "when_unsure"
            } else {
                "off"
            }
            .to_owned();
            if cd_only_flac {
                policy.quality_recipe = serde_json::from_value(json!([
                    {"format": "flac", "quality": "cd"},
                ]))
                .expect("recipe");
            }
        });

        let dir = db.path().parent().expect("dir").to_path_buf();
        let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
        let (library, _) = crate::common::library::library_at(&platform);
        let (plugins, recorder) = recording_plugin_host(&platform, library.core.clone());
        let targets = Arc::new(Targets::new(
            journal.clone(),
            Arc::new(fixed_albums()),
            crate::common::bundles::closed_catalog(db.db()).await,
        ));
        let landing = Arc::new(LandingService::new(
            journal.clone(),
            Arc::new(LibraryLanding::new(
                &library,
                library.imports.releases.clone(),
            )),
            settings.live(),
            dir.join("held"),
            settings.live(),
            settings.live(),
        ));
        let http = HttpClientFactory::new().expect("http");
        let newznab = Providers::unpaced_on(
            Arc::new(ReqwestWire::new(&http)),
            clock.clone(),
            ProviderEndpoints::closed(),
        )
        .newznab;
        let clients = Arc::new(LiveClients::new(
            http.no_redirect().clone(),
            http.same_host_redirects().clone(),
            http.public_no_redirect().clone(),
            newznab,
            ClientLives::new(&settings),
            staging.join("slskd"),
            journal.clone(),
            targets.clone(),
            plugins.clone(),
            droppedneedle_acquire::test_support::deemix_wiring(&settings, clock.clone())
                .expect("deemix"),
        ));
        let worker_settings = Arc::new(WorkerSettings::new(&settings, clients));
        let plugin_host = plugins.clone();
        let worker = Arc::new(DownloadWorker::new(
            journal.clone(),
            worker_settings.clone(),
            SourceReadiness::new(worker_settings),
            EventHub::new(),
            Default::default(),
            WorkerPorts {
                landing,
                plugins,
                targets,
                probe_wake: Arc::new(tokio::sync::watch::Sender::new(0)),
            },
        ));

        let task_id = "0123456789abcdef0123456789ab0020";
        seed_album_task(&journal, task_id, "upgrade").await;
        if setup.serves_request {
            journal
                .db()
                .write("test.join_request", |tx| {
                    tx.execute(
                        "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, \
                         artist_name, album_title, requested_at, status, user_id, \
                         download_task_id, request_kind) \
                         VALUES (?1, ?1, 'Massive Attack', 'Blue Lines', 1, 'downloading', 'u1', \
                         ?2, 'album')",
                        [GROUP, task_id],
                    )?;
                    Ok(())
                })
                .await
                .expect("request joins upgrade");
        }
        worker.run_once(1).await;
        if setup.review_on {
            looks_settle(&worker).await;
            worker.run_once(2).await;
        }
        tokio::time::timeout(crate::common::PATIENCE, plugin_host.wait_events_idle())
            .await
            .expect("subscriber dispatch finishes");

        let task = journal
            .read_task(task_id)
            .await
            .expect("reads")
            .expect(case_name);
        let failed_events = recorded_event_count(&recorder, "download_failed");
        drop(staging);
        (
            task.status.as_str().to_owned(),
            task.outcome_code,
            failed_events,
        )
    }

    let mp3_only = vec![mp3_peer(
        "p320",
        "@@music\\Massive Attack\\Blue Lines",
        320,
        1_000_000,
    )];
    let hires_only = vec![peer_hires("p24", "@@music\\Massive Attack\\Blue Lines", 0)];
    let mp3_rss = r#"
    <item>
      <title>Massive Attack - Blue Lines (1991) [MP3 320]</title>
      <guid>mp3-guid</guid>
      <enclosure url="http://127.0.0.1/nzb/mp3.nzb" length="120000000" type="application/x-nzb"/>
      <newznab:attr name="category" value="3010"/>
      <newznab:attr name="size" value="120000000"/>
      <newznab:attr name="files" value="4"/>
    </item>"#
        .to_owned();

    // Soulseek NoBetterCopy + Usenet NoSource -> Cancelled / NoBetterCopy, 0 DownloadFailed events.
    let (status, reason, failed_events) = run_case(
        "slskd-no-better-usenet-no-source",
        mp3_only.clone(),
        String::new(),
        vec!["soulseek", "usenet"],
        false,
        CaseSetup::default(),
    )
    .await;
    assert_eq!(status, "cancelled");
    assert_eq!(reason, Some(Reason::NoBetterCopy));
    assert_eq!(failed_events, 0);

    // Usenet NoSource + Soulseek NoBetterCopy -> Cancelled / NoBetterCopy, 0 DownloadFailed events.
    let (status, reason, failed_events) = run_case(
        "usenet-no-source-slskd-no-better",
        mp3_only,
        String::new(),
        vec!["usenet", "soulseek"],
        false,
        CaseSetup::default(),
    )
    .await;
    assert_eq!(status, "cancelled");
    assert_eq!(reason, Some(Reason::NoBetterCopy));
    assert_eq!(failed_events, 0);

    // Soulseek NothingAllowed (24/96 FLAC blocked by CD-only recipe) + Usenet NoBetterCopy -> Failed / NothingAllowed.
    let (status, reason, failed_events) = run_case(
        "slskd-nothing-allowed-usenet-no-better",
        hires_only.clone(),
        mp3_rss.clone(),
        vec!["soulseek", "usenet"],
        true,
        CaseSetup::default(),
    )
    .await;
    assert_eq!(status, "failed");
    assert_eq!(reason, Some(Reason::NothingAllowed));
    assert_eq!(failed_events, 1);

    // Usenet NoBetterCopy + Soulseek NothingAllowed -> Failed / NothingAllowed (order-independent).
    let (status, reason, failed_events) = run_case(
        "usenet-no-better-slskd-nothing-allowed",
        hires_only.clone(),
        mp3_rss,
        vec!["usenet", "soulseek"],
        true,
        CaseSetup::default(),
    )
    .await;
    assert_eq!(status, "failed");
    assert_eq!(reason, Some(Reason::NothingAllowed));
    assert_eq!(failed_events, 1);

    // All NoSource -> Failed / NoSource.
    let (status, reason, _) = run_case(
        "all-no-source",
        Vec::new(),
        String::new(),
        vec!["soulseek", "usenet"],
        false,
        CaseSetup::default(),
    )
    .await;
    assert_eq!(status, "failed");
    assert_eq!(reason, Some(Reason::NoSource));

    // Silent Usenet indexer on upgrades: quiet Cancelled/NoBetterCopy (1 call)
    // with review on, even beside a refused copy; serving a request fails with
    // SourceUnanswered.
    for (name, slskd, cd_only, serves, review, expected) in [
        (
            "upgrade-quiet",
            vec![],
            false,
            false,
            true,
            ("cancelled", Reason::NoBetterCopy, 0),
        ),
        (
            "upgrade-serves",
            vec![],
            false,
            true,
            false,
            ("failed", Reason::SourceUnanswered, 1),
        ),
        (
            "upgrade-refused-quiet",
            hires_only,
            true,
            false,
            true,
            ("cancelled", Reason::NoBetterCopy, 0),
        ),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let setup = CaseSetup {
            serves_request: serves,
            indexer_down: true,
            review_on: review,
            indexer_calls: Some(calls.clone()),
        };
        let (status, reason, failed) = run_case(
            name,
            slskd,
            String::new(),
            vec!["soulseek", "usenet"],
            cd_only,
            setup,
        )
        .await;
        assert_eq!(
            (status.as_str(), reason, failed),
            (expected.0, Some(expected.1), expected.2),
            "{name}"
        );
        if review {
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{name}");
        }
    }
}

#[tokio::test]
async fn upgrade_review_takes_lossless_over_mp3_320() {
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![
        mp3_peer(
            "fast-mp3",
            "@@music\\Massive Attack\\Blue Lines MP3",
            320,
            5_000_000,
        ),
        peer(
            "lossless-peer",
            "@@music\\Massive Attack\\Blue Lines FLAC",
            &[0, 1, 2, 3],
        ),
    ]);
    let rig = rig(&mock, true).await;
    seed_library_held_tier(&rig.db, GROUP, "mp3", 320).await;

    let task_id = "0123456789abcdef0123456789ab0030";
    seed_album_task(&rig.journal, task_id, "upgrade").await;

    let mut updates = rig.events.subscribe("u1");
    rig.worker.run_once(1).await;
    look_finishes(&mut updates, &rig.worker).await;
    rig.worker.run_once(2).await;

    let task = rig
        .journal
        .read_task(task_id)
        .await
        .expect("reads")
        .expect("exists");
    let job_id = task.search_job_id.expect("search job recorded");
    let job = JobStore::new(rig.db.clone())
        .get(&job_id)
        .await
        .expect("job reads")
        .expect("job exists");
    let payload: JobPayload = serde_json::from_str(&job.blob).expect("payload decodes");
    let peers: Vec<&str> = payload
        .candidates
        .iter()
        .filter_map(|c| c.view.username.as_deref())
        .collect();
    assert_eq!(
        peers,
        ["lossless-peer"],
        "MP3 320 must be omitted from upgrade candidates"
    );

    let handles = rig
        .journal
        .read_source_handles(
            task_id,
            &droppedneedle_acquire::downloads::SourceTag::Soulseek,
        )
        .await
        .expect("handles");
    assert_eq!(handles.len(), 1);
    let handle: SourceHandle = serde_json::from_str(&handles[0]).expect("handle decodes");
    assert_eq!(handle.username, "lossless-peer");
    drop(rig.staging);
}

#[tokio::test]
async fn fit_other_edition_promotes_deezer_misfit_on_unpinned_download_and_skips_unreadable() {
    use droppedneedle_acquire::deemix::client::Bitrate;
    use droppedneedle_acquire::deemix::models::{Artist, Track, Tracklist};
    use droppedneedle_acquire::deemix::pick::{self, Misfit};
    use droppedneedle_acquire::downloads::plan::ExpectedTrack;
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_acquire::search_jobs::candidates::{Candidate, Pin};
    use droppedneedle_acquire::slskd::folders::{RankRequest, rank_listing};
    use droppedneedle_acquire::slskd::{DownloadPolicy as SlskPolicy, SearchResult};
    use droppedneedle_acquire::target::SearchTarget;
    use droppedneedle_acquire::usenet::policy::QualityTier;
    use droppedneedle_kernel::runtime_config::sections::DeemixConnection;
    use droppedneedle_providers::executor::Method;
    use droppedneedle_providers::test_support::Scripted;
    use droppedneedle_testkit::deemix::DeemixMock;
    use droppedneedle_testkit::usenet::serve_loopback;

    const DZ_GROUP: &str = "99999999-9999-4999-8999-999999999992";
    const ED_INITIAL_5: &str = "99999999-0000-4000-8000-000000000011";
    const ED_THREE_FLAC: &str = "99999999-0000-4000-8000-000000000012";
    const ED_FOUR_EXTRA: &str = "99999999-0000-4000-8000-000000000013";

    let answer = |body: Value| Scripted::Answer {
        status: 200,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: body.to_string().into_bytes(),
    };
    let make_tracks = |count: usize| -> Vec<Value> {
        TITLES[..count]
            .iter()
            .enumerate()
            .map(|(index, (title, length))| {
                let ms = (*length * 1000.0) as u64;
                json!({
                    "id": format!("dddddddd-0000-4000-8000-00000000010{index}"),
                    "position": index + 1,
                    "number": (index + 1).to_string(),
                    "title": title,
                    "length": ms,
                    "recording": {
                        "id": format!("eeeeeeee-0000-4000-8000-00000000010{index}"),
                        "title": title,
                        "length": ms
                    }
                })
            })
            .collect()
    };

    let wire = Arc::new(droppedneedle_providers::test_support::ScriptedWire::new());
    let editions = json!([
        {"id": ED_INITIAL_5, "title": "Blue Lines", "status": "Official", "country": "US", "date": "1991",
         "release-group": {"id": DZ_GROUP},
         "media": [{"position": 1, "format": "Digital Media", "track-count": 5}]},
        {"id": ED_THREE_FLAC, "title": "Blue Lines", "status": "Official", "country": "GB", "date": "1991",
         "release-group": {"id": DZ_GROUP},
         "media": [{"position": 1, "format": "CD", "track-count": 3}]},
        {"id": ED_FOUR_EXTRA, "title": "Blue Lines", "status": "Official", "country": "US", "date": "1991",
         "release-group": {"id": DZ_GROUP},
         "media": [{"position": 1, "format": "CD", "track-count": 4}]}
    ]);
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release-group/{DZ_GROUP}"),
        answer(json!({"id": DZ_GROUP, "title": "Blue Lines", "primary-type": "Album", "releases": editions})),
    );
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release"),
        answer(json!({"count": 3, "offset": 0, "releases": editions})),
    );
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release/{ED_THREE_FLAC}"),
        answer(json!({"id": ED_THREE_FLAC, "title": "Blue Lines", "status": "Official",
                      "media": [{"position": 1, "format": "CD", "track-count": 3, "tracks": make_tracks(3)}]})),
    );
    wire.on(
        Method::Get,
        &format!("{MIRROR}/release/{ED_FOUR_EXTRA}"),
        answer(json!({"id": ED_FOUR_EXTRA, "title": "Blue Lines", "status": "Official",
                      "media": [{"position": 1, "format": "CD", "track-count": 4, "tracks": make_tracks(4)}]})),
    );

    // Soulseek returns only a 2-track partial folder (matches no edition in the group).
    let slsk_mock = MockSlskd::start().await.expect("slskd mock starts");
    slsk_mock.script_responses(vec![peer(
        "partial-peer",
        "@@music\\MA\\Blue Lines Partial",
        &[0, 1],
    )]);

    // Deemix returns two misfits against the initial 5-track edition:
    //  - 5001: 5 unrelated tracks (pre-ranks ahead of 5002 on nb_tracks, remains a Possible misfit)
    //  - 5002: 3 tracks (matches ED_THREE_FLAC at FLAC step 0 -> promoted & re-sorted ahead of 5001!)
    let deemix_mock = DeemixMock::new();
    deemix_mock.offer_saved_login();
    let make_deezer_tracklist = |id: u64, count: usize, readable: bool| -> Value {
        let rows: Vec<Value> = TITLES[..count]
            .iter()
            .enumerate()
            .map(|(i, (title, len))| {
                json!({
                    "id": id * 100 + i as u64 + 1,
                    "readable": readable,
                    "title": title,
                    "title_short": title,
                    "title_version": "",
                    "isrc": null,
                    "duration": *len as u64,
                    "track_position": i + 1,
                    "disk_number": 1,
                    "type": "track",
                })
            })
            .collect();
        json!({
            "id": id,
            "title": "Blue Lines",
            "artist": { "name": "Massive Attack" },
            "explicit_lyrics": false,
            "tracks": rows,
        })
    };
    {
        let mut state = deemix_mock.state();
        state.connect["settingsData"]["settings"]["overwriteFile"] = json!("y");
        state.connect_signed_in["settingsData"]["settings"]["overwriteFile"] = json!("y");
        // Signed-in paid account so Deezer FLAC sits at recipe step 0.
        state.connect["autologin"] = json!(false);
        state.connect["currentUser"] = json!({
            "can_stream_lossless": true,
            "can_stream_hq": true,
        });
        state.connect_signed_in["currentUser"]["can_stream_lossless"] = json!(true);
        state.connect_signed_in["currentUser"]["can_stream_hq"] = json!(true);
        state.account_bitrates = vec![1, 3, 9];
        state.searches.insert(
            "Massive Attack Blue Lines".to_owned(),
            json!({
                "data": [
                    {
                        "id": 5001,
                        "title": "Blue Lines",
                        "artist": { "name": "Massive Attack" },
                        "nb_tracks": 5,
                    },
                    {
                        "id": 5002,
                        "title": "Blue Lines",
                        "artist": { "name": "Massive Attack" },
                        "nb_tracks": 3,
                    },
                ],
                "total": 2,
                "type": "album",
            }),
        );
        let unrelated_rows: Vec<Value> = (0..5)
            .map(|i| {
                json!({
                    "id": 500_100 + i as u64 + 1,
                    "readable": true,
                    "title": format!("Completely Different Track {}", i + 1),
                    "title_short": format!("Completely Different Track {}", i + 1),
                    "title_version": "",
                    "isrc": null,
                    "duration": 900,
                    "track_position": i + 1,
                    "disk_number": 1,
                    "type": "track",
                })
            })
            .collect();
        state.tracklists.insert(
            "5001".to_owned(),
            json!({
                "id": 5001,
                "title": "Blue Lines",
                "artist": { "name": "Massive Attack" },
                "explicit_lyrics": false,
                "tracks": unrelated_rows,
            }),
        );
        state
            .tracklists
            .insert("5002".to_owned(), make_deezer_tracklist(5002, 3, true));
    }
    let (deemix_url, _deemix_server) = serve_loopback(deemix_mock.router())
        .await
        .expect("deemix mock serves");
    let deemix_mount = crate::common::ScratchDir::new("deemix-fit-mount");

    let mut albums = fixed_albums();
    let mut initial = preferred_edition(ED_INITIAL_5);
    initial.release_group_mbid = DZ_GROUP.to_owned();
    albums.releases.insert(ED_INITIAL_5.to_owned(), initial);
    // Also register ED_THREE_FLAC in FixedAlbums so automatic enqueue after review resolves it.
    let mut ed3 = album();
    ed3.id = ED_THREE_FLAC.to_owned();
    ed3.release_group_mbid = DZ_GROUP.to_owned();
    ed3.tracks.truncate(3);
    albums.releases.insert(ED_THREE_FLAC.to_owned(), ed3);

    let rig = rig_with(
        &slsk_mock,
        true,
        Arc::new(albums),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        Some(wire.clone()),
    )
    .await;
    rig.settings
        .save_blocking(DeemixConnection {
            enabled: true,
            url: deemix_url,
            downloads_mount: deemix_mount.display().to_string(),
        })
        .expect("deemix saves");

    // 1. Manual search (SearchJobs::run) promotes Deezer album 5002 to Recommended,
    // re-sorts it ahead of Deezer misfit 5001 within the Deezer group, re-numbers
    // candidate_index sequentially, and early-exits at quality == 0 (0 reads of ED_FOUR_EXTRA).
    let owner = principal("u1");
    let mut updates = rig.events.subscribe(owner.user_id());
    let StartOutcome::Searching(job_id) = rig
        .jobs
        .start(
            &owner,
            AlbumSearch {
                artist_name: "Massive Attack".to_owned(),
                album_title: "Blue Lines".to_owned(),
                year: Some(1991),
                release_group_mbid: Some(DZ_GROUP.to_owned()),
                release_mbid: None,
            },
        )
        .await
        .expect("manual search starts")
    else {
        panic!("expected Searching");
    };
    tokio::time::timeout(crate::common::PATIENCE, async {
        while rig
            .jobs
            .get(&owner, &job_id)
            .await
            .expect("job reads")
            .row
            .status
            == JobStatus::Searching
        {
            updates.next().await.expect("events open");
        }
    })
    .await
    .expect("manual search finishes");

    let view = rig.jobs.get(&owner, &job_id).await.expect("job reads");
    let payload = view.payload.expect("payload present");
    assert_eq!(
        payload.release_mbid.as_deref(),
        Some(ED_THREE_FLAC),
        "manual search must adopt the Deezer-fitted edition"
    );
    assert_eq!(payload.tracks_total, Some(3));
    assert_eq!(payload.candidates.len(), 3);
    // Soulseek partial stays at index 0; Deezer group [1..3] is re-sorted so 5002 precedes 5001.
    assert_eq!(payload.candidates[0].view.source, "soulseek");
    assert_eq!(payload.candidates[0].view.tier, CandidateTier::Possible);
    assert_eq!(payload.candidates[1].view.source, "deezer");
    assert_eq!(payload.candidates[1].view.tier, CandidateTier::Recommended);
    assert_eq!(
        payload.candidates[1].view.note.code,
        CandidateNoteCode::Complete
    );
    assert_eq!(payload.candidates[1].view.tracks_matched, Some(3));
    assert_eq!(payload.candidates[1].view.tracks_total, Some(3));
    assert_eq!(
        payload.candidates[1].pin,
        Pin::Release {
            identity: "deezer:album:5002".to_owned(),
        },
        "promoted Deezer candidate must move ahead of remaining Deezer misfit"
    );
    assert_eq!(payload.candidates[2].view.source, "deezer");
    assert_eq!(payload.candidates[2].view.tier, CandidateTier::Possible);
    assert!(
        payload.candidates[2].holds_nothing(),
        "an album of other songs holds none of the edition"
    );
    assert_eq!(
        payload.candidates[2].pin,
        Pin::Release {
            identity: "deezer:album:5001".to_owned(),
        }
    );
    for (idx, candidate) in payload.candidates.iter().enumerate() {
        assert_eq!(candidate.view.candidate_index, idx);
    }
    let ed4_reads = wire
        .sent()
        .iter()
        .filter(|sent| sent.url.path() == format!("/ws/2/release/{ED_FOUR_EXTRA}"))
        .count();
    assert_eq!(
        ed4_reads, 0,
        "quality_step == Some(0) Deezer fit must early-exit before reading later editions"
    );

    // 2. Automatic review on an unpinned download takes the promoted Deezer candidate
    // at its real index (1, NOT hardcoded slsk_start = 0!) and records ED_THREE_FLAC.
    let task_id = "0123456789abcdef0123456789ab0099";
    let new_task = NewTask {
        id: task_id.to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Massive Attack".to_owned(),
        album_title: "Blue Lines".to_owned(),
        release_group_mbid: DZ_GROUP.to_owned(),
        origin: "user".to_owned(),
        retry_count: 0,
    };
    let initial_tracks: Vec<ExpectedTrack> = preferred_edition(ED_INITIAL_5)
        .tracks
        .into_iter()
        .map(|track| ExpectedTrack {
            track_number: i64::from(track.position),
            disc_number: i64::from(track.disc),
            duration_seconds: track.duration_seconds,
            recording_mbid: Some(track.recording_mbid),
            title: Some(track.title),
            release_track_mbid: Some(track.release_track_mbid),
            isrcs: track.isrcs,
        })
        .collect();
    let initial_plan = droppedneedle_acquire::downloads::TaskPlan {
        release_mbid: Some(ED_INITIAL_5.to_owned()),
        release_preferred: true,
        edition_mode: Some(EditionMode::AnyOfGroup),
        expected_tracks: initial_tracks,
        ..Default::default()
    };
    rig.journal
        .run("test.seed_deezer_fit_task", move |store| {
            store.insert_task(&new_task, 1.0)?;
            store.set_task_plan(&new_task.id, &initial_plan, 1.0)
        })
        .await
        .expect("task seeds");

    rig.worker.run_once(1).await;
    look_finishes(&mut updates, &rig.worker).await;

    let reviewed_task = rig
        .journal
        .read_task(task_id)
        .await
        .expect("task reads")
        .expect("task exists");
    assert_eq!(
        reviewed_task.source, "deezer",
        "automatic review must select the promoted Deezer candidate"
    );
    assert_eq!(
        reviewed_task.candidate_index,
        Some(1),
        "Fitted.index must point to the promoted Deezer candidate (1), not slsk_start (0)"
    );
    let review_job_id = reviewed_task.search_job_id.expect("review job recorded");
    let review_job = JobStore::new(rig.db.clone())
        .get(&review_job_id)
        .await
        .expect("review job reads")
        .expect("review job exists");
    let review_payload: JobPayload =
        serde_json::from_str(&review_job.blob).expect("review payload decodes");
    assert_eq!(
        review_payload.release_mbid.as_deref(),
        Some(ED_THREE_FLAC),
        "automatic review must record the fitted edition release_mbid"
    );
    assert_eq!(review_payload.tracks_total, Some(3));

    // 3. Typed Misfit::Unreadable is skipped by unfit_for_its_edition (zero text-grepping),
    // and Soulseek fit_edition refuses to promote folders failing not_an_upgrade or out_of_band.
    let expected_three: Vec<ExpectedTrack> = TITLES[..3]
        .iter()
        .enumerate()
        .map(|(i, (title, len))| ExpectedTrack {
            track_number: i as i64 + 1,
            disc_number: 1,
            duration_seconds: Some(*len),
            recording_mbid: None,
            title: Some((*title).to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        })
        .collect();
    let unreadable_album = Tracklist {
        id: 6001,
        title: "Blue Lines".to_owned(),
        artist: Artist {
            name: "Massive Attack".to_owned(),
        },
        explicit_lyrics: Some(false),
        tracks: TITLES[..3]
            .iter()
            .enumerate()
            .map(|(i, (title, len))| Track {
                id: 60_000 + i as u64,
                disk_number: 1,
                track_position: i as u32 + 1,
                duration: Some(*len as u32),
                isrc: None,
                title_short: (*title).to_owned(),
                title_version: String::new(),
                readable: i != 1,
            })
            .collect(),
    };
    let check_target = SearchTarget {
        artist: "Massive Attack".to_owned(),
        album_title: "Blue Lines".to_owned(),
        release_group_mbid: String::new(),
        year: Some(1991),
        tracklist: expected_three.clone(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: EditionMode::AnyOfGroup,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    let unreadable_fit = pick::fit(&check_target, &unreadable_album);
    assert_eq!(unreadable_fit, Err(Misfit::Unreadable));
    let unreadable_candidate = Candidate::from_listed_deezer(
        &unreadable_album,
        unreadable_fit,
        3,
        &check_target,
        Bitrate::Flac,
        Some(0),
        false,
    );
    assert_eq!(unreadable_candidate.view.tier, CandidateTier::Possible);
    assert!(
        !unreadable_candidate.unfit_for_its_edition(),
        "Misfit::Unreadable must never be eligible for fit_other_edition"
    );

    // Soulseek folder failing not_an_upgrade (MP3 320 with held_tier = Mp3_320) or out_of_band
    // must be rejected by fit_edition even when its tracks match the alternate edition.
    let mp3_hits: Vec<SearchResult> = TITLES[..3]
        .iter()
        .enumerate()
        .map(|(i, (title, len))| SearchResult {
            username: "mp3-peer".to_owned(),
            filename: format!("Music\\Blue Lines\\{:02} {title}.mp3", i + 1),
            parent_directory: String::new(),
            size: 10_000,
            extension: "mp3".to_owned(),
            bitrate: Some(320),
            bit_depth: None,
            sample_rate: Some(44_100),
            duration: Some(*len),
            has_free_slot: true,
            upload_speed: 500_000,
            queue_length: 0,
        })
        .collect();
    let mut five_expected = expected_three.clone();
    five_expected.push(ExpectedTrack {
        track_number: 4,
        disc_number: 1,
        duration_seconds: Some(250.0),
        recording_mbid: None,
        title: Some("Extra Four".to_owned()),
        release_track_mbid: None,
        isrcs: Vec::new(),
    });
    let no_cooldown = std::collections::HashSet::new();
    let policy = SlskPolicy::default();
    let upgrade_picks = rank_listing(
        &mp3_hits,
        RankRequest {
            tracklist: &five_expected,
            wanted: &[],
            single_track: false,
            artist_name: "Massive Attack",
            album_title: "Blue Lines",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: Some(QualityTier::Mp3_320),
        },
        &policy,
    );
    assert_eq!(upgrade_picks.len(), 1);
    let mut upgrade_candidate = Candidate::from_listed_folder(
        upgrade_picks[0].clone(),
        &policy,
        "Massive Attack",
        "Blue Lines",
        false,
        Some(QualityTier::Mp3_320),
    );
    assert_eq!(
        upgrade_candidate.fit_edition(&expected_three, EditionMode::AnyOfGroup),
        None,
        "Soulseek fit_edition must refuse folders that fail not_an_upgrade"
    );

    let flac_only_policy = SlskPolicy {
        quality_min: "lossless".to_owned(),
        quality_max: "lossless".to_owned(),
        quality_recipe: droppedneedle_kernel::runtime_config::sections::recipe_for_range(
            "lossless",
            "lossless",
            &[],
        ),
        ..SlskPolicy::default()
    };
    let oob_picks = rank_listing(
        &mp3_hits,
        RankRequest {
            tracklist: &five_expected,
            wanted: &[],
            single_track: false,
            artist_name: "Massive Attack",
            album_title: "Blue Lines",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        },
        &flac_only_policy,
    );
    assert_eq!(oob_picks.len(), 1);
    let mut oob_candidate = Candidate::from_listed_folder(
        oob_picks[0].clone(),
        &flac_only_policy,
        "Massive Attack",
        "Blue Lines",
        false,
        None,
    );
    assert_eq!(
        oob_candidate.fit_edition(&expected_three, EditionMode::AnyOfGroup),
        None,
        "Soulseek fit_edition must refuse out_of_band folders"
    );

    drop(rig.staging);
}

/// On an initial review look (`replaces.is_none()`), when one source fails to
/// answer (`failed > 0`) while another source returns only an unsure folder
/// (`Verdict::Park`), the worker defers via `LookAgainAt` instead of
/// immediately parking an incomplete list for manual pick (or settling an
/// upgrade prematurely).
#[tokio::test]
async fn first_look_with_failed_source_defers_instead_of_parking() {
    use axum::{http::StatusCode, routing::get};
    use droppedneedle_acquire::clients::LiveClients;
    use droppedneedle_acquire::downloads::worker::{WorkerPorts, WorkerSettings};
    use droppedneedle_acquire::landing::LandingService;
    use droppedneedle_acquire::landing::library::LibraryLanding;
    use droppedneedle_acquire::readiness::SourceReadiness;
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_acquire::wiring::ClientLives;
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::runtime_config::secret_sections::NewznabIndexer as Indexer;
    use droppedneedle_providers::{ProviderEndpoints, Providers, ReqwestWire};
    use droppedneedle_testkit::usenet::{SabnzbdMock, serve_loopback};

    let slskd = MockSlskd::start().await.expect("slskd starts");
    // Only 2 of 4 tracks -> unsure copy -> Verdict::Park under WhenUnsure.
    slskd.script_responses(vec![peer(
        "partial-peer",
        r"@@music\Massive Attack\Blue Lines",
        &[0, 1],
    )]);
    let sab = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
    // Failing Usenet indexer -> failed == 1 on the initial look.
    let idx_router = axum::Router::new().route(
        "/api",
        get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "indexer outage") }),
    );
    let (idx_base, _idx_server) = serve_loopback(idx_router).await.expect("indexer serves");

    let scratch = AcquireDb::scratch().expect("scratch");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_800_000_000_000,
    ));
    let db = AcquireDb::new(scratch.db().clone(), clock.clone());
    db.add_user("u1", "U", "user").await.expect("user");

    let staging = crate::common::ScratchDir::new("first-look-failed-source");
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let settings = droppedneedle_acquire::test_support::scratch_settings(&staging.join("settings"))
        .expect("settings");
    save_slskd(&settings, &slskd.base_url());
    std::fs::create_dir_all(staging.join("sab")).expect("sab dir");
    crate::common::acquire::save_sabnzbd(&settings, &sab_base, &staging.join("sab"));
    settings
        .save_indexer_blocking(Indexer {
            name: "OutageIndexer".to_owned(),
            url: format!("{idx_base}/api"),
            api_key: "NZKEY".into(),
            categories: vec![3010, 3040],
            enabled: true,
            ..Default::default()
        })
        .expect("indexer saves");
    settings
        .save_blocking(
            droppedneedle_kernel::runtime_config::sections::SourcePriority(vec![
                "soulseek".to_owned(),
                "usenet".to_owned(),
            ]),
        )
        .expect("source priority saves");
    save_policy(&settings, |policy| {
        policy.search_review = "when_unsure".to_owned();
    });

    let dir = db.path().parent().expect("dir").to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    let (library, _) = crate::common::library::library_at(&platform);
    let plugins = crate::common::bundles::idle_host_over(&db).await;
    let targets = Arc::new(Targets::new(
        journal.clone(),
        Arc::new(fixed_albums()),
        crate::common::bundles::closed_catalog(db.db()).await,
    ));
    let landing = Arc::new(LandingService::new(
        journal.clone(),
        Arc::new(LibraryLanding::new(
            &library,
            library.imports.releases.clone(),
        )),
        settings.live(),
        dir.join("held"),
        settings.live(),
        settings.live(),
    ));
    let http = HttpClientFactory::new().expect("http");
    let newznab = Providers::unpaced_on(
        Arc::new(ReqwestWire::new(&http)),
        clock.clone(),
        ProviderEndpoints::closed(),
    )
    .newznab;
    let clients = Arc::new(LiveClients::new(
        http.no_redirect().clone(),
        http.same_host_redirects().clone(),
        http.public_no_redirect().clone(),
        newznab,
        ClientLives::new(&settings),
        staging.join("slskd"),
        journal.clone(),
        targets.clone(),
        plugins.clone(),
        droppedneedle_acquire::test_support::deemix_wiring(&settings, clock.clone())
            .expect("deemix"),
    ));
    let worker_settings = Arc::new(WorkerSettings::new(&settings, clients));
    let worker = Arc::new(DownloadWorker::new(
        journal.clone(),
        worker_settings.clone(),
        SourceReadiness::new(worker_settings),
        EventHub::new(),
        Default::default(),
        WorkerPorts {
            landing,
            plugins,
            targets,
            probe_wake: Arc::new(tokio::sync::watch::Sender::new(0)),
        },
    ));

    let task_id = "0123456789abcdef0123456789ab0099";
    seed_task(&journal, task_id, "user", Some(RELEASE), 1_800_000_000.0).await;
    worker.run_once(1).await;
    looks_settle(&worker).await;

    let task = journal
        .read_task(task_id)
        .await
        .expect("reads")
        .expect("task exists");
    assert!(
        task.search_job_id.is_none(),
        "initial look with a failed source must defer via LookAgainAt instead of parking an incomplete list"
    );
    assert_eq!(task.status.as_str(), "queued");
    let searched_after_first = slskd.search_texts().len();

    // During the 15-minute defer window, another pass must neither re-search
    // nor start a download attempt.
    clock.advance(5 * 60 * 1_000);
    worker.run_once(2).await;
    looks_settle(&worker).await;
    let waiting = journal
        .read_task(task_id)
        .await
        .expect("reads")
        .expect("task exists");
    assert_eq!(waiting.status.as_str(), "queued");
    assert!(
        waiting.search_job_id.is_none(),
        "task must remain deferred during the 15-minute wait"
    );
    assert_eq!(
        slskd.search_texts().len(),
        searched_after_first,
        "no new search should run before LookAgainAt expires"
    );
    let attempt_count: i64 = db.db().one(
        "SELECT COUNT(*) FROM download_attempts WHERE task_id = ?1",
        [task_id],
    );
    assert_eq!(attempt_count, 0, "no download may start while deferred");

    // Once the 24-hour defer window passes with the source still down, the
    // task parks for manual pick instead of spinning forever.
    clock.advance(25 * 3_600 * 1_000);
    worker.run_once(3).await;
    looks_settle(&worker).await;
    let parked = journal
        .read_task(task_id)
        .await
        .expect("reads")
        .expect("task exists");
    assert!(
        parked.search_job_id.is_some(),
        "task must park after the 24-hour defer window expires"
    );
    assert_eq!(
        parked.candidate_index, None,
        "parked task waits for manual pick rather than taking an unsure copy"
    );

    drop(staging);
}
