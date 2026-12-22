//! Normalize-and-validate for a candidate settings document, plus the
//! save-time carry of activation pins and migration history.

use std::collections::{BTreeMap, BTreeSet};

use super::activation::{pin_naming_scripts, pin_profile};
use super::impact::{DriftKind, active_automatic, classify_assignment_drift};
use super::invalid;
use super::presets::{
    LEGACY_DEFAULT_SIDECAR_PATTERNS, MANAGED_FIELDS, MANAGEMENT_SCHEMA_VERSION,
    PRESET_CATALOG_VERSION, managed_field,
};
use super::retired::carry_removed_options;
use super::revision::{
    naming_policy_revision, naming_script_revision, profile_revision, settings_revision,
    tagging_script_revision,
};
use super::script::{validate_naming_language, validate_tagging_language};
use droppedneedle_kernel::runtime_config::sections::{
    FieldMode, LibraryManagement, LibraryManagementProfile, LibraryManagementRootAssignment,
    LibraryManagementRootOverrides, ManagedField, MultiDiscNamingMode, NamingScript,
    OrganizationManagementSettings, PathCompatibilitySettings, TaggingScript,
};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;

/// Carry the activation pins and migration history forward on save:
///
/// - dropped `revision` inputs recompute (never trusted from the client);
/// - legacy default sidecar patterns migrate silently to current defaults;
/// - default assignments on removed roots retarget to the default profile;
/// - assignments losing their profile fall back to the suggested profile
///   (the saved default) before failing;
/// - activation pins carry: matching pins stay, non-matching pins (or
///   pins whose naming policy drifted) clear and surface as invalidations.
pub fn migration_carry(
    current: &LibraryManagement,
    incoming: &mut LibraryManagement,
    suggested_profile_id: &str,
) -> Result<Vec<String>, SettingsError> {
    migration_carry_with_roots(current, incoming, suggested_profile_id, None, None)
}

/// Like [`migration_carry`], also checking live per-root and global library
/// policy revisions so an already-valid active root whose drift is
/// `Harmless` or `Narrowing` auto-repins cleanly (upgrading legacy global
/// pins to per-root when valid), while a root whose pinned policy revision is
/// already stale stays cleared until explicitly confirmed.
pub fn migration_carry_with_roots(
    current: &LibraryManagement,
    incoming: &mut LibraryManagement,
    suggested_profile_id: &str,
    root_policy_revisions: Option<&BTreeMap<String, String>>,
    global_policy_revision: Option<&str>,
) -> Result<Vec<String>, SettingsError> {
    use std::collections::HashMap;
    complete_fields(incoming);
    let previous_assignments: HashMap<&str, &LibraryManagementRootAssignment> = current
        .root_assignments
        .iter()
        .map(|assignment| (assignment.root_id.as_str(), assignment))
        .collect();
    let legacy_patterns: Vec<String> = LEGACY_DEFAULT_SIDECAR_PATTERNS
        .iter()
        .map(ToString::to_string)
        .collect();

    for profile in &mut incoming.profiles {
        if profile.organization.sidecar_patterns == legacy_patterns {
            // The legacy default list migrates silently to the current one.
            profile.organization.sidecar_patterns =
                OrganizationManagementSettings::default().sidecar_patterns;
        }
        profile.revision = profile_revision(profile);
    }
    for script in &mut incoming.naming_scripts {
        script.revision = naming_script_revision(script);
    }
    for script in &mut incoming.tagging_scripts {
        script.revision = tagging_script_revision(script);
    }

    let incoming_snapshot = incoming.clone();
    let base_settings_revision = settings_revision(current);
    let mut invalidated = Vec::new();
    for assignment in &mut incoming.root_assignments {
        match previous_assignments.get(assignment.root_id.as_str()) {
            None => {
                clear_activation(assignment);
            }
            Some(previous) => {
                let assignment_unchanged = previous.profile_id == assignment.profile_id
                    && previous.overrides.as_ref().map(canonical_overrides)
                        == assignment.overrides.as_ref().map(canonical_overrides)
                    && previous.automatic_acquisitions == assignment.automatic_acquisitions
                    && previous.automatic_drop_imports == assignment.automatic_drop_imports
                    && previous.automatic_scan_discovered == assignment.automatic_scan_discovered
                    && previous.automatic_custom_editions == assignment.automatic_custom_editions
                    && previous.enabled == assignment.enabled;

                let unchanged_profile_matches = assignment_unchanged
                    && match (
                        pin_profile(&incoming_snapshot, assignment).ok(),
                        previous.activation_profile_revision.as_deref(),
                    ) {
                        (Some(effective), Some(pinned)) => profile_revision(&effective) == pinned,
                        (_, None) => true,
                        (None, Some(_)) => false,
                    };

                let live_root_policy = root_policy_revisions
                    .and_then(|map| map.get(&assignment.root_id))
                    .map(String::as_str);
                if unchanged_profile_matches {
                    assignment.activation_profile_revision =
                        previous.activation_profile_revision.clone();
                    assignment.activation_naming_policy_revision =
                        previous.activation_naming_policy_revision.clone();
                    assignment.activation_policy_revision =
                        previous.activation_policy_revision.clone();
                    assignment.activation_settings_revision =
                        previous.activation_settings_revision.clone();
                    assignment.activation_preview_token = previous.activation_preview_token.clone();
                    assignment.activation_preview_hash = previous.activation_preview_hash.clone();
                    assignment.activation_confirmed_at = previous.activation_confirmed_at;
                    assignment.activation_confirmed_by = previous.activation_confirmed_by.clone();
                } else if active_automatic(Some(previous))
                    && active_automatic(Some(assignment))
                    && previous_activation_pinned(
                        current,
                        previous,
                        live_root_policy,
                        global_policy_revision,
                    )
                    && matches!(
                        classify_assignment_drift(
                            current,
                            previous,
                            &incoming_snapshot,
                            assignment
                        ),
                        DriftKind::Harmless | DriftKind::Narrowing
                    )
                    && let Ok(effective) = pin_profile(&incoming_snapshot, assignment)
                    && let Ok((standard, multi_disc)) =
                        pin_naming_scripts(&incoming_snapshot, &effective)
                {
                    assignment.activation_profile_revision = Some(profile_revision(&effective));
                    assignment.activation_naming_policy_revision =
                        Some(naming_policy_revision(&standard, multi_disc.as_ref()));
                    assignment.activation_policy_revision = live_root_policy
                        .map(str::to_owned)
                        .or_else(|| previous.activation_policy_revision.clone());
                    assignment.activation_settings_revision = Some(base_settings_revision.clone());
                    assignment.activation_preview_token = previous.activation_preview_token.clone();
                    assignment.activation_preview_hash = previous.activation_preview_hash.clone();
                    assignment.activation_confirmed_at = previous.activation_confirmed_at;
                    assignment.activation_confirmed_by = previous.activation_confirmed_by.clone();
                } else {
                    clear_activation(assignment);
                    if previous.activation_profile_revision.is_some() {
                        invalidated.push(assignment.root_id.clone());
                    }
                }
            }
        }
        if assignment.profile_id.is_none() && !suggested_profile_id.is_empty() {
            assignment.profile_id = Some(suggested_profile_id.to_owned());
        }
    }
    invalidated.sort();
    invalidated.dedup();
    Ok(invalidated)
}

/// True when `previous` carried a valid confirmed activation matching its
/// effective profile, naming policy, and (when supplied) live library folder
/// policy revision under `current`.
fn previous_activation_pinned(
    current: &LibraryManagement,
    previous: &LibraryManagementRootAssignment,
    root_policy_revision: Option<&str>,
    global_policy_revision: Option<&str>,
) -> bool {
    let (Some(pinned_profile), Some(pinned_naming), Some(pinned_policy)) = (
        previous.activation_profile_revision.as_deref(),
        previous.activation_naming_policy_revision.as_deref(),
        previous.activation_policy_revision.as_deref(),
    ) else {
        return false;
    };
    if previous.activation_confirmed_at.is_none()
        || previous
            .activation_preview_token
            .as_deref()
            .unwrap_or_default()
            .is_empty()
        || previous
            .activation_preview_hash
            .as_deref()
            .unwrap_or_default()
            .is_empty()
    {
        return false;
    }
    if (root_policy_revision.is_some() || global_policy_revision.is_some())
        && root_policy_revision != Some(pinned_policy)
        && global_policy_revision != Some(pinned_policy)
    {
        return false;
    }
    let Ok(effective) = pin_profile(current, previous) else {
        return false;
    };
    let profile_ok = profile_revision(&effective) == pinned_profile
        || crate::management::profile::pre_migration_revisions(&effective)
            .iter()
            .any(|rev| rev == pinned_profile);
    if !profile_ok {
        return false;
    }
    let Ok((standard, multi_disc)) = pin_naming_scripts(current, &effective) else {
        return false;
    };
    naming_policy_revision(&standard, multi_disc.as_ref()) == pinned_naming
}

/// Canonical overrides JSON for pin-carry comparison.
fn canonical_overrides(overrides: &LibraryManagementRootOverrides) -> String {
    crate::policy::canonical_json(
        &serde_json::to_value(overrides).unwrap_or(serde_json::Value::Null),
    )
}

/// Clear an assignment's activation pins.
fn clear_activation(assignment: &mut LibraryManagementRootAssignment) {
    assignment.activation_profile_revision = None;
    assignment.activation_naming_policy_revision = None;
    assignment.activation_policy_revision = None;
    assignment.activation_settings_revision = None;
    assignment.activation_preview_token = None;
    assignment.activation_preview_hash = None;
    assignment.activation_confirmed_at = None;
    assignment.activation_confirmed_by = None;
}

/// Profile spellings that name another field.
const FIELD_ALIASES: &[(&str, &str)] = &[
    ("albumartist", "album_artist"),
    ("albumartists", "album_artists"),
    ("track", "track_number"),
    ("disc", "disc_number"),
    ("year", "date"),
];

/// Fields that were written under another field's entry before each had
/// its own: (field, the entry that wrote it).
const FORMER_PARENTS: &[(&str, &str)] = &[
    ("artist_sort", "artist"),
    ("album_artist_sort", "album_artist"),
    ("disc_subtitle", "disc_number"),
    ("original_date", "date"),
    ("release_status", "album"),
    ("release_country", "album"),
    ("release_type", "album"),
    ("compilation", "album"),
    ("asin", "album"),
    ("musicbrainz_release_track_id", "musicbrainz_recording_id"),
];

/// Whether a stored field entry names a field, an alias of one, or an
/// entry the completion drops (`genre`, `publisher`).
pub(super) fn is_field_name(name: &str) -> bool {
    matches!(name, "genre" | "publisher") || managed_field(canonical_field(name)).is_some()
}

fn canonical_field(name: &str) -> &str {
    FIELD_ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or(name, |(_, field)| field)
}

/// How much of the source a mode lets through. Entries for one field were
/// applied in turn, so the strongest one decided what was written.
fn strength(mode: FieldMode) -> u8 {
    match mode {
        FieldMode::Disabled | FieldMode::Preserve => 0,
        FieldMode::FillMissing => 1,
        FieldMode::Merge => 2,
        FieldMode::Replace => 3,
    }
}

/// Bring every profile to one entry per managed field, writing exactly
/// what it wrote before. A folder activation that matched its profile
/// before still matches it after. Returns whether anything changed.
pub fn complete_fields(settings: &mut LibraryManagement) -> bool {
    let carried = !carry_removed_options(settings).repinned.is_empty();
    let matched_before: Vec<bool> = settings
        .root_assignments
        .iter()
        .map(|assignment| {
            assignment
                .activation_profile_revision
                .as_ref()
                .is_some_and(|pinned| {
                    pin_profile(settings, assignment)
                        .is_ok_and(|effective| profile_revision(&effective) == *pinned)
                })
        })
        .collect();
    let mut changed = false;
    for profile in &mut settings.profiles {
        if complete_profile(profile) {
            profile.revision = profile_revision(profile);
            changed = true;
        }
    }
    if !changed {
        return carried;
    }
    let repinned: Vec<Option<String>> = settings
        .root_assignments
        .iter()
        .zip(&matched_before)
        .map(|(assignment, matched)| {
            matched
                .then(|| pin_profile(settings, assignment).ok())
                .flatten()
                .map(|effective| profile_revision(&effective))
        })
        .collect();
    for (assignment, revision) in settings.root_assignments.iter_mut().zip(repinned) {
        if revision.is_some() {
            assignment.activation_profile_revision = revision;
        }
    }
    true
}

/// The fields every profile lists once each field has its own entry,
/// frozen as they were then. A profile missing one of them was saved
/// before that; one missing only a field added later was not.
const FIELDS_WITH_OWN_ENTRIES: [&str; 50] = [
    "title",
    "title_sort",
    "album",
    "album_sort",
    "artist",
    "artists",
    "artist_sort",
    "album_artist",
    "album_artists",
    "album_artist_sort",
    "track_number",
    "total_tracks",
    "disc_number",
    "total_discs",
    "disc_subtitle",
    "date",
    "original_date",
    "release_status",
    "release_country",
    "release_type",
    "compilation",
    "asin",
    "media",
    "label",
    "catalog_number",
    "barcode",
    "isrc",
    "musicbrainz_recording_id",
    "musicbrainz_release_track_id",
    "musicbrainz_release_id",
    "musicbrainz_release_group_id",
    "musicbrainz_artist_id",
    "musicbrainz_album_artist_id",
    "work",
    "musicbrainz_work_id",
    "movement",
    "movement_number",
    "movement_count",
    "composer",
    "lyricist",
    "conductor",
    "performer",
    "arranger",
    "remixer",
    "producer",
    "comment",
    "copyright",
    "encoded_by",
    "acoustid_id",
    "acoustid_fingerprint",
];

/// Complete one profile's field list and preserved fields:
///
/// - alias spellings fold onto their field, with the strongest mode of
///   the entries (clear when any replace entry cleared);
/// - `genre` and `publisher` entries, which never wrote anything, go;
/// - a field once written under another entry takes that entry's mode;
/// - a missing "Other roles" field (engineer, mixer and the rest) is
///   added as replace when the profile's Relationships write Other, so
///   ticking Other keeps meaning what it says;
/// - every other missing field is added as off;
/// - a preserved parent also preserves the fields that just took its
///   mode, which it used to cover.
fn complete_profile(profile: &mut LibraryManagementProfile) -> bool {
    let before = (
        profile.metadata.fields.clone(),
        profile.metadata.preserve_fields.clone(),
    );
    // A profile saved before every field had its own entry. Its clear on
    // a field with no source never removed anything, and its merge on
    // comment wrote nothing; neither starts doing so now. Fields added
    // since then never make a profile read as that shape.
    let stored_shape = FIELDS_WITH_OWN_ENTRIES.iter().any(|name| {
        !profile
            .metadata
            .fields
            .iter()
            .any(|field| field.field == *name)
    });
    let other_roles = crate::management::enrich::other_roles(profile);
    let mut fields: Vec<ManagedField> = Vec::new();
    for entry in std::mem::take(&mut profile.metadata.fields) {
        if matches!(entry.field.as_str(), "genre" | "publisher") {
            tracing::info!(
                profile = %profile.name,
                field = %entry.field,
                "dropped a managed field entry that never wrote anything"
            );
            continue;
        }
        let name = canonical_field(&entry.field);
        let clears = entry.mode == FieldMode::Replace && entry.clear_when_canonical_missing;
        match fields.iter_mut().find(|field| field.field == name) {
            Some(folded) => {
                if strength(entry.mode) > strength(folded.mode) {
                    folded.mode = entry.mode;
                }
                folded.clear_when_canonical_missing |= clears;
            }
            None => fields.push(ManagedField {
                field: name.to_owned(),
                mode: entry.mode,
                clear_when_canonical_missing: clears,
            }),
        }
    }
    for field in &mut fields {
        let Some(spec) = managed_field(&field.field) else {
            continue;
        };
        if stored_shape && field.mode == FieldMode::Merge && !spec.mergeable {
            field.mode = FieldMode::FillMissing;
        }
        if field.mode != FieldMode::Replace
            || !spec.clearable
            || (stored_shape && spec.source.is_none())
        {
            field.clear_when_canonical_missing = false;
        }
    }
    let mut inherited: Vec<&str> = Vec::new();
    for (name, parent) in FORMER_PARENTS {
        if fields.iter().any(|field| field.field == *name) {
            continue;
        }
        inherited.push(name);
        let (mode, clear) = fields
            .iter()
            .find(|field| field.field == *parent)
            .map_or((FieldMode::Disabled, false), |field| {
                (field.mode, field.clear_when_canonical_missing)
            });
        fields.push(ManagedField {
            field: (*name).to_owned(),
            mode,
            clear_when_canonical_missing: clear,
        });
    }
    for spec in MANAGED_FIELDS {
        if !fields.iter().any(|field| field.field == spec.name) {
            let writes = other_roles && crate::management::enrich::other_role_field(spec.name);
            fields.push(ManagedField {
                field: spec.name.to_owned(),
                mode: if writes {
                    FieldMode::Replace
                } else {
                    FieldMode::Disabled
                },
                clear_when_canonical_missing: false,
            });
        }
    }

    let mut preserved: Vec<String> = Vec::new();
    for name in std::mem::take(&mut profile.metadata.preserve_fields) {
        let name = canonical_field(&name).to_owned();
        let children = FORMER_PARENTS
            .iter()
            .filter(|(child, parent)| *parent == name && inherited.contains(child))
            .map(|(child, _)| (*child).to_owned());
        for value in std::iter::once(name.clone()).chain(children) {
            if !preserved.contains(&value) {
                preserved.push(value);
            }
        }
    }
    profile.metadata.fields = fields;
    profile.metadata.preserve_fields = preserved;
    (profile.metadata.fields != before.0) || (profile.metadata.preserve_fields != before.1)
}

/// Which scripts a normalize compiles.
enum Compile<'a> {
    All,
    None,
    /// Only scripts that are new or whose source differs from these.
    ChangedFrom(&'a LibraryManagement),
}

impl Compile<'_> {
    fn naming(&self, script: &NamingScript) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::ChangedFrom(current) => !current
                .naming_scripts
                .iter()
                .any(|stored| stored.id == script.id && stored.source == script.source),
        }
    }

    fn tagging(&self, script: &TaggingScript) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::ChangedFrom(current) => !current
                .tagging_scripts
                .iter()
                .any(|stored| stored.id == script.id && stored.source == script.source),
        }
    }

    fn path_rule_condition(
        &self,
        profile_id: &str,
        rule: &droppedneedle_kernel::runtime_config::sections::PathRule,
    ) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::ChangedFrom(current) => {
                !current
                    .profiles
                    .iter()
                    .find(|profile| profile.id == profile_id)
                    .is_some_and(|profile| {
                        profile.organization.path_rules.iter().any(|stored| {
                            stored.id == rule.id && stored.condition == rule.condition
                        })
                    })
            }
        }
    }

    fn path_rule_template(
        &self,
        profile_id: &str,
        rule: &droppedneedle_kernel::runtime_config::sections::PathRule,
    ) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::ChangedFrom(current) => !current
                .profiles
                .iter()
                .find(|profile| profile.id == profile_id)
                .is_some_and(|profile| {
                    profile
                        .organization
                        .path_rules
                        .iter()
                        .any(|stored| stored.id == rule.id && stored.template == rule.template)
                }),
        }
    }

    fn path_rule_multi_disc_template(
        &self,
        profile_id: &str,
        rule: &droppedneedle_kernel::runtime_config::sections::PathRule,
    ) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::ChangedFrom(current) => !current
                .profiles
                .iter()
                .find(|profile| profile.id == profile_id)
                .is_some_and(|profile| {
                    profile.organization.path_rules.iter().any(|stored| {
                        stored.id == rule.id
                            && stored.multi_disc_template == rule.multi_disc_template
                    })
                }),
        }
    }
}

/// Normalize, validate, and populate deterministic derived revisions, for
/// an import: every script is compiled. Errors are caller faults (400)
/// with the v2 messages.
pub fn normalize(settings: &mut LibraryManagement) -> Result<(), SettingsError> {
    normalize_with(settings, Compile::All)
}

/// Normalize settings read back from the store. Scripts are not compiled:
/// a stored script the compiler refuses is kept, and fails per item at
/// preview rather than failing the whole read.
pub(super) fn normalize_stored(settings: &mut LibraryManagement) -> Result<(), SettingsError> {
    normalize_with(settings, Compile::None)
}

/// Normalize a save against the current settings. Only new and edited
/// scripts are compiled: one stored earlier that the compiler refuses
/// does not block an unrelated save, and keeps failing per item.
pub(super) fn normalize_changes(
    settings: &mut LibraryManagement,
    current: &LibraryManagement,
) -> Result<(), SettingsError> {
    normalize_with(settings, Compile::ChangedFrom(current))
}

fn normalize_with(
    settings: &mut LibraryManagement,
    compile: Compile<'_>,
) -> Result<(), SettingsError> {
    complete_fields(settings);
    if settings.schema_version != MANAGEMENT_SCHEMA_VERSION {
        return Err(invalid("Unsupported Library Management settings version."));
    }
    if settings.preset_catalog_version < 0
        || settings.preset_catalog_version > PRESET_CATALOG_VERSION
    {
        return Err(invalid(
            "Unsupported Library Management preset catalog version.",
        ));
    }
    if settings.undo_retention_days < 1 || settings.undo_retention_days > 3650 {
        return Err(invalid("Undo retention must be between 1 and 3650 days."));
    }
    if settings.preview_retention_hours < 1 || settings.preview_retention_hours > 168 {
        return Err(invalid(
            "Preview retention must be between 1 and 168 hours.",
        ));
    }

    let mut script_ids: BTreeSet<String> = BTreeSet::new();
    let mut script_names: BTreeSet<String> = BTreeSet::new();
    for script in &mut settings.naming_scripts {
        validate_uuid(&script.id, "Naming script ID")?;
        if !script_ids.insert(script.id.clone()) {
            return Err(invalid("Every naming script needs a unique ID."));
        }
        script.name = validate_name(&script.name, "Naming script")?;
        if !script_names.insert(script.name.to_lowercase()) {
            return Err(invalid("Every naming script needs a unique name."));
        }
        script.source = validate_script_source(&script.source, &script.name)?;
        if compile.naming(script) {
            validate_naming_language(&script.source, &script.name)?;
        }
        script.revision = naming_script_revision(script);
    }
    let mut tagging_ids: BTreeSet<String> = BTreeSet::new();
    let mut tagging_names: BTreeSet<String> = BTreeSet::new();
    for script in &mut settings.tagging_scripts {
        validate_uuid(&script.id, "Tagging script ID")?;
        if !tagging_ids.insert(script.id.clone()) {
            return Err(invalid("Every tagging script needs a unique ID."));
        }
        script.name = validate_name(&script.name, "Tagging script")?;
        if !tagging_names.insert(script.name.to_lowercase()) {
            return Err(invalid("Every tagging script needs a unique name."));
        }
        script.source = validate_script_source(&script.source, &script.name)?;
        if compile.tagging(script) {
            validate_tagging_language(&script.source, &script.name)?;
        }
        script.revision = tagging_script_revision(script);
    }

    let mut profile_ids: BTreeSet<String> = BTreeSet::new();
    let mut profile_names: BTreeSet<String> = BTreeSet::new();
    for profile in &mut settings.profiles {
        validate_uuid(&profile.id, "Profile ID")?;
        if !profile_ids.insert(profile.id.clone()) {
            return Err(invalid(
                "Every Library Management profile needs a unique ID.",
            ));
        }
        profile.name = validate_name(&profile.name, "Library Management profile")?;
        if !profile_names.insert(profile.name.to_lowercase()) {
            return Err(invalid(
                "Every Library Management profile needs a unique name.",
            ));
        }
        validate_profile_blocks(profile, &script_ids, &tagging_ids, &compile)?;
        profile.revision = profile_revision(profile);
    }

    if settings.default_profile_id.is_empty() || !profile_ids.contains(&settings.default_profile_id)
    {
        return Err(invalid(
            "The default Library Management profile does not exist.",
        ));
    }

    let mut assignment_roots: BTreeSet<String> = BTreeSet::new();
    for assignment in &mut settings.root_assignments {
        if assignment.root_id.trim().is_empty()
            || !assignment_roots.insert(assignment.root_id.clone())
        {
            return Err(invalid(
                "Every root can have only one management assignment.",
            ));
        }
        if !assignment.automatic_scan_discovered {
            assignment.automatic_custom_editions = false;
        }
        if let Some(profile_id) = &assignment.profile_id
            && !profile_ids.contains(profile_id)
        {
            return Err(invalid("A root assignment references an unknown profile."));
        }
        if let Some(overrides) = &assignment.overrides {
            if let Some(script_id) = &overrides.naming_script_id
                && !script_ids.contains(script_id)
            {
                return Err(invalid(
                    "A root override references an unknown naming script.",
                ));
            }
            if overrides.multi_disc_naming_mode == MultiDiscNamingMode::Script {
                match &overrides.multi_disc_naming_script_id {
                    Some(script_id) if script_ids.contains(script_id) => {}
                    _ => {
                        return Err(invalid(
                            "A root multi-disc script override references an unknown naming script.",
                        ));
                    }
                }
            } else if overrides.multi_disc_naming_script_id.is_some() {
                return Err(invalid(
                    "A root multi-disc script ID is allowed only in selected-script mode.",
                ));
            }
        }
    }

    settings.naming_scripts.sort_by(|a, b| a.id.cmp(&b.id));
    settings.tagging_scripts.sort_by(|a, b| a.id.cmp(&b.id));
    settings.profiles.sort_by(|a, b| a.id.cmp(&b.id));
    settings
        .root_assignments
        .sort_by(|a, b| a.root_id.cmp(&b.root_id));
    Ok(())
}

fn validate_uuid(value: &str, label: &str) -> Result<(), SettingsError> {
    if uuid::Uuid::parse_str(value).is_err() {
        return Err(invalid(&format!("{label} must be a valid UUID.")));
    }
    Ok(())
}

/// Collapse whitespace; names are 1-120 chars.
fn validate_name(value: &str, label: &str) -> Result<String, SettingsError> {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return Err(invalid(&format!("{label} needs a name.")));
    }
    if normalized.len() > 120 {
        return Err(invalid(&format!("{label} name is too long.")));
    }
    Ok(normalized)
}

/// Strip trailing whitespace; sources are non-empty, NUL-free, capped.
fn validate_script_source(source: &str, label: &str) -> Result<String, SettingsError> {
    let normalized = source.trim_end().to_owned();
    if normalized.is_empty() {
        return Err(invalid(&format!("{label} needs source text.")));
    }
    if normalized.contains('\x00') || normalized.len() > 32_768 {
        return Err(invalid(&format!("{label} source is invalid or too long.")));
    }
    Ok(normalized)
}

pub(crate) const MAX_GENRE_LIST_ITEMS: usize = 2_000;
pub(crate) const MAX_GENRE_ALIASES: usize = 5_000;
pub(crate) const MAX_GENRE_TARGETS_PER_ALIAS: usize = 10;
pub(crate) const MAX_GENRE_NAME_CHARS: usize = 120;

/// Enforce rule list size limits before compiling untrusted draft genre settings.
pub(crate) fn validate_genre_limits(
    genres: &droppedneedle_kernel::runtime_config::sections::GenreManagementSettings,
) -> Result<(), SettingsError> {
    if genres.allowlist.len() > MAX_GENRE_LIST_ITEMS
        || genres.denylist.len() > MAX_GENRE_LIST_ITEMS
        || genres.aliases.len() > MAX_GENRE_ALIASES
        || genres.preferred_casing.len() > MAX_GENRE_LIST_ITEMS
    {
        return Err(invalid("A genre rule list is too large."));
    }
    if genres
        .aliases
        .iter()
        .any(|alias| alias.targets.len() > MAX_GENRE_TARGETS_PER_ALIAS)
    {
        return Err(invalid(
            "A genre alias cannot map to more than 10 target genres.",
        ));
    }
    Ok(())
}

fn normalize_unique_strings(
    values: Vec<String>,
    label: &str,
) -> Result<Vec<String>, SettingsError> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in values {
        let value = raw.trim().to_owned();
        if value.is_empty() {
            return Err(invalid(&format!("{label} cannot contain an empty value.")));
        }
        if !seen.insert(value.to_lowercase()) {
            return Err(invalid(&format!("{label} cannot contain duplicates.")));
        }
        out.push(value);
    }
    Ok(out)
}

fn validate_sidecar_pattern(pattern: &str) -> Result<String, SettingsError> {
    let value = pattern.trim().to_owned();
    if value.is_empty() || value.contains('\\') || value.starts_with('/') {
        return Err(invalid(&format!(
            "Sidecar pattern must stay inside the album directory: {pattern}"
        )));
    }
    if value
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid(&format!(
            "Sidecar pattern must stay inside the album directory: {pattern}"
        )));
    }
    Ok(value)
}

fn validate_artwork_pattern(pattern: &str) -> Result<String, SettingsError> {
    let value = pattern.trim().to_owned();
    if value.is_empty()
        || matches!(value.as_str(), "*" | "**" | "**/*")
        || value.contains('\\')
        || value.starts_with('/')
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid(&format!(
            "Artwork pattern must stay inside the album directory: {pattern}"
        )));
    }
    Ok(value)
}

fn validate_profile_blocks(
    profile: &mut LibraryManagementProfile,
    script_ids: &BTreeSet<String>,
    tagging_ids: &BTreeSet<String>,
    compile: &Compile<'_>,
) -> Result<(), SettingsError> {
    let mut field_names = BTreeSet::new();
    for field in &mut profile.metadata.fields {
        if field.mode == FieldMode::Preserve {
            field.mode = FieldMode::Disabled;
        }
        if field.mode != FieldMode::Replace {
            field.clear_when_canonical_missing = false;
        }
        let Some(spec) = managed_field(&field.field) else {
            return Err(invalid(&format!("Unknown managed field: {}", field.field)));
        };
        if !field_names.insert(field.field.clone()) {
            return Err(invalid(&format!(
                "Managed field is configured twice: {}",
                field.field
            )));
        }
        if field.mode == FieldMode::Merge && !spec.mergeable {
            return Err(invalid(&format!(
                "Managed field does not support merge: {}",
                field.field
            )));
        }
    }
    profile.metadata.preserve_fields = normalize_unique_strings(
        std::mem::take(&mut profile.metadata.preserve_fields),
        "Preserved fields",
    )?;
    if profile.metadata.preserve_fields.len() > 100 {
        return Err(invalid("A profile has too many preserved fields."));
    }
    if profile
        .metadata
        .preserve_fields
        .iter()
        .any(|value| value.contains('\x00') || value.len() > 255)
    {
        return Err(invalid("A preserved field name is invalid."));
    }
    profile.metadata.artist_credits.preferred_locales = normalize_unique_strings(
        std::mem::take(&mut profile.metadata.artist_credits.preferred_locales),
        "Preferred locales",
    )?;
    if profile
        .metadata
        .tagging_script_ids
        .iter()
        .any(|value| !tagging_ids.contains(value))
    {
        return Err(invalid("A profile references an unknown tagging script."));
    }
    if profile
        .metadata
        .tagging_script_ids
        .iter()
        .collect::<BTreeSet<_>>()
        .len()
        != profile.metadata.tagging_script_ids.len()
    {
        return Err(invalid("A profile cannot attach a tagging script twice."));
    }

    let genres = &mut profile.genres;
    if genres.maximum_count < 1 || genres.maximum_count > 100 {
        return Err(invalid("Maximum genre count must be between 1 and 100."));
    }
    if genres.musicbrainz_minimum_count < 0 || genres.musicbrainz_minimum_count > 1_000_000 {
        return Err(invalid("MusicBrainz genre threshold is invalid."));
    }
    if genres.listenbrainz_minimum_count < 0 || genres.listenbrainz_minimum_count > 1_000_000 {
        return Err(invalid("ListenBrainz genre threshold is invalid."));
    }
    if genres.sources.iter().collect::<BTreeSet<_>>().len() != genres.sources.len() {
        return Err(invalid("Genre sources cannot contain duplicates."));
    }
    let lenient_stored = matches!(compile, Compile::None);
    genres.allowlist =
        normalize_unique_strings(std::mem::take(&mut genres.allowlist), "Genre allowlist")?;
    genres.denylist =
        normalize_unique_strings(std::mem::take(&mut genres.denylist), "Genre denylist")?;
    genres.preferred_casing = normalize_unique_strings(
        std::mem::take(&mut genres.preferred_casing),
        "Preferred genre casing",
    )?;
    if genres.allowlist.len() > MAX_GENRE_LIST_ITEMS
        || genres.denylist.len() > MAX_GENRE_LIST_ITEMS
        || genres.aliases.len() > MAX_GENRE_ALIASES
        || genres.preferred_casing.len() > MAX_GENRE_LIST_ITEMS
    {
        return Err(invalid("A genre rule list is too large."));
    }
    if !lenient_stored
        && (genres
            .allowlist
            .iter()
            .chain(genres.denylist.iter())
            .chain(genres.preferred_casing.iter())
            .any(|value| value.contains('\x00') || value.chars().count() > MAX_GENRE_NAME_CHARS))
    {
        return Err(invalid(
            "A genre name is invalid or longer than 120 characters.",
        ));
    }
    let mut alias_sources = BTreeSet::new();
    let mut normalized_aliases = Vec::with_capacity(genres.aliases.len());
    for mut alias in std::mem::take(&mut genres.aliases) {
        alias.source = alias.source.trim().to_owned();
        alias.target = alias.target.trim().to_owned();
        let has_blank_target = alias.targets.iter().any(|value| value.trim().is_empty());
        if !lenient_stored && has_blank_target {
            return Err(invalid(
                "Genre alias targets cannot contain an empty value.",
            ));
        }
        let raw_targets: Vec<String> = alias
            .targets
            .into_iter()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .collect();
        let candidates = if raw_targets.is_empty() {
            if alias.target.is_empty() {
                Vec::new()
            } else {
                vec![alias.target.clone()]
            }
        } else {
            if !lenient_stored && !alias.target.is_empty() && alias.target != raw_targets[0] {
                return Err(invalid(
                    "Genre alias target conflicts with the first entry in targets.",
                ));
            }
            raw_targets
        };
        if alias.source.is_empty() || candidates.is_empty() {
            return Err(invalid("Genre aliases need a source and target."));
        }
        if !lenient_stored
            && (alias.source.contains('\x00')
                || alias.source.chars().count() > 120
                || candidates
                    .iter()
                    .any(|value| value.contains('\x00') || value.chars().count() > 120))
        {
            return Err(invalid(
                "Genre alias labels must be at most 120 characters and contain no NUL bytes.",
            ));
        }
        let mut seen_targets = BTreeSet::new();
        let mut clean = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let folded_target = crate::management::genre::fold(&candidate);
            if folded_target.is_empty() {
                continue;
            }
            if seen_targets.insert(folded_target) {
                clean.push(candidate);
            }
        }
        if clean.is_empty() {
            return Err(invalid("Genre aliases need a source and target."));
        }
        if !lenient_stored && clean.len() > 10 {
            return Err(invalid("A genre alias can map to at most 10 targets."));
        }
        alias.target = clean[0].clone();
        alias.targets = if clean.len() > 1 { clean } else { Vec::new() };
        let folded_source = crate::management::genre::fold(&alias.source);
        if folded_source.is_empty() {
            return Err(invalid("Genre aliases need a source and target."));
        }
        if !alias_sources.insert(folded_source) {
            if lenient_stored {
                // Keep-first dedupe for legacy DB rows so boot never fails on stored collisions.
                continue;
            }
            return Err(invalid("Genre alias sources must be unique."));
        }
        normalized_aliases.push(alias);
    }
    genres.aliases = normalized_aliases;

    let artwork = &mut profile.artwork;
    if artwork.local_file_patterns.len() > 100 {
        return Err(invalid("A profile has too many local artwork patterns."));
    }
    artwork.local_file_patterns = std::mem::take(&mut artwork.local_file_patterns)
        .into_iter()
        .map(|pattern| validate_artwork_pattern(&pattern))
        .collect::<Result<Vec<_>, _>>()?;
    if artwork
        .local_file_patterns
        .iter()
        .map(|value| value.to_lowercase())
        .collect::<BTreeSet<_>>()
        .len()
        != artwork.local_file_patterns.len()
    {
        return Err(invalid("Local artwork patterns cannot contain duplicates."));
    }
    if [artwork.embedded_maximum_size, artwork.external_maximum_size]
        .iter()
        .any(|value| *value < 0 || *value > 20_000)
    {
        return Err(invalid(
            "Artwork dimensions must be between 0 and 20000 pixels.",
        ));
    }
    let lyrics = &profile.enrichment.lyrics;
    if lyrics.enabled && !(lyrics.write_plain || lyrics.write_synced) {
        return Err(invalid("Enabled lyrics need at least one output format."));
    }

    let profile_id = profile.id.clone();
    let organization = &mut profile.organization;
    if !script_ids.contains(&organization.naming_script_id) {
        return Err(invalid("A profile references an unknown naming script."));
    }
    if let Some(script_id) = &organization.multi_disc_naming_script_id
        && !script_ids.contains(script_id)
    {
        return Err(invalid(
            "A profile references an unknown multi-disc naming script.",
        ));
    }
    if organization.path_rules.len() > 100 {
        return Err(invalid("A profile has too many path rules."));
    }
    let mut rule_ids = BTreeSet::new();
    for rule in &mut organization.path_rules {
        rule.id = rule.id.trim().to_owned();
        if rule.id.is_empty() || rule.id.len() > 120 || rule.id.contains('\x00') {
            return Err(invalid("Every path rule needs a valid ID."));
        }
        if !rule_ids.insert(rule.id.clone()) {
            return Err(invalid("Every path rule in a profile needs a unique ID."));
        }
        rule.label = validate_name(&rule.label, "Path rule")?;
        let condition_label = format!("Path rule \"{}\"", rule.label);
        rule.condition = validate_script_source(&rule.condition, &condition_label)?;
        rule.template = validate_script_source(&rule.template, &condition_label)?;
        rule.multi_disc_template = rule
            .multi_disc_template
            .take()
            .filter(|source| !source.trim().is_empty());
        if let Some(source) = &mut rule.multi_disc_template {
            *source = validate_script_source(source, &condition_label)?;
        }
        if compile.path_rule_condition(&profile_id, rule) {
            super::script::validate_path_rule_condition(&rule.condition, &condition_label)?;
        }
        if compile.path_rule_template(&profile_id, rule) {
            validate_naming_language(&rule.template, &condition_label)?;
        }
        if compile.path_rule_multi_disc_template(&profile_id, rule)
            && let Some(source) = &rule.multi_disc_template
        {
            validate_naming_language(source, &condition_label)?;
        }
    }
    if organization.sidecar_patterns.len() > 100 {
        return Err(invalid("A profile has too many sidecar patterns."));
    }
    organization.sidecar_patterns = std::mem::take(&mut organization.sidecar_patterns)
        .into_iter()
        .map(|pattern| validate_sidecar_pattern(&pattern))
        .collect::<Result<Vec<_>, _>>()?;
    if organization
        .sidecar_patterns
        .iter()
        .collect::<BTreeSet<_>>()
        .len()
        != organization.sidecar_patterns.len()
    {
        return Err(invalid("Sidecar patterns cannot contain duplicates."));
    }
    validate_path_compatibility(&organization.compatibility)?;
    Ok(())
}

/// Check path compatibility limits and separator replacement.
pub(crate) fn validate_path_compatibility(
    compatibility: &PathCompatibilitySettings,
) -> Result<(), SettingsError> {
    if compatibility.separator_replacement.chars().count() != 1
        || matches!(
            compatibility.separator_replacement.as_str(),
            "/" | "\\" | "\x00" | "."
        )
    {
        return Err(invalid(
            "Path separator replacement must be one safe character.",
        ));
    }
    if compatibility.maximum_component_length < 1 || compatibility.maximum_component_length > 255 {
        return Err(invalid(
            "Maximum path component length must be between 1 and 255.",
        ));
    }
    if compatibility.maximum_path_length < 64 || compatibility.maximum_path_length > 32_767 {
        return Err(invalid("Maximum path length must be between 64 and 32767."));
    }
    Ok(())
}

/// Built-in presets keep their identity: a stored preset profile cannot
/// be deleted or change its origin, and a new profile cannot claim one.
pub fn validate_preset_provenance(
    current: &LibraryManagement,
    proposed: &LibraryManagement,
) -> Result<(), SettingsError> {
    let current_by_id: BTreeMap<&str, &LibraryManagementProfile> = current
        .profiles
        .iter()
        .map(|profile| (profile.id.as_str(), profile))
        .collect();
    let proposed_by_id: BTreeMap<&str, &LibraryManagementProfile> = proposed
        .profiles
        .iter()
        .map(|profile| (profile.id.as_str(), profile))
        .collect();
    for profile in &current.profiles {
        match proposed_by_id.get(profile.id.as_str()) {
            None if profile.preset_origin.is_some() => {
                return Err(invalid(
                    "Built-in Library Management presets cannot be deleted.",
                ));
            }
            Some(candidate) if candidate.preset_origin != profile.preset_origin => {
                return Err(invalid(
                    "Library Management preset identity cannot be changed.",
                ));
            }
            _ => {}
        }
    }
    if proposed.profiles.iter().any(|profile| {
        !current_by_id.contains_key(profile.id.as_str()) && profile.preset_origin.is_some()
    }) {
        return Err(invalid(
            "Library Management preset identity cannot be assigned to a custom profile.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::settings::initial_settings;
    use droppedneedle_kernel::runtime_config::sections::PathRule;

    #[test]
    fn path_rule_multi_disc_template_normalizes_blank_and_respects_changed_from() {
        let mut settings = initial_settings();
        let profile_id = settings.default_profile_id.clone();
        settings.profiles[0].organization.path_rules = vec![PathRule {
            id: "rule-live".to_owned(),
            label: "Live".to_owned(),
            condition: "contains(secondary_release_types, \"Live\")".to_owned(),
            template: "Live/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
            multi_disc_template: Some("   \t ".to_owned()),
        }];

        // `normalize_stored` strips whitespace-only `multi_disc_template` to `None`.
        let mut stored = settings.clone();
        normalize_stored(&mut stored).expect("stored normalizes");
        let stored_profile = stored
            .profiles
            .iter()
            .find(|p| p.id == settings.profiles[0].id)
            .expect("profile");
        assert_eq!(
            stored_profile.organization.path_rules[0].multi_disc_template,
            None
        );

        // `normalize` strips whitespace-only `multi_disc_template` to `None`.
        normalize(&mut settings).expect("normalize succeeds");
        let prof = settings
            .profiles
            .iter()
            .find(|p| p.id == stored_profile.id)
            .expect("profile");
        assert_eq!(prof.organization.path_rules[0].multi_disc_template, None);

        // Invalid `multi_disc_template` is rejected on `normalize` and on `normalize_changes` when edited.
        let mut bad = settings.clone();
        bad.profiles
            .iter_mut()
            .find(|p| p.id == profile_id)
            .expect("default profile")
            .organization
            .path_rules = vec![PathRule {
            id: "rule-bad".to_owned(),
            label: "Bad".to_owned(),
            condition: "is_multi_disc".to_owned(),
            template: "{albumartist}/{title}.{ext}".to_owned(),
            multi_disc_template: Some("{albumartist}/{no_such_var}.{ext}".to_owned()),
        }];
        let err = normalize(&mut bad.clone()).expect_err("unknown var rejected");
        assert!(err.to_string().contains("no_such_var"), "{err}");
        let err = normalize_changes(&mut bad.clone(), &settings)
            .expect_err("edited invalid multi_disc_template rejected");
        assert!(err.to_string().contains("no_such_var"), "{err}");

        // Unchanged invalid stored `multi_disc_template` does not block unrelated saves.
        let mut unrelated = bad.clone();
        unrelated.undo_retention_days = 14;
        normalize_changes(&mut unrelated, &bad)
            .expect("unchanged stored multi_disc_template is not recompiled");
    }
}
