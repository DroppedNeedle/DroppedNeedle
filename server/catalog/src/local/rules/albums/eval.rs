//! Planner and SQLite execution for smart album filter rules.
//!
//! Resolves retired/alias artist ids in one batched `CURRENT_ARTISTS` query,
//! probes positive arms with `LIMIT 5001` (`SEED_CAP = 5,000`), and dispatches
//! static `sql!` queries from [`super::sql`] over a single WAL read
//! snapshot. Personal rule groups never touch shared `LocalCatalog::totals`.

use std::collections::HashMap;

use droppedneedle_kernel::db::fold_text;
use rusqlite::Connection;
use rusqlite::types::Value;
use serde::Serialize;

use super::super::eval::{effective_fav_binds, fold_letter_counts, residual_pred_binds};
use super::super::plan::{EARLY_STOP_SEED, RatingRangeJson, SEED_CAP, resolve_artists_on_conn};
use super::super::sql::MatchMode;
use super::super::{
    AlbumRule, AlbumRuleGroup, MAX_YEAR, MIN_YEAR, MembershipOperator, NumberRangeOperator,
    RatingOperator, RuleMatch,
};
use super::sql::{self as albums_sql, AlbumSeedProbe, SmartAlbumLetterCount, SmartAlbumShape};
use crate::local::sql as base_sql;
use crate::local::sqlite::{Start, album_filter_values, first_total, key_of, split_page};
use crate::local::store::{LocalCatalog, count, rows, scalar, unsigned};
use crate::local::stores::{
    After, AlbumFilter, AlbumRecord, AlbumRulesFilter, AlbumSort, KeyedPage, LETTERS, StoreError,
};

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

fn count_on_conn(
    conn: &Connection,
    plan: &AlbumSmartPlan,
    user_id: &str,
    effective_favorites: bool,
    filter_values: &[Value],
) -> rusqlite::Result<u64> {
    match plan {
        AlbumSmartPlan::Empty => Ok(0),
        AlbumSmartPlan::Seeded {
            mode,
            seed,
            residual_json,
        } => {
            let mut values = seeded_cte_binds(user_id, seed, residual_json);
            values.extend(filter_values.iter().cloned());
            values.extend(residual_pred_binds(user_id));
            let text = albums_sql::smart_album_seeded_count(*mode);
            scalar::<i64>(conn, &text, &values).map(unsigned)
        }
        AlbumSmartPlan::Catalog {
            mode,
            residual_json,
        } => {
            let mut values = vec![Value::Text(residual_json.clone())];
            values.extend(filter_values.iter().cloned());
            values.extend(effective_fav_binds(user_id, effective_favorites));
            values.extend(residual_pred_binds(user_id));
            let text = albums_sql::smart_album_catalog_count(*mode);
            scalar::<i64>(conn, &text, &values).map(unsigned)
        }
    }
}

fn non_personal_cache_key(
    prefix: &str,
    filter: &AlbumFilter,
    group: &AlbumRuleGroup,
    sort: Option<AlbumSort>,
) -> String {
    format!(
        "{prefix} sort={sort:?} q={:?} artist={:?} decade={:?} genre={:?} year_from={:?} year_to={:?} lossless={:?} formats={:?} without={} min_tracks={:?} below={} rules={}",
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

impl LocalCatalog {
    /// One page of owned albums filtered by a smart [`AlbumRuleGroup`].
    pub(crate) async fn list_smart_albums(
        &self,
        filter: &AlbumFilter,
        rules: &AlbumRulesFilter,
        sort: AlbumSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let effective_favorites = filter.favorites_of.is_some() || sort == AlbumSort::Favorited;
        let personal = effective_favorites
            || filter.rating.is_some()
            || filter.missing_album_ids.is_some()
            || rules.group.is_personal();
        let keys = base_sql::album_keys(sort, descending);
        let width = keys.len();
        let filter_values = album_filter_values(filter);
        let filter_values_page = filter_values.clone();
        let user_id = rules.user_id.clone();
        let group = rules.group.clone();
        let after_owned = after.clone();

        // Share one WAL read snapshot across artist resolution, seed probes,
        // offset key lookup, page key read, and personal total so they agree.
        let (ids, next, inline_total) = self
            .read("library.albums.smart_list", move |conn| {
                let plan = plan_album_rules(conn, &user_id, &group, effective_favorites)?;
                let Some((seeded, mode)) = plan.active_dispatch() else {
                    return Ok((Vec::new(), None, Some(0)));
                };
                let walk = build_walk_binds(
                    &plan,
                    &user_id,
                    sort,
                    after_owned.seed,
                    effective_favorites,
                    &filter_values_page,
                );
                let start = if let Some(key) = &after_owned.key {
                    Start::After(key.clone())
                } else if after_owned.offset == 0 {
                    Start::Top
                } else {
                    let key_sql = if seeded {
                        albums_sql::smart_album_seeded_key_at(mode, sort, descending)
                    } else {
                        albums_sql::smart_album_catalog_key_at(mode, sort, descending)
                    };
                    let mut key_binds = walk.clone();
                    key_binds.extend([count(1), count(after_owned.offset - 1)]);
                    rows(conn, &key_sql, &key_binds, |row| key_of(row, width))?
                        .into_iter()
                        .next()
                        .map_or(Start::PastEnd, Start::After)
                };
                let (ids, next) = match start {
                    Start::PastEnd => (Vec::new(), None),
                    Start::Top | Start::After(_) => {
                        let shape = SmartAlbumShape {
                            mode,
                            descending,
                            after_cursor: matches!(start, Start::After(_)),
                        };
                        let mut page_binds = walk;
                        if let Start::After(key) = &start {
                            page_binds.extend(base_sql::after_values(&keys, key));
                        }
                        page_binds.push(count(limit.saturating_add(1)));
                        let page_sql = if seeded {
                            albums_sql::smart_album_seeded_page(sort, shape)
                        } else {
                            albums_sql::smart_album_catalog_page(sort, shape)
                        };
                        let keyed = rows(conn, &page_sql, &page_binds, |row| {
                            let key = key_of(row, width)?;
                            let id: String = row.get(width - 1)?;
                            Ok((id, key))
                        })?;
                        split_page(keyed, limit)
                    }
                };
                let inline_total = if personal {
                    Some(count_on_conn(
                        conn,
                        &plan,
                        &user_id,
                        effective_favorites,
                        &filter_values_page,
                    )?)
                } else {
                    None
                };
                Ok((ids, next, inline_total))
            })
            .await?;

        let mut albums = self.albums_by_id(&ids).await?;
        let items = ids.iter().filter_map(|id| albums.remove(id)).collect();

        let total = if let Some(total) = inline_total {
            total
        } else {
            let cache_key = non_personal_cache_key("smart albums", filter, &rules.group, None);
            let user_id = rules.user_id.clone();
            let group = rules.group.clone();
            let totals = self
                .list_totals(
                    cache_key,
                    false,
                    "library.albums.smart_count",
                    move |conn| {
                        let plan = plan_album_rules(conn, &user_id, &group, false)?;
                        let total = count_on_conn(conn, &plan, &user_id, false, &filter_values)?;
                        Ok(vec![total])
                    },
                )
                .await?;
            first_total(&totals)
        };

        Ok(KeyedPage { items, total, next })
    }

    /// Letter index counts for owned albums filtered by a smart [`AlbumRuleGroup`].
    pub(crate) async fn smart_album_letters(
        &self,
        filter: &AlbumFilter,
        rules: &AlbumRulesFilter,
        sort: AlbumSort,
    ) -> Result<Vec<u64>, StoreError> {
        let effective_favorites = filter.favorites_of.is_some() || sort == AlbumSort::Favorited;
        let personal = effective_favorites
            || filter.rating.is_some()
            || filter.missing_album_ids.is_some()
            || rules.group.is_personal();
        let cache_key = if personal {
            String::new()
        } else {
            non_personal_cache_key("smart album letters", filter, &rules.group, Some(sort))
        };
        let filter_values = album_filter_values(filter);
        let user_id = rules.user_id.clone();
        let group = rules.group.clone();
        // Share one WAL read snapshot across artist resolution, seed probes,
        // and letter counts so they agree.
        self.list_totals(
            cache_key,
            personal,
            "library.albums.smart_letters",
            move |conn| {
                let plan = plan_album_rules(conn, &user_id, &group, effective_favorites)?;
                let Some((seeded, mode)) = plan.active_dispatch() else {
                    return Ok(vec![0; LETTERS]);
                };
                let mut values = build_walk_binds(
                    &plan,
                    &user_id,
                    sort,
                    0,
                    effective_favorites,
                    &filter_values,
                );
                values.push(Value::Integer(-1));
                let sql_text = if seeded {
                    albums_sql::smart_album_seeded_letters(mode, sort)
                } else {
                    albums_sql::smart_album_catalog_letters(mode, sort)
                };
                rows(conn, &sql_text, &values, SmartAlbumLetterCount::read)
                    .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))))
            },
        )
        .await
    }
}
