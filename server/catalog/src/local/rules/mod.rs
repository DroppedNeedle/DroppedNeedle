//! Smart library filter rules: wire schema, validation, canonical hashing,
//! static SQL families, and planner evaluation.
//!
//! Track rules cover `rating`, `favorite`, `artist`, `genre`, `year`,
//! `play_count`, and `last_played`; album rules cover `rating`, `favorite`,
//! `artist`, `genre`, and `year`; artist rules cover `rating` and `favorite`.
//! All types use strict `snake_case` JSON, closed `ToSchema` enums, and static
//! `sql!` families.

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

/// Maximum play count accepted in track play count rules.
pub const MAX_PLAY_COUNT: u32 = 1_000_000;

/// Minimum lookback window in days accepted in `last_played` rules.
pub const MIN_RECENCY_DAYS: u32 = 1;

/// Maximum lookback window in days accepted in `last_played` rules.
pub const MAX_RECENCY_DAYS: u32 = 36_500;

/// Milliseconds in one 24-hour day for `last_played` recency cutoffs.
pub const MS_PER_DAY: i64 = 86_400_000;

/// Maximum age of a cursor's pinned snapshot clock before callers must restart from page 1.
pub const MAX_CURSOR_CLOCK_AGE_MS: i64 = 86_400_000;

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

/// Comparison operator for numeric range rules (such as year or play count).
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

/// Comparison operator for a caller's last-played recency rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecencyOperator {
    /// Played within the last `days` days (`played_at >= now_ms - days * 86_400_000`).
    InLast,
    /// Not played within the last `days` days. Includes never-played tracks.
    NotInLast,
    /// Never played by the caller (`days` must be absent).
    Never,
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
    /// Filter by the caller's recorded play count (`library_play_history`).
    PlayCount {
        op: NumberRangeOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 1_000_000)]
        value: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 1_000_000)]
        min: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 1_000_000)]
        max: Option<u32>,
    },
    /// Filter by when the caller last played the track (`library_play_history`).
    LastPlayed {
        op: RecencyOperator,
        /// Required (`1..=36500`) for `in_last` and `not_in_last`; forbidden for `never`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 1, maximum = 36_500)]
        days: Option<u32>,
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

impl TrackRuleGroup {
    /// The group that keeps every track: a list with no rules.
    pub(crate) const NONE: Self = Self {
        mode: RuleMatch::All,
        rules: Vec::new(),
    };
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

impl AlbumRuleGroup {
    /// The group that keeps every album: a list with no rules.
    pub(crate) const NONE: Self = Self {
        mode: RuleMatch::All,
        rules: Vec::new(),
    };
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

impl ArtistRuleGroup {
    /// The group that keeps every artist: a list with no rules.
    pub(crate) const NONE: Self = Self {
        mode: RuleMatch::All,
        rules: Vec::new(),
    };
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

    /// True when any rule depends on caller-private data (ratings, favourites,
    /// play counts, or listening recency).
    pub fn is_personal(&self) -> bool {
        self.rules.iter().any(|rule| {
            matches!(
                rule,
                TrackRule::Rating { .. }
                    | TrackRule::Favorite { .. }
                    | TrackRule::PlayCount { .. }
                    | TrackRule::LastPlayed { .. }
            )
        })
    }

    /// True when any rule depends on wall-clock time (`last_played` `in_last` or `not_in_last`).
    pub fn uses_clock(&self) -> bool {
        self.rules.iter().any(|rule| {
            matches!(
                rule,
                TrackRule::LastPlayed {
                    op: RecencyOperator::InLast | RecencyOperator::NotInLast,
                    ..
                }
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

        // ArtistRuleGroup rejects artist, genre, year, play_count, and last_played fields.
        for disallowed in [
            r#"{"match":"all","rules":[{"field":"artist","op":"is","artist_id":"a1"}]}"#,
            r#"{"match":"all","rules":[{"field":"genre","op":"is","value":"Rock"}]}"#,
            r#"{"match":"all","rules":[{"field":"year","op":"is","value":1997}]}"#,
            r#"{"match":"all","rules":[{"field":"play_count","op":"at_least","value":1}]}"#,
            r#"{"match":"all","rules":[{"field":"last_played","op":"never"}]}"#,
        ] {
            assert!(
                ArtistRuleGroup::parse_query(disallowed).is_err(),
                "artist must reject {disallowed}"
            );
        }

        // AlbumRuleGroup rejects track-only play_count and last_played fields.
        for track_only in [
            r#"{"match":"all","rules":[{"field":"play_count","op":"is","value":0}]}"#,
            r#"{"match":"all","rules":[{"field":"last_played","op":"in_last","days":30}]}"#,
        ] {
            assert!(
                AlbumRuleGroup::parse_query(track_only).is_err(),
                "album must reject {track_only}"
            );
        }
    }

    #[test]
    fn validates_listening_history_rules_and_clock_flags() {
        let plays = TrackRuleGroup::parse_query(
            r#"{"match":"all","rules":[{"field":"play_count","op":"is","value":0},{"field":"play_count","op":"at_least","value":1},{"field":"play_count","op":"at_most","value":0},{"field":"play_count","op":"between","min":0,"max":1000000}]}"#,
        )
        .expect("valid play_count rules");
        assert!(plays.is_personal());
        assert!(!plays.uses_clock());

        let never = TrackRuleGroup::parse_query(
            r#"{"match":"all","rules":[{"field":"last_played","op":"never"}]}"#,
        )
        .expect("valid last_played never");
        assert!(never.is_personal());
        assert!(!never.uses_clock());

        let in_last = TrackRuleGroup::parse_query(
            r#"{"match":"all","rules":[{"field":"last_played","op":"in_last","days":1}]}"#,
        )
        .expect("valid last_played in_last");
        assert!(in_last.is_personal());
        assert!(in_last.uses_clock());

        let not_in_last = TrackRuleGroup::parse_query(
            r#"{"match":"any","rules":[{"field":"last_played","op":"not_in_last","days":36500}]}"#,
        )
        .expect("valid last_played not_in_last");
        assert!(not_in_last.is_personal());
        assert!(not_in_last.uses_clock());

        for bad in [
            r#"{"match":"all","rules":[{"field":"play_count","op":"at_least","value":0}]}"#,
            r#"{"match":"all","rules":[{"field":"play_count","op":"is","value":1000001}]}"#,
            r#"{"match":"all","rules":[{"field":"play_count","op":"at_most"}]}"#,
            r#"{"match":"all","rules":[{"field":"play_count","op":"is","value":1,"min":0}]}"#,
            r#"{"match":"all","rules":[{"field":"play_count","op":"between","min":5,"max":4}]}"#,
            r#"{"match":"all","rules":[{"field":"play_count","op":"between","min":0}]}"#,
            r#"{"match":"all","rules":[{"field":"play_count","op":"between","value":1,"min":0,"max":5}]}"#,
            r#"{"match":"all","rules":[{"field":"play_count","op":"between","min":0,"max":1000001}]}"#,
            r#"{"match":"all","rules":[{"field":"last_played","op":"never","days":7}]}"#,
            r#"{"match":"all","rules":[{"field":"last_played","op":"in_last"}]}"#,
            r#"{"match":"all","rules":[{"field":"last_played","op":"in_last","days":0}]}"#,
            r#"{"match":"all","rules":[{"field":"last_played","op":"not_in_last","days":36501}]}"#,
        ] {
            assert!(TrackRuleGroup::parse_query(bad).is_err(), "reject: {bad}");
        }

        let now = 1_790_000_000_000;
        assert_eq!(validate_cursor_clock(now, now), Ok(now));
        assert_eq!(
            validate_cursor_clock(now - MAX_CURSOR_CLOCK_AGE_MS, now),
            Ok(now - MAX_CURSOR_CLOCK_AGE_MS)
        );
        assert!(validate_cursor_clock(now + 1, now).is_err());
        assert!(validate_cursor_clock(now - MAX_CURSOR_CLOCK_AGE_MS - 1, now).is_err());
    }
}
