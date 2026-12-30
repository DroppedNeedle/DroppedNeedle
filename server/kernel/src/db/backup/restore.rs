//! Verified backup restore and read-only check unpacking.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use super::{
    BackupService, Placement, RESTORE_MARKER, RestoredBackup, WalState,
    io::{
        check_clean, check_schema, clear_unfinished_restore, is_gzip, named_in, open_immutable,
        place_new, read_manifest, remove_staging_sidecars, unpack_to, user_version,
    },
    wal_path, wal_state,
};
use crate::db::{
    datalock::DataLock,
    error::DbError,
    fs::reject_remote_filesystem,
    undo_dir::{Stored, UNDO_DIR_NAME, UndoDir, ensure_dir, sync_dir},
};

impl BackupService {
    /// Restore a backup file into an empty directory as `db_name`, with
    /// the undo copies it names beside it in `undo`.
    ///
    /// Refuses a backup with writes in its `-wal` file (the copy takes the
    /// main file only), occupied targets, targets on a network filesystem
    /// and, unless `allow_downgrade`, backups newer than this binary. A
    /// backup the schema runner would refuse at any binary (an older
    /// pre-release stamp, or tables with no stamp) is always refused. A
    /// plain backup is checked before anything is written; a gzip one is
    /// unpacked into the restore's temporary file and checked there, under
    /// the data lock, and a refusal clears what it wrote. The target is
    /// empty when it holds nothing but the restore's locks
    /// (`<db_name>.lock`, `<db_name>.server.lock`); one holding only what
    /// an interrupted restore left (its marker, its temporary files,
    /// `undo`, and no `db_name`) is cleared and the restore starts over.
    /// An entry it cannot read counts as occupied. The exclusive data lock
    /// is held for the run, so a server on the target refuses to start and
    /// a running one makes the restore refuse. A copy the backup lacks does
    /// not stop the restore: it is listed in `undo_missing`, and Undo then
    /// skips only the files that need it. The restored database passes
    /// `integrity_check` before it takes its name.
    pub fn restore(
        &self,
        backup_db: &Path,
        target_dir: &Path,
        db_name: &str,
        allow_downgrade: bool,
    ) -> Result<RestoredBackup, DbError> {
        let packed = is_gzip(backup_db)?;
        if !packed {
            match wal_state(backup_db) {
                WalState::Absent | WalState::Empty => {}
                WalState::HoldsData(_) => {
                    return Err(DbError::BackupWalPresent {
                        path: wal_path(backup_db),
                    });
                }
                WalState::Unreadable(reason) => {
                    return Err(DbError::Unreadable {
                        path: wal_path(backup_db),
                        reason,
                    });
                }
            }
            let source = open_immutable(backup_db)?;
            check_schema(&source, allow_downgrade)?;
            check_clean(&source)?;
            drop(source);
        }

        ensure_dir(target_dir)?;
        let target = target_dir.join(db_name);
        reject_remote_filesystem(&target)?;
        let lock = DataLock::exclusive(&target)?;
        clear_unfinished_restore(target_dir, db_name)?;
        let marker = target_dir.join(RESTORE_MARKER);
        std::fs::File::create(&marker)?.sync_all()?;
        sync_dir(target_dir)?;
        let seq = self.staging_seq.fetch_add(1, Ordering::Relaxed);
        let stem = format!(
            ".restore-{}-{}-{}",
            std::process::id(),
            self.now_millis(),
            seq
        );
        let temp = target_dir.join(format!("{stem}.tmp"));
        let source = Source {
            path: backup_db,
            packed,
            allow_downgrade,
        };
        match self.restore_files(&source, target_dir, &stem, &temp, &target, &lock) {
            Ok(restored) => {
                std::fs::remove_file(&marker)?;
                sync_dir(target_dir)?;
                Ok(restored)
            }
            Err(error) => {
                // Removed even when a database by the name turned up, so
                // nothing of this run is left for a retry to trip on.
                if let Err(cleanup) = std::fs::remove_file(&temp)
                    && cleanup.kind() != io::ErrorKind::NotFound
                {
                    tracing::warn!(%cleanup, "a failed restore left its copy in its target");
                }
                if let Err(cleanup) = clear_unfinished_restore(target_dir, db_name) {
                    tracing::warn!(%cleanup, "a failed restore left files in its target");
                }
                Err(error)
            }
        }
    }

    /// The copying half of [`restore`](Self::restore), under its marker:
    /// the database to `temp` (unpacked when the backup is gzip, and then
    /// checked against the schema runner), the undo copies into a
    /// temporary folder, then the folder and last the database to their
    /// names.
    fn restore_files(
        &self,
        source: &Source<'_>,
        target_dir: &Path,
        stem: &str,
        temp: &Path,
        target: &Path,
        lock: &DataLock,
    ) -> Result<RestoredBackup, DbError> {
        let backup_db = source.path;
        let bytes = if source.packed {
            unpack_to(backup_db, temp)?
        } else {
            std::fs::copy(backup_db, temp)?
        };
        std::fs::File::open(temp)?.sync_all()?;
        let (user_version, named, manual_named) = {
            let restored = open_immutable(temp)?;
            if source.packed {
                check_schema(&restored, source.allow_downgrade)?;
            }
            check_clean(&restored)?;
            (
                user_version(&restored)?,
                named_in(&restored)?,
                super::manual_covers::named_manual_in(&restored)?,
            )
        };

        let known_missing: HashSet<String> = read_manifest(backup_db)
            .map(|manifest| manifest.undo_missing.into_iter().collect())
            .unwrap_or_default();
        let staged = UndoDir::new(target_dir.join(format!("{stem}-undo")));
        let staged_hold = staged.hold_shared()?;
        let pool = UndoDir::new(
            backup_db
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .join(UNDO_DIR_NAME),
        );
        // The shared hold only keeps a backup's clean-up off the pool while
        // it is read. A pool that cannot be locked (a read-only backups
        // folder) is read without it: a restore always goes ahead.
        let pool_hold = match pool.path().is_dir().then(|| pool.hold_shared()) {
            Some(Err(error)) => {
                tracing::warn!(%error, "the undo copies beside the backup are read without their lock");
                None
            }
            hold => hold.and_then(Result::ok),
        };
        let mut undo_blobs = 0;
        let mut undo_missing = Vec::new();
        for sha256 in named {
            // A copy the pool cannot give (gone, damaged or unreadable) is
            // listed, never a failed restore; only writing the target fails.
            let found = if known_missing.contains(&sha256) {
                None
            } else {
                match pool.read(&sha256) {
                    Ok(Stored::Found(bytes)) => Some(bytes),
                    Ok(Stored::Missing | Stored::Corrupt) => None,
                    Err(error) => {
                        tracing::warn!(blob = %sha256, %error, "an undo copy beside the backup cannot be read");
                        None
                    }
                }
            };
            match found {
                Some(bytes) => {
                    staged.put(&staged_hold, &bytes)?;
                    undo_blobs += 1;
                }
                None => {
                    tracing::warn!(
                        blob = %sha256,
                        "the backup lacks an undo copy its database names; undo skips the files that need it"
                    );
                    undo_missing.push(sha256);
                }
            }
        }
        drop(pool_hold);
        drop(staged_hold);
        // A rename never replaces a folder that holds anything.
        std::fs::rename(staged.path(), target_dir.join(UNDO_DIR_NAME))?;
        sync_dir(target_dir)?;
        let (manual_cover_blobs, manual_cover_missing) =
            super::manual_covers::restore_manual_covers(backup_db, target_dir, stem, manual_named)?;
        let placement = place_new(temp, target, lock)?;
        sync_dir(target_dir)?;
        // The database is whole under its name now, so a temporary name
        // left behind is only litter.
        if placement == Placement::HardLink
            && let Err(error) = std::fs::remove_file(temp)
        {
            tracing::warn!(%error, "the restore's temporary copy stays beside the database");
        }
        Ok(RestoredBackup {
            path: target.to_owned(),
            bytes,
            user_version,
            undo_blobs,
            undo_missing,
            manual_cover_blobs,
            manual_cover_missing,
            placement,
        })
    }

    /// Unpack a gzip backup in this service's folder for a read-only check.
    /// The copy is a `.restore-*.tmp` file marked live, so a backup's sweep
    /// leaves it, and it is removed when the returned value is dropped.
    /// Blocking.
    pub fn unpack_for_check(&self, backup: &Path) -> Result<CheckCopy<'_>, DbError> {
        let seq = self.staging_seq.fetch_add(1, Ordering::Relaxed);
        let path = self.backup_dir.join(format!(
            ".restore-check-{}-{}-{}.tmp",
            std::process::id(),
            self.now_millis(),
            seq
        ));
        self.mark_live(&path);
        let copy = CheckCopy {
            service: self,
            path,
        };
        unpack_to(backup, &copy.path)?;
        Ok(copy)
    }
}

/// The backup a restore reads.
struct Source<'a> {
    path: &'a Path,
    /// A gzip file, unpacked into the restore's temporary file.
    packed: bool,
    allow_downgrade: bool,
}

/// A gzip backup unpacked for a check, removed when dropped.
pub struct CheckCopy<'a> {
    service: &'a BackupService,
    path: PathBuf,
}

impl CheckCopy<'_> {
    /// The unpacked database.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CheckCopy<'_> {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "a backup check's copy stays for the next sweep");
        }
        remove_staging_sidecars(&self.path);
        self.service.unmark_live(&self.path);
    }
}
