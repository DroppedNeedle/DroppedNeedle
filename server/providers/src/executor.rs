//! The one way a provider request goes out.
//!
//! An [`Executor`] belongs to one row of the rate table and sends every
//! request of that row: it paces through the row's limiter at the
//! caller's priority, sends with a deadline, reads the body under a cap,
//! classifies the answer, retries what may be retried inside a budget,
//! turns `Retry-After` into a cooldown on the limiter, counts every
//! request it sends on the row, and records the outcome once for service
//! health and the request's degradation notes.
//! What differs per provider is a [`Spec`] beside its client.
//!
//! Transport errors carry only a [`TransportKind`]: the URL, which can
//! hold a key in its path or query, never reaches an error or a log line.

use std::{path::Path, sync::Arc, time::Duration};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::http_client::{
    BodyError, FileBodyError, HttpClientFactory, is_always_blocked_ip, is_card_feed_lookup_error,
    is_lan_lookup_error, is_public_ip, is_public_lookup_error, keep_lan_address, read_capped,
    read_capped_to, url_is_always_blocked_literal, url_is_non_lan_literal,
    url_is_non_public_literal,
};
use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use tokio::time::Instant;

pub use reqwest::Url;

use crate::calls::CallOutcome;
use crate::degradation::{IntegrationStatus, record_current};
use crate::error::{PayloadKind, ProviderError, TransportKind, retry_delay_from_headers};
use crate::health::{self, ServiceHealth};
use crate::limiter::{RateLimiter, Refused, RequestPriority};

/// Longest a page's call waits for each request it sends, a cooldown and
/// the queue ahead of it included; the bound is per request, so a retry
/// gets its own. Past it the call fails at once and the page answers from
/// what it has. An image fetch is turned down only by a cooldown longer
/// than this.
pub const USER_COOLDOWN_WAIT: Duration = Duration::from_millis(2500);

/// How long a provider rests after a run of failed calls.
pub const FAILURE_COOLDOWN: Duration = Duration::from_secs(30);

/// Failed calls in a row before the provider rests, unless its health
/// entry waits for more.
const FAILURE_RUN: usize = 5;

/// Longest log or error text kept from a decoder.
const MAX_MESSAGE: usize = 200;

/// The headers an answer keeps; the rest are dropped at the wire.
const KEPT_HEADERS: [&str; 5] = [
    "content-type",
    "location",
    "retry-after",
    "ratelimit-reset",
    "rate-limit-reset",
];

/// The request method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    /// GET.
    Get,
    /// POST.
    Post,
}

/// What a request carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// Nothing.
    Empty,
    /// URL-encoded form pairs.
    Form(Vec<(String, String)>),
    /// A JSON document.
    Json(Vec<u8>),
}

/// What happens when a provider answers with a redirect.
#[derive(Debug, Clone, Copy)]
pub enum Redirects {
    /// A 3xx is [`ProviderError::Redirect`].
    Refuse,
    /// The 3xx comes back as a [`Reply`] for the client to judge, with its
    /// `location` header.
    Return,
    /// Followed while its rule allows, without another token.
    Follow(&'static RedirectRule),
}

/// Which hops a followed redirect may take.
#[derive(Debug)]
pub struct RedirectRule {
    /// Hops followed at most per request.
    pub max_hops: usize,
    /// Where a hop from the first URL toward the second goes: the URL to
    /// fetch, or `None` to refuse the hop.
    pub next: fn(&Url, &Url) -> Option<Url>,
    /// Whether a hop target is another service than the provider (such as
    /// the archive's storage nodes). A target's failure then neither counts
    /// toward the provider's failure rest nor marks it down; a wait it
    /// names still cools the row. Read with the request's first URL and the
    /// hop's target.
    pub foreign: fn(&Url, &Url) -> bool,
}

/// [`RedirectRule::foreign`] for rules whose targets all belong to the
/// provider.
#[must_use]
pub fn never_foreign(_: &Url, _: &Url) -> bool {
    false
}

/// Which peer addresses a request may connect to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PeerPolicy {
    /// Any non-blocked address via the factory's default no-redirect client
    /// (honors configured proxy).
    #[default]
    Any,
    /// Globally routable addresses only, direct (no proxy), DNS-filtered and
    /// verified against `response.remote_addr()`.
    PublicOnly,
    /// Direct (no proxy), DNS-filtered to drop every [`is_always_blocked_ip`]
    /// address, and verified against `response.remote_addr()`; permits public,
    /// private, and loopback services.
    SafeLan,
    /// Private and loopback addresses only (`keep_lan_address`), direct (no
    /// proxy), DNS-filtered and verified against `response.remote_addr()`.
    LanOnly,
}

/// One outgoing request. Built only from a parsed base URL, with path
/// values added as segments, never joined as text.
#[derive(Clone)]
pub struct Request {
    pub(crate) method: Method,
    url: Url,
    pub(crate) headers: Vec<(&'static str, String)>,
    pub(crate) body: Body,
    idempotent: bool,
    max_body: Option<usize>,
    large: Option<(usize, Duration)>,
    redirects: Redirects,
    /// Which peer addresses this request may connect to.
    pub peer_policy: PeerPolicy,
}

impl std::fmt::Debug for Request {
    // The path or query can hold a key, so only the method and host show.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("host", &self.url.host_str())
            .finish_non_exhaustive()
    }
}

impl Request {
    /// A GET of `segments` under `base`, with `query` appended.
    ///
    /// # Errors
    ///
    /// [`NotABase`] when `base` cannot carry a path.
    pub fn get(base: &Url, segments: &[&str], query: &[(&str, &str)]) -> Result<Self, NotABase> {
        let mut url = under(base, segments)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        Ok(Self::new(Method::Get, url, Body::Empty))
    }

    /// A GET of `url` exactly as given: an address a provider's own data
    /// named, already checked by the caller.
    #[must_use]
    pub(crate) fn get_url(url: Url) -> Self {
        Self::new(Method::Get, url, Body::Empty)
    }

    /// A POST of form pairs to `url` exactly as given: an address a
    /// provider's own data named, already checked by the caller.
    #[must_use]
    pub(crate) fn post_form_url(url: Url, form: Vec<(String, String)>) -> Self {
        Self::new(Method::Post, url, Body::Form(form))
    }

    /// A POST of form pairs to `segments` under `base`. Not idempotent
    /// unless marked so.
    ///
    /// # Errors
    ///
    /// [`NotABase`] when `base` cannot carry a path.
    pub fn post_form(
        base: &Url,
        segments: &[&str],
        form: Vec<(String, String)>,
    ) -> Result<Self, NotABase> {
        Ok(Self::new(
            Method::Post,
            under(base, segments)?,
            Body::Form(form),
        ))
    }

    /// A POST of a JSON document to `segments` under `base`. Not
    /// idempotent unless marked so.
    ///
    /// # Errors
    ///
    /// [`NotABase`] when `base` cannot carry a path.
    pub fn post_json(base: &Url, segments: &[&str], json: Vec<u8>) -> Result<Self, NotABase> {
        Ok(Self::new(
            Method::Post,
            under(base, segments)?,
            Body::Json(json),
        ))
    }

    fn new(method: Method, url: Url, body: Body) -> Self {
        Self {
            method,
            url,
            headers: Vec::new(),
            body,
            idempotent: method == Method::Get,
            max_body: None,
            large: None,
            redirects: Redirects::Refuse,
            peer_policy: PeerPolicy::Any,
        }
    }

    /// Add one header.
    #[must_use]
    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    /// Mark whether sending twice is safe. A read sent as POST says so.
    #[must_use]
    pub fn idempotent(mut self, idempotent: bool) -> Self {
        self.idempotent = idempotent;
        self
    }

    /// Read at most `cap` bytes of the answer; only ever lowers the
    /// provider's cap.
    #[must_use]
    pub fn max_body(mut self, cap: usize) -> Self {
        self.max_body = Some(cap);
        self
    }

    /// Read at most `cap` bytes of the answer, each attempt within
    /// `deadline`, in place of the provider's own limits: for one answer
    /// known to be larger and slower than the rest.
    #[must_use]
    pub(crate) fn large_answer(mut self, cap: usize, deadline: Duration) -> Self {
        self.large = Some((cap, deadline));
        self
    }

    /// End the path with a slash, for a route the provider only serves
    /// that way.
    #[must_use]
    pub fn trailing_slash(mut self) -> Self {
        if let Ok(mut path) = self.url.path_segments_mut() {
            path.pop_if_empty().push("");
        }
        self
    }

    /// How a redirect is handled.
    #[must_use]
    pub fn redirects(mut self, redirects: Redirects) -> Self {
        self.redirects = redirects;
        self
    }

    /// Set the peer-address policy for this request.
    #[must_use]
    pub fn peer_policy(mut self, policy: PeerPolicy) -> Self {
        self.peer_policy = policy;
        self
    }

    /// Send only where an address [`is_public_ip`] keeps, once the caller
    /// knows the answer came from the internet: a hop to the user's
    /// network or a metadata address is refused before it is sent.
    #[must_use]
    pub fn public_only(mut self, public_only: bool) -> Self {
        if public_only {
            self.peer_policy = PeerPolicy::PublicOnly;
        } else if self.peer_policy == PeerPolicy::PublicOnly {
            self.peer_policy = PeerPolicy::Any;
        }
        self
    }

    /// Send direct (no proxy) through the factory's always-blocked-filtered
    /// resolver, keeping LAN and loopback reachable for self-hosted services.
    #[must_use]
    pub fn safe_lan(mut self, safe_lan: bool) -> Self {
        if safe_lan {
            self.peer_policy = PeerPolicy::SafeLan;
        } else if self.peer_policy == PeerPolicy::SafeLan {
            self.peer_policy = PeerPolicy::Any;
        }
        self
    }
}

/// A base address that cannot carry a path (`mailto:`, `data:`), so no
/// request can be built under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the address cannot carry a path")]
pub struct NotABase;

/// `base` with `segments` pushed onto its path.
fn under(base: &Url, segments: &[&str]) -> Result<Url, NotABase> {
    let mut url = base.clone();
    url.set_query(None);
    url.set_fragment(None);
    {
        let mut path = url.path_segments_mut().map_err(|()| NotABase)?;
        path.pop_if_empty();
        path.extend(segments.iter().filter(|segment| !segment.is_empty()));
    }
    Ok(url)
}

/// One provider's behaviour on the wire: a `const` beside its client.
#[derive(Debug)]
pub struct Spec {
    /// The provider name errors carry.
    pub source: &'static str,
    /// The service-health key failures count toward.
    pub health_key: &'static str,
    /// Deadline per attempt, covering the headers and the body.
    pub timeout: Duration,
    /// Largest answer read.
    pub max_body: usize,
    /// The cooldown after a rate limit that named no wait.
    pub retry_after_default: Backoff,
    /// The longest wait a provider may ask for.
    pub retry_after_cap: Duration,
    /// Turns an answer into success or a typed failure;
    /// [`standard_classify`] unless the provider needs its own rules.
    pub classify: fn(&Answer<'_>) -> Result<(), ProviderError>,
}

/// A cooldown chosen when the provider named none.
#[derive(Debug, Clone, Copy)]
pub enum Backoff {
    /// Always this long.
    Fixed(Duration),
    /// Doubling from `base` with each headerless limit in a row, up to
    /// `max`, with jitter.
    Exponential {
        /// The first wait.
        base: Duration,
        /// The longest wait.
        max: Duration,
    },
    /// Doubling from `base` like [`Backoff::Exponential`], jittered upward
    /// (between one and two times the doubled wait), so no rest is shorter
    /// than the doubled wait; never longer than `max`.
    ExponentialAtLeast {
        /// The shortest first wait.
        base: Duration,
        /// The longest wait.
        max: Duration,
    },
}

/// One answer as the classifier sees it, with the kernel clock's time for
/// reading dates in its headers.
#[derive(Debug)]
pub struct Answer<'a> {
    /// What came back.
    pub reply: &'a Reply,
    /// When it came back, as unix seconds from the kernel clock.
    pub now_unix: i64,
}

impl Answer<'_> {
    /// The wait the answer asks for, uncapped.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        retry_delay_from_headers(
            self.reply
                .headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
            self.now_unix,
        )
    }
}

/// The standard status rules: 2xx succeeds, 401, 403, 404, other 4xx,
/// 429, 503 and other 5xx each map to their own variant, and 429 and 503
/// carry the wait the answer names.
pub fn standard_classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    let provider = answer.reply.provider;
    let status = answer.reply.status;
    Err(match status {
        200..=299 => return Ok(()),
        401 => ProviderError::Unauthorized { provider },
        403 => ProviderError::Forbidden { provider },
        404 => ProviderError::NotFound { provider },
        429 => ProviderError::RateLimited {
            provider,
            retry_after: answer.retry_after(),
        },
        503 => ProviderError::Unavailable {
            provider,
            retry_after: answer.retry_after(),
        },
        300..=399 => ProviderError::Redirect { provider, status },
        400..=499 => ProviderError::BadRequest { provider, status },
        _ => ProviderError::Server { provider, status },
    })
}

/// How long MusicBrainz and Cover Art Archive rest after answering with a
/// web page where an API or image reply belongs. 30 s meets the background
/// retry budget so no call retries inside [`Executor::send`], caps sustained
/// traffic at two calls a minute, and stays under the 60 s identify lease.
pub(crate) const WEB_PAGE_REST: Duration = Duration::from_secs(30);

/// Treat a web-page reply as [`ProviderError::Unavailable`] resting the
/// source's own row for `rest`. Rejects 2xx web pages (except 204); when
/// `reject_4xx` is true, also rejects 4xx web pages other than 404 and 429.
pub(crate) fn reject_web_page(
    answer: &Answer<'_>,
    rest: Duration,
    reject_4xx: bool,
) -> Result<(), ProviderError> {
    let status = answer.reply.status();
    let is_page_status = (200..300).contains(&status)
        || (reject_4xx && (400..500).contains(&status) && !matches!(status, 404 | 429));
    if answer.reply.is_web_page() && is_page_status {
        let provider = answer.reply.provider;
        tracing::info!(
            provider,
            status,
            "provider answered with a web page instead of the expected reply"
        );
        return Err(ProviderError::Unavailable {
            provider,
            retry_after: Some(rest),
        });
    }
    Ok(())
}

/// A provider's answer: the status, the headers that matter, the body.
#[derive(Debug, Clone)]
pub struct Reply {
    provider: &'static str,
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    peer_public: Option<bool>,
}

impl Reply {
    /// The provider name carried on this reply.
    #[must_use]
    pub(crate) fn provider(&self) -> &'static str {
        self.provider
    }

    /// The status code.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// One kept header, by lowercase name.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The `content-type` header.
    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    /// Whether the answer is a web page (`text/html` or
    /// `application/xhtml+xml`). A 204 has no body, whatever type it names.
    #[must_use]
    pub fn is_web_page(&self) -> bool {
        self.status != 204
            && self.content_type().is_some_and(|kind| {
                let kind = kind.split(';').next().unwrap_or_default().trim();
                kind.eq_ignore_ascii_case("text/html")
                    || kind.eq_ignore_ascii_case("application/xhtml+xml")
            })
    }

    /// The body.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.body
    }

    /// The body, without copying it.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.body
    }

    /// Whether the answer came from a publicly routable address: `None`
    /// when the wire did not say.
    #[must_use]
    pub fn peer_public(&self) -> Option<bool> {
        self.peer_public
    }

    /// Decode the body as `T`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Payload`] with [`PayloadKind::Decode`] when it does
    /// not decode.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ProviderError> {
        serde_json::from_slice(&self.body).map_err(|error| ProviderError::Payload {
            provider: self.provider,
            kind: PayloadKind::Decode,
            message: decode_failure(&error),
        })
    }
}

/// Where and how an answer failed to decode: the decoder's kind, line and
/// column. Never its text, which can quote values from the answer.
#[must_use]
pub fn decode_failure(error: &serde_json::Error) -> String {
    let kind = match error.classify() {
        serde_json::error::Category::Io => "read error",
        serde_json::error::Category::Syntax => "not JSON",
        serde_json::error::Category::Data => "unexpected shape",
        serde_json::error::Category::Eof => "cut short",
    };
    if error.line() == 0 {
        return kind.to_owned();
    }
    format!("{kind} at line {}, column {}", error.line(), error.column())
}

/// `text` cut to a log-safe length.
#[must_use]
pub fn short(text: &str) -> String {
    text.chars().take(MAX_MESSAGE).collect()
}

/// What the wire hands back for one sent request.
#[derive(Debug, Clone)]
pub struct WireAnswer {
    /// The status code.
    pub status: u16,
    /// Response headers; the executor keeps the ones it reads.
    pub headers: Vec<(String, String)>,
    /// The body, already read under the cap.
    pub body: Vec<u8>,
    /// Whether the answer came from a publicly routable address.
    pub peer_public: Option<bool>,
}

/// Why the wire produced no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Nothing usable came back.
    Transport(TransportKind),
    /// The body passed the cap and was not read.
    TooLarge,
    /// A download's file could not be written.
    Write,
    /// The address or its lookup broke a policy the caller asked for, so
    /// nothing was sent (or its lookup refused every address).
    Refused(&'static str),
}

/// One request ready for the wire.
pub struct Prepared<'a> {
    /// The provider, for the wire's own log line.
    pub provider: &'static str,
    /// The request.
    pub request: &'a Request,
    /// Where it goes: the request's URL, or a followed hop.
    pub url: &'a Url,
    /// The cap the body is read under.
    pub max_body: usize,
    /// Which peer addresses this request may connect to.
    pub peer_policy: PeerPolicy,
}

impl std::fmt::Debug for Prepared<'_> {
    // The path or query can hold a key, so only the provider and host show.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared")
            .field("provider", &self.provider)
            .field("host", &self.url.host_str())
            .finish_non_exhaustive()
    }
}

/// The outside HTTP service. Production sends with reqwest; tests script
/// the answers.
pub trait Wire: Send + Sync {
    /// Send one request, following no redirects, and read its body under
    /// the cap.
    fn send<'a>(&'a self, prepared: Prepared<'a>) -> BoxFuture<'a, Result<WireAnswer, WireError>>;

    /// Send one request, following no redirects, and write a success's
    /// body to `to` under `cap` bytes within `deadline`; any other
    /// answer's body is read under the request's cap, as [`Wire::send`]
    /// reads it. By default the body is read whole through [`Wire::send`]
    /// and then written, which suits a scripted wire; the production wire
    /// streams it.
    fn download<'a>(
        &'a self,
        prepared: Prepared<'a>,
        to: &'a Path,
        (cap, _deadline): (u64, Duration),
    ) -> BoxFuture<'a, Result<WireDownload, WireError>> {
        Box::pin(async move {
            let error_cap = prepared.max_body;
            let answer = self
                .send(Prepared {
                    max_body: usize::try_from(cap).unwrap_or(usize::MAX),
                    ..prepared
                })
                .await?;
            if !(200..300).contains(&answer.status) {
                let mut body = answer.body;
                body.truncate(error_cap);
                return Ok(WireDownload {
                    status: answer.status,
                    headers: answer.headers,
                    written: 0,
                    body,
                });
            }
            tokio::fs::write(to, &answer.body)
                .await
                .map_err(|_| WireError::Write)?;
            Ok(WireDownload {
                status: answer.status,
                headers: answer.headers,
                written: answer.body.len() as u64,
                body: Vec::new(),
            })
        })
    }
}

/// Why a download did not land.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DownloadError {
    /// The provider's answer, or its absence.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// The file could not be written.
    #[error("the download's file could not be written")]
    Write,
}

/// What the wire hands back for one download.
#[derive(Debug, Clone)]
pub struct WireDownload {
    /// The status code.
    pub status: u16,
    /// Response headers; the executor keeps the ones it reads.
    pub headers: Vec<(String, String)>,
    /// Bytes written to the file: a success's whole body.
    pub written: u64,
    /// Any other answer's body, read under the request's cap.
    pub body: Vec<u8>,
}

/// The production wire: the factory's clients that never follow a redirect,
/// since redirects are the executor's job, split by [`PeerPolicy`].
#[derive(Debug, Clone)]
pub struct ReqwestWire {
    client: reqwest::Client,
    public_client: reqwest::Client,
    safe_lan_client: reqwest::Client,
    lan_only_client: reqwest::Client,
}

impl ReqwestWire {
    /// Send through the factory's no-redirect clients.
    #[must_use]
    pub fn new(http: &HttpClientFactory) -> Self {
        Self {
            client: http.no_redirect().clone(),
            public_client: http.public_no_redirect().clone(),
            safe_lan_client: http.safe_lan_no_redirect().clone(),
            lan_only_client: http.lan_no_redirect().clone(),
        }
    }
}

impl ReqwestWire {
    /// Send `prepared` and hand back the response with its status and
    /// headers. A `deadline` replaces the client's own total timeout, for
    /// a body that takes longer to arrive. Always-blocked literals and any
    /// literal disallowed by [`PeerPolicy`] are refused before sending;
    /// restricted policies also filter DNS and fail closed on the connected
    /// peer address.
    async fn respond(
        &self,
        prepared: &Prepared<'_>,
        deadline: Option<Duration>,
    ) -> Result<(reqwest::Response, u16, Vec<(String, String)>), WireError> {
        if url_is_always_blocked_literal(prepared.url) {
            return Err(WireError::Refused("the address is never allowed"));
        }
        match prepared.peer_policy {
            PeerPolicy::Any | PeerPolicy::SafeLan => {}
            PeerPolicy::PublicOnly => {
                if url_is_non_public_literal(prepared.url) {
                    return Err(WireError::Refused("the address is not public"));
                }
            }
            PeerPolicy::LanOnly => {
                if url_is_non_lan_literal(prepared.url) {
                    return Err(WireError::Refused(
                        "plain http requires a local network address",
                    ));
                }
            }
        }
        let method = match prepared.request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
        };
        let client = match prepared.peer_policy {
            PeerPolicy::Any => &self.client,
            PeerPolicy::PublicOnly => &self.public_client,
            PeerPolicy::SafeLan => &self.safe_lan_client,
            PeerPolicy::LanOnly => &self.lan_only_client,
        };
        let mut outgoing = client.request(method, prepared.url.clone());
        for (name, value) in &prepared.request.headers {
            outgoing = outgoing.header(*name, value.as_str());
        }
        outgoing = match &prepared.request.body {
            Body::Empty => outgoing,
            Body::Form(pairs) => outgoing.form(pairs),
            Body::Json(json) => outgoing
                .header("content-type", "application/json")
                .body(json.clone()),
        };
        if let Some(deadline) = deadline {
            outgoing = outgoing.timeout(deadline);
        }
        let response = outgoing.send().await.map_err(|error| {
            match prepared.peer_policy {
                PeerPolicy::PublicOnly if is_public_lookup_error(&error) => {
                    return WireError::Refused("the name has no public address");
                }
                PeerPolicy::SafeLan if is_card_feed_lookup_error(&error) => {
                    return WireError::Refused("the address is never allowed");
                }
                PeerPolicy::LanOnly if is_lan_lookup_error(&error) => {
                    return WireError::Refused("plain http requires a local network address");
                }
                _ => {}
            }
            let kind = if error.is_timeout() {
                TransportKind::Timeout
            } else if error.is_connect() {
                TransportKind::Connect
            } else {
                TransportKind::Other
            };
            tracing::debug!(
                provider = prepared.provider,
                cause = droppedneedle_kernel::http_client::transport_error(error),
                "provider request failed"
            );
            WireError::Transport(kind)
        })?;
        match prepared.peer_policy {
            PeerPolicy::Any => {}
            PeerPolicy::PublicOnly => {
                if !response
                    .remote_addr()
                    .is_some_and(|peer| is_public_ip(peer.ip()))
                {
                    return Err(WireError::Refused("the address is not public"));
                }
            }
            PeerPolicy::SafeLan => {
                if !response
                    .remote_addr()
                    .is_some_and(|peer| !is_always_blocked_ip(peer.ip()))
                {
                    return Err(WireError::Refused("the address is never allowed"));
                }
            }
            PeerPolicy::LanOnly => {
                if !response
                    .remote_addr()
                    .is_some_and(|peer| keep_lan_address(peer.ip()))
                {
                    return Err(WireError::Refused(
                        "plain http requires a local network address",
                    ));
                }
            }
        }
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
            })
            .collect();
        Ok((response, status, headers))
    }
}

/// A body that could not be read, for `provider`'s answer.
fn unread(provider: &'static str, error: BodyError) -> WireError {
    match error {
        BodyError::TooLarge => WireError::TooLarge,
        BodyError::Transport(cause) => {
            tracing::debug!(provider, cause, "provider answer broke off");
            WireError::Transport(TransportKind::Other)
        }
    }
}

impl Wire for ReqwestWire {
    fn send<'a>(&'a self, prepared: Prepared<'a>) -> BoxFuture<'a, Result<WireAnswer, WireError>> {
        Box::pin(async move {
            let deadline = prepared.request.large.map(|(_, deadline)| deadline);
            let (response, status, headers) = self.respond(&prepared, deadline).await?;
            let peer_public = response
                .remote_addr()
                .map(|address| is_public_ip(address.ip()));
            let body = read_capped(response, prepared.max_body)
                .await
                .map_err(|error| unread(prepared.provider, error))?;
            Ok(WireAnswer {
                status,
                headers,
                body,
                peer_public,
            })
        })
    }

    fn download<'a>(
        &'a self,
        prepared: Prepared<'a>,
        to: &'a Path,
        (cap, deadline): (u64, Duration),
    ) -> BoxFuture<'a, Result<WireDownload, WireError>> {
        Box::pin(async move {
            let (response, status, headers) = self.respond(&prepared, Some(deadline)).await?;
            if !(200..300).contains(&status) {
                let body = read_capped(response, prepared.max_body)
                    .await
                    .map_err(|error| unread(prepared.provider, error))?;
                return Ok(WireDownload {
                    status,
                    headers,
                    written: 0,
                    body,
                });
            }
            let mut file = tokio::fs::File::create(to)
                .await
                .map_err(|_| WireError::Write)?;
            let written = read_capped_to(response, cap, &mut file)
                .await
                .map_err(|error| match error {
                    FileBodyError::TooLarge => WireError::TooLarge,
                    FileBodyError::Transport(cause) => {
                        unread(prepared.provider, BodyError::Transport(cause))
                    }
                    FileBodyError::Write(_) => WireError::Write,
                })?;
            file.sync_all().await.map_err(|_| WireError::Write)?;
            Ok(WireDownload {
                status,
                headers,
                written,
                body: Vec::new(),
            })
        })
    }
}

/// How many tries a call gets and how long it may take, by priority.
struct Budget {
    attempts: u32,
    total: Duration,
}

impl Budget {
    fn for_priority(priority: RequestPriority) -> Self {
        if priority.is_user_facing() {
            Self {
                attempts: 2,
                total: USER_COOLDOWN_WAIT,
            }
        } else {
            Self {
                attempts: 3,
                total: Duration::from_secs(30),
            }
        }
    }
}

/// What one attempt saw besides its outcome, kept when it fails.
#[derive(Default)]
struct Seen {
    /// Body bytes read.
    body_bytes: u64,
    /// Whether the last hop went to a foreign target.
    foreign: bool,
    /// The last answer's status; zero when none came.
    status: u16,
}

impl Seen {
    /// Whether a wait belongs to this row alone: a foreign target's is not
    /// the provider's, and only a 429 or a 503 asks for one, so after any
    /// other answer the wait is our own pick.
    fn own_rest(&self) -> bool {
        self.foreign || !matches!(self.status, 429 | 503)
    }
}

/// Sends one rate row's requests. Built once inside the providers and
/// shared by every caller of that row.
#[derive(Clone)]
pub struct Executor {
    spec: &'static Spec,
    limiter: Arc<RateLimiter>,
    wire: Arc<dyn Wire>,
    health: Arc<ServiceHealth>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("source", &self.spec.source)
            .finish_non_exhaustive()
    }
}

impl Executor {
    /// An executor for `spec`, pacing through `limiter`.
    #[must_use]
    pub fn new(
        spec: &'static Spec,
        limiter: Arc<RateLimiter>,
        wire: Arc<dyn Wire>,
        health: Arc<ServiceHealth>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            spec,
            limiter,
            wire,
            health,
            clock,
        }
    }

    /// The limiter this executor paces through.
    #[must_use]
    pub fn limiter(&self) -> &RateLimiter {
        &self.limiter
    }

    /// This executor's limiter, wire, health and clock under a different
    /// wire `spec` (for a probe that classifies statuses differently).
    #[must_use]
    pub(crate) fn with_spec(&self, spec: &'static Spec) -> Self {
        Self {
            spec,
            limiter: Arc::clone(&self.limiter),
            wire: Arc::clone(&self.wire),
            health: Arc::clone(&self.health),
            clock: Arc::clone(&self.clock),
        }
    }

    /// Now, in milliseconds, from the clock this executor reads.
    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// Send `request` at `priority`.
    ///
    /// # Errors
    ///
    /// The typed failure of the last attempt, or
    /// [`ProviderError::RateLimited`] at once, with the wait, when a page's
    /// call would not get a request within [`USER_COOLDOWN_WAIT`], or an
    /// image fetch meets a longer cooldown.
    pub async fn send(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Reply, ProviderError> {
        // An image fetch is not bounded here: its callers bound the
        // person's wait themselves and keep fetching, so it is turned down
        // only during a long cooldown.
        let cooling = self.limiter.cooling_for();
        if priority == RequestPriority::ImageFetch && cooling > USER_COOLDOWN_WAIT {
            return Err(self.decline(cooling));
        }
        // If a caller drops `send` mid-retry (for instance under an outer
        // timeout) after an attempt already timed out or hit a breaker error,
        // still record that failure on ServiceHealth and the limiter.
        struct PendingFailure<'a> {
            executor: &'a Executor,
            record_on_drop: bool,
        }
        impl Drop for PendingFailure<'_> {
            fn drop(&mut self) {
                if self.record_on_drop {
                    self.executor
                        .health
                        .record_failure(self.executor.spec.health_key, std::time::Instant::now());
                    if self
                        .executor
                        .run_reached(self.executor.limiter.note_failure())
                    {
                        self.executor.limiter.cool_down(FAILURE_COOLDOWN);
                    }
                }
            }
        }
        let mut pending = PendingFailure {
            executor: self,
            record_on_drop: false,
        };
        let budget = Budget::for_priority(priority);
        let mut first_sent: Option<Instant> = None;
        let mut last_error: Option<ProviderError> = None;
        let mut off_host = false;
        let mut attempt = 1;
        loop {
            // A page's request never queues longer than this.
            let within = (priority == RequestPriority::UserInitiated).then_some(USER_COOLDOWN_WAIT);
            let slot = match within {
                Some(within) => self.limiter.acquire_slot_within(priority, within).await,
                None => self
                    .limiter
                    .acquire_slot(priority)
                    .await
                    .map_err(Refused::from),
            };
            let slot = match slot {
                Ok(slot) => slot,
                Err(Refused::TooLong { wait }) => {
                    pending.record_on_drop = false;
                    return Err(match last_error {
                        Some(error) if off_host => self.finish_off_host(error),
                        Some(error) => self.finish(error),
                        None => self.decline(wait),
                    });
                }
                Err(Refused::OverCapacity(_)) => {
                    pending.record_on_drop = false;
                    return Err(ProviderError::Invalid {
                        provider: self.spec.source,
                        reason: "the rate row grants no requests",
                    });
                }
            };
            let sent = *first_sent.get_or_insert_with(Instant::now);
            let (outcome, seen) = self.attempt(&request, priority).await;
            // The slot and the token are never held through a sleep.
            drop(slot);
            let error = match outcome {
                Ok(reply) => {
                    pending.record_on_drop = false;
                    self.limiter.clear_headerless_limits();
                    self.answered(None);
                    return Ok(reply);
                }
                Err(error) => {
                    off_host = seen.foreign;
                    let error = self.cap_wait(error);
                    self.rest_after(&error, seen.own_rest());
                    error
                }
            };
            let wait = if request.idempotent && error.is_retriable() && attempt < budget.attempts {
                let wait = error
                    .retry_after()
                    .unwrap_or_else(|| backoff(attempt))
                    .max(self.limiter.cooling_for());
                (sent.elapsed() + wait < budget.total).then_some(wait)
            } else {
                None
            };
            let Some(wait) = wait else {
                pending.record_on_drop = false;
                return Err(if off_host {
                    self.finish_off_host(error)
                } else {
                    self.finish(error)
                });
            };
            pending.record_on_drop = !off_host && error.trips_breaker();
            last_error = Some(error);
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }

    /// Send `request` once at `priority` and write a success's body to `to`
    /// as it arrives, under `cap` bytes and within `deadline`: for a file
    /// too large to hold in memory. Paced, counted, classified and recorded
    /// for service health as [`Executor::send`] does; never retried here, and
    /// no redirect is followed. `cool_down` reads an answer, a refusal
    /// included, for a wait the provider asks for, which rests the row as
    /// its other calls do. Answers the bytes written; after a failure the
    /// caller removes what was written.
    ///
    /// # Errors
    ///
    /// [`DownloadError::Provider`] with the typed failure of the call, or
    /// [`DownloadError::Write`] when the file could not be written.
    pub async fn download(
        &self,
        request: Request,
        priority: RequestPriority,
        to: &Path,
        (cap, deadline): (u64, Duration),
        cool_down: fn(&Reply) -> Option<Duration>,
    ) -> Result<u64, DownloadError> {
        let provider = self.spec.source;
        let Ok(slot) = self.limiter.acquire_slot(priority).await else {
            return Err(DownloadError::Provider(ProviderError::Invalid {
                provider,
                reason: "the rate row grants no requests",
            }));
        };
        let fetched = tokio::time::timeout(
            deadline,
            self.wire.download(
                Prepared {
                    provider,
                    request: &request,
                    url: &request.url,
                    max_body: self.spec.max_body,
                    peer_policy: request.peer_policy,
                },
                to,
                (cap, deadline),
            ),
        )
        .await
        .unwrap_or(Err(WireError::Transport(TransportKind::Timeout)));
        drop(slot);
        let mut seen = Seen::default();
        let outcome = match fetched {
            Err(WireError::Write) => {
                self.limiter.record_call(priority, CallOutcome::Failed, 0);
                return Err(DownloadError::Write);
            }
            Err(error) => Err(wire_failure(provider, error, cap)),
            Ok(got) => {
                let reply = Reply {
                    provider,
                    status: got.status,
                    headers: got
                        .headers
                        .into_iter()
                        .filter(|(name, _)| kept(name))
                        .collect(),
                    body: got.body,
                    peer_public: None,
                };
                seen.body_bytes = got.written.saturating_add(reply.body.len() as u64);
                seen.status = reply.status;
                if let Some(wait) = cool_down(&reply) {
                    self.limiter.cool_down(wait.min(self.spec.retry_after_cap));
                }
                if (300..400).contains(&reply.status) {
                    Err(ProviderError::Redirect {
                        provider,
                        status: reply.status,
                    })
                } else {
                    (self.spec.classify)(&Answer {
                        reply: &reply,
                        now_unix: self.clock.now_unix(),
                    })
                    .and_then(|()| {
                        // A refusal the hook passed back for its headers.
                        if (200..300).contains(&reply.status) {
                            Ok(got.written)
                        } else {
                            standard_classify(&Answer {
                                reply: &reply,
                                now_unix: self.clock.now_unix(),
                            })
                            .map(|()| got.written)
                        }
                    })
                }
            }
        };
        self.limiter
            .record_call(priority, CallOutcome::of(&outcome), seen.body_bytes);
        match outcome {
            Ok(written) => {
                self.limiter.clear_headerless_limits();
                self.answered(None);
                Ok(written)
            }
            Err(error) => {
                let error = self.cap_wait(error);
                self.rest_after(&error, seen.own_rest());
                Err(DownloadError::Provider(self.finish(error)))
            }
        }
    }

    /// Turn down a person's call whose turn is `wait` away, without
    /// sending. A local decline is quiet: it is no failure of the provider.
    fn decline(&self, wait: Duration) -> ProviderError {
        let declined = ProviderError::RateLimited {
            provider: self.spec.source,
            retry_after: Some(wait),
        };
        tracing::debug!(provider = self.spec.source, error = %declined, "provider call declined");
        record_current(self.spec.source, IntegrationStatus::Error, false);
        declined
    }

    /// One attempt, redirects included, inside the spec's deadline, counted
    /// on the row with the body bytes it read.
    async fn attempt(
        &self,
        request: &Request,
        priority: RequestPriority,
    ) -> (Result<Reply, ProviderError>, Seen) {
        let mut seen = Seen::default();
        let deadline = request
            .large
            .map_or(self.spec.timeout, |(_, deadline)| deadline);
        let outcome = tokio::time::timeout(deadline, self.exchange(request, &mut seen))
            .await
            .unwrap_or(Err(ProviderError::Transport {
                provider: self.spec.source,
                kind: TransportKind::Timeout,
            }));
        self.limiter
            .record_call(priority, CallOutcome::of(&outcome), seen.body_bytes);
        (outcome, seen)
    }

    async fn exchange(&self, request: &Request, seen: &mut Seen) -> Result<Reply, ProviderError> {
        let provider = self.spec.source;
        let max_body = match (request.large, request.max_body) {
            (Some((cap, _)), _) => cap,
            (None, Some(cap)) => cap.min(self.spec.max_body),
            (None, None) => self.spec.max_body,
        };
        let mut url = request.url.clone();
        let mut hops = 0;
        let mut peer_policy = request.peer_policy;
        loop {
            if peer_policy == PeerPolicy::PublicOnly && url_is_non_public_literal(&url) {
                return Err(ProviderError::Invalid {
                    provider,
                    reason: "the address is not public",
                });
            }
            if peer_policy == PeerPolicy::LanOnly && url_is_non_lan_literal(&url) {
                return Err(ProviderError::Invalid {
                    provider,
                    reason: "plain http requires a local network address",
                });
            }
            let answer = self
                .wire
                .send(Prepared {
                    provider,
                    request,
                    url: &url,
                    max_body,
                    peer_policy,
                })
                .await;
            let raw = answer.map_err(|error| wire_failure(provider, error, max_body as u64))?;
            seen.body_bytes = seen.body_bytes.saturating_add(raw.body.len() as u64);
            if raw.peer_public == Some(true) {
                peer_policy = PeerPolicy::PublicOnly;
            }
            let reply = Reply {
                provider,
                status: raw.status,
                headers: raw
                    .headers
                    .into_iter()
                    .filter(|(name, _)| kept(name))
                    .collect(),
                body: raw.body,
                peer_public: raw.peer_public,
            };
            if (300..400).contains(&reply.status) {
                match request.redirects {
                    Redirects::Refuse => {
                        return Err(ProviderError::Redirect {
                            provider,
                            status: reply.status,
                        });
                    }
                    Redirects::Return => return Ok(reply),
                    Redirects::Follow(rule) => {
                        let Some(location) = reply
                            .header("location")
                            .and_then(|location| url.join(location).ok())
                        else {
                            return Err(contract(provider, "a redirect without a usable location"));
                        };
                        if hops >= rule.max_hops {
                            return Err(contract(provider, "too many redirects"));
                        }
                        let Some(next) = (rule.next)(&url, &location) else {
                            return Err(ProviderError::Redirect {
                                provider,
                                status: reply.status,
                            });
                        };
                        if (peer_policy == PeerPolicy::PublicOnly
                            && url_is_non_public_literal(&next))
                            || (peer_policy == PeerPolicy::LanOnly && url_is_non_lan_literal(&next))
                        {
                            return Err(ProviderError::Redirect {
                                provider,
                                status: reply.status,
                            });
                        }
                        hops += 1;
                        seen.foreign = (rule.foreign)(&request.url, &next);
                        url = next;
                        continue;
                    }
                }
            }
            let verdict = (self.spec.classify)(&Answer {
                reply: &reply,
                now_unix: self.clock.now_unix(),
            });
            seen.status = reply.status;
            return verdict.map(|()| reply);
        }
    }

    /// Hold every wait the provider asked for to the spec's cap.
    fn cap_wait(&self, error: ProviderError) -> ProviderError {
        let cap = |wait: Option<Duration>| wait.map(|wait| wait.min(self.spec.retry_after_cap));
        match error {
            ProviderError::RateLimited {
                provider,
                retry_after,
            } => ProviderError::RateLimited {
                provider,
                retry_after: cap(retry_after),
            },
            ProviderError::Unavailable {
                provider,
                retry_after,
            } => ProviderError::Unavailable {
                provider,
                retry_after: cap(retry_after),
            },
            other => other,
        }
    }

    /// Rest the row for the wait `error` carries, and the rows resting with
    /// it unless the wait is this row's `own`.
    fn rest_after(&self, error: &ProviderError, own: bool) {
        let Some(delay) = self.cooldown_after(error) else {
            return;
        };
        if own {
            self.limiter.cool_down(delay);
        } else {
            self.limiter.cool_down_shared(delay);
        }
    }

    /// The cooldown one failure sets on the limiter: the wait it names, or
    /// the spec's default for a rate limit that named none.
    fn cooldown_after(&self, error: &ProviderError) -> Option<Duration> {
        if let Some(wait) = error.retry_after() {
            return Some(wait);
        }
        if !matches!(error, ProviderError::RateLimited { .. }) {
            return None;
        }
        Some(match self.spec.retry_after_default {
            Backoff::Fixed(wait) => wait,
            Backoff::Exponential { base, max } => {
                let run = self.limiter.note_headerless_limit();
                let doubled = base.saturating_mul(1u32 << run.saturating_sub(1).min(10));
                doubled.min(max).mul_f64(0.5 + 0.5 * unit_random())
            }
            Backoff::ExponentialAtLeast { base, max } => {
                let run = self.limiter.note_headerless_limit();
                let doubled = base.saturating_mul(1u32 << run.saturating_sub(1).min(10));
                doubled.mul_f64(1.0 + unit_random()).min(max)
            }
        })
    }

    /// Whether a run of `run` failed calls rests the provider: five, or
    /// more where its health entry waits for more.
    fn run_reached(&self, run: u32) -> bool {
        let threshold = health::threshold(self.spec.health_key)
            .unwrap_or(FAILURE_RUN)
            .max(FAILURE_RUN);
        usize::try_from(run).unwrap_or(usize::MAX) >= threshold
    }

    /// Whether the provider is resting after a run of failed calls (an
    /// outage), rather than after a wait it asked for.
    #[must_use]
    pub fn resting_after_failures(&self) -> bool {
        !self.limiter.cooling_for().is_zero() && self.run_reached(self.limiter.failure_run())
    }

    /// Record a call the provider answered without a failure that counts
    /// against it.
    fn answered(&self, error: Option<&ProviderError>) {
        self.health.record_success(self.spec.health_key);
        self.limiter.note_answer();
        if let Some(error) = error {
            tracing::debug!(provider = self.spec.source, %error, "provider call refused");
        }
    }

    /// Hand back the last error of a call whose last hop went to a foreign
    /// target: a failure there is logged but recorded nothing against this
    /// provider; anything else is finished as usual.
    fn finish_off_host(&self, error: ProviderError) -> ProviderError {
        if !error.trips_breaker() {
            return self.finish(error);
        }
        tracing::warn!(provider = self.spec.source, %error, "provider redirect target failed");
        error
    }

    /// Record the final failure once, and hand it back.
    fn finish(&self, error: ProviderError) -> ProviderError {
        let provider = self.spec.source;
        if error.trips_breaker() {
            self.health
                .record_failure(self.spec.health_key, std::time::Instant::now());
            if self.run_reached(self.limiter.note_failure()) {
                self.limiter.cool_down(FAILURE_COOLDOWN);
            }
            tracing::warn!(provider, %error, "provider call failed");
        } else {
            self.answered(Some(&error));
        }
        if error.trips_breaker()
            || matches!(
                error,
                ProviderError::Payload { .. } | ProviderError::Disabled { .. }
            )
        {
            record_current(provider, IntegrationStatus::Error, error.is_deterministic());
        }
        error
    }
}

/// A wire failure as the provider failure it reads as: a body over
/// `max_body`, or no usable answer.
fn wire_failure(provider: &'static str, error: WireError, max_body: u64) -> ProviderError {
    match error {
        WireError::Transport(kind) => ProviderError::Transport { provider, kind },
        WireError::TooLarge => ProviderError::Payload {
            provider,
            kind: PayloadKind::TooLarge,
            message: format!("larger than {max_body} bytes"),
        },
        WireError::Refused(reason) => ProviderError::Invalid { provider, reason },
        // Only a download writes a file, and it reads this variant itself.
        WireError::Write => ProviderError::Transport {
            provider,
            kind: TransportKind::Other,
        },
    }
}

fn contract(provider: &'static str, message: &str) -> ProviderError {
    ProviderError::Payload {
        provider,
        kind: PayloadKind::Contract,
        message: message.to_owned(),
    }
}

fn kept(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    KEPT_HEADERS.contains(&name.as_str()) || name.starts_with("x-ratelimit-")
}

/// Wait before attempt `attempt + 1`: half a second doubling, at most five
/// seconds, with jitter between half and one and a half times.
fn backoff(attempt: u32) -> Duration {
    let base = Duration::from_millis(500).saturating_mul(1u32 << attempt.saturating_sub(1).min(4));
    base.min(Duration::from_secs(5))
        .mul_f64(0.5 + unit_random())
}

/// A random number in `[0, 1)`; one half when the system has none to give.
fn unit_random() -> f64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.5;
    }
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    const CAP: usize = 64 * 1024;

    /// Answer one request with `head` and then `body_bytes` of filler.
    async fn serve_once(head: &'static str, body_bytes: usize) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0, "client closed before sending headers");
                raw.extend_from_slice(&chunk[..read]);
            }
            // The client hangs up once it has seen too much, so a failed
            // write here is the refusal working.
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(&vec![b' '; body_bytes]).await;
        });
        Url::parse(&format!("http://{address}/cover")).unwrap()
    }

    async fn send_with_policy(
        wire: &ReqwestWire,
        url: &Url,
        peer_policy: PeerPolicy,
    ) -> Result<WireAnswer, WireError> {
        let request = Request::get(url, &[], &[])
            .unwrap()
            .peer_policy(peer_policy);
        wire.send(Prepared {
            provider: "test",
            request: &request,
            url,
            max_body: CAP,
            peer_policy,
        })
        .await
    }

    async fn send(wire: &ReqwestWire, url: &Url) -> Result<WireAnswer, WireError> {
        send_with_policy(wire, url, PeerPolicy::Any).await
    }

    /// The real wire never buffers a body past its cap: a declared length
    /// over the cap and a body that streams past it are both refused.
    #[tokio::test]
    async fn a_body_over_the_cap_is_never_buffered_whole() {
        let wire = ReqwestWire::new(&HttpClientFactory::new().unwrap());

        let declared = serve_once("HTTP/1.1 200 OK\r\ncontent-length: 65537\r\n\r\n", 0).await;
        assert!(matches!(
            send(&wire, &declared).await,
            Err(WireError::TooLarge)
        ));

        let streamed = serve_once("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n", CAP + 4096).await;
        assert!(matches!(
            send(&wire, &streamed).await,
            Err(WireError::TooLarge)
        ));
    }

    /// `ReqwestWire` enforces `PeerPolicy` pre-connect literals and DNS/peer
    /// filtering across `PublicOnly`, `SafeLan`, and `LanOnly`.
    #[tokio::test]
    async fn peer_policy_refuses_disallowed_targets_and_allows_loopback_for_lan_policies() {
        let wire = ReqwestWire::new(&HttpClientFactory::new().unwrap());

        for blocked in [
            "http://169.254.169.254/latest",
            "https://169.254.169.254/latest",
            "http://100.100.100.200/latest",
            "https://[fd00:ec2::254]/latest",
            "http://[fe80::1]/",
        ] {
            let url = Url::parse(blocked).unwrap();
            for policy in [
                PeerPolicy::Any,
                PeerPolicy::PublicOnly,
                PeerPolicy::SafeLan,
                PeerPolicy::LanOnly,
            ] {
                assert!(
                    matches!(
                        send_with_policy(&wire, &url, policy).await,
                        Err(WireError::Refused(_))
                    ),
                    "{blocked} under {policy:?} must be refused pre-connect"
                );
            }
        }

        // LanOnly refuses public IP literals before opening any socket.
        for public in ["http://8.8.8.8/token", "http://[2001:4860::8888]/token"] {
            let url = Url::parse(public).unwrap();
            assert!(
                matches!(
                    send_with_policy(&wire, &url, PeerPolicy::LanOnly).await,
                    Err(WireError::Refused(_))
                ),
                "{public} must be refused under LanOnly"
            );
        }

        // SafeLan and LanOnly both reach loopback cleanly; PublicOnly refuses loopback.
        for policy in [PeerPolicy::SafeLan, PeerPolicy::LanOnly] {
            let ok_url = serve_once("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n", 2).await;
            let answer = send_with_policy(&wire, &ok_url, policy)
                .await
                .unwrap_or_else(|e| panic!("loopback under {policy:?} failed: {e:?}"));
            assert_eq!(answer.status, 200);
        }

        let loopback_url = Url::parse("http://127.0.0.1:9/").unwrap();
        assert!(matches!(
            send_with_policy(&wire, &loopback_url, PeerPolicy::PublicOnly).await,
            Err(WireError::Refused(_))
        ));
    }
}
