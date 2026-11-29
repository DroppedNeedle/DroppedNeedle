//! Offline database restore: the CLI half of server backups.
//!
//! The mechanism is [`BackupService::restore`](droppedneedle_kernel::db::BackupService):
//! verify the backup (integrity plus schema stamp), copy it into an empty
//! directory under the server's database file name (unpacking a `.db.gz`
//! backup there first), verify the copy, and put the undo copies it names
//! back beside it in `undo`, from the `undo` folder beside the backup. This
//! module adds the operator face: a read-only preflight over the backup
//! restore report (manifest identity when a sidecar exists; for a `.db.gz`
//! backup only that, so nothing is written beside it and a read-only
//! backups folder still restores), fail-closed refusals with plain
//! messages, and a small JSON summary on success.
//!
//! There is no HTTP route for restore by decision: the server must be
//! stopped, and the target directory must be empty, so a restore can never
//! land on a live database.

use std::path::Path;

use serde::Serialize;
use thiserror::Error;

use droppedneedle_kernel::db::BackupService;
use droppedneedle_kernel::db::backup::Placement;
use droppedneedle_kernel::db::datalock::DataLockError;
use droppedneedle_kernel::db::restore_report::{ReportDepth, UNDO_COPIES_CHECK, restore_report};

/// Restore failures. Messages name the fix, never file contents.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RestoreError {
    /// The backup file is not where the operator pointed.
    #[error("backup file {0} is not readable")]
    BackupUnreadable(String),
    /// The preflight failed: integrity, version, or identity checks.
    #[error("restore refused: {0}")]
    Refused(String),
    /// The target directory is not empty.
    #[error("restore target {0} is not empty; restore into an empty directory")]
    TargetNotEmpty(String),
    /// The backup schema is newer than this binary.
    #[error(
        "backup schema {found} is newer than binary schema {expected}; pass --allow-downgrade to restore it anyway"
    )]
    BackupTooNew {
        /// Stamp read from the backup.
        found: i64,
        /// Stamp of this binary.
        expected: i64,
    },
    /// The copy or its verification failed.
    #[error("restore failed: {0}")]
    Failed(String),
}

/// What one offline restore produced. Printed as JSON by the CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestoreSummary {
    /// Backup file restored.
    pub backup: String,
    /// Restored database path.
    pub restored: String,
    /// Bytes copied.
    pub bytes: u64,
    /// Schema stamp of the restored file.
    pub user_version: i64,
    /// Undo copies put back.
    pub undo_copies: u64,
    /// Undo copies the database names that the backup did not hold. Undo
    /// skips the files that need them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub undo_missing: Vec<String>,
    /// Preflight check names that passed.
    pub checks_passed: Vec<String>,
    /// How the database was put in place, when the target folder's
    /// filesystem has no hard links.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Restore `backup_db` into `target_dir` as `db_name`, the file name the
/// server opens (`LIBRARY_DB_PATH`).
///
/// Runs the read-only preflight first (manifest identity, integrity,
/// schema stamp), then the verified copy, which holds the target's
/// exclusive data lock for its run: a server on that folder refuses to
/// start, and a running one makes the restore refuse. Refuses occupied
/// targets, a backup the server would refuse to open (`allow_downgrade`
/// does not change that) and, unless `allow_downgrade`, backups newer than
/// this binary.
pub fn restore_backup(
    backup_db: &Path,
    target_dir: &Path,
    db_name: &str,
    allow_downgrade: bool,
) -> Result<RestoreSummary, RestoreError> {
    if !backup_db.is_file() {
        return Err(RestoreError::BackupUnreadable(
            backup_db.display().to_string(),
        ));
    }
    let mut checks_passed = preflight(backup_db, allow_downgrade)?;
    let parent = backup_db
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let service = BackupService::new(
        backup_db,
        parent,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        false,
    );
    let restored = service
        .restore(backup_db, target_dir, db_name, allow_downgrade)
        .map_err(|error| map_db_error(&error, target_dir))?;
    let note = match restored.placement {
        Placement::HardLink => None,
        Placement::RenameNoReplace => Some(
            "the target folder's filesystem has no hard links; the database was renamed into \
             place by a call that cannot replace a file"
                .to_owned(),
        ),
        Placement::RenameAfterCheck => Some(
            "the target folder's filesystem has no hard links or no-replace rename; the \
             database was renamed into place after checking, under the restore lock, that \
             its name was free"
                .to_owned(),
        ),
    };
    checks_passed.push("restore-copy-verified".to_owned());
    Ok(RestoreSummary {
        backup: backup_db.display().to_string(),
        restored: restored.path.display().to_string(),
        bytes: restored.bytes,
        user_version: restored.user_version,
        undo_copies: restored.undo_blobs,
        undo_missing: restored.undo_missing,
        checks_passed,
        note,
    })
}

/// Read-only preflight over the backup restore report. Returns the names
/// of the checks that passed. A file whose name the preflight cannot take
/// (outside the backups-dir convention) skips it only when no manifest
/// sits beside it; with a manifest present the restore refuses, so a
/// recorded checksum is never left unchecked. The restore itself still
/// verifies integrity and the schema stamp.
fn preflight(backup_db: &Path, allow_downgrade: bool) -> Result<Vec<String>, RestoreError> {
    let name = backup_db
        .file_name()
        .and_then(|base| base.to_str())
        .unwrap_or_default();
    let parent = backup_db
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let report = match restore_report(parent, name, ReportDepth::StoredFile) {
        Ok(report) => report,
        Err(_) => {
            let mut sidecar = backup_db.as_os_str().to_owned();
            sidecar.push(droppedneedle_kernel::db::backup::MANIFEST_SUFFIX);
            if Path::new(&sidecar).exists() {
                return Err(RestoreError::Refused(
                    "backup name must be a plain file name ending in .db or .db.gz; rename \
                     the backup and its manifest so the manifest can be checked"
                        .to_owned(),
                ));
            }
            return Ok(vec!["manifest-present-skipped".to_owned()]);
        }
    };
    let mut failed: Vec<String> = Vec::new();
    let mut passed: Vec<String> = Vec::new();
    for check in &report.checks {
        if check.passed {
            passed.push(check.name.clone());
        } else if check.name == "schema-version" && allow_downgrade {
            passed.push(format!("{}-overridden", check.name));
        } else if check.name == UNDO_COPIES_CHECK {
            // Informational: the restore goes ahead and lists what is
            // missing.
            passed.push(format!("{}-incomplete", check.name));
        } else if check.name == "manifest-present" {
            // A hand-placed backup restores without a sidecar; the
            // integrity check below still guards the copy.
            passed.push(format!("{}-skipped", check.name));
        } else {
            failed.push(format!("{}: {}", check.name, check.detail));
        }
    }
    if !report.restorable && failed.is_empty() && !allow_downgrade {
        failed.push("backup is not restorable under this binary".to_owned());
    }
    if failed.is_empty() {
        Ok(passed)
    } else {
        Err(RestoreError::Refused(failed.join("; ")))
    }
}

/// Map the storage-layer restore failure onto operator wording.
fn map_db_error(error: &droppedneedle_kernel::db::DbError, target_dir: &Path) -> RestoreError {
    match error {
        droppedneedle_kernel::db::DbError::RestoreTargetNotEmpty { .. } => {
            RestoreError::TargetNotEmpty(target_dir.display().to_string())
        }
        droppedneedle_kernel::db::DbError::BackupTooNew { found, expected } => {
            RestoreError::BackupTooNew {
                found: *found,
                expected: *expected,
            }
        }
        droppedneedle_kernel::db::DbError::DataLock(DataLockError::Held { .. }) => {
            RestoreError::Refused(format!("{error}; stop the server first"))
        }
        droppedneedle_kernel::db::DbError::Unreadable { .. }
        | droppedneedle_kernel::db::DbError::BackupRefused(_)
        | droppedneedle_kernel::db::DbError::BackupWalPresent { .. }
        | droppedneedle_kernel::db::DbError::NonLocalFilesystem { .. } => {
            RestoreError::Refused(error.to_string())
        }
        other => RestoreError::Failed(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A backup that is not there, or whose manifest was never checked, is
    /// refused.
    #[test]
    fn restore_refuses_an_unusable_backup() {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new("restore-refuses").unwrap();

        let missing = dir.join("missing.db");
        let error =
            restore_backup(&missing, &dir.join("target-missing"), "library.db", false).unwrap_err();
        assert!(
            matches!(error, RestoreError::BackupUnreadable(_)),
            "case: missing backup: {error:?}"
        );

        let backup = dir.join("backup.sqlite");
        std::fs::write(&backup, b"not checked").unwrap();
        std::fs::write(dir.join("backup.sqlite.manifest.json"), b"{}").unwrap();
        let error = restore_backup(&backup, &dir.join("target"), "library.db", false).unwrap_err();
        assert!(
            matches!(error, RestoreError::Refused(_)),
            "case: unchecked manifest: {error:?}"
        );
    }
}
