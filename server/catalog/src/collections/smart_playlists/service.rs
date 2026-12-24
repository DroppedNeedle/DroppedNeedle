//! Validation, artist resolution, summary caching, and store orchestration for
//! saved rule-group smart playlists.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::page::{Page, PageRequest};
use rusqlite::types::Value;

use super::cache::{CachedSummary, SmartSummaryCache, UserSmartSnapshot};
use super::nsp::{self, ArtistMatch, NspImport, NspImportRequest};
use super::sql;
use super::store::{
    self, CreateOutcome, DefinitionLookup, MAX_SMART_PLAYLISTS, Owned, SavePayload,
    SmartPlaylistDef,
};
use super::{CreateSmartPlaylist, MatchesCursor, SmartPlaylist, SmartPlaylistInput};
use crate::collections::db::StoreError as DbStoreError;
use crate::collections::error::CollectionsError;
use crate::local::view::Seen;
use crate::local::view::kept::kept_rows;
use crate::local::{
    LibraryDeps,
    models::TrackView,
    rules::{MAX_PLAYLIST_LIMIT, MIN_PLAYLIST_LIMIT, TrackRule, validate_cursor_clock},
    services::{LibraryFailure, albums_without_art, list_smart_tracks},
    store::LocalCatalog,
    view::LibraryView,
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

pub(super) fn map_library_failure(error: LibraryFailure) -> CollectionsError {
    match error {
        LibraryFailure::NotFound => CollectionsError::NotFound,
        LibraryFailure::InvalidInput(message) => CollectionsError::InvalidInput { message },
        LibraryFailure::Forbidden(message) => CollectionsError::Forbidden { message },
        LibraryFailure::Busy(operation) => CollectionsError::Busy { operation },
        LibraryFailure::Internal(cause) => CollectionsError::Internal { cause },
    }
}

/// The shared snapshot read used by the saved-playlist service and app port.
pub(super) async fn snapshot_for(
    catalog: &LocalCatalog,
    clock: &dyn Clock,
    summaries: &SmartSummaryCache,
    sound_enabled: bool,
    user_id: &str,
) -> Result<Arc<UserSmartSnapshot>, CollectionsError> {
    summaries
        .get_or_compute(
            user_id,
            catalog.db(),
            clock,
            sound_enabled,
            |commit, now_ms| {
                Owned {
                    db: catalog.db(),
                    clock,
                    user_id: user_id.to_owned(),
                }
                .compute_snapshot(commit, now_ms, sound_enabled)
            },
        )
        .await
        .map_err(CollectionsError::from)
}

fn build_playlist(
    def: &SmartPlaylistDef,
    summary: Option<&CachedSummary>,
    snapshot_artists: &HashMap<String, String>,
    missing_groups: &HashSet<String>,
) -> SmartPlaylist {
    let track_count = summary.map_or(0, |s| s.track_count);
    let mut cover_urls = Vec::with_capacity(4);
    if let Some(summary) = summary {
        for candidate in &summary.covers {
            if candidate
                .release_group_mbid
                .as_deref()
                .is_some_and(|group| missing_groups.contains(group))
            {
                continue;
            }
            if !cover_urls
                .iter()
                .any(|existing| existing == &candidate.cover_url)
            {
                cover_urls.push(candidate.cover_url.clone());
                if cover_urls.len() == 4 {
                    break;
                }
            }
        }
    }
    let mut artist_names = HashMap::new();
    for artist_id in def.rule_group.artist_ids() {
        if let Some(display_name) = snapshot_artists.get(artist_id) {
            artist_names.insert(artist_id.to_owned(), display_name.clone());
        }
    }
    SmartPlaylist {
        id: def.id.clone(),
        revision: def.revision,
        name: def.name.clone(),
        rule_group: def.rule_group.clone(),
        sort: def.sort,
        order: def.order,
        limit: def.limit,
        track_count,
        cover_urls,
        artist_names,
    }
}

/// Service layer for private rule-group smart playlists.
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

    async fn validate_payload(
        &self,
        input: SmartPlaylistInput,
    ) -> Result<SavePayload, CollectionsError> {
        let name = crate::collections::service::clean_name(&input.name)?;
        if let Some(limit) = input.limit
            && !(MIN_PLAYLIST_LIMIT..=MAX_PLAYLIST_LIMIT).contains(&limit)
        {
            return Err(CollectionsError::invalid(&format!(
                "Limit must be between {MIN_PLAYLIST_LIMIT} and {MAX_PLAYLIST_LIMIT}"
            )));
        }
        let mut rule_group = input
            .rule_group
            .validate()
            .map_err(|message| CollectionsError::invalid(&message))?;

        let mut asked_artists: Vec<String> = Vec::new();
        for artist_id in rule_group.artist_ids() {
            if !asked_artists.iter().any(|existing| existing == artist_id) {
                asked_artists.push(artist_id.to_owned());
            }
        }
        if !asked_artists.is_empty() {
            let resolved = self
                .deps
                .catalog
                .resolve_current_artists(asked_artists)
                .await
                .map_err(|error| map_library_failure(LibraryFailure::from(error)))?;
            for rule in rule_group.leaves_mut() {
                if let TrackRule::Artist { artist_id, .. }
                | TrackRule::AlbumArtist { artist_id, .. } = rule
                {
                    let Some(live_id) = resolved.get(artist_id.as_str()) else {
                        return Err(CollectionsError::invalid(
                            "One or more artists in this rule do not exist in your library.",
                        ));
                    };
                    *artist_id = live_id.clone();
                }
            }
        }

        Ok(SavePayload {
            name,
            rule_group,
            sort: input.sort,
            order: input.order,
            limit: input.limit,
        })
    }

    pub(super) async fn snapshot(
        &self,
        user_id: &str,
    ) -> Result<Arc<UserSmartSnapshot>, CollectionsError> {
        snapshot_for(
            &self.deps.catalog,
            self.deps.clock.as_ref(),
            &self.deps.smart_summaries,
            self.deps.sound_analysis_enabled(),
            user_id,
        )
        .await
    }

    async fn missing_cover_groups<'b>(
        &self,
        summaries: impl Iterator<Item = &'b CachedSummary>,
    ) -> Result<HashSet<String>, CollectionsError> {
        let groups: Vec<&str> = summaries
            .flat_map(|summary| summary.covers.iter())
            .filter_map(|candidate| candidate.release_group_mbid.as_deref())
            .collect();
        albums_without_art(
            self.deps,
            groups.into_iter().map(|group| (group, false, Some(group))),
        )
        .await
        .map_err(map_library_failure)
    }

    pub async fn list(&self, user_id: &str) -> Result<Vec<SmartPlaylist>, CollectionsError> {
        let snapshot = self.snapshot(user_id).await?;
        if snapshot.defs.is_empty() {
            return Ok(Vec::new());
        }
        let missing = self
            .missing_cover_groups(snapshot.summaries.values())
            .await?;
        Ok(snapshot
            .defs
            .iter()
            .map(|def| {
                build_playlist(
                    def,
                    snapshot.summaries.get(&def.id),
                    &snapshot.artist_names,
                    &missing,
                )
            })
            .collect())
    }

    pub async fn get(&self, user_id: &str, id: String) -> Result<SmartPlaylist, CollectionsError> {
        let snapshot = self.snapshot(user_id).await?;
        if snapshot.corrupt_ids.contains(&id) {
            return Err(CollectionsError::Internal {
                cause: format!("smart playlist {id} has an unreadable rule definition"),
            });
        }
        let def = snapshot
            .defs
            .iter()
            .find(|def| def.id == id)
            .ok_or(CollectionsError::NotFound)?;
        let summary = snapshot.summaries.get(&def.id);
        let missing = self.missing_cover_groups(summary.into_iter()).await?;
        Ok(build_playlist(
            def,
            summary,
            &snapshot.artist_names,
            &missing,
        ))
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
        let payload = self
            .validate_payload(SmartPlaylistInput {
                name: input.name,
                rule_group: input.rule_group,
                sort: input.sort,
                order: input.order,
                limit: input.limit,
            })
            .await?;
        let (def, reused) = match self.owned(user_id).create(payload, key).await? {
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
        let playlist = self.get(user_id, def.id).await?;
        Ok((playlist, reused))
    }

    pub async fn update(
        &self,
        user_id: &str,
        id: String,
        expected_revision: Option<i64>,
        input: SmartPlaylistInput,
    ) -> Result<SmartPlaylist, CollectionsError> {
        let expected_revision = Self::check_expected_revision(expected_revision)?;
        let payload = self.validate_payload(input).await?;
        let def = self
            .owned(user_id)
            .update(id, payload, expected_revision)
            .await?;
        self.get(user_id, def.id).await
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
        view: &LibraryView,
        id: String,
        page: PageRequest<MatchesCursor>,
        seed: Option<u32>,
    ) -> Result<Page<TrackView>, TracksError> {
        if page.after.is_some() && seed.is_some() {
            return Err(CollectionsError::invalid("Seed only applies to the first page.").into());
        }
        let user_id = view.user_id();
        let playlist = match self
            .owned(user_id)
            .definition(id.clone())
            .await
            .map_err(CollectionsError::from)?
        {
            DefinitionLookup::Found(def) => def,
            DefinitionLookup::Missing => return Err(CollectionsError::NotFound.into()),
            DefinitionLookup::Corrupt(error) => {
                tracing::error!(
                    playlist_id = %id,
                    user_id = %user_id,
                    %error,
                    "smart playlist has unreadable rule definition"
                );
                return Err(CollectionsError::Internal {
                    cause: format!("smart playlist {id} has an unreadable rule definition"),
                }
                .into());
            }
        };
        let now_ms = self.deps.clock.now_ms();
        let pins = playlist.rule_group.uses_clock() || playlist.sort.reads_plays();
        let (yielded, after, snapshot_at, next_at) = match page.after {
            Some(cursor) if cursor.p == playlist.id && cursor.r == playlist.revision => {
                if pins {
                    let Some(at) = cursor.at else {
                        return Err(CollectionsError::invalid(
                            "Start from the first page of this playlist.",
                        )
                        .into());
                    };
                    let snapshot_at =
                        validate_cursor_clock(at, now_ms).map_err(CollectionsError::invalid)?;
                    (cursor.y, Some(cursor.k), snapshot_at, Some(snapshot_at))
                } else if cursor.at.is_some() {
                    return Err(CollectionsError::invalid(
                        "Start from the first page of this playlist.",
                    )
                    .into());
                } else {
                    (cursor.y, Some(cursor.k), now_ms, None)
                }
            }
            Some(_) => {
                return Err(CollectionsError::invalid(
                    "Start from the first page of this playlist.",
                )
                .into());
            }
            None => (0, None, now_ms, pins.then_some(now_ms)),
        };
        if let Some(cap) = playlist.limit {
            let cap_u64 = u64::from(cap);
            if yielded >= cap_u64 {
                return Ok(Page::new::<MatchesCursor>(Vec::new(), None).with_total(cap_u64));
            }
        }
        let page_limit = page.limit as u64;
        let fetch_limit = match playlist.limit {
            Some(cap) => page_limit.min(u64::from(cap).saturating_sub(yielded)),
            None => page_limit,
        };
        let passes_seed = if after.is_some() { None } else { seed };
        let matches = list_smart_tracks(
            self.deps,
            view,
            &playlist.rule_group,
            snapshot_at,
            playlist.sort.to_smart_sort(),
            playlist.order.is_desc(),
            fetch_limit,
            after,
            passes_seed,
        )
        .await?;
        let total = playlist
            .limit
            .map_or(matches.total, |cap| matches.total.min(u64::from(cap)));
        let new_yielded = yielded.saturating_add(matches.items.len() as u64);
        let more_within_limit = playlist
            .limit
            .is_none_or(|cap| new_yielded < u64::from(cap));
        let next = if more_within_limit {
            matches.next.map(|k| MatchesCursor {
                p: playlist.id,
                r: playlist.revision,
                y: new_yielded,
                at: next_at,
                k,
            })
        } else {
            None
        };
        Ok(Page::new(matches.items, next).with_total(total))
    }

    /// Decode an uploaded Navidrome `.nsp` smart playlist into a draft and a
    /// kept/skipped report. One batched artist lookup; nothing is saved.
    pub async fn import_nsp(
        &self,
        view: &LibraryView,
        request: NspImportRequest,
    ) -> Result<NspImport, CollectionsError> {
        let decoded = nsp::decode(&request.content, request.file_name.as_deref())
            .map_err(|message| CollectionsError::invalid(&message))?;
        let names = decoded.folded_names();
        let lookup = if names.is_empty() {
            HashMap::new()
        } else {
            let payload = serde_json::to_string(&names).unwrap_or_else(|_| "[]".to_owned());
            let view = view.clone();
            self.deps
                .catalog
                .db()
                .read(
                    "smart playlist nsp artists",
                    move |conn| -> Result<HashMap<String, Vec<ArtistMatch>>, DbStoreError> {
                        let seen = Seen::rule_in(conn, &view).map_err(DbStoreError::from)?;
                        let found = kept_rows(
                            conn,
                            &seen,
                            sql::artists_by_folded_name,
                            &[Value::Text(payload)],
                            sql::FoldedArtist::read,
                        )
                        .map_err(DbStoreError::from)?;
                        let mut map: HashMap<String, Vec<ArtistMatch>> = HashMap::new();
                        for row in found {
                            map.entry(row.folded).or_default().push(ArtistMatch {
                                id: row.id,
                                display_name: row.display_name,
                            });
                        }
                        Ok(map)
                    },
                )
                .await?
        };
        nsp::convert(decoded, &lookup).map_err(|error| {
            tracing::error!(%error, "smart playlist nsp draft failed validation");
            CollectionsError::Internal {
                cause: format!("smart playlist nsp draft failed validation: {error}"),
            }
        })
    }
}
