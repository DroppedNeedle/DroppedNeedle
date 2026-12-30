//! Operator and field mapper from decoded `.nsp` nodes into intermediate rules.
//!
//! Translates each decoded field and operator against the live artist lookup
//! into validated [`TrackRule`] leaves, expanded subgroups, boolean constants
//! (for missing artists), or dropped markers. Records approximation notes when
//! fractional durations or file-type rules widen or narrow the match set.

use std::collections::HashMap;

use droppedneedle_kernel::db::fold_text;

use super::decode::{
    RawField, RawNode, RawOp, parse_bool, parse_f64, parse_i64, parse_range, truncate_source,
};
use super::{
    ArtistMatch, LOSSY_FORMATS, MAX_PLAY_COUNT, MAX_RATING, MAX_YEAR, MIN_YEAR, NoteEffect,
    NspNote, NspOutcome, NspReason,
};
use crate::local::rules::{
    DurationOperator, MAX_DURATION_SECONDS, MAX_RECENCY_DAYS, MembershipOperator,
    NumberRangeOperator, RuleMatch, TrackRule, WindowOperator, validate_track_rule,
};
use crate::local::services::LOSSLESS_FORMATS;

#[derive(Debug, Clone)]
pub(super) struct MNode {
    pub(super) kind: MNodeKind,
    pub(super) source: String,
    pub(super) source_id: Option<u32>,
    pub(super) notes: Vec<NspNote>,
}

#[derive(Debug, Clone)]
pub(super) enum MNodeKind {
    Leaf(TrackRule),
    Group {
        mode: RuleMatch,
        children: Vec<MNode>,
    },
    Const {
        value: bool,
        note: NspNote,
    },
    Dropped {
        outcome: NspOutcome,
        reason: NspReason,
        effect: Option<NoteEffect>,
    },
}

impl MNode {
    pub(super) fn leaf(
        rule: TrackRule,
        source: String,
        source_id: u32,
        notes: Vec<NspNote>,
    ) -> Self {
        Self {
            kind: MNodeKind::Leaf(rule),
            source,
            source_id: Some(source_id),
            notes,
        }
    }

    pub(super) fn group(
        mode: RuleMatch,
        children: Vec<MNode>,
        source: String,
        source_id: Option<u32>,
    ) -> Self {
        Self {
            kind: MNodeKind::Group { mode, children },
            source,
            source_id,
            notes: Vec::new(),
        }
    }

    pub(super) fn dropped(
        source: String,
        source_id: u32,
        outcome: NspOutcome,
        reason: NspReason,
        effect: Option<NoteEffect>,
    ) -> Self {
        Self {
            kind: MNodeKind::Dropped {
                outcome,
                reason,
                effect,
            },
            source,
            source_id: Some(source_id),
            notes: Vec::new(),
        }
    }

    pub(super) fn constant(value: bool, note: NspNote, source: String, source_id: u32) -> Self {
        Self {
            kind: MNodeKind::Const { value, note },
            source,
            source_id: Some(source_id),
            notes: Vec::new(),
        }
    }
}

fn validate_leaf(rule: TrackRule, source: String, source_id: u32, notes: Vec<NspNote>) -> MNode {
    match validate_track_rule(rule, 0) {
        Ok(rule) => MNode::leaf(rule, source, source_id, notes),
        Err(_) => MNode::dropped(
            source,
            source_id,
            NspOutcome::Dropped,
            NspReason::InvalidValue,
            None,
        ),
    }
}

fn expand_group(
    mode: RuleMatch,
    rules: Vec<(TrackRule, String, u32)>,
    notes: Vec<NspNote>,
    source: String,
    source_id: u32,
) -> MNode {
    let mut children = Vec::with_capacity(rules.len());
    for (index, (rule, rule_source, rule_id)) in rules.into_iter().enumerate() {
        let rule_notes = if index == 0 {
            notes.clone()
        } else {
            Vec::new()
        };
        children.push(validate_leaf(rule, rule_source, rule_id, rule_notes));
    }
    if children
        .iter()
        .any(|child| matches!(child.kind, MNodeKind::Dropped { .. }))
    {
        return MNode::dropped(
            source,
            source_id,
            NspOutcome::Dropped,
            NspReason::InvalidValue,
            None,
        );
    }
    MNode::group(mode, children, source, Some(source_id))
}

fn map_field(op: RawOp, field: &RawField, lookup: &HashMap<String, Vec<ArtistMatch>>) -> MNode {
    let source = field.source.clone();
    let source_id = field.source_id;
    let dropped = |reason: NspReason| {
        MNode::dropped(source.clone(), source_id, NspOutcome::Dropped, reason, None)
    };
    match op {
        RawOp::Unknown => return dropped(NspReason::UnsupportedOperator),
        RawOp::Before | RawOp::After => return dropped(NspReason::FixedDate),
        RawOp::InPlaylist | RawOp::NotInPlaylist => {
            return dropped(NspReason::PlaylistReference);
        }
        _ => {}
    }
    let value = &field.value;
    match field.field.as_str() {
        "rating" => {
            let rule_for = |rule: TrackRule| Ok::<_, NspReason>(rule);
            let rating_is = |n: i64| -> Result<TrackRule, NspReason> {
                if n == 0 {
                    rule_for(TrackRule::Rating {
                        op: crate::local::rules::RatingOperator::IsUnrated,
                        value: None,
                    })
                } else if (1..=MAX_RATING).contains(&n) {
                    rule_for(TrackRule::Rating {
                        op: crate::local::rules::RatingOperator::Is,
                        value: Some(n as u8),
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            let rating_at_least = |n: i64| -> Result<TrackRule, NspReason> {
                if (1..=MAX_RATING).contains(&n) {
                    rule_for(TrackRule::Rating {
                        op: crate::local::rules::RatingOperator::AtLeast,
                        value: Some(n as u8),
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            let rating_at_most = |n: i64| -> Result<TrackRule, NspReason> {
                if (1..=MAX_RATING).contains(&n) {
                    rule_for(TrackRule::Rating {
                        op: crate::local::rules::RatingOperator::AtMost,
                        value: Some(n as u8),
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            let rating_unrated = || -> Result<TrackRule, NspReason> {
                rule_for(TrackRule::Rating {
                    op: crate::local::rules::RatingOperator::IsUnrated,
                    value: None,
                })
            };
            match op {
                RawOp::Is => match parse_i64(value).and_then(|n| rating_is(n).ok()) {
                    Some(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                    None => dropped(NspReason::InvalidValue),
                },
                RawOp::IsNot => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    let mut rules = vec![match rating_unrated() {
                        Ok(rule) => rule,
                        Err(reason) => return dropped(reason),
                    }];
                    if n == 0 {
                        match rating_at_least(1) {
                            Ok(rule) => rules = vec![rule],
                            Err(reason) => return dropped(reason),
                        }
                    } else if (1..=MAX_RATING).contains(&n) {
                        if n > 1
                            && let Ok(rule) = rating_at_most(n - 1)
                        {
                            rules.push(rule);
                        }
                        if n < MAX_RATING
                            && let Ok(rule) = rating_at_least(n + 1)
                        {
                            rules.push(rule);
                        }
                    } else {
                        return dropped(NspReason::InvalidValue);
                    }
                    if rules.len() == 1 {
                        validate_leaf(rules.remove(0), source, source_id, Vec::new())
                    } else {
                        let rules = rules
                            .into_iter()
                            .map(|rule| (rule, source.clone(), source_id))
                            .collect();
                        expand_group(RuleMatch::Any, rules, Vec::new(), source, source_id)
                    }
                }
                RawOp::Gt => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if !(0..MAX_RATING).contains(&n) {
                        return dropped(NspReason::InvalidValue);
                    }
                    match rating_at_least(n + 1) {
                        Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::Lt => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if n == 1 {
                        match rating_unrated() {
                            Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                            Err(reason) => dropped(reason),
                        }
                    } else if (2..=MAX_RATING).contains(&n) {
                        let mut rules = vec![match rating_unrated() {
                            Ok(rule) => rule,
                            Err(reason) => return dropped(reason),
                        }];
                        if let Ok(rule) = rating_at_most(n - 1) {
                            rules.push(rule);
                        }
                        let rules = rules
                            .into_iter()
                            .map(|rule| (rule, source.clone(), source_id))
                            .collect();
                        expand_group(RuleMatch::Any, rules, Vec::new(), source, source_id)
                    } else {
                        dropped(NspReason::InvalidValue)
                    }
                }
                RawOp::InTheRange => {
                    let Some((lo, hi)) = parse_range(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if lo.fract() != 0.0
                        || hi.fract() != 0.0
                        || lo < 0.0
                        || hi > MAX_RATING as f64
                        || lo > hi
                    {
                        return dropped(NspReason::InvalidValue);
                    }
                    let (lo, hi) = (lo as i64, hi as i64);
                    if lo == 0 {
                        let mut rules = vec![match rating_unrated() {
                            Ok(rule) => rule,
                            Err(reason) => return dropped(reason),
                        }];
                        if hi >= 1
                            && let Ok(rule) = rating_at_most(hi)
                        {
                            rules.push(rule);
                        }
                        if rules.len() == 1 {
                            validate_leaf(rules.remove(0), source, source_id, Vec::new())
                        } else {
                            let rules = rules
                                .into_iter()
                                .map(|rule| (rule, source.clone(), source_id))
                                .collect();
                            expand_group(RuleMatch::Any, rules, Vec::new(), source, source_id)
                        }
                    } else if lo == 1 {
                        match rating_at_most(hi) {
                            Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                            Err(reason) => dropped(reason),
                        }
                    } else if hi == MAX_RATING {
                        match rating_at_least(lo) {
                            Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                            Err(reason) => dropped(reason),
                        }
                    } else {
                        let rules = vec![
                            (
                                match rating_at_least(lo) {
                                    Ok(rule) => rule,
                                    Err(reason) => return dropped(reason),
                                },
                                source.clone(),
                                source_id,
                            ),
                            (
                                match rating_at_most(hi) {
                                    Ok(rule) => rule,
                                    Err(reason) => return dropped(reason),
                                },
                                source.clone(),
                                source_id,
                            ),
                        ];
                        expand_group(RuleMatch::All, rules, Vec::new(), source, source_id)
                    }
                }
                _ => dropped(NspReason::UnsupportedOperator),
            }
        }
        "loved" => {
            if !matches!(op, RawOp::Is | RawOp::IsNot) {
                return dropped(NspReason::UnsupportedOperator);
            }
            let Some(value) = parse_bool(value) else {
                return dropped(NspReason::InvalidValue);
            };
            let value = if op == RawOp::IsNot { !value } else { value };
            validate_leaf(TrackRule::Favorite { value }, source, source_id, Vec::new())
        }
        "playcount" => {
            let at_least = |n: i64| -> Result<TrackRule, NspReason> {
                if (1..=MAX_PLAY_COUNT).contains(&n) {
                    Ok(TrackRule::PlayCount {
                        op: NumberRangeOperator::AtLeast,
                        value: Some(n as u32),
                        min: None,
                        max: None,
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            let at_most = |n: i64| -> Result<TrackRule, NspReason> {
                if (0..=MAX_PLAY_COUNT).contains(&n) {
                    Ok(TrackRule::PlayCount {
                        op: NumberRangeOperator::AtMost,
                        value: Some(n as u32),
                        min: None,
                        max: None,
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            match op {
                RawOp::Is => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if !(0..=MAX_PLAY_COUNT).contains(&n) {
                        return dropped(NspReason::InvalidValue);
                    }
                    validate_leaf(
                        TrackRule::PlayCount {
                            op: NumberRangeOperator::Is,
                            value: Some(n as u32),
                            min: None,
                            max: None,
                        },
                        source,
                        source_id,
                        Vec::new(),
                    )
                }
                RawOp::IsNot => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if n == 0 {
                        return match at_least(1) {
                            Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                            Err(reason) => dropped(reason),
                        };
                    }
                    if !(1..=MAX_PLAY_COUNT).contains(&n) {
                        return dropped(NspReason::InvalidValue);
                    }
                    let mut rules = Vec::new();
                    if let Ok(rule) = at_most(n - 1) {
                        rules.push(rule);
                    }
                    if let Ok(rule) = at_least(n + 1) {
                        rules.push(rule);
                    }
                    if rules.len() == 1 {
                        validate_leaf(rules.remove(0), source, source_id, Vec::new())
                    } else {
                        let rules = rules
                            .into_iter()
                            .map(|rule| (rule, source.clone(), source_id))
                            .collect();
                        expand_group(RuleMatch::Any, rules, Vec::new(), source, source_id)
                    }
                }
                RawOp::Gt => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if n < 0 {
                        return MNode::dropped(
                            source,
                            source_id,
                            NspOutcome::Dropped,
                            NspReason::MatchesEverything,
                            Some(NoteEffect::Same),
                        );
                    }
                    if n >= MAX_PLAY_COUNT {
                        return dropped(NspReason::InvalidValue);
                    }
                    match at_least(n + 1) {
                        Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::Lt => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if !(1..=MAX_PLAY_COUNT).contains(&n) {
                        return dropped(NspReason::InvalidValue);
                    }
                    match at_most(n - 1) {
                        Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::InTheRange => {
                    let Some((lo, hi)) = parse_range(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if lo.fract() != 0.0
                        || hi.fract() != 0.0
                        || lo < 0.0
                        || hi > MAX_PLAY_COUNT as f64
                        || lo > hi
                    {
                        return dropped(NspReason::InvalidValue);
                    }
                    validate_leaf(
                        TrackRule::PlayCount {
                            op: NumberRangeOperator::Between,
                            value: None,
                            min: Some(lo as u32),
                            max: Some(hi as u32),
                        },
                        source,
                        source_id,
                        Vec::new(),
                    )
                }
                _ => dropped(NspReason::UnsupportedOperator),
            }
        }
        "lastplayed" => match op {
            RawOp::InTheLast | RawOp::NotInTheLast => {
                let Some(days) = parse_i64(value) else {
                    return dropped(NspReason::InvalidValue);
                };
                if !(1..=i64::from(MAX_RECENCY_DAYS)).contains(&days) {
                    return dropped(NspReason::InvalidValue);
                }
                let op = if op == RawOp::InTheLast {
                    crate::local::rules::RecencyOperator::InLast
                } else {
                    crate::local::rules::RecencyOperator::NotInLast
                };
                validate_leaf(
                    TrackRule::LastPlayed {
                        op,
                        days: Some(days as u32),
                    },
                    source,
                    source_id,
                    Vec::new(),
                )
            }
            _ => dropped(NspReason::UnsupportedOperator),
        },
        "dateadded" => match op {
            RawOp::InTheLast | RawOp::NotInTheLast => {
                let Some(days) = parse_i64(value) else {
                    return dropped(NspReason::InvalidValue);
                };
                if !(1..=i64::from(MAX_RECENCY_DAYS)).contains(&days) {
                    return dropped(NspReason::InvalidValue);
                }
                let op = if op == RawOp::InTheLast {
                    WindowOperator::InLast
                } else {
                    WindowOperator::NotInLast
                };
                validate_leaf(
                    TrackRule::DateAdded {
                        op,
                        days: days as u32,
                    },
                    source,
                    source_id,
                    Vec::new(),
                )
            }
            _ => dropped(NspReason::UnsupportedOperator),
        },
        "year" => {
            let year_is = |n: i64, op: NumberRangeOperator| -> Result<TrackRule, NspReason> {
                if (MIN_YEAR..=MAX_YEAR).contains(&n) {
                    Ok(TrackRule::Year {
                        op,
                        value: Some(n),
                        min: None,
                        max: None,
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            match op {
                RawOp::Is => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    match year_is(n, NumberRangeOperator::Is) {
                        Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::Gt => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    let Some(next) = n.checked_add(1) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    match year_is(next, NumberRangeOperator::AtLeast) {
                        Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::Lt => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    let Some(prev) = n.checked_sub(1) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    match year_is(prev, NumberRangeOperator::AtMost) {
                        Ok(rule) => validate_leaf(rule, source, source_id, Vec::new()),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::InTheRange => {
                    let Some((lo, hi)) = parse_range(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if lo.fract() != 0.0
                        || hi.fract() != 0.0
                        || lo < MIN_YEAR as f64
                        || hi > MAX_YEAR as f64
                        || lo > hi
                    {
                        return dropped(NspReason::InvalidValue);
                    }
                    validate_leaf(
                        TrackRule::Year {
                            op: NumberRangeOperator::Between,
                            value: None,
                            min: Some(lo as i64),
                            max: Some(hi as i64),
                        },
                        source,
                        source_id,
                        Vec::new(),
                    )
                }
                RawOp::IsNot => {
                    let Some(n) = parse_i64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if !(MIN_YEAR..=MAX_YEAR).contains(&n) {
                        return dropped(NspReason::InvalidValue);
                    }
                    let mut rules = Vec::new();
                    if n > MIN_YEAR
                        && let Ok(rule) = year_is(n - 1, NumberRangeOperator::AtMost)
                    {
                        rules.push(rule);
                    }
                    if n < MAX_YEAR
                        && let Ok(rule) = year_is(n + 1, NumberRangeOperator::AtLeast)
                    {
                        rules.push(rule);
                    }
                    if rules.len() == 1 {
                        validate_leaf(rules.remove(0), source, source_id, Vec::new())
                    } else {
                        let rules = rules
                            .into_iter()
                            .map(|rule| (rule, source.clone(), source_id))
                            .collect();
                        expand_group(RuleMatch::Any, rules, Vec::new(), source, source_id)
                    }
                }
                _ => dropped(NspReason::UnsupportedOperator),
            }
        }
        "genre" => {
            if !matches!(op, RawOp::Is | RawOp::IsNot) {
                return dropped(NspReason::UnsupportedOperator);
            }
            let Some(value) = value.as_str() else {
                return dropped(NspReason::InvalidValue);
            };
            let op = if op == RawOp::Is {
                MembershipOperator::Is
            } else {
                MembershipOperator::IsNot
            };
            validate_leaf(
                TrackRule::Genre {
                    op,
                    value: value.to_owned(),
                },
                source,
                source_id,
                Vec::new(),
            )
        }
        "artist" | "albumartist" => {
            if !matches!(op, RawOp::Is | RawOp::IsNot) {
                return dropped(NspReason::UnsupportedOperator);
            }
            let Some(name) = value.as_str() else {
                return dropped(NspReason::InvalidValue);
            };
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return dropped(NspReason::InvalidValue);
            }
            let is_album_artist = field.field == "albumartist";
            let folded = fold_text(trimmed);
            let matches = lookup.get(&folded).cloned().unwrap_or_default();
            if matches.is_empty() {
                let is_is_not = op == RawOp::IsNot;
                let note = NspNote {
                    source: truncate_source(source.clone()),
                    outcome: NspOutcome::Dropped,
                    reason: NspReason::ArtistNotFound,
                    effect: NoteEffect::Same,
                };
                return MNode::constant(is_is_not, note, source, source_id);
            }
            if matches.len() > 4 {
                return dropped(NspReason::ArtistAmbiguous);
            }
            let membership = if op == RawOp::Is {
                MembershipOperator::Is
            } else {
                MembershipOperator::IsNot
            };
            let mut rules = Vec::with_capacity(matches.len());
            for artist in matches {
                let rule = if is_album_artist {
                    TrackRule::AlbumArtist {
                        op: membership,
                        artist_id: artist.id,
                    }
                } else {
                    TrackRule::Artist {
                        op: membership,
                        artist_id: artist.id,
                    }
                };
                let checked = match validate_track_rule(rule, 0) {
                    Ok(rule) => rule,
                    Err(_) => return dropped(NspReason::InvalidValue),
                };
                rules.push((checked, source.clone(), source_id));
            }
            if rules.len() == 1 {
                validate_leaf(rules.remove(0).0, source, source_id, Vec::new())
            } else {
                let mode = if op == RawOp::Is {
                    RuleMatch::Any
                } else {
                    RuleMatch::All
                };
                expand_group(mode, rules, Vec::new(), source, source_id)
            }
        }
        "duration" => {
            let duration_at_least = |seconds: i64| -> Result<TrackRule, NspReason> {
                if (1..=i64::from(MAX_DURATION_SECONDS)).contains(&seconds) {
                    Ok(TrackRule::Duration {
                        op: DurationOperator::AtLeast,
                        value: Some(seconds as u32),
                        min: None,
                        max: None,
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            let duration_at_most = |seconds: i64| -> Result<TrackRule, NspReason> {
                if (0..=i64::from(MAX_DURATION_SECONDS)).contains(&seconds) {
                    Ok(TrackRule::Duration {
                        op: DurationOperator::AtMost,
                        value: Some(seconds as u32),
                        min: None,
                        max: None,
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            let duration_between = |lo: i64, hi: i64| -> Result<TrackRule, NspReason> {
                if (0..=i64::from(MAX_DURATION_SECONDS)).contains(&lo)
                    && (0..=i64::from(MAX_DURATION_SECONDS)).contains(&hi)
                    && lo <= hi
                {
                    Ok(TrackRule::Duration {
                        op: DurationOperator::Between,
                        value: None,
                        min: Some(lo as u32),
                        max: Some(hi as u32),
                    })
                } else {
                    Err(NspReason::InvalidValue)
                }
            };
            match op {
                RawOp::Gt => {
                    let Some(x) = parse_f64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if x < 0.0 || x > f64::from(MAX_DURATION_SECONDS) {
                        return dropped(NspReason::InvalidValue);
                    }
                    if x < 1.0 {
                        return MNode::dropped(
                            source,
                            source_id,
                            NspOutcome::Dropped,
                            NspReason::MatchesEverything,
                            Some(NoteEffect::Same),
                        );
                    }
                    let floored = x.floor() as i64;
                    let mut notes = Vec::new();
                    if x.fract() != 0.0 {
                        notes.push(NspNote {
                            source: truncate_source(source.clone()),
                            outcome: NspOutcome::Approximated,
                            reason: NspReason::FormatApproximated,
                            effect: NoteEffect::Wider,
                        });
                    }
                    match duration_at_least(floored) {
                        Ok(rule) => validate_leaf(rule, source, source_id, notes),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::Lt => {
                    let Some(x) = parse_f64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if x <= 0.0 || x > f64::from(MAX_DURATION_SECONDS) {
                        return dropped(NspReason::InvalidValue);
                    }
                    let ceiled = x.ceil() as i64;
                    let mut notes = Vec::new();
                    if x.fract() != 0.0 {
                        notes.push(NspNote {
                            source: truncate_source(source.clone()),
                            outcome: NspOutcome::Approximated,
                            reason: NspReason::FormatApproximated,
                            effect: NoteEffect::Wider,
                        });
                    }
                    match duration_at_most(ceiled) {
                        Ok(rule) => validate_leaf(rule, source, source_id, notes),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::Is => {
                    let Some(x) = parse_f64(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if x < 0.0 || x > f64::from(MAX_DURATION_SECONDS) {
                        return dropped(NspReason::InvalidValue);
                    }
                    let (lo, hi) = (x.floor() as i64, x.ceil() as i64);
                    let mut notes = Vec::new();
                    if x.fract() != 0.0 {
                        notes.push(NspNote {
                            source: truncate_source(source.clone()),
                            outcome: NspOutcome::Approximated,
                            reason: NspReason::FormatApproximated,
                            effect: NoteEffect::Wider,
                        });
                    }
                    match duration_between(lo, hi) {
                        Ok(rule) => validate_leaf(rule, source, source_id, notes),
                        Err(reason) => dropped(reason),
                    }
                }
                RawOp::InTheRange => {
                    let Some((lo, hi)) = parse_range(value) else {
                        return dropped(NspReason::InvalidValue);
                    };
                    if lo < 0.0 || hi > f64::from(MAX_DURATION_SECONDS) || lo > hi {
                        return dropped(NspReason::InvalidValue);
                    }
                    let (low, high) = (lo.floor() as i64, hi.ceil() as i64);
                    let mut notes = Vec::new();
                    if lo.fract() != 0.0 || hi.fract() != 0.0 {
                        notes.push(NspNote {
                            source: truncate_source(source.clone()),
                            outcome: NspOutcome::Approximated,
                            reason: NspReason::FormatApproximated,
                            effect: NoteEffect::Wider,
                        });
                    }
                    match duration_between(low, high) {
                        Ok(rule) => validate_leaf(rule, source, source_id, notes),
                        Err(reason) => dropped(reason),
                    }
                }
                _ => dropped(NspReason::UnsupportedOperator),
            }
        }
        "filetype" => {
            if !matches!(op, RawOp::Is | RawOp::IsNot) {
                return dropped(NspReason::UnsupportedOperator);
            }
            let Some(text) = value.as_str() else {
                return dropped(NspReason::InvalidValue);
            };
            let lower = text.trim().to_ascii_lowercase();
            if lower == "m4a" || lower == "mp4" {
                return dropped(NspReason::UnsupportedOperator);
            }
            let lossless = if LOSSLESS_FORMATS.contains(&lower.as_str()) {
                true
            } else if LOSSY_FORMATS.contains(&lower.as_str()) {
                false
            } else {
                return dropped(NspReason::UnsupportedOperator);
            };
            let value = if op == RawOp::Is { lossless } else { !lossless };
            let effect = if op == RawOp::Is {
                NoteEffect::Wider
            } else {
                NoteEffect::Narrower
            };
            let note = NspNote {
                source: truncate_source(source.clone()),
                outcome: NspOutcome::Approximated,
                reason: NspReason::FormatApproximated,
                effect,
            };
            validate_leaf(TrackRule::Lossless { value }, source, source_id, vec![note])
        }
        _ => dropped(NspReason::UnknownField),
    }
}

pub(super) fn map_raw_node(node: &RawNode, lookup: &HashMap<String, Vec<ArtistMatch>>) -> MNode {
    match node {
        RawNode::Group {
            mode,
            children,
            source,
        } => {
            let mapped = children
                .iter()
                .map(|child| map_raw_node(child, lookup))
                .collect();
            MNode::group(*mode, mapped, source.clone(), None)
        }
        RawNode::Op { op, fields, source } => {
            if fields.len() == 1 {
                map_field(*op, &fields[0], lookup)
            } else {
                let mapped = fields
                    .iter()
                    .map(|field| map_field(*op, field, lookup))
                    .collect();
                MNode::group(RuleMatch::All, mapped, source.clone(), None)
            }
        }
    }
}
