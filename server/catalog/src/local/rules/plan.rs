//! Cost-capped planner for smart track filter rules.
//!
//! Resolves retired/alias artist ids in one batched query, probes positive rule
//! arms with covering-index `LIMIT 5001` queries, and picks `Empty`, `Seeded`,
//! or `Catalog` so broad rules stay bounded by the sort-index walk. Nested
//! track groups are compiled into CNF or DNF clauses: every top leaf is a
//! one-rule clause and every subgroup is a multi-rule clause.

use std::collections::HashMap;

use droppedneedle_kernel::db::fold_text;
use rusqlite::Connection;
use rusqlite::types::Value;
use serde::Serialize;

use super::sql::{self, CURRENT_ARTISTS, ResolvedArtist, TrackMatch, TrackSeedProbe};
use super::{
    AudioHealthRuleValue, DR_UNBOUNDED_MAX, DR_UNBOUNDED_MIN, LRA_UNBOUNDED_MAX, LRA_UNBOUNDED_MIN,
    MS_PER_DAY, MembershipOperator, NumberRangeOperator, PLR_UNBOUNDED_MAX, PLR_UNBOUNDED_MIN,
    RatingOperator, RecencyOperator, RuleMatch, TRUE_PEAK_UNBOUNDED_MAX, TRUE_PEAK_UNBOUNDED_MIN,
    TrackRule, TrackRuleGroup, WindowOperator,
};
use crate::local::store::{rows, scalar, unsigned};

/// Maximum seed cardinality allowed for `Seeded` queries before falling back
/// to a `Catalog` sort-index walk.
pub const SEED_CAP: u64 = 5_000;

/// Stop probing additional positive arms once a very selective seed is found.
pub const EARLY_STOP_SEED: u64 = 64;

/// Unbounded lower year bound for `at_most` track year rules (includes archival tracks < 1800).
const TRACK_YEAR_UNBOUNDED_MIN: i64 = 1;

/// Unbounded upper year bound for `at_least` track year rules (includes tracks > 2100).
const TRACK_YEAR_UNBOUNDED_MAX: i64 = 9999;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SeedArm {
    Favorite,
    Rating {
        low: u8,
        high: u8,
    },
    Artist(String),
    /// Any of these artists: the viewer's taste, resolved once per plan.
    Artists(Vec<String>),
    Genre(String),
    Year {
        low: i64,
        high: i64,
    },
    PlayCount {
        low: i64,
        high: i64,
    },
    RecentPlay {
        cutoff_ms: i64,
    },
    Added {
        cutoff_ms: i64,
    },
    AlbumArtist(String),
    SoundTag {
        version: i64,
        slug: String,
    },
    DynamicRange {
        low_x10: i64,
        high_x10: i64,
    },
    LoudnessRange {
        low_x10: i64,
        high_x10: i64,
    },
    TruePeak {
        low_x10: i64,
        high_x10: i64,
    },
    Plr {
        low_x10: i64,
        high_x10: i64,
    },
    CorruptMd5,
    SuspectTranscode,
    PaddedBitDepth,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedBinds {
    pub fav: bool,
    pub ratings: Vec<RatingRangeJson>,
    pub artists: Vec<String>,
    pub genres: Vec<String>,
    pub years: Vec<RangeJson>,
    pub plays: Vec<RangeJson>,
    pub recent: Vec<i64>,
    pub added: Vec<i64>,
    pub album_artists: Vec<String>,
    pub sound_tags: Vec<SoundTagJson>,
    pub dr: Vec<RangeJson>,
    pub lra: Vec<RangeJson>,
    pub true_peak: Vec<RangeJson>,
    pub plr: Vec<RangeJson>,
    pub corrupt_md5: bool,
    pub suspect_transcode: bool,
    pub padded_bit_depth: bool,
}

impl SeedBinds {
    pub fn from_arm(arm: SeedArm) -> Self {
        let mut out = Self::default();
        out.push(arm);
        out
    }

    fn push(&mut self, arm: SeedArm) {
        match arm {
            SeedArm::Favorite => self.fav = true,
            SeedArm::Rating { low, high } => {
                let item = RatingRangeJson { n1: low, n2: high };
                if !self.ratings.contains(&item) {
                    self.ratings.push(item);
                }
            }
            SeedArm::Artist(id) => {
                if !self.artists.contains(&id) {
                    self.artists.push(id);
                }
            }
            SeedArm::Artists(ids) => {
                for id in ids {
                    if !self.artists.contains(&id) {
                        self.artists.push(id);
                    }
                }
            }
            SeedArm::Genre(folded) => {
                if !self.genres.contains(&folded) {
                    self.genres.push(folded);
                }
            }
            SeedArm::Year { low, high } => {
                let item = RangeJson { n1: low, n2: high };
                if !self.years.contains(&item) {
                    self.years.push(item);
                }
            }
            SeedArm::PlayCount { low, high } => {
                let item = RangeJson { n1: low, n2: high };
                if !self.plays.contains(&item) {
                    self.plays.push(item);
                }
            }
            SeedArm::RecentPlay { cutoff_ms } => {
                if !self.recent.contains(&cutoff_ms) {
                    self.recent.push(cutoff_ms);
                }
            }
            SeedArm::Added { cutoff_ms } => {
                if !self.added.contains(&cutoff_ms) {
                    self.added.push(cutoff_ms);
                }
            }
            SeedArm::AlbumArtist(id) => {
                if !self.album_artists.contains(&id) {
                    self.album_artists.push(id);
                }
            }
            SeedArm::SoundTag { version, slug } => {
                let item = SoundTagJson {
                    n1: version,
                    s: slug,
                };
                if !self.sound_tags.contains(&item) {
                    self.sound_tags.push(item);
                }
            }
            SeedArm::DynamicRange { low_x10, high_x10 } => {
                let item = RangeJson {
                    n1: low_x10,
                    n2: high_x10,
                };
                if !self.dr.contains(&item) {
                    self.dr.push(item);
                }
            }
            SeedArm::LoudnessRange { low_x10, high_x10 } => {
                let item = RangeJson {
                    n1: low_x10,
                    n2: high_x10,
                };
                if !self.lra.contains(&item) {
                    self.lra.push(item);
                }
            }
            SeedArm::TruePeak { low_x10, high_x10 } => {
                let item = RangeJson {
                    n1: low_x10,
                    n2: high_x10,
                };
                if !self.true_peak.contains(&item) {
                    self.true_peak.push(item);
                }
            }
            SeedArm::Plr { low_x10, high_x10 } => {
                let item = RangeJson {
                    n1: low_x10,
                    n2: high_x10,
                };
                if !self.plr.contains(&item) {
                    self.plr.push(item);
                }
            }
            SeedArm::CorruptMd5 => self.corrupt_md5 = true,
            SeedArm::SuspectTranscode => self.suspect_transcode = true,
            SeedArm::PaddedBitDepth => self.padded_bit_depth = true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SoundTagJson {
    pub n1: i64,
    pub s: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RatingRangeJson {
    pub n1: u8,
    pub n2: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RangeJson {
    n1: i64,
    n2: i64,
}

#[derive(Debug, Clone, Serialize)]
struct ResidualRuleJson {
    g: u32,
    k: &'static str,
    op: &'static str,
    n1: i64,
    n2: i64,
    s: String,
}

impl ResidualRuleJson {
    fn new(g: u32, k: &'static str, op: &'static str, n1: i64, n2: i64, s: String) -> Self {
        Self {
            g,
            k,
            op,
            n1,
            n2,
            s,
        }
    }
}

fn lossless_codec_list() -> String {
    format!(",{},", crate::local::services::LOSSLESS_FORMATS.join(","))
}

#[derive(Debug, Clone)]
enum CompiledRule {
    RatingRange(u8, u8),
    RatingUnrated,
    Favorite(bool),
    Artist(bool, String),
    /// A credited artist is (or is not) among these.
    ArtistIn(bool, Vec<String>),
    AlbumArtist(bool, String),
    Genre(bool, String),
    Year(i64, i64),
    PlayCount(i64, i64),
    LastPlayedInLast(i64),
    LastPlayedNotInLast(i64),
    LastPlayedNever,
    DateAddedInLast(i64),
    DateAddedNotInLast(i64),
    Duration(i64, i64),
    Lossless(bool),
    SoundTag(bool, String, i64),
    DynamicRange(i64, i64),
    LoudnessRange(i64, i64),
    TruePeak(i64, i64),
    Plr(i64, i64),
    AudioHealth(AudioHealthRuleValue),
}

impl CompiledRule {
    fn positive_arm(&self) -> Option<SeedArm> {
        match self {
            Self::Favorite(true) => Some(SeedArm::Favorite),
            Self::RatingRange(low, high) => Some(SeedArm::Rating {
                low: *low,
                high: *high,
            }),
            Self::Artist(true, id) => Some(SeedArm::Artist(id.clone())),
            Self::ArtistIn(true, ids) => Some(SeedArm::Artists(ids.clone())),
            Self::AlbumArtist(true, id) => Some(SeedArm::AlbumArtist(id.clone())),
            Self::Genre(true, folded) => Some(SeedArm::Genre(folded.clone())),
            Self::Year(low, high) => Some(SeedArm::Year {
                low: *low,
                high: *high,
            }),
            Self::PlayCount(low, high) if *low >= 1 => Some(SeedArm::PlayCount {
                low: *low,
                high: *high,
            }),
            Self::LastPlayedInLast(cutoff_ms) => Some(SeedArm::RecentPlay {
                cutoff_ms: *cutoff_ms,
            }),
            Self::DateAddedInLast(cutoff_ms) => Some(SeedArm::Added {
                cutoff_ms: *cutoff_ms,
            }),
            Self::SoundTag(true, slug, ver) => Some(SeedArm::SoundTag {
                version: *ver,
                slug: slug.clone(),
            }),
            // When sound analysis is off or no version is serving (`ver == 0`),
            // both `is` and `is_not` match zero tracks; probing version 0 returns 0.
            Self::SoundTag(false, slug, 0) => Some(SeedArm::SoundTag {
                version: 0,
                slug: slug.clone(),
            }),
            Self::DynamicRange(low_x10, high_x10) => Some(SeedArm::DynamicRange {
                low_x10: *low_x10,
                high_x10: *high_x10,
            }),
            Self::LoudnessRange(low_x10, high_x10) => Some(SeedArm::LoudnessRange {
                low_x10: *low_x10,
                high_x10: *high_x10,
            }),
            Self::TruePeak(low_x10, high_x10) => Some(SeedArm::TruePeak {
                low_x10: *low_x10,
                high_x10: *high_x10,
            }),
            Self::Plr(low_x10, high_x10) => Some(SeedArm::Plr {
                low_x10: *low_x10,
                high_x10: *high_x10,
            }),
            Self::AudioHealth(AudioHealthRuleValue::CorruptMd5) => Some(SeedArm::CorruptMd5),
            Self::AudioHealth(AudioHealthRuleValue::SuspectTranscode) => {
                Some(SeedArm::SuspectTranscode)
            }
            Self::AudioHealth(AudioHealthRuleValue::PaddedBitDepth) => {
                Some(SeedArm::PaddedBitDepth)
            }
            Self::RatingUnrated
            | Self::Favorite(false)
            | Self::Artist(false, _)
            | Self::ArtistIn(false, _)
            | Self::AlbumArtist(false, _)
            | Self::Genre(false, _)
            | Self::PlayCount(_, _)
            | Self::LastPlayedNotInLast(_)
            | Self::LastPlayedNever
            | Self::DateAddedNotInLast(_)
            | Self::Duration(_, _)
            | Self::Lossless(_)
            | Self::SoundTag(false, _, _)
            | Self::AudioHealth(
                AudioHealthRuleValue::VerifiedLossless | AudioHealthRuleValue::Clean,
            ) => None,
        }
    }

    fn complement_arm(&self) -> Option<SeedArm> {
        match self {
            Self::Favorite(false) => Some(SeedArm::Favorite),
            Self::RatingUnrated => Some(SeedArm::Rating { low: 1, high: 5 }),
            Self::Artist(false, id) => Some(SeedArm::Artist(id.clone())),
            Self::ArtistIn(false, ids) => Some(SeedArm::Artists(ids.clone())),
            Self::AlbumArtist(false, id) => Some(SeedArm::AlbumArtist(id.clone())),
            Self::Genre(false, folded) => Some(SeedArm::Genre(folded.clone())),
            Self::PlayCount(0, 0) | Self::LastPlayedNever => Some(SeedArm::PlayCount {
                low: 1,
                high: i64::MAX,
            }),
            Self::LastPlayedNotInLast(cutoff_ms) => Some(SeedArm::RecentPlay {
                cutoff_ms: *cutoff_ms,
            }),
            Self::DateAddedNotInLast(cutoff_ms) => Some(SeedArm::Added {
                cutoff_ms: *cutoff_ms,
            }),
            Self::SoundTag(false, slug, ver) if *ver > 0 => Some(SeedArm::SoundTag {
                version: *ver,
                slug: slug.clone(),
            }),
            _ => None,
        }
    }

    fn to_residual_json(&self, g: u32) -> ResidualRuleJson {
        match self {
            Self::RatingRange(low, high) => ResidualRuleJson::new(
                g,
                "rating",
                "range",
                i64::from(*low),
                i64::from(*high),
                String::new(),
            ),
            Self::RatingUnrated => {
                ResidualRuleJson::new(g, "rating", "is_unrated", 0, 0, String::new())
            }
            Self::Favorite(v) => {
                ResidualRuleJson::new(g, "favorite", "is", i64::from(*v), 0, String::new())
            }
            Self::Artist(m, id) => {
                ResidualRuleJson::new(g, "artist", "is", i64::from(*m), 0, id.clone())
            }
            Self::ArtistIn(m, ids) => ResidualRuleJson::new(
                g,
                "artist_in",
                "is",
                i64::from(*m),
                0,
                serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_owned()),
            ),
            Self::AlbumArtist(m, id) => {
                ResidualRuleJson::new(g, "album_artist", "is", i64::from(*m), 0, id.clone())
            }
            Self::Genre(m, genre) => {
                ResidualRuleJson::new(g, "genre", "is", i64::from(*m), 0, genre.clone())
            }
            Self::Year(low, high) => {
                ResidualRuleJson::new(g, "year", "range", *low, *high, String::new())
            }
            Self::PlayCount(low, high) => {
                ResidualRuleJson::new(g, "play_count", "range", *low, *high, String::new())
            }
            Self::LastPlayedInLast(cutoff_ms) => {
                ResidualRuleJson::new(g, "last_played", "in_last", *cutoff_ms, 0, String::new())
            }
            Self::LastPlayedNotInLast(cutoff_ms) => ResidualRuleJson::new(
                g,
                "last_played",
                "not_in_last",
                *cutoff_ms,
                0,
                String::new(),
            ),
            Self::LastPlayedNever => {
                ResidualRuleJson::new(g, "last_played", "never", 0, 0, String::new())
            }
            Self::DateAddedInLast(cutoff_ms) => {
                ResidualRuleJson::new(g, "date_added", "in_last", *cutoff_ms, 0, String::new())
            }
            Self::DateAddedNotInLast(cutoff_ms) => {
                ResidualRuleJson::new(g, "date_added", "not_in_last", *cutoff_ms, 0, String::new())
            }
            Self::Duration(low, high) => {
                ResidualRuleJson::new(g, "duration", "range", *low, *high, String::new())
            }
            Self::Lossless(v) => {
                ResidualRuleJson::new(g, "lossless", "is", i64::from(*v), 0, lossless_codec_list())
            }
            Self::SoundTag(m, slug, ver) => {
                ResidualRuleJson::new(g, "sound_tag", "is", i64::from(*m), *ver, slug.clone())
            }
            Self::DynamicRange(lo, hi) => {
                ResidualRuleJson::new(g, "dynamic_range", "range", *lo, *hi, String::new())
            }
            Self::LoudnessRange(lo, hi) => {
                ResidualRuleJson::new(g, "loudness_range", "range", *lo, *hi, String::new())
            }
            Self::TruePeak(lo, hi) => {
                ResidualRuleJson::new(g, "true_peak", "range", *lo, *hi, String::new())
            }
            Self::Plr(lo, hi) => ResidualRuleJson::new(g, "plr", "range", *lo, *hi, String::new()),
            Self::AudioHealth(value) => {
                ResidualRuleJson::new(g, "audio_health", "is", 0, 0, value.as_str().to_owned())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmartPlan {
    Empty,
    Seeded {
        mode: TrackMatch,
        seed: Box<SeedBinds>,
        residual_json: String,
    },
    Catalog {
        mode: TrackMatch,
        residual_json: String,
        complement: Option<SeedArm>,
        /// Single `SoundTag` rule `(is_match, serving_version, tag_slug)` when
        /// the plan fell into `Catalog` so summary counts can still use the
        /// `idx_library_track_sound_tags_lookup` covering index fast-path.
        sound_tag: Option<(bool, i64, String)>,
    },
}

impl SmartPlan {
    pub fn active_dispatch(&self) -> Option<(bool, TrackMatch)> {
        match self {
            Self::Empty => None,
            Self::Seeded { mode, .. } => Some((true, *mode)),
            Self::Catalog { mode, .. } => Some((false, *mode)),
        }
    }
}

fn encode_residual_clauses(clauses: &[Vec<CompiledRule>]) -> String {
    let items: Vec<ResidualRuleJson> = clauses
        .iter()
        .enumerate()
        .flat_map(|(g, clause)| {
            let g = u32::try_from(g).unwrap_or(u32::MAX);
            clause.iter().map(move |rule| rule.to_residual_json(g))
        })
        .collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_owned())
}

fn track_match(top: RuleMatch, clauses: &[Vec<CompiledRule>]) -> TrackMatch {
    let nested = clauses.iter().any(|clause| clause.len() >= 2);
    match (top, nested) {
        (RuleMatch::All, true) => TrackMatch::AllOfAny,
        (RuleMatch::All, false) => TrackMatch::All,
        (RuleMatch::Any, true) => TrackMatch::AnyOfAll,
        (RuleMatch::Any, false) => TrackMatch::Any,
    }
}

/// Resolve a deduplicated list of artist identifiers through live rows,
/// merged aliases, and retired-into pointers in one batched query.
/// Returns `(asked_id -> live_id, asked_id -> live_display_name)`.
pub fn resolve_artists_on_conn(
    conn: &Connection,
    artist_ids: &[String],
) -> rusqlite::Result<(HashMap<String, String>, HashMap<String, String>)> {
    if artist_ids.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let payload = serde_json::to_string(artist_ids).unwrap_or_else(|_| "[]".to_owned());
    let resolved = rows(
        conn,
        CURRENT_ARTISTS.text(),
        &[Value::Text(payload)],
        ResolvedArtist::read,
    )?;
    let mut live_ids = HashMap::with_capacity(resolved.len());
    let mut names = HashMap::with_capacity(resolved.len());
    for row in resolved {
        if let Some(live) = row.live_id {
            if let Some(display_name) = row.display_name {
                names.insert(row.asked_id.clone(), display_name);
            }
            live_ids.insert(row.asked_id, live);
        }
    }
    Ok((live_ids, names))
}

fn resolve_artist_ids(
    conn: &Connection,
    group: &TrackRuleGroup,
) -> rusqlite::Result<HashMap<String, String>> {
    let mut asked: Vec<String> = Vec::new();
    for artist_id in group.artist_ids() {
        if !asked.iter().any(|existing| existing == artist_id) {
            asked.push(artist_id.to_owned());
        }
    }
    Ok(resolve_artists_on_conn(conn, &asked)?.0)
}

fn compile_rule(
    rule: &TrackRule,
    artist_map: &HashMap<String, String>,
    taste: &[String],
    now_ms: i64,
    serving_version: i64,
) -> CompiledRule {
    match rule {
        TrackRule::Rating { op, value } => match op {
            RatingOperator::IsUnrated => CompiledRule::RatingUnrated,
            RatingOperator::Is => {
                let s = value.unwrap_or(1);
                CompiledRule::RatingRange(s, s)
            }
            RatingOperator::AtLeast => CompiledRule::RatingRange(value.unwrap_or(1), 5),
            RatingOperator::AtMost => CompiledRule::RatingRange(1, value.unwrap_or(5)),
        },
        TrackRule::Favorite { value } => CompiledRule::Favorite(*value),
        TrackRule::Artist { op, artist_id } => CompiledRule::Artist(
            *op == MembershipOperator::Is,
            artist_map
                .get(artist_id)
                .cloned()
                .unwrap_or_else(|| artist_id.clone()),
        ),
        TrackRule::ArtistTaste { op } => {
            CompiledRule::ArtistIn(*op == MembershipOperator::Is, taste.to_vec())
        }
        TrackRule::AlbumArtist { op, artist_id } => CompiledRule::AlbumArtist(
            *op == MembershipOperator::Is,
            artist_map
                .get(artist_id)
                .cloned()
                .unwrap_or_else(|| artist_id.clone()),
        ),
        TrackRule::Genre { op, value } => {
            CompiledRule::Genre(*op == MembershipOperator::Is, fold_text(value))
        }
        TrackRule::Year {
            op,
            value,
            min,
            max,
        } => {
            let (low, high) = match op {
                NumberRangeOperator::Is => {
                    let y = value.unwrap_or(super::MIN_YEAR);
                    (y, y)
                }
                NumberRangeOperator::AtLeast => {
                    (value.unwrap_or(super::MIN_YEAR), TRACK_YEAR_UNBOUNDED_MAX)
                }
                NumberRangeOperator::AtMost => {
                    (TRACK_YEAR_UNBOUNDED_MIN, value.unwrap_or(super::MAX_YEAR))
                }
                NumberRangeOperator::Between => (
                    min.unwrap_or(super::MIN_YEAR),
                    max.unwrap_or(super::MAX_YEAR),
                ),
            };
            CompiledRule::Year(low, high)
        }
        TrackRule::PlayCount {
            op,
            value,
            min,
            max,
        } => {
            let (low, high) = match op {
                NumberRangeOperator::Is => {
                    let count = i64::from(value.unwrap_or(0));
                    (count, count)
                }
                NumberRangeOperator::AtLeast => (i64::from(value.unwrap_or(1)), i64::MAX),
                NumberRangeOperator::AtMost => (0, i64::from(value.unwrap_or(0))),
                NumberRangeOperator::Between => (
                    i64::from(min.unwrap_or(0)),
                    i64::from(max.unwrap_or(super::MAX_PLAY_COUNT)),
                ),
            };
            CompiledRule::PlayCount(low, high)
        }
        TrackRule::LastPlayed { op, days } => {
            let cutoff_ms = now_ms.saturating_sub(
                i64::from(days.unwrap_or(super::MIN_RECENCY_DAYS)).saturating_mul(MS_PER_DAY),
            );
            match op {
                RecencyOperator::InLast => CompiledRule::LastPlayedInLast(cutoff_ms),
                RecencyOperator::NotInLast => CompiledRule::LastPlayedNotInLast(cutoff_ms),
                RecencyOperator::Never => CompiledRule::LastPlayedNever,
            }
        }
        TrackRule::DateAdded { op, days } => {
            let cutoff_ms = now_ms.saturating_sub(i64::from(*days).saturating_mul(MS_PER_DAY));
            match op {
                WindowOperator::InLast => CompiledRule::DateAddedInLast(cutoff_ms),
                WindowOperator::NotInLast => CompiledRule::DateAddedNotInLast(cutoff_ms),
            }
        }
        TrackRule::Duration {
            op,
            value,
            min,
            max,
        } => {
            let (low, high) = match op {
                super::DurationOperator::AtLeast => (i64::from(value.unwrap_or(1)), i64::MAX),
                super::DurationOperator::AtMost => (0, i64::from(value.unwrap_or(0))),
                super::DurationOperator::Between => {
                    (i64::from(min.unwrap_or(0)), i64::from(max.unwrap_or(0)))
                }
            };
            CompiledRule::Duration(low, high)
        }
        TrackRule::Lossless { value } => CompiledRule::Lossless(*value),
        TrackRule::SoundTag { op, value } => CompiledRule::SoundTag(
            *op == MembershipOperator::Is,
            value.slug().to_owned(),
            serving_version,
        ),
        TrackRule::DynamicRange {
            op,
            value,
            min,
            max,
        } => {
            let (lo, hi) =
                compile_tenths_range(*op, *value, *min, *max, DR_UNBOUNDED_MIN, DR_UNBOUNDED_MAX);
            CompiledRule::DynamicRange(lo, hi)
        }
        TrackRule::LoudnessRange {
            op,
            value,
            min,
            max,
        } => {
            let (lo, hi) = compile_tenths_range(
                *op,
                *value,
                *min,
                *max,
                LRA_UNBOUNDED_MIN,
                LRA_UNBOUNDED_MAX,
            );
            CompiledRule::LoudnessRange(lo, hi)
        }
        TrackRule::TruePeak {
            op,
            value,
            min,
            max,
        } => {
            let (lo, hi) = compile_tenths_range(
                *op,
                *value,
                *min,
                *max,
                TRUE_PEAK_UNBOUNDED_MIN,
                TRUE_PEAK_UNBOUNDED_MAX,
            );
            CompiledRule::TruePeak(lo, hi)
        }
        TrackRule::Plr {
            op,
            value,
            min,
            max,
        } => {
            let (lo, hi) = compile_tenths_range(
                *op,
                *value,
                *min,
                *max,
                PLR_UNBOUNDED_MIN,
                PLR_UNBOUNDED_MAX,
            );
            CompiledRule::Plr(lo, hi)
        }
        TrackRule::AudioHealth { value } => CompiledRule::AudioHealth(*value),
    }
}

/// Convert integer mastering rule bounds into tenths (`* 10`) for index-native
/// range scans (`Is(v)` covers `[v - 0.5, v + 0.5]`, i.e. values rounding to `v`).
fn compile_tenths_range(
    op: NumberRangeOperator,
    value: Option<i64>,
    min: Option<i64>,
    max: Option<i64>,
    min_bound: i64,
    max_bound: i64,
) -> (i64, i64) {
    match op {
        NumberRangeOperator::Is => {
            let v = value.unwrap_or(min_bound);
            (v * 10 - 5, v * 10 + 5)
        }
        NumberRangeOperator::AtLeast => (value.unwrap_or(min_bound) * 10, max_bound * 10),
        NumberRangeOperator::AtMost => (min_bound * 10, value.unwrap_or(max_bound) * 10),
        NumberRangeOperator::Between => {
            (min.unwrap_or(min_bound) * 10, max.unwrap_or(max_bound) * 10)
        }
    }
}

fn compile_clauses(
    group: &TrackRuleGroup,
    artist_map: &HashMap<String, String>,
    taste: &[String],
    now_ms: i64,
    serving_version: i64,
) -> Vec<Vec<CompiledRule>> {
    let compile = |rule| compile_rule(rule, artist_map, taste, now_ms, serving_version);
    let mut clauses: Vec<Vec<CompiledRule>> = group
        .rules()
        .iter()
        .map(|rule| vec![compile(rule)])
        .collect();
    for subgroup in group.groups() {
        clauses.push(subgroup.rules().iter().map(compile).collect());
    }
    clauses
}

/// The library artists in `user_id`'s taste ([`sql::TASTE_ARTISTS`]).
fn taste_artists_on(conn: &Connection, user_id: &str) -> rusqlite::Result<Vec<String>> {
    rows(
        conn,
        sql::TASTE_ARTISTS.text(),
        &[Value::Text(user_id.to_owned())],
        |row| row.get(0),
    )
}

pub fn probe_arm(conn: &Connection, user_id: &str, arm: &SeedArm) -> rusqlite::Result<u64> {
    let (sql_text, binds) = match arm {
        SeedArm::Favorite => (
            sql::track_seed_probe(TrackSeedProbe::Favorite),
            vec![Value::Text(user_id.to_owned())],
        ),
        SeedArm::Rating { low, high } => (
            sql::track_seed_probe(TrackSeedProbe::Rating),
            vec![
                Value::Text(user_id.to_owned()),
                Value::Integer(i64::from(*low)),
                Value::Integer(i64::from(*high)),
            ],
        ),
        SeedArm::Artist(id) => (
            sql::track_seed_probe(TrackSeedProbe::Artist),
            vec![Value::Text(id.clone())],
        ),
        SeedArm::Artists(ids) => (
            sql::track_seed_probe(TrackSeedProbe::Artists),
            vec![Value::Text(
                serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_owned()),
            )],
        ),
        SeedArm::Genre(folded) => (
            sql::track_seed_probe(TrackSeedProbe::Genre),
            vec![Value::Text(folded.clone())],
        ),
        SeedArm::Year { low, high } => (
            sql::track_seed_probe(TrackSeedProbe::Year),
            vec![Value::Integer(*low), Value::Integer(*high)],
        ),
        SeedArm::PlayCount { low, high } => (
            sql::track_seed_probe(TrackSeedProbe::Plays),
            vec![
                Value::Text(user_id.to_owned()),
                Value::Integer(*low),
                Value::Integer(*high),
            ],
        ),
        SeedArm::RecentPlay { cutoff_ms } => (
            sql::track_seed_probe(TrackSeedProbe::Recent),
            vec![Value::Text(user_id.to_owned()), Value::Integer(*cutoff_ms)],
        ),
        SeedArm::Added { cutoff_ms } => (
            sql::track_seed_probe(TrackSeedProbe::Added),
            vec![Value::Integer(*cutoff_ms)],
        ),
        SeedArm::AlbumArtist(id) => (
            sql::track_seed_probe(TrackSeedProbe::AlbumArtist),
            vec![Value::Text(id.clone()), Value::Text(id.clone())],
        ),
        SeedArm::SoundTag { version, slug } => (
            sql::track_seed_probe(TrackSeedProbe::SoundTag),
            vec![Value::Integer(*version), Value::Text(slug.clone())],
        ),
        SeedArm::DynamicRange { low_x10, high_x10 } => (
            sql::track_seed_probe(TrackSeedProbe::DynamicRange),
            vec![Value::Integer(*low_x10), Value::Integer(*high_x10)],
        ),
        SeedArm::LoudnessRange { low_x10, high_x10 } => (
            sql::track_seed_probe(TrackSeedProbe::LoudnessRange),
            vec![Value::Integer(*low_x10), Value::Integer(*high_x10)],
        ),
        SeedArm::TruePeak { low_x10, high_x10 } => (
            sql::track_seed_probe(TrackSeedProbe::TruePeak),
            vec![Value::Integer(*low_x10), Value::Integer(*high_x10)],
        ),
        SeedArm::Plr { low_x10, high_x10 } => (
            sql::track_seed_probe(TrackSeedProbe::Plr),
            vec![Value::Integer(*low_x10), Value::Integer(*high_x10)],
        ),
        SeedArm::CorruptMd5 => (
            sql::track_seed_probe(TrackSeedProbe::CorruptMd5),
            Vec::new(),
        ),
        SeedArm::SuspectTranscode => (
            sql::track_seed_probe(TrackSeedProbe::SuspectTranscode),
            Vec::new(),
        ),
        SeedArm::PaddedBitDepth => (
            sql::track_seed_probe(TrackSeedProbe::PaddedBitDepth),
            Vec::new(),
        ),
    };
    scalar::<i64>(conn, &sql_text, &binds).map(unsigned)
}

fn probe_cached(
    conn: &Connection,
    user_id: &str,
    arm: &SeedArm,
    memo: &mut HashMap<SeedArm, u64>,
) -> rusqlite::Result<u64> {
    if let Some(count) = memo.get(arm) {
        return Ok(*count);
    }
    let count = probe_arm(conn, user_id, arm)?;
    memo.insert(arm.clone(), count);
    Ok(count)
}

/// Resolve artists, probe positive seed arms (`LIMIT 5001`), and pick the
/// cheapest safe execution plan (`Empty`, `Seeded`, or `Catalog`).
pub fn plan_track_rules(
    conn: &Connection,
    user_id: &str,
    group: &TrackRuleGroup,
    effective_favorites: bool,
    now_ms: i64,
    sound_enabled: bool,
) -> rusqlite::Result<SmartPlan> {
    let artist_map = resolve_artist_ids(conn, group)?;
    plan_track_rules_with_artists(
        conn,
        user_id,
        group,
        effective_favorites,
        &artist_map,
        now_ms,
        sound_enabled,
    )
}

/// Plan a [`TrackRuleGroup`] using an already-resolved `asked_id -> live_id`
/// artist map from [`resolve_artists_on_conn`].
pub fn plan_track_rules_with_artists(
    conn: &Connection,
    user_id: &str,
    group: &TrackRuleGroup,
    effective_favorites: bool,
    artist_map: &HashMap<String, String>,
    now_ms: i64,
    sound_enabled: bool,
) -> rusqlite::Result<SmartPlan> {
    let serving_version = if sound_enabled && group.uses_sound() {
        droppedneedle_library::sound::serving_version_on(conn)?
    } else {
        0
    };
    let taste = if group.uses_taste() {
        taste_artists_on(conn, user_id)?
    } else {
        Vec::new()
    };
    let clauses = compile_clauses(group, artist_map, &taste, now_ms, serving_version);
    let mut probes = HashMap::new();
    match group.mode() {
        RuleMatch::All => plan_all(conn, user_id, clauses, effective_favorites, &mut probes),
        RuleMatch::Any => plan_any(conn, user_id, clauses, effective_favorites, &mut probes),
    }
}

struct Candidate {
    clause: Option<usize>,
    arms: Vec<SeedArm>,
}

fn plan_all(
    conn: &Connection,
    user_id: &str,
    clauses: Vec<Vec<CompiledRule>>,
    effective_favorites: bool,
    probes: &mut HashMap<SeedArm, u64>,
) -> rusqlite::Result<SmartPlan> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut has_fav_true = false;
    for (index, clause) in clauses.iter().enumerate() {
        if clause.len() == 1 {
            if let Some(arm) = clause[0].positive_arm() {
                if arm == SeedArm::Favorite {
                    has_fav_true = true;
                }
                candidates.push(Candidate {
                    clause: Some(index),
                    arms: vec![arm],
                });
            }
        } else if let Some(arms) = clause
            .iter()
            .map(CompiledRule::positive_arm)
            .collect::<Option<Vec<_>>>()
        {
            candidates.push(Candidate {
                clause: Some(index),
                arms,
            });
        }
    }
    if effective_favorites && !has_fav_true {
        candidates.push(Candidate {
            clause: None,
            arms: vec![SeedArm::Favorite],
        });
    }
    let single_sound_tag = if !effective_favorites && clauses.len() == 1 && clauses[0].len() == 1 {
        match &clauses[0][0] {
            CompiledRule::SoundTag(is_match, slug, ver) if *ver > 0 => {
                Some((*is_match, *ver, slug.clone()))
            }
            _ => None,
        }
    } else {
        None
    };
    if candidates.is_empty() {
        let complement = (clauses.len() == 1 && clauses[0].len() == 1 && !effective_favorites)
            .then(|| clauses[0][0].complement_arm())
            .flatten();
        return Ok(SmartPlan::Catalog {
            mode: track_match(RuleMatch::All, &clauses),
            residual_json: encode_residual_clauses(&clauses),
            complement,
            sound_tag: single_sound_tag,
        });
    }
    let mut best: Option<(u64, usize)> = None;
    for (candidate_idx, candidate) in candidates.iter().enumerate() {
        let mut total = 0_u64;
        let mut over_cap = false;
        for arm in &candidate.arms {
            total = total.saturating_add(probe_cached(conn, user_id, arm, probes)?);
            if total > SEED_CAP {
                over_cap = true;
                break;
            }
        }
        if total == 0 {
            return Ok(SmartPlan::Empty);
        }
        if !over_cap && best.is_none_or(|(best_n, _)| total < best_n) {
            best = Some((total, candidate_idx));
            if total <= EARLY_STOP_SEED {
                break;
            }
        }
    }
    let Some((_, candidate_idx)) = best.filter(|(best_n, _)| *best_n <= SEED_CAP) else {
        return Ok(SmartPlan::Catalog {
            mode: track_match(RuleMatch::All, &clauses),
            residual_json: encode_residual_clauses(&clauses),
            complement: None,
            sound_tag: single_sound_tag,
        });
    };
    let chosen = &candidates[candidate_idx];
    let satisfied_favorites = chosen.clause.is_some_and(|index| {
        clauses[index].len() == 1 && clauses[index][0].positive_arm() == Some(SeedArm::Favorite)
    }) || (chosen.clause.is_none() && chosen.arms == [SeedArm::Favorite]);
    let mut residuals: Vec<Vec<CompiledRule>> = clauses
        .iter()
        .enumerate()
        .filter(|(index, _)| chosen.clause != Some(*index))
        .map(|(_, clause)| clause.clone())
        .collect();
    if effective_favorites && !satisfied_favorites {
        residuals.push(vec![CompiledRule::Favorite(true)]);
    }
    let mut seed = SeedBinds::default();
    for arm in &chosen.arms {
        seed.push(arm.clone());
    }
    Ok(SmartPlan::Seeded {
        mode: track_match(RuleMatch::All, &residuals),
        seed: Box::new(seed),
        residual_json: encode_residual_clauses(&residuals),
    })
}

fn plan_any(
    conn: &Connection,
    user_id: &str,
    clauses: Vec<Vec<CompiledRule>>,
    effective_favorites: bool,
    probes: &mut HashMap<SeedArm, u64>,
) -> rusqlite::Result<SmartPlan> {
    if effective_favorites {
        let fav_n = probe_cached(conn, user_id, &SeedArm::Favorite, probes)?;
        if fav_n == 0 {
            return Ok(SmartPlan::Empty);
        }
        let mode = track_match(RuleMatch::Any, &clauses);
        let residual_json = encode_residual_clauses(&clauses);
        if fav_n <= SEED_CAP {
            return Ok(SmartPlan::Seeded {
                mode,
                seed: Box::new(SeedBinds::from_arm(SeedArm::Favorite)),
                residual_json,
            });
        }
        return Ok(SmartPlan::Catalog {
            mode,
            residual_json,
            complement: None,
            sound_tag: None,
        });
    }
    let single_sound_tag = if clauses.len() == 1 && clauses[0].len() == 1 {
        match &clauses[0][0] {
            CompiledRule::SoundTag(is_match, slug, ver) if *ver > 0 => {
                Some((*is_match, *ver, slug.clone()))
            }
            _ => None,
        }
    } else {
        None
    };
    let mut kept: Vec<(usize, SeedArm)> = Vec::new();
    let mut sum = 0_u64;
    for (index, clause) in clauses.iter().enumerate() {
        let mut arms = clause
            .iter()
            .filter_map(CompiledRule::positive_arm)
            .collect::<Vec<_>>();
        if arms.is_empty() {
            return Ok(SmartPlan::Catalog {
                mode: track_match(RuleMatch::Any, &clauses),
                residual_json: encode_residual_clauses(&clauses),
                complement: None,
                sound_tag: single_sound_tag,
            });
        }
        let mut chosen: Option<(SeedArm, u64)> = None;
        for arm in arms.drain(..) {
            let count = probe_cached(conn, user_id, &arm, probes)?;
            if count == 0 {
                chosen = Some((arm, 0));
                break;
            }
            if chosen.as_ref().is_none_or(|(_, best)| count < *best) {
                chosen = Some((arm, count));
            }
        }
        let Some((arm, count)) = chosen else {
            continue;
        };
        if count == 0 {
            continue;
        }
        sum = sum.saturating_add(count);
        if sum > SEED_CAP {
            return Ok(SmartPlan::Catalog {
                mode: track_match(RuleMatch::Any, &clauses),
                residual_json: encode_residual_clauses(&clauses),
                complement: None,
                sound_tag: single_sound_tag,
            });
        }
        kept.push((index, arm));
    }
    if kept.is_empty() {
        return Ok(SmartPlan::Empty);
    }
    let kept_clauses: Vec<Vec<CompiledRule>> = kept
        .iter()
        .map(|(index, _)| clauses[*index].clone())
        .collect();
    let mut seed = SeedBinds::default();
    for (_, arm) in &kept {
        seed.push(arm.clone());
    }
    let exact = kept_clauses.iter().all(|clause| clause.len() == 1);
    Ok(SmartPlan::Seeded {
        mode: if exact {
            TrackMatch::Any
        } else {
            TrackMatch::AnyOfAll
        },
        seed: Box::new(seed),
        residual_json: if exact {
            "[]".to_owned()
        } else {
            encode_residual_clauses(&kept_clauses)
        },
    })
}
