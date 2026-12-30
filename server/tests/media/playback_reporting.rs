//! Playback reporting on the playback store over a migrated database: the
//! start, progress and stop lifecycle, dedup across duplicate
//! reports, presence visibility, and hidden faults. Only the outside
//! services (the now-playing sinks and the media servers) are doubles; a
//! counted play's scrobbles are read as the jobs written with it. Journeys
//! run the whole app on its own database: what a play from each kind of
//! player leaves in history, and a scrobble that outlives a restart.

use droppedneedle_media::playback;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use droppedneedle_auth::Principal;
use droppedneedle_auth::Role;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::jobs::presence::PresenceSession;
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_media::remotes::models::SourceName;
use playback::PlaybackDeps;
use playback::ports::{RemoteReport, RemoteReporters, ReportTrack, ScrobbleSinks, ScrobbleTargets};
use playback::presence::PresenceRegistry;
use playback::report::ScrobbleDedup;
use playback::sessions::{SESSION_TTL_SECS, SessionStore};
use playback::sqlite::PlaybackStore;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::auth::{test_principal, with_test_principal};
use crate::common::compat::{CompatApp, PLAYER, named, rest};
use crate::common::{ScratchDir, TestApp};

const NOW: i64 = 1_790_000_000;

/// Last.fm and ListenBrainz now-playing: records every report and takes it.
#[derive(Default)]
struct FakeSinks {
    now_playing: Mutex<Vec<ReportTrack>>,
}

impl FakeSinks {
    fn now_playing_calls(&self) -> usize {
        self.now_playing.lock().expect("lock").len()
    }
}

impl ScrobbleSinks for FakeSinks {
    fn report_now_playing(
        &self,
        _user_id: &str,
        track: &ReportTrack,
        targets: ScrobbleTargets,
    ) -> ScrobbleTargets {
        self.now_playing.lock().expect("lock").push(track.clone());
        targets
    }
}

/// The user's media servers: records every report.
#[derive(Default)]
struct FakeRemotes {
    calls: Mutex<Vec<(&'static str, SourceName)>>,
}

impl FakeRemotes {
    fn answer(&self, op: &'static str, source: SourceName) {
        self.calls.lock().expect("lock").push((op, source));
    }

    fn calls(&self) -> usize {
        self.calls.lock().expect("lock").len()
    }
}

impl RemoteReporters for FakeRemotes {
    fn report_start(&self, source: SourceName, _report: &RemoteReport) {
        self.answer("start", source);
    }

    fn report_progress(&self, source: SourceName, _report: &RemoteReport) {
        self.answer("progress", source);
    }

    fn report_stop(&self, source: SourceName, _report: &RemoteReport) {
        self.answer("stop", source);
    }
}

/// The listeners the rig knows, one library track ("Roads", four minutes,
/// with a recording and a matched release group), and the first listener
/// forwarding to both scrobble services.
const SEED: &str = "\
    INSERT INTO auth_users (id, display_name, created_at) VALUES \
     ('user-1', 'Listener One', 0), ('user-hidden', 'Hidden', 0), \
     ('user-offline', 'Offline', 0), ('user-broken', 'Broken', 0); \
    INSERT INTO user_listening_prefs (user_id, scrobble_to_lastfm, scrobble_to_listenbrainz, \
     navidrome_handles_external_scrobbles, updated_at) VALUES ('user-1', 1, 1, 0, 0); \
    INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
     VALUES ('artist-1', 'Portishead', 'portishead', 'group', 0, 0); \
    INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
     album_artist_id, grouping_source, created_at, updated_at) \
     VALUES ('album-1', 'root-1', 'portishead/dummy', 'Dummy', 'dummy', 'artist-1', \
     'manual', 0, 0); \
    INSERT INTO local_album_external_identities \
     (local_album_id, release_group_mbid, decision_source, selected_at) \
     VALUES ('album-1', 'rg-mbid-1', 'manual', 1); \
    INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
     path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
     artist_name, album_title, album_title_folded, embedded_recording_mbid, file_format, \
     duration_seconds, ingest_source, imported_at, membership_source) \
     VALUES ('track-1', 'album-1', 'root-1', '/music/roads.flac', 'roads.flac', 'hash-1', \
     1024, 0, 'rev-1', 'Roads', 'roads', 'Portishead', 'Dummy', 'dummy', \
     'recording-mbid-1', 'flac', 240.0, 'seed', 0, 'manual');";

struct Rig {
    deps: PlaybackDeps,
    clock: ManualClock,
    sinks: Arc<FakeSinks>,
    remotes: Arc<FakeRemotes>,
    crypto: Arc<droppedneedle_kernel::runtime_config::Crypto>,
    db: droppedneedle_kernel::db::Db,
    scratch: ScratchDir,
    events: droppedneedle_kernel::events::EventHub,
}

/// The Last.fm switch over settings in `scratch` with Last.fm on and no
/// instance key pair.
fn lastfm_on(scratch: &ScratchDir) -> droppedneedle_auth::users::stores::LastFmSwitch {
    let settings = crate::common::config_store(&scratch.join("settings"));
    settings
        .save_secret_blocking(
            droppedneedle_kernel::runtime_config::secret_sections::LastFmSettings {
                enabled: true,
                ..Default::default()
            },
        )
        .expect("Last.fm settings save");
    droppedneedle_auth::users::stores::LastFmSwitch::new(settings.live())
}

fn rig() -> Rig {
    let scratch = ScratchDir::new("playback-rig");
    let path = scratch.join("app.db");
    crate::common::migrated_db(&path);
    rusqlite::Connection::open(&path)
        .expect("seed connection")
        .execute_batch(SEED)
        .expect("the rig is seeded");
    let clock = ManualClock::at(NOW * 1000);
    let crypto = Arc::new(
        droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[7u8; 32]).expect("test key"),
    );
    let db = droppedneedle_kernel::db::Db::open_for_tests(&path).expect("database opens");
    let store = Arc::new(PlaybackStore::new(
        db.clone(),
        Arc::new(droppedneedle_kernel::ids::UuidGenerator),
        droppedneedle_media::playback::listening::ListeningStore::new(
            db.clone(),
            crypto.clone(),
            Arc::new(clock.clone()),
        ),
        droppedneedle_kernel::jobs::queue::JobQueue::new(db.clone(), Arc::new(clock.clone())),
    ));
    let sinks = Arc::new(FakeSinks::default());
    let remotes = Arc::new(FakeRemotes::default());
    let events = droppedneedle_kernel::events::EventHub::new();
    let deps = PlaybackDeps {
        store,
        sinks: sinks.clone(),
        lastfm_switch: lastfm_on(&scratch),
        remotes: remotes.clone(),
        sessions: SessionStore::new(),
        presence: PresenceRegistry::new(events.clone(), Arc::new(clock.clone())),
        dedup: ScrobbleDedup::new(),
        clock: Arc::new(clock.clone()),
        events: Arc::new(playback::ports::NoPlayEvents),
    };
    let rig = Rig {
        deps,
        clock,
        sinks,
        remotes,
        crypto,
        db,
        scratch,
        events,
    };
    rig.link_listenbrainz("user-1", "lb-token");
    rig.link_lastfm("user-1");
    rig
}

impl Rig {
    fn sql(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.scratch.join("app.db")).expect("database opens")
    }

    /// Plays waiting to be scrobbled, to any service.
    fn scrobbles(&self) -> i64 {
        self.sql()
            .query_row(
                "SELECT COUNT(DISTINCT idempotency_key) FROM durable_jobs \
                 WHERE kind LIKE 'scrobble.%'",
                [],
                |row| row.get(0),
            )
            .expect("scrobble jobs count")
    }

    /// Plays recorded so far, for every listener.
    fn plays(&self) -> i64 {
        self.sql()
            .query_row("SELECT COUNT(*) FROM library_play_history", [], |row| {
                row.get(0)
            })
            .expect("plays count")
    }

    /// Save the listener's forwarding toggles.
    fn set_scrobble(&self, user_id: &str, lastfm: bool, listenbrainz: bool, navidrome: bool) {
        self.sql()
            .execute(
                "INSERT INTO user_listening_prefs (user_id, scrobble_to_lastfm, \
                 scrobble_to_listenbrainz, navidrome_handles_external_scrobbles, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, 0) ON CONFLICT (user_id) DO UPDATE SET \
                 scrobble_to_lastfm = ?2, scrobble_to_listenbrainz = ?3, \
                 navidrome_handles_external_scrobbles = ?4",
                rusqlite::params![user_id, lastfm, listenbrainz, navidrome],
            )
            .expect("prefs saved");
    }

    /// Save the listener's presence visibility.
    fn set_visibility(&self, user_id: &str, visibility: &str) {
        self.sql()
            .execute(
                "INSERT INTO user_listening_prefs (user_id, now_playing_visibility, updated_at) \
                 VALUES (?1, ?2, 0) ON CONFLICT (user_id) DO UPDATE SET \
                 now_playing_visibility = ?2",
                [user_id, visibility],
            )
            .expect("visibility saved");
    }

    /// Store a visibility that does not read as text (its bytes are not
    /// UTF-8, past the column's CHECK), so the listener's visibility read
    /// fails.
    fn break_visibility(&self, user_id: &str) {
        let sql = self.sql();
        sql.execute_batch("PRAGMA ignore_check_constraints = ON")
            .expect("checks off");
        sql.execute(
            "INSERT INTO user_listening_prefs (user_id, now_playing_visibility, updated_at) \
             VALUES (?1, CAST(X'FF' AS TEXT), 0)",
            [user_id],
        )
        .expect("broken visibility stored");
    }

    /// Link ListenBrainz for the listener with `token`, sealed the way the
    /// link store seals it.
    fn link_listenbrainz(&self, user_id: &str, token: &str) {
        let sealed = self
            .crypto
            .encrypt(&json!({"user_token": token, "username": "listener"}).to_string())
            .expect("link seals");
        self.link(user_id, "listenbrainz", &sealed);
    }

    /// Link Last.fm for the listener with their own key pair, each secret
    /// sealed on its own as the Last.fm link flow stores them.
    fn link_lastfm(&self, user_id: &str) {
        let seal = |value: &str| self.crypto.encrypt(value).expect("secret seals");
        let document = json!({
            "configured": true,
            "api_key": seal("lfm-key"),
            "shared_secret": seal("lfm-secret"),
            "username": "listener",
            "session_key": seal("lfm-session"),
        });
        self.link(user_id, "lastfm", &document.to_string());
    }

    /// Link `service` for the listener, with `data` as the stored document.
    fn link(&self, user_id: &str, service: &str, data: &str) {
        self.sql()
            .execute(
                "INSERT INTO user_connections (user_id, service, connection_data, enabled, \
                 created_at, updated_at) VALUES (?1, ?2, ?3, 1, 0, 0)",
                [user_id, service, data],
            )
            .expect("link stored");
    }
}

fn principal(user_id: &str) -> Principal {
    test_principal(user_id, Role::User, "sess-test", SessionKind::Standard)
}

fn app(rig: &Rig, user: Option<&str>) -> Router {
    let router = playback::routes()
        .with_state(rig.deps.clone())
        .into_router();
    match user {
        Some(id) => with_test_principal(router, principal(id)),
        None => router,
    }
}

async fn call(
    app: Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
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
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json, headers)
}

fn error_code(body: &Value) -> &str {
    body.pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("<no-code>")
}

async fn start(rig: &Rig, user: &str, track: &str, source: &str) -> (StatusCode, Value) {
    let (status, body, _) = call(
        app(rig, Some(user)),
        "POST",
        "/api/v3/playback/start",
        Some(json!({"track_id": track, "source": source, "device": "web"})),
    )
    .await;
    (status, body)
}

async fn progress(
    rig: &Rig,
    user: &str,
    track: &str,
    position_ms: Option<i64>,
    is_paused: bool,
) -> (StatusCode, Value) {
    let (status, body, _) = call(
        app(rig, Some(user)),
        "POST",
        "/api/v3/playback/progress",
        Some(json!({
            "track_id": track,
            "source": "local",
            "device": "web",
            "position_ms": position_ms,
            "is_paused": is_paused,
        })),
    )
    .await;
    (status, body)
}

async fn stop(
    rig: &Rig,
    user: &str,
    track: &str,
    source: &str,
    position_ms: Option<i64>,
) -> (StatusCode, Value) {
    let (status, body, _) = call(
        app(rig, Some(user)),
        "POST",
        "/api/v3/playback/stop",
        Some(json!({
            "track_id": track,
            "source": source,
            "device": "web",
            "position_ms": position_ms,
        })),
    )
    .await;
    (status, body)
}

async fn snapshot(rig: &Rig, user: &str) -> Value {
    let (_, body, _) = call(app(rig, Some(user)), "GET", "/api/v3/now-playing", None).await;
    body
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// A web session's play is counted once, never lost or doubled:
/// - start, progress and a stop past the threshold count it (one play, one
///   scrobble, presence cleared, the session gone after its lifetime);
/// - a stop below the threshold counts nothing but still clears presence;
/// - a second stop of the same session counts nothing more;
/// - a rewind after a stop opens a fresh session that counts again.
#[tokio::test]
async fn a_web_session_counts_its_play_once() {
    {
        let rig = rig();
        let (status, body) = start(&rig, "user-1", "track-1", "local").await;
        assert_eq!(status, StatusCode::OK, "counted");
        assert_eq!(body["accepted"], true, "counted");
        assert_eq!(body["session"], "user-1:web:track-1", "counted");

        let (status, _) = progress(&rig, "user-1", "track-1", Some(120_000), false).await;
        assert_eq!(status, StatusCode::OK, "counted");

        let (status, body) = stop(&rig, "user-1", "track-1", "local", Some(230_000)).await;
        assert_eq!(status, StatusCode::OK, "counted");
        assert_eq!(body["accepted"], true, "counted");
        assert_eq!(body["scrobbled"], true, "counted");

        assert_eq!(rig.plays(), 1, "counted");
        assert_eq!(rig.scrobbles(), 1, "counted");
        assert_eq!(rig.sinks.now_playing_calls(), 1, "counted");
        assert_eq!(rig.remotes.calls(), 0, "counted");
        assert_eq!(
            snapshot(&rig, "user-1").await["sessions"]
                .as_array()
                .unwrap()
                .len(),
            0,
            "counted"
        );
        assert_eq!(rig.deps.sessions.len(NOW), 1, "counted");
        rig.clock.advance((SESSION_TTL_SECS + 1) * 1000);
        assert_eq!(
            rig.deps.sessions.len(rig.clock.now_unix()),
            0,
            "counted: the session expires"
        );
    }
    {
        let rig = rig();
        start(&rig, "user-1", "track-1", "local").await;
        let (status, body) = stop(&rig, "user-1", "track-1", "local", Some(100_000)).await;
        assert_eq!(status, StatusCode::OK, "below the threshold");
        assert_eq!(body["scrobbled"], false, "below the threshold");
        assert_eq!(rig.plays(), 0, "below the threshold");
        assert_eq!(rig.scrobbles(), 0, "below the threshold");
        assert_eq!(
            snapshot(&rig, "user-1").await["sessions"]
                .as_array()
                .unwrap()
                .len(),
            0,
            "below the threshold: presence clears"
        );
    }
    {
        let rig = rig();
        start(&rig, "user-1", "track-1", "local").await;
        let (_, first) = stop(&rig, "user-1", "track-1", "local", Some(230_000)).await;
        assert_eq!(first["scrobbled"], true, "stopped twice");
        let (_, second) = stop(&rig, "user-1", "track-1", "local", Some(235_000)).await;
        assert_eq!(second["scrobbled"], false, "stopped twice");
        assert_eq!(rig.plays(), 1, "stopped twice");
    }
    {
        let rig = rig();
        start(&rig, "user-1", "track-1", "local").await;
        let (_, first) = stop(&rig, "user-1", "track-1", "local", Some(230_000)).await;
        assert_eq!(first["scrobbled"], true, "rewound");
        rig.clock.advance(300 * 1000);
        progress(&rig, "user-1", "track-1", Some(10_000), false).await;
        let (_, second) = stop(&rig, "user-1", "track-1", "local", Some(230_000)).await;
        assert_eq!(second["scrobbled"], true, "rewound: the replay counts");
        assert_eq!(rig.plays(), 2, "rewound");
    }
}

/// A session that stops while another write holds the lane still records
/// its play, once: the play waits its turn and a repeated stop does not
/// count it again.
#[tokio::test]
async fn a_play_waits_out_a_held_lane_and_lands_once() {
    let rig = rig();
    let (status, _) = start(&rig, "user-1", "track-1", "local").await;
    assert_eq!(status, StatusCode::OK);
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let holder_db = rig.db.clone();
    let observe_db = rig.db.clone();
    let holder = std::thread::spawn(move || {
        holder_db.write_blocking(
            droppedneedle_kernel::db::Lane::Background,
            "brief-hold",
            |_tx| {
                held_tx.send(()).expect("the test waits");
                assert!(
                    observe_db.wait_queued_writes(1, crate::common::PATIENCE),
                    "the stop write queues behind the held lane"
                );
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
    });
    held_rx.recv().expect("the lane is held");
    for _ in 0..2 {
        let (status, body) = stop(&rig, "user-1", "track-1", "local", Some(230_000)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    holder
        .join()
        .expect("the holder ends")
        .expect("the hold commits");
    assert_eq!(rig.plays(), 1);
    assert_eq!(rig.scrobbles(), 1);
}

// ---------------------------------------------------------------------------
// Native submit
// ---------------------------------------------------------------------------

/// A play counts once and forwards once:
/// - a repeated submit counts one play and one scrobble;
/// - with Navidrome handling outside scrobbles, the play is recorded and
///   nothing is forwarded a second time.
#[tokio::test]
async fn submits_count_once_and_forward_once() {
    {
        let rig = rig();
        let body = json!({
            "track_name": "Roads",
            "artist_name": "Portishead",
            "timestamp": NOW,
            "album_name": "Dummy",
            "duration_ms": 240_000,
        });
        for _ in 0..2 {
            let (status, answer, _) = call(
                app(&rig, Some("user-1")),
                "POST",
                "/api/v3/scrobble/submit",
                Some(body.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "repeated submit");
            assert_eq!(answer["accepted"], true, "repeated submit");
        }
        assert_eq!(rig.plays(), 1, "repeated submit");
        assert_eq!(rig.scrobbles(), 1, "repeated submit");
    }
    {
        let rig = rig();
        rig.set_scrobble("user-1", true, true, true);
        let (status, answer, _) = call(
            app(&rig, Some("user-1")),
            "POST",
            "/api/v3/scrobble/submit",
            Some(json!({
                "track_name": "Roads",
                "artist_name": "Portishead",
                "timestamp": NOW,
                "duration_ms": 240_000,
                "source": "Navidrome",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "navidrome delegation");
        assert_eq!(answer["accepted"], true, "navidrome delegation");
        assert_eq!(rig.plays(), 1, "navidrome delegation");
        assert_eq!(rig.scrobbles(), 0, "navidrome delegation");
    }
}

// ---------------------------------------------------------------------------
// Presence
// ---------------------------------------------------------------------------

/// A listener's visibility holds in every now-playing list: in the native
/// feed a `track_hidden` listener (or one whose visibility does not read)
/// is redacted and an offline one is left out, and the Subsonic list
/// serves only full sessions, so a `track_hidden` listener stays out of it.
#[tokio::test]
async fn presence_visibility_redacts_and_omits() {
    {
        let rig = rig();
        rig.set_visibility("user-hidden", "track_hidden");
        rig.set_visibility("user-offline", "offline");
        rig.break_visibility("user-broken");
        for user in ["user-hidden", "user-offline", "user-broken"] {
            let (status, answer, _) = call(
                app(&rig, Some(user)),
                "POST",
                "/api/v3/now-playing",
                Some(json!({
                    "track_name": "Roads",
                    "artist_name": "Portishead",
                    "progress_ms": 10_000,
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "native: {user}");
            assert_eq!(answer["now_ms"], rig.clock.now_ms(), "native: {user}");
        }
        let body = snapshot(&rig, "user-1").await;
        let sessions = body["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2, "native: {body}");
        for entry in sessions {
            assert_eq!(entry["track_name"], "", "native: {entry}");
            assert_eq!(entry["artist_name"], "", "native: {entry}");
            assert_eq!(entry["redacted"], true, "native: {entry}");
            assert_eq!(entry["progress_ms"], 10_000, "native: {entry}");
        }
        assert!(
            sessions
                .iter()
                .all(|entry| entry["id"] != "user-offline:web"),
            "native: the offline listener is left out"
        );
    }
    {
        let rig = rig();
        rig.set_visibility("user-hidden", "track_hidden");
        start(&rig, "user-1", "track-1", "local").await;
        start(&rig, "user-hidden", "track-1", "local").await;
        let served = rig.deps.presence.compat_now_playing();
        assert_eq!(served.len(), 1, "subsonic");
        assert_eq!(served[0].file_id, "track-1", "subsonic");
        assert_eq!(served[0].user_id.as_deref(), Some("user-1"), "subsonic");
        assert_eq!(served[0].entry.track_name, "Roads", "subsonic");
    }
}

/// Covers on now-playing presence are kept only from addresses viewers'
/// browsers may load: DroppedNeedle's own image routes, a base path cut
/// off, and https on known art hosts. Anything else never reaches the list,
/// and a polled upstream session is held to the same rule.
#[tokio::test]
async fn now_playing_heartbeat_covers_only_from_known_addresses() {
    let mbid = "8a7b6c5d-1234-4abc-9def-0123456789ab";
    let rig = rig();

    for cover in [
        "https://tracker.example/pixel.png",
        "/api/v3/auth/logout",
        "javascript:alert(1)",
    ] {
        let (status, _, _) = call(
            app(&rig, Some("user-1")),
            "POST",
            "/api/v3/now-playing",
            Some(json!({
                "track_name": "Roads",
                "artist_name": "Portishead",
                "cover_url": cover,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cover}");

        let body = snapshot(&rig, "user-hidden").await;
        let sessions = body["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1, "{cover}");
        assert_eq!(sessions[0]["cover_url"], "", "{cover}");
        assert_eq!(sessions[0]["track_name"], "Roads", "{cover}");
        assert_eq!(sessions[0]["artist_name"], "Portishead", "{cover}");
    }

    for (device, cover, kept) in [
        (
            "apath",
            format!("/music/api/v3/covers/release-group/{mbid}?size=250"),
            format!("/api/v3/covers/release-group/{mbid}?size=250"),
        ),
        (
            "local",
            "/api/v3/library/albums/album-1/artwork?size=500".to_owned(),
            "/api/v3/library/albums/album-1/artwork?size=500".to_owned(),
        ),
        (
            "youtube",
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".to_owned(),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".to_owned(),
        ),
    ] {
        let (status, _, _) = call(
            app(&rig, Some("user-1")),
            "POST",
            "/api/v3/now-playing",
            Some(json!({
                "track_name": "Roads",
                "artist_name": "Portishead",
                "cover_url": cover,
                "device": device,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cover}");
        let body = snapshot(&rig, "user-hidden").await;
        let session = body["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == format!("user-1:{device}"))
            .unwrap_or_else(|| panic!("{device} is listed"));
        assert_eq!(session["cover_url"], json!(kept), "{cover}");
    }

    let external = |key: &str, cover: &str| PresenceSession {
        cover_url: cover.to_owned(),
        ..polled(key, 10_000)
    };
    rig.deps.presence.reconcile_source(
        "jellyfin",
        vec![
            external("jellyfin:bad", "https://tracker.example/pixel.png"),
            external(
                "jellyfin:good",
                "/api/v3/remotes/jellyfin/images/al-1?tag=t1",
            ),
        ],
    );
    let body = snapshot(&rig, "user-hidden").await;
    let sessions = body["sessions"].as_array().unwrap();
    let cover = |id: &str| {
        sessions
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap_or_else(|| panic!("{id} is listed"))["cover_url"]
            .clone()
    };
    assert_eq!(cover("jellyfin:bad"), "", "an upstream tracker address");
    assert_eq!(
        cover("jellyfin:good"),
        "/api/v3/remotes/jellyfin/images/al-1?tag=t1",
        "an upstream own route"
    );
}

/// One session polled from an upstream server.
fn polled(key: &str, progress_ms: i64) -> PresenceSession {
    PresenceSession {
        key: key.to_owned(),
        user_name: "Upstream".to_owned(),
        device_name: "Jellyfin".to_owned(),
        track_name: "Roads".to_owned(),
        artist_name: "Portishead".to_owned(),
        album_name: Some("Dummy".to_owned()),
        cover_url: String::new(),
        is_paused: false,
        progress_ms,
        duration_ms: 240_000,
    }
}

/// Everyone gets the now-playing list when it changes for them, not on
/// every heartbeat:
/// - twenty people starting within a second are one list;
/// - heartbeats of a song playing on, and a media server repeating an old
///   position, send nothing; the list goes again 8 s after the last one,
///   with every position run on to then;
/// - a privacy choice goes out at once, even while other changes gather;
/// - nothing goes out while nobody plays, but any seek does.
#[tokio::test(start_paused = true)]
async fn the_now_playing_list_goes_out_when_it_changes() {
    let rig = rig();
    let presence = &rig.deps.presence;
    let mut events = rig.events.subscribe("user-1");
    tokio::spawn(
        presence
            .clone()
            .run(rig.deps.sessions.clone(), Default::default()),
    );
    let mut next_list = async || {
        let asked = tokio::time::Instant::now();
        let wait = tokio::time::timeout(Duration::from_secs(600), events.next());
        let frame = wait.await.ok()?.expect("the hub stays open");
        let list: Value = serde_json::from_str(frame.data()).expect("the event carries json");
        Some((asked.elapsed().as_secs(), list["sessions"].clone()))
    };
    let users: Vec<String> = (1..=20).map(|n| format!("user-{n}")).collect();
    let beat = |user: &str, track: &str, is_paused: bool, progress_ms: i64| {
        let report = playback::models::NowPlayingHeartbeat {
            track_name: track.to_owned(),
            artist_name: "Portishead".to_owned(),
            album_name: None,
            cover_url: String::new(),
            source: "local".to_owned(),
            device: "web".to_owned(),
            is_paused,
            progress_ms: Some(progress_ms),
            duration_ms: Some(240_000),
        };
        playback::presence::heartbeat(&rig.deps, user, &report);
    };
    let pass = async |seconds: u64| {
        rig.clock.advance(seconds as i64 * 1_000);
        tokio::time::advance(Duration::from_secs(seconds)).await;
    };
    let row = |list: &Value, id: &str| {
        let rows = list.as_array().expect("sessions");
        let row = rows.iter().find(|row| row["id"] == id);
        row.unwrap_or_else(|| panic!("{id} is listed: {list}"))
            .clone()
    };
    tokio::task::yield_now().await;

    for user in &users {
        beat(user, "Roads", false, 10_000);
        tokio::time::advance(Duration::from_millis(40)).await;
    }
    presence.reconcile_source("jellyfin", vec![polled("jellyfin:1", 0)]);
    let (_, list) = next_list().await.expect("the burst is sent");
    assert_eq!(list.as_array().unwrap().len(), 21, "one list for the burst");

    pass(5).await;
    for user in &users {
        beat(user, "Roads", false, 15_400);
    }
    presence.reconcile_source("jellyfin", vec![polled("jellyfin:1", 0)]);
    // The clock the positions are read by is moved to when the list is due.
    rig.clock.advance(3_000);
    let (waited, list) = next_list().await.expect("the list is refreshed");
    assert_eq!(waited, 3, "8 s after the last list, and not before");
    assert_eq!(row(&list, "user-1:web")["progress_ms"], 18_400);
    assert_eq!(row(&list, "jellyfin:1")["progress_ms"], 8_000);

    beat("user-2", "Mysterons", false, 0);
    presence.set_visibility("user-1", "track_hidden");
    let (waited, list) = next_list().await.expect("the choice is sent");
    assert_eq!(waited, 0, "a privacy choice never waits");
    assert_eq!(row(&list, "user-1:web")["track_name"], "");
    assert_eq!(row(&list, "user-2:web")["track_name"], "Mysterons");

    for user in &users {
        beat(user, "Roads", true, 20_000);
    }
    presence.reconcile_source("jellyfin", vec![]);
    let (_, list) = next_list().await.expect("the pauses are sent");
    assert_eq!(row(&list, "user-1:web")["is_paused"], true);
    assert_eq!(next_list().await, None, "nobody plays");
    beat("user-1", "Roads", true, 22_000);
    let (_, list) = next_list().await.expect("a paused seek is sent");
    assert_eq!(row(&list, "user-1:web")["progress_ms"], 22_000);
}

// ---------------------------------------------------------------------------
// Scrobble forwarding
// ---------------------------------------------------------------------------

/// The recording the scrobbled play names.
const RECORDING: &str = "98255a8c-017a-4bc7-8dd6-1fa36124572b";
/// The ListenBrainz scrobble job kind.
const LISTENBRAINZ_JOBS: droppedneedle_kernel::jobs::queue::JobKind =
    droppedneedle_kernel::jobs::queue::JobKind::new("scrobble.listenbrainz");

/// One scripted ListenBrainz answer.
struct LbAnswer {
    status: u16,
    kind: &'static str,
    body: &'static str,
}

impl LbAnswer {
    fn new(status: u16, body: &'static str) -> Self {
        Self {
            status,
            kind: "application/json",
            body,
        }
    }

    /// The page ListenBrainz at times answers with in place of JSON.
    fn browser_check() -> Self {
        Self {
            status: 200,
            kind: "text/html; charset=utf-8",
            body: "<!doctype html><title>Verifying your browser</title>",
        }
    }
}

/// ListenBrainz on loopback: records every listen with the token that sent
/// it, and answers from that token's script, then 200.
#[derive(Clone, Default)]
struct ListenBrainz {
    scripts: Arc<Mutex<HashMap<String, std::collections::VecDeque<LbAnswer>>>>,
    seen: Arc<Mutex<Vec<(String, Value)>>>,
}

impl ListenBrainz {
    fn script(&self, token: &str, answers: Vec<LbAnswer>) {
        self.scripts
            .lock()
            .expect("lock")
            .insert(token.to_owned(), answers.into());
    }

    fn seen(&self) -> Vec<(String, Value)> {
        self.seen.lock().expect("lock").clone()
    }

    /// Serve it, and the outside world with ListenBrainz at it.
    async fn outbound(&self) -> droppedneedle::bootstrap::Outbound {
        let router = Router::new()
            .route("/1/submit-listens", axum::routing::post(listen))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binds");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        droppedneedle::bootstrap::Outbound {
            listenbrainz: origin,
            ..crate::common::closed_outbound()
        }
    }
}

async fn listen(
    axum::extract::State(lb): axum::extract::State<ListenBrainz>,
    headers: axum::http::HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    let token = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Token "))
        .unwrap_or("")
        .to_owned();
    lb.seen.lock().expect("lock").push((token.clone(), body));
    let answer = lb
        .scripts
        .lock()
        .expect("lock")
        .get_mut(&token)
        .and_then(std::collections::VecDeque::pop_front)
        .unwrap_or_else(|| LbAnswer::new(200, r#"{"status": "ok"}"#));
    axum::response::Response::builder()
        .status(answer.status)
        .header("content-type", answer.kind)
        .body(Body::from(answer.body))
        .expect("answer builds")
}

/// A user forwarding to ListenBrainz with `token`, linked as the link
/// route stores it.
async fn listener(app: &TestApp, name: &str, token: &str) -> crate::common::Login {
    let login = app.login_user(name).await;
    let (crypto, _) =
        droppedneedle_kernel::runtime_config::Crypto::load_or_generate(&app.config.config_dir())
            .expect("the app's key reads");
    let sealed = crypto
        .encrypt(&json!({"user_token": token, "username": name}).to_string())
        .expect("link seals");
    app.seed_with(
        "INSERT INTO user_connections (user_id, service, connection_data, enabled, created_at, \
         updated_at) VALUES (?1, 'listenbrainz', ?2, 1, 0, 0)",
        [&login.user_id, &sealed],
    )
    .await;
    app.seed_with(
        "INSERT INTO user_listening_prefs (user_id, scrobble_to_lastfm, scrobble_to_listenbrainz, \
         navidrome_handles_external_scrobbles, updated_at) VALUES (?1, 0, 1, 0, 0) \
         ON CONFLICT (user_id) DO UPDATE SET scrobble_to_listenbrainz = 1",
        [&login.user_id],
    )
    .await;
    login
}

/// Submit one play of Roads a minute ago; its time and the play's id.
async fn submit_play(app: &TestApp, user: &crate::common::Login) -> (Value, i64, String) {
    let played_at = droppedneedle_kernel::clock::SystemClock.now_unix() - 60;
    let (status, answer) = app
        .call(
            "POST",
            "/api/v3/scrobble/submit",
            &[("authorization", user.authorization.as_str())],
            Some(json!({
                "track_name": "Roads",
                "artist_name": "Portishead",
                "album_name": "Dummy",
                "timestamp": played_at,
                "duration_ms": 240_000,
                "mbid": RECORDING,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let play_id = app
        .db()
        .query_row(
            "SELECT id FROM library_play_history WHERE user_id = ?1",
            [&user.user_id],
            |row| row.get(0),
        )
        .expect("the play is recorded");
    (answer, played_at, play_id)
}

/// The jobs table and its manual clock.
fn job_table(
    app: &TestApp,
) -> (
    droppedneedle_kernel::jobs::queue::JobQueue,
    droppedneedle::bootstrap::jobs::scripted::ScriptedJobs,
) {
    let jobs = &app.state().jobs;
    (
        jobs.queue().clone(),
        jobs.scripted().expect("test hooks are on").clone(),
    )
}

/// Wait for the play's job of `kind` to read as `ok` says.
async fn scrobble_job(
    app: &TestApp,
    queue: &droppedneedle_kernel::jobs::queue::JobQueue,
    kind: droppedneedle_kernel::jobs::queue::JobKind,
    play_id: &str,
    what: &str,
    ok: impl Fn(&droppedneedle_kernel::jobs::queue::JobStatus) -> bool,
) -> droppedneedle_kernel::jobs::queue::JobStatus {
    app.until(what, || async {
        queue
            .latest(kind, play_id)
            .await
            .expect("the jobs table reads")
            .filter(|row| ok(row))
    })
    .await
}

/// A listen ListenBrainz answers with a web page was not taken: it waits in
/// the jobs table through a restart and is sent again, as it is after a
/// success that does not say it was taken. Every send is the same request,
/// and the job is done once ListenBrainz says so.
#[tokio::test]
async fn an_undelivered_scrobble_survives_restart() {
    use droppedneedle_kernel::jobs::queue::State;

    let lb = ListenBrainz::default();
    let unsaid = LbAnswer::new(200, r#"{"code": 200}"#);
    lb.script("lb-token", vec![LbAnswer::browser_check(), unsaid]);
    let app = TestApp::start_hooked_with("scrobble-restart", lb.outbound().await).await;
    let user = listener(&app, "listener", "lb-token").await;

    let (answer, played_at, play_id) = submit_play(&app, &user).await;
    assert_eq!(answer["accepted"], true);
    assert_eq!(answer["services"]["listenbrainz"]["queued"], true);
    let (queue, _) = job_table(&app);
    let waiting = scrobble_job(
        &app,
        &queue,
        LISTENBRAINZ_JOBS,
        &play_id,
        "the listen answered with a page waits",
        |row| row.state == State::Queued && row.attempts == 1,
    )
    .await;
    assert_eq!(waiting.last_error.as_deref(), Some("SERVICE_UNAVAILABLE"));

    let app = app.restart().await;
    let (queue, kit) = job_table(&app);
    kit.clock().set(waiting.not_before_at);
    queue.wake();
    let waiting = scrobble_job(
        &app,
        &queue,
        LISTENBRAINZ_JOBS,
        &play_id,
        "the listen nobody said was taken waits",
        |row| row.state == State::Queued && row.attempts == 2,
    )
    .await;
    kit.clock().set(waiting.not_before_at);
    queue.wake();
    scrobble_job(
        &app,
        &queue,
        LISTENBRAINZ_JOBS,
        &play_id,
        "the listen lands",
        |row| row.state == State::Done,
    )
    .await;

    let seen = lb.seen();
    assert_eq!(seen.len(), 3, "two sends not taken and one that landed");
    assert_eq!(seen[1], seen[0], "every send is the same request");
    assert_eq!(seen[2], seen[0], "every send is the same request");
    let (token, body) = &seen[1];
    assert_eq!(token, "lb-token");
    assert_eq!(body["listen_type"], "single");
    let listen = &body["payload"][0];
    assert_eq!(listen["listened_at"], played_at);
    assert_eq!(listen["track_metadata"]["release_name"], "Dummy");
    assert_eq!(
        listen["track_metadata"]["additional_info"]["recording_mbid"],
        RECORDING
    );
    app.stop().await;
}

/// A Last.fm scrobble whose job meets admin settings that cannot be read
/// waits for them, rather than reading them as "Last.fm off" and dropping
/// the play for good.
#[tokio::test]
async fn an_unreadable_last_fm_section_holds_the_scrobble() {
    use droppedneedle_kernel::jobs::queue::{JobKind, State};

    let app = TestApp::start_hooked_with(
        "scrobble-lastfm-unreadable",
        crate::common::closed_outbound(),
    )
    .await;
    let user = app.login_user("listener").await;
    let (crypto, _) =
        droppedneedle_kernel::runtime_config::Crypto::load_or_generate(&app.config.config_dir())
            .expect("the app's key reads");
    let seal = |value: &str| crypto.encrypt(value).expect("secret seals");
    let document = json!({
        "configured": true,
        "api_key": seal("lfm-key"),
        "shared_secret": seal("lfm-secret"),
        "username": "listener",
        "session_key": seal("lfm-session"),
    });
    app.seed_with(
        "INSERT INTO user_connections (user_id, service, connection_data, enabled, created_at, \
         updated_at) VALUES (?1, 'lastfm', ?2, 1, 0, 0)",
        [&user.user_id, &document.to_string()],
    )
    .await;
    app.seed_with(
        "INSERT INTO user_listening_prefs (user_id, scrobble_to_lastfm, scrobble_to_listenbrainz, \
         navidrome_handles_external_scrobbles, updated_at) VALUES (?1, 1, 0, 0, 0) \
         ON CONFLICT (user_id) DO UPDATE SET scrobble_to_lastfm = 1",
        [&user.user_id],
    )
    .await;
    let (app, ()) = app
        .while_stopped(|config| {
            rusqlite::Connection::open(&config.library_db_path)
                .expect("database opens")
                .execute(
                    "INSERT INTO config_sections (key, value_json, revision, updated_at) \
                     VALUES ('lastfm_settings', '{\"enabled\": \"yes\"}', 1, 1) \
                     ON CONFLICT (key) DO UPDATE SET value_json = excluded.value_json",
                    [],
                )
                .expect("section stored");
        })
        .await;

    let (_, _, play_id) = submit_play(&app, &user).await;
    let (queue, _) = job_table(&app);
    let held = scrobble_job(
        &app,
        &queue,
        JobKind::new("scrobble.lastfm"),
        &play_id,
        "the scrobble waits for the settings",
        |row| row.state != State::Running && row.attempts == 1,
    )
    .await;
    assert_eq!(
        (held.state, held.last_error.as_deref()),
        (State::Queued, Some("SETTINGS_UNREADABLE"))
    );
    app.stop().await;
}

/// Every form Last.fm on loopback was sent; each is taken as a kept play.
type LastFmForms = Arc<Mutex<Vec<Vec<(String, String)>>>>;

async fn lastfm_scrobble(
    axum::extract::State(forms): axum::extract::State<LastFmForms>,
    body: String,
) -> axum::response::Response {
    let form: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    forms.lock().expect("lock").push(form);
    axum::response::Response::builder()
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#,
        ))
        .expect("answer builds")
}

/// A Last.fm scrobble job sends the stored play as one form signed with
/// the user's shared secret and carrying their session key, and is done
/// once Last.fm keeps it.
#[tokio::test]
async fn a_last_fm_scrobble_is_a_signed_form_with_the_session_key() {
    use droppedneedle_kernel::jobs::queue::{JobKind, State};

    let forms = LastFmForms::default();
    let router = Router::new()
        .route("/2.0/", axum::routing::post(lastfm_scrobble))
        .with_state(forms.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binds");
    let origin = format!("http://{}/2.0/", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let outbound = droppedneedle::bootstrap::Outbound {
        lastfm: origin,
        ..crate::common::closed_outbound()
    };
    let app = TestApp::start_hooked_with("scrobble-lastfm-sent", outbound).await;
    let admin = app.login_admin().await;
    let (status, saved) = app
        .call(
            "PUT",
            "/api/v3/settings/lastfm",
            &[("authorization", admin.as_str())],
            Some(json!({"enabled": true, "api_key": "", "shared_secret": ""})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let user = app.login_user("listener").await;
    let (crypto, _) =
        droppedneedle_kernel::runtime_config::Crypto::load_or_generate(&app.config.config_dir())
            .expect("the app's key reads");
    let seal = |value: &str| crypto.encrypt(value).expect("secret seals");
    let document = json!({
        "configured": true,
        "api_key": seal("lfm-key"),
        "shared_secret": seal("lfm-secret"),
        "username": "listener",
        "session_key": seal("lfm-session"),
    });
    app.seed_with(
        "INSERT INTO user_connections (user_id, service, connection_data, enabled, created_at, \
         updated_at) VALUES (?1, 'lastfm', ?2, 1, 0, 0)",
        [&user.user_id, &document.to_string()],
    )
    .await;
    app.seed_with(
        "INSERT INTO user_listening_prefs (user_id, scrobble_to_lastfm, scrobble_to_listenbrainz, \
         navidrome_handles_external_scrobbles, updated_at) VALUES (?1, 1, 0, 0, 0) \
         ON CONFLICT (user_id) DO UPDATE SET scrobble_to_lastfm = 1",
        [&user.user_id],
    )
    .await;

    let (answer, played_at, play_id) = submit_play(&app, &user).await;
    assert_eq!(answer["services"]["lastfm"]["queued"], true, "{answer}");
    let (queue, _) = job_table(&app);
    scrobble_job(
        &app,
        &queue,
        JobKind::new("scrobble.lastfm"),
        &play_id,
        "the scrobble lands",
        |row| row.state == State::Done,
    )
    .await;

    let sent = forms.lock().expect("lock").clone();
    assert_eq!(sent.len(), 1, "one form: {sent:?}");
    let form: HashMap<&str, &str> = sent[0]
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let timestamp = played_at.to_string();
    for (key, value) in [
        ("method", "track.scrobble"),
        ("api_key", "lfm-key"),
        ("sk", "lfm-session"),
        ("artist", "Portishead"),
        ("track", "Roads"),
        ("album", "Dummy"),
        ("timestamp", timestamp.as_str()),
        ("duration", "240"),
        ("mbid", RECORDING),
    ] {
        assert_eq!(form.get(key).copied(), Some(value), "{key}");
    }
    // Last.fm's signature: every parameter but format and the signature,
    // sorted by name, each name then its value, then the shared secret.
    let mut signed: Vec<_> = sent[0]
        .iter()
        .filter(|(key, _)| key != "format" && key != "api_sig")
        .collect();
    signed.sort();
    let mut text: String = signed
        .iter()
        .map(|(key, value)| format!("{key}{value}"))
        .collect();
    text.push_str("lfm-secret");
    assert_eq!(
        form.get("api_sig").copied(),
        Some(format!("{:x}", md5::compute(text.as_bytes())).as_str())
    );
    app.stop().await;
}

/// Submit one named play a minute ago; returns its play id.
async fn submit_named_play(app: &TestApp, user: &crate::common::Login, track: &str) -> String {
    let played_at = droppedneedle_kernel::clock::SystemClock.now_unix() - 60;
    let (status, answer) = app
        .call(
            "POST",
            "/api/v3/scrobble/submit",
            &[("authorization", user.authorization.as_str())],
            Some(json!({
                "track_name": track,
                "artist_name": "Portishead",
                "album_name": "Dummy",
                "timestamp": played_at,
                "duration_ms": 240_000,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    app.db()
        .query_row(
            "SELECT id FROM library_play_history WHERE user_id = ?1 AND track_name = ?2 \
             ORDER BY rowid DESC LIMIT 1",
            [user.user_id.as_str(), track],
            |row| row.get(0),
        )
        .expect("the play is recorded")
}

/// Read the caller's scrobble health via `GET /api/v3/me/scrobble-status`.
async fn scrobble_status(app: &TestApp, user: &crate::common::Login) -> Value {
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/me/scrobble-status",
            &[("authorization", user.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// `GET /api/v3/me/scrobble-status` requires authentication, isolates callers,
/// reports retrying counts, records successful deliveries, surfaces
/// `session_disconnected` even when nothing is waiting, clears errors on
/// reconnect, and hides pre-disconnect timestamps after disconnect + re-link.
#[tokio::test]
async fn scrobble_status_tracks_listenbrainz_health_and_isolation() {
    use droppedneedle_kernel::jobs::queue::State;

    let lb = ListenBrainz::default();
    lb.script(
        "lb-token",
        vec![
            LbAnswer::new(503, r#"{"code": 503}"#),
            LbAnswer::new(200, r#"{"status": "ok"}"#),
            LbAnswer::new(401, r#"{"code": 401, "error": "Invalid token"}"#),
        ],
    );
    let app = TestApp::start_hooked_with("scrobble-status-lb", lb.outbound().await).await;

    // 1. Unauthenticated caller is refused with 401.
    let (status, _) = app
        .call("GET", "/api/v3/me/scrobble-status", &[], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let ada = listener(&app, "ada", "lb-token").await;
    let bob = app.login_user("bob").await;

    // 2. Newly linked and unlinked callers both start empty.
    let empty = json!({
        "lastfm": { "last_scrobbled_at": null, "waiting": 0, "issue": null },
        "listenbrainz": { "last_scrobbled_at": null, "waiting": 0, "issue": null }
    });
    assert_eq!(scrobble_status(&app, &ada).await, empty);
    assert_eq!(scrobble_status(&app, &bob).await, empty);

    // 3. Transient 503 leaves 1 waiting play with issue = "retrying" for ada only.
    let play1 = submit_named_play(&app, &ada, "Roads").await;
    let (queue, kit) = job_table(&app);
    let waiting = scrobble_job(
        &app,
        &queue,
        LISTENBRAINZ_JOBS,
        &play1,
        "transient failure waits",
        |row| row.state == State::Queued && row.attempts == 1,
    )
    .await;
    assert_eq!(waiting.last_error.as_deref(), Some("SERVICE_UNAVAILABLE"));

    let s = scrobble_status(&app, &ada).await;
    assert_eq!(s["listenbrainz"]["waiting"], 1);
    assert_eq!(s["listenbrainz"]["issue"], "retrying");
    assert_eq!(s["listenbrainz"]["last_scrobbled_at"], Value::Null);
    assert_eq!(scrobble_status(&app, &bob).await, empty);

    // 4. Retry succeeds: waiting drops to 0, issue clears, last_scrobbled_at is set.
    kit.clock().set(waiting.not_before_at);
    queue.wake();
    scrobble_job(
        &app,
        &queue,
        LISTENBRAINZ_JOBS,
        &play1,
        "retry succeeds",
        |row| row.state == State::Done,
    )
    .await;

    let s = scrobble_status(&app, &ada).await;
    assert_eq!(s["listenbrainz"]["waiting"], 0);
    assert_eq!(s["listenbrainz"]["issue"], Value::Null);
    let first_scrobbled_at = s["listenbrainz"]["last_scrobbled_at"]
        .as_i64()
        .expect("last_scrobbled_at set in unix seconds");
    assert_eq!(first_scrobbled_at, waiting.not_before_at.div_euclid(1000));

    // 5. 401 fails the job with CREDENTIAL_REFUSED: issue = "session_disconnected"
    //    even with waiting == 0, while preserving last_scrobbled_at.
    let play2 = submit_named_play(&app, &ada, "Sour Times").await;
    let failed = scrobble_job(
        &app,
        &queue,
        LISTENBRAINZ_JOBS,
        &play2,
        "credential refusal fails",
        |row| row.state == State::Failed,
    )
    .await;
    assert_eq!(failed.last_error.as_deref(), Some("CREDENTIAL_REFUSED"));

    let s = scrobble_status(&app, &ada).await;
    assert_eq!(s["listenbrainz"]["waiting"], 0);
    assert_eq!(s["listenbrainz"]["issue"], "session_disconnected");
    assert_eq!(s["listenbrainz"]["last_scrobbled_at"], first_scrobbled_at);

    // 6. Reconnecting (newer updated_at on user_connections) clears session_disconnected
    //    while keeping last_scrobbled_at.
    let newer_ms = waiting.not_before_at + 10_000;
    app.seed_with(
        "UPDATE user_connections SET updated_at = ?1 \
         WHERE user_id = ?2 AND service = 'listenbrainz'",
        rusqlite::params![newer_ms, &ada.user_id],
    )
    .await;
    let s = scrobble_status(&app, &ada).await;
    assert_eq!(s["listenbrainz"]["issue"], Value::Null);
    assert_eq!(s["listenbrainz"]["last_scrobbled_at"], first_scrobbled_at);

    // 7. Disconnecting + re-linking (newer created_at) hides pre-disconnect last_scrobbled_at.
    let relink_ms = waiting.not_before_at + 20_000;
    app.seed_with(
        "UPDATE user_connections SET created_at = ?1, updated_at = ?1 \
         WHERE user_id = ?2 AND service = 'listenbrainz'",
        rusqlite::params![relink_ms, &ada.user_id],
    )
    .await;
    let s = scrobble_status(&app, &ada).await;
    assert_eq!(s["listenbrainz"]["last_scrobbled_at"], Value::Null);
    assert_eq!(s["listenbrainz"]["issue"], Value::Null);

    // 8. A subsequent successful scrobble clears a prior CREDENTIAL_REFUSED error too.
    app.seed_with(
        "UPDATE media_scrobble_status SET last_error_code = 'CREDENTIAL_REFUSED', \
         last_error_at = ?1 WHERE user_id = ?2 AND service = 'listenbrainz'",
        rusqlite::params![relink_ms + 1_000, &ada.user_id],
    )
    .await;
    assert_eq!(
        scrobble_status(&app, &ada).await["listenbrainz"]["issue"],
        "session_disconnected"
    );
    kit.clock().set(relink_ms + 5_000);
    let play3 = submit_named_play(&app, &ada, "Wandering Star").await;
    scrobble_job(
        &app,
        &queue,
        LISTENBRAINZ_JOBS,
        &play3,
        "success clears error",
        |row| row.state == State::Done,
    )
    .await;
    let s = scrobble_status(&app, &ada).await;
    assert_eq!(s["listenbrainz"]["issue"], Value::Null);
    assert_eq!(
        s["listenbrainz"]["last_scrobbled_at"],
        (relink_ms + 5_000).div_euclid(1000)
    );

    app.stop().await;
}

/// Scripted Last.fm loopback answers for scrobble health tests.
type LastFmScript = Arc<Mutex<std::collections::VecDeque<(u16, &'static str)>>>;

async fn scripted_lastfm_scrobble(
    axum::extract::State(script): axum::extract::State<LastFmScript>,
) -> axum::response::Response {
    let (status, body) = script
        .lock()
        .expect("lock")
        .pop_front()
        .unwrap_or((200, r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#));
    axum::response::Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .expect("answer builds")
}

/// Last.fm scrobble health surfaces `daily_limit`, `server_key_rejected`,
/// and `session_disconnected`, and clears waiting issues once nothing waits.
#[tokio::test]
async fn scrobble_status_tracks_lastfm_daily_limit_and_server_key_rejected() {
    use droppedneedle_kernel::jobs::queue::{JobKind, State};

    const LASTFM_JOBS: JobKind = JobKind::new("scrobble.lastfm");
    const DAILY_LIMIT_BODY: &str = r##"{"scrobbles":{"scrobble":{"ignoredMessage":{"code":"5","#text":"Daily scrobble limit exceeded"}},"@attr":{"accepted":"0","ignored":"1"}}}"##;
    const INVALID_KEY_BODY: &str = r#"{"error":10,"message":"Invalid API key"}"#;
    const ACCEPTED_BODY: &str = r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#;

    let script: LastFmScript = Arc::new(Mutex::new(
        vec![
            (200, DAILY_LIMIT_BODY),
            (403, INVALID_KEY_BODY),
            (200, ACCEPTED_BODY),
        ]
        .into(),
    ));
    let router = Router::new()
        .route("/2.0/", axum::routing::post(scripted_lastfm_scrobble))
        .with_state(script);
    let listener_tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binds");
    let origin = format!("http://{}/2.0/", listener_tcp.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = axum::serve(listener_tcp, router).await;
    });
    let outbound = droppedneedle::bootstrap::Outbound {
        lastfm: origin,
        ..crate::common::closed_outbound()
    };
    let app = TestApp::start_hooked_with("scrobble-status-lfm", outbound).await;
    let admin = app.login_admin().await;
    let (status, saved) = app
        .call(
            "PUT",
            "/api/v3/settings/lastfm",
            &[("authorization", admin.as_str())],
            Some(json!({
                "enabled": true,
                "api_key": "server-key",
                "shared_secret": "server-secret"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    // User relies on the instance API key (no per-user api_key/shared_secret).
    let user = app.login_user("listener").await;
    let (crypto, _) =
        droppedneedle_kernel::runtime_config::Crypto::load_or_generate(&app.config.config_dir())
            .expect("the app's key reads");
    let document = json!({
        "configured": false,
        "username": "listener",
        "session_key": crypto.encrypt("lfm-session").expect("seals"),
    });
    app.seed_with(
        "INSERT INTO user_connections (user_id, service, connection_data, enabled, created_at, \
         updated_at) VALUES (?1, 'lastfm', ?2, 1, 0, 0)",
        [&user.user_id, &document.to_string()],
    )
    .await;
    app.seed_with(
        "INSERT INTO user_listening_prefs (user_id, scrobble_to_lastfm, scrobble_to_listenbrainz, \
         navidrome_handles_external_scrobbles, updated_at) VALUES (?1, 1, 0, 0, 0) \
         ON CONFLICT (user_id) DO UPDATE SET scrobble_to_lastfm = 1",
        [&user.user_id],
    )
    .await;

    let play1 = submit_named_play(&app, &user, "Glory Box").await;
    let (queue, kit) = job_table(&app);

    // 1. Daily limit -> waiting: 1, issue: "daily_limit".
    let step1 = scrobble_job(
        &app,
        &queue,
        LASTFM_JOBS,
        &play1,
        "daily limit waits",
        |row| row.state == State::Queued && row.attempts == 1,
    )
    .await;
    assert_eq!(step1.last_error.as_deref(), Some("DAILY_LIMIT"));
    let s = scrobble_status(&app, &user).await;
    assert_eq!(s["lastfm"]["waiting"], 1);
    assert_eq!(s["lastfm"]["issue"], "daily_limit");

    // 2. Server key rejected (code 10 on instance key) -> waiting: 1, issue: "server_key_rejected".
    kit.clock().set(step1.not_before_at);
    queue.wake();
    let step2 = scrobble_job(
        &app,
        &queue,
        LASTFM_JOBS,
        &play1,
        "server key rejection waits",
        |row| row.state == State::Queued && row.attempts == 2,
    )
    .await;
    assert_eq!(step2.last_error.as_deref(), Some("INSTANCE_KEY_REFUSED"));
    let s = scrobble_status(&app, &user).await;
    assert_eq!(s["lastfm"]["waiting"], 1);
    assert_eq!(s["lastfm"]["issue"], "server_key_rejected");

    // 3. Accepted on retry -> waiting: 0, issue: null, last_scrobbled_at set.
    kit.clock().set(step2.not_before_at);
    queue.wake();
    scrobble_job(
        &app,
        &queue,
        LASTFM_JOBS,
        &play1,
        "lastfm scrobble lands",
        |row| row.state == State::Done,
    )
    .await;
    let s = scrobble_status(&app, &user).await;
    assert_eq!(s["lastfm"]["waiting"], 0);
    assert_eq!(s["lastfm"]["issue"], Value::Null);
    assert_eq!(
        s["lastfm"]["last_scrobbled_at"],
        step2.not_before_at.div_euclid(1000)
    );

    // 4. Waiting-only issues (e.g. DAILY_LIMIT) do not show when waiting == 0.
    app.seed_with(
        "UPDATE media_scrobble_status SET last_error_code = 'DAILY_LIMIT', \
         last_error_at = ?1 WHERE user_id = ?2 AND service = 'lastfm'",
        rusqlite::params![step2.not_before_at + 1_000, &user.user_id],
    )
    .await;
    let s = scrobble_status(&app, &user).await;
    assert_eq!(s["lastfm"]["waiting"], 0);
    assert_eq!(s["lastfm"]["issue"], Value::Null);

    app.stop().await;
}

/// `LastFmLinks::upsert` stamps full millisecond precision, so a Last.fm
/// reconnect or disconnect + re-link within the same wall second clears
/// `session_disconnected` and hides pre-disconnect `last_scrobbled_at`.
#[tokio::test]
async fn scrobble_status_lastfm_same_second_reconnect_and_relink() {
    use droppedneedle_auth::sqlite::{AuthDb, LastFmLinks};
    use droppedneedle_auth::users::models::LastFmConnection;
    use droppedneedle_kernel::db::Lane;
    use droppedneedle_kernel::ids::UuidGenerator;
    use droppedneedle_kernel::jobs::queue::JobQueue;
    use droppedneedle_kernel::runtime_config::Crypto;
    use playback::forwarding::{CREDENTIAL_REFUSED, Service};
    use playback::listening::ListeningStore;
    use playback::models::ScrobbleIssue;

    let scratch = ScratchDir::new("scrobble-status-lfm-ms");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let db = runtime.db().clone();
    db.write(Lane::Foreground, "seed-user", |tx| {
        tx.execute(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1)",
            [],
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .expect("user seeded");

    let clock = Arc::new(ManualClock::at(1_700_000_000_100));
    let crypto = Arc::new(Crypto::from_key_bytes(&[7u8; 32]).expect("crypto"));
    let auth_db = AuthDb::new(&db, clock.clone());
    let lastfm_links = LastFmLinks::new(&auth_db);
    let listening = ListeningStore::new(db.clone(), crypto.clone(), clock.clone());
    let jobs = JobQueue::new(db.clone(), clock.clone());
    let playback = PlaybackStore::new(db.clone(), Arc::new(UuidGenerator), listening.clone(), jobs);

    let make_link = |session: &str| LastFmConnection {
        configured: false,
        api_key_encrypted: None,
        shared_secret_encrypted: None,
        username: Some("ada".to_owned()),
        session_key_encrypted: Some(crypto.encrypt(session).expect("seals")),
    };

    // Initial link at .100s, success at .200s, credential refusal at .300s.
    lastfm_links
        .upsert("u1", make_link("old-session"))
        .await
        .expect("initial upsert");
    clock.set(1_700_000_000_200);
    playback
        .record_scrobble_success("u1", Service::LastFm, clock.now_ms())
        .await;
    clock.set(1_700_000_000_300);
    playback
        .record_scrobble_error("u1", Service::LastFm, CREDENTIAL_REFUSED, clock.now_ms())
        .await;

    let status = listening.scrobble_status("u1").await.expect("status");
    assert_eq!(status.lastfm.last_scrobbled_at, Some(1_700_000_000));
    assert_eq!(
        status.lastfm.issue,
        Some(ScrobbleIssue::SessionDisconnected)
    );

    // Reconnect within the same wall second at .700s: clears issue, keeps last_scrobbled_at.
    clock.set(1_700_000_000_700);
    lastfm_links
        .upsert("u1", make_link("new-session"))
        .await
        .expect("reconnect upsert");
    let status = listening.scrobble_status("u1").await.expect("status");
    assert_eq!(status.lastfm.issue, None);
    assert_eq!(status.lastfm.last_scrobbled_at, Some(1_700_000_000));

    // Disconnect and re-link within the same wall second at .900s: hides old last_scrobbled_at.
    assert!(lastfm_links.delete("u1").await.expect("delete"));
    clock.set(1_700_000_000_900);
    lastfm_links
        .upsert("u1", make_link("fresh-session"))
        .await
        .expect("relink upsert");
    let status = listening.scrobble_status("u1").await.expect("status");
    assert_eq!(status.lastfm.last_scrobbled_at, None);
    assert_eq!(status.lastfm.issue, None);

    runtime.shutdown().await;
}

/// An in-flight scrobble failure stamps `last_error_at` with the attempt start
/// time, so a concurrent reconnect that lands before the 401 returns is not
/// overwritten by a stale `session_disconnected` error.
#[tokio::test]
async fn scrobble_status_in_flight_error_does_not_overwrite_concurrent_reconnect() {
    use droppedneedle_kernel::jobs::queue::State;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct GatedLb {
        in_flight: Arc<Notify>,
        release: Arc<Notify>,
    }

    async fn gated_listen(
        axum::extract::State(gate): axum::extract::State<GatedLb>,
    ) -> axum::response::Response {
        gate.in_flight.notify_one();
        gate.release.notified().await;
        axum::response::Response::builder()
            .status(401)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"code": 401, "error": "Invalid token"}"#))
            .expect("answer builds")
    }

    let gate = GatedLb {
        in_flight: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    };
    let router = Router::new()
        .route("/1/submit-listens", axum::routing::post(gated_listen))
        .with_state(gate.clone());
    let listener_tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binds");
    let origin = format!("http://{}", listener_tcp.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = axum::serve(listener_tcp, router).await;
    });
    let outbound = droppedneedle::bootstrap::Outbound {
        listenbrainz: origin,
        ..crate::common::closed_outbound()
    };
    let app = TestApp::start_hooked_with("scrobble-status-race", outbound).await;
    let ada = listener(&app, "ada", "old-token").await;
    let (queue, kit) = job_table(&app);
    let started_ms = kit.clock().now_ms();

    let play_id = submit_named_play(&app, &ada, "Mysterons").await;
    // Wait until the scrobble courier has captured attempt_started_ms and is
    // blocked awaiting ListenBrainz's 401 response.
    gate.in_flight.notified().await;

    // User reconnects while the old request is in flight, and wall time advances
    // before the stale 401 arrives.
    let reconnected_ms = started_ms + 1_000;
    app.seed_with(
        "UPDATE user_connections SET updated_at = ?1 \
         WHERE user_id = ?2 AND service = 'listenbrainz'",
        rusqlite::params![reconnected_ms, &ada.user_id],
    )
    .await;
    kit.clock().set(started_ms + 2_000);
    gate.release.notify_one();

    let failed = scrobble_job(
        &app,
        &queue,
        LISTENBRAINZ_JOBS,
        &play_id,
        "stale 401 finishes",
        |row| row.state == State::Failed,
    )
    .await;
    assert_eq!(failed.last_error.as_deref(), Some("CREDENTIAL_REFUSED"));

    let last_error_at: i64 = app
        .db()
        .query_row(
            "SELECT last_error_at FROM media_scrobble_status \
             WHERE user_id = ?1 AND service = 'listenbrainz'",
            [&ada.user_id],
            |row| row.get(0),
        )
        .expect("error recorded");
    assert!(
        last_error_at < reconnected_ms,
        "expected last_error_at ({last_error_at}) < reconnected_ms ({reconnected_ms})"
    );
    let s = scrobble_status(&app, &ada).await;
    assert_eq!(s["listenbrainz"]["issue"], Value::Null);

    app.stop().await;
}

// ---------------------------------------------------------------------------
// Reports to the media server a track plays from
// ---------------------------------------------------------------------------

/// Send one session report for a three-minute-twenty track from `source`.
async fn remote_report(
    app: &TestApp,
    user: &crate::common::Login,
    leg: &str,
    source: &str,
    item: &str,
    position_ms: i64,
) -> Value {
    let (status, answer) = app
        .call(
            "POST",
            &format!("/api/v3/playback/{leg}"),
            &[("authorization", user.authorization.as_str())],
            Some(json!({
                "track_id": item,
                "source": source,
                "device": "web",
                "position_ms": position_ms,
                "duration_ms": 200_000,
                "is_paused": false,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{source} {leg}: {answer}");
    answer
}

/// Play `item` from `source`: start, one progress at 12 s, stop at
/// `stop_ms`. The stop's answer.
async fn play_remote(
    app: &TestApp,
    user: &crate::common::Login,
    source: &str,
    item: &str,
    stop_ms: i64,
) -> Value {
    remote_report(app, user, "start", source, item, 0).await;
    remote_report(app, user, "progress", source, item, 12_000).await;
    remote_report(app, user, "stop", source, item, stop_ms).await
}

/// The value of `key` in recorded query pairs.
fn query_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

/// A web-player play of a Jellyfin, a Navidrome and a Plex track reaches
/// that server under the listener's own linked account, as its own apps
/// report: Jellyfin's three session calls, Navidrome's now playing and
/// then the play once half the track was heard, and Plex's timeline with
/// no scrobble. The listener's history holds only the one play the web
/// player submits. A listener with no link of their own reaches no server,
/// even with the admin's shared account configured.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_media_server_play_is_reported_to_its_server_and_counted_once() {
    use droppedneedle_media::remotes::connections::UserLink;
    use droppedneedle_testkit::remotes::{
        JELLYFIN_KEY, NAVIDROME_USER, PLEX_TOKEN, serve_jellyfin, serve_navidrome,
    };

    let jellyfin = serve_jellyfin().await.expect("mock Jellyfin starts");
    let navidrome = serve_navidrome().await.expect("mock Navidrome starts");
    let app = TestApp::start("playback-remote-reports").await;
    let admin = app.login_admin().await;
    let plex = app.plex().await;
    for (section, body) in [
        (
            "jellyfin",
            json!({"jellyfin_url": jellyfin.base_url, "api_key": JELLYFIN_KEY,
                   "user_id": "jf-user-1", "enabled": true}),
        ),
        (
            "navidrome",
            json!({"navidrome_url": navidrome.base_url, "username": NAVIDROME_USER,
                   "password": "shared-pass", "enabled": true}),
        ),
        (
            "plex",
            json!({"plex_url": plex.base_url, "plex_token": PLEX_TOKEN, "enabled": true}),
        ),
    ] {
        let (status, saved) = app
            .call(
                "PUT",
                &format!("/api/v3/settings/{section}"),
                &[("authorization", admin.as_str())],
                Some(body),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{section}: {saved}");
    }
    let user = listener(&app, "listener", "lb-token").await;
    let unlinked = app.login_user("unlinked").await;
    let resolver = app.state().media.remotes.service.resolver();
    for link in [
        UserLink::Jellyfin {
            access_token: JELLYFIN_KEY.to_owned(),
            jellyfin_user_id: "jf-user-1".to_owned(),
            username: "listener".to_owned(),
        },
        UserLink::Navidrome {
            username: NAVIDROME_USER.to_owned(),
            password: "own-pass".to_owned(),
        },
        UserLink::Plex {
            auth_token: "plex-account".to_owned(),
            server_access_token: PLEX_TOKEN.to_owned(),
            plex_user_id: "plex-user-1".to_owned(),
            username: "listener".to_owned(),
        },
    ] {
        resolver
            .save_link(&user.user_id, &link)
            .await
            .expect("link saves");
    }

    for (source, item) in [
        ("jellyfin", "jf-t-1"),
        ("navidrome", "nd-t-1"),
        ("plex", "101"),
    ] {
        let stop = play_remote(&app, &user, source, item, 150_000).await;
        assert_eq!(stop["scrobbled"], false, "{source}: {stop}");
    }
    play_remote(&app, &user, "navidrome", "nd-t-2", 99_000).await;
    // A play resumed at 3:00 of a five-minute track and heard for ten
    // seconds: past half the track by position, but not by what was heard.
    // The stop alone says so: nd-t-4's start never arrived.
    for (leg, item, position_ms, start_position_ms) in [
        ("start", "nd-t-3", 180_000, None),
        ("stop", "nd-t-3", 190_000, Some(180_000)),
        ("stop", "nd-t-4", 190_000, Some(180_000)),
    ] {
        let (status, answer) = app
            .call(
                "POST",
                &format!("/api/v3/playback/{leg}"),
                &[("authorization", user.authorization.as_str())],
                Some(json!({
                    "track_id": item,
                    "source": "navidrome",
                    "position_ms": position_ms,
                    "start_position_ms": start_position_ms,
                    "duration_ms": 300_000,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "resumed {leg}: {answer}");
    }
    for (source, item) in [
        ("jellyfin", "jf-t-9"),
        ("navidrome", "nd-t-9"),
        ("plex", "909"),
    ] {
        play_remote(&app, &unlinked, source, item, 150_000).await;
    }
    // The web player's own submit for the Jellyfin play.
    let (status, submitted) = app
        .call(
            "POST",
            "/api/v3/scrobble/submit",
            &[("authorization", user.authorization.as_str())],
            Some(json!({
                "track_name": "Roads",
                "artist_name": "Portishead",
                "timestamp": droppedneedle_kernel::clock::SystemClock.now_unix() - 60,
                "duration_ms": 200_000,
                "source": "jellyfin",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    // Reports go out one at a time in the order they came, so once this
    // last one is in, every one before it has been delivered or dropped.
    remote_report(&app, &user, "start", "jellyfin", "jf-last", 0).await;
    app.until("the last report reaches Jellyfin", || async {
        let calls = jellyfin.recorder.snapshot().jellyfin_sessions;
        calls
            .iter()
            .any(|(_, body)| body["ItemId"] == "jf-last")
            .then_some(())
    })
    .await;

    let sessions = jellyfin.recorder.snapshot().jellyfin_sessions;
    let sent: Vec<(&str, &Value)> = sessions
        .iter()
        .filter(|(_, body)| body["ItemId"] == "jf-t-1")
        .map(|(path, body)| (path.as_str(), body))
        .collect();
    let paths: Vec<&str> = sent.iter().map(|(path, _)| *path).collect();
    assert_eq!(
        paths,
        [
            "/Sessions/Playing",
            "/Sessions/Playing/Progress",
            "/Sessions/Playing/Stopped"
        ]
    );
    assert_eq!(sent[1].1["PositionTicks"], 120_000_000);
    assert_eq!(sent[1].1["IsPaused"], false);
    assert_eq!(sent[2].1["PositionTicks"], 1_500_000_000);

    let scrobbles: Vec<Vec<(String, String)>> = navidrome
        .recorder
        .snapshot()
        .navidrome_queries
        .into_iter()
        .filter(|(endpoint, _)| endpoint.starts_with("scrobble"))
        .map(|(_, query)| query)
        .collect();
    let by_item = |id: &str| -> Vec<Option<String>> {
        scrobbles
            .iter()
            .filter(|query| query_value(query, "id") == Some(id))
            .map(|query| query_value(query, "submission").map(str::to_owned))
            .collect()
    };
    assert_eq!(
        by_item("nd-t-1"),
        [Some("false".to_owned()), None],
        "now playing, then the play"
    );
    assert_eq!(
        by_item("nd-t-2"),
        [Some("false".to_owned())],
        "a stop below half the track is not a play"
    );
    assert_eq!(
        by_item("nd-t-3"),
        [Some("false".to_owned())],
        "ten seconds heard after a resume is not a play"
    );
    assert_eq!(
        by_item("nd-t-4"),
        Vec::<Option<String>>::new(),
        "nor is it when the start never arrived"
    );
    let counted = scrobbles
        .iter()
        .find(|query| {
            query_value(query, "id") == Some("nd-t-1") && query_value(query, "submission").is_none()
        })
        .expect("the play was sent");
    assert!(query_value(counted, "time").is_some(), "{counted:?}");

    let timeline = plex.recorder.snapshot().plex_playback;
    let reports: Vec<(&str, &str, &str, &str)> = timeline
        .iter()
        .filter(|(_, query)| query_value(query, "ratingKey") == Some("101"))
        .map(|(path, query)| {
            (
                path.as_str(),
                query_value(query, "state").unwrap_or(""),
                query_value(query, "time").unwrap_or(""),
                query_value(query, "duration").unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        reports,
        [
            ("/:/timeline", "playing", "0", "200000"),
            ("/:/timeline", "playing", "12000", "200000"),
            ("/:/timeline", "stopped", "150000", "200000"),
        ]
    );
    assert!(
        timeline.iter().all(|(path, _)| path == "/:/timeline"),
        "no scrobble call: {timeline:?}"
    );

    assert!(
        !sessions.iter().any(|(_, body)| body["ItemId"] == "jf-t-9"),
        "an unlinked listener reaches no Jellyfin"
    );
    assert!(by_item("nd-t-9").is_empty(), "nor Navidrome");
    assert!(
        !timeline
            .iter()
            .any(|(_, query)| query_value(query, "ratingKey") == Some("909")),
        "nor Plex"
    );

    let db = app.db();
    let plays: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_play_history WHERE user_id = ?1",
            [&user.user_id],
            |row| row.get(0),
        )
        .expect("plays count");
    assert_eq!(plays, 1, "only the web player's submit records a play");
    let jobs: i64 = db
        .query_row(
            "SELECT COUNT(DISTINCT idempotency_key) FROM durable_jobs \
             WHERE kind LIKE 'scrobble.%'",
            [],
            |row| row.get(0),
        )
        .expect("scrobble jobs count");
    assert_eq!(jobs, 1, "one scrobble, to the one linked service");
    drop(db);
    app.stop().await;
}

// ---------------------------------------------------------------------------
// Play history on the real database
// ---------------------------------------------------------------------------

/// The ids each of the user's plays of `title` is filed under: track,
/// album, artist. An id that was not stored reads as empty.
fn filed_under(app: &TestApp, user_id: &str, title: &str) -> Vec<(String, String, String)> {
    let db = app.db();
    let mut plays = db
        .prepare(
            "SELECT COALESCE(local_track_id, ''), COALESCE(local_album_id, ''), \
             COALESCE(local_artist_id, '') FROM library_play_history \
             WHERE user_id = ?1 AND track_name = ?2",
        )
        .expect("history query");
    plays
        .query_map([user_id, title], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("history reads")
        .collect::<Result<_, _>>()
        .expect("history rows")
}

/// What the catalog holds for the track `title`: its id, its album and its
/// first credited artist.
fn catalog_ids(app: &TestApp, title: &str) -> (String, String, String) {
    app.db()
        .query_row(
            "SELECT t.id, t.local_album_id, x.local_artist_id FROM local_tracks t \
             JOIN local_track_artists x ON x.local_track_id = t.id AND x.position = 0 \
             WHERE t.title = ?1",
            [title],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("the track is in the catalog")
}

/// The titles a Jellyfin track list answers with.
async fn jellyfin_titles(rig: &CompatApp, query: &str, auth: &[(&str, &str)]) -> Vec<String> {
    let uri = format!("/jellyfin/Items?IncludeItemTypes=Audio&{query}");
    let (status, body) = rig.app.call("GET", &uri, auth, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["Items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["Name"].as_str().expect("name").to_owned())
        .collect()
}

/// A play from a Subsonic app, a Jellyfin app and the web player is each
/// filed under the track, its album and its artist, for the listener
/// alone, and player apps see the web play in its track's play count and
/// the recent albums. An app's now-playing entry carries the cover the web
/// player's entry carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plays_from_every_player_are_filed_under_the_track() {
    const GROUP: &str = "744c0a9e-5a4e-3b0e-8f0f-6a1f1b2c3d4e";
    let rig = CompatApp::start("playback-history").await;
    let app = &rig.app;
    let subsonic = rig.subsonic_auth("symfonium");
    let jellyfin_value = rig.jellyfin_auth();
    let jellyfin = [("X-Emby-Authorization", jellyfin_value.as_str())];
    let (status, signed_in) = app
        .call(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": PLAYER,
                "password": format!("{PLAYER}-password-1234"),
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{signed_in}");
    let web_value = format!("Bearer {}", signed_in["token"].as_str().expect("token"));
    let web = [("authorization", web_value.as_str())];
    let alice: String = app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE username = ?1",
            [PLAYER],
            |row| row.get(0),
        )
        .expect("the player's id");

    let one = catalog_ids(app, "One");
    let airbag = catalog_ids(app, "Airbag");
    let teardrop = catalog_ids(app, "Teardrop");
    // The album of "One" is matched to a release group; the others are not.
    app.seed_with(
        "INSERT INTO local_album_external_identities \
             (local_album_id, release_group_mbid, decision_source, selected_at) \
             VALUES (?1, ?2, 'manual', 1)",
        [one.1.as_str(), GROUP],
    )
    .await;

    // Now playing: the app's entry and the web player's carry one cover.
    let now_playing = rest(
        &format!("scrobble?id=tr-{}&submission=false", one.0),
        &subsonic,
    );
    let (status, body) = app.call("GET", &now_playing, &[], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/playback/start",
            &web,
            Some(json!({"track_id": one.0, "source": "local", "device": "web"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, feed) = app.call("GET", "/api/v3/now-playing", &web, None).await;
    assert_eq!(status, StatusCode::OK, "{feed}");
    let cover = |device: &str| {
        let id = format!("{alice}:{device}");
        named(&feed["sessions"], "id", &id)["cover_url"].clone()
    };
    assert_eq!(
        cover("compat"),
        json!(format!("/api/v3/covers/album/{}?size=500", one.1))
    );
    assert_eq!(cover("compat"), cover("web"));
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/playback/stop",
            &web,
            Some(json!({
                "track_id": one.0,
                "source": "local",
                "device": "web",
                "ignore_scrobble": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // One play from each kind of player, each of another track.
    let scrobble = rest(
        &format!("scrobble?id=tr-{}&submission=true", one.0),
        &subsonic,
    );
    let (status, body) = app.call("GET", &scrobble, &[], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (_, listed) = app
        .call(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=Audio",
            &jellyfin,
            None,
        )
        .await;
    let airbag_item = named(&listed["Items"], "Name", "Airbag")["Id"].clone();
    let (status, _) = app
        .call(
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            &jellyfin,
            Some(json!({ "ItemId": airbag_item })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    for uri in ["/api/v3/playback/start", "/api/v3/playback/stop"] {
        let body = json!({"track_id": teardrop.0, "source": "local", "device": "web"});
        let (status, answer) = app.call("POST", uri, &web, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {answer}");
    }

    for (title, ids) in [("One", &one), ("Airbag", &airbag), ("Teardrop", &teardrop)] {
        let plays = app
            .until(&format!("the play of {title} is in history"), || async {
                Some(filed_under(app, &alice, title)).filter(|plays| !plays.is_empty())
            })
            .await;
        assert_eq!(plays, vec![ids.clone()], "{title}");
    }

    // Jellyfin narrows a track list by the listener's own plays.
    let mut played = jellyfin_titles(&rig, "Filters=IsPlayed", &jellyfin).await;
    played.sort();
    assert_eq!(played, ["Airbag", "One", "Teardrop"]);
    let unplayed = jellyfin_titles(&rig, "IsPlayed=false", &jellyfin).await;
    assert_eq!(unplayed.len(), 3, "{unplayed:?}");
    assert!(!unplayed.iter().any(|title| played.contains(title)));

    // Player apps see the web session's play by the track's library ids:
    // its play count, and its album among the recently played ones.
    let (status, song) = app
        .call(
            "GET",
            &rest(&format!("getSong?id=tr-{}", teardrop.0), &subsonic),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{song}");
    assert_eq!(song["subsonic-response"]["song"]["playCount"], 1, "{song}");
    let (status, recent) = app
        .call(
            "GET",
            &rest("getAlbumList2?type=recent", &subsonic),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{recent}");
    let mut albums: Vec<&str> = recent["subsonic-response"]["albumList2"]["album"]
        .as_array()
        .expect("albums")
        .iter()
        .map(|album| album["id"].as_str().expect("id"))
        .collect();
    albums.sort_unstable();
    let mut played_albums: Vec<String> = [&one, &airbag, &teardrop]
        .iter()
        .map(|ids| format!("al-{}", ids.1))
        .collect();
    played_albums.sort();
    played_albums.dedup();
    assert_eq!(albums, played_albums, "{recent}");

    // Another user has none of these plays.
    let bob = app.login_user("bob").await;
    let (status, created) = app
        .call(
            "POST",
            "/api/v3/me/app-passwords",
            &[("authorization", bob.authorization.as_str())],
            Some(json!({"name": "Journey"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let bob_secret = created["secret"].as_str().expect("secret");
    let bob_value = format!("MediaBrowser Client=\"Journey\", Token=\"{bob_secret}\"");
    let bob_jellyfin = [("X-Emby-Authorization", bob_value.as_str())];
    let bobs = jellyfin_titles(&rig, "Filters=IsPlayed", &bob_jellyfin).await;
    assert!(bobs.is_empty(), "{bobs:?}");
    let bob_subsonic = format!("u=bob&p={bob_secret}&v=1.16.1&c=symfonium&f=json");
    let (status, recent) = app
        .call(
            "GET",
            &rest("getAlbumList2?type=recent", &bob_subsonic),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{recent}");
    let albums = recent["subsonic-response"]["albumList2"]["album"]
        .as_array()
        .map_or(0, Vec::len);
    assert_eq!(albums, 0, "{recent}");
    let (_, song) = app
        .call(
            "GET",
            &rest(&format!("getSong?id=tr-{}", one.0), &bob_subsonic),
            &[],
            None,
        )
        .await;
    let song = &song["subsonic-response"]["song"];
    assert_eq!(song["title"], "One", "{song}");
    assert!(song.get("playCount").is_none(), "{song}");

    rig.stop().await;
}

/// The recording and release group stored with each of the user's plays
/// of `title`.
fn stored_ids(app: &TestApp, user_id: &str, title: &str) -> Vec<(Option<String>, Option<String>)> {
    let db = app.db();
    let mut plays = db
        .prepare(
            "SELECT recording_mbid, release_group_mbid FROM library_play_history \
             WHERE user_id = ?1 AND track_name = ?2",
        )
        .expect("history query");
    plays
        .query_map([user_id, title], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("history reads")
        .collect::<Result<_, _>>()
        .expect("history rows")
}

/// The web player names the library track it played. The play is filed
/// under that track, or under the track an old id continued into, with the
/// track's own recording whatever the body sent. An id the library does
/// not know keeps the play by name with no ids. A track id on a play from
/// another server or from YouTube is refused and nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_player_plays_are_filed_under_the_named_track() {
    const RECORDING: &str = "0a8e8d55-4b83-4f8a-9732-fbb5ded9f344";
    const GROUP: &str = "744c0a9e-5a4e-3b0e-8f0f-6a1f1b2c3d4e";
    const SENT: &str = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
    let rig = CompatApp::start("playback-web-player").await;
    let app = &rig.app;
    let (status, signed_in) = app
        .call(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": PLAYER,
                "password": format!("{PLAYER}-password-1234"),
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{signed_in}");
    let web_value = format!("Bearer {}", signed_in["token"].as_str().expect("token"));
    let web = [("authorization", web_value.as_str())];
    let alice: String = app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE username = ?1",
            [PLAYER],
            |row| row.get(0),
        )
        .expect("the player's id");

    let one = catalog_ids(app, "One");
    let airbag = catalog_ids(app, "Airbag");
    let teardrop = catalog_ids(app, "Teardrop");
    app.seed_with(
        "UPDATE local_tracks SET embedded_recording_mbid = ?2 WHERE id = ?1",
        [one.0.as_str(), RECORDING],
    )
    .await;
    app.seed_with(
        "INSERT INTO local_album_external_identities \
         (local_album_id, release_group_mbid, decision_source, selected_at) \
         VALUES (?1, ?2, 'manual', 1)",
        [one.1.as_str(), GROUP],
    )
    .await;
    // Airbag's file went missing and the track continued into Teardrop.
    app.seed_with(
        "UPDATE local_tracks SET availability = 'missing' WHERE id = ?1",
        [airbag.0.as_str()],
    )
    .await;
    app.seed_with(
        "INSERT INTO local_track_aliases (alias, local_track_id, created_at) VALUES (?1, ?2, 1)",
        [airbag.0.as_str(), teardrop.0.as_str()],
    )
    .await;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    for play in [
        json!({
            "track_name": "One",
            "artist_name": "U2",
            "timestamp": now - 300,
            "track_id": one.0,
            "mbid": SENT,
            "release_group_mbid": SENT,
            "source": "local",
        }),
        json!({
            "track_name": "Ghost",
            "artist_name": "Nobody",
            "timestamp": now - 240,
            "track_id": "no-such-track",
            "mbid": SENT,
            "source": "local",
        }),
        json!({
            "track_name": "Queued Long Ago",
            "artist_name": "Radiohead",
            "timestamp": now - 180,
            "track_id": airbag.0,
        }),
    ] {
        let (status, body) = app
            .call("POST", "/api/v3/scrobble/submit", &web, Some(play))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!(filed_under(app, &alice, "One"), vec![one.clone()]);
    assert_eq!(
        stored_ids(app, &alice, "One"),
        vec![(Some(RECORDING.to_owned()), Some(GROUP.to_owned()))]
    );
    let empty = (String::new(), String::new(), String::new());
    assert_eq!(filed_under(app, &alice, "Ghost"), vec![empty]);
    assert_eq!(stored_ids(app, &alice, "Ghost"), vec![(None, None)]);
    assert_eq!(
        filed_under(app, &alice, "Queued Long Ago"),
        vec![teardrop.clone()]
    );

    for source in ["jellyfin", "YouTube"] {
        let play = json!({
            "track_name": "Refused",
            "artist_name": "U2",
            "timestamp": now - 120,
            "track_id": one.0,
            "source": source,
        });
        let (status, body) = app
            .call("POST", "/api/v3/scrobble/submit", &web, Some(play))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{source}: {body}");
        assert_eq!(error_code(&body), "INVALID_INPUT", "{source}: {body}");
    }
    assert!(filed_under(app, &alice, "Refused").is_empty());

    rig.stop().await;
}

// ---------------------------------------------------------------------------
// Older plays: rows that name no track, album or artist
// ---------------------------------------------------------------------------

/// One play row as an older version stored it: names, and no catalog id.
#[derive(Default)]
struct OldPlay<'a> {
    id: &'a str,
    user: &'a str,
    track: &'a str,
    artist: &'a str,
    album: Option<&'a str>,
    recording: Option<&'a str>,
    group: Option<&'a str>,
    length_ms: Option<i64>,
    source: Option<&'a str>,
    /// Unix milliseconds.
    at: i64,
}

fn store_old_play(db: &rusqlite::Connection, play: &OldPlay<'_>) {
    let (sql, params) = old_play_row(play);
    db.execute(sql, params).expect("the old play is stored");
}

/// The insert that stores `play`, with its parameters.
fn old_play_row<'p>(play: &'p OldPlay<'_>) -> (&'static str, [&'p dyn rusqlite::ToSql; 10]) {
    (
        "INSERT INTO library_play_history (id, user_id, track_name, artist_name, album_name, \
         recording_mbid, release_group_mbid, duration_ms, source, played_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        [
            &play.id,
            &play.user,
            &play.track,
            &play.artist,
            &play.album,
            &play.recording,
            &play.group,
            &play.length_ms,
            &play.source,
            &play.at,
        ],
    )
}

/// The track, album and artist a play row is filed under, empty when not.
fn filed(db: &rusqlite::Connection, play_id: &str) -> (String, String, String) {
    db.query_row(
        "SELECT COALESCE(local_track_id, ''), COALESCE(local_album_id, ''), \
         COALESCE(local_artist_id, '') FROM library_play_history WHERE id = ?1",
        [play_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .expect("the play row is there")
}

/// Plays stored without a track are filed by the next repair after a scan
/// and then count in player apps: by names when they were plays of this
/// library, by recording id when they came through a connected server. A
/// play of the library with a recording id and names the catalog lacks,
/// and a connected server's play with no recording id, stay as they were.
/// Each
/// row stays with its listener, and the report an administrator reads
/// counts every row once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn older_plays_are_filed_and_count_in_player_apps() {
    const ONE: &str = "0a8e8d55-4b83-4f8a-9732-fbb5ded9f344";
    const TEARDROP: &str = "9f9cf187-d6f9-437f-9d98-d59cdbd52757";
    let rig = CompatApp::start("playback-older-plays").await;
    let app = &rig.app;
    let subsonic = rig.subsonic_auth("symfonium");
    let jellyfin_value = rig.jellyfin_auth();
    let jellyfin = [("X-Emby-Authorization", jellyfin_value.as_str())];
    let user_id = |name: &str| -> String {
        app.db()
            .query_row(
                "SELECT id FROM auth_users WHERE username = ?1",
                [name],
                |row| row.get(0),
            )
            .expect("the user's id")
    };
    let alice = user_id(PLAYER);
    app.login_user("bob").await;
    let bob = user_id("bob");

    let one = catalog_ids(app, "One");
    let airbag = catalog_ids(app, "Airbag");
    let teardrop = catalog_ids(app, "Teardrop");
    for (track, recording) in [(&one.0, ONE), (&teardrop.0, TEARDROP)] {
        app.seed_with(
            "INSERT INTO local_track_external_identities \
             (local_track_id, recording_mbid, decision_source, selected_at) \
             VALUES (?1, ?2, 'manual', 1)",
            [track.as_str(), recording],
        )
        .await;
    }
    let airbag_ms: i64 = app
        .db()
        .query_row(
            "SELECT CAST(duration_seconds * 1000 AS INTEGER) FROM local_tracks WHERE id = ?1",
            [airbag.0.as_str()],
            |row| row.get(0),
        )
        .expect("the track has a length");
    let old = [
        // A recording id held by one track, under a title the catalog
        // does not have: the recording files no play of the library.
        OldPlay {
            id: "old-recording",
            user: &alice,
            track: "One (Remastered)",
            artist: "U2",
            recording: Some(ONE),
            source: Some("local"),
            at: 1767261600000,
            ..OldPlay::default()
        },
        // Names and a length, no source.
        OldPlay {
            id: "old-names",
            user: &alice,
            track: "AIRBAG",
            artist: "Radiohead",
            album: Some("OK Computer"),
            length_ms: Some(airbag_ms + 900),
            at: 1767348000000,
            ..OldPlay::default()
        },
        // The same names from a connected server: not a clear match.
        OldPlay {
            id: "old-remote-names",
            user: &alice,
            track: "Airbag",
            artist: "Radiohead",
            album: Some("OK Computer"),
            length_ms: Some(airbag_ms),
            source: Some("jellyfin"),
            at: 1767434400000,
            ..OldPlay::default()
        },
        // A connected server's play of a recording the library holds once.
        OldPlay {
            id: "old-remote-recording",
            user: &alice,
            track: "Teardrop",
            artist: "Massive Attack",
            recording: Some(TEARDROP),
            source: Some("plex"),
            at: 1767520800000,
            ..OldPlay::default()
        },
        // Another listener's play of a track the first also played.
        OldPlay {
            id: "old-other-listener",
            user: &bob,
            track: "One",
            artist: "U2",
            album: Some("Achtung Baby"),
            recording: Some(ONE),
            at: 1767607200000,
            ..OldPlay::default()
        },
    ];
    for play in &old {
        let (sql, params) = old_play_row(play);
        app.seed_with(sql, params).await;
    }

    app.scan_library().await;
    let job: String = app
        .until("the older plays are filed", || async {
            app.db()
                .query_row(
                    "SELECT j.id FROM library_operation_jobs j \
                     JOIN library_repair_snapshots s ON s.job_id = j.id \
                     WHERE s.purpose = 'play_history_filing' \
                     AND j.state = 'succeeded'",
                    [],
                    |row| row.get(0),
                )
                .ok()
        })
        .await;

    let db = app.db();
    assert_eq!(filed(&db, "old-names"), airbag);
    assert_eq!(filed(&db, "old-remote-recording"), teardrop);
    assert_eq!(filed(&db, "old-other-listener"), one);
    let empty = (String::new(), String::new(), String::new());
    assert_eq!(filed(&db, "old-remote-names"), empty);
    assert_eq!(filed(&db, "old-recording"), empty);
    let untouched: Vec<(String, String, String)> = db
        .prepare(
            "SELECT id, user_id, track_name || '|' || played_at FROM library_play_history \
             ORDER BY id",
        )
        .expect("history query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("history reads")
        .collect::<Result<_, _>>()
        .expect("history rows");
    let stored: Vec<(String, String, String)> = {
        let mut rows: Vec<_> = old
            .iter()
            .map(|play| {
                (
                    play.id.to_owned(),
                    play.user.to_owned(),
                    format!("{}|{}", play.track, play.at),
                )
            })
            .collect();
        rows.sort();
        rows
    };
    assert_eq!(untouched, stored, "no row is added, renamed or moved");
    drop(db);

    // An album whose only plays are older rows is in the app lists.
    let (status, recent) = app
        .call(
            "GET",
            &rest("getAlbumList2?type=recent", &subsonic),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{recent}");
    let names: Vec<&str> = recent["subsonic-response"]["albumList2"]["album"]
        .as_array()
        .expect("recent albums")
        .iter()
        .map(|album| album["name"].as_str().expect("album name"))
        .collect();
    assert_eq!(names, ["Mezzanine", "OK Computer"]);
    let (status, sorted) = app
        .call(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&SortBy=DatePlayed&SortOrder=Descending",
            &jellyfin,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{sorted}");
    let first: Vec<&str> = sorted["Items"]
        .as_array()
        .expect("albums")
        .iter()
        .take(2)
        .map(|album| album["Name"].as_str().expect("album name"))
        .collect();
    assert_eq!(first, ["Mezzanine", "OK Computer"]);
    let (_, song) = app
        .call(
            "GET",
            &rest(&format!("getSong?id=tr-{}", one.0), &subsonic),
            &[],
            None,
        )
        .await;
    assert!(
        song["subsonic-response"]["song"].get("playCount").is_none(),
        "the other listener's play is not counted: {song}"
    );

    // What an administrator reads about the job.
    let (purpose, raw): (String, String) = app
        .db()
        .query_row(
            "SELECT purpose, result_json FROM library_repair_snapshots WHERE job_id = ?1",
            [&job],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("job summary reads");
    let report: Value = serde_json::from_str(&raw).expect("summary parses");
    let summary = &report;
    assert_eq!(purpose, "play_history_filing", "{report}");
    assert_eq!(
        summary["counts_by_finding"],
        json!({"filed": 3, "left": 2}),
        "{report}"
    );
    assert_eq!(
        summary["counts_by_reason"],
        json!({
            "RECORDING": 1,
            "NAMES": 2,
            "REMOTE_WITHOUT_RECORDING": 1,
            "NAMES_WITHOUT_ALBUM_OR_LENGTH": 1,
        }),
        "{report}"
    );

    // A play made now through a connected server or as a preview follows
    // the same rule as it is written: filed by a recording the library
    // holds once, and kept by name otherwise.
    let (status, signed_in) = app
        .call(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": PLAYER,
                "password": format!("{PLAYER}-password-1234"),
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{signed_in}");
    let web_value = format!("Bearer {}", signed_in["token"].as_str().expect("token"));
    let web = [("authorization", web_value.as_str())];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    for play in [
        json!({
            "track_name": "Teardrop (Live)",
            "artist_name": "Massive Attack",
            "timestamp": now - 120,
            "mbid": TEARDROP,
            "source": "Plex",
        }),
        json!({
            "track_name": "Paranoid Android",
            "artist_name": "Radiohead",
            "album_name": "OK Computer",
            "timestamp": now - 60,
            "source": "youtube",
        }),
    ] {
        let (status, body) = app
            .call("POST", "/api/v3/scrobble/submit", &web, Some(play))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!(
        filed_under(app, &alice, "Teardrop (Live)"),
        vec![teardrop.clone()]
    );
    assert_eq!(
        filed_under(app, &alice, "Paranoid Android"),
        vec![empty.clone()]
    );

    rig.stop().await;
}

/// A small catalog for the filing rules: one artist with two albums, each
/// matched to a release group, and a guest artist; and the listeners.
const FILING_CATALOG: &str = "
    INSERT INTO auth_users (id, display_name, created_at)
    VALUES ('u1', 'Listener', 0), ('u2', 'Other', 0);
    INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
    VALUES ('a1', 'Artist', 'artist', 'group', 1, 1), ('a2', 'Guest', 'guest', 'group', 1, 1);
    INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id,
        grouping_source, created_at, updated_at)
    VALUES ('al1', 'r1', 'g1', 'First', 'first', 'a1', 'automatic', 1, 1),
           ('al2', 'r1', 'g2', 'Second', 'second', 'a1', 'automatic', 1, 1);
    INSERT INTO local_album_external_identities
        (local_album_id, release_group_mbid, decision_source, selected_at)
    VALUES ('al1', '00000000-0000-4000-8000-0000000000a1', 'manual', 1),
           ('al2', '00000000-0000-4000-8000-0000000000a2', 'manual', 1);
    INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash,
        file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name,
        artist_name_folded, album_title, album_title_folded, duration_seconds,
        embedded_recording_mbid, availability, file_format, ingest_source, imported_at,
        membership_source)
    VALUES
      ('t1', 'al1', 'r1', '/m/1', '1', 'h1', 1, 1, 's', 'Alpha', 'alpha', 'Artist', 'artist',
       'First', 'first', 200.0, NULL, 'indexed', 'flac', 'scan', 1, 'automatic'),
      ('t2', 'al1', 'r1', '/m/2', '2', 'h2', 1, 1, 's', 'Beta', 'beta', 'Artist', 'artist',
       'First', 'first', 180.0, '00000000-0000-4000-8000-000000000002', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t3', 'al1', 'r1', '/m/3', '3', 'h3', 1, 1, 's', 'Gamma', 'gamma', 'Artist', 'artist',
       'First', 'first', 190.0, '00000000-0000-4000-8000-000000000003', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t4', 'al1', 'r1', '/m/4', '4', 'h4', 1, 1, 's', 'Shared', 'shared', 'Artist', 'artist',
       'First', 'first', 210.0, '00000000-0000-4000-8000-000000000005', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t5', 'al2', 'r1', '/m/5', '5', 'h5', 1, 1, 's', 'Shared', 'shared', 'Artist', 'artist',
       'Second', 'second', 210.0, '00000000-0000-4000-8000-000000000005', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t6', 'al2', 'r1', '/m/6', '6', 'h6', 1, 1, 's', 'Twin', 'twin', 'Artist', 'artist',
       'Second', 'second', 100.0, NULL, 'indexed', 'flac', 'scan', 1, 'automatic'),
      ('t7', 'al2', 'r1', '/m/7', '7', 'h7', 1, 1, 's', 'Twin', 'twin', 'Artist', 'artist',
       'Second', 'second', 100.0, NULL, 'indexed', 'flac', 'scan', 1, 'automatic'),
      ('t8', 'al2', 'r1', '/m/8', '8', 'h8', 1, 1, 's', 'Lost', 'lost', 'Artist', 'artist',
       'Second', 'second', 120.0, '00000000-0000-4000-8000-000000000008', 'missing', 'flac',
       'scan', 1, 'automatic'),
      ('t9', 'al2', 'r1', '/m/9', '9', 'h9', 1, 1, 's', 'Other Take', 'other take', 'Artist',
       'artist', 'Second', 'second', 130.0, '00000000-0000-4000-8000-000000000009', 'indexed',
       'flac', 'scan', 1, 'automatic'),
      ('t10', 'al1', 'r1', '/m/10', '10', 'h10', 1, 1, 's', 'Song', 'song', 'Artist', 'artist',
       'First', 'first', 215.0, NULL, 'indexed', 'flac', 'scan', 1, 'automatic'),
      ('t11', 'al2', 'r1', '/m/11', '11', 'h11', 1, 1, 's', 'Song', 'song', 'Artist', 'artist',
       'Second', 'second', 215.0, '00000000-0000-4000-8000-000000000010', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t12', 'al1', 'r1', '/m/12', '12', 'h12', 1, 1, 's', 'Tune', 'tune', 'Artist', 'artist',
       'First', 'first', 215.0, '00000000-0000-4000-8000-000000000012', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t13', 'al2', 'r1', '/m/13', '13', 'h13', 1, 1, 's', 'Tune', 'tune', 'Artist', 'artist',
       'Second', 'second', 215.0, '00000000-0000-4000-8000-000000000012', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t14', 'al1', 'r1', '/m/14', '14', 'h14', 1, 1, 's', 'Dup', 'dup', 'Artist', 'artist',
       'First', 'first', 90.0, '00000000-0000-4000-8000-000000000014', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t15', 'al1', 'r1', '/m/15', '15', 'h15', 1, 1, 's', 'Dup', 'dup', 'Artist', 'artist',
       'First', 'first', 90.0, '00000000-0000-4000-8000-000000000014', 'indexed', 'flac',
       'scan', 1, 'automatic'),
      ('t16', 'al1', 'r1', '/m/16', '16', 'h16', 1, 1, 's', 'Hidden', 'hidden', 'Artist',
       'artist', 'First', 'first', 95.0, '00000000-0000-4000-8000-000000000016', 'excluded',
       'flac', 'scan', 1, 'automatic');
    INSERT INTO local_track_external_identities
        (local_track_id, recording_mbid, decision_source, selected_at)
    VALUES ('t1', '00000000-0000-4000-8000-000000000001', 'manual', 1),
           ('t3', '00000000-0000-4000-8000-000000000004', 'manual', 1),
           ('t12', '00000000-0000-4000-8000-000000000013', 'manual', 1);
    INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role)
    VALUES ('t1', 0, 'a2', 'primary'), ('t1', 1, 'a1', 'primary');
";

/// The filing rules, one row each, and the job that applies them in
/// batches. A play of the library is filed by its names and never by its
/// recording id, a play through another server by its recording id and
/// never by its names. A row is filed only when it fits exactly one
/// playable track,
/// under that track, its album and its artist together; every other row
/// is left as it was. The job is stopped after every batch and picked up
/// on a new connection: it still looks at each row once, and its report
/// counts every row it changed and every row it left.
#[test]
fn older_plays_are_filed_only_on_a_clear_match() {
    use droppedneedle_library::repairs::plays;

    let recording = |n: u8| format!("00000000-0000-4000-8000-{n:012}");
    let (r1, r2, r3, r5, r8) = (
        recording(1),
        recording(2),
        recording(3),
        recording(5),
        recording(8),
    );
    let (r10, r12, r14, r16) = (recording(10), recording(12), recording(14), recording(16));
    let r1_upper = r1.to_uppercase();
    let other = recording(99);
    let group2 = "00000000-0000-4000-8000-0000000000a2";
    let named = |id, track, album, length_ms| OldPlay {
        id,
        user: "u1",
        track,
        artist: "Artist",
        album,
        length_ms,
        at: 1767225600000,
        ..OldPlay::default()
    };
    let recorded = |id, recording| OldPlay {
        recording: Some(recording),
        ..named(id, "Some title", None, None)
    };
    // Each row with the track it must be filed under, and the reason the
    // report gives.
    let cases: Vec<(OldPlay<'_>, &str, &str)> = vec![
        // A recording id alone files no play of the library: not one a
        // single track holds as its accepted recording,
        (recorded("p01", &r1), "", "NAMES_WITHOUT_ALBUM_OR_LENGTH"),
        // nor one from a tag,
        (recorded("p02", &r2), "", "NAMES_WITHOUT_ALBUM_OR_LENGTH"),
        (recorded("p29", &r3), "", "NAMES_WITHOUT_ALBUM_OR_LENGTH"),
        // nor with an album name beside a title the catalog lacks,
        (
            OldPlay {
                album: Some("First"),
                ..recorded("p03", &r3)
            },
            "",
            "NO_MATCH",
        ),
        (
            OldPlay {
                album: Some("First"),
                ..recorded("p05", &r5)
            },
            "",
            "NO_MATCH",
        ),
        (
            OldPlay {
                album: Some("First"),
                ..recorded("p25", &r14)
            },
            "",
            "NO_MATCH",
        ),
        // nor with a release group.
        (
            OldPlay {
                group: Some(group2),
                ..recorded("p04", &r5)
            },
            "",
            "NAMES_WITHOUT_ALBUM_OR_LENGTH",
        ),
        (
            OldPlay {
                group: Some(group2),
                album: Some("First"),
                ..recorded("p24", &r5)
            },
            "",
            "NO_MATCH",
        ),
        (recorded("p06", &r5), "", "NAMES_WITHOUT_ALBUM_OR_LENGTH"),
        // The album is spelled as no album in the catalog is, and another
        // album holds the recording.
        (
            OldPlay {
                recording: Some(&r10),
                ..named("p30", "Song", Some("Elsewhere"), None)
            },
            "",
            "NO_MATCH",
        ),
        // The row names a deluxe edition by name and release group; the
        // plain edition, matched to that group, holds the recording.
        (
            OldPlay {
                recording: Some(&r10),
                group: Some(group2),
                ..named("p31", "Song", Some("Second (Deluxe Edition)"), None)
            },
            "",
            "NO_MATCH",
        ),
        // The row names a remaster of the song on the album whose track
        // holds the recording.
        (
            OldPlay {
                recording: Some(&r10),
                ..named("p32", "Song (2011 Remaster)", Some("Second"), None)
            },
            "",
            "NO_MATCH",
        ),
        // Names that fit two tracks, with or without a recording id that
        // a third track holds.
        (
            named("p08", "Twin", Some("Second"), None),
            "",
            "SEVERAL_MATCHES",
        ),
        (
            OldPlay {
                recording: Some(&r10),
                ..named("p28", "Twin", Some("Second"), None)
            },
            "",
            "SEVERAL_MATCHES",
        ),
        // Names that fit one track, with a length within two seconds,
        (
            named("p09", "Beta", Some("First"), Some(181_500)),
            "t2",
            "NAMES",
        ),
        // and with a length further off.
        (
            named("p10", "Beta", Some("First"), Some(190_000)),
            "",
            "LENGTH_DISAGREES",
        ),
        // No album name: the length has to agree,
        (named("p11", "Alpha", None, Some(200_000)), "t1", "NAMES"),
        // and a row with neither is left.
        (
            named("p12", "Alpha", None, None),
            "",
            "NAMES_WITHOUT_ALBUM_OR_LENGTH",
        ),
        // The same song on two albums: the names say which, whichever
        // track is known to hold the row's recording.
        (
            OldPlay {
                recording: Some(&r10),
                ..named("p20", "Song", Some("First"), Some(215_000))
            },
            "t10",
            "NAMES",
        ),
        (
            OldPlay {
                recording: Some(&r10),
                ..named("p21", "Song", Some("Second"), None)
            },
            "t11",
            "NAMES",
        ),
        // The row's recording is the track's tag, beside a different
        // accepted one: the track is not known only as other recordings.
        (
            OldPlay {
                recording: Some(&r12),
                ..named("p22", "Tune", Some("First"), Some(215_000))
            },
            "t12",
            "NAMES",
        ),
        // The names fit a track known only as another recording.
        (
            OldPlay {
                recording: Some(&other),
                ..named("p16", "Other Take", Some("Second"), None)
            },
            "",
            "RECORDING_DISAGREES",
        ),
        // A track that is gone from disk is never a match,
        (
            OldPlay {
                recording: Some(&r8),
                ..named("p15", "Lost", Some("Second"), None)
            },
            "",
            "NO_MATCH",
        ),
        // nor one kept out of the library.
        (
            OldPlay {
                recording: Some(&r16),
                ..named("p26", "Hidden", Some("First"), None)
            },
            "",
            "NO_MATCH",
        ),
        // Another listener's play stays that listener's.
        (
            OldPlay {
                user: "u2",
                ..named("p17", "Alpha", Some("First"), None)
            },
            "t1",
            "NAMES",
        ),
        // Names are compared the way the catalog folds them.
        (
            named("p18", "  \u{c1}LPHA ", Some("first"), None),
            "t1",
            "NAMES",
        ),
        // A connected server's play is not filed by names,
        (
            OldPlay {
                source: Some("plex"),
                ..named("p13", "Alpha", Some("First"), Some(200_000))
            },
            "",
            "REMOTE_WITHOUT_RECORDING",
        ),
        // but is by a recording the library holds once,
        (
            OldPlay {
                source: Some("youtube"),
                ..recorded("p14", &r1_upper)
            },
            "t1",
            "RECORDING",
        ),
        // unless that track's accepted recording says otherwise,
        (
            OldPlay {
                source: Some("plex"),
                ..recorded("p19", &r3)
            },
            "",
            "NO_MATCH",
        ),
        // or two tracks hold it, whatever album the row names.
        (
            OldPlay {
                album: Some("First"),
                source: Some("jellyfin"),
                ..recorded("p07", &r5)
            },
            "",
            "SEVERAL_MATCHES",
        ),
        (
            OldPlay {
                source: Some("jellyfin"),
                ..recorded("p23", &r12)
            },
            "",
            "SEVERAL_MATCHES",
        ),
    ];

    let dir = crate::common::ScratchDir::new("older-plays");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let open = || {
        let conn = rusqlite::Connection::open(&path).expect("database opens");
        conn.pragma_update(None, "foreign_keys", true)
            .expect("foreign keys on");
        conn
    };
    let mut conn = open();
    conn.execute_batch(FILING_CATALOG).expect("catalog seeds");
    for (play, _, _) in &cases {
        store_old_play(&conn, play);
    }
    // A row that already names an album is not the repair's to touch.
    conn.execute(
        "INSERT INTO library_play_history (id, user_id, local_album_id, track_name, \
         artist_name, album_name, played_at) \
         VALUES ('p00', 'u1', 'al2', 'Alpha', 'Artist', 'First', 1767225600000)",
        [],
    )
    .expect("the filed row is stored");

    let tx = conn.transaction().expect("transaction");
    assert!(plays::queue(&tx, "job-1", None, 1.0).expect("queues"));
    assert!(
        !plays::queue(&tx, "job-2", None, 2.0).expect("queues"),
        "a second start with nothing new queues nothing"
    );
    tx.commit().expect("commit");

    let mut batches = 0;
    loop {
        // A stop between batches: nothing is kept but the database.
        drop(conn);
        conn = open();
        let tx = conn.transaction().expect("transaction");
        let done = plays::step(&tx, "job-1", 4, 3.0).expect("batch runs");
        tx.commit().expect("commit");
        batches += 1;
        let looked_at: i64 = conn
            .query_row(
                "SELECT completed_count FROM library_operation_jobs WHERE id = 'job-1'",
                [],
                |row| row.get(0),
            )
            .expect("job reads");
        assert_eq!(looked_at, (batches * 4).min(cases.len() as i64));
        if done {
            break;
        }
        // A restart while the job is half way queues no second job.
        let tx = conn.transaction().expect("transaction");
        assert!(
            !plays::queue(&tx, "job-3", None, 3.0).expect("queues"),
            "a job is already at work"
        );
        tx.commit().expect("commit");
    }
    assert_eq!(batches, cases.len() as i64 / 4 + 1);

    let mut wrong = Vec::new();
    for (play, track, _) in &cases {
        let want = match *track {
            "" => (String::new(), String::new(), String::new()),
            "t1" => ("t1".to_owned(), "al1".to_owned(), "a2".to_owned()),
            "t2" | "t10" | "t12" => ((*track).to_owned(), "al1".to_owned(), "a1".to_owned()),
            _ => ((*track).to_owned(), "al2".to_owned(), "a1".to_owned()),
        };
        let got = filed(&conn, play.id);
        if got != want {
            wrong.push(format!("{}: {got:?}, not {want:?}", play.id));
        }
        let listener: String = conn
            .query_row(
                "SELECT user_id FROM library_play_history WHERE id = ?1",
                [play.id],
                |row| row.get(0),
            )
            .expect("listener reads");
        assert_eq!(listener, play.user, "{}", play.id);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(
        filed(&conn, "p00"),
        (String::new(), "al2".to_owned(), String::new())
    );

    let mut reasons = std::collections::BTreeMap::new();
    for (_, _, reason) in &cases {
        *reasons.entry((*reason).to_owned()).or_insert(0_i64) += 1;
    }
    let filed_rows = cases.iter().filter(|case| !case.1.is_empty()).count() as i64;
    let left_rows = cases.len() as i64 - filed_rows;
    let report = |conn: &rusqlite::Connection| -> (Value, (i64, i64, i64)) {
        let summary: String = conn
            .query_row(
                "SELECT result_json FROM library_repair_snapshots WHERE job_id = 'job-1'",
                [],
                |row| row.get(0),
            )
            .expect("summary reads");
        let counts = conn
            .query_row(
                "SELECT completed_count, succeeded_count, skipped_count \
                 FROM library_operation_jobs WHERE id = 'job-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("job reads");
        (
            serde_json::from_str(&summary).expect("summary parses"),
            counts,
        )
    };
    let (summary, counts) = report(&conn);
    assert_eq!(summary["counts_by_reason"], json!(reasons));
    assert_eq!(
        summary["counts_by_finding"],
        json!({"filed": filed_rows, "left": left_rows})
    );
    assert_eq!(summary["total_identities"], cases.len() as i64);
    assert_eq!(counts, (cases.len() as i64, filed_rows, left_rows));
    let changed: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM library_play_history WHERE local_track_id IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .expect("count reads");
    assert_eq!(changed, filed_rows, "the report counts the rows changed");

    // One more turn after the end looks at nothing.
    let tx = conn.transaction().expect("transaction");
    assert!(plays::step(&tx, "job-1", 4, 4.0).expect("batch runs"));
    tx.commit().expect("commit");
    assert_eq!(report(&conn), (summary, counts));
}

/// A second library track, "Mysterons" (five minutes), on the seeded album.
const SECOND_TRACK: &str = "\
    INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
     path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
     artist_name, album_title, album_title_folded, file_format, duration_seconds, \
     ingest_source, imported_at, membership_source) \
     VALUES ('track-2', 'album-1', 'root-1', '/music/mysterons.flac', 'mysterons.flac', \
     'hash-2', 1024, 0, 'rev-2', 'Mysterons', 'mysterons', 'Portishead', 'Dummy', 'dummy', \
     'flac', 300.0, 'seed', 0, 'manual');";

/// Whether the presence sweep at `at` (unix seconds) keeps the listener's
/// compat entry.
fn present_at(rig: &Rig, at: i64) -> bool {
    let now_ms = rig.clock.now_ms();
    rig.clock.set(at * 1000);
    rig.deps.presence.sweep();
    rig.clock.set(now_ms);
    !rig.deps.presence.snapshot().is_empty()
}

/// One now-playing rule for each reporter: Last.fm and ListenBrainz hear
/// about each track once, and presence keeps its lifetime without another
/// report.
/// - A Subsonic app reports a start, then only pauses, resumes and seeks:
///   no heartbeat. The services hear about each track once, never about a
///   pause, again after a repeat-one or a stop; and the listener stays "now
///   playing" for the rest of the track plus the usual 45 s, a pause for
///   45 s only.
/// - A first report that is a pause tells nobody; the classic Subsonic
///   now-playing call (`scrobble?submission=false`) shares the
///   once-per-track rule with `reportPlayback`.
/// - Jellyfin apps report progress every few seconds: their presence keeps
///   the 45 s lifetime, and every start is still forwarded.
#[test]
fn compat_now_playing_forwards_once_and_expires() {
    use droppedneedle_compat::playback::{CompatPlayback, Reporter};
    {
        let rig = rig();
        rig.sql().execute_batch(SECOND_TRACK).expect("second track");
        let playback = CompatPlayback::new(rig.deps.clone());
        let report = |state: &str, position_ms: i64| {
            assert!(playback.report_playback(
                "track-1",
                "user-1",
                "xarif",
                state,
                position_ms,
                true
            ));
        };

        report("starting", 0);
        assert_eq!(rig.sinks.now_playing_calls(), 1, "the start is forwarded");
        rig.clock.advance(30_000);
        report("playing", 30_000);
        rig.clock.advance(30_000);
        report("playing", 120_000); // a seek
        assert_eq!(rig.sinks.now_playing_calls(), 1, "same track: not again");
        rig.clock.advance(10_000);
        report("paused", 130_000);
        assert_eq!(
            rig.sinks.now_playing_calls(),
            1,
            "a pause is never forwarded"
        );
        assert!(present_at(&rig, NOW + 70 + 45), "a pause holds 45 s");
        assert!(!present_at(&rig, NOW + 70 + 46), "and no longer");
        rig.clock.advance(20_000);
        report("playing", 130_000); // resume at NOW + 90
        assert_eq!(rig.sinks.now_playing_calls(), 1, "a short pause: not again");
        // 110 s of the 240 s left, plus 45 s
        assert!(present_at(&rig, NOW + 90 + 110 - 1), "present to the end");
        assert!(present_at(&rig, NOW + 90 + 110 + 45), "and 45 s past it");
        assert!(!present_at(&rig, NOW + 90 + 110 + 46), "then gone");

        rig.clock.set((NOW + 300) * 1000);
        report("starting", 0); // repeat one, past the track's length
        assert_eq!(rig.sinks.now_playing_calls(), 2, "a repeat is forwarded");
        assert!(
            present_at(&rig, NOW + 300 + 239),
            "a start holds the whole track"
        );
        assert!(
            playback.report_playback("track-2", "user-1", "xarif", "starting", 0, true),
            "next track"
        );
        assert_eq!(
            rig.sinks.now_playing_calls(),
            3,
            "a track change is forwarded"
        );
        report("starting", 0); // back to track 1 at once
        assert_eq!(rig.sinks.now_playing_calls(), 4, "so is the change back");
        report("stopped", 10_000);
        assert!(
            rig.deps.presence.snapshot().is_empty(),
            "stopped clears presence"
        );
        report("starting", 0);
        assert_eq!(
            rig.sinks.now_playing_calls(),
            5,
            "a start after a stop is forwarded"
        );
    }
    {
        let rig = rig();
        let playback = CompatPlayback::new(rig.deps.clone());
        assert!(
            playback.report_playback("track-1", "user-1", "xarif", "paused", 5_000, true),
            "paused first"
        );
        assert_eq!(
            rig.sinks.now_playing_calls(),
            0,
            "paused first: told nobody"
        );
        assert!(
            rig.deps.presence.snapshot().len() == 1,
            "presence still shows the pause"
        );
        playback.now_playing(
            Reporter::Subsonic,
            "track-1",
            "user-1",
            Some("xarif"),
            None,
            false,
        );
        assert_eq!(rig.sinks.now_playing_calls(), 1, "classic now-playing");
        assert!(
            playback.report_playback("track-1", "user-1", "xarif", "playing", 6_000, true),
            "classic now-playing"
        );
        playback.now_playing(
            Reporter::Subsonic,
            "track-1",
            "user-1",
            Some("xarif"),
            None,
            false,
        );
        assert_eq!(rig.sinks.now_playing_calls(), 1, "one track, one forward");
    }

    // Jellyfin.
    let rig = rig();
    let playback = CompatPlayback::new(rig.deps.clone());
    playback.now_playing(
        Reporter::Jellyfin,
        "track-1",
        "user-1",
        Some("finamp"),
        None,
        false,
    );
    playback.now_playing(
        Reporter::Jellyfin,
        "track-1",
        "user-1",
        Some("finamp"),
        None,
        false,
    );
    assert_eq!(
        rig.sinks.now_playing_calls(),
        2,
        "every Jellyfin start forwards"
    );
    playback.progress(
        Reporter::Jellyfin,
        "track-1",
        "user-1",
        Some("finamp"),
        Some(1_000),
        false,
    );
    assert_eq!(rig.sinks.now_playing_calls(), 2, "progress never forwards");
    assert!(present_at(&rig, NOW + 45), "a Jellyfin report holds 45 s");
    assert!(!present_at(&rig, NOW + 46), "45 s without a report");
}

// ---------------------------------------------------------------------------
// How a playback ended
// ---------------------------------------------------------------------------

/// One stored playback event: what it is filed under, how it ended and
/// what it was started from.
#[derive(Debug, PartialEq, Eq)]
struct StoredEvent {
    track: Option<String>,
    recording: Option<String>,
    release_group: Option<String>,
    client: String,
    started_at: i64,
    ended_at: i64,
    listened_ms: i64,
    ended_by: String,
    came_from: String,
    came_from_id: Option<String>,
    counted: bool,
}

/// The listener's playback events, oldest first.
fn stored_events(rig: &Rig, user_id: &str) -> Vec<StoredEvent> {
    rig.sql()
        .prepare(
            "SELECT local_track_id, recording_mbid, release_group_mbid, client, started_at, \
             ended_at, listened_ms, ended_by, came_from, came_from_id, counted \
             FROM media_playback_events WHERE user_id = ?1 ORDER BY rowid",
        )
        .expect("events query")
        .query_map([user_id], |row| {
            Ok(StoredEvent {
                track: row.get(0)?,
                recording: row.get(1)?,
                release_group: row.get(2)?,
                client: row.get(3)?,
                started_at: row.get(4)?,
                ended_at: row.get(5)?,
                listened_ms: row.get(6)?,
                ended_by: row.get(7)?,
                came_from: row.get(8)?,
                came_from_id: row.get(9)?,
                counted: row.get(10)?,
            })
        })
        .expect("events read")
        .collect::<Result<_, _>>()
        .expect("events decode")
}

/// How a playback ended is a record of its own and never a play:
/// - an event naming a library track is filed under it with the track's
///   recording and release group, whatever the body sent, ending now;
/// - its time heard is held to the time it could have run (with the clock
///   skew its start may have);
/// - a start in the future or older than 14 days, an empty or overlong
///   name and a recording that is not a MusicBrainz id are refused and
///   store nothing;
/// - events add no play and no scrobble job, and a counted play (a
///   scrobble submit or a session stop) adds no event;
/// - forgetting one listener's events leaves another's.
#[tokio::test]
async fn a_playback_event_is_a_record_of_its_own_and_never_a_play() {
    let rig = rig();
    let event = |started_at: i64, listened_ms: i64| {
        json!({
            "track_id": "track-1",
            "track_name": "Roads",
            "artist_name": "Portishead",
            "recording_mbid": "0d6a5b2c-1111-4222-8333-444455556666",
            "source": "local",
            "started_at": started_at,
            "listened_ms": listened_ms,
            "duration_ms": 240_000,
            "ended_by": "skipped",
            "came_from": "album",
            "came_from_id": "album-1",
            "counted": false,
        })
    };
    let post = |user: &'static str, body: Value| {
        let app = app(&rig, Some(user));
        async move { call(app, "POST", "/api/v3/playback/events", Some(body)).await }
    };

    let (status, body, _) = post("user-1", event(NOW - 20, 20_000)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body, _) = post("user-1", event(NOW - 10, 600_000)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let filed = |started_at: i64, listened_ms: i64| StoredEvent {
        track: Some("track-1".to_owned()),
        recording: Some("recording-mbid-1".to_owned()),
        release_group: Some("rg-mbid-1".to_owned()),
        client: "web".to_owned(),
        started_at: started_at * 1000,
        ended_at: NOW * 1000,
        listened_ms,
        ended_by: "skipped".to_owned(),
        came_from: "album".to_owned(),
        came_from_id: Some("album-1".to_owned()),
        counted: false,
    };
    assert_eq!(
        stored_events(&rig, "user-1"),
        [filed(NOW - 20, 20_000), filed(NOW - 10, 70_000)]
    );

    for (case, started_at) in [
        ("in the future", NOW + 61),
        ("older than 14 days", NOW - 14 * 24 * 60 * 60 - 1),
    ] {
        let (status, body, _) = post("user-1", event(started_at, 1_000)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {body}");
        assert_eq!(error_code(&body), "INVALID_INPUT", "{case}: {body}");
    }
    for (case, field, value) in [
        ("an empty name", "track_name", json!("  ")),
        ("an overlong name", "artist_name", json!("a".repeat(1025))),
        (
            "a recording that is not an id",
            "recording_mbid",
            json!("sent"),
        ),
    ] {
        let mut body = event(NOW - 5, 1_000);
        body[field] = value;
        let (status, body, _) = post("user-1", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {body}");
        assert_eq!(error_code(&body), "INVALID_INPUT", "{case}: {body}");
    }
    assert_eq!(stored_events(&rig, "user-1").len(), 2, "refused events");
    assert_eq!(rig.plays(), 0, "an event is not a play");
    assert_eq!(rig.scrobbles(), 0, "an event is not a scrobble");

    let (status, answer, _) = call(
        app(&rig, Some("user-1")),
        "POST",
        "/api/v3/scrobble/submit",
        Some(json!({
            "track_name": "Roads",
            "artist_name": "Portishead",
            "timestamp": NOW,
            "duration_ms": 240_000,
            "track_id": "track-1",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // Later, so the session's play is not the submit's twice.
    rig.clock.advance(300 * 1000);
    start(&rig, "user-1", "track-1", "local").await;
    let (_, stopped) = stop(&rig, "user-1", "track-1", "local", Some(230_000)).await;
    assert_eq!(stopped["scrobbled"], true, "{stopped}");
    assert_eq!(rig.plays(), 2, "both plays count");
    assert_eq!(
        stored_events(&rig, "user-1").len(),
        2,
        "a counted play adds no event"
    );

    let (status, body, _) = post("user-hidden", event(NOW - 30, 30_000)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let forgotten = playback::events::forget(&rig.deps.store, "user-1")
        .await
        .expect("forget runs");
    assert_eq!(forgotten, 2);
    assert_eq!(stored_events(&rig, "user-1"), []);
    assert_eq!(
        stored_events(&rig, "user-hidden").len(),
        1,
        "another listener's events stay"
    );
    assert_eq!(rig.plays(), 2, "forgetting leaves the plays");
}

/// A player's clock can be minutes or hours off. A report that says what
/// that clock said as it was sent is kept, at the time it was by the
/// server's clock, less the minute it may have been on its way: within that
/// a right clock is taken at its word. A try sent again counts once, and a
/// clock put right in mid-song loses nothing. A report that does not say it
/// is taken at its word, and refused when that is in the future.
#[tokio::test]
async fn a_play_is_filed_by_the_servers_clock() {
    let rig = rig();
    let post = |path: &'static str, start_field: &str, starts: i64, sent_at_ms: Option<i64>| {
        let mut body = json!({
            "track_name": "Roads",
            "artist_name": "Portishead",
            "duration_ms": 240_000,
            "source": "local",
            "listened_ms": 125_000,
            "ended_by": "skipped",
            "came_from": "album",
            "counted": true,
        });
        body[start_field] = json!(starts);
        if let Some(sent_at_ms) = sent_at_ms {
            body["sent_at_ms"] = json!(sent_at_ms);
        }
        let app = app(&rig, Some("user-1"));
        async move { call(app, "POST", path, Some(body)).await.0 }
    };
    let played_at = |rig: &Rig| -> Vec<i64> {
        rig.sql()
            .prepare("SELECT played_at / 1000 FROM library_play_history ORDER BY rowid")
            .expect("plays query")
            .query_map([], |row| row.get(0))
            .expect("plays read")
            .collect::<Result<_, _>>()
            .expect("plays decode")
    };

    // How far the clock is ahead, how long the report is on its way, and how
    // far off the play is filed, all in seconds. Nothing jumps at a minute,
    // or two plays on either side of it could change places.
    for (tried, (ahead, trip, off)) in [
        (0, 0, 0),
        (0, 45, 0),
        (210, 0, 0),
        (-59, 0, -59),
        (-61, 0, -60),
        (-3600, 0, -60),
    ]
    .into_iter()
    .enumerate()
    {
        let case = format!("{ahead} s ahead, {trip} s on its way");
        let started = NOW - 130 - 300 * i64::try_from(tried).expect("a few");
        let sent = (NOW + ahead - trip) * 1000 + 300;
        for again in [0, 5_000] {
            rig.clock.set(NOW * 1000 + 700 + again);
            let submit = post(
                "/api/v3/scrobble/submit",
                "timestamp",
                started + ahead,
                Some(sent + again),
            );
            assert_eq!(submit.await, StatusCode::OK, "{case}");
            let plays = played_at(&rig);
            assert_eq!(plays.len(), tried + 1, "{case}");
            assert_eq!(plays.last(), Some(&(started + off)), "{case}");
        }
        let event = post(
            "/api/v3/playback/events",
            "started_at",
            started + ahead,
            Some(sent + 5_000),
        );
        assert_eq!(event.await, StatusCode::NO_CONTENT, "{case}");
        let event = stored_events(&rig, "user-1").pop().expect("the event");
        assert_eq!(
            (event.started_at, event.listened_ms),
            ((started + off) * 1000, 125_000),
            "{case}"
        );
    }

    // The clock was 210 s fast as the song started, and right as it was sent.
    rig.clock.set(NOW * 1000);
    let set_back = post(
        "/api/v3/scrobble/submit",
        "timestamp",
        NOW + 90,
        Some(NOW * 1000),
    );
    assert_eq!(set_back.await, StatusCode::OK);
    assert_eq!(played_at(&rig).last(), Some(&NOW));

    for (path, field) in [
        ("/api/v3/scrobble/submit", "timestamp"),
        ("/api/v3/playback/events", "started_at"),
    ] {
        let unsaid = post(path, field, NOW + 80, None);
        assert_eq!(unsaid.await, StatusCode::BAD_REQUEST, "{path}");
    }
}

/// Playback event retention prunes events older than 365 days across chunks
/// while preserving recent events, user play history, and imported listens.
#[tokio::test]
async fn playback_event_retention_prunes_over_365d_and_keeps_plays_and_imports() {
    use droppedneedle_kernel::db::{DbError, Lane};
    use playback::sqlite::PLAYBACK_EVENTS_RETENTION_DAYS;

    const DAY_MS: i64 = 86_400_000;
    let rig = rig();
    let now_ms = NOW * 1_000;
    let old_ms = now_ms - (PLAYBACK_EVENTS_RETENTION_DAYS + 10) * DAY_MS;
    let recent_ms = now_ms - (PLAYBACK_EVENTS_RETENTION_DAYS - 10) * DAY_MS;

    rig.db
        .write(Lane::Background, "seed.events", move |tx| {
            for i in 0..520 {
                tx.execute(
                    "INSERT INTO media_playback_events
                     (id, user_id, track_name, artist_name, source, client, started_at,
                      ended_at, listened_ms, ended_by, came_from, counted)
                     VALUES (?1, 'user-1', 'Old Song', 'Band', 'local', 'web', ?2, ?2, 1000,
                             'finished', 'album', 1)",
                    rusqlite::params![format!("ev-old-{i}"), old_ms],
                )?;
            }
            for i in 0..2 {
                tx.execute(
                    "INSERT INTO media_playback_events
                     (id, user_id, track_name, artist_name, source, client, started_at,
                      ended_at, listened_ms, ended_by, came_from, counted)
                     VALUES (?1, 'user-1', 'Recent Song', 'Band', 'local', 'web', ?2, ?2, 1000,
                             'finished', 'album', 1)",
                    rusqlite::params![format!("ev-recent-{i}"), recent_ms],
                )?;
            }
            tx.execute(
                "INSERT INTO library_play_history
                 (id, user_id, track_name, artist_name, source, played_at)
                 VALUES ('play-old', 'user-1', 'Old Song', 'Band', 'local', ?1)",
                rusqlite::params![old_ms],
            )?;
            tx.execute(
                "INSERT INTO media_imported_listens
                 (user_id, listened_at, track_name, artist_name, imported_at)
                 VALUES ('user-1', ?1, 'Old Song', 'Band', ?1)",
                rusqlite::params![old_ms],
            )?;
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();

    let pruned = rig.deps.store.prune_old_events(now_ms).await.unwrap();
    assert_eq!(pruned, 520);

    let (events_left, plays_left, imports_left): (i64, i64, i64) = rig
        .db
        .read("verify.events", |c| {
            Ok::<_, DbError>((
                c.query_row("SELECT COUNT(*) FROM media_playback_events", [], |r| {
                    r.get(0)
                })?,
                c.query_row("SELECT COUNT(*) FROM library_play_history", [], |r| {
                    r.get(0)
                })?,
                c.query_row("SELECT COUNT(*) FROM media_imported_listens", [], |r| {
                    r.get(0)
                })?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((events_left, plays_left, imports_left), (2, 1, 1));
}

#[tokio::test]
async fn playback_store_retargets_and_detaches_events_in_tx() {
    use droppedneedle_kernel::db::{DbError, Lane};
    use droppedneedle_library::wiring::TrackRetargeter as _;

    let rig = rig();
    rig.db
        .write(Lane::Foreground, "seed.events", |tx| {
            for (id, track_id) in [
                ("ev-1", "track-old"),
                ("ev-2", "track-old"),
                ("ev-keep", "track-other"),
            ] {
                tx.execute(
                    "INSERT INTO media_playback_events \
                     (id, user_id, local_track_id, track_name, artist_name, source, client, \
                      started_at, ended_at, listened_ms, ended_by, came_from, counted) \
                     VALUES (?1, 'user-1', ?2, 'Song', 'Band', 'local', 'web', \
                             1000, 2000, 1000, 'finished', 'album', 1)",
                    rusqlite::params![id, track_id],
                )?;
            }
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();

    // 1) Retarget track-old -> track-new in caller's transaction.
    let store = rig.deps.store.clone();
    rig.db
        .write(Lane::Foreground, "retarget.events", move |tx| {
            store.retarget_track_in_tx(tx, "track-old", "track-new")?;
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();

    let (old_count, new_count, other_count): (i64, i64, i64) = rig
        .db
        .read("verify.retarget", |c| {
            Ok::<_, DbError>((
                c.query_row(
                    "SELECT COUNT(*) FROM media_playback_events WHERE local_track_id = 'track-old'",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT COUNT(*) FROM media_playback_events WHERE local_track_id = 'track-new'",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT COUNT(*) FROM media_playback_events WHERE local_track_id = 'track-other'",
                    [],
                    |r| r.get(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((old_count, new_count, other_count), (0, 2, 1));

    // 2) Detach track-new -> rows stay in media_playback_events with local_track_id IS NULL.
    let store = rig.deps.store.clone();
    rig.db
        .write(Lane::Foreground, "detach.events", move |tx| {
            store.detach_tracks_in_tx(tx, r#"["track-new"]"#)?;
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();

    let (total_rows, null_rows, other_left): (i64, i64, i64) = rig
        .db
        .read("verify.detach", |c| {
            Ok::<_, DbError>((
                c.query_row("SELECT COUNT(*) FROM media_playback_events", [], |r| r.get(0))?,
                c.query_row(
                    "SELECT COUNT(*) FROM media_playback_events WHERE local_track_id IS NULL",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT COUNT(*) FROM media_playback_events WHERE local_track_id = 'track-other'",
                    [],
                    |r| r.get(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((total_rows, null_rows, other_left), (3, 2, 1));
}

/// Now-playing presence never leaks an unchosen `display_name`, `username`, or
/// `user_id` to other listeners: `user_name` stays empty until
/// `display_name_chosen = 1`.
#[tokio::test]
async fn presence_omits_unchosen_display_name_until_chosen() {
    let rig = rig();
    let (status, _, _) = call(
        app(&rig, Some("user-1")),
        "POST",
        "/api/v3/now-playing",
        Some(json!({
            "track_name": "Roads",
            "artist_name": "Portishead",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let before = snapshot(&rig, "user-hidden").await;
    let sessions = before["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "{before}");
    assert_eq!(
        sessions[0]["user_name"], "",
        "unchosen display_name must never be leaked in presence: {before}"
    );

    rig.sql()
        .execute(
            "UPDATE auth_users SET display_name_chosen = 1 WHERE id = 'user-1'",
            [],
        )
        .expect("mark display_name chosen");

    let (status, _, _) = call(
        app(&rig, Some("user-1")),
        "POST",
        "/api/v3/now-playing",
        Some(json!({
            "track_name": "Roads",
            "artist_name": "Portishead",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let after = snapshot(&rig, "user-hidden").await;
    let sessions = after["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "{after}");
    assert_eq!(
        sessions[0]["user_name"], "Listener One",
        "chosen display_name appears in presence: {after}"
    );
}

/// Publishing `profile.display_name_changed` updates `PresenceRegistry` (and
/// broadcasts a fresh `snapshot`) and `SessionStore` immediately, so
/// `GET /api/v3/now-playing` shows the new display name without a new heartbeat
/// and subsequent `report_progress` calls never overwrite it with the stale name.
#[tokio::test]
async fn display_name_change_updates_live_presence_and_cached_sessions_across_progress() {
    let rig = rig();
    rig.sql()
        .execute(
            "UPDATE auth_users SET display_name_chosen = 1 WHERE id = 'user-1'",
            [],
        )
        .expect("mark display_name chosen");

    let stop = droppedneedle_kernel::jobs::CancellationToken::new();
    tokio::spawn(
        rig.deps
            .presence
            .clone()
            .run(rig.deps.sessions.clone(), stop.clone()),
    );
    // Let the background presence loop subscribe to `display_names` before emitting.
    tokio::task::yield_now().await;

    let (status, _) = start(&rig, "user-1", "track-1", "local").await;
    assert_eq!(status, StatusCode::OK);
    let initial = snapshot(&rig, "user-hidden").await;
    assert_eq!(initial["sessions"][0]["user_name"], "Listener One");

    let mut viewer = rig.events.subscribe("user-hidden");
    rig.sql()
        .execute(
            "UPDATE auth_users SET display_name = 'Renamed One' WHERE id = 'user-1'",
            [],
        )
        .expect("update display_name");
    rig.events.publish(
        droppedneedle_kernel::events::Event::ProfileDisplayNameChanged(
            droppedneedle_kernel::events::ProfileDisplayNameChanged {
                user_id: "user-1".to_owned(),
                display_name: "Renamed One".to_owned(),
            },
        ),
    );

    // Wait for the updated `snapshot` broadcast carrying the new name.
    let mut saw_renamed_snapshot = false;
    for _ in 0..4 {
        let frame = tokio::time::timeout(Duration::from_secs(2), viewer.next())
            .await
            .expect("event arrives")
            .expect("hub open");
        if frame.name() == "snapshot" {
            let payload: Value = serde_json::from_str(frame.data()).expect("snapshot json");
            if payload["sessions"][0]["user_name"] == "Renamed One" {
                saw_renamed_snapshot = true;
                break;
            }
        }
    }
    assert!(
        saw_renamed_snapshot,
        "live presence snapshot must broadcast the updated display name without a new heartbeat"
    );

    let after_rename = snapshot(&rig, "user-hidden").await;
    assert_eq!(after_rename["sessions"][0]["user_name"], "Renamed One");

    // Subsequent progress report uses cached SessionStore and must keep the updated name.
    let (status, _) = progress(&rig, "user-1", "track-1", Some(30_000), false).await;
    assert_eq!(status, StatusCode::OK);
    let after_progress = snapshot(&rig, "user-hidden").await;
    assert_eq!(
        after_progress["sessions"][0]["user_name"], "Renamed One",
        "report_progress must not overwrite presence with the stale cached display name"
    );

    stop.cancel();
}
