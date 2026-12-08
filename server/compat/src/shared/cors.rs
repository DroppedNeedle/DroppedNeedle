//! Compat-scoped CORS: wildcard origin, credentials off.
//!
//! The compat CORS policy. `*` with creds off
//! is safe here because compat auth is an explicit token or secret, never
//! an ambient cookie. Applies to `/subsonic` + `/jellyfin` only, and
//! OPTIONS preflights short-circuit 204 before auth (they carry no
//! credentials and must not 401).

use axum::http::{HeaderName, HeaderValue};

use super::path_case;

/// Header set stamped on every compat response.
pub const HEADERS: [(HeaderName, HeaderValue); 5] = [
    (
        HeaderName::from_static("access-control-allow-origin"),
        HeaderValue::from_static("*"),
    ),
    (
        HeaderName::from_static("access-control-allow-methods"),
        HeaderValue::from_static("GET, POST, DELETE, HEAD, OPTIONS"),
    ),
    (
        HeaderName::from_static("access-control-allow-headers"),
        HeaderValue::from_static(
            "Authorization, X-Emby-Token, X-MediaBrowser-Token, X-Emby-Authorization, Content-Type, Range",
        ),
    ),
    (
        HeaderName::from_static("access-control-expose-headers"),
        HeaderValue::from_static("Content-Range, Accept-Ranges, Content-Length"),
    ),
    (
        HeaderName::from_static("access-control-max-age"),
        HeaderValue::from_static("600"),
    ),
];

/// Preflight short-circuit status. Quirk (v2): answered with 204 before auth.
pub const PREFLIGHT_STATUS: u16 = 204;

/// Whether this request is a preflight to short-circuit (OPTIONS on a
/// compat path, answered before auth). The path match is
/// case-insensitive: a preflight to `/SUBSONIC/...` must 204, not fall
/// through to the native 404.
pub fn is_preflight(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("OPTIONS") && path_case::is_compat_path(path)
}
