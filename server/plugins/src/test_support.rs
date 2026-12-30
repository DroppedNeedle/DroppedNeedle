//! What tests need from this crate and production never uses: the statement registry.
//!
//! Compiled for this crate's tests and for the `test-support` feature only.

use droppedneedle_kernel::db::statement::StatementFile;

/// Every `sql.rs` of this crate, one line each, for the schema test.
pub fn statement_files() -> Vec<StatementFile> {
    vec![crate::capabilities::sql::registered()]
}

impl crate::host::PluginHost {
    /// Wait until every background subscriber event delivery has finished.
    pub async fn wait_events_idle(&self) {
        loop {
            let empty = self
                .events
                .inflight
                .lock()
                .map(|guard| guard.busy.is_empty() && guard.active.is_empty())
                .unwrap_or(true);
            if empty {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }
}
