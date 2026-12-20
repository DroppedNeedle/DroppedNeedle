//! Saved smart playlist summary evaluation: track count clamped to the
//! playlist limit and up to 8 distinct album cover candidates, evaluated over
//! the reader's library view inside one WAL snapshot.

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::types::Value;

use super::eval::{seeded_cte_binds, track_residual_pred_binds};
use super::plan::{SEED_CAP, SeedBinds, SmartPlan, probe_arm};
use super::sql::{self, SmartPlaylistCoverRow, SmartPlaylistSummaryRow, SummarySort};
use crate::local::sql as base_sql;
use crate::local::store::{scalar, unsigned};
use crate::local::view::Seen;
use crate::local::view::kept::kept_rows;

/// Evaluated smart playlist summary: `(track_count, cover_candidates)`.
pub(crate) type SmartPlaylistSummary = (u64, Vec<(String, Option<String>)>);

/// Evaluate one saved smart playlist's track count (clamped to `limit`) and
/// up to 8 distinct album cover candidates `(cover_url, release_group_mbid)`
/// over the library `seen` shows, inside an already-open WAL read snapshot.
/// `at_ms` pins the personal sort joins to the same snapshot clock as the
/// playlist's pages.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_smart_playlist_summary(
    conn: &Connection,
    seen: &Seen,
    user_id: &str,
    plan: &SmartPlan,
    sort: SummarySort,
    descending: bool,
    limit: Option<u32>,
    at_ms: i64,
) -> rusqlite::Result<SmartPlaylistSummary> {
    match plan {
        SmartPlan::Empty => Ok((0, Vec::new())),
        SmartPlan::Seeded {
            mode,
            seed,
            residual_json,
        } => {
            let mut values = seeded_cte_binds(user_id, seed, residual_json);
            values.extend(sql::smart_sort_binds(sort.smart(), user_id, at_ms, true));
            values.extend(track_residual_pred_binds(user_id));
            if let Some(cap) = limit {
                values.push(Value::Integer(i64::from(cap)));
            }
            let has_limit = limit.is_some();
            let summary_rows = kept_rows(
                conn,
                seen,
                |rule| sql::smart_playlist_summary_seeded(*mode, sort, descending, has_limit, rule),
                &values,
                SmartPlaylistSummaryRow::read,
            )?;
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
            let matched_total = if let Some(comp_arm) =
                complement.as_ref().filter(|_| seen.is_everything())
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
                kept_rows(
                    conn,
                    seen,
                    |rule| sql::smart_playlist_catalog_count(*mode, rule),
                    &count_values,
                    |row| row.get::<_, i64>(0),
                )?
                .first()
                .copied()
                .map_or(0, unsigned)
            };
            let track_count = limit.map_or(matched_total, |cap| matched_total.min(u64::from(cap)));
            if track_count == 0 {
                return Ok((0, Vec::new()));
            }
            let mut cover_values = vec![Value::Text(residual_json.clone())];
            cover_values.extend(sql::smart_sort_binds(sort.smart(), user_id, at_ms, false));
            cover_values.extend(track_residual_pred_binds(user_id));
            let mut seen_tracks = 0_u64;
            let mut seen_urls = HashSet::with_capacity(8);
            let mut covers = Vec::with_capacity(8);
            let track_cap = limit.map(u64::from);
            seen.walk(
                conn,
                |rule| sql::smart_playlist_catalog_covers(*mode, sort, descending, rule),
                &cover_values,
                |row| {
                    seen_tracks += 1;
                    if track_cap.is_some_and(|cap| seen_tracks > cap) {
                        return Ok(false);
                    }
                    let parsed = SmartPlaylistCoverRow::read(row)?;
                    if let Some(cover_url) = parsed.cover_url
                        && seen_urls.insert(cover_url.clone())
                    {
                        covers.push((cover_url, parsed.release_group_mbid));
                    }
                    Ok(covers.len() < 8)
                },
            )?;
            Ok((track_count, covers))
        }
    }
}
