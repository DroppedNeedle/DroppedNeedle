//! Acquisition and catalog bundles built the way the app builds them, for
//! rigs that need production-shaped bundles without the whole app. Every
//! outside address is closed, and the plugin host launches nothing.

use std::sync::Arc;

use droppedneedle_acquire::AcquireSetup;
use droppedneedle_acquire::flows::seams::{FlowEvent, TickSink};
use droppedneedle_acquire::landing::library::LibraryLanding;
use droppedneedle_acquire::landing::ports::LandingLibrary;
use droppedneedle_acquire::plugin_events::FlowTicks;
use droppedneedle_acquire::wiring::{AcquirePorts, AcquireStores};
use droppedneedle_auth::users::UsersDeps;
use droppedneedle_catalog::artwork::warm::CoverWarm;
use droppedneedle_catalog::collections::{CollectionsState, db::CollectionsDb, store::Stores};
use droppedneedle_catalog::discover::content::DownloadReadiness;
use droppedneedle_catalog::discover::facts::KeptFacts;
use droppedneedle_catalog::enrichment::live::CatalogEnrichment;
use droppedneedle_catalog::lyrics::{LyricsError, LyricsQuery, OnlineLyricsSource};
use droppedneedle_catalog::metadata::{
    Catalog, PageSources,
    library::LocalCatalog,
    ports::{NoDetails, NoFollows, NoPurchaseLinks},
    upstream::{CatalogSettings, LiveCatalogSettings, Upstream},
};
use droppedneedle_catalog::test_support::UnconfiguredEnrichment;
use droppedneedle_catalog::wiring::{CatalogInputs, CatalogPorts, CatalogSetup};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::jobs::queue::JobQueue;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
use droppedneedle_kernel::runtime_config::sections::{MusicBrainzSettings, UserPreferences};
use droppedneedle_library::wiring::{LibraryCore, LibrarySetup};
use droppedneedle_media::stream::local_files::LibraryFiles;
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_providers::Providers;

use super::Probe as _;
use super::acquire::FixedPlugin;

/// Flow outcomes sent nowhere, for rigs that build the download journal
/// or the acquisition stores by hand.
pub fn quiet_ticks() -> Arc<dyn TickSink> {
    Arc::new(QuietTicks)
}

struct QuietTicks;

impl TickSink for QuietTicks {
    fn emit(&self, _kind: &str, _detail: &str, _at: i64) {}

    fn announce(&self, _event: FlowEvent) {}
}

/// A tick sink that keeps the key of every request announced as having
/// reached the library, in order.
#[derive(Default)]
pub struct FulfilledTicks {
    keys: std::sync::Mutex<Vec<String>>,
}

impl FulfilledTicks {
    /// The keys announced so far.
    pub fn keys(&self) -> Vec<String> {
        self.keys.lock().expect("fulfilled keys").clone()
    }
}

impl TickSink for FulfilledTicks {
    fn emit(&self, _kind: &str, _detail: &str, _at: i64) {}

    fn announce(&self, event: FlowEvent) {
        if let FlowEvent::RequestFulfilled { request_id, .. } = event {
            self.keys.lock().expect("fulfilled keys").push(request_id);
        }
    }
}

/// A plugin host over the platform's plugins folder that launches nothing,
/// adding library files through `library`.
pub fn idle_host(platform: &Platform, library: LibraryCore) -> Arc<PluginHost> {
    PluginHost::new(
        platform.config.plugins_dir(),
        platform.settings.clone(),
        Arc::new(super::plugin_fakes::FakeLauncher::new()),
        droppedneedle_plugins::wiring::tick_store(platform),
        library,
    )
}

/// The production acquisition bundle over `platform`, finished downloads
/// landing in `library`, follows and playlists in `collections`.
pub fn acquire_at(
    platform: &Platform,
    users: UsersDeps,
    library: &LibrarySetup,
    collections: &Stores,
) -> AcquireSetup {
    let landing = Arc::new(LibraryLanding::new(
        library,
        library.imports.releases.clone(),
    ));
    acquire_landing_at(platform, users, library, collections, landing)
}

/// As [`acquire_at`], with users from an auth rig on `platform` and the
/// platform's collections, finished downloads landing through `landing`.
pub fn acquire_on(
    platform: &Platform,
    library: &LibrarySetup,
    landing: Arc<dyn LandingLibrary>,
) -> AcquireSetup {
    acquire_landing_at(
        platform,
        super::auth::AuthRig::on(platform).deps,
        library,
        &collections_at(platform).stores,
        landing,
    )
}

/// As [`acquire_on`], with the [`FixedPlugin`] installed and enabled as a
/// download source, and the search review off: the bundle's worker
/// downloads through the plugin.
pub fn acquire_serving(
    platform: &Platform,
    library: &LibrarySetup,
    landing: Arc<dyn LandingLibrary>,
) -> (AcquireSetup, FixedPlugin) {
    let fixed = FixedPlugin::install(platform, library.core.clone());
    super::acquire::review_off(platform);
    let acquire = acquire_hosted(
        platform,
        super::auth::AuthRig::on(platform).deps,
        library,
        &collections_at(platform).stores,
        landing,
        fixed.host.clone(),
    );
    (acquire, fixed)
}

/// As [`acquire_at`], with finished downloads landing through `landing`.
pub fn acquire_landing_at(
    platform: &Platform,
    users: UsersDeps,
    library: &LibrarySetup,
    collections: &Stores,
    landing: Arc<dyn LandingLibrary>,
) -> AcquireSetup {
    let plugins = idle_host(platform, library.core.clone());
    acquire_hosted(platform, users, library, collections, landing, plugins)
}

/// As [`acquire_landing_at`], with an explicit scripted [`AlbumLookup`].
pub fn acquire_landing_with_albums_at(
    platform: &Platform,
    users: UsersDeps,
    library: &LibrarySetup,
    collections: &Stores,
    landing: Arc<dyn LandingLibrary>,
    album_lookup: Arc<dyn droppedneedle_acquire::target::lookup::AlbumLookup>,
) -> AcquireSetup {
    let plugins = idle_host(platform, library.core.clone());
    let outbound = super::closed_outbound();
    let providers = Arc::new(Providers::build(
        platform,
        outbound.providers(),
        droppedneedle_kernel::db::cache::CacheDb::scratch(),
    ));
    let mb_source = providers.musicbrainz.live_source(platform.settings.live());
    let ticks = Arc::new(FlowTicks::new(plugins.clone(), platform.events.clone()));
    let catalog = offline_catalog(&platform.db, users.clone());
    AcquireSetup::build(
        platform,
        users,
        AcquireStores::open(
            platform,
            ticks,
            Arc::new(droppedneedle_acquire::notifications_port::NoopNotificationSink),
        ),
        AcquirePorts {
            library: landing,
            edition_plans: Arc::new(crate::common::library::operations(library)),
            album_lookup,
            release_poll: Arc::new(droppedneedle_acquire::search::live_release_poll(
                &providers, mb_source,
            )),
            catalog,
            plugins,
            collections: collections.clone(),
            providers,
            albums: droppedneedle_library::removal::Mutations::new(library),
            listening: super::listening_store(platform),
            facts: Arc::new(KeptFacts::new(platform.db.clone(), platform.clock.clone())),
        },
        droppedneedle_kernel::jobs::queue::JobQueue::new(
            platform.db.clone(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
    )
    .expect("acquire bundle builds")
}

/// As [`acquire_on`], with a caller-supplied catalog (for example one wired
/// to a scripted MusicBrainz wire).
pub fn acquire_on_catalog(
    platform: &Platform,
    library: &LibrarySetup,
    landing: Arc<dyn LandingLibrary>,
    catalog: Catalog,
) -> AcquireSetup {
    let outbound = super::closed_outbound();
    let providers = Arc::new(Providers::build(
        platform,
        outbound.providers(),
        droppedneedle_kernel::db::cache::CacheDb::scratch(),
    ));
    let mb_source = providers.musicbrainz.live_source(platform.settings.live());
    let plugins = idle_host(platform, library.core.clone());
    let ticks = Arc::new(FlowTicks::new(plugins.clone(), platform.events.clone()));
    AcquireSetup::build(
        platform,
        super::auth::AuthRig::on(platform).deps,
        AcquireStores::open(
            platform,
            ticks,
            Arc::new(droppedneedle_acquire::notifications_port::NoopNotificationSink),
        ),
        AcquirePorts {
            library: landing,
            edition_plans: Arc::new(crate::common::library::operations(library)),
            album_lookup: Arc::new(droppedneedle_acquire::target::lookup::live_albums(
                &providers,
                mb_source.clone(),
            )),
            release_poll: Arc::new(droppedneedle_acquire::search::live_release_poll(
                &providers, mb_source,
            )),
            catalog,
            plugins,
            collections: collections_at(platform).stores,
            providers,
            albums: droppedneedle_library::removal::Mutations::new(library),
            listening: super::listening_store(platform),
            facts: Arc::new(KeptFacts::new(platform.db.clone(), platform.clock.clone())),
        },
        droppedneedle_kernel::jobs::queue::JobQueue::new(
            platform.db.clone(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
    )
    .expect("acquire bundle builds")
}

/// As [`acquire_landing_at`], with plugins on `plugins`.
pub fn acquire_hosted(
    platform: &Platform,
    users: UsersDeps,
    library: &LibrarySetup,
    collections: &Stores,
    landing: Arc<dyn LandingLibrary>,
    plugins: Arc<PluginHost>,
) -> AcquireSetup {
    let outbound = super::closed_outbound();
    let providers = Arc::new(Providers::build(
        platform,
        outbound.providers(),
        droppedneedle_kernel::db::cache::CacheDb::scratch(),
    ));
    let mb_source = providers.musicbrainz.live_source(platform.settings.live());
    let ticks = Arc::new(FlowTicks::new(plugins.clone(), platform.events.clone()));
    let catalog = offline_catalog(&platform.db, users.clone());
    AcquireSetup::build(
        platform,
        users,
        AcquireStores::open(
            platform,
            ticks,
            Arc::new(droppedneedle_acquire::notifications_port::NoopNotificationSink),
        ),
        AcquirePorts {
            library: landing,
            edition_plans: Arc::new(crate::common::library::operations(library)),
            album_lookup: Arc::new(droppedneedle_acquire::target::lookup::live_albums(
                &providers,
                mb_source.clone(),
            )),
            release_poll: Arc::new(droppedneedle_acquire::search::live_release_poll(
                &providers, mb_source,
            )),
            catalog,
            plugins,
            collections: collections.clone(),
            providers,
            albums: droppedneedle_library::removal::Mutations::new(library),
            listening: super::listening_store(platform),
            facts: Arc::new(KeptFacts::new(platform.db.clone(), platform.clock.clone())),
        },
        droppedneedle_kernel::jobs::queue::JobQueue::new(
            platform.db.clone(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
    )
    .expect("acquire bundle builds")
}

/// The production catalog bundle over `platform`, with no provider pair:
/// collections in `collections`, the catalog and artwork on closed
/// upstreams and no plugins, files read through `library`, and download
/// readiness from `acquire` when there is one. Image warms and discover's
/// background work queue on the platform's jobs table, where nothing runs
/// them. Discover forgets through `playback`, the store the rig's media
/// bundle shares.
pub fn catalog_setup_at(
    platform: &Platform,
    users: UsersDeps,
    inputs: CatalogInputs,
    library: &LibrarySetup,
    collections: CollectionsState,
    acquire: Option<&AcquireSetup>,
    playback: Arc<droppedneedle_media::playback::sqlite::PlaybackStore>,
) -> CatalogSetup {
    let cover_warm = cover_warm_at(&platform.db, platform.clock.clone());
    let catalog = Catalog::new(
        Upstream::new(
            Arc::new(Providers::unpaced(Arc::new(
                droppedneedle_providers::test_support::ScriptedWire::new(),
            ))),
            Arc::new(LiveCatalogSettings::new(&platform.settings)),
            super::listening_store(platform),
        ),
        LocalCatalog::new(platform.db.clone()),
        PageSources {
            follows: droppedneedle_catalog::wiring::collections_follows(&collections),
            cover_warm: cover_warm.clone(),
            ..quiet_page_sources(&platform.db, platform.clock.clone())
        },
    );
    let artwork = droppedneedle_catalog::wiring::artwork(platform, &inputs, catalog.clone());
    let download_readiness: Arc<dyn DownloadReadiness> = match acquire {
        Some(acquire) => Arc::new(acquire.readiness.clone()),
        None => Arc::new(NoDownloadSource),
    };
    CatalogSetup::build(
        platform,
        users,
        inputs,
        no_enrichment(),
        CatalogPorts {
            remotes: Arc::new(remotes_resolver(platform)),
            collections,
            catalog,
            artwork,
            library_files: LibraryFiles::new(
                platform.db.clone(),
                platform.clock.clone(),
                library.core.root_source(),
            ),
            download_readiness,
            cover_warm,
            jobs: JobQueue::new(platform.db.clone(), platform.clock.clone()),
            playback,
            history: super::history_store(platform),
            sound: library.sound.search().clone(),
            facts: Arc::new(KeptFacts::new(platform.db.clone(), platform.clock.clone())),
        },
    )
}

/// What a catalog's pages read beyond MusicBrainz and the library, with no
/// follow store and no plugins: an artist page queues its image warm on
/// `db`'s jobs table, and reads the kept facts in `db`, dated by `clock`.
pub fn quiet_page_sources(db: &Db, clock: Arc<dyn Clock>) -> PageSources {
    PageSources {
        follows: Arc::new(NoFollows),
        purchase_links: Arc::new(NoPurchaseLinks),
        details: Arc::new(NoDetails),
        cover_warm: cover_warm_at(db, clock.clone()),
        facts: KeptFacts::new(db.clone(), clock),
    }
}

/// A metadata catalog over `db` whose MusicBrainz settings never read, so
/// a MusicBrainz search fails at once without a request and only what the
/// cache already holds answers. For rigs that test the library's own reads
/// beside it.
pub fn offline_catalog(db: &Db, users: UsersDeps) -> Catalog {
    Catalog::new(
        Upstream::new(
            Arc::new(Providers::unpaced(Arc::new(
                droppedneedle_providers::test_support::ScriptedWire::new(),
            ))),
            Arc::new(TestCatalogSettings::no_musicbrainz()),
            droppedneedle_media::playback::listening::ListeningStore::new(
                db.clone(),
                users.crypto.clone(),
                users.clock.clone(),
            ),
        ),
        LocalCatalog::new(db.clone()),
        quiet_page_sources(db, Arc::new(droppedneedle_kernel::clock::SystemClock)),
    )
}

/// [`offline_catalog`] over `db`, with its users built the way the auth
/// bundle builds them on a platform of their own: nothing is written to
/// `db` or its settings, and no outside address is open.
pub async fn closed_catalog(db: &Db) -> Catalog {
    offline_catalog(db, closed_users().await)
}

/// A metadata catalog over `db` that reads MusicBrainz as a mirror at
/// `musicbrainz` through `wire`, unpaced, with its users built as
/// [`closed_catalog`] builds them.
pub async fn catalog_on_wire(
    db: &Db,
    wire: Arc<droppedneedle_providers::test_support::ScriptedWire>,
    musicbrainz: &str,
) -> Catalog {
    let users = closed_users().await;
    Catalog::new(
        Upstream::new(
            Arc::new(Providers::unpaced(wire)),
            Arc::new(TestCatalogSettings::mirror(musicbrainz)),
            droppedneedle_media::playback::listening::ListeningStore::new(
                db.clone(),
                users.crypto.clone(),
                users.clock.clone(),
            ),
        ),
        LocalCatalog::new(db.clone()),
        quiet_page_sources(db, Arc::new(droppedneedle_kernel::clock::SystemClock)),
    )
}

/// Configurable [`CatalogSettings`] test double shared across integration tests.
pub struct TestCatalogSettings {
    pub musicbrainz: Option<MusicBrainzSettings>,
    pub preferences: UserPreferences,
    pub advanced: AdvancedSettings,
    pub listenbrainz_enabled: bool,
    pub store_region: Option<String>,
    pub edition_preferences: Option<droppedneedle_library::edition_prefs::Preferences>,
    pub spotify_app: Option<droppedneedle_kernel::runtime_config::secret_sections::SpotifySettings>,
    pub youtube_on: bool,
    audiodb_key: Option<Arc<std::sync::Mutex<String>>>,
}

impl TestCatalogSettings {
    /// MusicBrainz as an unlimited mirror at `api_url`, defaults elsewhere,
    /// ListenBrainz off.
    pub fn mirror(api_url: impl Into<String>) -> Self {
        Self {
            musicbrainz: Some(MusicBrainzSettings {
                source_mode: droppedneedle_kernel::runtime_config::sections::MbSourceMode::Mirror,
                api_url: api_url.into(),
                rate_limit: 0.0,
                source_id: "test-source".to_owned(),
                generation: 1,
                ..MusicBrainzSettings::default()
            }),
            preferences: UserPreferences::default(),
            advanced: AdvancedSettings::default(),
            listenbrainz_enabled: false,
            store_region: None,
            edition_preferences: Some(droppedneedle_library::edition_prefs::Preferences::default()),
            spotify_app: None,
            youtube_on: false,
            audiodb_key: None,
        }
    }

    /// MusicBrainz in official mode with a stable test source id.
    pub fn official() -> Self {
        Self {
            musicbrainz: Some(MusicBrainzSettings {
                source_mode: droppedneedle_kernel::runtime_config::sections::MbSourceMode::Official,
                source_id: "official-test".to_owned(),
                ..MusicBrainzSettings::default()
            }),
            ..Self::no_musicbrainz()
        }
    }

    /// MusicBrainz settings unreadable (`None`), ListenBrainz off.
    pub fn no_musicbrainz() -> Self {
        Self {
            musicbrainz: None,
            preferences: UserPreferences::default(),
            advanced: AdvancedSettings::default(),
            listenbrainz_enabled: false,
            store_region: None,
            edition_preferences: Some(droppedneedle_library::edition_prefs::Preferences::default()),
            spotify_app: None,
            youtube_on: false,
            audiodb_key: None,
        }
    }

    pub fn with_listenbrainz(mut self, enabled: bool) -> Self {
        self.listenbrainz_enabled = enabled;
        self
    }

    pub fn with_store_region(mut self, region: Option<&str>) -> Self {
        self.store_region = region.map(str::to_owned);
        self
    }

    pub fn with_advanced(mut self, advanced: AdvancedSettings) -> Self {
        self.advanced = advanced;
        self
    }

    pub fn with_edition_preferences(mut self, readable: bool) -> Self {
        self.edition_preferences =
            readable.then(droppedneedle_library::edition_prefs::Preferences::default);
        self
    }

    pub fn with_song_links(mut self, enabled: bool) -> Self {
        self.spotify_app = enabled.then(|| {
            droppedneedle_kernel::runtime_config::secret_sections::SpotifySettings {
                client_id: "test-client".to_owned(),
                client_secret: droppedneedle_kernel::runtime_config::Secret::new("test-secret"),
                enabled: true,
                spotify_redirect_origin: String::new(),
            }
        });
        self.youtube_on = enabled;
        self
    }

    pub fn with_dynamic_audiodb_key(mut self, key: impl Into<String>) -> Self {
        self.audiodb_key = Some(Arc::new(std::sync::Mutex::new(key.into())));
        self
    }

    pub fn set_audiodb_key(&self, key: impl Into<String>) {
        if let Some(slot) = &self.audiodb_key {
            *slot.lock().expect("audiodb key") = key.into();
        }
    }
}

impl CatalogSettings for TestCatalogSettings {
    fn musicbrainz(&self) -> Option<MusicBrainzSettings> {
        self.musicbrainz.clone()
    }

    fn preferences(&self) -> UserPreferences {
        self.preferences.clone()
    }

    fn advanced(&self) -> AdvancedSettings {
        let mut advanced = self.advanced.clone();
        if let Some(key) = &self.audiodb_key {
            advanced.audiodb_api_key = key.lock().expect("audiodb key").as_str().into();
        }
        advanced
    }

    fn listenbrainz_enabled(&self) -> bool {
        self.listenbrainz_enabled
    }

    fn store_region(&self) -> Option<String> {
        self.store_region.clone()
    }

    fn edition_preferences(&self) -> Option<droppedneedle_library::edition_prefs::Preferences> {
        self.edition_preferences.clone()
    }

    fn spotify_app(
        &self,
    ) -> Option<droppedneedle_kernel::runtime_config::secret_sections::SpotifySettings> {
        self.spotify_app.clone()
    }

    fn youtube_on(&self) -> bool {
        self.youtube_on
    }
}

/// Remote reader for a local-only media gateway that never resolves remote streams.
pub struct NoRemote;

impl droppedneedle_media::stream::gateway::RemoteReader for NoRemote {
    async fn open_stream(
        &self,
        _source: droppedneedle_media::stream::engine::AudioSource,
        _key: &str,
        _user_id: &str,
        _range_hint: Option<&str>,
        _head_only: bool,
    ) -> Result<
        droppedneedle_media::stream::engine::StreamMedia,
        droppedneedle_media::stream::engine::StreamFault,
    > {
        Err(droppedneedle_media::stream::engine::StreamFault::NotFound)
    }
}

/// The users a catalog reads, built the way the auth bundle builds them on
/// a platform of their own.
async fn closed_users() -> UsersDeps {
    let own = Db::scratch("closed-catalog").expect("scratch database");
    let dir = own.path().parent().expect("scratch folder").to_path_buf();
    let platform = super::TestPlatform::on(&own, &dir).build().await;
    let auth = droppedneedle_auth::prod::ProdAuth::new(&platform);
    let setup = droppedneedle_auth::wiring::AuthSetup::build(
        &platform,
        auth,
        &Providers::closed(),
        Arc::new(
            droppedneedle_media::remotes::plex::ConfiguredPlexServer::new(
                platform.http.shared().clone(),
                platform.settings.live(),
                droppedneedle_auth::federated::settings::InstallIds::new(platform.settings.clone()),
            ),
        ),
        droppedneedle::bootstrap::sign_in_links(&platform),
        None,
    );
    setup.users
}

/// Image warms queued on the jobs table in `db`, stamped by `clock`, where
/// nothing runs them.
pub fn cover_warm_at(db: &Db, clock: Arc<dyn Clock>) -> CoverWarm {
    CoverWarm::new(db.clone(), JobQueue::new(db.clone(), clock))
}

/// The catalog's enrichment with no provider behind it: search results
/// carry no listener counts and there are no online lyrics.
pub fn no_enrichment() -> CatalogEnrichment {
    CatalogEnrichment {
        search: Arc::new(UnconfiguredEnrichment),
        lyrics: Arc::new(NoOnlineLyrics),
    }
}

/// Online lyrics switched off: a track whose file carries none has none.
pub struct NoOnlineLyrics;

impl OnlineLyricsSource for NoOnlineLyrics {
    fn switched_on(&self) -> bool {
        false
    }

    fn lookup<'a>(
        &'a self,
        _query: LyricsQuery<'a>,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> droppedneedle_catalog::local::stores::BoxFuture<
        'a,
        Result<Option<droppedneedle_providers::lrclib::LyricsCandidate>, LyricsError>,
    > {
        Box::pin(async { Ok(None) })
    }
}

/// The collections database and stores, opened before acquisition is
/// built on them.
pub struct Collections {
    pub db: CollectionsDb,
    pub stores: Stores,
    pub catalog: LocalCatalog,
    pub jobs: JobQueue,
    pub spotify_settings: droppedneedle_kernel::runtime_config::Live<
        droppedneedle_kernel::runtime_config::secret_sections::SpotifySettings,
    >,
    pub listenbrainz_settings: droppedneedle_kernel::runtime_config::Live<
        droppedneedle_kernel::runtime_config::sections::ListenBrainzSettings,
    >,
}

/// The collections over the platform's database.
pub fn collections_at(platform: &Platform) -> Collections {
    let db = CollectionsDb::new(platform.db.clone(), platform.clock.clone());
    let stores = Stores::new(&db);
    Collections {
        db,
        stores,
        catalog: LocalCatalog::new(platform.db.clone()),
        jobs: JobQueue::new(platform.db.clone(), platform.clock.clone()),
        spotify_settings: platform.settings.live(),
        listenbrainz_settings: platform.settings.live(),
    }
}

impl Collections {
    /// The collections state over these stores.
    pub fn wired(&self) -> CollectionsState {
        CollectionsState::over(
            self.db.clone(),
            self.stores.clone(),
            self.catalog.clone(),
            self.jobs.clone(),
            self.spotify_settings.clone(),
            self.listenbrainz_settings.clone(),
        )
    }
}

/// Download readiness for a rig with no download system: no source is on.
pub struct NoDownloadSource;

impl DownloadReadiness for NoDownloadSource {
    fn can_acquire(&self) -> bool {
        false
    }
}

/// The connection resolver the app builds: the per-user rows in the
/// platform's database, sealed with its key, over the admin's server
/// settings. plex.tv is not reached: a Plex link stored without a server
/// token uses its account token.
pub fn remotes_resolver(
    platform: &Platform,
) -> droppedneedle_media::remotes::connections::ConnectionResolver {
    droppedneedle_media::remotes::connections::ConnectionResolver::over(
        platform,
        Arc::new(NoPlexTokens),
    )
}

/// A Plex server-token lookup that never answers, as if plex.tv were
/// down: the resolver keeps the account token and stores nothing.
pub struct NoPlexTokens;

impl droppedneedle_media::remotes::connections::PlexServerTokens for NoPlexTokens {
    fn server_token<'a>(
        &'a self,
        _server: &'a droppedneedle_media::remotes::connections::ServerSettings,
        _auth_token: &'a str,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> droppedneedle_media::remotes::source::BoxFuture<
        'a,
        Result<Option<String>, droppedneedle_media::remotes::source::AdapterError>,
    > {
        Box::pin(async {
            Err(
                droppedneedle_media::remotes::source::AdapterError::Transport(
                    "plex.tv is not reached in this rig".to_owned(),
                ),
            )
        })
    }
}

/// The jobs bundle's media inputs for a rig with no media bundle: a fresh
/// presence registry over the platform's event hub and the app's resolver.
pub fn media_jobs(platform: &Platform) -> droppedneedle_media::remotes::presence_feed::MediaJobs {
    droppedneedle_media::remotes::presence_feed::MediaJobs::new(
        droppedneedle_media::playback::presence::PresenceRegistry::new(
            platform.events.clone(),
            platform.clock.clone(),
        ),
        Arc::new(remotes_resolver(platform)),
        platform.http.shared().clone(),
        droppedneedle_media::remotes::warmup::MbidIndex::default(),
    )
}

/// The production media bundle over `platform`, with no ffmpeg: files read
/// through `library`, remote playlist imports landing in `catalog_setup`'
/// collections and the personal mix granted through `acquire`, playback
/// through `playback`, the store `catalog_setup` was built with. Its
/// workers are not started.
pub fn media_at(
    platform: &Platform,
    users: UsersDeps,
    library: &LibrarySetup,
    catalog_setup: &CatalogSetup,
    acquire: &AcquireSetup,
    playback: Arc<droppedneedle_media::playback::sqlite::PlaybackStore>,
) -> droppedneedle_media::MediaSetup {
    let outbound = super::closed_outbound();
    let providers = Providers::build(
        platform,
        outbound.providers(),
        droppedneedle_kernel::db::cache::CacheDb::scratch(),
    );
    let (media, _workers) = droppedneedle_media::MediaSetup::build(
        platform,
        users,
        library.core.root_source(),
        Arc::new(
            droppedneedle_catalog::collections::remote_import::PlaylistImportSink::new(
                catalog_setup.collections.clone(),
            ),
        ),
        idle_host(platform, library.core.clone()),
        droppedneedle_media::MediaSetup::remotes(platform, providers.plextv.clone()),
        None,
        &providers,
        Arc::new(droppedneedle_acquire::requests::mix::MixGrantHooks::new(
            acquire.mixer.clone(),
            acquire.spotify_sync.store().clone(),
        )),
        Arc::new(droppedneedle_media::playback::listening_routes::NoTimezoneHooks),
        playback,
        platform.clock.clone(),
        super::history_store(platform),
    )
    .expect("media bundle builds");
    media
}

/// A library with nothing identified: a precache run over it walks no
/// artist and no album and finishes at once.
pub struct NothingToWarm;

impl droppedneedle_kernel::jobs::precache_phases::PrecacheSources for NothingToWarm {
    fn tuning(&self) -> droppedneedle_kernel::jobs::precache_phases::PrecacheTuning {
        droppedneedle_kernel::jobs::precache_phases::PrecacheTuning::default()
    }

    fn library(
        &self,
    ) -> droppedneedle_kernel::jobs::BoxFuture<
        '_,
        Result<droppedneedle_kernel::jobs::precache_phases::PrecacheLibrary, String>,
    > {
        Box::pin(async { Ok(Default::default()) })
    }

    fn artist_cached<'a>(
        &'a self,
        _artist: &'a droppedneedle_kernel::jobs::precache_phases::LibraryArtist,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn warm_artist<'a>(
        &'a self,
        _artist: &'a droppedneedle_kernel::jobs::precache_phases::LibraryArtist,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn discovery_cached<'a>(
        &'a self,
        _user_id: &'a str,
        _artist_mbid: &'a str,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn warm_discovery<'a>(
        &'a self,
        _user_id: &'a str,
        _artist_mbid: &'a str,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn album_cached<'a>(
        &'a self,
        _album: &'a droppedneedle_kernel::jobs::precache_phases::LibraryAlbum,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn warm_album<'a>(
        &'a self,
        _album: &'a droppedneedle_kernel::jobs::precache_phases::LibraryAlbum,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn audiodb_artist_cached<'a>(
        &'a self,
        _artist: &'a droppedneedle_kernel::jobs::precache_phases::LibraryArtist,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn warm_audiodb_artist<'a>(
        &'a self,
        _artist: &'a droppedneedle_kernel::jobs::precache_phases::LibraryArtist,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn uncached_audiodb_albums<'a>(
        &'a self,
        _albums: &'a [droppedneedle_kernel::jobs::precache_phases::LibraryAlbum],
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, Vec<usize>> {
        Box::pin(async { Vec::new() })
    }

    fn warm_audiodb_album<'a>(
        &'a self,
        _album: &'a droppedneedle_kernel::jobs::precache_phases::LibraryAlbum,
    ) -> droppedneedle_kernel::jobs::BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// The jobs bundle over `platform` as the app builds it, with `sources`
/// behind library precache: the concerts sweep and the media feeds over
/// closed addresses, a fresh jobs table, and no loop started.
pub fn jobs_at(
    platform: &Platform,
    checkpoint: droppedneedle_kernel::db::CheckpointService,
    sources: Arc<dyn droppedneedle_kernel::jobs::precache_phases::PrecacheSources>,
    scans: droppedneedle::bootstrap::jobs::ScansEnded,
) -> droppedneedle::bootstrap::jobs::JobsSetup {
    let providers = Providers::build(
        platform,
        super::closed_outbound().providers(),
        droppedneedle_kernel::db::cache::CacheDb::scratch(),
    );
    droppedneedle::bootstrap::jobs::JobsSetup::build(
        platform,
        quiet_loops(
            checkpoint,
            media_jobs(platform),
            droppedneedle_catalog::concerts::ConcertsSetup::from_platform(platform, &providers)
                .sweep(),
            sources,
        ),
        droppedneedle::bootstrap::jobs::QueueSetup::new(platform),
        scans,
        droppedneedle_kernel::jobs::queue::Handlers::default(),
    )
}

/// The loops' backends with no personal mix and no discover warm pass.
pub fn quiet_loops(
    checkpoint: droppedneedle_kernel::db::CheckpointService,
    media: droppedneedle_media::remotes::presence_feed::MediaJobs,
    watcher: droppedneedle_catalog::concerts::ConcertsSweep,
    precache_sources: Arc<dyn droppedneedle_kernel::jobs::precache_phases::PrecacheSources>,
) -> droppedneedle::bootstrap::jobs::LoopBackends {
    droppedneedle::bootstrap::jobs::LoopBackends {
        checkpoint,
        media,
        watcher,
        precache_sources,
        mixer: Arc::new(NoMixer),
        demand: Arc::new(droppedneedle_kernel::test_support::NoDemand),
    }
}

/// A personal-mix refresh that rebuilds nothing.
pub struct NoMixer;

impl droppedneedle_kernel::jobs::personal_mix::PersonalMixer for NoMixer {
    fn run_for_all_users(&self) -> droppedneedle_kernel::jobs::BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// The cover and artist image cache under the platform's cache folder,
/// with the platform's fixed bound, or 500 MiB where it sets none.
pub fn covers_at(platform: &Platform) -> droppedneedle_catalog::artwork::cache::ArtworkCache {
    droppedneedle_catalog::artwork::cache::ArtworkCache::new(
        platform.config.cache_dir.join("covers"),
        platform
            .config
            .cover_cache_max_bytes
            .unwrap_or(500 * 1024 * 1024),
        platform.clock.clone(),
    )
}

/// The settings bundle over `platform` as the app builds it, with `probes`
/// behind the Verify routes and Deemix's Test built as acquisition's wiring
/// builds it, on a Deemix session of its own. Its save effects never run,
/// the outside addresses are closed, and the recycle bin check sees no
/// download folders.
pub fn settings_at(
    platform: &Platform,
    probes: Arc<dyn droppedneedle::settings::verify::VerifyProbes>,
) -> droppedneedle::settings::wiring::SettingsSetup {
    use droppedneedle::settings::effects::{Effects, LiveSaveEffects};
    let store = platform.settings.clone();
    let (effects, _) = Effects::new(
        store.clone(),
        Arc::new(LiveSaveEffects::new(
            Arc::new(droppedneedle_kernel::test_support::NoopKick),
            Arc::new(|| {}),
            Arc::new(|| {}),
            platform.events.clone(),
            store.live(),
            store.live(),
            Arc::new(|| Box::pin(async {})),
            Arc::new(|| Box::pin(async {})),
        )),
    );
    droppedneedle::settings::wiring::SettingsSetup::build(
        platform,
        effects,
        &super::closed_outbound(),
        Arc::new(
            droppedneedle_library::management::settings::service::LibraryManagementService::with_library(
                store.clone(),
                platform.db.clone(),
                platform.clock.clone(),
            ),
        ),
        probes,
        droppedneedle_library::publish::bin::BinSource::new(
            platform.db.clone(),
            platform.clock.clone(),
            store.live(),
            store.live(),
            Arc::new(|| Some(Vec::new())),
        ),
        droppedneedle::appearance::store::AppearanceStore::new(
            platform.db.clone(),
            platform.clock.clone(),
            platform.ids.clone(),
        ),
        droppedneedle_acquire::wiring::DeemixWiring::build(
            platform,
            Arc::new(tokio::sync::watch::Sender::new(0)),
        )
        .checks()
        .clone(),
        queue_app_lists_at(platform),
    )
}

/// A section switches save's Discover app playlists' refresh, queued on
/// the platform's jobs table as Discover's `Due::queue_now` queues it,
/// where nothing runs it.
pub fn queue_app_lists_at(
    platform: &Platform,
) -> droppedneedle::settings::section_prefs::QueueAppLists {
    let queue = JobQueue::new(platform.db.clone(), platform.clock.clone());
    Arc::new(move |tx, user_id| {
        queue.enqueue(
            tx,
            droppedneedle_catalog::discover::engine::app_lists::KIND,
            user_id,
            &(),
        )?;
        Ok(())
    })
}

/// [`settings_at`] with the live probes over closed providers, for rigs
/// that verify nothing.
pub fn settings_closed(platform: &Platform) -> droppedneedle::settings::wiring::SettingsSetup {
    settings_at(
        platform,
        Arc::new(droppedneedle::settings::verify::LiveProbes::new(
            platform.http.same_host_redirects().clone(),
            platform.http.no_redirect().clone(),
            platform.http.public_no_redirect().clone(),
            &Providers::closed(),
            droppedneedle_auth::federated::settings::InstallIds::new(platform.settings.clone()),
            platform.clock.clone(),
        )),
    )
}

/// A plugin host that launches nothing, on a platform of its own over
/// `db`'s database and folder, for rigs that build acquisition by hand.
pub async fn idle_host_over(db: &droppedneedle_acquire::db::AcquireDb) -> Arc<PluginHost> {
    let platform = platform_over(db).await;
    let queue = droppedneedle_kernel::jobs::queue::JobQueue::new(
        platform.db.clone(),
        platform.clock.clone(),
    );
    idle_host(&platform, super::library::library_core(&platform, queue))
}

/// The requests state of a production acquisition bundle over `db`'s
/// database and folder, on a platform and library of their own, for rigs
/// that swap in their own dispatch or quota:
/// `RequestsState { dispatch, ..requests_over(&db).await }`.
pub async fn requests_over(
    db: &droppedneedle_acquire::db::AcquireDb,
) -> droppedneedle_acquire::requests::RequestsState {
    let platform = platform_over(db).await;
    let (library, _) = super::library::library_at(&platform);
    acquire_at(
        &platform,
        super::auth::AuthRig::on(&platform).deps,
        &library,
        &collections_at(&platform).stores,
    )
    .requests
}

async fn platform_over(db: &droppedneedle_acquire::db::AcquireDb) -> Platform {
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    super::TestPlatform::on(db.db(), &dir).build().await
}

/// One library folder a hand-built stream gateway serves, on a platform
/// of its own: each file put in it is a catalog track whose id is the
/// file's name, so a local stream of that key reads it.
pub struct StreamFolder {
    platform: Platform,
    music: super::ScratchDir,
    _runtime: droppedneedle_kernel::db::DbRuntime,
    _scratch: super::ScratchDir,
}

impl StreamFolder {
    /// An empty folder tagged `tag`.
    pub async fn new(tag: &str) -> Self {
        let scratch = super::ScratchDir::new(&format!("stream-{tag}"));
        let runtime = super::scratch_runtime(&scratch.join("app.db")).await;
        let platform = super::TestPlatform::on(runtime.db(), &scratch)
            .build()
            .await;
        runtime.exec(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('artist-stream', 'Artist', 'artist', 'group', 0, 0)",
            [],
        );
        runtime.exec(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('album-stream', 'root-stream', 'group-stream', 'Stream', 'stream', \
             'artist-stream', 'manual', 0, 0)",
            [],
        );
        Self {
            platform,
            music: super::ScratchDir::new(&format!("stream-{tag}-music")),
            _runtime: runtime,
            _scratch: scratch,
        }
    }

    /// The folder.
    pub fn path(&self) -> &std::path::Path {
        &self.music
    }

    /// The underlying test platform (database, settings, clock, HTTP factory).
    pub fn platform(&self) -> &Platform {
        &self.platform
    }

    /// Write `name` with `bytes` into the folder and index it as track
    /// `name`, its format read from the extension.
    pub fn put(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.music.join(name), bytes).expect("track file writes");
        self.index(name);
    }

    /// Index `name` in the folder as track `name`, whatever is at that
    /// path.
    pub fn index(&self, name: &str) {
        let format = name.rsplit_once('.').map_or("", |(_, ext)| ext);
        self.platform.db.exec(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             file_format, availability, ingest_source, imported_at, membership_source) \
             VALUES (?1, 'album-stream', 'root-stream', ?2, ?1, ?1, 0, 0, 's', ?1, ?1, \
             'Artist', 'artist', 'Stream', 'stream', ?3, 'indexed', 'scan', 0, 'manual')",
            rusqlite::params![
                name,
                self.music.join(name).to_string_lossy().into_owned(),
                format
            ],
        );
    }

    /// Turn "On-the-fly transcoding" on or off in the `connect_apps`
    /// section the gateways read.
    pub async fn set_transcoding(&self, enabled: bool) {
        use droppedneedle_kernel::runtime_config::sections::ConnectApps;
        self.platform
            .settings
            .save(ConnectApps {
                transcoding_enabled: enabled,
                ..ConnectApps::default()
            })
            .await
            .expect("connect_apps saves");
    }

    /// A gateway over the folder's catalog and folder, a plugin host that
    /// launches nothing and the platform's `connect_apps` section, reading
    /// remote keys through `remote` and transcoding through `transcoder`.
    pub fn gateway<R, T>(
        &self,
        remote: R,
        transcoder: T,
        ffmpeg_present: bool,
    ) -> droppedneedle_media::stream::gateway::Gateway<R, T> {
        use droppedneedle_library::scan::coordinator::SharedResolver;
        use droppedneedle_library::scan::models::EffectivePolicy;
        use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
        use droppedneedle_media::stream::gateway::{Gateway, PluginStreams};

        let roots = SharedResolver::new(RootRegistry::new(
            vec![LibraryRoot::new(
                "root-stream",
                self.music.to_path_buf(),
                EffectivePolicy::Automatic,
            )],
            true,
            "rev-stream",
        ));
        let queue = JobQueue::new(self.platform.db.clone(), self.platform.clock.clone());
        Gateway::new(
            LibraryFiles::new(self.platform.db.clone(), self.platform.clock.clone(), roots),
            PluginStreams {
                host: idle_host(
                    &self.platform,
                    super::library::library_core(&self.platform, queue),
                ),
                no_redirect: self.platform.http.public_direct_no_redirect().clone(),
                spool_dir: self.platform.config.temp_dir.clone(),
            },
            remote,
            transcoder,
            self.platform.settings.live(),
            ffmpeg_present,
        )
    }
}
