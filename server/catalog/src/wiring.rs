//! Builds the catalog's modules into the one bundle `create_app` mounts.
//!
//! Each module owns its handlers, services and state; this file only
//! composes them. [`CatalogSetup`] holds each module's routes state. Every
//! route sits behind the session gate except the wrapped trio, which mounts
//! in its own-credential group with only its `X-Wrapped-API-Key` extractor.
//! Sessions never satisfy the wrapped routes and the wrapped key never
//! satisfies the session gate. Never move the wrapped routes to the public
//! group: public means anyone. The covers debug route mounts on its own, on
//! dev-only tooling routes (see [`crate::artwork::covers_debug`]).

use std::sync::Arc;

use droppedneedle_auth::users::UsersDeps;

use crate::{
    artwork as art, collections, discover, enrichment, jam, local, lyrics, metadata, search, sound,
    version, wrapped, year, youtube,
};

/// Everything `create_app` needs to mount the catalog routes, built once.
#[derive(Clone)]
pub struct CatalogSetup {
    /// Library catalog deps (SQLite catalog over the reader pool).
    pub local: local::LibraryDeps,
    /// Unified search deps (SQLite search over the reader pool).
    pub search: search::SearchDeps,
    /// Discover/home/queue/radio deps.
    pub discover: discover::DiscoverDeps,
    /// Collections state.
    pub collections: collections::CollectionsState,
    /// Artist and album pages.
    pub metadata: metadata::CatalogDeps,
    /// Cover art routes.
    pub covers: art::covers::CoversState,
    /// Version check routes.
    pub version: version::VersionState,
    /// Wrapped routes.
    pub wrapped: wrapped::WrappedState,
    /// The cover and artist image service behind `covers`, for the
    /// precache and the cache admin.
    pub artwork: art::ArtworkService,
    /// Saved YouTube links.
    pub youtube: youtube::YouTubeLinks,
    /// Each person's year in review.
    pub year: year::YearReviews,
    /// Queues people share.
    pub jams: jam::JamService,
    /// Sound Hub (`/api/v3/sound/*`), Similar Albums by Ear, and Queue DJs.
    pub sound: sound::SoundDeps,
}

/// What the catalog takes from the other areas, built before it.
pub struct CatalogPorts {
    /// The app's connection resolver, for the Jellyfin reads discover
    /// makes.
    pub remotes: Arc<droppedneedle_media::remotes::connections::ConnectionResolver>,
    /// Collections over the database, with acquisition's approvals.
    pub collections: collections::CollectionsState,
    /// Artist and album pages, and the MusicBrainz half of unified search.
    pub catalog: metadata::Catalog,
    /// The cover and artist image service (see [`artwork`]).
    pub artwork: art::ArtworkService,
    /// File tags and the lyrics files carry, from the library catalog and
    /// roots.
    pub library_files: droppedneedle_media::stream::local_files::LibraryFiles,
    /// Acquisition's answer on whether a download source is on.
    pub download_readiness: Arc<dyn discover::content::DownloadReadiness>,
    /// Where discover, home and genre pages queue their image warm.
    pub cover_warm: art::warm::CoverWarm,
    /// The jobs table discover queues each person's background work on.
    pub jobs: droppedneedle_kernel::jobs::queue::JobQueue,
    /// The app's one playback store, for forgetting how a person's plays
    /// ended.
    pub playback: Arc<droppedneedle_media::playback::sqlite::PlaybackStore>,
    /// The app's one listening history store, for forgetting a person's
    /// imported history.
    pub history: Arc<droppedneedle_media::history::HistoryStore>,
    /// The search over how the library's tracks sound, for radio.
    pub sound: droppedneedle_library::sound::SoundSearch,
    /// Process-wide kept facts and ListenBrainz background read budget.
    pub facts: Arc<discover::facts::KeptFacts>,
}

/// The cover and artist image service: local and Cover Art Archive art
/// through the disk cache, and artist images named by `artists` (the
/// catalog). The library plans covers through it before the bundle exists.
/// Without a fixed bound the cache is sized to the library's albums and
/// the room on the cache folder's volume.
pub fn artwork(
    platform: &droppedneedle_kernel::platform::Platform,
    inputs: &CatalogInputs,
    artists: metadata::Catalog,
) -> art::ArtworkService {
    use art::{ArtworkService, cache::ArtworkCache, local::LocalArtwork};

    let covers = inputs.covers_dir.clone();
    let clock = Arc::clone(&platform.clock);
    let cache = match inputs.cover_cache_max_bytes {
        Some(max_bytes) => ArtworkCache::new(covers, max_bytes, clock),
        None => {
            let volume = covers.parent().unwrap_or(&covers).to_owned();
            ArtworkCache::sized_to_library(
                covers,
                crate::local::store::LocalCatalog::new(platform.db.clone()),
                volume,
                clock,
            )
        }
    };
    ArtworkService::new(
        cache,
        LocalArtwork::new(platform.db.clone(), platform.config.manual_covers_dir()),
        Arc::new(inputs.providers.coverart.clone()),
        platform.settings.live(),
        Arc::new(inputs.providers.images.clone()),
        Arc::new(metadata::precache::CatalogArtistImages(artists)),
    )
}

impl CatalogSetup {
    /// Build the production bundle over `platform`: its database serves
    /// library reads, search reads and discover's
    /// writes, and its settings hand out the live handles the modules hold
    /// on their sections;
    /// `users` gives wrapped its display names and discover its Last.fm
    /// links;
    /// `inputs` carries what the version check, wrapped and discover read
    /// from the composition root; `enrichment` carries the search counts
    /// and the online lyrics; `ports` are the other areas the modules reach.
    pub fn build(
        platform: &droppedneedle_kernel::platform::Platform,
        users: UsersDeps,
        inputs: CatalogInputs,
        enrichment: enrichment::live::CatalogEnrichment,
        ports: CatalogPorts,
    ) -> Self {
        let (db, settings, ids) = (&platform.db, &*platform.settings, platform.ids.clone());
        let CatalogPorts {
            remotes,
            collections,
            catalog,
            artwork,
            library_files,
            download_readiness,
            cover_warm,
            jobs,
            playback,
            history,
            sound,
            facts,
        } = ports;
        let zone = server_zone(platform.config.timezone.as_deref());
        let discover = discover::wiring::production_deps(
            discover::wiring::DiscoverInputs {
                db: db.clone(),
                catalog: catalog.local().clone(),
                http: inputs.http.clone(),
                providers: inputs.providers.clone(),
                listening: inputs.listening.clone(),
                youtube_quota_path: inputs.youtube_quota_path.clone(),
                discover_warmer: inputs.discover_warmer,
                clock: Arc::clone(&platform.clock),
                download_readiness,
                warm: cover_warm,
                covers: artwork.cache().clone(),
                jobs,
                remotes,
                playback,
                history,
                sound: sound.clone(),
                collections: collections.clone(),
                timezone: zone.clone(),
                facts,
                events: platform.events.clone(),
            },
            settings,
        );
        let clock = Arc::clone(&platform.clock);
        let covers = art::covers::CoversState::new(Arc::new(artwork.clone()));
        let version = version::VersionState::new(Arc::new(version::GitHubReleases::new(
            inputs.providers.github.clone(),
            version::VersionInfo::new(
                platform.config.commit_tag.clone(),
                platform.config.build_date.clone(),
                platform.config.release_channel,
            ),
        )));
        let wrapped = wrapped_state(&users, settings, catalog.upstream().cache().clone(), inputs);
        let local = library_deps(
            platform,
            catalog.local().clone(),
            catalog.clone(),
            enrichment.lyrics,
            library_files,
            artwork.clone(),
            sound.clone(),
        );
        let sound_deps = sound::SoundDeps {
            db: db.clone(),
            commits: db.commits(),
            album_dr_cache: Arc::default(),
            catalog: catalog.local().clone(),
            covers: artwork.clone(),
            sound_search: sound,
            sound_analysis: settings.live(),
            youtube: settings.live(),
            clock: Arc::clone(&platform.clock),
            timezone: zone.clone(),
            due: Arc::clone(&discover.due),
        };
        // Saved links search through discover's YouTube client, so both
        // spend from one daily budget.
        let youtube = youtube::YouTubeLinks::new(
            youtube::store::LinkStore::new(collections.db.clone()),
            discover.youtube.clone(),
            catalog.clone(),
            ids,
            clock,
        );
        let year = year::YearReviews::new(Arc::clone(&platform.clock), zone, local.clone());
        let jams = jam::JamService::new(platform, catalog.local().clone());
        let search = search::SearchDeps::new(
            search::service::SearchService::new(db.clone(), catalog.clone()),
            enrichment.search,
        );
        Self {
            local,
            search,
            discover,
            collections,
            metadata: metadata::CatalogDeps { catalog },
            artwork,
            covers,
            version,
            wrapped,
            youtube,
            year,
            jams,
            sound: sound_deps,
        }
    }

    /// Start catalog's loops on `supervisor`: linking playlist entries to
    /// the library as albums land, and queueing each active person's lists
    /// on rotation.
    pub fn start_loops(
        &self,
        supervisor: &droppedneedle_kernel::jobs::Supervisor,
    ) -> Result<(), droppedneedle_kernel::jobs::AlreadyRunning> {
        collections::library_links::start(&self.collections, supervisor)?;
        collections::rotation::job::start(&self.collections, supervisor)
    }
}

/// The library reads: the one local catalog, and tags and lyrics read
/// from the files first, then the `online` lyrics while their switch is
/// on. `covers` says which covers are known missing; the player apps'
/// lyrics lookups are counted on the platform's clock, which also stamps an
/// admin's library changes, and the people they change hear of them on its
/// events.
fn library_deps(
    platform: &droppedneedle_kernel::platform::Platform,
    catalog: local::store::LocalCatalog,
    releases: metadata::Catalog,
    online: Arc<dyn lyrics::OnlineLyricsSource>,
    files: droppedneedle_media::stream::local_files::LibraryFiles,
    covers: art::ArtworkService,
    sound: droppedneedle_library::sound::SoundSearch,
) -> local::LibraryDeps {
    let clock = Arc::clone(&platform.clock);
    local::LibraryDeps {
        lyrics: Arc::new(lyrics::LyricsService::new(
            catalog.clone(),
            files,
            online,
            Arc::clone(&clock),
        )),
        catalog,
        upgrade_policy: platform.settings.live(),
        covers,
        releases,
        clock,
        events: platform.events.clone(),
        smart_summaries: Arc::new(collections::smart_playlists::SmartSummaryCache::new()),
        sound_analysis: platform.settings.live(),
        sound,
    }
}

/// The server's time zone for the year in review, resolved once from `TZ`
/// (else the host's zone), UTC when it does not resolve. It answers under
/// its IANA name, else the `TZ` text. A host zone with neither (a copied
/// `/etc/localtime`) has no name to give, so the review counts in UTC.
fn server_zone(configured: Option<&str>) -> year::ServerZone {
    use jiff::tz::TimeZone;

    let zone = droppedneedle_library::settings::resolve_zone(configured).unwrap_or_else(|error| {
        tracing::warn!(
            timezone = configured.unwrap_or("system"),
            %error,
            "time zone not found; the year in review counts in UTC"
        );
        TimeZone::UTC
    });
    let name = zone.iana_name().or(configured).map(str::to_owned);
    match name {
        Some(name) => year::ServerZone::new(zone, name),
        None => {
            tracing::warn!("the host's time zone has no name; the year in review counts in UTC");
            year::ServerZone::new(TimeZone::UTC, "UTC".to_owned())
        }
    }
}

/// What the catalog takes from the composition root beyond the database.
pub struct CatalogInputs {
    /// Root of the cover cache (`<cache_dir>/covers`).
    pub covers_dir: std::path::PathBuf,
    /// Fixed size bound of the cover cache in bytes; `None` sizes it to
    /// the library.
    pub cover_cache_max_bytes: Option<u64>,
    /// The factory's shared client.
    pub http: reqwest::Client,
    /// Shared provider limiters.
    pub providers: Arc<droppedneedle_providers::Providers>,
    /// The app's listening store: users' ListenBrainz links (your-top
    /// charts, wrapped) and listening preferences.
    pub listening: droppedneedle_media::playback::listening::ListeningStore,
    /// The YouTube quota file (`<cache_dir>/youtube_quota.json`).
    pub youtube_quota_path: std::path::PathBuf,
    /// Whether the discover warm cycle runs (`DISCOVER_WARMER_ENABLED`).
    pub discover_warmer: bool,
}

/// Wrapped from ListenBrainz behind the configured key.
fn wrapped_state(
    users: &UsersDeps,
    settings: &droppedneedle_kernel::runtime_config::ConfigStore,
    cache: droppedneedle_providers::ProviderCacheStore,
    inputs: CatalogInputs,
) -> wrapped::WrappedState {
    use wrapped::{ConfigWrappedKey, WrappedData, WrappedState, listenbrainz::ListenBrainzWrapped};

    let data: Arc<dyn WrappedData> = Arc::new(ListenBrainzWrapped::new(
        users.users.clone(),
        inputs.listening,
        inputs.providers.listenbrainz.clone(),
        cache,
        settings.live(),
        Arc::clone(&users.clock),
    ));
    WrappedState::new(ConfigWrappedKey::new(settings.live()), data)
}

/// The artist header's follow state, read from the collections follow
/// store of `collections`. A store failure logs and reads as "not
/// followed".
pub fn collections_follows(
    collections: &collections::CollectionsState,
) -> Arc<dyn metadata::ports::FollowLookup> {
    Arc::new(CollectionsFollows(collections.stores.follows.clone()))
}

struct CollectionsFollows(collections::store::FollowStore);

impl metadata::ports::FollowLookup for CollectionsFollows {
    fn status<'a>(
        &'a self,
        user_id: &'a str,
        artist_mbid: &'a str,
    ) -> metadata::ports::BoxFuture<'a, Option<metadata::ports::FollowState>> {
        Box::pin(async move {
            match collections::service::follow_status(&self.0, user_id, artist_mbid).await {
                Ok(status) => Some(metadata::ports::FollowState {
                    followed: status.followed,
                    auto_download: status.auto_download,
                    auto_download_state: status.auto_download_state,
                }),
                Err(error) => {
                    tracing::warn!(?error, "follow state unavailable for the artist header");
                    None
                }
            }
        })
    }
}
