//! Playlist store source-song, linking, and scoped-handle entrypoints.

use rusqlite::{OptionalExtension, params};

use super::super::super::db::{CollectionsDb, StoreError};
use super::super::super::models::FiledKind;
use super::super::super::sql;
use super::helpers::source_songs;
use super::models::{
    EditablePlaylists, EntrySourceAlbum, KeptEntry, MovedSong, OpenSourceSong, OwnedPlaylists,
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
                            };
                            (row.entry_id, album)
                        })
                    })
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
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
