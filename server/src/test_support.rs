//! What tests need from the server crate and production never uses: the
//! statement registry. The test hooks the app serves are in `app.rs`,
//! `handlers.rs` and `bootstrap/jobs.rs`, behind `config.test_hooks`.
//!
//! Compiled for this crate's tests and for the `test-support` feature only.

use droppedneedle_kernel::db::statement::StatementFile;

/// Every `sql.rs` of this crate, one line each, for the schema test.
pub fn statement_files() -> Vec<StatementFile> {
    vec![
        crate::admin::sql::registered(),
        crate::appearance::sql::registered(),
        crate::cards::sql::registered(),
        crate::layouts::sql::registered(),
        crate::notifications::sql::registered(),
        crate::settings::sql::registered(),
        crate::upgrade_mode::sql::registered(),
    ]
}

impl crate::AppState {
    /// Wait until an in-flight card feed fetch for `slug` has at least
    /// `min_waiters` coalesced followers waiting on its singleflight slot.
    pub async fn wait_card_feed_waiters(&self, slug: &str, min_waiters: usize) {
        // The in-flight map holds 1 Arc, the leader holds 1, and InFlightGuard
        // holds 1 (= 3); each coalesced follower holds 1 additional clone.
        let target = 3 + min_waiters;
        loop {
            let ready = {
                let guard = self
                    .cards
                    .feeds()
                    .cache
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .in_flight
                    .iter()
                    .any(|((s, _), slot)| s == slug && std::sync::Arc::strong_count(slot) >= target)
            };
            if ready {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }
}
