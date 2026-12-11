//! The web player's side of the one saved play queue (`/me/play-queue`).
//! It is the queue Subsonic apps save and resume (`savePlayQueue`), so the
//! web player and the apps carry on from each other. Every save, from
//! either side, reaches the person's open tabs as `play_queue_changed`.

use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use droppedneedle_auth::User;
use droppedneedle_catalog::local::player::PlayerTrack;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::library::{CompatError, CompatLibrary, api_error};
use crate::queues::kept;
use crate::subsonic::library::{MAX_MEDIA_POSITION_MS, MAX_QUEUE_ITEMS};
use crate::subsonic::store::SubsonicStore;

/// The name the web player's saves go by, as an app's go by its own.
pub const WEB_PLAYER: &str = "DroppedNeedle web player";

/// State behind the routes: the store the Subsonic queue calls use, and the
/// library for the songs' details.
#[derive(Clone)]
pub struct PlayQueueRoutes {
    store: SubsonicStore,
    library: CompatLibrary,
}

impl PlayQueueRoutes {
    /// The routes over the Subsonic store and the library.
    pub fn new(store: SubsonicStore, library: CompatLibrary) -> Self {
        Self { store, library }
    }
}

/// One queued song, as the web player shows and plays it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PlayQueueTrack {
    /// Library track id, the stream key.
    pub id: String,
    /// Title.
    pub title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Lead track artist id, when credited.
    pub artist_id: Option<String>,
    /// Owning library album id.
    pub album_id: String,
    /// Album title.
    pub album_title: String,
    /// Disc number.
    pub disc_number: i64,
    /// Track number.
    pub track_number: i64,
    /// Duration, seconds.
    pub duration_seconds: Option<f64>,
    /// Container label, lowercased.
    pub format: String,
    /// Bit rate, kbps.
    pub bit_rate: Option<i64>,
    /// Sample rate, Hz.
    pub sample_rate: Option<i64>,
    /// Channels.
    pub channels: Option<i64>,
}

impl From<PlayerTrack> for PlayQueueTrack {
    fn from(track: PlayerTrack) -> Self {
        Self {
            id: track.id,
            title: track.title,
            artist_name: track.artist_name,
            artist_id: track.artist_id,
            album_id: track.album_id,
            album_title: track.album_title,
            disc_number: track.disc_number,
            track_number: track.track_number,
            duration_seconds: track.duration_seconds,
            format: track.format,
            bit_rate: track.bit_rate,
            sample_rate: track.sample_rate,
            channels: track.channels,
        }
    }
}

/// The saved play queue.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PlayQueue {
    /// The songs the library still holds, in play order.
    pub tracks: Vec<PlayQueueTrack>,
    /// The current song's index in `tracks`; null when there are none.
    pub current_index: Option<usize>,
    /// How far into the current song, milliseconds.
    pub position_ms: i64,
    /// When it was saved, unix milliseconds; 0 when it never was.
    pub changed_at: i64,
    /// The app that saved it, as it names itself.
    pub changed_by: String,
}

/// A queue to save in place of the saved one.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PlayQueueSave {
    /// Library track ids in play order, 1 to 500.
    pub track_ids: Vec<String>,
    /// The current song's index in `track_ids`.
    pub current_index: usize,
    /// How far into the current song, milliseconds.
    pub position_ms: i64,
}

/// When a save landed.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PlayQueueSaved {
    /// Unix milliseconds, as `play_queue_changed` carries it.
    pub changed_at: i64,
}

/// Your saved play queue: the one your apps and the web player resume.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/me/play-queue",
    responses(
        (status = 200, description = "The saved queue, empty when there is none", body = PlayQueue),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn get_play_queue(
    State(queue): State<PlayQueueRoutes>,
    User(caller): User,
) -> Result<Json<PlayQueue>, ApiError> {
    let saved = queue
        .store
        .get_play_queue(caller.user_id())
        .await
        .map_err(api_error)?;
    let found: HashMap<String, PlayerTrack> = queue
        .library
        .tracks_by_ids(&saved.file_ids)
        .await
        .map_err(api_error)?
        .into_iter()
        .map(|track| (track.id.clone(), track))
        .collect();
    let (file_ids, current_index, position_ms) = if saved.file_ids.is_empty() {
        (Vec::new(), None, 0)
    } else {
        let current = saved
            .current_index
            .unwrap_or(0)
            .min(saved.file_ids.len() - 1);
        kept(saved.file_ids, current, saved.position_ms, |id| {
            found.contains_key(id)
        })
    };
    let tracks = file_ids
        .iter()
        .filter_map(|id| found.get(id).cloned())
        .map(PlayQueueTrack::from)
        .collect();
    Ok(Json(PlayQueue {
        tracks,
        current_index,
        position_ms,
        changed_at: (saved.updated_at * 1000.0).round() as i64,
        changed_by: saved.changed_by_client,
    }))
}

/// Save your play queue in place of the saved one, as an app's
/// `savePlayQueue` does. Songs the library no longer holds are left out,
/// and a save of none it holds is refused.
#[utoipa::path(
    put,
    tag = "users",
    path = "/api/v3/me/play-queue",
    request_body = PlayQueueSave,
    responses(
        (status = 200, description = "When the save landed", body = PlayQueueSaved),
        (status = 400, description = "No songs, none the library holds, or more than 500; a current index outside them; or a position past a week (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn save_play_queue(
    State(queue): State<PlayQueueRoutes>,
    User(caller): User,
    ValidJson(body): ValidJson<PlayQueueSave>,
) -> Result<Json<PlayQueueSaved>, ApiError> {
    let PlayQueueSave {
        track_ids,
        current_index,
        position_ms,
    } = body;
    if track_ids.is_empty()
        || track_ids.len() > MAX_QUEUE_ITEMS
        || current_index >= track_ids.len()
        || !(0..=MAX_MEDIA_POSITION_MS).contains(&position_ms)
    {
        return Err(ApiError::invalid_input(format!(
            "A play queue holds 1 to {MAX_QUEUE_ITEMS} songs, a current index inside them and a position of at most a week"
        )));
    }
    let catalog = &queue.library.catalog;
    let now = catalog
        .current_ids("track", &track_ids)
        .await
        .map_err(|error| api_error(CompatError::from(error)))?;
    let track_ids: Vec<String> = track_ids
        .into_iter()
        .map(|id| now.get(&id).cloned().unwrap_or(id))
        .collect();
    let held = catalog
        .existing("track", &track_ids)
        .await
        .map_err(|error| api_error(CompatError::from(error)))?;
    let (file_ids, current_index, position_ms) =
        kept(track_ids, current_index, position_ms, |id| {
            held.contains(id)
        });
    // Stale ids alone never wipe the queue an app saved.
    if file_ids.is_empty() {
        return Err(ApiError::invalid_input(
            "None of these songs are in the library",
        ));
    }
    let changed_at = queue
        .store
        .replace_play_queue(
            caller.user_id(),
            &file_ids,
            current_index,
            position_ms,
            WEB_PLAYER,
        )
        .await
        .map_err(api_error)?;
    Ok(Json(PlayQueueSaved { changed_at }))
}

/// The caller's own play queue, for anyone signed in.
pub fn routes() -> Routes<PlayQueueRoutes> {
    Routes::new()
        .user(routes!(get_play_queue))
        .user(routes!(save_play_queue))
}
