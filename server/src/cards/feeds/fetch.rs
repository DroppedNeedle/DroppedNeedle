//! SSRF-hardened outbound fetcher for admin-configured named card feeds.
//!
//! Uses only the kernel HTTP factory's dedicated `.no_proxy()` clients
//! (`card_feed_public` for `allow_lan = false` and `card_feed` for
//! `allow_lan = true`), enforcing a 5 s total deadline, at most 3 redirect
//! hops, 256 KiB response body cap, and strict JSON depth / RSS sanitization
//! rules. Secret headers are sent only to the configured host and never follow
//! cross-host redirects.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, HeaderMap, HeaderName, HeaderValue, LOCATION, RETRY_AFTER};
use reqwest::{Client, Url};
use serde_json::Value;

use droppedneedle_kernel::http_client::{
    BodyError, check_web_url, is_always_blocked_ip, is_card_feed_lookup_error, is_public_ip,
    is_public_lookup_error, read_capped, same_host_redirect, transport_error, url_is_metabrainz,
    url_is_non_public_literal, web_hop,
};

use super::models::{CardFeedRssItem, MAX_FEED_BODY_BYTES, MAX_JSON_DEPTH};
use super::rss;
use crate::cards::models::CardFeedFormat;

/// Outer wall-clock deadline across DNS, connect, redirects, and body read.
pub const FEED_FETCH_DEADLINE: Duration = Duration::from_secs(5);
/// Maximum HTTP redirect hops followed for one feed read.
pub const MAX_REDIRECT_HOPS: usize = 3;

/// Inputs to one outbound feed fetch.
pub struct FetchFeedSpec<'a> {
    pub url: &'a str,
    pub format: CardFeedFormat,
    pub allow_lan: bool,
    pub secret_header: Option<(&'a str, &'a str)>,
}

/// Parsed payload returned by [`FeedFetcher::fetch`].
#[derive(Debug, Clone)]
pub enum ParsedFeedPayload {
    Json(Value),
    Rss {
        feed_title: String,
        items: Vec<CardFeedRssItem>,
    },
}

/// Successful upstream fetch + parse result.
#[derive(Debug, Clone)]
pub struct FetchedFeed {
    pub status_code: u16,
    pub byte_length: usize,
    pub payload: ParsedFeedPayload,
}

/// Typed failure from one feed fetch (never includes URLs or secret header values).
#[derive(Debug, Clone, thiserror::Error)]
pub enum FeedFetchError {
    /// Refused by SSRF, IP literal, DNS resolver, or redirect policy.
    #[error("{0}")]
    Refused(String),
    /// Upstream response body exceeded 256 KiB.
    #[error("Feed response exceeded the 256 KiB size limit.")]
    TooLarge,
    /// Upstream response failed JSON/depth or RSS/Atom parsing.
    #[error("{0}")]
    ParseError(String),
    /// Upstream answered with a non-2xx HTTP status.
    #[error("Feed answered with HTTP {status}.")]
    UpstreamStatus {
        status: u16,
        /// Parsed numeric `Retry-After` seconds on `429` or `503`, when present.
        retry_after_seconds: Option<u64>,
    },
    /// Network, TLS, or timeout failure (safe transport cause only).
    #[error("{0}")]
    Transport(String),
}

/// Outbound HTTP fetcher over the kernel factory's two card-feed clients.
#[derive(Clone)]
pub struct FeedFetcher {
    card_feed_public: Client,
    card_feed: Client,
}

impl FeedFetcher {
    /// Build from the factory's `card_feed_public` and `card_feed` clients.
    pub fn new(card_feed_public: Client, card_feed: Client) -> Self {
        Self {
            card_feed_public,
            card_feed,
        }
    }

    /// Fetch and parse one named feed under the default 5 s outer deadline.
    pub async fn fetch(&self, spec: &FetchFeedSpec<'_>) -> Result<FetchedFeed, FeedFetchError> {
        self.fetch_with_deadline(spec, FEED_FETCH_DEADLINE).await
    }

    /// Fetch and parse one named feed under an explicit outer deadline.
    pub async fn fetch_with_deadline(
        &self,
        spec: &FetchFeedSpec<'_>,
        deadline_duration: Duration,
    ) -> Result<FetchedFeed, FeedFetchError> {
        let deadline = Instant::now() + deadline_duration;
        match tokio::time::timeout(deadline_duration, self.fetch_inner(spec, deadline)).await {
            Ok(result) => result,
            Err(_) => Err(FeedFetchError::Transport(
                "Feed request timed out.".to_owned(),
            )),
        }
    }

    async fn fetch_inner(
        &self,
        spec: &FetchFeedSpec<'_>,
        deadline: Instant,
    ) -> Result<FetchedFeed, FeedFetchError> {
        let initial_raw = Url::parse(spec.url)
            .map_err(|_| FeedFetchError::Refused("Feed URL is not valid.".to_owned()))?;
        let initial = check_web_url(&initial_raw).ok_or_else(|| {
            FeedFetchError::Refused("Feed URL is refused by address policy.".to_owned())
        })?;
        if url_is_metabrainz(&initial) {
            return Err(FeedFetchError::Refused(
                "Official MetaBrainz hosts are not permitted as card feeds.".to_owned(),
            ));
        }
        if !spec.allow_lan && url_is_non_public_literal(&initial) {
            return Err(FeedFetchError::Refused(
                "Private or loopback feed URL requires allow_lan.".to_owned(),
            ));
        }

        let has_secret_header = spec.secret_header.is_some();
        let mut public_only = !spec.allow_lan;
        let mut current = initial.clone();

        for hop in 0..=MAX_REDIRECT_HOPS {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(FeedFetchError::Transport(
                    "Feed request timed out.".to_owned(),
                ));
            }
            if public_only && url_is_non_public_literal(&current) {
                return Err(FeedFetchError::Refused(
                    "Feed redirect to a private or loopback address was refused.".to_owned(),
                ));
            }

            let client = if public_only {
                &self.card_feed_public
            } else {
                &self.card_feed
            };
            let headers = build_request_headers(spec, &initial, &current)?;
            let response = client
                .get(current.clone())
                .timeout(remaining)
                .headers(headers)
                .send()
                .await
                .map_err(map_send_error)?;

            let Some(ip) = response.remote_addr().map(|addr| addr.ip()) else {
                return Err(FeedFetchError::Refused(
                    "Feed peer address could not be verified.".to_owned(),
                ));
            };
            if is_always_blocked_ip(ip) {
                return Err(FeedFetchError::Refused(
                    "Feed resolved to a blocked address.".to_owned(),
                ));
            }
            if public_only && !is_public_ip(ip) {
                return Err(FeedFetchError::Refused(
                    "Feed resolved to a non-public address.".to_owned(),
                ));
            }
            if is_public_ip(ip) {
                public_only = true;
            }
            let remote_ip = Some(ip);

            let status = response.status();
            let status_code = status.as_u16();
            if matches!(status_code, 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_REDIRECT_HOPS {
                    return Err(FeedFetchError::Refused(
                        "Feed exceeded the maximum redirect hops.".to_owned(),
                    ));
                }
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|val| val.to_str().ok())
                    .ok_or_else(|| {
                        FeedFetchError::Refused(
                            "Feed redirect is missing a valid Location header.".to_owned(),
                        )
                    })?;
                let resolved = current.join(location).map_err(|_| {
                    FeedFetchError::Refused("Feed redirect target is not a valid URL.".to_owned())
                })?;

                current = decide_redirect_hop(
                    &initial,
                    &current,
                    &resolved,
                    spec.allow_lan,
                    has_secret_header,
                    hop,
                    remote_ip,
                )?;
                continue;
            }

            if !status.is_success() {
                let retry_after_seconds = if matches!(status_code, 429 | 503) {
                    parse_numeric_retry_after(response.headers())
                } else {
                    None
                };
                return Err(FeedFetchError::UpstreamStatus {
                    status: status_code,
                    retry_after_seconds,
                });
            }

            let bytes = match read_capped(response, MAX_FEED_BODY_BYTES).await {
                Ok(bytes) => bytes,
                Err(BodyError::TooLarge) => return Err(FeedFetchError::TooLarge),
                Err(BodyError::Transport(reason)) => return Err(FeedFetchError::Transport(reason)),
            };

            let payload = match spec.format {
                CardFeedFormat::Json => {
                    let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
                        FeedFetchError::ParseError("Feed response is not valid JSON.".to_owned())
                    })?;
                    if !json_depth_within(&value, MAX_JSON_DEPTH) {
                        return Err(FeedFetchError::ParseError(
                            "Feed JSON nesting exceeds the depth limit.".to_owned(),
                        ));
                    }
                    ParsedFeedPayload::Json(value)
                }
                CardFeedFormat::Rss => {
                    let parsed =
                        rss::parse_feed(&bytes).map_err(|err| FeedFetchError::ParseError(err.0))?;
                    ParsedFeedPayload::Rss {
                        feed_title: parsed.feed_title,
                        items: parsed.items,
                    }
                }
            };

            return Ok(FetchedFeed {
                status_code,
                byte_length: bytes.len(),
                payload,
            });
        }

        Err(FeedFetchError::Refused(
            "Feed exceeded the maximum redirect hops.".to_owned(),
        ))
    }
}

/// Pure redirect-hop policy decision.
///
/// - When `allow_lan` or `has_secret_header` is true, redirects may never leave
///   the initial host/port or downgrade `https` to `http`.
/// - When `allow_lan` is false and no secret header is present, cross-host
///   redirects (and hop-0 redirects) fail closed unless `remote_ip` is a known
///   globally routable address (`Some(ip)` where `is_public_ip(ip)`), and the
///   redirect target passes `web_hop` and `!url_is_non_public_literal`.
pub(crate) fn decide_redirect_hop(
    initial: &Url,
    current: &Url,
    resolved: &Url,
    allow_lan: bool,
    has_secret_header: bool,
    hop: usize,
    remote_ip: Option<IpAddr>,
) -> Result<Url, FeedFetchError> {
    let checked = web_hop(current, resolved).ok_or_else(|| {
        FeedFetchError::Refused("Feed redirect target is refused by address policy.".to_owned())
    })?;

    if url_is_metabrainz(&checked) {
        return Err(FeedFetchError::Refused(
            "Feed redirect to an official MetaBrainz host was refused.".to_owned(),
        ));
    }

    if (allow_lan || has_secret_header) && same_host_redirect(initial, &checked).is_none() {
        return Err(FeedFetchError::Refused(
            "Cross-host or disallowed redirect refused by feed policy.".to_owned(),
        ));
    }

    if (!allow_lan || remote_ip.is_some_and(is_public_ip)) && url_is_non_public_literal(&checked) {
        return Err(FeedFetchError::Refused(
            "Feed redirect to a private or loopback address was refused.".to_owned(),
        ));
    }

    if !allow_lan && !has_secret_header {
        let is_cross_host = same_host_redirect(initial, &checked).is_none();
        if (hop == 0 || is_cross_host) && !remote_ip.is_some_and(is_public_ip) {
            return Err(FeedFetchError::Refused(
                "Feed refused redirect from an unverified or non-public address.".to_owned(),
            ));
        }
    }
    Ok(checked)
}

fn parse_numeric_retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|val| val.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn build_request_headers(
    spec: &FetchFeedSpec<'_>,
    initial: &Url,
    current: &Url,
) -> Result<HeaderMap, FeedFetchError> {
    let mut headers = HeaderMap::new();
    let accept = match spec.format {
        CardFeedFormat::Json => "application/json",
        CardFeedFormat::Rss => {
            "application/rss+xml, application/atom+xml, application/xml;q=0.9, text/xml;q=0.8"
        }
    };
    headers.insert(ACCEPT, HeaderValue::from_static(accept));
    if let Some((name, value)) = spec.secret_header
        && same_host_redirect(initial, current).is_some()
    {
        let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            FeedFetchError::Refused("Configured feed header name is invalid.".to_owned())
        })?;
        let header_value = HeaderValue::from_str(value).map_err(|_| {
            FeedFetchError::Refused("Configured feed header value is invalid.".to_owned())
        })?;
        headers.insert(header_name, header_value);
    }
    Ok(headers)
}

fn map_send_error(error: reqwest::Error) -> FeedFetchError {
    if is_public_lookup_error(&error) || is_card_feed_lookup_error(&error) {
        return FeedFetchError::Refused(
            "Feed host resolved only to addresses refused by address policy.".to_owned(),
        );
    }
    if error.is_timeout() {
        return FeedFetchError::Transport("Feed request timed out.".to_owned());
    }
    FeedFetchError::Transport(transport_error(error))
}

/// Iterative JSON nesting-depth check (safe against deeply nested untrusted payloads).
pub fn json_depth_within(root: &Value, max_depth: usize) -> bool {
    let mut stack: Vec<(&Value, usize)> = vec![(root, 0)];
    while let Some((value, depth)) = stack.pop() {
        if depth > max_depth {
            return false;
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            Value::Object(map) => {
                for val in map.values() {
                    stack.push((val, depth + 1));
                }
            }
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_kernel::http_client::HttpClientFactory;

    #[test]
    fn json_depth_check_enforces_cap_iteratively() {
        let mut ok = Value::Null;
        for _ in 0..MAX_JSON_DEPTH {
            ok = Value::Array(vec![ok]);
        }
        assert!(json_depth_within(&ok, MAX_JSON_DEPTH));

        let too_deep = Value::Array(vec![ok]);
        assert!(!json_depth_within(&too_deep, MAX_JSON_DEPTH));
    }

    #[test]
    fn decide_redirect_hop_enforces_peer_ip_and_public_to_lan_refusals() {
        let public_initial = Url::parse("https://feeds.example.com/v1").unwrap();
        let public_other = Url::parse("https://cdn.example.org/v1").unwrap();
        let public_same = Url::parse("https://feeds.example.com/v2").unwrap();
        let downgrade = Url::parse("http://feeds.example.com/v2").unwrap();
        let lan_target = Url::parse("http://192.168.1.10/secret").unwrap();
        let loopback_target = Url::parse("http://127.0.0.1:8080/secret").unwrap();
        let metadata_target = Url::parse("http://169.254.169.254/latest/meta-data/").unwrap();
        let public_ip: IpAddr = "93.184.216.34".parse().unwrap();
        let lan_ip: IpAddr = "192.168.1.5".parse().unwrap();

        // Fail closed when remote_ip is None on hop 0 or cross-host redirect
        assert!(
            decide_redirect_hop(
                &public_initial,
                &public_initial,
                &public_other,
                false,
                false,
                0,
                None
            )
            .is_err()
        );
        assert!(
            decide_redirect_hop(
                &public_initial,
                &public_initial,
                &public_other,
                false,
                false,
                1,
                None
            )
            .is_err()
        );

        // Fail closed when peer IP is non-public on hop 0
        assert!(
            decide_redirect_hop(
                &public_initial,
                &public_initial,
                &public_same,
                false,
                false,
                0,
                Some(lan_ip)
            )
            .is_err()
        );

        // Public peer redirecting to LAN, loopback, metadata, or https->http downgrade -> refused
        for bad in [&lan_target, &loopback_target, &metadata_target, &downgrade] {
            assert!(
                decide_redirect_hop(
                    &public_initial,
                    &public_initial,
                    bad,
                    false,
                    false,
                    0,
                    Some(public_ip)
                )
                .is_err(),
                "{bad} must be refused"
            );
        }

        // Public peer without secret header redirecting to another public HTTPS host -> allowed
        assert_eq!(
            decide_redirect_hop(
                &public_initial,
                &public_initial,
                &public_other,
                false,
                false,
                0,
                Some(public_ip)
            )
            .unwrap(),
            public_other
        );

        // Secret header present -> cross-host redirect refused, same-host allowed
        assert!(
            decide_redirect_hop(
                &public_initial,
                &public_initial,
                &public_other,
                false,
                true,
                0,
                Some(public_ip)
            )
            .is_err()
        );
        assert_eq!(
            decide_redirect_hop(
                &public_initial,
                &public_initial,
                &public_same,
                false,
                true,
                0,
                Some(public_ip)
            )
            .unwrap(),
            public_same
        );

        // allow_lan = true -> cross-host refused, same-host allowed
        let lan_init = Url::parse("http://127.0.0.1:8080/a").unwrap();
        let lan_same = Url::parse("http://127.0.0.1:8080/b").unwrap();
        assert!(
            decide_redirect_hop(
                &lan_init,
                &lan_init,
                &public_other,
                true,
                false,
                0,
                Some(lan_ip)
            )
            .is_err()
        );
        assert_eq!(
            decide_redirect_hop(
                &lan_init,
                &lan_init,
                &lan_same,
                true,
                false,
                0,
                Some(lan_ip)
            )
            .unwrap(),
            lan_same
        );

        // Redirects to official MetaBrainz hosts are refused on both public and allow_lan branches
        for mb in [
            "https://musicbrainz.org/ws/2/artist",
            "https://api.listenbrainz.org/1/user/x",
            "https://coverartarchive.org/release/abc",
        ] {
            let mb_url = Url::parse(mb).unwrap();
            assert!(
                decide_redirect_hop(
                    &public_initial,
                    &public_initial,
                    &mb_url,
                    false,
                    false,
                    0,
                    Some(public_ip)
                )
                .is_err(),
                "public redirect to {mb} must be refused"
            );
            let mb_next = Url::parse(&format!("{mb}/next")).unwrap();
            assert!(
                decide_redirect_hop(&mb_url, &mb_url, &mb_next, true, false, 0, Some(public_ip))
                    .is_err(),
                "allow_lan same-host redirect on {mb} must be refused"
            );
        }

        // allow_lan = true after a public peer hit latches public-only and refuses non-public literals
        assert!(
            decide_redirect_hop(
                &lan_init,
                &lan_init,
                &lan_same,
                true,
                false,
                0,
                Some(public_ip)
            )
            .is_err(),
            "allow_lan same-host redirect to non-public literal after public peer must be refused"
        );
    }

    #[tokio::test]
    async fn fetch_with_deadline_aborts_slow_loris_promptly() {
        struct AbortOnDrop(tokio::task::JoinHandle<()>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = AbortOnDrop(tokio::spawn(async move {
            if let Ok((_socket, _)) = listener.accept().await {
                std::future::pending::<()>().await;
            }
        }));

        let factory = HttpClientFactory::new().unwrap();
        let fetcher = FeedFetcher::new(
            factory.card_feed_public().clone(),
            factory.card_feed().clone(),
        );
        let url = format!("http://127.0.0.1:{port}/slow");
        let spec = FetchFeedSpec {
            url: &url,
            format: CardFeedFormat::Json,
            allow_lan: true,
            secret_header: None,
        };
        let started = Instant::now();
        let err = fetcher
            .fetch_with_deadline(&spec, Duration::from_millis(50))
            .await
            .unwrap_err();
        let elapsed = started.elapsed();
        assert!(matches!(err, FeedFetchError::Transport(_)), "{err:?}");
        assert!(
            elapsed >= Duration::from_millis(35) && elapsed < Duration::from_secs(2),
            "slow-loris should abort near deadline, elapsed={elapsed:?}"
        );
    }

    #[tokio::test]
    async fn fetch_refuses_legacy_metabrainz_urls_before_network_io() {
        let factory = HttpClientFactory::new().unwrap();
        let fetcher = FeedFetcher::new(
            factory.card_feed_public().clone(),
            factory.card_feed().clone(),
        );
        for url in [
            "https://musicbrainz.org/ws/2/artist",
            "https://api.listenbrainz.org/1/user/test/listens",
            "https://coverartarchive.org/release/abc",
        ] {
            let spec = FetchFeedSpec {
                url,
                format: CardFeedFormat::Json,
                allow_lan: true,
                secret_header: None,
            };
            let err = fetcher.fetch(&spec).await.unwrap_err();
            assert!(
                matches!(err, FeedFetchError::Refused(_)),
                "{url}: expected Refused before connect, got {err:?}"
            );
        }
    }
}
