//! Layouts bundle and HTTP routes.

use std::sync::Arc;

use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::platform::Platform;

use super::handlers as h;
use super::service::LayoutService;
use super::store::LayoutStore;

/// Long-lived layouts dependency bundle held on `AppState`.
#[derive(Clone)]
pub struct LayoutsSetup {
    service: Arc<LayoutService>,
}

impl LayoutsSetup {
    /// Build once from `&Platform`, keeping only the database, clock, live
    /// personalization and ListenBrainz settings, and event hub.
    pub fn build(platform: &Platform) -> Self {
        let store = LayoutStore::new(platform.db.clone(), platform.clock.clone());
        let service = LayoutService::new(
            store,
            platform.settings.live(),
            platform.settings.live(),
            platform.settings.live(),
            platform.settings.live(),
            platform.settings.live(),
            platform.events.clone(),
        );
        Self {
            service: Arc::new(service),
        }
    }

    /// The wired layouts service.
    pub fn service(&self) -> &LayoutService {
        &self.service
    }
}

/// Personal layout routes for signed-in users and shared house layout routes
/// for admins.
pub fn routes() -> Routes<LayoutsSetup> {
    Routes::new()
        .user(routes!(h::get_layout_stat_metrics))
        .user(routes!(
            h::get_my_layout,
            h::put_my_layout,
            h::delete_my_layout
        ))
        .user(routes!(h::get_inherited_layout))
        .admin(routes!(
            h::get_shared_layout,
            h::put_shared_layout,
            h::delete_shared_layout
        ))
        .admin(routes!(h::reset_all_layouts))
}
