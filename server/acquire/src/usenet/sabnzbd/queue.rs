//! SABnzbd download queue adapter: enqueue, queue/history polling, abort, and materialization.

use std::path::{Path, PathBuf};

use tokio::sync::Mutex;

use super::client::{SabnzbdClient, checked_nzb};
use super::error::{NzbFetchError, NzbGrab, SabnzbdError, redact_query_secrets};
use super::mount::{
    category_dir, diagnose_mount, mount_healthy, non_empty, resolve_exact_local_storage,
};
use crate::client_error::ClientError;
use crate::usenet::policy::UsenetPolicy;
use crate::usenet::sabnzbd_models::{HistorySlot, QueueSlot};
use droppedneedle_providers::newznab::NewznabClient;
use droppedneedle_providers::{PayloadKind, ProviderError, RequestPriority};

/// Queue states that move 0 bytes (never active transfers). Anything else
/// in the queue that isn't true `Downloading` is post-processing.
const QUEUE_NOT_ACTIVE: [&str; 4] = ["queued", "grabbing", "propagating", "paused"];
/// History window for job lookups.
const HISTORY_LIMIT: u32 = 50;

/// Client-agnostic task correlation, Usenet half.
#[derive(Debug, Clone, Default)]
pub struct TaskHandle {
    /// Always `usenet` here.
    pub source: String,
    /// `droppedneedle-{task_id}`: the pre-enqueue key.
    pub job_name: String,
    /// SABnzbd's unique key, filled after the add returns.
    pub nzo_id: String,
}

/// One status poll.
#[derive(Debug, Clone, Default)]
pub struct TaskStatus {
    /// `queued` / `downloading` / `processing` / `completed` / `failed`.
    pub status: String,
    /// Usenet jobs are folder-granular: always 1 file.
    pub files_total: u32,
    /// 1 once completed.
    pub files_completed: u32,
    /// Total bytes (queue: from MB; history: `bytes`).
    pub bytes_total: u64,
    /// Bytes in hand.
    pub bytes_downloaded: u64,
    /// 0-100; held at 100 through post-processing.
    pub progress_percent: f64,
    /// Failure detail when `failed`.
    pub error: Option<String>,
    /// True only for the true `Downloading` state.
    pub has_active_transfer: bool,
    /// 1 when the job was found, 0 when it is (not yet) anywhere.
    pub matched_transfers: u32,
}

/// Fresh evidence about bytes and client records.
#[derive(Debug, Clone, Default)]
pub struct Materialization {
    /// `active` / `completed` / `failed` / `missing`.
    pub state: String,
    /// Resolved job id, when known.
    pub nzo_id: String,
    /// SABnzbd-namespace storage path, when reported.
    pub remote_storage: String,
    /// DroppedNeedle mount root.
    pub mount_root: String,
    /// Exact local workspace, when resolvable.
    pub workspace_path: String,
    /// Whether the mount itself is usable.
    pub mount_healthy: bool,
}

/// Mount cross-check.
#[derive(Debug, Clone)]
pub struct MountDiagnosis {
    /// SABnzbd can introspect its downloads: always true here.
    pub supported: bool,
    /// Completed rows seen.
    pub completed_downloads: usize,
    /// Whether the mount holds any file at all.
    pub mount_has_files: bool,
    /// Whether the mount root exists and this container can read it.
    pub mount_readable: bool,
    /// Sampled completions locatable under the mount.
    pub resolvable_downloads: usize,
    /// Sampled completions whose job folder is still under the mount.
    pub sampled_downloads: usize,
    /// SABnzbd's own complete dir, in its namespace.
    pub client_downloads_dir: Option<String>,
}

/// Health answer.
#[derive(Debug, Clone)]
pub struct Health {
    /// `ok` or `error`.
    pub status: String,
    /// Server version, when known.
    pub version: Option<String>,
    /// Human summary.
    pub message: String,
}

/// Fetch a release's NZB through its indexer's client, so the grab is paced
/// and counted on the indexer. The download worker asks, so it is background.
pub(in crate::usenet) async fn grab_nzb(
    grab: &NewznabClient,
    url: &str,
) -> Result<Vec<u8>, NzbFetchError> {
    let bytes = grab
        .fetch_nzb(url, RequestPriority::BackgroundSync)
        .await
        .map_err(|error| grab_failed(&error))?;
    checked_nzb(bytes, 200, None)
}

/// A failed grab in the terms the enqueue path decides on. The error names
/// only the provider, never the enclosure URL or its key.
fn grab_failed(error: &ProviderError) -> NzbFetchError {
    let status = match error {
        ProviderError::RateLimited { .. } => {
            return NzbFetchError::Paced {
                retry_after: error.retry_after_secs(),
            };
        }
        ProviderError::Payload {
            kind: PayloadKind::TooLarge,
            ..
        } => return NzbFetchError::TooLarge,
        ProviderError::Transport { .. } => {
            return NzbFetchError::Transport(error.to_string());
        }
        ProviderError::Invalid { .. } | ProviderError::Redirect { .. } => {
            return NzbFetchError::Refused("the indexer refused the NZB address");
        }
        ProviderError::NotFound { .. } => return NzbFetchError::Gone,
        ProviderError::Unauthorized { .. } | ProviderError::Rejected { .. } => 401,
        ProviderError::Forbidden { .. } => 403,
        ProviderError::Unavailable { .. } => 503,
        ProviderError::BadRequest { status, .. } | ProviderError::Server { status, .. } => *status,
        _ => 502,
    };
    NzbFetchError::Definitive {
        status,
        snippet: String::new(),
    }
}

/// The download side of Usenet: enqueue, poll, abort, locate.
///
/// Enqueue fetches the NZB, validates it, and `addfile`s it; only a
/// no-response transport failure falls back to `addurl`, never a policy
/// refusal of the address or a hop. A release from a
/// native Newznab indexer is fetched through that indexer's client; one
/// from Prowlarr (a service the user runs) or a plugin is fetched directly.
/// Status walks
/// queue→history, and only the true `Downloading` state sets
/// `has_active_transfer`, so Grabbing/Queued/Paused/post-processing never
/// trip the stall/queued watchdogs.
pub struct SabnzbdQueue {
    client: SabnzbdClient,
    // The key itself lives only in the raw client; the queue keeps just
    // the configured bit for `is_configured`.
    configured: bool,
    mount: PathBuf,
    policy: UsenetPolicy,
    complete_dir_cache: Mutex<Option<String>>,
}

impl SabnzbdQueue {
    /// Build over the raw client. `downloads_mount` is DroppedNeedle's
    /// mount of SABnzbd's completed output.
    pub fn new(
        client: SabnzbdClient,
        url: &str,
        api_key: &str,
        downloads_mount: PathBuf,
        policy: UsenetPolicy,
    ) -> Self {
        SabnzbdQueue {
            client,
            configured: !url.is_empty() && !api_key.is_empty(),
            // A relative folder means "under the working directory"; made
            // absolute once so every path joined onto it is too.
            mount: std::path::absolute(&downloads_mount).unwrap_or(downloads_mount),
            policy,
            complete_dir_cache: Mutex::new(None),
        }
    }

    /// Client name for routing.
    pub fn client_name(&self) -> &'static str {
        "sabnzbd"
    }

    /// Configured means URL + key were both present at build time.
    pub fn is_configured(&self) -> bool {
        self.configured
    }

    /// DroppedNeedle's mount of SABnzbd's completed output.
    pub fn downloads_mount(&self) -> &Path {
        &self.mount
    }

    /// Health never raises: failures become the error variant.
    pub async fn health_check(&self) -> Health {
        match self.client.version(self.policy.poll_timeout).await {
            Ok(version) => Health {
                status: "ok".to_owned(),
                version: if version.is_empty() {
                    None
                } else {
                    Some(version.clone())
                },
                message: if version.is_empty() {
                    "SABnzbd".to_owned()
                } else {
                    format!("SABnzbd {version}")
                },
            },
            Err(SabnzbdError::Client(error @ ClientError::Redirected { .. })) => Health {
                status: "error".to_owned(),
                version: None,
                message: error.to_string(),
            },
            Err(error @ SabnzbdError::HostNotWhitelisted) => Health {
                status: "error".to_owned(),
                version: None,
                message: error.to_string(),
            },
            Err(err) => {
                // Health surfaces a plain summary; the technical detail
                // stays in the log, never on the status surface.
                tracing::warn!(%err, "sabnzbd health check failed");
                Health {
                    status: "error".to_owned(),
                    version: None,
                    message: if err.is_auth() {
                        "SABnzbd rejected the API key".to_owned()
                    } else {
                        "SABnzbd unreachable".to_owned()
                    },
                }
            }
        }
    }

    /// SABnzbd's category names (for the settings picker).
    pub async fn get_categories(&self) -> Result<Vec<String>, SabnzbdError> {
        self.client.get_cats(self.policy.poll_timeout).await
    }

    /// SABnzbd's completed-downloads dir (the settings mount hint).
    pub async fn get_complete_dir(&self) -> Result<String, SabnzbdError> {
        Ok(self.complete_dir().await)
    }

    /// Enqueue one album release: `droppedneedle-{task_id}` job, NZB
    /// fetched as `grab` says + validated, `addfile`'d.
    /// `category`/`priority`/`pp` ride along.
    pub async fn enqueue_album(
        &self,
        task_id: &str,
        nzb_url: Option<&str>,
        grab: NzbGrab<'_>,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
    ) -> Result<TaskHandle, SabnzbdError> {
        self.enqueue(
            task_id,
            None,
            nzb_url,
            grab,
            category,
            priority,
            post_processing,
        )
        .await
    }

    /// Enqueue one album release under a worker-built job name. The worker
    /// passes `droppedneedle-{task_id}-{candidate_index}`:
    /// the counter keeps failover attempts distinct on the client and is
    /// the shape the orphan reconciler recognises. `grab` says how the
    /// release's NZB is fetched.
    #[allow(clippy::too_many_arguments)]
    pub async fn enqueue_album_as(
        &self,
        task_id: &str,
        job_name: &str,
        nzb_url: Option<&str>,
        grab: NzbGrab<'_>,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
    ) -> Result<TaskHandle, SabnzbdError> {
        self.enqueue(
            task_id,
            Some(job_name),
            nzb_url,
            grab,
            category,
            priority,
            post_processing,
        )
        .await
    }

    /// Enqueue one track. Usenet has no reliable single-track search: the
    /// track resolved to its album upstream, so this is the same
    /// release enqueue under a track-derived job name.
    #[allow(clippy::too_many_arguments)]
    pub async fn enqueue_track(
        &self,
        task_id: &str,
        track_job: &str,
        nzb_url: Option<&str>,
        grab: NzbGrab<'_>,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
    ) -> Result<TaskHandle, SabnzbdError> {
        self.enqueue(
            task_id,
            Some(track_job),
            nzb_url,
            grab,
            category,
            priority,
            post_processing,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn enqueue(
        &self,
        task_id: &str,
        job_name: Option<&str>,
        nzb_url: Option<&str>,
        grab: NzbGrab<'_>,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
    ) -> Result<TaskHandle, SabnzbdError> {
        let Some(url) = nzb_url else {
            return Err(SabnzbdError::MissingNzbUrl);
        };
        let job_name = job_name.unwrap_or("").to_owned();
        let job_name = if job_name.is_empty() {
            format!("droppedneedle-{task_id}")
        } else {
            job_name
        };
        let fetched = match grab {
            NzbGrab::Indexer(grab) => grab_nzb(grab, url).await,
            NzbGrab::Direct => {
                self.client
                    .fetch_nzb(url, self.policy.enqueue_timeout)
                    .await
            }
        };
        let nzb_bytes = match fetched {
            Ok(bytes) => bytes,
            Err(NzbFetchError::Transport(_)) => {
                // No-response transport failure: this indexer may be
                // reachable only from the SABnzbd host, so hand SABnzbd
                // the enclosure URL. The URL is never logged: enclosures
                // carry the indexer apikey. A grab through the indexer's
                // client already counted this one against its cap.
                let response = self
                    .client
                    .add_url(
                        &job_name,
                        url,
                        category,
                        priority,
                        post_processing,
                        self.policy.enqueue_timeout,
                    )
                    .await?;
                let Some(nzo_id) = response.nzo_ids.first() else {
                    return Err(SabnzbdError::RejectedNzbUrl);
                };
                return Ok(TaskHandle {
                    source: crate::downloads::source_tag::SourceTag::Usenet.to_string(),
                    job_name,
                    nzo_id: nzo_id.clone(),
                });
            }
            Err(NzbFetchError::Refused(_)) => return Err(SabnzbdError::RejectedNzb),
            Err(NzbFetchError::Definitive { status, .. }) => {
                return Err(SabnzbdError::NzbRefused { status });
            }
            Err(NzbFetchError::Gone) => return Err(SabnzbdError::NzbGone),
            Err(NzbFetchError::Paced { retry_after }) => {
                return Err(SabnzbdError::NzbPaced { retry_after });
            }
            Err(NzbFetchError::TooLarge) => return Err(SabnzbdError::NzbTooLarge),
            Err(NzbFetchError::ContentRejection { snippet, .. }) => {
                // An error page can echo the URL it was asked for.
                return Err(SabnzbdError::Api(format!(
                    "indexer returned a non-NZB body (likely an error/limit page): {snippet}"
                )));
            }
        };
        let response = self
            .client
            .add_file(
                &job_name,
                &nzb_bytes,
                category,
                priority,
                post_processing,
                self.policy.enqueue_timeout,
            )
            .await?;
        let Some(nzo_id) = response.nzo_ids.first() else {
            return Err(SabnzbdError::RejectedNzb);
        };
        Ok(TaskHandle {
            source: crate::downloads::source_tag::SourceTag::Usenet.to_string(),
            job_name,
            nzo_id: nzo_id.clone(),
        })
    }

    /// Poll queue, then history. A job in neither reads `missing` with no
    /// matched transfers: just added and not listed yet, or gone. Callers
    /// tell the two apart by time (the materialize watchdog) and never
    /// treat a missing job as live.
    pub async fn get_status(&self, handle: &TaskHandle) -> Result<TaskStatus, SabnzbdError> {
        let queue = self.client.queue(self.policy.poll_timeout).await?;
        if let Some(slot) = unique_queue_slot(&queue.slots, handle)? {
            return Ok(queue_status(slot));
        }
        if let Some(slot) = self.find_history_slot(handle).await? {
            return Ok(history_status(&slot));
        }
        Ok(TaskStatus {
            status: "missing".to_owned(),
            ..TaskStatus::default()
        })
    }

    /// Stop an active job and remove only client-owned incomplete data.
    /// Completed output is not client-owned: abort returns false so the
    /// cleanup service validates and removes its exact workspace first.
    pub async fn abort(&self, handle: &TaskHandle) -> Result<bool, SabnzbdError> {
        let nzo_id = self.resolve_nzo_id(handle).await?;
        if nzo_id.is_empty() {
            return Ok(true);
        }
        let queue = self.client.queue(self.policy.poll_timeout).await?;
        if queue.slots.iter().any(|slot| slot.nzo_id == nzo_id) {
            return self
                .client
                .delete_queue(&nzo_id, true, self.policy.poll_timeout)
                .await;
        }
        let slot = self.find_history_slot(handle).await?;
        let Some(slot) = slot else {
            return Ok(true);
        };
        if slot.status.eq_ignore_ascii_case("failed") {
            return self
                .client
                .delete_history(&nzo_id, true, false, self.policy.poll_timeout)
                .await;
        }
        Ok(false)
    }

    /// Fresh evidence about the job's bytes and records, inspected
    /// separately from removal so local cleanup stays durable.
    pub async fn inspect_materialization(
        &self,
        handle: &TaskHandle,
    ) -> Result<Materialization, SabnzbdError> {
        let queue = self.client.queue(self.policy.poll_timeout).await?;
        if let Some(slot) = unique_queue_slot(&queue.slots, handle)? {
            return Ok(Materialization {
                state: "active".to_owned(),
                nzo_id: slot.nzo_id.clone(),
                mount_root: self.mount.display().to_string(),
                mount_healthy: self.downloads_mount_healthy().await,
                ..Materialization::default()
            });
        }
        let slot = self.find_history_slot(handle).await?;
        let mount_healthy = self.downloads_mount_healthy().await;
        let Some(slot) = slot else {
            return Ok(Materialization {
                state: "missing".to_owned(),
                mount_root: self.mount.display().to_string(),
                mount_healthy,
                ..Materialization::default()
            });
        };
        let local = if slot.storage.is_empty() {
            None
        } else {
            self.exact_local_storage(&slot.storage, &slot.category)
                .await?
        };
        Ok(Materialization {
            state: if slot.status.eq_ignore_ascii_case("failed") {
                "failed".to_owned()
            } else {
                "completed".to_owned()
            },
            nzo_id: slot.nzo_id.clone(),
            remote_storage: slot.storage.clone(),
            mount_root: self.mount.display().to_string(),
            workspace_path: local
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            mount_healthy,
        })
    }

    /// Drop history records after local cleanup is durable. Completed
    /// output was removed locally and must use `del_files=false`; only a
    /// failed job's incomplete bytes go with the record.
    pub async fn discard_client_artifacts(
        &self,
        handle: &TaskHandle,
    ) -> Result<bool, SabnzbdError> {
        let slot = self.find_history_slot(handle).await?;
        let Some(slot) = slot else {
            let queue = self.client.queue(self.policy.poll_timeout).await?;
            let still_queued = queue
                .slots
                .iter()
                .any(|item| slot_matches(&item.nzo_id, &item.filename, handle));
            return Ok(!still_queued);
        };
        self.client
            .delete_history(
                &slot.nzo_id,
                slot.status.eq_ignore_ascii_case("failed"),
                false,
                self.policy.poll_timeout,
            )
            .await
    }

    /// Cross-check completions against the mount so a silently-wrong path
    /// is caught proactively. Never raises.
    pub async fn diagnose_downloads_mount(&self) -> MountDiagnosis {
        let client_dir = self.complete_dir().await;
        let slots = self
            .client
            .history(20, None, None, self.policy.poll_timeout)
            .await
            .map(|history| history.slots)
            .unwrap_or_default();
        let completed: Vec<&str> = slots
            .iter()
            .filter(|slot| {
                slot.status.eq_ignore_ascii_case("completed") && !slot.storage.is_empty()
            })
            .map(|slot| slot.storage.as_str())
            .collect();
        diagnose_mount(&self.mount, client_dir, &completed, "sabnzbd").await
    }

    async fn find_history_slot(
        &self,
        handle: &TaskHandle,
    ) -> Result<Option<HistorySlot>, SabnzbdError> {
        // Query by nzo_id alone when we have it: also passing
        // search=job_name risks a logical AND that drops the row when SAB renamed
        // the job (category sorting, `.1` dedup), making a completed job
        // read as never-completed and falsely blocklisting a good release.
        // job_name search is only the pre-enqueue crash-recovery fallback.
        let nzo_ids = non_empty(handle.nzo_id.clone());
        let search = if nzo_ids.is_some() {
            None
        } else {
            non_empty(handle.job_name.clone())
        };
        let history = self
            .client
            .history(
                HISTORY_LIMIT,
                search.as_deref(),
                nzo_ids.as_deref(),
                self.policy.poll_timeout,
            )
            .await?;
        let mut matches = history
            .slots
            .into_iter()
            .filter(|slot| slot_matches(&slot.nzo_id, &slot.name, handle));
        let first = matches.next();
        if matches.next().is_some() {
            return Err(SabnzbdError::AmbiguousIdentity);
        }
        Ok(first)
    }

    async fn resolve_nzo_id(&self, handle: &TaskHandle) -> Result<String, SabnzbdError> {
        if !handle.nzo_id.is_empty() {
            return Ok(handle.nzo_id.clone());
        }
        if let Some(slot) = self.find_history_slot(handle).await? {
            return Ok(slot.nzo_id);
        }
        let queue = self.client.queue(self.policy.poll_timeout).await?;
        Ok(unique_queue_slot(&queue.slots, handle)?
            .map(|slot| slot.nzo_id.clone())
            .unwrap_or_default())
    }

    /// Whether the downloads mount itself is usable. False only when the
    /// mount root is missing or unreadable (a real environment fault). A
    /// healthy mount whose per-job folder is merely empty is a release
    /// problem, not a mount fault.
    async fn downloads_mount_healthy(&self) -> bool {
        mount_healthy(&self.mount).await
    }

    /// Cached `complete_dir`, but only non-empty values: a transient
    /// failure must not poison the cache and force the basename-only
    /// remap forever.
    async fn complete_dir(&self) -> String {
        if let Some(cached) = self.complete_dir_cache.lock().await.clone() {
            return cached;
        }
        let value = self
            .client
            .get_config(self.policy.poll_timeout)
            .await
            .map(|config| config.misc.complete_dir)
            .unwrap_or_default();
        if !value.is_empty() {
            *self.complete_dir_cache.lock().await = Some(value.clone());
        }
        value
    }

    /// Cleanup-evidence mapping only when SAB's complete root is known
    /// exactly. The complete folder itself is never one job's storage, so an
    /// empty remainder maps to nothing. A job outside the complete folder is
    /// mapped from the absolute folder of the category SABnzbd filed it under.
    async fn exact_local_storage(
        &self,
        storage: &str,
        category: &str,
    ) -> Result<Option<PathBuf>, SabnzbdError> {
        if let Some(cached) = self.complete_dir_cache.lock().await.clone()
            && let Some(local) = resolve_exact_local_storage(&self.mount, &cached, storage).await
        {
            return Ok(Some(local));
        }
        let config = self.client.get_config(self.policy.poll_timeout).await?;
        if !config.misc.complete_dir.is_empty() {
            *self.complete_dir_cache.lock().await = Some(config.misc.complete_dir.clone());
        }
        if let Some(local) =
            resolve_exact_local_storage(&self.mount, &config.misc.complete_dir, storage).await
        {
            return Ok(Some(local));
        }
        if let Some(dir) = category_dir(&config.categories, category)
            && let Some(local) = resolve_exact_local_storage(&self.mount, dir, storage).await
        {
            return Ok(Some(local));
        }
        tracing::warn!(
            storage,
            complete_dir = %config.misc.complete_dir,
            category,
            mount = %self.mount.display(),
            "SABnzbd storage path did not match complete_dir or category folder"
        );
        Ok(None)
    }
}

fn slot_matches(slot_id: &str, slot_name: &str, handle: &TaskHandle) -> bool {
    if !handle.nzo_id.is_empty() {
        return slot_id == handle.nzo_id;
    }
    !handle.job_name.is_empty() && slot_name == handle.job_name
}

fn unique_queue_slot<'a>(
    slots: &'a [QueueSlot],
    handle: &TaskHandle,
) -> Result<Option<&'a QueueSlot>, SabnzbdError> {
    let mut matches = slots.iter().filter(|slot| {
        !slot.status.eq_ignore_ascii_case("deleted")
            && slot_matches(&slot.nzo_id, &slot.filename, handle)
    });
    let first = matches.next();
    if matches.next().is_some() {
        return Err(SabnzbdError::AmbiguousIdentity);
    }
    Ok(first)
}

/// Queue mapping: only true `Downloading` is active;
/// post-download phases hold the bar at 100% with `processing` (SABnzbd
/// zeroes the queue percentage during unpack, so surfacing it would show
/// a 0% regression).
fn queue_status(slot: &QueueSlot) -> TaskStatus {
    let state = slot.status.to_ascii_lowercase();
    let mb = to_float(&slot.mb);
    let mbleft = to_float(&slot.mbleft);
    let bytes_total = (mb * 1024.0 * 1024.0) as u64;
    let mut bytes_downloaded = ((mb - mbleft).max(0.0) * 1024.0 * 1024.0) as u64;
    let active = state == "downloading";
    let mut percent = to_int(&slot.percentage) as f64;
    let status = if QUEUE_NOT_ACTIVE.contains(&state.as_str()) {
        "queued"
    } else if active {
        "downloading"
    } else {
        percent = 100.0;
        bytes_downloaded = bytes_total;
        "processing"
    };
    TaskStatus {
        status: status.to_owned(),
        files_total: 1,
        bytes_total,
        bytes_downloaded,
        progress_percent: percent,
        has_active_transfer: active,
        matched_transfers: 1,
        ..TaskStatus::default()
    }
}

/// History mapping: `Deleted` is a terminal failure
/// so the orchestrator fails over instead of polling to the deadline; the
/// fail message surfaces verbatim (disk-full classification lives in the
/// orchestrator, not here).
fn history_status(slot: &HistorySlot) -> TaskStatus {
    let state = slot.status.to_ascii_lowercase();
    if state == "deleted" {
        return TaskStatus {
            status: "failed".to_owned(),
            error: Some("job removed from SABnzbd".to_owned()),
            matched_transfers: 1,
            ..TaskStatus::default()
        };
    }
    if state == "completed" {
        return TaskStatus {
            status: "completed".to_owned(),
            files_total: 1,
            files_completed: 1,
            bytes_total: slot.bytes,
            bytes_downloaded: slot.bytes,
            progress_percent: 100.0,
            matched_transfers: 1,
            ..TaskStatus::default()
        };
    }
    if state == "failed" {
        return TaskStatus {
            status: "failed".to_owned(),
            // Not verified: whether SABnzbd quotes the URL of a failed
            // addurl here. No recorded history has such a job (the mock
            // is shaped on 5.0.4) and checking needs a live failed add,
            // so the text is scrubbed either way.
            error: Some(if slot.fail_message.is_empty() {
                "download failed".to_owned()
            } else {
                redact_query_secrets(&slot.fail_message)
            }),
            bytes_total: slot.bytes,
            matched_transfers: 1,
            ..TaskStatus::default()
        };
    }
    TaskStatus {
        status: "processing".to_owned(),
        files_total: 1,
        bytes_total: slot.bytes,
        bytes_downloaded: slot.bytes,
        progress_percent: 100.0,
        matched_transfers: 1,
        ..TaskStatus::default()
    }
}

fn to_float(value: &str) -> f64 {
    value.trim().parse::<f64>().unwrap_or(0.0)
}

fn to_int(value: &str) -> i64 {
    value.trim().parse::<f64>().unwrap_or(0.0) as i64
}
