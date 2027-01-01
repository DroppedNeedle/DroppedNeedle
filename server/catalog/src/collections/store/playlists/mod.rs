//! Playlist rows over `catalog_playlists`, `catalog_playlist_tracks` and
//! `catalog_playlist_covers`.
//!
//! One playlist model serves the native routes, both compat protocols and
//! remote playlist imports. Entries that point at a library file carry its
//! local track id in `library_file_id`; compat clients see only those.
//!
//! Every call names whose it is. [`PlaylistStore::owned_by`] reads and
//! writes one user's own playlists: each write checks the owner in its own
//! statement or transaction, so a write to another user's playlist changes
//! nothing and answers [`Written::Missing`]. [`PlaylistStore::editable_by`]
//! changes the songs of a playlist the user owns or is shared with to
//! edit, checked the same way. [`PlaylistStore::visible_to`]
//! reads what one user may see: their own playlists, public ones and those
//! shared with them, with the line drawn in SQL, and lets them leave one
//! shared with them. [`PlaylistStore::strays`] lets an admin delete a
//! playlist with no owner, and nothing else.
//!
//! Positions are dense and zero based. `UNIQUE(playlist_id, position)`
//! is checked row by row during an UPDATE, so every reorder writes the new
//! order in two passes: first to negative slots, then to the final ones.

mod helpers;
mod models;
mod owned;
mod sources;
#[cfg(test)]
mod tests;
mod views;

pub(in crate::collections) use helpers::{insert_entries, insert_playlist};
pub use models::{
    CoverImage, EditablePlaylists, EntryNames, EntrySourceAlbum, KeptEntry, Listed,
    ManualAlbumMatch, ManualAlbumOutcome, ManualAlbumWritten, MatchEntry, MatchScope, MovedSong,
    NewEntry, OpenSourceSong, OwnedPlaylists, PlaylistRow, PlaylistStore, RotationMark,
    SPOTIFY_LIKED_SOURCE_REF, SavedPlaylist, SourceAlbum, SourceEntry, SourcePlace, SourceTaken,
    StrayPlaylists, VisiblePlaylists, Written,
};
