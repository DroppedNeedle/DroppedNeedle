//! The store behind each person's appearance.

use std::sync::Arc;

use rusqlite::{OptionalExtension as _, params};

use super::service::AppearanceError;
use super::sql::{self, AppearanceRow, CssSaveRow, CssThemeRow, CssThemeSummaryRow};
use super::{ThemeChoice, TrackPopularityFlames};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::ids::IdGenerator;

/// How many saves of a person's CSS are kept.
pub const KEPT_SAVES: i64 = 10;

/// How many named CSS themes one person may hold.
pub const MAX_CSS_THEMES: i64 = 50;

/// A folded-name uniqueness violation from SQLite is the caller's
/// `ThemeNameTaken`, judged on the typed extended code, never the message
/// text. Every other SQLite failure is the store's.
impl From<rusqlite::Error> for AppearanceError {
    fn from(error: rusqlite::Error) -> Self {
        match &error {
            rusqlite::Error::SqliteFailure(failure, _)
                if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
            {
                Self::ThemeNameTaken
            }
            _ => Self::Store(DbError::from(error)),
        }
    }
}

/// One person's stored appearance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// The theme they chose, if any.
    pub theme: Option<ThemeChoice>,
    /// Their CSS, empty when none.
    pub css: String,
    /// Their "Use my CSS" switch.
    pub enabled: bool,
    /// When the CSS text last changed, unix milliseconds.
    pub css_saved_at: Option<i64>,
    /// Whether the desktop sidebar stays expanded.
    pub sidebar_expanded: bool,
    /// Which flames their album pages show.
    pub track_popularity_flames: TrackPopularityFlames,
}

impl Default for Stored {
    fn default() -> Self {
        Self {
            theme: None,
            css: String::new(),
            enabled: true,
            css_saved_at: None,
            sidebar_expanded: false,
            track_popularity_flames: TrackPopularityFlames::default(),
        }
    }
}

impl From<AppearanceRow> for Stored {
    fn from(row: AppearanceRow) -> Self {
        Self {
            theme: row.theme,
            css: row.custom_css,
            enabled: row.custom_css_enabled,
            css_saved_at: row.css_saved_at.map(|at| at.0),
            sidebar_expanded: row.sidebar_expanded,
            track_popularity_flames: row.track_popularity_flames,
        }
    }
}

/// A checked change: each field left as `None` keeps its value.
#[derive(Debug, Clone, Default)]
pub struct Change {
    /// The theme to use.
    pub theme: Option<ThemeChoice>,
    /// The CSS text; empty clears it.
    pub css: Option<String>,
    /// The "Use my CSS" switch.
    pub enabled: Option<bool>,
    /// Whether the desktop sidebar stays expanded.
    pub sidebar_expanded: Option<bool>,
    /// Which flames album pages show.
    pub track_popularity_flames: Option<TrackPopularityFlames>,
}

/// What a write found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    /// The change was saved; the row as it is now.
    Saved(Stored),
    /// The write was only for a person with no row, and one was there; it
    /// is answered unchanged.
    AlreadyStored(Stored),
}

/// One kept save of a person's CSS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    /// The save's id.
    pub id: i64,
    /// The sheet.
    pub css: String,
    /// When it was saved, unix milliseconds.
    pub saved_at: i64,
}

/// One of a person's named CSS themes, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTheme {
    /// The theme's id.
    pub id: String,
    /// The name they gave it.
    pub name: String,
    /// The name folded for uniqueness and ordering.
    pub name_folded: String,
    /// The sheet it holds.
    pub css: String,
    /// 1 when created; up by one each time the sheet itself changes.
    pub revision: i64,
    /// The lower-case SHA-256 of the exact sheet.
    pub content_hash: String,
    /// When it was created, unix milliseconds.
    pub created_at: i64,
    /// When it last changed, unix milliseconds.
    pub updated_at: i64,
}

impl From<CssThemeRow> for StoredTheme {
    fn from(row: CssThemeRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            name_folded: row.name_folded,
            css: row.css,
            revision: row.revision,
            content_hash: row.content_hash,
            created_at: row.created_at.0,
            updated_at: row.updated_at.0,
        }
    }
}

/// One theme as a list shows it: never the sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredThemeSummary {
    /// The theme's id.
    pub id: String,
    /// The name they gave it.
    pub name: String,
    /// The theme's current revision.
    pub revision: i64,
    /// When it last changed, unix milliseconds.
    pub updated_at: i64,
    /// The sheet's length in characters.
    pub length: i64,
}

/// Each person's appearance over `app_user_appearances`,
/// `app_custom_css_saves` and `app_css_themes`.
#[derive(Clone)]
pub struct AppearanceStore {
    db: Db,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl AppearanceStore {
    /// The store over one database; `clock` stamps each change and `ids`
    /// mints theme ids.
    pub fn new(db: Db, clock: Arc<dyn Clock>, ids: Arc<dyn IdGenerator>) -> Self {
        Self { db, clock, ids }
    }

    /// The person's stored appearance, or `None` while they have no row.
    pub async fn read(&self, user_id: &str) -> Result<Option<Stored>, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .read("appearance.read", move |conn| {
                conn.prepare_cached(sql::APPEARANCE.text())?
                    .query_row([user_id], AppearanceRow::read)
                    .optional()
                    .map(|row| row.map(Stored::from))
                    .map_err(DbError::from)
            })
            .await
    }

    /// Save `change` over the person's row, or over the defaults when they
    /// have none. A change of the CSS text to one that is not empty is kept
    /// as a save, and the saves past the newest [`KEPT_SAVES`] are dropped,
    /// in the same transaction. With `only_if_new`, a person who already
    /// has a row keeps it untouched.
    pub async fn write(
        &self,
        user_id: &str,
        change: Change,
        only_if_new: bool,
    ) -> Result<Written, DbError> {
        let user_id = user_id.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "appearance.write", move |tx| {
                let current = tx
                    .prepare_cached(sql::APPEARANCE.text())?
                    .query_row([&user_id], AppearanceRow::read)
                    .optional()?
                    .map(Stored::from);
                if only_if_new && let Some(current) = current {
                    return Ok(Written::AlreadyStored(current));
                }
                let mut next = current.unwrap_or_default();
                if let Some(theme) = change.theme {
                    next.theme = Some(theme);
                }
                if let Some(enabled) = change.enabled {
                    next.enabled = enabled;
                }
                if let Some(sidebar_expanded) = change.sidebar_expanded {
                    next.sidebar_expanded = sidebar_expanded;
                }
                if let Some(flames) = change.track_popularity_flames {
                    next.track_popularity_flames = flames;
                }
                if let Some(css) = change.css
                    && css != next.css
                {
                    if !css.is_empty() {
                        tx.execute(sql::ADD_CSS_SAVE.text(), params![user_id, css, Millis(now)])?;
                        tx.execute(sql::TRIM_CSS_SAVES.text(), params![user_id, KEPT_SAVES])?;
                    }
                    next.css = css;
                    next.css_saved_at = Some(now);
                }
                tx.execute(
                    sql::PUT_APPEARANCE.text(),
                    params![
                        user_id,
                        next.theme,
                        next.css,
                        next.enabled,
                        next.css_saved_at.map(Millis),
                        next.sidebar_expanded,
                        Millis(now),
                        next.track_popularity_flames
                    ],
                )?;
                Ok(Written::Saved(next))
            })
            .await
    }

    /// Switch the person's CSS off, keeping its text. A person with no row
    /// gets none. Answers the row as it is now.
    pub async fn turn_off(&self, user_id: &str) -> Result<Option<Stored>, DbError> {
        let user_id = user_id.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "appearance.turn_off", move |tx| {
                tx.execute(sql::TURN_OFF_CSS.text(), params![user_id, Millis(now)])?;
                tx.prepare_cached(sql::APPEARANCE.text())?
                    .query_row([&user_id], AppearanceRow::read)
                    .optional()
                    .map(|row| row.map(Stored::from))
                    .map_err(DbError::from)
            })
            .await
    }

    /// The person's themes as summaries, alphabetical by folded name.
    pub async fn list_themes(&self, user_id: &str) -> Result<Vec<StoredThemeSummary>, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .read("appearance.list_themes", move |conn| {
                conn.prepare_cached(sql::CSS_THEMES.text())?
                    .query_map([user_id], CssThemeSummaryRow::read)?
                    .map(|row| {
                        row.map(|row| StoredThemeSummary {
                            id: row.id,
                            name: row.name,
                            revision: row.revision,
                            updated_at: row.updated_at.0,
                            length: row.length,
                        })
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(DbError::from)
            })
            .await
    }

    /// One of the person's themes by id, or `None` while they have none
    /// under that id.
    pub async fn get_theme(
        &self,
        user_id: &str,
        theme_id: &str,
    ) -> Result<Option<StoredTheme>, DbError> {
        let user_id = user_id.to_owned();
        let theme_id = theme_id.to_owned();
        self.db
            .read("appearance.get_theme", move |conn| {
                conn.prepare_cached(sql::CSS_THEME.text())?
                    .query_row(params![&user_id, &theme_id], CssThemeRow::read)
                    .optional()
                    .map(|row| row.map(StoredTheme::from))
                    .map_err(DbError::from)
            })
            .await
    }

    /// Save a new theme for the person, in one write: the folded name must
    /// be free for them and the cap must have room. A uniqueness race the
    /// check cannot see still lands as `ThemeNameTaken` through the typed
    /// constraint mapping on [`AppearanceError`].
    pub async fn create_theme(
        &self,
        user_id: &str,
        name: &str,
        name_folded: &str,
        css: &str,
        content_hash: &str,
    ) -> Result<StoredTheme, AppearanceError> {
        let user_id = user_id.to_owned();
        let name = name.to_owned();
        let name_folded = name_folded.to_owned();
        let css = css.to_owned();
        let content_hash = content_hash.to_owned();
        let id = self.ids.new_id();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "appearance.create_theme", move |tx| {
                let taken: Option<String> = tx
                    .prepare_cached(sql::CSS_THEME_BY_FOLDED_NAME.text())?
                    .query_row(params![&user_id, &name_folded], |row| row.get(0))
                    .optional()?;
                if taken.is_some() {
                    return Err(AppearanceError::ThemeNameTaken);
                }
                let count: i64 = tx
                    .prepare_cached(sql::CSS_THEME_COUNT.text())?
                    .query_row([&user_id], |row| row.get(0))?;
                if count >= MAX_CSS_THEMES {
                    return Err(AppearanceError::ThemeLimitReached);
                }
                tx.execute(
                    sql::INSERT_CSS_THEME.text(),
                    params![
                        &id,
                        &user_id,
                        &name,
                        &name_folded,
                        &css,
                        1_i64,
                        &content_hash,
                        Millis(now),
                        Millis(now)
                    ],
                )?;
                Ok(StoredTheme {
                    id,
                    name,
                    name_folded,
                    css,
                    revision: 1,
                    content_hash,
                    created_at: now,
                    updated_at: now,
                })
            })
            .await
    }

    /// The person's kept saves, newest first.
    pub async fn saves(&self, user_id: &str) -> Result<Vec<Save>, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .read("appearance.saves", move |conn| {
                conn.prepare_cached(sql::CSS_SAVES.text())?
                    .query_map([user_id], CssSaveRow::read)?
                    .map(|row| {
                        row.map(|row| Save {
                            id: row.id,
                            css: row.css,
                            saved_at: row.saved_at.0,
                        })
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(DbError::from)
            })
            .await
    }

    /// Rewrite one of the person's themes, in one write. `name` is the new
    /// (display, folded) pair and `css` the new (sheet, hash) pair; either
    /// left out keeps its value. The revision rises only when the sheet
    /// itself changes, and an update that changes nothing writes nothing
    /// and stamps nothing.
    pub async fn update_theme(
        &self,
        user_id: &str,
        theme_id: &str,
        name: Option<(String, String)>,
        css: Option<(String, String)>,
    ) -> Result<StoredTheme, AppearanceError> {
        let user_id = user_id.to_owned();
        let theme_id = theme_id.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "appearance.update_theme", move |tx| {
                let current: StoredTheme = tx
                    .prepare_cached(sql::CSS_THEME.text())?
                    .query_row(params![&user_id, &theme_id], CssThemeRow::read)
                    .optional()?
                    .map(StoredTheme::from)
                    .ok_or(AppearanceError::ThemeNotFound)?;

                let (next_name, next_folded) = match &name {
                    Some((name, folded)) => (name.clone(), folded.clone()),
                    None => (current.name.clone(), current.name_folded.clone()),
                };
                let (next_css, next_hash) = match &css {
                    Some((css, hash)) => (css.clone(), hash.clone()),
                    None => (current.css.clone(), current.content_hash.clone()),
                };
                let css_changed = next_css != current.css;
                let name_changed = next_name != current.name || next_folded != current.name_folded;
                if !name_changed && !css_changed {
                    return Ok(current);
                }
                if next_folded != current.name_folded {
                    let taken: Option<String> = tx
                        .prepare_cached(sql::CSS_THEME_BY_FOLDED_NAME_ELSEWHERE.text())?
                        .query_row(params![&user_id, &next_folded, &theme_id], |row| row.get(0))
                        .optional()?;
                    if taken.is_some() {
                        return Err(AppearanceError::ThemeNameTaken);
                    }
                }
                let next_revision = if css_changed {
                    current.revision + 1
                } else {
                    current.revision
                };
                tx.execute(
                    sql::UPDATE_CSS_THEME.text(),
                    params![
                        &theme_id,
                        &user_id,
                        &next_name,
                        &next_folded,
                        &next_css,
                        next_revision,
                        &next_hash,
                        Millis(now)
                    ],
                )?;
                Ok(StoredTheme {
                    id: theme_id,
                    name: next_name,
                    name_folded: next_folded,
                    css: next_css,
                    revision: next_revision,
                    content_hash: next_hash,
                    created_at: current.created_at,
                    updated_at: now,
                })
            })
            .await
    }

    /// Delete one of the person's themes. Their appearance and its saves
    /// are untouched.
    pub async fn delete_theme(&self, user_id: &str, theme_id: &str) -> Result<(), AppearanceError> {
        let user_id = user_id.to_owned();
        let theme_id = theme_id.to_owned();
        self.db
            .write(Lane::Foreground, "appearance.delete_theme", move |tx| {
                let deleted =
                    tx.execute(sql::DELETE_CSS_THEME.text(), params![&user_id, &theme_id])?;
                if deleted == 0 {
                    return Err(AppearanceError::ThemeNotFound);
                }
                Ok(())
            })
            .await
    }
}
