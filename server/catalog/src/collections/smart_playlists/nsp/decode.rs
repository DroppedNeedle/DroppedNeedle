//! Bounded JSON decoder for Navidrome `.nsp` smart playlist files.
//!
//! Enforces the file-size (`MAX_NSP_BYTES`), nesting-depth (`MAX_NSP_DEPTH`),
//! and node-count (`MAX_NSP_NODES`) limits before building the raw rule tree.
//! Normalizes case-insensitive keys, notes ignored sibling root lists or unused
//! settings, and collects distinct folded artist names for one batched lookup.

use std::collections::{BTreeMap, BTreeSet};

use droppedneedle_kernel::db::fold_text;
use serde_json::{Map, Value};

use super::{
    MAX_NSP_BYTES, MAX_NSP_DEPTH, MAX_NSP_NODES, MAX_SOURCE_BYTES, NoteEffect, NspNote, NspOutcome,
    NspReason, RuleMatch,
};

#[derive(Debug, Clone)]
pub(super) struct RawField {
    pub(super) field: String,
    pub(super) value: Value,
    pub(super) source: String,
    pub(super) source_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RawOp {
    Is,
    IsNot,
    Gt,
    Lt,
    Contains,
    NotContains,
    StartsWith,
    EndsWith,
    InTheRange,
    Before,
    After,
    InTheLast,
    NotInTheLast,
    InPlaylist,
    NotInPlaylist,
    IsMissing,
    IsPresent,
    Unknown,
}

#[derive(Debug, Clone)]
pub(super) enum RawNode {
    Group {
        mode: RuleMatch,
        children: Vec<RawNode>,
        source: String,
    },
    Op {
        op: RawOp,
        fields: Vec<RawField>,
        source: String,
    },
}

/// A decoded `.nsp` file ready for artist lookup and conversion.
pub(crate) struct DecodedNsp {
    pub(super) name: Option<String>,
    pub(super) file_name: Option<String>,
    pub(super) root_mode: RuleMatch,
    pub(super) root_children: Vec<RawNode>,
    pub(super) root_source: String,
    pub(super) empty_root: bool,
    pub(super) decode_notes: Vec<NspNote>,
    pub(super) sort: Option<Value>,
    pub(super) order: Option<Value>,
    pub(super) limit: Option<Value>,
    pub(super) limit_percent: Option<Value>,
    pub(super) offset: Option<Value>,
    pub(super) total_rules: u32,
    pub(super) folded_names: Vec<String>,
}

impl DecodedNsp {
    /// Distinct folded artist names to look up in one batch.
    pub(crate) fn folded_names(&self) -> Vec<String> {
        self.folded_names.clone()
    }
}

pub(super) fn truncate_source(source: String) -> String {
    if source.len() <= MAX_SOURCE_BYTES {
        return source;
    }
    let mut end = MAX_SOURCE_BYTES;
    while end > 0 && !source.is_char_boundary(end) {
        end -= 1;
    }
    source[..end].to_owned()
}

pub(super) fn compact_value(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

pub(super) fn entry_value(key: &str, value: &Value) -> Value {
    let mut map = Map::new();
    map.insert(key.to_owned(), value.clone());
    Value::Object(map)
}

fn parse_op(key: &str) -> RawOp {
    match key {
        "is" => RawOp::Is,
        "isnot" => RawOp::IsNot,
        "gt" => RawOp::Gt,
        "lt" => RawOp::Lt,
        "contains" => RawOp::Contains,
        "notcontains" => RawOp::NotContains,
        "startswith" => RawOp::StartsWith,
        "endswith" => RawOp::EndsWith,
        "intherange" => RawOp::InTheRange,
        "before" => RawOp::Before,
        "after" => RawOp::After,
        "inthelast" => RawOp::InTheLast,
        "notinthelast" => RawOp::NotInTheLast,
        "inplaylist" => RawOp::InPlaylist,
        "notinplaylist" => RawOp::NotInPlaylist,
        "ismissing" => RawOp::IsMissing,
        "ispresent" => RawOp::IsPresent,
        _ => RawOp::Unknown,
    }
}

struct DecodeState {
    nodes: usize,
    total_rules: u32,
    folded: BTreeSet<String>,
}

fn count_node(state: &mut DecodeState) -> Result<(), String> {
    state.nodes = state.nodes.saturating_add(1);
    if state.nodes > MAX_NSP_NODES {
        return Err("That .nsp file has too many rules".to_owned());
    }
    Ok(())
}

fn parse_sources(
    value: &Value,
    depth: usize,
    state: &mut DecodeState,
) -> Result<Vec<RawNode>, String> {
    if depth > MAX_NSP_DEPTH {
        return Err("That .nsp file is nested too deeply".to_owned());
    }
    let Some(items) = value.as_array() else {
        return Err("Not a readable .nsp file: needs an all or any list".to_owned());
    };
    let mut nodes = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            return Err("Not a readable .nsp file: invalid expression".to_owned());
        };
        for (key, entry) in object {
            count_node(state)?;
            let lower = key.to_ascii_lowercase();
            let source = truncate_source(compact_value(&entry_value(key, entry)));
            if lower == "all" || lower == "any" {
                let mode = if lower == "any" {
                    RuleMatch::Any
                } else {
                    RuleMatch::All
                };
                let children = if entry.is_null() {
                    Vec::new()
                } else {
                    parse_sources(entry, depth + 1, state)?
                };
                nodes.push(RawNode::Group {
                    mode,
                    children,
                    source,
                });
                continue;
            }
            let Some(fields) = entry.as_object() else {
                return Err("Not a readable .nsp file: an operator needs fields".to_owned());
            };
            if fields.is_empty() {
                return Err("Not a readable .nsp file: an operator needs fields".to_owned());
            }
            let op = parse_op(&lower);
            let mut raw_fields = Vec::with_capacity(fields.len());
            for (field_key, field_value) in fields {
                count_node(state)?;
                let field_lower = field_key.to_ascii_lowercase();
                let field_source = if fields.len() == 1 {
                    source.clone()
                } else {
                    truncate_source(compact_value(&entry_value(
                        key,
                        &entry_value(field_key, field_value),
                    )))
                };
                if matches!(field_lower.as_str(), "artist" | "albumartist")
                    && matches!(op, RawOp::Is | RawOp::IsNot)
                    && let Some(name) = field_value.as_str()
                {
                    let trimmed = name.trim();
                    if !trimmed.is_empty() {
                        state.folded.insert(fold_text(trimmed));
                    }
                }
                let source_id = state.total_rules;
                state.total_rules = state.total_rules.saturating_add(1);
                raw_fields.push(RawField {
                    field: field_lower,
                    value: field_value.clone(),
                    source: field_source,
                    source_id,
                });
            }
            nodes.push(RawNode::Op {
                op,
                fields: raw_fields,
                source,
            });
        }
    }
    Ok(nodes)
}

fn parse_root_list(value: &Value) -> Result<Vec<Value>, String> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => Ok(items.clone()),
        _ => Err("Not a readable .nsp file: needs an all or any list".to_owned()),
    }
}

/// Decode and bound `.nsp` text. Does not touch the database.
pub(crate) fn decode(content: &str, file_name: Option<&str>) -> Result<DecodedNsp, String> {
    if content.len() > MAX_NSP_BYTES {
        return Err("That file is larger than 64 KB".to_owned());
    }
    let parsed: Value = serde_json::from_str(content)
        .map_err(|error| format!("Not a readable .nsp file: {error}"))?;
    let Some(root_object) = parsed.as_object() else {
        return Err("Not a readable .nsp file: needs an all or any list".to_owned());
    };
    let mut root: BTreeMap<String, (String, Value)> = BTreeMap::new();
    for (key, value) in root_object {
        root.insert(key.to_ascii_lowercase(), (key.clone(), value.clone()));
    }
    let all = root
        .get("all")
        .map(|(_, value)| parse_root_list(value))
        .transpose()?;
    let any = root
        .get("any")
        .map(|(_, value)| parse_root_list(value))
        .transpose()?;
    if all.is_none() && any.is_none() {
        return Err("Not a readable .nsp file: needs an all or any list".to_owned());
    }
    let (root_mode, root_value, root_source) = if let Some(any_items) = &any
        && !any_items.is_empty()
    {
        let mut map = Map::new();
        map.insert(
            root.get("any")
                .map(|(key, _)| key.clone())
                .unwrap_or_else(|| "any".to_owned()),
            Value::Array(any_items.clone()),
        );
        (
            RuleMatch::Any,
            Value::Array(any_items.clone()),
            compact_value(&Value::Object(map)),
        )
    } else if let Some(all_items) = &all
        && !all_items.is_empty()
    {
        let mut map = Map::new();
        map.insert(
            root.get("all")
                .map(|(key, _)| key.clone())
                .unwrap_or_else(|| "all".to_owned()),
            Value::Array(all_items.clone()),
        );
        (
            RuleMatch::All,
            Value::Array(all_items.clone()),
            compact_value(&Value::Object(map)),
        )
    } else if any.is_some() {
        let original = root
            .get("any")
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| "any".to_owned());
        let source = compact_value(&entry_value(
            &original,
            root.get("any").map(|(_, v)| v).unwrap_or(&Value::Null),
        ));
        (RuleMatch::Any, Value::Array(Vec::new()), source)
    } else {
        let original = root
            .get("all")
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| "all".to_owned());
        let source = compact_value(&entry_value(
            &original,
            root.get("all").map(|(_, v)| v).unwrap_or(&Value::Null),
        ));
        (RuleMatch::All, Value::Array(Vec::new()), source)
    };
    let mut decode_notes = Vec::new();
    let mut state = DecodeState {
        nodes: 0,
        total_rules: 0,
        folded: BTreeSet::new(),
    };
    let empty_root =
        all.as_ref().is_none_or(Vec::is_empty) && any.as_ref().is_none_or(Vec::is_empty);
    let root_children = if empty_root {
        Vec::new()
    } else {
        parse_sources(&root_value, 1, &mut state)?
    };
    if root_mode == RuleMatch::Any
        && let Some(all_items) = &all
        && !all_items.is_empty()
    {
        let original = root
            .get("all")
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| "all".to_owned());
        decode_notes.push(NspNote {
            source: truncate_source(compact_value(&entry_value(
                &original,
                root.get("all")
                    .map(|(_, value)| value)
                    .unwrap_or(&Value::Null),
            ))),
            outcome: NspOutcome::Ignored,
            reason: NspReason::OtherRootList,
            effect: NoteEffect::Same,
        });
    }
    let used_keys = [
        "name",
        "all",
        "any",
        "sort",
        "order",
        "limit",
        "limitpercent",
        "offset",
    ];
    for (lower, (original, value)) in &root {
        if used_keys.contains(&lower.as_str()) {
            continue;
        }
        decode_notes.push(NspNote {
            source: truncate_source(compact_value(&entry_value(original, value))),
            outcome: NspOutcome::Ignored,
            reason: NspReason::UnusedSetting,
            effect: NoteEffect::Same,
        });
    }
    let name = match root.get("name") {
        Some((_, Value::String(name))) => Some(name.clone()),
        Some((_, value)) if !value.is_null() => {
            decode_notes.push(NspNote {
                source: truncate_source(compact_value(&entry_value("name", value))),
                outcome: NspOutcome::Dropped,
                reason: NspReason::InvalidValue,
                effect: NoteEffect::Same,
            });
            None
        }
        _ => None,
    };
    let sort = root.get("sort").map(|(_, value)| value.clone());
    let order = root.get("order").map(|(_, value)| value.clone());
    let limit = root.get("limit").map(|(_, value)| value.clone());
    let limit_percent = root.get("limitpercent").map(|(_, value)| value.clone());
    let offset = root.get("offset").map(|(_, value)| value.clone());
    Ok(DecodedNsp {
        name,
        file_name: file_name.map(str::to_owned),
        root_mode,
        root_children,
        root_source,
        empty_root,
        decode_notes,
        sort,
        order,
        limit,
        limit_percent,
        offset,
        total_rules: state.total_rules,
        folded_names: state.folded.into_iter().collect(),
    })
}

pub(super) fn parse_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                return Some(integer);
            }
            let float = number.as_f64()?;
            if float.is_finite()
                && float.fract() == 0.0
                && float >= i64::MIN as f64
                && float <= i64::MAX as f64
            {
                Some(float as i64)
            } else {
                None
            }
        }
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

pub(super) fn parse_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().filter(|float| float.is_finite()),
        Value::String(text) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|float| float.is_finite()),
        _ => None,
    }
}

pub(super) fn parse_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::Number(number) => match number.as_i64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "t" => Some(true),
            "false" | "0" | "f" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn parse_range(value: &Value) -> Option<(f64, f64)> {
    let items = value.as_array()?;
    if items.len() != 2 {
        return None;
    }
    Some((parse_f64(&items[0])?, parse_f64(&items[1])?))
}
