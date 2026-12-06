//! Strict validation for custom cards (code manifests, visual schemas,
//! canonical `content_hash`, KV keys/values, and portable export/import).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use super::models::{
    CardAction, CardCapabilities, CardDefinition, CardPluginCapability, CardSettingKind,
    CardSettingSpec, CardStock, CustomBlockCode, CustomCardKind, MAX_CAPABILITIES_BYTES,
    MAX_CUSTOM_BLOCK_HEIGHT, MAX_CUSTOM_BLOCK_HTML_BYTES, MAX_DEFINITION_BYTES,
    MAX_STATE_VALUE_BYTES, MAX_STORED_DEFINITION_BYTES, MAX_VISUAL_CUSTOM_BLOCKS,
    MIN_CUSTOM_BLOCK_HEIGHT, PortableVisualCardFile, VisualBand, VisualBlock, VisualBlockKind,
    VisualBreakpoint, VisualCardDefinition, VisualSource, card_runs_code,
};
use crate::layouts::models::{CardSettingValue, WidgetWidth};

/// Portable visual card export envelope identifier.
pub const PORTABLE_VISUAL_FORMAT: &str = "droppedneedle.card";
/// Maximum raw bytes accepted by `POST /api/v3/custom-cards/import`.
pub const MAX_IMPORT_BYTES: usize = 131_072;

const MAX_TITLE_CHARS: usize = 60;
const MAX_DESCRIPTION_CHARS: usize = 200;
const MAX_READS: usize = 8;
const MAX_ACTIONS: usize = 6;
const MAX_PLUGINS: usize = 8;
const MAX_FEEDS: usize = 4;
const MAX_SETTINGS: usize = 6;
const MAX_SETTING_LABEL_CHARS: usize = 40;
const MAX_SETTING_TEXT_LEN: u32 = 140;
const MAX_VISUAL_SOURCES: usize = 3;
const MAX_VISUAL_BANDS: usize = 4;
const MAX_VISUAL_BLOCKS_PER_COL: usize = 12;
const MAX_VISUAL_TOTAL_BLOCKS: usize = 24;
const MAX_VISUAL_SOURCE_PARAMS: usize = 16;
const MAX_VISUAL_BLOCK_OPTIONS: usize = 8;
const MAX_KV_KEY_BYTES: usize = 64;

/// Canonical built-in read-only data feeds available to custom cards.
/// Zero ListenBrainz or MetaBrainz network calls.
pub const CANONICAL_READS: &[&str] = &[
    "library.stats",
    "library.albums",
    "library.artists",
    "library.tracks",
    "library.genres",
    "library.decades",
    "library.formats",
    "library.album_tracks",
    "library.artist",
    "library.artist_albums",
    "library.artist_gap",
    "playlists.list",
    "playlists.tracks",
    "smart_playlists.list",
    "smart_playlists.tracks",
    "listening.recent",
    "listening.top_albums",
    "listening.year",
    "discover.pick",
    "discover.week",
    "discover.later",
    "following.concerts",
    "following.releases",
    "requests.mine",
    "player.now",
    "admin.downloads",
    "admin.health",
];

/// Validation error mapped to `400 INVALID_CARD` or `400 INVALID_CARD_STATE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub message: String,
    pub field: Option<String>,
}

impl ValidationError {
    fn on(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            field: Some(field.into()),
        }
    }
}

/// Validated, normalized card payload ready for persistence.
#[derive(Debug, Clone)]
pub struct ValidatedCard {
    pub kind: CustomCardKind,
    pub title: String,
    pub description: String,
    pub stock: CardStock,
    pub default_width: WidgetWidth,
    pub default_rows: u8,
    pub definition: CardDefinition,
    pub definition_json: String,
    pub capabilities: CardCapabilities,
    pub capabilities_json: String,
}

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

/// Validate and normalize card metadata + definition, computing
/// `capabilities_json` and `definition_json`.
#[allow(clippy::too_many_arguments)]
pub fn validate_card(
    kind: CustomCardKind,
    title: &str,
    description: &str,
    stock: CardStock,
    default_width: WidgetWidth,
    default_rows: u8,
    definition: CardDefinition,
) -> Result<ValidatedCard, ValidationError> {
    if definition.kind() != kind {
        return Err(ValidationError::on(
            "definition",
            "Card definition kind does not match the card kind.",
        ));
    }

    let title = validate_title(title)?;
    let description = validate_description(description)?;

    if !(1..=3).contains(&default_rows) {
        return Err(ValidationError::on(
            "default_rows",
            "Default rows must be between 1 and 3.",
        ));
    }
    if kind == CustomCardKind::Code && !stock.allowed_for_code() {
        return Err(ValidationError::on(
            "stock",
            "Code cards support plain, bordered, or paper stock only.",
        ));
    }
    if default_width == WidgetWidth::Full && !stock.allows_full_width() {
        return Err(ValidationError::on(
            "default_width",
            "Full-width cards cannot use paper or torn stock.",
        ));
    }

    let (normalized_def, capabilities) = match definition {
        CardDefinition::Code { html } => {
            let parsed = validate_code_html(&html, Some(stock))?;
            if stock == CardStock::Paper && parsed.capabilities.sizes.contains(&WidgetWidth::Full) {
                return Err(ValidationError::on(
                    "stock",
                    "Paper stock cannot declare full width in the card manifest.",
                ));
            }
            (CardDefinition::Code { html }, parsed.capabilities)
        }
        CardDefinition::Visual(visual) => {
            let (visual, caps) = validate_visual_definition(visual, stock)?;
            (CardDefinition::Visual(visual), caps)
        }
    };

    if !capabilities.sizes.is_empty() && !capabilities.sizes.contains(&default_width) {
        return Err(ValidationError::on(
            "default_width",
            "Default width must be one of the card's declared sizes.",
        ));
    }
    if !capabilities.rows.is_empty() && !capabilities.rows.contains(&default_rows) {
        return Err(ValidationError::on(
            "default_rows",
            "Default rows must be one of the card's declared row heights.",
        ));
    }

    let definition_json = serde_json::to_string(&normalized_def).map_err(|err| {
        ValidationError::on("definition", format!("Could not encode card: {err}"))
    })?;
    let max_json_bytes = if card_runs_code(kind, &capabilities) {
        MAX_STORED_DEFINITION_BYTES
    } else {
        MAX_DEFINITION_BYTES as usize
    };
    if definition_json.len() > max_json_bytes {
        return Err(ValidationError::on(
            "definition",
            format!("Card definition exceeds the {max_json_bytes}-byte storage limit."),
        ));
    }

    let capabilities_json = serde_json::to_string(&capabilities).map_err(|err| {
        ValidationError::on(
            "manifest",
            format!("Could not encode card capabilities: {err}"),
        )
    })?;
    if capabilities_json.len() > MAX_CAPABILITIES_BYTES {
        return Err(ValidationError::on(
            "manifest",
            format!(
                "Card capabilities exceed the {MAX_CAPABILITIES_BYTES}-byte limit (check manifest settings)."
            ),
        ));
    }

    Ok(ValidatedCard {
        kind,
        title,
        description,
        stock,
        default_width,
        default_rows,
        definition: normalized_def,
        definition_json,
        capabilities,
        capabilities_json,
    })
}

/// Compute canonical SHA-256 hex digest over `(revision, title, description,
/// stock, default_width, default_rows, definition_json)` so metadata edits
/// always bust `ETag` and frontend `staleTime: Infinity`.
#[must_use]
pub fn compute_content_hash(
    revision: i64,
    title: &str,
    description: &str,
    stock: CardStock,
    default_width: WidgetWidth,
    default_rows: u8,
    definition_json: &str,
) -> String {
    let payload = serde_json::to_vec(&(
        revision,
        title,
        description,
        stock.as_str(),
        default_width.as_str(),
        default_rows,
        definition_json,
    ))
    .unwrap_or_default();
    let digest = Sha256::digest(&payload);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Validate a title string and return its trimmed form.
pub fn validate_title(raw: &str) -> Result<String, ValidationError> {
    if raw.chars().any(char::is_control) {
        return Err(ValidationError::on(
            "title",
            "Card title may not contain control characters.",
        ));
    }
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > MAX_TITLE_CHARS {
        return Err(ValidationError::on(
            "title",
            format!("Card title must be 1 to {MAX_TITLE_CHARS} characters."),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate a card description and return its trimmed form.
pub fn validate_description(raw: &str) -> Result<String, ValidationError> {
    if raw.chars().any(char::is_control) {
        return Err(ValidationError::on(
            "description",
            "Card description may not contain control characters.",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(ValidationError::on(
            "description",
            format!("Card description must be at most {MAX_DESCRIPTION_CHARS} characters."),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate a KV state key (`^[A-Za-z0-9_.:-]{1,64}$`).
pub fn validate_state_key(key: &str) -> Result<(), ValidationError> {
    if key.is_empty() || key.len() > MAX_KV_KEY_BYTES {
        return Err(ValidationError::on(
            "key",
            format!("State key must be 1 to {MAX_KV_KEY_BYTES} characters."),
        ));
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
    {
        return Err(ValidationError::on(
            "key",
            "State key may contain only ASCII letters, digits, '_', '.', ':', and '-'.",
        ));
    }
    Ok(())
}

/// Validate and serialize a single KV state value (`<= 16,384` bytes UTF-8 JSON).
pub fn validate_state_value(value: &serde_json::Value) -> Result<String, ValidationError> {
    let serialized = serde_json::to_string(value)
        .map_err(|err| ValidationError::on("value", format!("Invalid JSON value: {err}")))?;
    if serialized.len() > MAX_STATE_VALUE_BYTES {
        return Err(ValidationError::on(
            "value",
            format!("State value exceeds the {MAX_STATE_VALUE_BYTES}-byte limit."),
        ));
    }
    Ok(serialized)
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

/// Parse an imported `.dncard.json` or `.dncard.html` payload, auto-detecting
/// format and validating strictly.
pub fn parse_import_payload(content: &str) -> Result<ValidatedCard, ValidationError> {
    if content.len() > MAX_IMPORT_BYTES {
        return Err(ValidationError::on(
            "content",
            format!("Imported card exceeds the {MAX_IMPORT_BYTES}-byte limit."),
        ));
    }
    let stripped = content.strip_prefix('\u{feff}').unwrap_or(content);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Err(ValidationError::on(
            "content",
            "Imported card content cannot be empty.",
        ));
    }

    if trimmed.starts_with('{') {
        let portable: PortableVisualCardFile = serde_json::from_str(trimmed).map_err(|err| {
            ValidationError::on(
                "content",
                format!("Could not parse visual card JSON file: {err}"),
            )
        })?;
        if portable.format != PORTABLE_VISUAL_FORMAT {
            return Err(ValidationError::on(
                "content",
                format!("Expected visual card format '{PORTABLE_VISUAL_FORMAT}'."),
            ));
        }
        if portable.version != 1 {
            return Err(ValidationError::on(
                "content",
                "Unsupported visual card export version.",
            ));
        }
        validate_card(
            CustomCardKind::Visual,
            &portable.title,
            &portable.description,
            portable.stock,
            portable.default_width,
            portable.default_rows,
            CardDefinition::Visual(portable.definition),
        )
    } else {
        let parsed = validate_code_html(stripped, None)?;
        validate_card(
            CustomCardKind::Code,
            &parsed.name,
            &parsed.description,
            parsed.stock,
            parsed.default_width,
            parsed.default_rows,
            CardDefinition::Code {
                html: stripped.to_owned(),
            },
        )
    }
}

/// Produce a safe ASCII filename slug from a card title.
#[must_use]
pub fn slugify_filename(title: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "card".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Strip instance-local IDs (`artist_id`, `playlist_id`, `smart_playlist_id`,
/// `id`) from visual sources when exporting a portable `.dncard.json`.
#[must_use]
pub fn sanitize_visual_for_export(mut visual: VisualCardDefinition) -> VisualCardDefinition {
    for source in &mut visual.sources {
        source.params.retain(|key, _| {
            !matches!(
                key.as_str(),
                "id" | "artist_id" | "playlist_id" | "smart_playlist_id" | "user_id"
            )
        });
    }
    visual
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
        .any(|read| read.starts_with("smart_playlists."));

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

#[derive(Default)]
struct VisualRollup {
    custom_blocks: usize,
    reads: BTreeSet<String>,
    does: BTreeSet<CardAction>,
    storage: bool,
    plugins: BTreeSet<CardPluginCapability>,
    feeds: BTreeSet<String>,
    uses_personal_sources: bool,
}

fn validate_visual_definition(
    mut visual: VisualCardDefinition,
    stock: CardStock,
) -> Result<(VisualCardDefinition, CardCapabilities), ValidationError> {
    if visual.version != 1 {
        return Err(ValidationError::on(
            "definition.version",
            "Visual card version must be 1.",
        ));
    }
    if visual.sources.len() > MAX_VISUAL_SOURCES {
        return Err(ValidationError::on(
            "definition.sources",
            format!("A visual card may declare at most {MAX_VISUAL_SOURCES} sources."),
        ));
    }
    if visual.bands.is_empty() || visual.bands.len() > MAX_VISUAL_BANDS {
        return Err(ValidationError::on(
            "definition.bands",
            format!("A visual card must have 1 to {MAX_VISUAL_BANDS} bands."),
        ));
    }

    let mut source_ids = HashSet::with_capacity(visual.sources.len());
    let mut rollup = VisualRollup::default();

    for source in &mut visual.sources {
        validate_visual_source(source)?;
        if !source_ids.insert(source.id.clone()) {
            return Err(ValidationError::on(
                "definition.sources",
                format!("Duplicate source id '{}'.", source.id),
            ));
        }
        if source.read.starts_with("smart_playlists.")
            || source.params.contains_key("smart_playlist_id")
        {
            rollup.uses_personal_sources = true;
        }
        rollup.reads.insert(source.read.clone());
    }

    let mut band_ids = HashSet::with_capacity(visual.bands.len());
    let mut block_ids = HashSet::new();
    let mut total_blocks = 0usize;

    for band in &mut visual.bands {
        validate_visual_band(
            band,
            &source_ids,
            &mut band_ids,
            &mut block_ids,
            &mut total_blocks,
            &mut rollup,
        )?;
    }

    let sizes = if stock.allows_full_width() {
        vec![
            WidgetWidth::Quarter,
            WidgetWidth::Half,
            WidgetWidth::ThreeQuarter,
            WidgetWidth::Full,
        ]
    } else {
        vec![
            WidgetWidth::Quarter,
            WidgetWidth::Half,
            WidgetWidth::ThreeQuarter,
        ]
    };

    let capabilities = CardCapabilities {
        reads: rollup.reads.into_iter().collect(),
        does: rollup.does.into_iter().collect(),
        storage: rollup.storage,
        plugins: rollup.plugins.into_iter().collect(),
        feeds: rollup.feeds.into_iter().collect(),
        settings: Vec::new(),
        sizes,
        rows: vec![1, 2, 3],
        uses_personal_sources: rollup.uses_personal_sources,
        has_custom_code: rollup.custom_blocks > 0,
    };

    Ok((visual, capabilities))
}

fn validate_visual_source(source: &mut VisualSource) -> Result<(), ValidationError> {
    if !is_lower_ident(&source.id, 16) {
        return Err(ValidationError::on(
            "definition.sources",
            format!("Invalid visual source id '{}'.", source.id),
        ));
    }
    if !CANONICAL_READS.contains(&source.read.as_str()) {
        return Err(ValidationError::on(
            "definition.sources",
            format!("Unknown visual source read '{}'.", source.read),
        ));
    }
    validate_value_map(
        &source.params,
        MAX_VISUAL_SOURCE_PARAMS,
        "definition.sources",
    )?;
    if let Some(label) = source.label.as_mut() {
        if label.chars().any(char::is_control) {
            return Err(ValidationError::on(
                "definition.sources",
                "Source label may not contain control characters.",
            ));
        }
        let trimmed = label.trim();
        if trimmed.chars().count() > 80 {
            return Err(ValidationError::on(
                "definition.sources",
                "Source label must be at most 80 characters.",
            ));
        }
        *label = trimmed.to_owned();
    }
    Ok(())
}

fn validate_visual_band(
    band: &mut VisualBand,
    source_ids: &HashSet<String>,
    band_ids: &mut HashSet<String>,
    block_ids: &mut HashSet<String>,
    total_blocks: &mut usize,
    rollup: &mut VisualRollup,
) -> Result<(), ValidationError> {
    if !is_safe_id(&band.id, 32) {
        return Err(ValidationError::on(
            "definition.bands",
            format!("Invalid band id '{}'.", band.id),
        ));
    }
    if !band_ids.insert(band.id.clone()) {
        return Err(ValidationError::on(
            "definition.bands",
            format!("Duplicate band id '{}'.", band.id),
        ));
    }
    let expected_cols = band.ratio.column_count();
    if band.columns.len() != expected_cols {
        return Err(ValidationError::on(
            "definition.bands",
            format!(
                "Band '{}' expects {expected_cols} column(s) for its ratio.",
                band.id
            ),
        ));
    }
    for column in &mut band.columns {
        if column.blocks.len() > MAX_VISUAL_BLOCKS_PER_COL {
            return Err(ValidationError::on(
                "definition.bands",
                format!("A column may hold at most {MAX_VISUAL_BLOCKS_PER_COL} blocks."),
            ));
        }
        for block in &mut column.blocks {
            *total_blocks += 1;
            if *total_blocks > MAX_VISUAL_TOTAL_BLOCKS {
                return Err(ValidationError::on(
                    "definition.bands",
                    format!("A visual card may hold at most {MAX_VISUAL_TOTAL_BLOCKS} blocks."),
                ));
            }
            validate_visual_block(block, source_ids, block_ids, rollup)?;
        }
    }
    Ok(())
}

fn validate_visual_block(
    block: &mut VisualBlock,
    source_ids: &HashSet<String>,
    block_ids: &mut HashSet<String>,
    rollup: &mut VisualRollup,
) -> Result<(), ValidationError> {
    if !is_safe_id(&block.id, 32) {
        return Err(ValidationError::on(
            "definition.bands",
            format!("Invalid block id '{}'.", block.id),
        ));
    }
    if !block_ids.insert(block.id.clone()) {
        return Err(ValidationError::on(
            "definition.bands",
            format!("Duplicate block id '{}'.", block.id),
        ));
    }
    if let Some(source) = &block.source
        && !source_ids.contains(source)
    {
        return Err(ValidationError::on(
            "definition.bands",
            format!("Block '{}' references unknown source '{source}'.", block.id),
        ));
    }
    if let Some(field) = &block.field {
        let valid = (1..=40).contains(&field.len())
            && field
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.'));
        if !valid {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Block '{}' has an invalid field name '{field}'.", block.id),
            ));
        }
    }
    if let Some(text) = &block.text {
        if text.chars().any(|c| c.is_control() && c != '\n') {
            return Err(ValidationError::on(
                "definition.bands",
                "Block text may not contain control characters.",
            ));
        }
        if text.chars().count() > 200 {
            return Err(ValidationError::on(
                "definition.bands",
                "Block text must be at most 200 characters.",
            ));
        }
    }
    let mut seen_bp: HashSet<VisualBreakpoint> = HashSet::with_capacity(block.show_at.len());
    for &bp in &block.show_at {
        if !seen_bp.insert(bp) {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Block '{}' repeats a show_at breakpoint.", block.id),
            ));
        }
    }
    validate_value_map(&block.options, MAX_VISUAL_BLOCK_OPTIONS, "definition.bands")?;
    if block.kind == VisualBlockKind::Custom {
        let Some(code) = block.code.as_ref() else {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Custom block '{}' must include a code payload.", block.id),
            ));
        };
        validate_custom_block_code(&block.id, code, rollup)?;
    } else if block.code.is_some() {
        return Err(ValidationError::on(
            "definition.bands",
            "Only custom blocks may carry a code payload.",
        ));
    }
    Ok(())
}

fn validate_custom_block_code(
    block_id: &str,
    code: &CustomBlockCode,
    rollup: &mut VisualRollup,
) -> Result<(), ValidationError> {
    rollup.custom_blocks += 1;
    if rollup.custom_blocks > MAX_VISUAL_CUSTOM_BLOCKS {
        return Err(ValidationError::on(
            "definition.bands",
            format!(
                "A visual card may hold at most {MAX_VISUAL_CUSTOM_BLOCKS} custom code blocks."
            ),
        ));
    }
    if code.html.trim().is_empty() {
        return Err(ValidationError::on(
            "definition.bands",
            format!("Custom block '{block_id}' HTML cannot be empty."),
        ));
    }
    if code.html.len() > MAX_CUSTOM_BLOCK_HTML_BYTES {
        return Err(ValidationError::on(
            "definition.bands",
            format!(
                "Custom block '{block_id}' HTML exceeds the {MAX_CUSTOM_BLOCK_HTML_BYTES}-byte limit."
            ),
        ));
    }
    if code
        .html
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return Err(ValidationError::on(
            "definition.bands",
            format!(
                "Custom block '{block_id}' HTML may not contain control characters other than tab or newline."
            ),
        ));
    }
    if let Some(height) = code.height
        && !(MIN_CUSTOM_BLOCK_HEIGHT..=MAX_CUSTOM_BLOCK_HEIGHT).contains(&height)
    {
        return Err(ValidationError::on(
            "definition.bands",
            format!(
                "Custom block '{block_id}' height must be between {MIN_CUSTOM_BLOCK_HEIGHT} and {MAX_CUSTOM_BLOCK_HEIGHT} pixels."
            ),
        ));
    }

    let mut seen_reads = HashSet::with_capacity(code.reads.len());
    for read in &code.reads {
        if !CANONICAL_READS.contains(&read.as_str()) {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Unknown read feed '{read}'."),
            ));
        }
        if !seen_reads.insert(read.as_str()) {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Duplicate read feed '{read}' in custom block '{block_id}'."),
            ));
        }
        if read.starts_with("smart_playlists.") {
            rollup.uses_personal_sources = true;
        }
        rollup.reads.insert(read.clone());
    }
    if rollup.reads.len() > MAX_READS {
        return Err(ValidationError::on(
            "definition.bands",
            format!("A visual card may declare at most {MAX_READS} reads."),
        ));
    }

    let mut seen_does = HashSet::with_capacity(code.does.len());
    for &action in &code.does {
        if !seen_does.insert(action) {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Custom block '{block_id}' must not repeat actions."),
            ));
        }
        rollup.does.insert(action);
    }
    if rollup.does.len() > MAX_ACTIONS {
        return Err(ValidationError::on(
            "definition.bands",
            format!("A visual card may declare at most {MAX_ACTIONS} actions."),
        ));
    }

    let mut seen_plugins = HashSet::with_capacity(code.plugins.len());
    for entry in &code.plugins {
        validate_plugin_name(&entry.plugin)
            .map_err(|err| ValidationError::on("definition.bands", err.message))?;
        validate_plugin_path(&entry.path)
            .map_err(|err| ValidationError::on("definition.bands", err.message))?;
        if !seen_plugins.insert((entry.plugin.as_str(), entry.method, entry.path.as_str())) {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Custom block '{block_id}' must not repeat the same plugin route."),
            ));
        }
        rollup.plugins.insert(entry.clone());
    }
    if rollup.plugins.len() > MAX_PLUGINS {
        return Err(ValidationError::on(
            "definition.bands",
            format!("A visual card may declare at most {MAX_PLUGINS} plugin routes."),
        ));
    }

    let mut seen_feeds = HashSet::with_capacity(code.feeds.len());
    for slug in &code.feeds {
        if !is_valid_feed_slug(slug) {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Invalid feed slug '{slug}'."),
            ));
        }
        if !seen_feeds.insert(slug.as_str()) {
            return Err(ValidationError::on(
                "definition.bands",
                format!("Duplicate feed slug '{slug}' in custom block '{block_id}'."),
            ));
        }
        rollup.feeds.insert(slug.clone());
    }
    if rollup.feeds.len() > MAX_FEEDS {
        return Err(ValidationError::on(
            "definition.bands",
            format!("A visual card may declare at most {MAX_FEEDS} named feeds."),
        ));
    }

    rollup.storage |= code.storage;
    Ok(())
}

fn validate_value_map(
    map: &BTreeMap<String, CardSettingValue>,
    max_entries: usize,
    field: &str,
) -> Result<(), ValidationError> {
    if map.len() > max_entries {
        return Err(ValidationError::on(
            field,
            format!("At most {max_entries} entries are allowed."),
        ));
    }
    for (key, value) in map {
        if !is_lower_ident(key, 32) {
            return Err(ValidationError::on(
                field,
                format!("Invalid parameter key '{key}'."),
            ));
        }
        if let CardSettingValue::Text(text) = value {
            if text.chars().any(char::is_control) {
                return Err(ValidationError::on(
                    field,
                    format!("Parameter '{key}' may not contain control characters."),
                ));
            }
            if text.chars().count() > 128 {
                return Err(ValidationError::on(
                    field,
                    format!("Parameter '{key}' must be at most 128 characters."),
                ));
            }
        }
    }
    Ok(())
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

fn validate_plugin_name(name: &str) -> Result<(), ValidationError> {
    let ok = (1..=32).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err(ValidationError::on(
            "manifest.plugins",
            format!("Invalid plugin name '{name}'."),
        ));
    }
    Ok(())
}

fn validate_plugin_path(path: &str) -> Result<(), ValidationError> {
    let ok = (1..=64).contains(&path.len())
        && path
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !path.ends_with('/')
        && !path.contains("//")
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != ".." && seg != ".")
        && path.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'/' | b'_' | b'-')
        });
    if !ok {
        return Err(ValidationError::on(
            "manifest.plugins",
            format!("Invalid plugin route path '{path}'."),
        ));
    }
    Ok(())
}

/// Whether `slug` matches `^[a-z0-9][a-z0-9-]{0,47}$`.
#[must_use]
pub fn is_valid_feed_slug(slug: &str) -> bool {
    (1..=48).contains(&slug.len())
        && slug
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_lower_ident(raw: &str, max_len: usize) -> bool {
    (1..=max_len).contains(&raw.len())
        && raw.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_safe_id(raw: &str, max_len: usize) -> bool {
    (1..=max_len).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_manifest_requires_dn_card_script_and_validates_fields() {
        assert!(validate_code_html("<div>Hello</div>", None).is_err());

        let valid = r#"<!doctype html>
<script id="dn-card" type="application/json">
{
  "api": 1,
  "name": "Hi-Fi Deck",
  "sizes": ["half", "three_quarter"],
  "rows": [1, 2],
  "stock": "paper",
  "reads": ["player.now", "library.albums"],
  "does": ["play", "queue", "control", "open", "favorite", "rate"],
  "storage": true,
  "plugins": [{ "plugin": "home-assistant", "method": "POST", "path": "amp/power" }],
  "feeds": ["living-room-amp"],
  "settings": [{ "id": "room", "type": "text", "label": "Room name", "default": "Den" }]
}
</script>
<script type="module">console.log(window.dn);</script>"#;
        let parsed = validate_code_html(valid, None).expect("valid manifest");
        assert_eq!(parsed.name, "Hi-Fi Deck");
        assert_eq!(parsed.stock, CardStock::Paper);
        assert_eq!(parsed.default_width, WidgetWidth::Half);
        assert_eq!(parsed.default_rows, 1);
        assert!(parsed.capabilities.storage);
        assert!(!parsed.capabilities.uses_personal_sources);

        // Omitting sizes on a paper card defaults to half + three_quarter (omitting full).
        let paper_default_sizes =
            r#"<script type="application/json" id="dn-card">{"api":1,"name":"Paper"}</script>"#;
        let parsed_paper =
            validate_code_html(paper_default_sizes, Some(CardStock::Paper)).expect("paper default");
        assert_eq!(
            parsed_paper.capabilities.sizes,
            vec![WidgetWidth::Half, WidgetWidth::ThreeQuarter]
        );

        // Reject unknown read id (camelCase from old draft must be rejected).
        let bad_read = r#"<script type="application/json" id="dn-card">{"api":1,"name":"X","reads":["smartPlaylists.list"]}</script>"#;
        assert!(validate_code_html(bad_read, None).is_err());

        // Accept canonical snake_case smart_playlists.list and flag uses_personal_sources.
        let smart_read = r#"<script type="application/json" id="dn-card">{"api":1,"name":"X","reads":["smart_playlists.list"]}</script>"#;
        let smart = validate_code_html(smart_read, None).expect("snake_case smart_playlists.list");
        assert!(smart.capabilities.uses_personal_sources);

        // Reject control characters other than \t, \r, \n.
        let with_nul = "<script type=\"application/json\" id=\"dn-card\">{\"api\":1,\"name\":\"X\"}</script>\u{0007}";
        assert!(validate_code_html(with_nul, None).is_err());
    }

    #[test]
    fn content_hash_changes_on_metadata_edit() {
        let h1 = compute_content_hash(1, "A", "", CardStock::Plain, WidgetWidth::Half, 1, "{}");
        let h2 = compute_content_hash(1, "B", "", CardStock::Plain, WidgetWidth::Half, 1, "{}");
        let h3 = compute_content_hash(1, "A", "", CardStock::Paper, WidgetWidth::Half, 1, "{}");
        assert_eq!(h1.len(), 64);
        assert_ne!(h1, h2);
        assert_ne!(h1, h3);
    }

    fn visual_with_blocks(sources: Vec<VisualSource>, blocks: Vec<VisualBlock>) -> CardDefinition {
        use super::super::models::{VisualBandRatio, VisualColumn};
        CardDefinition::Visual(VisualCardDefinition {
            version: 1,
            sources,
            bands: vec![VisualBand {
                id: "b1".to_owned(),
                ratio: VisualBandRatio::One,
                columns: vec![VisualColumn { blocks }],
            }],
        })
    }

    fn custom_block(id: &str, code: CustomBlockCode) -> VisualBlock {
        VisualBlock {
            id: id.to_owned(),
            kind: VisualBlockKind::Custom,
            source: None,
            field: None,
            text: None,
            show_at: Vec::new(),
            options: BTreeMap::new(),
            code: Some(code),
        }
    }

    fn base_code(html: &str) -> CustomBlockCode {
        CustomBlockCode {
            html: html.to_owned(),
            height: None,
            reads: Vec::new(),
            does: Vec::new(),
            storage: false,
            plugins: Vec::new(),
            feeds: Vec::new(),
        }
    }

    #[test]
    fn visual_custom_blocks_roll_up_capabilities_and_allow_stored_budget() {
        use super::super::models::{CustomCardScope, PluginMethod, ResolvedCardMeta};

        let plugin_a = CardPluginCapability {
            plugin: "home-assistant".to_owned(),
            method: PluginMethod::Post,
            path: "amp/power".to_owned(),
        };
        let plugin_b = CardPluginCapability {
            plugin: "amp-bridge".to_owned(),
            method: PluginMethod::Get,
            path: "status".to_owned(),
        };

        let mut code1 = base_code("<div>\t\nHello\r\n</div>");
        code1.height = Some(MIN_CUSTOM_BLOCK_HEIGHT);
        code1.reads = vec!["player.now".to_owned(), "smart_playlists.list".to_owned()];
        code1.does = vec![CardAction::Play, CardAction::Control];
        code1.storage = true;
        code1.plugins = vec![plugin_a.clone()];
        code1.feeds = vec!["living-room-amp".to_owned()];

        let mut code2 = base_code("<section>Second block</section>");
        code2.height = Some(MAX_CUSTOM_BLOCK_HEIGHT);
        // Overlapping capabilities across distinct blocks deduplicate cleanly.
        code2.reads = vec!["player.now".to_owned(), "library.stats".to_owned()];
        code2.does = vec![CardAction::Play, CardAction::Favorite];
        code2.plugins = vec![plugin_a.clone(), plugin_b.clone()];
        code2.feeds = vec!["living-room-amp".to_owned(), "vinyl-blog".to_owned()];

        let def = visual_with_blocks(
            vec![VisualSource {
                id: "a".to_owned(),
                read: "listening.recent".to_owned(),
                params: BTreeMap::new(),
                label: None,
            }],
            vec![custom_block("c1", code1), custom_block("c2", code2)],
        );

        let validated = validate_card(
            CustomCardKind::Visual,
            "Studio + Code",
            "",
            CardStock::Bordered,
            WidgetWidth::Half,
            1,
            def,
        )
        .expect("valid custom blocks");

        let caps = &validated.capabilities;
        assert!(caps.has_custom_code);
        assert!(caps.uses_personal_sources);
        assert!(caps.storage);
        assert_eq!(
            caps.reads,
            vec![
                "library.stats",
                "listening.recent",
                "player.now",
                "smart_playlists.list",
            ]
        );
        assert_eq!(
            caps.does,
            vec![CardAction::Play, CardAction::Control, CardAction::Favorite]
        );
        assert_eq!(caps.plugins, vec![plugin_b, plugin_a]);
        assert_eq!(caps.feeds, vec!["living-room-amp", "vinyl-blog"]);
        assert!(card_runs_code(validated.kind, caps));

        let meta = ResolvedCardMeta {
            id: "cc_1".to_owned(),
            scope: CustomCardScope::Personal,
            kind: CustomCardKind::Visual,
            stock: CardStock::Bordered,
            title: "Studio + Code".to_owned(),
            content_hash: "0".repeat(64),
            capabilities: caps.clone(),
        };
        assert!(meta.runs_code());

        // Three 16 KiB custom blocks with escaped quotes exceed 64 KiB JSON but stay under 131,200 B.
        let big_html = format!("<div data-x=\"{}\">ok</div>", "\"".repeat(15_000));
        assert!(big_html.len() <= MAX_CUSTOM_BLOCK_HTML_BYTES);
        let big_def = visual_with_blocks(
            Vec::new(),
            vec![
                custom_block("c1", base_code(&big_html)),
                custom_block("c2", base_code(&big_html)),
                custom_block("c3", base_code(&big_html)),
            ],
        );
        let big_validated = validate_card(
            CustomCardKind::Visual,
            "Three Large Blocks",
            "",
            CardStock::Plain,
            WidgetWidth::Half,
            1,
            big_def,
        )
        .expect("three 16 KiB blocks fit under MAX_STORED_DEFINITION_BYTES");
        assert!(big_validated.definition_json.len() > MAX_DEFINITION_BYTES as usize);
        assert!(big_validated.definition_json.len() <= MAX_STORED_DEFINITION_BYTES);
    }

    #[test]
    fn visual_custom_blocks_reject_invalid_payloads_and_limits() {
        use super::super::models::PluginMethod;

        let check_err = |def: CardDefinition, needle: &str| {
            let err = validate_card(
                CustomCardKind::Visual,
                "Bad Card",
                "",
                CardStock::Plain,
                WidgetWidth::Half,
                1,
                def,
            )
            .expect_err("expected validation failure");
            assert!(
                err.message.contains(needle),
                "expected error containing {needle:?}, got {:?}",
                err.message
            );
        };

        // Pure visual card has has_custom_code = false.
        let pure = validate_card(
            CustomCardKind::Visual,
            "Pure",
            "",
            CardStock::Plain,
            WidgetWidth::Half,
            1,
            visual_with_blocks(
                Vec::new(),
                vec![VisualBlock {
                    id: "h1".to_owned(),
                    kind: VisualBlockKind::Headline,
                    source: None,
                    field: None,
                    text: Some("Hi".to_owned()),
                    show_at: Vec::new(),
                    options: BTreeMap::new(),
                    code: None,
                }],
            ),
        )
        .expect("pure visual");
        assert!(!pure.capabilities.has_custom_code);
        assert!(!card_runs_code(pure.kind, &pure.capabilities));

        // 1. Custom block missing code payload.
        check_err(
            visual_with_blocks(
                Vec::new(),
                vec![VisualBlock {
                    id: "c1".to_owned(),
                    kind: VisualBlockKind::Custom,
                    source: None,
                    field: None,
                    text: None,
                    show_at: Vec::new(),
                    options: BTreeMap::new(),
                    code: None,
                }],
            ),
            "must include a code payload",
        );

        // 2. Non-custom block carrying a code payload.
        check_err(
            visual_with_blocks(
                Vec::new(),
                vec![VisualBlock {
                    id: "h1".to_owned(),
                    kind: VisualBlockKind::Headline,
                    source: None,
                    field: None,
                    text: Some("Hi".to_owned()),
                    show_at: Vec::new(),
                    options: BTreeMap::new(),
                    code: Some(base_code("<p>hi</p>")),
                }],
            ),
            "Only custom blocks may carry a code payload.",
        );

        // 3. Empty / whitespace-only HTML.
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", base_code("   \n\t "))]),
            "HTML cannot be empty",
        );

        // 4. HTML > 16 KiB.
        let huge = "a".repeat(MAX_CUSTOM_BLOCK_HTML_BYTES + 1);
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", base_code(&huge))]),
            "16384-byte limit",
        );

        // 5. Control char in HTML.
        check_err(
            visual_with_blocks(
                Vec::new(),
                vec![custom_block("c1", base_code("<div>\u{0007}</div>"))],
            ),
            "control characters",
        );

        // 6. Height below min (39) and above max (481).
        let mut low_h = base_code("<div>hi</div>");
        low_h.height = Some(MIN_CUSTOM_BLOCK_HEIGHT - 1);
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", low_h)]),
            "height must be between",
        );
        let mut high_h = base_code("<div>hi</div>");
        high_h.height = Some(MAX_CUSTOM_BLOCK_HEIGHT + 1);
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", high_h)]),
            "height must be between",
        );

        // 7. More than 3 custom blocks.
        check_err(
            visual_with_blocks(
                Vec::new(),
                vec![
                    custom_block("c1", base_code("<div>1</div>")),
                    custom_block("c2", base_code("<div>2</div>")),
                    custom_block("c3", base_code("<div>3</div>")),
                    custom_block("c4", base_code("<div>4</div>")),
                ],
            ),
            "at most 3 custom code blocks",
        );

        // 8. Unknown read, duplicate read in one block, and > MAX_READS merged.
        let mut bad_read = base_code("<div>hi</div>");
        bad_read.reads = vec!["not.a.read".to_owned()];
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", bad_read)]),
            "Unknown read feed",
        );

        let mut dup_read = base_code("<div>hi</div>");
        dup_read.reads = vec!["player.now".to_owned(), "player.now".to_owned()];
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", dup_read)]),
            "Duplicate read feed",
        );

        let mut many_reads_1 = base_code("<div>1</div>");
        many_reads_1.reads = vec![
            "library.stats".to_owned(),
            "library.albums".to_owned(),
            "library.artists".to_owned(),
            "library.tracks".to_owned(),
            "library.genres".to_owned(),
        ];
        let mut many_reads_2 = base_code("<div>2</div>");
        many_reads_2.reads = vec![
            "library.decades".to_owned(),
            "library.formats".to_owned(),
            "player.now".to_owned(),
            "discover.pick".to_owned(),
        ];
        check_err(
            visual_with_blocks(
                Vec::new(),
                vec![
                    custom_block("c1", many_reads_1),
                    custom_block("c2", many_reads_2),
                ],
            ),
            "at most 8 reads",
        );

        // 9. Duplicate action within block.
        let mut dup_action = base_code("<div>hi</div>");
        dup_action.does = vec![CardAction::Play, CardAction::Play];
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", dup_action)]),
            "must not repeat actions",
        );

        // 10. Invalid plugin name, invalid plugin path, duplicate plugin.
        let mut bad_plugin = base_code("<div>hi</div>");
        bad_plugin.plugins = vec![CardPluginCapability {
            plugin: "Bad_Plugin".to_owned(),
            method: PluginMethod::Get,
            path: "ok".to_owned(),
        }];
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", bad_plugin)]),
            "Invalid plugin name",
        );

        let mut bad_path = base_code("<div>hi</div>");
        bad_path.plugins = vec![CardPluginCapability {
            plugin: "amp".to_owned(),
            method: PluginMethod::Get,
            path: "../secret".to_owned(),
        }];
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", bad_path)]),
            "Invalid plugin route path",
        );

        let mut dup_plugin = base_code("<div>hi</div>");
        let p = CardPluginCapability {
            plugin: "amp".to_owned(),
            method: PluginMethod::Get,
            path: "status".to_owned(),
        };
        dup_plugin.plugins = vec![p.clone(), p];
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", dup_plugin)]),
            "must not repeat the same plugin route",
        );

        // 11. Invalid feed slug, duplicate feed slug, and > MAX_FEEDS merged.
        let mut bad_feed = base_code("<div>hi</div>");
        bad_feed.feeds = vec!["Bad_Slug".to_owned()];
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", bad_feed)]),
            "Invalid feed slug",
        );

        let mut dup_feed = base_code("<div>hi</div>");
        dup_feed.feeds = vec!["my-feed".to_owned(), "my-feed".to_owned()];
        check_err(
            visual_with_blocks(Vec::new(), vec![custom_block("c1", dup_feed)]),
            "Duplicate feed slug",
        );

        let mut feeds_1 = base_code("<div>1</div>");
        feeds_1.feeds = vec![
            "feed-1".to_owned(),
            "feed-2".to_owned(),
            "feed-3".to_owned(),
        ];
        let mut feeds_2 = base_code("<div>2</div>");
        feeds_2.feeds = vec!["feed-4".to_owned(), "feed-5".to_owned()];
        check_err(
            visual_with_blocks(
                Vec::new(),
                vec![custom_block("c1", feeds_1), custom_block("c2", feeds_2)],
            ),
            "at most 4 named feeds",
        );
    }
}
