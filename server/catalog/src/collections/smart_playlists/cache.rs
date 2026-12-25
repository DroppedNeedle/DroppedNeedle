//! Atomic per-user summary cache for saved smart playlists with per-user
//! singleflight coalescing.
//!
//! Each snapshot is keyed on `Db::commits()` sampled **strictly before** any
//! cache check or SQLite read snapshot, guaranteeing zero stale hits across
//! every database mutation with zero SQLite triggers.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};

use droppedneedle_kernel::{clock::Clock, db::Db};
use tokio::sync::watch;

use super::store::SmartPlaylistDef;

/// Maximum cached smart playlists across all users before whole-user LRU eviction.
const MAX_CACHED_PLAYLISTS: usize = 2_000;
/// Maximum cached users before whole-user LRU eviction.
const MAX_CACHED_USERS: usize = 64;

/// One album cover candidate collected during summary evaluation (up to 8 per playlist).
#[derive(Debug, Clone)]
pub(super) struct CoverCandidate {
    pub cover_url: String,
    pub album_id: String,
    pub release_group_mbid: Option<String>,
}

/// Raw summary for one playlist before live `albums_without_art` filtering.
#[derive(Debug, Clone, Default)]
pub(super) struct CachedSummary {
    pub track_count: u64,
    /// Summed rounded track seconds when the summary covers the playlist's
    /// own served tracks; `None` when it cannot know that for free.
    pub seconds: Option<u64>,
    pub covers: Vec<CoverCandidate>,
}

/// Complete atomic snapshot of one listener's saved smart playlists and their
/// evaluated summaries at a single `Db::commits()` generation.
#[derive(Debug, Clone)]
pub(crate) struct UserSmartSnapshot {
    pub db_commit: u64,
    /// `Some(clock.now_ms() / 1_000)` when any playlist in `defs` uses a
    /// clock-dependent rule (e.g. `last_played`), else `None`.
    pub clock_bucket: Option<i64>,
    /// `Some(sound_enabled)` when any playlist in `defs` uses a `sound_tag`
    /// rule, so flipping sound analysis invalidates the summary cache immediately.
    pub sound_enabled: Option<bool>,
    pub(super) defs: Vec<SmartPlaylistDef>,
    /// Row ids whose stored `rules_json`/`sort`/`sort_order` could not be decoded.
    pub corrupt_ids: HashSet<String>,
    /// Stored `artist_id` -> live target `display_name` resolved via `CURRENT_ARTISTS`.
    pub artist_names: HashMap<String, String>,
    /// Playlist id -> evaluated count and up to 8 cover candidates.
    pub(super) summaries: HashMap<String, CachedSummary>,
}

struct LruEntry {
    snapshot: Arc<UserSmartSnapshot>,
    last_used: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InflightState {
    Running,
    Done,
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<String, LruEntry>,
    total_playlists: usize,
    tick: u64,
    inflight: HashMap<String, watch::Receiver<InflightState>>,
}

/// Bounded whole-user LRU cache and singleflight coordinator for smart playlist
/// summaries, injected on [`crate::local::LibraryDeps`].
#[derive(Default)]
pub struct SmartSummaryCache {
    state: Arc<Mutex<CacheState>>,
}

struct InflightGuard {
    state: Arc<Mutex<CacheState>>,
    user_id: String,
    done_tx: watch::Sender<InflightState>,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.inflight.remove(&self.user_id);
        }
        self.done_tx.send_replace(InflightState::Done);
    }
}

impl SmartSummaryCache {
    /// Create an empty summary cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return a fresh atomic snapshot for `user_id`, serving warm hits with
    /// zero main-DB SQL and coalescing concurrent misses per user.
    pub(super) async fn get_or_compute<E, F, Fut>(
        &self,
        user_id: &str,
        db: &Db,
        clock: &dyn Clock,
        sound_enabled: bool,
        mut compute: F,
    ) -> Result<Arc<UserSmartSnapshot>, E>
    where
        F: FnMut(u64, i64) -> Fut,
        Fut: Future<Output = Result<UserSmartSnapshot, E>>,
    {
        loop {
            // CRITICAL: sample commit and clock strictly BEFORE checking the
            // cache or opening any SQLite read snapshot so concurrent commits
            // or clock ticks are never masked by a stale stamp.
            let commit = *db.commits().borrow();
            let now_ms = clock.now_ms();
            let now_bucket = now_ms / 1_000;

            enum Slot {
                Hit(Arc<UserSmartSnapshot>),
                Wait(watch::Receiver<InflightState>),
                Leader(InflightGuard),
            }

            let slot = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let is_fresh = guard.entries.get(user_id).is_some_and(|entry| {
                    entry.snapshot.db_commit == commit
                        && entry
                            .snapshot
                            .clock_bucket
                            .is_none_or(|bucket| bucket == now_bucket)
                        && entry
                            .snapshot
                            .sound_enabled
                            .is_none_or(|enabled| enabled == sound_enabled)
                });
                if is_fresh {
                    guard.tick = guard.tick.wrapping_add(1);
                    let tick = guard.tick;
                    if let Some(entry) = guard.entries.get_mut(user_id) {
                        entry.last_used = tick;
                        Slot::Hit(Arc::clone(&entry.snapshot))
                    } else {
                        let (tx, rx) = watch::channel(InflightState::Running);
                        guard.inflight.insert(user_id.to_owned(), rx);
                        Slot::Leader(InflightGuard {
                            state: Arc::clone(&self.state),
                            user_id: user_id.to_owned(),
                            done_tx: tx,
                        })
                    }
                } else if let Some(rx) = guard.inflight.get(user_id) {
                    Slot::Wait(rx.clone())
                } else {
                    let (tx, rx) = watch::channel(InflightState::Running);
                    guard.inflight.insert(user_id.to_owned(), rx);
                    Slot::Leader(InflightGuard {
                        state: Arc::clone(&self.state),
                        user_id: user_id.to_owned(),
                        done_tx: tx,
                    })
                }
            };

            match slot {
                Slot::Hit(snapshot) => return Ok(snapshot),
                Slot::Wait(mut rx) => {
                    let _ = rx.wait_for(|state| *state == InflightState::Done).await;
                }
                Slot::Leader(inflight_guard) => {
                    let snapshot = Arc::new(compute(commit, now_ms).await?);
                    self.store(user_id, Arc::clone(&snapshot));
                    drop(inflight_guard);
                    return Ok(snapshot);
                }
            }
        }
    }

    fn store(&self, user_id: &str, snapshot: Arc<UserSmartSnapshot>) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.entries.get(user_id)
            && (snapshot.db_commit < existing.snapshot.db_commit
                || (snapshot.db_commit == existing.snapshot.db_commit
                    && matches!(
                        (snapshot.clock_bucket, existing.snapshot.clock_bucket),
                        (Some(new_bucket), Some(old_bucket)) if new_bucket < old_bucket
                    )))
        {
            return;
        }
        guard.tick = guard.tick.wrapping_add(1);
        let tick = guard.tick;
        let new_len = snapshot.defs.len();
        if let Some(previous) = guard.entries.insert(
            user_id.to_owned(),
            LruEntry {
                snapshot,
                last_used: tick,
            },
        ) {
            guard.total_playlists = guard
                .total_playlists
                .saturating_sub(previous.snapshot.defs.len());
        }
        guard.total_playlists = guard.total_playlists.saturating_add(new_len);

        while guard.entries.len() > MAX_CACHED_USERS
            || (guard.total_playlists > MAX_CACHED_PLAYLISTS && guard.entries.len() > 1)
        {
            let oldest_key = guard
                .entries
                .iter()
                .filter(|(key, _)| key.as_str() != user_id)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            let Some(evict) = oldest_key else {
                break;
            };
            if let Some(removed) = guard.entries.remove(&evict) {
                guard.total_playlists = guard
                    .total_playlists
                    .saturating_sub(removed.snapshot.defs.len());
            }
        }
    }
}
