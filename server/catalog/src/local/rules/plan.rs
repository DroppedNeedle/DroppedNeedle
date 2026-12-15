//! Cost-capped planner for smart track filter rules.
//!
//! Resolves retired/alias artist ids in one batched query, probes positive rule
//! arms with covering-index `LIMIT 5001` queries, and picks `Empty`, `Seeded`,
//! or `Catalog` so broad rules stay bounded by the sort-index walk.

use std::collections::HashMap;

use droppedneedle_kernel::db::fold_text;
use rusqlite::Connection;
use rusqlite::types::Value;
use serde::Serialize;

use super::sql::{self, CURRENT_ARTISTS, MatchMode, ResolvedArtist, TrackSeedProbe};
use super::{
    MS_PER_DAY, MembershipOperator, NumberRangeOperator, RatingOperator, RecencyOperator,
    RuleMatch, TrackRule, TrackRuleGroup,
};
use crate::local::store::{rows, scalar, unsigned};

/// Maximum seed cardinality allowed for `Seeded` queries before falling back
/// to a `Catalog` sort-index walk.
pub(crate) const SEED_CAP: u64 = 5_000;

/// Stop probing additional `ALL` positive arms once a very selective seed is found.
pub(crate) const EARLY_STOP_SEED: u64 = 64;

/// Unbounded lower year bound for `at_most` track year rules (includes archival tracks < 1800).
const TRACK_YEAR_UNBOUNDED_MIN: i64 = 1;

/// Unbounded upper year bound for `at_least` track year rules (includes tracks > 2100).
const TRACK_YEAR_UNBOUNDED_MAX: i64 = 9999;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SeedArm {
    Favorite,
    Rating { low: u8, high: u8 },
    Artist(String),
    Genre(String),
    Year { low: i64, high: i64 },
    PlayCount { low: i64, high: i64 },
    RecentPlay { cutoff_ms: i64 },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SeedBinds {
    pub(crate) fav: bool,
    pub(crate) ratings: Vec<RatingRangeJson>,
    pub(crate) artists: Vec<String>,
    pub(crate) genres: Vec<String>,
    pub(crate) years: Vec<RangeJson>,
    pub(crate) plays: Vec<RangeJson>,
    pub(crate) recent: Vec<i64>,
}

impl SeedBinds {
    pub(crate) fn from_arm(arm: SeedArm) -> Self {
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RatingRangeJson {
    pub(crate) n1: u8,
    pub(crate) n2: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RangeJson {
    n1: i64,
    n2: i64,
}

#[derive(Debug, Clone, Serialize)]
struct ResidualRuleJson {
    k: &'static str,
    op: &'static str,
    n1: i64,
    n2: i64,
    s: String,
}

impl ResidualRuleJson {
    fn new(k: &'static str, op: &'static str, n1: i64, n2: i64, s: String) -> Self {
        Self { k, op, n1, n2, s }
    }
}

#[derive(Debug, Clone)]
enum CompiledRule {
    RatingRange(u8, u8),
    RatingUnrated,
    Favorite(bool),
    Artist(bool, String),
    Genre(bool, String),
    Year(i64, i64),
    PlayCount(i64, i64),
    LastPlayedInLast(i64),
    LastPlayedNotInLast(i64),
    LastPlayedNever,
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
            Self::RatingUnrated
            | Self::Favorite(false)
            | Self::Artist(false, _)
            | Self::Genre(false, _)
            | Self::PlayCount(_, _)
            | Self::LastPlayedNotInLast(_)
            | Self::LastPlayedNever => None,
        }
    }

    fn complement_arm(&self) -> Option<SeedArm> {
        match self {
            Self::Favorite(false) => Some(SeedArm::Favorite),
            Self::RatingUnrated => Some(SeedArm::Rating { low: 1, high: 5 }),
            Self::Artist(false, id) => Some(SeedArm::Artist(id.clone())),
            Self::Genre(false, folded) => Some(SeedArm::Genre(folded.clone())),
            Self::PlayCount(0, 0) | Self::LastPlayedNever => Some(SeedArm::PlayCount {
                low: 1,
                high: i64::MAX,
            }),
            Self::LastPlayedNotInLast(cutoff_ms) => Some(SeedArm::RecentPlay {
                cutoff_ms: *cutoff_ms,
            }),
            _ => None,
        }
    }

    fn to_residual_json(&self) -> ResidualRuleJson {
        match self {
            Self::RatingRange(low, high) => ResidualRuleJson::new(
                "rating",
                "range",
                i64::from(*low),
                i64::from(*high),
                String::new(),
            ),
            Self::RatingUnrated => {
                ResidualRuleJson::new("rating", "is_unrated", 0, 0, String::new())
            }
            Self::Favorite(v) => {
                ResidualRuleJson::new("favorite", "is", i64::from(*v), 0, String::new())
            }
            Self::Artist(m, id) => {
                ResidualRuleJson::new("artist", "is", i64::from(*m), 0, id.clone())
            }
            Self::Genre(m, g) => ResidualRuleJson::new("genre", "is", i64::from(*m), 0, g.clone()),
            Self::Year(low, high) => {
                ResidualRuleJson::new("year", "range", *low, *high, String::new())
            }
            Self::PlayCount(low, high) => {
                ResidualRuleJson::new("play_count", "range", *low, *high, String::new())
            }
            Self::LastPlayedInLast(cutoff_ms) => {
                ResidualRuleJson::new("last_played", "in_last", *cutoff_ms, 0, String::new())
            }
            Self::LastPlayedNotInLast(cutoff_ms) => {
                ResidualRuleJson::new("last_played", "not_in_last", *cutoff_ms, 0, String::new())
            }
            Self::LastPlayedNever => {
                ResidualRuleJson::new("last_played", "never", 0, 0, String::new())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SmartPlan {
    Empty,
    Seeded {
        mode: MatchMode,
        seed: SeedBinds,
        residual_json: String,
    },
    Catalog {
        mode: MatchMode,
        residual_json: String,
        complement: Option<SeedArm>,
    },
}

impl SmartPlan {
    pub(crate) fn active_dispatch(&self) -> Option<(bool, MatchMode)> {
        match self {
            Self::Empty => None,
            Self::Seeded { mode, .. } => Some((true, *mode)),
            Self::Catalog { mode, .. } => Some((false, *mode)),
        }
    }
}

fn encode_residuals(rules: &[CompiledRule]) -> String {
    let items: Vec<ResidualRuleJson> = rules.iter().map(CompiledRule::to_residual_json).collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_owned())
}

/// Resolve a deduplicated list of artist identifiers through live rows,
/// merged aliases, and retired-into pointers in one batched query.
/// Returns `(asked_id -> live_id, asked_id -> live_display_name)`.
pub(crate) fn resolve_artists_on_conn(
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

fn compile_rules(
    group: &TrackRuleGroup,
    artist_map: &HashMap<String, String>,
    now_ms: i64,
) -> Vec<CompiledRule> {
    group
        .rules
        .iter()
        .map(|rule| match rule {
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
            TrackRule::LastPlayed { op, days } => match op {
                RecencyOperator::InLast => {
                    let cutoff_ms = now_ms.saturating_sub(
                        i64::from(days.unwrap_or(super::MIN_RECENCY_DAYS))
                            .saturating_mul(MS_PER_DAY),
                    );
                    CompiledRule::LastPlayedInLast(cutoff_ms)
                }
                RecencyOperator::NotInLast => {
                    let cutoff_ms = now_ms.saturating_sub(
                        i64::from(days.unwrap_or(super::MIN_RECENCY_DAYS))
                            .saturating_mul(MS_PER_DAY),
                    );
                    CompiledRule::LastPlayedNotInLast(cutoff_ms)
                }
                RecencyOperator::Never => CompiledRule::LastPlayedNever,
            },
        })
        .collect()
}

pub(crate) fn probe_arm(conn: &Connection, user_id: &str, arm: &SeedArm) -> rusqlite::Result<u64> {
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
    };
    scalar::<i64>(conn, &sql_text, &binds).map(unsigned)
}

/// Resolve artists, probe positive seed arms (`LIMIT 5001`), and pick the
/// cheapest safe execution plan (`Empty`, `Seeded`, or `Catalog`).
pub(crate) fn plan_track_rules(
    conn: &Connection,
    user_id: &str,
    group: &TrackRuleGroup,
    effective_favorites: bool,
    now_ms: i64,
) -> rusqlite::Result<SmartPlan> {
    let artist_map = resolve_artist_ids(conn, group)?;
    plan_track_rules_with_artists(
        conn,
        user_id,
        group,
        effective_favorites,
        &artist_map,
        now_ms,
    )
}

/// Plan a [`TrackRuleGroup`] using an already-resolved `asked_id -> live_id`
/// artist map from [`resolve_artists_on_conn`].
pub(crate) fn plan_track_rules_with_artists(
    conn: &Connection,
    user_id: &str,
    group: &TrackRuleGroup,
    effective_favorites: bool,
    artist_map: &HashMap<String, String>,
    now_ms: i64,
) -> rusqlite::Result<SmartPlan> {
    let compiled = compile_rules(group, artist_map, now_ms);
    match group.mode {
        RuleMatch::All => plan_all(conn, user_id, compiled, effective_favorites),
        RuleMatch::Any => plan_any(conn, user_id, compiled, effective_favorites),
    }
}

fn plan_all(
    conn: &Connection,
    user_id: &str,
    compiled: Vec<CompiledRule>,
    effective_favorites: bool,
) -> rusqlite::Result<SmartPlan> {
    let mut candidates: Vec<(Option<usize>, SeedArm)> = Vec::new();
    let mut has_fav_true = false;
    for (idx, rule) in compiled.iter().enumerate() {
        if let Some(arm) = rule.positive_arm() {
            has_fav_true |= arm == SeedArm::Favorite;
            candidates.push((Some(idx), arm));
        }
    }
    if effective_favorites && !has_fav_true {
        candidates.push((None, SeedArm::Favorite));
    }
    if candidates.is_empty() {
        let complement = (compiled.len() == 1 && !effective_favorites)
            .then(|| compiled[0].complement_arm())
            .flatten();
        return Ok(SmartPlan::Catalog {
            mode: MatchMode::All,
            residual_json: encode_residuals(&compiled),
            complement,
        });
    }
    let mut best: Option<(u64, Option<usize>, SeedArm)> = None;
    for (rule_idx, arm) in candidates {
        let n = probe_arm(conn, user_id, &arm)?;
        if n == 0 {
            return Ok(SmartPlan::Empty);
        }
        if best.as_ref().is_none_or(|(best_n, _, _)| n < *best_n) {
            best = Some((n, rule_idx, arm));
            if n <= EARLY_STOP_SEED {
                break;
            }
        }
    }
    if let Some((best_n, chosen_idx, chosen_arm)) = best
        && best_n <= SEED_CAP
    {
        let chosen_is_fav = chosen_arm == SeedArm::Favorite;
        let mut residuals: Vec<CompiledRule> = compiled
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| Some(*idx) != chosen_idx)
            .map(|(_, rule)| rule)
            .collect();
        if effective_favorites && !chosen_is_fav {
            residuals.push(CompiledRule::Favorite(true));
        }
        return Ok(SmartPlan::Seeded {
            mode: MatchMode::All,
            seed: SeedBinds::from_arm(chosen_arm),
            residual_json: encode_residuals(&residuals),
        });
    }
    Ok(SmartPlan::Catalog {
        mode: MatchMode::All,
        residual_json: encode_residuals(&compiled),
        complement: None,
    })
}

fn plan_any(
    conn: &Connection,
    user_id: &str,
    compiled: Vec<CompiledRule>,
    effective_favorites: bool,
) -> rusqlite::Result<SmartPlan> {
    if effective_favorites {
        let fav_n = probe_arm(conn, user_id, &SeedArm::Favorite)?;
        if fav_n == 0 {
            return Ok(SmartPlan::Empty);
        }
        if fav_n <= SEED_CAP {
            return Ok(SmartPlan::Seeded {
                mode: MatchMode::Any,
                seed: SeedBinds::from_arm(SeedArm::Favorite),
                residual_json: encode_residuals(&compiled),
            });
        }
        return Ok(SmartPlan::Catalog {
            mode: MatchMode::Any,
            residual_json: encode_residuals(&compiled),
            complement: None,
        });
    }
    if let Some(arms) = compiled
        .iter()
        .map(CompiledRule::positive_arm)
        .collect::<Option<Vec<_>>>()
    {
        let mut sum: u64 = 0;
        let mut seed = SeedBinds::default();
        for arm in arms {
            sum = sum.saturating_add(probe_arm(conn, user_id, &arm)?);
            if sum > SEED_CAP {
                return Ok(SmartPlan::Catalog {
                    mode: MatchMode::Any,
                    residual_json: encode_residuals(&compiled),
                    complement: None,
                });
            }
            seed.push(arm);
        }
        return Ok(if sum == 0 {
            SmartPlan::Empty
        } else {
            SmartPlan::Seeded {
                mode: MatchMode::Any,
                seed,
                residual_json: "[]".to_owned(),
            }
        });
    }
    Ok(SmartPlan::Catalog {
        mode: MatchMode::Any,
        residual_json: encode_residuals(&compiled),
        complement: None,
    })
}
