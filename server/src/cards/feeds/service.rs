//! Business logic for admin-configured named card feeds: CRUD, live test
//! probe, viewer catalog listing, and singleflight cached data reads.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use droppedneedle_auth::Principal;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::runtime_config::sections::{CodeCardsPolicy, CustomCards};
use droppedneedle_kernel::runtime_config::{KeepMode, Live, ORIGIN_CHANGED_REASON, TargetOrigin};
use serde_json::{Map, Value};

use super::cache::{CoalescedError, FeedCache, LoadOutcome};
use super::fetch::{FeedFetchError, FeedFetcher, FetchFeedSpec, ParsedFeedPayload};
use super::models::{
    CardFeedAdminView, CardFeedDataResponse, CardFeedListResponse, CreateCardFeedRequest,
    FeedValidationError, HeaderInput, SECRET_MASK, TestCardFeedRequest, TestCardFeedResponse,
    UpdateCardFeedRequest, ViewerCardFeedListResponse, validate_create, validate_feed_url,
    validate_header, validate_slug, validate_update,
};
use super::store::{FeedStore, FeedStoreError, StoredFeed};
use crate::cards::validate::is_valid_feed_slug;

/// Maximum serialized size of `TestCardFeedResponse.preview`.
const MAX_TEST_PREVIEW_BYTES: usize = 4_096;
/// Maximum top-level JSON field names reported in a test probe.
const MAX_FIELD_NAMES: usize = 32;
/// Base negative cache window for failing upstream feeds (`min(feed_ttl, 60 s)`).
const BASE_NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);

/// Typed errors produced by [`FeedService`]. Mapped to HTTP responses only in `handlers.rs`.
#[derive(Debug, thiserror::Error)]
pub enum FeedError {
    #[error("feed not found")]
    NotFound,
    #[error("invalid feed configuration: {message}")]
    Invalid {
        field: &'static str,
        message: String,
    },
    #[error("a feed with slug '{0}' already exists")]
    DuplicateSlug(String),
    #[error("named feed limit reached ({max})")]
    LimitReached { max: i64 },
    #[error("feed response exceeded 256 KiB")]
    TooLarge,
    #[error("feed payload could not be parsed: {0}")]
    ParseError(String),
    #[error("feed unavailable: {0}")]
    UpstreamUnavailable(String),
    #[error("custom cards policy unavailable")]
    PolicyUnavailable,
    #[error("feed database busy: {0}")]
    Busy(String),
    #[error("feed internal error: {0}")]
    Internal(String),
}

impl From<FeedValidationError> for FeedError {
    fn from(err: FeedValidationError) -> Self {
        Self::Invalid {
            field: err.field,
            message: err.message,
        }
    }
}

impl From<FeedStoreError> for FeedError {
    fn from(err: FeedStoreError) -> Self {
        match err {
            FeedStoreError::NotFound => Self::NotFound,
            FeedStoreError::DuplicateSlug(slug) => Self::DuplicateSlug(slug),
            FeedStoreError::LimitReached { max } => Self::LimitReached { max },
            FeedStoreError::MissingStoredHeader => Self::Invalid {
                field: "header_value",
                message: "Cannot keep masked header value when no secret header is stored."
                    .to_owned(),
            },
            FeedStoreError::HeaderNameChangedWithMask => Self::Invalid {
                field: "header_value",
                message: "Provide a new header value when changing the header name.".to_owned(),
            },
            FeedStoreError::OriginChangedWithMask => Self::Invalid {
                field: "header_value",
                message: ORIGIN_CHANGED_REASON.to_owned(),
            },
            FeedStoreError::Crypto(reason) => Self::Internal(reason),
            FeedStoreError::Db(error @ DbError::Busy { .. }) => Self::Busy(error.to_string()),
            FeedStoreError::Db(error) => Self::Internal(error.to_string()),
        }
    }
}

/// Service owning named external card feeds.
#[derive(Clone)]
pub struct FeedService {
    store: FeedStore,
    fetcher: FeedFetcher,
    pub(crate) cache: FeedCache,
    custom_cards: Live<CustomCards>,
    clock: Arc<dyn Clock>,
}

impl FeedService {
    /// Build over the feed store, outbound fetcher, cache, live policy, and clock.
    pub fn new(
        store: FeedStore,
        fetcher: FeedFetcher,
        cache: FeedCache,
        custom_cards: Live<CustomCards>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            fetcher,
            cache,
            custom_cards,
            clock,
        }
    }

    fn to_admin_view(&self, stored: StoredFeed, used_by_cards: u64) -> CardFeedAdminView {
        let has_secret_header = !stored.header_value_ciphertext.is_empty();
        let (telemetry, cache_age_seconds) = self.cache.inspect(&stored.slug, stored.updated_at);
        CardFeedAdminView {
            slug: stored.slug,
            description: stored.description,
            url: stored.url,
            format: stored.format,
            header_name: stored.header_name,
            has_secret_header,
            header_value_masked: if has_secret_header {
                SECRET_MASK.to_owned()
            } else {
                String::new()
            },
            cache_ttl_seconds: stored.cache_ttl_seconds,
            allow_lan: stored.allow_lan,
            allow_members: stored.allow_members,
            used_by_cards,
            last_status: telemetry.last_status,
            last_fetched_at: telemetry.last_fetched_at,
            last_error: telemetry.last_error,
            cache_age_seconds,
            created_at: stored.created_at,
            updated_at: stored.updated_at,
        }
    }

    /// List every configured named feed for admins, secrets masked.
    pub async fn list_admin(&self) -> Result<CardFeedListResponse, FeedError> {
        let (rows, usage) = self.store.list_admin().await?;
        let feeds = rows
            .into_iter()
            .map(|row| {
                let used = usage.get(&row.slug).copied().unwrap_or(0);
                self.to_admin_view(row, used)
            })
            .collect();
        Ok(CardFeedListResponse { feeds })
    }

    /// Create a new named feed.
    pub async fn create(
        &self,
        admin_user_id: &str,
        req: CreateCardFeedRequest,
    ) -> Result<CardFeedAdminView, FeedError> {
        let validated = validate_create(&req)?;
        let (stored, used) = self.store.create(admin_user_id, validated).await?;
        Ok(self.to_admin_view(stored, used))
    }

    /// Update an existing named feed and invalidate any stale cache entry.
    pub async fn update(
        &self,
        admin_user_id: &str,
        slug: &str,
        req: UpdateCardFeedRequest,
    ) -> Result<CardFeedAdminView, FeedError> {
        let validated = validate_update(slug, &req)?;
        let (stored, used) = self.store.update(admin_user_id, validated).await?;
        self.cache.invalidate(&stored.slug, false);
        Ok(self.to_admin_view(stored, used))
    }

    /// Delete one named feed and clear its cache and telemetry.
    pub async fn delete(&self, slug: &str) -> Result<(), FeedError> {
        let slug = validate_slug(slug)?;
        self.store.delete(&slug).await?;
        self.cache.invalidate(&slug, true);
        Ok(())
    }

    /// Perform a live admin probe against a candidate or existing feed without
    /// writing to SQLite or polluting the read cache.
    pub async fn test_feed(
        &self,
        req: TestCardFeedRequest,
    ) -> Result<TestCardFeedResponse, FeedError> {
        let url = validate_feed_url(&req.url, req.allow_lan)?;
        let header_input = validate_header(&req.header_name, &req.header_value, true)?;

        let resolved_header: Option<(String, String)> = match header_input {
            HeaderInput::None => None,
            HeaderInput::Plaintext { name, value } => Some((name, value)),
            HeaderInput::KeepExisting { name } => {
                let Some(raw_slug) = req.slug.as_deref() else {
                    return Err(FeedError::Invalid {
                        field: "header_value",
                        message: "Provide a feed slug to test with a masked secret header."
                            .to_owned(),
                    });
                };
                let slug = validate_slug(raw_slug)?;
                let existing = self.store.get(&slug).await?.ok_or(FeedError::NotFound)?;
                if existing.header_value_ciphertext.is_empty() {
                    return Err(FeedError::Invalid {
                        field: "header_value",
                        message: "This feed has no stored secret header to reuse.".to_owned(),
                    });
                }
                if !existing.header_name.eq_ignore_ascii_case(&name) {
                    return Err(FeedError::Invalid {
                        field: "header_value",
                        message: "Provide a new header value when changing the header name."
                            .to_owned(),
                    });
                }
                TargetOrigin::check_masked_keep(&existing.url, &url, KeepMode::Probe).map_err(
                    |reason| FeedError::Invalid {
                        field: "header_value",
                        message: reason.to_owned(),
                    },
                )?;
                let plaintext = self
                    .store
                    .decrypt_header(&existing.header_value_ciphertext)?;
                Some((name, plaintext))
            }
        };

        let started = Instant::now();
        let secret_ref = resolved_header
            .as_ref()
            .map(|(n, v)| (n.as_str(), v.as_str()));
        let spec = FetchFeedSpec {
            url: &url,
            format: req.format,
            allow_lan: req.allow_lan,
            secret_header: secret_ref,
        };

        let result = self.fetcher.fetch(&spec).await;
        let duration_ms = started.elapsed().as_millis() as u64;

        match result {
            Ok(fetched) => match fetched.payload {
                ParsedFeedPayload::Json(value) => {
                    let item_count = value.as_array().map(|arr| arr.len() as u64);
                    let field_names = json_field_names(&value);
                    let preview = cap_json_preview(value);
                    Ok(TestCardFeedResponse {
                        ok: true,
                        status_code: Some(fetched.status_code),
                        format: req.format,
                        byte_length: Some(fetched.byte_length as u64),
                        duration_ms,
                        feed_title: None,
                        item_count,
                        field_names,
                        preview,
                        error: None,
                    })
                }
                ParsedFeedPayload::Rss { feed_title, items } => {
                    let item_count = Some(items.len() as u64);
                    let preview =
                        serde_json::to_value(items.iter().take(3).collect::<Vec<_>>()).ok();
                    Ok(TestCardFeedResponse {
                        ok: true,
                        status_code: Some(fetched.status_code),
                        format: req.format,
                        byte_length: Some(fetched.byte_length as u64),
                        duration_ms,
                        feed_title: Some(feed_title),
                        item_count,
                        field_names: vec![
                            "title".to_owned(),
                            "link".to_owned(),
                            "published".to_owned(),
                            "summary".to_owned(),
                            "image".to_owned(),
                        ],
                        preview,
                        error: None,
                    })
                }
            },
            Err(err) => {
                let status_code = match &err {
                    FeedFetchError::UpstreamStatus { status, .. } => Some(*status),
                    _ => None,
                };
                Ok(TestCardFeedResponse {
                    ok: false,
                    status_code,
                    format: req.format,
                    byte_length: None,
                    duration_ms,
                    feed_title: None,
                    item_count: None,
                    field_names: Vec::new(),
                    preview: None,
                    error: Some(err.to_string()),
                })
            }
        }
    }

    /// List viewer-safe metadata for feeds visible to `caller`.
    pub async fn list_viewer(
        &self,
        caller: &Principal,
    ) -> Result<ViewerCardFeedListResponse, FeedError> {
        let Some(settings) = self.custom_cards.read() else {
            return Ok(ViewerCardFeedListResponse { feeds: Vec::new() });
        };
        if settings.code_cards_policy == CodeCardsPolicy::Off {
            return Ok(ViewerCardFeedListResponse { feeds: Vec::new() });
        }
        let feeds = self.store.list_viewer(caller.is_admin()).await?;
        Ok(ViewerCardFeedListResponse { feeds })
    }

    /// Read one named feed's cached, serialized JSON payload (`CardFeedDataResponse`)
    /// for `caller`. Returns uniform `NotFound` when code cards are off, when the
    /// feed does not exist, or when `!caller.is_admin() && !row.allow_members`.
    pub async fn read_data(&self, caller: &Principal, slug: &str) -> Result<Bytes, FeedError> {
        if !is_valid_feed_slug(slug) {
            return Err(FeedError::NotFound);
        }
        let settings = self
            .custom_cards
            .read()
            .ok_or(FeedError::PolicyUnavailable)?;
        if settings.code_cards_policy == CodeCardsPolicy::Off {
            return Err(FeedError::NotFound);
        }
        let Some(stored) = self.store.get(slug).await? else {
            return Err(FeedError::NotFound);
        };
        if !caller.is_admin() && !stored.allow_members {
            return Err(FeedError::NotFound);
        }

        let ttl = Duration::from_secs(stored.cache_ttl_seconds.max(60) as u64);
        let store = self.store.clone();
        let fetcher = self.fetcher.clone();
        let clock = Arc::clone(&self.clock);
        let url = stored.url.clone();
        let format = stored.format;
        let allow_lan = stored.allow_lan;
        let header_name = stored.header_name.clone();
        let header_ciphertext = stored.header_value_ciphertext.clone();

        let result = self
            .cache
            .get_or_fetch(&stored.slug, stored.updated_at, ttl, || {
                let store = store.clone();
                let fetcher = fetcher.clone();
                let clock = Arc::clone(&clock);
                let url = url.clone();
                let header_name = header_name.clone();
                let header_ciphertext = header_ciphertext.clone();
                async move {
                    // Decrypt secret header only on cache miss, never on cache hits.
                    let secret_header: Option<(String, String)> =
                        if !header_name.is_empty() && !header_ciphertext.is_empty() {
                            match store.decrypt_header(&header_ciphertext) {
                                Ok(plaintext) => Some((header_name, plaintext)),
                                Err(err) => {
                                    return LoadOutcome::UncachedInternal(err.to_string());
                                }
                            }
                        } else {
                            None
                        };

                    let header_ref = secret_header
                        .as_ref()
                        .map(|(n, v)| (n.as_str(), v.as_str()));
                    let spec = FetchFeedSpec {
                        url: &url,
                        format,
                        allow_lan,
                        secret_header: header_ref,
                    };
                    let fetched_at = clock.now_ms();
                    match fetcher.fetch(&spec).await {
                        Ok(fetched) => {
                            let response = match fetched.payload {
                                ParsedFeedPayload::Json(data) => {
                                    CardFeedDataResponse::Json { data, fetched_at }
                                }
                                ParsedFeedPayload::Rss { feed_title, items } => {
                                    CardFeedDataResponse::Rss {
                                        feed_title,
                                        items,
                                        fetched_at,
                                    }
                                }
                            };
                            match serde_json::to_vec(&response) {
                                Ok(encoded) => LoadOutcome::Ok {
                                    bytes: Bytes::from(encoded),
                                    status: fetched.status_code,
                                    fetched_at,
                                },
                                Err(err) => LoadOutcome::UncachedInternal(format!(
                                    "card feed response failed to serialize: {err}"
                                )),
                            }
                        }
                        Err(err) => {
                            let negative_ttl = compute_negative_ttl(ttl, &err);
                            let status = match &err {
                                FeedFetchError::UpstreamStatus { status, .. } => Some(*status),
                                _ => None,
                            };
                            let mapped = match err {
                                FeedFetchError::TooLarge => CoalescedError::TooLarge,
                                FeedFetchError::ParseError(msg) => CoalescedError::ParseError(msg),
                                FeedFetchError::Refused(msg) | FeedFetchError::Transport(msg) => {
                                    CoalescedError::Unavailable(msg)
                                }
                                FeedFetchError::UpstreamStatus { status, .. } => {
                                    CoalescedError::Unavailable(format!(
                                        "upstream returned HTTP {status}"
                                    ))
                                }
                            };
                            LoadOutcome::CachedError {
                                error: mapped,
                                status,
                                fetched_at,
                                negative_ttl,
                            }
                        }
                    }
                }
            })
            .await;

        result.map_err(|err| match err {
            CoalescedError::TooLarge => FeedError::TooLarge,
            CoalescedError::ParseError(msg) => FeedError::ParseError(msg),
            CoalescedError::Unavailable(cause) => FeedError::UpstreamUnavailable(cause),
            CoalescedError::Internal(cause) => FeedError::Internal(cause),
        })
    }
}

/// Negative cache window for a failed upstream fetch: `min(feed_ttl, 60 s)`,
/// honoring numeric `Retry-After` on `429` or `503` clamped into
/// `[min(feed_ttl, 60 s), feed_ttl]`.
fn compute_negative_ttl(feed_ttl: Duration, err: &FeedFetchError) -> Duration {
    let base = feed_ttl.min(BASE_NEGATIVE_CACHE_TTL);
    match err {
        FeedFetchError::UpstreamStatus {
            status: 429 | 503,
            retry_after_seconds: Some(secs),
        } => Duration::from_secs(*secs).clamp(base, feed_ttl),
        _ => base,
    }
}

fn json_field_names(value: &Value) -> Vec<String> {
    let map = match value {
        Value::Object(obj) => Some(obj),
        Value::Array(items) => items.first().and_then(Value::as_object),
        _ => None,
    };
    let Some(map) = map else {
        return Vec::new();
    };
    let mut keys: Vec<String> = map.keys().cloned().collect();
    keys.sort();
    keys.truncate(MAX_FIELD_NAMES);
    keys
}

fn cap_json_preview(value: Value) -> Option<Value> {
    if serde_json::to_vec(&value).is_ok_and(|bytes| bytes.len() <= MAX_TEST_PREVIEW_BYTES) {
        return Some(value);
    }
    match value {
        Value::Array(items) => {
            let mut out = Vec::new();
            let mut size = 2usize;
            for item in items.into_iter().take(10) {
                let len = serde_json::to_vec(&item)
                    .map(|b| b.len())
                    .unwrap_or(usize::MAX);
                if size + len + 1 > MAX_TEST_PREVIEW_BYTES {
                    break;
                }
                size += len + 1;
                out.push(item);
            }
            Some(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::new();
            let mut size = 2usize;
            for (k, v) in map.into_iter().take(20) {
                let len = k.len()
                    + serde_json::to_vec(&v)
                        .map(|b| b.len())
                        .unwrap_or(usize::MAX)
                    + 4;
                if size + len > MAX_TEST_PREVIEW_BYTES {
                    break;
                }
                size += len;
                out.insert(k, v);
            }
            Some(Value::Object(out))
        }
        Value::String(s) => {
            let truncated: String = s.chars().take(512).collect();
            Some(Value::String(truncated))
        }
        other => Some(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_ttl_caps_at_60s_and_honors_retry_after_up_to_feed_ttl() {
        let ttl = Duration::from_secs(300);
        let err_500 = FeedFetchError::UpstreamStatus {
            status: 500,
            retry_after_seconds: None,
        };
        assert_eq!(compute_negative_ttl(ttl, &err_500), Duration::from_secs(60));

        let err_429_120 = FeedFetchError::UpstreamStatus {
            status: 429,
            retry_after_seconds: Some(120),
        };
        assert_eq!(
            compute_negative_ttl(ttl, &err_429_120),
            Duration::from_secs(120)
        );

        let err_503_huge = FeedFetchError::UpstreamStatus {
            status: 503,
            retry_after_seconds: Some(99_999),
        };
        assert_eq!(compute_negative_ttl(ttl, &err_503_huge), ttl);

        let short_ttl = Duration::from_secs(30);
        assert_eq!(compute_negative_ttl(short_ttl, &err_500), short_ttl);
    }
}
