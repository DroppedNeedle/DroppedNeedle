//! Sonos Cloud start rollback and session teardown.
//!
//! A failed, cancelled, or dropped start must undo the remote playback
//! session with the access token that created it, even after the account
//! link is removed or Cloud is disabled. Teardown also avoids deleting
//! group-scoped subscriptions or pausing a room that a newer Cloud session
//! now owns.

use std::sync::{Arc, Mutex as StdMutex, Weak};

use droppedneedle_providers::sonos::{SubscriptionKind, Transport};
use tokio::sync::RwLock;

use super::super::SessionRegistry;
use super::super::transport::{
    SessionHandle, SpeakerError, SpeakerTransportKind, TransportBinding,
};
use super::CloudSonosTransport;

/// Which Cloud event subscriptions were created for a playback session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CloudSubscriptions {
    /// Group playback subscription.
    pub(crate) playback: bool,
    /// Group volume subscription.
    pub(crate) group_volume: bool,
    /// Group metadata subscription.
    pub(crate) playback_metadata: bool,
    /// Playback session subscription.
    pub(crate) playback_session: bool,
}

impl CloudSubscriptions {
    fn mark(&mut self, kind: SubscriptionKind) {
        match kind {
            SubscriptionKind::Playback => self.playback = true,
            SubscriptionKind::GroupVolume => self.group_volume = true,
            SubscriptionKind::PlaybackMetadata => self.playback_metadata = true,
            SubscriptionKind::PlaybackSession => self.playback_session = true,
        }
    }
}

/// Remote Cloud session state needed to roll a failed or cancelled start back.
#[derive(Clone)]
pub(crate) struct CloudRollbackState {
    /// Cloud playback session id returned by `create_session`.
    pub(crate) remote_session_id: String,
    /// Access token used to create the session.
    pub(crate) access_token: String,
    /// Cloud group id the session was created on.
    pub(crate) group_id: String,
    /// Subscriptions that succeeded so far.
    pub(crate) subscriptions: CloudSubscriptions,
}

#[derive(Default)]
struct RollbackSlotInner {
    claimed: bool,
    state: Option<CloudRollbackState>,
}

/// Shared rollback slot between `load_and_play`, the pending registry
/// session, and `PendingSessionGuard`.
#[derive(Clone, Default)]
pub(crate) struct CloudRollbackSlot {
    inner: Arc<StdMutex<RollbackSlotInner>>,
}

impl CloudRollbackSlot {
    /// Create an empty rollback slot.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Record the created remote playback session and the access token that
    /// created it. Returns `false` when rollback already claimed the slot.
    #[must_use]
    pub(crate) fn record_session(
        &self,
        remote_session_id: String,
        access_token: String,
        group_id: String,
    ) -> bool {
        let mut slot = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if slot.claimed {
            return false;
        }
        slot.state = Some(CloudRollbackState {
            remote_session_id,
            access_token,
            group_id,
            subscriptions: CloudSubscriptions::default(),
        });
        true
    }

    /// Record one successfully created subscription. Returns `false` when
    /// rollback already claimed the slot.
    #[must_use]
    pub(crate) fn record_subscription(&self, kind: SubscriptionKind) -> bool {
        let mut slot = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if slot.claimed {
            return false;
        }
        if let Some(state) = slot.state.as_mut() {
            state.subscriptions.mark(kind);
        }
        true
    }

    /// Claim the rollback state once so teardown and rollback never double-fire.
    #[must_use]
    pub(crate) fn claim(&self) -> Option<CloudRollbackState> {
        let mut slot = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if slot.claimed {
            return None;
        }
        slot.claimed = true;
        slot.state.take()
    }

    /// True when a remote session was recorded and not yet claimed.
    #[must_use]
    pub(crate) fn has_state(&self) -> bool {
        let slot = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        !slot.claimed && slot.state.is_some()
    }

    /// True once rollback or teardown has claimed the slot.
    #[must_use]
    pub(crate) fn is_claimed(&self) -> bool {
        let slot = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        slot.claimed
    }
}

/// True when another active or pending Cloud session now owns the room.
pub(crate) async fn has_newer_cloud_owner(
    registry: Weak<RwLock<SessionRegistry>>,
    own_session_id: &str,
    room_id: Option<&str>,
    coordinator_id: &str,
) -> bool {
    let Some(registry) = registry.upgrade() else {
        return false;
    };
    let reg = registry.read().await;
    reg.by_id.values().any(|session| {
        session.session_id != own_session_id
            && session.binding.transport == SpeakerTransportKind::SonosCloud
            && (session.binding.coordinator_id == coordinator_id
                || room_id.is_some_and(|room| session.binding.room_id == room))
    })
}

impl CloudSonosTransport {
    /// Best-effort rollback/teardown with the access token captured when the
    /// Cloud playback session was created.
    pub(crate) async fn execute_rollback(
        &self,
        state: CloudRollbackState,
        newer_owner: bool,
        stop_speaker: bool,
    ) {
        let token = state.access_token.as_str();
        let group = state.group_id.as_str();
        let session = state.remote_session_id.as_str();
        if newer_owner {
            if state.subscriptions.playback_session
                && let Err(error) = self
                    .client
                    .unsubscribe_one(token, SubscriptionKind::PlaybackSession, group, session)
                    .await
            {
                tracing::warn!(%error, "sonos cloud rollback unsubscribe failed");
            }
            return;
        }
        let client = &self.client;
        let (playback, group_volume, metadata, session_sub) = tokio::join!(
            client.unsubscribe_one(token, SubscriptionKind::Playback, group, session),
            client.unsubscribe_one(token, SubscriptionKind::GroupVolume, group, session),
            client.unsubscribe_one(token, SubscriptionKind::PlaybackMetadata, group, session),
            client.unsubscribe_one(token, SubscriptionKind::PlaybackSession, group, session),
        );
        for result in [playback, group_volume, metadata, session_sub] {
            if let Err(error) = result {
                tracing::warn!(%error, "sonos cloud rollback unsubscribe failed");
            }
        }
        if stop_speaker && let Err(error) = client.transport(token, group, Transport::Pause).await {
            tracing::warn!(%error, "sonos cloud rollback pause failed");
        }
    }

    /// Subscribe one Cloud event endpoint and record it in the rollback slot.
    /// Returns `false` when rollback already claimed the slot, so the caller
    /// can undo the late subscription with the same captured token.
    pub(crate) async fn subscribe_recorded(
        &self,
        token: &str,
        kind: SubscriptionKind,
        group: &str,
        playback_session: &str,
        slot: &CloudRollbackSlot,
    ) -> Result<bool, SpeakerError> {
        self.client
            .subscribe_one(token, kind, group, playback_session)
            .await
            .map_err(super::map_provider_error)?;
        Ok(slot.record_subscription(kind))
    }

    /// Undo subscriptions that succeeded after rollback claimed the slot,
    /// skipping group-scoped endpoints when a newer session owns the room.
    pub(crate) async fn undo_late_subscriptions(
        &self,
        session: &SessionHandle,
        token: &str,
        group: &str,
        room_id: &str,
        playback_session: &str,
        late: &[SubscriptionKind],
    ) {
        if late.is_empty() {
            return;
        }
        let newer_owner = has_newer_cloud_owner(
            session.sessions.clone(),
            &session.session_id,
            Some(room_id),
            group,
        )
        .await;
        for kind in late {
            if *kind != SubscriptionKind::PlaybackSession && newer_owner {
                continue;
            }
            if let Err(error) = self
                .client
                .unsubscribe_one(token, *kind, group, playback_session)
                .await
            {
                tracing::warn!(%error, "sonos cloud late unsubscribe failed");
            }
        }
    }

    /// Teardown for a Cloud session without a captured rollback slot (for
    /// example a seeded test session): refreshes through the user's link.
    pub(crate) async fn teardown_with_link(
        &self,
        user_id: &str,
        binding: &TransportBinding,
        stop_speaker: bool,
        newer_owner: bool,
    ) {
        let Some(playback_session) = binding.remote_session_id.clone() else {
            return;
        };
        let group_id = binding.coordinator_id.clone();
        if newer_owner {
            let client = self.client.clone();
            let group = group_id.clone();
            let ps = playback_session.clone();
            if let Err(error) = self
                .with_token(user_id, move |token| {
                    let client = client.clone();
                    let group = group.clone();
                    let ps = ps.clone();
                    async move {
                        client
                            .unsubscribe_one(&token, SubscriptionKind::PlaybackSession, &group, &ps)
                            .await
                    }
                })
                .await
            {
                tracing::warn!(%error, "sonos cloud unsubscribe failed");
            }
            return;
        }
        let client = self.client.clone();
        let group = group_id.clone();
        let ps = playback_session.clone();
        if let Err(error) = self
            .with_token(user_id, move |token| {
                let client = client.clone();
                let group = group.clone();
                let ps = ps.clone();
                async move {
                    let (a, b, c, d) = tokio::join!(
                        client.unsubscribe_one(&token, SubscriptionKind::Playback, &group, &ps),
                        client.unsubscribe_one(&token, SubscriptionKind::GroupVolume, &group, &ps),
                        client.unsubscribe_one(
                            &token,
                            SubscriptionKind::PlaybackMetadata,
                            &group,
                            &ps
                        ),
                        client.unsubscribe_one(
                            &token,
                            SubscriptionKind::PlaybackSession,
                            &group,
                            &ps
                        ),
                    );
                    a.and(b).and(c).and(d)
                }
            })
            .await
        {
            tracing::warn!(%error, "sonos cloud unsubscribe failed");
        }
        if stop_speaker {
            let client = self.client.clone();
            let group = group_id;
            if let Err(error) = self
                .with_token(user_id, move |token| {
                    let client = client.clone();
                    let group = group.clone();
                    async move { client.transport(&token, &group, Transport::Pause).await }
                })
                .await
            {
                tracing::warn!(%error, "sonos cloud pause on teardown failed");
            }
        }
    }

    /// Record the created playback session in the shared rollback slot and in
    /// the registry's pending session binding, then run rollback if the slot
    /// was already claimed by a concurrent disconnect or revoke.
    pub(crate) async fn record_created_session(
        &self,
        session: &SessionHandle,
        room_id: &str,
        group_id: &str,
        playback_session: &str,
        access_token: &str,
        slot: &CloudRollbackSlot,
    ) -> bool {
        let recorded = slot.record_session(
            playback_session.to_owned(),
            access_token.to_owned(),
            group_id.to_owned(),
        );
        if !recorded {
            let newer_owner = has_newer_cloud_owner(
                session.sessions.clone(),
                &session.session_id,
                Some(room_id),
                group_id,
            )
            .await;
            let state = CloudRollbackState {
                remote_session_id: playback_session.to_owned(),
                access_token: access_token.to_owned(),
                group_id: group_id.to_owned(),
                subscriptions: CloudSubscriptions::default(),
            };
            self.execute_rollback(state, newer_owner, true).await;
            return false;
        }
        if let Some(registry) = session.sessions.upgrade() {
            let mut reg = registry.write().await;
            if let Some(active) = reg
                .by_id
                .get_mut(&session.session_id)
                .filter(|active| active.secret == session.session_secret)
            {
                active.binding.remote_session_id = Some(playback_session.to_owned());
            }
        }
        true
    }

    /// Claim the shared slot and run rollback with the registry's newer-owner check.
    pub(crate) async fn rollback_slot(
        &self,
        session: &SessionHandle,
        room_id: &str,
        group_id: &str,
        slot: &CloudRollbackSlot,
    ) {
        let Some(state) = slot.claim() else {
            return;
        };
        let newer_owner = has_newer_cloud_owner(
            session.sessions.clone(),
            &session.session_id,
            Some(room_id),
            group_id,
        )
        .await;
        self.execute_rollback(state, newer_owner, true).await;
    }
}
