//! Local LAN Sonos UPnP transport (`LocalSonosTransport`).
//!
//! Implements [`SpeakerTransport`] over Sonos port `:1400` UPnP/SOAP with:
//! - Singleflight + 8 s TTL caching on `list_rooms()` (bypassed by admin discover)
//! - Parallel `WholeFiles` prep for `start_idx` during `load_and_play`
//! - 16-item `AddMultipleURIsToQueue` initial batch + async remaining batches
//! - Live `sync_queue()` strictly after the active track index
//! - Native room grouping/ungrouping refusing `Invisible="1"` satellites or
//!   removing the active coordinator without transfer.

pub mod didl;
pub mod discovery;
pub mod poller;
pub mod soap;

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::SonosSettings;
use droppedneedle_media::stream::local_files::{LibraryFiles, RestrictedTrack};
use droppedneedle_media::stream::whole::{CacheKey, Target, WholeFiles, is_lossless_codec};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;

use self::didl::build_didl_lite;
use self::discovery::discover_rooms;
use self::soap::SoapClient;
use crate::speakers::media_routes::{sign_cover_url, sign_media_url};
use crate::speakers::transport::{
    BoxFuture, SessionHandle, SpeakerError, SpeakerRoom, SpeakerTrack, SpeakerTransport,
    SpeakerTransportKind, TransportBinding, TransportCommand, UserContext,
};

/// TTL for cached LAN room discovery results.
const ROOM_CACHE_TTL: Duration = Duration::from_secs(8);

/// Number of tracks pushed per `AddMultipleURIsToQueue` batch.
const ENQUEUE_BATCH_SIZE: usize = 16;

/// Maximum group members accepted in one `set_group_members` call.
pub const MAX_GROUP_MEMBERS: usize = 64;

type DiscoveryOutcome = Result<Vec<SpeakerRoom>, SpeakerError>;

#[derive(Default)]
struct DiscoveryState {
    cached: Option<(Instant, Vec<SpeakerRoom>)>,
    in_flight: Option<watch::Receiver<Option<DiscoveryOutcome>>>,
}

/// RAII guard ensuring a cancelled discovery leader clears `in_flight` so
/// waiting callers retry cleanly instead of observing a stale channel.
struct DiscoveryLeaderGuard {
    state: Arc<StdMutex<DiscoveryState>>,
    tx: Option<watch::Sender<Option<DiscoveryOutcome>>>,
}

impl DiscoveryLeaderGuard {
    fn complete(mut self, outcome: DiscoveryOutcome) -> DiscoveryOutcome {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Ok(ref rooms) = outcome {
                state.cached = Some((Instant::now(), rooms.clone()));
            }
            state.in_flight = None;
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(outcome.clone()));
        }
        outcome
    }
}

impl Drop for DiscoveryLeaderGuard {
    fn drop(&mut self) {
        if self.tx.is_some() {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.in_flight = None;
        }
    }
}

#[derive(Default)]
struct SessionEnqueueState {
    /// Per-session cancellation token for any background remaining-batch enqueue.
    cancels: HashMap<String, CancellationToken>,
    /// Per-session JoinHandle so callers can await task exit before mutating Q:0.
    handles: HashMap<String, JoinHandle<()>>,
    /// Number of tracks currently enqueued on the speaker's `Q:0` for each session.
    enqueued_len: HashMap<String, usize>,
}

/// Local LAN UPnP `:1400` driver implementing [`SpeakerTransport`].
#[derive(Clone)]
pub struct LocalSonosTransport {
    soap: SoapClient,
    settings: Live<SonosSettings>,
    whole_files: Arc<WholeFiles>,
    library_files: LibraryFiles,
    extra_seeds: Vec<IpAddr>,
    ssdp_enabled: bool,
    discovery: Arc<StdMutex<DiscoveryState>>,
    enqueues: Arc<Mutex<SessionEnqueueState>>,
}

impl LocalSonosTransport {
    /// Build a production local Sonos transport (`extra_seeds = []`, `ssdp_enabled = true`).
    pub fn new(
        soap: SoapClient,
        settings: Live<SonosSettings>,
        whole_files: Arc<WholeFiles>,
        library_files: LibraryFiles,
        extra_seeds: Vec<IpAddr>,
        ssdp_enabled: bool,
    ) -> Self {
        Self {
            soap,
            settings,
            whole_files,
            library_files,
            extra_seeds,
            ssdp_enabled,
            discovery: Arc::new(StdMutex::new(DiscoveryState::default())),
            enqueues: Arc::new(Mutex::new(SessionEnqueueState::default())),
        }
    }

    /// Access the underlying SOAP client (for the active-session poller).
    #[must_use]
    pub fn soap(&self) -> &SoapClient {
        &self.soap
    }

    /// Drop any cached room list (called after grouping or settings changes).
    pub async fn invalidate_cache(&self) {
        let mut state = self
            .discovery
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.cached = None;
    }

    /// Cancel and await any background queue-batch task for `session_id`, removing
    /// tracked queue length.
    pub async fn cancel_background_enqueue(&self, session_id: &str) {
        let handle = {
            let mut state = self.enqueues.lock().await;
            if let Some(tok) = state.cancels.remove(session_id) {
                tok.cancel();
            }
            state.enqueued_len.remove(session_id);
            state.handles.remove(session_id)
        };
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Stop any background enqueue task and await its exit before mutating `Q:0`,
    /// returning the exact enqueued length recorded once the task has exited.
    async fn stop_background_enqueue_for_sync(&self, session_id: &str) -> Option<usize> {
        let handle = {
            let mut state = self.enqueues.lock().await;
            if let Some(tok) = state.cancels.remove(session_id) {
                tok.cancel();
            }
            state.handles.remove(session_id)
        };
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        let state = self.enqueues.lock().await;
        state.enqueued_len.get(session_id).copied()
    }

    fn configured_seeds(&self) -> Vec<IpAddr> {
        let mut out = self.extra_seeds.clone();
        if let Some(sonos) = self.settings.read() {
            for raw in &sonos.local_seed_ips {
                if let Ok(ip) = raw.trim().parse::<IpAddr>() {
                    out.push(ip.to_canonical());
                }
            }
        }
        out
    }

    /// Kick off `WholeFiles::prefetch` for a converted track without blocking.
    pub async fn prefetch_track(&self, user: &UserContext, track: &SpeakerTrack) {
        if !track.converted || !self.whole_files.available() {
            return;
        }
        let located = match self.locate_for_user(user, &track.track_id).await {
            Some((located, meta)) => (located, meta),
            None => return,
        };
        let target = Target::up_to_48k(
            track.sample_rate,
            track.bit_depth,
            is_lossless_codec(&track.codec),
            track.target_bits,
        );
        let key = CacheKey::from_metadata(&track.track_id, &located.1, target);
        self.whole_files
            .prefetch(key, located.0, target, user.user_id.clone())
            .await;
    }

    async fn locate_for_user(
        &self,
        user: &UserContext,
        track_id: &str,
    ) -> Option<(
        droppedneedle_media::stream::local_files::LocatedFile,
        std::fs::Metadata,
    )> {
        let opened = if user.restricted {
            match self
                .library_files
                .track_for_restricted(&user.user_id, track_id)
                .await
            {
                Ok(RestrictedTrack::Allowed(file)) => {
                    self.library_files.open_catalog_file(file).await.ok()
                }
                _ => None,
            }
        } else {
            self.library_files.locate_track(track_id).await.ok()
        }?;
        Some((opened.located, opened.metadata))
    }

    fn build_uri_pair(session: &SessionHandle, track: &SpeakerTrack) -> (String, String) {
        let media_url = sign_media_url(
            &session.base_url,
            &session.session_id,
            &session.session_secret,
            &track.item_id,
            track.delivery_extension(),
        );
        let cover_url = track.cover_available.then(|| {
            sign_cover_url(
                &session.base_url,
                &session.session_id,
                &session.session_secret,
                &track.item_id,
            )
        });
        let didl = build_didl_lite(track, &media_url, cover_url.as_deref());
        (media_url, didl)
    }

    async fn discover_singleflight(&self, bypass_cache: bool) -> DiscoveryOutcome {
        loop {
            let (leader, mut wait_rx) = {
                let mut state = self
                    .discovery
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if !bypass_cache
                    && let Some((at, ref rooms)) = state.cached
                    && at.elapsed() < ROOM_CACHE_TTL
                {
                    return Ok(rooms.clone());
                }
                if !bypass_cache && let Some(ref rx) = state.in_flight {
                    (None, Some(rx.clone()))
                } else {
                    let (tx, rx) = watch::channel(None);
                    state.in_flight = Some(rx);
                    (
                        Some(DiscoveryLeaderGuard {
                            state: Arc::clone(&self.discovery),
                            tx: Some(tx),
                        }),
                        None,
                    )
                }
            };

            if let Some(mut rx) = wait_rx.take() {
                loop {
                    if let Some(outcome) = rx.borrow_and_update().clone() {
                        return outcome;
                    }
                    if rx.changed().await.is_err() {
                        // Leader was cancelled before publishing; loop around to
                        // take over discovery cleanly.
                        break;
                    }
                }
                continue;
            }

            if let Some(guard) = leader {
                let seeds = self.configured_seeds();
                let outcome = discover_rooms(&self.soap, &seeds, self.ssdp_enabled).await;
                return guard.complete(outcome);
            }
        }
    }
}

impl SpeakerTransport for LocalSonosTransport {
    fn kind(&self) -> SpeakerTransportKind {
        SpeakerTransportKind::SonosLan
    }

    fn list_rooms(
        &self,
        _user: &UserContext,
        bypass_cache: bool,
    ) -> BoxFuture<'_, Result<Vec<SpeakerRoom>, SpeakerError>> {
        Box::pin(async move {
            let enabled = self
                .settings
                .read()
                .is_some_and(|sonos| sonos.local_ready());
            if !enabled {
                return Ok(Vec::new());
            }
            self.discover_singleflight(bypass_cache).await
        })
    }

    fn load_and_play(
        &self,
        session: &SessionHandle,
        room: &SpeakerRoom,
        start_idx: usize,
        pos_ms: u64,
        play: bool,
    ) -> BoxFuture<'_, Result<TransportBinding, SpeakerError>> {
        let session = session.clone();
        let room = room.clone();
        Box::pin(async move {
            let ip: IpAddr = room
                .coordinator_ip
                .as_deref()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| {
                    SpeakerError::Unreachable("room has no reachable LAN IP".to_owned())
                })?;

            if session.cancel.is_cancelled() {
                return Err(SpeakerError::Disabled);
            }
            self.cancel_background_enqueue(&session.session_id).await;
            if session.cancel.is_cancelled() {
                return Err(SpeakerError::Disabled);
            }

            // Start WholeFiles prep for start_idx (and lookahead) in parallel with
            // clearing Q:0 so converted tracks are ready when the speaker fetches them.
            let initial_end = (start_idx + ENQUEUE_BATCH_SIZE).min(session.tracks.len());
            let start_track = session.tracks.get(start_idx).cloned();
            let next_track = session.tracks.get(start_idx + 1).cloned();
            let clear_res = tokio::join!(
                async {
                    if let Some(ref t) = start_track {
                        self.prefetch_track(&session.user, t).await;
                    }
                    if let Some(ref t) = next_track {
                        self.prefetch_track(&session.user, t).await;
                    }
                },
                self.soap.remove_all_tracks_from_queue(ip),
            )
            .1;
            clear_res?;
            if session.cancel.is_cancelled() {
                return Err(SpeakerError::Disabled);
            }

            // Push initial batch(es) up through start_idx + up to 16 tracks.
            let mut cursor = 0usize;
            while cursor < initial_end {
                if session.cancel.is_cancelled() {
                    return Err(SpeakerError::Disabled);
                }
                let batch_end = (cursor + ENQUEUE_BATCH_SIZE).min(initial_end);
                let items: Vec<(String, String)> = session.tracks[cursor..batch_end]
                    .iter()
                    .map(|t| Self::build_uri_pair(&session, t))
                    .collect();
                let _ = self
                    .soap
                    .add_multiple_uris_to_queue(ip, &items, cursor + 1, None)
                    .await
                    .map_err(|(_, err)| err)?;
                if session.cancel.is_cancelled() {
                    return Err(SpeakerError::Disabled);
                }
                cursor = batch_end;
            }

            let queue_uri = format!("x-rincon-queue:{}#0", room.coordinator_id);
            self.soap.set_av_transport_uri(ip, &queue_uri, "").await?;
            if session.cancel.is_cancelled() {
                return Err(SpeakerError::Disabled);
            }
            self.soap.seek_track(ip, start_idx + 1).await?;
            if session.cancel.is_cancelled() {
                return Err(SpeakerError::Disabled);
            }
            if pos_ms > 0 {
                let _ = self.soap.seek_rel_time(ip, pos_ms).await;
                if session.cancel.is_cancelled() {
                    return Err(SpeakerError::Disabled);
                }
            }
            if play {
                self.soap.play(ip).await?;
                if session.cancel.is_cancelled() {
                    return Err(SpeakerError::Disabled);
                }
            }

            // Record how many tracks are enqueued and asynchronously enqueue the rest
            // in 16-item batches if the queue has more than `initial_end` tracks.
            {
                let mut enq = self.enqueues.lock().await;
                enq.enqueued_len
                    .insert(session.session_id.clone(), initial_end);
                if initial_end < session.tracks.len() {
                    let cancel = CancellationToken::new();
                    enq.cancels
                        .insert(session.session_id.clone(), cancel.clone());
                    let soap = self.soap.clone();
                    let enqueues = Arc::clone(&self.enqueues);
                    let remaining: Vec<(String, String)> = session.tracks[initial_end..]
                        .iter()
                        .map(|t| Self::build_uri_pair(&session, t))
                        .collect();
                    let sid = session.session_id.clone();
                    let handle = tokio::spawn(async move {
                        let mut offset = initial_end;
                        for chunk in remaining.chunks(ENQUEUE_BATCH_SIZE) {
                            if cancel.is_cancelled() {
                                break;
                            }
                            let (added, err) = match soap
                                .add_multiple_uris_to_queue(ip, chunk, offset + 1, Some(&cancel))
                                .await
                            {
                                Ok(added) => (added, None),
                                Err((added, err)) => (added, Some(err)),
                            };
                            // Always record the exact accepted count before checking
                            // cancellation or a mid-batch error so sync_queue() removes
                            // the right Q:0 tail.
                            offset += added;
                            {
                                let mut st = enqueues.lock().await;
                                if st.enqueued_len.contains_key(&sid) {
                                    st.enqueued_len.insert(sid.clone(), offset);
                                }
                            }
                            if err.is_some() || cancel.is_cancelled() || added < chunk.len() {
                                break;
                            }
                        }
                    });
                    enq.handles.insert(session.session_id.clone(), handle);
                }
            }

            let member_ids = room.members.iter().map(|m| m.id.clone()).collect();
            Ok(TransportBinding {
                transport: SpeakerTransportKind::SonosLan,
                room_id: room.id,
                room_name: room.name,
                coordinator_id: room.coordinator_id,
                coordinator_ip: Some(ip),
                max_bit_depth: room.max_bit_depth,
                base_url: session.base_url,
                member_ids,
                remote_session_id: None,
            })
        })
    }

    fn send_command(
        &self,
        _session: &SessionHandle,
        binding: &TransportBinding,
        cmd: TransportCommand,
    ) -> BoxFuture<'_, Result<(), SpeakerError>> {
        let binding = binding.clone();
        Box::pin(async move {
            let ip = binding
                .coordinator_ip
                .ok_or_else(|| SpeakerError::Unreachable("active room has no LAN IP".to_owned()))?;
            match cmd {
                TransportCommand::Play => self.soap.play(ip).await,
                TransportCommand::Pause => self.soap.pause(ip).await,
                TransportCommand::Next => self.soap.next(ip).await,
                TransportCommand::Previous => self.soap.previous(ip).await,
                TransportCommand::Seek { position_ms } => {
                    self.soap.seek_rel_time(ip, position_ms).await
                }
                TransportCommand::Jump { track_index } => {
                    self.soap.seek_track(ip, track_index + 1).await
                }
                TransportCommand::SetVolume { volume } => {
                    self.soap.set_group_volume(ip, volume).await
                }
                TransportCommand::SetMute { muted } => self.soap.set_group_mute(ip, muted).await,
            }
        })
    }

    fn sync_queue(
        &self,
        session: &SessionHandle,
        binding: &TransportBinding,
        current_index: usize,
    ) -> BoxFuture<'_, Result<(), SpeakerError>> {
        let session = session.clone();
        let binding = binding.clone();
        Box::pin(async move {
            let ip = binding
                .coordinator_ip
                .ok_or_else(|| SpeakerError::Unreachable("active room has no LAN IP".to_owned()))?;
            // Stop and await any older background enqueue first so Q:0 indices never race.
            let prev_len = self
                .stop_background_enqueue_for_sync(&session.session_id)
                .await
                .unwrap_or(session.tracks.len());

            let remove_start_1_based = current_index + 2;
            let to_remove = prev_len.saturating_sub(current_index + 1);
            if to_remove > 0 {
                self.soap
                    .remove_track_range_from_queue(ip, remove_start_1_based, to_remove)
                    .await?;
            }

            let tail_start = (current_index + 1).min(session.tracks.len());
            let mut cursor = tail_start;
            while cursor < session.tracks.len() {
                let end = (cursor + ENQUEUE_BATCH_SIZE).min(session.tracks.len());
                let items: Vec<(String, String)> = session.tracks[cursor..end]
                    .iter()
                    .map(|t| Self::build_uri_pair(&session, t))
                    .collect();
                let accepted = self
                    .soap
                    .add_multiple_uris_to_queue(ip, &items, cursor + 1, None)
                    .await
                    .map_err(|(_, err)| err)?;
                if accepted == 0 {
                    return Err(SpeakerError::Unreachable(
                        "speaker did not accept queued tracks".to_owned(),
                    ));
                }
                cursor += accepted;
            }

            let mut enq = self.enqueues.lock().await;
            enq.enqueued_len
                .insert(session.session_id, session.tracks.len());
            Ok(())
        })
    }

    fn set_group_members(
        &self,
        _user: &UserContext,
        _session: &SessionHandle,
        coordinator_id: &str,
        member_ids: &[String],
    ) -> BoxFuture<'_, Result<Vec<String>, SpeakerError>> {
        let coordinator_id = coordinator_id.to_owned();
        let member_ids = member_ids.to_vec();
        Box::pin(async move {
            if member_ids.is_empty() || member_ids.len() > MAX_GROUP_MEMBERS {
                return Err(SpeakerError::InvalidInput(format!(
                    "member_ids must contain between 1 and {MAX_GROUP_MEMBERS} rooms"
                )));
            }
            let mut seen = HashSet::with_capacity(member_ids.len());
            for id in &member_ids {
                if id.trim().is_empty() || !seen.insert(id.as_str()) {
                    return Err(SpeakerError::InvalidInput(
                        "member_ids must not contain empty or duplicate speaker ids".to_owned(),
                    ));
                }
            }
            if !member_ids.iter().any(|id| id == &coordinator_id) {
                return Err(SpeakerError::InvalidInput(
                    "cannot remove the active group coordinator without switching rooms".to_owned(),
                ));
            }
            let rooms = self.discover_singleflight(true).await?;
            let mut visible_ips: HashMap<String, IpAddr> = HashMap::new();
            let mut current_group_members: Vec<String> = Vec::new();
            for room in &rooms {
                for m in &room.members {
                    if let Some(ip_str) = &m.ip
                        && let Ok(ip) = ip_str.parse::<IpAddr>()
                    {
                        visible_ips.insert(m.id.clone(), ip.to_canonical());
                    }
                    if room.coordinator_id == coordinator_id {
                        current_group_members.push(m.id.clone());
                    }
                }
            }
            if !visible_ips.contains_key(&coordinator_id) {
                return Err(SpeakerError::NotFound(
                    "group coordinator speaker was not found on the network".to_owned(),
                ));
            }
            for target_id in &member_ids {
                if !visible_ips.contains_key(target_id) {
                    return Err(SpeakerError::InvalidInput(
                        "requested speaker is not an addressable room (satellites cannot be grouped directly)"
                            .to_owned(),
                    ));
                }
            }

            // Ungroup members removed from the coordinator's group.
            for existing_id in &current_group_members {
                if existing_id != &coordinator_id
                    && !member_ids.contains(existing_id)
                    && let Some(&ip) = visible_ips.get(existing_id)
                {
                    self.soap.become_coordinator_of_standalone_group(ip).await?;
                }
            }

            // Join new members to the coordinator.
            let join_uri = format!("x-rincon:{coordinator_id}");
            for target_id in &member_ids {
                if target_id != &coordinator_id
                    && !current_group_members.contains(target_id)
                    && let Some(&ip) = visible_ips.get(target_id)
                {
                    self.soap.set_av_transport_uri(ip, &join_uri, "").await?;
                }
            }

            self.invalidate_cache().await;
            Ok(member_ids)
        })
    }

    fn teardown(
        &self,
        session: &SessionHandle,
        binding: &TransportBinding,
        stop_speaker: bool,
    ) -> BoxFuture<'_, Result<(), SpeakerError>> {
        let sid = session.session_id.clone();
        let binding = binding.clone();
        Box::pin(async move {
            self.cancel_background_enqueue(&sid).await;
            if stop_speaker && let Some(ip) = binding.coordinator_ip {
                let _ = self.soap.stop(ip).await;
            }
            Ok(())
        })
    }
}
