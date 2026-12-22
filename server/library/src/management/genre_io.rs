//! Genre mapping rules import and export in JSON and YAML.
//!
//! Accepts three shapes:
//! - DroppedNeedle v1 genre rules (`mappings`, `groups`, `aliases`,
//!   `allowlist`, `denylist`, `preferred_casing`, `casing`,
//!   `collapse_subgenres`, `maximum_count`)
//! - beets `genres-tree.yaml` nested list/map hierarchies (flattened so every
//!   descendant maps to its root genre)
//! - flat `source -> target(s)` or `group -> subgenres` maps
//!
//! All untrusted YAML parsing runs through hardened `serde-saphyr` options
//! (no aliases/anchors, strict indentation, bounded depth/nodes/bytes,
//! duplicate-key rejection, no snippets) wrapped in `catch_unwind`.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::AssertUnwindSafe;

use droppedneedle_kernel::runtime_config::sections::{
    GenreAlias, GenreCasing, GenreManagementSettings,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::genre;
use super::models::ManagementError;

/// Largest accepted import document (512 KiB).
pub const MAX_GENRE_IMPORT_BYTES: usize = 512_000;
const YAML_MAX_DEPTH: usize = 12;
const YAML_MAX_NODES: usize = 25_000;
const YAML_MAX_SCALAR_BYTES: usize = 512_000;
const MAX_IMPORTED_ALIASES: usize = 5_000;
const MAX_IMPORTED_LIST_ITEMS: usize = 2_000;
const MAX_TARGETS_PER_ALIAS: usize = 10;
const MAX_GENRE_NAME_CHARS: usize = 120;

/// How to interpret flat object maps during import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreImportMode {
    /// Detect automatically from document structure.
    #[default]
    Auto,
    /// Flat map keys are source genres and values are ordered target genre(s).
    SourceToTargets,
    /// Flat map keys are canonical target genres and values are subgenre lists.
    GroupToSources,
}

/// Serialization format for genre rule exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreExportFormat {
    #[default]
    Yaml,
    Json,
}

/// Which document kind to export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreExportKind {
    /// Export the profile's genre rules (mappings, lists, casing, rollup).
    #[default]
    ProfileRules,
    /// Export the library's current distinct genre tags as an editable template.
    LibraryGenres,
}

/// Detected input shape for an imported genre rules document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreImportFormat {
    DroppedneedleV1,
    BeetsTree,
    FlatSourceToTargets,
    FlatGroupToSources,
}

/// Parsed genre rules ready to apply onto a profile draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreRulesImportResult {
    pub detected_format: GenreImportFormat,
    pub aliases: Vec<GenreAlias>,
    pub allowlist: Option<Vec<String>>,
    pub denylist: Option<Vec<String>>,
    pub preferred_casing: Option<Vec<String>>,
    pub casing: Option<GenreCasing>,
    pub collapse_subgenres: Option<bool>,
    pub maximum_count: Option<i64>,
    pub warnings: Vec<String>,
}

fn yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_documents: 1,
            max_depth: YAML_MAX_DEPTH,
            max_aliases: 0,
            max_anchors: 0,
            max_nodes: YAML_MAX_NODES,
            max_total_scalar_bytes: YAML_MAX_SCALAR_BYTES,
            max_inclusion_depth: 0,
        },
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        strict_indentation: true,
        with_snippet: false,
    }
}

fn invalid(msg: impl Into<String>) -> ManagementError {
    ManagementError::Invalid(msg.into())
}

fn clean_label(raw: &str, context: &str) -> Result<String, ManagementError> {
    let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return Err(invalid(format!("{context} cannot contain an empty genre.")));
    }
    if cleaned.contains('\x00') || cleaned.chars().count() > MAX_GENRE_NAME_CHARS {
        return Err(invalid(format!(
            "{context} contains an invalid genre longer than {MAX_GENRE_NAME_CHARS} characters."
        )));
    }
    Ok(cleaned)
}

fn parse_document_value(content: &str) -> Result<Value, ManagementError> {
    if content.len() > MAX_GENRE_IMPORT_BYTES {
        return Err(invalid("Genre rules file is too large (maximum 512 KiB)."));
    }
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(invalid("Paste or choose a JSON or YAML genre rules file."));
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(value) = serde_json::from_str::<Value>(trimmed)
    {
        return Ok(value);
    }
    let parsed = std::panic::catch_unwind(AssertUnwindSafe(|| {
        serde_saphyr::from_str_with_options::<Value>(trimmed, yaml_options())
    }));
    match parsed {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => {
            let detail: String = error.to_string().chars().take(180).collect();
            Err(invalid(format!("Could not parse genre rules: {detail}")))
        }
        Err(_) => Err(invalid("Could not parse genre rules YAML.")),
    }
}

fn is_droppedneedle_v1_object(map: &serde_json::Map<String, Value>) -> bool {
    if map.get("format").and_then(Value::as_str) == Some("droppedneedle-genre-rules") {
        return true;
    }
    const KNOWN_KEYS: [&str; 11] = [
        "format",
        "version",
        "mappings",
        "groups",
        "aliases",
        "allowlist",
        "denylist",
        "preferred_casing",
        "casing",
        "collapse_subgenres",
        "maximum_count",
    ];
    let has_schema_key = [
        "mappings",
        "groups",
        "aliases",
        "allowlist",
        "denylist",
        "preferred_casing",
        "casing",
        "collapse_subgenres",
        "maximum_count",
    ]
    .iter()
    .any(|key| map.contains_key(*key));
    has_schema_key && map.keys().all(|key| KNOWN_KEYS.contains(&key.as_str()))
}

fn parse_string_list(value: &Value, label: &str) -> Result<Vec<String>, ManagementError> {
    let Some(items) = value.as_array() else {
        return Err(invalid(format!("{label} must be a list of genre names.")));
    };
    if items.len() > MAX_IMPORTED_LIST_ITEMS {
        return Err(invalid(format!(
            "{label} has more than {MAX_IMPORTED_LIST_ITEMS} entries."
        )));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err(invalid(format!("{label} must contain only text values.")));
        };
        let cleaned = clean_label(raw, label)?;
        let folded = genre::fold(&cleaned);
        if !folded.is_empty() && seen.insert(folded) {
            out.push(cleaned);
        }
    }
    Ok(out)
}

fn value_to_strings(value: &Value, label: &str) -> Result<Vec<String>, ManagementError> {
    match value {
        Value::String(s) => Ok(vec![clean_label(s, label)?]),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(invalid(format!("{label} must contain only text values.")));
                };
                out.push(clean_label(s, label)?);
            }
            if out.is_empty() {
                return Err(invalid(format!("{label} cannot be empty.")));
            }
            Ok(out)
        }
        _ => Err(invalid(format!(
            "{label} must be a genre name or list of genre names."
        ))),
    }
}

fn build_alias(source: String, targets: Vec<String>) -> Result<GenreAlias, ManagementError> {
    let mut seen = BTreeSet::new();
    let mut clean = Vec::with_capacity(targets.len());
    for target in targets {
        let folded = genre::fold(&target);
        if folded.is_empty() {
            continue;
        }
        if seen.insert(folded) {
            clean.push(target);
        }
    }
    if clean.is_empty() {
        return Err(invalid(format!(
            "Mapping for \"{source}\" needs at least one target genre."
        )));
    }
    if clean.len() > MAX_TARGETS_PER_ALIAS {
        return Err(invalid(format!(
            "Mapping for \"{source}\" has more than {MAX_TARGETS_PER_ALIAS} targets."
        )));
    }
    let primary = clean[0].clone();
    let rest = if clean.len() > 1 { clean } else { Vec::new() };
    Ok(GenreAlias {
        source,
        target: primary,
        targets: rest,
    })
}

fn append_group_entries(
    groups: &serde_json::Map<String, Value>,
    merged: &mut BTreeMap<String, (String, Vec<String>)>,
) -> Result<(), ManagementError> {
    for (raw_target, raw_sources) in groups {
        let target = clean_label(raw_target, "Group target")?;
        let sources = value_to_strings(raw_sources, &format!("Group \"{target}\""))?;
        for source in sources {
            let folded_source = genre::fold(&source);
            if folded_source.is_empty() {
                continue;
            }
            let entry = merged
                .entry(folded_source)
                .or_insert_with(|| (source, Vec::new()));
            let folded_target = genre::fold(&target);
            if !entry
                .1
                .iter()
                .any(|existing| genre::fold(existing) == folded_target)
            {
                if entry.1.len() >= MAX_TARGETS_PER_ALIAS {
                    return Err(invalid(format!(
                        "Genre \"{}\" belongs to more than {MAX_TARGETS_PER_ALIAS} groups.",
                        entry.0
                    )));
                }
                entry.1.push(target.clone());
            }
        }
    }
    Ok(())
}

fn collect_beets_node(
    node: &Value,
    root: Option<&str>,
    depth: usize,
    out: &mut Vec<(String, String)>,
) -> Result<(), ManagementError> {
    if depth > YAML_MAX_DEPTH {
        return Err(invalid("Genre hierarchy is nested too deeply."));
    }
    if out.len() > MAX_IMPORTED_ALIASES {
        return Err(invalid(format!(
            "Genre hierarchy exceeds the {MAX_IMPORTED_ALIASES} mapping limit."
        )));
    }
    match node {
        Value::String(name) => {
            let cleaned = clean_label(name, "Genre tree")?;
            if let Some(root_name) = root
                && genre::fold(&cleaned) != genre::fold(root_name)
            {
                out.push((cleaned, root_name.to_owned()));
            }
            Ok(())
        }
        Value::Object(map) => {
            for (parent_raw, children) in map {
                let parent = clean_label(parent_raw, "Genre tree")?;
                let effective_root = match root {
                    Some(existing) => {
                        if genre::fold(&parent) != genre::fold(existing) {
                            out.push((parent.clone(), existing.to_owned()));
                        }
                        existing
                    }
                    None => parent.as_str(),
                };
                match children {
                    Value::Null => {}
                    Value::Array(items) => {
                        for item in items {
                            collect_beets_node(item, Some(effective_root), depth + 1, out)?;
                        }
                    }
                    Value::String(_) | Value::Object(_) => {
                        collect_beets_node(children, Some(effective_root), depth + 1, out)?;
                    }
                    _ => {
                        return Err(invalid(format!(
                            "Unexpected entry under \"{parent}\" in genre hierarchy."
                        )));
                    }
                }
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                collect_beets_node(item, root, depth + 1, out)?;
            }
            Ok(())
        }
        _ => Err(invalid(
            "Expected genre names or nested lists in genre tree.",
        )),
    }
}

fn finalize_aliases(
    raw_aliases: Vec<GenreAlias>,
    warnings: &mut Vec<String>,
) -> Result<Vec<GenreAlias>, ManagementError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw_aliases.len());
    let mut skipped_duplicates = 0usize;
    for alias in raw_aliases {
        let folded = genre::fold(&alias.source);
        if folded.is_empty() {
            continue;
        }
        if !seen.insert(folded) {
            skipped_duplicates += 1;
            continue;
        }
        if out.len() >= MAX_IMPORTED_ALIASES {
            return Err(invalid(format!(
                "Imported file defines more than {MAX_IMPORTED_ALIASES} genre mappings."
            )));
        }
        out.push(alias);
    }
    if skipped_duplicates > 0 {
        warnings.push(format!(
            "Skipped {skipped_duplicates} duplicate source {} (kept first).",
            if skipped_duplicates == 1 {
                "mapping"
            } else {
                "mappings"
            }
        ));
    }
    Ok(out)
}

fn detect_flat_mode(map: &serde_json::Map<String, Value>) -> GenreImportMode {
    let mut any_array = false;
    let mut large_array = false;
    let mut group_like_votes = 0usize;
    let mut total_arrays = 0usize;

    for (key, value) in map {
        if let Value::Array(items) = value {
            any_array = true;
            total_arrays += 1;
            if items.len() > 3 {
                large_array = true;
            }
            let key_folded = genre::fold(key);
            let sub_matches = items
                .iter()
                .filter_map(Value::as_str)
                .filter(|item| {
                    let f = genre::fold(item);
                    f != key_folded && f.contains(&key_folded) && f.len() > key_folded.len()
                })
                .count();
            if sub_matches > 0 {
                group_like_votes += 1;
            }
        }
    }

    if !any_array {
        return GenreImportMode::SourceToTargets;
    }
    if large_array || (total_arrays > 0 && group_like_votes * 2 >= total_arrays) {
        GenreImportMode::GroupToSources
    } else {
        GenreImportMode::SourceToTargets
    }
}

/// Parse JSON or YAML genre rules (DroppedNeedle v1, beets `genres-tree.yaml`,
/// or flat source/group maps).
pub fn import_genre_rules(
    content: &str,
    mode: GenreImportMode,
) -> Result<GenreRulesImportResult, ManagementError> {
    let value = parse_document_value(content)?;
    let mut warnings = Vec::new();

    match value {
        Value::Array(nodes) => {
            let mut pairs = Vec::new();
            for node in &nodes {
                collect_beets_node(node, None, 1, &mut pairs)?;
            }
            let mut raw_aliases = Vec::with_capacity(pairs.len());
            for (source, target) in pairs {
                raw_aliases.push(build_alias(source, vec![target])?);
            }
            let aliases = finalize_aliases(raw_aliases, &mut warnings)?;
            Ok(GenreRulesImportResult {
                detected_format: GenreImportFormat::BeetsTree,
                aliases,
                allowlist: None,
                denylist: None,
                preferred_casing: None,
                casing: None,
                collapse_subgenres: None,
                maximum_count: None,
                warnings,
            })
        }
        Value::Object(map) => {
            if is_droppedneedle_v1_object(&map) {
                let mut raw_aliases = Vec::new();
                if let Some(mappings) = map.get("mappings") {
                    let Some(obj) = mappings.as_object() else {
                        return Err(invalid(
                            "`mappings` must be an object of source -> target(s).",
                        ));
                    };
                    for (raw_source, raw_targets) in obj {
                        let source = clean_label(raw_source, "Mapping source")?;
                        let targets =
                            value_to_strings(raw_targets, &format!("Mapping \"{source}\""))?;
                        raw_aliases.push(build_alias(source, targets)?);
                    }
                }
                if let Some(aliases_val) = map.get("aliases") {
                    let Some(items) = aliases_val.as_array() else {
                        return Err(invalid("`aliases` must be a list of alias objects."));
                    };
                    for item in items {
                        let parsed: GenreAlias = serde_json::from_value(item.clone())
                            .map_err(|_| invalid("Invalid entry in `aliases`."))?;
                        let source = clean_label(&parsed.source, "Alias source")?;
                        let resolved: Vec<String> = parsed
                            .resolved_targets()
                            .into_iter()
                            .map(|t| clean_label(t, "Alias target"))
                            .collect::<Result<Vec<_>, _>>()?;
                        raw_aliases.push(build_alias(source, resolved)?);
                    }
                }
                if let Some(groups_val) = map.get("groups") {
                    let Some(obj) = groups_val.as_object() else {
                        return Err(invalid(
                            "`groups` must be an object of target -> subgenres.",
                        ));
                    };
                    let mut grouped = BTreeMap::new();
                    append_group_entries(obj, &mut grouped)?;
                    for (_, (source, targets)) in grouped {
                        raw_aliases.push(build_alias(source, targets)?);
                    }
                }
                let allowlist = map
                    .get("allowlist")
                    .filter(|v| !v.is_null())
                    .map(|v| parse_string_list(v, "allowlist"))
                    .transpose()?;
                let denylist = map
                    .get("denylist")
                    .filter(|v| !v.is_null())
                    .map(|v| parse_string_list(v, "denylist"))
                    .transpose()?;
                let preferred_casing = map
                    .get("preferred_casing")
                    .filter(|v| !v.is_null())
                    .map(|v| parse_string_list(v, "preferred_casing"))
                    .transpose()?;
                let casing = map
                    .get("casing")
                    .filter(|v| !v.is_null())
                    .map(|v| {
                        serde_json::from_value::<GenreCasing>(v.clone())
                            .map_err(|_| invalid("Invalid `casing` value."))
                    })
                    .transpose()?;
                let collapse_subgenres = map
                    .get("collapse_subgenres")
                    .filter(|v| !v.is_null())
                    .map(|v| {
                        v.as_bool()
                            .ok_or_else(|| invalid("`collapse_subgenres` must be true or false."))
                    })
                    .transpose()?;
                let maximum_count = map
                    .get("maximum_count")
                    .filter(|v| !v.is_null())
                    .map(|v| {
                        let count = v
                            .as_i64()
                            .ok_or_else(|| invalid("`maximum_count` must be a whole number."))?;
                        if !(1..=100).contains(&count) {
                            return Err(invalid("`maximum_count` must be between 1 and 100."));
                        }
                        Ok(count)
                    })
                    .transpose()?;

                let aliases = finalize_aliases(raw_aliases, &mut warnings)?;
                return Ok(GenreRulesImportResult {
                    detected_format: GenreImportFormat::DroppedneedleV1,
                    aliases,
                    allowlist,
                    denylist,
                    preferred_casing,
                    casing,
                    collapse_subgenres,
                    maximum_count,
                    warnings,
                });
            }

            let effective_mode = match mode {
                GenreImportMode::Auto => detect_flat_mode(&map),
                other => other,
            };

            let (detected_format, raw_aliases) = match effective_mode {
                GenreImportMode::GroupToSources => {
                    let mut grouped = BTreeMap::new();
                    append_group_entries(&map, &mut grouped)?;
                    let mut out = Vec::with_capacity(grouped.len());
                    for (_, (source, targets)) in grouped {
                        out.push(build_alias(source, targets)?);
                    }
                    (GenreImportFormat::FlatGroupToSources, out)
                }
                GenreImportMode::SourceToTargets | GenreImportMode::Auto => {
                    let mut out = Vec::with_capacity(map.len());
                    for (raw_source, raw_targets) in &map {
                        let source = clean_label(raw_source, "Mapping source")?;
                        let targets =
                            value_to_strings(raw_targets, &format!("Mapping \"{source}\""))?;
                        out.push(build_alias(source, targets)?);
                    }
                    (GenreImportFormat::FlatSourceToTargets, out)
                }
            };
            let aliases = finalize_aliases(raw_aliases, &mut warnings)?;
            Ok(GenreRulesImportResult {
                detected_format,
                aliases,
                allowlist: None,
                denylist: None,
                preferred_casing: None,
                casing: None,
                collapse_subgenres: None,
                maximum_count: None,
                warnings,
            })
        }
        _ => Err(invalid(
            "Genre rules must be a JSON or YAML object or genre hierarchy list.",
        )),
    }
}

/// Format a YAML scalar string safely so it always round-trips through
/// `serde-saphyr` without ambiguity.
fn yaml_scalar(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let reserved = matches!(
        lower.as_str(),
        "" | "null"
            | "~"
            | "true"
            | "false"
            | "yes"
            | "no"
            | "on"
            | "off"
            | ".nan"
            | ".inf"
            | "-.inf"
    );
    let looks_numeric = !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | '_' | 'e' | 'E'));
    let needs_quotes = reserved
        || looks_numeric
        || value.starts_with(' ')
        || value.ends_with(' ')
        || value.starts_with('-')
        || value.starts_with('?')
        || value.chars().any(|ch| {
            matches!(
                ch,
                ':' | '#'
                    | '{'
                    | '}'
                    | '['
                    | ']'
                    | ','
                    | '&'
                    | '*'
                    | '!'
                    | '|'
                    | '>'
                    | '\''
                    | '"'
                    | '%'
                    | '@'
                    | '`'
                    | '\\'
                    | '\n'
                    | '\r'
                    | '\t'
            ) || ch.is_control()
        });
    if !needs_quotes {
        return value.to_owned();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            ch if ch.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(quoted, "\\u{:04x}", ch as u32);
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

fn casing_str(casing: GenreCasing) -> &'static str {
    match casing {
        GenreCasing::Vocabulary => "vocabulary",
        GenreCasing::TitleCase => "title_case",
        GenreCasing::PreserveInput => "preserve_input",
    }
}

/// Export a profile's genre rules as deterministic JSON or YAML.
pub fn export_profile_rules(
    settings: &GenreManagementSettings,
    format: GenreExportFormat,
) -> Result<String, ManagementError> {
    let mut mappings: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for alias in &settings.aliases {
        let targets: Vec<String> = alias
            .resolved_targets()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if !alias.source.trim().is_empty() && !targets.is_empty() {
            mappings.insert(alias.source.trim().to_owned(), targets);
        }
    }

    match format {
        GenreExportFormat::Json => {
            let mappings_json: serde_json::Map<String, Value> = mappings
                .into_iter()
                .map(|(source, targets)| {
                    let val = if targets.len() == 1 {
                        Value::String(targets[0].clone())
                    } else {
                        Value::Array(targets.into_iter().map(Value::String).collect())
                    };
                    (source, val)
                })
                .collect();
            let doc = serde_json::json!({
                "format": "droppedneedle-genre-rules",
                "version": 1,
                "collapse_subgenres": settings.collapse_subgenres,
                "casing": settings.casing,
                "maximum_count": settings.maximum_count,
                "mappings": mappings_json,
                "allowlist": settings.allowlist,
                "denylist": settings.denylist,
                "preferred_casing": settings.preferred_casing,
            });
            let mut text = serde_json::to_string_pretty(&doc)
                .map_err(|cause| ManagementError::Invalid(cause.to_string()))?;
            text.push('\n');
            Ok(text)
        }
        GenreExportFormat::Yaml => {
            let mut out = String::new();
            out.push_str("format: droppedneedle-genre-rules\n");
            out.push_str("version: 1\n");
            out.push_str(&format!(
                "collapse_subgenres: {}\n",
                if settings.collapse_subgenres {
                    "true"
                } else {
                    "false"
                }
            ));
            out.push_str(&format!("casing: {}\n", casing_str(settings.casing)));
            out.push_str(&format!("maximum_count: {}\n", settings.maximum_count));
            if mappings.is_empty() {
                out.push_str("mappings: {}\n");
            } else {
                out.push_str("mappings:\n");
                for (source, targets) in &mappings {
                    if targets.len() == 1 {
                        out.push_str(&format!(
                            "  {}: {}\n",
                            yaml_scalar(source),
                            yaml_scalar(&targets[0])
                        ));
                    } else {
                        out.push_str(&format!("  {}:\n", yaml_scalar(source)));
                        for target in targets {
                            out.push_str(&format!("    - {}\n", yaml_scalar(target)));
                        }
                    }
                }
            }
            for (name, list) in [
                ("allowlist", &settings.allowlist),
                ("denylist", &settings.denylist),
                ("preferred_casing", &settings.preferred_casing),
            ] {
                if list.is_empty() {
                    out.push_str(&format!("{name}: []\n"));
                } else {
                    out.push_str(&format!("{name}:\n"));
                    for item in list {
                        out.push_str(&format!("  - {}\n", yaml_scalar(item)));
                    }
                }
            }
            Ok(out)
        }
    }
}

/// Export the library's current distinct genre labels as an editable mapping template.
pub fn export_library_genres(
    genres: &[String],
    format: GenreExportFormat,
) -> Result<String, ManagementError> {
    let mut ordered: BTreeMap<String, String> = BTreeMap::new();
    for name in genres {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            ordered.insert(trimmed.to_owned(), trimmed.to_owned());
        }
    }
    match format {
        GenreExportFormat::Json => {
            let mappings: serde_json::Map<String, Value> = ordered
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
            let doc = serde_json::json!({
                "format": "droppedneedle-genre-rules",
                "version": 1,
                "mappings": mappings,
            });
            let mut text = serde_json::to_string_pretty(&doc)
                .map_err(|cause| ManagementError::Invalid(cause.to_string()))?;
            text.push('\n');
            Ok(text)
        }
        GenreExportFormat::Yaml => {
            let mut out = String::new();
            out.push_str("format: droppedneedle-genre-rules\n");
            out.push_str("version: 1\n");
            if ordered.is_empty() {
                out.push_str("mappings: {}\n");
            } else {
                out.push_str("mappings:\n");
                for (k, v) in &ordered {
                    out.push_str(&format!("  {}: {}\n", yaml_scalar(k), yaml_scalar(v)));
                }
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_export_roundtrip_and_untrusted_yaml_budget() {
        let settings = GenreManagementSettings {
            collapse_subgenres: true,
            casing: GenreCasing::TitleCase,
            maximum_count: 3,
            allowlist: vec!["Rock".to_owned(), "Pop Rock".to_owned(), "R&B".to_owned()],
            denylist: vec!["seen live".to_owned()],
            preferred_casing: vec!["Lo-Fi".to_owned()],
            aliases: vec![
                GenreAlias {
                    source: "Pop-Rock".to_owned(),
                    target: "Rock".to_owned(),
                    targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
                },
                GenreAlias {
                    source: "r & b: classic".to_owned(),
                    target: "R&B".to_owned(),
                    targets: Vec::new(),
                },
            ],
            ..GenreManagementSettings::default()
        };

        // YAML and JSON roundtrip byte-cleanly through import_genre_rules.
        for format in [GenreExportFormat::Yaml, GenreExportFormat::Json] {
            let exported = export_profile_rules(&settings, format).expect("export");
            let imported = import_genre_rules(&exported, GenreImportMode::Auto).expect("re-import");
            assert_eq!(imported.detected_format, GenreImportFormat::DroppedneedleV1);
            assert_eq!(imported.collapse_subgenres, Some(true));
            assert_eq!(imported.casing, Some(GenreCasing::TitleCase));
            assert_eq!(imported.maximum_count, Some(3));
            assert_eq!(
                imported.allowlist.as_deref(),
                Some(settings.allowlist.as_slice())
            );
            assert_eq!(
                imported.denylist.as_deref(),
                Some(settings.denylist.as_slice())
            );
            assert_eq!(imported.aliases.len(), 2);
            let pop_rock = imported
                .aliases
                .iter()
                .find(|a| a.source == "Pop-Rock")
                .expect("Pop-Rock alias");
            assert_eq!(pop_rock.target, "Rock");
            assert_eq!(pop_rock.targets, vec!["Rock", "Pop Rock"]);
        }

        // beets genres-tree.yaml flattening.
        let beets = r#"
- rock:
  - alternative rock:
    - grunge
    - shoegaze
  - punk rock
- metal:
  - death metal
"#;
        let beets_res = import_genre_rules(beets, GenreImportMode::Auto).expect("beets tree");
        assert_eq!(beets_res.detected_format, GenreImportFormat::BeetsTree);
        assert!(
            beets_res
                .aliases
                .iter()
                .any(|a| a.source == "grunge" && a.target == "rock")
        );
        assert!(
            beets_res
                .aliases
                .iter()
                .any(|a| a.source == "death metal" && a.target == "metal")
        );

        // Flat source->targets vs group->sources.
        let flat_groups = r#"
Rock:
  - classic rock
  - indie rock
  - hard rock
  - stoner rock
"#;
        let group_res = import_genre_rules(flat_groups, GenreImportMode::Auto).expect("groups");
        assert_eq!(
            group_res.detected_format,
            GenreImportFormat::FlatGroupToSources
        );
        assert_eq!(group_res.aliases.len(), 4);
        assert!(group_res.aliases.iter().all(|a| a.target == "Rock"));

        // Non-\n\r\t control characters escape cleanly as \uXXXX in YAML export.
        assert_eq!(yaml_scalar("bad\x07tag"), "\"bad\\u0007tag\"");

        // Hostile YAML rejection: valid-shape inputs proving each specific guard trips.
        let anchor_bomb = "a: &a [\"Rock\", \"Pop\"]\nb: *a\n";
        assert!(import_genre_rules(anchor_bomb, GenreImportMode::Auto).is_err());

        let dup_keys = "rock: Rock\nrock: Metal\n";
        assert!(import_genre_rules(dup_keys, GenreImportMode::Auto).is_err());

        let multi_doc = "a: b\n---\nc: d\n";
        assert!(import_genre_rules(multi_doc, GenreImportMode::Auto).is_err());

        let mut deep_yaml = String::new();
        for level in 0..16 {
            deep_yaml.push_str(&"  ".repeat(level));
            deep_yaml.push_str(&format!("- g{level}:\n"));
        }
        deep_yaml.push_str(&"  ".repeat(16));
        deep_yaml.push_str("- leaf\n");
        assert!(import_genre_rules(&deep_yaml, GenreImportMode::Auto).is_err());

        let json_core = "{\"rock\": \"Rock\"}";
        let huge = format!(
            "{}{json_core}",
            " ".repeat(MAX_GENRE_IMPORT_BYTES + 1 - json_core.len())
        );
        assert_eq!(huge.len(), MAX_GENRE_IMPORT_BYTES + 1);
        assert!(import_genre_rules(&huge, GenreImportMode::Auto).is_err());
    }
}
