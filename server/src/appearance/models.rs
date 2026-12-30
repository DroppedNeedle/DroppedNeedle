//! The appearance routes' wire shapes.

use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

use super::{CssThemeVisibility, ThemeChoice, TrackPopularityFlames};

/// Everything the browser needs to paint the caller's pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MyAppearance {
    /// The theme the caller chose, or null while they chose none.
    pub theme: Option<ThemeChoice>,
    /// The caller's own CSS.
    pub custom_css: MyCustomCss,
    /// Whether the caller keeps the desktop sidebar expanded.
    pub sidebar_expanded: bool,
    /// Which flames album pages show on popular tracks.
    pub track_popularity_flames: TrackPopularityFlames,
    /// The site's CSS and whether the caller's own applies.
    pub site: SiteAppearance,
    /// False while the caller has saved nothing to their account.
    pub stored: bool,
}

/// A person's own CSS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MyCustomCss {
    /// The sheet, empty when there is none.
    pub text: String,
    /// The "Use my CSS" switch. Off keeps the text but applies none of it.
    pub enabled: bool,
    /// When the text last changed, unix milliseconds.
    pub saved_at: Option<i64>,
}

/// The site's appearance as every signed-in person reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SiteAppearance {
    /// CSS loaded under every person's own.
    pub css: String,
    /// Whether people's own CSS applies.
    pub allow_user_css: bool,
    /// Whether images may load straight from their outside host. False
    /// while the advanced section cannot be read.
    pub direct_remote_images: bool,
}

/// A change to the caller's appearance. A field left out keeps its value.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct AppearanceUpdate {
    /// The theme to use.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub theme: Option<ThemeChoice>,
    /// The caller's own CSS.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub custom_css: Option<CustomCssUpdate>,
    /// Whether the desktop sidebar stays expanded.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub sidebar_expanded: Option<bool>,
    /// Which flames album pages show on popular tracks.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub track_popularity_flames: Option<TrackPopularityFlames>,
}

/// A change to a person's own CSS. A field left out keeps its value.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct CustomCssUpdate {
    /// The new sheet; an empty one clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub text: Option<String>,
    /// The "Use my CSS" switch.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub enabled: Option<bool>,
}

/// A field that may be left out but is never null.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// The answer to the one-time move from the browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AppearanceImported {
    /// The caller's appearance as stored now.
    #[serde(flatten)]
    pub appearance: MyAppearance,
    /// True when this call wrote it; false when the account already held
    /// one and nothing changed.
    pub imported: bool,
}

/// One kept save of a person's CSS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CssSave {
    /// The save's id.
    pub id: i64,
    /// The sheet as saved.
    pub css: String,
    /// When it was saved, unix milliseconds.
    pub saved_at: i64,
}

/// What an admin sees of a person's CSS: never the text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CustomCssSummary {
    /// Whether the person has CSS saved.
    pub has_css: bool,
    /// The person's "Use my CSS" switch.
    pub enabled: bool,
    /// The sheet's length in characters, as the limit counts them.
    pub length: u64,
    /// When the text last changed, unix milliseconds.
    pub saved_at: Option<i64>,
}

/// What a refused sheet answers in the error's `details`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CssRefusal {
    /// Each refused part of the sheet, once, in the order the check reads
    /// them.
    pub problems: Vec<super::check::CssProblem>,
}

/// One of the caller's named snapshots of their CSS, in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CssTheme {
    /// The theme's id.
    pub id: String,
    /// The name they gave it, trimmed.
    pub name: String,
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
    /// Who besides the owner may read it; private until shared.
    pub visibility: CssThemeVisibility,
    /// True while an admin has disabled this shared theme, so it answers
    /// 404 to everyone but its owner and cannot be shared again.
    pub disabled: bool,
}

/// One theme in a list: never the sheet itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CssThemeSummary {
    /// The theme's id.
    pub id: String,
    /// The name they gave it.
    pub name: String,
    /// The theme's current revision.
    pub revision: i64,
    /// When it last changed, unix milliseconds.
    pub updated_at: i64,
    /// The sheet's length in characters.
    pub length: u64,
    /// Who besides the owner may read it; private until shared.
    pub visibility: CssThemeVisibility,
    /// True while an admin has disabled this shared theme.
    pub disabled: bool,
}

/// One shared theme in a list: how its owner is named (chosen display name or
/// "No display name"), never their login username, id or email, and never the
/// sheet itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SharedCssThemeSummary {
    /// The theme's id.
    pub id: String,
    /// The name its owner gave it.
    pub name: String,
    /// The owner's chosen display name, or "No display name".
    pub owner_display_name: String,
    /// The theme's current revision.
    pub revision: i64,
    /// When it last changed, unix milliseconds.
    pub updated_at: i64,
    /// The sheet's length in characters.
    pub length: u64,
}

/// Fork a shared theme as a new private theme of the caller's. Left out,
/// the copy takes the shared theme's name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, ToSchema)]
pub struct CssThemeFork {
    /// The new theme's name; surrounding whitespace is trimmed.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub name: Option<String>,
}

/// One shared theme in an admin's list, disabled ones included: never a
/// private theme, and never the sheet itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AdminCssThemeSummary {
    /// The theme's id.
    pub id: String,
    /// The name its owner gave it.
    pub name: String,
    /// The owner's chosen display name, or "No display name".
    pub owner_display_name: String,
    /// The theme's current revision.
    pub revision: i64,
    /// When it last changed, unix milliseconds.
    pub updated_at: i64,
    /// True while an admin has disabled this theme.
    pub disabled: bool,
    /// The sheet's length in characters.
    pub length: u64,
}

/// One shared theme in full, for an admin's review, disabled ones included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AdminCssTheme {
    /// The theme's id.
    pub id: String,
    /// The name its owner gave it.
    pub name: String,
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
    /// The owner's chosen display name, or "No display name".
    pub owner_display_name: String,
    /// True while an admin has disabled this theme.
    pub disabled: bool,
}

/// A portable CSS theme package (schema v1): one exact snapshot plus its
/// source identity. Import validates the version, source id, revision and
/// content hash, then creates a new private local theme; unknown extra
/// fields are ignored and never stored. The package carries no visibility,
/// disabled state or other metadata.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
pub struct CssThemePackage {
    /// The package schema version; only 1 is understood.
    pub schema_version: i64,
    /// The source theme's id, kept for provenance checks only: an import
    /// never reuses it as a local theme id.
    pub id: String,
    /// The source theme's revision at export; validated, never kept as the
    /// local theme's revision.
    pub revision: i64,
    /// The lower-case SHA-256 of the exact `css` sheet.
    pub content_hash: String,
    /// The theme's name; an import may edit it before submitting.
    pub name: String,
    /// The sheet the package holds.
    pub css: String,
}

/// Save the caller's current CSS under a name, as a new theme.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
pub struct CssThemeCreate {
    /// The theme's name; surrounding whitespace is trimmed.
    pub name: String,
    /// The sheet to snapshot.
    pub css: String,
}

/// A change to one of the caller's themes. A field left out keeps its
/// value; neither field may be null.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, ToSchema)]
pub struct CssThemeUpdate {
    /// The theme's new name, trimmed.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub name: Option<String>,
    /// The theme's new sheet.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub css: Option<String>,
    /// Who may read it besides the owner. Sharing never changes the sheet,
    /// its revision or its hash.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    pub visibility: Option<CssThemeVisibility>,
}
