//! Artist and album pages: the native `/api/v3/artists/{artist_mbid}` and
//! `/api/v3/albums/{album_id}` read surface, plus the MusicBrainz half of
//! unified search.
//!
//! Pages are built from MusicBrainz (identity, discography, tracklists),
//! decorated by optional sources (Wikidata/Wikipedia biography, TheAudioDB
//! images, ListenBrainz listening data, iTunes store links),
//! and flagged against the local library (in library, requested, owned
//! edition). Optional sources degrade into `service_status`; a dead
//! MusicBrainz falls back to the library's own copy when there is one.
//!
//! Every upstream answer goes through the provider cache's one helper,
//! with a fixed lifetime per kind of answer: identical concurrent loads
//! share one upstream call, and a kept answer stands in when the provider
//! fails. Library flags are read fresh on every request, so they never go
//! stale behind a cache.
//!
//! Auth is the deny-by-default session gate: every signed-in role sees the
//! same pages.

pub mod album;
pub mod artist;
pub mod discovery;
pub mod error;
pub mod handlers;
pub mod labels;
pub mod library;
pub mod mapping;
pub mod models;
pub mod plugin_sources;
mod popularity;
pub mod ports;
pub mod precache;
pub mod search;
pub mod song_links;
pub(crate) mod sql;
pub mod upstream;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};

use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_library::matching::model::is_video_format;
use droppedneedle_providers::ProviderError;
use droppedneedle_providers::{CacheKey, Fetched, Policy, RequestPriority, Source};

use self::error::CatalogError;
use self::library::LocalCatalog;
use self::models::{MbidHint, ReleaseItem, ResolvedAlbumTarget};
use self::upstream::Upstream;
use crate::artwork::warm::{CoverWarm, WarmTargets};
use crate::discover::facts::KeptFacts;
use crate::discover::ownership::Held;
use crate::local::models::LibraryPlace;
use crate::local::view::LibraryView;

/// The catalog service. Clone shares everything.
#[derive(Clone)]
pub struct Catalog {
    pub(crate) inner: Arc<Inner>,
    follows: Arc<dyn ports::FollowLookup>,
    purchase_links: Arc<dyn ports::PurchaseLinkSource>,
    details: Arc<dyn ports::DetailsSource>,
    cover_warm: CoverWarm,
    facts: KeptFacts,
}

/// What the pages read beyond MusicBrainz and the library, built before
/// the catalog.
pub struct PageSources {
    /// The caller's follow state, for the artist header.
    pub follows: Arc<dyn ports::FollowLookup>,
    /// Extra purchase links (the plugins' `purchase_links`).
    pub purchase_links: Arc<dyn ports::PurchaseLinkSource>,
    /// What fills gaps in artist and album pages (the plugins'
    /// `metadata_provider`).
    pub details: Arc<dyn ports::DetailsSource>,
    /// Where pages queue the background warm of the images they show.
    pub cover_warm: CoverWarm,
    /// The kept provider facts: similar artists and album lists.
    pub facts: KeptFacts,
}

pub(crate) struct Inner {
    upstream: Upstream,
    local: LocalCatalog,
    /// Tracklists and search listen counts being fetched in the background.
    pub(crate) warming: Mutex<HashSet<String>>,
    /// Large discographies being walked in the background (or cooling down
    /// after a failed walk), holding page 0 so warming polls reuse it.
    warming_discographies: Mutex<HashMap<String, artist::WarmingDiscography>>,
    /// While background fetches of search listen counts fail: when the
    /// last one started, so the next waits, and its failure is not logged
    /// again.
    listens_failing: Mutex<Option<tokio::time::Instant>>,
}

/// Drop guard that releases claimed warming keys even if the background task
/// panics or exits early.
pub(super) struct WarmGuard {
    catalog: Catalog,
    keys: Vec<String>,
}

impl WarmGuard {
    pub(super) fn new(catalog: Catalog, keys: Vec<String>) -> Self {
        Self { catalog, keys }
    }

    pub(super) fn keys(&self) -> &[String] {
        &self.keys
    }
}

impl Drop for WarmGuard {
    fn drop(&mut self) {
        let mut warming = self
            .catalog
            .inner
            .warming
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for key in &self.keys {
            warming.remove(key);
        }
    }
}

impl Catalog {
    /// Serve pages from these upstreams, this library and `sources`.
    pub fn new(upstream: Upstream, local: LocalCatalog, sources: PageSources) -> Self {
        let PageSources {
            follows,
            purchase_links,
            details,
            cover_warm,
            facts,
        } = sources;
        Self {
            inner: Arc::new(Inner {
                upstream,
                local,
                warming: Mutex::new(HashSet::new()),
                warming_discographies: Mutex::new(HashMap::new()),
                listens_failing: Mutex::new(None),
            }),
            follows,
            purchase_links,
            details,
            cover_warm,
            facts,
        }
    }

    /// The kept provider facts the pages read.
    pub fn facts(&self) -> &KeptFacts {
        &self.facts
    }

    /// Queue a background warm of `targets`.
    fn warm_covers(&self, page: &'static str, targets: WarmTargets) {
        self.cover_warm.queue(page, targets);
    }

    fn follows(&self) -> &dyn ports::FollowLookup {
        self.follows.as_ref()
    }

    pub(crate) fn upstream(&self) -> &Upstream {
        &self.inner.upstream
    }

    pub(crate) fn local(&self) -> &LocalCatalog {
        &self.inner.local
    }

    /// One provider answer through the cache helper: a fresh row as it
    /// is, else one fetch at `priority` shared by every caller of the key,
    /// with a kept row standing in when that fetch fails. `None` is a
    /// stored "nothing there".
    async fn cached<T, F, Fut>(
        &self,
        key: &CacheKey,
        policy: Policy,
        priority: RequestPriority,
        fetch: F,
    ) -> Result<Option<T>, CatalogError>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        F: FnOnce(RequestPriority) -> Fut + Clone + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, CatalogError>> + Send + 'static,
    {
        self.upstream()
            .cache()
            .get_or_fetch(key, policy, priority, fetch)
            .await
    }

    /// Whether an answer that reads as `T` is held under `key`, fresh or
    /// stale; a row that does not read is not held. Never dials out.
    async fn held<T: DeserializeOwned>(&self, key: &CacheKey) -> bool {
        self.upstream().cache().peek::<T>(key).await.is_some()
    }

    /// Plugin details for one artist or album, cached for an hour per
    /// set of answering plugins. No plugin means no call and no cache, and
    /// an answer a plugin failed to give part of is shown but not kept.
    async fn plugin_details<F, Fut>(
        &self,
        kind: &str,
        mbid: &str,
        fetch: F,
    ) -> Result<models::PluginDetails, CatalogError>
    where
        F: FnOnce(Catalog) -> Fut + Clone + Send + 'static,
        Fut: Future<Output = ports::Gathered<models::PluginDetails>> + Send + 'static,
    {
        let token = self.details.token();
        if token.is_empty() {
            return Ok(models::PluginDetails::default());
        }
        let key = CacheKey::hashed(Source::Plugins, "details", &[kind, mbid, &token]);
        let catalog = self.clone();
        let details = self
            .cached(
                &key,
                PLUGIN_DETAILS,
                RequestPriority::UserInitiated,
                move |_| async move {
                    let details = fetch(catalog).await;
                    Ok(if details.complete {
                        Fetched::Found(details.value)
                    } else {
                        Fetched::Partial(details.value)
                    })
                },
            )
            .await?;
        Ok(details.unwrap_or_default())
    }

    /// MusicBrainz first, the library's copy when MusicBrainz cannot
    /// answer. A MusicBrainz answer stands, a miss is 404. On a failure the
    /// outage is recorded, and only when MusicBrainz was unavailable does
    /// `library` read the library: its copy answers in MusicBrainz's place,
    /// and without one the failure stands. The library copy never enters
    /// the provider cache: a failed fetch stores nothing.
    pub(super) async fn musicbrainz_or_library<M, L, Fut>(
        &self,
        musicbrainz: Result<Option<M>, CatalogError>,
        library: impl FnOnce() -> Fut,
    ) -> Result<Answer<M, L>, CatalogError>
    where
        Fut: Future<Output = Result<Option<L>, CatalogError>>,
    {
        match musicbrainz {
            Ok(Some(found)) => Ok(Answer::MusicBrainz(found)),
            Ok(None) => Err(CatalogError::NotFound),
            Err(error) => {
                record_mb_down(&error);
                if matches!(error, CatalogError::Unavailable(_))
                    && let Some(copy) = library().await?
                {
                    return Ok(Answer::Library(copy));
                }
                Err(error)
            }
        }
    }

    /// Drop cached entries by exact key, once committed.
    async fn forget(&self, keys: &[CacheKey]) {
        self.upstream().cache().forget(keys).await;
    }

    /// Where the album MBIDs the server holds among `mbids` stand for
    /// `view`, each with the copy to link to and Add (every key is held),
    /// and which have an open request. A failed
    /// read logs and reads as "not held, not requested": flags decorate a
    /// page, they never fail it.
    pub(crate) async fn album_flags(
        &self,
        view: &LibraryView,
        mbids: &[String],
    ) -> (HashMap<String, Held>, HashSet<String>) {
        if mbids.is_empty() {
            return (HashMap::new(), HashSet::new());
        }
        let (owned, requested) = tokio::join!(
            self.local().album_places_by_mbid(view, mbids),
            self.local().requested_albums(mbids)
        );
        let owned = owned.unwrap_or_else(|error| {
            tracing::warn!(%error, "library album flags failed; showing none");
            HashMap::new()
        });
        let requested = requested.unwrap_or_else(|error| {
            tracing::warn!(%error, "request flags failed; showing none");
            HashSet::new()
        });
        (owned, requested)
    }

    /// Mark the releases of a discography's `sections` held by the server,
    /// where each stands for `view`, and which have an open request.
    pub(crate) async fn flag_releases(
        &self,
        view: &LibraryView,
        sections: [&mut Vec<ReleaseItem>; 3],
    ) {
        let ids: Vec<String> = sections
            .iter()
            .flat_map(|items| items.iter().map(|item| item.id.clone()))
            .collect();
        let (owned, requested) = self.album_flags(view, &ids).await;
        for item in sections.into_iter().flatten() {
            let id = item.id.to_ascii_lowercase();
            let held = owned.get(&id);
            item.in_library = held.is_some();
            item.place = held.map_or(LibraryPlace::NotHeld, |held| held.place);
            item.local_album_id = held.map(|held| held.local_id.clone());
            item.requested = !item.in_library && requested.contains(&id);
        }
    }

    /// The recording MBIDs among `mbids` with an open request, failing soft
    /// like [`Self::album_flags`].
    pub(crate) async fn track_flags(&self, mbids: &[String]) -> HashSet<String> {
        if mbids.is_empty() {
            return HashSet::new();
        }
        self.local()
            .requested_tracks(mbids)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "song request flags failed; showing none");
                HashSet::new()
            })
    }

    /// Resolve a pasted MusicBrainz release URL, release-group URL, or bare
    /// UUID into canonical release-group metadata. When `include_editions`
    /// is true, edition track counts and formats are filled in (from the
    /// group lookup when it lists fewer than 25 releases, else from the
    /// editions index); when false those fields stay empty to save calls.
    ///
    /// # Errors
    ///
    /// [`CatalogError::Invalid`] for input that is not a MusicBrainz
    /// release/release-group URL or UUID, [`CatalogError::NotFound`] for an
    /// unknown id, and the provider's failure when MusicBrainz is down.
    pub async fn resolve_mbid_target(
        &self,
        view: &LibraryView,
        raw_input: &str,
        include_editions: bool,
    ) -> Result<ResolvedAlbumTarget, CatalogError> {
        let Some((hint, mbid)) = self::models::parse_mbid_input(raw_input) else {
            return Err(CatalogError::Invalid(
                "Paste a MusicBrainz release or release-group URL, or a valid MBID.".to_owned(),
            ));
        };
        match hint {
            MbidHint::Release => {
                self.resolve_release_mbid(view, &mbid, include_editions)
                    .await
            }
            MbidHint::ReleaseGroup => {
                self.resolve_release_group_mbid(view, &mbid, include_editions)
                    .await
            }
            MbidHint::Unknown => match self
                .resolve_release_group_mbid(view, &mbid, include_editions)
                .await
            {
                Ok(target) => Ok(target),
                Err(CatalogError::NotFound) => {
                    self.resolve_release_mbid(view, &mbid, include_editions)
                        .await
                }
                Err(error) => Err(error),
            },
        }
    }

    async fn resolve_release_group_mbid(
        &self,
        view: &LibraryView,
        mbid: &str,
        include_editions: bool,
    ) -> Result<ResolvedAlbumTarget, CatalogError> {
        let basic = self.album_basic(view, mbid).await?;
        let (track_counts, formats) = if include_editions {
            self.group_edition_hints(&basic.musicbrainz_id).await
        } else {
            (Vec::new(), Vec::new())
        };
        Ok(ResolvedAlbumTarget {
            release_group_mbid: basic.musicbrainz_id,
            release_mbid: None,
            title: basic.title,
            artist: non_empty_str(&basic.artist_name),
            year: basic.year,
            album_type: basic.album_type,
            disambiguation: basic.disambiguation,
            track_counts,
            matched_release_track_count: None,
            formats,
            in_library: basic.in_library,
        })
    }

    async fn resolve_release_mbid(
        &self,
        view: &LibraryView,
        mbid: &str,
        include_editions: bool,
    ) -> Result<ResolvedAlbumTarget, CatalogError> {
        use droppedneedle_providers::musicbrainz::cache::cached_release;
        use droppedneedle_providers::musicbrainz::normalize_mb_id;

        let (client, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        let outcome = cached_release(self.upstream().cache(), &client, &namespace, mbid)
            .await
            .map_err(mb_error)?;
        let Some(lookup) = outcome.value else {
            return Err(CatalogError::NotFound);
        };
        let release = lookup.entity;
        let release_group_mbid = release
            .release_group
            .as_ref()
            .map(|group| normalize_mb_id(&group.id))
            .unwrap_or_default();
        if !is_mbid(&release_group_mbid) {
            return Err(CatalogError::NotFound);
        }
        let matched_count = release
            .media
            .iter()
            .filter(|medium| !medium.format.as_deref().is_some_and(is_video_format))
            .map(|medium| {
                if medium.tracks.is_empty() {
                    medium.track_count.unwrap_or(0)
                } else {
                    u32::try_from(medium.tracks.len()).unwrap_or(u32::MAX)
                }
            })
            .sum::<u32>();
        let matched_release_track_count = (matched_count > 0).then_some(matched_count);
        let release_year = release
            .release_group
            .as_ref()
            .and_then(|group| group.first_release_date.as_deref())
            .or(release.date.as_deref())
            .and_then(|date| date.get(..4))
            .and_then(|year| year.parse::<i32>().ok());
        let mut formats = Vec::new();
        for medium in &release.media {
            if let Some(format) = medium.format.as_deref().and_then(non_empty_str)
                && !formats.contains(&format)
            {
                formats.push(format);
            }
        }
        let mut target = ResolvedAlbumTarget {
            release_group_mbid: release_group_mbid.clone(),
            release_mbid: Some(release.id.to_ascii_lowercase()),
            title: release
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_default(),
            artist: non_empty_str(&mapping::full_credit(&release.artist_credit)),
            year: release_year,
            album_type: release
                .release_group
                .as_ref()
                .and_then(|group| group.primary_type.clone()),
            disambiguation: non_empty_str(release.disambiguation.as_deref().unwrap_or_default()),
            track_counts: matched_release_track_count.into_iter().collect(),
            matched_release_track_count,
            formats,
            in_library: false,
        };
        if let Ok(basic) = self.album_basic(view, &release_group_mbid).await {
            if target.title.trim().is_empty() {
                target.title = basic.title;
            }
            if target.artist.is_none() {
                target.artist = non_empty_str(&basic.artist_name);
            }
            if target.year.is_none() {
                target.year = basic.year;
            }
            if target.album_type.is_none() {
                target.album_type = basic.album_type;
            }
            if target.disambiguation.is_none() {
                target.disambiguation = basic.disambiguation;
            }
            target.in_library = basic.in_library;
        }
        if include_editions {
            let (track_counts, edition_formats) =
                self.group_edition_hints(&release_group_mbid).await;
            if !track_counts.is_empty() {
                target.track_counts = track_counts;
            }
            for format in edition_formats {
                if !target.formats.contains(&format) {
                    target.formats.push(format);
                }
            }
        }
        Ok(target)
    }

    /// Edition track counts and formats for `mbid`: read from the cached
    /// group lookup when it lists fewer than 25 releases, else from the
    /// editions index. Failures degrade to empty hints.
    async fn group_edition_hints(&self, mbid: &str) -> (Vec<u32>, Vec<String>) {
        match self
            .group_detail_at(mbid, RequestPriority::UserInitiated)
            .await
        {
            Ok(Some(group)) if group.releases.len() < album::GROUP_LOOKUP_RELEASE_CAP => {
                let mut track_counts: Vec<u32> = group
                    .releases
                    .iter()
                    .map(|release| release.track_count)
                    .filter(|&count| count > 0)
                    .collect();
                track_counts.sort_unstable();
                track_counts.dedup();
                let mut formats = Vec::new();
                for release in &group.releases {
                    for format in &release.formats {
                        if let Some(format) = non_empty_str(format)
                            && !formats.contains(&format)
                        {
                            formats.push(format);
                        }
                    }
                }
                (track_counts, formats)
            }
            _ => match self.album_editions(mbid).await {
                Ok(editions) => collect_edition_hints(&editions.items, None),
                Err(error) => {
                    tracing::info!(
                        mbid = %mbid,
                        %error,
                        "resolve-mbid editions lookup unavailable; returning basic group details"
                    );
                    (Vec::new(), Vec::new())
                }
            },
        }
    }

    /// Where the artist MBIDs the server holds among `mbids` stand for
    /// `view`, failing soft like [`Self::album_flags`].
    pub(crate) async fn artist_flags(
        &self,
        view: &LibraryView,
        mbids: &[String],
    ) -> HashMap<String, LibraryPlace> {
        if mbids.is_empty() {
            return HashMap::new();
        }
        self.local()
            .artist_places(view, mbids)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "library artist flags failed; showing none");
                HashMap::new()
            })
    }
}

/// One non-empty trimmed string, else none.
fn non_empty_str(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Distinct track counts and formats from editions, plus an optional extra
/// release track count.
fn collect_edition_hints(
    items: &[models::AlbumEditionItem],
    extra_count: Option<u32>,
) -> (Vec<u32>, Vec<String>) {
    let mut track_counts: Vec<u32> = items
        .iter()
        .map(|item| item.track_count)
        .filter(|&count| count > 0)
        .collect();
    if let Some(count) = extra_count.filter(|&count| count > 0) {
        track_counts.push(count);
    }
    track_counts.sort_unstable();
    track_counts.dedup();
    let mut formats = Vec::new();
    for item in items {
        for raw in &item.media_formats {
            if let Some(format) = non_empty_str(raw)
                && !formats.contains(&format)
            {
                formats.push(format);
            }
        }
    }
    (track_counts, formats)
}

/// Where a page's answer came from: MusicBrainz, or the library's copy
/// while MusicBrainz was down.
pub(super) enum Answer<M, L> {
    /// MusicBrainz answered.
    MusicBrainz(M),
    /// MusicBrainz was unavailable and the library holds a copy.
    Library(L),
}

/// Map a failed MusicBrainz lookup onto the catalog error. An id
/// MusicBrainz rejects (its 400 "Invalid mbid.") is the caller's fault;
/// everything else means MusicBrainz could not answer. The executor has
/// already retried what may be retried within a page's budget.
fn mb_error(error: ProviderError) -> CatalogError {
    match error {
        ProviderError::BadRequest { status: 400, .. } => {
            CatalogError::Invalid("MusicBrainz does not accept this id".to_owned())
        }
        other => CatalogError::Unavailable(other),
    }
}

/// Map a failed MusicBrainz search or browse onto the catalog error: a
/// rejected query is not an id the caller got wrong, so every failure means
/// MusicBrainz could not answer.
fn mb_search_error(error: ProviderError) -> CatalogError {
    CatalogError::Unavailable(error)
}

/// Record a MusicBrainz outage in the request's degradation context.
fn record_mb_down(cause: &CatalogError) {
    if matches!(cause, CatalogError::Unavailable(_)) {
        droppedneedle_providers::record_current(
            "musicbrainz",
            droppedneedle_providers::IntegrationStatus::Error,
            false,
        );
    }
}

/// True for a MusicBrainz id shape (`8-4-4-4-12` hex).
pub use droppedneedle_kernel::text::is_mbid;

/// A recording id as it is kept and sent: lowercase, and `None` for anything
/// that is not an MBID.
pub fn clean_recording(value: &str) -> Option<String> {
    droppedneedle_kernel::text::normalize_mbid(value)
}

// Cache lifetimes are fixed in code, not settings: one policy per kind of
// answer for every install. The provider cache holds the shared ones;
// these are the catalog's own.

/// Plugin details: an hour, so a plugin's new answers show up soon.
const PLUGIN_DETAILS: Policy = Policy {
    fresh: Duration::from_secs(3600),
    miss: Duration::from_secs(3600),
};
/// Wikipedia and Wikidata biographies: a week found, a day missing.
const BIOGRAPHY: Policy = Policy {
    fresh: Duration::from_secs(7 * 86400),
    miss: Duration::from_secs(24 * 3600),
};
/// Purchase options: a week.
const PURCHASE: Policy = Policy {
    fresh: Duration::from_secs(7 * 86400),
    miss: Duration::from_secs(7 * 86400),
};

/// Dependencies the routes need. Clone shares them.
#[derive(Clone)]
pub struct CatalogDeps {
    /// The service.
    pub catalog: Catalog,
}

/// The artist and album routes at their full `/api/v3` paths, for any
/// signed-in user. Path parameter names match the follow and edition
/// routes mounted on the same prefixes (the router requires one name per
/// segment).
pub fn routes() -> Routes<CatalogDeps> {
    use handlers::*;

    Routes::new()
        .user(routes!(labels::search_labels))
        .user(routes!(labels::label))
        .user(routes!(labels::label_releases))
        .user(routes!(artist))
        .user(routes!(artist_extended))
        .user(routes!(artist_releases))
        .user(routes!(owned_releases))
        .user(routes!(similar_artists))
        .user(routes!(top_songs))
        .user(routes!(top_albums))
        .user(routes!(artist_purchase_options))
        .user(routes!(album_basic))
        .user(routes!(album_resolve_mbid))
        .user(routes!(album_tracks))
        .user(routes!(album_track_popularity))
        .user(routes!(album_editions))
        .user(routes!(edition_tracks))
        .user(routes!(album_refresh))
        .user(routes!(similar_albums))
        .user(routes!(album_plugin_details))
        .user(routes!(more_by_artist))
        .user(routes!(album_about))
        .user(routes!(album_purchase_options))
}
