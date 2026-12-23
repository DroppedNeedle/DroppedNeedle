//! Collections: playlists, favorites, ratings, follow reads.
//!
//! Layout: `handlers` parse and render, `service` holds the rules and
//! returns the domain [`error::CollectionsError`], `store` reads and
//! writes SQLite, `http` is the one place an error meets a status code.
//! [`routes`] mounts them behind the session gate, whose principal the
//! handlers read.

pub mod db;
pub mod discover_lists;
pub mod error;
pub mod handlers;
pub mod http;
pub mod identify_job;
mod import;
pub mod library_links;
pub mod models;
pub mod rating_sharing;
pub mod remote_import;
pub mod rotation;
pub mod service;
pub mod smart_playlists;
pub(crate) mod sql;
pub mod state;
pub mod store;

use axum::extract::DefaultBodyLimit;
use droppedneedle_kernel::mount::{Routes, routes};

pub use state::CollectionsState;
pub use store::playlists::SPOTIFY_LIKED_SOURCE_REF;

/// The cover upload's body cap: the largest cover the service takes, in
/// base64, with room for the rest of the JSON.
const COVER_BODY_BYTES: usize = service::MAX_COVER_BYTES.div_ceil(3) * 4 + 1024;

/// The import body's cap: the largest playlist file the service takes, with
/// room for JSON escaping (a quote becomes two bytes) and the rest of the
/// body.
const IMPORT_BODY_BYTES: usize = import::MAX_IMPORT_BYTES * 2 + 64 * 1024;

/// The collections routes at their full `/api/v3` paths, each for any
/// signed-in user. Following and the auto-download approvals are the
/// follows' routes in acquisition. The cover upload takes a body up to
/// `COVER_BODY_BYTES`.
pub fn routes() -> Routes<CollectionsState> {
    use handlers::*;

    let (schemas, paths, cover) = routes!(
        upload_cover_handler,
        get_cover_handler,
        remove_cover_handler
    );
    let cover = cover.layer(DefaultBodyLimit::max(COVER_BODY_BYTES));
    let (import_schemas, import_paths, import_route) = routes!(import_playlist_handler);
    let import_route = import_route.layer(DefaultBodyLimit::max(IMPORT_BODY_BYTES));
    Routes::new()
        .user(routes!(list_playlists_handler, create_playlist_handler))
        .user((import_schemas, import_paths, import_route))
        .user(routes!(check_tracks_handler))
        .user(routes!(
            get_playlist_handler,
            update_playlist_handler,
            delete_playlist_handler
        ))
        .user(routes!(export_playlist_handler))
        .user(routes!(set_visibility_handler))
        .user(routes!(list_members_handler, set_members_handler))
        .user(routes!(leave_playlist_handler))
        .user(routes!(list_folders_handler, create_folder_handler))
        .user(routes!(update_folder_handler, delete_folder_handler))
        .user(routes!(move_playlist_handler))
        .user(routes!(add_tracks_handler))
        .user(routes!(remove_tracks_handler))
        .user(routes!(reorder_track_handler))
        .user(routes!(update_track_handler, remove_track_handler))
        .user(routes!(resolve_sources_handler))
        .user((schemas, paths, cover))
        .user(routes!(set_favorite_handler))
        .user(routes!(rating_lookup_handler))
        .user(routes!(set_rating_handler))
        .user(routes!(
            rating_sharing::http::get_rating_sharing_handler,
            rating_sharing::http::set_rating_sharing_handler
        ))
        .user(routes!(
            rating_sharing::http::rating_sharing_conflicts_handler
        ))
        .user(routes!(get_follow_status_handler))
        .user(routes!(list_followed_artists_handler))
        .user(routes!(list_recent_releases_handler))
        .user(routes!(unseen_count_handler))
        .user(routes!(mark_seen_handler))
        .user(routes!(get_rotation_handler, set_rotation_handler))
        .user(routes!(pin_rotation_handler))
        .user(routes!(copy_rotation_handler))
}
