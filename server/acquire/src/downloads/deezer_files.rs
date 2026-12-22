//! Journal rows behind the Deezer cleanup: the stamps a landing takes of
//! Deemix's files, and what a discard reads before it removes them.
//!
//! Deemix names its folders by artist and album, not by job, so a file is
//! removed only by its exact stored path, only while it still carries the
//! stamp its landing took, and never while another Deezer attempt that
//! still needs its files stores the same path.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use rusqlite::OptionalExtension as _;

use super::source_tag::SourceTag;
use super::sql;
use super::state::{AttemptDisposition, AttemptState};
use super::store::{DownloadStore, StoreError};
use crate::db::ms_from_secs_f64 as ms;
use crate::landing::confine::Identity;
use crate::reason::Reason;

/// The stamp of each landed file, by its stored path.
pub type Stamps = BTreeMap<PathBuf, Identity>;

/// What a Deezer discard may remove.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeezerFiles {
    /// This attempt's stamped files. Empty when it keeps its files
    /// (preserved, or waiting on an operator) or stamped none.
    pub own: Stamps,
    /// Paths another Deezer attempt still needs.
    pub kept: HashSet<PathBuf>,
}

/// Only an attempt settled to discard (or whose discard is being retried),
/// and that actually started at Deemix, gives its files up.
fn is_discard_eligible(row: &sql::DeezerOwnFilesRow) -> bool {
    matches!(
        AttemptState::parse(&row.state),
        Some(
            AttemptState::CleanupPending | AttemptState::WorkspaceRemoved | AttemptState::Complete
        )
    ) && AttemptDisposition::parse(&row.disposition) == Some(AttemptDisposition::Discard)
        && row.error_code.as_deref() != Some(Reason::NeverStarted.code())
}

impl DownloadStore<'_> {
    /// Merge newly discovered `new_paths` and their `new_stamps` onto the
    /// Deezer attempt `job_name` in one write transaction.
    ///
    /// Existing stored paths stay in order (only absent paths are appended),
    /// and existing stamps are never overwritten (`entry(path).or_insert`),
    /// so a later wind-down pass cannot adopt a file overwritten since an
    /// earlier pass stamped it. Returns `false` when no Deezer attempt has
    /// `job_name`.
    pub fn store_new_files_and_stamps(
        &self,
        job_name: &str,
        new_paths: &[PathBuf],
        new_stamps: &Stamps,
        now: f64,
    ) -> Result<bool, StoreError> {
        let decode = |detail: serde_json::Error| StoreError::StoredPaths {
            job_name: job_name.to_owned(),
            detail: detail.to_string(),
        };
        let Some(row) = self
            .conn
            .query_row(
                sql::DEEZER_OWN_FILES.text(),
                [job_name],
                sql::DeezerOwnFilesRow::read,
            )
            .optional()?
        else {
            return Ok(false);
        };
        let mut paths: Vec<PathBuf> = serde_json::from_str(&row.paths_json).map_err(decode)?;
        let mut stamps: Stamps = serde_json::from_str(&row.stamps_json).map_err(decode)?;
        for path in new_paths {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
        for (path, identity) in new_stamps {
            stamps.entry(path.clone()).or_insert(*identity);
        }
        let paths_json = serde_json::to_string(&paths).map_err(decode)?;
        let stamps_json = serde_json::to_string(&stamps).map_err(decode)?;
        let now_ms = ms(now);
        let changed = self.conn.execute(
            sql::SET_STORED_PATHS.text(),
            rusqlite::params![SourceTag::Deezer, job_name, paths_json, now_ms],
        )?;
        self.conn.execute(
            sql::SET_STORED_STAMPS.text(),
            rusqlite::params![SourceTag::Deezer, job_name, stamps_json, now_ms],
        )?;
        Ok(changed > 0)
    }

    /// Stored paths of a Deezer attempt that is eligible for discard
    /// (`cleanup_pending`, `workspace_removed`, or `complete` with
    /// disposition `discard` and not `never_started`). `None` when the
    /// attempt does not exist or keeps its files.
    pub fn deezer_discard_paths(&self, job_name: &str) -> Result<Option<Vec<PathBuf>>, StoreError> {
        let decode = |detail: serde_json::Error| StoreError::StoredPaths {
            job_name: job_name.to_owned(),
            detail: detail.to_string(),
        };
        let Some(row) = self
            .conn
            .query_row(
                sql::DEEZER_OWN_FILES.text(),
                [job_name],
                sql::DeezerOwnFilesRow::read,
            )
            .optional()?
        else {
            return Ok(None);
        };
        if !is_discard_eligible(&row) {
            return Ok(None);
        }
        let paths: Vec<PathBuf> = serde_json::from_str(&row.paths_json).map_err(decode)?;
        Ok(Some(paths))
    }

    /// What the discard of the Deezer attempt `job_name` may remove. A
    /// stored path with no stamp is not this attempt's to remove.
    pub fn deezer_files(&self, job_name: &str) -> Result<DeezerFiles, StoreError> {
        let decode = |detail: serde_json::Error| StoreError::StoredPaths {
            job_name: job_name.to_owned(),
            detail: detail.to_string(),
        };
        let Some(row) = self
            .conn
            .query_row(
                sql::DEEZER_OWN_FILES.text(),
                [job_name],
                sql::DeezerOwnFilesRow::read,
            )
            .optional()?
        else {
            return Ok(DeezerFiles::default());
        };
        if !is_discard_eligible(&row) {
            return Ok(DeezerFiles::default());
        }
        let paths: HashSet<PathBuf> = serde_json::from_str(&row.paths_json).map_err(decode)?;
        let mut own: Stamps = serde_json::from_str(&row.stamps_json).map_err(decode)?;
        own.retain(|path, _| paths.contains(path));
        if own.is_empty() {
            return Ok(DeezerFiles::default());
        }
        let mut statement = self.conn.prepare_cached(sql::DEEZER_KEPT_FILES.text())?;
        let mut kept = HashSet::new();
        for json in statement.query_map([job_name], |row| row.get::<_, String>(0))? {
            kept.extend(serde_json::from_str::<Vec<PathBuf>>(&json?).map_err(decode)?);
        }
        Ok(DeezerFiles { own, kept })
    }
}
