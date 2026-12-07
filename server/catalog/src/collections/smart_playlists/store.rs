//! Every statement takes the caller's id, including updates and deletes.
use std::collections::HashSet;

use droppedneedle_kernel::db::{Db, Lane};
use rusqlite::{OptionalExtension, params};

use super::SmartPlaylist;
use crate::collections::{db::StoreError, sql};

/// Maximum saved smart playlists per user, keeping list reads bounded.
pub(super) const MAX_SMART_PLAYLISTS: i64 = 100;

/// Stored definition of one smart playlist without computed track count or covers.
pub(super) struct SmartPlaylistDef {
    pub id: String,
    pub name: String,
    pub min_rating: u8,
}

impl From<sql::SmartPlaylistRow> for SmartPlaylistDef {
    fn from(row: sql::SmartPlaylistRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            min_rating: row.min_rating,
        }
    }
}

/// Result of attempting to insert a new smart playlist.
pub(super) enum CreateOutcome {
    /// Stored and returned (summary read runs on the read pool after commit).
    Created(SmartPlaylistDef),
    /// The user already has [`MAX_SMART_PLAYLISTS`] saved rules.
    LimitReached,
}

struct RatingCover {
    sort_key: String,
    cover_url: String,
    release_group_mbid: Option<String>,
}

/// Per-rating-tier track counts and top candidate cover URLs for one user,
/// rolled up in memory across tiers `min_rating..=5`.
pub(super) struct RatingSummary {
    tier_counts: [u64; 6],
    tier_covers: [Vec<RatingCover>; 6],
}

impl RatingSummary {
    fn read(conn: &rusqlite::Connection, user_id: &str) -> rusqlite::Result<Self> {
        let mut summary = Self {
            tier_counts: [0; 6],
            tier_covers: std::array::from_fn(|_| Vec::new()),
        };
        let mut stmt = conn.prepare_cached(sql::SMART_RATING_SUMMARY.text())?;
        let rows = stmt.query_map([user_id], sql::SmartRatingSummaryRow::read)?;
        for row in rows {
            let row = row?;
            let tier = usize::from(row.tier);
            if !(1..=5).contains(&tier) {
                continue;
            }
            if let Some(cover_url) = row.cover_url {
                summary.tier_covers[tier].push(RatingCover {
                    sort_key: row.sort_key,
                    cover_url,
                    release_group_mbid: row.release_group_mbid,
                });
            } else {
                summary.tier_counts[tier] = u64::try_from(row.track_count).unwrap_or(0);
            }
        }
        Ok(summary)
    }

    /// Release-group MBIDs used as fallback covers (albums without local art)
    /// across all rating tiers, so callers can filter out known-missing covers.
    pub fn release_group_fallbacks(&self) -> impl Iterator<Item = &str> {
        self.tier_covers
            .iter()
            .flat_map(|covers| covers.iter())
            .filter_map(|cover| cover.release_group_mbid.as_deref())
    }

    pub fn apply(&self, def: SmartPlaylistDef, missing_groups: &HashSet<String>) -> SmartPlaylist {
        let low = usize::from(def.min_rating.clamp(1, 5));
        let track_count: u64 = self.tier_counts[low..=5].iter().sum();
        let mut candidates: Vec<(&str, &str)> = Vec::new();
        for covers in &self.tier_covers[low..=5] {
            for cover in covers {
                if cover
                    .release_group_mbid
                    .as_deref()
                    .is_some_and(|group| missing_groups.contains(group))
                {
                    continue;
                }
                candidates.push((cover.sort_key.as_str(), cover.cover_url.as_str()));
            }
        }
        candidates.sort_unstable();
        let mut cover_urls = Vec::with_capacity(4);
        for (_, url) in candidates {
            if !cover_urls.iter().any(|existing: &String| existing == url) {
                cover_urls.push(url.to_owned());
                if cover_urls.len() == 4 {
                    break;
                }
            }
        }
        SmartPlaylist {
            id: def.id,
            name: def.name,
            min_rating: def.min_rating,
            track_count,
            cover_urls,
        }
    }
}

pub(super) struct Owned<'a> {
    pub db: &'a Db,
    pub user_id: String,
}

impl Owned<'_> {
    pub async fn list(self) -> Result<(Vec<SmartPlaylistDef>, Option<RatingSummary>), StoreError> {
        // Read the saved rules and their rating summary in one snapshot so
        // counts and covers match the listed rules.
        self.db
            .read("list smart playlists", move |conn| {
                let rows: Vec<SmartPlaylistDef> = conn
                    .prepare_cached(sql::LIST_SMART.text())?
                    .query_map([&self.user_id], sql::SmartPlaylistRow::read)?
                    .map(|row| row.map(SmartPlaylistDef::from))
                    .collect::<rusqlite::Result<_>>()?;
                if rows.is_empty() {
                    return Ok((Vec::new(), None));
                }
                let summary = RatingSummary::read(conn, &self.user_id)?;
                Ok((rows, Some(summary)))
            })
            .await
    }

    pub async fn get(
        self,
        id: String,
    ) -> Result<Option<(SmartPlaylistDef, RatingSummary)>, StoreError> {
        // Read the rule and its rating summary in one snapshot so the returned
        // min_rating matches the computed counts and covers.
        self.db
            .read("get smart playlist", move |conn| {
                let Some(row) = conn
                    .query_row(
                        sql::GET_SMART.text(),
                        params![&self.user_id, id],
                        sql::SmartPlaylistRow::read,
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
                let summary = RatingSummary::read(conn, &self.user_id)?;
                Ok(Some((row.into(), summary)))
            })
            .await
    }

    /// Lightweight read of one smart playlist's rule without computing its
    /// rating summary, used by [`super::service::SmartPlaylistsService::tracks`].
    pub async fn definition(self, id: String) -> Result<Option<SmartPlaylistDef>, StoreError> {
        self.db
            .read("get smart playlist definition", move |conn| {
                let row = conn
                    .query_row(
                        sql::GET_SMART.text(),
                        params![&self.user_id, id],
                        sql::SmartPlaylistRow::read,
                    )
                    .optional()?;
                Ok(row.map(SmartPlaylistDef::from))
            })
            .await
    }

    /// Read the caller's rating summary on the read pool (called after a write
    /// transaction commits so writes never hold the write lock for aggregation).
    pub async fn rating_summary(self) -> Result<RatingSummary, StoreError> {
        self.db
            .read("smart playlist rating summary", move |conn| {
                RatingSummary::read(conn, &self.user_id).map_err(StoreError::from)
            })
            .await
    }

    pub async fn create(self, name: String, min_rating: u8) -> Result<CreateOutcome, StoreError> {
        let id = uuid::Uuid::new_v4().to_string();
        self.db
            .write(Lane::Foreground, "create smart playlist", move |tx| {
                let count: i64 =
                    tx.query_row(sql::COUNT_SMART.text(), [&self.user_id], |row| row.get(0))?;
                if count >= MAX_SMART_PLAYLISTS {
                    return Ok(CreateOutcome::LimitReached);
                }
                tx.execute(
                    sql::INSERT_SMART.text(),
                    params![&self.user_id, &id, &name, min_rating],
                )?;
                Ok(CreateOutcome::Created(SmartPlaylistDef {
                    id,
                    name,
                    min_rating,
                }))
            })
            .await
    }

    pub async fn update(
        self,
        id: String,
        name: String,
        min_rating: u8,
    ) -> Result<Option<SmartPlaylistDef>, StoreError> {
        self.db
            .write(Lane::Foreground, "update smart playlist", move |tx| {
                let changed = tx.execute(
                    sql::UPDATE_SMART.text(),
                    params![&self.user_id, &id, &name, min_rating],
                )?;
                if changed == 0 {
                    return Ok(None);
                }
                Ok(Some(SmartPlaylistDef {
                    id,
                    name,
                    min_rating,
                }))
            })
            .await
    }

    pub async fn delete(self, id: String) -> Result<bool, StoreError> {
        let changed = self
            .db
            .write::<_, StoreError, _>(Lane::Foreground, "delete smart playlist", move |tx| {
                Ok(tx.execute(sql::DELETE_SMART.text(), params![self.user_id, id])?)
            })
            .await?;
        Ok(changed > 0)
    }
}
