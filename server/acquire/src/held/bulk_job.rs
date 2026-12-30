//! Durable background bulk-action queue for held entries.
//!
//! Large bulk imports (`> 5` entries, up to 25) run on [`JobQueue`] so slow
//! NAS mounts and reverse-proxy timeouts never cut off an in-flight batch.
//! Each entry is heartbeated and emits `downloads.changed` SSE so open tabs
//! update live progress without polling timers.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_kernel::events::{DownloadsChanged, Event, EventHub};
use droppedneedle_kernel::jobs::BoxFuture;
use droppedneedle_kernel::jobs::queue::{
    JobCtx, JobError, JobHandler, JobKind, KindSpec, Outcome, PAYLOAD_INVALID, State,
};
use serde::{Deserialize, Serialize};

use super::service::{Acted, BulkAction, HeldService};
use crate::downloads::queue_rows::Viewer;

/// Durable job kind for background held bulk imports.
pub const HELD_BULK_KIND: JobKind = JobKind::new("held.bulk");

/// Durable job specification: never auto-retries a partially-imported batch,
/// heartbeats a 120s lease per entry up to 30 minutes total.
pub const SPEC: KindSpec = KindSpec::new(HELD_BULK_KIND)
    .max_attempts(1)
    .lease(Duration::from_secs(120))
    .run_timeout(Duration::from_secs(1800))
    .stop_grace(Duration::from_secs(15))
    .keep_done(Duration::from_secs(24 * 3600))
    .keep_failed(Duration::from_secs(7 * 24 * 3600));

/// Bounded number of recent bulk job snapshots kept in memory for reload recovery.
pub const MAX_TRACKED_JOBS: usize = 64;

/// Failure code recorded when a running bulk job stops on shutdown cancellation.
pub const BULK_CANCELLED: &str = "CANCELLED";

/// Failure code recorded when a running bulk job loses its durable lease.
pub const BULK_LEASE_LOST: &str = "LEASE_LOST";

/// Fixed user-safe failure copy shown when a durable bulk job failed or stopped.
pub const BULK_FAILED_MESSAGE: &str =
    "The bulk import stopped before finishing. Review any remaining held entries and try again.";

/// Stored action kind in `durable_jobs.payload_json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredBulkAction {
    Import,
    Discard,
}

impl From<BulkAction> for StoredBulkAction {
    fn from(action: BulkAction) -> Self {
        match action {
            BulkAction::Import => Self::Import,
            BulkAction::Discard => Self::Discard,
        }
    }
}

impl From<StoredBulkAction> for BulkAction {
    fn from(action: StoredBulkAction) -> Self {
        match action {
            StoredBulkAction::Import => Self::Import,
            StoredBulkAction::Discard => Self::Discard,
        }
    }
}

/// Durable payload stored on `held.bulk` jobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeldBulkJobPayload {
    pub owner_user_id: String,
    pub owner_is_admin: bool,
    pub action: StoredBulkAction,
    pub entry_ids: Vec<i64>,
}

/// One entry outcome recorded by the bulk job runner (already scrubbed).
#[derive(Debug, Clone)]
pub struct BulkEntryResult {
    pub entry_id: i64,
    pub outcome: Result<Acted, String>,
}

/// In-memory live progress snapshot for a running or recently finished bulk job.
#[derive(Debug, Clone)]
pub struct BulkJobSnapshot {
    pub owner_user_id: String,
    pub total: usize,
    pub processed: usize,
    pub results: Vec<BulkEntryResult>,
}

/// Lifecycle state returned by [`HeldService::bulk_job_status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkJobState {
    Queued,
    Running,
    Done,
    Failed,
}

impl From<State> for BulkJobState {
    fn from(state: State) -> Self {
        match state {
            State::Queued => Self::Queued,
            State::Running => Self::Running,
            State::Done => Self::Done,
            State::Failed => Self::Failed,
        }
    }
}

/// Combined durable status and live snapshot for `GET /api/v3/held/bulk/{job_id}`.
#[derive(Debug, Clone)]
pub struct BulkJobStatus {
    pub job_id: i64,
    pub action: BulkAction,
    pub state: BulkJobState,
    pub processed: usize,
    pub total: usize,
    pub results: Vec<BulkEntryResult>,
    pub message: Option<String>,
}

/// Bounded in-memory tracker for live bulk job progress and per-entry outcomes.
#[derive(Clone, Default)]
pub struct HeldBulkTracker {
    jobs: Arc<Mutex<VecDeque<(i64, BulkJobSnapshot)>>>,
}

impl HeldBulkTracker {
    /// Seed a newly queued job at `processed = 0` if not already tracked.
    ///
    /// Because `job_id` is a unique SQLite primary key and `SPEC` uses
    /// `max_attempts(1)`, a job never re-runs under the same id; keeping an
    /// existing entry prevents a late `enqueue_bulk` seed from wiping results
    /// already recorded by a fast worker.
    pub fn seed(&self, job_id: i64, owner_user_id: String, total: usize) {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if jobs.iter().any(|(id, _)| *id == job_id) {
            return;
        }
        while jobs.len() >= MAX_TRACKED_JOBS {
            jobs.pop_front();
        }
        jobs.push_back((
            job_id,
            BulkJobSnapshot {
                owner_user_id,
                total,
                processed: 0,
                results: Vec::with_capacity(total),
            },
        ));
    }

    /// Record one finished entry outcome and return the updated processed count.
    pub fn record(&self, job_id: i64, item: BulkEntryResult) -> usize {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, snapshot)) = jobs.iter_mut().find(|(id, _)| *id == job_id) {
            snapshot.processed = snapshot.processed.saturating_add(1);
            snapshot.results.push(item);
            return snapshot.processed;
        }
        0
    }

    /// Read a tracked job's current snapshot, if still retained in memory.
    pub fn get(&self, job_id: i64) -> Option<BulkJobSnapshot> {
        let jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        jobs.iter()
            .find(|(id, _)| *id == job_id)
            .map(|(_, snapshot)| snapshot.clone())
    }
}

/// `JobQueue` handler running queued held bulk actions one entry at a time.
#[derive(Clone)]
pub struct HeldBulkJobs {
    held: Arc<HeldService>,
    events: EventHub,
}

impl HeldBulkJobs {
    pub fn new(held: Arc<HeldService>, events: EventHub) -> Self {
        Self { held, events }
    }
}

impl JobHandler for HeldBulkJobs {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let held = Arc::clone(&self.held);
        let events = self.events.clone();
        Box::pin(async move {
            let Ok(payload) = job.payload::<HeldBulkJobPayload>() else {
                return Outcome::Fail {
                    code: PAYLOAD_INVALID,
                };
            };
            let viewer = Viewer {
                user_id: payload.owner_user_id.clone(),
                admin: payload.owner_is_admin,
            };
            let action: BulkAction = payload.action.into();
            let job_id = job.id();
            held.bulk_tracker().seed(
                job_id,
                payload.owner_user_id.clone(),
                payload.entry_ids.len(),
            );

            for entry_id in payload.entry_ids {
                if job.token().is_cancelled() {
                    events.publish(Event::DownloadsChanged(DownloadsChanged {
                        id: format!("held-bulk:{job_id}:cancelled"),
                    }));
                    return Outcome::Fail {
                        code: BULK_CANCELLED,
                    };
                }
                let outcome = held
                    .run_bulk_entry(&viewer, entry_id, action, &payload.owner_user_id)
                    .await;
                let processed = held
                    .bulk_tracker()
                    .record(job_id, BulkEntryResult { entry_id, outcome });
                events.publish(Event::DownloadsChanged(DownloadsChanged {
                    id: format!("held-bulk:{job_id}:{processed}"),
                }));
                match job.heartbeat().await {
                    Ok(()) => {}
                    Err(JobError::LeaseLost) => {
                        events.publish(Event::DownloadsChanged(DownloadsChanged {
                            id: format!("held-bulk:{job_id}:lease-lost"),
                        }));
                        return Outcome::Fail {
                            code: BULK_LEASE_LOST,
                        };
                    }
                    Err(error) => {
                        tracing::warn!(job_id, %error, "held bulk heartbeat failed");
                    }
                }
            }

            events.publish(Event::DownloadsChanged(DownloadsChanged {
                id: format!("held-bulk:{job_id}:done"),
            }));
            Outcome::Done
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_evicts_oldest_past_max_tracked_jobs() {
        let tracker = HeldBulkTracker::default();
        for id in 1..=(MAX_TRACKED_JOBS as i64 + 5) {
            tracker.seed(id, format!("user-{id}"), 3);
        }
        assert!(tracker.get(1).is_none());
        assert!(tracker.get(5).is_none());
        assert!(tracker.get(6).is_some());
        assert!(tracker.get(MAX_TRACKED_JOBS as i64 + 5).is_some());
    }

    #[test]
    fn seed_after_record_preserves_progress_and_results() {
        let tracker = HeldBulkTracker::default();
        tracker.seed(42, "u-ada".to_owned(), 6);
        let processed = tracker.record(
            42,
            BulkEntryResult {
                entry_id: 101,
                outcome: Ok(Acted {
                    imported: 1,
                    owned: 0,
                    discarded: 0,
                    held: Vec::new(),
                    message: None,
                }),
            },
        );
        assert_eq!(processed, 1);

        // Late seed from enqueue_bulk after a fast worker already recorded progress.
        tracker.seed(42, "u-ada".to_owned(), 6);
        let snap = tracker.get(42).expect("tracked snapshot");
        assert_eq!(snap.processed, 1);
        assert_eq!(snap.total, 6);
        assert_eq!(snap.results.len(), 1);
        assert_eq!(snap.results[0].entry_id, 101);
    }
}
