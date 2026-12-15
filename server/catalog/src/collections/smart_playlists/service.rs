//! Validation and store orchestration for private rating-based smart playlists.

use std::collections::HashSet;

use droppedneedle_kernel::page::{Page, PageRequest};

use super::store::{self, CreateOutcome, MAX_SMART_PLAYLISTS, RatingSummary};
use super::{CreateSmartPlaylist, MatchesCursor, SmartPlaylist, SmartPlaylistInput};
use crate::collections::error::CollectionsError;
use crate::local::{
    LibraryDeps,
    models::{ListPageQuery, TrackQuery, TrackView},
    services::{LibraryFailure, albums_without_art, list_tracks},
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

fn map_library_failure(error: LibraryFailure) -> CollectionsError {
    match error {
        LibraryFailure::NotFound => CollectionsError::NotFound,
        LibraryFailure::InvalidInput(message) => CollectionsError::InvalidInput { message },
        LibraryFailure::Forbidden(message) => CollectionsError::Forbidden { message },
        LibraryFailure::Busy(operation) => CollectionsError::Busy { operation },
        LibraryFailure::Internal(cause) => CollectionsError::Internal { cause },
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
            clock: self.deps.clock.as_ref(),
            user_id: user_id.to_owned(),
        }
    }

    fn check_expected_revision(
        expected_revision: Option<i64>,
    ) -> Result<Option<i64>, CollectionsError> {
        if let Some(rev) = expected_revision
            && rev < 1
        {
            return Err(CollectionsError::invalid(
                "Expected revision must be at least 1.",
            ));
        }
        Ok(expected_revision)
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

    async fn missing_cover_groups(
        &self,
        summary: &RatingSummary,
    ) -> Result<HashSet<String>, CollectionsError> {
        albums_without_art(
            self.deps,
            summary
                .release_group_fallbacks()
                .map(|group| (group, false, Some(group))),
        )
        .await
        .map_err(map_library_failure)
    }

    pub async fn list(&self, user_id: &str) -> Result<Vec<SmartPlaylist>, CollectionsError> {
        let (defs, summary) = self.owned(user_id).list().await?;
        let Some(summary) = summary else {
            return Ok(Vec::new());
        };
        let missing = self.missing_cover_groups(&summary).await?;
        Ok(defs
            .into_iter()
            .map(|def| summary.apply(def, &missing))
            .collect())
    }

    pub async fn get(&self, user_id: &str, id: String) -> Result<SmartPlaylist, CollectionsError> {
        let (def, summary) = self
            .owned(user_id)
            .get(id)
            .await?
            .ok_or(CollectionsError::NotFound)?;
        let missing = self.missing_cover_groups(&summary).await?;
        Ok(summary.apply(def, &missing))
    }

    pub async fn create(
        &self,
        user_id: &str,
        input: CreateSmartPlaylist,
    ) -> Result<(SmartPlaylist, bool), CollectionsError> {
        let key = input
            .idempotency_key
            .as_deref()
            .map(|key| {
                uuid::Uuid::parse_str(key)
                    .map_err(|_| CollectionsError::invalid("The idempotency key must be a UUID."))
            })
            .transpose()?;
        let (name, min_rating) = Self::validate(SmartPlaylistInput {
            name: input.name,
            min_rating: input.min_rating,
        })?;
        let (def, reused) = match self.owned(user_id).create(name, min_rating, key).await? {
            CreateOutcome::Created(def) => (def, false),
            CreateOutcome::Reused(def) => (def, true),
            CreateOutcome::KeyConflict => {
                return Err(CollectionsError::Conflict {
                    message: "This key belongs to a different request or a deleted playlist."
                        .to_owned(),
                });
            }
            CreateOutcome::LimitReached => {
                return Err(CollectionsError::invalid(&format!(
                    "You can save at most {MAX_SMART_PLAYLISTS} smart playlists"
                )));
            }
        };
        let summary = self.owned(user_id).rating_summary().await?;
        let missing = self.missing_cover_groups(&summary).await?;
        Ok((summary.apply(def, &missing), reused))
    }

    pub async fn update(
        &self,
        user_id: &str,
        id: String,
        expected_revision: Option<i64>,
        input: SmartPlaylistInput,
    ) -> Result<SmartPlaylist, CollectionsError> {
        let expected_revision = Self::check_expected_revision(expected_revision)?;
        let (name, min_rating) = Self::validate(input)?;
        let def = self
            .owned(user_id)
            .update(id, name, min_rating, expected_revision)
            .await?;
        let summary = self.owned(user_id).rating_summary().await?;
        let missing = self.missing_cover_groups(&summary).await?;
        Ok(summary.apply(def, &missing))
    }

    pub async fn delete(
        &self,
        user_id: &str,
        id: String,
        expected_revision: Option<i64>,
    ) -> Result<(), CollectionsError> {
        let expected_revision = Self::check_expected_revision(expected_revision)?;
        self.owned(user_id).delete(id, expected_revision).await
    }

    pub async fn tracks(
        &self,
        user_id: &str,
        id: String,
        page: PageRequest<MatchesCursor>,
    ) -> Result<Page<TrackView>, TracksError> {
        let playlist = self
            .owned(user_id)
            .definition(id)
            .await
            .map_err(CollectionsError::from)?
            .ok_or(CollectionsError::NotFound)?;
        let after = match page.after {
            Some(cursor)
                if cursor.playlist_id == playlist.id && cursor.revision == playlist.revision =>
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
        let matches = list_tracks(self.deps, user_id, &paging, &query, false, None).await?;
        let next = matches.next.map(|library_cursor| MatchesCursor {
            playlist_id: playlist.id,
            revision: playlist.revision,
            library_cursor,
        });
        Ok(Page::new(matches.items, next).with_total(matches.total))
    }
}
