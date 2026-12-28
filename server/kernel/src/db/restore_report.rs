//! Pre-restore verification report for backup files.
//!
//! Shared between the admin restore-report HTTP route and the offline
//! `droppedneedle-tool restore` preflight.

use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;
use thiserror::Error;
use utoipa::ToSchema;

use super::backup::{
    BackupManifest, BackupService, PACKED_SUFFIX, PLAIN_SUFFIX, backup_manual_cover_names,
    backup_undo_names, file_sha256, is_packed_name, manifest_path, open_immutable,
};
use super::manual_covers::{MANUAL_COVERS_DIR_NAME, ManualCoversDir};
use super::migrate::{SchemaError, Stamp};
use super::sql;
use super::undo_dir::{UNDO_DIR_NAME, UndoDir};

/// The restore report's check on the backup's undo copies. A restore
/// does not stop on it.
pub const UNDO_COPIES_CHECK: &str = "undo-copies";

/// The restore report's check on the backup's manual album covers. A restore
/// does not stop on it.
pub const MANUAL_COVERS_CHECK: &str = "manual-covers";

/// The restore report's check that the schema runner would open the
/// backup at all: not an older pre-release stamp, not tables with no stamp.
/// Unlike `schema-version`, `--allow-downgrade` never overrides it.
pub const SCHEMA_FLOOR_CHECK: &str = "schema-floor";

/// Backup file name did not match the plain `.db` / `.db.gz` convention.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Backup name must be a plain file name ending in .db or .db.gz")]
pub struct InvalidBackupName;

/// One pre-restore verification check.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RestoreCheck {
    /// Check name, e.g. `manifest-sha256`.
    pub name: String,
    /// Whether the check passed.
    pub passed: bool,
    /// Plain-language detail.
    pub detail: String,
}

/// Pre-restore verification report. Read-only: nothing here writes or moves
/// the live database (the actual restore stays an offline CLI).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RestoreReport {
    /// Backup file name the report covers.
    pub backup: String,
    /// True when every check passed.
    pub ok: bool,
    /// True when an offline restore of this backup should succeed.
    pub restorable: bool,
    /// Per-check results.
    pub checks: Vec<RestoreCheck>,
}

/// How far [`restore_report`] looks into a gzip backup.
#[derive(Clone, Copy)]
pub enum ReportDepth<'a> {
    /// Unpack it through the server's backup service into a temporary file
    /// in the backups folder, and run the database checks on that.
    Unpacked(&'a BackupService),
    /// Check only the stored file against its manifest and write nothing
    /// beside it: the offline restore's preflight, whose restore unpacks
    /// the backup and runs the database checks itself.
    StoredFile,
}

/// A gzip backup is looked at as `depth` says; a plain one always gets the
/// database checks.
pub fn restore_report(
    backup_dir: &Path,
    name: &str,
    depth: ReportDepth<'_>,
) -> Result<RestoreReport, InvalidBackupName> {
    let safe = safe_backup_name(name).ok_or(InvalidBackupName)?;
    let path = backup_dir.join(safe);
    let mut checks: Vec<RestoreCheck> = Vec::new();

    let present = path.is_file();
    checks.push(RestoreCheck {
        name: "file-present".to_owned(),
        passed: present,
        detail: if present {
            format!("{safe} is on disk")
        } else {
            format!("{safe} is not in the backups directory")
        },
    });
    if !present {
        return Ok(RestoreReport {
            backup: safe.to_owned(),
            ok: false,
            restorable: false,
            checks,
        });
    }

    let manifest = read_manifest(&path);
    checks.push(RestoreCheck {
        name: "manifest-present".to_owned(),
        passed: manifest.is_some(),
        detail: manifest.as_ref().map_or_else(
            || "No manifest sits beside this backup; identity checks are skipped".to_owned(),
            |found| {
                format!(
                    "Manifest records {} bytes at schema {}",
                    found.size_bytes, found.user_version
                )
            },
        ),
    });

    let mut identity_ok = true;
    if let Some(found) = &manifest {
        let size_bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        let size_ok = size_bytes == found.size_bytes;
        checks.push(RestoreCheck {
            name: "manifest-size".to_owned(),
            passed: size_ok,
            detail: if size_ok {
                format!("On-disk size matches the manifest ({size_bytes} bytes)")
            } else {
                format!(
                    "On-disk size {size_bytes} differs from the manifest {}",
                    found.size_bytes
                )
            },
        });
        let sha_ok = file_sha256(&path).is_ok_and(|(sha256, _)| sha256 == found.sha256);
        checks.push(RestoreCheck {
            name: "manifest-sha256".to_owned(),
            passed: sha_ok,
            detail: if sha_ok {
                "SHA-256 matches the manifest".to_owned()
            } else {
                "SHA-256 differs from the manifest; the file changed after the backup".to_owned()
            },
        });
        identity_ok = size_ok && sha_ok;
    }

    let packed = is_packed_name(&path);
    let unpacked = match (packed, depth) {
        (false, _) => None,
        (true, ReportDepth::Unpacked(service)) => Some(service.unpack_for_check(&path)),
        (true, ReportDepth::StoredFile) => {
            return Ok(RestoreReport {
                backup: safe.to_owned(),
                ok: checks.iter().all(|check| check.passed),
                restorable: identity_ok,
                checks,
            });
        }
    };
    let database: Option<&Path> = match &unpacked {
        None => Some(&path),
        Some(Ok(copy)) => Some(copy.path()),
        Some(Err(_)) => None,
    };

    let integrity = database.is_some_and(integrity_clean);
    checks.push(RestoreCheck {
        name: "integrity-check".to_owned(),
        passed: integrity,
        detail: if integrity {
            "integrity_check reads ok with no foreign-key violations".to_owned()
        } else if database.is_none() {
            "The backup does not unpack; the file is damaged or cut short".to_owned()
        } else {
            "The backup fails integrity_check or has foreign-key violations".to_owned()
        },
    });

    let stamp = database.and_then(|database| {
        open_immutable(database)
            .ok()
            .and_then(|connection| Stamp::read(&connection).ok())
    });
    let (version_ok, floor_ok) = match stamp {
        Some(stamp) => {
            let expected = crate::schema::latest_version();
            let found = stamp.version;
            let current = found <= expected;
            checks.push(RestoreCheck {
                name: "schema-version".to_owned(),
                passed: current,
                detail: if current {
                    format!("Backup schema {found} restores under binary schema {expected}")
                } else {
                    format!(
                        "Backup schema {found} is newer than binary schema {expected}; \
                         restore needs --allow-downgrade"
                    )
                },
            });
            let floor = match crate::schema::CHAIN.plan(stamp) {
                Ok(_) | Err(SchemaError::TooNew { .. }) => None,
                Err(refused) => Some(refused),
            };
            checks.push(RestoreCheck {
                name: SCHEMA_FLOOR_CHECK.to_owned(),
                passed: floor.is_none(),
                detail: match &floor {
                    None => format!("Backup schema {found} is one this binary can open"),
                    Some(refused) => refused.to_string(),
                },
            });
            (current, floor.is_none())
        }
        None => {
            for name in ["schema-version", SCHEMA_FLOOR_CHECK] {
                checks.push(RestoreCheck {
                    name: name.to_owned(),
                    passed: false,
                    detail: "The backup stamp could not be read".to_owned(),
                });
            }
            (false, false)
        }
    };
    drop(unpacked);

    checks.push(undo_copies_check(backup_dir, &path, manifest.as_ref()));
    checks.push(manual_covers_check(backup_dir, &path, manifest.as_ref()));

    let ok = checks.iter().all(|check| check.passed);
    Ok(RestoreReport {
        backup: safe.to_owned(),
        ok,
        restorable: present && integrity && version_ok && floor_ok,
        checks,
    })
}

fn undo_copies_check(
    backup_dir: &Path,
    path: &Path,
    manifest: Option<&BackupManifest>,
) -> RestoreCheck {
    let name = UNDO_COPIES_CHECK.to_owned();
    let named = match backup_undo_names(path) {
        Ok(named) => named,
        Err(_) => {
            return RestoreCheck {
                name,
                passed: false,
                detail: "The undo copies this backup names could not be read".to_owned(),
            };
        }
    };
    let pool = UndoDir::new(backup_dir.join(UNDO_DIR_NAME));
    let known_missing = manifest.map_or(&[][..], |found| found.undo_missing.as_slice());
    let missing = named
        .iter()
        .filter(|sha256| known_missing.contains(*sha256) || !pool.contains(sha256))
        .count();
    RestoreCheck {
        name,
        passed: missing == 0,
        detail: if missing == 0 {
            format!("All {} undo copies are beside the backup", named.len())
        } else {
            format!(
                "{missing} of {} undo copies are missing; undo skips the files that need them",
                named.len()
            )
        },
    }
}

fn manual_covers_check(
    backup_dir: &Path,
    path: &Path,
    manifest: Option<&BackupManifest>,
) -> RestoreCheck {
    let name = MANUAL_COVERS_CHECK.to_owned();
    let named = match backup_manual_cover_names(path) {
        Ok(named) => named,
        Err(_) => {
            return RestoreCheck {
                name,
                passed: false,
                detail: "The manual covers this backup names could not be read".to_owned(),
            };
        }
    };
    let pool = ManualCoversDir::new(backup_dir.join(MANUAL_COVERS_DIR_NAME));
    let known_missing = manifest.map_or(&[][..], |found| found.manual_cover_missing.as_slice());
    let missing = named
        .iter()
        .filter(|sha256| known_missing.contains(*sha256) || !pool.contains(sha256))
        .count();
    RestoreCheck {
        name,
        passed: missing == 0,
        detail: if missing == 0 {
            format!("All {} manual covers are beside the backup", named.len())
        } else {
            format!(
                "{missing} of {} manual covers are missing; affected albums fall back to automatic artwork",
                named.len()
            )
        },
    }
}

/// Accept only plain backup file names: no separators, no parent climbs,
/// no hidden files, ending in `.db` or `.db.gz`.
pub fn safe_backup_name(name: &str) -> Option<&str> {
    if name.is_empty()
        || !(name.ends_with(PLAIN_SUFFIX) || name.ends_with(PACKED_SUFFIX))
        || name.starts_with('.')
    {
        return None;
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return None;
    }
    let path = Path::new(name);
    if path.file_name().is_some_and(|base| base == name) {
        Some(name)
    } else {
        None
    }
}

fn read_manifest(backup: &Path) -> Option<BackupManifest> {
    let bytes = std::fs::read(manifest_path(backup)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn integrity_clean(path: &Path) -> bool {
    let connection: Connection = match open_immutable(path) {
        Ok(connection) => connection,
        Err(_) => return false,
    };
    let integrity: Result<String, _> =
        connection.query_row("PRAGMA integrity_check", [], |row| row.get(0));
    if integrity.as_deref() != Ok("ok") {
        return false;
    }
    let violations: Result<i64, _> =
        connection.query_row(sql::FOREIGN_KEY_VIOLATIONS.text(), [], |row| row.get(0));
    violations == Ok(0)
}
