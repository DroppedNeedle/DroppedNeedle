//! What tests need from acquisition and production never uses: the
//! statement registry, a scratch database and settings store, a user row
//! for foreign keys, and the imports and queue routers with no layers.
//!
//! Compiled for this crate's tests and for the `test-support` feature only.

pub(crate) mod sql;

use std::sync::Arc;

use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::db::statement::StatementFile;
use droppedneedle_kernel::runtime_config::ConfigStore;

use crate::db::AcquireDb;
use crate::downloads::http::{DownloadsRoutes, routes};
use crate::downloads::upgrades::Upgrades;
use crate::downloads::worker::DownloadWorker;
use crate::imports::handlers::ImportsDeps;

/// Every `sql.rs` of this crate, one line each, for the schema test.
pub fn statement_files() -> Vec<StatementFile> {
    vec![
        crate::downloads::sql::registered(),
        crate::drop_import::sql::registered(),
        crate::flows::sql::registered(),
        crate::follows::sql::registered(),
        crate::held::sql::registered(),
        crate::imports::sql::registered(),
        crate::landing::sql::registered(),
        crate::requests::sql::registered(),
        crate::search_jobs::sql::registered(),
        crate::spotify_sync::sql::registered(),
        crate::test_support::sql::registered(),
    ]
}

/// `source` with another read budget for its leftover sweep, so a test can
/// reach the budget with small files.
pub fn with_leftover_read_budget(
    mut source: crate::sources::SlskdSource,
    bytes: u64,
) -> crate::sources::SlskdSource {
    source.leftover_read_budget = bytes;
    source
}

/// A settings store for tests over `settings.db` in `dir`, with a fixed
/// test key. Opening the same `dir` again reopens the same rows.
pub fn scratch_settings(dir: &std::path::Path) -> Result<ConfigStore, String> {
    let crypto = droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[7u8; 32])
        .map_err(|error| error.to_string())?;
    ConfigStore::scratch(dir, crypto)
}

/// The Deemix wiring over `settings` and `clock` for clients built
/// outside the app, with no app folders.
pub fn deemix_wiring(
    settings: &ConfigStore,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
) -> Result<crate::wiring::DeemixWiring, String> {
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new()
        .map_err(|error| error.to_string())?;
    Ok(crate::wiring::DeemixWiring::over(
        settings,
        http.no_redirect().clone(),
        clock,
        crate::wiring::AppFolders {
            staging_root: std::path::PathBuf::new(),
            slskd_downloads: std::path::PathBuf::new(),
            plugins_dir: std::path::PathBuf::new(),
            app: Vec::new(),
        },
        Arc::new(tokio::sync::watch::Sender::new(0)),
    ))
}

impl crate::requests::quota::QuotaLedger {
    /// A ledger over a download policy nobody saved, whose defaults set no
    /// limits. Its settings live in a folder beside the database file.
    pub fn unlimited(db: AcquireDb) -> Result<Self, String> {
        let dir = db
            .path()
            .parent()
            .ok_or("the database has no folder")?
            .join("quota-settings");
        let settings = scratch_settings(&dir)?;
        Ok(Self::new(settings.live(), db))
    }
}

impl AcquireDb {
    /// Scratch database for tests: a private copy of the migrated template
    /// in the temp dir, removed once the last handle on it has closed.
    pub fn scratch() -> Result<Self, String> {
        Ok(Self::new(
            Db::scratch("acquire-db")?,
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ))
    }

    /// Insert one user row so foreign keys to `auth_users` hold in tests.
    pub async fn add_user(&self, id: &str, display_name: &str, role: &str) -> Result<(), String> {
        let (id, display_name, role) = (id.to_owned(), display_name.to_owned(), role.to_owned());
        self.write("test.add_user", move |tx| {
            tx.execute(
                sql::INSERT_TEST_USER.text(),
                rusqlite::params![id, display_name, role],
            )?;
            Ok(())
        })
        .await
        .map_err(|error| error.to_string())
    }
}

impl DownloadWorker {
    /// Next wake delay computed by one worker pass.
    pub async fn work_pass_next(
        self: &Arc<Self>,
        run_hourly: bool,
        run_leftover: bool,
    ) -> droppedneedle_kernel::jobs::Next {
        self.work_pass(run_hourly, run_leftover).await.next
    }

    /// Wait until every background search review spawned by this worker has
    /// finished.
    pub async fn wait_reviews_idle(&self) {
        let mut wakes = self.journal().worker_wakes();
        loop {
            wakes.borrow_and_update();
            if !self.reviews_running() {
                return;
            }
            if wakes.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Every imports route in one router with no layers, for tests.
pub fn imports_router(deps: ImportsDeps) -> axum::Router {
    crate::imports::handlers::routes()
        .with_state(deps)
        .into_router()
}

/// Queue routes over default settings (upgrades off), for tests. The
/// settings sit beside the worker's scratch database.
pub fn downloads_router(worker: Arc<DownloadWorker>) -> Result<axum::Router, String> {
    let db = worker.journal().db().clone();
    let dir = db
        .path()
        .parent()
        .map(|dir| dir.join("settings"))
        .ok_or_else(|| "scratch database has no directory".to_owned())?;
    let settings = scratch_settings(&dir)?;
    let dispatch = crate::dispatch::DownloadDispatch::new(
        worker.journal().clone(),
        Arc::new(droppedneedle_kernel::ids::UuidGenerator),
        settings.live(),
    );
    let upgrades = Upgrades::new(
        crate::flows::stores::UpgradeWorklist::new(db),
        settings.live(),
        Arc::new(dispatch),
    );
    let probes = Arc::new(crate::probes::ProbeCache::new(
        worker.settings.clients.clone(),
    ));
    Ok(routes()
        .with_state(DownloadsRoutes::new(
            worker.journal().clone(),
            worker,
            upgrades,
            probes,
        ))
        .into_router())
}

/// Hold items with a deterministic hook right after the read-pool pre-check
/// and copy phase and before the Pass 0 write transaction.
pub async fn hold_before_write<F, Fut>(
    db: &AcquireDb,
    held_dir: &std::path::Path,
    downloads_folders: &[std::path::PathBuf],
    entry: &crate::held::store::NewEntry,
    items: Vec<crate::landing::hold::HoldItem>,
    before_write: F,
) -> usize
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let Some(prepared) =
        crate::landing::hold::prepare_hold(db, held_dir, downloads_folders, entry, items).await
    else {
        return 0;
    };
    before_write().await;
    crate::landing::hold::commit_hold(db, held_dir, downloads_folders, entry, prepared).await
}

/// Run one import-folder pass with caller-supplied DB-busy retry gaps for
/// deterministic zero-sleep tests.
pub async fn import_folder_pass_with_busy_gaps(
    folders: &crate::import_folder::ImportFolders,
    gaps: &[std::time::Duration],
) -> Result<(), droppedneedle_kernel::jobs::TickError> {
    folders
        .pass_inner(&droppedneedle_kernel::jobs::CancellationToken::new(), gaps)
        .await
}
