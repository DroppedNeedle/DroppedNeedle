//! Outbound HTTP for admin-listed ListenBrainz-compatible scrobble servers.
//!
//! One wrapper holds the kernel factory's `card_feed()` client: direct (no
//! proxy), redirects off, five seconds total and three seconds connect, and
//! a resolver that drops every always-blocked address. Each send checks the
//! parsed base again, refuses an always-blocked peer after the response, and
//! reads only a validate-token answer (capped at 16 KiB). Submit bodies are
//! never read; the status and `Content-Type` header classify the answer.
//! Nothing here reaches `droppedneedle_providers`.

use std::fmt;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Url};
use serde::Deserialize;

use droppedneedle_kernel::http_client::{
    BodyError, check_web_url, is_always_blocked_ip, is_metabrainz_host, read_capped,
    url_is_metabrainz,
};

use super::models::ServerCheck;

/// Longest server address accepted, in bytes.
pub const MAX_BASE_BYTES: usize = 2_048;
/// Longest user token accepted, in bytes.
pub const MAX_TOKEN_BYTES: usize = 512;
/// Largest validate-token answer read.
const VALIDATE_CAP: usize = 16 * 1024;

/// Why a server address was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseRefused {
    /// Longer than [`MAX_BASE_BYTES`].
    Length,
    /// Holds a control character.
    Control,
    /// Not a valid http or https address.
    Invalid,
    /// Not http or https.
    Scheme,
    /// Carries credentials.
    Credentials,
    /// Carries a query or fragment.
    Query,
    /// Names an always-blocked address.
    Blocked,
    /// Names an official ListenBrainz or MusicBrainz host.
    Official,
}

impl fmt::Display for BaseRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "The address is too long.",
            Self::Control => "The address contains control characters.",
            Self::Invalid => "The address must be a valid http:// or https:// address.",
            Self::Scheme => "The address must use http:// or https://.",
            Self::Credentials => "The address cannot include a username or password.",
            Self::Query => "The address cannot include a query or fragment.",
            Self::Blocked => "The address targets a blocked address.",
            Self::Official => "Official ListenBrainz and MusicBrainz hosts cannot be added.",
        })
    }
}

/// Normalize an admin-entered server base address: http(s), no credentials,
/// query or fragment, not an always-blocked literal or official MetaBrainz
/// host, and without a trailing slash or endpoint path.
pub fn normalize_base(raw: &str) -> Result<String, BaseRefused> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(BaseRefused::Control);
    }
    if trimmed.len() > MAX_BASE_BYTES {
        return Err(BaseRefused::Length);
    }
    if trimmed.len() < 8 {
        return Err(BaseRefused::Invalid);
    }
    let parsed = Url::parse(trimmed).map_err(|_| BaseRefused::Invalid)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(BaseRefused::Scheme);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BaseRefused::Credentials);
    }
    if !parsed.host_str().is_some_and(|host| !host.is_empty()) {
        return Err(BaseRefused::Invalid);
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(BaseRefused::Query);
    }
    let Some(mut url) = check_web_url(&parsed) else {
        return Err(BaseRefused::Blocked);
    };
    let Some(raw_host) = url.host_str() else {
        return Err(BaseRefused::Invalid);
    };
    if is_metabrainz_host(raw_host) {
        return Err(BaseRefused::Official);
    }
    let _ = url
        .path_segments_mut()
        .map_err(|_| BaseRefused::Invalid)?
        .pop_if_empty();
    let segments: Vec<String> = url
        .path_segments()
        .map(|parts| parts.map(str::to_owned).collect())
        .unwrap_or_default();
    let mut pop = 0usize;
    if segments.len() >= 2
        && segments[segments.len() - 2] == "1"
        && matches!(
            segments[segments.len() - 1].as_str(),
            "submit-listens" | "validate-token"
        )
    {
        pop = 2;
    } else if segments.last().is_some_and(|last| last == "1") {
        pop = 1;
    }
    if let Ok(mut parts) = url.path_segments_mut() {
        for _ in 0..pop {
            parts.pop();
        }
        parts.pop_if_empty();
    }
    let normalized = url.as_str().trim_end_matches('/').to_owned();
    if normalized.len() > MAX_BASE_BYTES {
        return Err(BaseRefused::Length);
    }
    Ok(normalized)
}

/// Whether a token can ride in `Authorization: Token <token>`.
pub fn token_is_sendable(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_TOKEN_BYTES
        && !token.chars().any(char::is_control)
        && HeaderValue::from_str(&format!("Token {token}")).is_ok()
}

/// How one submit or now-playing answer classifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitAnswer {
    /// 2xx, not a web page: delivered.
    Delivered,
    /// 2xx or 401/403 with an HTML body (proxy or SSO page): wait.
    PageAnswer,
    /// 3xx, 404 or 405: the address looks wrong; wait.
    AddressWrong,
    /// 401/403 without an HTML body: the token is refused.
    TokenRefused,
    /// 429: wait at least the server's Retry-After, in seconds.
    RateLimited { retry_after: Option<u64> },
    /// 5xx, transport, timeout or blocked peer: wait.
    Unreachable,
    /// Any other 4xx: this listen is refused.
    ListenRefused,
}

/// How a link's validate-token call answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenAnswer {
    /// 2xx JSON `valid: true`.
    Verified,
    /// 404 or 405: no token check exists.
    Unchecked,
    /// 2xx JSON `valid: false` or a non-HTML 401/403.
    Invalid,
    /// A web page, redirect or non-JSON 2xx/answer.
    NotApi,
    /// 5xx, 429 or transport; `retry_after` is in seconds.
    Unavailable { retry_after: Option<u64> },
}

/// The validate-token document a ListenBrainz-compatible server returns.
#[derive(Debug, Deserialize)]
struct ValidateToken {
    valid: bool,
}

/// The shape of a tokenless validate-token probe answer.
#[derive(Debug, Deserialize)]
struct ProbeAnswer {
    #[serde(default)]
    valid: Option<bool>,
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    error: Option<String>,
}

impl ProbeAnswer {
    fn is_listenbrainz(&self) -> bool {
        self.valid.is_some() || self.code.is_some() || self.error.is_some()
    }
}

/// Outbound client over the kernel factory's `card_feed()` client.
#[derive(Clone)]
pub struct ScrobblerClient {
    http: Client,
}

impl ScrobblerClient {
    /// Wrap the factory's `card_feed()` client.
    pub fn new(http: Client) -> Self {
        Self { http }
    }

    /// Check a token against `base` at `GET /1/validate-token`, reading a
    /// capped answer.
    pub async fn validate_token(&self, base: &str, token: &str) -> TokenAnswer {
        let Some(url) = endpoint(base, &["1", "validate-token"]) else {
            return TokenAnswer::Unavailable { retry_after: None };
        };
        let Some(header) = auth_header(token) else {
            return TokenAnswer::Invalid;
        };
        let response = match self
            .http
            .get(url)
            .header(AUTHORIZATION, header)
            .header(ACCEPT, "application/json")
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => return TokenAnswer::Unavailable { retry_after: None },
        };
        if blocked_peer(&response) {
            return TokenAnswer::Unavailable { retry_after: None };
        }
        let status = response.status().as_u16();
        let html = is_html_content_type(response.headers());
        let retry = retry_after(response.headers());
        match status {
            200..=299 => {
                if html {
                    return TokenAnswer::NotApi;
                }
                let bytes = match read_capped(response, VALIDATE_CAP).await {
                    Ok(bytes) => bytes,
                    Err(BodyError::TooLarge) => return TokenAnswer::NotApi,
                    Err(BodyError::Transport(_)) => {
                        return TokenAnswer::Unavailable { retry_after: None };
                    }
                };
                match serde_json::from_slice::<ValidateToken>(&bytes) {
                    Ok(answer) if answer.valid => TokenAnswer::Verified,
                    Ok(_) => TokenAnswer::Invalid,
                    Err(_) => TokenAnswer::NotApi,
                }
            }
            401 | 403 => {
                if html {
                    TokenAnswer::NotApi
                } else {
                    TokenAnswer::Invalid
                }
            }
            404 | 405 => TokenAnswer::Unchecked,
            429 => TokenAnswer::Unavailable { retry_after: retry },
            300..=399 => TokenAnswer::NotApi,
            500..=599 => TokenAnswer::Unavailable { retry_after: retry },
            _ => TokenAnswer::NotApi,
        }
    }

    /// Send one `single` listen.
    pub async fn submit(&self, base: &str, token: &str, body: &[u8]) -> SubmitAnswer {
        self.send_listen(base, token, body).await
    }

    /// Send one `playing_now` report through the same endpoint.
    pub async fn now_playing(&self, base: &str, token: &str, body: &[u8]) -> SubmitAnswer {
        self.send_listen(base, token, body).await
    }

    async fn send_listen(&self, base: &str, token: &str, body: &[u8]) -> SubmitAnswer {
        let Some(url) = endpoint(base, &["1", "submit-listens"]) else {
            return SubmitAnswer::Unreachable;
        };
        let Some(header) = auth_header(token) else {
            return SubmitAnswer::TokenRefused;
        };
        let response = match self
            .http
            .post(url)
            .header(AUTHORIZATION, header)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json")
            .body(body.to_vec())
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => return SubmitAnswer::Unreachable,
        };
        if blocked_peer(&response) {
            return SubmitAnswer::Unreachable;
        }
        let status = response.status().as_u16();
        let html = is_html_content_type(response.headers());
        let retry = retry_after(response.headers());
        let answer = match status {
            200..=299 => {
                if html {
                    SubmitAnswer::PageAnswer
                } else {
                    SubmitAnswer::Delivered
                }
            }
            300..=399 | 404 | 405 => SubmitAnswer::AddressWrong,
            401 | 403 => {
                if html {
                    SubmitAnswer::PageAnswer
                } else {
                    SubmitAnswer::TokenRefused
                }
            }
            429 => SubmitAnswer::RateLimited { retry_after: retry },
            500..=599 => SubmitAnswer::Unreachable,
            400..=499 => SubmitAnswer::ListenRefused,
            _ => SubmitAnswer::Unreachable,
        };
        drop(response);
        answer
    }

    /// Probe an admin-saved address without a token: `GET /1/validate-token`.
    pub async fn probe(&self, base: &str) -> ServerCheck {
        let Some(url) = endpoint(base, &["1", "validate-token"]) else {
            return ServerCheck::Unreachable;
        };
        let response = match self
            .http
            .get(url)
            .header(ACCEPT, "application/json")
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => return ServerCheck::Unreachable,
        };
        if blocked_peer(&response) {
            return ServerCheck::Unreachable;
        }
        let status = response.status().as_u16();
        let html = is_html_content_type(response.headers());
        match status {
            404 | 405 => ServerCheck::NoTokenCheck,
            200 | 400 | 401 => {
                if html {
                    return ServerCheck::NotListenbrainz;
                }
                match read_capped(response, VALIDATE_CAP).await {
                    Ok(bytes) => match serde_json::from_slice::<ProbeAnswer>(&bytes) {
                        Ok(answer) if answer.is_listenbrainz() => ServerCheck::Answers,
                        _ => ServerCheck::NotListenbrainz,
                    },
                    Err(_) => ServerCheck::NotListenbrainz,
                }
            }
            429 | 500..=599 => ServerCheck::Unreachable,
            300..=499 => ServerCheck::NotListenbrainz,
            _ => ServerCheck::NotListenbrainz,
        }
    }
}

fn endpoint(base: &str, tail: &[&str]) -> Option<Url> {
    let parsed = Url::parse(base).ok()?;
    let mut url = check_web_url(&parsed)?;
    if url_is_metabrainz(&url) {
        return None;
    }
    url.path_segments_mut().ok()?.extend(tail);
    Some(url)
}

fn auth_header(token: &str) -> Option<HeaderValue> {
    if !token_is_sendable(token) {
        return None;
    }
    let mut value = HeaderValue::from_str(&format!("Token {token}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

fn blocked_peer(response: &reqwest::Response) -> bool {
    !response
        .remote_addr()
        .is_some_and(|address| !is_always_blocked_ip(address.ip()))
}

/// Whether a response's Content-Type essence is HTML or XHTML.
fn is_html_content_type(headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let essence = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(essence.as_str(), "text/html" | "application/xhtml+xml")
}

fn retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .map(|seconds| (seconds.ceil() as u64).clamp(1, 3600))
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[test]
    fn base_addresses_normalize_and_refuse_unsafe_targets() {
        let cases = [
            (
                "https://scrobble.example/apis/listenbrainz/1/submit-listens/",
                "https://scrobble.example/apis/listenbrainz",
            ),
            (
                "https://scrobble.example/apis/listenbrainz/1/validate-token",
                "https://scrobble.example/apis/listenbrainz",
            ),
            (
                "https://scrobble.example/apis/listenbrainz/1/",
                "https://scrobble.example/apis/listenbrainz",
            ),
            ("http://scrobble.example/", "http://scrobble.example"),
        ];
        for (raw, want) in cases {
            assert_eq!(normalize_base(raw).as_deref(), Ok(want), "{raw}");
        }
        for refused in [
            "http://169.254.169.254/latest/meta-data",
            "http://[fe80::1]/apis",
            "http://0.0.0.0/apis",
            "http://100.100.100.200/apis",
            "http://[fd00:ec2::254]/apis",
            "https://user:pass@scrobble.example/apis",
            "https://scrobble.example/apis?x=1",
            "https://scrobble.example/apis#frag",
            "https://api.listenbrainz.org",
            "https://api.listenbrainz.org/1/submit-listens",
            "https://api.listenbrainz.org./1",
            "https://musicbrainz.org/ws",
            "https://metabrainz.org/",
            "https://sub.metabrainz.org/",
            "https://coverartarchive.org",
            "https://sub.coverartarchive.org/",
            "https://scrobble.example\u{0007}/apis",
            "ftp://scrobble.example/apis",
        ] {
            assert!(normalize_base(refused).is_err(), "{refused}");
        }
        assert!(
            endpoint("https://coverartarchive.org", &["1", "validate-token"]).is_none(),
            "send-time endpoint must refuse MetaBrainz hosts"
        );
        let long = format!("https://scrobble.example/{}", "a".repeat(2_100));
        assert!(normalize_base(&long).is_err());
    }

    #[test]
    fn html_content_type_is_case_insensitive_before_parameters() {
        let headers = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_str(value).unwrap());
            headers
        };
        for html in [
            "text/html",
            "TEXT/HTML; charset=utf-8",
            " application/xhtml+xml ; foo=bar",
        ] {
            assert!(is_html_content_type(&headers(html)), "{html}");
        }
        for other in ["application/json", "text/html-ish", "text/plain"] {
            assert!(!is_html_content_type(&headers(other)), "{other}");
        }
    }

    async fn reply_once(
        status: &str,
        content_type: &str,
        body: &str,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let reply = format!(
            "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let Ok(read) = socket.read(&mut chunk).await else {
                    return;
                };
                if read == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..read]);
                if buf.len() > 16_384 {
                    break;
                }
            }
            let _ = socket.write_all(reply.as_bytes()).await;
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn redirects_are_never_followed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                count.fetch_add(1, Ordering::SeqCst);
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:9/\r\n\
                          content-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
            }
        });
        let factory = HttpClientFactory::new().unwrap();
        let client = ScrobblerClient::new(factory.card_feed().clone());
        let base = format!("http://{address}");
        assert_eq!(
            client.submit(&base, "token", b"{}").await,
            SubmitAnswer::AddressWrong
        );
        assert_eq!(
            client.validate_token(&base, "token").await,
            TokenAnswer::NotApi
        );
        assert_eq!(client.probe(&base).await, ServerCheck::NotListenbrainz);
        assert_eq!(hits.load(Ordering::SeqCst), 3, "one request each, no hop");
        task.abort();
    }

    #[tokio::test]
    async fn validate_token_and_submit_classify_answers() {
        for (status, content_type, body, want) in [
            (
                "200 OK",
                "application/json",
                r#"{"valid":true,"user_name":"ada"}"#,
                TokenAnswer::Verified,
            ),
            (
                "200 OK",
                "application/json",
                r#"{"valid":false}"#,
                TokenAnswer::Invalid,
            ),
            ("200 OK", "application/json", "{}", TokenAnswer::NotApi),
            ("200 OK", "text/html", "<html></html>", TokenAnswer::NotApi),
            (
                "200 OK",
                "application/json",
                "not json",
                TokenAnswer::NotApi,
            ),
            (
                "401 Unauthorized",
                "application/json",
                "{}",
                TokenAnswer::Invalid,
            ),
            (
                "403 Forbidden",
                "text/html",
                "<html></html>",
                TokenAnswer::NotApi,
            ),
            (
                "404 Not Found",
                "application/json",
                "{}",
                TokenAnswer::Unchecked,
            ),
            (
                "405 Method Not Allowed",
                "text/html",
                "<html></html>",
                TokenAnswer::Unchecked,
            ),
            (
                "503 Service Unavailable",
                "application/json",
                "{}",
                TokenAnswer::Unavailable { retry_after: None },
            ),
        ] {
            let (base, task) = reply_once(status, content_type, body).await;
            let factory = HttpClientFactory::new().unwrap();
            let client = ScrobblerClient::new(factory.card_feed().clone());
            let answer = client.validate_token(&base, "token").await;
            assert_eq!(answer, want, "{status} {content_type} {body}");
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn probe_requires_a_listenbrainz_json_answer() {
        for (status, content_type, body, want) in [
            (
                "200 OK",
                "application/json",
                r#"{"valid":true,"user_name":"ada"}"#,
                ServerCheck::Answers,
            ),
            (
                "400 Bad Request",
                "application/json",
                r#"{"code":400,"error":"bad token"}"#,
                ServerCheck::Answers,
            ),
            (
                "401 Unauthorized",
                "application/json",
                r#"{"code":401}"#,
                ServerCheck::Answers,
            ),
            (
                "200 OK",
                "application/json",
                "{}",
                ServerCheck::NotListenbrainz,
            ),
            (
                "200 OK",
                "application/json",
                "[]",
                ServerCheck::NotListenbrainz,
            ),
            (
                "401 Unauthorized",
                "application/json",
                r#"{"unexpected":true}"#,
                ServerCheck::NotListenbrainz,
            ),
            (
                "200 OK",
                "text/html",
                "<html></html>",
                ServerCheck::NotListenbrainz,
            ),
            (
                "404 Not Found",
                "application/json",
                "{}",
                ServerCheck::NoTokenCheck,
            ),
        ] {
            let (base, task) = reply_once(status, content_type, body).await;
            let factory = HttpClientFactory::new().unwrap();
            let client = ScrobblerClient::new(factory.card_feed().clone());
            let answer = client.probe(&base).await;
            assert_eq!(answer, want, "{status} {content_type} {body}");
            task.await.unwrap();
        }
    }
}
