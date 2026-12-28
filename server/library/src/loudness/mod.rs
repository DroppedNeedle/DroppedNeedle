//! Each library track's loudness and mastering forensics, measured once in the
//! background so the web player can play every song at a similar level and
//! surface audiophile diagnostics.
//!
//! The loudness loop reads files beneath their library folder through the
//! no-follow opener, decodes them once with the ReplayGain meter and forensics
//! collector, and keeps the result in `library_loudness_measurements`. It never
//! writes a file. It measures one file at a time and rests as long as the file
//! took (at least half a second), so it uses about half of one core; it gives
//! way to a running scan and skips library folders that are not there. A row
//! counts only while its stat revision is its track's, so a changed file is
//! never served an old number and is measured again; a move keeps the track and
//! its revision, so nothing is measured twice. The same pass finds where each
//! song's sound starts, fades out and ends (v2+) and mastering forensics (v3+);
//! a row measured before [`MEASURE_VERSION`] is measured again after files with
//! no measurement, while serving its levelling numbers and sound edges
//! meanwhile.
//!
//! [`Loudness::levels`] answers the web player's levelling numbers and
//! mastering telemetry: measured first, the file's ReplayGain tags second,
//! sound edges at `>= SOUND_EDGES_MIN_VERSION`, and forensics at
//! `>= FORENSICS_MIN_VERSION`. An album's loudness and DR are worked out from
//! its tracks' rows when asked, never stored.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use droppedneedle_auth::Admin;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{CancelFlag, Db, DbError, Lane};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::sweep::{
    CheckedFile, FILE_BUDGET, WaitTracker, as_scanned, check_due_file, present_roots, stat,
};
use crate::tags::TrackFile;
use crate::tags::forensics::{FlacMd5Status, TrackForensics, TranscodeVerdict, UnmeasurableReason};
use crate::tags::loudness::{self, BlockSummary, SoundEdges, Unanalysed};
use crate::wiring::{LibraryCore, ScanCoordinator};

pub(crate) mod sql;

pub use crate::sweep::{PACE, Pace};

/// Earliest measurement version carrying Smart Fade sound edges.
pub const SOUND_EDGES_MIN_VERSION: i64 = 2;
/// Earliest measurement version carrying mastering forensics & waveform peaks.
pub const FORENSICS_MIN_VERSION: i64 = 3;
/// The measurement every new row is written at. A measured row below it is
/// measured again: version 2 added sound edges; version 3 added mastering
/// forensics and waveform peaks.
pub const MEASURE_VERSION: i64 = 3;

/// The wakeup the loudness loop listens on: a scan run that changed the
/// catalog, a publish that rewrote files, or an admin re-measure request.
pub const WAKEUP: &str = "library-loudness";

/// Carry a track's loudness row forward from `old_stat_revision` to
/// `new_stat_revision` inside the caller's transaction when a publish proved
/// the track's audio payload remained byte-identical.
pub(crate) fn carry_forward_stat(
    conn: &rusqlite::Connection,
    track_id: &str,
    old_stat_revision: &str,
    new_stat_revision: &str,
) -> rusqlite::Result<usize> {
    if old_stat_revision == new_stat_revision {
        return Ok(0);
    }
    conn.prepare_cached(sql::CARRY_FORWARD_STAT.text())?
        .execute(rusqlite::params![
            track_id,
            old_stat_revision,
            new_stat_revision
        ])
}

/// Delete a track's loudness row at `stat_revision` inside the caller's
/// transaction when a publish cannot verify the audio stayed byte-identical
/// and the placed file landed on the same stat revision.
pub(crate) fn invalidate_stat(
    conn: &rusqlite::Connection,
    track_id: &str,
    stat_revision: &str,
) -> rusqlite::Result<usize> {
    conn.prepare_cached(sql::INVALIDATE_STAT.text())?
        .execute(rusqlite::params![track_id, stat_revision])
}

/// What a measurement found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoudnessOutcome {
    /// The whole file was decoded and measured.
    Measured,
    /// The file could not be decoded, reads short, or took longer than a
    /// file may: it is not tried again until it changes.
    Unmeasurable,
}

droppedneedle_kernel::spelled!(LoudnessOutcome {
    Measured => "measured",
    Unmeasurable => "unmeasurable",
});

/// Where the returned ReplayGain numbers came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoudnessSource {
    Measured,
    Tags,
}

/// Summary returned by [`Loudness::measure_and_keep_track`] for Acquire's DR
/// upgrade guard.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeasuredTrackSummary {
    pub outcome: LoudnessOutcome,
    pub dr_score: Option<f64>,
}

/// Why loudness work did not finish.
#[derive(Debug, Clone, thiserror::Error)]
pub enum LoudnessError {
    /// The database was too busy; nothing is lost and it is tried again.
    #[error("the database is busy: {0}")]
    Busy(String),
    /// The track's file could not be read right now (offline mount, transient
    /// I/O error, or file changed during read).
    #[error("track file unavailable: {0}")]
    Unavailable(String),
    /// A store fault.
    #[error("loudness store: {0}")]
    Failed(String),
}

impl From<DbError> for LoudnessError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { .. } | DbError::LaneClosed => Self::Busy(error.to_string()),
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for LoudnessError {
    fn from(error: rusqlite::Error) -> Self {
        DbError::from(error).into()
    }
}

/// One track's levelling numbers, sound edges, and v3 mastering forensics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackLevels {
    pub track_gain_db: Option<f64>,
    pub track_peak: Option<f64>,
    pub album_gain_db: Option<f64>,
    pub album_peak: Option<f64>,
    pub edges: Option<SoundEdges>,
    pub dr_score: Option<f64>,
    pub album_dr_score: Option<f64>,
    pub lra_lu: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub flac_md5_status: Option<FlacMd5Status>,
    pub transcode_verdict: Option<TranscodeVerdict>,
    pub spectral_cutoff_hz: Option<i64>,
    pub bit_depth_padded: Option<bool>,
    pub effective_bit_depth: Option<u8>,
    pub waveform_peaks: Option<Vec<u8>>,
    pub loudness_source: Option<LoudnessSource>,
}

/// Tracks read from the database at a time; their results go back in one
/// short write.
const BATCH: usize = 20;
/// Results held while the database is busy before a pass decodes no more.
const MOST_HELD: usize = 200;

/// One result waiting to be kept.
#[derive(Debug, Clone)]
struct Found {
    track_id: String,
    stat_revision: String,
    outcome: LoudnessOutcome,
    peak: Option<f64>,
    blocks: Option<Vec<u8>>,
    edges: Option<SoundEdges>,
    forensics: Option<TrackForensics>,
    unmeasurable_reason: Option<UnmeasurableReason>,
    at_ms: i64,
}

impl Found {
    fn execute(&self, stmt: &mut rusqlite::CachedStatement<'_>) -> rusqlite::Result<usize> {
        let edges = self.edges;
        let f = self.forensics.as_ref();
        let waveform = f.and_then(|m| (!m.waveform.is_empty()).then_some(m.waveform.as_slice()));
        stmt.execute(rusqlite::params![
            self.track_id,
            self.stat_revision,
            self.outcome,
            self.peak,
            self.blocks,
            self.at_ms,
            edges.map(|e| e.sound_start_ms),
            edges.map(|e| e.fade_start_ms),
            edges.map(|e| e.sound_end_ms),
            MEASURE_VERSION,
            f.and_then(|m| m.dr_score),
            f.and_then(|m| m.lra_lu),
            f.and_then(|m| m.true_peak_dbtp),
            f.and_then(|m| m.flac_md5_status),
            f.and_then(|m| m.transcode_verdict),
            f.and_then(|m| m.spectral_cutoff_hz),
            f.and_then(|m| m.transcode_confidence),
            f.and_then(|m| m.bit_depth_padded).map(i64::from),
            f.and_then(|m| m.effective_bit_depth).map(i64::from),
            self.unmeasurable_reason,
            waveform,
        ])
    }
}

/// What the loop keeps between passes: results the database was too busy
/// to take; files waiting out a failed read, by track and the stat
/// revision they failed at (a file the scan reads again is due at once);
/// and library folders left alone while their files are not there.
#[derive(Debug, Default)]
pub struct Sweep {
    held: Vec<Found>,
    waits: WaitTracker,
}

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PassReport {
    /// Files decoded, whole or not.
    pub decoded: usize,
    /// Rows written.
    pub kept: usize,
    /// Seconds of audio measured.
    pub audio_seconds: f64,
    /// Time spent decoding.
    pub decoding: Duration,
    /// Nothing is due now.
    pub finished: bool,
}

impl PassReport {
    fn add(&mut self, other: &Self) {
        self.decoded += other.decoded;
        self.kept += other.kept;
        self.audio_seconds += other.audio_seconds;
        self.decoding += other.decoding;
    }

    /// One line on what a batch measured and how fast, for the heat check.
    fn log(&self) {
        if self.decoded == 0 {
            return;
        }
        let decoding = self.decoding.as_secs_f64();
        tracing::info!(
            files = self.decoded,
            kept = self.kept,
            audio_seconds = self.audio_seconds.round(),
            decoding_seconds = (decoding * 100.0).round() / 100.0,
            times_real_time = (decoding > 0.0).then(|| (self.audio_seconds / decoding).round()),
            "track loudness measured"
        );
    }
}

/// Whether a batch went on to its end.
enum Flow {
    Go,
    Stop,
}

/// The loudness service: the loop's passes and the levelling read.
#[derive(Clone)]
pub struct Loudness {
    db: Db,
    core: LibraryCore,
    coordinator: Arc<ScanCoordinator>,
    clock: Arc<dyn Clock>,
}

impl Loudness {
    pub(crate) fn new(
        db: Db,
        core: LibraryCore,
        coordinator: Arc<ScanCoordinator>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            db,
            core,
            coordinator,
            clock,
        }
    }

    /// Measure every due file, newest first, until none is left, a scan
    /// runs, the library is switched off or `stop` answers true. After
    /// each file it calls `rest` with how long to rest, which answers false
    /// to stop. Results are kept after every [`BATCH`] files; a busy
    /// database holds them in `sweep` for a later write. A pass that finds
    /// [`MOST_HELD`] results still held and the database still busy decodes
    /// nothing and answers `Busy`. Blocking.
    pub fn pass(
        &self,
        sweep: &mut Sweep,
        pace: &Pace,
        stop: &dyn Fn() -> bool,
        rest: &dyn Fn(Duration) -> bool,
    ) -> Result<PassReport, LoudnessError> {
        let mut report = PassReport::default();
        match self.keep_held(sweep) {
            Ok(kept) => report.kept += kept,
            Err(LoudnessError::Busy(cause)) if sweep.held.len() >= MOST_HELD => {
                return Err(LoudnessError::Busy(cause));
            }
            Err(LoudnessError::Busy(_)) => {}
            Err(error) => return Err(error),
        }
        loop {
            if self.give_way(stop) {
                return Ok(report);
            }
            let due = self.next_batch(sweep)?;
            if due.is_empty() {
                report.finished = true;
                return Ok(report);
            }
            let mut batch = PassReport::default();
            let flow = self.measure_batch(due, sweep, pace, stop, rest, &mut batch);
            let kept = self.keep_held(sweep);
            if let Ok(count) = kept {
                batch.kept += count;
            }
            batch.log();
            report.add(&batch);
            match kept {
                Ok(_) => {}
                Err(LoudnessError::Busy(cause)) if sweep.held.len() < MOST_HELD => {
                    tracing::info!(%cause, held = sweep.held.len(), "loudness results wait: the database is busy");
                }
                Err(error) => return Err(error),
            }
            if matches!(flow, Flow::Stop) {
                return Ok(report);
            }
        }
    }

    /// The next due tracks, leaving out those held, waiting, or under a
    /// library folder that is not there or is left alone for now.
    fn next_batch(&self, sweep: &mut Sweep) -> Result<Vec<sql::DueTrack>, LoudnessError> {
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

    fn measure_batch(
        &self,
        due: Vec<sql::DueTrack>,
        sweep: &mut Sweep,
        pace: &Pace,
        stop: &dyn Fn() -> bool,
        rest: &dyn Fn(Duration) -> bool,
        batch: &mut PassReport,
    ) -> Flow {
        for track in due {
            if sweep.waits.is_root_waiting(&track.root_id) {
                continue;
            }
            if self.give_way(stop) {
                return Flow::Stop;
            }
            let started = Instant::now();
            let measured = measure(&track, FILE_BUDGET, stop);
            let took = started.elapsed();
            match measured {
                Measure::Stopped => return Flow::Stop,
                Measure::Wait { cause, missing } => {
                    tracing::info!(track_id = track.id, %cause, "a file's loudness waits an hour: it could not be read");
                    if sweep.waits.record_unreadable(
                        &track.id,
                        &track.stat_revision,
                        &track.root_id,
                        missing,
                    ) {
                        tracing::warn!(
                            root_id = track.root_id,
                            "a library folder's files are not there; its loudness waits an hour"
                        );
                    }
                }
                Measure::Changed => {
                    tracing::info!(
                        track_id = track.id,
                        "a file changed while its loudness was measured; it is measured once the scan reads it again"
                    );
                    batch.decoded += 1;
                    batch.decoding += took;
                    sweep.waits.wait_track(&track.id, &track.stat_revision);
                    sweep.waits.clear_root_missing(&track.root_id);
                }
                Measure::Done {
                    outcome,
                    measured,
                    unmeasurable_reason,
                } => {
                    batch.decoded += 1;
                    batch.decoding += took;
                    let (loud, forensics) = match measured {
                        Some(pair) => {
                            let (l, f) = *pair;
                            (Some(l), Some(f))
                        }
                        None => (None, None),
                    };
                    batch.audio_seconds +=
                        loud.as_ref().map_or(0.0, loudness::TrackLoudness::seconds);
                    sweep.waits.clear_root_missing(&track.root_id);
                    sweep.held.push(Found {
                        track_id: track.id,
                        stat_revision: track.stat_revision,
                        outcome,
                        peak: loud.as_ref().map(|m| m.peak),
                        blocks: loud.as_ref().map(|m| m.summary().encode()),
                        edges: loud.as_ref().and_then(loudness::TrackLoudness::edges),
                        forensics,
                        unmeasurable_reason,
                        at_ms: self.clock.now_ms(),
                    });
                }
            }
            if !rest(pace.rest_for(took)) {
                return Flow::Stop;
            }
        }
        Flow::Go
    }

    /// A stop, a scan that runs or waits, or a library switched off.
    fn give_way(&self, stop: &dyn Fn() -> bool) -> bool {
        stop() || !self.coordinator.current().is_empty() || self.core.switched_off()
    }

    /// Whether an unmeasured or stale-stat file is due a measurement that the
    /// loop can read now: one under a library folder that is there, whose size
    /// and modification time are the ones the scan read. Already-measured v2
    /// rows awaiting v3 forensics backfill are excluded so sound analysis is
    /// never starved during backfill. Blocking.
    pub fn files_due(&self) -> Result<bool, LoudnessError> {
        let roots = present_roots(&self.core);
        if roots.is_empty() {
            return Ok(false);
        }
        Ok(self.due_unmeasured(&roots, BATCH)?.iter().any(|track| {
            TrackFile::in_library(Path::new(&track.file_path), &track.relative_path)
                .and_then(|file| stat(file).ok())
                .is_some_and(|found| as_scanned(track.file_size_bytes, track.file_mtime_ns, found))
        }))
    }

    /// Up to `limit` due tracks (unmeasured, stale-stat, or below
    /// [`MEASURE_VERSION`]). Reads on the long pool.
    fn due(&self, roots: &[String], limit: usize) -> Result<Vec<sql::DueTrack>, LoudnessError> {
        let roots = serde_json::to_string(roots)
            .map_err(|error| LoudnessError::Failed(error.to_string()))?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .read_long("library.loudness_due", &CancelFlag::never(), |conn| {
                conn.prepare_cached(sql::DUE.text())?
                    .query_map(rusqlite::params![roots, limit, MEASURE_VERSION], |row| {
                        sql::DueTrack::read(row)
                    })?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(LoudnessError::from)
            })
    }

    /// Up to `limit` tracks with no measurement for their current bytes.
    fn due_unmeasured(
        &self,
        roots: &[String],
        limit: usize,
    ) -> Result<Vec<sql::DueTrack>, LoudnessError> {
        let roots = serde_json::to_string(roots)
            .map_err(|error| LoudnessError::Failed(error.to_string()))?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.read_long(
            "library.loudness_due_unmeasured",
            &CancelFlag::never(),
            |conn| {
                conn.prepare_cached(sql::DUE_UNMEASURED.text())?
                    .query_map(rusqlite::params![roots, limit], sql::DueTrack::read)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(LoudnessError::from)
            },
        )
    }

    /// Measure one indexed track on the fly (off the writer lane) and persist
    /// its v3 measurement so Acquire's DR upgrade guard can compare an owned
    /// library file without waiting for the background sweep.
    ///
    /// Returns `Ok(None)` when `track_id` is not an indexed track,
    /// `Err(LoudnessError::Unavailable(_))` on offline mount / transient I/O /
    /// mid-read mutation so callers can fail closed. Blocking.
    pub fn measure_and_keep_track(
        &self,
        track_id: &str,
        timeout: Duration,
    ) -> Result<Option<MeasuredTrackSummary>, LoudnessError> {
        let row = self
            .db
            .read_blocking("library.loudness_track_for_measure", |conn| {
                let mut stmt = conn.prepare_cached(sql::TRACK_FOR_MEASURE.text())?;
                let mut rows = stmt.query([track_id])?;
                match rows.next()? {
                    Some(row) => sql::TrackForMeasure::read(row)
                        .map(Some)
                        .map_err(LoudnessError::from),
                    None => Ok(None),
                }
            })?;
        let Some(row) = row else {
            return Ok(None);
        };
        if let Some(outcome) = row.outcome
            && (outcome == LoudnessOutcome::Unmeasurable
                || row
                    .measure_version
                    .is_some_and(|v| v >= FORENSICS_MIN_VERSION))
        {
            return Ok(Some(MeasuredTrackSummary {
                outcome,
                dr_score: row.dr_score,
            }));
        }
        if timeout.is_zero() {
            return Err(LoudnessError::Unavailable(
                "timed out measuring track within landing budget".to_owned(),
            ));
        }
        let due = sql::DueTrack {
            id: row.id,
            root_id: row.root_id,
            file_path: row.file_path,
            relative_path: row.relative_path,
            stat_revision: row.stat_revision,
            file_size_bytes: row.file_size_bytes,
            file_mtime_ns: row.file_mtime_ns,
        };
        match measure(&due, timeout, &|| false) {
            // A tight landing budget timing out must NOT stamp a healthy track
            // as unmeasurable (`out_of_time`) and must fail closed so the
            // 600s background loudness sweep can still measure it normally.
            Measure::Done {
                outcome: LoudnessOutcome::Unmeasurable,
                unmeasurable_reason: Some(UnmeasurableReason::OutOfTime),
                ..
            } => Err(LoudnessError::Unavailable(
                "timed out measuring track within landing budget".to_owned(),
            )),
            Measure::Done {
                outcome,
                measured,
                unmeasurable_reason,
            } => {
                let (loud, forensics) = match measured {
                    Some(pair) => {
                        let (l, f) = *pair;
                        (Some(l), Some(f))
                    }
                    None => (None, None),
                };
                let dr_score = forensics.as_ref().and_then(|f| f.dr_score);
                let found = Found {
                    track_id: due.id,
                    stat_revision: due.stat_revision,
                    outcome,
                    peak: loud.as_ref().map(|m| m.peak),
                    blocks: loud.as_ref().map(|m| m.summary().encode()),
                    edges: loud.as_ref().and_then(loudness::TrackLoudness::edges),
                    forensics,
                    unmeasurable_reason,
                    at_ms: self.clock.now_ms(),
                };
                self.db
                    .write_blocking(Lane::Background, "library.loudness_keep_one", |tx| {
                        let mut stmt = tx.prepare_cached(sql::KEEP.text())?;
                        found.execute(&mut stmt).map_err(LoudnessError::from)?;
                        Ok::<_, LoudnessError>(())
                    })?;
                Ok(Some(MeasuredTrackSummary { outcome, dr_score }))
            }
            Measure::Wait { cause, .. } => Err(LoudnessError::Unavailable(cause)),
            Measure::Changed => Err(LoudnessError::Unavailable(
                "track file changed while being measured".to_owned(),
            )),
            Measure::Stopped => Err(LoudnessError::Unavailable(
                "measurement cancelled".to_owned(),
            )),
        }
    }

    /// Clear stored measurements for specific tracks and/or all unmeasurable
    /// tracks in bounded `<= 500`-row writer turns and wake the loudness
    /// worker so they are re-measured. Blocking.
    pub fn remeasure_tracks(
        &self,
        _admin: &Admin,
        track_ids: &[String],
        all_unmeasurable: bool,
    ) -> Result<usize, LoudnessError> {
        const REMEASURE_CHUNK: usize = 500;
        if track_ids.is_empty() && !all_unmeasurable {
            return Ok(0);
        }
        let mut cleared = 0usize;
        for chunk in track_ids.chunks(REMEASURE_CHUNK) {
            let ids_json = serde_json::to_string(chunk)
                .map_err(|error| LoudnessError::Failed(error.to_string()))?;
            cleared +=
                self.db
                    .write_blocking(Lane::Foreground, "library.loudness_remeasure", |tx| {
                        let n = tx
                            .prepare_cached(sql::REMEASURE_TRACKS.text())?
                            .execute([&ids_json])?;
                        Ok::<_, LoudnessError>(n)
                    })?;
        }
        if all_unmeasurable {
            loop {
                let batch: Vec<String> =
                    self.db
                        .read_blocking("library.loudness_unmeasurable_batch", |conn| {
                            let mut stmt =
                                conn.prepare_cached(sql::UNMEASURABLE_IDS_BATCH.text())?;
                            let rows = stmt.query_map([REMEASURE_CHUNK as i64], |row| {
                                row.get::<_, String>(0)
                            })?;
                            rows.collect::<rusqlite::Result<Vec<_>>>()
                                .map_err(LoudnessError::from)
                        })?;
                if batch.is_empty() {
                    break;
                }
                let batch_json = serde_json::to_string(&batch)
                    .map_err(|error| LoudnessError::Failed(error.to_string()))?;
                let deleted = self.db.write_blocking(
                    Lane::Background,
                    "library.loudness_remeasure_unmeasurable_batch",
                    |tx| {
                        let n = tx
                            .prepare_cached(sql::REMEASURE_TRACKS.text())?
                            .execute([&batch_json])?;
                        Ok::<_, LoudnessError>(n)
                    },
                )?;
                cleared += deleted;
                if deleted == 0 {
                    break;
                }
            }
        }
        self.core.wakeups.notify(WAKEUP);
        Ok(cleared)
    }

    /// Write the held results in one short transaction; each lands only
    /// while its track is at the revision it was measured at. A busy
    /// database keeps them held; any other failure drops them, and their
    /// files are due again. Answers the rows written.
    fn keep_held(&self, sweep: &mut Sweep) -> Result<usize, LoudnessError> {
        if sweep.held.is_empty() {
            return Ok(0);
        }
        let held = &sweep.held;
        let kept = self
            .db
            .write_blocking(Lane::Background, "library.loudness_keep", |tx| {
                let mut keep = tx.prepare_cached(sql::KEEP.text())?;
                let mut kept = 0;
                for found in held {
                    kept += found.execute(&mut keep)?;
                }
                Ok::<_, LoudnessError>(kept)
            });
        if !matches!(kept, Err(LoudnessError::Busy(_))) {
            sweep.held.clear();
        }
        kept
    }

    /// The levelling numbers and mastering metrics for indexed track
    /// `track_id`: the measured ones where its current bytes were measured,
    /// else its ReplayGain tags. The album's are worked out from every indexed
    /// track of the album once each has a row for its current bytes
    /// (unmeasurable ones left out), else they are the track's album tags.
    /// The sound edges come from any measurement at `>= SOUND_EDGES_MIN_VERSION`;
    /// mastering forensics come from `>= FORENSICS_MIN_VERSION`.
    /// `None` when the track is not indexed. Blocking.
    pub fn levels(&self, track_id: &str) -> Result<Option<TrackLevels>, LoudnessError> {
        let rows = self.db.read_blocking("library.loudness_levels", |conn| {
            conn.prepare_cached(sql::ALBUM_LEVELS.text())?
                .query_map([track_id], sql::AlbumLevel::read)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(LoudnessError::from)
        })?;
        Ok(levels_of(track_id, &rows))
    }
}

/// A measurement as its row holds it, when it reads.
fn measured_of(row: &sql::AlbumLevel) -> Option<Result<(f64, BlockSummary), ()>> {
    match row.outcome? {
        LoudnessOutcome::Unmeasurable => Some(Err(())),
        LoudnessOutcome::Measured => {
            let summary = row.blocks.as_deref().map(BlockSummary::decode);
            match (row.peak, summary) {
                (Some(peak), Some(Ok(summary))) => Some(Ok((peak, summary))),
                _ => {
                    tracing::warn!(
                        track_id = row.id,
                        "a stored loudness row does not read; the file's tags are used"
                    );
                    None
                }
            }
        }
    }
}

/// A row's sound edges, when it is a measurement at `>= SOUND_EDGES_MIN_VERSION`
/// that found them.
fn edges_of(row: &sql::AlbumLevel) -> Option<SoundEdges> {
    if row.outcome != Some(LoudnessOutcome::Measured)
        || !row
            .measure_version
            .is_some_and(|v| v >= SOUND_EDGES_MIN_VERSION)
    {
        return None;
    }
    Some(SoundEdges {
        sound_start_ms: row.sound_start_ms?,
        fade_start_ms: row.fade_start_ms?,
        sound_end_ms: row.sound_end_ms?,
    })
}

fn has_forensics(row: &sql::AlbumLevel) -> bool {
    row.outcome == Some(LoudnessOutcome::Measured)
        && row
            .measure_version
            .is_some_and(|v| v >= FORENSICS_MIN_VERSION)
}

fn levels_of(track_id: &str, rows: &[sql::AlbumLevel]) -> Option<TrackLevels> {
    let asked = rows.iter().find(|row| row.id == track_id)?;
    let rounded = |value: f64| (value * 100.0).round() / 100.0;
    let mut levels = match measured_of(asked) {
        Some(Ok((peak, summary))) => TrackLevels {
            track_gain_db: summary
                .loudness()
                .map(|value| rounded(loudness::gain(value))),
            track_peak: Some(peak),
            loudness_source: Some(LoudnessSource::Measured),
            ..TrackLevels::default()
        },
        _ => {
            let has_tags = asked.tag_track_gain.is_some()
                || asked.tag_track_peak.is_some()
                || asked.tag_album_gain.is_some()
                || asked.tag_album_peak.is_some();
            TrackLevels {
                track_gain_db: asked.tag_track_gain,
                track_peak: asked.tag_track_peak,
                loudness_source: has_tags.then_some(LoudnessSource::Tags),
                ..TrackLevels::default()
            }
        }
    };
    let mut album: Option<(f64, BlockSummary)> = None;
    let mut whole = true;
    let mut dr_sum = 0.0f64;
    let mut dr_count = 0usize;
    for row in rows {
        match measured_of(row) {
            None => whole = false,
            Some(Err(())) => {}
            Some(Ok((peak, summary))) => match album.as_mut() {
                Some((top, all)) => {
                    *top = top.max(peak);
                    all.merge(&summary);
                }
                None => album = Some((peak, summary)),
            },
        }
        if has_forensics(row)
            && let Some(dr) = row.dr_score
        {
            dr_sum += dr;
            dr_count += 1;
        }
    }
    match album.filter(|_| whole) {
        Some((peak, summary)) => {
            levels.album_gain_db = summary
                .loudness()
                .map(|value| rounded(loudness::gain(value)));
            levels.album_peak = Some(peak);
        }
        None => {
            levels.album_gain_db = asked.tag_album_gain;
            levels.album_peak = asked.tag_album_peak;
        }
    }
    levels.edges = edges_of(asked);
    if has_forensics(asked) {
        levels.dr_score = asked.dr_score.map(rounded);
        levels.lra_lu = asked.lra_lu.map(rounded);
        levels.true_peak_dbtp = asked.true_peak_dbtp.map(rounded);
        levels.flac_md5_status = asked.flac_md5_status;
        levels.transcode_verdict = asked.transcode_verdict;
        levels.spectral_cutoff_hz = asked.spectral_cutoff_hz;
        levels.bit_depth_padded = asked.bit_depth_padded;
        levels.effective_bit_depth = asked.effective_bit_depth.and_then(|v| u8::try_from(v).ok());
        levels.waveform_peaks = asked.waveform.as_ref().filter(|w| !w.is_empty()).cloned();
    }
    if dr_count > 0 {
        levels.album_dr_score = Some(rounded(dr_sum / dr_count as f64));
    }
    Some(levels)
}

/// What measuring one file came to.
enum Measure {
    /// Measured, or unmeasurable until the file changes.
    Done {
        outcome: LoudnessOutcome,
        measured: Option<Box<(loudness::TrackLoudness, TrackForensics)>>,
        unmeasurable_reason: Option<UnmeasurableReason>,
    },
    /// The file could not be read now: try again later. `missing` when it
    /// is not there at all.
    Wait { cause: String, missing: bool },
    /// The file changed while it was read.
    Changed,
    /// The pass was asked to stop.
    Stopped,
}

/// Measure one due track's file, read beneath its library folder. The
/// file's size and modification time are read before and after and must
/// be the ones the scan read; a file that changed on the way gives no
/// result. Transient I/O failures return [`Measure::Wait`] for a later retry
/// instead of permanently stamping the track unmeasurable.
fn measure(track: &sql::DueTrack, budget: Duration, stop: &dyn Fn() -> bool) -> Measure {
    let (file, before) = match check_due_file(
        &track.file_path,
        &track.relative_path,
        track.file_size_bytes,
        track.file_mtime_ns,
    ) {
        CheckedFile::Ready { file, before } => (file, before),
        CheckedFile::Wait { cause, missing } => return Measure::Wait { cause, missing },
    };
    // A decoder that panics on one file's bytes costs that file, not the
    // pass and the results it holds.
    let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        loudness::analyse_with_forensics_until(file, Instant::now() + budget, stop)
    }))
    .unwrap_or_else(|_| {
        tracing::warn!(
            track_id = track.id,
            "a file's loudness measurement panicked; it is kept as unmeasurable"
        );
        Err(Unanalysed::Undecodable)
    });
    if !matches!(found, Err(Unanalysed::Stopped)) && stat(file).ok() != Some(before) {
        return Measure::Changed;
    }
    match found {
        Ok(pair) => Measure::Done {
            outcome: LoudnessOutcome::Measured,
            measured: Some(Box::new(pair)),
            unmeasurable_reason: None,
        },
        Err(Unanalysed::Undecodable) => Measure::Done {
            outcome: LoudnessOutcome::Unmeasurable,
            measured: None,
            unmeasurable_reason: Some(UnmeasurableReason::Undecodable),
        },
        Err(Unanalysed::Truncated) => Measure::Done {
            outcome: LoudnessOutcome::Unmeasurable,
            measured: None,
            unmeasurable_reason: Some(UnmeasurableReason::Truncated),
        },
        Err(Unanalysed::OutOfTime) => Measure::Done {
            outcome: LoudnessOutcome::Unmeasurable,
            measured: None,
            unmeasurable_reason: Some(UnmeasurableReason::OutOfTime),
        },
        Err(Unanalysed::Reshaped) => Measure::Done {
            outcome: LoudnessOutcome::Unmeasurable,
            measured: None,
            unmeasurable_reason: Some(UnmeasurableReason::Reshaped),
        },
        Err(Unanalysed::Unreadable) => Measure::Wait {
            cause: "transient I/O error while decoding file".to_owned(),
            missing: false,
        },
        Err(Unanalysed::Stopped) => Measure::Stopped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A summary of `blocks` 400 ms blocks at `lufs`, as a row stores it.
    fn blocks_at(lufs: f64, blocks: u32) -> Vec<u8> {
        let energy = 10f64.powf((lufs + 0.691) / 10.0);
        let mut bytes = vec![1u8, (lufs + 70.0).floor() as u8];
        bytes.extend_from_slice(&blocks.to_le_bytes());
        bytes.extend_from_slice(&(energy * f64::from(blocks)).to_le_bytes());
        bytes
    }

    fn row(id: &str, outcome: Option<LoudnessOutcome>, lufs: f64, peak: f64) -> sql::AlbumLevel {
        let measured = outcome == Some(LoudnessOutcome::Measured);
        sql::AlbumLevel {
            id: id.to_owned(),
            tag_track_gain: Some(-7.0),
            tag_track_peak: Some(0.9),
            tag_album_gain: Some(-6.0),
            tag_album_peak: Some(0.95),
            outcome,
            peak: measured.then_some(peak),
            blocks: measured.then(|| blocks_at(lufs, 100)),
            sound_start_ms: None,
            fade_start_ms: None,
            sound_end_ms: None,
            measure_version: outcome.map(|_| MEASURE_VERSION),
            dr_score: None,
            lra_lu: None,
            true_peak_dbtp: None,
            flac_md5_status: None,
            transcode_verdict: None,
            spectral_cutoff_hz: None,
            bit_depth_padded: None,
            effective_bit_depth: None,
            waveform: None,
        }
    }

    /// The album part is worked out from the tracks' buckets only once
    /// every track has a row for its current bytes; until then it is the
    /// album tags. An unmeasurable track is left out of the album figure.
    #[test]
    fn the_album_figure_waits_for_every_track_and_leaves_out_the_unmeasurable() {
        let measured = Some(LoudnessOutcome::Measured);
        let waiting = [row("a", measured, -20.0, 0.5), row("b", None, 0.0, 0.0)];
        assert_eq!(
            levels_of("a", &waiting),
            Some(TrackLevels {
                track_gain_db: Some(2.0),
                track_peak: Some(0.5),
                album_gain_db: Some(-6.0),
                album_peak: Some(0.95),
                edges: None,
                loudness_source: Some(LoudnessSource::Measured),
                ..TrackLevels::default()
            })
        );
        assert_eq!(
            levels_of("b", &waiting),
            Some(TrackLevels {
                track_gain_db: Some(-7.0),
                track_peak: Some(0.9),
                album_gain_db: Some(-6.0),
                album_peak: Some(0.95),
                edges: None,
                loudness_source: Some(LoudnessSource::Tags),
                ..TrackLevels::default()
            })
        );

        let one_unmeasurable = [
            row("a", measured, -20.0, 0.5),
            row("b", Some(LoudnessOutcome::Unmeasurable), 0.0, 0.0),
        ];
        let levels = levels_of("a", &one_unmeasurable).expect("indexed");
        assert_eq!(
            (levels.album_gain_db, levels.album_peak),
            (Some(2.0), Some(0.5))
        );

        let both = [
            row("a", measured, -20.0, 0.5),
            row("b", measured, -14.0, 0.8),
        ];
        let levels = levels_of("a", &both).expect("indexed");
        let mean = (10f64.powf((-20.0 + 0.691) / 10.0) + 10f64.powf((-14.0 + 0.691) / 10.0)) / 2.0;
        let album = -18.0 - (-0.691 + 10.0 * mean.log10());
        assert_eq!(levels.album_gain_db, Some((album * 100.0).round() / 100.0));
        assert_eq!(levels.album_peak, Some(0.8));
        assert_eq!(levels_of("c", &both), None);
    }

    /// Version 2 loudness rows keep serving Smart Fade sound edges after
    /// `MEASURE_VERSION` advances to 3, while forensics stay `None` until v3.
    #[test]
    fn edges_of_preserves_v2_rows_at_measure_version_3() {
        let mut v2 = row("v2", Some(LoudnessOutcome::Measured), -14.0, 0.9);
        v2.measure_version = Some(SOUND_EDGES_MIN_VERSION);
        v2.sound_start_ms = Some(500);
        v2.fade_start_ms = Some(195_000);
        v2.sound_end_ms = Some(200_000);

        let levels = levels_of("v2", &[v2]).expect("indexed");
        assert_eq!(
            levels.edges,
            Some(SoundEdges {
                sound_start_ms: 500,
                fade_start_ms: 195_000,
                sound_end_ms: 200_000,
            })
        );
        assert_eq!(levels.dr_score, None);
        assert_eq!(levels.loudness_source, Some(LoudnessSource::Measured));
    }

    /// Album DR is the exact mean of unrounded v3 track DR scores.
    #[test]
    fn album_dr_score_is_mean_of_v3_track_dr_scores() {
        let mut a = row("a", Some(LoudnessOutcome::Measured), -14.0, 0.9);
        a.dr_score = Some(10.4);
        a.lra_lu = Some(7.25);
        a.true_peak_dbtp = Some(-0.42);
        a.flac_md5_status = Some(FlacMd5Status::Pass);
        a.transcode_verdict = Some(TranscodeVerdict::Clean);
        a.spectral_cutoff_hz = Some(21_500);
        a.bit_depth_padded = Some(false);
        a.effective_bit_depth = Some(24);
        a.waveform = Some(vec![10, 20, 30]);

        let mut b = row("b", Some(LoudnessOutcome::Measured), -14.0, 0.9);
        b.dr_score = Some(12.6);

        let levels = levels_of("a", &[a, b]).expect("indexed");
        assert_eq!(levels.dr_score, Some(10.4));
        assert_eq!(levels.album_dr_score, Some(11.5));
        assert_eq!(levels.lra_lu, Some(7.25));
        assert_eq!(levels.true_peak_dbtp, Some(-0.42));
        assert_eq!(levels.flac_md5_status, Some(FlacMd5Status::Pass));
        assert_eq!(levels.transcode_verdict, Some(TranscodeVerdict::Clean));
        assert_eq!(levels.spectral_cutoff_hz, Some(21_500));
        assert_eq!(levels.bit_depth_padded, Some(false));
        assert_eq!(levels.effective_bit_depth, Some(24));
        assert_eq!(levels.waveform_peaks, Some(vec![10, 20, 30]));
    }

    /// `DUE_UNMEASURED` (used by `files_due()`) ignores already-measured v2
    /// rows awaiting v3 backfill so sound analysis is never starved, while
    /// `DUE` still returns them for the background loudness worker; and
    /// `KEEP`'s `kept_or_new!` preserves a v2 measured row if a v3 attempt
    /// fails at the same `stat_revision`.
    #[test]
    fn due_unmeasured_does_not_starve_sound_and_keep_preserves_measured_on_v3_failure() {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new("loudness-v3-sql")
            .expect("scratch dir");
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).expect("template db");
        let db = Db::open_for_tests(&path).expect("test db");
        db.write_blocking(Lane::Background, "test.seed_v2", |tx| {
            tx.execute_batch(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) \
                 VALUES ('al1', 'r1', 'k1', 'Al', 'al', '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, ingest_source, imported_at, membership_source) \
                 VALUES ('t1', 'al1', 'r1', '/m/01.flac', '01.flac', 'h1', 1000, 100, 'rev1', 'T1', 't1', 'Al', 'al', 'flac', 'scan', 1, 'automatic'); \
                 INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, sound_start_ms, fade_start_ms, sound_end_ms, measure_version) \
                 VALUES ('t1', 'rev1', 'measured', 0.9, X'01', 1000, 100, 190000, 200000, 2);",
            )?;
            Ok::<_, DbError>(())
        })
        .expect("seed");

        let roots_json = r#"["r1"]"#;
        let (due_v3, due_unmeasured) = db
            .read_blocking("test.due_check", |conn| {
                let due_v3 = conn
                    .prepare_cached(sql::DUE.text())?
                    .query_map(rusqlite::params![roots_json, 20i64, MEASURE_VERSION], |r| {
                        sql::DueTrack::read(r)
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let due_unmeasured = conn
                    .prepare_cached(sql::DUE_UNMEASURED.text())?
                    .query_map(rusqlite::params![roots_json, 20i64], sql::DueTrack::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, DbError>((due_v3, due_unmeasured))
            })
            .expect("query due");

        assert_eq!(due_v3.len(), 1, "v2 row is due for v3 backfill");
        assert!(
            due_unmeasured.is_empty(),
            "v2 row must NOT trigger files_due() and starve sound analysis"
        );

        // Failing v3 re-measurement on the same stat_revision keeps outcome='measured'
        // and leaves unmeasurable_reason NULL (no CHECK violation!).
        let failed_v3 = Found {
            track_id: "t1".to_owned(),
            stat_revision: "rev1".to_owned(),
            outcome: LoudnessOutcome::Unmeasurable,
            peak: None,
            blocks: None,
            edges: None,
            forensics: None,
            unmeasurable_reason: Some(UnmeasurableReason::OutOfTime),
            at_ms: 2000,
        };
        db.write_blocking(Lane::Background, "test.keep_fail", |tx| {
            let mut stmt = tx.prepare_cached(sql::KEEP.text())?;
            failed_v3.execute(&mut stmt)?;
            Ok::<_, DbError>(())
        })
        .expect("keep_fail succeeds without CHECK violation");

        let (outcome, ver, reason, peak): (String, i64, Option<String>, Option<f64>) = db
            .read_blocking("test.read_kept", |conn| {
                conn.query_row(
                    "SELECT outcome, measure_version, unmeasurable_reason, peak FROM library_loudness_measurements WHERE local_track_id = 't1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .map_err(DbError::from)
            })
            .expect("read back");
        assert_eq!(outcome, "measured");
        assert_eq!(ver, MEASURE_VERSION);
        assert_eq!(reason, None);
        assert_eq!(peak, Some(0.9));
    }
}
