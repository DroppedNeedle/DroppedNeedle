//! Library activity: the activity feed.
//!
//! [`feed`] builds what `GET /library/activity` answers from the scan
//! runs and the identification queue. [`store`] holds the SQL. This file
//! has the [`Activity`] service. The `activity.changed`
//! event stream reads the same change revisions from the event hub's own
//! poller.

pub mod feed;
pub(crate) mod sql;
pub mod store;

use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;

use self::feed::{FeedInputs, LibraryActivity};
use super::scan::models::{Counters, ScanRun};
use super::scan::sqlite_store::SqliteScanStore;
use super::scan::store::ScanStoreError;
use super::scans::store_error;
use super::service::ServiceError;
use super::wiring::ScanCoordinator;

/// The activity feed.
#[derive(Clone)]
pub struct Activity {
    pub(crate) coordinator: Arc<ScanCoordinator>,
    pub(crate) scan_store: Arc<SqliteScanStore>,
    pub(crate) clock: Arc<dyn Clock>,
}

impl Activity {
    /// The activity feed. Administrators also see which part of the
    /// library each scan covers. Blocking.
    pub fn library_activity(&self, admin: bool) -> Result<LibraryActivity, ServiceError> {
        let with_counters = |run: ScanRun| -> (ScanRun, Counters) {
            match self.coordinator.snapshot(&run.id) {
                Ok((fresh, _, counters)) => (fresh, counters),
                Err(_) => {
                    let counters = run.counters;
                    (run, counters)
                }
            }
        };
        let runs: Vec<(ScanRun, Counters)> = self
            .coordinator
            .current_runs()
            .map_err(store_error)?
            .into_iter()
            .map(with_counters)
            .collect();
        let latest = self
            .coordinator
            .history(1)
            .map_err(store_error)?
            .into_iter()
            .next()
            .map(with_counters);
        let now = self.clock.now_secs();
        // One snapshot, so the counts and the revisions agree.
        let (identification, revisions, operations) = self
            .scan_store
            .db()
            .read_blocking("library_activity", |conn| {
                Ok::<_, ScanStoreError>((
                    store::identification_snapshot(conn, now)?,
                    store::library_revisions(conn)?,
                    if admin {
                        store::operation_work(conn)?
                    } else {
                        Vec::new()
                    },
                ))
            })
            .map_err(store_error)?;
        Ok(feed::build(FeedInputs {
            runs: &runs,
            latest_terminal: latest.as_ref(),
            identification: &identification,
            operations: &operations,
            revisions,
            admin,
            // v3 keeps no live MusicBrainz health signal the library can
            // read, so the card never claims the provider is down.
            provider_unavailable: false,
            now,
        }))
    }
}
