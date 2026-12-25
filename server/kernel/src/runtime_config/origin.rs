//! A web origin (scheme, host and port), as browsers send it in `Origin`
//! and as an admin states this server's own addresses.

use std::fmt;

use axum::http::{
    Uri,
    uri::{Authority, Scheme},
};

/// A web origin: scheme, host and port, with the scheme's default port
/// filled in so `https://music.lan` and `https://music.lan:443` are equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    scheme: String,
    host: String,
    port: u16,
}

impl Origin {
    /// The origin of an absolute `http` or `https` URL. `None` for anything
    /// else, including the `null` a sandboxed page sends.
    pub fn from_url(url: &str) -> Option<Self> {
        let uri: Uri = url.trim().parse().ok()?;
        Self::new(uri.scheme_str()?, uri.authority()?)
    }

    /// The origin a request was addressed to: its scheme and its `Host`
    /// value (`host` or `host:port`).
    pub fn from_host(scheme: &str, host: &str) -> Option<Self> {
        Self::new(scheme, &host.trim().parse().ok()?)
    }

    /// An address an admin typed, as pasted from the address bar: `http` or
    /// `https`, a host and an optional port, with at most a trailing `/`.
    /// The error is the reason it was refused, worded to follow the entry.
    pub fn from_stated(text: &str) -> Result<Self, String> {
        const NOT_AN_ADDRESS: &str = "is not a web address";
        const NO_SCHEME: &str = "must start with http:// or https://";
        const WILDCARD: &str = "has a wildcard in it: list each address in full";
        let text = text.trim();
        if text.is_empty() {
            return Err("is empty".to_owned());
        }
        if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("has a space in it".to_owned());
        }
        if text.contains('*') {
            return Err(WILDCARD.to_owned());
        }
        let lower = text.to_ascii_lowercase();
        if !lower.starts_with("http://") && !lower.starts_with("https://") {
            return Err(NO_SCHEME.to_owned());
        }
        let url = reqwest::Url::parse(text).map_err(|_| NOT_AN_ADDRESS.to_owned())?;
        if text.contains('@') || !url.username().is_empty() || url.password().is_some() {
            return Err("has a user name or password in it".to_owned());
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err("must end after the host and port: leave out the ? or # part".to_owned());
        }
        if url.path() != "/" {
            return Err(
                "must end after the host and port: a path, the base path included, is not \
                 part of it"
                    .to_owned(),
            );
        }
        if url.port() == Some(0) {
            return Err("has port 0: a port is between 1 and 65535".to_owned());
        }
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            return Err(NOT_AN_ADDRESS.to_owned());
        };
        // The parser decodes `%2A` in a host to `*`.
        if host.contains('*') {
            return Err(WILDCARD.to_owned());
        }
        // Through the parser the check itself uses, so a saved address is
        // one a request's `Origin` can equal.
        Self::from_url(&format!("{}://{host}:{port}", url.scheme()))
            .ok_or_else(|| NOT_AN_ADDRESS.to_owned())
    }

    /// The text a browser sends as `Origin`: the default port left out.
    pub fn serialized(&self) -> String {
        let default_port = if self.scheme == Scheme::HTTPS.as_str() {
            443
        } else {
            80
        };
        if self.port == default_port {
            format!("{}://{}", self.scheme, self.host)
        } else {
            self.to_string()
        }
    }

    /// The host, lower-cased, an IPv6 address in its brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// True for an `https` origin.
    pub fn is_https(&self) -> bool {
        self.scheme == Scheme::HTTPS.as_str()
    }

    /// True when both are on the same host, whatever the scheme and port.
    pub fn same_host(&self, other: &Self) -> bool {
        self.host == other.host
    }

    fn new(scheme: &str, authority: &Authority) -> Option<Self> {
        let scheme = scheme.to_ascii_lowercase();
        let default_port = if scheme == Scheme::HTTP.as_str() {
            80
        } else if scheme == Scheme::HTTPS.as_str() {
            443
        } else {
            return None;
        };
        let host = authority.host();
        if host.is_empty() {
            return None;
        }
        // Whatever follows the host must be a real port: `Authority` reads
        // one it cannot parse as absent, which would pass for the default.
        let after_userinfo = authority.as_str().rsplit('@').next()?;
        let port = match after_userinfo.strip_prefix(host)? {
            "" => default_port,
            // Digits only: `u16` parsing alone takes a leading `+`.
            port => port
                .strip_prefix(':')
                .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))?
                .parse()
                .ok()?,
        };
        Some(Self {
            host: host.to_ascii_lowercase(),
            scheme,
            port,
        })
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}:{}", self.scheme, self.host, self.port)
    }
}

/// Scrubbing-safe validation message returned when a masked secret is submitted
/// against a changed or invalid target origin. Never echoes URLs or secrets.
pub const ORIGIN_CHANGED_REASON: &str =
    "Server address changed; re-enter or clear this secret before saving or testing.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SchemeKind {
    Http,
    Https,
}

/// Whether a masked-secret origin check is running on a save or a live probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepMode {
    /// Save path: empty -> empty is allowed (no target exists before or after);
    /// empty -> non-empty, non-empty -> empty, unparseable, or origin mismatch fail closed.
    Save,
    /// Probe path: both stored and submitted must parse to equal [`TargetOrigin`]s.
    Probe,
}

/// Why a target URL could not be parsed into a canonical [`TargetOrigin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOriginError {
    /// Input is blank after trimming ASCII spaces.
    Empty,
    /// Input contains control characters or internal whitespace.
    ControlOrWhitespace,
    /// Scheme is missing or not `http://` / `https://`.
    InvalidScheme,
    /// Raw authority contains `@` (userinfo) or `\` (backslash confusion).
    UserinfoOrBackslash,
    /// `reqwest::Url::parse` rejected the URL.
    InvalidUrl,
    /// Port is `0` or cannot be resolved for the scheme.
    InvalidPort,
    /// Host is absent or empty.
    MissingHost,
}

impl fmt::Display for TargetOriginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "target URL is empty",
            Self::ControlOrWhitespace => "target URL contains control characters or whitespace",
            Self::InvalidScheme => "target URL must use http:// or https://",
            Self::UserinfoOrBackslash => {
                "target URL authority must not contain userinfo or backslashes"
            }
            Self::InvalidUrl => "target URL is not a valid URL",
            Self::InvalidPort => "target URL has an invalid port",
            Self::MissingHost => "target URL is missing a host",
        })
    }
}

impl std::error::Error for TargetOriginError {}

/// Canonical outbound target origin (`scheme://host:port`), parsed through
/// `reqwest::Url::parse` so masked-secret checks match the exact parser used by
/// outbound `reqwest::Client` requests.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TargetOrigin {
    scheme: SchemeKind,
    host: String,
    port: u16,
}

impl TargetOrigin {
    /// Parse `raw` into a canonical `http`/`https` target origin.
    ///
    /// Rejects control characters and internal whitespace before WHATWG URL
    /// parsing, rejects `@` and `\` in the raw authority (allowing `@` in URL
    /// paths such as Mastodon feeds), rejects port `0`, resolves scheme default
    /// ports (`80` / `443`), and preserves trailing host dots verbatim.
    pub fn parse(raw: &str) -> Result<Self, TargetOriginError> {
        if raw.chars().any(char::is_control) {
            return Err(TargetOriginError::ControlOrWhitespace);
        }
        let trimmed = raw.trim_ascii();
        if trimmed.is_empty() {
            return Err(TargetOriginError::Empty);
        }
        if trimmed.chars().any(char::is_whitespace) {
            return Err(TargetOriginError::ControlOrWhitespace);
        }

        let (scheme, after_scheme) = if trimmed.len() >= 7
            && trimmed.as_bytes()[..7].eq_ignore_ascii_case(b"http://")
        {
            (SchemeKind::Http, &trimmed[7..])
        } else if trimmed.len() >= 8 && trimmed.as_bytes()[..8].eq_ignore_ascii_case(b"https://") {
            (SchemeKind::Https, &trimmed[8..])
        } else {
            return Err(TargetOriginError::InvalidScheme);
        };

        let authority_end = after_scheme
            .find(['/', '?', '#'])
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..authority_end];
        if authority.is_empty() {
            return Err(TargetOriginError::MissingHost);
        }
        if authority.contains('@') || authority.contains('\\') {
            return Err(TargetOriginError::UserinfoOrBackslash);
        }

        let url = reqwest::Url::parse(trimmed).map_err(|_| TargetOriginError::InvalidUrl)?;
        let parsed_scheme = match url.scheme() {
            "http" => SchemeKind::Http,
            "https" => SchemeKind::Https,
            _ => return Err(TargetOriginError::InvalidScheme),
        };
        if parsed_scheme != scheme {
            return Err(TargetOriginError::InvalidScheme);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(TargetOriginError::UserinfoOrBackslash);
        }
        if url.port() == Some(0) {
            return Err(TargetOriginError::InvalidPort);
        }
        let Some(host) = url.host_str().filter(|host| !host.is_empty()) else {
            return Err(TargetOriginError::MissingHost);
        };
        let Some(port) = url.port_or_known_default() else {
            return Err(TargetOriginError::InvalidPort);
        };
        Ok(Self {
            scheme,
            host: host.to_owned(),
            port,
        })
    }

    /// Enforce origin binding when a masked secret would keep a non-empty stored
    /// secret. Call only when `resolve_on_save == KeepStored` and the stored
    /// secret is non-empty.
    pub fn check_masked_keep(
        stored_url: &str,
        submitted_url: &str,
        mode: KeepMode,
    ) -> Result<(), &'static str> {
        if mode == KeepMode::Save && stored_url.trim().is_empty() && submitted_url.trim().is_empty()
        {
            return Ok(());
        }
        let Ok(stored) = Self::parse(stored_url) else {
            return Err(ORIGIN_CHANGED_REASON);
        };
        let Ok(submitted) = Self::parse(submitted_url) else {
            return Err(ORIGIN_CHANGED_REASON);
        };
        if stored != submitted {
            return Err(ORIGIN_CHANGED_REASON);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_is_digits_only() {
        assert!(Origin::from_url("http://music.lan:+80").is_none());
        assert!(Origin::from_host("http", "music.lan:+80").is_none());
        assert_eq!(
            Origin::from_url("http://music.lan:80"),
            Origin::from_host("http", "music.lan")
        );
    }

    #[test]
    fn target_origin_parse_canonicalizes_equivalent_origins() {
        let same_pairs = [
            ("http://nas", "HTTP://NAS:80/"),
            (
                "https://example.com/a",
                "HTTPS://EXAMPLE.COM:443/b/c?x=1#top",
            ),
            (
                "https://mastodon.social/@artist.rss",
                "https://MASTODON.SOCIAL:443/feed",
            ),
            (
                "https://mastodon.social?user=@artist",
                "https://mastodon.social/",
            ),
            ("http://[0:0::1]:8080/api", "http://[::1]:8080/other"),
            ("http://127.1:8080", "http://127.0.0.1:8080"),
            ("http://0177.0.0.1:8080", "http://127.0.0.1:8080"),
            (
                "https://münchen.de/path",
                "https://xn--mnchen-3ya.de:443/other",
            ),
            (
                "  https://sabnzbd.:8080/api  ",
                "https://SABNZBD.:8080/other",
            ),
        ];
        for (left, right) in same_pairs {
            let a = TargetOrigin::parse(left).unwrap_or_else(|e| panic!("{left:?}: {e}"));
            let b = TargetOrigin::parse(right).unwrap_or_else(|e| panic!("{right:?}: {e}"));
            assert_eq!(a, b, "{left:?} vs {right:?}");
        }
    }

    #[test]
    fn target_origin_distinguishes_different_origins() {
        let different_pairs = [
            // Scheme downgrade on same port (including explicit 443).
            ("https://host:443", "http://host:443"),
            ("https://host:8443", "http://host:8443"),
            ("https://host", "http://host"),
            // Trailing dot preserved verbatim (search-domain / vhost isolation).
            ("https://sabnzbd", "https://sabnzbd."),
            ("http://sabnzbd:8080", "http://sabnzbd.:8080"),
            // Port change.
            ("http://127.0.0.1:8080", "http://127.0.0.1:8081"),
            ("https://host:443", "https://host:8443"),
            // Host change.
            ("https://good.example", "https://evil.example"),
            ("http://[::1]:8080", "http://127.0.0.1:8080"),
        ];
        for (left, right) in different_pairs {
            let a = TargetOrigin::parse(left).unwrap_or_else(|e| panic!("{left:?}: {e}"));
            let b = TargetOrigin::parse(right).unwrap_or_else(|e| panic!("{right:?}: {e}"));
            assert_ne!(a, b, "{left:?} vs {right:?}");
        }
    }

    #[test]
    fn target_origin_rejects_malformed_userinfo_backslash_control_and_port_zero() {
        let cases = [
            ("", TargetOriginError::Empty),
            ("   ", TargetOriginError::Empty),
            ("http://host\n", TargetOriginError::ControlOrWhitespace),
            ("http://host\r", TargetOriginError::ControlOrWhitespace),
            ("http://ho\tst", TargetOriginError::ControlOrWhitespace),
            ("http://ho st", TargetOriginError::ControlOrWhitespace),
            ("http://host\x00", TargetOriginError::ControlOrWhitespace),
            (
                "\u{00a0}http://host",
                TargetOriginError::ControlOrWhitespace,
            ),
            ("ftp://host", TargetOriginError::InvalidScheme),
            ("file:///etc/passwd", TargetOriginError::InvalidScheme),
            ("javascript:alert(1)", TargetOriginError::InvalidScheme),
            ("host:8080", TargetOriginError::InvalidScheme),
            ("http:///path", TargetOriginError::MissingHost),
            (
                "http://user:pass@host",
                TargetOriginError::UserinfoOrBackslash,
            ),
            ("http://@host", TargetOriginError::UserinfoOrBackslash),
            (
                "https://legit.com@evil.com",
                TargetOriginError::UserinfoOrBackslash,
            ),
            (
                "http://[::1]@evil.com",
                TargetOriginError::UserinfoOrBackslash,
            ),
            (
                "https://legit.com\\@evil.com",
                TargetOriginError::UserinfoOrBackslash,
            ),
            (
                "https://legit.com\\path",
                TargetOriginError::UserinfoOrBackslash,
            ),
            ("http://host:0", TargetOriginError::InvalidPort),
            ("https://host:0/api", TargetOriginError::InvalidPort),
            ("http://host:+80", TargetOriginError::InvalidUrl),
            ("http://:8080", TargetOriginError::InvalidUrl),
        ];
        for (raw, expected) in cases {
            assert_eq!(TargetOrigin::parse(raw), Err(expected), "raw={raw:?}");
        }
    }

    #[test]
    fn check_masked_keep_enforces_save_and_probe_modes() {
        // Save permits empty -> empty; Probe rejects empty -> empty.
        assert_eq!(
            TargetOrigin::check_masked_keep("", "", KeepMode::Save),
            Ok(())
        );
        assert_eq!(
            TargetOrigin::check_masked_keep("  ", "", KeepMode::Save),
            Ok(())
        );
        assert_eq!(
            TargetOrigin::check_masked_keep("", "", KeepMode::Probe),
            Err(ORIGIN_CHANGED_REASON)
        );

        // Empty <-> non-empty fails closed in both modes.
        for mode in [KeepMode::Save, KeepMode::Probe] {
            assert_eq!(
                TargetOrigin::check_masked_keep("", "https://evil.example", mode),
                Err(ORIGIN_CHANGED_REASON)
            );
            assert_eq!(
                TargetOrigin::check_masked_keep("https://legit.example", "", mode),
                Err(ORIGIN_CHANGED_REASON)
            );
            assert_eq!(
                TargetOrigin::check_masked_keep("not-a-url", "not-a-url", mode),
                Err(ORIGIN_CHANGED_REASON)
            );
            assert_eq!(
                TargetOrigin::check_masked_keep(
                    "https://legit.example:443/a",
                    "https://LEGIT.EXAMPLE/b",
                    mode
                ),
                Ok(())
            );
            assert_eq!(
                TargetOrigin::check_masked_keep(
                    "https://legit.example:443",
                    "http://legit.example:443",
                    mode
                ),
                Err(ORIGIN_CHANGED_REASON)
            );
            assert_eq!(
                TargetOrigin::check_masked_keep(
                    "https://legit.example",
                    "https://legit.example.",
                    mode
                ),
                Err(ORIGIN_CHANGED_REASON)
            );
        }
    }
}
