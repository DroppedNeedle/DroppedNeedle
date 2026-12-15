//! SQLite execution for smart track filter rules over static `sql!` families.
//!
//! Dispatches planned queries from [`super::plan`] over a single WAL read
//! snapshot per request, respecting `effective_favorites` and bypassing shared
//! `LocalCatalog::totals` whenever the filter is personal.

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::Connection;
use rusqlite::types::Value;

use super::TrackRuleGroup;
use super::plan::{SEED_CAP, SeedBinds, SmartPlan, plan_track_rules, probe_arm};
use super::sql::{self, MatchMode, SmartLetterCount, SmartTrackShape};
use crate::local::sql as base_sql;
use crate::local::sqlite::{Start, first_total, key_of, split_page};
use crate::local::store::{LocalCatalog, count, rows, scalar, text, track_row, unsigned};
use crate::local::stores::{
    After, KeyedPage, LETTERS, StoreError, TrackFilter, TrackRecord, TrackRulesFilter, TrackSort,
};

fn seeded_cte_binds(user_id: &str, seed: &SeedBinds, residual_json: &str) -> Vec<Value> {
    vec![
        Value::Integer(i64::from(seed.fav)),
        Value::Text(user_id.to_owned()),
        Value::Text(serde_json::to_string(&seed.ratings).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(user_id.to_owned()),
        Value::Text(serde_json::to_string(&seed.artists).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.genres).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(residual_json.to_owned()),
    ]
}

fn residual_pred_binds(user_id: &str) -> [Value; 3] {
    [
        Value::Text(user_id.to_owned()),
        Value::Text(user_id.to_owned()),
        Value::Text(user_id.to_owned()),
    ]
}

fn effective_fav_binds(user_id: &str, effective_favorites: bool) -> [Value; 2] {
    let v = text(effective_favorites.then_some(user_id));
    [v.clone(), v]
}

fn toolbar_unfiltered(filter: &TrackFilter, effective_favorites: bool) -> bool {
    filter.q.is_none()
        && filter.album_id.is_none()
        && filter.artist_id.is_none()
        && filter.genre.is_none()
        && filter.formats.is_empty()
        && filter.lossless.is_none()
        && filter.rating.is_none()
        && !effective_favorites
}

fn build_walk_binds(
    plan: &SmartPlan,
    user_id: &str,
    sort: TrackSort,
    seed_u32: u32,
    effective_favorites: bool,
    filter_values: &[Value],
) -> Vec<Value> {
    let mut values = Vec::new();
    match plan {
        SmartPlan::Empty => {}
        SmartPlan::Seeded {
            seed,
            residual_json,
            ..
        } => {
            values.extend(seeded_cte_binds(user_id, seed, residual_json));
            if sort == TrackSort::Favorited {
                values.push(Value::Text(user_id.to_owned()));
            }
            if sort == TrackSort::Random {
                values.extend(base_sql::shuffle_values(seed_u32));
            }
            values.extend(filter_values.iter().cloned());
            values.extend(residual_pred_binds(user_id));
        }
        SmartPlan::Catalog { residual_json, .. } => {
            values.push(Value::Text(residual_json.clone()));
            if sort == TrackSort::Favorited {
                values.push(Value::Text(user_id.to_owned()));
            }
            if sort == TrackSort::Random {
                values.extend(base_sql::shuffle_values(seed_u32));
            }
            values.extend(filter_values.iter().cloned());
            if sort != TrackSort::Favorited {
                values.extend(effective_fav_binds(user_id, effective_favorites));
            }
            values.extend(residual_pred_binds(user_id));
        }
    }
    values
}

fn smart_key_at_sql(
    seeded: bool,
    mode: MatchMode,
    short: Option<ListLen>,
    sort: TrackSort,
    descending: bool,
) -> String {
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_key_at_words(s, mode, sort, descending),
        (true, None) => sql::smart_track_seeded_key_at_like(mode, sort, descending),
        (false, Some(s)) => sql::smart_track_catalog_key_at_words(s, mode, sort, descending),
        (false, None) => sql::smart_track_catalog_key_at_like(mode, sort, descending),
    }
}

fn smart_page_sql(
    seeded: bool,
    short: Option<ListLen>,
    sort: TrackSort,
    shape: SmartTrackShape,
) -> String {
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_page_words(s, sort, shape),
        (true, None) => sql::smart_track_seeded_page_like(sort, shape),
        (false, Some(s)) => sql::smart_track_catalog_page_words(s, sort, shape),
        (false, None) => sql::smart_track_catalog_page_like(sort, shape),
    }
}

fn smart_letters_sql(
    seeded: bool,
    mode: MatchMode,
    short: Option<ListLen>,
    sort: TrackSort,
) -> String {
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_letters_words(s, mode, sort),
        (true, None) => sql::smart_track_seeded_letters_like(mode, sort),
        (false, Some(s)) => sql::smart_track_catalog_letters_words(s, mode, sort),
        (false, None) => sql::smart_track_catalog_letters_like(mode, sort),
    }
}

fn count_on_conn(
    conn: &Connection,
    plan: &SmartPlan,
    user_id: &str,
    short: Option<ListLen>,
    effective_favorites: bool,
    unfiltered_toolbar: bool,
    filter_values: &[Value],
) -> rusqlite::Result<u64> {
    match plan {
        SmartPlan::Empty => Ok(0),
        SmartPlan::Seeded {
            mode,
            seed,
            residual_json,
        } => {
            let mut values = seeded_cte_binds(user_id, seed, residual_json);
            values.extend(filter_values.iter().cloned());
            values.extend(residual_pred_binds(user_id));
            let text = match short {
                Some(s) => sql::smart_track_seeded_count_words(s, *mode),
                None => sql::smart_track_seeded_count_like(*mode),
            };
            scalar::<i64>(conn, &text, &values).map(unsigned)
        }
        SmartPlan::Catalog {
            mode,
            residual_json,
            complement,
        } => {
            if unfiltered_toolbar
                && short.is_none()
                && let Some(comp_arm) = complement
                && probe_arm(conn, user_id, comp_arm)? <= SEED_CAP
            {
                let live_total: i64 = scalar(conn, base_sql::TRACK_TOTAL.text(), &[])?;
                let mut comp_values =
                    seeded_cte_binds(user_id, &SeedBinds::from_arm(comp_arm.clone()), "[]");
                comp_values.extend(filter_values.iter().cloned());
                comp_values.extend(residual_pred_binds(user_id));
                let comp_sql = sql::smart_track_seeded_count_like(MatchMode::All);
                let comp_count: i64 = scalar(conn, &comp_sql, &comp_values)?;
                return Ok(unsigned(live_total).saturating_sub(unsigned(comp_count)));
            }
            let mut values = vec![Value::Text(residual_json.clone())];
            values.extend(filter_values.iter().cloned());
            values.extend(effective_fav_binds(user_id, effective_favorites));
            values.extend(residual_pred_binds(user_id));
            let text = match short {
                Some(s) => sql::smart_track_catalog_count_words(s, *mode),
                None => sql::smart_track_catalog_count_like(*mode),
            };
            scalar::<i64>(conn, &text, &values).map(unsigned)
        }
    }
}

fn letter_counts_smart(rows: Vec<SmartLetterCount>) -> Vec<u64> {
    let mut counts = vec![0; LETTERS];
    for row in rows {
        if let Some(slot) = usize::try_from(row.letter)
            .ok()
            .and_then(|index| counts.get_mut(index))
        {
            *slot += unsigned(row.counted);
        }
    }
    counts
}

impl LocalCatalog {
    /// One page of streamable tracks filtered by a smart [`TrackRuleGroup`].
    pub(crate) async fn list_smart_tracks(
        &self,
        filter: &TrackFilter,
        rules: &TrackRulesFilter,
        sort: TrackSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<TrackRecord>, StoreError> {
        let Some((short, filter_values)) = self.track_filter(filter).await? else {
            return Ok(KeyedPage {
                items: Vec::new(),
                total: 0,
                next: None,
            });
        };
        let effective_favorites = filter.favorites_of.is_some() || sort == TrackSort::Favorited;
        let personal = effective_favorites || filter.rating.is_some() || rules.group.is_personal();
        let unfiltered_toolbar = toolbar_unfiltered(filter, effective_favorites);
        let keys = base_sql::track_keys(sort, descending);
        let width = keys.len();
        let user_id = rules.user_id.clone();
        let group = rules.group.clone();
        let after_owned = after.clone();
        let filter_values_page = filter_values.clone();

        // Share one WAL read snapshot across artist resolution, seed probes,
        // offset key lookup, page read, and personal count so they agree.
        let (items, next, inline_total) = self
            .read("library.tracks.smart_list", move |conn| {
                let plan = plan_track_rules(conn, &user_id, &group, effective_favorites)?;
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
                    let key_sql = smart_key_at_sql(seeded, mode, short, sort, descending);
                    let mut key_binds = walk.clone();
                    key_binds.extend([count(1), count(after_owned.offset - 1)]);
                    rows(conn, &key_sql, &key_binds, |row| key_of(row, width))?
                        .into_iter()
                        .next()
                        .map_or(Start::PastEnd, Start::After)
                };
                let (items, next) = match start {
                    Start::PastEnd => (Vec::new(), None),
                    Start::Top | Start::After(_) => {
                        let shape = SmartTrackShape {
                            mode,
                            descending,
                            after_cursor: matches!(start, Start::After(_)),
                        };
                        let mut page_binds = walk;
                        if let Start::After(key) = &start {
                            page_binds.extend(base_sql::after_values(&keys, key));
                        }
                        page_binds.push(count(limit.saturating_add(1)));
                        let page_sql = smart_page_sql(seeded, short, sort, shape);
                        let keyed = rows(conn, &page_sql, &page_binds, |row| {
                            Ok((track_row(row)?, key_of(row, width)?))
                        })?;
                        split_page(keyed, limit)
                    }
                };
                let inline_total = if personal {
                    Some(count_on_conn(
                        conn,
                        &plan,
                        &user_id,
                        short,
                        effective_favorites,
                        unfiltered_toolbar,
                        &filter_values_page,
                    )?)
                } else {
                    None
                };
                Ok((items, next, inline_total))
            })
            .await?;

        let total = if let Some(total) = inline_total {
            total
        } else {
            let cache_key = non_personal_cache_key("smart tracks", filter, &rules.group, None);
            let user_id = rules.user_id.clone();
            let group = rules.group.clone();
            let totals = self
                .list_totals(
                    cache_key,
                    false,
                    "library.tracks.smart_count",
                    move |conn| {
                        let plan = plan_track_rules(conn, &user_id, &group, false)?;
                        let total = count_on_conn(
                            conn,
                            &plan,
                            &user_id,
                            short,
                            false,
                            unfiltered_toolbar,
                            &filter_values,
                        )?;
                        Ok(vec![total])
                    },
                )
                .await?;
            first_total(&totals)
        };

        Ok(KeyedPage { items, total, next })
    }

    /// Letter index counts for streamable tracks filtered by a smart [`TrackRuleGroup`].
    pub(crate) async fn smart_track_letters(
        &self,
        filter: &TrackFilter,
        rules: &TrackRulesFilter,
        sort: TrackSort,
    ) -> Result<Vec<u64>, StoreError> {
        let Some((short, filter_values)) = self.track_filter(filter).await? else {
            return Ok(vec![0; LETTERS]);
        };
        let effective_favorites = filter.favorites_of.is_some() || sort == TrackSort::Favorited;
        let personal = effective_favorites || filter.rating.is_some() || rules.group.is_personal();
        let cache_key = if personal {
            String::new()
        } else {
            non_personal_cache_key("smart track letters", filter, &rules.group, Some(sort))
        };
        let user_id = rules.user_id.clone();
        let group = rules.group.clone();
        // Share one WAL read snapshot across artist resolution, seed probes,
        // and letter counts so they agree.
        self.list_totals(
            cache_key,
            personal,
            "library.tracks.smart_letters",
            move |conn| {
                let plan = plan_track_rules(conn, &user_id, &group, effective_favorites)?;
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
                let sql_text = smart_letters_sql(seeded, mode, short, sort);
                rows(conn, &sql_text, &values, SmartLetterCount::read).map(letter_counts_smart)
            },
        )
        .await
    }
}

/// Shared cache key for non-personal smart track queries (omits `user_id` so
/// shared artist/genre rules reuse `LocalCatalog::totals` safely across users).
fn non_personal_cache_key(
    prefix: &str,
    filter: &TrackFilter,
    group: &TrackRuleGroup,
    sort: Option<TrackSort>,
) -> String {
    format!(
        "{prefix} sort={sort:?} q={:?} album={:?} artist={:?} genre={:?} formats={:?} without={} lossless={:?} rules={}",
        filter.q,
        filter.album_id,
        filter.artist_id,
        filter.genre,
        filter.formats,
        filter.without_formats,
        filter.lossless,
        group.canonical_json(),
    )
}
