//! Reusable custom Home cards (`app_custom_cards`), per-user card-private KV
//! state (`app_custom_card_state`), validation, export/import, and admin house
//! card management.

pub mod feeds;
pub mod handlers;
pub mod models;
pub mod runtime;
pub mod service;
pub(crate) mod sql;
pub mod store;
pub mod validate;
pub mod wiring;
