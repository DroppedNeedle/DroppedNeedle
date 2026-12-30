//! What each library track sounds like, worked out once in the background
//! when an admin turns sound analysis on, so the app can find songs that
//! sound alike.
//!
//! The sound analysis loop reads only the library's own files, beneath
//! their library folder through the no-follow opener, never a preview, a
//! stream or any other music, and never writes a file. Each file is
//! decoded as a stream and handed to the [`SoundEngine`], which prepares it
//! and runs it through the `MSD_musicnn` model one patch at a time; the
//! result is a row in `library_sound_analyses`: the track vector (the mean
//! of the patches' 200 values) and the 50 tag scores, at the analysis
//! version.
//!
//! It is opt-in and off by default, and gives way: it rests after each
//! file as long as the file took, never runs while the loudness loop has
//! files due (so the two stay at about half a core together), stops for a
//! running scan and while anyone plays through a transcode, and skips
//! library folders that are not there. Pause stops it and keeps the switch
//! on; what is analysed keeps serving. Off stops it within one file, keeps
//! its rows, and turns the reads off.
//!
//! A row counts only while its stat revision is its track's, so a changed
//! file is analysed again and a moved one is not. A file that does not
//! decode, takes too long, or is shorter than one patch keeps a row saying
//! why and is not tried again until it changes.
//!
//! Every row carries its [`ANALYSIS_VERSION`]. A new version wipes nothing:
//! the rows of the old one keep answering until the new one covers every
//! indexed track, then they are dropped. A read takes one version, never a
//! mix. A vector is never a track's identity: nothing merges, links or
//! de-duplicates tracks by it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{CancelFlag, Db, Lane};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;

use crate::loudness::Loudness;
use crate::sweep::{CheckedFile, FILE_BUDGET, WaitTracker, check_due_file, present_roots, stat};
use crate::wiring::{LibraryCore, ScanCoordinator};

mod index;
pub mod map;
pub mod models;
pub mod path;
mod run;
pub mod scope;
pub mod search;
pub(crate) mod sql;
pub mod tags;
mod topk;
mod vectors;

pub use crate::sweep::{PACE, Pace};
pub use index::SoundIndex;
pub use map::{AlbumMap2D, MapRegionLabel, SoundMapProjection, album_track_offsets};
pub use models::{
    ANALYSIS_VERSION, AlchemyHit, AlchemyResult, Closeness, Coverage, EMBEDDING, LastNotAnalysed,
    MODEL, MODEL_LABEL, Neighbour, PassReport, SECONDS_PER_TRACK, SimilarAlbumHit, SoundAlbum,
    SoundArtist, SoundEngine, SoundError, SoundMark, SoundOutcome, SoundState, SoundStatus,
    SoundStatusCounts, SoundTrack, SoundVectors, SoundWaitReason, StoredSound, TAG_COUNT, TAGS,
    TagCount, TaggedTrackHit, TagsSummary, TrackDisplay, TrackSound, Unanalysed,
};
pub use path::{
    JourneyBias, JourneyOptions, JourneyPath, JourneyStep, RerollHopHit, reroll_hop,
    reroll_hop_from_shortlist, reroll_hop_shortlist,
};
pub use run::{SOUND_JOB, spawn_on};
pub use scope::{
    AlbumAllow, RawSoundLayoutStats, SoundLayoutStats, SoundViewScope, global_stat_metrics_on,
    stat_metrics_for_principal_on, stat_metrics_for_principal_with_global_on,
};
pub use search::SoundSearch;
pub use tags::{CURATED_TAG_VERSION, CuratedSoundTag, MapLabelTag, TagStats};
pub use vectors::dot200;

/// The API error code sound routes answer while sound analysis is off.
pub const SOUND_ANALYSIS_OFF: &str = "SOUND_ANALYSIS_OFF";
/// The API error code sound routes answer while sound analysis settings cannot
/// be read.
pub const SOUND_ANALYSIS_UNREADABLE: &str = "SOUND_ANALYSIS_UNREADABLE";

/// Tracks read from the database at a time; their results go back in one
/// short write.
const BATCH: usize = 10;
/// Results held while the database is busy before a pass reads no more.
const MOST_HELD: usize = 100;
/// Maximum old-version analysis or curated-tag rows deleted per background
/// writer turn during version cutover.
const DRAIN_CHUNK: usize = 500;

/// The analysis version sound reads currently answer from on `conn`: the
/// newest older version while [`ANALYSIS_VERSION`] does not cover the library
/// yet, else [`ANALYSIS_VERSION`]. Exposed so higher crates (such as Smart
/// Playlists in `catalog/`) never name `library_sound_analyses` directly.
pub fn serving_version_on(conn: &rusqlite::Connection) -> rusqlite::Result<i64> {
    conn.prepare_cached(sql::SERVING_VERSION.text())?
        .query_row([ANALYSIS_VERSION], |row| row.get::<_, i64>(0))
}

/// The analysis version live sound reads answer from while a cutover drain
/// may be in progress: flips immediately to [`ANALYSIS_VERSION`] once Phase 1
/// starts draining old rows so concurrent readers never see a half-drained
/// old version.
pub(super) fn effective_serving_version(
    draining_to_version: &AtomicI64,
    conn: &rusqlite::Connection,
) -> rusqlite::Result<i64> {
    if draining_to_version.load(Ordering::Acquire) == ANALYSIS_VERSION {
        return Ok(ANALYSIS_VERSION);
    }
    serving_version_on(conn)
}

/// Carry a track's sound analysis and materialized curated sound tags forward
/// from `old_stat_revision` to `new_stat_revision` inside the caller's
/// transaction when a publish proved the track's audio payload remained
/// byte-identical.
pub(crate) fn carry_forward_stat(
    conn: &rusqlite::Connection,
    track_id: &str,
    old_stat_revision: &str,
    new_stat_revision: &str,
) -> rusqlite::Result<usize> {
    if old_stat_revision == new_stat_revision {
        return Ok(0);
    }
    let moved = conn
        .prepare_cached(sql::CARRY_FORWARD_STAT.text())?
        .execute(rusqlite::params![
            track_id,
            old_stat_revision,
            new_stat_revision
        ])?;
    let moved_tags = conn
        .prepare_cached(sql::CARRY_FORWARD_TAG_STAT.text())?
        .execute(rusqlite::params![
            track_id,
            old_stat_revision,
            new_stat_revision
        ])?;
    if moved > 0 || moved_tags > 0 {
        droppedneedle_kernel::db::notify_on_commit(droppedneedle_kernel::db::topics::SOUND);
    }
    Ok(moved)
}

/// Delete a track's sound analysis and materialized curated sound tags at
/// `stat_revision` inside the caller's transaction when a publish cannot
/// verify the audio stayed byte-identical and the placed file landed on the
/// same stat revision.
pub(crate) fn invalidate_stat(
    conn: &rusqlite::Connection,
    track_id: &str,
    stat_revision: &str,
) -> rusqlite::Result<usize> {
    let dropped = conn
        .prepare_cached(sql::INVALIDATE_STAT.text())?
        .execute(rusqlite::params![track_id, stat_revision])?;
    let dropped_tags = conn
        .prepare_cached(sql::INVALIDATE_TAG_STAT.text())?
        .execute(rusqlite::params![track_id, stat_revision])?;
    if dropped > 0 || dropped_tags > 0 {
        droppedneedle_kernel::db::notify_on_commit(droppedneedle_kernel::db::topics::SOUND);
    }
    Ok(dropped)
}

/// What the loop last reported, kept in memory only.
#[derive(Debug, Clone, Copy, Default)]
struct Activity {
    /// Waiting for this, when it is.
    waiting: Option<SoundWaitReason>,
    /// The last pass found nothing to do.
    done: bool,
    /// A pass has run since the server started.
    started: bool,
    /// The mean time one file took lately, rest included.
    per_track: Option<f64>,
}

/// One result waiting to be kept.
#[derive(Debug, Clone)]
struct Found {
    track_id: String,
    stat_revision: String,
    outcome: SoundOutcome,
    sound: Option<TrackSound>,
    seconds: f64,
    at_ms: i64,
}

/// What the loop keeps between passes: results the database was too busy
/// to take; files waiting out a failed read, by track and stat revision;
/// and library folders left alone while their files are not there.
#[derive(Debug, Default)]
pub struct Sweep {
    held: Vec<Found>,
    waits: WaitTracker,
    /// Revision of [`crate::loudness::WAKEUP`] when `loudness.files_due()`
    /// last answered `false`. Cleared when the wakeup advances so `holds_back`
    /// skips re-scanning `local_tracks` before every track while loudness is
    /// caught up.
    loudness_clear_at: Option<u64>,
}

/// Whether a batch went on to its end.
enum Flow {
    Go,
    Stop(Option<SoundWaitReason>),
}

/// The admin's switch and pause as the loop reads them now.
enum Switch {
    On,
    Off,
    Paused,
    Unreadable,
}

/// Two-phase even/odd seqlock guard on [`SoundAnalysis::full_reloads`].
///
/// Created outside a `write_blocking` call and armed inside the transaction
/// before commit (`2k -> 2k + 1`). Dropping the guard after `write_blocking`
/// returns settles the counter to the next even generation (`2k + 1 -> 2k + 2`),
/// even on error or unwind, and strictly before `changes` advances.
struct FullReloadGuard {
    counter: Arc<AtomicU64>,
    armed: bool,
}

impl FullReloadGuard {
    fn new(counter: Arc<AtomicU64>) -> Self {
        Self {
            counter,
            armed: false,
        }
    }

    fn arm(&mut self) {
        if !self.armed {
            self.counter.fetch_add(1, Ordering::Release);
            self.armed = true;
        }
    }
}

impl Drop for FullReloadGuard {
    fn drop(&mut self) {
        if self.armed {
            self.counter.fetch_add(1, Ordering::Release);
        }
    }
}

/// Guard pinning [`SoundAnalysis::draining_to_version`] to [`ANALYSIS_VERSION`]
/// across the chunked Phase 1 drain. Before any old-version row is deleted,
/// early exit or unwind resets the pin to `0`; once at least one chunk has
/// been deleted (`keep_pinned`), early exit on error (e.g. `Busy`) or stop
/// leaves the pin active so readers never fall back to a half-drained old
/// version until Phase 1 finishes (`finish`).
struct DrainingGuard {
    target: Arc<AtomicI64>,
    clear_on_drop: bool,
}

impl DrainingGuard {
    fn new(target: Arc<AtomicI64>) -> Self {
        Self {
            target,
            clear_on_drop: false,
        }
    }

    fn arm(&mut self, version: i64) {
        let prev = self.target.swap(version, Ordering::AcqRel);
        self.clear_on_drop = prev != version;
    }

    fn keep_pinned(&mut self) {
        self.clear_on_drop = false;
    }

    fn finish(&mut self) {
        self.target.store(0, Ordering::Release);
        self.clear_on_drop = false;
    }
}

impl Drop for DrainingGuard {
    fn drop(&mut self) {
        if self.clear_on_drop {
            self.target.store(0, Ordering::Release);
        }
    }
}

/// The sound analysis service: the loop's passes, its status and the
/// reads the sound features use.
#[derive(Clone)]
pub struct SoundAnalysis {
    db: Db,
    core: LibraryCore,
    coordinator: Arc<ScanCoordinator>,
    loudness: Loudness,
    settings: Live<SoundAnalysisSettings>,
    clock: Arc<dyn Clock>,
    activity: Arc<Mutex<Activity>>,
    /// Moved after every write that kept or dropped rows, for [`SoundMark`].
    changes: Arc<AtomicU64>,
    /// Two-phase even/odd seqlock counter for in-place updates and old-version
    /// drops: armed to odd before commit and settled to even after
    /// `write_blocking` returns so [`SoundSearch`] runs a full reload.
    full_reloads: Arc<AtomicU64>,
    /// Set to [`ANALYSIS_VERSION`] while Phase 1 drains old `library_sound_analyses`
    /// rows across chunks so live sound reads flip atomically to the new version.
    draining_to_version: Arc<AtomicI64>,
    /// The search over what is analysed, which hears `changes`, `full_reloads`,
    /// and `draining_to_version`.
    search: SoundSearch,
}

fn coverage_of(row: &sql::Coverage) -> Coverage {
    let count = |value: i64| u64::try_from(value).unwrap_or(0);
    Coverage {
        tracks: count(row.tracks),
        analysed: count(row.analysed),
        not_analysed: count(row.not_analysed),
    }
}

fn stored(row: sql::Vector) -> Option<StoredSound> {
    let vector = models::decode_vector(&row.vector);
    if vector.is_none() || row.tags.len() != TAG_COUNT {
        tracing::warn!(
            track_id = row.track_id,
            "a stored track sound does not read; it is left out"
        );
    }
    Some(StoredSound {
        vector: vector?,
        tags: (row.tags.len() == TAG_COUNT).then_some(row.tags)?,
        track_id: row.track_id,
    })
}

impl SoundAnalysis {
    pub(crate) fn new(
        db: Db,
        core: LibraryCore,
        coordinator: Arc<ScanCoordinator>,
        loudness: Loudness,
        settings: Live<SoundAnalysisSettings>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let changes: Arc<AtomicU64> = Arc::default();
        let full_reloads: Arc<AtomicU64> = Arc::default();
        let draining_to_version: Arc<AtomicI64> = Arc::default();
        Self {
            search: SoundSearch::sharing(
                db.clone(),
                settings.clone(),
                Arc::clone(&changes),
                Arc::clone(&full_reloads),
                Arc::clone(&draining_to_version),
            ),
            db,
            core,
            coordinator,
            loudness,
            settings,
            clock,
            activity: Arc::default(),
            changes,
            full_reloads,
            draining_to_version,
        }
    }

    /// The search over what is analysed.
    #[must_use]
    pub fn search(&self) -> &SoundSearch {
        &self.search
    }

    fn switch(&self) -> Switch {
        match self.settings.read() {
            None => Switch::Unreadable,
            Some(section) if !section.sound_analysis_enabled => Switch::Off,
            Some(section) if section.sound_analysis_paused => Switch::Paused,
            Some(_) => Switch::On,
        }
    }

    /// Whether the switch is on (paused or not): the sound features answer
    /// only then.
    fn enabled(&self) -> bool {
        matches!(self.switch(), Switch::On | Switch::Paused)
    }

    fn note(&self, change: impl FnOnce(&mut Activity)) {
        change(&mut self.activity.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// Analyse every due file until none is left, something holds the
    /// loop back, or `stop` answers true; `busy` answers true while
    /// someone plays through a transcode. After each file it calls `rest`
    /// with how long to rest, which answers false to stop. Results are kept
    /// after every [`BATCH`] files; a busy database holds them in `sweep`
    /// for a later write. `engine` loads its models before the first file
    /// and lets them go once caught up or switched off. Blocking.
    pub fn pass(
        &self,
        sweep: &mut Sweep,
        engine: &mut dyn SoundEngine,
        pace: &Pace,
        stop: &dyn Fn() -> bool,
        busy: &dyn Fn() -> bool,
        rest: &dyn Fn(Duration) -> bool,
    ) -> Result<PassReport, SoundError> {
        self.pass_inner(sweep, engine, pace, stop, busy, rest, &|| {}, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn pass_inner(
        &self,
        sweep: &mut Sweep,
        engine: &mut dyn SoundEngine,
        pace: &Pace,
        stop: &dyn Fn() -> bool,
        busy: &dyn Fn() -> bool,
        rest: &dyn Fn(Duration) -> bool,
        heartbeat: &dyn Fn(),
        skip_tag_backfill: bool,
    ) -> Result<PassReport, SoundError> {
        let mut report = PassReport::default();
        self.note(|activity| activity.started = true);
        // Zero-ONNX curated tag backfill runs before `holds_back` whenever
        // sound analysis is on or paused, covering both the serving version
        // and `ANALYSIS_VERSION` (skipped when `run.rs` drives backfill retries).
        if !skip_tag_backfill && matches!(self.switch(), Switch::On | Switch::Paused) {
            match self.backfill_curated_tags(stop, heartbeat) {
                Ok(_) => {}
                Err(SoundError::Busy(_)) => {}
                Err(error) => return Err(error),
            }
        }
        match self.keep_held(sweep) {
            Ok(kept) => report.kept += kept,
            Err(SoundError::Busy(cause)) if sweep.held.len() >= MOST_HELD => {
                return Err(SoundError::Busy(cause));
            }
            Err(SoundError::Busy(_)) => {}
            Err(error) => return Err(error),
        }
        loop {
            if let Flow::Stop(reason) = self.holds_back(sweep, stop, busy, engine)? {
                report.held_back = reason;
                return Ok(report);
            }
            let due = self.next_batch(sweep)?;
            if due.is_empty() && !sweep.held.is_empty() {
                // The last results wait for a busy database: not done yet.
                return Err(SoundError::Busy(format!(
                    "{} sound results wait to be kept",
                    sweep.held.len()
                )));
            }
            if due.is_empty() {
                self.finish_pass(&mut report, sweep, engine, stop, heartbeat)?;
                return Ok(report);
            }
            engine.ensure_loaded().map_err(SoundError::Failed)?;
            self.note(|activity| {
                activity.waiting = None;
                activity.done = false;
            });
            let mut batch = PassReport::default();
            let flow =
                self.analyse_batch(due, sweep, engine, pace, stop, busy, rest, &mut batch)?;
            let kept = self.keep_held(sweep);
            if let Ok(count) = kept {
                batch.kept += count;
            }
            batch.log();
            report.add(&batch);
            match kept {
                Ok(_) => {}
                Err(SoundError::Busy(cause)) if sweep.held.len() < MOST_HELD => {
                    tracing::info!(%cause, held = sweep.held.len(), "sound results wait: the database is busy");
                }
                Err(error) => return Err(error),
            }
            if let Flow::Stop(reason) = flow {
                report.held_back = reason;
                return Ok(report);
            }
        }
    }

    /// Nothing is due under the folders that are there: unload the ONNX
    /// models so idle installs do not keep ~25-40 MB of compiled model plans
    /// resident (reloading takes ~40 ms on demand), drop the rows of other
    /// versions once this one covers the library, and say whether tracks are
    /// left under a folder that is not there (or is left alone while its
    /// files are not). Files waiting out a failed read do not count: they are
    /// tried again by themselves.
    fn finish_pass(
        &self,
        report: &mut PassReport,
        sweep: &mut Sweep,
        engine: &mut dyn SoundEngine,
        stop: &dyn Fn() -> bool,
        heartbeat: &dyn Fn(),
    ) -> Result<(), SoundError> {
        report.finished = true;
        engine.unload();
        let serving = self.db.read_blocking("library.sound_serving", |conn| {
            serving_version_on(conn).map_err(SoundError::from)
        })?;
        let library_reads = self.core.library.read().is_some();
        let named = self.core.live_registry().root_paths();
        // Phase 0 + Phase 1: once every indexed track under configured roots
        // has a row at `ANALYSIS_VERSION`, drain old `library_sound_analyses`
        // rows in bounded 500-row background turns before touching old tags.
        // No folder named, or a library section that does not read (the
        // registry then keeps what it had, empty at boot), says nothing
        // about coverage: the old rows stay.
        let mut dropped = 0usize;
        if serving != ANALYSIS_VERSION && library_reads && !named.is_empty() {
            let roots = self.configured_roots()?;
            let uncovered =
                self.db
                    .read_long("library.sound_uncovered", &CancelFlag::never(), |conn| {
                        conn.prepare_cached(sql::HAS_UNCOVERED_INDEXED.text())?
                            .query_row(rusqlite::params![ANALYSIS_VERSION, roots], |row| {
                                row.get::<_, bool>(0)
                            })
                            .map_err(SoundError::from)
                    })?;
            if !uncovered {
                {
                    let mut full_reload = FullReloadGuard::new(Arc::clone(&self.full_reloads));
                    let mut draining = DrainingGuard::new(Arc::clone(&self.draining_to_version));
                    full_reload.arm();
                    draining.arm(ANALYSIS_VERSION);
                    while !stop() {
                        let old_ver = self.db.read_blocking("library.sound_serving", |conn| {
                            serving_version_on(conn).map_err(SoundError::from)
                        })?;
                        if old_ver == ANALYSIS_VERSION {
                            draining.finish();
                            break;
                        }
                        while !stop() {
                            let deleted = self.db.write_blocking(
                                Lane::Background,
                                "library.sound_drop_old",
                                |tx| {
                                    let deleted = tx
                                        .prepare_cached(sql::DROP_OLD_ANALYSES_CHUNK.text())?
                                        .execute([old_ver])
                                        .map_err(SoundError::from)?;
                                    if deleted > 0 {
                                        droppedneedle_kernel::db::notify_on_commit(
                                            droppedneedle_kernel::db::topics::SOUND,
                                        );
                                    }
                                    Ok::<_, SoundError>(deleted)
                                },
                            )?;
                            if deleted > 0 {
                                dropped += deleted;
                                draining.keep_pinned();
                            }
                            heartbeat();
                            if deleted < DRAIN_CHUNK {
                                break;
                            }
                        }
                    }
                }
                if dropped > 0 {
                    self.changes.fetch_add(1, Ordering::AcqRel);
                    tracing::info!(
                        dropped,
                        version = ANALYSIS_VERSION,
                        "the new sound analysis covers the library; the old rows are dropped"
                    );
                }
            }
        }
        // Phase 2: once `library_sound_analyses` serves `ANALYSIS_VERSION`,
        // drain any old `library_track_sound_tags` rows in bounded 500-row
        // chunks. Also runs when `serving == ANALYSIS_VERSION` on entry to
        // heal orphaned old tags left by a crash after Phase 1, with zero
        // writer locks when clean.
        let serving_now = if serving == ANALYSIS_VERSION {
            ANALYSIS_VERSION
        } else {
            self.db.read_blocking("library.sound_serving", |conn| {
                serving_version_on(conn).map_err(SoundError::from)
            })?
        };
        if serving_now == ANALYSIS_VERSION {
            self.draining_to_version.store(0, Ordering::Release);
            while !stop() {
                let old_tag_ver =
                    self.db
                        .read_blocking("library.sound_old_tag_version", |conn| {
                            conn.prepare_cached(sql::OLD_TAG_VERSION.text())?
                                .query_row([ANALYSIS_VERSION], |row| row.get::<_, i64>(0))
                                .map_err(SoundError::from)
                        })?;
                if old_tag_ver == ANALYSIS_VERSION {
                    break;
                }
                while !stop() {
                    let deleted = self.db.write_blocking(
                        Lane::Background,
                        "library.sound_drop_old_tags",
                        |tx| {
                            let deleted = tx
                                .prepare_cached(sql::DROP_OLD_TAG_VERSIONS_CHUNK.text())?
                                .execute([old_tag_ver])
                                .map_err(SoundError::from)?;
                            if deleted > 0 {
                                droppedneedle_kernel::db::notify_on_commit(
                                    droppedneedle_kernel::db::topics::SOUND,
                                );
                            }
                            Ok::<_, SoundError>(deleted)
                        },
                    )?;
                    heartbeat();
                    if deleted < DRAIN_CHUNK {
                        break;
                    }
                }
            }
        }
        let present: HashSet<String> = present_roots(&self.core)
            .into_iter()
            .filter(|root| !sweep.waits.is_root_waiting(root))
            .collect();
        let away: Vec<String> = self
            .core
            .live_registry()
            .root_paths()
            .into_keys()
            .filter(|root| !present.contains(root))
            .collect();
        let left = !away.is_empty() && {
            let away = serde_json::to_string(&away)
                .map_err(|error| SoundError::Failed(error.to_string()))?;
            self.db
                .read_long("library.sound_any_due", &CancelFlag::never(), |conn| {
                    conn.prepare_cached(sql::ANY_DUE.text())?
                        .query_row(rusqlite::params![ANALYSIS_VERSION, away], |row| {
                            row.get::<_, bool>(0)
                        })
                        .map_err(SoundError::from)
                })?
        };
        if left {
            // A missing library folder may hold unmeasured files when it
            // returns without firing a scan wakeup.
            sweep.loudness_clear_at = None;
        }
        let reason = left.then_some(SoundWaitReason::FolderMissing);
        report.held_back = reason;
        self.note(|activity| {
            activity.waiting = reason;
            activity.done = !left;
        });
        Ok(())
    }

    /// What holds the loop back now, noted for the status. The loudness
    /// loop is asked only when everything cheaper lets the pass go on.
    fn holds_back(
        &self,
        sweep: &mut Sweep,
        stop: &dyn Fn() -> bool,
        busy: &dyn Fn() -> bool,
        engine: &mut dyn SoundEngine,
    ) -> Result<Flow, SoundError> {
        if stop() {
            return Ok(Flow::Stop(None));
        }
        let reason = match self.switch() {
            Switch::Unreadable => Some(SoundWaitReason::SettingsUnreadable),
            switch @ (Switch::Off | Switch::Paused) => {
                let off = matches!(switch, Switch::Off);
                if off {
                    engine.unload();
                }
                self.note(|activity| {
                    activity.waiting = None;
                    activity.done = false;
                    // Switched on again, the card says Starting until a
                    // pass runs.
                    activity.started &= !off;
                });
                return Ok(Flow::Stop(None));
            }
            Switch::On if self.core.switched_off() => Some(SoundWaitReason::LibraryOff),
            Switch::On if !self.coordinator.current().is_empty() => Some(SoundWaitReason::Scan),
            Switch::On if busy() => Some(SoundWaitReason::Streaming),
            Switch::On => {
                let wakeup = self.core.wakeups.revision(crate::loudness::WAKEUP);
                if sweep.loudness_clear_at == Some(wakeup) {
                    None
                } else {
                    match self.loudness.files_due() {
                        Ok(true) => {
                            sweep.loudness_clear_at = None;
                            Some(SoundWaitReason::Loudness)
                        }
                        Ok(false) => {
                            sweep.loudness_clear_at = Some(wakeup);
                            None
                        }
                        Err(crate::loudness::LoudnessError::Busy(cause)) => {
                            return Err(SoundError::Busy(cause));
                        }
                        Err(
                            crate::loudness::LoudnessError::Failed(cause)
                            | crate::loudness::LoudnessError::Unavailable(cause),
                        ) => {
                            return Err(SoundError::Failed(cause));
                        }
                    }
                }
            }
        };
        self.note(|activity| activity.waiting = reason);
        Ok(match reason {
            Some(reason) => Flow::Stop(Some(reason)),
            None => Flow::Go,
        })
    }

    /// The next due tracks, leaving out those held, waiting, or under a
    /// library folder that is not there or is left alone for now.
    fn next_batch(&self, sweep: &mut Sweep) -> Result<Vec<sql::DueTrack>, SoundError> {
        let roots = sweep.waits.active_roots(&self.core);
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let held: HashSet<&str> = sweep
            .held
            .iter()
            .map(|found| found.track_id.as_str())
            .collect();
        Ok(self
            .due(&roots, BATCH + held.len() + sweep.waits.waiting_len())?
            .into_iter()
            .filter(|track| {
                !held.contains(track.id.as_str())
                    && !sweep
                        .waits
                        .is_track_waiting(&track.id, &track.stat_revision)
            })
            .take(BATCH)
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    fn analyse_batch(
        &self,
        due: Vec<sql::DueTrack>,
        sweep: &mut Sweep,
        engine: &mut dyn SoundEngine,
        pace: &Pace,
        stop: &dyn Fn() -> bool,
        busy: &dyn Fn() -> bool,
        rest: &dyn Fn(Duration) -> bool,
        batch: &mut PassReport,
    ) -> Result<Flow, SoundError> {
        for track in due {
            if sweep.waits.is_root_waiting(&track.root_id) {
                continue;
            }
            if let Flow::Stop(reason) = self.holds_back(sweep, stop, busy, engine)? {
                return Ok(Flow::Stop(reason));
            }
            let started = Instant::now();
            let polls = std::cell::Cell::new(0u32);
            let read = read_one(&track, engine, &|| {
                // The scan check reads the run list, so it is asked less
                // often: about every 2 seconds of audio.
                polls.set(polls.get().wrapping_add(1));
                stop()
                    || !matches!(self.switch(), Switch::On)
                    || self.core.switched_off()
                    || busy()
                    || (polls.get().is_multiple_of(4) && !self.coordinator.current().is_empty())
            });
            let took = started.elapsed();
            match read {
                Read::Stopped => return Ok(Flow::Stop(None)),
                Read::Failed(cause) => return Err(SoundError::Failed(cause)),
                Read::Wait { cause, missing } => {
                    tracing::info!(track_id = track.id, %cause, "a file's sound analysis waits an hour: it could not be read");
                    if sweep.waits.record_unreadable(
                        &track.id,
                        &track.stat_revision,
                        &track.root_id,
                        missing,
                    ) {
                        tracing::warn!(
                            root_id = track.root_id,
                            "a library folder's files are not there; its sound analysis waits an hour"
                        );
                    }
                }
                Read::Changed => {
                    tracing::info!(
                        track_id = track.id,
                        "a file changed while its sound was analysed; it is analysed once the scan reads it again"
                    );
                    batch.read += 1;
                    batch.spent += took;
                    sweep.waits.wait_track(&track.id, &track.stat_revision);
                    sweep.waits.clear_root_missing(&track.root_id);
                }
                Read::Done(outcome, sound) => {
                    batch.read += 1;
                    batch.spent += took;
                    let seconds = sound.as_ref().map_or(0.0, |sound| sound.seconds);
                    batch.audio_seconds += seconds;
                    sweep.waits.clear_root_missing(&track.root_id);
                    sweep.held.push(Found {
                        track_id: track.id,
                        stat_revision: track.stat_revision,
                        outcome,
                        sound,
                        seconds,
                        at_ms: self.clock.now_ms(),
                    });
                }
            }
            let wait = pace.rest_for(took);
            let per_file = (took + wait).as_secs_f64();
            self.note(|activity| {
                activity.per_track = Some(
                    activity
                        .per_track
                        .map_or(per_file, |mean| mean * 0.9 + per_file * 0.1),
                );
            });
            if !rest(wait) {
                return Ok(Flow::Stop(None));
            }
        }
        Ok(Flow::Go)
    }

    /// The library folders the settings name, as the JSON array the
    /// statements take: the library is the indexed tracks under them. A
    /// removed folder's tracks stay indexed until an admin drops them, and
    /// are left out.
    fn configured_roots(&self) -> Result<String, SoundError> {
        let mut roots: Vec<String> = self.core.live_registry().root_paths().into_keys().collect();
        roots.sort();
        serde_json::to_string(&roots).map_err(|error| SoundError::Failed(error.to_string()))
    }

    /// Up to `limit` due tracks. It walks and sorts the track table, so it
    /// reads on the long pool.
    fn due(&self, roots: &[String], limit: usize) -> Result<Vec<sql::DueTrack>, SoundError> {
        let roots =
            serde_json::to_string(roots).map_err(|error| SoundError::Failed(error.to_string()))?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .read_long("library.sound_due", &CancelFlag::never(), |conn| {
                conn.prepare_cached(sql::DUE.text())?
                    .query_map(rusqlite::params![ANALYSIS_VERSION, roots, limit], |row| {
                        sql::DueTrack::read(row)
                    })?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(SoundError::from)
            })
    }

    /// Backfill `library_track_sound_tags` in 500-row zero-ONNX chunks for both
    /// the current serving version and [`ANALYSIS_VERSION`] while sound analysis
    /// is on or paused, calling `heartbeat` after every batch. Blocking.
    pub fn backfill_curated_tags(
        &self,
        stop: &dyn Fn() -> bool,
        heartbeat: &dyn Fn(),
    ) -> Result<usize, SoundError> {
        if !matches!(self.switch(), Switch::On | Switch::Paused) {
            return Ok(0);
        }
        let serving = self.db.read_blocking("library.sound_serving", |conn| {
            serving_version_on(conn).map_err(SoundError::from)
        })?;
        let versions: Vec<i64> = if serving == ANALYSIS_VERSION {
            vec![ANALYSIS_VERSION]
        } else {
            vec![serving, ANALYSIS_VERSION]
        };
        let mut total = 0usize;
        for version in versions {
            while !stop() {
                let done = self.db.write_blocking(
                    Lane::Background,
                    "library.sound_tags_backfill",
                    |tx| {
                        tags::backfill_batch(tx, version, tags::BACKFILL_BATCH_LIMIT)
                            .map_err(SoundError::from)
                    },
                )?;
                heartbeat();
                total += done;
                if done < tags::BACKFILL_BATCH_LIMIT {
                    break;
                }
            }
        }
        if total > 0 {
            tracing::info!(tracks = total, "curated sound tags backfilled");
        }
        Ok(total)
    }

    /// Write the held results in one short transaction; each lands only
    /// while its track is at the revision it was read at. A busy database
    /// keeps them held; any other failure drops them, and their files are
    /// due again. Answers the rows written.
    fn keep_held(&self, sweep: &mut Sweep) -> Result<usize, SoundError> {
        if sweep.held.is_empty() {
            return Ok(0);
        }
        let held = &sweep.held;
        let kept = {
            let mut full_reload = FullReloadGuard::new(Arc::clone(&self.full_reloads));
            self.db
                .write_blocking(Lane::Background, "library.sound_keep", |tx| {
                    let mut high_water: i64 = tx
                        .prepare_cached(sql::MAX_ROWID.text())?
                        .query_row([], |row| row.get(0))?;
                    let mut keep = tx.prepare_cached(sql::KEEP.text())?;
                    let mut kept = 0usize;
                    let mut updated_existing = false;
                    for found in held {
                        let rowids = keep
                            .query_map(
                                rusqlite::params![
                                    found.track_id,
                                    found.stat_revision,
                                    ANALYSIS_VERSION,
                                    MODEL,
                                    found.outcome,
                                    found.sound.as_ref().map(TrackSound::vector_bytes),
                                    found.sound.as_ref().map(|sound| sound.tags.clone()),
                                    found.seconds,
                                    found.at_ms,
                                    tags::CURATED_TAG_VERSION,
                                ],
                                |row| row.get::<_, i64>(0),
                            )?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        // Update or delete curated tags only when KEEP affected a row.
                        if let Some(&rowid) = rowids.first() {
                            if rowid <= high_water {
                                updated_existing = true;
                            } else {
                                high_water = rowid;
                            }
                            tags::write_track_tags(
                                tx,
                                &found.track_id,
                                ANALYSIS_VERSION,
                                &found.stat_revision,
                                found.sound.as_ref().map(|sound| sound.tags.as_slice()),
                            )?;
                            kept += rowids.len();
                        }
                    }
                    if updated_existing {
                        // Arm BEFORE commit (even -> odd); dropping the guard after
                        // `write_blocking` returns settles to even before `changes`.
                        full_reload.arm();
                    }
                    Ok::<_, SoundError>(kept)
                })
        };
        if !matches!(kept, Err(SoundError::Busy(_))) {
            sweep.held.clear();
        }
        if matches!(kept, Ok(count) if count > 0) {
            self.changes.fetch_add(1, Ordering::Release);
        }
        kept
    }

    /// Everything the settings card shows: the state, why it waits, the
    /// counts at [`ANALYSIS_VERSION`] and the last file it could not read.
    /// Blocking.
    pub fn status(&self) -> Result<SoundStatus, SoundError> {
        let activity = *self.activity.lock().unwrap_or_else(PoisonError::into_inner);
        let (state, waiting_for) = match self.switch() {
            Switch::Unreadable => (
                SoundState::Waiting,
                Some(SoundWaitReason::SettingsUnreadable),
            ),
            Switch::Off => (SoundState::Off, None),
            Switch::Paused => (SoundState::Paused, None),
            Switch::On if !activity.started => (SoundState::Starting, None),
            Switch::On => match activity.waiting {
                Some(reason) => (SoundState::Waiting, Some(reason)),
                None if activity.done => (SoundState::Done, None),
                None => (SoundState::Running, None),
            },
        };
        let roots = self.configured_roots()?;
        let (coverage, last) = self.db.read_long(
            "library.sound_status",
            &CancelFlag::never(),
            // The counts and the last file not analysed must agree.
            |conn| {
                let coverage = conn.prepare_cached(sql::COVERAGE.text())?.query_row(
                    rusqlite::params![ANALYSIS_VERSION, roots],
                    sql::Coverage::read,
                )?;
                let last = conn
                    .prepare_cached(sql::LAST_NOT_ANALYSED.text())?
                    .query_map(
                        rusqlite::params![ANALYSIS_VERSION, roots],
                        sql::NotAnalysed::read,
                    )?
                    .next()
                    .transpose()?;
                Ok::<_, SoundError>((coverage, last))
            },
        )?;
        Ok(SoundStatus {
            state,
            waiting_for,
            coverage: coverage_of(&coverage),
            seconds_per_track: activity.per_track.unwrap_or(SECONDS_PER_TRACK),
            last_not_analysed: last.map(|row| LastNotAnalysed {
                relative_path: row.relative_path,
                outcome: row.outcome,
            }),
        })
    }

    /// Every analysed track's sound, at one version: the newest older one
    /// while [`ANALYSIS_VERSION`] does not cover the library yet, else the
    /// current one. `None` while the switch is off or its settings cannot
    /// be read. Reads on the long pool. Blocking.
    pub fn vectors(&self) -> Result<Option<SoundVectors>, SoundError> {
        if !self.enabled() {
            return Ok(None);
        }
        let (version, rows) = self.db.read_long(
            "library.sound_vectors",
            &CancelFlag::never(),
            // The version and its rows must agree: a drop of the old rows
            // between two reads would leave the second empty.
            |conn| {
                let version = effective_serving_version(&self.draining_to_version, conn)?;
                let rows = conn
                    .prepare_cached(sql::VECTORS.text())?
                    .query_map([version], sql::Vector::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, SoundError>((version, rows))
            },
        )?;
        Ok(Some(SoundVectors {
            analysis_version: version,
            tracks: rows.into_iter().filter_map(stored).collect(),
        }))
    }

    /// One indexed track's sound at the version [`Self::vectors`] answers
    /// from, for its current bytes. `None` when it has none, or while the
    /// switch is off. Blocking.
    pub fn track(&self, track_id: &str) -> Result<Option<StoredSound>, SoundError> {
        if !self.enabled() {
            return Ok(None);
        }
        let row = self.db.read_blocking("library.sound_track", |conn| {
            // The version and the row must agree, as in `vectors`.
            let version = effective_serving_version(&self.draining_to_version, conn)?;
            conn.prepare_cached(sql::TRACK_VECTOR.text())?
                .query_map(rusqlite::params![version, track_id], sql::Vector::read)?
                .next()
                .transpose()
                .map_err(SoundError::from)
        })?;
        Ok(row.and_then(stored))
    }

    /// How much of the library is analysed at [`ANALYSIS_VERSION`].
    /// Blocking.
    pub fn coverage(&self) -> Result<Coverage, SoundError> {
        let roots = self.configured_roots()?;
        let row = self
            .db
            .read_long("library.sound_coverage", &CancelFlag::never(), |conn| {
                conn.prepare_cached(sql::COVERAGE.text())?
                    .query_row(
                        rusqlite::params![ANALYSIS_VERSION, roots],
                        sql::Coverage::read,
                    )
                    .map_err(SoundError::from)
            })?;
        Ok(coverage_of(&row))
    }

    /// The search's mark ([`SoundSearch::mark`]): it changes whenever the
    /// analysis does, and the search loads its index again only then.
    /// Blocking.
    pub fn mark(&self) -> Result<SoundMark, SoundError> {
        self.search.mark()
    }
}

/// What reading one file came to.
enum Read {
    /// Analysed, or not analysable until the file changes.
    Done(SoundOutcome, Option<TrackSound>),
    /// The file could not be read now: try again later. `missing` when it
    /// is not there at all.
    Wait { cause: String, missing: bool },
    /// The file changed while it was read.
    Changed,
    /// The pass was asked to stop.
    Stopped,
    /// The model failed, whatever the file.
    Failed(String),
}

/// Analyse one due track's file, read beneath its library folder. Its
/// size and modification time are read before and after and must be the
/// ones the scan read; a file that changed on the way gives no result.
fn read_one(track: &sql::DueTrack, engine: &dyn SoundEngine, stop: &dyn Fn() -> bool) -> Read {
    let (file, before) = match check_due_file(
        &track.file_path,
        &track.relative_path,
        track.file_size_bytes,
        track.file_mtime_ns,
    ) {
        CheckedFile::Ready { file, before } => (file, before),
        CheckedFile::Wait { cause, missing } => return Read::Wait { cause, missing },
    };
    // A decoder or resampler that panics on one file's bytes costs that
    // file, not the pass and the results it holds.
    let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.analyse_file(file, Instant::now() + FILE_BUDGET, stop)
    }))
    .unwrap_or_else(|_| {
        tracing::warn!(
            track_id = track.id,
            "a file's sound analysis panicked; it is kept as undecodable"
        );
        Err(Unanalysed::Undecodable)
    });
    if matches!(found, Err(Unanalysed::Stopped)) {
        return Read::Stopped;
    }
    if stat(file).ok() != Some(before) {
        return Read::Changed;
    }
    match found {
        Ok(sound) => Read::Done(SoundOutcome::Analysed, Some(sound)),
        Err(Unanalysed::Undecodable) => Read::Done(SoundOutcome::Undecodable, None),
        Err(Unanalysed::TooShort) => Read::Done(SoundOutcome::TooShort, None),
        Err(Unanalysed::OverTime) => Read::Done(SoundOutcome::OverTime, None),
        Err(Unanalysed::Stopped) => Read::Stopped,
        // The resampler or the FFT refused what this file gave it (a rate
        // in its header no resampler takes): the file's fault, not the
        // loop's.
        Err(Unanalysed::Front(error)) => {
            tracing::warn!(track_id = track.id, %error, "a file's audio could not be prepared; it is kept as undecodable");
            Read::Done(SoundOutcome::Undecodable, None)
        }
        Err(error @ Unanalysed::Model(_)) => Read::Failed(error.to_string()),
    }
}
