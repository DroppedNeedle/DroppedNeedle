//! What tests need from this crate and production never uses: the statement registry.
//!
//! Compiled for this crate's tests and for the `test-support` feature only.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use droppedneedle_auth::sqlite::{AuthDb, Users};
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::db::statement::StatementFile;

use crate::speakers::sonos_cloud::{CookieSlot, PendingSonos};
use crate::speakers::sonos_local::soap::{SoapPath, TargetPolicy};
use crate::speakers::transport::SpeakerError;

/// Every `sql.rs` of this crate, one line each, for the schema test.
pub fn statement_files() -> Vec<StatementFile> {
    vec![
        crate::jellyfin::ids::sql::registered(),
        crate::sql::registered(),
        crate::user_settings::sql::registered(),
    ]
}

/// Loopback target policy for tests speaking to a local mock Sonos UPnP server.
/// Kept in `test_support.rs` so production `soap.rs` contains zero test branches.
#[derive(Debug, Clone, Copy)]
pub struct TestLoopbackPolicy {
    /// Ephemeral localhost port of the mock Sonos HTTP server.
    pub port: u16,
}

impl TestLoopbackPolicy {
    /// Wrap as a shared [`TargetPolicy`].
    #[must_use]
    pub fn shared(port: u16) -> Arc<dyn TargetPolicy> {
        Arc::new(Self { port })
    }
}

impl TargetPolicy for TestLoopbackPolicy {
    fn build_url(&self, ip: IpAddr, path: SoapPath) -> Result<String, SpeakerError> {
        let canon = ip.to_canonical();
        if !canon.is_loopback() {
            return Err(SpeakerError::InvalidInput(
                "test loopback policy admits loopback only".to_owned(),
            ));
        }
        let path_str = match path {
            SoapPath::ZoneGroupTopology => "/ZoneGroupTopology/Control",
            SoapPath::AvTransport => "/MediaRenderer/AVTransport/Control",
            SoapPath::GroupRenderingControl => "/MediaRenderer/GroupRenderingControl/Control",
            SoapPath::DeviceDescription => "/xml/device_description.xml",
        };
        let host = match canon {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        Ok(format!("http://{host}:{}{path_str}", self.port))
    }

    fn allows_peer_ip(&self, ip: IpAddr) -> bool {
        ip.to_canonical().is_loopback() || droppedneedle_kernel::http_client::is_private_lan_ip(ip)
    }
}

/// Seed an in-memory active LAN Sonos session owned by `user_id` for ownership tests.
pub async fn seed_sonos_session(
    service: &crate::speakers::SpeakerService,
    user_id: &str,
    session_id: &str,
) {
    use crate::speakers::ActiveSession;
    use crate::speakers::queue::QueueState;
    use crate::speakers::transport::{
        SpeakerTrack, SpeakerTransportKind, TransportBinding, UserContext,
    };
    let now_ms = service.clock.now_ms();
    let track = SpeakerTrack {
        item_id: format!("item-{session_id}"),
        track_id: format!("track-{session_id}"),
        title: "Track One".to_owned(),
        artist_name: "Artist".to_owned(),
        album_id: format!("album-{session_id}"),
        album_title: "Album".to_owned(),
        duration_ms: 180_000,
        format: "flac".to_owned(),
        codec: "flac".to_owned(),
        sample_rate: Some(44_100),
        bit_depth: Some(16),
        channels: Some(2),
        bit_rate: None,
        cover_available: false,
        converted: false,
        target_rate: 44_100,
        target_bits: 16,
    };
    let session = ActiveSession {
        session_id: session_id.to_owned(),
        secret: [0x5Au8; 32],
        user: UserContext {
            user_id: user_id.to_owned(),
            is_curator: false,
            restricted: false,
        },
        binding: TransportBinding {
            transport: SpeakerTransportKind::SonosLan,
            room_id: "lan:RINCON_TEST0001".to_owned(),
            room_name: "Living Room".to_owned(),
            coordinator_id: "RINCON_TEST0001".to_owned(),
            coordinator_ip: Some(IpAddr::from([192, 168, 1, 50])),
            member_ids: vec!["RINCON_TEST0001".to_owned()],
            max_bit_depth: 24,
            base_url: "http://192.168.1.10:4533".to_owned(),
            remote_session_id: None,
        },
        queue: QueueState::new(vec![track], 0),
        playing: false,
        position_ms: 0,
        volume: 40,
        muted: false,
        created_at_ms: now_ms,
        last_activity_ms: now_ms,
        skipped_count: 0,
        saw_playing: false,
        released: false,
        ready: true,
        cancel: droppedneedle_kernel::jobs::CancellationToken::new(),
        op_lock: Arc::new(tokio::sync::Mutex::new(())),
        prefetch_pins: Vec::new(),
        event_seq: std::collections::HashMap::new(),
        cloud_rollback: Default::default(),
    };
    let mut reg = service.sessions.write().await;
    reg.by_id.insert(session_id.to_owned(), session);
}

/// Build a clone of `base` whose `LocalSonosTransport` talks to a mock UPnP
/// server on `127.0.0.1:mock_port` with SSDP disabled.
pub fn with_loopback_sonos(
    base: &crate::speakers::SpeakerService,
    mock_port: u16,
) -> crate::speakers::SpeakerService {
    with_loopback_sonos_custom(
        base,
        mock_port,
        Arc::clone(&base.clock),
        Arc::clone(&base.whole_files),
    )
}

/// Build a loopback `SpeakerService` with a custom `Clock` and `WholeFiles`.
pub fn with_loopback_sonos_custom(
    base: &crate::speakers::SpeakerService,
    mock_port: u16,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    whole_files: Arc<droppedneedle_media::stream::whole::WholeFiles>,
) -> crate::speakers::SpeakerService {
    let soap = base
        .local
        .soap()
        .clone_for_policy(TestLoopbackPolicy::shared(mock_port));
    let local = crate::speakers::sonos_local::LocalSonosTransport::new(
        soap,
        base.settings.clone(),
        Arc::clone(&whole_files),
        base.library_files.clone(),
        vec![IpAddr::from([127, 0, 0, 1])],
        false,
    );
    crate::speakers::SpeakerService::new(
        local,
        base.cloud.clone(),
        base.settings.clone(),
        base.users.clone(),
        base.library.clone(),
        base.library_files.clone(),
        whole_files,
        base.playback.clone(),
        base.events.clone(),
        clock,
        base.listener.clone(),
        base.compat_settings.clone(),
    )
}

/// Clone `base` with a custom trusted-proxy list for inbound LAN guard tests.
pub fn with_trusted_proxies(
    base: &crate::speakers::SpeakerService,
    trusted: droppedneedle_kernel::config::TrustedProxies,
) -> crate::speakers::SpeakerService {
    let mut cloned = base.clone();
    cloned.listener.trusted_proxies = trusted;
    cloned
}

/// Trigger one synchronous poller pass over active LAN sessions.
pub async fn poll_local_sessions_once(service: &crate::speakers::SpeakerService) {
    service.poll_local_sessions().await;
}

/// Seed a session bound to a specific room and track count (for capacity/bounds tests).
pub async fn seed_sonos_session_with_tracks(
    service: &crate::speakers::SpeakerService,
    user_id: &str,
    session_id: &str,
    room_id: &str,
    track_count: usize,
) {
    use crate::speakers::ActiveSession;
    use crate::speakers::queue::QueueState;
    use crate::speakers::transport::{
        SpeakerTrack, SpeakerTransportKind, TransportBinding, UserContext,
    };
    let now_ms = service.clock.now_ms();
    let tracks: Vec<SpeakerTrack> = (0..track_count)
        .map(|i| SpeakerTrack {
            item_id: format!("item-{session_id}-{i}"),
            track_id: format!("track-{session_id}-{i}"),
            title: format!("Track {i}"),
            artist_name: "Artist".to_owned(),
            album_id: format!("album-{session_id}"),
            album_title: "Album".to_owned(),
            duration_ms: 180_000,
            format: "flac".to_owned(),
            codec: "flac".to_owned(),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
            bit_rate: None,
            cover_available: false,
            converted: false,
            target_rate: 44_100,
            target_bits: 16,
        })
        .collect();
    let session = ActiveSession {
        session_id: session_id.to_owned(),
        secret: [0x5Au8; 32],
        user: UserContext {
            user_id: user_id.to_owned(),
            is_curator: false,
            restricted: false,
        },
        binding: TransportBinding {
            transport: SpeakerTransportKind::SonosLan,
            room_id: room_id.to_owned(),
            room_name: room_id.to_owned(),
            coordinator_id: room_id.to_owned(),
            coordinator_ip: Some(IpAddr::from([192, 168, 1, 50])),
            member_ids: vec![room_id.to_owned()],
            max_bit_depth: 24,
            base_url: "http://192.168.1.10:8688".to_owned(),
            remote_session_id: None,
        },
        queue: QueueState::new(tracks, 0),
        playing: false,
        position_ms: 0,
        volume: 40,
        muted: false,
        created_at_ms: now_ms,
        last_activity_ms: now_ms,
        skipped_count: 0,
        saw_playing: false,
        released: false,
        ready: true,
        cancel: droppedneedle_kernel::jobs::CancellationToken::new(),
        op_lock: Arc::new(tokio::sync::Mutex::new(())),
        prefetch_pins: Vec::new(),
        event_seq: std::collections::HashMap::new(),
        cloud_rollback: Default::default(),
    };
    let mut reg = service.sessions.write().await;
    reg.by_id.insert(session_id.to_owned(), session);
}

/// Seed an in-memory active Sonos Cloud session owned by `user_id`.
pub async fn seed_sonos_cloud_session(
    service: &crate::speakers::SpeakerService,
    user_id: &str,
    session_id: &str,
    room_id: &str,
    base_url: &str,
    track_count: usize,
) {
    use crate::speakers::ActiveSession;
    use crate::speakers::queue::QueueState;
    use crate::speakers::transport::{
        SpeakerTrack, SpeakerTransportKind, TransportBinding, UserContext,
    };
    let now_ms = service.clock.now_ms();
    let tracks: Vec<SpeakerTrack> = (0..track_count)
        .map(|i| SpeakerTrack {
            item_id: format!("item-{session_id}-{i}"),
            track_id: format!("track-{session_id}-{i}"),
            title: format!("Track {i}"),
            artist_name: "Artist".to_owned(),
            album_id: format!("album-{session_id}"),
            album_title: "Album".to_owned(),
            duration_ms: 180_000,
            format: "flac".to_owned(),
            codec: "flac".to_owned(),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
            bit_rate: None,
            cover_available: false,
            converted: false,
            target_rate: 44_100,
            target_bits: 16,
        })
        .collect();
    let session = ActiveSession {
        session_id: session_id.to_owned(),
        secret: [0x5Au8; 32],
        user: UserContext {
            user_id: user_id.to_owned(),
            is_curator: false,
            restricted: false,
        },
        binding: TransportBinding {
            transport: SpeakerTransportKind::SonosCloud,
            room_id: room_id.to_owned(),
            room_name: "Cloud Room".to_owned(),
            coordinator_id: "RINCON_CLOUD:1".to_owned(),
            coordinator_ip: None,
            member_ids: vec!["RINCON_CLOUD".to_owned()],
            max_bit_depth: 24,
            base_url: base_url.to_owned(),
            remote_session_id: Some(format!("ps-{session_id}")),
        },
        queue: QueueState::new(tracks, 0),
        playing: true,
        position_ms: 0,
        volume: 40,
        muted: false,
        created_at_ms: now_ms,
        last_activity_ms: now_ms,
        skipped_count: 0,
        saw_playing: true,
        released: false,
        ready: true,
        cancel: droppedneedle_kernel::jobs::CancellationToken::new(),
        op_lock: Arc::new(tokio::sync::Mutex::new(())),
        prefetch_pins: Vec::new(),
        event_seq: std::collections::HashMap::new(),
        cloud_rollback: Default::default(),
    };
    let mut reg = service.sessions.write().await;
    reg.by_id.insert(session_id.to_owned(), session);
}

/// Bind a seeded session's first track to a specific `track_id` and `album_id`.
pub async fn set_session_first_track_with_album(
    service: &crate::speakers::SpeakerService,
    session_id: &str,
    track_id: &str,
    album_id: &str,
) -> Option<([u8; 32], String)> {
    let mut reg = service.sessions.write().await;
    let sess = reg.by_id.get_mut(session_id)?;
    let first = sess.queue.tracks.first_mut()?;
    first.track_id = track_id.to_owned();
    first.album_id = album_id.to_owned();
    first.cover_available = true;
    Some((sess.secret, first.item_id.clone()))
}

/// Read the active session secret and first item id for integration tests.
pub async fn session_first_item_secret(
    service: &crate::speakers::SpeakerService,
    session_id: &str,
) -> Option<([u8; 32], String)> {
    let reg = service.sessions.read().await;
    let sess = reg.by_id.get(session_id)?;
    let item = sess.queue.tracks.first()?.item_id.clone();
    Some((sess.secret, item))
}

/// Rebind the first track id of a seeded session so `/sonos/s/*` can open a real fixture file.
pub async fn set_session_first_track(
    service: &crate::speakers::SpeakerService,
    session_id: &str,
    track_id: &str,
) -> Option<([u8; 32], String)> {
    let mut reg = service.sessions.write().await;
    let sess = reg.by_id.get_mut(session_id)?;
    let first = sess.queue.tracks.first_mut()?;
    first.track_id = track_id.to_owned();
    Some((sess.secret, first.item_id.clone()))
}

/// Number of active speaker sessions currently held in memory.
pub async fn active_session_count(service: &crate::speakers::SpeakerService) -> usize {
    service.sessions.read().await.by_id.len()
}

/// Drop cached Sonos Cloud room lists for tests of singleflight caching.
pub fn invalidate_cloud_room_cache(service: &crate::speakers::SpeakerService) {
    service.cloud.invalidate_cache();
}

/// Store one sealed Sonos Cloud OAuth link for tests.
pub async fn link_sonos_cloud(
    service: &crate::speakers::SpeakerService,
    user_id: &str,
    grant: droppedneedle_providers::sonos::TokenGrant,
) -> Result<(), String> {
    service.cloud.save_connection(user_id, grant).await
}

/// Force one seeded session past its absolute lifetime TTL for expiry tests.
pub async fn expire_sonos_session(service: &crate::speakers::SpeakerService, session_id: &str) {
    let expired_at = service
        .clock
        .now_ms()
        .saturating_sub(crate::speakers::MAX_SESSION_LIFETIME_MS + 1_000);
    let mut reg = service.sessions.write().await;
    if let Some(session) = reg.by_id.get_mut(session_id) {
        session.created_at_ms = expired_at;
    }
}

/// Set one seeded session's last activity to `idle_ms` ago for TTL tests.
pub async fn backdate_sonos_session_activity(
    service: &crate::speakers::SpeakerService,
    session_id: &str,
    idle_ms: i64,
) {
    let last = service.clock.now_ms().saturating_sub(idle_ms);
    let mut reg = service.sessions.write().await;
    if let Some(session) = reg.by_id.get_mut(session_id) {
        session.last_activity_ms = last;
    }
}

/// Read one seeded session's last activity timestamp.
pub async fn sonos_session_last_activity(
    service: &crate::speakers::SpeakerService,
    session_id: &str,
) -> Option<i64> {
    let reg = service.sessions.read().await;
    reg.by_id.get(session_id).map(|s| s.last_activity_ms)
}

/// Mark one seeded session as playing or paused.
pub async fn set_sonos_session_playing(
    service: &crate::speakers::SpeakerService,
    session_id: &str,
    playing: bool,
) {
    let mut reg = service.sessions.write().await;
    if let Some(session) = reg.by_id.get_mut(session_id) {
        session.playing = playing;
    }
}

/// Store one pending Sonos OAuth sign-in for state cap/expiry tests.
pub fn store_sonos_pending(
    service: &crate::speakers::SpeakerService,
    state: &str,
    nonce: &str,
    expires_at_ms: i64,
) -> Result<(), SpeakerError> {
    service.cloud.store_pending(PendingSonos {
        slot: CookieSlot::Plain,
        state: state.to_owned(),
        nonce: nonce.to_owned(),
        user_id: "pending-user".to_owned(),
        redirect_uri: "https://speakers.example.com/api/v3/sonos/oauth/callback".to_owned(),
        expires_at_ms,
    })
}

/// Consume one pending Sonos OAuth sign-in for state cap/expiry tests.
pub fn consume_sonos_pending(
    service: &crate::speakers::SpeakerService,
    state: &str,
    nonce: &str,
) -> bool {
    service
        .cloud
        .consume_pending(state, CookieSlot::Plain, nonce)
        .is_some()
}

/// Clone `base` with the user store pointed at an empty database file, so
/// live user reads fail transiently while the session store stays intact.
pub fn with_broken_user_reads(
    base: &crate::speakers::SpeakerService,
    db_path: &Path,
) -> Result<crate::speakers::SpeakerService, String> {
    if !db_path.exists() {
        std::fs::write(db_path, b"").map_err(|error| error.to_string())?;
    }
    let db = Db::open_for_tests(db_path).map_err(|error| error.to_string())?;
    let auth_db = AuthDb::new(&db, Arc::clone(&base.clock));
    let mut users = base.users.clone();
    users.users = Users::new(&auth_db);
    let mut cloned = base.clone();
    cloned.users = users;
    Ok(cloned)
}
