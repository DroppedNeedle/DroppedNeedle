//! A person's own ListenBrainz playlists, imported: the ones they made and
//! the ones they edit are listed, private ones too, and one becomes a
//! playlist here with its name and its songs in order. Each song keeps its
//! recording and, where ListenBrainz places it, its album, so library copies
//! link straight away and Request missing can ask for the albums not held.
//! The "Created for you" playlists are not listed: the Weekly Mix reads those.
//!
//! A list or an import is the caller's own press, so its reads go at
//! [`RequestPriority::UserInitiated`]. A list costs one call for each kind
//! (another per 100 playlists past the first 100); an import or re-import
//! costs one for the playlist and one per 300 songs whose album ListenBrainz
//! was not asked for before, since those answers are cached. Re-importing a
//! playlist already imported replaces its songs in place in one transaction
//! while keeping its id, custom name, folder placement, sharing, and cover;
//! every ListenBrainz read completes before SQLite is touched so an upstream
//! failure never wipes an existing playlist.

use std::collections::HashMap;

use droppedneedle_catalog::collections::store::playlists::{NewEntry, SourceAlbum, SourceEntry};
use droppedneedle_catalog::metadata::clean_recording;
use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
use droppedneedle_providers::listenbrainz::playlists::RecommendationTrack;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::{ProviderError, RequestPriority};

use super::{PersonalMixBuilder, store_fault};
use crate::requests::error::RequestsError;
use crate::requests::models::{ListenBrainzPlaylist, ListenBrainzPlaylistsResponse};
use crate::requests::sql;
use crate::requests::sqlite::read;

/// What marks a playlist imported from ListenBrainz, before its id.
pub const SOURCE_REF_PREFIX: &str = "listenbrainz:";
/// The name a playlist with no title gets.
const UNTITLED: &str = "ListenBrainz playlist";
/// Longest name kept, in bytes: the playlists' own limit.
const MAX_NAME_BYTES: usize = 200;
/// Every read here is a person's press.
const PRIORITY: RequestPriority = RequestPriority::UserInitiated;

impl PersonalMixBuilder {
    /// The caller's ListenBrainz playlists, each with the playlist here it
    /// became when it was imported.
    ///
    /// # Errors
    ///
    /// Invalid input while ListenBrainz is off or not linked, conflict when
    /// ListenBrainz rejected the caller's token, unavailable when it did not
    /// answer, or the database's failure.
    pub async fn listenbrainz_playlists(
        &self,
        user_id: &str,
    ) -> Result<ListenBrainzPlaylistsResponse, RequestsError> {
        let creds = self.reader(user_id).await?;
        let listed = self
            .sources
            .user_playlists(&creds, PRIORITY)
            .await
            .map_err(provider_error)?;
        let user = user_id.to_owned();
        let imported: HashMap<String, String> = read(
            &self.requests.library,
            "mix.listenbrainz_imports",
            move |conn| {
                conn.prepare_cached(sql::LISTENBRAINZ_IMPORTS.text())?
                    .query_map([user], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect()
            },
        )
        .await?;
        Ok(ListenBrainzPlaylistsResponse {
            playlists: listed
                .into_iter()
                .map(|playlist| ListenBrainzPlaylist {
                    imported_as: imported.get(&source_ref(&playlist.playlist_id)).cloned(),
                    id: playlist.playlist_id,
                    title: playlist.title,
                    creator: playlist.creator,
                })
                .collect(),
        })
    }

    /// Import or re-import ListenBrainz playlist `playlist_id` for `user_id`.
    /// When the playlist was already imported, its entries are replaced in
    /// place while keeping its id, custom name, folder placement, sharing,
    /// and cover.
    ///
    /// # Errors
    ///
    /// Invalid input for an id that is no MBID, while ListenBrainz is off
    /// or not linked, or for a playlist that is missing, private, or has no
    /// songs to import; conflict when ListenBrainz rejected the caller's
    /// token; unavailable when ListenBrainz did not answer; or the
    /// database's failure.
    pub async fn import_listenbrainz_playlist(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<String, RequestsError> {
        let Some(playlist_id) = clean_mbid(playlist_id) else {
            return Err(invalid("That isn't a ListenBrainz playlist id"));
        };
        let source_ref = source_ref(&playlist_id);
        let creds = self.reader(user_id).await?;
        // Complete all ListenBrainz reads before touching SQLite so an
        // upstream failure or 404 never wipes an existing playlist on re-import.
        let Some(page) = self
            .sources
            .playlist(&playlist_id, &creds, PRIORITY)
            .await
            .map_err(provider_error)?
        else {
            return Err(invalid(
                "That ListenBrainz playlist was not found or is private",
            ));
        };
        if page.tracks.is_empty() {
            return Err(invalid("That ListenBrainz playlist has no songs to import"));
        }
        let entries = self
            .entries(&page.tracks, &creds, PRIORITY)
            .await
            .map_err(provider_error)?;
        let playlists = self.playlists.owned_by(user_id);
        let id = playlists
            .upsert_from_source(name(&page.title), &source_ref, entries)
            .await
            .map_err(store_fault)?;
        // Best effort: the rows are in, and opening the playlist links again.
        if let Err(error) = playlists.link_library_copies(&id).await {
            tracing::warn!(%error, playlist_id = %id, "imported listenbrainz playlist not linked to the library");
        }
        Ok(id)
    }

    /// The songs ListenBrainz playlist `playlist_id` holds now, for a sync
    /// of `user_id`'s: one call for the playlist and one per 300 songs not
    /// asked about before. ListenBrainz names a song by its recording; one
    /// without cannot be told apart from the songs already taken and is
    /// left out.
    pub(crate) async fn synced_songs(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<Vec<SourceEntry>, SyncReadError> {
        const PRIORITY: RequestPriority = RequestPriority::BackgroundSync;
        let creds = self
            .sources
            .identity(user_id)
            .await
            .ok_or(SyncReadError::NotLinked)?;
        let page = self
            .sources
            .playlist(playlist_id, &creds, PRIORITY)
            .await
            .map_err(SyncReadError::Provider)?
            .ok_or(SyncReadError::Gone)?;
        let entries = self
            .entries(&page.tracks, &creds, PRIORITY)
            .await
            .map_err(SyncReadError::Provider)?;
        Ok(entries
            .into_iter()
            .filter_map(|entry| {
                Some(SourceEntry {
                    song_id: entry.recording_mbid.clone()?,
                    album: SourceAlbum {
                        title: entry.album_name.clone(),
                        ..SourceAlbum::default()
                    },
                    entry,
                })
            })
            .collect())
    }

    /// Whether ListenBrainz may be read on this server.
    pub(crate) fn reads_on(&self) -> bool {
        self.sources.reads_on()
    }

    /// Whether `user_id` has connected ListenBrainz.
    pub(crate) async fn linked(&self, user_id: &str) -> bool {
        self.sources.identity(user_id).await.is_some()
    }

    /// `tracks` as entries, each on the album ListenBrainz places it on.
    async fn entries(
        &self,
        tracks: &[RecommendationTrack],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<NewEntry>, ProviderError> {
        let recordings: Vec<String> = tracks
            .iter()
            .filter_map(|track| track.recording_mbid.as_deref().and_then(clean_recording))
            .collect();
        let groups = if recordings.is_empty() {
            HashMap::new()
        } else {
            self.sources
                .release_groups(&recordings, creds, priority)
                .await?
        };
        Ok(tracks.iter().map(|track| entry(track, &groups)).collect())
    }

    /// The caller's ListenBrainz link, while ListenBrainz may be read.
    async fn reader(&self, user_id: &str) -> Result<ListenBrainzCredentials, RequestsError> {
        if !self.sources.reads_on() {
            return Err(invalid("ListenBrainz is turned off on this server"));
        }
        self.sources
            .identity(user_id)
            .await
            .ok_or_else(|| invalid("Connect ListenBrainz first"))
    }
}

/// Why a sync's read of a ListenBrainz playlist gave no songs.
#[derive(Debug)]
pub(crate) enum SyncReadError {
    /// The owner has not connected ListenBrainz.
    NotLinked,
    /// The playlist is gone, or private to someone else now.
    Gone,
    /// ListenBrainz refused or did not answer.
    Provider(ProviderError),
}

/// The source ref of ListenBrainz playlist `playlist_id`.
fn source_ref(playlist_id: &str) -> String {
    format!("{SOURCE_REF_PREFIX}{}", playlist_id.to_ascii_lowercase())
}

/// Validate and normalize one MBID to lowercase; `None` when malformed.
fn clean_mbid(value: &str) -> Option<String> {
    let trimmed = value.trim();
    is_valid_mbid(trimmed).then(|| trimmed.to_ascii_lowercase())
}

/// `title` trimmed and cut to the playlists' limit at a character, or the
/// name an untitled playlist gets.
fn name(title: &str) -> &str {
    let title = title.trim();
    let mut end = title.len().min(MAX_NAME_BYTES);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    match title[..end].trim_end() {
        "" => UNTITLED,
        kept => kept,
    }
}

/// One ListenBrainz song as an entry with no source yet: the link pass
/// points it at the library by its recording or album.
fn entry(track: &RecommendationTrack, groups: &HashMap<String, String>) -> NewEntry {
    let recording_mbid = track.recording_mbid.as_deref().and_then(clean_recording);
    let group = recording_mbid
        .as_deref()
        .and_then(|recording| groups.get(recording))
        .and_then(|mbid| clean_mbid(mbid));
    let artist_id = track.artist_mbids.first().and_then(|mbid| clean_mbid(mbid));
    NewEntry {
        track_name: track.title.clone(),
        artist_name: track.creator.clone(),
        album_name: track.album.clone(),
        album_id: group.clone(),
        artist_id,
        cover_url: group.map(|group| format!("/api/v3/covers/release-group/{group}?size=250")),
        duration: track.duration_ms.map(|ms| ms as f64 / 1000.0),
        recording_mbid,
        ..NewEntry::default()
    }
}

/// A user-safe refusal.
fn invalid(message: &str) -> RequestsError {
    RequestsError::InvalidInput {
        message: message.to_owned(),
    }
}

/// Map a typed provider failure: rejected credentials tell the caller to check
/// their ListenBrainz link; outages keep the provider key and `Retry-After`.
fn provider_error(error: ProviderError) -> RequestsError {
    match error {
        ProviderError::Unauthorized { .. }
        | ProviderError::Rejected { .. }
        | ProviderError::Forbidden { .. } => RequestsError::Conflict {
            message: "ListenBrainz rejected your token. Check your ListenBrainz link in Profile."
                .to_owned(),
        },
        other => RequestsError::Unavailable {
            provider: other.source(),
            retry_after: other.retry_after_secs(),
            cause: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_trimmed_cut_at_a_character_or_untitled() {
        assert_eq!(name("  Road trip "), "Road trip");
        assert_eq!(name("   "), UNTITLED);
        let long = format!("{}é", "a".repeat(MAX_NAME_BYTES - 1));
        assert_eq!(name(&long), "a".repeat(MAX_NAME_BYTES - 1));
    }
}
