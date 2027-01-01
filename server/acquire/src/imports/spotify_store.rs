//! SQLite stores behind the Spotify import.
//!
//! - [`SqliteSpotifyStates`]: authorize states in `spotify_auth_requests`,
//!   each with the redirect URI the authorize step sent, valid for ten
//!   minutes and pruned on every insert.
//! - [`SqliteSpotifyLinks`]: per-user links in `user_connections` under
//!   service `spotify`. The document keeps the field names v2 links were
//!   imported with and is sealed
//!   whole with the instance key, like the other sealed connections.
//! - [`CollectionsPlaylistBridge`]: imported playlists are ordinary rows in
//!   `catalog_playlists` / `catalog_playlist_tracks`, written through the collections
//!   playlist store, so they show up wherever playlists do.
//! - [`SpotifyAlbumOverrides`]: per-user manual album matches in
//!   `acquire_spotify_album_overrides`, read and written with typed `DbError`
//!   so a busy database stays retryable.
//!
//! String errors carry a log-only cause.

use std::collections::HashMap;
use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::spotify::ImportedTrack;
use super::spotify_client::SpotifyError;
use super::spotify_oauth::{PendingAuth, STATE_TTL_SECS, SpotifyConnection};
use super::sql;
use crate::db::AcquireDb;
use crate::spotify_sync::store::SyncStore;
use droppedneedle_auth::sqlite::UserConnections;
use droppedneedle_auth::times::{parse_iso, to_iso};
use droppedneedle_catalog::collections::db::StoreError;
use droppedneedle_catalog::collections::store::PlaylistStore;
use droppedneedle_catalog::collections::store::playlists::{
    CoverImage, NewEntry, SourceEntry, Written,
};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::queue::JobError;
use droppedneedle_kernel::runtime_config::crypto::Crypto;

/// The `user_connections.service` tag for Spotify links.
const SERVICE: &str = "spotify";

/// Map a link read or write failure: a busy database stays retryable, so
/// an import puts its job back instead of failing it.
fn link_failed(operation: &str, error: DbError) -> SpotifyError {
    match error {
        DbError::Busy { .. } | DbError::LaneClosed => SpotifyError::Busy,
        other => SpotifyError::Store(format!("{operation}: {other}")),
    }
}

/// Single-use authorize states over the shared database.
#[derive(Clone)]
pub struct SqliteSpotifyStates {
    db: AcquireDb,
}

impl SqliteSpotifyStates {
    /// States over the serving database.
    pub fn new(db: AcquireDb) -> Self {
        Self { db }
    }

    /// Remember `state` for [`STATE_TTL_SECS`], pruning expired states.
    pub async fn store_state(&self, state: &str, pending: &PendingAuth) -> Result<(), String> {
        let (state, pending) = (state.to_owned(), pending.clone());
        let clock = self.db.clock().clone();
        self.db
            .write("spotify.state.store", move |tx| {
                let now = clock.now_ms();
                tx.execute(sql::PRUNE_STATES.text(), params![now])?;
                tx.execute(
                    sql::INSERT_STATE.text(),
                    params![
                        state,
                        pending.user_id,
                        pending.redirect_uri,
                        now.saturating_add(STATE_TTL_SECS.saturating_mul(1000))
                    ],
                )?;
                Ok(())
            })
            .await
            .map_err(|error| error.to_string())
    }

    /// Consume `state` once. Unknown, expired or replayed states read as
    /// none.
    pub async fn consume_state(&self, state: &str) -> Result<Option<PendingAuth>, String> {
        let state = state.to_owned();
        let clock = self.db.clock().clone();
        self.db
            .write("spotify.state.consume", move |tx| {
                let row: Option<(String, String, i64)> = tx
                    .query_row(sql::STATE_BY_KEY.text(), params![state], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                    .optional()?;
                tx.execute(sql::DELETE_STATE.text(), params![state])?;
                Ok(row
                    .filter(|(_, _, expires_at)| *expires_at > clock.now_ms())
                    .map(|(user_id, redirect_uri, _)| PendingAuth {
                        user_id,
                        redirect_uri,
                    }))
            })
            .await
            .map_err(|error| error.to_string())
    }
}

/// The sealed link document, with the field names v2 links were imported
/// with.
#[derive(Serialize, Deserialize)]
struct LinkDocument {
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    /// ISO-8601 expiry, as v2 stored it.
    #[serde(default)]
    expires_at: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    spotify_user_id: String,
    /// The scopes Spotify granted; absent on links made before they were
    /// kept.
    #[serde(default)]
    scopes: String,
}

impl From<&SpotifyConnection> for LinkDocument {
    fn from(link: &SpotifyConnection) -> Self {
        Self {
            access_token: link.access_token.clone(),
            refresh_token: link.refresh_token.clone(),
            expires_at: to_iso(link.expires_at_unix),
            username: link.username.clone(),
            spotify_user_id: link.spotify_user_id.clone(),
            scopes: link.scopes.clone(),
        }
    }
}

/// Per-user links in `user_connections`.
#[derive(Clone)]
pub struct SqliteSpotifyLinks {
    db: AcquireDb,
    crypto: Arc<Crypto>,
    writes: UserConnections,
}

impl SqliteSpotifyLinks {
    /// Links over the serving database, sealed with the instance key.
    pub fn new(db: AcquireDb, crypto: Arc<Crypto>) -> Self {
        let writes = UserConnections::new(db.db().clone(), db.clock().clone());
        Self { db, crypto, writes }
    }

    /// The platform clock the links are stamped with.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        self.db.clock()
    }

    fn seal(&self, link: &SpotifyConnection) -> Result<String, String> {
        let document = serde_json::to_string(&LinkDocument::from(link))
            .map_err(|error| format!("spotify link encode: {error}"))?;
        self.crypto
            .encrypt(&document)
            .map_err(|error| format!("spotify link seal: {error}"))
    }

    /// Insert or replace one user's link (the OAuth callback).
    pub async fn upsert(
        &self,
        user_id: &str,
        connection: &SpotifyConnection,
    ) -> Result<(), String> {
        let sealed = self.seal(connection)?;
        self.writes
            .save_enabled(user_id, SERVICE, &sealed)
            .await
            .map_err(|error| error.to_string())
    }

    /// Write refreshed tokens only when the link still exists, so a token
    /// refresh racing a disconnect never brings the link back. Answers
    /// whether a row was updated.
    pub async fn update_tokens_if_present(
        &self,
        user_id: &str,
        connection: &SpotifyConnection,
    ) -> Result<bool, SpotifyError> {
        let sealed = self.seal(connection).map_err(SpotifyError::Store)?;
        self.writes
            .replace_if_present(user_id, SERVICE, &sealed)
            .await
            .map_err(|error| link_failed("spotify link refresh", error))
    }

    /// Read one user's link, if any.
    pub async fn get(&self, user_id: &str) -> Result<Option<SpotifyConnection>, SpotifyError> {
        let user_id = user_id.to_owned();
        let sealed: Option<String> = self
            .db
            .db()
            .read("spotify.link.get", move |conn| {
                conn.query_row(
                    sql::LINK_DOCUMENT.text(),
                    params![user_id, SERVICE],
                    |row| row.get(0),
                )
                .optional()
                .map_err(DbError::from)
            })
            .await
            .map_err(|error| link_failed("spotify link read", error))?;
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        // A link that no longer opens (lost or rotated key, damaged
        // row) reads as no link: the user connects again.
        let document = match self.crypto.decrypt(&sealed).map(|plain| {
            serde_json::from_str::<LinkDocument>(&plain).map_err(|error| error.to_string())
        }) {
            Ok(Ok(document)) => document,
            Ok(Err(error)) => {
                tracing::warn!(%error, "spotify link does not decode; treating as unlinked");
                return Ok(None);
            }
            Err(error) => {
                tracing::warn!(%error, "spotify link does not open; treating as unlinked");
                return Ok(None);
            }
        };
        Ok(Some(SpotifyConnection {
            access_token: document.access_token,
            refresh_token: document.refresh_token,
            // An unreadable expiry reads as expired, so the next call
            // refreshes.
            expires_at_unix: parse_iso(&document.expires_at).unwrap_or(0),
            username: document.username,
            spotify_user_id: document.spotify_user_id,
            scopes: document.scopes,
        }))
    }

    /// Drop one user's link. Answers whether a link was there.
    pub async fn remove(&self, user_id: &str) -> Result<bool, String> {
        self.writes
            .delete(user_id, SERVICE)
            .await
            .map_err(|error| error.to_string())
    }
}

/// One user's manual match of a Spotify album to a MusicBrainz release group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumOverride {
    /// Release-group MBID, lowercased.
    pub release_group_mbid: String,
    /// Canonical release-group title.
    pub album_title: String,
}

/// Per-user manual Spotify album matches in `acquire_spotify_album_overrides`.
/// Reads and writes keep the database's typed error so `Busy` stays retryable.
#[derive(Clone)]
pub struct SpotifyAlbumOverrides {
    db: AcquireDb,
}

impl SpotifyAlbumOverrides {
    /// Overrides over the serving database.
    pub fn new(db: AcquireDb) -> Self {
        Self { db }
    }

    /// User `user_id`'s overrides for `spotify_album_ids`, by Spotify album id.
    pub async fn get_many(
        &self,
        user_id: &str,
        spotify_album_ids: &[String],
    ) -> Result<HashMap<String, AlbumOverride>, DbError> {
        if spotify_album_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let user_id = user_id.to_owned();
        let ids = serde_json::to_string(spotify_album_ids).map_err(DbError::Json)?;
        self.db
            .db()
            .read("spotify.album_overrides.get_many", move |conn| {
                let rows = conn
                    .prepare_cached(sql::SPOTIFY_ALBUM_OVERRIDES.text())?
                    .query_map(params![user_id, ids], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            AlbumOverride {
                                release_group_mbid: row.get::<_, String>(1)?,
                                album_title: row.get::<_, String>(2)?,
                            },
                        ))
                    })?
                    .collect::<rusqlite::Result<HashMap<_, _>>>()
                    .map_err(DbError::from)?;
                Ok::<_, DbError>(rows)
            })
            .await
    }

    /// Save user `user_id`'s manual match for Spotify album `spotify_album_id`
    /// inside an existing write transaction.
    pub fn upsert_in_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        user_id: &str,
        spotify_album_id: &str,
        release_group_mbid: &str,
        album_title: &str,
    ) -> rusqlite::Result<()> {
        let now = self.db.clock().now_ms();
        tx.execute(
            sql::UPSERT_SPOTIFY_ALBUM_OVERRIDE.text(),
            params![
                user_id,
                spotify_album_id,
                release_group_mbid.to_ascii_lowercase(),
                album_title,
                now
            ],
        )?;
        Ok(())
    }

    /// Drop user `user_id`'s manual match for Spotify album `spotify_album_id`
    /// inside an existing write transaction. Answers whether one was there.
    pub fn delete_in_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        user_id: &str,
        spotify_album_id: &str,
    ) -> rusqlite::Result<bool> {
        Ok(tx.execute(
            sql::DELETE_SPOTIFY_ALBUM_OVERRIDE.text(),
            params![user_id, spotify_album_id],
        )? > 0)
    }
}

/// Imported playlists as collection playlists, keyed on `spotify:{id}`
/// source refs.
#[derive(Clone)]
pub struct CollectionsPlaylistBridge {
    playlists: PlaylistStore,
    db: AcquireDb,
}

impl CollectionsPlaylistBridge {
    /// Bridge over the collections playlist store; `db` serves the cheap
    /// source-ref read.
    pub fn new(playlists: PlaylistStore, db: AcquireDb) -> Self {
        Self { playlists, db }
    }

    /// Internal id for a source ref, if imported before.
    pub async fn get_by_source_ref(
        &self,
        source_ref: &str,
        user_id: &str,
    ) -> Result<Option<String>, String> {
        self.playlists
            .owned_by(user_id)
            .find_by_source(source_ref)
            .await
            .map_err(|error| error.to_string())
    }

    /// Create a playlist record, or answer the one a racing import made
    /// for the same source ref; returns its internal id.
    pub async fn create(
        &self,
        user_id: &str,
        name: &str,
        source_ref: &str,
    ) -> Result<String, String> {
        if let Some(id) = self
            .playlists
            .owned_by(user_id)
            .create(name, Some(source_ref))
            .await
            .map_err(|error| error.to_string())?
        {
            return Ok(id);
        }
        // A racing import made it first: answer that one.
        self.playlists
            .owned_by(user_id)
            .find_by_source(source_ref)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("playlist for {source_ref} vanished during create"))
    }

    /// One user's `(source_ref, playlist_id)` pairs, for the imported
    /// mapping.
    pub async fn source_refs_for(&self, user_id: &str) -> Result<Vec<(String, String)>, String> {
        let user_id = user_id.to_owned();
        self.db
            .db()
            .read("spotify.playlist_refs", move |conn| {
                conn.prepare_cached(sql::SPOTIFY_SOURCE_REFS.text())?
                    .query_map(params![user_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(DbError::from)
            })
            .await
            .map_err(|error| format!("spotify playlist refs read: {error}"))
    }

    /// Replace every row on one of the user's playlists with `tracks`, in
    /// order, and keep which Spotify song each row is, in one transaction:
    /// a failed write keeps the rows the playlist had. Then link the rows
    /// whose album the library owns, or whose exact recording it holds on
    /// proof.
    pub async fn replace_tracks(
        &self,
        user_id: &str,
        playlist_id: &str,
        tracks: &[ImportedTrack],
    ) -> Result<(), SpotifyError> {
        let songs = tracks.iter().map(source_entry).collect();
        let written = self
            .playlists
            .owned_by(user_id)
            .replace_from_source(playlist_id, songs)
            .await
            .map_err(|error| match error {
                StoreError::Busy(_) => SpotifyError::Busy,
                other => SpotifyError::Store(other.to_string()),
            })?;
        self.finish_replace(user_id, playlist_id, written).await
    }

    /// Replace every row on `playlist_id` with `tracks` unless live sync is
    /// already enabled, checking sync and waking its pass in the exact same
    /// `Lane::Foreground` transaction. Returns `Ok(false)` when sync took
    /// ownership and no playlist rows were changed, or `Ok(true)` once the
    /// rows were replaced (followed by best-effort library linking).
    pub async fn replace_tracks_unless_synced(
        &self,
        user_id: &str,
        playlist_id: &str,
        tracks: &[ImportedTrack],
        syncs: &SyncStore,
    ) -> Result<bool, SpotifyError> {
        let songs = tracks.iter().map(source_entry).collect();
        let syncs = syncs.clone();
        let pid = playlist_id.to_owned();
        let outcome = self
            .playlists
            .owned_by(user_id)
            .replace_from_source_unless(playlist_id, songs, move |tx, now| {
                syncs.wake_in_tx(tx, &pid, now)
            })
            .await
            .map_err(|error: JobError| {
                if error.is_busy() {
                    SpotifyError::Busy
                } else {
                    SpotifyError::Store(error.to_string())
                }
            })?;
        match outcome {
            None => Ok(false),
            Some(written) => {
                self.finish_replace(user_id, playlist_id, written).await?;
                Ok(true)
            }
        }
    }

    async fn finish_replace(
        &self,
        user_id: &str,
        playlist_id: &str,
        written: Written<()>,
    ) -> Result<(), SpotifyError> {
        match written {
            Written::Done(()) => {
                // Best effort: the rows are in, and opening the playlist links again.
                if let Err(error) = self
                    .playlists
                    .owned_by(user_id)
                    .link_library_copies(playlist_id)
                    .await
                {
                    tracing::warn!(%error, "imported playlist not linked to the library");
                }
                Ok(())
            }
            Written::Missing | Written::Refused => Err(SpotifyError::Store(format!(
                "playlist {playlist_id} is gone"
            ))),
        }
    }

    /// Store the picked provider image as the local cover. Answers false
    /// when a cover already exists.
    pub async fn set_imported_cover(
        &self,
        user_id: &str,
        playlist_id: &str,
        data: &[u8],
        content_type: &str,
    ) -> Result<bool, String> {
        if self
            .playlists
            .owned_by(user_id)
            .cover(playlist_id)
            .await
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Ok(false);
        }
        let cover = CoverImage {
            content_type: content_type.to_owned(),
            bytes: data.to_vec(),
        };
        match self
            .playlists
            .owned_by(user_id)
            .set_cover(playlist_id, cover)
            .await
            .map_err(|error| error.to_string())?
        {
            Written::Done(()) => Ok(true),
            Written::Missing | Written::Refused => Err(format!("playlist {playlist_id} is gone")),
        }
    }
}

/// One imported track as a playlist entry and the Spotify song it is.
pub(crate) fn source_entry(track: &ImportedTrack) -> SourceEntry {
    SourceEntry {
        song_id: track.song_id.clone(),
        album: track.album.clone(),
        entry: entry_for(track),
        album_pick: track.album_pick,
    }
}

/// One imported track as a playlist entry.
fn entry_for(track: &ImportedTrack) -> NewEntry {
    NewEntry {
        track_name: track.track_name.clone(),
        artist_name: track.artist_name.clone(),
        album_name: track.album_name.clone(),
        album_id: Some(track.album_id.clone()).filter(|id| !id.is_empty()),
        cover_url: track.cover_url.clone(),
        source_type: track.source_type.clone(),
        track_number: track
            .track_number
            .and_then(|number| i32::try_from(number).ok()),
        disc_number: track
            .disc_number
            .and_then(|number| i32::try_from(number).ok()),
        duration: track.duration.map(|secs| secs as f64),
        isrc: track.isrc.clone(),
        ..NewEntry::default()
    }
}
