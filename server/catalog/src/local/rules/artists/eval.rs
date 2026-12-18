//! Planner and SQLite execution for smart artist filter rules.
//!
//! Probes positive favourite/rating arms (`LIMIT 5001`, `SEED_CAP = 5,000`) and
//! dispatches static `sql!` queries from [`super::sql`] over a single
//! WAL read snapshot per request. Personal rule groups never touch shared
//! `LocalCatalog::totals`. A list a person's view narrows runs here too, with
//! no rules when the request has none.

use rusqlite::Connection;
use rusqlite::types::Value;
use serde::Serialize;

use super::super::eval::{effective_fav_binds, fold_letter_counts, residual_pred_binds};
use super::super::plan::{EARLY_STOP_SEED, RatingRangeJson, SEED_CAP};
use super::super::sql::MatchMode;
use super::super::{ArtistRule, ArtistRuleGroup, RatingOperator, RuleMatch};
use super::sql::{
    self as artists_sql, ArtistSeedProbe, SmartArtistLetterCount, SmartArtistShape,
    SmartArtistTotalsRow, WebArtistScope,
};
use crate::local::sql as base_sql;
use crate::local::sqlite::{
    Start, hydrate_artists_on_conn, key_of, name_filter, rating_values, split_page,
};
use crate::local::store::{CatalogMemo, count, int, scalar, unsigned};
use crate::local::stores::{
    After, ArtistBounds, ArtistKeyedListing, ArtistRulesFilter, ArtistScope, ArtistSort, KeyedPage,
    LETTERS,
};
use crate::local::view::sql::{
    self as view_sql, ArtistTally, ViewArtistCountLead, ViewArtistCountSort, ViewFavArtistSort,
    ViewPageShape,
};
use crate::local::view::{Seen, every_row, one_past};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ArtistSeedArm {
    Favorite,
    Rating { low: u8, high: u8 },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ArtistSeedBinds {
    pub(crate) fav: bool,
    pub(crate) ratings: Vec<RatingRangeJson>,
}

impl ArtistSeedBinds {
    fn from_arm(arm: ArtistSeedArm) -> Self {
        let mut out = Self::default();
        out.push(arm);
        out
    }

    fn push(&mut self, arm: ArtistSeedArm) {
        match arm {
            ArtistSeedArm::Favorite => self.fav = true,
            ArtistSeedArm::Rating { low, high } => {
                let item = RatingRangeJson { n1: low, n2: high };
                if !self.ratings.contains(&item) {
                    self.ratings.push(item);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct ArtistResidualRuleJson {
    k: &'static str,
    op: &'static str,
    n1: i64,
    n2: i64,
}

#[derive(Debug, Clone)]
enum CompiledArtistRule {
    RatingRange(u8, u8),
    RatingUnrated,
    Favorite(bool),
}

impl CompiledArtistRule {
    fn positive_arm(&self) -> Option<ArtistSeedArm> {
        match self {
            Self::Favorite(true) => Some(ArtistSeedArm::Favorite),
            Self::RatingRange(low, high) => Some(ArtistSeedArm::Rating {
                low: *low,
                high: *high,
            }),
            Self::RatingUnrated | Self::Favorite(false) => None,
        }
    }

    fn to_residual_json(&self) -> ArtistResidualRuleJson {
        match self {
            Self::RatingRange(low, high) => ArtistResidualRuleJson {
                k: "rating",
                op: "range",
                n1: i64::from(*low),
                n2: i64::from(*high),
            },
            Self::RatingUnrated => ArtistResidualRuleJson {
                k: "rating",
                op: "is_unrated",
                n1: 0,
                n2: 0,
            },
            Self::Favorite(v) => ArtistResidualRuleJson {
                k: "favorite",
                op: "is",
                n1: i64::from(*v),
                n2: 0,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ArtistSmartPlan {
    Empty,
    Seeded {
        mode: MatchMode,
        seed: ArtistSeedBinds,
        residual_json: String,
    },
    Catalog {
        mode: MatchMode,
        residual_json: String,
    },
}

impl ArtistSmartPlan {
    fn active_dispatch(&self) -> Option<(bool, MatchMode)> {
        match self {
            Self::Empty => None,
            Self::Seeded { mode, .. } => Some((true, *mode)),
            Self::Catalog { mode, .. } => Some((false, *mode)),
        }
    }
}

fn encode_residuals(rules: &[CompiledArtistRule]) -> String {
    let items: Vec<ArtistResidualRuleJson> = rules
        .iter()
        .map(CompiledArtistRule::to_residual_json)
        .collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_owned())
}

fn compile_artist_rules(group: &ArtistRuleGroup) -> Vec<CompiledArtistRule> {
    group
        .rules
        .iter()
        .map(|rule| match rule {
            ArtistRule::Rating { op, value } => match op {
                RatingOperator::IsUnrated => CompiledArtistRule::RatingUnrated,
                RatingOperator::Is => {
                    let s = value.unwrap_or(1);
                    CompiledArtistRule::RatingRange(s, s)
                }
                RatingOperator::AtLeast => CompiledArtistRule::RatingRange(value.unwrap_or(1), 5),
                RatingOperator::AtMost => CompiledArtistRule::RatingRange(1, value.unwrap_or(5)),
            },
            ArtistRule::Favorite { value } => CompiledArtistRule::Favorite(*value),
        })
        .collect()
}

fn probe_artist_arm(
    conn: &Connection,
    user_id: &str,
    arm: &ArtistSeedArm,
) -> rusqlite::Result<u64> {
    let (sql_text, binds) = match arm {
        ArtistSeedArm::Favorite => (
            artists_sql::artist_seed_probe(ArtistSeedProbe::Favorite),
            vec![Value::Text(user_id.to_owned())],
        ),
        ArtistSeedArm::Rating { low, high } => (
            artists_sql::artist_seed_probe(ArtistSeedProbe::Rating),
            vec![
                Value::Text(user_id.to_owned()),
                Value::Integer(i64::from(*low)),
                Value::Integer(i64::from(*high)),
            ],
        ),
    };
    scalar::<i64>(conn, &sql_text, &binds).map(unsigned)
}

/// Probe positive artist seed arms (`LIMIT 5001`) and pick `Empty`, `Seeded`, or `Catalog`.
pub(crate) fn plan_artist_rules(
    conn: &Connection,
    user_id: &str,
    group: &ArtistRuleGroup,
    effective_favorites: bool,
) -> rusqlite::Result<ArtistSmartPlan> {
    let compiled = compile_artist_rules(group);
    match group.mode {
        RuleMatch::All => plan_all(conn, user_id, compiled, effective_favorites),
        RuleMatch::Any => plan_any(conn, user_id, compiled, effective_favorites),
    }
}

/// The plan of an artist list in `seen`. A narrowed one never seeds: its
/// artists are already counted from the view's albums, a table of their own
/// the rules read row by row.
fn plan_seen(
    conn: &Connection,
    seen: &Seen,
    user_id: &str,
    group: &ArtistRuleGroup,
    effective_favorites: bool,
) -> rusqlite::Result<ArtistSmartPlan> {
    if seen.is_everything() {
        return plan_artist_rules(conn, user_id, group, effective_favorites);
    }
    Ok(ArtistSmartPlan::Catalog {
        mode: match group.mode {
            RuleMatch::All => MatchMode::All,
            RuleMatch::Any => MatchMode::Any,
        },
        residual_json: encode_residuals(&compile_artist_rules(group)),
    })
}

fn plan_all(
    conn: &Connection,
    user_id: &str,
    compiled: Vec<CompiledArtistRule>,
    effective_favorites: bool,
) -> rusqlite::Result<ArtistSmartPlan> {
    let mut candidates: Vec<(Option<usize>, ArtistSeedArm)> = Vec::new();
    let mut has_fav_true = false;
    for (idx, rule) in compiled.iter().enumerate() {
        if let Some(arm) = rule.positive_arm() {
            has_fav_true |= arm == ArtistSeedArm::Favorite;
            candidates.push((Some(idx), arm));
        }
    }
    if effective_favorites && !has_fav_true {
        candidates.push((None, ArtistSeedArm::Favorite));
    }
    if candidates.is_empty() {
        return Ok(ArtistSmartPlan::Catalog {
            mode: MatchMode::All,
            residual_json: encode_residuals(&compiled),
        });
    }
    let mut best: Option<(u64, Option<usize>, ArtistSeedArm)> = None;
    for (rule_idx, arm) in candidates {
        let n = probe_artist_arm(conn, user_id, &arm)?;
        if n == 0 {
            return Ok(ArtistSmartPlan::Empty);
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
        let chosen_is_fav = chosen_arm == ArtistSeedArm::Favorite;
        let mut residuals: Vec<CompiledArtistRule> = compiled
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| Some(*idx) != chosen_idx)
            .map(|(_, rule)| rule)
            .collect();
        if effective_favorites && !chosen_is_fav {
            residuals.push(CompiledArtistRule::Favorite(true));
        }
        return Ok(ArtistSmartPlan::Seeded {
            mode: MatchMode::All,
            seed: ArtistSeedBinds::from_arm(chosen_arm),
            residual_json: encode_residuals(&residuals),
        });
    }
    Ok(ArtistSmartPlan::Catalog {
        mode: MatchMode::All,
        residual_json: encode_residuals(&compiled),
    })
}

fn plan_any(
    conn: &Connection,
    user_id: &str,
    compiled: Vec<CompiledArtistRule>,
    effective_favorites: bool,
) -> rusqlite::Result<ArtistSmartPlan> {
    if effective_favorites {
        let fav_n = probe_artist_arm(conn, user_id, &ArtistSeedArm::Favorite)?;
        if fav_n == 0 {
            return Ok(ArtistSmartPlan::Empty);
        }
        if fav_n <= SEED_CAP {
            return Ok(ArtistSmartPlan::Seeded {
                mode: MatchMode::Any,
                seed: ArtistSeedBinds::from_arm(ArtistSeedArm::Favorite),
                residual_json: encode_residuals(&compiled),
            });
        }
        return Ok(ArtistSmartPlan::Catalog {
            mode: MatchMode::Any,
            residual_json: encode_residuals(&compiled),
        });
    }
    if let Some(arms) = compiled
        .iter()
        .map(CompiledArtistRule::positive_arm)
        .collect::<Option<Vec<_>>>()
    {
        let mut sum: u64 = 0;
        let mut seed = ArtistSeedBinds::default();
        for arm in arms {
            sum = sum.saturating_add(probe_artist_arm(conn, user_id, &arm)?);
            if sum > SEED_CAP {
                return Ok(ArtistSmartPlan::Catalog {
                    mode: MatchMode::Any,
                    residual_json: encode_residuals(&compiled),
                });
            }
            seed.push(arm);
        }
        return Ok(if sum == 0 {
            ArtistSmartPlan::Empty
        } else {
            ArtistSmartPlan::Seeded {
                mode: MatchMode::Any,
                seed,
                residual_json: "[]".to_owned(),
            }
        });
    }
    Ok(ArtistSmartPlan::Catalog {
        mode: MatchMode::Any,
        residual_json: encode_residuals(&compiled),
    })
}

fn seeded_cte_binds(user_id: &str, seed: &ArtistSeedBinds, residual_json: &str) -> Vec<Value> {
    vec![
        Value::Integer(i64::from(seed.fav)),
        Value::Text(user_id.to_owned()),
        Value::Text(serde_json::to_string(&seed.ratings).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(user_id.to_owned()),
        Value::Text(residual_json.to_owned()),
    ]
}

fn min_tracks_binds(bounds: &ArtistBounds, scope: WebArtistScope) -> Vec<Value> {
    let place = bounds
        .min_tracks
        .map_or(0, |min| i64::from(min.saturating_sub(1)));
    let guard = int(bounds.min_tracks.map(i64::from));
    let dir = Value::Integer(i64::from(!bounds.below));
    match scope {
        WebArtistScope::AlbumArtists | WebArtistScope::Contributors => {
            vec![guard, Value::Integer(place), dir]
        }
        WebArtistScope::All => {
            vec![guard, Value::Integer(place), Value::Integer(place), dir]
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_walk_binds(
    plan: &ArtistSmartPlan,
    scope: WebArtistScope,
    user_id: &str,
    play_user_id: &str,
    sort: ArtistSort,
    effective_favorites: bool,
    q_values: &[Value],
    bounds: &ArtistBounds,
) -> Vec<Value> {
    let mut values = Vec::new();
    match plan {
        ArtistSmartPlan::Empty => {}
        ArtistSmartPlan::Seeded {
            seed,
            residual_json,
            ..
        } => {
            values.extend(seeded_cte_binds(user_id, seed, residual_json));
            if sort == ArtistSort::Favorited {
                values.push(Value::Text(user_id.to_owned()));
            }
            if sort == ArtistSort::MyPlays {
                values.push(Value::Text(play_user_id.to_owned()));
            }
            values.extend(q_values.iter().cloned());
            values.extend(min_tracks_binds(bounds, scope));
            values.extend(rating_values(bounds.rating.as_ref()));
            values.extend(residual_pred_binds(user_id));
        }
        ArtistSmartPlan::Catalog { residual_json, .. } => {
            values.push(Value::Text(residual_json.clone()));
            if sort == ArtistSort::MyPlays {
                values.push(Value::Text(play_user_id.to_owned()));
            }
            if sort == ArtistSort::Favorited {
                values.push(Value::Text(user_id.to_owned()));
            }
            values.extend(q_values.iter().cloned());
            values.extend(min_tracks_binds(bounds, scope));
            values.extend(rating_values(bounds.rating.as_ref()));
            if sort != ArtistSort::Favorited {
                values.extend(effective_fav_binds(user_id, effective_favorites));
            }
            values.extend(residual_pred_binds(user_id));
        }
    }
    values
}

#[allow(clippy::too_many_arguments)]
fn scope_count_on_conn(
    conn: &Connection,
    seen: &Seen,
    plan: &ArtistSmartPlan,
    scope: WebArtistScope,
    user_id: &str,
    effective_favorites: bool,
    q_values: &[Value],
    bounds: &ArtistBounds,
) -> rusqlite::Result<u64> {
    match plan {
        ArtistSmartPlan::Empty => Ok(0),
        ArtistSmartPlan::Seeded {
            mode,
            seed,
            residual_json,
        } => {
            let mut values = seeded_cte_binds(user_id, seed, residual_json);
            values.extend(q_values.iter().cloned());
            values.extend(min_tracks_binds(bounds, scope));
            values.extend(rating_values(bounds.rating.as_ref()));
            values.extend(residual_pred_binds(user_id));
            let text = artists_sql::smart_artist_seeded_scope_count(scope, *mode);
            scalar::<i64>(conn, &text, &values).map(unsigned)
        }
        ArtistSmartPlan::Catalog {
            mode,
            residual_json,
        } => {
            let mut values = vec![Value::Text(residual_json.clone())];
            values.extend(q_values.iter().cloned());
            values.extend(min_tracks_binds(bounds, scope));
            values.extend(rating_values(bounds.rating.as_ref()));
            values.extend(effective_fav_binds(user_id, effective_favorites));
            values.extend(residual_pred_binds(user_id));
            let text = artists_sql::smart_artist_catalog_scope_count(scope, *mode, seen.artists());
            seen.scalar::<i64>(conn, &text, &values).map(unsigned)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn totals_on_conn(
    conn: &Connection,
    seen: &Seen,
    plan: &ArtistSmartPlan,
    scope: WebArtistScope,
    user_id: &str,
    effective_favorites: bool,
    q_values: &[Value],
    bounds: &ArtistBounds,
) -> rusqlite::Result<(u64, u64, u64)> {
    if matches!(plan, ArtistSmartPlan::Empty) {
        return Ok((0, 0, 0));
    }
    // Each tab counts its artists by the track count its cards show, so when
    // `min_tracks` is set each tab is counted under its own scope rule.
    if bounds.min_tracks.is_some() {
        let led = scope_count_on_conn(
            conn,
            seen,
            plan,
            WebArtistScope::AlbumArtists,
            user_id,
            effective_favorites,
            q_values,
            bounds,
        )?;
        let contributors = scope_count_on_conn(
            conn,
            seen,
            plan,
            WebArtistScope::Contributors,
            user_id,
            effective_favorites,
            q_values,
            bounds,
        )?;
        let total = match scope {
            WebArtistScope::All => scope_count_on_conn(
                conn,
                seen,
                plan,
                WebArtistScope::All,
                user_id,
                effective_favorites,
                q_values,
                bounds,
            )?,
            WebArtistScope::AlbumArtists => led,
            WebArtistScope::Contributors => contributors,
        };
        return Ok((total, led, contributors));
    }

    let row = match plan {
        ArtistSmartPlan::Empty => return Ok((0, 0, 0)),
        ArtistSmartPlan::Seeded {
            mode,
            seed,
            residual_json,
        } => {
            let mut values = seeded_cte_binds(user_id, seed, residual_json);
            values.extend(q_values.iter().cloned());
            values.extend(rating_values(bounds.rating.as_ref()));
            values.extend(residual_pred_binds(user_id));
            let text = artists_sql::smart_artist_seeded_totals(*mode);
            seen.rows(conn, &text, &values, SmartArtistTotalsRow::read)?
                .into_iter()
                .next()
        }
        ArtistSmartPlan::Catalog {
            mode,
            residual_json,
        } => {
            let mut values = vec![Value::Text(residual_json.clone())];
            values.extend(q_values.iter().cloned());
            values.extend(rating_values(bounds.rating.as_ref()));
            values.extend(effective_fav_binds(user_id, effective_favorites));
            values.extend(residual_pred_binds(user_id));
            let text = artists_sql::smart_artist_catalog_totals(*mode, seen.artists());
            seen.rows(conn, &text, &values, SmartArtistTotalsRow::read)?
                .into_iter()
                .next()
        }
    };
    let (all, led, contributors) = row.map_or((0, 0, 0), |r| {
        (unsigned(r.total), unsigned(r.led), unsigned(r.contributors))
    });
    let total = match scope {
        WebArtistScope::All => all,
        WebArtistScope::AlbumArtists => led,
        WebArtistScope::Contributors => contributors,
    };
    Ok((total, led, contributors))
}

/// One artist list's filter as a total reads it.
#[derive(Clone)]
struct Counted {
    scope: WebArtistScope,
    user_id: String,
    group: ArtistRuleGroup,
    effective_favorites: bool,
    q_values: Vec<Value>,
    bounds: ArtistBounds,
}

impl Counted {
    /// The list's filter as caller `user_id`'s totals read it, and whether
    /// hearts or ratings make them theirs alone.
    fn of(
        user_id: &str,
        scope: ArtistScope,
        q: Option<&str>,
        effective_favorites: bool,
        bounds: &ArtistBounds,
    ) -> (Self, bool) {
        let rules = bounds.rules.clone().unwrap_or_else(|| ArtistRulesFilter {
            user_id: user_id.to_owned(),
            group: ArtistRuleGroup::default(),
        });
        let personal = effective_favorites || bounds.rating.is_some() || rules.group.is_personal();
        let counted = Self {
            scope: WebArtistScope::from_scope(scope),
            user_id: rules.user_id,
            group: rules.group,
            effective_favorites,
            q_values: name_filter(q),
            bounds: bounds.clone(),
        };
        (counted, personal)
    }

    /// The key of a total, which names no user.
    fn key(&self, list: &str, q: Option<&str>) -> String {
        format!(
            "{list} {:?} q={q:?} min_tracks={:?} below={} rules={}",
            self.scope,
            self.bounds.min_tracks,
            self.bounds.below,
            self.group.canonical_json(),
        )
    }

    fn plan(&self, conn: &Connection, seen: &Seen) -> rusqlite::Result<ArtistSmartPlan> {
        let favorites = self.effective_favorites;
        plan_seen(conn, seen, &self.user_id, &self.group, favorites)
    }

    /// The artists in scope, album artists and contributors of the view.
    fn totals(
        &self,
        conn: &Connection,
        seen: &Seen,
        plan: &ArtistSmartPlan,
    ) -> rusqlite::Result<(u64, u64, u64)> {
        totals_on_conn(
            conn,
            seen,
            plan,
            self.scope,
            &self.user_id,
            self.effective_favorites,
            &self.q_values,
            &self.bounds,
        )
    }

    fn walk_binds(&self, plan: &ArtistSmartPlan, listener: &str, sort: ArtistSort) -> Vec<Value> {
        build_walk_binds(
            plan,
            self.scope,
            &self.user_id,
            listener,
            sort,
            self.effective_favorites,
            &self.q_values,
            &self.bounds,
        )
    }
}

/// One page of the view's artists inside an already-open WAL snapshot,
/// filtered by the bounds' smart [`ArtistRuleGroup`] when present, plus all
/// three scope tab totals.
#[allow(clippy::too_many_arguments)]
pub(crate) fn list_smart_artists_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    user_id: &str,
    scope: ArtistScope,
    q: Option<&str>,
    favorites_of: Option<&str>,
    sort: ArtistSort,
    descending: bool,
    limit: u64,
    after: &After,
    bounds: &ArtistBounds,
) -> rusqlite::Result<ArtistKeyedListing> {
    if seen.is_empty() {
        return Ok((
            KeyedPage {
                items: Vec::new(),
                total: 0,
                next: None,
            },
            0,
            0,
        ));
    }
    let effective_favorites = favorites_of.is_some() || sort == ArtistSort::Favorited;
    let (read, personal) = Counted::of(user_id, scope, q, effective_favorites, bounds);
    let keys = base_sql::favorite_artist_keys(sort, descending);
    let width = keys.len();
    // Lean favorites path: checks only the user's favorited artists with a
    // mode-split rule instead of materializing `ArtistTally`.
    if !seen.is_everything()
        && effective_favorites
        && q.is_none()
        && bounds.is_empty()
        && after.offset == 0
        && let Some(fav_sort) = ViewFavArtistSort::from_sort(sort)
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
        let page_sql = view_sql::view_favorite_artist_page(read.scope, fav_sort, shape, rule);
        let keyed = seen.rows(conn, &page_sql, &binds, |row| {
            let key = key_of(row, width)?;
            let id: String = row.get(width - 1)?;
            Ok((id, key))
        })?;
        let (ids, next) = split_page(keyed, limit);
        let items = hydrate_artists_on_conn(conn, seen, &ids, false)?;
        let (all, led, contributors) = if after.key.is_none()
            && after.offset == 0
            && next.is_none()
            && read.scope == WebArtistScope::All
        {
            let led = items.iter().filter(|a| a.album_count > 0).count() as u64;
            let contributors = items
                .iter()
                .filter(|a| a.appearance_album_count > 0)
                .count() as u64;
            (items.len() as u64, led, contributors)
        } else {
            let totals_sql = view_sql::view_favorite_artist_totals(rule);
            let row = seen
                .rows(
                    conn,
                    &totals_sql,
                    &[Value::Text(read.user_id)],
                    view_sql::FavoriteArtistTotalsRow::read,
                )?
                .into_iter()
                .next();
            row.map_or((0, 0, 0), |r| {
                (unsigned(r.total), unsigned(r.led), unsigned(r.contributors))
            })
        };
        let total = match read.scope {
            WebArtistScope::All => all,
            WebArtistScope::AlbumArtists => led,
            WebArtistScope::Contributors => contributors,
        };
        return Ok((KeyedPage { items, total, next }, led, contributors));
    }
    let reach = after.offset.saturating_add(limit);
    let unfiltered = q.is_none()
        && !effective_favorites
        && bounds.min_tracks.is_none()
        && bounds.rating.is_none()
        && bounds
            .rules
            .as_ref()
            .is_none_or(|r| r.group.rules.is_empty());
    let lean_by_name = sort == ArtistSort::Name && unfiltered;
    let plan = read.plan(conn, seen)?;
    let Some((seeded, mode)) = plan.active_dispatch() else {
        return Ok((
            KeyedPage {
                items: Vec::new(),
                total: 0,
                next: None,
            },
            0,
            0,
        ));
    };
    let web_scope = read.scope;
    let tally = seen.artists();
    let by_name = sort == ArtistSort::Name && seen.artists_by_name(reach);
    let lean_min_tracks = !seeded
        && by_name
        && !bounds.below
        && q.is_none()
        && !effective_favorites
        && bounds.rating.is_none()
        && read.group.rules.is_empty()
        && bounds.min_tracks.is_some_and(|n| n >= 1);
    let walk = || read.walk_binds(&plan, user_id, sort);
    let start = if let Some(key) = &after.key {
        Start::After(key.clone())
    } else if after.offset == 0 {
        Start::Top
    } else {
        let key_sql = if seeded {
            artists_sql::smart_artist_seeded_key_at(web_scope, mode, sort, descending)
        } else if by_name {
            let rule = seen.walk_rule(true);
            artists_sql::smart_artist_by_name_key_at(web_scope, mode, descending, rule)
        } else {
            artists_sql::smart_artist_catalog_key_at(web_scope, mode, sort, descending, tally)
        };
        let mut key_binds = walk();
        key_binds.extend([count(1), count(after.offset - 1)]);
        seen.rows(conn, &key_sql, &key_binds, |row| key_of(row, width))?
            .into_iter()
            .next()
            .map_or(Start::PastEnd, Start::After)
    };
    let (ids, next, skip_album_counts) = match start {
        Start::PastEnd => (Vec::new(), None, false),
        Start::Top | Start::After(_) => {
            let after_cursor = matches!(start, Start::After(_));
            let fast_count_page = if !seeded
                && unfiltered
                && descending
                && let Some(count_sort) = match sort {
                    ArtistSort::AlbumCount => Some(ViewArtistCountSort::AlbumCount),
                    ArtistSort::AppearanceCount => Some(ViewArtistCountSort::AppearanceCount),
                    _ => None,
                }
                && let Some(count_lead) = match tally {
                    ArtistTally::LessRemoved => Some(ViewArtistCountLead::LessRemoved),
                    ArtistTally::LessRestAlbums => Some(ViewArtistCountLead::LessRestAlbums),
                    _ => None,
                } {
                let cap = limit.saturating_add(1).saturating_add(8);
                let mut binds = Vec::with_capacity(4);
                let cursor_ok = match &start {
                    Start::Top => true,
                    Start::After(key) => match key.as_slice() {
                        [Value::Integer(cnt), Value::Text(name), Value::Text(id)] => {
                            binds.push(Value::Integer(-cnt));
                            binds.push(Value::Text(name.clone()));
                            binds.push(Value::Text(id.clone()));
                            true
                        }
                        _ => false,
                    },
                    Start::PastEnd => false,
                };
                if cursor_ok {
                    binds.push(count(cap));
                    let sql = view_sql::view_artist_count_page(
                        web_scope,
                        count_sort,
                        after_cursor,
                        count_lead,
                    );
                    let mut last_top: Option<(usize, i64)> = None;
                    let mut seen_idx = 0usize;
                    let mut candidates: Vec<(i64, String, String, bool)> =
                        seen.rows(conn, &sql, &binds, |row| {
                            let is_top: bool = row.get(0)?;
                            let k0: i64 = row.get(1)?;
                            let k1: String = row.get(2)?;
                            let k2: String = row.get(3)?;
                            let has_led: bool = row.get(5)?;
                            if is_top {
                                last_top = Some((seen_idx, row.get::<_, i64>(4)?));
                            }
                            seen_idx += 1;
                            Ok((k0, k1, k2, has_led))
                        })?;
                    let want = usize::try_from(limit).unwrap_or(usize::MAX);
                    if candidates.len() > want
                        && let Some((edge_idx, edge_k0)) = last_top
                    {
                        let edge_k1 = candidates[edge_idx].1.clone();
                        let edge_k2 = candidates[edge_idx].2.clone();
                        candidates.sort_unstable_by(|a, b| {
                            b.0.cmp(&a.0)
                                .then_with(|| a.1.cmp(&b.1))
                                .then_with(|| a.2.cmp(&b.2))
                        });
                        let cut = &candidates[want];
                        let beats_edge = cut.0 > edge_k0
                            || (cut.0 == edge_k0
                                && (cut.1 < edge_k1 || (cut.1 == edge_k1 && cut.2 <= edge_k2)));
                        if beats_edge {
                            candidates.truncate(want + 1);
                            let skip_album_counts =
                                !candidates.iter().take(want).any(|candidate| candidate.3);
                            let keyed = candidates
                                .into_iter()
                                .map(|(k0, k1, k2, _)| {
                                    let key = vec![
                                        Value::Integer(k0),
                                        Value::Text(k1),
                                        Value::Text(k2.clone()),
                                    ];
                                    (k2, key)
                                })
                                .collect();
                            let (ids, next) = split_page(keyed, limit);
                            Some((ids, next, skip_album_counts))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(page) = fast_count_page {
                page
            } else {
                let (page_sql, page_binds) = if by_name && !seeded && lean_by_name {
                    let walk_rule = seen.walk_rule(true);
                    let mut binds = Vec::new();
                    if let Start::After(key) = &start {
                        binds.extend(base_sql::after_values(&keys, key));
                    }
                    binds.push(one_past(limit));
                    (
                        view_sql::view_artist_by_name_page(
                            web_scope,
                            ViewPageShape {
                                descending,
                                after_cursor,
                            },
                            walk_rule,
                        ),
                        binds,
                    )
                } else if lean_min_tracks {
                    let place = i64::from(bounds.min_tracks.unwrap_or(1).saturating_sub(1));
                    let walk_rule = seen.walk_rule(true);
                    let repeats = match web_scope {
                        WebArtistScope::AlbumArtists => 2,
                        WebArtistScope::Contributors => 1,
                        WebArtistScope::All => 3,
                    };
                    let mut binds = vec![Value::Integer(place); repeats];
                    if let Start::After(key) = &start {
                        binds.extend(base_sql::after_values(&keys, key));
                    }
                    binds.push(one_past(limit));
                    (
                        view_sql::view_artist_min_tracks_page(
                            web_scope,
                            ViewPageShape {
                                descending,
                                after_cursor,
                            },
                            walk_rule,
                        ),
                        binds,
                    )
                } else {
                    let shape = SmartArtistShape {
                        mode,
                        descending,
                        after_cursor,
                    };
                    let mut binds = walk();
                    if let Start::After(key) = &start {
                        binds.extend(base_sql::after_values(&keys, key));
                    }
                    binds.push(one_past(limit));
                    let sql = if seeded {
                        artists_sql::smart_artist_seeded_page(web_scope, sort, shape)
                    } else if by_name {
                        artists_sql::smart_artist_by_name_page(
                            web_scope,
                            shape,
                            seen.walk_rule(true),
                        )
                    } else {
                        artists_sql::smart_artist_catalog_page(web_scope, sort, shape, tally)
                    };
                    (sql, binds)
                };
                let keyed = seen.rows(conn, &page_sql, &page_binds, |row| {
                    let key = key_of(row, width)?;
                    let id: String = row.get(width - 1)?;
                    Ok((id, key))
                })?;
                let (ids, next) = split_page(keyed, limit);
                (ids, next, false)
            }
        }
    };
    let items = hydrate_artists_on_conn(conn, seen, &ids, skip_album_counts)?;
    let (total, led, contributors) = if personal {
        read.totals(conn, seen, &plan)?
    } else {
        let key = read.key("smart artists", q);
        let totals = seen.artist_totals_on_conn(conn, memo, &key, false, |conn, seen| {
            let (total, led, contributors) = read.totals(conn, seen, &plan)?;
            Ok(vec![total, led, contributors])
        })?;
        match totals.as_slice() {
            [total, led, contributors] => (*total, *led, *contributors),
            _ => (0, 0, 0),
        }
    };
    Ok((KeyedPage { items, total, next }, led, contributors))
}

/// How many artists the view keeps inside an already-open WAL snapshot.
pub(crate) fn seen_artist_count_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
) -> rusqlite::Result<u64> {
    if seen.is_empty() {
        return Ok(0);
    }
    let bounds = ArtistBounds::default();
    let (counted, _) = Counted::of("", ArtistScope::All, None, false, &bounds);
    let key = counted.key("smart artists", None);
    let totals = seen.artist_totals_on_conn(conn, memo, &key, false, |conn, seen| {
        let plan = counted.plan(conn, seen)?;
        let (total, led, contributors) = counted.totals(conn, seen, &plan)?;
        Ok(vec![total, led, contributors])
    })?;
    Ok(totals.first().copied().unwrap_or(0))
}

/// Letter index counts for the artists [`list_smart_artists_on_conn`] lists,
/// inside an already-open WAL snapshot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn smart_artist_letters_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    user_id: &str,
    scope: ArtistScope,
    q: Option<&str>,
    favorites_of: Option<&str>,
    bounds: &ArtistBounds,
) -> rusqlite::Result<Vec<u64>> {
    if seen.is_empty() {
        return Ok(vec![0; LETTERS]);
    }
    let (counted, personal) = Counted::of(user_id, scope, q, favorites_of.is_some(), bounds);
    let key = counted.key("smart artist letters", q);
    let unfiltered = q.is_none()
        && favorites_of.is_none()
        && bounds.min_tracks.is_none()
        && bounds.rating.is_none();
    seen.artist_totals_on_conn(conn, memo, &key, personal, |conn, seen| {
        if unfiltered
            && let Some(offset_lead) = match seen.artists() {
                ArtistTally::Members => Some(crate::local::view::sql::ViewOffsetLead::Members),
                ArtistTally::Removed => Some(crate::local::view::sql::ViewOffsetLead::Removed),
                _ => None,
            }
        {
            let text = crate::local::view::sql::view_artist_letters(counted.scope, offset_lead);
            return seen
                .rows(conn, &text, &[], SmartArtistLetterCount::read)
                .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))));
        }
        let plan = counted.plan(conn, seen)?;
        let Some((seeded, mode)) = plan.active_dispatch() else {
            return Ok(vec![0; LETTERS]);
        };
        let mut values = counted.walk_binds(&plan, &counted.user_id, ArtistSort::Name);
        values.push(every_row());
        let text = if seeded {
            artists_sql::smart_artist_seeded_letters(counted.scope, mode)
        } else {
            artists_sql::smart_artist_catalog_letters(counted.scope, mode, seen.artists())
        };
        seen.rows(conn, &text, &values, SmartArtistLetterCount::read)
            .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))))
    })
}
