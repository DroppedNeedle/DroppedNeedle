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

impl DownloadStore<'_> {
    /// Store the stamps of the files landed on the attempt with `source`
    /// and `job_name`. False when no attempt has that name.
    pub fn store_stamps(
        &self,
        source: &SourceTag,
        job_name: &str,
        stamps: &Stamps,
        now: f64,
    ) -> Result<bool, StoreError> {
        let json = serde_json::to_string(stamps).map_err(|error| StoreError::StoredPaths {
            job_name: job_name.to_owned(),
            detail: error.to_string(),
        })?;
        let changed = self.conn.execute(
            sql::SET_STORED_STAMPS.text(),
            rusqlite::params![source, job_name, json, ms(now)],
        )?;
        Ok(changed > 0)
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
        // Only an attempt settled to discard, or one whose discard is being
        // retried, gives its files up.
        let keeps = !matches!(
            AttemptState::parse(&row.state),
            Some(
                AttemptState::CleanupPending
                    | AttemptState::WorkspaceRemoved
                    | AttemptState::Complete
            )
        ) || AttemptDisposition::parse(&row.disposition)
            != Some(AttemptDisposition::Discard);
        if keeps {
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
