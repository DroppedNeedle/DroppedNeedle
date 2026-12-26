//! Acquisition doubles for what sits outside the process: MusicBrainz
//! answers for download targets, and a plugin download client that
//! finishes every download at once with files a test put in place. The
//! worker reaches the plugin the way it reaches any plugin source: through
//! the saved settings and the plugin host.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_acquire::clients::LiveClients;
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::worker::{DownloadWorker, WorkerPorts, WorkerSettings};
use droppedneedle_acquire::landing::LandingService;
use droppedneedle_acquire::landing::library::LibraryLanding;
use droppedneedle_acquire::readiness::SourceReadiness;
use droppedneedle_acquire::target::Targets;
use droppedneedle_acquire::target::lookup::{
    AlbumLookup, AlbumRelease, LookupError, ReleaseCandidate,
};
use droppedneedle_acquire::wiring::ClientLives;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::ConfigStore;
use droppedneedle_kernel::runtime_config::sections::DownloadPolicy;
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_plugins::protocol::{Fault, methods};
use droppedneedle_plugins::runtime::{
    BoxFuture, CallError, LaunchSpec, PluginConnection, PluginLauncher, RuntimeState, RuntimeStatus,
};
use serde_json::{Value, json};

/// Fixed answers for download targets: recordings, releases and
/// release-group dates by MBID. A missing entry reads as "MusicBrainz does
/// not know it", so the default answers nothing.
#[derive(Debug, Default)]
pub struct FixedAlbums {
    /// Recording MBID to its releases.
    pub recordings: HashMap<String, Vec<ReleaseCandidate>>,
    /// Release MBID to the release.
    pub releases: HashMap<String, AlbumRelease>,
    /// Release-group MBID to its first release date.
    pub first_release_dates: HashMap<String, String>,
    /// The recording MusicBrainz does not answer for now.
    pub unanswered: std::sync::Mutex<Option<String>>,
}

impl AlbumLookup for FixedAlbums {
    fn recording_releases<'a>(
        &'a self,
        recording_mbid: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Vec<ReleaseCandidate>>, LookupError>> + Send + 'a>>
    {
        Box::pin(async move {
            if self.unanswered.lock().expect("outage").as_deref() == Some(recording_mbid) {
                return Err(LookupError("no answer".to_owned()));
            }
            Ok(self.recordings.get(recording_mbid).cloned())
        })
    }

    fn release<'a>(
        &'a self,
        release_mbid: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<AlbumRelease>, LookupError>> + Send + 'a>> {
        Box::pin(async move { Ok(self.releases.get(release_mbid).cloned()) })
    }

    fn first_release_date<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, LookupError>> + Send + 'a>> {
        Box::pin(async move { Ok(self.first_release_dates.get(release_group_mbid).cloned()) })
    }
}

/// Targets MusicBrainz answers nothing for: an album is searched by its
/// names.
pub async fn no_targets(journal: &Arc<Journal>) -> Arc<Targets> {
    Arc::new(Targets::new(
        journal.clone(),
        Arc::new(FixedAlbums::default()),
        super::bundles::closed_catalog(journal.db().db()).await,
    ))
}

/// The plugin's name; its source key is `plugin:fixed`.
pub const FIXED: &str = "fixed";

const MANIFEST: &str = "[plugin]\n\
    name = \"fixed\"\n\
    version = \"1.0.0\"\n\
    api_version = 2\n\
    entrypoint = \"plugin:Fixed\"\n\
    capabilities = [\"download_client\", \"indexer\"]\n\
    [[capability]]\n\
    id = \"download_client\"\n\
    source = \"fixed\"\n\
    display_name = \"Fixed\"\n\
    [[capability]]\n\
    id = \"indexer\"\n\
    [[settings]]\n\
    key = \"downloads_dir\"\n\
    label = \"Downloads directory\"\n";

/// A plugin download client and its own indexer. Every search offers one
/// release no earlier search offered, so a retry or a failover always has
/// one left; every download is finished at once, with the files
/// [`FixedPlugin::serve`] last named, unless the test keeps them running.
pub struct FixedPlugin {
    /// The host the plugin runs on, enabled.
    pub host: Arc<PluginHost>,
    connection: Arc<FixedConnection>,
}

impl FixedPlugin {
    /// Install and enable the plugin in `platform`'s plugin folder, on a
    /// host of its own adding library files through `library`.
    pub fn install(
        platform: &Platform,
        library: droppedneedle_library::wiring::LibraryCore,
    ) -> Self {
        let folder = platform.config.plugins_dir().join(FIXED);
        std::fs::create_dir_all(&folder).expect("plugin folder");
        std::fs::write(folder.join("plugin.toml"), MANIFEST).expect("manifest");
        let connection = Arc::new(FixedConnection::default());
        let host = PluginHost::new(
            platform.config.plugins_dir(),
            platform.settings.clone(),
            Arc::new(super::plugin_fakes::SingleLauncher(connection.clone())),
            droppedneedle_plugins::wiring::tick_store(platform),
            library,
        );
        host.load_all();
        std::fs::create_dir_all(host.data_dir(FIXED)).expect("plugin data folder");
        host.update_settings(FIXED, true, HashMap::new())
            .expect("plugin enabled");
        Self { host, connection }
    }

    /// Finish every later download with `files`, which sit inside
    /// `downloads`, the folder the plugin downloads into.
    pub fn serve(&self, downloads: &Path, files: &[PathBuf]) {
        std::fs::create_dir_all(downloads).expect("downloads folder");
        self.host
            .update_settings(
                FIXED,
                true,
                HashMap::from([(
                    "downloads_dir".to_owned(),
                    downloads.to_string_lossy().into_owned(),
                )]),
            )
            .expect("plugin settings save");
        *self.connection.files.lock().expect("files") = files.to_vec();
    }

    /// Offer exactly these releases, each named by its title and payload, on
    /// every later search, in place of the one new release each search
    /// offers otherwise.
    pub fn offer(&self, names: &[&str]) {
        *self.connection.offers.lock().expect("offers") =
            names.iter().map(|name| (*name).to_owned()).collect();
    }

    /// Make every later discard fail (or succeed again).
    pub fn fail_discards(&self, fail: bool) {
        self.connection.discard_fails.store(fail, Ordering::Relaxed);
    }

    /// Keep every download running instead of finishing it at once, or
    /// let them all finish again.
    pub fn set_running(&self, running: bool) {
        self.connection.running.store(running, Ordering::Relaxed);
    }

    /// Hold every later search for the song or album `title` until the
    /// answered gate closes; [`Self::held`] returns once one is held.
    pub fn hold(&self, title: &str) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.connection.hold.lock().expect("hold") = Some((title.to_owned(), gate.clone()));
        gate
    }

    /// Wait until a search is held.
    pub async fn held(&self) {
        within(self.connection.held.notified()).await;
    }

    /// Wait until the task `task_id` is handed to the client.
    pub async fn added(&self, task_id: &str) {
        within(async {
            while !self.adds().iter().any(|added| added == task_id) {
                self.connection.added.notified().await;
            }
        })
        .await;
    }

    /// The tasks handed to the client, in order.
    pub fn adds(&self) -> Vec<String> {
        self.connection.adds.lock().expect("adds").clone()
    }
}

/// `wait`, failing the test instead of hanging when it never comes.
async fn within<T>(wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .expect("the plugin saw it in time")
}

/// Save `settings`' download policy as `change` leaves it. The worker reads
/// it on its next pass.
pub fn save_policy(settings: &ConfigStore, change: impl FnOnce(&mut DownloadPolicy)) {
    let live = settings.live::<DownloadPolicy>();
    let mut policy = (**live.read().expect("policy reads")).clone();
    change(&mut policy);
    settings.save_blocking(policy).expect("policy saves");
}

/// The download policy with the search review off: each source grabs its
/// own best guess, as a scripted source with no edition to review against
/// needs.
pub fn review_off(platform: &Platform) {
    review_off_in(&platform.settings);
}

/// [`review_off`] in `settings`.
pub fn review_off_in(settings: &ConfigStore) {
    save_policy(settings, |policy| policy.search_review = "off".to_owned());
}

/// The production download worker over `journal`, for rigs that build
/// acquisition by hand: its sources and tuning are read from `settings`
/// (slskd's downloads mount at `slskd_downloads`), plugins on a host that
/// launches nothing unless `plugins` is given, targets read through
/// `lookup`, finished downloads landing in a library of its own on `db`'s
/// database, and live progress sent to `events`. Answers the targets too.
pub async fn worker_over(
    db: &AcquireDb,
    journal: Arc<Journal>,
    settings: &ConfigStore,
    slskd_downloads: PathBuf,
    lookup: Arc<dyn AlbumLookup>,
    plugins: Option<Arc<PluginHost>>,
    events: droppedneedle_kernel::events::EventHub,
) -> (Arc<DownloadWorker>, Arc<Targets>) {
    let catalog = super::bundles::closed_catalog(db.db()).await;
    worker_on(
        db,
        journal,
        settings,
        slskd_downloads,
        lookup,
        catalog,
        plugins,
        events,
    )
    .await
}

/// [`worker_over`] with album pages and editions read from `catalog`, and
/// no plugins.
pub async fn worker_over_catalog(
    db: &AcquireDb,
    journal: Arc<Journal>,
    settings: &ConfigStore,
    slskd_downloads: PathBuf,
    lookup: Arc<dyn AlbumLookup>,
    catalog: droppedneedle_catalog::metadata::Catalog,
    events: droppedneedle_kernel::events::EventHub,
) -> (Arc<DownloadWorker>, Arc<Targets>) {
    worker_on(
        db,
        journal,
        settings,
        slskd_downloads,
        lookup,
        catalog,
        None,
        events,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn worker_on(
    db: &AcquireDb,
    journal: Arc<Journal>,
    settings: &ConfigStore,
    slskd_downloads: PathBuf,
    lookup: Arc<dyn AlbumLookup>,
    catalog: droppedneedle_catalog::metadata::Catalog,
    plugins: Option<Arc<PluginHost>>,
    events: droppedneedle_kernel::events::EventHub,
) -> (Arc<DownloadWorker>, Arc<Targets>) {
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let platform = super::TestPlatform::on(db.db(), &dir).build().await;
    let (library, _) = super::library::library_at(&platform);
    let targets = Arc::new(Targets::new(journal.clone(), lookup, catalog));
    let landing = Arc::new(LandingService::new(
        journal.clone(),
        Arc::new(LibraryLanding::new(
            &library,
            library.imports.releases.clone(),
        )),
        settings.live(),
        dir.join("held"),
        settings.live(),
        settings.live(),
    ));
    let plugins =
        plugins.unwrap_or_else(|| super::bundles::idle_host(&platform, library.core.clone()));
    let worker = worker_with(
        &platform,
        plugins,
        journal,
        settings,
        slskd_downloads,
        targets.clone(),
        landing,
        Default::default(),
        events,
    );
    (worker, targets)
}

/// Turn slskd on in `settings`, at `url` with the mock's key.
pub fn save_slskd(settings: &ConfigStore, url: &str) {
    settings
        .save_secret_blocking(
            droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection {
                enabled: true,
                url: url.to_owned(),
                api_key: droppedneedle_testkit::slskd::MOCK_API_KEY.into(),
                ..Default::default()
            },
        )
        .expect("slskd connection saves");
}

/// Save a SABnzbd connection at `url`, turned on, with its downloads
/// mount at `mount`.
pub fn save_sabnzbd(settings: &ConfigStore, url: &str, mount: &Path) {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        DownloadClients, SabnzbdConnection,
    };
    settings
        .save_secret_blocking(DownloadClients {
            sabnzbd: SabnzbdConnection {
                enabled: true,
                url: url.to_owned(),
                api_key: "SABKEY".into(),
                downloads_mount: mount.display().to_string(),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("download clients save");
}

/// As [`worker_over`], on `platform` with plugins on `plugins`, its own
/// targets and landing, the cleanup warning shown on `health`, and live
/// progress sent to `events`.
#[allow(clippy::too_many_arguments)]
pub fn worker_with(
    platform: &Platform,
    plugins: Arc<PluginHost>,
    journal: Arc<Journal>,
    settings: &ConfigStore,
    slskd_downloads: PathBuf,
    targets: Arc<Targets>,
    landing: Arc<LandingService>,
    health: Arc<droppedneedle_providers::health::ServiceHealth>,
    events: droppedneedle_kernel::events::EventHub,
) -> Arc<DownloadWorker> {
    let clients = Arc::new(LiveClients::new(
        platform.http.no_redirect().clone(),
        platform.http.same_host_redirects().clone(),
        platform.http.public_no_redirect().clone(),
        droppedneedle_providers::Providers::closed().newznab,
        ClientLives::new(settings),
        slskd_downloads,
        journal.clone(),
        targets.clone(),
        plugins.clone(),
        droppedneedle_acquire::test_support::deemix_wiring(settings, platform.clock.clone())
            .expect("deemix wiring"),
    ));
    let worker_settings = Arc::new(WorkerSettings::new(settings, clients));
    Arc::new(DownloadWorker::new(
        journal,
        worker_settings.clone(),
        SourceReadiness::new(worker_settings),
        events,
        health,
        WorkerPorts {
            landing,
            plugins,
            targets,
            probe_wake: Arc::new(tokio::sync::watch::Sender::new(0)),
        },
    ))
}

/// A worker over the saved SABnzbd client and Newznab indexers, on a
/// clock the test drives.
pub async fn worker_with_newznab(
    platform: &Platform,
    journal: Arc<Journal>,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    settings: &ConfigStore,
    dir: &Path,
) -> Arc<DownloadWorker> {
    use super::bundles::{closed_catalog, idle_host};
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_providers::{ProviderEndpoints, Providers, ReqwestWire};

    let (library, _) = super::library::library_at(platform);
    let targets = Arc::new(Targets::new(
        journal.clone(),
        Arc::new(FixedAlbums::default()),
        closed_catalog(&platform.db).await,
    ));
    let plugins = idle_host(platform, library.core.clone());
    let http = HttpClientFactory::new().expect("http");
    let newznab = Providers::unpaced_on(
        Arc::new(ReqwestWire::new(&http)),
        Arc::clone(&clock),
        ProviderEndpoints::closed(),
    )
    .newznab;
    let clients = Arc::new(LiveClients::new(
        http.no_redirect().clone(),
        http.same_host_redirects().clone(),
        http.public_no_redirect().clone(),
        newznab,
        ClientLives::new(settings),
        dir.join("slskd"),
        journal.clone(),
        targets.clone(),
        plugins.clone(),
        droppedneedle_acquire::test_support::deemix_wiring(settings, clock).expect("deemix wiring"),
    ));
    let landing = Arc::new(LandingService::new(
        journal.clone(),
        Arc::new(LibraryLanding::new(
            &library,
            library.imports.releases.clone(),
        )),
        settings.live(),
        dir.join("held"),
        settings.live(),
        settings.live(),
    ));
    let worker_settings = Arc::new(WorkerSettings::new(settings, clients));
    Arc::new(DownloadWorker::new(
        journal,
        worker_settings.clone(),
        SourceReadiness::new(worker_settings),
        platform.events.clone(),
        Default::default(),
        WorkerPorts {
            landing,
            plugins,
            targets,
            probe_wake: Arc::new(tokio::sync::watch::Sender::new(0)),
        },
    ))
}

/// The one file every Soulseek peer of these tests offers.
pub const PEER_FILE: &str = "@@music\\artist\\album\\01 Track.flac";

/// A Soulseek peer offering the album as one file, [`PEER_FILE`].
pub fn soulseek_peer(index: i64) -> Value {
    json!({"username": format!("peer-{index}"), "hasFreeUploadSlot": true,
        "uploadSpeed": 1_000_000, "queueLength": 0, "fileCount": 1, "lockedFileCount": 0,
        "lockedFiles": [], "token": 1,
        "files": [{"filename": PEER_FILE, "size": 30_000_000, "extension": "flac",
                   "bitDepth": 16, "sampleRate": 44_100, "length": 200}]})
}

#[derive(Default)]
struct FixedConnection {
    files: Mutex<Vec<PathBuf>>,
    searches: AtomicU64,
    discard_fails: AtomicBool,
    running: AtomicBool,
    hold: Mutex<Option<(String, Arc<tokio::sync::Semaphore>)>>,
    held: tokio::sync::Notify,
    adds: Mutex<Vec<String>>,
    added: tokio::sync::Notify,
    offers: Mutex<Vec<String>>,
}

impl FixedConnection {
    fn names(&self) -> Vec<String> {
        self.files
            .lock()
            .expect("files")
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    fn answer(&self, method: &str, params: &Value) -> Result<Value, CallError> {
        Ok(match method {
            methods::SEARCH_ALBUM | methods::SEARCH_TRACK => {
                let n = self.searches.fetch_add(1, Ordering::Relaxed);
                let offers = self.offers.lock().expect("offers").clone();
                if offers.is_empty() {
                    json!([{
                        "title": format!("Fixed release {n}"),
                        "size_bytes": 1,
                        "score": 1.0,
                        "payload": format!("fixed-{n}"),
                    }])
                } else {
                    Value::Array(
                        offers
                            .iter()
                            .map(|name| {
                                json!({
                                    "title": name,
                                    "size_bytes": 1,
                                    "score": 1.0,
                                    "payload": name,
                                })
                            })
                            .collect(),
                    )
                }
            }
            methods::ENQUEUE => {
                let task_id = params["task_id"].as_str().unwrap_or_default().to_owned();
                self.adds.lock().expect("adds").push(task_id);
                self.added.notify_one();
                json!({
                    "filenames": self.names(),
                    "job_name": params["job_name"],
                })
            }
            methods::STATUS if self.running.load(Ordering::Relaxed) => json!({
                "status": "downloading",
                "files_total": 1,
                "files_completed": 0,
                "bytes_downloaded": 1,
            }),
            methods::STATUS => {
                let names = self.names();
                json!({
                    "status": "completed",
                    "files_total": names.len(),
                    "files_completed": names.len(),
                    "bytes_downloaded": 1,
                    "succeeded_filenames": names,
                })
            }
            methods::INSPECT => json!({
                "state": "completed",
                "file_paths": self.names(),
            }),
            methods::DISCARD if self.discard_fails.load(Ordering::Relaxed) => {
                return Err(CallError::Failed {
                    message: "discard refused".to_owned(),
                    fault: Fault::Local,
                });
            }
            methods::DISCARD | methods::ABORT => json!(true),
            _ => Value::Null,
        })
    }
}

impl PluginConnection for FixedConnection {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            let title = params["album_title"]
                .as_str()
                .or_else(|| params["track_title"].as_str());
            let gate = self.hold.lock().expect("hold").clone().filter(|(held, _)| {
                matches!(method, methods::SEARCH_ALBUM | methods::SEARCH_TRACK)
                    && title == Some(held.as_str())
            });
            // A closed gate lets every held search go, and holds none.
            if let Some((_, gate)) = gate.filter(|(_, gate)| !gate.is_closed()) {
                self.held.notify_one();
                let _ = gate.acquire().await;
            }
            self.answer(method, &params)
        })
    }

    fn notify(&self, _method: &str, _params: Value) {}

    fn status(&self) -> RuntimeStatus {
        RuntimeStatus {
            state: RuntimeState::Running,
            restarts: 0,
            last_error: None,
            implemented: Vec::new(),
        }
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}
