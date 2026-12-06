//! Admin-configured named read-only external feeds (`app_card_feeds`) for
//! sandboxed Home Code Cards (`dn.feed(slug)`).
//!
//! Feeds never accept caller-supplied URLs or headers at read time: admins
//! register each slug with a fixed URL, format (`json` or `rss`), optional
//! encrypted secret header, TTL, and visibility flags. Reads go through an
//! SSRF-hardened fetcher and a bounded singleflight in-memory TTL cache.

pub mod cache;
pub mod fetch;
pub mod handlers;
pub mod models;
pub mod rss;
pub mod service;
pub mod store;
