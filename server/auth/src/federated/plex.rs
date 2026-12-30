//! Unified Plex journey: one PIN start plus one poll per purpose.
//!
//! v2 ran three PIN flows through two services and three route pairs:
//! login (`/auth/plex/pin` + `/auth/plex/poll`, membership gated only
//! when a server is configured, issues a session), link
//! (`/me/connections/plex/auth/*`, machine id required, mandatory
//! membership gate, stores the link with no login side effects), and
//! settings OAuth (`/plex/auth/*`, returns the raw auth token). They all
//! minted the same PIN and the same `app.plex.tv` URL; only the poll
//! completion differed.
//!
//! This module keeps one [`PlexJourney`] with one [`PlexJourney::start`]
//! and three poll methods, one per v2 flow: login to
//! [`PlexJourney::poll_login`], link to [`PlexJourney::poll_link`],
//! settings to [`PlexJourney::poll_connect`].
//!
//! Rules that tighten v2:
//!
//! - Every PIN is bound to whoever started it. plex.tv PIN ids are
//!   sequential and v2 accepted any id on the poll, so a stranger could
//!   finish someone else's sign-in. Now the start mints a random secret,
//!   keeps only its hash with the PIN (and the starting user for link and
//!   connect), and every poll must present it. The first poll that
//!   verifies the approval consumes the record. A plex.tv read during
//!   that check that may answer next time (paced, rate limited,
//!   unreachable) keeps the record, and the poll reads as pending: plex.tv
//!   hands an approved PIN's token to every poll until the PIN expires.
//! - Login starts and completes only while the admin's Plex login switch
//!   is on and a valid Plex server URL and token are configured (v2 only
//!   hid the tab and skipped membership when no server URL was set).
//! - Every login and link verifies membership on the configured Plex server;
//!   if the server's machine id cannot be read, the sign-in fails.
//! - Connect (the settings flow) is admin only; link needs a session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::plex_http::{PlexTv, PlexTvError};
use super::users::{FederatedProfile, PROVIDER_PLEX, StoredUser, find_or_create_federated_user};
use super::{FederatedError, MediaLinks, json_string};
use crate::session::tokens::{hash_token, mint_token, secret_eq};
use crate::sqlite::{FederatedUsers, Sessions};
use crate::users::stores::BoxFuture;

/// Product token in the `app.plex.tv` URL.
pub const PRODUCT: &str = "DroppedNeedle";
/// How long a started PIN may be polled. plex.tv expires strong PINs
/// sooner; this only bounds our own records.
pub const PIN_TTL: Duration = Duration::from_secs(30 * 60);
/// Most PINs waiting at once. Starts are public, so the map is bounded:
/// when it is full of live PINs, new starts are refused until some finish
/// or expire.
pub const MAX_PENDING_PINS: usize = 10_000;

/// A freshly minted PIN awaiting authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexPin {
    /// PIN id for polling.
    pub id: i64,
    /// Short code embedded in the auth URL.
    pub code: String,
}

/// Plex account facts behind an auth token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexAccount {
    /// Plex uuid; the provider uid.
    pub uuid: String,
    /// Account email; empty when the API omits it.
    pub email: String,
    /// Account display name.
    pub display_name: String,
    /// Account avatar URL.
    pub thumb: Option<String>,
}

/// Verified profile returned by the link flow.
#[derive(Clone, PartialEq, Eq)]
pub struct PlexProfile {
    /// Plex uuid; the provider uid.
    pub uuid: String,
    /// Account email; empty when the API omits it.
    pub email: String,
    /// Account display name.
    pub display_name: String,
    /// Account avatar URL.
    pub thumb: Option<String>,
    /// The authorized account token.
    pub auth_token: String,
    /// Server-scoped token for the configured Plex server.
    pub server_access_token: String,
}

impl std::fmt::Debug for PlexProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlexProfile")
            .field("uuid", &self.uuid)
            .field("email", &self.email)
            .field("display_name", &self.display_name)
            .field("thumb", &self.thumb)
            .field("auth_token", &"[REDACTED]")
            .field("server_access_token", &"[REDACTED]")
            .finish()
    }
}

/// Reads the admin's configured Plex server's machine id. A trait because
/// it cuts a crate dependency: the media-server adapters live in the media
/// crate, above auth.
pub trait PlexServerIdentity: Send + Sync {
    /// `Ok(None)` only when no Plex server URL is saved (so link start can
    /// answer 400); a configured server that cannot be read is an error, and
    /// login and link both require a machine id.
    fn machine_id(&self) -> BoxFuture<'_, Result<Option<String>, FederatedError>>;
}

/// Poll outcome: still pending, or finished with a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlexPoll<T> {
    /// The user has not authorized the PIN yet.
    Pending,
    /// The PIN authorized; carries the purpose-specific result.
    Complete(T),
}

/// Which flow a Plex PIN serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlexPurpose {
    /// Login flow: public, requires Plex login enabled with a configured server.
    Login,
    /// Per-user connection link: needs a session and the configured server.
    Link,
    /// Settings OAuth: admin only.
    Connect,
}

/// Why a start failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlexStartDenied {
    /// Link start with no Plex server configured (the route maps this to
    /// 400 with the v2 message verbatim).
    NotConfigured,
    /// Connect start with no signed-in caller.
    Forbidden,
    /// The login would create the instance's first admin while first-admin
    /// setup still asks for the code logged at boot.
    SetupRequired,
    /// PIN creation or the server lookup failed, or login is switched off.
    StartFailed(FederatedError),
    /// [`MAX_PENDING_PINS`] sign-ins are already waiting.
    Busy,
}

/// A started PIN: what the browser gets back, once.
#[derive(Clone, PartialEq, Eq)]
pub struct PlexStart {
    /// PIN id to poll.
    pub pin_id: i64,
    /// `app.plex.tv` URL the user approves at.
    pub authorize_url: String,
    /// Proof that the poller started this PIN; sent on every poll.
    pub pin_secret: String,
}

impl std::fmt::Debug for PlexStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlexStart")
            .field("pin_id", &self.pin_id)
            .field("authorize_url", &self.authorize_url)
            .field("pin_secret", &"[REDACTED]")
            .finish()
    }
}

/// Who is polling: the PIN, its secret, and the signed-in user (link and
/// connect only).
#[derive(Clone, Copy)]
pub struct PinClaim<'a> {
    /// PIN id from the start.
    pub pin_id: i64,
    /// Secret from the start.
    pub pin_secret: &'a str,
    /// The polling user, for link and connect.
    pub user_id: Option<&'a str>,
}

impl std::fmt::Debug for PinClaim<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinClaim")
            .field("pin_id", &self.pin_id)
            .field("pin_secret", &"[REDACTED]")
            .field("user_id", &self.user_id)
            .finish()
    }
}

struct PendingPin {
    purpose: PlexPurpose,
    secret_hash: String,
    user_id: Option<String>,
    started: Instant,
}

impl std::fmt::Debug for PendingPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingPin")
            .field("purpose", &self.purpose)
            .field("secret_hash", &"[REDACTED]")
            .field("user_id", &self.user_id)
            .field("started", &self.started)
            .finish()
    }
}

/// In-memory records of started PINs. A restart drops them; the user
/// starts again.
#[derive(Debug, Clone, Default)]
struct PendingPins(Arc<Mutex<HashMap<i64, PendingPin>>>);

fn unknown_pin() -> FederatedError {
    FederatedError::Authentication("Unknown or expired Plex sign-in".to_owned())
}

impl PendingPins {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<i64, PendingPin>>, PlexStartDenied> {
        self.0.lock().map_err(|_| {
            PlexStartDenied::StartFailed(FederatedError::StoreUnavailable(
                "plex pin lock".to_owned(),
            ))
        })
    }

    /// Make room as of `now`: drop expired PINs when the map is full, and
    /// refuse when it is still full.
    fn make_room(pins: &mut HashMap<i64, PendingPin>, now: Instant) -> Result<(), PlexStartDenied> {
        if pins.len() >= MAX_PENDING_PINS {
            pins.retain(|_, pin| now.saturating_duration_since(pin.started) < PIN_TTL);
        }
        if pins.len() >= MAX_PENDING_PINS {
            tracing::warn!("too many Plex sign-ins are waiting; refusing new starts");
            return Err(PlexStartDenied::Busy);
        }
        Ok(())
    }

    /// Check there is room before minting a PIN at plex.tv.
    fn has_room(&self, now: Instant) -> Result<(), PlexStartDenied> {
        Self::make_room(&mut *self.lock()?, now)
    }

    fn insert(&self, pin_id: i64, record: PendingPin, now: Instant) -> Result<(), PlexStartDenied> {
        let mut pins = self.lock()?;
        if !pins.contains_key(&pin_id) {
            Self::make_room(&mut pins, now)?;
        }
        pins.insert(pin_id, record);
        Ok(())
    }

    /// Check that `claim` matches the record for its PIN and `purpose`.
    /// Missing, expired, or mismatched records fail closed.
    fn check(&self, claim: &PinClaim<'_>, purpose: PlexPurpose) -> Result<(), FederatedError> {
        let pins = self
            .0
            .lock()
            .map_err(|_| FederatedError::StoreUnavailable("plex pin lock".to_owned()))?;
        let pin = pins.get(&claim.pin_id).ok_or_else(unknown_pin)?;
        let secret_ok = secret_eq(&hash_token(claim.pin_secret), &pin.secret_hash);
        if !secret_ok
            || pin.purpose != purpose
            || pin.user_id.as_deref() != claim.user_id
            || pin.started.elapsed() >= PIN_TTL
        {
            return Err(unknown_pin());
        }
        Ok(())
    }

    /// Consume the record once the PIN is approved. Only one poller wins.
    fn consume(&self, pin_id: i64) -> Result<(), FederatedError> {
        let mut pins = self
            .0
            .lock()
            .map_err(|_| FederatedError::StoreUnavailable("plex pin lock".to_owned()))?;
        pins.remove(&pin_id).map(|_| ()).ok_or_else(unknown_pin)
    }
}

/// The unified journey.
#[derive(Clone)]
pub struct PlexJourney {
    users: FederatedUsers,
    client: PlexTv,
    links: MediaLinks,
    sessions: Sessions,
    pins: PendingPins,
}

impl std::fmt::Debug for PlexJourney {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlexJourney").finish_non_exhaustive()
    }
}

impl PlexJourney {
    /// Build the journey over the plex.tv client and the media links a
    /// sign-in saves.
    pub fn new(
        users: FederatedUsers,
        client: PlexTv,
        links: MediaLinks,
        sessions: Sessions,
    ) -> Self {
        Self {
            users,
            client,
            links,
            sessions,
            pins: PendingPins::default(),
        }
    }

    /// Start a flow: check who may start it, mint a PIN, and bind it to
    /// the caller with a fresh secret. `caller` is the signed-in user for
    /// link and connect (the routes require a session for those). A
    /// connect caller must already have passed the `Admin` extractor: this
    /// does not read the role again.
    pub async fn start(
        &self,
        purpose: PlexPurpose,
        caller: Option<&str>,
    ) -> Result<PlexStart, PlexStartDenied> {
        match purpose {
            PlexPurpose::Login => {
                if !self.client.login_enabled() {
                    return Err(PlexStartDenied::StartFailed(login_disabled()));
                }
                // Refuse before a PIN reaches plex.tv: while setup's code is
                // required, this sign-in cannot become the first admin.
                self.users
                    .ensure_first_admin_allowed()
                    .await
                    .map_err(|error| match error {
                        FederatedError::SetupRequired => PlexStartDenied::SetupRequired,
                        error => PlexStartDenied::StartFailed(error),
                    })?;
            }
            PlexPurpose::Link => match self.client.server_machine_id().await {
                Ok(Some(_)) => {}
                Ok(None) => return Err(PlexStartDenied::NotConfigured),
                Err(error) => return Err(PlexStartDenied::StartFailed(error)),
            },
            PlexPurpose::Connect => {
                if caller.is_none() {
                    return Err(PlexStartDenied::Forbidden);
                }
            }
        }
        self.pins.has_room(Instant::now())?;
        let pin = self.client.create_pin().await.map_err(|error| {
            tracing::warn!(%error, "could not create a Plex PIN");
            PlexStartDenied::StartFailed(match error {
                FederatedError::Paced { .. } => error,
                _ => FederatedError::ProviderUnavailable(
                    "Could not start Plex authentication".to_owned(),
                ),
            })
        })?;
        let pin_secret = mint_token()
            .map_err(|_| PlexStartDenied::StartFailed(FederatedError::RngUnavailable))?;
        self.pins.insert(
            pin.id,
            PendingPin {
                purpose,
                secret_hash: hash_token(&pin_secret),
                user_id: match purpose {
                    PlexPurpose::Login => None,
                    PlexPurpose::Link | PlexPurpose::Connect => caller.map(str::to_owned),
                },
                started: Instant::now(),
            },
            Instant::now(),
        )?;
        Ok(PlexStart {
            pin_id: pin.id,
            authorize_url: plex_auth_url(&self.client.client_id(), &pin.code),
            pin_secret,
        })
    }

    /// Check the claim and poll plex.tv. The record stays until the
    /// caller has used the approval.
    async fn approved_token(
        &self,
        claim: &PinClaim<'_>,
        purpose: PlexPurpose,
    ) -> Result<Option<String>, FederatedError> {
        self.pins.check(claim, purpose)?;
        self.client.poll_pin(claim.pin_id).await
    }

    /// Verify an approved token, then consume the record; only one poller
    /// wins it. A read that did not settle keeps the record and answers
    /// `None`, so the next poll tries again. A settled refusal consumes it.
    async fn verified_once(
        &self,
        pin_id: i64,
        auth_token: &str,
    ) -> Result<Option<PlexProfile>, FederatedError> {
        match self.verified_profile(auth_token).await {
            Ok(profile) => {
                self.pins.consume(pin_id)?;
                Ok(Some(profile))
            }
            Err(Verify::Retry) => Ok(None),
            Err(Verify::Denied(error)) => {
                // Another poller may have consumed it already; the refusal
                // stands either way.
                let _ = self.pins.consume(pin_id);
                Err(error)
            }
        }
    }

    /// Login flow: poll, verify membership on the configured server, import
    /// the user, auto-link, and mint a session.
    pub async fn poll_login(
        &self,
        claim: &PinClaim<'_>,
        user_agent: Option<&str>,
    ) -> Result<PlexPoll<(StoredUser, String)>, FederatedError> {
        if !self.client.login_enabled() {
            return Err(login_disabled());
        }
        // An in-flight PIN cannot outrun setup's code either: refuse before
        // the poll or the account read reaches plex.tv.
        self.users.ensure_first_admin_allowed().await?;
        let Some(auth_token) = self.approved_token(claim, PlexPurpose::Login).await? else {
            return Ok(PlexPoll::Pending);
        };
        let Some(profile) = self.verified_once(claim.pin_id, &auth_token).await? else {
            return Ok(PlexPoll::Pending);
        };
        let email = if profile.email.is_empty() {
            None
        } else {
            Some(profile.email.clone())
        };
        let user = find_or_create_federated_user(
            &self.users,
            PROVIDER_PLEX,
            &FederatedProfile {
                provider_uid: profile.uuid.clone(),
                display_name: profile.display_name.clone(),
                email,
                // plex.tv does not say whether the address was confirmed,
                // so it never links or claims an existing account.
                email_verified: false,
                avatar_url: profile.thumb.clone(),
                token_json: plex_token_json(&profile.auth_token),
            },
        )
        .await?;
        // v2 parity: a failed auto-link never fails the sign-in.
        if let Err(error) = self.links.link_plex(&user.id, &profile).await {
            tracing::warn!(%error, "could not link the signed-in Plex account; the user can link it by hand");
        }
        let raw_token = self.sessions.issue_session(&user.id, user_agent).await?;
        Ok(PlexPoll::Complete((user, raw_token)))
    }

    /// Link flow: poll, verify the profile and store it as the caller's
    /// Plex media link. The machine id is required and the membership gate
    /// is mandatory; no session is minted.
    pub async fn poll_link(
        &self,
        claim: &PinClaim<'_>,
    ) -> Result<PlexPoll<PlexProfile>, FederatedError> {
        let user_id = claim.user_id.ok_or_else(unknown_pin)?;
        let Some(auth_token) = self.approved_token(claim, PlexPurpose::Link).await? else {
            return Ok(PlexPoll::Pending);
        };
        let Some(profile) = self.verified_once(claim.pin_id, &auth_token).await? else {
            return Ok(PlexPoll::Pending);
        };
        self.links
            .link_plex(user_id, &profile)
            .await
            .map_err(FederatedError::StoreUnavailable)?;
        Ok(PlexPoll::Complete(profile))
    }

    /// Settings flow: poll and return the raw auth token untouched.
    pub async fn poll_connect(
        &self,
        claim: &PinClaim<'_>,
    ) -> Result<PlexPoll<String>, FederatedError> {
        let Some(token) = self.approved_token(claim, PlexPurpose::Connect).await? else {
            return Ok(PlexPoll::Pending);
        };
        self.pins.consume(claim.pin_id)?;
        Ok(PlexPoll::Complete(token))
    }

    /// Fetch the profile and unconditionally enforce membership on the
    /// configured Plex server. A missing or unreadable server fails the
    /// sign-in.
    async fn verified_profile(&self, auth_token: &str) -> Result<PlexProfile, Verify> {
        let denied =
            |message: &str| Verify::Denied(FederatedError::Authentication(message.to_owned()));
        let account = match self.client.account_profile(auth_token).await {
            Ok(account) => account,
            Err(PlexTvError::Retry) => return Err(Verify::Retry),
            Err(PlexTvError::Failed(_)) => return Err(denied("Could not verify Plex account")),
        };
        let machine_id = self
            .client
            .server_machine_id()
            .await
            .map_err(Verify::Denied)?;
        let Some(machine_id) = machine_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return Err(denied("Could not verify the configured Plex server"));
        };
        let access = match self.client.server_access(auth_token, machine_id).await {
            Ok(access) => access,
            Err(PlexTvError::Retry) => return Err(Verify::Retry),
            Err(PlexTvError::Failed(_)) => {
                return Err(denied("Could not verify server access"));
            }
        };
        if !access.member {
            return Err(denied(
                "Your Plex account does not have access to this server",
            ));
        }
        let server_access_token = match access.token {
            Some(token) if !token.trim().is_empty() => token,
            _ => return Err(denied("Could not verify Plex server access")),
        };
        Ok(PlexProfile {
            uuid: account.uuid,
            email: account.email,
            display_name: account.display_name,
            thumb: account.thumb,
            auth_token: auth_token.to_owned(),
            server_access_token,
        })
    }
}

/// Why an approved token was not verified.
enum Verify {
    /// A plex.tv read did not settle; the next poll asks again.
    Retry,
    /// A settled refusal or failure.
    Denied(FederatedError),
}

fn login_disabled() -> FederatedError {
    FederatedError::NotConfigured("Plex login is not enabled".to_owned())
}

/// Browser URL for a PIN. The one builder all three flows share (both v2
/// spellings were already identical).
pub fn plex_auth_url(client_id: &str, pin_code: &str) -> String {
    format!(
        "https://app.plex.tv/auth#?clientID={client_id}&code={pin_code}&context%5Bdevice%5D%5Bproduct%5D={PRODUCT}"
    )
}

/// Plaintext token JSON for the store to seal (v2 field names kept).
pub fn plex_token_json(auth_token: &str) -> String {
    format!("{{\"auth_token\":{}}}", json_string(auth_token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federated::MediaLinkStore;
    use crate::federated::jellyfin_login::JellyfinProfile;
    use crate::sqlite::AuthDb;
    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::db::Db;
    use droppedneedle_kernel::ids::UuidGenerator;
    use droppedneedle_kernel::runtime_config::secret_sections::PlexConnection;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto, Secret};
    use droppedneedle_kernel::test_support::ScratchDir;
    use droppedneedle_providers::LimiterSet;
    use droppedneedle_providers::executor::{Executor, Prepared, Wire, WireAnswer, WireError};
    use droppedneedle_providers::health::ServiceHealth;
    use droppedneedle_providers::plextv::{self, PlexTvClient};

    fn pending(started: Instant) -> PendingPin {
        PendingPin {
            purpose: PlexPurpose::Login,
            secret_hash: String::new(),
            user_id: None,
            started,
        }
    }

    #[test]
    fn pending_pins_are_capped_and_expired_ones_make_room() {
        let pins = PendingPins::default();
        let start = Instant::now();
        for id in 0..MAX_PENDING_PINS as i64 {
            pins.insert(id, pending(start), start).unwrap();
        }
        assert_eq!(
            pins.insert(-1, pending(start), start),
            Err(PlexStartDenied::Busy)
        );
        assert_eq!(pins.has_room(start), Err(PlexStartDenied::Busy));
        // Once the waiting PINs expire, a new start prunes them.
        let later = start + PIN_TTL + Duration::from_secs(1);
        pins.insert(-1, pending(later), later).unwrap();
        assert_eq!(pins.lock().unwrap().len(), 1);
    }

    /// Always answers `machine_id()` with a scripted result, simulating a
    /// mid-poll race where no server identity is returned.
    struct NoServerIdentity(Option<String>);

    impl PlexServerIdentity for NoServerIdentity {
        fn machine_id(&self) -> BoxFuture<'_, Result<Option<String>, FederatedError>> {
            let answer = self.0.clone();
            Box::pin(async move { Ok(answer) })
        }
    }

    struct ApprovedPinWire;

    impl Wire for ApprovedPinWire {
        fn send<'a>(
            &'a self,
            prepared: Prepared<'a>,
        ) -> BoxFuture<'a, Result<WireAnswer, WireError>> {
            let path = prepared.url.path().to_owned();
            Box::pin(async move {
                let (status, body) = if path.ends_with("/pins") {
                    (201, r#"{"id":77,"code":"RACE"}"#.as_bytes().to_vec())
                } else if path.ends_with("/pins/77") {
                    (
                        200,
                        r#"{"id":77,"authToken":"race-token"}"#.as_bytes().to_vec(),
                    )
                } else if path.ends_with("/user") {
                    (
                        200,
                        r#"{"uuid":"plex-uuid-race","username":"racer"}"#.as_bytes().to_vec(),
                    )
                } else {
                    (404, b"{}".to_vec())
                };
                Ok(WireAnswer {
                    status,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body,
                    peer_public: Some(true),
                })
            })
        }
    }

    struct NoopMediaLinks;

    impl MediaLinkStore for NoopMediaLinks {
        fn link_plex<'a>(
            &'a self,
            _user_id: &'a str,
            _profile: &'a PlexProfile,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn link_jellyfin<'a>(
            &'a self,
            _user_id: &'a str,
            _profile: &'a JellyfinProfile,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// Even when login is enabled and a PIN was approved, losing the Plex
    /// server identity mid-poll fails closed, consumes the PIN, and creates
    /// no user.
    #[tokio::test]
    async fn poll_login_fails_closed_when_server_identity_is_missing_mid_poll() {
        for returned in [None, Some("   ".to_owned())] {
            let dir = ScratchDir::new("plex-no-server-id").unwrap();
            let store = Arc::new(
                ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[9u8; 32]).unwrap()).unwrap(),
            );
            let crypto = Arc::new(Crypto::from_key_bytes(&[9u8; 32]).unwrap());
            store
                .save_secret_blocking(PlexConnection {
                    plex_url: "http://plex:32400".to_owned(),
                    plex_token: Secret::new("admin-token"),
                    enabled: false,
                    login_enabled: true,
                    music_library_ids: Vec::new(),
                })
                .unwrap();

            let db = Db::scratch("plex-no-server-id").unwrap();
            let clock: Arc<dyn droppedneedle_kernel::clock::Clock> = Arc::new(SystemClock);
            let ids: Arc<dyn droppedneedle_kernel::ids::IdGenerator> = Arc::new(UuidGenerator);
            let auth_db = AuthDb::new(&db, Arc::clone(&clock));
            let users = FederatedUsers::new(&auth_db, crypto, Arc::clone(&ids), store.live());
            let sessions = Sessions::new(&auth_db, ids);

            let limiters = LimiterSet::new();
            let executor = Executor::new(
                &plextv::SPEC,
                limiters.for_executor(plextv::SOURCE),
                Arc::new(ApprovedPinWire),
                Arc::new(ServiceHealth::new()),
                clock,
            );
            let plex_tv = PlexTv::new(
                PlexTvClient::new(executor, "https://plex.test/api/v2"),
                store,
                Arc::new(NoServerIdentity(returned.clone())),
            );
            let journey = PlexJourney::new(
                users.clone(),
                plex_tv,
                MediaLinks::new(Arc::new(NoopMediaLinks)),
                sessions,
            );

            let started = journey.start(PlexPurpose::Login, None).await.unwrap();
            let claim = PinClaim {
                pin_id: started.pin_id,
                pin_secret: &started.pin_secret,
                user_id: None,
            };

            let first = journey.poll_login(&claim, None).await;
            assert!(
                matches!(first, Err(FederatedError::Authentication(_))),
                "returned {returned:?}: expected Authentication error, got {first:?}"
            );
            // The refusal consumed the PIN.
            let second = journey.poll_login(&claim, None).await;
            assert_eq!(
                second,
                Err(FederatedError::Authentication(
                    "Unknown or expired Plex sign-in".to_owned()
                )),
                "returned {returned:?}: PIN must be consumed"
            );
            assert!(
                users
                    .get_provider(PROVIDER_PLEX, "plex-uuid-race")
                    .await
                    .unwrap()
                    .is_none(),
                "returned {returned:?}: no user may be created"
            );
            assert!(
                users.get_user_by_username("racer").await.unwrap().is_none(),
                "returned {returned:?}: no account may be created"
            );
        }
    }
}
