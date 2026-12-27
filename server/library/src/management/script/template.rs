//! Naming template compilation, number formatting, path component cleaning,
//! and relative-path rendering under the profile's compatibility rules.

use unicode_normalization::UnicodeNormalization as _;

use super::expr::{
    Budget, Expr, MAX_SOURCE_CHARACTERS, ScriptFault, Value, Variables, ascii_fold,
    compile_expression, evaluate, fault, invalid_path_char, is_ident_start,
};
use droppedneedle_kernel::runtime_config::sections::{
    ExtensionCase, PathCompatibilitySettings, UnicodeNormalization,
};

/// Windows device names are disarmed even on Linux, so a library copied
/// to a Windows share stays valid.
const RESERVED_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// One part of a compiled naming script.
#[derive(Debug, Clone)]
pub enum Segment {
    Literal(String),
    Variable {
        name: String,
        spec: Option<String>,
        line: usize,
        column: usize,
    },
    Expression(Expr),
}

/// Parse a naming script into its parts.
pub fn compile_naming(source: &str) -> Result<Vec<Segment>, ScriptFault> {
    if source.chars().count() > MAX_SOURCE_CHARACTERS {
        return fault("Naming script source is too long.", 1, 1);
    }
    if source.is_empty() {
        return fault("Naming script is empty.", 1, 1);
    }
    let mut segments = Vec::new();
    let mut literal = String::new();
    let (mut line, mut column) = (1, 1);
    let mut rest = source;
    while let Some(c) = rest.chars().next() {
        if c == '}' {
            return fault("Unexpected closing brace.", line, column);
        }
        if c != '{' {
            literal.push(c);
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if !literal.is_empty() {
            segments.push(Segment::Literal(std::mem::take(&mut literal)));
        }
        let Some(end) = rest.find('}') else {
            return fault("Expression brace is not closed.", line, column);
        };
        let inner = &rest[1..end];
        let body = inner.trim();
        if body.is_empty() {
            return fault("Naming expression is empty.", line, column);
        }
        let body_column = column + 1 + (inner.len() - inner.trim_start().len());
        let (name, spec) = match body.split_once(':') {
            Some((name, spec)) => (name, Some(spec)),
            None => (body, None),
        };
        let legacy = name.chars().next().is_some_and(is_ident_start)
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && spec.is_none_or(|spec| !spec.is_empty());
        if legacy {
            segments.push(Segment::Variable {
                name: name.to_owned(),
                spec: spec.map(str::to_owned),
                line,
                column,
            });
        } else {
            segments.push(Segment::Expression(compile_expression(
                body,
                line,
                body_column,
            )?));
        }
        let consumed = &rest[..=end];
        if let Some(last_break) = consumed.rfind('\n') {
            line += consumed.matches('\n').count();
            column = consumed[last_break + 1..].chars().count() + 1;
        } else {
            column += consumed.chars().count();
        }
        rest = &rest[end + 1..];
    }
    if !literal.is_empty() {
        segments.push(Segment::Literal(literal));
    }
    if matches!(
        segments.first(),
        Some(Segment::Literal(text)) if text.starts_with('/') || text.starts_with('\\')
    ) {
        return fault(
            "Naming scripts must produce a relative path and cannot start with '/' or '\\'.",
            1,
            1,
        );
    }
    Ok(segments)
}

/// Widest numeric format a naming script may ask for. `format!` panics on
/// a width past `u16::MAX`, and no file name needs more than this.
const MAX_NUMBER_WIDTH: usize = 64;

/// Format an integer with a Python-style spec: `d`, `3d`, `02d`. `None`
/// when the spec is malformed or wider than [`MAX_NUMBER_WIDTH`].
pub(crate) fn format_number(value: i64, spec: &str) -> Option<String> {
    let digits = spec.strip_suffix('d').unwrap_or(spec);
    let (zero, width) = match digits.strip_prefix('0') {
        Some(rest) if !rest.is_empty() => (true, rest),
        _ => (false, digits),
    };
    let width: usize = if width.is_empty() {
        0
    } else {
        width.parse().ok()?
    };
    if width > MAX_NUMBER_WIDTH {
        return None;
    }
    Some(if zero {
        if value < 0 {
            format!(
                "-{:0>width$}",
                value.unsigned_abs(),
                width = width.saturating_sub(1)
            )
        } else {
            format!("{value:0>width$}")
        }
    } else {
        format!("{value:>width$}")
    })
}

fn normalize(text: &str, form: UnicodeNormalization) -> String {
    match form {
        UnicodeNormalization::NFC => text.nfc().collect(),
        UnicodeNormalization::NFKC => text.nfkc().collect(),
    }
}

pub(super) fn reserved(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    RESERVED_NAMES.contains(&stem.as_str())
}

/// Truncate to at most `max` UTF-8 bytes on a character boundary.
fn truncate_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn sanitize_value(value: &str, compat: &PathCompatibilitySettings) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev: Option<char> = None;
    let mut in_quotes = false;
    for c in value.chars() {
        if c == '"' && compat.windows_compatible {
            if !in_quotes && prev.is_some_and(|p| p.is_ascii_digit()) {
                prev = Some(c);
                continue;
            }
            in_quotes = !in_quotes;
            out.push_str(&compat.separator_replacement);
            prev = Some(c);
            continue;
        }
        let bad = if compat.windows_compatible {
            invalid_path_char(c)
        } else {
            matches!(c, '/' | '\\') || c.is_control()
        };
        if bad {
            out.push_str(&compat.separator_replacement);
        } else {
            out.push(c);
        }
        prev = Some(c);
    }
    out
}

/// Maximum UTF-8 byte length allowed for a leaf filename component, clamped to
/// the 255-byte filesystem component ceiling. Hidden staging temps cap
/// themselves independently via `worst_case_hidden_leaf_len`.
pub(crate) fn leaf_component_limit(compat: &PathCompatibilitySettings) -> usize {
    usize::try_from(compat.maximum_component_length.max(1))
        .unwrap_or(255)
        .min(255)
}

/// True for components that are never safe on any platform: traversal names
/// (`.` / `..`), `.recycle` (case-folded), and DroppedNeedle's hidden staging
/// prefix (`.droppedneedle-*`).
fn is_forbidden_component(component: &str) -> bool {
    if matches!(component, "." | "..") {
        return true;
    }
    let folded = crate::publish::paths::fold_component(component);
    folded == ".recycle"
        || folded.starts_with(".droppedneedle-")
        || folded.starts_with(crate::publish::HIDDEN_PREFIX)
}

/// Split `component` into `(stem, Some(".ext"))` when `last` is true and
/// preserving the extension leaves at least one byte for the stem.
fn split_extension(component: &str, last: bool, max_bytes: usize) -> (&str, Option<&str>) {
    if !last {
        return (component, None);
    }
    let Some(dot) = component.rfind('.') else {
        return (component, None);
    };
    if dot == 0 || dot + 1 >= component.len() {
        return (component, None);
    }
    let suffix = &component[dot..];
    if suffix.len() < max_bytes {
        (&component[..dot], Some(suffix))
    } else {
        (component, None)
    }
}

/// Truncate `stem` so `stem + suffix` fits within `max_bytes` UTF-8 bytes
/// without chopping the file extension or producing a leading-dot hidden name.
pub(super) fn fit_component_with_extension(
    stem: &str,
    suffix: Option<&str>,
    max_bytes: usize,
    windows_compat: bool,
    replacement: &str,
) -> String {
    match suffix.filter(|suffix| suffix.len() < max_bytes) {
        Some(suffix) => {
            let mut cut = truncate_bytes(stem, max_bytes - suffix.len()).to_owned();
            if windows_compat {
                cut = cut.trim_end_matches([' ', '.']).to_owned();
            }
            if cut.is_empty() {
                if !replacement.is_empty()
                    && !replacement.starts_with('.')
                    && replacement.len() + suffix.len() <= max_bytes
                {
                    let candidate = format!("{replacement}{suffix}");
                    if !is_forbidden_component(&candidate) {
                        return candidate;
                    }
                }
                let full = format!("{stem}{suffix}");
                let fallback = truncate_bytes(&full, max_bytes).to_owned();
                if windows_compat {
                    fallback.trim_matches(|c| c == ' ' || c == '.').to_owned()
                } else {
                    fallback
                }
            } else {
                format!("{cut}{suffix}")
            }
        }
        None => {
            let cut = truncate_bytes(stem, max_bytes).to_owned();
            if windows_compat {
                cut.trim_matches(|c| c == ' ' || c == '.').to_owned()
            } else {
                cut
            }
        }
    }
}

/// Transliterate before the bad-character pass so nothing a fold makes reaches
/// the disk unchecked.
fn clean_component(component: &str, compat: &PathCompatibilitySettings, last: bool) -> String {
    let replacement = compat.separator_replacement.as_str();
    let mut cleaned = normalize(component, compat.unicode_normalization);
    if compat.replace_non_ascii {
        let folded = ascii_fold(&cleaned);
        cleaned = if folded.is_empty() {
            replacement.to_owned()
        } else {
            folded
        };
    }
    cleaned = sanitize_value(&cleaned, compat);
    if compat.replace_spaces_with_underscores {
        cleaned = cleaned.replace(' ', "_");
    }
    let strip = |text: &str| text.trim_matches(|c| c == ' ' || c == '.').to_owned();
    if compat.windows_compatible {
        cleaned = strip(&cleaned);
        if !cleaned.is_empty() && reserved(&cleaned) {
            cleaned = format!("{replacement}{cleaned}");
        }
    }
    if is_forbidden_component(&cleaned) {
        cleaned = format!("{replacement}{cleaned}");
    }
    if cleaned.is_empty() {
        cleaned = replacement.to_owned();
    }
    let maximum = if last {
        leaf_component_limit(compat)
    } else {
        usize::try_from(compat.maximum_component_length.max(1))
            .unwrap_or(255)
            .min(255)
    };
    if cleaned.len() > maximum {
        let (stem, suffix) = split_extension(&cleaned, last, maximum);
        cleaned = fit_component_with_extension(
            stem,
            suffix,
            maximum,
            compat.windows_compatible,
            replacement,
        );
        if cleaned.is_empty() {
            cleaned = truncate_bytes(replacement, maximum).to_owned();
        }
    }
    if (compat.windows_compatible && reserved(&cleaned)) || is_forbidden_component(&cleaned) {
        let (stem, suffix) = split_extension(&cleaned, last, maximum);
        let prefixed_stem = format!("{replacement}{stem}");
        cleaned = fit_component_with_extension(
            &prefixed_stem,
            suffix,
            maximum,
            compat.windows_compatible,
            replacement,
        );
        if cleaned.is_empty() {
            cleaned = truncate_bytes(replacement, maximum).to_owned();
        }
    }
    cleaned
}

/// The file extension as the profile wants it cased.
pub fn cased_extension(extension: &str, case: ExtensionCase) -> String {
    match case {
        ExtensionCase::Preserve => extension.to_owned(),
        ExtensionCase::Lower => extension.to_lowercase(),
        ExtensionCase::Upper => extension.to_uppercase(),
    }
}

/// Render a naming template into a relative path, cleaned for the
/// profile's path compatibility settings. `root` (the destination
/// root's absolute path) counts toward the path length limits.
pub fn render_path(
    source: &str,
    variables: &Variables,
    compat: &PathCompatibilitySettings,
    root: &str,
) -> Result<String, ScriptFault> {
    let segments = compile_naming(source)?;
    render_compiled_path(&segments, variables, compat, root)
}

/// Render an already-compiled naming template into a relative path.
pub fn render_compiled_path(
    segments: &[Segment],
    variables: &Variables,
    compat: &PathCompatibilitySettings,
    root: &str,
) -> Result<String, ScriptFault> {
    let rendered = render_compiled_text(segments, variables, compat)?;
    finish_path(&rendered, compat, root)
}

/// A naming template's text before it is checked and cleaned as a path:
/// each value with the characters a name can't hold replaced, `/` only
/// where the template wrote one.
pub fn render_text(
    source: &str,
    variables: &Variables,
    compat: &PathCompatibilitySettings,
) -> Result<String, ScriptFault> {
    let segments = compile_naming(source)?;
    render_compiled_text(&segments, variables, compat)
}

fn render_compiled_text(
    segments: &[Segment],
    variables: &Variables,
    compat: &PathCompatibilitySettings,
) -> Result<String, ScriptFault> {
    render_compiled_text_with_budget(segments, variables, compat, &mut Budget::default())
}

/// Render an already-compiled naming template into uncleaned path text using
/// a caller-supplied [`Budget`].
pub(crate) fn render_compiled_text_with_budget(
    segments: &[Segment],
    variables: &Variables,
    compat: &PathCompatibilitySettings,
    budget: &mut Budget,
) -> Result<String, ScriptFault> {
    let mut rendered = String::new();
    for segment in segments {
        let text = match segment {
            Segment::Literal(text) => {
                rendered.push_str(text);
                continue;
            }
            Segment::Variable {
                name,
                spec,
                line,
                column,
            } => {
                let text = variables.get(name).map(Value::text).unwrap_or_default();
                match spec {
                    None => text,
                    Some(spec) => {
                        let number = text.trim().parse::<i64>().ok();
                        match number.and_then(|number| format_number(number, spec)) {
                            Some(formatted) => formatted,
                            None => {
                                return fault(
                                    format!(
                                        "{{{name}:{spec}}} needs a whole number, but {name} is \"{text}\"."
                                    ),
                                    *line,
                                    *column,
                                );
                            }
                        }
                    }
                }
            }
            Segment::Expression(expr) => evaluate(expr, variables, budget)?.text(),
        };
        rendered.push_str(&sanitize_value(&text, compat));
    }
    Ok(rendered)
}

/// Enforce the profile's combined path-length (accounting for hidden staging
/// temp expansion beside the leaf) and leaf-component limits on a relative
/// destination under `root`.
pub(crate) fn check_path_limits(
    relative: &str,
    compat: &PathCompatibilitySettings,
    root: &str,
) -> Result<(), ScriptFault> {
    let limit = usize::try_from(compat.maximum_path_length.max(1)).unwrap_or(4096);
    let root_trimmed = root.trim_end_matches('/');
    let absolute = format!("{root_trimmed}/{relative}");
    let (parent_rel, leaf) = match relative.rsplit_once('/') {
        Some((parent, leaf)) => (Some(parent), leaf),
        None => (None, relative),
    };
    let leaf_too_long = leaf.len() > leaf_component_limit(compat);
    let parent_abs_len = match parent_rel {
        Some(parent) => root_trimmed.len() + 1 + parent.len(),
        None => root_trimmed.len(),
    };
    let staging_leaf_len = crate::publish::paths::worst_case_hidden_leaf_len(leaf);
    let effective_abs_len = parent_abs_len + 1 + leaf.len().max(staging_leaf_len);
    let too_long = relative.len() > limit
        || absolute.len() > limit
        || effective_abs_len > limit
        || leaf_too_long
        || (compat.windows_legacy_path_limit && absolute.chars().count() > 259);
    if too_long {
        return Err(ScriptFault {
            message: "The path this file would get is longer than the profile allows.".to_owned(),
            line: 1,
            column: 1,
            path_too_long: true,
        });
    }
    Ok(())
}

/// Clean and validate a rendered naming path. Callers must only pass text
/// rendered from [`compile_naming`], which rejects literal leading `/` and `\`,
/// so any leading `/` here comes from an empty leading optional segment and
/// collapses just like empty interior segments.
pub(crate) fn finish_path(
    rendered: &str,
    compat: &PathCompatibilitySettings,
    root: &str,
) -> Result<String, ScriptFault> {
    if rendered.is_empty() || rendered.ends_with('/') {
        return fault(
            "The naming script made an empty folder or file name, or a path that leaves the library folder.",
            1,
            1,
        );
    }
    let parts: Vec<&str> = rendered
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return fault(
            "The naming script made an empty folder or file name, or a path that leaves the library folder.",
            1,
            1,
        );
    }
    let cleaned: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(index, part)| clean_component(part, compat, index + 1 == parts.len()))
        .collect();
    // Settings saved before `.` was refused as the replacement can still
    // clean a name down to `.` or `..`.
    if cleaned
        .iter()
        .any(|part| part.is_empty() || matches!(part.as_str(), "." | ".."))
    {
        return fault(
            "The naming script made an empty folder or file name, or a path that leaves the library folder.",
            1,
            1,
        );
    }
    let relative = cleaned.join("/");
    check_path_limits(&relative, compat, root)?;
    Ok(relative)
}
