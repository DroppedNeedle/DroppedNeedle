//! Carry v2 `user_section_prefs` rows:
//!
//! - `discover` and `sidebar` rows land in `main.app_section_prefs`.
//! - `home` rows never enter `main.app_section_prefs`; users who switched off
//!   at least one known Home widget receive an `app_page_layouts` v1 document
//!   (matching migration 0204), while untouched / enabled-only users stay
//!   rowless so the house or built-in default applies cleanly.

use std::collections::{BTreeMap, HashSet};

use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::{Map, Value};

use super::sql::{self, HomeSectionPrefRow, NonHomeSectionPrefCounts};
use super::{CarryError, SectionResult};

const YEAR_IN_REVIEW_KEY: &str = "year_in_review_card";

/// Canonical default Home board widgets in order: `(key, width, optional rows)`.
/// Kept aligned with migration `0204_page_layouts.sql` and `BuiltinHomeWidget::ALL`.
const HOME_DEFAULTS: &[(&str, &str, Option<u8>)] = &[
    ("your_music_card", "three_quarter", None),
    ("import_card", "quarter", None),
    ("now_playing_card", "full", None),
    ("popular_albums", "full", None),
    ("trending_artists", "full", None),
    ("discover_preview_card", "full", None),
    ("weekly_exploration", "full", None),
    ("your_top_albums", "full", None),
    ("recently_played", "full", None),
    ("recently_added", "full", None),
    ("new_from_your_artists", "full", None),
    ("genre_list", "full", Some(2)),
    ("favorite_artists", "full", None),
    ("library_artists", "full", None),
    ("library_albums", "full", None),
    ("latest_releases", "full", None),
    ("anniversaries", "full", None),
];

fn is_known_home_key(key: &str) -> bool {
    key == YEAR_IN_REVIEW_KEY || HOME_DEFAULTS.iter().any(|(k, _, _)| *k == key)
}

fn to_count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

#[derive(Default)]
struct HomeAcc {
    disabled: HashSet<String>,
    max_updated_at: i64,
}

fn build_home_layout_json(disabled: &HashSet<String>) -> Result<String, CarryError> {
    let show_year_in_review = !disabled.contains(YEAR_IN_REVIEW_KEY);
    let mut items = Vec::with_capacity(HOME_DEFAULTS.len());
    let mut hidden = Vec::new();
    for &(key, width, rows) in HOME_DEFAULTS {
        if disabled.contains(key) {
            hidden.push(Value::String(key.to_owned()));
        } else {
            let mut obj = Map::new();
            obj.insert("id".to_owned(), Value::String(format!("bi_{key}")));
            obj.insert("kind".to_owned(), Value::String("builtin".to_owned()));
            obj.insert("widget".to_owned(), Value::String(key.to_owned()));
            obj.insert("width".to_owned(), Value::String(width.to_owned()));
            if let Some(count) = rows {
                obj.insert("rows".to_owned(), Value::Number(count.into()));
            }
            items.push(Value::Object(obj));
        }
    }
    let mut doc = Map::new();
    doc.insert("version".to_owned(), Value::Number(1u8.into()));
    doc.insert(
        "show_year_in_review".to_owned(),
        Value::Bool(show_year_in_review),
    );
    doc.insert("items".to_owned(), Value::Array(items));
    doc.insert("hidden".to_owned(), Value::Array(hidden));
    serde_json::to_string(&Value::Object(doc))
        .map_err(|error| CarryError::Io(format!("failed to encode Home layout JSON: {error}")))
}

/// Carry `bundle."section_pref"` into `main.app_section_prefs` (Discover &
/// Sidebar) and `main.app_page_layouts` (disabled Home switches).
pub(crate) fn apply(conn: &Connection, dry_run: bool) -> Result<SectionResult, CarryError> {
    let NonHomeSectionPrefCounts {
        total,
        new,
        identical,
    } = conn.query_row(
        sql::SECTION_PREFS_NON_HOME_COUNTS.text(),
        [],
        NonHomeSectionPrefCounts::read,
    )?;

    let mut result = SectionResult {
        rows: to_count(total),
        ..SectionResult::default()
    };
    result.counts.skipped_identical = to_count(identical);
    let non_home_landed = if dry_run {
        to_count(new)
    } else {
        let inserted = conn.execute(sql::SECTION_PREFS_INSERT_NON_HOME.text(), [])? as u64;
        result.written += inserted;
        inserted
    };
    result.counts.imported = non_home_landed;
    result.counts.conflict_kept_existing = to_count(total)
        .saturating_sub(to_count(identical))
        .saturating_sub(non_home_landed);

    let mut stmt = conn.prepare(sql::SECTION_PREFS_HOME_ROWS.text())?;
    let home_rows = stmt
        .query_map([], HomeSectionPrefRow::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    result.rows += home_rows.len() as u64;

    let mut per_user: BTreeMap<String, HomeAcc> = BTreeMap::new();
    for row in home_rows {
        if row.enabled == 0 && is_known_home_key(&row.section_key) {
            let entry = per_user.entry(row.user_id).or_default();
            entry.disabled.insert(row.section_key);
            if row.updated_at > entry.max_updated_at {
                entry.max_updated_at = row.updated_at;
            }
        }
    }

    for (user_id, acc) in per_user {
        if acc.disabled.is_empty() {
            continue;
        }
        let doc_json = build_home_layout_json(&acc.disabled)?;
        let existing: Option<String> = conn
            .query_row(sql::GET_HOME_PAGE_LAYOUT.text(), params![&user_id], |row| {
                row.get(0)
            })
            .optional()?;
        match existing {
            None => {
                if !dry_run {
                    let inserted = conn.execute(
                        sql::INSERT_HOME_PAGE_LAYOUT.text(),
                        params![&user_id, &doc_json, acc.max_updated_at],
                    )? as u64;
                    result.written += inserted;
                }
                result.counts.imported += 1;
            }
            Some(existing_json) if existing_json == doc_json => {
                result.counts.skipped_identical += 1;
            }
            Some(_) => {
                result.counts.conflict_kept_existing += 1;
            }
        }
    }

    if result.counts.conflict_kept_existing > 0 {
        let conflicts = result.counts.conflict_kept_existing;
        result.note(
            String::new(),
            "conflict_kept_existing",
            format!(
                "{conflicts} row(s) clash with a row already kept (same key, or the same \
                 place another row takes); the kept row stays. Nothing to do unless you \
                 want the v2 version, then import into an empty V3_ROOT"
            ),
        );
    }

    Ok(result)
}
