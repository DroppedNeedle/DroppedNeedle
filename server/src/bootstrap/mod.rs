//! Composition root: one call from deployment config to a router and the
//! background work behind it.
//!
//! [`run`] takes the data lock and looks at the data folders ([`claim`]):
//! on v2 data it serves upgrade mode first (`crate::upgrade_mode`), then
//! the app once the upgrade is done. [`build`] opens the database (taking
//! a verified backup first when the schema is about to change), stamps the
//! web UI, wires every bundle, runs startup recovery, and starts the
//! background loops. [`serve`] (in `serve.rs`) owns the listener and the
//! shutdown order. `main` only parses arguments, tunes the allocator,
//! starts the runtime and hands in the stop signal.

pub mod data_dirs;
pub mod jobs;
pub mod key_check;
mod outbound;
pub mod platform;
mod serve;
mod setup_code;
pub mod upgrade_progress;

use droppedneedle_kernel::problems_ring::RecentProblems;
use std::{fmt::Display, future::Future, sync::Arc, time::Duration};

use axum::Router;
use futures_util::FutureExt as _;
use thiserror::Error;
use tokio::net::TcpListener;

pub use outbound::{Outbound, Port};
pub use platform::{Opened, open_platform};
pub use serve::{Background, ServeError, Stopped, bind, serve};

use data_dirs::{BootRefusal, DataDirs, Layout};
use jobs::JobsSetup;

use crate::{
    AppState,
    admin::AdminSetup,
    app::create_app_with_web,
    appearance::store::AppearanceStore,
    cards::wiring::CardsSetup,
    layouts::wiring::LayoutsSetup,
    settings::{
        effects::{Effects, LiveSaveEffects},
        wiring::SettingsSetup,
    },
    upgrade_mode::{Ended, ToolCommand},
    web::{WebError, WebUi},
};
use droppedneedle_acquire::{
    AcquireSetup,
    library_removal::{self, AcquireAlbumCleanup},
    wiring::{AcquirePorts, AcquireStores},
};
use droppedneedle_auth::{
    federated::{MediaLinks, settings::InstallIds},
    prod::ProdAuth,
    session::one_time_code::OneTimeCode,
    wiring::AuthSetup,
};
use droppedneedle_catalog::{
    artwork::ArtworkService,
    collections::{
        CollectionsState, db::CollectionsDb, remote_import::PlaylistImportSink, store::Stores,
    },
    enrichment::{library::LiveEnrichment, live::production_enrichment},
    lyrics::OnlineLyrics,
    metadata::{
        Catalog, PageSources,
        library::LocalCatalog,
        plugin_sources::{PluginDetailsSource, PluginPurchaseLinks},
        upstream::{LiveCatalogSettings, Upstream},
    },
    wiring::{CatalogInputs, CatalogPorts, CatalogSetup, collections_follows},
};
use droppedneedle_compat::{CompatSetup, setup::CompatDeps};
use droppedneedle_kernel::{
    config::AppConfig,
    db::{
        BOOT_WAIT,
        datalock::{DataLock, DataLockError},
        error::DbError,
    },
    http_client::HttpClientError,
    jobs::queue::Handlers,
    platform::Platform,
    runtime_config::crypto::CryptoError,
};
use droppedneedle_library::wiring::{LibraryServices, LibrarySetup};
use droppedneedle_media::history::{HistoryParts, HistoryStore};
use droppedneedle_media::playback::listening::ListeningStore;
use droppedneedle_media::playback::presence;
use droppedneedle_media::playback::sqlite::PlaybackStore;
use droppedneedle_media::{
    MediaSetup,
    remotes::{
        connections::{ConnectionLinks, SignInLinks},
        plex::ConfiguredPlexServer,
    },
    stream::local_files::LibraryFiles,
};
use droppedneedle_plugins::wiring::PluginsSetup;
use droppedneedle_providers::Providers;
use droppedneedle_providers::youtube::QUOTA_FILE_NAME;

/// Why the server could not boot.
#[derive(Debug, Error)]
pub enum BootError {
    /// The outbound HTTP clients could not be built.
    #[error(transparent)]
    Http(#[from] HttpClientError),
    /// The database failed a boot check, its backup or its migration.
    #[error("database: {0}")]
    Database(#[from] DbError),
    /// The web UI could not be stamped with the base path.
    #[error(transparent)]
    Web(#[from] WebError),
    /// The data-encryption key could not be loaded or created.
    #[error("encryption key: {0}")]
    Key(#[from] CryptoError),
    /// The offline tool holds the database.
    #[error("data lock: {0}")]
    DataLock(#[from] DataLockError),
    /// The data directory is not a v3 one: v2 data, or an upgrade that
    /// stopped halfway.
    #[error(transparent)]
    DataDir(#[from] BootRefusal),
    /// The settings could not be opened.
    #[error("settings: {0}")]
    Settings(#[from] droppedneedle_kernel::runtime_config::ConfigError),
    /// One bundle failed to wire or recover.
    #[error("{stage}: {message}")]
    Stage {
        /// Which part of the boot failed.
        stage: &'static str,
        /// Its error, as text.
        message: String,
    },
}

fn stage(stage: &'static str) -> impl FnOnce(String) -> BootError {
    move |message| BootError::Stage { stage, message }
}

/// The first pause before a boot step runs again on a busy database. Each
/// later pause doubles, up to [`LONGEST_BOOT_PAUSE`].
const FIRST_BOOT_PAUSE: Duration = Duration::from_millis(250);
/// The longest pause between two runs of a boot step.
const LONGEST_BOOT_PAUSE: Duration = Duration::from_secs(5);

/// Run one boot step, and run it again while it fails because the database
/// is busy, for up to [`BOOT_WAIT`]. Boot serves nothing yet, so a slow or
/// swapping disk is waited out rather than refused, as the migration
/// connection is. Any other failure, or a busy one past the wait, stops at
/// once with `stage` named. The step must be safe to run again.
pub async fn wait_out_busy<T, E, F, Fut>(
    stage: &'static str,
    is_busy: fn(&E) -> bool,
    mut step: F,
) -> Result<T, BootError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: Display,
{
    let deadline = tokio::time::Instant::now() + BOOT_WAIT;
    let mut pause = FIRST_BOOT_PAUSE;
    loop {
        let error = match step().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !is_busy(&error) || left.is_zero() {
            return Err(BootError::Stage {
                stage,
                message: error.to_string(),
            });
        }
        let wait = pause.min(left);
        tracing::warn!(
            stage,
            %error,
            wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
            "database busy during boot; trying the step again"
        );
        tokio::time::sleep(wait).await;
        pause = (pause * 2).min(LONGEST_BOOT_PAUSE);
    }
}

/// The media links a Plex or Jellyfin sign-in saves, written to the
/// per-user connections table (the rows the remotes routes read) in the
/// platform's database. It only stores links and reads no remote server.
pub fn sign_in_links(platform: &Platform) -> MediaLinks {
    MediaLinks::new(Arc::new(SignInLinks::new(ConnectionLinks::over(platform))))
}

/// What [`build_with`] hands back. Every background loop stops on the one
/// stop [`serve`] gives at shutdown.
pub struct Built {
    /// The app, ready to serve.
    pub router: Router,
    /// The dependencies the router serves from, boxed because they are over
    /// 30 KB and every future holding a [`Built`] would carry them.
    pub state: Box<AppState>,
    /// The background work, for [`serve`] to stop.
    pub background: Background,
}

/// What the data folders let a server start as.
pub enum Claimed {
    /// An empty or v3 folder: the app, under both of a server's locks.
    App(DataLock),
    /// A v2 folder, or one an upgrade left halfway: upgrade mode, under the
    /// server lock alone, so the upgrade it runs can take the folder.
    Upgrade {
        /// The server lock.
        lock: DataLock,
        /// An upgrade started here and did not finish.
        interrupted: bool,
    },
}

/// Take the data lock and look at the data folders, before anything else
/// touches them: a v2 folder never gains a v3 key, database or settings
/// file. The shared lock is held while they are looked at, so an upgrade or
/// import running now stops the start rather than moving files under the
/// look. A folder that is neither v2 nor v3, or one a restore left
/// unfinished, is refused.
pub async fn claim(config: &AppConfig) -> Result<Claimed, BootError> {
    let server = DataLock::server_only(&config.library_db_path)?;
    let shared = DataLock::shared(&config.library_db_path)?;
    let dirs = DataDirs::from_config(config);
    let layout = tokio::task::spawn_blocking(move || {
        data_dirs::refuse_unfinished_restore(&dirs.db_path).map(|()| data_dirs::detect(&dirs))
    })
    .await
    .map_err(|error| BootError::Stage {
        stage: "data directory check",
        message: error.to_string(),
    })??;
    match layout {
        Layout::Empty | Layout::V3 => Ok(Claimed::App(server.joined(shared))),
        Layout::V2 | Layout::Interrupted => {
            drop(shared);
            Ok(Claimed::Upgrade {
                lock: server,
                interrupted: layout == Layout::Interrupted,
            })
        }
        Layout::Unknown(reason) => Err(BootRefusal::Unknown(reason).into()),
    }
}

/// Serve `config`'s data folders on `listener` until `signal`: the app, or
/// on v2 data the upgrade page first and then, once the upgrade is done and
/// continued, the app in this same process on this same listener.
pub async fn run(
    listener: TcpListener,
    config: AppConfig,
    outbound: Outbound,
    tool: ToolCommand,
    recent: RecentProblems,
    signal: impl Future<Output = ()> + Send + 'static,
) -> Result<Stopped, BootError> {
    // One signal for both servers, so a stop between them is not lost.
    let signal = signal.boxed().shared();
    let (listener, lock, code) = match claim(&config).await? {
        Claimed::App(lock) => (listener, lock, None),
        Claimed::Upgrade { lock, interrupted } => {
            match crate::upgrade_mode::serve(
                listener,
                &config,
                lock,
                interrupted,
                tool,
                signal.clone(),
            )
            .await?
            {
                Ended::Stopped(stopped) => return Ok(stopped),
                Ended::Continued {
                    listener,
                    lock,
                    code,
                } => (listener, lock, Some(code)),
            }
        }
    };
    // Boxed: the wiring's future is over 40 KB, which this one and every
    // future awaiting it would carry.
    let built = Box::pin(build_on(config, outbound, lock, code, recent)).await?;
    Ok(serve(listener, built.router, built.background, signal).await)
}

/// Build the production graph against the real outside services and start
/// its background work. A v2 folder, or one an upgrade left halfway, is
/// refused: only [`run`] serves upgrade mode.
pub async fn build(config: AppConfig) -> Result<(Router, Background), BootError> {
    let built = build_with(config, Outbound::live()).await?;
    Ok((built.router, built.background))
}

/// Build the production graph and start its background work, reaching
/// every outside service with an address fixed in code at the one
/// `outbound` gives. A v2 folder, or one an upgrade left halfway, is
/// refused. Its recent problems ring is a new one that no subscriber
/// feeds: a test that wants it filled installs its layer.
pub async fn build_with(config: AppConfig, outbound: Outbound) -> Result<Built, BootError> {
    let lock = match claim(&config).await? {
        Claimed::App(lock) => lock,
        Claimed::Upgrade {
            interrupted: false, ..
        } => return Err(BootRefusal::V2.into()),
        Claimed::Upgrade {
            interrupted: true, ..
        } => return Err(BootRefusal::Interrupted.into()),
    };
    Box::pin(build_on(
        config,
        outbound,
        lock,
        None,
        RecentProblems::new(),
    ))
    .await
}

/// [`build_with`] under `data_lock`, both of a server's locks. `setup_seed`
/// is upgrade mode's unused sign-in code, which first-admin setup asks for
/// when it needs a code at all. `recent` is the ring the log's subscriber
/// feeds, which the admin's recent problems read.
pub(crate) async fn build_on(
    config: AppConfig,
    outbound: Outbound,
    data_lock: DataLock,
    setup_seed: Option<OneTimeCode>,
    recent: RecentProblems,
) -> Result<Built, BootError> {
    // The key, the database, the supervisor, the settings and the one
    // event hub: every bundle below publishes into it from the moment it
    // is built, and the revision loops feed it after each commit.
    let Opened {
        platform,
        runtime,
        cache_db,
        web,
        data_lock,
    } = open_platform(config, data_lock).await?;
    let p = &platform;
    let (db, config_store, config, http) = (&p.db, &p.settings, &p.config, &p.http);
    let (crypto, supervisor, events) = (&p.crypto, &p.supervisor, &p.events);
    // The jobs table areas enqueue through; its kinds' runners start with
    // the other loops.
    let queues = jobs::QueueSetup::new(p);
    // Pages queue the background warm of their covers and artist images.
    let cover_warm =
        droppedneedle_catalog::artwork::warm::CoverWarm::new(db.clone(), queues.queue().clone());

    // The one listening store: discovery, wrapped, the Weekly Mix,
    // playback reporting and the listening settings all hold it.
    let listening = ListeningStore::new(db.clone(), crypto.clone(), p.clock.clone());
    // The one playback store: media reports and scrobbles through it,
    // Discover's forget removes how a person's plays ended through it, and
    // library continuations/removals keep playback event track ids current.
    let playback = Arc::new(PlaybackStore::new(
        db.clone(),
        p.ids.clone(),
        listening.clone(),
        queues.queue().clone(),
    ));

    // The library's write side (the publish cell, its roots and leases):
    // the library and plugin library writes share it, so it is built
    // before the plugin host.
    let library_core = droppedneedle_library::wiring::LibraryCore::build(
        p,
        queues.queue().clone(),
        droppedneedle_acquire::wiring::recycle_guard(
            &p.settings,
            p.config.imports_dir(),
            p.config.slskd_downloads_path.clone(),
            p.config.plugins_dir(),
        ),
        playback.clone(),
    )
    .map_err(stage("library setup"))?;
    // The plugin host exists early so playback, acquisition and streaming
    // can hold it; no plugin starts until `PluginsSetup::build` loads it.
    let plugin_ticks = droppedneedle_plugins::wiring::tick_store(p);
    let plugin_host =
        droppedneedle_plugins::wiring::new_host(p, &plugin_ticks, library_core.clone());
    // Shared provider deps first: auth links Last.fm accounts, signs in
    // with Plex and OIDC and screens passwords through their one client
    // each, and the catalog enrichment pair paces through these
    // same limiters, so production holds one limiter set. The answer cache
    // stays shared with the admin stats and clear routes.
    let providers = Arc::new(Providers::build(p, outbound.providers(), cache_db.clone()));
    let prod_auth = ProdAuth::new(p);
    let setup_code = setup_code::setup_code(config, &prod_auth.users, setup_seed).await?;
    let auth = AuthSetup::build(
        p,
        prod_auth,
        &providers,
        Arc::new(ConfiguredPlexServer::new(
            http.same_host_redirects().clone(),
            config_store.live(),
            InstallIds::new(config_store.clone()),
        )),
        sign_in_links(p),
        setup_code,
    );
    // Discover's kept facts and its count of background reads, which a
    // person's ListenBrainz history reads, Discover, catalog, compat and
    // Weekly Mix all draw on through one shared instance.
    let kept_facts = Arc::new(droppedneedle_catalog::discover::facts::KeptFacts::new(
        db.clone(),
        p.clock.clone(),
    ));
    // The one listening history store: uploads land through the media
    // routes, a link imports through ListenBrainz's export, its jobs read
    // them in and keep them current, and Discover's forget removes them.
    let history = Arc::new(HistoryStore::new(
        p,
        HistoryParts {
            jobs: queues.queue().clone(),
            job_clock: queues.clock(),
            listening: listening.clone(),
            listenbrainz: providers.listenbrainz.clone(),
            budget: Arc::clone(&kept_facts) as Arc<dyn droppedneedle_media::history::ReadBudget>,
        },
    ));
    // Read live so turning ListenBrainz or lyrics on or off takes effect
    // at once.
    let lyrics = OnlineLyrics::new(&providers, config_store.live());
    let enrichment = production_enrichment(
        &providers,
        config_store.live(),
        listening.clone(),
        lyrics.clone(),
    );
    let catalog_inputs = CatalogInputs {
        covers_dir: config.cache_dir.join("covers"),
        cover_cache_max_bytes: config.cover_cache_max_bytes,
        http: http.same_host_redirects().clone(),
        providers: providers.clone(),
        listening: listening.clone(),
        youtube_quota_path: config.cache_dir.join(QUOTA_FILE_NAME),
        discover_warmer: config.discover_warmer,
    };
    // The one local catalog: the catalog pages, the library reads,
    // collections' ratings and the player apps all read through it.
    let local = LocalCatalog::new(db.clone());
    let collections_db = CollectionsDb::new(db.clone(), p.clock.clone());
    let collections = Stores::new(&collections_db);
    let collections_state = CollectionsState::over(
        collections_db,
        collections.clone(),
        local.clone(),
        queues.queue().clone(),
        config_store.live(),
        config_store.live(),
    );
    // The artist and album pages, with the follow state, plugin purchase
    // links and details. The artwork service names artist images through
    // it, and the library plans covers through that service.
    let catalog = Catalog::new(
        Upstream::new(
            providers.clone(),
            Arc::new(LiveCatalogSettings::new(config_store)),
            listening.clone(),
        ),
        local,
        PageSources {
            follows: collections_follows(&collections_state),
            purchase_links: Arc::new(PluginPurchaseLinks(plugin_host.clone())),
            details: Arc::new(PluginDetailsSource(plugin_host.clone())),
            cover_warm: cover_warm.clone(),
            facts: (*kept_facts).clone(),
        },
    );
    let artwork = droppedneedle_catalog::wiring::artwork(p, &catalog_inputs, catalog.clone());
    let covers = artwork.cache().clone();
    let cover_warm_jobs = Arc::new(droppedneedle_catalog::artwork::warm::CoverWarmJobs::new(
        artwork.clone(),
    ));
    // Outbound notifications bundle built before AcquireStores so the
    // transactional sink is constructor-injected without late-binding slots.
    let notifications = crate::notifications::wiring::NotificationsSetup::build(
        p,
        queues.queue().clone(),
        queues.clock(),
    );
    notifications.init_mask().await;
    // Flow outcomes (fulfilled requests among them) go to plugins and the
    // event stream.
    let acquire_stores = AcquireStores::open(
        p,
        Arc::new(droppedneedle_acquire::plugin_events::FlowTicks::new(
            plugin_host.clone(),
            p.events.clone(),
        )),
        notifications.sink(),
    );
    let album_cleanup = Arc::new(AcquireAlbumCleanup::new(&acquire_stores));
    // Read live, so a source switch in Settings reaches the long-lived
    // clients without a restart.
    let mb_source = providers.musicbrainz.live_source(config_store.live());
    let scans = jobs::ScansEnded::default();
    let library = LibrarySetup::build(
        p,
        providers.clone(),
        mb_source.clone(),
        queues.queue().clone(),
        outbound.library(&providers, mb_source.clone(), p.clock.clone()),
        library_ports(
            p,
            &providers,
            &artwork,
            &scans,
            lyrics,
            library_core,
            listening.clone(),
        ),
    )
    .map_err(stage("library setup"))?;
    let library_services = LibraryServices::build(&library);
    let acquire = AcquireSetup::build(
        p,
        auth.users.clone(),
        acquire_stores,
        acquire_ports(
            &library_services,
            &providers,
            mb_source,
            &plugin_host,
            &collections,
            listening.clone(),
            catalog.clone(),
            Arc::clone(&kept_facts),
        ),
        queues.queue().clone(),
    )
    .map_err(stage("acquire setup"))?;
    // The one connection resolver every remote read goes through, so the
    // reads people trigger share one bound per source.
    let remotes = MediaSetup::remotes(p, providers.plextv.clone());
    let catalog_setup = CatalogSetup::build(
        p,
        auth.users.clone(),
        catalog_inputs,
        enrichment,
        CatalogPorts {
            remotes: remotes.clone(),
            collections: collections_state,
            catalog,
            artwork,
            library_files: LibraryFiles::new(
                db.clone(),
                p.clock.clone(),
                library.core.root_source(),
            ),
            download_readiness: Arc::new(acquire.readiness.clone()),
            cover_warm,
            jobs: queues.queue().clone(),
            playback: playback.clone(),
            history: history.clone(),
            sound: library.sound.search().clone(),
            facts: kept_facts,
        },
    );
    // Your Weekly Mix: one builder behind the refresh route, the daily
    // loop and the listening-settings toggle.
    let mix_hooks = Arc::new(droppedneedle_acquire::requests::mix::MixGrantHooks::new(
        acquire.mixer.clone(),
        acquire.spotify_sync.store().clone(),
    ));
    let timezone_hooks = Arc::new(DiscoverTimezoneHooks(catalog_setup.discover.due.clone()));
    let (media, media_workers) = MediaSetup::build(
        p,
        auth.users.clone(),
        library.core.root_source(),
        // Remote playlist imports land in the user's playlists.
        Arc::new(PlaylistImportSink::new(catalog_setup.collections.clone())),
        plugin_host.clone(),
        remotes,
        outbound.ffmpeg.clone(),
        &providers,
        mix_hooks.clone(),
        timezone_hooks,
        playback,
        queues.clock(),
        history,
    )
    .map_err(stage("media setup"))?;
    // Startup recovery before serving traffic. Re-running after a clean
    // shutdown is a no-op: nothing destructive repeats.
    run_startup_recovery(&acquire, &library_services).await?;
    media.whole_files.ensure_initialized().await;
    let compat = CompatSetup::build(CompatDeps::over_reads(
        p,
        auth.users.clone(),
        media.playback.clone(),
        media.stream.engine.clone(),
        media.whole_files.clone(),
        media.library_files.clone(),
        library.scans.clone(),
        &catalog_setup,
        library.sound.clone(),
        &providers,
    ));
    let concerts = droppedneedle_catalog::concerts::ConcertsSetup::from_platform(p, &providers);
    let precache_sources = jobs::catalog_precache(&catalog_setup, config_store);
    let handlers = build_job_handlers(
        p,
        &media,
        &library,
        &catalog_setup,
        &acquire,
        &notifications,
        cover_warm_jobs,
        album_cleanup,
    );
    let jobs = JobsSetup::build(
        p,
        jobs::LoopBackends {
            checkpoint: runtime.checkpoint().clone(),
            media: media.jobs(p),
            watcher: concerts.sweep(),
            precache_sources,
            mixer: mix_hooks,
            demand: Arc::new(droppedneedle_catalog::discover::demand::ContentDemand(
                catalog_setup.discover.content.clone(),
            )),
        },
        queues,
        scans.clone(),
        handlers,
    );
    let appearance = AppearanceStore::new(db.clone(), p.clock.clone(), p.ids.clone());
    let disk = crate::admin::disk::disk_watch(p);
    let admin = AdminSetup::new(
        auth.users.clone(),
        acquire.requests.quota.clone(),
        providers.clone(),
        db.clone(),
        runtime.backups().clone(),
        runtime.checkpoint().clone(),
        supervisor.clone(),
        jobs.precache_trigger(),
        covers,
        media.whole_files.clone(),
        appearance.clone(),
        disk.clone(),
        recent,
    );
    let settings = build_settings_and_effects(
        p,
        supervisor,
        &outbound,
        &library,
        &providers,
        &catalog_setup,
        &acquire,
        &compat,
        &jobs,
        appearance,
    );
    let plugins = PluginsSetup::build(p, plugin_host, plugin_ticks, providers.github_repos.clone());
    plugins.sync_ticks().await;

    // Attribution and scrobble drains: they deliver what is queued and end
    // on the stop, or once the app drops its queue handles.
    supervisor
        .one_shot(droppedneedle_media::MEDIA_WORKERS, move |ctx| async move {
            media_workers.run(ctx.token().clone()).await;
            Ok(())
        })
        .map_err(|error| stage("media workers")(error.to_string()))?;
    let live = media.playback.presence.clone();
    let live_sessions = media.playback.sessions.clone();
    supervisor
        .one_shot(presence::JOB_NAME, move |ctx| async move {
            live.run(live_sessions, ctx.token().clone()).await;
            Ok(())
        })
        .map_err(|error| stage("now playing list")(error.to_string()))?;

    let grace = config.shutdown_grace;
    // Every publishing bundle took the hub when it was built, so what the
    // loops started above (plugin sync, settings effects, media drains)
    // and the ones started below publish reaches open streams.
    let setup = Arc::new(crate::setup::SetupFinder::new(
        http.lan_probe().clone(),
        outbound.setup_candidates.clone(),
        outbound.setup_mounts.clone(),
        acquire.setup_folders.clone(),
        db.clone(),
        config_store.live(),
    ));
    let layouts = LayoutsSetup::build(p);
    let cards = CardsSetup::build(p);
    let state = AppState::new(
        p.ids.clone(),
        config.clone(),
        auth,
        catalog_setup,
        media,
        acquire,
        library_services,
        compat,
        admin,
        settings,
        layouts,
        cards,
        notifications,
        setup,
        jobs.clone(),
        plugins,
        concerts,
        events.clone(),
    );
    spawn_background_loops(p, supervisor, &state, &jobs, &providers, &runtime, disk)?;

    let router = create_app_with_web(state.clone(), web);
    Ok(Built {
        router,
        state: Box::new(state),
        background: Background::new(
            grace,
            supervisor.clone(),
            events.clone(),
            runtime,
            cache_db,
            data_lock,
        ),
    })
}

async fn run_startup_recovery(
    acquire: &AcquireSetup,
    library_services: &LibraryServices,
) -> Result<(), BootError> {
    let recovery = wait_out_busy(
        "acquire recovery",
        droppedneedle_acquire::wiring::RecoveryError::is_busy,
        || acquire.run_recovery(),
    )
    .await?;
    tracing::info!(
        redispatched = recovery.redispatched,
        resumed = recovery.resumed,
        restarted = recovery.restarted,
        "acquire recovery complete"
    );
    // Publish journal reconciliation; scan recovery runs when the scan
    // supervisor starts.
    let library_recovery = library_services.run_recovery().await;
    tracing::info!(
        publish_bundles = library_recovery.publish_recoveries.len(),
        "library recovery complete"
    );
    // Durable quota overrides back into the live ledger. A failure warns
    // instead of stopping the boot; the admin can re-save.
    match wait_out_busy(
        "quota overrides",
        |error: &DbError| matches!(error, DbError::Busy { .. }),
        || acquire.requests.quota.reload_overrides(),
    )
    .await
    {
        Ok(loaded) => tracing::info!(loaded, "quota overrides reloaded"),
        Err(error) => tracing::warn!(%error, "quota overrides failed to reload; defaults apply"),
    }
    Ok(())
}

/// Every durable job kind that can be enqueued, so none waits with nothing to
/// run it.
#[allow(clippy::too_many_arguments)]
fn build_job_handlers(
    p: &Platform,
    media: &MediaSetup,
    library: &LibrarySetup,
    catalog_setup: &CatalogSetup,
    acquire: &AcquireSetup,
    notifications: &crate::notifications::wiring::NotificationsSetup,
    cover_warm_jobs: Arc<droppedneedle_catalog::artwork::warm::CoverWarmJobs>,
    album_cleanup: Arc<AcquireAlbumCleanup>,
) -> Handlers {
    let (notify_spec, notify_handler) = notifications.job_handler();
    media
        .scrobble_jobs()
        .into_iter()
        .chain(media.history_jobs())
        .fold(Handlers::default(), |handlers, (spec, handler)| {
            handlers.with(spec, handler)
        })
        .with(
            droppedneedle_media::remotes::refresh::SPEC,
            Arc::new(droppedneedle_media::remotes::refresh::RefreshJobs::new(
                media.remotes.service.resolver().clone(),
                p.http.same_host_redirects().clone(),
                p.settings.live(),
            )),
        )
        .with(
            droppedneedle_library::contrib::worker::SPEC,
            library.contrib_worker.handler(),
        )
        .with(
            droppedneedle_library::removal::recycle_bin::SPEC,
            droppedneedle_library::removal::recycle_bin::handler(&library.publishing),
        )
        .with(droppedneedle_catalog::artwork::warm::SPEC, cover_warm_jobs)
        .with(
            droppedneedle_catalog::discover::record::outcomes::SPEC,
            Arc::new(
                droppedneedle_catalog::discover::record::outcomes::OutcomeJobs::new(
                    p.db.clone(),
                    p.clock.clone(),
                ),
            ),
        )
        .with(
            droppedneedle_catalog::discover::facts::job::SPEC,
            catalog_setup.discover.facts.clone(),
        )
        .with(
            droppedneedle_catalog::discover::listening::fresh::SPEC,
            catalog_setup.discover.fresh.clone(),
        )
        .with(
            droppedneedle_catalog::discover::engine::jobs::SPEC,
            catalog_setup.discover.taste.clone(),
        )
        .with(
            droppedneedle_catalog::discover::engine::pool::SPEC,
            catalog_setup.discover.pool.clone(),
        )
        .with(
            droppedneedle_catalog::discover::engine::weekly::SPEC,
            catalog_setup.discover.weekly.clone(),
        )
        .with(
            droppedneedle_catalog::discover::mixes::SPEC,
            catalog_setup.discover.mixes.clone(),
        )
        .with(
            droppedneedle_catalog::discover::engine::app_lists::SPEC,
            catalog_setup.discover.app_lists.clone(),
        )
        .with(
            droppedneedle_acquire::imports::jobs::SPEC,
            acquire.spotify_import_jobs.clone(),
        )
        .with(
            droppedneedle_acquire::spotify_sync::SPEC,
            acquire.spotify_sync_jobs.clone(),
        )
        .with(
            droppedneedle_catalog::collections::identify_job::SPEC,
            acquire.playlist_identify_jobs.clone(),
        )
        .with(
            droppedneedle_acquire::playlist_requests::tracks::SPEC,
            acquire.playlist_request_tracks_jobs.clone(),
        )
        .with(
            droppedneedle_acquire::held::bulk_job::SPEC,
            acquire.held_bulk_jobs.clone(),
        )
        .with(
            droppedneedle_acquire::requests::missing_tracks::SPEC,
            acquire.missing_tracks_jobs.clone(),
        )
        .with(
            droppedneedle_catalog::collections::rotation::job::SPEC,
            droppedneedle_catalog::collections::rotation::job::RefreshJobs::new(
                catalog_setup.collections.clone(),
            ),
        )
        .with(
            droppedneedle_catalog::collections::rating_sharing::job::SPEC,
            droppedneedle_catalog::collections::rating_sharing::job::ShareJobs::new(
                catalog_setup.collections.clone(),
            ),
        )
        .with(library_removal::SPEC, album_cleanup)
        .with(notify_spec, notify_handler)
}

#[allow(clippy::too_many_arguments)]
fn build_settings_and_effects(
    p: &Platform,
    supervisor: &droppedneedle_kernel::jobs::Supervisor,
    outbound: &Outbound,
    library: &LibrarySetup,
    providers: &Arc<Providers>,
    catalog_setup: &CatalogSetup,
    acquire: &AcquireSetup,
    compat: &CompatSetup,
    jobs: &JobsSetup,
    appearance: AppearanceStore,
) -> SettingsSetup {
    let download_worker = acquire.worker.clone();
    let roots_library = library.scans.clone();
    let sound_due = catalog_setup.discover.due.clone();
    let speakers = compat.speakers();
    // Each section's declared effects run after every committed change to
    // it, whoever saved it; settings routes wait for them before answering.
    let (effects, effects_runner) = Effects::new(
        p.settings.clone(),
        Arc::new(LiveSaveEffects::new(
            jobs.events_kick(),
            Arc::new(move || download_worker.wake()),
            Arc::new(move || roots_library.roots_saved()),
            p.events.clone(),
            p.settings.live(),
            p.settings.live(),
            Arc::new(move || {
                let due = sound_due.clone();
                Box::pin(async move {
                    due.nudge_app_lists_for_sound_change().await;
                })
            }),
            Arc::new(move || {
                let speakers = speakers.clone();
                Box::pin(async move {
                    speakers.on_settings_changed().await;
                })
            }),
        )),
    );
    if supervisor
        .one_shot("settings_effects", move |ctx| async move {
            effects_runner.run(ctx.token().clone()).await;
            Ok(())
        })
        .is_err()
    {
        tracing::warn!("the settings effects loop was already running");
    }
    SettingsSetup::build(
        p,
        effects,
        outbound,
        library.management_settings.clone(),
        SettingsSetup::live_probes(p, providers),
        library.bins.clone(),
        appearance,
        acquire.deemix.clone(),
        crate::settings::section_prefs::queue_through(catalog_setup.discover.due.clone()),
    )
}

fn spawn_background_loops(
    p: &Platform,
    supervisor: &droppedneedle_kernel::jobs::Supervisor,
    state: &AppState,
    jobs: &JobsSetup,
    providers: &Arc<Providers>,
    runtime: &droppedneedle_kernel::db::DbRuntime,
    disk: droppedneedle_kernel::disk::DiskWatch,
) -> Result<(), BootError> {
    state
        .acquire
        .spawn_loops(supervisor)
        .map_err(|error| stage("acquire loops")(error.to_string()))?;
    state
        .library_services
        .start_loops(supervisor)
        .map_err(|error| stage("library loops")(error.to_string()))?;
    state
        .compat
        .start_loops(supervisor)
        .map_err(|error| stage("compat loops")(error.to_string()))?;
    state
        .catalog
        .start_loops(supervisor)
        .map_err(|error| stage("catalog loops")(error.to_string()))?;
    // `activity.changed` and `downloads.changed` for every open stream.
    droppedneedle_kernel::events::revisions::start(supervisor, p.events.clone(), p.db.clone())
        .map_err(|error| stage("event loops")(error.to_string()))?;
    droppedneedle_kernel::events::downloads::start(supervisor, p.events.clone(), p.db.clone())
        .map_err(|error| stage("event loops")(error.to_string()))?;
    jobs.spawn_loops().map_err(stage("jobs loops"))?;
    jobs::spawn_provider_cache_sweep(supervisor, providers.cache.clone()).map_err(|_| {
        stage("jobs loops")("the provider cache sweep is already running".to_owned())
    })?;
    jobs::spawn_sound_analysis(
        supervisor,
        &state.library_services,
        state.media.transcodes_running(),
    )
    .map_err(|_| stage("library loops")("the sound analysis loop is already running".to_owned()))?;
    crate::admin::backups::NightlyBackup::new(runtime.backups().clone(), p)
        .spawn_on(supervisor)
        .map_err(|_| stage("jobs loops")("the nightly backup is already running".to_owned()))?;
    disk.spawn_on(supervisor)
        .map_err(|_| stage("jobs loops")("the disk watch is already running".to_owned()))?;
    Ok(())
}

/// What the library calls outside itself. Completed scans refresh the library's
/// images, as v2 did after a sync. Library Management plans genres, lyrics
/// and covers through the same clients, online lyrics and artwork cache the
/// pages use, and AcoustID ids on identification's shared rate limit.
#[allow(clippy::too_many_arguments)]
fn library_ports(
    p: &Platform,
    providers: &Arc<Providers>,
    artwork: &ArtworkService,
    scans: &jobs::ScansEnded,
    lyrics: OnlineLyrics,
    core: droppedneedle_library::wiring::LibraryCore,
    listening: ListeningStore,
) -> droppedneedle_library::wiring::LibraryPorts {
    let enrichment = LiveEnrichment::new(
        Upstream::new(
            providers.clone(),
            Arc::new(LiveCatalogSettings::new(&p.settings)),
            listening,
        ),
        artwork.clone(),
        lyrics,
        providers.acoustid.clone(),
        p.settings.live(),
    );
    let scans = scans.clone();
    droppedneedle_library::wiring::LibraryPorts {
        enrichment: Arc::new(enrichment),
        scan_completed: Arc::new(move || scans.bump()),
        core,
    }
}

/// What acquisition calls outside itself. Finished downloads land through
/// the library's import seam, and "get missing tracks" asks the library
/// which tracks the chosen edition lacks. Release polls and album lookups
/// pace through the shared limiters. Plugins act as download sources, feed
/// usenet and hear acquisition events.
#[allow(clippy::too_many_arguments)]
fn acquire_ports(
    library: &LibraryServices,
    providers: &Arc<Providers>,
    mb_source: droppedneedle_providers::musicbrainz::LiveSource,
    plugin_host: &Arc<droppedneedle_plugins::host::PluginHost>,
    collections: &Stores,
    listening: ListeningStore,
    catalog: Catalog,
    facts: Arc<droppedneedle_catalog::discover::facts::KeptFacts>,
) -> AcquirePorts {
    AcquirePorts {
        library: Arc::new(
            droppedneedle_acquire::landing::library::LibraryLanding::new(
                &library.setup,
                library.setup.imports.releases.clone(),
            ),
        ),
        edition_plans: Arc::new(library.operations.clone()),
        album_lookup: Arc::new(droppedneedle_acquire::target::lookup::live_albums(
            providers,
            mb_source.clone(),
        )),
        release_poll: Arc::new(droppedneedle_acquire::search::live_release_poll(
            providers, mb_source,
        )),
        catalog,
        plugins: plugin_host.clone(),
        collections: collections.clone(),
        providers: providers.clone(),
        albums: library.mutations.clone(),
        listening,
        facts,
    }
}

/// Stamp the shipped web UI into the cache, off the async workers.
async fn prepare_web(config: &AppConfig) -> Result<Option<WebUi>, BootError> {
    let template = config.static_dir.clone();
    let served = config.served_static_dir();
    let base_path = config.base_path.clone();
    let prepared =
        tokio::task::spawn_blocking(move || WebUi::prepare(&template, &served, &base_path))
            .await
            .map_err(|error| BootError::Stage {
                stage: "web UI",
                message: error.to_string(),
            })??;
    match &prepared {
        Some(web) => tracing::info!(root = %web.root().display(), "serving the web UI"),
        None => tracing::warn!(
            build = %config.static_dir.display(),
            "no web UI build found; serving the API only"
        ),
    }
    Ok(prepared)
}

/// Triggers a `discover.mixes` rebuild when a user's stored timezone changes.
struct DiscoverTimezoneHooks(Arc<droppedneedle_catalog::discover::due::Due>);

impl droppedneedle_media::playback::listening_routes::TimezoneHooks for DiscoverTimezoneHooks {
    fn on_timezone_change<'a>(
        &'a self,
        user_id: &'a str,
    ) -> droppedneedle_media::playback::listening::BoxFuture<'a, ()> {
        Box::pin(async move {
            self.0.nudge_mixes(user_id).await;
        })
    }
}
