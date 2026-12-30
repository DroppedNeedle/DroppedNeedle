//! Disk-backed whole-file FLAC cache for remote speakers (`<cache_dir>/speaker-audio`).
//!
//! Sonos speakers require seekable audio files with exact `Content-Length` and
//! `Range` support, and cap streams at 48 kHz / 2ch (16-bit on S1 or mixed
//! groups, 24-bit on S2). Tracks that already fit those limits stream straight
//! from the library file without touching this cache; everything else (hi-res,
//! Opus, Vorbis, WAV, AIFF, multi-channel, or >16-bit on S1) is converted once
//! into a seekable `.part` file, atomically renamed to `<key>.flac`, and served
//! with full `Range` / `HEAD` / `ETag` framing.
//!
//! Design invariants (1 GB RAM / 2 CPU / shared data-disk safe):
//! - Lives under `<cache_dir>/speaker-audio`, never `/tmp` tmpfs.
//! - Bounded at [`SPEAKER_CACHE_BYTES`] (256 MiB) with a hard per-file cap
//!   ([`MAX_WHOLE_FILE_BYTES`] = 200 MiB) and in-flight budget reservation.
//! - Refuses new conversions unless free disk space is at least
//!   `DISK_FULL_BELOW + SPEAKER_CACHE_BYTES`, protecting `library.db`.
//! - One lock protects both `entries` and `in_flight`; finalized entries are
//!   inserted before removing `in_flight` and notifying `watch::Sender`, so
//!   waiters wake with zero polling and never race with eviction.
//! - Active `.part` files are never in `entries`, and pinned (open/streaming)
//!   entries are skipped by both LRU eviction and `clear()`.
//! - An RAII drop guard removes `.part` and publishes `PrepStatus::Failed` on
//!   error, cancellation, or panic.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_kernel::disk::{DISK_FULL_BELOW, least_free};
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use super::framing::file_etag;
use super::leases::TranscodeGate;
use super::local_files::LocatedFile;

mod ffmpeg;

pub use self::ffmpeg::{
    FfmpegWholeConverter, Target, WholeConverter, WholeError, is_lossless_codec,
    sonos_needs_conversion,
};

/// Total disk ceiling for `<cache_dir>/speaker-audio` (256 MiB).
pub const SPEAKER_CACHE_BYTES: u64 = 256 * 1024 * 1024;

/// Hard per-file ceiling for a single converted FLAC track (200 MiB).
pub const MAX_WHOLE_FILE_BYTES: u64 = 200 * 1024 * 1024;

/// Minimum free disk space required before starting a conversion so
/// speaker caching cannot crowd `library.db` into `DISK_FULL_BELOW`.
pub const MIN_DISK_HEADROOM_BYTES: u64 = DISK_FULL_BELOW + SPEAKER_CACHE_BYTES;

/// Default in-flight byte reservation when source size is small or unknown.
const DEFAULT_RESERVE_BYTES: u64 = 48 * 1024 * 1024;

/// Cache identity for one converted track variant.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    /// Library track id.
    pub track_id: String,
    /// Source file length in bytes.
    pub file_size: u64,
    /// Source file mtime in Unix nanoseconds.
    pub mtime_nanos: i128,
    /// Output bit depth (`16` or `24`).
    pub target_bits: u8,
    /// Output sample rate in Hz.
    pub target_rate: u32,
}

impl CacheKey {
    /// Build a cache key from a track id, source file `fstat` metadata, and target.
    #[must_use]
    pub fn from_metadata(track_id: &str, metadata: &std::fs::Metadata, target: Target) -> Self {
        let mtime_nanos = metadata_mtime_nanos(metadata);
        Self {
            track_id: track_id.to_owned(),
            file_size: metadata.len(),
            mtime_nanos,
            target_bits: target.bit_depth,
            target_rate: target.sample_rate,
        }
    }

    /// Stable 32-char lowercase hex filename stem derived from all key fields.
    #[must_use]
    pub fn hex_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.track_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.file_size.to_le_bytes());
        hasher.update(self.mtime_nanos.to_le_bytes());
        hasher.update([self.target_bits]);
        hasher.update(self.target_rate.to_le_bytes());
        let digest = hasher.finalize();
        encode_hex_prefix(&digest[..16])
    }
}

fn encode_hex_prefix(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn metadata_mtime_nanos(metadata: &std::fs::Metadata) -> i128 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        i128::from(metadata.mtime())
            .saturating_mul(1_000_000_000)
            .saturating_add(i128::from(metadata.mtime_nsec()))
    }
    #[cfg(not(unix))]
    {
        metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128)
    }
}

#[derive(Debug, Clone)]
enum PrepStatus {
    Running,
    Ready(Arc<PinnedWholeFile>),
    Failed(WholeError),
}

#[derive(Debug, Clone)]
struct CacheEntry {
    path: PathBuf,
    size: u64,
    etag: String,
    last_used: u64,
    pins: usize,
}

#[derive(Debug, Clone)]
struct InFlightEntry {
    rx: watch::Receiver<PrepStatus>,
    part_path: PathBuf,
}

#[derive(Debug, Default)]
struct CacheState {
    entries: HashMap<String, CacheEntry>,
    total_bytes: u64,
    reserved_bytes: u64,
    in_flight: HashMap<String, InFlightEntry>,
    used_seq: u64,
}

impl CacheState {
    /// Evict unpinned LRU entries until `total_bytes + reserved_bytes <= limit`,
    /// never evicting `protect_key` if provided. Returns file paths to unlink
    /// outside the lock.
    fn make_room(&mut self, limit: u64, protect_key: Option<&str>) -> Vec<PathBuf> {
        let mut to_unlink = Vec::new();
        while self.total_bytes.saturating_add(self.reserved_bytes) > limit {
            let oldest = self
                .entries
                .iter()
                .filter(|(k, entry)| {
                    entry.pins == 0 && protect_key.is_none_or(|protected| k.as_str() != protected)
                })
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else {
                break;
            };
            if let Some(removed) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.size);
                to_unlink.push(removed.path);
            }
        }
        to_unlink
    }

    fn pinned_bytes(&self) -> u64 {
        self.entries
            .values()
            .filter(|entry| entry.pins > 0)
            .map(|entry| entry.size)
            .sum()
    }

    fn next_seq(&mut self) -> u64 {
        self.used_seq = self.used_seq.saturating_add(1);
        self.used_seq
    }
}

/// Pinned reference to a finalized cached FLAC file. Dropping releases the pin
/// so LRU eviction or cache clear may reclaim the file once no reader holds it.
#[derive(Debug)]
pub struct PinnedWholeFile {
    key_id: String,
    path: PathBuf,
    size: u64,
    etag: String,
    state: Arc<Mutex<CacheState>>,
}

impl PinnedWholeFile {
    /// Path to the finalized cached FLAC file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Exact file size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Strong quoted ETag derived from `fstat` metadata.
    #[must_use]
    pub fn etag(&self) -> &str {
        &self.etag
    }

    /// Open the cached file for streaming off the async runtime.
    pub async fn open(&self) -> Result<std::fs::File, WholeError> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || std::fs::File::open(&path))
            .await
            .map_err(|_| WholeError::Io("open task failed".to_owned()))?
            .map_err(|err| WholeError::Io(err.kind().to_string()))
    }
}

impl Drop for PinnedWholeFile {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(entry) = guard.entries.get_mut(&self.key_id) {
            entry.pins = entry.pins.saturating_sub(1);
        }
    }
}

/// RAII drop guard ensuring `.part` files are unlinked and `in_flight` /
/// `reserved_bytes` are released even on cancellation or panic.
struct InFlightGuard {
    state: Arc<Mutex<CacheState>>,
    key_id: String,
    reservation: u64,
    part_path: PathBuf,
    final_path: PathBuf,
    tx: watch::Sender<PrepStatus>,
    completed: bool,
}

impl InFlightGuard {
    async fn finish_error(mut self, err: WholeError) {
        if !self.part_path.as_os_str().is_empty() {
            let _ = tokio::fs::remove_file(&self.part_path).await;
            self.part_path = PathBuf::new();
        }
        if !self.final_path.as_os_str().is_empty() {
            let _ = tokio::fs::remove_file(&self.final_path).await;
            self.final_path = PathBuf::new();
        }
        self.release_state_failed(err);
    }

    /// Finalize the converted file into the index only when its actual size
    /// fits both the per-file cap and the remaining cache budget. Returns the
    /// evicted paths to unlink outside the lock, or an error after releasing
    /// the reservation and failing waiters.
    fn finish_ok(
        mut self,
        mut entry: CacheEntry,
        max_bytes: u64,
    ) -> Result<Vec<PathBuf>, WholeError> {
        let reject_path = entry.path.clone();
        let outcome = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let reserved_after = guard.reserved_bytes.saturating_sub(self.reservation);
            let pinned = guard.pinned_bytes();
            if entry.size > MAX_WHOLE_FILE_BYTES {
                Err(WholeError::TooLarge)
            } else if pinned
                .saturating_add(reserved_after)
                .saturating_add(entry.size)
                > max_bytes
            {
                Err(WholeError::CacheFull)
            } else {
                guard.reserved_bytes = reserved_after;
                // Hold one handoff pin inside PrepStatus::Ready(Arc<PinnedWholeFile>) so
                // neither make_room() nor clear() can evict the freshly finalized file
                // before waiting callers claim their own pins.
                entry.pins = 1;
                entry.last_used = guard.next_seq();
                if let Some(prev) = guard.entries.insert(self.key_id.clone(), entry.clone()) {
                    guard.total_bytes = guard.total_bytes.saturating_sub(prev.size);
                }
                guard.total_bytes = guard.total_bytes.saturating_add(entry.size);
                let evicted = guard.make_room(max_bytes, Some(&self.key_id));
                let handoff = Arc::new(PinnedWholeFile {
                    key_id: self.key_id.clone(),
                    path: entry.path,
                    size: entry.size,
                    etag: entry.etag,
                    state: Arc::clone(&self.state),
                });
                // Remove in_flight AFTER inserting the finalized entry; send_replace
                // swaps out PrepStatus::Running without dropping `handoff` under the lock.
                guard.in_flight.remove(&self.key_id);
                let _old = self.tx.send_replace(PrepStatus::Ready(handoff));
                Ok(evicted)
            }
        };
        match outcome {
            Ok(evicted) => {
                self.completed = true;
                Ok(evicted)
            }
            Err(err) => {
                self.completed = true;
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                guard.reserved_bytes = guard.reserved_bytes.saturating_sub(self.reservation);
                guard.in_flight.remove(&self.key_id);
                let _ = std::fs::remove_file(&reject_path);
                let _old = self.tx.send_replace(PrepStatus::Failed(err.clone()));
                Err(err)
            }
        }
    }

    fn release_state_failed(&mut self, err: WholeError) {
        if self.completed {
            return;
        }
        self.completed = true;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.reserved_bytes = guard.reserved_bytes.saturating_sub(self.reservation);
        guard.in_flight.remove(&self.key_id);
        let _old = self.tx.send_replace(PrepStatus::Failed(err));
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.release_state_failed(WholeError::ConvertFailed("conversion cancelled".to_owned()));
            let part = std::mem::take(&mut self.part_path);
            let final_path = std::mem::take(&mut self.final_path);
            for path in [part, final_path] {
                if !path.as_os_str().is_empty() {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn_blocking(move || {
                            let _ = std::fs::remove_file(&path);
                        });
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
    }
}

type FreeSpaceProbe = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// Disk-backed whole-file FLAC cache for remote speakers.
#[derive(Clone)]
pub struct WholeFiles {
    dir: PathBuf,
    max_bytes: u64,
    min_free_bytes: u64,
    gate: Arc<TranscodeGate>,
    converter: Arc<dyn WholeConverter>,
    state: Arc<Mutex<CacheState>>,
    initialized: Arc<AtomicBool>,
    init_lock: Arc<tokio::sync::Mutex<()>>,
    free_space: FreeSpaceProbe,
}

impl WholeFiles {
    /// Create a production cache at `dir` (`<cache_dir>/speaker-audio`) sharing
    /// `gate` and `ffmpeg`.
    #[must_use]
    pub fn new(dir: PathBuf, ffmpeg: Option<PathBuf>, gate: Arc<TranscodeGate>) -> Self {
        Self::with_converter(
            dir,
            SPEAKER_CACHE_BYTES,
            MIN_DISK_HEADROOM_BYTES,
            gate,
            Arc::new(FfmpegWholeConverter::new(ffmpeg)),
            Arc::new(|path| least_free(&[path.to_path_buf()])),
        )
    }

    /// Create a cache with custom limits, converter, and free-space probe.
    pub fn with_converter(
        dir: PathBuf,
        max_bytes: u64,
        min_free_bytes: u64,
        gate: Arc<TranscodeGate>,
        converter: Arc<dyn WholeConverter>,
        free_space: FreeSpaceProbe,
    ) -> Self {
        Self {
            dir,
            max_bytes,
            min_free_bytes,
            gate,
            converter,
            state: Arc::new(Mutex::new(CacheState::default())),
            initialized: Arc::new(AtomicBool::new(false)),
            init_lock: Arc::new(tokio::sync::Mutex::new(())),
            free_space,
        }
    }

    #[cfg(test)]
    fn state_counts(&self) -> (u64, usize) {
        let state = self.lock_state();
        (state.reserved_bytes, state.in_flight.len())
    }

    async fn unlink_evicted(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        #[cfg(test)]
        crate::test_support::wait_unlink_gate(&paths).await;
        let _ = tokio::task::spawn_blocking(move || {
            for path in paths {
                let _ = std::fs::remove_file(&path);
            }
        })
        .await;
    }

    /// Whether conversion is available (ffmpeg is present).
    #[must_use]
    pub fn available(&self) -> bool {
        self.converter.available()
    }

    /// Configured cache byte budget.
    #[must_use]
    pub fn limit_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Directory holding cached speaker audio files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Create the cache directory, remove orphaned `.part` files, and populate
    /// the in-memory index once via `spawn_blocking`.
    pub async fn ensure_initialized(&self) {
        if self.initialized.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.init_lock.lock().await;
        if self.initialized.load(Ordering::Acquire) {
            return;
        }
        let dir = self.dir.clone();
        let active_parts: Vec<PathBuf> = {
            let state = self.lock_state();
            state
                .in_flight
                .values()
                .map(|entry| entry.part_path.clone())
                .collect()
        };
        let scanned =
            tokio::task::spawn_blocking(move || scan_and_clean_dir(&dir, &active_parts)).await;
        match scanned {
            Ok(Ok(entries)) => {
                let evicted = {
                    let mut state = self.lock_state();
                    for (key_id, mut entry) in entries {
                        if !state.entries.contains_key(&key_id) {
                            entry.last_used = state.next_seq();
                            state.total_bytes = state.total_bytes.saturating_add(entry.size);
                            state.entries.insert(key_id, entry);
                        }
                    }
                    state.make_room(self.max_bytes, None)
                };
                unlink_paths(evicted).await;
                self.initialized.store(true, Ordering::Release);
            }
            Ok(Err(err)) => {
                tracing::warn!(error_kind = %err.kind(), "speaker audio cache init failed");
            }
            Err(err) => {
                tracing::warn!(%err, "speaker audio cache init task failed");
            }
        }
    }

    /// Current finalized file count and bytes held on disk.
    pub async fn usage(&self) -> (u64, u64) {
        self.ensure_initialized().await;
        let state = self.lock_state();
        (state.entries.len() as u64, state.total_bytes)
    }

    /// Unlink all unpinned finalized cached files, leaving currently streaming
    /// or prefetched-pinned files untouched. Returns `(cleared_files, cleared_bytes)`
    /// for files actually unlinked from disk.
    pub async fn clear(&self) -> (u64, u64) {
        self.ensure_initialized().await;
        let candidates = {
            let mut state = self.lock_state();
            let removable: Vec<String> = state
                .entries
                .iter()
                .filter(|(_, entry)| entry.pins == 0)
                .map(|(k, _)| k.clone())
                .collect();
            let mut entries = Vec::with_capacity(removable.len());
            for key in removable {
                if let Some(entry) = state.entries.remove(&key) {
                    state.total_bytes = state.total_bytes.saturating_sub(entry.size);
                    entries.push((key, entry));
                }
            }
            entries
        };
        if candidates.is_empty() {
            return (0, 0);
        }
        let backup = candidates.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let mut unlinked_files = 0u64;
            let mut unlinked_bytes = 0u64;
            let mut still_present = Vec::new();
            for (key, entry) in candidates {
                match std::fs::remove_file(&entry.path) {
                    Ok(()) => {
                        unlinked_files += 1;
                        unlinked_bytes = unlinked_bytes.saturating_add(entry.size);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        // Already absent on disk; do not count as unlinked or re-insert.
                    }
                    Err(err) => {
                        tracing::warn!(
                            error_kind = %err.kind(),
                            "failed to unlink cached speaker audio file"
                        );
                        still_present.push((key, entry));
                    }
                }
            }
            (unlinked_files, unlinked_bytes, still_present)
        })
        .await;
        match outcome {
            Ok((files, bytes, still_present)) => {
                if !still_present.is_empty() {
                    let mut state = self.lock_state();
                    for (key, entry) in still_present {
                        if !state.entries.contains_key(&key) && !state.in_flight.contains_key(&key)
                        {
                            state.total_bytes = state.total_bytes.saturating_add(entry.size);
                            state.entries.insert(key, entry);
                        }
                    }
                }
                (files, bytes)
            }
            Err(err) => {
                tracing::warn!(%err, "cache clear task failed; restoring entries");
                let mut state = self.lock_state();
                for (key, entry) in backup {
                    if !state.entries.contains_key(&key) && !state.in_flight.contains_key(&key) {
                        state.total_bytes = state.total_bytes.saturating_add(entry.size);
                        state.entries.insert(key, entry);
                    }
                }
                (0, 0)
            }
        }
    }

    /// Pin an already-cached entry if present, without starting a conversion.
    pub async fn pin_if_cached(&self, key: &CacheKey) -> Option<PinnedWholeFile> {
        self.ensure_initialized().await;
        let key_id = key.hex_id();
        self.try_pin_existing(&key_id).await
    }

    /// Start converting a track in the background if it is neither cached nor
    /// already in flight. Used for lookahead prefetching and parallel queue prep.
    pub async fn prefetch(
        &self,
        key: CacheKey,
        source: LocatedFile,
        target: Target,
        principal: String,
    ) {
        if !self.available() {
            return;
        }
        self.ensure_initialized().await;
        let key_id = key.hex_id();
        {
            let state = self.lock_state();
            if state.entries.contains_key(&key_id) || state.in_flight.contains_key(&key_id) {
                return;
            }
        }
        if let Err(err) = self.start_or_join(key, source, target, principal).await {
            tracing::debug!(%err, "speaker audio prefetch skipped");
        }
    }

    /// Return a pinned cached FLAC file, waiting up to `wait` for an active or
    /// newly started conversion without polling SQLite or disk.
    pub async fn get_or_wait(
        &self,
        key: CacheKey,
        source: LocatedFile,
        target: Target,
        principal: String,
        wait: Duration,
    ) -> Result<PinnedWholeFile, WholeError> {
        self.ensure_initialized().await;
        let key_id = key.hex_id();
        if let Some(pinned) = self.try_pin_existing(&key_id).await {
            return Ok(pinned);
        }
        let mut retried_stale = false;
        loop {
            let mut rx = match self
                .start_or_join(key.clone(), source.clone(), target, principal.clone())
                .await?
            {
                JoinOutcome::Ready(pinned) => return Ok(pinned),
                JoinOutcome::Waiting(rx) => rx,
            };
            let deadline = tokio::time::Instant::now() + wait;
            loop {
                let status = rx.borrow_and_update().clone();
                match status {
                    PrepStatus::Ready(handoff) => {
                        // Claim our own pin while `handoff` still keeps the entry pinned
                        // (`entry.pins >= 1`), preventing eviction or clear() races.
                        let pinned = self.clone_pin(&handoff);
                        drop(handoff);
                        drop(rx);
                        return Ok(pinned);
                    }
                    PrepStatus::Failed(err) => return Err(err),
                    PrepStatus::Running => {
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() {
                            return Err(WholeError::Timeout);
                        }
                        match tokio::time::timeout(remaining, rx.changed()).await {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => {
                                if let Some(pinned) = self.try_pin_existing(&key_id).await {
                                    return Ok(pinned);
                                }
                                if !retried_stale {
                                    retried_stale = true;
                                    let mut state = self.lock_state();
                                    if state
                                        .in_flight
                                        .get(&key_id)
                                        .is_some_and(|entry| entry.rx.same_channel(&rx))
                                    {
                                        state.in_flight.remove(&key_id);
                                    }
                                    break;
                                }
                                return Err(WholeError::ConvertFailed(
                                    "conversion channel closed".to_owned(),
                                ));
                            }
                            Err(_) => return Err(WholeError::Timeout),
                        }
                    }
                }
            }
        }
    }

    fn clone_pin(&self, handoff: &PinnedWholeFile) -> PinnedWholeFile {
        let mut state = self.lock_state();
        let seq = state.next_seq();
        if let Some(entry) = state.entries.get_mut(&handoff.key_id) {
            entry.last_used = seq;
            entry.pins += 1;
        }
        PinnedWholeFile {
            key_id: handoff.key_id.clone(),
            path: handoff.path.clone(),
            size: handoff.size,
            etag: handoff.etag.clone(),
            state: Arc::clone(&self.state),
        }
    }

    /// Pin an existing cached entry if present and still readable on disk.
    async fn try_pin_existing(&self, key_id: &str) -> Option<PinnedWholeFile> {
        let pinned = {
            let mut state = self.lock_state();
            let seq = state.next_seq();
            let entry = state.entries.get_mut(key_id)?;
            entry.last_used = seq;
            entry.pins += 1;
            PinnedWholeFile {
                key_id: key_id.to_owned(),
                path: entry.path.clone(),
                size: entry.size,
                etag: entry.etag.clone(),
                state: Arc::clone(&self.state),
            }
        };
        let exists = tokio::fs::try_exists(pinned.path()).await.unwrap_or(false);
        if exists {
            return Some(pinned);
        }
        // Entry disappeared on disk: drop pin and evict stale index record.
        drop(pinned);
        let mut state = self.lock_state();
        if let Some(entry) = state.entries.get(key_id)
            && entry.pins == 0
            && let Some(removed) = state.entries.remove(key_id)
        {
            state.total_bytes = state.total_bytes.saturating_sub(removed.size);
        }
        None
    }

    async fn start_or_join(
        &self,
        key: CacheKey,
        source: LocatedFile,
        target: Target,
        principal: String,
    ) -> Result<JoinOutcome, WholeError> {
        if !self.available() {
            return Err(WholeError::NoFfmpeg);
        }
        let key_id = key.hex_id();
        // Fast path: check cache or existing in-flight under one lock.
        {
            let mut state = self.lock_state();
            let seq = state.next_seq();
            if let Some(entry) = state.entries.get_mut(&key_id) {
                entry.last_used = seq;
                entry.pins += 1;
                return Ok(JoinOutcome::Ready(PinnedWholeFile {
                    key_id,
                    path: entry.path.clone(),
                    size: entry.size,
                    etag: entry.etag.clone(),
                    state: Arc::clone(&self.state),
                }));
            }
            if let Some(existing) = state.in_flight.get(&key_id) {
                return Ok(JoinOutcome::Waiting(existing.rx.clone()));
            }
        }

        // Check free disk space off the async workers before reserving.
        // Fail closed if the disk probe returns None so we never risk filling
        // library.db's volume.
        let dir = self.dir.clone();
        let probe = Arc::clone(&self.free_space);
        let free = tokio::task::spawn_blocking(move || probe(&dir))
            .await
            .map_err(|_| WholeError::Io("disk probe failed".to_owned()))?;
        let Some(avail) = free else {
            return Err(WholeError::DiskFull);
        };
        if avail < self.min_free_bytes {
            return Err(WholeError::DiskFull);
        }

        // Reserve budget + register in_flight atomically under the single lock.
        let reservation = key
            .file_size
            .clamp(DEFAULT_RESERVE_BYTES, MAX_WHOLE_FILE_BYTES)
            .min(self.max_bytes);
        let part_path = self
            .dir
            .join(format!("{key_id}.{}.part", Uuid::new_v4().simple()));
        let final_path = self
            .dir
            .join(format!("{key_id}.{}.flac", Uuid::new_v4().simple()));
        let (guard, rx, evicted, max_output_bytes) = {
            let mut state = self.lock_state();
            let seq = state.next_seq();
            if let Some(entry) = state.entries.get_mut(&key_id) {
                entry.last_used = seq;
                entry.pins += 1;
                return Ok(JoinOutcome::Ready(PinnedWholeFile {
                    key_id,
                    path: entry.path.clone(),
                    size: entry.size,
                    etag: entry.etag.clone(),
                    state: Arc::clone(&self.state),
                }));
            }
            if let Some(existing) = state.in_flight.get(&key_id) {
                return Ok(JoinOutcome::Waiting(existing.rx.clone()));
            }
            // Refuse before evicting if pinned + in-flight bytes already leave
            // insufficient room for this conversion.
            let pinned_bytes = state.pinned_bytes();
            let empty_single = state.total_bytes == 0
                && state.reserved_bytes == 0
                && reservation <= MAX_WHOLE_FILE_BYTES;
            let can_fit_after_evict = pinned_bytes
                .saturating_add(state.reserved_bytes)
                .saturating_add(reservation)
                <= self.max_bytes;
            if !can_fit_after_evict && !empty_single {
                return Err(WholeError::CacheFull);
            }
            let evicted = state.make_room(self.max_bytes.saturating_sub(reservation), None);
            let fits_now = state
                .total_bytes
                .saturating_add(state.reserved_bytes)
                .saturating_add(reservation)
                <= self.max_bytes;
            if !fits_now && !empty_single {
                return Err(WholeError::CacheFull);
            }
            let remaining_budget = self
                .max_bytes
                .saturating_sub(state.pinned_bytes())
                .saturating_sub(state.reserved_bytes);
            let max_output_bytes = remaining_budget.min(MAX_WHOLE_FILE_BYTES);
            let (tx, rx) = watch::channel(PrepStatus::Running);
            state.reserved_bytes = state.reserved_bytes.saturating_add(reservation);
            state.in_flight.insert(
                key_id.clone(),
                InFlightEntry {
                    rx: rx.clone(),
                    part_path: part_path.clone(),
                },
            );
            // Build the RAII guard before any await so cancellation during
            // eviction unlinks or spawn releases reserved_bytes/in_flight.
            let guard = InFlightGuard {
                state: Arc::clone(&self.state),
                key_id,
                reservation,
                part_path: part_path.clone(),
                final_path: final_path.clone(),
                tx,
                completed: false,
            };
            (guard, rx, evicted, max_output_bytes)
        };
        self.unlink_evicted(evicted).await;

        let gate = Arc::clone(&self.gate);
        let converter = Arc::clone(&self.converter);
        let max_bytes = self.max_bytes;
        let dir = self.dir.clone();

        tokio::spawn(async move {
            run_conversion(
                guard,
                dir,
                source,
                target,
                part_path,
                final_path,
                principal,
                gate,
                converter,
                max_bytes,
                max_output_bytes,
            )
            .await;
        });

        Ok(JoinOutcome::Waiting(rx))
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

enum JoinOutcome {
    Ready(PinnedWholeFile),
    Waiting(watch::Receiver<PrepStatus>),
}

#[allow(clippy::too_many_arguments)]
async fn run_conversion(
    guard: InFlightGuard,
    dir: PathBuf,
    source: LocatedFile,
    target: Target,
    part_path: PathBuf,
    final_path: PathBuf,
    principal: String,
    gate: Arc<TranscodeGate>,
    converter: Arc<dyn WholeConverter>,
    max_bytes: u64,
    max_output_bytes: u64,
) {
    let Ok(_lease) = gate.acquire_owned(&principal).await else {
        guard.finish_error(WholeError::Capacity).await;
        return;
    };
    let opened = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        source.open()
    })
    .await;
    let source_file = match opened {
        Ok(Ok(file)) => file,
        Ok(Err(err)) => {
            guard
                .finish_error(WholeError::Io(err.kind().to_string()))
                .await;
            return;
        }
        Err(_) => {
            guard
                .finish_error(WholeError::Io("source open panicked".to_owned()))
                .await;
            return;
        }
    };
    if let Err(err) = converter
        .convert(source_file, target, part_path.clone(), max_output_bytes)
        .await
    {
        guard.finish_error(err).await;
        return;
    }
    let rename_target = final_path.clone();
    let finalized = tokio::task::spawn_blocking(move || -> Result<CacheEntry, WholeError> {
        let meta =
            std::fs::metadata(&part_path).map_err(|err| WholeError::Io(err.kind().to_string()))?;
        let size = meta.len();
        if size == 0 {
            let _ = std::fs::remove_file(&part_path);
            return Err(WholeError::ConvertFailed("empty output file".to_owned()));
        }
        if size > MAX_WHOLE_FILE_BYTES {
            let _ = std::fs::remove_file(&part_path);
            return Err(WholeError::TooLarge);
        }
        std::fs::rename(&part_path, &rename_target)
            .map_err(|err| WholeError::Io(err.kind().to_string()))?;
        let final_meta = std::fs::metadata(&rename_target)
            .map_err(|err| WholeError::Io(err.kind().to_string()))?;
        Ok(CacheEntry {
            path: rename_target,
            size: final_meta.len(),
            etag: file_etag(&final_meta),
            last_used: 0,
            pins: 0,
        })
    })
    .await;
    match finalized {
        Ok(Ok(entry)) => match guard.finish_ok(entry, max_bytes) {
            Ok(evicted) => unlink_paths(evicted).await,
            Err(_) => {
                let _ = tokio::fs::remove_file(&final_path).await;
            }
        },
        Ok(Err(err)) => guard.finish_error(err).await,
        Err(_) => {
            guard
                .finish_error(WholeError::Io("finalize task failed".to_owned()))
                .await;
        }
    }
}

fn scan_and_clean_dir(
    dir: &Path,
    active_parts: &[PathBuf],
) -> std::io::Result<Vec<(String, CacheEntry)>> {
    std::fs::create_dir_all(dir)?;
    let mut raw: Vec<(String, PathBuf, u64, String, i128)> = Vec::new();
    for item in std::fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let path = item.path();
        let name = item.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.ends_with(".part") {
            if !active_parts.iter().any(|active| active == &path) {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        if let Some(stem) = name_str.strip_suffix(".flac")
            && let Ok(meta) = item.metadata()
            && meta.is_file()
        {
            let key_id = stem.split('.').next().unwrap_or(stem).to_owned();
            let mtime = metadata_mtime_nanos(&meta);
            raw.push((key_id, path, meta.len(), file_etag(&meta), mtime));
        }
    }
    raw.sort_by(|a, b| a.4.cmp(&b.4).then_with(|| a.1.cmp(&b.1)));
    let mut by_key: HashMap<String, (PathBuf, u64, String, i128)> = HashMap::new();
    for (key_id, path, size, etag, mtime) in raw {
        if let Some((old_path, _, _, _)) = by_key.insert(key_id, (path, size, etag, mtime)) {
            let _ = std::fs::remove_file(old_path);
        }
    }
    let mut chosen: Vec<(String, PathBuf, u64, String, i128)> = by_key
        .into_iter()
        .map(|(key_id, (path, size, etag, mtime))| (key_id, path, size, etag, mtime))
        .collect();
    chosen.sort_by(|a, b| a.4.cmp(&b.4).then_with(|| a.0.cmp(&b.0)));
    Ok(chosen
        .into_iter()
        .enumerate()
        .map(|(rank, (key_id, path, size, etag, _))| {
            (
                key_id,
                CacheEntry {
                    path,
                    size,
                    etag,
                    last_used: rank as u64,
                    pins: 0,
                },
            )
        })
        .collect())
}

async fn unlink_paths(paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || {
        for path in paths {
            let _ = std::fs::remove_file(&path);
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_kernel::beneath::RootLinks;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;

    struct ScriptedConverter {
        calls: AtomicUsize,
        payload: Vec<u8>,
        gate: Option<Arc<tokio::sync::Notify>>,
        fail: bool,
    }

    impl ScriptedConverter {
        fn new(payload: Vec<u8>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                payload,
                gate: None,
                fail: false,
            }
        }
    }

    impl WholeConverter for ScriptedConverter {
        fn available(&self) -> bool {
            true
        }

        fn convert(
            &self,
            _source: std::fs::File,
            _target: Target,
            part_path: PathBuf,
            _max_output_bytes: u64,
        ) -> Pin<Box<dyn Future<Output = Result<(), WholeError>> + Send>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let payload = self.payload.clone();
            let gate = self.gate.clone();
            let fail = self.fail;
            Box::pin(async move {
                std::fs::write(&part_path, &payload).expect("write part");
                if let Some(notify) = gate {
                    notify.notified().await;
                }
                if fail {
                    return Err(WholeError::ConvertFailed("scripted failure".to_owned()));
                }
                Ok(())
            })
        }
    }

    struct SparseConverter {
        calls: AtomicUsize,
        sizes: Mutex<std::collections::VecDeque<u64>>,
    }

    impl SparseConverter {
        fn new(sizes: impl IntoIterator<Item = u64>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                sizes: Mutex::new(sizes.into_iter().collect()),
            }
        }
    }

    impl WholeConverter for SparseConverter {
        fn available(&self) -> bool {
            true
        }

        fn convert(
            &self,
            _source: std::fs::File,
            _target: Target,
            part_path: PathBuf,
            _max_output_bytes: u64,
        ) -> Pin<Box<dyn Future<Output = Result<(), WholeError>> + Send>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let size = self
                .sizes
                .lock()
                .expect("sizes")
                .pop_front()
                .expect("conversion size scripted");
            Box::pin(async move {
                let file = std::fs::File::create(&part_path).expect("create part");
                file.set_len(size).expect("set sparse len");
                Ok(())
            })
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dn-whole-{name}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn dummy_source(root: &Path, name: &str) -> (LocatedFile, std::fs::Metadata) {
        let path = root.join(name);
        std::fs::write(&path, b"dummy audio input").expect("source");
        let meta = std::fs::metadata(&path).expect("meta");
        (
            LocatedFile {
                root: root.to_path_buf(),
                path,
                links: RootLinks::Follow,
            },
            meta,
        )
    }

    #[test]
    fn target_up_to_48k_respects_s1_16bit_and_s2_24bit_ceilings() {
        // S2 lossless 96/24 -> 48/24
        assert_eq!(
            Target::up_to_48k(Some(96_000), Some(24), true, 24),
            Target {
                sample_rate: 48_000,
                bit_depth: 24
            }
        );
        // S2 lossless 88.2/24 -> 44.1/24
        assert_eq!(
            Target::up_to_48k(Some(88_200), Some(24), true, 24),
            Target {
                sample_rate: 44_100,
                bit_depth: 24
            }
        );
        // S1 lossless 96/24 -> 48/16
        assert_eq!(
            Target::up_to_48k(Some(96_000), Some(24), true, 16),
            Target {
                sample_rate: 48_000,
                bit_depth: 16
            }
        );
        // S2 lossy Opus 48 kHz -> 48/16 (never zero-pad lossy to 24-bit)
        assert_eq!(
            Target::up_to_48k(Some(48_000), None, false, 24),
            Target {
                sample_rate: 48_000,
                bit_depth: 16
            }
        );
        // S2 16-bit lossless -> stays 16-bit
        assert_eq!(
            Target::up_to_48k(Some(44_100), Some(16), true, 24),
            Target {
                sample_rate: 44_100,
                bit_depth: 16
            }
        );
    }

    #[test]
    fn sonos_needs_conversion_checks_codec_depth_rate_channels() {
        // 24-bit FLAC: direct on S2, converted on S1
        assert!(!sonos_needs_conversion(
            "flac",
            Some(48_000),
            Some(24),
            Some(2),
            24
        ));
        assert!(sonos_needs_conversion(
            "flac",
            Some(48_000),
            Some(24),
            Some(2),
            16
        ));
        // 24-bit ALAC inside .m4a container: converted on S1, direct on S2
        assert!(sonos_needs_conversion(
            "m4a",
            Some(44_100),
            Some(24),
            Some(2),
            16
        ));
        assert!(!sonos_needs_conversion(
            "m4a",
            Some(44_100),
            Some(24),
            Some(2),
            24
        ));
        // Lossy AAC .m4a (bit_depth None): direct on S1 & S2
        assert!(!sonos_needs_conversion(
            "m4a",
            Some(44_100),
            None,
            Some(2),
            16
        ));
        // Hi-res 96 kHz, multichannel, Opus, WAV all convert
        assert!(sonos_needs_conversion(
            "flac",
            Some(96_000),
            Some(16),
            Some(2),
            24
        ));
        assert!(sonos_needs_conversion(
            "flac",
            Some(44_100),
            Some(16),
            Some(6),
            24
        ));
        assert!(sonos_needs_conversion(
            "opus",
            Some(48_000),
            None,
            Some(2),
            24
        ));
        assert!(sonos_needs_conversion(
            "wav",
            Some(44_100),
            Some(16),
            Some(2),
            24
        ));
        // Unknown sample rate or channel count converts conservatively
        assert!(sonos_needs_conversion("mp3", None, None, Some(2), 24));
        assert!(sonos_needs_conversion("mp3", Some(44_100), None, None, 24));
        assert!(sonos_needs_conversion("m4a", None, None, Some(2), 24));
    }

    #[test]
    fn ffmpeg_build_args_enforces_s1_16bit_s2_24bit_and_file_size_cap() {
        let part = Path::new("/cache/speaker-audio/abc.part");
        let s1_args = FfmpegWholeConverter::build_args(
            Target {
                sample_rate: 44_100,
                bit_depth: 16,
            },
            part,
            MAX_WHOLE_FILE_BYTES + 65_536,
        );
        assert!(s1_args.windows(2).any(|w| w == ["-sample_fmt", "s16"]));
        assert!(!s1_args.iter().any(|a| a == "-bits_per_raw_sample"));
        assert!(
            s1_args
                .windows(2)
                .any(|w| w[0] == "-fs" && w[1] == MAX_WHOLE_FILE_BYTES.to_string()),
            "strict -fs cap must never exceed MAX_WHOLE_FILE_BYTES: {s1_args:?}"
        );

        let s2_args = FfmpegWholeConverter::build_args(
            Target {
                sample_rate: 48_000,
                bit_depth: 24,
            },
            part,
            MAX_WHOLE_FILE_BYTES,
        );
        assert!(s2_args.windows(2).any(|w| w == ["-sample_fmt", "s32"]));
        assert!(
            s2_args
                .windows(2)
                .any(|w| w == ["-bits_per_raw_sample", "24"])
        );
        assert!(
            s2_args
                .windows(2)
                .any(|w| w[0] == "-fs" && w[1] == MAX_WHOLE_FILE_BYTES.to_string())
        );

        let budget_args = FfmpegWholeConverter::build_args(
            Target {
                sample_rate: 44_100,
                bit_depth: 16,
            },
            part,
            12_345,
        );
        assert!(
            budget_args
                .windows(2)
                .any(|w| w[0] == "-fs" && w[1] == "12345"),
            "remaining budget must tighten -fs: {budget_args:?}"
        );
    }

    #[test]
    fn whole_error_retryable_classification() {
        assert!(WholeError::Timeout.is_retryable());
        assert!(WholeError::Capacity.is_retryable());
        assert!(WholeError::CacheFull.is_retryable());
        assert!(WholeError::DiskFull.is_retryable());
        assert!(!WholeError::NoFfmpeg.is_retryable());
        assert!(!WholeError::TooLarge.is_retryable());
        assert!(!WholeError::ConvertFailed("corrupt".to_owned()).is_retryable());
        assert!(!WholeError::Io("broken".to_owned()).is_retryable());
    }

    #[tokio::test]
    async fn free_space_none_fails_closed_and_pinned_budget_refuses_cache_full() {
        let dir = temp_dir("budget");
        let cache_dir = dir.join("speaker-audio");
        let (src1, meta1) = dummy_source(&dir, "a.opus");
        let (src2, meta2) = dummy_source(&dir, "b.opus");
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };

        // free_space returning None must fail closed with DiskFull
        let converter_none = Arc::new(ScriptedConverter::new(vec![b'F'; 64]));
        let whole_none = WholeFiles::with_converter(
            cache_dir.clone(),
            200,
            1024,
            Arc::new(TranscodeGate::new()),
            converter_none.clone(),
            Arc::new(|_| None),
        );
        let err = whole_none
            .get_or_wait(
                CacheKey::from_metadata("t1", &meta1, target),
                src1.clone(),
                target,
                "u1".to_owned(),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert_eq!(err, WholeError::DiskFull);
        assert_eq!(converter_none.calls.load(Ordering::SeqCst), 0);

        // When pinned entries fill the budget, a second conversion refuses with CacheFull
        // instead of spawning past max_bytes.
        let converter = Arc::new(ScriptedConverter::new(vec![b'F'; 100]));
        let whole = WholeFiles::with_converter(
            cache_dir,
            120,
            1024,
            Arc::new(TranscodeGate::new()),
            converter.clone(),
            Arc::new(|_| Some(1024 * 1024)),
        );
        let pin1 = whole
            .get_or_wait(
                CacheKey::from_metadata("t1", &meta1, target),
                src1,
                target,
                "u1".to_owned(),
                Duration::from_secs(2),
            )
            .await
            .expect("first file fits");
        assert!(pin1.path().starts_with(whole.dir()));

        let err2 = whole
            .get_or_wait(
                CacheKey::from_metadata("t2", &meta2, target),
                src2,
                target,
                "u1".to_owned(),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert_eq!(err2, WholeError::CacheFull);
        assert_eq!(converter.calls.load(Ordering::SeqCst), 1);
        drop(pin1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn finish_ok_handoff_pin_survives_tight_budget_and_part_not_evicted() {
        let dir = temp_dir("handoff");
        let cache_dir = dir.join("speaker-audio");
        let (src1, meta1) = dummy_source(&dir, "p1.opus");
        let (src2, meta2) = dummy_source(&dir, "p2.opus");
        let notify = Arc::new(tokio::sync::Notify::new());
        let converter = Arc::new(ScriptedConverter {
            calls: AtomicUsize::new(0),
            payload: vec![b'F'; 100],
            gate: Some(notify.clone()),
            fail: false,
        });
        // Budget 120 bytes: first finalized file is 100 bytes; second file converts
        // to 100 bytes so finish_ok() must evict the unpinned first file and NEVER
        // evict the freshly finalized second file before the waiter claims it.
        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            120,
            1024,
            Arc::new(TranscodeGate::new()),
            converter.clone(),
            Arc::new(|_| Some(1024 * 1024)),
        );
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let w1 = whole.clone();
        let h1 = tokio::spawn(async move {
            w1.get_or_wait(
                CacheKey::from_metadata("t1", &meta1, target),
                src1,
                target,
                "u1".to_owned(),
                Duration::from_secs(5),
            )
            .await
        });
        while converter.calls.load(Ordering::SeqCst) < 1 {
            tokio::task::yield_now().await;
        }
        notify.notify_waiters();
        let pin1 = h1.await.unwrap().expect("t1 ready");
        let t1_path = pin1.path().to_path_buf();
        drop(pin1); // unpinned, now eligible for eviction

        // Start t2 and verify active .part file is never touched by clear()
        let w2 = whole.clone();
        let h2 = tokio::spawn(async move {
            w2.get_or_wait(
                CacheKey::from_metadata("t2", &meta2, target),
                src2,
                target,
                "u1".to_owned(),
                Duration::from_secs(5),
            )
            .await
        });
        while converter.calls.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
        // While t2 is writing .part, verify a .part exists and clear() does not remove it.
        let has_part = std::fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".part"));
        assert!(has_part, "active .part file should exist");
        let _ = whole.clear().await;
        let still_has_part = std::fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".part"));
        assert!(still_has_part, "clear() must never unlink active .part");

        notify.notify_waiters();
        let pin2 = h2.await.unwrap().expect("t2 survives handoff");
        assert!(pin2.path().exists());
        assert!(!t1_path.exists());
        drop(pin2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn inflight_guard_unlinks_part_on_failure_and_reports_accurate_clear() {
        let dir = temp_dir("failclean");
        let cache_dir = dir.join("speaker-audio");
        let (src, meta) = dummy_source(&dir, "bad.opus");
        let converter = Arc::new(ScriptedConverter {
            calls: AtomicUsize::new(0),
            payload: b"partial-data".to_vec(),
            gate: None,
            fail: true,
        });
        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            SPEAKER_CACHE_BYTES,
            1024,
            Arc::new(TranscodeGate::new()),
            converter,
            Arc::new(|_| Some(1024 * 1024)),
        );
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let err = whole
            .get_or_wait(
                CacheKey::from_metadata("bad", &meta, target),
                src,
                target,
                "u1".to_owned(),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, WholeError::ConvertFailed(_)));
        let remaining_parts = std::fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .count();
        assert_eq!(remaining_parts, 0, "failed conversion must unlink .part");

        // Clear on already-missing file reports 0 unlinked
        let (cleared_files, cleared_bytes) = whole.clear().await;
        assert_eq!((cleared_files, cleared_bytes), (0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn startup_cleans_orphan_parts_and_keeps_finalized_files() {
        let dir = temp_dir("init");
        let cache_dir = dir.join("speaker-audio");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let orphan = cache_dir.join("abc.123.part");
        let kept = cache_dir.join("deadbeef.flac");
        std::fs::write(&orphan, b"partial").unwrap();
        std::fs::write(&kept, b"fLaCcomplete").unwrap();

        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            SPEAKER_CACHE_BYTES,
            MIN_DISK_HEADROOM_BYTES,
            Arc::new(TranscodeGate::new()),
            Arc::new(ScriptedConverter::new(b"fLaC".to_vec())),
            Arc::new(|_| Some(MIN_DISK_HEADROOM_BYTES * 2)),
        );
        let (files, bytes) = whole.usage().await;
        assert_eq!(files, 1);
        assert_eq!(bytes, 12);
        assert!(!orphan.exists());
        assert!(kept.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn disk_full_refusal_stops_before_spawning() {
        let dir = temp_dir("diskfull");
        let (src, meta) = dummy_source(&dir, "track.opus");
        let converter = Arc::new(ScriptedConverter::new(b"fLaC1234".to_vec()));
        let whole = WholeFiles::with_converter(
            dir.join("speaker-audio"),
            SPEAKER_CACHE_BYTES,
            MIN_DISK_HEADROOM_BYTES,
            Arc::new(TranscodeGate::new()),
            converter.clone(),
            Arc::new(|_| Some(MIN_DISK_HEADROOM_BYTES - 1)),
        );
        let target = Target::up_to_48k(Some(48_000), None, false, 24);
        let key = CacheKey::from_metadata("t1", &meta, target);
        let err = whole
            .get_or_wait(key, src, target, "u1".to_owned(), Duration::from_secs(2))
            .await
            .unwrap_err();
        assert_eq!(err, WholeError::DiskFull);
        assert_eq!(converter.calls.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn watch_dedupe_runs_one_conversion_and_protects_pinned_and_part_files() {
        let dir = temp_dir("dedupe");
        let (src1, meta1) = dummy_source(&dir, "t1.opus");
        let (src2, meta2) = dummy_source(&dir, "t2.opus");
        let notify = Arc::new(tokio::sync::Notify::new());
        let converter = Arc::new(ScriptedConverter {
            calls: AtomicUsize::new(0),
            payload: vec![b'F'; 100],
            gate: Some(notify.clone()),
            fail: false,
        });
        let whole = WholeFiles::with_converter(
            dir.join("speaker-audio"),
            150, // tightly fits 1 file so a 2nd triggers eviction
            1024,
            Arc::new(TranscodeGate::new()),
            converter.clone(),
            Arc::new(|_| Some(1024 * 1024)),
        );
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let key1 = CacheKey::from_metadata("t1", &meta1, target);

        let w1 = whole.clone();
        let w2 = whole.clone();
        let k1a = key1.clone();
        let k1b = key1.clone();
        let s1a = src1.clone();
        let s1b = src1.clone();

        let h1 = tokio::spawn(async move {
            w1.get_or_wait(k1a, s1a, target, "u1".to_owned(), Duration::from_secs(5))
                .await
        });
        let h2 = tokio::spawn(async move {
            w2.get_or_wait(k1b, s1b, target, "u1".to_owned(), Duration::from_secs(5))
                .await
        });

        // Wait until the single conversion has started, then release it.
        while converter.calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        notify.notify_waiters();

        let p1 = h1.await.unwrap().expect("waiter 1 succeeds");
        let p2 = h2.await.unwrap().expect("waiter 2 succeeds");
        assert_eq!(converter.calls.load(Ordering::SeqCst), 1);
        assert_eq!(p1.size(), 100);
        assert_eq!(p2.size(), 100);

        // Clearing while p1/p2 are pinned leaves the pinned file intact.
        let (cleared, _) = whole.clear().await;
        assert_eq!(cleared, 0);
        assert!(p1.path().exists());

        // Dropping both pins allows clear() to reclaim it.
        drop(p1);
        drop(p2);
        let (cleared, bytes) = whole.clear().await;
        assert_eq!(cleared, 1);
        assert_eq!(bytes, 100);

        // Verify second track also converts cleanly once gate is released.
        let key2 = CacheKey::from_metadata("t2", &meta2, target);
        let w3 = whole.clone();
        let h3 = tokio::spawn(async move {
            w3.get_or_wait(key2, src2, target, "u1".to_owned(), Duration::from_secs(5))
                .await
        });
        while converter.calls.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
        notify.notify_waiters();
        let p3 = h3.await.unwrap().expect("second track succeeds");
        assert_eq!(p3.size(), 100);
        drop(p3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn finish_ok_keeps_pinned_file_and_larger_second_entry_under_budget() {
        let dir = temp_dir("pinnedpressure");
        let cache_dir = dir.join("speaker-audio");
        let (src1, meta1) = dummy_source(&dir, "p1.opus");
        let (src2, meta2) = dummy_source(&dir, "p2.opus");
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let converter = Arc::new(SparseConverter::new([100, 150]));
        // Large enough for the pinned file plus a 48 MiB reservation.
        let max_bytes = DEFAULT_RESERVE_BYTES + 1_000;
        let free = max_bytes * 4;
        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            max_bytes,
            1024,
            Arc::new(TranscodeGate::new()),
            converter.clone(),
            Arc::new(move |_| Some(free)),
        );
        let pin1 = whole
            .get_or_wait(
                CacheKey::from_metadata("t1", &meta1, target),
                src1,
                target,
                "u1".to_owned(),
                Duration::from_secs(5),
            )
            .await
            .expect("first file fits");
        assert_eq!(pin1.size(), 100);
        assert!(pin1.path().exists());

        let pin2 = whole
            .get_or_wait(
                CacheKey::from_metadata("t2", &meta2, target),
                src2,
                target,
                "u1".to_owned(),
                Duration::from_secs(5),
            )
            .await
            .expect("larger second file survives handoff");
        assert_eq!(pin2.size(), 150);
        assert!(pin2.path().exists());
        assert!(pin1.path().exists(), "pinned file must not be evicted");
        assert_ne!(pin1.path(), pin2.path());
        assert_eq!(whole.usage().await, (2, 250));
        assert_eq!(whole.state_counts(), (0, 0));
        drop(pin1);
        drop(pin2);
        let (files, bytes) = whole.clear().await;
        assert_eq!((files, bytes), (2, 250));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn finish_ok_rejects_oversize_output_and_unlinks_part() {
        let dir = temp_dir("oversize");
        let cache_dir = dir.join("speaker-audio");
        let (src, meta) = dummy_source(&dir, "big.opus");
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let converter = Arc::new(ScriptedConverter::new(vec![b'F'; 150]));
        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            120,
            1024,
            Arc::new(TranscodeGate::new()),
            converter,
            Arc::new(|_| Some(1024 * 1024)),
        );
        let err = whole
            .get_or_wait(
                CacheKey::from_metadata("big", &meta, target),
                src,
                target,
                "u1".to_owned(),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert_eq!(err, WholeError::CacheFull);
        assert_eq!(whole.usage().await, (0, 0));
        assert_eq!(whole.state_counts(), (0, 0));
        let leftovers: Vec<String> = std::fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            leftovers
                .iter()
                .all(|name| !name.ends_with(".part") && !name.ends_with(".flac")),
            "rejected output must be unlinked: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn finish_ok_rejects_pinned_plus_output_over_budget_and_unlinks() {
        let dir = temp_dir("pinnedreject");
        let cache_dir = dir.join("speaker-audio");
        let (src1, meta1) = dummy_source(&dir, "p1.opus");
        let (src2, meta2) = dummy_source(&dir, "p2.opus");
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let max_bytes = DEFAULT_RESERVE_BYTES * 2;
        let converter = Arc::new(SparseConverter::new([
            DEFAULT_RESERVE_BYTES - 8 * 1024 * 1024,
            DEFAULT_RESERVE_BYTES + 12 * 1024 * 1024,
        ]));
        let free = max_bytes * 4;
        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            max_bytes,
            1024,
            Arc::new(TranscodeGate::new()),
            converter,
            Arc::new(move |_| Some(free)),
        );
        let pin1 = whole
            .get_or_wait(
                CacheKey::from_metadata("t1", &meta1, target),
                src1,
                target,
                "u1".to_owned(),
                Duration::from_secs(5),
            )
            .await
            .expect("pinned file fits");
        let pinned_size = pin1.size();
        let err = whole
            .get_or_wait(
                CacheKey::from_metadata("t2", &meta2, target),
                src2,
                target,
                "u1".to_owned(),
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
        assert_eq!(err, WholeError::CacheFull);
        assert!(pin1.path().exists(), "pinned file must survive rejection");
        assert_eq!(whole.usage().await, (1, pinned_size));
        assert_eq!(whole.state_counts(), (0, 0));
        let leftovers = std::fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            leftovers
                .iter()
                .filter(|name| name.ends_with(".part") || name.ends_with(".flac"))
                .count(),
            1,
            "rejected output must be unlinked: {leftovers:?}"
        );
        drop(pin1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelled_start_or_join_releases_reservation_and_in_flight() {
        let dir = temp_dir("cancelclean");
        let cache_dir = dir.join("speaker-audio");
        let (src1, meta1) = dummy_source(&dir, "c1.opus");
        let (src2, meta2) = dummy_source(&dir, "c2.opus");
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let converter = Arc::new(ScriptedConverter::new(vec![b'F'; 100]));
        let gate = Arc::new(tokio::sync::Notify::new());
        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            150,
            1024,
            Arc::new(TranscodeGate::new()),
            converter,
            Arc::new(|_| Some(1024 * 1024)),
        );
        let pin1 = whole
            .get_or_wait(
                CacheKey::from_metadata("t1", &meta1, target),
                src1,
                target,
                "u1".to_owned(),
                Duration::from_secs(2),
            )
            .await
            .expect("first file");
        let evicted_path = pin1.path().to_path_buf();
        drop(pin1);
        crate::test_support::set_unlink_gate(Some((evicted_path, Arc::clone(&gate))));

        let w2 = whole.clone();
        let task = tokio::spawn(async move {
            w2.get_or_wait(
                CacheKey::from_metadata("t2", &meta2, target),
                src2,
                target,
                "u1".to_owned(),
                Duration::from_secs(5),
            )
            .await
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let (reserved, in_flight) = whole.state_counts();
            if reserved > 0 && in_flight == 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "conversion never reached eviction wait"
            );
            tokio::task::yield_now().await;
        }
        task.abort();
        let _ = task.await;
        crate::test_support::set_unlink_gate(None);
        assert_eq!(whole.state_counts(), (0, 0));
        let parts = std::fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
            .count();
        assert_eq!(parts, 0, "cancelled conversion must not leave .part files");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn get_or_wait_retries_stale_closed_in_flight_channel() {
        let dir = temp_dir("staleretry");
        let cache_dir = dir.join("speaker-audio");
        let (src, meta) = dummy_source(&dir, "stale.opus");
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let converter = Arc::new(ScriptedConverter::new(vec![b'F'; 64]));
        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            1024,
            1024,
            Arc::new(TranscodeGate::new()),
            converter.clone(),
            Arc::new(|_| Some(1024 * 1024)),
        );
        whole.ensure_initialized().await;
        let key = CacheKey::from_metadata("stale", &meta, target);
        let (tx, rx) = watch::channel(PrepStatus::Running);
        drop(tx);
        {
            let mut state = whole.lock_state();
            state.in_flight.insert(
                key.hex_id(),
                InFlightEntry {
                    rx,
                    part_path: cache_dir.join("stale.part"),
                },
            );
        }
        let pin = whole
            .get_or_wait(key, src, target, "u1".to_owned(), Duration::from_secs(2))
            .await
            .expect("retry after stale channel");
        assert_eq!(pin.size(), 64);
        assert_eq!(converter.calls.load(Ordering::SeqCst), 1);
        assert_eq!(whole.state_counts(), (0, 0));
        drop(pin);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn clear_removes_missing_indexed_file_without_counting_it() {
        let dir = temp_dir("clearmissing");
        let cache_dir = dir.join("speaker-audio");
        let (src, meta) = dummy_source(&dir, "gone.opus");
        let target = Target {
            sample_rate: 48_000,
            bit_depth: 16,
        };
        let whole = WholeFiles::with_converter(
            cache_dir,
            1024,
            1024,
            Arc::new(TranscodeGate::new()),
            Arc::new(ScriptedConverter::new(vec![b'F'; 32])),
            Arc::new(|_| Some(1024 * 1024)),
        );
        let pin = whole
            .get_or_wait(
                CacheKey::from_metadata("gone", &meta, target),
                src,
                target,
                "u1".to_owned(),
                Duration::from_secs(2),
            )
            .await
            .expect("cached");
        let path = pin.path().to_path_buf();
        drop(pin);
        std::fs::remove_file(&path).expect("delete indexed file");
        assert_eq!(whole.clear().await, (0, 0));
        assert_eq!(whole.usage().await, (0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn startup_preserves_relative_mtime_lru_order_for_old_files() {
        let dir = temp_dir("oldmtime");
        let cache_dir = dir.join("speaker-audio");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let now = std::time::SystemTime::now();
        for (name, days_ago) in [("old", 30u64), ("mid", 20), ("new", 10)] {
            let path = cache_dir.join(format!("{name}.flac"));
            std::fs::write(&path, b"0123456789").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(now - Duration::from_secs(days_ago * 86_400))
                .unwrap();
        }
        let whole = WholeFiles::with_converter(
            cache_dir.clone(),
            10,
            1024,
            Arc::new(TranscodeGate::new()),
            Arc::new(ScriptedConverter::new(b"fLaC".to_vec())),
            Arc::new(|_| Some(1024 * 1024)),
        );
        assert_eq!(whole.usage().await, (1, 10));
        assert!(cache_dir.join("new.flac").exists());
        assert!(!cache_dir.join("old.flac").exists());
        assert!(!cache_dir.join("mid.flac").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
