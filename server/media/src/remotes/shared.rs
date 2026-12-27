//! Shared query-parameter and TTL-cache helpers for remote media adapters.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard};

/// Query pairs, owned.
pub(super) type Params = Vec<(String, String)>;

/// Build owned query pairs from borrowed `(key, value)` slices.
pub(super) fn params(pairs: &[(&str, &str)]) -> Params {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

/// Hard cap on resident entries in a [`TtlCache`].
const MAX_CACHE_ENTRIES: usize = 256;

/// Bounded in-memory TTL cache with poison-recovering mutex locking.
pub(super) struct TtlCache<K, V> {
    ttl_ms: i64,
    entries: Mutex<HashMap<K, (i64, V)>>,
}

impl<K, V> TtlCache<K, V>
where
    K: Eq + Hash + Clone,
    V: Clone,
{
    /// Create an empty cache whose entries expire after `ttl_ms` milliseconds.
    pub(super) fn new(ttl_ms: i64) -> Self {
        Self {
            ttl_ms,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Cached value for `key` while fresh at `now_ms`.
    pub(super) fn get(&self, key: &K, now_ms: i64) -> Option<V> {
        self.lock()
            .get(key)
            .filter(|(fetched_at_ms, _)| now_ms.saturating_sub(*fetched_at_ms) < self.ttl_ms)
            .map(|(_, value)| value.clone())
    }

    /// Store `value` at `now_ms`, dropping stale entries and evicting the
    /// oldest entry when at capacity.
    pub(super) fn put(&self, key: K, now_ms: i64, value: V) {
        let mut entries = self.lock();
        entries.retain(|_, (fetched_at_ms, _)| now_ms.saturating_sub(*fetched_at_ms) < self.ttl_ms);
        if !entries.contains_key(&key)
            && entries.len() >= MAX_CACHE_ENTRIES
            && let Some(oldest_key) = entries
                .iter()
                .min_by_key(|(_, (fetched_at_ms, _))| *fetched_at_ms)
                .map(|(existing_key, _)| existing_key.clone())
        {
            entries.remove(&oldest_key);
        }
        entries.insert(key, (now_ms, value));
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<K, (i64, V)>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
