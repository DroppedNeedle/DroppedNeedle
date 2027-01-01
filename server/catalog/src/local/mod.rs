//! Library reads: catalog, decades, suggestions, genres, lyrics.
//!
//! `/api/v3` read handlers over the
//! `local_*` tables plus `catalog_user_favorites` for the
//! caller's favorite flags. These routes read existing tables only and
//! sit behind the caller's session; membership and track resolution are
//! POSTs only because their id lists ride in a body.
//!
//! Layout mirrors the users routes: `handlers` are thin, `services` hold the
//! domain logic and return [`services::LibraryFailure`], `stores` holds the
//! domain structs and the lyrics port, and [`store::LocalCatalog`] reads
//! them over the request pool, its statements in `sql`. Status mapping
//! lives only in `error`.
//!
//! Wiring: the app mounts [`routes`], which also registers the paths in
//! the API document.

pub mod admin_library;
pub mod copies;
pub mod cursor;
pub mod edition_tracks;
pub mod error;
pub mod file_lyrics;
pub mod handlers;
pub mod lookups;
pub mod models;
mod play_totals;
pub mod player;
pub mod player_favorites;
pub mod rules;
pub mod services;
pub(crate) mod sql;
pub mod sqlite;
pub mod store;
pub mod stores;
pub mod view;

use std::sync::Arc;

use droppedneedle_kernel::mount::{Routes, routes};
use stores::LyricsPort;

/// Every dependency the library reads need, injected by constructor.
#[derive(Clone)]
pub struct LibraryDeps {
    /// The local catalog: library pages, favorite flags and counts,
    /// membership, album status, track resolution and stats extras.
    pub catalog: store::LocalCatalog,
    /// Stored-lyrics reads; the provider fetch sits behind this port too.
    pub lyrics: Arc<dyn LyricsPort>,
    /// The download policy album status reads its upgrade cutoff from, per
    /// call.
    pub upgrade_policy: droppedneedle_kernel::runtime_config::Live<
        droppedneedle_kernel::runtime_config::sections::DownloadPolicy,
    >,
    /// The cover service, whose cache tells the views which covers are
    /// known missing.
    pub covers: crate::artwork::ArtworkService,
    /// The MusicBrainz releases the catalog holds, for how many tracks an
    /// album's edition has; a release it does not hold counts from the
    /// files' tags.
    pub releases: crate::metadata::Catalog,
    /// Wall clock for time-bounded smart playlist create receipts and the
    /// stamps of an admin's library changes.
    pub clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    /// People's notices: an admin changed their library.
    pub events: droppedneedle_kernel::events::EventHub,
    /// Atomic per-user summary cache for saved smart playlists.
    pub smart_summaries: Arc<crate::collections::smart_playlists::SmartSummaryCache>,
    /// Sound analysis switch for `sound_tag` smart playlist rules (fail-closed).
    pub sound_analysis: droppedneedle_kernel::runtime_config::Live<
        droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings,
    >,
    /// In-memory sound search for live Crate `by_ear` suggestions.
    pub sound: droppedneedle_library::sound::SoundSearch,
}

impl LibraryDeps {
    /// Whether sound analysis is enabled; fails closed (`false`) if settings
    /// cannot be read.
    pub(crate) fn sound_analysis_enabled(&self) -> bool {
        self.sound_analysis
            .read()
            .is_some_and(|settings| settings.sound_analysis_enabled)
    }
}

/// The library read routes, at their full `/api/v3` paths. Every handler
/// takes `User`, except the tag view and an admin's library changes
/// ([`admin_library`]), which take `Admin`. The two POSTs (membership,
/// resolve-tracks) are reads that take their ids in a body.
pub fn routes() -> Routes<LibraryDeps> {
    use handlers::*;

    Routes::new()
        .user(routes!(list_albums))
        .user(routes!(album_letters))
        .user(routes!(album_format_counts))
        .user(routes!(unlinked_copies))
        .user(routes!(get_album))
        .user(routes!(album_status))
        .user(routes!(membership))
        .user(routes!(resolve_tracks))
        .user(routes!(list_album_tracks))
        .user(routes!(list_album_copies))
        .user(routes!(get_track))
        .user(routes!(list_track_copies))
        .user(routes!(list_artists))
        .user(routes!(artist_letters))
        .user(routes!(get_artist))
        .user(routes!(list_artist_albums))
        .user(routes!(list_artist_appearances))
        .user(routes!(artist_gap))
        .user(routes!(list_tracks))
        .user(routes!(track_letters))
        .user(routes!(get_lyrics))
        .user(routes!(get_stats))
        .admin(routes!(play_totals::lookup_play_totals))
        .user(routes!(list_recently_added))
        .user(routes!(match_album))
        .user(routes!(list_genres))
        .user(routes!(list_decades))
        .user(routes!(list_suggestions))
        .admin(routes!(admin_library::set_account_library))
        .admin(routes!(admin_library::add_to_libraries))
        .admin(routes!(admin_library::add_to_libraries_from_view))
        .admin(routes!(admin_library::album_people))
        .user(routes!(admin_library::add_my_library_from_view))
        .user(routes!(admin_library::add_my_held_albums))
}
