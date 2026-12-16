//! Library Management settings: profiles, presets, naming and tagging
//! scripts, revisions, impact classification, activation health, and
//! profile sharing.
//!
//! The profile service over the `library_management` section and
//! works on the section types directly. All content revisions (settings,
//! profile, script, naming-policy) hash byte-compatibly with v2
//! (ASCII-escaped canonical JSON), so migrated activations and CAS tokens
//! keep working. Golden vectors minted from v2 pin this in the settings
//! tests.
//!
//! Scripts are validated by compiling them with `management::script`, the
//! compiler management runs them with, then checking the settings rules
//! (path shape, known variables and targets, append gates) over the
//! result. Imports compile every script and saves compile new and edited
//! ones; a stored script the compiler refuses is kept and fails per item.

use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
pub(crate) use normalize::validate_path_compatibility;
pub use normalize::{
    complete_fields, migration_carry, migration_carry_with_roots, normalize,
    validate_preset_provenance,
};
pub(crate) use script::{
    LanguageFault, check_naming_language, check_tagging_language, compile_checked_naming,
    compile_checked_path_rule_condition, naming_variables, tagging_variables,
    validate_naming_language, validate_path_rule_condition,
};

mod activation;
mod bundle;
mod impact;
mod normalize;
mod presets;
mod retired;
mod revision;
mod script;
pub mod service;

pub use activation::{
    ActivationHealth, activation_health, activation_is_current, activation_is_current_for_root,
    migration_carry_applies_for_root, pin_naming_scripts, pin_profile, validate_root_assignments,
};
pub use bundle::{
    EncodedProfileBundle, MAX_MANAGEMENT_NAME_LENGTH, MAX_PROFILE_BUNDLE_BYTES,
    MAX_PROFILE_SHARE_CODE_CHARS, MaterializedProfileBundle, PROFILE_BUNDLE_FORMAT,
    PROFILE_BUNDLE_MIME_TYPE, PROFILE_BUNDLE_VERSION, PROFILE_PREVIEW_NAMESPACE,
    PROFILE_SHARE_CODE_PREFIX, ParsedProfileBundle, PortableDocument, PortablePayload,
    PortableProfile, PortableScript, ProfileImportWarning, export_profile_bundle,
    materialize_profile_bundle, parse_profile_bundle, preview_materialized_profile,
    profile_aspects, profile_bundle_filename, profile_import_warnings, resolve_import_names,
    unique_import_name,
};
pub use impact::{
    ChangeImpact, DriftKind, active_automatic, classify, classify_assignment_drift, classify_drift,
    classify_overrides_drift, scope_payload,
};
pub use presets::{
    COMPLETE_LIBRARY_ORGANIZER_PROFILE_ID, EVERYTHING_PROFILE_ID, LEGACY_DEFAULT_SIDECAR_PATTERNS,
    LegacyConversion, MANAGED_FIELDS, MANAGEMENT_SCHEMA_VERSION, ManagedFieldSpec,
    NAMES_AND_FOLDERS_PROFILE_ID, NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
    PICARD_MULTI_DISC_NAMING_SCRIPT_ID, PICARD_MULTI_DISC_NAMING_SOURCE, PICARD_NAMING_SCRIPT_ID,
    PICARD_ORGANIZER_PRESET_VERSION, PICARD_ORGANIZER_PROFILE_ID, PICARD_STANDARD_NAMING_SOURCE,
    PRESET_CATALOG_VERSION, PRESET_DIFF_GROUPS, PresetDiff, TAG_FILES_ONLY_PROFILE_ID,
    complete_library_organizer_profile, current_picard_preset_scripts, everything_profile,
    initial_settings, legacy_template_to_script, managed_field, migrate_presets,
    names_and_folders_profile, names_folders_and_missing_tags_profile,
    picard_style_organizer_profile, preset_diff, preset_profile_for_origin,
    sidecar_default_history, tag_files_only_profile, unique_preset_name,
};
pub use revision::{
    naming_policy_revision, naming_script_revision, profile_revision, settings_revision,
    tagging_script_revision,
};

/// A caller fault with a v2 message (400).
fn invalid(message: &str) -> SettingsError {
    SettingsError::InvalidInput {
        message: message.to_owned(),
    }
}
