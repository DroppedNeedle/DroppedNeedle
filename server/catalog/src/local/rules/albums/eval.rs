//! Planner and SQLite execution for smart album filter rules.
//!
//! Resolves retired/alias artist ids in one batched `CURRENT_ARTISTS` query,
//! probes positive arms with `LIMIT 5001` (`SEED_CAP = 5,000`), and dispatches
//! static `sql!` queries from [`super::sql`] over a single WAL read
//! snapshot. Personal rule groups never touch shared `LocalCatalog::totals`.
//! A list a person's view narrows runs here too, with no rules when the
//! request has none.

use std::collections::HashMap;

use droppedneedle_kernel::db::fold_text;
use rusqlite::types::Value;
use rusqlite::{Connection, Row};
use serde::Serialize;

use super::super::eval::{Toolbar, effective_fav_binds, fold_letter_counts, residual_pred_binds};
use super::super::plan::{EARLY_STOP_SEED, RatingRangeJson, SEED_CAP, resolve_artists_on_conn};
use super::super::sql::MatchMode;
use super::super::{
    AlbumRule, AlbumRuleGroup, MAX_YEAR, MIN_YEAR, MembershipOperator, NumberRangeOperator,
    RatingOperator, RuleMatch,
};
use super::sql::{self as albums_sql, AlbumSeedProbe, SmartAlbumLetterCount, SmartAlbumShape};
use crate::local::sql as base_sql;
use crate::local::sqlite::{
    Start, album_filter_values, albums_by_id_on_conn, first_total, key_of, split_page,
};
use crate::local::store::{CatalogMemo, count, rows, scalar, unsigned};
use crate::local::stores::{
    After, AlbumFilter, AlbumRecord, AlbumRulesFilter, AlbumSort, KeyedPage, LETTERS,
};
use crate::local::view::sql::{
    ViewAlbumLetterSort, ViewAlbumSort, ViewCountLead, ViewFavAlbumSort, ViewFewRemoved, ViewLead,
    ViewOverfetchAlbumSort, ViewPageShape, ViewRule,
};
use crate::local::view::{FILTER_KEEPS, Seen, Walked, every_row, one_past};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AlbumSeedArm {
    Favorite,
    Rating { low: u8, high: u8 },
    Artist(String),
    Genre(String),
    Year { s1: String, s2: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AlbumSeedBinds {
    pub(crate) fav: bool,
    pub(crate) ratings: Vec<RatingRangeJson>,
    pub(crate) artists: Vec<String>,
    pub(crate) genres: Vec<String>,
    pub(crate) years: Vec<AlbumYearRangeJson>,
}

impl AlbumSeedBinds {
    fn from_arm(arm: AlbumSeedArm) -> Self {
        let mut out = Self::default();
        out.push(arm);
        out
    }

    fn push(&mut self, arm: AlbumSeedArm) {
        match arm {
            AlbumSeedArm::Favorite => self.fav = true,
            AlbumSeedArm::Rating { low, high } => {
                let item = RatingRangeJson { n1: low, n2: high };
                if !self.ratings.contains(&item) {
                    self.ratings.push(item);
                }
            }
            AlbumSeedArm::Artist(id) => {
                if !self.artists.contains(&id) {
                    self.artists.push(id);
                }
            }
            AlbumSeedArm::Genre(folded) => {
                if !self.genres.contains(&folded) {
                    self.genres.push(folded);
                }
            }
            AlbumSeedArm::Year { s1, s2 } => {
                let item = AlbumYearRangeJson { s1, s2 };
                if !self.years.contains(&item) {
                    self.years.push(item);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AlbumYearRangeJson {
    s1: String,
    s2: String,
}

#[derive(Debug, Clone, Serialize)]
struct AlbumResidualRuleJson {
    k: &'static str,
    op: &'static str,
    n1: i64,
    n2: i64,
    s: String,
    s2: String,
}

impl AlbumResidualRuleJson {
    fn new(k: &'static str, op: &'static str, n1: i64, n2: i64, s: String, s2: String) -> Self {
        Self {
            k,
            op,
            n1,
            n2,
            s,
            s2,
        }
    }
}

#[derive(Debug, Clone)]
enum CompiledAlbumRule {
    RatingRange(u8, u8),
    RatingUnrated,
    Favorite(bool),
    Artist(bool, String),
    Genre(bool, String),
    Year(String, String),
}

impl CompiledAlbumRule {
    fn positive_arm(&self) -> Option<AlbumSeedArm> {
        match self {
            Self::Favorite(true) => Some(AlbumSeedArm::Favorite),
            Self::RatingRange(low, high) => Some(AlbumSeedArm::Rating {
                low: *low,
                high: *high,
            }),
            Self::Artist(true, id) => Some(AlbumSeedArm::Artist(id.clone())),
            Self::Genre(true, folded) => Some(AlbumSeedArm::Genre(folded.clone())),
            Self::Year(s1, s2) => Some(AlbumSeedArm::Year {
                s1: s1.clone(),
                s2: s2.clone(),
            }),
            Self::RatingUnrated
            | Self::Favorite(false)
            | Self::Artist(false, _)
            | Self::Genre(false, _) => None,
        }
    }

    fn to_residual_json(&self) -> AlbumResidualRuleJson {
        match self {
            Self::RatingRange(low, high) => AlbumResidualRuleJson::new(
                "rating",
                "range",
                i64::from(*low),
                i64::from(*high),
                String::new(),
                String::new(),
            ),
            Self::RatingUnrated => AlbumResidualRuleJson::new(
                "rating",
                "is_unrated",
                0,
                0,
                String::new(),
                String::new(),
            ),
            Self::Favorite(v) => AlbumResidualRuleJson::new(
                "favorite",
                "is",
                i64::from(*v),
                0,
                String::new(),
                String::new(),
            ),
            Self::Artist(m, id) => AlbumResidualRuleJson::new(
                "artist",
                "is",
                i64::from(*m),
                0,
                id.clone(),
                String::new(),
            ),
            Self::Genre(m, g) => AlbumResidualRuleJson::new(
                "genre",
                "is",
                i64::from(*m),
                0,
                g.clone(),
                String::new(),
            ),
            Self::Year(s1, s2) => {
                AlbumResidualRuleJson::new("year", "range", 0, 0, s1.clone(), s2.clone())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AlbumSmartPlan {
    Empty,
    Seeded {
        mode: MatchMode,
        seed: AlbumSeedBinds,
        residual_json: String,
    },
    Catalog {
        mode: MatchMode,
        residual_json: String,
    },
}

impl AlbumSmartPlan {
    fn active_dispatch(&self) -> Option<(bool, MatchMode)> {
        match self {
            Self::Empty => None,
            Self::Seeded { mode, .. } => Some((true, *mode)),
            Self::Catalog { mode, .. } => Some((false, *mode)),
        }
    }
}

fn encode_residuals(rules: &[CompiledAlbumRule]) -> String {
    let items: Vec<AlbumResidualRuleJson> = rules
        .iter()
        .map(CompiledAlbumRule::to_residual_json)
        .collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_owned())
}

/// Pre-formatted lexicographic bounds `[s1, s2)` against
/// `COALESCE(local_albums.release_sort_date, '~')`.
/// `':'` (ASCII 58) sits strictly after `'9'` and strictly before `'~'`
/// (undated albums), so unbounded `at_least` includes post-2100 albums while
/// excluding undated ones, and unbounded `at_most` starts at `"0001"` so
/// archival pre-1800 albums are included.
fn album_year_bounds(
    op: NumberRangeOperator,
    value: Option<i64>,
    min: Option<i64>,
    max: Option<i64>,
) -> (String, String) {
    match op {
        NumberRangeOperator::Is => {
            let y = value.unwrap_or(MIN_YEAR);
            (format!("{y:04}"), format!("{:04}", y + 1))
        }
        NumberRangeOperator::AtLeast => {
            let y = value.unwrap_or(MIN_YEAR);
            (format!("{y:04}"), ":".to_owned())
        }
        NumberRangeOperator::AtMost => {
            let y = value.unwrap_or(MAX_YEAR);
            ("0001".to_owned(), format!("{:04}", y + 1))
        }
        NumberRangeOperator::Between => {
            let lo = min.unwrap_or(MIN_YEAR);
            let hi = max.unwrap_or(MAX_YEAR);
            let s2 = if hi >= 9999 {
                ":".to_owned()
            } else {
                format!("{:04}", hi + 1)
            };
            (format!("{lo:04}"), s2)
        }
    }
}

fn resolve_album_artist_ids(
    conn: &Connection,
    group: &AlbumRuleGroup,
) -> rusqlite::Result<HashMap<String, String>> {
    let mut asked: Vec<String> = Vec::new();
    for artist_id in group.artist_ids() {
        if !asked.iter().any(|existing| existing == artist_id) {
            asked.push(artist_id.to_owned());
        }
    }
    Ok(resolve_artists_on_conn(conn, &asked)?.0)
}

fn compile_album_rules(
    group: &AlbumRuleGroup,
    artist_map: &HashMap<String, String>,
) -> Vec<CompiledAlbumRule> {
    group
        .rules
        .iter()
        .map(|rule| match rule {
            AlbumRule::Rating { op, value } => match op {
                RatingOperator::IsUnrated => CompiledAlbumRule::RatingUnrated,
                RatingOperator::Is => {
                    let s = value.unwrap_or(1);
                    CompiledAlbumRule::RatingRange(s, s)
                }
                RatingOperator::AtLeast => CompiledAlbumRule::RatingRange(value.unwrap_or(1), 5),
                RatingOperator::AtMost => CompiledAlbumRule::RatingRange(1, value.unwrap_or(5)),
            },
            AlbumRule::Favorite { value } => CompiledAlbumRule::Favorite(*value),
            AlbumRule::Artist { op, artist_id } => CompiledAlbumRule::Artist(
                *op == MembershipOperator::Is,
                artist_map
                    .get(artist_id)
                    .cloned()
                    .unwrap_or_else(|| artist_id.clone()),
            ),
            AlbumRule::Genre { op, value } => {
                CompiledAlbumRule::Genre(*op == MembershipOperator::Is, fold_text(value))
            }
            AlbumRule::Year {
                op,
                value,
                min,
                max,
            } => {
                let (s1, s2) = album_year_bounds(*op, *value, *min, *max);
                CompiledAlbumRule::Year(s1, s2)
            }
        })
        .collect()
}

fn probe_album_arm(conn: &Connection, user_id: &str, arm: &AlbumSeedArm) -> rusqlite::Result<u64> {
    let (sql_text, binds) = match arm {
        AlbumSeedArm::Favorite => (
            albums_sql::album_seed_probe(AlbumSeedProbe::Favorite),
            vec![Value::Text(user_id.to_owned())],
        ),
        AlbumSeedArm::Rating { low, high } => (
            albums_sql::album_seed_probe(AlbumSeedProbe::Rating),
            vec![
                Value::Text(user_id.to_owned()),
                Value::Integer(i64::from(*low)),
                Value::Integer(i64::from(*high)),
            ],
        ),
        AlbumSeedArm::Artist(id) => (
            albums_sql::album_seed_probe(AlbumSeedProbe::Artist),
            vec![Value::Text(id.clone()), Value::Text(id.clone())],
        ),
        AlbumSeedArm::Genre(folded) => (
            albums_sql::album_seed_probe(AlbumSeedProbe::Genre),
            vec![Value::Text(folded.clone())],
        ),
        AlbumSeedArm::Year { s1, s2 } => (
            albums_sql::album_seed_probe(AlbumSeedProbe::Year),
            vec![Value::Text(s1.clone()), Value::Text(s2.clone())],
        ),
    };
    scalar::<i64>(conn, &sql_text, &binds).map(unsigned)
}

/// Resolve artists, probe positive album seed arms (`LIMIT 5001`), and pick
/// `Empty`, `Seeded`, or `Catalog`.
pub(crate) fn plan_album_rules(
    conn: &Connection,
    user_id: &str,
    group: &AlbumRuleGroup,
    effective_favorites: bool,
) -> rusqlite::Result<AlbumSmartPlan> {
    let artist_map = resolve_album_artist_ids(conn, group)?;
    let compiled = compile_album_rules(group, &artist_map);
    match group.mode {
        RuleMatch::All => plan_all(conn, user_id, compiled, effective_favorites),
        RuleMatch::Any => plan_any(conn, user_id, compiled, effective_favorites),
    }
}

fn plan_all(
    conn: &Connection,
    user_id: &str,
    compiled: Vec<CompiledAlbumRule>,
    effective_favorites: bool,
) -> rusqlite::Result<AlbumSmartPlan> {
    let mut candidates: Vec<(Option<usize>, AlbumSeedArm)> = Vec::new();
    let mut has_fav_true = false;
    for (idx, rule) in compiled.iter().enumerate() {
        if let Some(arm) = rule.positive_arm() {
            has_fav_true |= arm == AlbumSeedArm::Favorite;
            candidates.push((Some(idx), arm));
        }
    }
    if effective_favorites && !has_fav_true {
        candidates.push((None, AlbumSeedArm::Favorite));
    }
    if candidates.is_empty() {
        return Ok(AlbumSmartPlan::Catalog {
            mode: MatchMode::All,
            residual_json: encode_residuals(&compiled),
        });
    }
    let mut best: Option<(u64, Option<usize>, AlbumSeedArm)> = None;
    for (rule_idx, arm) in candidates {
        let n = probe_album_arm(conn, user_id, &arm)?;
        if n == 0 {
            return Ok(AlbumSmartPlan::Empty);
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
        let chosen_is_fav = chosen_arm == AlbumSeedArm::Favorite;
        let mut residuals: Vec<CompiledAlbumRule> = compiled
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| Some(*idx) != chosen_idx)
            .map(|(_, rule)| rule)
            .collect();
        if effective_favorites && !chosen_is_fav {
            residuals.push(CompiledAlbumRule::Favorite(true));
        }
        return Ok(AlbumSmartPlan::Seeded {
            mode: MatchMode::All,
            seed: AlbumSeedBinds::from_arm(chosen_arm),
            residual_json: encode_residuals(&residuals),
        });
    }
    Ok(AlbumSmartPlan::Catalog {
        mode: MatchMode::All,
        residual_json: encode_residuals(&compiled),
    })
}

fn plan_any(
    conn: &Connection,
    user_id: &str,
    compiled: Vec<CompiledAlbumRule>,
    effective_favorites: bool,
) -> rusqlite::Result<AlbumSmartPlan> {
    if effective_favorites {
        let fav_n = probe_album_arm(conn, user_id, &AlbumSeedArm::Favorite)?;
        if fav_n == 0 {
            return Ok(AlbumSmartPlan::Empty);
        }
        if fav_n <= SEED_CAP {
            return Ok(AlbumSmartPlan::Seeded {
                mode: MatchMode::Any,
                seed: AlbumSeedBinds::from_arm(AlbumSeedArm::Favorite),
                residual_json: encode_residuals(&compiled),
            });
        }
        return Ok(AlbumSmartPlan::Catalog {
            mode: MatchMode::Any,
            residual_json: encode_residuals(&compiled),
        });
    }
    if let Some(arms) = compiled
        .iter()
        .map(CompiledAlbumRule::positive_arm)
        .collect::<Option<Vec<_>>>()
    {
        let mut sum: u64 = 0;
        let mut seed = AlbumSeedBinds::default();
        for arm in arms {
            sum = sum.saturating_add(probe_album_arm(conn, user_id, &arm)?);
            if sum > SEED_CAP {
                return Ok(AlbumSmartPlan::Catalog {
                    mode: MatchMode::Any,
                    residual_json: encode_residuals(&compiled),
                });
            }
            seed.push(arm);
        }
        return Ok(if sum == 0 {
            AlbumSmartPlan::Empty
        } else {
            AlbumSmartPlan::Seeded {
                mode: MatchMode::Any,
                seed,
                residual_json: "[]".to_owned(),
            }
        });
    }
    Ok(AlbumSmartPlan::Catalog {
        mode: MatchMode::Any,
        residual_json: encode_residuals(&compiled),
    })
}

fn seeded_cte_binds(user_id: &str, seed: &AlbumSeedBinds, residual_json: &str) -> Vec<Value> {
    let artists_json = serde_json::to_string(&seed.artists).unwrap_or_else(|_| "[]".to_owned());
    vec![
        Value::Integer(i64::from(seed.fav)),
        Value::Text(user_id.to_owned()),
        Value::Text(serde_json::to_string(&seed.ratings).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(user_id.to_owned()),
        Value::Text(artists_json.clone()),
        Value::Text(artists_json),
        Value::Text(serde_json::to_string(&seed.genres).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.years).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(residual_json.to_owned()),
    ]
}

fn build_walk_binds(
    plan: &AlbumSmartPlan,
    user_id: &str,
    sort: AlbumSort,
    seed_u32: u32,
    effective_favorites: bool,
    filter_values: &[Value],
) -> Vec<Value> {
    let mut values = Vec::new();
    match plan {
        AlbumSmartPlan::Empty => {}
        AlbumSmartPlan::Seeded {
            seed,
            residual_json,
            ..
        } => {
            values.extend(seeded_cte_binds(user_id, seed, residual_json));
            if sort == AlbumSort::Favorited {
                values.push(Value::Text(user_id.to_owned()));
            }
            if sort == AlbumSort::Random {
                values.extend(base_sql::shuffle_values(seed_u32));
            }
            values.extend(filter_values.iter().cloned());
            values.extend(residual_pred_binds(user_id));
        }
        AlbumSmartPlan::Catalog { residual_json, .. } => {
            values.push(Value::Text(residual_json.clone()));
            if sort == AlbumSort::Favorited {
                values.push(Value::Text(user_id.to_owned()));
            }
            if sort == AlbumSort::Random {
                values.extend(base_sql::shuffle_values(seed_u32));
            }
            values.extend(filter_values.iter().cloned());
            if sort != AlbumSort::Favorited {
                values.extend(effective_fav_binds(user_id, effective_favorites));
            }
            values.extend(residual_pred_binds(user_id));
        }
    }
    values
}

/// How a page of `filter` in `sort` order walks its index. For format-only
/// filters, uses the warm `library.albums.formats` memo share (or 0.5 when
/// cold) so common formats like FLAC keep the index walk instead of sorting all
/// member albums.
fn walked(
    filter: &AlbumFilter,
    counted: &Counted,
    seen: &Seen,
    memo: &CatalogMemo,
    sort: AlbumSort,
    reach: u64,
) -> Walked {
    use AlbumField::{
        Artist, Decade, Favorites, Formats, Genre, Lossless, MinTracks, Missing, Q, Rating,
        YearFrom, YearTo,
    };
    let toolbar = counted.toolbar;
    let narrow = toolbar.any(&[Q, Artist, Rating, Missing, Favorites]);
    let other_broad = toolbar.any(&[Genre, Decade, YearFrom, YearTo, Lossless, MinTracks])
        || !counted.group.rules.is_empty();
    let format_only = !narrow && !other_broad && toolbar.any(&[Formats]);
    let kept = if narrow {
        0.0
    } else if format_only {
        seen.revision()
            .and_then(|rev| memo.recall_tallies(rev, "library.albums.formats"))
            .and_then(|tallies| {
                let total: u64 = tallies.iter().map(|t| t.first).sum();
                if total == 0 {
                    return None;
                }
                let matched: u64 = tallies
                    .iter()
                    .filter(|t| {
                        filter
                            .formats
                            .iter()
                            .any(|f| f.eq_ignore_ascii_case(&t.key))
                    })
                    .map(|t| t.first)
                    .sum();
                let kept_count = if filter.without_formats {
                    total.saturating_sub(matched)
                } else {
                    matched
                };
                Some((kept_count as f64 / total as f64).clamp(0.01, 1.0))
            })
            .unwrap_or(0.5)
    } else if other_broad {
        FILTER_KEEPS
    } else {
        1.0
    };
    Walked {
        reach,
        indexed: match sort {
            AlbumSort::Name | AlbumSort::DateAdded | AlbumSort::Rediscover | AlbumSort::Year => {
                true
            }
            // Hearts drive their own order, and no index holds the rest.
            AlbumSort::Artist
            | AlbumSort::Random
            | AlbumSort::Favorited
            | AlbumSort::ServerPlays => false,
        },
        kept,
    }
}

/// A key page's row as its album id, the last key column, and its key.
fn keyed_id(width: usize) -> impl Fn(&Row<'_>) -> rusqlite::Result<(String, Vec<Value>)> {
    move |row| {
        let key = key_of(row, width)?;
        Ok((row.get(width - 1)?, key))
    }
}

/// One album list's filter as a total reads it.
#[derive(Clone)]
struct Counted {
    user_id: String,
    group: AlbumRuleGroup,
    effective_favorites: bool,
    toolbar: Toolbar<AlbumField>,
    filter_values: Vec<Value>,
}

/// An album list's toolbar filters.
#[derive(Debug, Clone, Copy)]
enum AlbumField {
    Missing,
    Q,
    Artist,
    Decade,
    Genre,
    YearFrom,
    YearTo,
    Lossless,
    Formats,
    MinTracks,
    Rating,
    Favorites,
}

impl From<AlbumField> for u32 {
    fn from(field: AlbumField) -> Self {
        1 << field as u32
    }
}

/// The toolbar filters `filter` sets, `favorites` standing for its hearts.
fn album_toolbar(filter: &AlbumFilter, favorites: bool) -> Toolbar<AlbumField> {
    // `without_formats` and `tracks_below` only read `formats` and
    // `min_tracks`, `favorites_of` is in `favorites`, and the rules are
    // their own plan.
    let AlbumFilter {
        missing_album_ids,
        q,
        artist_id,
        decade,
        genre,
        year_from,
        year_to,
        lossless,
        formats,
        without_formats: _,
        min_tracks,
        tracks_below: _,
        rating,
        favorites_of: _,
        rules: _,
    } = filter;
    Toolbar::of([
        (AlbumField::Missing, missing_album_ids.is_some()),
        (AlbumField::Q, q.is_some()),
        (AlbumField::Artist, artist_id.is_some()),
        (AlbumField::Decade, decade.is_some()),
        (AlbumField::Genre, genre.is_some()),
        (AlbumField::YearFrom, year_from.is_some()),
        (AlbumField::YearTo, year_to.is_some()),
        (AlbumField::Lossless, lossless.is_some()),
        (AlbumField::Formats, !formats.is_empty()),
        (AlbumField::MinTracks, min_tracks.is_some()),
        (AlbumField::Rating, rating.is_some()),
        (AlbumField::Favorites, favorites),
    ])
}

impl Counted {
    /// `filter` as caller `user_id`'s totals read it, and whether hearts or
    /// ratings make them theirs alone. The missing-tracks list moves with
    /// release documents, not the revision, so its totals are never kept.
    fn of(user_id: &str, filter: &AlbumFilter, sort: AlbumSort) -> (Self, bool) {
        let rules = filter.rules.clone().unwrap_or_else(|| AlbumRulesFilter {
            user_id: user_id.to_owned(),
            group: AlbumRuleGroup::default(),
        });
        let effective_favorites = filter.favorites_of.is_some() || sort == AlbumSort::Favorited;
        let personal = effective_favorites
            || filter.rating.is_some()
            || filter.missing_album_ids.is_some()
            || rules.group.is_personal();
        let counted = Self {
            user_id: rules.user_id,
            group: rules.group,
            effective_favorites,
            toolbar: album_toolbar(filter, effective_favorites),
            filter_values: album_filter_values(filter),
        };
        (counted, personal)
    }

    fn plan(&self, conn: &Connection) -> rusqlite::Result<AlbumSmartPlan> {
        plan_album_rules(conn, &self.user_id, &self.group, self.effective_favorites)
    }

    /// How many of `lead`'s albums match.
    fn count(&self, conn: &Connection, seen: &Seen, lead: ViewLead) -> rusqlite::Result<u64> {
        let plan = self.plan(conn)?;
        self.count_planned(conn, seen, lead, plan)
    }

    /// [`Counted::count`] by a plan already made.
    fn count_planned(
        &self,
        conn: &Connection,
        seen: &Seen,
        lead: ViewLead,
        plan: AlbumSmartPlan,
    ) -> rusqlite::Result<u64> {
        let user_id = &self.user_id;
        let (mut values, text) = match plan {
            AlbumSmartPlan::Empty => return Ok(0),
            AlbumSmartPlan::Seeded {
                mode,
                seed,
                residual_json,
            } => {
                let mut values = seeded_cte_binds(user_id, &seed, &residual_json);
                values.extend(self.filter_values.iter().cloned());
                (
                    values,
                    albums_sql::smart_album_seeded_count(mode, lead.rule()),
                )
            }
            AlbumSmartPlan::Catalog {
                mode,
                residual_json,
            } => {
                if self.group.rules.is_empty() && !self.effective_favorites {
                    if self.toolbar.is_empty() {
                        if lead == ViewLead::Everything && !seen.is_everything() {
                            if let Some(albums) = seen.size_albums() {
                                return Ok(albums);
                            }
                        } else if let Some(count_lead) = ViewCountLead::from_lead(lead) {
                            let text = crate::local::view::sql::view_album_count(count_lead);
                            return seen.scalar::<i64>(conn, &text, &[]).map(unsigned);
                        }
                    } else if lead == ViewLead::Everything {
                        return scalar::<i64>(
                            conn,
                            base_sql::ALBUM_COUNT.text(),
                            &self.filter_values,
                        )
                        .map(unsigned);
                    } else if let Some(lean_lead) = seen.page_lead(lead) {
                        let text =
                            crate::local::view::sql::view_album_filtered_count(lean_lead, false);
                        return seen
                            .scalar::<i64>(conn, &text, &self.filter_values)
                            .map(unsigned);
                    }
                }
                let mut values = vec![Value::Text(residual_json)];
                values.extend(self.filter_values.iter().cloned());
                values.extend(effective_fav_binds(user_id, self.effective_favorites));
                (values, albums_sql::smart_album_catalog_count(mode, lead))
            }
        };
        values.extend(residual_pred_binds(user_id));
        seen.scalar::<i64>(conn, &text, &values).map(unsigned)
    }

    /// How many of them each letter files in `sort` order.
    fn letters(
        &self,
        conn: &Connection,
        seen: &Seen,
        lead: ViewLead,
        sort: AlbumSort,
    ) -> rusqlite::Result<Vec<u64>> {
        if lead == ViewLead::Everything && self.group.rules.is_empty() {
            let mut values: Vec<Value> = if self.effective_favorites {
                vec![Value::Text(self.user_id.clone())]
            } else {
                Vec::new()
            };
            values.extend(self.filter_values.iter().cloned());
            values.push(every_row());
            let text = base_sql::album_letters(sort, self.effective_favorites);
            return rows(conn, &text, &values, base_sql::LetterCount::read)
                .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))));
        }
        if self.toolbar.is_empty()
            && self.group.rules.is_empty()
            && let Some(count_lead) = ViewCountLead::from_lead(lead)
            && let Some(letter_sort) = ViewAlbumLetterSort::from_sort(sort)
        {
            let text = crate::local::view::sql::view_album_letters(letter_sort, count_lead);
            return seen
                .rows(conn, &text, &[], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })
                .map(fold_letter_counts);
        }
        let plan = self.plan(conn)?;
        let Some((seeded, mode)) = plan.active_dispatch() else {
            return Ok(vec![0; LETTERS]);
        };
        let mut values = build_walk_binds(
            &plan,
            &self.user_id,
            sort,
            0,
            self.effective_favorites,
            &self.filter_values,
        );
        values.push(every_row());
        let text = if seeded {
            albums_sql::smart_album_seeded_letters(mode, sort, lead.rule())
        } else {
            albums_sql::smart_album_catalog_letters(mode, sort, lead)
        };
        seen.rows(conn, &text, &values, SmartAlbumLetterCount::read)
            .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))))
    }
}

/// The key an album total is remembered under. With no rules it is the
/// plain list's, so a narrowed list takes its part from the total
/// everyone's list already counted. Whichever fills it answers for both:
/// `ALBUM_COUNT` and the letters there must count every filter as
/// `smart_album_catalog_count` and its letters do with the `Everything`
/// lead.
fn total_key(
    list: &str,
    filter: &AlbumFilter,
    group: &AlbumRuleGroup,
    sort: Option<AlbumSort>,
) -> String {
    if group.rules.is_empty() {
        return match sort {
            Some(sort) => format!("{list} {sort:?} {filter:?}"),
            None => format!("{list} {filter:?}"),
        };
    }
    format!(
        "smart {list} sort={sort:?} q={:?} artist={:?} decade={:?} genre={:?} year_from={:?} year_to={:?} lossless={:?} formats={:?} without={} min_tracks={:?} below={} rules={}",
        filter.q,
        filter.artist_id,
        filter.decade,
        filter.genre,
        filter.year_from,
        filter.year_to,
        filter.lossless,
        filter.formats,
        filter.without_formats,
        filter.min_tracks,
        filter.tracks_below,
        group.canonical_json(),
    )
}

/// One page of owned albums the view keeps inside an already-open WAL snapshot,
/// filtered by the filter's smart [`AlbumRuleGroup`] when present.
#[allow(clippy::too_many_arguments)]
pub(crate) fn list_smart_albums_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    user_id: &str,
    filter: &AlbumFilter,
    sort: AlbumSort,
    descending: bool,
    limit: u64,
    after: &After,
) -> rusqlite::Result<KeyedPage<AlbumRecord>> {
    if seen.is_empty() {
        return Ok(KeyedPage {
            items: Vec::new(),
            total: 0,
            next: None,
        });
    }
    let (read, personal) = Counted::of(user_id, filter, sort);
    let keys = base_sql::album_keys(sort, descending);
    let width = keys.len();
    // Lean favorites path: skips `plan_album_rules` probe, 5-way seed UNION,
    // and 30-bind `ALBUM_FILTER` when only the favorites filter is active.
    if !seen.is_everything()
        && read.group.rules.is_empty()
        && read.toolbar.only(AlbumField::Favorites)
        && after.offset == 0
        && let Some(fav_sort) = ViewFavAlbumSort::from_sort(sort)
    {
        let after_cursor = after.key.is_some();
        let shape = ViewPageShape {
            descending,
            after_cursor,
        };
        let rule = seen.walk_rule(false);
        let mut binds = vec![Value::Text(read.user_id.clone())];
        if let Some(key) = &after.key {
            binds.extend(base_sql::after_values(&keys, key));
        }
        binds.push(one_past(limit));
        let page_sql = crate::local::view::sql::view_favorite_album_page(fav_sort, shape, rule);
        let keyed = seen.rows(conn, &page_sql, &binds, keyed_id(width))?;
        let (ids, next) = split_page(keyed, limit);
        let items = albums_by_id_on_conn(conn, &ids)?;
        let total = if !after_cursor && next.is_none() {
            items.len() as u64
        } else {
            let count_sql = crate::local::view::sql::view_favorite_album_count(rule);
            unsigned(seen.scalar::<i64>(conn, &count_sql, &[Value::Text(read.user_id)])?)
        };
        return Ok(KeyedPage { items, total, next });
    }
    // Lean missing-tracks path: drives directly from the JSON id list via PK
    // lookups instead of walking every album in the catalog.
    if !seen.is_everything()
        && read.group.rules.is_empty()
        && read.toolbar.only(AlbumField::Missing)
        && after.offset == 0
        && let Some(missing_json) = filter.missing_album_ids.as_ref()
        && let Some(lean_sort) = ViewAlbumSort::from_sort(sort)
    {
        let after_cursor = after.key.is_some();
        let shape = ViewPageShape {
            descending,
            after_cursor,
        };
        let rule = seen.walk_rule(true);
        let mut binds = vec![Value::Text(missing_json.clone())];
        if let Some(key) = &after.key {
            binds.extend(base_sql::after_values(&keys, key));
        }
        binds.push(one_past(limit));
        let page_sql = crate::local::view::sql::view_album_missing_page(lean_sort, shape, rule);
        let keyed = seen.rows(conn, &page_sql, &binds, keyed_id(width))?;
        let (ids, next) = split_page(keyed, limit);
        let items = albums_by_id_on_conn(conn, &ids)?;
        let total = if !after_cursor && next.is_none() {
            items.len() as u64
        } else {
            let count_sql = crate::local::view::sql::view_album_missing_count(rule);
            unsigned(seen.scalar::<i64>(conn, &count_sql, &[Value::Text(missing_json.clone())])?)
        };
        return Ok(KeyedPage { items, total, next });
    }
    let walked = walked(
        filter,
        &read,
        seen,
        memo,
        sort,
        after.offset.saturating_add(limit),
    );
    let plan = read.plan(conn)?;
    let Some((seeded, mode)) = plan.active_dispatch() else {
        return Ok(KeyedPage {
            items: Vec::new(),
            total: 0,
            next: None,
        });
    };
    let covered = matches!(sort, AlbumSort::Year | AlbumSort::DateAdded);
    let (lead, _) = seen.album_page(walked, covered);
    let lean_sort = if !seeded && !seen.is_everything() && read.group.rules.is_empty() {
        ViewAlbumSort::from_sort(sort)
    } else {
        None
    };
    let lean = if read.toolbar.is_empty() {
        lean_sort.zip(seen.page_lead(lead))
    } else {
        None
    };
    let lean_format = if !seeded
        && !seen.is_everything()
        && read.group.rules.is_empty()
        && sort == AlbumSort::Name
        && read.toolbar.only(AlbumField::Formats)
    {
        seen.page_lead(lead)
    } else {
        None
    };
    let lean_q = if lean.is_none()
        && lean_format.is_none()
        && read.toolbar.only(AlbumField::Q)
        && let Some(ls) = lean_sort
    {
        seen.page_lead(lead).map(|pl| (ls, pl))
    } else {
        None
    };
    let lean_filtered = if lean.is_none()
        && lean_format.is_none()
        && lean_q.is_none()
        && !read
            .toolbar
            .any(&[AlbumField::Favorites, AlbumField::Artist])
        && let Some(ls) = lean_sort
    {
        seen.page_lead(lead).map(|pl| (ls, pl))
    } else {
        None
    };
    let lean_overfetch = if !seeded
        && !seen.is_everything()
        && read.group.rules.is_empty()
        && read.toolbar.is_empty()
        && seen.high_share()
        && seen.rule() != ViewRule::Nobody
    {
        match sort {
            AlbumSort::Artist => Some((ViewOverfetchAlbumSort::Artist, seen.walk_rule(false))),
            AlbumSort::Random => Some((ViewOverfetchAlbumSort::Random, seen.walk_rule(false))),
            _ => None,
        }
    } else {
        None
    };
    let walk = || {
        build_walk_binds(
            &plan,
            &read.user_id,
            sort,
            after.seed,
            read.effective_favorites,
            &read.filter_values,
        )
    };
    // Single-statement few-removal album offset page: skips `ALBUM_CATALOG_WITH`
    // and `ALBUM_FILTER` over the offset walk.
    let (ids, next) = if after.key.is_none()
        && after.offset > 0
        && read.toolbar.is_empty()
        && seen.is_few_removed()
        && let Some(ls) = lean_sort
    {
        let page_sql = crate::local::view::sql::view_album_few_removed_offset_page(
            ls,
            descending,
            ViewFewRemoved::WalkWholeNotIn,
        );
        let binds = [count(after.offset), one_past(limit)];
        let keyed = seen.rows(conn, &page_sql, &binds, keyed_id(width))?;
        split_page(keyed, limit)
    } else {
        let start = if let Some(key) = &after.key {
            Start::After(key.clone())
        } else if after.offset == 0 {
            Start::Top
        } else {
            let key_sql = if seeded {
                let rule = lead.rule();
                albums_sql::smart_album_seeded_key_at(mode, sort, descending, rule)
            } else {
                albums_sql::smart_album_catalog_key_at(mode, sort, descending, lead)
            };
            let mut key_binds = walk();
            key_binds.extend([count(1), count(after.offset - 1)]);
            seen.rows(conn, &key_sql, &key_binds, |row| key_of(row, width))?
                .into_iter()
                .next()
                .map_or(Start::PastEnd, Start::After)
        };
        match start {
            Start::PastEnd => (Vec::new(), None),
            Start::Top | Start::After(_) => {
                let after_cursor = matches!(start, Start::After(_));
                let shape = ViewPageShape {
                    descending,
                    after_cursor,
                };
                let overfetched = if let Some((ov_sort, walk_rule)) = lean_overfetch {
                    let cap = limit.saturating_add(1).saturating_mul(2).max(limit + 64);
                    let mut binds = Vec::new();
                    if ov_sort == ViewOverfetchAlbumSort::Random {
                        binds.extend(base_sql::shuffle_values(after.seed));
                    }
                    if let Start::After(key) = &start {
                        binds.extend(base_sql::after_values(&keys, key));
                    }
                    binds.push(count(cap));
                    binds.push(one_past(limit));
                    let sql_text = crate::local::view::sql::view_album_overfetch_page(
                        ov_sort, shape, walk_rule,
                    );
                    let keyed = seen.rows(conn, &sql_text, &binds, keyed_id(width))?;
                    (keyed.len() as u64 > limit).then(|| split_page(keyed, limit))
                } else {
                    None
                };
                if let Some(page) = overfetched {
                    page
                } else {
                    let (page_sql, page_binds) = if let Some((lean_sort, lean_lead)) = lean {
                        let mut binds = Vec::new();
                        if let Start::After(key) = &start {
                            binds.extend(base_sql::after_values(&keys, key));
                        }
                        binds.push(one_past(limit));
                        (
                            crate::local::view::sql::view_album_page(lean_sort, shape, lean_lead),
                            binds,
                        )
                    } else if let Some(lean_lead) = lean_format {
                        let (matcher, bind_val) = if filter.formats.len() == 1 {
                            let single = filter.formats[0].trim().to_ascii_lowercase();
                            let m = if filter.without_formats {
                                crate::local::view::sql::ViewFormatMatch::NotEqual
                            } else {
                                crate::local::view::sql::ViewFormatMatch::Equal
                            };
                            (m, single)
                        } else {
                            let wrapped = format!(
                                ",{},",
                                filter
                                    .formats
                                    .iter()
                                    .map(|f| f.trim().to_ascii_lowercase())
                                    .collect::<Vec<_>>()
                                    .join(",")
                            );
                            let m = if filter.without_formats {
                                crate::local::view::sql::ViewFormatMatch::NotInList
                            } else {
                                crate::local::view::sql::ViewFormatMatch::InList
                            };
                            (m, wrapped)
                        };
                        let mut binds = vec![Value::Text(bind_val)];
                        if let Start::After(key) = &start {
                            binds.extend(base_sql::after_values(&keys, key));
                        }
                        binds.push(one_past(limit));
                        (
                            crate::local::view::sql::view_album_format_page(
                                shape, lean_lead, matcher,
                            ),
                            binds,
                        )
                    } else if let Some((ls, lean_lead)) = lean_q {
                        let pattern = read.filter_values[0].clone();
                        let mut binds = vec![pattern.clone(), pattern];
                        if let Start::After(key) = &start {
                            binds.extend(base_sql::after_values(&keys, key));
                        }
                        binds.push(one_past(limit));
                        (
                            crate::local::view::sql::view_album_q_page(ls, shape, lean_lead),
                            binds,
                        )
                    } else if let Some((ls, mut lean_lead)) = lean_filtered {
                        let genre_exists = match filter.genre.as_deref() {
                            Some(genre)
                                if matches!(
                                    lean_lead,
                                    crate::local::view::sql::ViewPageLead::Members
                                        | crate::local::view::sql::ViewPageLead::Removed
                                ) =>
                            {
                                let folded = droppedneedle_kernel::db::fold_text(genre.trim());
                                let tracks = crate::local::rules::eval::genre_track_count(
                                    conn, memo, &folded,
                                )?;
                                let about = seen.about_tracks();
                                if about <= 5_000
                                    && (tracks > crate::local::rules::plan::SEED_CAP
                                        || tracks > about)
                                {
                                    true
                                } else {
                                    // Large `Members` sets (>500 albums) against a common genre
                                    // beat temp-sorting all member albums by walking the sort
                                    // index with the shared `a.id IN (local_track_genres)` set.
                                    if lean_lead == crate::local::view::sql::ViewPageLead::Members
                                        && tracks > crate::local::rules::plan::SEED_CAP
                                        && let Some(walk_lead) = seen.page_lead(ViewLead::Walk)
                                    {
                                        lean_lead = walk_lead;
                                    }
                                    false
                                }
                            }
                            _ => false,
                        };
                        let mut binds = read.filter_values.clone();
                        if let Start::After(key) = &start {
                            binds.extend(base_sql::after_values(&keys, key));
                        }
                        binds.push(one_past(limit));
                        (
                            crate::local::view::sql::view_album_filtered_page(
                                ls,
                                shape,
                                lean_lead,
                                genre_exists,
                            ),
                            binds,
                        )
                    } else {
                        let smart_shape = SmartAlbumShape {
                            mode,
                            descending,
                            after_cursor,
                        };
                        let mut binds = walk();
                        if let Start::After(key) = &start {
                            binds.extend(base_sql::after_values(&keys, key));
                        }
                        binds.push(one_past(limit));
                        let sql_text = if seeded {
                            albums_sql::smart_album_seeded_page(sort, smart_shape, lead.rule())
                        } else {
                            albums_sql::smart_album_catalog_page(sort, smart_shape, lead)
                        };
                        (sql_text, binds)
                    };
                    let keyed = seen.rows(conn, &page_sql, &page_binds, keyed_id(width))?;
                    split_page(keyed, limit)
                }
            }
        }
    };
    let items = albums_by_id_on_conn(conn, &ids)?;
    let total =
        if !seen.is_everything() && after.key.is_none() && after.offset == 0 && next.is_none() {
            items.len() as u64
        } else if personal
            && filter.missing_album_ids.is_some()
            && read.group.rules.is_empty()
            && !read.effective_favorites
            && let Some(count_lead) = seen.page_lead(match seen.rule() {
                ViewRule::Mine if lead != ViewLead::Members => ViewLead::Walk,
                ViewRule::NotMine if lead != ViewLead::Removed => ViewLead::Rest,
                _ => lead,
            })
        {
            // Missing-tracks filters count in one pass (from the small member/removed
            // set or via the JSON id list) instead of subtracting from `Everything`.
            let text = crate::local::view::sql::view_album_filtered_count(count_lead, false);
            unsigned(seen.scalar::<i64>(conn, &text, &read.filter_values)?)
        } else if personal {
            seen.total(conn, |conn, seen, lead| {
                read.count_planned(conn, seen, lead, plan.clone())
            })?
        } else {
            let key = total_key("albums", filter, &read.group, None);
            let totals = seen.totals_on_conn(conn, memo, &key, false, |conn, seen, lead| {
                Ok(vec![read.count(conn, seen, lead)?])
            })?;
            first_total(&totals)
        };
    Ok(KeyedPage { items, total, next })
}

/// How many albums the view keeps inside an already-open WAL snapshot.
pub(crate) fn seen_album_count_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
) -> rusqlite::Result<u64> {
    if seen.is_empty() {
        return Ok(0);
    }
    let filter = AlbumFilter::default();
    let (counted, _) = Counted::of("", &filter, AlbumSort::Name);
    let key = total_key("albums", &filter, &counted.group, None);
    let totals = seen.totals_on_conn(conn, memo, &key, false, |conn, seen, lead| {
        Ok(vec![counted.count(conn, seen, lead)?])
    })?;
    Ok(first_total(&totals))
}

/// Letter index counts for the albums [`list_smart_albums_on_conn`] lists,
/// inside an already-open WAL snapshot.
pub(crate) fn smart_album_letters_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    user_id: &str,
    filter: &AlbumFilter,
    sort: AlbumSort,
) -> rusqlite::Result<Vec<u64>> {
    if seen.is_empty() {
        return Ok(vec![0; LETTERS]);
    }
    let (counted, personal) = Counted::of(user_id, filter, sort);
    let key = total_key("album letters", filter, &counted.group, Some(sort));
    seen.totals_on_conn(conn, memo, &key, personal, |conn, seen, lead| {
        counted.letters(conn, seen, lead, sort)
    })
}
