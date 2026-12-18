//! Effective profiles per root, activation pins, and activation health.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::impact::active_automatic;
use super::invalid;
use super::revision::{naming_policy_revision, profile_revision};
use droppedneedle_kernel::runtime_config::secret_sections::{LibraryRoot, TypedLibrary};
use droppedneedle_kernel::runtime_config::sections::{
    LibraryManagement, LibraryManagementProfile, LibraryManagementRootAssignment,
    MultiDiscNamingMode, NamingScript,
};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;

/// Pin a profile for one root: overlay the assignment overrides onto a
/// detached copy of the assigned profile (the default profile when none
/// is assigned). Unknown override script ids fail closed (the dry run
/// cannot run against a script that does not exist).
pub fn pin_profile(
    settings: &LibraryManagement,
    assignment: &LibraryManagementRootAssignment,
) -> Result<LibraryManagementProfile, SettingsError> {
    let profile_id = assignment
        .profile_id
        .as_deref()
        .unwrap_or(&settings.default_profile_id);
    let mut profile = settings
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .cloned()
        .ok_or_else(|| invalid(&format!("Assigned profile does not exist: {profile_id}")))?;
    let Some(overrides) = &assignment.overrides else {
        return Ok(profile);
    };
    if let Some(enabled) = overrides.metadata_enabled {
        profile.metadata.enabled = enabled;
    }
    if let Some(enabled) = overrides.genres_enabled {
        profile.genres.enabled = enabled;
    }
    if let Some(enabled) = overrides.embedded_artwork_enabled {
        profile.artwork.embedded_enabled = enabled;
    }
    if let Some(enabled) = overrides.external_artwork_enabled {
        profile.artwork.external_enabled = enabled;
    }
    if let Some(enabled) = overrides.rename_enabled {
        profile.organization.rename_enabled = enabled;
    }
    if let Some(enabled) = overrides.move_enabled {
        profile.organization.move_enabled = enabled;
    }
    if let Some(move_sidecars) = overrides.move_sidecars {
        profile.organization.move_sidecars = move_sidecars;
    }
    if let Some(script_id) = &overrides.naming_script_id {
        if !settings
            .naming_scripts
            .iter()
            .any(|script| &script.id == script_id)
        {
            return Err(invalid(&format!(
                "Override naming script does not exist: {script_id}"
            )));
        }
        profile.organization.naming_script_id = script_id.clone();
    }
    match overrides.multi_disc_naming_mode {
        MultiDiscNamingMode::Inherit => {}
        MultiDiscNamingMode::Standard => {
            profile.organization.multi_disc_naming_script_id = None;
        }
        MultiDiscNamingMode::Script => {
            let Some(script_id) = &overrides.multi_disc_naming_script_id else {
                return Err(invalid(
                    "A root multi-disc script override references an unknown naming script.",
                ));
            };
            if !settings
                .naming_scripts
                .iter()
                .any(|script| &script.id == script_id)
            {
                return Err(invalid(
                    "A root multi-disc script override references an unknown naming script.",
                ));
            }
            profile.organization.multi_disc_naming_script_id = Some(script_id.clone());
        }
    }
    Ok(profile)
}

/// Resolve the naming scripts a pinned profile needs: (standard,
/// multi-disc-or-None). Unknown ids fail closed.
pub fn pin_naming_scripts(
    settings: &LibraryManagement,
    effective: &LibraryManagementProfile,
) -> Result<(NamingScript, Option<NamingScript>), SettingsError> {
    let standard = settings
        .naming_scripts
        .iter()
        .find(|script| script.id == effective.organization.naming_script_id)
        .cloned()
        .ok_or_else(|| {
            invalid(&format!(
                "Naming script does not exist: {}",
                effective.organization.naming_script_id
            ))
        })?;
    let multi_disc = match &effective.organization.multi_disc_naming_script_id {
        None => None,
        Some(script_id) => Some(
            settings
                .naming_scripts
                .iter()
                .find(|script| &script.id == script_id)
                .cloned()
                .ok_or_else(|| {
                    invalid(&format!(
                        "Multi-disc naming script does not exist: {script_id}"
                    ))
                })?,
        ),
    };
    Ok((standard, multi_disc))
}

/// Whether an assignment's saved activation is current: the effective
/// profile revision, naming policy, and library policy all match the
/// pins, and the dry-run proof (preview token, hash, confirmation) is
/// present.
pub fn activation_is_current(
    settings: &LibraryManagement,
    assignment: &LibraryManagementRootAssignment,
    library_policy_revision: &str,
) -> bool {
    activation_is_current_for_root(settings, assignment, None, library_policy_revision)
}

/// Like [`activation_is_current`], accepting either the per-root policy
/// revision (`root_policy_revision`) or the legacy global
/// `library_policy_revision` so existing activations survive upgrades while
/// edits to unrelated roots never stale this root.
pub fn activation_is_current_for_root(
    settings: &LibraryManagement,
    assignment: &LibraryManagementRootAssignment,
    root_policy_revision: Option<&str>,
    library_policy_revision: &str,
) -> bool {
    let (Some(pinned_profile), Some(pinned_naming), Some(pinned_policy)) = (
        assignment.activation_profile_revision.as_deref(),
        assignment.activation_naming_policy_revision.as_deref(),
        assignment.activation_policy_revision.as_deref(),
    ) else {
        return false;
    };
    let policy_matches = root_policy_revision.is_some_and(|root_rev| pinned_policy == root_rev)
        || pinned_policy == library_policy_revision;
    if !policy_matches {
        return false;
    }
    if assignment
        .activation_preview_token
        .as_deref()
        .unwrap_or_default()
        .is_empty()
        || assignment
            .activation_preview_hash
            .as_deref()
            .unwrap_or_default()
            .is_empty()
        || assignment.activation_confirmed_at.is_none()
    {
        return false;
    }
    let Ok(effective) = pin_profile(settings, assignment) else {
        return false;
    };
    let mut detached = effective;
    detached.revision = profile_revision(&detached);
    if detached.revision != pinned_profile {
        return false;
    }
    let Ok((standard, multi_disc)) = pin_naming_scripts(settings, &detached) else {
        return false;
    };
    naming_policy_revision(&standard, multi_disc.as_ref()) == pinned_naming
}

/// Whether a default-only migration is the sole activation drift for a root:
/// the stored profile carries the current project defaults and the activation
/// is current for that same effective profile with a historical default list
/// substituted back in. Read-only: pins converge on the next confirmed dry run.
pub fn migration_carry_applies_for_root(
    settings: &LibraryManagement,
    assignment: &LibraryManagementRootAssignment,
    root_policy_revision: Option<&str>,
    library_policy_revision: &str,
) -> bool {
    let Ok(effective) = pin_profile(settings, assignment) else {
        return false;
    };
    // The historical substitution must reproduce the pinned profile
    // revision exactly; the naming/policy pins are unchanged.
    crate::management::profile::pre_migration_revisions(&effective)
        .iter()
        .any(|revision| assignment.activation_profile_revision.as_deref() == Some(revision))
        && activation_pins_match_except_profile(
            settings,
            assignment,
            root_policy_revision,
            library_policy_revision,
        )
}

fn activation_pins_match_except_profile(
    settings: &LibraryManagement,
    assignment: &LibraryManagementRootAssignment,
    root_policy_revision: Option<&str>,
    library_policy_revision: &str,
) -> bool {
    let (Some(pinned_naming), Some(pinned_policy)) = (
        assignment.activation_naming_policy_revision.as_deref(),
        assignment.activation_policy_revision.as_deref(),
    ) else {
        return false;
    };
    let policy_matches = root_policy_revision.is_some_and(|root_rev| pinned_policy == root_rev)
        || pinned_policy == library_policy_revision;
    if !policy_matches {
        return false;
    }
    if assignment
        .activation_preview_token
        .as_deref()
        .unwrap_or_default()
        .is_empty()
        || assignment
            .activation_preview_hash
            .as_deref()
            .unwrap_or_default()
            .is_empty()
        || assignment.activation_confirmed_at.is_none()
    {
        return false;
    }
    let Ok(effective) = pin_profile(settings, assignment) else {
        return false;
    };
    let Ok((standard, multi_disc)) = pin_naming_scripts(settings, &effective) else {
        return false;
    };
    naming_policy_revision(&standard, multi_disc.as_ref()) == pinned_naming
}

/// Dry-run activation health: stale roots (saved activation no longer
/// matches) and blocked roots (no dry run could help).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[schema(as = LibraryManagementActivationHealthResponse)]
pub struct ActivationHealth {
    /// Active roots whose activation no longer matches.
    pub stale_root_ids: Vec<String>,
    /// Active roots no dry run could help.
    pub blocked_root_ids: Vec<String>,
    /// Policy error, set only with a non-empty `blocked_root_ids`.
    pub blocked_reason: Option<String>,
}

/// Validate every root assignment against the library policy: the
/// policy resolves, every assignment names a known root, and every
/// active root is an available writable directory. An assignment `stored`
/// already holds for a folder that was removed is skipped, since it does
/// nothing and only a save drops it (see [`drop_gone_root_assignments`]);
/// one that names an unknown folder for the first time is refused.
/// Returns the resolved policy revision.
pub fn validate_root_assignments(
    settings: &LibraryManagement,
    stored: &LibraryManagement,
    library: &TypedLibrary,
) -> Result<String, SettingsError> {
    let resolved = crate::policy::resolve(library)?;
    let roots: BTreeMap<&str, &LibraryRoot> = resolved
        .settings
        .library_roots
        .iter()
        .map(|root| (root.id.as_str(), root))
        .collect();
    for assignment in &settings.root_assignments {
        let Some(root) = roots.get(assignment.root_id.as_str()) else {
            if holds_assignment(stored, &assignment.root_id) {
                continue;
            }
            return Err(invalid(
                "A Library Management assignment references an unknown root.",
            ));
        };
        if !active_automatic(Some(assignment)) {
            continue;
        }
        let path = std::path::Path::new(&root.path);
        if !path.exists() || !path.is_dir() {
            return Err(invalid(&format!(
                "Library root {} is not currently available.",
                root.label
            )));
        }
        // Nothing is written to a library folder while the library is
        // switched off, this probe included. Its dry runs are refused
        // then, so no folder starts being written without the check.
        if !library.enabled {
            continue;
        }
        // Writable check: the directory must accept a probe file. The
        // probe is created and removed atomically; failure means
        // read-only (or a permissions error either way).
        let probe = path.join(".droppedneedle-write-probe");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(_) => {
                let _ = std::fs::remove_file(&probe);
            }
            Err(_) => {
                return Err(invalid(&format!(
                    "Library root {} is not currently writable.",
                    root.label
                )));
            }
        }
    }
    Ok(resolved.policy_revision)
}

fn holds_assignment(settings: &LibraryManagement, root_id: &str) -> bool {
    settings
        .root_assignments
        .iter()
        .any(|assignment| assignment.root_id == root_id)
}

/// Drop from `candidate` the assignments of folders the library no longer
/// has, so a save leaves no leftover behind a removed folder. Only
/// assignments `stored` already holds go: a new one that names an unknown
/// folder stays, and [`validate_root_assignments`] refuses it. A folder
/// restored later starts without automatic organizing. A library policy
/// that does not normalize drops nothing; validation reports it.
pub fn drop_gone_root_assignments(
    candidate: &mut LibraryManagement,
    stored: &LibraryManagement,
    library: &TypedLibrary,
) {
    let Ok(normalized) = crate::policy::normalize(library) else {
        return;
    };
    candidate.root_assignments.retain(|assignment| {
        normalized
            .library_roots
            .iter()
            .any(|root| root.id == assignment.root_id)
            || !holds_assignment(stored, &assignment.root_id)
    });
}

/// Compute activation health for the active automatic roots. One broken
/// assignment must not hide the others: roots whose effective profile
/// cannot resolve land in blocked; roots that resolve but no longer
/// match land in stale (unless a default-only migration carries them).
/// A policy that cannot resolve at all blocks every active root with
/// the policy error as the reason.
pub fn activation_health(settings: &LibraryManagement, library: &TypedLibrary) -> ActivationHealth {
    let mut health = ActivationHealth::default();
    let normalized = crate::policy::normalize(library).ok();
    // The folder is gone: nothing to check until a save drops it.
    let gone = |root_id: &str| {
        normalized
            .as_ref()
            .is_some_and(|known| !known.library_roots.iter().any(|root| root.id == root_id))
    };
    let policy_revision = match validate_root_assignments(settings, settings, library) {
        Ok(revision) => revision,
        Err(error) => {
            let blocked: Vec<String> = settings
                .root_assignments
                .iter()
                .filter(|assignment| {
                    active_automatic(Some(assignment)) && !gone(&assignment.root_id)
                })
                .map(|assignment| assignment.root_id.clone())
                .collect();
            if !blocked.is_empty() {
                health.blocked_root_ids = blocked;
                health.blocked_reason = Some(match error {
                    SettingsError::InvalidInput { message } => message,
                    refused @ SettingsError::InvalidField { .. } => refused.to_string(),
                    other => format!("{other:?}"),
                });
            }
            return health;
        }
    };
    let root_revisions: BTreeMap<String, String> = normalized
        .iter()
        .flat_map(|known| &known.library_roots)
        .map(|root| (root.id.clone(), crate::policy::root_revision(root)))
        .collect();
    for assignment in &settings.root_assignments {
        if !active_automatic(Some(assignment)) || gone(&assignment.root_id) {
            continue;
        }
        let pinned = pin_profile(settings, assignment)
            .ok()
            .and_then(|effective| {
                pin_naming_scripts(settings, &effective)
                    .ok()
                    .map(|_| effective)
            });
        if pinned.is_none() {
            health.blocked_root_ids.push(assignment.root_id.clone());
            continue;
        }
        let root_rev = root_revisions.get(&assignment.root_id).map(String::as_str);
        if activation_is_current_for_root(settings, assignment, root_rev, &policy_revision)
            || migration_carry_applies_for_root(settings, assignment, root_rev, &policy_revision)
        {
            continue;
        }
        health.stale_root_ids.push(assignment.root_id.clone());
    }
    health
}
