//! Validation and store orchestration for private rating-based smart playlists.

use droppedneedle_kernel::page::{Page, PageRequest};

use super::store::{self, CreateOutcome, MAX_SMART_PLAYLISTS};
use super::{MatchesCursor, SmartPlaylist, SmartPlaylistInput};
use crate::collections::error::CollectionsError;
use crate::local::{
    LibraryDeps,
    models::{ListPageQuery, TrackQuery, TrackView},
    services::{LibraryFailure, list_tracks},
};

/// Errors returned when evaluating a smart playlist's matching tracks.
pub(super) enum TracksError {
    Collections(CollectionsError),
    Library(LibraryFailure),
}

impl From<CollectionsError> for TracksError {
    fn from(error: CollectionsError) -> Self {
        Self::Collections(error)
    }
}

impl From<LibraryFailure> for TracksError {
    fn from(error: LibraryFailure) -> Self {
        Self::Library(error)
    }
}

/// Service layer for private rating-based smart playlists.
pub(super) struct SmartPlaylistsService<'a> {
    deps: &'a LibraryDeps,
}

impl<'a> SmartPlaylistsService<'a> {
    pub fn new(deps: &'a LibraryDeps) -> Self {
        Self { deps }
    }

    fn owned(&self, user_id: &str) -> store::Owned<'a> {
        store::Owned {
            db: self.deps.catalog.db(),
            user_id: user_id.to_owned(),
        }
    }

    fn validate(input: SmartPlaylistInput) -> Result<(String, u8), CollectionsError> {
        let name = crate::collections::service::clean_name(&input.name)?;
        if !(1..=5).contains(&input.min_rating) {
            return Err(CollectionsError::invalid(
                "Minimum rating must be between 1 and 5",
            ));
        }
        Ok((name, input.min_rating))
    }

    pub async fn list(&self, user_id: &str) -> Result<Vec<SmartPlaylist>, CollectionsError> {
        Ok(self.owned(user_id).list().await?)
    }

    pub async fn get(&self, user_id: &str, id: String) -> Result<SmartPlaylist, CollectionsError> {
        self.owned(user_id)
            .get(id)
            .await?
            .ok_or(CollectionsError::NotFound)
    }

    pub async fn create(
        &self,
        user_id: &str,
        input: SmartPlaylistInput,
    ) -> Result<SmartPlaylist, CollectionsError> {
        let (name, min_rating) = Self::validate(input)?;
        match self.owned(user_id).create(name, min_rating).await? {
            CreateOutcome::Created(playlist) => Ok(playlist),
            CreateOutcome::LimitReached => Err(CollectionsError::invalid(&format!(
                "You can save at most {MAX_SMART_PLAYLISTS} smart playlists"
            ))),
        }
    }

    pub async fn update(
        &self,
        user_id: &str,
        id: String,
        input: SmartPlaylistInput,
    ) -> Result<SmartPlaylist, CollectionsError> {
        let (name, min_rating) = Self::validate(input)?;
        self.owned(user_id)
            .update(id, name, min_rating)
            .await?
            .ok_or(CollectionsError::NotFound)
    }

    pub async fn delete(&self, user_id: &str, id: String) -> Result<(), CollectionsError> {
        if !self.owned(user_id).delete(id).await? {
            return Err(CollectionsError::NotFound);
        }
        Ok(())
    }

    pub async fn tracks(
        &self,
        user_id: &str,
        id: String,
        page: PageRequest<MatchesCursor>,
    ) -> Result<Page<TrackView>, TracksError> {
        let playlist = self.get(user_id, id).await?;
        let after = match page.after {
            Some(cursor)
                if cursor.playlist_id == playlist.id
                    && cursor.min_rating == playlist.min_rating =>
            {
                Some(cursor.library_cursor)
            }
            Some(_) => {
                return Err(CollectionsError::invalid(
                    "Start from the first page of this playlist.",
                )
                .into());
            }
            None => None,
        };
        let paging = ListPageQuery {
            limit: Some(page.limit as i64),
            after,
            ..Default::default()
        };
        let query = TrackQuery {
            rating: Some(playlist.min_rating),
            ..Default::default()
        };
        let matches = list_tracks(self.deps, user_id, &paging, &query).await?;
        let next = matches.next.map(|library_cursor| MatchesCursor {
            playlist_id: playlist.id,
            min_rating: playlist.min_rating,
            library_cursor,
        });
        Ok(Page::new(matches.items, next).with_total(matches.total))
    }
}
