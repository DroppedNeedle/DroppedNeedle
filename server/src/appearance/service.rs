//! What the appearance routes do: read the caller's view, check and save
//! a change, the one-time move from the browser, and the admin's summary
//! and switch.

use std::fmt::{self, Write as _};

use droppedneedle_kernel::db::{DbError, fold_text};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
use droppedneedle_kernel::runtime_config::sections::Appearance;
use sha2::{Digest as _, Sha256};

use super::check::{self, CssProblem, CssRules, Limit};
use super::models::{
    AppearanceImported, AppearanceUpdate, CssSave, CssTheme, CssThemeCreate, CssThemeSummary,
    CssThemeUpdate, CustomCssSummary, CustomCssUpdate, MyAppearance, MyCustomCss, SiteAppearance,
};
use super::store::{AppearanceStore, Change, Stored, StoredTheme, StoredThemeSummary, Written};

/// Why a change was not saved.
#[derive(Debug)]
pub enum AppearanceError {
    /// The sheet holds something the check refuses.
    Refused(Vec<CssProblem>),
    /// The sheet is past its length limit.
    TooLong {
        /// The limit, in characters as the check counts them.
        limit: usize,
    },
    /// The site does not let people add their own CSS.
    TurnedOff,
    /// No theme of the caller's has that id.
    ThemeNotFound,
    /// A theme name is empty, holds a control character, or is too long.
    ThemeNameInvalid,
    /// The caller already holds a theme under that folded name.
    ThemeNameTaken,
    /// The caller already holds the most themes allowed.
    ThemeLimitReached,
    /// A theme's sheet is empty or only whitespace.
    ThemeCssEmpty,
    /// The database could not answer.
    Store(DbError),
}

impl From<DbError> for AppearanceError {
    fn from(error: DbError) -> Self {
        Self::Store(error)
    }
}

impl fmt::Display for AppearanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(_) => write!(f, "CSS refused"),
            Self::TooLong { limit } => write!(f, "CSS longer than {limit} characters"),
            Self::TurnedOff => write!(f, "custom CSS is turned off"),
            Self::ThemeNotFound => write!(f, "no such CSS theme"),
            Self::ThemeNameInvalid => write!(f, "invalid CSS theme name"),
            Self::ThemeNameTaken => write!(f, "CSS theme name taken"),
            Self::ThemeLimitReached => write!(f, "CSS theme limit reached"),
            Self::ThemeCssEmpty => write!(f, "empty CSS theme sheet"),
            Self::Store(error) => write!(f, "appearance store failed: {error}"),
        }
    }
}

/// Refuse `css` when the check finds anything in it.
pub fn check_sheet(css: &str, limit: Limit, rules: &CssRules) -> Result<(), AppearanceError> {
    let problems = check::problems(css, limit, rules);
    if problems
        .iter()
        .any(|problem| problem.what == check::TOO_LONG)
    {
        return Err(AppearanceError::TooLong {
            limit: limit.max(rules),
        });
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(AppearanceError::Refused(problems))
    }
}

/// The site's part of every person's appearance. An appearance section
/// that cannot be read (logged once per revision) reads as no site CSS with
/// people's own allowed: it holds back none of the work an unreadable
/// section must. Direct remote images is a privacy choice, so an advanced
/// section that cannot be read keeps images on this server.
pub fn site(section: &Live<Appearance>, advanced: &Live<AdvancedSettings>) -> SiteAppearance {
    let direct_remote_images = advanced
        .read()
        .is_some_and(|advanced| advanced.direct_remote_images_enabled);
    match section.read() {
        Some(section) => SiteAppearance {
            css: section.site_css.clone(),
            allow_user_css: section.allow_user_css,
            direct_remote_images,
        },
        None => SiteAppearance {
            css: String::new(),
            allow_user_css: true,
            direct_remote_images,
        },
    }
}

/// The caller's view: their row, or the defaults while they have none,
/// with the site's part.
pub fn view(stored: Option<Stored>, site: SiteAppearance) -> MyAppearance {
    let present = stored.is_some();
    let stored = stored.unwrap_or_default();
    MyAppearance {
        theme: stored.theme,
        custom_css: MyCustomCss {
            text: stored.css,
            enabled: stored.enabled,
            saved_at: stored.css_saved_at,
        },
        sidebar_expanded: stored.sidebar_expanded,
        track_popularity_flames: stored.track_popularity_flames,
        site,
        stored: present,
    }
}

/// The caller's appearance.
pub async fn read(
    store: &AppearanceStore,
    site: SiteAppearance,
    user_id: &str,
) -> Result<MyAppearance, AppearanceError> {
    let stored = store.read(user_id).await?;
    Ok(view(stored, site))
}

/// `text` with what JavaScript's `trim()` removes taken off both ends. Rust's
/// `trim()` removes U+0085, which JavaScript keeps, and keeps a byte order
/// mark, which JavaScript removes.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// `update` as a checked change, or why it is refused. Every part is
/// checked before anything is written, so a refused part saves nothing.
/// With the site's switch off, a change may still clear the text, switch
/// the CSS off, set the theme or toggle the sidebar, but not set text or
/// switch it on.
fn checked(
    update: AppearanceUpdate,
    site: &SiteAppearance,
    rules: &CssRules,
) -> Result<Change, AppearanceError> {
    let css = update.custom_css.unwrap_or_default();
    let text = css.text.map(|text| {
        if js_trim(&text).is_empty() {
            String::new()
        } else {
            text
        }
    });
    if !site.allow_user_css
        && (text.as_ref().is_some_and(|text| !text.is_empty()) || css.enabled == Some(true))
    {
        return Err(AppearanceError::TurnedOff);
    }
    if let Some(text) = &text {
        check_sheet(text, Limit::User, rules)?;
    }
    Ok(Change {
        theme: update.theme,
        css: text,
        enabled: css.enabled,
        sidebar_expanded: update.sidebar_expanded,
        track_popularity_flames: update.track_popularity_flames,
    })
}

/// Check and save the caller's change, all or nothing.
pub async fn save(
    store: &AppearanceStore,
    site: SiteAppearance,
    rules: &CssRules,
    user_id: &str,
    update: AppearanceUpdate,
) -> Result<MyAppearance, AppearanceError> {
    let change = checked(update, &site, rules)?;
    let stored = match store.write(user_id, change, false).await? {
        Written::Saved(stored) | Written::AlreadyStored(stored) => stored,
    };
    Ok(view(Some(stored), site))
}

/// The one-time move of what a browser kept before the account held it.
/// A caller who already has a row keeps it untouched and is answered it,
/// unchecked, as nothing is written; otherwise the change is checked and
/// saved as [`save`] does.
pub async fn import(
    store: &AppearanceStore,
    site: SiteAppearance,
    rules: &CssRules,
    user_id: &str,
    update: AppearanceUpdate,
) -> Result<AppearanceImported, AppearanceError> {
    if let Some(stored) = store.read(user_id).await? {
        return Ok(AppearanceImported {
            appearance: view(Some(stored), site),
            imported: false,
        });
    }
    let change = checked(update, &site, rules)?;
    let (stored, imported) = match store.write(user_id, change, true).await? {
        Written::Saved(stored) => (stored, true),
        Written::AlreadyStored(stored) => (stored, false),
    };
    Ok(AppearanceImported {
        appearance: view(Some(stored), site),
        imported,
    })
}

/// The caller's kept saves, newest first.
pub async fn saves(
    store: &AppearanceStore,
    user_id: &str,
) -> Result<Vec<CssSave>, AppearanceError> {
    Ok(store
        .saves(user_id)
        .await?
        .into_iter()
        .map(|save| CssSave {
            id: save.id,
            css: save.css,
            saved_at: save.saved_at,
        })
        .collect())
}

/// The longest a theme's name may be, in characters after trimming.
const MAX_THEME_NAME_CHARS: usize = 64;

/// A theme name as stored: trimmed, or why it is refused. The folded form
/// is what uniqueness compares, so case, accents and runs of whitespace
/// do not make two names.
fn checked_theme_name(raw: &str) -> Result<(String, String), AppearanceError> {
    let name = raw.trim();
    if name.is_empty()
        || name.chars().count() > MAX_THEME_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(AppearanceError::ThemeNameInvalid);
    }
    Ok((name.to_owned(), fold_text(name)))
}

/// A theme's sheet as stored: never empty, and through the same check (and
/// the same person limit) as the caller's own CSS.
fn checked_theme_css(css: &str, rules: &CssRules) -> Result<(), AppearanceError> {
    if js_trim(css).is_empty() {
        return Err(AppearanceError::ThemeCssEmpty);
    }
    check_sheet(css, Limit::User, rules)
}

/// The theme's content hash: lower-case SHA-256 of the exact sheet.
fn theme_hash(css: &str) -> String {
    let digest = Sha256::digest(css.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn theme_view(theme: StoredTheme) -> CssTheme {
    CssTheme {
        id: theme.id,
        name: theme.name,
        css: theme.css,
        revision: theme.revision,
        content_hash: theme.content_hash,
        created_at: theme.created_at,
        updated_at: theme.updated_at,
    }
}

fn theme_summary_view(theme: StoredThemeSummary) -> CssThemeSummary {
    CssThemeSummary {
        id: theme.id,
        name: theme.name,
        revision: theme.revision,
        updated_at: theme.updated_at,
        length: u64::try_from(theme.length).unwrap_or(u64::MAX),
    }
}

/// The caller's themes as summaries, alphabetical by folded name.
pub async fn list_themes(
    store: &AppearanceStore,
    user_id: &str,
) -> Result<Vec<CssThemeSummary>, AppearanceError> {
    Ok(store
        .list_themes(user_id)
        .await?
        .into_iter()
        .map(theme_summary_view)
        .collect())
}

/// One of the caller's themes, in full. Another person's id answers as
/// unknown: ownership is never leaked.
pub async fn get_theme(
    store: &AppearanceStore,
    user_id: &str,
    theme_id: &str,
) -> Result<CssTheme, AppearanceError> {
    let theme = store
        .get_theme(user_id, theme_id)
        .await?
        .ok_or(AppearanceError::ThemeNotFound)?;
    Ok(theme_view(theme))
}

/// Snapshot `css` as a new theme of the caller's, under `create.name`.
pub async fn create_theme(
    store: &AppearanceStore,
    site: &SiteAppearance,
    rules: &CssRules,
    user_id: &str,
    create: CssThemeCreate,
) -> Result<CssTheme, AppearanceError> {
    let (name, folded) = checked_theme_name(&create.name)?;
    checked_theme_css(&create.css, rules)?;
    if !site.allow_user_css {
        return Err(AppearanceError::TurnedOff);
    }
    let hash = theme_hash(&create.css);
    let theme = store
        .create_theme(user_id, &name, &folded, &create.css, &hash)
        .await?;
    Ok(theme_view(theme))
}

/// Change one of the caller's themes: its name, its sheet, or both. A
/// field left out keeps its value; an update that changes nothing writes
/// nothing. Ownership answers first, before any field is checked.
pub async fn update_theme(
    store: &AppearanceStore,
    site: &SiteAppearance,
    rules: &CssRules,
    user_id: &str,
    theme_id: &str,
    update: CssThemeUpdate,
) -> Result<CssTheme, AppearanceError> {
    // Ownership answers first; the write below re-reads the row in its
    // transaction, so this read decides only the 404.
    let _current = store
        .get_theme(user_id, theme_id)
        .await?
        .ok_or(AppearanceError::ThemeNotFound)?;
    let name = update.name.as_deref().map(checked_theme_name).transpose()?;
    if let Some(css) = &update.css {
        checked_theme_css(css, rules)?;
    }
    if update.css.is_some() && !site.allow_user_css {
        return Err(AppearanceError::TurnedOff);
    }
    let css = update
        .css
        .as_ref()
        .map(|css| (css.clone(), theme_hash(css)));
    let theme = store.update_theme(user_id, theme_id, name, css).await?;
    Ok(theme_view(theme))
}

/// Delete one of the caller's themes. Their current appearance and its
/// saves are untouched.
pub async fn delete_theme(
    store: &AppearanceStore,
    user_id: &str,
    theme_id: &str,
) -> Result<(), AppearanceError> {
    store.delete_theme(user_id, theme_id).await
}

/// Put one of the caller's themes on as their CSS: the stored sheet is
/// checked again under the current rules, then saved through the usual
/// path, so only their CSS (and its switch) changes. The theme row itself
/// is never written.
pub async fn apply_theme(
    store: &AppearanceStore,
    site: SiteAppearance,
    rules: &CssRules,
    user_id: &str,
    theme_id: &str,
) -> Result<MyAppearance, AppearanceError> {
    let theme = store
        .get_theme(user_id, theme_id)
        .await?
        .ok_or(AppearanceError::ThemeNotFound)?;
    check_sheet(&theme.css, Limit::User, rules)?;
    if !site.allow_user_css {
        return Err(AppearanceError::TurnedOff);
    }
    save(
        store,
        site,
        rules,
        user_id,
        AppearanceUpdate {
            custom_css: Some(CustomCssUpdate {
                text: Some(theme.css),
                enabled: Some(true),
            }),
            ..AppearanceUpdate::default()
        },
    )
    .await
}

/// What an admin sees of a person's CSS.
pub fn summary(stored: Option<Stored>) -> CustomCssSummary {
    let stored = stored.unwrap_or_default();
    CustomCssSummary {
        has_css: !stored.css.is_empty(),
        enabled: stored.enabled,
        length: u64::try_from(stored.css.encode_utf16().count()).unwrap_or(u64::MAX),
        saved_at: stored.css_saved_at,
    }
}
