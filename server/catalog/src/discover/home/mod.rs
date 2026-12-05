//! The home page: library shelves read on every visit, the shelves the
//! user's listening services fill built in the background and kept fresh
//! while people use it.
//!
//! A visit never waits on a provider. The local shelves (recently added,
//! your albums and artists, latest releases, recently played, your top
//! albums when you played enough in the app, milestone anniversaries, the
//! discover teaser) come straight from SQLite on every visit. The provider shelves come from
//! the user's row in the page cache, however old, which survives a
//! restart; when it is missing or more than five minutes old a rebuild
//! starts behind the visit (`refreshing`, which the page polls). A build
//! that fails or finds nothing keeps the old shelves and is not retried
//! for five minutes, so a dead provider does not cost every poll a build.
//!
//! The provider shelves are what ListenBrainz knows: trending artists and
//! popular albums, the user's top albums and loved tracks, their genres and
//! the weekly exploration playlist. Ownership is marked and genre tiles get
//! artwork from the collection on every answer, so a library change shows at
//! once, and the sections about the person leave out what they told Discover
//! to hide. Each kept build queues a background warm of its covers and
//! artist images.
//!
//! The sections come from the section list ([`sections`]), in its order.
//! A section the user switched off is neither read nor built, and a build
//! made while a section switched on since was off is redone behind the
//! visit.

pub mod library;
pub mod shelves;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::cache::{PageKind, Timing, UserPageCache, Variant};
use super::content::IntegrationSettings;
use super::feedback::Feedback;
use super::listening::{Ask, ListenSource, ListenedAlbum, ListeningData, StatsRange, UserMusic};
use super::new_releases;
use super::ownership;
use super::page::build::{genre_list, weekly_exploration};
use super::page::shelves::{self as page_shelves, RowMut, one};
use super::page::{DiscoverPages, GENRE_ARTWORK_SCHEMA};
use super::scheduler::{Feature, Warm};
use crate::artwork::KnownMissing;
use crate::artwork::cache::ArtworkCache;
use crate::artwork::warm::{CoverWarm, WarmTargets};
use crate::discover::genre::{self, artwork::GenreArt};
use crate::discover::models::{
    AlbumRef, ArtistRef, ChartSection, HomeResponse, IntegrationStatus, PageSection,
    SectionContent, SectionItem, SectionKey,
};
use crate::discover::ports::BoxFuture;
use crate::discover::sections::{self, HomeVisibility, Page};
use crate::local::store::LocalCatalog;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::Personalization;
use library::{HomeLibrary, Play, PlayedAlbum};

/// Why the local shelves are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// A person opened Home.
    Visit,
    /// A build wants the shelves' images to warm.
    Warm,
}

/// Shelves older than this are rebuilt behind the next visit, and a
/// failed build is not retried sooner.
const TIMING: Timing = Timing {
    fresh_ms: 300_000,
    retry_ms: 300_000,
};
/// Rows a library read fetches.
const LIBRARY_ROWS: i64 = 24;
/// Your Top Albums counts the user's own plays of this many days...
const TOP_ALBUMS_DAYS: i64 = 30;
/// ...when they played at least this many albums in them (proposed);
/// otherwise their listening service's top albums stand in.
const TOP_ALBUMS_MIN: usize = 3;
/// Rows a provider read asks for.
const PROVIDER_ROWS: u32 = 25;
/// Home sections backed by an external listening provider. When all six are
/// hidden in the effective layout, provider cache loads and background builds
/// are skipped completely.
const PROVIDER_SECTIONS: [SectionKey; 6] = [
    SectionKey::PopularAlbums,
    SectionKey::TrendingArtists,
    SectionKey::WeeklyExploration,
    SectionKey::YourTopAlbums,
    SectionKey::GenreList,
    SectionKey::FavoriteArtists,
];

fn any_provider_visible(off: &HashSet<SectionKey>) -> bool {
    PROVIDER_SECTIONS.iter().any(|key| !off.contains(key))
}
/// Bound on one provider read in a full build.
const READ_TIMEOUT: Duration = Duration::from_secs(25);
/// Genres whose tiles get artwork.
const ART_GENRES: usize = 20;
/// Milestone birthdays celebrated by Milestone Anniversaries.
const ANNIVERSARY_YEARS: [i64; 7] = [10, 20, 25, 30, 40, 50, 60];

/// Run one read under the bound; a failure empties its shelf with a log
/// line.
async fn bounded<T: Default, E: std::fmt::Display>(
    what: &str,
    read: impl std::future::Future<Output = Result<T, E>>,
) -> T {
    match tokio::time::timeout(READ_TIMEOUT, read).await {
        Ok(Ok(value)) => value,
        Ok(Err(cause)) => {
            tracing::warn!(%cause, read = what, "home read failed; its shelf stays empty");
            T::default()
        }
        Err(_) => {
            tracing::warn!(read = what, "home read timed out; its shelf stays empty");
            T::default()
        }
    }
}

/// Mark which albums and artists the library holds.
pub(super) async fn mark_owned(db: &Db, albums: Vec<&mut AlbumRef>, artists: Vec<&mut ArtistRef>) {
    let album_ids: Vec<&str> = albums
        .iter()
        .filter_map(|row| row.musicbrainz_id.as_deref())
        .collect();
    let artist_ids: Vec<&str> = artists
        .iter()
        .filter_map(|row| row.musicbrainz_id.as_deref())
        .collect();
    let owned_albums = if album_ids.is_empty() {
        HashMap::new()
    } else {
        ownership::owned_albums(db, &album_ids)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "album ownership unreadable; marking none owned");
                HashMap::new()
            })
    };
    let owned_artists = if artist_ids.is_empty() {
        HashMap::new()
    } else {
        ownership::owned_artists(db, &artist_ids)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "artist ownership unreadable; marking none owned");
                HashMap::new()
            })
    };
    for row in albums {
        if let Some(local) = row
            .musicbrainz_id
            .as_deref()
            .and_then(|mbid| owned_albums.get(&mbid.to_ascii_lowercase()))
        {
            row.in_library = true;
            row.local_id.get_or_insert_with(|| local.clone());
        }
    }
    for row in artists {
        if let Some(local) = row
            .musicbrainz_id
            .as_deref()
            .and_then(|mbid| owned_artists.get(&mbid.to_ascii_lowercase()))
        {
            row.in_library = true;
            row.local_id.get_or_insert_with(|| local.clone());
        }
    }
}

/// Mark ownership on every album and artist row of a page.
async fn mark_page(db: &Db, page: &mut HomeResponse) {
    let mut albums: Vec<&mut AlbumRef> = Vec::new();
    let mut artists: Vec<&mut ArtistRef> = Vec::new();
    for section in &mut page.sections {
        for row in section.content.rows_mut() {
            match row {
                RowMut::Album(row) => albums.push(row),
                RowMut::Artist(row) => artists.push(row),
            }
        }
    }
    mark_owned(db, albums, artists).await;
}

/// The covers and artist images a home page shows, top to bottom.
fn warm_targets(page: &HomeResponse) -> WarmTargets {
    let mut targets = WarmTargets::default();
    for section in &page.sections {
        section.content.warm(&mut targets);
    }
    if let Some(preview) = &page.discover_preview {
        for album in &preview.albums {
            targets.cover(album.musicbrainz_id.as_deref());
        }
    }
    targets
}

/// A page with no shelves.
pub fn empty_page(status: IntegrationStatus, refreshing: bool) -> HomeResponse {
    HomeResponse {
        sections: Vec::new(),
        service_prompts: Vec::new(),
        integration_status: Some(status),
        genre_artwork: HashMap::new(),
        genre_artwork_schema_version: GENRE_ARTWORK_SCHEMA.to_owned(),
        discover_preview: None,
        refreshing,
    }
}

/// The shelves the user's listening services fill: what a home build
/// makes and the page cache keeps, with the sections the user had
/// switched off when it was built.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderShelves {
    sections: Vec<PageSection>,
    skipped: Vec<SectionKey>,
}

impl ProviderShelves {
    /// Genres alone are not worth keeping over an older build.
    fn has_content(&self) -> bool {
        self.sections
            .iter()
            .any(|section| section.key != SectionKey::GenreList)
    }
}

struct Inner {
    listening: ListeningData,
    library: HomeLibrary,
    catalog: LocalCatalog,
    db: Db,
    art: Arc<GenreArt>,
    integrations: IntegrationSettings,
    warm: CoverWarm,
    covers: ArtworkCache,
    cache: UserPageCache<ProviderShelves>,
    discover: DiscoverPages,
    personalization: Live<Personalization>,
}

/// The live home page.
#[derive(Clone)]
pub struct LiveHome {
    inner: Arc<Inner>,
}

/// What home is built over.
pub struct HomeInputs {
    /// Provider reads.
    pub listening: ListeningData,
    /// The database: library reads and the page cache.
    pub db: Db,
    /// Shared local catalog store for release-group local artwork cross-checks.
    pub catalog: LocalCatalog,
    /// The kernel clock the shelves age by.
    pub clock: Arc<dyn Clock>,
    /// The integration flags, read per visit.
    pub integrations: IntegrationSettings,
    /// Genre tile artwork.
    pub art: Arc<GenreArt>,
    /// Where a kept build queues its image warm.
    pub warm: CoverWarm,
    /// The cover cache, for skipping known-missing release-group fallback URLs.
    pub covers: ArtworkCache,
    /// The discover pages, for the teaser.
    pub discover: DiscoverPages,
    /// Each person's forget count, shared with every page cache and the
    /// forget.
    pub forgets: crate::discover::cache::ForgetCounts,
    /// Live personalization policy governing personal vs shared Home layouts.
    pub personalization: Live<Personalization>,
}

/// Sitewide or user album rows that map to a release group, one per
/// group.
fn ranked(rows: Vec<ListenedAlbum>) -> Vec<super::listening::RankedAlbum> {
    super::listening::one_per_group(
        rows.into_iter().filter_map(ListenedAlbum::ranked).collect(),
        |row| Some(row.album.release_group_mbid.as_str()),
        |row| row.listen_count,
    )
}

impl LiveHome {
    /// Home over its inputs.
    pub fn new(inputs: HomeInputs) -> Self {
        let db = inputs.db.clone();
        Self {
            inner: Arc::new(Inner {
                cache: UserPageCache::new(
                    inputs.db,
                    inputs.clock,
                    PageKind::Home,
                    TIMING,
                    inputs.forgets,
                ),
                listening: inputs.listening,
                library: HomeLibrary::new(db.clone()),
                catalog: inputs.catalog,
                db,
                art: inputs.art,
                integrations: inputs.integrations,
                warm: inputs.warm,
                covers: inputs.covers,
                discover: inputs.discover,
                personalization: inputs.personalization,
            }),
        }
    }

    /// The user's home page: the local shelves now, the provider shelves
    /// from their last build.
    pub async fn page(&self, user_id: &str) -> HomeResponse {
        let vis = sections::effective_home_visibility(
            &self.inner.db,
            &self.inner.personalization,
            user_id,
        )
        .await;
        let off = &vis.hidden_sections;
        let music = self.inner.listening.accounts(user_id).await;
        let (saved, refreshing) = if any_provider_visible(off) {
            let variant = Variant::of(&self.inner.listening, &music);
            let saved = self.inner.cache.load(user_id, &variant).await;
            // Shelves that left out a section switched on since are rebuilt as
            // if they were missing.
            let current = saved
                .as_ref()
                .filter(|saved| saved.value.skipped.iter().all(|key| off.contains(key)));
            let started =
                self.inner.cache.due(user_id, current) && self.start(user_id, variant).await;
            let refreshing = started || self.inner.cache.building(user_id).is_some();
            (saved, refreshing)
        } else {
            (None, false)
        };
        let status = self.inner.integrations.status();
        let mut page = self
            .local(user_id, &music, status, &vis, Purpose::Visit)
            .await;
        if let Some(saved) = saved {
            let mut built = saved.value.sections;
            page.sections = sections::wanted(Page::Home, off)
                .into_iter()
                .filter_map(|def| {
                    let from = |list: &mut Vec<PageSection>| {
                        let at = list.iter().position(|section| section.key == def.key)?;
                        Some(list.remove(at))
                    };
                    // A local shelf wins, but for the fixed genre list that
                    // stands in until the user's own genres are built.
                    if def.key == SectionKey::GenreList {
                        from(&mut built).or_else(|| from(&mut page.sections))
                    } else {
                        from(&mut page.sections).or_else(|| from(&mut built))
                    }
                })
                .collect();
        }
        if !page.sections.is_empty() {
            let feedback =
                Feedback::load_or_none(&self.inner.db, user_id, self.inner.cache.now_ms(), "home")
                    .await;
            feedback.filter_sections(Page::Home, &mut page.sections);
            mark_page(&self.inner.db, &mut page).await;
            self.apply_artwork(&mut page).await;
        }
        page.refreshing = refreshing;
        page
    }

    /// Start a background build for the user unless one is running.
    /// True when one started.
    async fn start(&self, user_id: &str, variant: Variant) -> bool {
        let Some(claim) = self.inner.cache.claim(user_id).await else {
            return false;
        };
        let home = self.clone();
        let user_id = user_id.to_owned();
        tokio::spawn(async move {
            let build = home.build(&user_id);
            home.inner.cache.run(claim, &variant, build).await;
        });
        true
    }

    /// Build the user's provider shelves now and keep them. Returns whether
    /// Home's warm cycle is satisfied (including when all six provider shelves
    /// are hidden in the user's effective layout, so the scheduler waits the
    /// normal cadence instead of retrying every 15 minutes).
    pub async fn warm(&self, user_id: &str) -> bool {
        let vis = sections::effective_home_visibility(
            &self.inner.db,
            &self.inner.personalization,
            user_id,
        )
        .await;
        if !any_provider_visible(&vis.hidden_sections) {
            return true;
        }
        let variant = Variant::for_user(&self.inner.listening, user_id).await;
        let Some(claim) = self.inner.cache.claim(user_id).await else {
            return false;
        };
        let build = self.build_with_visibility(user_id, vis);
        self.inner.cache.run(claim, &variant, build).await
    }

    /// One build. `None` when it found nothing or the MusicBrainz source
    /// changed while it ran.
    async fn build(&self, user_id: &str) -> Option<ProviderShelves> {
        let vis = sections::effective_home_visibility(
            &self.inner.db,
            &self.inner.personalization,
            user_id,
        )
        .await;
        self.build_with_visibility(user_id, vis).await
    }

    /// One build using an already-resolved [`HomeVisibility`].
    async fn build_with_visibility(
        &self,
        user_id: &str,
        vis: HomeVisibility,
    ) -> Option<ProviderShelves> {
        let off = &vis.hidden_sections;
        if !any_provider_visible(off) {
            return None;
        }
        let source = self.inner.listening.namespace();
        let music = self.inner.listening.accounts(user_id).await;
        let shelves = self.build_shelves(user_id, &music, off).await;
        if self.inner.listening.namespace() != source {
            tracing::info!("MusicBrainz source changed during a home build; dropping it");
            return None;
        }
        if !shelves.has_content() {
            tracing::warn!(user = %user_id, "home build found nothing to show; keeping the previous shelves");
            return None;
        }
        let mut page = self
            .local(
                user_id,
                &music,
                self.inner.integrations.status(),
                &vis,
                Purpose::Warm,
            )
            .await;
        page.sections.extend(shelves.sections.iter().cloned());
        self.inner.warm.queue("home", warm_targets(&page));
        Some(shelves)
    }

    /// The local shelves: SQLite only. A build that only wants their images
    /// to warm (`Purpose::Warm`) skips the teaser and Milestone
    /// Anniversaries, which a visit reads fresh anyway.
    async fn local(
        &self,
        user_id: &str,
        music: &UserMusic,
        status: IntegrationStatus,
        vis: &HomeVisibility,
        purpose: Purpose,
    ) -> HomeResponse {
        let off = &vis.hidden_sections;
        let listenbrainz_on = status.listenbrainz;
        let status = user_status(status, music);
        let library = &self.inner.library;
        let recent_albums = async {
            if off.contains(&SectionKey::RecentlyAdded) && off.contains(&SectionKey::LibraryAlbums)
            {
                Vec::new()
            } else {
                bounded("recent albums", library.recent_albums(LIBRARY_ROWS)).await
            }
        };
        let top_artists = async {
            if off.contains(&SectionKey::LibraryArtists) {
                Vec::new()
            } else {
                bounded("library artists", library.top_artists(LIBRARY_ROWS)).await
            }
        };
        let recent_plays = async {
            if off.contains(&SectionKey::RecentlyPlayed) {
                Vec::new()
            } else {
                bounded("play history", library.recent_plays(user_id, LIBRARY_ROWS)).await
            }
        };
        let top_albums = async {
            if off.contains(&SectionKey::YourTopAlbums) {
                None
            } else {
                self.played_albums(user_id).await
            }
        };
        let this_year = year_of(self.inner.cache.now_ms());
        let anniversaries = async {
            if purpose == Purpose::Warm || off.contains(&SectionKey::Anniversaries) {
                Vec::new()
            } else {
                bounded(
                    "anniversary albums",
                    library.anniversary_albums(
                        this_year,
                        &ANNIVERSARY_YEARS,
                        shelves::ANNIVERSARY_ROWS as i64,
                    ),
                )
                .await
            }
        };
        let latest_releases = async {
            if off.contains(&SectionKey::LatestReleases) {
                Vec::new()
            } else {
                bounded(
                    "latest release albums",
                    library.latest_release_albums(LIBRARY_ROWS),
                )
                .await
            }
        };
        let releases = async {
            if purpose == Purpose::Warm || off.contains(&SectionKey::NewFromYourArtists) {
                return None;
            }
            new_releases::home_sheet(
                bounded(
                    "new releases",
                    new_releases::list(&self.inner.db, &self.inner.listening, user_id),
                )
                .await,
            )
        };
        let (
            recent,
            latest_releases,
            artists,
            plays,
            top_albums,
            anniversaries,
            teaser,
            mut releases,
        ) = tokio::join!(
            recent_albums,
            latest_releases,
            top_artists,
            recent_plays,
            top_albums,
            anniversaries,
            async {
                if purpose == Purpose::Visit && vis.show_discover_preview {
                    self.inner.discover.teaser(user_id).await
                } else {
                    None
                }
            },
            releases,
        );
        let missing_play_covers = self.missing_play_covers(&plays).await;
        let mut page = empty_page(status.clone(), false);
        page.sections = sections::wanted(Page::Home, off)
            .into_iter()
            .filter_map(|def| {
                let content = match def.key {
                    SectionKey::RecentlyAdded => one(shelves::recently_added(&recent)),
                    SectionKey::NewFromYourArtists => releases.take(),
                    SectionKey::LibraryAlbums => one(shelves::your_albums(&recent)),
                    SectionKey::LatestReleases => one(shelves::latest_releases(&latest_releases)),
                    SectionKey::LibraryArtists => one(shelves::your_artists(&artists)),
                    SectionKey::RecentlyPlayed => {
                        one(shelves::recently_played(&plays, &missing_play_covers))
                    }
                    SectionKey::YourTopAlbums => {
                        one(shelves::your_top_albums_local(top_albums.as_deref()?))
                    }
                    SectionKey::GenreList => one(genre_list(None)),
                    SectionKey::Anniversaries => {
                        one(shelves::anniversaries(&anniversaries, this_year))
                    }
                    _ => None,
                }?;
                page_shelves::section(Page::Home, def.key, content)
            })
            .collect();
        page.service_prompts =
            shelves::service_prompts(status.listenbrainz, listenbrainz_on, status.download_client);
        page.discover_preview = teaser;
        page
    }

    /// Lowercased release-group MBIDs among `plays` (for plays without local
    /// album artwork) whose cover route is known to answer 404.
    async fn missing_play_covers(&self, plays: &[Play]) -> HashSet<String> {
        let known = KnownMissing::from_cache(&self.inner.covers);
        let mut asking: Vec<String> = plays
            .iter()
            .take(shelves::HOME_SHELF_SIZE)
            .filter(|play| play.local_album_id.is_none() || play.art_version.is_none())
            .filter_map(|play| play.release_group_mbid.as_deref())
            .map(|group| group.trim().to_ascii_lowercase())
            .filter(|group| !group.is_empty() && known.release_group_cover(group))
            .collect();
        if asking.is_empty() {
            return HashSet::new();
        }
        asking.sort();
        asking.dedup();
        let with_art = match self.inner.catalog.release_groups_with_art(&asking).await {
            Ok(with_art) => with_art,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "release-group local artwork lookup failed during home build; keeping fallback cover URLs"
                );
                return HashSet::new();
            }
        };
        asking
            .into_iter()
            .filter(|group| !with_art.contains(group))
            .collect()
    }

    /// The albums the user played most in the app over the last
    /// [`TOP_ALBUMS_DAYS`], when there are at least [`TOP_ALBUMS_MIN`].
    async fn played_albums(&self, user_id: &str) -> Option<Vec<PlayedAlbum>> {
        let since = self.inner.cache.now_ms() - TOP_ALBUMS_DAYS * 86_400_000;
        let albums = bounded(
            "played albums",
            self.inner
                .library
                .played_albums(user_id, since, LIBRARY_ROWS),
        )
        .await;
        (albums.len() >= TOP_ALBUMS_MIN).then_some(albums)
    }

    /// The shelves what the user's listening services know fill, for the
    /// sections not switched off.
    async fn build_shelves(
        &self,
        user_id: &str,
        music: &UserMusic,
        off: &HashSet<SectionKey>,
    ) -> ProviderShelves {
        let wanted = sections::wanted(Page::Home, off);
        let built = futures_util::future::join_all(wanted.iter().map(|def| async move {
            let content = self.provider_section(def.key, user_id, music).await?;
            page_shelves::section(Page::Home, def.key, content)
        }))
        .await;
        ProviderShelves {
            sections: built.into_iter().flatten().collect(),
            skipped: sections::sorted(off),
        }
    }

    /// One section a listening service fills; `None` for the local ones.
    async fn provider_section(
        &self,
        key: SectionKey,
        user_id: &str,
        music: &UserMusic,
    ) -> Option<SectionContent> {
        let listening = &self.inner.listening;
        let ask = Ask::build(droppedneedle_providers::RequestPriority::BackgroundSync);
        let ask = &ask;
        let lb_user = music.listenbrainz.as_deref();
        match key {
            SectionKey::TrendingArtists => {
                let artists = bounded(
                    "listenbrainz trending artists",
                    listening.sitewide_artists(StatsRange::ThisWeek, PROVIDER_ROWS, 0, ask),
                )
                .await;
                one(shelves::trending_artists(
                    &artists,
                    ListenSource::Listenbrainz,
                ))
            }
            SectionKey::PopularAlbums => {
                let albums = bounded("listenbrainz popular albums", async {
                    listening
                        .sitewide_albums(StatsRange::ThisWeek, PROVIDER_ROWS, 0, ask)
                        .await
                        .map(ranked)
                })
                .await;
                one(shelves::popular_albums(&albums))
            }
            // The user's own plays fill it on every visit; ListenBrainz is
            // asked only when they do not.
            SectionKey::YourTopAlbums if self.played_albums(user_id).await.is_some() => None,
            SectionKey::YourTopAlbums => {
                let username = lb_user?;
                let top = bounded("listenbrainz top albums", async {
                    listening
                        .user_albums(username, StatsRange::ThisMonth, PROVIDER_ROWS, 0, ask)
                        .await
                        .map(ranked)
                })
                .await;
                one(shelves::your_top_albums(&top))
            }
            SectionKey::FavoriteArtists => {
                let username = lb_user?;
                let loved = bounded(
                    "listenbrainz loved",
                    listening.loved(username, PROVIDER_ROWS, ask),
                )
                .await;
                one(shelves::favorites(&loved, ListenSource::Listenbrainz))
            }
            SectionKey::WeeklyExploration => {
                let username = lb_user?;
                tokio::time::timeout(
                    READ_TIMEOUT,
                    weekly_exploration(
                        listening,
                        ask,
                        user_id,
                        username,
                        self.inner.cache.now_ms() / 1000,
                    ),
                )
                .await
                .unwrap_or_else(|_| {
                    tracing::warn!("weekly exploration timed out on home");
                    None
                })
                .map(|weekly| SectionContent::Weekly { weekly })
            }
            SectionKey::GenreList => {
                let username = lb_user?;
                let genres = bounded("listenbrainz genres", listening.genres(username, ask)).await;
                one((!genres.is_empty())
                    .then(|| genre_list(Some(&genres)))
                    .flatten())
            }
            _ => None,
        }
    }

    async fn apply_artwork(&self, page: &mut HomeResponse) {
        let names = genre_names(page_shelves::shelf_of(
            &page.sections,
            SectionKey::GenreList,
        ));
        page.genre_artwork = if names.is_empty() {
            HashMap::new()
        } else {
            self.inner.art.batch(&names).await
        };
    }
}

/// The first 20 genre names of a genre shelf.
pub fn genre_names(section: Option<&ChartSection>) -> Vec<String> {
    section
        .map(|section| {
            section
                .items
                .iter()
                .filter_map(|item| match item {
                    SectionItem::Genre(genre) => Some(genre.name.clone()),
                    _ => None,
                })
                .take(ART_GENRES)
                .collect()
        })
        .unwrap_or_default()
}

/// The year (UTC) holding `at_ms`.
fn year_of(at_ms: i64) -> i64 {
    time::OffsetDateTime::from_unix_timestamp(at_ms.div_euclid(1000))
        .map(|at| i64::from(at.year()))
        .unwrap_or(1970)
}

/// The instance status with ListenBrainz as this user has it linked (media
/// servers, Last.fm scrobbling, and the library stay instance-wide).
fn user_status(mut status: IntegrationStatus, music: &UserMusic) -> IntegrationStatus {
    status.listenbrainz = music.listenbrainz.is_some();
    status
}

impl Warm for LiveHome {
    fn feature(&self) -> Feature {
        Feature::Home
    }

    fn warm<'a>(&'a self, user_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(LiveHome::warm(self, user_id))
    }
}

/// What production home is built from.
pub struct HomeWiring {
    /// The database.
    pub db: Db,
    /// Shared local catalog store for release-group local artwork cross-checks.
    pub catalog: LocalCatalog,
    /// The kernel clock.
    pub clock: Arc<dyn Clock>,
    /// The integration flags, read per visit.
    pub integrations: IntegrationSettings,
    /// The listening reads the discover page also uses.
    pub listening: ListeningData,
    /// The discover pages, for the teaser.
    pub discover: DiscoverPages,
    /// Where built pages queue their image warm.
    pub warm: CoverWarm,
    /// The disk cover cache, for checking known-missing release-group covers.
    pub covers: ArtworkCache,
    /// The charts genre pages are added to.
    pub charts: super::charts::LiveCharts,
    /// Each person's forget count, shared with every page cache and the
    /// forget.
    pub forgets: crate::discover::cache::ForgetCounts,
    /// Live personalization policy governing personal vs shared Home layouts.
    pub personalization: Live<Personalization>,
}

/// Production home: the page, the genre artwork shared with discover, and
/// the charts with genre pages.
pub fn wire(wiring: HomeWiring) -> (LiveHome, Arc<GenreArt>, genre::WithGenrePages) {
    let db = wiring.db.clone();
    let art = Arc::new(GenreArt::new(HomeLibrary::new(db.clone())));
    let home = LiveHome::new(HomeInputs {
        listening: wiring.listening.clone(),
        db: wiring.db,
        catalog: wiring.catalog,
        clock: wiring.clock,
        integrations: wiring.integrations,
        art: art.clone(),
        warm: wiring.warm.clone(),
        covers: wiring.covers,
        discover: wiring.discover,
        forgets: wiring.forgets,
        personalization: wiring.personalization,
    });
    let pages = Arc::new(genre::GenrePages::new(
        db,
        wiring.listening,
        art.clone(),
        wiring.warm,
    ));
    let charts = genre::WithGenrePages::new(wiring.charts, pages);
    (home, art, charts)
}
