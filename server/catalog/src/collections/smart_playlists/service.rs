//! Validation and store orchestration for private smart playlists.

use std::collections::HashSet;

use droppedneedle_kernel::page::{Page, PageRequest};

use super::store::{self, CreateOutcome, MAX_SMART_PLAYLISTS, RatingSummary, SmartPlaylistDef};
use super::{
    CreateSmartPlaylist, MAX_RULE_TRACKS, MatchesCursor, SmartPlaylist, SmartPlaylistDefinition,
    SmartPlaylistInput,
};
use crate::collections::error::CollectionsError;
use crate::local::{
    LibraryDeps,
    models::{ListPageQuery, TrackListSort, TrackQuery, TrackView},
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

/// Service layer for private smart playlists.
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

    fn validate(
        input: SmartPlaylistInput,
        user_id: &str,
    ) -> Result<(String, u8, Option<String>), CollectionsError> {
        let name = crate::collections::service::clean_name(&input.name)?;
        match (input.min_rating, input.definition) {
            (Some(rating @ 1..=5), None) => Ok((name, rating, None)),
            (None, Some(definition)) => {
                if definition.version != 1
                    || !(1..=MAX_RULE_TRACKS).contains(&definition.limit)
                    || matches!(
                        definition.sort,
                        TrackListSort::Random | TrackListSort::ServerPlays
                    )
                {
                    return Err(CollectionsError::invalid(
                        "Unsupported smart playlist definition",
                    ));
                }
                crate::local::track_rules::SmartTrackFilter::parse(
                    &encode(&definition.rules)?,
                    user_id,
                )
                .map_err(CollectionsError::invalid)?;
                Ok((name, 1, Some(encode(&definition)?)))
            }
            _ => Err(CollectionsError::invalid(
                "Supply either a rule definition or a minimum rating between 1 and 5.",
            )),
        }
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

    pub async fn list(
        &self,
        user_id: &str,
        include_rule_groups: bool,
    ) -> Result<Vec<SmartPlaylist>, CollectionsError> {
        let (defs, summary) = self.owned(user_id).list(include_rule_groups).await?;
        let missing = match &summary {
            Some(summary) => self.missing_cover_groups(summary).await?,
            None => HashSet::new(),
        };
        Ok(defs.into_iter()
            .filter_map(|def| {
                if let Some(summary) = summary.as_ref().filter(|_| def.definition.is_none()) {
                    return Some(summary.apply(def, &missing));
                }
                let Ok(Some(definition)) = definition(&def) else {
                    tracing::warn!(playlist_id = %def.id, "unreadable smart playlist definition omitted from list");
                    return None;
                };
                Some(SmartPlaylist {
                    id: def.id,
                    revision: def.revision,
                    name: def.name,
                    min_rating: None,
                    definition: Some(definition),
                    track_count: None,
                    cover_urls: Vec::new(),
                })
            })
            .collect())
    }

    pub async fn get(
        &self,
        user_id: &str,
        id: String,
        include_rule_groups: bool,
    ) -> Result<SmartPlaylist, CollectionsError> {
        let (def, summary) = self
            .owned(user_id)
            .get(id, include_rule_groups)
            .await?
            .ok_or(CollectionsError::NotFound)?;
        self.summarize(user_id, def, summary).await
    }

    async fn summarize(
        &self,
        user_id: &str,
        def: SmartPlaylistDef,
        ratings: Option<RatingSummary>,
    ) -> Result<SmartPlaylist, CollectionsError> {
        let Some(definition) = definition(&def)? else {
            let ratings = match ratings {
                Some(ratings) => ratings,
                None => self.owned(user_id).rating_summary().await?,
            };
            let missing = self.missing_cover_groups(&ratings).await?;
            return Ok(ratings.apply(def, &missing));
        };
        let page = ListPageQuery {
            limit: Some(i64::from(definition.limit.min(12))),
            ..Default::default()
        };
        let tracks = list_tracks(
            self.deps,
            user_id,
            &page,
            &track_query(&def, Some(&definition))?,
            false,
            None,
        )
        .await
        .map_err(map_library_failure)?;
        let mut seen_albums = HashSet::new();
        let cover_urls = tracks
            .items
            .into_iter()
            .filter_map(|track| {
                if track.art_missing || !seen_albums.insert(track.album_id.clone()) {
                    return None;
                }
                if track.cover_available {
                    Some(format!(
                        "/api/v3/library/albums/{}/artwork?size=250",
                        track.album_id
                    ))
                } else {
                    track
                        .release_group_mbid
                        .map(|group| format!("/api/v3/covers/release-group/{group}?size=250"))
                }
            })
            .take(4)
            .collect();
        let track_count = tracks.total.min(u64::from(definition.limit));
        Ok(SmartPlaylist {
            id: def.id,
            revision: def.revision,
            name: def.name,
            min_rating: None,
            definition: Some(definition),
            track_count: Some(track_count),
            cover_urls,
        })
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
        let (name, min_rating, definition) = Self::validate(
            SmartPlaylistInput {
                name: input.name,
                min_rating: input.min_rating,
                definition: input.definition,
            },
            user_id,
        )?;
        let (def, reused) = match self
            .owned(user_id)
            .create(name, min_rating, definition, key)
            .await?
        {
            CreateOutcome::Created(def) => (def, false),
            CreateOutcome::Reused(def) => (def, true),
            CreateOutcome::KeyConflict => {
                return Err(CollectionsError::Conflict {
                    message: "This key belongs to a different request or a deleted playlist."
                        .to_owned(),
                });
            }
            CreateOutcome::KeyLimitReached => {
                return Err(CollectionsError::invalid(
                    "This account has reached the smart playlist create key limit.",
                ));
            }
            CreateOutcome::LimitReached => {
                return Err(CollectionsError::invalid(&format!(
                    "You can save at most {MAX_SMART_PLAYLISTS} smart playlists"
                )));
            }
        };
        Ok((self.summarize(user_id, def, None).await?, reused))
    }

    pub async fn update(
        &self,
        user_id: &str,
        id: String,
        if_revision: Option<u64>,
        input: SmartPlaylistInput,
    ) -> Result<SmartPlaylist, CollectionsError> {
        let (name, min_rating, definition) = Self::validate(input, user_id)?;
        let def = self
            .owned(user_id)
            .update(id, name, min_rating, definition, if_revision)
            .await?;
        self.summarize(user_id, def, None).await
    }

    pub async fn delete(
        &self,
        user_id: &str,
        id: String,
        if_revision: Option<u64>,
    ) -> Result<(), CollectionsError> {
        self.owned(user_id).delete(id, if_revision).await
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
        let definition = definition(&playlist)?;
        let maximum = definition
            .as_ref()
            .map_or(u64::MAX, |def| u64::from(def.limit));
        let (after, seen) = match page.after {
            Some(cursor)
                if cursor.playlist_id == playlist.id
                    && cursor.revision == playlist.revision
                    && cursor.seen < maximum =>
            {
                (Some(cursor.library_cursor), cursor.seen)
            }
            Some(_) => {
                return Err(CollectionsError::invalid(
                    "Start from the first page of this playlist.",
                )
                .into());
            }
            None => (None, 0),
        };
        let paging = ListPageQuery {
            limit: Some((page.limit as u64).min(maximum - seen) as i64),
            after,
            ..Default::default()
        };
        let query = track_query(&playlist, definition.as_ref())?;
        let matches = list_tracks(self.deps, user_id, &paging, &query, false, None).await?;
        let seen = seen.saturating_add(matches.items.len() as u64);
        let next = matches
            .next
            .filter(|_| seen < maximum)
            .map(|library_cursor| MatchesCursor {
                playlist_id: playlist.id,
                revision: playlist.revision,
                library_cursor,
                seen,
            });
        Ok(Page::new(matches.items, next).with_total(matches.total.min(maximum)))
    }
}

fn encode(value: &impl serde::Serialize) -> Result<String, CollectionsError> {
    serde_json::to_string(value).map_err(|error| CollectionsError::Internal {
        cause: error.to_string(),
    })
}

fn definition(
    playlist: &SmartPlaylistDef,
) -> Result<Option<SmartPlaylistDefinition>, CollectionsError> {
    playlist
        .definition
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|error| CollectionsError::Internal {
            cause: error.to_string(),
        })
}

fn track_query(
    playlist: &SmartPlaylistDef,
    definition: Option<&SmartPlaylistDefinition>,
) -> Result<TrackQuery, CollectionsError> {
    Ok(match definition {
        Some(definition) => TrackQuery {
            rules: Some(encode(&definition.rules)?),
            sort: Some(definition.sort),
            order: Some(definition.order),
            ..Default::default()
        },
        None => TrackQuery {
            rating: Some(playlist.min_rating),
            ..Default::default()
        },
    })
}
