//! What a track sounds like, for the sound bench. Open to every signed-in
//! user, as the track is catalog data; both answer only while an admin has
//! sound analysis on, and refuse with their own code while its settings
//! cannot be read.
//!
//! - `GET /library/tracks/{id}/similar`: the library tracks that sound
//!   most like it, nearest first, each with its distance, a closeness word
//!   and the tags it shares with the track.
//! - `GET /library/tracks/{id}/sound`: the track's 200 stored measures, as
//!   stored.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use droppedneedle_auth::User;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidQuery;
use droppedneedle_kernel::mount::{Routes, routes};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::blocking;
use crate::holdings::LibraryPlace;
use crate::sound::{
    Closeness, SOUND_ANALYSIS_OFF, SOUND_ANALYSIS_UNREADABLE, SoundAnalysis, SoundError,
    SoundIndex, SoundViewScope,
};
use crate::wiring::LibraryServices;

/// Tracks a similar list holds unless asked for fewer.
const SIMILAR_DEFAULT: usize = 10;
/// Most tracks a similar list holds.
const SIMILAR_MAX: usize = 50;

/// Track sound routes.
pub fn routes() -> Routes<LibraryServices> {
    Routes::new()
        .user(routes!(get_similar_tracks))
        .user(routes!(get_track_sound))
}

/// Whether the routes may answer: off and unreadable settings are each
/// their own 409.
fn switched_on(sound: &SoundAnalysis) -> Result<(), ApiError> {
    match sound.search().switch() {
        Some(true) => Ok(()),
        Some(false) => Err(off()),
        None => Err(ApiError::new(
            StatusCode::CONFLICT,
            SOUND_ANALYSIS_UNREADABLE,
            "The sound analysis settings could not be read. An admin needs to save them again.",
        )),
    }
}

fn off() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        SOUND_ANALYSIS_OFF,
        "Sound analysis is off. An admin can turn it on in Settings > Library.",
    )
}

/// How many similar tracks to list, and over which library scope.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SimilarTracksQuery {
    /// Tracks to list, 1 to 50 (10 by default); more is read as 50.
    pub limit: Option<u32>,
    /// `mine` (default: caller's own library) or `server` (whole server,
    /// marking `place` and `playable` per track).
    pub view: Option<SoundViewScope>,
}

/// True when the track's album in `index` is known to have no local artwork
/// and no MusicBrainz release-group fallback (so album cover routes 404).
fn track_art_missing(index: &SoundIndex, track_id: &str) -> bool {
    index
        .track(track_id)
        .map(|track| {
            let album = index.album(track.album_idx);
            album.art_missing && album.release_group_mbid.is_none()
        })
        .unwrap_or(false)
}

/// Hydrated metadata for the seed track asked for on `/similar`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SimilarSeedView {
    /// The local track id.
    pub track_id: String,
    pub title: String,
    pub artist_name: String,
    /// The local album id.
    pub album_id: String,
    pub album_title: Option<String>,
    /// Track length in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// True when the owning album is known to have no cover art.
    pub art_missing: bool,
}

/// One library track that sounds like the asked one.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SimilarTrackView {
    /// The local track id.
    pub track_id: String,
    pub title: String,
    pub artist_name: String,
    /// The local album id.
    pub album_id: String,
    pub album_title: Option<String>,
    pub duration_seconds: Option<f64>,
    /// Disc number, when known (> 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<i64>,
    /// Track number, when known (> 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<i64>,
    /// True when the owning album is known to have no cover art.
    #[serde(default)]
    pub art_missing: bool,
    /// Where the owning album stands in the caller's library.
    pub place: LibraryPlace,
    /// Whether the caller may directly play this track from library lists.
    pub playable: bool,
    /// Cosine distance from the asked track: 0 is the same sound. Never
    /// past 0.15.
    pub distance: f32,
    /// That distance in words.
    pub closeness: Closeness,
    /// Tags among both tracks' five strongest, in the asked track's order.
    pub shared_tags: Vec<String>,
}

/// The library tracks that sound like one track.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SimilarTracksView {
    /// The analysis version the distances were read at.
    pub analysis_version: i64,
    /// Hydrated seed track metadata, when visible in the requested scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<SimilarSeedView>,
    /// Nearest first. Short, or empty, when few tracks sound close.
    pub tracks: Vec<SimilarTrackView>,
}

/// One track's stored sound.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TrackSoundView {
    /// The 200 values the model gave the track, as stored.
    pub measures: Vec<f32>,
}

/// The library tracks that sound most like this one, nearest first.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks/{id}/similar",
    params(("id" = String, Path, description = "Local track id"), SimilarTracksQuery),
    responses(
        (status = 200, description = "Tracks that sound like it", body = SimilarTracksView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown track, or one not analysed for its current file"),
        (status = 409, description = "SOUND_ANALYSIS_OFF: sound analysis is off; SOUND_ANALYSIS_UNREADABLE: its settings cannot be read"),
    )
)]
pub async fn get_similar_tracks(
    State(sound): State<SoundAnalysis>,
    User(caller): User,
    Path(track_id): Path<String>,
    ValidQuery(query): ValidQuery<SimilarTracksQuery>,
) -> Result<Json<SimilarTracksView>, ApiError> {
    let limit = query
        .limit
        .map_or(SIMILAR_DEFAULT, |limit| limit as usize)
        .clamp(1, SIMILAR_MAX);
    let scope = query.view.unwrap_or(SoundViewScope::Mine);
    switched_on(&sound)?;
    let search = sound.search().clone();
    let found = blocking(move || {
        let Some(index) = search.index()? else {
            return Ok::<_, SoundError>(None);
        };
        let allow = search.allow_for_principal(&caller, scope, &index)?;
        if scope == SoundViewScope::Mine
            && !index
                .track(&track_id)
                .is_some_and(|t| allow.allows_track(t))
        {
            return Ok(Some((index.analysis_version(), None)));
        }
        let hydrated = match index.similar_in(&track_id, &allow, limit, &|_| false) {
            Some(found) => {
                let mut ids: Vec<String> = Vec::with_capacity(found.len() + 1);
                ids.push(track_id.clone());
                ids.extend(found.iter().map(|neighbour| neighbour.track_id.clone()));
                let displays = search.track_displays_in(&caller, scope, &ids)?;
                let seed = displays.get(&track_id).map(|track| SimilarSeedView {
                    track_id: track.track_id.clone(),
                    title: track.title.clone(),
                    artist_name: track.artist_name.clone(),
                    album_id: track.album_id.clone(),
                    album_title: track.album_title.clone(),
                    duration_seconds: track.duration_seconds,
                    art_missing: track_art_missing(&index, &track_id),
                });
                let tracks = found
                    .into_iter()
                    .filter_map(|neighbour| {
                        let track = displays.get(&neighbour.track_id)?;
                        let art_missing = track_art_missing(&index, &neighbour.track_id);
                        Some(SimilarTrackView {
                            track_id: neighbour.track_id,
                            title: track.title.clone(),
                            artist_name: track.artist_name.clone(),
                            album_id: track.album_id.clone(),
                            album_title: track.album_title.clone(),
                            duration_seconds: track.duration_seconds,
                            disc_number: track.disc_number,
                            track_number: track.track_number,
                            art_missing,
                            place: track.place,
                            playable: track.playable,
                            distance: neighbour.distance,
                            closeness: neighbour.closeness,
                            shared_tags: neighbour
                                .shared_tags
                                .into_iter()
                                .map(str::to_owned)
                                .collect(),
                        })
                    })
                    .collect();
                Some((seed, tracks))
            }
            None => None,
        };
        Ok(Some((index.analysis_version(), hydrated)))
    })
    .await?;
    let (analysis_version, hydrated) = found.ok_or_else(off)?;
    let (seed, tracks) = hydrated.ok_or_else(ApiError::not_found)?;
    Ok(Json(SimilarTracksView {
        analysis_version,
        seed,
        tracks,
    }))
}

/// A track's 200 stored sound measures, as stored.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks/{id}/sound",
    params(("id" = String, Path, description = "Local track id")),
    responses(
        (status = 200, description = "The track's stored sound", body = TrackSoundView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown track, or one not analysed for its current file"),
        (status = 409, description = "SOUND_ANALYSIS_OFF: sound analysis is off; SOUND_ANALYSIS_UNREADABLE: its settings cannot be read"),
    )
)]
pub async fn get_track_sound(
    State(sound): State<SoundAnalysis>,
    User(caller): User,
    Path(track_id): Path<String>,
) -> Result<Json<TrackSoundView>, ApiError> {
    switched_on(&sound)?;
    let stored = blocking(move || {
        if caller.restricted() {
            let search = sound.search();
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            let allow = search.allow_for_principal(&caller, SoundViewScope::Mine, &index)?;
            if !allow.allows_track_id(&index, &track_id) {
                return Ok(None);
            }
        }
        sound.track(&track_id)
    })
    .await?
    .ok_or_else(ApiError::not_found)?;
    Ok(Json(TrackSoundView {
        measures: stored.vector,
    }))
}
