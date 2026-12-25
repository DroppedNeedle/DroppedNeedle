//! SQLite persistence for `app_card_feeds`, including secret header encryption
//! at rest via `Crypto` and card capability usage counts.

use std::collections::HashMap;
use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::runtime_config::{Crypto, KeepMode, TargetOrigin};
use rusqlite::{OptionalExtension as _, params};

use super::models::{HeaderInput, MAX_CARD_FEEDS, ValidatedFeedConfig, ViewerCardFeedItem};
use crate::cards::models::CardFeedFormat;
use crate::cards::sql::{self, CardFeedRow, FeedUsageRow, ViewerCardFeedRow};

/// Stored feed row ready for service assembly or fetching.
#[derive(Debug, Clone)]
pub struct StoredFeed {
    pub slug: String,
    pub description: String,
    pub url: String,
    pub format: CardFeedFormat,
    pub header_name: String,
    pub header_value_ciphertext: String,
    pub cache_ttl_seconds: i64,
    pub allow_lan: bool,
    pub allow_members: bool,
    pub updated_by_user_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<CardFeedRow> for StoredFeed {
    fn from(row: CardFeedRow) -> Self {
        Self {
            slug: row.slug,
            description: row.description,
            url: row.url,
            format: row.format,
            header_name: row.header_name,
            header_value_ciphertext: row.header_value_ciphertext,
            cache_ttl_seconds: row.cache_ttl_seconds,
            allow_lan: row.allow_lan,
            allow_members: row.allow_members,
            updated_by_user_id: row.updated_by_user_id,
            created_at: row.created_at.0,
            updated_at: row.updated_at.0,
        }
    }
}

/// Store-level errors mapped by [`FeedService`](super::service::FeedService).
#[derive(Debug, thiserror::Error)]
pub enum FeedStoreError {
    #[error("feed not found")]
    NotFound,
    #[error("a feed with slug '{0}' already exists")]
    DuplicateSlug(String),
    #[error("maximum of {max} named feeds reached")]
    LimitReached { max: i64 },
    #[error("cannot keep masked header value when no secret header is stored")]
    MissingStoredHeader,
    #[error("cannot keep masked header value when changing the header name")]
    HeaderNameChangedWithMask,
    #[error("cannot keep masked header value when changing the feed origin")]
    OriginChangedWithMask,
    #[error("feed secret encryption failed: {0}")]
    Crypto(String),
    #[error("feed store error: {0}")]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for FeedStoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(DbError::from(error))
    }
}

/// Persistence over `app_card_feeds`.
#[derive(Clone)]
pub struct FeedStore {
    db: Db,
    clock: Arc<dyn Clock>,
    crypto: Arc<Crypto>,
}

impl FeedStore {
    /// Build over the shared database, clock, and data key.
    pub fn new(db: Db, clock: Arc<dyn Clock>, crypto: Arc<Crypto>) -> Self {
        Self { db, clock, crypto }
    }

    /// Decrypt a stored secret header ciphertext.
    pub fn decrypt_header(&self, ciphertext: &str) -> Result<String, FeedStoreError> {
        if ciphertext.is_empty() {
            return Ok(String::new());
        }
        self.crypto
            .decrypt(ciphertext)
            .map_err(|err| FeedStoreError::Crypto(err.to_string()))
    }

    /// List all feeds and their `used_by_cards` counts (admin).
    pub async fn list_admin(
        &self,
    ) -> Result<(Vec<StoredFeed>, HashMap<String, u64>), FeedStoreError> {
        self.db
            .read("card_feeds.list_admin", |conn| {
                // Feed rows and card usage counts share one read closure so
                // every `used_by_cards` value reflects the same snapshot as the
                // returned feed list.
                let rows = conn
                    .prepare_cached(sql::LIST_CARD_FEEDS.text())?
                    .query_map([], CardFeedRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                let usage_rows = conn
                    .prepare_cached(sql::FEED_USED_BY_CARD_COUNTS.text())?
                    .query_map([], FeedUsageRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut usage = HashMap::with_capacity(usage_rows.len());
                for row in usage_rows {
                    usage.insert(row.slug, u64::try_from(row.card_count).unwrap_or(0));
                }
                Ok::<_, DbError>((rows.into_iter().map(StoredFeed::from).collect(), usage))
            })
            .await
            .map_err(FeedStoreError::from)
    }

    /// Read one stored feed by slug.
    pub async fn get(&self, slug: &str) -> Result<Option<StoredFeed>, FeedStoreError> {
        let slug = slug.to_owned();
        self.db
            .read("card_feeds.get", move |conn| {
                let row = conn
                    .prepare_cached(sql::GET_CARD_FEED.text())?
                    .query_row(params![&slug], CardFeedRow::read)
                    .optional()?;
                Ok::<_, DbError>(row.map(StoredFeed::from))
            })
            .await
            .map_err(FeedStoreError::from)
    }

    /// List viewer-safe feed metadata (`all` for admin, `allow_members = 1` for members).
    pub async fn list_viewer(
        &self,
        is_admin: bool,
    ) -> Result<Vec<ViewerCardFeedItem>, FeedStoreError> {
        self.db
            .read("card_feeds.list_viewer", move |conn| {
                let stmt = if is_admin {
                    sql::LIST_VIEWER_CARD_FEEDS_ALL
                } else {
                    sql::LIST_VIEWER_CARD_FEEDS_MEMBERS
                };
                let rows = conn
                    .prepare_cached(stmt.text())?
                    .query_map([], ViewerCardFeedRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, DbError>(
                    rows.into_iter()
                        .map(|row| ViewerCardFeedItem {
                            slug: row.slug,
                            description: row.description,
                            format: row.format,
                            cache_ttl_seconds: row.cache_ttl_seconds,
                        })
                        .collect(),
                )
            })
            .await
            .map_err(FeedStoreError::from)
    }

    /// Insert a new feed row atomically, enforcing the 32-feed cap and unique slug.
    pub async fn create(
        &self,
        admin_user_id: &str,
        config: ValidatedFeedConfig,
    ) -> Result<(StoredFeed, u64), FeedStoreError> {
        let (header_name, ciphertext) = match config.header {
            HeaderInput::None => (String::new(), String::new()),
            HeaderInput::Plaintext { name, value } => {
                let sealed = self
                    .crypto
                    .encrypt(&value)
                    .map_err(|err| FeedStoreError::Crypto(err.to_string()))?;
                (name, sealed)
            }
            HeaderInput::KeepExisting { .. } => return Err(FeedStoreError::MissingStoredHeader),
        };
        let now = self.clock.now_ms();
        let admin_user_id = admin_user_id.to_owned();

        self.db
            .write(Lane::Foreground, "card_feeds.create", move |tx| {
                let existing: Option<CardFeedRow> = tx
                    .prepare_cached(sql::GET_CARD_FEED.text())?
                    .query_row(params![&config.slug], CardFeedRow::read)
                    .optional()?;
                if existing.is_some() {
                    return Err(FeedStoreError::DuplicateSlug(config.slug));
                }
                let count: i64 = tx
                    .prepare_cached(sql::COUNT_CARD_FEEDS.text())?
                    .query_row([], |row| row.get(0))?;
                if count >= MAX_CARD_FEEDS {
                    return Err(FeedStoreError::LimitReached {
                        max: MAX_CARD_FEEDS,
                    });
                }
                tx.execute(
                    sql::INSERT_CARD_FEED.text(),
                    params![
                        &config.slug,
                        &config.description,
                        &config.url,
                        config.format,
                        &header_name,
                        &ciphertext,
                        config.cache_ttl_seconds,
                        config.allow_lan,
                        config.allow_members,
                        &admin_user_id,
                        Millis(now),
                    ],
                )?;
                let used: i64 = tx
                    .prepare_cached(sql::FEED_USED_BY_CARD_COUNT_ONE.text())?
                    .query_row(params![&config.slug], |row| row.get(0))?;
                let stored = StoredFeed {
                    slug: config.slug,
                    description: config.description,
                    url: config.url,
                    format: config.format,
                    header_name,
                    header_value_ciphertext: ciphertext,
                    cache_ttl_seconds: config.cache_ttl_seconds,
                    allow_lan: config.allow_lan,
                    allow_members: config.allow_members,
                    updated_by_user_id: Some(admin_user_id),
                    created_at: now,
                    updated_at: now,
                };
                Ok((stored, u64::try_from(used).unwrap_or(0)))
            })
            .await
    }

    /// Update an existing feed row, honoring mask-means-keep for secret headers.
    pub async fn update(
        &self,
        admin_user_id: &str,
        config: ValidatedFeedConfig,
    ) -> Result<(StoredFeed, u64), FeedStoreError> {
        let encrypted_new = match &config.header {
            HeaderInput::Plaintext { value, .. } => Some(
                self.crypto
                    .encrypt(value)
                    .map_err(|err| FeedStoreError::Crypto(err.to_string()))?,
            ),
            HeaderInput::None | HeaderInput::KeepExisting { .. } => None,
        };
        let now = self.clock.now_ms();
        let admin_user_id = admin_user_id.to_owned();

        self.db
            .write(Lane::Foreground, "card_feeds.update", move |tx| {
                let Some(existing) = tx
                    .prepare_cached(sql::GET_CARD_FEED.text())?
                    .query_row(params![&config.slug], CardFeedRow::read)
                    .optional()?
                else {
                    return Err(FeedStoreError::NotFound);
                };

                let (header_name, ciphertext) = match config.header {
                    HeaderInput::None => (String::new(), String::new()),
                    HeaderInput::KeepExisting { name } => {
                        if existing.header_value_ciphertext.is_empty() {
                            return Err(FeedStoreError::MissingStoredHeader);
                        }
                        if !existing.header_name.eq_ignore_ascii_case(&name) {
                            return Err(FeedStoreError::HeaderNameChangedWithMask);
                        }
                        TargetOrigin::check_masked_keep(&existing.url, &config.url, KeepMode::Save)
                            .map_err(|_| FeedStoreError::OriginChangedWithMask)?;
                        (name, existing.header_value_ciphertext)
                    }
                    HeaderInput::Plaintext { name, .. } => {
                        (name, encrypted_new.unwrap_or_default())
                    }
                };

                // Guarantee monotonic `updated_at` even when two updates happen in the same ms
                // so the `(slug, updated_at)` cache key always turns over immediately.
                let next_updated_at = now.max(existing.updated_at.0 + 1);
                tx.execute(
                    sql::UPDATE_CARD_FEED.text(),
                    params![
                        &config.slug,
                        &config.description,
                        &config.url,
                        config.format,
                        &header_name,
                        &ciphertext,
                        config.cache_ttl_seconds,
                        config.allow_lan,
                        config.allow_members,
                        &admin_user_id,
                        Millis(next_updated_at),
                    ],
                )?;
                let used: i64 = tx
                    .prepare_cached(sql::FEED_USED_BY_CARD_COUNT_ONE.text())?
                    .query_row(params![&config.slug], |row| row.get(0))?;
                let stored = StoredFeed {
                    slug: config.slug,
                    description: config.description,
                    url: config.url,
                    format: config.format,
                    header_name,
                    header_value_ciphertext: ciphertext,
                    cache_ttl_seconds: config.cache_ttl_seconds,
                    allow_lan: config.allow_lan,
                    allow_members: config.allow_members,
                    updated_by_user_id: Some(admin_user_id),
                    created_at: existing.created_at.0,
                    updated_at: next_updated_at,
                };
                Ok((stored, u64::try_from(used).unwrap_or(0)))
            })
            .await
    }

    /// Delete one feed row by slug. Returns `NotFound` when absent.
    pub async fn delete(&self, slug: &str) -> Result<(), FeedStoreError> {
        let slug = slug.to_owned();
        self.db
            .write(Lane::Foreground, "card_feeds.delete", move |tx| {
                let affected = tx.execute(sql::DELETE_CARD_FEED.text(), params![&slug])?;
                if affected == 0 {
                    return Err(FeedStoreError::NotFound);
                }
                Ok(())
            })
            .await
    }
}
