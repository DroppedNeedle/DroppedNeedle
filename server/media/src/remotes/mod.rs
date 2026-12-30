//! Remote sources: one adapter for Jellyfin, Navidrome, and Plex.
//!
//! The adapters share one browse surface. [`RemoteHandle`](source::RemoteHandle)
//! is the single browse entry point, and per-source adapters translate their
//! server's payloads into the [`models`] views. The native `/api/v3` routes use
//! the unified shapes.
//!
//! Quirks, each cited at its call site, with the server version it was seen on:
//! Jellyfin 10.11 `MediaBrowser` auth (issue #151), the Navidrome 0.62.0
//! single-folder probe (repeated/unknown `musicFolderId`), the Plex
//! http-to-https base upgrade and playlist-composite fallback, and the
//! Subsonic/Jellyfin/Plex envelope and pagination rules.
//!
//! Layout: `handlers` parse and render; `service` resolves the caller's
//! connection and runs the call; `linking` answers the connection status
//! and links or unlinks the caller's own account; `connections` holds the
//! admin servers (read from settings per call) and the per-user links
//! (sealed rows in `user_connections`); `folders` holds the Navidrome
//! folder preferences; `source` holds the unified surface plus the import
//! sink; `transport` holds the HTTP side the source clients share (capped
//! reads, status mapping, decoding, the per-source bound);
//! `jellyfin`/`navidrome`/`plex` hold the source clients; `analytics`
//! summarizes listening history; `reader` serves the stream gateway;
//! `presence_feed` feeds the jobs presence loop from the live registry and
//! the upstream sessions; `warmup` keeps the MBID album index the album
//! match reads first; `playlist_sync` is the admin route that forces
//! one Navidrome playlist sync; and `refresh` sends the rescans Library
//! Management queues after a run.
//! The loopback mock servers the tests run against live in the testkit
//! crate.
//! `MediaSetup` mounts [`handlers::routes`] inside the session gate.

pub mod analytics;
pub mod connections;
pub mod error;
pub mod folders;
pub mod handlers;
pub mod jellyfin;
pub mod jellyfin_models;
pub mod linking;
pub mod models;
pub mod navidrome;
pub mod navidrome_models;
pub mod playlist_sync;
pub mod plex;
pub mod plex_models;
pub mod presence_feed;
pub mod reader;
pub mod refresh;
pub mod service;
mod shared;
pub mod source;
pub(crate) mod sql;
pub mod transport;
pub mod warmup;
