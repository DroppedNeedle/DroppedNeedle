//! The worker talks to two plugin clients and lands tagged audio through the real library.
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::common::acquire::{FixedAlbums, save_policy, worker_with};
use crate::common::bundles::{acquire_on, closed_catalog};
use crate::common::library::{every_priority, library_at};
use crate::common::{Probe, TestPlatform};
use droppedneedle_acquire::AcquireSetup;
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::store::{NewTask, TaskDetails};
use droppedneedle_acquire::downloads::worker::DownloadWorker;
use droppedneedle_acquire::landing::library::LibraryLanding;
use droppedneedle_acquire::target::{
    Targets,
    lookup::{AlbumRelease, AlbumTrack, ReleaseCandidate},
};
use droppedneedle_kernel::runtime_config::sections::SourcePriority;
use droppedneedle_library::scan::EffectivePolicy;
use droppedneedle_library::tags::{
    TagField,
    save::{TagEdit, save_tags},
};
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_plugins::protocol::methods;
use droppedneedle_plugins::runtime::{
    BoxFuture, CallError, LaunchSpec, PluginConnection, PluginLauncher, RuntimeState, RuntimeStatus,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore};

use super::acquire_landing::{Releases, land_file, length_ms, release};

const SONGS: [&str; 3] = ["Amber", "Birch", "Cedar"];
const ARTIST: &str = "Example Artist";

fn mbid(kind: usize, song: usize) -> String {
    format!("00000000-0000-4000-8000-{kind:04}{song:08}")
}

#[derive(Default)]
struct Traffic {
    searches: Mutex<Vec<(String, String)>>,
    adds: Mutex<Vec<String>>,
    fast_added: Notify,
    slow_entered: Notify,
    polled: Notify,
    hold_status: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

struct Client {
    first: bool,
    traffic: Arc<Traffic>,
    files: Arc<HashMap<String, PathBuf>>,
    delay: Duration,
    slow: Option<Arc<Semaphore>>,
}

impl PluginConnection for Client {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        _: Duration,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            Ok(match method {
                methods::SEARCH_TRACK | methods::SEARCH_ALBUM => {
                    let title = params["album_title"]
                        .as_str()
                        .or_else(|| params["track_title"].as_str())
                        .unwrap_or("");
                    let source = if self.first { "first" } else { "second" };
                    self.traffic
                        .searches
                        .lock()
                        .unwrap()
                        .push((title.to_owned(), source.into()));
                    if (title == SONGS[0]) != self.first {
                        return Ok(json!([]));
                    }
                    if self.first {
                        self.traffic.slow_entered.notify_one();
                        if let Some(gate) = &self.slow {
                            gate.acquire().await.unwrap().forget();
                        }
                    }
                    if !self.delay.is_zero() {
                        tokio::time::sleep(self.delay).await;
                    }
                    json!([{"title":title,"size_bytes":1000,"score":1.0,"payload":title}])
                }
                methods::ENQUEUE => {
                    let id = params["task_id"].as_str().unwrap();
                    self.traffic.adds.lock().unwrap().push(id.into());
                    if id == SONGS[1] {
                        self.traffic.fast_added.notify_one();
                    }
                    json!({"filenames":[self.files[id]], "job_name":params["job_name"]})
                }
                methods::STATUS => {
                    let release = self.traffic.hold_status.lock().unwrap().take();
                    self.traffic.polled.notify_one();
                    if let Some(release) = release {
                        release.await.unwrap();
                    }
                    let names = &params["handle"]["filenames"];
                    json!({"status":"completed","files_total":1,"files_completed":1,"bytes_downloaded":1024,"succeeded_filenames":names})
                }
                methods::INSPECT => {
                    json!({"state":"completed","file_paths":params["handle"]["filenames"]})
                }
                methods::DISCARD | methods::ABORT => json!(true),
                _ => Value::Null,
            })
        })
    }
    fn notify(&self, _: &str, _: Value) {}
    fn status(&self) -> RuntimeStatus {
        RuntimeStatus {
            state: RuntimeState::Running,
            restarts: 0,
            last_error: None,
            implemented: vec![],
        }
    }
    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct Clients(HashMap<String, Arc<Client>>);
impl PluginLauncher for Clients {
    fn launch(&self, spec: LaunchSpec) -> Result<Arc<dyn PluginConnection>, String> {
        Ok(self.0[&spec.manifest.name].clone())
    }
}

struct Rig {
    acquire: AcquireSetup,
    worker: Arc<DownloadWorker>,
    restart: Box<dyn Fn() -> Arc<DownloadWorker> + Send + Sync>,
    traffic: Arc<Traffic>,
    music: PathBuf,
    _db: AcquireDb,
}

impl Rig {
    async fn new(cap: i64, delays: [Duration; 2], gate: Option<Arc<Semaphore>>) -> Self {
        let db = AcquireDb::scratch().unwrap();
        db.add_user("u-ada", "Ada", "user").await.unwrap();
        let dir = db.path().parent().unwrap().to_owned();
        let platform = TestPlatform::on(db.db(), &dir).build().await;
        let (library, _) = library_at(&platform);
        let music = dir.join("music");
        std::fs::create_dir_all(&music).unwrap();
        library
            .scans
            .add_root(
                Some("music".into()),
                music.display().to_string(),
                EffectivePolicy::Automatic,
            )
            .unwrap();
        let downloads = dir.join("downloads");
        let mut files = HashMap::new();
        let mut releases = Vec::new();
        let mut lookup = FixedAlbums::default();
        for (i, title) in SONGS.iter().enumerate() {
            let path = land_file(
                &downloads.join(title),
                &format!("01 {title}.flac"),
                "flac_full_01.flac",
                title,
                1,
            );
            let rid = mbid(1, i);
            let group = mbid(2, i);
            let recording = mbid(3, i);
            let release_track = mbid(4, i);
            let length = length_ms(&path);
            let mut edition = release(&rid, &group, &[title], &[length]);
            edition.title = (*title).into();
            edition.artists[0].name = ARTIST.into();
            edition.artists[0].sort_name = Some(ARTIST.into());
            edition.tracks[0].recording_id = recording.clone();
            edition.tracks[0].id = release_track.clone();
            releases.push(edition);
            let tag = |field, value: &str| TagEdit::new(field, vec![value.into()]);
            save_tags(
                &path,
                &[
                    tag(TagField::Artist, ARTIST),
                    tag(TagField::AlbumArtist, ARTIST),
                    tag(TagField::Album, title),
                    tag(TagField::MusicBrainzReleaseId, &rid),
                    tag(TagField::MusicBrainzReleaseGroupId, &group),
                    tag(TagField::MusicBrainzRecordingId, &recording),
                    tag(TagField::MusicBrainzReleaseTrackId, &release_track),
                ],
            )
            .unwrap();
            files.insert((*title).into(), path);
            lookup.recordings.insert(
                recording.clone(),
                vec![ReleaseCandidate {
                    id: rid.clone(),
                    status: Some("Official".into()),
                    date: Some("2001-01-01".into()),
                    release_group_mbid: group.clone(),
                    primary_type: Some("Album".into()),
                    secondary_types: vec![],
                }],
            );
            lookup.releases.insert(
                rid.clone(),
                AlbumRelease {
                    id: rid,
                    title: (*title).into(),
                    release_group_mbid: group,
                    artist: ARTIST.into(),
                    various_artists: false,
                    year: Some(2001),
                    barcode: None,
                    tracks: vec![AlbumTrack {
                        disc: 1,
                        position: 1,
                        title: (*title).into(),
                        duration_seconds: length.map(|n| n as f64 / 1000.0),
                        recording_mbid: recording,
                        release_track_mbid: release_track,
                        isrcs: vec![],
                    }],
                },
            );
        }
        let acquire = acquire_on(
            &platform,
            &library,
            Arc::new(LibraryLanding::new(
                &library,
                every_priority(Arc::new(Releases(releases))),
            )),
        );
        let traffic = Arc::new(Traffic::default());
        let files = Arc::new(files);
        let mut clients = HashMap::new();
        for (i, name) in ["first", "second"].into_iter().enumerate() {
            let folder = platform.config.plugins_dir().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("plugin.toml"),
                crate::common::acquire::MANIFEST.replace("fixed", name),
            )
            .unwrap();
            clients.insert(
                name.to_owned(),
                Arc::new(Client {
                    first: i == 0,
                    traffic: traffic.clone(),
                    files: files.clone(),
                    delay: delays[i],
                    slow: gate.clone(),
                }),
            );
        }
        let host = PluginHost::new(
            platform.config.plugins_dir(),
            platform.settings.clone(),
            Arc::new(Clients(clients)),
            droppedneedle_plugins::wiring::tick_store(&platform),
            library.core.clone(),
        );
        host.load_all();
        for name in ["first", "second"] {
            std::fs::create_dir_all(host.data_dir(name)).unwrap();
            host.update_settings(
                name,
                true,
                HashMap::from([("downloads_dir".into(), downloads.display().to_string())]),
            )
            .unwrap();
        }
        platform
            .settings
            .save_blocking(SourcePriority(vec![
                "plugin:first".into(),
                "plugin:second".into(),
            ]))
            .unwrap();
        save_policy(&platform.settings, |p| {
            p.search_review = "off".into();
            p.max_concurrent_downloads = cap;
        });
        let targets = Arc::new(Targets::new(
            acquire.journal.clone(),
            Arc::new(lookup),
            closed_catalog(db.db()).await,
        ));
        let journal = acquire.journal.clone();
        let landing = acquire.landing.clone();
        let restart = move || {
            worker_with(
                &platform,
                host.clone(),
                journal.clone(),
                &platform.settings,
                downloads.clone(),
                targets.clone(),
                landing.clone(),
                Default::default(),
                platform.events.clone(),
            )
        };
        let worker = restart();
        acquire
            .journal
            .run("test.queue", |store| {
                for (i, title) in SONGS.iter().enumerate() {
                    let task = NewTask {
                        id: (*title).into(),
                        user_id: "u-ada".into(),
                        artist_name: ARTIST.into(),
                        album_title: (*title).into(),
                        release_group_mbid: mbid(2, i),
                        origin: "user".into(),
                        retry_count: 0,
                    };
                    store.insert_track_task(&task, &mbid(3, i), (i + 1) as f64)?;
                    store.set_task_details(
                        title,
                        &TaskDetails {
                            track_title: Some((*title).into()),
                            ..Default::default()
                        },
                        (i + 1) as f64,
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        Self {
            acquire,
            worker,
            restart: Box::new(restart),
            traffic,
            music,
            _db: db,
        }
    }

    async fn wait_for_attempt(&self, id: &str) {
        tokio::time::timeout(Duration::from_secs(8), async {
            while self
                .acquire
                .journal
                .read_attempts(id)
                .await
                .unwrap()
                .is_empty()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the independent transfer was journaled");
    }

    fn verified(&self) -> BTreeSet<String> {
        // Exact-song imports may have no release on the decision. Follow the
        // requested recording to the library, then verify the published file.
        let rows: Vec<(String, String, String, String)> = self.acquire.db.db().rows(
            "SELECT d.task_id, q.recording_mbid, i.recording_mbid, t.relative_path
             FROM download_import_decisions d JOIN download_tasks q ON q.id=d.task_id
             JOIN local_track_external_identities i ON i.recording_mbid=q.recording_mbid
             JOIN local_tracks t ON t.id=i.local_track_id
             WHERE d.outcome='imported' AND t.availability='indexed'",
            [],
        );
        rows.into_iter()
            .map(|(task, wanted, recording, path)| {
                let path = self.music.join(path);
                let format = droppedneedle_library::tags::format_for_path(&path).unwrap();
                let (tags, _) = droppedneedle_library::tags::read::read_scan_metadata(
                    crate::common::track_file(&path),
                    format,
                )
                .unwrap();
                assert_eq!(tags.title, task, "published song title");
                assert_eq!(recording, wanted, "{task} imported a different recording");
                assert_eq!(
                    tags.musicbrainz_recording_id.as_deref(),
                    Some(wanted.as_str()),
                    "{task} file"
                );
                recording
            })
            .collect()
    }
}

/// One source searching Amber must not hold up Birch on another. Cancellation
/// before the add and a new pass over the durable task must each be safe.
#[tokio::test]
async fn a_slow_source_leaves_other_tracks_runnable() {
    let gate = Arc::new(Semaphore::new(0));
    let rig = Rig::new(2, [Duration::ZERO; 2], Some(gate.clone())).await;
    let pass = tokio::spawn({
        let worker = rig.worker.clone();
        async move { worker.run_once(1).await }
    });
    rig.traffic.slow_entered.notified().await;
    tokio::time::timeout(Duration::from_secs(8), rig.traffic.fast_added.notified())
        .await
        .expect("an unrelated recording starts before the slow reply");
    rig.wait_for_attempt(SONGS[1]).await;
    assert!(
        rig.acquire
            .journal
            .read_attempts(SONGS[2])
            .await
            .unwrap()
            .is_empty(),
        "a lookup and one transfer reserve both slots"
    );
    // A whole polling period expires while Amber is still inside its lookup.
    tokio::time::pause();
    tokio::time::advance(droppedneedle_acquire::downloads::worker::WORKER_INTERVAL).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(8), rig.traffic.polled.notified())
        .await
        .expect("an active transfer is polled before the slow search returns");
    rig.acquire.dispatch.cancel(SONGS[0]).await.unwrap();
    gate.add_permits(1);
    pass.await.unwrap();
    rig.worker.wait_for_landings().await;
    rig.worker.run_once(2).await;
    rig.worker.wait_for_landings().await;
    let adds = rig.traffic.adds.lock().unwrap().clone();
    assert_eq!(adds.len(), 2, "{adds:?}");
    assert!(!adds.iter().any(|id| id == SONGS[0]));
    assert_eq!(rig.verified(), BTreeSet::from([mbid(3, 1), mbid(3, 2)]));
}

/// A scheduled status round may wait on the same source an outstanding lookup uses.
#[tokio::test]
async fn a_pending_status_round_keeps_an_owned_lookup_runnable() {
    let lookup = Arc::new(Semaphore::new(0));
    let rig = Rig::new(2, [Duration::ZERO; 2], Some(lookup.clone())).await;
    let (release, hold) = tokio::sync::oneshot::channel();
    *rig.traffic.hold_status.lock().unwrap() = Some(hold);
    let pass = tokio::spawn({
        let worker = rig.worker.clone();
        async move { worker.run_once(1).await }
    });
    rig.traffic.slow_entered.notified().await;
    rig.wait_for_attempt(SONGS[1]).await;
    tokio::time::pause();
    tokio::time::advance(droppedneedle_acquire::downloads::worker::WORKER_INTERVAL).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(8), rig.traffic.polled.notified())
        .await
        .expect("the scheduled status round starts");

    lookup.add_permits(1);
    let recorded =
        tokio::time::timeout(Duration::from_secs(4), rig.wait_for_attempt(SONGS[0])).await;
    // Finishing the last lookup must not drop a status round already in progress.
    release
        .send(())
        .expect("the worker still owns the status round");
    pass.await.unwrap();
    rig.worker.wait_for_landings().await;
    recorded.expect("the ready lookup journals its handle while the status round is pending");

    rig.worker.run_once(2).await;
    rig.worker.wait_for_landings().await;
    let mut added = rig.traffic.adds.lock().unwrap().clone();
    added.sort();
    assert_eq!(added, SONGS);
    assert_eq!(rig.verified().len(), SONGS.len());
}

/// Drop the pass while the first lookup is blocked. A fresh worker reuses the
/// durable jobs on the same database and client, then finishes all three.
#[tokio::test]
async fn restarting_an_in_flight_lookup_keeps_one_transfer_per_recording() {
    let gate = Arc::new(Semaphore::new(0));
    let rig = Rig::new(3, [Duration::ZERO; 2], Some(gate.clone())).await;
    let pass = tokio::spawn({
        let worker = rig.worker.clone();
        async move { worker.run_once(1).await }
    });
    rig.traffic.slow_entered.notified().await;
    for song in &SONGS[1..] {
        rig.wait_for_attempt(song).await;
    }
    pass.abort();
    assert!(pass.await.unwrap_err().is_cancelled());
    gate.add_permits(1);
    let fresh = (rig.restart)();
    fresh.run_once(1).await;
    fresh.wait_for_landings().await;
    let mut adds = rig.traffic.adds.lock().unwrap().clone();
    adds.sort();
    assert_eq!(adds, SONGS);
    assert_eq!(
        rig.verified(),
        BTreeSet::from([mbid(3, 0), mbid(3, 1), mbid(3, 2)])
    );
}

/// Same source replies and cap on every revision. Only real library rows
/// with a published file and the requested recording identity count.
#[tokio::test]
#[ignore = "wall-clock comparison with deliberately delayed mock replies"]
async fn compare_verified_song_throughput() {
    let rig = Rig::new(
        3,
        [Duration::from_millis(2400), Duration::from_millis(1200)],
        None,
    )
    .await;
    // The same authenticated duplicate tap runs on all three revisions.
    let song = SONGS[1];
    let recording = mbid(3, 1);
    let request_key = format!("track:{recording}");
    rig.acquire.db.write("test.queued_request", move |tx| {
        tx.execute("INSERT INTO request_history(musicbrainz_id_lower,musicbrainz_id,artist_name,album_title,
            requested_at,status,user_id,download_task_id,request_kind,track_title,dispatch_authorized)
            VALUES (?1,?2,?3,?4,1,'downloading','u-ada',?4,'track',?4,1)",rusqlite::params![request_key,recording,ARTIST,song])?;
        tx.execute("UPDATE download_tasks SET request_history_mbid=?1 WHERE id=?2",rusqlite::params![request_key,song])?;
        Ok(())
    }).await.unwrap();
    let tap_unix = rig.acquire.db.now_unix_f64();
    let start = Instant::now();
    let (status,answer)=super::acquire_requests::call(&rig.acquire.requests, axum::http::Method::POST,
        "/api/v3/requests/tracks",Some(("u-ada",droppedneedle_auth::Role::User,"Ada")),
        Some(json!({"recording_mbid":mbid(3,1),"artist_name":ARTIST,"track_title":song,"priority":"direct"}))).await;
    assert_eq!(status, axum::http::StatusCode::ACCEPTED, "{answer}");
    assert_eq!(answer["task_id"], song);
    rig.worker.run_once(1).await;
    rig.worker.wait_for_landings().await;
    let elapsed = start.elapsed();
    let attempts = rig.acquire.journal.read_attempts(song).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let tap_ms = ((attempts[0].created_at - tap_unix) * 1000.0).round() as i64;
    let verified = rig.verified();
    let wanted = BTreeSet::from([mbid(3, 0), mbid(3, 1), mbid(3, 2)]);
    let adds = rig.traffic.adds.lock().unwrap().clone();
    let unique = adds.iter().collect::<BTreeSet<_>>();
    let duplicates = adds.len() - unique.len();
    let wrong = verified.difference(&wanted).count();
    println!(
        "cap=3 first_delay_ms=2400 second_delay_ms=1200 tap_to_attempt_ms={tap_ms} elapsed_ms={} verified={} verified_per_hour={:.1} duplicate_adds={duplicates} wrong_recordings={wrong} injected_rate_limits=0",
        elapsed.as_millis(),
        verified.len(),
        3600.0 * verified.len() as f64 / elapsed.as_secs_f64()
    );
    assert_eq!(verified, wanted);
    assert_eq!(duplicates, 0);
    let searches = rig.traffic.searches.lock().unwrap();
    for title in &SONGS[1..] {
        let calls: Vec<_> = searches
            .iter()
            .filter(|(t, _)| t == title)
            .map(|(_, s)| s.as_str())
            .collect();
        assert!(
            calls.starts_with(&["first"]) && calls.ends_with(&["second"]),
            "{calls:?}"
        );
    }
}
