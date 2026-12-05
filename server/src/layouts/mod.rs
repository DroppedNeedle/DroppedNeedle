//! Customizable multi-page widget boards (`app_page_layouts` and
//! `app_shared_page_layouts`), personal and admin house layout routes,
//! validation, lenient read decoding with future-release built-in merging,
//! and role-preserving availability projection.

pub mod handlers;
pub mod models;
pub mod service;
pub(crate) mod sql;
pub mod store;
pub mod validate;
pub mod wiring;
