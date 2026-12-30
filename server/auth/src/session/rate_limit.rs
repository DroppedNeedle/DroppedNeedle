//! Request rate limits for the native API, plus the bounded bucket map the
//! compat limiter shares.
//!
//! Every request takes one token from a bucket keyed by (class, caller).
//! The caller is the signed-in user when the session gate resolved one, and
//! the client address otherwise, so one client can only exhaust its own
//! budget. An IPv6 client is its /64: that is what one subscriber is handed,
//! and keying the full address would give it a fresh bucket per request.
//! Classes come from the table below: exact paths for single endpoints,
//! segment-bounded prefixes for families (`/api/v3/auth/setup` never
//! matches `/api/v3/auth/setup/status`). Covers and streams have their own
//! classes so a grid of artwork or a seeking player cannot starve the API.
//! The numbers keep v2's (default 30/s burst 60, login 2/s burst 5, setup
//! 1/s burst 3, search and discover 10/s burst 20). App connect, whose token
//! step is a public credential trade, gets the login numbers.
//!
//! The OIDC and Plex sign-in routes spend the `oidc` and `plextv` provider
//! rows, which every client shares, so each class stays well below its row:
//! one unauthenticated client cannot keep a row dry and turn real sign-ins
//! away. Plex's refill sits under the row's 1/s and over the browser's one
//! PIN poll every two seconds.
//!
//! Login is also limited per username inside the login handler, across all
//! clients: the wall a password guesser rotating addresses meets. That
//! budget sits well above what the per-client login bucket lets one client
//! spend, so one client hammering a username cannot keep its owner at 429.
//!
//! Buckets live in a [`BoundedMap`]: idle entries expire after 15 minutes
//! (a full refill takes far less) and the map never holds more than
//! [`MAX_ENTRIES`] keys, evicting the stalest when a new key arrives.
//! Every 429 carries `Retry-After` and the budget headers.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Mutex;

use droppedneedle_kernel::clock::Clock;

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::session::client_ip::client_ip;
use crate::users::roles::Principal;
use droppedneedle_kernel::config::TrustedProxies;
use droppedneedle_kernel::error::ApiError;

/// Most keys one map tracks before evicting the stalest.
pub const MAX_ENTRIES: usize = 10_000;
/// Idle lifetime of one entry, seconds.
pub const ENTRY_TTL_SECONDS: f64 = 15.0 * 60.0;

/// Token bucket over an explicit monotonic `now` in seconds, so tests pin
/// behavior without sleeping.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    rate: f64,
    capacity: f64,
    tokens: f64,
    updated_at: f64,
}

impl TokenBucket {
    /// Full bucket stamped at `now`.
    pub fn new(rate: f64, capacity: u32, now: f64) -> Self {
        Self {
            rate,
            capacity: f64::from(capacity),
            tokens: f64::from(capacity),
            updated_at: now,
        }
    }

    /// Take one token if available.
    pub fn try_acquire(&mut self, now: f64) -> bool {
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Whole tokens left.
    pub fn remaining(&self) -> u32 {
        self.tokens.floor().max(0.0) as u32
    }

    /// Whole seconds until the next token, at least 1.
    pub fn retry_after(&mut self, now: f64) -> u64 {
        self.refill(now);
        let wait = if self.tokens >= 1.0 {
            0.0
        } else {
            (1.0 - self.tokens) / self.rate
        };
        wait.ceil().max(1.0) as u64
    }

    fn refill(&mut self, now: f64) {
        let elapsed = (now - self.updated_at).max(0.0);
        self.tokens = (self.tokens + elapsed * self.rate).min(self.capacity);
        self.updated_at = now;
    }
}

/// String-keyed map with idle expiry and a hard size cap.
#[derive(Debug)]
pub struct BoundedMap<V> {
    entries: HashMap<String, (f64, V)>,
    last_sweep: f64,
}

impl<V> Default for BoundedMap<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            last_sweep: 0.0,
        }
    }
}

impl<V> BoundedMap<V> {
    fn sweep(&mut self, now: f64) {
        if now - self.last_sweep >= 1.0 {
            let cutoff = now - ENTRY_TTL_SECONDS;
            self.entries.retain(|_, (seen, _)| *seen > cutoff);
            self.last_sweep = now;
        }
    }

    fn evict_if_full(&mut self) {
        if self.entries.len() >= MAX_ENTRIES {
            let stalest = self
                .entries
                .iter()
                .min_by(|a, b| a.1.0.total_cmp(&b.1.0))
                .map(|(key, _)| key.clone());
            if let Some(stalest) = stalest {
                self.entries.remove(&stalest);
            }
        }
    }

    /// Read an existing, non-expired entry for `key` without inserting or
    /// updating its last-seen timestamp.
    pub fn get(&self, key: &str, now: f64) -> Option<&V> {
        let (seen, value) = self.entries.get(key)?;
        (*seen > now - ENTRY_TTL_SECONDS).then_some(value)
    }

    /// Run `f` against the entry for `key`, creating it with `make` when
    /// absent, stamped as seen at `now`. Probes `get_mut(key)` before
    /// allocating a `String` so cache hits perform one lookup and zero heap
    /// allocations. Expired entries are swept at most once a second; when the
    /// map is full a new key evicts the stalest entry.
    pub fn access<R>(
        &mut self,
        key: &str,
        now: f64,
        make: impl FnOnce() -> V,
        f: impl FnOnce(&mut V) -> R,
    ) -> R {
        self.sweep(now);
        if let Some(entry) = self.entries.get_mut(key) {
            entry.0 = now;
            return f(&mut entry.1);
        }
        self.evict_if_full();
        let entry = self
            .entries
            .entry(key.to_owned())
            .or_insert_with(|| (now, make()));
        entry.0 = now;
        f(&mut entry.1)
    }

    /// Drop one key.
    pub fn remove(&mut self, key: &str) {
        self.entries.remove(key);
    }

    /// Drop everything.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Keys currently held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when no key is held.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// One bucket class: refill rate, burst, and a stable name for keys and logs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateClass {
    /// Tokens added per second.
    pub rate_per_sec: f64,
    /// Maximum burst.
    pub capacity: u32,
    /// Stable class name.
    pub name: &'static str,
}

/// How a table row matches a path.
#[derive(Debug, Clone, Copy)]
pub enum PathMatch {
    /// The path equals this one.
    Exact(&'static str),
    /// The path is this one or continues it after a `/`.
    Prefix(&'static str),
    /// The path starts with `prefix`, ends with `suffix`, and has one non-empty
    /// path segment (no `/`) between them.
    SegmentSuffix {
        prefix: &'static str,
        suffix: &'static str,
    },
}

impl PathMatch {
    fn matches(self, path: &str) -> bool {
        match self {
            Self::Exact(exact) => path == exact,
            Self::Prefix(prefix) => path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/')),
            Self::SegmentSuffix { prefix, suffix } => path
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(suffix))
                .is_some_and(|seg| !seg.is_empty() && !seg.contains('/')),
        }
    }
}

/// Class for all `/api/v3/*` traffic without an override.
pub const DEFAULT_CLASS: RateClass = class("default", 30.0, 60);
/// The OIDC sign-in steps, per client, at either callback path.
pub const OIDC_CLASS: RateClass = class("oidc", 2.0, 5);
/// Local login, per client.
pub const LOGIN_CLASS: RateClass = class("login", 2.0, 5);
/// Password or Jellyfin login for one username across all clients: five
/// clients' worth of [`LOGIN_CLASS`] refill, ten of burst.
pub const LOGIN_USERNAME_CLASS: RateClass = class("login-username", 10.0, 50);
/// Failed authentications on protected paths, per client address. Charged
/// by the session gate, which answers before the request limiter runs.
pub const AUTH_FAILURE_CLASS: RateClass = class("auth-failure", 1.0, 20);
/// Outbound notification test sends (user, admin target, and settings ntfy probe).
pub const NOTIFICATIONS_TEST_CLASS: RateClass = class("notifications-test", 1.0 / 15.0, 2);
/// Cover and library artwork images (scroll grids burst many images at once).
pub const COVERS_CLASS: RateClass = class("covers", 30.0, 120);

const fn class(name: &'static str, rate_per_sec: f64, capacity: u32) -> RateClass {
    RateClass {
        rate_per_sec,
        capacity,
        name,
    }
}

/// Override table in match order; the first hit wins.
pub const RATE_CLASSES: &[(PathMatch, RateClass)] = &[
    (
        PathMatch::Exact("/api/v3/me/notifications/test"),
        NOTIFICATIONS_TEST_CLASS,
    ),
    (
        PathMatch::Exact("/api/v3/settings/notifications/test"),
        NOTIFICATIONS_TEST_CLASS,
    ),
    (
        PathMatch::Prefix("/api/v3/admin/notifications/test"),
        NOTIFICATIONS_TEST_CLASS,
    ),
    (PathMatch::Exact("/api/v3/auth/login"), LOGIN_CLASS),
    (
        PathMatch::Exact("/api/v3/auth/setup"),
        class("setup", 1.0, 3),
    ),
    (
        PathMatch::Exact("/api/v3/auth/jellyfin/login"),
        class("jellyfin-login", 2.0, 5),
    ),
    (
        PathMatch::Prefix("/api/v3/auth/plex"),
        class("plex", 0.75, 5),
    ),
    (
        PathMatch::Exact("/api/v3/auth/password-recovery/reset"),
        class("recovery-reset", 2.0, 5),
    ),
    (PathMatch::Prefix("/api/v3/auth/oidc"), OIDC_CLASS),
    (
        PathMatch::Exact("/api/v3/auth/device-sessions"),
        class("device-sessions", 2.0, 5),
    ),
    (
        PathMatch::Exact("/api/v3/admin/api-keys"),
        class("api-keys", 2.0, 5),
    ),
    (
        PathMatch::Exact("/api/v3/auth/app-connect/device"),
        class("device-authorization-start", 0.2, 4),
    ),
    (
        PathMatch::Prefix("/api/v3/auth/app-connect/device"),
        class("device-authorization-consent", 1.0 / 12.0, 5),
    ),
    (
        PathMatch::Prefix("/api/v3/auth/app-connect"),
        class("app-connect", 2.0, 5),
    ),
    (
        PathMatch::Prefix("/api/v3/search"),
        class("search", 10.0, 20),
    ),
    (
        PathMatch::Prefix("/api/v3/discover"),
        class("discover", 10.0, 20),
    ),
    (PathMatch::Prefix("/api/v3/covers"), COVERS_CLASS),
    (
        PathMatch::SegmentSuffix {
            prefix: "/api/v3/library/albums/",
            suffix: "/artwork",
        },
        COVERS_CLASS,
    ),
    (
        PathMatch::SegmentSuffix {
            prefix: "/api/v3/library/artists/",
            suffix: "/artwork",
        },
        COVERS_CLASS,
    ),
    (
        PathMatch::Prefix("/api/v3/stream"),
        class("stream", 10.0, 40),
    ),
];

/// Class for a request path: first matching override, else the default.
pub fn classify(path: &str) -> RateClass {
    RATE_CLASSES
        .iter()
        .find(|(rule, _)| rule.matches(path))
        .map(|(_, class)| *class)
        .unwrap_or(DEFAULT_CLASS)
}

/// Outcome of one acquire attempt.
#[derive(Debug, Clone, Copy)]
pub struct AcquireOutcome {
    /// Whether the request may proceed.
    pub allowed: bool,
    /// Whole tokens left after this attempt.
    pub remaining: u32,
    /// Seconds until one token refills (for `Retry-After` on deny).
    pub retry_after_secs: u64,
}

/// The native limiter: keyed buckets plus the proxy trust used to find the
/// client address. Buckets refill by the kernel clock it is handed.
pub struct RateLimiter {
    pub(crate) buckets: Mutex<BoundedMap<TokenBucket>>,
    clock: Arc<dyn Clock>,
    started_ms: i64,
    trusted_proxies: TrustedProxies,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimiter")
            .field("trusted_proxies", &self.trusted_proxies)
            .finish_non_exhaustive()
    }
}

impl RateLimiter {
    /// Empty limiter on `clock`, trusting loopback proxies only.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            buckets: Mutex::new(BoundedMap::default()),
            started_ms: clock.now_ms(),
            clock,
            trusted_proxies: TrustedProxies::default(),
        }
    }

    /// Seconds since the limiter started, never less than zero. After a
    /// clock step back a bucket re-stamps at the earlier time and refills
    /// from there; only a step back to before the limiter started holds
    /// every bucket still until the clock passes that start again.
    fn now(&self) -> f64 {
        (self.clock.now_ms() - self.started_ms).max(0) as f64 / 1000.0
    }

    /// Trust the given proxies when reading the client address.
    pub fn with_trusted_proxies(mut self, trusted: TrustedProxies) -> Self {
        self.trusted_proxies = trusted;
        self
    }

    /// Take one token for `key` in `class` now.
    pub fn check(&self, class: RateClass, key: &str) -> AcquireOutcome {
        self.check_at(class, key, self.now())
    }

    /// Take one token for `key` in `class` at `now` (monotonic seconds).
    /// A poisoned lock fails closed.
    pub fn check_at(&self, class: RateClass, key: &str, now: f64) -> AcquireOutcome {
        let mut stack = StackKey::new();
        let fallback;
        let composite = if write!(stack, "{}|{key}", class.name).is_ok() {
            stack.as_str()
        } else {
            fallback = format!("{}|{key}", class.name);
            fallback.as_str()
        };
        self.check_composite_at(class, composite, now)
    }

    /// Take one token for `request`'s caller in `class` now, formatting the
    /// composite key on the stack so cache hits allocate nothing.
    pub fn check_request(&self, class: RateClass, request: &Request) -> AcquireOutcome {
        let now = self.now();
        let mut stack = StackKey::new();
        let wrote = if let Some(principal) = request.extensions().get::<Principal>() {
            if let Some(key_id) = principal.api_key_id() {
                write!(stack, "{}|apikey:{key_id}", class.name).is_ok()
            } else {
                write!(stack, "{}|user:{}", class.name, principal.user_id()).is_ok()
            }
        } else if let Some(peer) = request.extensions().get::<ConnectInfo<SocketAddr>>() {
            match client_ip(peer.0, request.headers(), &self.trusted_proxies) {
                IpAddr::V4(ip) => write!(stack, "{}|ip:{ip}", class.name).is_ok(),
                IpAddr::V6(ip) => {
                    let network = Ipv6Addr::from(u128::from(ip) & (u128::MAX << 64));
                    write!(stack, "{}|ip:{network}/64", class.name).is_ok()
                }
            }
        } else {
            write!(stack, "{}|ip:unknown", class.name).is_ok()
        };
        if wrote {
            self.check_composite_at(class, stack.as_str(), now)
        } else {
            let key = self.caller_key(request);
            self.check_at(class, &key, now)
        }
    }

    fn check_composite_at(&self, class: RateClass, composite: &str, now: f64) -> AcquireOutcome {
        let Ok(mut buckets) = self.buckets.lock() else {
            return AcquireOutcome {
                allowed: false,
                remaining: 0,
                retry_after_secs: 1,
            };
        };
        buckets.access(
            composite,
            now,
            || TokenBucket::new(class.rate_per_sec, class.capacity, now),
            |bucket| {
                if bucket.try_acquire(now) {
                    AcquireOutcome {
                        allowed: true,
                        remaining: bucket.remaining(),
                        retry_after_secs: 0,
                    }
                } else {
                    AcquireOutcome {
                        allowed: false,
                        remaining: 0,
                        retry_after_secs: bucket.retry_after(now),
                    }
                }
            },
        )
    }

    /// Take one [`LOGIN_USERNAME_CLASS`] token for a login as `username`,
    /// whoever is trying. The request limiter has already charged the
    /// client's own [`LOGIN_CLASS`] bucket by the time a handler calls this.
    pub fn check_login(&self, username: &str) -> AcquireOutcome {
        self.check_login_at(username, self.now())
    }

    /// [`RateLimiter::check_login`] at `now` (monotonic seconds).
    pub fn check_login_at(&self, username: &str, now: f64) -> AcquireOutcome {
        self.check_at(LOGIN_USERNAME_CLASS, &username_key(username), now)
    }

    /// Caller key for a request: the API key id when authenticated with an API
    /// key, the signed-in user when the session gate resolved a session, else
    /// the client address.
    pub fn caller_key(&self, request: &Request) -> String {
        if let Some(principal) = request.extensions().get::<Principal>() {
            if let Some(key_id) = principal.api_key_id() {
                return format!("apikey:{key_id}");
            }
            return format!("user:{}", principal.user_id());
        }
        client_key(request, &self.trusted_proxies)
    }
}

/// Key for the client behind `request`'s peer, resolved by [`client_ip`], or
/// `ip:unknown` when the server runs without connect info (in-process
/// callers all share that one key).
pub(crate) fn client_key(request: &Request, trusted: &TrustedProxies) -> String {
    match request.extensions().get::<ConnectInfo<SocketAddr>>() {
        Some(peer) => address_key(client_ip(peer.0, request.headers(), trusted)),
        None => "ip:unknown".to_owned(),
    }
}

/// Fixed-capacity stack buffer for formatting short rate-limit keys without
/// allocating on cache hits.
struct StackKey {
    buf: [u8; 128],
    len: usize,
}

impl StackKey {
    fn new() -> Self {
        Self {
            buf: [0; 128],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or_default()
    }
}

impl std::fmt::Write for StackKey {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let end = self.len + text.len();
        if end > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Bucket key for one client address: an IPv4 address, or the /64 an IPv6
/// address sits in.
pub fn address_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(ip) => format!("ip:{ip}"),
        IpAddr::V6(ip) => {
            let network = Ipv6Addr::from(u128::from(ip) & (u128::MAX << 64));
            format!("ip:{network}/64")
        }
    }
}

/// Most bytes of a login username that go into its bucket key.
const USERNAME_KEY_BYTES: usize = 64;

/// Bucket key for a login username: trimmed, cut to
/// [`USERNAME_KEY_BYTES`] and lowercased. The login body may carry a name
/// megabytes long, and the key outlives the request. Cut rather than
/// hashed: an account's username is at most 32 characters and fits whole,
/// so the only names that end up sharing a bucket are ones no account has.
fn username_key(username: &str) -> String {
    let name = username.trim();
    let mut end = name.len().min(USERNAME_KEY_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let kept = name.get(..end).unwrap_or_default();
    format!("username:{}", kept.to_lowercase())
}

/// Axum middleware over `/api/v3/*`. Mounted inside the session gate so a
/// signed-in caller is keyed by user; other paths pass through.
pub async fn rate_limit(
    State(limits): State<std::sync::Arc<RateLimiter>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if !path.starts_with("/api/v3") {
        return next.run(request).await;
    }
    let class = classify(path);
    let outcome = limits.check_request(class, &request);
    if !outcome.allowed {
        return rate_limited(class, outcome.retry_after_secs).into_response();
    }
    let mut response = next.run(request).await;
    stamp_budget_headers(response.headers_mut(), class, outcome.remaining);
    response
}

/// Stamp the budget headers on an admitted response.
pub fn stamp_budget_headers(headers: &mut HeaderMap, class: RateClass, remaining: u32) {
    headers.insert("x-ratelimit-limit", class.capacity.into());
    headers.insert("x-ratelimit-remaining", remaining.into());
}

/// 429 `RATE_LIMITED` with `Retry-After` and zeroed budget headers.
pub fn rate_limited(class: RateClass, retry_after_secs: u64) -> ApiError {
    ApiError::rate_limited(retry_after_secs)
        .with_header(
            HeaderName::from_static("x-ratelimit-limit"),
            class.capacity.into(),
        )
        .with_header(
            HeaderName::from_static("x-ratelimit-remaining"),
            HeaderValue::from_static("0"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_match_exact_paths_and_segment_prefixes() {
        assert_eq!(classify("/api/v3/auth/setup").name, "setup");
        assert_eq!(classify("/api/v3/auth/setup/status").name, "default");
        assert_eq!(classify("/api/v3/auth/login").name, "login");
        assert_eq!(classify("/api/v3/auth/plex/poll").name, "plex");
        assert_eq!(classify("/api/v3/auth/plexx").name, "default");
        assert_eq!(classify("/api/v3/auth/oidc/exchange").name, "oidc");
        assert_eq!(
            classify("/api/v3/auth/app-connect/token").name,
            "app-connect"
        );
        assert_eq!(
            classify("/api/v3/auth/app-connect/request").name,
            "app-connect"
        );
        assert_eq!(classify("/api/v3/auth/app-connectx").name, "default");
        assert_eq!(classify("/api/v3/covers/release/x").name, "covers");
        assert_eq!(classify("/api/v3/stream/local/x").name, "stream");
        assert_eq!(classify("/api/v3/me").name, "default");
    }

    #[test]
    fn a_sign_in_class_stays_under_the_provider_row_it_spends() {
        use droppedneedle_providers::rates::{self, Rate};

        for (path, source) in [
            ("/api/v3/auth/oidc/authorize", "oidc"),
            ("/api/v3/auth/oidc/callback", "oidc"),
            ("/api/v3/auth/plex/start", "plextv"),
            ("/api/v3/auth/plex/poll/login", "plextv"),
        ] {
            let row = rates::row(source).unwrap();
            let Rate::Fixed(refill) = row.per_second else {
                panic!("{source} has a fixed rate");
            };
            let client = classify(path);
            assert!(client.rate_per_sec < refill, "{path} refill");
            assert!(client.capacity <= row.burst, "{path} burst");
        }
    }

    #[test]
    fn a_browser_polling_a_plex_pin_is_never_limited() {
        let client = classify("/api/v3/auth/plex/poll/login");
        let limiter = RateLimiter::new(Arc::new(droppedneedle_kernel::clock::SystemClock));
        assert!(
            limiter
                .check_at(classify("/api/v3/auth/plex/start"), "ip:a", 0.0)
                .allowed
        );
        for poll in 1..=600 {
            assert!(
                limiter
                    .check_at(client, "ip:a", f64::from(poll) * 2.0)
                    .allowed,
                "poll {poll}"
            );
        }
    }

    #[test]
    fn callers_get_separate_buckets() {
        let limiter = RateLimiter::new(Arc::new(droppedneedle_kernel::clock::SystemClock));
        for _ in 0..5 {
            assert!(limiter.check_at(LOGIN_CLASS, "ip:10.0.0.1", 0.0).allowed);
        }
        let denied = limiter.check_at(LOGIN_CLASS, "ip:10.0.0.1", 0.0);
        assert!(!denied.allowed);
        assert!(denied.retry_after_secs >= 1);
        assert!(limiter.check_at(LOGIN_CLASS, "ip:10.0.0.2", 0.0).allowed);
        assert!(limiter.check_at(LOGIN_CLASS, "ip:10.0.0.1", 3.0).allowed);
    }

    #[test]
    fn one_client_cannot_lock_a_username_for_everyone() {
        // A login attempt as the app runs it: the request limiter charges
        // the client, then the handler charges the username.
        fn attempt(limiter: &RateLimiter, client: u32, now: f64) -> bool {
            limiter
                .check_at(LOGIN_CLASS, &format!("ip:client-{client}"), now)
                .allowed
                && limiter.check_login_at("victim", now).allowed
        }

        // One client trying ten times a second for a minute gets through at
        // its own 2/s and never empties the username's budget.
        let limiter = RateLimiter::new(Arc::new(droppedneedle_kernel::clock::SystemClock));
        let admitted = (0..600)
            .filter(|tick| attempt(&limiter, 1, f64::from(*tick) / 10.0))
            .count();
        assert!((120..=125).contains(&admitted), "{admitted}");
        assert!(attempt(&limiter, 2, 60.0), "the owner still gets in");

        // Guessing from a fresh address each time stops paying after the
        // username's burst, until it refills.
        let limiter = RateLimiter::new(Arc::new(droppedneedle_kernel::clock::SystemClock));
        for client in 0..50 {
            assert!(attempt(&limiter, client, 0.0), "client {client}");
        }
        assert!(!attempt(&limiter, 50, 0.0));
        assert!(attempt(&limiter, 51, 1.0));
    }

    #[test]
    fn username_keys_are_bounded_and_fold_case() {
        assert_eq!(username_key(" Victim "), "username:victim");
        // Past the cut nothing reaches the key, so a megabyte of username
        // costs the map no more than a short one.
        let long = |tail: char| format!("{}{}", "a".repeat(64), tail.to_string().repeat(100_000));
        assert_eq!(username_key(&long('x')), username_key(&long('y')));
        assert_eq!(
            username_key(&long('x')).len(),
            "username:".len() + USERNAME_KEY_BYTES
        );
        assert_ne!(username_key(&"a".repeat(64)), username_key(&"a".repeat(63)));
        // The cut never lands inside a character.
        let wide = username_key(&format!("a{}", "\u{e9}".repeat(100)));
        assert_eq!(wide.len(), "username:".len() + USERNAME_KEY_BYTES - 1);

        let limiter = RateLimiter::new(Arc::new(droppedneedle_kernel::clock::SystemClock));
        for n in 0..1000 {
            limiter.check_login_at(&format!("{}{n}", "a".repeat(64)), 0.0);
        }
        assert_eq!(limiter.buckets.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_ipv6_client_is_its_64() {
        let key = |ip: &str| address_key(ip.parse().unwrap());
        assert_eq!(key("2001:db8:1:2::1"), "ip:2001:db8:1:2::/64");
        assert_eq!(
            key("2001:db8:1:2:ffff:ffff:ffff:ffff"),
            key("2001:db8:1:2::1")
        );
        assert_ne!(key("2001:db8:1:3::1"), key("2001:db8:1:2::1"));
        assert_eq!(key("198.51.100.1"), "ip:198.51.100.1");

        // Hopping addresses inside one /64 buys no fresh bucket.
        let limiter = RateLimiter::new(Arc::new(droppedneedle_kernel::clock::SystemClock));
        let from = |peer: &str| {
            let mut request = Request::new(axum::body::Body::empty());
            request
                .extensions_mut()
                .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
            client_key(&request, &limiter.trusted_proxies)
        };
        for host in 0..5 {
            let key = from(&format!("[2001:db8:1:2::{host:x}]:1"));
            assert!(limiter.check_at(LOGIN_CLASS, &key, 0.0).allowed);
        }
        let hop = from("[2001:db8:1:2:aaaa::9]:1");
        assert!(!limiter.check_at(LOGIN_CLASS, &hop, 0.0).allowed);
        let neighbour = from("[2001:db8:1:3::1]:1");
        assert!(limiter.check_at(LOGIN_CLASS, &neighbour, 0.0).allowed);
    }

    #[test]
    fn bounded_map_expires_idle_keys_and_caps_size() {
        let mut map = BoundedMap::default();
        map.access("a", 0.0, || 1, |v| *v += 1);
        assert_eq!(map.get("a", 0.0), Some(&2));
        assert_eq!(map.get("missing", 0.0), None);
        assert_eq!(map.len(), 1, "read-only get never inserts");
        map.access("b", ENTRY_TTL_SECONDS + 1.0, || 1, |_| {});
        assert_eq!(map.len(), 1, "idle key expired");
        for n in 0..MAX_ENTRIES + 5 {
            map.access(
                &n.to_string(),
                ENTRY_TTL_SECONDS + 2.0 + n as f64 * 1e-6,
                || 0,
                |_| {},
            );
        }
        assert_eq!(map.len(), MAX_ENTRIES);
    }

    #[test]
    fn notifications_test_routes_use_notifications_test_class() {
        for path in [
            "/api/v3/me/notifications/test",
            "/api/v3/settings/notifications/test",
            "/api/v3/admin/notifications/test/0194-abc",
        ] {
            let class = classify(path);
            assert_eq!(class.name, "notifications-test", "{path}");
            assert_eq!(class.capacity, 2, "{path}");
        }
        for normal in [
            "/api/v3/me/notifications",
            "/api/v3/settings/notifications",
            "/api/v3/admin/notifications",
            "/api/v3/admin/notifications/0194-abc",
        ] {
            assert_eq!(classify(normal).name, DEFAULT_CLASS.name, "{normal}");
        }
    }

    #[test]
    fn library_artwork_routes_classify_as_covers() {
        for path in [
            "/api/v3/covers/release-group/abc",
            "/api/v3/library/albums/abc/artwork",
            "/api/v3/library/artists/xyz/artwork",
        ] {
            let found = classify(path);
            assert_eq!(found.name, "covers", "{path}");
            assert_eq!(found.capacity, 120, "{path}");
            assert!((found.rate_per_sec - 30.0).abs() < f64::EPSILON, "{path}");
        }
        for other in [
            "/api/v3/library/albums/abc",
            "/api/v3/library/artists/xyz",
            "/api/v3/library/albums//artwork",
            "/api/v3/library/artists//artwork",
            "/api/v3/library/albums/a/b/artwork",
            "/api/v3/library/albums/abc/artwork/extra",
        ] {
            assert_eq!(classify(other).name, DEFAULT_CLASS.name, "{other}");
        }
    }
}
