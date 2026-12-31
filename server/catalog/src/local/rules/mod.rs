//! Smart library filter rules: wire schema, validation, canonical hashing,
//! static SQL families, and planner evaluation.
//!
//! Track rules cover `rating`, `favorite`, `artist`, `genre`, `year`,
//! `play_count`, `last_played`, `date_added`, `album_artist`, `duration`, and
//! `lossless`, in up to 16 leaves across two levels of nested `all`/`any`
//! groups. Album rules cover `rating`, `favorite`, `artist`, `genre`, and
//! `year`; artist rules cover `rating` and `favorite`. All types use strict
//! `snake_case` JSON, closed `ToSchema` enums, and static `sql!` families.
//! Personal track sorts join `library_play_history` bounded by the pinned
//! snapshot clock; the rating sort reads `catalog_user_ratings` directly,
//! including shared-recording ratings, and is not snapshot-pinned.

pub(crate) mod albums;
pub(crate) mod artists;
mod binds;
pub(crate) mod eval;
pub(crate) mod list;
pub(crate) mod plan;
pub(crate) mod sql;
pub(crate) mod summary;
mod validate;

pub(crate) use validate::{validate_cursor_clock, validate_track_rule};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use utoipa::ToSchema;

/// Maximum number of rules allowed in one album or artist filter group.
pub const MAX_RULES_PER_GROUP: usize = 8;

/// Maximum leaf rules in one track rule group, nested ones included.
pub const MAX_TRACK_RULES: usize = 16;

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

/// Longest track length accepted in duration rules, in seconds.
pub const MAX_DURATION_SECONDS: u32 = 86_400;

/// Minimum lookback window in days accepted in recency rules.
pub const MIN_RECENCY_DAYS: u32 = 1;

/// Maximum lookback window in days accepted in recency rules.
pub const MAX_RECENCY_DAYS: u32 = 36_500;

/// Milliseconds in one 24-hour day for recency cutoffs.
pub const MS_PER_DAY: i64 = 86_400_000;

/// Maximum age of a cursor's pinned snapshot clock before callers must restart from page 1.
pub const MAX_CURSOR_CLOCK_AGE_MS: i64 = 86_400_000;

/// Minimum optional track limit for a saved smart playlist.
pub const MIN_PLAYLIST_LIMIT: u32 = 1;

/// Maximum optional track limit for a saved smart playlist.
pub const MAX_PLAYLIST_LIMIT: u32 = 10_000;

/// Minimum/maximum user-entered dynamic range (DR) accepted in rules.
pub const MIN_DR_SCORE: i64 = 0;
pub const MAX_DR_SCORE: i64 = 60;

/// Schema-wide unbounded DR range covering the `0..=60` CHECK constraint in 0247.
pub(crate) const DR_UNBOUNDED_MIN: i64 = 0;
pub(crate) const DR_UNBOUNDED_MAX: i64 = 100;

/// Minimum/maximum user-entered loudness range (LRA, LU) accepted in rules.
pub const MIN_LRA_LU: i64 = 0;
pub const MAX_LRA_LU: i64 = 100;

/// Schema-wide unbounded LRA range matching DB CHECK constraints (`0..=100`).
pub(crate) const LRA_UNBOUNDED_MIN: i64 = 0;
pub(crate) const LRA_UNBOUNDED_MAX: i64 = 100;

/// Minimum/maximum user-entered true peak (dBTP) accepted in rules.
pub const MIN_TRUE_PEAK_DBTP: i64 = -60;
pub const MAX_TRUE_PEAK_DBTP: i64 = 12;

/// Schema-wide unbounded true peak range matching DB CHECK constraints (`-120..=24`).
pub(crate) const TRUE_PEAK_UNBOUNDED_MIN: i64 = -120;
pub(crate) const TRUE_PEAK_UNBOUNDED_MAX: i64 = 24;

/// Minimum/maximum user-entered peak-to-loudness ratio (PLR, dB) accepted in rules.
pub const MIN_PLR_DB: i64 = 0;
pub const MAX_PLR_DB: i64 = 60;

/// Schema-wide unbounded PLR range matching DB CHECK constraints (`-12..=100`).
pub(crate) const PLR_UNBOUNDED_MIN: i64 = -12;
pub(crate) const PLR_UNBOUNDED_MAX: i64 = 100;

/// Deterministic track order for a saved smart playlist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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
    /// One seeded shuffle per walk.
    Random,
    /// The listener's play count.
    PlayCount,
    /// The listener's star rating.
    Rating,
    /// When the listener last played the track.
    LastPlayed,
    /// Measured DR14 dynamic range score (unmeasured tracks sort last).
    DynamicRange,
}

impl SmartPlaylistSort {
    /// Every allowed value of `SmartPlaylistSort`.
    pub const ALL: [Self; 9] = [
        Self::Title,
        Self::DateAdded,
        Self::Artist,
        Self::Album,
        Self::Random,
        Self::PlayCount,
        Self::Rating,
        Self::LastPlayed,
        Self::DynamicRange,
    ];

    /// Stored SQLite spelling for `catalog_smart_playlists.sort`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::DateAdded => "date_added",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Random => "random",
            Self::PlayCount => "play_count",
            Self::Rating => "rating",
            Self::LastPlayed => "last_played",
            Self::DynamicRange => "dynamic_range",
        }
    }

    /// Decode a stored SQLite `sort` value.
    pub fn parse_db(raw: &str) -> Option<Self> {
        match raw {
            "title" => Some(Self::Title),
            "date_added" => Some(Self::DateAdded),
            "artist" => Some(Self::Artist),
            "album" => Some(Self::Album),
            "random" => Some(Self::Random),
            "play_count" => Some(Self::PlayCount),
            "rating" => Some(Self::Rating),
            "last_played" => Some(Self::LastPlayed),
            "dynamic_range" => Some(Self::DynamicRange),
            _ => None,
        }
    }

    /// Map to the track rule engine's order.
    pub(crate) const fn to_smart_sort(self) -> sql::SmartSort {
        match self {
            Self::Title => sql::SmartSort::Title,
            Self::DateAdded => sql::SmartSort::DateAdded,
            Self::Artist => sql::SmartSort::Artist,
            Self::Album => sql::SmartSort::Album,
            Self::Random => sql::SmartSort::Random,
            Self::PlayCount => sql::SmartSort::Plays,
            Self::Rating => sql::SmartSort::Rating,
            Self::LastPlayed => sql::SmartSort::LastPlayed,
            Self::DynamicRange => sql::SmartSort::DynamicRange,
        }
    }

    /// True when the order reads the listener's play history and pins its clock.
    pub const fn reads_plays(self) -> bool {
        matches!(self, Self::PlayCount | Self::LastPlayed)
    }

    /// Album-cover order for saved playlist summaries: the four index orders
    /// keep the saved direction; every other order uses title ascending.
    pub(crate) const fn cover_sort(self, descending: bool) -> (sql::CoverSort, bool) {
        match self {
            Self::Title => (sql::CoverSort::Title, descending),
            Self::DateAdded => (sql::CoverSort::DateAdded, descending),
            Self::Artist => (sql::CoverSort::Artist, descending),
            Self::Album => (sql::CoverSort::Album, descending),
            Self::Random
            | Self::PlayCount
            | Self::Rating
            | Self::LastPlayed
            | Self::DynamicRange => (sql::CoverSort::Title, false),
        }
    }

    /// The order a limited personal- or mastering-sort summary needs so its
    /// covers match the playlist's first tracks; every other summary uses the
    /// cover order.
    pub(crate) const fn summary_order(
        self,
        descending: bool,
        limited: bool,
    ) -> (sql::SummarySort, bool) {
        if limited {
            match self {
                Self::PlayCount => return (sql::SummarySort::Plays, descending),
                Self::Rating => return (sql::SummarySort::Rating, descending),
                Self::LastPlayed => return (sql::SummarySort::LastPlayed, descending),
                Self::DynamicRange => return (sql::SummarySort::DynamicRange, descending),
                _ => {}
            }
        }
        let (cover, desc) = self.cover_sort(descending);
        (cover.to_summary_sort(), desc)
    }
}

/// How rules in a group combine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatch {
    /// Every rule in the group must match.
    #[default]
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

/// Window operator for import-time rules over days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WindowOperator {
    /// Inside the last `days` days.
    InLast,
    /// Outside the last `days` days.
    NotInLast,
}

/// Comparison operator for track length rules (inclusive, in seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DurationOperator {
    /// At least `value` seconds.
    AtLeast,
    /// At most `value` seconds.
    AtMost,
    /// Between `min` and `max` seconds, both inclusive.
    Between,
}

/// Audio health classification for mastering smart playlist rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioHealthRuleValue {
    /// Lossless track with clean spectral verdict, unpadded bit depth, and non-failing FLAC MD5.
    VerifiedLossless,
    /// Any measured track with no failing MD5, transcode, upsample, or bit-depth padding flags.
    Clean,
    /// Track flagged as a suspect lossy transcode.
    SuspectTranscode,
    /// FLAC track that failed STREAMINFO MD5 verification.
    CorruptMd5,
    /// Lossless >=24-bit track whose PCM is effectively <=16-bit.
    PaddedBitDepth,
}

impl AudioHealthRuleValue {
    /// Canonical SQLite/JSON spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VerifiedLossless => "verified_lossless",
            Self::Clean => "clean",
            Self::SuspectTranscode => "suspect_transcode",
            Self::CorruptMd5 => "corrupt_md5",
            Self::PaddedBitDepth => "padded_bit_depth",
        }
    }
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
    /// Filter by whether a credited track artist is in the viewer's taste:
    /// the artists Discover counts as theirs and their close artists the
    /// library holds, read for whoever views the list.
    ArtistTaste { op: MembershipOperator },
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
    /// Filter by when the track was imported (`local_tracks.imported_at`).
    DateAdded {
        op: WindowOperator,
        #[schema(minimum = 1, maximum = 36_500)]
        days: u32,
    },
    /// Filter by album artist, primary or co-credited (resolved through merged/retired aliases on read).
    AlbumArtist {
        op: MembershipOperator,
        artist_id: String,
    },
    /// Filter by track length in seconds, bounds inclusive.
    Duration {
        op: DurationOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 86_400)]
        value: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 86_400)]
        min: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 86_400)]
        max: Option<u32>,
    },
    /// Filter by lossless codec (`LOSSLESS_FORMATS`, ALAC told apart from AAC).
    Lossless { value: bool },
    /// Filter by curated sound analysis tag (`library_track_sound_tags.tag_slug`).
    SoundTag {
        op: MembershipOperator,
        value: droppedneedle_library::sound::CuratedSoundTag,
    },
    /// Filter by measured DR14 dynamic range score (`library_loudness_measurements.dr_score`).
    DynamicRange {
        op: NumberRangeOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 60)]
        value: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 60)]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 60)]
        max: Option<i64>,
    },
    /// Filter by EBU R128 loudness range in LU (`library_loudness_measurements.lra_lu`).
    LoudnessRange {
        op: NumberRangeOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 100)]
        value: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 100)]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 100)]
        max: Option<i64>,
    },
    /// Filter by ITU-R BS.1770-4 true peak in dBTP (`library_loudness_measurements.true_peak_dbtp`).
    TruePeak {
        op: NumberRangeOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = -60, maximum = 12)]
        value: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = -60, maximum = 12)]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = -60, maximum = 12)]
        max: Option<i64>,
    },
    /// Filter by Peak-to-Loudness Ratio in dB (`library_loudness_measurements.plr_db`).
    Plr {
        op: NumberRangeOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 60)]
        value: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 60)]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(minimum = 0, maximum = 60)]
        max: Option<i64>,
    },
    /// Filter by forensic audio health status (`library_loudness_measurements`).
    AudioHealth { value: AudioHealthRuleValue },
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

/// A nested group of leaf rules inside a track rule group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackRuleSubgroup {
    /// Whether all or any of its rules must match (the opposite of the top group once saved).
    #[serde(rename = "match")]
    mode: RuleMatch,
    /// Leaf rules (two or more once saved; a one-rule group is unwrapped).
    rules: Vec<TrackRule>,
}

impl TrackRuleSubgroup {
    /// An unvalidated subgroup; call [`TrackRuleGroup::validate`] before use.
    pub fn new(mode: RuleMatch, rules: Vec<TrackRule>) -> Self {
        Self { mode, rules }
    }

    /// Whether all rules or any rule in this subgroup must match.
    pub fn mode(&self) -> RuleMatch {
        self.mode
    }

    /// Leaf rules in this subgroup.
    pub fn rules(&self) -> &[TrackRule] {
        &self.rules
    }
}

/// A validated compound filter over library tracks: leaf rules plus at most
/// one level of nested groups.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackRuleGroup {
    /// Whether all rules or any rule must match.
    #[serde(rename = "match")]
    mode: RuleMatch,
    /// Top-level leaf rules (0-16; may be empty when groups hold every rule).
    rules: Vec<TrackRule>,
    /// Nested groups; omitted when empty, so flat groups encode exactly as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<TrackRuleSubgroup>,
}

/// A validated compound filter over library albums.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AlbumRuleGroup {
    /// Whether all rules or any rule must match.
    #[serde(rename = "match")]
    pub mode: RuleMatch,
    /// Between 1 and 8 rules.
    pub rules: Vec<AlbumRule>,
}

/// A validated compound filter over library artists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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

    /// A flat group with no nested subgroups.
    pub fn flat(mode: RuleMatch, rules: Vec<TrackRule>) -> Self {
        Self {
            mode,
            rules,
            groups: Vec::new(),
        }
    }

    /// An unvalidated group with nested subgroups.
    pub fn from_parts(
        mode: RuleMatch,
        rules: Vec<TrackRule>,
        groups: Vec<TrackRuleSubgroup>,
    ) -> Self {
        Self {
            mode,
            rules,
            groups,
        }
    }

    /// Whether all rules or any rule must match at the top level.
    pub fn mode(&self) -> RuleMatch {
        self.mode
    }

    /// Top-level leaf rules.
    pub fn rules(&self) -> &[TrackRule] {
        &self.rules
    }

    /// Nested subgroups.
    pub fn groups(&self) -> &[TrackRuleSubgroup] {
        &self.groups
    }

    /// True when the group holds no rules at all (the library "no rules" value).
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.groups.is_empty()
    }

    /// The group's single leaf, when it holds exactly one rule and no subgroups.
    pub fn single_leaf(&self) -> Option<&TrackRule> {
        if self.groups.is_empty() && self.rules.len() == 1 {
            self.rules.first()
        } else {
            None
        }
    }

    /// Every leaf rule: top rules, then nested groups in order.
    pub fn leaves(&self) -> impl Iterator<Item = &TrackRule> {
        self.rules
            .iter()
            .chain(self.groups.iter().flat_map(|group| group.rules.iter()))
    }

    /// Every leaf rule, mutably.
    pub fn leaves_mut(&mut self) -> impl Iterator<Item = &mut TrackRule> {
        self.rules.iter_mut().chain(
            self.groups
                .iter_mut()
                .flat_map(|group| group.rules.iter_mut()),
        )
    }

    /// True when any rule depends on caller-private data (ratings, favourites,
    /// play counts, or listening recency).
    pub fn is_personal(&self) -> bool {
        self.leaves().any(|rule| {
            matches!(
                rule,
                TrackRule::Rating { .. }
                    | TrackRule::Favorite { .. }
                    | TrackRule::PlayCount { .. }
                    | TrackRule::LastPlayed { .. }
            )
        })
    }

    /// True when any rule depends on wall-clock time (`last_played` or
    /// `date_added` in/not-in-last windows).
    pub fn uses_clock(&self) -> bool {
        self.leaves().any(|rule| {
            matches!(
                rule,
                TrackRule::LastPlayed {
                    op: RecencyOperator::InLast | RecencyOperator::NotInLast,
                    ..
                } | TrackRule::DateAdded { .. }
            )
        })
    }

    /// True when any rule reads the viewer's taste (`artist_taste`).
    pub fn uses_taste(&self) -> bool {
        self.leaves()
            .any(|rule| matches!(rule, TrackRule::ArtistTaste { .. }))
    }

    /// True when any rule reads sound analysis tags (`sound_tag`).
    pub fn uses_sound(&self) -> bool {
        self.leaves()
            .any(|rule| matches!(rule, TrackRule::SoundTag { .. }))
    }

    /// Artist identifiers referenced by artist and album-artist rules in this group.
    pub fn artist_ids(&self) -> impl Iterator<Item = &str> {
        self.leaves().filter_map(|rule| match rule {
            TrackRule::Artist { artist_id, .. } | TrackRule::AlbumArtist { artist_id, .. } => {
                Some(artist_id.as_str())
            }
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
        validate::check_rule_count(self.rules.len(), MAX_RULES_PER_GROUP)?;
        let mut normalized = Vec::with_capacity(self.rules.len());
        for (index, rule) in self.rules.into_iter().enumerate() {
            normalized.push(validate::validate_album_rule(rule, index)?);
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
        validate::check_rule_count(self.rules.len(), MAX_RULES_PER_GROUP)?;
        let mut normalized = Vec::with_capacity(self.rules.len());
        for (index, rule) in self.rules.into_iter().enumerate() {
            normalized.push(validate::validate_artist_rule(rule, index)?);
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

impl TrackRuleGroup {
    /// Validate bounds, normalize nested groups, and merge same-mode groups.
    pub fn validate(self) -> Result<Self, String> {
        validate::validate_track_group(self)
    }
}
