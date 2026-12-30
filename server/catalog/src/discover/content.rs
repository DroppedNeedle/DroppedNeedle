//! Discover and home content.
//!
//! Discover is served by the live page ([`LiveDiscover`]): built in the
//! background, kept in the page cache, refreshed on demand and by the
//! warm scheduler. Home is served by [`LiveHome`] the same way. Both carry
//! the integration status read from the settings, and
//! genre tiles on both get artwork from the collection.

use std::sync::Arc;

use crate::discover::cache::{self, PageKind};
use crate::discover::due::Due;
use crate::discover::health;
use crate::discover::home::LiveHome;
use crate::discover::page::LiveDiscover;
use crate::discover::scheduler::{ArtistDetail, Feature};
use crate::discover::sql;
use crate::discover::{
    models::{
        DiscoverActivityResponse, DiscoverHealthResponse, DiscoverResponse, HomeResponse,
        IntegrationStatus,
    },
    ports::{BoxFuture, ProviderFailure},
};
use crate::local::view::LibraryView;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::runtime_config::{
    ConfigStore, Listed, Live, Plain,
    secret_sections::{
        JellyfinConnection, LastFmSettings, NavidromeConnection, PlexConnection, SonosSettings,
        YouTubeConnection,
    },
    sections::{ListenBrainzSettings, SoundAnalysisSettings, listenbrainz_reads_on},
};

/// Whether a download source is on: slskd, SABnzbd or a plugin download
/// client. Acquisition answers it from the same source list its worker
/// uses. A trait because acquisition sits above the catalog, so the
/// catalog cannot name its answer directly.
pub trait DownloadReadiness: Send + Sync {
    /// Whether music can be acquired now.
    fn can_acquire(&self) -> bool;
}

/// One section now; a section that cannot be read counts as off, with a
/// log line.
fn read<S: Listed + Default>(settings: &Live<S>) -> Arc<Plain<S>> {
    settings.get().unwrap_or_else(|error| {
        tracing::warn!(%error, section = S::KEY, "cannot read settings; treating as off");
        Arc::default()
    })
}

/// The sections the integration flags are read from, each a live handle,
/// and acquisition's answer on download sources.
#[derive(Clone)]
pub struct IntegrationSettings {
    downloads: Arc<dyn DownloadReadiness>,
    listenbrainz: Live<ListenBrainzSettings>,
    lastfm: Live<LastFmSettings>,
    youtube: Live<YouTubeConnection>,
    jellyfin: Live<JellyfinConnection>,
    navidrome: Live<NavidromeConnection>,
    plex: Live<PlexConnection>,
    sound_analysis: Live<SoundAnalysisSettings>,
    sonos: Live<SonosSettings>,
}

impl IntegrationSettings {
    /// Live handles on the integration sections in `config`; whether a
    /// download source is on comes from `downloads`.
    pub fn new(config: &ConfigStore, downloads: Arc<dyn DownloadReadiness>) -> Self {
        Self {
            downloads,
            listenbrainz: config.live(),
            lastfm: config.live(),
            youtube: config.live(),
            jellyfin: config.live(),
            navidrome: config.live(),
            plex: config.live(),
            sound_analysis: config.live(),
            sonos: config.live(),
        }
    }

    /// Whether a download source is on, as acquisition answers it.
    pub fn download_client_ready(&self) -> bool {
        self.downloads.can_acquire()
    }

    /// The integration flags, read from the current settings (conservative default
    /// for non-curator background reads).
    pub fn status(&self) -> IntegrationStatus {
        self.status_for(false)
    }

    /// The integration flags evaluated for a specific viewer role (`is_curator`).
    pub fn status_for(&self, is_curator: bool) -> IntegrationStatus {
        let lastfm = read(&self.lastfm);
        let youtube = read(&self.youtube);
        let jellyfin = read(&self.jellyfin);
        let navidrome = read(&self.navidrome);
        let plex = read(&self.plex);
        let sound_analysis = read(&self.sound_analysis);
        let sonos = read(&self.sonos);
        let speakers =
            (sonos.local_ready() && (!sonos.local_admin_only || is_curator)) || sonos.cloud_ready();
        IntegrationStatus {
            listenbrainz: listenbrainz_reads_on(&self.listenbrainz),
            jellyfin: jellyfin.enabled
                && !jellyfin.jellyfin_url.is_empty()
                && !jellyfin.api_key.is_empty(),
            download_client: self.download_client_ready(),
            youtube: youtube.enabled,
            lastfm: lastfm.enabled,
            navidrome: navidrome.enabled
                && !navidrome.navidrome_url.is_empty()
                && !navidrome.username.is_empty()
                && !navidrome.password.is_empty(),
            youtube_api: youtube.enabled
                && youtube.api_enabled
                && !youtube.api_key.expose().trim().is_empty(),
            plex: plex.enabled
                && !plex.plex_url.is_empty()
                && !plex.plex_token.is_empty()
                && !plex.music_library_ids.is_empty(),
            // The native library and its scanner are always present.
            library: true,
            localfiles: true,
            sound_analysis: sound_analysis.sound_analysis_enabled,
            speakers,
        }
    }
}

/// The live discover and home pages, with the real integration status.
pub struct LiveContent {
    settings: IntegrationSettings,
    pub(crate) db: Db,
    pub(crate) page: LiveDiscover,
    pub(crate) home: LiveHome,
    due: Arc<Due>,
}

impl LiveContent {
    /// Read the integration flags from `settings` and the catalog from
    /// `db`; discover comes from `page` and home from `home`, and the demand
    /// tick queues each person's daily work through `due`.
    pub fn new(
        settings: IntegrationSettings,
        db: Db,
        page: LiveDiscover,
        home: LiveHome,
        due: Arc<Due>,
    ) -> Self {
        Self {
            settings,
            db,
            page,
            home,
            due,
        }
    }
}

impl LiveContent {
    /// Cached discover shelves for the person whose library `view` is, with
    /// section status attached.
    pub fn discover<'a>(
        &'a self,
        view: &'a LibraryView,
        is_curator: bool,
    ) -> BoxFuture<'a, Result<DiscoverResponse, ProviderFailure>> {
        let status = self.settings.status_for(is_curator);
        Box::pin(async move { Ok(self.page.page(view, status).await) })
    }

    /// Cached home shelves for the person whose library `view` is.
    pub fn home<'a>(
        &'a self,
        view: &'a LibraryView,
        is_curator: bool,
    ) -> BoxFuture<'a, Result<HomeResponse, ProviderFailure>> {
        Box::pin(async move {
            let user_id = view.user_id();
            // A visit keeps home in the warm cycle while it is used. A
            // repeat within five minutes is noted in memory only.
            let scheduler = Arc::clone(self.page.scheduler());
            let user = user_id.to_owned();
            tokio::spawn(async move {
                if let Err(error) = scheduler
                    .record(&user, Feature::Home, ArtistDetail::default())
                    .await
                {
                    tracing::warn!(%error, "could not record home activity");
                }
            });
            Ok(self.home.page(view, is_curator).await)
        })
    }

    /// Integration availability behind the shelves, evaluated for the viewer.
    pub fn integration_status(
        &self,
        is_curator: bool,
    ) -> BoxFuture<'_, Result<IntegrationStatus, ProviderFailure>> {
        let status = self.settings.status_for(is_curator);
        Box::pin(async move { Ok(status) })
    }

    /// Whether local files back playback (refines the status row).
    pub fn has_local_files(&self) -> BoxFuture<'_, Result<bool, ProviderFailure>> {
        Box::pin(async move {
            self.db
                .read("discover.has_local_files", |conn| {
                    let exists =
                        conn.query_row(sql::HAS_LOCAL_FILES.text(), [], |row| row.get(0))?;
                    Ok(exists)
                })
                .await
                .map_err(|error: DbError| {
                    ProviderFailure::failed(format!("local files check: {error}"))
                })
        })
    }

    /// Every user's latest discover page numbers.
    pub async fn health(&self) -> Result<DiscoverHealthResponse, ProviderFailure> {
        let rows = cache::stored(&self.db, PageKind::Discover)
            .await
            .map_err(|error| ProviderFailure::failed(format!("discover health read: {error}")))?;
        Ok(health::from_stored(rows))
    }

    /// Record one discover interaction; returns the personalization cursor.
    pub fn record_activity<'a>(
        &'a self,
        user_id: &'a str,
        feature: Feature,
        detail: ArtistDetail<'a>,
    ) -> BoxFuture<'a, Result<DiscoverActivityResponse, ProviderFailure>> {
        Box::pin(async move { self.page.record_activity(user_id, feature, detail).await })
    }

    /// Trigger a background discover rebuild for the user.
    pub fn trigger_refresh<'a>(
        &'a self,
        user_id: &'a str,
    ) -> BoxFuture<'a, Result<(), ProviderFailure>> {
        Box::pin(async move {
            self.page.refresh(user_id).await;
            Ok(())
        })
    }

    /// One pass of the warm cycle: queue each person's daily work, prune
    /// old activity and rebuild what recent activity says is due.
    pub fn run_due_tick(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.due.clock_pass().await;
            self.page.scheduler().tick().await;
        })
    }
}
