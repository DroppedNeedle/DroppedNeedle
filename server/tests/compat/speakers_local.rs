//! Local LAN Sonos UPnP `:1400` integration tests:
//! - Mock Sonos UPnP server over loopback (`TestLoopbackPolicy`) verifying
//!   `GetZoneGroupState` inner-XML parsing, S1 vs S2 bit-depth ceilings,
//!   `Invisible="1"` satellite filtering, `load_and_play` queue batching +
//!   double-escaped DIDL-Lite + `?t=` query token, transport commands
//!   (`SnapshotGroupVolume` before `SetGroupVolume`), `sync_queue`, and
//!   native room grouping/ungrouping.
//! - Security & revocation: production `LanOnlyPort1400` inbound LAN guard
//!   (rejects untrusted forwarded headers, loopback, public IPs; admits
//!   RFC 1918), kill-switch (`Effect::SonosSettingsChanged`), Stop immediate
//!   revocation, deleted-user revocation, `MAY_PLAY` enforcement on `/media/`
//!   and `/cover/`, middleware log redaction of `?t=`, middleware `503
//!   Retry-After` preservation, and empty `404` for unknown `/sonos/*`.

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use droppedneedle::middleware::{Boundary, request_scope};
use droppedneedle_auth::Principal;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::users::models::LibrarySetting;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_compat::speakers::media_routes::{self, sign_cover_url, sign_media_url};
use droppedneedle_compat::speakers::sonos_local::soap::LanOnlyPort1400;
use droppedneedle_compat::speakers::transport::{SpeakerError, TransportCommand};
use droppedneedle_compat::speakers::{MAX_SESSIONS, PAUSED_IDLE_TTL_MS};
use droppedneedle_compat::test_support::{
    active_session_count, poll_local_sessions_once, seed_sonos_session,
    seed_sonos_session_with_tracks, session_first_item_secret, set_session_first_track,
    set_session_first_track_with_album, with_loopback_sonos, with_loopback_sonos_custom,
    with_trusted_proxies,
};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::config::TrustedProxies;
use droppedneedle_kernel::events::Subscription;
use droppedneedle_media::stream::leases::TranscodeGate;
use droppedneedle_media::stream::whole::{
    SPEAKER_CACHE_BYTES, Target, WholeConverter, WholeError, WholeFiles,
};
use serde_json::json;
use tokio::net::TcpListener;
use tower::ServiceExt as _;
use tracing_subscriber::layer::SubscriberExt as _;

use crate::common::TestApp;

#[derive(Clone)]
struct MockSonosLog {
    calls: Arc<Mutex<Vec<(String, String)>>>,
    kitchen_grouped_with_living: Arc<AtomicBool>,
    track_uri: Arc<Mutex<String>>,
    queue: Arc<Mutex<Vec<String>>>,
    fail_add_multiple: Arc<AtomicBool>,
    fail_remove_range: Arc<AtomicBool>,
    fail_action: Arc<Mutex<Option<String>>>,
    action_gate: Arc<Mutex<Option<String>>>,
    action_gate_reached: Arc<tokio::sync::Notify>,
    action_gate_release: Arc<tokio::sync::Notify>,
    add_uri_count: Arc<AtomicUsize>,
    add_uri_block_from: Arc<AtomicUsize>,
    add_uri_reached: Arc<tokio::sync::Notify>,
    add_uri_release: Arc<tokio::sync::Semaphore>,
}

impl Default for MockSonosLog {
    fn default() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            kitchen_grouped_with_living: Arc::new(AtomicBool::new(false)),
            track_uri: Arc::new(Mutex::new("x-rincon-queue:RINCON_LIVING#0".to_owned())),
            queue: Arc::new(Mutex::new(Vec::new())),
            fail_add_multiple: Arc::new(AtomicBool::new(false)),
            fail_remove_range: Arc::new(AtomicBool::new(false)),
            fail_action: Arc::new(Mutex::new(None)),
            action_gate: Arc::new(Mutex::new(None)),
            action_gate_reached: Arc::new(tokio::sync::Notify::new()),
            action_gate_release: Arc::new(tokio::sync::Notify::new()),
            add_uri_count: Arc::new(AtomicUsize::new(0)),
            add_uri_block_from: Arc::new(AtomicUsize::new(usize::MAX)),
            add_uri_reached: Arc::new(tokio::sync::Notify::new()),
            add_uri_release: Arc::new(tokio::sync::Semaphore::new(0)),
        }
    }
}

impl MockSonosLog {
    fn record(&self, action: &str, body: String) {
        self.calls
            .lock()
            .expect("log lock")
            .push((action.to_owned(), body));
    }

    fn actions(&self) -> Vec<String> {
        self.calls
            .lock()
            .expect("log lock")
            .iter()
            .map(|(a, _)| a.clone())
            .collect()
    }

    fn find_body(&self, action_substr: &str) -> Option<String> {
        self.calls
            .lock()
            .expect("log lock")
            .iter()
            .find(|(a, _)| a.contains(action_substr))
            .map(|(_, b)| b.clone())
    }

    fn count_action(&self, action_substr: &str) -> usize {
        self.calls
            .lock()
            .expect("log lock")
            .iter()
            .filter(|(a, _)| a.contains(action_substr))
            .count()
    }

    fn set_track_uri(&self, uri: &str) {
        *self.track_uri.lock().expect("uri lock") = uri.to_owned();
    }

    fn queue_urls(&self) -> Vec<String> {
        self.queue.lock().expect("queue lock").clone()
    }

    fn queue_item_ids(&self) -> Vec<String> {
        self.queue_urls()
            .iter()
            .map(|url| url_item_id(url))
            .collect()
    }

    fn set_fail_add_multiple(&self, on: bool) {
        self.fail_add_multiple.store(on, Ordering::SeqCst);
    }

    fn set_fail_remove_range(&self, on: bool) {
        self.fail_remove_range.store(on, Ordering::SeqCst);
    }

    fn set_fail_action(&self, needle: Option<&str>) {
        *self.fail_action.lock().expect("fail action") = needle.map(str::to_owned);
    }

    fn set_action_gate(&self, needle: &str) {
        *self.action_gate.lock().expect("gate lock") = Some(needle.to_owned());
    }

    async fn wait_action_gate(&self) {
        self.action_gate_reached.notified().await;
    }

    fn release_action_gate(&self) {
        self.action_gate_release.notify_one();
    }

    fn block_add_uri_from(&self, count: usize) {
        self.add_uri_block_from.store(count, Ordering::SeqCst);
    }

    async fn wait_add_uri_gate(&self) {
        self.add_uri_reached.notified().await;
    }

    fn release_add_uri_gate(&self) {
        self.add_uri_release.add_permits(1);
    }
}

fn xml_tag_content(body: &str, tag: &str) -> Option<String> {
    let start = format!("<{tag}>");
    let end = format!("</{tag}>");
    let from = body.find(&start)? + start.len();
    let to = body[from..].find(&end)? + from;
    Some(body[from..to].to_owned())
}

fn url_item_id(url: &str) -> String {
    let after = url.split("/media/").nth(1).unwrap_or(url);
    after
        .split(['.', '?', '/'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn insert_queue_urls(queue: &mut Vec<String>, urls: Vec<String>, desired_1_based: usize) {
    if urls.is_empty() {
        return;
    }
    if desired_1_based == 0 || desired_1_based > queue.len() + 1 {
        queue.extend(urls);
    } else {
        let at = desired_1_based - 1;
        queue.splice(at..at, urls);
    }
}

fn soap_fault_body() -> String {
    "<s:Envelope><s:Body><s:Fault><detail><UPnPError><errorCode>800</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>".to_owned()
}

async fn spawn_mock_sonos() -> (u16, MockSonosLog) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock sonos");
    let port = listener.local_addr().expect("mock addr").port();
    let log = MockSonosLog::default();
    let state = (port, log.clone());

    let app = Router::new()
        .route("/ZoneGroupTopology/Control", post(mock_topology))
        .route("/MediaRenderer/AVTransport/Control", post(mock_avtransport))
        .route(
            "/MediaRenderer/GroupRenderingControl/Control",
            post(mock_group_rendering),
        )
        .with_state(state);

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, log)
}

async fn mock_topology(
    State((port, log)): State<(u16, MockSonosLog)>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    let action = headers
        .get("soapaction")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    log.record(action, body);
    let inner = if log.kitchen_grouped_with_living.load(Ordering::SeqCst) {
        format!(
            "<ZoneGroupState><ZoneGroups>\
             <ZoneGroup Coordinator=\"RINCON_LIVING\" ID=\"RINCON_LIVING:1\">\
               <ZoneGroupMember UUID=\"RINCON_LIVING\" Location=\"http://127.0.0.1:{port}/xml/device_description.xml\" ZoneName=\"Living Room\" SWGen=\"2\" SoftwareVersion=\"79.1-53290\"/>\
               <ZoneGroupMember UUID=\"RINCON_KITCHEN\" Location=\"http://127.0.0.1:{port}/xml/device_description.xml\" ZoneName=\"Kitchen\" SWGen=\"1\" SoftwareVersion=\"57.20-52090\"/>\
               <ZoneGroupMember UUID=\"RINCON_SUB\" Location=\"http://127.0.0.1:{port}/xml/device_description.xml\" ZoneName=\"Living Room\" Invisible=\"1\" SWGen=\"2\"/>\
             </ZoneGroup>\
             </ZoneGroups></ZoneGroupState>"
        )
    } else {
        format!(
            "<ZoneGroupState><ZoneGroups>\
             <ZoneGroup Coordinator=\"RINCON_LIVING\" ID=\"RINCON_LIVING:1\">\
               <ZoneGroupMember UUID=\"RINCON_LIVING\" Location=\"http://127.0.0.1:{port}/xml/device_description.xml\" ZoneName=\"Living Room\" SWGen=\"2\" SoftwareVersion=\"79.1-53290\"/>\
               <ZoneGroupMember UUID=\"RINCON_SUB\" Location=\"http://127.0.0.1:{port}/xml/device_description.xml\" ZoneName=\"Living Room\" Invisible=\"1\" SWGen=\"2\"/>\
             </ZoneGroup>\
             <ZoneGroup Coordinator=\"RINCON_KITCHEN\" ID=\"RINCON_KITCHEN:1\">\
               <ZoneGroupMember UUID=\"RINCON_KITCHEN\" Location=\"http://127.0.0.1:{port}/xml/device_description.xml\" ZoneName=\"Kitchen\" SWGen=\"1\" SoftwareVersion=\"57.20-52090\"/>\
             </ZoneGroup>\
             </ZoneGroups></ZoneGroupState>"
        )
    };
    let escaped = inner
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let xml = format!(
        "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\">\
         <s:Body><u:GetZoneGroupStateResponse xmlns:u=\"urn:schemas-upnp-org:service:ZoneGroupTopology:1\">\
         <CurrentZoneGroupState>{escaped}</CurrentZoneGroupState>\
         </u:GetZoneGroupStateResponse></s:Body></s:Envelope>"
    );
    (StatusCode::OK, [("content-type", "text/xml")], xml)
}

async fn mock_avtransport(
    State((_, log)): State<(u16, MockSonosLog)>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    let action = headers
        .get("soapaction")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let gate_matches = {
        let mut gate = log.action_gate.lock().expect("gate lock");
        if gate
            .as_deref()
            .is_some_and(|needle| action.contains(needle))
        {
            gate.take()
        } else {
            None
        }
    };
    if gate_matches.is_some() {
        log.action_gate_reached.notify_one();
        log.action_gate_release.notified().await;
    }
    if action.contains("#AddURIToQueue") {
        let count = log.add_uri_count.fetch_add(1, Ordering::SeqCst) + 1;
        if count >= log.add_uri_block_from.load(Ordering::SeqCst) {
            log.add_uri_reached.notify_one();
            let _ = log.add_uri_release.acquire().await;
        }
    }
    if action.contains("SetAVTransportURI") && body.contains("x-rincon:RINCON_LIVING") {
        log.kitchen_grouped_with_living
            .store(true, Ordering::SeqCst);
    } else if action.contains("BecomeCoordinatorOfStandaloneGroup") {
        log.kitchen_grouped_with_living
            .store(false, Ordering::SeqCst);
    }
    log.record(&action, body.clone());
    if log
        .fail_action
        .lock()
        .expect("fail action")
        .as_deref()
        .is_some_and(|needle| action.contains(needle))
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            [("content-type", "text/xml")],
            soap_fault_body(),
        );
    }
    if action.contains("AddMultipleURIsToQueue") && log.fail_add_multiple.load(Ordering::SeqCst) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            [("content-type", "text/xml")],
            soap_fault_body(),
        );
    }
    if action.contains("RemoveTrackRangeFromQueue") && log.fail_remove_range.load(Ordering::SeqCst)
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            [("content-type", "text/xml")],
            soap_fault_body(),
        );
    }
    if action.contains("RemoveAllTracksFromQueue") {
        log.queue.lock().expect("queue lock").clear();
    } else if action.contains("AddMultipleURIsToQueue") {
        let urls = xml_tag_content(&body, "EnqueuedURIs")
            .map(|raw| {
                raw.split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let pos = xml_tag_content(&body, "DesiredFirstTrackNumberEnqueued")
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(0);
        insert_queue_urls(&mut log.queue.lock().expect("queue lock"), urls, pos);
    } else if action.contains("#AddURIToQueue") {
        let url = xml_tag_content(&body, "EnqueuedURI").unwrap_or_default();
        let pos = xml_tag_content(&body, "DesiredFirstTrackNumberEnqueued")
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(0);
        insert_queue_urls(&mut log.queue.lock().expect("queue lock"), vec![url], pos);
    } else if action.contains("RemoveTrackRangeFromQueue") {
        let start = xml_tag_content(&body, "StartingIndex")
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let count = xml_tag_content(&body, "NumberOfTracks")
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if start > 0 && count > 0 {
            let mut queue = log.queue.lock().expect("queue lock");
            let from = (start - 1).min(queue.len());
            let to = (from + count).min(queue.len());
            queue.drain(from..to);
        }
    }
    let xml = if action.contains("GetTransportInfo") {
        "<s:Envelope><s:Body><u:GetTransportInfoResponse><CurrentTransportState>PLAYING</CurrentTransportState></u:GetTransportInfoResponse></s:Body></s:Envelope>".to_owned()
    } else if action.contains("GetPositionInfo") {
        let uri = log.track_uri.lock().expect("uri").clone();
        format!(
            "<s:Envelope><s:Body><u:GetPositionInfoResponse><Track>1</Track><RelTime>0:00:35</RelTime><TrackURI>{uri}</TrackURI></u:GetPositionInfoResponse></s:Body></s:Envelope>"
        )
    } else {
        "<s:Envelope><s:Body><u:OkResponse/></s:Body></s:Envelope>".to_owned()
    };
    (StatusCode::OK, [("content-type", "text/xml")], xml)
}

async fn mock_group_rendering(
    State((_, log)): State<(u16, MockSonosLog)>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    let action = headers
        .get("soapaction")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    log.record(action, body);
    let xml = if action.contains("GetGroupVolume") {
        "<s:Envelope><s:Body><u:GetGroupVolumeResponse><CurrentVolume>42</CurrentVolume></u:GetGroupVolumeResponse></s:Body></s:Envelope>"
    } else if action.contains("GetGroupMute") {
        "<s:Envelope><s:Body><u:GetGroupMuteResponse><CurrentMute>0</CurrentMute></u:GetGroupMuteResponse></s:Body></s:Envelope>"
    } else {
        "<s:Envelope><s:Body><u:OkResponse/></s:Body></s:Envelope>"
    };
    (StatusCode::OK, [("content-type", "text/xml")], xml)
}

async fn seed_local_track_meta(
    app: &TestApp,
    id: &str,
    filename: &str,
    album_id: &str,
    format: &str,
    sample_rate: i64,
    bit_depth: i64,
) {
    let music_dir = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music_dir).expect("music dir");
    let fixture = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/library/flac_full_01.flac"
    ))
    .expect("flac fixture");
    let file_path = music_dir.join(filename);
    std::fs::write(&file_path, &fixture).expect("write flac");
    let file_size = fixture.len() as i64;
    let abs = file_path.to_string_lossy().into_owned();

    app.seed(format!(
        "INSERT OR IGNORE INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('art-sonos', 'Boards of Canada', 'boards of canada', 'group', 0, 0); \
         INSERT OR IGNORE INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, \
         grouping_source, created_at, updated_at) \
         VALUES ('{album_id}', 'root-1', 'g-{album_id}', 'Geogaddi', 'geogaddi', 'art-sonos', 'manual', 0, 0); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, \
         file_format, sample_rate, bit_depth, channels, duration_seconds, ingest_source, imported_at, \
         membership_source, availability) \
         VALUES ('{id}', '{album_id}', 'root-1', '{abs}', '{filename}', 'h-{id}', {file_size}, 0, 's', \
         'Music & <Math>', 'music math', 'Geogaddi', 'geogaddi', '{format}', {sample_rate}, {bit_depth}, 2, 180.0, \
         'scan', 0, 'automatic', 'indexed');"
    ))
    .await;
}

async fn seed_local_track(app: &TestApp, id: &str, filename: &str) {
    seed_local_track_meta(app, id, filename, "alb-sonos", "flac", 44100, 16).await;
}

#[tokio::test]
async fn local_sonos_discovery_play_commands_queue_group_and_revocation() {
    let app = TestApp::start("sonos-local-e2e").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-s1", "s1.flac").await;
    seed_local_track(&app, "trk-s2", "s2.flac").await;

    let admin_auth = app.login_admin().await;
    let login = app.login_user("alice").await;
    let principal = Principal::acting_for(
        &login.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );

    // Enable local Sonos with loopback local_server_url for mock delivery test.
    let (save_st, _, save_body) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(
        save_st,
        StatusCode::OK,
        "save sonos: {}",
        String::from_utf8_lossy(&save_body)
    );

    let (mock_port, log) = spawn_mock_sonos().await;
    let service = with_loopback_sonos(&app.state().compat.speakers(), mock_port);

    // 1. Discover rooms: S2 Living Room (24-bit), S1 Kitchen (16-bit), Invisible Sub filtered out.
    let rooms = service
        .list_rooms(&principal, true)
        .await
        .expect("discover rooms");
    assert_eq!(rooms.len(), 2);
    let living = rooms
        .iter()
        .find(|r| r.coordinator_id == "RINCON_LIVING")
        .expect("living room");
    assert_eq!(living.max_bit_depth, 24);
    assert_eq!(living.generation.as_deref(), Some("S2"));
    assert_eq!(living.members.len(), 1, "invisible satellite filtered");
    let kitchen = rooms
        .iter()
        .find(|r| r.coordinator_id == "RINCON_KITCHEN")
        .expect("kitchen");
    assert_eq!(kitchen.max_bit_depth, 16);
    assert_eq!(kitchen.generation.as_deref(), Some("S1"));

    // 2. Play queue on Living Room (includes non-local track id to verify skipping).
    let view = service
        .play(
            &principal,
            &living.id,
            &[
                "trk-s1".to_owned(),
                "missing-remote-id".to_owned(),
                "trk-s2".to_owned(),
            ],
            0,
            0,
            true,
            None,
        )
        .await
        .expect("start play");
    assert_eq!(view.tracks.len(), 2);
    assert_eq!(view.skipped_count, 1);

    let actions = log.actions();
    assert!(
        actions
            .iter()
            .any(|a| a.contains("RemoveAllTracksFromQueue")),
        "actions: {actions:?}"
    );
    assert!(
        actions.iter().any(|a| a.contains("AddMultipleURIsToQueue")),
        "actions: {actions:?}"
    );
    assert!(
        actions.iter().any(|a| a.contains("SetAVTransportURI")),
        "actions: {actions:?}"
    );
    assert!(
        actions.iter().any(|a| a.contains("#Play\"")),
        "actions: {actions:?}"
    );

    // Verify DIDL-Lite double-escaped title & query token `?t=` (never in path).
    let add_body = log
        .find_body("AddMultipleURIsToQueue")
        .expect("AddMultipleURIsToQueue body");
    assert!(add_body.contains("?t="), "token must be in query string");
    assert!(
        add_body.contains("Music &amp;amp; &amp;lt;Math&amp;gt;"),
        "DIDL-Lite must be double-escaped inside SOAP body: {add_body}"
    );

    // 3. Volume command must call SnapshotGroupVolume BEFORE SetGroupVolume.
    let updated = service
        .command(
            &principal,
            &view.session_id,
            TransportCommand::SetVolume { volume: 65 },
        )
        .await
        .expect("set volume");
    assert_eq!(updated.volume, 65);
    let actions = log.actions();
    let snap_pos = actions
        .iter()
        .rposition(|a| a.contains("SnapshotGroupVolume"))
        .expect("SnapshotGroupVolume called");
    let set_pos = actions
        .iter()
        .rposition(|a| a.contains("SetGroupVolume"))
        .expect("SetGroupVolume called");
    assert!(
        snap_pos < set_pos,
        "SnapshotGroupVolume must precede SetGroupVolume"
    );

    // 4. Sync queue strictly after current track.
    let synced = service
        .update_queue(&principal, &view.session_id, &[])
        .await
        .expect("sync queue");
    assert_eq!(synced.tracks.len(), 1);
    assert!(
        log.actions()
            .iter()
            .any(|a| a.contains("RemoveTrackRangeFromQueue")),
        "sync_queue removes tail tracks"
    );

    // 5. Native grouping: refuse invisible satellite and refuse removing coordinator.
    assert!(
        service
            .set_group(
                &principal,
                &view.session_id,
                &["RINCON_LIVING".to_owned(), "RINCON_SUB".to_owned()]
            )
            .await
            .is_err(),
        "invisible satellite must be refused"
    );
    assert!(
        service
            .set_group(&principal, &view.session_id, &["RINCON_KITCHEN".to_owned()])
            .await
            .is_err(),
        "removing active coordinator must be refused"
    );
    let grouped = service
        .set_group(
            &principal,
            &view.session_id,
            &["RINCON_LIVING".to_owned(), "RINCON_KITCHEN".to_owned()],
        )
        .await
        .expect("group living + kitchen");
    assert_eq!(grouped.member_ids.len(), 2);

    // 6. Media delivery via `/sonos/s/*` with valid query token + byte range.
    let (secret, item_id) = session_first_item_secret(&service, &view.session_id)
        .await
        .expect("session");
    let media_url = sign_media_url("", &view.session_id, &secret, &item_id, "flac");
    let media_router = media_routes::routes(service.clone()).into_parts().0;
    let mut req = Request::builder()
        .method("GET")
        .uri(&media_url)
        .header(header::RANGE, "bytes=0-15")
        .body(Body::empty())
        .expect("req");
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 45_000))));
    let resp = media_router.clone().oneshot(req).await.expect("media resp");
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    // 7. Stop immediately revokes media URLs -> empty 404.
    service
        .stop(&principal, &view.session_id, false)
        .await
        .expect("stop");
    let mut req2 = Request::builder()
        .method("GET")
        .uri(&media_url)
        .body(Body::empty())
        .expect("req2");
    req2.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 45_000))));
    let resp2 = media_router.oneshot(req2).await.expect("revoked resp");
    assert_eq!(resp2.status(), StatusCode::NOT_FOUND);

    app.stop().await;
}

#[tokio::test]
async fn production_lan_guard_kill_switch_and_middleware_safety() {
    let app = TestApp::start("sonos-lan-guard").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-guard", "guard.flac").await;

    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let save_sonos = |enabled: bool, admin_only: bool| {
        let app = &app;
        let auth = admin_auth.clone();
        async move {
            let (st, _, body) = app
                .raw(
                    "PUT",
                    "/api/v3/settings/sonos",
                    &[("authorization", auth.as_str())],
                    Some(json!({
                        "local_enabled": enabled,
                        "local_admin_only": admin_only,
                        "local_seed_ips": [],
                        "local_server_url": "",
                        "cloud_enabled": false,
                        "client_id": "",
                        "client_secret": "",
                        "speaker_address": ""
                    })),
                )
                .await;
            assert_eq!(
                st,
                StatusCode::OK,
                "save sonos: {}",
                String::from_utf8_lossy(&body)
            );
        }
    };
    save_sonos(true, false).await;

    let speakers = app.state().compat.speakers();
    seed_sonos_session(&speakers, &alice.user_id, "sess-guard").await;
    // Bind track id to the seeded local track so a valid LAN request can open it.
    let (secret, item_id) = set_session_first_track(&speakers, "sess-guard", "trk-guard")
        .await
        .expect("seeded");
    let media_uri = sign_media_url("", "sess-guard", &secret, &item_id, "flac");
    let cover_uri = sign_cover_url("", "sess-guard", &secret, &item_id);
    assert!(media_uri.contains("?t="));
    assert!(cover_uri.contains("?t="));

    let full_router = droppedneedle::app::create_app(app.state().clone());
    let send_from = |uri: &str, peer: SocketAddr, extra: &[(&str, &str)]| {
        let router = full_router.clone();
        let uri = uri.to_owned();
        let extra: Vec<(String, String)> = extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        async move {
            let mut builder = Request::builder().method("GET").uri(&uri);
            for (k, v) in &extra {
                builder = builder.header(k.as_str(), v.as_str());
            }
            let mut req = builder.body(Body::empty()).expect("req");
            req.extensions_mut().insert(ConnectInfo(peer));
            let resp = router.oneshot(req).await.expect("resp");
            let status = resp.status();
            let headers = resp.headers().clone();
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .expect("body");
            (status, headers, bytes)
        }
    };

    // 1. Production LanOnlyPort1400 rejects loopback, public IP, and untrusted forwarded headers.
    let (st, _, body) = send_from(&media_uri, SocketAddr::from(([127, 0, 0, 1], 40000)), &[]).await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "loopback rejected in prod LAN mode"
    );
    assert!(body.is_empty());

    let (st, _, _) = send_from(&media_uri, SocketAddr::from(([203, 0, 113, 5], 40000)), &[]).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "public IP rejected");

    for hdr in [
        "x-forwarded-for",
        "forwarded",
        "x-real-ip",
        "cf-connecting-ip",
    ] {
        let (st, _, _) = send_from(
            &media_uri,
            SocketAddr::from(([192, 168, 1, 50], 40000)),
            &[(hdr, "192.168.1.99")],
        )
        .await;
        assert_eq!(
            st,
            StatusCode::NOT_FOUND,
            "untrusted forwarded header {hdr} rejected"
        );
    }

    // 2. Valid RFC 1918 peer without forwarded headers is admitted.
    let (st, _, bytes) = send_from(
        &media_uri,
        SocketAddr::from(([192, 168, 1, 50], 40000)),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "RFC 1918 peer admitted");
    assert!(!bytes.is_empty());

    // 3. Unknown `/sonos/*` returns empty 404 (not JSON / not SPA HTML).
    let (st, _, body) = send_from(
        "/sonos/s/nonexistent/media/foo.flac",
        SocketAddr::from(([192, 168, 1, 50], 40000)),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(body.is_empty(), "unknown /sonos/* must return empty 404");

    // 4. Kill-switch: saving local_enabled = false immediately revokes session via Effect::SonosSettingsChanged!
    save_sonos(false, false).await;
    let (st, _, body) = send_from(
        &media_uri,
        SocketAddr::from(([192, 168, 1, 50], 40000)),
        &[],
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "kill-switch immediately drops session"
    );
    assert!(body.is_empty());
    assert_eq!(
        active_session_count(&speakers).await,
        0,
        "Effect::SonosSettingsChanged must clear active LAN sessions"
    );
    // Both transports off: speaker API returns 409 SPEAKERS_DISABLED, status stays 200.
    let (st, _, body) = app
        .raw(
            "GET",
            "/api/v3/sonos/rooms",
            &[("authorization", alice.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let disabled: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(disabled["error"]["code"], json!("SPEAKERS_DISABLED"));
    let (st, _, _) = app
        .raw(
            "GET",
            "/api/v3/sonos/status",
            &[("authorization", alice.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    // 5. Re-enable and verify user deletion revocation.
    save_sonos(true, false).await;
    seed_sonos_session(&speakers, &alice.user_id, "sess-del").await;
    let del_uri = sign_media_url("", "sess-del", &[0x5Au8; 32], "item-sess-del", "flac");
    let (del_st, _, _) = app
        .raw(
            "DELETE",
            &format!("/api/v3/admin/users/{}", alice.user_id),
            &[("authorization", admin_auth.as_str())],
            None,
        )
        .await;
    assert_eq!(del_st, StatusCode::NO_CONTENT);
    let (st, _, _) = send_from(&del_uri, SocketAddr::from(([192, 168, 1, 50], 40000)), &[]).await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "deleted user revoked immediately"
    );

    // 6. Verify admin-only toggle restricts non-curators.
    let bob = app.login_user("bob").await;
    save_sonos(true, true).await;
    let (st, _, _) = app
        .raw(
            "GET",
            "/api/v3/sonos/rooms",
            &[("authorization", bob.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 7. Verify API keys (`dnk_`) are denied on `/api/v3/sonos/*` and `/api/v3/settings/sonos`.
    let (key_st, _, key_bytes) = app
        .raw(
            "POST",
            "/api/v3/admin/api-keys",
            &[("authorization", admin_auth.as_str())],
            Some(json!({"name": "sonos-deny-test", "scope": "read_only", "expiry": "never"})),
        )
        .await;
    assert_eq!(key_st, StatusCode::CREATED);
    let key_json: serde_json::Value = serde_json::from_slice(&key_bytes).expect("key json");
    let bearer = format!("Bearer {}", key_json["token"].as_str().expect("token"));
    let (st1, _, _) = app
        .raw(
            "GET",
            "/api/v3/sonos/status",
            &[("authorization", bearer.as_str())],
            None,
        )
        .await;
    assert_eq!(
        st1,
        StatusCode::FORBIDDEN,
        "dnk_ key denied on /api/v3/sonos"
    );
    let (st2, _, _) = app
        .raw(
            "GET",
            "/api/v3/settings/sonos",
            &[("authorization", bearer.as_str())],
            None,
        )
        .await;
    assert_eq!(
        st2,
        StatusCode::FORBIDDEN,
        "dnk_ key denied on /api/v3/settings/sonos"
    );

    app.stop().await;
}

/// Verify `?t=<secret>` never leaks into tracing spans/logs and `/sonos/*`
/// preserves `503 Retry-After` with an empty body (never 507/JSON clobber).
#[tokio::test]
async fn middleware_redacts_query_token_and_preserves_sonos_503() {
    #[derive(Clone, Default)]
    struct LogSink(Arc<Mutex<String>>);

    struct FieldCapture<'a>(&'a mut String);
    impl tracing::field::Visit for FieldCapture<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(&format!("{}={:?} ", field.name(), value));
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push_str(&format!("{}={} ", field.name(), value));
        }
    }

    struct CaptureLayer(LogSink);
    impl<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>>
        tracing_subscriber::Layer<S> for CaptureLayer
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            _id: &tracing::span::Id,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut out = self.0.0.lock().expect("sink");
            attrs.record(&mut FieldCapture(&mut out));
        }
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut out = self.0.0.lock().expect("sink");
            event.record(&mut FieldCapture(&mut out));
        }
    }

    let sink = LogSink::default();
    let subscriber = tracing_subscriber::registry().with(CaptureLayer(sink.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);

    // Simulate low free disk space (0 bytes) to prove `/sonos/*` skips disk_is_full / 507 clobber!
    let boundary = Boundary::new(
        Arc::new(crate::common::FixedIdGenerator::new("req-sonos-1")),
        Arc::new(|| Some(0)),
        |_, _, _, _, _| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    );
    let router = Router::new()
        .route(
            "/sonos/s/sess1/media/item1.flac",
            get(|| async {
                let mut resp = StatusCode::SERVICE_UNAVAILABLE.into_response();
                resp.headers_mut()
                    .insert(header::RETRY_AFTER, header::HeaderValue::from_static("2"));
                resp
            }),
        )
        .layer(from_fn_with_state(boundary, request_scope));

    let secret_token = "SUPER_SECRET_SONOS_TOKEN_99999";
    let uri = format!("/sonos/s/sess1/media/item1.flac?t={secret_token}");
    let resp = router
        .oneshot(
            Request::builder()
                .uri(&uri)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");

    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );
    let body = axum::body::to_bytes(resp.into_body(), 1024)
        .await
        .expect("body");
    assert!(body.is_empty(), "503 on /sonos/* must have empty body");

    let captured = sink.0.lock().expect("sink").clone();
    assert!(
        !captured.contains(secret_token),
        "query token leaked into logs: {captured}"
    );
    assert!(
        captured.contains("/sonos/s/sess1/media/item1.flac"),
        "path should still be logged: {captured}"
    );
    let _ = LanOnlyPort1400;
}

/// Manual test clock for deterministic TTL expiry tests (no sleeps).
struct TestClock(AtomicI64);

impl TestClock {
    fn new(now_ms: i64) -> Self {
        Self(AtomicI64::new(now_ms))
    }
    fn advance_ms(&self, delta_ms: i64) {
        self.0.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

async fn saw_sonos_end(sub: &mut Subscription, reason: &str) -> bool {
    let needle = format!("\"reason\":\"{reason}\"");
    while let Ok(Some(frame)) = tokio::time::timeout(Duration::from_millis(50), sub.next()).await {
        if frame.name() == "sonos_end" && frame.data().contains(&needle) {
            return true;
        }
    }
    false
}

/// Cover TTL expiry via TestClock, room takeover + SonosEnd, foreign
/// `x-rincon-queue:RINCON_OTHER#0` external takeover, honest `release_only`
/// keeping media alive, and session/global-queue bounds without dropping
/// existing sessions on capacity failure.
#[tokio::test]
async fn sonos_ttl_takeover_external_release_and_bounds() {
    let app = TestApp::start("sonos-lifecycle-bounds").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-l1", "l1.flac").await;
    seed_local_track(&app, "trk-l2", "l2.flac").await;

    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let bob = app.login_user("bob").await;
    let alice_p = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    let bob_p = Principal::acting_for(
        &bob.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("bob".to_owned()),
    );

    let (save_st, _, _) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(save_st, StatusCode::OK);

    let (mock_port, log) = spawn_mock_sonos().await;
    let clock = Arc::new(TestClock::new(1_700_000_000_000));
    let service = with_loopback_sonos_custom(
        &app.state().compat.speakers(),
        mock_port,
        clock.clone(),
        app.state().media.whole_files.clone(),
    );

    let mut alice_events = app.state().events.subscribe(&alice.user_id);

    // 1. Alice starts paused session on Living Room; advance TestClock past PAUSED_IDLE_TTL_MS.
    let s1 = service
        .play(
            &alice_p,
            "lan:RINCON_LIVING",
            &["trk-l1".to_owned()],
            0,
            0,
            false,
            None,
        )
        .await
        .expect("alice play");
    let (_sec1, item1) = session_first_item_secret(&service, &s1.session_id)
        .await
        .expect("secret");
    clock.advance_ms(PAUSED_IDLE_TTL_MS + 1_000);
    // verify_session_item on expired session must deny AND clean up + emit SonosEnd("expired").
    assert!(
        service
            .verify_session_item(&s1.session_id, &item1, "media", "bad")
            .await
            .is_none()
    );
    assert_eq!(active_session_count(&service).await, 0);
    assert!(
        saw_sonos_end(&mut alice_events, "expired").await,
        "expired session must emit SonosEnd(expired)"
    );

    // 2. Alice starts on Living Room, Bob takes over Living Room -> Alice gets SonosEnd("taken_over").
    let _s2 = service
        .play(
            &alice_p,
            "lan:RINCON_LIVING",
            &["trk-l1".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .expect("alice play 2");
    let _bob_sess = service
        .play(
            &bob_p,
            "lan:RINCON_LIVING",
            &["trk-l2".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .expect("bob takeover");
    assert!(
        saw_sonos_end(&mut alice_events, "taken_over").await,
        "takeover must emit SonosEnd(taken_over)"
    );

    // 3. Foreign `x-rincon-queue:RINCON_OTHER#0` triggers external takeover on poller tick.
    let mut bob_events = app.state().events.subscribe(&bob.user_id);
    log.set_track_uri("x-rincon-queue:RINCON_OTHER#0");
    poll_local_sessions_once(&service).await;
    assert_eq!(
        active_session_count(&service).await,
        0,
        "foreign x-rincon-queue URI must end session as external takeover"
    );
    assert!(
        saw_sonos_end(&mut bob_events, "external").await,
        "external takeover must emit SonosEnd(external)"
    );
    log.set_track_uri("x-rincon-queue:RINCON_LIVING#0");

    // 4. Honest `release_only = true`: browser drops active_session_for while media URL stays alive!
    let rel_sess = service
        .play(
            &alice_p,
            "lan:RINCON_LIVING",
            &["trk-l1".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .expect("alice play release");
    let (rel_sec, rel_item) = session_first_item_secret(&service, &rel_sess.session_id)
        .await
        .expect("rel secret");
    service
        .stop(&alice_p, &rel_sess.session_id, true)
        .await
        .expect("release");
    assert!(
        service.active_session_for(&alice_p).await.is_none(),
        "released session must clear browser active_session_for"
    );
    let rel_uri = sign_media_url("", &rel_sess.session_id, &rel_sec, &rel_item, "flac");
    let media_router = media_routes::routes(service.clone()).into_parts().0;
    let mut req = Request::builder()
        .method("GET")
        .uri(&rel_uri)
        .body(Body::empty())
        .expect("req");
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 45_000))));
    let resp = media_router.oneshot(req).await.expect("resp");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "released session must keep media URL alive so speaker finishes queue"
    );
    service
        .stop(&alice_p, &rel_sess.session_id, false)
        .await
        .expect("final stop");

    // 5. MAX_SESSIONS capacity failure must NOT drop existing sessions.
    for i in 0..MAX_SESSIONS {
        seed_sonos_session_with_tracks(
            &service,
            &format!("other-user-{i}"),
            &format!("cap-sess-{i}"),
            &format!("lan:RINCON_CAP_{i}"),
            1,
        )
        .await;
    }
    let cap_err = service
        .play(
            &alice_p,
            "lan:RINCON_LIVING",
            &["trk-l1".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .expect_err("must hit MAX_SESSIONS");
    assert!(matches!(cap_err, SpeakerError::Capacity(_)));
    assert_eq!(
        active_session_count(&service).await,
        MAX_SESSIONS,
        "failed capacity check must not drop existing sessions"
    );

    app.stop().await;
}

/// Cover restricted-user `MAY_PLAY` allow/deny on BOTH `/media/` AND `/cover/`,
/// trusted-proxy XFF admission/rejection, `local_admin_only` session revocation,
/// viewer-aware `IntegrationStatus.speakers`, user-delete `active_session_count == 0`,
/// and IP omission on user `/api/v3/sonos/rooms`.
#[tokio::test]
async fn sonos_restricted_may_play_trusted_proxy_and_admin_only() {
    let app = TestApp::start("sonos-rbac-proxy").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track_meta(
        &app,
        "trk-allow",
        "allow.flac",
        "alb-allow",
        "flac",
        44100,
        16,
    )
    .await;
    seed_local_track_meta(&app, "trk-deny", "deny.flac", "alb-deny", "flac", 44100, 16).await;
    // Plant a real cover file in the music folder so album_cover serves bytes on allowed album.
    let cover_path = music.join("cover.jpg");
    // Minimal 1x1 JPEG bytes
    let tiny_jpg: &[u8] = &[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06,
        0x05, 0x08, 0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0A, 0x0C, 0x14, 0x0D, 0x0C, 0x0B, 0x0B,
        0x0C, 0x19, 0x12, 0x13, 0x0F, 0x14, 0x1D, 0x1A, 0x1F, 0x1E, 0x1D, 0x1A, 0x1C, 0x1C, 0x20,
        0x24, 0x2E, 0x27, 0x20, 0x22, 0x2C, 0x23, 0x1C, 0x1C, 0x28, 0x37, 0x29, 0x2C, 0x30, 0x31,
        0x34, 0x34, 0x34, 0x1F, 0x27, 0x39, 0x3D, 0x38, 0x32, 0x3C, 0x2E, 0x33, 0x34, 0x32, 0xFF,
        0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00,
        0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x09, 0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x08,
        0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xD2, 0xCF, 0x20, 0xFF, 0xD9,
    ];
    std::fs::write(&cover_path, tiny_jpg).expect("write cover");
    let cover_abs = cover_path.to_string_lossy().into_owned();
    app.seed(format!(
        "INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, version, updated_at) \
         VALUES ('alb-allow', 'folder', '{cover_abs}', 'h-allow', 1, 0), \
                ('alb-deny', 'folder', '{cover_abs}', 'h-deny', 1, 0);"
    ))
    .await;

    let admin_auth = app.login_admin().await;
    let restricted = app.login_user("restricted_listener").await;
    // Switch user library setting to restricted ('own' + adds_need_approval = 1) and grant ONLY alb-allow.
    app.seed(format!(
        "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{}'; \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('{}', 'alb-allow', 'added', 0);",
        restricted.user_id, restricted.user_id
    ))
    .await;

    let save_sonos = |enabled: bool, admin_only: bool| {
        let app = &app;
        let auth = admin_auth.clone();
        async move {
            let (st, _, _) = app
                .raw(
                    "PUT",
                    "/api/v3/settings/sonos",
                    &[("authorization", auth.as_str())],
                    Some(json!({
                        "local_enabled": enabled,
                        "local_admin_only": admin_only,
                        "local_seed_ips": [],
                        "local_server_url": "http://192.168.1.10:8688",
                        "cloud_enabled": false,
                        "client_id": "",
                        "client_secret": "",
                        "speaker_address": ""
                    })),
                )
                .await;
            assert_eq!(st, StatusCode::OK);
        }
    };
    save_sonos(true, false).await;

    // 1. Restricted MAY_PLAY on BOTH /media/ and /cover/ + Cache-Control: private, no-store.
    let speakers = app.state().compat.speakers();
    seed_sonos_session(&speakers, &restricted.user_id, "sess-allow").await;
    let (sec_a, item_a) =
        set_session_first_track_with_album(&speakers, "sess-allow", "trk-allow", "alb-allow")
            .await
            .expect("allow");
    seed_sonos_session(&speakers, &restricted.user_id, "sess-deny").await;
    let (sec_d, item_d) =
        set_session_first_track_with_album(&speakers, "sess-deny", "trk-deny", "alb-deny")
            .await
            .expect("deny");

    let trusted = TrustedProxies::parse("10.0.0.1").expect("trusted");
    let proxied = with_trusted_proxies(&speakers, trusted);
    let media_router = media_routes::routes(proxied).into_parts().0;

    let fetch = |uri: String, peer: SocketAddr, xff: Option<&str>| {
        let router = media_router.clone();
        let xff = xff.map(str::to_owned);
        async move {
            let mut b = Request::builder().method("GET").uri(&uri);
            if let Some(x) = xff {
                b = b.header("x-forwarded-for", x);
            }
            let mut req = b.body(Body::empty()).expect("req");
            req.extensions_mut().insert(ConnectInfo(peer));
            router.oneshot(req).await.expect("resp")
        }
    };

    let allow_media = sign_media_url("", "sess-allow", &sec_a, &item_a, "flac");
    let allow_cover = sign_cover_url("", "sess-allow", &sec_a, &item_a);
    let deny_media = sign_media_url("", "sess-deny", &sec_d, &item_d, "flac");
    let deny_cover = sign_cover_url("", "sess-deny", &sec_d, &item_d);

    let lan_peer = SocketAddr::from(([192, 168, 1, 50], 45_000));
    assert_eq!(
        fetch(allow_media.clone(), lan_peer, None).await.status(),
        StatusCode::OK
    );
    let cover_resp = fetch(allow_cover, lan_peer, None).await;
    assert_eq!(cover_resp.status(), StatusCode::OK);
    assert_eq!(
        cover_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        fetch(deny_media, lan_peer, None).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fetch(deny_cover, lan_peer, None).await.status(),
        StatusCode::NOT_FOUND
    );

    // 2. Trusted proxy `10.0.0.1`: public XFF rejected (404), private LAN XFF admitted (200).
    let proxy_peer = SocketAddr::from(([10, 0, 0, 1], 45_000));
    assert_eq!(
        fetch(allow_media.clone(), proxy_peer, Some("203.0.113.5"))
            .await
            .status(),
        StatusCode::NOT_FOUND,
        "trusted proxy forwarding public IP must be rejected"
    );
    assert_eq!(
        fetch(allow_media.clone(), proxy_peer, Some("192.168.1.50"))
            .await
            .status(),
        StatusCode::OK,
        "trusted proxy forwarding RFC 1918 LAN IP must be admitted"
    );

    // 3. Flipping `local_admin_only = true` revokes active non-curator sessions AND
    // updates viewer-aware `GET /api/v3/home/integration-status`.
    save_sonos(true, true).await;
    assert_eq!(
        active_session_count(&speakers).await,
        0,
        "local_admin_only=true must revoke active non-curator sessions"
    );
    let (u_st, _, u_body) = app
        .raw(
            "GET",
            "/api/v3/home/integration-status",
            &[("authorization", restricted.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(u_st, StatusCode::OK);
    let u_json: serde_json::Value = serde_json::from_slice(&u_body).expect("json");
    assert_eq!(
        u_json["speakers"],
        json!(false),
        "non-curator must see speakers=false when local_admin_only=true"
    );
    let (a_st, _, a_body) = app
        .raw(
            "GET",
            "/api/v3/home/integration-status",
            &[("authorization", admin_auth.as_str())],
            None,
        )
        .await;
    assert_eq!(a_st, StatusCode::OK);
    let a_json: serde_json::Value = serde_json::from_slice(&a_body).expect("json");
    assert_eq!(
        a_json["speakers"],
        json!(true),
        "admin must still see speakers=true when local_admin_only=true"
    );
    for path in ["/api/v3/home", "/api/v3/discover"] {
        let (st, _, body) = app
            .raw("GET", path, &[("authorization", admin_auth.as_str())], None)
            .await;
        assert_eq!(st, StatusCode::OK, "{path} as admin");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(
            json["integration_status"]["speakers"],
            json!(true),
            "{path} must show speakers=true to curators when local_admin_only=true"
        );
        let (st, _, body) = app
            .raw(
                "GET",
                path,
                &[("authorization", restricted.authorization.as_str())],
                None,
            )
            .await;
        assert_eq!(st, StatusCode::OK, "{path} as user");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(
            json["integration_status"]["speakers"],
            json!(false),
            "{path} must show speakers=false to non-curators when local_admin_only=true"
        );
    }

    // 4. User deletion clears `active_session_count` to 0 via the real poller loop.
    save_sonos(true, false).await;
    seed_sonos_session(&speakers, &restricted.user_id, "sess-userdel").await;
    assert_eq!(active_session_count(&speakers).await, 1);
    let (del_st, _, _) = app
        .raw(
            "DELETE",
            &format!("/api/v3/admin/users/{}", restricted.user_id),
            &[("authorization", admin_auth.as_str())],
            None,
        )
        .await;
    assert_eq!(del_st, StatusCode::NO_CONTENT);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while active_session_count(&speakers).await != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "poller loop must revoke deleted user's active speaker session"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // 5. User `/api/v3/sonos/rooms` omits BOTH room ip and members[].ip against a
    // real loopback room while admin discover still returns IPs.
    let (mock_port, _log) = spawn_mock_sonos().await;
    let loopback = with_loopback_sonos(&speakers, mock_port);
    let principal = crate::common::auth::test_principal(
        "admin-sonos-http",
        Role::Admin,
        "sess-sonos-http",
        SessionKind::Standard,
    );
    let raw_rooms = loopback
        .list_rooms(&principal, true)
        .await
        .expect("raw loopback rooms");
    assert!(raw_rooms.len() >= 2, "loopback discovery must find rooms");
    assert!(
        raw_rooms.iter().all(|r| r.coordinator_ip.is_some()),
        "raw rooms must carry coordinator IPs"
    );
    assert!(
        raw_rooms
            .iter()
            .all(|r| r.members.iter().all(|m| m.ip.is_some())),
        "raw rooms must carry member IPs"
    );
    let router = droppedneedle_compat::speakers::http::routes()
        .with_state(loopback)
        .into_router();
    let router = crate::common::auth::with_test_principal(router, principal);
    let rooms_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v3/sonos/rooms")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("rooms resp");
    assert_eq!(rooms_resp.status(), StatusCode::OK);
    let rooms_bytes = axum::body::to_bytes(rooms_resp.into_body(), 1 << 20)
        .await
        .expect("body");
    let rooms_json: serde_json::Value = serde_json::from_slice(&rooms_bytes).expect("json");
    let rooms = rooms_json["rooms"].as_array().expect("rooms array");
    assert_eq!(
        rooms.len(),
        raw_rooms.len(),
        "user rooms endpoint must return real discovered rooms"
    );
    for room in rooms {
        assert!(
            room.get("coordinator_ip")
                .is_none_or(serde_json::Value::is_null),
            "room coordinator_ip must be omitted: {room}"
        );
        for member in room["members"].as_array().expect("members") {
            assert!(
                member.get("ip").is_none_or(serde_json::Value::is_null),
                "member ip must be omitted: {member}"
            );
        }
    }
    let discover_resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v3/sonos/local/discover")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("discover resp");
    assert_eq!(discover_resp.status(), StatusCode::OK);
    let discover_bytes = axum::body::to_bytes(discover_resp.into_body(), 1 << 20)
        .await
        .expect("body");
    let discover_json: serde_json::Value = serde_json::from_slice(&discover_bytes).expect("json");
    let discovered = discover_json["rooms"].as_array().expect("rooms array");
    assert!(!discovered.is_empty());
    assert!(
        discovered
            .iter()
            .all(|room| room["coordinator_ip"].as_str().is_some()),
        "admin discover must preserve coordinator IPs: {discover_json}"
    );
    assert!(
        discovered.iter().all(|room| room["members"]
            .as_array()
            .expect("members")
            .iter()
            .all(|member| member["ip"].as_str().is_some())),
        "admin discover must preserve member IPs: {discover_json}"
    );

    app.stop().await;
}

/// Cover >16-track async enqueue + non-empty `sync_queue` additions, mixed
/// S1+S2 grouping bit-depth drop & ungroup restoration, and converted track
/// `503 Retry-After: 2` through `WholeFiles`.
#[tokio::test]
async fn sonos_mixed_s1_grouping_async_batches_and_converted_503() {
    struct BusyConverter;
    impl WholeConverter for BusyConverter {
        fn available(&self) -> bool {
            true
        }
        fn convert(
            &self,
            _source: std::fs::File,
            _target: Target,
            _part_path: PathBuf,
            _max_output_bytes: u64,
        ) -> Pin<Box<dyn Future<Output = Result<(), WholeError>> + Send>> {
            Box::pin(async { Err(WholeError::Capacity) })
        }
    }

    let app = TestApp::start("sonos-s1-batch-503").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    // Seed 20 tracks: first is 24-bit/48kHz FLAC (direct on S2, converted on S1/mixed).
    seed_local_track_meta(&app, "trk-b0", "b0.flac", "alb-batch", "flac", 48000, 24).await;
    let mut all_ids = vec!["trk-b0".to_owned()];
    for i in 1..20 {
        let id = format!("trk-b{i}");
        seed_local_track_meta(
            &app,
            &id,
            &format!("b{i}.flac"),
            "alb-batch",
            "flac",
            44100,
            16,
        )
        .await;
        all_ids.push(id);
    }

    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let alice_p = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    let (save_st, _, _) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(save_st, StatusCode::OK);

    let (mock_port, log) = spawn_mock_sonos().await;
    let busy_whole = Arc::new(WholeFiles::with_converter(
        app.config.root_app_dir.join("speaker-audio-test"),
        SPEAKER_CACHE_BYTES,
        1024,
        Arc::new(TranscodeGate::new()),
        Arc::new(BusyConverter),
        Arc::new(|_| Some(1024 * 1024 * 1024)),
    ));
    let service = with_loopback_sonos_custom(
        &app.state().compat.speakers(),
        mock_port,
        app.state().auth.users.clock.clone(),
        busy_whole,
    );

    // 1. Play 20 tracks on S2 Living Room: initial 16 + async remaining 4 batches.
    let view = service
        .play(&alice_p, "lan:RINCON_LIVING", &all_ids, 0, 0, true, None)
        .await
        .expect("play 20");
    assert_eq!(view.max_bit_depth, 24);
    assert!(!view.tracks[0].converted, "24-bit FLAC is direct on S2");
    // Wait with a deadline for the async 2nd batch (4 remaining tracks) and assert
    // exact Q:0 length/contents.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while log.queue_urls().len() != 20 || log.count_action("AddMultipleURIsToQueue") < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "20-track async enqueue did not finish: queue={} batches={}",
            log.queue_urls().len(),
            log.count_action("AddMultipleURIsToQueue")
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        log.queue_item_ids(),
        view.tracks
            .iter()
            .map(|t| t.item_id.clone())
            .collect::<Vec<_>>(),
        "Q:0 must contain exactly the local queue in order"
    );

    // 2. Non-empty `sync_queue` replacement after current track adds new tracks cleanly.
    let synced = service
        .update_queue(
            &alice_p,
            &view.session_id,
            &["trk-b1".to_owned(), "trk-b2".to_owned()],
        )
        .await
        .expect("sync non-empty");
    assert_eq!(synced.tracks.len(), 3);
    assert!(log.count_action("RemoveTrackRangeFromQueue") >= 1);

    // 3. Group S1 Kitchen with S2 Living Room -> max_bit_depth drops to 16 & 24-bit track flips to converted!
    let remove_before = log.count_action("RemoveTrackRangeFromQueue");
    let add_before = log.count_action("AddMultipleURIsToQueue");
    let grouped = service
        .set_group(
            &alice_p,
            &view.session_id,
            &["RINCON_LIVING".to_owned(), "RINCON_KITCHEN".to_owned()],
        )
        .await
        .expect("group mixed");
    assert_eq!(grouped.max_bit_depth, 16);
    assert!(
        grouped.tracks[0].converted,
        "24-bit FLAC must convert once S1 Kitchen joins group"
    );
    assert_eq!(grouped.tracks[0].target_bits, 16);
    assert!(
        log.count_action("RemoveTrackRangeFromQueue") > remove_before,
        "grouping bit-depth change must call sync_queue to trim Q:0"
    );
    assert!(
        log.count_action("AddMultipleURIsToQueue") > add_before,
        "grouping bit-depth change must call sync_queue to re-add tail"
    );
    assert_eq!(
        log.queue_item_ids(),
        grouped
            .tracks
            .iter()
            .map(|t| t.item_id.clone())
            .collect::<Vec<_>>(),
        "Q:0 must match the resynced local queue after grouping"
    );

    // Fetching that now-converted track while WholeFiles returns retryable Capacity yields 503 Retry-After: 2!
    let (sec, item_id) = session_first_item_secret(&service, &view.session_id)
        .await
        .expect("secret");
    let media_uri = sign_media_url("", &view.session_id, &sec, &item_id, "flac");
    let media_router = media_routes::routes(service.clone()).into_parts().0;
    let mut req = Request::builder()
        .method("GET")
        .uri(&media_uri)
        .body(Body::empty())
        .expect("req");
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 45_000))));
    let resp = media_router.oneshot(req).await.expect("resp");
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );

    // 4. Ungroup S1 Kitchen -> max_bit_depth returns to 24 & 24-bit track goes back to direct!
    let ungrouped = service
        .set_group(&alice_p, &view.session_id, &["RINCON_LIVING".to_owned()])
        .await
        .expect("ungroup");
    assert_eq!(ungrouped.max_bit_depth, 24);
    assert!(!ungrouped.tracks[0].converted);

    service
        .stop(&alice_p, &view.session_id, false)
        .await
        .expect("stop");
    app.stop().await;
}

/// Regression: cancelling a fallback `AddURIToQueue` loop mid-batch records the
/// exact accepted count so `sync_queue()` trims Q:0 to match the local queue.
#[tokio::test]
async fn sonos_cancelled_fallback_enqueue_keeps_q0_in_sync() {
    let app = TestApp::start("sonos-cancel-enqueue").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    let mut all_ids = Vec::new();
    for i in 0..30 {
        let id = format!("trk-c{i}");
        seed_local_track_meta(
            &app,
            &id,
            &format!("c{i}.flac"),
            "alb-cancel",
            "flac",
            44100,
            16,
        )
        .await;
        all_ids.push(id);
    }
    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let alice_p = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    let (save_st, _, _) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(save_st, StatusCode::OK);

    let (mock_port, log) = spawn_mock_sonos().await;
    log.set_fail_add_multiple(true);
    // Initial 16 fallback calls + 3rd background item blocks.
    log.block_add_uri_from(19);
    let service = with_loopback_sonos(&app.state().compat.speakers(), mock_port);

    let view = service
        .play(&alice_p, "lan:RINCON_LIVING", &all_ids, 0, 0, true, None)
        .await
        .expect("play 30");
    tokio::time::timeout(Duration::from_secs(2), log.wait_add_uri_gate())
        .await
        .expect("background fallback enqueue must reach the gate");

    let release_log = log.clone();
    let releaser = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(5)).await;
            release_log.release_add_uri_gate();
        }
    });
    let synced = service
        .update_queue(
            &alice_p,
            &view.session_id,
            &[all_ids[1].clone(), all_ids[2].clone()],
        )
        .await
        .expect("sync queue during cancelled fallback");
    releaser.abort();
    let _ = releaser.await;

    assert_eq!(synced.tracks.len(), 3);
    let mock_ids = log.queue_item_ids();
    let local_ids: Vec<String> = synced.tracks.iter().map(|t| t.item_id.clone()).collect();
    assert_eq!(
        mock_ids, local_ids,
        "Q:0 length and positions must match local queue after partial fallback cancel"
    );
    service
        .stop(&alice_p, &view.session_id, false)
        .await
        .expect("stop");
    app.stop().await;
}

/// Regression: a poller tick while `load_and_play()` is in flight must not
/// treat the pending pre-inserted session as an external takeover.
#[tokio::test]
async fn sonos_poller_skips_pending_session_during_load_and_play() {
    let app = TestApp::start("sonos-poller-pending").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-pending", "pending.flac").await;
    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let alice_p = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    let (save_st, _, _) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(save_st, StatusCode::OK);

    let (mock_port, log) = spawn_mock_sonos().await;
    log.set_action_gate("RemoveAllTracksFromQueue");
    let service = with_loopback_sonos(&app.state().compat.speakers(), mock_port);

    let play_service = service.clone();
    let play_principal = alice_p.clone();
    let play_task = tokio::spawn(async move {
        play_service
            .play(
                &play_principal,
                "lan:RINCON_LIVING",
                &["trk-pending".to_owned()],
                0,
                0,
                true,
                None,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), log.wait_action_gate())
        .await
        .expect("load_and_play must reach RemoveAllTracksFromQueue");

    assert_eq!(active_session_count(&service).await, 1);
    assert!(
        service.active_session_for(&alice_p).await.is_none(),
        "pending session must not be visible as active"
    );
    log.set_track_uri("x-rincon-queue:RINCON_OTHER#0");
    poll_local_sessions_once(&service).await;
    assert_eq!(
        active_session_count(&service).await,
        1,
        "poller must skip !ready pending session instead of killing it as external takeover"
    );
    log.set_track_uri("x-rincon-queue:RINCON_LIVING#0");
    log.release_action_gate();
    let view = play_task.await.expect("join").expect("play completes");
    assert_eq!(
        service
            .active_session_for(&alice_p)
            .await
            .map(|s| s.session_id),
        Some(view.session_id.clone())
    );
    service
        .stop(&alice_p, &view.session_id, false)
        .await
        .expect("stop");
    app.stop().await;
}

/// Regression: dropping `play()` mid-`load_and_play` cleans the pending
/// session slot, stops the speaker, and wakes the poller.
#[tokio::test]
async fn sonos_cancelled_play_cleans_pending_session_and_stops_speaker() {
    let app = TestApp::start("sonos-cancel-play").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-cancel-play", "cancel-play.flac").await;
    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let alice_p = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    let (save_st, _, _) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(save_st, StatusCode::OK);

    let (mock_port, log) = spawn_mock_sonos().await;
    log.set_action_gate("AddMultipleURIsToQueue");
    let service = with_loopback_sonos(&app.state().compat.speakers(), mock_port);

    let play_service = service.clone();
    let play_principal = alice_p.clone();
    let play_task = tokio::spawn(async move {
        play_service
            .play(
                &play_principal,
                "lan:RINCON_LIVING",
                &["trk-cancel-play".to_owned()],
                0,
                0,
                true,
                None,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), log.wait_action_gate())
        .await
        .expect("load_and_play must reach AddMultipleURIsToQueue");
    assert_eq!(active_session_count(&service).await, 1);
    play_task.abort();
    let _ = play_task.await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while active_session_count(&service).await != 0 || log.count_action("Stop") == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "cancelled play must clean pending session and stop the speaker"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(log.count_action("Stop") >= 1);
    log.release_action_gate();
    app.stop().await;
}

/// Regression: post-mutation `load_and_play` failure tears the speaker down
/// with `stop_speaker = true` and cleans the pending session slot.
#[tokio::test]
async fn sonos_load_failure_stops_speaker_and_cleans_pending() {
    let app = TestApp::start("sonos-load-fail").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-load-fail", "load-fail.flac").await;
    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let alice_p = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    let (save_st, _, _) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(save_st, StatusCode::OK);

    let (mock_port, log) = spawn_mock_sonos().await;
    log.set_fail_action(Some("SetAVTransportURI"));
    let service = with_loopback_sonos(&app.state().compat.speakers(), mock_port);
    let err = service
        .play(
            &alice_p,
            "lan:RINCON_LIVING",
            &["trk-load-fail".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SpeakerError::Unreachable(_)), "{err:?}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while active_session_count(&service).await != 0 || log.count_action("Stop") == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "failed load must clean pending session and stop the speaker"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(log.count_action("Stop") >= 1);
    app.stop().await;
}

/// Regression: `set_group()` must not commit queue tracks/version when
/// `sync_queue()` fails, and retrying commits once sync succeeds.
#[tokio::test]
async fn sonos_set_group_sync_failure_keeps_queue_and_retry_commits() {
    let app = TestApp::start("sonos-group-sync-fail").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track_meta(&app, "trk-g1", "g1.flac", "alb-group", "flac", 48000, 24).await;
    seed_local_track_meta(&app, "trk-g2", "g2.flac", "alb-group", "flac", 44100, 16).await;
    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let alice_p = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    let (save_st, _, _) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(save_st, StatusCode::OK);

    let (mock_port, log) = spawn_mock_sonos().await;
    let service = with_loopback_sonos(&app.state().compat.speakers(), mock_port);
    let view = service
        .play(
            &alice_p,
            "lan:RINCON_LIVING",
            &["trk-g1".to_owned(), "trk-g2".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .expect("play two");
    let before = service
        .active_session_for(&alice_p)
        .await
        .expect("active before");

    log.set_fail_remove_range(true);
    let err = service
        .set_group(
            &alice_p,
            &view.session_id,
            &["RINCON_LIVING".to_owned(), "RINCON_KITCHEN".to_owned()],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SpeakerError::Unreachable(_)), "{err:?}");
    let after_fail = service
        .active_session_for(&alice_p)
        .await
        .expect("active after fail");
    assert_eq!(
        after_fail.max_bit_depth, 16,
        "binding ceiling must update immediately for safety"
    );
    assert_eq!(
        after_fail.queue_version, before.queue_version,
        "failed sync must not bump queue version"
    );
    assert_eq!(
        after_fail.tracks, before.tracks,
        "failed sync must not commit recomputed tracks"
    );
    assert!(!after_fail.tracks[0].converted);

    log.set_fail_remove_range(false);
    let grouped = service
        .set_group(
            &alice_p,
            &view.session_id,
            &["RINCON_LIVING".to_owned(), "RINCON_KITCHEN".to_owned()],
        )
        .await
        .expect("retry group commits");
    assert_eq!(grouped.max_bit_depth, 16);
    assert!(grouped.tracks[0].converted);
    assert_eq!(grouped.queue_version, before.queue_version + 1);
    assert_eq!(
        log.queue_item_ids(),
        grouped
            .tracks
            .iter()
            .map(|t| t.item_id.clone())
            .collect::<Vec<_>>()
    );
    service
        .stop(&alice_p, &view.session_id, false)
        .await
        .expect("stop");
    app.stop().await;
}

/// Bounds: both per-user session cap (2) and global queued-track cap (16,384)
/// reject cleanly without dropping existing sessions.
#[tokio::test]
async fn sonos_bounds_per_user_and_global_tracks() {
    let app = TestApp::start("sonos-bounds").await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;
    seed_local_track(&app, "trk-bound", "bound.flac").await;
    let admin_auth = app.login_admin().await;
    let alice = app.login_user("alice").await;
    let alice_p = Principal::acting_for(
        &alice.user_id,
        Role::User,
        LibrarySetting::WHOLE,
        Some("alice".to_owned()),
    );
    let (save_st, _, _) = app
        .raw(
            "PUT",
            "/api/v3/settings/sonos",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "local_enabled": true,
                "local_admin_only": false,
                "local_seed_ips": [],
                "local_server_url": "http://127.0.0.1:8688",
                "cloud_enabled": false,
                "client_id": "",
                "client_secret": "",
                "speaker_address": ""
            })),
        )
        .await;
    assert_eq!(save_st, StatusCode::OK);
    let (mock_port, _log) = spawn_mock_sonos().await;
    let service = with_loopback_sonos(&app.state().compat.speakers(), mock_port);

    // MAX_SESSIONS_PER_USER = 2: seed two sessions for alice, then play on a third room.
    seed_sonos_session_with_tracks(&service, &alice.user_id, "alice-old-a", "lan:RINCON_A", 1)
        .await;
    seed_sonos_session_with_tracks(&service, &alice.user_id, "alice-old-b", "lan:RINCON_B", 1)
        .await;
    let view = service
        .play(
            &alice_p,
            "lan:RINCON_LIVING",
            &["trk-bound".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .expect("play within per-user cap");
    assert_eq!(
        active_session_count(&service).await,
        2,
        "per-user cap of 2 must replace the oldest session"
    );
    let old_remaining = [
        session_first_item_secret(&service, "alice-old-a")
            .await
            .is_some(),
        session_first_item_secret(&service, "alice-old-b")
            .await
            .is_some(),
    ];
    assert_eq!(
        old_remaining.iter().filter(|exists| **exists).count(),
        1,
        "exactly one older alice session should remain"
    );

    // MAX_GLOBAL_QUEUED_TRACKS = 16,384: fill with 19 * 900 tracks so one more fails.
    for i in 0..19 {
        seed_sonos_session_with_tracks(
            &service,
            &format!("other-{i}"),
            &format!("global-{i}"),
            &format!("lan:RINCON_G{i}"),
            900,
        )
        .await;
    }
    let before = active_session_count(&service).await;
    let err = service
        .play(
            &alice_p,
            "lan:RINCON_LIVING",
            &["trk-bound".to_owned()],
            0,
            0,
            true,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, SpeakerError::Capacity(_)),
        "global queue cap must reject: {err:?}"
    );
    assert_eq!(
        active_session_count(&service).await,
        before,
        "global capacity failure must not drop existing sessions"
    );
    service
        .stop(&alice_p, &view.session_id, false)
        .await
        .expect("stop");
    app.stop().await;
}

/// `MediaSetup` must place the speaker audio cache at `<cache_dir>/speaker-audio`.
#[tokio::test]
async fn speaker_audio_cache_lives_under_media_setup_cache_dir() {
    let app = TestApp::start("sonos-cache-dir").await;
    let expected = app.config.cache_dir.join("speaker-audio");
    assert_eq!(app.state().media.whole_files.dir(), expected);
    assert_eq!(
        app.state().media.whole_files.limit_bytes(),
        SPEAKER_CACHE_BYTES
    );
    app.stop().await;
}
