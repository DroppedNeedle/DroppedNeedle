//! In-place upgrade execution, fresh start, rollback/undo, orphan repair,
//! and durable marker/filesystem state transitions.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::{
    Checked, DANGLING_USER_REF, EXPORT_FILE_NAME, Fault, FreshStart, MARKER_FORMAT, Step, Summary,
    UpgradeError, UpgradeRequest, Upgraded, backup_side, bundle_refusal,
    check::{close_check_dir, open_check_dir, refusals},
    check_dir, export_checked, failed, folders, fresh_passphrase,
    offline_import::{OfflineImport, run_offline_import},
    tmp_path, unknown_layout, work_dir,
};
use crate::export::ExportRequest;
use crate::export::callbacks::{CallbackCheck, check_callbacks};
use crate::export::exporter::V2Snapshot;
use crate::export::v2dir::V2Dirs;
use crate::import::{ExitCode, ImportReport};
use droppedneedle_kernel::data_dirs::{DataDirs, Layout, detect};
use droppedneedle_kernel::db::datalock::{DataLock, DataLockError};

/// Upgrade a v2 layout in place. An empty or v3 layout is left alone.
pub async fn run(
    request: &UpgradeRequest,
    progress: &mut dyn FnMut(Step<'_>),
) -> Result<Upgraded, UpgradeError> {
    let dirs = &request.dirs;
    // Look before locking: taking the lock creates files, and a layout
    // that is not upgraded, or a run that stops on its callbacks, has to
    // leave the folders exactly as it found them. An interrupted layout
    // is v2 again only after the rollback, so its check waits for that.
    let mut callbacks = None;
    match detect(dirs) {
        layout @ (Layout::Empty | Layout::V3) => return Ok(Upgraded::NothingToDo(layout)),
        Layout::Unknown(reason) => return Err(unknown_layout(reason)),
        Layout::V2 => {
            preflight(dirs, true)?;
            callbacks = Some(confirm_callbacks(request)?);
        }
        Layout::Interrupted => {}
    }
    let lock = lock_exclusive(dirs)?;
    if let Some(layout) = recover(dirs, progress)? {
        return Ok(Upgraded::NothingToDo(layout));
    }
    preflight(dirs, true)?;
    let callbacks = match callbacks {
        Some(check) => check,
        None => confirm_callbacks(request)?,
    };
    if !callbacks.is_empty() {
        progress(Step::CallbacksAcknowledged(&callbacks));
    }
    progress(Step::MovingAside);
    let converted = match move_aside(dirs, request.fault, progress) {
        Ok(()) => convert(request, &lock, &callbacks, progress).await,
        Err(error) => Err(error),
    };
    let (report, orphans_removed) = match converted {
        Ok(done) => done,
        // A killed process rolls nothing back; the next run does.
        Err(UpgradeError::InjectedCrash) => return Err(UpgradeError::InjectedCrash),
        Err(cause) => {
            progress(Step::RollingBack);
            return Err(match roll_back(dirs, request.fault, progress) {
                Ok(()) => cause,
                Err(UpgradeError::InjectedCrash) => UpgradeError::InjectedCrash,
                Err(rollback) => UpgradeError::RollbackFailed {
                    cause: Box::new(cause),
                    rollback: Box::new(rollback),
                },
            });
        }
    };
    if !request.keep_backup {
        progress(Step::RemovingBackup);
        // The marker's removal has to be on disk first. A marker that came
        // back after a power cut, beside a half-deleted backup, would make
        // the next run delete the v3 data.
        sync_dir(&dirs.cache_dir)
            .and_then(|()| delete_backups(dirs))
            .map_err(|error| UpgradeError::BackupNotRemoved(Box::new(error)))?;
    }
    Ok(Upgraded::Done(Box::new(Summary {
        report,
        orphans_removed,
        backup_kept: request.keep_backup,
    })))
}

/// Under the lock: roll back an interrupted run, then make sure the
/// folders hold v2 data to work on. `Some` is a layout with nothing to do.
fn recover(
    dirs: &DataDirs,
    progress: &mut dyn FnMut(Step<'_>),
) -> Result<Option<Layout>, UpgradeError> {
    // Look again under the lock: another run may have finished meanwhile.
    if detect(dirs) == Layout::Interrupted {
        progress(Step::Recovering);
        roll_back(dirs, None, progress)?;
    }
    match detect(dirs) {
        Layout::V2 => Ok(None),
        layout @ (Layout::Empty | Layout::V3) => Ok(Some(layout)),
        Layout::Unknown(reason) => Err(unknown_layout(reason)),
        Layout::Interrupted => Err(failed("clear", &dirs.marker(), "the marker is still there")),
    }
}

/// Start v3 empty: move the v2 entries into the backup folders the way the
/// upgrade does, after the same layout, backup, `-wal` and disk checks,
/// and import nothing. The next server start finds empty folders. An
/// interrupted upgrade is rolled back first, and [`undo`] goes back to v2
/// afterwards as it does after an upgrade. The backup is always kept.
pub fn start_fresh(
    dirs: &DataDirs,
    progress: &mut dyn FnMut(Step<'_>),
) -> Result<FreshStart, UpgradeError> {
    match detect(dirs) {
        layout @ (Layout::Empty | Layout::V3) => return Ok(FreshStart::NothingToDo(layout)),
        Layout::Unknown(reason) => return Err(unknown_layout(reason)),
        Layout::V2 => preflight(dirs, false)?,
        Layout::Interrupted => {}
    }
    let _lock = lock_exclusive(dirs)?;
    if let Some(layout) = recover(dirs, progress)? {
        return Ok(FreshStart::NothingToDo(layout));
    }
    preflight(dirs, false)?;
    progress(Step::MovingAside);
    let moved = move_aside(dirs, None, progress).and_then(|()| {
        clear_check_dir(dirs);
        remove_marker(dirs)
    });
    if let Err(cause) = moved {
        progress(Step::RollingBack);
        return Err(match roll_back(dirs, None, progress) {
            Ok(()) => cause,
            Err(rollback) => UpgradeError::RollbackFailed {
                cause: Box::new(cause),
                rollback: Box::new(rollback),
            },
        });
    }
    Ok(FreshStart::Done)
}

/// Go back to v2: delete the v3 data and put the v2 entries back from the
/// backup folders. Also finishes the rollback of an interrupted upgrade.
pub fn undo(dirs: &DataDirs, progress: &mut dyn FnMut(Step<'_>)) -> Result<(), UpgradeError> {
    // No lock file is created unless there is something to undo.
    match detect(dirs) {
        Layout::Interrupted => {}
        Layout::V2 => return Err(UpgradeError::AlreadyV2),
        _ => require_backup(dirs)?,
    }
    let _lock = lock_exclusive(dirs)?;
    match detect(dirs) {
        Layout::Interrupted => {
            progress(Step::Undoing);
            roll_back(dirs, None, progress)
        }
        Layout::Empty | Layout::V3 => {
            require_backup(dirs)?;
            progress(Step::Undoing);
            write_marker(dirs, Phase::Upgrading)?;
            roll_back(dirs, None, progress)
        }
        Layout::V2 => Err(UpgradeError::AlreadyV2),
        Layout::Unknown(reason) => Err(UpgradeError::UnknownLayout(reason)),
    }
}

/// Delete the v2 backup folders of a finished upgrade. Returns the folders
/// removed, none when there was no backup.
pub fn remove_backup(dirs: &DataDirs) -> Result<Vec<PathBuf>, UpgradeError> {
    let backups = [dirs.config_backup(), dirs.cache_backup()];
    if !backups
        .iter()
        .any(|backup| std::fs::symlink_metadata(backup).is_ok())
    {
        return Ok(Vec::new());
    }
    // Shared, so this works beside a running server and still waits out an
    // upgrade, which holds the lock exclusively.
    let _lock = DataLock::shared(&dirs.db_path).map_err(|error| match error {
        DataLockError::Held { .. } => UpgradeError::ToolRunning,
        DataLockError::Io { path, reason } => failed("lock", &path, reason),
    })?;
    if detect(dirs) != Layout::V3 {
        return Err(UpgradeError::BackupStillNeeded);
    }
    delete_backups(dirs)
}

/// Drop follows and approvals whose user is gone from a v2 database, and
/// return how many rows went. v2 cannot hold such rows while its foreign
/// keys are on, and the import refuses an export that names an unknown
/// user.
pub fn delete_orphan_rows(db_path: &Path) -> rusqlite::Result<usize> {
    let mut db = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // v2 opens these tables with foreign keys on, so do the same here.
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction()?;
    let mut removed = 0;
    for orphans in [
        crate::tooling::sql::ORPHAN_FOLLOWS,
        crate::tooling::sql::ORPHAN_APPROVALS,
    ] {
        removed += tx.execute(orphans.text(), [])?;
    }
    tx.commit()?;
    // If the copied v2 database was in WAL mode, checkpoint our deletes into
    // the main file and truncate the log before re-opening immutable.
    let checkpoint = db.query_row(
        crate::export::sql::WAL_CHECKPOINT.text(),
        [],
        crate::export::sql::Checkpoint::read,
    )?;
    if checkpoint.busy != 0 || checkpoint.checkpointed != checkpoint.log {
        return Err(rusqlite::Error::ToSqlConversionFailure(
            format!(
                "v2 scratch wal checkpoint incomplete ({} of {} frames moved)",
                checkpoint.checkpointed, checkpoint.log
            )
            .into(),
        ));
    }
    db.close().map_err(|(_, error)| error)?;
    Ok(removed)
}

/// List the callback addresses that change, and stop unless the operator
/// has changed them. An admin nobody could get back in stops the run
/// either way.
fn confirm_callbacks(request: &UpgradeRequest) -> Result<CallbackCheck, UpgradeError> {
    let dirs = &request.dirs;
    let scratch = open_check_dir(dirs)?;
    let check = check_callbacks(
        &dirs.config_dir,
        &dirs.db_path,
        &request.base_path,
        scratch.path(),
    );
    close_check_dir(dirs, scratch);
    let check = check?;
    if check.stops(request.callbacks_changed) {
        return Err(UpgradeError::CallbacksToChange {
            check: Box::new(check),
            acknowledged: request.callbacks_changed,
        });
    }
    Ok(check)
}

fn lock_exclusive(dirs: &DataDirs) -> Result<DataLock, UpgradeError> {
    DataLock::exclusive(&dirs.db_path).map_err(|error| match error {
        held @ DataLockError::Held { .. } => UpgradeError::Locked(held),
        DataLockError::Io { path, reason } => failed("lock", &path, reason),
    })
}

/// Refuse, before anything moves, what the run could not finish: the
/// first of [`refusals`].
fn preflight(dirs: &DataDirs, export_inputs: bool) -> Result<(), UpgradeError> {
    refusals(dirs, export_inputs)
        .into_iter()
        .next()
        .map_or(Ok(()), Err)
}

/// Rename every v2 entry into its folder's backup.
fn move_aside(
    dirs: &DataDirs,
    fault: Option<Fault>,
    progress: &mut dyn FnMut(Step<'_>),
) -> Result<(), UpgradeError> {
    write_marker(dirs, Phase::Moving)?;
    let mut done = 0;
    for (index, folder) in folders(dirs).iter().enumerate() {
        if index > 0 && fault == Some(Fault::DiesWhileMoving) {
            return Err(UpgradeError::InjectedCrash);
        }
        std::fs::create_dir_all(&folder.dir)
            .map_err(|error| failed("create", &folder.dir, error))?;
        std::fs::create_dir(&folder.backup)
            .map_err(|error| failed("create", &folder.backup, error))?;
        for name in entry_names(&folder.dir, &folder.kept)? {
            let from = folder.dir.join(&name);
            std::fs::rename(&from, folder.backup.join(&name))
                .map_err(|error| failed("move", &from, error))?;
        }
        // Everything else in the folder is deleted on rollback from here
        // on, so nothing of v2's may be left in it.
        if let Some(stray) = entry_names(&folder.dir, &folder.kept)?.first() {
            return Err(failed(
                "move",
                &folder.dir.join(stray),
                "it appeared while the folder was being moved",
            ));
        }
        sync_dir(&folder.backup)?;
        sync_dir(&folder.dir)?;
        done += 1;
        progress(Step::FolderDone(done));
    }
    write_marker(dirs, Phase::Upgrading)
}

/// Export the backup, check it, and import it into the emptied folders.
/// Returns the import report and how many orphan rows were removed.
async fn convert(
    request: &UpgradeRequest,
    lock: &DataLock,
    callbacks: &CallbackCheck,
    progress: &mut dyn FnMut(Step<'_>),
) -> Result<(ImportReport, usize), UpgradeError> {
    let dirs = &request.dirs;
    let backup = backup_side(dirs);
    let work = work_dir(dirs);
    create_private_dir(&work)?;
    progress(Step::Exporting);
    // Read directly from the backup when clean; orphan repair copies into
    // `work` before mutating so the preserved v2 backup is never modified.
    let mut v2_db = V2Snapshot::take(&backup.db_path, &work)?;
    let passphrase = fresh_passphrase()?;
    let export_path = work.join(EXPORT_FILE_NAME);
    let mut export = ExportRequest {
        v2: V2Dirs {
            config_dir: backup.config_dir.clone(),
            cache_dir: backup.cache_dir.clone(),
            plugins_dir: dirs.plugins_dir.clone(),
        },
        db_path: Some(v2_db.path().to_owned()),
        passphrase: passphrase.clone(),
        exported_at: None,
        v2_commit: request.v2_commit.clone(),
    };

    let mut orphans_removed = 0;
    let exported = match export_checked(&export, &export_path)? {
        Checked::Valid(exported) => exported,
        Checked::Refused(issues) if issues.iter().all(|issue| issue.code == DANGLING_USER_REF) => {
            let writable = v2_db.ensure_writable_copy(&work)?;
            orphans_removed = delete_orphan_rows(writable)
                .map_err(|error| UpgradeError::OrphanRepair(error.to_string()))?;
            if orphans_removed == 0 {
                return Err(UpgradeError::Invalid(issues));
            }
            export.db_path = Some(writable.to_owned());
            progress(Step::OrphansRemoved(orphans_removed));
            match export_checked(&export, &export_path)? {
                Checked::Valid(exported) => exported,
                Checked::Refused(issues) => return Err(UpgradeError::Invalid(issues)),
            }
        }
        Checked::Refused(issues) => return Err(UpgradeError::Invalid(issues)),
    };
    // The dry run would refuse the same bundle; this says why in the words
    // the check uses, a v2 too old to upgrade from included.
    if let Some(refused) = bundle_refusal(&exported.root, &work) {
        return Err(refused);
    }
    let export_bytes = exported.bytes;

    let job = |dry_run: bool| OfflineImport {
        export_bytes: export_bytes.clone(),
        passphrase: passphrase.clone(),
        db_path: dirs.db_path.clone(),
        config_dir: dirs.config_dir.clone(),
        cache_dir: dirs.cache_dir.clone(),
        attachments_dir: work.clone(),
        v2_config: Some(backup.legacy_config_file()),
        dry_run,
        fault_before_commit: !dry_run
            && matches!(
                request.fault,
                Some(Fault::ImportFails | Fault::DiesWhileRollingBack)
            ),
    };
    progress(Step::DryRun);
    require_success(run_offline_import(lock, job(true)).await?)?;
    progress(Step::Importing);
    let mut report = require_success(run_offline_import(lock, job(false)).await?)?;
    report.acknowledged = callbacks.acknowledged();
    if request.fault == Some(Fault::DiesAfterImport) {
        return Err(UpgradeError::InjectedCrash);
    }

    write_durably(&dirs.report_file(), report.to_json().as_bytes())?;
    drop(v2_db);
    remove_entry(&work)?;
    clear_check_dir(dirs);
    remove_marker(dirs)?;
    Ok((report, orphans_removed))
}

/// Delete the check's folder and all in it once the v2 files are in the
/// backup, so nothing of v2's stays in v3's cache folder. The move leaves
/// the folder in place. A check still writing there can keep it from
/// going, which must not undo a finished run: that is logged, and the
/// check removes its own files when it ends.
fn clear_check_dir(dirs: &DataDirs) {
    let dir = check_dir(dirs);
    if let Err(error) = remove_entry(&dir) {
        tracing::warn!(%error, dir = %dir.display(), "cannot remove the upgrade check's folder");
    }
}

fn require_success(report: ImportReport) -> Result<ImportReport, UpgradeError> {
    match report.exit.code {
        ExitCode::Ok | ExitCode::OkWithDrops => Ok(report),
        _ => Err(UpgradeError::ImportFailed {
            dry_run: report.dry_run,
            report: Box::new(report),
        }),
    }
}

/// Undo whatever the marker says is under way, then remove the marker.
/// Without a marker there is nothing that is safe to assume, so nothing is
/// touched.
fn roll_back(
    dirs: &DataDirs,
    fault: Option<Fault>,
    progress: &mut dyn FnMut(Step<'_>),
) -> Result<(), UpgradeError> {
    let Some(phase) = read_marker(dirs) else {
        return Ok(());
    };
    let mut done = 0;
    let folders = folders(dirs);
    if phase == Phase::Upgrading {
        // What is about to be deleted may be the only other copy.
        require_backup(dirs)?;
        for folder in &folders {
            for name in entry_names(&folder.dir, &folder.kept)? {
                remove_entry(&folder.dir.join(name))?;
            }
            sync_dir(&folder.dir)?;
        }
        // From here on entries go back into place, and nothing in place
        // may be deleted again.
        write_marker(dirs, Phase::Moving)?;
    }
    for (index, folder) in folders.iter().enumerate() {
        if index > 0 && fault == Some(Fault::DiesWhileRollingBack) {
            return Err(UpgradeError::InjectedCrash);
        }
        for name in entry_names(&folder.backup, &[])? {
            let home = folder.dir.join(&name);
            if std::fs::symlink_metadata(&home).is_ok() {
                return Err(UpgradeError::Occupied(home));
            }
            let from = folder.backup.join(&name);
            std::fs::rename(&from, &home).map_err(|error| failed("move", &from, error))?;
        }
        match std::fs::remove_dir(&folder.backup) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed("remove", &folder.backup, error)),
        }
        if folder.dir.is_dir() {
            sync_dir(&folder.dir)?;
        }
        done += 1;
        progress(Step::FolderDone(done));
    }
    remove_marker(dirs)
}

/// Both backup folders are there and together hold a v2 instance.
fn require_backup(dirs: &DataDirs) -> Result<(), UpgradeError> {
    let config = dirs.config_backup();
    let cache = dirs.cache_backup();
    let both = [&config, &cache]
        .into_iter()
        .all(|backup| std::fs::symlink_metadata(backup).is_ok_and(|meta| meta.is_dir()));
    if both && detect(&backup_side(dirs)) == Layout::V2 {
        Ok(())
    } else {
        Err(UpgradeError::NoBackup { config, cache })
    }
}

fn delete_backups(dirs: &DataDirs) -> Result<Vec<PathBuf>, UpgradeError> {
    let mut removed = Vec::new();
    for backup in [dirs.config_backup(), dirs.cache_backup()] {
        match std::fs::symlink_metadata(&backup) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed("read", &backup, error)),
            Ok(meta) if meta.is_dir() => {
                std::fs::remove_dir_all(&backup)
                    .map_err(|error| failed("delete", &backup, error))?;
                removed.push(backup);
            }
            Ok(_) => return Err(UpgradeError::NotAFolder(backup)),
        }
    }
    Ok(removed)
}

/// Names in `dir` other than `kept`, sorted. A missing folder is empty.
fn entry_names(dir: &Path, kept: &[OsString]) -> Result<Vec<OsString>, UpgradeError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(failed("list", dir, error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let name = entry
            .map_err(|error| failed("list", dir, error))?
            .file_name();
        if !kept.contains(&name) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Delete one entry without following links: a link is removed, never what
/// it points at.
fn remove_entry(path: &Path) -> Result<(), UpgradeError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed("read", path, error)),
    };
    let removed = if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    removed.map_err(|error| failed("delete", path, error))
}

/// What the rollback may do, as the marker records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Entries are moving between the folders and the backup. Nothing
    /// outside the backup may be deleted.
    Moving,
    /// Every v2 entry is inside the backup. Anything else in the folders
    /// was created after the move and may be deleted.
    Upgrading,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Moving => "moving",
            Self::Upgrading => "upgrading",
        }
    }
}

fn write_marker(dirs: &DataDirs, phase: Phase) -> Result<(), UpgradeError> {
    let body = serde_json::json!({
        "format": MARKER_FORMAT,
        "phase": phase.name(),
        "note": "An upgrade from v2 is under way or stopped halfway. Run \
                 `droppedneedle-tool upgrade` to finish it. Do not delete the v2-backup folders.",
    });
    write_durably(&dirs.marker(), body.to_string().as_bytes())
}

/// The marker's phase, `None` without a marker. A marker that cannot be
/// read counts as `Moving`, the phase that deletes nothing.
fn read_marker(dirs: &DataDirs) -> Option<Phase> {
    let text = match std::fs::read_to_string(dirs.marker()) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(Phase::Moving),
    };
    let upgrading = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|marker| {
            marker
                .get("phase")
                .and_then(serde_json::Value::as_str)
                .map(|phase| phase == Phase::Upgrading.name())
        })
        .unwrap_or(false);
    Some(if upgrading {
        Phase::Upgrading
    } else {
        Phase::Moving
    })
}

fn remove_marker(dirs: &DataDirs) -> Result<(), UpgradeError> {
    let marker = dirs.marker();
    for path in [tmp_path(&marker), marker] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed("remove", &path, error)),
        }
    }
    // The marker is gone, so the work is done. A flush that fails now must
    // not turn a finished run into a failed one.
    let _ = sync_dir(&dirs.cache_dir);
    Ok(())
}

/// Write an owner-only file through a temporary name and a rename, and
/// flush the file and its folder to disk. A failed write leaves no
/// temporary file behind.
fn write_durably(path: &Path, bytes: &[u8]) -> Result<(), UpgradeError> {
    let tmp = tmp_path(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let written = options
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(error) = written {
        // The write error is the one to report, whatever the cleanup does.
        let _ = std::fs::remove_file(&tmp);
        return Err(failed("write", path, error));
    }
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}

/// Flush a folder's entries (renames, new files, deletions) to disk.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<(), UpgradeError> {
    std::fs::File::open(dir)
        .and_then(|handle| handle.sync_all())
        .map_err(|error| failed("sync", dir, error))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<(), UpgradeError> {
    Ok(())
}

/// The work folder holds password hashes and listening history.
fn create_private_dir(dir: &Path) -> Result<(), UpgradeError> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|error| failed("create", dir, error))
}
