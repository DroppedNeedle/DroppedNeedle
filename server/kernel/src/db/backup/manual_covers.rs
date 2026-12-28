//! Manual album cover backup, pool pruning, and restore helpers.
//!
//! Keeps [`super`] and [`super::io`] compact while giving `manual-covers/`
//! the exact same verified pool, manifest, space accounting, and staged
//! restore guarantees as `undo/`.

use std::{collections::HashSet, path::Path};

use rusqlite::Connection;

use super::{
    BackupManifest,
    io::{finished_backups, is_packed_name, manifest_path, open_immutable, read_manifest},
};
use crate::db::{
    error::DbError,
    manual_covers::{self, MANUAL_COVERS_DIR_NAME, ManualCoversDir},
    sql,
    undo_dir::{Copied, Hold, Stored, shard_names, sync_dir},
    writer::CancelFlag,
};

/// Manual album covers a database file names that live in `manual-covers/`.
/// A database without `local_album_artwork` names none.
pub fn named_manual_covers(path: &Path) -> Result<Vec<String>, DbError> {
    named_manual_in(&open_immutable(path)?)
}

/// Manual album covers named in an open database connection.
pub(super) fn named_manual_in(connection: &Connection) -> Result<Vec<String>, DbError> {
    let present: i64 =
        connection.query_row(sql::MANUAL_COVERS_TABLE_PRESENT.text(), [], |row| {
            row.get(0)
        })?;
    if present < 1 {
        return Ok(Vec::new());
    }
    let mut stmt = connection.prepare_cached(sql::MANUAL_COVERS_NAMED_IN_FOLDER.text())?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Manual album covers a kept backup names: a gzip backup's from its manifest
/// (older format-3 manifests without `manual_cover_named` treat it as empty so
/// pool cleanup stays backwards compatible), or a plain `.db` backup's own
/// database.
pub fn backup_manual_cover_names(backup: &Path) -> Result<Vec<String>, DbError> {
    if !is_packed_name(backup) {
        return named_manual_covers(backup);
    }
    let manifest: BackupManifest = serde_json::from_slice(&std::fs::read(manifest_path(backup))?)?;
    Ok(manifest.manual_cover_named.unwrap_or_default())
}

/// Bytes needed in `backup_dir/manual-covers` for manual covers the live
/// database names that the backup pool lacks.
pub(super) fn manual_covers_room(
    source: &Connection,
    db_path: &Path,
    backup_dir: &Path,
) -> Result<u64, DbError> {
    let named = named_manual_in(source)?;
    let live = ManualCoversDir::new(manual_covers::beside(db_path));
    let pool = ManualCoversDir::new(backup_dir.join(MANUAL_COVERS_DIR_NAME));
    Ok(named
        .iter()
        .filter(|sha256| !pool.contains(sha256))
        .filter_map(|sha256| live.size_of(sha256))
        .sum())
}

/// What a backup's copy of `manual-covers/` holds.
#[derive(Debug, Default)]
pub(super) struct ManualCoversCopied {
    pub(super) blobs: u64,
    pub(super) bytes: u64,
    pub(super) missing: Vec<String>,
    /// Every manual cover hash the database names.
    pub(super) named: Vec<String>,
}

/// Copy every manual cover the staged database names into the backup pool.
/// A missing or damaged blob is recorded rather than aborting the DB backup.
pub(super) fn copy_manual_covers(
    staging: &Path,
    live: &ManualCoversDir,
    pool: &ManualCoversDir,
    pool_hold: &Hold,
    cancel: &CancelFlag,
) -> Result<ManualCoversCopied, DbError> {
    let mut copied = ManualCoversCopied {
        named: named_manual_covers(staging)?,
        ..ManualCoversCopied::default()
    };
    for sha256 in &copied.named {
        if cancel.is_cancelled() {
            return Err(DbError::Cancelled {
                operation: "backup".to_owned(),
                chunks: copied.blobs as usize,
            });
        }
        match live.copy_to(pool, pool_hold, sha256)? {
            Copied::Copied(size) | Copied::Already(size) => {
                copied.blobs += 1;
                copied.bytes += size;
            }
            outcome @ (Copied::Missing | Copied::Corrupt) => {
                tracing::warn!(
                    blob = %sha256,
                    damaged = outcome == Copied::Corrupt,
                    "a manual cover the database names is not in manual-covers; the backup goes on without it"
                );
                copied.missing.push(sha256.clone());
            }
        }
    }
    Ok(copied)
}

/// Remove from the manual-covers backup pool any blob no kept backup names,
/// plus leftover temp files. Fails before deleting anything if any kept
/// backup's manifest or database cannot be read.
pub(super) fn clean_manual_pool(
    backup_dir: &Path,
    pool: &ManualCoversDir,
    hold: &Hold,
) -> Result<(), DbError> {
    let mut keep = HashSet::new();
    for backup in finished_backups(backup_dir)? {
        keep.extend(backup_manual_cover_names(&backup)?);
    }
    for shard in shard_names() {
        let entries = pool.shard(&shard)?;
        for temp in &entries.temps {
            pool.remove_temp(hold, temp)?;
        }
        for sha256 in entries.blobs {
            if !keep.contains(&sha256) {
                pool.remove(hold, &sha256)?;
            }
        }
    }
    Ok(())
}

/// Stage `named` manual cover blobs from `<backup_dir>/manual-covers` into a
/// temporary directory beneath `target_dir`, then atomically rename it into
/// `target_dir/manual-covers` before the restored database takes its name.
pub(super) fn restore_manual_covers(
    backup_db: &Path,
    target_dir: &Path,
    stem: &str,
    named: Vec<String>,
) -> Result<(u64, Vec<String>), DbError> {
    let known_missing: HashSet<String> = read_manifest(backup_db)
        .map(|manifest| manifest.manual_cover_missing.into_iter().collect())
        .unwrap_or_default();
    let staged = ManualCoversDir::new(target_dir.join(format!("{stem}-manual-covers")));
    let staged_hold = staged.hold_shared()?;
    let pool = ManualCoversDir::new(
        backup_db
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join(MANUAL_COVERS_DIR_NAME),
    );
    let pool_hold = match pool.path().is_dir().then(|| pool.hold_shared()) {
        Some(Err(error)) => {
            tracing::warn!(%error, "the manual covers beside the backup are read without their lock");
            None
        }
        hold => hold.and_then(Result::ok),
    };
    let mut blobs = 0;
    let mut missing = Vec::new();
    for sha256 in named {
        let found = if known_missing.contains(&sha256) {
            None
        } else {
            match pool.read(&sha256) {
                Ok(Stored::Found(bytes)) => Some(bytes),
                Ok(Stored::Missing | Stored::Corrupt) => None,
                Err(error) => {
                    tracing::warn!(blob = %sha256, %error, "a manual cover beside the backup cannot be read");
                    None
                }
            }
        };
        match found {
            Some(bytes) => {
                staged.put(&staged_hold, &bytes)?;
                blobs += 1;
            }
            None => {
                tracing::warn!(
                    blob = %sha256,
                    "the backup lacks a manual cover its database names; affected albums fall back to automatic artwork"
                );
                missing.push(sha256);
            }
        }
    }
    drop(pool_hold);
    drop(staged_hold);
    std::fs::rename(staged.path(), target_dir.join(MANUAL_COVERS_DIR_NAME))?;
    sync_dir(target_dir)?;
    Ok((blobs, missing))
}
