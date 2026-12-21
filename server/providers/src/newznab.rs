//! Newznab indexers: caps, search and NZB grabs, each indexer on an
//! executor of its own.
//!
//! An indexer is a service on the internet the user signed up to, so
//! every call goes through the executor: paced on the `newznab` row,
//! cooled down by a 429's `Retry-After` or a "request limit reached"
//! answer, and retried inside the caller's budget. Indexers publish no
//! common rate, so each one gets its own bucket of the row's shape, keyed
//! by its id, and keeps it (with its cooldown and its counters) across
//! settings saves.
//!
//! Most indexers also cap API hits and NZB grabs a day, and say how far
//! along they are in `<newznab:apilimits>` on their answers. The client
//! keeps the last counts it read and refuses a call before it is sent once
//! a cap is reached, with the wait until the cap frees up as an honest
//! rate limit. The counts are a rolling day: room comes back a day after
//! the oldest counted call (`apiOldestTime`, `grabOldestTime`). An indexer
//! that names a cap but no oldest time is asked again an hour after it was
//! seen full. A search also stops while grabs are spent, since none of
//! its releases could be fetched. A grab counts against the grab cap
//! before it is sent, and is refused while that cap is reached.
//!
//! A saved indexer whose search or caps call fails (no answer, or a
//! refused key) shows on service health under `newznab`, named, until it
//! answers again. Nothing calls an indexer just to check it.
//!
//! The key is an `apikey` query parameter. It never reaches a log line or
//! an error: the executor shows only the host, and a failure carries only
//! its kind. Wire shapes are in `newznab/models.rs`, the XML reader in
//! `newznab/xml.rs`.

mod models;
mod xml;

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::http_client::{
    SAME_HOST_HOPS, check_web_url, is_public_ip, same_host_redirect, url_is_non_public_literal,
    web_hop,
};
use thiserror::Error;

use crate::client::{parse_base, unusable_base};
use crate::error::{PayloadKind, ProviderError};
use crate::executor::{
    Answer, Backoff, Executor, RedirectRule, Redirects, Request, Spec, USER_COOLDOWN_WAIT, Url,
    Wire, never_foreign, short, standard_classify,
};
use crate::health::ServiceHealth;
use crate::limiter::{RateLimiter, RatePolicy, RequestPriority};
use crate::rates::{self, Rate, RateRow};

use models::{ErrorAnswer, error_answer, parse_apilimits, parse_caps, parse_items, safe_parse};
pub use models::{
    NewznabApiLimits, NewznabCaps, NewznabCategory, NewznabSubcategory, UsenetRelease,
    days_from_civil, other_error_answer, parse_rfc2822_date, release_gone,
};

/// The provider name errors carry, and the rate row every indexer's
/// bucket is shaped from.
pub const SOURCE: &str = "newznab";
/// The most an indexer answer may weigh. A search page is at most a few
/// megabytes even from an indexer that allows 1000 results a page (about
/// 3 KB an item with extended attributes), and a caps document is tens of
/// kilobytes, so 10 MB refuses nothing real.
pub const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
/// The most an NZB may weigh. An NZB lists one segment per posted article:
/// a 2 GB lossless box in 700 KB articles is about 3,000 segments at 200
/// bytes each, under 1 MB, so 50 MB refuses nothing real. It still bounds
/// what one grab holds in memory, since the NZB is handed to SABnzbd from
/// memory.
pub const MAX_NZB_BYTES: usize = 50 * 1024 * 1024;
/// The window an indexer's daily counters cover.
const DAY_SECS: i64 = 86_400;
/// How long a full counter that names no oldest time waits before the
/// indexer is asked again.
const UNSTATED_RESET_SECS: i64 = 3_600;
/// How far into an answer the `<error>` check looks before parsing it.
const ERROR_SNIFF_BYTES: usize = 512;
/// How long a failing indexer shows on service health after its last
/// failed call. Indexers are only called for searches and grabs, never on
/// a timer, so the entry is cleared by the next answer or by this.
const TROUBLE_TTL: Duration = Duration::from_secs(3_600);

/// Newznab on the wire: 30 seconds an attempt, as indexers were given
/// before; an `<error>` naming the key or a reached limit is a refusal or
/// a rate limit even under HTTP 200. A limit that names no wait rests the
/// indexer five minutes, doubling while it repeats, up to an hour. A
/// stated wait is honoured up to a day, the longest a daily cap can hold.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(30),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::ExponentialAtLeast {
        base: Duration::from_secs(300),
        max: Duration::from_secs(3_600),
    },
    retry_after_cap: Duration::from_secs(86_400),
    classify,
};

/// An NZB grab: the same rules as the API, with the room an NZB needs.
static GRAB_SPEC: Spec = Spec {
    timeout: Duration::from_secs(60),
    max_body: MAX_NZB_BYTES,
    classify: classify_grab,
    ..SPEC
};

/// The status rules, then the `<error>` an indexer sends under 200.
fn classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    standard_classify(answer)?;
    let body = answer.reply.bytes();
    let head = String::from_utf8_lossy(&body[..body.len().min(ERROR_SNIFF_BYTES)]);
    if !head.contains("<error") {
        return Ok(());
    }
    let Ok(root) = safe_parse(body) else {
        return Ok(());
    };
    match error_answer(&root) {
        Some(ErrorAnswer::Key) => Err(ProviderError::Unauthorized { provider: SOURCE }),
        Some(ErrorAnswer::Limit) => Err(ProviderError::RateLimited {
            provider: SOURCE,
            retry_after: answer.retry_after(),
        }),
        Some(ErrorAnswer::Other { .. }) | None => Ok(()),
    }
}

/// [`classify`] for a grab, which also reads what a refusal says about the
/// release. Gone is [`ProviderError::NotFound`]: a 404 or 410, or another 4xx
/// carrying `<error code="300">`. A 404 or 410 whose body is an `<error>`
/// with another code (a limit, a refused key, a disabled indexer) speaks
/// about the request, not the release, and stays a plain
/// [`ProviderError::BadRequest`] with its status.
fn classify_grab(answer: &Answer<'_>) -> Result<(), ProviderError> {
    let verdict = classify(answer);
    let body = answer.reply.bytes();
    match (&verdict, answer.reply.status()) {
        (Err(_), status @ (404 | 410)) => Err(if other_error_answer(body) {
            ProviderError::BadRequest {
                provider: SOURCE,
                status,
            }
        } else {
            ProviderError::NotFound { provider: SOURCE }
        }),
        (Err(ProviderError::BadRequest { .. }), _) if release_gone(body) => {
            Err(ProviderError::NotFound { provider: SOURCE })
        }
        _ => verdict,
    }
}

/// Redirects stay on the indexer's host and port (an `http` address moving
/// to `https` included), never carrying credentials, by the rule
/// `HttpClientFactory::same_host_redirects` follows too.
static HOPS: RedirectRule = RedirectRule {
    max_hops: SAME_HOST_HOPS,
    next: same_host_redirect,
    foreign: never_foreign,
};

/// An indexer may serve its NZBs from another host, so a grab's redirects
/// may leave the indexer's. Still web addresses, never carrying credentials
/// and never from https down to http; a failure on another host says
/// nothing about the indexer.
static GRAB_HOPS: RedirectRule = RedirectRule {
    max_hops: 5,
    next: web_hop,
    foreign: off_host,
};

/// Whether a grab hop left the indexer the request was sent to.
fn off_host(origin: &Url, target: &Url) -> bool {
    target.host_str() != origin.host_str()
}

/// A Newznab failure: the executor's typed error, or an `<error>` answer
/// that is neither a refused key nor a reached limit.
#[derive(Debug, Clone, Error)]
pub enum NewznabError {
    /// The call failed the way any provider call can: a refused key is
    /// [`ProviderError::Unauthorized`], a reached cap or limit
    /// [`ProviderError::RateLimited`] with the wait when known.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// `<error code= description=>` with any other code, such as 202 for
    /// a function the indexer lacks.
    #[error("{message}")]
    Api {
        /// Description text.
        message: String,
        /// Newznab error code.
        code: i32,
    },
}

impl NewznabError {
    /// Newznab error code, when the failure carries one.
    #[must_use]
    pub fn code(&self) -> Option<i32> {
        match self {
            Self::Api { code, .. } => Some(*code),
            Self::Provider(_) => None,
        }
    }
}

/// One daily counter as the indexer last reported it.
#[derive(Debug, Default)]
struct Counter {
    current: Option<i64>,
    max: Option<i64>,
    oldest: Option<i64>,
    /// When it was first seen full, for an indexer that names no oldest
    /// time.
    full_since: Option<i64>,
}

impl Counter {
    fn read(&mut self, current: Option<i64>, max: Option<i64>, oldest: Option<i64>, now: i64) {
        if current.is_some() {
            self.current = current;
        }
        if max.is_some() {
            self.max = max;
        }
        self.oldest = oldest;
        self.settle(now);
    }

    /// One more call counted before its answer says so.
    fn spend(&mut self, now: i64) {
        if let Some(current) = self.current.as_mut() {
            *current += 1;
        }
        self.settle(now);
    }

    fn settle(&mut self, now: i64) {
        if self.full() {
            self.full_since.get_or_insert(now);
        } else {
            self.full_since = None;
        }
    }

    fn full(&self) -> bool {
        matches!((self.current, self.max), (Some(current), Some(max)) if max > 0 && current >= max)
    }

    /// Seconds until the cap frees up, or `None` while there is room.
    fn wait(&self, now: i64) -> Option<i64> {
        if !self.full() {
            return None;
        }
        let reset = match (self.oldest, self.full_since) {
            (Some(oldest), _) => oldest + DAY_SECS,
            (None, Some(since)) => since + UNSTATED_RESET_SECS,
            (None, None) => return None,
        };
        (reset > now).then(|| reset - now)
    }
}

/// An indexer's API and grab counters.
#[derive(Debug, Default)]
struct Allowance {
    api: Counter,
    grab: Counter,
}

/// One indexer: its address, its executor and its counters.
#[derive(Debug)]
struct Indexer {
    url: String,
    executor: Executor,
    grabs: Executor,
    allowance: Mutex<Allowance>,
    /// Whether this indexer's own address is a public IP literal. A
    /// hostname starts unknown (`false`) and turns true once an answer's
    /// peer was public.
    base_public: AtomicBool,
}

impl Indexer {
    fn allowance(&self) -> std::sync::MutexGuard<'_, Allowance> {
        self.allowance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Every indexer the app has called, keyed by its id. Built once with the
/// providers; clones share the indexers.
#[derive(Clone)]
pub struct NewznabIndexers {
    row: Option<RateRow>,
    shared: Arc<RateLimiter>,
    wire: Arc<dyn Wire>,
    health: Arc<ServiceHealth>,
    clock: Arc<dyn Clock>,
    known: Arc<Mutex<HashMap<String, Arc<Indexer>>>>,
    trouble: Arc<Trouble>,
}

impl std::fmt::Debug for NewznabIndexers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewznabIndexers").finish_non_exhaustive()
    }
}

impl NewznabIndexers {
    /// Indexers over `wire`, each paced like `row_limiter`, the `newznab`
    /// row's limiter (unpaced in tests that ask for it).
    #[must_use]
    pub(crate) fn new(
        row_limiter: Arc<RateLimiter>,
        wire: Arc<dyn Wire>,
        health: Arc<ServiceHealth>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let pace: RatePolicy = row_limiter.policy();
        let row = rates::row(SOURCE).map(|row| RateRow {
            per_second: Rate::Fixed(pace.per_second),
            burst: pace.burst,
            ..*row
        });
        Self {
            row,
            shared: row_limiter,
            trouble: Arc::new(Trouble {
                health: Arc::clone(&health),
                failing: Mutex::new(BTreeMap::new()),
            }),
            wire,
            health,
            clock,
            known: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The client for the indexer `id` at `url`. An indexer keeps its
    /// bucket, cooldown and counters while its id and address stay the
    /// same; a new address starts afresh. An indexer not saved yet (an
    /// empty id) is keyed by its address.
    #[must_use]
    pub fn client(&self, id: &str, name: &str, url: &str, api_key: &str) -> NewznabClient {
        let url = url.trim().trim_end_matches('/');
        let key = if id.is_empty() { url } else { id };
        let indexer = {
            let mut known = self
                .known
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match known.get(key) {
                Some(indexer) if indexer.url == url => Arc::clone(indexer),
                _ => {
                    let indexer = Arc::new(self.indexer(url));
                    known.insert(key.to_owned(), Arc::clone(&indexer));
                    indexer
                }
            }
        };
        NewznabClient {
            indexer,
            base: parse_base(url, SOURCE),
            api_key: api_key.to_owned(),
            id: id.to_owned(),
            name: if name.is_empty() {
                url.to_owned()
            } else {
                name.to_owned()
            },
            clock: Arc::clone(&self.clock),
            trouble: Arc::clone(&self.trouble),
        }
    }

    fn indexer(&self, url: &str) -> Indexer {
        let limiter = match &self.row {
            Some(row) => Arc::new(RateLimiter::from_row(row).counting_on(&self.shared)),
            None => Arc::clone(&self.shared),
        };
        Indexer {
            url: url.to_owned(),
            executor: Executor::new(
                &SPEC,
                Arc::clone(&limiter),
                Arc::clone(&self.wire),
                Arc::clone(&self.health),
                Arc::clone(&self.clock),
            ),
            grabs: Executor::new(
                &GRAB_SPEC,
                limiter,
                Arc::clone(&self.wire),
                Arc::clone(&self.health),
                Arc::clone(&self.clock),
            ),
            allowance: Mutex::new(Allowance::default()),
            base_public: AtomicBool::new(base_is_public(url)),
        }
    }
}

/// Whether an indexer address is a public IP literal, known before its
/// first answer. A hostname waits for the peer address of an answer.
fn base_is_public(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| {
            url.host_str()
                .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
        })
        .is_some_and(is_public_ip)
}

/// Saved indexers whose last search or caps call failed, by id, with the
/// name the service health entry shows. Shared by every client.
#[derive(Debug)]
struct Trouble {
    health: Arc<ServiceHealth>,
    failing: Mutex<BTreeMap<String, String>>,
}

impl Trouble {
    /// Record whether the indexer `id` failed its last call, and show every
    /// failing indexer as one `newznab` entry, or clear it once none is.
    fn note(&self, id: &str, name: &str, failed: bool) {
        let mut failing = self
            .failing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if failed {
            failing.insert(id.to_owned(), name.to_owned());
        } else if failing.remove(id).is_none() {
            return;
        }
        let names: Vec<&str> = failing.values().map(String::as_str).collect();
        let message = match names.as_slice() {
            [] => {
                self.health.heal(SOURCE);
                return;
            }
            [one] => format!(
                "The Usenet indexer {one} is failing - Usenet searches may find less for now."
            ),
            many => format!(
                "The Usenet indexers {} are failing - Usenet searches may find less for now.",
                many.join(", ")
            ),
        };
        self.health
            .report(SOURCE, "downloads", message, TROUBLE_TTL, Instant::now());
    }
}

/// Whether a call says its indexer is failing (`Some(true)`: it did not
/// answer, or refused its key) or answering (`Some(false)`). A rate limit,
/// a call held back before it was sent, or an answer that did not read
/// says neither.
fn indexer_failed<T>(outcome: &Result<T, NewznabError>) -> Option<bool> {
    match outcome {
        Ok(_) | Err(NewznabError::Api { .. }) => Some(false),
        Err(NewznabError::Provider(
            ProviderError::Transport { .. }
            | ProviderError::Server { .. }
            | ProviderError::Unavailable { .. }
            | ProviderError::Unauthorized { .. }
            | ProviderError::Forbidden { .. },
        )) => Some(true),
        Err(NewznabError::Provider(_)) => None,
    }
}

/// One indexer's client. Cheap to clone; clones share the indexer's
/// bucket and counters.
#[derive(Clone)]
pub struct NewznabClient {
    indexer: Arc<Indexer>,
    base: Option<Url>,
    api_key: String,
    id: String,
    name: String,
    clock: Arc<dyn Clock>,
    trouble: Arc<Trouble>,
}

impl std::fmt::Debug for NewznabClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewznabClient")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("api_key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl NewznabClient {
    /// Indexer id this client searches.
    #[must_use]
    pub fn indexer_id(&self) -> &str {
        &self.id
    }

    /// Indexer display name.
    #[must_use]
    pub fn indexer_name(&self) -> &str {
        &self.name
    }

    /// How long this indexer's grabs are paced for, when its daily grab
    /// cap is reached or it is resting: read-only, so asking spends no
    /// grab and calls nothing.
    #[must_use]
    pub fn grab_wait(&self) -> Option<Duration> {
        let now = self.clock.now_unix();
        let capped = {
            let allowance = self.indexer.allowance();
            allowance
                .grab
                .wait(now)
                .and_then(|wait| u64::try_from(wait).ok())
                .filter(|wait| *wait > 0)
                .map(Duration::from_secs)
        };
        if capped.is_some() {
            return capped;
        }
        let cooling = self.indexer.grabs.limiter().cooling_for();
        (cooling > USER_COOLDOWN_WAIT).then_some(cooling)
    }

    /// Parsed `t=caps`.
    ///
    /// # Errors
    ///
    /// The executor's typed failure, a rate limit while the API cap is
    /// reached, or [`NewznabError::Api`] for any other `<error>`.
    pub async fn caps(&self, priority: RequestPriority) -> Result<NewznabCaps, NewznabError> {
        let (root, _) = self.get(&[("t", "caps")], false, priority).await?;
        Ok(parse_caps(&root))
    }

    /// Free-text `t=search`: the always-available path (DrunkenSlug only
    /// supports this; `t=music` returns error 202).
    ///
    /// # Errors
    ///
    /// As [`NewznabClient::caps`], and a rate limit while grabs are spent.
    pub async fn search(
        &self,
        query: &str,
        categories: &[i32],
        offset: u32,
        limit: u32,
        priority: RequestPriority,
    ) -> Result<(Vec<UsenetRelease>, Option<NewznabApiLimits>), NewznabError> {
        let mut params = vec![
            ("t".to_owned(), "search".to_owned()),
            ("q".to_owned(), query.to_owned()),
        ];
        page_params(&mut params, categories, offset, limit);
        self.search_request(&params, priority).await
    }

    /// Structured `t=music`, used only when caps advertises audio-search
    /// with artist/album params. The caller falls back to `search` on a 202.
    ///
    /// # Errors
    ///
    /// As [`NewznabClient::search`].
    #[allow(clippy::too_many_arguments)]
    pub async fn music_search(
        &self,
        artist: &str,
        album: &str,
        categories: &[i32],
        year: Option<i32>,
        offset: u32,
        limit: u32,
        priority: RequestPriority,
    ) -> Result<(Vec<UsenetRelease>, Option<NewznabApiLimits>), NewznabError> {
        let mut params = vec![
            ("t".to_owned(), "music".to_owned()),
            ("artist".to_owned(), artist.to_owned()),
            ("album".to_owned(), album.to_owned()),
        ];
        if let Some(year) = year {
            params.push(("year".to_owned(), year.to_string()));
        }
        page_params(&mut params, categories, offset, limit);
        self.search_request(&params, priority).await
    }

    async fn search_request(
        &self,
        params: &[(String, String)],
        priority: RequestPriority,
    ) -> Result<(Vec<UsenetRelease>, Option<NewznabApiLimits>), NewznabError> {
        let refs: Vec<(&str, &str)> = params
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let (root, url) = self.get(&refs, true, priority).await?;
        let releases = parse_items(&root, &self.id, &self.name, &url);
        Ok((releases, parse_apilimits(&root)))
    }

    /// Fetch the NZB at `url`, a release's enclosure from this indexer's
    /// answer. Counted on the indexer's bucket and its grab cap, checked and
    /// spent under one lock so two workers cannot both take the last grab.
    /// Turned down at once while the cap is reached or the indexer is
    /// resting, so a download worker never sits out a long wait here. Once
    /// the indexer is known to be public, a hop to a private address is
    /// refused before it is sent.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for a first URL that is not a plain web
    /// address, the executor's typed failure, or a rate limit with the wait.
    pub async fn fetch_nzb(
        &self,
        url: &str,
        priority: RequestPriority,
    ) -> Result<Vec<u8>, ProviderError> {
        let address = Url::parse(url)
            .ok()
            .and_then(|url| check_web_url(&url))
            .ok_or(ProviderError::Invalid {
                provider: SOURCE,
                reason: "the NZB address is not usable",
            })?;
        let public_only = self.indexer.base_public.load(Ordering::Relaxed);
        if public_only && url_is_non_public_literal(&address) {
            return Err(ProviderError::Invalid {
                provider: SOURCE,
                reason: "the address is not public",
            });
        }
        let now = self.clock.now_unix();
        let cooling = self.indexer.grabs.limiter().cooling_for();
        if let Some(wait) = self.reserve_grab(now, cooling) {
            tracing::debug!(
                indexer = self.name.as_str(),
                wait_secs = wait.as_secs(),
                "newznab grab held; not called"
            );
            return Err(ProviderError::RateLimited {
                provider: SOURCE,
                retry_after: Some(wait),
            });
        }
        let request = Request::get_url(address)
            .redirects(Redirects::Follow(&GRAB_HOPS))
            .public_only(public_only);
        let reply = self.indexer.grabs.send(request, priority).await?;
        Ok(reply.into_bytes())
    }

    /// Check the grab cap and the indexer's rest, then spend one grab,
    /// under one lock. Answers the wait when the grab is not taken.
    fn reserve_grab(&self, now: i64, cooling: Duration) -> Option<Duration> {
        let mut allowance = self.indexer.allowance();
        let wait = allowance
            .grab
            .wait(now)
            .map(|wait| Duration::from_secs(u64::try_from(wait).unwrap_or(0)))
            .or_else(|| (cooling > USER_COOLDOWN_WAIT).then_some(cooling));
        if wait.is_none() {
            allowance.grab.spend(now);
        }
        wait
    }

    /// Check the API cap, and the grab cap for a search, then spend one API
    /// call, under one lock. Answers the wait when it is not taken.
    fn reserve_api(&self, now: i64, search: bool) -> Option<Duration> {
        let mut allowance = self.indexer.allowance();
        let api = allowance.api.wait(now);
        let grab = if search {
            allowance.grab.wait(now)
        } else {
            None
        };
        let wait = api
            .max(grab)
            .map(|wait| Duration::from_secs(u64::try_from(wait).unwrap_or(0)));
        if wait.is_none() {
            allowance.api.spend(now);
        }
        wait
    }

    /// One API call. A saved indexer that fails it shows on service health
    /// until it answers again; an unsaved one (a connection test) does not.
    async fn get(
        &self,
        params: &[(&str, &str)],
        search: bool,
        priority: RequestPriority,
    ) -> Result<(xml::Element, Url), NewznabError> {
        let outcome = self.ask(params, search, priority).await;
        if !self.id.is_empty()
            && let Some(failed) = indexer_failed(&outcome)
        {
            self.trouble.note(&self.id, &self.name, failed);
        }
        outcome
    }

    async fn ask(
        &self,
        params: &[(&str, &str)],
        search: bool,
        priority: RequestPriority,
    ) -> Result<(xml::Element, Url), NewznabError> {
        let base = self.base.as_ref().ok_or_else(|| unusable_base(SOURCE))?;
        let now = self.clock.now_unix();
        if let Some(wait) = self.reserve_api(now, search) {
            tracing::debug!(
                indexer = self.name.as_str(),
                wait_secs = wait.as_secs(),
                "newznab indexer at its daily cap; not called"
            );
            return Err(ProviderError::RateLimited {
                provider: SOURCE,
                retry_after: Some(wait),
            }
            .into());
        }
        let mut query = params.to_vec();
        query.push(("apikey", &self.api_key));
        let request = Request::get(base, &[], &query)
            .map_err(|_| unusable_base(SOURCE))?
            .redirects(Redirects::Follow(&HOPS));
        let reply = self.indexer.executor.send(request, priority).await?;
        if reply.peer_public() == Some(true) {
            self.indexer.base_public.store(true, Ordering::Relaxed);
        }
        let root = safe_parse(reply.bytes()).map_err(|message| ProviderError::Payload {
            provider: SOURCE,
            kind: PayloadKind::Decode,
            message: short(&message),
        })?;
        if let Some(limits) = parse_apilimits(&root) {
            self.read_limits(&limits);
        }
        match error_answer(&root) {
            None => Ok((root, base.clone())),
            Some(ErrorAnswer::Key) => Err(ProviderError::Unauthorized { provider: SOURCE }.into()),
            Some(ErrorAnswer::Limit) => Err(ProviderError::RateLimited {
                provider: SOURCE,
                retry_after: None,
            }
            .into()),
            Some(ErrorAnswer::Other { code, message }) => Err(NewznabError::Api { message, code }),
        }
    }

    fn read_limits(&self, limits: &NewznabApiLimits) {
        let now = self.clock.now_unix();
        let mut allowance = self.indexer.allowance();
        allowance
            .api
            .read(limits.api_current, limits.api_max, limits.api_oldest, now);
        allowance.grab.read(
            limits.grab_current,
            limits.grab_max,
            limits.grab_oldest,
            now,
        );
    }
}

/// `extended=1` always, then the page and the categories.
fn page_params(params: &mut Vec<(String, String)>, categories: &[i32], offset: u32, limit: u32) {
    params.push(("extended".to_owned(), "1".to_owned()));
    params.push(("offset".to_owned(), offset.to_string()));
    params.push(("limit".to_owned(), limit.to_string()));
    if !categories.is_empty() {
        let cats = categories
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        params.push(("cat".to_owned(), cats));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::test_support::ScriptedWire;
    use crate::{ProviderError, Providers, RequestPriority};

    const GONE_300: &str =
        r#"<?xml version="1.0" encoding="UTF-8"?><error code="300" description="No such item"/>"#;
    const KEY_100: &str =
        r#"<?xml version="1.0"?><error code="100" description="Incorrect user credentials"/>"#;
    const NO_SUCH_FN_202: &str =
        r#"<?xml version="1.0"?><error code="202" description="No such function"/>"#;
    const LIMIT_500: &str =
        r#"<?xml version="1.0"?><error code="500" description="Request limit reached"/>"#;
    const HTML: &str = "<html><body>Not found</body></html>";
    const JSON: &str = r#"{"error":"gone"}"#;
    const NZB: &str = r#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"/>"#;

    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Ok,
        NotFound,
        BadRequest(u16),
        Unauthorized,
        Forbidden,
        RateLimited,
        Server(u16),
        Unavailable,
    }

    #[tokio::test(start_paused = true)]
    async fn classify_grab_tells_gone_from_other_refusals() {
        let cases = [
            // 200 passes through classify_grab; sabnzbd::checked_nzb inspects the body.
            ("200 gone", 200, GONE_300, Outcome::Ok),
            ("200 key 100", 200, KEY_100, Outcome::Unauthorized),
            ("200 fn 202", 200, NO_SUCH_FN_202, Outcome::Ok),
            ("200 limit 500", 200, LIMIT_500, Outcome::RateLimited),
            ("200 empty", 200, "", Outcome::Ok),
            ("200 html", 200, HTML, Outcome::Ok),
            ("200 json", 200, JSON, Outcome::Ok),
            ("200 nzb", 200, NZB, Outcome::Ok),
            // 400 and 409 are gone only with <error code="300">.
            ("400 gone", 400, GONE_300, Outcome::NotFound),
            ("409 gone", 409, GONE_300, Outcome::NotFound),
            ("400 key 100", 400, KEY_100, Outcome::BadRequest(400)),
            ("400 fn 202", 400, NO_SUCH_FN_202, Outcome::BadRequest(400)),
            ("400 limit 500", 400, LIMIT_500, Outcome::BadRequest(400)),
            ("400 empty", 400, "", Outcome::BadRequest(400)),
            // 404 and 410 are gone unless the body is a non-300 <error>.
            ("404 gone", 404, GONE_300, Outcome::NotFound),
            ("404 empty", 404, "", Outcome::NotFound),
            ("404 html", 404, HTML, Outcome::NotFound),
            ("404 json", 404, JSON, Outcome::NotFound),
            ("404 key 100", 404, KEY_100, Outcome::BadRequest(404)),
            ("404 fn 202", 404, NO_SUCH_FN_202, Outcome::BadRequest(404)),
            ("404 limit 500", 404, LIMIT_500, Outcome::BadRequest(404)),
            ("410 gone", 410, GONE_300, Outcome::NotFound),
            ("410 empty", 410, "", Outcome::NotFound),
            ("410 html", 410, HTML, Outcome::NotFound),
            ("410 json", 410, JSON, Outcome::NotFound),
            ("410 key 100", 410, KEY_100, Outcome::BadRequest(410)),
            ("410 fn 202", 410, NO_SUCH_FN_202, Outcome::BadRequest(410)),
            ("410 limit 500", 410, LIMIT_500, Outcome::BadRequest(410)),
            // Auth, rate-limit, and server errors never read as gone.
            ("401 gone", 401, GONE_300, Outcome::Unauthorized),
            ("401 empty", 401, "", Outcome::Unauthorized),
            ("403 gone", 403, GONE_300, Outcome::Forbidden),
            ("429 gone", 429, GONE_300, Outcome::RateLimited),
            ("500 gone", 500, GONE_300, Outcome::Server(500)),
            ("503 gone", 503, GONE_300, Outcome::Unavailable),
            ("503 empty", 503, "", Outcome::Unavailable),
        ];
        let wire = Arc::new(ScriptedWire::new());
        let providers = Providers::unpaced(Arc::clone(&wire) as _);
        for (idx, (name, status, body, expected)) in cases.into_iter().enumerate() {
            let url = format!("http://idx-{idx}.invalid/getnzb/release.nzb");
            wire.answer(&url, status, &[], body.as_bytes());
            let client = providers.newznab.client(
                &format!("idx-{idx}"),
                "Idx",
                &format!("http://idx-{idx}.invalid/api"),
                "KEY",
            );
            let got = match client
                .fetch_nzb(&url, RequestPriority::BackgroundSync)
                .await
            {
                Ok(_) => Outcome::Ok,
                Err(ProviderError::NotFound { .. }) => Outcome::NotFound,
                Err(ProviderError::BadRequest { status, .. }) => Outcome::BadRequest(status),
                Err(ProviderError::Unauthorized { .. }) => Outcome::Unauthorized,
                Err(ProviderError::Forbidden { .. }) => Outcome::Forbidden,
                Err(ProviderError::RateLimited { .. }) => Outcome::RateLimited,
                Err(ProviderError::Server { status, .. }) => Outcome::Server(status),
                Err(ProviderError::Unavailable { .. }) => Outcome::Unavailable,
                Err(other) => panic!("{name}: unexpected error {other:?}"),
            };
            assert_eq!(got, expected, "{name}");
        }
    }
}
