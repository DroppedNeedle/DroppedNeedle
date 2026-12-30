//! Credential extraction.
//!
//! Extraction order is `X-Api-Key`, then `Authorization: Bearer`, then the
//! session cookie. Each explicit header fails closed with no fallthrough: a
//! duplicate, non-UTF-8, or empty `X-Api-Key` returns `None`, and an empty
//! `Bearer ` header returns `None` rather than falling through to a cookie.
//! A `Bearer` token starting with `dnk_` is classified as an API key; any
//! other `Bearer` token is classified as a session token.

use axum::http::HeaderMap;

use crate::users::models::API_KEY_PREFIX;

/// Which transport carried the credential. Cookie sessions are ambient (CSRF
/// exposure, hence the origin check); Bearer and `X-Api-Key` are explicit and
/// exempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// `X-Api-Key` header.
    ApiKey,
    /// `Authorization: Bearer` header.
    Bearer,
    /// The session cookie, under either of its names.
    Cookie,
}

/// Which credential store backs the extracted token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    /// Browser or device session token (`auth_tokens`).
    Session,
    /// Admin-managed API key (`auth_api_keys`).
    ApiKey,
}

/// Extracted raw token alongside its transport and store kind.
#[derive(Clone, PartialEq, Eq)]
pub struct ExtractedCredential {
    /// Raw token presented by the caller.
    pub token: String,
    /// Header or cookie that carried it.
    pub transport: Transport,
    /// Whether this token authenticates as a session or an API key.
    pub kind: CredentialKind,
}

impl std::fmt::Debug for ExtractedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtractedCredential")
            .field("token", &"[REDACTED]")
            .field("transport", &self.transport)
            .field("kind", &self.kind)
            .finish()
    }
}

/// Extract the presented credential in order: `X-Api-Key`, then
/// `Authorization: Bearer`, then the session cookie.
///
/// Explicit headers fail closed with no fallthrough:
/// - If any `X-Api-Key` header is present, there must be exactly one valid
///   UTF-8 non-empty value, else `None` (never falls through to `Authorization`
///   or `Cookie`).
/// - If `Authorization` carries the `Bearer ` scheme, an empty value yields
///   `None` with no cookie fallthrough; a value starting with `dnk_` is
///   classified as an API key.
pub fn extract(headers: &HeaderMap) -> Option<ExtractedCredential> {
    if headers.contains_key("x-api-key") {
        let mut values = headers.get_all("x-api-key").iter();
        let first = values.next()?;
        if values.next().is_some() {
            return None;
        }
        let token = first.to_str().ok()?.trim();
        if token.is_empty() {
            return None;
        }
        return Some(ExtractedCredential {
            token: token.to_owned(),
            transport: Transport::ApiKey,
            kind: CredentialKind::ApiKey,
        });
    }
    if has_bearer_scheme(headers) {
        let token = extract_bearer(headers)?;
        let kind = if token.starts_with(API_KEY_PREFIX) {
            CredentialKind::ApiKey
        } else {
            CredentialKind::Session
        };
        return Some(ExtractedCredential {
            token,
            transport: Transport::Bearer,
            kind,
        });
    }
    super::cookies::read_session_cookie(headers).map(|token| ExtractedCredential {
        token,
        transport: Transport::Cookie,
        kind: CredentialKind::Session,
    })
}

/// Read a Bearer token from the `Authorization` header, if well-formed and non-empty.
/// The scheme matches case-insensitively per RFC 7235 (v2 parity); the `Bearer `
/// prefix with its space must be present, so a bare `Bearer` is not a scheme.
pub fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let token = strip_bearer_prefix(value)?.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// True when the `Authorization` header carries the Bearer token (any casing),
/// regardless of whether a token follows it.
fn has_bearer_scheme(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| strip_bearer_prefix(value).is_some())
}

/// Split off a case-insensitive `Bearer ` prefix (scheme plus its space).
fn strip_bearer_prefix(value: &str) -> Option<&str> {
    const PREFIX_LEN: usize = "bearer ".len();
    let prefix = value.get(..PREFIX_LEN)?;
    prefix
        .eq_ignore_ascii_case("bearer ")
        .then(|| &value[PREFIX_LEN..])
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderName, HeaderValue};

    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        headers
    }

    fn cred(
        token: &str,
        transport: Transport,
        kind: CredentialKind,
    ) -> Option<ExtractedCredential> {
        Some(ExtractedCredential {
            token: token.to_owned(),
            transport,
            kind,
        })
    }

    /// `X-Api-Key` wins, then Bearer (`dnk_` -> ApiKey, else Session), then cookie.
    #[test]
    fn token_extraction_order() {
        const COOKIE: &str = "droppedneedle_sid=tok-c";
        let api_key = |token: &str| cred(token, Transport::ApiKey, CredentialKind::ApiKey);
        let bearer_session = |token: &str| cred(token, Transport::Bearer, CredentialKind::Session);
        let bearer_api_key = |token: &str| cred(token, Transport::Bearer, CredentialKind::ApiKey);
        let cookie = cred("tok-c", Transport::Cookie, CredentialKind::Session);
        type Case = (
            &'static str,
            &'static [(&'static str, &'static str)],
            Option<ExtractedCredential>,
        );
        let cases: [Case; 17] = [
            (
                "x-api-key beats bearer and cookie",
                &[
                    ("x-api-key", "dnk_abc"),
                    ("authorization", "Bearer tok-b"),
                    ("cookie", COOKIE),
                ],
                api_key("dnk_abc"),
            ),
            (
                "x-api-key trims surrounding spaces",
                &[("x-api-key", "  dnk_trim  ")],
                api_key("dnk_trim"),
            ),
            (
                "empty x-api-key fails closed without falling through to bearer or cookie",
                &[
                    ("x-api-key", "   "),
                    ("authorization", "Bearer tok-b"),
                    ("cookie", COOKIE),
                ],
                None,
            ),
            (
                "duplicate x-api-key fails closed without fallthrough",
                &[
                    ("x-api-key", "dnk_one"),
                    ("x-api-key", "dnk_two"),
                    ("authorization", "Bearer tok-b"),
                    ("cookie", COOKIE),
                ],
                None,
            ),
            (
                "bearer dnk_ classifies as api key",
                &[("authorization", "Bearer dnk_secret"), ("cookie", COOKIE)],
                bearer_api_key("dnk_secret"),
            ),
            (
                "bearer beats cookie",
                &[("authorization", "Bearer tok-b"), ("cookie", COOKIE)],
                bearer_session("tok-b"),
            ),
            ("cookie alone", &[("cookie", COOKIE)], cookie.clone()),
            ("nothing presented", &[], None),
            ("empty bearer alone", &[("authorization", "Bearer  ")], None),
            (
                "scheme Bearer",
                &[("authorization", "Bearer tok-1")],
                bearer_session("tok-1"),
            ),
            (
                "scheme bearer",
                &[("authorization", "bearer tok-1")],
                bearer_session("tok-1"),
            ),
            (
                "scheme BEARER",
                &[("authorization", "BEARER tok-1")],
                bearer_session("tok-1"),
            ),
            (
                "scheme bEaReR",
                &[("authorization", "bEaReR tok-1")],
                bearer_session("tok-1"),
            ),
            (
                "a bare Bearer word is not a scheme (v2 parity)",
                &[("authorization", "Bearer"), ("cookie", COOKIE)],
                cookie.clone(),
            ),
            (
                "empty bearer never falls through to the cookie",
                &[("authorization", "Bearer  "), ("cookie", COOKIE)],
                None,
            ),
            (
                "non-Bearer schemes still fall through",
                &[("authorization", "Basic dXNlcjpwYXNz"), ("cookie", COOKIE)],
                cookie.clone(),
            ),
            (
                "x-api-key without dnk_ prefix still routes to api key store",
                &[("x-api-key", "plain-value"), ("cookie", COOKIE)],
                api_key("plain-value"),
            ),
        ];
        for (label, pairs, expected) in cases {
            assert_eq!(extract(&headers(pairs)), expected, "{label}");
        }
    }

    #[test]
    fn non_utf8_api_key_header_fails_closed_without_fallthrough() {
        let mut map = headers(&[
            ("authorization", "Bearer tok-b"),
            ("cookie", "droppedneedle_sid=tok-c"),
        ]);
        map.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_bytes(b"\xff\xfe").unwrap(),
        );
        assert_eq!(extract(&map), None);
    }
}
