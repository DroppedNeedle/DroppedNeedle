//! Library policy: normalize-and-validate, content revisions, and the
//! pure logic behind the policy routes (tree, impact, apply preview,
//! restorable roots).
//!
//! Root and rule normalization, warnings, the SHA-256 content revision,
//! and the pure parts of the library policy services. Catalog rows come in
//! through the [`LibraryPolicyCatalog`]
//! read port; the SQLite adapter is `settings::library_catalog` and the
//! orchestration (blocking hops, revision checks, saves) is
//! `settings::library_policy_service`.
//!
//! v3 keeps no pending-policy state: a save applies at once and the scan
//! engine reads the roots on its next tick, so every preview reads the
//! saved settings only.
//!
//! The revision hash is byte-compatible with v2 (`sort_keys`, compact
//! separators, ASCII-escaped JSON over the same payload), so a migrated
//! config keeps its revisions. Golden vectors minted from v2 pin this in
//! the settings tests.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};

use crate::settings_models::{
    LibraryPolicyApplyPreviewResponse, LibraryPolicyImpactResponse, LibraryPolicyTreeNode,
    LibraryPolicyTreeResponse, LibraryRemovedRoot, LibraryRestorableRoot, LibrarySettingsResponse,
    PolicyNodeKind,
};
use droppedneedle_kernel::runtime_config::secret_sections::{
    IdentificationPolicy, LibraryPathRule, LibraryRoot, TypedLibrary,
};
use droppedneedle_kernel::runtime_config::sections::ImportFolder;
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use droppedneedle_kernel::runtime_config::{Live, Masked};

/// Canonical JSON: sorted keys, compact separators, ASCII-escaped
/// strings, byte-identical to Python's
/// `json.dumps(value, sort_keys=True, separators=(",", ":"))` for the
/// shapes hashed here (ASCII keys, ints, bools, null, short floats).
pub fn canonical_json(value: &serde_json::Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(true) => out.push_str("true"),
        serde_json::Value::Bool(false) => out.push_str("false"),
        serde_json::Value::Number(number) => out.push_str(&number.to_string()),
        serde_json::Value::String(text) => write_ascii_string(text, out),
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            out.push('{');
            // serde_json Map is a BTreeMap: keys already in byte order,
            // which matches code-point order for UTF-8.
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_ascii_string(key, out);
                out.push(':');
                write_canonical(item, out);
            }
            out.push('}');
        }
    }
}

/// ASCII-escape one string the way `ensure_ascii=True` does: printable
/// ASCII passes through; `"`, `\`, and everything outside 0x20-0x7E
/// escapes (`\b \f \n \r \t` short forms, `\uXXXX` lowercase hex with
/// surrogate pairs past the BMP).
fn write_ascii_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if ('\u{20}'..='\u{7e}').contains(&ch) => out.push(ch),
            ch => {
                let code = ch as u32;
                if code > 0xffff {
                    let base = code - 0x1_0000;
                    out.push_str(&format!(
                        "\\u{:04x}\\u{:04x}",
                        0xd800 + (base >> 10),
                        0xdc00 + (base & 0x3ff)
                    ));
                } else {
                    out.push_str(&format!("\\u{code:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// SHA-256 hex of the canonical JSON encoding.
pub fn stable_hash(value: &serde_json::Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_json(value).as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Lexically clean an absolute path (normpath equivalent): collapse
/// `.`/`..`/duplicate separators without touching the filesystem.
pub fn clean_absolute(path: &str) -> Option<PathBuf> {
    let candidate = Path::new(path.trim());
    if !candidate.is_absolute() {
        return None;
    }
    let mut clean = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::RootDir => clean.push(Component::RootDir),
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            Component::Normal(part) => clean.push(part),
            Component::Prefix(prefix) => clean.push(prefix.as_os_str()),
        }
    }
    Some(clean)
}

/// Normalize one root path: absolute after lexical cleaning.
fn normalise_root_path(path: &str) -> Result<PathBuf, SettingsError> {
    clean_absolute(path).ok_or_else(|| SettingsError::InvalidInput {
        message: format!("Library root paths must be absolute: {path}"),
    })
}

/// Normalize one rule path: relative, forward slashes, no `.`/`..`.
fn normalise_rule_path(path: &str) -> Result<String, SettingsError> {
    let candidate = path.trim();
    if candidate.is_empty() {
        return Err(SettingsError::InvalidInput {
            message: "A policy rule needs a directory path.".to_owned(),
        });
    }
    if candidate.contains('\\') {
        return Err(SettingsError::InvalidInput {
            message: "Policy rule paths must use forward slashes.".to_owned(),
        });
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in candidate.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.ends_with(':') {
            return Err(SettingsError::InvalidInput {
                message: format!("Policy rule paths must stay inside their library root: {path}"),
            });
        }
        parts.push(part);
    }
    if candidate.starts_with('/') {
        return Err(SettingsError::InvalidInput {
            message: format!("Policy rule paths must stay inside their library root: {path}"),
        });
    }
    Ok(parts.join("/"))
}

/// Whether two cleaned root paths collide: the same directory, or one
/// inside the other. Roots may not overlap.
fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Normalized settings plus warnings and the content revision.
pub struct ResolvedLibraryPolicy {
    /// Normalized settings.
    pub settings: TypedLibrary,
    /// Non-blocking warnings.
    pub warnings: Vec<String>,
    /// Content revision.
    pub policy_revision: String,
}

/// Normalize-and-validate library settings, then hash the revision and
/// warn about paths that are not there now. The checks are unique
/// root ids, unique casefolded labels, no root inside another root or
/// inside staging, unique rule ids per root, rules ordered by depth,
/// warnings for unavailable paths.
pub fn resolve(settings: &TypedLibrary) -> Result<ResolvedLibraryPolicy, SettingsError> {
    let normalized = normalize(settings)?;
    let warnings = availability_warnings(&normalized);
    let policy_revision = revision(&normalized);
    Ok(ResolvedLibraryPolicy {
        settings: normalized,
        warnings,
        policy_revision,
    })
}

/// The validating, normalizing half of [`resolve`]. It touches no file,
/// so it may run inside a settings write.
pub fn normalize(settings: &TypedLibrary) -> Result<TypedLibrary, SettingsError> {
    let mut root_ids = BTreeSet::new();
    let mut labels = BTreeSet::new();
    let mut canonical_paths: Vec<(String, PathBuf)> = Vec::new();
    let mut roots: Vec<LibraryRoot> = Vec::new();
    let staging = if settings.staging_path.trim().is_empty() {
        None
    } else {
        Some(normalise_root_path(&settings.staging_path)?)
    };

    for root in &settings.library_roots {
        let root_id = root.id.trim().to_owned();
        if root_id.is_empty() {
            return Err(SettingsError::InvalidInput {
                message: "Library root ids must be non-blank.".to_owned(),
            });
        }
        if !root_ids.insert(root_id.clone()) {
            return Err(SettingsError::InvalidInput {
                message: format!("Duplicate library root id: {root_id}"),
            });
        }
        let label = root.label.trim().to_owned();
        if label.is_empty() {
            return Err(SettingsError::InvalidInput {
                message: "Library root labels must be non-blank.".to_owned(),
            });
        }
        let folded = label.to_lowercase();
        if !labels.insert(folded) {
            return Err(SettingsError::InvalidInput {
                message: format!("Duplicate library root label: {label}"),
            });
        }
        let canonical = normalise_root_path(&root.path)?;
        for (other_id, other_path) in &canonical_paths {
            if paths_overlap(&canonical, other_path) {
                return Err(SettingsError::InvalidInput {
                    message: format!("Library root {root_id} overlaps another root ({other_id})."),
                });
            }
        }
        if let Some(staging_path) = &staging
            && (canonical == *staging_path || canonical.starts_with(staging_path))
        {
            return Err(SettingsError::InvalidInput {
                message: format!("Library root {root_id} must not live inside staging."),
            });
        }
        canonical_paths.push((root_id.clone(), canonical.clone()));

        let mut rule_ids = BTreeSet::new();
        let mut rule_paths = BTreeMap::new();
        let mut rules: Vec<LibraryPathRule> = Vec::new();
        for rule in &root.rules {
            let rule_id = rule.id.trim().to_owned();
            if rule_id.is_empty() {
                return Err(SettingsError::InvalidInput {
                    message: "Policy rule ids must be non-blank.".to_owned(),
                });
            }
            if !rule_ids.insert(rule_id.clone()) {
                return Err(SettingsError::InvalidInput {
                    message: format!("Duplicate policy rule id: {rule_id}"),
                });
            }
            let relative = normalise_rule_path(&rule.relative_path)?;
            // Rules match folded names, so two that fold together would
            // both cover the same folders.
            if let Some(other) = rule_paths.insert(
                crate::publish::collision_key("", &relative),
                relative.clone(),
            ) {
                return Err(SettingsError::InvalidInput {
                    message: if other == relative {
                        format!("Library root {label} has more than one rule for {relative}.")
                    } else {
                        format!(
                            "Library root {label} has rules for {other} and {relative}, \
                             which cover the same folders."
                        )
                    },
                });
            }
            rules.push(LibraryPathRule {
                id: rule_id,
                relative_path: relative,
                policy: rule.policy,
            });
        }
        // Shallow rules first, then by path, so deeper rules win and the
        // revision does not depend on the order rules were entered.
        rules.sort_by(|a, b| {
            (a.relative_path.matches('/').count(), &a.relative_path)
                .cmp(&(b.relative_path.matches('/').count(), &b.relative_path))
        });
        roots.push(LibraryRoot {
            id: root_id,
            path: canonical.to_string_lossy().into_owned(),
            label,
            policy: root.policy,
            rules,
        });
    }

    Ok(TypedLibrary {
        library_roots: roots,
        staging_path: settings.staging_path.clone(),
        naming_script: settings.naming_script.clone(),
        acoustid_api_key: settings.acoustid_api_key.clone(),
        acoustid_user_key: settings.acoustid_user_key.clone(),
        enabled: settings.enabled,
        import_write_tags: settings.import_write_tags,
        import_embed_artwork: settings.import_embed_artwork,
        import_external_cover: settings.import_external_cover,
        import_move_sidecars: settings.import_move_sidecars,
    })
}

/// Warnings for normalized roots and rule paths that are not there now.
/// Each one is a filesystem check, so this never runs inside a write.
pub fn availability_warnings(normalized: &TypedLibrary) -> Vec<String> {
    let mut warnings = Vec::new();
    for root in &normalized.library_roots {
        let path = Path::new(&root.path);
        for rule in &root.rules {
            if !path.join(&rule.relative_path).exists() {
                warnings.push(format!(
                    "Policy path {} under {} is not currently available.",
                    rule.relative_path, root.label
                ));
            }
        }
        if !path.exists() {
            warnings.push(format!(
                "Library root {} is not currently available.",
                root.label
            ));
        }
    }
    warnings.extend(overlap_warnings(normalized));
    warnings
}

/// The download folders and the import folder, which a library folder
/// should stay clear of: files there come and go by themselves. An overlap
/// is a warning, never a refusal.
#[derive(Clone)]
pub struct OtherFolders {
    downloads: crate::publish::bin::DownloadTrees,
    import_folder: Live<ImportFolder>,
}

impl OtherFolders {
    /// Over the download folders `downloads` names and the saved import
    /// folder.
    pub fn new(
        downloads: crate::publish::bin::DownloadTrees,
        import_folder: Live<ImportFolder>,
    ) -> Self {
        Self {
            downloads,
            import_folder,
        }
    }

    /// One warning per library folder and download or import folder that
    /// overlap, compared by real path where the folders resolve. A
    /// setting that does not read adds nothing: the unreadable sections
    /// already name it. Blocking: it resolves paths.
    pub fn overlap_warnings(&self, library: &TypedLibrary) -> Vec<String> {
        let mut others: Vec<(&str, PathBuf)> = Vec::new();
        for folder in (self.downloads)().unwrap_or_default() {
            if !others.iter().any(|(_, seen)| *seen == folder) {
                others.push(("download", folder));
            }
        }
        if let Some(import) = self.import_folder.read() {
            let path = import.path.trim();
            if !path.is_empty() {
                others.push(("import", PathBuf::from(path)));
            }
        }
        let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let others: Vec<(&str, PathBuf, PathBuf)> = others
            .into_iter()
            .map(|(kind, path)| {
                let resolved = real(&path);
                (kind, path, resolved)
            })
            .collect();
        let mut warnings = Vec::new();
        for root in &library.library_roots {
            let root_real = real(Path::new(&root.path));
            for (kind, path, resolved) in &others {
                if paths_overlap(&root_real, resolved) {
                    warnings.push(format!(
                        "Library folder {} overlaps the {kind} folder {}.",
                        root.label,
                        path.display()
                    ));
                }
            }
        }
        warnings
    }
}

/// Warnings for roots whose real folders overlap through a link: the one
/// that takes no file changes, and the one whose shared files another
/// root indexes.
fn overlap_warnings(normalized: &TypedLibrary) -> Vec<String> {
    use crate::publish::paths::{ResolvedRoot, left_out};
    let label = |id: &str| {
        normalized
            .library_roots
            .iter()
            .find(|root| root.id == id)
            .map_or(id, |root| root.label.as_str())
            .to_owned()
    };
    let registry = crate::settings::registry_from(normalized);
    let resolved: Vec<ResolvedRoot> = registry
        .roots()
        .iter()
        .map(|root| ResolvedRoot::of(&root.id, &root.path))
        .collect();
    let mut warnings: Vec<String> = left_out(&resolved)
        .iter()
        .map(|id| {
            format!(
                "Library root {} links into another library folder, so it takes no file changes.",
                label(id)
            )
        })
        .collect();
    warnings.extend(
        crate::scan::roots::overlaps(registry.roots())
            .iter()
            .map(|overlap| {
                format!(
                    "Library root {} shares files with {}; they are indexed under {} only (not excluded there), with its settings.",
                    label(&overlap.yields),
                    label(&overlap.to),
                    label(&overlap.to)
                )
            }),
    );
    warnings
}

/// The stored settings' policy revision, as [`resolve_stored`] gives it,
/// without its availability warnings: it touches no file.
pub fn stored_revision(stored: &TypedLibrary) -> String {
    normalize(stored).map_or_else(|_| revision(stored), |normal| revision(&normal))
}

/// 409 unless `expected` is the stored settings' revision. Touches no
/// file, so it may run inside a settings write.
pub fn check_revision(stored: &TypedLibrary, expected: &str) -> Result<(), SettingsError> {
    if expected != stored_revision(stored) {
        return Err(SettingsError::StaleRevision {
            message: "Library settings changed since this page loaded. Refresh and retry."
                .to_owned(),
        });
    }
    Ok(())
}

/// 400 when a proposal drops every root while the catalog holds tracks:
/// those tracks would be left with no root.
pub fn guard_last_root(
    proposal: &TypedLibrary,
    catalog_has_tracks: bool,
) -> Result<(), SettingsError> {
    if proposal.library_roots.is_empty() && catalog_has_tracks {
        return Err(SettingsError::InvalidInput {
            message: "Removing every library root would orphan the existing catalog. \
                      Keep at least one root, or set its policy to Excluded instead."
                .to_owned(),
        });
    }
    Ok(())
}

/// Normalize stored settings for reading. Settings that no longer pass
/// validation (a hand edit, or a rule written before a check existed)
/// still load: they come back as stored, revisioned as stored, with the
/// validation message as a warning, so the page can show them and save a
/// fix. [`check_revision`] compares against the same revision.
pub fn resolve_stored(settings: &TypedLibrary) -> ResolvedLibraryPolicy {
    match resolve(settings) {
        Ok(resolved) => resolved,
        Err(error) => {
            let message = match error {
                SettingsError::InvalidInput { message } => message,
                refused @ SettingsError::InvalidField { .. } => refused.to_string(),
                other => format!("{other:?}"),
            };
            ResolvedLibraryPolicy {
                settings: settings.clone(),
                warnings: vec![format!("Saved library settings need fixing: {message}")],
                policy_revision: revision(settings),
            }
        }
    }
}

/// Content revision over roots plus rules (enabled, staging, naming,
/// and keys are excluded).
pub fn revision(settings: &TypedLibrary) -> String {
    let payload = serde_json::json!({
        "roots": settings.library_roots.iter().map(|root| {
            serde_json::json!({
                "id": root.id,
                "path": root.path,
                "policy": policy_name(root.policy),
                "rules": root.rules.iter().map(|rule| {
                    serde_json::json!({
                        "id": rule.id,
                        "relative_path": rule.relative_path,
                        "policy": policy_name(rule.policy),
                    })
                }).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
    });
    stable_hash(&payload)
}

/// Content revision of a single library root (id, path, policy, and rules
/// sorted by depth then path). Unrelated roots and settings are excluded so
/// editing another root does not stale previews or activations pinned here.
pub fn root_revision(root: &LibraryRoot) -> String {
    let mut rules = root.rules.clone();
    rules.sort_by(|a, b| {
        (a.relative_path.matches('/').count(), &a.relative_path)
            .cmp(&(b.relative_path.matches('/').count(), &b.relative_path))
    });
    let payload = serde_json::json!({
        "id": root.id,
        "path": root.path,
        "policy": policy_name(root.policy),
        "rules": rules.iter().map(|rule| {
            serde_json::json!({
                "id": rule.id,
                "relative_path": rule.relative_path,
                "policy": policy_name(rule.policy),
            })
        }).collect::<Vec<_>>(),
    });
    stable_hash(&payload)
}

/// Content revision of a live [`crate::scan::roots::LibraryRoot`], byte-identical
/// to [`root_revision`] for the same normalized root.
pub fn scan_root_revision(root: &crate::scan::roots::LibraryRoot) -> String {
    let mut rules = root.rules.clone();
    rules.sort_by(|a, b| {
        (a.relative_path.matches('/').count(), &a.relative_path)
            .cmp(&(b.relative_path.matches('/').count(), &b.relative_path))
    });
    let payload = serde_json::json!({
        "id": root.id,
        "path": root.path.to_string_lossy(),
        "policy": effective_policy_name(root.policy),
        "rules": rules.iter().map(|rule| {
            serde_json::json!({
                "id": rule.id,
                "relative_path": rule.relative_path,
                "policy": effective_policy_name(rule.policy),
            })
        }).collect::<Vec<_>>(),
    });
    stable_hash(&payload)
}

fn effective_policy_name(policy: crate::scan::models::EffectivePolicy) -> &'static str {
    match policy {
        crate::scan::models::EffectivePolicy::LocalMetadata => "local_metadata",
        crate::scan::models::EffectivePolicy::Automatic => "automatic",
        crate::scan::models::EffectivePolicy::Excluded => "excluded",
    }
}

fn policy_name(policy: IdentificationPolicy) -> &'static str {
    match policy {
        IdentificationPolicy::LocalMetadata => "local_metadata",
        IdentificationPolicy::Automatic => "automatic",
        IdentificationPolicy::Excluded => "excluded",
    }
}

/// One transition scope: a root or rule whose effective policy changed
/// between the stored and candidate settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionScope {
    /// Root id.
    pub root_id: String,
    /// Scope id (root id or rule id).
    pub scope_id: String,
    /// Relative path (`.` for a whole root).
    pub relative_path: String,
    /// Effective policy under the candidate.
    pub effective_policy: IdentificationPolicy,
}

/// Resolve one absolute path to its effective policy under `settings`.
/// None when the path sits under no root; ambiguous matches are
/// impossible (normalization rejects overlapping roots).
pub fn resolve_path(
    settings: &TypedLibrary,
    path: &Path,
) -> Option<(String, String, IdentificationPolicy)> {
    let mut matches: Vec<(&LibraryRoot, PathBuf)> = Vec::new();
    for root in &settings.library_roots {
        let root_path = PathBuf::from(&root.path);
        if path.starts_with(&root_path) {
            matches.push((root, root_path));
        }
    }
    if matches.len() != 1 {
        return None;
    }
    let (root, root_path) = matches.into_iter().next()?;
    let relative = path.strip_prefix(&root_path).ok()?;
    let relative_parts: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let selected = crate::scan::roots::deepest_rule(
        root.rules
            .iter()
            .map(|rule| (rule.relative_path.as_str(), rule)),
        &relative_parts,
        |rule| crate::settings::policy(rule.policy),
    );
    let relative_path = if relative_parts.is_empty() {
        ".".to_owned()
    } else {
        relative_parts.join("/")
    };
    Some((
        root.id.clone(),
        relative_path,
        selected.map(|rule| rule.policy).unwrap_or(root.policy),
    ))
}

/// Diff stored vs candidate settings into transition scopes, then
/// collapse (a whole-root scope swallows its rule scopes; dedupe by
/// root + relative path, sorted).
pub fn transition_scopes(
    current: &ResolvedLibraryPolicy,
    proposed: &ResolvedLibraryPolicy,
) -> Vec<TransitionScope> {
    let current_roots: BTreeMap<&str, &LibraryRoot> = current
        .settings
        .library_roots
        .iter()
        .map(|root| (root.id.as_str(), root))
        .collect();
    let proposed_roots: BTreeMap<&str, &LibraryRoot> = proposed
        .settings
        .library_roots
        .iter()
        .map(|root| (root.id.as_str(), root))
        .collect();
    let mut root_ids: BTreeSet<&str> = BTreeSet::new();
    root_ids.extend(current_roots.keys().copied());
    root_ids.extend(proposed_roots.keys().copied());
    let mut scopes: Vec<TransitionScope> = Vec::new();
    for root_id in root_ids {
        let old_root = current_roots.get(root_id).copied();
        let new_root = proposed_roots.get(root_id).copied();
        match (old_root, new_root) {
            (_, None) => {
                scopes.push(TransitionScope {
                    root_id: root_id.to_owned(),
                    scope_id: root_id.to_owned(),
                    relative_path: ".".to_owned(),
                    effective_policy: IdentificationPolicy::Excluded,
                });
            }
            (None, Some(new)) => {
                scopes.push(TransitionScope {
                    root_id: root_id.to_owned(),
                    scope_id: root_id.to_owned(),
                    relative_path: ".".to_owned(),
                    effective_policy: new.policy,
                });
            }
            (Some(old), Some(new)) => {
                if old.path != new.path || old.policy != new.policy {
                    scopes.push(TransitionScope {
                        root_id: root_id.to_owned(),
                        scope_id: root_id.to_owned(),
                        relative_path: ".".to_owned(),
                        effective_policy: new.policy,
                    });
                    continue;
                }
                let old_rules: BTreeMap<&str, &LibraryPathRule> = old
                    .rules
                    .iter()
                    .map(|rule| (rule.id.as_str(), rule))
                    .collect();
                let new_rules: BTreeMap<&str, &LibraryPathRule> = new
                    .rules
                    .iter()
                    .map(|rule| (rule.id.as_str(), rule))
                    .collect();
                let mut rule_ids: BTreeSet<&str> = BTreeSet::new();
                rule_ids.extend(old_rules.keys().copied());
                rule_ids.extend(new_rules.keys().copied());
                for rule_id in rule_ids {
                    let old_rule = old_rules.get(rule_id).copied();
                    let new_rule = new_rules.get(rule_id).copied();
                    if old_rule == new_rule {
                        continue;
                    }
                    if let Some(old) = old_rule
                        && (new_rule.is_none()
                            || old.relative_path
                                != new_rule
                                    .map(|rule| rule.relative_path.as_str())
                                    .unwrap_or(""))
                    {
                        let candidate = PathBuf::from(&new.path).join(&old.relative_path);
                        let policy = resolve_path(&proposed.settings, &candidate)
                            .map(|(_, _, policy)| policy)
                            .unwrap_or(new.policy);
                        scopes.push(TransitionScope {
                            root_id: root_id.to_owned(),
                            scope_id: rule_id.to_owned(),
                            relative_path: old.relative_path.clone(),
                            effective_policy: policy,
                        });
                    }
                    if let Some(new) = new_rule {
                        scopes.push(TransitionScope {
                            root_id: root_id.to_owned(),
                            scope_id: rule_id.to_owned(),
                            relative_path: new.relative_path.clone(),
                            effective_policy: new.policy,
                        });
                    }
                }
            }
        }
    }
    collapse_scopes(scopes)
}

/// Collapse transition scopes: whole-root scopes swallow rule scopes;
/// dedupe by (root, relative path); sorted.
pub fn collapse_scopes(scopes: Vec<TransitionScope>) -> Vec<TransitionScope> {
    let whole_roots: BTreeSet<String> = scopes
        .iter()
        .filter(|scope| scope.relative_path == ".")
        .map(|scope| scope.root_id.clone())
        .collect();
    let mut unique: BTreeMap<(String, String), TransitionScope> = BTreeMap::new();
    for scope in scopes {
        if whole_roots.contains(scope.root_id.as_str()) && scope.relative_path != "." {
            continue;
        }
        unique.insert((scope.root_id.clone(), scope.relative_path.clone()), scope);
    }
    unique.into_values().collect()
}

/// Scope counts: (indexed, on-disk) catalog files per (root, relative
/// path). On-disk counts indexed plus excluded files.
pub type ScopeCounts = HashMap<(String, String), (i64, i64)>;

/// Catalog files under a set of scopes, each file counted once however
/// many scopes cover it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScopeTotals {
    /// Indexed files.
    pub indexed: i64,
    /// Indexed plus excluded files.
    pub on_disk: i64,
    /// Every catalog row, missing files included.
    pub all: i64,
}

/// One root id the catalog holds rows for, with one sample row to
/// recover the root path from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogRoot {
    /// Root id on the rows.
    pub root_id: String,
    /// Absolute path of the sample row.
    pub sample_file_path: String,
    /// Root-relative path of the same row.
    pub sample_relative_path: String,
    /// Rows under the root.
    pub track_count: i64,
    /// Indexed rows under the root.
    pub indexed_track_count: i64,
    /// Whether any row is still on disk (indexed or excluded).
    pub any_on_disk: bool,
}

/// Read port over the library catalog. Settings reads catalog rows only
/// through this; the production adapter is `settings::library_catalog`.
pub trait LibraryPolicyCatalog: Send + Sync {
    /// Counts per scope. Every requested scope is in the result.
    fn scope_counts<'a>(
        &'a self,
        scopes: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<ScopeCounts, String>>;
    /// Totals across scopes, each file counted once.
    fn scope_totals<'a>(
        &'a self,
        scopes: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<ScopeTotals, String>>;
    /// Whether the catalog holds any tracks.
    fn has_tracks<'a>(&'a self) -> BoxFuture<'a, Result<bool, String>>;
    /// Every root id the catalog holds rows for, sorted by id.
    fn catalog_roots<'a>(&'a self) -> BoxFuture<'a, Result<Vec<CatalogRoot>, String>>;
}

/// Build the policy tree: one node per root plus one per rule, counts
/// left empty. Checks each path on disk, so run it off the async workers.
pub fn policy_tree(resolved: &ResolvedLibraryPolicy) -> LibraryPolicyTreeResponse {
    let roots = resolved
        .settings
        .library_roots
        .iter()
        .map(|root| {
            let root_path = PathBuf::from(&root.path);
            let children = root
                .rules
                .iter()
                .map(|rule| LibraryPolicyTreeNode {
                    id: rule.id.clone(),
                    kind: PolicyNodeKind::Rule,
                    label: rule
                        .relative_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&rule.relative_path)
                        .to_owned(),
                    path: rule.relative_path.clone(),
                    policy: rule.policy,
                    inherited_from_id: Some(rule.id.clone()),
                    available: root_path.join(&rule.relative_path).exists(),
                    indexed_file_count: None,
                    on_disk_file_count: None,
                    children: Vec::new(),
                })
                .collect();
            LibraryPolicyTreeNode {
                id: root.id.clone(),
                kind: PolicyNodeKind::Root,
                label: root.label.clone(),
                path: root.path.clone(),
                policy: root.policy,
                inherited_from_id: Some(root.id.clone()),
                available: root_path.exists(),
                indexed_file_count: None,
                on_disk_file_count: None,
                children,
            }
        })
        .collect();
    LibraryPolicyTreeResponse {
        policy_revision: resolved.policy_revision.clone(),
        roots,
        warnings: resolved.warnings.clone(),
    }
}

/// The (root id, relative path) scope behind a tree node: `.` for a
/// root, the rule path for a rule.
fn node_scope(root_id: &str, node: &LibraryPolicyTreeNode) -> (String, String) {
    match node.kind {
        PolicyNodeKind::Root => (root_id.to_owned(), ".".to_owned()),
        PolicyNodeKind::Rule => (root_id.to_owned(), node.path.clone()),
    }
}

/// Every scope the tree shows.
pub fn tree_scopes(tree: &LibraryPolicyTreeResponse) -> Vec<(String, String)> {
    tree.roots
        .iter()
        .flat_map(|root| {
            std::iter::once(node_scope(&root.id, root)).chain(
                root.children
                    .iter()
                    .map(|child| node_scope(&root.id, child)),
            )
        })
        .collect()
}

/// Fill the tree's file counts from the catalog.
pub fn fill_tree_counts(tree: &mut LibraryPolicyTreeResponse, counts: &ScopeCounts) {
    fn fill(node: &mut LibraryPolicyTreeNode, root_id: &str, counts: &ScopeCounts) {
        let (indexed, on_disk) = counts
            .get(&node_scope(root_id, node))
            .copied()
            .unwrap_or((0, 0));
        node.indexed_file_count = Some(indexed);
        node.on_disk_file_count = Some(on_disk);
    }
    for root in &mut tree.roots {
        let root_id = root.id.clone();
        fill(root, &root_id, counts);
        for child in &mut root.children {
            fill(child, &root_id, counts);
        }
    }
}

/// Preview the impact of candidate settings against the saved ones.
/// Returns the response with counts left empty plus the affected scopes
/// to count.
pub fn preview_impact(
    current: &ResolvedLibraryPolicy,
    proposed: ResolvedLibraryPolicy,
    expected_policy_revision: Option<&str>,
) -> (LibraryPolicyImpactResponse, Vec<(String, String)>) {
    let scopes = transition_scopes(current, &proposed);
    let affected: Vec<String> = scopes
        .iter()
        .map(|scope| scope.scope_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let response = LibraryPolicyImpactResponse {
        current_policy_revision: current.policy_revision.clone(),
        proposed_policy_revision: proposed.policy_revision,
        stale: expected_policy_revision.is_some_and(|expected| expected != current.policy_revision),
        reconciliation_required: !affected.is_empty(),
        affected_scope_ids: affected,
        indexed_file_count: None,
        on_disk_file_count: None,
        content_will_become_unavailable: any_excluded(&scopes),
        queued_work_will_be_cancelled: scopes
            .iter()
            .any(|scope| scope.effective_policy != IdentificationPolicy::Automatic),
        warnings: proposed.warnings,
    };
    (response, scope_pairs(&scopes))
}

fn any_excluded(scopes: &[TransitionScope]) -> bool {
    scopes
        .iter()
        .any(|scope| scope.effective_policy == IdentificationPolicy::Excluded)
}

/// (root id, relative path) pairs for counting.
pub fn scope_pairs(scopes: &[TransitionScope]) -> Vec<(String, String)> {
    scopes
        .iter()
        .map(|scope| (scope.root_id.clone(), scope.relative_path.clone()))
        .collect()
}

/// The saved scopes a reconcile would cover: the named roots and rules,
/// or every root when none are named. A named root covers its rules.
/// Unknown ids are a 400.
pub fn apply_scopes(
    resolved: &ResolvedLibraryPolicy,
    scope_ids: &[String],
) -> Result<Vec<TransitionScope>, SettingsError> {
    let selected: BTreeSet<&str> = scope_ids.iter().map(String::as_str).collect();
    let mut scopes = Vec::new();
    for root in &resolved.settings.library_roots {
        if selected.is_empty() || selected.contains(root.id.as_str()) {
            scopes.push(TransitionScope {
                root_id: root.id.clone(),
                scope_id: root.id.clone(),
                relative_path: ".".to_owned(),
                effective_policy: root.policy,
            });
            continue;
        }
        for rule in &root.rules {
            if selected.contains(rule.id.as_str()) {
                scopes.push(TransitionScope {
                    root_id: root.id.clone(),
                    scope_id: rule.id.clone(),
                    relative_path: rule.relative_path.clone(),
                    effective_policy: rule.policy,
                });
            }
        }
    }
    if !selected.is_empty() && scopes.len() != selected.len() {
        return Err(SettingsError::InvalidInput {
            message: "One or more library policy scopes no longer exist.".to_owned(),
        });
    }
    Ok(scopes)
}

/// Build the apply preview for scopes picked by [`apply_scopes`]. Saves
/// never cancel queued work on v3, so that flag is always false.
pub fn apply_preview(
    resolved: &ResolvedLibraryPolicy,
    scope_ids: Vec<String>,
    scopes: &[TransitionScope],
    estimated_file_count: i64,
) -> LibraryPolicyApplyPreviewResponse {
    LibraryPolicyApplyPreviewResponse {
        policy_revision: resolved.policy_revision.clone(),
        scope_ids,
        estimated_file_count,
        content_will_become_unavailable: any_excluded(scopes),
        queued_work_was_cancelled_on_save: false,
    }
}

/// Recover a root's path from one of its rows: the file path minus the
/// root-relative path, cleaned. When the relative path is not plain
/// directory names or the file path does not end with it, fall back to
/// the file's directory, which the restore dialog lets the user correct.
/// None when the stored file path is not absolute.
pub fn recovered_root_path(root: &CatalogRoot) -> Option<PathBuf> {
    recovered_root_path_from(&root.sample_file_path, &root.sample_relative_path)
}

fn recovered_root_path_from(sample_file_path: &str, sample_relative_path: &str) -> Option<PathBuf> {
    let file = Path::new(sample_file_path);
    let relative = Path::new(sample_relative_path);
    let plain = relative.components().next().is_some()
        && relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    let mut path = file.to_path_buf();
    if plain && file.ends_with(relative) {
        for _ in relative.components() {
            path.pop();
        }
    } else {
        path.pop();
    }
    clean_absolute(&path.to_string_lossy())
}

/// Every removed root that still holds indexed tracks in the catalog, sorted
/// by id, including roots whose path overlaps a configured root.
pub fn removed_roots(
    settings: &TypedLibrary,
    catalog: &[CatalogRoot],
    restorable_ids: &BTreeSet<&str>,
) -> Vec<LibraryRemovedRoot> {
    let configured_ids: BTreeSet<&str> = settings
        .library_roots
        .iter()
        .map(|root| root.id.as_str())
        .collect();
    let configured_paths: Vec<(&str, PathBuf)> = settings
        .library_roots
        .iter()
        .filter_map(|root| Some((root.label.as_str(), clean_absolute(&root.path)?)))
        .collect();
    let mut rows: Vec<LibraryRemovedRoot> = catalog
        .iter()
        .filter(|root| {
            root.indexed_track_count > 0 && !configured_ids.contains(root.root_id.as_str())
        })
        .map(|root| {
            let recovered = recovered_root_path(root);
            let overlapping_root_label = recovered.as_ref().and_then(|path| {
                configured_paths
                    .iter()
                    .find(|(_, configured)| paths_overlap(path, configured))
                    .map(|(label, _)| (*label).to_owned())
            });
            LibraryRemovedRoot {
                root_id: root.root_id.clone(),
                path: recovered.map(|path| path.to_string_lossy().into_owned()),
                indexed_track_count: root.indexed_track_count,
                restorable: restorable_ids.contains(root.root_id.as_str()),
                overlapping_root_label,
            }
        })
        .collect();
    rows.sort_by(|left, right| left.root_id.cmp(&right.root_id));
    rows
}

/// Roots the catalog holds rows for that the saved settings no longer
/// list, with their recovered paths, sorted by id. A root whose recovered
/// path equals, holds, or sits inside a configured root is left out:
/// restoring it would fail the overlap check, and its files already
/// belong to that root. Of two candidates that overlap each other, the
/// one with more tracks is offered.
pub fn restorable_roots(
    settings: &TypedLibrary,
    catalog: &[CatalogRoot],
) -> Vec<LibraryRestorableRoot> {
    let configured_ids: BTreeSet<&str> = settings
        .library_roots
        .iter()
        .map(|root| root.id.as_str())
        .collect();
    let configured_paths: Vec<PathBuf> = settings
        .library_roots
        .iter()
        .filter_map(|root| clean_absolute(&root.path))
        .collect();
    let mut candidates: Vec<(&CatalogRoot, PathBuf)> = catalog
        .iter()
        .filter(|root| !configured_ids.contains(root.root_id.as_str()))
        .filter_map(|root| Some((root, recovered_root_path(root)?)))
        .filter(|(_, path)| {
            !configured_paths
                .iter()
                .any(|configured| paths_overlap(path, configured))
        })
        .collect();
    candidates.sort_by(|(a, _), (b, _)| {
        b.track_count
            .cmp(&a.track_count)
            .then_with(|| a.root_id.cmp(&b.root_id))
    });
    let mut accepted: Vec<(&CatalogRoot, PathBuf)> = Vec::new();
    for (root, path) in candidates {
        if !accepted.iter().any(|(_, kept)| paths_overlap(&path, kept)) {
            accepted.push((root, path));
        }
    }
    accepted.sort_by(|(a, _), (b, _)| a.root_id.cmp(&b.root_id));
    accepted
        .into_iter()
        .map(|(root, path)| LibraryRestorableRoot {
            root_id: root.root_id.clone(),
            path: path.to_string_lossy().into_owned(),
            indexed_file_count: root.track_count,
        })
        .collect()
}

/// A label for a restored root: the directory name, numbered when a
/// root already uses it (casefolded, like the resolver's uniqueness
/// check).
fn restored_root_label(path: &str, used: &mut BTreeSet<String>) -> String {
    let base = Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Library".to_owned());
    let mut label = base.clone();
    let mut number = 2;
    while used.contains(&label.to_lowercase()) {
        label = format!("{base} ({number})");
        number += 1;
    }
    used.insert(label.to_lowercase());
    label
}

/// The settings with every removed root put back as an automatic root
/// with no rules. `paths` overrides a recovered path by root id.
pub fn with_restored_roots(
    mut settings: TypedLibrary,
    restorable: &[LibraryRestorableRoot],
    paths: &BTreeMap<String, String>,
) -> Result<TypedLibrary, SettingsError> {
    if restorable.is_empty() {
        return Err(SettingsError::InvalidInput {
            message: "There are no removed library roots to restore.".to_owned(),
        });
    }
    let mut used: BTreeSet<String> = settings
        .library_roots
        .iter()
        .map(|root| root.label.to_lowercase())
        .collect();
    for root in restorable {
        let submitted = paths
            .get(&root.root_id)
            .map(|path| path.trim())
            .filter(|path| !path.is_empty())
            .unwrap_or(&root.path);
        // Label from the cleaned path; a relative override stays as sent so
        // the resolver rejects it with its own message.
        let path = clean_absolute(submitted)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| submitted.to_owned());
        let label = restored_root_label(&path, &mut used);
        settings.library_roots.push(LibraryRoot {
            id: root.root_id.clone(),
            path,
            label,
            policy: IdentificationPolicy::Automatic,
            rules: Vec::new(),
        });
    }
    Ok(settings)
}

/// Build the GET view: normalized settings plus revision, the applied
/// reconciliation projection, and warnings. The policy was resolved from
/// a masked read, so the AcoustID key stays masked.
pub fn settings_response(resolved: Masked<ResolvedLibraryPolicy>) -> LibrarySettingsResponse {
    let policy_revision = resolved.policy_revision.clone();
    let warnings = resolved.warnings.clone();
    let naming_example = crate::import::naming::example(&resolved.settings.naming_script).ok();
    LibrarySettingsResponse {
        settings: resolved.map(|resolved| resolved.settings),
        policy_revision,
        reconciliation_required: false,
        reconciliation_state: "applied".to_owned(),
        pending_policy_revision: None,
        affected_scope_ids: Vec::new(),
        actions_applied: Vec::new(),
        warnings,
        naming_example,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog_root(id: &str, file: &str, relative: &str, track_count: i64) -> CatalogRoot {
        CatalogRoot {
            root_id: id.to_owned(),
            sample_file_path: file.to_owned(),
            sample_relative_path: relative.to_owned(),
            track_count,
            indexed_track_count: track_count,
            any_on_disk: true,
        }
    }

    #[test]
    fn restorable_roots_skip_paths_a_configured_root_covers() {
        let settings = TypedLibrary {
            library_roots: vec![LibraryRoot {
                id: "new".to_owned(),
                path: "/music".to_owned(),
                label: "music".to_owned(),
                ..LibraryRoot::default()
            }],
            ..TypedLibrary::default()
        };
        let catalog = [
            catalog_root("same", "/music/A/one.flac", "A/one.flac", 1),
            catalog_root("inside", "/music/A/one.flac", "one.flac", 1),
            catalog_root("holds", "/one.flac", "one.flac", 1),
            catalog_root("apart", "/other/x/../B/two.flac", "B/two.flac", 3),
            // Overlaps "apart" with fewer tracks: the bigger root wins.
            catalog_root("nested", "/other/B/two.flac", "two.flac", 1),
        ];
        let offered = restorable_roots(&settings, &catalog);
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].root_id, "apart");
        assert_eq!(offered[0].path, "/other");
        assert!(offered.iter().all(|root| root.root_id != "nested"));
    }
}
