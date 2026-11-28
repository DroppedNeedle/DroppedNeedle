//! Collections business rules: playlist ownership and visibility, favorite
//! kinds, follow and auto-download state.
//!
//! The service returns [`CollectionsError`](super::error::CollectionsError)
//! and knows nothing of HTTP. Native handlers, both compat protocols and the
//! remote playlist import all go through it, so one set of rules guards one
//! set of rows.

mod favorites;
mod folders;
mod follows;
mod play_marks;
mod playlists;
mod ratings;
mod rotation;

pub use follows::follow_status;
pub(crate) use playlists::MAX_COVER_BYTES;
pub(super) use playlists::clean_name;
pub(in crate::collections) use playlists::import_entry;
pub use playlists::{SavedPlaylist, Visible};

use super::state::CollectionsState;

/// The collections service over one state.
#[derive(Clone, Copy)]
pub struct CollectionsService<'a> {
    state: &'a CollectionsState,
}

impl<'a> CollectionsService<'a> {
    /// Service over the shared state.
    pub fn new(state: &'a CollectionsState) -> Self {
        Self { state }
    }
}
