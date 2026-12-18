//! SQLite execution for smart track filter rules over static `sql!` families.
//!
//! Dispatches planned queries from [`super::plan`] over a single WAL read
//! snapshot per request, respecting `effective_favorites` and bypassing shared
//! `LocalCatalog::totals` whenever the filter is personal. A list a person's
//! view narrows runs here too, with no rules when the request has none.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::Connection;
use rusqlite::types::Value;

use super::plan::{
    SEED_CAP, SeedArm, SeedBinds, SmartPlan, plan_track_rules, probe_arm, resolve_artists_on_conn,
};
use super::sql::{
    self, MatchMode, SmartLetterCount, SmartPlaylistCoverRow, SmartPlaylistSummaryRow,
    SmartTrackShape,
};
use super::{SmartPlaylistSort, TrackRuleGroup};
use crate::local::sql as base_sql;
use crate::local::sqlite::{Start, first_total, key_of, split_page};
use crate::local::store::{
    CatalogMemo, LocalCatalog, count, rows, scalar, text, track_row, unsigned,
};
use crate::local::stores::{
    After, KeyedPage, LETTERS, StoreError, TrackFilter, TrackRecord, TrackRulesFilter, TrackSort,
};
use crate::local::view::sql::{
    ViewCountLead, ViewLead, ViewNarrowRule, ViewPageLead, ViewPageShape, ViewTrackSort,
};
use crate::local::view::{FILTER_KEEPS, Seen, ViewScope, Walked, every_row, one_past};

fn seeded_cte_binds(user_id: &str, seed: &SeedBinds, residual_json: &str) -> Vec<Value> {
    let plays_json = serde_json::to_string(&seed.plays).unwrap_or_else(|_| "[]".to_owned());
    vec![
        Value::Integer(i64::from(seed.fav)),
        Value::Text(user_id.to_owned()),
        Value::Text(serde_json::to_string(&seed.ratings).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(user_id.to_owned()),
        Value::Text(serde_json::to_string(&seed.artists).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.genres).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(serde_json::to_string(&seed.years).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(plays_json.clone()),
        Value::Text(user_id.to_owned()),
        Value::Text(plays_json),
        Value::Text(serde_json::to_string(&seed.recent).unwrap_or_else(|_| "[]".to_owned())),
        Value::Text(user_id.to_owned()),
        Value::Text(residual_json.to_owned()),
    ]
}

/// Residual `user_id` binds for album and artist rule predicates (rating
/// unrated, rating range, favorite).
pub(crate) fn residual_pred_binds(user_id: &str) -> [Value; 3] {
    std::array::from_fn(|_| Value::Text(user_id.to_owned()))
}

/// Residual `user_id` binds for [`sql::TRACK_RULE_PRED`] (rating unrated,
/// rating range, favorite, play_count zero, play_count range, last_played
/// never, last_played in_last, last_played not_in_last).
fn track_residual_pred_binds(user_id: &str) -> [Value; 8] {
    std::array::from_fn(|_| Value::Text(user_id.to_owned()))
}

pub(crate) fn effective_fav_binds(user_id: &str, effective_favorites: bool) -> [Value; 2] {
    let v = text(effective_favorites.then_some(user_id));
    [v.clone(), v]
}

fn toolbar_unfiltered_except_genre(filter: &TrackFilter, effective_favorites: bool) -> bool {
    filter.q.is_none()
        && filter.album_id.is_none()
        && filter.artist_id.is_none()
        && filter.formats.is_empty()
        && filter.lossless.is_none()
        && filter.rating.is_none()
        && !effective_favorites
}

fn toolbar_unfiltered(filter: &TrackFilter, effective_favorites: bool) -> bool {
    filter.genre.is_none() && toolbar_unfiltered_except_genre(filter, effective_favorites)
}

/// The binds of a track walk over `plan`, in its statement's order, before
/// its page.
pub(crate) fn build_walk_binds(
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
            values.extend(track_residual_pred_binds(user_id));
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
            values.extend(track_residual_pred_binds(user_id));
        }
    }
    values
}

/// Whether an index holds the order, and whether it holds the album id too.
fn order_index(sort: TrackSort) -> (bool, bool) {
    match sort {
        TrackSort::Artist | TrackSort::Album => (true, true),
        TrackSort::Title | TrackSort::DateAdded => (true, false),
        // The hearts drive this order, not an index on the tracks.
        TrackSort::Favorited | TrackSort::Random | TrackSort::ServerPlays => (false, false),
    }
}

/// The share of the tracks `filter`'s own fields and its rules keep.
fn kept(filter: &TrackFilter, rules: &TrackRuleGroup, effective_favorites: bool) -> f64 {
    let narrow = filter.q.is_some()
        || filter.album_id.is_some()
        || filter.artist_id.is_some()
        || filter.rating.is_some()
        || effective_favorites;
    let broad = filter.genre.is_some()
        || !filter.formats.is_empty()
        || filter.lossless.is_some()
        || !rules.rules.is_empty();
    match (narrow, broad) {
        // One album's or one artist's tracks: the walk reads them all.
        (true, _) => 0.0,
        (false, true) => FILTER_KEEPS,
        (false, false) => 1.0,
    }
}

/// How a narrowed list reads, and where it starts: the plan, seeded by the
/// genre filter where that genre's tracks are fewer than the rows the
/// cheapest lead reads. The genre's own share of the tracks, once probed,
/// is the share a walk keeps.
pub(crate) fn by_genre(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    plan: SmartPlan,
    genre: Option<&str>,
    walked: Walked,
    covered: bool,
) -> rusqlite::Result<(SmartPlan, ViewLead)> {
    let (lead, _) = seen.track_page(walked, covered);
    let (
        false,
        Some(genre),
        SmartPlan::Catalog {
            mode,
            residual_json,
            ..
        },
    ) = (seen.is_everything(), genre, &plan)
    else {
        return Ok((plan, lead));
    };
    let arm = SeedArm::Genre(genre.to_owned());
    // A genre's probe names no user; reuse the warm genres memo or per-genre
    // probe cache at this revision when present.
    let tracks = match seen.revision() {
        Some(revision) => match memo.genre_tracks(revision, genre) {
            Some(tracks) => tracks,
            None => {
                let tracks = probe_arm(conn, "", &arm)?;
                memo.keep_genre_tracks(revision, genre, tracks);
                tracks
            }
        },
        None => probe_arm(conn, "", &arm)?,
    };
    if tracks == 0 {
        return Ok((SmartPlan::Empty, lead));
    }
    // A capped probe (`SEED_CAP + 1`) only tells us the genre is common; a
    // warm genres memo gives the exact count above `SEED_CAP` too.
    let kept = if tracks == SEED_CAP + 1 {
        walked.kept
    } else {
        seen.share_of_tracks(tracks)
    };
    let (lead, cost) = seen.track_page(Walked { kept, ..walked }, covered);
    // Seeds are read by key and sorted, as the rows of a lead from albums.
    if tracks > SEED_CAP || tracks as f64 * 2.0 >= cost {
        return Ok((plan, lead));
    }
    let seeded = SmartPlan::Seeded {
        mode: *mode,
        seed: SeedBinds::from_arm(arm),
        residual_json: residual_json.clone(),
    };
    Ok((seeded, lead))
}

fn smart_key_at_sql(
    seeded: bool,
    mode: MatchMode,
    short: Option<ListLen>,
    sort: TrackSort,
    descending: bool,
    lead: ViewLead,
) -> String {
    let rule = lead.rule();
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_key_at_words(s, mode, sort, descending, rule),
        (true, None) => sql::smart_track_seeded_key_at_like(mode, sort, descending, rule),
        (false, Some(s)) => sql::smart_track_catalog_key_at_words(s, mode, sort, descending, lead),
        (false, None) => sql::smart_track_catalog_key_at_like(mode, sort, descending, lead),
    }
}

fn smart_page_sql(
    seeded: bool,
    short: Option<ListLen>,
    sort: TrackSort,
    shape: SmartTrackShape,
    lead: ViewLead,
) -> String {
    let rule = lead.rule();
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_page_words(s, sort, shape, rule),
        (true, None) => sql::smart_track_seeded_page_like(sort, shape, rule),
        (false, Some(s)) => sql::smart_track_catalog_page_words(s, sort, shape, lead),
        (false, None) => sql::smart_track_catalog_page_like(sort, shape, lead),
    }
}

fn smart_letters_sql(
    seeded: bool,
    mode: MatchMode,
    short: Option<ListLen>,
    sort: TrackSort,
    lead: ViewLead,
) -> String {
    let rule = lead.rule();
    match (seeded, short) {
        (true, Some(s)) => sql::smart_track_seeded_letters_words(s, mode, sort, rule),
        (true, None) => sql::smart_track_seeded_letters_like(mode, sort, rule),
        (false, Some(s)) => sql::smart_track_catalog_letters_words(s, mode, sort, lead),
        (false, None) => sql::smart_track_catalog_letters_like(mode, sort, lead),
    }
}

/// One track list's filter as a total reads it.
#[derive(Clone)]
struct Counted {
    user_id: String,
    group: TrackRuleGroup,
    now_ms: i64,
    short: Option<ListLen>,
    genre: Option<String>,
    effective_favorites: bool,
    unfiltered_toolbar: bool,
    genre_only_toolbar: bool,
    filter_values: Vec<Value>,
    memo: CatalogMemo,
}

impl Counted {
    /// The plan of a total over `lead`'s albums. Everyone's total keeps the
    /// plan of a list with no view, so it is the number that list shows.
    fn plan(&self, conn: &Connection, seen: &Seen, lead: ViewLead) -> rusqlite::Result<SmartPlan> {
        let plan = plan_track_rules(
            conn,
            &self.user_id,
            &self.group,
            self.effective_favorites,
            self.now_ms,
        )?;
        if lead == ViewLead::Everything || self.effective_favorites {
            return Ok(plan);
        }
        let genre = self.genre.as_deref();
        Ok(by_genre(conn, seen, &self.memo, plan, genre, Walked::WHOLE, true)?.0)
    }

    /// How many tracks of `lead`'s albums match.
    fn count(&self, conn: &Connection, seen: &Seen, lead: ViewLead) -> rusqlite::Result<u64> {
        let plan = self.plan(conn, seen, lead)?;
        self.count_planned(conn, seen, lead, &plan)
    }

    /// [`Counted::count`] by a plan already made: any plan of the same
    /// rules counts the same tracks.
    fn count_planned(
        &self,
        conn: &Connection,
        seen: &Seen,
        lead: ViewLead,
        plan: &SmartPlan,
    ) -> rusqlite::Result<u64> {
        let user_id = &self.user_id;
        match plan {
            SmartPlan::Empty => Ok(0),
            SmartPlan::Seeded {
                mode,
                seed,
                residual_json,
            } => {
                let mut values = seeded_cte_binds(user_id, seed, residual_json);
                values.extend(self.filter_values.iter().cloned());
                values.extend(track_residual_pred_binds(user_id));
                let text = match self.short {
                    Some(s) => sql::smart_track_seeded_count_words(s, *mode, lead.rule()),
                    None => sql::smart_track_seeded_count_like(*mode, lead.rule()),
                };
                seen.scalar::<i64>(conn, &text, &values).map(unsigned)
            }
            SmartPlan::Catalog {
                mode,
                residual_json,
                complement,
            } => {
                if lead == ViewLead::Everything && self.unfiltered_toolbar && self.short.is_none() {
                    // No rule and no filter: the maintained count of every track.
                    if self.group.rules.is_empty() {
                        return scalar::<i64>(conn, base_sql::TRACK_TOTAL.text(), &[])
                            .map(unsigned);
                    }
                    if let Some(comp_arm) = complement
                        && probe_arm(conn, user_id, comp_arm)? <= SEED_CAP
                    {
                        let live_total: i64 = scalar(conn, base_sql::TRACK_TOTAL.text(), &[])?;
                        let mut comp_values =
                            seeded_cte_binds(user_id, &SeedBinds::from_arm(comp_arm.clone()), "[]");
                        comp_values.extend(self.filter_values.iter().cloned());
                        comp_values.extend(track_residual_pred_binds(user_id));
                        let comp_sql =
                            sql::smart_track_seeded_count_like(MatchMode::All, lead.rule());
                        let comp_count: i64 = scalar(conn, &comp_sql, &comp_values)?;
                        return Ok(unsigned(live_total).saturating_sub(unsigned(comp_count)));
                    }
                }
                if self.unfiltered_toolbar
                    && self.short.is_none()
                    && self.group.rules.is_empty()
                    && let Some(count_lead) = ViewCountLead::from_lead(lead)
                {
                    let text = crate::local::view::sql::view_track_count(count_lead);
                    return seen.scalar::<i64>(conn, &text, &[]).map(unsigned);
                }
                let mut values = vec![Value::Text(residual_json.clone())];
                values.extend(self.filter_values.iter().cloned());
                values.extend(effective_fav_binds(user_id, self.effective_favorites));
                values.extend(track_residual_pred_binds(user_id));
                let text = match self.short {
                    Some(s) => sql::smart_track_catalog_count_words(s, *mode, lead),
                    None => sql::smart_track_catalog_count_like(*mode, lead),
                };
                seen.scalar::<i64>(conn, &text, &values).map(unsigned)
            }
        }
    }

    /// How many of them each letter files in `sort` order.
    fn letters(
        &self,
        conn: &Connection,
        seen: &Seen,
        lead: ViewLead,
        sort: TrackSort,
    ) -> rusqlite::Result<Vec<u64>> {
        let plan = self.plan(conn, seen, lead)?;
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
        let text = smart_letters_sql(seeded, mode, self.short, sort, lead);
        seen.rows(conn, &text, &values, SmartLetterCount::read)
            .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))))
    }
}

pub(crate) fn fold_letter_counts(rows: impl IntoIterator<Item = (i64, i64)>) -> Vec<u64> {
    let mut counts = vec![0; LETTERS];
    for (letter, counted) in rows {
        if let Some(slot) = usize::try_from(letter)
            .ok()
            .and_then(|index| counts.get_mut(index))
        {
            *slot += unsigned(counted);
        }
    }
    counts
}

impl LocalCatalog {
    /// One page of streamable tracks the view keeps, filtered by the
    /// filter's smart [`TrackRuleGroup`] when it has one, for caller
    /// `user_id`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn list_smart_tracks(
        &self,
        scope: &ViewScope,
        user_id: &str,
        filter: &TrackFilter,
        sort: TrackSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<TrackRecord>, StoreError> {
        let Some((counted, personal)) = self.counted_tracks(user_id, filter, sort).await? else {
            return Ok(KeyedPage {
                items: Vec::new(),
                total: 0,
                next: None,
            });
        };
        let keys = base_sql::track_keys(sort, descending);
        let width = keys.len();
        let (indexed, covered) = order_index(sort);
        let walked = Walked {
            reach: after.offset.saturating_add(limit),
            indexed,
            kept: kept(filter, &counted.group, counted.effective_favorites),
        };
        let after_owned = after.clone();
        let scope = scope.clone();
        let read = counted.clone();

        // Share one WAL read snapshot across the person's head, artist
        // resolution, seed probes, offset key lookup, page read, and
        // personal count so they agree.
        let (items, next, inline_total, seen) = self
            .read("library.tracks.smart_list", move |conn| {
                let seen = scope.seen(conn)?;
                let nothing = |seen| Ok((Vec::new(), None, Some(0), seen));
                if seen.is_empty() {
                    return nothing(seen);
                }
                let user_id = &read.user_id;
                let favorites = read.effective_favorites;
                let plan = plan_track_rules(conn, user_id, &read.group, favorites, read.now_ms)?;
                let (plan, lead) = if favorites {
                    (plan, seen.track_page(walked, covered).0)
                } else {
                    by_genre(
                        conn,
                        &seen,
                        &read.memo,
                        plan,
                        read.genre.as_deref(),
                        walked,
                        covered,
                    )?
                };
                let Some((seeded, mode)) = plan.active_dispatch() else {
                    return nothing(seen);
                };
                let short = read.short;
                let lean_sort =
                    if !seen.is_everything() && read.group.rules.is_empty() && short.is_none() {
                        ViewTrackSort::from_sort(sort)
                    } else {
                        None
                    };
                let walk = || {
                    build_walk_binds(
                        &plan,
                        user_id,
                        sort,
                        after_owned.seed,
                        favorites,
                        &read.filter_values,
                    )
                };
                let start = if let Some(key) = &after_owned.key {
                    Start::After(key.clone())
                } else if after_owned.offset == 0 {
                    Start::Top
                } else {
                    let key_sql = smart_key_at_sql(seeded, mode, short, sort, descending, lead);
                    let mut key_binds = walk();
                    key_binds.extend([count(1), count(after_owned.offset - 1)]);
                    seen.rows(conn, &key_sql, &key_binds, |row| key_of(row, width))?
                        .into_iter()
                        .next()
                        .map_or(Start::PastEnd, Start::After)
                };
                let (items, next) = match start {
                    Start::PastEnd => (Vec::new(), None),
                    Start::Top | Start::After(_) => {
                        let after_cursor = matches!(start, Start::After(_));
                        let page_shape = ViewPageShape {
                            descending,
                            after_cursor,
                        };
                        let lean_page = lean_sort.and_then(|lean_sort| {
                            if !seeded && read.unfiltered_toolbar {
                                let lean_lead = ViewPageLead::from_lead(lead)?;
                                Some((
                                    crate::local::view::sql::view_track_page(
                                        lean_sort, page_shape, lean_lead,
                                    ),
                                    Vec::new(),
                                ))
                            } else if read.genre_only_toolbar
                                && let Some(genre) = &read.genre
                            {
                                if seeded {
                                    let rule = ViewNarrowRule::from_rule(lead.rule())?;
                                    Some((
                                        crate::local::view::sql::view_genre_seeded_track_page(
                                            lean_sort, page_shape, rule,
                                        ),
                                        vec![Value::Text(genre.clone())],
                                    ))
                                } else {
                                    let lean_lead = ViewPageLead::from_lead(lead)?;
                                    Some((
                                        crate::local::view::sql::view_genre_track_walk(
                                            lean_sort, page_shape, lean_lead,
                                        ),
                                        vec![
                                            Value::Text(genre.clone()),
                                            Value::Text(genre.clone()),
                                        ],
                                    ))
                                }
                            } else {
                                None
                            }
                        });
                        let (page_sql, page_binds) = if let Some((sql_text, mut binds)) = lean_page
                        {
                            if let Start::After(key) = &start {
                                binds.extend(base_sql::after_values(&keys, key));
                            }
                            binds.push(one_past(limit));
                            (sql_text, binds)
                        } else {
                            let shape = SmartTrackShape {
                                mode,
                                descending,
                                after_cursor,
                            };
                            let mut binds = walk();
                            if let Start::After(key) = &start {
                                binds.extend(base_sql::after_values(&keys, key));
                            }
                            binds.push(one_past(limit));
                            (smart_page_sql(seeded, short, sort, shape, lead), binds)
                        };
                        let keyed = seen.rows(conn, &page_sql, &page_binds, |row| {
                            Ok((track_row(row)?, key_of(row, width)?))
                        })?;
                        split_page(keyed, limit)
                    }
                };
                let inline_total = if personal {
                    Some(seen.total(conn, |conn, seen, lead| {
                        read.count_planned(conn, seen, lead, &plan)
                    })?)
                } else {
                    None
                };
                Ok((items, next, inline_total, seen))
            })
            .await?;

        let total = if let Some(total) = inline_total {
            total
        } else {
            let key = total_key("tracks", filter, &counted.group, None);
            let totals = self
                .seen_totals(
                    &seen,
                    &key,
                    false,
                    "library.tracks.smart_count",
                    move |conn, seen, lead| Ok(vec![counted.count(conn, seen, lead)?]),
                )
                .await?;
            first_total(&totals)
        };

        Ok(KeyedPage { items, total, next })
    }

    /// Letter index counts for the tracks [`Self::list_smart_tracks`] lists.
    pub(crate) async fn smart_track_letters(
        &self,
        scope: &ViewScope,
        user_id: &str,
        filter: &TrackFilter,
        sort: TrackSort,
    ) -> Result<Vec<u64>, StoreError> {
        let Some((counted, personal)) = self.counted_tracks(user_id, filter, sort).await? else {
            return Ok(vec![0; LETTERS]);
        };
        let seen = self.seen_in(scope).await?;
        if seen.is_empty() {
            return Ok(vec![0; LETTERS]);
        }
        let key = total_key("track letters", filter, &counted.group, Some(sort));
        // Share one WAL read snapshot across artist resolution, seed probes,
        // and letter counts so they agree.
        self.seen_totals(
            &seen,
            &key,
            personal,
            "library.tracks.smart_letters",
            move |conn, seen, lead| counted.letters(conn, seen, lead, sort),
        )
        .await
    }

    /// `filter` as caller `user_id`'s totals read it, and whether hearts,
    /// ratings or plays make them theirs alone; none when no track text
    /// matches.
    async fn counted_tracks(
        &self,
        user_id: &str,
        filter: &TrackFilter,
        sort: TrackSort,
    ) -> Result<Option<(Counted, bool)>, StoreError> {
        let Some((short, filter_values)) = self.track_filter(filter).await? else {
            return Ok(None);
        };
        let rules = filter.rules.clone().unwrap_or_else(|| TrackRulesFilter {
            user_id: user_id.to_owned(),
            group: TrackRuleGroup::default(),
            now_ms: 0,
        });
        let effective_favorites = filter.favorites_of.is_some() || sort == TrackSort::Favorited;
        let personal = effective_favorites || filter.rating.is_some() || rules.group.is_personal();
        Ok(Some((
            Counted {
                user_id: rules.user_id,
                group: rules.group,
                now_ms: rules.now_ms,
                short,
                genre: filter
                    .genre
                    .as_deref()
                    .map(|name| droppedneedle_kernel::db::fold_text(name.trim())),
                effective_favorites,
                unfiltered_toolbar: toolbar_unfiltered(filter, effective_favorites),
                genre_only_toolbar: filter.genre.is_some()
                    && toolbar_unfiltered_except_genre(filter, effective_favorites),
                filter_values,
                memo: self.catalog_memo(),
            },
            personal,
        )))
    }

    /// Resolve a batch of artist identifiers through live rows, aliases, and
    /// retired-into merges, returning `asked_id -> live_id`.
    pub(crate) async fn resolve_current_artists(
        &self,
        artist_ids: Vec<String>,
    ) -> Result<HashMap<String, String>, StoreError> {
        if artist_ids.is_empty() {
            return Ok(HashMap::new());
        }
        self.read("library.artists.resolve_current", move |conn| {
            Ok(resolve_artists_on_conn(conn, &artist_ids)?.0)
        })
        .await
    }
}

/// Evaluated smart playlist summary: `(track_count, cover_candidates)`.
pub(crate) type SmartPlaylistSummary = (u64, Vec<(String, Option<String>)>);

/// Evaluate one saved smart playlist's track count (clamped to `limit`) and
/// up to 8 distinct album cover candidates `(cover_url, release_group_mbid)`
/// inside an already-open WAL read snapshot.
pub(crate) fn evaluate_smart_playlist_summary(
    conn: &Connection,
    user_id: &str,
    plan: &SmartPlan,
    sort: SmartPlaylistSort,
    descending: bool,
    limit: Option<u32>,
) -> rusqlite::Result<SmartPlaylistSummary> {
    match plan {
        SmartPlan::Empty => Ok((0, Vec::new())),
        SmartPlan::Seeded {
            mode,
            seed,
            residual_json,
        } => {
            let mut values = seeded_cte_binds(user_id, seed, residual_json);
            values.extend(track_residual_pred_binds(user_id));
            if let Some(cap) = limit {
                values.push(Value::Integer(i64::from(cap)));
            }
            let text = sql::smart_playlist_summary_seeded(*mode, sort, descending, limit.is_some());
            let summary_rows = rows(conn, &text, &values, SmartPlaylistSummaryRow::read)?;
            let mut track_count = 0_u64;
            let mut covers = Vec::with_capacity(8);
            for row in summary_rows {
                if row.row_kind == 0 {
                    track_count = unsigned(row.track_count);
                } else if let Some(cover_url) = row.cover_url {
                    covers.push((cover_url, row.release_group_mbid));
                }
            }
            Ok((track_count, covers))
        }
        SmartPlan::Catalog {
            mode,
            residual_json,
            complement,
        } => {
            let matched_total = if let Some(comp_arm) = complement
                && probe_arm(conn, user_id, comp_arm)? <= SEED_CAP
            {
                let live_total: i64 = scalar(conn, base_sql::TRACK_TOTAL.text(), &[])?;
                let comp_values =
                    seeded_cte_binds(user_id, &SeedBinds::from_arm(comp_arm.clone()), "[]");
                let comp_count: i64 =
                    scalar(conn, sql::SMART_PLAYLIST_SEEDED_COUNT.text(), &comp_values)?;
                unsigned(live_total).saturating_sub(unsigned(comp_count))
            } else {
                let mut count_values = vec![Value::Text(residual_json.clone())];
                count_values.extend(track_residual_pred_binds(user_id));
                let count_sql = sql::smart_playlist_catalog_count(*mode);
                scalar::<i64>(conn, &count_sql, &count_values).map(unsigned)?
            };
            let track_count = limit.map_or(matched_total, |cap| matched_total.min(u64::from(cap)));
            if track_count == 0 {
                return Ok((0, Vec::new()));
            }
            let mut cover_values = vec![Value::Text(residual_json.clone())];
            cover_values.extend(track_residual_pred_binds(user_id));
            let cover_sql = sql::smart_playlist_catalog_covers(*mode, sort, descending);
            let mut stmt = conn.prepare_cached(&cover_sql)?;
            let mut cursor = stmt.query(rusqlite::params_from_iter(cover_values.iter()))?;
            let mut seen_tracks = 0_u64;
            let mut seen_urls = HashSet::with_capacity(8);
            let mut covers = Vec::with_capacity(8);
            let track_cap = limit.map(u64::from);
            while let Some(row) = cursor.next()? {
                seen_tracks += 1;
                if track_cap.is_some_and(|cap| seen_tracks > cap) {
                    break;
                }
                let parsed = SmartPlaylistCoverRow::read(row)?;
                if let Some(cover_url) = parsed.cover_url
                    && seen_urls.insert(cover_url.clone())
                {
                    covers.push((cover_url, parsed.release_group_mbid));
                    if covers.len() == 8 {
                        break;
                    }
                }
            }
            Ok((track_count, covers))
        }
    }
}

/// The key a track total is remembered under. It names no user: shared
/// artist and genre rules reuse one total safely across people, and what
/// one person's view keeps is told apart by the view's own key. With no
/// rules it is the plain list's, so a narrowed list takes its part from
/// the total everyone's list already counted. Whichever fills it answers
/// for both: `TRACK_COUNT_LIKE`, `track_count_words` and the letters there
/// must count every filter as the catalog statements here do with the
/// `Everything` lead.
fn total_key(
    list: &str,
    filter: &TrackFilter,
    group: &TrackRuleGroup,
    sort: Option<TrackSort>,
) -> String {
    if group.rules.is_empty() {
        return match sort {
            Some(sort) => format!("{list} {sort:?} {filter:?}"),
            None => format!("{list} {filter:?}"),
        };
    }
    format!(
        "smart {list} sort={sort:?} q={:?} album={:?} artist={:?} genre={:?} formats={:?} without={} lossless={:?} rules={}",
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
