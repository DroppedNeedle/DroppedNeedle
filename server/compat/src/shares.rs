//! Share links over `compat_shares` and `compat_share_tracks`: a person's
//! songs, opened by anyone with the link until it expires or is deleted.
//!
//! The link is signed with the data key (see [`crate::subsonic::share`]),
//! so nothing secret is stored here. A share's songs are fixed when it is
//! made, so it serves only those songs, whatever happens to the album or
//! playlist they came from.

use std::collections::HashMap;

use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::sql;
use droppedneedle_auth::session::tokens::secret_eq;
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
    /// The Jam a guest link opens; none for a share of songs.
    pub jam_id: Option<String>,
    /// A guest link's code.
    pub passcode: Option<String>,
    /// How many wrong codes a guest link was given.
    pub missed_codes: i64,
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
            jam_id: row.jam_id,
            passcode: row.passcode,
            missed_codes: row.missed_codes,
        }
    }
}

/// Wrong codes after which a guest link takes no more guests.
pub const MAX_MISSED_CODES: i64 = 10;
/// Most guests one guest link takes.
pub const MAX_GUESTS: i64 = 50;

/// How long a guest link lasts at most, in milliseconds.
pub const GUEST_LINK_MS: i64 = 24 * 60 * 60 * 1000;

/// A new guest link's code: 6 digits from the system random source, each
/// as likely as any other.
pub fn new_passcode() -> Result<String, getrandom::Error> {
    // The largest multiple of a million a u32 holds; draws above it are
    // thrown away so no code comes up more often than another.
    const FAIR: u32 = 4_294_000_000;
    loop {
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes)?;
        let draw = u32::from_le_bytes(bytes);
        if draw < FAIR {
            return Ok(format!("{:06}", draw % 1_000_000));
        }
    }
}

/// Someone who joined a Jam through its guest link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guest {
    pub id: i64,
    pub name: String,
}

/// What giving a guest link's code did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Joined {
    /// The code was right: the new guest.
    Guest(Guest),
    /// The code was wrong, and counted.
    WrongCode,
    /// The link has all the guests it takes.
    Full,
    /// The link took too many wrong codes, or is gone.
    Closed,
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
                let mut add = tx.prepare(sql::PUT_SHARE_TRACK.text())?;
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
                    .prepare(sql::SHARES_OF.text())?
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
                    .prepare(sql::SHARES_OF.text())?
                    .query_map([&user_id], sql::ShareColumns::read)?
                    .map(|row| row.map(ShareRow::from))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut tracks: HashMap<i64, Vec<String>> = HashMap::new();
                let mut statement = conn.prepare(sql::SHARE_TRACKS_OF.text())?;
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
                    .prepare(sql::SHARE_TRACKS.text())?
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

    /// Jam `jam_id`'s guest link, or `None`.
    pub async fn guest_link(&self, jam_id: &str) -> Result<Option<ShareRow>, StoreError> {
        let jam_id = jam_id.to_owned();
        self.db
            .read("compat.guest_link", move |conn| {
                Ok(conn
                    .query_row(sql::GUEST_LINK.text(), [&jam_id], sql::ShareColumns::read)
                    .optional()?
                    .map(ShareRow::from))
            })
            .await
    }

    /// Make Jam `jam_id`'s guest link with code `passcode`, in place of the
    /// one it had, whose guests go with it. Answers the link's id.
    pub async fn make_guest_link(
        &self,
        user_id: &str,
        jam_id: &str,
        description: &str,
        passcode: &str,
        now_ms: i64,
        expires_at: i64,
    ) -> Result<i64, StoreError> {
        let (user_id, jam_id, description, passcode) = (
            user_id.to_owned(),
            jam_id.to_owned(),
            description.to_owned(),
            passcode.to_owned(),
        );
        self.db
            .write("compat.guest_link.make", move |tx| {
                tx.execute(sql::DELETE_GUEST_LINK.text(), [&jam_id])?;
                tx.execute(
                    sql::PUT_GUEST_LINK.text(),
                    params![user_id, description, now_ms, expires_at, jam_id, passcode],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .await
    }

    /// Turn off Jam `jam_id`'s guest link; its guests go with it.
    pub async fn end_guest_link(&self, jam_id: &str) -> Result<(), StoreError> {
        let jam_id = jam_id.to_owned();
        self.db
            .write("compat.guest_link.end", move |tx| {
                tx.execute(sql::DELETE_GUEST_LINK.text(), [&jam_id])?;
                Ok(())
            })
            .await
    }

    /// Someone gives guest link `id` the code `code` and the name `name`.
    /// The check and its count are one write, so no more than
    /// [`MAX_MISSED_CODES`] wrong codes are ever tried, however many come
    /// at once. A right code makes a guest known by `token_hash`.
    pub async fn join(
        &self,
        id: i64,
        code: &str,
        name: &str,
        token_hash: &str,
        now_ms: i64,
    ) -> Result<Joined, StoreError> {
        let (code, name, token_hash) = (code.to_owned(), name.to_owned(), token_hash.to_owned());
        self.db
            .write("compat.guest_link.join", move |tx| {
                let Some(row) = tx
                    .query_row(sql::SHARE.text(), [id], sql::ShareColumns::read)
                    .optional()?
                else {
                    return Ok(Joined::Closed);
                };
                let Some(passcode) = row.passcode.filter(|_| row.missed_codes < MAX_MISSED_CODES)
                else {
                    return Ok(Joined::Closed);
                };
                if !secret_eq(&passcode, &code) {
                    tx.execute(sql::MISS_CODE.text(), [id])?;
                    return Ok(Joined::WrongCode);
                }
                let guests: i64 = tx.query_row(sql::GUEST_COUNT.text(), [id], |row| row.get(0))?;
                if guests >= MAX_GUESTS {
                    return Ok(Joined::Full);
                }
                let guest = tx.query_row(
                    sql::PUT_GUEST.text(),
                    params![id, name, token_hash, now_ms],
                    |row| row.get(0),
                )?;
                Ok(Joined::Guest(Guest { id: guest, name }))
            })
            .await
    }

    /// The guest of link `id` known by `token_hash`, or `None`.
    pub async fn guest(&self, id: i64, token_hash: &str) -> Result<Option<Guest>, StoreError> {
        let token_hash = token_hash.to_owned();
        self.db
            .read("compat.guest", move |conn| {
                Ok(conn
                    .query_row(
                        sql::GUEST.text(),
                        params![id, token_hash],
                        sql::GuestColumns::read,
                    )
                    .optional()?
                    .map(|row| Guest {
                        id: row.id,
                        name: row.name,
                    }))
            })
            .await
    }

    /// Guest link `id`'s guests, first joined first.
    pub async fn guests(&self, id: i64) -> Result<Vec<Guest>, StoreError> {
        self.db
            .read("compat.guests", move |conn| {
                let rows = conn
                    .prepare(sql::GUESTS.text())?
                    .query_map([id], sql::GuestColumns::read)?
                    .map(|row| {
                        row.map(|row| Guest {
                            id: row.id,
                            name: row.name,
                        })
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// Take guest `guest_id` off link `id`, if they are on it.
    pub async fn remove_guest(&self, id: i64, guest_id: i64) -> Result<(), StoreError> {
        self.db
            .write("compat.guest.remove", move |tx| {
                tx.execute(sql::DELETE_GUEST.text(), [id, guest_id])?;
                Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passcode_is_six_digits() {
        for _ in 0..50 {
            let code = new_passcode().expect("random source");
            assert_eq!(code.len(), 6, "{code}");
            assert!(code.bytes().all(|byte| byte.is_ascii_digit()), "{code}");
        }
    }
}
