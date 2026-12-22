//! One page of a smart or narrowed album list: picks the lean statement
//! a page can run (favourites, missing tracks, few-removal offsets, format,
//! text and toolbar pages, over-fetch) before the planned smart walk.

use rusqlite::types::Value;
use rusqlite::{Connection, Row};

use super::eval::{
    AlbumField, AlbumSmartPlan, Counted, build_walk_binds, choose_genre_exists, total_key, walked,
};
use super::sql::{self as albums_sql, SmartAlbumShape};
use crate::local::sql as base_sql;
use crate::local::sqlite::{Start, albums_by_id_on_conn, first_total, key_of, split_page};
use crate::local::store::{CatalogMemo, count, unsigned};
use crate::local::stores::{After, AlbumFilter, AlbumRecord, AlbumSort, KeyedPage};
use crate::local::view::sql::{
    ViewAlbumSort, ViewFavAlbumSort, ViewFewRemoved, ViewLead, ViewOverfetchAlbumSort,
    ViewPageShape, ViewRule,
};
use crate::local::view::{Seen, one_past};

/// A key page's row as its album id, the last key column, and its key.
fn keyed_id(width: usize) -> impl Fn(&Row<'_>) -> rusqlite::Result<(String, Vec<Value>)> {
    move |row| {
        let key = key_of(row, width)?;
        Ok((row.get(width - 1)?, key))
    }
}

/// Which total-count path matches the page query that ran in [`list_smart_album_ids_page`].
enum PageTotalMode {
    Empty,
    Favorites,
    Missing,
    Planned { lead: ViewLead },
}

/// One keyset/offset page of matching album ids inside an already-open WAL
/// snapshot, caching `read.plan(conn)` into `cached_plan` so callers paging
/// across keysets or computing totals never plan the query twice.
#[allow(clippy::too_many_arguments)]
fn list_smart_album_ids_page(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    read: &Counted,
    cached_plan: &mut Option<AlbumSmartPlan>,
    filter: &AlbumFilter,
    sort: AlbumSort,
    descending: bool,
    limit: u64,
    after: &After,
) -> rusqlite::Result<(Vec<String>, Option<Vec<Value>>, PageTotalMode)> {
    if seen.is_empty() {
        return Ok((Vec::new(), None, PageTotalMode::Empty));
    }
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
        return Ok((ids, next, PageTotalMode::Favorites));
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
        return Ok((ids, next, PageTotalMode::Missing));
    }
    let walked = walked(
        filter,
        read,
        seen,
        memo,
        sort,
        after.offset.saturating_add(limit),
    );
    let plan = match cached_plan {
        Some(plan) => plan,
        None => cached_plan.insert(read.plan(conn)?),
    };
    let Some((seeded, mode)) = plan.active_dispatch() else {
        return Ok((Vec::new(), None, PageTotalMode::Empty));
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
            plan,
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
                    } else if let Some((ls, lean_lead)) = lean_filtered {
                        let (lean_lead, genre_exists) = choose_genre_exists(
                            conn,
                            memo,
                            seen,
                            filter.genre.as_deref(),
                            lean_lead,
                        )?;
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
    Ok((ids, next, PageTotalMode::Planned { lead }))
}

/// Every album id matching `filter` in `seen`, paged keyset-by-keyset inside an
/// already-open WAL snapshot without hydrating full album rows or running a
/// total count query.
pub(crate) fn list_matching_album_ids_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    user_id: &str,
    filter: &AlbumFilter,
) -> rusqlite::Result<Vec<String>> {
    const PAGE_LIMIT: u64 = 2000;
    if seen.is_empty() {
        return Ok(Vec::new());
    }
    let (read, _) = Counted::of(user_id, filter, AlbumSort::Name);
    let mut cached_plan = None;
    let mut ids = Vec::new();
    let mut cursor: Option<Vec<Value>> = None;
    loop {
        let after = After {
            seed: 0,
            key: cursor,
            offset: 0,
        };
        let (page, next, _) = list_smart_album_ids_page(
            conn,
            seen,
            memo,
            &read,
            &mut cached_plan,
            filter,
            AlbumSort::Name,
            false,
            PAGE_LIMIT,
            &after,
        )?;
        ids.extend(page);
        match next {
            Some(next_key) => cursor = Some(next_key),
            None => break,
        }
    }
    Ok(ids)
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
    let mut cached_plan = None;
    let (ids, next, total_mode) = list_smart_album_ids_page(
        conn,
        seen,
        memo,
        &read,
        &mut cached_plan,
        filter,
        sort,
        descending,
        limit,
        after,
    )?;
    if matches!(total_mode, PageTotalMode::Empty) {
        return Ok(KeyedPage {
            items: Vec::new(),
            total: 0,
            next: None,
        });
    }
    let items = albums_by_id_on_conn(conn, &ids)?;
    let total = match total_mode {
        PageTotalMode::Empty => 0,
        PageTotalMode::Favorites => {
            if after.key.is_none() && next.is_none() {
                items.len() as u64
            } else {
                let rule = seen.walk_rule(false);
                let count_sql = crate::local::view::sql::view_favorite_album_count(rule);
                unsigned(seen.scalar::<i64>(conn, &count_sql, &[Value::Text(read.user_id)])?)
            }
        }
        PageTotalMode::Missing => {
            if after.key.is_none() && next.is_none() {
                items.len() as u64
            } else if let Some(missing_json) = filter.missing_album_ids.as_ref() {
                let rule = seen.walk_rule(true);
                let count_sql = crate::local::view::sql::view_album_missing_count(rule);
                unsigned(seen.scalar::<i64>(
                    conn,
                    &count_sql,
                    &[Value::Text(missing_json.clone())],
                )?)
            } else {
                items.len() as u64
            }
        }
        PageTotalMode::Planned { lead } => {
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
                let (count_lead, genre_exists) =
                    choose_genre_exists(conn, memo, seen, filter.genre.as_deref(), count_lead)?;
                let text =
                    crate::local::view::sql::view_album_filtered_count(count_lead, genre_exists);
                unsigned(seen.scalar::<i64>(conn, &text, &read.filter_values)?)
            } else if personal {
                let plan = match cached_plan.take() {
                    Some(plan) => plan,
                    None => read.plan(conn)?,
                };
                seen.total(conn, |conn, seen, lead| {
                    read.count_planned(conn, memo, seen, lead, plan.clone())
                })?
            } else {
                let key = total_key("albums", filter, &read.group, None);
                let totals = seen.totals_on_conn(conn, memo, &key, false, |conn, seen, lead| {
                    Ok(vec![read.count(conn, memo, seen, lead)?])
                })?;
                first_total(&totals)
            }
        }
    };
    Ok(KeyedPage { items, total, next })
}
