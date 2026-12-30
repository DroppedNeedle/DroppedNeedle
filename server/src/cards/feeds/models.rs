//! DTOs, constants, and input validation for admin-configured named card feeds.

use axum::http::header::{HeaderName, HeaderValue};
use droppedneedle_kernel::http_client::{
    check_web_url, url_is_metabrainz, url_is_non_public_literal,
};
use droppedneedle_kernel::runtime_config::mask::SECRET_MASK as KERNEL_SECRET_MASK;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::cards::models::CardFeedFormat;
use crate::cards::validate::is_valid_feed_slug;

/// Maximum admin-configured named feeds per instance.
pub const MAX_CARD_FEEDS: i64 = 32;
/// Default cache TTL for a new named feed (5 minutes).
pub const DEFAULT_CACHE_TTL_SECONDS: i64 = 300;
/// Minimum cache TTL (1 minute, matches SQLite CHECK).
pub const MIN_CACHE_TTL_SECONDS: i64 = 60;
/// Maximum cache TTL (24 hours, matches SQLite CHECK).
pub const MAX_CACHE_TTL_SECONDS: i64 = 86_400;
/// Maximum description length in Unicode scalar values (matches SQLite CHECK).
pub const MAX_DESCRIPTION_CHARS: usize = 200;
/// Minimum URL length in UTF-8 bytes (matches SQLite CHECK).
pub const MIN_URL_BYTES: usize = 8;
/// Maximum URL length in UTF-8 bytes (matches SQLite CHECK).
pub const MAX_URL_BYTES: usize = 2_048;
/// Maximum header name length in UTF-8 bytes (matches SQLite CHECK).
pub const MAX_HEADER_NAME_BYTES: usize = 128;
/// Maximum plaintext header value length in UTF-8 bytes (so `v3:` ciphertext fits <= 4096).
pub const MAX_HEADER_VALUE_BYTES: usize = 2_048;
/// Maximum response body size read from an upstream feed (256 KiB).
pub const MAX_FEED_BODY_BYTES: usize = 262_144;
/// Maximum JSON nesting depth accepted from an upstream JSON feed.
pub const MAX_JSON_DEPTH: usize = 32;
/// Mask sentinel for stored secret header values.
pub const SECRET_MASK: &str = KERNEL_SECRET_MASK;

const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-length",
    "cookie",
    "upgrade",
    "te",
    "trailer",
    "user-agent",
    "expect",
    "accept-encoding",
];

fn default_cache_ttl() -> i64 {
    DEFAULT_CACHE_TTL_SECONDS
}

/// Admin view of one configured named feed (`GET/POST/PUT /api/v3/admin/card-feeds`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CardFeedAdminView {
    /// Feed slug (`^[a-z0-9][a-z0-9-]{0,47}$`).
    pub slug: String,
    /// Short admin description shown to card authors.
    pub description: String,
    /// Fixed upstream HTTP(S) URL.
    pub url: String,
    /// Upstream payload format (`json` or `rss`).
    pub format: CardFeedFormat,
    /// Optional HTTP request header name, or empty when unused.
    pub header_name: String,
    /// Whether an encrypted secret header value is stored for this feed.
    pub has_secret_header: bool,
    /// `"********"` when a secret header is stored, else `""`.
    pub header_value_masked: String,
    /// Server-side cache TTL in seconds (`60..=86400`).
    pub cache_ttl_seconds: i64,
    /// Whether loopback and LAN targets are permitted (same-host redirects only).
    pub allow_lan: bool,
    /// Whether non-admin members may read this feed.
    pub allow_members: bool,
    /// Number of saved custom cards whose capabilities reference this feed slug.
    pub used_by_cards: u64,
    /// Most recent upstream HTTP status recorded in memory since boot, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<u16>,
    /// Epoch milliseconds of the most recent fetch attempt in memory, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fetched_at: Option<i64>,
    /// Last safe error summary recorded in memory, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Age in seconds of the currently cached response, if warm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_age_seconds: Option<u64>,
    /// Creation timestamp (epoch ms).
    pub created_at: i64,
    /// Last update timestamp (epoch ms).
    pub updated_at: i64,
}

/// Admin listing of all configured named card feeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CardFeedListResponse {
    /// Configured named feeds sorted by slug.
    pub feeds: Vec<CardFeedAdminView>,
}

/// Request body for `POST /api/v3/admin/card-feeds`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCardFeedRequest {
    /// Unique feed slug (`^[a-z0-9][a-z0-9-]{0,47}$`).
    pub slug: String,
    /// Optional short plain-text description (up to 200 characters).
    #[serde(default)]
    pub description: String,
    /// Fixed upstream HTTP(S) URL.
    pub url: String,
    /// Upstream payload format (`json` or `rss`).
    pub format: CardFeedFormat,
    /// Optional HTTP request header name (e.g. `Authorization` or `X-Api-Key`).
    #[serde(default)]
    pub header_name: String,
    /// Optional secret header value, encrypted at rest and never returned.
    #[serde(default)]
    pub header_value: String,
    /// Cache TTL in seconds (`60..=86400`, default `300`).
    #[serde(default = "default_cache_ttl")]
    pub cache_ttl_seconds: i64,
    /// Allow loopback and private LAN addresses (same-host redirects only).
    #[serde(default)]
    pub allow_lan: bool,
    /// Expose this feed to non-admin members (default `false`, admin-only).
    #[serde(default)]
    pub allow_members: bool,
}

impl std::fmt::Debug for CreateCardFeedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateCardFeedRequest")
            .field("slug", &self.slug)
            .field("description", &self.description)
            .field("url", &self.url)
            .field("format", &self.format)
            .field("header_name", &self.header_name)
            .field("header_value", &"[REDACTED]")
            .field("cache_ttl_seconds", &self.cache_ttl_seconds)
            .field("allow_lan", &self.allow_lan)
            .field("allow_members", &self.allow_members)
            .finish()
    }
}

/// Request body for `PUT /api/v3/admin/card-feeds/{slug}`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateCardFeedRequest {
    /// Optional short plain-text description (up to 200 characters).
    #[serde(default)]
    pub description: String,
    /// Fixed upstream HTTP(S) URL.
    pub url: String,
    /// Upstream payload format (`json` or `rss`).
    pub format: CardFeedFormat,
    /// Optional HTTP request header name; empty clears any stored header.
    #[serde(default)]
    pub header_name: String,
    /// Secret header value; send `"********"` to keep the stored value.
    #[serde(default)]
    pub header_value: String,
    /// Cache TTL in seconds (`60..=86400`, default `300`).
    #[serde(default = "default_cache_ttl")]
    pub cache_ttl_seconds: i64,
    /// Allow loopback and private LAN addresses (same-host redirects only).
    #[serde(default)]
    pub allow_lan: bool,
    /// Expose this feed to non-admin members.
    #[serde(default)]
    pub allow_members: bool,
}

impl std::fmt::Debug for UpdateCardFeedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateCardFeedRequest")
            .field("description", &self.description)
            .field("url", &self.url)
            .field("format", &self.format)
            .field("header_name", &self.header_name)
            .field("header_value", &"[REDACTED]")
            .field("cache_ttl_seconds", &self.cache_ttl_seconds)
            .field("allow_lan", &self.allow_lan)
            .field("allow_members", &self.allow_members)
            .finish()
    }
}

/// Request body for `POST /api/v3/admin/card-feeds/test`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TestCardFeedRequest {
    /// Existing feed slug when testing an edit whose secret header is masked.
    #[serde(default)]
    pub slug: Option<String>,
    /// Upstream HTTP(S) URL to probe.
    pub url: String,
    /// Expected payload format (`json` or `rss`).
    pub format: CardFeedFormat,
    /// Optional HTTP request header name.
    #[serde(default)]
    pub header_name: String,
    /// Optional header value, or `"********"` with `slug` to reuse stored secret.
    #[serde(default)]
    pub header_value: String,
    /// Allow loopback and private LAN addresses during the test.
    #[serde(default)]
    pub allow_lan: bool,
}

impl std::fmt::Debug for TestCardFeedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestCardFeedRequest")
            .field("slug", &self.slug)
            .field("url", &self.url)
            .field("format", &self.format)
            .field("header_name", &self.header_name)
            .field("header_value", &"[REDACTED]")
            .field("allow_lan", &self.allow_lan)
            .finish()
    }
}

/// Live probe result from `POST /api/v3/admin/card-feeds/test`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TestCardFeedResponse {
    /// Whether the upstream answered 2xx and parsed cleanly under the feed caps.
    pub ok: bool,
    /// Upstream HTTP status code, when an HTTP answer arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    /// Feed format that was tested.
    pub format: CardFeedFormat,
    /// Upstream response body size in bytes, when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_length: Option<u64>,
    /// Total probe duration in milliseconds.
    pub duration_ms: u64,
    /// Sanitized RSS/Atom feed title, when `format == "rss"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_title: Option<String>,
    /// Item count (RSS/Atom entries or JSON array length), when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_count: Option<u64>,
    /// Sample top-level field names detected in the parsed payload.
    #[serde(default)]
    pub field_names: Vec<String>,
    /// Bounded preview of the sanitized parsed payload (never includes secrets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<serde_json::Value>,
    /// Safe error summary when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Viewer-safe summary of one feed visible to the caller (`GET /api/v3/custom-cards/feeds`).
/// Never includes the upstream URL or secret header metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ViewerCardFeedItem {
    /// Feed slug passed to `dn.feed(slug)`.
    pub slug: String,
    /// Admin-authored plain-text description.
    pub description: String,
    /// Payload format (`json` or `rss`).
    pub format: CardFeedFormat,
    /// Server-side cache TTL in seconds.
    pub cache_ttl_seconds: i64,
}

/// Viewer listing of named feeds visible to the signed-in caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ViewerCardFeedListResponse {
    /// Feeds visible to the caller, sorted by slug.
    pub feeds: Vec<ViewerCardFeedItem>,
}

/// One HTML-stripped RSS 2.0 or Atom 1.0 feed item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CardFeedRssItem {
    /// Plain-text item title.
    pub title: String,
    /// Optional `http://` or `https://` item link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Optional RFC 3339 timestamp string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    /// Plain-text HTML-stripped summary.
    pub summary: String,
    /// Optional `https://` image URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// Parsed payload returned by `GET /api/v3/custom-cards/feeds/{slug}/data`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum CardFeedDataResponse {
    /// Structured JSON payload from a `format = "json"` feed.
    Json {
        /// Parsed JSON value (depth <= 32, raw body <= 256 KiB).
        data: serde_json::Value,
        /// Epoch milliseconds when this cached payload was fetched.
        fetched_at: i64,
    },
    /// Sanitized RSS 2.0 or Atom 1.0 items from a `format = "rss"` feed.
    Rss {
        /// Plain-text channel/feed title.
        feed_title: String,
        /// Up to 50 sanitized items.
        items: Vec<CardFeedRssItem>,
        /// Epoch milliseconds when this cached payload was fetched.
        fetched_at: i64,
    },
}

/// Validation failure naming the bad field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedValidationError {
    pub field: &'static str,
    pub message: String,
}

impl FeedValidationError {
    pub fn on(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

/// How an update or test request supplies its optional secret header value.
#[derive(Clone, PartialEq, Eq)]
pub enum HeaderInput {
    /// No custom header configured (clears any stored secret on update).
    None,
    /// Keep the existing encrypted secret for this feed (mask sentinel received).
    KeepExisting { name: String },
    /// Replace/use a newly provided plaintext header value.
    Plaintext { name: String, value: String },
}

impl std::fmt::Debug for HeaderInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::KeepExisting { name } => {
                f.debug_struct("KeepExisting").field("name", name).finish()
            }
            Self::Plaintext { name, .. } => f
                .debug_struct("Plaintext")
                .field("name", name)
                .field("value", &"[REDACTED]")
                .finish(),
        }
    }
}

/// Validated feed configuration ready for persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedFeedConfig {
    pub slug: String,
    pub description: String,
    pub url: String,
    pub format: CardFeedFormat,
    pub header: HeaderInput,
    pub cache_ttl_seconds: i64,
    pub allow_lan: bool,
    pub allow_members: bool,
}

/// Validate a feed slug.
pub fn validate_slug(raw: &str) -> Result<String, FeedValidationError> {
    let slug = raw.trim();
    if !is_valid_feed_slug(slug) {
        return Err(FeedValidationError::on(
            "slug",
            "Feed slug must be 1 to 48 lowercase letters, digits, or hyphens starting with a letter or digit.",
        ));
    }
    Ok(slug.to_owned())
}

/// Validate a feed description.
pub fn validate_description(raw: &str) -> Result<String, FeedValidationError> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(FeedValidationError::on(
            "description",
            "Description must not contain control characters.",
        ));
    }
    if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(FeedValidationError::on(
            "description",
            format!("Description must be at most {MAX_DESCRIPTION_CHARS} characters."),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate a feed URL against scheme, length, credential, and IP literal policy.
pub fn validate_feed_url(raw: &str, allow_lan: bool) -> Result<String, FeedValidationError> {
    let trimmed = raw.trim();
    if trimmed.len() < MIN_URL_BYTES || trimmed.len() > MAX_URL_BYTES {
        return Err(FeedValidationError::on(
            "url",
            format!("Feed URL must be between {MIN_URL_BYTES} and {MAX_URL_BYTES} bytes."),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(FeedValidationError::on(
            "url",
            "Feed URL must not contain control characters.",
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|_| {
        FeedValidationError::on(
            "url",
            "Feed URL must be a valid http:// or https:// address.",
        )
    })?;
    let Some(checked) = check_web_url(&parsed) else {
        return Err(FeedValidationError::on(
            "url",
            "Feed URL must use http:// or https:// with no credentials and may not target blocked addresses.",
        ));
    };
    if url_is_metabrainz(&checked) {
        return Err(FeedValidationError::on(
            "url",
            "Official MusicBrainz, ListenBrainz, and Cover Art Archive hosts cannot be used.",
        ));
    }
    if !allow_lan && url_is_non_public_literal(&checked) {
        return Err(FeedValidationError::on(
            "url",
            "Private or loopback feed URLs require allow_lan to be enabled.",
        ));
    }
    let canonical = checked.to_string();
    if canonical.len() > MAX_URL_BYTES {
        return Err(FeedValidationError::on(
            "url",
            format!("Feed URL must be at most {MAX_URL_BYTES} bytes."),
        ));
    }
    Ok(canonical)
}

/// Validate a feed cache TTL.
pub fn validate_cache_ttl(ttl: i64) -> Result<i64, FeedValidationError> {
    if !(MIN_CACHE_TTL_SECONDS..=MAX_CACHE_TTL_SECONDS).contains(&ttl) {
        return Err(FeedValidationError::on(
            "cache_ttl_seconds",
            format!(
                "Cache TTL must be between {MIN_CACHE_TTL_SECONDS} and {MAX_CACHE_TTL_SECONDS} seconds."
            ),
        ));
    }
    Ok(ttl)
}

/// Validate an optional custom HTTP request header name and value.
pub fn validate_header(
    raw_name: &str,
    raw_value: &str,
    allow_mask: bool,
) -> Result<HeaderInput, FeedValidationError> {
    let name = raw_name.trim();
    if name.is_empty() {
        if !raw_value.is_empty() && raw_value != SECRET_MASK {
            return Err(FeedValidationError::on(
                "header_name",
                "Header name is required when a header value is provided.",
            ));
        }
        return Ok(HeaderInput::None);
    }
    if name.len() > MAX_HEADER_NAME_BYTES {
        return Err(FeedValidationError::on(
            "header_name",
            format!("Header name must be at most {MAX_HEADER_NAME_BYTES} bytes."),
        ));
    }
    let parsed_name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
        FeedValidationError::on(
            "header_name",
            "Header name is not a valid HTTP header token.",
        )
    })?;
    let lower = parsed_name.as_str();
    if FORBIDDEN_HEADERS.contains(&lower) || lower.starts_with("proxy-") {
        return Err(FeedValidationError::on(
            "header_name",
            format!("Header '{name}' cannot be overridden on feed requests."),
        ));
    }
    if allow_mask && raw_value == SECRET_MASK {
        return Ok(HeaderInput::KeepExisting {
            name: name.to_owned(),
        });
    }
    if raw_value.is_empty() {
        return Err(FeedValidationError::on(
            "header_value",
            "Header value is required when a header name is set.",
        ));
    }
    if raw_value.len() > MAX_HEADER_VALUE_BYTES {
        return Err(FeedValidationError::on(
            "header_value",
            format!("Header value must be at most {MAX_HEADER_VALUE_BYTES} bytes."),
        ));
    }
    HeaderValue::from_str(raw_value).map_err(|_| {
        FeedValidationError::on(
            "header_value",
            "Header value contains characters not allowed in an HTTP header.",
        )
    })?;
    Ok(HeaderInput::Plaintext {
        name: name.to_owned(),
        value: raw_value.to_owned(),
    })
}

/// Validate a create request.
pub fn validate_create(
    req: &CreateCardFeedRequest,
) -> Result<ValidatedFeedConfig, FeedValidationError> {
    let slug = validate_slug(&req.slug)?;
    let description = validate_description(&req.description)?;
    let url = validate_feed_url(&req.url, req.allow_lan)?;
    let cache_ttl_seconds = validate_cache_ttl(req.cache_ttl_seconds)?;
    let header = validate_header(&req.header_name, &req.header_value, false)?;
    Ok(ValidatedFeedConfig {
        slug,
        description,
        url,
        format: req.format,
        header,
        cache_ttl_seconds,
        allow_lan: req.allow_lan,
        allow_members: req.allow_members,
    })
}

/// Validate an update request.
pub fn validate_update(
    slug: &str,
    req: &UpdateCardFeedRequest,
) -> Result<ValidatedFeedConfig, FeedValidationError> {
    let slug = validate_slug(slug)?;
    let description = validate_description(&req.description)?;
    let url = validate_feed_url(&req.url, req.allow_lan)?;
    let cache_ttl_seconds = validate_cache_ttl(req.cache_ttl_seconds)?;
    let header = validate_header(&req.header_name, &req.header_value, true)?;
    Ok(ValidatedFeedConfig {
        slug,
        description,
        url,
        format: req.format,
        header,
        cache_ttl_seconds,
        allow_lan: req.allow_lan,
        allow_members: req.allow_members,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_rejects_blocked_and_non_public_literals_without_allow_lan() {
        assert!(validate_feed_url("https://example.com/feed.json", false).is_ok());
        assert!(validate_feed_url("http://127.0.0.1:8080/feed.json", false).is_err());
        assert!(validate_feed_url("http://127.0.0.1:8080/feed.json", true).is_ok());
        assert!(validate_feed_url("http://192.168.1.50/rss.xml", false).is_err());
        assert!(validate_feed_url("http://192.168.1.50/rss.xml", true).is_ok());

        for always_blocked in [
            "http://169.254.169.254/latest/meta-data/",
            "http://100.100.100.200/latest/meta-data/",
            "http://[fd00:ec2::254]/latest/meta-data/",
            "http://0.0.0.0/feed",
            "http://[fe80::1]/feed",
            "http://[::ffff:169.254.169.254]/feed",
            "http://[2002:a9fe:a9fe::1]/feed",
            "http://[64:ff9b::169.254.169.254]/feed",
            "https://user:pass@example.com/feed",
            "file:///etc/passwd",
        ] {
            assert!(
                validate_feed_url(always_blocked, true).is_err(),
                "{always_blocked} must be refused even with allow_lan = true"
            );
        }

        for metabrainz in [
            "https://musicbrainz.org/ws/2/artist",
            "https://beta.musicbrainz.org./ws/2/artist",
            "https://api.listenbrainz.org/1/user/test/listens",
            "https://coverartarchive.org/release/abc",
            "https://sub.coverartarchive.org/release/abc",
            "https://metabrainz.org/",
        ] {
            for allow_lan in [false, true] {
                let err = validate_feed_url(metabrainz, allow_lan).unwrap_err();
                assert_eq!(
                    err.field, "url",
                    "{metabrainz} (allow_lan={allow_lan}) must fail on url field"
                );
            }
        }
    }

    #[test]
    fn header_validation_blocks_hop_by_hop_and_control_chars() {
        assert_eq!(validate_header("", "", false).unwrap(), HeaderInput::None);
        assert!(validate_header("", "secret", false).is_err());
        assert!(validate_header("X-Api-Key", "", false).is_err());
        assert_eq!(
            validate_header("Authorization", "Bearer tok", false).unwrap(),
            HeaderInput::Plaintext {
                name: "Authorization".to_owned(),
                value: "Bearer tok".to_owned(),
            }
        );
        assert_eq!(
            validate_header("Authorization", SECRET_MASK, true).unwrap(),
            HeaderInput::KeepExisting {
                name: "Authorization".to_owned(),
            }
        );
        for forbidden in [
            "Host",
            "Connection",
            "Transfer-Encoding",
            "Content-Length",
            "Cookie",
            "Upgrade",
            "TE",
            "Proxy-Authorization",
            "User-Agent",
            "Expect",
            "Accept-Encoding",
        ] {
            assert!(
                validate_header(forbidden, "x", false).is_err(),
                "{forbidden} must be rejected"
            );
        }
        assert!(validate_header("X-Custom", "bad\r\nInjected: 1", false).is_err());
    }
}
