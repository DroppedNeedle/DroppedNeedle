//! Code card HTML `<script id="dn-card">` manifest extraction, capability
//! validation, and per-card setting spec validation.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;

use super::super::models::{
    CardAction, CardCapabilities, CardPluginCapability, CardSettingKind, CardSettingSpec,
    CardStock, MAX_DEFINITION_BYTES,
};
use super::{
    CANONICAL_READS, MAX_ACTIONS, MAX_FEEDS, MAX_PLUGINS, MAX_READS, ValidationError,
    is_lower_ident, is_valid_feed_slug, validate_description, validate_plugin_name,
    validate_plugin_path, validate_title,
};
use crate::layouts::models::{CardSettingValue, WidgetWidth};

const MAX_SETTINGS: usize = 6;
const MAX_SETTING_LABEL_CHARS: usize = 40;
const MAX_SETTING_TEXT_LEN: u32 = 140;

/// Raw code card manifest decoded from `<script type="application/json" id="dn-card">`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCodeManifest {
    api: u32,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    sizes: Option<Vec<WidgetWidth>>,
    #[serde(default)]
    default_width: Option<WidgetWidth>,
    #[serde(default)]
    rows: Option<Vec<u8>>,
    #[serde(default)]
    default_rows: Option<u8>,
    #[serde(default)]
    stock: Option<CardStock>,
    #[serde(default)]
    reads: Vec<String>,
    #[serde(default)]
    does: Vec<CardAction>,
    #[serde(default)]
    storage: bool,
    #[serde(default)]
    plugins: Vec<CardPluginCapability>,
    #[serde(default)]
    feeds: Vec<String>,
    #[serde(default)]
    settings: Vec<CardSettingSpec>,
}

/// Decoded and validated code card manifest fields used by import and validation.
#[derive(Debug, Clone)]
pub struct ParsedCodeManifest {
    pub name: String,
    pub description: String,
    pub stock: CardStock,
    pub default_width: WidgetWidth,
    pub default_rows: u8,
    pub capabilities: CardCapabilities,
}

/// Validate raw Code Card HTML and parse its required `<script
/// type="application/json" id="dn-card">` manifest block.
///
/// When `effective_stock` is provided (create/update requests), an omitted
/// manifest `sizes` array derives its defaults from that stock (omitting
/// `full` for `paper`).
pub fn validate_code_html(
    html: &str,
    effective_stock: Option<CardStock>,
) -> Result<ParsedCodeManifest, ValidationError> {
    if html.trim().is_empty() {
        return Err(ValidationError::on("html", "Card HTML cannot be empty."));
    }
    if html.len() > MAX_DEFINITION_BYTES as usize {
        return Err(ValidationError::on(
            "html",
            format!("Code card HTML exceeds the {MAX_DEFINITION_BYTES}-byte limit."),
        ));
    }
    if html
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return Err(ValidationError::on(
            "html",
            "Code card HTML may not contain control characters other than tab or newline.",
        ));
    }

    let manifest_json = extract_manifest_json(html)?;
    let raw: RawCodeManifest = serde_json::from_str(manifest_json).map_err(|err| {
        ValidationError::on(
            "manifest",
            format!("The dn-card manifest JSON is invalid: {err}"),
        )
    })?;

    validate_raw_manifest(raw, effective_stock)
}

fn validate_raw_manifest(
    raw: RawCodeManifest,
    effective_stock: Option<CardStock>,
) -> Result<ParsedCodeManifest, ValidationError> {
    if raw.api != 1 {
        return Err(ValidationError::on(
            "manifest.api",
            "Manifest api must be 1.",
        ));
    }
    let name = validate_title(&raw.name)
        .map_err(|err| ValidationError::on("manifest.name", err.message))?;
    let description = validate_description(&raw.description)
        .map_err(|err| ValidationError::on("manifest.description", err.message))?;

    let manifest_stock = raw.stock.unwrap_or(CardStock::Plain);
    if !manifest_stock.allowed_for_code() {
        return Err(ValidationError::on(
            "manifest.stock",
            "Code card manifest stock must be plain, bordered, or paper.",
        ));
    }
    let stock = effective_stock.unwrap_or(manifest_stock);
    if !stock.allowed_for_code() {
        return Err(ValidationError::on(
            "stock",
            "Code cards support plain, bordered, or paper stock only.",
        ));
    }

    let sizes = match raw.sizes {
        Some(list) => {
            if list.is_empty() || list.len() > 4 {
                return Err(ValidationError::on(
                    "manifest.sizes",
                    "Manifest sizes must list 1 to 4 widths.",
                ));
            }
            let mut seen = HashSet::with_capacity(list.len());
            for &w in &list {
                if !seen.insert(w) {
                    return Err(ValidationError::on(
                        "manifest.sizes",
                        "Manifest sizes must not repeat widths.",
                    ));
                }
                if w == WidgetWidth::Full && !stock.allows_full_width() {
                    return Err(ValidationError::on(
                        "manifest.sizes",
                        "Paper stock cards cannot list full width.",
                    ));
                }
            }
            list
        }
        None => {
            if stock.allows_full_width() {
                vec![
                    WidgetWidth::Half,
                    WidgetWidth::ThreeQuarter,
                    WidgetWidth::Full,
                ]
            } else {
                vec![WidgetWidth::Half, WidgetWidth::ThreeQuarter]
            }
        }
    };

    let default_width = match raw.default_width {
        Some(w) => {
            if !sizes.contains(&w) {
                return Err(ValidationError::on(
                    "manifest.default_width",
                    "Manifest default_width must be included in sizes.",
                ));
            }
            w
        }
        None => sizes[0],
    };

    let rows = match raw.rows {
        Some(list) => {
            if list.is_empty() || list.len() > 3 {
                return Err(ValidationError::on(
                    "manifest.rows",
                    "Manifest rows must list 1 to 3 row heights.",
                ));
            }
            let mut seen = HashSet::with_capacity(list.len());
            for &r in &list {
                if !(1..=3).contains(&r) {
                    return Err(ValidationError::on(
                        "manifest.rows",
                        "Manifest row heights must be 1, 2, or 3.",
                    ));
                }
                if !seen.insert(r) {
                    return Err(ValidationError::on(
                        "manifest.rows",
                        "Manifest rows must not repeat heights.",
                    ));
                }
            }
            list
        }
        None => vec![1],
    };

    let default_rows = match raw.default_rows {
        Some(r) => {
            if !rows.contains(&r) {
                return Err(ValidationError::on(
                    "manifest.default_rows",
                    "Manifest default_rows must be included in rows.",
                ));
            }
            r
        }
        None => rows[0],
    };

    if raw.reads.len() > MAX_READS {
        return Err(ValidationError::on(
            "manifest.reads",
            format!("Manifest may declare at most {MAX_READS} reads."),
        ));
    }
    let mut seen_reads = HashSet::with_capacity(raw.reads.len());
    for read in &raw.reads {
        if !CANONICAL_READS.contains(&read.as_str()) {
            return Err(ValidationError::on(
                "manifest.reads",
                format!("Unknown read feed '{read}'."),
            ));
        }
        if !seen_reads.insert(read.as_str()) {
            return Err(ValidationError::on(
                "manifest.reads",
                format!("Duplicate read feed '{read}'."),
            ));
        }
    }

    if raw.does.len() > MAX_ACTIONS {
        return Err(ValidationError::on(
            "manifest.does",
            format!("Manifest may declare at most {MAX_ACTIONS} actions."),
        ));
    }
    let mut seen_does = HashSet::with_capacity(raw.does.len());
    for &action in &raw.does {
        if !seen_does.insert(action) {
            return Err(ValidationError::on(
                "manifest.does",
                "Manifest does must not repeat actions.",
            ));
        }
    }

    if raw.plugins.len() > MAX_PLUGINS {
        return Err(ValidationError::on(
            "manifest.plugins",
            format!("Manifest may declare at most {MAX_PLUGINS} plugin routes."),
        ));
    }
    let mut seen_plugins = HashSet::with_capacity(raw.plugins.len());
    for entry in &raw.plugins {
        validate_plugin_name(&entry.plugin)?;
        validate_plugin_path(&entry.path)?;
        if !seen_plugins.insert((entry.plugin.as_str(), entry.method, entry.path.as_str())) {
            return Err(ValidationError::on(
                "manifest.plugins",
                "Manifest plugins must not repeat the same route.",
            ));
        }
    }

    if raw.feeds.len() > MAX_FEEDS {
        return Err(ValidationError::on(
            "manifest.feeds",
            format!("Manifest may declare at most {MAX_FEEDS} named feeds."),
        ));
    }
    let mut seen_feeds = HashSet::with_capacity(raw.feeds.len());
    for slug in &raw.feeds {
        if !is_valid_feed_slug(slug) {
            return Err(ValidationError::on(
                "manifest.feeds",
                format!("Invalid feed slug '{slug}'."),
            ));
        }
        if !seen_feeds.insert(slug.as_str()) {
            return Err(ValidationError::on(
                "manifest.feeds",
                format!("Duplicate feed slug '{slug}'."),
            ));
        }
    }

    if raw.settings.len() > MAX_SETTINGS {
        return Err(ValidationError::on(
            "manifest.settings",
            format!("Manifest may declare at most {MAX_SETTINGS} settings."),
        ));
    }
    let mut seen_settings = HashSet::with_capacity(raw.settings.len());
    let mut normalized_settings = Vec::with_capacity(raw.settings.len());
    for spec in raw.settings {
        let validated = validate_setting_spec(spec)?;
        if !seen_settings.insert(validated.id.clone()) {
            return Err(ValidationError::on(
                "manifest.settings",
                format!("Duplicate setting id '{}'.", validated.id),
            ));
        }
        normalized_settings.push(validated);
    }

    let uses_personal_sources = raw
        .reads
        .iter()
        .any(|read| read.starts_with("smart_playlists.") || read == "sound.clock");

    Ok(ParsedCodeManifest {
        name,
        description,
        stock,
        default_width,
        default_rows,
        capabilities: CardCapabilities {
            reads: raw.reads,
            does: raw.does,
            storage: raw.storage,
            plugins: raw.plugins,
            feeds: raw.feeds,
            settings: normalized_settings,
            sizes,
            rows,
            uses_personal_sources,
            has_custom_code: false,
        },
    })
}

fn validate_setting_spec(mut spec: CardSettingSpec) -> Result<CardSettingSpec, ValidationError> {
    if !is_lower_ident(&spec.id, 32) {
        return Err(ValidationError::on(
            "manifest.settings",
            format!("Invalid setting id '{}'.", spec.id),
        ));
    }
    if spec.label.chars().any(char::is_control) {
        return Err(ValidationError::on(
            "manifest.settings",
            "Setting label may not contain control characters.",
        ));
    }
    let label = spec.label.trim();
    if label.is_empty() || label.chars().count() > MAX_SETTING_LABEL_CHARS {
        return Err(ValidationError::on(
            "manifest.settings",
            format!("Setting label must be 1 to {MAX_SETTING_LABEL_CHARS} characters."),
        ));
    }
    spec.label = label.to_owned();

    match spec.kind {
        CardSettingKind::Choice => {
            if !(2..=12).contains(&spec.options.len()) {
                return Err(ValidationError::on(
                    "manifest.settings",
                    format!("Choice setting '{}' needs 2 to 12 options.", spec.id),
                ));
            }
            let mut seen = HashSet::with_capacity(spec.options.len());
            for opt in &mut spec.options {
                if opt.chars().any(char::is_control) {
                    return Err(ValidationError::on(
                        "manifest.settings",
                        "Choice option may not contain control characters.",
                    ));
                }
                let trimmed = opt.trim();
                if trimmed.is_empty() || trimmed.chars().count() > MAX_SETTING_LABEL_CHARS {
                    return Err(ValidationError::on(
                        "manifest.settings",
                        format!("Choice option must be 1 to {MAX_SETTING_LABEL_CHARS} characters."),
                    ));
                }
                *opt = trimmed.to_owned();
                if !seen.insert(opt.clone()) {
                    return Err(ValidationError::on(
                        "manifest.settings",
                        format!("Choice setting '{}' repeats option '{opt}'.", spec.id),
                    ));
                }
            }
            if let Some(default) = &spec.default {
                match default {
                    CardSettingValue::Text(val) if spec.options.contains(val) => {}
                    _ => {
                        return Err(ValidationError::on(
                            "manifest.settings",
                            format!(
                                "Default for choice setting '{}' must be one of its options.",
                                spec.id
                            ),
                        ));
                    }
                }
            }
        }
        CardSettingKind::Number => {
            if let (Some(min), Some(max)) = (spec.min, spec.max)
                && min > max
            {
                return Err(ValidationError::on(
                    "manifest.settings",
                    format!("Number setting '{}' has min greater than max.", spec.id),
                ));
            }
            if let Some(default) = &spec.default {
                match default {
                    CardSettingValue::Int(n) => {
                        if let Some(min) = spec.min
                            && *n < min
                        {
                            return Err(ValidationError::on(
                                "manifest.settings",
                                format!("Default for setting '{}' is below min.", spec.id),
                            ));
                        }
                        if let Some(max) = spec.max
                            && *n > max
                        {
                            return Err(ValidationError::on(
                                "manifest.settings",
                                format!("Default for setting '{}' is above max.", spec.id),
                            ));
                        }
                    }
                    _ => {
                        return Err(ValidationError::on(
                            "manifest.settings",
                            format!(
                                "Default for number setting '{}' must be an integer.",
                                spec.id
                            ),
                        ));
                    }
                }
            }
        }
        CardSettingKind::Switch => {
            if let Some(default) = &spec.default
                && !matches!(default, CardSettingValue::Bool(_))
            {
                return Err(ValidationError::on(
                    "manifest.settings",
                    format!(
                        "Default for switch setting '{}' must be a boolean.",
                        spec.id
                    ),
                ));
            }
        }
        CardSettingKind::Text => {
            if let Some(max_len) = spec.max_length
                && !(1..=MAX_SETTING_TEXT_LEN).contains(&max_len)
            {
                return Err(ValidationError::on(
                    "manifest.settings",
                    format!(
                        "Text setting '{}' max_length must be 1 to {MAX_SETTING_TEXT_LEN}.",
                        spec.id
                    ),
                ));
            }
            let cap = spec.max_length.unwrap_or(MAX_SETTING_TEXT_LEN) as usize;
            if let Some(default) = &spec.default {
                match default {
                    CardSettingValue::Text(val)
                        if !val.chars().any(char::is_control) && val.chars().count() <= cap => {}
                    _ => {
                        return Err(ValidationError::on(
                            "manifest.settings",
                            format!(
                                "Default for text setting '{}' must be a valid string.",
                                spec.id
                            ),
                        ));
                    }
                }
            }
        }
        CardSettingKind::Artist | CardSettingKind::Genre | CardSettingKind::Playlist => {
            if let Some(default) = &spec.default {
                match default {
                    CardSettingValue::Text(val)
                        if !val.chars().any(char::is_control) && val.chars().count() <= 128 => {}
                    _ => {
                        return Err(ValidationError::on(
                            "manifest.settings",
                            format!("Default for setting '{}' must be a string.", spec.id),
                        ));
                    }
                }
            }
        }
    }

    Ok(spec)
}

/// Extract the JSON payload from the single required
/// `<script type="application/json" id="dn-card">...</script>` block.
fn extract_manifest_json(html: &str) -> Result<&str, ValidationError> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut found: Option<&str> = None;

    while pos < len {
        // Find next '<'
        let Some(rel) = bytes[pos..].iter().position(|&b| b == b'<') else {
            break;
        };
        let tag_start = pos + rel;
        // Skip HTML comments <!-- ... -->
        if bytes[tag_start..].starts_with(b"<!--") {
            match find_bytes(&bytes[tag_start + 4..], b"-->") {
                Some(end) => {
                    pos = tag_start + 4 + end + 3;
                    continue;
                }
                None => break,
            }
        }
        if !starts_with_script_open(&bytes[tag_start..]) {
            pos = tag_start + 1;
            continue;
        }
        let attr_start = tag_start + 7; // after "<script"
        let Some(tag_end) = find_tag_end(bytes, attr_start) else {
            return Err(ValidationError::on(
                "manifest",
                "Unclosed <script> opening tag in card HTML.",
            ));
        };
        let attrs = parse_tag_attrs(&html[attr_start..tag_end]);
        let content_start = tag_end + 1;
        let Some((content_end, after_close)) = find_script_close(bytes, content_start) else {
            return Err(ValidationError::on(
                "manifest",
                "Unclosed <script> tag in card HTML.",
            ));
        };

        if attrs.get("id").is_some_and(|v| v == "dn-card") {
            let mime = attrs
                .get("type")
                .map(|v| v.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if mime != "application/json" {
                return Err(ValidationError::on(
                    "manifest",
                    "The dn-card manifest <script> must have type=\"application/json\".",
                ));
            }
            if found.is_some() {
                return Err(ValidationError::on(
                    "manifest",
                    "Only one <script id=\"dn-card\"> manifest block is allowed.",
                ));
            }
            found = Some(html[content_start..content_end].trim());
        }

        pos = after_close;
    }

    found.ok_or_else(|| {
        ValidationError::on(
            "manifest",
            "Code cards must include a <script type=\"application/json\" id=\"dn-card\"> manifest block.",
        )
    })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn starts_with_script_open(slice: &[u8]) -> bool {
    if slice.len() < 8 {
        return false;
    }
    slice[..7].eq_ignore_ascii_case(b"<script")
        && (slice[7].is_ascii_whitespace() || slice[7] == b'>' || slice[7] == b'/')
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

fn find_script_close(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut i = start;
    while i + 9 <= bytes.len() {
        if bytes[i] == b'<'
            && bytes[i..].len() >= 9
            && bytes[i..i + 8].eq_ignore_ascii_case(b"</script")
        {
            let mut j = i + 8;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'>' {
                return Some((i, j + 1));
            }
        }
        i += 1;
    }
    None
}

fn parse_tag_attrs(raw: &str) -> BTreeMap<String, String> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut attrs = BTreeMap::new();

    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let name_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let name = raw[name_start..i].to_ascii_lowercase();
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                let val = raw[val_start..i].to_owned();
                if i < len {
                    i += 1;
                }
                val
            } else {
                let val_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                raw[val_start..i].to_owned()
            }
        } else {
            String::new()
        };
        if !name.is_empty() {
            attrs.insert(name, value);
        }
    }
    attrs
}
