//! Compat bundle: what both protocols call plus the mounted
//! routers.
//!
//! [`CompatSetup`] is the one `AppState` field compat adds. It binds auth
//! to the app-password store ([`CompatPasswords`]), the library to the
//! v3 catalog and the shared collections ([`CompatLibrary`]), queues and
//! bookmarks to SQLite, playback to the reporting services and streaming to
//! the stream engine. Settings (kill switches, names, transcode policy)
//! are read per request ([`LiveSettings`]). Both protocols register through
//! the kernel's compat mount, which records their path templates for case
//! fixing, and serve outside the `/api` session gate with the shared layers
//! (CORS, limits).
//!
//! Stream leases count against the authenticated caller on both protocols.

use std::sync::Arc;

use axum::Router;
use axum::middleware::{from_fn, from_fn_with_state};

use crate::audio::GatewayAudio;
use crate::http::{CompatLimits, SubsonicState, limits_layer, subsonic_routes};
use crate::jam_guests::{JamGuests, guest_headers_layer, public_routes as jam_guest_routes};
use crate::jellyfin::ids::{JellyfinIds, RESOLVE_WAIT};
use crate::jellyfin::library::{CatalogIds, JellyfinLibrary};
use crate::jellyfin::{JellyfinState, routes as jellyfin_routes};
use crate::library::CompatLibrary;
use crate::my_shares::ShareLinks;
use crate::play_queue::PlayQueueRoutes;
use crate::playback::CompatPlayback;
use crate::queues::CompatQueues;
use crate::settings::LiveSettings;
use crate::shared::address::ListenerConfig;
use crate::speakers::SpeakerService;
use crate::speakers::media_routes as speaker_media_routes;
use crate::speakers::sonos_cloud::{CloudSonosTransport, cloud_queue as speaker_cloud_queue};
use crate::speakers::sonos_local::{
    LocalSonosTransport, poller as speaker_poller,
    soap::{LanOnlyPort1400, SoapClient},
};
use crate::subsonic::principal::SubsonicVerifier;
use crate::subsonic::store::SubsonicStore;
use crate::user_settings::UserSettings;
use droppedneedle_auth::compat_auth::prod::CompatPasswords;
use droppedneedle_auth::users::UsersDeps;
use droppedneedle_catalog::wiring::CatalogSetup;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::events::EventHub;
use droppedneedle_kernel::jobs::{AlreadyRunning, Supervisor};
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::secret_sections::SonosSettings;
use droppedneedle_kernel::runtime_config::{Crypto, Live};
use droppedneedle_library::scans::Scans;
use droppedneedle_library::sound::SoundAnalysis;
use droppedneedle_media::MediaEngine;
use droppedneedle_media::playback::PlaybackDeps;
use droppedneedle_media::stream::local_files::LibraryFiles;
use droppedneedle_media::stream::whole::WholeFiles;
use droppedneedle_providers::Providers;
use droppedneedle_providers::sonos::SonosClient;
use droppedneedle_providers::soundiiz::SoundiizClient;

/// Subsonic audio over the stream engine.
pub type CompatAudio = GatewayAudio<MediaEngine>;

/// What the compat bundle is built from.
pub struct CompatDeps {
    /// The database, for the stored Jellyfin ids.
    pub db: Db,
    /// Users and avatars.
    pub users: UsersDeps,
    /// Key for the app-password store.
    pub crypto: Arc<Crypto>,
    /// Playback reporting.
    pub playback: PlaybackDeps,
    /// The stream engine the native routes use.
    pub engine: Arc<MediaEngine>,
    /// Scan status and triggers.
    pub scan: Scans,
    /// Catalog, collections, lyrics and covers.
    pub library: CompatLibrary,
    /// Saved queues and bookmarks.
    pub queues: CompatQueues,
    /// Settings source.
    pub settings: LiveSettings,
    /// Port and trusted proxies of this server.
    pub listener: ListenerConfig,
    /// Soundiiz import links, for the share pages' "Save to" buttons.
    pub soundiiz: SoundiizClient,
    /// Disk-backed FLAC cache for remote speakers.
    pub whole_files: Arc<WholeFiles>,
    /// Verified local library file locator for remote speakers.
    pub library_files: LibraryFiles,
    /// Shared event hub for user-scoped speaker updates and user deletion.
    pub events: EventHub,
    /// Shared clock for speaker session TTLs and playback reporting.
    pub clock: Arc<dyn Clock>,
    /// Live Sonos speaker settings.
    pub sonos_settings: Live<SonosSettings>,
    /// Pre-configured Sonos UPnP SOAP client backed by `HttpClientFactory::lan_no_redirect()`.
    pub soap: SoapClient,
    /// Sonos Cloud Control + login client (paced through the providers rate table).
    pub sonos: SonosClient,
}

impl CompatDeps {
    /// Deps over the native catalog bundle, so compat shares its catalog and
    /// collections, and over the library's sound analysis; the data key, the
    /// live settings and this server's port and proxies come from
    /// `platform`, and the Soundiiz client from `providers`.
    #[allow(clippy::too_many_arguments)]
    pub fn over_reads(
        platform: &Platform,
        users: UsersDeps,
        playback: PlaybackDeps,
        engine: Arc<MediaEngine>,
        whole_files: Arc<WholeFiles>,
        library_files: LibraryFiles,
        scan: Scans,
        catalog_setup: &CatalogSetup,
        sound: SoundAnalysis,
        providers: &Providers,
    ) -> Self {
        let config = &platform.config;
        let settings = LiveSettings::from_config(&platform.settings, engine.can_transcode());
        Self {
            db: platform.db.clone(),
            users,
            crypto: platform.crypto.clone(),
            playback,
            engine,
            scan,
            library: CompatLibrary::from_catalog(catalog_setup, platform, sound),
            queues: CompatQueues::new(
                catalog_setup.collections.db.clone(),
                platform.events.clone(),
            ),
            settings,
            listener: ListenerConfig {
                port: config.port,
                trusted_proxies: config.trusted_proxies.clone(),
                base_path: config.base_path.clone(),
            },
            soundiiz: providers.soundiiz.clone(),
            whole_files,
            library_files,
            events: platform.events.clone(),
            clock: platform.clock.clone(),
            sonos_settings: platform.settings.live(),
            soap: SoapClient::from_factory(&platform.http, Arc::new(LanOnlyPort1400)),
            sonos: providers.sonos.clone(),
        }
    }
}

/// Everything `create_app` needs to mount the compat routers.
#[derive(Clone)]
pub struct CompatSetup {
    ids: JellyfinIds,
    settings: LiveSettings,
    user_settings: UserSettings,
    share_links: ShareLinks,
    play_queue: PlayQueueRoutes,
    jam_guests: JamGuests,
    speakers: SpeakerService,
    router: Router,
    templates: Arc<[&'static str]>,
}

impl CompatSetup {
    /// Build what both protocols call and mount both routers.
    pub fn build(deps: CompatDeps) -> Self {
        let user_settings = deps.library.user_settings.clone();
        let passwords = CompatPasswords::new(deps.users.clone(), Arc::clone(&deps.crypto));
        let playback = CompatPlayback::new(deps.playback);
        let store = SubsonicStore::new(
            deps.library.clone(),
            deps.queues,
            playback.clone(),
            deps.users.clone(),
            deps.scan,
            Arc::clone(&deps.crypto),
            deps.settings.clone(),
        );
        let ids = JellyfinIds::new(deps.db.clone(), Arc::clone(&deps.crypto), RESOLVE_WAIT);
        let jellyfin = JellyfinState::new(
            passwords.clone(),
            JellyfinLibrary::new(deps.library.clone()),
            GatewayAudio::new(Arc::clone(&deps.engine)),
            playback.clone(),
            CatalogIds::new(ids.clone(), deps.library.catalog.clone()),
            deps.settings.clone(),
            deps.listener.clone(),
        );
        let verifier = SubsonicVerifier::new(passwords.clone(), deps.users.clone());
        // Rate limits key the client behind these proxies (`TRUSTED_PROXY_IPS`).
        let limits = CompatLimits::new(passwords, deps.settings.clone())
            .with_trusted_proxies(deps.listener.trusted_proxies.clone());
        let audio = CompatAudio::new(deps.engine);
        let jam_guests = JamGuests::new(
            deps.library.jams.clone(),
            Arc::clone(&deps.crypto),
            deps.settings.clone(),
            deps.listener.clone(),
        );
        let local_sonos = LocalSonosTransport::new(
            deps.soap,
            deps.sonos_settings.clone(),
            Arc::clone(&deps.whole_files),
            deps.library_files.clone(),
            Vec::new(),
            true,
        );
        let cloud_sonos = CloudSonosTransport::new(
            deps.sonos,
            deps.sonos_settings.clone(),
            Arc::clone(&deps.crypto),
            deps.db.clone(),
            deps.clock.clone(),
        );
        let speakers = SpeakerService::new(
            local_sonos,
            cloud_sonos,
            deps.sonos_settings,
            deps.users,
            deps.library.clone(),
            deps.library_files,
            deps.whole_files,
            playback,
            deps.events,
            deps.clock,
            deps.listener.clone(),
            deps.settings.clone(),
        );
        let (router, templates) = Self::assemble(
            &verifier,
            &store,
            &audio,
            &deps.settings,
            &jellyfin,
            &jam_guests,
            &speakers,
            &limits,
            &deps.listener,
            &deps.soundiiz,
        );
        let share_links =
            ShareLinks::new(store.clone(), deps.settings.clone(), deps.listener.clone());
        let play_queue = PlayQueueRoutes::new(store.clone(), deps.library.clone());
        Self {
            ids,
            settings: deps.settings,
            user_settings,
            share_links,
            play_queue,
            jam_guests,
            speakers,
            router,
            templates,
        }
    }

    /// Start compat's loops ([`crate::LOOPS`]) on `supervisor`: the fill of
    /// the stored Jellyfin ids and the remote speaker session poller.
    pub fn start_loops(&self, supervisor: &Supervisor) -> Result<(), AlreadyRunning> {
        self.ids.start(supervisor, self.settings.clone())?;
        let speakers = self.speakers.clone();
        supervisor.one_shot(speaker_poller::JOB_NAME, move |ctx| async move {
            speaker_poller::run(speakers, ctx.token().clone()).await;
            Ok(())
        })
    }

    /// Each person's choices for their apps, for the route that saves them.
    pub fn user_settings(&self) -> UserSettings {
        self.user_settings.clone()
    }

    /// The web app's share links, for their routes.
    pub fn share_links(&self) -> ShareLinks {
        self.share_links.clone()
    }

    /// The web player's side of the saved play queue, for its routes.
    pub fn play_queue(&self) -> PlayQueueRoutes {
        self.play_queue.clone()
    }

    /// A Jam's guest link routes for the host.
    pub fn jam_guests(&self) -> JamGuests {
        self.jam_guests.clone()
    }

    /// Remote speaker playback service (Sonos LAN and future transports).
    pub fn speakers(&self) -> SpeakerService {
        self.speakers.clone()
    }

    /// The stored Jellyfin ids, for a caller that waits for the fill.
    pub fn jellyfin_ids(&self) -> &JellyfinIds {
        &self.ids
    }

    /// The mounted compat routers with the shared layers, ready to merge
    /// outside the `/api` session gate. The app answers preflights with
    /// [`preflight`](crate::http::preflight) and fixes path case with
    /// [`canonicalize_case`](crate::http::canonicalize_case) first.
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    /// The path template of every compat route, in registration order, for
    /// [`canonicalize_case`](crate::http::canonicalize_case).
    pub fn templates(&self) -> Arc<[&'static str]> {
        Arc::clone(&self.templates)
    }

    /// The compat answer to a 5xx on `path`, with the Subsonic settings
    /// read now. See [`server_error_response`](crate::http::server_error_response).
    pub fn server_error(
        &self,
        path: &str,
        head_only: bool,
        raw_query: Option<&str>,
        status: axum::http::StatusCode,
        retry_after: Option<axum::http::HeaderValue>,
    ) -> axum::response::Response {
        crate::http::server_error_response(
            path,
            head_only,
            raw_query,
            status,
            retry_after,
            &self.settings.subsonic(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        verifier: &SubsonicVerifier,
        store: &SubsonicStore,
        audio: &CompatAudio,
        settings: &LiveSettings,
        jellyfin: &JellyfinState,
        jam_guests: &JamGuests,
        speakers: &SpeakerService,
        limits: &CompatLimits,
        listener: &ListenerConfig,
        soundiiz: &SoundiizClient,
    ) -> (Router, Arc<[&'static str]>) {
        let (subsonic, mut templates) = subsonic_routes(SubsonicState::new(
            verifier.clone(),
            store.clone(),
            audio.clone(),
            settings.clone(),
            limits,
            listener.clone(),
            soundiiz.clone(),
        ))
        .into_parts();
        let (jellyfin, jellyfin_templates) = jellyfin_routes(jellyfin.clone()).into_parts();
        let (guests, guest_templates) = jam_guest_routes(jam_guests.clone()).into_parts();
        templates.extend(jellyfin_templates);
        templates.extend(guest_templates);
        // Speaker media routes (`/sonos/s/*`) carry their own revocable
        // session-scoped rate limits and must stay case-sensitive (omitted
        // from `templates`) and outside `limits_layer` (which is keyed for
        // Subsonic/Jellyfin/share routes).
        let (speaker_media, _speaker_templates) = speaker_media_routes::routes(speakers.clone())
            .merge(speaker_cloud_queue::routes(speakers.clone()))
            .into_parts();
        let router = Router::new()
            .merge(subsonic)
            .merge(jellyfin)
            .merge(guests.layer(from_fn(guest_headers_layer)))
            .layer(from_fn_with_state(limits.clone(), limits_layer))
            .merge(speaker_media.layer(from_fn_with_state(
                speakers.clone(),
                speaker_media_routes::rate_limit_layer,
            )));
        (router, templates.into())
    }
}
