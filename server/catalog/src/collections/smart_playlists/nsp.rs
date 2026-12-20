//! Navidrome `.nsp` smart playlist decoder and converter.
//!
//! The file is JSON (Go's `encoding/json` is case-insensitive for keys and
//! field names); this module bounds the input, maps the supported operators
//! into a validated [`TrackRuleGroup`], and reports every rule or setting that
//! was dropped, approximated or ignored. Nothing is saved here.

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::SmartPlaylistInput;
use crate::local::rules::{
    MAX_PLAYLIST_LIMIT, MAX_TRACK_RULES, RuleMatch, TrackRuleGroup, TrackRuleSubgroup,
};

mod decode;
mod map;
mod passes;

pub(crate) use decode::decode;
use decode::{DecodedNsp, compact_value, entry_value, truncate_source};
use map::{MNode, map_raw_node};
use passes::{
    Flow, NKind, NNode, budget_node, clean_name, collect_artist_names, compute_direction,
    count_leaves, flatten_root_children, parse_limit_value, parse_sort_and_order, prune_node,
    trim_depth,
};

const MAX_NSP_BYTES: usize = 65_536;
const MAX_NSP_DEPTH: usize = 16;
const MAX_NSP_NODES: usize = 256;
const MAX_SOURCE_BYTES: usize = 200;
const MAX_NAME_BYTES: usize = 200;
const MAX_RATING: i64 = 5;
const MAX_YEAR: i64 = 2100;
const MIN_YEAR: i64 = 1800;
const MAX_PLAY_COUNT: i64 = 1_000_000;
const LOSSY_FORMATS: [&str; 5] = ["mp3", "aac", "ogg", "opus", "wma"];

/// A request to read a Navidrome `.nsp` smart playlist file into a draft.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NspImportRequest {
    /// The file's text, at most 65,536 bytes.
    pub content: String,
    /// File name; its stem names the draft when the file has no name.
    #[serde(default)]
    pub file_name: Option<String>,
}

/// The decoded draft and report for one `.nsp` file.
#[derive(Debug, Serialize, ToSchema)]
pub struct NspImport {
    /// Editor pre-fill; null when no rule in the file can be used.
    pub draft: Option<SmartPlaylistInput>,
    /// Live display names for the draft's artist ids.
    pub artist_names: HashMap<String, String>,
    /// How the draft's songs compare with the file's.
    pub direction: ImportDirection,
    /// Source rules carried over, of `total` read.
    pub kept: u32,
    /// Source rules read from the file.
    pub total: u32,
    /// Every rule or setting that was dropped, approximated or ignored.
    pub notes: Vec<NspNote>,
}

/// One rule or setting to report to the person importing the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NspNote {
    /// Compact JSON of the source node, at most 200 bytes (cut on a char boundary).
    pub source: String,
    pub outcome: NspOutcome,
    pub reason: NspReason,
    pub effect: NoteEffect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImportDirection {
    Exact,
    Wider,
    Narrower,
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NspOutcome {
    Dropped,
    Approximated,
    Ignored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoteEffect {
    Wider,
    Narrower,
    Same,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NspReason {
    UnknownField,
    UnsupportedOperator,
    InvalidValue,
    FixedDate,
    ArtistNotFound,
    ArtistAmbiguous,
    PlaylistReference,
    TooDeep,
    TooManyRules,
    FormatApproximated,
    SortNotSupported,
    SortKeysDropped,
    SortApproximated,
    LimitClamped,
    LimitPercent,
    OtherRootList,
    MatchesEverything,
    UnusedSetting,
}

/// One live artist matched by its folded name.
#[derive(Debug, Clone)]
pub(crate) struct ArtistMatch {
    pub id: String,
    pub display_name: String,
}

/// Map the decoded tree against the live artist lookup and run the passes.
pub(crate) fn convert(
    decoded: DecodedNsp,
    lookup: &HashMap<String, Vec<ArtistMatch>>,
) -> Result<NspImport, String> {
    let mut notes = Vec::new();
    let mut sort_exact = true;
    let (sort, order, sort_exact_from) =
        parse_sort_and_order(decoded.sort.as_ref(), decoded.order.as_ref(), &mut notes);
    sort_exact &= sort_exact_from;
    let mut limit = None;
    if let Some(value) = &decoded.limit {
        if let Some(raw) = parse_limit_value(value) {
            if raw <= 0 {
                limit = None;
            } else if raw <= i64::from(MAX_PLAYLIST_LIMIT) {
                limit = Some(raw as u32);
            } else {
                limit = Some(MAX_PLAYLIST_LIMIT);
                notes.push(NspNote {
                    source: truncate_source(compact_value(&entry_value("limit", value))),
                    outcome: NspOutcome::Approximated,
                    reason: NspReason::LimitClamped,
                    effect: NoteEffect::Narrower,
                });
            }
        } else if !value.is_null() {
            notes.push(NspNote {
                source: truncate_source(compact_value(&entry_value("limit", value))),
                outcome: NspOutcome::Dropped,
                reason: NspReason::InvalidValue,
                effect: NoteEffect::Same,
            });
        }
    }
    if let Some(value) = &decoded.limit_percent
        && !value.is_null()
    {
        if let Some(raw) = parse_limit_value(value) {
            if raw != 0 {
                notes.push(NspNote {
                    source: truncate_source(compact_value(&entry_value("limitPercent", value))),
                    outcome: NspOutcome::Dropped,
                    reason: NspReason::LimitPercent,
                    effect: if limit.is_some() {
                        NoteEffect::Same
                    } else {
                        NoteEffect::Wider
                    },
                });
            }
        } else {
            notes.push(NspNote {
                source: truncate_source(compact_value(&entry_value("limitPercent", value))),
                outcome: NspOutcome::Dropped,
                reason: NspReason::InvalidValue,
                effect: NoteEffect::Same,
            });
        }
    }
    if let Some(value) = &decoded.offset
        && !value.is_null()
    {
        if let Some(raw) = parse_limit_value(value) {
            if raw > 0 {
                notes.push(NspNote {
                    source: truncate_source(compact_value(&entry_value("offset", value))),
                    outcome: NspOutcome::Ignored,
                    reason: NspReason::UnusedSetting,
                    effect: NoteEffect::Wider,
                });
            } else if raw < 0 {
                notes.push(NspNote {
                    source: truncate_source(compact_value(&entry_value("offset", value))),
                    outcome: NspOutcome::Dropped,
                    reason: NspReason::InvalidValue,
                    effect: NoteEffect::Same,
                });
            }
        } else {
            notes.push(NspNote {
                source: truncate_source(compact_value(&entry_value("offset", value))),
                outcome: NspOutcome::Dropped,
                reason: NspReason::InvalidValue,
                effect: NoteEffect::Same,
            });
        }
    }
    let mut decode_notes = decoded.decode_notes;
    let mut root_owners = HashMap::new();
    for matches in lookup.values() {
        for artist in matches {
            root_owners
                .entry(artist.id.clone())
                .or_insert_with(|| artist.display_name.clone());
        }
    }
    let mut settings_notes = std::mem::take(&mut decode_notes);
    if decoded.empty_root {
        let mut all_notes = Vec::new();
        all_notes.extend(notes);
        all_notes.extend(std::mem::take(&mut settings_notes));
        all_notes.push(NspNote {
            source: truncate_source(decoded.root_source),
            outcome: NspOutcome::Dropped,
            reason: NspReason::MatchesEverything,
            effect: NoteEffect::Same,
        });
        let direction = compute_direction(&all_notes, limit.is_some(), sort_exact);
        return Ok(NspImport {
            draft: None,
            artist_names: HashMap::new(),
            direction,
            kept: 0,
            total: 0,
            notes: all_notes,
        });
    }
    let mapped: Vec<MNode> = decoded
        .root_children
        .iter()
        .map(|node| map_raw_node(node, lookup))
        .collect();
    let root_group = MNode::group(decoded.root_mode, mapped, decoded.root_source.clone(), None);
    let (root_children, mut root_notes, root_const) =
        match prune_node(root_group, decoded.root_mode, true) {
            Flow::Node(NNode {
                kind: NKind::Group { children, .. },
                notes,
                ..
            }) => (children, notes, None),
            Flow::Node(node) => (vec![node], Vec::new(), None),
            Flow::Const(value, notes) => (Vec::new(), notes, Some(value)),
            Flow::Removed(notes) => (Vec::new(), notes, None),
        };
    let mut all_notes = Vec::new();
    let mut draft = None;
    let mut kept = 0_u32;
    if root_const.is_none() && !root_children.is_empty() {
        let mut children = flatten_root_children(decoded.root_mode, root_children, &mut root_notes);
        let mut depth_removed = Vec::new();
        let mut trimmed = Vec::new();
        for child in children {
            match trim_depth(child, 2, decoded.root_mode) {
                Ok(node) => trimmed.push(node),
                Err(mut notes) => depth_removed.append(&mut notes),
            }
        }
        root_notes.append(&mut depth_removed);
        children = flatten_root_children(decoded.root_mode, trimmed, &mut root_notes);
        let leaf_count: usize = children.iter().map(count_leaves).sum();
        if leaf_count > MAX_TRACK_RULES {
            let mut remaining = MAX_TRACK_RULES;
            let mut budgeted = Vec::new();
            let mut budget_notes = Vec::new();
            for child in children {
                if let Some(child) =
                    budget_node(child, decoded.root_mode, &mut remaining, &mut budget_notes)
                {
                    budgeted.push(child);
                }
            }
            root_notes.append(&mut budget_notes);
            children = flatten_root_children(decoded.root_mode, budgeted, &mut root_notes);
        }
        let mut top_rules = Vec::new();
        let mut subgroups = Vec::new();
        let mut source_ids = BTreeSet::new();
        for child in &children {
            match &child.kind {
                NKind::Leaf(rule) => {
                    top_rules.push(rule.clone());
                    if let Some(id) = child.source_id {
                        source_ids.insert(id);
                    }
                }
                NKind::Group { mode, children } => {
                    let mut rules = Vec::new();
                    for leaf in children {
                        if let NKind::Leaf(rule) = &leaf.kind {
                            rules.push(rule.clone());
                            if let Some(id) = leaf.source_id {
                                source_ids.insert(id);
                            }
                        }
                    }
                    subgroups.push(TrackRuleSubgroup::new(*mode, rules));
                }
            }
        }
        let draft_mode = if decoded.root_mode == RuleMatch::Any
            && top_rules.len() == 1
            && subgroups.is_empty()
        {
            RuleMatch::All
        } else {
            decoded.root_mode
        };
        let group = TrackRuleGroup::from_parts(draft_mode, top_rules, subgroups);
        let group = group.validate()?;
        kept = u32::try_from(source_ids.len()).unwrap_or(u32::MAX);
        for child in &children {
            child.collect_notes(&mut all_notes);
        }
        draft = Some(SmartPlaylistInput {
            name: clean_name(decoded.name.as_deref(), decoded.file_name.as_deref()),
            rule_group: group,
            sort,
            order,
            limit,
        });
        all_notes.extend(std::mem::take(&mut root_notes));
        all_notes.extend(settings_notes);
    } else {
        all_notes.extend(std::mem::take(&mut root_notes));
        all_notes.extend(std::mem::take(&mut settings_notes));
    }
    all_notes.extend(notes);
    let direction = compute_direction(&all_notes, limit.is_some(), sort_exact);
    let artist_names = if draft.is_some() {
        draft
            .as_ref()
            .map(|input| collect_artist_names(&input.rule_group, &root_owners))
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    Ok(NspImport {
        draft,
        artist_names,
        direction,
        kept,
        total: decoded.total_rules,
        notes: all_notes,
    })
}

#[cfg(test)]
mod tests;
