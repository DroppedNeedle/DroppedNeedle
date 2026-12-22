//! Stateless real-album draft preview (`POST /api/v3/library/management/preview-sample`).
//!
//! Validates a draft profile and optional unsaved naming/tagging scripts purely
//! in memory, picks either the requested album, one live matched album, or a
//! built-in synthetic example when the library has none, and returns a
//! 9-aspect receipt without writing jobs, plan rows, blobs, artist links, or
//! running any network or audio decode work.

use std::collections::{BTreeMap, BTreeSet};

use droppedneedle_kernel::runtime_config::sections::{
    LibraryManagementProfile, NamingScript, TaggingScript,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::enrich::{LiveSources, credits_wanted, names_wanted};
use super::models::{ManagementError, PinnedProfile, PlannedItem, album_will_fetch_on_apply};
use super::planner::{self, PlanContext};
use super::profile::{self, CompiledScripts, NamingFacts, fold_script_names};
use super::script::{self, MAX_SOURCE_CHARACTERS, Variables};
use super::selection::{self, AlbumScope};
use super::service::Management;
use super::settings::{
    check_tagging_language, validate_naming_language, validate_path_rule_condition,
};
use super::store;
use crate::import::naming::{ExampleAlbum, example_track};
use crate::tags::picard::release_tags;

/// Request body for stateless draft profile preview.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SamplePreviewRequest {
    pub profile: LibraryManagementProfile,
    #[serde(default)]
    pub naming_scripts: Option<Vec<NamingScript>>,
    #[serde(default)]
    pub tagging_scripts: Option<Vec<TaggingScript>>,
    #[serde(default)]
    pub local_album_id: Option<String>,
    #[serde(default)]
    pub root_id: Option<String>,
}

/// One tag field change shown in the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleTagChangeView {
    pub field: String,
    pub before: Vec<String>,
    pub after: Vec<String>,
}

/// Tags aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleTagsAspect {
    pub enabled: bool,
    pub normalize_tags: bool,
    pub changed_track_count: usize,
    pub scrubbed_tag_count: usize,
    pub sample_changes: Vec<SampleTagChangeView>,
}

/// Genres aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleGenresAspect {
    pub enabled: bool,
    pub sources: Vec<String>,
    pub sample_values: Vec<String>,
    pub deferred: bool,
}

/// Embedded artwork aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleEmbeddedArtworkAspect {
    pub enabled: bool,
    pub changed_track_count: usize,
    pub deferred: bool,
}

/// External cover aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleExternalCoverAspect {
    pub enabled: bool,
    pub generated_paths: Vec<String>,
    pub deferred: bool,
}

/// One before/after relative path pair shown in the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SamplePathChangeView {
    pub before_relative_path: String,
    pub after_relative_path: String,
    pub changed: bool,
}

/// Naming and paths aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleNamingAspect {
    pub rename_enabled: bool,
    pub move_enabled: bool,
    pub changed_track_count: usize,
    pub samples: Vec<SamplePathChangeView>,
}

/// One sidecar file move shown in the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleSidecarMoveView {
    pub source_relative_path: String,
    pub destination_relative_path: String,
}

/// Sidecars aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleSidecarsAspect {
    pub enabled: bool,
    pub moves: Vec<SampleSidecarMoveView>,
}

/// Lyrics aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleLyricsAspect {
    pub enabled: bool,
    pub changed_track_count: usize,
    pub generated_paths: Vec<String>,
    pub deferred: bool,
}

/// ReplayGain aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleReplayGainAspect {
    pub enabled: bool,
    pub changed_track_count: usize,
    pub deferred: bool,
}

/// Identity, AcoustID, and relationship credits aspect of the sample receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SampleIdentityCreditsAspect {
    pub acoustid_enabled: bool,
    pub credits_enabled: bool,
    pub changed_fields: Vec<String>,
    pub deferred: bool,
}

/// 9-aspect stateless draft profile receipt.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementSampleReceiptResponse {
    pub local_album_id: Option<String>,
    pub album_title: String,
    pub artist_name: Option<String>,
    pub year: Option<i64>,
    pub album_has_cover: bool,
    pub track_count: usize,
    pub is_synthetic: bool,
    pub will_fetch_on_apply: Vec<String>,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
    pub tags: SampleTagsAspect,
    pub genres: SampleGenresAspect,
    pub embedded_artwork: SampleEmbeddedArtworkAspect,
    pub external_cover: SampleExternalCoverAspect,
    pub naming_and_paths: SampleNamingAspect,
    pub sidecars: SampleSidecarsAspect,
    pub lyrics: SampleLyricsAspect,
    pub replaygain: SampleReplayGainAspect,
    pub identity_and_credits: SampleIdentityCreditsAspect,
}

const MAX_SAMPLE_TAG_CHANGES: usize = 32;
const MAX_SAMPLE_PATHS: usize = 16;

impl Management {
    /// Preview a draft profile and optional draft scripts against a real album
    /// (or synthetic fallback) with zero DB writes, zero blobs, zero network
    /// calls, and zero audio decoding. Blocking.
    pub fn preview_sample(
        &self,
        request: SamplePreviewRequest,
    ) -> Result<ManagementSampleReceiptResponse, ManagementError> {
        let stored = self.settings()?;
        let naming_scripts = request
            .naming_scripts
            .unwrap_or_else(|| stored.naming_scripts.clone());
        let tagging_scripts = request
            .tagging_scripts
            .unwrap_or_else(|| stored.tagging_scripts.clone());
        let pinned = validate_and_pin_draft(&request.profile, &naming_scripts, &tagging_scripts)?;

        let root_id = request
            .root_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let chosen = self
            .parts
            .db
            .read_blocking("management.sample_pick_album", |conn| {
                let found = if let Some(album_id) = request.local_album_id.as_deref() {
                    let pair = store::album_by_id_if_live(conn, album_id)?.ok_or(
                        ManagementError::NotFound("That album does not exist in the library."),
                    )?;
                    Some(pair)
                } else {
                    store::pick_sample_matched_album(conn, root_id)?
                };
                let Some((found_id, album_revision)) = found else {
                    return Ok::<_, ManagementError>(None);
                };
                let scope = AlbumScope {
                    album_id: found_id,
                    album_revision,
                    track_ids: None,
                };
                let tracks = selection::tracks(conn, &scope)?;
                if tracks.is_empty() {
                    if request.local_album_id.is_some() {
                        return Err(ManagementError::NotFound(
                            "That album has no indexed tracks.",
                        ));
                    }
                    return Ok(None);
                }
                let meta = store::album_display_meta(conn, &scope.album_id)?;
                Ok(Some((scope, tracks, meta)))
            })?;

        let Some((scope, tracks, meta)) = chosen else {
            return Ok(build_synthetic_receipt(&pinned));
        };

        let scripts = CompiledScripts::new(&pinned);
        let sandbox = self.parts.publishing.publish_sandbox().map_err(|error| {
            ManagementError::Conflict(format!("No library folder can be written: {error}"))
        })?;
        let registry = self.parts.core.live_registry();
        let ctx = PlanContext {
            parts: &self.parts,
            pinned: &pinned,
            scripts: &scripts,
            sandbox: &sandbox,
            registry: &registry,
            target_root: None,
            manage_unconfirmed: planner::manage_unconfirmed(&self.parts),
            tag_edit: None,
            job_id: "sample-preview",
            analysis_until: std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
            analysis_spent: std::sync::Mutex::default(),
            wide: false,
            activation_dry_run: false,
            live: LiveSources::NONE,
            persist_side_effects: false,
            hash_source_files: false,
            defer_unmanaged_hash: false,
            force_local_tags: false,
            persisted_blobs: std::sync::Mutex::default(),
            folders: std::sync::Mutex::default(),
        };
        let items = planner::plan_album(&ctx, &scope, &tracks, 0, 0, true, None)?;
        let (title, artist_name, year, has_cover) = match meta {
            Some(meta) => (
                meta.title,
                meta.album_artist_name,
                meta.year,
                meta.has_cover,
            ),
            None => (scope.album_id.clone(), None, None, false),
        };
        Ok(build_real_receipt(
            &pinned.profile,
            &scope.album_id,
            title,
            artist_name,
            year,
            has_cover,
            &items,
        ))
    }
}

fn validate_and_pin_draft(
    profile: &LibraryManagementProfile,
    naming_scripts: &[NamingScript],
    tagging_scripts: &[TaggingScript],
) -> Result<PinnedProfile, ManagementError> {
    let naming_script = naming_scripts
        .iter()
        .find(|script| script.id == profile.organization.naming_script_id)
        .cloned()
        .ok_or_else(|| {
            ManagementError::Invalid("The profile references an unknown naming script.".to_owned())
        })?;
    validate_naming_script_in_memory(&naming_script)?;

    let multi_disc_naming_script = match profile.organization.multi_disc_naming_script_id.as_deref()
    {
        Some(id) if !id.is_empty() => {
            let script = naming_scripts
                .iter()
                .find(|script| script.id == id)
                .cloned()
                .ok_or_else(|| {
                    ManagementError::Invalid(
                        "The profile references an unknown multi-disc naming script.".to_owned(),
                    )
                })?;
            validate_naming_script_in_memory(&script)?;
            Some(script)
        }
        _ => None,
    };

    let mut profile = profile.clone();
    if profile.organization.path_rules.len() > 100 {
        return Err(ManagementError::Invalid(
            "A profile has too many path rules.".to_owned(),
        ));
    }
    let mut rule_ids = BTreeSet::new();
    for rule in &mut profile.organization.path_rules {
        let id = rule.id.trim();
        if id.is_empty() || id.len() > 120 || id.contains('\0') {
            return Err(ManagementError::Invalid(
                "Every path rule needs a valid ID.".to_owned(),
            ));
        }
        if !rule_ids.insert(id.to_owned()) {
            return Err(ManagementError::Invalid(
                "Every path rule in a profile needs a unique ID.".to_owned(),
            ));
        }
        let label = if rule.label.trim().is_empty() {
            format!("Path rule \"{id}\"")
        } else {
            format!("Path rule \"{}\"", rule.label.trim())
        };
        rule.multi_disc_template = rule
            .multi_disc_template
            .take()
            .filter(|source| !source.trim().is_empty());
        let multi_disc_too_long = rule
            .multi_disc_template
            .as_deref()
            .is_some_and(|source| source.chars().count() > MAX_SOURCE_CHARACTERS);
        if rule.condition.chars().count() > MAX_SOURCE_CHARACTERS
            || rule.template.chars().count() > MAX_SOURCE_CHARACTERS
            || multi_disc_too_long
        {
            return Err(ManagementError::Invalid(format!(
                "{label} is longer than {MAX_SOURCE_CHARACTERS} characters."
            )));
        }
        validate_path_rule_condition(&rule.condition, &label)
            .map_err(|error| ManagementError::Invalid(error.to_string()))?;
        validate_naming_language(&rule.template, &label)
            .map_err(|error| ManagementError::Invalid(error.to_string()))?;
        if let Some(multi) = rule.multi_disc_template.as_deref() {
            validate_naming_language(multi, &label)
                .map_err(|error| ManagementError::Invalid(error.to_string()))?;
        }
    }

    let mut resolved_tagging = Vec::with_capacity(profile.metadata.tagging_script_ids.len());
    for id in &profile.metadata.tagging_script_ids {
        let script = tagging_scripts
            .iter()
            .find(|script| script.id == *id)
            .cloned()
            .ok_or_else(|| {
                ManagementError::Invalid(
                    "The profile references an unknown tagging script.".to_owned(),
                )
            })?;
        if script.source.chars().count() > MAX_SOURCE_CHARACTERS {
            return Err(ManagementError::Invalid(format!(
                "Tagging script \"{}\" is longer than {MAX_SOURCE_CHARACTERS} characters.",
                script.name
            )));
        }
        if let Err(fault) = check_tagging_language(&script.source) {
            return Err(ManagementError::Invalid(format!(
                "Tagging script \"{}\": {} (line {}, column {}).",
                script.name, fault.fault.message, fault.fault.line, fault.fault.column
            )));
        }
        resolved_tagging.push(script);
    }

    Ok(PinnedProfile {
        profile,
        naming_script,
        multi_disc_naming_script,
        tagging_scripts: resolved_tagging,
        overrides: None,
        root_profiles: std::collections::BTreeMap::new(),
    })
}

fn validate_naming_script_in_memory(script: &NamingScript) -> Result<(), ManagementError> {
    if script.source.chars().count() > MAX_SOURCE_CHARACTERS {
        return Err(ManagementError::Invalid(format!(
            "Naming script \"{}\" is longer than {MAX_SOURCE_CHARACTERS} characters.",
            script.name
        )));
    }
    let label = if script.name.trim().is_empty() {
        "Naming script"
    } else {
        script.name.trim()
    };
    validate_naming_language(&script.source, label)
        .map_err(|error| ManagementError::Invalid(error.to_string()))
}

fn is_identity_or_credit_field(field: &str) -> bool {
    field.starts_with("musicbrainz_")
        || field.starts_with("acoustid_")
        || matches!(
            field,
            "composer"
                | "lyricist"
                | "conductor"
                | "performer"
                | "arranger"
                | "remixer"
                | "producer"
                | "engineer"
                | "mixer"
                | "dj_mixer"
                | "director"
                | "writer"
                | "work"
        )
}

fn is_lyrics_field(field: &str) -> bool {
    field == "lyrics" || field.starts_with("lyrics:")
}

fn is_replaygain_field(field: &str) -> bool {
    field.starts_with("replaygain_")
}

fn genre_source_labels(profile: &LibraryManagementProfile) -> Vec<String> {
    profile
        .genres
        .sources
        .iter()
        .map(|source| {
            serde_json::to_value(source)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("{source:?}").to_ascii_lowercase())
        })
        .collect()
}

fn acoustid_is_enabled(profile: &LibraryManagementProfile) -> bool {
    use droppedneedle_kernel::runtime_config::sections::FieldMode;
    profile.metadata.enabled
        && profile.metadata.fields.iter().any(|field| {
            (field.field == "acoustid_id" || field.field == "acoustid_fingerprint")
                && !matches!(field.mode, FieldMode::Disabled | FieldMode::Preserve)
                && !profile.metadata.preserve_fields.contains(&field.field)
        })
}

fn json_value_to_strings(value: &serde_json::Value) -> Vec<String> {
    match value {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Null => None,
                other => Some(other.to_string()),
            })
            .collect(),
        other => vec![other.to_string()],
    }
}

fn build_real_receipt(
    profile: &LibraryManagementProfile,
    album_id: &str,
    album_title: String,
    artist_name: Option<String>,
    year: Option<i64>,
    album_has_cover: bool,
    items: &[PlannedItem],
) -> ManagementSampleReceiptResponse {
    let will_fetch_on_apply = album_will_fetch_on_apply(items);
    let deferred_set: BTreeSet<&str> = will_fetch_on_apply.iter().map(String::as_str).collect();

    let mut warnings = Vec::new();
    let mut blockers = Vec::new();
    let mut seen_warnings = BTreeSet::new();
    let mut seen_blockers = BTreeSet::new();

    let mut tag_changed_tracks = 0usize;
    let mut scrubbed_tag_count = 0usize;
    let mut sample_tag_changes = Vec::new();
    let mut seen_tag_fields = BTreeSet::new();

    let mut genre_values = BTreeSet::new();
    let mut embedded_art_changed = 0usize;
    let mut external_cover_paths = Vec::new();
    let mut path_changed_tracks = 0usize;
    let mut path_samples = Vec::new();
    let mut sidecar_moves = Vec::new();
    let mut lyrics_changed_tracks = 0usize;
    let mut lyrics_generated_paths = Vec::new();
    let mut replaygain_changed_tracks = 0usize;
    let mut identity_changed_fields = BTreeSet::new();

    for item in items {
        for warning in &item.facts.warnings {
            if seen_warnings.insert(warning.clone()) {
                warnings.push(warning.clone());
            }
        }
        for blocker in &item.facts.blockers {
            if seen_blockers.insert(blocker.clone()) {
                blockers.push(blocker.clone());
            }
        }
        if item.diff.tags_changed {
            tag_changed_tracks += 1;
        }
        scrubbed_tag_count += item.diff.scrubbed_raw_tags.len();
        if item.diff.artwork_changed {
            embedded_art_changed += 1;
        }
        if item.diff.path_changed {
            path_changed_tracks += 1;
        }
        if path_samples.len() < MAX_SAMPLE_PATHS {
            let after_rel = item
                .dest_rel
                .clone()
                .unwrap_or_else(|| item.source_rel.clone());
            path_samples.push(SamplePathChangeView {
                before_relative_path: item.source_rel.clone(),
                after_relative_path: after_rel,
                changed: item.diff.path_changed,
            });
        }
        for sidecar in &item.diff.sidecars {
            sidecar_moves.push(SampleSidecarMoveView {
                source_relative_path: sidecar.source_relative_path.clone(),
                destination_relative_path: sidecar.destination_relative_path.clone(),
            });
        }

        let mut track_has_lyrics = false;
        let mut track_has_rg = false;
        for generated in &item.diff.generated {
            if generated.kind == "artwork" {
                external_cover_paths.push(generated.destination_relative_path.clone());
            } else if generated.kind == "lyrics" {
                lyrics_generated_paths.push(generated.destination_relative_path.clone());
                track_has_lyrics = true;
            }
        }

        for mutation in &item.diff.field_mutations {
            let after_values = json_value_to_strings(&mutation.after);
            if sample_tag_changes.len() < MAX_SAMPLE_TAG_CHANGES
                && seen_tag_fields.insert(mutation.name.clone())
            {
                sample_tag_changes.push(SampleTagChangeView {
                    field: mutation.name.clone(),
                    before: json_value_to_strings(&mutation.before),
                    after: after_values.clone(),
                });
            }
            if mutation.name == "genre" || mutation.name == "genres" {
                for value in after_values {
                    genre_values.insert(value);
                }
            }
            if is_lyrics_field(&mutation.name) {
                track_has_lyrics = true;
            }
            if is_replaygain_field(&mutation.name) {
                track_has_rg = true;
            }
            if is_identity_or_credit_field(&mutation.name) {
                identity_changed_fields.insert(mutation.name.clone());
            }
        }
        if track_has_lyrics {
            lyrics_changed_tracks += 1;
        }
        if track_has_rg {
            replaygain_changed_tracks += 1;
        }
    }

    external_cover_paths.sort();
    external_cover_paths.dedup();
    lyrics_generated_paths.sort();
    lyrics_generated_paths.dedup();

    ManagementSampleReceiptResponse {
        local_album_id: Some(album_id.to_owned()),
        album_title,
        artist_name,
        year,
        album_has_cover,
        track_count: items.len(),
        is_synthetic: false,
        will_fetch_on_apply: will_fetch_on_apply.clone(),
        warnings,
        blockers,
        tags: SampleTagsAspect {
            enabled: profile.metadata.enabled,
            normalize_tags: profile.metadata.normalize_tags,
            changed_track_count: tag_changed_tracks,
            scrubbed_tag_count,
            sample_changes: sample_tag_changes,
        },
        genres: SampleGenresAspect {
            enabled: profile.genres.enabled,
            sources: genre_source_labels(profile),
            sample_values: genre_values.into_iter().collect(),
            deferred: deferred_set.contains("listenbrainz"),
        },
        embedded_artwork: SampleEmbeddedArtworkAspect {
            enabled: profile.artwork.embedded_enabled,
            changed_track_count: embedded_art_changed,
            deferred: deferred_set.contains("cover"),
        },
        external_cover: SampleExternalCoverAspect {
            enabled: profile.artwork.external_enabled,
            generated_paths: external_cover_paths,
            deferred: deferred_set.contains("cover"),
        },
        naming_and_paths: SampleNamingAspect {
            rename_enabled: profile.organization.rename_enabled,
            move_enabled: profile.organization.move_enabled,
            changed_track_count: path_changed_tracks,
            samples: path_samples,
        },
        sidecars: SampleSidecarsAspect {
            enabled: profile.organization.move_sidecars,
            moves: sidecar_moves,
        },
        lyrics: SampleLyricsAspect {
            enabled: profile.enrichment.lyrics.enabled,
            changed_track_count: lyrics_changed_tracks,
            generated_paths: lyrics_generated_paths,
            deferred: deferred_set.contains("lrclib"),
        },
        replaygain: SampleReplayGainAspect {
            enabled: profile.enrichment.replaygain.enabled,
            changed_track_count: replaygain_changed_tracks,
            deferred: deferred_set.contains("replaygain"),
        },
        identity_and_credits: SampleIdentityCreditsAspect {
            acoustid_enabled: acoustid_is_enabled(profile),
            credits_enabled: profile.metadata.relationships.enabled,
            changed_fields: identity_changed_fields.into_iter().collect(),
            deferred: deferred_set.contains("acoustid") || deferred_set.contains("musicbrainz"),
        },
    }
}

fn build_synthetic_receipt(pinned: &PinnedProfile) -> ManagementSampleReceiptResponse {
    use droppedneedle_kernel::runtime_config::sections::{FieldMode, ReplayGainMode};

    let profile = &pinned.profile;
    let example = example_track(ExampleAlbum::OneDisc);
    let mut before: BTreeMap<String, Vec<String>> = BTreeMap::new();
    before.insert("title".to_owned(), vec![example.track.title.clone()]);
    if let Some(artist) = example.release.artists.first() {
        before.insert("artist".to_owned(), vec![artist.name.clone()]);
        before.insert("album_artist".to_owned(), vec![artist.name.clone()]);
    }
    before.insert("album".to_owned(), vec![example.release.title.clone()]);

    let mut canonical = release_tags(&example.release, &example.track);
    if !example.comment.is_empty() {
        canonical.insert("comment".to_owned(), vec![example.comment.to_owned()]);
    }
    let mut warnings = Vec::new();
    let mut blockers = Vec::new();
    let mut after = before.clone();
    let genre_kept = profile::genre_kept(profile);
    let genre_active = profile.genres.enabled && !genre_kept;
    let genre_projection = if genre_active {
        let existing = after.get("genre").cloned().unwrap_or_default();
        Some(super::genre::project(
            &profile.genres,
            &example.release,
            &super::genre::RemoteGenres::default(),
            &existing,
        ))
    } else {
        None
    };

    if profile.metadata.enabled {
        let mut preserve_set: BTreeSet<&str> = profile
            .metadata
            .preserve_fields
            .iter()
            .map(String::as_str)
            .collect();
        for field_spec in &profile.metadata.fields {
            let name = field_spec.field.as_str();
            if name == "genre" || name == "genres" {
                continue;
            }
            if preserve_set.contains(name)
                || matches!(field_spec.mode, FieldMode::Disabled | FieldMode::Preserve)
            {
                preserve_set.insert(name);
                continue;
            }
            let desired = canonical.get(name).cloned().unwrap_or_default();
            match field_spec.mode {
                FieldMode::FillMissing => {
                    let has_existing = after
                        .get(name)
                        .is_some_and(|values| values.iter().any(|v| !v.is_empty()));
                    if !has_existing && !desired.is_empty() {
                        after.insert(name.to_owned(), desired);
                    }
                }
                FieldMode::Replace => {
                    if !desired.is_empty() {
                        after.insert(name.to_owned(), desired);
                    } else if field_spec.clear_when_canonical_missing {
                        after.remove(name);
                    }
                }
                FieldMode::Merge => {
                    if !desired.is_empty() {
                        let entry = after.entry(name.to_owned()).or_default();
                        for value in desired {
                            if !entry.contains(&value) {
                                entry.push(value);
                            }
                        }
                    }
                }
                FieldMode::Disabled | FieldMode::Preserve => {}
            }
        }
        if let Some(projection) = &genre_projection
            && !projection.preserved_existing
            && !projection.genres.is_empty()
        {
            after.insert("genre".to_owned(), projection.genres.clone());
        }
        let preserved_owned: BTreeSet<String> =
            preserve_set.into_iter().map(str::to_owned).collect();
        let refresh = |fields: &BTreeMap<String, Vec<String>>| {
            profile::tagging_variables(fields, &Variables::new())
        };
        for script in &pinned.tagging_scripts {
            match script::compile_tagging(&script.source) {
                Ok(program) => {
                    if let Err(fault) = script::run_tagging(
                        &program,
                        &mut after,
                        &preserved_owned,
                        &refresh,
                        &mut script::Budget::default(),
                    ) {
                        warnings.push(format!("Tagging script \"{}\": {}", script.name, fault));
                    }
                }
                Err(fault) => {
                    blockers.push(format!("Tagging script \"{}\": {}", script.name, fault));
                }
            }
        }
        fold_script_names(&mut after, "", &mut warnings);
        after.retain(|_, values| !values.is_empty());
    } else if let Some(projection) = &genre_projection
        && !projection.preserved_existing
        && !projection.genres.is_empty()
    {
        after.insert("genre".to_owned(), projection.genres.clone());
    }

    let mut sample_tag_changes = Vec::new();
    let mut identity_changed_fields = BTreeSet::new();
    let all_fields: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for field in all_fields {
        let prev = before.get(field).cloned().unwrap_or_default();
        let next = after.get(field).cloned().unwrap_or_default();
        if prev != next {
            if sample_tag_changes.len() < MAX_SAMPLE_TAG_CHANGES {
                sample_tag_changes.push(SampleTagChangeView {
                    field: field.clone(),
                    before: prev,
                    after: next,
                });
            }
            if is_identity_or_credit_field(field) {
                identity_changed_fields.insert(field.clone());
            }
        }
    }

    let before_rel = format!(
        "Unsorted/{:02} - {}.{}",
        example.track.position, example.track.title, example.format
    );
    let medium = example
        .release
        .media
        .iter()
        .find(|m| m.position == example.track.disc);
    let primary_album_artist = after
        .get("album_artist")
        .and_then(|v| v.first())
        .or_else(|| after.get("artist").and_then(|v| v.first()))
        .cloned()
        .or_else(|| example.release.artists.first().map(|a| a.name.clone()))
        .unwrap_or_default();
    let extension = script::cased_extension(
        example.format,
        profile.organization.compatibility.extension_case,
    );
    let multi_disc = profile::is_multi_disc(&example.release);
    let facts = NamingFacts {
        extension: &extension,
        codec: example.format,
        bit_rate: example.header.bitrate_kbps.map(i64::from),
        sample_rate: example.header.sample_rate.map(i64::from),
        bit_depth: example.header.bit_depth.map(i64::from),
        medium_format: medium.and_then(|m| m.format.clone()).unwrap_or_default(),
        medium_number: i64::from(example.track.disc),
        album_disambiguation: example.release.disambiguation.clone().unwrap_or_default(),
        album_artist_disambiguation: example
            .release
            .artists
            .first()
            .and_then(|a| a.disambiguation.clone())
            .unwrap_or_default(),
        artist_disambiguation: example
            .track
            .artists
            .first()
            .or_else(|| example.release.artists.first())
            .and_then(|a| a.disambiguation.clone())
            .unwrap_or_default(),
        primary_album_artist,
        release_types: profile::release_types(&example.release),
        is_multi_disc: multi_disc,
    };
    let variables = profile::naming_variables(&after, &facts);
    let compiled = CompiledScripts::new(pinned);
    let mut budget = script::Budget::default();
    let after_rel = if profile.organization.rename_enabled || profile.organization.move_enabled {
        let rendered = match compiled.select_template(pinned, &variables, multi_disc, &mut budget) {
            Ok(selected) => match selected.template {
                Ok(segments) => script::render_compiled_path(
                    segments,
                    &variables,
                    &profile.organization.compatibility,
                    "/music",
                ),
                Err(fault) => Err(fault.clone()),
            },
            Err(profile::RuleConditionFault::Compile { fault, .. }) => Err(fault.clone()),
            Err(profile::RuleConditionFault::Eval { fault, .. }) => Err(fault),
        };
        match rendered {
            Ok(rendered) => {
                let rendered_path = std::path::Path::new(&rendered);
                let source_path = std::path::Path::new(&before_rel);
                let parent = if profile.organization.move_enabled {
                    rendered_path.parent()
                } else {
                    source_path.parent()
                };
                let name = if profile.organization.rename_enabled {
                    rendered_path.file_name()
                } else {
                    source_path.file_name()
                };
                match (parent, name) {
                    (Some(p), Some(n)) if !p.as_os_str().is_empty() => {
                        p.join(n).to_string_lossy().into_owned()
                    }
                    (_, Some(n)) => n.to_string_lossy().into_owned(),
                    _ => before_rel.clone(),
                }
            }
            Err(fault) => {
                blockers.push(fault.to_string());
                before_rel.clone()
            }
        }
    } else {
        before_rel.clone()
    };
    let path_changed = after_rel != before_rel;

    let mut will_fetch_on_apply = Vec::new();
    let genre_deferred = genre_active
        && genre_projection
            .as_ref()
            .is_some_and(|projection| projection.deferred.contains(&"listenbrainz"));
    if genre_deferred {
        will_fetch_on_apply.push("listenbrainz".to_owned());
    }
    let cover_deferred = profile.artwork.embedded_enabled || profile.artwork.external_enabled;
    if cover_deferred {
        will_fetch_on_apply.push("cover".to_owned());
    }
    let lyrics_deferred = profile.enrichment.lyrics.enabled
        && (profile.enrichment.lyrics.write_plain || profile.enrichment.lyrics.write_synced);
    if lyrics_deferred {
        will_fetch_on_apply.push("lrclib".to_owned());
    }
    let rg_deferred = profile.enrichment.replaygain.enabled
        && profile.enrichment.replaygain.mode != ReplayGainMode::Preserve;
    if rg_deferred {
        will_fetch_on_apply.push("replaygain".to_owned());
    }
    let acoustid_enabled = acoustid_is_enabled(profile);
    if acoustid_enabled {
        will_fetch_on_apply.push("acoustid".to_owned());
    }
    let mb_deferred = credits_wanted(profile) || names_wanted(profile);
    if mb_deferred {
        will_fetch_on_apply.push("musicbrainz".to_owned());
    }
    will_fetch_on_apply.sort();
    will_fetch_on_apply.dedup();

    let year = example
        .release
        .date
        .as_deref()
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse::<i64>().ok());
    let artist_name = example.release.artists.first().map(|a| a.name.clone());

    ManagementSampleReceiptResponse {
        local_album_id: None,
        album_title: example.release.title.clone(),
        artist_name,
        year,
        album_has_cover: false,
        track_count: 1,
        is_synthetic: true,
        will_fetch_on_apply,
        warnings,
        blockers,
        tags: SampleTagsAspect {
            enabled: profile.metadata.enabled,
            normalize_tags: profile.metadata.normalize_tags,
            changed_track_count: usize::from(!sample_tag_changes.is_empty()),
            scrubbed_tag_count: 0,
            sample_changes: sample_tag_changes,
        },
        genres: SampleGenresAspect {
            enabled: profile.genres.enabled,
            sources: genre_source_labels(profile),
            sample_values: if genre_active {
                after.get("genre").cloned().unwrap_or_default()
            } else {
                Vec::new()
            },
            deferred: genre_deferred,
        },
        embedded_artwork: SampleEmbeddedArtworkAspect {
            enabled: profile.artwork.embedded_enabled,
            changed_track_count: 0,
            deferred: cover_deferred,
        },
        external_cover: SampleExternalCoverAspect {
            enabled: profile.artwork.external_enabled,
            generated_paths: Vec::new(),
            deferred: cover_deferred,
        },
        naming_and_paths: SampleNamingAspect {
            rename_enabled: profile.organization.rename_enabled,
            move_enabled: profile.organization.move_enabled,
            changed_track_count: usize::from(path_changed),
            samples: vec![SamplePathChangeView {
                before_relative_path: before_rel,
                after_relative_path: after_rel,
                changed: path_changed,
            }],
        },
        sidecars: SampleSidecarsAspect {
            enabled: profile.organization.move_sidecars,
            moves: Vec::new(),
        },
        lyrics: SampleLyricsAspect {
            enabled: profile.enrichment.lyrics.enabled,
            changed_track_count: 0,
            generated_paths: Vec::new(),
            deferred: lyrics_deferred,
        },
        replaygain: SampleReplayGainAspect {
            enabled: profile.enrichment.replaygain.enabled,
            changed_track_count: 0,
            deferred: rg_deferred,
        },
        identity_and_credits: SampleIdentityCreditsAspect {
            acoustid_enabled,
            credits_enabled: profile.metadata.relationships.enabled,
            changed_fields: identity_changed_fields.into_iter().collect(),
            deferred: acoustid_enabled || mb_deferred,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::settings::initial_settings;
    use droppedneedle_kernel::runtime_config::sections::PathRule;

    #[test]
    fn draft_validation_and_synthetic_receipt_handle_path_rule_multi_disc_template() {
        let settings = initial_settings();
        let mut profile = settings
            .profiles
            .iter()
            .find(|p| p.id == super::super::settings::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID)
            .expect("default profile")
            .clone();
        profile.organization.rename_enabled = true;
        profile.organization.move_enabled = true;
        profile.organization.path_rules = vec![PathRule {
            id: "rule-album".to_owned(),
            label: "Albums".to_owned(),
            condition: "equals(primary_release_type, \"Album\")".to_owned(),
            template: "Albums/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
            multi_disc_template: Some("   ".to_owned()),
        }];

        let pinned = validate_and_pin_draft(
            &profile,
            &settings.naming_scripts,
            &settings.tagging_scripts,
        )
        .expect("blank multi_disc_template normalizes to None");
        assert_eq!(
            pinned.profile.organization.path_rules[0].multi_disc_template,
            None
        );

        let receipt = build_synthetic_receipt(&pinned);
        assert!(receipt.blockers.is_empty(), "{:?}", receipt.blockers);
        assert_eq!(
            receipt.naming_and_paths.samples[0].after_relative_path,
            "Albums/Radiohead/OK Computer/02 - Paranoid Android.flac"
        );

        profile.organization.path_rules[0].multi_disc_template =
            Some("{albumartist}/{unknown_field}.{ext}".to_owned());
        let err = validate_and_pin_draft(
            &profile,
            &settings.naming_scripts,
            &settings.tagging_scripts,
        )
        .expect_err("invalid multi_disc_template rejected");
        assert!(err.to_string().contains("unknown_field"), "{err}");
    }
}
