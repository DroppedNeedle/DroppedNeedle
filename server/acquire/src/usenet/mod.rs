//! Usenet acquisition: SABnzbd and NZBGet, Newznab and Prowlarr.
//!
//! The download half of Usenet lives here: [`sabnzbd`] and [`nzbget`]
//! enqueue NZBs and track jobs, [`queue`] sends a new job to one of them
//! and each later call to the client that took the job, [`newznab`] and
//! [`prowlarr`] search indexers for releases, and [`indexer`] is the one
//! search seam they and plugin indexers share.
//! [`policy`] carries the Usenet quality tiers, search recipe, timeouts,
//! and retention gates. The testkit crate serves the loopback
//! SAB/Newznab/Prowlarr servers the contract tests run against. No test
//! touches the live network: every one runs against `127.0.0.1` mocks.
//!
//! HTTP seam: Newznab indexers are services on the internet, so they are
//! called through their client in the providers crate, on its executor.
//! SABnzbd, NZBGet and Prowlarr are services the user runs: each takes an
//! injected `reqwest::Client` (built once from the shared
//! `HttpClientFactory`) and is never paced.
//!
//! Live-version-cited quirks (each cited at its call site):
//! SABnzbd 5.0.4 suffix params + `cat`-not-`category` + multipart addfile
//! with the addurl fallback, the JSON/`"False"`/plain-text error forms,
//! Newznab's 202 `t=music` → `t=search` fallback, and Prowlarr
//! 2.3.5.5327's header auth with the never-logged key.

pub mod indexer;
pub mod newznab;
pub mod nzbget;
pub mod nzbget_models;
pub mod policy;
pub mod prowlarr;
pub mod queue;
pub mod sabnzbd;
pub mod sabnzbd_models;

/// The most an indexer response may weigh before it is refused. A search
/// page is at most a few megabytes even from an indexer that allows 1000
/// results a page (about 3 KB an item with extended attributes), and a
/// caps document is tens of kilobytes, so 10 MB refuses nothing real and
/// still stops an indexer from filling memory.
pub const MAX_INDEXER_BODY_BYTES: usize = 10 * 1024 * 1024;

/// Strict cap on cached Usenet search entries per indexer.
pub(super) const SEARCH_CACHE_CAP: usize = 256;

/// Insert into a bounded TTL search cache: when full for a new key, drop
/// expired entries first and then evict the soonest-expiring entry.
pub(super) fn cache_insert<K, V>(
    cache: &mut std::collections::HashMap<K, (std::time::Instant, V)>,
    key: K,
    until: std::time::Instant,
    now: std::time::Instant,
    value: V,
) where
    K: Eq + std::hash::Hash + Clone,
{
    if cache.len() >= SEARCH_CACHE_CAP && !cache.contains_key(&key) {
        cache.retain(|_, (expires, _)| *expires > now);
        if cache.len() >= SEARCH_CACHE_CAP
            && let Some(evict_key) = cache
                .iter()
                .min_by_key(|(_, (expires, _))| *expires)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&evict_key);
        }
    }
    cache.insert(key, (until, value));
}
