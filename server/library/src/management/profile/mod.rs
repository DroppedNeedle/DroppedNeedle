//! What a profile asks of one file: the tags it should end up with (from
//! the album's chosen edition, the profile's field modes, and its tagging
//! scripts) and the path its naming script gives it.

mod tags;
#[cfg(test)]
mod tests;
mod variables;

pub(crate) use tags::fold_script_names;
#[cfg(test)]
use tags::mode_value;
pub use tags::{FileInput, TagPlan, field_variables, plan_tags, tag_field, tagging_variables};
pub(super) use tags::{genre_kept, plain_lyrics_met};
#[cfg(test)]
use variables::initial;
pub(crate) use variables::{
    FieldOverride, effective_field_override, has_non_empty, is_multi_disc, release_types,
    replaygain_fields_needed, sidecar_patterns,
};
pub use variables::{
    NamingFacts, artist_disambiguations, artist_naming, json_value, main_artist_naming,
    naming_variables, primary_album_artist,
};
pub(super) use variables::{scrub_preserved, scrub_removes};

use std::collections::BTreeMap;

use super::models::{ManagementError, PinnedProfile, Revisions};
use super::script::{self, Statement, Variables};
use crate::management::settings;
use droppedneedle_kernel::runtime_config::sections::{
    FieldMode, GenreMode, LibraryManagement, LibraryManagementProfile,
    LibraryManagementRootAssignment, LibraryManagementRootOverrides, MultiDiscNamingMode,
    PathCompatibilitySettings, TaggingScript,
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
