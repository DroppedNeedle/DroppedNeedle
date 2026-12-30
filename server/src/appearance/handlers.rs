//! Thin appearance handlers. The one `From<AppearanceError> for ApiError`
//! here gives the service's errors a status.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::runtime_config::sections::Appearance;

use super::check::Limit;
use super::models::{
    AdminCssTheme, AdminCssThemeSummary, AppearanceImported, AppearanceUpdate, CssRefusal, CssSave,
    CssTheme, CssThemeCreate, CssThemeFork, CssThemePackage, CssThemeSummary, CssThemeUpdate,
    MyAppearance, SharedCssThemeSummary,
};
use super::service::{self, AppearanceError};
use super::store::MAX_CSS_THEMES;
use super::wiring::AppearanceSetup;
use crate::settings::models::OperationResult;
use droppedneedle_kernel::db::DbError;

/// A sheet the check refuses.
pub const CUSTOM_CSS_REFUSED: &str = "CUSTOM_CSS_REFUSED";
/// A sheet past its length limit.
pub const CUSTOM_CSS_TOO_LONG: &str = "CUSTOM_CSS_TOO_LONG";
/// People's own CSS is turned off on this server.
pub const CUSTOM_CSS_TURNED_OFF: &str = "CUSTOM_CSS_TURNED_OFF";
/// No theme of the caller's has that id.
pub const CSS_THEME_NOT_FOUND: &str = "CSS_THEME_NOT_FOUND";
/// A theme name is empty, holds a control character, or is too long.
pub const CSS_THEME_NAME_INVALID: &str = "CSS_THEME_NAME_INVALID";
/// The caller already holds a theme under that folded name.
pub const CSS_THEME_NAME_TAKEN: &str = "CSS_THEME_NAME_TAKEN";
/// The caller already holds the most themes allowed.
pub const CSS_THEME_LIMIT_REACHED: &str = "CSS_THEME_LIMIT_REACHED";
/// A theme's sheet is empty or only whitespace.
pub const CSS_THEME_EMPTY: &str = "CSS_THEME_EMPTY";
/// An admin has disabled the theme, so it cannot be shared again.
pub const CSS_THEME_DISABLED: &str = "CSS_THEME_DISABLED";
/// A theme package whose version, source id, revision or content hash is
/// not sound; `details` names the field in `field`.
pub const CSS_THEME_PACKAGE_INVALID: &str = "CSS_THEME_PACKAGE_INVALID";

impl From<AppearanceError> for ApiError {
    fn from(error: AppearanceError) -> Self {
        match error {
            AppearanceError::Refused(problems) => ApiError::new(
                StatusCode::BAD_REQUEST,
                CUSTOM_CSS_REFUSED,
                "This CSS uses something that is not allowed.",
            )
            .with_details(serde_json::to_value(CssRefusal { problems }).unwrap_or_default()),
            AppearanceError::TooLong { limit } => ApiError::new(
                StatusCode::BAD_REQUEST,
                CUSTOM_CSS_TOO_LONG,
                format!("This CSS is longer than {limit} characters."),
            )
            .with_details(serde_json::json!({ "limit": limit })),
            AppearanceError::TurnedOff => ApiError::new(
                StatusCode::FORBIDDEN,
                CUSTOM_CSS_TURNED_OFF,
                "Custom CSS is turned off on this server.",
            ),
            AppearanceError::ThemeNotFound => ApiError::new(
                StatusCode::NOT_FOUND,
                CSS_THEME_NOT_FOUND,
                "No CSS theme with that id.",
            ),
            AppearanceError::ThemeNameInvalid => ApiError::new(
                StatusCode::BAD_REQUEST,
                CSS_THEME_NAME_INVALID,
                "That name is not allowed. Use 1 to 64 characters with no control characters.",
            ),
            AppearanceError::ThemeNameTaken => ApiError::new(
                StatusCode::CONFLICT,
                CSS_THEME_NAME_TAKEN,
                "You already have a theme with that name.",
            ),
            AppearanceError::ThemeLimitReached => ApiError::new(
                StatusCode::CONFLICT,
                CSS_THEME_LIMIT_REACHED,
                format!("You already have {MAX_CSS_THEMES} CSS themes. Delete one first."),
            ),
            AppearanceError::ThemeCssEmpty => ApiError::new(
                StatusCode::BAD_REQUEST,
                CSS_THEME_EMPTY,
                "A theme's CSS cannot be empty.",
            ),
            AppearanceError::ThemeDisabled => ApiError::new(
                StatusCode::CONFLICT,
                CSS_THEME_DISABLED,
                "An admin has disabled this theme, so it cannot be shared again.",
            ),
            AppearanceError::ThemePackageInvalid { field } => ApiError::new(
                StatusCode::BAD_REQUEST,
                CSS_THEME_PACKAGE_INVALID,
                "That CSS theme package is not valid.",
            )
            .with_details(serde_json::json!({ "field": field })),
            AppearanceError::Store(error @ DbError::Busy { .. }) => ApiError::unavailable(
                Unavailable::ServerBusy,
                format!("database busy during an appearance change: {error}"),
            ),
            AppearanceError::Store(error) => {
                ApiError::internal(format!("appearance store failed: {error}"))
            }
        }
    }
}

/// Read your own theme, desktop sidebar state and custom CSS, with the site's CSS.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/me/appearance",
    responses((status = 200, description = "Own appearance", body = MyAppearance))
)]
pub async fn get_my_appearance(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
) -> Result<Json<MyAppearance>, ApiError> {
    service::read(&setup.store, setup.site(), caller.user_id())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Save your own theme, desktop sidebar state or custom CSS. A field left out
/// keeps its value, and a change any part of which is refused saves nothing.
#[utoipa::path(
    put,
    tag = "users",
    path = "/api/v3/me/appearance",
    request_body = AppearanceUpdate,
    responses(
        (status = 200, description = "Saved appearance", body = MyAppearance),
        (status = 400, description = "The CSS is refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
        (status = 403, description = "Custom CSS is turned off on this server (`CUSTOM_CSS_TURNED_OFF`)"),
    )
)]
pub async fn put_my_appearance(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    ValidJson(body): ValidJson<AppearanceUpdate>,
) -> Result<Json<MyAppearance>, ApiError> {
    service::save(
        &setup.store,
        setup.site(),
        &setup.rules,
        caller.user_id(),
        body,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// Move the theme and CSS this browser kept to your account, once. An
/// account that already holds them keeps its own and changes nothing.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/me/appearance/import",
    request_body = AppearanceUpdate,
    responses(
        (status = 200, description = "The appearance as stored, and whether this call wrote it", body = AppearanceImported),
        (status = 400, description = "The CSS is refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
        (status = 403, description = "Custom CSS is turned off on this server (`CUSTOM_CSS_TURNED_OFF`)"),
    )
)]
pub async fn import_my_appearance(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    ValidJson(body): ValidJson<AppearanceUpdate>,
) -> Result<Json<AppearanceImported>, ApiError> {
    service::import(
        &setup.store,
        setup.site(),
        &setup.rules,
        caller.user_id(),
        body,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// List your last saves of your custom CSS, newest first.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/me/appearance/css-saves",
    responses((status = 200, description = "Own CSS saves, newest first", body = Vec<CssSave>))
)]
pub async fn list_my_css_saves(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
) -> Result<Json<Vec<CssSave>>, ApiError> {
    service::saves(&setup.store, caller.user_id())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read the site CSS and whether people may add their own.
#[utoipa::path(
    get,
    tag = "settings",
    path = "/api/v3/settings/appearance",
    responses((status = 200, description = "Site appearance", body = Appearance))
)]
pub async fn get_site_appearance(
    State(setup): State<AppearanceSetup>,
    _caller: Admin,
) -> Result<Json<Appearance>, ApiError> {
    setup
        .settings
        .get::<Appearance>()
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the site CSS and whether people may add their own. The site CSS
/// passes the same check as a person's, with a longer limit.
#[utoipa::path(
    put,
    tag = "settings",
    path = "/api/v3/settings/appearance",
    request_body = Appearance,
    responses(
        (status = 200, description = "Saved site appearance", body = Appearance),
        (status = 400, description = "The CSS is refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
    )
)]
pub async fn put_site_appearance(
    State(setup): State<AppearanceSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<Appearance>,
) -> Result<Json<Appearance>, ApiError> {
    service::check_sheet(&body.site_css, Limit::Site, &setup.rules)?;
    setup
        .settings
        .save(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// List your CSS themes, alphabetical by name. Summaries never hold a sheet.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/me/appearance/css-themes",
    responses((status = 200, description = "Own CSS themes, alphabetical", body = Vec<CssThemeSummary>))
)]
pub async fn list_my_css_themes(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
) -> Result<Json<Vec<CssThemeSummary>>, ApiError> {
    service::list_themes(&setup.store, caller.user_id())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read one of your CSS themes in full. Another person's id answers 404,
/// as an unknown one does.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/me/appearance/css-themes/{theme_id}",
    params(("theme_id" = String, Path, description = "The theme's id")),
    responses(
        (status = 200, description = "Own CSS theme", body = CssTheme),
        (status = 404, description = "No theme of yours has that id (`CSS_THEME_NOT_FOUND`)"),
    )
)]
pub async fn get_my_css_theme(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    Path(theme_id): Path<String>,
) -> Result<Json<CssTheme>, ApiError> {
    service::get_theme(&setup.store, caller.user_id(), &theme_id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Snapshot CSS as a new theme of yours, under a name no other theme of
/// yours folds to.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/me/appearance/css-themes",
    request_body = CssThemeCreate,
    responses(
        (status = 200, description = "The new theme", body = CssTheme),
        (status = 400, description = "The name is invalid (`CSS_THEME_NAME_INVALID`), the CSS empty (`CSS_THEME_EMPTY`), refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
        (status = 403, description = "Custom CSS is turned off on this server (`CUSTOM_CSS_TURNED_OFF`)"),
        (status = 409, description = "The folded name is taken (`CSS_THEME_NAME_TAKEN`) or the theme limit is reached (`CSS_THEME_LIMIT_REACHED`)"),
    )
)]
pub async fn create_my_css_theme(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    ValidJson(body): ValidJson<CssThemeCreate>,
) -> Result<Json<CssTheme>, ApiError> {
    service::create_theme(
        &setup.store,
        &setup.site(),
        &setup.rules,
        caller.user_id(),
        body,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// Import a portable CSS theme package as a new private theme of yours.
/// The package's version, source id, revision and content hash are checked
/// first; the name, sheet, site switch and theme limit then answer as for
/// saving a new theme, and no existing theme changes.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/me/appearance/css-themes/import",
    request_body = CssThemePackage,
    responses(
        (status = 200, description = "The new private theme", body = CssTheme),
        (status = 400, description = "The package is invalid (`CSS_THEME_PACKAGE_INVALID`, the field in `details`), the name is invalid (`CSS_THEME_NAME_INVALID`), the CSS empty (`CSS_THEME_EMPTY`), refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
        (status = 403, description = "Custom CSS is turned off on this server (`CUSTOM_CSS_TURNED_OFF`)"),
        (status = 409, description = "The folded name is taken (`CSS_THEME_NAME_TAKEN`) or the theme limit is reached (`CSS_THEME_LIMIT_REACHED`)"),
    )
)]
pub async fn import_my_css_theme(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    ValidJson(body): ValidJson<CssThemePackage>,
) -> Result<Json<CssTheme>, ApiError> {
    service::import_theme_package(
        &setup.store,
        &setup.site(),
        &setup.rules,
        caller.user_id(),
        body,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// Change one of your themes: a field left out keeps its value, and an
/// update that changes nothing writes nothing.
#[utoipa::path(
    put,
    tag = "users",
    path = "/api/v3/me/appearance/css-themes/{theme_id}",
    params(("theme_id" = String, Path, description = "The theme's id")),
    request_body = CssThemeUpdate,
    responses(
        (status = 200, description = "The theme as stored", body = CssTheme),
        (status = 400, description = "The name is invalid (`CSS_THEME_NAME_INVALID`), the CSS empty (`CSS_THEME_EMPTY`), refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
        (status = 403, description = "Custom CSS is turned off on this server (`CUSTOM_CSS_TURNED_OFF`)"),
        (status = 404, description = "No theme of yours has that id (`CSS_THEME_NOT_FOUND`)"),
        (status = 409, description = "The folded name is taken (`CSS_THEME_NAME_TAKEN`) or the theme is disabled by an admin (`CSS_THEME_DISABLED`)"),
    )
)]
pub async fn update_my_css_theme(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    Path(theme_id): Path<String>,
    ValidJson(body): ValidJson<CssThemeUpdate>,
) -> Result<Json<CssTheme>, ApiError> {
    service::update_theme(
        &setup.store,
        &setup.site(),
        &setup.rules,
        caller.user_id(),
        &theme_id,
        body,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// Delete one of your themes. Your current CSS and its saves stay.
#[utoipa::path(
    delete,
    tag = "users",
    path = "/api/v3/me/appearance/css-themes/{theme_id}",
    params(("theme_id" = String, Path, description = "The theme's id")),
    responses(
        (status = 200, description = "Deleted", body = OperationResult),
        (status = 404, description = "No theme of yours has that id (`CSS_THEME_NOT_FOUND`)"),
    )
)]
pub async fn delete_my_css_theme(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    Path(theme_id): Path<String>,
) -> Result<Json<OperationResult>, ApiError> {
    service::delete_theme(&setup.store, caller.user_id(), &theme_id)
        .await
        .map(|()| Json(OperationResult { success: true }))
        .map_err(ApiError::from)
}

/// Apply one of your themes as your CSS, through the usual save. The
/// theme itself is unchanged, and its sheet is checked again first.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/me/appearance/css-themes/{theme_id}/apply",
    params(("theme_id" = String, Path, description = "The theme's id")),
    responses(
        (status = 200, description = "Your appearance with the theme applied", body = MyAppearance),
        (status = 400, description = "The stored sheet is now refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
        (status = 403, description = "Custom CSS is turned off on this server (`CUSTOM_CSS_TURNED_OFF`)"),
        (status = 404, description = "No theme of yours has that id (`CSS_THEME_NOT_FOUND`)"),
    )
)]
pub async fn apply_my_css_theme(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    Path(theme_id): Path<String>,
) -> Result<Json<MyAppearance>, ApiError> {
    service::apply_theme(
        &setup.store,
        setup.site(),
        &setup.rules,
        caller.user_id(),
        &theme_id,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// List the CSS themes other people on this server have shared,
/// alphabetical by name. The caller's own shared themes stay in their own
/// list. Summaries never hold a sheet, a login username, a user id or an email.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/me/appearance/shared-css-themes",
    responses((status = 200, description = "Shared CSS themes, alphabetical", body = Vec<SharedCssThemeSummary>))
)]
pub async fn list_shared_css_themes(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
) -> Result<Json<Vec<SharedCssThemeSummary>>, ApiError> {
    service::list_shared_themes(&setup.store, caller.user_id())
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Apply one shared CSS theme as your CSS, through the usual save. The
/// shared theme itself is unchanged.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/me/appearance/shared-css-themes/{theme_id}/apply",
    params(("theme_id" = String, Path, description = "The theme's id")),
    responses(
        (status = 200, description = "Your appearance with the shared theme applied", body = MyAppearance),
        (status = 400, description = "The stored sheet is now refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
        (status = 403, description = "Custom CSS is turned off on this server (`CUSTOM_CSS_TURNED_OFF`)"),
        (status = 404, description = "No shared theme has that id (`CSS_THEME_NOT_FOUND`)"),
    )
)]
pub async fn apply_shared_css_theme(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    Path(theme_id): Path<String>,
) -> Result<Json<MyAppearance>, ApiError> {
    service::apply_shared_theme(
        &setup.store,
        setup.site(),
        &setup.rules,
        caller.user_id(),
        &theme_id,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// Fork one shared CSS theme as a new private theme of yours. Left out,
/// the copy takes the shared theme's name; the original is unchanged.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/me/appearance/shared-css-themes/{theme_id}/fork",
    params(("theme_id" = String, Path, description = "The theme's id")),
    request_body = CssThemeFork,
    responses(
        (status = 200, description = "The new private theme", body = CssTheme),
        (status = 400, description = "The name is invalid (`CSS_THEME_NAME_INVALID`), the stored sheet empty (`CSS_THEME_EMPTY`), refused (`CUSTOM_CSS_REFUSED`, its problems in `details`) or too long (`CUSTOM_CSS_TOO_LONG`)"),
        (status = 403, description = "Custom CSS is turned off on this server (`CUSTOM_CSS_TURNED_OFF`)"),
        (status = 404, description = "No shared theme has that id (`CSS_THEME_NOT_FOUND`)"),
        (status = 409, description = "The folded name is taken (`CSS_THEME_NAME_TAKEN`) or the theme limit is reached (`CSS_THEME_LIMIT_REACHED`)"),
    )
)]
pub async fn fork_shared_css_theme(
    State(setup): State<AppearanceSetup>,
    User(caller): User,
    Path(theme_id): Path<String>,
    ValidJson(body): ValidJson<CssThemeFork>,
) -> Result<Json<CssTheme>, ApiError> {
    service::fork_shared_theme(
        &setup.store,
        &setup.site(),
        &setup.rules,
        caller.user_id(),
        &theme_id,
        body,
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// List every shared CSS theme for moderation, disabled ones included,
/// alphabetical by name. Private themes are never listed.
#[utoipa::path(
    get,
    tag = "admin",
    path = "/api/v3/admin/css-themes",
    responses((status = 200, description = "Shared CSS themes, alphabetical", body = Vec<AdminCssThemeSummary>))
)]
pub async fn list_admin_css_themes(
    State(setup): State<AppearanceSetup>,
    caller: Admin,
) -> Result<Json<Vec<AdminCssThemeSummary>>, ApiError> {
    service::list_admin_themes(&setup.store, &caller)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Read one shared CSS theme in full for review, disabled or not. A private
/// or unknown id answers 404.
#[utoipa::path(
    get,
    tag = "admin",
    path = "/api/v3/admin/css-themes/{theme_id}",
    params(("theme_id" = String, Path, description = "The theme's id")),
    responses(
        (status = 200, description = "Shared CSS theme", body = AdminCssTheme),
        (status = 404, description = "No shared theme has that id (`CSS_THEME_NOT_FOUND`)"),
    )
)]
pub async fn get_admin_css_theme(
    State(setup): State<AppearanceSetup>,
    caller: Admin,
    Path(theme_id): Path<String>,
) -> Result<Json<AdminCssTheme>, ApiError> {
    service::get_admin_theme(&setup.store, &caller, &theme_id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Disable one shared theme: it leaves every shared list and answers 404
/// to everyone but its owner, and cannot be shared again until re-enabled.
/// Disabling twice changes nothing the second time, and nobody's current
/// CSS or save history is touched.
#[utoipa::path(
    post,
    tag = "admin",
    path = "/api/v3/admin/css-themes/{theme_id}/disable",
    params(("theme_id" = String, Path, description = "The theme's id")),
    responses(
        (status = 200, description = "The theme as it stands", body = AdminCssTheme),
        (status = 404, description = "No shared theme has that id (`CSS_THEME_NOT_FOUND`)"),
    )
)]
pub async fn disable_admin_css_theme(
    State(setup): State<AppearanceSetup>,
    caller: Admin,
    Path(theme_id): Path<String>,
) -> Result<Json<AdminCssTheme>, ApiError> {
    service::disable_admin_theme(&setup.store, &caller, &theme_id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Re-enable one disabled shared theme: it returns to every shared list.
/// Enabling twice changes nothing the second time, and nobody's current
/// CSS or save history is touched.
#[utoipa::path(
    post,
    tag = "admin",
    path = "/api/v3/admin/css-themes/{theme_id}/enable",
    params(("theme_id" = String, Path, description = "The theme's id")),
    responses(
        (status = 200, description = "The theme as it stands", body = AdminCssTheme),
        (status = 404, description = "No shared theme has that id (`CSS_THEME_NOT_FOUND`)"),
    )
)]
pub async fn enable_admin_css_theme(
    State(setup): State<AppearanceSetup>,
    caller: Admin,
    Path(theme_id): Path<String>,
) -> Result<Json<AdminCssTheme>, ApiError> {
    service::enable_admin_theme(&setup.store, &caller, &theme_id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Delete one shared theme. Nobody's current CSS or save history changes;
/// a private or unknown id answers 404.
#[utoipa::path(
    delete,
    tag = "admin",
    path = "/api/v3/admin/css-themes/{theme_id}",
    params(("theme_id" = String, Path, description = "The theme's id")),
    responses(
        (status = 200, description = "Deleted", body = OperationResult),
        (status = 404, description = "No shared theme has that id (`CSS_THEME_NOT_FOUND`)"),
    )
)]
pub async fn delete_admin_css_theme(
    State(setup): State<AppearanceSetup>,
    caller: Admin,
    Path(theme_id): Path<String>,
) -> Result<Json<OperationResult>, ApiError> {
    service::delete_admin_theme(&setup.store, &caller, &theme_id)
        .await
        .map(|()| Json(OperationResult { success: true }))
        .map_err(ApiError::from)
}
