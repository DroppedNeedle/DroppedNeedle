//! SQLite execution for smart track filter rules over static `sql!` families.
//!
//! Dispatches planned queries from [`super::plan`] over a single WAL read
//! snapshot per request, respecting `effective_favorites` and bypassing shared
//! `LocalCatalog::totals` whenever the filter is personal. A list a person's
//! view narrows runs here too, with no rules when the request has none.

use std::collections::HashMap;

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::Connection;
use rusqlite::types::Value;

pub(crate) use super::binds::{
    Toolbar, build_walk_binds, effective_fav_binds, fold_letter_counts, residual_pred_binds,
    seeded_cte_binds, track_residual_pred_binds,
};
use super::binds::{
    TrackField, smart_key_at_sql, smart_letters_sql, smart_page_sql, track_toolbar,
};
use super::plan::{
    SEED_CAP, SeedArm, SeedBinds, SmartPlan, plan_track_rules, probe_arm, resolve_artists_on_conn,
};
use super::sql::{self, SmartLetterCount, SmartSort, SmartTrackShape, TrackMatch};
use super::{MembershipOperator, TrackRule, TrackRuleGroup};
use crate::local::sql as base_sql;
use crate::local::sqlite::{Start, first_total, key_of, split_page};
use crate::local::store::{
    CatalogMemo, LocalCatalog, count, rows, scalar, track_row, unsigned, window_row,
};
use crate::local::stores::{
    After, KeyedPage, LETTERS, StoreError, TrackFilter, TrackRecord, TrackRulesFilter, TrackSort,
    WindowTrack,
};
use crate::local::view::sql::{
    ViewCountLead, ViewFavTrackSort, ViewFewRemoved, ViewLead, ViewOffsetLead, ViewPageShape,
    ViewRule, ViewTrackSort,
};
use crate::local::view::{FILTER_KEEPS, Seen, Walked, every_row, one_past};

/// Whether an index holds the order, and whether it holds the album id too.
fn order_index(sort: SmartSort) -> (bool, bool) {
    let Some(base) = sort.base() else {
        return (false, false);
    };
    match base {
        TrackSort::Artist | TrackSort::Album => (true, true),
        TrackSort::Title | TrackSort::DateAdded => (true, false),
        // The hearts drive this order, not an index on the tracks.
        TrackSort::Favorited | TrackSort::Random | TrackSort::ServerPlays => (false, false),
    }
}

/// The share of the tracks `filter`'s own fields and its rules keep. For
/// format-only filters, reads the warm `library.stats.formats` memo share (or
/// 0.5 when cold) so common codecs like FLAC keep the sort-index walk instead
/// of sorting every member track.
fn kept(
    filter: &TrackFilter,
    toolbar: Toolbar<TrackField>,
    rules: &TrackRuleGroup,
    seen: &Seen,
    memo: &CatalogMemo,
) -> f64 {
    use TrackField::{Album, Artist, Favorites, Formats, Genre, Lossless, Q, Rating};
    let narrow = toolbar.any(&[Q, Album, Artist, Rating, Favorites]);
    let other_broad = toolbar.any(&[Genre, Lossless]) || !rules.is_empty();
    let format_only = !narrow && !other_broad && toolbar.any(&[Formats]);
    if narrow {
        0.0
    } else if format_only {
        seen.revision()
            .and_then(|rev| memo.recall_tallies(rev, "library.stats.formats"))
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
    }
}

/// Number of indexed tracks carrying `genre` (capped at `SEED_CAP + 1`),
/// remembered per catalog revision in `memo`.
pub fn genre_track_count(
    conn: &Connection,
    memo: &CatalogMemo,
    genre: &str,
) -> rusqlite::Result<u64> {
    // A genre's probe names no user; read `conn`'s own snapshot revision so
    // a carried revision can never mix with a newer connection.
    let revision: i64 = scalar(conn, base_sql::CATALOG_REVISION.text(), &[])?;
    if let Some(tracks) = memo.genre_tracks(revision, genre) {
        return Ok(tracks);
    }
    let tracks = probe_arm(conn, "", &SeedArm::Genre(genre.to_owned()))?;
    memo.keep_genre_tracks(revision, genre, tracks);
    Ok(tracks)
}

/// How a narrowed list reads, and where it starts: the plan, seeded by the
/// genre filter where that genre's tracks are fewer than the rows the
/// cheapest lead reads. The genre's own share of the tracks, once probed,
/// is the share a walk keeps.
pub fn by_genre(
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
    let tracks = genre_track_count(conn, memo, genre)?;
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
        seed: Box::new(SeedBinds::from_arm(arm)),
        residual_json: residual_json.clone(),
    };
    Ok((seeded, lead))
}

/// One track list's filter as a total reads it.
#[derive(Clone)]
struct Counted {
    user_id: String,
    group: TrackRuleGroup,
    now_ms: i64,
    sound_enabled: bool,
    sound_revision: Option<u64>,
    short: Option<ListLen>,
    genre: Option<String>,
    effective_favorites: bool,
    toolbar: Toolbar<TrackField>,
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
            self.sound_enabled,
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
                sound_tag: _,
            } => {
                if lead == ViewLead::Everything && self.toolbar.is_empty() && self.short.is_none() {
                    // No rule and no filter: the maintained count of every track.
                    // Matches `no_view`'s `TRACK_TOTAL` (which includes indexed
                    // tracks on retired albums, though albums are emptied before
                    // retirement).
                    if self.group.is_empty() {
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
                            sql::smart_track_seeded_count_like(TrackMatch::All, lead.rule());
                        let comp_count: i64 = scalar(conn, &comp_sql, &comp_values)?;
                        return Ok(unsigned(live_total).saturating_sub(unsigned(comp_count)));
                    }
                }
                if self.toolbar.is_empty()
                    && self.short.is_none()
                    && !self.effective_favorites
                    && self.group.groups.is_empty()
                    && self.group.rules.len() == 1
                    && let TrackRule::SoundTag { op, value: tag } = &self.group.rules[0]
                {
                    if !self.sound_enabled {
                        return Ok(0);
                    }
                    let version = droppedneedle_library::sound::serving_version_on(conn)?;
                    if version == 0 {
                        return Ok(0);
                    }
                    if *op == MembershipOperator::Is || lead == ViewLead::Everything {
                        let count_sql = sql::smart_track_sound_tag_count(lead.rule());
                        let matched = unsigned(seen.scalar::<i64>(
                            conn,
                            &count_sql,
                            &[
                                Value::Integer(version),
                                Value::Text(tag.as_str().to_owned()),
                            ],
                        )?);
                        return match op {
                            MembershipOperator::Is => Ok(matched),
                            MembershipOperator::IsNot => {
                                let live_total: i64 =
                                    scalar(conn, base_sql::TRACK_TOTAL.text(), &[])?;
                                Ok(unsigned(live_total).saturating_sub(matched))
                            }
                        };
                    }
                }
                if self.toolbar.is_empty()
                    && self.short.is_none()
                    && self.group.is_empty()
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
        if lead == ViewLead::Everything && self.group.is_empty() {
            let mut values: Vec<Value> = if self.effective_favorites {
                vec![Value::Text(self.user_id.clone())]
            } else {
                Vec::new()
            };
            values.extend(self.filter_values.iter().cloned());
            values.push(every_row());
            let text = match self.short {
                Some(short) => base_sql::track_letters_words(short, sort, self.effective_favorites),
                None => base_sql::track_letters_like(sort, self.effective_favorites),
            };
            return rows(conn, &text, &values, base_sql::LetterCount::read)
                .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))));
        }
        if self.toolbar.is_empty()
            && self.group.is_empty()
            && let Some(count_lead) = crate::local::view::sql::ViewCountLead::from_lead(lead)
            && let Some(letter_sort) = crate::local::view::sql::ViewTrackLetterSort::from_sort(sort)
        {
            let text = crate::local::view::sql::view_track_letters(letter_sort, count_lead);
            return seen
                .rows(conn, &text, &[], base_sql::LetterCount::read)
                .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))));
        }
        let plan = self.plan(conn, seen, lead)?;
        let Some((seeded, mode)) = plan.active_dispatch() else {
            return Ok(vec![0; LETTERS]);
        };
        let mut values = build_walk_binds(
            &plan,
            &self.user_id,
            sort.into(),
            0,
            self.now_ms,
            self.effective_favorites,
            &self.filter_values,
        );
        values.push(every_row());
        let text = smart_letters_sql(seeded, mode, self.short, sort, lead);
        seen.rows(conn, &text, &values, SmartLetterCount::read)
            .map(|list| fold_letter_counts(list.into_iter().map(|r| (r.letter, r.counted))))
    }
}

/// One page of streamable tracks the view keeps inside an already-open WAL
/// snapshot, filtered by the filter's smart [`TrackRuleGroup`] when present.
/// `sound_revision` must be captured from `memo` before opening the WAL
/// snapshot so a concurrent `topics::SOUND` bump cannot poison `memo`.
#[allow(clippy::too_many_arguments)]
pub fn list_smart_tracks_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    sound_revision: Option<u64>,
    user_id: &str,
    filter: &TrackFilter,
    short: Option<ListLen>,
    filter_values: Vec<Value>,
    sort: SmartSort,
    descending: bool,
    limit: u64,
    after: &After,
) -> rusqlite::Result<KeyedPage<TrackRecord>> {
    list_smart_tracks_with_total(
        conn,
        seen,
        memo,
        sound_revision,
        user_id,
        filter,
        short,
        filter_values,
        sort,
        descending,
        limit,
        after,
        track_row,
        true,
    )
}

/// [`list_smart_tracks_on_conn`] for a served window: only the id and
/// duration are mapped, and the caller's known length skips the count walk.
#[allow(clippy::too_many_arguments)]
pub fn list_smart_tracks_window_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    sound_revision: Option<u64>,
    user_id: &str,
    filter: &TrackFilter,
    short: Option<ListLen>,
    filter_values: Vec<Value>,
    sort: SmartSort,
    descending: bool,
    limit: u64,
    after: &After,
) -> rusqlite::Result<KeyedPage<WindowTrack>> {
    list_smart_tracks_with_total(
        conn,
        seen,
        memo,
        sound_revision,
        user_id,
        filter,
        short,
        filter_values,
        sort,
        descending,
        limit,
        after,
        window_row,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn list_smart_tracks_with_total<T, R>(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    sound_revision: Option<u64>,
    user_id: &str,
    filter: &TrackFilter,
    short: Option<ListLen>,
    filter_values: Vec<Value>,
    sort: SmartSort,
    descending: bool,
    limit: u64,
    after: &After,
    read_row: R,
    count_total: bool,
) -> rusqlite::Result<KeyedPage<T>>
where
    T: Send,
    R: Fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
{
    if seen.is_empty() {
        return Ok(KeyedPage {
            items: Vec::new(),
            total: 0,
            next: None,
        });
    }
    if sort.base().is_none() && short.is_some() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let (read, personal) = Counted::from_parts(
        user_id,
        filter,
        sort,
        short,
        filter_values,
        memo,
        sound_revision,
    );
    let keys = sql::smart_sort_keys(sort, descending);
    let width = keys.len();
    let user_id = &read.user_id;
    let favorites = read.effective_favorites;
    // Lean favorites path: skips `plan_track_rules` probe, 7-way seed UNION,
    // and full `TRACK_SCOPE` when only the favorites filter is active.
    if !seen.is_everything()
        && read.group.is_empty()
        && read.toolbar.only(TrackField::Favorites)
        && after.offset == 0
        && let Some(fav_sort) = sort.base().and_then(ViewFavTrackSort::from_sort)
    {
        let after_cursor = after.key.is_some();
        let shape = ViewPageShape {
            descending,
            after_cursor,
        };
        let rule = seen.walk_rule(false);
        let mut binds = vec![Value::Text(user_id.clone())];
        if let Some(key) = &after.key {
            binds.extend(base_sql::after_values(&keys, key));
        }
        binds.push(one_past(limit));
        let page_sql = crate::local::view::sql::view_favorite_track_page(fav_sort, shape, rule);
        let keyed = seen.rows(conn, &page_sql, &binds, |row| {
            Ok((read_row(row)?, key_of(row, width)?))
        })?;
        let (items, next) = split_page(keyed, limit);
        let total = if !count_total || (!after_cursor && next.is_none()) {
            items.len() as u64
        } else {
            let count_sql = crate::local::view::sql::view_favorite_track_count(rule);
            unsigned(seen.scalar::<i64>(conn, &count_sql, &[Value::Text(user_id.clone())])?)
        };
        return Ok(KeyedPage { items, total, next });
    }
    // Lean FTS word-search path: drives straight from `local_tracks_fts` with
    // a mode-split view predicate on both the page and the total, never
    // `CROSS JOIN`ing from `library_user_albums`.
    if !seen.is_everything()
        && read.group.is_empty()
        && !favorites
        && after.offset == 0
        && let Some(short_len) = short
        && let Some(lean_sort) = sort.base().and_then(ViewTrackSort::from_sort)
    {
        let after_cursor = after.key.is_some();
        let shape = ViewPageShape {
            descending,
            after_cursor,
        };
        let rule = seen.walk_rule(false);
        let mut binds = read.filter_values.clone();
        if let Some(key) = &after.key {
            binds.extend(base_sql::after_values(&keys, key));
        }
        binds.push(one_past(limit));
        let page_sql =
            crate::local::view::sql::view_track_words_page(short_len, lean_sort, shape, rule);
        let keyed = seen.rows(conn, &page_sql, &binds, |row| {
            Ok((read_row(row)?, key_of(row, width)?))
        })?;
        let (items, next) = split_page(keyed, limit);
        let key = total_key("tracks", filter, &read, None);
        let total = if !count_total || (!after_cursor && next.is_none()) {
            items.len() as u64
        } else {
            let count_sql = crate::local::view::sql::view_track_words_count(short_len, rule);
            let totals =
                seen.artist_totals_on_conn(conn, &read.memo, &key, personal, |conn, seen| {
                    Ok(vec![unsigned(seen.scalar::<i64>(
                        conn,
                        &count_sql,
                        &read.filter_values,
                    )?)])
                })?;
            first_total(&totals)
        };
        return Ok(KeyedPage { items, total, next });
    }
    let (indexed, covered) = order_index(sort);
    let walked = Walked {
        reach: after.offset.saturating_add(limit),
        indexed,
        kept: kept(filter, read.toolbar, &read.group, seen, &read.memo),
    };
    let key = total_key("tracks", filter, &read, None);
    let plan = plan_track_rules(
        conn,
        user_id,
        &read.group,
        favorites,
        read.now_ms,
        read.sound_enabled,
    )?;
    let (plan, raw_lead) = if favorites {
        (plan, seen.track_page(walked, covered).0)
    } else {
        by_genre(
            conn,
            seen,
            &read.memo,
            plan,
            read.genre.as_deref(),
            walked,
            covered,
        )?
    };
    // Narrow indexed predicates on `local_tracks` (FTS, single album, single
    // artist) must keep `local_tracks` first so SQLite uses their index
    // instead of `CROSS JOIN`ing from `library_user_albums`.
    let lead = if short.is_some() || filter.album_id.is_some() || filter.artist_id.is_some() {
        match seen.rule() {
            ViewRule::Mine => seen.over_songs(ViewLead::Walk),
            ViewRule::NotMine => seen.over_songs(ViewLead::Rest),
            _ => raw_lead,
        }
    } else {
        raw_lead
    };
    let Some((seeded, mode)) = plan.active_dispatch() else {
        return Ok(KeyedPage {
            items: Vec::new(),
            total: 0,
            next: None,
        });
    };
    let lean_sort = if !seen.is_everything() && read.group.is_empty() && short.is_none() {
        sort.base().and_then(ViewTrackSort::from_sort)
    } else {
        None
    };
    let walk = || {
        build_walk_binds(
            &plan,
            user_id,
            sort,
            after.seed,
            read.now_ms,
            favorites,
            &read.filter_values,
        )
    };
    // When paging by offset, compute total first so offsets past the end skip
    // scanning/sorting completely (and reuse that total below).
    let total = if count_total && after.key.is_none() && after.offset > 0 {
        let computed = if personal {
            seen.song_total(conn, |conn, seen, lead| {
                read.count_planned(conn, seen, lead, &plan)
            })?
        } else {
            let totals = seen.song_totals_on_conn_guarded(
                conn,
                &read.memo,
                &key,
                false,
                read.sound_revision,
                |conn, seen, lead| Ok(vec![read.count(conn, seen, lead)?]),
            )?;
            first_total(&totals)
        };
        if after.offset >= computed {
            return Ok(KeyedPage {
                items: Vec::new(),
                total: computed,
                next: None,
            });
        }
        Some(computed)
    } else {
        None
    };
    // Album-driven offset pages (`Members|Removed`) sort once with LIMIT/OFFSET
    // instead of sorting twice (once for key_at, once for the page).
    // Whole-library few-removal offset pages run a single covering-index CTE
    // statement with zero filter binds over the offset walk.
    let (items, next) = if after.key.is_none()
        && after.offset > 0
        && !seeded
        && read.toolbar.is_empty()
        && let Some(lean_sort) = lean_sort
        && let Some(offset_lead) = ViewOffsetLead::from_lead(lead)
    {
        let page_sql =
            crate::local::view::sql::view_track_offset_page(lean_sort, descending, offset_lead);
        let page_binds = [one_past(limit), count(after.offset)];
        let keyed = seen.rows(conn, &page_sql, &page_binds, |row| {
            Ok((read_row(row)?, key_of(row, width)?))
        })?;
        split_page(keyed, limit)
    } else if after.key.is_none()
        && after.offset >= 64
        && !seeded
        && read.toolbar.is_empty()
        && seen.is_few_removed()
        && !seen.by_song()
        && let Some(lean_sort) = lean_sort
    {
        let page_sql = crate::local::view::sql::view_track_few_removed_offset_page(
            lean_sort,
            descending,
            ViewFewRemoved::WalkWholeNotIn,
        );
        let page_binds = [count(after.offset), one_past(limit)];
        let keyed = seen.rows(conn, &page_sql, &page_binds, |row| {
            Ok((read_row(row)?, key_of(row, width)?))
        })?;
        split_page(keyed, limit)
    } else {
        let start = if let Some(key) = &after.key {
            Start::After(key.clone())
        } else if after.offset == 0 {
            Start::Top
        } else if !seeded
            && read.toolbar.is_empty()
            && let Some(lean_sort) = lean_sort
            && let Some(lean_lead) = seen.page_lead(lead)
        {
            let key_sql =
                crate::local::view::sql::view_track_key_at(lean_sort, descending, lean_lead);
            let key_binds = [count(1), count(after.offset - 1)];
            seen.rows(conn, &key_sql, &key_binds, |row| key_of(row, width))?
                .into_iter()
                .next()
                .map_or(Start::PastEnd, Start::After)
        } else {
            let key_sql = smart_key_at_sql(seeded, mode, short, sort, descending, lead);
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
                let page_shape = ViewPageShape {
                    descending,
                    after_cursor,
                };
                let lean_page = lean_sort.and_then(|lean_sort| {
                    if !seeded && read.toolbar.is_empty() {
                        let lean_lead = seen.page_lead(lead)?;
                        Some((
                            crate::local::view::sql::view_track_page(
                                lean_sort, page_shape, lean_lead,
                            ),
                            Vec::new(),
                        ))
                    } else if !seeded && read.toolbar.only(TrackField::Formats) {
                        let lean_lead = seen.page_lead(lead)?;
                        let wrapped = format!(
                            ",{},",
                            filter
                                .formats
                                .iter()
                                .map(|f| f.trim().to_ascii_lowercase())
                                .collect::<Vec<_>>()
                                .join(",")
                        );
                        Some((
                            crate::local::view::sql::view_track_format_page(
                                lean_sort,
                                page_shape,
                                lean_lead,
                                filter.without_formats,
                            ),
                            vec![Value::Text(wrapped)],
                        ))
                    } else if read.toolbar.only(TrackField::Genre)
                        && let Some(genre) = &read.genre
                    {
                        if seeded {
                            let rule = seen.walk_rule(false);
                            Some((
                                crate::local::view::sql::view_genre_seeded_track_page(
                                    lean_sort, page_shape, rule,
                                ),
                                vec![Value::Text(genre.clone())],
                            ))
                        } else {
                            let lean_lead = seen.page_lead(lead)?;
                            Some((
                                crate::local::view::sql::view_genre_track_walk(
                                    lean_sort, page_shape, lean_lead,
                                ),
                                vec![Value::Text(genre.clone())],
                            ))
                        }
                    } else {
                        None
                    }
                });
                let (page_sql, page_binds) = if let Some((sql_text, mut binds)) = lean_page {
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
                    Ok((read_row(row)?, key_of(row, width)?))
                })?;
                split_page(keyed, limit)
            }
        }
    };
    let total = if !count_total {
        items.len() as u64
    } else {
        match total {
            Some(total) => total,
            None if after.key.is_none() && after.offset == 0 && next.is_none() => {
                items.len() as u64
            }
            None if personal => seen.song_total(conn, |conn, seen, lead| {
                read.count_planned(conn, seen, lead, &plan)
            })?,
            None => {
                let totals = seen.song_totals_on_conn_guarded(
                    conn,
                    &read.memo,
                    &key,
                    false,
                    read.sound_revision,
                    |conn, seen, lead| Ok(vec![read.count(conn, seen, lead)?]),
                )?;
                first_total(&totals)
            }
        }
    };
    Ok(KeyedPage { items, total, next })
}

/// Letter index counts for the tracks [`list_smart_tracks_on_conn`] lists,
/// inside an already-open WAL snapshot. `sound_revision` must be captured
/// before opening the WAL snapshot.
#[allow(clippy::too_many_arguments)]
pub fn smart_track_letters_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    sound_revision: Option<u64>,
    user_id: &str,
    filter: &TrackFilter,
    short: Option<ListLen>,
    filter_values: Vec<Value>,
    sort: TrackSort,
) -> rusqlite::Result<Vec<u64>> {
    if seen.is_empty() {
        return Ok(vec![0; LETTERS]);
    }
    let (counted, personal) = Counted::from_parts(
        user_id,
        filter,
        sort.into(),
        short,
        filter_values,
        memo,
        sound_revision,
    );
    let key = total_key("track letters", filter, &counted, Some(sort));
    seen.song_totals_on_conn_guarded(
        conn,
        memo,
        &key,
        personal,
        counted.sound_revision,
        |conn, seen, lead| counted.letters(conn, seen, lead, sort),
    )
}

impl Counted {
    fn from_parts(
        user_id: &str,
        filter: &TrackFilter,
        sort: SmartSort,
        short: Option<ListLen>,
        filter_values: Vec<Value>,
        memo: &CatalogMemo,
        sound_revision: Option<u64>,
    ) -> (Self, bool) {
        let rules = filter.rules.clone().unwrap_or_else(|| TrackRulesFilter {
            user_id: user_id.to_owned(),
            group: TrackRuleGroup::default(),
            now_ms: 0,
            sound_enabled: false,
        });
        let effective_favorites = filter.favorites_of.is_some() || sort == SmartSort::Favorited;
        let sound_revision = rules.group.uses_sound().then_some(sound_revision).flatten();
        let sound_untracked = rules.group.uses_sound() && sound_revision.is_none();
        let personal = effective_favorites
            || filter.rating.is_some()
            || rules.group.is_personal()
            || rules.group.uses_clock()
            || sound_untracked;
        (
            Self {
                user_id: rules.user_id,
                group: rules.group,
                now_ms: rules.now_ms,
                sound_enabled: rules.sound_enabled,
                sound_revision,
                short,
                genre: filter
                    .genre
                    .as_deref()
                    .map(|name| droppedneedle_kernel::db::fold_text(name.trim())),
                effective_favorites,
                toolbar: track_toolbar(filter, effective_favorites),
                filter_values,
                memo: memo.clone(),
            },
            personal,
        )
    }
}

impl LocalCatalog {
    /// Resolve a batch of artist identifiers through live rows, aliases, and
    /// retired-into merges, returning `asked_id -> live_id`.
    pub async fn resolve_current_artists(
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
    counted: &Counted,
    sort: Option<TrackSort>,
) -> String {
    let group = &counted.group;
    if group.is_empty() {
        return match sort {
            Some(sort) => format!("{list} {sort:?} {filter:?}"),
            None => format!("{list} {filter:?}"),
        };
    }
    let sound_suffix = match counted.sound_revision {
        Some(rev) => format!(" sound={}:{rev}", counted.sound_enabled),
        None if group.uses_sound() => format!(" sound={}:0", counted.sound_enabled),
        None => String::new(),
    };
    format!(
        "smart {list} sort={sort:?} q={:?} album={:?} artist={:?} genre={:?} formats={:?} without={} lossless={:?} rules={}{sound_suffix}",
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
