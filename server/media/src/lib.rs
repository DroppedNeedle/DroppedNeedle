//! Media bundle: remote sources, stream gateway, playback reporting.
//!
//! [`MediaSetup`] is the single bundle `create_app` mounts [`routes`] over,
//! all of them in the user group inside the session gate. Remote
//! connections and Navidrome folder preferences are SQLite rows; the admin
//! servers are read from the config store on every call. Playback catalog,
//! history, listening preferences, links and display names read the
//! database through the one playback store. Remote attribution and
//! now-playing reports drain through [`MediaWorkers`], one job on the loop
//! supervisor. Scrobbles wait as jobs on the jobs table; their handlers are
//! [`MediaSetup::scrobble_jobs`], registered by the builder. Admin-listed
//! ListenBrainz-compatible scrobble servers live in [`scrobblers`], isolated
//! from the official services. A person's ListenBrainz history, imported from
//! an export file or through ListenBrainz's export and kept current with
//! their link, is kept by the one [`history::HistoryStore`] and read in by
//! its job kinds.

pub mod history;
pub mod playback;
pub mod remotes;
pub mod scrobblers;
pub mod stream;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::FromRef;

use crate::history::HistoryStore;
use crate::history::import::{self as history_import, ImportJobs};
use crate::history::sync::{self as history_sync, SyncJobs};
use crate::playback::PlaybackDeps;
use crate::playback::forwarding::{Courier, NowPlayingSender, NowPlayingWorker, ScrobbleJobs};
use crate::playback::listening_routes::{ListeningDeps, MixGrants, TimezoneHooks};
use crate::playback::presence::{self, PresenceRegistry};
use crate::playback::report::ScrobbleDedup;
use crate::playback::reports::{ReportQueue, run_report_worker};
use crate::playback::sessions::SessionStore;
use crate::playback::sqlite::PlaybackStore;
use crate::remotes::connections::ConnectionResolver;
use crate::remotes::folders::SqliteFolderStore;
use crate::remotes::handlers::RemotesDeps;
use crate::remotes::plex::PlexTokenProbe;
use crate::remotes::presence_feed::MediaJobs;
use crate::remotes::reader::RemotesRemoteReader;
use crate::remotes::service::RemotesService;
use crate::remotes::source::ImportSink;
use crate::remotes::warmup::{self, MbidIndex};
use crate::scrobblers::client::ScrobblerClient;
use crate::scrobblers::courier::ServerCourier;
use crate::scrobblers::routes::ScrobblersDeps;
use crate::scrobblers::store::ScrobblerStore;
use crate::stream::download::DownloadState;
use crate::stream::gateway::{Gateway, PluginStreams};
use crate::stream::leases::TranscodeGate;
use crate::stream::local_files::LibraryFiles;
use crate::stream::routes::StreamState;
use crate::stream::transcode::{FfmpegTranscoder, OutFormat, ProcessSpawner, TranscodeSettings};
use crate::stream::whole::WholeFiles;
use droppedneedle_auth::users::UsersDeps;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::jobs::queue::{JobHandler, KindSpec};
use droppedneedle_kernel::mount::Routes;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{AudioFormat, ConnectApps};

/// Production stream engine: gateway over stored-connection remote reads
/// and ffmpeg transcodes behind the shared transcode gate.
pub type MediaEngine = Gateway<RemotesRemoteReader, FfmpegTranscoder<ProcessSpawner>>;

/// Everything `create_app` needs to mount the remote-source, stream and
/// playback routes, built once.
#[derive(Clone)]
pub struct MediaSetup {
    /// Remote-source route deps.
    pub remotes: RemotesDeps,
    /// Stream-gateway state over the production engine.
    pub stream: StreamState<MediaEngine>,
    /// Local file downloads (track files and album archives).
    pub download: DownloadState,
    /// Playback-reporting deps over the one playback store.
    pub playback: PlaybackDeps,
    /// Listening-settings route deps.
    pub listening: ListeningDeps,
    /// Each person's imported listening history.
    pub history: Arc<HistoryStore>,
    /// The scrobble job handlers, one per service.
    scrobble_jobs: Vec<(KindSpec, Arc<dyn JobHandler>)>,
    /// Admin-listed scrobble server routes.
    scrobblers: ScrobblersDeps,
    /// The ffmpeg jobs' gate, for how many run now.
    transcodes: Arc<TranscodeGate>,
    /// Disk-backed FLAC cache for remote speakers (`<cache_dir>/speaker-audio`).
    pub whole_files: Arc<WholeFiles>,
    /// Verified local library file locator shared with remote speaker delivery.
    pub library_files: LibraryFiles,
}

/// The media drains' name on the supervisor.
pub const MEDIA_WORKERS: &str = "media-workers";

/// Every always-on media loop, by name.
pub const LOOPS: &[&str] = &[
    MEDIA_WORKERS,
    presence::JOB_NAME,
    warmup::JELLYFIN_JOB,
    warmup::NAVIDROME_JOB,
    warmup::PLEX_JOB,
];

/// The media background drains: remote attribution and now-playing
/// reports, one [`MEDIA_WORKERS`] job on the supervisor. Attribution ends
/// on the stop after delivering what was queued, or once every queue handle
/// in the app drops; now-playing reports still waiting at the stop are
/// dropped, as a late one would be wrong.
pub struct MediaWorkers {
    reports: tokio::sync::mpsc::Receiver<crate::playback::reports::QueuedReport>,
    http: reqwest::Client,
    resolver: Arc<ConnectionResolver>,
    clock: Arc<dyn Clock>,
    now_playing: NowPlayingWorker,
    playback: Arc<PlaybackStore>,
}

/// First wait after boot before pruning old playback events, and the daily
/// cadence between subsequent sweeps.
const PLAYBACK_EVENTS_RETENTION_FIRST: std::time::Duration =
    std::time::Duration::from_secs(15 * 60);
const PLAYBACK_EVENTS_RETENTION_EVERY: std::time::Duration =
    std::time::Duration::from_secs(24 * 3_600);

impl MediaWorkers {
    /// Drain attribution, now-playing reports, and daily playback-event
    /// retention until `stop` is cancelled.
    pub async fn run(self, stop: CancellationToken) {
        let retention_clock = Arc::clone(&self.clock);
        let retention_store = Arc::clone(&self.playback);
        let retention_stop = stop.clone();
        tokio::join!(
            run_report_worker(
                self.reports,
                self.http,
                self.resolver,
                self.clock,
                stop.clone(),
            ),
            self.now_playing.run(stop),
            run_playback_event_retention(retention_store, retention_clock, retention_stop),
        );
    }
}

async fn run_playback_event_retention(
    playback: Arc<PlaybackStore>,
    clock: Arc<dyn Clock>,
    stop: CancellationToken,
) {
    tokio::select! {
        () = stop.cancelled() => return,
        () = tokio::time::sleep(PLAYBACK_EVENTS_RETENTION_FIRST) => {}
    }
    loop {
        match playback.prune_old_events(clock.now_ms()).await {
            Ok(pruned) if pruned > 0 => {
                tracing::info!(pruned, "pruned old playback events");
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "playback event retention sweep failed");
            }
        }
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(PLAYBACK_EVENTS_RETENTION_EVERY) => {}
        }
    }
}

impl MediaSetup {
    /// The app's one connection resolver, over `platform`, looking up
    /// missing Plex server tokens through the one plex.tv client
    /// `plextv`. Every remote read shares it, so they share its per-source
    /// read bound.
    pub fn remotes(
        platform: &Platform,
        plextv: droppedneedle_providers::plextv::PlexTvClient,
    ) -> Arc<ConnectionResolver> {
        Arc::new(ConnectionResolver::over(
            platform,
            Arc::new(PlexTokenProbe::new(
                platform.http.same_host_redirects().clone(),
                plextv,
            )),
        ))
    }

    /// Build the production bundle over `platform`. Its database backs the
    /// connection and folder rows, and the playback stores open their own
    /// connections on its file; its settings hand out live handles on the
    /// admin's server settings, the download access and the transcode
    /// policy (read per stream); its data key seals linked credentials;
    /// its event hub carries the now-playing snapshots.
    /// `library_roots` plus the catalog turn local stream keys and
    /// download ids (track ids) into files under the live library roots;
    /// `imports` is where remote playlist imports land; `plugins` hears
    /// accepted plays and serves `streaming_source` plugin streams;
    /// `remotes` is the app's one connection resolver (see
    /// [`MediaSetup::remotes`]); `ffmpeg` is the program transcodes
    /// run, and with none the server streams every file as it is;
    /// scrobbles and now-playing reports go through the one ListenBrainz
    /// client and the one Last.fm client of `providers`, and that
    /// ListenBrainz client checks a link before it is stored; `mix` is the
    /// personal-mix standing grant the listening settings report and feed;
    /// `store` is the app's one playback store, whose listening store
    /// reporting reads and the listening settings save through, and whose
    /// jobs queue scrobbles wait on; `jobs_clock` measures their window;
    /// `history` is the app's one listening history store, whose uploads
    /// the listening routes take.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        platform: &Platform,
        users: UsersDeps,
        library_roots: droppedneedle_library::scan::coordinator::SharedResolver,
        imports: Arc<dyn ImportSink>,
        plugins: Arc<droppedneedle_plugins::host::PluginHost>,
        remotes: Arc<ConnectionResolver>,
        ffmpeg: Option<PathBuf>,
        providers: &droppedneedle_providers::Providers,
        mix: Arc<dyn MixGrants>,
        timezone_hooks: Arc<dyn TimezoneHooks>,
        store: Arc<PlaybackStore>,
        jobs_clock: Arc<dyn Clock>,
        history: Arc<HistoryStore>,
    ) -> Result<(Self, MediaWorkers), String> {
        let (db, app_config, config) = (&platform.db, &platform.config, &*platform.settings);
        let http_factory = &platform.http;
        // A media server token rides in a header or the query, so its
        // clients follow a redirect only on the same host.
        let http = http_factory.same_host_redirects().clone();
        crate::stream::plugin_url::sweep_stale_spools(&app_config.temp_dir);
        let library = LibraryFiles::new(db.clone(), platform.clock.clone(), library_roots);
        let download = DownloadState::new(library.clone(), config.live());
        let library_files = library.clone();
        let resolver = remotes;
        let service = RemotesService::new(
            http.clone(),
            resolver.clone(),
            Arc::new(SqliteFolderStore::new(db.clone(), platform.clock.clone())),
            imports,
            MbidIndex::default(),
            platform.clock.clone(),
        );
        let remotes = RemotesDeps { service };
        let reader = RemotesRemoteReader::with_resolver(
            http_factory.remote_audio().clone(),
            resolver.clone(),
        );
        // Without an ffmpeg every plan lands direct, so the spawner's path
        // is never run.
        let spawner =
            ProcessSpawner::with_path(ffmpeg.clone().unwrap_or_else(|| PathBuf::from("ffmpeg")));
        let transcodes = Arc::new(TranscodeGate::new());
        let whole_files = Arc::new(WholeFiles::new(
            app_config.cache_dir.join("speaker-audio"),
            ffmpeg.clone(),
            transcodes.clone(),
        ));
        let transcoder = FfmpegTranscoder::new(spawner, transcodes.clone());
        let gateway = Gateway::new(
            library,
            PluginStreams {
                host: plugins.clone(),
                no_redirect: http_factory.public_direct_no_redirect().clone(),
                spool_dir: app_config.temp_dir.clone(),
            },
            reader,
            transcoder,
            config.live(),
            ffmpeg.is_some(),
        );
        let stream = StreamState {
            engine: Arc::new(gateway),
        };
        let (queue, rx) = ReportQueue::channel();
        let scrobbler_store = Arc::new(ScrobblerStore::new(
            db.clone(),
            platform.crypto.clone(),
            jobs_clock.clone(),
            platform.ids.clone(),
            store.jobs(),
        ));
        let scrobbler_client = ScrobblerClient::new(http_factory.card_feed().clone());
        let server_courier = ServerCourier::new(
            scrobbler_client.clone(),
            scrobbler_store.clone(),
            jobs_clock.clone(),
        );
        let scrobblers = ScrobblersDeps {
            store: scrobbler_store.clone(),
            client: scrobbler_client,
            courier: server_courier.clone(),
        };
        let courier = Courier::new(
            providers.listenbrainz.clone(),
            providers.lastfm.clone(),
            store.clone(),
            users.lastfm_switch.clone(),
            jobs_clock,
        );
        let (now_playing, slots) =
            NowPlayingSender::channel(store.clone(), users.lastfm_switch.clone());
        let presence = PresenceRegistry::new(platform.events.clone(), platform.clock.clone());
        let listening = ListeningDeps {
            store: store.listening().clone(),
            verifier: Arc::new(providers.listenbrainz.clone()),
            mix,
            timezone_hooks,
            presence: presence.clone(),
            history: history.clone(),
            saves: Arc::default(),
        };
        let playback = PlaybackDeps {
            store: store.clone(),
            sinks: Arc::new(now_playing),
            lastfm_switch: users.lastfm_switch.clone(),
            remotes: Arc::new(queue),
            sessions: SessionStore::new(),
            presence,
            dedup: ScrobbleDedup::new(),
            clock: platform.clock.clone(),
            events: Arc::new(crate::playback::plugin_events::PluginPlayEvents(plugins)),
        };
        let mut scrobble_jobs = ScrobbleJobs::handlers(&courier);
        scrobble_jobs.extend(ServerCourier::handlers(&server_courier));
        let worker = MediaWorkers {
            reports: rx,
            http,
            resolver,
            clock: platform.clock.clone(),
            now_playing: NowPlayingWorker::new(slots, courier.clone(), server_courier),
            playback: store,
        };
        Ok((
            Self {
                remotes,
                stream,
                download,
                playback,
                listening,
                history,
                scrobble_jobs,
                scrobblers,
                transcodes,
                whole_files,
                library_files,
            },
            worker,
        ))
    }

    /// The scrobble job kinds and their handlers, for the builder to
    /// register with the jobs table.
    pub fn scrobble_jobs(&self) -> Vec<(KindSpec, Arc<dyn JobHandler>)> {
        self.scrobble_jobs.clone()
    }

    /// The listening history import and read kinds and their handlers, for
    /// the builder to register with the jobs table.
    pub fn history_jobs(&self) -> Vec<(KindSpec, Arc<dyn JobHandler>)> {
        vec![
            (
                history_import::SPEC,
                Arc::new(ImportJobs::new(self.history.clone())),
            ),
            (
                history_sync::SPEC,
                Arc::new(SyncJobs::new(self.history.clone())),
            ),
        ]
    }

    /// How many ffmpeg transcodes run now, read each time it is called:
    /// someone is playing through one while it answers above zero.
    pub fn transcodes_running(&self) -> impl Fn() -> usize + Send + Sync + 'static {
        let gate = self.transcodes.clone();
        move || gate.active()
    }

    /// What the jobs bundle reads from media: the presence registry the
    /// playback routes write, the bundle's connection resolver and MBID
    /// index, and the platform's same-host client.
    pub fn jobs(&self, platform: &Platform) -> MediaJobs {
        MediaJobs::new(
            self.playback.presence.clone(),
            self.remotes.service.resolver().clone(),
            platform.http.same_host_redirects().clone(),
            self.remotes.service.index().clone(),
        )
    }
}

/// Every remote-source, stream, download and playback route.
pub fn routes() -> Routes<MediaSetup> {
    remotes::handlers::routes()
        .merge(stream::routes::routes())
        .merge(stream::download::routes())
        .merge(playback::routes())
        .merge(playback::listening_routes::routes())
        .merge(playback::listening_routes::history_routes())
        .merge(scrobblers::routes::routes())
}

impl FromRef<MediaSetup> for RemotesDeps {
    fn from_ref(setup: &MediaSetup) -> Self {
        setup.remotes.clone()
    }
}

impl FromRef<MediaSetup> for StreamState<MediaEngine> {
    fn from_ref(setup: &MediaSetup) -> Self {
        setup.stream.clone()
    }
}

impl FromRef<MediaSetup> for DownloadState {
    fn from_ref(setup: &MediaSetup) -> Self {
        setup.download.clone()
    }
}

impl FromRef<MediaSetup> for PlaybackDeps {
    fn from_ref(setup: &MediaSetup) -> Self {
        setup.playback.clone()
    }
}

impl FromRef<MediaSetup> for ListeningDeps {
    fn from_ref(setup: &MediaSetup) -> Self {
        setup.listening.clone()
    }
}

impl FromRef<MediaSetup> for Arc<HistoryStore> {
    fn from_ref(setup: &MediaSetup) -> Self {
        setup.history.clone()
    }
}

impl FromRef<MediaSetup> for ScrobblersDeps {
    fn from_ref(setup: &MediaSetup) -> Self {
        setup.scrobblers.clone()
    }
}

/// The transcode policy in the `connect_apps` section now, read on every
/// stream open; `None` while the section does not read, and the stream is
/// refused rather than served under the defaults.
pub(crate) fn transcode_policy(settings: &Live<ConnectApps>) -> Option<TranscodeSettings> {
    settings.read().map(|section| transcode_settings(&section))
}

/// Map the `connect_apps` section onto the transcode policy. `Flac` cannot
/// arrive here (section validation rejects it), so it falls back to Mp3.
fn transcode_settings(connect_apps: &ConnectApps) -> TranscodeSettings {
    TranscodeSettings {
        transcoding_enabled: connect_apps.transcoding_enabled,
        default_format: match connect_apps.transcode_default_format {
            AudioFormat::Opus => OutFormat::Opus,
            AudioFormat::Mp3 | AudioFormat::Flac => OutFormat::Mp3,
        },
        max_bitrate_kbps: connect_apps.transcode_max_bitrate_kbps,
    }
}
