//! Custom cards bundle and HTTP routes.

use std::sync::Arc;

use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::{Live, sections::SecuritySettings};

use super::feeds::cache::FeedCache;
use super::feeds::fetch::FeedFetcher;
use super::feeds::handlers as fh;
use super::feeds::service::FeedService;
use super::feeds::store::FeedStore;
use super::handlers as h;
use super::runtime;
use super::service::CardService;
use super::store::CardStore;

/// Long-lived custom cards dependency bundle held on `AppState`.
#[derive(Clone)]
pub struct CardsSetup {
    service: Arc<CardService>,
    feeds: Arc<FeedService>,
    security: Live<SecuritySettings>,
}

impl CardsSetup {
    /// Build once from `&Platform`, keeping only the database, clock, id
    /// generator, data key, outbound card-feed HTTP clients, live custom cards
    /// policy, live security framing settings, and event hub.
    pub fn build(platform: &Platform) -> Self {
        let store = CardStore::new(
            platform.db.clone(),
            platform.clock.clone(),
            platform.ids.clone(),
        );
        let service = CardService::new(store, platform.settings.live(), platform.events.clone());
        let feed_store = FeedStore::new(
            platform.db.clone(),
            platform.clock.clone(),
            platform.crypto.clone(),
        );
        let feed_fetcher = FeedFetcher::new(
            platform.http.card_feed_public().clone(),
            platform.http.card_feed().clone(),
        );
        let feeds = FeedService::new(
            feed_store,
            feed_fetcher,
            FeedCache::new(),
            platform.settings.live(),
            platform.clock.clone(),
        );
        Self {
            service: Arc::new(service),
            feeds: Arc::new(feeds),
            security: platform.settings.live(),
        }
    }

    /// The wired custom cards service.
    pub fn service(&self) -> &CardService {
        &self.service
    }

    /// The wired named external card feeds service.
    pub fn feeds(&self) -> &FeedService {
        &self.feeds
    }

    /// Live security settings for framing ancestors on the sealed runtime shell.
    pub fn security(&self) -> &Live<SecuritySettings> {
        &self.security
    }
}

/// Personal custom card library, sealed runtime shell, KV state, export/import,
/// admin house card routes, and admin-configured named read-only feeds.
pub fn routes() -> Routes<CardsSetup> {
    Routes::new()
        .user(routes!(runtime::get_card_runtime))
        .user(routes!(fh::list_viewer_card_feeds))
        .user(routes!(fh::get_card_feed_data))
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
        .admin(routes!(fh::list_card_feeds, fh::create_card_feed))
        .admin(routes!(fh::test_card_feed))
        .admin(routes!(fh::update_card_feed, fh::delete_card_feed))
}
