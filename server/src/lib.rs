//! DroppedNeedle v3 backend: the app that sits on the area crates.
//!
//! This crate holds the router, startup and wiring, `AppState`, the admin
//! and settings routes, the API document, the web UI and the server
//! binary. The areas are crates below it, from the bottom: kernel,
//! providers, auth, library, plugins, media, catalog, then acquire and
//! compat. The offline migration tool, `droppedneedle-tool`, sits above it.
//!
//! Layers: handlers (thin Axum handlers) call services holding domain logic;
//! services reach the outside world through trait ports implemented by
//! adapters. `AppState` carries every long-lived dependency, built once at
//! boot and injected by constructor. No global singletons.
//!
//! Panic-based handling of runtime failure is banned: `unwrap`, `expect` and
//! `panic!` are denied in non-test code by the workspace lints in
//! `server/Cargo.toml` (with tests allowed via `server/clippy.toml`), so
//! fallible paths return typed errors.

pub mod admin;
pub mod app;
pub mod appearance;
pub mod bootstrap;
pub mod cards;
pub mod docs;
pub mod handlers;
pub mod layouts;
pub mod middleware;
pub mod notifications;
pub mod security_headers;
pub mod settings;
pub mod setup;
pub mod state;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod upgrade_mode;
pub mod web;

pub use app::{create_app, create_app_with_web};
pub use state::AppState;
