//! Unified speaker playback service (`SpeakerService`).
//!
//! Owns all cross-cutting remote speaker concerns once across all transports:
//! - Kill-switch enforcement (`SonosSettings::local_ready()`) and immediate
//!   session revocation on `Effect::SonosSettingsChanged`
//! - In-memory revocable sessions (`MAX_SESSIONS = 64`, `MAX_SESSIONS_PER_USER = 2`,
//!   `MAX_GLOBAL_QUEUED_TRACKS = 16_384`), 256-bit per-session HMAC secrets
//! - Session TTL expiry (4 h playing idle, 30 min paused idle, 24 h max lifetime)
//! - `MAY_PLAY` track filtering on queue creation/edits and live media delivery
//! - Caller ownership checks and clean room takeover (`SonosEnd { reason: "taken_over" }`)
//! - Play counting (`CompatPlayback` + `BoundedCountedSet`), Now Playing
//!   presence, and user-scoped SSE broadcasts (`SonosChanged`, `SonosEnd`).

pub mod http;
mod lan_address;
pub mod media_routes;
mod poll;
pub mod queue;
pub mod ratelimit;
pub mod sonos_local;
pub mod transport;

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use droppedneedle_auth::Principal;
use droppedneedle_auth::users::UsersDeps;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::events::{EventHub, SonosChanged, SonosEnd, UserNotice};
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::SonosSettings;
use droppedneedle_media::stream::local_files::LibraryFiles;
use droppedneedle_media::stream::whole::{PinnedWholeFile, WholeFiles};
use tokio::sync::{Mutex as AsyncMutex, Notify, RwLock};
use uuid::Uuid;

use self::lan_address::{is_speaker_reachable_lan_url, normalize_local_server_url};
use self::media_routes::verify_item_token;
use self::poll::recompute_track_for_ceiling;
use self::queue::{MAX_GLOBAL_QUEUED_TRACKS, MAX_QUEUE_TRACKS, QueueState};
use self::ratelimit::SpeakerRateLimits;
use self::sonos_local::soap::TargetPolicy;
use self::sonos_local::{LocalSonosTransport, MAX_GROUP_MEMBERS};
use self::transport::{
    SessionHandle, SpeakerError, SpeakerRoom, SpeakerTrack, SpeakerTransport, SpeakerTransportKind,
    TransportBinding, TransportCommand, UserContext,
};
use crate::library::CompatLibrary;
use crate::playback::{CompatPlayback, Reporter};
use crate::settings::LiveSettings;
use crate::shared::address::ListenerConfig;

/// Maximum concurrent active speaker sessions across the server.
pub const MAX_SESSIONS: usize = 64;

/// Maximum concurrent active speaker sessions per user.
pub const MAX_SESSIONS_PER_USER: usize = 2;

/// Playing session idle TTL (4 hours, ms).
pub const PLAYING_IDLE_TTL_MS: i64 = 4 * 3_600 * 1_000;

/// Paused session idle TTL (30 minutes, ms).
pub const PAUSED_IDLE_TTL_MS: i64 = 30 * 60 * 1_000;

/// Absolute maximum session lifetime (24 hours, ms).
pub const MAX_SESSION_LIFETIME_MS: i64 = 24 * 3_600 * 1_000;

/// Snapshot of an active speaker session returned over `/api/v3/sonos/*`.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct SonosSessionView {
    /// Active server-side session id.
    pub session_id: String,
    /// Room id (e.g. `lan:<rincon_uuid>`).
    pub room_id: String,
    /// Room or group display name.
    pub room_name: String,
    /// Transport kind (`sonos_lan` or `sonos_cloud`).
    pub transport: SpeakerTransportKind,
    /// Coordinator RINCON UUID (LAN) or group id (Cloud).
    pub coordinator_id: String,
    /// Member room ids currently grouped together.
    pub member_ids: Vec<String>,
    /// Maximum supported bit depth for this room/group (`16` or `24`).
    pub max_bit_depth: u8,
    /// Whether the room is currently playing.
    pub playing: bool,
    /// Current zero-based queue index.
    pub current_index: usize,
    /// Current playback position in milliseconds.
    pub position_ms: u64,
    /// Current room/group volume (0..=100).
    pub volume: u8,
    /// Whether the room/group is muted.
    pub muted: bool,
    /// Monotonic queue version.
    pub queue_version: u64,
    /// Ordered local tracks in the speaker queue.
    pub tracks: Vec<SpeakerTrack>,
    /// Number of non-local or unpermitted tracks skipped when starting playback.
    pub skipped_count: usize,
}

pub(crate) struct ActiveSession {
    pub(crate) session_id: String,
    pub(crate) secret: [u8; 32],
    pub(crate) user: UserContext,
    pub(crate) binding: TransportBinding,
    pub(crate) queue: QueueState,
    pub(crate) playing: bool,
    pub(crate) position_ms: u64,
    pub(crate) volume: u8,
    pub(crate) muted: bool,
    pub(crate) created_at_ms: i64,
    pub(crate) last_activity_ms: i64,
    pub(crate) skipped_count: usize,
    pub(crate) saw_playing: bool,
    pub(crate) released: bool,
    pub(crate) ready: bool,
    pub(crate) cancel: CancellationToken,
    pub(crate) op_lock: Arc<AsyncMutex<()>>,
    pub(crate) prefetch_pins: Vec<PinnedWholeFile>,
}

impl ActiveSession {
    pub(crate) fn is_expired(&self, now_ms: i64) -> bool {
        let age = now_ms.saturating_sub(self.created_at_ms);
        if age >= MAX_SESSION_LIFETIME_MS {
            return true;
        }
        let idle = now_ms.saturating_sub(self.last_activity_ms);
        let ttl = if self.playing {
            PLAYING_IDLE_TTL_MS
        } else {
            PAUSED_IDLE_TTL_MS
        };
        idle >= ttl
    }

    pub(crate) fn handle(&self) -> SessionHandle {
        SessionHandle {
            session_id: self.session_id.clone(),
            session_secret: self.secret,
            user: self.user.clone(),
            base_url: self.binding.base_url.clone(),
            max_bit_depth: self.binding.max_bit_depth,
            tracks: self.queue.tracks.clone(),
            queue_version: self.queue.version,
            cancel: self.cancel.clone(),
        }
    }

    fn view(&self) -> SonosSessionView {
        SonosSessionView {
            session_id: self.session_id.clone(),
            room_id: self.binding.room_id.clone(),
            room_name: self.binding.room_name.clone(),
            transport: self.binding.transport,
            coordinator_id: self.binding.coordinator_id.clone(),
            member_ids: self.binding.member_ids.clone(),
            max_bit_depth: self.binding.max_bit_depth,
            playing: self.playing,
            current_index: self.queue.current_index,
            position_ms: self.position_ms,
            volume: self.volume,
            muted: self.muted,
            queue_version: self.queue.version,
            tracks: self.queue.tracks.clone(),
            skipped_count: self.skipped_count,
        }
    }

    fn changed_event(&self) -> SonosChanged {
        SonosChanged {
            session_id: self.session_id.clone(),
            room_id: self.binding.room_id.clone(),
            room_name: self.binding.room_name.clone(),
            transport: self.binding.transport.as_str().to_owned(),
            playing: self.playing,
            track_id: self.queue.current().map(|t| t.track_id.clone()),
            track_index: self.queue.current_index,
            position_ms: self.position_ms,
            volume: self.volume,
            muted: self.muted,
            queue_version: self.queue.version,
            member_ids: self.binding.member_ids.clone(),
        }
    }
}

/// RAII cleanup for a pending speaker session inserted before UPnP I/O.
/// Unless committed after the session is ready, Drop spawns a cleanup task
/// that removes the session, stops the speaker, and wakes the poller.
struct PendingSessionGuard {
    service: SpeakerService,
    session_id: String,
    secret: [u8; 32],
    committed: bool,
}

impl PendingSessionGuard {
    fn new(service: SpeakerService, session_id: String, secret: [u8; 32]) -> Self {
        Self {
            service,
            session_id,
            secret,
            committed: false,
        }
    }

    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for PendingSessionGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let service = self.service.clone();
        let session_id = self.session_id.clone();
        let secret = self.secret;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                service.cleanup_pending_session(&session_id, secret).await;
            });
        }
    }
}

#[derive(Default)]
pub(crate) struct SessionRegistry {
    pub(crate) by_id: HashMap<String, ActiveSession>,
}

impl SessionRegistry {
    fn total_queued_tracks(&self) -> usize {
        self.by_id.values().map(|s| s.queue.tracks.len()).sum()
    }
}

/// Shared speaker service held by `CompatSetup` and mounted on `/api/v3/sonos/*`
/// and `/sonos/s/*`.
#[derive(Clone)]
pub struct SpeakerService {
    transports: Arc<Vec<Arc<dyn SpeakerTransport>>>,
    pub(crate) local: LocalSonosTransport,
    pub(crate) sessions: Arc<RwLock<SessionRegistry>>,
    pub(crate) settings: Live<SonosSettings>,
    pub(crate) users: UsersDeps,
    pub(crate) library: CompatLibrary,
    pub(crate) library_files: LibraryFiles,
    pub(crate) whole_files: Arc<WholeFiles>,
    pub(crate) playback: CompatPlayback,
    pub(crate) events: EventHub,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) listener: ListenerConfig,
    pub(crate) compat_settings: LiveSettings,
    rate_limits: Arc<Mutex<SpeakerRateLimits>>,
    started: Arc<Instant>,
    target_policy: Arc<dyn TargetPolicy>,
    activity_notify: Arc<Notify>,
    play_gate: Arc<AsyncMutex<()>>,
}

impl SpeakerService {
    /// Construct the speaker service with its `LocalSonosTransport` (and any
    /// additional transports added in Phase 2).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local: LocalSonosTransport,
        settings: Live<SonosSettings>,
        users: UsersDeps,
        library: CompatLibrary,
        library_files: LibraryFiles,
        whole_files: Arc<WholeFiles>,
        playback: CompatPlayback,
        events: EventHub,
        clock: Arc<dyn Clock>,
        listener: ListenerConfig,
        compat_settings: LiveSettings,
    ) -> Self {
        let target_policy = Arc::clone(local.soap().policy());
        let transports: Vec<Arc<dyn SpeakerTransport>> = vec![Arc::new(local.clone())];
        Self {
            transports: Arc::new(transports),
            local,
            sessions: Arc::new(RwLock::new(SessionRegistry::default())),
            settings,
            users,
            library,
            library_files,
            whole_files,
            playback,
            events,
            clock,
            listener,
            compat_settings,
            rate_limits: Arc::new(Mutex::new(SpeakerRateLimits::new())),
            started: Arc::new(Instant::now()),
            target_policy,
            activity_notify: Arc::new(Notify::new()),
            play_gate: Arc::new(AsyncMutex::new(())),
        }
    }

    /// True when local LAN Sonos playback is enabled in live settings.
    #[must_use]
    pub fn local_enabled(&self) -> bool {
        self.settings.read().is_some_and(|s| s.local_ready())
    }

    /// Read live `SonosSettings`, defaulting to disabled if unreadable.
    #[must_use]
    pub fn sonos_settings(&self) -> SonosSettings {
        self.settings
            .read()
            .map_or_else(SonosSettings::default, |s| SonosSettings::clone(&s))
    }

    pub(crate) fn users(&self) -> &UsersDeps {
        &self.users
    }

    pub(crate) fn library(&self) -> &CompatLibrary {
        &self.library
    }

    pub(crate) fn library_files(&self) -> &LibraryFiles {
        &self.library_files
    }

    pub(crate) fn whole_files(&self) -> &Arc<WholeFiles> {
        &self.whole_files
    }

    pub(crate) fn events(&self) -> &EventHub {
        &self.events
    }

    pub(crate) fn listener(&self) -> &ListenerConfig {
        &self.listener
    }

    pub(crate) fn compat_settings(&self) -> &LiveSettings {
        &self.compat_settings
    }

    pub(crate) fn target_policy(&self) -> &Arc<dyn TargetPolicy> {
        &self.target_policy
    }

    pub(crate) fn activity_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.activity_notify)
    }

    pub(crate) fn charge_ip_request(&self, ip_key: &str) -> Option<u64> {
        let now = self.started.elapsed().as_secs_f64();
        let mut limits = self
            .rate_limits
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        limits.ip_request_retry_after(ip_key, now)
    }

    pub(crate) fn charge_unknown_ip(&self, ip_key: &str) -> Option<u64> {
        let now = self.started.elapsed().as_secs_f64();
        let mut limits = self
            .rate_limits
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        limits.unknown_retry_after(ip_key, now)
    }

    pub(crate) fn charge_session(&self, session_id: &str) -> Option<u64> {
        let now = self.started.elapsed().as_secs_f64();
        let mut limits = self
            .rate_limits
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        limits.session_retry_after(session_id, now)
    }

    pub(crate) fn transport_for(
        &self,
        kind: SpeakerTransportKind,
    ) -> Result<Arc<dyn SpeakerTransport>, SpeakerError> {
        self.transports
            .iter()
            .find(|t| t.kind() == kind)
            .cloned()
            .ok_or(SpeakerError::Disabled)
    }

    fn user_context(principal: &Principal) -> UserContext {
        UserContext {
            user_id: principal.user_id().to_owned(),
            is_curator: principal.is_curator(),
            restricted: principal.restricted(),
        }
    }

    fn check_local_permission(&self, principal: &Principal) -> Result<(), SpeakerError> {
        let cfg = self.sonos_settings();
        if !cfg.local_ready() {
            return Err(SpeakerError::Disabled);
        }
        if cfg.local_admin_only && !principal.is_curator() {
            return Err(SpeakerError::Forbidden(
                "Local Sonos speakers are restricted to admins and curators".to_owned(),
            ));
        }
        Ok(())
    }

    /// Resolve a speaker-reachable LAN base URL (`local_server_url` override or
    /// validated LAN `request_base_address`).
    pub fn resolve_lan_base_url(
        &self,
        request_base_address: Option<&str>,
    ) -> Result<String, SpeakerError> {
        let cfg = self.sonos_settings();
        if !cfg.local_server_url.trim().is_empty() {
            return normalize_local_server_url(&cfg.local_server_url, &self.listener.base_path);
        }
        if let Some(addr) = request_base_address
            && is_speaker_reachable_lan_url(addr, self.target_policy.as_ref())
        {
            return Ok(addr.trim_end_matches('/').to_owned());
        }
        Err(SpeakerError::NoReachableAddress)
    }

    /// Warning message shown when the server's detected address cannot be reached
    /// by speakers on the LAN and `local_server_url` is unset.
    #[must_use]
    pub fn lan_address_warning(&self, request_base_address: Option<&str>) -> Option<String> {
        match self.resolve_lan_base_url(request_base_address) {
            Ok(_) => None,
            Err(_) => Some(
                "Speakers may not reach this server automatically. Set Local server address under Network overrides (for example http://192.168.1.10:8688)."
                    .to_owned(),
            ),
        }
    }

    /// Verify a revocable `?t=` token in constant time and return
    /// `(user_id, track, max_bit_depth)`.
    pub async fn verify_session_item(
        &self,
        session_id: &str,
        item_id: &str,
        kind: &str,
        token: &str,
    ) -> Option<(String, SpeakerTrack, u8)> {
        let now_ms = self.clock.now_ms();
        let expired_session = {
            let mut reg = self.sessions.write().await;
            let is_expired = reg
                .by_id
                .get(session_id)
                .is_some_and(|s| s.is_expired(now_ms));
            if is_expired {
                reg.by_id.remove(session_id)
            } else {
                let session = reg.by_id.get_mut(session_id)?;
                if !verify_item_token(&session.secret, session_id, item_id, kind, token) {
                    return None;
                }
                let track = session.queue.find_item(item_id)?.clone();
                session.last_activity_ms = now_ms;
                return Some((
                    session.user.user_id.clone(),
                    track,
                    session.binding.max_bit_depth,
                ));
            }
        };
        if let Some(removed) = expired_session {
            self.cleanup_ended_sessions(vec![removed], false, "expired")
                .await;
        }
        None
    }

    /// Return the caller's newest actively controlled (non-released) speaker session.
    pub async fn active_session_for(&self, principal: &Principal) -> Option<SonosSessionView> {
        self.sweep_expired().await;
        let reg = self.sessions.read().await;
        reg.by_id
            .values()
            .filter(|s| s.ready && s.user.user_id == principal.user_id() && !s.released)
            .max_by_key(|s| s.last_activity_ms)
            .map(ActiveSession::view)
    }

    /// Discover selectable rooms across all enabled transports.
    pub async fn list_rooms(
        &self,
        principal: &Principal,
        bypass_cache: bool,
    ) -> Result<Vec<SpeakerRoom>, SpeakerError> {
        self.check_local_permission(principal)?;
        let user = Self::user_context(principal);
        let mut rooms = Vec::new();
        for transport in self.transports.iter() {
            let found = transport.list_rooms(&user, bypass_cache).await?;
            rooms.extend(found);
        }
        // Mark rooms currently playing through one of our sessions.
        let reg = self.sessions.read().await;
        for room in &mut rooms {
            if reg
                .by_id
                .values()
                .any(|s| s.ready && s.binding.room_id == room.id && s.playing)
            {
                room.playing = true;
            }
        }
        Ok(rooms)
    }

    /// Admin-only discovery probe that bypasses cache and returns rooms even
    /// while `local_enabled` is false (so admins can test speakers before saving).
    pub async fn admin_discover_local(&self) -> Result<Vec<SpeakerRoom>, SpeakerError> {
        let mut seeds = Vec::new();
        if let Some(cfg) = self.settings.read() {
            for raw in &cfg.local_seed_ips {
                if let Ok(ip) = raw.trim().parse::<IpAddr>() {
                    seeds.push(ip.to_canonical());
                }
            }
        }
        // Reuse local transport's discover_singleflight if enabled, or run discovery directly
        // so admins can probe before flipping the enable switch on.
        let rooms = if self.local_enabled() {
            let dummy_user = UserContext {
                user_id: String::new(),
                is_curator: true,
                restricted: false,
            };
            self.local.list_rooms(&dummy_user, true).await?
        } else {
            self.local.invalidate_cache().await;
            sonos_local::discovery::discover_rooms(self.local.soap(), &seeds, true).await?
        };
        Ok(rooms)
    }

    /// Start playback of local tracks on `room_id`.
    #[allow(clippy::too_many_arguments)]
    pub async fn play(
        &self,
        principal: &Principal,
        room_id: &str,
        track_ids: &[String],
        start_index: usize,
        position_ms: u64,
        play: bool,
        request_base_address: Option<&str>,
    ) -> Result<SonosSessionView, SpeakerError> {
        self.check_local_permission(principal)?;
        self.sweep_expired().await;
        if track_ids.is_empty() {
            return Err(SpeakerError::InvalidInput(
                "at least one local track is required".to_owned(),
            ));
        }

        let rooms = self.list_rooms(principal, false).await?;
        let room = rooms
            .into_iter()
            .find(|r| r.id == room_id)
            .ok_or_else(|| SpeakerError::NotFound("speaker room was not found".to_owned()))?;

        let base_url = self.resolve_lan_base_url(request_base_address)?;
        let user = Self::user_context(principal);

        let (tracks, skipped_count, adjusted_start) = self
            .resolve_queue_tracks(principal, track_ids, start_index, room.max_bit_depth)
            .await?;
        if tracks.is_empty() {
            return Err(SpeakerError::InvalidInput(
                "no playable local library tracks were found in this queue".to_owned(),
            ));
        }

        let session_id = Uuid::new_v4().simple().to_string();
        let secret = random_secret()?;
        let queue = QueueState::new(tracks, adjusted_start);
        let now_ms = self.clock.now_ms();
        let prelim_binding = TransportBinding {
            transport: room.transport,
            room_id: room.id.clone(),
            room_name: room.name.clone(),
            coordinator_id: room.coordinator_id.clone(),
            coordinator_ip: room.coordinator_ip.as_deref().and_then(|s| s.parse().ok()),
            max_bit_depth: room.max_bit_depth,
            base_url: base_url.clone(),
            member_ids: room.members.iter().map(|m| m.id.clone()).collect(),
        };
        let op_lock = Arc::new(AsyncMutex::new(()));
        let cancel = CancellationToken::new();
        let pending = ActiveSession {
            session_id: session_id.clone(),
            secret,
            user: user.clone(),
            binding: prelim_binding.clone(),
            queue,
            playing: play,
            position_ms,
            volume: 50,
            muted: false,
            created_at_ms: now_ms,
            last_activity_ms: now_ms,
            skipped_count,
            saw_playing: play,
            released: false,
            ready: false,
            cancel,
            op_lock: Arc::clone(&op_lock),
            prefetch_pins: Vec::new(),
        };
        let handle = pending.handle();
        let start_idx = pending.queue.current_index;
        let new_track_count = pending.queue.tracks.len();

        // Validate ALL capacity bounds BEFORE mutating the registry, then atomically
        // remove displaced sessions and insert the pending session so `/sonos/s/*`
        // accepts speaker fetches the instant `Play` fires. `play_gate` is held only
        // for this atomic reservation/takeover check, never across UPnP I/O.
        let mut taken_over: Vec<(ActiveSession, &'static str)> = Vec::new();
        {
            let _play_guard = self.play_gate.lock().await;
            let mut reg = self.sessions.write().await;
            let mut drop_ids: Vec<(String, &'static str)> = Vec::new();
            let mut drop_set: HashSet<String> = HashSet::new();

            for s in reg.by_id.values() {
                if s.binding.room_id == room.id && drop_set.insert(s.session_id.clone()) {
                    let reason = if s.user.user_id == principal.user_id() {
                        "replaced"
                    } else {
                        "taken_over"
                    };
                    drop_ids.push((s.session_id.clone(), reason));
                }
            }
            let mut caller_sessions: Vec<(String, i64)> = reg
                .by_id
                .values()
                .filter(|s| {
                    s.user.user_id == principal.user_id() && !drop_set.contains(&s.session_id)
                })
                .map(|s| (s.session_id.clone(), s.last_activity_ms))
                .collect();
            caller_sessions.sort_by_key(|(_, ts)| *ts);
            while caller_sessions.len() >= MAX_SESSIONS_PER_USER {
                let (oldest_id, _) = caller_sessions.remove(0);
                if drop_set.insert(oldest_id.clone()) {
                    drop_ids.push((oldest_id, "replaced"));
                }
            }

            let dropped_tracks: usize = drop_ids
                .iter()
                .filter_map(|(id, _)| reg.by_id.get(id))
                .map(|s| s.queue.tracks.len())
                .sum();
            let remaining_sessions = reg.by_id.len().saturating_sub(drop_ids.len());
            let remaining_tracks = reg.total_queued_tracks().saturating_sub(dropped_tracks);

            if remaining_sessions + 1 > MAX_SESSIONS {
                return Err(SpeakerError::Capacity(
                    "too many active speaker sessions on this server".to_owned(),
                ));
            }
            if remaining_tracks + new_track_count > MAX_GLOBAL_QUEUED_TRACKS {
                return Err(SpeakerError::Capacity(
                    "global speaker queue track limit reached".to_owned(),
                ));
            }

            for (old_id, reason) in drop_ids {
                if let Some(old) = reg.by_id.remove(&old_id) {
                    taken_over.push((old, reason));
                }
            }
            reg.by_id.insert(session_id.clone(), pending);
        }
        let guard = PendingSessionGuard::new(self.clone(), session_id.clone(), secret);

        // Teardown displaced sessions outside the registry lock (skip stopping the
        // target room itself since load_and_play clears Q:0 immediately).
        for (old, reason) in taken_over {
            let stop_old = old.binding.room_id != room.id;
            self.cleanup_ended_sessions(vec![old], stop_old, reason)
                .await;
        }

        let _op = op_lock.lock().await;
        let driver = self.transport_for(room.transport)?;
        let binding = driver
            .load_and_play(&handle, &room, start_idx, position_ms, play)
            .await?;

        // Re-check kill-switch / admin-only and cancellation after awaiting UPnP I/O
        // so a concurrent disable or role restriction cannot leave the new session alive.
        if handle.cancel.is_cancelled() {
            return Err(SpeakerError::Disabled);
        }
        self.check_local_permission(principal)?;

        // Read initial volume/mute best-effort from the coordinator.
        let (volume, muted) = if let Some(ip) = binding.coordinator_ip {
            let vol = self.local.soap().get_group_volume(ip).await.unwrap_or(50);
            let mute = self.local.soap().get_group_mute(ip).await.unwrap_or(false);
            (vol, mute)
        } else {
            (50, false)
        };

        let (view, changed, current_track_id) = {
            let mut reg = self.sessions.write().await;
            let Some(active) = reg
                .by_id
                .get_mut(&session_id)
                .filter(|s| s.secret == secret)
            else {
                // Concurrently revoked (e.g. kill-switch or user deleted) during load_and_play;
                // the revoking path already stopped the speaker and the guard finds no session.
                return Err(SpeakerError::Disabled);
            };
            active.binding = binding;
            active.volume = volume;
            active.muted = muted;
            active.last_activity_ms = self.clock.now_ms();
            active.ready = true;
            (
                active.view(),
                active.changed_event(),
                active.queue.current().map(|t| t.track_id.clone()),
            )
        };
        guard.commit();

        if let Some(track_id) = current_track_id {
            self.playback.now_playing(
                Reporter::Jellyfin,
                &track_id,
                principal.user_id(),
                Some("Sonos"),
                Some(position_ms as i64),
                !play,
            );
        }
        self.events
            .notify(principal.user_id(), UserNotice::SonosChanged(changed));
        self.activity_notify.notify_one();
        Ok(view)
    }

    async fn cleanup_pending_session(&self, session_id: &str, secret: [u8; 32]) {
        let removed = {
            let mut reg = self.sessions.write().await;
            if reg
                .by_id
                .get(session_id)
                .is_some_and(|s| s.secret == secret)
            {
                reg.by_id.remove(session_id)
            } else {
                None
            }
        };
        if let Some(session) = removed {
            session.cancel.cancel();
            if let Ok(driver) = self.transport_for(session.binding.transport) {
                let _ = driver
                    .teardown(&session.handle(), &session.binding, true)
                    .await;
            }
        }
        self.activity_notify.notify_one();
    }

    /// Execute a playback/volume/mute command on an owned session.
    pub async fn command(
        &self,
        principal: &Principal,
        session_id: &str,
        cmd: TransportCommand,
    ) -> Result<SonosSessionView, SpeakerError> {
        self.check_local_permission(principal)?;
        self.sweep_expired().await;

        let op_lock = self.owned_session_lock(principal, session_id).await?;
        let _op = op_lock.lock().await;

        let (handle, binding, secret) = self.owned_session_handles(principal, session_id).await?;
        if let TransportCommand::Jump { track_index } = cmd
            && track_index >= handle.tracks.len()
        {
            return Err(SpeakerError::InvalidInput(
                "track index out of queue bounds".to_owned(),
            ));
        }
        let driver = self.transport_for(binding.transport)?;
        driver.send_command(&handle, &binding, cmd.clone()).await?;

        let now_ms = self.clock.now_ms();
        let mut reg = self.sessions.write().await;
        let session = reg
            .by_id
            .get_mut(session_id)
            .filter(|s| s.user.user_id == principal.user_id() && s.secret == secret)
            .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?;
        session.last_activity_ms = now_ms;
        match cmd {
            TransportCommand::Play => {
                session.playing = true;
                session.saw_playing = true;
            }
            TransportCommand::Pause => {
                session.playing = false;
            }
            TransportCommand::Next => {
                if session.queue.current_index + 1 < session.queue.tracks.len() {
                    session.queue.current_index += 1;
                    session.position_ms = 0;
                }
            }
            TransportCommand::Previous => {
                if session.position_ms < 5_000 && session.queue.current_index > 0 {
                    session.queue.current_index -= 1;
                }
                session.position_ms = 0;
            }
            TransportCommand::Seek { position_ms } => {
                session.position_ms = position_ms;
            }
            TransportCommand::Jump { track_index } => {
                if track_index < session.queue.tracks.len() {
                    session.queue.current_index = track_index;
                    session.position_ms = 0;
                }
            }
            TransportCommand::SetVolume { volume } => {
                session.volume = volume.min(100);
            }
            TransportCommand::SetMute { muted } => {
                session.muted = muted;
            }
        }
        let view = session.view();
        let changed = session.changed_event();
        drop(reg);

        self.events
            .notify(principal.user_id(), UserNotice::SonosChanged(changed));
        Ok(view)
    }

    /// Replace upcoming tracks after `current_index` in an owned session.
    /// Commits queue state only after `driver.sync_queue()` succeeds so local
    /// state and speaker `Q:0` never diverge.
    pub async fn update_queue(
        &self,
        principal: &Principal,
        session_id: &str,
        upcoming_track_ids: &[String],
    ) -> Result<SonosSessionView, SpeakerError> {
        self.check_local_permission(principal)?;
        self.sweep_expired().await;

        let op_lock = self.owned_session_lock(principal, session_id).await?;
        let _op = op_lock.lock().await;

        let (current_index, max_bits, current_prefix, binding, base_handle, secret) = {
            let reg = self.sessions.read().await;
            let session = reg
                .by_id
                .get(session_id)
                .filter(|s| s.user.user_id == principal.user_id())
                .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?;
            (
                session.queue.current_index,
                session.binding.max_bit_depth,
                session.queue.tracks[..=session
                    .queue
                    .current_index
                    .min(session.queue.tracks.len().saturating_sub(1))]
                    .to_vec(),
                session.binding.clone(),
                session.handle(),
                session.secret,
            )
        };

        let (upcoming, skipped, _) = self
            .resolve_queue_tracks(principal, upcoming_track_ids, 0, max_bits)
            .await?;

        let mut new_tracks = current_prefix;
        let room_left = MAX_QUEUE_TRACKS.saturating_sub(new_tracks.len());
        new_tracks.extend(upcoming.into_iter().take(room_left));

        // Pre-check global track ceiling before pushing to the speaker.
        {
            let reg = self.sessions.read().await;
            let current_total = reg.total_queued_tracks();
            let old_len = reg
                .by_id
                .get(session_id)
                .filter(|s| s.user.user_id == principal.user_id() && s.secret == secret)
                .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?
                .queue
                .tracks
                .len();
            if current_total.saturating_sub(old_len) + new_tracks.len() > MAX_GLOBAL_QUEUED_TRACKS {
                return Err(SpeakerError::Capacity(
                    "global speaker queue track limit reached".to_owned(),
                ));
            }
        }

        let mut candidate_handle = base_handle;
        candidate_handle.tracks = new_tracks.clone();
        candidate_handle.queue_version += 1;

        let driver = self.transport_for(binding.transport)?;
        driver
            .sync_queue(&candidate_handle, &binding, current_index)
            .await?;

        let (view, changed) = {
            let mut reg = self.sessions.write().await;
            let current_total = reg.total_queued_tracks();
            let old_len = reg
                .by_id
                .get(session_id)
                .filter(|s| s.user.user_id == principal.user_id() && s.secret == secret)
                .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?
                .queue
                .tracks
                .len();
            if current_total.saturating_sub(old_len) + new_tracks.len() > MAX_GLOBAL_QUEUED_TRACKS {
                return Err(SpeakerError::Capacity(
                    "global speaker queue track limit reached".to_owned(),
                ));
            }
            let session = reg
                .by_id
                .get_mut(session_id)
                .filter(|s| s.user.user_id == principal.user_id() && s.secret == secret)
                .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?;
            session.queue.tracks = new_tracks;
            session.queue.version += 1;
            session.skipped_count = skipped;
            session.last_activity_ms = self.clock.now_ms();
            (session.view(), session.changed_event())
        };

        self.events
            .notify(principal.user_id(), UserNotice::SonosChanged(changed));
        Ok(view)
    }

    /// Update room grouping membership on an owned LAN session.
    /// Recomputes track conversion targets and re-syncs `Q:0` whenever the
    /// group's bit-depth ceiling changes (for example adding or removing S1).
    pub async fn set_group(
        &self,
        principal: &Principal,
        session_id: &str,
        member_ids: &[String],
    ) -> Result<SonosSessionView, SpeakerError> {
        self.check_local_permission(principal)?;
        self.sweep_expired().await;

        let op_lock = self.owned_session_lock(principal, session_id).await?;
        if member_ids.is_empty() || member_ids.len() > MAX_GROUP_MEMBERS {
            return Err(SpeakerError::InvalidInput(format!(
                "member_ids must contain between 1 and {MAX_GROUP_MEMBERS} rooms"
            )));
        }
        let mut seen = HashSet::with_capacity(member_ids.len());
        for id in member_ids {
            if id.trim().is_empty() || !seen.insert(id.as_str()) {
                return Err(SpeakerError::InvalidInput(
                    "member_ids must not contain empty or duplicate speaker ids".to_owned(),
                ));
            }
        }
        let _op = op_lock.lock().await;

        let (handle, binding, secret) = self.owned_session_handles(principal, session_id).await?;
        let user = Self::user_context(principal);
        let driver = self.transport_for(binding.transport)?;
        let updated_members = driver
            .set_group_members(&user, &handle, &binding.coordinator_id, member_ids)
            .await?;

        // Re-fetch room display name & bit depth ceiling after grouping change;
        // fall back conservatively to 16-bit if discovery fails so S1 hardware
        // can never receive a 24-bit stream.
        let updated_room = driver.list_rooms(&user, true).await.ok().and_then(|rooms| {
            rooms
                .into_iter()
                .find(|r| r.coordinator_id == binding.coordinator_id)
        });
        let new_max_bits = updated_room.as_ref().map_or(16, |r| r.max_bit_depth);

        // Update binding.max_bit_depth immediately for safety, but do not commit
        // candidate queue tracks/version until `sync_queue()` succeeds.
        let resync_plan = {
            let mut reg = self.sessions.write().await;
            let session = reg
                .by_id
                .get_mut(session_id)
                .filter(|s| s.user.user_id == principal.user_id() && s.secret == secret)
                .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?;
            let old_max_bits = session.binding.max_bit_depth;
            session.binding.member_ids = updated_members;
            if let Some(room) = updated_room {
                session.binding.room_name = room.name;
            }
            session.binding.max_bit_depth = new_max_bits;
            session.last_activity_ms = self.clock.now_ms();
            let mut candidate_tracks = session.queue.tracks.clone();
            for track in &mut candidate_tracks {
                recompute_track_for_ceiling(track, new_max_bits);
            }
            if new_max_bits != old_max_bits || candidate_tracks != session.queue.tracks {
                let mut candidate_handle = session.handle();
                candidate_handle.tracks = candidate_tracks.clone();
                candidate_handle.queue_version += 1;
                Some((
                    candidate_handle,
                    session.binding.clone(),
                    session.queue.current_index,
                    candidate_tracks,
                ))
            } else {
                None
            }
        };

        if let Some((sync_handle, sync_binding, current_index, tracks)) = resync_plan {
            if let Err(err) = driver
                .sync_queue(&sync_handle, &sync_binding, current_index)
                .await
            {
                tracing::warn!(%err, session_id = %session_id, "speaker queue resync failed after grouping change");
                return Err(err);
            }
            let mut reg = self.sessions.write().await;
            let session = reg
                .by_id
                .get_mut(session_id)
                .filter(|s| s.user.user_id == principal.user_id() && s.secret == secret)
                .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?;
            session.queue.tracks = tracks;
            session.queue.version += 1;
            session.prefetch_pins.clear();
            session.last_activity_ms = self.clock.now_ms();
        }

        let (view, changed) = {
            let reg = self.sessions.read().await;
            let session = reg
                .by_id
                .get(session_id)
                .filter(|s| s.user.user_id == principal.user_id() && s.secret == secret)
                .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?;
            (session.view(), session.changed_event())
        };

        self.events
            .notify(principal.user_id(), UserNotice::SonosChanged(changed));
        Ok(view)
    }

    /// Stop or release control of an owned session.
    ///
    /// - `release_only = false`: stops the speaker, removes the session, and
    ///   immediately revokes all media/cover tokens.
    /// - `release_only = true`: drops browser control ("Let room play on by itself")
    ///   while keeping the session's signed media URLs alive until the queue
    ///   finishes, external takeover occurs, TTL expires, or a kill-switch triggers.
    pub async fn stop(
        &self,
        principal: &Principal,
        session_id: &str,
        release_only: bool,
    ) -> Result<(), SpeakerError> {
        let op_lock = self.owned_session_lock(principal, session_id).await?;
        let _op = op_lock.lock().await;

        if release_only {
            let released = {
                let mut reg = self.sessions.write().await;
                let Some(session) = reg
                    .by_id
                    .get_mut(session_id)
                    .filter(|s| s.user.user_id == principal.user_id())
                else {
                    return Err(SpeakerError::NotFound(
                        "speaker session not found".to_owned(),
                    ));
                };
                session.released = true;
                session.last_activity_ms = self.clock.now_ms();
                (
                    session.user.user_id.clone(),
                    session.session_id.clone(),
                    session.binding.room_id.clone(),
                )
            };
            self.playback.clear_presence(&released.0);
            self.events.notify(
                &released.0,
                UserNotice::SonosEnd(SonosEnd {
                    session_id: released.1,
                    room_id: released.2,
                    reason: "released".to_owned(),
                }),
            );
            return Ok(());
        }

        let removed = {
            let mut reg = self.sessions.write().await;
            let owned = reg
                .by_id
                .get(session_id)
                .is_some_and(|s| s.user.user_id == principal.user_id());
            if !owned {
                return Err(SpeakerError::NotFound(
                    "speaker session not found".to_owned(),
                ));
            }
            reg.by_id.remove(session_id)
        };
        if let Some(session) = removed {
            self.cleanup_ended_sessions(vec![session], true, "stopped")
                .await;
        }
        Ok(())
    }

    async fn owned_session_lock(
        &self,
        principal: &Principal,
        session_id: &str,
    ) -> Result<Arc<AsyncMutex<()>>, SpeakerError> {
        let reg = self.sessions.read().await;
        reg.by_id
            .get(session_id)
            .filter(|s| s.user.user_id == principal.user_id())
            .map(|s| Arc::clone(&s.op_lock))
            .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))
    }

    async fn owned_session_handles(
        &self,
        principal: &Principal,
        session_id: &str,
    ) -> Result<(SessionHandle, TransportBinding, [u8; 32]), SpeakerError> {
        let reg = self.sessions.read().await;
        let session = reg
            .by_id
            .get(session_id)
            .filter(|s| s.user.user_id == principal.user_id())
            .ok_or_else(|| SpeakerError::NotFound("speaker session not found".to_owned()))?;
        Ok((session.handle(), session.binding.clone(), session.secret))
    }
}

fn random_secret() -> Result<[u8; 32], SpeakerError> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf)
        .map_err(|_| SpeakerError::Internal("entropy unavailable".to_owned()))?;
    Ok(buf)
}
