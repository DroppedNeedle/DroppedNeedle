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
use crate::local::store::{LocalCatalog, count, int, scalar, unsigned};
use crate::local::stores::{
    After, ArtistBounds, ArtistKeyedListing, ArtistRulesFilter, ArtistScope, ArtistSort, KeyedPage,
    LETTERS, StoreError,
};
use crate::local::view::sql::{self as view_sql, ViewNarrowRule, ViewPageShape};
use crate::local::view::{Seen, ViewScope, every_row, one_past};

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

impl LocalCatalog {
    /// One page of the view's artists, filtered by the bounds' smart
    /// [`ArtistRuleGroup`] when they have one, plus all three scope tab
    /// totals (`total`, `album_artist_total`, `contributor_total`), for
    /// caller `user_id`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn list_smart_artists(
        &self,
        view: &ViewScope,
        user_id: &str,
        scope: ArtistScope,
        q: Option<&str>,
        favorites_of: Option<&str>,
        sort: ArtistSort,
        descending: bool,
        limit: u64,
        after: &After,
        bounds: &ArtistBounds,
    ) -> Result<ArtistKeyedListing, StoreError> {
        let effective_favorites = favorites_of.is_some() || sort == ArtistSort::Favorited;
        let (counted, personal) = Counted::of(user_id, scope, q, effective_favorites, bounds);
        let keys = base_sql::favorite_artist_keys(sort, descending);
        let width = keys.len();
        let reach = after.offset.saturating_add(limit);
        let lean_by_name = sort == ArtistSort::Name
            && q.is_none()
            && !effective_favorites
            && bounds.min_tracks.is_none()
            && bounds.rating.is_none()
            && bounds
                .rules
                .as_ref()
                .is_none_or(|r| r.group.rules.is_empty());
        let listener = user_id.to_owned();
        let after_owned = after.clone();
        let view = view.clone();
        let read = counted.clone();

        // Share one WAL read snapshot across the person's head, seed
        // probes, offset key lookup, page id read, row hydration, and
        // personal scope tab totals so they agree.
        let (items, next, inline_totals, seen) = self
            .read("library.artists.smart_list", move |conn| {
                let seen = view.seen(conn)?;
                if seen.is_empty() {
                    return Ok((Vec::new(), None, Some((0, 0, 0)), seen));
                }
                let plan = read.plan(conn, &seen)?;
                let Some((seeded, mode)) = plan.active_dispatch() else {
                    return Ok((Vec::new(), None, Some((0, 0, 0)), seen));
                };
                let scope = read.scope;
                let tally = seen.artists();
                let by_name = sort == ArtistSort::Name && seen.artists_by_name(reach);
                let walk = read.walk_binds(&plan, &listener, sort);
                let start = if let Some(key) = &after_owned.key {
                    Start::After(key.clone())
                } else if after_owned.offset == 0 {
                    Start::Top
                } else {
                    let key_sql = if seeded {
                        artists_sql::smart_artist_seeded_key_at(scope, mode, sort, descending)
                    } else if by_name {
                        let rule = tally.rule();
                        artists_sql::smart_artist_by_name_key_at(scope, mode, descending, rule)
                    } else {
                        artists_sql::smart_artist_catalog_key_at(
                            scope, mode, sort, descending, tally,
                        )
                    };
                    let mut key_binds = walk.clone();
                    key_binds.extend([count(1), count(after_owned.offset - 1)]);
                    seen.rows(conn, &key_sql, &key_binds, |row| key_of(row, width))?
                        .into_iter()
                        .next()
                        .map_or(Start::PastEnd, Start::After)
                };
                let (ids, next) = match start {
                    Start::PastEnd => (Vec::new(), None),
                    Start::Top | Start::After(_) => {
                        let after_cursor = matches!(start, Start::After(_));
                        let (page_sql, page_binds) = if let (true, true, Some(narrow_rule)) = (
                            by_name && !seeded,
                            lean_by_name,
                            ViewNarrowRule::from_rule(tally.rule()),
                        ) {
                            let mut binds = Vec::new();
                            if let Start::After(key) = &start {
                                binds.extend(base_sql::after_values(&keys, key));
                            }
                            binds.push(one_past(limit));
                            (
                                view_sql::view_artist_by_name_page(
                                    scope,
                                    ViewPageShape {
                                        descending,
                                        after_cursor,
                                    },
                                    narrow_rule,
                                ),
                                binds,
                            )
                        } else {
                            let shape = SmartArtistShape {
                                mode,
                                descending,
                                after_cursor,
                            };
                            let mut binds = walk;
                            if let Start::After(key) = &start {
                                binds.extend(base_sql::after_values(&keys, key));
                            }
                            binds.push(one_past(limit));
                            let sql = if seeded {
                                artists_sql::smart_artist_seeded_page(scope, sort, shape)
                            } else if by_name {
                                artists_sql::smart_artist_by_name_page(scope, shape, tally.rule())
                            } else {
                                artists_sql::smart_artist_catalog_page(scope, sort, shape, tally)
                            };
                            (sql, binds)
                        };
                        let keyed = seen.rows(conn, &page_sql, &page_binds, |row| {
                            let key = key_of(row, width)?;
                            let id: String = row.get(width - 1)?;
                            Ok((id, key))
                        })?;
                        split_page(keyed, limit)
                    }
                };
                let items = hydrate_artists_on_conn(conn, &seen, &ids)?;
                let inline_totals = if personal {
                    Some(read.totals(conn, &seen, &plan)?)
                } else {
                    None
                };
                Ok((items, next, inline_totals, seen))
            })
            .await?;

        let (total, led, contributors) = match inline_totals {
            Some(totals) => totals,
            None => self.artist_tab_totals(&seen, counted, q).await?,
        };
        Ok((KeyedPage { items, total, next }, led, contributors))
    }

    /// The three scope totals of one filter over the view, remembered.
    async fn artist_tab_totals(
        &self,
        seen: &Seen,
        counted: Counted,
        q: Option<&str>,
    ) -> Result<(u64, u64, u64), StoreError> {
        let key = counted.key("smart artists", q);
        let totals = self
            .seen_artist_totals(
                seen,
                &key,
                false,
                "library.artists.smart_count",
                move |conn, seen| {
                    let plan = counted.plan(conn, seen)?;
                    let (total, led, contributors) = counted.totals(conn, seen, &plan)?;
                    Ok(vec![total, led, contributors])
                },
            )
            .await?;
        Ok(match totals.as_slice() {
            [total, led, contributors] => (*total, *led, *contributors),
            _ => (0, 0, 0),
        })
    }

    /// How many artists the view keeps: the list's total with no filter.
    pub(crate) async fn seen_artist_count(&self, seen: &Seen) -> Result<u64, StoreError> {
        if seen.is_empty() {
            return Ok(0);
        }
        let bounds = ArtistBounds::default();
        let (counted, _) = Counted::of("", ArtistScope::All, None, false, &bounds);
        let (total, ..) = self.artist_tab_totals(seen, counted, None).await?;
        Ok(total)
    }

    /// Letter index counts for the artists [`Self::list_smart_artists`] lists.
    pub(crate) async fn smart_artist_letters(
        &self,
        view: &ViewScope,
        user_id: &str,
        scope: ArtistScope,
        q: Option<&str>,
        favorites_of: Option<&str>,
        bounds: &ArtistBounds,
    ) -> Result<Vec<u64>, StoreError> {
        let (counted, personal) = Counted::of(user_id, scope, q, favorites_of.is_some(), bounds);
        let seen = self.seen_in(view).await?;
        if seen.is_empty() {
            return Ok(vec![0; LETTERS]);
        }
        let key = counted.key("smart artist letters", q);
        // Share one WAL read snapshot across seed probes and letter counts.
        self.seen_artist_totals(
            &seen,
            &key,
            personal,
            "library.artists.smart_letters",
            move |conn, seen| {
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
            },
        )
        .await
    }
}
