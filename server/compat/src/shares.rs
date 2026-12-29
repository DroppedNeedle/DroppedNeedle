//! Share links over `compat_shares` and `compat_share_tracks`: a person's
//! songs, opened by anyone with the link until it expires or is deleted.
//!
//! The link is signed with the data key (see [`crate::subsonic::share`]),
//! so nothing secret is stored here. A share's songs are fixed when it is
//! made, so it serves only those songs, whatever happens to the album or
//! playlist they came from.
//!
//! A share page's "Save to" press (`POST /share/{id}`) is the one `/share/`
//! address that calls out: off by default (`share_saves_enabled: false`),
//! only for a non-empty album or playlist share while enabled, and through
//! `providers::soundiiz`, which keeps up to 512 ephemeral 24h links in RAM
//! (keyed on share, creation time, destination, and live title/tracks digest)
//! until an hour before they expire and follows only a link under its import
//! address.

use std::collections::HashMap;

use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::sql;
use droppedneedle_catalog::collections::db::{CollectionsDb, StoreError};

/// Most songs one share holds.
pub const MAX_SHARE_TRACKS: usize = 500;

/// What a share is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShareKind {
    /// One library song, by track id.
    Track,
    /// Every song of a library album, by album id.
    Album,
    /// Every library song of a playlist the caller may see, by playlist id.
    Playlist,
}

droppedneedle_kernel::spelled!(ShareKind {
    Track => "track",
    Album => "album",
    Playlist => "playlist",
});

/// One share, without its songs. Times are unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRow {
    pub id: i64,
    pub user_id: String,
    pub description: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_visited_at: Option<i64>,
    pub visit_count: i64,
    /// The owner's role now.
    pub owner_role: String,
    /// The one song, album or playlist it was made from; `None` for songs
    /// picked in an app.
    pub kind: Option<ShareKind>,
}

impl From<sql::ShareColumns> for ShareRow {
    fn from(row: sql::ShareColumns) -> Self {
        Self {
            id: row.id,
            user_id: row.user_id,
            description: row.description,
            created_at: row.created_at,
            expires_at: row.expires_at,
            last_visited_at: row.last_visited_at,
            visit_count: row.visit_count,
            owner_role: row.role,
            kind: row.kind,
        }
    }
}

/// Durable share links.
#[derive(Debug, Clone)]
pub struct CompatShares {
    db: CollectionsDb,
}

impl CompatShares {
    /// Shares over one database.
    pub fn new(db: CollectionsDb) -> Self {
        Self { db }
    }

    /// Make a share of `file_ids`, in order, and answer its id.
    pub async fn create(
        &self,
        user_id: &str,
        description: &str,
        kind: Option<ShareKind>,
        file_ids: &[String],
        now_ms: i64,
        expires_at: i64,
    ) -> Result<i64, StoreError> {
        let (user_id, description, file_ids) = (
            user_id.to_owned(),
            description.to_owned(),
            file_ids.to_vec(),
        );
        self.db
            .write("compat.share.create", move |tx| {
                tx.execute(
                    sql::PUT_SHARE.text(),
                    params![user_id, description, now_ms, expires_at, kind],
                )?;
                let id = tx.last_insert_rowid();
                let mut add = tx.prepare_cached(sql::PUT_SHARE_TRACK.text())?;
                for (position, file_id) in file_ids.iter().enumerate() {
                    add.execute(params![id, position as i64, file_id])?;
                }
                Ok(id)
            })
            .await
    }

    /// One share, or `None`.
    pub async fn get(&self, id: i64) -> Result<Option<ShareRow>, StoreError> {
        self.db
            .read("compat.share", move |conn| {
                Ok(conn
                    .query_row(sql::SHARE.text(), [id], sql::ShareColumns::read)
                    .optional()?
                    .map(ShareRow::from))
            })
            .await
    }

    /// A user's shares, newest first.
    pub async fn list(&self, user_id: &str) -> Result<Vec<ShareRow>, StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .read("compat.shares", move |conn| {
                let rows = conn
                    .prepare_cached(sql::SHARES_OF.text())?
                    .query_map([&user_id], sql::ShareColumns::read)?
                    .map(|row| row.map(ShareRow::from))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// A user's shares, newest first, each with its song ids in order. One
    /// snapshot, so every share listed comes with the songs it holds.
    pub async fn list_with_tracks(
        &self,
        user_id: &str,
    ) -> Result<Vec<(ShareRow, Vec<String>)>, StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .read("compat.shares.with_tracks", move |conn| {
                let rows = conn
                    .prepare_cached(sql::SHARES_OF.text())?
                    .query_map([&user_id], sql::ShareColumns::read)?
                    .map(|row| row.map(ShareRow::from))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut tracks: HashMap<i64, Vec<String>> = HashMap::new();
                let mut statement = conn.prepare_cached(sql::SHARE_TRACKS_OF.text())?;
                for track in statement.query_map([&user_id], sql::ShareTrackColumns::read)? {
                    let track = track?;
                    tracks
                        .entry(track.share_id)
                        .or_default()
                        .push(track.file_id);
                }
                Ok(rows
                    .into_iter()
                    .map(|row| {
                        let songs = tracks.remove(&row.id).unwrap_or_default();
                        (row, songs)
                    })
                    .collect())
            })
            .await
    }

    /// A share's song ids in order.
    pub async fn tracks(&self, id: i64) -> Result<Vec<String>, StoreError> {
        self.db
            .read("compat.share.tracks", move |conn| {
                let rows = conn
                    .prepare_cached(sql::SHARE_TRACKS.text())?
                    .query_map([id], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(rows)
            })
            .await
    }

    /// The song id at `position` of a share, or `None`.
    pub async fn track_at(&self, id: i64, position: i64) -> Result<Option<String>, StoreError> {
        self.db
            .read("compat.share.track", move |conn| {
                Ok(conn
                    .query_row(sql::SHARE_TRACK_AT.text(), [id, position], |row| row.get(0))
                    .optional()?)
            })
            .await
    }

    /// Change a share's description and expiry. `false` when there is no
    /// such share that `user_id` may change (`any` for an admin).
    pub async fn update(
        &self,
        id: i64,
        user_id: &str,
        any: bool,
        description: &str,
        expires_at: i64,
    ) -> Result<bool, StoreError> {
        let (user_id, description) = (user_id.to_owned(), description.to_owned());
        self.db
            .write("compat.share.update", move |tx| {
                let changed = tx.execute(
                    sql::UPDATE_SHARE.text(),
                    params![id, description, expires_at, user_id, i64::from(any)],
                )?;
                Ok(changed == 1)
            })
            .await
    }

    /// Delete a share and its songs. `false` when there is no such share
    /// that `user_id` may delete (`any` for an admin).
    pub async fn delete(&self, id: i64, user_id: &str, any: bool) -> Result<bool, StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .write("compat.share.delete", move |tx| {
                let changed = tx.execute(
                    sql::DELETE_SHARE.text(),
                    params![id, user_id, i64::from(any)],
                )?;
                Ok(changed == 1)
            })
            .await
    }

    /// Count a visit to a share's page, unless one was counted less than
    /// `every_ms` before.
    pub async fn visit(&self, id: i64, now_ms: i64, every_ms: i64) -> Result<(), StoreError> {
        self.db
            .write("compat.share.visit", move |tx| {
                tx.execute(sql::VISIT_SHARE.text(), params![id, now_ms, every_ms])?;
                Ok(())
            })
            .await
    }
}
