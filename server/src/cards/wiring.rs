//! Custom cards bundle and HTTP routes.

use std::sync::Arc;

use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::platform::Platform;

use super::handlers as h;
use super::service::CardService;
use super::store::CardStore;

/// Long-lived custom cards dependency bundle held on `AppState`.
#[derive(Clone)]
pub struct CardsSetup {
    service: Arc<CardService>,
}

impl CardsSetup {
    /// Build once from `&Platform`, keeping only the database, clock, id
    /// generator, live custom cards policy, and event hub.
    pub fn build(platform: &Platform) -> Self {
        let store = CardStore::new(
            platform.db.clone(),
            platform.clock.clone(),
            platform.ids.clone(),
        );
        let service = CardService::new(store, platform.settings.live(), platform.events.clone());
        Self {
            service: Arc::new(service),
        }
    }

    /// The wired custom cards service.
    pub fn service(&self) -> &CardService {
        &self.service
    }
}

/// Personal custom card library, KV state, export/import, and admin house
/// card routes.
pub fn routes() -> Routes<CardsSetup> {
    Routes::new()
        .user(routes!(h::list_custom_cards, h::create_custom_card))
        .user(routes!(h::import_custom_card))
        .user(routes!(
            h::get_custom_card,
            h::update_custom_card,
            h::delete_custom_card
        ))
        .user(routes!(h::duplicate_custom_card))
        .user(routes!(h::export_custom_card))
        .user(routes!(h::get_card_state, h::clear_card_state))
        .user(routes!(h::put_card_state_key, h::delete_card_state_key))
        .admin(routes!(h::create_house_card))
        .admin(routes!(h::get_custom_card_usage))
        .admin(routes!(h::update_house_card, h::delete_house_card))
        .admin(routes!(h::clone_card_to_house))
}
