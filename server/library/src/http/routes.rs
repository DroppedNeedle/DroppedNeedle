//! Library routes, at their full `/api/v3` paths.

use droppedneedle_kernel::mount::{Routes, routes};

use super::handlers::*;
use crate::wiring::LibraryServices;

/// Every library route, grouped by who may call it.
pub fn library_routes() -> Routes<LibraryServices> {
    Routes::new()
        .user(routes!(get_run))
        .curator(routes!(manage_undo))
        .admin(routes!(list_plugin_files))
        .merge(super::scan::routes())
        .merge(super::operations::routes())
        .merge(super::corrections::routes())
        .merge(super::management::routes())
        .merge(super::management_genres::routes())
        .merge(super::management_tools::routes())
        .merge(super::audio_health::routes())
        .merge(super::reconcile::routes())
        .merge(super::duplicates::routes())
        .merge(super::repairs::routes())
        .merge(super::reviews::routes())
        .merge(super::removal::routes())
        .merge(super::recycle_bin::routes())
        .merge(super::edition::routes())
        .merge(super::history::routes())
        .merge(super::loudness::routes())
        .merge(super::sound::routes())
        .merge(super::track_sound::routes())
        .merge(super::contrib::routes())
        .merge(super::artist_link::routes())
        .merge(super::cover::routes())
}
