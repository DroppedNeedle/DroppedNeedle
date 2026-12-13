//! Compat-scoped CORS: wildcard origin, credentials off.
//!
//! The compat CORS policy. `*` with credentials off is safe here because
//! Subsonic and Jellyfin auth use an explicit token or secret, and a Jam
//! guest page under `/share/jam/` - which sets a cookie - relies on
//! `Access-Control-Allow-Credentials` staying off so another origin cannot
//! read credentialed responses while its writes enforce the session origin
//! check and `application/json`. Applies to compat paths (`/subsonic`,
//! `/jellyfin`, `/share/`), and OPTIONS preflights short-circuit 204 before
//! auth (they carry no credentials and must not 401).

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
