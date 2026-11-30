//! Each person's playlist folders and where they filed their playlists, in
//! `catalog_playlist_folders` and `catalog_playlist_placements`.
//!
//! Every call names the person, and every write touches only their rows:
//! a folder id or a playlist they may not read is missing to them. A
//! placement never changes the playlist itself.

use rusqlite::{OptionalExtension as _, Transaction, params};

use super::super::db::{CollectionsDb, StoreError};
use super::super::models::{PlaylistFolder, PlaylistFoldersResponse, PlaylistPlacement};
use super::super::sql;

/// How a folder write went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderWrite<T> {
    /// Done.
    Done(T),
    /// A folder or playlist named is not theirs to use.
    Missing,
    /// The move would put a folder inside itself.
    Cycle,
}

/// A folder change: each field given changes.
#[derive(Debug, Clone, Default)]
pub struct FolderChange {
    /// New name.
    pub name: Option<String>,
    /// New parent: `Some(None)` moves it to the top.
    pub parent: Option<Option<String>>,
    /// New place among its parent's items.
    pub sort_order: Option<i64>,
}

/// The folder store.
#[derive(Clone, Debug)]
pub struct FolderStore {
    db: CollectionsDb,
}

/// Whether `folder` is the user's; the top always is.
fn own_folder(tx: &Transaction, user_id: &str, folder: Option<&str>) -> rusqlite::Result<bool> {
    match folder {
        None => Ok(true),
        Some(folder) => tx.query_row(sql::OWN_FOLDER.text(), params![user_id, folder], |row| {
            row.get(0)
        }),
    }
}

/// One past the highest place in `folder`, for an item added at its end.
fn next_place(tx: &Transaction, user_id: &str, folder: Option<&str>) -> rusqlite::Result<i64> {
    tx.query_row(
        sql::NEXT_SORT_ORDER.text(),
        params![user_id, folder],
        |row| row.get(0),
    )
}

impl FolderStore {
    /// Store over the collections database.
    pub fn new(db: CollectionsDb) -> Self {
        Self { db }
    }

    /// The user's folders and placements.
    pub async fn organization(&self, user_id: &str) -> Result<PlaylistFoldersResponse, StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .read("playlist_folders.organization", move |conn| {
                // One snapshot, so no placement names a folder the list lacks.
                let folders = conn
                    .prepare(sql::FOLDERS.text())?
                    .query_map(params![user_id], |row| {
                        let row = sql::FolderColumns::read(row)?;
                        Ok(PlaylistFolder {
                            id: row.id,
                            name: row.name,
                            parent_id: row.parent_id,
                            sort_order: row.sort_order,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let placements = conn
                    .prepare(sql::PLACEMENTS.text())?
                    .query_map(params![user_id], |row| {
                        let row = sql::PlacementColumns::read(row)?;
                        Ok(PlaylistPlacement {
                            playlist_id: row.playlist_id,
                            folder_id: row.folder_id,
                            sort_order: row.sort_order,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(PlaylistFoldersResponse {
                    folders,
                    placements,
                })
            })
            .await
    }

    /// Make a folder named `name` in `parent` (the top when none), at
    /// `sort_order` or after the parent's items. Answers its id.
    pub async fn create(
        &self,
        user_id: &str,
        name: String,
        parent: Option<String>,
        sort_order: Option<i64>,
    ) -> Result<FolderWrite<String>, StoreError> {
        let user_id = user_id.to_owned();
        let id = uuid::Uuid::new_v4().to_string();
        let now = self.db.now_ms();
        self.db
            .write("playlist_folders.create", move |tx| {
                if !own_folder(tx, &user_id, parent.as_deref())? {
                    return Ok(FolderWrite::Missing);
                }
                let place = match sort_order {
                    Some(place) => place,
                    None => next_place(tx, &user_id, parent.as_deref())?,
                };
                tx.execute(
                    sql::INSERT_FOLDER.text(),
                    params![id, user_id, parent, name, place, now],
                )?;
                Ok(FolderWrite::Done(id))
            })
            .await
    }

    /// Change the user's folder `folder_id` as `change` says, in one write.
    pub async fn update(
        &self,
        user_id: &str,
        folder_id: &str,
        change: FolderChange,
    ) -> Result<FolderWrite<()>, StoreError> {
        let (user_id, folder_id) = (user_id.to_owned(), folder_id.to_owned());
        self.db
            .write("playlist_folders.update", move |tx| {
                if !own_folder(tx, &user_id, Some(&folder_id))? {
                    return Ok(FolderWrite::Missing);
                }
                if let Some(parent) = &change.parent {
                    if !own_folder(tx, &user_id, parent.as_deref())? {
                        return Ok(FolderWrite::Missing);
                    }
                    if let Some(parent) = parent {
                        let inside: bool = tx.query_row(
                            sql::FOLDER_HOLDS.text(),
                            params![folder_id, parent],
                            |row| row.get(0),
                        )?;
                        if inside {
                            return Ok(FolderWrite::Cycle);
                        }
                    }
                    tx.execute(sql::MOVE_FOLDER.text(), params![user_id, folder_id, parent])?;
                }
                if let Some(name) = &change.name {
                    tx.execute(sql::RENAME_FOLDER.text(), params![user_id, folder_id, name])?;
                }
                if let Some(place) = change.sort_order {
                    tx.execute(sql::SORT_FOLDER.text(), params![user_id, folder_id, place])?;
                }
                Ok(FolderWrite::Done(()))
            })
            .await
    }

    /// Delete the user's folder `folder_id`: its folders move up to its
    /// parent, and the playlists filed only there show at the top again.
    pub async fn delete(&self, user_id: &str, folder_id: &str) -> Result<bool, StoreError> {
        let (user_id, folder_id) = (user_id.to_owned(), folder_id.to_owned());
        self.db
            .write("playlist_folders.delete", move |tx| {
                tx.execute(sql::LIFT_CHILD_FOLDERS.text(), params![user_id, folder_id])?;
                Ok(tx.execute(sql::DELETE_FOLDER.text(), params![user_id, folder_id])? > 0)
            })
            .await
    }

    /// File playlist `playlist_id` in `folder` alone, at the folder's end,
    /// out of every other folder; the top (none) takes it out of all.
    pub async fn move_to(
        &self,
        user_id: &str,
        playlist_id: &str,
        folder: Option<String>,
    ) -> Result<FolderWrite<()>, StoreError> {
        let (user_id, playlist_id) = (user_id.to_owned(), playlist_id.to_owned());
        let now = self.db.now_ms();
        self.db
            .write("playlist_folders.move", move |tx| {
                if !readable_all(tx, &user_id, std::iter::once(&playlist_id))?
                    || !own_folder(tx, &user_id, folder.as_deref())?
                {
                    return Ok(FolderWrite::Missing);
                }
                let already: Option<i64> = tx
                    .query_row(
                        sql::OWN_PLACEMENT.text(),
                        params![user_id, playlist_id, folder],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten();
                let place = match already {
                    Some(place) => place,
                    None => next_place(tx, &user_id, folder.as_deref())?,
                };
                tx.execute(sql::UNPLACE_ALL.text(), params![user_id, playlist_id])?;
                if folder.is_some() {
                    tx.execute(
                        sql::PLACE.text(),
                        params![user_id, playlist_id, folder, place, now],
                    )?;
                }
                Ok(FolderWrite::Done(()))
            })
            .await
    }
}

/// Whether the user may read every playlist of `playlists`.
fn readable_all<'a>(
    tx: &Transaction,
    user_id: &str,
    mut playlists: impl Iterator<Item = &'a String>,
) -> rusqlite::Result<bool> {
    playlists.try_fold(true, |all, playlist_id| {
        Ok(all
            && tx.query_row(
                sql::READABLE_PLAYLIST.text(),
                params![user_id, playlist_id],
                |row| row.get::<_, bool>(0),
            )?)
    })
}
