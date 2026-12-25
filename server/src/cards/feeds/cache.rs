//! Bounded in-memory singleflight TTL cache and non-persistent telemetry for
//! admin-configured named card feeds.
//!
//! Entries are keyed by `(slug, row_updated_at)` so any `PUT` or `DELETE`
//! immediately supersedes stale cached data (including negative cache entries).
//! Positive responses are cached as serialized JSON [`Bytes`] so cache hits
//! perform zero deep cloning, zero re-serialization, and stay bounded well
//! under the 8 MiB memory budget across 32 feeds. Upstream failures are
//! negatively cached for `min(ttl, 60 s)` (or a `429`/`503` numeric
//! `Retry-After` up to `ttl`) so broken or rate-limited upstreams are never
//! hammered.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use tokio::sync::Notify;

/// Maximum cached feed entries (positive + negative) retained in memory.
pub const MAX_CACHE_ENTRIES: usize = 64;
/// Maximum serialized byte size of a single cached feed entry (512 KiB).
pub const MAX_CACHE_ENTRY_BYTES: usize = 512 * 1024;
/// Maximum combined serialized bytes retained across all cached feed entries (8 MiB).
pub const MAX_CACHE_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Maximum per-slug telemetry slots retained in memory.
const MAX_TELEMETRY_ENTRIES: usize = 64;

/// In-memory status telemetry for one feed slug (never written to SQLite).
#[derive(Debug, Clone, Default)]
pub struct FeedTelemetry {
    pub last_status: Option<u16>,
    pub last_fetched_at: Option<i64>,
    pub last_error: Option<String>,
}

/// Cacheable error summary shared with coalesced singleflight waiters and
/// negative cache readers.
#[derive(Debug, Clone)]
pub enum CoalescedError {
    TooLarge,
    ParseError(String),
    Unavailable(String),
    Internal(String),
}

/// Result returned by a singleflight cache-miss loader.
pub enum LoadOutcome {
    /// Upstream answered 2xx and parsed cleanly into serialized JSON bytes.
    Ok {
        bytes: Bytes,
        status: u16,
        fetched_at: i64,
    },
    /// Upstream failed or refused; cache negatively for `negative_ttl`.
    CachedError {
        error: CoalescedError,
        status: Option<u16>,
        fetched_at: i64,
        negative_ttl: Duration,
    },
    /// Local internal fault (e.g. secret decryption); do not cache.
    UncachedInternal(String),
}

struct CachedEntry {
    outcome: Result<Bytes, CoalescedError>,
    inserted_at: Instant,
    ttl: Duration,
}

impl CachedEntry {
    fn is_fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.inserted_at) < self.ttl
    }
}

pub(crate) struct InFlight {
    notify: Notify,
    result: Mutex<Option<Result<Bytes, CoalescedError>>>,
}

#[derive(Default)]
pub(crate) struct CacheState {
    entries: HashMap<(String, i64), CachedEntry>,
    pub(crate) in_flight: HashMap<(String, i64), Arc<InFlight>>,
    telemetry: HashMap<String, FeedTelemetry>,
}

/// Drop guard that ensures an aborted leader releases waiting tasks cleanly.
struct InFlightGuard {
    state: Arc<Mutex<CacheState>>,
    key: (String, i64),
    slot: Arc<InFlight>,
    completed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.completed {
            if let Ok(mut guard) = self.state.lock()
                && guard
                    .in_flight
                    .get(&self.key)
                    .is_some_and(|existing| Arc::ptr_eq(existing, &self.slot))
            {
                guard.in_flight.remove(&self.key);
            }
            self.slot.notify.notify_waiters();
        }
    }
}

/// Bounded in-memory TTL + negative + singleflight cache for named card feeds.
#[derive(Clone, Default)]
pub struct FeedCache {
    pub(crate) state: Arc<Mutex<CacheState>>,
}

impl FeedCache {
    /// Empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return a fresh cached response (positive `Bytes` or negative error), or
    /// coalesce concurrent misses onto one upstream `loader` call.
    pub async fn get_or_fetch<F, Fut>(
        &self,
        slug: &str,
        row_updated_at: i64,
        ttl: Duration,
        loader: F,
    ) -> Result<Bytes, CoalescedError>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = LoadOutcome>,
    {
        let key = (slug.to_owned(), row_updated_at);
        loop {
            let role = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                if let Some(entry) = guard.entries.get(&key) {
                    if entry.is_fresh(now) {
                        return entry.outcome.clone();
                    }
                    guard.entries.remove(&key);
                }
                if let Some(existing) = guard.in_flight.get(&key) {
                    Err(Arc::clone(existing))
                } else {
                    let slot = Arc::new(InFlight {
                        notify: Notify::new(),
                        result: Mutex::new(None),
                    });
                    guard.in_flight.insert(key.clone(), Arc::clone(&slot));
                    Ok(slot)
                }
            };

            match role {
                Err(existing) => {
                    // Register notification BEFORE checking `result` so we never miss a wakeup.
                    let notified = existing.notify.notified();
                    if let Some(done) = existing
                        .result
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                    {
                        return done;
                    }
                    notified.await;
                    if let Some(done) = existing
                        .result
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                    {
                        return done;
                    }
                    // Leader was dropped before finishing; retry loop to elect a new leader.
                }
                Ok(slot) => {
                    let mut guard_drop = InFlightGuard {
                        state: Arc::clone(&self.state),
                        key: key.clone(),
                        slot: Arc::clone(&slot),
                        completed: false,
                    };

                    let outcome = loader().await;
                    let shared_result = match outcome {
                        LoadOutcome::Ok {
                            bytes,
                            status,
                            fetched_at,
                        } => {
                            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            let now = Instant::now();
                            if bytes.len() <= MAX_CACHE_ENTRY_BYTES {
                                evict_for_insert(&mut state.entries, now, bytes.len(), &key);
                                state.entries.insert(
                                    key.clone(),
                                    CachedEntry {
                                        outcome: Ok(bytes.clone()),
                                        inserted_at: now,
                                        ttl,
                                    },
                                );
                            } else {
                                state.entries.remove(&key);
                            }
                            record_telemetry(
                                &mut state.telemetry,
                                slug,
                                FeedTelemetry {
                                    last_status: Some(status),
                                    last_fetched_at: Some(fetched_at),
                                    last_error: None,
                                },
                            );
                            state.in_flight.remove(&key);
                            Ok(bytes)
                        }
                        LoadOutcome::CachedError {
                            error,
                            status,
                            fetched_at,
                            negative_ttl,
                        } => {
                            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            let now = Instant::now();
                            let summary = match &error {
                                CoalescedError::TooLarge => {
                                    "Feed response exceeded 256 KiB.".to_owned()
                                }
                                CoalescedError::ParseError(msg)
                                | CoalescedError::Unavailable(msg)
                                | CoalescedError::Internal(msg) => msg.clone(),
                            };
                            if !negative_ttl.is_zero() {
                                evict_for_insert(&mut state.entries, now, 0, &key);
                                state.entries.insert(
                                    key.clone(),
                                    CachedEntry {
                                        outcome: Err(error.clone()),
                                        inserted_at: now,
                                        ttl: negative_ttl,
                                    },
                                );
                            }
                            record_telemetry(
                                &mut state.telemetry,
                                slug,
                                FeedTelemetry {
                                    last_status: status,
                                    last_fetched_at: Some(fetched_at),
                                    last_error: Some(summary),
                                },
                            );
                            state.in_flight.remove(&key);
                            Err(error)
                        }
                        LoadOutcome::UncachedInternal(cause) => {
                            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            state.in_flight.remove(&key);
                            Err(CoalescedError::Internal(cause))
                        }
                    };

                    *slot.result.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(shared_result.clone());
                    guard_drop.completed = true;
                    slot.notify.notify_waiters();
                    return shared_result;
                }
            }
        }
    }

    /// Snapshot live telemetry and positive cache age (seconds) for one `(slug, updated_at)`.
    pub fn inspect(&self, slug: &str, row_updated_at: i64) -> (FeedTelemetry, Option<u64>) {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let telemetry = guard.telemetry.get(slug).cloned().unwrap_or_default();
        let now = Instant::now();
        let age = guard
            .entries
            .get(&(slug.to_owned(), row_updated_at))
            .filter(|entry| entry.is_fresh(now) && entry.outcome.is_ok())
            .map(|entry| now.saturating_duration_since(entry.inserted_at).as_secs());
        (telemetry, age)
    }

    /// Remove all cached entries (positive and negative) for `slug` (called on PUT/DELETE).
    /// When `drop_telemetry` is true (DELETE), also remove telemetry.
    pub fn invalidate(&self, slug: &str, drop_telemetry: bool) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.retain(|(k_slug, _), _| k_slug != slug);
        if drop_telemetry {
            guard.telemetry.remove(slug);
        }
    }
}

fn entry_bytes(entry: &CachedEntry) -> usize {
    match &entry.outcome {
        Ok(bytes) => bytes.len(),
        Err(_) => 0,
    }
}

fn total_cached_bytes(entries: &HashMap<(String, i64), CachedEntry>) -> usize {
    entries.values().map(entry_bytes).sum()
}

fn evict_for_insert(
    entries: &mut HashMap<(String, i64), CachedEntry>,
    now: Instant,
    incoming_bytes: usize,
    incoming_key: &(String, i64),
) {
    entries.remove(incoming_key);
    if entries.len() >= MAX_CACHE_ENTRIES
        || total_cached_bytes(entries).saturating_add(incoming_bytes) > MAX_CACHE_TOTAL_BYTES
    {
        entries.retain(|_, entry| entry.is_fresh(now));
    }
    while !entries.is_empty()
        && (entries.len() >= MAX_CACHE_ENTRIES
            || total_cached_bytes(entries).saturating_add(incoming_bytes) > MAX_CACHE_TOTAL_BYTES)
    {
        let oldest = entries
            .iter()
            .min_by_key(|(_, entry)| entry.inserted_at)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                entries.remove(&k);
            }
            None => break,
        }
    }
}

fn record_telemetry(
    map: &mut HashMap<String, FeedTelemetry>,
    slug: &str,
    telemetry: FeedTelemetry,
) {
    if !map.contains_key(slug) && map.len() >= MAX_TELEMETRY_ENTRIES {
        let oldest = map
            .iter()
            .min_by_key(|(_, t)| t.last_fetched_at.unwrap_or(0))
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            map.remove(&k);
        }
    }
    map.insert(slug.to_owned(), telemetry);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn cache_enforces_per_entry_and_total_byte_caps() {
        let cache = FeedCache::new();
        let ttl = Duration::from_secs(300);

        // An entry larger than MAX_CACHE_ENTRY_BYTES is served but not cached.
        let oversized_calls = Arc::new(AtomicUsize::new(0));
        let oversized_payload = Bytes::from(vec![b'x'; MAX_CACHE_ENTRY_BYTES + 1]);
        for _ in 0..2 {
            let calls = Arc::clone(&oversized_calls);
            let payload = oversized_payload.clone();
            let got = cache
                .get_or_fetch("oversized", 1, ttl, move || {
                    let calls = Arc::clone(&calls);
                    let payload = payload.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        LoadOutcome::Ok {
                            bytes: payload,
                            status: 200,
                            fetched_at: 1,
                        }
                    }
                })
                .await
                .unwrap();
            assert_eq!(got.len(), MAX_CACHE_ENTRY_BYTES + 1);
        }
        assert_eq!(
            oversized_calls.load(Ordering::SeqCst),
            2,
            "oversized entry must not be stored in cache"
        );

        // Filling past MAX_CACHE_TOTAL_BYTES evicts oldest entries to stay <= 8 MiB.
        let chunk = Bytes::from(vec![b'a'; MAX_CACHE_ENTRY_BYTES]);
        for i in 0..20 {
            let slug = format!("feed-{i}");
            let payload = chunk.clone();
            let _ = cache
                .get_or_fetch(&slug, 1, ttl, move || {
                    let payload = payload.clone();
                    async move {
                        LoadOutcome::Ok {
                            bytes: payload,
                            status: 200,
                            fetched_at: 1,
                        }
                    }
                })
                .await
                .unwrap();
            let state = cache.state.lock().unwrap();
            assert!(
                total_cached_bytes(&state.entries) <= MAX_CACHE_TOTAL_BYTES,
                "total cached bytes must stay within 8 MiB"
            );
        }
        let state = cache.state.lock().unwrap();
        assert_eq!(
            state.entries.len(),
            MAX_CACHE_TOTAL_BYTES / MAX_CACHE_ENTRY_BYTES
        );
    }
}
