//! Each person's playlist folders. A person files any playlist they may
//! read, their own or another's, in their own folders, which nobody else
//! sees; filing never changes the playlist. A folder or playlist that is
//! not theirs to use is not found, so ids can't be probed.

use super::CollectionsService;
use crate::collections::error::CollectionsError;
use crate::collections::models::PlaylistFoldersResponse;
use crate::collections::store::folders::{FolderChange, FolderWrite};

/// The longest folder name, in characters.
const MAX_NAME: usize = 200;

/// `name` trimmed, when it is a usable folder name.
fn folder_name(name: &str) -> Result<String, CollectionsError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(CollectionsError::invalid(
            "A folder name is 1 to 200 characters",
        ));
    }
    Ok(name.to_owned())
}

/// A folder write's answer, as the caller sees it.
fn written<T>(write: FolderWrite<T>) -> Result<T, CollectionsError> {
    match write {
        FolderWrite::Done(value) => Ok(value),
        FolderWrite::Missing => Err(CollectionsError::NotFound),
        FolderWrite::Cycle => Err(CollectionsError::Conflict {
            message: "A folder can't go inside itself".to_owned(),
        }),
    }
}

impl CollectionsService<'_> {
    /// The caller's folders and where they filed their playlists.
    pub async fn folders(
        &self,
        user_id: &str,
    ) -> Result<PlaylistFoldersResponse, CollectionsError> {
        Ok(self.state.stores.folders.organization(user_id).await?)
    }

    /// Make a folder in `parent` (the top when none), after its items.
    /// Answers the folders as they are now.
    pub async fn create_folder(
        &self,
        user_id: &str,
        name: &str,
        parent: Option<String>,
    ) -> Result<PlaylistFoldersResponse, CollectionsError> {
        let name = folder_name(name)?;
        written(
            self.state
                .stores
                .folders
                .create(user_id, name, parent)
                .await?,
        )?;
        self.folders(user_id).await
    }

    /// Rename the caller's folder, move it (`Some(None)` to the top), or
    /// both; at least one change. Answers the folders as they are now.
    pub async fn update_folder(
        &self,
        user_id: &str,
        folder_id: &str,
        name: Option<String>,
        parent: Option<Option<String>>,
    ) -> Result<PlaylistFoldersResponse, CollectionsError> {
        if name.is_none() && parent.is_none() {
            return Err(CollectionsError::invalid("Nothing to change"));
        }
        let change = FolderChange {
            name: name.as_deref().map(folder_name).transpose()?,
            parent,
        };
        written(
            self.state
                .stores
                .folders
                .update(user_id, folder_id, change)
                .await?,
        )?;
        self.folders(user_id).await
    }

    /// Delete the caller's folder; its folders move up a level, and
    /// playlists filed only there show at the top again. Answers the
    /// folders as they are now.
    pub async fn delete_folder(
        &self,
        user_id: &str,
        folder_id: &str,
    ) -> Result<PlaylistFoldersResponse, CollectionsError> {
        if !self.state.stores.folders.delete(user_id, folder_id).await? {
            return Err(CollectionsError::NotFound);
        }
        self.folders(user_id).await
    }

    /// File a playlist in one folder only, or at the top. Answers the
    /// folders as they are now.
    pub async fn move_playlist(
        &self,
        user_id: &str,
        playlist_id: &str,
        folder: Option<String>,
    ) -> Result<PlaylistFoldersResponse, CollectionsError> {
        written(
            self.state
                .stores
                .folders
                .move_to(user_id, playlist_id, folder)
                .await?,
        )?;
        self.folders(user_id).await
    }
}
