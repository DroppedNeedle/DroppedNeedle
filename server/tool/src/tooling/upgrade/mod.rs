//! In-place upgrade of a v2 data directory to v3.
//!
//! v2 and v3 keep their data in the same two folders, `config/` and
//! `cache/`, which are separate mounts in a container. [`run`] turns a v2
//! pair into a v3 pair without the user moving anything:
//!
//! 1. [`detect`] classifies the folders. Only a v2 layout is upgraded.
//! 2. What the run could not finish is refused (a database path the server
//!    would not open, a `-wal` file that cannot be read, too little free
//!    disk), and the callback addresses that change are listed
//!    ([`check_callbacks`](crate::export::callbacks::check_callbacks)). Without
//!    `callbacks_changed` the run stops there, before anything is locked or
//!    moved.
//! 3. The exclusive [`DataLock`](droppedneedle_kernel::db::datalock::DataLock)
//!    is taken (so a running server refuses the run) and the same refusals run
//!    again.
//! 4. A marker is written, then every v2 entry is renamed into a
//!    `v2-backup/` folder inside its own mount. A rename stays on one
//!    filesystem, so the move is instant and needs no extra disk.
//! 5. The backup is exported into a work folder, sealed with a passphrase
//!    that only ever exists in memory, then validated, dry-run and imported
//!    into the now-empty folders. Writes v2 left in its `-wal` file are
//!    read from a recovered copy of the database in the work folder
//!    ([`V2Snapshot`](crate::export::exporter::V2Snapshot)), so v2's own files
//!    are never changed.
//! 6. The work folder and the marker are removed.
//!
//! Any failure after step 4 rolls back: what the import created is deleted
//! and the v2 entries are renamed back. A killed run leaves the marker, and
//! the next run rolls back before it starts again. The server boots only
//! on an empty or v3 layout
//! ([`check_bootable`](droppedneedle_kernel::data_dirs::check_bootable)), so it
//! never migrates over a v2 database and never serves a half-imported one.
//!
//! The marker records one fact: whether anything outside the backup may be
//! deleted. While entries move between the folders and the backup
//! (`moving`), nothing may, because an entry still in place is the user's
//! v2 data. Once every entry is inside the backup (`upgrading`), whatever
//! else sits in the two folders was created by the upgrade. The rollback
//! deletes first, flips the marker back to `moving`, and only then renames
//! entries back, so a rollback that is itself interrupted can never delete
//! a v2 file it already restored.
//!
//! [`check`] runs every check of steps 1 and 2, then the export with its
//! validation and the import's check of its bundle, leaving the v2 files
//! as they are. Its scratch files, and those of step 2's callback read,
//! go into a folder of their own in `cache/`, which the move and the
//! rollback leave in place, and are removed again; a finished upgrade or
//! fresh start deletes the folder. [`start_fresh`] moves the v2 entries
//! into the backup as step 4 does and imports nothing, so v3 starts empty
//! and [`undo`] still goes back to v2.
//!
//! [`run_offline_import`] is the import both this upgrade and the tool's
//! `import` and `dry-run` commands run.

mod check;
mod offline_import;
mod run;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use thiserror::Error;

use crate::export::callbacks::CallbackCheck;
use crate::export::{ExportError, ExportRequest, export_v2_to_file};
use crate::import::apply::check_bundle_on_new_schema;
use crate::import::carry::bundle::BundleRejection;
use crate::import::{
    ExportFile, ImportReport, ValidationIssue, check_attachments, validate_export,
};
#[allow(unused_imports)]
use droppedneedle_kernel::data_dirs::detect;
use droppedneedle_kernel::data_dirs::{
    BACKUP_DIR_NAME, DataDirs, Layout, MARKER_FILE_NAME, UnknownLayout,
};
use droppedneedle_kernel::db::datalock::{DataLockError, lock_path, server_lock_path};
use droppedneedle_kernel::db::error::DbError;
use droppedneedle_kernel::runtime_config::Secret;
use droppedneedle_kernel::upgrade_progress::Code;

pub use check::{CHECK_SCRATCH_PREFIX, check};
pub use offline_import::{OfflineImport, OfflineImportError, run_offline_import};
pub use run::{delete_orphan_rows, remove_backup, run, start_fresh, undo};

/// Work folder in `cache/` for the export file and its bundle.
const WORK_DIR_NAME: &str = ".upgrade-work";
/// Folder in `cache/` for the scratch files written before anything
/// moves: the check's export, and the copy of a v2 database that left
/// writes in its `-wal` file. On the cache folder's own disk, so the room
/// the upgrade needs there covers them.
const CHECK_DIR_NAME: &str = ".upgrade-check";
const EXPORT_FILE_NAME: &str = "export.json";
const MARKER_FORMAT: &str = "droppedneedle-upgrade-marker";
/// The validator's code for a follow or approval of a deleted user.
const DANGLING_USER_REF: &str = "DANGLING_USER_REF";
const MIB: u64 = 1024 * 1024;
/// Free disk asked for on top of the estimate.
const DISK_HEADROOM_BYTES: u64 = 64 * MIB;
/// v2 cache folders whose files travel inside the export bundle.
const CARRIED_FILE_DIRS: &[&str] = &[
    "avatars",
    "covers/playlists",
    "held",
    "library-management/blobs/objects",
];

fn work_dir(dirs: &DataDirs) -> PathBuf {
    dirs.cache_dir.join(WORK_DIR_NAME)
}

fn check_dir(dirs: &DataDirs) -> PathBuf {
    dirs.cache_dir.join(CHECK_DIR_NAME)
}

/// The same layout inside the two backup folders.
fn backup_side(dirs: &DataDirs) -> DataDirs {
    let config_dir = dirs.config_backup();
    let cache_dir = dirs.cache_backup();
    DataDirs {
        db_path: cache_dir.join(dirs.db_path.file_name().unwrap_or_default()),
        config_dir,
        cache_dir,
        plugins_dir: dirs.plugins_dir.clone(),
    }
}

/// The two folders the upgrade works in, each with its backup and the
/// entries it never moves or deletes.
fn folders(dirs: &DataDirs) -> [Folder; 2] {
    let marker = OsString::from(MARKER_FILE_NAME);
    // A check can run beside the upgrade, so its folder stays put too.
    let mut cache_kept = vec![
        OsString::from(BACKUP_DIR_NAME),
        OsString::from(CHECK_DIR_NAME),
        tmp_name(&marker),
        marker,
    ];
    // The locks are held for the whole run and have to stay where the
    // server looks for them, so the upgrade never moves or deletes them.
    for lock in [lock_path(&dirs.db_path), server_lock_path(&dirs.db_path)] {
        if let Some(name) = lock.file_name() {
            cache_kept.push(name.to_owned());
        }
    }
    [
        Folder {
            dir: dirs.config_dir.clone(),
            backup: dirs.config_backup(),
            kept: vec![OsString::from(BACKUP_DIR_NAME)],
        },
        Folder {
            dir: dirs.cache_dir.clone(),
            backup: dirs.cache_backup(),
            kept: cache_kept,
        },
    ]
}

/// One data folder, its backup folder, and the entry names left alone.
struct Folder {
    dir: PathBuf,
    backup: PathBuf,
    kept: Vec<OsString>,
}

fn tmp_name(name: &OsStr) -> OsString {
    let mut tmp = name.to_owned();
    tmp.push(".tmp");
    tmp
}

fn tmp_path(path: &Path) -> PathBuf {
    path.with_file_name(tmp_name(path.file_name().unwrap_or_default()))
}

/// One upgrade run's inputs.
#[derive(Debug, Clone)]
pub struct UpgradeRequest {
    /// The folders to upgrade.
    pub dirs: DataDirs,
    /// Keep the v2 files in the backup folders once the import is done.
    pub keep_backup: bool,
    /// Best-effort v2 provenance, carried into the export when known.
    pub v2_commit: Option<String>,
    /// The deployment's base path, part of the callback addresses listed.
    pub base_path: String,
    /// The operator changed the callback addresses the run lists, so it
    /// goes on past them.
    pub callbacks_changed: bool,
    /// Test-only failure point. The tool never sets one.
    pub fault: Option<Fault>,
}

/// Test-only failure points, to prove the rollback and the recovery of a
/// killed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The import fails before it commits, so the run rolls back.
    ImportFails,
    /// The process dies after the config folder moved aside and before the
    /// cache folder did.
    DiesWhileMoving,
    /// The process dies right after the import.
    DiesAfterImport,
    /// The import fails before it commits, and the process dies during the
    /// rollback, after the config folder went back and before the cache
    /// folder did.
    DiesWhileRollingBack,
}

/// How many data folders the steps that move entries go through, one
/// after the other: the config folder, then the cache folder.
pub const DATA_FOLDERS: u64 = 2;

/// Progress, for the tool to print as the run moves along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step<'a> {
    /// An earlier run did not finish; its changes are being rolled back.
    Recovering,
    /// The run goes on past these callback changes, as the operator said.
    CallbacksAcknowledged(&'a CallbackCheck),
    /// The v2 entries are moving into the backup folders.
    MovingAside,
    /// The backup is being exported.
    Exporting,
    /// This many follows and approvals of deleted users were removed from
    /// the v2 database; the export runs again.
    OrphansRemoved(usize),
    /// The import is being rehearsed without writing records.
    DryRun,
    /// The import is running.
    Importing,
    /// The v2 files are being deleted, as `keep_backup: false` asked.
    RemovingBackup,
    /// This run failed; the v2 entries are going back.
    RollingBack,
    /// The v3 data is being deleted and the v2 entries are going back.
    Undoing,
    /// This many of the [`DATA_FOLDERS`] are done in the current step that
    /// moves entries: recovering, moving aside, rolling back or undoing.
    FolderDone(u64),
}

/// How an upgrade run ended.
#[derive(Debug)]
pub enum Upgraded {
    /// The folders held nothing to upgrade: an empty or v3 layout.
    NothingToDo(Layout),
    /// The v2 data is now v3 data.
    Done(Box<Summary>),
}

/// What a finished upgrade did.
#[derive(Debug)]
pub struct Summary {
    /// The import report, also saved as
    /// [`REPORT_FILE_NAME`](droppedneedle_kernel::data_dirs::REPORT_FILE_NAME).
    pub report: ImportReport,
    /// Follows and approvals of deleted users removed from the v2 database.
    pub orphans_removed: usize,
    /// False when the v2 files were deleted after the import.
    pub backup_kept: bool,
}

/// How a fresh start ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FreshStart {
    /// The folders held nothing to move aside: an empty or v3 layout.
    NothingToDo(Layout),
    /// The v2 files are in the backup folders and the data folders are
    /// empty.
    Done,
}

/// Every way the upgrade, its undo, or the backup removal can fail.
#[derive(Debug, Error)]
pub enum UpgradeError {
    /// A server or another tool run holds the data lock.
    #[error("{0}. Stop the server, then try again")]
    Locked(DataLockError),
    /// An upgrade or import is running right now.
    #[error("an upgrade or import is running on this data directory; wait for it to finish")]
    ToolRunning,
    /// The folders hold something that is neither v2 nor v3.
    #[error("cannot tell what this data directory holds: {0}. Nothing was changed")]
    UnknownLayout(UnknownLayout),
    /// The paths are valid for the server but not for an in-place upgrade.
    #[error(
        "{reason}, which the in-place upgrade does not handle. Use the export and import \
         commands instead"
    )]
    UnsupportedPaths {
        /// What is unusual about the paths.
        reason: &'static str,
    },
    /// The database's path is one the server never opens a database at:
    /// behind a link, or on a network or FUSE filesystem.
    #[error(transparent)]
    DatabasePlace(DbError),
    /// The v2 database file is a link. v3 never opens its database through
    /// one, and SQLite keeps the `-wal` file of a linked database beside
    /// the file it points at, where the upgrade would not read v2's newest
    /// writes.
    #[error(
        "{} is a link to {}, and v3 never opens its database through one. With v2 stopped, \
         move the file it points at, with its -wal file if there is one, into the cache folder \
         in place of the link",
        .path.display(),
        .target.display()
    )]
    LinkedDatabaseFile {
        /// The database path, a link.
        path: PathBuf,
        /// What the link points at.
        target: PathBuf,
    },
    /// Callback addresses change with the upgrade and the operator has not
    /// said they are done, or no admin could get back in if single sign-on
    /// failed. The run stopped before moving anything.
    #[error("{}", stop_message(.check, .acknowledged))]
    CallbacksToChange {
        /// What the check found.
        check: Box<CallbackCheck>,
        /// The run had `--callbacks-changed`.
        acknowledged: bool,
    },
    /// A backup folder is already there.
    #[error(
        "{} already exists. Move it away or delete it, then run the upgrade again",
        .0.display()
    )]
    BackupExists(PathBuf),
    /// The v2 database's `-wal` file cannot be read, so the writes it may
    /// hold cannot be carried.
    #[error("V2_WAL_UNREADABLE: cannot read {}: {reason}; check its permissions", .path.display())]
    WalUnreadable {
        /// The `-wal` file.
        path: PathBuf,
        /// OS reason.
        reason: String,
    },
    /// The export refused. The cause keeps its own code.
    #[error("{code}: {0}", code = .0.code())]
    Export(#[from] ExportError),
    /// Not enough free disk for the export bundle and the new database.
    #[error(
        "the upgrade needs about {needed_mib} MiB free in {} and only {free_mib} MiB is free",
        .dir.display()
    )]
    NotEnoughDisk {
        /// The cache folder.
        dir: PathBuf,
        /// Estimated need, in MiB.
        needed_mib: u64,
        /// Free space, in MiB.
        free_mib: u64,
    },
    /// A file or folder operation failed.
    #[error("cannot {action} {}: {reason}", .path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file or folder.
        path: PathBuf,
        /// OS reason.
        reason: String,
    },
    /// A v2 entry cannot go back because its place is taken.
    #[error("cannot put {} back: something else is in its place", .0.display())]
    Occupied(PathBuf),
    /// The system random source failed.
    #[error("cannot make a passphrase: the system random source failed")]
    RandomFailed,
    /// The export did not pass validation.
    #[error("the export did not pass validation: {}", issue_list(.0))]
    Invalid(Vec<ValidationIssue>),
    /// The import's check of the export's bundle refused it.
    #[error("the export's bundle did not pass the import's check: {0}")]
    BundleRefused(String),
    /// The export lacks values v3 needs: v2 is older than its last release.
    #[error("{}", too_old(.0))]
    V2TooOld(String),
    /// Removing orphan rows from the v2 database failed.
    #[error("cannot remove orphan rows from the v2 database: {0}")]
    OrphanRepair(String),
    /// The import could not start.
    #[error(transparent)]
    ImportSetup(#[from] OfflineImportError),
    /// The import or its dry run reported a failure.
    #[error("the {} failed: {}", import_kind(*.dry_run), .report.exit.message)]
    ImportFailed {
        /// True when the dry run failed, before any record was written.
        dry_run: bool,
        /// The failed run's report.
        report: Box<ImportReport>,
    },
    /// There is no complete v2 backup to go back to.
    #[error(
        "no complete v2 backup in {} and {}, so nothing was deleted or moved",
        .config.display(),
        .cache.display()
    )]
    NoBackup {
        /// Where the config backup was expected.
        config: PathBuf,
        /// Where the cache backup was expected.
        cache: PathBuf,
    },
    /// Undo was asked on folders that already hold v2 data.
    #[error("this data directory already holds v2 data; there is nothing to undo")]
    AlreadyV2,
    /// A backup path is a link or a file, which is never followed or deleted.
    #[error("{} is not a folder; it was left alone", .0.display())]
    NotAFolder(PathBuf),
    /// The backup is the only complete copy of the data.
    #[error(
        "this data directory is not on v3, so the v2 backup may be the only complete copy \
         of your data and was not removed. Finish the upgrade with `droppedneedle-tool \
         upgrade`, or go back to v2 with `droppedneedle-tool upgrade --undo --yes`"
    )]
    BackupStillNeeded,
    /// The run failed and putting the v2 entries back failed too.
    #[error(
        "{cause}. Putting the v2 files back also failed: {rollback}. Run `droppedneedle-tool \
         upgrade` again to retry"
    )]
    RollbackFailed {
        /// Why the run failed.
        cause: Box<UpgradeError>,
        /// Why the rollback failed.
        rollback: Box<UpgradeError>,
    },
    /// The upgrade finished but the backup is still there.
    #[error(
        "the upgrade is done, but the v2 backup could not be removed: {0}. Run \
         `droppedneedle-tool remove-v2-backup` to try again"
    )]
    BackupNotRemoved(Box<UpgradeError>),
    /// Injected crash for the tests. The tool never produces it.
    #[error("injected crash")]
    InjectedCrash,
}

fn failed(action: &'static str, path: &Path, error: impl std::fmt::Display) -> UpgradeError {
    UpgradeError::Io {
        action,
        path: path.to_owned(),
        reason: error.to_string(),
    }
}

/// How many issues or failed records a message lists before it says how
/// many more there are, so a message stays short.
pub const LISTED: usize = 10;

fn issue_list(issues: &[ValidationIssue]) -> String {
    let mut list = issues
        .iter()
        .take(LISTED)
        .map(|issue| format!("{} at {}: {}", issue.code, issue.path, issue.message))
        .collect::<Vec<_>>()
        .join("; ");
    if issues.len() > LISTED {
        list.push_str(&format!(", and {} more", issues.len() - LISTED));
    }
    list
}

fn import_kind(dry_run: bool) -> &'static str {
    if dry_run { "dry run" } else { "import" }
}

/// v2's last release, which an older v2 updates to before it upgrades.
const LAST_V2: &str = "v2.15.0";

/// What to do about a v2 older than [`LAST_V2`], ending with `then`.
fn too_old_fix(then: &str) -> String {
    format!(
        "Update v2 to its last release, {LAST_V2} (image tag \
         droppedneedle/droppedneedle:{LAST_V2}), start it and stop it once, then {then}"
    )
}

/// [`UpgradeError::V2TooOld`]'s message.
fn too_old(reason: &str) -> String {
    format!(
        "this v2 is too old to upgrade from: {reason}. {}",
        too_old_fix("run the upgrade again")
    )
}

/// [`UpgradeError::CallbacksToChange`]'s message.
fn stop_message(check: &CallbackCheck, acknowledged: &bool) -> String {
    check.stop_message("upgrade", *acknowledged)
}

/// The refusal of a layout [`detect`] cannot tell. A database file that is
/// a link reads as unreadable, since nothing reads a database through one,
/// and its refusal says how to put the file in its place.
fn unknown_layout(reason: UnknownLayout) -> UpgradeError {
    if let UnknownLayout::DatabaseUnreadable { path, .. } = &reason
        && let Ok(target) = std::fs::read_link(path)
    {
        return UpgradeError::LinkedDatabaseFile {
            path: path.clone(),
            target,
        };
    }
    UpgradeError::UnknownLayout(reason)
}

impl UpgradeError {
    /// The code the tool reports this failure under.
    #[must_use]
    pub fn code(&self) -> Code {
        match self {
            Self::Locked(_) => Code::Locked,
            Self::ToolRunning => Code::ToolRunning,
            Self::UnknownLayout(_) => Code::UnknownLayout,
            Self::UnsupportedPaths { .. } => Code::UnsupportedPaths,
            Self::DatabasePlace(DbError::SymlinkRefused { .. })
            | Self::LinkedDatabaseFile { .. } => Code::DatabaseBehindLink,
            Self::DatabasePlace(DbError::NonLocalFilesystem { .. }) => Code::NonLocalFilesystem,
            Self::DatabasePlace(_) => Code::FileError,
            Self::CallbacksToChange { check, .. } if check.unreachable_admins().is_some() => {
                Code::NoAdminCanSignIn
            }
            Self::CallbacksToChange { .. } => Code::CallbacksToChange,
            Self::BackupExists(_) => Code::BackupExists,
            Self::WalUnreadable { .. } => Code::V2WalUnreadable,
            Self::Export(error) => export_code(error),
            Self::NotEnoughDisk { .. } => Code::NotEnoughDisk,
            Self::Io { .. } => Code::FileError,
            Self::Occupied(_) => Code::Occupied,
            Self::RandomFailed => Code::RandomFailed,
            Self::Invalid(_) | Self::BundleRefused(_) => Code::ValidationFailed,
            Self::V2TooOld(_) => Code::V2TooOld,
            Self::OrphanRepair(_) => Code::OrphanRepairFailed,
            Self::ImportSetup(_) => Code::ImportSetupFailed,
            Self::ImportFailed { .. } => Code::ImportFailed,
            Self::NoBackup { .. } => Code::NoBackup,
            Self::AlreadyV2 => Code::AlreadyV2,
            Self::NotAFolder(_) => Code::NotAFolder,
            Self::BackupStillNeeded => Code::BackupStillNeeded,
            Self::RollbackFailed { .. } => Code::RollbackFailed,
            Self::BackupNotRemoved(_) => Code::BackupNotRemoved,
            Self::InjectedCrash => Code::Internal,
        }
    }
}

/// The code an export failure is reported under. Everything but
/// [`Code::ExportFailed`] is something about the v2 data the operator can
/// put right.
fn export_code(error: &ExportError) -> Code {
    match error {
        ExportError::V2KeyNotFound { .. } => Code::V2KeyNotFound,
        ExportError::V2KeyInvalid => Code::V2KeyInvalid,
        ExportError::V2KeyMismatch { .. } => Code::V2KeyMismatch,
        ExportError::V2WalUnreadable { .. } => Code::V2WalUnreadable,
        ExportError::V2ConfigUnreadable { .. } => Code::V2ConfigUnreadable,
        ExportError::V2ConfigInvalid => Code::V2ConfigInvalid,
        ExportError::InstanceIdMissing => Code::MissingInstanceId,
        ExportError::V2Database { .. } => Code::V2DatabaseError,
        ExportError::UnsupportedFormat
        | ExportError::UnsupportedFormatVersion
        | ExportError::MissingRequiredKey { .. }
        | ExportError::InvalidEnvelope { .. }
        | ExportError::Seal(_)
        | ExportError::ExportWrite { .. }
        | ExportError::Timestamp
        | ExportError::Bundle { .. } => Code::ExportFailed,
    }
}

/// An export that either passed the validator or was refused by it.
enum Checked {
    Valid(Exported),
    Refused(Vec<ValidationIssue>),
}

/// Export to `export_path` and validate the result.
fn export_checked(request: &ExportRequest, export_path: &Path) -> Result<Checked, UpgradeError> {
    let exported = export_validated(request, export_path)?;
    Ok(if exported.errors.is_empty() {
        Checked::Valid(exported)
    } else {
        Checked::Refused(exported.errors)
    })
}

/// An export file, parsed, and what validation found in it.
struct Exported {
    bytes: Vec<u8>,
    root: Value,
    errors: Vec<ValidationIssue>,
}

/// Export to `export_path`, then run the checks the `validate` command
/// runs: the validator, then the bundle against the hash the export names.
fn export_validated(request: &ExportRequest, export_path: &Path) -> Result<Exported, UpgradeError> {
    export_v2_to_file(request, export_path)?;
    let bytes = std::fs::read(export_path).map_err(|error| failed("read", export_path, error))?;
    let parsed = ExportFile::parse(&bytes).map_err(|error| failed("read", export_path, error))?;
    let mut report = validate_export(&parsed.root);
    if report.valid() {
        let folder = export_path.parent().unwrap_or(Path::new("."));
        report
            .errors
            .extend(check_attachments(&parsed.root, folder));
    }
    Ok(Exported {
        bytes,
        root: parsed.root,
        errors: report.errors,
    })
}

/// What the import's check of the bundle beside the export in `folder`
/// refuses, before any target exists; `None` when it passes.
fn bundle_refusal(root: &Value, folder: &Path) -> Option<UpgradeError> {
    match check_bundle_on_new_schema(root, folder) {
        Ok(()) => None,
        Err(BundleRejection::TooOld(reason)) => Some(UpgradeError::V2TooOld(reason)),
        Err(BundleRejection::Invalid(reason) | BundleRejection::Internal(reason)) => {
            Some(UpgradeError::BundleRefused(reason))
        }
    }
}

/// A random passphrase for one run. It seals the export in the work folder
/// and is never written anywhere.
fn fresh_passphrase() -> Result<Secret, UpgradeError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| UpgradeError::RandomFailed)?;
    Ok(Secret::new(STANDARD.encode(bytes)))
}
