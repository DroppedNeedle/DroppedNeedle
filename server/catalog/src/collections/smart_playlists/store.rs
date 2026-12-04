//! Every statement takes the caller's id, including updates and deletes.
use droppedneedle_kernel::db::{Db, Lane};
use rusqlite::{OptionalExtension, params};

use super::SmartPlaylist;
use crate::collections::{db::StoreError, sql};

/// Maximum saved smart playlists per user, keeping list reads bounded.
pub(super) const MAX_SMART_PLAYLISTS: i64 = 100;

/// Result of attempting to insert a new smart playlist.
pub(super) enum CreateOutcome {
    /// Stored and returned.
    Created(SmartPlaylist),
    /// The user already has [`MAX_SMART_PLAYLISTS`] saved rules.
    LimitReached,
}

impl From<sql::SmartPlaylistRow> for SmartPlaylist {
    fn from(row: sql::SmartPlaylistRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            min_rating: row.min_rating,
        }
    }
}

pub(super) struct Owned<'a> {
    pub db: &'a Db,
    pub user_id: String,
}

impl Owned<'_> {
    pub async fn list(self) -> Result<Vec<SmartPlaylist>, StoreError> {
        self.db
            .read("list smart playlists", move |conn| {
                Ok(conn
                    .prepare_cached(sql::LIST_SMART.text())?
                    .query_map([self.user_id], sql::SmartPlaylistRow::read)?
                    .map(|result| result.map(SmartPlaylist::from))
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    pub async fn get(self, id: String) -> Result<Option<SmartPlaylist>, StoreError> {
        self.db
            .read("get smart playlist", move |conn| {
                Ok(conn
                    .query_row(
                        sql::GET_SMART.text(),
                        params![self.user_id, id],
                        sql::SmartPlaylistRow::read,
                    )
                    .optional()?
                    .map(SmartPlaylist::from))
            })
            .await
    }

    pub async fn create(self, name: String, min_rating: u8) -> Result<CreateOutcome, StoreError> {
        let playlist = SmartPlaylist {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            min_rating,
        };
        self.db
            .write(Lane::Foreground, "create smart playlist", move |tx| {
                let count: i64 =
                    tx.query_row(sql::COUNT_SMART.text(), [&self.user_id], |row| row.get(0))?;
                if count >= MAX_SMART_PLAYLISTS {
                    return Ok(CreateOutcome::LimitReached);
                }
                tx.execute(
                    sql::INSERT_SMART.text(),
                    params![
                        self.user_id,
                        playlist.id,
                        playlist.name,
                        playlist.min_rating
                    ],
                )?;
                Ok(CreateOutcome::Created(playlist))
            })
            .await
    }

    pub async fn update(
        self,
        id: String,
        name: String,
        min_rating: u8,
    ) -> Result<Option<SmartPlaylist>, StoreError> {
        let playlist = SmartPlaylist {
            id,
            name,
            min_rating,
        };
        self.db
            .write(Lane::Foreground, "update smart playlist", move |tx| {
                let changed = tx.execute(
                    sql::UPDATE_SMART.text(),
                    params![
                        self.user_id,
                        playlist.id,
                        playlist.name,
                        playlist.min_rating
                    ],
                )?;
                Ok((changed > 0).then_some(playlist))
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
