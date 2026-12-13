//! ListenBrainz recommendations: the "Created for you" playlist list, one
//! playlist's tracks, and the recommended recordings those playlists are
//! made from.
//!
//! The playlist endpoints answer 404 for "nothing here yet" (a user with no
//! recommendations, a playlist that was replaced), which reads as an empty
//! answer, not a failure; so do the recommended recordings' 204 (none for the
//! user) and 404. Playlists come back as JSPF; the algorithm that made each
//! one sits in the MusicBrainz playlist extension as `source_patch`
//! (`weekly-jams`, `weekly-exploration`, ...). The wire shapes are in
//! [`models`](super::models).

use std::collections::HashMap;

use super::models::{
    PlaylistAnswer, PlaylistHeader, PlaylistTrack, RecommendationPlaylistsAnswer,
    RecordingMetadata, RecordingMetadataAnswer, RecordingRecommendationsAnswer,
};
use super::{ListenBrainzClient, ListenBrainzCredentials, RECORDING_BATCH};
use crate::{ProviderError, RequestPriority};

/// Recommended recordings asked for: `MAX_ITEMS_PER_GET`, the most one call
/// gives (ListenBrainz API docs, "Recommendations", read 2026-12-13).
const MAX_RECOMMENDED: &str = "1000";

/// One recommendation playlist made for a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecommendationPlaylist {
    /// Playlist id (the last segment of its identifier URL).
    pub playlist_id: String,
    /// The algorithm that made it, such as `weekly-jams`.
    pub source_patch: String,
    /// The playlist's full identifier URL on ListenBrainz.
    pub identifier: String,
    /// Creation date as ListenBrainz sends it, empty when absent.
    pub date: String,
}

/// One playlist with its header fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaylistPage {
    /// Playlist title, empty when absent.
    pub title: String,
    /// Creation date as ListenBrainz sends it, empty when absent.
    pub date: String,
    /// Tracks in playlist order.
    pub tracks: Vec<RecommendationTrack>,
}

/// One recommended track. Title and creator are required; a track missing
/// either is skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecommendationTrack {
    /// Track title.
    pub title: String,
    /// Credited artist.
    pub creator: String,
    /// Album title, empty when absent.
    pub album: String,
    /// Recording MBID, when the identifier carries one.
    pub recording_mbid: Option<String>,
    /// Artist MBIDs in credit order.
    pub artist_mbids: Vec<String>,
    /// Release the cover art comes from, when known.
    pub caa_release_mbid: Option<String>,
    /// Track length in milliseconds, when known.
    pub duration_ms: Option<i64>,
    /// The release group ListenBrainz places the recording on, when the
    /// read names it: a recording's lookup does, a playlist does not.
    pub release_group_mbid: Option<String>,
}

/// One recording ListenBrainz recommends to a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecommendedRecording {
    /// Recording MBID.
    pub recording_mbid: String,
    /// When the user last listened to it, unix seconds; `None` for never.
    pub last_heard: Option<i64>,
}

impl ListenBrainzClient {
    /// The recommendation playlists made for `username`
    /// (`GET /1/user/{user}/playlists/recommendations`).
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn recommendation_playlists(
        &self,
        username: &str,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<RecommendationPlaylist>, ProviderError> {
        if username.is_empty() {
            return Ok(Vec::new());
        }
        let request = self.get(
            &["1", "user", username, "playlists", "recommendations"],
            &[],
            creds,
        )?;
        let answer = self
            .read::<RecommendationPlaylistsAnswer>(request, priority)
            .await;
        let Some(answer) = absent_on_404(answer)? else {
            return Ok(Vec::new());
        };
        Ok(answer
            .playlists
            .into_iter()
            .filter_map(|entry| playlist_header(entry.playlist))
            .collect())
    }

    /// One playlist's tracks (`GET /1/playlist/{id}`). A missing playlist
    /// reads as no tracks.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn playlist_tracks(
        &self,
        playlist_id: &str,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<RecommendationTrack>, ProviderError> {
        Ok(self.playlist(playlist_id, creds, priority).await?.tracks)
    }

    /// One playlist with its title and date (`GET /1/playlist/{id}`). A
    /// missing playlist reads as an empty page.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn playlist(
        &self,
        playlist_id: &str,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<PlaylistPage, ProviderError> {
        if playlist_id.is_empty() {
            return Ok(PlaylistPage::default());
        }
        let request = self.get(&["1", "playlist", playlist_id], &[], creds)?;
        let answer = self.read::<PlaylistAnswer>(request, priority).await;
        let Some(answer) = absent_on_404(answer)? else {
            return Ok(PlaylistPage::default());
        };
        let playlist = answer.playlist;
        Ok(PlaylistPage {
            title: playlist.title.unwrap_or_default(),
            date: playlist.date.unwrap_or_default(),
            tracks: playlist
                .track
                .unwrap_or_default()
                .into_iter()
                .filter_map(recommendation_track)
                .collect(),
        })
    }

    /// The recordings ListenBrainz recommends to `username`, best first
    /// (`GET /1/cf/recommendation/user/{user}/recording`), as many as one
    /// call gives. One whose listen time does not read is left out: it is
    /// not known to be new to the person.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn recommended_recordings(
        &self,
        username: &str,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<RecommendedRecording>, ProviderError> {
        if username.is_empty() {
            return Ok(Vec::new());
        }
        let request = self.get(
            &["1", "cf", "recommendation", "user", username, "recording"],
            &[("count", MAX_RECOMMENDED)],
            creds,
        )?;
        let answer = self
            .read::<RecordingRecommendationsAnswer>(request, priority)
            .await;
        let Some(answer) = absent_on_404(answer)? else {
            return Ok(Vec::new());
        };
        Ok(answer
            .payload
            .mbids
            .into_iter()
            .filter_map(|row| {
                let last_heard = match row.latest_listened_at {
                    Some(at) => Some(super::iso_seconds(&at)?),
                    None => None,
                };
                Some(RecommendedRecording {
                    recording_mbid: row.recording_mbid,
                    last_heard,
                })
            })
            .collect())
    }

    /// Recording MBIDs to their tracks, each on the release group
    /// ListenBrainz places it on (`POST /1/metadata/recording/` with
    /// `inc=artist release`). One without a title, a credit or a release is
    /// left out.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn recording_tracks(
        &self,
        recording_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, RecommendationTrack>, ProviderError> {
        Ok(self
            .recording_metadata(recording_mbids, "artist release", creds, priority)
            .await?
            .into_iter()
            .filter_map(|(mbid, metadata)| {
                let track = recording_track(mbid.clone(), metadata)?;
                Some((mbid, track))
            })
            .collect())
    }

    /// Recording MBIDs to their metadata under `inc` (`POST
    /// /1/metadata/recording/`). Input dedupes, wire calls batch at
    /// [`RECORDING_BATCH`], and only MBIDs asked for and answered are kept.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub(super) async fn recording_metadata(
        &self,
        recording_mbids: &[String],
        inc: &str,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<RecordingMetadataAnswer, ProviderError> {
        let mut unique: Vec<&str> = recording_mbids
            .iter()
            .map(String::as_str)
            .filter(|mbid| !mbid.is_empty())
            .collect();
        unique.sort_unstable();
        unique.dedup();
        let mut found = RecordingMetadataAnswer::new();
        for batch in unique.chunks(RECORDING_BATCH) {
            let body = serde_json::json!({"recording_mbids": batch, "inc": inc});
            let request = self.post(&["1", "metadata", "recording"], &body, creds)?;
            // A read sent as POST: sending it twice is safe.
            let request = request.trailing_slash().idempotent(true);
            let Some(mut answer) = self
                .read_unconfirmed::<RecordingMetadataAnswer>(request, priority)
                .await?
            else {
                continue;
            };
            found.extend(batch.iter().filter_map(|mbid| answer.remove_entry(*mbid)));
        }
        Ok(found)
    }
}

/// A 404 here means "nothing here yet", the same as an empty answer.
fn absent_on_404<T>(read: Result<Option<T>, ProviderError>) -> Result<Option<T>, ProviderError> {
    match read {
        Err(ProviderError::NotFound { .. }) => Ok(None),
        other => other,
    }
}

/// Id and algorithm of one playlist header. No usable id means skip.
fn playlist_header(playlist: PlaylistHeader) -> Option<RecommendationPlaylist> {
    let identifier = playlist.identifier?;
    let playlist_id = identifier.rsplit('/').next()?.trim().to_owned();
    if playlist_id.is_empty() {
        return None;
    }
    let source_patch = playlist
        .extension
        .and_then(|extension| extension.musicbrainz)
        .and_then(|extension| extension.additional_metadata)
        .and_then(|metadata| metadata.algorithm_metadata)
        .and_then(|algorithm| algorithm.source_patch)
        .unwrap_or_default();
    Some(RecommendationPlaylist {
        playlist_id,
        source_patch,
        identifier,
        date: playlist.date.unwrap_or_default(),
    })
}

/// One JSPF track.
fn recommendation_track(track: PlaylistTrack) -> Option<RecommendationTrack> {
    let recording_mbid = track
        .identifier
        .iter()
        .find(|identifier| identifier.contains("recording/"))
        .and_then(|identifier| identifier.rsplit('/').next())
        .filter(|mbid| !mbid.is_empty())
        .map(str::to_owned);
    let metadata = track
        .extension
        .and_then(|extension| extension.musicbrainz)
        .and_then(|extension| extension.additional_metadata);
    let (artists, caa_release_mbid) = metadata.map_or((None, None), |metadata| {
        (metadata.artists, metadata.caa_release_mbid)
    });
    Some(RecommendationTrack {
        title: track.title?,
        creator: track.creator?,
        album: track.album.unwrap_or_default(),
        recording_mbid,
        artist_mbids: artists
            .unwrap_or_default()
            .into_iter()
            .filter_map(|artist| artist.artist_mbid)
            .collect(),
        caa_release_mbid,
        duration_ms: track.duration.filter(|ms| *ms > 0),
        release_group_mbid: None,
    })
}

/// One recording's metadata as a track. No title, credit or release means
/// skip.
fn recording_track(
    recording_mbid: String,
    metadata: RecordingMetadata,
) -> Option<RecommendationTrack> {
    let artist = metadata.artist?;
    let release = metadata.release?;
    Some(RecommendationTrack {
        title: metadata.recording?.name?,
        creator: artist.name?,
        album: release.name.unwrap_or_default(),
        recording_mbid: Some(recording_mbid),
        artist_mbids: artist
            .artists
            .unwrap_or_default()
            .into_iter()
            .filter_map(|artist| artist.artist_mbid)
            .collect(),
        caa_release_mbid: None,
        duration_ms: None,
        release_group_mbid: Some(release.release_group_mbid),
    })
}
