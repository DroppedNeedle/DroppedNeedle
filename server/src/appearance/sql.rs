//! The statements of `app_user_appearances`, `app_custom_css_saves` and
//! `app_css_themes`.

use super::{CssThemeVisibility, ThemeChoice, TrackPopularityFlames};
use droppedneedle_kernel::db::time::Millis;

droppedneedle_kernel::sql! {
    /// The owner's display name for a shared or admin theme view: their
    /// chosen name, else their username as shown, else their username. Never
    /// their id or email.
    fragment OWNER_DISPLAY_NAME = "COALESCE(NULLIF(u.display_name, ''), \
        u.username_display, u.username, '')";
    /// User `?1`'s appearance, when they saved one.
    pub(super) APPEARANCE = "SELECT theme, custom_css, custom_css_enabled, css_saved_at, \
        sidebar_expanded, track_popularity_flames FROM app_user_appearances WHERE user_id = ?1";
    /// Save user `?1`'s appearance at `?7`.
    pub(super) PUT_APPEARANCE = "INSERT INTO app_user_appearances \
        (user_id, theme, custom_css, custom_css_enabled, css_saved_at, sidebar_expanded, updated_at, \
        track_popularity_flames) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
        ON CONFLICT (user_id) DO UPDATE SET theme = excluded.theme, \
        custom_css = excluded.custom_css, custom_css_enabled = excluded.custom_css_enabled, \
        css_saved_at = excluded.css_saved_at, sidebar_expanded = excluded.sidebar_expanded, \
        updated_at = excluded.updated_at, \
        track_popularity_flames = excluded.track_popularity_flames";
    /// Switch user `?1`'s CSS off at `?2`, keeping its text.
    pub(super) TURN_OFF_CSS = "UPDATE app_user_appearances \
        SET custom_css_enabled = 0, updated_at = ?2 WHERE user_id = ?1";
    /// Keep CSS `?2` as one of user `?1`'s saves, made at `?3`.
    pub(super) ADD_CSS_SAVE = "INSERT INTO app_custom_css_saves (user_id, css, saved_at) \
        VALUES (?1, ?2, ?3)";
    /// Forget all but user `?1`'s newest `?2` saves.
    pub(super) TRIM_CSS_SAVES = "DELETE FROM app_custom_css_saves WHERE user_id = ?1 \
        AND id NOT IN (SELECT id FROM app_custom_css_saves WHERE user_id = ?1 \
        ORDER BY saved_at DESC, id DESC LIMIT ?2)";
    /// User `?1`'s saves, newest first.
    pub(super) CSS_SAVES = "SELECT id, css, saved_at FROM app_custom_css_saves \
        WHERE user_id = ?1 ORDER BY saved_at DESC, id DESC";
    /// User `?1`'s themes as summaries, alphabetical by folded name. The
    /// sheet itself is never read for a list.
    pub(super) CSS_THEMES = "SELECT id, name, revision, updated_at, LENGTH(css) AS length, \
        visibility, disabled_at FROM app_css_themes WHERE user_id = ?1 \
        ORDER BY name_folded ASC, id ASC";
    /// Theme `?2` of user `?1`, in full.
    pub(super) CSS_THEME = "SELECT id, name, name_folded, css, revision, content_hash, \
        created_at, updated_at, visibility, disabled_at FROM app_css_themes \
        WHERE user_id = ?1 AND id = ?2";
    /// How many themes user `?1` holds.
    pub(super) CSS_THEME_COUNT = "SELECT COUNT(*) FROM app_css_themes WHERE user_id = ?1";
    /// The id of user `?1`'s theme folded as `?2`, when they have one: the
    /// folded-name uniqueness check for a new theme.
    pub(super) CSS_THEME_BY_FOLDED_NAME = "SELECT id FROM app_css_themes \
        WHERE user_id = ?1 AND name_folded = ?2";
    /// The id of another of user `?1`'s themes folded as `?2`, when one
    /// holds it: the same check for a rename, leaving theme `?3` itself out.
    pub(super) CSS_THEME_BY_FOLDED_NAME_ELSEWHERE = "SELECT id FROM app_css_themes \
        WHERE user_id = ?1 AND name_folded = ?2 AND id <> ?3";
    /// Save theme `?1` for user `?2` as a new private theme.
    pub(super) INSERT_CSS_THEME = "INSERT INTO app_css_themes \
        (id, user_id, name, name_folded, css, revision, content_hash, created_at, updated_at) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
    /// Rewrite theme `?1` of user `?2`: name `?3`, folded `?4`, sheet `?5`,
    /// revision `?6`, hash `?7`, at `?8`, visibility `?9`.
    pub(super) UPDATE_CSS_THEME = "UPDATE app_css_themes \
        SET name = ?3, name_folded = ?4, css = ?5, revision = ?6, content_hash = ?7, \
        updated_at = ?8, visibility = ?9 WHERE id = ?1 AND user_id = ?2";
    /// Delete theme `?2` of user `?1`.
    pub(super) DELETE_CSS_THEME = "DELETE FROM app_css_themes \
        WHERE id = ?2 AND user_id = ?1";
    /// Shared themes of other people as summaries, alphabetical by folded
    /// name: shared, not disabled, and not caller `?1`'s own. The sheet
    /// itself is never read for a list.
    pub(super) SHARED_CSS_THEMES = "SELECT t.id, t.name, t.revision, t.updated_at, \
        LENGTH(t.css) AS length, " + OWNER_DISPLAY_NAME + " AS owner_display_name \
        FROM app_css_themes t JOIN auth_users u ON u.id = t.user_id \
        WHERE t.visibility = 'shared' AND t.disabled_at IS NULL AND t.user_id <> ?1 \
        ORDER BY t.name_folded ASC, t.id ASC";
    /// Shared theme `?1` in full, while it is not disabled, for apply and fork.
    pub(super) SHARED_CSS_THEME = "SELECT t.id, t.name, t.css, t.revision, t.content_hash, \
        t.created_at, t.updated_at, " + OWNER_DISPLAY_NAME + " AS owner_display_name \
        FROM app_css_themes t JOIN auth_users u ON u.id = t.user_id \
        WHERE t.id = ?1 AND t.visibility = 'shared' AND t.disabled_at IS NULL";
    /// Every shared theme as an admin summary, disabled ones included,
    /// alphabetical by folded name. The sheet itself is never read.
    pub(super) ADMIN_CSS_THEMES = "SELECT t.id, t.name, t.revision, t.updated_at, \
        LENGTH(t.css) AS length, " + OWNER_DISPLAY_NAME + " AS owner_display_name, \
        t.disabled_at FROM app_css_themes t JOIN auth_users u ON u.id = t.user_id \
        WHERE t.visibility = 'shared' ORDER BY t.name_folded ASC, t.id ASC";
    /// Shared theme `?1` in full for an admin, disabled or not.
    pub(super) ADMIN_CSS_THEME = "SELECT t.id, t.name, t.css, t.revision, t.content_hash, \
        t.created_at, t.updated_at, " + OWNER_DISPLAY_NAME + " AS owner_display_name, \
        t.disabled_at FROM app_css_themes t JOIN auth_users u ON u.id = t.user_id \
        WHERE t.id = ?1 AND t.visibility = 'shared'";
    /// Disable shared theme `?1` at `?2`. An already disabled theme matches
    /// nothing and is answered unchanged by the caller.
    pub(super) DISABLE_CSS_THEME = "UPDATE app_css_themes \
        SET disabled_at = ?2, updated_at = ?2 \
        WHERE id = ?1 AND visibility = 'shared' AND disabled_at IS NULL";
    /// Delete shared theme `?1`, whoever owns it.
    pub(super) DELETE_ADMIN_CSS_THEME = "DELETE FROM app_css_themes \
        WHERE id = ?1 AND visibility = 'shared'";

    /// One person's stored appearance.
    pub(super) row AppearanceRow for [APPEARANCE] {
        theme: Option<ThemeChoice>,
        custom_css: String,
        custom_css_enabled: bool,
        css_saved_at: Option<Millis>,
        sidebar_expanded: bool,
        track_popularity_flames: TrackPopularityFlames,
    }
    /// One kept save of a person's CSS.
    pub(super) row CssSaveRow for [CSS_SAVES] {
        id: i64,
        css: String,
        saved_at: Millis,
    }
    /// One of a person's CSS themes, in full.
    pub(super) row CssThemeRow for [CSS_THEME] {
        id: String,
        name: String,
        name_folded: String,
        css: String,
        revision: i64,
        content_hash: String,
        created_at: Millis,
        updated_at: Millis,
        visibility: CssThemeVisibility,
        disabled_at: Option<Millis>,
    }
    /// One theme as a list shows it: never the sheet.
    pub(super) row CssThemeSummaryRow for [CSS_THEMES] {
        id: String,
        name: String,
        revision: i64,
        updated_at: Millis,
        length: i64,
        visibility: CssThemeVisibility,
        disabled_at: Option<Millis>,
    }
    /// One shared theme as a list shows it: never the sheet.
    pub(super) row SharedCssThemeSummaryRow for [SHARED_CSS_THEMES] {
        id: String,
        name: String,
        revision: i64,
        updated_at: Millis,
        length: i64,
        owner_display_name: String,
    }
    /// One shared theme in full.
    pub(super) row SharedCssThemeRow for [SHARED_CSS_THEME] {
        id: String,
        name: String,
        css: String,
        revision: i64,
        content_hash: String,
        created_at: Millis,
        updated_at: Millis,
        owner_display_name: String,
    }
    /// One shared theme as an admin list shows it: never the sheet.
    pub(super) row AdminCssThemeSummaryRow for [ADMIN_CSS_THEMES] {
        id: String,
        name: String,
        revision: i64,
        updated_at: Millis,
        length: i64,
        owner_display_name: String,
        disabled_at: Option<Millis>,
    }
    /// One shared theme in full, as an admin reads it.
    pub(super) row AdminCssThemeRow for [ADMIN_CSS_THEME] {
        id: String,
        name: String,
        css: String,
        revision: i64,
        content_hash: String,
        created_at: Millis,
        updated_at: Millis,
        owner_display_name: String,
        disabled_at: Option<Millis>,
    }
}
