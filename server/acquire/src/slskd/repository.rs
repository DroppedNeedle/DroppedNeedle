//! `SlskdRepository`: search and acquisition over one slskd instance.
//!
//! Owns the search and enqueue
//! semaphores (both 1; slskd permits only one concurrent search and one
//! concurrent enqueue) and translates slskd JSON shapes to/from the
//! protocol types. slskd has no batch id: a task is correlated to its
//! transfers by `TaskHandle(source="soulseek", username, filenames)`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_library::tags::format_for_extension;
use tokio::sync::Semaphore;
use unicode_normalization::UnicodeNormalization;

use super::client::{SearchLimits, SlskdClient};
pub use super::diagnosis::MountDiagnosis;
use super::http::SlskdHttp;
use super::models::{
    SlskdEnqueueResponse, SlskdServerState, SlskdTransfer, SlskdUserSearchResponse,
};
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

/// Translate peer responses to per-file hits.
/// Walks up past disc-pattern directories (`Disc N` / `CD N`)
/// so multi-disc albums group by the album-level folder. A peer can list a
/// file more than once; it is kept once, so the folder holds each file once
/// and an enqueue never names one twice.
pub fn parse_search_responses(responses: &[SlskdUserSearchResponse]) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    for response in responses {
        for file in &response.files {
            if file.is_locked || file.size <= 0 {
                continue;
            }
            if !seen.insert((response.username.as_str(), file.filename.as_str())) {
                continue;
            }
            let parts: Vec<&str> = file.filename.split(['/', '\\']).collect();
            let mut parent = parts.get(parts.len().saturating_sub(2)).unwrap_or(&"");
            if !parent.is_empty() && is_disc_dir(parent) && parts.len() >= 3 {
                parent = &parts[parts.len() - 3];
            }
            out.push(SearchResult {
                username: response.username.clone(),
                filename: file.filename.clone(),
                parent_directory: (*parent).to_owned(),
                size: file.size,
                extension: extension_from_filename(&file.filename),
                bitrate: file.bit_rate,
                bit_depth: file.bit_depth,
                sample_rate: file.sample_rate,
                duration: file.length,
                has_free_slot: response.has_free_upload_slot,
                upload_speed: response.upload_speed.max(0),
                queue_length: response.queue_length,
            });
        }
    }
    out
}

fn is_disc_dir(name: &str) -> bool {
    super::folders::is_whole_disc_dir(name)
}

/// Lowercase extension parsed from the filename (slskd's `extension`
/// field is unreliable).
#[must_use]
pub fn extension_from_filename(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match base.rfind('.') {
        Some(dot) if dot > 0 => base[dot + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// Lowercase comma-joined state flags.
#[must_use]
pub fn state_flags(state: &str) -> HashSet<String> {
    state
        .split(',')
        .map(str::trim)
        .filter(|flag| !flag.is_empty())
        .map(|flag| flag.to_lowercase())
        .collect()
}

pub(super) fn is_completed_succeeded(transfer: &SlskdTransfer) -> bool {
    let flags = state_flags(&transfer.state);
    if flags.contains("succeeded") {
        return transfer.size <= 0 || transfer.bytes_transferred >= transfer.size;
    }
    flags.contains("completed")
        && !flags.contains("errored")
        && !flags.contains("cancelled")
        && !flags.contains("failed")
        && !flags.contains("rejected")
        && !flags.contains("timedout")
        && !flags.contains("aborted")
        && transfer.size > 0
        && transfer.bytes_transferred >= transfer.size
}

/// Filenames slskd actually accepted.
/// Enqueued/Failed entries are untyped: extract filenames when present,
/// else requested-minus-failed, else the full requested set.
#[must_use]
pub fn accepted_filenames(result: &SlskdEnqueueResponse, requested: &[String]) -> Vec<String> {
    fn names(entries: &[serde_json::Value]) -> Vec<String> {
        let mut out = Vec::new();
        for entry in entries {
            if let Some(filename) = entry
                .get("filename")
                .or_else(|| entry.get("Filename"))
                .and_then(|value| value.as_str())
            {
                out.push(filename.to_owned());
            } else if let Some(text) = entry.as_str() {
                out.push(text.to_owned());
            }
        }
        out
    }

    let enqueued = names(&result.enqueued);
    if !enqueued.is_empty() {
        return enqueued;
    }
    let failed: HashSet<String> = names(&result.failed).into_iter().collect();
    if failed.is_empty() {
        return requested.to_vec();
    }
    requested
        .iter()
        .filter(|name| !failed.contains(*name))
        .cloned()
        .collect()
}

/// NFC form used for filename comparisons only.
fn normalised_filename(value: &str) -> String {
    value.nfc().collect()
}

/// Transfer path key with separators normalised, but not Unicode.
pub(crate) fn exact_transfer_path(value: &str) -> String {
    value.replace('\\', "/")
}

/// Canonical comparison key for a path reported by slskd.
fn normalised_path(value: &str) -> String {
    normalised_filename(&exact_transfer_path(value))
}

/// Match transfer records to handle filenames without merging spellings.
/// Each handle filename claims all records with
/// its exact transfer path key; if no exact spelling is present, it may
/// claim the NFC-equivalent records only when those records have one
/// distinct exact spelling. A record is assigned only once when multiple
/// handle filenames overlap.
#[must_use]
pub fn match_transfers<'t>(
    handle: &TaskHandle,
    transfers: &'t [SlskdTransfer],
) -> Vec<&'t SlskdTransfer> {
    let mut exact: HashMap<String, Vec<usize>> = HashMap::new();
    let mut nfc: HashMap<String, HashMap<String, Vec<usize>>> = HashMap::new();
    for (index, transfer) in transfers.iter().enumerate() {
        let exact_key = exact_transfer_path(&transfer.filename);
        exact.entry(exact_key.clone()).or_default().push(index);
        nfc.entry(normalised_path(&transfer.filename))
            .or_default()
            .entry(exact_key)
            .or_default()
            .push(index);
    }

    let mut assigned: HashSet<usize> = HashSet::new();
    for filename in &handle.filenames {
        if let Some(matches) = exact.get(&exact_transfer_path(filename)) {
            assigned.extend(matches.iter().copied());
        }
    }
    for filename in &handle.filenames {
        if exact.contains_key(&exact_transfer_path(filename)) {
            continue;
        }
        if let Some(spellings) = nfc.get(&normalised_path(filename))
            && spellings.len() == 1
            && let Some(indices) = spellings.values().next()
        {
            assigned.extend(indices.iter().copied());
        }
    }

    transfers
        .iter()
        .enumerate()
        .filter(|(index, _)| assigned.contains(index))
        .map(|(_, transfer)| transfer)
        .collect()
}

/// Collapse records to the latest attempt per unique file
/// (issues #131/#253): slskd appends one record per
/// retry attempt, so raw counts double-count retried files and let a stale
/// Succeeded row shadow a newer TimedOut/Errored one (and vice versa).
/// Highest recency key wins; exact ties (including two
/// untimestamped/garbage-stamped records) fall through to list order, where
/// the later record wins. Winners keep their original input order.
#[must_use]
pub fn latest_transfer_per_file<'t>(transfers: &[&'t SlskdTransfer]) -> Vec<&'t SlskdTransfer> {
    let mut best: HashMap<String, ((i64, i64), usize, &SlskdTransfer)> = HashMap::new();
    for (index, transfer) in transfers.iter().enumerate() {
        let key = exact_transfer_path(&transfer.filename);
        let recency = transfer_recency(transfer);
        let replace = best
            .get(&key)
            .is_none_or(|incumbent| recency >= incumbent.0);
        if replace {
            best.insert(key, (recency, index, transfer));
        }
    }
    let mut winners: Vec<(usize, &SlskdTransfer)> = best
        .into_values()
        .map(|(_, index, transfer)| (index, transfer))
        .collect();
    winners.sort_by_key(|(index, _)| *index);
    winners.into_iter().map(|(_, transfer)| transfer).collect()
}

/// Best-effort timestamp in epoch milliseconds across slskd's transfer
/// timestamps (`endedAt`, `startedAt`, `enqueuedAt`, `requestedAt`).
fn transfer_recency_ms(transfer: &SlskdTransfer) -> Option<i64> {
    [
        &transfer.ended_at,
        &transfer.started_at,
        &transfer.enqueued_at,
        &transfer.requested_at,
    ]
    .into_iter()
    .flatten()
    .filter_map(|text| parse_datetime(text))
    .max()
}

/// Best-effort recency key for one transfer record: latest sub-second
/// timestamp across slskd's fields, then `attempts` to break ties. Absent or
/// unparseable timestamps rank as the oldest possible instant; naive
/// timestamps read as UTC. slskd's `id` is a GUID, not monotonic, so it
/// carries no recency signal.
pub(super) fn transfer_recency(transfer: &SlskdTransfer) -> (i64, i64) {
    (
        transfer_recency_ms(transfer).unwrap_or(i64::MIN),
        transfer.attempts.unwrap_or(0),
    )
}

/// Parse the ISO-8601 timestamps slskd emits into epoch milliseconds. Naive
/// timestamps read as UTC. Returns `None` for unparseable values.
fn parse_datetime(text: &str) -> Option<i64> {
    let text = text.trim().replace('T', " ");
    let (date_part, time_part) = text.split_once(' ')?;
    let mut date = date_part.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    // Strip a trailing timezone: `Z` or `+HH:MM` / `+HHMM` / `+HH`.
    let mut time = time_part.trim();
    let mut offset_seconds: i64 = 0;
    if let Some(stripped) = time.strip_suffix(['Z', 'z']) {
        time = stripped;
    } else if let Some(pos) = time.rfind(['+', '-'])
        && pos > 0
    {
        let (head, tail) = time.split_at(pos);
        // Only treat it as a zone when the head still holds a clock.
        if head.contains(':') {
            let sign = if tail.starts_with('-') { -1 } else { 1 };
            let digits: String = tail[1..].chars().filter(|ch| ch.is_numeric()).collect();
            let hours: i64 = digits.get(0..2)?.parse().ok()?;
            let minutes: i64 = digits.get(2..4).unwrap_or("00").parse().ok()?;
            offset_seconds = sign * (hours * 3600 + minutes * 60);
            time = head;
        }
    }
    // Parse up to 3 fractional digits after `.` or `,`, right-padded with '0'.
    let (clock_part, frac_ms) = match time.split_once(['.', ',']) {
        Some((head, frac)) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let prefix = &frac[..frac.len().min(3)];
            let mut padded = [b'0'; 3];
            padded[..prefix.len()].copy_from_slice(prefix.as_bytes());
            let ms: i64 = std::str::from_utf8(&padded).ok()?.parse().ok()?;
            (head, ms)
        }
        None => (time, 0),
    };
    let mut clock = clock_part.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: i64 = clock.next()?.parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    // A naive timestamp reads as UTC; a leap second (`:60`) is kept as given.
    let month = time::Month::try_from(u8::try_from(month).ok()?).ok()?;
    let date =
        time::Date::from_calendar_date(i32::try_from(year).ok()?, month, u8::try_from(day).ok()?)
            .ok()?;
    let midnight = date.midnight().assume_utc().unix_timestamp();
    let secs = midnight + hour * 3600 + minute * 60 + second - offset_seconds;
    secs.checked_mul(1_000)?.checked_add(frac_ms)
}

/// Per-file status from matched transfer records.
/// File-level verdicts and byte totals judge each file only by its latest
/// attempt. When `latest` is empty, byte totals remain 0 (never falling back
/// to `handle.sizes`) so unmaterialized batches still trip `MaterializeTimeout`.
/// When `files_total > 0` (audio tracks in the batch), batch completion and
/// `has_active_transfer` are driven by audio tracks alone so leftover sidecars
/// never stall or fail an otherwise complete audio download.
#[must_use]
pub fn aggregate_status(handle: &TaskHandle, transfers: &[&SlskdTransfer]) -> TaskStatus {
    let is_audio =
        |filename: &str| format_for_extension(&extension_from_filename(filename)).is_some();
    let file_count = handle.filenames.len();
    let files_total = handle
        .filenames
        .iter()
        .filter(|name| is_audio(name))
        .count();

    let mut completed = 0;
    let mut failed = 0;
    let mut audio_completed = 0;
    let mut audio_failed = 0;
    let mut audio_matched = 0;
    let mut succeeded_filenames = Vec::new();
    let mut has_active_transfer = false;
    let mut queue_positions: Vec<i64> = Vec::new();

    // Compute per-file `endedAt` attribution across ALL raw matched transfers
    // before `latest_transfer_per_file` collapses duplicates, so multi-record
    // collisions and stale pre-enqueue records fail closed at discard time.
    #[derive(PartialEq, Eq, Hash)]
    enum SucceededRecordKey<'a> {
        Id(&'a str),
        Ended(i64),
        Unnamed(usize),
    }
    #[derive(Default)]
    struct EndingAcc<'a> {
        in_window: HashMap<SucceededRecordKey<'a>, Option<i64>>,
        conflicting_id_end: bool,
        saw_stale: bool,
    }
    let enqueue_floor = handle
        .enqueued_at_ms
        .map(|enq| enq.saturating_sub(ENDED_AT_ENQUEUE_SKEW_MS));
    let mut ending_acc: HashMap<String, EndingAcc<'_>> = HashMap::new();
    for (index, transfer) in transfers.iter().enumerate() {
        if !is_completed_succeeded(transfer) {
            continue;
        }
        let key = exact_transfer_path(&transfer.filename);
        let acc = ending_acc.entry(key).or_default();
        let ended_at_ms = transfer
            .ended_at
            .as_deref()
            .and_then(parse_datetime)
            .filter(|ms| *ms > 0);
        if let (Some(floor), Some(ms)) = (enqueue_floor, ended_at_ms)
            && ms < floor
        {
            acc.saw_stale = true;
            continue;
        }
        let record_key = if !transfer.id.is_empty() {
            SucceededRecordKey::Id(&transfer.id)
        } else if let Some(ms) = ended_at_ms {
            SucceededRecordKey::Ended(ms)
        } else {
            SucceededRecordKey::Unnamed(index)
        };
        match acc.in_window.entry(record_key) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(ended_at_ms);
            }
            std::collections::hash_map::Entry::Occupied(slot) => {
                if *slot.get() != ended_at_ms {
                    acc.conflicting_id_end = true;
                }
            }
        }
    }
    let mut succeeded_endings: HashMap<String, EndingState> =
        HashMap::with_capacity(ending_acc.len());
    for (key, acc) in ending_acc {
        if acc.conflicting_id_end || acc.in_window.len() >= 2 {
            succeeded_endings.insert(key, EndingState::AmbiguousOrStale);
        } else if let Some(&Some(ms)) = acc.in_window.values().next() {
            succeeded_endings.insert(key, EndingState::Unique(ms));
        } else if acc.saw_stale {
            succeeded_endings.insert(key, EndingState::AmbiguousOrStale);
        }
    }

    let latest = latest_transfer_per_file(transfers);
    let (bytes_total, bytes_downloaded) = if latest.is_empty() {
        (0_i64, 0_i64)
    } else if !handle.filenames.is_empty() {
        let mut by_exact: HashMap<String, &SlskdTransfer> = HashMap::with_capacity(latest.len());
        let mut by_nfc: HashMap<String, Vec<&SlskdTransfer>> = HashMap::with_capacity(latest.len());
        for transfer in &latest {
            by_exact.insert(exact_transfer_path(&transfer.filename), *transfer);
            by_nfc
                .entry(normalised_path(&transfer.filename))
                .or_default()
                .push(*transfer);
        }
        let mut total = 0_i64;
        let mut downloaded = 0_i64;
        for (idx, filename) in handle.filenames.iter().enumerate() {
            let latest_t = by_exact
                .get(&exact_transfer_path(filename))
                .copied()
                .or_else(|| {
                    by_nfc
                        .get(&normalised_path(filename))
                        .filter(|list| list.len() == 1)
                        .and_then(|list| list.first().copied())
                });
            let size = latest_t
                .map(|t| t.size)
                .filter(|&s| s > 0)
                .or_else(|| handle.sizes.get(idx).copied().filter(|&s| s > 0))
                .unwrap_or(0);
            let moved = latest_t.map(|t| t.bytes_transferred.max(0)).unwrap_or(0);
            total = total.saturating_add(size);
            downloaded = downloaded.saturating_add(moved);
        }
        (total, downloaded)
    } else {
        let total = latest
            .iter()
            .map(|t| t.size.max(0))
            .fold(0_i64, i64::saturating_add);
        let downloaded = latest
            .iter()
            .map(|t| t.bytes_transferred.max(0))
            .fold(0_i64, i64::saturating_add);
        (total, downloaded)
    };

    for transfer in &latest {
        let transfer_is_audio = is_audio(&transfer.filename);
        let audio = usize::from(transfer_is_audio);
        audio_matched += audio;
        let active_counts = files_total == 0 || transfer_is_audio;
        let flags = state_flags(&transfer.state);
        if let Some(place) = transfer.place_in_queue
            && place >= 0
        {
            queue_positions.push(place);
        }
        if flags.contains("succeeded") {
            let size_known = transfer.size > 0;
            if size_known && transfer.bytes_transferred < transfer.size {
                // Truncated stub flagged succeeded: never importable. Still
                // active -> stay non-terminal; terminal -> fail over/retries.
                if flags.contains("inprogress") || flags.contains("initializing") {
                    if active_counts {
                        has_active_transfer = true;
                    }
                } else {
                    failed += 1;
                    audio_failed += audio;
                }
            } else {
                completed += 1;
                audio_completed += audio;
                succeeded_filenames.push(transfer.filename.clone());
            }
        } else if flags.contains("errored")
            || flags.contains("cancelled")
            || flags.contains("failed")
            || flags.contains("rejected")
            || flags.contains("timedout")
            || flags.contains("aborted")
        {
            // 'aborted' (a "Completed, Aborted" transfer) is
            // terminal-failed, not active: without it the file never reaches
            // a terminal count and the task waits out the full queued timeout
            // instead of failing over on the next poll.
            failed += 1;
            audio_failed += audio;
        } else if flags.contains("completed") {
            if transfer.size > 0 && transfer.bytes_transferred >= transfer.size {
                completed += 1;
                audio_completed += audio;
                succeeded_filenames.push(transfer.filename.clone());
            } else {
                failed += 1;
                audio_failed += audio;
            }
        } else if (flags.contains("inprogress") || flags.contains("initializing")) && active_counts
        {
            has_active_transfer = true;
        }
    }

    let progress = if bytes_total > 0 {
        bytes_downloaded as f64 / bytes_total as f64 * 100.0
    } else {
        0.0
    };

    let status = if files_total > 0 {
        let all_audio_terminal = !latest.is_empty()
            && (audio_completed + audio_failed) == audio_matched
            && audio_matched >= files_total;
        if all_audio_terminal && audio_failed == 0 && audio_completed == files_total {
            "completed"
        } else if all_audio_terminal && audio_completed > 0 {
            "partial"
        } else if all_audio_terminal {
            "failed"
        } else if audio_completed > 0 || bytes_downloaded > 0 {
            "downloading"
        } else {
            "queued"
        }
    } else {
        // Non-audio edge case: retain file_count-based terminal logic.
        let all_terminal = !transfers.is_empty()
            && (completed + failed) == latest.len()
            && (completed + failed) >= file_count
            && file_count > 0;
        if all_terminal && failed == 0 && completed == file_count {
            "completed"
        } else if all_terminal && completed > 0 {
            "partial"
        } else if all_terminal {
            "failed"
        } else if completed > 0 || bytes_downloaded > 0 {
            "downloading"
        } else {
            "queued"
        }
    }
    .to_owned();

    TaskStatus {
        status,
        files_total,
        files_completed: audio_completed,
        files_failed: audio_failed,
        bytes_total,
        bytes_downloaded,
        progress_percent: progress,
        succeeded_filenames,
        succeeded_endings,
        has_active_transfer,
        matched_transfers: transfers.len(),
        audio_matched,
        queue_position_start: queue_positions.iter().min().copied(),
        queue_position_end: queue_positions.iter().max().copied(),
    }
}

#[cfg(test)]
mod tests {
    use super::{SlskdUserSearchResponse, parse_datetime, parse_search_responses};

    /// A peer that lists a file twice, in one response or in two, gives it
    /// once; another peer's copy of the same name stays.
    #[test]
    fn a_file_listed_twice_by_one_peer_is_kept_once() {
        let peer = |name: &str, files: &[&str]| -> SlskdUserSearchResponse {
            let files: Vec<serde_json::Value> = files
                .iter()
                .map(|file| serde_json::json!({"filename": file, "size": 10}))
                .collect();
            serde_json::from_value(serde_json::json!({"username": name, "files": files}))
                .expect("response decodes")
        };
        let found = parse_search_responses(&[
            peer("alice", &["A\\Album\\01 One.flac", "A\\Album\\01 One.flac"]),
            peer("bob", &["A\\Album\\01 One.flac"]),
            peer("alice", &["A\\Album\\01 One.flac", "A\\Album\\02 Two.flac"]),
        ]);
        let listed: Vec<(&str, &str)> = found
            .iter()
            .map(|hit| (hit.username.as_str(), hit.filename.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("alice", "A\\Album\\01 One.flac"),
                ("bob", "A\\Album\\01 One.flac"),
                ("alice", "A\\Album\\02 Two.flac"),
            ]
        );
    }

    /// slskd's timestamps read to unix milliseconds, naive ones as UTC, with an
    /// offset taken off and up to 3 fractional digits kept; a date that does not
    /// exist reads as nothing.
    #[test]
    fn slskd_timestamps_read_to_unix_milliseconds() {
        const AT_MS: i64 = 1_771_506_245_000;
        assert_eq!(parse_datetime("2026-02-19T13:04:05"), Some(AT_MS));
        assert_eq!(
            parse_datetime("2026-02-19T13:04:05.1234567Z"),
            Some(AT_MS + 123)
        );
        assert_eq!(parse_datetime("2026-02-19T13:04:05,5Z"), Some(AT_MS + 500));
        assert_eq!(
            parse_datetime("2026-02-19 13:04:05+02:00"),
            Some(AT_MS - 7_200_000)
        );
        assert_eq!(parse_datetime("2026-02-30T13:04:05"), None);
        assert_eq!(parse_datetime("not a date"), None);
    }
}
