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

mod dispatch;
#[cfg(test)]
mod tests;

pub use self::dispatch::Executor;

use std::{path::Path, time::Duration};

use droppedneedle_kernel::http_client::{
    BodyError, FileBodyError, HttpClientFactory, is_always_blocked_ip, is_card_feed_lookup_error,
    is_lan_lookup_error, is_public_ip, is_public_lookup_error, keep_lan_address, read_capped,
    read_capped_to, url_is_always_blocked_literal, url_is_non_lan_literal,
    url_is_non_public_literal,
};
use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;

pub use reqwest::Url;

use crate::error::{PayloadKind, ProviderError, TransportKind, retry_delay_from_headers};

/// Longest a page's call waits for each request it sends, a cooldown and
/// the queue ahead of it included; the bound is per request, so a retry
/// gets its own. Past it the call fails at once and the page answers from
/// what it has. An image fetch is turned down only by a cooldown longer
/// than this.
pub const USER_COOLDOWN_WAIT: Duration = Duration::from_millis(2500);

/// How long a provider rests after a run of failed calls.
pub const FAILURE_COOLDOWN: Duration = Duration::from_secs(30);

/// Longest log or error text kept from a decoder.
const MAX_MESSAGE: usize = 200;

/// The request method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    /// GET.
    Get,
    /// POST.
    Post,
    /// DELETE.
    Delete,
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
    pub(super) url: Url,
    pub(crate) headers: Vec<(&'static str, String)>,
    pub(crate) body: Body,
    pub(super) idempotent: bool,
    pub(super) max_body: Option<usize>,
    pub(super) large: Option<(usize, Duration)>,
    pub(super) redirects: Redirects,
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

    /// A POST with an empty body to `segments` under `base` (Sonos
    /// subscriptions require no body). Not idempotent unless marked so.
    ///
    /// # Errors
    ///
    /// [`NotABase`] when `base` cannot carry a path.
    pub fn post_empty(base: &Url, segments: &[&str]) -> Result<Self, NotABase> {
        Ok(Self::new(Method::Post, under(base, segments)?, Body::Empty))
    }

    /// A DELETE with an empty body to `segments` under `base`.
    ///
    /// # Errors
    ///
    /// [`NotABase`] when `base` cannot carry a path.
    pub fn delete_empty(base: &Url, segments: &[&str]) -> Result<Self, NotABase> {
        Ok(Self::new(
            Method::Delete,
            under(base, segments)?,
            Body::Empty,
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
    pub(super) provider: &'static str,
    pub(super) status: u16,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
    pub(super) peer_public: Option<bool>,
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
            Method::Delete => reqwest::Method::DELETE,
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
