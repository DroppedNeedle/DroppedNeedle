//! Sonos Cloud Control transport (`CloudSonosTransport`).
//!
//! Implements [`SpeakerTransport`] over the Sonos Control API and Cloud Queue
//! v2.3:
//! - Per-user OAuth tokens sealed in `user_connections` (`service = 'sonos'`)
//!   with `platform.crypto`, refreshed through a per-user singleflight lane.
//! - Short-TTL (8 s) singleflight cache on household/group listing.
//! - Explicit subscribe/unsubscribe calls on session start/end.
//! - No background polling: webhooks push playback/volume changes and the
//!   speakers fetch queue state and audio directly from `/sonos/q/*`.
//!
//! All outbound calls go through `droppedneedle_providers::sonos` on the
//! `sonos` rate row at `RequestPriority::UserInitiated`.

pub mod cloud_queue;
pub mod oauth;
pub(crate) mod rollback;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension as _;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq as _;
use tokio::sync::{Mutex as AsyncMutex, watch};

use droppedneedle_auth::sqlite::UserConnections;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::runtime_config::secret_sections::SonosSettings;
use droppedneedle_kernel::runtime_config::{Crypto, Live};
use droppedneedle_providers::ProviderError;
use droppedneedle_providers::sonos::models::PlaybackState;
use droppedneedle_providers::sonos::{
    APP_ID, AppKey, LoadCloudQueue, SonosClient, SubscriptionKind, TokenGrant, Transport, gone,
    refused_for_now,
};

use super::media_routes::sign_item_token;
use super::transport::{
    BoxFuture, RoomGeneration, RoomMember, SessionHandle, SpeakerError, SpeakerRoom,
    SpeakerTransport, SpeakerTransportKind, TransportBinding, TransportCommand, UserContext,
};

/// The `user_connections.service` tag for Sonos Cloud OAuth links.
pub const SERVICE: &str = "sonos";

/// TTL for cached Cloud room lists.
const ROOM_CACHE_TTL: Duration = Duration::from_secs(8);

/// A token this near its end is refreshed before use.
const REFRESH_MARGIN_MS: i64 = 5 * 60 * 1000;

/// Most pending OAuth sign-ins held at once.
pub const MAX_PENDING_STATES: usize = 256;

/// How long a started Sonos sign-in stays valid.
pub const STATE_TTL_MS: i64 = 10 * 60 * 1000;

/// Most cached per-user room lists held at once.
const MAX_CACHED_USERS: usize = 128;

/// Maximum refresh singleflight lanes kept in memory.
const MAX_REFRESH_LANES: usize = 256;

/// One sealed Sonos Cloud login. Debug is hand-written: tokens never appear.
#[derive(Clone, Serialize, Deserialize)]
pub struct LoginDocument {
    /// OAuth access token.
    pub access_token: String,
    /// OAuth refresh token (rotates on refresh).
    pub refresh_token: String,
    /// Expiry as Unix seconds.
    pub expires_at_unix: i64,
}

impl std::fmt::Debug for LoginDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginDocument")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at_unix", &self.expires_at_unix)
            .finish()
    }
}

/// Which cookie slot carried a pending sign-in's browser binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieSlot {
    /// Plain cookie name.
    Plain,
    /// `__Secure-` cookie name.
    Secure,
}

impl CookieSlot {
    /// From a `Secure` mark.
    #[must_use]
    pub const fn from_secure(is_secure: bool) -> Self {
        if is_secure { Self::Secure } else { Self::Plain }
    }
}

/// One pending OAuth sign-in bound to a browser cookie.
#[derive(Clone)]
pub struct PendingSonos {
    /// Cookie slot the sign-in started under.
    pub slot: CookieSlot,
    /// OAuth state token.
    pub state: String,
    /// Browser-binding nonce kept only in the `HttpOnly` cookie.
    pub nonce: String,
    /// User who started the link.
    pub user_id: String,
    /// Exact redirect URI sent to Sonos authorize (repeated at token exchange).
    pub redirect_uri: String,
    /// Expiry as Unix milliseconds.
    pub expires_at_ms: i64,
}

type RoomOutcome = Result<Vec<SpeakerRoom>, SpeakerError>;

#[derive(Default)]
struct RoomCacheState {
    cached: HashMap<String, (Instant, Vec<SpeakerRoom>)>,
    in_flight: HashMap<String, watch::Receiver<Option<RoomOutcome>>>,
}

struct RoomLeaderGuard {
    cache: Arc<StdMutex<RoomCacheState>>,
    key: String,
    tx: Option<watch::Sender<Option<RoomOutcome>>>,
}

impl RoomLeaderGuard {
    fn complete(mut self, outcome: RoomOutcome) -> RoomOutcome {
        {
            let mut state = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Ok(ref rooms) = outcome {
                if !state.cached.contains_key(&self.key) {
                    if state.cached.len() >= MAX_CACHED_USERS {
                        state
                            .cached
                            .retain(|_, (at, _)| at.elapsed() < ROOM_CACHE_TTL);
                    }
                    if state.cached.len() >= MAX_CACHED_USERS
                        && let Some(oldest) = state
                            .cached
                            .iter()
                            .min_by_key(|(_, (at, _))| *at)
                            .map(|(key, _)| key.clone())
                    {
                        state.cached.remove(&oldest);
                    }
                }
                state
                    .cached
                    .insert(self.key.clone(), (Instant::now(), rooms.clone()));
            }
            state.in_flight.remove(&self.key);
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(outcome.clone()));
        }
        outcome
    }
}

impl Drop for RoomLeaderGuard {
    fn drop(&mut self) {
        if self.tx.is_some() {
            let mut state = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            state.in_flight.remove(&self.key);
        }
    }
}

#[derive(Default)]
struct PendingState {
    entries: HashMap<String, PendingSonos>,
}

type CloudConfigKey = (bool, String, String, String);

fn cloud_config_key(settings: &SonosSettings) -> CloudConfigKey {
    (
        settings.cloud_enabled,
        settings.client_id.clone(),
        settings.client_secret.expose().to_owned(),
        settings.speaker_address.clone(),
    )
}

/// Sonos Cloud Control driver implementing [`SpeakerTransport`].
#[derive(Clone)]
pub struct CloudSonosTransport {
    client: SonosClient,
    settings: Live<SonosSettings>,
    crypto: Arc<Crypto>,
    db: Db,
    connections: UserConnections,
    clock: Arc<dyn Clock>,
    room_cache: Arc<StdMutex<RoomCacheState>>,
    refresh_lanes: Arc<StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    pending: Arc<StdMutex<PendingState>>,
    cloud_config: Arc<StdMutex<Option<CloudConfigKey>>>,
}

impl CloudSonosTransport {
    /// Build the cloud transport over the provider client and sealed store.
    pub fn new(
        client: SonosClient,
        settings: Live<SonosSettings>,
        crypto: Arc<Crypto>,
        db: Db,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let connections = UserConnections::new(db.clone(), Arc::clone(&clock));
        let cloud_config = settings.read().map(|cfg| cloud_config_key(&cfg));
        Self {
            client,
            settings,
            crypto,
            db,
            connections,
            clock,
            room_cache: Arc::new(StdMutex::new(RoomCacheState::default())),
            refresh_lanes: Arc::new(StdMutex::new(HashMap::new())),
            pending: Arc::new(StdMutex::new(PendingState::default())),
            cloud_config: Arc::new(StdMutex::new(cloud_config)),
        }
    }

    /// Access the provider client (used by OAuth token exchange).
    #[must_use]
    pub fn client(&self) -> &SonosClient {
        &self.client
    }

    /// Access the platform clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Access the sealed token store's platform crypto.
    #[must_use]
    pub fn crypto(&self) -> &Arc<Crypto> {
        &self.crypto
    }

    /// Drop cached Cloud room lists (called after settings changes).
    pub fn invalidate_cache(&self) {
        let mut state = self.room_cache.lock().unwrap_or_else(|p| p.into_inner());
        state.cached.clear();
    }

    fn invalidate_user_cache(&self, user_id: &str) {
        let mut state = self.room_cache.lock().unwrap_or_else(|p| p.into_inner());
        state.cached.remove(user_id);
    }

    /// Clear pending OAuth sign-ins only when Cloud settings, credentials, or
    /// speaker address changed; local-only LAN saves leave in-progress links alone.
    pub fn on_settings_changed(&self) {
        let current = self.settings.read().map(|cfg| cloud_config_key(&cfg));
        let mut seen = self.cloud_config.lock().unwrap_or_else(|p| p.into_inner());
        if *seen != current {
            self.clear_pending();
            *seen = current;
        }
    }

    fn refresh_lane(&self, user_id: &str) -> Arc<AsyncMutex<()>> {
        let mut lanes = self.refresh_lanes.lock().unwrap_or_else(|p| p.into_inner());
        if lanes.len() >= MAX_REFRESH_LANES && !lanes.contains_key(user_id) {
            lanes.retain(|_, lane| Arc::strong_count(lane) > 1);
        }
        Arc::clone(
            lanes
                .entry(user_id.to_owned())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    /// Seal one login document with the instance key.
    fn seal(&self, login: &LoginDocument) -> Result<String, SpeakerError> {
        let plain = serde_json::to_string(login)
            .map_err(|error| SpeakerError::Internal(format!("sonos link encode: {error}")))?;
        self.crypto
            .encrypt(&plain)
            .map_err(|error| SpeakerError::Internal(format!("sonos link seal: {error}")))
    }

    /// Read and decrypt one user's sealed link. Lost-key or damaged rows read
    /// as `None` (unlinked).
    async fn login_row(&self, user_id: &str) -> Result<Option<LoginDocument>, SpeakerError> {
        let user = user_id.to_owned();
        let sealed: Option<String> = self
            .db
            .read("compat.sonos.link", move |conn| {
                conn.query_row(crate::sql::SONOS_LINK.text(), [user], |row| row.get(0))
                    .optional()
                    .map_err(DbError::from)
            })
            .await
            .map_err(|error| SpeakerError::Internal(error.to_string()))?;
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let plain = match self.crypto.decrypt(&sealed) {
            Ok(plain) => plain,
            Err(error) => {
                tracing::warn!(%error, "sonos link does not open; treating as unlinked");
                return Ok(None);
            }
        };
        match serde_json::from_str::<LoginDocument>(&plain) {
            Ok(doc) => Ok(Some(doc)),
            Err(error) => {
                tracing::warn!(%error, "sonos link does not decode; treating as unlinked");
                Ok(None)
            }
        }
    }

    /// Whether `user_id` has a usable Sonos link.
    pub async fn cloud_linked(&self, user_id: &str) -> bool {
        match self.login_row(user_id).await {
            Ok(Some(login)) => !login.refresh_token.is_empty(),
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(%error, "sonos link read failed");
                false
            }
        }
    }

    /// Store a fresh OAuth link sealed with the instance key.
    pub async fn save_connection(&self, user_id: &str, grant: TokenGrant) -> Result<(), String> {
        let login = LoginDocument {
            access_token: grant.access_token,
            refresh_token: grant.refresh_token.unwrap_or_default(),
            expires_at_unix: self
                .clock
                .now_unix()
                .saturating_add(grant.expires_in_secs.max(0)),
        };
        let sealed = self.seal(&login).map_err(|error| error.to_string())?;
        let lane = self.refresh_lane(user_id);
        let _turn = lane.lock().await;
        let result = self
            .connections
            .save_enabled(user_id, SERVICE, &sealed)
            .await
            .map_err(|error| error.to_string());
        if result.is_ok() {
            self.invalidate_user_cache(user_id);
        }
        result
    }

    /// Delete one user's link (OAuth disconnect). Waits for any in-flight
    /// refresh so a rotation cannot resurrect the row.
    pub async fn remove_connection(&self, user_id: &str) -> Result<bool, String> {
        let lane = self.refresh_lane(user_id);
        let _turn = lane.lock().await;
        let result = self
            .connections
            .delete(user_id, SERVICE)
            .await
            .map_err(|error| error.to_string());
        if result.is_ok() {
            self.invalidate_user_cache(user_id);
        }
        result
    }

    /// Store one pending browser-bound OAuth sign-in, sweeping expired ones.
    pub fn store_pending(&self, pending: PendingSonos) -> Result<(), SpeakerError> {
        let now = self.clock.now_ms();
        let mut state = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        state.entries.retain(|_, entry| entry.expires_at_ms > now);
        if state.entries.len() >= MAX_PENDING_STATES {
            return Err(SpeakerError::Capacity(
                "too many Sonos sign-ins are in progress; try again shortly".to_owned(),
            ));
        }
        state.entries.insert(pending.state.clone(), pending);
        Ok(())
    }

    /// Consume a pending sign-in once, checking state, cookie slot, nonce
    /// (constant time) and expiry.
    pub fn consume_pending(
        &self,
        state: &str,
        slot: CookieSlot,
        nonce: &str,
    ) -> Option<PendingSonos> {
        let now = self.clock.now_ms();
        let mut entries = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        let pending = entries.entries.remove(state)?;
        entries.entries.retain(|_, entry| entry.expires_at_ms > now);
        if pending.expires_at_ms <= now || pending.slot != slot {
            return None;
        }
        let nonce_matches = pending.nonce.len() == nonce.len()
            && bool::from(pending.nonce.as_bytes().ct_eq(nonce.as_bytes()));
        let state_matches = pending.state.len() == state.len()
            && bool::from(pending.state.as_bytes().ct_eq(state.as_bytes()));
        (nonce_matches && state_matches).then_some(pending)
    }

    /// Clear all pending OAuth sign-ins (e.g. when Cloud settings change).
    pub fn clear_pending(&self) {
        let mut state = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        state.entries.clear();
    }

    /// Drop pending OAuth sign-ins started by one user (on disconnect).
    pub fn clear_pending_for_user(&self, user_id: &str) {
        let mut state = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        state.entries.retain(|_, entry| entry.user_id != user_id);
    }

    /// A working access token for `user_id`, refreshed through a per-user
    /// singleflight lane so concurrent callers never invalidate a rotating
    /// refresh token.
    async fn token(&self, user_id: &str, refused: Option<&str>) -> Result<String, SpeakerError> {
        let lane = self.refresh_lane(user_id);
        let _turn = lane.lock().await;
        let Some(login) = self.login_row(user_id).await? else {
            return Err(SpeakerError::NotLinked(
                "Connect your Sonos account in Profile > Linked accounts.".to_owned(),
            ));
        };
        if login.refresh_token.is_empty() {
            return Err(SpeakerError::NotLinked(
                "Sonos no longer accepts this account link. Connect Sonos again in Profile > Linked accounts.".to_owned(),
            ));
        }
        let now_ms = self.clock.now_ms();
        let fresh = login
            .expires_at_unix
            .saturating_mul(1000)
            .saturating_sub(now_ms)
            > REFRESH_MARGIN_MS;
        if fresh && refused != Some(login.access_token.as_str()) {
            return Ok(login.access_token);
        }
        let cfg = self
            .settings
            .read()
            .filter(|settings| settings.cloud_ready())
            .ok_or(SpeakerError::Disabled)?;
        let key = AppKey {
            id: &cfg.client_id,
            secret: cfg.client_secret.expose(),
        };
        let (next, outcome) = match self.client.refresh(key, &login.refresh_token).await {
            Ok(grant) => {
                let doc = LoginDocument {
                    access_token: grant.access_token,
                    refresh_token: grant
                        .refresh_token
                        .unwrap_or_else(|| login.refresh_token.clone()),
                    expires_at_unix: self
                        .clock
                        .now_unix()
                        .saturating_add(grant.expires_in_secs.max(0)),
                };
                let token = doc.access_token.clone();
                (doc, Ok(token))
            }
            Err(ProviderError::Unauthorized { .. }) => {
                tracing::info!("sonos refresh token refused; account must reconnect");
                let gone = LoginDocument {
                    access_token: String::new(),
                    refresh_token: String::new(),
                    expires_at_unix: 0,
                };
                (
                    gone,
                    Err(SpeakerError::NotLinked(
                        "Sonos no longer accepts this account link. Connect Sonos again in Profile > Linked accounts.".to_owned(),
                    )),
                )
            }
            Err(error) => {
                tracing::warn!(%error, "sonos token refresh failed");
                return Err(map_provider_error(error));
            }
        };
        let sealed = self.seal(&next)?;
        self.connections
            .replace_if_present(user_id, SERVICE, &sealed)
            .await
            .map_err(|error| SpeakerError::Internal(error.to_string()))?;
        outcome
    }

    /// Run `call` with `user_id`'s token, once more with a refreshed token
    /// when Sonos answers 401.
    async fn with_token<T, F, Fut>(&self, user_id: &str, call: F) -> Result<T, SpeakerError>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Result<T, ProviderError>>,
    {
        let token = self.token(user_id, None).await?;
        match call(token.clone()).await {
            Err(ProviderError::Unauthorized { .. }) => {
                let token = self.token(user_id, Some(&token)).await?;
                call(token).await.map_err(map_provider_error)
            }
            answer => answer.map_err(map_provider_error),
        }
    }

    /// Run `call` with `user_id`'s token, once more with a refreshed token
    /// when Sonos answers 401, returning the token that succeeded too.
    async fn with_token_used<T, F, Fut>(
        &self,
        user_id: &str,
        call: F,
    ) -> Result<(T, String), SpeakerError>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Result<T, ProviderError>>,
    {
        let token = self.token(user_id, None).await?;
        match call(token.clone()).await {
            Err(ProviderError::Unauthorized { .. }) => {
                let token = self.token(user_id, Some(&token)).await?;
                call(token.clone())
                    .await
                    .map(|value| (value, token))
                    .map_err(map_provider_error)
            }
            answer => answer
                .map(|value| (value, token))
                .map_err(map_provider_error),
        }
    }

    async fn fetch_rooms(&self, user_id: &str) -> RoomOutcome {
        if !self
            .settings
            .read()
            .is_some_and(|settings| settings.cloud_ready())
        {
            return Ok(Vec::new());
        }
        if !self.cloud_linked(user_id).await {
            return Ok(Vec::new());
        }
        let client = self.client.clone();
        let households = self
            .with_token(user_id, move |token| {
                let client = client.clone();
                async move { client.households(&token).await }
            })
            .await?;
        let mut rooms = Vec::new();
        for household in households {
            let client = self.client.clone();
            let household_id = household.id.clone();
            let groups = self
                .with_token(user_id, move |token| {
                    let client = client.clone();
                    let household_id = household_id.clone();
                    async move { client.groups(&token, &household_id).await }
                })
                .await?;
            for group in groups {
                rooms.push(cloud_room(&household.id, group));
            }
        }
        Ok(rooms)
    }

    /// The queue version name shared across Cloud Queue v2.3 responses and
    /// `loadCloudQueue`.
    #[must_use]
    pub fn queue_version_name(session_id: &str, version: u64) -> String {
        let prefix = session_id.get(..12).unwrap_or(session_id);
        format!("{prefix}-{version}")
    }

    /// Queue bearer token bound to a session secret (also accepted as `?t=`).
    #[must_use]
    pub fn queue_token(session_id: &str, secret: &[u8; 32]) -> String {
        sign_item_token(secret, session_id, "queue", "queue")
    }

    /// Speaker-reachable base URL from Cloud settings (`speaker_address`).
    pub fn speaker_base_url(&self, base_path: &str) -> Result<String, SpeakerError> {
        let cfg = self
            .settings
            .read()
            .filter(|settings| settings.cloud_ready())
            .ok_or(SpeakerError::Disabled)?;
        let origin = cfg.speaker_address.trim().trim_end_matches('/');
        let base_path = base_path.trim_end_matches('/');
        Ok(format!("{origin}{base_path}"))
    }
}

fn cloud_room(
    household: &str,
    group: droppedneedle_providers::sonos::models::Group,
) -> SpeakerRoom {
    let mut members: Vec<RoomMember> = group
        .player_ids
        .iter()
        .map(|player| RoomMember {
            id: player.clone(),
            name: player.clone(),
            ip: None,
            generation: RoomGeneration::S2,
            is_coordinator: *player == group.coordinator_id,
        })
        .collect();
    if members.is_empty() && !group.coordinator_id.is_empty() {
        members.push(RoomMember {
            id: group.coordinator_id.clone(),
            name: group.name.clone(),
            ip: None,
            generation: RoomGeneration::S2,
            is_coordinator: true,
        });
    }
    SpeakerRoom {
        id: format!("cloud:{household}:{}", group.id),
        transport: SpeakerTransportKind::SonosCloud,
        name: group.name,
        coordinator_id: group.id,
        coordinator_ip: None,
        members,
        playing: group.playback_state == PlaybackState::Playing,
        can_group: false,
        generation: Some("S2".to_owned()),
        max_bit_depth: 24,
    }
}

fn map_provider_error(error: ProviderError) -> SpeakerError {
    if refused_for_now(&error) {
        return SpeakerError::InvalidInput(
            "The Sonos speaker cannot do that right now.".to_owned(),
        );
    }
    if gone(&error) {
        return SpeakerError::NotFound("That Sonos room or session is gone.".to_owned());
    }
    match error {
        ProviderError::Unauthorized { .. } => SpeakerError::NotLinked(
            "Sonos no longer accepts this account link. Connect Sonos again in Profile > Linked accounts.".to_owned(),
        ),
        other => {
            tracing::warn!(%other, "sonos cloud request failed");
            SpeakerError::Unreachable("Sonos Cloud did not answer.".to_owned())
        }
    }
}

impl SpeakerTransport for CloudSonosTransport {
    fn kind(&self) -> SpeakerTransportKind {
        SpeakerTransportKind::SonosCloud
    }

    fn list_rooms(
        &self,
        user: &UserContext,
        bypass_cache: bool,
    ) -> BoxFuture<'_, Result<Vec<SpeakerRoom>, SpeakerError>> {
        let key = user.user_id.clone();
        Box::pin(async move {
            if !self
                .settings
                .read()
                .is_some_and(|settings| settings.cloud_ready())
            {
                return Ok(Vec::new());
            }
            loop {
                let (leader, wait_rx) = {
                    let mut state = self.room_cache.lock().unwrap_or_else(|p| p.into_inner());
                    if !bypass_cache
                        && let Some((at, cached)) = state.cached.get(&key)
                        && at.elapsed() < ROOM_CACHE_TTL
                    {
                        return Ok(cached.clone());
                    }
                    if !bypass_cache && let Some(rx) = state.in_flight.get(&key) {
                        (None, Some(rx.clone()))
                    } else {
                        let (tx, rx) = watch::channel(None);
                        state.in_flight.insert(key.clone(), rx);
                        (
                            Some(RoomLeaderGuard {
                                cache: Arc::clone(&self.room_cache),
                                key: key.clone(),
                                tx: Some(tx),
                            }),
                            None,
                        )
                    }
                };
                if let Some(mut rx) = wait_rx {
                    loop {
                        if let Some(outcome) = rx.borrow_and_update().clone() {
                            return outcome;
                        }
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                    continue;
                }
                if let Some(guard) = leader {
                    let outcome = self.fetch_rooms(&key).await;
                    return guard.complete(outcome);
                }
            }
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
            if !self
                .settings
                .read()
                .is_some_and(|settings| settings.cloud_ready())
            {
                return Err(SpeakerError::Disabled);
            }
            if session.cancel.is_cancelled() {
                return Err(SpeakerError::Disabled);
            }
            let Some(start_track) = session.tracks.get(start_idx) else {
                return Err(SpeakerError::InvalidInput(
                    "the starting track is not in the queue".to_owned(),
                ));
            };
            let user_id = session.user.user_id.clone();
            let group_id = room.coordinator_id.clone();
            let app_context = session.session_id.clone();
            let client = self.client.clone();
            let (created, access_token) = self
                .with_token_used(&user_id, move |token| {
                    let client = client.clone();
                    let group_id = group_id.clone();
                    let app_context = app_context.clone();
                    async move {
                        client
                            .create_session(&token, &group_id, APP_ID, &app_context)
                            .await
                    }
                })
                .await?;
            let playback_session = created.session_id;
            let slot = &session.cloud_rollback;
            if !self
                .record_created_session(
                    &session,
                    &room.id,
                    &room.coordinator_id,
                    &playback_session,
                    &access_token,
                    slot,
                )
                .await
            {
                return Err(SpeakerError::Disabled);
            }
            let rollback_room = room.id.clone();
            let rollback_group = room.coordinator_id.clone();
            let session_base_url = session.base_url.clone();
            let started: Result<TransportBinding, SpeakerError> = async {
                if session.cancel.is_cancelled() {
                    return Err(SpeakerError::Disabled);
                }
                let base = session.base_url.trim_end_matches('/');
                let queue_token = Self::queue_token(&session.session_id, &session.session_secret);
                let load = LoadCloudQueue {
                    queue_base_url: format!("{base}/sonos/q/{}/v2.3/", session.session_id),
                    http_authorization: format!("Bearer {queue_token}"),
                    use_http_authorization_for_media: true,
                    item_id: start_track.item_id.clone(),
                    queue_version: Self::queue_version_name(
                        &session.session_id,
                        session.queue_version,
                    ),
                    position_millis: i64::try_from(pos_ms).unwrap_or(i64::MAX),
                    play_on_completion: play,
                };
                self.client
                    .load_cloud_queue(&access_token, &playback_session, &load)
                    .await
                    .map_err(map_provider_error)?;
                if session.cancel.is_cancelled() {
                    return Err(SpeakerError::Disabled);
                }
                let group_for_sub = room.coordinator_id.clone();
                let ps_for_sub = playback_session.clone();
                let (a, b, c, d) = tokio::join!(
                    self.subscribe_recorded(
                        &access_token,
                        SubscriptionKind::Playback,
                        &group_for_sub,
                        &ps_for_sub,
                        slot,
                    ),
                    self.subscribe_recorded(
                        &access_token,
                        SubscriptionKind::GroupVolume,
                        &group_for_sub,
                        &ps_for_sub,
                        slot,
                    ),
                    self.subscribe_recorded(
                        &access_token,
                        SubscriptionKind::PlaybackMetadata,
                        &group_for_sub,
                        &ps_for_sub,
                        slot,
                    ),
                    self.subscribe_recorded(
                        &access_token,
                        SubscriptionKind::PlaybackSession,
                        &group_for_sub,
                        &ps_for_sub,
                        slot,
                    ),
                );
                let mut late = Vec::new();
                let mut first_error = None;
                for (kind, result) in [
                    (SubscriptionKind::Playback, a),
                    (SubscriptionKind::GroupVolume, b),
                    (SubscriptionKind::PlaybackMetadata, c),
                    (SubscriptionKind::PlaybackSession, d),
                ] {
                    match result {
                        Ok(true) => {}
                        Ok(false) => late.push(kind),
                        Err(error) => {
                            tracing::warn!(%error, "sonos cloud subscription failed");
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
                if !late.is_empty() {
                    self.undo_late_subscriptions(
                        &session,
                        &access_token,
                        &group_for_sub,
                        &rollback_room,
                        &ps_for_sub,
                        &late,
                    )
                    .await;
                }
                if let Some(error) = first_error {
                    return Err(error);
                }
                if session.cancel.is_cancelled() {
                    return Err(SpeakerError::Disabled);
                }
                let member_ids = room
                    .members
                    .iter()
                    .map(|member| member.id.clone())
                    .collect();
                Ok(TransportBinding {
                    transport: SpeakerTransportKind::SonosCloud,
                    room_id: room.id,
                    room_name: room.name,
                    coordinator_id: room.coordinator_id,
                    coordinator_ip: None,
                    max_bit_depth: 24,
                    base_url: session_base_url,
                    member_ids,
                    remote_session_id: Some(playback_session.clone()),
                })
            }
            .await;
            match started {
                Ok(binding) => Ok(binding),
                Err(error) => {
                    self.rollback_slot(&session, &rollback_room, &rollback_group, slot)
                        .await;
                    Err(error)
                }
            }
        })
    }

    fn send_command(
        &self,
        session: &SessionHandle,
        binding: &TransportBinding,
        cmd: TransportCommand,
    ) -> BoxFuture<'_, Result<(), SpeakerError>> {
        let session = session.clone();
        let binding = binding.clone();
        Box::pin(async move {
            let Some(playback_session) = binding.remote_session_id.clone() else {
                return Err(SpeakerError::NotFound(
                    "this Sonos Cloud session has no active playback session".to_owned(),
                ));
            };
            let user_id = session.user.user_id.clone();
            let group_id = binding.coordinator_id.clone();
            let client = self.client.clone();
            match cmd {
                TransportCommand::Play => {
                    self.with_token(&user_id, move |token| {
                        let client = client.clone();
                        let group = group_id.clone();
                        async move { client.transport(&token, &group, Transport::Play).await }
                    })
                    .await
                }
                TransportCommand::Pause => {
                    self.with_token(&user_id, move |token| {
                        let client = client.clone();
                        let group = group_id.clone();
                        async move { client.transport(&token, &group, Transport::Pause).await }
                    })
                    .await
                }
                TransportCommand::Next => {
                    let next = session.current_index.saturating_add(1);
                    let Some(track) = session.tracks.get(next) else {
                        return Err(SpeakerError::InvalidInput(
                            "that was the last track in the queue".to_owned(),
                        ));
                    };
                    let item_id = track.item_id.clone();
                    self.with_token(&user_id, move |token| {
                        let client = client.clone();
                        let ps = playback_session.clone();
                        let item = item_id.clone();
                        async move { client.skip_to_item(&token, &ps, &item, 0, true).await }
                    })
                    .await
                }
                TransportCommand::Previous => {
                    let back = session.position_ms < 5_000
                        && session.current_index > 0
                        && session.current_index - 1 < session.tracks.len();
                    let index = if back {
                        session.current_index - 1
                    } else {
                        session.current_index
                    };
                    let Some(track) = session.tracks.get(index) else {
                        return Err(SpeakerError::InvalidInput(
                            "no track is loaded in the queue".to_owned(),
                        ));
                    };
                    let item_id = track.item_id.clone();
                    self.with_token(&user_id, move |token| {
                        let client = client.clone();
                        let ps = playback_session.clone();
                        let item = item_id.clone();
                        async move { client.skip_to_item(&token, &ps, &item, 0, true).await }
                    })
                    .await
                }
                TransportCommand::Seek { position_ms } => {
                    let Some(track) = session.tracks.get(session.current_index) else {
                        return Err(SpeakerError::InvalidInput(
                            "no track is loaded in the queue".to_owned(),
                        ));
                    };
                    let item_id = track.item_id.clone();
                    let position = i64::try_from(position_ms).unwrap_or(i64::MAX);
                    self.with_token(&user_id, move |token| {
                        let client = client.clone();
                        let ps = playback_session.clone();
                        let item = item_id.clone();
                        async move { client.seek(&token, &ps, &item, position).await }
                    })
                    .await
                }
                TransportCommand::Jump { track_index } => {
                    let Some(track) = session.tracks.get(track_index) else {
                        return Err(SpeakerError::InvalidInput(
                            "track index out of queue bounds".to_owned(),
                        ));
                    };
                    let item_id = track.item_id.clone();
                    self.with_token(&user_id, move |token| {
                        let client = client.clone();
                        let ps = playback_session.clone();
                        let item = item_id.clone();
                        async move { client.skip_to_item(&token, &ps, &item, 0, true).await }
                    })
                    .await
                }
                TransportCommand::SetVolume { volume } => {
                    self.with_token(&user_id, move |token| {
                        let client = client.clone();
                        let group = group_id.clone();
                        async move { client.set_volume(&token, &group, volume).await }
                    })
                    .await
                }
                TransportCommand::SetMute { muted } => {
                    self.with_token(&user_id, move |token| {
                        let client = client.clone();
                        let group = group_id.clone();
                        async move { client.set_mute(&token, &group, muted).await }
                    })
                    .await
                }
            }
        })
    }

    fn sync_queue(
        &self,
        session: &SessionHandle,
        binding: &TransportBinding,
        _current_index: usize,
    ) -> BoxFuture<'_, Result<(), SpeakerError>> {
        let session = session.clone();
        let binding = binding.clone();
        Box::pin(async move {
            let Some(playback_session) = binding.remote_session_id.clone() else {
                return Ok(());
            };
            let user_id = session.user.user_id.clone();
            let client = self.client.clone();
            self.with_token(&user_id, move |token| {
                let client = client.clone();
                let ps = playback_session.clone();
                async move { client.refresh_cloud_queue(&token, &ps).await }
            })
            .await
        })
    }

    fn set_group_members(
        &self,
        _user: &UserContext,
        _session: &SessionHandle,
        _coordinator_id: &str,
        _member_ids: &[String],
    ) -> BoxFuture<'_, Result<Vec<String>, SpeakerError>> {
        Box::pin(async move {
            Err(SpeakerError::InvalidInput(
                "Room grouping is available for local network Sonos speakers only.".to_owned(),
            ))
        })
    }

    fn teardown(
        &self,
        session: &SessionHandle,
        binding: &TransportBinding,
        stop_speaker: bool,
    ) -> BoxFuture<'_, Result<(), SpeakerError>> {
        let session = session.clone();
        let binding = binding.clone();
        Box::pin(async move {
            self.teardown_with_link(&session.user.user_id, &binding, stop_speaker, false)
                .await;
            Ok(())
        })
    }
}
