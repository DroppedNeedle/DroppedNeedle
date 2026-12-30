//! Editable, stray, and visible scoped playlist store operations.

use std::collections::HashSet;

use rusqlite::{OptionalExtension, params};

use super::super::super::db::StoreError;
use super::super::super::models::PlaylistTrack;
use super::super::super::sql::{self, PlaylistExportRow};
use super::helpers::{
    count, cover_from_row, encode_sources, entry_order, fill_covers, fill_sync_attention,
    insert_entries, may_edit, one_playlist, playlist_from_row, rewrite_entries, touch_editable,
    track_from_row, write_order,
};
use super::models::{
    CoverImage, EditablePlaylists, EntryNames, Listed, NewEntry, PlaylistRow, StrayPlaylists,
    VisiblePlaylists, Written,
};
use crate::local::view::apps::hidden_tracks_on_conn;
use crate::local::view::playable::refuses_entries;
use crate::local::view::{LibraryView, places_in_order};

impl EditablePlaylists<'_> {
    /// Insert entries at `position` (clamped; None appends). Returns the
    /// new entry ids.
    pub async fn insert(
        &self,
        playlist_id: &str,
        position: Option<usize>,
        entries: Vec<NewEntry>,
    ) -> Result<Written<Vec<String>>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let (now, owner_only) = (self.store.db.now_ms(), self.owner_only);
        self.store
            .db
            .write("playlists.insert", move |tx| {
                let Some(is_owner) = may_edit(tx, &playlist_id, &user_id, owner_only)? else {
                    return Ok(Written::Missing);
                };
                if !is_owner && refuses_entries(tx, &user_id, &entries, now)? {
                    return Ok(Written::Refused);
                }
                tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
                let added = insert_entries(tx, &playlist_id, position, &entries, now)?;
                Ok(Written::Done(added))
            })
            .await
    }

    /// Rewrite the `served` entries (the ones an app was shown) as
    /// `entries`, in one transaction, keeping every other entry where it
    /// is and reusing a served entry of the same file (see
    /// [`merge_rewrite`]). A write that fails leaves the old entries.
    pub async fn rewrite_served(
        &self,
        playlist_id: &str,
        served: Vec<String>,
        entries: Vec<NewEntry>,
    ) -> Result<Written<()>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let (now, owner_only) = (self.store.db.now_ms(), self.owner_only);
        let served: HashSet<String> = served.into_iter().collect();
        self.store
            .db
            .write("playlists.rewrite_served", move |tx| {
                let Some(is_owner) = may_edit(tx, &playlist_id, &user_id, owner_only)? else {
                    return Ok(Written::Missing);
                };
                let adder = (!is_owner).then_some(user_id.as_str());
                if !rewrite_entries(tx, &playlist_id, &served, &entries, adder, now)? {
                    return Ok(Written::Refused);
                }
                tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
                Ok(Written::Done(()))
            })
            .await
    }

    /// Remove entries by id, skipping unknown ids. Returns how many went.
    pub async fn remove(
        &self,
        playlist_id: &str,
        entry_ids: &[String],
    ) -> Result<Written<usize>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let entry_ids = entry_ids.to_vec();
        let (now, owner_only) = (self.store.db.now_ms(), self.owner_only);
        self.store
            .db
            .write("playlists.remove", move |tx| {
                if !touch_editable(tx, &playlist_id, &user_id, owner_only, now)? {
                    return Ok(Written::Missing);
                }
                let mut removed = 0;
                {
                    let mut stmt = tx.prepare_cached(sql::REMOVE_ENTRY.text())?;
                    for id in &entry_ids {
                        removed += stmt.execute(params![playlist_id, id])?;
                    }
                }
                let order = entry_order(tx, &playlist_id)?;
                write_order(tx, &order)?;
                Ok(Written::Done(removed))
            })
            .await
    }

    /// Move one entry to `position`, clamped. Returns where it landed, or
    /// `Missing` when the playlist or entry is gone.
    pub async fn move_entry(
        &self,
        playlist_id: &str,
        entry_id: &str,
        position: usize,
    ) -> Result<Written<usize>, StoreError> {
        let (user_id, playlist_id, entry_id) = (
            self.user_id.to_owned(),
            playlist_id.to_owned(),
            entry_id.to_owned(),
        );
        let (now, owner_only) = (self.store.db.now_ms(), self.owner_only);
        self.store
            .db
            .write("playlists.move", move |tx| {
                if may_edit(tx, &playlist_id, &user_id, owner_only)?.is_none() {
                    return Ok(Written::Missing);
                }
                let mut order = entry_order(tx, &playlist_id)?;
                let Some(from) = order.iter().position(|id| *id == entry_id) else {
                    return Ok(Written::Missing);
                };
                let id = order.remove(from);
                let at = position.min(order.len());
                order.insert(at, id);
                write_order(tx, &order)?;
                tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
                Ok(Written::Done(at))
            })
            .await
    }

    /// Replace one entry's source fields.
    pub async fn update_sources(
        &self,
        playlist_id: &str,
        entry_id: &str,
        source_type: Option<String>,
        available_sources: Option<Vec<String>>,
    ) -> Result<Written<()>, StoreError> {
        let (user_id, playlist_id, entry_id) = (
            self.user_id.to_owned(),
            playlist_id.to_owned(),
            entry_id.to_owned(),
        );
        let (now, owner_only) = (self.store.db.now_ms(), self.owner_only);
        self.store
            .db
            .write("playlists.update_sources", move |tx| {
                if may_edit(tx, &playlist_id, &user_id, owner_only)?.is_none() {
                    return Ok(Written::Missing);
                }
                let exists = tx
                    .query_row(
                        sql::ENTRY_EXISTS.text(),
                        params![playlist_id, entry_id],
                        |_| Ok(()),
                    )
                    .optional()?;
                if exists.is_none() {
                    return Ok(Written::Missing);
                }
                if let Some(source_type) = &source_type {
                    tx.execute(
                        sql::SET_SOURCE_TYPE.text(),
                        params![source_type, entry_id, playlist_id],
                    )?;
                }
                if let Some(sources) = &available_sources {
                    tx.execute(
                        sql::SET_AVAILABLE_SOURCES.text(),
                        params![encode_sources(Some(sources)), entry_id, playlist_id],
                    )?;
                }
                tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
                Ok(Written::Done(()))
            })
            .await
    }
}

impl StrayPlaylists<'_> {
    /// Delete a playlist with no owner, with its entries and cover. A
    /// playlist that has an owner is `Missing` and stays.
    pub async fn delete(&self, playlist_id: &str) -> Result<Written<()>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.store
            .db
            .write("playlists.delete_stray", move |tx| {
                let changed = tx.execute(sql::DELETE_STRAY.text(), params![playlist_id])?;
                Ok(if changed == 0 {
                    Written::Missing
                } else {
                    Written::Done(())
                })
            })
            .await
    }
}

impl VisiblePlaylists<'_> {
    /// Stop sharing playlist `playlist_id` with the user; false when it
    /// was not shared with them.
    pub async fn leave(&self, playlist_id: &str) -> Result<bool, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .write("playlists.leave", move |tx| {
                Ok(tx.execute(sql::LEAVE.text(), params![playlist_id, user_id])? > 0)
            })
            .await
    }

    /// Every playlist in name order: the readable ones with aggregates and
    /// cover tiles, other users' private ones as existence only. A private
    /// playlist with no owner is listed only when `with_private_strays`.
    pub async fn list(&self, with_private_strays: bool) -> Result<Vec<Listed>, StoreError> {
        self.list_with_sync(with_private_strays, false, false).await
    }

    /// [`Self::list`], also populating owner-only sync attention in one
    /// batched read within the same WAL snapshot.
    pub async fn list_with_sync(
        &self,
        with_private_strays: bool,
        spotify_off: bool,
        listenbrainz_off: bool,
    ) -> Result<Vec<Listed>, StoreError> {
        let user_id = self.user_id.to_owned();
        self.store
            .db
            .read("playlists.list", move |conn| {
                // One WAL snapshot: list rows, cover tiles, and owner sync attention agree.
                let mut stmt = conn.prepare_cached(sql::LIST_ALL.text())?;
                let mut listed = stmt
                    .query_map(params![user_id, with_private_strays], |row| {
                        if row.get::<_, i64>(20)? != 0 {
                            Ok(Listed::Readable(playlist_from_row(row)?))
                        } else {
                            Ok(Listed::Hidden {
                                id: row.get(0)?,
                                owner_id: row.get(2)?,
                                track_count: count(row.get(9)?),
                                owner_name: row.get(15)?,
                            })
                        }
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                fill_covers(
                    conn,
                    &user_id,
                    listed.iter_mut().filter_map(|item| match item {
                        Listed::Readable(row) => Some(row),
                        Listed::Hidden { .. } => None,
                    }),
                )?;
                fill_sync_attention(
                    conn,
                    &user_id,
                    spotify_off,
                    listenbrainz_off,
                    listed.iter_mut().filter_map(|item| match item {
                        Listed::Readable(row) => Some(row),
                        Listed::Hidden { .. } => None,
                    }),
                )?;
                Ok(listed)
            })
            .await
    }

    /// The playlists the caller may read, name order, with aggregates and
    /// cover tiles.
    pub async fn readable(&self) -> Result<Vec<PlaylistRow>, StoreError> {
        let user_id = self.user_id.to_owned();
        self.store
            .db
            .read("playlists.readable", move |conn| {
                let mut stmt = conn.prepare_cached(sql::LIST_READABLE.text())?;
                let mut rows = stmt
                    .query_map(params![user_id], playlist_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                fill_covers(conn, &user_id, rows.iter_mut())?;
                Ok(rows)
            })
            .await
    }

    /// One playlist the caller may read, with aggregates, or None.
    pub async fn get(&self, playlist_id: &str) -> Result<Option<PlaylistRow>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.get", move |conn| {
                one_playlist(conn, sql::GET_READABLE, &user_id, &playlist_id)
            })
            .await
    }

    /// Whether the caller owns a playlist they may read; None when they
    /// may not read it or it is gone.
    pub async fn is_owner(&self, playlist_id: &str) -> Result<Option<bool>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.is_owner", move |conn| {
                Ok(conn
                    .query_row(
                        sql::READABLE_OWNER.text(),
                        params![user_id, playlist_id],
                        |row| Ok(row.get::<_, i64>(0)? != 0),
                    )
                    .optional()?)
            })
            .await
    }

    /// Whether the user may change the songs of a playlist they may read;
    /// None when they may not read it.
    pub async fn may_edit(&self, playlist_id: &str) -> Result<Option<bool>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.may_edit", move |conn| {
                Ok(conn
                    .query_row(
                        sql::READABLE_EDITOR.text(),
                        params![user_id, playlist_id],
                        |row| Ok(row.get::<_, i64>(0)? != 0),
                    )
                    .optional()?)
            })
            .await
    }

    /// Entries of a playlist the caller may read, in position order; none
    /// when they may not read it.
    pub async fn tracks(&self, playlist_id: &str) -> Result<Vec<PlaylistTrack>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.tracks", move |conn| {
                Ok(conn
                    .prepare_cached(sql::TRACKS_READABLE.text())?
                    .query_map(params![user_id, playlist_id], track_from_row)?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// [`Self::tracks`], each placed in `view`'s library, worked out in the
    /// same read: one look at the person's head, and where it narrows, one
    /// statement over the entries' distinct albums.
    pub async fn tracks_placed(
        &self,
        view: &LibraryView,
        playlist_id: &str,
    ) -> Result<Vec<PlaylistTrack>, StoreError> {
        let (user_id, playlist_id, view) = (
            self.user_id.to_owned(),
            playlist_id.to_owned(),
            view.clone(),
        );
        self.store
            .db
            .read("playlists.tracks", move |conn| {
                let mut tracks: Vec<PlaylistTrack> = conn
                    .prepare_cached(sql::TRACKS_READABLE.text())?
                    .query_map(params![user_id, playlist_id], track_from_row)?
                    .collect::<rusqlite::Result<_>>()?;
                let albums: Vec<Option<&str>> = tracks
                    .iter()
                    .map(|track| track.local_album_id.as_deref())
                    .collect();
                let places = places_in_order(conn, &view, &albums)?;
                let files: Vec<String> = tracks
                    .iter()
                    .filter_map(|track| track.library_file_id.clone())
                    .collect();
                let hidden = hidden_tracks_on_conn(conn, &view, &files)?;
                for (track, place) in tracks.iter_mut().zip(places) {
                    let own = track
                        .library_file_id
                        .as_ref()
                        .and_then(|id| hidden.get(id).copied());
                    track.place = Some(own.unwrap_or(place));
                }
                Ok(tracks)
            })
            .await
    }

    /// Entries of a playlist the caller may read, in position order, each
    /// with its live local file's album artist and root-relative path.
    pub(crate) async fn export_entries(
        &self,
        playlist_id: &str,
    ) -> Result<Vec<PlaylistExportRow>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.export_entries", move |conn| {
                Ok(conn
                    .prepare_cached(sql::EXPORT_ENTRIES.text())?
                    .query_map(params![user_id, playlist_id], PlaylistExportRow::read)?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Uploaded cover bytes of a playlist the caller may read, or None.
    pub async fn cover(&self, playlist_id: &str) -> Result<Option<CoverImage>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.cover", move |conn| {
                Ok(conn
                    .query_row(
                        sql::COVER_READABLE.text(),
                        params![user_id, playlist_id],
                        cover_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    /// For each asked track, by its index, the ids of the playlists the
    /// caller may read holding an entry with exactly its names, in id
    /// order, and the playlists the caller may change holding another copy
    /// of its recording (`copies[i]` is track i's library file, else the
    /// recording it names). One read, so the two answers agree.
    pub(crate) async fn holding(
        &self,
        tracks: &[EntryNames<'_>],
        copies: &[(Option<&str>, Option<String>)],
    ) -> Result<(Vec<(usize, String)>, Vec<sql::HeldCopyRow>), StoreError> {
        if tracks.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let asked = serde_json::Value::from(
            tracks
                .iter()
                .map(|track| {
                    serde_json::json!([track.track_name, track.artist_name, track.album_name])
                })
                .collect::<Vec<_>>(),
        )
        .to_string();
        let copies = serde_json::Value::from(
            copies
                .iter()
                .map(|(file, recording)| serde_json::json!([file, recording]))
                .collect::<Vec<_>>(),
        )
        .to_string();
        let user_id = self.user_id.to_owned();
        self.store
            .db
            .read("playlists.holding", move |conn| {
                let exact = conn
                    .prepare_cached(sql::MEMBERSHIP.text())?
                    .query_map(params![user_id, asked], |row| {
                        Ok((count(row.get(0)?), row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let held = conn
                    .prepare_cached(sql::HELD_COPIES.text())?
                    .query_map(params![user_id, copies], sql::HeldCopyRow::read)?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((exact, held))
            })
            .await
    }
}
