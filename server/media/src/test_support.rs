//! What tests need from this crate and production never uses: the statement registry, a report queue with no worker and the
//! stream route over any engine.
//!
//! Compiled for this crate's tests and for the `test-support` feature only.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::playback::reports::ReportQueue;
use crate::stream::engine::StreamEngine;
use crate::stream::routes::{StreamState, stream_get, stream_head};
use droppedneedle_kernel::db::statement::StatementFile;

impl ReportQueue {
    /// Build a queue with no worker: every report drops immediately. For
    /// tests that never assert what a server was sent.
    pub fn detached() -> Self {
        let (queue, _) = Self::channel();
        queue
    }
}

/// The stream route at a relative path over any engine, for tests that
/// drive it with fakes.
pub fn stream_routes<E>(state: StreamState<E>) -> axum::Router
where
    E: StreamEngine + Send + Sync + 'static,
{
    axum::Router::new()
        .route(
            "/stream/{source}/{*key}",
            axum::routing::get(stream_get::<E>).head(stream_head::<E>),
        )
        .with_state(state)
}

/// Every `sql.rs` of this crate, one line each, for the schema test.
pub fn statement_files() -> Vec<StatementFile> {
    vec![
        crate::history::sql::registered(),
        crate::playback::sql::registered(),
        crate::remotes::sql::registered(),
        crate::scrobblers::sql::registered(),
        crate::stream::sql::registered(),
    ]
}

static UNLINK_GATE: Mutex<Option<(PathBuf, Arc<tokio::sync::Notify>)>> = Mutex::new(None);

/// Pause `WholeFiles` eviction unlinking when it would remove `path`.
pub fn set_unlink_gate(gate: Option<(PathBuf, Arc<tokio::sync::Notify>)>) {
    *UNLINK_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = gate;
}

/// Wait on a test-installed unlink gate when `paths` contains its target.
pub async fn wait_unlink_gate(paths: &[PathBuf]) {
    let gate = UNLINK_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_ref()
        .filter(|(path, _)| paths.iter().any(|candidate| candidate == path))
        .map(|(_, gate)| Arc::clone(gate));
    if let Some(gate) = gate {
        gate.notified().await;
    }
}
