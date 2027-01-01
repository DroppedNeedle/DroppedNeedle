//! Acquisition flows over the durable stores: the wanted watcher, status
//! sync, follow poll, upgrade sweep and drop import.
//!
//! Ticks take an explicit `now`. Stores sit on a scratch database and
//! downloads go into the real journal on it. The wanted
//! watcher searches the sources the saved settings turn on (the slskd
//! mock), the follow poll reads MusicBrainz pages from a scripted wire,
//! and flow notices go to a real event hub.

use crate::common::Probe;
use std::sync::Arc;
use std::time::Duration;

use crate::common::acquire::FixedAlbums;
use crate::common::bundles::{idle_host_over, quiet_ticks, requests_over};
use droppedneedle_acquire::clients::LiveClients;
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::dispatch::{
    DispatchOrigin, DispatchOutcome, DispatchRequest, DispatchTarget, DownloadDispatch,
};
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::plan::{ExpectedTrack, TaskPlan};
use droppedneedle_acquire::downloads::state::TaskStatus;
use droppedneedle_acquire::downloads::store::{NewTask, TaskRow};
use droppedneedle_acquire::downloads::worker::WorkerSettings;
use droppedneedle_acquire::edition::EditionMode;
use droppedneedle_acquire::flows::{
    loops::{
        FollowDeps, PruneDeps, SweepDeps, SyncDeps, WantedDeps, follow_tick, interval_seconds,
        prune_tick, sweep_tick, sync_tick, wanted_tick,
    },
    seams::TickSink,
    stores::{AdminDirectory, LibraryPresence, UpgradeWorklist},
};
use droppedneedle_acquire::follows::Follows;
use droppedneedle_acquire::held::store::{
    EntryOrigin, FileState, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
};
use droppedneedle_acquire::plugin_events::FlowTicks;
use droppedneedle_acquire::reason::Reason;
use droppedneedle_acquire::requests::{
    ledger::{BeginOutcome, RequestRecord, RequestStatus, WatchOutcome, WatchState},
    models::{AlbumIntake, RequestKind, RequestOrigin, WaitingReason},
    quota::QuotaLedger,
    service::RequestsService,
    sqlite::{RequestStore, WantedStore},
    state::RequestsState,
};
use droppedneedle_acquire::search_jobs::store::JobStore;
use droppedneedle_acquire::target::Targets;
use droppedneedle_acquire::wiring::ClientLives;
use droppedneedle_auth::{LibrarySetting, Principal, Role};
use droppedneedle_kernel::events::EventHub;
use droppedneedle_kernel::events::model::names;
use droppedneedle_kernel::ids::UuidGenerator;
use droppedneedle_kernel::runtime_config::ConfigStore;
use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
use droppedneedle_kernel::runtime_config::sections::{DownloadPolicy, WantedWatcher};
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::musicbrainz::MbSource;
use droppedneedle_providers::test_support::ScriptedWire;
use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};

const NOW: i64 = 1_700_000_000;

/// The album's tracks and their lengths in seconds.
const TRACKS: [(&str, f64); 4] = [
    ("Safe From Harm", 331.0),
    ("One Love", 288.0),
    ("Blue Lines", 261.0),
    ("Daydreaming", 249.0),
];

/// The failed download a watch follows, as [`seed_last_download`] makes it.
const LAST_DOWNLOAD: &str = "t-last";

/// `username` sharing `tracks` in `folder` as FLAC, or as 128 kbps MP3.
fn peer(username: &str, folder: &str, lossless: bool, tracks: &[(&str, f64)]) -> serde_json::Value {
    let files: Vec<serde_json::Value> = (1..)
        .zip(tracks)
        .map(|(number, (title, length))| {
            let extension = if lossless { "flac" } else { "mp3" };
            serde_json::json!({
                "filename": format!("music\\{folder}\\{number:02} {title}.{extension}"),
                "size": 30_000_000, "extension": extension, "length": length,
                "bitRate": (!lossless).then_some(128), "bitDepth": lossless.then_some(16),
                "sampleRate": 44_100})
        })
        .collect();
    serde_json::json!({"username": username, "hasFreeUploadSlot": true, "uploadSpeed": 1_000_000,
        "queueLength": 0, "fileCount": files.len(), "lockedFileCount": 0,
        "files": files, "lockedFiles": [], "token": 1})
}

/// The whole album, as the watcher's download would take it.
fn whole_album() -> serde_json::Value {
    peer("whole", "Massive Attack - Blue Lines", true, &TRACKS)
}

/// Keep the album's tracklist on task `id`, as its search did: under
/// `release` when it was asked for, else under a preferred edition.
async fn keep_tracklist(db: &AcquireDb, id: &str, release: Option<&str>) {
    let plan = TaskPlan {
        release_mbid: Some(release.unwrap_or("preferred").to_owned()),
        expected_tracks: (1..)
            .zip(TRACKS)
            .map(|(number, (title, length))| ExpectedTrack {
                track_number: number,
                disc_number: 1,
                duration_seconds: Some(length),
                recording_mbid: None,
                title: Some(title.to_owned()),
                release_track_mbid: None,
                isrcs: Vec::new(),
            })
            .collect(),
        release_preferred: release.is_none(),
        edition_mode: Some(match release {
            Some(_) => EditionMode::Pinned,
            None => EditionMode::AnyOfGroup,
        }),
        ..TaskPlan::default()
    };
    let id = id.to_owned();
    Journal::new(db.clone(), quiet_ticks())
        .run("test.keep_tracklist", move |store| {
            store.set_task_plan(&id, &plan, NOW as f64)
        })
        .await
        .expect("plan keeps");
}

/// The album's last download, failed after it read the tracklist.
async fn seed_last_download(db: &AcquireDb, rg_mbid: &str, release: Option<&str>) {
    seed_task(db, LAST_DOWNLOAD, rg_mbid, TaskStatus::Failed).await;
    keep_tracklist(db, LAST_DOWNLOAD, release).await;
}

/// One request row in `status`, owned by `user-1`.
async fn seed_request(store: &RequestStore, key: &str, status: &str, task: Option<&str>) {
    seed_request_with_release(store, key, status, task, None).await;
}

async fn seed_request_with_release(
    store: &RequestStore,
    key: &str,
    status: &str,
    task: Option<&str>,
    release_mbid: Option<&str>,
) {
    let record = RequestRecord {
        direct_at: None,
        key: key.to_owned(),
        kind: RequestKind::Album,
        status: RequestStatus::parse(status).expect("a known status"),
        artist_name: "Massive Attack".to_owned(),
        album_title: "Blue Lines".to_owned(),
        artist_mbid: None,
        year: None,
        release_mbid: release_mbid.map(str::to_owned),
        track_title: None,
        duration_seconds: None,
        track_release_group_mbid: None,
        user_id: Some("user-1".to_owned()),
        origin: DispatchOrigin::User,
        requested_by_name: None,
        requesters: Vec::new(),
        requested_at: NOW as u64,
        completed_at: None,
        task_id: task.map(str::to_owned),
        generation: 0,
        dispatch_authorized: true,
        monitor_artist: false,
        auto_download_artist: false,
        reviewed_by_name: None,
        reviewed_at: None,
        scheduled_for: None,
    };
    let outcomes = store
        .begin_batch(vec![record], "user-1", None)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(outcomes[0], BeginOutcome::Won(_)));
}

async fn status_of(store: &RequestStore, key: &str) -> String {
    store
        .get(RequestKind::Album, key)
        .await
        .unwrap()
        .unwrap()
        .status
        .as_str()
        .to_owned()
}

/// Settings beside `db`, at their defaults until a test saves one.
fn settings(db: &AcquireDb) -> ConfigStore {
    let dir = db.path().parent().expect("scratch dir").join("settings");
    droppedneedle_acquire::test_support::scratch_settings(&dir).expect("settings open")
}

/// The production dispatch over the download journal on `db`.
fn dispatch(db: &AcquireDb, settings: &ConfigStore) -> Arc<DownloadDispatch> {
    Arc::new(DownloadDispatch::new(
        Arc::new(Journal::new(db.clone(), quiet_ticks())),
        Arc::new(UuidGenerator),
        settings.live(),
    ))
}

/// One album task for `user-1` in the journal, put in `status` behind the
/// journal's back: the requests linked to it do not follow.
async fn seed_task(db: &AcquireDb, id: &str, rg_mbid: &str, status: TaskStatus) {
    let task = NewTask {
        id: id.to_owned(),
        user_id: "user-1".to_owned(),
        artist_name: "Massive Attack".to_owned(),
        album_title: rg_mbid.to_owned(),
        release_group_mbid: rg_mbid.to_owned(),
        origin: "user".to_owned(),
        retry_count: 0,
    };
    Journal::new(db.clone(), quiet_ticks())
        .run("test.seed_task", move |store| {
            store.insert_task(&task, NOW as f64)
        })
        .await
        .expect("task seeds");
    if status != TaskStatus::Queued {
        behind(db, id, status).await;
    }
}

/// Move one task to `status` with a plain write, as something outside the
/// journal would: its requests are left for the status sweep. Only a
/// settled task gets a completion time.
async fn behind(db: &AcquireDb, id: &str, status: TaskStatus) {
    let id = id.to_owned();
    let completed_at = status.is_terminal().then_some(NOW as f64);
    db.write("test.behind", move |tx| {
        tx.execute(
            "UPDATE download_tasks SET status = ?2, completed_at = ?3 WHERE id = ?1",
            rusqlite::params![id, status.as_str(), completed_at],
        )?;
        Ok(())
    })
    .await
    .expect("task moves");
}

/// Every task in the journal but [`LAST_DOWNLOAD`], oldest first.
async fn tasks(db: &AcquireDb) -> Vec<TaskRow> {
    let ids: Vec<String> = db.db().column(
        "SELECT id FROM download_tasks WHERE id <> ?1 ORDER BY created_at, rowid",
        [LAST_DOWNLOAD],
    );
    let journal = Journal::new(db.clone(), quiet_ticks());
    let mut rows = Vec::new();
    for id in ids {
        rows.push(journal.read_task(&id).await.unwrap().expect("task row"));
    }
    rows
}

/// The notices `user` would be shown on connecting now, by name.
async fn notices(events: &EventHub, user: &str) -> Vec<&'static str> {
    let mut stream = events.subscribe(user);
    let mut names = Vec::new();
    while let Ok(Some(frame)) = tokio::time::timeout(Duration::ZERO, stream.next()).await {
        names.push(frame.name());
    }
    names
}

/// The production tick sink over `events`, with a plugin host that
/// launches nothing.
async fn ticks(db: &AcquireDb, events: &EventHub) -> Arc<dyn TickSink> {
    Arc::new(FlowTicks::new(idle_host_over(db).await, events.clone()))
}

struct Wanted {
    deps: WantedDeps,
    settings: ConfigStore,
    library: Arc<LibraryPresence>,
    events: EventHub,
    slskd: MockSlskd,
}

/// The sources the saved settings turn on, over the slskd mock, with
/// slskd turned on or off.
async fn sources_over(
    db: &AcquireDb,
    settings: &ConfigStore,
    enabled: bool,
) -> (Arc<WorkerSettings>, MockSlskd) {
    let slskd = MockSlskd::start().await.expect("mock slskd starts");
    settings
        .save_secret_blocking(SlskdConnection {
            enabled,
            url: slskd.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd connection saves");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let http =
        droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http client factory");
    let clients = Arc::new(LiveClients::new(
        http.no_redirect().clone(),
        http.same_host_redirects().clone(),
        http.public_no_redirect().clone(),
        droppedneedle_providers::Providers::closed().newznab,
        ClientLives::new(settings),
        dir.join("slskd"),
        journal.clone(),
        Arc::new(Targets::new(
            journal,
            Arc::new(FixedAlbums::default()),
            crate::common::bundles::closed_catalog(db.db()).await,
        )),
        idle_host_over(db).await,
        droppedneedle_acquire::test_support::deemix_wiring(settings, db.clock().clone())
            .expect("deemix wiring"),
    ));
    let sources = Arc::new(WorkerSettings::new(settings, clients));
    (sources, slskd)
}

async fn wanted(db: &AcquireDb) -> Wanted {
    wanted_with_slskd(db, true).await
}

async fn wanted_with_slskd(db: &AcquireDb, slskd_on: bool) -> Wanted {
    db.add_user("user-1", "Owner", "user").await.unwrap();
    let settings = settings(db);
    settings
        .save_blocking(WantedWatcher {
            enabled: true,
            watch_partial_albums: false,
            max_checks_per_sweep: 20,
            auto_download_on_find: true,
        })
        .expect("watcher settings save");
    let (sources, slskd) = sources_over(db, &settings, slskd_on).await;
    slskd.script_responses(vec![whole_album()]);
    let library = Arc::new(LibraryPresence::over_catalog(db.db().clone()));
    let events = EventHub::new();
    Wanted {
        deps: WantedDeps {
            settings: settings.live(),
            watches: WantedStore::new(db.clone()),
            ledger: RequestStore::new(db.clone()),
            sources,
            downloads: dispatch(db, &settings),
            library: library.clone(),
            targets: Arc::new(Targets::new(
                Arc::new(Journal::new(db.clone(), quiet_ticks())),
                Arc::new(FixedAlbums::default()),
                crate::common::bundles::closed_catalog(db.db()).await,
            )),
            ticks: ticks(db, &events).await,
        },
        settings,
        library,
        events,
        slskd,
    }
}

/// A failed request enrols a durable watch. Due checks judge what they find
/// against the tracklist its last download kept, as the download would:
/// another album is nothing, a copy it is unsure of is listed once, one the
/// settings refuse stays quiet, and only a copy it would take
/// auto-dispatches, links the task, and reads imported once that download
/// completes, announced once. A watch the library now holds is fulfilled
/// without a download.
#[tokio::test]
async fn wanted_watch_lifecycle() {
    let clock = droppedneedle_kernel::test_support::ManualClock::at(NOW * 1_000);
    let db = AcquireDb::new(
        droppedneedle_kernel::db::Db::scratch("acquire-db").unwrap(),
        Arc::new(clock.clone()),
    );
    let rig = wanted(&db).await;
    const RELEASE: &str = "44444444-4444-4444-8444-444444444444";
    seed_last_download(&db, "rg-blue", Some(RELEASE)).await;
    seed_request_with_release(
        &rig.deps.ledger,
        "rg-blue",
        "failed",
        Some(LAST_DOWNLOAD),
        Some(RELEASE),
    )
    .await;

    let first = wanted_tick(NOW, &rig.deps).await;
    assert_eq!(first.enrolled, 1);
    let watch = WantedStore::new(db.clone())
        .get("rg-blue")
        .await
        .unwrap()
        .expect("watch persisted");
    assert_eq!(watch.state, WatchState::Watching);
    // A second sweep never enrols the same request twice, and the stored
    // due time is not reached yet.
    let again = wanted_tick(NOW, &rig.deps).await;
    assert_eq!((again.enrolled, again.checked), (0, 0));

    let other_album = [
        ("Angel", 378.0),
        ("Risingson", 298.0),
        ("Teardrop", 329.0),
        ("Inertia Creeps", 356.0),
    ];
    let unsure = |username| peer(username, "Massive Attack - Blue Lines", true, &TRACKS[..2]);
    let collection = [("Angel", 378.0), ("Teardrop", 329.0), TRACKS[1]];
    let refused = peer("lossy", "Massive Attack - Blue Lines", false, &TRACKS);
    for (what, shared, outcome, streak, told) in [
        (
            "another album by the artist",
            peer("other", "Massive Attack - Mezzanine", true, &other_album),
            WatchOutcome::Quiet,
            1,
            0,
        ),
        (
            "half of the album",
            unsure("first"),
            WatchOutcome::Found,
            0,
            1,
        ),
        (
            "the same files from another peer",
            unsure("second"),
            WatchOutcome::Seen,
            1,
            1,
        ),
        (
            "another album sharing one song",
            peer("third", "Massive Attack - Singles", true, &collection),
            WatchOutcome::Quiet,
            2,
            1,
        ),
        (
            "the album in a format the settings do not list",
            refused,
            WatchOutcome::OutsideSettings,
            3,
            1,
        ),
    ] {
        rig.slskd.script_responses(vec![shared]);
        // Past the time slskd answers are kept for.
        clock.advance(6 * 60 * 1_000);
        let watch = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
        let checked = wanted_tick(watch.next_check_at as i64, &rig.deps).await;
        assert_eq!((checked.checked, checked.dispatched), (1, 0), "{what}");
        assert!(tasks(&db).await.is_empty(), "{what} starts no download");
        let watch = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
        assert_eq!(
            (watch.last_outcome, watch.quiet_streak),
            (Some(outcome), streak),
            "{what}"
        );
        assert_eq!(
            notices(&rig.events, "user-1").await,
            vec![names::WANTED_NEW_CANDIDATES; told],
            "{what}"
        );
    }

    rig.slskd.script_responses(vec![whole_album()]);
    clock.advance(6 * 60 * 1_000);
    let watch = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    let due = watch.next_check_at as i64;
    let checked = wanted_tick(due, &rig.deps).await;
    assert_eq!((checked.checked, checked.dispatched), (1, 1));
    let queued = tasks(&db).await;
    assert_eq!(queued.len(), 1);
    assert_eq!(
        queued[0].origin,
        DispatchOrigin::Wanted,
        "a wanted find says so"
    );
    assert_eq!(queued[0].release_group_mbid, "rg-blue");
    let queued_id = queued[0].id.clone();
    let waits: Vec<(String, String)> = db
        .db()
        .rows("SELECT user_id, request_key FROM acquire_album_waits", []);
    assert_eq!(
        waits,
        [("user-1".to_owned(), "rg-blue".to_owned())],
        "whoever asked still waits, once"
    );
    let details = Journal::new(db.clone(), quiet_ticks())
        .read("test.wanted_edition", move |store| {
            store.task_details(&queued_id)
        })
        .await
        .expect("details read");
    assert_eq!(details.release_mbid.as_deref(), Some(RELEASE));
    let row = rig
        .deps
        .ledger
        .get(RequestKind::Album, "rg-blue")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.task_id.as_deref(), Some(queued[0].id.as_str()));
    assert_eq!(
        notices(&rig.events, "user-1").await,
        [names::WANTED_NEW_CANDIDATES, names::WANTED_AUTO_DISPATCHED]
    );

    // The download completes (reported twice): the request reads imported,
    // its watch is fulfilled, and it is announced once.
    assert_eq!(status_of(&rig.deps.ledger, "rg-blue").await, "downloading");
    let task = tasks(&db).await.remove(0);
    let recorded = Arc::new(crate::common::bundles::FulfilledTicks::default());
    let journal = Journal::new(db.clone(), recorded.clone());
    for _ in 0..2 {
        let id = task.id.clone();
        let _ = journal
            .run("test.complete", move |store| {
                store.transition_task(&id, TaskStatus::Completed, NOW as f64, None)
            })
            .await;
    }
    assert_eq!(status_of(&rig.deps.ledger, "rg-blue").await, "imported");
    let watch = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    assert_eq!(watch.state, WatchState::Fulfilled);
    assert_eq!(recorded.keys(), ["rg-blue"], "announced once");

    // Case "held by the library", on a rig of its own so its notices and
    // tasks are its own.
    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    seed_request(&rig.deps.ledger, "rg-blue", "failed", None).await;
    wanted_tick(NOW, &rig.deps).await;
    rig.library.add(&["rg-blue"]);
    let due = NOW + interval_seconds(None, 0, NOW);
    let summary = wanted_tick(due, &rig.deps).await;
    assert_eq!(summary.fulfilled, 1);
    assert_eq!(status_of(&rig.deps.ledger, "rg-blue").await, "imported");
    let watch = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    assert_eq!(watch.state, WatchState::Fulfilled);
    assert_eq!(
        notices(&rig.events, "user-1").await,
        [names::WANTED_FULFILLED]
    );
    assert!(tasks(&db).await.is_empty(), "nothing is downloaded");
}

// A failed request for an album out 10 days ago is checked again in 2
// days, the fast end of the cadence, not the 14 an old album waits.
#[tokio::test]
async fn a_new_album_is_rechecked_in_two_days() {
    let db = AcquireDb::scratch().unwrap();
    let mut rig = wanted(&db).await;
    // NOW is 2023-11-14 (UTC); the album came out 10 days before.
    let albums = FixedAlbums {
        first_release_dates: [("rg-blue".to_owned(), "2023-11-04".to_owned())].into(),
        ..FixedAlbums::default()
    };
    rig.deps.targets = Arc::new(Targets::new(
        Arc::new(Journal::new(db.clone(), quiet_ticks())),
        Arc::new(albums),
        crate::common::bundles::closed_catalog(db.db()).await,
    ));
    seed_request(&rig.deps.ledger, "rg-blue", "failed", None).await;

    assert_eq!(wanted_tick(NOW, &rig.deps).await.enrolled, 1);
    let watch = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    assert_eq!(watch.first_release_date.as_deref(), Some("2023-11-04"));
    assert_eq!(
        watch.next_check_at as i64 - NOW,
        2 * 86_400,
        "a new album is checked again in 2 days"
    );
}

// The watcher asks only the sources that are turned on. With slskd set up
// but turned off there is no source to ask: the watch waits, still due,
// neither rescheduled nor counted quiet, and nothing starts. With it on but
// no tracklist to judge by, as no download kept one and MusicBrainz is down,
// nothing is searched either, and the watch is tried again the next day. An
// edition MusicBrainz doesn't know is searched by name: what turns up can't be
// compared, so it is listed but doesn't keep the watch from slowing down.
#[tokio::test]
async fn wanted_waits_while_no_source_is_turned_on() {
    let db = AcquireDb::scratch().unwrap();
    let mut rig = wanted_with_slskd(&db, false).await;
    seed_request(&rig.deps.ledger, "rg-blue", "failed", None).await;
    wanted_tick(NOW, &rig.deps).await;
    let before = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    let due = before.next_check_at as i64;
    let checked = wanted_tick(due, &rig.deps).await;
    assert_eq!((checked.checked, checked.dispatched), (1, 0));
    let after = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    assert_eq!(after.next_check_at, before.next_check_at, "still due");
    assert_eq!(after.quiet_streak, 0, "not counted quiet");
    assert_eq!(after.check_count, before.check_count, "no check recorded");
    assert!(tasks(&db).await.is_empty(), "nothing is downloaded");

    // Download settings that do not read hold the watch the same way,
    // even with slskd turned on.
    let dir = db.path().parent().unwrap().join("broken-settings");
    let broken = crate::acquire_requests::unreadable_policy_store(&dir);
    let (sources, _slskd) = sources_over(&db, &broken, true).await;
    rig.deps.sources = sources;
    wanted_tick(due, &rig.deps).await;
    let held = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    assert_eq!(held.next_check_at, before.next_check_at, "still due");
    assert_eq!(held.quiet_streak, 0, "not counted quiet");
    assert_eq!(held.check_count, before.check_count, "no check recorded");
    assert!(tasks(&db).await.is_empty(), "nothing is downloaded");

    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    seed_request(&rig.deps.ledger, "rg-blue", "failed", None).await;
    wanted_tick(NOW, &rig.deps).await;
    wanted_tick(due, &rig.deps).await;
    assert!(rig.slskd.search_texts().is_empty(), "nothing is searched");
    let unread = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    assert_eq!(unread.next_check_at as i64, due + 86_400, "due in a day");
    assert_eq!(unread.check_count, before.check_count, "no check recorded");

    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    seed_request_with_release(&rig.deps.ledger, "rg-blue", "failed", None, Some("gone")).await;
    wanted_tick(NOW, &rig.deps).await;
    wanted_tick(due, &rig.deps).await;
    let unknown = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    assert_eq!(
        (unknown.new_candidate_count, unknown.quiet_streak),
        (1, 1),
        "listed, and counted quiet"
    );
}

// A removed watch does not come back from the request's failed row. It comes
// back only once that request is written again and fails again.
#[tokio::test]
async fn a_removed_watch_stays_gone_until_the_request_fails_again() {
    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    seed_request(&rig.deps.ledger, "rg-blue", "failed", None).await;
    assert_eq!(wanted_tick(NOW, &rig.deps).await.enrolled, 1);
    assert!(
        rig.deps
            .watches
            .remove("rg-blue", "user-1", false)
            .await
            .unwrap()
    );
    assert_eq!(wanted_tick(NOW, &rig.deps).await.enrolled, 0);
    let row = rig
        .deps
        .ledger
        .get(RequestKind::Album, "rg-blue")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.status,
        RequestStatus::Failed,
        "the request is untouched"
    );

    assert!(
        rig.deps
            .ledger
            .update_status(
                RequestKind::Album,
                "rg-blue",
                RequestStatus::Failed,
                None,
                None
            )
            .await
            .unwrap()
    );
    assert_eq!(wanted_tick(NOW, &rig.deps).await.enrolled, 1);
}

/// Hold one file of `user-1`'s album `rg_mbid`, downloaded by `task`:
/// the entry and the file.
async fn hold_file(db: &AcquireDb, rg_mbid: &str, task: Option<&str>) -> (i64, i64) {
    let rg_mbid = rg_mbid.to_owned();
    let task = task.map(str::to_owned);
    let (entry, file) = db
        .write("test.hold", move |tx| {
            let (entry, files) = HeldRows::new(tx).hold(
                &NewEntry {
                    user_id: Some("user-1".to_owned()),
                    origin: EntryOrigin::Download,
                    key: GroupKey::Album(rg_mbid.clone()),
                    release_group_mbid: Some(rg_mbid),
                    recording_mbid: None,
                    drop_item_id: None,
                    artist_name: None,
                    album_title: None,
                },
                &[NewFile {
                    source_task_id: task,
                    ..NewFile::new(
                        HeldRoot::Held,
                        "01.flac",
                        Reason::TargetOccupied,
                        "soulseek",
                    )
                }],
                NOW,
            )?;
            Ok((entry, files[0]))
        })
        .await
        .expect("file holds");
    (entry, file.expect("a new file is held"))
}

/// Discard held file `file` of entry `entry`.
async fn discard_file(db: &AcquireDb, entry: i64, file: i64) {
    db.write("test.discard", move |tx| {
        HeldRows::new(tx).resolve(entry, &[file], FileState::Discarded, NOW)?;
        Ok(())
    })
    .await
    .expect("file discards");
}

// A failed request whose download left a file in the held list is not
// watched: another copy would only be held the same way. Once the file is
// discarded, the request enrols.
#[tokio::test]
async fn a_request_with_a_held_file_is_not_watched() {
    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    seed_task(&db, "t-held", "rg-blue", TaskStatus::Failed).await;
    seed_request(&rig.deps.ledger, "rg-blue", "failed", Some("t-held")).await;
    let (entry, file) = hold_file(&db, "rg-blue", Some("t-held")).await;
    assert_eq!(wanted_tick(NOW, &rig.deps).await.enrolled, 0);

    discard_file(&db, entry, file).await;
    assert_eq!(wanted_tick(NOW, &rig.deps).await.enrolled, 1);
}

// A watch whose album has a file held for its owner skips its checks: no
// search, no download and none of the sweep's checks. It comes due again
// later with its streak as it was, and once the file is discarded it is
// checked as before.
#[tokio::test]
async fn a_watch_waits_while_its_album_has_a_held_file() {
    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    seed_last_download(&db, "rg-blue", None).await;
    seed_request(&rig.deps.ledger, "rg-blue", "failed", Some(LAST_DOWNLOAD)).await;
    assert_eq!(wanted_tick(NOW, &rig.deps).await.enrolled, 1);
    let before = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    let (entry, file) = hold_file(&db, "rg-blue", None).await;

    let due = before.next_check_at as i64;
    let waited = wanted_tick(due, &rig.deps).await;
    assert_eq!((waited.checked, waited.dispatched), (0, 0));
    assert!(tasks(&db).await.is_empty(), "nothing downloads");
    let after = rig.deps.watches.get("rg-blue").await.unwrap().unwrap();
    assert!(after.next_check_at > before.next_check_at, "rescheduled");
    assert_eq!(after.check_count, before.check_count, "no check recorded");
    assert_eq!(after.quiet_streak, before.quiet_streak);

    discard_file(&db, entry, file).await;
    let checked = wanted_tick(after.next_check_at as i64, &rig.deps).await;
    assert_eq!((checked.checked, checked.dispatched), (1, 1));
}

// The status sweep settles what the journal did not: rows whose task
// finished behind its back (a failed row whose retry completed included),
// and album rows with no task to follow whose album the library holds. A
// row a person decided, or a short one whose task is gone, stays. A second
// pass finds nothing.
#[tokio::test]
async fn status_sweep_settles_what_the_journal_missed() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("user-1", "Owner", "user").await.unwrap();
    let ledger = RequestStore::new(db.clone());
    seed_request(&ledger, "rg-done", "downloading", Some("task-done")).await;
    seed_request(&ledger, "rg-short", "downloading", Some("task-short")).await;
    seed_request(&ledger, "rg-retried", "failed", Some("task-retry")).await;
    seed_request(&ledger, "rg-held", "pending", None).await;
    seed_request(&ledger, "rg-gone", "failed", Some("task-cleared")).await;
    seed_request(&ledger, "rg-partial", "incomplete", Some("task-cleared-2")).await;
    seed_request(&ledger, "rg-cancelled", "cancelled", None).await;
    seed_task(&db, "task-done", "rg-done", TaskStatus::Completed).await;
    seed_task(&db, "task-short", "rg-short", TaskStatus::Partial).await;
    seed_task(&db, "task-retry", "rg-retried", TaskStatus::Completed).await;
    let library = Arc::new(LibraryPresence::over_catalog(db.db().clone()));
    library.add(&["rg-held", "rg-gone", "rg-partial", "rg-cancelled"]);
    let recorded = Arc::new(crate::common::bundles::FulfilledTicks::default());
    let deps = SyncDeps {
        ledger: ledger.clone(),
        journal: Arc::new(Journal::new(db.clone(), recorded.clone())),
        library,
        ticks: recorded.clone(),
    };
    let summary = sync_tick(NOW, &deps).await;
    assert_eq!(
        (summary.settled, summary.imported, summary.errors),
        (3, 2, 0)
    );
    assert_eq!(status_of(&ledger, "rg-done").await, "imported");
    assert_eq!(status_of(&ledger, "rg-short").await, "incomplete");
    assert_eq!(status_of(&ledger, "rg-retried").await, "imported");
    assert_eq!(status_of(&ledger, "rg-held").await, "imported");
    assert_eq!(status_of(&ledger, "rg-gone").await, "imported");
    assert_eq!(status_of(&ledger, "rg-partial").await, "incomplete");
    assert_eq!(status_of(&ledger, "rg-cancelled").await, "cancelled");
    let done = ledger
        .get(RequestKind::Album, "rg-done")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.completed_at, Some(NOW as u64));
    let mut keys = recorded.keys();
    keys.sort();
    assert_eq!(keys, ["rg-done", "rg-gone", "rg-held", "rg-retried"]);

    let again = sync_tick(NOW, &deps).await;
    assert_eq!((again.settled, again.imported, again.errors), (0, 0, 0));
    assert_eq!(recorded.keys().len(), 4, "nothing is announced twice");
}

/// One page of `Artist-1`'s release groups, as the MusicBrainz browse
/// endpoint answers it: each credited to a guest and to the artist, whose
/// name is "The Band" though the credit spells it "Band, The".
fn browse_page(releases: &[(&str, &str, &str, &[&str])]) -> String {
    let credit = |id: &str, credited: &str, name: &str| {
        serde_json::json!({
            "name": credited,
            "joinphrase": "",
            "artist": {"id": id, "name": name, "sort-name": name},
        })
    };
    let groups: Vec<serde_json::Value> = releases
        .iter()
        .map(|(id, date, kind, secondary)| {
            serde_json::json!({
                "id": id,
                "title": id,
                "first-release-date": date,
                "primary-type": kind,
                "secondary-types": secondary,
                "artist-credit": [
                    credit("artist-guest", "Guest", "Guest"),
                    credit("Artist-1", "Band, The", "The Band"),
                ],
            })
        })
        .collect();
    serde_json::json!({
        "release-group-count": groups.len(),
        "release-group-offset": 0,
        "release-groups": groups,
    })
    .to_string()
}

// The follow poll baselines first, then adds new releases to the feed and
// queues one download for the first approved auto-download follower;
// future releases are held, owned and filtered ones never appear.
#[tokio::test]
async fn follow_poll_baselines_then_emits() {
    let db = AcquireDb::scratch().unwrap();
    db.write("seed follows", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
               ('user-1', 'Admin', 'admin', 0), \
               ('user-2', 'Pending', 'user', 0); \
             INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at, last_seen_at) VALUES \
               ('tok-1', 'user-1', 'hash-1', 1, 9999999999000, 9999999999000); \
             INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
               artist_name, auto_download, followed_at, updated_at) VALUES \
               ('user-2', 'Artist-1', 'artist-1', 'The Band', 1, 1, 1), \
               ('user-1', 'Artist-1', 'artist-1', 'The Band', 1, 1, 1);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let follows = Follows::new(db.clone(), EventHub::new());
    // The first poll reads the old page; every later poll the new one.
    const MB: &str = "http://musicbrainz.test/ws/2";
    let wire = Arc::new(ScriptedWire::new());
    let json = [("content-type", "application/json")];
    let url = format!("{MB}/release-group");
    wire.answer(
        &url,
        200,
        &json,
        browse_page(&[("rg-old", "2020-01-01", "Album", &[])]),
    );
    wire.answer(
        &url,
        200,
        &json,
        browse_page(&[
            ("rg-old", "2020-01-01", "Album", &[]),
            ("rg-new", "2024-06-01", "Album", &[]),
            ("rg-future", "2025-01-01", "Single", &[]),
            ("rg-sloppy", "2024-06", "Album", &[]),
            ("rg-live", "2024-06-01", "Album", &["Live"]),
            ("rg-owned", "2024-06-01", "Album", &[]),
        ]),
    );
    let clock = droppedneedle_kernel::test_support::ManualClock::at(NOW * 1_000);
    let providers = droppedneedle_providers::Providers::unpaced_on(
        wire,
        Arc::new(clock.clone()),
        droppedneedle_providers::ProviderEndpoints::closed(),
    );
    let poll = droppedneedle_acquire::search::MusicBrainzReleasePoll::new(
        providers.musicbrainz.fixed(
            MbSource::Mirror {
                base_url: MB.to_owned(),
                rate_per_sec: 0.0,
            },
            RequestPriority::BackgroundSync,
        ),
        providers.cache.clone(),
        providers.cache.clock(),
    );
    let library = Arc::new(LibraryPresence::over_catalog(db.db().clone()));
    library.add(&["rg-owned"]);
    let settings = settings(&db);
    let downloads = dispatch(&db, &settings);
    let requests = Arc::new(RequestsService::new(&RequestsState {
        quota: Arc::new(QuotaLedger::new(settings.live(), db.clone())),
        dispatch: downloads.clone(),
        ..requests_over(&db).await
    }));
    let deps = FollowDeps {
        follows: follows.clone(),
        poll: Arc::new(poll),
        downloads,
        requests: requests.clone(),
        library,
        ticks: ticks(&db, &EventHub::new()).await,
        preferences: settings.live(),
        today: Arc::new(|| "2024-06-01".to_owned()),
    };
    let first = follow_tick(NOW, &deps).await;
    assert_eq!(first.baselined, 1);
    assert!(tasks(&db).await.is_empty());
    let again = follow_tick(NOW + 3_600, &deps).await;
    assert_eq!(again.artists_polled, 0, "a polled artist waits a day");

    clock.advance(8 * 86_400 * 1_000);
    let second = follow_tick(NOW + 86_400, &deps).await;
    assert_eq!(
        second.new_releases, 2,
        "rg-new and rg-future reach the feed"
    );
    assert_eq!(second.enqueued, 1, "one task per release");
    let queued = tasks(&db).await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].user_id, "user-1", "only the approved follower");
    assert_eq!(queued[0].release_group_mbid, "rg-new");
    assert_eq!(queued[0].artist_name, "The Band");
    let row = RequestStore::new(db.clone())
        .get(RequestKind::Album, "rg-new")
        .await
        .unwrap()
        .expect("the follow download has a request row");
    assert_eq!(row.user_id.as_deref(), Some("user-1"));
    assert_eq!(row.task_id.as_deref(), Some(queued[0].id.as_str()));
    let active = requests
        .active(
            &Principal::acting_for("user-1", Role::Admin, LibrarySetting::WHOLE, None),
            false,
        )
        .await
        .unwrap();
    assert_eq!(active.items.len(), 1, "the Requests page lists it");
    assert_eq!(active.items[0].musicbrainz_id, "rg-new");
    assert_eq!(active.items[0].origin, RequestOrigin::Follow);
    let cursor = follows.cursor("artist-1").await.unwrap().unwrap();
    assert_eq!(cursor.pending.len(), 1);
    assert_eq!(cursor.pending[0].rg_mbid, "rg-future");
    let feed: Vec<String> = db.db().column(
        "SELECT release_group_mbid FROM acquire_new_release_feed ORDER BY release_group_mbid",
        [],
    );
    assert_eq!(feed, ["rg-future", "rg-new"]);
}

/// The upgrade sweep needs both gates and an admin, and honours its cap. An
/// upgrade asked for an album already downloading answers that task as
/// active and queues nothing.
#[tokio::test]
async fn upgrade_sweep_gates_cap_and_active() {
    let db = AcquireDb::scratch().unwrap();
    // Four albums below the cutoff, one 128 kbps file each.
    db.write("test.seed_library", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'A', 'a', 'person', 0, 0);",
        )?;
        for n in 0..4 {
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, album_artist_name, grouping_source, created_at, updated_at)
                   VALUES (?1, 'r1', ?1, 'T', 't', 'ar1', 'A', 'automatic', 0, 0)",
                [format!("al{n}")],
            )?;
            tx.execute(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                   path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                   album_title, album_title_folded, file_format, bit_rate, ingest_source,
                   imported_at, membership_source, availability, embedded_release_group_mbid)
                   VALUES (?1, ?2, 'r1', ?3, ?3, ?1, 1, 0, 's', 'T', 't', 'T', 't', 'mp3', 128,
                     'scan', 0, 'automatic', 'indexed', ?4)",
                [
                    format!("t{n}"),
                    format!("al{n}"),
                    format!("/m/{n}.mp3"),
                    format!("0a0b0c0d-0000-4000-8000-{n:012}"),
                ],
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    db.add_user("user-1", "Owner", "user").await.unwrap();
    // The first album is already downloading, so the sweep queues nothing
    // for it.
    seed_task(
        &db,
        "task-0",
        "0a0b0c0d-0000-4000-8000-000000000000",
        TaskStatus::Downloading,
    )
    .await;
    let admins = AdminDirectory::over_users(db.clone());
    let settings = settings(&db);
    settings
        .save_blocking(DownloadPolicy {
            upgrade_allowed: true,
            quality_cutoff: "lossless".to_owned(),
            background_upgrade_scan_enabled: true,
            background_upgrade_max_per_run: 2,
            background_upgrade_scan_interval_hours: 12,
            ..DownloadPolicy::default()
        })
        .expect("download policy saves");
    let deps = SweepDeps {
        policy: settings.live(),
        worklist: Arc::new(UpgradeWorklist::new(db.clone())),
        admins,
        downloads: dispatch(&db, &settings),
        ticks: ticks(&db, &EventHub::new()).await,
        editions: settings.live(),
    };
    let idle = sweep_tick(NOW, &deps).await;
    assert!(idle.skipped_no_admin);
    db.add_user("admin-1", "Admin", "admin").await.unwrap();
    let swept = sweep_tick(NOW, &deps).await;
    assert_eq!(
        swept.enqueued, 2,
        "an album already downloading never counts"
    );
    let grabs: Vec<TaskRow> = tasks(&db)
        .await
        .into_iter()
        .filter(|task| task.origin == DispatchOrigin::Upgrade)
        .collect();
    assert_eq!(grabs.len(), 2);
    assert_eq!(
        grabs[0].release_group_mbid,
        "0a0b0c0d-0000-4000-8000-000000000001"
    );
    assert_eq!(grabs[0].user_id, "admin-1");

    let before = tasks(&db).await.len();
    let outcome = deps
        .downloads
        .dispatch(&DispatchRequest {
            user_id: "admin-1".to_owned(),
            target: DispatchTarget::Album {
                release_group_mbid: "0a0b0c0d-0000-4000-8000-000000000000".to_owned(),
            },
            artist_name: "Massive Attack".to_owned(),
            title: "T".to_owned(),
            origin: DispatchOrigin::Upgrade,
            release_mbid: None,
            wanted: Vec::new(),
            planned_album: None,
            idempotency_key: None,
            health_replace: None,
        })
        .await
        .unwrap();
    assert_eq!(
        outcome,
        DispatchOutcome::Active {
            task_id: "task-0".to_owned()
        }
    );
    assert_eq!(
        tasks(&db).await.len(),
        before,
        "an active upgrade queues nothing"
    );
}

// A file's release-group tag stands in for the album's identity only
// while the album has none: an album identified as another group whose
// files still carry the old tag does not make that group held.
#[tokio::test]
async fn presence_trusts_a_tag_only_for_an_unidentified_album() {
    const RG_X: &str = "0a0b0c0d-0000-4000-8000-00000000000a";
    const RG_U: &str = "0a0b0c0d-0000-4000-8000-00000000000b";
    let db = AcquireDb::scratch().unwrap();
    db.write("test.seed_library", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'A', 'a', 'person', 0, 0);",
        )?;
        for (album, tag) in [("identified", RG_X), ("unidentified", RG_U)] {
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, album_artist_name, grouping_source, created_at, updated_at)
                   VALUES (?1, 'r1', ?1, 'T', 't', 'ar1', 'A', 'automatic', 0, 0)",
                [album],
            )?;
            tx.execute(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                   path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                   album_title, album_title_folded, file_format, bit_rate, ingest_source,
                   imported_at, membership_source, availability, embedded_release_group_mbid)
                   VALUES (?1, ?2, 'r1', ?1, ?1, ?1, 1, 0, 's', 'T', 't', 'T', 't', 'mp3', 320,
                     'scan', 0, 'automatic', 'indexed', ?3)",
                [format!("t-{album}"), album.to_owned(), tag.to_owned()],
            )?;
        }
        tx.execute_batch(
            "INSERT INTO local_album_external_identities
               (local_album_id, release_group_mbid, decision_source, selected_at)
               VALUES ('identified', 'rg-y', 'automatic', 0);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let library = LibraryPresence::over_catalog(db.db().clone());
    assert!(
        !library.contains(RG_X).await,
        "an album identified as another group never holds its files' tag"
    );
    assert!(
        library.contains("rg-y").await,
        "the album's own group is held"
    );
    assert!(
        library.contains(RG_U).await,
        "an unidentified album's tag stands in for its identity"
    );
}

// The store prune drops settled requests past retention, never an active
// one, and the waits of the people on what it drops go with them.
#[tokio::test]
async fn prune_drops_only_settled_rows_past_retention() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("user-1", "Owner", "user").await.unwrap();
    let ledger = RequestStore::new(db.clone());
    seed_request(&ledger, "rg-done", "imported", None).await;
    seed_request(&ledger, "rg-failed", "failed", None).await;
    seed_request(&ledger, "rg-live", "pending", None).await;
    let dir = db.path().parent().expect("scratch").to_path_buf();
    let config = Arc::new(settings(&db));
    let platform = crate::common::TestPlatform::on(db.db(), &dir)
        .settings(config.clone())
        .build()
        .await;
    let (library, _) = crate::common::library::library_at(&platform);
    let deps = PruneDeps {
        db: db.clone(),
        settings: config.live(),
        ledger: ledger.clone(),
        watches: WantedStore::new(db.clone()),
        search_jobs: JobStore::new(db.clone()),
        albums: droppedneedle_library::removal::Mutations::new(&library),
        unheld_clean_while_off: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };

    let summary = prune_tick(NOW + 200 * 86_400, &deps).await.unwrap();
    assert_eq!(summary.requests, 2);
    let waits: Vec<(String, String)> = db
        .db()
        .rows("SELECT user_id, request_key FROM acquire_album_waits", []);
    assert_eq!(waits, [("user-1".to_owned(), "rg-live".to_owned())]);
    assert!(
        ledger
            .get(RequestKind::Album, "rg-done")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(status_of(&ledger, "rg-live").await, "pending");
}

/// `user-2`, a plain user, follows `artist-1` with auto-download approved.
async fn seed_approved_follower(db: &AcquireDb) {
    db.write("seed follows", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
               ('user-2', 'Listener', 'user', 0); \
             INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at, last_seen_at) VALUES \
               ('tok-2', 'user-2', 'hash-2', 1, 9999999999000, 9999999999000); \
             INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
               artist_name, auto_download, followed_at, updated_at) VALUES \
               ('user-2', 'Artist-1', 'artist-1', 'The Band', 1, 1, 1); \
             INSERT INTO auto_download_approvals (user_id, artist_mbid, artist_mbid_lower, \
               artist_name, state, requested_at) VALUES \
               ('user-2', 'Artist-1', 'artist-1', 'The Band', 'approved', 1);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

/// A follow poll over `db` whose MusicBrainz page lists only `rg-old` on
/// the first poll and adds `rg-new` (2024-06-01) from the second, with the
/// request intake it files follow downloads through.
async fn follow_rig(
    db: &AcquireDb,
    settings: &ConfigStore,
) -> (
    FollowDeps,
    Arc<RequestsService>,
    droppedneedle_kernel::test_support::ManualClock,
) {
    const MB: &str = "http://musicbrainz.test/ws/2";
    let wire = Arc::new(ScriptedWire::new());
    let json = [("content-type", "application/json")];
    let url = format!("{MB}/release-group");
    wire.answer(
        &url,
        200,
        &json,
        browse_page(&[("rg-old", "2020-01-01", "Album", &[])]),
    );
    wire.answer(
        &url,
        200,
        &json,
        browse_page(&[
            ("rg-old", "2020-01-01", "Album", &[]),
            ("rg-new", "2024-06-01", "Album", &[]),
        ]),
    );
    let clock = droppedneedle_kernel::test_support::ManualClock::at(NOW * 1_000);
    let providers = droppedneedle_providers::Providers::unpaced_on(
        wire,
        Arc::new(clock.clone()),
        droppedneedle_providers::ProviderEndpoints::closed(),
    );
    let poll = droppedneedle_acquire::search::MusicBrainzReleasePoll::new(
        providers.musicbrainz.fixed(
            MbSource::Mirror {
                base_url: MB.to_owned(),
                rate_per_sec: 0.0,
            },
            RequestPriority::BackgroundSync,
        ),
        providers.cache.clone(),
        providers.cache.clock(),
    );
    let downloads = dispatch(db, settings);
    let requests = Arc::new(RequestsService::new(&RequestsState {
        quota: Arc::new(QuotaLedger::new(settings.live(), db.clone())),
        dispatch: downloads.clone(),
        ..requests_over(db).await
    }));
    let deps = FollowDeps {
        follows: Follows::new(db.clone(), EventHub::new()),
        poll: Arc::new(poll),
        downloads,
        requests: requests.clone(),
        library: Arc::new(LibraryPresence::over_catalog(db.db().clone())),
        ticks: ticks(db, &EventHub::new()).await,
        preferences: settings.live(),
        today: Arc::new(|| "2024-06-01".to_owned()),
    };
    (deps, requests, clock)
}

// A follow still named "Unknown Artist" takes the name MusicBrainz credits
// the artist with on the poll: that poll's feed row and download carry it,
// the artist's older feed rows are renamed, and a follow under any other
// name keeps it.
#[tokio::test]
async fn follow_poll_names_a_placeholder_follow() {
    let db = AcquireDb::scratch().unwrap();
    db.write("seed follows", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
               ('user-1', 'Admin', 'admin', 0), \
               ('user-2', 'Listener', 'user', 0); \
             INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at, last_seen_at) VALUES \
               ('tok-ph', 'user-1', 'hash-ph', 1, 9999999999000, 9999999999000); \
             INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
               artist_name, auto_download, followed_at, updated_at) VALUES \
               ('user-1', 'Artist-1', 'artist-1', 'Unknown Artist', 1, 1, 1), \
               ('user-2', 'Artist-1', 'artist-1', 'Zed Band', 0, 1, 1); \
             INSERT INTO acquire_follow_cursors (artist_mbid_lower, baselined, next_poll_at) \
               VALUES ('artist-1', 1, 0); \
             INSERT INTO acquire_new_release_feed (release_group_mbid_lower, \
               release_group_mbid, artist_mbid_lower, artist_name, title, discovered_at) \
               VALUES ('rg-older', 'rg-older', 'artist-1', 'Unknown Artist', 'Older', 1);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let settings = settings(&db);
    let (deps, _, _) = follow_rig(&db, &settings).await;

    let summary = follow_tick(NOW, &deps).await;
    assert_eq!((summary.new_releases, summary.enqueued), (1, 1));
    let queued = tasks(&db).await;
    assert_eq!(queued[0].artist_name, "The Band", "the download");
    let row = RequestStore::new(db.clone())
        .get(RequestKind::Album, "rg-old")
        .await
        .unwrap()
        .expect("the follow download has a request row");
    assert_eq!(row.artist_name, "The Band", "the request");
    let feed: Vec<String> = db.db().column(
        "SELECT artist_name FROM acquire_new_release_feed ORDER BY release_group_mbid",
        [],
    );
    assert_eq!(feed, ["The Band", "The Band"], "the feed");
    let follows: Vec<String> = db.db().column(
        "SELECT artist_name FROM acquire_followed_artists ORDER BY user_id",
        [],
    );
    assert_eq!(follows, ["The Band", "Zed Band"], "the follows");
}

/// A follow download waits, is never dropped, and starts by itself: past
/// a full request quota, and past another user's ask that an admin
/// rejects.
#[tokio::test]
async fn follow_downloads_wait_and_start_by_themselves() {
    {
        // Over quota: a plain user's auto-download of a followed artist's
        // new release, made while their request quota is full, waits on the
        // Requests page and starts by itself once the window has room. A
        // start that cannot reach the download queue leaves it waiting,
        // never failed.
        let db = AcquireDb::scratch().unwrap();
        seed_approved_follower(&db).await;
        // The Requests page reads the quota at the real time, so the poll runs
        // on it too.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let settings = settings(&db);
        settings
            .save_blocking(DownloadPolicy {
                default_request_quota_count: 1,
                default_request_quota_days: 7,
                ..DownloadPolicy::default()
            })
            .expect("download policy saves");
        // One ask already in the window uses up the quota.
        let ledger = RequestStore::new(db.clone());
        let record = RequestRecord {
            direct_at: None,
            key: "rg-asked".to_owned(),
            kind: RequestKind::Album,
            status: RequestStatus::Imported,
            artist_name: "The Band".to_owned(),
            album_title: "Asked".to_owned(),
            artist_mbid: None,
            year: None,
            release_mbid: None,
            track_title: None,
            duration_seconds: None,
            track_release_group_mbid: None,
            user_id: Some("user-2".to_owned()),
            origin: DispatchOrigin::User,
            requested_by_name: None,
            requesters: Vec::new(),
            requested_at: now as u64,
            completed_at: None,
            task_id: None,
            generation: 0,
            dispatch_authorized: true,
            monitor_artist: false,
            auto_download_artist: false,
            reviewed_by_name: None,
            reviewed_at: None,
            scheduled_for: None,
        };
        ledger
            .begin_batch(vec![record], "user-2", None)
            .await
            .unwrap()
            .unwrap();
        let (deps, requests, clock) = follow_rig(&db, &settings).await;
        follow_tick(now, &deps).await;
        clock.advance(8 * 86_400 * 1_000);
        let polled = follow_tick(now + 86_400, &deps).await;
        assert_eq!(polled.enqueued, 0);
        assert!(tasks(&db).await.is_empty(), "nothing is downloaded");
        let follower = Principal::acting_for("user-2", Role::User, LibrarySetting::WHOLE, None);
        let active = requests.active(&follower, false).await.unwrap();
        let waiting = active
            .items
            .iter()
            .find(|item| item.musicbrainz_id == "rg-new")
            .expect("the follow download is on the Requests page");
        assert_eq!(waiting.origin, RequestOrigin::Follow);
        assert_eq!(
            waiting.waiting_reason,
            Some(WaitingReason::RequestQuotaFull)
        );

        let still = follow_tick(now + 86_400 + 60, &deps).await;
        assert_eq!(still.enqueued, 0, "the window is still full");
        assert!(tasks(&db).await.is_empty());

        // The earlier ask leaves the seven-day window, but the download queue
        // refuses the start: the request goes back to waiting.
        db.write("refuse downloads", |tx| {
            tx.execute_batch(
                "CREATE TRIGGER refuse_downloads BEFORE INSERT ON download_tasks \
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let refused = follow_tick(now + 8 * 86_400, &deps).await;
        assert_eq!(refused.enqueued, 0);
        let row = ledger
            .get(RequestKind::Album, "rg-new")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, RequestStatus::Queued, "never failed");
        assert_eq!(row.task_id, None);
        db.write("accept downloads", |tx| {
            tx.execute_batch("DROP TRIGGER refuse_downloads;")?;
            Ok(())
        })
        .await
        .unwrap();

        let freed = follow_tick(now + 8 * 86_400 + 60, &deps).await;
        assert_eq!(freed.enqueued, 1, "the waiting request starts by itself");
        let started = tasks(&db).await;
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].release_group_mbid, "rg-new");
        assert_eq!(started[0].user_id, "user-2");
        let row = ledger
            .get(RequestKind::Album, "rg-new")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.task_id.as_deref(), Some(started[0].id.as_str()));
        assert_eq!(row.status, RequestStatus::Downloading);
    }
    {
        // Past a rejected ask: a follow download that meets another user's
        // ask still waiting for an admin keeps the release held; when that
        // ask is rejected, the follower's own download goes ahead.
        let db = AcquireDb::scratch().unwrap();
        seed_approved_follower(&db).await;
        db.add_user("user-3", "Asker", "user").await.unwrap();
        let ledger = RequestStore::new(db.clone());
        let asked = RequestRecord {
            direct_at: None,
            key: "rg-new".to_owned(),
            kind: RequestKind::Album,
            status: RequestStatus::AwaitingApproval,
            artist_name: "The Band".to_owned(),
            album_title: "rg-new".to_owned(),
            artist_mbid: None,
            year: None,
            release_mbid: None,
            track_title: None,
            duration_seconds: None,
            track_release_group_mbid: None,
            user_id: Some("user-3".to_owned()),
            origin: DispatchOrigin::User,
            requested_by_name: None,
            requesters: Vec::new(),
            requested_at: NOW as u64,
            completed_at: None,
            task_id: None,
            generation: 0,
            dispatch_authorized: false,
            monitor_artist: false,
            auto_download_artist: false,
            reviewed_by_name: None,
            reviewed_at: None,
            scheduled_for: None,
        };
        ledger
            .begin_batch(vec![asked], "user-3", None)
            .await
            .unwrap()
            .unwrap();
        let settings = settings(&db);
        let (deps, _requests, clock) = follow_rig(&db, &settings).await;
        follow_tick(NOW, &deps).await;
        clock.advance(8 * 86_400 * 1_000);
        let met = follow_tick(NOW + 86_400, &deps).await;
        assert_eq!(met.enqueued, 0);
        assert!(tasks(&db).await.is_empty(), "the ask waits for an admin");

        assert!(
            ledger
                .update_status(
                    RequestKind::Album,
                    "rg-new",
                    RequestStatus::Rejected,
                    Some(NOW as u64 + 90_000),
                    None,
                )
                .await
                .unwrap()
        );
        let later = follow_tick(NOW + 2 * 86_400, &deps).await;
        assert_eq!(later.enqueued, 1, "the follower's download goes ahead");
        let started = tasks(&db).await;
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].user_id, "user-2");
        assert_eq!(started[0].release_group_mbid, "rg-new");
    }
}

/// A release group key the request routes accept.
const RG_WANTED: &str = "44444444-4444-4444-8444-444444444444";

// Cancelling a request the wanted watcher downloaded again stops its watch,
// even while the watcher is searching for the album: the search that
// answers after the cancel starts nothing, and the request stays cancelled.
#[tokio::test]
async fn cancelling_a_wanted_download_stops_its_watch() {
    let clock = droppedneedle_kernel::test_support::ManualClock::at(NOW * 1_000);
    let db = AcquireDb::new(
        droppedneedle_kernel::db::Db::scratch("acquire-db").unwrap(),
        Arc::new(clock.clone()),
    );
    let rig = wanted(&db).await;
    seed_last_download(&db, RG_WANTED, None).await;
    seed_request(&rig.deps.ledger, RG_WANTED, "failed", Some(LAST_DOWNLOAD)).await;
    for (id, name) in [("user-2", "Two"), ("user-3", "Three")] {
        db.add_user(id, name, "user").await.unwrap();
        db.write("test.joins", move |tx| {
            tx.execute(
                "INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower, \
                 requested_at) VALUES (?1, ?2, 1)",
                [id, RG_WANTED],
            )?;
            tx.execute(
                "INSERT INTO acquire_album_waits (request_key, user_id, approved, asked_at) \
                 VALUES (?2, ?1, 0, 1)",
                [id, RG_WANTED],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }
    let waiting = || -> Vec<String> {
        db.db().column(
            "SELECT user_id FROM acquire_album_waits ORDER BY user_id",
            [],
        )
    };
    wanted_tick(NOW, &rig.deps).await;
    let watch = rig.deps.watches.get(RG_WANTED).await.unwrap().unwrap();
    let checked = wanted_tick(watch.next_check_at as i64, &rig.deps).await;
    assert_eq!(checked.dispatched, 1);
    assert_eq!(waiting(), ["user-1", "user-2", "user-3"]);
    keep_tracklist(&db, &tasks(&db).await[0].id, None).await;

    let requests = RequestsService::new(&RequestsState {
        quota: Arc::new(QuotaLedger::unlimited(db.clone()).expect("quota ledger")),
        dispatch: rig.deps.downloads.clone(),
        ..requests_over(&db).await
    });
    let owner = Principal::acting_for("user-1", Role::User, LibrarySetting::WHOLE, None);
    let leaves = Principal::acting_for("user-3", Role::User, LibrarySetting::WHOLE, None);
    requests
        .cancel_one(&leaves, RG_WANTED, RequestKind::Album)
        .await
        .unwrap();
    assert_eq!(waiting(), ["user-1", "user-2"], "who left waits no more");
    let watch = rig.deps.watches.get(RG_WANTED).await.unwrap().unwrap();
    rig.slskd.reset();
    rig.slskd.set_handler_delay_ms(1_000);
    clock.advance(6 * 60 * 1_000);
    let cancel = async {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while rig.slskd.max_in_flight() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the watcher's search never reached slskd"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        requests
            .cancel_one(&owner, RG_WANTED, RequestKind::Album)
            .await
            .unwrap();
    };
    let (checked, ()) = tokio::join!(wanted_tick(watch.next_check_at as i64, &rig.deps), cancel);
    assert_eq!(checked.dispatched, 0);
    assert_eq!(status_of(&rig.deps.ledger, RG_WANTED).await, "cancelled");
    let watch = rig.deps.watches.get(RG_WANTED).await.unwrap().unwrap();
    assert_eq!(watch.state, WatchState::Stopped);
    assert_eq!(tasks(&db).await.len(), 1, "no second download");
    assert!(waiting().is_empty(), "nobody on the request waits");

    // Resuming the watch starts the cancelled request again, so everyone
    // still on it waits; stopping or removing it ends its owner's.
    let watches = &rig.deps.watches;
    for remove in [false, true] {
        let resumed = watches.resume(RG_WANTED, "user-1", false, NOW as u64).await;
        resumed.unwrap();
        assert_eq!(waiting(), ["user-1", "user-2"]);
        if remove {
            assert!(watches.remove(RG_WANTED, "user-1", false).await.unwrap());
        } else {
            watches.stop(RG_WANTED, "user-1", false).await.unwrap();
        }
        assert_eq!(waiting(), ["user-2"], "removed: {remove}");
    }
}

// A re-ask an admin rejects stops its album's watch the way a cancel does:
// with auto-download on, the watcher downloads nothing for it. Asking for
// the album again, whoever asks, arms the watch again for them.
#[tokio::test]
async fn a_rejected_re_ask_stops_its_watch() {
    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    seed_request(&rig.deps.ledger, RG_WANTED, "failed", None).await;
    wanted_tick(NOW, &rig.deps).await;

    let requests = RequestsService::new(&RequestsState {
        quota: Arc::new(QuotaLedger::unlimited(db.clone()).expect("quota ledger")),
        dispatch: rig.deps.downloads.clone(),
        ..requests_over(&db).await
    });
    let owner = Principal::acting_for("user-1", Role::User, LibrarySetting::WHOLE, None);
    let ask = AlbumIntake {
        musicbrainz_id: RG_WANTED.to_owned(),
        artist: Some("Massive Attack".to_owned()),
        album: Some("Blue Lines".to_owned()),
        year: None,
        artist_mbid: None,
        release_mbid: None,
        monitor_artist: false,
        auto_download_artist: false,
        made_from: None,
        release_date: None,
        search_now: false,
    };
    requests.request_album(&owner, &ask).await.unwrap();
    requests
        .reject_request(
            &crate::common::auth::test_admin("root"),
            RG_WANTED,
            RequestKind::Album,
        )
        .await
        .unwrap();
    assert_eq!(status_of(&rig.deps.ledger, RG_WANTED).await, "rejected");

    let watch = rig.deps.watches.get(RG_WANTED).await.unwrap().unwrap();
    let checked = wanted_tick(watch.next_check_at as i64, &rig.deps).await;
    assert_eq!(checked.dispatched, 0);
    assert!(tasks(&db).await.is_empty(), "nothing downloads");
    let watch = rig.deps.watches.get(RG_WANTED).await.unwrap().unwrap();
    assert_eq!(watch.state, WatchState::Stopped);

    db.add_user("user-2", "Other", "user").await.unwrap();
    let other = Principal::acting_for("user-2", Role::User, LibrarySetting::WHOLE, None);
    requests.request_album(&other, &ask).await.unwrap();
    let watch = rig.deps.watches.get(RG_WANTED).await.unwrap().unwrap();
    assert_eq!(watch.state, WatchState::Watching, "a new ask watches again");
    assert_eq!(watch.user_id, "user-2", "for the person who asked");
    assert!(
        watch.next_check_at > watch.created_at,
        "not while the new ask's own download starts"
    );
}

#[tokio::test]
async fn follow_poll_pauses_when_no_user_seen_in_30_days() {
    let db = AcquireDb::scratch().unwrap();
    let settings = settings(&db);
    let (deps, _, _) = follow_rig(&db, &settings).await;
    let artist_mbid = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    db.add_user("u-idle", "Idle", "user").await.unwrap();
    let stale_ms = (NOW - 35 * 86_400) * 1_000;
    db.write("stamp stale last_seen_at", move |tx| {
        tx.execute(
            "INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at, last_seen_at) \
             VALUES ('tok-idle', 'u-idle', 'hash-idle', ?1, ?2, ?1)",
            rusqlite::params![stale_ms, stale_ms + 86_400_000],
        )?;
        tx.execute(
            "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, artist_name, followed_at, updated_at) \
             VALUES ('u-idle', ?1, ?1, 'Radiohead', 1, 1)",
            [artist_mbid],
        )?;
        tx.execute(
            "INSERT INTO acquire_follow_cursors (artist_mbid_lower, baselined, next_poll_at) \
             VALUES (?1, 1, 0)",
            [artist_mbid],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let paused = follow_tick(NOW, &deps).await;
    assert_eq!(
        paused.artists_polled, 0,
        "follow poll must pause when no user has been seen in 30 days"
    );

    // Even after expired tokens are swept from auth_tokens, an idle server stays paused.
    db.write("sweep dead tokens", |tx| {
        tx.execute("DELETE FROM auth_tokens", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let still_paused = follow_tick(NOW + 86_400, &deps).await;
    assert_eq!(
        still_paused.artists_polled, 0,
        "follow poll must remain paused once expired tokens are swept"
    );
}

#[tokio::test]
async fn follow_poll_reads_fresh_feed_without_musicbrainz_calls_and_caches_fallback() {
    use droppedneedle_catalog::discover::listening::fresh;
    use std::sync::Mutex;

    const MB: &str = "http://musicbrainz.test/ws/2";
    const ARTIST_MBID: &str = "artist-1";

    let db = AcquireDb::scratch().unwrap();
    db.add_user("user-1", "Ada", "admin").await.unwrap();
    db.write("seed active token and auto-download follow", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at, last_seen_at) \
               VALUES ('tok-active', 'user-1', 'hash-active', 1, 9999999999000, 9999999999000); \
             INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
               artist_name, auto_download, followed_at, updated_at) VALUES \
               ('user-1', 'artist-1', 'artist-1', 'The Band', 1, 1, 1);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let follows = Follows::new(db.clone(), EventHub::new());

    let wire = Arc::new(ScriptedWire::new());
    let json = [("content-type", "application/json")];
    let url = format!("{MB}/release-group");
    // Poll 1 (Day 1): baseline with old album.
    wire.answer(
        &url,
        200,
        &json,
        browse_page(&[("rg-old", "2020-01-01", "Album", &[])]),
    );
    // Poll 2 (Day 9, after 7d cache expires): announces upcoming album rg-future (2024-06-11).
    wire.answer(
        &url,
        200,
        &json,
        browse_page(&[
            ("rg-old", "2020-01-01", "Album", &[]),
            ("rg-future", "2024-06-11", "Album", &[]),
        ]),
    );
    // Poll 3 (Day 17, after next 7d cache expires): reveals rg-mb-missed dated 2024-06-10
    // (during the cached week, missed by fresh_feed).
    wire.answer(
        &url,
        200,
        &json,
        browse_page(&[
            ("rg-old", "2020-01-01", "Album", &[]),
            ("rg-future", "2024-06-11", "Album", &[]),
            ("rg-mb-missed", "2024-06-10", "Album", &[]),
        ]),
    );
    let clock = droppedneedle_kernel::test_support::ManualClock::at(NOW * 1_000);
    let providers = droppedneedle_providers::Providers::unpaced_on(
        wire.clone(),
        Arc::new(clock.clone()),
        droppedneedle_providers::ProviderEndpoints::closed(),
    );
    let poll = droppedneedle_acquire::search::MusicBrainzReleasePoll::new(
        providers.musicbrainz.fixed(
            MbSource::Mirror {
                base_url: MB.to_owned(),
                rate_per_sec: 0.0,
            },
            RequestPriority::BackgroundSync,
        ),
        providers.cache.clone(),
        providers.cache.clock(),
    );
    let settings = settings(&db);
    let downloads = dispatch(&db, &settings);
    let requests = Arc::new(RequestsService::new(&RequestsState {
        quota: Arc::new(QuotaLedger::new(settings.live(), db.clone())),
        dispatch: downloads.clone(),
        ..requests_over(&db).await
    }));
    let today_val = Arc::new(Mutex::new("2024-06-01".to_owned()));
    let today_reader = Arc::clone(&today_val);
    let deps = FollowDeps {
        follows,
        poll: Arc::new(poll),
        downloads,
        requests,
        library: Arc::new(LibraryPresence::over_catalog(db.db().clone())),
        ticks: ticks(&db, &EventHub::new()).await,
        preferences: settings.live(),
        today: Arc::new(move || today_reader.lock().unwrap().clone()),
    };

    // Day 1: baseline browses MusicBrainz once.
    let first = follow_tick(NOW, &deps).await;
    assert_eq!(first.baselined, 1);
    assert_eq!(wire.sent().len(), 1);

    // Day 9: weekly MB refresh discovers upcoming rg-future (2024-06-11) -> pending, not queued yet.
    *today_val.lock().unwrap() = "2024-06-09".to_owned();
    clock.advance(8 * 86_400 * 1_000);
    let announced = follow_tick(NOW + 8 * 86_400, &deps).await;
    assert_eq!(announced.new_releases, 1);
    assert_eq!(announced.enqueued, 0, "future album waits for release day");
    assert_eq!(wire.sent().len(), 2);

    // Day 10: fresh_feed has rg-fresh (NOT rg-future). Must make 0 MB calls,
    // surface rg-fresh, AND keep rg-future in pending.
    *today_val.lock().unwrap() = "2024-06-10".to_owned();
    clock.advance(86_400 * 1_000);
    let feed = serde_json::json!({
        "read_at": (NOW + 9 * 86_400) * 1_000,
        "rows": [{
            "release_group_mbid": "rg-fresh",
            "title": "Fresh Album",
            "artist_name": "The Band",
            "artist_mbids": [ARTIST_MBID],
            "release_date": "2024-06-10",
            "primary_type": "Album",
            "secondary_type": null
        }]
    });
    providers.cache.set_bytes(
        &fresh::key(),
        serde_json::to_vec(&feed).unwrap(),
        Duration::from_secs(24 * 3_600),
    );
    let day10 = follow_tick(NOW + 9 * 86_400, &deps).await;
    assert_eq!(day10.new_releases, 1, "fresh_feed surfaces rg-fresh");
    assert_eq!(day10.enqueued, 1, "rg-fresh queues immediately");
    assert_eq!(
        wire.sent().len(),
        2,
        "fresh_feed overlay uses cached MB browse with 0 MusicBrainz calls"
    );

    // Day 11: rg-future reaches release date (2024-06-11) inside the 7-day cache
    // window without being in fresh_feed; must still enqueue with 0 MB calls!
    *today_val.lock().unwrap() = "2024-06-11".to_owned();
    clock.advance(86_400 * 1_000);
    let day11 = follow_tick(NOW + 10 * 86_400, &deps).await;
    assert_eq!(
        day11.enqueued, 1,
        "pending rg-future must survive fresh_feed ticks and queue on release day"
    );
    assert_eq!(
        wire.sent().len(),
        2,
        "7-day MB cache avoids re-browsing MusicBrainz"
    );

    // Day 17: 7-day MB cache expires; weekly reconciliation browses MB again
    // and catches rg-mb-missed (dated 2024-06-10) because cursor_date stayed at
    // 2024-06-09 during cached ticks.
    *today_val.lock().unwrap() = "2024-06-17".to_owned();
    providers.cache.forget(&[fresh::key()]).await;
    clock.advance(6 * 86_400 * 1_000);
    let day17 = follow_tick(NOW + 16 * 86_400, &deps).await;
    assert_eq!(
        day17.new_releases, 1,
        "weekly MB fallback must catch releases dated during the 7-day cache window"
    );
    assert_eq!(
        wire.sent().len(),
        3,
        "weekly MB fallback runs once after 7 days"
    );
}

/// Partial album watches check edition completeness rather than plain album
/// ownership: a partial album with missing audio tracks enrols and stays
/// watching until its missing tracks land, records unread MusicBrainz target
/// lookups cleanly as an error outcome without inflating `check_count`, and
/// settles as fulfilled only once zero audio tracks remain missing.
#[tokio::test]
async fn partial_watch_enrols_and_waits_for_missing_tracks() {
    use droppedneedle_acquire::requests::ledger::WatchKind;
    use droppedneedle_kernel::db::Lane;
    use droppedneedle_library::identify::sqlite::SqliteIdentifyStore;
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};

    const RG: &str = "11111111-2222-4333-8444-555555555555";
    const REL: &str = "aaaaaaaa-2222-4333-8444-555555555555";

    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    // Enable partial-album watching on the live watcher settings store.
    rig.settings
        .save_blocking(WantedWatcher {
            enabled: true,
            watch_partial_albums: true,
            max_checks_per_sweep: 20,
            auto_download_on_find: true,
        })
        .expect("watcher settings save");

    // Seed a 2-track MusicBrainz release document and a library copy holding
    // only track 1 of 2 (owned by the library, yet incomplete).
    let release = Release {
        id: REL.to_owned(),
        release_group_id: RG.to_owned(),
        title: "Partial Record".to_owned(),
        artists: vec![CreditedArtist {
            id: "cccccccc-2222-4333-8444-555555555555".to_owned(),
            name: "Massive Attack".to_owned(),
            ..CreditedArtist::default()
        }],
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 2,
        }],
        tracks: vec![
            ReleaseTrack {
                id: "dddddddd-0001-4333-8444-555555555555".to_owned(),
                recording_id: "eeeeeeee-0001-4333-8444-555555555555".to_owned(),
                title: "Safe From Harm".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(331_000),
                ..ReleaseTrack::default()
            },
            ReleaseTrack {
                id: "dddddddd-0002-4333-8444-555555555555".to_owned(),
                recording_id: "eeeeeeee-0002-4333-8444-555555555555".to_owned(),
                title: "One Love".to_owned(),
                disc: 1,
                position: 2,
                absolute_position: 2,
                length_ms: Some(288_000),
                ..ReleaseTrack::default()
            },
        ],
        ..Release::default()
    };
    SqliteIdentifyStore::new(db.db().clone(), db.clock().clone())
        .save_release(&release, Lane::Background)
        .expect("release document saves");

    db.write("test.seed_partial_album", move |tx| {
        tx.execute(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
             VALUES ('art-1', 'Massive Attack', 'massive attack', 'group', 1, 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, album_artist_name, grouping_source, created_at, updated_at) \
             VALUES ('alb-partial', 'r1', 'alb-partial', 'Partial Record', 'partial record', \
             'art-1', 'Massive Attack', 'automatic', 1, 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) \
             VALUES ('alb-partial', 'musicbrainz', ?1, ?2, 'manual', 1)",
            rusqlite::params![RG, REL],
        )?;
        tx.execute(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, album_title, album_title_folded, disc_number, track_number, \
             duration_seconds, duration_measured, file_format, availability, ingest_source, \
             imported_at, membership_source) \
             VALUES ('trk-1', 'alb-partial', 'r1', '/music/01.flac', '01.flac', 'h1', 100, 1, \
             's1', 'Safe From Harm', 'safe from harm', 'Massive Attack', 'Partial Record', \
             'partial record', 1, 1, 331.0, 1, 'flac', 'indexed', 'scan', 1, 'automatic')",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
             VALUES ('trk-1', 'musicbrainz', 'eeeeeeee-0001-4333-8444-555555555555', ?1, \
             'dddddddd-0001-4333-8444-555555555555', 'manual', 1)",
            rusqlite::params![REL],
        )?;
        Ok(())
    })
    .await
    .expect("partial library copy seeded");

    // Incomplete album request must enrol even though the library owns 1 track.
    seed_request(&rig.deps.ledger, RG, "incomplete", None).await;
    // A second failed request with no stored release document exercises
    // persistent MusicBrainz target-lookup failure handling on Wanted rows.
    const RG_UNREAD: &str = "99999999-2222-4333-8444-555555555555";
    seed_request(&rig.deps.ledger, RG_UNREAD, "failed", None).await;
    let first = wanted_tick(NOW, &rig.deps).await;
    assert_eq!(
        first.enrolled, 2,
        "partial album with missing tracks and missing album must both enrol"
    );
    let watch = rig.deps.watches.get(RG).await.unwrap().expect("enrolled");
    assert_eq!(watch.kind, WatchKind::Partial);
    assert_eq!(watch.state, WatchState::Watching);

    // When due while track 2 is still missing:
    // - the partial watch must stay Watching (never settled early as InLibrary)
    // - the unread missing watch must record WatchOutcome::Error and increment
    //   summary.errors without inflating check_count.
    let due = watch.next_check_at as i64;
    let checked = wanted_tick(due, &rig.deps).await;
    assert_eq!(
        checked.fulfilled, 0,
        "still partial: must not settle as fulfilled"
    );
    assert_eq!(
        checked.errors, 1,
        "unread MB tracklist must count as an error"
    );
    let after_partial = rig.deps.watches.get(RG).await.unwrap().expect("watch kept");
    assert_eq!(after_partial.state, WatchState::Watching);
    let after_unread = rig
        .deps
        .watches
        .get(RG_UNREAD)
        .await
        .unwrap()
        .expect("unread watch kept");
    assert_eq!(after_unread.state, WatchState::Watching);
    assert_eq!(after_unread.last_outcome, Some(WatchOutcome::Error));
    assert_eq!(
        after_unread.check_count, 0,
        "unread target must not inflate check_count"
    );
    assert_eq!(after_unread.next_check_at as i64, due + 86_400);

    // Land the missing second track so zero audio tracks remain missing.
    db.write("test.complete_partial_album", move |tx| {
        tx.execute(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, album_title, album_title_folded, disc_number, track_number, \
             duration_seconds, duration_measured, file_format, availability, ingest_source, \
             imported_at, membership_source) \
             VALUES ('trk-2', 'alb-partial', 'r1', '/music/02.flac', '02.flac', 'h2', 100, 1, \
             's2', 'One Love', 'one love', 'Massive Attack', 'Partial Record', \
             'partial record', 1, 2, 288.0, 1, 'flac', 'indexed', 'scan', 1, 'automatic')",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
             VALUES ('trk-2', 'musicbrainz', 'eeeeeeee-0002-4333-8444-555555555555', ?1, \
             'dddddddd-0002-4333-8444-555555555555', 'manual', 1)",
            rusqlite::params![REL],
        )?;
        Ok(())
    })
    .await
    .expect("missing track landed");

    let next_due = after_partial.next_check_at as i64;
    let settled = wanted_tick(next_due, &rig.deps).await;
    assert_eq!(
        settled.fulfilled, 1,
        "complete album must settle partial watch"
    );
    let done = rig
        .deps
        .watches
        .get(RG)
        .await
        .unwrap()
        .expect("fulfilled watch");
    assert_eq!(done.state, WatchState::Fulfilled);
    assert_eq!(status_of(&rig.deps.ledger, RG).await, "imported");
}

/// Stopping a failed album task before the Wanted sweep runs must tombstone
/// the request's watch generation so the sweep does not enrol a fresh watch,
/// while a later explicit re-request bumps generation and enrols cleanly.
#[tokio::test]
async fn stop_task_tombstones_before_wanted_sweep() {
    let db = AcquireDb::scratch().unwrap();
    let rig = wanted(&db).await;
    seed_task(&db, "t-stop-tombstone", "rg-stop", TaskStatus::Failed).await;
    seed_request(
        &rig.deps.ledger,
        "rg-stop",
        "failed",
        Some("t-stop-tombstone"),
    )
    .await;

    // User stops the failed task before any Wanted sweep has enrolled a watch.
    let journal = Journal::new(db.clone(), quiet_ticks());
    let task = journal
        .read_task("t-stop-tombstone")
        .await
        .expect("reads task")
        .expect("task present");
    journal
        .run("test.stop_task", move |store| {
            store.stop_task(&task, NOW as f64)
        })
        .await
        .expect("stop_task succeeds");

    // The 15-minute Wanted sweep runs and must not enrol a watch.
    let sweep = wanted_tick(NOW + 900, &rig.deps).await;
    assert_eq!(
        sweep.enrolled, 0,
        "stopped task must tombstone request_history before Wanted sweep runs"
    );
    assert!(
        rig.deps.watches.get("rg-stop").await.unwrap().is_none(),
        "no watch should be created for a stopped request"
    );

    // A later explicit re-request bumps request_history.generation, so if it
    // fails again it enrols cleanly.
    assert!(
        rig.deps
            .ledger
            .update_status(
                RequestKind::Album,
                "rg-stop",
                RequestStatus::Failed,
                None,
                None
            )
            .await
            .unwrap()
    );
    let reenrol = wanted_tick(NOW + 1_800, &rig.deps).await;
    assert_eq!(
        reenrol.enrolled, 1,
        "explicit re-request after stop must enrol cleanly"
    );

    // Stopping a failed background upgrade task must NOT tombstone an
    // incomplete user request watch for the same album.
    rig.settings
        .save_blocking(WantedWatcher {
            enabled: true,
            watch_partial_albums: true,
            max_checks_per_sweep: 20,
            auto_download_on_find: true,
        })
        .expect("watcher settings save");
    seed_request(&rig.deps.ledger, "rg-upgrade-stop", "incomplete", None).await;
    let upgrade_task = NewTask {
        id: "t-upgrade-stop".to_owned(),
        user_id: "user-1".to_owned(),
        artist_name: "Massive Attack".to_owned(),
        album_title: "rg-upgrade-stop".to_owned(),
        release_group_mbid: "rg-upgrade-stop".to_owned(),
        origin: "upgrade".to_owned(),
        retry_count: 0,
    };
    journal
        .run("test.seed_upgrade_task", move |store| {
            store.insert_task(&upgrade_task, NOW as f64)
        })
        .await
        .expect("upgrade task seeds");
    behind(&db, "t-upgrade-stop", TaskStatus::Failed).await;
    let upgrade_row = journal
        .read_task("t-upgrade-stop")
        .await
        .expect("reads upgrade task")
        .expect("upgrade task present");
    journal
        .run("test.stop_upgrade_task", move |store| {
            store.stop_task(&upgrade_row, (NOW + 1_900) as f64)
        })
        .await
        .expect("stop_task on upgrade succeeds");

    let after_upgrade_stop = wanted_tick(NOW + 2_700, &rig.deps).await;
    assert_eq!(
        after_upgrade_stop.enrolled, 1,
        "stopping a background upgrade task must not tombstone an incomplete user request"
    );
    assert!(
        rig.deps
            .watches
            .get("rg-upgrade-stop")
            .await
            .unwrap()
            .is_some(),
        "incomplete user request watch must still enrol after stopping an upgrade task"
    );
}

#[tokio::test]
async fn canonical_mb_cache_shared_across_catalog_acquire_identify_and_follow_poll() {
    use droppedneedle_acquire::search::MusicBrainzReleasePoll;
    use droppedneedle_acquire::target::lookup::{AlbumLookup as _, MusicBrainzAlbums};
    use droppedneedle_catalog::enrichment::library::LiveEnrichment;
    use droppedneedle_catalog::metadata::{
        Catalog, library::LocalCatalog, upstream::LiveCatalogSettings, upstream::Upstream,
    };
    use droppedneedle_kernel::runtime_config::sections::{MbSourceMode, MusicBrainzSettings};
    use droppedneedle_library::identify::sources::{
        CachedMusicBrainz, ReleaseAnswer, ReleaseSource as _,
    };
    use droppedneedle_library::management::enrich::{CachePeek, EnrichmentPort as _};
    use droppedneedle_providers::ProviderEndpoints;

    const MB: &str = "http://mb.shared.test/ws/2";
    const ARTIST: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    const RG: &str = "b1392450-e666-3926-a536-22c65f834433";
    const REL: &str = "7ce871a0-34b2-40e0-a77e-39b1268f1f61";

    let dir = crate::common::ScratchDir::new("canonical-mb-shared");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        NOW * 1_000,
    ));
    let db = droppedneedle_kernel::db::Db::scratch("canonical-mb-shared").unwrap();
    let config = ConfigStore::scratch(
        &dir.join("cfg"),
        droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[5u8; 32]).unwrap(),
    )
    .unwrap();
    let crypto = droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[5u8; 32]).unwrap();
    config
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Official,
            selected_source_mode: MbSourceMode::Official,
            ..MusicBrainzSettings::default()
        })
        .await
        .unwrap();

    let wire = Arc::new(ScriptedWire::new());
    let json_hdr = [("content-type", "application/json")];
    wire.answer(
        &format!("{MB}/release/{REL}"),
        200,
        &json_hdr,
        include_str!("../fixtures/musicbrainz/release_lookup_classical.json"),
    );
    wire.answer(
        &format!("{MB}/release-group/{RG}"),
        200,
        &json_hdr,
        serde_json::json!({
            "id": RG,
            "title": "OK Computer",
            "first-release-date": "1997-05-21",
            "primary-type": "Album",
            "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}],
            "releases": [{"id": REL, "title": "OK Computer", "status": "Official", "date": "1997-05-21", "media": [{"format": "CD", "track-count": 7}]}],
            "tags": [{"name": "alternative rock", "count": 42}],
            "genres": [{"id": "g-1", "name": "art rock", "count": 55}],
            "relations": []
        })
        .to_string(),
    );
    wire.answer(
        &format!("{MB}/artist/{ARTIST}"),
        200,
        &json_hdr,
        serde_json::json!({
            "id": ARTIST,
            "name": "Radiohead",
            "disambiguation": "UK rock band",
            "aliases": [],
            "tags": [],
            "relations": []
        })
        .to_string(),
    );
    wire.answer(
        &format!("{MB}/release-group"),
        200,
        &json_hdr,
        serde_json::json!({
            "release-group-count": 1,
            "release-group-offset": 0,
            "release-groups": [{
                "id": RG,
                "title": "OK Computer",
                "primary-type": "Album",
                "secondary-types": [],
                "first-release-date": "1997-05-21",
                "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}]
            }]
        })
        .to_string(),
    );
    // Second browse response after day 7 expiry:
    wire.answer(
        &format!("{MB}/release-group"),
        200,
        &json_hdr,
        serde_json::json!({
            "release-group-count": 1,
            "release-group-offset": 0,
            "release-groups": [{
                "id": RG,
                "title": "OK Computer",
                "primary-type": "Album",
                "secondary-types": [],
                "first-release-date": "1997-05-21",
                "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}]
            }]
        })
        .to_string(),
    );

    let providers = Arc::new(droppedneedle_providers::Providers::unpaced_on(
        wire.clone(),
        clock.clone(),
        ProviderEndpoints {
            musicbrainz: MB.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let mb_source = providers.musicbrainz.live_source(config.live());
    let listening = droppedneedle_media::playback::listening::ListeningStore::new(
        db.clone(),
        Arc::new(crypto),
        clock.clone(),
    );
    let upstream = Upstream::new(
        providers.clone(),
        Arc::new(LiveCatalogSettings::new(&config)),
        listening,
    );
    let catalog = Catalog::new(
        upstream.clone(),
        LocalCatalog::new(db.clone()),
        crate::common::bundles::quiet_page_sources(&db, clock.clone()),
    );
    let acquire_albums = MusicBrainzAlbums::new(
        providers
            .musicbrainz
            .live(mb_source.clone(), RequestPriority::BackgroundSync),
        providers.cache.clone(),
    );
    let identify_mb = CachedMusicBrainz::new(
        &providers.musicbrainz,
        mb_source.clone(),
        providers.cache.clone(),
        RequestPriority::BackgroundSync,
    );
    let poll = MusicBrainzReleasePoll::new(
        providers
            .musicbrainz
            .live(mb_source, RequestPriority::BackgroundSync),
        providers.cache.clone(),
        clock.clone(),
    );
    let artwork = droppedneedle_catalog::artwork::ArtworkService::new(
        droppedneedle_catalog::artwork::cache::ArtworkCache::new(
            dir.join("covers"),
            1024 * 1024,
            clock.clone(),
        ),
        droppedneedle_catalog::artwork::local::LocalArtwork::new(
            db.clone(),
            droppedneedle_kernel::db::manual_covers::beside(db.path()),
        ),
        Arc::new(providers.coverart.clone()),
        config.live(),
        Arc::new(providers.images.clone()),
        Arc::new(droppedneedle_catalog::metadata::precache::CatalogArtistImages(catalog.clone())),
    );
    let enrichment = LiveEnrichment::new(
        upstream,
        artwork,
        droppedneedle_catalog::lyrics::OnlineLyrics::new(&providers, config.live()),
        providers.acoustid.clone(),
        config.live(),
    );

    let view = droppedneedle_catalog::local::view::LibraryView::of_app(
        "user-1",
        Role::User,
        LibrarySetting::WHOLE,
    );

    // 1. Release group shared across catalog -> enrichment -> acquire -> identify = 1 HTTP call.
    let _basic = catalog.album_basic(&view, RG).await.unwrap();
    let peeked = enrichment.peek_musicbrainz_release_group_tags(RG).await;
    assert!(
        matches!(peeked, CachePeek::Hit(ref tags) if !tags.is_empty()),
        "enrichment must read canonical rg cache: {peeked:?}"
    );
    let first_date = acquire_albums.first_release_date(RG).await.unwrap();
    assert_eq!(first_date.as_deref(), Some("1997-05-21"));
    let canonical_rg = identify_mb.canonical_release_group(RG).await.unwrap();
    assert_eq!(canonical_rg.as_deref(), Some(RG));
    let rg_calls = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == format!("/ws/2/release-group/{RG}"))
        .count();
    assert_eq!(
        rg_calls, 1,
        "catalog + enrichment + acquire + identify must share 1 release-group call"
    );

    // 2. Release shared across catalog -> acquire -> identify = 1 HTTP call with canonical 7 includes.
    let _tracks = catalog.edition_tracks(REL).await.unwrap();
    let purchase = catalog.album_purchase_options(RG).await.unwrap();
    assert!(
        !purchase.digital.is_empty(),
        "canonical release cache must retain url-rels for release-level purchase options"
    );
    let acq_rel = acquire_albums
        .release(REL)
        .await
        .unwrap()
        .expect("acquire release");
    assert_eq!(acq_rel.barcode.as_deref(), Some("888880520562"));
    assert_eq!(acq_rel.tracks[0].isrcs, vec!["DEE860800220"]);
    let id_rel = identify_mb.release_answer(REL).await.unwrap();
    let ReleaseAnswer::Found(identified) = id_rel else {
        panic!("expected ReleaseAnswer::Found, got {id_rel:?}");
    };
    assert_eq!(
        identified.release_group_id,
        "94416ade-2459-4d90-af9e-0a8615e9177f"
    );
    let rel_calls: Vec<_> = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == format!("/ws/2/release/{REL}"))
        .cloned()
        .collect();
    assert_eq!(
        rel_calls.len(),
        1,
        "catalog + acquire + identify must share 1 release call"
    );
    assert_eq!(
        rel_calls[0].query("inc").as_deref(),
        Some("artist-credits+genres+isrcs+labels+recordings+release-groups+url-rels")
    );

    // 2b. Merged/redirected release MBID follows real 301 Location hops
    // (OLD_REL -> MID_REL -> REL) and persists intermediate hops in
    // `CachedLookup.redirects` through `metadata-cache.db`.
    const OLD_REL: &str = "11111111-1111-4111-8111-111111111111";
    const MID_REL: &str = "22222222-2222-4222-8222-222222222222";
    let loc_mid = format!("{MB}/release/{MID_REL}");
    let loc_rel = format!("{MB}/release/{REL}");
    wire.answer(
        &format!("{MB}/release/{OLD_REL}"),
        301,
        &[("location", loc_mid.as_str())],
        "",
    );
    wire.answer(
        &format!("{MB}/release/{MID_REL}"),
        301,
        &[("location", loc_rel.as_str())],
        "",
    );
    let _ = catalog.edition_tracks(OLD_REL).await.unwrap();
    let calls_before_identify = wire.sent().len();
    let redirected = identify_mb.release_answer(OLD_REL).await.unwrap();
    let ReleaseAnswer::Found(redirected_rel) = redirected else {
        panic!("expected ReleaseAnswer::Found on merged release, got {redirected:?}");
    };
    assert_eq!(redirected_rel.id, REL);
    assert!(
        redirected_rel.old_ids.contains(&OLD_REL.to_owned()),
        "canonical cache must preserve initial redirect id: {:?}",
        redirected_rel.old_ids
    );
    assert!(
        redirected_rel.old_ids.contains(&MID_REL.to_owned()),
        "canonical cache must persist intermediate 301 hop in CachedLookup.redirects: {:?}",
        redirected_rel.old_ids
    );
    assert_eq!(
        wire.sent().len(),
        calls_before_identify,
        "identify must read merged release + redirect hops from metadata-cache.db with 0 HTTP calls"
    );
    let old_rel_calls = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == format!("/ws/2/release/{OLD_REL}"))
        .count();
    let mid_rel_calls = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == format!("/ws/2/release/{MID_REL}"))
        .count();
    assert_eq!(old_rel_calls, 1);
    assert_eq!(mid_rel_calls, 1);

    // 3. Artist detail shared across catalog -> identify = 1 HTTP call, and
    // artist discography shared with follow_poll at day 4 (stale for 3d DISCOGRAPHY, fresh for 7d follow_poll).
    let _artist = catalog.artist(&view, ARTIST).await.unwrap();
    let id_artist = identify_mb.canonical_artist(ARTIST).await.unwrap();
    assert!(
        matches!(
            id_artist,
            droppedneedle_library::identify::sources::ArtistAnswer::Current {
                disambiguation: Some(ref d)
            } if d == "UK rock band"
        ),
        "identify must reuse canonical artist cache: {id_artist:?}"
    );
    let artist_calls = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == format!("/ws/2/artist/{ARTIST}"))
        .count();
    assert_eq!(
        artist_calls, 1,
        "catalog + identify must share 1 canonical artist call"
    );
    let browse_after_catalog = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == "/ws/2/release-group")
        .count();
    assert_eq!(browse_after_catalog, 1);

    clock.advance(4 * 86_400 * 1_000);
    let polled_day4 = poll.poll_releases(ARTIST).await.unwrap();
    assert!(
        polled_day4.from_cache,
        "day-4 follow_poll must hit canonical artist_rgs"
    );
    assert_eq!(polled_day4.artist_name.as_deref(), Some("Radiohead"));
    assert_eq!(polled_day4.releases.len(), 1);
    let browse_day4 = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == "/ws/2/release-group")
        .count();
    assert_eq!(browse_day4, 1, "day-4 follow_poll must make 0 MB calls");

    // Day 8 (past 7d): follow_poll refreshes from MusicBrainz.
    clock.advance(4 * 86_400 * 1_000);
    let polled_day8 = poll.poll_releases(ARTIST).await.unwrap();
    assert!(!polled_day8.from_cache, "day-8 follow_poll must refresh");
    let browse_day8 = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == "/ws/2/release-group")
        .count();
    assert_eq!(browse_day8, 2, "day-8 follow_poll refreshes once");
}

/// Baseline follow polls seed strictly future releases (`YYYY-MM-DD` and
/// future `YYYY-MM`) into `acquire_new_release_feed` without auto-downloading
/// them, while excluding non-future partial dates; operational retention
/// never prunes future-dated feed rows even past 180 days after discovery.
#[tokio::test]
async fn follow_baseline_seeds_future_releases_and_retention_preserves_future_rows() {
    let db = AcquireDb::scratch().unwrap();
    db.write("seed follows", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
               ('user-1', 'Ada', 'admin', 0); \
             INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at, last_seen_at) VALUES \
               ('tok-1', 'user-1', 'hash-1', 1, 9999999999000, 9999999999000); \
             INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
               artist_name, auto_download, followed_at, updated_at) VALUES \
               ('user-1', 'artist-1', 'artist-1', 'The Band', 1, 1, 1);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let follows = Follows::new(db.clone(), EventHub::new());

    const MB: &str = "http://musicbrainz.test/ws/2";
    let wire = Arc::new(ScriptedWire::new());
    let json = [("content-type", "application/json")];
    wire.answer(
        &format!("{MB}/release-group"),
        200,
        &json,
        browse_page(&[
            ("rg-past", "2020-01-01", "Album", &[]),
            ("rg-cur-month", "2024-06", "Album", &[]),
            ("rg-year-only", "2027", "Album", &[]),
            ("rg-future-day", "2025-10-16", "Album", &[]),
            ("rg-future-month", "2025-11", "Album", &[]),
            ("rg-future-owned", "2025-12-01", "Album", &[]),
        ]),
    );
    let clock = droppedneedle_kernel::test_support::ManualClock::at(NOW * 1_000);
    let providers = droppedneedle_providers::Providers::unpaced_on(
        wire,
        Arc::new(clock.clone()),
        droppedneedle_providers::ProviderEndpoints::closed(),
    );
    let poll = droppedneedle_acquire::search::MusicBrainzReleasePoll::new(
        providers.musicbrainz.fixed(
            MbSource::Mirror {
                base_url: MB.to_owned(),
                rate_per_sec: 0.0,
            },
            RequestPriority::BackgroundSync,
        ),
        providers.cache.clone(),
        providers.cache.clock(),
    );
    let library = Arc::new(LibraryPresence::over_catalog(db.db().clone()));
    library.add(&["rg-future-owned"]);
    let settings = settings(&db);
    let downloads = dispatch(&db, &settings);
    let requests = Arc::new(RequestsService::new(&RequestsState {
        quota: Arc::new(QuotaLedger::new(settings.live(), db.clone())),
        dispatch: downloads.clone(),
        ..requests_over(&db).await
    }));
    let deps = FollowDeps {
        follows: follows.clone(),
        poll: Arc::new(poll),
        downloads,
        requests,
        library,
        ticks: ticks(&db, &EventHub::new()).await,
        preferences: settings.live(),
        today: Arc::new(|| "2024-06-01".to_owned()),
    };

    let first = follow_tick(NOW, &deps).await;
    assert_eq!(first.baselined, 1);
    assert!(
        tasks(&db).await.is_empty(),
        "baseline poll must never auto-download"
    );
    let cursor = follows.cursor("artist-1").await.unwrap().unwrap();
    assert!(
        cursor.pending.is_empty(),
        "baseline poll must not enqueue auto-download pending holds"
    );

    let feed: Vec<(String, Option<String>)> = db
        .db()
        .read("test.feed", |conn| {
            let mut stmt = conn.prepare(
                "SELECT release_group_mbid, first_release_date \
                 FROM acquire_new_release_feed ORDER BY release_group_mbid",
            )?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, droppedneedle_kernel::db::DbError>(rows)
        })
        .await
        .unwrap();
    assert_eq!(
        feed,
        vec![
            ("rg-future-day".to_owned(), Some("2025-10-16".to_owned())),
            ("rg-future-month".to_owned(), Some("2025-11".to_owned())),
        ],
        "baseline seeds only unowned strictly future YYYY-MM-DD and YYYY-MM releases with raw dates"
    );

    // Retention prune 200 days later (still in 2024-12-18, before 2025-10-16)
    // must preserve future-dated rows while pruning old past/undated rows.
    db.write("test.seed_old_past", |tx| {
        tx.execute(
            "INSERT INTO acquire_new_release_feed (
               release_group_mbid_lower, release_group_mbid, artist_mbid_lower,
               artist_name, title, primary_type, first_release_date, discovered_at
             ) VALUES ('rg-old-past', 'rg-old-past', 'artist-1', 'The Band',
               'Old Past', 'Album', '2024-01-01', 1000)",
            [],
        )?;
        tx.execute(
            "UPDATE acquire_new_release_feed SET discovered_at = 1000",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let late_2024 = time::Date::from_calendar_date(2024, time::Month::December, 18)
        .unwrap()
        .with_hms(0, 0, 0)
        .unwrap()
        .assume_utc()
        .unix_timestamp();
    let pruned = droppedneedle_acquire::flows::retention::prune_operational_history(&db, late_2024)
        .await
        .unwrap();
    assert_eq!(pruned.new_release_feed, 1, "only rg-old-past is pruned");
    let remaining: Vec<String> = db.db().column(
        "SELECT release_group_mbid FROM acquire_new_release_feed ORDER BY release_group_mbid",
        [],
    );
    assert_eq!(remaining, vec!["rg-future-day", "rg-future-month"]);
}
