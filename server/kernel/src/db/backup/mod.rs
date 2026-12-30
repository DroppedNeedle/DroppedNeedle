//! Online backup and restore: verified copies, then rotation.
//!
//! Backup uses the SQLite Online Backup API stepped at 256 pages, matching
//! the v2 capture path: each step holds the source lock briefly and yields
//! between steps, so foreground writes keep their lane while a backup runs.
//! `VACUUM INTO` is rejected as the mechanism on purpose: it holds a shared
//! lock for its whole run and would stall the writer lane for seconds on a
//! large catalog. It is used only on the finished staging copy, which
//! nothing else reads.
//!
//! The flow is a room check, stage into the backups directory, fold the
//! staging WAL into the main image, switch the copy to rollback-journal
//! mode (so a read-only open of a backup never makes `-wal`/`-shm` files),
//! `integrity_check` plus `foreign_key_check` on the staging copy, gzip it,
//! read the stored file back and check it unpacks to the checked bytes,
//! atomic rename into place, then rotate older backups out. One backup runs
//! at a time. Verification always precedes rotation: a failed backup
//! removes nothing.
//!
//! Each backup has a kind: scheduled (the nightly loop), manual ("Back up
//! now") or before an upgrade. Each kind rotates only within itself (see
//! [`RETENTION`]), so a crash-looping upgrade never rotates away the
//! nightly ones. Retention counts the newest days and weeks that hold a
//! backup, never back from today.
//!
//! Restore takes a backup back into an empty directory and refuses occupied
//! targets, version-newer backups (unless downgrade is allowed) and,
//! always, any backup the schema runner would refuse at boot. A plain
//! `.db` backup is checked before anything is copied; a `.db.gz` one is
//! unpacked into the restore's temporary file and checked there.
//!
//! Every file a backup or restore writes is synced before it is renamed or
//! linked into place, and its folder after, so a power cut leaves either
//! the old name or the whole new file. A restore never replaces a database:
//! it places the copy with a hard link, which fails on a name that is
//! taken, and an entry in the target it cannot read counts as taken. The
//! folder syncs open a directory, so this module is for Unix hosts only.
//!
//! A backup carries the undo folder too. The copies a backup's database
//! names are copied into one pool beside the backups, `backups/undo`,
//! shared by every kept backup, so each backup adds only the copies that
//! are new since the last one; after rotation the pool keeps only what a
//! kept backup names, as its manifest lists them (a plain `.db` backup's
//! own database for older ones). A restore puts the copies back first and
//! the database last, so a crash in between never leaves a database naming
//! copies that are not there.
//!
//! A second backups folder, when an admin set one, gets a checked copy of
//! each kept backup and the undo copies it names, in the same layout, and
//! is pruned by the same retention over its own manifests. It is used only
//! while it holds the app's marker and sits on another filesystem. The key
//! file is never copied there.

mod io;
mod manual_covers;
mod restore;
mod second_folder;

use std::{
    collections::HashSet,
    io as std_io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{
    error::DbError,
    fs::same_filesystem,
    manual_covers::{self as manual_store, MANUAL_COVERS_DIR_NAME, ManualCoversDir},
    undo_dir::{self, UNDO_DIR_NAME, UndoDir, ensure_dir, sync_dir},
    writer::CancelFlag,
};
use crate::clock::Clock;

use io::{
    backup_file_name, clean_pool, compact_staging, copy_live, copy_undo, fold_staging, leave_wal,
    listed_backups, pack_staging, remove_staging_sidecars, remove_staging_tree, room_needed,
    rotate_backups, verify_staging, write_synced,
};

pub use io::{
    backup_order, backup_undo_names, file_sha256, is_backup_name, is_packed_name, manifest_path,
    named_undo_copies, open_immutable, read_sha256,
};
pub use manual_covers::{backup_manual_cover_names, named_manual_covers};
pub use restore::CheckCopy;
pub use second_folder::{
    SECOND_FOLDER_MARKER, SecondFolderCopy, SecondFolderError, mark_second_folder,
};

/// Pages copied per backup step. The v2 `pages=256` value, unchanged.
pub const BACKUP_STEP_PAGES: i32 = 256;
/// Pause between steps so live writers slip through.
const BACKUP_STEP_PAUSE: Duration = Duration::from_millis(10);
/// Manifest sidecar suffix: `<backup>.manifest.json`.
pub const MANIFEST_SUFFIX: &str = ".manifest.json";
/// A backup this build writes: `library-<ms>-<seq>.db.gz`.
pub const PACKED_SUFFIX: &str = ".db.gz";
/// A backup from before compression, or one placed by hand.
pub const PLAIN_SUFFIX: &str = ".db";
/// Left in a restore's target until the restored database has its name.
pub const RESTORE_MARKER: &str = ".restore-in-progress";
/// The manifest format this build writes.
const MANIFEST_FORMAT: u32 = 3;
/// A backup dated further than this ahead of the clock is not counted as
/// done, not bucketed and never removed.
pub const AHEAD_TOLERANCE_MS: i64 = 60 * 60 * 1000;
/// Room kept free beyond what a backup needs.
const ROOM_MARGIN_BYTES: u64 = 64 * 1024 * 1024;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// How many backups of each kind are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// The newest scheduled backup of each of this many newest UTC days
    /// that hold one.
    pub daily: usize,
    /// The newest scheduled backup of each of this many newest ISO weeks
    /// that hold one.
    pub weekly: usize,
    /// The newest backup taken before an upgrade for each of this many
    /// newest schema versions.
    pub pre_upgrade: usize,
    /// The newest backups taken by hand.
    pub manual: usize,
}

/// What every backups folder keeps. Fixed, not a setting.
pub const RETENTION: Retention = Retention {
    daily: 7,
    weekly: 4,
    pre_upgrade: 3,
    manual: 3,
};

/// Why a backup was taken. A manifest without one, or a backup without a
/// manifest, reads as manual.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BackupKind {
    /// The nightly loop.
    Scheduled,
    /// A person asked for it ("Back up now").
    #[default]
    Manual,
    /// Taken at boot before a schema upgrade.
    PreUpgrade,
}

/// How a backup file is stored. A manifest without one reads as plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compression {
    /// The database file as it is.
    #[default]
    None,
    /// gzip.
    Gzip,
}

/// Why a backup did not run.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// The backups folder lacks the room a backup needs. Nothing was
    /// staged and nothing rotated.
    #[error("no room for a backup: it needs {needed} bytes free and {free} are")]
    NoRoom {
        /// Bytes the backup needs free.
        needed: u64,
        /// Bytes free.
        free: u64,
    },
    /// Another backup is running. Nothing was done.
    #[error("another backup is running")]
    Running,
    /// The backup itself failed; [`DbError::IntegrityFailed`] means the
    /// live database failed its check.
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Progress callback: `(copied_pages, total_pages)`.
pub type BackupProgress = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// Recorded with every backup: identity, size, kind and schema stamp.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupManifest {
    /// Format marker for future readers.
    pub format_version: u32,
    /// Hex SHA-256 of the stored backup file: for a `.db.gz`, of its
    /// compressed bytes.
    pub sha256: String,
    /// Size of the stored backup file in bytes.
    pub size_bytes: u64,
    /// `user_version` stamped in the backup file.
    pub user_version: i64,
    /// When the backup was taken.
    pub created_at: SystemTime,
    /// Why it was taken.
    #[serde(default)]
    pub kind: BackupKind,
    /// How the file is stored.
    #[serde(default)]
    pub compression: Compression,
    /// Hex SHA-256 of the database the stored file holds once unpacked:
    /// the bytes the integrity check passed. Absent before format 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_sha256: Option<String>,
    /// That database's size in bytes. Absent before format 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_bytes: Option<u64>,
    /// Undo copies the backup holds in the pool.
    #[serde(default)]
    pub undo_blobs: u64,
    /// Their size in bytes.
    #[serde(default)]
    pub undo_bytes: u64,
    /// Copies the database named that were already missing or damaged
    /// when the backup was taken.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undo_missing: Vec<String>,
    /// Every undo copy the database names, the missing ones included. The
    /// pool keeps what a kept backup lists here. Absent before format 3,
    /// whose plain `.db` backups are read for their names instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_named: Option<Vec<String>>,
    /// Manual album covers the backup holds in the pool.
    #[serde(default)]
    pub manual_cover_blobs: u64,
    /// Their size in bytes.
    #[serde(default)]
    pub manual_cover_bytes: u64,
    /// Manual album covers the database named that were already missing or
    /// damaged when the backup was taken.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_cover_missing: Vec<String>,
    /// Every manual album cover the database names, the missing ones included.
    /// Absent in older format-3 manifests, which are read as empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_cover_named: Option<Vec<String>>,
}

/// What one backup run produced.
#[derive(Debug, Clone)]
pub struct BackupReport {
    /// Final backup file path.
    pub path: PathBuf,
    /// Manifest written beside it.
    pub manifest: BackupManifest,
    /// How long the run took.
    pub duration: Duration,
}

/// What one restore produced.
#[derive(Debug, Clone)]
pub struct RestoredBackup {
    /// Restored database file path.
    pub path: PathBuf,
    /// Bytes copied.
    pub bytes: u64,
    /// `user_version` stamped in the restored file.
    pub user_version: i64,
    /// Undo copies put back.
    pub undo_blobs: u64,
    /// Undo copies the database names that the backup did not hold.
    pub undo_missing: Vec<String>,
    /// Manual album covers put back.
    pub manual_cover_blobs: u64,
    /// Manual album covers the database names that the backup did not hold.
    pub manual_cover_missing: Vec<String>,
    /// How the database took its name.
    pub placement: Placement,
}

/// How a restored database took its name, none of which replaces a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// A hard link from the synced copy.
    HardLink,
    /// The filesystem has no hard links: a rename that refuses a taken
    /// name (`renameat2` with `RENAME_NOREPLACE`).
    RenameNoReplace,
    /// The filesystem has neither: a plain rename, made only after the
    /// name was found free under the restore's exclusive lock.
    RenameAfterCheck,
}

/// What the `-wal` file beside a database holds.
#[derive(Debug)]
pub enum WalState {
    /// There is none.
    Absent,
    /// It is there and 0 bytes long.
    Empty,
    /// It holds this many bytes, which a read of the main file alone
    /// would leave out.
    HoldsData(u64),
    /// Its metadata cannot be read (any error but not found), so what it
    /// holds is unknown.
    Unreadable(std_io::Error),
}

/// The `-wal` file beside a database.
#[must_use]
pub fn wal_path(db_path: &Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

/// What the `-wal` file beside `db_path` holds. Only not-found counts as
/// absent and only length 0 as empty: a file that cannot be read is never
/// taken for an empty one.
#[must_use]
pub fn wal_state(db_path: &Path) -> WalState {
    match std::fs::metadata(wal_path(db_path)) {
        Ok(meta) if meta.len() == 0 => WalState::Empty,
        Ok(meta) => WalState::HoldsData(meta.len()),
        Err(error) if error.kind() == std_io::ErrorKind::NotFound => WalState::Absent,
        Err(error) => WalState::Unreadable(error),
    }
}

/// Backup and restore against one live database file.
pub struct BackupService {
    db_path: PathBuf,
    backup_dir: PathBuf,
    clock: Arc<dyn Clock>,
    staging_seq: AtomicU64,
    live: Mutex<HashSet<PathBuf>>,
    database_in_memory: bool,
    /// Held by the one backup that runs, until its last file step ends.
    running: Arc<AtomicBool>,
    /// Free bytes on the filesystem holding a path.
    free_space: fn(&Path) -> std_io::Result<u64>,
}

impl std::fmt::Debug for BackupService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupService")
            .field("db_path", &self.db_path)
            .field("backup_dir", &self.backup_dir)
            .finish_non_exhaustive()
    }
}

/// The one backup's turn: taken before it starts, given back when the last
/// step that holds it ends, even when its caller stopped waiting.
struct Turn(Arc<AtomicBool>);

impl Turn {
    fn take(running: &Arc<AtomicBool>) -> Option<Self> {
        running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(Arc::clone(running)))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl BackupService {
    /// Wire the service; `clock` dates and names each backup. The
    /// directory is created on the first backup. `database_in_memory` is
    /// what the boot check found: the database sits on a filesystem held in
    /// memory, so it and these backups are lost on restart.
    pub fn new(
        db_path: &Path,
        backup_dir: &Path,
        clock: Arc<dyn Clock>,
        database_in_memory: bool,
    ) -> Self {
        Self {
            db_path: db_path.to_owned(),
            backup_dir: backup_dir.to_owned(),
            clock,
            staging_seq: AtomicU64::new(0),
            live: Mutex::new(HashSet::new()),
            database_in_memory,
            running: Arc::new(AtomicBool::new(false)),
            free_space: crate::disk::free_bytes,
        }
    }

    /// Read free space through `probe` instead of the filesystem, so a test
    /// can pin what the room check sees.
    #[must_use]
    pub fn with_space_probe(mut self, probe: fn(&Path) -> std_io::Result<u64>) -> Self {
        self.free_space = probe;
        self
    }

    /// Now, in milliseconds, by the service's clock.
    pub fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// Now, as wall-clock milliseconds, by the service's clock.
    fn now_millis(&self) -> u64 {
        u64::try_from(self.clock.now_ms()).unwrap_or(0)
    }

    /// Backups directory this service rotates within.
    pub fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    /// True when the database sits on a filesystem held in memory, as the
    /// boot check found.
    pub fn database_in_memory(&self) -> bool {
        self.database_in_memory
    }

    /// When the newest scheduled backup in the folder was taken, by its
    /// name, in milliseconds. One dated more than [`AHEAD_TOLERANCE_MS`]
    /// ahead of the clock does not count. Blocking.
    pub fn newest_scheduled_at(&self) -> Result<Option<i64>, DbError> {
        let entries = match listed_backups(&self.backup_dir) {
            Ok(entries) => entries,
            Err(DbError::Io(error)) if error.kind() == std_io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let ahead = self.clock.now_ms().saturating_add(AHEAD_TOLERANCE_MS);
        Ok(entries
            .iter()
            .filter(|entry| entry.kind == BackupKind::Scheduled && entry.millis <= ahead)
            .map(|entry| entry.millis)
            .max())
    }

    /// Copy the live database out: check for room, sweep stale staging,
    /// stage, verify, copy the undo copies it names, compress, rename,
    /// rotate. One runs at a time: another answers
    /// [`BackupError::Running`]. The progress callback fires after every
    /// step with copied and total page counts. Blocking SQLite and file
    /// work runs off the async runtime. A tripped `cancel` stops the copy
    /// between steps and removes the staging file; nothing renames or
    /// rotates.
    pub async fn backup(
        &self,
        kind: BackupKind,
        progress: Option<BackupProgress>,
        cancel: &CancelFlag,
    ) -> Result<BackupReport, BackupError> {
        let turn = Turn::take(&self.running).ok_or(BackupError::Running)?;
        ensure_dir(&self.backup_dir).map_err(DbError::from)?;
        if !same_filesystem(&self.db_path, &self.backup_dir).map_err(DbError::from)? {
            return Err(DbError::StagingCrossFilesystem {
                path: self.backup_dir.clone(),
            }
            .into());
        }
        self.sweep_stale_staging();
        self.check_room().await?;
        let (staging, seq) = self.staging_path();
        self.mark_live(&staging);
        let outcome = self
            .backup_inner(turn, kind, &staging, seq, progress, cancel)
            .await
            .inspect_err(|_| {
                remove_staging_tree(&staging);
            });
        self.unmark_live(&staging);
        Ok(outcome?)
    }

    /// Refuse a backup the backups folder has no room for: 2.5 times the
    /// database's pages (the staging copy, its compacted copy and the
    /// compressed file), the undo copies the pool lacks, and a margin. A
    /// free space that cannot be read lets the backup go ahead.
    async fn check_room(&self) -> Result<(), BackupError> {
        let db_path = self.db_path.clone();
        let backup_dir = self.backup_dir.clone();
        let free_space = self.free_space;
        tokio::task::spawn_blocking(move || {
            let needed = room_needed(&db_path, &backup_dir)?;
            match free_space(&backup_dir) {
                Ok(free) if free < needed => Err(BackupError::NoRoom { needed, free }),
                Ok(_) => Ok(()),
                Err(error) => {
                    tracing::warn!(%error, "free space in the backups folder cannot be read; backing up anyway");
                    Ok(())
                }
            }
        })
        .await
        .map_err(|_| DbError::WriteFailed {
            operation: "backup".to_owned(),
            cause: "room check task failed to join".to_owned(),
        })?
    }

    /// Stage, verify, compress, rename, and rotate one backup into its
    /// final name. `turn` is held until the last file step ends.
    async fn backup_inner(
        &self,
        turn: Turn,
        kind: BackupKind,
        staging: &Path,
        seq: u64,
        progress: Option<BackupProgress>,
        cancel: &CancelFlag,
    ) -> Result<BackupReport, DbError> {
        let source_path = self.db_path.clone();
        let now_ms = self.now_millis();
        let created_at = UNIX_EPOCH + Duration::from_millis(now_ms);
        let final_name = backup_file_name(created_at, seq);
        let final_path = self.backup_dir.join(&final_name);
        let started = Instant::now();
        // Held from before the copy until the undo copies and manual covers
        // it names are in their pools: no sweep removes one in between, and
        // no other backup cleans the pools under this one.
        let live = UndoDir::new(undo_dir::beside(&self.db_path));
        let pool = UndoDir::new(self.backup_dir.join(UNDO_DIR_NAME));
        let live_manual = ManualCoversDir::new(manual_store::beside(&self.db_path));
        let pool_manual = ManualCoversDir::new(self.backup_dir.join(MANUAL_COVERS_DIR_NAME));
        let holds = {
            let (live, pool, live_manual, pool_manual) = (
                live.clone(),
                pool.clone(),
                live_manual.clone(),
                pool_manual.clone(),
            );
            tokio::task::spawn_blocking(move || {
                Ok::<_, DbError>((
                    live.hold_shared()?,
                    pool.hold_exclusive()?,
                    live_manual.hold_shared()?,
                    pool_manual.hold_exclusive()?,
                ))
            })
            .await
            .map_err(|_| DbError::WriteFailed {
                operation: "backup".to_owned(),
                cause: "companion folder lock task failed to join".to_owned(),
            })??
        };
        let staging_for_copy = staging.to_owned();
        let cancel_for_copy = cancel.clone();
        let (copied, turn) = tokio::task::spawn_blocking(move || {
            let copied = copy_live(&source_path, &staging_for_copy, progress, &cancel_for_copy);
            (copied, turn)
        })
        .await
        .map_err(|_| DbError::WriteFailed {
            operation: "backup".to_owned(),
            cause: "backup task failed to join".to_owned(),
        })?;
        let copied = copied?;
        if cancel.is_cancelled() {
            return Err(DbError::Cancelled {
                operation: "backup".to_owned(),
                chunks: copied as usize,
            });
        }
        // Verify, hash, copy the undo copies, compress, publish and rotate
        // are file and SQLite work: keep them off the async workers like
        // the copy itself.
        let staging = staging.to_owned();
        let backup_dir = self.backup_dir.clone();
        let cancel = cancel.clone();
        let (path, manifest) = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let (_live_hold, pool_hold, _live_manual_hold, pool_manual_hold) = holds;
            fold_staging(&staging)?;
            compact_staging(&staging)?;
            leave_wal(&staging)?;
            let checked = verify_staging(&staging)?;
            let undo = copy_undo(&staging, &live, &pool, &pool_hold, &cancel)?;
            let manual = manual_covers::copy_manual_covers(
                &staging,
                &live_manual,
                &pool_manual,
                &pool_manual_hold,
                &cancel,
            )?;
            remove_staging_sidecars(&staging);
            let packed = pack_staging(&staging, &checked.sha256)?;
            let manifest = BackupManifest {
                format_version: MANIFEST_FORMAT,
                sha256: packed.sha256,
                size_bytes: packed.size_bytes,
                user_version: checked.user_version,
                created_at,
                kind,
                compression: Compression::Gzip,
                db_sha256: Some(checked.sha256),
                db_bytes: Some(checked.size_bytes),
                undo_blobs: undo.blobs,
                undo_bytes: undo.bytes,
                undo_missing: undo.missing,
                undo_named: Some(undo.named),
                manual_cover_blobs: manual.blobs,
                manual_cover_bytes: manual.bytes,
                manual_cover_missing: manual.missing,
                manual_cover_named: Some(manual.named),
            };
            // The manifest takes its name first and the backup last: a
            // finished backup always has its manifest beside it.
            write_synced(
                &manifest_path(&staging),
                &manifest_path(&final_path),
                serde_json::to_string_pretty(&manifest)?.as_bytes(),
            )?;
            sync_dir(&backup_dir)?;
            if let Err(error) = std::fs::rename(&packed.path, &final_path) {
                let _ = std::fs::remove_file(manifest_path(&final_path));
                return Err(error.into());
            }
            sync_dir(&backup_dir)?;
            // The checked copy lives on in the compressed file.
            if let Err(error) = std::fs::remove_file(&staging) {
                tracing::debug!(%error, "a backup's staging copy stays for the next sweep");
            }
            if let Err(error) = rotate_backups(&backup_dir, now_ms as i64, RETENTION) {
                tracing::warn!(%error, "older backups stay until the next backup rotates them");
            }
            if let Err(error) = clean_pool(&backup_dir, &pool, &pool_hold) {
                tracing::warn!(
                    %error,
                    "undo copies no backup names stay in the pool until the next backup"
                );
            }
            if let Err(error) =
                manual_covers::clean_manual_pool(&backup_dir, &pool_manual, &pool_manual_hold)
            {
                tracing::warn!(
                    %error,
                    "manual covers no backup names stay in the pool until the next backup"
                );
            }
            Ok::<_, DbError>((final_path, manifest))
        })
        .await
        .map_err(|_| DbError::WriteFailed {
            operation: "backup".to_owned(),
            cause: "backup verify task failed to join".to_owned(),
        })??;
        Ok(BackupReport {
            path,
            manifest,
            duration: started.elapsed(),
        })
    }

    /// Unique staging path inside the backups directory, with its sequence
    /// number for the final name.
    fn staging_path(&self) -> (PathBuf, u64) {
        let seq = self.staging_seq.fetch_add(1, Ordering::Relaxed);
        let path = self.backup_dir.join(format!(
            ".staging-{}-{}-{}.db",
            std::process::id(),
            self.now_millis(),
            seq
        ));
        (path, seq)
    }

    /// Remove crashed-run leftovers: staging and restore temp files no live
    /// backup or check owns. The live set is read after the folder is
    /// listed: a check marks its file live before it creates it, so any
    /// file the listing holds that a check owns is in the set. A poisoned
    /// lock skips the sweep rather than blocking.
    fn sweep_stale_staging(&self) {
        let entries: Vec<std::fs::DirEntry> = match std::fs::read_dir(&self.backup_dir) {
            Ok(entries) => entries.flatten().collect(),
            Err(_) => return,
        };
        let Ok(live) = self.live.lock().map(|guard| guard.clone()) else {
            return;
        };
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let leftover = name.starts_with(".staging-")
                || (name.starts_with(".restore-") && name.ends_with(".tmp"));
            // A live run's sidecars, compact and compressed copies and
            // manifest share its staging name as a prefix.
            let owned = live.iter().any(|path| {
                path.file_name()
                    .is_some_and(|live_name| name.starts_with(&*live_name.to_string_lossy()))
            });
            if !leftover || owned {
                continue;
            }
            if let Err(error) = std::fs::remove_file(entry.path()) {
                tracing::debug!(
                    file = name,
                    %error,
                    "stale backup staging survived the sweep and stays for the next run"
                );
            }
        }
    }

    /// Track a staging file as live so a concurrent sweep keeps it.
    fn mark_live(&self, staging: &Path) {
        if let Ok(mut live) = self.live.lock() {
            live.insert(staging.to_owned());
        }
    }

    /// Drop a staging file from the live set once it renamed or cleaned up.
    fn unmark_live(&self, staging: &Path) {
        if let Ok(mut live) = self.live.lock() {
            live.remove(staging);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use rusqlite::Connection;
    use sha2::{Digest as _, Sha256};

    use super::{
        io::{Target, hex_digest, judge_target, place_new},
        *,
    };
    use crate::db::datalock::DataLock;

    #[test]
    fn streamed_hash_matches_the_whole_file_hash() {
        let path = std::env::temp_dir().join(format!("dn-hash-{}.bin", std::process::id()));
        let bytes: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let (sha256, size) = file_sha256(&path).unwrap();
        assert_eq!(size, bytes.len() as u64);
        assert_eq!(sha256, hex_digest(&Sha256::digest(&bytes)));
        let _ = std::fs::remove_file(path);
    }

    /// Rotation deletes by name order, so names sort in creation order and
    /// two backups in one millisecond never share a name.
    #[test]
    fn backup_names_sort_and_never_collide() {
        let first = backup_file_name(UNIX_EPOCH + Duration::from_millis(10), 0);
        let second = backup_file_name(UNIX_EPOCH + Duration::from_millis(11), 1);
        assert!(first < second, "later millisecond");
        assert!(first.ends_with(PACKED_SUFFIX), "extension");

        let same_ms = UNIX_EPOCH + Duration::from_millis(10);
        let first = backup_file_name(same_ms, 0);
        let second = backup_file_name(same_ms, 1);
        assert_ne!(first, second, "same millisecond");
        assert!(first < second, "same millisecond");
    }

    /// An entry the listing cannot read means occupied; nothing, or only
    /// the configured database's two locks, means empty.
    #[test]
    fn restore_target_with_an_unreadable_entry_is_occupied() {
        let dir = Path::new("/target");
        let unreadable = vec![
            Ok(OsString::from("music.db.lock")),
            Err(std_io::Error::from_raw_os_error(libc::EACCES)),
        ];
        assert!(matches!(
            judge_target(dir, "music.db", unreadable),
            Err(DbError::Unreadable { .. })
        ));
        assert_eq!(
            judge_target(dir, "music.db", Vec::new()).unwrap(),
            Target::Empty
        );
        let locks = vec![
            Ok(OsString::from("music.db.lock")),
            Ok(OsString::from("music.db.server.lock")),
        ];
        assert_eq!(judge_target(dir, "music.db", locks).unwrap(), Target::Empty);
        let stale_marker = vec![
            Ok(OsString::from(RESTORE_MARKER)),
            Ok(OsString::from("music.db")),
        ];
        assert!(matches!(
            judge_target(dir, "music.db", stale_marker),
            Err(DbError::RestoreTargetNotEmpty { .. })
        ));
    }

    /// Placing onto a name that is taken fails and leaves that file's
    /// bytes as they were.
    #[test]
    fn placing_onto_an_existing_database_never_replaces_it() {
        let dir = crate::test_support::ScratchDir::new("backup-place").unwrap();
        let temp = dir.join(".restore-1-2-3.tmp");
        let target = dir.join("library.db");
        std::fs::write(&temp, b"restored").unwrap();
        std::fs::write(&target, b"already here").unwrap();
        let lock = DataLock::exclusive(&target).unwrap();
        let error = place_new(&temp, &target, &lock).unwrap_err();
        assert_eq!(error.kind(), std_io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), b"already here");
    }

    /// The copy takes the main file only, so a backup whose `-wal` holds
    /// writes is refused rather than restored without them.
    #[test]
    fn a_backup_with_writes_in_its_wal_is_refused() {
        let dir = crate::test_support::ScratchDir::new("backup-wal").unwrap();
        let backup = dir.join("library-1-0.db");
        // Held open so the writes stay in the -wal file.
        let writer = Connection::open(&backup).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t (x INTEGER);")
            .unwrap();
        assert!(matches!(wal_state(&backup), WalState::HoldsData(_)));
        let service = BackupService::new(
            &backup,
            dir.path(),
            Arc::new(crate::clock::SystemClock),
            false,
        );
        let target = dir.join("restored");
        assert!(matches!(
            service.restore(&backup, &target, "library.db", false),
            Err(DbError::BackupWalPresent { .. })
        ));
        assert!(!target.exists(), "nothing was written for a refused backup");
        drop(writer);
    }

    /// Forty days of nightly backups, with ones taken by hand and before
    /// upgrades: a backup refused for room removes nothing, and the next
    /// one that verifies leaves exactly what each kind keeps. Days and
    /// weeks are the newest that hold a backup (day 40 and the week of
    /// January 19 hold none), and one dated a month ahead stays and counts
    /// for nothing.
    #[tokio::test]
    async fn retention_keeps_each_kind_by_its_own_rule() {
        // 2026-01-01, a Thursday, at midnight UTC.
        const DAY0: i64 = 1_767_225_600_000;
        const HOUR: i64 = 60 * 60 * 1000;
        let at = |day: i64, hour: i64| DAY0 + day * DAY_MS + hour * HOUR;
        let dir = crate::test_support::ScratchDir::new("backup-retention").unwrap();
        let db = dir.join("library.db");
        crate::test_support::template::copy_to(&db).unwrap();
        let backups = dir.join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let place = |millis: i64, kind: BackupKind, user_version: i64| {
            let path = backups.join(format!("library-{millis}-0{PACKED_SUFFIX}"));
            std::fs::write(&path, b"x").unwrap();
            let manifest = BackupManifest {
                format_version: MANIFEST_FORMAT,
                sha256: String::new(),
                size_bytes: 1,
                user_version,
                created_at: UNIX_EPOCH + Duration::from_millis(millis as u64),
                kind,
                compression: Compression::Gzip,
                db_sha256: None,
                db_bytes: None,
                undo_blobs: 0,
                undo_bytes: 0,
                undo_missing: Vec::new(),
                undo_named: Some(Vec::new()),
                manual_cover_blobs: 0,
                manual_cover_bytes: 0,
                manual_cover_missing: Vec::new(),
                manual_cover_named: Some(Vec::new()),
            };
            std::fs::write(manifest_path(&path), serde_json::to_vec(&manifest).unwrap()).unwrap();
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        let scheduled = |day| place(at(day, 2), BackupKind::Scheduled, 1);
        let nightly: Vec<(i64, String)> = (0..40)
            .filter(|day| !(18..=24).contains(day))
            .map(|day| (day, scheduled(day)))
            .collect();
        let late = place(at(36, 23), BackupKind::Scheduled, 1);
        let ahead = place(at(70, 2), BackupKind::Scheduled, 1);
        let upgrades: Vec<String> = [(5, 1), (12, 2), (20, 3), (21, 3), (22, 3), (30, 4)]
            .into_iter()
            .map(|(day, version)| place(at(day, 4), BackupKind::PreUpgrade, version))
            .collect();
        let manual: Vec<String> = [1, 2, 15, 33, 39]
            .into_iter()
            .map(|day| place(at(day, 12), BackupKind::Manual, 1))
            .collect();
        // Two backups an older version made, a manifest of format 2 and
        // none at all: spared, and counted in no kind.
        let old_format = place(at(3, 12), BackupKind::Manual, 1);
        let old_manifest = manifest_path(&backups.join(&old_format));
        let mut older: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&old_manifest).unwrap()).unwrap();
        older["format_version"] = 2.into();
        older.as_object_mut().unwrap().remove("kind");
        std::fs::write(&old_manifest, serde_json::to_vec(&older).unwrap()).unwrap();
        let no_manifest = format!("library-{}-0{PLAIN_SUFFIX}", at(4, 12));
        crate::test_support::template::copy_to(&backups.join(&no_manifest)).unwrap();
        let listing = || {
            let mut names: Vec<String> = std::fs::read_dir(&backups)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name != UNDO_DIR_NAME && name != MANUAL_COVERS_DIR_NAME)
                .collect();
            names.sort();
            names
        };
        let before = listing();

        let clock = crate::test_support::ManualClock::at(at(41, 3));
        let no_room = BackupService::new(&db, &backups, Arc::new(clock.clone()), false)
            .with_space_probe(|_| Ok(0));
        assert!(matches!(
            no_room
                .backup(BackupKind::Scheduled, None, &CancelFlag::never())
                .await,
            Err(BackupError::NoRoom { .. })
        ));
        assert_eq!(listing(), before, "a refused backup changed the folder");

        let service = BackupService::new(&db, &backups, Arc::new(clock), false)
            .with_space_probe(|_| Ok(u64::MAX));
        let report = service
            .backup(BackupKind::Scheduled, None, &CancelFlag::never())
            .await
            .unwrap();
        let newest = report
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        // Days 41 and 39 to 34, day 36 by its later backup; weeks: 41
        // (Feb 9-15), 38 (Feb 2-8), 31 (Jan 26 - Feb 1) and 17 (Jan 12-18).
        let days = [39, 38, 37, 35, 34, 31, 17];
        let mut kept: Vec<String> = nightly
            .iter()
            .filter(|(day, _)| days.contains(day))
            .map(|(_, name)| name.clone())
            .chain([late, newest, ahead])
            // The newest for each of the three newest versions.
            .chain([&upgrades[5], &upgrades[4], &upgrades[1]].map(Clone::clone))
            .chain(manual[2..].iter().cloned())
            .chain([old_format])
            .flat_map(|name| [format!("{name}{MANIFEST_SUFFIX}"), name])
            .chain([no_manifest])
            .collect();
        kept.sort();
        assert_eq!(listing(), kept);
    }

    /// Manual covers referenced by `local_album_artwork` (`source = 'manual'`)
    /// are copied into `backups/manual-covers`, pass `restore_report`, survive
    /// backup/restore intact, and unreferenced blobs are pruned on rotation
    /// without failing on older format-3 manifests lacking `manual_cover_named`.
    #[tokio::test]
    async fn manual_covers_survive_backup_restore_and_pool_cleanup() {
        use crate::db::restore_report::{MANUAL_COVERS_CHECK, ReportDepth, restore_report};

        let dir = crate::test_support::ScratchDir::new("backup-manual-covers").unwrap();
        let db = dir.join("library.db");
        crate::test_support::template::copy_to(&db).unwrap();
        let backups = dir.join("backups");
        let live_manual = ManualCoversDir::new(manual_store::beside(&db));
        let hold = live_manual.hold_shared().unwrap();
        let cover_bytes = b"manual-cover-jpeg-fixture-bytes".to_vec();
        let (locator, sha256) = live_manual.put(&hold, &cover_bytes).unwrap();
        drop(hold);

        // Seed a minimal artist, album, and manual artwork row directly.
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, normalized_name, kind, created_at, updated_at)
                 VALUES ('art-1', 'Artist', 'artist', 'artist', 'group', 1, 1);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, album_artist_name, grouping_source, created_at, updated_at)
                 VALUES ('alb-1', 'root-1', 'key-1', 'Album', 'album', 'art-1', 'Artist', 'automatic', 1, 1);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, version, updated_at)
                 VALUES ('alb-1', 'manual', ?1, ?2, 1, 1)",
                rusqlite::params![locator, sha256],
            )
            .unwrap();
        }

        let clock = crate::test_support::ManualClock::at(1_770_000_000_000);
        let service = BackupService::new(&db, &backups, Arc::new(clock), false)
            .with_space_probe(|_| Ok(u64::MAX));
        let report = service
            .backup(BackupKind::Manual, None, &CancelFlag::never())
            .await
            .unwrap();
        assert_eq!(report.manifest.manual_cover_blobs, 1);
        assert_eq!(report.manifest.manual_cover_bytes, cover_bytes.len() as u64);
        assert!(report.manifest.manual_cover_missing.is_empty());
        assert_eq!(
            report.manifest.manual_cover_named.as_deref(),
            Some(std::slice::from_ref(&sha256))
        );

        let backup_name = report
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let preflight =
            restore_report(&backups, &backup_name, ReportDepth::Unpacked(&service)).unwrap();
        assert!(preflight.ok, "{preflight:?}");
        assert!(
            preflight
                .checks
                .iter()
                .any(|c| c.name == MANUAL_COVERS_CHECK && c.passed)
        );

        // Restore into a fresh target directory and confirm manual-covers blob matches.
        let target = dir.join("restored");
        let restored = service
            .restore(&report.path, &target, "library.db", false)
            .unwrap();
        assert_eq!(restored.manual_cover_blobs, 1);
        assert!(restored.manual_cover_missing.is_empty());
        let restored_manual = ManualCoversDir::new(target.join(MANUAL_COVERS_DIR_NAME));
        assert_eq!(
            restored_manual.read(&sha256).unwrap(),
            crate::db::undo_dir::Stored::Found(cover_bytes)
        );

        // Older format-3 manifest without `manual_cover_named` must deserialize cleanly.
        let legacy_json = r#"{
            "format_version": 3,
            "sha256": "abc",
            "size_bytes": 10,
            "user_version": 1,
            "created_at": {"secs_since_epoch": 1, "nanos_since_epoch": 0},
            "kind": "manual",
            "compression": "gzip",
            "undo_named": []
        }"#;
        let legacy: BackupManifest = serde_json::from_str(legacy_json).unwrap();
        assert!(legacy.manual_cover_named.is_none());
        assert_eq!(legacy.manual_cover_blobs, 0);
    }
}
