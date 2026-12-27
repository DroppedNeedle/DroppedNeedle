//! `SlskdRepository`: search and acquisition over one slskd instance.
//!
//! Owns the search and enqueue
//! semaphores (both 1; slskd permits only one concurrent search and one
//! concurrent enqueue) and translates slskd JSON shapes to/from the
//! protocol types. slskd has no batch id: a task is correlated to its
//! transfers by `TaskHandle(source="soulseek", username, filenames)`.

mod transfers;

pub(crate) use transfers::exact_transfer_path;
use transfers::transfer_recency_ms;
pub use transfers::{
    accepted_filenames, aggregate_status, extension_from_filename, latest_transfer_per_file,
    match_transfers, parse_search_responses, state_flags,
};
pub(super) use transfers::{is_completed_succeeded, transfer_recency};

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_library::tags::format_for_extension;
use tokio::sync::Semaphore;

use super::client::{SearchLimits, SlskdClient};
pub use super::diagnosis::MountDiagnosis;
use super::http::SlskdHttp;
use super::models::SlskdServerState;
use super::policy::DownloadPolicy;
use super::query::{LadderStage, album_query_rungs, track_query_ladder};
use crate::client_error::{ClientError, Service};
use crate::landing::DownloadsFolder;

/// What the artist-only rungs ask for: enough to find one folder. At
/// slskd's own limits of 250 responses and 25,000 files (slskd 0.26.2,
/// Soulseek.NET 10.0.2), a short or common name brought back enough to run
/// slskd out of memory (#735).
const ARTIST_ONLY_LIMITS: SearchLimits = SearchLimits {
    responses: 30,
    files: 2_000,
};

/// What slskd's status says while it is not logged in to Soulseek.
const NOT_LOGGED_IN: &str = "slskd is running but not logged in to the Soulseek network";

/// How long one slskd query rung's complete, non-empty results stay reusable in memory.
const SEARCH_CACHE_TTL_MS: i64 = 5 * 60 * 1_000;
/// Cap on cached slskd query rungs before opportunistic eviction.
const SEARCH_CACHE_CAP: usize = 128;
/// Cap on deferred search IDs waiting for cleanup after cancellation or transport failure.
const PENDING_DELETES_CAP: usize = 64;
/// How long a peer that failed, stalled, went offline, or gave way is demoted in ranking.
const PEER_COOLDOWN_MS: i64 = 30 * 60 * 1_000;

type SearchCacheKey = (String, Option<SearchLimits>);
type SearchCacheEntry = (i64, Vec<SearchResult>);

/// Synchronous RAII guard that queues an undeleted slskd search id for
/// best-effort deletion on the next search whenever `run_search` returns early
/// or is cancelled mid-flight.
struct DeleteGuard<'a> {
    id: Option<String>,
    pending: &'a Mutex<VecDeque<String>>,
    requeue_front: bool,
}

impl<'a> DeleteGuard<'a> {
    fn new(id: String, pending: &'a Mutex<VecDeque<String>>) -> Self {
        Self {
            id: Some(id),
            pending,
            requeue_front: false,
        }
    }

    fn requeue_front(id: String, pending: &'a Mutex<VecDeque<String>>) -> Self {
        Self {
            id: Some(id),
            pending,
            requeue_front: true,
        }
    }

    fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for DeleteGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let mut queue = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !queue.iter().any(|existing| existing == &id) {
                if self.requeue_front {
                    if queue.len() < PENDING_DELETES_CAP {
                        queue.push_front(id);
                    }
                } else {
                    while queue.len() >= PENDING_DELETES_CAP {
                        queue.pop_front();
                    }
                    queue.push_back(id);
                }
            }
        }
    }
}

/// Whether the `server` block of slskd's application status says it is
/// logged in; none when the block is missing or doesn't say.
fn logged_in(info: &serde_json::Map<String, serde_json::Value>) -> Option<bool> {
    info.get("server")
        .and_then(|server| serde_json::from_value::<SlskdServerState>(server.clone()).ok())
        .and_then(|server| server.logged_in())
}

/// Correlation key for one enqueue: slskd returns no batch GUID, so the
/// `(username, filenames)` pair is the task identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskHandle {
    pub source: String,
    pub username: String,
    pub filenames: Vec<String>,
    pub sizes: Vec<i64>,
    pub enqueued_at_ms: Option<i64>,
}

impl TaskHandle {
    #[must_use]
    pub fn new(username: &str, filenames: Vec<String>) -> Self {
        Self {
            source: crate::downloads::source_tag::SourceTag::Soulseek.to_string(),
            username: username.to_owned(),
            filenames,
            sizes: Vec::new(),
            enqueued_at_ms: None,
        }
    }

    #[must_use]
    pub fn with_sizes(mut self, sizes: Vec<i64>) -> Self {
        self.sizes = sizes;
        self
    }

    #[must_use]
    pub fn with_enqueued_at_ms(mut self, enqueued_at_ms: Option<i64>) -> Self {
        self.enqueued_at_ms = enqueued_at_ms;
        self
    }
}

/// One file to enqueue: which peer holds it and its advertised size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueFile {
    pub username: String,
    pub filename: String,
    pub size: i64,
}

/// One per-file search hit, translated from slskd's shapes.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchResult {
    pub username: String,
    pub filename: String,
    pub parent_directory: String,
    pub size: i64,
    /// Lowercase extension parsed from the filename.
    pub extension: String,
    /// `None` for lossless (bitRate absent on the wire, never coerced).
    pub bitrate: Option<i32>,
    pub bit_depth: Option<i32>,
    pub sample_rate: Option<i32>,
    pub duration: Option<f64>,
    pub has_free_slot: bool,
    pub upload_speed: i64,
    pub queue_length: i64,
}

/// Maximum clock skew tolerated when matching a succeeded transfer's
/// `endedAt` timestamp against the attempt's local enqueue time.
const ENDED_AT_ENQUEUE_SKEW_MS: i64 = 5_000;

/// Attribution of a succeeded transfer's `endedAt` timestamp for one exact
/// transfer path key in a task status snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndingState {
    /// Exactly one in-window succeeded transfer record exists for this file,
    /// carrying a positive `endedAt` timestamp (epoch ms).
    Unique(i64),
    /// Multiple distinct in-window succeeded records exist, or only stale
    /// pre-enqueue succeeded records exist: discard must fail closed.
    AmbiguousOrStale,
}

/// Aggregate per-file status for one task.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskStatus {
    /// `completed` | `partial` | `failed` | `downloading` | `queued`.
    pub status: String,
    /// Audio files in the batch. Sidecars still count towards bytes and batch status.
    pub files_total: usize,
    pub files_completed: usize,
    pub files_failed: usize,
    pub bytes_total: i64,
    pub bytes_downloaded: i64,
    pub progress_percent: f64,
    pub succeeded_filenames: Vec<String>,
    /// Per-file `endedAt` attribution computed from raw matched transfers
    /// before `latest_transfer_per_file` collapses multi-record collisions.
    pub succeeded_endings: HashMap<String, EndingState>,
    pub has_active_transfer: bool,
    pub matched_transfers: usize,
    pub audio_matched: usize,
    pub queue_position_start: Option<i64>,
    pub queue_position_end: Option<i64>,
}

/// Health outcome. Auth failures carry the uniform message (never the
/// URL/host/key/headers); the slskd body (usually empty) is appended only
/// as a stripped single-line snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatus {
    pub ok: bool,
    pub version: Option<String>,
    pub message: String,
}

/// Search and acquisition over one slskd instance.
pub struct SlskdRepository<T: SlskdHttp> {
    client: SlskdClient<T>,
    // The key itself lives only in the HTTP layer; the repository keeps
    // just the configured bit for `is_configured`.
    configured: bool,
    downloads: DownloadsFolder,
    incomplete_mount: Option<PathBuf>,
    search_permits: Arc<Semaphore>,
    enqueue_permits: Arc<Semaphore>,
    policy: DownloadPolicy,
    clock: Arc<dyn Clock>,
    search_cache: Mutex<HashMap<SearchCacheKey, SearchCacheEntry>>,
    pending_deletes: Mutex<VecDeque<String>>,
    peer_cooldowns: Mutex<HashMap<String, i64>>,
}

impl<T: SlskdHttp> SlskdRepository<T> {
    #[must_use]
    pub fn new(
        client: SlskdClient<T>,
        url: &str,
        api_key: &str,
        downloads: impl Into<DownloadsFolder>,
        policy: DownloadPolicy,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            client,
            configured: !url.is_empty() && !api_key.is_empty(),
            downloads: downloads.into(),
            incomplete_mount: None,
            // slskd permits only one concurrent search and one concurrent
            // enqueue.
            search_permits: Arc::new(Semaphore::new(1)),
            enqueue_permits: Arc::new(Semaphore::new(1)),
            policy,
            clock,
            search_cache: Mutex::new(HashMap::new()),
            pending_deletes: Mutex::new(VecDeque::new()),
            peer_cooldowns: Mutex::new(HashMap::new()),
        }
    }

    /// Optional second mount for slskd's incomplete dir (issue #292). `None`
    /// disables the partial fallback entirely; never consulted by
    /// `get_file_path`, only by `locate_partial`.
    #[must_use]
    pub fn with_incomplete_mount(mut self, mount: PathBuf) -> Self {
        self.incomplete_mount = Some(mount);
        self
    }

    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.configured
    }

    /// DroppedNeedle's mount of slskd's finished downloads, with the
    /// downloads subfolder from settings.
    #[must_use]
    pub fn downloads_folder(&self) -> &DownloadsFolder {
        &self.downloads
    }

    #[must_use]
    pub fn policy(&self) -> &DownloadPolicy {
        &self.policy
    }

    pub(super) fn client(&self) -> &SlskdClient<T> {
        &self.client
    }

    pub(super) fn downloads(&self) -> &DownloadsFolder {
        &self.downloads
    }

    pub(super) fn incomplete_mount(&self) -> Option<&PathBuf> {
        self.incomplete_mount.as_ref()
    }

    /// Demote `username` in folder ranking for `PEER_COOLDOWN_MS`.
    pub fn record_peer_cooldown(&self, username: &str) {
        if username.is_empty() {
            return;
        }
        let now_ms = self.clock.now_ms();
        let expires_at_ms = now_ms.saturating_add(PEER_COOLDOWN_MS);
        let mut map = self
            .peer_cooldowns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if map.len() >= 256 {
            map.retain(|_, until| *until > now_ms);
        }
        map.insert(username.to_lowercase(), expires_at_ms);
    }

    /// Whether `username` is currently within its cooldown window.
    #[must_use]
    pub fn peer_in_cooldown(&self, username: &str) -> bool {
        if username.is_empty() {
            return false;
        }
        let now_ms = self.clock.now_ms();
        let map = self
            .peer_cooldowns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.get(&username.to_lowercase())
            .is_some_and(|&until| until > now_ms)
    }

    /// Snapshot of lowercased peer usernames currently in cooldown.
    #[must_use]
    pub fn active_cooldown_peers(&self) -> HashSet<String> {
        let now_ms = self.clock.now_ms();
        let mut map = self
            .peer_cooldowns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.retain(|_, until| *until > now_ms);
        map.keys().cloned().collect()
    }

    pub async fn health_check(&self) -> ServiceStatus {
        match self.client.health_check().await {
            Err(ClientError::Auth { status, detail, .. }) => {
                // Wrong key and key-CIDR deny are both 401 server-side: one
                // uniform message, never the URL/host/key/headers.
                let code = status.unwrap_or(401);
                let mut message = format!(
                    "Authentication rejected ({code}): check the API key and slskd's CIDR allowlist"
                );
                if !detail.is_empty() {
                    message.push_str(": ");
                    message.push_str(&detail);
                }
                ServiceStatus {
                    ok: false,
                    version: None,
                    message,
                }
            }
            Err(ClientError::Redirected { status, .. }) => ServiceStatus {
                ok: false,
                version: None,
                message: format!(
                    "slskd answered with a redirect ({status}), which is not followed: set the URL to the address slskd answers on"
                ),
            },
            Err(err) => {
                // Plain summary on the surface; technical detail in the log.
                tracing::warn!(%err, "slskd health check failed");
                ServiceStatus {
                    ok: false,
                    version: None,
                    message: "slskd unreachable".to_owned(),
                }
            }
            Ok(info) => {
                let version = info
                    .get("version")
                    .and_then(|block| block.as_object())
                    .and_then(|block| {
                        block
                            .get("current")
                            .or_else(|| block.get("currentVersion"))
                            .and_then(|value| value.as_str())
                            .map(str::to_owned)
                    });
                if logged_in(&info) == Some(false) {
                    return ServiceStatus {
                        ok: false,
                        version,
                        message: NOT_LOGGED_IN.to_owned(),
                    };
                }
                let message = version
                    .as_ref()
                    .map_or_else(|| "slskd".to_owned(), |v| format!("slskd {v}"));
                ServiceStatus {
                    ok: true,
                    version,
                    message,
                }
            }
        }
    }

    /// Album acquisition search: escalating query breadth, accumulating
    /// deduplicated hits across rungs until `stop` reports a satisfactory
    /// result. Gates `ArtistOnly` rungs before running them so broad searches
    /// do not execute when specific rungs already produced a viable folder.
    pub async fn search_album_until<F>(
        &self,
        artist_name: &str,
        album_title: &str,
        year: Option<i32>,
        mut stop: F,
    ) -> Result<Vec<SearchResult>, ClientError>
    where
        F: FnMut(&[SearchResult], LadderStage) -> bool,
    {
        let mut accumulated: Vec<SearchResult> = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for rung in album_query_rungs(artist_name, album_title, year) {
            if rung.stage == LadderStage::ArtistOnly
                && !accumulated.is_empty()
                && stop(&accumulated, LadderStage::ArtistOnly)
            {
                break;
            }
            let limits = rung.bounded.then_some(ARTIST_ONLY_LIMITS);
            let results = self.run_search(&rung.query, limits).await?;
            for hit in results {
                if seen.insert((hit.username.clone(), hit.filename.clone())) {
                    accumulated.push(hit);
                }
            }
            if !accumulated.is_empty() && stop(&accumulated, rung.stage) {
                return Ok(accumulated);
            }
        }
        if accumulated.is_empty() {
            self.nothing_found().await
        } else {
            Ok(accumulated)
        }
    }

    /// Album acquisition search: escalating query breadth.
    /// Returns the first rung with results.
    pub async fn search_album(
        &self,
        artist_name: &str,
        album_title: &str,
        year: Option<i32>,
    ) -> Result<Vec<SearchResult>, ClientError> {
        self.search_album_until(artist_name, album_title, year, |hits, _| !hits.is_empty())
            .await
    }

    /// Track acquisition search: escalating query breadth, accumulating
    /// deduplicated hits until `stop` reports a satisfactory result.
    pub async fn search_track_until<F>(
        &self,
        artist_name: &str,
        track_title: &str,
        album_title: Option<&str>,
        mut stop: F,
    ) -> Result<Vec<SearchResult>, ClientError>
    where
        F: FnMut(&[SearchResult]) -> bool,
    {
        let mut accumulated: Vec<SearchResult> = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for query in track_query_ladder(artist_name, track_title, album_title) {
            let results = self.run_search(&query, None).await?;
            for hit in results {
                if seen.insert((hit.username.clone(), hit.filename.clone())) {
                    accumulated.push(hit);
                }
            }
            if !accumulated.is_empty() && stop(&accumulated) {
                return Ok(accumulated);
            }
        }
        if accumulated.is_empty() {
            self.nothing_found().await
        } else {
            Ok(accumulated)
        }
    }

    /// Track acquisition search: like [`Self::search_album`] but every rung
    /// keeps the track title so the track matcher can pick the right
    /// recording.
    pub async fn search_track(
        &self,
        artist_name: &str,
        track_title: &str,
        album_title: Option<&str>,
    ) -> Result<Vec<SearchResult>, ClientError> {
        self.search_track_until(artist_name, track_title, album_title, |hits| {
            !hits.is_empty()
        })
        .await
    }

    /// No search found anything. A slskd logged out of the Soulseek
    /// network finds nothing for every search, which says nothing about
    /// the music, so that answers as slskd being away: the task waits
    /// rather than failing.
    async fn nothing_found(&self) -> Result<Vec<SearchResult>, ClientError> {
        match self.client.health_check().await {
            Ok(info) if logged_in(&info) == Some(false) => Err(ClientError::Unavailable {
                service: Service::Slskd,
                detail: NOT_LOGGED_IN.to_owned(),
            }),
            Ok(_) => Ok(Vec::new()),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "slskd login check failed after empty search; treating search as empty"
                );
                Ok(Vec::new())
            }
        }
    }

    /// Enqueue files from one peer. The correlation key is
    /// (username, filenames) since slskd returns no batch GUID.
    /// Serialized via the enqueue semaphore; the client retries the 429
    /// "only one concurrent operation" with backoff.
    pub async fn enqueue(&self, files: &[EnqueueFile]) -> Result<TaskHandle, ClientError> {
        let first = files.first().ok_or_else(|| ClientError::BadRequest {
            service: Service::Slskd,
            detail: "enqueue requires at least one file".to_owned(),
        })?;
        let username = first.username.clone();
        // slskd refuses a request that names a file twice with a 500 ("Two or
        // more files in request are duplicated", slskd 0.25.1 in issue #677).
        // 0.25.1 and 0.26.2 compare name and size, its main branch the name
        // alone, and a transfer is keyed by peer and name, so each name goes
        // once.
        let mut seen = HashSet::new();
        let files: Vec<&EnqueueFile> = files
            .iter()
            .filter(|file| seen.insert(file.filename.as_str()))
            .collect();
        let requested: Vec<String> = files.iter().map(|file| file.filename.clone()).collect();
        let payload: Vec<(String, i64)> = files
            .iter()
            .map(|file| (file.filename.clone(), file.size))
            .collect();
        let _permit = self
            .enqueue_permits
            .acquire()
            .await
            .map_err(|err| ClientError::transport(Service::Slskd, err.to_string()))?;
        let result = self.client.enqueue(&username, &payload).await?;
        if !result.failed.is_empty() {
            tracing::warn!(
                rejected = result.failed.len(),
                total = files.len(),
                peer = %username,
                "slskd rejected some enqueued files"
            );
        }
        // The correlation key must reflect what slskd accepted, not the
        // input set, or get_status/cancel poll forever on transfers never
        // created for rejected files.
        Ok(TaskHandle::new(
            &username,
            accepted_filenames(&result, &requested),
        ))
    }

    /// Aggregate per-file status for one task.
    ///
    /// When `enqueued_at_ms` is present and some or all expected transfers are
    /// missing from live downloads (e.g. slskd auto-removed completed records),
    /// falls back to `?includeRemoved=true` and merges only removed records
    /// whose recency timestamp falls within `[enqueued_at_ms - 60_000, ..]`.
    /// Live transfers are never dropped by that window (tolerating container
    /// clock skew).
    pub async fn get_status(&self, handle: &TaskHandle) -> Result<TaskStatus, ClientError> {
        let live_transfers = self.client.get_downloads(&handle.username).await?;
        let matched_live = match_transfers(handle, &live_transfers);
        let is_audio =
            |filename: &str| format_for_extension(&extension_from_filename(filename)).is_some();
        let audio_files = handle
            .filenames
            .iter()
            .filter(|name| is_audio(name))
            .count();
        let expected_audio = if audio_files > 0 {
            audio_files
        } else {
            handle.filenames.len()
        };
        let matched_audio = {
            let latest = latest_transfer_per_file(&matched_live);
            if audio_files > 0 {
                latest
                    .iter()
                    .filter(|transfer| is_audio(&transfer.filename))
                    .count()
            } else {
                latest.len()
            }
        };
        if let Some(ts_ms) = handle.enqueued_at_ms
            && !handle.filenames.is_empty()
            && (matched_live.is_empty() || matched_audio < expected_audio)
        {
            match self
                .client
                .get_downloads_including_removed(&handle.username)
                .await
            {
                Ok(all_transfers) => {
                    let live_ids: HashSet<String> = live_transfers
                        .iter()
                        .map(|transfer| transfer.id.clone())
                        .collect();
                    let cutoff_ms = ts_ms.saturating_sub(60_000);
                    let matched_all = match_transfers(handle, &all_transfers);
                    let mut merged = live_transfers;
                    for transfer in matched_all {
                        if live_ids.contains(&transfer.id) {
                            continue;
                        }
                        if transfer_recency_ms(transfer).is_some_and(|ms| ms >= cutoff_ms) {
                            merged.push(transfer.clone());
                        } else {
                            tracing::debug!(
                                peer = %handle.username,
                                transfer_id = %transfer.id,
                                "ignoring removed slskd transfer outside attempt window"
                            );
                        }
                    }
                    let matched = match_transfers(handle, &merged);
                    return Ok(aggregate_status(handle, &matched));
                }
                Err(error @ (ClientError::BadRequest { .. } | ClientError::NotFound { .. })) => {
                    tracing::debug!(
                        peer = %handle.username,
                        %error,
                        "slskd includeRemoved fallback unavailable; using live transfers only"
                    );
                }
                Err(error) => return Err(error),
            }
        }
        Ok(aggregate_status(handle, &matched_live))
    }

    /// Remove the transfer records for one task.
    pub async fn abort(&self, handle: &TaskHandle) -> Result<bool, ClientError> {
        self.remove_transfer_records(handle).await
    }

    /// Cancel and remove only non-succeeded transfer records for one task,
    /// stopping active transfers while keeping completed records intact until
    /// local file cleanup finishes.
    pub async fn abort_active(&self, handle: &TaskHandle) -> Result<bool, ClientError> {
        let transfers = self.client.get_downloads(&handle.username).await?;
        let matched = match_transfers(handle, &transfers);
        let mut ok = true;
        let mut first_error: Option<ClientError> = None;
        for transfer in &matched {
            if is_completed_succeeded(transfer) {
                continue;
            }
            match self
                .client
                .cancel_transfer(&handle.username, &transfer.id)
                .await
            {
                Ok(removed) => ok = removed && ok,
                Err(error) => {
                    tracing::warn!(
                        peer = %handle.username,
                        transfer_id = %transfer.id,
                        %error,
                        "slskd transfer delete failed; continuing"
                    );
                    ok = false;
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(ok)
    }

    pub async fn discard_client_artifacts(&self, handle: &TaskHandle) -> Result<bool, ClientError> {
        self.remove_transfer_records(handle).await
    }

    async fn remove_transfer_records(&self, handle: &TaskHandle) -> Result<bool, ClientError> {
        let transfers = self.client.get_downloads(&handle.username).await?;
        let matched = match_transfers(handle, &transfers);
        let mut ok = true;
        let mut first_error: Option<ClientError> = None;
        for transfer in &matched {
            match self
                .client
                .cancel_transfer(&handle.username, &transfer.id)
                .await
            {
                Ok(removed) => ok = removed && ok,
                Err(error) => {
                    tracing::warn!(
                        peer = %handle.username,
                        transfer_id = %transfer.id,
                        %error,
                        "slskd transfer delete failed; continuing"
                    );
                    ok = false;
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(ok)
    }

    /// slskd's own `directories.downloads` (its in-container path),
    /// best-effort, shown to the user so they can match it to the mount.
    pub(super) async fn configured_downloads_dir(&self) -> Option<String> {
        match self.client.get_options().await {
            Ok(options) if !options.directories.downloads.is_empty() => {
                Some(options.directories.downloads)
            }
            _ => None,
        }
    }

    /// Resolve a finished transfer to its on-disk path, off the async
    /// runtime (the bounded but potentially large walks froze the whole loop
    /// (polling, SSE, every request) whenever the mount was big or
    /// misconfigured).
    pub async fn get_file_path(
        &self,
        handle: &TaskHandle,
        remote_filename: &str,
        size: Option<i64>,
    ) -> Result<Option<PathBuf>, ClientError> {
        self.locate_file_blocking(handle, remote_filename, size, false)
            .await
    }

    /// Resolve a finished transfer to a regular non-symlink on-disk file whose
    /// byte length matches `expected_size` exactly, off the async runtime.
    pub async fn get_file_path_exact(
        &self,
        handle: &TaskHandle,
        remote_filename: &str,
        expected_size: i64,
    ) -> Result<Option<PathBuf>, ClientError> {
        self.locate_file_blocking(handle, remote_filename, Some(expected_size), true)
            .await
    }

    async fn locate_file_blocking(
        &self,
        handle: &TaskHandle,
        remote_filename: &str,
        size: Option<i64>,
        require_exact_size: bool,
    ) -> Result<Option<PathBuf>, ClientError> {
        let locator =
            super::locate::Locator::new(self.downloads.clone(), self.incomplete_mount.clone());
        let username = handle.username.clone();
        let remote = remote_filename.to_owned();
        tokio::task::spawn_blocking(move || {
            if require_exact_size {
                size.and_then(|want| locator.locate_file_exact(&username, &remote, want))
            } else {
                locator.locate_file(&username, &remote, size)
            }
        })
        .await
        .map_err(|err| ClientError::transport(Service::Slskd, err.to_string()))
    }

    /// Basename-keyed partial fallback confined to the incomplete mount.
    /// Never called by `get_file_path`; only the
    /// verifier's retry-signal path consults it, and only for subset
    /// imports.
    pub async fn locate_partial(
        &self,
        handle: &TaskHandle,
        remote_filename: &str,
        size: Option<i64>,
    ) -> Result<Option<PathBuf>, ClientError> {
        let locator =
            super::locate::Locator::new(self.downloads.clone(), self.incomplete_mount.clone());
        let username = handle.username.clone();
        let remote = remote_filename.to_owned();
        tokio::task::spawn_blocking(move || locator.locate_partial(&username, &remote, size))
            .await
            .map_err(|err| ClientError::transport(Service::Slskd, err.to_string()))
    }

    fn cached_search(&self, key: &SearchCacheKey) -> Option<Vec<SearchResult>> {
        let now_ms = self.clock.now_ms();
        let guard = self
            .search_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(key)
            .filter(|(expires_at_ms, _)| *expires_at_ms > now_ms)
            .map(|(_, results)| results.clone())
    }

    fn store_cached_search(&self, key: SearchCacheKey, results: Vec<SearchResult>) {
        let now_ms = self.clock.now_ms();
        let expires_at_ms = now_ms.saturating_add(SEARCH_CACHE_TTL_MS);
        let mut guard = self
            .search_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() >= SEARCH_CACHE_CAP && !guard.contains_key(&key) {
            guard.retain(|_, (until, _)| *until > now_ms);
            if guard.len() >= SEARCH_CACHE_CAP
                && let Some(evict_key) = guard
                    .iter()
                    .min_by_key(|(_, (until, _))| *until)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&evict_key);
            }
        }
        guard.insert(key, (expires_at_ms, results));
    }

    async fn drain_pending_deletes(&self) {
        let initial_len = {
            let queue = self
                .pending_deletes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.len()
        };
        for _ in 0..initial_len {
            let next_id = {
                let mut queue = self
                    .pending_deletes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.pop_front()
            };
            let Some(stale_id) = next_id else {
                break;
            };
            let mut guard = DeleteGuard::requeue_front(stale_id.clone(), &self.pending_deletes);
            match self.client.delete_search(&stale_id).await {
                Ok(()) => guard.disarm(),
                Err(error @ ClientError::Unavailable { .. }) => {
                    tracing::warn!(
                        search_id = %stale_id,
                        %error,
                        "deferred slskd search delete hit unavailable client; keeping remaining ids"
                    );
                    break;
                }
                Err(error) => {
                    guard.disarm();
                    tracing::warn!(
                        search_id = %stale_id,
                        %error,
                        "deferred slskd search delete failed"
                    );
                }
            }
        }
    }

    /// Run one query rung: check the short-TTL memory cache first (without
    /// waiting on the search semaphore), drain any deferred deletes, then
    /// start the search and poll past the search window by the completion
    /// grace. Always deletes the search on slskd once read (or defers deletion
    /// via `DeleteGuard` on cancellation, transport error, or failed delete)
    /// so searches do not accumulate in slskd's search database (#735).
    /// Complete, non-empty results are cached until `SEARCH_CACHE_TTL_MS`;
    /// errors, empty responses, and incomplete timed-out salvages are never
    /// cached.
    async fn run_search(
        &self,
        query: &str,
        limits: Option<SearchLimits>,
    ) -> Result<Vec<SearchResult>, ClientError> {
        let key = (query.to_owned(), limits);
        if let Some(cached) = self.cached_search(&key) {
            return Ok(cached);
        }
        let _permit = self
            .search_permits
            .acquire()
            .await
            .map_err(|err| ClientError::transport(Service::Slskd, err.to_string()))?;
        if let Some(cached) = self.cached_search(&key) {
            return Ok(cached);
        }
        self.drain_pending_deletes().await;
        let timeout = self.policy.search_timeout;
        let search = self.client.start_search(query, timeout, limits).await?;
        let mut guard = DeleteGuard::new(search.id.clone(), &self.pending_deletes);
        let outcome = self.read_search(&search.id, timeout).await;
        match outcome {
            Err(err @ ClientError::Unavailable { .. }) => {
                // Skip inline delete while slskd is unreachable; `guard` queues
                // the search id for cleanup on the next search.
                Err(err)
            }
            Err(err) => {
                match self.client.delete_search(&search.id).await {
                    Ok(()) => guard.disarm(),
                    Err(error) => {
                        tracing::warn!(search_id = %search.id, %error, "slskd search not deleted");
                    }
                }
                Err(err)
            }
            Ok((results, complete)) => {
                match self.client.delete_search(&search.id).await {
                    Ok(()) => guard.disarm(),
                    Err(error) => {
                        tracing::warn!(search_id = %search.id, %error, "slskd search not deleted");
                    }
                }
                if complete && !results.is_empty() {
                    self.store_cached_search(key, results.clone());
                }
                Ok(results)
            }
        }
    }

    /// Poll one started search until it completes and read its responses,
    /// returning `(results, true)` on completion or salvaging partial
    /// responses as `(results, false)` when its window and grace pass first:
    /// slskd restarts a search's timeout on every answer, so a slow trickle
    /// can outlast it.
    async fn read_search(
        &self,
        search_id: &str,
        timeout: std::time::Duration,
    ) -> Result<(Vec<SearchResult>, bool), ClientError> {
        let deadline = tokio::time::Instant::now() + timeout + self.policy.completion_grace;
        let mut flush_deadline: Option<tokio::time::Instant> = None;
        let mut zero_interval_polls: u8 = 0;
        loop {
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!(
                    %search_id,
                    waited_secs = (timeout + self.policy.completion_grace).as_secs(),
                    "slskd search did not complete in time; salvaging partial responses"
                );
                return match self.client.get_search_responses(search_id).await {
                    Ok(responses) => Ok((parse_search_responses(&responses), false)),
                    Err(error) => {
                        tracing::warn!(
                            %search_id,
                            %error,
                            "failed to read partial responses for timed-out slskd search"
                        );
                        Ok((Vec::new(), false))
                    }
                };
            }
            let state = self.client.get_search_state(search_id).await?;
            if state.is_complete {
                let responses = self.client.get_search_responses(search_id).await?;
                if state.response_count > 0 && responses.is_empty() {
                    let now = tokio::time::Instant::now();
                    let grace_end = *flush_deadline
                        .get_or_insert_with(|| deadline.min(now + self.policy.completion_grace));
                    if now < grace_end {
                        let wait = self
                            .policy
                            .poll_interval
                            .min(grace_end.saturating_duration_since(now));
                        if wait.is_zero() {
                            zero_interval_polls = zero_interval_polls.saturating_add(1);
                            if zero_interval_polls > 8 {
                                return Ok((Vec::new(), true));
                            }
                        }
                        tracing::debug!(
                            %search_id,
                            response_count = state.response_count,
                            remaining_ms = grace_end.saturating_duration_since(now).as_millis() as u64,
                            "slskd search complete with pending responses; re-polling inside grace window"
                        );
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                }
                return Ok((parse_search_responses(&responses), true));
            }
            tokio::time::sleep(self.policy.poll_interval).await;
        }
    }
}
