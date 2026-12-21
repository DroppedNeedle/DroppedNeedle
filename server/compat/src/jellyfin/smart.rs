//! Saved smart playlists as Jellyfin playlists: read-only, same songs and
//! order as the web, at most 10,000 tracks, paged by the requested window.

use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_kernel::error::ApiError;

use super::models::BaseItemDtoQueryResult;
use super::params::{self, CiParams};
use super::query::capped;
use super::router::{JellyfinState, builder, error, json};

/// One window of a saved smart playlist's served tracks, in order.
pub(super) async fn items(
    state: &JellyfinState,
    view: &LibraryView,
    smart_id: &str,
    q: &CiParams,
) -> Response {
    let start = params::qint(q, "startIndex", 0).max(0) as usize;
    let limit = params::qint(q, "limit", 0).max(0) as usize;
    let start_window = u64::try_from(start).unwrap_or(u64::MAX);
    let limit_window = u64::try_from(capped(limit)).unwrap_or(u64::MAX);
    let (playlist, tracks) = match state
        .library
        .smart_tracks(view, smart_id, start_window, limit_window)
        .await
    {
        Ok(Some(found)) => found,
        Ok(None) => return error(StatusCode::NOT_FOUND),
        Err(failed) => return ApiError::from(failed).into_response(),
    };
    let mut b = builder(state);
    let mut items = Vec::with_capacity(tracks.len());
    for track in &tracks {
        let mut dto = b.audio(track);
        dto.playlist_item_id = Some(track.file_id.clone());
        items.push(dto);
    }
    json(
        StatusCode::OK,
        &BaseItemDtoQueryResult {
            items,
            total_record_count: usize::try_from(playlist.track_count).unwrap_or(usize::MAX),
            start_index: start,
        },
    )
}
