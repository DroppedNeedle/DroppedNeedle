//! Star ratings over `catalog_user_ratings`.
//!
//! One row per (user, kind, item), rating 1 to 5. A Subsonic app sets
//! them; clearing a rating deletes the row. Reads give the caller's own
//! rating beside the mean of every user's.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};

use super::super::db::{CollectionsDb, StoreError};
use super::super::sql;

/// What a rating is on: the table's `item_kind` values.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RatedKind {
    /// A local artist.
    Artist,
    /// A local album.
    Album,
    /// A local track.
    Track,
}

droppedneedle_kernel::spelled!(RatedKind {
    Artist => "artist",
    Album => "album",
    Track => "track",
});

/// The highest rating; 0 clears one.
pub const MAX_RATING: u8 = 5;

/// One item's ratings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemRating {
    /// The caller's rating, None when they have not rated it.
    pub own: Option<u8>,
    /// The mean of every user's rating.
    pub average: f64,
}

/// The ratings store.
#[derive(Clone, Debug)]
pub struct RatingStore {
    db: CollectionsDb,
}

fn write_rating(
    conn: &Connection,
    user_id: &str,
    kind: RatedKind,
    item_id: &str,
    rating: u8,
    now_ms: i64,
) -> rusqlite::Result<()> {
    if rating == 0 {
        conn.execute(
            sql::CLEAR_RATING.text(),
            params![user_id, kind.as_str(), item_id],
        )?;
    } else {
        conn.execute(
            sql::SET_RATING.text(),
            params![user_id, kind.as_str(), item_id, rating, now_ms],
        )?;
    }
    Ok(())
}

fn recording_ratings_enabled(conn: &Connection, user_id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(sql::RECORDING_RATINGS_ENABLED.text())?
        .query_row([user_id], |row| row.get(0))
}

fn recording_for_track(conn: &Connection, item_id: &str) -> rusqlite::Result<Option<String>> {
    conn.prepare_cached(crate::local::sql::RECORDING_SEED.text())?
        .query_row([item_id], |row| row.get(1))
        .optional()
}

fn write_recording_rating(
    conn: &Connection,
    user_id: &str,
    recording: &str,
    rating: u8,
    now_ms: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        sql::SET_RECORDING_RATING.text(),
        params![user_id, recording, rating, now_ms],
    )?;
    Ok(())
}

impl RatingStore {
    /// Store over one database.
    pub fn new(db: CollectionsDb) -> Self {
        Self { db }
    }

    /// Whether the listener uses recording ratings.
    pub async fn recording_ratings_enabled(&self, user_id: &str) -> Result<bool, StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .read("ratings.recording_mode", move |conn| {
                Ok(recording_ratings_enabled(conn, &user_id)?)
            })
            .await
    }

    /// Change the mode without rewriting any existing file ratings.
    pub async fn set_recording_ratings_enabled(
        &self,
        user_id: &str,
        enabled: bool,
    ) -> Result<(), StoreError> {
        let user_id = user_id.to_owned();
        let statement = if enabled {
            sql::ENABLE_RECORDING_RATINGS
        } else {
            sql::DISABLE_RECORDING_RATINGS
        };
        self.db
            .write("ratings.set_recording_mode", move |tx| {
                tx.execute(statement.text(), [user_id])?;
                Ok(())
            })
            .await
    }

    /// Set the user's rating of one item, or clear it with 0. Callers keep
    /// `rating` at most [`MAX_RATING`].
    pub async fn set(
        &self,
        user_id: &str,
        kind: RatedKind,
        item_id: &str,
        rating: u8,
    ) -> Result<(), StoreError> {
        let user_id = user_id.to_owned();
        let item_id = item_id.to_owned();
        let now_ms = self.db.now_ms();
        self.db
            .write("ratings.set", move |tx| {
                if kind == RatedKind::Track
                    && recording_ratings_enabled(tx, &user_id)?
                    && let Some(recording) = recording_for_track(tx, &item_id)?
                {
                    write_recording_rating(tx, &user_id, &recording, rating, now_ms)?;
                } else {
                    write_rating(tx, &user_id, kind, &item_id, rating, now_ms)?;
                }
                Ok(())
            })
            .await
    }

    /// Verify the recording and rate its live copies in the same write transaction.
    pub async fn set_recording_copies(
        &self,
        user_id: &str,
        item_id: &str,
        rating: u8,
    ) -> Result<Vec<String>, StoreError> {
        let user_id = user_id.to_owned();
        let item_id = item_id.to_owned();
        let now_ms = self.db.now_ms();
        self.db
            .write("ratings.set_recording_copies", move |tx| {
                let Some(recording) = recording_for_track(tx, &item_id)? else {
                    write_rating(tx, &user_id, RatedKind::Track, &item_id, rating, now_ms)?;
                    return Ok(Vec::new());
                };
                let copies = tx
                    .prepare_cached(crate::local::sql::RECORDING_COPY_IDS.text())?
                    .query_map(params![&recording, &item_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                if recording_ratings_enabled(tx, &user_id)? {
                    write_recording_rating(tx, &user_id, &recording, rating, now_ms)?;
                } else {
                    for id in std::iter::once(&item_id).chain(&copies) {
                        write_rating(tx, &user_id, RatedKind::Track, id, rating, now_ms)?;
                    }
                }
                Ok(copies)
            })
            .await
    }

    /// The ratings of each of `ids` that anyone has rated, with the
    /// user's own, in one read per 500 ids.
    pub async fn ratings(
        &self,
        user_id: &str,
        kind: RatedKind,
        ids: &[String],
    ) -> Result<HashMap<String, ItemRating>, StoreError> {
        let mut out = HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        for chunk in ids.chunks(500) {
            let user_id = user_id.to_owned();
            let ids = serde_json::json!(chunk).to_string();
            let rows = self
                .db
                .read("ratings.ratings", move |conn| {
                    let rows = conn
                        .prepare_cached(sql::ITEM_RATINGS.text())?
                        .query_map(params![user_id, kind.as_str(), ids], |row| {
                            let own: Option<i64> = row.get(1)?;
                            Ok((
                                row.get::<_, String>(0)?,
                                ItemRating {
                                    own: own.and_then(|own| u8::try_from(own).ok()),
                                    average: row.get(2)?,
                                },
                            ))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(rows)
                })
                .await?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// The ids of one kind the user rated, highest first, then the most
    /// recently rated.
    pub async fn rated_ids(
        &self,
        user_id: &str,
        kind: RatedKind,
    ) -> Result<Vec<String>, StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .read("ratings.rated_ids", move |conn| {
                let kind_name = kind.as_str();
                let (statement, binds): (_, &[&dyn rusqlite::ToSql]) = if kind == RatedKind::Track {
                    (sql::RATED_TRACK_IDS, &[&user_id])
                } else {
                    (sql::RATED_IDS, &[&user_id, &kind_name])
                };
                let ids = conn
                    .prepare_cached(statement.text())?
                    .query_map(binds, |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(ids)
            })
            .await
    }
}
