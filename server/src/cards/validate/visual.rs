//! Visual card definition validation: sources, bands, columns, blocks,
//! parameter maps, and custom code block capability rollup.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::super::models::{
    CardAction, CardCapabilities, CardPluginCapability, CardStock, CustomBlockCode,
    MAX_CUSTOM_BLOCK_HEIGHT, MAX_CUSTOM_BLOCK_HTML_BYTES, MAX_VISUAL_CUSTOM_BLOCKS,
    MIN_CUSTOM_BLOCK_HEIGHT, VisualBand, VisualBlock, VisualBlockKind, VisualBreakpoint,
    VisualCardDefinition, VisualSource,
};
use super::{
    CANONICAL_READS, MAX_ACTIONS, MAX_FEEDS, MAX_PLUGINS, MAX_READS, ValidationError,
    is_lower_ident, is_safe_id, is_valid_feed_slug, validate_plugin_name, validate_plugin_path,
};
use crate::layouts::models::{CardSettingValue, WidgetWidth};

const MAX_VISUAL_SOURCES: usize = 3;
const MAX_VISUAL_BANDS: usize = 4;
const MAX_VISUAL_BLOCKS_PER_COL: usize = 12;
const MAX_VISUAL_TOTAL_BLOCKS: usize = 24;
const MAX_VISUAL_SOURCE_PARAMS: usize = 16;
const MAX_VISUAL_BLOCK_OPTIONS: usize = 8;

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

pub(super) fn validate_visual_definition(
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
            || source.read == "sound.clock"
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
        if read.starts_with("smart_playlists.") || read == "sound.clock" {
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
