//! Lifecycle, incremental caching, and async query service over [`SoundIndex`].
//!
//! Loads the resident [`SoundIndex`] once and reloads only when [`SoundMark`]
//! moves; extends it incrementally in place via [`Arc::try_unwrap`] when
//! uncontended so resident memory never spikes 2x; caches the shared 2D Sound
//! Map alongside the resident snapshot (automatically dropped on reload,
//! append, or idle eviction after [`IDLE_EVICT`]).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::{CancelFlag, Db};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;

pub use super::index::SoundIndex;
use super::map::{AlbumMap2D, SoundMapProjection, project_with_map};
pub(crate) use super::models::SAME_SOUND;
pub use super::models::{
    ALBUM_CUT_OFF, BenchSeed, BenchSeedTrack, CLOSE_UNDER, CUT_OFF, Closeness, Neighbour,
    PER_ARTIST, SimilarAlbumHit, SoundAlbum, SoundArtist, SoundStatusCounts, SoundTrack, TOP_TAGS,
    TagCount, TaggedTrackHit, TagsSummary, TrackDisplay, VERY_CLOSE_UNDER, title_key,
};
use super::path::JourneyPath;
use super::scope::{AlbumAllow, SoundViewScope, album_places_on, is_playable_in_library};
use super::tags::CuratedSoundTag;
use super::{ANALYSIS_VERSION, SoundError, SoundMark, sql};
use crate::holdings::sql::Keep;
use crate::holdings::{self, LibraryPlace};

/// Drop the cached in-memory sound index after this much idle time without
/// any search query, freeing resident RAM when nobody uses sound radio or
/// similar tracks.
pub const IDLE_EVICT: Duration = Duration::from_secs(20 * 60);

/// The index loaded for search, with the mark it was loaded at, its lazily
/// cached shared 2D Sound Map, and the last time a search touched it (for
/// idle eviction).
pub(crate) struct Loaded {
    mark: SoundMark,
    index: Arc<SoundIndex>,
    map_2d: Option<AlbumMap2D>,
    last_used: Instant,
}

/// Cached cold-fallback `ANALYSED_ALBUM_COUNT` keyed by the exact serving
/// snapshot `(serving_version, catalog_revision, newest_row, full_reloads)`.
#[derive(Clone, Copy)]
struct CachedAlbumCount {
    serving_version: i64,
    catalog_revision: i64,
    newest_row: i64,
    full_reloads: u64,
    albums_mapped: u64,
}

/// The search over the analysed tracks: one index, loaded when first asked
/// for, incrementally extended in place as new analysis rows arrive, and
/// evicted when idle for [`IDLE_EVICT`].
#[derive(Clone)]
pub struct SoundSearch {
    db: Db,
    settings: Live<SoundAnalysisSettings>,
    /// Moved by the analysis loop after every write that kept or dropped rows.
    changes: Arc<AtomicU64>,
    /// Two-phase even/odd seqlock counter moved by the analysis loop around any
    /// in-place row update (`ON CONFLICT DO UPDATE`) or old-version drop
    /// (odd before commit, even after `write_blocking` returns), forcing a full
    /// reload instead of a `rowid > prev_newest` incremental delta.
    full_reloads: Arc<AtomicU64>,
    /// Set to [`ANALYSIS_VERSION`] while Phase 1 drains old `library_sound_analyses`
    /// rows across chunks so live reloads read the new version atomically.
    draining_to_version: Arc<AtomicI64>,
    /// Fast in-memory cache slot; never held across database reads.
    pub(crate) loaded: Arc<Mutex<Option<Loaded>>>,
    /// Cached `ANALYSED_ALBUM_COUNT` for evicted `status_counts()` calls.
    cached_album_count: Arc<Mutex<Option<CachedAlbumCount>>>,
    /// Serialises cold/incremental rebuilds without blocking cache reads or
    /// eviction on `loaded`.
    load_lock: Arc<Mutex<()>>,
    /// Serialises cold 2D Sound Map builds without holding `loaded`.
    map_lock: Arc<Mutex<()>>,
    loads: Arc<AtomicU64>,
}

impl SoundSearch {
    /// A search over `db`, answering while `settings` has the switch on.
    #[must_use]
    pub fn new(db: Db, settings: Live<SoundAnalysisSettings>) -> Self {
        Self::sharing(db, settings, Arc::default(), Arc::default(), Arc::default())
    }

    /// A search that hears the analysis loop's writes through `changes`,
    /// in-place updates / drops through `full_reloads`, and active cutover
    /// drains through `draining_to_version`.
    pub(crate) fn sharing(
        db: Db,
        settings: Live<SoundAnalysisSettings>,
        changes: Arc<AtomicU64>,
        full_reloads: Arc<AtomicU64>,
        draining_to_version: Arc<AtomicI64>,
    ) -> Self {
        Self {
            db,
            settings,
            changes,
            full_reloads,
            draining_to_version,
            loaded: Arc::default(),
            cached_album_count: Arc::default(),
            load_lock: Arc::default(),
            map_lock: Arc::default(),
            loads: Arc::default(),
        }
    }

    /// Whether the switch is on (paused or not): the sound features
    /// answer only then. `None` while the settings cannot be read.
    #[must_use]
    pub fn switch(&self) -> Option<bool> {
        self.settings
            .read()
            .map(|section| section.sound_analysis_enabled)
    }

    /// Whether the switch is on; settings that cannot be read are a failure.
    pub fn enabled(&self) -> Result<bool, SoundError> {
        self.switch().ok_or_else(|| {
            SoundError::Failed("the sound analysis settings cannot be read".to_owned())
        })
    }

    /// The sound bench's first tuning for `user_id`.
    pub async fn bench_seed(&self, user_id: &str, since_ms: i64) -> Result<BenchSeed, SoundError> {
        let user_id = user_id.to_owned();
        let row = self
            .db
            .read("library.sound_bench_seed", move |conn| {
                let person = holdings::account(conn, &user_id)?;
                let kept = match &person {
                    Some(person) => holdings::keep(conn, person)?,
                    None => Keep::Everything,
                };
                let mut statement = conn.prepare_cached(&sql::bench_seed(kept))?;
                for (at, value) in [
                    (1, rusqlite::types::Value::from(user_id.clone())),
                    (2, since_ms.into()),
                    (3, ANALYSIS_VERSION.into()),
                ] {
                    statement.raw_bind_parameter(at, value)?;
                }
                if let Some(person) = person.filter(|_| kept == Keep::Mine) {
                    holdings::bind_view(&mut statement, &person)?;
                }
                let mut rows = statement.raw_query();
                match rows.next()? {
                    Some(row) => Ok(sql::BenchSeedRow::read(row)?),
                    None => Err(SoundError::from(rusqlite::Error::QueryReturnedNoRows)),
                }
            })
            .await?;
        let seed = match (row.track_id, row.title, row.album_id) {
            (Some(track_id), Some(title), Some(album_id)) => Some(BenchSeedTrack {
                track_id,
                title,
                artist_name: row.artist_name.unwrap_or_default(),
                album_id,
                album_title: row.album_title,
                duration_seconds: row.duration_seconds,
                art_missing: row.art_missing.unwrap_or(false),
            }),
            _ => None,
        };
        Ok(BenchSeed {
            analysis_version: row.analysis_version,
            analysed: row.analysed,
            seed,
        })
    }

    /// Public status counts over `library_sound_analyses` indexes (no admin
    /// paths, no per-user data). Never cold-loads `SoundIndex` or bumps
    /// `last_used`: reuses the resident album count when fresh, else runs an
    /// indexed count query driven from `idx_library_sound_analyses_serving`.
    pub async fn status_counts(&self) -> Result<SoundStatusCounts, SoundError> {
        let enabled = self.enabled()?;
        let resident = {
            let loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
            loaded.as_ref().map(|entry| {
                let mapped = entry
                    .index
                    .albums()
                    .iter()
                    .filter(|album| album.analysed_count >= 1)
                    .count() as u64;
                (entry.mark, mapped)
            })
        };
        let full_before = self.full_reloads.load(Ordering::Acquire);
        let full_reloads = Arc::clone(&self.full_reloads);
        let changes_ref = Arc::clone(&self.changes);
        let (row, current_mark) = self
            .db
            .read("library.sound_status_counts", move |conn| {
                let row = conn
                    .prepare_cached(sql::ANALYSED_COUNTS.text())?
                    .query_row([ANALYSIS_VERSION], sql::AnalysedCountsRow::read)?;
                // Read `changes` and `full_reloads` AFTER the snapshot so a
                // writer committing before our read and bumping `changes`
                // afterwards never produces a stale-changes mark.
                let full_after = full_reloads.load(Ordering::Acquire);
                let changes = changes_ref.load(Ordering::Acquire);
                let current_mark = SoundMark {
                    enabled,
                    catalog_revision: row.catalog_revision,
                    newest_row: row.newest_row,
                    changes,
                    full_reloads: Self::settle_full_reloads(full_before, full_after),
                };
                Ok::<_, SoundError>((row, current_mark))
            })
            .await?;

        let albums_mapped = if row.analysed_tracks <= 0 {
            0
        } else if let Some((res_mark, mapped)) = resident
            && (current_mark.full_reloads & 1) == 0
            && res_mark.enabled == current_mark.enabled
            && res_mark.catalog_revision == current_mark.catalog_revision
            && res_mark.newest_row == current_mark.newest_row
            && res_mark.full_reloads == current_mark.full_reloads
        {
            mapped
        } else {
            let cached = {
                let guard = self
                    .cached_album_count
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard
                    .filter(|c| {
                        (current_mark.full_reloads & 1) == 0
                            && c.serving_version == row.serving_version
                            && c.catalog_revision == row.catalog_revision
                            && c.newest_row == row.newest_row
                            && c.full_reloads == current_mark.full_reloads
                    })
                    .map(|c| c.albums_mapped)
            };
            if let Some(mapped) = cached {
                mapped
            } else {
                // Cold fallback walks all analysed tracks to count distinct
                // albums, so run it off the short request pool on `read_long`.
                let db = self.db.clone();
                let serving_version = row.serving_version;
                let mapped = Self::run_blocking(move || {
                    let count: i64 = db.read_long(
                        "library.sound_status_album_count",
                        &CancelFlag::never(),
                        |conn| {
                            conn.prepare_cached(sql::ANALYSED_ALBUM_COUNT.text())?
                                .query_row([serving_version], |r| r.get(0))
                                .map_err(SoundError::from)
                        },
                    )?;
                    Ok(u64::try_from(count).unwrap_or(0))
                })
                .await?;
                if (current_mark.full_reloads & 1) == 0 {
                    *self
                        .cached_album_count
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(CachedAlbumCount {
                        serving_version: row.serving_version,
                        catalog_revision: row.catalog_revision,
                        newest_row: row.newest_row,
                        full_reloads: current_mark.full_reloads,
                        albums_mapped: mapped,
                    });
                }
                mapped
            }
        };
        Ok(SoundStatusCounts {
            enabled,
            serving_version: row.serving_version,
            analysed_tracks: u64::try_from(row.analysed_tracks).unwrap_or(0),
            failed_tracks: u64::try_from(row.failed_tracks).unwrap_or(0),
            albums_mapped,
        })
    }

    /// How many times the vectors were read since the server started.
    #[must_use]
    pub fn loads(&self) -> u64 {
        self.loads.load(Ordering::Acquire)
    }

    /// Collapse a before/after seqlock read pair of `full_reloads` around a
    /// SQLite read. Any overlap settles to an odd stamp so callers refuse
    /// incremental extension and resident cache reuse until the writer commits
    /// and settles `full_reloads` even.
    fn settle_full_reloads(full_before: u64, full_after: u64) -> u64 {
        if (full_before & 1) == 1 || full_before != full_after {
            if (full_after & 1) == 1 {
                full_after
            } else {
                full_after - 1
            }
        } else {
            full_before
        }
    }

    /// A cheap mark that changes whenever the analysis can answer differently.
    pub fn mark(&self) -> Result<SoundMark, SoundError> {
        let full_before = self.full_reloads.load(Ordering::Acquire);
        let mark = self.db.read_blocking("library.sound_mark", |conn| {
            conn.prepare_cached(sql::MARK.text())?
                .query_row([], sql::Mark::read)
                .map_err(SoundError::from)
        })?;
        // Read `full_reloads` and `changes` AFTER the DB snapshot: writers arm
        // `full_reloads` odd before commit and bump `changes` after commit, so
        // reading `changes` after `MARK` prevents a pure-append writer from
        // producing a stale `changes` paired with the new `newest_row`.
        let full_after = self.full_reloads.load(Ordering::Acquire);
        let changes = self.changes.load(Ordering::Acquire);
        let full_reloads = Self::settle_full_reloads(full_before, full_after);
        Ok(SoundMark {
            enabled: self.switch() == Some(true),
            catalog_revision: mark.catalog_revision,
            newest_row: mark.newest_row,
            changes,
            full_reloads,
        })
    }

    /// Let the loaded index go.
    pub fn release(&self) {
        *self.loaded.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Drop the cached index if no search has used it for [`IDLE_EVICT`].
    /// Returns the remaining duration until eviction when an index stays
    /// resident, or `None` when no index is loaded (already unloaded or just
    /// evicted).
    pub fn evict_if_idle(&self, now: Instant) -> Option<Duration> {
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = loaded.as_ref()?;
        let elapsed = now.saturating_duration_since(entry.last_used);
        if elapsed >= IDLE_EVICT {
            *loaded = None;
            tracing::debug!("evicted idle sound search index from memory");
            None
        } else {
            Some(IDLE_EVICT - elapsed)
        }
    }

    /// Resolve a signed-in `person`'s [`AlbumAllow`] against `index`. Blocking.
    pub fn allow_for_principal(
        &self,
        person: &Principal,
        scope: SoundViewScope,
        index: &SoundIndex,
    ) -> Result<AlbumAllow, SoundError> {
        if scope == SoundViewScope::Server {
            return Ok(AlbumAllow::Everything);
        }
        self.db.read_blocking("library.sound_allow", |conn| {
            AlbumAllow::resolve_for_principal_on(conn, person, scope, index)
                .map_err(SoundError::from)
        })
    }

    /// Resolve an account's [`AlbumAllow`] by `user_id`. Blocking.
    pub fn allow_for_user_id(
        &self,
        user_id: &str,
        scope: SoundViewScope,
        index: &SoundIndex,
    ) -> Result<AlbumAllow, SoundError> {
        if scope == SoundViewScope::Server || user_id.is_empty() {
            return Ok(AlbumAllow::Everything);
        }
        self.db.read_blocking("library.sound_allow_user", |conn| {
            AlbumAllow::resolve_for_user_id_on(conn, user_id, scope, index)
                .map_err(SoundError::from)
        })
    }

    /// Hydrate display fields for returned hit track ids keeping `person`'s own
    /// library (`SoundViewScope::Mine`). Blocking.
    pub fn track_displays(
        &self,
        person: &Principal,
        track_ids: &[String],
    ) -> Result<HashMap<String, TrackDisplay>, SoundError> {
        self.track_displays_in(person, SoundViewScope::Mine, track_ids)
    }

    /// Hydrate display fields for returned hit track ids under `scope`
    /// (`Mine` filters to the caller's library; `Server` returns all hits with
    /// each track's `place` and `playable` status). Blocking.
    pub fn track_displays_in(
        &self,
        person: &Principal,
        scope: SoundViewScope,
        track_ids: &[String],
    ) -> Result<HashMap<String, TrackDisplay>, SoundError> {
        if track_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids_json = serde_json::to_string(track_ids)
            .map_err(|error| SoundError::Failed(error.to_string()))?;
        self.db
            .read_blocking("library.sound_track_displays", |conn| {
                // Keep track rows and their album places consistent in one WAL snapshot.
                let kept = match scope {
                    SoundViewScope::Server => Keep::Everything,
                    SoundViewScope::Mine => holdings::keep(conn, person)?,
                };
                let mut stmt = conn.prepare_cached(&sql::track_displays(kept))?;
                stmt.raw_bind_parameter(1, &ids_json)?;
                if kept == Keep::Mine {
                    holdings::bind_view(&mut stmt, person)?;
                }
                let mut rows = stmt.raw_query();
                let mut raw_rows = Vec::with_capacity(track_ids.len());
                while let Some(row) = rows.next()? {
                    raw_rows.push(sql::TrackDisplayRow::read(row)?);
                }
                let places = match scope {
                    SoundViewScope::Mine => HashMap::new(),
                    SoundViewScope::Server => {
                        let album_ids: Vec<String> =
                            raw_rows.iter().map(|r| r.album_id.clone()).collect();
                        album_places_on(conn, person, &album_ids)?
                    }
                };
                let mut out = HashMap::with_capacity(raw_rows.len());
                for row in raw_rows {
                    let place = match scope {
                        SoundViewScope::Mine => LibraryPlace::Yours,
                        SoundViewScope::Server => places
                            .get(&row.album_id)
                            .copied()
                            .unwrap_or(LibraryPlace::OnServer),
                    };
                    let playable = is_playable_in_library(person, place);
                    out.insert(
                        row.track_id.clone(),
                        TrackDisplay {
                            track_id: row.track_id,
                            title: row.title,
                            artist_name: row.artist_name,
                            album_id: row.album_id,
                            album_title: row.album_title,
                            duration_seconds: row.duration_seconds,
                            disc_number: (row.disc_number > 0).then_some(row.disc_number),
                            track_number: (row.track_number > 0).then_some(row.track_number),
                            place,
                            playable,
                        },
                    );
                }
                Ok(out)
            })
    }

    /// The index now, loaded again only when the mark moved. Uses
    /// [`Arc::try_unwrap`] during incremental updates so uncontended swaps
    /// append in place with zero 2x RAM spike. Blocking.
    pub fn index(&self) -> Result<Option<Arc<SoundIndex>>, SoundError> {
        if !self.enabled()? {
            self.release();
            return Ok(None);
        }
        let mark = self.mark()?;
        let now = Instant::now();
        {
            let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = loaded.as_mut()
                && entry.mark == mark
            {
                entry.last_used = now;
                return Ok(Some(Arc::clone(&entry.index)));
            }
        }
        let _loading = self
            .load_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.enabled()? {
            self.release();
            return Ok(None);
        }
        let mark = self.mark()?;
        let prev = {
            let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = loaded.as_mut()
                && entry.mark == mark
            {
                entry.last_used = Instant::now();
                return Ok(Some(Arc::clone(&entry.index)));
            }
            let can_extend = loaded.as_ref().is_some_and(|entry| {
                entry.mark.enabled
                    && entry.mark.catalog_revision == mark.catalog_revision
                    && (mark.full_reloads & 1) == 0
                    && entry.mark.full_reloads == mark.full_reloads
                    && mark.newest_row >= entry.mark.newest_row
            });
            if can_extend {
                if let Some(entry) = loaded.as_mut()
                    && mark.newest_row == entry.mark.newest_row
                {
                    // Zero-delta refresh (e.g. `changes` advanced with identical
                    // `newest_row`, `catalog_revision`, and `full_reloads`):
                    // update `entry.mark` in place without evicting `SoundIndex` or `map_2d`.
                    entry.mark = mark;
                    entry.last_used = Instant::now();
                    return Ok(Some(Arc::clone(&entry.index)));
                }
                loaded
                    .as_ref()
                    .map(|entry| (entry.mark, Arc::clone(&entry.index), entry.map_2d.clone()))
            } else {
                *loaded = None;
                None
            }
        };

        let started = Instant::now();
        let incremental = if let Some((prev_mark, prev_index, prev_map_2d)) = prev {
            let (version, delta) = self
                .db
                .read_blocking("library.sound_search_delta", |conn| {
                    let version =
                        super::effective_serving_version(&self.draining_to_version, conn)?;
                    if version != prev_index.analysis_version() {
                        return Ok::<_, SoundError>((version, None));
                    }
                    let rows = conn
                        .prepare_cached(sql::SEARCH_TRACKS_SINCE.text())?
                        .query_map(
                            rusqlite::params![version, prev_mark.newest_row],
                            sql::SearchTrack::read,
                        )?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok((version, Some(rows)))
                })?;
            match delta {
                Some(rows) if version == prev_index.analysis_version() => {
                    if rows.is_empty() {
                        Some((version, prev_index, prev_map_2d))
                    } else {
                        // Drop the cache slot's Arc reference so `Arc::try_unwrap`
                        // reuses the allocation in place whenever no reader holds it.
                        {
                            let mut loaded =
                                self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
                            if loaded
                                .as_ref()
                                .is_some_and(|entry| Arc::ptr_eq(&entry.index, &prev_index))
                            {
                                *loaded = None;
                            }
                        }
                        let mut next =
                            Arc::try_unwrap(prev_index).unwrap_or_else(|arc| (*arc).clone());
                        next.append_rows(rows);
                        Some((version, Arc::new(next), None))
                    }
                }
                _ => {
                    self.release();
                    None
                }
            }
        } else {
            None
        };

        let (version, index, map_2d) = match incremental {
            Some(triple) => triple,
            None => {
                let (version, mut index) = self.db.read_long(
                    "library.sound_search_load",
                    &CancelFlag::never(),
                    // The version and its rows must agree, as in `vectors`.
                    |conn| {
                        let version =
                            super::effective_serving_version(&self.draining_to_version, conn)?;
                        let count_i64: i64 = conn
                            .prepare_cached(sql::SEARCH_TRACK_COUNT.text())?
                            .query_row([version], |row| row.get(0))?;
                        let count = usize::try_from(count_i64.max(0)).unwrap_or(0);
                        if count == 0 {
                            return Ok::<_, SoundError>((version, SoundIndex::empty(version, 0)));
                        }
                        let mut index = SoundIndex::empty(version, count);
                        let mut state = index.begin_append();
                        let mut stmt = conn.prepare_cached(sql::SEARCH_TRACKS.text())?;
                        let mut rows = stmt.query([version])?;
                        while let Some(row) = rows.next()? {
                            index.push_row(&mut state, sql::SearchTrack::read(row)?);
                        }
                        index.finish_append(state);
                        Ok::<_, SoundError>((version, index))
                    },
                )?;
                index.shrink_after_cold_load();
                (version, Arc::new(index), None)
            }
        };

        if !self.enabled()? {
            self.release();
            return Ok(None);
        }
        self.loads.fetch_add(1, Ordering::AcqRel);
        tracing::info!(
            tracks = index.len(),
            albums = index.album_count(),
            version,
            millis = started.elapsed().as_millis() as u64,
            "track sounds loaded for search"
        );
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        let map_2d = map_2d.or_else(|| {
            loaded
                .as_ref()
                .filter(|entry| Arc::ptr_eq(&entry.index, &index))
                .and_then(|entry| entry.map_2d.clone())
        });
        *loaded = Some(Loaded {
            mark,
            index: Arc::clone(&index),
            map_2d,
            last_used: Instant::now(),
        });
        Ok(Some(index))
    }

    /// Return the shared 2D Sound Map for `index`, computing it lazily once
    /// outside the cache lock (`map_lock` singleflights concurrent cold builds)
    /// and cloning its `Arc<[MapPoint]>` handle in O(1) until the index reloads
    /// or appends rows.
    fn cached_map_for(&self, index: &Arc<SoundIndex>) -> AlbumMap2D {
        {
            let loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = loaded.as_ref()
                && Arc::ptr_eq(&entry.index, index)
                && let Some(map) = entry.map_2d.as_ref()
            {
                return map.clone();
            }
        }
        let _building = self.map_lock.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = loaded.as_ref()
                && Arc::ptr_eq(&entry.index, index)
                && let Some(map) = entry.map_2d.as_ref()
            {
                return map.clone();
            }
        }
        let built = AlbumMap2D::build(index);
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = loaded.as_mut()
            && Arc::ptr_eq(&entry.index, index)
        {
            return entry.map_2d.get_or_insert(built).clone();
        }
        built
    }

    async fn run_blocking<T: Send + 'static>(
        work: impl FnOnce() -> Result<T, SoundError> + Send + 'static,
    ) -> Result<T, SoundError> {
        crate::http::spawn_raw(work)
            .await
            .map_err(|error| SoundError::Failed(error.to_string()))?
    }

    /// Run pure CPU work over an already-held [`SoundIndex`] on the blocking
    /// pool so callers never scan vectors on a Tokio async worker thread.
    pub async fn run_cpu<T: Send + 'static>(
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, SoundError> {
        Self::run_blocking(move || Ok(work())).await
    }

    /// Async handle returning the current [`SoundIndex`] snapshot (`None` when off).
    pub async fn index_snapshot(&self) -> Result<Option<Arc<SoundIndex>>, SoundError> {
        let search = self.clone();
        Self::run_blocking(move || search.index()).await
    }

    /// Run a pure CPU read over the active [`SoundIndex`] snapshot on the
    /// blocking pool (`None` when sound analysis is off).
    pub async fn query_index<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Arc<SoundIndex>) -> T + Send + 'static,
    ) -> Result<Option<T>, SoundError> {
        let search = self.clone();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            Ok(Some(work(&index)))
        })
        .await
    }

    /// Run a caller-scoped CPU read over the active [`SoundIndex`] and
    /// caller's resolved [`AlbumAllow`] on the blocking pool (`None` when
    /// sound analysis is off).
    pub async fn query_index_for<T: Send + 'static>(
        &self,
        person: &Principal,
        scope: SoundViewScope,
        work: impl FnOnce(&Arc<SoundIndex>, &AlbumAllow) -> T + Send + 'static,
    ) -> Result<Option<T>, SoundError> {
        let search = self.clone();
        let person = person.clone();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            let allow = search.allow_for_principal(&person, scope, &index)?;
            Ok(Some(work(&index, &allow)))
        })
        .await
    }

    /// Run a user-id-scoped CPU read over the active [`SoundIndex`] and
    /// resolved [`AlbumAllow`] on the blocking pool (`None` when sound
    /// analysis is off).
    pub async fn query_index_for_user<T: Send + 'static>(
        &self,
        user_id: &str,
        scope: SoundViewScope,
        work: impl FnOnce(&Arc<SoundIndex>, &AlbumAllow) -> T + Send + 'static,
    ) -> Result<Option<T>, SoundError> {
        let search = self.clone();
        let user_id = user_id.to_owned();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            let allow = search.allow_for_user_id(&user_id, scope, &index)?;
            Ok(Some(work(&index, &allow)))
        })
        .await
    }

    /// Async A-to-B Sonic Journey scoped to `person` and `scope`.
    pub async fn journey(
        &self,
        person: &Principal,
        scope: SoundViewScope,
        start: &str,
        end: &str,
        count: usize,
    ) -> Result<Option<JourneyPath>, SoundError> {
        let search = self.clone();
        let person = person.clone();
        let start = start.to_owned();
        let end = end.to_owned();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            let allow = search.allow_for_principal(&person, scope, &index)?;
            if scope == SoundViewScope::Mine
                && (!index
                    .track(&start)
                    .is_some_and(|t| allow.allows(t.album_idx))
                    || !index.track(&end).is_some_and(|t| allow.allows(t.album_idx)))
            {
                return Ok(None);
            }
            Ok(index.journey(&start, &end, &allow, count, &|_| false))
        })
        .await
    }

    /// Async 2D Sound Map projection scoped to `person` and `scope`.
    pub async fn map_for_view(
        &self,
        person: &Principal,
        scope: SoundViewScope,
    ) -> Result<Option<SoundMapProjection>, SoundError> {
        let search = self.clone();
        let person = person.clone();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            let allow = search.allow_for_principal(&person, scope, &index)?;
            let map = search.cached_map_for(&index);
            Ok(Some(project_with_map(&index, &map, &allow)))
        })
        .await
    }

    /// Async similar albums by ear scoped to `person` and `scope`.
    pub async fn similar_albums(
        &self,
        person: &Principal,
        scope: SoundViewScope,
        album_id: &str,
        limit: usize,
    ) -> Result<Option<Vec<SimilarAlbumHit>>, SoundError> {
        let search = self.clone();
        let person = person.clone();
        let album_id = album_id.to_owned();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            let allow = search.allow_for_principal(&person, scope, &index)?;
            Ok(index.similar_albums(&album_id, &allow, limit))
        })
        .await
    }

    /// Async curated tag co-occurrence summary scoped to `person` and `scope`.
    pub async fn tags_summary(
        &self,
        person: &Principal,
        scope: SoundViewScope,
        selected: Vec<CuratedSoundTag>,
    ) -> Result<Option<TagsSummary>, SoundError> {
        let search = self.clone();
        let person = person.clone();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            let allow = search.allow_for_principal(&person, scope, &index)?;
            let (matching_tracks, tags) = index.tag_counts(&selected, &allow);
            Ok(Some(TagsSummary {
                analysis_version: index.analysis_version(),
                matching_tracks,
                tags,
            }))
        })
        .await
    }

    /// Async curated multi-tag tracks query scoped to `person` and `scope`.
    pub async fn tags_tracks(
        &self,
        person: &Principal,
        scope: SoundViewScope,
        selected: Vec<CuratedSoundTag>,
        skip_rested: HashSet<String>,
        limit: usize,
    ) -> Result<Option<Vec<TaggedTrackHit>>, SoundError> {
        let search = self.clone();
        let person = person.clone();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            let allow = search.allow_for_principal(&person, scope, &index)?;
            Ok(Some(index.track_tags_query(
                &selected,
                &allow,
                &skip_rested,
                limit,
            )))
        })
        .await
    }

    /// Async cosine distance between two analysed tracks.
    pub async fn distance_between(&self, a: &str, b: &str) -> Result<Option<f32>, SoundError> {
        let search = self.clone();
        let a = a.to_owned();
        let b = b.to_owned();
        Self::run_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            Ok(index.distance_between(&a, &b))
        })
        .await
    }
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
