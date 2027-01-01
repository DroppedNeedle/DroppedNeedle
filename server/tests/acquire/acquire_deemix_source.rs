//! The Deezer source over the Deemix mock, which answers from the
//! recordings in `tests/fixtures/deemix/`, and a real download journal. Each test drives
//! the source the way the worker does: enqueue, poll, landed, discard,
//! abort.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::deemix::client::DeemixClient;
use droppedneedle_acquire::deemix::session::DeemixSession;
use droppedneedle_acquire::deemix::source::{DeemixParts, DeemixSource};
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::state::{AttemptDisposition, AttemptState};
use droppedneedle_acquire::downloads::store::{NewTask, TrackAlbumColumns};
use droppedneedle_acquire::downloads::{DownloadSource, SourceError, SourceHandle, SourceTag};
use droppedneedle_acquire::downloads::{ExpectedTrack, TaskPlan, TrackAlbum, TrackPosition};
use droppedneedle_acquire::edition::EditionBasis;
use droppedneedle_acquire::reason::Reason;
use droppedneedle_acquire::search_jobs::candidates::Pin;
use droppedneedle_acquire::search_jobs::store::{JobPayload, JobStatus, JobStore, NewJob};
use droppedneedle_acquire::target::{SearchTarget, TrackWant};
use droppedneedle_kernel::http_client::HttpClientFactory;
use droppedneedle_kernel::runtime_config::ConfigStore;
use droppedneedle_kernel::runtime_config::sections::{DownloadPolicy, recipe_for_range};
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_testkit::deemix::DeemixMock;
use droppedneedle_testkit::usenet::{ServerGuard, serve_loopback};
use serde_json::{Value, json};

use crate::common::ScratchDir;
use crate::common::acquire::no_targets;
use crate::common::bundles::quiet_ticks;

const TIMEOUT: Duration = Duration::from_secs(10);
const IN_RAINBOWS: u64 = 14880659;
const IN_RAINBOWS_BARCODE: &str = "634904032463";
/// Past the sign-in limiter's longest wait.
const SIGN_IN_WAIT_MS: i64 = 21 * 60 * 1000;

fn fixture(path: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path);
    std::fs::read_to_string(path).expect("fixture reads")
}

fn recorded(path: &str) -> Value {
    serde_json::from_str(&fixture(path)).expect("fixture is JSON")
}

/// In Rainbows as MusicBrainz lists it: the recorded Deezer tracklist's
/// positions, titles, lengths and ISRCs.
fn in_rainbows() -> Vec<ExpectedTrack> {
    recorded("deemix/tracklist_album.json")["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|track| ExpectedTrack {
            track_number: track["track_position"].as_i64().expect("position"),
            disc_number: track["disk_number"].as_i64().expect("disc"),
            duration_seconds: track["duration"].as_f64(),
            recording_mbid: None,
            title: track["title_short"].as_str().map(str::to_owned),
            release_track_mbid: None,
            isrcs: vec![track["isrc"].as_str().expect("isrc").to_owned()],
        })
        .collect()
}

fn plan(tracks: Vec<ExpectedTrack>, barcode: Option<&str>) -> TaskPlan {
    TaskPlan {
        release_mbid: Some("rel-in-rainbows".to_owned()),
        expected_tracks: tracks,
        barcode: barcode.map(str::to_owned),
        ..TaskPlan::default()
    }
}

/// Deemix's "Overwrite files" on every `/connect` answer.
fn overwrite(mock: &DeemixMock, value: &str) {
    let mut state = mock.state();
    state.connect["settingsData"]["settings"]["overwriteFile"] = json!(value);
    state.connect_signed_in["settingsData"]["settings"]["overwriteFile"] = json!(value);
}

struct Rig {
    mock: DeemixMock,
    base: String,
    journal: Arc<Journal>,
    settings: ConfigStore,
    clock: ManualClock,
    mount: ScratchDir,
    overlaps: Arc<Mutex<Vec<PathBuf>>>,
    source: DeemixSource,
    _server: ServerGuard,
    _settings_dir: ScratchDir,
}

/// The source over a Deemix that offers its saved sign-in and overwrites
/// files, reached at `path` below the mock's root.
async fn rig_at(path: &str) -> Rig {
    let mock = DeemixMock::new();
    mock.offer_saved_login();
    overwrite(&mock, "y");
    let (base, deemix) = serve_loopback(mock.router()).await.expect("Deemix mock");
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let settings_dir = ScratchDir::new("deemix-settings");
    let settings =
        droppedneedle_acquire::test_support::scratch_settings(&settings_dir).expect("settings");
    let clock = ManualClock::at(1_800_000_000_000);
    let mount = ScratchDir::new("deemix-mount");
    let overlaps: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let neighbours = {
        let overlaps = Arc::clone(&overlaps);
        Arc::new(move || {
            Some(vec![(
                "library folder",
                overlaps.lock().expect("folders").clone(),
            )])
        })
    };
    let factory = HttpClientFactory::new().expect("http client factory");
    let client = DeemixClient::new(
        factory.no_redirect().clone(),
        &format!("{base}{path}"),
        Arc::new(DeemixSession::new()),
        TIMEOUT,
    )
    .expect("a usable base URL");
    let source = DeemixSource::new(DeemixParts {
        client,
        journal: journal.clone(),
        targets: no_targets(&journal).await,
        policy: settings.live(),
        downloads_mount: mount.to_path_buf(),
        neighbours,
        clock: Arc::new(clock.clone()),
        memory: Arc::default(),
    });
    Rig {
        mock,
        base,
        journal,
        settings,
        clock,
        mount,
        overlaps,
        source,
        _server: deemix,
        _settings_dir: settings_dir,
    }
}

async fn rig() -> Rig {
    rig_at("/").await
}

impl Rig {
    /// Quality settings that take MP3 128, the free account's only tier.
    fn allow_low(&self) {
        let mut policy = (**self
            .settings
            .live::<DownloadPolicy>()
            .read()
            .expect("policy"))
        .clone();
        policy.quality_min = "low".to_owned();
        policy.quality_recipe = recipe_for_range("low", "lossless", &[]);
        self.settings.save_blocking(policy).expect("policy saves");
    }

    async fn album_task(&self, id: &str, plan: TaskPlan) {
        self.album_task_from(id, plan, "user").await;
    }

    async fn album_task_from(&self, id: &str, plan: TaskPlan, origin: &str) {
        let task = NewTask {
            id: id.to_owned(),
            user_id: "u1".to_owned(),
            artist_name: "Radiohead".to_owned(),
            album_title: "In Rainbows".to_owned(),
            release_group_mbid: "rg-in-rainbows".to_owned(),
            origin: origin.to_owned(),
            retry_count: 0,
        };
        self.journal
            .run("test.task", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_plan(&task.id, &plan, 1.0)
            })
            .await
            .expect("task seeds");
    }

    /// A song task for "Nude", the third track of In Rainbows.
    async fn song_task(&self, id: &str) {
        let task = NewTask {
            id: id.to_owned(),
            user_id: "u1".to_owned(),
            artist_name: "Radiohead".to_owned(),
            album_title: "Nude".to_owned(),
            release_group_mbid: String::new(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let columns = TrackAlbumColumns {
            release_group_mbid: "rg-in-rainbows".to_owned(),
            release_mbid: "rel-in-rainbows".to_owned(),
            album_title: "In Rainbows".to_owned(),
            track_number: 3,
            disc_number: 1,
            track_count: 10,
            ..TrackAlbumColumns::default()
        };
        let plan = TaskPlan {
            track_album: Some(TrackAlbum {
                album_artist: "Radiohead".to_owned(),
                basis: EditionBasis::BestOfficial,
                wanted: vec![TrackPosition { disc: 1, track: 3 }],
            }),
            ..plan(in_rainbows(), None)
        };
        self.journal
            .run("test.song", move |store| {
                store.insert_track_task(&task, "rec-nude", 1.0)?;
                store.set_track_album(&task.id, &columns, 1.0)?;
                store.set_task_plan(&task.id, &plan, 1.0)
            })
            .await
            .expect("song task seeds");
    }

    /// Journal `handle` as the task's live attempt, as the worker does.
    async fn journal_attempt(&self, attempt_id: &str, task_id: &str, handle: &SourceHandle) {
        self.journal_attempt_in(attempt_id, task_id, handle, AttemptState::Acquiring)
            .await;
    }

    /// Journal `handle` as one of the task's attempts, in `state`.
    async fn journal_attempt_in(
        &self,
        attempt_id: &str,
        task_id: &str,
        handle: &SourceHandle,
        state: AttemptState,
    ) {
        let (attempt_id, task_id) = (attempt_id.to_owned(), task_id.to_owned());
        let job = handle.job_name.clone();
        let json = serde_json::to_string(handle).expect("handle encodes");
        self.journal
            .run("test.attempt", move |store| {
                store.insert_attempt(&attempt_id, &task_id, "deezer", 0, &job, &json, state, 1.0)
            })
            .await
            .expect("attempt journals");
    }

    /// Move the attempt `attempt_id` to `state` with `disposition`, as the
    /// worker settles it.
    async fn settle(&self, attempt_id: &str, state: AttemptState, disposition: AttemptDisposition) {
        self.settle_with_error(attempt_id, state, disposition, None)
            .await;
    }

    async fn settle_with_error(
        &self,
        attempt_id: &str,
        state: AttemptState,
        disposition: AttemptDisposition,
        error_code: Option<&str>,
    ) {
        let id = attempt_id.to_owned();
        let error_code = error_code.map(str::to_owned);
        self.journal
            .run("test.settle", move |store| {
                let revision = store.get_attempt(&id)?.expect("the attempt").row_revision;
                store.transition_attempt(
                    &id,
                    revision,
                    state,
                    2.0,
                    Some(disposition),
                    error_code.as_deref(),
                    true,
                )
            })
            .await
            .expect("attempt settles")
            .expect("at its revision");
    }

    async fn enqueue(&self, task_id: &str) -> Result<SourceHandle, SourceError> {
        self.source.enqueue(task_id, 0).await
    }

    /// The `getQueue` answer from now on; the shared answer is let go.
    fn queue(&self, answer: Value) {
        let mut state = self.mock.state();
        state.queue_walk.clear();
        state.queue = answer;
        drop(state);
        self.clock.advance(2_000);
    }

    fn calls(&self, path: &str) -> usize {
        self.mock.calls_to(path).len()
    }

    fn adds(&self) -> Vec<Value> {
        self.mock
            .calls_to("/api/addToQueue")
            .iter()
            .map(|call| serde_json::from_str(&call.body).expect("an add's body is JSON"))
            .collect()
    }
}

/// A queue item of the shape Deemix answers.
fn item(uuid: &str, status: &str, files: &[&str], errors: &[&str]) -> Value {
    let mut parts = uuid.split('_');
    let (kind, id, bitrate) = (
        parts.next().expect("kind"),
        parts.next().expect("id"),
        parts
            .next()
            .expect("bitrate")
            .parse::<u64>()
            .expect("bitrate"),
    );
    let files: Vec<Value> = files
        .iter()
        .map(|path| {
            json!({
                "path": path,
                "filename": path.rsplit('/').next(),
                "data": {"id": "1", "title": "t", "artist": "a"},
            })
        })
        .collect();
    let errors: Vec<Value> = errors
        .iter()
        .map(|errid| match *errid {
            "" => json!({"message": "x", "type": "track", "data": {}}),
            errid => json!({"message": "x", "errid": errid, "type": "track", "data": {}}),
        })
        .collect();
    json!({
        "uuid": uuid, "type": kind, "id": id, "bitrate": bitrate, "status": status,
        "size": 10, "downloaded": files.len(), "failed": errors.len(),
        "extrasPath": "/downloads//Radiohead - In Rainbows",
        "files": files, "errors": errors,
    })
}

fn as_str(files: &[String]) -> Vec<&str> {
    files.iter().map(String::as_str).collect()
}

fn queue_of(items: &[Value], current: Option<Value>) -> Value {
    let map: serde_json::Map<String, Value> = items
        .iter()
        .map(|item| {
            (
                item["uuid"].as_str().expect("uuid").to_owned(),
                item.clone(),
            )
        })
        .collect();
    let mut queue = json!({"queue": map, "queueOrder": []});
    if let Some(current) = current {
        queue["current"] = current;
    }
    queue
}

/// `current` naming `uuid`, with `files` finished.
fn current(uuid: &str, files: &[&str]) -> Value {
    let files: Vec<Value> = files
        .iter()
        .map(|path| json!({"path": path, "filename": "f", "data": {"id": "1"}}))
        .collect();
    json!({"uuid": uuid, "title": "In Rainbows", "downloaded": files.len(), "failed": 0,
        "progress": 10.0, "files": files})
}

fn unavailable(result: Result<SourceHandle, SourceError>) -> String {
    match result {
        Err(SourceError::Unavailable(text)) => text,
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

fn rejected<T: std::fmt::Debug>(result: Result<T, SourceError>) -> Reason {
    match result {
        Err(SourceError::Rejected { reason, .. }) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// The enqueue gate signs the session in before it reads the account's
/// flags: the free account then gives only MP3 128, which the default
/// settings refuse, so nothing is added. Flags Deemix leaves out never
/// refuse: the add goes ahead at the best bitrate.
#[tokio::test]
async fn the_enqueue_gate_signs_in_before_it_reads_the_account() {
    let rig = rig().await;
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let text = unavailable(rig.enqueue("t1").await);
    assert!(text.contains("MP3 128"), "{text}");
    assert_eq!(rig.calls("/api/loginArl"), 1);
    assert_eq!(rig.calls("/api/addToQueue"), 0);

    {
        let mut state = rig.mock.state();
        state.connect_signed_in["currentUser"] = json!({});
        state.account_bitrates = vec![9];
    }
    rig.clock.advance(2_000);
    let handle = rig.enqueue("t1").await.expect("an add");
    assert_eq!(rig.adds()[0]["bitrate"], json!(9));
    assert!(
        handle.job_name.starts_with("album_14880659_9:t1:"),
        "{}",
        handle.job_name
    );
    assert_eq!(rig.calls("/api/loginArl"), 1);
}

/// A failed sign-in is never tried again until Deemix offers its sign-in
/// once more, and sign-ins keep their gap: a Deemix restart inside it
/// waits, and the next sign-in comes once the gap is up.
#[tokio::test]
async fn sign_ins_keep_to_their_limits() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    rig.album_task("t2", plan(in_rainbows(), None)).await;
    rig.enqueue("t1").await.expect("signed in and added");
    assert_eq!(rig.calls("/api/loginArl"), 1);

    rig.mock.restart();
    rig.clock.advance(2_000);
    let text = unavailable(rig.enqueue("t2").await);
    assert!(text.contains("Waiting a few minutes"), "{text}");
    assert_eq!(rig.calls("/api/loginArl"), 1);

    rig.clock.advance(SIGN_IN_WAIT_MS);
    rig.mock.state().login_fails = true;
    let text = unavailable(rig.enqueue("t2").await);
    assert!(text.contains("lost its Deezer sign-in"), "{text}");
    assert_eq!(rig.calls("/api/loginArl"), 2);

    rig.clock.advance(SIGN_IN_WAIT_MS);
    let text = unavailable(rig.enqueue("t2").await);
    assert!(text.contains("lost its Deezer sign-in"), "{text}");
    assert_eq!(rig.calls("/api/loginArl"), 2);
}

/// What only Deemix or this server can fix waits: an address that is not
/// Deemix, overwrite off, settings that allow nothing the account gives,
/// an account refused the bitrate, and a downloads folder overlapping a
/// library folder. None of them refuses the request or blames the album.
#[tokio::test]
async fn what_deemix_or_the_settings_must_fix_waits() {
    let html = rig_at("/deemix/").await;
    html.album_task("t1", plan(in_rainbows(), None)).await;
    let text = unavailable(html.enqueue("t1").await);
    assert!(text.contains("isn't Deemix"), "{text}");

    let rig = rig().await;
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    overwrite(&rig.mock, "n");
    let text = unavailable(rig.enqueue("t1").await);
    assert!(text.contains("Overwrite files"), "{text}");
    assert_eq!(rig.calls("/api/loginArl"), 0);

    overwrite(&rig.mock, "y");
    rig.clock.advance(2_000);
    let text = unavailable(rig.enqueue("t1").await);
    assert!(text.contains("quality settings don't allow"), "{text}");

    rig.allow_low();
    rig.mock.state().account_bitrates = Vec::new();
    rig.clock.advance(2_000);
    let text = unavailable(rig.enqueue("t1").await);
    assert!(text.contains("can't download at that quality"), "{text}");

    rig.overlaps
        .lock()
        .expect("folders")
        .push(rig.mount.to_path_buf());
    rig.clock.advance(SIGN_IN_WAIT_MS);
    let text = unavailable(rig.enqueue("t1").await);
    assert!(text.contains("overlaps a library folder"), "{text}");
    rig.overlaps.lock().expect("folders").clear();

    use std::os::unix::fs::PermissionsExt as _;
    let mode = |bits| std::fs::Permissions::from_mode(bits);
    std::fs::set_permissions(&*rig.mount, mode(0o555)).expect("mount read-only");
    let text = unavailable(rig.enqueue("t1").await);
    std::fs::set_permissions(&*rig.mount, mode(0o755)).expect("mount writable");
    assert!(text.contains("missing or not writable"), "{text}");
    std::fs::remove_dir(&*rig.mount).expect("mount removed");
    let text = unavailable(rig.enqueue("t1").await);
    assert!(text.contains("missing or not writable"), "{text}");
    assert_eq!(rig.calls("/api/addToQueue"), 1);
}

/// Deemix searches by artist and album (with or without a barcode on the
/// plan), matches the tracklist (with or without MusicBrainz ISRCs), caches
/// tracklists in memory, and adds the album's link at the account's bitrate.
#[tokio::test]
async fn an_album_is_found_by_name_search_and_tracklist_fit() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), Some(IN_RAINBOWS_BARCODE)))
        .await;
    let handle = rig.enqueue("t1").await.expect("name pick");
    let searched = rig.mock.calls_to("/api/search");
    assert_eq!(searched.len(), 1);
    assert_eq!(searched[0].query["term"], "Radiohead In Rainbows");
    let tracklists_after_first = rig.calls("/api/getTracklist");
    assert!(tracklists_after_first <= 5);
    assert_eq!(
        rig.adds()[0],
        json!({"url": "https://www.deezer.com/album/14880659", "bitrate": 1})
    );
    assert_eq!(handle.job_name, "album_14880659_1:t1:0");
    assert_eq!(handle.release_identity, "deezer:album:14880659");
    assert!(!handle.adopted);
    rig.journal_attempt_in("a-t1", "t1", &handle, AttemptState::Complete)
        .await;

    // Without ISRCs, tracklist fit still matches and reuses cached tracklists.
    let mut no_isrcs = in_rainbows();
    for track in &mut no_isrcs {
        track.isrcs.clear();
    }
    rig.album_task("t2", plan(no_isrcs, None)).await;
    let handle2 = rig.enqueue("t2").await.expect("name pick without isrcs");
    assert_eq!(rig.calls("/api/getTracklist"), tracklists_after_first);
    assert_eq!(handle2.release_identity, "deezer:album:14880659");
}

/// A pinned edition without the bonus track Deezer's album has is not
/// that album: nothing is added and the task looks elsewhere.
#[tokio::test]
async fn a_bonus_track_album_under_a_pin_sends_no_add() {
    let rig = rig().await;
    rig.allow_low();
    let mut tracks = in_rainbows();
    tracks.pop();
    rig.album_task("t1", plan(tracks, None)).await;
    assert_eq!(rejected(rig.enqueue("t1").await), Reason::NoSource);
    assert_eq!(rig.calls("/api/addToQueue"), 0);

    // An unread tracklist (MusicBrainz unreachable) rejects enqueue and search
    // with SourceUnanswered; a release with no tracklist stays NoSource / Ok([]).
    rig.album_task("t-no-tracks", plan(Vec::new(), None)).await;
    assert_eq!(rejected(rig.enqueue("t-no-tracks").await), Reason::NoSource);
    rig.album_task("t-unread", TaskPlan::default()).await;
    assert_eq!(
        rejected(rig.enqueue("t-unread").await),
        Reason::SourceUnanswered
    );
    let mut target = SearchTarget {
        artist: "Radiohead".into(),
        album_title: "In Rainbows".into(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: Vec::new(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    assert!(rig.source.search(&target).await.expect("empty").is_empty());
    target.tracklist_unread = true;
    assert_eq!(
        rejected(rig.source.search(&target).await),
        Reason::SourceUnanswered
    );
}

/// A song is queued as its one track, by the track's link, taken from the
/// album that fits.
#[tokio::test]
async fn a_song_queues_one_track() {
    let rig = rig().await;
    rig.allow_low();
    rig.song_task("s1").await;
    let handle = rig.enqueue("s1").await.expect("track pick");
    assert_eq!(
        rig.adds(),
        [json!({"url": "https://www.deezer.com/track/138546807", "bitrate": 1})]
    );
    assert_eq!(handle.job_name, "track_138546807_1:s1:0");
    assert_eq!(handle.release_identity, "deezer:track:138546807");
}

/// A single-track Audio Health album task downloads only its wanted track
/// when the pairing finds it, and falls back to the whole Deezer album when
/// the wanted position cannot be paired (never returning None for a valid
/// album).
#[tokio::test]
async fn queue_target_uses_single_track_when_wanted_len_is_one_and_falls_back_to_album_when_unpaired()
 {
    let rig = rig().await;
    rig.allow_low();
    let single = TaskPlan {
        album_wanted: vec![TrackPosition { disc: 1, track: 3 }],
        ..plan(in_rainbows(), None)
    };
    rig.album_task("t-wanted", single).await;
    let handle = rig.enqueue("t-wanted").await.expect("track pick");
    assert_eq!(
        rig.adds()[0],
        json!({"url": "https://www.deezer.com/track/138546807", "bitrate": 1})
    );
    assert!(
        handle.job_name.starts_with("track_138546807_1:t-wanted:"),
        "{}",
        handle.job_name
    );
    assert_eq!(handle.release_identity, "deezer:track:138546807");

    let unpaired = TaskPlan {
        album_wanted: vec![TrackPosition { disc: 1, track: 99 }],
        ..plan(in_rainbows(), None)
    };
    rig.album_task("t-fallback", unpaired).await;
    let handle = rig.enqueue("t-fallback").await.expect("album fallback");
    assert_eq!(
        rig.adds()[1],
        json!({"url": "https://www.deezer.com/album/14880659", "bitrate": 1})
    );
    assert!(
        handle.job_name.starts_with("album_14880659_1:t-fallback:"),
        "{}",
        handle.job_name
    );
    assert_eq!(handle.release_identity, "deezer:album:14880659");
}

/// While another task's attempt holds the album, at any bitrate, nothing
/// adds, removes or lands it.
#[tokio::test]
async fn another_tasks_attempt_holds_the_item() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    rig.album_task("other", plan(in_rainbows(), None)).await;
    let held = SourceHandle {
        job_name: "album_14880659_3:other:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt("a-other", "other", &held).await;

    let text = unavailable(rig.enqueue("t1").await);
    assert!(text.contains("Another download"), "{text}");
    assert_eq!(rig.calls("/api/addToQueue"), 0);

    let mine = SourceHandle {
        job_name: "album_14880659_1:t1:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    assert!(!rig.source.discard(&mine).await.expect("discard answers"));
    assert!(!rig.source.abort(&mine).await.expect("abort answers"));
    assert_eq!(rig.calls("/api/removeFromQueue"), 0);
    assert_eq!(
        rejected(rig.source.landed(&mine).await),
        Reason::AlreadyDownloading
    );
}

/// An unfinished item already in Deemix that no attempt names is attached
/// with no add, as adopted, and giving up leaves it in Deemix. A finished
/// one is removed and added fresh.
#[tokio::test]
async fn items_already_in_deemix_are_taken_over() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    rig.queue(queue_of(
        &[item("album_14880659_1", "inQueue", &[], &[])],
        None,
    ));
    let handle = rig.enqueue("t1").await.expect("attached");
    assert!(handle.adopted);
    assert_eq!(handle.job_name, "album_14880659_1:t1:0");
    assert_eq!(rig.calls("/api/addToQueue"), 0);
    assert!(!rig.source.discard(&handle).await.expect("discard answers"));
    assert!(!rig.source.abort(&handle).await.expect("abort answers"));
    assert_eq!(rig.calls("/api/removeFromQueue"), 0);
    rig.journal_attempt_in("a-t1", "t1", &handle, AttemptState::Complete)
        .await;

    rig.album_task("t2", plan(in_rainbows(), None)).await;
    rig.queue(queue_of(
        &[item(
            "album_14880659_1",
            "completed",
            &["/downloads//a/01.mp3"],
            &[],
        )],
        None,
    ));
    let handle = rig.enqueue("t2").await.expect("added fresh");
    assert!(!handle.adopted);
    let removed = rig.mock.calls_to("/api/removeFromQueue");
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].query["uuid"], "album_14880659_1");
    assert_eq!(rig.calls("/api/addToQueue"), 1);
    rig.journal_attempt_in("a-t2", "t2", &handle, AttemptState::Complete)
        .await;

    // An earlier attempt of this task names the item: it is ours.
    rig.album_task("t3", plan(in_rainbows(), None)).await;
    let earlier = SourceHandle {
        job_name: "album_14880659_1:t3:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt_in("a-t3", "t3", &earlier, AttemptState::Complete)
        .await;
    rig.queue(queue_of(
        &[item("album_14880659_1", "downloading", &[], &[])],
        None,
    ));
    let handle = rig.enqueue("t3").await.expect("attached");
    assert!(!handle.adopted);
    assert_eq!(rig.calls("/api/addToQueue"), 1);
}

/// The attempt keeps the uuid Deemix answered with, not one worked out
/// here. An add that queues nothing waits twice and gives the album up on
/// the third; the next pick finds nothing else to take.
#[tokio::test]
async fn adds_keep_deemixs_uuid_and_give_up_after_three_empty_answers() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let mut answer = recorded("deemix/addToQueue_album.json");
    answer["data"]["obj"][0]["uuid"] = json!("album_14880659_3");
    rig.mock.script(
        "/api/addToQueue",
        200,
        "application/json; charset=utf-8",
        &answer.to_string(),
    );
    let handle = rig.enqueue("t1").await.expect("an add");
    assert_eq!(handle.job_name, "album_14880659_3:t1:0");
    rig.journal_attempt_in("a-t1", "t1", &handle, AttemptState::Complete)
        .await;

    rig.album_task("t2", plan(in_rainbows(), None)).await;
    rig.mock.state().scripted.clear();
    rig.mock.state().add_nothing = true;
    for _ in 0..2 {
        rig.clock.advance(2_000);
        let text = unavailable(rig.enqueue("t2").await);
        assert!(text.contains("queued nothing"), "{text}");
    }
    rig.clock.advance(2_000);
    assert_eq!(rejected(rig.enqueue("t2").await), Reason::ClientDropped);
    rig.clock.advance(2_000);
    assert_eq!(rejected(rig.enqueue("t2").await), Reason::NoSource);
    assert_eq!(rig.calls("/api/addToQueue"), 4);
}

/// A finished album's files map from Deemix's folder (its paths carry a
/// double slash) under the downloads folder and are kept on the attempt,
/// so a Retry import after Deemix let the item go lands the same files.
#[tokio::test]
async fn landed_files_are_mapped_and_kept_for_a_retry_import() {
    let rig = rig().await;
    rig.queue(recorded("deemix/getQueue_two_albums_7.json"));
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = SourceHandle {
        job_name: "album_14880659_1:t1:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt("a1", "t1", &handle).await;
    let landed = rig.source.landed(&handle).await.expect("files listed");
    assert_eq!(landed.files.len(), 10);
    let faust = rig.mount.join("Radiohead - In Rainbows/06 - Faust Arp.mp3");
    assert!(
        landed.files.iter().any(|file| file.path == faust),
        "{landed:?}"
    );

    rig.queue(recorded("deemix/getQueue_empty.json"));
    let again = rig.source.landed(&handle).await.expect("stored files");
    assert_eq!(again.files, landed.files);
}

/// A discarded attempt removes the files it landed, by their stored paths
/// and only while each is still the file its landing stamped, then the
/// album folders left holding only Deemix's cover and error list. While
/// the attempt keeps its files, and on an abort, nothing is removed. A
/// path another attempt still needs, one Deemix lists for another item, a
/// file written over since, and anything Deemix did not list for the
/// attempt stay, and so does their folder.
#[tokio::test]
async fn a_discard_removes_the_files_its_attempt_landed() {
    let rig = rig().await;
    let write = |rel: &str| {
        let path = rig.mount.join(rel);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
        std::fs::write(&path, rel).expect("file");
        path
    };
    let listed = |rels: &[&str]| -> Vec<String> {
        rels.iter()
            .map(|rel| format!("/downloads//{rel}"))
            .collect()
    };
    let rainbows = ["In Rainbows/CD 1/01 - a.mp3", "In Rainbows/CD 2/01 - b.mp3"];
    for rel in rainbows
        .iter()
        .chain(&["In Rainbows/cover.jpg", "In Rainbows/errors.txt"])
    {
        write(rel);
    }
    let kid_a = [
        "Second Album/01 - x.mp3",
        "Second Album/02 - y.mp3",
        "Second Album/03 - z.mp3",
        "Second Album/04 - w.mp3",
    ];
    for rel in kid_a
        .iter()
        .chain(&["Second Album/cover.jpg", "Second Album/notes.txt"])
    {
        write(rel);
    }
    let files = listed(&rainbows);
    let kid_a_files = listed(&kid_a);
    rig.queue(queue_of(
        &[
            item("album_14880659_1", "completed", &as_str(&files), &[]),
            item("album_7_1", "completed", &as_str(&kid_a_files), &[]),
            item("album_9_1", "downloading", &[&kid_a_files[3]], &[]),
        ],
        None,
    ));
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    rig.album_task("t2", plan(in_rainbows(), None)).await;
    rig.album_task("t3", plan(in_rainbows(), None)).await;
    let handle = |job: &str| SourceHandle {
        job_name: job.to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    let (mine, kid_a_job) = (handle("album_14880659_1:t1:0"), handle("album_7_1:t2:0"));
    rig.journal_attempt("a1", "t1", &mine).await;
    rig.journal_attempt("a2", "t2", &kid_a_job).await;
    rig.source.landed(&mine).await.expect("files listed");
    rig.source.landed(&kid_a_job).await.expect("files listed");

    // Kept for a retry: the item leaves Deemix, its files stay.
    rig.settle("a1", AttemptState::Preserved, AttemptDisposition::Preserve)
        .await;
    assert!(rig.source.discard(&mine).await.expect("discard answers"));
    assert!(rig.source.abort(&mine).await.expect("abort answers"));
    assert!(rig.mount.join(rainbows[0]).exists());

    rig.settle(
        "a1",
        AttemptState::CleanupPending,
        AttemptDisposition::Discard,
    )
    .await;
    assert!(rig.source.discard(&mine).await.expect("discard answers"));
    assert!(
        !rig.mount.join("In Rainbows").exists(),
        "the album folder went"
    );
    assert!(rig.mount.exists());
    assert!(
        rig.source
            .discard(&mine)
            .await
            .expect("a second discard answers")
    );

    // Another attempt still needs y, and z was written over since.
    let y = rig.mount.join(kid_a[1]);
    let kept = handle("album_8_1:t3:0");
    rig.journal_attempt_in("a3", "t3", &kept, AttemptState::Preserved)
        .await;
    let stored = vec![y.clone()];
    rig.journal
        .run("test.paths", move |store| {
            store.store_paths(&SourceTag::Deezer, "album_8_1:t3:0", &stored, 2.0)
        })
        .await
        .expect("paths store");
    let z = rig.mount.join(kid_a[2]);
    std::fs::remove_file(&z).expect("z goes");
    write(kid_a[2]);
    rig.settle(
        "a2",
        AttemptState::CleanupPending,
        AttemptDisposition::Discard,
    )
    .await;
    assert!(
        rig.source
            .discard(&kid_a_job)
            .await
            .expect("discard answers")
    );
    assert!(!rig.mount.join(kid_a[0]).exists());
    for stays in [
        y,
        z,
        rig.mount.join(kid_a[3]),
        rig.mount.join("Second Album/cover.jpg"),
        rig.mount.join("Second Album/notes.txt"),
    ] {
        assert!(stays.exists(), "{} stays", stays.display());
    }

    // M1.1: A symlinked mount alias resolving to the real downloads folder
    // must still honor `kept` paths stored under the real canonical path.
    #[cfg(unix)]
    {
        let alias_dir = ScratchDir::new("deemix-mount-alias");
        let alias = alias_dir.join("link");
        let real_mount = rig.mount.canonicalize().expect("real mount");
        std::os::unix::fs::symlink(&real_mount, &alias).expect("mount alias");
        write("Alias Album/01 - keep.mp3");
        write("Alias Album/02 - drop.mp3");
        let alias_files = listed(&["Alias Album/01 - keep.mp3", "Alias Album/02 - drop.mp3"]);
        rig.queue(queue_of(
            &[item("album_11_1", "completed", &as_str(&alias_files), &[])],
            None,
        ));
        rig.album_task("t4", plan(in_rainbows(), None)).await;
        rig.album_task("t5", plan(in_rainbows(), None)).await;
        let alias_job = handle("album_11_1:t4:0");
        let real_kept_job = handle("album_12_1:t5:0");
        rig.journal_attempt("a4", "t4", &alias_job).await;
        rig.journal_attempt_in("a5", "t5", &real_kept_job, AttemptState::Preserved)
            .await;

        let alias_source = DeemixSource::new(DeemixParts {
            client: DeemixClient::new(
                HttpClientFactory::new()
                    .expect("http client factory")
                    .no_redirect()
                    .clone(),
                &format!("{}/", rig.base),
                Arc::new(DeemixSession::new()),
                TIMEOUT,
            )
            .expect("client"),
            journal: rig.journal.clone(),
            targets: no_targets(&rig.journal).await,
            policy: rig.settings.live(),
            downloads_mount: alias.clone(),
            neighbours: Arc::new(|| Some(Vec::new())),
            clock: Arc::new(rig.clock.clone()),
            memory: Arc::default(),
        });
        alias_source.landed(&alias_job).await.expect("alias landed");

        // Store the canonical real path on the preserved attempt while the
        // discarding attempt landed through the symlinked alias.
        let canonical_keep = real_mount.join("Alias Album/01 - keep.mp3");
        let kept_paths = vec![canonical_keep.clone()];
        rig.journal
            .run("test.alias_kept", move |store| {
                store.store_paths(&SourceTag::Deezer, "album_12_1:t5:0", &kept_paths, 2.0)
            })
            .await
            .expect("kept paths store");
        rig.settle(
            "a4",
            AttemptState::CleanupPending,
            AttemptDisposition::Discard,
        )
        .await;
        assert!(
            alias_source
                .discard(&alias_job)
                .await
                .expect("alias discard answers")
        );
        assert!(
            canonical_keep.exists(),
            "kept path stored under canonical mount stays when discarding via alias"
        );
        assert!(
            !real_mount.join("Alias Album/02 - drop.mp3").exists(),
            "unkept sibling still removed"
        );
    }

    // B1: Symlinked cover.jpg and symlinked album folder are never followed
    // or unlinked during pruning.
    #[cfg(unix)]
    {
        let outside = ScratchDir::new("deemix-outside");
        let outside_cover = outside.join("secret.jpg");
        std::fs::write(&outside_cover, b"secret").expect("outside cover");
        let outside_victim = outside.join("victim");
        std::fs::create_dir_all(&outside_victim).expect("victim dir");
        let victim_cover = outside_victim.join("cover.jpg");
        std::fs::write(&victim_cover, b"victim").expect("victim cover");

        write("Linked Cover/01 - a.mp3");
        std::os::unix::fs::symlink(&outside_cover, rig.mount.join("Linked Cover/cover.jpg"))
            .expect("cover symlink");
        write("Swapped Dir/01 - a.mp3");
        let linked_files = listed(&["Linked Cover/01 - a.mp3"]);
        let swapped_files = listed(&["Swapped Dir/01 - a.mp3"]);
        rig.queue(queue_of(
            &[
                item("album_13_1", "completed", &as_str(&linked_files), &[]),
                item("album_14_1", "completed", &as_str(&swapped_files), &[]),
            ],
            None,
        ));
        rig.album_task("t6", plan(in_rainbows(), None)).await;
        rig.album_task("t7", plan(in_rainbows(), None)).await;
        let linked_job = handle("album_13_1:t6:0");
        let swapped_job = handle("album_14_1:t7:0");
        rig.journal_attempt("a6", "t6", &linked_job).await;
        rig.journal_attempt("a7", "t7", &swapped_job).await;
        rig.source.landed(&linked_job).await.expect("linked landed");
        rig.source
            .landed(&swapped_job)
            .await
            .expect("swapped landed");

        // Swap the whole folder to an outside symlink before discard.
        std::fs::remove_dir_all(rig.mount.join("Swapped Dir")).expect("remove real dir");
        std::os::unix::fs::symlink(&outside_victim, rig.mount.join("Swapped Dir"))
            .expect("swap dir with symlink");

        rig.settle(
            "a6",
            AttemptState::CleanupPending,
            AttemptDisposition::Discard,
        )
        .await;
        rig.settle(
            "a7",
            AttemptState::CleanupPending,
            AttemptDisposition::Discard,
        )
        .await;
        assert!(
            rig.source
                .discard(&linked_job)
                .await
                .expect("linked discard")
        );
        assert!(!rig.mount.join("Linked Cover/01 - a.mp3").exists());
        assert!(
            rig.mount
                .join("Linked Cover/cover.jpg")
                .symlink_metadata()
                .is_ok(),
            "symlinked cover.jpg stays untouched"
        );
        assert!(outside_cover.exists(), "outside cover target stays");

        // Swapped symlinked album dir is never followed or removed; its outside
        // target stays untouched.
        assert!(
            rig.source
                .discard(&swapped_job)
                .await
                .expect("swapped discard answers")
        );
        assert!(
            rig.mount.join("Swapped Dir").symlink_metadata().is_ok(),
            "symlinked album dir stays untouched"
        );
        assert!(victim_cover.exists(), "outside victim cover stays");
    }
}

/// A download given up before it landed leaves the tracks Deemix finished.
/// While Deemix still downloads the item, the discard stops it, keeps the
/// finished tracks on the attempt and waits, adding any it finishes while
/// it winds down; once Deemix no longer names the item, the next discard
/// removes them and the folder. A finished item
/// that never landed has its listed files removed the same way.
#[tokio::test]
async fn a_download_given_up_before_it_landed_leaves_nothing_behind() {
    let rig = rig().await;
    let write = |rel: &str| {
        let path = rig.mount.join(rel);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
        std::fs::write(&path, rel).expect("file");
    };
    let finished = ["Long Album/01 - a.mp3", "Long Album/02 - b.mp3"];
    for rel in finished {
        write(rel);
    }
    let listed: Vec<String> = finished
        .iter()
        .map(|rel| format!("/downloads//{rel}"))
        .collect();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = SourceHandle {
        job_name: "album_14880659_1:t1:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt("a1", "t1", &handle).await;
    rig.settle(
        "a1",
        AttemptState::CleanupPending,
        AttemptDisposition::Discard,
    )
    .await;
    rig.queue(queue_of(
        &[item("album_14880659_1", "downloading", &[], &[])],
        Some(current("album_14880659_1", &as_str(&listed))),
    ));
    let waits = |result: Result<bool, SourceError>| {
        assert!(
            matches!(result, Err(SourceError::LocalFault(_))),
            "{result:?}"
        );
    };
    waits(rig.source.discard(&handle).await);
    assert_eq!(rig.calls("/api/removeFromQueue"), 1, "Deemix was stopped");
    assert!(rig.mount.join(finished[0]).exists());

    // Cancelled, it winds down: track 1 is overwritten by another fetch before
    // pass 2, while track 3 finishes alongside cover.jpg and errors.txt.
    // Pass 2 must keep pass 1's stamp for track 1 so pass 3 never deletes it (B2).
    let overwritten = rig.mount.join(finished[0]);
    std::fs::remove_file(&overwritten).expect("remove original track 1");
    std::fs::write(&overwritten, b"new-owner-bytes").expect("rewrite track 1");
    write("Long Album/03 - c.mp3");
    write("Long Album/cover.jpg");
    write("Long Album/errors.txt");
    let mut winding = listed.clone();
    winding.push("/downloads//Long Album/03 - c.mp3".to_owned());
    rig.queue(queue_of(
        &[],
        Some(current("album_14880659_1", &as_str(&winding))),
    ));
    waits(rig.source.discard(&handle).await);
    assert!(rig.mount.join(finished[1]).exists());

    rig.queue(queue_of(&[], None));
    assert!(rig.source.discard(&handle).await.expect("discard answers"));
    assert!(
        overwritten.exists(),
        "file overwritten between pass 1 and pass 2 keeps its pass 1 stamp and stays"
    );
    assert!(!rig.mount.join(finished[1]).exists(), "track 2 went");
    assert!(
        !rig.mount.join("Long Album/03 - c.mp3").exists(),
        "track 3 went"
    );

    write("Short Album/01 - c.mp3");
    rig.album_task("t2", plan(in_rainbows(), None)).await;
    let short = SourceHandle {
        job_name: "album_7_1:t2:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt("a2", "t2", &short).await;
    rig.settle(
        "a2",
        AttemptState::CleanupPending,
        AttemptDisposition::Discard,
    )
    .await;
    rig.queue(queue_of(
        &[item(
            "album_7_1",
            "completed",
            &["/downloads//Short Album/01 - c.mp3"],
            &[],
        )],
        None,
    ));
    assert!(rig.source.discard(&short).await.expect("discard answers"));
    assert!(!rig.mount.join("Short Album").exists());

    // B3: Cancelled downloads call abort before discard. Both an already-completed
    // item and an actively downloading item must record finished tracks on abort
    // before removeFromQueue clears Deemix's queue.
    write("Cancel Done/01 - a.mp3");
    write("Cancel Done/cover.jpg");
    rig.album_task("t3", plan(in_rainbows(), None)).await;
    let cancel_done = SourceHandle {
        job_name: "album_20_1:t3:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt("a3", "t3", &cancel_done).await;
    rig.settle(
        "a3",
        AttemptState::CleanupPending,
        AttemptDisposition::Discard,
    )
    .await;
    rig.queue(queue_of(
        &[item(
            "album_20_1",
            "completed",
            &["/downloads//Cancel Done/01 - a.mp3"],
            &[],
        )],
        None,
    ));
    assert!(
        rig.source
            .abort(&cancel_done)
            .await
            .expect("abort answers for completed cancelled item")
    );
    // Simulate Deemix removing the item from its queue on removeFromQueue.
    rig.queue(queue_of(&[], None));
    assert!(
        rig.source
            .discard(&cancel_done)
            .await
            .expect("discard answers after abort")
    );
    assert!(
        !rig.mount.join("Cancel Done").exists(),
        "completed item cancelled via abort->discard is removed"
    );

    write("Cancel Active/01 - a.mp3");
    write("Cancel Active/cover.jpg");
    rig.album_task("t4", plan(in_rainbows(), None)).await;
    let cancel_active = SourceHandle {
        job_name: "album_21_1:t4:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt("a4", "t4", &cancel_active).await;
    rig.settle(
        "a4",
        AttemptState::CleanupPending,
        AttemptDisposition::Discard,
    )
    .await;
    rig.queue(queue_of(
        &[item("album_21_1", "downloading", &[], &[])],
        Some(current(
            "album_21_1",
            &["/downloads//Cancel Active/01 - a.mp3"],
        )),
    ));
    assert!(
        rig.source
            .abort(&cancel_active)
            .await
            .expect("abort answers for active cancelled item")
    );
    rig.queue(queue_of(&[], None));
    assert!(
        rig.source
            .discard(&cancel_active)
            .await
            .expect("discard answers after active abort")
    );
    assert!(
        !rig.mount.join("Cancel Active").exists(),
        "actively downloading item cancelled via abort->discard is removed"
    );

    // B3 guard: a never_started attempt never stores or removes files.
    write("Never Started/01 - a.mp3");
    rig.album_task("t5", plan(in_rainbows(), None)).await;
    let never_started = SourceHandle {
        job_name: "album_22_1:t5:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt("a5", "t5", &never_started).await;
    rig.settle_with_error(
        "a5",
        AttemptState::CleanupPending,
        AttemptDisposition::Discard,
        Some(Reason::NeverStarted.code()),
    )
    .await;
    rig.queue(queue_of(
        &[item(
            "album_22_1",
            "completed",
            &["/downloads//Never Started/01 - a.mp3"],
            &[],
        )],
        None,
    ));
    assert!(
        rig.source
            .abort(&never_started)
            .await
            .expect("never_started abort answers")
    );
    assert_eq!(
        rig.journal
            .read_stored_paths(&SourceTag::Deezer, &never_started.job_name)
            .await
            .expect("stored paths read"),
        None,
        "never_started attempt does not record files"
    );
    assert!(rig.mount.join("Never Started/01 - a.mp3").exists());

    // M2: a Preserved attempt still named in Deemix's current/queue is not
    // mutated or failed with LocalFault by note_unlanded.
    write("Preserved Active/01 - a.mp3");
    rig.album_task("t6", plan(in_rainbows(), None)).await;
    let preserved = SourceHandle {
        job_name: "album_23_1:t6:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.journal_attempt("a6", "t6", &preserved).await;
    rig.settle("a6", AttemptState::Preserved, AttemptDisposition::Preserve)
        .await;
    rig.queue(queue_of(
        &[item("album_23_1", "downloading", &[], &[])],
        Some(current(
            "album_23_1",
            &["/downloads//Preserved Active/01 - a.mp3"],
        )),
    ));
    assert!(
        rig.source
            .discard(&preserved)
            .await
            .expect("preserved discard does not fail with LocalFault")
    );
    assert_eq!(
        rig.journal
            .read_stored_paths(&SourceTag::Deezer, &preserved.job_name)
            .await
            .expect("stored paths read"),
        None,
        "preserved attempt's stored paths are not mutated"
    );
    assert!(rig.mount.join("Preserved Active/01 - a.mp3").exists());
}

/// An album Deezer has no file for at the bitrate asked is added one step
/// lower inside the same attempt: the attempt now names the new item and
/// no fail-over is spent.
#[tokio::test]
async fn the_bitrate_step_rewrites_the_handle() {
    let rig = rig().await;
    rig.allow_low();
    {
        let mut state = rig.mock.state();
        state.connect_signed_in["currentUser"]["can_stream_hq"] = json!(true);
        state.account_bitrates = vec![1, 3];
    }
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = rig.enqueue("t1").await.expect("an add at 320");
    assert_eq!(handle.job_name, "album_14880659_3:t1:0");
    rig.journal_attempt("a1", "t1", &handle).await;

    rig.queue(queue_of(
        &[item(
            "album_14880659_3",
            "failed",
            &[],
            &["wrongBitrate", "wrongBitrateNoAlternative"],
        )],
        None,
    ));
    let progress = rig.source.poll(&handle).await.expect("stepped down");
    assert!(progress.queued_at_client);
    assert_eq!(rig.adds()[1]["bitrate"], json!(1));
    let attempts = rig.journal.read_attempts("t1").await.expect("attempts");
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].job_name, "album_14880659_1:t1:0");
    let stored: SourceHandle = serde_json::from_str(
        &rig.journal
            .read_attempt_handle("a1")
            .await
            .expect("handle reads")
            .expect("a handle"),
    )
    .expect("handle decodes");
    assert_eq!(stored.job_name, "album_14880659_1:t1:0");
    let removed = rig.mock.calls_to("/api/removeFromQueue");
    assert_eq!(
        removed.last().expect("removed").query["uuid"],
        "album_14880659_3"
    );
}

/// An item whose failed tracks were all refused for the account, ending
/// `failed` or `withErrors`, gets a fresh session, a sign-in and one more
/// add; refused again it gives up with a reason that blames nothing.
#[tokio::test]
async fn account_errors_add_again_once_with_no_blame() {
    for (status, errid) in [
        ("failed", "notLoggedIn"),
        ("withErrors", "wrongLicenseNoAlternative"),
    ] {
        let rig = rig().await;
        rig.allow_low();
        rig.album_task("t1", plan(in_rainbows(), None)).await;
        let handle = rig.enqueue("t1").await.expect("an add");
        rig.journal_attempt("a1", "t1", &handle).await;
        let ended = queue_of(
            &[item(
                "album_14880659_1",
                status,
                &["/downloads//a/01.mp3"],
                &[errid],
            )],
            None,
        );

        rig.clock.advance(SIGN_IN_WAIT_MS);
        rig.queue(ended.clone());
        let progress = rig.source.poll(&handle).await.expect("added again");
        assert!(progress.queued_at_client, "{status}");
        assert_eq!(rig.calls("/api/loginArl"), 2, "{status}");
        assert_eq!(rig.calls("/api/removeFromQueue"), 1, "{status}");
        assert_eq!(rig.calls("/api/addToQueue"), 2, "{status}");

        rig.queue(ended);
        let reason = rejected(rig.source.poll(&handle).await);
        assert_eq!(reason, Reason::AccountRefused, "{status}");
        assert!(!reason.against_source());
    }
}

/// A sign-in lost while an item is added again after account errors waits
/// as unavailable instead of burning a failover with an account refusal.
#[tokio::test]
async fn account_errors_when_sign_in_is_lost_wait_as_unavailable() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = rig.enqueue("t1").await.expect("an add");
    rig.journal_attempt("a1", "t1", &handle).await;
    let ended = queue_of(
        &[item(
            "album_14880659_1",
            "failed",
            &["/downloads//a/01.mp3"],
            &["notLoggedIn"],
        )],
        None,
    );
    rig.clock.advance(SIGN_IN_WAIT_MS);
    rig.mock.state().login_fails = true;
    rig.queue(ended);
    let text = match rig.source.poll(&handle).await {
        Err(SourceError::Unavailable(text)) => text,
        other => panic!("expected Unavailable, got {other:?}"),
    };
    assert!(text.contains("lost its Deezer sign-in"), "{text}");
    assert_eq!(rig.calls("/api/removeFromQueue"), 0);
    assert_eq!(rig.calls("/api/addToQueue"), 1);
}

/// An item Deemix no longer holds was dropped there, which blames nothing.
#[tokio::test]
async fn a_vanished_item_blames_nothing() {
    let rig = rig().await;
    let handle = SourceHandle {
        job_name: "album_14880659_1:t1:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    let reason = rejected(rig.source.poll(&handle).await);
    assert_eq!(reason, Reason::ClientDropped);
    assert!(!reason.against_source());
}

/// Ours waits while nothing downloads (a Deemix restart leaves its queue
/// so): after two polls a minute apart the session is signed in, and only
/// a later poll that still sees it waiting removes and adds it again.
/// While no sign-in can be had, nothing is removed.
#[tokio::test]
async fn a_stranded_item_is_added_again_only_after_a_sign_in() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = rig.enqueue("t1").await.expect("an add");
    rig.journal_attempt("a1", "t1", &handle).await;
    rig.mock.restart();
    rig.mock.state().connect = recorded("deemix/connect_signed_out.json");
    overwrite(&rig.mock, "y");
    rig.clock.advance(SIGN_IN_WAIT_MS);
    let stranded = queue_of(&[item("album_14880659_1", "inQueue", &[], &[])], None);

    rig.queue(stranded.clone());
    assert!(
        rig.source
            .poll(&handle)
            .await
            .expect("waiting")
            .queued_at_client
    );
    rig.clock.advance(61_000);
    let text = match rig.source.poll(&handle).await {
        Err(SourceError::Unavailable(text)) => text,
        other => panic!("expected Unavailable, got {other:?}"),
    };
    assert!(text.contains("Not signed in"), "{text}");
    assert_eq!(rig.calls("/api/removeFromQueue"), 0);

    rig.mock.offer_saved_login();
    overwrite(&rig.mock, "y");
    rig.queue(stranded.clone());
    assert!(
        rig.source
            .poll(&handle)
            .await
            .expect("signed in")
            .queued_at_client
    );
    assert_eq!(rig.calls("/api/loginArl"), 2);
    assert_eq!(rig.calls("/api/removeFromQueue"), 0);

    rig.queue(stranded);
    assert!(
        rig.source
            .poll(&handle)
            .await
            .expect("added again")
            .queued_at_client
    );
    assert_eq!(rig.calls("/api/removeFromQueue"), 1);
    assert_eq!(rig.calls("/api/addToQueue"), 2);
}

/// Ours waiting behind another item reads as queued at the client, never
/// active; ours current reads as active, never queued, with the bytes of
/// its finished tracks on disk. A `current` naming an item that has left
/// the queue is nothing current.
#[tokio::test]
async fn polls_read_waiting_current_and_a_stale_current() {
    let rig = rig().await;
    let handle = SourceHandle {
        job_name: "album_14880659_1:t1:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    let ours = item("album_14880659_1", "inQueue", &[], &[]);
    let other = item("album_6158273_1", "downloading", &[], &[]);

    rig.queue(queue_of(
        &[ours.clone(), other],
        Some(current("album_6158273_1", &[])),
    ));
    let progress = rig.source.poll(&handle).await.expect("waiting");
    assert!(progress.queued_at_client && !progress.has_active_transfer);

    let album = rig.mount.join("Radiohead - In Rainbows");
    std::fs::create_dir_all(&album).expect("album folder");
    std::fs::write(album.join("01 - 15 Step.mp3"), [0u8; 1234]).expect("a track");
    let mut downloading = ours.clone();
    downloading["status"] = json!("downloading");
    rig.queue(queue_of(
        &[downloading],
        Some(current(
            "album_14880659_1",
            &["/downloads//Radiohead - In Rainbows/01 - 15 Step.mp3"],
        )),
    ));
    let progress = rig.source.poll(&handle).await.expect("current");
    assert!(progress.has_active_transfer && !progress.queued_at_client);
    assert_eq!(progress.downloaded_bytes, 1234);

    rig.queue(queue_of(&[ours], Some(current("album_6158273_1", &[]))));
    let progress = rig.source.poll(&handle).await.expect("stale current");
    assert!(progress.queued_at_client && !progress.has_active_transfer);
    rig.clock.advance(61_000);
    let progress = rig.source.poll(&handle).await.expect("signed in");
    assert!(progress.queued_at_client);
    assert_eq!(
        rig.calls("/api/loginArl"),
        1,
        "nothing current: the stranded rule signs in"
    );
}

/// A person's pick from a search is taken though the edition does not fit
/// it; a pick the search review made must still fit, and when it does not
/// the task looks further.
#[tokio::test]
async fn a_persons_pick_skips_the_fit_and_a_review_pick_must_fit() {
    let rig = rig().await;
    rig.allow_low();
    let mut tracks = in_rainbows();
    tracks.pop();
    let target = SearchTarget {
        artist: "Radiohead".to_owned(),
        album_title: "In Rainbows".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: tracks.clone(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    let candidates = rig.source.search(&target).await.expect("search lists");
    assert_eq!(
        candidates[0].pin,
        Pin::Release {
            identity: format!("deezer:album:{IN_RAINBOWS}")
        }
    );
    let jobs = JobStore::new(rig.journal.db().clone());
    jobs.insert(NewJob {
        id: "job-1".to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Radiohead".to_owned(),
        album_title: "In Rainbows".to_owned(),
        year: None,
        release_group_mbid: Some("rg-in-rainbows".to_owned()),
        release_mbid: Some("rel-in-rainbows".to_owned()),
    })
    .await
    .expect("job inserts");
    let payload = JobPayload {
        candidates,
        ..JobPayload::default()
    };
    jobs.finish("job-1", JobStatus::Completed, payload, None)
        .await
        .expect("job finishes");
    for (task, person) in [("person", true), ("review", false)] {
        rig.album_task(task, plan(tracks.clone(), None)).await;
        let task_id = task.to_owned();
        rig.journal
            .run("test.link", move |store| {
                store.link_candidate(&task_id, "deezer", None, "job-1", 0, person, 1.0)
            })
            .await
            .expect("pick links");
    }

    let handle = rig.enqueue("person").await.expect("the person's pick");
    assert!(handle.pinned);
    assert_eq!(
        handle.release_identity,
        format!("deezer:album:{IN_RAINBOWS}")
    );
    assert_eq!(rejected(rig.enqueue("review").await), Reason::NoSource);
    assert_eq!(rig.calls("/api/addToQueue"), 1);
}

/// An upgrade takes only a tier at or above the quality cutoff: the free
/// account's MP3 128 under the default lossless cutoff is no better copy.
#[tokio::test]
async fn an_upgrade_below_the_cutoff_has_no_better_copy() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task_from("up", plan(in_rainbows(), None), "upgrade")
        .await;
    assert_eq!(rejected(rig.enqueue("up").await), Reason::NoBetterCopy);
    assert_eq!(rig.calls("/api/addToQueue"), 0);
}

/// An item that finished with errors Deezer gave for its tracks lands what
/// arrived. Failures in Deemix itself, which name no cause, add the item
/// again once; failing that way again, the item fails over as a local
/// fault, blaming nothing, even one that finished with some tracks: a
/// partial landing would count the missing tracks against the album. A
/// mix of causes is neither: the item has failed.
#[tokio::test]
async fn deemixs_own_failures_add_the_item_again_once() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = rig.enqueue("t1").await.expect("an add");
    rig.journal_attempt("a1", "t1", &handle).await;

    rig.queue(queue_of(
        &[item(
            "album_14880659_1",
            "withErrors",
            &["/downloads//a/01.mp3"],
            &["notOnDeezer"],
        )],
        None,
    ));
    let progress = rig.source.poll(&handle).await.expect("lands");
    assert!(progress.all_terminal && progress.all_succeeded);

    let failed = queue_of(&[item("album_14880659_1", "failed", &[], &["", ""])], None);
    rig.queue(failed.clone());
    assert!(
        rig.source
            .poll(&handle)
            .await
            .expect("added again")
            .queued_at_client
    );
    assert_eq!(rig.calls("/api/removeFromQueue"), 1);
    assert_eq!(rig.calls("/api/addToQueue"), 2);
    rig.queue(failed);
    match rig.source.poll(&handle).await {
        Err(SourceError::Rejected { reason, detail }) => {
            assert_eq!(reason, Reason::LocalFault);
            assert!(!reason.against_source());
            assert!(detail.contains("disk and network"), "{detail}");
        }
        other => panic!("expected a local fault refusal, got {other:?}"),
    }
    assert_eq!(rig.calls("/api/removeFromQueue"), 1);

    let mixed = SourceHandle {
        job_name: "album_6158273_1:t2:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    rig.queue(queue_of(
        &[item(
            "album_6158273_1",
            "failed",
            &[],
            &["wrongBitrate", ""],
        )],
        None,
    ));
    let progress = rig.source.poll(&mixed).await.expect("failed");
    assert!(progress.all_terminal && !progress.all_succeeded);

    let song = SourceHandle {
        job_name: "track_138546807_1:t3:0".to_owned(),
        ..SourceHandle::new(SourceTag::Deezer)
    };
    let partial = queue_of(
        &[item(
            "track_138546807_1",
            "withErrors",
            &["/downloads//a/01.mp3"],
            &[""],
        )],
        None,
    );
    rig.queue(partial.clone());
    assert!(
        rig.source
            .poll(&song)
            .await
            .expect("added again")
            .queued_at_client
    );
    rig.queue(partial);
    assert_eq!(rejected(rig.source.poll(&song).await), Reason::LocalFault);
    assert_eq!(rig.calls("/api/addToQueue"), 3);
}

/// A re-add whose add queued nothing after the item was removed is sent
/// again on the next poll, rather than the download read as dropped.
#[tokio::test]
async fn a_readd_survives_an_add_that_queued_nothing() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = rig.enqueue("t1").await.expect("an add");
    rig.journal_attempt("a1", "t1", &handle).await;

    rig.mock.state().add_nothing = true;
    rig.queue(queue_of(
        &[item("album_14880659_1", "failed", &[], &[""])],
        None,
    ));
    match rig.source.poll(&handle).await {
        Err(SourceError::Unavailable(text)) => assert!(text.contains("queued nothing"), "{text}"),
        other => panic!("expected Unavailable, got {other:?}"),
    }
    assert_eq!(rig.calls("/api/removeFromQueue"), 1);

    rig.mock.state().add_nothing = false;
    rig.queue(recorded("deemix/getQueue_empty.json"));
    let progress = rig.source.poll(&handle).await.expect("added back");
    assert!(progress.queued_at_client);
    assert_eq!(rig.calls("/api/addToQueue"), 3);
}

/// A re-add Deemix answers under another uuid points the attempt at it,
/// and the item's one re-add goes with it: failing the same way again
/// under the new uuid, it is not added a third time.
#[tokio::test]
async fn a_readd_under_another_uuid_keeps_its_one_try() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = rig.enqueue("t1").await.expect("an add");
    rig.journal_attempt("a1", "t1", &handle).await;

    let mut answer = recorded("deemix/addToQueue_album.json");
    answer["data"]["obj"][0]["uuid"] = json!("album_14880659_3");
    rig.mock.script(
        "/api/addToQueue",
        200,
        "application/json; charset=utf-8",
        &answer.to_string(),
    );
    rig.queue(queue_of(
        &[item("album_14880659_1", "failed", &[], &[""])],
        None,
    ));
    rig.source.poll(&handle).await.expect("added again");
    let attempts = rig.journal.read_attempts("t1").await.expect("attempts");
    assert_eq!(attempts[0].job_name, "album_14880659_3:t1:0");
    let renamed = SourceHandle {
        job_name: attempts[0].job_name.clone(),
        ..handle
    };

    rig.queue(queue_of(
        &[item("album_14880659_3", "failed", &[], &[""])],
        None,
    ));
    assert_eq!(
        rejected(rig.source.poll(&renamed).await),
        Reason::LocalFault
    );
    assert_eq!(rig.calls("/api/removeFromQueue"), 1);
    assert_eq!(rig.calls("/api/addToQueue"), 2);
}

/// A pending re-add whose adds keep queueing nothing gives the download up
/// on the third, and is then forgotten: the next poll adds nothing.
#[tokio::test]
async fn a_pending_readd_gives_up_on_the_third_empty_add() {
    let rig = rig().await;
    rig.allow_low();
    rig.album_task("t1", plan(in_rainbows(), None)).await;
    let handle = rig.enqueue("t1").await.expect("an add");
    rig.journal_attempt("a1", "t1", &handle).await;

    rig.mock.state().add_nothing = true;
    rig.queue(queue_of(
        &[item("album_14880659_1", "failed", &[], &[""])],
        None,
    ));
    assert!(matches!(
        rig.source.poll(&handle).await,
        Err(SourceError::Unavailable(_))
    ));
    rig.queue(recorded("deemix/getQueue_empty.json"));
    assert!(matches!(
        rig.source.poll(&handle).await,
        Err(SourceError::Unavailable(_))
    ));
    rig.clock.advance(2_000);
    assert_eq!(
        rejected(rig.source.poll(&handle).await),
        Reason::ClientDropped
    );
    assert_eq!(rig.calls("/api/addToQueue"), 4);
    rig.clock.advance(2_000);
    assert_eq!(
        rejected(rig.source.poll(&handle).await),
        Reason::ClientDropped
    );
    assert_eq!(rig.calls("/api/addToQueue"), 4);
}

/// A manual search for a song lists an album that lacks the song, as a
/// possible copy with a note, rather than hiding it.
#[tokio::test]
async fn a_song_search_lists_an_album_without_the_song() {
    let rig = rig().await;
    let mut tracks = in_rainbows();
    tracks.push(ExpectedTrack {
        track_number: 11,
        title: Some("Down Is The New Up".to_owned()),
        isrcs: Vec::new(),
        ..tracks[0].clone()
    });
    let target = SearchTarget {
        artist: "Radiohead".to_owned(),
        album_title: "In Rainbows".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: tracks,
        barcode: None,
        wanted: vec![TrackPosition { disc: 1, track: 11 }],
        track: Some(TrackWant {
            artist: "Radiohead".to_owned(),
            title: "Down Is The New Up".to_owned(),
            duration_seconds: None,
            no_album: None,
        }),
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    let candidates = rig.source.search(&target).await.expect("search lists");
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0].view.tier,
        droppedneedle_acquire::search_jobs::candidates::CandidateTier::Possible
    );
    assert!(!candidates[0].view.note.text.is_empty());
}

#[tokio::test]
async fn deemix_upgrade_bitrate_returns_no_better_copy_not_unavailable_and_step_down_respects_held_tier()
 {
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_acquire::target::lookup::{AlbumRelease, AlbumTrack, ReleaseCandidate};
    use droppedneedle_acquire::usenet::policy::QualityTier;

    let rig = rig().await;
    // Seed a library copy of rg-in-rainbows at MP3 320.
    rig.journal
        .db()
        .write("test.seed_library_mp3_320", |tx| {
            tx.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                   VALUES ('ar-rh', 'Radiohead', 'radiohead', 'group', 0, 0);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, album_artist_name, grouping_source, has_indexed_track, created_at, updated_at)
                   VALUES ('al-ir', 'r1', 'al-ir', 'In Rainbows', 'in rainbows', 'ar-rh', 'Radiohead', 'automatic', 1, 0, 0);
                 INSERT INTO local_album_external_identities (local_album_id, provider,
                   release_group_mbid, decision_source, selected_at)
                   VALUES ('al-ir', 'musicbrainz', 'rg-in-rainbows', 'manual', 1);
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                   path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                   album_title, album_title_folded, file_format, bit_rate, ingest_source,
                   imported_at, membership_source, availability, embedded_release_group_mbid)
                   VALUES ('tr-ir-1', 'al-ir', 'r1', '/m/01.mp3', '01.mp3', 'h-ir-1', 1, 0, 's',
                     '15 Step', '15 step', 'In Rainbows', 'in rainbows', 'mp3', 320,
                     'scan', 0, 'automatic', 'indexed', 'rg-in-rainbows');",
            )?;
            Ok(())
        })
        .await
        .expect("library seeds");

    // Set quality_cutoff = mp3_320 so only held_tier = Mp3_320 blocks MP3 320.
    {
        let mut policy = (**rig
            .settings
            .live::<DownloadPolicy>()
            .read()
            .expect("policy"))
        .clone();
        policy.quality_min = "mp3_320".to_owned();
        policy.quality_max = "lossless".to_owned();
        policy.quality_cutoff = "mp3_320".to_owned();
        policy.quality_recipe = recipe_for_range("mp3_320", "lossless", &[]);
        rig.settings.save_blocking(policy).expect("policy saves");
    }

    // 1. MP3-320-only account upgrading held_tier = Some(Mp3_320) returns Rejected(NoBetterCopy), NOT Unavailable.
    {
        let mut state = rig.mock.state();
        state.connect_signed_in["currentUser"]["can_stream_lossless"] = json!(false);
        state.connect_signed_in["currentUser"]["can_stream_hq"] = json!(true);
        state.account_bitrates = vec![1, 3];
    }
    rig.album_task_from("u-album", plan(in_rainbows(), None), "upgrade")
        .await;
    let err = rig
        .enqueue("u-album")
        .await
        .expect_err("upgrade over mp3_320 must reject on MP3-only account");
    match err {
        SourceError::Rejected {
            reason: Reason::NoBetterCopy,
            ..
        } => {}
        other => panic!("expected Rejected(NoBetterCopy), got {other:?}"),
    }
    assert_eq!(rig.calls("/api/addToQueue"), 0);

    // 2. step_down from FLAC on held_tier = Some(Mp3_320) returns NoBetterCopy instead of stepping down to MP3 320.
    {
        let mut state = rig.mock.state();
        state.connect_signed_in["currentUser"]["can_stream_lossless"] = json!(true);
        state.connect_signed_in["currentUser"]["can_stream_hq"] = json!(true);
        state.account_bitrates = vec![1, 3, 9];
    }
    rig.clock.advance(2_000);
    rig.album_task_from("u-step", plan(in_rainbows(), None), "upgrade")
        .await;
    let handle = rig.enqueue("u-step").await.expect("FLAC enqueues");
    assert_eq!(handle.job_name, "album_14880659_9:u-step:0");
    rig.journal_attempt("a-step", "u-step", &handle).await;
    rig.queue(queue_of(
        &[item(
            "album_14880659_9",
            "failed",
            &[],
            &["wrongBitrate", "wrongBitrateNoAlternative"],
        )],
        None,
    ));
    let step_err = rig
        .source
        .poll(&handle)
        .await
        .expect_err("step_down must not downgrade to mp3_320");
    match step_err {
        SourceError::Rejected {
            reason: Reason::NoBetterCopy,
            ..
        } => {}
        other => panic!("expected step_down Rejected(NoBetterCopy), got {other:?}"),
    }

    // 3. add_for reads fresh store.get_task(&task_id) so a newly resolved single-track
    // upgrade enforces held_tier immediately on enqueue_pick.
    let mut fixed = crate::common::acquire::FixedAlbums::default();
    fixed.recordings.insert(
        "rec-nude".to_owned(),
        vec![ReleaseCandidate {
            id: "rel-in-rainbows".to_owned(),
            status: Some("Official".to_owned()),
            date: Some("2007-10-10".to_owned()),
            release_group_mbid: "rg-in-rainbows".to_owned(),
            primary_type: Some("Album".to_owned()),
            secondary_types: Vec::new(),
        }],
    );
    fixed.releases.insert(
        "rel-in-rainbows".to_owned(),
        AlbumRelease {
            id: "rel-in-rainbows".to_owned(),
            title: "In Rainbows".to_owned(),
            release_group_mbid: "rg-in-rainbows".to_owned(),
            artist: "Radiohead".to_owned(),
            various_artists: false,
            year: Some(2007),
            barcode: None,
            tracks: in_rainbows()
                .into_iter()
                .enumerate()
                .map(|(idx, track)| AlbumTrack {
                    disc: u32::try_from(track.disc_number).expect("disc"),
                    position: u32::try_from(track.track_number).expect("pos"),
                    title: track.title.unwrap_or_default(),
                    duration_seconds: track.duration_seconds,
                    recording_mbid: if idx == 2 {
                        "rec-nude".to_owned()
                    } else {
                        format!("rec-other-{idx}")
                    },
                    release_track_mbid: format!("rt-ir-{idx}"),
                    isrcs: track.isrcs,
                })
                .collect(),
        },
    );
    let track_targets = Arc::new(Targets::new(
        rig.journal.clone(),
        Arc::new(fixed),
        crate::common::bundles::closed_catalog(rig.journal.db().db()).await,
    ));
    let factory = HttpClientFactory::new().expect("http client factory");
    let (track_deemix_base, _track_deemix_server) =
        serve_loopback(rig.mock.router()).await.expect("deemix");
    let track_client = DeemixClient::new(
        factory.no_redirect().clone(),
        &track_deemix_base,
        Arc::new(DeemixSession::new()),
        TIMEOUT,
    )
    .expect("client");
    let track_source = DeemixSource::new(DeemixParts {
        client: track_client,
        journal: rig.journal.clone(),
        targets: track_targets,
        policy: rig.settings.live(),
        downloads_mount: rig.mount.to_path_buf(),
        neighbours: Arc::new(|| Some(Vec::new())),
        clock: Arc::new(rig.clock.clone()),
        memory: Arc::default(),
    });
    {
        let mut state = rig.mock.state();
        state.connect_signed_in["currentUser"]["can_stream_lossless"] = json!(false);
        state.connect_signed_in["currentUser"]["can_stream_hq"] = json!(true);
        state.account_bitrates = vec![1, 3];
    }
    rig.clock.advance(2_000);
    rig.journal
        .run("test.seed_track_upgrade", |store| {
            store.insert_track_task(
                &NewTask {
                    id: "u-track".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Radiohead".to_owned(),
                    album_title: "Nude".to_owned(),
                    release_group_mbid: String::new(),
                    origin: "upgrade".to_owned(),
                    retry_count: 0,
                },
                "rec-nude",
                2.0,
            )
        })
        .await
        .expect("track upgrade seeds");
    let adds_before = rig.calls("/api/addToQueue");
    let track_err = track_source
        .enqueue("u-track", 0)
        .await
        .expect_err("newly resolved track upgrade must enforce held_tier immediately");
    match track_err {
        SourceError::Rejected {
            reason: Reason::NoBetterCopy,
            ..
        } => {}
        other => panic!("expected Rejected(NoBetterCopy), got {other:?}"),
    }
    assert_eq!(rig.calls("/api/addToQueue"), adds_before);

    // 4. search_albums on an upgrade with quality_cutoff = Lossless and MP3-320-only account
    // returns empty immediately with 0 Deemix search calls.
    {
        let mut policy = (**rig
            .settings
            .live::<DownloadPolicy>()
            .read()
            .expect("policy"))
        .clone();
        policy.quality_cutoff = "lossless".to_owned();
        rig.settings.save_blocking(policy).expect("policy saves");
    }
    let searches_before = rig.calls("/api/search");
    let upgrade_target = SearchTarget {
        artist: "Radiohead".to_owned(),
        album_title: "In Rainbows".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: in_rainbows(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: true,
        held_tier: Some(QualityTier::Mp3_192),
    };
    let listed = rig
        .source
        .search(&upgrade_target)
        .await
        .expect("upgrade search succeeds with empty list");
    assert!(listed.is_empty(), "expected no unlandable upgrade cards");
    assert_eq!(
        rig.calls("/api/search"),
        searches_before,
        "must not hit Deemix search when account cannot meet upgrade cutoff"
    );

    // 5. FLAC-only policy: MP3-320-only account upgrading held_tier = Mp3_320 returns
    // Rejected(NoBetterCopy) (not Unavailable), and paid account step_down from FLAC over
    // held_tier = Mp3_320 returns Rejected(NoBetterCopy) (not NothingAllowed).
    {
        let mut policy = (**rig
            .settings
            .live::<DownloadPolicy>()
            .read()
            .expect("policy"))
        .clone();
        policy.quality_min = "lossless".to_owned();
        policy.quality_max = "lossless".to_owned();
        policy.quality_cutoff = "lossless".to_owned();
        policy.quality_recipe = recipe_for_range("lossless", "lossless", &[]);
        rig.settings
            .save_blocking(policy)
            .expect("flac policy saves");
    }
    rig.clock.advance(2_000);
    rig.album_task_from("u-flac-only-mp3", plan(in_rainbows(), None), "upgrade")
        .await;
    let flac_only_err = rig
        .enqueue("u-flac-only-mp3")
        .await
        .expect_err("FLAC-only policy on MP3-320-only account must reject as NoBetterCopy");
    match flac_only_err {
        SourceError::Rejected {
            reason: Reason::NoBetterCopy,
            ..
        } => {}
        other => panic!("expected Rejected(NoBetterCopy), got {other:?}"),
    }

    {
        let mut state = rig.mock.state();
        state.connect_signed_in["currentUser"]["can_stream_lossless"] = json!(true);
        state.connect_signed_in["currentUser"]["can_stream_hq"] = json!(true);
        state.account_bitrates = vec![1, 3, 9];
    }
    rig.journal
        .run("test.release_u_step", |store| {
            store.cancel_task("u-step", 10.0)
        })
        .await
        .expect("u-step cancelled");
    rig.clock.advance(2_000);
    rig.queue(queue_of(&[], None));
    rig.album_task_from("u-flac-only-step", plan(in_rainbows(), None), "upgrade")
        .await;
    let flac_handle = rig
        .enqueue("u-flac-only-step")
        .await
        .expect("FLAC enqueues under FLAC-only policy");
    rig.journal_attempt("a-flac-only-step", "u-flac-only-step", &flac_handle)
        .await;
    rig.queue(queue_of(
        &[item(
            "album_14880659_9",
            "failed",
            &[],
            &["wrongBitrate", "wrongBitrateNoAlternative"],
        )],
        None,
    ));
    let flac_step_err = rig.source.poll(&flac_handle).await.expect_err(
        "step_down under FLAC-only policy over held_tier=Mp3_320 must reject as NoBetterCopy",
    );
    match flac_step_err {
        SourceError::Rejected {
            reason: Reason::NoBetterCopy,
            ..
        } => {}
        other => panic!("expected step_down Rejected(NoBetterCopy), got {other:?}"),
    }
}

#[tokio::test]
async fn deemix_pre_ranks_by_nb_tracks_and_falls_back_with_primary_artist_and_stripped_title() {
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_acquire::search_jobs::candidates::CandidateTier;

    let rig = rig().await;
    rig.allow_low();

    let make_tracklist = |id: u64, title: &str, artist: &str, count: u64| -> Value {
        let tracks: Vec<Value> = (1..=count)
            .map(|n| {
                json!({
                    "id": id * 100 + n,
                    "readable": true,
                    "title": format!("Song {n}"),
                    "title_short": format!("Song {n}"),
                    "title_version": "",
                    "isrc": null,
                    "duration": 200,
                    "track_position": n,
                    "disk_number": 1,
                    "type": "track",
                })
            })
            .collect();
        json!({
            "id": id,
            "title": title,
            "artist": { "name": artist },
            "explicit_lyrics": false,
            "tracks": tracks,
        })
    };

    let make_expected = |count: i64| -> Vec<ExpectedTrack> {
        (1..=count)
            .map(|n| ExpectedTrack {
                track_number: n,
                disc_number: 1,
                duration_seconds: Some(200.0),
                recording_mbid: None,
                title: Some(format!("Song {n}")),
                release_track_mbid: None,
                isrcs: Vec::new(),
            })
            .collect()
    };

    // 1. nb_tracks pre-ranking + SEARCH_HITS = 20 + CLOSEST_HITS = 6:
    // Eight hits share the exact artist and title; the first 7 have mismatched nb_tracks
    // (1..=2 and 25) and the 8th hit (id 808) has exact nb_tracks: 10. Pre-ranking must
    // pull id 808 into the top 6 tracklist reads and recommend it, while capping reads at 6.
    {
        let mut state = rig.mock.state();
        let hits = vec![
            json!({"id": 801, "title": "Dummy", "artist": {"name": "Portishead"}, "nb_tracks": 1}),
            json!({"id": 802, "title": "Dummy", "artist": {"name": "Portishead"}, "nb_tracks": 2}),
            json!({"id": 803, "title": "Dummy", "artist": {"name": "Portishead"}, "nb_tracks": 25}),
            json!({"id": 804, "title": "Dummy", "artist": {"name": "Portishead"}, "nb_tracks": 3}),
            json!({"id": 805, "title": "Dummy", "artist": {"name": "Portishead"}, "nb_tracks": 22}),
            json!({"id": 806, "title": "Dummy", "artist": {"name": "Portishead"}, "nb_tracks": 4}),
            json!({"id": 807, "title": "Dummy", "artist": {"name": "Portishead"}, "nb_tracks": 20}),
            json!({"id": 808, "title": "Dummy", "artist": {"name": "Portishead"}, "nb_tracks": 10}),
        ];
        state.searches.insert(
            "Portishead Dummy".to_owned(),
            json!({ "data": hits, "total": 8, "type": "album" }),
        );
        for (id, count) in [
            (801, 1),
            (802, 2),
            (803, 25),
            (804, 3),
            (805, 22),
            (806, 4),
            (807, 20),
            (808, 10),
        ] {
            state.tracklists.insert(
                id.to_string(),
                make_tracklist(id, "Dummy", "Portishead", count),
            );
        }
    }

    let target = SearchTarget {
        artist: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: make_expected(10),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: EditionMode::AnyOfGroup,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    let candidates = rig
        .source
        .search(&target)
        .await
        .expect("nb_tracks search succeeds");
    assert_eq!(candidates.len(), 6, "CLOSEST_HITS cap is 6");
    assert_eq!(candidates[0].view.tier, CandidateTier::Recommended);
    assert_eq!(
        candidates[0].pin,
        Pin::Release {
            identity: "deezer:album:808".to_owned(),
        },
        "exact nb_tracks hit must pre-rank ahead of mismatched counts"
    );

    let search_calls = rig.mock.calls_to("/api/search");
    assert_eq!(search_calls.len(), 1);
    assert_eq!(
        search_calls[0].query.get("nb").map(String::as_str),
        Some("20"),
        "SEARCH_HITS must request 20 hits"
    );
    assert_eq!(
        rig.mock.calls_to("/api/getTracklist").len(),
        6,
        "at most CLOSEST_HITS = 6 tracklists are fetched"
    );

    // 2. primary_artist + strip_edition_words fallback:
    // Target "Portishead feat. Guest" / "Dummy (Deluxe Edition)" searches primary
    // "Portishead Dummy (Deluxe Edition)" first; when that yields no plausible hit,
    // it falls back to "Portishead dummy", merges unseen hits, and skips title-only search.
    {
        let mut state = rig.mock.state();
        state.calls.clear();
        state.searches.insert(
            "Portishead Dummy (Deluxe Edition)".to_owned(),
            json!({
                "data": [{
                    "id": 901,
                    "title": "Unrelated Compilation",
                    "artist": { "name": "Portishead" },
                    "nb_tracks": 10,
                }],
                "total": 1,
                "type": "album",
            }),
        );
        state.searches.insert(
            "Portishead dummy".to_owned(),
            json!({
                "data": [{
                    "id": 902,
                    "title": "Dummy",
                    "artist": { "name": "Portishead" },
                    "nb_tracks": 10,
                }],
                "total": 1,
                "type": "album",
            }),
        );
        state.tracklists.insert(
            "901".to_owned(),
            make_tracklist(901, "Unrelated Compilation", "Portishead", 10),
        );
        state.tracklists.insert(
            "902".to_owned(),
            make_tracklist(902, "Dummy", "Portishead", 10),
        );
    }
    let feat_target = SearchTarget {
        artist: "Portishead feat. Guest".to_owned(),
        album_title: "Dummy (Deluxe Edition)".to_owned(),
        release_group_mbid: String::new(),
        ..target.clone()
    };
    let feat_candidates = rig
        .source
        .search(&feat_target)
        .await
        .expect("primary_artist + stripped fallback succeeds");
    assert_eq!(feat_candidates[0].view.tier, CandidateTier::Recommended);
    assert_eq!(
        feat_candidates[0].pin,
        Pin::Release {
            identity: "deezer:album:902".to_owned(),
        }
    );
    let terms: Vec<String> = rig
        .mock
        .calls_to("/api/search")
        .into_iter()
        .filter_map(|call| call.query.get("term").cloned())
        .collect();
    assert_eq!(
        terms,
        vec![
            "Portishead Dummy (Deluxe Edition)".to_owned(),
            "Portishead dummy".to_owned(),
        ],
        "must try primary_artist + stripped_target and skip title-only once plausible"
    );

    // 3. When both primary and primary+stripped yield no plausible hit, fall back to
    // title-only stripped search with artists_agree filter.
    {
        let mut state = rig.mock.state();
        state.calls.clear();
        state.searches.insert(
            "Portishead dummy".to_owned(),
            json!({ "data": [], "total": 0, "type": "album" }),
        );
        state.searches.insert(
            "dummy".to_owned(),
            json!({
                "data": [
                    {
                        "id": 903,
                        "title": "Dummy",
                        "artist": { "name": "Wrong Band" },
                        "nb_tracks": 10,
                    },
                    {
                        "id": 904,
                        "title": "Dummy",
                        "artist": { "name": "Portishead" },
                        "nb_tracks": 10,
                    },
                ],
                "total": 2,
                "type": "album",
            }),
        );
        state.tracklists.insert(
            "903".to_owned(),
            make_tracklist(903, "Dummy", "Wrong Band", 10),
        );
        state.tracklists.insert(
            "904".to_owned(),
            make_tracklist(904, "Dummy", "Portishead", 10),
        );
    }
    let title_only_candidates = rig
        .source
        .search(&feat_target)
        .await
        .expect("title-only fallback succeeds");
    assert_eq!(
        title_only_candidates[0].view.tier,
        CandidateTier::Recommended
    );
    assert_eq!(
        title_only_candidates[0].pin,
        Pin::Release {
            identity: "deezer:album:904".to_owned(),
        }
    );
    assert!(
        title_only_candidates.iter().all(|c| c.pin
            != Pin::Release {
                identity: "deezer:album:903".to_owned()
            }),
        "title-only fallback must filter out non-matching artists"
    );
    let terms: Vec<String> = rig
        .mock
        .calls_to("/api/search")
        .into_iter()
        .filter_map(|call| call.query.get("term").cloned())
        .collect();
    assert_eq!(
        terms,
        vec![
            "Portishead Dummy (Deluxe Edition)".to_owned(),
            "Portishead dummy".to_owned(),
            "dummy".to_owned(),
        ]
    );

    // 3b. Plain title with no edition suffix skips duplicate stripped primary query
    // and jumps straight from "Portishead Dummy" to title-only "Dummy".
    {
        let mut state = rig.mock.state();
        state.calls.clear();
        state.searches.insert(
            "Portishead Dummy".to_owned(),
            json!({ "data": [], "total": 0, "type": "album" }),
        );
        state.searches.insert(
            "Dummy".to_owned(),
            json!({
                "data": [{
                    "id": 904,
                    "title": "Dummy",
                    "artist": { "name": "Portishead" },
                    "nb_tracks": 10,
                }],
                "total": 1,
                "type": "album",
            }),
        );
    }
    let plain_candidates = rig
        .source
        .search(&target)
        .await
        .expect("plain title fallback succeeds");
    assert_eq!(plain_candidates[0].view.tier, CandidateTier::Recommended);
    let plain_terms: Vec<String> = rig
        .mock
        .calls_to("/api/search")
        .into_iter()
        .filter_map(|call| call.query.get("term").cloned())
        .collect();
    assert_eq!(
        plain_terms,
        vec!["Portishead Dummy".to_owned(), "Dummy".to_owned()],
        "plain title must not issue a duplicate lowercased primary+stripped search"
    );

    // 4. Flattened multi-disc search reports all tracks_held and Recommended under AnyOfGroup.
    {
        let mut state = rig.mock.state();
        state.calls.clear();
        state.searches.insert(
            "Portishead Double".to_owned(),
            json!({
                "data": [{
                    "id": 910,
                    "title": "Double",
                    "artist": { "name": "Portishead" },
                    "nb_tracks": 4,
                }],
                "total": 1,
                "type": "album",
            }),
        );
        state.tracklists.insert(
            "910".to_owned(),
            make_tracklist(910, "Double", "Portishead", 4),
        );
    }
    let multidisc_target = SearchTarget {
        artist: "Portishead".to_owned(),
        album_title: "Double".to_owned(),
        release_group_mbid: String::new(),
        tracklist: vec![
            ExpectedTrack {
                track_number: 1,
                disc_number: 1,
                duration_seconds: Some(200.0),
                recording_mbid: None,
                title: Some("Song 1".to_owned()),
                release_track_mbid: None,
                isrcs: Vec::new(),
            },
            ExpectedTrack {
                track_number: 2,
                disc_number: 1,
                duration_seconds: Some(200.0),
                recording_mbid: None,
                title: Some("Song 2".to_owned()),
                release_track_mbid: None,
                isrcs: Vec::new(),
            },
            ExpectedTrack {
                track_number: 1,
                disc_number: 2,
                duration_seconds: Some(200.0),
                recording_mbid: None,
                title: Some("Song 3".to_owned()),
                release_track_mbid: None,
                isrcs: Vec::new(),
            },
            ExpectedTrack {
                track_number: 2,
                disc_number: 2,
                duration_seconds: Some(200.0),
                recording_mbid: None,
                title: Some("Song 4".to_owned()),
                release_track_mbid: None,
                isrcs: Vec::new(),
            },
        ],
        ..target
    };
    let multi_candidates = rig
        .source
        .search(&multidisc_target)
        .await
        .expect("flattened multi-disc search succeeds");
    assert_eq!(multi_candidates.len(), 1);
    assert_eq!(multi_candidates[0].view.tier, CandidateTier::Recommended);
    assert_eq!(multi_candidates[0].view.tracks_matched, Some(4));
}
