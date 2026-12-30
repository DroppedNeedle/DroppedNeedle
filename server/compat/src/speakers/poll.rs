//! Active LAN session polling and permitted track resolution for [`SpeakerService`].

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_kernel::events::{SonosChanged, SonosEnd, UserNotice};
use droppedneedle_media::playback::rules::should_scrobble_native;
use droppedneedle_media::stream::whole::{
    CacheKey, Target, is_lossless_codec, sonos_needs_conversion,
};
use uuid::Uuid;

use super::media_routes::verify_item_token;
use super::queue::MAX_QUEUE_TRACKS;
use super::sonos_cloud::rollback::{CloudRollbackSlot, has_newer_cloud_owner};
use super::transport::{
    SessionHandle, SpeakerError, SpeakerTrack, SpeakerTransportKind, TransportBinding, UserContext,
};
use super::{ActiveSession, SpeakerService};
use crate::playback::Reporter;

/// RAII cleanup for a pending speaker session inserted before UPnP I/O.
/// Unless committed after the session is ready, Drop spawns a cleanup task
/// that removes the session, stops the speaker, and wakes the poller.
pub(super) struct PendingSessionGuard {
    service: SpeakerService,
    session_id: String,
    secret: [u8; 32],
    rollback: CloudRollbackSlot,
    committed: bool,
}

impl PendingSessionGuard {
    pub(super) fn new(
        service: SpeakerService,
        session_id: String,
        secret: [u8; 32],
        rollback: CloudRollbackSlot,
    ) -> Self {
        Self {
            service,
            session_id,
            secret,
            rollback,
            committed: false,
        }
    }

    pub(super) fn commit(mut self) {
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
        let rollback = self.rollback.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                service
                    .cleanup_pending_session(&session_id, secret, &rollback)
                    .await;
            });
        }
    }
}

impl SpeakerService {
    pub(super) async fn cleanup_pending_session(
        &self,
        session_id: &str,
        secret: [u8; 32],
        rollback: &CloudRollbackSlot,
    ) {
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
            let handle = session.handle();
            self.teardown_binding(&handle, &session.binding, true).await;
        } else if let Some(state) = rollback.claim() {
            let newer_owner = self
                .cloud_newer_owner(session_id, None, &state.group_id)
                .await;
            self.cloud.execute_rollback(state, newer_owner, true).await;
        }
        self.activity_notify.notify_one();
    }

    async fn cloud_newer_owner(
        &self,
        own_session_id: &str,
        room_id: Option<&str>,
        coordinator_id: &str,
    ) -> bool {
        has_newer_cloud_owner(
            Arc::downgrade(&self.sessions),
            own_session_id,
            room_id,
            coordinator_id,
        )
        .await
    }

    /// Tear down one session binding, avoiding group-scoped Cloud
    /// unsubscribes or pause when a newer Cloud session owns the room.
    pub(super) async fn teardown_binding(
        &self,
        handle: &SessionHandle,
        binding: &TransportBinding,
        stop_speaker: bool,
    ) {
        if binding.transport == SpeakerTransportKind::SonosCloud {
            let newer_owner = self
                .cloud_newer_owner(
                    &handle.session_id,
                    Some(&binding.room_id),
                    &binding.coordinator_id,
                )
                .await;
            let slot = &handle.cloud_rollback;
            if slot.has_state() {
                if let Some(state) = slot.claim() {
                    self.cloud
                        .execute_rollback(state, newer_owner, stop_speaker)
                        .await;
                }
                return;
            }
            if slot.is_claimed() {
                return;
            }
            self.cloud
                .teardown_with_link(&handle.user.user_id, binding, stop_speaker, newer_owner)
                .await;
            return;
        }
        if let Ok(driver) = self.transport_for(binding.transport) {
            let _ = driver.teardown(handle, binding, stop_speaker).await;
        }
    }

    /// Returns `None` when idle (zero active LAN sessions), or `Some(any_playing)`.
    pub(crate) async fn next_poll_interval(&self) -> Option<bool> {
        let reg = self.sessions.read().await;
        let mut has_any = false;
        let mut any_playing = false;
        for session in reg.by_id.values() {
            if session.ready && session.binding.transport == SpeakerTransportKind::SonosLan {
                has_any = true;
                if session.playing {
                    any_playing = true;
                }
            }
        }
        has_any.then_some(any_playing)
    }

    /// Poll active LAN sessions for transport state, position, volume, external
    /// takeover, play counting, and lookahead prefetching.
    pub(crate) async fn poll_local_sessions(&self) {
        let targets: Vec<(String, IpAddr)> = {
            let reg = self.sessions.read().await;
            reg.by_id
                .values()
                .filter(|s| s.ready && s.binding.transport == SpeakerTransportKind::SonosLan)
                .filter_map(|s| {
                    s.binding
                        .coordinator_ip
                        .map(|ip| (s.session_id.clone(), ip))
                })
                .collect()
        };
        for (session_id, ip) in targets {
            let Ok(tinfo) = self.local.soap().get_transport_info(ip).await else {
                continue;
            };
            let Ok(pinfo) = self.local.soap().get_position_info(ip).await else {
                continue;
            };
            let vol = self.local.soap().get_group_volume(ip).await.ok();
            let mute = self.local.soap().get_group_mute(ip).await.ok();

            let mut prefetch_pair: Option<(UserContext, SpeakerTrack)> = None;
            let mut emit_change: Option<(String, SonosChanged)> = None;
            let mut ended_sessions: Vec<ActiveSession> = Vec::new();

            {
                let mut reg = self.sessions.write().await;
                let Some(session) = reg.by_id.get_mut(&session_id) else {
                    continue;
                };
                if !session.ready {
                    continue;
                }
                // Detect external takeover: TrackURI must either be empty, point to our
                // session's `/sonos/s/{session_id}/` media path, or equal this exact
                // coordinator's queue URI (`x-rincon-queue:{coordinator_id}#0`). Any other
                // URI (including another coordinator's queue) means external takeover.
                let our_marker = format!("/sonos/s/{session_id}/");
                let our_queue_uri = format!("x-rincon-queue:{}#0", session.binding.coordinator_id);
                let external_takeover = !pinfo.track_uri.is_empty()
                    && !pinfo.track_uri.contains(&our_marker)
                    && pinfo.track_uri != our_queue_uri;

                let now_playing = matches!(tinfo.state.as_str(), "PLAYING" | "TRANSITIONING");
                let finished_stopped =
                    tinfo.state == "STOPPED" && session.saw_playing && !session.playing;

                if external_takeover || finished_stopped {
                    if let Some(ended) = reg.by_id.remove(&session_id) {
                        ended_sessions.push(ended);
                    }
                } else {
                    let prev_playing = session.playing;
                    let prev_idx = session.queue.current_index;
                    let prev_vol = session.volume;
                    let prev_muted = session.muted;

                    session.playing = now_playing;
                    if now_playing {
                        session.saw_playing = true;
                        session.last_activity_ms = self.clock.now_ms();
                    }
                    if pinfo.track_nr > 0 && pinfo.track_nr <= session.queue.tracks.len() {
                        session.queue.current_index = pinfo.track_nr - 1;
                    }
                    session.position_ms = pinfo.rel_time_ms;
                    if let Some(v) = vol {
                        session.volume = v;
                    }
                    if let Some(m) = mute {
                        session.muted = m;
                    }

                    // Record scrobble once the native play threshold is met.
                    if let Some(current) = session.queue.current().cloned() {
                        let dur = (current.duration_ms > 0).then_some(current.duration_ms as i64);
                        if should_scrobble_native(Some(session.position_ms as i64), dur)
                            && session.queue.mark_counted(&current.item_id)
                        {
                            self.playback.record_play(
                                &current.track_id,
                                &session.user.user_id,
                                None,
                            );
                        }
                        if !session.released {
                            self.playback.progress(
                                Reporter::Jellyfin,
                                &current.track_id,
                                &session.user.user_id,
                                Some("Sonos"),
                                Some(session.position_ms as i64),
                                !session.playing,
                            );
                        }
                    }

                    // Lookahead prefetch next track whenever current index changes.
                    if session.queue.current_index != prev_idx {
                        session.prefetch_pins.clear();
                        if let Some(next_track) = session.queue.next_track() {
                            prefetch_pair = Some((session.user.clone(), next_track.clone()));
                        }
                    }

                    if !session.released
                        && (session.playing != prev_playing
                            || session.queue.current_index != prev_idx
                            || session.volume != prev_vol
                            || session.muted != prev_muted)
                    {
                        emit_change = Some((session.user.user_id.clone(), session.changed_event()));
                    }
                }
            }

            if !ended_sessions.is_empty() {
                self.cleanup_ended_sessions(ended_sessions, false, "external")
                    .await;
            }
            if let Some((user, next_track)) = prefetch_pair {
                self.local.prefetch_track(&user, &next_track).await;
                self.retain_lookahead_pin(&session_id, &user, &next_track)
                    .await;
            }
            if let Some((uid, payload)) = emit_change {
                self.events.notify(&uid, UserNotice::SonosChanged(payload));
            }
        }
    }

    /// Pin an already-cached lookahead track on the session so LRU/clear cannot
    /// evict it before the speaker advances to it.
    async fn retain_lookahead_pin(
        &self,
        session_id: &str,
        user: &UserContext,
        track: &SpeakerTrack,
    ) {
        if !track.converted {
            return;
        }
        let meta = match self.library_files.locate_track(&track.track_id).await {
            Ok(opened) => opened.metadata,
            Err(_) => return,
        };
        let target = Target::up_to_48k(
            track.sample_rate,
            track.bit_depth,
            is_lossless_codec(&track.codec),
            track.target_bits,
        );
        let key = CacheKey::from_metadata(&track.track_id, &meta, target);
        if let Some(pin) = self.whole_files.pin_if_cached(&key).await {
            let mut reg = self.sessions.write().await;
            if let Some(session) = reg.by_id.get_mut(session_id)
                && session.user.user_id == user.user_id
            {
                if session.prefetch_pins.len() >= 2 {
                    session.prefetch_pins.remove(0);
                }
                session.prefetch_pins.push(pin);
            }
        }
    }

    pub(super) async fn resolve_queue_tracks(
        &self,
        principal: &Principal,
        track_ids: &[String],
        start_index: usize,
        max_bits: u8,
    ) -> Result<(Vec<SpeakerTrack>, usize, usize), SpeakerError> {
        let capped: Vec<String> = track_ids.iter().take(MAX_QUEUE_TRACKS).cloned().collect();
        let allowed = if principal.restricted() {
            Some(
                self.library_files
                    .may_play(principal.user_id(), &capped)
                    .await
                    .map_err(|e| SpeakerError::Internal(e.to_string()))?,
            )
        } else {
            None
        };

        let fetched = self
            .library
            .tracks_in_order(&LibraryView::everything(), &capped)
            .await
            .map_err(|e| SpeakerError::Internal(e.to_string()))?;
        let by_id: HashMap<&str, _> = fetched.iter().map(|t| (t.id.as_str(), t)).collect();

        let mut out = Vec::with_capacity(capped.len());
        let mut skipped = track_ids.len().saturating_sub(capped.len());
        let mut adjusted_start = 0usize;
        let mut start_set = false;

        for (idx, id) in capped.iter().enumerate() {
            let permitted = allowed.as_ref().is_none_or(|set| set.contains(id));
            let Some(track) = by_id.get(id.as_str()).filter(|_| permitted) else {
                skipped += 1;
                continue;
            };
            if idx >= start_index && !start_set {
                adjusted_start = out.len();
                start_set = true;
            }
            let codec = track.codec().to_owned();
            let converted = sonos_needs_conversion(
                &codec,
                track.sample_rate,
                track.bit_depth,
                track.channels,
                max_bits,
            );
            let target = Target::up_to_48k(
                track.sample_rate,
                track.bit_depth,
                is_lossless_codec(&codec),
                max_bits,
            );
            let (target_rate, target_bits) = if converted {
                (target.sample_rate, target.bit_depth)
            } else {
                (
                    track.sample_rate.unwrap_or(44_100).clamp(8_000, 48_000) as u32,
                    track.bit_depth.unwrap_or(16).clamp(8, 24) as u8,
                )
            };
            let duration_ms = track
                .duration_seconds
                .filter(|d| d.is_finite() && *d > 0.0)
                .map_or(0, |d| (d * 1000.0).round() as u64);

            out.push(SpeakerTrack {
                item_id: Uuid::new_v4().simple().to_string(),
                track_id: track.id.clone(),
                title: track.title.clone(),
                artist_name: track.artist_name.clone(),
                album_id: track.album_id.clone(),
                album_title: track.album_title.clone(),
                duration_ms,
                format: track.format.clone(),
                codec,
                sample_rate: track.sample_rate,
                bit_depth: track.bit_depth,
                channels: track.channels,
                bit_rate: track.bit_rate,
                cover_available: track.cover_available,
                converted,
                target_rate,
                target_bits,
            });
        }

        if !start_set && !out.is_empty() {
            adjusted_start = out.len() - 1;
        }
        Ok((out, skipped, adjusted_start))
    }

    /// True when Sonos Cloud Control is configured and enabled.
    #[must_use]
    pub fn cloud_enabled(&self) -> bool {
        self.settings.read().is_some_and(|s| s.cloud_ready())
    }

    /// Whether `user_id` has a usable Sonos Cloud account link.
    pub async fn cloud_linked(&self, user_id: &str) -> bool {
        self.cloud.cloud_linked(user_id).await
    }

    /// Speaker-reachable Cloud base URL (`speaker_address` + base path).
    pub fn cloud_speaker_base_url(&self) -> Result<String, SpeakerError> {
        self.cloud.speaker_base_url(&self.listener.base_path)
    }

    pub(crate) fn charge_webhook(&self, ip_key: &str) -> Option<u64> {
        let now = self.started.elapsed().as_secs_f64();
        let mut limits = self
            .rate_limits
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        limits.webhook_retry_after(ip_key, now)
    }

    pub(crate) fn check_transport_permission(
        &self,
        principal: &Principal,
        kind: SpeakerTransportKind,
    ) -> Result<(), SpeakerError> {
        let cfg = self.sonos_settings();
        match kind {
            SpeakerTransportKind::SonosLan => {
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
            SpeakerTransportKind::SonosCloud => {
                if !cfg.cloud_ready() {
                    return Err(SpeakerError::Disabled);
                }
                Ok(())
            }
        }
    }

    /// Verify a Cloud media/cover `?t=` token in constant time, requiring a
    /// Sonos Cloud session and expiring stale sessions on the way.
    pub(crate) async fn verify_cloud_session_item(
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
                if session.binding.transport != SpeakerTransportKind::SonosCloud {
                    return None;
                }
                if !verify_item_token(&session.secret, session_id, item_id, kind, token) {
                    return None;
                }
                let track = session.queue.find_item(item_id)?.clone();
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

    /// Verify a Cloud Queue `queue` token in constant time and return the
    /// session owner's id, expiring stale sessions on the way.
    pub(crate) async fn verify_cloud_queue_token(
        &self,
        session_id: &str,
        token: &str,
    ) -> Option<String> {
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
                if session.binding.transport != SpeakerTransportKind::SonosCloud {
                    return None;
                }
                if !verify_item_token(&session.secret, session_id, "queue", "queue", token) {
                    return None;
                }
                return Some(session.user.user_id.clone());
            }
        };
        if let Some(removed) = expired_session {
            self.cleanup_ended_sessions(vec![removed], false, "expired")
                .await;
        }
        None
    }

    /// Record activity for a successful audio stream fetch while the session
    /// is actively playing. Metadata, covers, denied requests, and streams on
    /// paused sessions must not extend the idle TTL.
    pub(crate) async fn note_media_activity(&self, session_id: &str) {
        let now_ms = self.clock.now_ms();
        let mut reg = self.sessions.write().await;
        if let Some(session) = reg.by_id.get_mut(session_id)
            && session.ready
            && session.playing
            && !session.is_expired(now_ms)
        {
            session.last_activity_ms = now_ms;
        }
    }

    /// Immediately revoke every active session of one transport for `user_id`.
    pub async fn revoke_user_transport(
        &self,
        user_id: &str,
        kind: SpeakerTransportKind,
        reason: &str,
    ) {
        let revoked: Vec<ActiveSession> = {
            let mut reg = self.sessions.write().await;
            let drop_ids: Vec<String> = reg
                .by_id
                .values()
                .filter(|s| s.user.user_id == user_id && s.binding.transport == kind)
                .map(|s| s.session_id.clone())
                .collect();
            drop_ids
                .into_iter()
                .filter_map(|id| reg.by_id.remove(&id))
                .collect()
        };
        self.cleanup_ended_sessions(revoked, true, reason).await;
    }

    /// Disconnect one user's Sonos Cloud account: immediately revoke all
    /// active Cloud sessions (unsubscribing while the token still exists),
    /// then delete the sealed link.
    pub async fn disconnect_cloud(&self, user_id: &str) -> Result<(), SpeakerError> {
        self.revoke_user_transport(user_id, SpeakerTransportKind::SonosCloud, "disconnected")
            .await;
        self.cloud
            .remove_connection(user_id)
            .await
            .map_err(SpeakerError::Internal)?;
        self.cloud.clear_pending_for_user(user_id);
        Ok(())
    }

    /// Called by `Effect::SonosSettingsChanged`: immediately revoke sessions
    /// for any transport that was disabled or restricted to admins/curators.
    pub async fn on_settings_changed(&self) {
        self.local.invalidate_cache().await;
        self.cloud.invalidate_cache();
        self.cloud.on_settings_changed();
        let cfg = self.sonos_settings();
        let revoked: Vec<ActiveSession> = {
            let mut reg = self.sessions.write().await;
            let drop_ids: Vec<String> = reg
                .by_id
                .values()
                .filter(|s| match s.binding.transport {
                    SpeakerTransportKind::SonosLan => {
                        !cfg.local_ready() || (cfg.local_admin_only && !s.user.is_curator)
                    }
                    SpeakerTransportKind::SonosCloud => !cfg.cloud_ready(),
                })
                .map(|s| s.session_id.clone())
                .collect();
            drop_ids
                .into_iter()
                .filter_map(|id| reg.by_id.remove(&id))
                .collect()
        };
        self.cleanup_ended_sessions(revoked, true, "disabled").await;
    }

    /// Immediately revoke one session by id (e.g. live role check on `/sonos/s/*`).
    pub async fn revoke_session(&self, session_id: &str, reason: &str) {
        let removed = {
            let mut reg = self.sessions.write().await;
            reg.by_id.remove(session_id)
        };
        if let Some(session) = removed {
            self.cleanup_ended_sessions(vec![session], true, reason)
                .await;
        }
    }

    /// Immediately revoke all active speaker sessions belonging to `user_id`.
    pub async fn revoke_user(&self, user_id: &str) {
        let revoked: Vec<ActiveSession> = {
            let mut reg = self.sessions.write().await;
            let drop_ids: Vec<String> = reg
                .by_id
                .values()
                .filter(|s| s.user.user_id == user_id)
                .map(|s| s.session_id.clone())
                .collect();
            drop_ids
                .into_iter()
                .filter_map(|id| reg.by_id.remove(&id))
                .collect()
        };
        self.cleanup_ended_sessions(revoked, true, "revoked").await;
    }

    /// Sweep expired sessions based on idle/lifetime TTLs.
    pub async fn sweep_expired(&self) {
        let now_ms = self.clock.now_ms();
        let expired: Vec<ActiveSession> = {
            let mut reg = self.sessions.write().await;
            let drop_ids: Vec<String> = reg
                .by_id
                .values()
                .filter(|s| s.is_expired(now_ms))
                .map(|s| s.session_id.clone())
                .collect();
            drop_ids
                .into_iter()
                .filter_map(|id| reg.by_id.remove(&id))
                .collect()
        };
        self.cleanup_ended_sessions(expired, false, "expired").await;
    }

    pub(crate) async fn cleanup_ended_sessions(
        &self,
        sessions: Vec<ActiveSession>,
        stop_speaker: bool,
        reason: &str,
    ) {
        for session in sessions {
            session.cancel.cancel();
            if !session.released {
                self.playback.clear_presence(&session.user.user_id);
            }
            let handle = session.handle();
            self.teardown_binding(&handle, &session.binding, stop_speaker)
                .await;
            if !session.released {
                self.emit_end(&session, reason);
            }
        }
    }

    pub(crate) fn emit_end(&self, session: &ActiveSession, reason: &str) {
        self.events.notify(
            &session.user.user_id,
            UserNotice::SonosEnd(SonosEnd {
                session_id: session.session_id.clone(),
                room_id: session.binding.room_id.clone(),
                reason: reason.to_owned(),
            }),
        );
    }
}

/// Recompute `converted`, `target_rate`, and `target_bits` when a group's
/// maximum bit-depth ceiling changes (e.g. joining or leaving an S1 speaker).
pub(super) fn recompute_track_for_ceiling(track: &mut SpeakerTrack, max_bits: u8) {
    let converted = sonos_needs_conversion(
        &track.codec,
        track.sample_rate,
        track.bit_depth,
        track.channels,
        max_bits,
    );
    let target = Target::up_to_48k(
        track.sample_rate,
        track.bit_depth,
        is_lossless_codec(&track.codec),
        max_bits,
    );
    let (target_rate, target_bits) = if converted {
        (target.sample_rate, target.bit_depth)
    } else {
        (
            track.sample_rate.unwrap_or(44_100).clamp(8_000, 48_000) as u32,
            track.bit_depth.unwrap_or(16).clamp(8, 24) as u8,
        )
    };
    track.converted = converted;
    track.target_rate = target_rate;
    track.target_bits = target_bits;
}
