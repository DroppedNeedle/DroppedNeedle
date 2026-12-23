//! Outbound notifications wiring bundle (`NotificationsSetup`) and route table.

use std::sync::Arc;

use droppedneedle_acquire::notifications_port::NotificationSink;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::jobs::queue::{JobHandler, JobQueue, KindSpec};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::platform::Platform;

use crate::settings::wiring::SettingsSetup;

use super::deliver::{NotificationDeliverer, SPEC};
use super::http as h;
use super::store::NotificationStore;

/// Long-lived outbound notifications dependency bundle held on `AppState`.
#[derive(Clone)]
pub struct NotificationsSetup {
    store: Arc<NotificationStore>,
    deliverer: Arc<NotificationDeliverer>,
}

impl NotificationsSetup {
    /// Build once from `&Platform` and the durable `JobQueue`, before
    /// `AcquireStores::open` so the transactional sink is constructor-injected
    /// with zero late-binding slots.
    pub fn build(platform: &Platform, jobs: JobQueue, clock: Arc<dyn Clock>) -> Self {
        let store = Arc::new(NotificationStore::new(
            platform.db.clone(),
            clock.clone(),
            platform.ids.clone(),
            platform.crypto.clone(),
            jobs,
            platform.settings.live(),
        ));
        let deliverer = NotificationDeliverer::new(
            platform.http.card_feed_public().clone(),
            platform.http.card_feed().clone(),
            store.clone(),
            platform.settings.live(),
            platform.crypto.clone(),
            clock,
        );
        Self { store, deliverer }
    }

    /// Initialize the fast-path `AtomicU32` active-events mask from SQLite + settings.
    pub async fn init_mask(&self) {
        self.store.refresh_mask().await;
    }

    /// Transactional [`NotificationSink`] handle passed to `AcquireStores::open`.
    pub fn sink(&self) -> Arc<dyn NotificationSink> {
        self.store.sink()
    }

    /// The `notify.deliver` durable job specification and handler.
    pub fn job_handler(&self) -> (KindSpec, Arc<dyn JobHandler>) {
        (SPEC, self.deliverer.clone())
    }

    pub fn store(&self) -> &NotificationStore {
        &self.store
    }

    pub fn deliverer(&self) -> &NotificationDeliverer {
        &self.deliverer
    }
}

/// Admin settings routes (`GET/PUT /api/v3/settings/notifications`) that
/// coordinate [`SettingsService`] persistence with notification store cleanup.
pub fn settings_routes() -> Routes<(NotificationsSetup, SettingsSetup)> {
    Routes::new().admin(routes!(
        h::get_notification_settings,
        h::put_notification_settings
    ))
}

/// Notifications routes served directly from [`NotificationsSetup`].
pub fn routes() -> Routes<NotificationsSetup> {
    Routes::new()
        .admin(routes!(h::test_notification_ntfy_server))
        .admin(routes!(
            h::list_admin_notifications,
            h::create_admin_notification
        ))
        .admin(routes!(
            h::update_admin_notification,
            h::delete_admin_notification
        ))
        .admin(routes!(h::test_admin_notification))
        .user(routes!(h::get_my_notifications))
        .user(routes!(h::put_my_notification_target))
        .user(routes!(h::patch_my_notification_events))
        .user(routes!(h::re_enable_my_notification_target))
        .user(routes!(h::test_my_notifications))
}
