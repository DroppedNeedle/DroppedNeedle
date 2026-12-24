//! Saved smart playlists as music apps see them: read-only, the songs and
//! order the web shows, at most [`APP_TRACK_CAP`], from the same per-person
//! summary snapshot (`SmartSummaryCache`). A list whose length the snapshot
//! cannot know reads its served songs once per snapshot. Created and changed
//! times live in memory: when this process first saw the playlist, moved when
//! its revision, count, length or random UTC day changes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
use sha2::{Digest, Sha256};

use super::cache::{SmartSummaryCache, UserSmartSnapshot};
use super::service::{map_library_failure, snapshot_for};
use super::store::SmartPlaylistDef;
use crate::collections::error::CollectionsError;
use crate::local::LibraryDeps;
use crate::local::rules::{MAX_PLAYLIST_LIMIT, MS_PER_DAY, SmartPlaylistSort};
use crate::local::store::LocalCatalog;
use crate::local::stores::{After, TrackFilter, TrackRulesFilter, WindowTrack};
use crate::local::view::LibraryView;

/// Most songs a saved smart playlist shows in a music app.
pub const APP_TRACK_CAP: u32 = MAX_PLAYLIST_LIMIT;
const _: () = assert!(APP_TRACK_CAP == 10_000);
/// Most playlist stamps kept in memory (the summary cache's own bound).
const MAX_KEPT: usize = 2_000;

type ServedStamp = (u64, Option<i64>, Option<bool>, Option<i64>, u64);

/// Saved smart playlists as music apps see them.
#[derive(Clone)]
pub struct AppSmartPlaylists {
    catalog: LocalCatalog,
    clock: Arc<dyn Clock>,
    summaries: Arc<SmartSummaryCache>,
    sound_analysis: Live<SoundAnalysisSettings>,
    kept: Arc<Mutex<HashMap<String, Kept>>>,
}

struct Kept {
    fingerprint: u64,
    created_ms: i64,
    changed_ms: i64,
    served: Option<ServedStamp>,
}

/// One saved smart playlist as an app shows it.
#[derive(Debug, Clone)]
pub struct AppSmartPlaylist {
    /// Stable playlist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Songs served, at most [`APP_TRACK_CAP`].
    pub track_count: u64,
    /// Summed rounded track seconds of those songs.
    pub seconds: u64,
    /// Up to 8 album ids for the tile picture, in cover order.
    pub cover_album_ids: Vec<String>,
    /// When this process first saw the playlist, Unix milliseconds.
    pub created_ms: i64,
    /// When the revision, count or length last changed, Unix milliseconds.
    pub changed_ms: i64,
}

/// Ownership and metadata of one saved smart playlist without reading songs.
#[derive(Debug, Clone)]
pub struct AppSmartPlaylistMeta {
    /// Display name.
    pub name: String,
    /// Songs served, at most [`APP_TRACK_CAP`].
    pub track_count: u64,
    /// Up to 8 album ids for the tile picture, in cover order.
    pub cover_album_ids: Vec<String>,
}

struct PlaylistMeta {
    track_count: u64,
    summary_seconds: Option<u64>,
    cover_album_ids: Vec<String>,
}

impl AppSmartPlaylists {
    /// The app port over the library deps, sharing `smart_summaries`.
    pub fn new(deps: &LibraryDeps) -> Self {
        Self {
            catalog: deps.catalog.clone(),
            clock: deps.clock.clone(),
            summaries: deps.smart_summaries.clone(),
            sound_analysis: deps.sound_analysis.clone(),
            kept: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        catalog: LocalCatalog,
        clock: Arc<dyn Clock>,
        summaries: Arc<SmartSummaryCache>,
        sound_analysis: Live<SoundAnalysisSettings>,
    ) -> Self {
        Self {
            catalog,
            clock,
            summaries,
            sound_analysis,
            kept: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn sound_analysis_enabled(&self) -> bool {
        self.sound_analysis
            .read()
            .is_some_and(|settings| settings.sound_analysis_enabled)
    }

    /// Perf tests: warm only the summary snapshot, as a web list's cold read
    /// does before covers, without the app port's served reads.
    #[cfg(test)]
    pub(crate) async fn snapshot_only_for_test(
        &self,
        view: &LibraryView,
    ) -> Result<(), CollectionsError> {
        self.snapshot(view.user_id()).await.map(|_| ())
    }

    /// The caller's saved smart playlists, in name order.
    pub async fn list(
        &self,
        view: &LibraryView,
    ) -> Result<Vec<AppSmartPlaylist>, CollectionsError> {
        let snapshot = self.snapshot(view.user_id()).await?;
        let now_ms = self.clock.now_ms();
        let mut out = Vec::with_capacity(snapshot.defs.len());
        for def in &snapshot.defs {
            out.push(self.describe(view, def, &snapshot, now_ms).await?);
        }
        Ok(out)
    }

    /// One saved smart playlist, or `None` when it is missing, corrupt or
    /// someone else's.
    pub async fn get(
        &self,
        view: &LibraryView,
        id: &str,
    ) -> Result<Option<AppSmartPlaylist>, CollectionsError> {
        let snapshot = self.snapshot(view.user_id()).await?;
        let Some(def) = Self::defined(&snapshot, id) else {
            return Ok(None);
        };
        let now_ms = self.clock.now_ms();
        Ok(Some(self.describe(view, def, &snapshot, now_ms).await?))
    }

    /// Ownership and metadata of one saved smart playlist, never reading its
    /// songs. `None` when it is missing, corrupt or someone else's.
    pub async fn metadata(
        &self,
        view: &LibraryView,
        id: &str,
    ) -> Result<Option<AppSmartPlaylistMeta>, CollectionsError> {
        let snapshot = self.snapshot(view.user_id()).await?;
        let Some(def) = Self::defined(&snapshot, id) else {
            return Ok(None);
        };
        let meta = playlist_meta(def, &snapshot);
        Ok(Some(AppSmartPlaylistMeta {
            name: def.name.clone(),
            track_count: meta.track_count,
            cover_album_ids: meta.cover_album_ids,
        }))
    }

    /// One saved smart playlist and the ids of the songs in the requested
    /// window, in its served order. A full window (`start == 0` covering
    /// `track_count`) also refreshes the served-duration memo from that read.
    pub async fn track_ids(
        &self,
        view: &LibraryView,
        id: &str,
        start: u64,
        limit: u64,
    ) -> Result<Option<(AppSmartPlaylist, Vec<String>)>, CollectionsError> {
        let snapshot = self.snapshot(view.user_id()).await?;
        let Some(def) = Self::defined(&snapshot, id) else {
            return Ok(None);
        };
        let now_ms = self.clock.now_ms();
        let meta = playlist_meta(def, &snapshot);
        let window = limit.min(meta.track_count.saturating_sub(start));
        let items = if window == 0 {
            Vec::new()
        } else {
            self.served(view, def, now_ms, start, window).await?
        };
        let ids = items.iter().map(|track| track.id.clone()).collect();
        let playlist = if start == 0 && limit >= meta.track_count {
            let seconds = sum_seconds(&items);
            self.finish(def, &snapshot, meta, seconds, Some(seconds), now_ms)
        } else {
            let seed_day = seed_day(def, now_ms);
            let seconds = meta
                .summary_seconds
                .or_else(|| self.memo_seconds(&def.id, &snapshot, seed_day))
                .unwrap_or(0);
            let (created_ms, changed_ms) = self.stamps(&def.id, now_ms);
            AppSmartPlaylist {
                id: def.id.clone(),
                name: def.name.clone(),
                track_count: meta.track_count,
                seconds,
                cover_album_ids: meta.cover_album_ids,
                created_ms,
                changed_ms,
            }
        };
        Ok(Some((playlist, ids)))
    }

    fn defined<'a>(snapshot: &'a UserSmartSnapshot, id: &str) -> Option<&'a SmartPlaylistDef> {
        if snapshot.corrupt_ids.contains(id) {
            return None;
        }
        snapshot.defs.iter().find(|def| def.id == id)
    }

    async fn snapshot(&self, user_id: &str) -> Result<Arc<UserSmartSnapshot>, CollectionsError> {
        snapshot_for(
            &self.catalog,
            self.clock.as_ref(),
            &self.summaries,
            self.sound_analysis_enabled(),
            user_id,
        )
        .await
    }

    async fn describe(
        &self,
        view: &LibraryView,
        def: &SmartPlaylistDef,
        snapshot: &UserSmartSnapshot,
        now_ms: i64,
    ) -> Result<AppSmartPlaylist, CollectionsError> {
        let meta = playlist_meta(def, snapshot);
        let seed_day = seed_day(def, now_ms);
        let (seconds, fresh_seconds) = match meta.summary_seconds {
            Some(seconds) => (seconds, None),
            None => match self.memo_seconds(&def.id, snapshot, seed_day) {
                Some(seconds) => (seconds, None),
                None => {
                    let items = if meta.track_count == 0 {
                        Vec::new()
                    } else {
                        self.served(view, def, now_ms, 0, meta.track_count).await?
                    };
                    let seconds = sum_seconds(&items);
                    (seconds, Some(seconds))
                }
            },
        };
        Ok(self.finish(def, snapshot, meta, seconds, fresh_seconds, now_ms))
    }

    fn finish(
        &self,
        def: &SmartPlaylistDef,
        snapshot: &UserSmartSnapshot,
        meta: PlaylistMeta,
        seconds: u64,
        fresh_seconds: Option<u64>,
        now_ms: i64,
    ) -> AppSmartPlaylist {
        let seed_day = seed_day(def, now_ms);
        let fingerprint = fingerprint(def.revision, meta.track_count, seconds, seed_day);
        let (created_ms, changed_ms) = self.stamp(
            &def.id,
            fingerprint,
            snapshot,
            seed_day,
            fresh_seconds,
            now_ms,
        );
        AppSmartPlaylist {
            id: def.id.clone(),
            name: def.name.clone(),
            track_count: meta.track_count,
            seconds,
            cover_album_ids: meta.cover_album_ids,
            created_ms,
            changed_ms,
        }
    }

    async fn served(
        &self,
        view: &LibraryView,
        def: &SmartPlaylistDef,
        now_ms: i64,
        start: u64,
        limit: u64,
    ) -> Result<Vec<WindowTrack>, CollectionsError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let filter = TrackFilter {
            rules: Some(TrackRulesFilter {
                user_id: view.user_id().to_owned(),
                group: def.rule_group.clone(),
                now_ms,
                sound_enabled: self.sound_analysis_enabled(),
            }),
            ..TrackFilter::default()
        };
        let after = After {
            seed: app_seed(def, now_ms),
            key: None,
            offset: start,
        };
        let page = if limit > 500 {
            self.catalog
                .list_rule_tracks_window_long(
                    view,
                    &filter,
                    def.sort.to_smart_sort(),
                    def.order.is_desc(),
                    limit,
                    &after,
                )
                .await
        } else {
            self.catalog
                .list_rule_tracks_window(
                    view,
                    &filter,
                    def.sort.to_smart_sort(),
                    def.order.is_desc(),
                    limit,
                    &after,
                )
                .await
        }
        .map_err(|error| map_library_failure(error.into()))?;
        Ok(page.items)
    }

    fn memo_seconds(
        &self,
        id: &str,
        snapshot: &UserSmartSnapshot,
        seed_day: Option<i64>,
    ) -> Option<u64> {
        let kept = self.kept.lock().unwrap_or_else(|error| error.into_inner());
        let (db_commit, clock_bucket, sound_enabled, day, seconds) = kept.get(id)?.served?;
        (db_commit == snapshot.db_commit
            && clock_bucket == snapshot.clock_bucket
            && sound_enabled == snapshot.sound_enabled
            && day == seed_day)
            .then_some(seconds)
    }

    fn stamps(&self, id: &str, now_ms: i64) -> (i64, i64) {
        let kept = self.kept.lock().unwrap_or_else(|error| error.into_inner());
        kept.get(id).map_or((now_ms, now_ms), |entry| {
            (entry.created_ms, entry.changed_ms)
        })
    }

    fn stamp(
        &self,
        id: &str,
        fingerprint: u64,
        snapshot: &UserSmartSnapshot,
        seed_day: Option<i64>,
        fresh_seconds: Option<u64>,
        now_ms: i64,
    ) -> (i64, i64) {
        let served = fresh_seconds.map(|seconds| {
            (
                snapshot.db_commit,
                snapshot.clock_bucket,
                snapshot.sound_enabled,
                seed_day,
                seconds,
            )
        });
        let mut kept = self.kept.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = kept.get_mut(id) {
            if let Some(served) = served {
                entry.served = Some(served);
            }
            if entry.fingerprint != fingerprint {
                entry.fingerprint = fingerprint;
                entry.changed_ms = now_ms.max(entry.changed_ms + 1);
            }
            return (entry.created_ms, entry.changed_ms);
        }
        kept.insert(
            id.to_owned(),
            Kept {
                fingerprint,
                created_ms: now_ms,
                changed_ms: now_ms,
                served,
            },
        );
        while kept.len() > MAX_KEPT {
            let Some(oldest) = kept
                .iter()
                .min_by_key(|(_, entry)| entry.changed_ms)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            kept.remove(&oldest);
        }
        (now_ms, now_ms)
    }
}

fn playlist_meta(def: &SmartPlaylistDef, snapshot: &UserSmartSnapshot) -> PlaylistMeta {
    let cap = u64::from(def.limit.unwrap_or(APP_TRACK_CAP));
    let summary = snapshot.summaries.get(&def.id);
    let track_count = summary.map_or(0, |summary| summary.track_count.min(cap));
    let summary_seconds = summary
        .and_then(|summary| summary.seconds)
        .filter(|_| summary.is_some_and(|summary| summary.track_count <= cap));
    let cover_album_ids = summary
        .map(|summary| {
            summary
                .covers
                .iter()
                .map(|cover| cover.album_id.clone())
                .collect()
        })
        .unwrap_or_default();
    PlaylistMeta {
        track_count,
        summary_seconds,
        cover_album_ids,
    }
}

fn seed_day(def: &SmartPlaylistDef, now_ms: i64) -> Option<i64> {
    (def.sort == SmartPlaylistSort::Random).then_some(now_ms / MS_PER_DAY)
}

fn sum_seconds(tracks: &[WindowTrack]) -> u64 {
    tracks
        .iter()
        .map(|track| track.duration_seconds.unwrap_or(0.0).round() as u64)
        .sum()
}

fn fingerprint(revision: i64, track_count: u64, seconds: u64, seed_day: Option<i64>) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(revision.to_le_bytes());
    hasher.update(track_count.to_le_bytes());
    hasher.update(seconds.to_le_bytes());
    match seed_day {
        Some(day) => {
            hasher.update([1]);
            hasher.update(day.to_le_bytes());
        }
        None => hasher.update([0]),
    }
    let digest = hasher.finalize();
    u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

/// A playlist's daily random order: fixed for a UTC day and revision, so
/// Jellyfin pages never duplicate or skip and lists agree with details.
fn app_seed(def: &SmartPlaylistDef, now_ms: i64) -> u32 {
    let mut hasher = Sha256::new();
    hasher.update(def.id.as_bytes());
    hasher.update(def.revision.to_le_bytes());
    hasher.update((now_ms / MS_PER_DAY).to_le_bytes());
    let digest = hasher.finalize();
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
}

#[cfg(test)]
mod tests;
