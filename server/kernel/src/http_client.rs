//! The single factory for outbound HTTP clients.
//!
//! The factory owns timeouts, pool behavior, and the DroppedNeedle
//! User-Agent. It builds its clients once at boot: the shared one follows
//! redirects, the [`no_redirect`](HttpClientFactory::no_redirect) one never
//! does, for callers that validate every hop themselves or must not be
//! bounced to another host, the
//! [`same_host_redirects`](HttpClientFactory::same_host_redirects) one
//! follows only a hop that stays on the first URL's host, for services
//! that take a key in a header.
//! The [`lan_probe`](HttpClientFactory::lan_probe) one reaches only
//! private and loopback addresses, for the setup guide's look at the
//! services on the user's own network; the
//! [`public_no_redirect`](HttpClientFactory::public_no_redirect) and
//! [`public_direct_no_redirect`](HttpClientFactory::public_direct_no_redirect)
//! ones reach only publicly routable addresses directly without a proxy;
//! [`safe_lan_no_redirect`](HttpClientFactory::safe_lan_no_redirect) reaches
//! any non-blocked address directly with standard timeouts; and
//! [`lan_no_redirect`](HttpClientFactory::lan_no_redirect) restricts plain
//! local-network traffic to private and loopback addresses directly.
//! Every factory client trusts the public roots compiled in plus the system
//! store, which `SSL_CERT_FILE` and `SSL_CERT_DIR` override, so a service
//! behind a private CA works once that CA is in either.
//! [`health_check_client`](HttpClientFactory::health_check_client) is
//! plain-HTTP only and skips loading root certificates.
//! Provider rates live in the providers crate's rate table, and every
//! provider in that crate sends through its executor, which paces,
//! retries and cools down.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{
    Client, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::{Attempt, Policy},
};
use thiserror::Error;

/// Default total request timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default TCP/TLS connect timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Default idle connections kept per host.
pub const DEFAULT_MAX_IDLE_PER_HOST: usize = 50;
/// Default User-Agent contact address.
pub const DEFAULT_CONTACT_EMAIL: &str = "contact@droppedneedle.com";

/// Outbound client tuning, read from the deployment environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpSettings {
    /// Total request timeout.
    pub timeout: Duration,
    /// TCP/TLS connect timeout.
    pub connect_timeout: Duration,
    /// Idle connections kept per host.
    pub max_idle_per_host: usize,
    /// Contact address carried in the User-Agent.
    pub contact_email: String,
}

impl Default for HttpSettings {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_idle_per_host: DEFAULT_MAX_IDLE_PER_HOST,
            contact_email: DEFAULT_CONTACT_EMAIL.to_owned(),
        }
    }
}

impl HttpSettings {
    /// The User-Agent every outbound request carries. MusicBrainz asks for
    /// an application name, version and contact address. musicbrainz.org's
    /// edge drops connections whose User-Agent starts with `DroppedNeedle/`,
    /// so the name is `DroppedNeedleApp`. The version keeps v2's leading `v`,
    /// the form MetaBrainz's gateway matches (their reply, 2026-11-02).
    pub fn user_agent(&self) -> String {
        format!(
            "DroppedNeedleApp/v{} ({}; https://www.droppedneedle.com)",
            env!("CARGO_PKG_VERSION"),
            self.contact_email
        )
    }
}

/// Builds the outbound clients. Cheap to clone; build once at boot.
#[derive(Debug, Clone)]
pub struct HttpClientFactory {
    client: Client,
    no_redirect: Client,
    same_host: Client,
    public_no_redirect: Client,
    public_direct_no_redirect: Client,
    safe_lan_no_redirect: Client,
    lan_no_redirect: Client,
    card_feed_public: Client,
    card_feed: Client,
    remote_audio: Client,
    lan_probe: Client,
}

impl HttpClientFactory {
    /// Build all outbound clients with the default settings.
    pub fn new() -> Result<Self, HttpClientError> {
        Self::with_settings(&HttpSettings::default())
    }

    /// Build all outbound clients from the deployment settings.
    pub fn with_settings(settings: &HttpSettings) -> Result<Self, HttpClientError> {
        // TLS 1.2 is the floor for every outbound HTTPS call (Sonos Cloud
        // speakers and their Control API also require it). rustls supports
        // only TLS 1.2 and 1.3; setting it explicitly keeps that contract.
        let builder = || {
            Client::builder()
                .user_agent(settings.user_agent())
                .timeout(settings.timeout)
                .connect_timeout(settings.connect_timeout)
                .pool_max_idle_per_host(settings.max_idle_per_host)
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
        };
        let public_resolver = || {
            Arc::new(FilteredResolver {
                filter: IpFilter::Public,
                timeout: PUBLIC_LOOKUP_TIMEOUT,
                append_root_dot: true,
            })
        };
        Ok(Self {
            client: builder().build()?,
            no_redirect: builder().redirect(Policy::none()).build()?,
            same_host: builder()
                .redirect(Policy::custom(|attempt| {
                    if same_host_hop(&attempt) {
                        attempt.follow()
                    } else {
                        attempt.stop()
                    }
                }))
                .build()?,
            // A caller that follows hops itself uses this once an answer
            // came from the internet: direct (no proxy) so a deployment proxy
            // cannot bypass DNS filtering or peer checks, and a name that
            // resolves only to private or loopback addresses is refused.
            public_no_redirect: builder()
                .redirect(Policy::none())
                .no_proxy()
                .dns_resolver(public_resolver())
                .build()?,
            // Long-lived public streams (no total timeout): direct (no proxy),
            // redirects off, and public-only DNS filtering.
            public_direct_no_redirect: Client::builder()
                .user_agent(settings.user_agent())
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
                .connect_timeout(settings.connect_timeout)
                .redirect(Policy::none())
                .no_proxy()
                .dns_resolver(public_resolver())
                .build()?,
            // Direct (no proxy) with standard request timeouts and a resolver
            // that drops every always-blocked address while keeping single-label
            // internal hostnames (K8s, Docker, Tailscale, localhost) resolving.
            safe_lan_no_redirect: builder()
                .redirect(Policy::none())
                .no_proxy()
                .dns_resolver(Arc::new(FilteredResolver {
                    filter: IpFilter::SafeLan,
                    timeout: PUBLIC_LOOKUP_TIMEOUT,
                    append_root_dot: false,
                }))
                .build()?,
            // Direct (no proxy) with standard request timeouts and a resolver
            // that keeps only private and loopback addresses (`keep_lan_address`),
            // so plain http traffic cannot DNS-rebind onto the public internet.
            lan_no_redirect: builder()
                .redirect(Policy::none())
                .no_proxy()
                .dns_resolver(Arc::new(FilteredResolver {
                    filter: IpFilter::LanOnly,
                    timeout: PUBLIC_LOOKUP_TIMEOUT,
                    append_root_dot: false,
                }))
                .build()?,
            // Admin-configured named card feeds with `allow_lan = false`:
            // direct (no proxy), redirects off, tight 5 s / 3 s timeouts, and
            // public-only DNS so a configured proxy or DNS rebind cannot reach
            // LAN or cloud metadata addresses.
            card_feed_public: Client::builder()
                .user_agent(settings.user_agent())
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
                .timeout(CARD_FEED_TIMEOUT)
                .connect_timeout(CARD_FEED_CONNECT_TIMEOUT)
                .redirect(Policy::none())
                .no_proxy()
                .dns_resolver(public_resolver())
                .build()?,
            // Admin-configured named card feeds with `allow_lan = true`:
            // direct (no proxy), redirects off, tight timeouts, and a resolver
            // that strips every always-blocked address on every lookup.
            card_feed: Client::builder()
                .user_agent(settings.user_agent())
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
                .timeout(CARD_FEED_TIMEOUT)
                .connect_timeout(CARD_FEED_CONNECT_TIMEOUT)
                .redirect(Policy::none())
                .no_proxy()
                .dns_resolver(Arc::new(FilteredResolver {
                    filter: IpFilter::SafeLan,
                    timeout: CARD_FEED_LOOKUP_TIMEOUT,
                    append_root_dot: false,
                }))
                .build()?,
            // Remote server audio: no total timeout (a long track streams
            // for minutes; the caller times the answer and each chunk), and
            // no redirects, so a server token never goes to another host.
            remote_audio: Client::builder()
                .user_agent(settings.user_agent())
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
                .connect_timeout(settings.connect_timeout)
                .redirect(Policy::none())
                .build()?,
            // The setup guide asks fixed names on the user's network, and a
            // name the network's DNS passes upstream must not reach the
            // internet or a cloud metadata address.
            lan_probe: Client::builder()
                .user_agent(settings.user_agent())
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
                .timeout(LAN_PROBE_TIMEOUT)
                .connect_timeout(LAN_PROBE_TIMEOUT)
                .redirect(Policy::none())
                .no_proxy()
                .dns_resolver(Arc::new(FilteredResolver {
                    filter: IpFilter::LanOnly,
                    timeout: LAN_LOOKUP_TIMEOUT,
                    append_root_dot: true,
                }))
                .build()?,
        })
    }

    /// The shared client for upstreams with default behavior.
    pub fn shared(&self) -> &Client {
        &self.client
    }

    /// The same client with redirects off: a 3xx comes back as the
    /// response instead of being followed.
    pub fn no_redirect(&self) -> &Client {
        &self.no_redirect
    }

    /// The same client following a redirect only while it stays on the
    /// host the request was sent to (`same_host_hop`): a key sent in
    /// a header goes to no other address. Any other 3xx comes back as the
    /// response.
    pub fn same_host_redirects(&self) -> &Client {
        &self.same_host
    }

    /// For audio streamed from the user's own remote servers (Jellyfin,
    /// Navidrome, Plex): no total timeout and no redirects.
    pub fn remote_audio(&self) -> &Client {
        &self.remote_audio
    }

    /// Standalone client for local loopback/LAN health checks
    /// (`health_check.rs`): no proxy, redirects off, no total timeout, and
    /// built-in/system root certificates disabled so `--health-check` skips
    /// scanning the CA store on every probe and cannot fail on a corrupt
    /// `SSL_CERT_FILE`. Plain HTTP only.
    pub fn health_check_client() -> Result<Client, HttpClientError> {
        Ok(Client::builder()
            .user_agent(HttpSettings::default().user_agent())
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .redirect(Policy::none())
            .no_proxy()
            .tls_built_in_root_certs(false)
            .build()?)
    }

    /// For the setup guide's keyless look at the services on the user's
    /// network: a name resolves only to the addresses [`keep_lan_address`]
    /// keeps, with no proxy (so the connection goes to those addresses), no
    /// redirects, no cookies and [`LAN_PROBE_TIMEOUT`] for the whole
    /// request. A URL naming an address instead of a host is not resolved,
    /// so its caller checks the address itself.
    pub fn lan_probe(&self) -> &Client {
        &self.lan_probe
    }

    /// Redirects off and no proxy: a name resolves only to the addresses
    /// [`is_public_ip`] keeps, so it never lands on the user's network or a
    /// cloud metadata address. A URL naming an address instead of a host is
    /// not resolved, so its caller checks the address itself with
    /// [`url_is_non_public_literal`].
    pub fn public_no_redirect(&self) -> &Client {
        &self.public_no_redirect
    }

    /// As [`public_no_redirect`](Self::public_no_redirect), with no total
    /// request timeout for long-lived public streams such as plugin audio URLs.
    pub fn public_direct_no_redirect(&self) -> &Client {
        &self.public_direct_no_redirect
    }

    /// Redirects off, no proxy, standard request timeouts, and DNS filtered to
    /// drop every [`is_always_blocked_ip`] address while allowing private,
    /// loopback, and public hosts (for `https://` OIDC and custom LRCLIB).
    pub fn safe_lan_no_redirect(&self) -> &Client {
        &self.safe_lan_no_redirect
    }

    /// Redirects off, no proxy, standard request timeouts, and DNS filtered to
    /// keep only [`keep_lan_address`] addresses (for plain `http://` OIDC so
    /// DNS rebinding cannot send cleartext credentials to the public internet).
    pub fn lan_no_redirect(&self) -> &Client {
        &self.lan_no_redirect
    }

    /// For admin-configured named card feeds with `allow_lan = false`:
    /// redirects off, no proxy, tight 5 s total / 3 s connect timeouts, and
    /// `FilteredResolver` so names resolve only to globally routable addresses.
    pub fn card_feed_public(&self) -> &Client {
        &self.card_feed_public
    }

    /// For admin-configured addresses (named card feeds with `allow_lan = true`
    /// and scrobble servers): redirects off, no proxy, tight 5 s / 3 s timeouts,
    /// and DNS resolution filtered to drop every [`is_always_blocked_ip`] address.
    pub fn card_feed(&self) -> &Client {
        &self.card_feed
    }
}

/// The whole of one [`HttpClientFactory::lan_probe`] request: lookup,
/// connect and body.
pub const LAN_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// One name lookup for [`HttpClientFactory::lan_probe`].
const LAN_LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
/// Total request timeout for [`HttpClientFactory::card_feed`].
pub const CARD_FEED_TIMEOUT: Duration = Duration::from_secs(5);
/// TCP/TLS connect timeout for [`HttpClientFactory::card_feed`].
pub const CARD_FEED_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// One DNS lookup timeout for [`HttpClientFactory::card_feed`].
const CARD_FEED_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

/// Alibaba Cloud metadata IPv4 address (sits inside `100.64.0.0/10`).
const METADATA_V4: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 200);
/// AWS IMDS IPv6 address (sits inside `fc00::/7`).
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// Whether `ip` is a strictly private LAN address: RFC 1918 IPv4 (`10/8`,
/// `172.16/12`, `192.168/16`) or IPv6 ULA (`fc00::/7`), excluding loopback,
/// CGNAT (`100.64/10`), link-local, cloud metadata, multicast, and public IPs.
/// IPv4-mapped IPv6 addresses are canonicalized before checking.
pub fn is_private_lan_ip(ip: IpAddr) -> bool {
    if is_always_blocked_ip(ip) {
        return false;
    }
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == 10 || (a == 172 && (16..32).contains(&b)) || (a == 192 && b == 168)
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Whether a local-network client may connect to `address`: private
/// (10/8, 172.16/12, 192.168/16), carrier-grade NAT (100.64/10), loopback
/// and unique local (fc00::/7) addresses, IPv4 ones written as IPv6
/// included. Everything [`is_always_blocked_ip`] refuses is always rejected.
pub fn keep_lan_address(address: IpAddr) -> bool {
    if is_always_blocked_ip(address) {
        return false;
    }
    match address.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == 10
                || a == 127
                || (a == 172 && (16..32).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => v6 == Ipv6Addr::LOCALHOST || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Whether an address is globally routable: the rule a hop that has left
/// for the internet keeps. Private, loopback, link-local, carrier-grade NAT
/// (100.64/10, cloud metadata's 100.100.100.200 included), unique local,
/// unspecified, multicast, broadcast and documentation addresses are not,
/// and an address that embeds an IPv4 one (mapped, 6to4) is judged by that
/// address.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240)
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            if segments[0] == 0x2002 {
                // 6to4: the IPv4 address sits in the next 32 bits.
                let [_, _, a, b, c, d, ..] = v6.octets();
                return is_public_ip(IpAddr::V4(Ipv4Addr::new(a, b, c, d)));
            }
            let global_unicast = (segments[0] & 0xe000) == 0x2000;
            // 2001::/23 (IETF assignments, Teredo inside) and 2001:db8::/32
            // (documentation).
            let special = segments[0] == 0x2001 && (segments[1] < 0x0200 || segments[1] == 0x0db8);
            global_unicast && !special
        }
    }
}

/// Whether an address is never a legitimate service, LAN ones included:
/// `0.0.0.0/8`, link-local (`169.254.0.0/16` and `fe80::/10`, cloud metadata's
/// `169.254.169.254` among them), unspecified (`::`), multicast (`224.0.0.0/4`
/// and `ff00::/8`), broadcast / Class E reserved (`240.0.0.0/4`), Teredo
/// (`2001:0000::/32`), RFC 8215 local-use NAT64 (`64:ff9b:1::/48`), and the two
/// metadata addresses `100.100.100.200` and `fd00:ec2::254`. IPv4 addresses
/// embedded in IPv4-mapped (`::ffff:0:0/96`), IPv4-translated
/// (`::ffff:0:0:0/96`), IPv4-compatible (`::/96`), 6to4 (`2002::/16`), or
/// well-known NAT64 (`64:ff9b::/96`) IPv6 prefixes are judged by the embedded
/// IPv4 address.
pub fn is_always_blocked_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let first = v4.octets()[0];
            first == 0
                || first >= 240
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4 == METADATA_V4
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            if segments[0] == 0x2002 {
                // 6to4: the embedded IPv4 address sits in octets 2..6.
                let [_, _, a, b, c, d, ..] = v6.octets();
                if is_always_blocked_ip(IpAddr::V4(Ipv4Addr::new(a, b, c, d))) {
                    return true;
                }
            }
            if segments[0] == 0x0064 && segments[1] == 0xff9b {
                // RFC 8215 local-use NAT64 (`64:ff9b:1::/48`): never a legitimate service.
                if segments[2] == 0x0001 {
                    return true;
                }
                // Well-known NAT64 (`64:ff9b::/96`): IPv4 sits in the low 32 bits.
                if segments[2..6] == [0, 0, 0, 0] {
                    let oct = v6.octets();
                    if is_always_blocked_ip(IpAddr::V4(Ipv4Addr::new(
                        oct[12], oct[13], oct[14], oct[15],
                    ))) {
                        return true;
                    }
                }
            }
            if segments[0..6] == [0, 0, 0, 0, 0xffff, 0] {
                // RFC 2765 IPv4-translated (`::ffff:0:0:0/96`): IPv4 sits in the low 32 bits.
                let oct = v6.octets();
                if is_always_blocked_ip(IpAddr::V4(Ipv4Addr::new(
                    oct[12], oct[13], oct[14], oct[15],
                ))) {
                    return true;
                }
            }
            if segments[0..6] == [0, 0, 0, 0, 0, 0]
                && !v6.is_unspecified()
                && v6 != Ipv6Addr::LOCALHOST
            {
                // Deprecated IPv4-compatible IPv6 (`::/96` excluding `::` and `::1`).
                let oct = v6.octets();
                if is_always_blocked_ip(IpAddr::V4(Ipv4Addr::new(
                    oct[12], oct[13], oct[14], oct[15],
                ))) {
                    return true;
                }
            }
            v6.is_unspecified()
                || v6.is_multicast()
                || (segments[0] & 0xffc0) == 0xfe80
                || (segments[0] == 0x2001 && segments[1] == 0x0000)
                || v6 == METADATA_V6
        }
    }
}

/// The address a URL names, when it names one instead of a host.
pub fn literal_ip(url: &Url) -> Option<IpAddr> {
    match url.host() {
        Some(url::Host::Ipv4(v4)) => Some(IpAddr::V4(v4)),
        Some(url::Host::Ipv6(v6)) => Some(IpAddr::V6(v6)),
        _ => None,
    }
}

/// Whether a URL names an address, or a loopback name, that a hop may not
/// take: private, loopback, link-local, CGNAT and unique local included,
/// and `localhost` or any name under it. A trailing dot, which a URL keeps,
/// names the same host.
pub fn url_is_non_public_literal(url: &Url) -> bool {
    if let Some(ip) = literal_ip(url) {
        return !is_public_ip(ip);
    }
    url.host_str().is_some_and(|host| {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        host == "localhost" || host.ends_with(".localhost")
    })
}

/// Whether a URL names an IP literal that is not a private or loopback
/// address [`keep_lan_address`] keeps.
pub fn url_is_non_lan_literal(url: &Url) -> bool {
    literal_ip(url).is_some_and(|ip| !keep_lan_address(ip))
}

/// Whether a URL names an address no service may be reached at, whatever
/// the caller's own network: see [`is_always_blocked_ip`].
pub fn url_is_always_blocked_literal(url: &Url) -> bool {
    literal_ip(url).is_some_and(is_always_blocked_ip)
}

/// One name lookup for [`HttpClientFactory::public_no_redirect`].
const PUBLIC_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Why [`HttpClientFactory::public_no_redirect`]'s lookup gave no address.
#[derive(Debug, Error)]
#[error("the name has no public address")]
pub struct PublicLookupError;

/// What a [`HttpClientFactory::public_no_redirect`] failure means when its
/// lookup refused every address: a policy refusal, not a transport fault.
pub fn is_public_lookup_error(error: &reqwest::Error) -> bool {
    let first: &(dyn std::error::Error + 'static) = error;
    std::iter::successors(Some(first), |inner| inner.source())
        .any(|inner| inner.is::<PublicLookupError>())
}

/// Why a LAN-only lookup gave no address.
#[derive(Debug, Error)]
#[error("the name has no private address")]
pub struct LanLookupError;

/// Whether a LAN-only client failure came from its resolver refusing every
/// resolved address: a policy refusal, not a transport fault.
pub fn is_lan_lookup_error(error: &reqwest::Error) -> bool {
    let first: &(dyn std::error::Error + 'static) = error;
    std::iter::successors(Some(first), |inner| inner.source())
        .any(|inner| inner.is::<LanLookupError>())
}

/// What a [`HttpClientFactory::lan_probe`] request's failure means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanProbeFailure {
    /// The name does not resolve, or only to addresses it may not reach.
    NotFound,
    /// Nothing answered in time, or the connection was refused or broke.
    NoAnswer,
    /// Anything else.
    Other,
}

/// Read a [`HttpClientFactory::lan_probe`] request's error.
pub fn lan_probe_failure(error: &reqwest::Error) -> LanProbeFailure {
    if is_lan_lookup_error(error) {
        return LanProbeFailure::NotFound;
    }
    if error.is_timeout() || error.is_connect() || error.is_body() || error.is_request() {
        LanProbeFailure::NoAnswer
    } else {
        LanProbeFailure::Other
    }
}

/// Why [`HttpClientFactory::card_feed`] or [`HttpClientFactory::safe_lan_no_redirect`]'s
/// lookup gave no allowed address.
#[derive(Debug, Error)]
#[error("the name resolves only to blocked addresses")]
pub struct CardFeedLookupError;

/// Whether a safe-LAN client failure came from the resolver dropping every
/// resolved address as always-blocked.
pub fn is_card_feed_lookup_error(error: &reqwest::Error) -> bool {
    let first: &(dyn std::error::Error + 'static) = error;
    std::iter::successors(Some(first), |inner| inner.source())
        .any(|inner| inner.is::<CardFeedLookupError>())
}

/// Address policy applied to every IP returned by [`FilteredResolver`].
#[derive(Clone, Copy)]
enum IpFilter {
    Public,
    SafeLan,
    LanOnly,
}

impl IpFilter {
    fn allows(self, ip: IpAddr) -> bool {
        match self {
            Self::Public => is_public_ip(ip),
            Self::SafeLan => !is_always_blocked_ip(ip),
            Self::LanOnly => keep_lan_address(ip),
        }
    }

    fn error(self) -> Box<dyn std::error::Error + Send + Sync> {
        match self {
            Self::Public => Box::new(PublicLookupError),
            Self::SafeLan => Box::new(CardFeedLookupError),
            Self::LanOnly => Box::new(LanLookupError),
        }
    }
}

/// Resolves names under a bounded timeout and keeps only addresses allowed by
/// `filter`. When `append_root_dot` is true, forces a trailing dot so search
/// domains cannot hijack lookups; when false, allows internal search domains
/// and `/etc/hosts` names while still filtering every returned address.
struct FilteredResolver {
    filter: IpFilter,
    timeout: Duration,
    append_root_dot: bool,
}

impl Resolve for FilteredResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let filter = self.filter;
        let timeout = self.timeout;
        let raw = name.as_str();
        let query = if self.append_root_dot {
            format!("{}.", raw.trim_end_matches('.'))
        } else {
            raw.to_owned()
        };
        Box::pin(async move {
            let lookup = tokio::net::lookup_host((query.as_str(), 0));
            let found: Vec<SocketAddr> = match tokio::time::timeout(timeout, lookup).await {
                Ok(Ok(addresses)) => addresses
                    .filter(|address| filter.allows(address.ip()))
                    .collect(),
                _ => Vec::new(),
            };
            if found.is_empty() {
                return Err(filter.error());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// Redirects [`HttpClientFactory::same_host_redirects`] follows at most.
pub const SAME_HOST_HOPS: usize = 3;

/// Whether a same-host redirect stays where the request was sent.
/// [`HttpClientFactory::same_host_redirects`] and `providers::newznab`'s API
/// redirects share this exact rule ([`same_host_redirect`]): the first
/// URL's host, no credentials, never from https to http, and the same port
/// as [`same_port`] reads it. `same_host_redirects` follows at most
/// [`SAME_HOST_HOPS`].
fn same_host_hop(attempt: &Attempt<'_>) -> bool {
    let previous = attempt.previous();
    let Some(first) = previous.first() else {
        return false;
    };
    if previous.len() > SAME_HOST_HOPS {
        return false;
    }
    let downgrade =
        attempt.url().scheme() == "http" && previous.iter().any(|url| url.scheme() == "https");
    !downgrade && same_host_redirect(first, attempt.url()).is_some()
}

/// Whether a URL may be fetched at all: http or https, with a host, no
/// credentials, and no address [`is_always_blocked_ip`] refuses. Its
/// fragment is dropped.
pub fn check_web_url(url: &Url) -> Option<Url> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.host_str().is_some_and(|host| !host.is_empty())
        || !url.username().is_empty()
        || url.password().is_some()
        || url_is_always_blocked_literal(url)
    {
        return None;
    }
    let mut next = url.clone();
    next.set_fragment(None);
    Some(next)
}

/// Longest bearer or API token accepted for an outbound HTTP header.
pub const MAX_HEADER_TOKEN_LEN: usize = 1024;

/// Whether a token may ride in an outbound HTTP header: non-empty, at most
/// [`MAX_HEADER_TOKEN_LEN`] bytes, and printable ASCII without spaces or
/// control characters.
#[must_use]
pub fn header_safe_token(token: &str) -> bool {
    if token.is_empty() || token.len() > MAX_HEADER_TOKEN_LEN {
        return false;
    }
    token.chars().all(|ch| ('\u{21}'..='\u{7e}').contains(&ch))
}

/// Official MetaBrainz domains that user- or admin-configured outbound endpoints
/// (custom scrobble servers, card feeds, ntfy servers, webhooks) must never target.
const METABRAINZ_DOMAINS: &[&str] = &[
    "musicbrainz.org",
    "listenbrainz.org",
    "coverartarchive.org",
    "metabrainz.org",
    "acousticbrainz.org",
    "bookbrainz.org",
    "critiquebrainz.org",
    "eventartarchive.org",
    "messybrainz.org",
];

/// True when `host` is an official MetaBrainz domain or subdomain.
#[must_use]
pub fn is_metabrainz_host(host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    METABRAINZ_DOMAINS.iter().any(|domain| {
        lower == *domain
            || lower
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// True when `url` targets an official MetaBrainz domain or subdomain.
#[must_use]
pub fn url_is_metabrainz(url: &Url) -> bool {
    url.host_str().is_some_and(is_metabrainz_host)
}

/// Where one web redirect may go: [`check_web_url`]'s rule and never from
/// https down to http. Its fragment is dropped.
pub fn web_hop(from: &Url, to: &Url) -> Option<Url> {
    if from.scheme() == "https" && to.scheme() != "https" {
        return None;
    }
    check_web_url(to)
}

/// Where an API redirect may stay: [`check_web_url`]'s rule, the same host
/// and [`same_port`]'s port rule. Its fragment is dropped.
pub fn same_host_redirect(from: &Url, to: &Url) -> Option<Url> {
    if from.host_str().is_none() || to.host_str() != from.host_str() {
        return None;
    }
    if !same_port(from, to) {
        return None;
    }
    check_web_url(to)
}

/// The same scheme on the same port, or http moving to https on the port
/// it named (Plex's `http://host:32400` to `https://host:32400`) or from
/// its default port to https's own.
fn same_port(first: &Url, to: &Url) -> bool {
    match (first.scheme(), to.scheme()) {
        ("http", "http") | ("https", "https") => {
            first.port_or_known_default() == to.port_or_known_default()
        }
        ("http", "https") => first.port() == to.port(),
        _ => false,
    }
}

/// Outbound client construction failure.
#[derive(Debug, Error)]
pub enum HttpClientError {
    /// The HTTP client could not be built (TLS backend or pool setup).
    #[error("cannot build HTTP client: {0}")]
    Build(#[from] reqwest::Error),
}

/// What went wrong with a request, safe to log, store or show.
///
/// A reqwest error prints the URL it was sent to, and that URL often
/// holds a secret: SABnzbd and Newznab take the API key as a query
/// parameter, and a user's base URL can carry userinfo or a proxy path.
/// This drops the URL and keeps the causes under it (connection refused,
/// timed out, bad certificate), which describe the socket and never the
/// request. Checked against reqwest 0.12.28 with hyper-util 0.1.21.
pub fn transport_error(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = error.to_string();
    append_causes(&error, &mut text);
    text.chars().take(300).collect()
}

/// Append what lies under `error`, one cause after another. A cause that
/// is itself a reqwest error is passed over, since it prints a URL of its
/// own and one borrowed here cannot have it removed (a redirect refused
/// under `https_only` nests one). What lies under it is still kept.
fn append_causes(error: &(dyn std::error::Error + 'static), text: &mut String) {
    let mut cause = error.source();
    while let Some(inner) = cause {
        if !inner.is::<reqwest::Error>() {
            text.push_str(": ");
            text.push_str(&inner.to_string());
        }
        cause = inner.source();
    }
}

/// Why a response body could not be read.
pub enum BodyError {
    /// The body is larger than the cap it was read under.
    TooLarge,
    /// The connection broke part-way. Never holds the request URL.
    Transport(String),
}

impl BodyError {
    /// A short fixed description, for errors that must not carry
    /// transport text.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::TooLarge => "answer too large",
            Self::Transport(_) => "body read failed",
        }
    }
}

/// Read a body, giving up as soon as it passes `cap` bytes, whether or
/// not the server declared its length.
pub async fn read_capped(
    mut response: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, BodyError> {
    if response
        .content_length()
        .is_some_and(|length| length > cap as u64)
    {
        return Err(BodyError::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| BodyError::Transport(transport_error(error)))?
    {
        if body.len() + chunk.len() > cap {
            return Err(BodyError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Why a body could not be written to a file.
pub enum FileBodyError {
    /// The body is larger than the cap it was read under.
    TooLarge,
    /// The connection broke part-way. Never holds the request URL.
    Transport(String),
    /// The file could not be written.
    Write(std::io::Error),
}

/// Write a body to `file` as it arrives, giving up as soon as it passes
/// `cap` bytes, whether or not the server declared its length: for an
/// answer too large to hold in memory. Answers the bytes written. What was
/// written before a failure stays in the file for the caller to remove.
pub async fn read_capped_to(
    mut response: reqwest::Response,
    cap: u64,
    file: &mut tokio::fs::File,
) -> Result<u64, FileBodyError> {
    use tokio::io::AsyncWriteExt as _;
    if response.content_length().is_some_and(|length| length > cap) {
        return Err(FileBodyError::TooLarge);
    }
    let mut written: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| FileBodyError::Transport(transport_error(error)))?
    {
        written = written.saturating_add(chunk.len() as u64);
        if written > cap {
            return Err(FileBodyError::TooLarge);
        }
        file.write_all(&chunk).await.map_err(FileBodyError::Write)?;
    }
    file.flush().await.map_err(FileBodyError::Write)?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    /// Serve one request with `reply` and return the request head.
    async fn one_request(client: Client, reply: &'static [u8]) -> (String, u16) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let pending =
            tokio::spawn(async move { client.get(format!("http://{address}/")).send().await });
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut raw = Vec::new();
        let mut chunk = [0u8; 1024];
        while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0, "client closed before sending headers");
            raw.extend_from_slice(&chunk[..read]);
        }
        socket.write_all(reply).await.unwrap();
        let status = pending.await.unwrap().unwrap().status().as_u16();
        (String::from_utf8(raw).unwrap().to_lowercase(), status)
    }

    /// Ask an HTTPS server whose certificate the test CA signed, with all 11
    /// factory clients and with `health_check_client()`.
    async fn ask_private_ca_server() -> (Vec<Result<u16, String>>, Result<u16, String>) {
        use tokio_rustls::rustls::{
            ServerConfig,
            pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _},
        };
        let cert =
            CertificateDer::from_pem_slice(include_bytes!("../testdata/tls/server.pem")).unwrap();
        let key =
            PrivateKeyDer::from_pem_slice(include_bytes!("../testdata/tls/server.key")).unwrap();
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                // A client that refuses the certificate ends the handshake.
                let Ok(mut stream) = acceptor.accept(socket).await else {
                    continue;
                };
                let mut head = [0u8; 4096];
                let _ = stream.read(&mut head).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")
                    .await;
                let _ = stream.shutdown().await;
            }
        });

        let factory = HttpClientFactory::new().unwrap();
        let mut answers = Vec::new();
        for client in [
            factory.shared(),
            factory.no_redirect(),
            factory.same_host_redirects(),
            factory.public_no_redirect(),
            factory.public_direct_no_redirect(),
            factory.safe_lan_no_redirect(),
            factory.lan_no_redirect(),
            factory.card_feed_public(),
            factory.card_feed(),
            factory.remote_audio(),
            factory.lan_probe(),
        ] {
            let answer = client.get(&url).send().await;
            answers.push(
                answer
                    .map(|response| response.status().as_u16())
                    .map_err(transport_error),
            );
        }
        let health_answer = HttpClientFactory::health_check_client()
            .unwrap()
            .get(&url)
            .send()
            .await
            .map(|response| response.status().as_u16())
            .map_err(transport_error);
        server.abort();
        (answers, health_answer)
    }

    /// A private CA is refused until `SSL_CERT_FILE` names it, then every
    /// factory client trusts it while `health_check_client()` still refuses it.
    /// Both phases run in child processes with proxy and CA variables isolated
    /// because reqwest reads them when building clients.
    #[tokio::test]
    async fn a_private_ca_is_trusted_through_ssl_cert_file() {
        const PHASE: &str = "DROPPEDNEEDLE_TEST_CA_PHASE";
        // Reads only the marker this test sets on its own child process.
        #[allow(clippy::disallowed_methods)]
        let phase = std::env::var_os(PHASE);
        match phase.as_deref().and_then(|value| value.to_str()) {
            Some("untrusted") => {
                let (factory_answers, health_answer) = ask_private_ca_server().await;
                assert_eq!(factory_answers.len(), 11);
                for answer in factory_answers {
                    let error = answer.unwrap_err();
                    assert!(error.contains("UnknownIssuer"), "{error}");
                }
                let error = health_answer.unwrap_err();
                assert!(error.contains("UnknownIssuer"), "{error}");
                return;
            }
            Some("trusted") => {
                let (factory_answers, health_answer) = ask_private_ca_server().await;
                assert_eq!(factory_answers.len(), 11);
                for answer in factory_answers {
                    assert_eq!(answer, Ok(204));
                }
                let error = health_answer.unwrap_err();
                assert!(
                    error.contains("UnknownIssuer"),
                    "health_check_client must ignore SSL_CERT_FILE: {error}"
                );
                return;
            }
            Some(other) => panic!("unexpected {PHASE}={other}"),
            None => {}
        }

        for (phase, ssl_cert_file) in [
            ("untrusted", None),
            (
                "trusted",
                Some(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/tls/ca.pem")),
            ),
        ] {
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "http_client::tests::a_private_ca_is_trusted_through_ssl_cert_file",
                ])
                .env(PHASE, phase)
                .env_remove("SSL_CERT_DIR");
            for var in [
                "HTTP_PROXY",
                "http_proxy",
                "HTTPS_PROXY",
                "https_proxy",
                "ALL_PROXY",
                "all_proxy",
            ] {
                command.env_remove(var);
            }
            match ssl_cert_file {
                Some(path) => {
                    command.env("SSL_CERT_FILE", path);
                }
                None => {
                    command.env_remove("SSL_CERT_FILE");
                }
            }
            let run = command.output().await.unwrap();
            let stdout = String::from_utf8_lossy(&run.stdout);
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert!(
                run.status.success(),
                "phase {phase} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
            assert!(
                stdout.contains("1 passed"),
                "phase {phase} did not report 1 passed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
    }

    /// A reqwest error found further down the chain keeps its URL, so its
    /// own line is left out while the causes beneath it still show.
    #[tokio::test]
    async fn a_nested_request_error_never_prints_its_url() {
        #[derive(Debug)]
        struct Outer(reqwest::Error);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("outer")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let nested = Client::new()
            .get(format!("http://{address}/?apikey=MARKERKEY7f3a91"))
            .send()
            .await
            .unwrap_err();
        assert!(nested.to_string().contains("MARKERKEY7f3a91"));

        let mut text = String::from("outer");
        append_causes(&Outer(nested), &mut text);
        assert!(!text.contains("MARKERKEY7f3a91"), "{text}");
        assert!(text.contains("client error"), "{text}");
    }

    /// A same-host redirect keeps its port, except that http may move to
    /// https on the port it named or from its default port to https's own.
    #[test]
    fn a_same_host_hop_keeps_its_port() {
        let hop =
            |from: &str, to: &str| same_port(&Url::parse(from).unwrap(), &Url::parse(to).unwrap());
        assert!(hop("http://h:32400/", "https://h:32400/"));
        assert!(hop("http://h/", "https://h/"));
        assert!(!hop("http://h:32400/", "https://h:8443/"));
        assert!(!hop("http://h:32400/", "https://h/"));
        assert!(!hop("http://h/", "https://h:8443/"));
        assert!(!hop("http://h:8080/", "http://h:8081/"));
        assert!(!hop("https://h/", "http://h/"));
        assert!(!hop("https://h:32400/", "http://h:32400/"));
    }

    /// The setup guide's client reaches private, unique local and loopback
    /// addresses only, however they are written.
    #[test]
    fn the_lan_probe_keeps_only_private_and_loopback_addresses() {
        let cases = [
            ("0.0.0.0", false),
            ("::", false),
            ("169.254.169.254", false),
            ("fe80::1", false),
            ("::ffff:169.254.169.254", false),
            ("::ffff:10.0.0.1", true),
            ("64:ff9b::1", false),
            ("ff02::1", false),
            ("100.100.100.200", false),
            ("fd00:ec2::254", false),
            ("172.17.0.2", true),
            ("fd12::1", true),
            ("::1", true),
            ("127.0.0.1", true),
            ("192.168.1.20", true),
            ("100.64.0.1", true),
            ("172.32.0.1", false),
            ("8.8.8.8", false),
            ("2606:4700::1111", false),
        ];
        for (address, kept) in cases {
            let ip: IpAddr = address.parse().unwrap();
            assert_eq!(keep_lan_address(ip), kept, "{address}");
        }
    }

    /// The public and never-allowed checks, as the SSRF rules read them:
    /// private, loopback, carrier-grade NAT, unique local, metadata and
    /// embedded IPv4 forms are never public; only metadata, link-local and
    /// unspecified addresses are refused even for LAN services.
    #[test]
    fn only_globally_routable_addresses_are_public() {
        let public = [
            "8.8.8.8",
            "1.1.1.1",
            "2606:4700::1111",
            "2001:4860:4860::8888",
            "2002:0808:0808::",
        ];
        let non_public = [
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.20",
            "127.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.100.100.200",
            "0.0.0.0",
            "::",
            "::1",
            "fe80::1",
            "fd00:ec2::254",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "2002:7f00:1::",
        ];
        for address in public {
            let ip: IpAddr = address.parse().unwrap();
            assert!(is_public_ip(ip), "{address} is public");
            assert!(!is_always_blocked_ip(ip), "{address} is not always blocked");
        }
        for address in non_public {
            let ip: IpAddr = address.parse().unwrap();
            assert!(!is_public_ip(ip), "{address} is not public");
        }
        for address in [
            "169.254.169.254",
            "fe80::1",
            "100.100.100.200",
            "fd00:ec2::254",
            "0.0.0.0",
            "::",
            "::ffff:169.254.169.254",
        ] {
            let ip: IpAddr = address.parse().unwrap();
            assert!(is_always_blocked_ip(ip), "{address} is always blocked");
        }
        for address in ["127.0.0.1", "10.0.0.1", "192.168.1.5", "8.8.8.8"] {
            let ip: IpAddr = address.parse().unwrap();
            assert!(!is_always_blocked_ip(ip), "{address} may be a LAN service");
        }
    }

    /// A web URL is http(s), has a host, and carries no credentials or
    /// never-allowed address; its fragment is dropped.
    #[test]
    fn a_web_url_is_plain_http_or_https() {
        let check = |raw: &str| check_web_url(&Url::parse(raw).unwrap()).map(|url| url.to_string());
        assert_eq!(
            check("https://indexer.test/a/b?x=1#frag").as_deref(),
            Some("https://indexer.test/a/b?x=1")
        );
        assert_eq!(
            check("http://127.0.0.1:8080/nzb").as_deref(),
            Some("http://127.0.0.1:8080/nzb")
        );
        for refused in [
            "file:///etc/passwd",
            "ftp://indexer.test/x.nzb",
            "https://user:pass@indexer.test/x.nzb",
            "https://user@indexer.test/x.nzb",
            "http://169.254.169.254/latest/meta-data",
            "http://100.100.100.200/latest/meta-data",
            "http://[fd00:ec2::254]/latest",
        ] {
            assert!(
                check(refused).is_none(),
                "{refused} is not a web address a grab may use"
            );
        }
    }

    /// A loopback name is refused however a URL spells it, a trailing dot
    /// included, and an IPv4 address written as IPv6 is judged as itself.
    #[test]
    fn a_loopback_name_is_never_public() {
        let check = |raw: &str| url_is_non_public_literal(&Url::parse(raw).unwrap());
        for refused in [
            "http://localhost/x",
            "http://sub.localhost/x",
            "http://localhost./x",
            "http://sub.localhost./x",
            "http://LOCALHOST./x",
            "http://[::ffff:127.0.0.1]/x",
            "http://127.0.0.1/x",
            "http://10.1.2.3/x",
        ] {
            assert!(check(refused), "{refused} is not public");
        }
        for allowed in [
            "https://indexer.test/x",
            "http://8.8.8.8/x",
            "http://[::ffff:8.8.8.8]/x",
        ] {
            assert!(!check(allowed), "{allowed} is public");
        }
    }

    /// A web hop follows an http(s) address with no credentials and never
    /// takes https down to http; its fragment is dropped.
    #[test]
    fn a_web_hop_never_downgrades_from_https() {
        let hop = |from: &str, to: &str| {
            web_hop(&Url::parse(from).unwrap(), &Url::parse(to).unwrap()).map(|url| url.to_string())
        };
        assert_eq!(
            hop("https://cdn.test/a.nzb", "https://other.test/b.nzb#frag").as_deref(),
            Some("https://other.test/b.nzb")
        );
        assert_eq!(
            hop("http://cdn.test/a.nzb", "https://cdn.test/b.nzb").as_deref(),
            Some("https://cdn.test/b.nzb")
        );
        assert!(hop("https://cdn.test/a.nzb", "http://cdn.test/b.nzb").is_none());
        for refused in [
            "file:///etc/passwd",
            "ftp://cdn.test/b.nzb",
            "https://user:pass@cdn.test/b.nzb",
            "http://169.254.169.254/b.nzb",
        ] {
            assert!(
                hop("https://cdn.test/a.nzb", refused).is_none(),
                "{refused} is not a hop a grab may take"
            );
        }
    }

    /// A same-host redirect keeps the host and port, moves http to https
    /// only on the port it named, and never takes https down to http.
    #[test]
    fn a_same_host_redirect_keeps_the_host_and_port() {
        let hop = |from: &str, to: &str| {
            same_host_redirect(&Url::parse(from).unwrap(), &Url::parse(to).unwrap())
                .map(|url| url.to_string())
        };
        assert_eq!(
            hop(
                "https://indexer.test/api",
                "https://indexer.test/api/v2#frag"
            )
            .as_deref(),
            Some("https://indexer.test/api/v2")
        );
        assert_eq!(
            hop(
                "http://indexer.test:8443/api",
                "https://indexer.test:8443/api"
            )
            .as_deref(),
            Some("https://indexer.test:8443/api")
        );
        assert_eq!(
            hop("http://indexer.test/api", "https://indexer.test/api").as_deref(),
            Some("https://indexer.test/api")
        );
        for refused in [
            "http://indexer.test/api",
            "https://indexer.test:8443/api",
            "https://other.test/api",
            "https://user:pass@indexer.test/api",
            "ftp://indexer.test/api",
        ] {
            assert!(
                hop("https://indexer.test/api", refused).is_none(),
                "{refused} leaves the indexer's host or port"
            );
        }
        for refused in [
            "https://indexer.test:8443/api",
            "https://indexer.test/api",
            "http://indexer.test:8081/api",
        ] {
            assert!(
                hop("http://indexer.test:8080/api", refused).is_none(),
                "{refused} changes the port http named"
            );
        }
    }

    /// The public client refuses a name that resolves to a loopback or
    /// private address, and says the refusal was the lookup's; a literal
    /// address is the caller's check.
    #[tokio::test]
    async fn the_public_client_refuses_private_resolution() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let factory = HttpClientFactory::new().unwrap();
        let error = factory
            .public_no_redirect()
            .get(format!("http://localhost:{port}/"))
            .send()
            .await
            .unwrap_err();
        assert!(
            is_public_lookup_error(&error),
            "the refusal comes from the public lookup: {error}"
        );
        assert!(
            url_is_non_public_literal(&Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap()),
            "a loopback literal is refused before the lookup"
        );
    }

    #[tokio::test]
    async fn both_clients_send_the_contact_user_agent_and_only_one_redirects() {
        let settings = HttpSettings {
            contact_email: "ops@example.org".to_owned(),
            ..HttpSettings::default()
        };
        let factory = HttpClientFactory::with_settings(&settings).unwrap();
        let redirect: &[u8] = b"HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

        let (head, status) = one_request(factory.no_redirect().clone(), redirect).await;
        assert_eq!(status, 302, "the no-redirect client hands back the 3xx");
        assert!(head.contains("user-agent: droppedneedleapp/v"));
        assert!(head.contains("ops@example.org"));

        let ok: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        let (head, status) = one_request(factory.shared().clone(), ok).await;
        assert_eq!(status, 200);
        assert!(head.contains(&format!(
            "user-agent: {}",
            settings.user_agent().to_lowercase()
        )));
    }

    #[test]
    fn always_blocked_ip_covers_metadata_zero_net_and_ipv6_embeddings() {
        for blocked in [
            "0.0.0.0",
            "0.1.2.3",
            "169.254.169.254",
            "169.254.0.1",
            "100.100.100.200",
            "::",
            "fe80::1",
            "febf::dead:beef",
            "fd00:ec2::254",
            "::ffff:169.254.169.254",
            "::ffff:0.1.2.3",
            "::ffff:100.100.100.200",
            "2002:a9fe:a9fe::1",
            "2002:0000:0001::1",
            "2002:6464:64c8::1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b::0.0.0.1",
            "64:ff9b::100.100.100.200",
            "64:ff9b:1::1",
            "64:ff9b:1::a9fe:a9fe",
            "::169.254.169.254",
            "::0.1.2.3",
            "::100.100.100.200",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(is_always_blocked_ip(ip), "{blocked} must be always-blocked");
            assert!(!is_public_ip(ip), "{blocked} must not be public");
        }

        for allowed in [
            "127.0.0.1",
            "10.0.0.5",
            "192.168.1.50",
            "1.1.1.1",
            "::1",
            "fd12:3456:789a::1",
            "2606:4700:4700::1111",
            "2002:0101:0101::1",
            "64:ff9b::1.1.1.1",
            "::1.1.1.1",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(
                !is_always_blocked_ip(ip),
                "{allowed} must not be always-blocked"
            );
        }
        assert!(!is_public_ip("64:ff9b::1.1.1.1".parse().unwrap()));
        assert!(!is_public_ip("::1.1.1.1".parse().unwrap()));
    }

    #[tokio::test]
    async fn card_feed_clients_enforce_redirect_and_public_resolver_policies() {
        let factory = HttpClientFactory::new().unwrap();
        let redirect: &[u8] = b"HTTP/1.1 302 Found\r\nlocation: http://169.254.169.254/latest/meta-data/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        let (_, status) = one_request(factory.card_feed().clone(), redirect).await;
        assert_eq!(status, 302);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let err = factory
            .card_feed_public()
            .get(format!("http://localhost:{port}/"))
            .send()
            .await
            .unwrap_err();
        assert!(
            is_public_lookup_error(&err),
            "card_feed_public must refuse loopback lookup: {err}"
        );
    }

    #[test]
    fn always_blocked_ip_covers_multicast_broadcast_reserved_translated_and_teredo() {
        for blocked in [
            "224.0.0.1",
            "239.255.255.250",
            "255.255.255.255",
            "240.0.0.1",
            "ff02::1",
            "ff0e::1",
            "::ffff:0:169.254.169.254",
            "::ffff:0:100.100.100.200",
            "::ffff:0:0.0.0.1",
            "2001:0::1",
            "2001:0000:4136:e378:8000:63bf:3fff:fdd2",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(is_always_blocked_ip(ip), "{blocked} must be always-blocked");
            assert!(!is_public_ip(ip), "{blocked} must not be public");
            assert!(
                !keep_lan_address(ip),
                "{blocked} must never be kept by keep_lan_address"
            );
        }
    }

    #[test]
    fn metabrainz_host_covers_cover_art_and_sister_domains() {
        for blocked in [
            "musicbrainz.org",
            "beta.musicbrainz.org.",
            "  MUSICBRAINZ.ORG.  ",
            "api.listenbrainz.org",
            "API.LISTENBRAINZ.ORG",
            "coverartarchive.org",
            "sub.coverartarchive.org.",
            "metabrainz.org",
            "acousticbrainz.org",
            "bookbrainz.org",
            "critiquebrainz.org",
            "eventartarchive.org",
            "messybrainz.org",
        ] {
            assert!(is_metabrainz_host(blocked), "{blocked} must be blocked");
        }
        for allowed in [
            "notmusicbrainz.org",
            "musicbrainz.org.example.com",
            "coverartarchive.org.example.com",
            "example.com",
        ] {
            assert!(!is_metabrainz_host(allowed), "{allowed} must be allowed");
        }
        for blocked_url in [
            "https://musicbrainz.org/ws/2/artist",
            "https://beta.musicbrainz.org./ws/2/artist",
            "https://API.LISTENBRAINZ.ORG/1/user/x",
            "https://coverartarchive.org/release/abc",
            "https://sub.coverartarchive.org/release/abc",
            "https://musicbrainz\u{3002}org/ws/2/artist",
        ] {
            let parsed = Url::parse(blocked_url).unwrap();
            assert!(url_is_metabrainz(&parsed), "{blocked_url} must be blocked");
        }
        assert!(!url_is_metabrainz(
            &Url::parse("https://notmusicbrainz.org/api").unwrap()
        ));
        assert!(url_is_non_lan_literal(
            &Url::parse("http://8.8.8.8/token").unwrap()
        ));
        assert!(url_is_non_lan_literal(
            &Url::parse("http://169.254.169.254/latest").unwrap()
        ));
        assert!(!url_is_non_lan_literal(
            &Url::parse("http://127.0.0.1:8080/token").unwrap()
        ));
        assert!(!url_is_non_lan_literal(
            &Url::parse("http://100.64.0.1/token").unwrap()
        ));
        assert!(!url_is_non_lan_literal(
            &Url::parse("http://idp.local/token").unwrap()
        ));
    }

    /// `public_no_redirect`, `public_direct_no_redirect`, `safe_lan_no_redirect`,
    /// and `lan_no_redirect` all ignore `HTTP_PROXY` / `ALL_PROXY` so a
    /// deployment proxy cannot bypass DNS filtering or `remote_addr()`.
    #[tokio::test]
    async fn public_no_redirect_ignores_http_proxy() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[allow(clippy::disallowed_methods)]
        // Subprocess test reads child sentinel env vars directly.
        if std::env::var("DN_PROXY_TRAP_CHILD").ok().as_deref() == Some("1") {
            let localhost_target = std::env::var("DN_PROXY_TRAP_LOCALHOST").unwrap();
            let loopback_target = std::env::var("DN_PROXY_TRAP_LOOPBACK").unwrap();
            let factory = HttpClientFactory::new().unwrap();

            for (label, client) in [
                ("public_no_redirect", factory.public_no_redirect()),
                (
                    "public_direct_no_redirect",
                    factory.public_direct_no_redirect(),
                ),
            ] {
                let err = client
                    .get(&localhost_target)
                    .send()
                    .await
                    .expect_err("public client must bypass proxy and refuse localhost");
                assert!(
                    is_public_lookup_error(&err),
                    "{label}: expected public lookup refusal, got: {err}"
                );
            }

            for (label, client) in [
                ("safe_lan_no_redirect", factory.safe_lan_no_redirect()),
                ("lan_no_redirect", factory.lan_no_redirect()),
            ] {
                for target in [&loopback_target, &localhost_target] {
                    let resp = client
                        .get(target)
                        .send()
                        .await
                        .unwrap_or_else(|e| panic!("{label} to {target} failed: {e}"));
                    assert_eq!(resp.status().as_u16(), 200, "{label} {target}");
                    let body = String::from_utf8(
                        read_capped(resp, 64)
                            .await
                            .unwrap_or_else(|_| panic!("{label} {target} body read failed")),
                    )
                    .unwrap();
                    assert_eq!(
                        body, "direct",
                        "{label} {target} must reach target directly, not proxy"
                    );
                }
            }
            return;
        }

        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&proxy_hits);
        let proxy_task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = proxy_listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nproxy",
                    )
                    .await;
            }
        });

        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = target_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 6\r\nconnection: close\r\n\r\ndirect",
                    )
                    .await;
            }
        });

        let proxy_url = format!("http://{proxy_addr}");
        let exe = std::env::current_exe().unwrap();
        let output = tokio::process::Command::new(exe)
            .args([
                "--exact",
                "http_client::tests::public_no_redirect_ignores_http_proxy",
                "--nocapture",
            ])
            .env("DN_PROXY_TRAP_CHILD", "1")
            .env(
                "DN_PROXY_TRAP_LOCALHOST",
                format!("http://localhost:{target_port}/"),
            )
            .env(
                "DN_PROXY_TRAP_LOOPBACK",
                format!("http://127.0.0.1:{target_port}/"),
            )
            .env("HTTP_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("HTTPS_PROXY", &proxy_url)
            .env("https_proxy", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env("all_proxy", &proxy_url)
            .env("NO_PROXY", "")
            .env("no_proxy", "")
            .output()
            .await
            .unwrap();

        proxy_task.abort();
        target_task.abort();
        assert_eq!(
            proxy_hits.load(Ordering::SeqCst),
            0,
            "hardened clients must not send requests through HTTP_PROXY"
        );
        assert!(
            output.status.success(),
            "child test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// `public_direct_no_redirect` refuses redirects and private lookups, while
    /// `safe_lan_no_redirect` and `lan_no_redirect` refuse redirects and honor
    /// `settings.timeout` instead of `card_feed`'s 5 s cap.
    #[tokio::test]
    async fn direct_and_lan_clients_enforce_redirects_and_timeouts() {
        let factory = HttpClientFactory::new().unwrap();
        let redirect: &[u8] = b"HTTP/1.1 302 Found\r\nlocation: http://169.254.169.254/latest/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

        let (_, status) = one_request(factory.public_direct_no_redirect().clone(), redirect).await;
        assert_eq!(status, 302, "public_direct_no_redirect refuses redirects");
        let (_, status) = one_request(factory.safe_lan_no_redirect().clone(), redirect).await;
        assert_eq!(status, 302, "safe_lan_no_redirect refuses redirects");
        let (_, status) = one_request(factory.lan_no_redirect().clone(), redirect).await;
        assert_eq!(status, 302, "lan_no_redirect refuses redirects");

        // `public_direct_no_redirect` has no total timeout even when `settings.timeout` is tiny;
        // `safe_lan_no_redirect` and `lan_no_redirect` enforce `settings.timeout`.
        let tight = HttpClientFactory::with_settings(&HttpSettings {
            timeout: Duration::from_millis(40),
            ..HttpSettings::default()
        })
        .unwrap();
        let hang_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hang_addr = hang_listener.local_addr().unwrap();
        let hang_task = tokio::spawn(async move {
            if let Ok((mut socket, _)) = hang_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = socket.read(&mut buf).await;
                std::future::pending::<()>().await;
            }
        });
        let gated_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gated_addr = gated_listener.local_addr().unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let release_srv = Arc::clone(&release);
        let gated_task = tokio::spawn(async move {
            if let Ok((mut socket, _)) = gated_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = socket.read(&mut buf).await;
                release_srv.notified().await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });

        let direct_client = tight.public_direct_no_redirect().clone();
        let direct_req = tokio::spawn(async move {
            direct_client
                .get(format!("http://{gated_addr}/"))
                .send()
                .await
        });

        let err = tight
            .safe_lan_no_redirect()
            .get(format!("http://{hang_addr}/"))
            .send()
            .await
            .expect_err("safe_lan_no_redirect enforces settings.timeout");
        assert!(err.is_timeout(), "expected timeout, got: {err}");

        release.notify_one();
        let resp = direct_req
            .await
            .unwrap()
            .expect("public_direct_no_redirect has no total timeout");
        assert_eq!(resp.status().as_u16(), 200);
        hang_task.abort();
        gated_task.abort();
    }
}
