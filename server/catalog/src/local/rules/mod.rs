//! Smart library filter rules: wire schema, validation, canonical hashing,
//! static SQL families, and planner evaluation.
//!
//! Track and album rules cover `rating`, `favorite`, `artist`, `genre`, and
//! `year`; artist rules cover `rating` and `favorite`. All types use strict
//! `snake_case` JSON, closed `ToSchema` enums, and static `sql!` families.

pub(crate) mod albums;
pub(crate) mod artists;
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

/// Minimum user-entered year accepted in track and album year rules.
pub const MIN_YEAR: i64 = 1800;

/// Maximum user-entered year accepted in track and album year rules.
pub const MAX_YEAR: i64 = 2100;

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

/// Comparison operator for numeric range rules (such as track or release year).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NumberRangeOperator {
    /// Equal to `value`.
    Is,
    /// Greater than or equal to `value`.
    AtLeast,
    /// Less than or equal to `value`.
    AtMost,
    /// Inclusive range between `min` and `max`.
    Between,
}

/// One smart filter rule evaluated against a library track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "field", rename_all = "snake_case", deny_unknown_fields)]
pub enum TrackRule {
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
    /// Filter by track year tag (`local_tracks.year`).
    Year {
        op: NumberRangeOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1800, maximum = 2100)]
        value: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1800, maximum = 2100)]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1800, maximum = 2100)]
        max: Option<i64>,
    },
}

/// One smart filter rule evaluated against a library album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "field", rename_all = "snake_case", deny_unknown_fields)]
pub enum AlbumRule {
    /// Filter by the caller's star rating on the album.
    Rating {
        op: RatingOperator,
        /// Required (`1..=5`) for `is`, `at_least`, `at_most`; forbidden for `is_unrated`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1, maximum = 5)]
        value: Option<u8>,
    },
    /// Filter by whether the caller has favourited the album.
    Favorite { value: bool },
    /// Filter by album artist (primary or co-credited, resolved through merged/retired aliases on read).
    Artist {
        op: MembershipOperator,
        artist_id: String,
    },
    /// Filter by album genre tag (`local_track_genres.folded_name` on any indexed track).
    Genre {
        op: MembershipOperator,
        value: String,
    },
    /// Filter by album release year (`local_albums.release_sort_date`).
    Year {
        op: NumberRangeOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1800, maximum = 2100)]
        value: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1800, maximum = 2100)]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1800, maximum = 2100)]
        max: Option<i64>,
    },
}

/// One smart filter rule evaluated against a library artist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "field", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtistRule {
    /// Filter by the caller's star rating on the artist.
    Rating {
        op: RatingOperator,
        /// Required (`1..=5`) for `is`, `at_least`, `at_most`; forbidden for `is_unrated`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1, maximum = 5)]
        value: Option<u8>,
    },
    /// Filter by whether the caller has favourited the artist.
    Favorite { value: bool },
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

/// A validated compound filter over library albums.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AlbumRuleGroup {
    /// Whether all rules or any rule must match.
    #[serde(rename = "match")]
    pub mode: RuleMatch,
    /// Between 1 and 8 rules.
    pub rules: Vec<AlbumRule>,
}

/// A validated compound filter over library artists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtistRuleGroup {
    /// Whether all rules or any rule must match.
    #[serde(rename = "match")]
    pub mode: RuleMatch,
    /// Between 1 and 8 rules.
    pub rules: Vec<ArtistRule>,
}

fn check_rule_group_query_len(raw: &str) -> Result<(), String> {
    if raw.len() > MAX_RULE_GROUP_QUERY_BYTES {
        return Err(format!(
            "rule_group exceeds {MAX_RULE_GROUP_QUERY_BYTES} bytes"
        ));
    }
    Ok(())
}

fn check_rule_count(len: usize) -> Result<(), String> {
    if len == 0 {
        return Err("rule_group must include at least 1 rule".to_owned());
    }
    if len > MAX_RULES_PER_GROUP {
        return Err(format!(
            "rule_group accepts at most {MAX_RULES_PER_GROUP} rules"
        ));
    }
    Ok(())
}

fn canonical_hash_of(json: &str) -> String {
    let digest = Sha256::digest(json.as_bytes());
    hex::encode(&digest[..8])
}

impl TrackRuleGroup {
    /// Parse and validate a `rule_group` JSON query parameter.
    pub fn parse_query(raw: &str) -> Result<Self, String> {
        check_rule_group_query_len(raw)?;
        let parsed: Self = serde_json::from_str(raw)
            .map_err(|error| format!("invalid rule_group JSON: {error}"))?;
        parsed.validate()
    }

    /// Validate bounds and normalize text values in place.
    pub fn validate(self) -> Result<Self, String> {
        check_rule_count(self.rules.len())?;
        let mut normalized = Vec::with_capacity(self.rules.len());
        for (index, rule) in self.rules.into_iter().enumerate() {
            normalized.push(validate_track_rule(rule, index)?);
        }
        Ok(Self {
            mode: self.mode,
            rules: normalized,
        })
    }

    /// True when any rule depends on caller-private data (ratings or favourites).
    pub fn is_personal(&self) -> bool {
        self.rules
            .iter()
            .any(|rule| matches!(rule, TrackRule::Rating { .. } | TrackRule::Favorite { .. }))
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
        canonical_hash_of(&self.canonical_json())
    }
}

impl AlbumRuleGroup {
    /// Parse and validate a `rule_group` JSON query parameter.
    pub fn parse_query(raw: &str) -> Result<Self, String> {
        check_rule_group_query_len(raw)?;
        let parsed: Self = serde_json::from_str(raw)
            .map_err(|error| format!("invalid rule_group JSON: {error}"))?;
        parsed.validate()
    }

    /// Validate bounds and normalize text values in place.
    pub fn validate(self) -> Result<Self, String> {
        check_rule_count(self.rules.len())?;
        let mut normalized = Vec::with_capacity(self.rules.len());
        for (index, rule) in self.rules.into_iter().enumerate() {
            normalized.push(validate_album_rule(rule, index)?);
        }
        Ok(Self {
            mode: self.mode,
            rules: normalized,
        })
    }

    /// True when any rule depends on caller-private data (ratings or favourites).
    pub fn is_personal(&self) -> bool {
        self.rules
            .iter()
            .any(|rule| matches!(rule, AlbumRule::Rating { .. } | AlbumRule::Favorite { .. }))
    }

    /// Artist identifiers referenced by artist rules in this group.
    pub fn artist_ids(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().filter_map(|rule| match rule {
            AlbumRule::Artist { artist_id, .. } => Some(artist_id.as_str()),
            _ => None,
        })
    }

    /// Deterministic JSON encoding of this validated rule group.
    pub fn canonical_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// 16-hex-character SHA-256 fingerprint for cursor order binding.
    pub fn canonical_hash(&self) -> String {
        canonical_hash_of(&self.canonical_json())
    }
}

impl ArtistRuleGroup {
    /// Parse and validate a `rule_group` JSON query parameter.
    pub fn parse_query(raw: &str) -> Result<Self, String> {
        check_rule_group_query_len(raw)?;
        let parsed: Self = serde_json::from_str(raw)
            .map_err(|error| format!("invalid rule_group JSON: {error}"))?;
        parsed.validate()
    }

    /// Validate bounds in place.
    pub fn validate(self) -> Result<Self, String> {
        check_rule_count(self.rules.len())?;
        let mut normalized = Vec::with_capacity(self.rules.len());
        for (index, rule) in self.rules.into_iter().enumerate() {
            normalized.push(validate_artist_rule(rule, index)?);
        }
        Ok(Self {
            mode: self.mode,
            rules: normalized,
        })
    }

    /// True when any rule depends on caller-private data (ratings or favourites).
    pub fn is_personal(&self) -> bool {
        self.rules.iter().any(|rule| {
            matches!(
                rule,
                ArtistRule::Rating { .. } | ArtistRule::Favorite { .. }
            )
        })
    }

    /// Deterministic JSON encoding of this validated rule group.
    pub fn canonical_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// 16-hex-character SHA-256 fingerprint for cursor order binding.
    pub fn canonical_hash(&self) -> String {
        canonical_hash_of(&self.canonical_json())
    }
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

fn validate_year(
    op: NumberRangeOperator,
    value: Option<i64>,
    min: Option<i64>,
    max: Option<i64>,
    slot: usize,
) -> Result<YearBounds, String> {
    match op {
        NumberRangeOperator::Is | NumberRangeOperator::AtLeast | NumberRangeOperator::AtMost => {
            if min.is_some() || max.is_some() {
                return Err(format!(
                    "rule {slot}: year rule with single value must not include min or max"
                ));
            }
            match value {
                Some(year) if (MIN_YEAR..=MAX_YEAR).contains(&year) => Ok(YearBounds {
                    value: Some(year),
                    min: None,
                    max: None,
                }),
                Some(other) => Err(format!(
                    "rule {slot}: year {other} out of range: want {MIN_YEAR}-{MAX_YEAR}"
                )),
                None => Err(format!(
                    "rule {slot}: year rule requires a year ({MIN_YEAR}-{MAX_YEAR})"
                )),
            }
        }
        NumberRangeOperator::Between => {
            if value.is_some() {
                return Err(format!("rule {slot}: year between must not include value"));
            }
            let (Some(lo), Some(hi)) = (min, max) else {
                return Err(format!(
                    "rule {slot}: year between requires both min and max ({MIN_YEAR}-{MAX_YEAR})"
                ));
            };
            if !(MIN_YEAR..=MAX_YEAR).contains(&lo) {
                return Err(format!(
                    "rule {slot}: year min {lo} out of range: want {MIN_YEAR}-{MAX_YEAR}"
                ));
            }
            if !(MIN_YEAR..=MAX_YEAR).contains(&hi) {
                return Err(format!(
                    "rule {slot}: year max {hi} out of range: want {MIN_YEAR}-{MAX_YEAR}"
                ));
            }
            if lo > hi {
                return Err(format!(
                    "rule {slot}: year min ({lo}) must be less than or equal to max ({hi})"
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

fn validate_genre(raw: &str, slot: usize) -> Result<String, String> {
    let value = checked_text("genre", raw, MAX_GENRE_BYTES, slot)?;
    if fold_text(&value).is_empty() {
        return Err(format!("rule {slot}: genre must contain searchable text"));
    }
    Ok(value)
}

fn validate_track_rule(rule: TrackRule, index: usize) -> Result<TrackRule, String> {
    let slot = index + 1;
    match rule {
        TrackRule::Rating { op, value } => Ok(TrackRule::Rating {
            op,
            value: validate_rating(op, value, slot)?,
        }),
        TrackRule::Favorite { value } => Ok(TrackRule::Favorite { value }),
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
    }
}

fn validate_album_rule(rule: AlbumRule, index: usize) -> Result<AlbumRule, String> {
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

fn validate_artist_rule(rule: ArtistRule, index: usize) -> Result<ArtistRule, String> {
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
        let nine = [r#"{"field":"favorite","value":true}"#; 9].join(",");
        assert!(
            TrackRuleGroup::parse_query(&format!(r#"{{"match":"all","rules":[{nine}]}}"#)).is_err()
        );
        let oversized = format!(
            r#"{{"match":"all","rules":[{{"field":"genre","op":"is","value":"{}"}}]}}"#,
            "a".repeat(MAX_RULE_GROUP_QUERY_BYTES)
        );
        assert!(TrackRuleGroup::parse_query(&oversized).is_err());
    }

    #[test]
    fn validates_track_album_and_artist_year_and_entity_scopes() {
        let track_year = TrackRuleGroup::parse_query(
            r#"{"match":"all","rules":[{"field":"year","op":"between","min":1990,"max":1999}]}"#,
        )
        .expect("valid track year range");
        assert!(!track_year.is_personal());

        let album_group = AlbumRuleGroup::parse_query(
            r#"{"match":"all","rules":[{"field":"year","op":"at_least","value":1800},{"field":"year","op":"at_most","value":2100},{"field":"genre","op":"is_not","value":" Holiday "},{"field":"artist","op":"is","artist_id":" a1 "}]}"#,
        )
        .expect("valid album rule group");
        assert!(!album_group.is_personal());
        assert_eq!(album_group.artist_ids().collect::<Vec<_>>(), vec!["a1"]);
        assert_eq!(album_group.canonical_hash().len(), 16);

        let personal_album = AlbumRuleGroup::parse_query(
            r#"{"match":"any","rules":[{"field":"rating","op":"is_unrated"},{"field":"favorite","value":true}]}"#,
        )
        .expect("valid personal album rule group");
        assert!(personal_album.is_personal());

        let artist_group = ArtistRuleGroup::parse_query(
            r#"{"match":"all","rules":[{"field":"rating","op":"at_least","value":4},{"field":"favorite","value":false}]}"#,
        )
        .expect("valid artist rule group");
        assert!(artist_group.is_personal());
        assert_eq!(artist_group.canonical_hash().len(), 16);

        // Invalid year combinations rejected on both TrackRuleGroup and AlbumRuleGroup.
        for bad in [
            r#"{"match":"all","rules":[{"field":"year","op":"is","value":1799}]}"#,
            r#"{"match":"all","rules":[{"field":"year","op":"at_least","value":2101}]}"#,
            r#"{"match":"all","rules":[{"field":"year","op":"at_most"}]}"#,
            r#"{"match":"all","rules":[{"field":"year","op":"is","value":1997,"min":1990}]}"#,
            r#"{"match":"all","rules":[{"field":"year","op":"between","min":2000,"max":1999}]}"#,
            r#"{"match":"all","rules":[{"field":"year","op":"between","min":1990}]}"#,
            r#"{"match":"all","rules":[{"field":"year","op":"between","value":1995,"min":1990,"max":1999}]}"#,
        ] {
            assert!(TrackRuleGroup::parse_query(bad).is_err(), "track: {bad}");
            assert!(AlbumRuleGroup::parse_query(bad).is_err(), "album: {bad}");
        }

        // ArtistRuleGroup rejects artist, genre, and year fields.
        for disallowed in [
            r#"{"match":"all","rules":[{"field":"artist","op":"is","artist_id":"a1"}]}"#,
            r#"{"match":"all","rules":[{"field":"genre","op":"is","value":"Rock"}]}"#,
            r#"{"match":"all","rules":[{"field":"year","op":"is","value":1997}]}"#,
        ] {
            assert!(
                ArtistRuleGroup::parse_query(disallowed).is_err(),
                "artist must reject {disallowed}"
            );
        }
    }
}
