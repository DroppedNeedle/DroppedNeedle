//! What a profile asks of one file: the tags it should end up with (from
//! the album's chosen edition, the profile's field modes, and its tagging
//! scripts) and the path its naming script gives it.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::models::{FieldMutation, ManagementError, PinnedProfile, Revisions};
use super::reasons::{self, ItemReason};
use super::script::{self, Statement, Value, Variables};
use crate::management::settings;
use crate::matching::model::{Release, ReleaseTrack};
use crate::publish::{TagDocument, TagTarget, TagUpdate, TagUpdates};
use crate::tags::{TagEdit, TagField, picard, save};
use droppedneedle_kernel::runtime_config::sections::{
    FieldMode, GenreMode, GenreSource, LibraryManagement, LibraryManagementProfile,
    LibraryManagementRootAssignment, LibraryManagementRootOverrides, LyricsManagementSettings,
    MultiDiscNamingMode, PathCompatibilitySettings, TaggingScript,
};

/// Freeze the profile a manual preview runs with: the stored profile with
/// the request's overrides on top, and the scripts it names.
pub fn pin(
    stored: &LibraryManagement,
    profile_id: &str,
    overrides: Option<LibraryManagementRootOverrides>,
) -> Result<PinnedProfile, ManagementError> {
    if !stored
        .profiles
        .iter()
        .any(|profile| profile.id == profile_id)
    {
        return Err(ManagementError::Invalid(
            "That management profile does not exist; reload the page and pick another.".to_owned(),
        ));
    }
    let assignment = LibraryManagementRootAssignment {
        root_id: "__manual_preview__".to_owned(),
        profile_id: Some(profile_id.to_owned()),
        overrides: overrides.clone(),
        ..LibraryManagementRootAssignment::default()
    };
    let mut pinned = pin_assignment(stored, &assignment)?;
    pinned.overrides = overrides;
    Ok(pinned)
}

/// The assignment a library folder has, or an enabled manual-only default
/// using the default profile when the folder has no stored assignment.
pub fn root_assignment(
    stored: &LibraryManagement,
    root_id: &str,
) -> LibraryManagementRootAssignment {
    stored
        .root_assignments
        .iter()
        .find(|assignment| assignment.root_id == root_id)
        .cloned()
        .unwrap_or_else(|| LibraryManagementRootAssignment {
            root_id: root_id.to_owned(),
            profile_id: Some(stored.default_profile_id.clone()),
            enabled: true,
            ..LibraryManagementRootAssignment::default()
        })
}

/// Overlay request-level overrides on top of a folder assignment's overrides.
pub fn merge_overrides(
    base: Option<&LibraryManagementRootOverrides>,
    overlay: Option<&LibraryManagementRootOverrides>,
) -> Option<LibraryManagementRootOverrides> {
    match (base, overlay) {
        (None, None) => None,
        (Some(base), None) => Some(base.clone()),
        (None, Some(overlay)) => Some(overlay.clone()),
        (Some(base), Some(overlay)) => {
            let (multi_disc_naming_mode, multi_disc_naming_script_id) =
                match overlay.multi_disc_naming_mode {
                    MultiDiscNamingMode::Inherit => (
                        base.multi_disc_naming_mode,
                        base.multi_disc_naming_script_id.clone(),
                    ),
                    MultiDiscNamingMode::Standard => (MultiDiscNamingMode::Standard, None),
                    MultiDiscNamingMode::Script => (
                        MultiDiscNamingMode::Script,
                        overlay.multi_disc_naming_script_id.clone(),
                    ),
                };
            Some(LibraryManagementRootOverrides {
                metadata_enabled: overlay.metadata_enabled.or(base.metadata_enabled),
                genres_enabled: overlay.genres_enabled.or(base.genres_enabled),
                embedded_artwork_enabled: overlay
                    .embedded_artwork_enabled
                    .or(base.embedded_artwork_enabled),
                external_artwork_enabled: overlay
                    .external_artwork_enabled
                    .or(base.external_artwork_enabled),
                rename_enabled: overlay.rename_enabled.or(base.rename_enabled),
                move_enabled: overlay.move_enabled.or(base.move_enabled),
                move_sidecars: overlay.move_sidecars.or(base.move_sidecars),
                naming_script_id: overlay
                    .naming_script_id
                    .clone()
                    .or_else(|| base.naming_script_id.clone()),
                multi_disc_naming_mode,
                multi_disc_naming_script_id,
            })
        }
    }
}

/// Pin a folder's assigned profile with its folder overrides plus optional
/// request-level overrides layered on top.
pub fn pin_root_with_overrides(
    stored: &LibraryManagement,
    root_id: &str,
    request_overrides: Option<&LibraryManagementRootOverrides>,
) -> Result<PinnedProfile, ManagementError> {
    let mut assignment = root_assignment(stored, root_id);
    assignment.overrides = merge_overrides(assignment.overrides.as_ref(), request_overrides);
    pin_assignment(stored, &assignment)
}

/// A tag-only profile for the tag editor: the folder's own
/// profile with only the edited fields managed: no scripts, genres,
/// lyrics, ReplayGain, scrubbing, renames, moves or artwork.
pub fn tag_edit_profile(
    stored: &LibraryManagement,
    root_id: &str,
    field_names: &[String],
) -> Result<PinnedProfile, ManagementError> {
    let mut pinned = pin_assignment(stored, &root_assignment(stored, root_id))?;
    let profile = &mut pinned.profile;
    profile.metadata.enabled = true;
    profile.metadata.fields = field_names
        .iter()
        .map(
            |name| droppedneedle_kernel::runtime_config::sections::ManagedField {
                field: name.clone(),
                mode: FieldMode::Replace,
                ..Default::default()
            },
        )
        .collect();
    profile.metadata.tagging_script_ids.clear();
    profile.metadata.preserve_fields.clear();
    profile.metadata.scrub_unmanaged_tags = false;
    profile.metadata.normalize_tags = false;
    profile.genres.enabled = false;
    profile.enrichment.lyrics.enabled = false;
    profile.enrichment.replaygain.enabled = false;
    profile.artwork.embedded_enabled = false;
    profile.artwork.external_enabled = false;
    profile.organization.rename_enabled = false;
    profile.organization.move_enabled = false;
    profile.organization.move_sidecars = false;
    profile.revision = settings::profile_revision(profile);
    pinned.tagging_scripts.clear();
    Ok(pinned)
}

/// Return `stored` or the default initial management settings when the
/// settings row has not been seeded yet on a fresh install.
pub(crate) fn effective_settings(stored: &LibraryManagement) -> LibraryManagement {
    if stored.profiles.is_empty() && stored.default_profile_id.is_empty() {
        settings::initial_settings()
    } else {
        stored.clone()
    }
}

/// A genre-only reset profile for `ResetCanonical` on `genre`: keeps the
/// folder's `profile.genres` rules enabled with `mode = GenreMode::Replace`
/// (so `FillMissing`/`Merge` profiles restore canonical genres onto disk) while
/// disabling all other metadata, scripts, enrichment, artwork, and organization.
/// When the folder's profile preserves `genre`, genres are disabled so
/// artist-wide resets never overwrite preserved genre tags.
pub fn genre_reset_profile(
    stored: &LibraryManagement,
    root_id: &str,
) -> Result<PinnedProfile, ManagementError> {
    let mut pinned = pin_assignment(stored, &root_assignment(stored, root_id))?;
    let profile = &mut pinned.profile;
    let keep_genre = genre_kept(profile);
    profile.metadata.enabled = false;
    profile.metadata.fields.clear();
    profile.metadata.tagging_script_ids.clear();
    profile.metadata.preserve_fields.clear();
    profile.metadata.scrub_unmanaged_tags = false;
    profile.metadata.normalize_tags = false;
    if keep_genre {
        profile.genres.enabled = false;
    } else {
        profile.genres.mode = GenreMode::Replace;
    }
    profile.enrichment.lyrics.enabled = false;
    profile.enrichment.replaygain.enabled = false;
    profile.artwork.embedded_enabled = false;
    profile.artwork.external_enabled = false;
    profile.organization.rename_enabled = false;
    profile.organization.move_enabled = false;
    profile.organization.move_sidecars = false;
    profile.revision = settings::profile_revision(profile);
    pinned.tagging_scripts.clear();
    Ok(pinned)
}

/// The folder's own profile, with its folder overrides, that writes tags
/// only: the profile's fields, scripts, overrides, artwork and lyrics, and
/// never a rename or a move. The revision is worked out again, so the
/// files never count as managed by the full profile.
pub fn tags_only(
    stored: &LibraryManagement,
    root_id: &str,
) -> Result<PinnedProfile, ManagementError> {
    let mut pinned = pin_assignment(stored, &root_assignment(stored, root_id))?;
    let organization = &mut pinned.profile.organization;
    organization.rename_enabled = false;
    organization.move_enabled = false;
    organization.move_sidecars = false;
    pinned.profile.revision = settings::profile_revision(&pinned.profile);
    Ok(pinned)
}

/// Freeze the profile a library folder's assignment gives: its profile
/// with the folder's overrides, and the scripts it names.
pub fn pin_assignment(
    stored: &LibraryManagement,
    assignment: &LibraryManagementRootAssignment,
) -> Result<PinnedProfile, ManagementError> {
    let invalid =
        |error: droppedneedle_kernel::runtime_config::settings_error::SettingsError| match error {
            droppedneedle_kernel::runtime_config::settings_error::SettingsError::InvalidInput {
                message,
            } => ManagementError::Invalid(format!(
                "{message} Edit the profile on the Automation tab of Library Management."
            )),
            other => ManagementError::Store(format!("{other:?}")),
        };
    let mut profile = settings::pin_profile(stored, assignment).map_err(invalid)?;
    profile.revision = settings::profile_revision(&profile);
    let (naming_script, multi_disc_naming_script) =
        settings::pin_naming_scripts(stored, &profile).map_err(invalid)?;
    let mut tagging_scripts = Vec::new();
    for script_id in &profile.metadata.tagging_script_ids {
        let script = stored
            .tagging_scripts
            .iter()
            .find(|script| &script.id == script_id)
            .ok_or_else(|| {
                ManagementError::Invalid(format!(
                    "The profile uses a tagging script that no longer exists ({script_id}); \
                     edit the profile on the Automation tab of Library Management."
                ))
            })?;
        tagging_scripts.push(script.clone());
    }
    Ok(PinnedProfile {
        profile,
        naming_script,
        multi_disc_naming_script,
        tagging_scripts,
        overrides: assignment.overrides.clone(),
        root_profiles: BTreeMap::new(),
    })
}

/// Path compatibility settings for `root_id`'s assigned profile, or the
/// default profile when unassigned. Returns defaults when no profile is set up
/// (empty profile id) and fails closed if a non-empty profile id is missing.
/// Looks up the profile directly without calling [`pin_assignment`], so
/// unrelated script errors and profile hashing do not affect import naming.
pub fn root_path_compatibility(
    stored: &LibraryManagement,
    root_id: &str,
) -> Result<PathCompatibilitySettings, ManagementError> {
    let assignment = root_assignment(stored, root_id);
    let profile_id = assignment
        .profile_id
        .as_deref()
        .unwrap_or(&stored.default_profile_id);
    if profile_id.is_empty() {
        return Ok(PathCompatibilitySettings::default());
    }
    stored
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .map(|profile| profile.organization.compatibility.clone())
        .ok_or_else(|| {
            ManagementError::Invalid(format!(
                "Library Management profile {profile_id:?} was not found"
            ))
        })
}

/// The revisions `profile` had before a default-only migration: the same
/// profile with each older default sidecar list put back. Empty unless
/// it carries the current default list.
pub fn pre_migration_revisions(profile: &LibraryManagementProfile) -> Vec<String> {
    use droppedneedle_kernel::runtime_config::sections::OrganizationManagementSettings;
    let current = OrganizationManagementSettings::default().sidecar_patterns;
    if profile.organization.sidecar_patterns != current {
        return Vec::new();
    }
    settings::sidecar_default_history()
        .into_iter()
        .filter(|historical| *historical != current)
        .map(|historical| {
            let mut pre_migration = profile.clone();
            pre_migration.organization.sidecar_patterns = historical;
            settings::profile_revision(&pre_migration)
        })
        .collect()
}

/// Content revision of an ordered list of tagging scripts.
pub fn tagging_scripts_revision(scripts: &[TaggingScript]) -> String {
    let payload = serde_json::json!(
        scripts
            .iter()
            .map(|script| serde_json::json!({
                "id": script.id,
                "revision": script.revision,
            }))
            .collect::<Vec<_>>()
    );
    crate::policy::stable_hash(&payload)
}

/// Content revision of a pinned profile's tagging scripts, hashing all
/// per-root script lists when `root_profiles` is populated.
pub fn pinned_tagging_revision(pinned: &PinnedProfile) -> String {
    if pinned.root_profiles.is_empty() {
        return tagging_scripts_revision(&pinned.tagging_scripts);
    }
    let payload = serde_json::json!(
        pinned
            .root_profiles
            .iter()
            .map(|(root_id, root_pinned)| serde_json::json!({
                "root_id": root_id,
                "scripts": root_pinned
                    .tagging_scripts
                    .iter()
                    .map(|script| serde_json::json!({
                        "id": script.id,
                        "revision": script.revision,
                    }))
                    .collect::<Vec<_>>(),
            }))
            .collect::<Vec<_>>()
    );
    crate::policy::stable_hash(&payload)
}

/// The revisions a preview pins.
pub fn revisions(stored: &LibraryManagement, pinned: &PinnedProfile, policy: &str) -> Revisions {
    if pinned.root_profiles.is_empty() {
        let overrides = serde_json::to_value(&pinned.overrides).unwrap_or(serde_json::Value::Null);
        return Revisions {
            profile: pinned.profile.revision.clone(),
            settings: settings::settings_revision(stored),
            naming: settings::naming_policy_revision(
                &pinned.naming_script,
                pinned.multi_disc_naming_script.as_ref(),
            ),
            policy: policy.to_owned(),
            overrides: crate::policy::stable_hash(&overrides),
        };
    }
    let profile_payload = serde_json::json!(
        pinned
            .root_profiles
            .iter()
            .map(|(root_id, rp)| serde_json::json!({
                "root_id": root_id,
                "profile_id": rp.profile.id,
                "revision": rp.profile.revision,
            }))
            .collect::<Vec<_>>()
    );
    let naming_payload = serde_json::json!(
        pinned
            .root_profiles
            .iter()
            .map(|(root_id, rp)| serde_json::json!({
                "root_id": root_id,
                "naming": settings::naming_policy_revision(
                    &rp.naming_script,
                    rp.multi_disc_naming_script.as_ref(),
                ),
            }))
            .collect::<Vec<_>>()
    );
    let overrides_payload = serde_json::json!(
        pinned
            .root_profiles
            .iter()
            .map(|(root_id, rp)| serde_json::json!({
                "root_id": root_id,
                "overrides": serde_json::to_value(&rp.overrides).unwrap_or(serde_json::Value::Null),
            }))
            .collect::<Vec<_>>()
    );
    Revisions {
        profile: crate::policy::stable_hash(&profile_payload),
        settings: settings::settings_revision(stored),
        naming: crate::policy::stable_hash(&naming_payload),
        policy: policy.to_owned(),
        overrides: crate::policy::stable_hash(&overrides_payload),
    }
}

/// A content revision as the `u64` the publish seal compares.
pub fn seal_revision(revision: &str) -> u64 {
    let hex = crate::publish::snapshots::sha256_hex(revision.as_bytes());
    u64::from_str_radix(&hex[..16], 16).unwrap_or(0)
}

/// One path rule's condition and template compiled once per job.
pub struct CompiledPathRule {
    pub id: String,
    pub name: String,
    pub condition: Result<script::Expr, script::ScriptFault>,
    pub template: Result<Vec<script::Segment>, script::ScriptFault>,
    pub multi_disc_template: Option<Result<Vec<script::Segment>, script::ScriptFault>>,
}

/// Tagging scripts, naming templates, and path rules compiled once per job.
pub struct CompiledScripts {
    tagging: Vec<(TaggingScript, Result<Vec<Statement>, script::ScriptFault>)>,
    pub naming: Result<Vec<script::Segment>, script::ScriptFault>,
    pub multi_disc_naming: Option<Result<Vec<script::Segment>, script::ScriptFault>>,
    pub path_rules: Vec<CompiledPathRule>,
    pub(crate) genres: super::genre::CompiledGenreRules,
}

/// One compiled rule passed into [`select_naming_template`].
pub(crate) struct NamingRuleCandidate<'a, E> {
    pub index: usize,
    pub id: &'a str,
    pub label: &'a str,
    pub condition: Result<&'a script::Expr, &'a E>,
    pub template: Result<&'a [script::Segment], &'a E>,
    pub multi_disc_template: Option<Result<&'a [script::Segment], &'a E>>,
}

/// Which naming template [`select_naming_template`] picked for a track.
pub(crate) struct SelectedNamingTemplate<'a, E> {
    pub matched_rule_index: Option<usize>,
    pub matched_rule_id: Option<&'a str>,
    pub matched_rule_label: Option<&'a str>,
    pub used_multi_disc: bool,
    pub template_name: &'a str,
    pub template: Result<&'a [script::Segment], &'a E>,
}

/// Failure while evaluating a rule condition during [`select_naming_template`].
pub(crate) enum RuleConditionFault<'a, E> {
    Compile {
        rule_name: &'a str,
        fault: &'a E,
    },
    Eval {
        rule_name: &'a str,
        fault: script::ScriptFault,
    },
}

/// Evaluate compiled path rules in order and pick the active template,
/// honoring `multi_disc_template` on a matching rule and `multi_disc_naming`
/// on fallback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn select_naming_template<'a, E>(
    rules: &[NamingRuleCandidate<'a, E>],
    default_name: &'a str,
    default_template: Result<&'a [script::Segment], &'a E>,
    multi_disc_name: Option<&'a str>,
    multi_disc_template: Option<Result<&'a [script::Segment], &'a E>>,
    variables: &Variables,
    multi_disc: bool,
    skip_uncompiled_conditions: bool,
    budget: &mut script::Budget,
) -> Result<SelectedNamingTemplate<'a, E>, RuleConditionFault<'a, E>> {
    for rule in rules {
        let expr = match rule.condition {
            Ok(expr) => expr,
            Err(fault) => {
                if skip_uncompiled_conditions {
                    continue;
                }
                return Err(RuleConditionFault::Compile {
                    rule_name: rule.label,
                    fault,
                });
            }
        };
        let truthy = script::evaluate(expr, variables, budget)
            .map_err(|fault| RuleConditionFault::Eval {
                rule_name: rule.label,
                fault,
            })?
            .truthy();
        if truthy {
            let (used_multi_disc, template) = match rule.multi_disc_template {
                Some(multi) if multi_disc => (true, multi),
                _ => (false, rule.template),
            };
            return Ok(SelectedNamingTemplate {
                matched_rule_index: Some(rule.index),
                matched_rule_id: Some(rule.id),
                matched_rule_label: Some(rule.label),
                used_multi_disc,
                template_name: rule.label,
                template,
            });
        }
    }
    let (used_multi_disc, template_name, template) = match multi_disc_template {
        Some(multi) if multi_disc => (true, multi_disc_name.unwrap_or(default_name), multi),
        _ => (false, default_name, default_template),
    };
    Ok(SelectedNamingTemplate {
        matched_rule_index: None,
        matched_rule_id: None,
        matched_rule_label: None,
        used_multi_disc,
        template_name,
        template,
    })
}

impl CompiledScripts {
    pub fn new(pinned: &PinnedProfile) -> Self {
        let tagging = pinned
            .tagging_scripts
            .iter()
            .map(|script| (script.clone(), script::compile_tagging(&script.source)))
            .collect();
        let naming = script::compile_naming(&pinned.naming_script.source);
        let multi_disc_naming = pinned
            .multi_disc_naming_script
            .as_ref()
            .map(|script| script::compile_naming(&script.source));
        let path_rules = pinned
            .profile
            .organization
            .path_rules
            .iter()
            .map(|rule| {
                let name = if rule.label.is_empty() {
                    rule.id.clone()
                } else {
                    rule.label.clone()
                };
                let multi_disc_template = rule
                    .multi_disc_template
                    .as_deref()
                    .filter(|source| !source.trim().is_empty())
                    .map(script::compile_naming);
                CompiledPathRule {
                    id: rule.id.clone(),
                    name,
                    condition: script::compile_expression(&rule.condition, 1, 1),
                    template: script::compile_naming(&rule.template),
                    multi_disc_template,
                }
            })
            .collect();
        let genres = super::genre::CompiledGenreRules::compile(&pinned.profile.genres);
        Self {
            tagging,
            naming,
            multi_disc_naming,
            path_rules,
            genres,
        }
    }

    /// Select the active compiled naming template for `variables` and `multi_disc`.
    pub(crate) fn select_template<'a>(
        &'a self,
        pinned: &'a PinnedProfile,
        variables: &Variables,
        multi_disc: bool,
        budget: &mut script::Budget,
    ) -> Result<
        SelectedNamingTemplate<'a, script::ScriptFault>,
        RuleConditionFault<'a, script::ScriptFault>,
    > {
        let candidates: Vec<NamingRuleCandidate<'a, script::ScriptFault>> = self
            .path_rules
            .iter()
            .enumerate()
            .map(|(index, rule)| NamingRuleCandidate {
                index,
                id: rule.id.as_str(),
                label: rule.name.as_str(),
                condition: rule.condition.as_ref(),
                template: rule.template.as_ref().map(Vec::as_slice),
                multi_disc_template: rule
                    .multi_disc_template
                    .as_ref()
                    .map(|res| res.as_ref().map(Vec::as_slice)),
            })
            .collect();
        select_naming_template(
            &candidates,
            &pinned.naming_script.name,
            self.naming.as_ref().map(Vec::as_slice),
            pinned
                .multi_disc_naming_script
                .as_ref()
                .map(|script| script.name.as_str()),
            self.multi_disc_naming
                .as_ref()
                .map(|res| res.as_ref().map(Vec::as_slice)),
            variables,
            multi_disc,
            false,
            budget,
        )
    }
}

/// The tag field a profile field writes; genre is the Genres section's.
fn target(name: &str) -> Option<TagField> {
    use TagField::*;
    Some(match name {
        "title" => Title,
        "title_sort" => TitleSort,
        "artist" => Artist,
        "artists" => Artists,
        "artist_sort" => ArtistSort,
        "album" => Album,
        "album_sort" => AlbumSort,
        "album_artist" => AlbumArtist,
        "album_artists" => AlbumArtists,
        "album_artist_sort" => AlbumArtistSort,
        "track_number" => TrackNumber,
        "total_tracks" => TrackTotal,
        "disc_number" => DiscNumber,
        "total_discs" => DiscTotal,
        "disc_subtitle" => DiscSubtitle,
        "date" => Date,
        "original_date" => OriginalDate,
        "release_status" => ReleaseStatus,
        "release_country" => ReleaseCountry,
        "release_type" => ReleaseType,
        "compilation" => Compilation,
        "asin" => Asin,
        "media" => Media,
        "label" => Label,
        "catalog_number" => CatalogNumber,
        "barcode" => Barcode,
        "isrc" => Isrc,
        "musicbrainz_recording_id" => MusicBrainzRecordingId,
        "musicbrainz_release_track_id" => MusicBrainzReleaseTrackId,
        "musicbrainz_release_id" => MusicBrainzReleaseId,
        "musicbrainz_release_group_id" => MusicBrainzReleaseGroupId,
        "musicbrainz_artist_id" => MusicBrainzArtistId,
        "musicbrainz_album_artist_id" => MusicBrainzAlbumArtistId,
        "work" => Work,
        "musicbrainz_work_id" => MusicBrainzWorkId,
        "composer" => Composer,
        "lyricist" => Lyricist,
        "conductor" => Conductor,
        "performer" => Performer,
        "arranger" => Arranger,
        "remixer" => Remixer,
        "producer" => Producer,
        "engineer" => Engineer,
        "mixer" => Mixer,
        "dj_mixer" => DjMixer,
        "writer" => Writer,
        "director" => Director,
        "movement" => Movement,
        "movement_number" => MovementNumber,
        "movement_count" => MovementCount,
        "comment" => Comment,
        "copyright" => Copyright,
        "encoded_by" => EncodedBy,
        "acoustid_id" => AcoustIdId,
        "acoustid_fingerprint" => AcoustIdFingerprint,
        _ => return None,
    })
}

/// The script and naming spellings of tag fields.
const FIELD_SPELLINGS: [(&str, TagField); 8] = [
    ("albumartist", TagField::AlbumArtist),
    ("albumartists", TagField::AlbumArtists),
    ("track", TagField::TrackNumber),
    ("disc", TagField::DiscNumber),
    ("year", TagField::Date),
    ("publisher", TagField::Label),
    ("tracktotal", TagField::TrackTotal),
    ("disctotal", TagField::DiscTotal),
];

/// A tag field by its name or a script and naming spelling of it.
pub fn tag_field(name: &str) -> Option<TagField> {
    TagField::from_name(name).or_else(|| {
        FIELD_SPELLINGS
            .iter()
            .find(|(spelling, _)| *spelling == name)
            .map(|(_, field)| *field)
    })
}

/// A field's current values: the plain name, or its first Vorbis spelling.
fn current(doc: &TagDocument, field: TagField) -> Vec<String> {
    doc.managed
        .field_or_spelling(field)
        .cloned()
        .unwrap_or_default()
}

fn mode_value(
    mode: FieldMode,
    clear: bool,
    existing: &[String],
    canonical: Option<&Vec<String>>,
) -> Option<Vec<String>> {
    match (mode, canonical) {
        (FieldMode::Disabled | FieldMode::Preserve, _) => None,
        (FieldMode::Replace, Some(values)) => Some(values.clone()),
        (FieldMode::Replace, None) if clear => Some(Vec::new()),
        (FieldMode::FillMissing, Some(values)) if existing.is_empty() => Some(values.clone()),
        (FieldMode::Merge, Some(values)) => {
            let mut merged = existing.to_vec();
            for value in values {
                if !merged.contains(value) {
                    merged.push(value.clone());
                }
            }
            Some(merged)
        }
        _ => None,
    }
}

/// [`mode_value`] for a field an existing ID3v2.3 file may hold as one
/// "/"-joined value: keeps separate values in `desired` so naming, scripts,
/// and the ID3v2.4 upgrade see the real list, while merge recognizes an
/// existing joined value as already present ("AC/DC" stays whole).
fn joined_mode_value(
    mode: FieldMode,
    clear: bool,
    existing: &[String],
    canonical: &Vec<String>,
) -> Option<Vec<String>> {
    if mode != FieldMode::Merge {
        return mode_value(mode, clear, existing, Some(canonical));
    }
    let joined_canonical = canonical.join("/");
    if existing.len() == 1 && existing[0] == joined_canonical {
        return Some(canonical.to_vec());
    }
    let mut merged = existing.to_vec();
    let joined_existing = existing.join("/");
    for value in canonical {
        if !merged.contains(value)
            && !format!("/{joined_existing}/").contains(&format!("/{value}/"))
        {
            merged.push(value.clone());
        }
    }
    Some(merged)
}

/// Fold the naming spellings a tagging script may set (`albumartist`)
/// onto their tag field, and say so for names nothing can write.
pub(crate) fn fold_script_names(
    desired: &mut BTreeMap<String, Vec<String>>,
    script_name: &str,
    warnings: &mut Vec<String>,
) {
    let names: Vec<String> = desired.keys().cloned().collect();
    for name in names {
        if TagField::from_name(&name).is_some() {
            continue;
        }
        let values = desired.remove(&name).unwrap_or_default();
        match tag_field(&name) {
            Some(field) => {
                desired.insert(field.name().to_owned(), values);
            }
            None => warnings.push(format!(
                "The script \"{script_name}\" set \"{name}\", which this server cannot write; it was skipped."
            )),
        }
    }
}

/// Values as one script value: one value as text, several as a list.
fn script_value(values: &[String]) -> Value {
    match values {
        [] => Value::Text(String::new()),
        [one] => Value::Text(one.clone()),
        many => Value::List(many.to_vec()),
    }
}

/// Every field as a script value.
pub fn field_variables(fields: &BTreeMap<String, Vec<String>>) -> Variables {
    fields
        .iter()
        .map(|(name, values)| (name.clone(), script_value(values)))
        .collect()
}

/// The values naming and tagging scripts both read, worked out from the
/// fields.
fn derived_variables(fields: &BTreeMap<String, Vec<String>>) -> [(&'static str, Value); 5] {
    [
        ("artist_display", Value::Text(first(fields, "artist"))),
        (
            "album_artist_display",
            Value::Text(first(fields, "album_artist")),
        ),
        ("primary_genre", Value::Text(first(fields, "genre"))),
        ("genres", list(fields, "genre")),
        (
            "year",
            Value::Text(first(fields, "date").chars().take(4).collect()),
        ),
    ]
}

/// An empty derived value reads as absent, as a missing field does.
fn absent_when_empty(value: Value) -> Value {
    let empty = match &value {
        Value::Text(text) => text.is_empty(),
        Value::List(values) => values.is_empty(),
        _ => false,
    };
    if empty { Value::Null } else { value }
}

/// The variables a tagging script reads: the fields, their script
/// spellings, the values worked out from them, and the file's own custom
/// tags (`custom`, from [`custom_variables`]). A name the script itself
/// set reads as it set it.
pub fn tagging_variables(fields: &BTreeMap<String, Vec<String>>, custom: &Variables) -> Variables {
    let mut variables = field_variables(fields);
    let spellings = FIELD_SPELLINGS.iter().map(|(name, field)| {
        let values = fields.get(field.name()).cloned().unwrap_or_default();
        (*name, script_value(&values))
    });
    let derived = derived_variables(fields).map(|(name, value)| (name, absent_when_empty(value)));
    for (name, value) in spellings.chain(derived) {
        if !fields.contains_key(name) {
            variables.insert(name.to_owned(), value);
        }
    }
    for (name, value) in custom {
        variables
            .entry(name.clone())
            .or_insert_with(|| value.clone());
    }
    variables
}

/// `NAME` in a script's `custom.NAME`.
fn custom_name(name: &str) -> Option<&str> {
    name.get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("custom."))
        .map(|_| name[7..].trim())
        .filter(|name| !name.is_empty())
}

/// A custom item's own name: a Vorbis comment's, an ID3 `TXXX` frame's
/// description or an MP4 freeform item's.
fn native_custom_name(key: &str) -> Option<&str> {
    key.strip_prefix("vorbis:")
        .or_else(|| key.strip_prefix("id3:TXXX:"))
        .or_else(|| key.strip_prefix("mp4:----:"))
}

/// Every name `program` reads, and every target it sets or deletes.
fn program_names<'a>(
    program: &'a [Statement],
    reads: &mut Vec<&'a str>,
    targets: &mut Vec<&'a str>,
) {
    for statement in program {
        match statement {
            Statement::Set(target, expr) | Statement::Append(target, expr) => {
                targets.push(&target.name);
                reads.extend(expr.variables().into_iter().map(|(name, ..)| name));
            }
            Statement::Delete(target) => targets.push(&target.name),
            Statement::If(condition, body, alternate) => {
                reads.extend(condition.variables().into_iter().map(|(name, ..)| name));
                program_names(body, reads, targets);
                program_names(alternate, reads, targets);
            }
        }
    }
}

/// The file's custom tags (a [`TagDocument`]'s `custom`) under each
/// `custom.NAME` that `program` reads, matched by name ignoring case. A
/// name the file does not hold reads as nothing.
fn custom_variables(
    program: &[Statement],
    doc_custom: &BTreeMap<String, Vec<String>>,
) -> Variables {
    let (mut reads, mut targets) = (Vec::new(), Vec::new());
    program_names(program, &mut reads, &mut targets);
    reads
        .into_iter()
        .filter_map(|read| {
            let wanted = custom_name(read)?;
            let values = doc_custom.iter().find_map(|(key, values)| {
                native_custom_name(key)
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
                    .then_some(values)
            })?;
            Some((read.to_owned(), script_value(values)))
        })
        .collect()
}

/// A warning for each custom tag `program` sets (a stored script from
/// before saves refused them): scripts read custom tags but never write
/// them.
fn custom_target_warnings(program: &[Statement], script_name: &str, warnings: &mut Vec<String>) {
    let (mut reads, mut targets) = (Vec::new(), Vec::new());
    program_names(program, &mut reads, &mut targets);
    let mut seen = BTreeSet::new();
    for target in targets {
        if script::is_custom_name(target) && seen.insert(target) {
            warnings.push(format!(
                "The script \"{script_name}\" sets \"{target}\", but custom tags are not written; it was skipped."
            ));
        }
    }
}

/// The tags one file should end up with.
pub struct TagPlan {
    /// What to write: changed fields only.
    pub updates: TagUpdates,
    /// Every tag field after the plan, for display and naming.
    pub desired: BTreeMap<String, Vec<String>>,
    pub mutations: Vec<FieldMutation>,
    pub warnings: Vec<String>,
    /// Native items outside the managed fields a scrub removes, with the
    /// values they held.
    pub scrubbed: Vec<(String, Vec<String>)>,
    /// Genre sources that could not be asked.
    pub deferred: Vec<String>,
}

/// One file as tag planning sees it.
#[derive(Clone, Copy)]
pub struct FileInput<'a> {
    pub release: &'a Release,
    pub track: &'a ReleaseTrack,
    /// The file's tags now.
    pub doc: &'a TagDocument,
    pub format: &'a str,
    /// The file starts as a pure ID3v2.3 tag: single-valued writes stay
    /// ID3v2.3 (narrowing dates to `TYER`/`TDAT`/`TIME` and `TORY`), while
    /// writes with multiple values on a text or `TXXX` frame other than `TSRC`
    /// upgrade it to ID3v2.4.
    pub id3v23: bool,
    /// False for containers the writer cannot tag.
    pub writable: bool,
    pub overrides: &'a super::planner::Overrides,
    /// What the outside sources said about the album.
    pub extras: &'a super::enrich::AlbumExtras,
    /// The library track the file is.
    pub track_id: &'a str,
    /// What LRCLIB said about the file's lyrics.
    pub lyrics: &'a super::enrich::LyricsAnswer,
}

/// Whether preserved fields keep the file's genres untouched.
pub(super) fn genre_kept(profile: &LibraryManagementProfile) -> bool {
    profile
        .metadata
        .preserve_fields
        .iter()
        .any(|name| name == "genre")
}

/// Whether the plain-lyrics rule is already met without asking LRCLIB: plain
/// lyrics are off, or "Preserve existing" is on and the file has lyrics.
pub(super) fn plain_lyrics_met(settings: &LyricsManagementSettings, doc: &TagDocument) -> bool {
    !settings.enabled
        || !settings.write_plain
        || (settings.preserve_existing
            && doc
                .managed
                .field_or_spelling(TagField::Lyrics)
                .is_some_and(|values| values.iter().any(|value| !value.trim().is_empty())))
}

/// Plan the tags for one file from its edition, the profile and its
/// scripts. `writable` is false for containers the writer cannot tag:
/// their tags are left as they are and the plan says so.
pub fn plan_tags(
    pinned: &PinnedProfile,
    scripts: &CompiledScripts,
    file: &FileInput<'_>,
) -> Result<TagPlan, ItemReason> {
    let FileInput {
        release,
        track,
        doc,
        format,
        id3v23,
        writable,
        overrides,
        extras,
        track_id,
        lyrics,
    } = *file;
    let profile: &LibraryManagementProfile = &pinned.profile;
    let mut desired: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for field in TagField::ALL {
        let values = current(doc, field);
        if !values.is_empty() {
            desired.insert(field.name().to_owned(), values);
        }
    }
    let before = desired.clone();
    let mut warnings = Vec::new();
    let mut deferred: Vec<String> = Vec::new();
    let genre_kept = genre_kept(profile);
    let local = super::custom::is_local(release);
    let custom = super::custom::is_custom(release);
    const LOCAL_SKIPPED_MBIDS: [TagField; 7] = [
        TagField::MusicBrainzReleaseId,
        TagField::MusicBrainzReleaseTrackId,
        TagField::MusicBrainzReleaseGroupId,
        TagField::MusicBrainzRecordingId,
        TagField::MusicBrainzArtistId,
        TagField::MusicBrainzAlbumArtistId,
        TagField::MusicBrainzWorkId,
    ];
    let mut section_fields: BTreeSet<TagField> = BTreeSet::new();
    let local_genre_allowed = local
        && profile.genres.enabled
        && !genre_kept
        && profile.genres.sources.contains(&GenreSource::ExistingLocal);
    if (!local && profile.genres.enabled && !genre_kept) || local_genre_allowed {
        section_fields.insert(TagField::Genre);
        let existing = desired.get("genre").cloned().unwrap_or_default();
        let mut genre_settings = Cow::Borrowed(&profile.genres);
        if local {
            // Unmatched local albums normalize existing tags only so remote
            // sources like ListenBrainz never falsely defer.
            genre_settings.to_mut().sources = vec![GenreSource::ExistingLocal];
        }
        if matches!(format, "m4a" | "aac" | "wav")
            && profile.genres.write_primary_only_for_constrained_formats
        {
            genre_settings.to_mut().maximum_count = 1;
        }
        if custom {
            // A custom edition keeps its files' genres.
            genre_settings.to_mut().mode = GenreMode::FillMissing;
        }
        let projection = super::genre::project_with_rules(
            &genre_settings,
            &scripts.genres,
            release,
            &extras.genres,
            &existing,
        );
        for source in &projection.deferred {
            // A plan that did not ask the source only lists it as deferred.
            if *source == "listenbrainz"
                && extras.unasked.contains(super::enrich::Source::Listenbrainz)
            {
                continue;
            }
            let name = match *source {
                "listenbrainz" => "ListenBrainz",
                _ => "Last.fm",
            };
            warnings.push(super::enrich::genres_unanswered(
                name,
                projection.preserved_existing,
            ));
        }
        deferred = projection
            .deferred
            .iter()
            .map(|source| (*source).to_owned())
            .collect();
        if !projection.preserved_existing && !projection.genres.is_empty() {
            desired.insert("genre".to_owned(), projection.genres);
        }
    }
    let lyrics_settings = &profile.enrichment.lyrics;
    if lyrics_settings.enabled && lyrics_settings.write_plain {
        section_fields.insert(TagField::Lyrics);
        if !plain_lyrics_met(lyrics_settings, doc)
            && let super::enrich::LyricsAnswer::Found(found) = lyrics
            && let Some(plain) = &found.plain
        {
            desired.insert(TagField::Lyrics.name().to_owned(), vec![plain.clone()]);
        }
    }
    let file_extras = extras.files.get(track_id);
    let replaygain_note = extras
        .replaygain_track_notes
        .get(track_id)
        .map(String::as_str)
        .or(extras.replaygain_note.as_deref());
    section_fields.extend(replaygain(
        profile,
        overrides,
        file_extras.and_then(|extra| extra.replaygain.as_ref()),
        replaygain_note,
        extras.unasked.contains(super::enrich::Source::Replaygain)
            && extras.replaygain_deferred.contains(track_id),
        &mut desired,
        &mut warnings,
    )?);
    // Saved overrides win over sections, the edition, and scripts. With Write
    // tags off, apply only overrides for fields an active section answered for.
    let mut overridden: BTreeSet<&'static str> = BTreeSet::new();
    for (field, mode, values) in &overrides.fields {
        if local && LOCAL_SKIPPED_MBIDS.contains(field) {
            continue;
        }
        if !profile.metadata.enabled && !section_fields.contains(field) {
            continue;
        }
        let name = field.name();
        let value = match mode.as_str() {
            "replace" if has_non_empty(Some(values.as_slice())) => values.clone(),
            "replace" | "clear" => Vec::new(),
            _ => before.get(name).cloned().unwrap_or_default(),
        };
        desired.insert(name.to_owned(), value);
        overridden.insert(name);
    }
    if profile.metadata.enabled {
        let synthetic = super::custom::is_synthetic(release);
        let naming = artist_naming(profile, release);
        // Artist fields whose names were not fetched are left out, and
        // keep the file's values below, never cleared.
        let (mut canonical, unresolved) = if local {
            (BTreeMap::new(), Vec::new())
        } else {
            picard::named_release_tags(release, track, &naming)
        };
        // Credits come from the recording's MusicBrainz relationships;
        // without them (not fetched, or fetched for another recording) a
        // credit field is left alone, never cleared.
        let relations = if synthetic {
            None
        } else {
            release.track_relations(track)
        };
        if let Some(relations) = relations {
            canonical.extend(picard::credit_tags(
                relations,
                &naming,
                super::enrich::other_roles(profile),
            ));
        }
        // Credits stored before the "Other roles" were fetched (used when
        // their refetch failed) do not say the track has none.
        let other_roles_fetched = release
            .recording_relations
            .as_ref()
            .is_some_and(|stored| stored.version >= super::enrich::OTHER_ROLES_RELATIONS_VERSION);
        // AcoustID values come from the file's audio. These fields never
        // clear, so a value not worked out leaves the file's alone.
        if let Some(found) = file_extras {
            for (field, value) in [
                (TagField::AcoustIdFingerprint, &found.acoustid_print),
                (TagField::AcoustIdId, &found.acoustid_id),
            ] {
                if let Some(value) = value {
                    canonical.insert(field.name().to_owned(), vec![value.clone()]);
                }
            }
        }
        warnings.extend(
            extras
                .acoustid_notes
                .iter()
                .filter(|(track, _)| track == track_id)
                .map(|(_, note)| note.clone()),
        );
        let mut credits_missing = false;
        let mut names_missing = false;
        let mut preserved: BTreeSet<&str> = profile
            .metadata
            .preserve_fields
            .iter()
            .filter_map(|name| target(name).map(TagField::name))
            .collect();
        preserved.extend(overridden);
        if genre_kept {
            preserved.insert(TagField::Genre.name());
        }
        if custom {
            // A custom edition has no release behind it: the file keeps
            // whatever release ids it holds (v2's custom release claims).
            preserved.insert(TagField::MusicBrainzReleaseId.name());
            preserved.insert(TagField::MusicBrainzReleaseTrackId.name());
        }
        if local {
            // Unmatched local-tags planning never writes or clears MusicBrainz
            // identifiers, nor overwrites existing file tags from missing canonicals.
            for field in LOCAL_SKIPPED_MBIDS {
                preserved.insert(field.name());
            }
        }
        for managed in &profile.metadata.fields {
            let Some(field) = target(&managed.field) else {
                continue;
            };
            if preserved.contains(field.name()) {
                continue;
            }
            if local {
                // Only audio-derived AcoustID fields (inserted into `canonical`
                // above) may be applied; all other local file tags stay intact.
                if let Some(values) = canonical.get(field.name())
                    && let Some(next) = mode_value(
                        managed.mode,
                        false,
                        &desired.get(field.name()).cloned().unwrap_or_default(),
                        Some(values),
                    )
                {
                    desired.insert(field.name().to_owned(), next);
                }
                continue;
            }
            if unresolved.contains(&field) {
                names_missing |= !matches!(managed.mode, FieldMode::Disabled | FieldMode::Preserve);
                continue;
            }
            if let Some(asked) = super::enrich::credit_asked(profile, &managed.field) {
                // Custom editions and roles the Relationships settings
                // leave out keep the file's credits.
                if synthetic || !asked {
                    continue;
                }
                if relations.is_none() {
                    credits_missing |= extras.credits != super::enrich::Credits::NotAsked
                        && !matches!(managed.mode, FieldMode::Disabled | FieldMode::Preserve);
                    continue;
                }
                if !other_roles_fetched && super::enrich::other_role_field(&managed.field) {
                    continue;
                }
                // A medley's work has no one title: the file keeps its own.
                if field == TagField::Work && relations.is_some_and(|found| found.works.len() > 1) {
                    continue;
                }
            }
            let existing = desired.get(field.name()).cloned().unwrap_or_default();
            if id3v23
                && save::joined_on_v23(field)
                && let Some(values) = canonical.get(field.name())
            {
                if let Some(values) = joined_mode_value(
                    managed.mode,
                    managed.clear_when_canonical_missing,
                    &existing,
                    values,
                ) {
                    desired.insert(field.name().to_owned(), values);
                }
                continue;
            }
            if let Some(values) = mode_value(
                managed.mode,
                managed.clear_when_canonical_missing,
                &existing,
                canonical.get(field.name()),
            ) {
                desired.insert(field.name().to_owned(), values);
            }
        }
        if credits_missing && extras.credits == super::enrich::Credits::Ready {
            // Fetched within the week, yet not for this track's recording
            // (or a work came without its credits): asking again gives
            // the same, so the file keeps its credits and is not held.
            tracing::info!(
                release = release.id,
                track = track.id,
                "MusicBrainz credits do not cover this track's recording; its credits are kept"
            );
            warnings.push(
                "MusicBrainz now lists this track differently; its credits and work are left as \
                 they are until it is identified again."
                    .to_owned(),
            );
        } else if credits_missing {
            if extras.automatic {
                return Err(credits_unavailable());
            }
            // A plan that did not ask MusicBrainz only lists it as deferred.
            if !extras.unasked.contains(super::enrich::Source::Musicbrainz) {
                warnings.push(
                    "MusicBrainz credits could not be read, so the file keeps its credits and \
                     work."
                        .to_owned(),
                );
            }
        }
        if names_missing && extras.names == super::enrich::Credits::Ready {
            // Fetched just now or within the week, yet without an artist
            // the stored credits name: MusicBrainz changed the credit
            // since identification, and asking again gives the same.
            tracing::info!(
                release = release.id,
                "MusicBrainz no longer credits an artist the stored edition names; \
                 the artist tags are kept"
            );
            warnings.push(
                "MusicBrainz now credits this release differently; its artist tags are left as \
                 they are until it is identified again."
                    .to_owned(),
            );
        } else if names_missing && extras.names != super::enrich::Credits::NotAsked {
            if extras.automatic {
                return Err(names_unavailable());
            }
            if !extras.unasked.contains(super::enrich::Source::Musicbrainz) {
                warnings.push(
                    "MusicBrainz artist names could not be read, so the file keeps its artist \
                     tags."
                        .to_owned(),
                );
            }
        }
        let mut protected: BTreeSet<String> =
            preserved.iter().map(|name| (*name).to_owned()).collect();
        // A script spelling of a protected field is protected too.
        for (spelling, field) in FIELD_SPELLINGS {
            if protected.contains(field.name()) {
                protected.insert(spelling.to_owned());
            }
        }
        for (script, program) in &scripts.tagging {
            let program = program
                .as_ref()
                .map_err(|fault| reasons::script_failed(&script.name, &fault.to_string()))?;
            let custom = custom_variables(program, &doc.custom);
            let refresh =
                move |fields: &BTreeMap<String, Vec<String>>| tagging_variables(fields, &custom);
            custom_target_warnings(program, &script.name, &mut warnings);
            script::run_tagging(
                program,
                &mut desired,
                &protected,
                &refresh,
                &mut script::Budget::default(),
            )
            .map_err(|fault| reasons::script_failed(&script.name, &fault.to_string()))?;
            fold_script_names(&mut desired, &script.name, &mut warnings);
        }
    }
    desired.retain(|_, values| !values.is_empty());
    let mut updates = TagUpdates::new();
    let mut mutations = Vec::new();
    let mut already_held_v23: Vec<(String, Vec<String>)> = Vec::new();
    let mut v23_narrowed: Vec<(String, TagField, Vec<String>, Vec<String>)> = Vec::new();
    let names: BTreeSet<&String> = before.keys().chain(desired.keys()).collect();
    for name in names {
        let old = before.get(name).cloned().unwrap_or_default();
        let new = desired.get(name).cloned().unwrap_or_default();
        if old == new {
            continue;
        }
        let Some(field) = TagField::from_name(name) else {
            continue;
        };
        // Defer fields whose narrowed v2.3 form (`TORY`, `TYER`/`TDAT`/`TIME`)
        // already matches the file until we know whether accepted multi-valued
        // edits will upgrade this file to ID3v2.4.
        if id3v23 && old == save::as_v23_holds(field, &new) {
            v23_narrowed.push((name.clone(), field, old, new));
            continue;
        }
        if doc.opaque.contains(name) {
            warnings.push(format!(
                "\"{name}\" holds a value in a form undo could not put back, so it is left as it is."
            ));
            continue;
        }
        // MP4 has no home for some fields (performer, arranger).
        let homeless = format == "m4a" && field.mp4().is_none();
        if !new.is_empty() && (homeless || !save::accepts(&TagEdit::new(field, new.clone()))) {
            warnings.push(format!(
                "\"{name}\" cannot hold {} in a {} file, so it is left as it is.",
                new.join("; "),
                format.to_uppercase()
            ));
            continue;
        }
        mutations.push(FieldMutation {
            name: name.clone(),
            operation: if new.is_empty() { "clear" } else { "set" }.to_owned(),
            before: json_value(&old),
            after: json_value(&new),
        });
        updates.insert(TagTarget::Field(field), new);
    }
    // Scrubbing: every native item outside the managed
    // fields goes, except the ones the profile preserves and v2's other
    // managed spellings, which always stay. The values are recorded in
    // the before-state, so undo and a baseline restore put them back.
    let mut scrubbed = Vec::new();
    if profile.metadata.enabled && profile.metadata.scrub_unmanaged_tags {
        let preserved = scrub_preserved(profile);
        for (key, values) in &doc.custom {
            if !scrub_removes(&preserved, key) {
                continue;
            }
            let target = TagTarget::Native(key.clone());
            mutations.push(FieldMutation {
                name: target.name(),
                operation: "clear".to_owned(),
                before: json_value(values),
                after: serde_json::Value::Null,
            });
            updates.insert(target, Vec::new());
            scrubbed.push((key.clone(), values.clone()));
        }
    }
    if !writable && !updates.is_empty() {
        warnings.push(format!(
            "Tags cannot be written to {} files, so only the file's path is managed.",
            format.to_uppercase()
        ));
        updates = TagUpdates::new();
        mutations.clear();
        scrubbed.clear();
    }
    let upgrades_to_v24 = id3v23
        && writable
        && updates.iter().any(|update| {
            matches!(
                update,
                TagUpdate::Field { field, values }
                    if values.len() > 1 && save::joined_on_v23(field)
            )
        });
    for (name, field, old, new) in v23_narrowed {
        if !upgrades_to_v24 {
            already_held_v23.push((name, new));
            continue;
        }
        if doc.opaque.contains(&name) {
            warnings.push(format!(
                "\"{name}\" holds a value in a form undo could not put back, so it is left as it is."
            ));
            continue;
        }
        let homeless = format == "m4a" && field.mp4().is_none();
        if !new.is_empty() && (homeless || !save::accepts(&TagEdit::new(field, new.clone()))) {
            warnings.push(format!(
                "\"{name}\" cannot hold {} in a {} file, so it is left as it is.",
                new.join("; "),
                format.to_uppercase()
            ));
            continue;
        }
        mutations.push(FieldMutation {
            name,
            operation: if new.is_empty() { "clear" } else { "set" }.to_owned(),
            before: json_value(&old),
            after: json_value(&new),
        });
        updates.insert(TagTarget::Field(field), new);
    }
    // What the file holds after the write: skipped fields keep their value,
    // while date fields already held in ID3v2.3's narrowed form keep their
    // planned full date form for naming scripts.
    let mut desired = before;
    for (name, values) in already_held_v23 {
        if values.is_empty() {
            desired.remove(&name);
        } else {
            desired.insert(name, values);
        }
    }
    for update in updates.iter() {
        if let TagUpdate::Field { field, values } = update {
            if values.is_empty() {
                desired.remove(field.name());
            } else {
                desired.insert(field.name().to_owned(), values.to_vec());
            }
        }
    }
    Ok(TagPlan {
        updates,
        desired,
        mutations,
        warnings,
        scrubbed,
        deferred,
    })
}

/// An automatic run's file whose MusicBrainz credits could not be read:
/// it is written once they can be, never with its credits left stale.
fn credits_unavailable() -> ItemReason {
    ItemReason {
        code: "METADATA_UNAVAILABLE".to_owned(),
        message: "MusicBrainz credits for this file could not be read, so it was not written."
            .to_owned(),
        action: "Automatic management looks again by itself; a preview by hand writes the other \
                 fields and keeps the file's credits."
            .to_owned(),
    }
}

/// An automatic run's file whose artist names could not be read from
/// MusicBrainz: it is written once they can be.
fn names_unavailable() -> ItemReason {
    ItemReason {
        code: "METADATA_UNAVAILABLE".to_owned(),
        message: "MusicBrainz artist names for this file could not be read, so it was not written."
            .to_owned(),
        action: "Automatic management looks again by itself; a preview by hand writes the other \
                 fields and keeps the file's artist tags."
            .to_owned(),
    }
}

/// Native spellings (folded keys) a scrub never removes: every spelling
/// in the per-format maps (ID3 TXXX, the ID3 frame list, the Vorbis and MP4
/// key maps), plus spellings of other managed names (comment, encoder,
/// copyright, publisher, grouping). Spellings a writable field owns never
/// reach the scrub; they are listed so this set stays complete.
const SCRUB_KEEPS: &[&str] = &[
    "id3:comm:itunnorm",
    "id3:comm:itunpgap",
    "id3:comm:itunsmpb",
    "id3:grp1",
    "id3:ipls",
    "id3:mvin",
    "id3:mvnm",
    "id3:popm",
    "id3:sylt",
    "id3:talb",
    "id3:tbpm",
    "id3:tcmp",
    "id3:tcom",
    "id3:tcon",
    "id3:tcop",
    "id3:tdor",
    "id3:tdrc",
    "id3:tenc",
    "id3:text",
    "id3:tipl",
    "id3:tit1",
    "id3:tit2",
    "id3:tkey",
    "id3:tmcl",
    "id3:tmed",
    "id3:tmoo",
    "id3:tpe1",
    "id3:tpe2",
    "id3:tpe3",
    "id3:tpe4",
    "id3:tpos",
    "id3:tpub",
    "id3:trck",
    "id3:tso2",
    "id3:tsoa",
    "id3:tsop",
    "id3:tsot",
    "id3:tsrc",
    "id3:tsst",
    "id3:txxx:acoustid fingerprint",
    "id3:txxx:acoustid id",
    "id3:txxx:arranger",
    "id3:txxx:artists",
    "id3:txxx:asin",
    "id3:txxx:barcode",
    "id3:txxx:catalognumber",
    "id3:txxx:fmps_rating",
    "id3:txxx:initialkey",
    "id3:txxx:itunnorm",
    "id3:txxx:itunpgap",
    "id3:txxx:itunsmpb",
    "id3:txxx:label",
    "id3:txxx:mood",
    "id3:txxx:musicbrainz album artist id",
    "id3:txxx:musicbrainz album id",
    "id3:txxx:musicbrainz album release country",
    "id3:txxx:musicbrainz album status",
    "id3:txxx:musicbrainz album type",
    "id3:txxx:musicbrainz artist id",
    "id3:txxx:musicbrainz release group id",
    "id3:txxx:musicbrainz release track id",
    "id3:txxx:musicbrainz work id",
    "id3:txxx:producer",
    "id3:txxx:rating",
    "id3:txxx:replaygain_album_gain",
    "id3:txxx:replaygain_album_peak",
    "id3:txxx:replaygain_track_gain",
    "id3:txxx:replaygain_track_peak",
    "id3:txxx:work",
    "id3:uslt",
    "mp4:----:acoustid fingerprint",
    "mp4:----:acoustid id",
    "mp4:----:arranger",
    "mp4:----:artists",
    "mp4:----:asin",
    "mp4:----:barcode",
    "mp4:----:bpm",
    "mp4:----:catalognumber",
    "mp4:----:conductor",
    "mp4:----:discsubtitle",
    "mp4:----:fmps_rating",
    "mp4:----:initialkey",
    "mp4:----:isrc",
    "mp4:----:itunnorm",
    "mp4:----:itunpgap",
    "mp4:----:itunsmpb",
    "mp4:----:label",
    "mp4:----:lyricist",
    "mp4:----:media",
    "mp4:----:mood",
    "mp4:----:musicbrainz album artist id",
    "mp4:----:musicbrainz album id",
    "mp4:----:musicbrainz album release country",
    "mp4:----:musicbrainz album status",
    "mp4:----:musicbrainz album type",
    "mp4:----:musicbrainz artist id",
    "mp4:----:musicbrainz release group id",
    "mp4:----:musicbrainz release track id",
    "mp4:----:musicbrainz track id",
    "mp4:----:musicbrainz work id",
    "mp4:----:originaldate",
    "mp4:----:performer",
    "mp4:----:producer",
    "mp4:----:rating",
    "mp4:----:remixer",
    "mp4:----:replaygain_album_gain",
    "mp4:----:replaygain_album_peak",
    "mp4:----:replaygain_track_gain",
    "mp4:----:replaygain_track_peak",
    "mp4:aart",
    "mp4:cpil",
    "mp4:cprt",
    "mp4:disk",
    "mp4:rate",
    "mp4:soaa",
    "mp4:soal",
    "mp4:soar",
    "mp4:sonm",
    "mp4:tmpo",
    "mp4:trkn",
    "mp4:\u{a9}alb",
    "mp4:\u{a9}art",
    "mp4:\u{a9}cmt",
    "mp4:\u{a9}day",
    "mp4:\u{a9}gen",
    "mp4:\u{a9}lyr",
    "mp4:\u{a9}mvc",
    "mp4:\u{a9}mvi",
    "mp4:\u{a9}mvn",
    "mp4:\u{a9}nam",
    "mp4:\u{a9}too",
    "mp4:\u{a9}wrk",
    "mp4:\u{a9}wrt",
    "vorbis:acoustid_fingerprint",
    "vorbis:acoustid_id",
    "vorbis:album",
    "vorbis:albumartist",
    "vorbis:albumartists",
    "vorbis:albumartistsort",
    "vorbis:albumsort",
    "vorbis:arranger",
    "vorbis:artist",
    "vorbis:artists",
    "vorbis:artistsort",
    "vorbis:asin",
    "vorbis:barcode",
    "vorbis:bpm",
    "vorbis:catalognumber",
    "vorbis:comment",
    "vorbis:compilation",
    "vorbis:composer",
    "vorbis:conductor",
    "vorbis:copyright",
    "vorbis:date",
    "vorbis:description",
    "vorbis:discnumber",
    "vorbis:discsubtitle",
    "vorbis:disctotal",
    "vorbis:encoded-by",
    "vorbis:encodedby",
    "vorbis:fmps_rating",
    "vorbis:genre",
    "vorbis:initialkey",
    "vorbis:isrc",
    "vorbis:itunnorm",
    "vorbis:itunpgap",
    "vorbis:itunsmpb",
    "vorbis:key",
    "vorbis:label",
    "vorbis:lyricist",
    "vorbis:lyrics",
    "vorbis:media",
    "vorbis:mood",
    "vorbis:movement",
    "vorbis:movementname",
    "vorbis:movementnumber",
    "vorbis:movementtotal",
    "vorbis:musicbrainz_albumartistid",
    "vorbis:musicbrainz_albumid",
    "vorbis:musicbrainz_albumstatus",
    "vorbis:musicbrainz_albumtype",
    "vorbis:musicbrainz_artistid",
    "vorbis:musicbrainz_releasegroupid",
    "vorbis:musicbrainz_releasetrackid",
    "vorbis:musicbrainz_trackid",
    "vorbis:musicbrainz_workid",
    "vorbis:organization",
    "vorbis:originaldate",
    "vorbis:performer",
    "vorbis:producer",
    "vorbis:publisher",
    "vorbis:rating",
    "vorbis:releasecountry",
    "vorbis:releasestatus",
    "vorbis:releasetype",
    "vorbis:remixer",
    "vorbis:replaygain_album_gain",
    "vorbis:replaygain_album_peak",
    "vorbis:replaygain_track_gain",
    "vorbis:replaygain_track_peak",
    "vorbis:syncedlyrics",
    "vorbis:title",
    "vorbis:titlesort",
    "vorbis:totaldiscs",
    "vorbis:totaltracks",
    "vorbis:tracknumber",
    "vorbis:tracktotal",
    "vorbis:unsyncedlyrics",
    "vorbis:work",
];

/// The native items (folded keys) this profile's preserved names keep
/// from a scrub.
pub(super) fn scrub_preserved(profile: &LibraryManagementProfile) -> Vec<String> {
    profile
        .metadata
        .preserve_fields
        .iter()
        .flat_map(|name| preserved_native(name))
        .collect()
}

/// Whether a scrub removes this native item (`id3:GEOB`), given
/// [`scrub_preserved`].
pub(super) fn scrub_removes(preserved: &[String], key: &str) -> bool {
    let folded = key.to_ascii_lowercase();
    !preserved.contains(&folded) && !scrub_keeps(&folded)
}

/// Whether a scrub keeps this native item (a folded key): v2's managed
/// names in every spelling, every MusicBrainz and AcoustID id, per-email
/// Vorbis ratings, and ReplayGain items beyond the written ones.
fn scrub_keeps(folded: &str) -> bool {
    if SCRUB_KEEPS.contains(&folded) || folded.starts_with("vorbis:rating:") {
        return true;
    }
    let name = folded
        .split_once(':')
        .map_or(folded, |(_, rest)| rest)
        .trim_start_matches("txxx:")
        .trim_start_matches("----:");
    name.starts_with("musicbrainz")
        || name.starts_with("acoustid")
        || name.starts_with("replaygain")
}

/// The native items (folded keys) a preserved name keeps from a scrub,
/// for common names outside the managed fields (`grouping`, `mood`) and
/// for any key named outright (`vorbis:mood`). A managed field never
/// reaches the scrub.
fn preserved_native(name: &str) -> Vec<String> {
    let name = name.trim().to_ascii_lowercase();
    if name.contains(':') {
        return vec![name];
    }
    let keys: &[&str] = match name.as_str() {
        "grouping" => &["id3:tit1", "vorbis:grouping", "mp4:\u{a9}grp"],
        "bpm" => &["id3:tbpm", "vorbis:bpm"],
        "encoder" => &["id3:tsse", "vorbis:encoder"],
        "mood" => &["id3:tmoo", "vorbis:mood", "mp4:----:mood"],
        "language" => &["id3:tlan", "vorbis:language", "mp4:----:language"],
        "script" => &["id3:txxx:script", "vorbis:script", "mp4:----:script"],
        _ => &[],
    };
    keys.iter().map(|key| (*key).to_owned()).collect()
}

/// Effective override state for one tag field, resolving the last matching
/// entry (track overrides and live tag-editor edits beat album overrides).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldOverride<'a> {
    None,
    Preserve,
    Cleared,
    Set(&'a [String]),
}

/// True when `values` holds at least one non-empty, non-whitespace string.
pub(crate) fn has_non_empty(values: Option<&[String]>) -> bool {
    values.is_some_and(|vs| vs.iter().any(|v| !v.trim().is_empty()))
}

/// Effective override for `field` from `overrides`, letting later entries
/// (track overrides and tag edits) win over earlier album-wide entries.
pub(crate) fn effective_field_override<'a>(
    overrides: &'a super::planner::Overrides,
    field: TagField,
) -> FieldOverride<'a> {
    let Some((_, mode, values)) = overrides
        .fields
        .iter()
        .rev()
        .find(|(candidate, _, _)| *candidate == field)
    else {
        return FieldOverride::None;
    };
    match mode.as_str() {
        "replace" if has_non_empty(Some(values.as_slice())) => FieldOverride::Set(values),
        "replace" | "clear" => FieldOverride::Cleared,
        _ => FieldOverride::Preserve,
    }
}

/// ReplayGain tag fields required by `settings` for a single-track or
/// whole-album plan.
pub(crate) fn replaygain_fields_needed(
    settings: &droppedneedle_kernel::runtime_config::sections::ReplayGainManagementSettings,
    whole_album: bool,
) -> &'static [TagField] {
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;
    const TRACK_FIELDS: &[TagField] =
        &[TagField::ReplayGainTrackGain, TagField::ReplayGainTrackPeak];
    const ALBUM_FIELDS: &[TagField] = &[
        TagField::ReplayGainTrackGain,
        TagField::ReplayGainTrackPeak,
        TagField::ReplayGainAlbumGain,
        TagField::ReplayGainAlbumPeak,
    ];
    if !settings.enabled || settings.mode == ReplayGainMode::Preserve {
        &[]
    } else if settings.album_aware && whole_album {
        ALBUM_FIELDS
    } else {
        TRACK_FIELDS
    }
}

/// Put measured ReplayGain into the file's fields as the profile's mode
/// says: preserve never writes, fill-missing writes absent fields only,
/// replace writes them all. Album values follow `album_aware`. Returns the
/// fields this section answers for when it runs. `unasked`: the plan did not
/// ask for the measuring and left this file for apply, so nothing is missing
/// yet that the file should warn about.
fn replaygain(
    profile: &LibraryManagementProfile,
    overrides: &super::planner::Overrides,
    measured: Option<&super::enrich::ReplayGainValues>,
    note: Option<&str>,
    unasked: bool,
    desired: &mut BTreeMap<String, Vec<String>>,
    warnings: &mut Vec<String>,
) -> Result<&'static [TagField], ItemReason> {
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;
    let settings = &profile.enrichment.replaygain;
    let fields = replaygain_fields_needed(settings, true);
    if fields.is_empty() {
        return Ok(&[]);
    }
    let mut unmeasured = false;
    let mut missing_from_override = false;
    for &field in fields {
        let present = has_non_empty(desired.get(field.name()).map(Vec::as_slice));
        match effective_field_override(overrides, field) {
            FieldOverride::Set(_) => continue,
            FieldOverride::Cleared => {
                missing_from_override = true;
                continue;
            }
            FieldOverride::Preserve => {
                if !present {
                    missing_from_override = true;
                }
                continue;
            }
            FieldOverride::None => {}
        }
        let value = measured.and_then(|found| match field {
            TagField::ReplayGainTrackGain => Some(&found.track_gain),
            TagField::ReplayGainTrackPeak => Some(&found.track_peak),
            TagField::ReplayGainAlbumGain => found.album_gain.as_ref(),
            TagField::ReplayGainAlbumPeak => found.album_peak.as_ref(),
            _ => None,
        });
        match value {
            Some(value) if settings.mode == ReplayGainMode::Replace || !present => {
                desired.insert(field.name().to_owned(), vec![value.clone()]);
            }
            Some(_) => {}
            None => unmeasured |= !present || settings.mode == ReplayGainMode::Replace,
        }
    }
    if (unmeasured || missing_from_override) && settings.required {
        return Err(reasons::metadata_unavailable("ReplayGain"));
    }
    if unmeasured {
        match note {
            Some(note) => warnings.push(super::enrich::replaygain_unmeasured(Some(note))),
            // A file whose measuring this plan did not ask for and left for
            // apply is only listed as deferred.
            None if unasked => {}
            None => warnings.push(super::enrich::replaygain_unmeasured(None)),
        }
    }
    Ok(fields)
}

/// Field values as the pages show them: one value as text, several as a
/// list, none as null.
pub fn json_value(values: &[String]) -> serde_json::Value {
    match values {
        [] => serde_json::Value::Null,
        [one] => serde_json::Value::String(one.clone()),
        many => serde_json::Value::from(many.to_vec()),
    }
}

/// True when `release` spans more than one medium.
pub(crate) fn is_multi_disc(release: &Release) -> bool {
    release.media.len() > 1
}

/// The release group's primary and secondary types in order.
pub(crate) fn release_types(release: &Release) -> Vec<String> {
    release
        .primary_type
        .iter()
        .chain(&release.secondary_types)
        .cloned()
        .collect()
}

/// Facts about a file that naming reads besides its tags.
pub struct NamingFacts<'a> {
    pub extension: &'a str,
    pub codec: &'a str,
    /// Kilobits a second, as the catalog stores it.
    pub bit_rate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub medium_format: String,
    pub medium_number: i64,
    /// The edition's MusicBrainz disambiguation, or empty.
    pub album_disambiguation: String,
    /// The first album artist's MusicBrainz disambiguation, or empty.
    pub album_artist_disambiguation: String,
    /// The first track artist's MusicBrainz disambiguation, or empty.
    pub artist_disambiguation: String,
    /// The release's first credited artist, named as the album artist
    /// is, or empty.
    pub primary_album_artist: String,
    /// The release group's primary and secondary types, used as fallback when
    /// planned tags carry no `release_type`.
    pub release_types: Vec<String>,
    /// True when the release spans more than one medium.
    pub is_multi_disc: bool,
}

/// How a profile names a release's artists. A custom edition, or a
/// profile that writes no metadata, keeps the names as credited: there
/// is no MusicBrainz release to ask for the artists' own, or nothing
/// renamed them.
pub fn artist_naming<'a>(
    profile: &LibraryManagementProfile,
    release: &'a Release,
) -> picard::ArtistNaming<'a> {
    if !profile.metadata.enabled || super::custom::is_synthetic(release) {
        picard::ArtistNaming::credited()
    } else {
        picard::ArtistNaming::new(
            &profile.metadata.artist_credits,
            release.artist_names.as_ref(),
        )
    }
}

/// How naming scripts name the album's main artist: as the profile names
/// artists when it writes artist names, else as credited, since no names
/// are fetched for it and its artist tags are the file's own.
pub fn main_artist_naming<'a>(
    profile: &LibraryManagementProfile,
    release: &'a Release,
) -> picard::ArtistNaming<'a> {
    if super::enrich::names_wanted(profile) {
        artist_naming(profile, release)
    } else {
        picard::ArtistNaming::credited()
    }
}

/// The release's first credited artist under `naming`, worked out from
/// the release rather than the planned tags, which an ID3v2.3 file holds
/// joined into one value. Empty when the release credits no artist, and
/// `None` when the name `naming` needs was not fetched.
pub fn primary_album_artist(
    release: &Release,
    naming: &picard::ArtistNaming<'_>,
) -> Option<String> {
    let Some(artist) = release.artists.first() else {
        return Some(String::new());
    };
    naming
        .resolve(&artist.id, &artist.name, artist.sort_name.as_deref())
        .map(|(name, _)| name.trim().to_owned())
}

/// The first album artist's and the first track artist's MusicBrainz
/// disambiguation, empty where there is none. A track with no credit of
/// its own is credited to the release's artists, as its tags are. A
/// release stored before its credits kept the value takes it from the
/// artist names lookup, which naming scripts that read it ask for.
pub fn artist_disambiguations(release: &Release, track: &ReleaseTrack) -> (String, String) {
    let first = |artists: &[crate::matching::model::CreditedArtist]| {
        let artist = artists.first();
        artist
            .and_then(|artist| artist.disambiguation.clone())
            .or_else(|| {
                let id = artist?.id.to_ascii_lowercase();
                release
                    .artist_names
                    .as_ref()?
                    .artists
                    .get(&id)?
                    .disambiguation
                    .clone()
            })
            .unwrap_or_default()
    };
    let track_artists = if track.artists.is_empty() {
        &release.artists
    } else {
        &track.artists
    };
    (first(&release.artists), first(track_artists))
}

fn first(fields: &BTreeMap<String, Vec<String>>, name: &str) -> String {
    fields
        .get(name)
        .and_then(|values| values.first())
        .cloned()
        .unwrap_or_default()
}

fn list(fields: &BTreeMap<String, Vec<String>>, name: &str) -> Value {
    Value::List(fields.get(name).cloned().unwrap_or_default())
}

fn number(text: &str) -> Value {
    text.split('/')
        .next()
        .and_then(|part| part.trim().parse::<i64>().ok())
        .map_or_else(|| Value::Text(text.to_owned()), Value::Int)
}

/// The one-letter bucket for an album artist ("The Cure" files under C).
fn initial(artist: &str) -> String {
    script::initial_bucket(artist)
}

/// Split one raw release-type string on `;`, and on `/` unless the token is
/// `"mixtape/street"` (case-insensitive) so ID3v2.3 `/`-joined tags parse
/// cleanly without corrupting `"Mixtape/Street"`.
fn split_release_type_tokens(raw: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    for piece in raw.split(';') {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("mixtape/street") {
            tokens.push(trimmed);
            continue;
        }
        let parts: Vec<&str> = trimmed
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        let mut idx = 0;
        while idx < parts.len() {
            if idx + 1 < parts.len()
                && parts[idx].eq_ignore_ascii_case("mixtape")
                && parts[idx + 1].eq_ignore_ascii_case("street")
            {
                tokens.push("mixtape/street");
                idx += 2;
            } else {
                tokens.push(parts[idx]);
                idx += 1;
            }
        }
    }
    tokens
}

/// Classify raw release-type entries into display-cased primary and
/// deduplicated secondary lists.
fn classify_release_types(raw_entries: &[String]) -> (String, Vec<String>) {
    let mut primary = String::new();
    let mut secondary = Vec::new();
    for entry in raw_entries {
        for token in split_release_type_tokens(entry) {
            let folded = token.to_ascii_lowercase();
            let mb_primary = match folded.as_str() {
                "album" => Some("Album"),
                "single" => Some("Single"),
                "ep" => Some("EP"),
                "broadcast" => Some("Broadcast"),
                "other" => Some("Other"),
                _ => None,
            };
            if let Some(canonical) = mb_primary {
                if primary.is_empty() {
                    primary = canonical.to_owned();
                }
                continue;
            }
            let label = match folded.as_str() {
                "compilation" => "Compilation".to_owned(),
                "soundtrack" => "Soundtrack".to_owned(),
                "spokenword" => "Spokenword".to_owned(),
                "interview" => "Interview".to_owned(),
                "audiobook" => "Audiobook".to_owned(),
                "audio drama" => "Audio drama".to_owned(),
                "live" => "Live".to_owned(),
                "remix" => "Remix".to_owned(),
                "dj-mix" => "DJ-mix".to_owned(),
                "mixtape/street" => "Mixtape/Street".to_owned(),
                "demo" => "Demo".to_owned(),
                "field recording" => "Field recording".to_owned(),
                _ => script::title_case(token),
            };
            if !secondary.iter().any(|existing| existing == &label) {
                secondary.push(label);
            }
        }
    }
    (primary, secondary)
}

/// The variables a naming script reads, from the file's planned tags.
pub fn naming_variables(
    fields: &BTreeMap<String, Vec<String>>,
    facts: &NamingFacts<'_>,
) -> Variables {
    let mut variables = field_variables(fields);
    variables.extend(
        derived_variables(fields)
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value)),
    );
    let artist = first(fields, "artist");
    let album_artist = first(fields, "album_artist");
    let albumartist = if album_artist.is_empty() {
        artist.clone()
    } else {
        album_artist.clone()
    };
    let primary_album_artist = if facts.primary_album_artist.is_empty() {
        albumartist.clone()
    } else {
        facts.primary_album_artist.clone()
    };
    let raw_release_types: &[String] = match fields.get("release_type") {
        Some(values) if values.iter().any(|value| !value.trim().is_empty()) => values.as_slice(),
        _ => &facts.release_types,
    };
    let (primary_release_type, secondary_release_types) = classify_release_types(raw_release_types);
    let secondary_release_type = secondary_release_types.first().cloned().unwrap_or_default();
    let display_release_type = if !secondary_release_type.is_empty() {
        secondary_release_type.clone()
    } else {
        primary_release_type.clone()
    };
    let kbps = facts.bit_rate.unwrap_or(0);
    let pairs = [
        ("artist", Value::Text(artist)),
        ("artists", list(fields, "artists")),
        ("artist_sorts", list(fields, "artist_sort")),
        ("album_artist", Value::Text(album_artist)),
        (
            "album_artists",
            match fields.get("album_artists") {
                Some(values) if !values.is_empty() => Value::List(values.clone()),
                _ => Value::List(fields.get("album_artist").cloned().unwrap_or_default()),
            },
        ),
        ("album_artist_sorts", list(fields, "album_artist_sort")),
        ("primary_album_artist", Value::Text(primary_album_artist)),
        ("initial", Value::Text(initial(&albumartist))),
        ("albumartist", Value::Text(albumartist)),
        ("genre", Value::Text(first(fields, "genre"))),
        ("track", number(&first(fields, "track_number"))),
        ("disc", number(&first(fields, "disc_number"))),
        ("ext", Value::Text(facts.extension.to_owned())),
        ("extension", Value::Text(facts.extension.to_owned())),
        ("medium", Value::Text(first(fields, "media"))),
        (
            "musicbrainz_id",
            Value::Text(first(fields, "musicbrainz_release_group_id")),
        ),
        (
            "artist_mbid",
            Value::Text(first(fields, "musicbrainz_artist_id")),
        ),
        ("codec", Value::Text(facts.codec.to_owned())),
        (
            "quality",
            Value::Text(if facts.bit_depth.is_some() {
                "lossless".to_owned()
            } else {
                format!("{kbps}kbps")
            }),
        ),
        ("bitrate", Value::Int(kbps)),
        (
            "sample_rate",
            facts.sample_rate.map_or(Value::Null, Value::Int),
        ),
        ("bit_depth", facts.bit_depth.map_or(Value::Null, Value::Int)),
        (
            "album_disambiguation",
            Value::Text(facts.album_disambiguation.clone()),
        ),
        ("medium_format", Value::Text(facts.medium_format.clone())),
        ("medium_number", Value::Int(facts.medium_number)),
        (
            "albumartist_disambiguation",
            Value::Text(facts.album_artist_disambiguation.clone()),
        ),
        (
            "artist_disambiguation",
            Value::Text(facts.artist_disambiguation.clone()),
        ),
        ("primary_release_type", Value::Text(primary_release_type)),
        (
            "secondary_release_types",
            Value::List(secondary_release_types),
        ),
        (
            "secondary_release_type",
            Value::Text(secondary_release_type),
        ),
        ("display_release_type", Value::Text(display_release_type)),
        ("is_multi_disc", Value::Bool(facts.is_multi_disc)),
    ];
    for (name, value) in pairs {
        variables.insert(name.to_owned(), value);
    }
    variables
}

/// The files Library Management moves with an album in library folder
/// `root_id`, case-folded: its profile's sidecar patterns, or a new
/// profile's while no profile is set up. Empty while the settings don't
/// read, so nothing is taken as a sidecar on a guess.
pub(crate) fn sidecar_patterns(
    management: &droppedneedle_kernel::runtime_config::Live<LibraryManagement>,
    root_id: &str,
) -> Vec<Vec<char>> {
    use droppedneedle_kernel::runtime_config::sections::OrganizationManagementSettings;
    let Some(stored) = management.read() else {
        return Vec::new();
    };
    let mut settings = LibraryManagement::clone(&stored);
    settings::complete_fields(&mut settings);
    let assignment = root_assignment(&settings, root_id);
    let unset = assignment
        .profile_id
        .as_deref()
        .unwrap_or(&settings.default_profile_id)
        .is_empty();
    let patterns = if unset {
        OrganizationManagementSettings::default().sidecar_patterns
    } else {
        match settings::pin_profile(&settings, &assignment) {
            Ok(profile) => profile.organization.sidecar_patterns,
            Err(error) => {
                tracing::warn!(
                    root_id,
                    ?error,
                    "a library folder's sidecar patterns don't read; no sidecar is taken"
                );
                Vec::new()
            }
        }
    };
    patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::enrich::{
        AlbumExtras, Credits, LiveSources, LyricsAnswer, Source, genres_unanswered,
        replaygain_unmeasured,
    };
    use crate::management::planner::Overrides;
    use crate::matching::model::{RecordingRelations, ReleaseRelations, RoleCredit, WorkCredit};
    use droppedneedle_kernel::runtime_config::sections::{
        PathCompatibilitySettings, RelationshipType,
    };

    /// Naming facts for a file with nothing known about it but its
    /// primary album artist.
    fn naming_facts(primary_album_artist: &str) -> NamingFacts<'static> {
        NamingFacts {
            extension: "x",
            codec: "x",
            bit_rate: None,
            sample_rate: None,
            bit_depth: None,
            medium_format: String::new(),
            medium_number: 1,
            album_disambiguation: String::new(),
            album_artist_disambiguation: String::new(),
            artist_disambiguation: String::new(),
            primary_album_artist: primary_album_artist.to_owned(),
            release_types: Vec::new(),
            is_multi_disc: false,
        }
    }

    /// The classical probe: Gould and Karajan's Beethoven concerto, then
    /// Sibelius and a spoken track that performs no work.
    fn classical() -> (Release, ReleaseRelations) {
        recorded("release_relations_classical.json", &[])
    }

    /// Relationships to retype, each `(artist, recorded type, new type)`.
    type Retype = [(&'static str, &'static str, &'static str)];

    /// A recorded relations answer as planning sees it, with the
    /// relationships in `retype` retyped in the JSON first: the types the
    /// recordings lack, made from recorded shapes.
    fn recorded(fixture: &str, retype: &Retype) -> (Release, ReleaseRelations) {
        fn retype_in(value: &mut serde_json::Value, retype: &Retype) {
            match value {
                serde_json::Value::Object(map) => {
                    let artist = map
                        .get("artist")
                        .and_then(|artist| artist.get("name"))
                        .and_then(serde_json::Value::as_str);
                    let kind = map.get("type").and_then(serde_json::Value::as_str);
                    if let Some((_, _, to)) = retype
                        .iter()
                        .find(|(name, from, _)| Some(*name) == artist && Some(*from) == kind)
                    {
                        map.insert("type".to_owned(), serde_json::Value::from(*to));
                    }
                    map.values_mut().for_each(|child| retype_in(child, retype));
                }
                serde_json::Value::Array(items) => {
                    items.iter_mut().for_each(|item| retype_in(item, retype));
                }
                _ => {}
            }
        }
        let path = format!(
            "{}/../tests/fixtures/musicbrainz/{fixture}",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("probe reads")).expect("parses");
        retype_in(&mut value, retype);
        let wire: droppedneedle_providers::musicbrainz::MbRelease =
            serde_json::from_value(value).expect("probe decodes");
        let relations = crate::identify::sources::relations_from_wire(&wire, 1);
        let tracks = wire.media[0]
            .tracks
            .iter()
            .map(|track| ReleaseTrack {
                id: track.id.clone(),
                recording_id: track.recording.as_ref().expect("recording").id.clone(),
                title: track.title.clone().unwrap_or_default(),
                disc: 1,
                position: track.position.unwrap_or(0),
                ..ReleaseTrack::default()
            })
            .collect();
        let release = Release {
            id: wire.id.clone(),
            release_group_id: "22222222-2222-4222-8222-222222222222".to_owned(),
            title: wire.title.clone().unwrap_or_default(),
            tracks,
            ..Release::default()
        };
        (release, relations)
    }

    /// The Picard profile with every credit field on replace, clear as
    /// given, and `relationships` adjusted by `adjust`.
    fn credit_profile(
        clear: bool,
        adjust: impl Fn(&mut droppedneedle_kernel::runtime_config::sections::RelationshipCreditSettings),
    ) -> PinnedProfile {
        let mut settings = settings::initial_settings();
        for profile in &mut settings.profiles {
            for field in &mut profile.metadata.fields {
                if super::super::enrich::CREDIT_FIELDS
                    .iter()
                    .any(|(name, _)| *name == field.field)
                {
                    field.mode = FieldMode::Replace;
                    field.clear_when_canonical_missing = clear;
                }
            }
            adjust(&mut profile.metadata.relationships);
            profile.genres.enabled = false;
        }
        pin(&settings, settings::TAG_FILES_ONLY_PROFILE_ID, None).expect("pinned")
    }

    /// A file holding a credit of every kind already.
    fn tagged() -> TagDocument {
        let managed: BTreeMap<String, Vec<String>> = [
            "composer",
            "lyricist",
            "conductor",
            "performer",
            "arranger",
            "remixer",
            "producer",
            "engineer",
            "mixer",
            "dj_mixer",
            "writer",
            "director",
            "work",
            "musicbrainz_work_id",
        ]
        .iter()
        .map(|name| ((*name).to_owned(), vec![format!("Old {name}")]))
        .collect();
        serde_json::from_value(serde_json::json!({"managed": managed, "custom": {}}))
            .expect("document")
    }

    fn plan_credits(
        pinned: &PinnedProfile,
        release: &Release,
        index: usize,
        extras: &AlbumExtras,
    ) -> Result<TagPlan, ItemReason> {
        let doc = tagged();
        plan_tags(
            pinned,
            &CompiledScripts::new(pinned),
            &FileInput {
                release,
                track: &release.tracks[index],
                doc: &doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides: &Overrides::default(),
                extras,
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
    }

    fn credit(role: &str, relation_type: &str, name: &str, attributes: &[&str]) -> RoleCredit {
        RoleCredit {
            role: role.to_owned(),
            relation_type: relation_type.to_owned(),
            name: name.to_owned(),
            artist_id: format!("id-{name}"),
            attributes: attributes.iter().map(|value| (*value).to_owned()).collect(),
            ..RoleCredit::default()
        }
    }

    /// Credits from the recording's and its work's MusicBrainz
    /// relationships, each role as Picard writes it. Only what was
    /// fetched for this very recording is used; anything else leaves the
    /// file's credits alone, even with clear ticked, and an automatic run
    /// will not write the file at all.
    #[test]
    fn credits_come_from_the_fetched_relationships() {
        let (mut release, relations) = classical();
        release.graft_relations(&relations);
        let ready = AlbumExtras {
            credits: Credits::Ready,
            ..AlbumExtras::default()
        };
        let pinned = credit_profile(true, |_| {});
        let value =
            |plan: &TagPlan, name: &str| plan.desired.get(name).cloned().unwrap_or_default();
        let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        let old = |name: &str| vec![format!("Old {name}")];

        // Each role's values; roles nobody holds are cleared.
        let plan = plan_credits(&pinned, &release, 0, &ready).expect("planned");
        assert_eq!(value(&plan, "composer"), owned(&["Ludwig van Beethoven"]));
        assert_eq!(value(&plan, "conductor"), owned(&["Herbert von Karajan"]));
        assert_eq!(
            value(&plan, "performer"),
            owned(&["Glenn Gould (piano)", "Berliner Philharmoniker (orchestra)"])
        );
        assert_eq!(
            value(&plan, "work"),
            owned(&[
                "Concerto for Piano and Orchestra no. 3 in C minor, op. 37: I. Allegro con brio"
            ])
        );
        assert_eq!(
            value(&plan, "musicbrainz_work_id"),
            owned(&["d6843235-961a-37ab-85a4-a0e7e027f752"])
        );
        for name in ["lyricist", "arranger", "remixer", "producer"] {
            assert_eq!(value(&plan, name), Vec::<String>::new(), "{name}");
        }
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);

        // Fetched with nothing there: clear removes them.
        let plan = plan_credits(&pinned, &release, 6, &ready).expect("planned");
        assert_eq!(value(&plan, "composer"), Vec::<String>::new());
        assert_eq!(value(&plan, "work"), Vec::<String>::new());

        // A role switched off, or the switch itself, is left alone; the
        // work fields ignore those settings.
        let no_conductor = credit_profile(true, |relationships| {
            relationships
                .types
                .retain(|kind| *kind != RelationshipType::Conductor);
        });
        let plan = plan_credits(&no_conductor, &release, 0, &ready).expect("planned");
        assert_eq!(value(&plan, "conductor"), old("conductor"));
        assert_eq!(value(&plan, "composer"), owned(&["Ludwig van Beethoven"]));
        let switched_off = credit_profile(true, |relationships| relationships.enabled = false);
        let plan = plan_credits(&switched_off, &release, 0, &ready).expect("planned");
        assert_eq!(value(&plan, "composer"), old("composer"));
        assert_eq!(
            value(&plan, "musicbrainz_work_id"),
            owned(&["d6843235-961a-37ab-85a4-a0e7e027f752"])
        );

        // Not fetched: left alone with one warning, or an automatic run
        // refuses the file.
        let (bare, _) = classical();
        let unavailable = AlbumExtras {
            credits: Credits::Unavailable,
            ..AlbumExtras::default()
        };
        let plan = plan_credits(&pinned, &bare, 0, &unavailable).expect("planned");
        assert_eq!(value(&plan, "composer"), old("composer"));
        assert_eq!(plan.warnings.len(), 1, "{:?}", plan.warnings);
        // A plan that did not ask MusicBrainz leaves the credits alone the
        // same way, without saying it could not read them.
        let unasked = AlbumExtras {
            credits: Credits::Unavailable,
            unasked: LiveSources::of([Source::Musicbrainz]),
            ..AlbumExtras::default()
        };
        let plan = plan_credits(&pinned, &bare, 0, &unasked).expect("planned");
        assert_eq!(value(&plan, "composer"), old("composer"));
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
        let automatic = AlbumExtras {
            credits: Credits::Unavailable,
            automatic: true,
            ..AlbumExtras::default()
        };
        let reason = plan_credits(&pinned, &bare, 0, &automatic)
            .err()
            .expect("an automatic run refuses the file");
        assert_eq!(reason.code, "METADATA_UNAVAILABLE");

        // A track the answer left out, or one fetched for another
        // recording, keeps its credits.
        let mut partial = relations.clone();
        partial.tracks.remove(&release.tracks[1].id);
        if let Some(entry) = partial.tracks.get_mut(&release.tracks[2].id) {
            entry.recording_id = "another-recording".to_owned();
        }
        let (mut grafted, _) = classical();
        grafted.graft_relations(&partial);
        // Asking again would give the same answer, so an automatic run
        // writes the rest with a warning instead of waiting for ever.
        let fetched_automatic = AlbumExtras {
            credits: Credits::Ready,
            automatic: true,
            ..AlbumExtras::default()
        };
        for index in [1, 2] {
            let plan = plan_credits(&pinned, &grafted, index, &ready).expect("planned");
            assert_eq!(value(&plan, "composer"), old("composer"), "track {index}");
            let plan = plan_credits(&pinned, &grafted, index, &fetched_automatic)
                .expect("an automatic run is not blocked");
            assert_eq!(value(&plan, "composer"), old("composer"), "track {index}");
            assert_eq!(
                plan.warnings,
                vec![
                    "MusicBrainz now lists this track differently; its credits and work are \
                     left as they are until it is identified again."
                        .to_owned()
                ],
                "track {index}"
            );
        }
        release.recording_relations = grafted.recording_relations.clone();
        if let Some(stored) = release.recording_relations.as_mut() {
            stored.tracks.insert(
                release.tracks[2].id.clone(),
                RecordingRelations {
                    recording_id: "another-recording".to_owned(),
                    ..RecordingRelations::default()
                },
            );
        }
        let plan = plan_credits(&pinned, &release, 2, &ready).expect("planned");
        assert_eq!(value(&plan, "composer"), old("composer"));
    }

    /// Picard 2.13.3's other relationship types (`_ARTIST_REL_TYPES`), on
    /// the recorded answers and on recorded relationships retyped to the
    /// types they lack. With "Other roles" off, every track plans what the
    /// main roles alone gave. With it on, engineer, mixer, DJ-mixer,
    /// writer and director are written, and a folded type only under a
    /// main role that is ticked too. Credits stored before these roles
    /// were fetched leave the five as the file has them.
    #[test]
    fn other_roles_follow_picard() {
        use droppedneedle_kernel::runtime_config::sections::RelationshipCreditSettings;
        /// The types parsed before "Other roles".
        const MAIN_TYPES: [&str; 9] = [
            "arranger",
            "composer",
            "conductor",
            "instrument",
            "performer",
            "vocal",
            "lyricist",
            "producer",
            "remixer",
        ];
        fn without(kind: RelationshipType) -> impl Fn(&mut RelationshipCreditSettings) {
            move |relationships| relationships.types.retain(|held| *held != kind)
        }
        let main_only = |relations: &ReleaseRelations| {
            let mut kept = relations.clone();
            for track in kept.tracks.values_mut() {
                track
                    .credits
                    .retain(|credit| MAIN_TYPES.contains(&credit.relation_type.as_str()));
            }
            kept
        };
        let ready = AlbumExtras {
            credits: Credits::Ready,
            ..AlbumExtras::default()
        };
        let desired = |pinned: &PinnedProfile, release: &Release, index: usize| {
            plan_credits(pinned, release, index, &ready)
                .expect("planned")
                .desired
        };
        let get = |desired: &BTreeMap<String, Vec<String>>, name: &str| {
            desired.get(name).cloned().unwrap_or_default()
        };
        let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        let none = Vec::<String>::new();
        let old = |name: &str| vec![format!("Old {name}")];
        let grafted = |(mut release, relations): (Release, ReleaseRelations)| {
            release.graft_relations(&relations);
            (release, relations)
        };

        let classical = "release_relations_classical.json";
        let pop = "release_relations_pop.json";
        let (karajan, gould, berlin, beethoven) = (
            "Herbert von Karajan",
            "Glenn Gould",
            "Berliner Philharmoniker",
            "Ludwig van Beethoven",
        );
        let engineer_mix_librettist = [
            (karajan, "conductor", "engineer"),
            (gould, "instrument", "mix-DJ"),
            (berlin, "performing orchestra", "mix"),
            (beethoven, "composer", "librettist"),
        ];
        let dj_director_folded = [
            (karajan, "conductor", "mix-DJ"),
            (berlin, "performing orchestra", "audio director"),
            (gould, "instrument", "orchestrator"),
            (beethoven, "composer", "chorus master"),
        ];
        let unmapped = [
            (karajan, "conductor", "mastering"),
            (berlin, "performing orchestra", "recording"),
        ];
        let variants: [(&str, &Retype); 5] = [
            (classical, &[]),
            (pop, &[]),
            (classical, &engineer_mix_librettist),
            (classical, &dj_director_folded),
            (classical, &unmapped),
        ];

        // Other off: exactly what the main roles alone plan, every track.
        let off = credit_profile(true, without(RelationshipType::Other));
        for (fixture, retype) in variants {
            let (release, relations) = grafted(recorded(fixture, retype));
            let mut today = release.clone();
            today.graft_relations(&main_only(&relations));
            for index in 0..release.tracks.len() {
                assert_eq!(
                    desired(&off, &release, index),
                    desired(&off, &today, index),
                    "{fixture} {retype:?} track {index}"
                );
            }
        }

        let on = credit_profile(true, |_| {});
        let (release, _) = grafted(recorded(classical, &[]));
        assert_eq!(
            get(&desired(&on, &release, 0), "performer"),
            owned(&["Glenn Gould (piano)", "Berliner Philharmoniker (orchestra)"])
        );
        let no_performer = credit_profile(true, without(RelationshipType::Performer));
        assert_eq!(
            get(&desired(&no_performer, &release, 0), "performer"),
            old("performer")
        );
        let (release, _) = grafted(recorded(pop, &[]));
        let bad_romance = release
            .tracks
            .iter()
            .position(|track| track.id == "9ab08ef5-1ed9-3175-bcf4-aa232008a5f2")
            .expect("Bad Romance");
        assert_eq!(
            get(&desired(&on, &release, bad_romance), "writer"),
            owned(&["Stefani Germanotta", "Nadir Khayat"])
        );

        let (release, _) = grafted(recorded(classical, &engineer_mix_librettist));
        let planned = desired(&on, &release, 0);
        assert_eq!(get(&planned, "engineer"), owned(&[karajan]));
        assert_eq!(get(&planned, "mixer"), owned(&[berlin]));
        assert_eq!(get(&planned, "dj_mixer"), none, "a DJ-mix with attributes");
        assert_eq!(get(&planned, "lyricist"), owned(&[beethoven]));
        let no_lyricist = credit_profile(true, without(RelationshipType::Lyricist));
        assert_eq!(
            get(&desired(&no_lyricist, &release, 0), "lyricist"),
            old("lyricist")
        );

        let (release, _) = grafted(recorded(classical, &dj_director_folded));
        let planned = desired(&on, &release, 0);
        assert_eq!(get(&planned, "dj_mixer"), owned(&[karajan]));
        assert_eq!(get(&planned, "director"), owned(&[berlin]));
        assert_eq!(get(&planned, "arranger"), owned(&[gould]));
        assert_eq!(
            get(&planned, "performer"),
            owned(&["Ludwig van Beethoven (chorus master)"])
        );
        let no_arranger = credit_profile(true, without(RelationshipType::Arranger));
        assert_eq!(
            get(&desired(&no_arranger, &release, 0), "arranger"),
            old("arranger")
        );

        let (release, _) = grafted(recorded(classical, &unmapped));
        let planned = desired(&on, &release, 0);
        for name in [
            "engineer",
            "mixer",
            "dj_mixer",
            "writer",
            "director",
            "conductor",
        ] {
            assert_eq!(get(&planned, name), none, "{name}");
        }
        assert_eq!(get(&planned, "performer"), owned(&["Glenn Gould (piano)"]));

        // Credits stored before these roles were fetched (a failed
        // refetch): the five keep the file's values, clear or not.
        let (mut release, relations) = recorded(classical, &engineer_mix_librettist);
        let mut stored = main_only(&relations);
        stored.version = 1;
        release.graft_relations(&stored);
        let planned = desired(&on, &release, 0);
        for name in ["engineer", "mixer", "dj_mixer", "writer", "director"] {
            assert_eq!(get(&planned, name), old(name), "{name}");
        }
        assert_eq!(get(&planned, "performer"), none);
    }

    /// Multi-valued credits on a pure ID3v2.3 file plan unjoined values and
    /// upgrade the file to ID3v2.4 on Pass 0; once on ID3v2.4, Pass 1 emits
    /// zero mutations while single-valued names with slashes ("AC/DC") stay whole.
    #[test]
    fn id3v23_joined_credits_are_stable_under_merge() {
        let (mut release, _) = classical();
        let track = release.tracks[0].clone();
        release.recording_relations = Some(ReleaseRelations {
            fetched_at_ms: 1,
            version: 1,
            tracks: [(
                track.id.clone(),
                RecordingRelations {
                    recording_id: track.recording_id.clone(),
                    credits: vec![
                        credit("composer", "composer", "Lady Gaga", &[]),
                        credit("composer", "composer", "RedOne", &[]),
                        credit("producer", "producer", "AC/DC", &[]),
                    ],
                    ..RecordingRelations::default()
                },
            )]
            .into_iter()
            .collect(),
        });
        let mut settings = settings::initial_settings();
        for profile in &mut settings.profiles {
            profile.genres.enabled = false;
            for field in &mut profile.metadata.fields {
                if matches!(field.field.as_str(), "composer" | "producer") {
                    field.mode = FieldMode::Merge;
                }
            }
        }
        let pinned = pin(&settings, settings::TAG_FILES_ONLY_PROFILE_ID, None).expect("pinned");
        let ready = AlbumExtras {
            credits: Credits::Ready,
            ..AlbumExtras::default()
        };
        let mut doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {"producer": ["AC/DC"]},
            "custom": {}
        }))
        .expect("document");
        for pass in 0..2 {
            let plan = plan_tags(
                &pinned,
                &CompiledScripts::new(&pinned),
                &FileInput {
                    release: &release,
                    track: &release.tracks[0],
                    doc: &doc,
                    format: "mp3",
                    id3v23: pass == 0,
                    writable: true,
                    overrides: &Overrides::default(),
                    extras: &ready,
                    track_id: "track",
                    lyrics: &LyricsAnswer::Off,
                },
            )
            .expect("planned");
            assert_eq!(
                plan.desired["composer"],
                vec!["Lady Gaga", "RedOne"],
                "pass {pass}"
            );
            assert_eq!(plan.desired["producer"], vec!["AC/DC"], "pass {pass}");
            let credits_changed = plan.updates.targets().any(|target| {
                matches!(
                    target,
                    TagTarget::Field(TagField::Composer | TagField::Producer)
                )
            });
            assert_eq!(
                credits_changed,
                pass == 0,
                "pass {pass}: {:?}",
                plan.updates
            );
            // Pass 0 upgraded the file to ID3v2.4, so its separate values land verbatim.
            doc.managed = TagUpdates::from_fields(plan.desired.clone()).expect("fields");
        }
    }

    /// A pure ID3v2.3 file with `TORY = "1992"` and a 3-album-artist release
    /// plans both the 3 separate `album_artists` and the full `original_date`
    /// (`1992-11-25`) in Pass 1 because the multi-valued write upgrades it to
    /// ID3v2.4; Pass 2 (now ID3v2.4) emits zero mutations.
    #[test]
    fn id3v23_multi_artist_plan_upgrades_in_one_pass_with_full_dates() {
        use crate::matching::model::CreditedArtist;

        let (mut release, _) = classical();
        release.original_date = Some("1992-11-25".to_owned());
        release.date = Some("1992-11".to_owned());
        release.artists = vec![
            CreditedArtist {
                id: "10000000-0000-4000-8000-000000000001".to_owned(),
                name: "Alan Menken".to_owned(),
                sort_name: Some("Menken, Alan".to_owned()),
                join: ", ".to_owned(),
                disambiguation: None,
            },
            CreditedArtist {
                id: "10000000-0000-4000-8000-000000000002".to_owned(),
                name: "Howard Ashman".to_owned(),
                sort_name: Some("Ashman, Howard".to_owned()),
                join: " & ".to_owned(),
                disambiguation: None,
            },
            CreditedArtist {
                id: "10000000-0000-4000-8000-000000000003".to_owned(),
                name: "Tim Rice".to_owned(),
                sort_name: Some("Rice, Tim".to_owned()),
                join: String::new(),
                disambiguation: None,
            },
        ];
        let mut settings = settings::initial_settings();
        for profile in &mut settings.profiles {
            profile.genres.enabled = false;
        }
        let pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let scripts = CompiledScripts::new(&pinned);
        let mut doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {
                "original_date": ["1992"],
                "date": ["1992"]
            },
            "custom": {}
        }))
        .expect("document");

        let pass1 = plan_tags(
            &pinned,
            &scripts,
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc: &doc,
                format: "mp3",
                id3v23: true,
                writable: true,
                overrides: &Overrides::default(),
                extras: &AlbumExtras::default(),
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("pass 1 planned");
        assert_eq!(
            pass1.updates.field(TagField::AlbumArtists),
            Some(&vec![
                "Alan Menken".to_owned(),
                "Howard Ashman".to_owned(),
                "Tim Rice".to_owned(),
            ])
        );
        assert_eq!(
            pass1.updates.field(TagField::OriginalDate),
            Some(&vec!["1992-11-25".to_owned()]),
            "upgrading to v2.4 writes full TDOR in pass 1"
        );
        assert_eq!(
            pass1.updates.field(TagField::Date),
            Some(&vec!["1992-11".to_owned()]),
            "upgrading to v2.4 writes full TDRC in pass 1"
        );

        // Pass 2 runs on the now-ID3v2.4 file and finds nothing left to change.
        doc.managed = TagUpdates::from_fields(pass1.desired).expect("fields");
        let pass2 = plan_tags(
            &pinned,
            &scripts,
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc: &doc,
                format: "mp3",
                id3v23: false,
                writable: true,
                overrides: &Overrides::default(),
                extras: &AlbumExtras::default(),
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("pass 2 planned");
        assert!(
            pass2.mutations.is_empty(),
            "pass 2 must have zero churn: {:?}",
            pass2.mutations
        );
        assert!(pass2.updates.is_empty());
    }

    /// A pure ID3v2.3 file already holding slash-joined `ALBUMARTISTS` and
    /// `Composer` heals to separate lists under both `Replace` and `Merge`
    /// without duplicating the joined string, while `"AC/DC"` stays whole.
    #[test]
    fn id3v23_already_slashed_album_heals_under_merge_and_replace() {
        use crate::matching::model::CreditedArtist;

        let (mut release, _) = classical();
        let track = release.tracks[0].clone();
        release.artists = vec![
            CreditedArtist {
                id: "10000000-0000-4000-8000-000000000001".to_owned(),
                name: "Alan Menken".to_owned(),
                sort_name: None,
                join: ", ".to_owned(),
                disambiguation: None,
            },
            CreditedArtist {
                id: "10000000-0000-4000-8000-000000000002".to_owned(),
                name: "Howard Ashman".to_owned(),
                sort_name: None,
                join: " & ".to_owned(),
                disambiguation: None,
            },
            CreditedArtist {
                id: "10000000-0000-4000-8000-000000000003".to_owned(),
                name: "Tim Rice".to_owned(),
                sort_name: None,
                join: String::new(),
                disambiguation: None,
            },
        ];
        release.recording_relations = Some(ReleaseRelations {
            fetched_at_ms: 1,
            version: 1,
            tracks: [(
                track.id.clone(),
                RecordingRelations {
                    recording_id: track.recording_id.clone(),
                    credits: vec![
                        credit("composer", "composer", "Lady Gaga", &[]),
                        credit("composer", "composer", "RedOne", &[]),
                        credit("producer", "producer", "AC/DC", &[]),
                    ],
                    ..RecordingRelations::default()
                },
            )]
            .into_iter()
            .collect(),
        });
        let ready = AlbumExtras {
            credits: Credits::Ready,
            ..AlbumExtras::default()
        };
        let doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {
                "album_artists": ["Alan Menken/Howard Ashman/Tim Rice"],
                "composer": ["Lady Gaga/RedOne"],
                "producer": ["AC/DC"]
            },
            "custom": {}
        }))
        .expect("document");

        for mode in [FieldMode::Replace, FieldMode::Merge] {
            let mut settings = settings::initial_settings();
            for profile in &mut settings.profiles {
                profile.genres.enabled = false;
                for field in &mut profile.metadata.fields {
                    if matches!(
                        field.field.as_str(),
                        "album_artists" | "composer" | "producer"
                    ) {
                        field.mode = mode;
                    }
                }
            }
            let pinned = pin(&settings, settings::TAG_FILES_ONLY_PROFILE_ID, None).expect("pinned");
            let plan = plan_tags(
                &pinned,
                &CompiledScripts::new(&pinned),
                &FileInput {
                    release: &release,
                    track: &release.tracks[0],
                    doc: &doc,
                    format: "mp3",
                    id3v23: true,
                    writable: true,
                    overrides: &Overrides::default(),
                    extras: &ready,
                    track_id: "track",
                    lyrics: &LyricsAnswer::Off,
                },
            )
            .expect("planned");
            assert_eq!(
                plan.updates.field(TagField::AlbumArtists),
                Some(&vec![
                    "Alan Menken".to_owned(),
                    "Howard Ashman".to_owned(),
                    "Tim Rice".to_owned(),
                ]),
                "{mode:?}"
            );
            assert_eq!(
                plan.updates.field(TagField::Composer),
                Some(&vec!["Lady Gaga".to_owned(), "RedOne".to_owned()]),
                "{mode:?}"
            );
            assert_eq!(plan.desired["producer"], vec!["AC/DC"], "{mode:?}");
            assert!(
                plan.updates.field(TagField::Producer).is_none(),
                "{mode:?}: AC/DC stays untouched"
            );
        }
    }

    /// A tagging script or override producing an unaccepted multi-valued field
    /// on pure ID3v2.3 must not trigger `upgrades_to_v24`, so narrowed `TORY`
    /// stays in `already_held_v23` with no preview/apply loop.
    #[test]
    fn id3v23_rejected_multi_value_script_does_not_loop_dates() {
        let (mut release, _) = classical();
        release.original_date = Some("2015-01-12".to_owned());
        release.date = Some("2016-03".to_owned());
        let mut settings = settings::initial_settings();
        for profile in &mut settings.profiles {
            profile.genres.enabled = false;
        }
        let mut pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let base_doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {
                "original_date": ["2015"],
                "date": ["2016"]
            },
            "custom": {}
        }))
        .expect("document");

        // Case 1: tagging script appends a second value onto `compilation`
        // (single-valued Flag) while `TORY = 2015` and `TYER = 2016` already match.
        pinned.tagging_scripts = vec![TaggingScript {
            id: "script-1".to_owned(),
            name: "Bad Flag".to_owned(),
            source: "set compilation = \"1\"\nappend compilation = \"0\"".to_owned(),
            revision: "1".to_owned(),
            ..TaggingScript::default()
        }];
        let plan_script = plan_tags(
            &pinned,
            &CompiledScripts::new(&pinned),
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc: &base_doc,
                format: "mp3",
                id3v23: true,
                writable: true,
                overrides: &Overrides::default(),
                extras: &AlbumExtras::default(),
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("script plan");
        assert!(
            plan_script.updates.field(TagField::Compilation).is_none(),
            "rejected multi-value flag must not enter updates"
        );
        assert!(
            plan_script.updates.field(TagField::OriginalDate).is_none(),
            "TORY must stay held when no accepted multi-value edit upgrades to v2.4: {:?}",
            plan_script.updates
        );
        assert!(
            plan_script.updates.field(TagField::Date).is_none(),
            "TYER must stay held when no accepted multi-value edit upgrades to v2.4: {:?}",
            plan_script.updates
        );

        // Case 2: tagging script appends a second value onto `original_date`.
        pinned.tagging_scripts = vec![TaggingScript {
            id: "script-2".to_owned(),
            name: "Bad OriginalDate".to_owned(),
            source: "append original_date = \"2016-01-01\"".to_owned(),
            revision: "2".to_owned(),
            ..TaggingScript::default()
        }];
        let plan_date = plan_tags(
            &pinned,
            &CompiledScripts::new(&pinned),
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc: &base_doc,
                format: "mp3",
                id3v23: true,
                writable: true,
                overrides: &Overrides::default(),
                extras: &AlbumExtras::default(),
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("date script plan");
        assert!(plan_date.updates.field(TagField::OriginalDate).is_none());
        assert!(plan_date.updates.field(TagField::Date).is_none());

        // Case 3: override supplies `artists = ["A", ""]` (rejected by `save::accepts`).
        pinned.tagging_scripts.clear();
        let overrides = Overrides {
            revision: 1,
            fields: vec![(
                TagField::Artists,
                "replace".to_owned(),
                vec!["A".to_owned(), String::new()],
            )],
        };
        let plan_empty = plan_tags(
            &pinned,
            &CompiledScripts::new(&pinned),
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc: &base_doc,
                format: "mp3",
                id3v23: true,
                writable: true,
                overrides: &overrides,
                extras: &AlbumExtras::default(),
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("empty-artist plan");
        assert!(plan_empty.updates.field(TagField::Artists).is_none());
        assert!(plan_empty.updates.field(TagField::OriginalDate).is_none());
        assert!(plan_empty.updates.field(TagField::Date).is_none());
    }

    /// ID3v2.3 keeps only the year of the original date (`TORY`), and
    /// only the year of a date with a month but no day (`TYER`). Once the
    /// file holds that form, a second plan finds nothing to change, and
    /// the file is named from the full dates, as a FLAC sibling is.
    #[test]
    fn id3v23_original_date_is_planned_as_its_year() {
        let (mut release, _) = classical();
        release.original_date = Some("2015-01-12".to_owned());
        release.date = Some("2016-03".to_owned());
        let settings = settings::initial_settings();
        let pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let empty: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {},
            "custom": {}
        }))
        .expect("document");
        let plan = |doc: &TagDocument, format: &str, id3v23: bool| {
            plan_tags(
                &pinned,
                &CompiledScripts::new(&pinned),
                &FileInput {
                    release: &release,
                    track: &release.tracks[0],
                    doc,
                    format,
                    id3v23,
                    writable: true,
                    overrides: &Overrides::default(),
                    extras: &AlbumExtras::default(),
                    track_id: "track",
                    lyrics: &LyricsAnswer::Off,
                },
            )
            .expect("planned")
        };
        let mut doc = empty.clone();
        for pass in 0..2 {
            let planned = plan(&doc, "mp3", true);
            for field in [TagField::OriginalDate, TagField::Date] {
                assert_eq!(
                    planned.updates.field(field).is_some(),
                    pass == 0,
                    "pass {pass}: {:?}",
                    planned.updates
                );
            }
            let held = planned.desired.iter().map(|(name, values)| {
                let field = TagField::from_name(name).expect("field");
                (name.clone(), save::as_v23_holds(field, values))
            });
            doc.managed = TagUpdates::from_fields(held).expect("fields");
        }
        assert_eq!(
            doc.managed.field(TagField::OriginalDate),
            Some(&vec!["2015".to_owned()])
        );
        assert_eq!(
            doc.managed.field(TagField::Date),
            Some(&vec!["2016".to_owned()])
        );
        let name = |fields: &BTreeMap<String, Vec<String>>| {
            script::render_path(
                "{original_date}/{date}",
                &naming_variables(fields, &naming_facts("")),
                &PathCompatibilitySettings::default(),
                "/m",
            )
            .expect("renders")
        };
        let flac = plan(&empty, "flac", false);
        assert_eq!(
            name(&plan(&empty, "mp3", true).desired),
            name(&flac.desired)
        );
        assert_eq!(name(&flac.desired), "2015-01-12/2016-03");
    }

    /// Picard's performer wording and the work rules, case by case.
    #[test]
    fn performers_and_works_read_as_picard_writes_them() {
        let (mut release, _) = classical();
        let track = release.tracks[0].clone();
        let entry = RecordingRelations {
            recording_id: track.recording_id.clone(),
            credits: vec![
                credit("performer", "instrument", "A", &["drums (drum set)"]),
                credit("performer", "instrument", "B", &["additional", "guitar"]),
                credit(
                    "performer",
                    "instrument",
                    "C",
                    &["guest", "solo", "violin", "viola"],
                ),
                credit("performer", "vocal", "D", &[]),
                credit("performer", "vocal", "E", &["guest"]),
                credit("performer", "performer", "F", &[]),
                credit("performer", "instrument", "A", &["piano"]),
                credit("performer", "instrument", "A", &["drums (drum set)"]),
                credit("composer", "composer", "G", &[]),
                credit("composer", "composer", "G", &["additional"]),
            ],
            works: vec![
                WorkCredit {
                    id: "work-1".to_owned(),
                    title: Some("Part One".to_owned()),
                },
                WorkCredit {
                    id: "work-2".to_owned(),
                    title: Some("Part Two".to_owned()),
                },
            ],
        };
        release.recording_relations = Some(ReleaseRelations {
            fetched_at_ms: 1,
            version: 1,
            tracks: [(track.id.clone(), entry)].into_iter().collect(),
        });
        let ready = AlbumExtras {
            credits: Credits::Ready,
            ..AlbumExtras::default()
        };
        let plan =
            plan_credits(&credit_profile(true, |_| {}), &release, 0, &ready).expect("planned");
        assert_eq!(
            plan.desired["performer"],
            vec![
                "A (drums (drum set))",
                "B (additional guitar)",
                "C (guest solo violin and viola)",
                "D (vocals)",
                "E (guest vocals)",
                "F",
                "A (piano)",
            ]
        );
        assert_eq!(plan.desired["composer"], vec!["G"]);
        // A medley's title would be wrong: the file keeps its own.
        assert_eq!(plan.desired["work"], vec!["Old work"]);
        assert_eq!(
            plan.desired["musicbrainz_work_id"],
            vec!["work-1", "work-2"]
        );
    }

    /// An artist credited under another name is written under their
    /// MusicBrainz name; the credited name stands in only when the
    /// artist has none.
    #[test]
    fn a_credit_uses_the_artists_own_name() {
        let mut probe: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/musicbrainz/release_relations_classical.json"
        ))
        .expect("probe parses");
        let relations = probe["media"][0]["tracks"][0]["recording"]["relations"]
            .as_array_mut()
            .expect("relations");
        let piano = relations
            .iter_mut()
            .find(|relation| relation["type"] == "instrument")
            .expect("the piano credit");
        piano["target-credit"] = "G. Gould".into();
        let conductor = relations
            .iter_mut()
            .find(|relation| relation["type"] == "conductor")
            .expect("the conductor credit");
        conductor["target-credit"] = "H. v. Karajan".into();
        conductor["artist"]["name"] = "".into();
        let wire: droppedneedle_providers::musicbrainz::MbRelease =
            serde_json::from_value(probe).expect("probe decodes");
        let relations = crate::identify::sources::relations_from_wire(&wire, 1);
        let first = &relations.tracks[&wire.media[0].tracks[0].id];
        let name = |kind: &str| {
            first
                .credits
                .iter()
                .find(|credit| credit.relation_type == kind)
                .map(|credit| credit.name.clone())
        };
        assert_eq!(name("instrument").as_deref(), Some("Glenn Gould"));
        assert_eq!(name("conductor").as_deref(), Some("H. v. Karajan"));
    }

    /// MusicBrainz or translated artist names are written only from a
    /// fetched names part. Not fetched leaves the six artist fields as
    /// the file has them, even on replace with clear, and an automatic
    /// run waits; an artist MusicBrainz no longer lists on the release
    /// keeps them too, with a warning, and never blocks. A profile at the
    /// defaults writes the credited names and needs no names part.
    #[test]
    fn artist_names_need_their_lookup() {
        use droppedneedle_kernel::runtime_config::sections::ArtistStandardization;
        let mut probe: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/musicbrainz/release_names_sakamoto.json"
        ))
        .expect("probe parses");
        probe["release-group"] = serde_json::json!({"id": "22222222-2222-4222-8222-222222222222"});
        let wire: droppedneedle_providers::musicbrainz::MbRelease =
            serde_json::from_value(probe).expect("probe decodes");
        let names = crate::identify::sources::names_from_wire(&wire, 1);
        let bare = crate::identify::sources::release_from_wire(wire, Vec::new()).expect("release");
        let mut named = bare.clone();
        named.graft_names(&names);

        let profile = |standardization: ArtistStandardization| {
            let mut settings = settings::initial_settings();
            for profile in &mut settings.profiles {
                for field in &mut profile.metadata.fields {
                    if super::super::enrich::ARTIST_FIELDS.contains(&field.field.as_str()) {
                        field.mode = FieldMode::Replace;
                        field.clear_when_canonical_missing = true;
                    }
                }
                profile.metadata.artist_credits.standardization = standardization;
                profile.genres.enabled = false;
            }
            pin(&settings, settings::TAG_FILES_ONLY_PROFILE_ID, None).expect("pinned")
        };
        let canonical = profile(ArtistStandardization::Canonical);
        let doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {
                "artist": ["Old"], "artists": ["Old"], "artist_sort": ["Old"],
                "album_artist": ["Old"], "album_artists": ["Old"],
                "album_artist_sort": ["Old"], "title": ["Old"],
            },
            "custom": {},
        }))
        .expect("document");
        let plan = |pinned: &PinnedProfile,
                    release: &Release,
                    names: Credits,
                    automatic: bool,
                    unasked: bool| {
            let extras = AlbumExtras {
                names,
                automatic,
                unasked: if unasked {
                    LiveSources::of([Source::Musicbrainz])
                } else {
                    LiveSources::default()
                },
                ..AlbumExtras::default()
            };
            plan_tags(
                pinned,
                &CompiledScripts::new(pinned),
                &FileInput {
                    release,
                    track: &release.tracks[0],
                    doc: &doc,
                    format: "flac",
                    id3v23: false,
                    writable: true,
                    overrides: &Overrides::default(),
                    extras: &extras,
                    track_id: "track",
                    lyrics: &LyricsAnswer::Off,
                },
            )
        };
        let value =
            |plan: &TagPlan, name: &str| plan.desired.get(name).cloned().unwrap_or_default();
        let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        let artist_fields = |plan: &TagPlan| {
            super::super::enrich::ARTIST_FIELDS
                .iter()
                .map(|name| value(plan, name))
                .collect::<Vec<_>>()
        };
        let kept = vec![owned(&["Old"]); 6];

        // Not fetched: the artist fields stay; the title is still written.
        let missing = plan(&canonical, &bare, Credits::Unavailable, false, false).expect("planned");
        assert_eq!(artist_fields(&missing), kept);
        assert_eq!(value(&missing, "title"), owned(&["andata"]));
        assert_eq!(
            missing.warnings,
            vec![
                "MusicBrainz artist names could not be read, so the file keeps its artist tags."
                    .to_owned()
            ]
        );
        // A plan that did not ask MusicBrainz keeps the same tags and says nothing.
        let unasked = plan(&canonical, &bare, Credits::Unavailable, false, true).expect("planned");
        assert_eq!(artist_fields(&unasked), kept);
        assert!(unasked.warnings.is_empty(), "{:?}", unasked.warnings);
        let reason = plan(&canonical, &bare, Credits::Unavailable, true, false)
            .err()
            .expect("an automatic run waits");
        assert_eq!(reason.code, "METADATA_UNAVAILABLE");

        // Fetched: the MusicBrainz names are written.
        let written = plan(&canonical, &named, Credits::Ready, true, false).expect("planned");
        assert_eq!(value(&written, "artist"), owned(&["坂本龍一"]));
        assert_eq!(
            value(&written, "artist_sort"),
            owned(&["Sakamoto, Ryūichi"])
        );
        assert_eq!(
            value(&written, "album_artist"),
            owned(&["坂本龍一 + 高谷史郎"])
        );
        assert_eq!(
            value(&written, "album_artists"),
            owned(&["坂本龍一", "高谷史郎"])
        );
        assert!(written.warnings.is_empty(), "{:?}", written.warnings);

        // MusicBrainz no longer lists Takatani: the album artist fields
        // stay, the track's are written, and an automatic run goes on.
        let mut moved = named.clone();
        if let Some(names) = moved.artist_names.as_mut() {
            names.artists.remove("7493b80f-de18-4f9c-a7bd-08d1ea5adcff");
        }
        let changed = plan(&canonical, &moved, Credits::Ready, true, false).expect("not blocked");
        assert_eq!(value(&changed, "artist"), owned(&["坂本龍一"]));
        assert_eq!(value(&changed, "album_artist"), owned(&["Old"]));
        assert_eq!(
            changed.warnings,
            vec![
                "MusicBrainz now credits this release differently; its artist tags are left as \
                 they are until it is identified again."
                    .to_owned()
            ]
        );

        // The defaults: credited names, no names part needed.
        let credited = profile(ArtistStandardization::Credited);
        let default = plan(&credited, &bare, Credits::NotAsked, true, false).expect("planned");
        assert_eq!(value(&default, "artist"), owned(&["Ryuichi Sakamoto"]));
        assert_eq!(
            value(&default, "album_artist_sort"),
            owned(&["Sakamoto, Ryūichi + Takatani, Shiro"])
        );
        assert_eq!(
            default.desired,
            plan(&credited, &named, Credits::NotAsked, true, false)
                .expect("planned")
                .desired
        );
    }

    #[test]
    fn field_modes_follow_v2() {
        let canonical = vec!["New".to_owned()];
        let old = vec!["Old".to_owned()];
        assert_eq!(
            mode_value(FieldMode::Replace, false, &old, Some(&canonical)),
            Some(canonical.clone())
        );
        assert_eq!(
            mode_value(FieldMode::FillMissing, false, &old, Some(&canonical)),
            None
        );
        assert_eq!(
            mode_value(FieldMode::Merge, false, &old, Some(&canonical)),
            Some(vec!["Old".to_owned(), "New".to_owned()])
        );
        assert_eq!(
            mode_value(FieldMode::Replace, true, &old, None),
            Some(Vec::new())
        );
        assert_eq!(
            mode_value(FieldMode::Preserve, true, &old, Some(&canonical)),
            None
        );
        assert_eq!(initial("The Cure"), "C");
        assert_eq!(initial("2Pac"), "#");
    }

    /// `{primary_album_artist}` is the release's first credited artist,
    /// for an ID3v2.3 file as for a FLAC, and with no such artist it reads
    /// as the album artist. A profile that writes no artist names names it
    /// as credited, needing no lookup.
    #[test]
    fn primary_album_artist_names_an_mp3_as_its_flac_sibling() {
        use crate::matching::model::CreditedArtist;

        let (mut release, _) = classical();
        let artist = |id: &str, name: &str, join: &str| CreditedArtist {
            id: id.to_owned(),
            name: name.to_owned(),
            sort_name: None,
            join: join.to_owned(),
            disambiguation: None,
        };
        release.artists = vec![
            artist(
                "d6d4e2fb-1c03-4ec7-a5c6-8dbc4f9a6b4e",
                "A Day to Remember",
                " & ",
            ),
            artist("5b11f4ce-a62d-471e-81fc-a69a8278c7da", "Someone", ""),
        ];
        let settings = settings::initial_settings();
        let pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let empty: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {},
            "custom": {}
        }))
        .expect("document");
        let render = |source: &str, format: &str, id3v23: bool, primary: &str| {
            let planned = plan_tags(
                &pinned,
                &CompiledScripts::new(&pinned),
                &FileInput {
                    release: &release,
                    track: &release.tracks[0],
                    doc: &empty,
                    format,
                    id3v23,
                    writable: true,
                    overrides: &Overrides::default(),
                    extras: &AlbumExtras::default(),
                    track_id: "track",
                    lyrics: &LyricsAnswer::Off,
                },
            )
            .expect("planned");
            script::render_path(
                source,
                &naming_variables(&planned.desired, &naming_facts(primary)),
                &PathCompatibilitySettings::default(),
                "/m",
            )
            .expect("renders")
        };
        let primary =
            primary_album_artist(&release, &main_artist_naming(&pinned.profile, &release))
                .expect("names as credited need no lookup");
        assert_eq!(primary, "A Day to Remember");
        let script = "{primary_album_artist}/{album}";
        let flac = render(script, "flac", false, &primary);
        assert_eq!(render(script, "mp3", true, &primary), flac);
        assert!(flac.starts_with("A Day to Remember/"), "{flac}");
        assert_eq!(
            render(script, "flac", false, ""),
            render("{albumartist}/{album}", "flac", false, "")
        );

        let mut translating = pinned.profile.clone();
        translating.metadata.artist_credits.translate_names = true;
        for field in &mut translating.metadata.fields {
            if super::super::enrich::ARTIST_FIELDS.contains(&field.field.as_str()) {
                field.mode = FieldMode::Preserve;
            }
        }
        release.artist_names = None;
        assert_eq!(
            primary_album_artist(&release, &main_artist_naming(&translating, &release)),
            Some("A Day to Remember".to_owned()),
            "artist names are never fetched for it"
        );
    }

    /// A release stored before its credits kept the artist's
    /// disambiguation names it from the artist names lookup, which a
    /// profile whose naming script reads it asks for.
    #[test]
    fn a_stored_release_takes_the_disambiguation_from_its_artist_names() {
        use crate::matching::model::{ArtistName, ArtistNames, CreditedArtist};
        use droppedneedle_kernel::runtime_config::sections::NamingScript;

        let script = "{albumartist} ({albumartist_disambiguation})/{title}.{ext}";
        let pinned = |source: &str| PinnedProfile {
            profile: LibraryManagementProfile::default(),
            naming_script: NamingScript {
                source: source.to_owned(),
                ..NamingScript::default()
            },
            multi_disc_naming_script: None,
            tagging_scripts: Vec::new(),
            overrides: None,
            root_profiles: BTreeMap::new(),
        };
        assert!(super::super::enrich::script_names_wanted(&pinned(script)));
        assert!(!super::super::enrich::script_names_wanted(&pinned(
            "{albumartist}/{title}.{ext}"
        )));

        let id = "4d7928cd-7ed2-4282-8c29-c0c9f966f1bd";
        let track = ReleaseTrack {
            title: "Under My Wheels".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        };
        let release = Release {
            artists: vec![CreditedArtist {
                id: id.to_owned(),
                name: "Alice Cooper".to_owned(),
                ..CreditedArtist::default()
            }],
            tracks: vec![track.clone()],
            artist_names: Some(ArtistNames {
                fetched_at_ms: 1,
                artists: [(
                    id.to_owned(),
                    ArtistName {
                        name: "Alice Cooper".to_owned(),
                        disambiguation: Some("1964-1975 American rock band".to_owned()),
                        ..ArtistName::default()
                    },
                )]
                .into(),
            }),
            ..Release::default()
        };
        let variables = crate::import::naming::variables(
            &release,
            &track,
            "flac",
            &crate::tags::read::HeaderInfo::default(),
        );
        assert_eq!(
            crate::import::naming::render(script, &variables, "/music").expect("renders"),
            "Alice Cooper (1964-1975 American rock band)/Under My Wheels.flac"
        );
    }

    /// Preserved existing genres stay untouched even on a constrained format
    /// with `write_primary_only_for_constrained_formats` enabled.
    #[test]
    fn fill_missing_leaves_constrained_format_genres_untouched() {
        use crate::matching::Genre;
        use droppedneedle_kernel::runtime_config::sections::{GenreMode, GenreSource};

        let mut stored = settings::initial_settings();
        for profile in &mut stored.profiles {
            profile.metadata.enabled = false;
            profile.genres.enabled = true;
            profile.genres.mode = GenreMode::FillMissing;
            profile.genres.sources = vec![GenreSource::Musicbrainz];
            profile.genres.write_primary_only_for_constrained_formats = true;
        }
        let pinned = pin(&stored, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {
                "genre": ["Progressive Rock", "Art Rock"],
            },
            "custom": {},
        }))
        .expect("document");
        let track = ReleaseTrack {
            title: "Track".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        };
        let release = Release {
            genres: vec![Genre {
                name: "rock".to_owned(),
                count: Some(5),
            }],
            tracks: vec![track.clone()],
            ..Release::default()
        };
        let extras = AlbumExtras::default();
        let plan = plan_tags(
            &pinned,
            &CompiledScripts::new(&pinned),
            &FileInput {
                release: &release,
                track: &track,
                doc: &doc,
                format: "m4a",
                id3v23: false,
                writable: true,
                overrides: &Overrides::default(),
                extras: &extras,
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned");

        assert_eq!(
            plan.desired.get("genre"),
            Some(&vec!["Progressive Rock".to_owned(), "Art Rock".to_owned()])
        );
        assert!(
            !plan.mutations.iter().any(|m| m.name == "genre"),
            "no genre mutation planned: {:?}",
            plan.mutations
        );
        assert!(plan.updates.is_empty());

        // A kept genre survives tagging scripts (set, append, delete) while a
        // saved tag-editor override still wins; without the keep, scripts act.
        let run_script = |keep: bool, source: &str, overrides: &Overrides| {
            let mut p = pinned.clone();
            p.profile.metadata.enabled = true;
            p.profile.genres.enabled = keep;
            p.profile.genres.mode = GenreMode::Replace;
            p.profile.metadata.preserve_fields = if keep {
                vec!["genre".to_owned()]
            } else {
                Vec::new()
            };
            p.tagging_scripts = vec![TaggingScript {
                id: "script-genre".to_owned(),
                name: "Genre Script".to_owned(),
                source: source.to_owned(),
                revision: "1".to_owned(),
                ..TaggingScript::default()
            }];
            plan_tags(
                &p,
                &CompiledScripts::new(&p),
                &FileInput {
                    release: &release,
                    track: &track,
                    doc: &doc,
                    format: "flac",
                    id3v23: false,
                    writable: true,
                    overrides,
                    extras: &extras,
                    track_id: "track",
                    lyrics: &LyricsAnswer::Off,
                },
            )
            .expect("planned")
        };
        let original = vec!["Progressive Rock".to_owned(), "Art Rock".to_owned()];
        for (source, unkept) in [
            ("set genre = \"Pop\"", Some(vec!["Pop".to_owned()])),
            (
                "append genre = \"Jazz\"",
                Some(vec![
                    "Progressive Rock".to_owned(),
                    "Art Rock".to_owned(),
                    "Jazz".to_owned(),
                ]),
            ),
            ("delete genre", None),
        ] {
            let kept = run_script(true, source, &Overrides::default());
            assert_eq!(
                kept.desired.get("genre"),
                Some(&original),
                "kept genre must survive `{source}`"
            );
            assert!(
                !kept.mutations.iter().any(|m| m.name == "genre"),
                "kept genre emits no mutation for `{source}`"
            );
            let changed = run_script(false, source, &Overrides::default());
            assert_eq!(
                changed.desired.get("genre"),
                unkept.as_ref(),
                "unkept genre must follow `{source}`"
            );
        }
        let edited = Overrides {
            fields: vec![(
                TagField::Genre,
                "replace".to_owned(),
                vec!["Ambient".to_owned()],
            )],
            revision: 1,
        };
        let overridden = run_script(true, "set genre = \"Pop\"", &edited);
        assert_eq!(
            overridden.desired.get("genre"),
            Some(&vec!["Ambient".to_owned()]),
            "saved tag-editor override must still win over keep and script"
        );

        // Custom editions always project as FillMissing: files with genres keep
        // them verbatim across Replace/Merge, aliases, casing, denylist and
        // constrained formats with nothing deferred; a genre-less file gets
        // ListenBrainz's genres when it answers.
        use crate::management::genre::{Candidate, RemoteGenres, SourceGenres};
        use droppedneedle_kernel::runtime_config::sections::{GenreAlias, GenreManagementSettings};

        let custom_release = Release {
            id: "custom:manifest-1".to_owned(),
            tracks: vec![track.clone()],
            ..Release::default()
        };
        let mut custom_pinned = pinned;
        custom_pinned.profile.genres = GenreManagementSettings {
            sources: vec![GenreSource::ExistingLocal, GenreSource::Listenbrainz],
            write_primary_only_for_constrained_formats: true,
            aliases: vec![GenreAlias {
                source: "Rock".into(),
                target: "classic rock".into(),
                targets: Vec::new(),
            }],
            preferred_casing: vec!["POP".into()],
            denylist: vec!["Jazz".into()],
            ..GenreManagementSettings::default()
        };
        let scripts = CompiledScripts::new(&custom_pinned);
        let lb_hit = SourceGenres::Answered(vec![Candidate {
            name: "shoegaze".into(),
            count: Some(5),
            curated: true,
        }]);
        let cases: [(&str, &str, &[&str]); 5] = [
            ("two genres", "flac", &["Rock", "Pop"]),
            ("single semicolon", "flac", &["Rock; Pop"]),
            ("denied genre", "flac", &["Jazz"]),
            ("m4a primary-only", "m4a", &["Ambient", "Drone"]),
            ("no genre", "flac", &[]),
        ];
        let own = |xs: &[&str]| xs.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for mode in [GenreMode::Replace, GenreMode::Merge] {
            custom_pinned.profile.genres.mode = mode;
            for answered in [true, false] {
                let lb = if answered {
                    lb_hit.clone()
                } else {
                    SourceGenres::Unanswered
                };
                let extras = AlbumExtras {
                    genres: RemoteGenres { listenbrainz: lb },
                    ..AlbumExtras::default()
                };
                for (label, format, existing) in cases {
                    let mut doc = TagDocument::empty();
                    if !existing.is_empty() {
                        doc.managed
                            .insert(TagTarget::Field(TagField::Genre), own(existing));
                    }
                    let plan = plan_tags(
                        &custom_pinned,
                        &scripts,
                        &FileInput {
                            release: &custom_release,
                            track: &track,
                            doc: &doc,
                            format,
                            id3v23: false,
                            writable: true,
                            overrides: &Overrides::default(),
                            extras: &extras,
                            track_id: "track",
                            lyrics: &LyricsAnswer::Off,
                        },
                    )
                    .expect("planned");
                    let want = match (existing.is_empty(), answered) {
                        (false, _) => own(existing),
                        (true, true) => own(&["shoegaze"]),
                        (true, false) => Vec::new(),
                    };
                    let want_deferred = if existing.is_empty() && !answered {
                        own(&["listenbrainz"])
                    } else {
                        Vec::new()
                    };
                    assert_eq!(
                        (
                            plan.desired.get("genre").cloned().unwrap_or_default(),
                            plan.mutations.iter().any(|m| m.name == "genre"),
                            plan.deferred,
                        ),
                        (want, existing.is_empty() && answered, want_deferred),
                        "{mode:?} / lb={answered} / {label}"
                    );
                }
            }
        }

        // With Write tags off a saved value still wins over a section that is
        // on, also when the file already holds the section's value.
        use crate::management::enrich::{FileExtras, LyricsFound, ReplayGainValues};
        use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;

        let mut off_pinned = custom_pinned;
        off_pinned.profile.metadata.enabled = false;
        off_pinned.profile.genres = GenreManagementSettings {
            enabled: true,
            mode: GenreMode::Replace,
            sources: vec![GenreSource::Musicbrainz],
            ..GenreManagementSettings::default()
        };
        off_pinned.profile.enrichment.lyrics.enabled = true;
        off_pinned.profile.enrichment.lyrics.write_plain = true;
        off_pinned.profile.enrichment.lyrics.preserve_existing = false;
        off_pinned.profile.enrichment.replaygain.enabled = true;
        off_pinned.profile.enrichment.replaygain.mode = ReplayGainMode::Replace;
        off_pinned.profile.enrichment.replaygain.album_aware = false;
        let off_scripts = CompiledScripts::new(&off_pinned);
        let mut rg_extras = AlbumExtras::default();
        rg_extras.files.insert(
            "track".to_owned(),
            FileExtras {
                replaygain: Some(ReplayGainValues {
                    track_gain: "-5.00 dB".to_owned(),
                    track_peak: "0.900000".to_owned(),
                    album_gain: Some("-4.00 dB".to_owned()),
                    album_peak: Some("0.950000".to_owned()),
                }),
                ..FileExtras::default()
            },
        );
        let found_lyrics = LyricsAnswer::Found(LyricsFound {
            plain: Some("Section words".to_owned()),
            synced: None,
        });
        let section_doc = |genre: &str, lyr: &str, rg: &str| {
            let mut d = TagDocument::empty();
            d.managed
                .insert(TagTarget::Field(TagField::Title), own(&["File Title"]));
            d.managed
                .insert(TagTarget::Field(TagField::Genre), own(&[genre]));
            d.managed
                .insert(TagTarget::Field(TagField::Lyrics), own(&[lyr]));
            d.managed
                .insert(TagTarget::Field(TagField::ReplayGainTrackGain), own(&[rg]));
            d.managed.insert(
                TagTarget::Field(TagField::ReplayGainAlbumGain),
                own(&["-1.00 dB"]),
            );
            d
        };
        let plan_off = |doc: &TagDocument, overrides: &Overrides| {
            plan_tags(
                &off_pinned,
                &off_scripts,
                &FileInput {
                    release: &release,
                    track: &track,
                    doc,
                    format: "flac",
                    id3v23: false,
                    writable: true,
                    overrides,
                    extras: &rg_extras,
                    track_id: "track",
                    lyrics: &found_lyrics,
                },
            )
            .expect("planned")
        };

        let baseline = plan_off(
            &section_doc("Old", "Old words", "-1.00 dB"),
            &Overrides::default(),
        );
        for (field, want) in [
            ("genre", "rock"),
            ("lyrics", "Section words"),
            ("replaygain_track_gain", "-5.00 dB"),
            ("title", "File Title"),
        ] {
            assert_eq!(
                baseline.desired.get(field),
                Some(&vec![want.to_owned()]),
                "baseline {field}"
            );
        }

        for doc in [
            section_doc("Old", "Old words", "-1.00 dB"),
            section_doc("rock", "Section words", "-5.00 dB"),
        ] {
            for (field, mode, saved, want) in [
                (TagField::Genre, "replace", "Ambient", Some("Ambient")),
                (TagField::Genre, "clear", "", None),
                (TagField::Lyrics, "replace", "My words", Some("My words")),
                (
                    TagField::ReplayGainTrackGain,
                    "replace",
                    "-7.50 dB",
                    Some("-7.50 dB"),
                ),
                // No section that is on answers for these two.
                (
                    TagField::ReplayGainAlbumGain,
                    "replace",
                    "-9.00 dB",
                    Some("-1.00 dB"),
                ),
                (
                    TagField::Title,
                    "replace",
                    "Saved Title",
                    Some("File Title"),
                ),
            ] {
                let overrides = Overrides {
                    fields: vec![(field, mode.to_owned(), own(&[saved]))],
                    revision: 1,
                };
                assert_eq!(
                    plan_off(&doc, &overrides).desired.get(field.name()),
                    want.map(|value| own(&[value])).as_ref(),
                    "{mode} {}",
                    field.name()
                );
            }
        }

        let lyrics_doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": { "lyrics": ["Kept words"] },
            "custom": {},
        }))
        .expect("document");
        let mut lyrics_settings =
            droppedneedle_kernel::runtime_config::sections::LyricsManagementSettings {
                enabled: true,
                write_plain: true,
                write_synced: false,
                preserve_existing: true,
                required: false,
            };
        assert!(plain_lyrics_met(&lyrics_settings, &lyrics_doc));
        lyrics_settings.preserve_existing = false;
        assert!(!plain_lyrics_met(&lyrics_settings, &lyrics_doc));
        lyrics_settings.preserve_existing = true;
        let empty_lyrics: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": { "lyrics": ["   "] },
            "custom": {},
        }))
        .expect("document");
        assert!(!plain_lyrics_met(&lyrics_settings, &empty_lyrics));
    }

    /// A genre source the plan did not ask is deferred without a warning;
    /// one it asked and did not hear from warns as well.
    #[test]
    fn an_unasked_genre_source_defers_without_a_warning() {
        use crate::management::genre::{RemoteGenres, SourceGenres};
        use droppedneedle_kernel::runtime_config::sections::{GenreMode, GenreSource};

        let mut stored = settings::initial_settings();
        for profile in &mut stored.profiles {
            profile.metadata.enabled = false;
            profile.genres.enabled = true;
            profile.genres.mode = GenreMode::Replace;
            profile.genres.sources = vec![GenreSource::Listenbrainz];
        }
        let pinned = pin(&stored, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let scripts = CompiledScripts::new(&pinned);
        let track = ReleaseTrack {
            title: "Track".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        };
        let release = Release {
            tracks: vec![track.clone()],
            ..Release::default()
        };
        let doc = TagDocument::empty();
        let plan_with = |unasked: LiveSources, rg_deferred: bool| {
            let extras = AlbumExtras {
                genres: RemoteGenres {
                    listenbrainz: SourceGenres::Unanswered,
                },
                unasked,
                replaygain_deferred: if rg_deferred {
                    ["track".to_owned()].into_iter().collect()
                } else {
                    Default::default()
                },
                ..AlbumExtras::default()
            };
            plan_tags(
                &pinned,
                &scripts,
                &FileInput {
                    release: &release,
                    track: &track,
                    doc: &doc,
                    format: "flac",
                    id3v23: false,
                    writable: true,
                    overrides: &Overrides::default(),
                    extras: &extras,
                    track_id: "track",
                    lyrics: &LyricsAnswer::Off,
                },
            )
            .expect("planned")
        };
        let not_asked = plan_with(LiveSources::ALL, true);
        let asked_but_silent = plan_with(LiveSources::default(), false);
        let not_deferred = plan_with(LiveSources::ALL, false);
        assert_eq!(not_asked.deferred, vec!["listenbrainz".to_owned()]);
        assert!(not_asked.warnings.is_empty(), "{:?}", not_asked.warnings);
        assert_eq!(asked_but_silent.deferred, vec!["listenbrainz".to_owned()]);
        assert!(
            asked_but_silent
                .warnings
                .contains(&genres_unanswered("ListenBrainz", false)),
            "{:?}",
            asked_but_silent.warnings
        );
        // The profile also writes ReplayGain: unmeasured and left for apply, it is not a warning either.
        assert!(
            asked_but_silent
                .warnings
                .contains(&replaygain_unmeasured(None))
        );
        // Not asked but also not left for apply (no value, no note): nothing will
        // measure it, so the file still says so.
        assert!(
            not_deferred.warnings.contains(&replaygain_unmeasured(None)),
            "{:?}",
            not_deferred.warnings
        );
    }

    /// Merge on a constrained format with `write_primary_only_for_constrained_formats`
    /// keeps existing genres untouched instead of truncating them, while an
    /// untagged file is capped to a single provider genre.
    #[test]
    fn merge_on_constrained_format_preserves_existing_and_caps_missing_to_one() {
        use crate::matching::Genre;
        use droppedneedle_kernel::runtime_config::sections::{GenreMode, GenreSource};

        let mut stored = settings::initial_settings();
        for profile in &mut stored.profiles {
            profile.metadata.enabled = false;
            profile.genres.enabled = true;
            profile.genres.mode = GenreMode::Merge;
            profile.genres.sources = vec![GenreSource::Musicbrainz];
            profile.genres.maximum_count = 5;
            profile.genres.write_primary_only_for_constrained_formats = true;
        }
        let pinned = pin(&stored, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let scripts = CompiledScripts::new(&pinned);
        let track = ReleaseTrack {
            title: "Track".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        };
        let release = Release {
            genres: vec![
                Genre {
                    name: "jazz".to_owned(),
                    count: Some(5),
                },
                Genre {
                    name: "rock".to_owned(),
                    count: Some(3),
                },
            ],
            tracks: vec![track.clone()],
            ..Release::default()
        };
        let extras = AlbumExtras::default();
        let plan_for = |doc: &TagDocument| {
            plan_tags(
                &pinned,
                &scripts,
                &FileInput {
                    release: &release,
                    track: &track,
                    doc,
                    format: "m4a",
                    id3v23: false,
                    writable: true,
                    overrides: &Overrides::default(),
                    extras: &extras,
                    track_id: "track",
                    lyrics: &LyricsAnswer::Off,
                },
            )
            .expect("planned")
        };

        let with_existing: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {
                "genre": ["Progressive Rock", "Art Rock"],
            },
            "custom": {},
        }))
        .expect("document");
        let kept = plan_for(&with_existing);
        assert_eq!(
            kept.desired.get("genre"),
            Some(&vec!["Progressive Rock".to_owned(), "Art Rock".to_owned()])
        );
        assert!(
            !kept.mutations.iter().any(|m| m.name == "genre"),
            "no genre mutation planned: {:?}",
            kept.mutations
        );
        assert!(kept.updates.is_empty());

        let empty_doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {},
            "custom": {},
        }))
        .expect("document");
        let filled = plan_for(&empty_doc);
        assert_eq!(filled.desired.get("genre"), Some(&vec!["jazz".to_owned()]));
    }

    #[test]
    fn naming_variables_reads_album_artists_with_fallback() {
        let mut fields = BTreeMap::new();
        fields.insert(
            "album_artist".to_owned(),
            vec!["Artist A & Artist B".to_owned()],
        );
        fields.insert(
            "album_artists".to_owned(),
            vec!["Artist A".to_owned(), "Artist B".to_owned()],
        );
        let facts = NamingFacts {
            extension: "flac",
            codec: "flac",
            bit_rate: None,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            medium_format: String::new(),
            medium_number: 1,
            album_disambiguation: String::new(),
            album_artist_disambiguation: String::new(),
            artist_disambiguation: String::new(),
            primary_album_artist: String::new(),
            release_types: Vec::new(),
            is_multi_disc: false,
        };
        let vars = naming_variables(&fields, &facts);
        assert_eq!(
            vars.get("album_artists"),
            Some(&Value::List(vec![
                "Artist A".to_owned(),
                "Artist B".to_owned()
            ]))
        );

        fields.remove("album_artists");
        let fallback_vars = naming_variables(&fields, &facts);
        assert_eq!(
            fallback_vars.get("album_artists"),
            Some(&Value::List(vec!["Artist A & Artist B".to_owned()]))
        );
    }

    #[test]
    fn scrub_keeps_dj_ratings_itunes_and_scrubs_junk_comm() {
        let kept = [
            "id3:TBPM",
            "vorbis:BPM",
            "mp4:tmpo",
            "mp4:----:BPM",
            "id3:TMOO",
            "id3:TXXX:MOOD",
            "vorbis:MOOD",
            "mp4:----:MOOD",
            "id3:TKEY",
            "id3:TXXX:INITIALKEY",
            "vorbis:INITIALKEY",
            "vorbis:KEY",
            "mp4:----:INITIALKEY",
            "id3:POPM",
            "id3:TXXX:RATING",
            "id3:TXXX:FMPS_RATING",
            "vorbis:RATING",
            "vorbis:FMPS_RATING",
            "vorbis:RATING:user@example.com",
            "mp4:rate",
            "mp4:----:RATING",
            "mp4:----:FMPS_RATING",
            "mp4:----:iTunNORM",
            "mp4:----:iTunSMPB",
            "mp4:----:iTunPGAP",
            "id3:TXXX:iTunNORM",
            "id3:TXXX:iTunSMPB",
            "id3:TXXX:iTunPGAP",
            "vorbis:iTunNORM",
            "vorbis:iTunSMPB",
            "vorbis:iTunPGAP",
            "id3:COMM:iTunNORM",
            "id3:COMM:iTunSMPB",
            "id3:COMM:iTunPGAP",
        ];
        for key in kept {
            assert!(!scrub_removes(&[], key), "scrub must keep {key}");
        }
        assert!(
            scrub_removes(&[], "id3:COMM:JunkSpam"),
            "junk described COMM must be scrubbed"
        );
        assert!(
            scrub_removes(&[], "id3:COMM"),
            "undecodable COMM must be scrubbed"
        );
    }

    #[test]
    fn use_edition_cover_applies_when_embedded_only() {
        let mut profile = settings::tag_files_only_profile();
        profile.artwork.embedded_enabled = true;
        profile.artwork.external_enabled = false;
        profile.artwork.use_edition_cover = true;
        assert!(super::super::planner::uses_edition_cover(&profile));

        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
        assert!(!super::super::planner::uses_edition_cover(&profile));
    }

    #[test]
    fn local_tags_plan_preserves_local_tags_and_never_touches_mbids() {
        let settings = settings::initial_settings();
        let pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let scripts = CompiledScripts::new(&pinned);
        let track = crate::matching::ReleaseTrack {
            id: "track-1".to_owned(),
            title: "Catalog Title".to_owned(),
            disc: 1,
            position: 1,
            absolute_position: 1,
            ..crate::matching::ReleaseTrack::default()
        };
        let release = Release {
            id: "local:album-1".to_owned(),
            release_group_id: String::new(),
            title: "Catalog Album".to_owned(),
            tracks: vec![track.clone()],
            ..Release::default()
        };
        let doc: TagDocument = serde_json::from_value(serde_json::json!({
            "managed": {
                "title": ["File Title"],
                "artist": ["File Artist"],
                "musicbrainz_release_id": ["existing-mbid"],
            },
            "custom": {},
        }))
        .expect("document");
        let overrides = Overrides {
            fields: vec![
                (
                    TagField::Title,
                    "replace".to_owned(),
                    vec!["Edited Title".to_owned()],
                ),
                (
                    TagField::MusicBrainzReleaseId,
                    "replace".to_owned(),
                    vec!["attempted-mbid".to_owned()],
                ),
            ],
            revision: 1,
        };
        let plan = plan_tags(
            &pinned,
            &scripts,
            &FileInput {
                release: &release,
                track: &track,
                doc: &doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides: &overrides,
                extras: &AlbumExtras::default(),
                track_id: "track-1",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned");
        assert_eq!(
            plan.desired.get("title"),
            Some(&vec!["Edited Title".to_owned()])
        );
        assert_eq!(
            plan.desired.get("artist"),
            Some(&vec!["File Artist".to_owned()])
        );
        assert_eq!(
            plan.desired.get("musicbrainz_release_id"),
            Some(&vec!["existing-mbid".to_owned()]),
            "MBID must never be overwritten or cleared on local-tags release"
        );
        assert!(
            !plan
                .updates
                .targets()
                .any(|t| matches!(t, TagTarget::Field(TagField::MusicBrainzReleaseId))),
            "no MBID update emitted"
        );
    }

    #[test]
    fn release_type_variables_classify_all_mb_types_id3v23_fallback_and_overrides() {
        let mut facts = naming_facts("Radiohead");

        // All 5 MB primary types (case-insensitive, including "EP").
        for (raw, expected) in [
            ("album", "Album"),
            ("SINGLE", "Single"),
            ("ep", "EP"),
            ("Broadcast", "Broadcast"),
            ("OTHER", "Other"),
        ] {
            let fields = BTreeMap::from([("release_type".to_owned(), vec![raw.to_owned()])]);
            let vars = naming_variables(&fields, &facts);
            assert_eq!(
                vars.get("primary_release_type"),
                Some(&Value::Text(expected.to_owned())),
                "primary {raw}"
            );
            assert_eq!(
                vars.get("secondary_release_types"),
                Some(&Value::List(Vec::new())),
                "secondary list {raw}"
            );
            assert_eq!(
                vars.get("secondary_release_type"),
                Some(&Value::Text(String::new())),
                "secondary first {raw}"
            );
            assert_eq!(
                vars.get("display_release_type"),
                Some(&Value::Text(expected.to_owned())),
                "display {raw}"
            );
        }

        // All 12 MB secondary types (including DJ-mix and Mixtape/Street).
        for (raw, expected) in [
            ("compilation", "Compilation"),
            ("soundtrack", "Soundtrack"),
            ("spokenword", "Spokenword"),
            ("interview", "Interview"),
            ("audiobook", "Audiobook"),
            ("audio drama", "Audio drama"),
            ("live", "Live"),
            ("remix", "Remix"),
            ("dj-mix", "DJ-mix"),
            ("mixtape/street", "Mixtape/Street"),
            ("demo", "Demo"),
            ("field recording", "Field recording"),
        ] {
            let fields = BTreeMap::from([(
                "release_type".to_owned(),
                vec!["album".to_owned(), raw.to_owned()],
            )]);
            let vars = naming_variables(&fields, &facts);
            assert_eq!(
                vars.get("primary_release_type"),
                Some(&Value::Text("Album".to_owned())),
                "primary for {raw}"
            );
            assert_eq!(
                vars.get("secondary_release_types"),
                Some(&Value::List(vec![expected.to_owned()])),
                "secondary list for {raw}"
            );
            assert_eq!(
                vars.get("secondary_release_type"),
                Some(&Value::Text(expected.to_owned())),
                "secondary first for {raw}"
            );
            assert_eq!(
                vars.get("display_release_type"),
                Some(&Value::Text(expected.to_owned())),
                "display for {raw}"
            );
        }

        // ID3v2.3 `/`-joined tags split without corrupting "Mixtape/Street".
        let id3_fields = BTreeMap::from([(
            "release_type".to_owned(),
            vec!["album/live".to_owned(), "mixtape/street".to_owned()],
        )]);
        let vars = naming_variables(&id3_fields, &facts);
        assert_eq!(
            vars.get("primary_release_type"),
            Some(&Value::Text("Album".to_owned()))
        );
        assert_eq!(
            vars.get("secondary_release_types"),
            Some(&Value::List(vec![
                "Live".to_owned(),
                "Mixtape/Street".to_owned()
            ]))
        );
        assert_eq!(
            vars.get("display_release_type"),
            Some(&Value::Text("Live".to_owned()))
        );

        let slashed_mixtape = BTreeMap::from([(
            "release_type".to_owned(),
            vec!["album/mixtape/street".to_owned()],
        )]);
        let vars = naming_variables(&slashed_mixtape, &facts);
        assert_eq!(
            vars.get("secondary_release_types"),
            Some(&Value::List(vec!["Mixtape/Street".to_owned()]))
        );

        // Secondary-only list has empty primary and secondary as display.
        let sec_only =
            BTreeMap::from([("release_type".to_owned(), vec!["Compilation".to_owned()])]);
        let vars = naming_variables(&sec_only, &facts);
        assert_eq!(
            vars.get("primary_release_type"),
            Some(&Value::Text(String::new()))
        );
        assert_eq!(
            vars.get("secondary_release_types"),
            Some(&Value::List(vec!["Compilation".to_owned()]))
        );
        assert_eq!(
            vars.get("secondary_release_type"),
            Some(&Value::Text("Compilation".to_owned()))
        );
        assert_eq!(
            vars.get("display_release_type"),
            Some(&Value::Text("Compilation".to_owned()))
        );

        // Unrecognized tokens are smart title-cased and deduplicated preserving order.
        let custom = BTreeMap::from([(
            "release_type".to_owned(),
            vec!["album; don't stop; LIVE; Don't Stop; live".to_owned()],
        )]);
        let vars = naming_variables(&custom, &facts);
        assert_eq!(
            vars.get("secondary_release_types"),
            Some(&Value::List(vec![
                "Don't Stop".to_owned(),
                "Live".to_owned()
            ]))
        );

        // Fallback to `facts.release_types` when `fields["release_type"]` is absent or blank
        // ("Names and folders", disabled/preserved field, or unwritable format).
        facts.release_types = vec!["Album".to_owned(), "Live".to_owned()];
        facts.is_multi_disc = true;
        let blank_tag = BTreeMap::from([("release_type".to_owned(), vec!["   ".to_owned()])]);
        for fields in [BTreeMap::new(), blank_tag] {
            let vars = naming_variables(&fields, &facts);
            assert_eq!(
                vars.get("primary_release_type"),
                Some(&Value::Text("Album".to_owned()))
            );
            assert_eq!(
                vars.get("secondary_release_types"),
                Some(&Value::List(vec!["Live".to_owned()]))
            );
            assert_eq!(vars.get("is_multi_disc"), Some(&Value::Bool(true)));
        }

        // Tagging-script override in `fields["release_type"]` takes precedence over `facts`.
        let overridden = BTreeMap::from([(
            "release_type".to_owned(),
            vec!["album".to_owned(), "demo".to_owned()],
        )]);
        facts.is_multi_disc = false;
        let vars = naming_variables(&overridden, &facts);
        assert_eq!(
            vars.get("secondary_release_type"),
            Some(&Value::Text("Demo".to_owned()))
        );
        assert_eq!(vars.get("is_multi_disc"), Some(&Value::Bool(false)));

        // Tagging variables never expose the 5 naming-only variables.
        let tag_vars = tagging_variables(&overridden, &Variables::new());
        for name in [
            "primary_release_type",
            "secondary_release_types",
            "secondary_release_type",
            "display_release_type",
            "is_multi_disc",
        ] {
            assert!(
                !tag_vars.contains_key(name),
                "tagging_variables must not expose {name}"
            );
        }
    }

    #[test]
    fn path_rule_multi_disc_template_selects_and_reads_variables() {
        use crate::matching::model::{CreditedArtist, ReleaseMedium};
        use droppedneedle_kernel::runtime_config::sections::PathRule;

        let mut settings = settings::initial_settings();
        let profile = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == settings::NAMES_AND_FOLDERS_PROFILE_ID)
            .expect("names and folders preset");
        profile.organization.path_rules = vec![
            PathRule {
                id: "rule-live".to_owned(),
                label: "Live albums".to_owned(),
                condition: "contains(secondary_release_types, \"Live\")".to_owned(),
                template: "Live/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
                multi_disc_template: Some(
                    "Live/{primary_album_artist}/{album}/{default(medium_format, \"Disc\")} {disc:02d}/{track:02d} - {title}.{ext}"
                        .to_owned(),
                ),
            },
            PathRule {
                id: "rule-demo".to_owned(),
                label: "Demos".to_owned(),
                condition: "contains(secondary_release_types, \"Demo\")".to_owned(),
                template: "Demos/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
                multi_disc_template: None,
            },
        ];
        let pinned = pin(&settings, settings::NAMES_AND_FOLDERS_PROFILE_ID, None).expect("pinned");
        assert!(
            super::super::enrich::naming_scripts_read(&pinned, &["primary_album_artist"]),
            "naming_scripts_read must inspect rule.multi_disc_template"
        );
        let scripts = CompiledScripts::new(&pinned);

        let track = ReleaseTrack {
            title: "Folsom Prison Blues".to_owned(),
            disc: 2,
            position: 1,
            absolute_position: 17,
            ..ReleaseTrack::default()
        };
        let mut live_release = Release {
            title: "At Folsom Prison".to_owned(),
            artists: vec![CreditedArtist {
                id: "artist-1".to_owned(),
                name: "Johnny Cash".to_owned(),
                ..CreditedArtist::default()
            }],
            primary_type: Some("Album".to_owned()),
            secondary_types: vec!["Live".to_owned()],
            media: vec![
                ReleaseMedium {
                    position: 1,
                    format: Some("CD".to_owned()),
                    track_count: 16,
                    ..ReleaseMedium::default()
                },
                ReleaseMedium {
                    position: 2,
                    format: Some("CD".to_owned()),
                    track_count: 16,
                    ..ReleaseMedium::default()
                },
            ],
            tracks: vec![track.clone()],
            ..Release::default()
        };
        // Fields omit `release_type` (simulating "Names and folders" with untagged files).
        let fields = BTreeMap::from([
            ("album_artist".to_owned(), vec!["Johnny Cash".to_owned()]),
            ("album".to_owned(), vec!["At Folsom Prison".to_owned()]),
            ("title".to_owned(), vec!["Folsom Prison Blues".to_owned()]),
            ("track_number".to_owned(), vec!["1".to_owned()]),
            ("disc_number".to_owned(), vec!["2".to_owned()]),
        ]);

        let render = |release: &Release, disc: u32| {
            super::super::planner::render_profile_path(&super::super::planner::RenderedPathInput {
                pinned: &pinned,
                scripts: &scripts,
                release,
                release_track: &track,
                disc,
                root_path: std::path::Path::new("/music"),
                fallback_rel: "old/file.flac",
                extension: "flac",
                codec: "flac",
                bit_rate: Some(1000),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                fields: &fields,
                use_rendered_parent: true,
            })
            .expect("path renders")
        };

        assert_eq!(
            render(&live_release, 2),
            "Live/Johnny Cash/At Folsom Prison/CD 02/01 - Folsom Prison Blues.flac"
        );

        // Single-disc Live uses `rule.template`, not `multi_disc_template`.
        live_release.media.truncate(1);
        assert_eq!(
            render(&live_release, 1),
            "Live/Johnny Cash/At Folsom Prison/01 - Folsom Prison Blues.flac"
        );

        // Multi-disc Demo has `multi_disc_template: None` -> falls back to `rule.template`.
        live_release.secondary_types = vec!["Demo".to_owned()];
        live_release.media.push(ReleaseMedium {
            position: 2,
            format: Some("CD".to_owned()),
            track_count: 10,
            ..ReleaseMedium::default()
        });
        assert_eq!(
            render(&live_release, 2),
            "Demos/Johnny Cash/At Folsom Prison/01 - Folsom Prison Blues.flac"
        );
    }

    #[test]
    fn root_path_compatibility_reads_folder_profile_and_fails_closed_on_missing() {
        use droppedneedle_kernel::runtime_config::sections::ExtensionCase;

        let empty = LibraryManagement::default();
        assert_eq!(
            root_path_compatibility(&empty, "music").expect("unset profile uses defaults"),
            PathCompatibilitySettings::default()
        );

        let mut stored = settings::initial_settings();
        let default_id = stored.default_profile_id.clone();
        let default_compat = PathCompatibilitySettings {
            separator_replacement: "~".to_owned(),
            extension_case: ExtensionCase::Lower,
            ..PathCompatibilitySettings::default()
        };
        stored
            .profiles
            .iter_mut()
            .find(|p| p.id == default_id)
            .expect("default profile")
            .organization
            .compatibility = default_compat.clone();

        let mut assigned = settings::picard_style_organizer_profile();
        assigned.id = "custom-compat".to_owned();
        assigned.metadata.tagging_script_ids = vec!["deleted-tagging-script".to_owned()];
        let assigned_compat = PathCompatibilitySettings {
            separator_replacement: "-".to_owned(),
            extension_case: ExtensionCase::Upper,
            ..PathCompatibilitySettings::default()
        };
        assigned.organization.compatibility = assigned_compat.clone();
        stored.profiles.push(assigned);
        stored
            .root_assignments
            .push(LibraryManagementRootAssignment {
                root_id: "music-custom".to_owned(),
                profile_id: Some("custom-compat".to_owned()),
                enabled: true,
                ..LibraryManagementRootAssignment::default()
            });
        stored
            .root_assignments
            .push(LibraryManagementRootAssignment {
                root_id: "music-missing".to_owned(),
                profile_id: Some("missing-profile".to_owned()),
                enabled: true,
                ..LibraryManagementRootAssignment::default()
            });

        assert_eq!(
            root_path_compatibility(&stored, "music-unassigned").expect("default profile"),
            default_compat
        );
        assert_eq!(
            root_path_compatibility(&stored, "music-custom")
                .expect("dangling tagging script must not block compatibility lookup"),
            assigned_compat
        );
        assert!(matches!(
            root_path_compatibility(&stored, "music-missing"),
            Err(ManagementError::Invalid(_))
        ));
    }

    #[test]
    fn replaygain_overrides_unblock_required_and_skip_decode() {
        use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;

        let mut stored = settings::initial_settings();
        if let Some(profile) = stored
            .profiles
            .iter_mut()
            .find(|p| p.id == settings::EVERYTHING_PROFILE_ID)
        {
            profile.metadata.enabled = true;
            profile.enrichment.replaygain.enabled = true;
            profile.enrichment.replaygain.mode = ReplayGainMode::FillMissing;
            profile.enrichment.replaygain.album_aware = false;
            profile.enrichment.replaygain.required = true;
            profile.enrichment.lyrics.enabled = false;
            profile.genres.enabled = false;
        }
        let pinned = pin(&stored, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
        let scripts = CompiledScripts::new(&pinned);
        let track = ReleaseTrack {
            title: "Track".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        };
        let release = Release {
            tracks: vec![track.clone()],
            ..Release::default()
        };
        let empty_doc = TagDocument::empty();

        // 1. Track override (last entry) beats album override and unblocks required ReplayGain
        //    with zero unmeasured warnings even when measurement is absent.
        let overrides = Overrides {
            fields: vec![
                (
                    TagField::ReplayGainTrackGain,
                    "clear".to_owned(),
                    Vec::new(),
                ),
                (
                    TagField::ReplayGainTrackGain,
                    "replace".to_owned(),
                    vec!["-6.50 dB".to_owned()],
                ),
                (
                    TagField::ReplayGainTrackPeak,
                    "replace".to_owned(),
                    vec!["0.910000".to_owned()],
                ),
            ],
            revision: 1,
        };
        let planned = plan_tags(
            &pinned,
            &scripts,
            &FileInput {
                release: &release,
                track: &track,
                doc: &empty_doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides: &overrides,
                extras: &AlbumExtras::default(),
                track_id: "track-1",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("explicit ReplayGain overrides must satisfy required ReplayGain");
        assert!(
            !planned.warnings.iter().any(|w| w.contains("ReplayGain")),
            "expected no ReplayGain warning when overridden: {:?}",
            planned.warnings
        );
        assert_eq!(
            planned.desired.get("replaygain_track_gain"),
            Some(&vec!["-6.50 dB".to_owned()])
        );
        assert_eq!(
            planned.desired.get("replaygain_track_peak"),
            Some(&vec!["0.910000".to_owned()])
        );

        // 2. Explicit clear override on a required ReplayGain field MUST block even when the
        //    file on disk already held ReplayGain tags.
        let mut with_rg_doc = TagDocument::empty();
        with_rg_doc.managed.insert(
            TagTarget::Field(TagField::ReplayGainTrackGain),
            vec!["-5.00 dB".to_owned()],
        );
        with_rg_doc.managed.insert(
            TagTarget::Field(TagField::ReplayGainTrackPeak),
            vec!["0.800000".to_owned()],
        );
        for clear_override in [
            Overrides {
                fields: vec![(
                    TagField::ReplayGainTrackGain,
                    "clear".to_owned(),
                    Vec::new(),
                )],
                revision: 2,
            },
            Overrides {
                fields: vec![(
                    TagField::ReplayGainTrackGain,
                    "replace".to_owned(),
                    vec![String::new()],
                )],
                revision: 3,
            },
        ] {
            let blocked = plan_tags(
                &pinned,
                &scripts,
                &FileInput {
                    release: &release,
                    track: &track,
                    doc: &with_rg_doc,
                    format: "flac",
                    id3v23: false,
                    writable: true,
                    overrides: &clear_override,
                    extras: &AlbumExtras::default(),
                    track_id: "track-1",
                    lyrics: &LyricsAnswer::Off,
                },
            );
            assert!(
                blocked.is_err(),
                "clearing a required ReplayGain field via override must block"
            );
        }

        // 3. When required is false, clearing ReplayGain via override clears cleanly without
        //    emitting a misleading unmeasured warning.
        let mut optional_pinned = pinned.clone();
        optional_pinned.profile.enrichment.replaygain.required = false;
        let clear_optional = Overrides {
            fields: vec![(
                TagField::ReplayGainTrackGain,
                "clear".to_owned(),
                Vec::new(),
            )],
            revision: 4,
        };
        let planned_optional = plan_tags(
            &optional_pinned,
            &scripts,
            &FileInput {
                release: &release,
                track: &track,
                doc: &with_rg_doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides: &clear_optional,
                extras: &AlbumExtras::default(),
                track_id: "track-1",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("clearing optional ReplayGain succeeds");
        assert!(
            !planned_optional
                .warnings
                .iter()
                .any(|w| w.contains("ReplayGain")),
            "clearing optional ReplayGain must not warn as unmeasured: {:?}",
            planned_optional.warnings
        );
        assert!(
            !planned_optional
                .desired
                .contains_key("replaygain_track_gain"),
            "cleared ReplayGain field must be absent from desired"
        );
    }
}
