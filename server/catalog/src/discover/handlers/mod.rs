//! Thin Axum handlers and route assembly.
//!
//! Every handler answers one route: extract the caller, call the service,
//! render. Status mapping lives in `From<ServiceError> for ApiError`
//! (`super::error`).

mod discover;
mod home;

pub use {discover::*, home::*};

use droppedneedle_kernel::mount::{Routes, routes};

use super::services::DiscoverDeps;

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Discover and home routes at their full `/api/v3` paths, for any
/// signed-in user. `GET /now-playing` is served by `playback`.
pub fn routes() -> Routes<DiscoverDeps> {
    Routes::new()
        .user(routes!(get_discover))
        .user(routes!(record_activity))
        .user(routes!(discover_radio))
        .user(routes!(radio_plan))
        .user(routes!(playlist_suggestions))
        .user(routes!(save_feedback))
        .user(routes!(list_feedback))
        .user(routes!(undo_feedback))
        .user(routes!(record_pick_event))
        .user(routes!(pick_why))
        .user(routes!(save_tuning))
        .user(routes!(list_tunings))
        .user(routes!(undo_tuning))
        .user(routes!(get_taste))
        .user(routes!(mark_later))
        .user(routes!(remove_later))
        .user(routes!(list_later))
        .user(routes!(list_stated_artists))
        .user(routes!(name_stated_artist))
        .user(routes!(remove_stated_artist))
        .user(routes!(list_new_releases))
        .user(routes!(get_week))
        .user(routes!(week_more))
        .user(routes!(list_past_weeks))
        .user(routes!(found_on_discover))
        .user(routes!(get_discover_prefs))
        .user(routes!(save_discover_prefs))
        .user(routes!(forget_history))
        .user(routes!(youtube_track_search))
        .user(routes!(track_preview))
        .user(routes!(album_preview))
        .user(routes!(get_home))
        .user(routes!(integration_status))
        .user(routes!(genre_detail))
        .user(routes!(trending_artists))
        .user(routes!(popular_albums))
        .user(routes!(your_top_albums))
        .admin(routes!(admin_discover_health))
}
