//! Strict validation for custom cards: top-level card normalization,
//! canonical `content_hash`, KV state key/value checks, portable `.dncard.json`
//! / `.dncard.html` import parsing, and shared identifier helpers.
//!
//! Submodules own the format-specific schemas:
//! - `manifest`: HTML `<script id="dn-card">` extraction, code manifest
//!   capabilities, and setting specs.
//! - `visual`: visual card sources, bands, columns, blocks, and custom-block
//!   capability rollup.

mod manifest;
mod visual;

#[cfg(test)]
mod tests;

use sha2::{Digest as _, Sha256};

use super::models::{
    CardCapabilities, CardDefinition, CardStock, CustomCardKind, MAX_CAPABILITIES_BYTES,
    MAX_DEFINITION_BYTES, MAX_STATE_VALUE_BYTES, MAX_STORED_DEFINITION_BYTES,
    PortableVisualCardFile, VisualCardDefinition, card_runs_code,
};
use crate::layouts::models::WidgetWidth;

use visual::validate_visual_definition;

pub use manifest::{ParsedCodeManifest, validate_code_html};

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
    "sound.clock",
    "sound.tags",
    "admin.downloads",
    "admin.health",
    "admin.audio_health",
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
