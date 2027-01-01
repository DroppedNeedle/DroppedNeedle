//! Validation and normalization for smart filter rules.

use droppedneedle_kernel::db::fold_text;

use super::{
    AlbumRule, ArtistRule, DurationOperator, MAX_ARTIST_ID_BYTES, MAX_CURSOR_CLOCK_AGE_MS,
    MAX_DR_SCORE, MAX_DURATION_SECONDS, MAX_GENRE_BYTES, MAX_LRA_LU, MAX_PLAY_COUNT, MAX_PLR_DB,
    MAX_RECENCY_DAYS, MAX_TRACK_RULES, MAX_TRUE_PEAK_DBTP, MAX_YEAR, MIN_DR_SCORE, MIN_LRA_LU,
    MIN_PLR_DB, MIN_RECENCY_DAYS, MIN_TRUE_PEAK_DBTP, MIN_YEAR, NumberRangeOperator,
    RatingOperator, RecencyOperator, TrackRule, TrackRuleGroup, TrackRuleSubgroup, WindowOperator,
};

pub(super) fn check_rule_count(len: usize, max: usize) -> Result<(), String> {
    if len == 0 {
        return Err("rule_group must include at least 1 rule".to_owned());
    }
    if len > max {
        return Err(format!("rule_group accepts at most {max} rules"));
    }
    Ok(())
}

fn validate_rating(
    op: RatingOperator,
    value: Option<u8>,
    slot: usize,
) -> Result<Option<u8>, String> {
    match (op, value) {
        (RatingOperator::IsUnrated, None) => Ok(None),
        (RatingOperator::IsUnrated, Some(_)) => Err(format!(
            "rule {slot}: rating is_unrated must not include a value"
        )),
        (_, Some(stars @ 1..=5)) => Ok(Some(stars)),
        (_, Some(other)) => Err(format!(
            "rule {slot}: rating {other} out of range: want 1-5"
        )),
        (_, None) => Err(format!(
            "rule {slot}: rating rule requires a star value (1-5)"
        )),
    }
}

struct YearBounds {
    value: Option<i64>,
    min: Option<i64>,
    max: Option<i64>,
}

fn validate_i64_range(
    label: &str,
    op: NumberRangeOperator,
    value: Option<i64>,
    min: Option<i64>,
    max: Option<i64>,
    (min_allowed, max_allowed): (i64, i64),
    slot: usize,
) -> Result<YearBounds, String> {
    match op {
        NumberRangeOperator::Is | NumberRangeOperator::AtLeast | NumberRangeOperator::AtMost => {
            if min.is_some() || max.is_some() {
                return Err(format!(
                    "rule {slot}: {label} rule with single value must not include min or max"
                ));
            }
            match value {
                Some(v) if (min_allowed..=max_allowed).contains(&v) => Ok(YearBounds {
                    value: Some(v),
                    min: None,
                    max: None,
                }),
                Some(other) => Err(format!(
                    "rule {slot}: {label} {other} out of range: want {min_allowed}-{max_allowed}"
                )),
                None => Err(format!(
                    "rule {slot}: {label} rule requires a value ({min_allowed}-{max_allowed})"
                )),
            }
        }
        NumberRangeOperator::Between => {
            if value.is_some() {
                return Err(format!(
                    "rule {slot}: {label} between must not include value"
                ));
            }
            let (Some(lo), Some(hi)) = (min, max) else {
                return Err(format!(
                    "rule {slot}: {label} between requires both min and max ({min_allowed}-{max_allowed})"
                ));
            };
            if !(min_allowed..=max_allowed).contains(&lo) {
                return Err(format!(
                    "rule {slot}: {label} min {lo} out of range: want {min_allowed}-{max_allowed}"
                ));
            }
            if !(min_allowed..=max_allowed).contains(&hi) {
                return Err(format!(
                    "rule {slot}: {label} max {hi} out of range: want {min_allowed}-{max_allowed}"
                ));
            }
            if lo > hi {
                return Err(format!(
                    "rule {slot}: {label} min ({lo}) must be less than or equal to max ({hi})"
                ));
            }
            Ok(YearBounds {
                value: None,
                min: Some(lo),
                max: Some(hi),
            })
        }
    }
}

fn validate_year(
    op: NumberRangeOperator,
    value: Option<i64>,
    min: Option<i64>,
    max: Option<i64>,
    slot: usize,
) -> Result<YearBounds, String> {
    validate_i64_range("year", op, value, min, max, (MIN_YEAR, MAX_YEAR), slot)
}

/// Check that a cursor's pinned snapshot clock is not in the future and no
/// older than [`MAX_CURSOR_CLOCK_AGE_MS`] relative to `now_ms`.
pub(crate) fn validate_cursor_clock(at: i64, now_ms: i64) -> Result<i64, &'static str> {
    if at > now_ms || now_ms.saturating_sub(at) > MAX_CURSOR_CLOCK_AGE_MS {
        return Err("cursor has expired; start from the first page");
    }
    Ok(at)
}

fn validate_genre(raw: &str, slot: usize) -> Result<String, String> {
    let value = checked_text("genre", raw, MAX_GENRE_BYTES, slot)?;
    if fold_text(&value).is_empty() {
        return Err(format!("rule {slot}: genre must contain searchable text"));
    }
    Ok(value)
}

struct PlayCountBounds {
    value: Option<u32>,
    min: Option<u32>,
    max: Option<u32>,
}

fn validate_play_count(
    op: NumberRangeOperator,
    value: Option<u32>,
    min: Option<u32>,
    max: Option<u32>,
    slot: usize,
) -> Result<PlayCountBounds, String> {
    match op {
        NumberRangeOperator::Is | NumberRangeOperator::AtLeast | NumberRangeOperator::AtMost => {
            if min.is_some() || max.is_some() {
                return Err(format!(
                    "rule {slot}: play_count rule with single value must not include min or max"
                ));
            }
            let min_allowed = u32::from(op == NumberRangeOperator::AtLeast);
            match value {
                Some(count) if (min_allowed..=MAX_PLAY_COUNT).contains(&count) => {
                    Ok(PlayCountBounds {
                        value: Some(count),
                        min: None,
                        max: None,
                    })
                }
                Some(other) => Err(format!(
                    "rule {slot}: play_count {other} out of range: want {min_allowed}-{MAX_PLAY_COUNT}"
                )),
                None => Err(format!(
                    "rule {slot}: play_count rule requires a value ({min_allowed}-{MAX_PLAY_COUNT})"
                )),
            }
        }
        NumberRangeOperator::Between => {
            if value.is_some() {
                return Err(format!(
                    "rule {slot}: play_count between must not include value"
                ));
            }
            let (Some(lo), Some(hi)) = (min, max) else {
                return Err(format!(
                    "rule {slot}: play_count between requires both min and max (0-{MAX_PLAY_COUNT})"
                ));
            };
            if lo > MAX_PLAY_COUNT {
                return Err(format!(
                    "rule {slot}: play_count min {lo} out of range: want 0-{MAX_PLAY_COUNT}"
                ));
            }
            if hi > MAX_PLAY_COUNT {
                return Err(format!(
                    "rule {slot}: play_count max {hi} out of range: want 0-{MAX_PLAY_COUNT}"
                ));
            }
            if lo > hi {
                return Err(format!(
                    "rule {slot}: play_count min ({lo}) must be less than or equal to max ({hi})"
                ));
            }
            Ok(PlayCountBounds {
                value: None,
                min: Some(lo),
                max: Some(hi),
            })
        }
    }
}

fn validate_last_played(
    op: RecencyOperator,
    days: Option<u32>,
    slot: usize,
) -> Result<Option<u32>, String> {
    match (op, days) {
        (RecencyOperator::Never, None) => Ok(None),
        (RecencyOperator::Never, Some(_)) => Err(format!(
            "rule {slot}: last_played never must not include days"
        )),
        (RecencyOperator::InLast | RecencyOperator::NotInLast, Some(d))
            if (MIN_RECENCY_DAYS..=MAX_RECENCY_DAYS).contains(&d) =>
        {
            Ok(Some(d))
        }
        (RecencyOperator::InLast | RecencyOperator::NotInLast, Some(other)) => Err(format!(
            "rule {slot}: last_played days {other} out of range: want {MIN_RECENCY_DAYS}-{MAX_RECENCY_DAYS}"
        )),
        (RecencyOperator::InLast | RecencyOperator::NotInLast, None) => Err(format!(
            "rule {slot}: last_played rule requires days ({MIN_RECENCY_DAYS}-{MAX_RECENCY_DAYS})"
        )),
    }
}

fn validate_date_added(op: WindowOperator, days: u32, slot: usize) -> Result<u32, String> {
    if (MIN_RECENCY_DAYS..=MAX_RECENCY_DAYS).contains(&days) {
        return Ok(days);
    }
    let op = match op {
        WindowOperator::InLast => "in_last",
        WindowOperator::NotInLast => "not_in_last",
    };
    Err(format!(
        "rule {slot}: date_added {op} days {days} out of range: want {MIN_RECENCY_DAYS}-{MAX_RECENCY_DAYS}"
    ))
}

struct DurationBounds {
    value: Option<u32>,
    min: Option<u32>,
    max: Option<u32>,
}

fn validate_duration(
    op: DurationOperator,
    value: Option<u32>,
    min: Option<u32>,
    max: Option<u32>,
    slot: usize,
) -> Result<DurationBounds, String> {
    match op {
        DurationOperator::AtLeast | DurationOperator::AtMost => {
            if min.is_some() || max.is_some() {
                return Err(format!(
                    "rule {slot}: duration rule with single value must not include min or max"
                ));
            }
            let min_allowed = u32::from(op == DurationOperator::AtLeast);
            match value {
                Some(seconds) if (min_allowed..=MAX_DURATION_SECONDS).contains(&seconds) => {
                    Ok(DurationBounds {
                        value: Some(seconds),
                        min: None,
                        max: None,
                    })
                }
                Some(other) => Err(format!(
                    "rule {slot}: duration {other} out of range: want {min_allowed}-{MAX_DURATION_SECONDS}"
                )),
                None => Err(format!(
                    "rule {slot}: duration rule requires a value ({min_allowed}-{MAX_DURATION_SECONDS})"
                )),
            }
        }
        DurationOperator::Between => {
            if value.is_some() {
                return Err(format!(
                    "rule {slot}: duration between must not include value"
                ));
            }
            let (Some(lo), Some(hi)) = (min, max) else {
                return Err(format!(
                    "rule {slot}: duration between requires both min and max (0-{MAX_DURATION_SECONDS})"
                ));
            };
            if lo > MAX_DURATION_SECONDS {
                return Err(format!(
                    "rule {slot}: duration min {lo} out of range: want 0-{MAX_DURATION_SECONDS}"
                ));
            }
            if hi > MAX_DURATION_SECONDS {
                return Err(format!(
                    "rule {slot}: duration max {hi} out of range: want 0-{MAX_DURATION_SECONDS}"
                ));
            }
            if lo > hi {
                return Err(format!(
                    "rule {slot}: duration min ({lo}) must be less than or equal to max ({hi})"
                ));
            }
            Ok(DurationBounds {
                value: None,
                min: Some(lo),
                max: Some(hi),
            })
        }
    }
}

pub(crate) fn validate_track_rule(rule: TrackRule, index: usize) -> Result<TrackRule, String> {
    let slot = index + 1;
    match rule {
        TrackRule::Rating { op, value } => Ok(TrackRule::Rating {
            op,
            value: validate_rating(op, value, slot)?,
        }),
        TrackRule::Favorite { value } => Ok(TrackRule::Favorite { value }),
        TrackRule::ArtistTaste { op } => Ok(TrackRule::ArtistTaste { op }),
        TrackRule::Artist { op, artist_id } => {
            let artist_id = checked_text("artist_id", &artist_id, MAX_ARTIST_ID_BYTES, slot)?;
            Ok(TrackRule::Artist { op, artist_id })
        }
        TrackRule::Genre { op, value } => Ok(TrackRule::Genre {
            op,
            value: validate_genre(&value, slot)?,
        }),
        TrackRule::Year {
            op,
            value,
            min,
            max,
        } => {
            let bounds = validate_year(op, value, min, max, slot)?;
            Ok(TrackRule::Year {
                op,
                value: bounds.value,
                min: bounds.min,
                max: bounds.max,
            })
        }
        TrackRule::PlayCount {
            op,
            value,
            min,
            max,
        } => {
            let bounds = validate_play_count(op, value, min, max, slot)?;
            Ok(TrackRule::PlayCount {
                op,
                value: bounds.value,
                min: bounds.min,
                max: bounds.max,
            })
        }
        TrackRule::LastPlayed { op, days } => Ok(TrackRule::LastPlayed {
            op,
            days: validate_last_played(op, days, slot)?,
        }),
        TrackRule::DateAdded { op, days } => Ok(TrackRule::DateAdded {
            op,
            days: validate_date_added(op, days, slot)?,
        }),
        TrackRule::AlbumArtist { op, artist_id } => {
            let artist_id = checked_text("artist_id", &artist_id, MAX_ARTIST_ID_BYTES, slot)?;
            Ok(TrackRule::AlbumArtist { op, artist_id })
        }
        TrackRule::Duration {
            op,
            value,
            min,
            max,
        } => {
            let bounds = validate_duration(op, value, min, max, slot)?;
            Ok(TrackRule::Duration {
                op,
                value: bounds.value,
                min: bounds.min,
                max: bounds.max,
            })
        }
        TrackRule::Lossless { value } => Ok(TrackRule::Lossless { value }),
        TrackRule::SoundTag { op, value } => Ok(TrackRule::SoundTag { op, value }),
        TrackRule::DynamicRange {
            op,
            value,
            min,
            max,
        } => {
            let b = validate_i64_range(
                "dynamic_range",
                op,
                value,
                min,
                max,
                (MIN_DR_SCORE, MAX_DR_SCORE),
                slot,
            )?;
            Ok(TrackRule::DynamicRange {
                op,
                value: b.value,
                min: b.min,
                max: b.max,
            })
        }
        TrackRule::LoudnessRange {
            op,
            value,
            min,
            max,
        } => {
            let b = validate_i64_range(
                "loudness_range",
                op,
                value,
                min,
                max,
                (MIN_LRA_LU, MAX_LRA_LU),
                slot,
            )?;
            Ok(TrackRule::LoudnessRange {
                op,
                value: b.value,
                min: b.min,
                max: b.max,
            })
        }
        TrackRule::TruePeak {
            op,
            value,
            min,
            max,
        } => {
            let b = validate_i64_range(
                "true_peak",
                op,
                value,
                min,
                max,
                (MIN_TRUE_PEAK_DBTP, MAX_TRUE_PEAK_DBTP),
                slot,
            )?;
            Ok(TrackRule::TruePeak {
                op,
                value: b.value,
                min: b.min,
                max: b.max,
            })
        }
        TrackRule::Plr {
            op,
            value,
            min,
            max,
        } => {
            let b = validate_i64_range("plr", op, value, min, max, (MIN_PLR_DB, MAX_PLR_DB), slot)?;
            Ok(TrackRule::Plr {
                op,
                value: b.value,
                min: b.min,
                max: b.max,
            })
        }
        TrackRule::AudioHealth { value } => Ok(TrackRule::AudioHealth { value }),
    }
}

pub(super) fn validate_track_group(group: TrackRuleGroup) -> Result<TrackRuleGroup, String> {
    let TrackRuleGroup {
        mode,
        rules,
        groups,
    } = group;
    let mut slot = 0;
    let mut normalized_rules = Vec::with_capacity(rules.len());
    for rule in rules {
        normalized_rules.push(validate_track_rule(rule, slot)?);
        slot += 1;
    }
    let mut normalized_groups = Vec::with_capacity(groups.len());
    for (index, group) in groups.into_iter().enumerate() {
        if group.rules.is_empty() {
            return Err(format!("group {} must include at least 1 rule", index + 1));
        }
        let mut subgroup_rules = Vec::with_capacity(group.rules.len());
        for rule in group.rules {
            subgroup_rules.push(validate_track_rule(rule, slot)?);
            slot += 1;
        }
        normalized_groups.push(TrackRuleSubgroup {
            mode: group.mode,
            rules: subgroup_rules,
        });
    }
    let mut kept_groups = Vec::with_capacity(normalized_groups.len());
    for group in normalized_groups {
        if group.rules.len() == 1 || group.mode == mode {
            normalized_rules.extend(group.rules);
        } else {
            kept_groups.push(group);
        }
    }
    let (mode, rules, groups) = if normalized_rules.is_empty() && kept_groups.len() == 1 {
        let group = kept_groups.remove(0);
        (group.mode, group.rules, Vec::new())
    } else {
        (mode, normalized_rules, kept_groups)
    };
    let total = rules.len() + groups.iter().map(|group| group.rules.len()).sum::<usize>();
    check_rule_count(total, MAX_TRACK_RULES)?;
    Ok(TrackRuleGroup::from_parts(mode, rules, groups))
}

pub(super) fn validate_album_rule(rule: AlbumRule, index: usize) -> Result<AlbumRule, String> {
    let slot = index + 1;
    match rule {
        AlbumRule::Rating { op, value } => Ok(AlbumRule::Rating {
            op,
            value: validate_rating(op, value, slot)?,
        }),
        AlbumRule::Favorite { value } => Ok(AlbumRule::Favorite { value }),
        AlbumRule::Artist { op, artist_id } => {
            let artist_id = checked_text("artist_id", &artist_id, MAX_ARTIST_ID_BYTES, slot)?;
            Ok(AlbumRule::Artist { op, artist_id })
        }
        AlbumRule::Genre { op, value } => Ok(AlbumRule::Genre {
            op,
            value: validate_genre(&value, slot)?,
        }),
        AlbumRule::Year {
            op,
            value,
            min,
            max,
        } => {
            let bounds = validate_year(op, value, min, max, slot)?;
            Ok(AlbumRule::Year {
                op,
                value: bounds.value,
                min: bounds.min,
                max: bounds.max,
            })
        }
    }
}

pub(super) fn validate_artist_rule(rule: ArtistRule, index: usize) -> Result<ArtistRule, String> {
    let slot = index + 1;
    match rule {
        ArtistRule::Rating { op, value } => Ok(ArtistRule::Rating {
            op,
            value: validate_rating(op, value, slot)?,
        }),
        ArtistRule::Favorite { value } => Ok(ArtistRule::Favorite { value }),
    }
}

fn checked_text(label: &str, raw: &str, max_bytes: usize, slot: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("rule {slot}: {label} must not be blank"));
    }
    if trimmed.len() > max_bytes {
        return Err(format!("rule {slot}: {label} exceeds {max_bytes} bytes"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!(
            "rule {slot}: {label} must not contain control characters"
        ));
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::rules::RuleMatch;
    use crate::local::rules::{AlbumRuleGroup, ArtistRuleGroup};

    #[test]
    fn validates_and_hashes_canonical_track_rule_groups() {
        let a = TrackRuleGroup::parse_query(
            r#"{ "match": "all", "rules": [ { "field": "rating", "op": "at_least", "value": 4 }, { "field": "genre", "op": "is_not", "value": "  Holiday " } ] }"#,
        )
        .expect("valid rule group");
        let b = TrackRuleGroup::parse_query(
            r#"{"rules":[{"value":4,"op":"at_least","field":"rating"},{"value":"Holiday","op":"is_not","field":"genre"}],"match":"all"}"#,
        )
        .expect("same rule group with different key order");
        assert_eq!(a, b);
        assert_eq!(a.canonical_hash(), b.canonical_hash());
        assert_eq!(a.canonical_hash(), "3bbf12a56f5ca62a");
        assert!(a.is_personal());

        let non_personal = TrackRuleGroup::parse_query(
            r#"{"match":"any","rules":[{"field":"artist","op":"is","artist_id":"a1"},{"field":"genre","op":"is","value":"Rock"}]}"#,
        )
        .expect("non-personal rule group");
        assert!(!non_personal.is_personal());
    }

    #[test]
    fn normalizes_nested_track_groups_idempotently() {
        let hoisted = TrackRuleGroup::parse_query(
            r#"{"match":"all","rules":[],"groups":[{"match":"any","rules":[{"field":"favorite","value":true}]}]}"#,
        )
        .expect("one-leaf group is hoisted and lifted");
        assert_eq!(hoisted.mode(), RuleMatch::All);
        assert_eq!(hoisted.rules().len(), 1);
        assert!(hoisted.groups().is_empty());

        let merged = TrackRuleGroup::parse_query(
            r#"{"match":"any","rules":[{"field":"favorite","value":true}],"groups":[{"match":"any","rules":[{"field":"rating","op":"at_least","value":4},{"field":"genre","op":"is","value":"Rock"}]}]}"#,
        )
        .expect("same-mode subgroup merged");
        assert_eq!(merged.rules().len(), 3);
        assert!(merged.groups().is_empty());

        let lifted = TrackRuleGroup::parse_query(
            r#"{"match":"all","rules":[],"groups":[{"match":"any","rules":[{"field":"rating","op":"at_least","value":4},{"field":"genre","op":"is","value":"Rock"}]}]}"#,
        )
        .expect("lone subgroup lifted");
        assert_eq!(lifted.mode(), RuleMatch::Any);
        assert_eq!(lifted.rules().len(), 2);
        assert!(lifted.groups().is_empty());

        let nested = TrackRuleGroup::parse_query(
            r#"{"match":"all","rules":[],"groups":[{"match":"any","rules":[{"field":"rating","op":"at_least","value":4},{"field":"genre","op":"is","value":"Rock"}]}]}"#,
        )
        .expect("lift keeps flat hash stable");
        assert_eq!(nested, lifted);
        let repeated = nested.clone().validate().expect("idempotent");
        assert_eq!(repeated, nested);

        let grouped = TrackRuleGroup::parse_query(
            r#"{"match":"all","rules":[{"field":"favorite","value":true}],"groups":[{"match":"any","rules":[{"field":"rating","op":"at_least","value":4},{"field":"genre","op":"is","value":"Rock"}]}]}"#,
        )
        .expect("nested group survives");
        assert_eq!(grouped.groups().len(), 1);
        assert!(grouped.canonical_json().contains("\"groups\""));
    }

    #[test]
    fn bounds_new_track_fields_and_rule_caps() {
        for valid in [
            r#"{"match":"all","rules":[{"field":"date_added","op":"in_last","days":30}]}"#,
            r#"{"match":"all","rules":[{"field":"date_added","op":"not_in_last","days":36500}]}"#,
            r#"{"match":"all","rules":[{"field":"album_artist","op":"is_not","artist_id":" a1 "}]}"#,
            r#"{"match":"all","rules":[{"field":"duration","op":"at_least","value":1}]}"#,
            r#"{"match":"all","rules":[{"field":"duration","op":"at_most","value":0}]}"#,
            r#"{"match":"all","rules":[{"field":"duration","op":"between","min":0,"max":86400}]}"#,
            r#"{"match":"all","rules":[{"field":"lossless","value":false}]}"#,
        ] {
            assert!(TrackRuleGroup::parse_query(valid).is_ok(), "valid: {valid}");
        }
        for bad in [
            r#"{"match":"all","rules":[{"field":"date_added","op":"in_last","days":0}]}"#,
            r#"{"match":"all","rules":[{"field":"date_added","op":"in_last","days":36501}]}"#,
            r#"{"match":"all","rules":[{"field":"album_artist","op":"is","artist_id":"   "}]}"#,
            r#"{"match":"all","rules":[{"field":"album_artist","op":"is","artist_id":"a\n1"}]}"#,
            r#"{"match":"all","rules":[{"field":"rating","op":"at_least"}]}"#,
            r#"{"match":"all","rules":[{"field":"duration","op":"at_least","value":0}]}"#,
            r#"{"match":"all","rules":[{"field":"duration","op":"at_least","value":86401}]}"#,
            r#"{"match":"all","rules":[{"field":"duration","op":"at_most","value":86401}]}"#,
            r#"{"match":"all","rules":[{"field":"duration","op":"between","min":10,"max":5}]}"#,
            r#"{"match":"all","rules":[{"field":"duration","op":"between","value":5,"min":1,"max":10}]}"#,
        ] {
            assert!(TrackRuleGroup::parse_query(bad).is_err(), "reject: {bad}");
        }

        let sixteen = (0..16)
            .map(|_| r#"{"field":"lossless","value":true}"#)
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            TrackRuleGroup::parse_query(&format!(r#"{{"match":"all","rules":[{sixteen}]}}"#))
                .is_ok()
        );
        let seventeen = (0..17)
            .map(|_| r#"{"field":"lossless","value":true}"#)
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            TrackRuleGroup::parse_query(&format!(r#"{{"match":"all","rules":[{seventeen}]}}"#))
                .is_err()
        );
        assert!(
            TrackRuleGroup::parse_query(
                r#"{"match":"all","rules":[],"groups":[{"match":"any","rules":[]}]}"#
            )
            .is_err()
        );

        let album_eight = (0..8)
            .map(|_| r#"{"field":"favorite","value":true}"#)
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            AlbumRuleGroup::parse_query(&format!(r#"{{"match":"all","rules":[{album_eight}]}}"#))
                .is_ok()
        );
        let artist_nine = (0..9)
            .map(|_| r#"{"field":"favorite","value":true}"#)
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            ArtistRuleGroup::parse_query(&format!(r#"{{"match":"all","rules":[{artist_nine}]}}"#))
                .is_err()
        );
    }
}
