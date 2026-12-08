//! Shared background sweep helpers for the loudness and sound-analysis loops.
//!
//! Both loops walk indexed tracks under currently present library folders,
//! read each file through the no-follow opener while verifying its size and
//! modification time match what the scan recorded, rest proportionally after
//! each file, and back off unreadable files or unmounted folders for an hour.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::scan::{legacy_mtime_eps_seconds, mtime_ns_from_metadata};
use crate::tags::TrackFile;
use crate::wiring::LibraryCore;

/// How hard a background audio loop works: after each file it rests
/// `rest_per_spent` times as long as the file took, and never less than
/// `min_rest`.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    pub min_rest: Duration,
    pub rest_per_spent: f64,
}

impl Pace {
    /// How long to rest after spending `took` on one file.
    #[must_use]
    pub(crate) fn rest_for(&self, took: Duration) -> Duration {
        took.mul_f64(self.rest_per_spent).max(self.min_rest)
    }
}

/// About half of one core.
pub const PACE: Pace = Pace {
    min_rest: Duration::from_millis(500),
    rest_per_spent: 1.0,
};

/// Longest one file may take before it counts as over time / unmeasurable.
pub(crate) const FILE_BUDGET: Duration = Duration::from_secs(600);
/// How long a file that could not be read, or a library folder whose files
/// are not there, waits before it is tried again.
pub(crate) const UNREADABLE_WAIT: Duration = Duration::from_secs(3600);
/// Files in a row under one library folder that are not there before the
/// folder is left for [`UNREADABLE_WAIT`]: a share that is not mounted
/// leaves an empty folder behind.
pub(crate) const MISSING_IN_A_ROW: usize = 5;

/// Tracks and library folders waiting out a failed read between passes.
#[derive(Debug, Default)]
pub(crate) struct WaitTracker {
    waiting: HashMap<(String, String), Instant>,
    roots_waiting: HashMap<String, Instant>,
    missing: HashMap<String, usize>,
}

impl WaitTracker {
    /// Drop expired wait windows and return the currently present library
    /// folder ids that are not waiting out missing files.
    pub(crate) fn active_roots(&mut self, core: &LibraryCore) -> Vec<String> {
        let now = Instant::now();
        self.waiting.retain(|_, until| *until > now);
        self.roots_waiting.retain(|_, until| *until > now);
        present_roots(core)
            .into_iter()
            .filter(|root| !self.roots_waiting.contains_key(root))
            .collect()
    }

    /// Number of track revisions currently waiting out a failed read.
    pub(crate) fn waiting_len(&self) -> usize {
        self.waiting.len()
    }

    /// Whether `root_id` is currently waiting out consecutive missing files.
    pub(crate) fn is_root_waiting(&self, root_id: &str) -> bool {
        self.roots_waiting.contains_key(root_id)
    }

    /// Whether `(track_id, stat_revision)` is waiting out a failed read.
    pub(crate) fn is_track_waiting(&self, track_id: &str, stat_revision: &str) -> bool {
        self.waiting
            .contains_key(&(track_id.to_owned(), stat_revision.to_owned()))
    }

    /// Put `(track_id, stat_revision)` on hold for [`UNREADABLE_WAIT`].
    pub(crate) fn wait_track(&mut self, track_id: &str, stat_revision: &str) {
        self.waiting.insert(
            (track_id.to_owned(), stat_revision.to_owned()),
            Instant::now() + UNREADABLE_WAIT,
        );
    }

    /// Record an unreadable file. Returns `true` when `root_id` hits
    /// [`MISSING_IN_A_ROW`] consecutive missing files and is put on hold for
    /// [`UNREADABLE_WAIT`].
    pub(crate) fn record_unreadable(
        &mut self,
        track_id: &str,
        stat_revision: &str,
        root_id: &str,
        missing: bool,
    ) -> bool {
        self.wait_track(track_id, stat_revision);
        let in_a_row = self.missing.entry(root_id.to_owned()).or_default();
        *in_a_row = if missing { *in_a_row + 1 } else { 0 };
        if *in_a_row >= MISSING_IN_A_ROW {
            self.missing.remove(root_id);
            self.roots_waiting
                .insert(root_id.to_owned(), Instant::now() + UNREADABLE_WAIT);
            return true;
        }
        false
    }

    /// Clear consecutive missing-file streak for `root_id` after a file under
    /// it was opened.
    pub(crate) fn clear_root_missing(&mut self, root_id: &str) {
        self.missing.remove(root_id);
    }
}

/// The library folders that are there now. A folder that is not (a share not
/// mounted) has its tracks left until it is back.
pub(crate) fn present_roots(core: &LibraryCore) -> Vec<String> {
    let mut roots: Vec<String> = core
        .live_registry()
        .root_paths()
        .into_iter()
        .filter(|(_, path)| std::fs::metadata(path).is_ok_and(|meta| meta.is_dir()))
        .map(|(id, _)| id)
        .collect();
    roots.sort();
    roots
}

/// A file's size and modification time, read through the no-follow opener.
pub(crate) fn stat(file: TrackFile<'_>) -> std::io::Result<(u64, i64)> {
    let meta = file.open()?.metadata()?;
    Ok((meta.len(), mtime_ns_from_metadata(&meta)))
}

/// Whether a file's size and modification time are the ones the scan stored,
/// the time within the band the scan allows a v2 row.
pub(crate) fn as_scanned(
    file_size_bytes: i64,
    file_mtime_ns: i64,
    (size, mtime_ns): (u64, i64),
) -> bool {
    let band_ns = legacy_mtime_eps_seconds(file_mtime_ns as f64 / 1e9) * 1e9;
    u64::try_from(file_size_bytes).ok() == Some(size)
        && (mtime_ns.abs_diff(file_mtime_ns) as f64) <= band_ns
}

/// Outcome of validating a due track's file before decoding.
pub(crate) enum CheckedFile<'a> {
    Ready {
        file: TrackFile<'a>,
        before: (u64, i64),
    },
    Wait {
        cause: String,
        missing: bool,
    },
}

/// Resolve `file_path` beneath its library folder, stat it through the
/// no-follow opener, and verify its size and mtime match what the scan stored.
pub(crate) fn check_due_file<'a>(
    file_path: &'a str,
    relative_path: &'a str,
    file_size_bytes: i64,
    file_mtime_ns: i64,
) -> CheckedFile<'a> {
    let Some(file) = TrackFile::in_library(Path::new(file_path), relative_path) else {
        return CheckedFile::Wait {
            cause: "its path lies outside its library folder".to_owned(),
            missing: false,
        };
    };
    let before = match stat(file) {
        Ok(before) => before,
        Err(error) => {
            return CheckedFile::Wait {
                missing: error.kind() == std::io::ErrorKind::NotFound,
                cause: error.to_string(),
            };
        }
    };
    if !as_scanned(file_size_bytes, file_mtime_ns, before) {
        return CheckedFile::Wait {
            cause: "its size or modification time is not what the scan read".to_owned(),
            missing: false,
        };
    }
    CheckedFile::Ready { file, before }
}
