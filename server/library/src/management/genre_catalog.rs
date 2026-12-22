//! Admin Library Genre Catalog audit: reads every distinct genre tag currently
//! indexed in the library with exact album counts (unioned across raw spelling
//! variants and across collapsed canonical buckets with zero double-counting)
//! and evaluates them against a saved or draft profile's genre rules.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::runtime_config::sections::{
    GenreManagementSettings, GenreMode, LibraryManagementProfile,
};
use serde::Serialize;
use utoipa::ToSchema;

use super::genre::{self, CompiledGenreRules, GenreMatchSource, GenrePreviewStatus};
use super::models::ManagementError;
use super::profile;
use super::service::Management;
use super::settings::pin_profile;
use super::sql::{self, LiveGenreCatalogAlbumRow};

/// One distinct folded genre currently present in the library, with its raw
/// spelling variants, exact album/track counts, and rule preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibraryGenreCatalogItem {
    pub folded_name: String,
    pub name: String,
    pub raw_spellings: Vec<String>,
    pub variant_count: usize,
    pub album_count: i64,
    pub track_count: i64,
    pub mapped_to: Vec<String>,
    pub status: GenrePreviewStatus,
    pub source: GenreMatchSource,
}

/// One resulting canonical genre bucket after applying rules across the library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CanonicalGenreBucket {
    pub name: String,
    pub album_count: i64,
    pub track_count: i64,
    pub source_count: usize,
}

/// Complete admin audit of library genres evaluated under one profile or draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibraryGenreCatalogResponse {
    pub profile_id: String,
    pub profile_name: String,
    pub root_id: Option<String>,
    pub genres_enabled: bool,
    pub genres_mode: GenreMode,
    pub total_library_genres: usize,
    pub resulting_canonical_count: usize,
    pub mapped_count: usize,
    pub unmapped_count: usize,
    pub blocked_count: usize,
    pub items: Vec<LibraryGenreCatalogItem>,
    pub canonical_buckets: Vec<CanonicalGenreBucket>,
}

struct FoldedGroup {
    spellings: HashMap<String, i64>,
    album_ids: HashSet<String>,
    track_count: i64,
}

struct CanonicalAccum {
    display: String,
    album_ids: HashSet<String>,
    track_count: i64,
    source_count: usize,
}

impl Management {
    /// Resolve the profile used to evaluate the genre catalog:
    /// explicit `profile_id` > `root_id`'s assigned effective profile > default profile.
    pub(crate) fn resolve_genre_profile(
        &self,
        profile_id: Option<&str>,
        root_id: Option<&str>,
    ) -> Result<LibraryManagementProfile, ManagementError> {
        let raw_stored = self.settings()?;
        let stored = profile::effective_settings(&raw_stored);
        if let Some(pid) = profile_id.map(str::trim).filter(|s| !s.is_empty()) {
            return stored
                .profiles
                .iter()
                .find(|profile| profile.id == pid)
                .cloned()
                .ok_or_else(|| {
                    ManagementError::Invalid(
                        "That management profile does not exist; reload the page and pick another."
                            .to_owned(),
                    )
                });
        }
        if let Some(rid) = root_id.map(str::trim).filter(|s| !s.is_empty()) {
            let assignment = profile::root_assignment(&stored, rid);
            if let Ok(effective) = pin_profile(&stored, &assignment) {
                return Ok(effective);
            }
        }
        stored
            .profiles
            .iter()
            .find(|profile| profile.id == stored.default_profile_id)
            .or_else(|| stored.profiles.first())
            .cloned()
            .ok_or_else(|| {
                ManagementError::Invalid("No Library Management profile is configured.".to_owned())
            })
    }

    fn read_live_genre_rows(
        &self,
        root_id: Option<&str>,
    ) -> Result<Vec<LiveGenreCatalogAlbumRow>, ManagementError> {
        let root_owned = root_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.parts
            .db
            .read_long(
                "management.genre_catalog",
                &droppedneedle_kernel::db::CancelFlag::never(),
                |connection| -> Result<Vec<LiveGenreCatalogAlbumRow>, droppedneedle_kernel::db::DbError> {
                    match root_owned.as_deref() {
                        Some(rid) => {
                            let mut stmt = connection
                                .prepare_cached(sql::LIVE_GENRE_CATALOG_ALBUMS_ROOT.text())?;
                            let rows = stmt.query_map([rid], LiveGenreCatalogAlbumRow::read)?;
                            Ok(rows.collect::<Result<Vec<_>, _>>()?)
                        }
                        None => {
                            let mut stmt =
                                connection.prepare_cached(sql::LIVE_GENRE_CATALOG_ALBUMS.text())?;
                            let rows = stmt.query_map([], LiveGenreCatalogAlbumRow::read)?;
                            Ok(rows.collect::<Result<Vec<_>, _>>()?)
                        }
                    }
                },
            )
            .map_err(ManagementError::from)
    }

    /// Audit every distinct genre tag in the library (optionally scoped to one root)
    /// under the resolved profile's genre rules (or a supplied draft override).
    pub fn genre_catalog(
        &self,
        profile_id: Option<&str>,
        root_id: Option<&str>,
        draft_override: Option<&GenreManagementSettings>,
    ) -> Result<LibraryGenreCatalogResponse, ManagementError> {
        let resolved_profile = self.resolve_genre_profile(profile_id, root_id)?;
        let active_rules = draft_override.unwrap_or(&resolved_profile.genres);
        let compiled = CompiledGenreRules::compile(active_rules);
        let rows = self.read_live_genre_rows(root_id)?;

        let mut groups: HashMap<String, FoldedGroup> = HashMap::new();
        for row in rows {
            if row.folded_name.trim().is_empty() {
                continue;
            }
            let group = groups
                .entry(row.folded_name)
                .or_insert_with(|| FoldedGroup {
                    spellings: HashMap::new(),
                    album_ids: HashSet::new(),
                    track_count: 0,
                });
            *group.spellings.entry(row.name).or_insert(0) += row.track_count;
            group.album_ids.insert(row.local_album_id);
            group.track_count += row.track_count;
        }

        let mut items = Vec::with_capacity(groups.len());
        let mut canonical_accums: HashMap<String, CanonicalAccum> = HashMap::new();
        let mut mapped_count = 0usize;
        let mut unmapped_count = 0usize;
        let mut blocked_count = 0usize;

        for (folded_name, group) in groups {
            let mut spellings: Vec<(String, i64)> = group.spellings.into_iter().collect();
            spellings.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let display_name = spellings
                .first()
                .map(|(name, _)| name.clone())
                .unwrap_or_else(|| folded_name.clone());
            let raw_spellings: Vec<String> = spellings.into_iter().map(|(name, _)| name).collect();
            let variant_count = raw_spellings.len();

            let (preview, folded_outputs) =
                genre::evaluate_single_with_folded(&compiled, &display_name);
            match preview.status {
                GenrePreviewStatus::Mapped => mapped_count += 1,
                GenrePreviewStatus::Unmapped => unmapped_count += 1,
                GenrePreviewStatus::Blocked => blocked_count += 1,
            }

            let mut seen_outputs = HashSet::new();
            for (out, out_folded) in preview.outputs.iter().zip(folded_outputs) {
                if out_folded.is_empty() || !seen_outputs.insert(out_folded.clone()) {
                    continue;
                }
                let accum = canonical_accums
                    .entry(out_folded)
                    .or_insert_with(|| CanonicalAccum {
                        display: out.clone(),
                        album_ids: HashSet::new(),
                        track_count: 0,
                        source_count: 0,
                    });
                for album_id in &group.album_ids {
                    accum.album_ids.insert(album_id.clone());
                }
                accum.track_count += group.track_count;
                accum.source_count += 1;
            }

            let album_count = i64::try_from(group.album_ids.len()).unwrap_or(i64::MAX);
            items.push(LibraryGenreCatalogItem {
                folded_name,
                name: display_name,
                raw_spellings,
                variant_count,
                album_count,
                track_count: group.track_count,
                mapped_to: preview.outputs,
                status: preview.status,
                source: preview.source,
            });
        }

        items.sort_by(|a, b| {
            b.album_count
                .cmp(&a.album_count)
                .then_with(|| b.track_count.cmp(&a.track_count))
                .then_with(|| a.folded_name.cmp(&b.folded_name))
        });

        let mut canonical_entries: Vec<(String, CanonicalGenreBucket)> = canonical_accums
            .into_iter()
            .map(|(folded, accum)| {
                (
                    folded,
                    CanonicalGenreBucket {
                        name: accum.display,
                        album_count: i64::try_from(accum.album_ids.len()).unwrap_or(i64::MAX),
                        track_count: accum.track_count,
                        source_count: accum.source_count,
                    },
                )
            })
            .collect();
        canonical_entries.sort_by(|(af, a), (bf, b)| {
            b.album_count
                .cmp(&a.album_count)
                .then_with(|| b.track_count.cmp(&a.track_count))
                .then_with(|| af.cmp(bf))
        });
        let canonical_buckets: Vec<CanonicalGenreBucket> = canonical_entries
            .into_iter()
            .map(|(_, bucket)| bucket)
            .collect();

        Ok(LibraryGenreCatalogResponse {
            profile_id: resolved_profile.id,
            profile_name: resolved_profile.name,
            root_id: root_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            genres_enabled: active_rules.enabled,
            genres_mode: active_rules.mode,
            total_library_genres: items.len(),
            resulting_canonical_count: canonical_buckets.len(),
            mapped_count,
            unmapped_count,
            blocked_count,
            items,
            canonical_buckets,
        })
    }

    /// Distinct library genre display names (most frequent spelling per folded name),
    /// for exporting an editable template of all tags currently in the library.
    pub fn library_genre_names(
        &self,
        root_id: Option<&str>,
    ) -> Result<Vec<String>, ManagementError> {
        let rows = self.read_live_genre_rows(root_id)?;
        let mut by_folded: HashMap<String, HashMap<String, i64>> = HashMap::new();
        for row in rows {
            if row.folded_name.trim().is_empty() {
                continue;
            }
            *by_folded
                .entry(row.folded_name)
                .or_default()
                .entry(row.name)
                .or_insert(0) += row.track_count;
        }
        let mut names: Vec<String> = by_folded
            .into_values()
            .filter_map(|spellings| {
                spellings
                    .into_iter()
                    .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                    .map(|(name, _)| name)
            })
            .collect();
        names.sort_by_key(|name| name.to_lowercase());
        Ok(names)
    }
}
