//! The override for the compilation rule: a person keeps a song the sync
//! moved to the artist's own album on the album Spotify lists it on.
//!
//! The entry goes back to Spotify's album, the release group that album is
//! by proof (through the cached resolver), or none, and the song's row
//! records that a person kept it there, so the rule never moves it again.
//! The request the sync filed for the song on the moved album is withdrawn,
//! as the owner's own ask, while it still waits (for approval, or in the
//! queue) and nobody else asked for it; one that has started, one someone
//! else waits for, or an album request that also covers another of the
//! playlist's songs is left alone. The song is opened again so the next
//! pass asks for it on Spotify's album.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use droppedneedle_auth::Principal;
use droppedneedle_catalog::collections::models::{AlbumPick, FiledKind, SourceAlbumKind};
use droppedneedle_catalog::collections::store::playlists::{
    ManualAlbumMatch, ManualAlbumOutcome, ManualAlbumWritten, MatchEntry, MatchScope,
};
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_catalog::metadata::error::CatalogError;
use droppedneedle_kernel::text::first_artist;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::musicbrainz::is_valid_mbid;

use super::models::{AlbumMatchBody, AlbumMatchResult, AlbumMatchScope};
use super::{PlaylistSyncError, SpotifySync};
use crate::imports::spotify_albums::{SpotifyAlbum, title_key};
use crate::requests::models::RequestKind;
use crate::requests::service::RequestsService;

/// Whether `id` is safe to store as a Spotify album id.
fn is_spotify_album_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The Spotify album id an album-scoped match saves as the owner's override,
/// when the clicked entry is non-compilation.
fn override_album_id(written: &ManualAlbumWritten, scope: MatchScope) -> Option<&str> {
    let compilation = written.album_kind == Some(SourceAlbumKind::Compilation)
        || title_key(&written.album_artist) == "various artists";
    if scope != MatchScope::Album || compilation {
        return None;
    }
    written
        .source_album_id
        .as_deref()
        .filter(|id| is_spotify_album_id(id))
}

/// A song put back on the album Spotify lists it on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SpotifyAlbumKept {
    /// The release group Spotify's album is, when something proves one;
    /// none shows "No album found yet" until a look finds it.
    pub album_id: Option<String>,
    /// The sync's request for the moved album was cancelled.
    pub cancelled: bool,
}

impl SpotifySync {
    /// Keep the song of `entry_id` on `playlist_id` on Spotify's album, for
    /// the playlist's owner.
    pub async fn keep_spotify_album(
        &self,
        caller: &Principal,
        playlist_id: &str,
        entry_id: &str,
    ) -> Result<SpotifyAlbumKept, PlaylistSyncError> {
        self.playlist_for(caller, playlist_id, false).await?;
        let moved = self
            .playlists
            .moved_song(playlist_id, entry_id)
            .await?
            .ok_or(PlaylistSyncError::NotMoved)?;
        let mut album = SpotifyAlbum {
            title: moved.album.title.clone(),
            artist: moved.album.artist.clone(),
            kind: moved.album.kind.map(|kind| kind.as_str().to_owned()),
            total_tracks: moved.album.tracks,
            songs: Default::default(),
            isrcs: Default::default(),
        };
        if let Some(source) = &moved.album.source_id {
            for (title, isrc) in self
                .playlists
                .source_album_songs(playlist_id, source)
                .await?
            {
                if !title.trim().is_empty() {
                    album.songs.insert(title);
                }
                if let Some(isrc) = isrc {
                    album.add_isrc(&isrc);
                }
            }
        }
        // MusicBrainz down leaves the album for the walk's next look.
        let group = match self
            .resolver
            .resolve_for(
                moved.album.source_id.as_deref(),
                &album,
                RequestPriority::UserInitiated,
            )
            .await
        {
            Ok(group) => group,
            Err(error) => {
                tracing::warn!(%error, "spotify album not looked up for a kept song");
                None
            }
        };
        if !self
            .playlists
            .keep_source_album(playlist_id, &moved, entry_id, group.as_deref())
            .await?
        {
            return Err(PlaylistSyncError::EntryChanged);
        }
        let filed = moved.filed.clone().filter(|_| !moved.filed_shared);
        let cancelled = match filed {
            Some((FiledKind::Album, key)) => {
                self.cancel_waiting(caller, RequestKind::Album, &key).await
            }
            Some((FiledKind::Track, key)) => {
                self.cancel_waiting(caller, RequestKind::Track, &key).await
            }
            None => false,
        };
        if let Err(error) = self.store.wake(playlist_id).await {
            tracing::warn!(%error, "spotify sync not woken after a kept album");
        }
        Ok(SpotifyAlbumKept {
            album_id: group,
            cancelled,
        })
    }

    /// Match playlist `playlist_id`'s missing entry `entry_id` to the
    /// release group `body.release_group_mbid`, for the playlist's owner.
    /// With [`AlbumMatchScope::Album`] on a non-compilation Spotify-sourced
    /// entry, the match is saved for the owner's account and applies to the
    /// album across their playlists, imports and sync passes.
    pub async fn match_album(
        &self,
        caller: &Principal,
        playlist_id: &str,
        entry_id: &str,
        body: &AlbumMatchBody,
    ) -> Result<AlbumMatchResult, PlaylistSyncError> {
        let (owner, _) = self.playlist_for(caller, playlist_id, false).await?;
        let group = body.release_group_mbid.trim().to_ascii_lowercase();
        if !is_valid_mbid(&group) {
            return Err(PlaylistSyncError::InvalidInput(
                "Paste a valid MusicBrainz release-group MBID.".to_owned(),
            ));
        }
        let view = LibraryView::mine(caller);
        let basic = self
            .catalog
            .album_basic(&view, &group)
            .await
            .map_err(|error| match error {
                CatalogError::Invalid(message) => PlaylistSyncError::InvalidInput(message),
                CatalogError::NotFound | CatalogError::Missing(_) => {
                    PlaylistSyncError::InvalidInput(
                        "No MusicBrainz album matched that ID.".to_owned(),
                    )
                }
                CatalogError::Unavailable(provider) => PlaylistSyncError::Unavailable(provider),
                CatalogError::Internal(cause) => PlaylistSyncError::Internal(cause),
            })?;
        let album_title = basic.title;
        let scope = match body.scope {
            AlbumMatchScope::Album => MatchScope::Album,
            AlbumMatchScope::Entry => MatchScope::Entry,
        };
        let overrides = self.overrides.clone();
        let user_id = caller.user_id().to_owned();
        let override_group = group.clone();
        let override_title = album_title.clone();
        let outcome = self
            .playlists
            .match_manual_album(
                caller.user_id(),
                playlist_id,
                entry_id,
                ManualAlbumMatch {
                    group: &group,
                    album_title: &album_title,
                    scope,
                },
                move |tx, written| {
                    if let Some(spotify_album_id) = override_album_id(written, scope) {
                        overrides.upsert_in_tx(
                            tx,
                            &user_id,
                            spotify_album_id,
                            &override_group,
                            &override_title,
                        )?;
                    }
                    Ok(())
                },
            )
            .await?;
        let written = match outcome {
            ManualAlbumOutcome::Missing => return Err(PlaylistSyncError::NotFound),
            ManualAlbumOutcome::EntryChanged => return Err(PlaylistSyncError::EntryChanged),
            ManualAlbumOutcome::NotManual => return Err(PlaylistSyncError::NotManual),
            ManualAlbumOutcome::Done(written) => written,
        };
        let scope_saved = override_album_id(&written, scope).is_some();
        let cancelled = self
            .withdraw_orphaned(caller, &written.orphaned_requests)
            .await;
        let linked = match self
            .playlists
            .owned_by(&owner)
            .link_library_copies(playlist_id)
            .await
        {
            Ok(linked) => linked,
            Err(error) => {
                tracing::warn!(%error, "matched playlist not linked to the library");
                0
            }
        };
        self.wake_playlists(&written.updated_playlists).await;
        Ok(AlbumMatchResult {
            album_id: Some(group),
            album_name: Some(written.album_name).filter(|name| !name.trim().is_empty()),
            updated_entries: written.updated_entries,
            updated_playlists: count(written.updated_playlists.len()),
            linked: count(linked),
            cancelled,
            scope_saved,
        })
    }

    /// Clear the manual album match on playlist `playlist_id`'s entry
    /// `entry_id` for its owner, deleting their saved Spotify album override
    /// when one exists and re-resolving the album automatically at user
    /// priority.
    pub async fn clear_album_match(
        &self,
        caller: &Principal,
        playlist_id: &str,
        entry_id: &str,
    ) -> Result<AlbumMatchResult, PlaylistSyncError> {
        let (owner, _) = self.playlist_for(caller, playlist_id, false).await?;
        let Some(entry) = self.playlists.match_entry(playlist_id, entry_id).await? else {
            return Err(PlaylistSyncError::NotFound);
        };
        if !entry.missing {
            return Err(PlaylistSyncError::EntryChanged);
        }
        if entry.source_song_id.is_some() && entry.album_pick != Some(AlbumPick::Manual) {
            return Err(PlaylistSyncError::NotManual);
        }
        let spotify_album_id = entry
            .album_source_id
            .as_deref()
            .filter(|id| is_spotify_album_id(id));
        let override_match = match spotify_album_id {
            Some(id) => {
                let mut overrides = self
                    .overrides
                    .get_many(caller.user_id(), &[id.to_owned()])
                    .await?;
                overrides.remove(id)
            }
            None => None,
        };
        let override_group = override_match.map(|over| over.release_group_mbid);
        let has_override = override_group.is_some();
        let resolved = self.resolve_automatic(playlist_id, &entry).await;
        let overrides = self.overrides.clone();
        let user_id = caller.user_id().to_owned();
        let override_album = spotify_album_id.map(str::to_owned);
        let outcome = self
            .playlists
            .clear_manual_album(
                caller.user_id(),
                playlist_id,
                entry_id,
                resolved.as_deref(),
                override_group.as_deref(),
                move |tx, _written| {
                    if has_override && let Some(spotify_album_id) = override_album.as_deref() {
                        overrides.delete_in_tx(tx, &user_id, spotify_album_id)?;
                    }
                    Ok(())
                },
            )
            .await?;
        let written = match outcome {
            ManualAlbumOutcome::Missing => return Err(PlaylistSyncError::NotFound),
            ManualAlbumOutcome::EntryChanged => return Err(PlaylistSyncError::EntryChanged),
            ManualAlbumOutcome::NotManual => return Err(PlaylistSyncError::NotManual),
            ManualAlbumOutcome::Done(written) => written,
        };
        let cancelled = self
            .withdraw_orphaned(caller, &written.orphaned_requests)
            .await;
        let linked = match self
            .playlists
            .owned_by(&owner)
            .link_library_copies(playlist_id)
            .await
        {
            Ok(linked) => linked,
            Err(error) => {
                tracing::warn!(%error, "cleared playlist not linked to the library");
                0
            }
        };
        self.wake_playlists(&written.updated_playlists).await;
        Ok(AlbumMatchResult {
            album_id: resolved,
            album_name: Some(written.album_name).filter(|name| !name.trim().is_empty()),
            updated_entries: written.updated_entries,
            updated_playlists: count(written.updated_playlists.len()),
            linked: count(linked),
            cancelled,
            scope_saved: false,
        })
    }

    /// Re-resolve the album of a cleared entry through the cached resolver
    /// at user priority; a MusicBrainz outage degrades to none.
    async fn resolve_automatic(&self, playlist_id: &str, entry: &MatchEntry) -> Option<String> {
        let album = if entry.source_song_id.is_some() {
            let title = entry.album_title.clone().unwrap_or_default();
            let artist = entry.album_artist.clone().unwrap_or_default();
            let mut album = SpotifyAlbum {
                title,
                artist: if artist.is_empty() {
                    first_artist(&entry.artist_name)
                } else {
                    artist
                },
                kind: entry.album_kind.map(|kind| kind.as_str().to_owned()),
                total_tracks: entry.album_tracks,
                songs: Default::default(),
                isrcs: Default::default(),
            };
            if let Some(source_id) = entry.album_source_id.as_deref() {
                match self
                    .playlists
                    .source_album_songs(playlist_id, source_id)
                    .await
                {
                    Ok(songs) => {
                        for (title, isrc) in songs {
                            if !title.trim().is_empty() {
                                album.songs.insert(title);
                            }
                            if let Some(isrc) = isrc {
                                album.add_isrc(&isrc);
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "album songs not read for a cleared match");
                    }
                }
            }
            if album.songs.is_empty() && !entry.track_name.trim().is_empty() {
                album.songs.insert(entry.track_name.clone());
            }
            if let Some(isrc) = entry.isrc.as_deref() {
                album.add_isrc(isrc);
            }
            album
        } else {
            let mut album = SpotifyAlbum {
                title: entry.album_name.clone(),
                artist: first_artist(&entry.artist_name),
                kind: None,
                total_tracks: None,
                songs: Default::default(),
                isrcs: Default::default(),
            };
            if !entry.track_name.trim().is_empty() {
                album.songs.insert(entry.track_name.clone());
            }
            if let Some(isrc) = entry.isrc.as_deref() {
                album.add_isrc(isrc);
            }
            album
        };
        match self
            .resolver
            .resolve_for(
                entry.album_source_id.as_deref(),
                &album,
                RequestPriority::UserInitiated,
            )
            .await
        {
            Ok(group) => group,
            Err(error) => {
                tracing::warn!(%error, "spotify album not re-resolved when clearing a manual match");
                None
            }
        }
    }

    /// Withdraw each orphaned waiting request; answers whether any was.
    async fn withdraw_orphaned(&self, owner: &Principal, orphaned: &[(FiledKind, String)]) -> bool {
        let mut cancelled = false;
        for (kind, key) in orphaned {
            let kind = match kind {
                FiledKind::Album => RequestKind::Album,
                FiledKind::Track => RequestKind::Track,
            };
            if self.cancel_waiting(owner, kind, key).await {
                cancelled = true;
            }
        }
        cancelled
    }

    /// Wake the sync passes of the playlists a match or clear updated.
    async fn wake_playlists(&self, playlist_ids: &[String]) {
        for playlist_id in playlist_ids {
            if let Err(error) = self.store.wake(playlist_id).await {
                tracing::warn!(%error, "spotify sync not woken after an album match");
            }
        }
    }

    /// Withdraw the owner's ask of `kind` for `key` while the request still
    /// waits for approval or in the queue and nobody else asked for it; one
    /// that has started is left alone. Answers whether the ask was
    /// withdrawn.
    async fn cancel_waiting(&self, owner: &Principal, kind: RequestKind, key: &str) -> bool {
        match RequestsService::new(&self.requests)
            .withdraw_ask(owner, key, kind)
            .await
        {
            Ok(decided) => decided.applied(),
            Err(error) => {
                tracing::warn!(?error, "the moved album's request was not cancelled");
                false
            }
        }
    }
}
