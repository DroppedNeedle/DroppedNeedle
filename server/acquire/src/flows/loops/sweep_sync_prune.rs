//! Background upgrade sweep, request-status sync sweep, and store-prune loops.

use std::sync::Arc;

use super::epoch;
use super::follow::album_dispatch;
use crate::dispatch::{DispatchOrigin, DispatchOutcome, DownloadDispatch};
use crate::downloads::journal::Journal;
use crate::downloads::state::TaskStatus;
use crate::flows::retention;
use crate::flows::seams::TickSink;
use crate::flows::stores::{AdminDirectory, LibraryPresence, UpgradePolicy, UpgradeWorklist};
use crate::requests::error::RequestsError;
use crate::requests::ledger::WatchOutcome;
use crate::requests::settle::announce_fulfilled;
use crate::requests::sqlite::{RequestStore, WantedStore};
use crate::search_jobs::store::JobStore;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
use droppedneedle_kernel::runtime_config::sections::{DownloadPolicy, EditionPreferences};

/// What one upgrade sweep accomplished.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepSummary {
    /// Upgrade grabs enqueued.
    pub enqueued: usize,
    /// Items skipped because no admin could own them (whole sweep).
    pub skipped_no_admin: bool,
    /// Items that errored (each isolated from the rest).
    pub errors: usize,
}

/// Upgrade-sweep dependencies.
pub struct SweepDeps {
    /// The download policy, re-read every pass so enabling needs no
    /// restart.
    pub policy: Live<DownloadPolicy>,
    /// Cutoff-unmet worklist.
    pub worklist: Arc<UpgradeWorklist>,
    /// Admin directory for sweep ownership.
    pub admins: AdminDirectory,
    /// Download dispatch.
    pub downloads: Arc<DownloadDispatch>,
    /// Durable ticks.
    pub ticks: Arc<dyn TickSink>,
    /// Edition preferences: whether management may touch unconfirmed
    /// matches, as the landing's replace check reads it.
    pub editions: Live<EditionPreferences>,
}

/// Run one background-upgrade sweep: while upgrades are allowed
/// and the scan is enabled, walk the cutoff-unmet worklist and enqueue at
/// most `max_per_run` origin-`upgrade` grabs owned by the oldest admin.
/// An album with a live download is not grabbed again and does not count
/// as enqueued. An album with an open held entry waits for its decision,
/// and one whose last upgrade finished inside its back-off waits that
/// out; a poison item never
/// starves its siblings.
pub async fn sweep_tick(now: i64, deps: &SweepDeps) -> SweepSummary {
    let Some(policy) = deps.policy.read() else {
        return SweepSummary::default();
    };
    let policy = UpgradePolicy::from_policy(&policy);
    if !(policy.upgrade_allowed && policy.scan_enabled) {
        return SweepSummary::default();
    }
    let Some(owner) = deps.admins.oldest_admin().await else {
        return SweepSummary {
            skipped_no_admin: true,
            ..SweepSummary::default()
        };
    };
    let mut summary = SweepSummary::default();
    let items = match deps.worklist.list_cutoff_unmet(&policy.cutoff).await {
        Ok(items) => items,
        Err(error) => {
            tracing::warn!(?error, "upgrade sweep could not read the worklist");
            summary.errors += 1;
            return summary;
        }
    };
    let mut resting = match deps.worklist.list_resting(now).await {
        Ok(resting) => resting,
        Err(error) => {
            tracing::warn!(?error, "upgrade sweep could not read its back-off");
            summary.errors += 1;
            return summary;
        }
    };
    // An upgrade of a group whose copy is flagged would only be held, unless
    // management may touch unconfirmed matches (never while that does not
    // read).
    let manage_unconfirmed = deps
        .editions
        .read()
        .is_some_and(|editions| editions.manage_unconfirmed);
    if !manage_unconfirmed {
        match deps.worklist.flagged().await {
            Ok(flagged) => resting.extend(flagged),
            Err(error) => {
                tracing::warn!(?error, "upgrade sweep could not read the flagged albums");
                summary.errors += 1;
                return summary;
            }
        }
    }
    for item in items {
        if summary.enqueued >= policy.max_per_run {
            break;
        }
        if resting.contains(&item.rg_mbid) {
            continue;
        }
        let dispatch = album_dispatch(
            &owner,
            &item.rg_mbid,
            &item.artist,
            &item.title,
            DispatchOrigin::Upgrade,
            None,
        );
        match deps.downloads.dispatch(&dispatch).await {
            Ok(DispatchOutcome::Dispatched { task_id }) => {
                deps.ticks.emit(
                    "upgrade.enqueued",
                    &format!("upgrade {} enqueued as {task_id}", item.rg_mbid),
                    now,
                );
                summary.enqueued += 1;
            }
            Ok(DispatchOutcome::Active { .. }) => {}
            Err(cause) => {
                tracing::warn!(rg_mbid = %item.rg_mbid, %cause, "upgrade dispatch failed");
                summary.errors += 1;
            }
        }
    }
    summary
}

/// What one status-sweep pass accomplished.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncSummary {
    /// Finished tasks whose requests were settled.
    pub settled: usize,
    /// Album requests imported because the library holds the album.
    pub imported: usize,
    /// Rows that errored (each isolated).
    pub errors: usize,
}

/// Retention policy for the store prune, read on every pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneSettings {
    /// Terminal requests and finished watches older than this go.
    pub retention_days: u64,
    /// Hours between prunes.
    pub interval_hours: u64,
    /// Grace period in days before unheld songs move to the recycle bin, or
    /// `None` when auto-recycling unheld songs is turned off.
    pub unheld_days: Option<u64>,
}

impl PruneSettings {
    /// The retention policy the advanced section sets.
    pub fn from_section(section: &AdvancedSettings) -> Self {
        Self {
            retention_days: crate::settings::clamp_u64(section.request_history_retention_days),
            interval_hours: crate::settings::clamp_u64(section.store_prune_interval_hours),
            unheld_days: section.unheld_songs_auto_recycle_enabled.then(|| {
                crate::settings::clamp_u64(section.unheld_songs_retention_days).clamp(1, 3650)
            }),
        }
    }
}

/// Store-prune dependencies.
pub struct PruneDeps {
    /// Shared database handle for acquire operational retention sweeps.
    pub db: crate::db::AcquireDb,
    /// The section the retention policy comes from.
    pub settings: Live<AdvancedSettings>,
    /// Request ledger.
    pub ledger: RequestStore,
    /// Wanted watches.
    pub watches: WantedStore,
    /// Manual album searches.
    pub search_jobs: JobStore,
    /// Library removal mutations for auto-recycling unheld songs.
    pub albums: droppedneedle_library::removal::Mutations,
    /// Fast-path flag: true once `acquire_unheld_songs` is confirmed empty while disabled.
    pub unheld_clean_while_off: Arc<std::sync::atomic::AtomicBool>,
}

/// What one prune removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneSummary {
    /// Terminal requests deleted.
    pub requests: u64,
    /// Finished watches deleted.
    pub watches: u64,
    /// Manual search jobs deleted.
    pub search_jobs: u64,
    /// Orphaned complete download attempts deleted.
    pub orphaned_download_attempts: u64,
    /// Old new-release feed rows deleted.
    pub new_release_feed: u64,
    /// Old terminal drop-import jobs deleted.
    pub drop_import_jobs: u64,
    /// Unheld songs moved into the recycle bin.
    pub unheld_songs: u64,
}

/// One prune at `now`: terminal requests and stopped or fulfilled watches
/// past the retention window go. The
/// window is clamped to the settings' 30..3650 days. Manual search jobs
/// keep their own, shorter window (see [`JobStore::prune`]). Closed
/// operational tables (new-release feed, terminal drop-import jobs, and
/// orphaned complete download attempts) are also pruned in 500-row
/// background chunks, and unheld songs past their grace period move to the
/// recycle bin when enabled.
pub async fn prune_tick(now: i64, deps: &PruneDeps) -> Result<PruneSummary, RequestsError> {
    prune_tick_with_cancel(
        now,
        deps,
        &droppedneedle_kernel::jobs::CancellationToken::new(),
    )
    .await
}

/// [`prune_tick`] with cooperative shutdown cancellation.
pub async fn prune_tick_with_cancel(
    now: i64,
    deps: &PruneDeps,
    cancel: &droppedneedle_kernel::jobs::CancellationToken,
) -> Result<PruneSummary, RequestsError> {
    // Unreadable retention prunes nothing: a default window could delete
    // history the admin chose to keep.
    let Some(section) = deps.settings.read() else {
        return Ok(PruneSummary::default());
    };
    let days = PruneSettings::from_section(&section)
        .retention_days
        .clamp(30, 3650);
    let cutoff = u64::try_from(now)
        .unwrap_or(0)
        .saturating_sub(days * 86_400);
    let requests = deps.ledger.prune_terminal(cutoff).await?;
    let watches = deps.watches.prune(cutoff).await?;
    let search_jobs = deps
        .search_jobs
        .prune(now as f64)
        .await
        .map_err(|cause| RequestsError::internal(&cause))?;
    let retention = retention::prune_operational_history(&deps.db, now)
        .await
        .map_err(|cause| RequestsError::internal(&cause.to_string()))?;
    let unheld_songs = super::super::unheld::recycle_unheld(now, deps, cancel).await?;
    Ok(PruneSummary {
        requests,
        watches,
        search_jobs,
        orphaned_download_attempts: retention.orphaned_download_attempts,
        new_release_feed: retention.new_release_feed,
        drop_import_jobs: retention.drop_import_jobs,
        unheld_songs,
    })
}

/// Status-sweep dependencies.
pub struct SyncDeps {
    /// Request ledger.
    pub ledger: RequestStore,
    /// The download journal: a missed settle is written through it.
    pub journal: Arc<Journal>,
    /// Library presence for album rows no task can settle.
    pub library: Arc<LibraryPresence>,
    /// Durable ticks.
    pub ticks: Arc<dyn TickSink>,
}

/// Run one status sweep, the safety net behind the journal: requests
/// normally follow their task in the transaction that settles it. A
/// finished task whose linked requests did not follow (a link made after
/// the settle, a write outside the journal) settles them now through the
/// journal; an album request with no task left to follow, or a failed one
/// whose task is gone, is imported when the library holds the album.
/// With nothing to do the sweep writes nothing.
pub async fn sync_tick(now: i64, deps: &SyncDeps) -> SyncSummary {
    let mut summary = SyncSummary::default();
    match deps.ledger.unsettled_tasks().await {
        Ok(tasks) => {
            let tasks: Vec<(String, TaskStatus)> = tasks
                .into_iter()
                .filter_map(|(id, status)| TaskStatus::parse(&status).map(|status| (id, status)))
                .collect();
            if !tasks.is_empty() {
                let count = tasks.len();
                let at = now as f64;
                let settled = deps
                    .journal
                    .run("requests.sweep", move |store| {
                        for (task_id, status) in &tasks {
                            store.settle_requests(task_id, *status, at)?;
                        }
                        Ok(())
                    })
                    .await;
                match settled {
                    Ok(()) => summary.settled += count,
                    Err(error) => {
                        tracing::warn!(%error, "status sweep could not settle finished tasks");
                        summary.errors += 1;
                    }
                }
            }
        }
        Err(error) => {
            tracing::warn!(?error, "status sweep could not read finished tasks");
            summary.errors += 1;
        }
    }
    let albums = match deps.ledger.albums_without_task().await {
        Ok(albums) => albums,
        Err(error) => {
            tracing::warn!(?error, "status sweep could not read taskless requests");
            summary.errors += 1;
            return summary;
        }
    };
    for key in albums {
        if !deps.library.contains(&key).await {
            continue;
        }
        match deps
            .ledger
            .settle_in_library(&key, WatchOutcome::InLibrary, epoch(now))
            .await
        {
            Ok(fulfilled) => {
                summary.imported += fulfilled.len();
                announce_fulfilled(deps.ticks.as_ref(), fulfilled, now);
            }
            Err(error) => {
                tracing::warn!(%key, ?error, "status sweep could not settle a held album");
                summary.errors += 1;
            }
        }
    }
    summary
}
