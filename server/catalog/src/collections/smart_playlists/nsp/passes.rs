//! Post-mapping normalization passes and report helpers for `.nsp` imports.
//!
//! Run in order by `nsp::convert`: `prune_node` folds constants and dropped
//! rules, `flatten_root_children` merges same-mode groups, `trim_depth` caps
//! nesting at two levels, and `budget_node` enforces `MAX_TRACK_RULES`,
//! followed by sort, name, and overall direction resolution.

use std::collections::HashMap;

use serde_json::Value;

use super::decode::{compact_value, entry_value, parse_i64, truncate_source};
use super::map::{MNode, MNodeKind};
use super::{ImportDirection, MAX_NAME_BYTES, NoteEffect, NspNote, NspOutcome, NspReason};
use crate::local::models::ListOrder;
use crate::local::rules::{RuleMatch, SmartPlaylistSort, TrackRule, TrackRuleGroup};

fn effect_of(mode: RuleMatch) -> NoteEffect {
    match mode {
        RuleMatch::All => NoteEffect::Wider,
        RuleMatch::Any => NoteEffect::Narrower,
    }
}

#[derive(Debug)]
pub(super) struct NNode {
    pub(super) kind: NKind,
    pub(super) source: String,
    pub(super) source_id: Option<u32>,
    pub(super) notes: Vec<NspNote>,
}

#[derive(Debug)]
pub(super) enum NKind {
    Leaf(TrackRule),
    Group {
        mode: RuleMatch,
        children: Vec<NNode>,
    },
}

impl NNode {
    pub(super) fn collect_notes(&self, out: &mut Vec<NspNote>) {
        out.extend(self.notes.iter().cloned());
        if let NKind::Group { children, .. } = &self.kind {
            for child in children {
                child.collect_notes(out);
            }
        }
    }

    pub(super) fn first_leaf_source(&self) -> String {
        match &self.kind {
            NKind::Leaf(_) => self.source.clone(),
            NKind::Group { children, .. } => children
                .first()
                .map(NNode::first_leaf_source)
                .unwrap_or_else(|| self.source.clone()),
        }
    }
}

pub(super) enum Flow {
    Node(NNode),
    Const(bool, Vec<NspNote>),
    Removed(Vec<NspNote>),
}

/// Prune boolean constants and dropped rules. The root group keeps its
/// children's notes; nested groups collapse an all-dropped group into one
/// outermost note.
pub(super) fn prune_node(node: MNode, parent_mode: RuleMatch, root: bool) -> Flow {
    match node.kind {
        MNodeKind::Leaf(rule) => Flow::Node(NNode {
            kind: NKind::Leaf(rule),
            source: node.source,
            source_id: node.source_id,
            notes: node.notes,
        }),
        MNodeKind::Const { value, note } => {
            let mut notes = node.notes;
            notes.push(note);
            Flow::Const(value, notes)
        }
        MNodeKind::Dropped {
            outcome,
            reason,
            effect,
        } => {
            let effect = effect.unwrap_or_else(|| effect_of(parent_mode));
            Flow::Removed(vec![NspNote {
                source: truncate_source(node.source),
                outcome,
                reason,
                effect,
            }])
        }
        MNodeKind::Group { mode, children } => {
            let mut kept_children = Vec::new();
            let mut notes = node.notes;
            let mut const_value = None;
            let mut saw_const = false;
            let mut saw_removed = false;
            let mut had_child = false;
            for child in children {
                had_child = true;
                match prune_node(child, mode, false) {
                    Flow::Node(child) => kept_children.push(child),
                    Flow::Const(value, mut child_notes) => {
                        saw_const = true;
                        notes.append(&mut child_notes);
                        match (mode, value) {
                            (RuleMatch::All, false) | (RuleMatch::Any, true) => {
                                const_value = Some(value);
                            }
                            _ => {}
                        }
                    }
                    Flow::Removed(mut child_notes) => {
                        saw_removed = true;
                        notes.append(&mut child_notes);
                    }
                }
            }
            if let Some(value) = const_value {
                let mut all_notes = notes;
                for child in &kept_children {
                    child.collect_notes(&mut all_notes);
                }
                return Flow::Const(value, all_notes);
            }
            if kept_children.is_empty() {
                if saw_const && had_child && !saw_removed {
                    return Flow::Const(mode == RuleMatch::All, notes);
                }
                if root {
                    return Flow::Removed(notes);
                }
                let reason =
                    notes
                        .first()
                        .map(|note| note.reason)
                        .unwrap_or(if mode == RuleMatch::All {
                            NspReason::MatchesEverything
                        } else {
                            NspReason::InvalidValue
                        });
                let source = if node.source.is_empty() {
                    String::new()
                } else {
                    truncate_source(node.source)
                };
                return Flow::Removed(vec![NspNote {
                    source,
                    outcome: NspOutcome::Dropped,
                    reason,
                    effect: effect_of(parent_mode),
                }]);
            }
            Flow::Node(NNode {
                kind: NKind::Group {
                    mode,
                    children: kept_children,
                },
                source: node.source,
                source_id: node.source_id,
                notes,
            })
        }
    }
}

fn flatten_node(node: NNode) -> NNode {
    let NKind::Group { mode, children } = node.kind else {
        return node;
    };
    let mut merged = Vec::new();
    let mut notes = node.notes;
    for child in children {
        let mut child = flatten_node(child);
        if let NKind::Group {
            mode: child_mode,
            children: child_children,
        } = &mut child.kind
            && *child_mode == mode
        {
            let child_children = std::mem::take(child_children);
            merged.extend(child_children);
            notes.append(&mut child.notes);
            continue;
        }
        merged.push(child);
    }
    if merged.len() == 1
        && let Some(mut only) = merged.pop()
    {
        only.notes.extend(notes);
        return only;
    }
    NNode {
        kind: NKind::Group {
            mode,
            children: merged,
        },
        source: node.source,
        source_id: node.source_id,
        notes,
    }
}

pub(super) fn flatten_root_children(
    root_mode: RuleMatch,
    children: Vec<NNode>,
    root_notes: &mut Vec<NspNote>,
) -> Vec<NNode> {
    let mut merged = Vec::new();
    for child in children {
        let mut child = flatten_node(child);
        if let NKind::Group {
            mode: child_mode,
            children: child_children,
        } = &mut child.kind
            && *child_mode == root_mode
        {
            let child_children = std::mem::take(child_children);
            merged.extend(child_children);
            root_notes.append(&mut child.notes);
            continue;
        }
        merged.push(child);
    }
    merged
}

pub(super) fn trim_depth(
    mut node: NNode,
    level: usize,
    parent_mode: RuleMatch,
) -> Result<NNode, Vec<NspNote>> {
    let NKind::Group { mode, children } = &mut node.kind else {
        return Ok(node);
    };
    if level >= 3 {
        return Err(vec![NspNote {
            source: truncate_source(node.first_leaf_source()),
            outcome: NspOutcome::Dropped,
            reason: NspReason::TooDeep,
            effect: effect_of(parent_mode),
        }]);
    }
    let node_mode = *mode;
    let mut kept = Vec::new();
    let mut inner_notes = Vec::new();
    let mut removed_any = false;
    for child in std::mem::take(children) {
        match trim_depth(child, level + 1, node_mode) {
            Ok(child) => kept.push(child),
            Err(mut notes) => {
                removed_any = true;
                inner_notes.append(&mut notes);
            }
        }
    }
    if kept.is_empty() {
        let reason = inner_notes
            .first()
            .map(|note| note.reason)
            .unwrap_or(NspReason::TooDeep);
        return Err(vec![NspNote {
            source: truncate_source(node.first_leaf_source()),
            outcome: NspOutcome::Dropped,
            reason,
            effect: effect_of(parent_mode),
        }]);
    }
    if removed_any {
        node.notes.append(&mut inner_notes);
    }
    Ok(NNode {
        kind: NKind::Group {
            mode: node_mode,
            children: kept,
        },
        source: node.source,
        source_id: node.source_id,
        notes: node.notes,
    })
}

pub(super) fn budget_node(
    mut node: NNode,
    parent_mode: RuleMatch,
    remaining: &mut usize,
    outer_notes: &mut Vec<NspNote>,
) -> Option<NNode> {
    match &mut node.kind {
        NKind::Leaf(_) => {
            if *remaining == 0 {
                outer_notes.append(&mut node.notes);
                outer_notes.push(NspNote {
                    source: truncate_source(node.source.clone()),
                    outcome: NspOutcome::Dropped,
                    reason: NspReason::TooManyRules,
                    effect: effect_of(parent_mode),
                });
                None
            } else {
                *remaining -= 1;
                Some(node)
            }
        }
        NKind::Group { mode, children } => {
            let group_mode = *mode;
            let mut kept = Vec::new();
            let mut inner_notes = Vec::new();
            let mut removed_any = false;
            for child in std::mem::take(children) {
                if let Some(child) = budget_node(child, group_mode, remaining, &mut inner_notes) {
                    kept.push(child);
                } else {
                    removed_any = true;
                }
            }
            if kept.is_empty() {
                outer_notes.push(NspNote {
                    source: truncate_source(node.first_leaf_source()),
                    outcome: NspOutcome::Dropped,
                    reason: NspReason::TooManyRules,
                    effect: effect_of(parent_mode),
                });
                return None;
            }
            if removed_any {
                node.notes.append(&mut inner_notes);
            }
            Some(NNode {
                kind: NKind::Group {
                    mode: group_mode,
                    children: kept,
                },
                source: node.source,
                source_id: node.source_id,
                notes: node.notes,
            })
        }
    }
}

pub(super) fn clean_name(name: Option<&str>, file_name: Option<&str>) -> String {
    let from_file = file_name.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let stem = trimmed
            .strip_suffix(".nsp")
            .or_else(|| trimmed.strip_suffix(".NSP"))
            .unwrap_or(trimmed);
        let stem = stem.trim();
        (!stem.is_empty()).then(|| stem.to_owned())
    });
    let mut chosen = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or(from_file)
        .unwrap_or_else(|| "Imported smart playlist".to_owned());
    if chosen.len() > MAX_NAME_BYTES {
        let mut end = MAX_NAME_BYTES;
        while end > 0 && !chosen.is_char_boundary(end) {
            end -= 1;
        }
        chosen.truncate(end);
    }
    chosen
}

fn parse_sort_key(raw: &str) -> Option<(SmartPlaylistSort, bool)> {
    let mut text = raw.trim();
    let mut descending = false;
    if let Some(rest) = text.strip_prefix('-') {
        descending = true;
        text = rest.trim();
    } else if let Some(rest) = text.strip_prefix('+') {
        text = rest.trim();
    }
    let sort = match text.to_ascii_lowercase().as_str() {
        "title" => SmartPlaylistSort::Title,
        "album" => SmartPlaylistSort::Album,
        "artist" => SmartPlaylistSort::Artist,
        "dateadded" => SmartPlaylistSort::DateAdded,
        "random" => SmartPlaylistSort::Random,
        "playcount" => SmartPlaylistSort::PlayCount,
        "rating" => SmartPlaylistSort::Rating,
        "lastplayed" => SmartPlaylistSort::LastPlayed,
        "dynamicrange" | "dynamic_range" => SmartPlaylistSort::DynamicRange,
        _ => return None,
    };
    Some((sort, descending))
}

pub(super) fn parse_sort_and_order(
    sort_value: Option<&Value>,
    order_value: Option<&Value>,
    notes: &mut Vec<NspNote>,
) -> (SmartPlaylistSort, ListOrder, bool) {
    let mut exact = true;
    let mut order_desc = false;
    if let Some(value) = order_value {
        if let Some(text) = value.as_str() {
            let lower = text.trim().to_ascii_lowercase();
            match lower.as_str() {
                "" | "asc" => {}
                "desc" => order_desc = true,
                _ => {
                    exact = false;
                    notes.push(NspNote {
                        source: truncate_source(compact_value(&entry_value("order", value))),
                        outcome: NspOutcome::Ignored,
                        reason: NspReason::InvalidValue,
                        effect: NoteEffect::Same,
                    });
                }
            }
        } else if !value.is_null() {
            exact = false;
            notes.push(NspNote {
                source: truncate_source(compact_value(&entry_value("order", value))),
                outcome: NspOutcome::Dropped,
                reason: NspReason::InvalidValue,
                effect: NoteEffect::Same,
            });
        }
    }
    let Some(sort_value) = sort_value else {
        let order = if order_desc {
            ListOrder::Desc
        } else {
            ListOrder::Asc
        };
        return (SmartPlaylistSort::Title, order, exact);
    };
    if sort_value.is_null() {
        let order = if order_desc {
            ListOrder::Desc
        } else {
            ListOrder::Asc
        };
        return (SmartPlaylistSort::Title, order, exact);
    }
    let Some(text) = sort_value.as_str() else {
        exact = false;
        notes.push(NspNote {
            source: truncate_source(compact_value(&entry_value("sort", sort_value))),
            outcome: NspOutcome::Dropped,
            reason: NspReason::SortNotSupported,
            effect: NoteEffect::Same,
        });
        let order = if order_desc {
            ListOrder::Desc
        } else {
            ListOrder::Asc
        };
        return (SmartPlaylistSort::Title, order, exact);
    };
    let parts: Vec<&str> = text
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let mut sort = SmartPlaylistSort::Title;
    let mut descending = false;
    if let Some(first) = parts.first() {
        let text = first.trim();
        let (key, prefixed_desc) = if let Some(rest) = text.strip_prefix('-') {
            (rest.trim(), true)
        } else if let Some(rest) = text.strip_prefix('+') {
            (rest.trim(), false)
        } else {
            (text, false)
        };
        if key.eq_ignore_ascii_case("albumartist") {
            sort = SmartPlaylistSort::Artist;
            descending = prefixed_desc;
            exact = false;
            notes.push(NspNote {
                source: truncate_source(compact_value(&entry_value("sort", sort_value))),
                outcome: NspOutcome::Approximated,
                reason: NspReason::SortApproximated,
                effect: NoteEffect::Same,
            });
        } else if let Some((parsed, sort_desc)) = parse_sort_key(first) {
            sort = parsed;
            descending = sort_desc;
        } else {
            exact = false;
            notes.push(NspNote {
                source: truncate_source(compact_value(&entry_value("sort", sort_value))),
                outcome: NspOutcome::Dropped,
                reason: NspReason::SortNotSupported,
                effect: NoteEffect::Same,
            });
        }
        if parts.len() > 1 {
            exact = false;
            notes.push(NspNote {
                source: truncate_source(compact_value(&entry_value("sort", sort_value))),
                outcome: NspOutcome::Dropped,
                reason: NspReason::SortKeysDropped,
                effect: NoteEffect::Same,
            });
        }
    }
    let desc = descending ^ order_desc;
    let order = if sort == SmartPlaylistSort::Random || !desc {
        ListOrder::Asc
    } else {
        ListOrder::Desc
    };
    (sort, order, exact)
}

pub(super) fn parse_limit_value(value: &Value) -> Option<i64> {
    parse_i64(value)
}

pub(super) fn compute_direction(
    notes: &[NspNote],
    limit_present: bool,
    sort_exact: bool,
) -> ImportDirection {
    if limit_present && !sort_exact {
        return ImportDirection::Mixed;
    }
    if limit_present
        && notes
            .iter()
            .any(|note| note.effect != NoteEffect::Same && note.reason != NspReason::LimitClamped)
    {
        return ImportDirection::Mixed;
    }
    let mut wider = false;
    let mut narrower = false;
    for note in notes {
        match note.effect {
            NoteEffect::Wider => wider = true,
            NoteEffect::Narrower => narrower = true,
            NoteEffect::Same => {}
        }
    }
    match (wider, narrower) {
        (true, true) => ImportDirection::Mixed,
        (true, false) => ImportDirection::Wider,
        (false, true) => ImportDirection::Narrower,
        (false, false) => ImportDirection::Exact,
    }
}

pub(super) fn count_leaves(node: &NNode) -> usize {
    match &node.kind {
        NKind::Leaf(_) => 1,
        NKind::Group { children, .. } => children.iter().map(count_leaves).sum(),
    }
}

pub(super) fn collect_artist_names(
    group: &TrackRuleGroup,
    names: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for rule in group.leaves() {
        let artist_id = match rule {
            TrackRule::Artist { artist_id, .. } | TrackRule::AlbumArtist { artist_id, .. } => {
                artist_id
            }
            _ => continue,
        };
        if let Some(name) = names.get(artist_id) {
            out.insert(artist_id.clone(), name.clone());
        }
    }
    out
}
