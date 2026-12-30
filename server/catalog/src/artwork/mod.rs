//! Cover art: local files first, then the Cover Art Archive, through a
//! bounded disk cache.
//!
//! Resolution order:
//!
//! 1. With `prefer_local_cover_art` on (the default), the album's own art
//!    wins: the folder image or embedded picture the library scan recorded
//!    (see [`local`]).
//! 2. Otherwise, or when there is none, the Cover Art Archive front cover at
//!    the requested size. The archive renders 500 and 1200 pixel thumbnails
//!    itself. A 250 or 375 is scaled down from the 500, so one archive trip
//!    serves all three sizes.
//! 3. With the preference off, local art is the fallback when the archive
//!    has nothing.
//!
//! Local art larger than the asked size (250, 375, 500 or 1200) is scaled
//! down once (see [`resize`]) and only the rendition is cached, under a key
//! that carries the file's path and stat. A grid tile then costs a stat and
//! a small read; the original is opened again only when its stat changes.
//! A full-size request reads the file. Originals stay out of the cache, so
//! they never push downloaded covers out; art already no larger than the
//! asked size is kept as that size's rendition. A rendition is a JPEG
//! unless the picture has real transparency. Rendition and mosaic keys
//! carry the version of that rule (`RENDITION_VERSION`), so a rendition
//! made by an older rule, such as the lossless PNG once kept for every
//! PNG, is never served again.
//!
//! Every image lands in the content-addressed [`cache`], so a cover is
//! fetched from the archive once and served from disk afterwards, and a
//! "no art" answer is remembered for a while instead of asked again. A
//! fetch that learned nothing (the archive down or refusing, or our own
//! limiter turning it down) is never taken for "no art": the routes answer
//! 202 and the cover is asked for again after [`OUTAGE_TTL_SECS`].
//! Concurrent requests for the same cover share one fetch. A page never
//! joins a background fetch, which queues behind every page at the
//! archive; it starts its own. A fetch that
//! outlasts [`WARM_WAIT`] keeps running in the background while the web
//! route answers 202 ("warming"), which the frontend polls. An original
//! may take up to [`ORIGINAL_DEADLINE`] to arrive, background originals
//! at most [`ORIGINAL_PERMITS`] at a time.
//!
//! Artist images come from TheAudioDB's artist thumbnail, else the Commons
//! portrait of the one Wikidata item carrying the artist's MBID, matched by
//! exact id. A page reads TheAudioDB from the cache only; a miss queues a background fill (see [`warm`]) and the page
//! goes on to Wikidata. A Commons portrait keeps its author and licence in
//! its cache record, which the credit route reads. The catalog names the
//! candidate URLs through
//! [`ArtistImageSource`]; the image itself is downloaded once, from an
//! allowed host only (see
//! [`check_image_url`](droppedneedle_providers::images::check_image_url)),
//! stored full size, and scaled down per requested size like local art. A
//! grid of artists never waits on the lookups: past [`WARM_WAIT`] the route
//! answers 202 and the resolve finishes in the background, at most
//! [`ARTIST_RESOLVE_PERMITS`] at a time.
//!
//! TheAudioDB album thumbnails, fetched by the library precache, stand in
//! for a release group's cover when neither the album's own art nor the
//! archive has one.
//!
//! A library artist with no MusicBrainz link is pictured by a mosaic of
//! their own albums' local art, drawn here and cached like a rendition
//! under the covers' identities and file stats.

mod artist_fetch;
pub mod cache;
pub mod covers;
pub mod covers_debug;
mod covers_fetch;
pub mod local;
pub mod remote;
pub mod resize;
pub(crate) mod sql;
#[cfg(test)]
mod tests;
pub mod warm;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;

use crate::artwork::covers::{
    CoverArt, CoverBytes, CoverLookup, CoverOrigin, RefreshCoverError, RefreshCoverResult,
    RefreshCoverTarget,
};
use crate::local::stores::StoreError;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
use droppedneedle_providers::coverart::{DownloadSize, EntityKind, ORIGINAL_DEADLINE};
use droppedneedle_providers::images::ImageClient;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::wikidata::CommonsImage;
use droppedneedle_providers::{RequestPriority, Singleflight};

use self::artist_fetch::{artist_size, resize_and_store};
use self::cache::{ArtworkCache, CreditSource, ImageCredit, KeyEntry};
use self::local::{LocalArt, LocalArtwork, local_art_stamp};
use self::remote::RemoteCovers;

/// Source label for Cover Art Archive bytes; the routes give these the
/// short cache window.
pub const CAA_SOURCE: &str = "cover-art-archive";
/// How long a warm job gives its page's images to start before checking
/// whether the page is still fetching.
pub const PAGE_SETTLE: Duration = Duration::from_secs(2);
/// How long the web routes wait for an archive fetch before answering 202.
/// A typical fetch takes about 1.8 s (probed 2026-10-19), which this wait
/// covers. Past it, the 202 frees the browser connection, which matters on
/// plain HTTP/1.1, where a browser opens six connections per host.
pub const WARM_WAIT: Duration = Duration::from_millis(2_500);
/// How long compat clients (which cannot poll) wait for an archive fetch.
pub const COMPAT_WAIT: Duration = Duration::from_secs(20);
/// Total time budget for an explicit admin per-album Cover Art Archive refresh.
pub const REFRESH_WAIT: Duration = Duration::from_secs(20);
/// The archive said it has no cover: ask again after seven days.
pub const MISS_TTL_SECS: u64 = 7 * 24 * 3600;
/// A source could not be asked (down, refusing, or resting after
/// failures): nothing is known about the art, so the routes answer
/// "warming" and ask again after one rest of the provider's row.
pub const OUTAGE_TTL_SECS: u64 = 30;
/// The archive sent an image too large to use: ask again after 15 minutes.
pub const UNUSABLE_TTL_SECS: u64 = 900;
/// Longest one archive fetch runs, waits for its turn included, once no
/// page waits on it. Past it the fetch ends and counts as unreachable.
pub const FLIGHT_LIMIT: Duration = Duration::from_secs(30);
/// [`FLIGHT_LIMIT`] for an original, timed from its download slot (see
/// [`ORIGINAL_PERMITS`]): the provider's [`ORIGINAL_DEADLINE`] and a
/// little more, so the call ends (and is counted) there first.
pub const ORIGINAL_FLIGHT_LIMIT: Duration = Duration::from_secs(ORIGINAL_DEADLINE.as_secs() + 5);
/// Background originals downloading at once: each may hold up to
/// [`MAX_REMOTE_BYTES`] for up to [`ORIGINAL_DEADLINE`], so a run over many
/// albums waits its turn rather than holding hundreds of megabytes. The
/// wait for a turn is not timed; a person's ask (one per click) and
/// thumbnails never wait for one.
pub const ORIGINAL_PERMITS: usize = 2;
/// [`FLIGHT_LIMIT`] for an artist image resolve, which asks several
/// providers in turn.
pub const ARTIST_FLIGHT_LIMIT: Duration = Duration::from_secs(60);
/// Local art resizes decoding at once; each can hold up to 160 MiB in memory.
pub const RESIZE_PERMITS: usize = 2;
/// Largest archive image accepted.
pub const MAX_REMOTE_BYTES: usize = 20 * 1024 * 1024;
/// Source label for artist images.
pub const ARTIST_SOURCE: &str = "artist-image";
/// Source label for TheAudioDB album thumbnails served as covers.
pub const AUDIODB_SOURCE: &str = "audiodb";
/// Source label for a library artist's mosaic of album covers.
pub const MOSAIC_SOURCE: &str = "mosaic";
/// Albums whose art a library artist's mosaic may draw on: the first four
/// that decode among these are used, so a broken cover is passed over.
const MOSAIC_CANDIDATES: usize = 8;
/// How long a precache run waits for one image before moving on (the
/// fetch keeps going in the background).
pub const PRECACHE_WAIT: Duration = Duration::from_secs(60);
/// Artist images resolved at once. Each resolve asks Wikidata, which takes
/// one request at a time, and then Wikimedia Commons (MusicBrainz too when
/// Wikidata has no match), so more would only queue.
pub const ARTIST_RESOLVE_PERMITS: usize = 4;

/// What the cover cache knows is missing, so a view can tell the web UI
/// not to ask a cover route that would answer 404. Every answer is false
/// while the cache index is not loaded.
#[derive(Debug, Clone, Copy, Default)]
pub struct KnownMissing<'a> {
    cache: Option<&'a ArtworkCache>,
}

impl<'a> KnownMissing<'a> {
    /// What `cache` knows is missing, read from memory. Starts the background
    /// index load on first call and answers false until it is ready.
    #[must_use]
    pub fn from_cache(cache: &'a ArtworkCache) -> Self {
        Self {
            cache: cache.loaded_or_start().then_some(cache),
        }
    }

    /// Whether the release-group route answers 404 for the 250 and 500
    /// px covers: the archive's "no art" answer for the 500 file or the
    /// release group's shared miss marker is fresh and no TheAudioDB
    /// thumbnail stands in. Local art of the group's albums is the caller's
    /// to check.
    #[must_use]
    pub fn release_group_cover(&self, mbid: &str) -> bool {
        let mbid = mbid.trim().to_ascii_lowercase();
        let Some(cache) = self.cache else {
            return false;
        };
        let key_500 = caa_key(EntityKind::ReleaseGroup, &mbid, DownloadSize::Size500);
        is_valid_mbid(&mbid)
            && !cache.holds(&key_500)
            && (cache.knows_missing(&key_500)
                || cache.knows_missing(&caa_miss_key(EntityKind::ReleaseGroup, &mbid)))
            && !cache.holds(&audiodb_cover_key(&mbid))
    }

    /// Whether the release route answers 404 for the 250 and 500 px covers:
    /// the archive's "no art" answer for the 500 file (or the release's
    /// shared miss marker) is fresh.
    #[must_use]
    pub fn release_cover(&self, mbid: &str) -> bool {
        let mbid = mbid.trim().to_ascii_lowercase();
        let Some(cache) = self.cache else {
            return false;
        };
        if !is_valid_mbid(&mbid) {
            return false;
        }
        let key_500 = caa_key(EntityKind::Release, &mbid, DownloadSize::Size500);
        !cache.holds(&key_500)
            && (cache.knows_missing(&key_500)
                || cache.knows_missing(&caa_miss_key(EntityKind::Release, &mbid)))
    }

    /// Whether the artist route answers 404: the artist's "no picture"
    /// answer is fresh.
    #[must_use]
    pub fn artist_image(&self, mbid: &str) -> bool {
        let mbid = mbid.trim().to_ascii_lowercase();
        let Some(cache) = self.cache else {
            return false;
        };
        is_valid_mbid(&mbid) && cache.knows_missing(&artist_key(&mbid))
    }
}

/// One artist picture to try, with the credit its source asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistImageCandidate {
    /// Where to download it.
    pub url: String,
    /// Stored with the picture. Only Commons portraits carry one.
    pub credit: Option<ImageCredit>,
}

impl ArtistImageCandidate {
    /// A picture whose source asks for no credit.
    #[must_use]
    pub fn uncredited(url: String) -> Self {
        Self { url, credit: None }
    }

    /// A Commons portrait with the credit its file page gives.
    #[must_use]
    pub fn commons(image: CommonsImage) -> Self {
        Self {
            url: image.url,
            credit: image.credit.map(|credit| ImageCredit {
                source: CreditSource::WikimediaCommons,
                author: credit.author,
                licence: credit.licence,
                licence_url: credit.licence_url,
                file_url: credit.file_url,
            }),
        }
    }
}

/// Candidate artist images, best first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistImageCandidates {
    /// Pictures to try in order: TheAudioDB thumbnail, then the Wikimedia
    /// Commons portrait.
    pub images: Vec<ArtistImageCandidate>,
    /// A source could not answer, so "no image" is not settled yet and is
    /// asked again sooner.
    pub incomplete: bool,
}

/// Names the image URLs an artist has. The catalog implements it; lookups
/// it makes are cached and paced there.
pub trait ArtistImageSource: Send + Sync {
    /// Candidate URLs for one artist (lowercase MBID), asking the
    /// providers at `priority`.
    fn candidates<'a>(
        &'a self,
        artist_mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, ArtistImageCandidates>;

    /// Fetch and cache, at background priority, the sources a page only
    /// reads from the cache (TheAudioDB). True when they name a picture.
    fn fill<'a>(&'a self, artist_mbid: &'a str) -> BoxFuture<'a, bool>;
}

/// Whether `prefer_local_cover_art` is on now, so a settings change applies
/// to the next request. Local art wins when the section cannot be read.
fn prefers_local(settings: &Live<AdvancedSettings>) -> bool {
    match settings.get() {
        Ok(settings) => settings.prefer_local_cover_art,
        Err(error) => {
            tracing::warn!(%error, "cannot read advanced settings; preferring local art");
            true
        }
    }
}

/// The production [`CoverArt`].
#[derive(Clone)]
pub struct ArtworkService {
    cache: ArtworkCache,
    local: LocalArtwork,
    remote: Arc<dyn RemoteCovers>,
    settings: Live<AdvancedSettings>,
    pub(crate) flights: Singleflight<Fetched>,
    resizes: Singleflight<Option<Rendition>>,
    mosaics: Singleflight<MosaicBuild>,
    resize_permits: Arc<tokio::sync::Semaphore>,
    original_permits: Arc<tokio::sync::Semaphore>,
    images: Arc<ImageClient>,
    artist_source: Arc<dyn ArtistImageSource>,
    pub(crate) artist_flights: Singleflight<Fetched>,
    artist_permits: Arc<tokio::sync::Semaphore>,
}

/// A cover that cannot be answered yet: an archive fetch for it is still
/// running, or the archive could not be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverPending;

/// The archive could not answer, so it is safe to use another source while
/// keeping a missing result retryable.
struct ArchiveUnavailable;

/// Which local art a cover lookup may draw from.
#[derive(Clone, Copy)]
enum LocalArtScope<'a> {
    /// Any local album linked to the queried MBID (`release-group` / `release` routes).
    ByMbid,
    /// Strictly the queried local album's own art, never borrowing a sibling copy's.
    Exact(Option<&'a LocalArt>),
}

/// What one fetch or resolve learned.
#[derive(Debug, Clone)]
pub(crate) enum Fetched {
    /// The image, now stored.
    Found(CoverBytes),
    /// The source has none.
    Missing,
    /// The source could not be asked; nothing is known.
    Unreachable,
}

impl Fetched {
    fn lookup(&self) -> CoverLookup {
        match self {
            Self::Found(cover) => CoverLookup::Found(cover.clone()),
            Self::Missing => CoverLookup::Missing,
            Self::Unreachable => CoverLookup::Warming,
        }
    }
}

/// A scaled-down copy of local art.
#[derive(Debug, Clone)]
struct Rendition {
    bytes: Vec<u8>,
    content_type: String,
    hash: String,
}

/// What drawing an artist's mosaic came to.
#[derive(Debug, Clone)]
enum MosaicBuild {
    /// The mosaic, now stored.
    Built(Rendition),
    /// Only the candidate at this index decoded.
    Single(usize),
    /// None of the candidates decoded.
    Nothing,
}

impl ArtworkService {
    /// Wire the service: album covers from `remote`, artist images named
    /// by `artist_source` and downloaded, with AudioDB thumbnails, through
    /// `images`. `settings` says, per request, whether local art comes
    /// first.
    pub fn new(
        cache: ArtworkCache,
        local: LocalArtwork,
        remote: Arc<dyn RemoteCovers>,
        settings: Live<AdvancedSettings>,
        images: Arc<ImageClient>,
        artist_source: Arc<dyn ArtistImageSource>,
    ) -> Self {
        Self {
            cache,
            local,
            remote,
            settings,
            flights: Singleflight::new(),
            resizes: Singleflight::new(),
            mosaics: Singleflight::new(),
            resize_permits: Arc::new(tokio::sync::Semaphore::new(RESIZE_PERMITS)),
            original_permits: Arc::new(tokio::sync::Semaphore::new(ORIGINAL_PERMITS)),
            images,
            artist_source,
            artist_flights: Singleflight::new(),
            artist_permits: Arc::new(tokio::sync::Semaphore::new(ARTIST_RESOLVE_PERMITS)),
        }
    }

    /// Whether an album's own art comes before the Cover Art Archive now,
    /// as the next cover read will decide it.
    pub fn prefers_local_art(&self) -> bool {
        prefers_local(&self.settings)
    }

    /// The disk cache, for the admin stats and clears.
    pub fn cache(&self) -> &ArtworkCache {
        &self.cache
    }

    /// What the cache knows is missing, read from memory. Before the cache
    /// index is loaded it knows nothing, and the first call starts the load
    /// in the background, so a page never waits on the disk.
    pub fn known_missing(&self) -> KnownMissing<'_> {
        KnownMissing::from_cache(&self.cache)
    }

    /// True when `key` holds an image still on disk, or a fresh marker.
    async fn settled(&self, key: &str) -> bool {
        match self.cache.key(key).await {
            Some(KeyEntry::Hit { hash, .. }) => self.cache.has_blob(&hash).await,
            Some(KeyEntry::Miss { until } | KeyEntry::Unreachable { until }) => {
                until > self.cache.unix_now()
            }
            None => false,
        }
    }

    /// Wait, up to `limit`, until no page is fetching an image, so a page's
    /// warm job does not reach the providers alongside the page itself. A
    /// page's images start a moment after its data, so the wait first
    /// gives them [`PAGE_SETTLE`] to begin.
    pub async fn after_page_fetches(&self, limit: Duration) {
        let started = tokio::time::Instant::now();
        tokio::time::sleep(PAGE_SETTLE.min(limit)).await;
        while started.elapsed() < limit
            && (self.flights.any_running("page:").await
                || self.artist_flights.any_running("page:").await)
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// A cached image by key, labelled with `source` and `origin`.
    async fn cached_image(
        &self,
        key: &str,
        source: &str,
        origin: CoverOrigin,
    ) -> Option<CoverBytes> {
        let Some(KeyEntry::Hit { hash, content_type }) = self.cache.key(key).await else {
            return None;
        };
        let bytes = self.cache.blob(&hash).await?;
        Some(CoverBytes {
            bytes,
            content_type,
            source: source.to_owned(),
            origin,
            hash,
            version: None,
        })
    }

    /// `original` scaled down to `size` (`None` is full size), the rendition
    /// cached by the original's hash.
    async fn sized(&self, original: CoverBytes, size: Option<&str>) -> CoverBytes {
        let Some(max) = size.and_then(|size| size.parse::<u32>().ok()) else {
            return original;
        };
        let key = format!("rendition:{RENDITION_VERSION}:{}:{max}", original.hash);
        if let Some(KeyEntry::Hit { hash, content_type }) = self.cache.key(&key).await
            && let Some(bytes) = self.cache.blob(&hash).await
        {
            return CoverBytes {
                bytes,
                content_type,
                hash,
                ..original
            };
        }
        // One resize per rendition at a time, and at most a few overall.
        let cache = self.cache.clone();
        let permits = self.resize_permits.clone();
        let source = original.bytes.clone();
        let (original_hash, original_type) = (original.hash.clone(), original.content_type.clone());
        let flight_key = key.clone();
        let rendition = self
            .resizes
            .run(&flight_key, move || async move {
                Ok(resize_and_store(
                    cache,
                    permits,
                    key,
                    source,
                    max,
                    original_hash,
                    original_type,
                )
                .await)
            })
            .await;
        match rendition.as_deref() {
            Ok(Some(rendition)) => CoverBytes {
                bytes: rendition.bytes.clone(),
                content_type: rendition.content_type.clone(),
                hash: rendition.hash.clone(),
                ..original
            },
            Ok(None) | Err(_) => original,
        }
    }
}

/// Version of the rule renditions are encoded by, carried in every
/// rendition and mosaic key. Bump it when the encoding changes, so a
/// rendition made by the old rule misses and is made again.
const RENDITION_VERSION: u32 = 2;

/// Revision stamp for a local art row: always verifies the file still exists
/// beneath the library root via one `stat`, then keys embedded art by its
/// scanned `content_hash` (when non-empty) so non-art tag edits and renames
/// reuse the cached rendition without decoding audio, while folder images stay
/// stat-keyed so on-disk replacements bust the cache immediately.
async fn local_art_revision(art: &LocalArt) -> Option<String> {
    let stat = local_art_stamp(art).await?;
    if (art.source == "embedded" || art.source == "manual")
        && let Some(hash) = art.content_hash.as_deref().filter(|hash| !hash.is_empty())
    {
        return Some(format!("hash:{hash}"));
    }
    Some(stat)
}

/// Cache key of a local art rendition: embedded and manual art keyed by content
/// hash omit the file path so renames, non-art tag edits, and content-addressed
/// manual covers stay warm; folder art keeps path + stat so replaced images
/// miss and re-encode.
fn local_rendition_key(art: &LocalArt, rev: &str, max: u32) -> String {
    if (art.source == "embedded" || art.source == "manual") && rev.starts_with("hash:") {
        return format!("local:{RENDITION_VERSION}:{}:{rev}:{max}", art.source);
    }
    format!(
        "local:{RENDITION_VERSION}:{}:{}:{rev}:{max}",
        art.source,
        art.path.to_string_lossy()
    )
}

/// Cache key of an artist's full-size image.
fn artist_key(mbid: &str) -> String {
    format!("artist:{}", mbid.trim().to_ascii_lowercase())
}

/// Cache key of TheAudioDB's thumbnail for a release group.
fn audiodb_cover_key(mbid: &str) -> String {
    format!(
        "{}release-group:{}",
        self::cache::AUDIODB_KEY_PREFIX,
        mbid.trim().to_ascii_lowercase()
    )
}

/// Largest artist image kept: downloads are scaled down to this before
/// they are stored, so artist pictures do not crowd covers out of the
/// size-bounded cache.
pub const ARTIST_STORED_MAX: u32 = 1200;

/// Cache key for one Cover Art Archive file.
fn caa_key(entity: EntityKind, mbid: &str, size: DownloadSize) -> String {
    format!("caa:{}:{mbid}:{}", entity.path(), size.label())
}

/// Shared size-independent Cover Art Archive miss key: a 404 means the entity
/// has no front cover at any resolution.
fn caa_miss_key(entity: EntityKind, mbid: &str) -> String {
    format!("caa:{}:{mbid}:miss", entity.path())
}

impl CoverArt for ArtworkService {
    fn release_group_cover<'a>(
        &'a self,
        release_group_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, CoverLookup> {
        Box::pin(self.mbid_cover(
            EntityKind::ReleaseGroup,
            release_group_id,
            size,
            WARM_WAIT,
            RequestPriority::ImageFetch,
        ))
    }

    fn release_cover<'a>(
        &'a self,
        release_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, CoverLookup> {
        Box::pin(self.mbid_cover(
            EntityKind::Release,
            release_id,
            size,
            WARM_WAIT,
            RequestPriority::ImageFetch,
        ))
    }

    fn artist_image<'a>(
        &'a self,
        artist_id: &'a str,
        size_px: Option<u32>,
    ) -> BoxFuture<'a, CoverLookup> {
        Box::pin(async move {
            let mbid = artist_id.trim().to_ascii_lowercase();
            if !is_valid_mbid(&mbid) {
                return CoverLookup::Missing;
            }
            match self
                .artist_original(&mbid, WARM_WAIT, RequestPriority::ImageFetch)
                .await
            {
                CoverLookup::Found(original) => {
                    CoverLookup::Found(self.sized(original, artist_size(size_px)).await)
                }
                other => other,
            }
        })
    }

    fn artist_image_credit<'a>(&'a self, artist_id: &'a str) -> BoxFuture<'a, Option<ImageCredit>> {
        Box::pin(self.artist_credit(artist_id))
    }

    fn album_cover<'a>(
        &'a self,
        album_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<CoverBytes>, StoreError>> {
        Box::pin(async move {
            Ok(
                match self.album_cover_lookup(album_id, size, COMPAT_WAIT).await? {
                    CoverLookup::Found(cover) => Some(cover),
                    CoverLookup::Warming | CoverLookup::Missing => None,
                },
            )
        })
    }

    fn preferred_album_cover<'a>(
        &'a self,
        album_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, Result<CoverLookup, StoreError>> {
        Box::pin(self.album_cover_lookup(album_id, size, WARM_WAIT))
    }

    fn local_album_art<'a>(
        &'a self,
        album_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, Option<CoverBytes>> {
        Box::pin(async move {
            match self.local.album(album_id).await {
                Ok(Some(context)) => match &context.local {
                    Some(art) => self.serve_local(art, size).await,
                    None => None,
                },
                Ok(None) => None,
                Err(error) => {
                    tracing::warn!(%error, "album art lookup failed");
                    None
                }
            }
        })
    }

    fn local_artist_art<'a>(
        &'a self,
        artist_id: &'a str,
        size: Option<&'a str>,
    ) -> BoxFuture<'a, Option<CoverBytes>> {
        Box::pin(async move {
            match self.local.by_artist(artist_id, MOSAIC_CANDIDATES).await {
                Ok(arts) => self.artist_mosaic(arts, size).await,
                Err(error) => {
                    tracing::warn!(%error, "artist art lookup failed");
                    None
                }
            }
        })
    }

    fn refresh_album_cover<'a>(
        &'a self,
        target: RefreshCoverTarget,
    ) -> BoxFuture<'a, Result<RefreshCoverResult, RefreshCoverError>> {
        Box::pin(ArtworkService::refresh_album_cover(self, target))
    }
}
