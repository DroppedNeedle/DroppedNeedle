//! AcoustID audio fingerprinting source and local chromaprint worker pool bridge.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;

use super::super::models::LocalTrackFacts;
use super::super::sqlite::SqliteIdentifyStore;
use crate::scan::coordinator::{ResolverSource as _, SharedResolver};
use crate::scan::pool::BlockingPool;
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
use droppedneedle_providers::acoustid::{
    AcoustIdClient, AcoustIdEvidence, BatchLookupOutcome, BatchMatch, BatchQuery,
};
use droppedneedle_providers::{
    CacheKey, Fetched, Policy, ProviderCacheStore, RequestPriority, Source,
};

/// Cache schema tag for AcoustID batch lookup answers (`meta=recordings releaseids`).
const BATCH_META_VERSION: &str = "recordings_releaseids_v1";

/// Whether AcoustID lookups can run right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcoustIdKeyState {
    /// An API key is configured and the client is not resting after failures.
    Ready,
    /// No AcoustID API key is configured.
    NoKey,
    /// Settings could not be read or AcoustID is resting after failures:
    /// callers must wait rather than treating AcoustID as unconfigured.
    Wait,
}

/// What AcoustID heard, per local track id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioMatches {
    pub recordings: HashMap<String, Vec<String>>,
    pub releases: HashMap<String, Vec<String>>,
}

/// AcoustID's answer could not be had. Never the same as hearing nothing:
/// the work that asked waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcoustIdUnavailable {
    /// It was down, resting or asked for a pause: it ends by itself.
    Unreachable,
    /// It answered with an error code other than a refused key or an
    /// unreadable print, which may never change.
    Refused,
    /// The library settings holding its key do not read.
    SettingsUnreadable,
}

impl AcoustIdUnavailable {
    /// Whether waiting has a limit: an answer that may never change must
    /// not hold a download's slot for ever.
    #[must_use]
    pub fn may_never_end(self) -> bool {
        self == Self::Refused
    }
}

impl std::fmt::Display for AcoustIdUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unreachable => "AcoustID could not be reached",
            Self::Refused => "AcoustID answered with an error",
            Self::SettingsUnreadable => "The library settings could not be read",
        })
    }
}

impl From<droppedneedle_providers::acoustid::Unanswered> for AcoustIdUnavailable {
    fn from(why: droppedneedle_providers::acoustid::Unanswered) -> Self {
        use droppedneedle_providers::acoustid::Unanswered;
        match why {
            Unanswered::Code(_) => Self::Refused,
            Unanswered::Paused | Unanswered::Failed => Self::Unreachable,
        }
    }
}

/// What AcoustID heard in each file, by the caller's id.
pub type HeardFiles = Result<HashMap<String, Vec<String>>, AcoustIdUnavailable>;

/// What AcoustID heard in one file: all candidate recording MBIDs plus
/// the highest-scoring match's title/artist/score for held-file triage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeardAudio {
    pub recording_ids: Vec<String>,
    pub top_evidence: Option<AcoustIdEvidence>,
}

#[derive(Clone)]
enum StopKind {
    Never,
    Check(Arc<dyn Fn() -> bool + Send + Sync>),
}

/// Blocking check consulted between files while fingerprinting (for example,
/// whether a library scan started) so background work yields promptly.
#[derive(Clone)]
pub struct StopCheck(StopKind);

impl StopCheck {
    /// A check that never requests a stop.
    #[must_use]
    pub fn never() -> Self {
        Self(StopKind::Never)
    }

    /// Build a stop check from a blocking predicate.
    #[must_use]
    pub fn new(check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(StopKind::Check(Arc::new(check)))
    }

    /// Evaluate the blocking predicate synchronously.
    #[must_use]
    pub fn should_stop(&self) -> bool {
        match &self.0 {
            StopKind::Never => false,
            StopKind::Check(check) => check(),
        }
    }

    /// Evaluate the predicate off the async runtime when active.
    async fn triggered(&self) -> bool {
        let StopKind::Check(check) = &self.0 else {
            return false;
        };
        let check = Arc::clone(check);
        tokio::task::spawn_blocking(move || check())
            .await
            .unwrap_or(true)
    }
}

/// Detailed AcoustID answers per file, carrying candidate recording IDs
/// and top-match heard evidence from the same single batch lookup.
pub type HeardFilesDetailed = Result<HashMap<String, HeardAudio>, AcoustIdUnavailable>;

/// Full AcoustID batch match answers per file, carrying per-recording scores,
/// metadata, and release IDs from the shared cached batch lookup.
pub type HeardFilesFull = Result<HashMap<String, BatchMatch>, AcoustIdUnavailable>;

pub trait FingerprintSource: Send + Sync {
    /// Print and look up the given tracks. A track it could not print, or
    /// that AcoustID does not know, is simply absent. No key, or one
    /// AcoustID refuses, hears nothing.
    fn identify<'a>(
        &'a self,
        tracks: &'a [LocalTrackFacts],
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>>;

    /// Print and look up files outside the library (a download being
    /// imported), keyed by the caller's ids: the recordings heard in each.
    /// Nothing is kept. Answers as [`Self::identify`] does.
    fn identify_files<'a>(
        &'a self,
        _files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    /// Like [`Self::identify_files`], also carrying the top match's title,
    /// artist, and score from the same AcoustID response for held-file triage.
    fn identify_files_detailed<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(async move {
            Ok(self
                .identify_files(files, priority)
                .await?
                .into_iter()
                .map(|(id, recording_ids)| {
                    (
                        id,
                        HeardAudio {
                            recording_ids,
                            top_evidence: None,
                        },
                    )
                })
                .collect())
        })
    }

    /// Like [`Self::identify_files`], but the releases the heard
    /// recordings appear on, for identifying an album nobody named.
    fn identify_file_releases<'a>(
        &'a self,
        _files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    /// True when an AcoustID API key is configured and lookups can run.
    fn is_configured(&self) -> bool {
        false
    }

    /// Tri-state readiness of AcoustID: `Ready`, `NoKey`, or `Wait` (when
    /// resting after failures or settings are unreadable).
    fn key_state(&self) -> AcoustIdKeyState {
        if self.is_configured() {
            AcoustIdKeyState::Ready
        } else {
            AcoustIdKeyState::NoKey
        }
    }

    /// Print and look up files outside the library, returning full
    /// [`BatchMatch`] answers (including per-recording scores and metadata),
    /// checking `cancel` and blocking `stop` between files so scans and
    /// shutdowns yield promptly.
    fn identify_files_full<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
        _cancel: &'a CancellationToken,
        _stop: &'a StopCheck,
    ) -> BoxFuture<'a, HeardFilesFull> {
        Box::pin(async move {
            Ok(self
                .identify_files_detailed(files, priority)
                .await?
                .into_iter()
                .map(|(id, heard)| {
                    (
                        id,
                        BatchMatch {
                            recording_ids: heard.recording_ids,
                            release_ids: Vec::new(),
                            top_evidence: heard.top_evidence,
                            recordings: Vec::new(),
                        },
                    )
                })
                .collect())
        })
    }

    /// Look up pre-computed Chromaprint fingerprints (produced during a
    /// single-pass landing decode) without decoding the files a second time.
    fn lookup_fingerprints_detailed<'a>(
        &'a self,
        _prints: &'a [(String, crate::tags::Fingerprint)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(async { Ok(HashMap::new()) })
    }
}

/// No fingerprinting (tests, and wiring without a pool).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFingerprints;

impl FingerprintSource for NoFingerprints {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [LocalTrackFacts],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(async { Ok(AudioMatches::default()) })
    }
}

/// Cached AcoustID lookup outcome mapped back to caller print indices.
#[derive(Debug, Default)]
struct CachedBatchAnswer {
    matches: HashMap<usize, BatchMatch>,
    answered: HashSet<usize>,
}

/// Shared outcome for one in-flight uncached AcoustID fingerprint key so
/// concurrent callers coalesce onto a single outbound batch POST.
#[derive(Debug, Clone)]
enum InFlightAnswer {
    Found(BatchMatch),
    Missing,
    Omitted,
    NoKeyOrRefused,
    Unavailable(AcoustIdUnavailable),
}

pub(crate) struct InFlightSlot {
    rx: watch::Receiver<Option<InFlightAnswer>>,
    pub(crate) waiters: usize,
}

type InFlightMap = HashMap<String, InFlightSlot>;

/// Removes claimed keys from the in-flight table on drop (including early
/// cancellation), dropping any unsent senders so followers retry cleanly.
struct InFlightGuard {
    table: Arc<Mutex<InFlightMap>>,
    keys: Vec<String>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut map = self
            .table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for key in &self.keys {
            map.remove(key);
        }
    }
}

async fn stop_requested(cancel: Option<&CancellationToken>, stop: &StopCheck) -> bool {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return true;
    }
    stop.triggered().await
}

fn fingerprint_entry_id(duration_secs: u64, fingerprint: &str) -> String {
    let digest = Sha256::digest(fingerprint.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("{duration_secs}:{hex}")
}

fn acoustid_cache_key(entry_id: &str) -> CacheKey {
    CacheKey::new(Source::AcoustId, &["lookup", BATCH_META_VERSION, entry_id])
}

/// Chromaprint on the CPU pool plus batched AcoustID lookups, at the
/// caller's priority. Prints are kept per track and file revision, so a file is decoded once.
pub struct AcoustIdFingerprints {
    client: AcoustIdClient,
    cache: ProviderCacheStore,
    pub(crate) in_flight: Arc<Mutex<InFlightMap>>,
    pub(crate) follower_joined: Arc<tokio::sync::Notify>,
    library: Live<TypedLibrary>,
    roots: SharedResolver,
    pool: BlockingPool,
    store: Arc<SqliteIdentifyStore>,
}

impl AcoustIdFingerprints {
    /// Fingerprints with the AcoustID key in `library`, cached answers in
    /// `cache`, and the files under the live `roots`, read when a job needs
    /// them.
    pub fn new(
        client: AcoustIdClient,
        cache: ProviderCacheStore,
        library: Live<TypedLibrary>,
        roots: SharedResolver,
        pool: BlockingPool,
        store: Arc<SqliteIdentifyStore>,
    ) -> Self {
        Self {
            client,
            cache,
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            follower_joined: Arc::new(tokio::sync::Notify::new()),
            library,
            roots,
            pool,
            store,
        }
    }

    /// Look up `(fingerprint, duration_secs)` pairs through `ProviderCacheStore`
    /// first, coalescing concurrent uncached lookups per key while keeping
    /// uncached prints batched into a single AcoustID POST. Never writes
    /// negative cache rows on `NoKey`, `KeyRefused`, omitted/`INVALID_FINGERPRINT`
    /// entries, or transport/provider errors, and preserves already-cached hits
    /// if the outbound call returns `NoKey` or `KeyRefused`.
    async fn lookup_cached_prints(
        &self,
        key: &str,
        user: &str,
        prints: &[(&str, u32)],
        priority: RequestPriority,
    ) -> Result<CachedBatchAnswer, AcoustIdUnavailable> {
        if prints.is_empty() {
            return Ok(CachedBatchAnswer::default());
        }
        let mut entry_ids: Vec<String> = Vec::with_capacity(prints.len());
        let mut unique_ids: Vec<String> = Vec::new();
        let mut by_entry: HashMap<String, (&str, u64)> = HashMap::new();
        for &(fingerprint, seconds) in prints {
            let duration_secs = u64::from(seconds);
            let entry_id = fingerprint_entry_id(duration_secs, fingerprint);
            if by_entry
                .insert(entry_id.clone(), (fingerprint, duration_secs))
                .is_none()
            {
                unique_ids.push(entry_id.clone());
            }
            entry_ids.push(entry_id);
        }
        let (mut by_id, mut pending_ids) = self
            .cache
            .held_each::<BatchMatch>(&unique_ids, acoustid_cache_key)
            .await;
        let pending_set: HashSet<&str> = pending_ids.iter().map(String::as_str).collect();
        let mut answered_ids: HashSet<String> = unique_ids
            .iter()
            .filter(|id| !pending_set.contains(id.as_str()))
            .cloned()
            .collect();

        while !pending_ids.is_empty() {
            // Atomically claim every unclaimed key and subscribe to already
            // in-flight keys under one short lock (strict DAG order: never deadlocks).
            let mut mine: Vec<(String, watch::Sender<Option<InFlightAnswer>>)> = Vec::new();
            let mut wait_for: Vec<(String, watch::Receiver<Option<InFlightAnswer>>)> = Vec::new();
            {
                let mut map = self
                    .in_flight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for id in pending_ids.drain(..) {
                    if let Some(slot) = map.get_mut(&id) {
                        slot.waiters += 1;
                        self.follower_joined.notify_waiters();
                        wait_for.push((id, slot.rx.clone()));
                    } else {
                        let (tx, rx) = watch::channel(None);
                        map.insert(id.clone(), InFlightSlot { rx, waiters: 0 });
                        mine.push((id, tx));
                    }
                }
            }

            if !mine.is_empty() {
                let guard = InFlightGuard {
                    table: Arc::clone(&self.in_flight),
                    keys: mine.iter().map(|(id, _)| id.clone()).collect(),
                };
                let queries: Vec<BatchQuery<'_>> = mine
                    .iter()
                    .filter_map(|(id, _)| {
                        let &(fingerprint, duration_secs) = by_entry.get(id)?;
                        Some(BatchQuery {
                            fingerprint,
                            duration_secs,
                        })
                    })
                    .collect();
                let outcome = self
                    .client
                    .lookup_batch(key, user, &queries, priority)
                    .await;
                match outcome {
                    Ok(BatchLookupOutcome::Answered(found)) => {
                        for (index, (entry_id, tx)) in mine.iter().enumerate() {
                            let Some(matched) = found.get(&index) else {
                                let _ = tx.send(Some(InFlightAnswer::Omitted));
                                continue;
                            };
                            answered_ids.insert(entry_id.clone());
                            let cache_key = acoustid_cache_key(entry_id);
                            let has_match = !matched.recording_ids.is_empty()
                                || !matched.release_ids.is_empty()
                                || !matched.recordings.is_empty();
                            if has_match {
                                self.cache.keep(
                                    &cache_key,
                                    Policy::ACOUSTID,
                                    &Fetched::Found(matched),
                                );
                                by_id.insert(entry_id.clone(), matched.clone());
                                let _ = tx.send(Some(InFlightAnswer::Found(matched.clone())));
                            } else {
                                self.cache.keep(
                                    &cache_key,
                                    Policy::ACOUSTID,
                                    &Fetched::<BatchMatch>::Missing,
                                );
                                let _ = tx.send(Some(InFlightAnswer::Missing));
                            }
                        }
                    }
                    Ok(BatchLookupOutcome::NoKey | BatchLookupOutcome::KeyRefused) => {
                        // Preserve any already-cached hits in `by_id` / `answered_ids`;
                        // never poison uncached keys.
                        for (_, tx) in &mine {
                            let _ = tx.send(Some(InFlightAnswer::NoKeyOrRefused));
                        }
                    }
                    Err(why) => {
                        tracing::info!(?why, "AcoustID did not answer; the lookup waits");
                        let unavailable = AcoustIdUnavailable::from(why);
                        for (_, tx) in &mine {
                            let _ = tx.send(Some(InFlightAnswer::Unavailable(unavailable)));
                        }
                        drop(guard);
                        return Err(unavailable);
                    }
                }
                drop(guard);
            }

            let mut retry_cancelled: Vec<String> = Vec::new();
            for (entry_id, mut rx) in wait_for {
                let answer = loop {
                    if let Some(ans) = rx.borrow().clone() {
                        break Some(ans);
                    }
                    if rx.changed().await.is_err() {
                        break rx.borrow().clone();
                    }
                };
                match answer {
                    Some(InFlightAnswer::Found(matched)) => {
                        answered_ids.insert(entry_id.clone());
                        by_id.insert(entry_id, matched);
                    }
                    Some(InFlightAnswer::Missing) => {
                        answered_ids.insert(entry_id);
                    }
                    Some(InFlightAnswer::Omitted | InFlightAnswer::NoKeyOrRefused) => {}
                    Some(InFlightAnswer::Unavailable(why)) => return Err(why),
                    None => retry_cancelled.push(entry_id),
                }
            }
            if !retry_cancelled.is_empty() {
                let (cached_now, still_uncached) = self
                    .cache
                    .held_each::<BatchMatch>(&retry_cancelled, acoustid_cache_key)
                    .await;
                let still_set: HashSet<&str> = still_uncached.iter().map(String::as_str).collect();
                for id in &retry_cancelled {
                    if !still_set.contains(id.as_str()) {
                        answered_ids.insert(id.clone());
                    }
                }
                by_id.extend(cached_now);
                pending_ids = still_uncached;
            }
        }
        let mut result = CachedBatchAnswer::default();
        for (index, entry_id) in entry_ids.iter().enumerate() {
            if answered_ids.contains(entry_id) {
                result.answered.insert(index);
            }
            if let Some(matched) = by_id.get(entry_id) {
                result.matches.insert(index, matched.clone());
            }
        }
        Ok(result)
    }

    /// The AcoustID application key and the user key (blank when not set)
    /// to look up with, read per job so a change applies without a
    /// restart. `None` means fingerprinting is off. Settings that
    /// do not read, or AcoustID resting after an outage, wait before any
    /// audio is decoded.
    fn lookup_key(&self) -> Result<Option<(String, String)>, AcoustIdUnavailable> {
        let settings = self
            .library
            .read()
            .ok_or(AcoustIdUnavailable::SettingsUnreadable)?;
        let key = settings.acoustid_api_key.expose().trim().to_owned();
        if key.is_empty() {
            return Ok(None);
        }
        if self.client.resting_after_failures() {
            return Err(AcoustIdUnavailable::Unreachable);
        }
        let user = settings.acoustid_user_key.expose().trim().to_owned();
        Ok(Some((key, user)))
    }

    async fn identify_tracks(
        &self,
        tracks: &[LocalTrackFacts],
        priority: RequestPriority,
    ) -> Result<AudioMatches, AcoustIdUnavailable> {
        let Some((key, user)) = self.lookup_key()? else {
            return Ok(AudioMatches::default());
        };
        // Prints already taken for these exact files come from the store.
        let wanted: Vec<(String, String)> = tracks
            .iter()
            .map(|track| (track.local_track_id.clone(), track.stat_revision.clone()))
            .collect();
        let store = self.store.clone();
        // A print that cannot be read is logged and the file decoded
        // again: that gives the same print.
        let stored: HashMap<String, (String, u32)> = tokio::task::spawn_blocking(move || {
            wanted
                .into_iter()
                .filter_map(|(id, revision)| match store.fingerprint(&id, &revision) {
                    Ok(print) => Some((id, print?)),
                    Err(error) => {
                        tracing::warn!(%error, track_id = id, "stored fingerprint unreadable");
                        None
                    }
                })
                .collect()
        })
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "reading stored fingerprints failed");
            HashMap::new()
        });
        let registry = self.roots.resolver().registry().clone();
        let jobs: Vec<PrintJob> = tracks
            .iter()
            .filter(|track| !stored.contains_key(&track.local_track_id))
            .filter_map(|track| {
                let root = registry.resolve(&track.root_id)?;
                Some((
                    track.local_track_id.clone(),
                    root.path.clone(),
                    root.path.join(&track.relative_path),
                ))
            })
            .collect();
        let mut prints: Vec<(String, String, u32)> = stored
            .into_iter()
            .map(|(id, (print, seconds))| (id, print, seconds))
            .collect();
        let already_kept = prints.len();
        prints.extend(self.print(jobs).await);
        let query_prints: Vec<(&str, u32)> = prints
            .iter()
            .map(|(_, print, seconds)| (print.as_str(), *seconds))
            .collect();
        let lookup = self
            .lookup_cached_prints(&key, &user, &query_prints, priority)
            .await;
        let revisions: HashMap<String, String> = tracks
            .iter()
            .map(|track| (track.local_track_id.clone(), track.stat_revision.clone()))
            .collect();
        let found = match lookup {
            Ok(found) => found,
            Err(why) => {
                self.keep_unasked(&prints[already_kept..], &revisions).await;
                return Err(why);
            }
        };
        let mut matches = AudioMatches::default();
        for (index, heard) in &found.matches {
            let Some((id, _, _)) = prints.get(*index) else {
                continue;
            };
            if !heard.recording_ids.is_empty() {
                matches
                    .recordings
                    .insert(id.clone(), heard.recording_ids.clone());
            }
            if !heard.release_ids.is_empty() {
                matches
                    .releases
                    .insert(id.clone(), heard.release_ids.clone());
            }
        }
        // Keep every print the lookup answered for, matched or not.
        let keep: Vec<(String, String, String, u32, bool)> = found
            .answered
            .iter()
            .filter_map(|index| {
                let (id, print, seconds) = prints.get(*index)?;
                let revision = revisions.get(id)?.clone();
                let matched = matches.recordings.contains_key(id);
                Some((id.clone(), revision, print.clone(), *seconds, matched))
            })
            .collect();
        let store = self.store.clone();
        let kept = tokio::task::spawn_blocking(move || {
            for (id, revision, print, seconds, matched) in keep {
                if let Err(error) = store.save_fingerprint(&id, &revision, &print, seconds, matched)
                {
                    tracing::warn!(%error, track_id = id, "fingerprint not kept");
                }
            }
        })
        .await;
        if let Err(error) = kept {
            tracing::warn!(%error, "keeping fingerprints failed");
        }
        Ok(matches)
    }

    /// Keep prints AcoustID did not answer for, so the retry does not
    /// decode the audio again.
    async fn keep_unasked(
        &self,
        prints: &[(String, String, u32)],
        revisions: &HashMap<String, String>,
    ) {
        let keep: Vec<(String, String, String, u32)> = prints
            .iter()
            .filter_map(|(id, print, seconds)| {
                let revision = revisions.get(id)?.clone();
                Some((id.clone(), revision, print.clone(), *seconds))
            })
            .collect();
        let store = self.store.clone();
        let kept = tokio::task::spawn_blocking(move || {
            for (id, revision, print, seconds) in keep {
                if let Err(error) = store.keep_fingerprint(&id, &revision, &print, seconds) {
                    tracing::warn!(%error, track_id = id, "fingerprint not kept");
                }
            }
        })
        .await;
        if let Err(error) = kept {
            tracing::warn!(%error, "keeping fingerprints failed");
        }
    }
}

/// A file to print: caller id, the folder it is read beneath, its path.
type PrintJob = (String, PathBuf, PathBuf);

impl AcoustIdFingerprints {
    /// Chromaprint each file on the CPU pool: (id, print, seconds).
    async fn print(&self, jobs: Vec<PrintJob>) -> Vec<(String, String, u32)> {
        let printed = futures_util::future::join_all(jobs.into_iter().map(|(id, root, path)| {
            let pool = self.pool.clone();
            async move {
                let result = pool
                    .run(move || {
                        crate::tags::generate_fingerprint(crate::tags::TrackFile::new(&root, &path))
                    })
                    .await;
                (id, result)
            }
        }))
        .await;
        let mut prints = Vec::new();
        for (id, result) in printed {
            match result {
                // AcoustID cannot read a print of no items, whatever the wait.
                Ok(Ok(print)) if print.duration_seconds > 0 && print.raw_items > 0 => {
                    prints.push((id, print.fingerprint, print.duration_seconds));
                }
                Ok(Ok(_)) => tracing::debug!(track = id, "audio too short to fingerprint"),
                Ok(Err(error)) => tracing::info!(track = id, %error, "fingerprint failed"),
                Err(error) => tracing::warn!(track = id, %error, "fingerprint job failed"),
            }
        }
        prints
    }

    /// Chromaprint files sequentially on the CPU pool, stopping immediately
    /// when `cancel` or blocking `stop` triggers so scans and shutdowns never
    /// wait on a whole queued batch.
    async fn print_cancellable(
        &self,
        jobs: Vec<PrintJob>,
        cancel: &CancellationToken,
        stop: &StopCheck,
    ) -> Vec<(String, String, u32)> {
        let mut prints = Vec::with_capacity(jobs.len());
        for (id, root, path) in jobs {
            if stop_requested(Some(cancel), stop).await {
                break;
            }
            let result = self
                .pool
                .run(move || {
                    crate::tags::generate_fingerprint(crate::tags::TrackFile::new(&root, &path))
                })
                .await;
            match result {
                Ok(Ok(print)) if print.duration_seconds > 0 && print.raw_items > 0 => {
                    prints.push((id, print.fingerprint, print.duration_seconds));
                }
                Ok(Ok(_)) => tracing::debug!(track = id, "audio too short to fingerprint"),
                Ok(Err(error)) => tracing::info!(track = id, %error, "fingerprint failed"),
                Err(error) => tracing::warn!(track = id, %error, "fingerprint job failed"),
            }
        }
        prints
    }

    async fn identify_paths(
        &self,
        files: &[(String, PathBuf)],
        priority: RequestPriority,
    ) -> HeardFiles {
        let never = StopCheck::never();
        Ok(self
            .heard_in_paths(files, priority, None, &never)
            .await?
            .into_iter()
            .filter_map(|(id, heard)| {
                (!heard.recording_ids.is_empty()).then_some((id, heard.recording_ids))
            })
            .collect())
    }

    /// Print files outside the library and look them up, by caller id.
    /// They are not below a library folder: each is read beneath its own
    /// folder, as the landing that hands them over confines them.
    async fn heard_in_paths(
        &self,
        files: &[(String, PathBuf)],
        priority: RequestPriority,
        cancel: Option<&CancellationToken>,
        stop: &StopCheck,
    ) -> Result<HashMap<String, BatchMatch>, AcoustIdUnavailable> {
        if files.is_empty() {
            return Ok(HashMap::new());
        }
        let Some((key, user)) = self.lookup_key()? else {
            return Ok(HashMap::new());
        };
        let jobs = files
            .iter()
            .filter_map(|(id, path)| Some((id.clone(), path.parent()?.to_path_buf(), path.clone())))
            .collect();
        let prints = match cancel {
            Some(token) => self.print_cancellable(jobs, token, stop).await,
            None => self.print(jobs).await,
        };
        if stop_requested(cancel, stop).await {
            return Ok(HashMap::new());
        }
        let query_prints: Vec<(&str, u32)> = prints
            .iter()
            .map(|(_, print, seconds)| (print.as_str(), *seconds))
            .collect();
        let found = self
            .lookup_cached_prints(&key, &user, &query_prints, priority)
            .await?;
        Ok(found
            .matches
            .into_iter()
            .filter_map(|(index, heard)| {
                let (id, _, _) = prints.get(index)?;
                Some((id.clone(), heard))
            })
            .collect())
    }

    /// Look up already-computed Chromaprint fingerprints on AcoustID without
    /// re-decoding their audio files.
    async fn lookup_precomputed(
        &self,
        prints: &[(String, crate::tags::Fingerprint)],
        priority: RequestPriority,
    ) -> HeardFilesDetailed {
        if prints.is_empty() {
            return Ok(HashMap::new());
        }
        let Some((key, user)) = self.lookup_key()? else {
            return Ok(HashMap::new());
        };
        let valid: Vec<(&String, &str, u32)> = prints
            .iter()
            .filter_map(|(id, print)| {
                (print.duration_seconds > 0 && print.raw_items > 0).then_some((
                    id,
                    print.fingerprint.as_str(),
                    print.duration_seconds,
                ))
            })
            .collect();
        if valid.is_empty() {
            return Ok(HashMap::new());
        }
        let query_prints: Vec<(&str, u32)> = valid
            .iter()
            .map(|(_, print, seconds)| (*print, *seconds))
            .collect();
        let found = self
            .lookup_cached_prints(&key, &user, &query_prints, priority)
            .await?;
        Ok(found
            .matches
            .into_iter()
            .filter_map(|(index, heard)| {
                let (id, _, _) = valid.get(index)?;
                (!heard.recording_ids.is_empty()).then_some((
                    (*id).clone(),
                    HeardAudio {
                        recording_ids: heard.recording_ids,
                        top_evidence: heard.top_evidence,
                    },
                ))
            })
            .collect())
    }
}

impl FingerprintSource for AcoustIdFingerprints {
    fn identify<'a>(
        &'a self,
        tracks: &'a [LocalTrackFacts],
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(self.identify_tracks(tracks, priority))
    }

    fn identify_files<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(self.identify_paths(files, priority))
    }

    fn identify_files_detailed<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(async move {
            let never = StopCheck::never();
            Ok(self
                .heard_in_paths(files, priority, None, &never)
                .await?
                .into_iter()
                .filter_map(|(id, heard)| {
                    (!heard.recording_ids.is_empty()).then_some((
                        id,
                        HeardAudio {
                            recording_ids: heard.recording_ids,
                            top_evidence: heard.top_evidence,
                        },
                    ))
                })
                .collect())
        })
    }

    fn identify_file_releases<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async move {
            let never = StopCheck::never();
            Ok(self
                .heard_in_paths(files, priority, None, &never)
                .await?
                .into_iter()
                .filter_map(|(id, heard)| {
                    (!heard.release_ids.is_empty()).then_some((id, heard.release_ids))
                })
                .collect())
        })
    }

    fn identify_files_full<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
        cancel: &'a CancellationToken,
        stop: &'a StopCheck,
    ) -> BoxFuture<'a, HeardFilesFull> {
        Box::pin(self.heard_in_paths(files, priority, Some(cancel), stop))
    }

    fn is_configured(&self) -> bool {
        self.key_state() == AcoustIdKeyState::Ready
    }

    fn key_state(&self) -> AcoustIdKeyState {
        match self.lookup_key() {
            Ok(Some(_)) => AcoustIdKeyState::Ready,
            Ok(None) => AcoustIdKeyState::NoKey,
            Err(_) => AcoustIdKeyState::Wait,
        }
    }

    fn lookup_fingerprints_detailed<'a>(
        &'a self,
        prints: &'a [(String, crate::tags::Fingerprint)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(self.lookup_precomputed(prints, priority))
    }
}
