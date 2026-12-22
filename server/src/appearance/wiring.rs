//! The appearance bundle and its routes.

use std::sync::Arc;

use super::check::CssRules;
use super::handlers as h;
use super::models::SiteAppearance;
use super::store::AppearanceStore;
use crate::settings::services::SettingsService;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
use droppedneedle_kernel::runtime_config::sections::Appearance;

/// What the appearance routes need, built once with the settings bundle.
#[derive(Clone)]
pub struct AppearanceSetup {
    /// Each person's stored appearance.
    pub store: AppearanceStore,
    /// The site section, read on every request.
    pub section: Live<Appearance>,
    /// The advanced section, for its one switch every person's browser
    /// needs: whether images load straight from their outside host.
    pub advanced: Live<AdvancedSettings>,
    /// The section service the site section saves through, so its save
    /// runs like every other section's.
    pub settings: Arc<SettingsService>,
    /// The custom CSS rules, decoded once for every check.
    pub rules: Arc<CssRules>,
}

impl AppearanceSetup {
    /// Build over `store` and the platform's settings, saving the site
    /// section through `settings`.
    pub fn build(
        platform: &Platform,
        store: AppearanceStore,
        settings: Arc<SettingsService>,
    ) -> Self {
        Self {
            store,
            section: platform.settings.live(),
            advanced: platform.settings.live(),
            settings,
            rules: Arc::new(CssRules::compiled()),
        }
    }

    /// The site's part of every person's appearance, read now.
    pub fn site(&self) -> SiteAppearance {
        super::service::site(&self.section, &self.advanced)
    }
}

/// The caller's own appearance for any signed-in user, and the site
/// section for admins.
pub fn routes() -> Routes<AppearanceSetup> {
    Routes::new()
        .user(routes!(h::get_my_appearance, h::put_my_appearance))
        .user(routes!(h::import_my_appearance))
        .user(routes!(h::list_my_css_saves))
        .user(routes!(h::list_my_css_themes, h::create_my_css_theme))
        .user(routes!(h::import_my_css_theme))
        .user(routes!(
            h::get_my_css_theme,
            h::update_my_css_theme,
            h::delete_my_css_theme
        ))
        .user(routes!(h::apply_my_css_theme))
        .user(routes!(h::list_shared_css_themes))
        .user(routes!(h::apply_shared_css_theme))
        .user(routes!(h::fork_shared_css_theme))
        .admin(routes!(h::list_admin_css_themes))
        .admin(routes!(h::get_admin_css_theme, h::delete_admin_css_theme))
        .admin(routes!(h::disable_admin_css_theme))
        .admin(routes!(h::enable_admin_css_theme))
        .admin(routes!(h::get_site_appearance, h::put_site_appearance))
}
