//! Domain logic for the library reads. Every function answers one route:
//! validate, read through the ports, shape the view. Failures are domain
//! typed; handlers map them to HTTP in `error`.

mod browse;
pub(crate) mod tracks_and_stats;
mod views;

#[cfg(test)]
mod tests;

pub(crate) use browse::album_filter;
pub use browse::{
    album_copies, album_letters, album_match, album_tracks, artist_albums, artist_appearances,
    artist_gap, artist_letters, get_album, get_artist, list_albums, list_artists, unlinked_copies,
};
pub(crate) use tracks_and_stats::{LOSSLESS_FORMATS, list_smart_tracks};
pub use tracks_and_stats::{
    album_format_counts, album_status, decades, genres, list_tracks, lyrics, membership,
    recently_added, resolve_tracks, stats, suggestions, tier_for, track, track_letters,
};
pub use views::LibraryFailure;
pub(super) use views::album_views_for;
pub(crate) use views::{
    albums_without_art, albums_without_art_from, artists_missing_art, start, track_views,
};
