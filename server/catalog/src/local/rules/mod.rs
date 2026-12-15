//! Smart library filter rules: wire schema, validation, canonical hashing,
//! static SQL families, and planner evaluation.
//!
//! Track rules cover `rating`, `favorite`, `artist`, and `genre` with strict
//! `snake_case` JSON, closed `ToSchema` enums, and static `sql!` families.

pub(crate) mod eval;
pub(crate) mod plan;
pub(crate) mod sql;

use droppedneedle_kernel::db::fold_text;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use utoipa::ToSchema;

/// Maximum number of rules allowed in one filter group.
pub const MAX_RULES_PER_GROUP: usize = 8;

/// Maximum raw byte length accepted for a `rule_group` query parameter.
pub const MAX_RULE_GROUP_QUERY_BYTES: usize = 4096;

/// Maximum trimmed byte length of a genre rule value.
pub const MAX_GENRE_BYTES: usize = 120;

/// Maximum trimmed byte length of an artist identifier in a rule.
pub const MAX_ARTIST_ID_BYTES: usize = 120;

/// Minimum optional track limit for a saved smart playlist.
pub const MIN_PLAYLIST_LIMIT: u32 = 1;

/// Maximum optional track limit for a saved smart playlist.
pub const MAX_PLAYLIST_LIMIT: u32 = 10_000;

droppedneedle_kernel::sql_choice! {
    /// Deterministic track order for a saved smart playlist.
    #[derive(Default, Serialize, Deserialize, ToSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum SmartPlaylistSort {
        /// Track title, case-folded.
        #[default]
        Title,
        /// Import time.
        DateAdded,
        /// Track artist, then album, disc and track number.
        Artist,
        /// Album title, then disc and track number.
        Album,
    }
}

impl SmartPlaylistSort {
    /// Every allowed value of `SmartPlaylistSort`.
    pub const ALL: [Self; 4] = [Self::Title, Self::DateAdded, Self::Artist, Self::Album];

    /// Stored SQLite spelling for `catalog_smart_playlists.sort`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::DateAdded => "date_added",
            Self::Artist => "artist",
            Self::Album => "album",
        }
    }

    /// Decode a stored SQLite `sort` value.
    pub fn parse_db(raw: &str) -> Option<Self> {
        match raw {
            "title" => Some(Self::Title),
            "date_added" => Some(Self::DateAdded),
            "artist" => Some(Self::Artist),
            "album" => Some(Self::Album),
            _ => None,
        }
    }

    /// Map to the local catalog's [`crate::local::stores::TrackSort`].
    pub const fn to_track_sort(self) -> crate::local::stores::TrackSort {
        match self {
            Self::Title => crate::local::stores::TrackSort::Title,
            Self::DateAdded => crate::local::stores::TrackSort::DateAdded,
            Self::Artist => crate::local::stores::TrackSort::Artist,
            Self::Album => crate::local::stores::TrackSort::Album,
        }
    }
}

/// How rules in a group combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatch {
    /// Every rule in the group must match.
    All,
    /// At least one rule in the group must match.
    Any,
}

/// Comparison operator for a caller's star rating rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RatingOperator {
    /// Rated exactly `value` stars.
    Is,
    /// Rated `value` stars or more.
    AtLeast,
    /// Rated `value` stars or fewer.
    AtMost,
    /// Not rated by the caller (`value` must be absent).
    IsUnrated,
}

/// Inclusion or exclusion operator for artist and genre rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MembershipOperator {
    /// Item carries this artist or genre.
    Is,
    /// Item does not carry this artist or genre (includes untagged items for genres).
    IsNot,
}

/// Inclusive numeric comparisons used by release year rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NumberOperator {
    Is,
    AtLeast,
    AtMost,
}

/// Compare the listener's latest play to a rolling window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LastPlayedOperator {
    Within,
    OlderThan,
}

/// One smart filter rule evaluated against a library track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "field", rename_all = "snake_case", deny_unknown_fields)]
pub enum TrackRule {
    /// Number of local plays by this listener.
    Plays {
        op: NumberOperator,
        #[schema(maximum = 1000000)]
        value: u32,
    },
    /// Rolling window in days. OlderThan also includes never-played tracks.
    LastPlayed {
        op: LastPlayedOperator,
        #[schema(minimum = 1, maximum = 36500)]
        value: u16,
    },
    /// The year used to sort this album.
    Year {
        op: NumberOperator,
        #[schema(minimum = 1, maximum = 9999)]
        value: u16,
    },
    /// Filter by the caller's star rating on the track.
    Rating {
        op: RatingOperator,
        /// Required (`1..=5`) for `is`, `at_least`, `at_most`; forbidden for `is_unrated`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1, maximum = 5)]
        value: Option<u8>,
    },
    /// Filter by whether the caller has favourited the track.
    Favorite { value: bool },
    /// Filter by credited track artist (resolved through merged/retired aliases on read).
    Artist {
        op: MembershipOperator,
        artist_id: String,
    },
    /// Filter by track genre tag (`local_track_genres.folded_name`).
    Genre {
        op: MembershipOperator,
        value: String,
    },
}

/// A validated compound filter over library tracks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackRuleGroup {
    /// Whether all rules or any rule must match.
    #[serde(rename = "match")]
    pub mode: RuleMatch,
    /// Between 1 and 8 rules.
    pub rules: Vec<TrackRule>,
}

impl TrackRuleGroup {
    /// Parse and validate a `rule_group` JSON query parameter.
    pub fn parse_query(raw: &str) -> Result<Self, String> {
        if raw.len() > MAX_RULE_GROUP_QUERY_BYTES {
            return Err(format!(
                "rule_group exceeds {MAX_RULE_GROUP_QUERY_BYTES} bytes"
            ));
        }
        let parsed: Self = serde_json::from_str(raw)
            .map_err(|error| format!("invalid rule_group JSON: {error}"))?;
        parsed.validate()
    }

    /// Validate bounds and normalize text values in place.
    pub fn validate(self) -> Result<Self, String> {
        if self.rules.is_empty() {
            return Err("rule_group must include at least 1 rule".to_owned());
        }
        if self.rules.len() > MAX_RULES_PER_GROUP {
            return Err(format!(
                "rule_group accepts at most {MAX_RULES_PER_GROUP} rules"
            ));
        }
        let mut normalized = Vec::with_capacity(self.rules.len());
        for (index, rule) in self.rules.into_iter().enumerate() {
            normalized.push(validate_track_rule(rule, index)?);
        }
        Ok(Self {
            mode: self.mode,
            rules: normalized,
        })
    }

    pub(crate) fn time_relative(&self) -> bool {
        self.rules
            .iter()
            .any(|rule| matches!(rule, TrackRule::LastPlayed { .. }))
    }

    /// True when any rule depends on private data for this listener.
    pub fn is_personal(&self) -> bool {
        self.rules.iter().any(|rule| {
            matches!(
                rule,
                TrackRule::Plays { .. }
                    | TrackRule::LastPlayed { .. }
                    | TrackRule::Rating { .. }
                    | TrackRule::Favorite { .. }
            )
        })
    }

    /// Artist identifiers referenced by artist rules in this group.
    pub fn artist_ids(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().filter_map(|rule| match rule {
            TrackRule::Artist { artist_id, .. } => Some(artist_id.as_str()),
            _ => None,
        })
    }

    /// Deterministic JSON encoding of this validated rule group.
    pub fn canonical_json(&self) -> String {
        // Structs with primitive/string fields cannot fail to serialize.
        serde_json::to_string(self).unwrap_or_default()
    }

    /// 16-hex-character SHA-256 fingerprint for cursor order binding.
    pub fn canonical_hash(&self) -> String {
        let digest = Sha256::digest(self.canonical_json().as_bytes());
        hex::encode(&digest[..8])
    }
}

fn validate_track_rule(rule: TrackRule, index: usize) -> Result<TrackRule, String> {
    let slot = index + 1;
    match rule {
        TrackRule::Plays {
            value: 0..=1_000_000,
            ..
        }
        | TrackRule::LastPlayed {
            value: 1..=36_500, ..
        } => Ok(rule),
        TrackRule::Plays { .. } => Err(format!(
            "rule {slot}: play count must be between 0 and 1000000"
        )),
        TrackRule::LastPlayed { .. } => {
            Err(format!("rule {slot}: days must be between 1 and 36500"))
        }
        TrackRule::Year {
            value: 1..=9999, ..
        } => Ok(rule),
        TrackRule::Year { .. } => Err(format!("rule {slot}: year must be between 1 and 9999")),
        TrackRule::Rating { op, value } => match (op, value) {
            (RatingOperator::IsUnrated, None) => Ok(TrackRule::Rating { op, value: None }),
            (RatingOperator::IsUnrated, Some(_)) => Err(format!(
                "rule {slot}: rating is_unrated must not include a value"
            )),
            (_, Some(stars @ 1..=5)) => Ok(TrackRule::Rating {
                op,
                value: Some(stars),
            }),
            (_, Some(other)) => Err(format!(
                "rule {slot}: rating {other} out of range: want 1-5"
            )),
            (_, None) => Err(format!(
                "rule {slot}: rating rule requires a star value (1-5)"
            )),
        },
        TrackRule::Favorite { value } => Ok(TrackRule::Favorite { value }),
        TrackRule::Artist { op, artist_id } => {
            let artist_id = checked_text("artist_id", &artist_id, MAX_ARTIST_ID_BYTES, slot)?;
            Ok(TrackRule::Artist { op, artist_id })
        }
        TrackRule::Genre { op, value } => {
            let value = checked_text("genre", &value, MAX_GENRE_BYTES, slot)?;
            if fold_text(&value).is_empty() {
                return Err(format!("rule {slot}: genre must contain searchable text"));
            }
            Ok(TrackRule::Genre { op, value })
        }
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
        assert_eq!(a.canonical_hash().len(), 16);
        assert!(a.is_personal());

        let non_personal = TrackRuleGroup::parse_query(
            r#"{"match":"any","rules":[{"field":"artist","op":"is","artist_id":"a1"},{"field":"genre","op":"is","value":"Rock"}]}"#,
        )
        .expect("non-personal rule group");
        assert!(!non_personal.is_personal());
    }

    #[test]
    fn rejects_invalid_rule_groups() {
        assert!(TrackRuleGroup::parse_query("").is_err());
        assert!(TrackRuleGroup::parse_query(r#"{"match":"all","rules":[]}"#).is_err());
        assert!(
            TrackRuleGroup::parse_query(
                r#"{"match":"all","rules":[{"field":"rating","op":"is_unrated","value":3}]}"#
            )
            .is_err()
        );
        assert!(
            TrackRuleGroup::parse_query(
                r#"{"match":"all","rules":[{"field":"rating","op":"is","value":6}]}"#
            )
            .is_err()
        );
        assert!(
            TrackRuleGroup::parse_query(
                r#"{"match":"all","rules":[{"field":"rating","op":"at_least"}]}"#
            )
            .is_err()
        );
        assert!(
            TrackRuleGroup::parse_query(
                r#"{"match":"all","rules":[{"field":"genre","op":"is","value":"   "}]}"#
            )
            .is_err()
        );
        assert!(
            TrackRuleGroup::parse_query(
                r#"{"match":"all","rules":[{"field":"artist","op":"is","artist_id":"a\n1"}]}"#
            )
            .is_err()
        );
        assert!(
            TrackRuleGroup::parse_query(
                r#"{"match":"all","unknown":1,"rules":[{"field":"favorite","value":true}]}"#
            )
            .is_err()
        );
        let nine = vec![r#"{"field":"favorite","value":true}"#; 9].join(",");
        assert!(
            TrackRuleGroup::parse_query(&format!(r#"{{"match":"all","rules":[{nine}]}}"#)).is_err()
        );
        let oversized = format!(
            r#"{{"match":"all","rules":[{{"field":"genre","op":"is","value":"{}"}}]}}"#,
            "a".repeat(MAX_RULE_GROUP_QUERY_BYTES)
        );
        assert!(TrackRuleGroup::parse_query(&oversized).is_err());
    }
}
