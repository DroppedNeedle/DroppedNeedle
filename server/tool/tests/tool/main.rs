//! Integration tests for `droppedneedle-tool`: export, import, migration and the CLI.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "../../../tests/common/mod.rs"]
mod common;
mod import_support;

mod export_envelope;
mod export_seal;
mod export_v2;
mod import_migration;
mod import_pipeline;
mod import_safety;
mod import_validate;
mod migration_artists;
mod migration_jellyfin_ids;
mod migration_library;
mod migration_pipeline;
mod tooling_cli;
mod upgrade_mode;
