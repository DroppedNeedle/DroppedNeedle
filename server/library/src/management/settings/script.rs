//! Settings rules for naming and tagging scripts, checked over what the
//! one script compiler (`management::script`) makes of the source.

use std::collections::BTreeSet;

use super::presets::{MANAGED_FIELDS, SCRIPT_APPENDABLE_SPELLINGS, SCRIPT_FIELD_SPELLINGS};
use crate::management::script::{self, ScriptFault, Segment, Statement, Target};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;

/// Naming variable universe (managed fields plus path-only variables).
pub(crate) fn naming_variables() -> BTreeSet<&'static str> {
    let mut variables: BTreeSet<&'static str> = MANAGED_FIELDS
        .iter()
        .map(|field| field.name)
        .chain(SCRIPT_FIELD_SPELLINGS.iter().copied())
        .collect();
    variables.extend(
        [
            "genre",
            "genres",
            "primary_genre",
            "artist_display",
            "artists",
            "artist_sorts",
            "album_artist_display",
            "album_artists",
            "album_artist_sorts",
            "albumartist",
            "primary_album_artist",
            "initial",
            "year",
            "track",
            "disc",
            "ext",
            "extension",
            "medium",
            "album_disambiguation",
            "albumartist_disambiguation",
            "artist_disambiguation",
            "medium_format",
            "medium_number",
            "musicbrainz_id",
            "artist_mbid",
            "codec",
            "quality",
            "bitrate",
            "sample_rate",
            "bit_depth",
            "artwork_type",
            "artwork_comment",
            "artwork_extension",
            "artwork_format",
            "primary_release_type",
            "secondary_release_types",
            "secondary_release_type",
            "display_release_type",
            "is_multi_disc",
        ]
        .iter()
        .copied(),
    );
    variables
}

/// Why a script breaks a settings rule, and the name it did not know
/// when that is the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LanguageFault {
    pub fault: ScriptFault,
    pub unknown_name: Option<String>,
}

impl From<ScriptFault> for LanguageFault {
    fn from(fault: ScriptFault) -> Self {
        Self {
            fault,
            unknown_name: None,
        }
    }
}

fn rule_fault(message: String, line: usize, column: usize) -> LanguageFault {
    LanguageFault::from(ScriptFault {
        message,
        line,
        column,
        path_too_long: false,
    })
}

fn unknown(message: String, name: &str, line: usize, column: usize) -> LanguageFault {
    LanguageFault {
        unknown_name: Some(name.to_owned()),
        ..rule_fault(message, line, column)
    }
}

fn settings_error(fault: LanguageFault, script_name: &str) -> SettingsError {
    let fault = fault.fault;
    SettingsError::InvalidInput {
        message: format!(
            "{script_name} line {}, column {}: {}",
            fault.line, fault.column, fault.message
        ),
    }
}

/// Check a naming script as every naming script is checked on save:
/// it compiles, stays a relative path and reads only known variables.
pub(crate) fn validate_naming_language(
    source: &str,
    script_name: &str,
) -> Result<(), SettingsError> {
    check_naming_language(source).map_err(|fault| settings_error(fault, script_name))
}

/// Check a path-rule condition expression on save: single expression reading
/// only known naming variables.
pub(crate) fn validate_path_rule_condition(
    source: &str,
    rule_name: &str,
) -> Result<(), SettingsError> {
    check_path_rule_condition(source).map_err(|fault| settings_error(fault, rule_name))
}

fn check_path_rule_condition(source: &str) -> Result<(), LanguageFault> {
    let variables = naming_variables();
    compile_checked_path_rule_condition(source, &variables).map(drop)
}

/// Compile and check a path-rule condition expression in a single pass.
pub(crate) fn compile_checked_path_rule_condition(
    source: &str,
    variables: &BTreeSet<&str>,
) -> Result<script::Expr, LanguageFault> {
    if source.contains('\n') || source.contains('\r') {
        return Err(rule_fault(
            "Path rule condition must be a single expression.".to_owned(),
            1,
            1,
        ));
    }
    let expr = script::compile_expression(source, 1, 1)?;
    for (name, line, column) in expr.variables() {
        if !variables.contains(name) {
            return Err(unknown(
                format!("Unknown naming variable: {name}."),
                name,
                line,
                column,
            ));
        }
    }
    Ok(expr)
}

/// [`validate_naming_language`]'s check, answering where and why.
pub(crate) fn check_naming_language(source: &str) -> Result<(), LanguageFault> {
    let variables = naming_variables();
    compile_checked_naming(source, &variables).map(drop)
}

/// Compile and check a naming template in a single pass.
pub(crate) fn compile_checked_naming(
    source: &str,
    variables: &BTreeSet<&str>,
) -> Result<Vec<Segment>, LanguageFault> {
    if source.contains('\n') || source.contains('\r') {
        return Err(rule_fault(
            "Naming scripts must be a single path template.".to_owned(),
            1,
            1,
        ));
    }
    let segments = script::compile_naming(source)?;
    let path_shape: String = segments
        .iter()
        .map(|segment| match segment {
            Segment::Literal(text) => text.as_str(),
            Segment::Variable { .. } | Segment::Expression(_) => "value",
        })
        .collect();
    if path_shape.starts_with('/')
        || path_shape
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(rule_fault(
            "Naming script must stay in a non-empty relative path.".to_owned(),
            1,
            1,
        ));
    }
    for segment in &segments {
        match segment {
            Segment::Literal(_) => {}
            Segment::Variable {
                name,
                spec,
                line,
                column,
            } => {
                if !variables.contains(name.as_str()) {
                    return Err(unknown(
                        format!("Unknown naming variable: {name}."),
                        name,
                        *line,
                        *column,
                    ));
                }
                let Some(spec) = spec else { continue };
                if !matches!(
                    name.as_str(),
                    "track"
                        | "disc"
                        | "track_number"
                        | "disc_number"
                        | "total_tracks"
                        | "total_discs"
                        | "medium_number"
                ) {
                    return Err(rule_fault(
                        format!("Variable {name} does not support a numeric format."),
                        *line,
                        *column,
                    ));
                }
                if script::format_number(0, spec).is_none() {
                    return Err(rule_fault(
                        format!("Numeric format {spec} is not valid."),
                        *line,
                        *column,
                    ));
                }
            }
            Segment::Expression(expr) => {
                for (name, line, column) in expr.variables() {
                    if !variables.contains(name) {
                        return Err(unknown(
                            format!("Unknown naming variable: {name}."),
                            name,
                            line,
                            column,
                        ));
                    }
                }
            }
        }
    }
    let compat =
        droppedneedle_kernel::runtime_config::sections::PathCompatibilitySettings::default();
    let [rich, blank] = crate::import::naming::validation_contexts();
    let validate_context =
        |context: &script::Variables| -> Result<(String, String), LanguageFault> {
            let raw = script::render_compiled_text_with_budget(
                &segments,
                context,
                &compat,
                &mut script::Budget::default(),
            )?;
            let path = script::finish_path(&raw, &compat, "/music")?;
            let ext = context
                .get("ext")
                .map(script::Value::text)
                .unwrap_or_default();
            let suffix = format!(".{ext}");
            let raw_leaf = raw.rsplit('/').next().unwrap_or_default();
            let cleaned_leaf = path.rsplit('/').next().unwrap_or_default();
            let bare_extension_leaf = !ext.is_empty()
                && (cleaned_leaf.eq_ignore_ascii_case(&ext)
                    || raw_leaf
                        .len()
                        .checked_sub(suffix.len())
                        .is_some_and(|stem_len| {
                            raw_leaf
                                .get(stem_len..)
                                .is_some_and(|tail| tail.eq_ignore_ascii_case(&suffix))
                                && raw_leaf[..stem_len]
                                    .trim_matches(|c| c == ' ' || c == '.')
                                    .is_empty()
                        }));
            if bare_extension_leaf {
                return Err(rule_fault(
                    format!("The file name must have a non-empty name before .{ext}."),
                    1,
                    1,
                ));
            }
            Ok((path, suffix))
        };
    let has_extensioned_stem = |path: &str, suffix: &str| -> bool {
        if suffix.len() <= 1 {
            return false;
        }
        let leaf = path.rsplit('/').next().unwrap_or_default();
        leaf.len()
            .checked_sub(suffix.len())
            .filter(|stem| *stem > 0)
            .and_then(|stem| leaf.get(stem..))
            .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
    };
    let (rich_path, rich_suffix) = validate_context(&rich)?;
    let (blank_path, blank_suffix) = validate_context(&blank)?;
    if has_extensioned_stem(&rich_path, &rich_suffix)
        && !has_extensioned_stem(&blank_path, &blank_suffix)
    {
        return Err(rule_fault(
            format!("The file name must have a non-empty name before {blank_suffix}."),
            1,
            1,
        ));
    }
    Ok(segments)
}

/// What a tagging script may write, append to, and read.
struct TaggingRules {
    allowed: BTreeSet<&'static str>,
    ordered: BTreeSet<&'static str>,
    read_only: BTreeSet<&'static str>,
}

impl TaggingRules {
    fn new() -> Self {
        Self {
            allowed: MANAGED_FIELDS
                .iter()
                .map(|field| field.name)
                .chain(SCRIPT_FIELD_SPELLINGS.iter().copied())
                .collect(),
            ordered: MANAGED_FIELDS
                .iter()
                .filter(|field| field.mergeable)
                .map(|field| field.name)
                .chain(SCRIPT_APPENDABLE_SPELLINGS.iter().copied())
                .collect(),
            read_only: [
                "artist_display",
                "album_artist_display",
                "artists",
                "album_artists",
                "genres",
                "year",
                "primary_genre",
            ]
            .into_iter()
            .collect(),
        }
    }

    fn check_target(&self, target: &Target, append: bool) -> Result<(), LanguageFault> {
        let name = target.name.as_str();
        if script::is_custom_name(name) {
            return Err(rule_fault(
                format!("Custom tags can be read but not written: {name}."),
                target.line,
                target.column,
            ));
        }
        if !self.allowed.contains(name) {
            return Err(unknown(
                format!("Unknown or invalid tagging target: {name}."),
                name,
                target.line,
                target.column,
            ));
        }
        if append && !self.ordered.contains(name) {
            return Err(rule_fault(
                format!("Field {name} does not accept append."),
                target.line,
                target.column,
            ));
        }
        Ok(())
    }

    fn check_reads(&self, expr: &script::Expr) -> Result<(), LanguageFault> {
        for (name, line, column) in expr.variables() {
            if !(self.allowed.contains(name)
                || self.read_only.contains(name)
                || script::is_custom_name(name))
            {
                return Err(unknown(
                    format!("Unknown tagging variable: {name}."),
                    name,
                    line,
                    column,
                ));
            }
        }
        Ok(())
    }

    fn check(&self, statements: &[Statement]) -> Result<(), LanguageFault> {
        for statement in statements {
            match statement {
                Statement::Set(target, expr) => {
                    self.check_target(target, false)?;
                    self.check_reads(expr)?;
                }
                Statement::Append(target, expr) => {
                    self.check_target(target, true)?;
                    self.check_reads(expr)?;
                }
                Statement::Delete(target) => self.check_target(target, false)?,
                Statement::If(condition, body, alternate) => {
                    self.check_reads(condition)?;
                    self.check(body)?;
                    self.check(alternate)?;
                }
            }
        }
        Ok(())
    }
}

/// Every name a tagging script may read.
pub(crate) fn tagging_variables() -> BTreeSet<&'static str> {
    let rules = TaggingRules::new();
    rules.allowed.union(&rules.read_only).copied().collect()
}

pub(super) fn validate_tagging_language(
    source: &str,
    script_name: &str,
) -> Result<(), SettingsError> {
    check_tagging_language(source).map_err(|fault| settings_error(fault, script_name))
}

/// [`validate_tagging_language`]'s check, answering where and why.
pub(crate) fn check_tagging_language(source: &str) -> Result<(), LanguageFault> {
    let statements = script::compile_tagging(source)?;
    TaggingRules::new().check(&statements)
}
