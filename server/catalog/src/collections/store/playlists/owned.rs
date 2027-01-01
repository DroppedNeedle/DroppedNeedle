//! Owner-scoped playlist store reads, mutations, source sync, and cover operations.

use std::collections::HashSet;

use rusqlite::{OptionalExtension, Transaction, params};

use super::super::super::db::StoreError;
use super::super::super::identify_job::{IDENTIFY, IdentifyJob, identify_key};
use super::super::super::models::{PlaylistMember, PlaylistTrack};
use super::super::super::sql;
use super::super::listed::hold_listed_albums;
use super::helpers::{
    cover_from_row, epoch, insert_entries, insert_playlist, insert_source_entries,
    insert_source_song, library_copy_by_recording, library_copy_candidates, library_links,
    one_playlist, owns, place_entries, replace_from_source_on, rewrite_entries, seed_source_songs,
    touch, track_from_row,
};
use super::models::{
    CoverImage, EditablePlaylists, NewEntry, OwnedPlaylists, PlaylistRow, SPOTIFY_LIKED_SOURCE_REF,
    SavedPlaylist, SourceAlbum, SourceEntry, SourcePlace, SourceTaken, Written,
};
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::jobs::queue::JobQueue;

impl OwnedPlaylists<'_> {
    /// Song writes on the user's own playlists only, for work done for
    /// them with no request: a playlist shared with them to edit is not
    /// theirs to rebuild.
    pub fn songs(&self) -> EditablePlaylists<'_> {
        EditablePlaylists {
            store: self.store,
            user_id: self.user_id,
            owner_only: true,
        }
    }

    /// One of the user's playlists with aggregates, or None.
    pub async fn get(&self, playlist_id: &str) -> Result<Option<PlaylistRow>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.get_owned", move |conn| {
                one_playlist(conn, sql::GET_OWNED, &user_id, &playlist_id)
            })
            .await
    }

    /// Entries of one of the user's playlists, in position order; none
    /// when it is not theirs.
    pub async fn tracks(&self, playlist_id: &str) -> Result<Vec<PlaylistTrack>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.tracks_owned", move |conn| {
                Ok(conn
                    .prepare_cached(sql::TRACKS_OWNED.text())?
                    .query_map(params![user_id, playlist_id], track_from_row)?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Uploaded cover bytes of one of the user's playlists, or None.
    pub async fn cover(&self, playlist_id: &str) -> Result<Option<CoverImage>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.cover_owned", move |conn| {
                Ok(conn
                    .query_row(
                        sql::COVER_OWNED.text(),
                        params![user_id, playlist_id],
                        cover_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    /// The playlist the user imported from one source, or None.
    pub async fn find_by_source(&self, source_ref: &str) -> Result<Option<String>, StoreError> {
        let (user_id, source_ref) = (self.user_id.to_owned(), source_ref.to_owned());
        self.store
            .db
            .read("playlists.find_by_source", move |conn| {
                Ok(conn
                    .query_row(
                        sql::FIND_BY_SOURCE.text(),
                        params![user_id, source_ref],
                        |row| row.get(0),
                    )
                    .optional()?)
            })
            .await
    }

    /// Create a playlist; returns its id. A duplicate import provenance for
    /// the same owner reports `None`.
    pub async fn create(
        &self,
        name: &str,
        source_ref: Option<&str>,
    ) -> Result<Option<String>, StoreError> {
        let id = uuid::Uuid::new_v4().to_string();
        let (owner_id, name, source_ref) = (
            self.user_id.to_owned(),
            name.to_owned(),
            source_ref.map(str::to_owned),
        );
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.create", move |tx| {
                if let Some(source_ref) = &source_ref {
                    let taken: Option<String> = tx
                        .query_row(
                            sql::FIND_BY_SOURCE.text(),
                            params![owner_id, source_ref],
                            |row| row.get(0),
                        )
                        .optional()?;
                    if taken.is_some() {
                        return Ok(None);
                    }
                }
                insert_playlist(tx, &id, &name, now, source_ref.as_deref(), &owner_id)?;
                Ok(Some(id))
            })
            .await
    }

    /// Create a playlist holding `entries`, in order, in one transaction:
    /// a write that fails leaves nothing behind. Returns its id and when it
    /// was made, epoch seconds.
    pub async fn create_with(
        &self,
        name: &str,
        entries: Vec<NewEntry>,
    ) -> Result<(String, u64), StoreError> {
        let id = uuid::Uuid::new_v4().to_string();
        let (owner_id, name) = (self.user_id.to_owned(), name.to_owned());
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.create_with", move |tx| {
                insert_playlist(tx, &id, &name, now, None, &owner_id)?;
                insert_entries(tx, &id, None, &entries, now)?;
                Ok((id, epoch(now / 1000)))
            })
            .await
    }

    /// Create or refresh a playlist imported from `source_ref` with `entries`
    /// in one transaction. When a playlist for `(user_id, source_ref)` already
    /// exists, its entries are replaced in place while keeping its id, custom
    /// name, folder placement, sharing, and cover; otherwise a new playlist is
    /// inserted with `entries` atomically so a failed write leaves nothing
    /// behind. Each song is kept as taken under its recording, the source's
    /// id for it, so a sync never adds back one removed by hand. Returns the
    /// playlist's id.
    pub async fn upsert_from_source(
        &self,
        name: &str,
        source_ref: &str,
        entries: Vec<NewEntry>,
    ) -> Result<String, StoreError> {
        let new_id = uuid::Uuid::new_v4().to_string();
        let (owner_id, name, source_ref) = (
            self.user_id.to_owned(),
            name.to_owned(),
            source_ref.to_owned(),
        );
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.upsert_from_source", move |tx| {
                let existing: Option<String> = tx
                    .query_row(
                        sql::FIND_BY_SOURCE.text(),
                        params![owner_id, source_ref],
                        |row| row.get(0),
                    )
                    .optional()?;
                let id = if let Some(id) = existing {
                    touch(tx, &id, &owner_id, now)?;
                    tx.execute(sql::CLEAR_SOURCE_SONGS.text(), params![id])?;
                    tx.execute(sql::CLEAR_ENTRIES.text(), params![id])?;
                    id
                } else {
                    insert_playlist(tx, &new_id, &name, now, Some(&source_ref), &owner_id)?;
                    new_id
                };
                let added = place_entries(tx, &id, None, &entries, now)?;
                for (entry, entry_id) in entries.iter().zip(&added) {
                    if let Some(song_id) = &entry.recording_mbid {
                        let song = SourceEntry {
                            song_id: song_id.clone(),
                            album: SourceAlbum {
                                title: entry.album_name.clone(),
                                ..SourceAlbum::default()
                            },
                            entry: entry.clone(),
                            album_pick: None,
                        };
                        insert_source_song(tx, &id, &song, entry_id, now)?;
                    }
                }
                hold_listed_albums(tx, &id, &added, now)?;
                Ok(id)
            })
            .await
    }

    /// [`Self::create_with`] for an import that kept songs naming an album:
    /// the same write queues the job on `queue` that finds those albums.
    pub async fn create_identifying(
        &self,
        name: &str,
        entries: Vec<NewEntry>,
        queue: &JobQueue,
    ) -> Result<(String, u64), StoreError> {
        let id = uuid::Uuid::new_v4().to_string();
        let (owner_id, name) = (self.user_id.to_owned(), name.to_owned());
        let now = self.store.db.now_ms();
        let queue = queue.clone();
        self.store
            .db
            .write_queueing("playlists.create_identifying", move |tx| {
                insert_playlist(tx, &id, &name, now, None, &owner_id)?;
                insert_entries(tx, &id, None, &entries, now)?;
                let job = IdentifyJob {
                    playlist_id: id.clone(),
                };
                queue.enqueue(tx, IDENTIFY, &identify_key(&id), &job)?;
                Ok((id, epoch(now / 1000)))
            })
            .await
    }

    /// Rename a playlist.
    pub async fn rename(&self, playlist_id: &str, name: &str) -> Result<Written<()>, StoreError> {
        let (user_id, playlist_id, name) = (
            self.user_id.to_owned(),
            playlist_id.to_owned(),
            name.to_owned(),
        );
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.rename", move |tx| {
                let changed =
                    tx.execute(sql::RENAME.text(), params![name, playlist_id, user_id])?;
                if changed == 0 {
                    return Ok(Written::Missing);
                }
                touch(tx, &playlist_id, &user_id, now)?;
                Ok(Written::Done(()))
            })
            .await
    }

    /// Flip visibility.
    pub async fn set_public(
        &self,
        playlist_id: &str,
        public: bool,
    ) -> Result<Written<()>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.set_public", move |tx| {
                let changed = tx.execute(
                    sql::SET_PUBLIC.text(),
                    params![i64::from(public), playlist_id, user_id],
                )?;
                if changed == 0 {
                    return Ok(Written::Missing);
                }
                touch(tx, &playlist_id, &user_id, now)?;
                Ok(Written::Done(()))
            })
            .await
    }

    /// Delete a playlist with its entries and cover.
    pub async fn delete(&self, playlist_id: &str) -> Result<Written<()>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .write("playlists.delete", move |tx| {
                let changed =
                    tx.execute(sql::DELETE_PLAYLIST.text(), params![playlist_id, user_id])?;
                Ok(if changed == 0 {
                    Written::Missing
                } else {
                    Written::Done(())
                })
            })
            .await
    }

    /// The people one of the user's playlists is shared with, first
    /// shared first; none when it is not theirs.
    pub async fn members(&self, playlist_id: &str) -> Result<Vec<PlaylistMember>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        self.store
            .db
            .read("playlists.members", move |conn| {
                Ok(conn
                    .prepare_cached(sql::MEMBERS.text())?
                    .query_map(params![user_id, playlist_id], |row| {
                        let member = sql::MemberColumns::read(row)?;
                        Ok(PlaylistMember {
                            user_id: member.user_id,
                            display_name: member.display_name,
                            can_edit: member.can_edit,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Share the playlist with exactly `members`, each `(user id, may
    /// edit)`, keeping when each person was first shared it. False, and
    /// nothing changes, when an id names no user.
    pub async fn set_members(
        &self,
        playlist_id: &str,
        members: Vec<(String, bool)>,
    ) -> Result<Written<bool>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.set_members", move |tx| {
                if !owns(tx, &playlist_id, &user_id)? {
                    return Ok(Written::Missing);
                }
                let ids: Vec<&String> = members.iter().map(|(id, _)| id).collect();
                let listed = serde_json::to_string(&ids)
                    .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
                let known: usize = tx.query_row(
                    sql::KNOWN_USERS.text(),
                    params![listed, playlist_id],
                    |row| row.get(0),
                )?;
                if known != members.len() {
                    return Ok(Written::Done(false));
                }
                tx.execute(sql::DROP_MEMBERS.text(), params![playlist_id, listed])?;
                for (member, can_edit) in &members {
                    tx.execute(
                        sql::ADD_MEMBER.text(),
                        params![playlist_id, member, now, can_edit],
                    )?;
                }
                Ok(Written::Done(true))
            })
            .await
    }

    /// [`EditablePlaylists::rewrite_served`] on one of the user's own
    /// playlists and, when `name` is given, a rename, in one transaction.
    /// Returns the playlist as the write left it.
    pub async fn rewrite_served_named(
        &self,
        playlist_id: &str,
        name: Option<&str>,
        served: Vec<String>,
        entries: Vec<NewEntry>,
    ) -> Result<Written<SavedPlaylist>, StoreError> {
        let (user_id, playlist_id, name) = (
            self.user_id.to_owned(),
            playlist_id.to_owned(),
            name.map(str::to_owned),
        );
        let now = self.store.db.now_ms();
        let served: HashSet<String> = served.into_iter().collect();
        self.store
            .db
            .write("playlists.rewrite_served", move |tx| {
                if !touch(tx, &playlist_id, &user_id, now)? {
                    return Ok(Written::Missing);
                }
                if let Some(name) = &name {
                    tx.execute(sql::RENAME.text(), params![name, playlist_id, user_id])?;
                }
                rewrite_entries(tx, &playlist_id, &served, &entries, None, now)?;
                let (name, is_public, created_at) =
                    tx.query_row(sql::SAVED.text(), params![playlist_id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)? != 0,
                            epoch(row.get(2)?),
                        ))
                    })?;
                Ok(Written::Done(SavedPlaylist {
                    id: playlist_id,
                    name,
                    is_public,
                    created_at,
                    updated_at: epoch(now / 1000),
                }))
            })
            .await
    }

    /// Replace every entry with the songs an import took from the
    /// playlist's source, in order, and keep which source song each entry
    /// is, in one transaction: a write that fails leaves the old entries
    /// and songs in place.
    pub async fn replace_from_source(
        &self,
        playlist_id: &str,
        songs: Vec<SourceEntry>,
    ) -> Result<Written<()>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.replace_from_source", move |tx| {
                replace_from_source_on(tx, &user_id, &playlist_id, &songs, now)
            })
            .await
    }

    /// Replace every entry with `songs` unless `unless` reports on the same
    /// `Lane::Foreground` write transaction that another owner took over
    /// (for example, live sync was enabled while the import fetched).
    /// Checks playlist ownership (`owns`, covering non-owner, missing, and
    /// app-kept playlists) first and returns `Ok(Some(Written::Missing))`
    /// without invoking `unless` when the caller does not own it.
    /// Returns `Ok(None)` when `unless` returned `true`, committing whatever
    /// `unless` wrote while leaving playlist rows untouched.
    pub async fn replace_from_source_unless<F, E>(
        &self,
        playlist_id: &str,
        songs: Vec<SourceEntry>,
        unless: F,
    ) -> Result<Option<Written<()>>, E>
    where
        F: FnOnce(&Transaction, i64) -> Result<bool, E> + Send + 'static,
        E: From<DbError> + std::fmt::Display + Send + 'static,
    {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let now = self.store.db.now_ms();
        self.store
            .db
            .database()
            .write(
                Lane::Foreground,
                "playlists.replace_from_source",
                move |tx| {
                    if !owns(tx, &playlist_id, &user_id).map_err(DbError::from)? {
                        return Ok(Some(Written::Missing));
                    }
                    if unless(tx, now)? {
                        return Ok(None);
                    }
                    replace_from_source_on(tx, &user_id, &playlist_id, &songs, now)
                        .map(Some)
                        .map_err(E::from)
                },
            )
            .await
    }

    /// Add the songs of the playlist's source it has not taken before, at
    /// `place`, and keep that it took them, in one transaction. A song
    /// taken before is skipped, whether or not its entry is still there, so
    /// a repeated write adds nothing and a song removed by hand is never
    /// added back. A playlist that has taken no song yet (one imported
    /// before its songs were kept) first pairs its entries with the songs
    /// they already are ([`seed_source_songs`]). An entry written before
    /// entries kept ISRCs takes its song's ISRC, when pairing or on a later
    /// read, and a song that gains one is looked for again at the next
    /// pass. The source gives each song once.
    pub async fn append_from_source(
        &self,
        playlist_id: &str,
        songs: Vec<SourceEntry>,
        place: SourcePlace,
    ) -> Result<Written<SourceTaken>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.append_from_source", move |tx| {
                if !owns(tx, &playlist_id, &user_id)? {
                    return Ok(Written::Missing);
                }
                let any: bool =
                    tx.query_row(sql::HAS_SOURCE_SONGS.text(), params![playlist_id], |row| {
                        row.get(0)
                    })?;
                let (candidates, seeded) = if any {
                    (songs.iter().collect(), 0)
                } else {
                    seed_source_songs(tx, &playlist_id, &songs, now)?
                };
                let mut new = Vec::with_capacity(candidates.len());
                {
                    let mut song_seen = tx.prepare_cached(sql::SOURCE_SONG_SEEN.text())?;
                    let mut fill_isrc = tx.prepare_cached(sql::FILL_SOURCE_ISRC.text())?;
                    let mut look_now = tx.prepare_cached(sql::LOOK_NOW.text())?;
                    for song in candidates {
                        let seen = song_seen
                            .query_row(params![playlist_id, song.song_id], |_| Ok(()))
                            .optional()?;
                        if seen.is_none() {
                            new.push(song);
                        } else if fill_isrc.execute(params![
                            playlist_id,
                            song.song_id,
                            song.entry.isrc
                        ])? > 0
                        {
                            // A song taken before its ISRC was kept: look for
                            // its album again now that it can be proven.
                            look_now.execute(params![playlist_id, song.song_id])?;
                        }
                    }
                }
                if new.is_empty() {
                    return Ok(Written::Done(SourceTaken {
                        added: Vec::new(),
                        seeded,
                    }));
                }
                let position = match place {
                    SourcePlace::End => None,
                    SourcePlace::Top => Some(0),
                };
                let added = insert_source_entries(tx, &playlist_id, position, &new, now)?;
                touch(tx, &playlist_id, &user_id, now)?;
                Ok(Written::Done(SourceTaken { added, seeded }))
            })
            .await
    }

    /// Point each entry with no library file and no source it lists (none
    /// yet, or one saved without any, as a YouTube radio song is) at the
    /// library's copy. An entry whose album the library owns links to a
    /// track there (see [`library_links`]); when the album is held twice,
    /// the copy a lookup by its group opens comes first. An entry the album
    /// pass did not link whose exact recording the library holds on another
    /// album links to that holder, picked first by album age then by track
    /// id (see [`library_copy_by_recording`]). Group links win. A song of
    /// the user's Spotify Liked Songs becomes their favorite as it links,
    /// once: one they unfavorite later stays so. Answers how
    /// many entries that linked; none when the playlist is not the user's.
    /// Opening a playlist runs this, and so does an import once its rows
    /// are written (an importer that stores rows with no source should
    /// too), so music apps list the songs before anyone opens the page.
    /// The links are worked out on a read; the writer is taken only when
    /// there is something to link, and each link checks again that the
    /// entry is still unlinked, the track is indexed and the playlist is the
    /// user's.
    pub async fn link_library_copies(&self, playlist_id: &str) -> Result<usize, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let links = {
            let (user_id, playlist_id) = (user_id.clone(), playlist_id.clone());
            self.store
                .db
                .read("playlists.library_copy_candidates", move |conn| {
                    let candidates = library_copy_candidates(conn, &user_id, &playlist_id)?;
                    let mut links = library_links(&candidates);
                    // One snapshot, because the two reads must agree: the
                    // group links win, so the recording pass only adds
                    // entries the group pass did not link.
                    let covered: HashSet<String> =
                        links.iter().map(|(entry, _)| entry.clone()).collect();
                    links.extend(
                        library_copy_by_recording(conn, &user_id, &playlist_id)?
                            .into_iter()
                            .filter(|(entry, _)| !covered.contains(entry)),
                    );
                    Ok(links)
                })
                .await?
        };
        if links.is_empty() {
            return Ok(0);
        }
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.link_library_copies", move |tx| {
                let mut linked = Vec::new();
                let mut linked_tracks = Vec::new();
                {
                    let mut link = tx.prepare_cached(sql::LINK_LIBRARY_COPY.text())?;
                    for (entry_id, track_id) in links {
                        if link.execute(params![user_id, playlist_id, entry_id, track_id])? > 0 {
                            linked.push(entry_id);
                            linked_tracks.push(track_id);
                        }
                    }
                }
                if !linked.is_empty() {
                    touch(tx, &playlist_id, &user_id, now)?;
                    hold_listed_albums(tx, &playlist_id, &linked, now)?;
                    let source_ref = tx
                        .query_row(
                            sql::PLAYLIST_SOURCE.text(),
                            params![playlist_id],
                            sql::PlaylistSource::read,
                        )
                        .optional()?
                        .and_then(|row| row.source_ref);
                    if source_ref.as_deref() == Some(SPOTIFY_LIKED_SOURCE_REF)
                        && !linked_tracks.is_empty()
                    {
                        let tracks_json =
                            serde_json::to_string(&linked_tracks).map_err(|error| {
                                rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                            })?;
                        tx.execute(
                            sql::FAVORITE_TRACKS.text(),
                            params![user_id, now, tracks_json],
                        )?;
                    }
                }
                Ok(linked.len())
            })
            .await
    }

    /// Store or replace the uploaded cover.
    pub async fn set_cover(
        &self,
        playlist_id: &str,
        cover: CoverImage,
    ) -> Result<Written<()>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.set_cover", move |tx| {
                if !touch(tx, &playlist_id, &user_id, now)? {
                    return Ok(Written::Missing);
                }
                tx.execute(
                    sql::UPSERT_COVER.text(),
                    params![playlist_id, cover.content_type, cover.bytes, now],
                )?;
                Ok(Written::Done(()))
            })
            .await
    }

    /// Delete the uploaded cover. `Missing` when there was none.
    pub async fn remove_cover(&self, playlist_id: &str) -> Result<Written<()>, StoreError> {
        let (user_id, playlist_id) = (self.user_id.to_owned(), playlist_id.to_owned());
        let now = self.store.db.now_ms();
        self.store
            .db
            .write("playlists.remove_cover", move |tx| {
                if !owns(tx, &playlist_id, &user_id)? {
                    return Ok(Written::Missing);
                }
                let changed = tx.execute(sql::DELETE_COVER.text(), params![playlist_id])?;
                if changed == 0 {
                    return Ok(Written::Missing);
                }
                touch(tx, &playlist_id, &user_id, now)?;
                Ok(Written::Done(()))
            })
            .await
    }
}
