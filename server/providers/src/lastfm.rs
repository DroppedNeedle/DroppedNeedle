//! Last.fm client for account linking, scrobbling and Now Playing.
//!
//! Credentials are per user, always. `LastFmCredentials` mirrors the
//! plaintext projection of the per-user store (`auth::users::models`
//! `LastFmConnection`; only the service layer holds decrypted values, in
//! memory). There is no global key pair, on purpose: every method takes
//! the calling user's credentials, and the client itself stores none.
//!
//! Every request goes through the one Last.fm [`Executor`], which paces at
//! the `lastfm` row of the rate table: account linking and scrobble
//! forwarding share that bucket. Each call names its priority.
//!
//! Last.fm reports its errors as a JSON envelope (`{"error": n,
//! "message"}`), inside a 200 as often as not; the hook turns the code
//! into a typed [`ProviderError`] (see [`classify`]).

use std::time::Duration;

use serde::de::DeserializeOwned;

mod models;

use crate::RequestPriority;
use crate::degradation::{IntegrationStatus, record_current};
use crate::error::{MAX_RETRY_AFTER, PayloadKind, ProviderError};
use crate::executor::{
    Answer, Backoff, Executor, Reply, Request, Spec, Url, short, standard_classify,
};

/// Default API host.
pub const DEFAULT_BASE_URL: &str = "https://ws.audioscrobbler.com/2.0/";
/// Last.fm's documented rate-limit error code.
/// The management notes call out that this code was never provoked live on
/// purpose; it is decoded from the documented envelope and covered by a
/// scripted fake instead.
pub const ERROR_RATE_LIMITED: i64 = 29;
/// Unauthorized / unissued token. Verified live against
/// `ws.audioscrobbler.com/2.0/` on 2026-12-01: signed `auth.getSession` with a
/// valid key and shared secret and an unissued token answers HTTP 403 with
/// code 4.
pub const ERROR_INVALID_TOKEN: i64 = 4;
/// Invalid API key. Seen live: a 403 with this code, recorded 2026-10-26
/// (tests/fixtures/lastfm/invalid_key.json) and re-verified 2026-12-01.
pub const ERROR_INVALID_KEY: i64 = 10;
/// Invalid method signature: the shared secret does not match the key.
/// Verified live against `ws.audioscrobbler.com/2.0/` on 2026-12-01: signed
/// `auth.getSession` with a valid key and wrong shared secret answers HTTP 400
/// with code 13.
pub const ERROR_INVALID_SIGNATURE: i64 = 13;
/// Suspended API key. From https://www.last.fm/api/errorcodes, not provoked
/// live.
pub const ERROR_SUSPENDED_KEY: i64 = 26;
/// Pro subscription required on the API key owner. Verified live against
/// `ws.audioscrobbler.com/2.0/` on 2026-12-01: HTTP 403 with code 33
/// (tests/fixtures/lastfm/pro_required.json).
pub const ERROR_PRO_REQUIRED: i64 = 33;
/// Dummy unissued token passed to signed `auth.getSession` by
/// [`LastFmClient::verify_credentials`].
const VERIFY_DUMMY_TOKEN: &str = "00000000000000000000000000000000";
/// The rest after error 29.
pub const RATE_LIMIT_WAIT: Duration = Duration::from_secs(1);
/// The provider name errors carry, and the Last.fm rate row.
pub const SOURCE: &str = "lastfm";
/// Largest Last.fm answer read.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Last.fm on the wire: the envelope codes become their variants, a 429
/// that names no wait rests the bucket a second.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Fixed(RATE_LIMIT_WAIT),
    retry_after_cap: MAX_RETRY_AFTER,
    classify,
};

/// The Last.fm hook over the standard rules. A 429 or a 5xx is standard.
/// Any other answer carrying the error envelope is read by its code,
/// whatever the status (the live invalid-key probe saw a 403 with error
/// 10; most errors come in a 200), per https://www.last.fm/api/errorcodes:
///
/// - 6, unknown entity: absence ([`ProviderError::NotFound`]);
/// - 29, rate limit: [`ProviderError::RateLimited`] for one second;
/// - 11 and 16, offline or temporary: [`ProviderError::Unavailable`];
/// - 4, 10, 13 and 26 (invalid token, invalid key, invalid signature,
///   suspended key): [`ProviderError::Rejected`] with the code, so a
///   credential check can distinguish Last.fm's JSON error 4 from a bare HTTP
///   401 and tell a bad key from a wrong secret;
/// - 15 (expired token): [`ProviderError::Unauthorized`];
/// - 9, 14 and 17 (session, unapproved token, login required):
///   [`ProviderError::Forbidden`];
/// - 33 (Pro Required): [`ProviderError::SubscriptionRequired`];
/// - any other code: [`ProviderError::BadRequest`] with the status;
/// - an envelope with no usable code: [`ProviderError::Server`].
pub fn classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    let status = answer.reply.status();
    if status == 429 || status >= 500 {
        return standard_classify(answer);
    }
    let Some(code) = envelope_code(answer.reply.bytes()) else {
        return standard_classify(answer);
    };
    let provider = SOURCE;
    Err(match code {
        Some(6) => ProviderError::NotFound { provider },
        Some(ERROR_RATE_LIMITED) => ProviderError::RateLimited {
            provider,
            retry_after: Some(RATE_LIMIT_WAIT),
        },
        Some(11 | 16) => ProviderError::Unavailable {
            provider,
            retry_after: None,
        },
        Some(
            code @ (ERROR_INVALID_TOKEN
            | ERROR_INVALID_KEY
            | ERROR_INVALID_SIGNATURE
            | ERROR_SUSPENDED_KEY),
        ) => ProviderError::Rejected { provider, code },
        Some(15) => ProviderError::Unauthorized { provider },
        Some(9 | 14 | 17) => ProviderError::Forbidden { provider },
        Some(ERROR_PRO_REQUIRED) => ProviderError::SubscriptionRequired { provider },
        Some(_) => ProviderError::BadRequest { provider, status },
        None => ProviderError::Server { provider, status },
    })
}

/// The code of a Last.fm error envelope: `None` when the body is not one,
/// `Some(None)` when it is one without a usable code.
fn envelope_code(body: &[u8]) -> Option<Option<i64>> {
    if !body.windows(7).any(|window| window == b"\"error\"") {
        return None;
    }
    let envelope: models::WireError = serde_json::from_slice(body).ok()?;
    match envelope.error {
        models::WireErrorCode::Code(code) => Some(Some(code)),
        models::WireErrorCode::Other(_) => Some(None),
    }
}

/// One user's Last.fm credentials, plaintext in memory only. This mirrors the
/// decrypted projection of the `LastFmConnection` store record
/// (`api_key`, `shared_secret`, `username`, `session_key`); the store keeps
/// ciphertext at rest and only the service layer decrypts. Methods borrow
/// this per call so credentials can never leak across users. Its `Debug`
/// shows the username only; the key, secret and session key never print.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct LastFmCredentials {
    /// The user's own Last.fm API key.
    pub api_key: String,
    /// The user's own shared secret (needed for signed calls).
    pub shared_secret: String,
    /// Linked Last.fm username, when a session was exchanged.
    pub username: Option<String>,
    /// Session key from `auth.getSession`, when linked.
    pub session_key: Option<String>,
}

impl std::fmt::Debug for LastFmCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shown = |value: &str| {
            if value.is_empty() {
                "<empty>"
            } else {
                "<redacted>"
            }
        };
        f.debug_struct("LastFmCredentials")
            .field("api_key", &shown(&self.api_key))
            .field("shared_secret", &shown(&self.shared_secret))
            .field("username", &self.username)
            .field("session_key", &self.session_key.as_deref().map(shown))
            .finish()
    }
}

/// An approved-token reply from `auth.getToken`. The token is required: v2
/// `parse_token` raises when it is absent, so a payload missing it fails
/// decode instead of yielding an empty success.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthToken {
    /// The token to approve in the browser.
    pub token: String,
}

impl std::fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthToken")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// A session reply from `auth.getSession`. Name and key are both required:
/// an answer missing either is a failure. Its debug form never shows the key.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    /// Linked Last.fm username.
    pub name: String,
    /// Session key for signed calls.
    pub key: String,
    /// Subscriber flag.
    pub subscriber: i64,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("name", &self.name)
            .field("key", &"<redacted>")
            .field("subscriber", &self.subscriber)
            .finish()
    }
}

/// Last.fm client over the Last.fm executor. Holds no credentials; every
/// method takes the calling user's and names its priority. Built once
/// with the providers; cheap to clone.
#[derive(Debug, Clone)]
pub struct LastFmClient {
    executor: Executor,
    base: Option<Url>,
}

impl LastFmClient {
    /// The client sending through `executor` to the API root at `base_url`.
    #[must_use]
    pub fn new(executor: Executor, base_url: &str) -> Self {
        let base = Url::parse(base_url.trim())
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && !url.cannot_be_a_base());
        if base.is_none() {
            tracing::error!("the Last.fm address is not an http or https URL");
        }
        Self { executor, base }
    }

    /// The executor every Last.fm request goes through.
    #[must_use]
    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    /// Unsigned `auth.getToken` to check the API key alone.
    ///
    /// Verified live against `ws.audioscrobbler.com/2.0/` on 2026-12-01:
    /// `auth.getToken` stays free on non-Pro keys, returns HTTP 200 with a
    /// token for a valid key and HTTP 403 error 10 for a bad key, and ignores
    /// `api_sig` (so it checks `api_key` without checking `shared_secret`).
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without an API key,
    /// [`ProviderError::Payload`] when the answer has no token, otherwise the
    /// typed failure of the call.
    pub async fn check_api_key(
        &self,
        creds: &LastFmCredentials,
        priority: RequestPriority,
    ) -> Result<(), ProviderError> {
        let wire: models::WireToken = self
            .read(
                self.call("auth.getToken", creds, &[], Signed::No)?,
                priority,
            )
            .await?;
        if wire.token.is_empty() {
            return Err(shape("Last.fm auth.getToken answer has no token"));
        }
        Ok(())
    }

    /// Verify both `api_key` and `shared_secret` with a signed
    /// `auth.getSession` call using an unissued dummy token.
    ///
    /// Verified live against `ws.audioscrobbler.com/2.0/` on 2026-12-01:
    /// `auth.getSession` stays free on non-Pro keys and validates credentials
    /// before the token:
    /// - bad `api_key` answers HTTP 403 error 10;
    /// - good `api_key` + bad `shared_secret` answers HTTP 400 error 13;
    /// - good `api_key` + good `shared_secret` answers HTTP 403 error 4
    ///   (`Unauthorized Token - This token has not been issued`).
    ///
    /// Only Last.fm's JSON error 4 (`ProviderError::Rejected { code: 4 }`) is
    /// accepted as success; a bare HTTP 401 (`ProviderError::Unauthorized`) or
    /// an unexpected HTTP 200 fails the check.
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a key or secret,
    /// [`ProviderError::Rejected`] for a bad key (10), bad secret (13) or
    /// suspended key (26), [`ProviderError::Payload`] if an unissued token
    /// answered 200, otherwise the typed failure of the call.
    pub async fn verify_credentials(
        &self,
        creds: &LastFmCredentials,
        priority: RequestPriority,
    ) -> Result<(), ProviderError> {
        let pair = LastFmCredentials {
            api_key: creds.api_key.clone(),
            shared_secret: creds.shared_secret.clone(),
            ..LastFmCredentials::default()
        };
        let request = self.call(
            "auth.getSession",
            &pair,
            &[("token", VERIFY_DUMMY_TOKEN)],
            Signed::Yes,
        )?;
        match self.send(request, priority).await {
            Err(ProviderError::Rejected {
                code: ERROR_INVALID_TOKEN,
                ..
            }) => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(shape("Last.fm auth.getSession accepted an unissued token")),
        }
    }

    /// `auth.getToken` with the user's own API key, signed with the shared
    /// secret; no session yet.
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a key or secret, otherwise
    /// the typed failure of the call or of its answer.
    pub async fn request_token(
        &self,
        creds: &LastFmCredentials,
        priority: RequestPriority,
    ) -> Result<AuthToken, ProviderError> {
        let wire: models::WireToken = self
            .read(
                self.call("auth.getToken", creds, &[], Signed::Yes)?,
                priority,
            )
            .await?;
        if wire.token.is_empty() {
            return Err(shape("Last.fm auth.getToken answer has no token"));
        }
        Ok(AuthToken { token: wire.token })
    }

    /// `auth.getSession` with the user's key pair and an approved token.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Forbidden`] while the token is not approved (error
    /// 14), [`ProviderError::NotConfigured`] without a key or secret,
    /// otherwise the typed failure of the call or of its answer.
    pub async fn exchange_session(
        &self,
        creds: &LastFmCredentials,
        token: &str,
        priority: RequestPriority,
    ) -> Result<Session, ProviderError> {
        let wire: models::WireSessionReply = self
            .read(
                self.call("auth.getSession", creds, &[("token", token)], Signed::Yes)?,
                priority,
            )
            .await?;
        let (models::WireSessionReply::Nested { session }
        | models::WireSessionReply::Flat(session)) = wire;
        if session.name.is_empty() || session.key.is_empty() {
            return Err(shape("Last.fm auth.getSession answer has no name or key"));
        }
        Ok(Session {
            name: session.name,
            key: session.key,
            subscriber: count(session.subscriber.as_ref()),
        })
    }

    /// A signed form post for the session in `creds` whose answer matters
    /// only as success or failure (`track.updateNowPlaying`). Sent once: a
    /// post is never repeated here.
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a key or secret, otherwise
    /// the typed failure of the call.
    pub async fn submit(
        &self,
        method: &str,
        creds: &LastFmCredentials,
        params: &[(&str, &str)],
        priority: RequestPriority,
    ) -> Result<(), ProviderError> {
        let request = self.call(method, creds, params, Signed::Post)?;
        self.send(request, priority).await.map(|_| ())
    }

    /// One signed `track.scrobble` for the session in `creds`, and what
    /// Last.fm did with it. Sent once: the caller's queue decides about
    /// another try. Last.fm answers a scrobble it turns away with a success
    /// that names why (see the models file), so a delivered request is not
    /// always a kept play.
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a key or secret, a
    /// [`ProviderError::Payload`] when a success does not say what became
    /// of the play, otherwise the typed failure of the call.
    pub async fn scrobble(
        &self,
        creds: &LastFmCredentials,
        params: &[(&str, &str)],
        priority: RequestPriority,
    ) -> Result<ScrobbleAnswer, ProviderError> {
        let request = self.call("track.scrobble", creds, params, Signed::Post)?;
        let reply = self.send(request, priority).await?;
        let wire: models::WireScrobbleReply = reply
            .json()
            .inspect_err(|error| note_shape(&error.to_string()))?;
        Ok(scrobble_answer(&wire))
    }

    /// Build one call. Signed calls sort their parameters (excluding
    /// `format` and `callback`), concatenate key plus value, append the
    /// shared secret, and MD5 the result; the session
    /// key rides along as `sk` when one is linked. Reads are GETs, posts
    /// are forms; both go to the API root with its trailing slash.
    fn call(
        &self,
        method: &str,
        creds: &LastFmCredentials,
        params: &[(&str, &str)],
        signed: Signed,
    ) -> Result<Request, ProviderError> {
        if creds.api_key.is_empty() {
            // v2 raises ConfigurationError: a missing key is a configuration
            // failure for this optional source, never a silent skip.
            return Err(not_configured("Last.fm API key is not configured"));
        }
        if signed != Signed::No && creds.shared_secret.is_empty() {
            return Err(not_configured(
                "Last.fm shared secret is required for signed requests",
            ));
        }
        let mut call: Vec<(String, String)> = vec![
            ("method".to_owned(), method.to_owned()),
            ("api_key".to_owned(), creds.api_key.clone()),
            ("format".to_owned(), "json".to_owned()),
        ];
        call.extend(
            params
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
        );
        if signed != Signed::No {
            if let Some(session_key) = creds.session_key.as_deref()
                && !call.iter().any(|(key, _)| key == "sk")
            {
                call.push(("sk".to_owned(), session_key.to_owned()));
            }
            let signature = api_sig(&call, &creds.shared_secret);
            call.push(("api_sig".to_owned(), signature));
        }
        let base = self.base.as_ref().ok_or_else(unusable_base)?;
        let request = if signed == Signed::Post {
            Request::post_form(base, &[], call)
        } else {
            let pairs: Vec<(&str, &str)> = call
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            Request::get(base, &[], &pairs)
        };
        Ok(request.map_err(|_| unusable_base())?.trailing_slash())
    }

    /// Send one call and decode its JSON body. An answer that does not
    /// decode is noted for the request.
    async fn read<T: DeserializeOwned>(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<T, ProviderError> {
        let reply = self.send(request, priority).await?;
        reply
            .json()
            .inspect_err(|error| note_shape(&error.to_string()))
    }

    /// Send one call. An error code Last.fm does not list as an outage is
    /// still noted for the request, as the service answered with one.
    async fn send(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Reply, ProviderError> {
        self.executor
            .send(request, priority)
            .await
            .inspect_err(|error| {
                if matches!(error, ProviderError::BadRequest { .. }) {
                    record_current(SOURCE, IntegrationStatus::Error, true);
                }
            })
    }
}

/// What Last.fm did with one scrobble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrobbleAnswer {
    /// Kept.
    Accepted,
    /// Turned away, for this reason.
    Ignored(IgnoredReason),
}

/// Why Last.fm turned a scrobble away: its `ignoredMessage` code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoredReason {
    /// 1: the artist is filtered.
    ArtistIgnored,
    /// 2: the track is filtered.
    TrackIgnored,
    /// 3: the play time is too far in the past.
    TooOld,
    /// 4: the play time is too far in the future.
    TooNew,
    /// 5: the account's daily scrobble limit is reached.
    DailyLimit,
    /// Any other code, or none given while nothing was accepted.
    Other(i64),
}

/// Read one decoded `track.scrobble` answer: accepted when Last.fm counts
/// it, else the first scrobble's ignored code.
fn scrobble_answer(wire: &models::WireScrobbleReply) -> ScrobbleAnswer {
    if wire.scrobbles.counts.accepted.value().unwrap_or(0) > 0 {
        return ScrobbleAnswer::Accepted;
    }
    let code = wire
        .scrobbles
        .scrobble
        .as_ref()
        .and_then(models::OneOrMany::first)
        .and_then(|scrobble| scrobble.ignored_message.as_ref())
        .and_then(|message| message.code.as_ref())
        .and_then(models::Lenient::value)
        .unwrap_or(0);
    ScrobbleAnswer::Ignored(match code {
        1 => IgnoredReason::ArtistIgnored,
        2 => IgnoredReason::TrackIgnored,
        3 => IgnoredReason::TooOld,
        4 => IgnoredReason::TooNew,
        5 => IgnoredReason::DailyLimit,
        other => IgnoredReason::Other(other),
    })
}

/// How one call is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signed {
    /// An unsigned GET.
    No,
    /// A signed GET.
    Yes,
    /// A signed form post.
    Post,
}

/// An answer that did not have the expected shape: the service answered,
/// so it is noted for the request but never counted as an outage.
fn note_shape(cause: &str) {
    tracing::debug!(
        provider = SOURCE,
        cause,
        "Last.fm answer had no usable shape"
    );
    record_current(SOURCE, IntegrationStatus::Error, true);
}

/// A decoded answer missing what the call promises, noted for the request.
fn shape(message: &str) -> ProviderError {
    note_shape(message);
    ProviderError::Payload {
        provider: SOURCE,
        kind: PayloadKind::Contract,
        message: short(message),
    }
}

fn not_configured(message: &str) -> ProviderError {
    ProviderError::NotConfigured {
        provider: SOURCE,
        message: message.to_owned(),
    }
}

fn unusable_base() -> ProviderError {
    ProviderError::Invalid {
        provider: SOURCE,
        reason: "the Last.fm address is not usable",
    }
}

/// Build the call signature: sort parameters excluding `format` and
/// `callback`, concatenate key plus value, append the shared secret, MD5 the
/// result.
pub fn api_sig(params: &[(String, String)], shared_secret: &str) -> String {
    let mut filtered: Vec<(&str, &str)> = params
        .iter()
        .filter(|(key, _)| key != "format" && key != "callback")
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    filtered.sort_by(|left, right| left.0.cmp(right.0));
    let mut signed = String::new();
    for (key, value) in filtered {
        signed.push_str(key);
        signed.push_str(value);
    }
    signed.push_str(shared_secret);
    format!("{:x}", md5::compute(signed.as_bytes()))
}

/// A count, 0 when Last.fm sent none or sent text that is not a number.
fn count(value: Option<&models::Lenient>) -> i64 {
    value.and_then(models::Lenient::value).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scrobble_answer_says_whether_the_play_was_kept() {
        let read = |body: &str| {
            serde_json::from_str::<models::WireScrobbleReply>(body)
                .map(|wire| scrobble_answer(&wire))
                .ok()
        };
        assert_eq!(
            read(r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#),
            Some(ScrobbleAnswer::Accepted)
        );
        assert_eq!(
            read(
                r##"{"scrobbles":{"scrobble":{"ignoredMessage":{"code":"5","#text":"Daily scrobble limit exceeded"}},"@attr":{"accepted":"0","ignored":"1"}}}"##
            ),
            Some(ScrobbleAnswer::Ignored(IgnoredReason::DailyLimit))
        );
        assert_eq!(
            read(
                r#"{"scrobbles":{"scrobble":[{"ignoredMessage":{"code":3}}],"@attr":{"accepted":0,"ignored":1}}}"#
            ),
            Some(ScrobbleAnswer::Ignored(IgnoredReason::TooOld))
        );
        assert_eq!(read(r#"{"scrobbles":{}}"#), None, "no count, no answer");
        assert_eq!(read(r#"{"status":"ok"}"#), None);
    }

    #[test]
    fn envelope_code_reads_pro_required_and_error_4_and_rejects_plain_text() {
        assert_eq!(
            envelope_code(br#"{"message":"Pro Required","error":33}"#),
            Some(Some(ERROR_PRO_REQUIRED))
        );
        assert_eq!(
            envelope_code(
                br#"{"error":4,"message":"Unauthorized Token - This token has not been issued"}"#
            ),
            Some(Some(ERROR_INVALID_TOKEN))
        );
        assert_eq!(envelope_code(b"Unauthorized"), None);
    }
}
