//! Playlist store source-song, linking, and scoped-handle entrypoints.

use rusqlite::{OptionalExtension, params};

use super::super::super::db::{CollectionsDb, StoreError};
use super::super::super::models::{AlbumPick, FiledKind};
use super::super::super::sql;
use super::helpers::{owns, source_songs};
use super::models::{
    EditablePlaylists, EntrySourceAlbum, KeptEntry, ManualAlbumMatch, ManualAlbumOutcome,
    ManualAlbumWritten, MatchEntry, MatchScope, MovedSong, OpenSourceSong, OwnedPlaylists,
    PlaylistStore, SourceAlbum, StrayPlaylists, VisiblePlaylists,
};
use droppedneedle_auth::users::roles::Admin;
use droppedneedle_kernel::entry_cover::entry_cover;

impl PlaylistStore {
    /// Store over one database.
    pub fn new(db: CollectionsDb) -> Self {
        Self { db }
    }

    /// Every playlist, as (owner, playlist), holding an entry with no
    /// library file and no source it lists that an album now in the
    /// library owns, or whose exact recording the library holds on proof.
    pub async fn to_link(&self) -> Result<Vec<(String, String)>, StoreError> {
        self.db
            .read("playlists.to_link", |conn| {
                let rows = conn
                    .prepare_cached(sql::PLAYLISTS_TO_LINK.text())?
                    .query_map([], sql::PlaylistToLink::read)?
                    .map(|row| row.map(|row| (row.user_id, row.playlist_id)))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// Where the library's catalog and the playlists stand: a link pass
    /// has nothing new to do while neither moved.
    pub async fn link_mark(&self) -> Result<(i64, i64), StoreError> {
        self.db
            .read("playlists.link_mark", |conn| {
                let mark = conn.query_row(sql::LINK_MARK.text(), [], sql::LinkMark::read)?;
                Ok((mark.catalog_revision, mark.playlists_changed))
            })
            .await
    }

    /// The songs of `playlist_id` an import kept that still wait for an
    /// album, in playlist order: no source, no file and no album, and a
    /// title, an artist and an album named. A playlist that is gone has
    /// none.
    pub async fn entries_to_identify(
        &self,
        playlist_id: &str,
    ) -> Result<Vec<KeptEntry>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.entries_to_identify", move |conn| {
                let rows = conn
                    .prepare_cached(sql::ENTRIES_TO_IDENTIFY.text())?
                    .query_map(params![playlist_id], sql::EntryToIdentify::read)?
                    .map(|row| {
                        row.map(|row| KeptEntry {
                            entry_id: row.entry_id,
                            title: row.track_name,
                            artist: row.artist_name,
                            album: row.album_name,
                            isrc: row.isrc,
                        })
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// Give `entries` of `playlist_id`, each with the recording found for
    /// it when one was, the release group `group` and its cover, in one
    /// write. An entry that has meanwhile gained a source, a file or an
    /// album is left alone. A change stamps the playlist, so the link pass
    /// looks at it again. Answers how many entries changed.
    pub async fn set_entries_album(
        &self,
        playlist_id: &str,
        group: &str,
        entries: Vec<(String, Option<String>)>,
    ) -> Result<usize, StoreError> {
        let group = group.to_ascii_lowercase();
        let cover = entry_cover(&format!("/api/v3/covers/release-group/{group}?size=250"));
        let playlist_id = playlist_id.to_owned();
        let now = self.db.now_ms();
        self.db
            .write("playlists.set_entries_album", move |tx| {
                let mut changed = 0;
                for (entry_id, recording) in &entries {
                    changed += tx.execute(
                        sql::SET_ENTRY_ALBUM.text(),
                        params![playlist_id, entry_id, group, cover, recording],
                    )?;
                }
                if changed > 0 {
                    tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
                }
                Ok(changed)
            })
            .await
    }

    /// Give `entries` of `playlist_id` the release group `group`, titled
    /// `album_title`, and mark source songs `song_ids` manually matched, in
    /// one write. Used by the sync walk when a person's per-account override
    /// places a new song's album.
    pub async fn set_entries_manual_album(
        &self,
        playlist_id: &str,
        group: &str,
        album_title: &str,
        entries: Vec<String>,
        song_ids: Vec<String>,
    ) -> Result<usize, StoreError> {
        let group = group.to_ascii_lowercase();
        let album_title = album_title.to_owned();
        let cover = entry_cover(&format!("/api/v3/covers/release-group/{group}?size=250"));
        let playlist_id = playlist_id.to_owned();
        let now = self.db.now_ms();
        self.db
            .write("playlists.set_entries_manual_album", move |tx| {
                let mut changed = 0;
                for entry_id in &entries {
                    changed += tx.execute(
                        sql::SET_ENTRY_MANUAL_ALBUM.text(),
                        params![
                            playlist_id,
                            entry_id,
                            group,
                            cover.as_deref(),
                            true,
                            album_title
                        ],
                    )?;
                }
                for song_id in &song_ids {
                    tx.execute(
                        sql::SET_SOURCE_MANUAL_ALBUM.text(),
                        params![playlist_id, song_id],
                    )?;
                }
                if changed > 0 {
                    tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
                }
                Ok(changed)
            })
            .await
    }

    /// The songs `playlist_id` took from its source that a sync has not
    /// followed up and whose next look for an album is due by `now` (unix
    /// ms), in playlist order; with `albumless_only`, only those with no
    /// album yet.
    pub async fn open_source_songs(
        &self,
        playlist_id: &str,
        now: i64,
        albumless_only: bool,
    ) -> Result<Vec<OpenSourceSong>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.open_source_songs", move |conn| {
                Ok(source_songs(
                    conn,
                    sql::OPEN_SOURCE_SONGS,
                    params![playlist_id, now, albumless_only],
                )?)
            })
            .await
    }

    /// The songs of `playlist_id` a sync followed up under their album
    /// without asking for them by themselves, whose entry has an album but
    /// still does not play, and whose next look is due by `now`: songs an
    /// album request or an album the library held covered, in playlist
    /// order.
    pub async fn album_covered_source_songs(
        &self,
        playlist_id: &str,
        now: i64,
    ) -> Result<Vec<OpenSourceSong>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.album_covered_source_songs", move |conn| {
                Ok(source_songs(
                    conn,
                    sql::ALBUM_COVERED_SOURCE_SONGS,
                    params![playlist_id, now],
                )?)
            })
            .await
    }

    /// The release group each source album of `playlist_id` was given on
    /// one of its songs' entries, the first in playlist order; none an
    /// album moved to an artist's own album.
    pub async fn placed_albums(
        &self,
        playlist_id: &str,
    ) -> Result<std::collections::HashMap<String, String>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.placed_albums", move |conn| {
                let mut placed = std::collections::HashMap::new();
                for row in conn
                    .prepare_cached(sql::PLACED_ALBUMS.text())?
                    .query_map(params![playlist_id], sql::PlacedAlbum::read)?
                {
                    let row = row?;
                    placed.entry(row.album_source_id).or_insert(row.album_id);
                }
                Ok(placed)
            })
            .await
    }

    /// The titles and ISRCs of `playlist_id`'s songs on source album
    /// `album_source_id`, in playlist order.
    pub async fn source_album_songs(
        &self,
        playlist_id: &str,
        album_source_id: &str,
    ) -> Result<Vec<(String, Option<String>)>, StoreError> {
        let (playlist_id, album_source_id) = (playlist_id.to_owned(), album_source_id.to_owned());
        self.db
            .read("playlists.source_album_songs", move |conn| {
                let rows = conn
                    .prepare_cached(sql::SOURCE_ALBUM_SONGS.text())?
                    .query_map(
                        params![playlist_id, album_source_id],
                        sql::SourceAlbumSong::read,
                    )?
                    .map(|row| row.map(|row| (row.track_name, row.isrc)))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// A sync is done with `song_ids` of `playlist_id` at `now`: requested,
    /// or nothing to ask for.
    pub async fn mark_followed_up(
        &self,
        playlist_id: &str,
        song_ids: Vec<String>,
        now: i64,
    ) -> Result<(), StoreError> {
        if song_ids.is_empty() {
            return Ok(());
        }
        let playlist_id = playlist_id.to_owned();
        self.db
            .write("playlists.mark_followed_up", move |tx| {
                let mut statement = tx.prepare_cached(sql::FOLLOW_UP_SOURCE_SONG.text())?;
                for song_id in &song_ids {
                    statement.execute(params![playlist_id, song_id, now])?;
                }
                Ok(())
            })
            .await
    }

    /// A sync filed a request of `kind` for MusicBrainz id `key` that
    /// covers `song_ids` of `playlist_id`, at `now`: they are followed up,
    /// and each keeps what was filed for it.
    pub async fn mark_filed(
        &self,
        playlist_id: &str,
        song_ids: Vec<String>,
        (kind, key): (FiledKind, &str),
        now: i64,
    ) -> Result<(), StoreError> {
        if song_ids.is_empty() {
            return Ok(());
        }
        let (playlist_id, key) = (playlist_id.to_owned(), key.to_ascii_lowercase());
        self.db
            .write("playlists.mark_filed", move |tx| {
                let mut statement = tx.prepare_cached(sql::FILE_SOURCE_SONG.text())?;
                for song_id in &song_ids {
                    statement.execute(params![playlist_id, song_id, now, kind.as_str(), key])?;
                }
                Ok(())
            })
            .await
    }

    /// Nothing proved the album of `playlist_id`'s song `song_id`: count
    /// the look and look again at `at` (unix ms).
    pub async fn look_again(
        &self,
        playlist_id: &str,
        song_id: &str,
        at: i64,
    ) -> Result<(), StoreError> {
        let (playlist_id, song_id) = (playlist_id.to_owned(), song_id.to_owned());
        self.db
            .write("playlists.look_again", move |tx| {
                tx.execute(
                    sql::LOOK_AGAIN_SOURCE_SONG.text(),
                    params![playlist_id, song_id, at],
                )?;
                Ok(())
            })
            .await
    }

    /// The entries of `playlist_id` whose songs a sync asks for at its next
    /// pass: not followed up, and with no look put off past `now` (unix
    /// ms) after the sync could not ask for them.
    pub async fn open_source_entries(
        &self,
        playlist_id: &str,
        now: i64,
    ) -> Result<std::collections::HashSet<String>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.open_source_entries", move |conn| {
                let rows = conn
                    .prepare_cached(sql::OPEN_SOURCE_ENTRIES.text())?
                    .query_map(params![playlist_id, now], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    /// Move `playlist_id`'s entry `entry_id` (source song `song_id`) from
    /// release group `from` (none: an entry with no album yet) to the
    /// artist's own album `to`, titled `title`,
    /// with `recording` when known, and keep that the sync moved it, in one
    /// write. An entry that has meanwhile gained a file or a source, or
    /// another album, is left alone. Answers whether it moved.
    pub async fn move_to_own_album(
        &self,
        playlist_id: &str,
        song_id: &str,
        entry_id: &str,
        (from, to): (Option<&str>, &str),
        title: &str,
        recording: Option<&str>,
    ) -> Result<bool, StoreError> {
        let (playlist_id, song_id, entry_id) = (
            playlist_id.to_owned(),
            song_id.to_owned(),
            entry_id.to_owned(),
        );
        let (from, to) = (from.map(str::to_ascii_lowercase), to.to_ascii_lowercase());
        let cover = entry_cover(&format!("/api/v3/covers/release-group/{to}?size=250"));
        let (title, recording) = (title.to_owned(), recording.map(str::to_ascii_lowercase));
        let now = self.db.now_ms();
        self.db
            .write("playlists.move_to_own_album", move |tx| {
                let moved = tx.execute(
                    sql::MOVE_TO_OWN_ALBUM.text(),
                    params![playlist_id, entry_id, from, to, cover, title, recording],
                )? > 0;
                if moved {
                    tx.execute(sql::PICK_OWN_ALBUM.text(), params![playlist_id, song_id])?;
                    tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
                }
                Ok(moved)
            })
            .await
    }

    /// The song a sync moved that `playlist_id`'s entry `entry_id` is, or
    /// none when the sync did not move it.
    pub async fn moved_song(
        &self,
        playlist_id: &str,
        entry_id: &str,
    ) -> Result<Option<MovedSong>, StoreError> {
        let (playlist_id, entry_id) = (playlist_id.to_owned(), entry_id.to_owned());
        self.db
            .read("playlists.moved_song", move |conn| {
                Ok(conn
                    .query_row(
                        sql::MOVED_SONG.text(),
                        params![playlist_id, entry_id],
                        sql::MovedSongColumns::read,
                    )
                    .optional()?
                    .map(|row| MovedSong {
                        song_id: row.song_id,
                        album: SourceAlbum {
                            source_id: row.album_source_id,
                            title: row.album_title,
                            artist: row.album_artist,
                            kind: row.album_kind,
                            tracks: row.album_tracks,
                        },
                        own_group: row.album_id,
                        recording_mbid: row.recording_mbid,
                        filed: row.filed_kind.zip(row.filed_key),
                        filed_shared: row.filed_shared,
                    }))
            })
            .await
    }

    /// Put `playlist_id`'s entry `entry_id`, moved by a sync to the
    /// artist's own album `own_group`, back on its source's album, titled
    /// `title`: release group `group`, or none, and keep that a person
    /// chose it, so a sync asks for the song there and never moves it
    /// again. An entry that has meanwhile gained a file, a source or
    /// another album is left alone. Answers whether it moved back.
    pub async fn keep_source_album(
        &self,
        playlist_id: &str,
        song: &MovedSong,
        entry_id: &str,
        group: Option<&str>,
    ) -> Result<bool, StoreError> {
        let (playlist_id, entry_id, song_id) = (
            playlist_id.to_owned(),
            entry_id.to_owned(),
            song.song_id.clone(),
        );
        let own = song.own_group.clone().unwrap_or_default();
        let group = group.map(str::to_ascii_lowercase);
        let cover = group.as_deref().and_then(|group| {
            entry_cover(&format!("/api/v3/covers/release-group/{group}?size=250"))
        });
        let title = song.album.title.clone();
        let now = self.db.now_ms();
        self.db
            .write("playlists.keep_source_album", move |tx| {
                let moved = tx.execute(
                    sql::KEEP_SOURCE_ALBUM.text(),
                    params![playlist_id, entry_id, own, group, cover, title],
                )? > 0;
                if moved {
                    tx.execute(sql::PICK_SOURCE_ALBUM.text(), params![playlist_id, song_id])?;
                    tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
                }
                Ok(moved)
            })
            .await
    }

    /// The album the source lists each of `playlist_id`'s entries on, by
    /// entry.
    pub async fn source_albums(
        &self,
        playlist_id: &str,
    ) -> Result<std::collections::HashMap<String, EntrySourceAlbum>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.source_albums", move |conn| {
                let rows = conn
                    .prepare_cached(sql::SOURCE_ALBUMS.text())?
                    .query_map(params![playlist_id], sql::SourceAlbumOf::read)?
                    .map(|row| {
                        row.map(|row| {
                            let album = EntrySourceAlbum {
                                source_id: row.album_source_id,
                                listed_on: row.listed_on,
                                album_title: row.album_title,
                                album_artist: row.album_artist,
                                album_kind: row.album_kind,
                                album_tracks: row.album_tracks,
                                album_pick: row.album_pick,
                            };
                            (row.entry_id, album)
                        })
                    })
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    /// One entry of `playlist_id` with its source album context, or none.
    pub async fn match_entry(
        &self,
        playlist_id: &str,
        entry_id: &str,
    ) -> Result<Option<MatchEntry>, StoreError> {
        let (playlist_id, entry_id) = (playlist_id.to_owned(), entry_id.to_owned());
        self.db
            .read("playlists.match_entry", move |conn| {
                Ok(conn
                    .query_row(
                        sql::MATCH_ENTRY.text(),
                        params![playlist_id, entry_id],
                        sql::MatchEntryColumns::read,
                    )
                    .optional()?
                    .map(|row| MatchEntry {
                        entry_id: row.entry_id,
                        album_name: row.album_name,
                        missing: row.missing,
                        track_name: row.track_name,
                        artist_name: row.artist_name,
                        isrc: row.isrc,
                        source_song_id: row.source_song_id,
                        album_source_id: row.album_source_id,
                        album_title: row.album_title,
                        album_artist: row.album_artist,
                        album_kind: row.album_kind,
                        album_tracks: row.album_tracks,
                        album_pick: row.album_pick,
                        filed_kind: row.filed_kind,
                        filed_key: row.filed_key,
                    }))
            })
            .await
    }

    /// Match `playlist_id`'s missing entry `entry_id` to release group `group`,
    /// titled `album_title`, for its owner. With [`MatchScope::Album`] on a
    /// source-backed entry, missing siblings on the same source album across
    /// the owner's playlists follow (except own-album moved siblings other
    /// than the clicked entry), bounded to 500 rows. Clears `recording_mbid`
    /// and sync columns, marks source songs `'manual'`, and reports waiting
    /// requests the update left orphaned.
    pub async fn match_manual_album<F>(
        &self,
        user_id: &str,
        playlist_id: &str,
        entry_id: &str,
        choice: ManualAlbumMatch<'_>,
        on_written: F,
    ) -> Result<ManualAlbumOutcome, StoreError>
    where
        F: FnOnce(&rusqlite::Transaction<'_>, &ManualAlbumWritten) -> rusqlite::Result<()>
            + Send
            + 'static,
    {
        let (user_id, playlist_id, entry_id) = (
            user_id.to_owned(),
            playlist_id.to_owned(),
            entry_id.to_owned(),
        );
        let group = choice.group.to_ascii_lowercase();
        let album_title = choice.album_title.to_owned();
        let scope = choice.scope;
        let now = self.db.now_ms();
        self.db
            .write("playlists.match_manual_album", move |tx| {
                if !owns(tx, &playlist_id, &user_id)? {
                    return Ok(ManualAlbumOutcome::Missing);
                }
                let Some(entry) = match_entry_in(tx, &playlist_id, &entry_id)? else {
                    return Ok(ManualAlbumOutcome::Missing);
                };
                if !entry.missing {
                    return Ok(ManualAlbumOutcome::EntryChanged);
                }
                let clicked = TargetRow::from_entry(&entry, &playlist_id);
                let mut targets = Vec::new();
                if scope == MatchScope::Album
                    && let Some(source_album_id) = entry.album_source_id.as_deref()
                {
                    targets = siblings_in(
                        tx,
                        sql::MATCH_ALBUM_SIBLINGS.text(),
                        source_album_id,
                        &user_id,
                        &playlist_id,
                        &entry_id,
                        None,
                    )?;
                }
                if !targets.iter().any(|row| row.entry_id == clicked.entry_id) {
                    targets.insert(0, clicked);
                }
                let mut outcome = write_manual_album(
                    tx,
                    &user_id,
                    &targets,
                    Some(&group),
                    Some(&album_title),
                    true,
                    now,
                )?;
                outcome.album_name = if entry.source_song_id.is_some() {
                    album_title
                } else {
                    entry.album_name
                };
                let written = ManualAlbumWritten {
                    source_album_id: entry.album_source_id,
                    album_kind: entry.album_kind,
                    album_artist: entry.album_artist.unwrap_or_default(),
                    ..outcome
                };
                on_written(tx, &written)?;
                Ok(ManualAlbumOutcome::Done(written))
            })
            .await
    }

    /// Clear the manual album match on `playlist_id`'s missing entry
    /// `entry_id` for its owner, restoring automatic matching: source-backed
    /// rows get `resolved_group` (or none), their source album title, and
    /// reset sync columns. When an album-level override set `override_group`,
    /// manual siblings on the same source album across the owner's playlists
    /// that carry that group follow, bounded to 500 rows; without one only
    /// the clicked entry clears.
    pub async fn clear_manual_album<F>(
        &self,
        user_id: &str,
        playlist_id: &str,
        entry_id: &str,
        resolved_group: Option<&str>,
        override_group: Option<&str>,
        on_written: F,
    ) -> Result<ManualAlbumOutcome, StoreError>
    where
        F: FnOnce(&rusqlite::Transaction<'_>, &ManualAlbumWritten) -> rusqlite::Result<()>
            + Send
            + 'static,
    {
        let (user_id, playlist_id, entry_id) = (
            user_id.to_owned(),
            playlist_id.to_owned(),
            entry_id.to_owned(),
        );
        let resolved_group = resolved_group.map(str::to_ascii_lowercase);
        let override_group = override_group.map(str::to_ascii_lowercase);
        let now = self.db.now_ms();
        self.db
            .write("playlists.clear_manual_album", move |tx| {
                if !owns(tx, &playlist_id, &user_id)? {
                    return Ok(ManualAlbumOutcome::Missing);
                }
                let Some(entry) = match_entry_in(tx, &playlist_id, &entry_id)? else {
                    return Ok(ManualAlbumOutcome::Missing);
                };
                if !entry.missing {
                    return Ok(ManualAlbumOutcome::EntryChanged);
                }
                if entry.source_song_id.is_some() && entry.album_pick != Some(AlbumPick::Manual) {
                    return Ok(ManualAlbumOutcome::NotManual);
                }
                let clicked = TargetRow::from_entry(&entry, &playlist_id);
                let mut targets = Vec::new();
                if let (Some(group), Some(source_album_id)) =
                    (override_group.as_deref(), entry.album_source_id.as_deref())
                {
                    targets = siblings_in(
                        tx,
                        sql::CLEAR_ALBUM_SIBLINGS.text(),
                        source_album_id,
                        &user_id,
                        &playlist_id,
                        &entry_id,
                        Some(group),
                    )?;
                }
                if !targets.iter().any(|row| row.entry_id == clicked.entry_id) {
                    targets.insert(0, clicked);
                }
                let mut outcome = write_manual_album(
                    tx,
                    &user_id,
                    &targets,
                    resolved_group.as_deref(),
                    None,
                    false,
                    now,
                )?;
                outcome.album_name = if entry.source_song_id.is_some() {
                    entry.album_title.unwrap_or_default()
                } else {
                    entry.album_name
                };
                let written = ManualAlbumWritten {
                    source_album_id: entry.album_source_id,
                    album_kind: entry.album_kind,
                    album_artist: entry.album_artist.unwrap_or_default(),
                    ..outcome
                };
                on_written(tx, &written)?;
                Ok(ManualAlbumOutcome::Done(written))
            })
            .await
    }

    /// The owner of `playlist_id` and where it came from, when it has an
    /// owner.
    pub async fn source_of(
        &self,
        playlist_id: &str,
    ) -> Result<Option<(String, Option<String>)>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.source_of", move |conn| {
                Ok(conn
                    .query_row(
                        sql::PLAYLIST_SOURCE.text(),
                        params![playlist_id],
                        sql::PlaylistSource::read,
                    )
                    .optional()?
                    .map(|row| (row.user_id, row.source_ref)))
            })
            .await
    }

    /// How many songs `playlist_id` took from its source still wait for a
    /// sync: not followed up, not playable, and with an album or a look for
    /// one due by `now` (unix ms).
    pub async fn open_source_song_count(
        &self,
        playlist_id: &str,
        now: i64,
    ) -> Result<u32, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.open_source_song_count", move |conn| {
                let count: i64 = conn.query_row(
                    sql::OPEN_SOURCE_SONG_COUNT.text(),
                    params![playlist_id, now],
                    |row| row.get(0),
                )?;
                Ok(u32::try_from(count).unwrap_or(u32::MAX))
            })
            .await
    }

    /// The source songs `playlist_id` has taken, whether or not their
    /// entries are still there.
    pub async fn source_song_ids(
        &self,
        playlist_id: &str,
    ) -> Result<std::collections::HashSet<String>, StoreError> {
        let playlist_id = playlist_id.to_owned();
        self.db
            .read("playlists.source_song_ids", move |conn| {
                let ids = conn
                    .prepare_cached(sql::SOURCE_SONG_IDS.text())?
                    .query_map(params![playlist_id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(ids)
            })
            .await
    }

    /// One user's own playlists, to read and change.
    pub fn owned_by<'a>(&'a self, user_id: &'a str) -> OwnedPlaylists<'a> {
        OwnedPlaylists {
            store: self,
            user_id,
        }
    }

    /// The playlists one user may change the songs of.
    pub fn editable_by<'a>(&'a self, user_id: &'a str) -> EditablePlaylists<'a> {
        EditablePlaylists {
            store: self,
            user_id,
            owner_only: false,
        }
    }

    /// What one user may read.
    pub fn visible_to<'a>(&'a self, user_id: &'a str) -> VisiblePlaylists<'a> {
        VisiblePlaylists {
            store: self,
            user_id,
        }
    }

    /// Playlists with no owner, which only an admin may delete.
    pub fn strays(&self, _admin: &Admin) -> StrayPlaylists<'_> {
        StrayPlaylists { store: self }
    }
}

/// One entry a manual album match or clear updates.
struct TargetRow {
    playlist_id: String,
    entry_id: String,
    source_song_id: Option<String>,
    album_title: Option<String>,
    filed_kind: Option<FiledKind>,
    filed_key: Option<String>,
}

impl TargetRow {
    fn from_entry(entry: &MatchEntry, playlist_id: &str) -> Self {
        Self {
            playlist_id: playlist_id.to_owned(),
            entry_id: entry.entry_id.clone(),
            source_song_id: entry.source_song_id.clone(),
            album_title: entry.album_title.clone(),
            filed_kind: entry.filed_kind,
            filed_key: entry.filed_key.clone(),
        }
    }
}

fn match_entry_in(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: &str,
    entry_id: &str,
) -> rusqlite::Result<Option<MatchEntry>> {
    Ok(tx
        .query_row(
            sql::MATCH_ENTRY.text(),
            params![playlist_id, entry_id],
            sql::MatchEntryColumns::read,
        )
        .optional()?
        .map(|row| MatchEntry {
            entry_id: row.entry_id,
            album_name: row.album_name,
            missing: row.missing,
            track_name: row.track_name,
            artist_name: row.artist_name,
            isrc: row.isrc,
            source_song_id: row.source_song_id,
            album_source_id: row.album_source_id,
            album_title: row.album_title,
            album_artist: row.album_artist,
            album_kind: row.album_kind,
            album_tracks: row.album_tracks,
            album_pick: row.album_pick,
            filed_kind: row.filed_kind,
            filed_key: row.filed_key,
        }))
}

fn siblings_in(
    tx: &rusqlite::Transaction<'_>,
    statement: &str,
    source_album_id: &str,
    user_id: &str,
    playlist_id: &str,
    entry_id: &str,
    override_group: Option<&str>,
) -> rusqlite::Result<Vec<TargetRow>> {
    let mut stmt = tx.prepare_cached(statement)?;
    if let Some(group) = override_group {
        let rows = stmt.query_map(
            params![source_album_id, user_id, playlist_id, entry_id, group],
            sql::MatchSiblingColumns::read,
        )?;
        collect_sibling_rows(rows)
    } else {
        let rows = stmt.query_map(
            params![source_album_id, user_id, playlist_id, entry_id],
            sql::MatchSiblingColumns::read,
        )?;
        collect_sibling_rows(rows)
    }
}

fn collect_sibling_rows(
    rows: impl Iterator<Item = rusqlite::Result<sql::MatchSiblingColumns>>,
) -> rusqlite::Result<Vec<TargetRow>> {
    rows.map(|row| {
        row.map(|row| TargetRow {
            playlist_id: row.playlist_id,
            entry_id: row.entry_id,
            source_song_id: Some(row.source_song_id),
            album_title: Some(row.album_title),
            filed_kind: row.filed_kind,
            filed_key: row.filed_key,
        })
    })
    .collect()
}

#[allow(clippy::too_many_arguments)]
fn write_manual_album(
    tx: &rusqlite::Transaction<'_>,
    user_id: &str,
    targets: &[TargetRow],
    new_group: Option<&str>,
    new_title: Option<&str>,
    mark_manual: bool,
    now: i64,
) -> rusqlite::Result<ManualAlbumWritten> {
    let cover = new_group
        .and_then(|group| entry_cover(&format!("/api/v3/covers/release-group/{group}?size=250")));
    let mut old_pairs: Vec<(FiledKind, String)> = Vec::new();
    let mut updated_entries = 0u32;
    let mut updated_playlists: Vec<String> = Vec::new();
    for row in targets {
        let source_backed = row.source_song_id.is_some();
        let title_for_entry = if mark_manual {
            new_title.unwrap_or_default()
        } else {
            row.album_title.as_deref().unwrap_or_default()
        };
        let changed = tx.execute(
            sql::SET_ENTRY_MANUAL_ALBUM.text(),
            params![
                row.playlist_id,
                row.entry_id,
                new_group,
                cover.as_deref(),
                source_backed,
                title_for_entry
            ],
        )?;
        if changed == 0 {
            continue;
        }
        updated_entries = updated_entries.saturating_add(1);
        if !updated_playlists.contains(&row.playlist_id) {
            updated_playlists.push(row.playlist_id.clone());
        }
        if let Some(source_song_id) = &row.source_song_id {
            let statement = if mark_manual {
                sql::SET_SOURCE_MANUAL_ALBUM.text()
            } else {
                sql::CLEAR_SOURCE_MANUAL_ALBUM.text()
            };
            tx.execute(statement, params![row.playlist_id, source_song_id])?;
        }
        if let (Some(kind), Some(key)) = (row.filed_kind, row.filed_key.as_deref())
            && new_group != Some(key)
        {
            let pair = (kind, key.to_owned());
            if !old_pairs.contains(&pair) {
                old_pairs.push(pair);
            }
        }
    }
    let mut orphaned_requests = Vec::new();
    for (kind, key) in old_pairs {
        let remaining: bool = tx.query_row(
            sql::FILED_KEY_REMAINING.text(),
            params![user_id, kind.as_str(), key],
            |row| row.get(0),
        )?;
        if !remaining {
            orphaned_requests.push((kind, key));
        }
    }
    for playlist_id in &updated_playlists {
        tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
    }
    Ok(ManualAlbumWritten {
        updated_entries,
        updated_playlists,
        orphaned_requests,
        source_album_id: None,
        album_kind: None,
        album_artist: String::new(),
        album_name: String::new(),
    })
}
