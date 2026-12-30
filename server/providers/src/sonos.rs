//! Sonos Cloud: the login service (authorize page and token grants) and the
//! Control API that moves a household's speakers.
//!
//! Every call is user-initiated (`RequestPriority::UserInitiated`) and paced
//! through the `sonos` rate row: DroppedNeedle never polls Sonos Cloud in the
//! background, and room lists are cached for a few seconds by the speaker
//! service. The caller holds the user's tokens and refreshes them: an expired
//! token is [`ProviderError::Unauthorized`], a room or session that is gone is
//! [`ProviderError::NotFound`] or a 410, and something the speaker cannot do
//! right now is a 499 ([`refused_for_now`]).
//!
//! The wire shapes are in `sonos/models.rs`.

use std::time::Duration;

use base64::Engine as _;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::RequestPriority;
use crate::client::{decode, parse_base, unusable_base};
use crate::error::ProviderError;
use crate::executor::{Answer, Backoff, Executor, NotABase, Request, Spec, Url, standard_classify};

pub mod models;

use models::{
    Group, GroupList, Household, HouseholdList, PlaybackStatus, Session, TokenAnswer, TokenRefusal,
    Volume,
};

/// The provider name errors carry, and its rate row.
pub const SOURCE: &str = "sonos";
/// The login service: the authorize page and the token grants.
pub const LOGIN_BASE: &str = "https://api.sonos.com/login/v3";
/// The Control API root.
pub const CONTROL_BASE: &str = "https://api.ws.sonos.com/control/api/v1";
/// The one scope there is: read and control playback.
pub const SCOPE: &str = "playback-control-all";
/// This app, as a session names it.
pub const APP_ID: &str = "org.droppedneedle";
/// Largest answer read.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// The status of a command the speaker cannot carry out right now, such as
/// a skip past the last song.
const POLICY_STATUS: u16 = 499;

/// Characters a query value keeps as they are (RFC 3986 unreserved);
/// everything else is percent-encoded.
const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// The Control API on the wire: the standard status rules. Loading a queue
/// once took ten seconds, so the wait is longer than most.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Exponential {
        base: Duration::from_secs(1),
        max: Duration::from_secs(30),
    },
    retry_after_cap: Duration::from_secs(60),
    classify: standard_classify,
};

/// The login service: as [`SPEC`], with the refusals read by
/// [`login_classify`].
pub static LOGIN_SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Exponential {
        base: Duration::from_secs(1),
        max: Duration::from_secs(30),
    },
    retry_after_cap: Duration::from_secs(60),
    classify: login_classify,
};

/// The token grant's refusals (RFC 6749 section 5.2). A grant Sonos no
/// longer honours is [`ProviderError::Unauthorized`]; any other refusal,
/// such as a wrong key or secret, is [`ProviderError::BadRequest`], a 401
/// included: it says nothing about the user's grant.
fn login_classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    let status = answer.reply.status();
    if !matches!(status, 400 | 401) {
        return standard_classify(answer);
    }
    let refusal = serde_json::from_slice::<TokenRefusal>(answer.reply.bytes()).ok();
    Err(match refusal {
        Some(refusal) if refusal.error == "invalid_grant" => {
            ProviderError::Unauthorized { provider: SOURCE }
        }
        _ => ProviderError::BadRequest {
            provider: SOURCE,
            status,
        },
    })
}

/// Whether the speaker refused a command it cannot carry out right now.
#[must_use]
pub fn refused_for_now(error: &ProviderError) -> bool {
    matches!(error, ProviderError::BadRequest { status, .. } if *status == POLICY_STATUS)
}

/// Whether the room or session a command names is no longer there.
#[must_use]
pub fn gone(error: &ProviderError) -> bool {
    matches!(
        error,
        ProviderError::NotFound { .. } | ProviderError::BadRequest { status: 410, .. }
    )
}

/// A token grant. Debug is hand-written: the tokens never appear in it.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenGrant {
    /// Fresh access token.
    pub access_token: String,
    /// Rotated refresh token, when the grant carries one.
    pub refresh_token: Option<String>,
    /// Lifetime in seconds (default one day, as Sonos documents).
    pub expires_in_secs: i64,
}

impl std::fmt::Debug for TokenGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenGrant")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_in_secs", &self.expires_in_secs)
            .finish()
    }
}

/// The app's credentials at Sonos, entered by the server's admin. Debug is
/// hand-written: the secret never appears in it.
#[derive(Clone, Copy)]
pub struct AppKey<'a> {
    /// The key.
    pub id: &'a str,
    /// The secret.
    pub secret: &'a str,
}

impl std::fmt::Debug for AppKey<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppKey")
            .field("id", &self.id)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Where the speakers find a queue, and where in it they start. It names no
/// song on purpose: with one, the speaker plays it first and takes no seek
/// or skip until that whole file is loaded.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadCloudQueue {
    /// The queue's address, ending in its protocol version and a slash.
    pub queue_base_url: String,
    /// The `Authorization` value the speakers send with every request.
    pub http_authorization: String,
    /// Whether they send it for the music too.
    pub use_http_authorization_for_media: bool,
    /// The item to start with.
    pub item_id: String,
    /// The queue's version now.
    pub queue_version: String,
    /// Where in the item to start.
    pub position_millis: i64,
    /// Whether to play once loaded.
    pub play_on_completion: bool,
}

impl std::fmt::Debug for LoadCloudQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadCloudQueue")
            .field("item_id", &self.item_id)
            .field("queue_version", &self.queue_version)
            .field("position_millis", &self.position_millis)
            .finish_non_exhaustive()
    }
}

/// One Sonos Cloud event subscription endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionKind {
    /// Group playback events.
    Playback,
    /// Group volume and mute events.
    GroupVolume,
    /// Group metadata events.
    PlaybackMetadata,
    /// Playback session events.
    PlaybackSession,
}

impl SubscriptionKind {
    fn path<'a>(self, group: &'a str, session: &'a str) -> [&'a str; 4] {
        match self {
            Self::Playback => ["groups", group, "playback", "subscription"],
            Self::GroupVolume => ["groups", group, "groupVolume", "subscription"],
            Self::PlaybackMetadata => ["groups", group, "playbackMetadata", "subscription"],
            Self::PlaybackSession => [
                "playbackSessions",
                session,
                "playbackSession",
                "subscription",
            ],
        }
    }
}

/// A command to whatever a room plays, whoever started it. Everything else
/// goes to a session, which another app's music never answers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Play, or go on.
    Play,
    /// Pause.
    Pause,
}

impl Transport {
    fn segment(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Pause => "pause",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateSession<'a> {
    app_id: &'a str,
    app_context: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SkipToItem<'a> {
    item_id: &'a str,
    position_millis: i64,
    play_on_completion: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Seek<'a> {
    item_id: &'a str,
    position_millis: i64,
}

#[derive(Serialize)]
struct SetVolume {
    volume: u8,
}

#[derive(Serialize)]
struct SetMute {
    muted: bool,
}

/// The Sonos client. Built once with the providers; cheap to clone.
#[derive(Clone)]
pub struct SonosClient {
    control: Executor,
    login: Executor,
    control_base: Option<Url>,
    login_base: Option<Url>,
}

impl std::fmt::Debug for SonosClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SonosClient")
            .field("control_base", &self.control_base)
            .field("login_base", &self.login_base)
            .finish_non_exhaustive()
    }
}

impl SonosClient {
    /// Calls through `control` to the Control API at `control_base` and
    /// through `login` to the login service at `login_base`.
    #[must_use]
    pub fn new(control: Executor, login: Executor, control_base: &str, login_base: &str) -> Self {
        Self {
            control,
            login,
            control_base: parse_base(control_base, SOURCE),
            login_base: parse_base(login_base, SOURCE),
        }
    }

    /// The authorize page for one key, redirect address and state, or
    /// `None` when the login address is unusable.
    #[must_use]
    pub fn authorize_url(&self, client_id: &str, redirect_uri: &str, state: &str) -> Option<Url> {
        let mut url = self.login_base.clone()?;
        url.path_segments_mut().ok()?.pop_if_empty().push("oauth");
        let query = [
            ("client_id", client_id),
            ("response_type", "code"),
            ("state", state),
            ("scope", SCOPE),
            ("redirect_uri", redirect_uri),
        ]
        .iter()
        .map(|(key, value)| format!("{key}={}", utf8_percent_encode(value, UNRESERVED)))
        .collect::<Vec<_>>()
        .join("&");
        url.set_query(Some(&query));
        Some(url)
    }

    /// Exchange an OAuth code for tokens.
    ///
    /// # Errors
    ///
    /// The executor's typed failure, or a payload error for an answer that
    /// does not decode.
    pub async fn exchange_code(
        &self,
        key: AppKey<'_>,
        code: &str,
        redirect_uri: &str,
    ) -> Result<TokenGrant, ProviderError> {
        self.token(
            key,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
            ],
        )
        .await
    }

    /// Refresh an access token.
    ///
    /// # Errors
    ///
    /// As [`SonosClient::exchange_code`]; a refresh token Sonos no longer
    /// honours is [`ProviderError::Unauthorized`].
    pub async fn refresh(
        &self,
        key: AppKey<'_>,
        refresh_token: &str,
    ) -> Result<TokenGrant, ProviderError> {
        self.token(
            key,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
            ],
        )
        .await
    }

    async fn token(
        &self,
        key: AppKey<'_>,
        form: &[(&str, &str)],
    ) -> Result<TokenGrant, ProviderError> {
        let base = self
            .login_base
            .as_ref()
            .ok_or_else(|| unusable_base(SOURCE))?;
        let form = form
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let credentials =
            base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", key.id, key.secret));
        let request = Request::post_form(base, &["oauth", "access"], form)
            .map_err(|_| unusable_base(SOURCE))?
            .header("authorization", format!("Basic {credentials}"));
        let reply = self
            .login
            .send(request, RequestPriority::UserInitiated)
            .await?;
        let answer: TokenAnswer = decode(&reply)?;
        Ok(TokenGrant {
            access_token: answer.access_token,
            refresh_token: answer.refresh_token,
            expires_in_secs: answer.expires_in.unwrap_or(24 * 60 * 60),
        })
    }

    /// The households the login may control.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn households(&self, token: &str) -> Result<Vec<Household>, ProviderError> {
        let list: HouseholdList = self.get(token, &["households"]).await?;
        Ok(list.households)
    }

    /// The rooms of a household as they are grouped now.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn groups(&self, token: &str, household: &str) -> Result<Vec<Group>, ProviderError> {
        let list: GroupList = self
            .get(token, &["households", household, "groups"])
            .await?;
        Ok(list.groups)
    }

    /// What a room plays now.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn playback(
        &self,
        token: &str,
        group: &str,
    ) -> Result<PlaybackStatus, ProviderError> {
        self.get(token, &["groups", group, "playback"]).await
    }

    /// A room's volume.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn volume(&self, token: &str, group: &str) -> Result<Volume, ProviderError> {
        self.get(token, &["groups", group, "groupVolume"]).await
    }

    /// Set a room's volume, 0 to 100.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn set_volume(
        &self,
        token: &str,
        group: &str,
        volume: u8,
    ) -> Result<(), ProviderError> {
        let volume = volume.min(100);
        self.post(
            token,
            &["groups", group, "groupVolume"],
            &SetVolume { volume },
        )
        .await
    }

    /// Mute or unmute a room.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn set_mute(
        &self,
        token: &str,
        group: &str,
        muted: bool,
    ) -> Result<(), ProviderError> {
        self.post(
            token,
            &["groups", group, "groupVolume", "mute"],
            &SetMute { muted },
        )
        .await
    }

    /// Play or pause a room.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn transport(
        &self,
        token: &str,
        group: &str,
        command: Transport,
    ) -> Result<(), ProviderError> {
        self.send_empty(token, &["groups", group, "playback", command.segment()])
            .await
    }

    /// Take a room over for one app. Whatever played there stops, and the
    /// app that played it loses the room.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn create_session(
        &self,
        token: &str,
        group: &str,
        app_id: &str,
        app_context: &str,
    ) -> Result<Session, ProviderError> {
        let body = CreateSession {
            app_id,
            app_context,
        };
        let request = self.command(token, &["groups", group, "playbackSession"], &body)?;
        decode(&self.send(request).await?)
    }

    /// Hand a session its queue.
    ///
    /// # Errors
    ///
    /// The typed failure of the call. After a timeout the speaker may still
    /// have taken it.
    pub async fn load_cloud_queue(
        &self,
        token: &str,
        session: &str,
        queue: &LoadCloudQueue,
    ) -> Result<(), ProviderError> {
        self.post(token, &session_path(session, "loadCloudQueue"), queue)
            .await
    }

    /// Ask the speaker to read its queue again now.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn refresh_cloud_queue(
        &self,
        token: &str,
        session: &str,
    ) -> Result<(), ProviderError> {
        self.send_empty(token, &session_path(session, "refreshCloudQueue"))
            .await
    }

    /// Go to an item of the queue, and `play` it or stay paused.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn skip_to_item(
        &self,
        token: &str,
        session: &str,
        item: &str,
        position_ms: i64,
        play: bool,
    ) -> Result<(), ProviderError> {
        let body = SkipToItem {
            item_id: item,
            position_millis: position_ms,
            play_on_completion: play,
        };
        self.post(token, &session_path(session, "skipToItem"), &body)
            .await
    }

    /// Go to a position in the item playing.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn seek(
        &self,
        token: &str,
        session: &str,
        item: &str,
        position_ms: i64,
    ) -> Result<(), ProviderError> {
        let body = Seek {
            item_id: item,
            position_millis: position_ms,
        };
        self.post(token, &session_path(session, "seek"), &body)
            .await
    }

    /// Ask for one room or session event subscription, sent to the address
    /// the admin registered with the key.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn subscribe_one(
        &self,
        token: &str,
        kind: SubscriptionKind,
        group: &str,
        session: &str,
    ) -> Result<(), ProviderError> {
        self.send_empty(token, &kind.path(group, session)).await
    }

    /// Stop one room or session event subscription.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn unsubscribe_one(
        &self,
        token: &str,
        kind: SubscriptionKind,
        group: &str,
        session: &str,
    ) -> Result<(), ProviderError> {
        self.delete_empty(token, &kind.path(group, session)).await
    }

    /// Ask for a room's playback, volume and metadata events, sent to the
    /// address the admin registered with the key.
    ///
    /// # Errors
    ///
    /// The typed failure of the first call that failed.
    pub async fn subscribe(
        &self,
        token: &str,
        group: &str,
        session: &str,
    ) -> Result<(), ProviderError> {
        let (a, b, c, d) = tokio::join!(
            self.subscribe_one(token, SubscriptionKind::Playback, group, session),
            self.subscribe_one(token, SubscriptionKind::GroupVolume, group, session),
            self.subscribe_one(token, SubscriptionKind::PlaybackMetadata, group, session),
            self.subscribe_one(token, SubscriptionKind::PlaybackSession, group, session),
        );
        a.and(b).and(c).and(d)
    }

    /// Stop the room's event subscriptions when a session ends.
    ///
    /// # Errors
    ///
    /// The typed failure of the first call that failed.
    pub async fn unsubscribe(
        &self,
        token: &str,
        group: &str,
        session: &str,
    ) -> Result<(), ProviderError> {
        let (a, b, c, d) = tokio::join!(
            self.unsubscribe_one(token, SubscriptionKind::Playback, group, session),
            self.unsubscribe_one(token, SubscriptionKind::GroupVolume, group, session),
            self.unsubscribe_one(token, SubscriptionKind::PlaybackMetadata, group, session),
            self.unsubscribe_one(token, SubscriptionKind::PlaybackSession, group, session),
        );
        a.and(b).and(c).and(d)
    }

    async fn get<T: DeserializeOwned>(
        &self,
        token: &str,
        segments: &[&str],
    ) -> Result<T, ProviderError> {
        let request = Request::get(self.base()?, segments, &[])
            .map_err(|_| unusable_base(SOURCE))?
            .header("authorization", format!("Bearer {token}"));
        decode(&self.send(request).await?)
    }

    async fn post(
        &self,
        token: &str,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<(), ProviderError> {
        let request = self.command(token, segments, body)?;
        self.send(request).await.map(|_| ())
    }

    /// A POST with no body at all, which a subscription insists on.
    async fn send_empty(&self, token: &str, segments: &[&str]) -> Result<(), ProviderError> {
        let request = Request::post_empty(self.base()?, segments)
            .map_err(|_| unusable_base(SOURCE))?
            .header("authorization", format!("Bearer {token}"));
        self.send(request).await.map(|_| ())
    }

    /// A DELETE with no body, for ending subscriptions.
    async fn delete_empty(&self, token: &str, segments: &[&str]) -> Result<(), ProviderError> {
        let request = Request::delete_empty(self.base()?, segments)
            .map_err(|_| unusable_base(SOURCE))?
            .header("authorization", format!("Bearer {token}"));
        self.send(request).await.map(|_| ())
    }

    fn command(
        &self,
        token: &str,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<Request, ProviderError> {
        let json = serde_json::to_vec(body).map_err(|_| unusable_base(SOURCE))?;
        Request::post_json(self.base()?, segments, json)
            .map_err(|_: NotABase| unusable_base(SOURCE))
            .map(|request| request.header("authorization", format!("Bearer {token}")))
    }

    fn base(&self) -> Result<&Url, ProviderError> {
        self.control_base
            .as_ref()
            .ok_or_else(|| unusable_base(SOURCE))
    }

    async fn send(&self, request: Request) -> Result<crate::executor::Reply, ProviderError> {
        self.control
            .send(request, RequestPriority::UserInitiated)
            .await
    }
}

fn session_path<'a>(session: &'a str, call: &'a str) -> [&'a str; 4] {
    ["playbackSessions", session, "playbackSession", call]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::executor::{Body, Method};
    use crate::test_support::{Scripted, ScriptedWire};
    use crate::{ProviderEndpoints, Providers};

    fn fixture() -> (Arc<ScriptedWire>, Providers) {
        let wire = Arc::new(ScriptedWire::new());
        let providers = Providers::unpaced_at(
            wire.clone(),
            ProviderEndpoints {
                sonos_control: "http://fake/control".to_owned(),
                sonos_login: "http://fake/login/v3".to_owned(),
                ..ProviderEndpoints::closed()
            },
        );
        (wire, providers)
    }

    fn post(wire: &ScriptedWire, url: &str, status: u16, body: &str) {
        wire.on(
            Method::Post,
            url,
            Scripted::Answer {
                status,
                headers: Vec::new(),
                body: body.as_bytes().to_vec(),
            },
        );
    }

    #[tokio::test]
    async fn the_authorize_page_names_the_key_the_scope_and_where_to_return() {
        let (_, providers) = fixture();
        let url = providers
            .sonos
            .authorize_url(
                "key",
                "https://music.example/api/v3/sonos/oauth/callback",
                "a b",
            )
            .unwrap();
        assert_eq!(
            url.as_str(),
            "http://fake/login/v3/oauth?client_id=key&response_type=code&state=a%20b\
             &scope=playback-control-all\
             &redirect_uri=https%3A%2F%2Fmusic.example%2Fapi%2Fv3%2Fsonos%2Foauth%2Fcallback"
        );
    }

    /// Only a grant Sonos no longer honours asks the user to sign in again;
    /// a wrong key is the admin's to fix.
    #[tokio::test]
    async fn a_refused_grant_and_a_wrong_key_read_differently() {
        let (wire, providers) = fixture();
        let url = "http://fake/login/v3/oauth/access";
        post(&wire, url, 400, r#"{"error":"invalid_grant"}"#);
        post(&wire, url, 401, r#"{"error":"invalid_client"}"#);
        let key = AppKey {
            id: "key",
            secret: "secret",
        };
        assert!(matches!(
            providers.sonos.refresh(key, "old").await,
            Err(ProviderError::Unauthorized { .. })
        ));
        assert!(matches!(
            providers.sonos.refresh(key, "old").await,
            Err(ProviderError::BadRequest { status: 401, .. })
        ));
    }

    /// The answer to a lost command says nothing about the speaker, so it
    /// goes out once, and it never names a song.
    #[tokio::test]
    async fn a_queue_is_loaded_once_and_names_no_song() {
        let (wire, providers) = fixture();
        let url = "http://fake/control/playbackSessions/s1/playbackSession/loadCloudQueue";
        post(&wire, url, 500, "");
        post(&wire, url, 200, "{}");
        let queue = LoadCloudQueue {
            queue_base_url: "https://speakers.example/sonos/q/1/v2.3/".to_owned(),
            http_authorization: "Bearer hush".to_owned(),
            use_http_authorization_for_media: true,
            item_id: "1".to_owned(),
            queue_version: "7".to_owned(),
            position_millis: 1500,
            play_on_completion: true,
        };
        assert!(
            providers
                .sonos
                .load_cloud_queue("token", "s1", &queue)
                .await
                .is_err()
        );
        let sent = wire.sent();
        assert_eq!(sent.len(), 1, "a command is never repeated");
        let Body::Json(body) = &sent[0].body else {
            panic!("not JSON");
        };
        let body: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(body["useHttpAuthorizationForMedia"], true);
        assert_eq!(body["positionMillis"], 1500);
        assert!(body.get("trackMetadata").is_none());
        assert!(!format!("{queue:?}").contains("hush"));
    }

    #[tokio::test]
    async fn subscriptions_go_out_without_a_body_and_unsubscribe_deletes() {
        let (wire, providers) = fixture();
        for path in [
            "groups/g1/playback",
            "groups/g1/groupVolume",
            "groups/g1/playbackMetadata",
            "playbackSessions/s1/playbackSession",
        ] {
            post(
                &wire,
                &format!("http://fake/control/{path}/subscription"),
                200,
                "{}",
            );
            wire.on(
                Method::Delete,
                &format!("http://fake/control/{path}/subscription"),
                Scripted::Answer {
                    status: 200,
                    headers: Vec::new(),
                    body: b"{}".to_vec(),
                },
            );
        }
        providers
            .sonos
            .subscribe("token", "g1", "s1")
            .await
            .unwrap();
        assert_eq!(wire.sent().len(), 4);
        assert!(wire.sent().iter().all(|sent| sent.body == Body::Empty));
        providers
            .sonos
            .unsubscribe("token", "g1", "s1")
            .await
            .unwrap();
        assert_eq!(wire.sent().len(), 8);
        assert!(
            wire.sent()
                .iter()
                .skip(4)
                .all(|sent| sent.method == Method::Delete)
        );
    }

    #[tokio::test]
    async fn a_command_that_cannot_be_done_now_is_told_from_a_room_that_is_gone() {
        let (wire, providers) = fixture();
        let url = "http://fake/control/groups/g1/playback/pause";
        for status in [499, 410, 404] {
            post(&wire, url, status, "{}");
        }
        let skip = || providers.sonos.transport("token", "g1", Transport::Pause);
        let refused = skip().await.unwrap_err();
        assert!(refused_for_now(&refused) && !gone(&refused));
        for _ in 0..2 {
            let away = skip().await.unwrap_err();
            assert!(gone(&away) && !refused_for_now(&away));
        }
    }
}
