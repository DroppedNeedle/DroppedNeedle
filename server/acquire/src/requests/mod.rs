//! Request intake: album, track, batch, and edition-acquire asks plus the
//! approval queues behind them, and Discover's discovery batches.
//!
//! Clean-slate `/api/v3` surface. [`routes`] mounts each handler at the
//! full path its utoipa annotation names, in the group of the `User`,
//! `Curator` or `Admin` extractor it takes.
//!
//! Reached elsewhere: [`crate::dispatch::DownloadDispatch`] (intake only
//! starts, cancels, and reads downloads through it) and
//! [`mix::PersonalMixBuilder`], which the refresh
//! route and the daily sweep both drive. The wanted
//! watcher loop shares the wanted rows through [`sqlite::WantedStore`].

pub mod auth;
pub mod batches;
pub mod error;
pub mod http;
pub mod intake;
pub mod ledger;
pub mod missing_tracks;
pub mod mix;
pub mod mix_sources;
pub mod models;
pub mod quota;
pub mod service;
pub mod settle;
pub(crate) mod sql;
pub mod sqlite;
pub mod state;
pub mod views;
pub(crate) mod waits;

use droppedneedle_kernel::mount::{Routes, routes};

pub use state::{MixRoutes, RequestsState};

/// The requests routes. Reads and intake take any signed-in user, approval
/// verbs an admin, edition acquire a curator.
pub fn routes() -> Routes<RequestsState> {
    use batches::http::*;
    use intake::*;
    use views::*;

    Routes::new()
        .user(routes!(request_album_handler))
        .user(routes!(request_track_handler))
        .user(routes!(request_batch_handler))
        .user(routes!(cancel_batch_handler))
        .user(routes!(active_handler))
        .user(routes!(active_count_handler))
        .user(routes!(cancel_one_handler))
        .user(routes!(dispatch_now_handler))
        .user(routes!(retry_one_handler))
        .user(routes!(from_album_handler))
        .user(routes!(history_handler))
        .user(routes!(clear_history_handler))
        .user(routes!(wanted_handler))
        .user(routes!(wanted_stop_handler))
        .user(routes!(wanted_resume_handler))
        .user(routes!(wanted_seen_handler))
        .user(routes!(wanted_remove_handler))
        .user(routes!(wanted_clear_finished_handler))
        .user(routes!(add_to_library_handler, remove_from_library_handler))
        .user(routes!(restore_to_library_handler))
        .user(routes!(
            add_tracks_to_library_handler,
            remove_tracks_from_library_handler
        ))
        .admin(routes!(approvals_handler))
        .admin(routes!(approvals_count_handler))
        .admin(routes!(approval_cards_handler))
        .admin(routes!(decide_card_handler))
        .admin(routes!(decide_library_adds_handler))
        .admin(routes!(approve_handler))
        .admin(routes!(reject_handler))
        .admin(routes!(mix_approvals_handler))
        .admin(routes!(approve_mix_handler))
        .curator(routes!(acquire_edition_handler))
        .curator(routes!(edition_fetch_handler))
        .user(routes!(create_batch, list_batches))
        .user(routes!(get_batch, remove_batch))
}

/// The routes that drive the mix builder: an admin's Weekly Mix reject or
/// revoke, which also turns the toggle off, a user's refresh, and a user's
/// ListenBrainz playlist list and import.
pub fn mix_routes() -> Routes<MixRoutes> {
    use views::*;

    Routes::new()
        .admin(routes!(reject_mix_handler))
        .admin(routes!(revoke_mix_handler))
        .user(routes!(refresh_mix_handler))
        .user(routes!(listenbrainz_playlists_handler))
        .user(routes!(import_listenbrainz_playlist_handler))
}
