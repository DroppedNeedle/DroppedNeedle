//! When the library an app's caller sees last changed: Subsonic's
//! `lastModified`, which apps read as a date and compare with the one they
//! synced at (#696).
//!
//! A list changes when the catalog revision moves, and for a person whose
//! library leaves albums out, also when their own library changes. So the
//! time is kept per change key: the revision and the person's library key
//! ([`LocalCatalog::revision_of`]), empty for everyone who sees the whole
//! library and removed nothing. Those share one time, as before libraries
//! were per person. Anyone else keeps their own, up to [`PEOPLE`] people,
//! the one asked about longest ago dropped first; once a person has one,
//! it stays theirs while it is kept, so their time never goes back. A
//! person dropped while their key is the shared one falls back to the
//! shared time, so that time is first raised to theirs.
//!
//! The times live in memory: after a restart they start again at the first
//! read, and apps sync once.
//!
//! [`LocalCatalog::revision_of`]: droppedneedle_catalog::local::store::LocalCatalog::revision_of

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

/// The most people with a time of their own.
pub(crate) const PEOPLE: usize = 256;

/// A change key: the catalog revision and the person's library key.
type Key = (i64, String);

/// One time and the key it was first seen for.
#[derive(Debug, Clone)]
struct Seen {
    key: Key,
    at: i64,
    /// When it was last asked about, in asks.
    used: u64,
}

/// The `lastModified` times (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct LibraryChanged {
    times: Mutex<Times>,
}

#[derive(Debug, Default)]
struct Times {
    everyone: Option<(i64, i64)>,
    people: HashMap<String, Seen>,
    asks: u64,
}

impl LibraryChanged {
    /// The time, ms, at which `user_id` with change key `(revision,
    /// library)` first saw it, `now` if never: always later than the time
    /// they had for an earlier key, so an echo never hides a change.
    pub(crate) fn at(&self, user_id: &str, revision: i64, library: String, now: i64) -> i64 {
        let mut times = self.times.lock().unwrap_or_else(PoisonError::into_inner);
        times.asks += 1;
        let asks = times.asks;
        if library.is_empty() && !times.people.contains_key(user_id) {
            return match times.everyone {
                Some((seen, at)) if seen == revision => at,
                everyone => {
                    let at = everyone.map_or(now, |(_, at)| now.max(at + 1));
                    times.everyone = Some((revision, at));
                    at
                }
            };
        }
        let key = (revision, library);
        if let Some(seen) = times.people.get_mut(user_id) {
            seen.used = asks;
            if seen.key != key {
                seen.key = key;
                seen.at = now.max(seen.at + 1);
            }
            return seen.at;
        }
        if times.people.len() >= PEOPLE
            && let Some(oldest) = times
                .people
                .iter()
                .min_by_key(|(_, seen)| seen.used)
                .map(|(user, _)| user.clone())
            && let Some(gone) = times.people.remove(&oldest)
            && gone.key.1.is_empty()
        {
            times.everyone = Some(match times.everyone {
                Some((revision, at)) => (revision, at.max(gone.at)),
                None => (gone.key.0, gone.at),
            });
        }
        // Later than the shared time they may have read before.
        let at = times.everyone.map_or(now, |(_, at)| now.max(at + 1));
        times.people.insert(
            user_id.to_owned(),
            Seen {
                key,
                at,
                used: asks,
            },
        );
        at
    }
}
