//! Saved smart playlists as music apps see them.
//!
//! Live, read-only and owned by the caller: the shared catalog port
//! evaluates the same rules, sort and cap the web shows, and covers come from
//! the summary's albums through the same tiled picture as ordinary playlists.

use droppedneedle_catalog::collections::service::{CollectionsService, Visible};
use droppedneedle_catalog::collections::smart_playlists::app::AppSmartPlaylist;
use droppedneedle_catalog::local::view::LibraryView;

use crate::library::{CompatError, CompatLibrary, ImageBytes};

/// What one person's apps list: ordinary playlists they may read, and their
/// own saved smart playlists while the Connect Apps switch is on.
pub struct AppPlaylists {
    /// Owned, shared, and public playlists when public listing is on.
    pub shared: Vec<Visible>,
    /// Saved smart playlists, empty when the switch is off.
    pub smart: Vec<AppSmartPlaylist>,
}

impl CompatLibrary {
    /// The playlists the user's apps list: their own, those shared with
    /// them, other people's public ones when they asked for those, and their
    /// own saved smart playlists read-only when that switch is on. Opening
    /// one by id does not pass through here, so an app keeps a playlist it
    /// already holds.
    pub async fn playlists(&self, view: &LibraryView) -> Result<AppPlaylists, CompatError> {
        let user_id = view.user_id();
        let choices = self.user_settings.choices(user_id).await?;
        let mut shared = CollectionsService::new(&self.collections)
            .visible_playlists(user_id)
            .await?;
        shared.retain(|playlist| {
            playlist.is_owner || playlist.row.shared_with_caller || choices.include_public_playlists
        });
        let smart = if choices.include_smart_playlists {
            self.smart.list(view).await?
        } else {
            Vec::new()
        };
        Ok(AppPlaylists { shared, smart })
    }

    /// Cover of a saved smart playlist: the same tiled picture as an ordinary
    /// playlist, from its summary's albums. `None` when the caller owns no
    /// such playlist or none of its albums has a cover.
    pub async fn smart_cover(
        &self,
        view: &LibraryView,
        id: &str,
    ) -> Result<Option<ImageBytes>, CompatError> {
        let Some(playlist) = self.smart.metadata(view, id).await? else {
            return Ok(None);
        };
        self.tiled_cover(playlist.cover_album_ids.iter().map(String::as_str))
            .await
    }
}
