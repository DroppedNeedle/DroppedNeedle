//! Acquisition: requests, downloads, sources, flows, imports, landing.
//!
//! Seven areas plus a unification layer:
//!
//! - [`requests`] serves the user-facing ask/approval/wanted surface.
//! - [`downloads`] owns the durable task journal, task plans, watchdog
//!   math, recovery classification, quarantine, and the worker that
//!   drives every download through them.
//! - [`slskd`] and [`usenet`] own the source clients and indexers, which
//!   all fail with one [`client_error::ClientError`]; [`deemix`] owns the
//!   Deemix client and its session.
//! - [`flows`] runs the wanted watcher, follow poll, upgrade sweep and
//!   request-status sweep.
//! - [`follows`] owns the follows, their auto-download approvals and the
//!   follow poll's cursors.
//! - [`drop_import`] takes uploaded music into the library.
//! - [`held`] keeps every file waiting for a person's decision in one
//!   list, whichever door it came through.
//! - [`imports`] serves Lidarr/Spotify import plus the download client status.
//! - [`landing`] verifies a finished download, matches it to the
//!   requested release, and publishes it into the library or holds it.
//! - [`intake`] places matched files in the library, the same way for
//!   every door they come through (a download, an upload, a held file).
//! - [`target`] works out what a task fetches (its edition, tracklist and
//!   wanted tracks; a single track is fetched as part of its album), with
//!   [`edition`] answering which edition the library has chosen.
//! - [`search_jobs`] runs manual album searches: every source's ranked
//!   candidates for one album, and the pick that starts a download.
//! - [`notifications`] tells people, through ntfy and Discord, when a
//!   request they made reaches the library or fails.
//!
//! The `db`, `dispatch`, `search`, `sources`, `clients`, `settings`, `probes`,
//! `readiness`, and `wiring` modules unify the per-area seams onto one
//! production spelling each (one [`dispatch::DownloadDispatch`] starts
//! every download, every source is one
//! [`downloads::sources::DownloadSource`] in the worker's list, and so on)
//! and assemble the [`wiring::AcquireSetup`] bundle the app mounts.

// The requests area's one `sql!` block expands one level per statement.
#![recursion_limit = "256"]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod client_error;
pub mod clients;
pub mod db;
pub mod deemix;
pub mod dispatch;
pub mod downloads;
pub mod drop_import;
pub mod edition;
pub mod flows;
pub mod folder_overlap;
pub mod follows;
pub mod held;
pub(crate) mod http;
pub mod import_folder;
pub mod imports;
pub mod intake;
pub mod landing;
pub mod library_ready;
pub mod library_removal;
pub mod notifications;
pub mod playlist_requests;
pub mod plugin_events;
pub mod plugin_source;
pub mod probes;
pub mod readiness;
pub mod reason;
pub mod requests;
pub mod search;
pub mod search_jobs;
pub mod settings;
pub mod setup_folders;
pub mod slskd;
pub mod sources;
pub mod spotify_sync;
pub mod target;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod usenet;
pub mod wiring;

pub use wiring::AcquireSetup;
