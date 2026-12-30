//! Offline v3 target migration, key verification, write-lock probing, and
//! import runner shared by `upgrade`, `import`, and `dry-run`.

use std::path::{Path, PathBuf};

use rusqlite::TransactionBehavior;
use thiserror::Error;

use crate::import::{ExitCode, ImportReport, ImportRequest, run_import};
use droppedneedle_kernel::data_dirs::{BootRefusal, key_refusal, refuse_lost_key};
use droppedneedle_kernel::db::datalock::DataLock;
use droppedneedle_kernel::db::error::DbError;
use droppedneedle_kernel::db::{DbConfig, open_connection, open_runtime};
use droppedneedle_kernel::runtime_config::crypto::{CryptoError, KEY_FILE_NAME};
use droppedneedle_kernel::runtime_config::ingest::{LEGACY_CONFIG_FILE_NAME, mark_skip};
use droppedneedle_kernel::runtime_config::key_check::{Assessment, KeyCheck, assess, enforce};
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto, KeyOrigin, LegacyConfig, Secret};

/// One offline import or dry run.
pub struct OfflineImport {
    /// The export file's bytes.
    pub export_bytes: Vec<u8>,
    /// Passphrase that opens the export.
    pub passphrase: Secret,
    /// Target v3 database, created and migrated when missing.
    pub db_path: PathBuf,
    /// Target v3 config folder: the key file, and maybe a `config.json`
    /// from before settings moved into the database.
    pub config_dir: PathBuf,
    /// Target v3 cache folder, where avatars and held downloads land.
    pub cache_dir: PathBuf,
    /// Folder holding the export's bundle.
    pub attachments_dir: PathBuf,
    /// v2 `config.json` for the one-shot scan-schedule carry.
    pub v2_config: Option<PathBuf>,
    /// Decide and count everything, write no records.
    pub dry_run: bool,
    /// Test-only: fail the import before it commits.
    pub fault_before_commit: bool,
}

/// Why an offline import could not start. The messages are the ones the
/// `import` and `dry-run` commands print.
#[derive(Debug, Error)]
pub enum OfflineImportError {
    /// The target database cannot be opened.
    #[error("cannot open target database: {0}")]
    Open(DbError),
    /// Another writer holds the target database.
    #[error("target database is locked (stop the server before importing)")]
    DatabaseLocked,
    /// The write-lock probe could not be released.
    #[error("cannot probe target database: {0}")]
    Probe(rusqlite::Error),
    /// The v3 key could not be loaded or created.
    #[error(transparent)]
    Key(#[from] CryptoError),
    /// The target holds v3 data whose key file is missing, or is not the
    /// key the data was sealed with.
    #[error(transparent)]
    LostKey(BootRefusal),
    /// The target's settings could not be opened (a `config.json` from
    /// before settings moved into the database that does not read).
    #[error("cannot open the target's settings: {0}")]
    Settings(String),
}

/// Open and migrate the target, make sure nobody else writes to it, and
/// run the import pipeline. The caller holds the data lock for the whole
/// run; `_lock` is the proof.
///
/// The target is opened and migrated through the factory, then the import
/// runs on a connection of its own: its bundle is attached to it, and a
/// large section outlasts the writer lane's time budget. The connection is
/// closed before this returns, so the database is left cleanly closed.
pub async fn run_offline_import(
    _lock: &DataLock,
    job: OfflineImport,
) -> Result<ImportReport, OfflineImportError> {
    refuse_lost_key(&job.config_dir, &job.db_path).map_err(OfflineImportError::LostKey)?;
    let (crypto, legacy) = if job.dry_run {
        // Throwaway in-memory key: a dry run re-encrypts into settings it
        // discards, so no key file may be minted here. Without a key file
        // the real run would mint one, and so would leave config.json
        // unread.
        let key_absent = !job.config_dir.join(KEY_FILE_NAME).exists();
        // A real key beside a database is checked now, writing nothing, so
        // a key that does not belong shows before the real run.
        if !key_absent && job.db_path.is_file() {
            prepare_target(&job.db_path, &job.config_dir, None, false).await?;
        } else {
            migrate_target(&job.db_path).await?;
        }
        (
            Crypto::from_key_bytes(&[42u8; 32])?,
            LegacyConfig::at(&job.config_dir, key_absent),
        )
    } else {
        if !job.config_dir.join(KEY_FILE_NAME).exists() {
            mark_skip(&job.config_dir)
                .map_err(|error| OfflineImportError::Settings(error.to_string()))?;
        }
        let (crypto, origin) = Crypto::load_or_generate(&job.config_dir)?;
        let legacy = LegacyConfig::at(&job.config_dir, origin == KeyOrigin::Minted);
        prepare_target(&job.db_path, &job.config_dir, Some(&legacy), false).await?;
        (crypto, legacy)
    };
    let (dry_run, db_path, config_dir) = (job.dry_run, job.db_path.clone(), job.config_dir.clone());
    let outcome = import_into(job, crypto, legacy).await;
    // A finished import stores the key's check value; a refused one
    // leaves the settings as they were.
    if let Ok(report) = &outcome
        && !dry_run
        && matches!(report.exit.code, ExitCode::Ok | ExitCode::OkWithDrops)
    {
        prepare_target(&db_path, &config_dir, None, true).await?;
    }
    outcome
}

/// Create and migrate the target through the factory, and close it again.
async fn migrate_target(db_path: &Path) -> Result<(), OfflineImportError> {
    let runtime = open_runtime(&DbConfig::new(
        db_path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .map_err(OfflineImportError::Open)?;
    runtime.shutdown().await;
    Ok(())
}

/// Ready the target the way the server's start does, with no other pool
/// open on it: migrate it, copy in a `config.json` it never started on
/// (when `legacy` is given and the file exists), then check that the key
/// file belongs to the database. With `record`, a key that belongs has its
/// check value stored when none is yet.
async fn prepare_target(
    db_path: &Path,
    config_dir: &Path,
    legacy: Option<&LegacyConfig>,
    record: bool,
) -> Result<(), OfflineImportError> {
    let failed = |error: &dyn std::fmt::Display| OfflineImportError::Settings(error.to_string());
    let runtime = open_runtime(&DbConfig::new(
        db_path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .map_err(|error| failed(&error))?;
    let outcome = async {
        if let Some(legacy) = legacy
            && config_dir.join(LEGACY_CONFIG_FILE_NAME).exists()
        {
            let crypto = Crypto::load(config_dir)?;
            ConfigStore::open(
                runtime.db().clone(),
                crypto,
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
                legacy.clone(),
            )
            .await
            .map_err(|error| failed(&error))?;
        }
        let (db, dir) = (runtime.db().clone(), config_dir.to_path_buf());
        let belongs = tokio::task::spawn_blocking(move || {
            let crypto = Crypto::load(&dir)?;
            if record {
                enforce(&db, &crypto, &droppedneedle_kernel::clock::SystemClock)
                    .map(|outcome| outcome != KeyCheck::Mismatch)
                    .map_err(|error| failed(&error))
            } else {
                db.read_blocking("import.key_check", |conn| assess(conn, &crypto))
                    .map(|outcome| outcome != Assessment::Mismatch)
                    .map_err(|error| failed(&error))
            }
        })
        .await
        .map_err(|error| failed(&error))??;
        if belongs {
            Ok(())
        } else {
            Err(OfflineImportError::LostKey(key_refusal(
                config_dir, db_path, false,
            )))
        }
    }
    .await;
    runtime.shutdown().await;
    outcome
}

async fn import_into(
    job: OfflineImport,
    crypto: Crypto,
    legacy: LegacyConfig,
) -> Result<ImportReport, OfflineImportError> {
    probe_write_lock(&job.db_path)?;
    Ok(run_import(ImportRequest {
        export_bytes: job.export_bytes,
        passphrase: job.passphrase.expose().to_owned(),
        db_path: job.db_path,
        legacy,
        crypto,
        v2_config_path: job.v2_config,
        attachments_dir: Some(job.attachments_dir),
        cache_dir: Some(job.cache_dir),
        dry_run: job.dry_run,
        fault_before_commit: job.fault_before_commit,
        fault_after_commit: false,
        fault_after_sections: None,
    })
    .await)
}

/// Refuse a database another writer holds: one connection takes an
/// immediate lock and releases it, so a live server fails the import
/// before anything is decided.
fn probe_write_lock(db_path: &Path) -> Result<(), OfflineImportError> {
    let mut connection = open_connection(db_path).map_err(|error| match error {
        DbError::Busy { .. } => OfflineImportError::DatabaseLocked,
        other => OfflineImportError::Open(other),
    })?;
    let probe = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| OfflineImportError::DatabaseLocked)?;
    probe.rollback().map_err(OfflineImportError::Probe)
}
