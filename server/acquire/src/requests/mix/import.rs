//! A person's own ListenBrainz playlists, imported: the ones they made and
//! the ones they edit are listed, private ones too, and one becomes a
//! playlist here with its name and its songs in order. Each song keeps its
//! recording and, where ListenBrainz places it, its album, so the link pass
//! points it at the library's copy and Request missing can ask for the
//! album. The "Created for you" playlists are not listed: the Weekly Mix
//! reads those.
//!
//! A list or an import is the caller's own press, so its reads go at
//! [`RequestPriority::UserInitiated`]. A list costs one call for each kind
//! (another per 100 playlists past the first 100); an import costs one for
//! the playlist and one per 300 songs whose album ListenBrainz was not
//! asked for before, since those answers are cached. A playlist imported
//! before answers the playlist it became, with no call.

use std::collections::HashMap;

use droppedneedle_catalog::collections::store::playlists::{NewEntry, Written};
use droppedneedle_catalog::metadata::clean_recording;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
use droppedneedle_providers::listenbrainz::playlists::RecommendationTrack;
use droppedneedle_providers::musicbrainz::is_valid_mbid;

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
    /// Invalid input while ListenBrainz is off or not linked, unavailable
    /// when it did not answer, or the database's failure.
    pub async fn listenbrainz_playlists(
        &self,
        user_id: &str,
    ) -> Result<ListenBrainzPlaylistsResponse, RequestsError> {
        let creds = self.reader(user_id).await?;
        let listed = self
            .sources
            .user_playlists(&creds, PRIORITY)
            .await
            .map_err(unanswered)?;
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

    /// The playlist ListenBrainz playlist `playlist_id` becomes for
    /// `user_id`: the one it became before, or a new one.
    ///
    /// # Errors
    ///
    /// Invalid input for an id that is no MBID, while ListenBrainz is off
    /// or not linked, or for a playlist with no songs the caller can read;
    /// unavailable when ListenBrainz did not answer; or the database's
    /// failure.
    pub async fn import_listenbrainz_playlist(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<String, RequestsError> {
        if !is_valid_mbid(playlist_id) {
            return Err(invalid("That isn't a ListenBrainz playlist id"));
        }
        let source_ref = source_ref(playlist_id);
        let playlists = self.playlists.owned_by(user_id);
        if let Some(id) = playlists
            .find_by_source(&source_ref)
            .await
            .map_err(store_fault)?
        {
            return Ok(id);
        }
        let creds = self.reader(user_id).await?;
        let page = self
            .sources
            .playlist(playlist_id, &creds, PRIORITY)
            .await
            .map_err(unanswered)?;
        // ListenBrainz answers a playlist that is gone, or private to
        // someone else, as not found, which reads as empty.
        if page.tracks.is_empty() {
            return Err(invalid(
                "That ListenBrainz playlist has no songs you can import",
            ));
        }
        let recordings: Vec<String> = page
            .tracks
            .iter()
            .filter_map(|track| track.recording_mbid.clone())
            .collect();
        let groups = self
            .sources
            .release_groups(&recordings, &creds, PRIORITY)
            .await
            .map_err(unanswered)?;
        let Some(id) = playlists
            .create(name(&page.title), Some(&source_ref))
            .await
            .map_err(store_fault)?
        else {
            // A press at the same time made it first.
            return playlists
                .find_by_source(&source_ref)
                .await
                .map_err(store_fault)?
                .ok_or_else(|| RequestsError::internal(&"imported playlist vanished on create"));
        };
        let entries = page
            .tracks
            .iter()
            .map(|track| entry(track, &groups))
            .collect();
        match playlists
            .songs()
            .insert(&id, None, entries)
            .await
            .map_err(store_fault)?
        {
            Written::Done(_) => Ok(id),
            Written::Missing | Written::Refused => Err(RequestsError::internal(
                &"imported playlist deleted mid-import",
            )),
        }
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

/// The source ref of ListenBrainz playlist `playlist_id`.
fn source_ref(playlist_id: &str) -> String {
    format!("{SOURCE_REF_PREFIX}{}", playlist_id.to_ascii_lowercase())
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
    let group = track
        .recording_mbid
        .as_ref()
        .and_then(|recording| groups.get(recording));
    NewEntry {
        track_name: track.title.clone(),
        artist_name: track.creator.clone(),
        album_name: track.album.clone(),
        album_id: group.cloned(),
        artist_id: track.artist_mbids.first().cloned(),
        cover_url: group.map(|group| format!("/api/v3/covers/release-group/{group}?size=250")),
        duration: track.duration_ms.map(|ms| ms as f64 / 1000.0),
        recording_mbid: track.recording_mbid.as_deref().and_then(clean_recording),
        ..NewEntry::default()
    }
}

/// A user-safe refusal.
fn invalid(message: &str) -> RequestsError {
    RequestsError::InvalidInput {
        message: message.to_owned(),
    }
}

/// ListenBrainz did not answer; the cause is for the log.
fn unanswered(cause: String) -> RequestsError {
    RequestsError::Unavailable {
        provider: "listenbrainz",
        cause,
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
