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

pub mod cache;
pub mod covers;
pub mod covers_debug;
pub mod local;
pub mod remote;
pub mod resize;
pub(crate) mod sql;
pub mod warm;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;

use crate::artwork::covers::{
    CoverArt, CoverBytes, CoverLookup, CoverOrigin, CoverRefreshOutcome, RefreshCoverError,
    RefreshCoverResult, RefreshCoverTarget,
};
use crate::local::stores::StoreError;
use droppedneedle_providers::coverart::{
    ArtworkBytes, DownloadSize, EntityKind, ORIGINAL_DEADLINE,
};
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::wikidata::CommonsImage;
use droppedneedle_providers::{PayloadKind, ProviderError, RequestPriority, Singleflight};

use self::cache::{ArtworkCache, CreditSource, ImageCredit, KeyEntry, sha256_hex};
use self::local::{LocalArt, LocalArtwork, local_art_stamp, read_local_art};
use self::remote::{ImageFetch, RemoteCovers, RemoteImages};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;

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
    images: Arc<dyn RemoteImages>,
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
        images: Arc<dyn RemoteImages>,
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

    /// Build (or fetch from disk cache) a 2x2 JPEG playlist mosaic from four
    /// ordered covers, throttled through [`Self::resize_permits`] and
    /// singleflighted under `self.mosaics`. Cover hashes keep their tile order
    /// in the cache key so playlists with different ordering never alias.
    pub async fn playlist_mosaic(
        &self,
        covers: Vec<(Vec<u8>, String)>,
        side: u32,
    ) -> Option<(Vec<u8>, String)> {
        if covers.len() < 4 || side == 0 {
            return None;
        }
        let hashes: [String; 4] = std::array::from_fn(|i| sha256_hex(&covers[i].0));
        let key = format!(
            "playlist-mosaic:{RENDITION_VERSION}:{side}:{}:{}:{}:{}",
            hashes[0], hashes[1], hashes[2], hashes[3]
        );
        if let Some(KeyEntry::Hit {
            hash, content_type, ..
        }) = self.cache.key(&key).await
            && let Some(bytes) = self.cache.blob(&hash).await
        {
            return Some((bytes, content_type));
        }
        let cache = self.cache.clone();
        let permits = Arc::clone(&self.resize_permits);
        let flight_key = key.clone();
        let build = self
            .mosaics
            .run(&flight_key, move || async move {
                Ok(build_playlist_mosaic(cache, permits, key, covers, side).await)
            })
            .await;
        match build.as_deref() {
            Ok(MosaicBuild::Built(mosaic)) => {
                Some((mosaic.bytes.clone(), mosaic.content_type.clone()))
            }
            Ok(MosaicBuild::Single(_) | MosaicBuild::Nothing) => None,
            Err(error) => {
                tracing::warn!(%error, "playlist mosaic task failed");
                None
            }
        }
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

    /// The credit stored with the artist's image, while the image is held.
    pub async fn artist_credit(&self, artist_mbid: &str) -> Option<ImageCredit> {
        let mbid = artist_mbid.trim().to_ascii_lowercase();
        if !is_valid_mbid(&mbid) {
            return None;
        }
        self.cache.credit(&artist_key(&mbid)).await
    }

    /// Whether the artist's image question is settled in the cache: an
    /// image, or a "none" that has not expired.
    pub async fn artist_image_cached(&self, artist_mbid: &str) -> bool {
        self.settled(&artist_key(artist_mbid)).await
    }

    /// Resolve and cache the artist's image now (the precache and the
    /// page warm jobs, at background priority), waiting up to
    /// [`PRECACHE_WAIT`]. True when an image is cached.
    pub async fn warm_artist_image(&self, artist_mbid: &str) -> bool {
        matches!(
            self.artist_original(artist_mbid, PRECACHE_WAIT, RequestPriority::BackgroundSync)
                .await,
            CoverLookup::Found(_)
        )
    }

    /// Fill the artist's background-only sources (TheAudioDB) so its metadata
    /// cache row is populated, then skip portrait resolution when a blob is
    /// already cached on disk.
    pub async fn fill_artist_image(&self, artist_mbid: &str) {
        if !self.artist_source.fill(artist_mbid).await {
            return;
        }
        let key = artist_key(artist_mbid);
        if let Some(KeyEntry::Hit { hash, .. }) = self.cache.key(&key).await
            && self.cache.has_blob(&hash).await
        {
            return;
        }
        self.resolve_artist_original(
            artist_mbid,
            key,
            PRECACHE_WAIT,
            RequestPriority::BackgroundSync,
        )
        .await;
    }

    /// Whether a release group's 500 px cover is settled: the album's own
    /// art (when preferred), or an archive answer that has not expired.
    pub async fn release_group_cover_cached(&self, mbid: &str) -> bool {
        let mbid = mbid.trim().to_ascii_lowercase();
        if prefers_local(&self.settings)
            && matches!(self.local.by_release_group(&mbid).await, Ok(Some(_)))
        {
            return true;
        }
        if self
            .settled(&caa_key(
                EntityKind::ReleaseGroup,
                &mbid,
                DownloadSize::Size500,
            ))
            .await
        {
            return true;
        }
        self.settled(&caa_miss_key(EntityKind::ReleaseGroup, &mbid))
            .await
    }

    /// Evict only this album's cached Cover Art Archive entries and miss
    /// markers, then ask the archive at user priority for fresh front art,
    /// choosing the file as Library Management does ([`Self::remote_cover`]),
    /// so the reported hash is the cover it then uses. No fetch begun before
    /// the eviction answers (flights are keyed by cache generation).
    pub async fn refresh_album_cover(
        &self,
        target: RefreshCoverTarget,
    ) -> Result<RefreshCoverResult, RefreshCoverError> {
        let explicit_release = normalize_optional_mbid(target.release_mbid, "release_mbid")?;
        let explicit_group =
            normalize_optional_mbid(target.release_group_mbid, "release_group_mbid")?;
        let local_album_id = target
            .local_album_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        if local_album_id.is_none() && explicit_release.is_none() && explicit_group.is_none() {
            return Err(RefreshCoverError::InvalidInput(
                "Provide at least one of local_album_id, release_mbid, or release_group_mbid."
                    .to_owned(),
            ));
        }
        let (release_mbid, release_group_mbid, has_local_art) = if let Some(album_id) =
            local_album_id
        {
            let Some(identities) =
                self.local
                    .album_cover_identities(&album_id)
                    .await
                    .map_err(|error| {
                        RefreshCoverError::Store(StoreError::db("album cover identities", error))
                    })?
            else {
                return Err(RefreshCoverError::NotFound);
            };
            let db_release = identities
                .release_mbid
                .map(|id| id.trim().to_ascii_lowercase())
                .filter(|id| is_valid_mbid(id));
            let db_group = identities
                .release_group_mbid
                .map(|id| id.trim().to_ascii_lowercase())
                .filter(|id| is_valid_mbid(id));
            (
                db_release.or(explicit_release),
                db_group.or(explicit_group),
                identities.has_local_art,
            )
        } else {
            let mut local = false;
            if let Some(mbid) = explicit_release.as_deref() {
                local = self
                    .local
                    .by_release(mbid)
                    .await
                    .map_err(|error| {
                        RefreshCoverError::Store(StoreError::db("release local art lookup", error))
                    })?
                    .is_some();
            }
            if !local && let Some(mbid) = explicit_group.as_deref() {
                local = self
                    .local
                    .by_release_group(mbid)
                    .await
                    .map_err(|error| {
                        RefreshCoverError::Store(StoreError::db(
                            "release group local art lookup",
                            error,
                        ))
                    })?
                    .is_some();
            }
            (explicit_release, explicit_group, local)
        };

        let prefer_local_cover_art = self.prefers_local_art();
        let result = |outcome, cover_hash| {
            Ok(RefreshCoverResult {
                outcome,
                has_local_art,
                prefer_local_cover_art,
                cover_hash,
            })
        };
        if release_mbid.is_none() && release_group_mbid.is_none() {
            return result(CoverRefreshOutcome::Unlinked, None);
        }

        let mut keys = Vec::new();
        for (entity, mbid) in [
            (EntityKind::Release, release_mbid.as_deref()),
            (EntityKind::ReleaseGroup, release_group_mbid.as_deref()),
        ] {
            if let Some(mbid) = mbid {
                for size in [
                    DownloadSize::Full,
                    DownloadSize::Size1200,
                    DownloadSize::Size500,
                    DownloadSize::Size250,
                ] {
                    keys.push(caa_key(entity, mbid, size));
                }
                keys.push(caa_miss_key(entity, mbid));
            }
        }
        self.cache.forget_keys(&keys).await;

        let deadline = tokio::time::Instant::now() + REFRESH_WAIT;
        if let Some(rel) = release_mbid.as_deref() {
            match self
                .refresh_cover(EntityKind::Release, rel, None, deadline)
                .await
            {
                Ok(CoverLookup::Found(cover)) => {
                    if let Some(rg) = release_group_mbid.as_deref()
                        && deadline > tokio::time::Instant::now()
                    {
                        let _ = self
                            .refresh_cover(EntityKind::ReleaseGroup, rg, Some("500"), deadline)
                            .await;
                    }
                    return result(CoverRefreshOutcome::Found, Some(cover.hash));
                }
                Ok(CoverLookup::Missing) => {}
                Ok(CoverLookup::Warming) | Err(ArchiveUnavailable) => {
                    return result(CoverRefreshOutcome::Unavailable, None);
                }
            }
        }

        if let Some(rg) = release_group_mbid.as_deref() {
            match self
                .refresh_cover(EntityKind::ReleaseGroup, rg, None, deadline)
                .await
            {
                Ok(CoverLookup::Found(cover)) => {
                    let rg_500_key = caa_key(EntityKind::ReleaseGroup, rg, DownloadSize::Size500);
                    let rg_500_gen = self.cache.key_generation(&rg_500_key);
                    let sized = self.sized(cover.clone(), Some("500")).await;
                    let _ = self
                        .cache
                        .put_if_generation(
                            &rg_500_key,
                            rg_500_gen,
                            sized.bytes,
                            &sized.content_type,
                        )
                        .await;
                    return result(CoverRefreshOutcome::Found, Some(cover.hash));
                }
                Ok(CoverLookup::Missing) => {
                    return result(CoverRefreshOutcome::Missing, None);
                }
                Ok(CoverLookup::Warming) | Err(ArchiveUnavailable) => {
                    return result(CoverRefreshOutcome::Unavailable, None);
                }
            }
        }

        result(CoverRefreshOutcome::Missing, None)
    }

    /// [`Self::remote_cover`] for [`Self::refresh_album_cover`], at user
    /// priority until `deadline`. A fetch still running then goes on and
    /// lands in the cache; the refresh reports the archive unavailable.
    async fn refresh_cover(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> Result<CoverLookup, ArchiveUnavailable> {
        let wait = deadline.saturating_duration_since(tokio::time::Instant::now());
        let cover = self.remote_cover(entity, mbid, size, wait, RequestPriority::ImageFetch);
        tokio::time::timeout(wait, cover)
            .await
            .unwrap_or(Ok(CoverLookup::Warming))
    }

    /// Fetch and cache a release group's 500 px cover now (the precache
    /// and the page warm jobs), asking the archive at `priority`.
    pub async fn warm_release_group_cover(&self, mbid: &str, priority: RequestPriority) -> bool {
        matches!(
            self.mbid_cover(
                EntityKind::ReleaseGroup,
                mbid,
                Some("500"),
                PRECACHE_WAIT,
                priority
            )
            .await,
            CoverLookup::Found(_)
        )
    }

    /// A release's front cover (its release group's when the release has
    /// none) at `size` (`None` for the original), through the cache and
    /// the fallbacks the pages use. Library Management embeds it and writes
    /// it next to the album. `Err` when an archive fetch is still running:
    /// the release group's cover, which may show another edition, is never
    /// used while the release's own answer is pending. The archive is asked
    /// at `priority`.
    pub async fn front_cover(
        &self,
        release_mbid: &str,
        release_group_mbid: &str,
        size: Option<&str>,
        priority: RequestPriority,
    ) -> Result<Option<CoverBytes>, CoverPending> {
        for (entity, mbid) in [
            (EntityKind::Release, release_mbid),
            (EntityKind::ReleaseGroup, release_group_mbid),
        ] {
            match self
                .mbid_cover(entity, mbid, size, PRECACHE_WAIT, priority)
                .await
            {
                CoverLookup::Found(cover) => return Ok(Some(cover)),
                CoverLookup::Warming => return Err(CoverPending),
                CoverLookup::Missing => {}
            }
        }
        Ok(None)
    }

    /// The archive's front cover for exactly this release, at full size,
    /// asked at `priority`: never the album's own files, its release
    /// group's or TheAudioDB's, which may show another edition. Library
    /// Management replaces an album's cover with it when the profile asks.
    /// `Ok(None)` when the archive has no front for the release (remembered
    /// like any "no art" answer); `Err` when it could not answer now.
    pub async fn edition_front_cover(
        &self,
        release_mbid: &str,
        priority: RequestPriority,
    ) -> Result<Option<CoverBytes>, CoverPending> {
        let mbid = release_mbid.trim().to_ascii_lowercase();
        if !is_valid_mbid(&mbid) {
            return Ok(None);
        }
        match self
            .remote_cover(EntityKind::Release, &mbid, None, PRECACHE_WAIT, priority)
            .await
        {
            Ok(CoverLookup::Found(cover)) => Ok(Some(cover)),
            Ok(CoverLookup::Missing) => Ok(None),
            Ok(CoverLookup::Warming) | Err(ArchiveUnavailable) => Err(CoverPending),
        }
    }

    /// Cache-only lookup for [`Self::front_cover`]: reads local art and the
    /// on-disk artwork cache without starting any remote fetch or writing
    /// resized renditions.
    /// Returns `Some(Some(cover))` on hit, `Some(None)` when every source is
    /// already known missing, or `None` when a remote fetch would be needed.
    pub async fn peek_front_cover(
        &self,
        release_mbid: &str,
        release_group_mbid: &str,
    ) -> Option<Option<CoverBytes>> {
        for (entity, raw_mbid) in [
            (EntityKind::Release, release_mbid),
            (EntityKind::ReleaseGroup, release_group_mbid),
        ] {
            let mbid = raw_mbid.trim().to_ascii_lowercase();
            if !is_valid_mbid(&mbid) {
                continue;
            }
            let prefer_local = prefers_local(&self.settings);
            if prefer_local && let Some(cover) = self.local_for(entity, &mbid, None).await {
                return Some(Some(cover));
            }
            match self.peek_remote_cover(entity, &mbid).await {
                Some(Some(cover)) => return Some(Some(cover)),
                Some(None) => {}
                None => return None,
            }
            if !prefer_local && let Some(cover) = self.local_for(entity, &mbid, None).await {
                return Some(Some(cover));
            }
            if entity == EntityKind::ReleaseGroup
                && let Some(cover) = self
                    .cached_image(
                        &audiodb_cover_key(&mbid),
                        AUDIODB_SOURCE,
                        CoverOrigin::Remote,
                    )
                    .await
            {
                return Some(Some(cover));
            }
        }
        Some(None)
    }

    /// Cache-only lookup for [`Self::edition_front_cover`]: reads only the
    /// on-disk Cover Art Archive cache without starting any remote fetch.
    /// Returns `Some(Some(cover))` on hit, `Some(None)` on invalid MBID or
    /// cached miss, or `None` when uncached.
    pub async fn peek_edition_front_cover(&self, release_mbid: &str) -> Option<Option<CoverBytes>> {
        let mbid = release_mbid.trim().to_ascii_lowercase();
        if !is_valid_mbid(&mbid) {
            return Some(None);
        }
        self.peek_remote_cover(EntityKind::Release, &mbid).await
    }

    /// Cache-only check for one archive cover at full size, read as
    /// [`Self::remote_cover`] asks it (zero disk writes): `Some(Some(cover))`
    /// on hit, `Some(None)` on unexpired miss, `None` when uncached or
    /// unreachable.
    async fn peek_remote_cover(
        &self,
        entity: EntityKind,
        mbid: &str,
    ) -> Option<Option<CoverBytes>> {
        let now = self.cache.unix_now();
        for file in [DownloadSize::Full, DownloadSize::Size1200] {
            match self.cache.key(&caa_key(entity, mbid, file)).await {
                Some(KeyEntry::Hit { hash, content_type }) => {
                    if let Some(bytes) = self.cache.blob(&hash).await {
                        return Some(Some(archive_cover(bytes, content_type, hash)));
                    }
                }
                // The original could not be used: its 1200 rendition stands in.
                Some(KeyEntry::Miss { until }) if until > now && file == DownloadSize::Full => {
                    continue;
                }
                Some(KeyEntry::Miss { until }) if until > now => return Some(None),
                _ => {}
            }
            break;
        }
        matches!(
            self.cache.key(&caa_miss_key(entity, mbid)).await,
            Some(KeyEntry::Miss { until }) if until > now
        )
        .then_some(None)
    }

    /// Whether each release group's AudioDB cover fallback is already settled
    /// in memory: either AudioDB itself holds an image/fresh miss/unreachable,
    /// or Cover Art Archive already holds a cover (AudioDB is only consulted
    /// when both local art and CAA are absent).
    pub async fn audiodb_albums_settled(&self, mbids: &[&str]) -> Vec<bool> {
        self.cache.ensure_index().await;
        mbids
            .iter()
            .map(|raw| {
                let mbid = raw.trim().to_ascii_lowercase();
                let adb = audiodb_cover_key(&mbid);
                if self.cache.holds(&adb)
                    || self.cache.knows_missing(&adb)
                    || self.cache.knows_unreachable(&adb)
                {
                    return true;
                }
                [
                    DownloadSize::Size500,
                    DownloadSize::Size1200,
                    DownloadSize::Full,
                ]
                .into_iter()
                .any(|size| {
                    self.cache
                        .holds(&caa_key(EntityKind::ReleaseGroup, &mbid, size))
                })
            })
            .collect()
    }

    /// Download and keep TheAudioDB's thumbnail for a release group, which
    /// stands in when the album has no other cover, at background priority.
    /// `None` records that AudioDB has no
    /// thumbnail.
    pub async fn store_audiodb_cover(&self, mbid: &str, url: Option<&str>) {
        let key = audiodb_cover_key(mbid);
        let Some(url) = url else {
            self.cache.put_miss(&key, MISS_TTL_SECS).await;
            return;
        };
        match self
            .images
            .fetch(url, RequestPriority::BackgroundSync)
            .await
        {
            ImageFetch::Found(art) => {
                self.cache
                    .put(Some(&key), art.bytes, &art.content_type)
                    .await;
            }
            ImageFetch::Unusable => self.cache.put_miss(&key, MISS_TTL_SECS).await,
            ImageFetch::Failed => self.cache.put_unreachable(&key, OUTAGE_TTL_SECS).await,
        }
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

    /// The artist's image at full size: from the cache, or resolved in the
    /// background while the caller waits up to `wait`, asking the
    /// providers at `priority`. Resolves are coalesced per priority class,
    /// so a page never waits on a background resolve of the same artist.
    async fn artist_original(
        &self,
        mbid: &str,
        wait: Duration,
        priority: RequestPriority,
    ) -> CoverLookup {
        let key = artist_key(mbid);
        match self.cache.key(&key).await {
            Some(KeyEntry::Hit { .. }) => {
                if let Some(image) = self
                    .cached_image(&key, ARTIST_SOURCE, CoverOrigin::Remote)
                    .await
                {
                    return CoverLookup::Found(image);
                }
            }
            Some(KeyEntry::Miss { until }) if until > self.cache.unix_now() => {
                return CoverLookup::Missing;
            }
            Some(KeyEntry::Unreachable { until }) if until > self.cache.unix_now() => {
                return CoverLookup::Warming;
            }
            _ => {}
        }
        self.resolve_artist_original(mbid, key, wait, priority)
            .await
    }

    /// Resolve the artist's image in the background while the caller
    /// waits up to `wait`, whatever the cache holds.
    async fn resolve_artist_original(
        &self,
        mbid: &str,
        key: String,
        wait: Duration,
        priority: RequestPriority,
    ) -> CoverLookup {
        let (source, images) = (self.artist_source.clone(), self.images.clone());
        let flights = self.artist_flights.clone();
        let cache = self.cache.clone();
        let permits = Arc::clone(&self.artist_permits);
        let mbid = mbid.to_owned();
        let class = if priority.is_user_facing() {
            "page"
        } else {
            "background"
        };
        let flight_key = format!("{class}:{key}");
        // A page asking again (a poll) while its resolve runs is answered
        // at once rather than waiting out another `wait`. Only the web
        // routes, which poll a 202; compat callers wait and join the flight.
        if priority.is_user_facing() && wait <= WARM_WAIT && flights.is_running(&flight_key).await {
            return CoverLookup::Warming;
        }
        // Spawned so a resolve the caller stops waiting for still lands in
        // the cache for the next request.
        let flight = tokio::spawn(async move {
            flights
                .run(&flight_key, move || async move {
                    let resolve = async {
                        let _permit = permits.acquire_owned().await.ok();
                        resolve_artist(
                            (source.as_ref(), images.as_ref()),
                            &cache,
                            &mbid,
                            &key,
                            priority,
                        )
                        .await
                    };
                    Ok(
                        match tokio::time::timeout(ARTIST_FLIGHT_LIMIT, resolve).await {
                            Ok(fetched) => fetched,
                            Err(_) => {
                                tracing::debug!(artist = %mbid, "artist image resolve ran out of time");
                                cache.put_unreachable(&key, OUTAGE_TTL_SECS).await;
                                Fetched::Unreachable
                            }
                        },
                    )
                })
                .await
        });
        match tokio::time::timeout(wait, flight).await {
            Ok(Ok(Ok(fetched))) => fetched.lookup(),
            Ok(Ok(Err(error))) => {
                tracing::warn!(%error, "artist image resolve failed");
                CoverLookup::Missing
            }
            Ok(Err(error)) => {
                tracing::error!(%error, "artist image task failed");
                CoverLookup::Missing
            }
            Err(_) => CoverLookup::Warming,
        }
    }

    /// Release or release-group cover by MBID, the archive asked at
    /// `priority`.
    async fn mbid_cover(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: Option<&str>,
        wait: Duration,
        priority: RequestPriority,
    ) -> CoverLookup {
        self.cover_for_mbid(entity, mbid, size, wait, priority, LocalArtScope::ByMbid)
            .await
    }

    async fn cover_for_mbid(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: Option<&str>,
        wait: Duration,
        priority: RequestPriority,
        local_scope: LocalArtScope<'_>,
    ) -> CoverLookup {
        let mbid = mbid.trim().to_ascii_lowercase();
        if !is_valid_mbid(&mbid) {
            return CoverLookup::Missing;
        }
        let prefer_local = prefers_local(&self.settings);
        if prefer_local
            && let Some(cover) = self.local_cover(entity, &mbid, size, local_scope).await
        {
            return CoverLookup::Found(cover);
        }
        let archive_unavailable = match self.remote_cover(entity, &mbid, size, wait, priority).await
        {
            Ok(CoverLookup::Missing) => false,
            // Compat callers cannot poll. After their longer wait, a known
            // local cover still gives them something to show.
            Ok(CoverLookup::Warming) if wait == COMPAT_WAIT => false,
            Ok(cover) => return cover,
            Err(ArchiveUnavailable) => true,
        };
        if !prefer_local
            && let Some(cover) = self.local_cover(entity, &mbid, size, local_scope).await
        {
            return CoverLookup::Found(cover);
        }
        if entity == EntityKind::ReleaseGroup
            && let Some(cover) = self
                .cached_image(
                    &audiodb_cover_key(&mbid),
                    AUDIODB_SOURCE,
                    CoverOrigin::Remote,
                )
                .await
        {
            return CoverLookup::Found(self.sized(cover, size).await);
        }
        if archive_unavailable && wait != COMPAT_WAIT {
            CoverLookup::Warming
        } else {
            CoverLookup::Missing
        }
    }

    async fn local_cover(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: Option<&str>,
        local_scope: LocalArtScope<'_>,
    ) -> Option<CoverBytes> {
        match local_scope {
            LocalArtScope::ByMbid => self.local_for(entity, mbid, size).await,
            LocalArtScope::Exact(Some(art)) => self.serve_local(art, size).await,
            LocalArtScope::Exact(None) => None,
        }
    }

    async fn album_cover_lookup(
        &self,
        album_id: &str,
        size: Option<&str>,
        wait: Duration,
    ) -> Result<CoverLookup, StoreError> {
        let Some(context) = self
            .local
            .album(album_id)
            .await
            .map_err(|error| StoreError::db("album art lookup", error))?
        else {
            return Ok(CoverLookup::Missing);
        };
        if let Some(group) = context.release_group_mbid.as_deref()
            && is_valid_mbid(group.trim())
        {
            return Ok(self
                .cover_for_mbid(
                    EntityKind::ReleaseGroup,
                    group,
                    size,
                    wait,
                    RequestPriority::ImageFetch,
                    LocalArtScope::Exact(context.local.as_ref()),
                )
                .await);
        }
        Ok(if let Some(art) = &context.local {
            self.serve_local(art, size)
                .await
                .map_or(CoverLookup::Missing, CoverLookup::Found)
        } else {
            CoverLookup::Missing
        })
    }

    async fn local_for(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: Option<&str>,
    ) -> Option<CoverBytes> {
        let found = match entity {
            EntityKind::ReleaseGroup => self.local.by_release_group(mbid).await,
            EntityKind::Release => self.local.by_release(mbid).await,
        };
        match found {
            Ok(Some(art)) => self.serve_local(&art, size).await,
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(%error, "local art lookup failed; trying other sources");
                None
            }
        }
    }

    /// A scan-recorded art row at `size` (`None` is full size). A sized
    /// request is answered from the rendition recorded for the file's
    /// current stat without opening the file. Otherwise the file is read
    /// and scaled down once, and only the rendition is cached. A folder
    /// image gone since the scan gives way to [`LocalArt::stand_in`], kept
    /// under no version or rendition key, so no page holds on to it.
    async fn serve_local(&self, art: &LocalArt, size: Option<&str>) -> Option<CoverBytes> {
        let stamp_key = match size.and_then(|size| size.parse::<u32>().ok()) {
            Some(max) => local_art_revision(art)
                .await
                .map(|rev| local_rendition_key(art, &rev, max)),
            None => None,
        };
        if let Some(key) = &stamp_key
            && let Some(cover) = self
                .cached_image(key, &art.source, CoverOrigin::Local)
                .await
        {
            return Some(CoverBytes {
                version: Some(art.version),
                ..cover
            });
        }
        let ((bytes, content_type), source, version) = match read_local_art(art).await {
            Some(read) => (read, art.source.clone(), Some(art.version)),
            None => {
                let stand_in = art.stand_in()?;
                (read_local_art(&stand_in).await?, stand_in.source, None)
            }
        };
        let original = CoverBytes {
            hash: sha256_hex(&bytes),
            bytes,
            content_type: content_type.to_owned(),
            source,
            origin: CoverOrigin::Local,
            version,
        };
        let cover = self.sized(original, size).await;
        if let Some(key) = stamp_key
            && version.is_some()
            && self.cache.has_blob(&cover.hash).await
        {
            self.cache
                .put_key(&key, &cover.hash, &cover.content_type)
                .await;
        }
        Some(cover)
    }

    /// A library artist's picture from their albums' art (`arts`, in
    /// order) at `size`: a mosaic when two or more covers decode, else the
    /// one cover as an album shows it. Full size is drawn at
    /// [`ARTIST_STORED_MAX`]. The mosaic is cached under the identities and
    /// file stats of the covers it may use, so a changed or added cover
    /// draws a new one.
    async fn artist_mosaic(&self, arts: Vec<LocalArt>, size: Option<&str>) -> Option<CoverBytes> {
        let mut candidates = Vec::new();
        for art in arts {
            if let Some(rev) = local_art_revision(&art).await {
                candidates.push((art, rev));
            }
        }
        if candidates.len() < 2 {
            let (art, _) = candidates.into_iter().next()?;
            return self.serve_local(&art, size).await;
        }
        let max = size
            .and_then(|size| size.parse::<u32>().ok())
            .unwrap_or(ARTIST_STORED_MAX);
        let key = mosaic_key(&candidates, max);
        let arts: Vec<LocalArt> = candidates.into_iter().map(|(art, _)| art).collect();
        match self.cache.key(&key).await {
            Some(KeyEntry::Hit { .. }) => {
                if let Some(cover) = self
                    .cached_image(&key, MOSAIC_SOURCE, CoverOrigin::Local)
                    .await
                {
                    return Some(cover);
                }
            }
            Some(KeyEntry::Miss { until }) if until > self.cache.unix_now() => {
                return self.serve_local(arts.first()?, size).await;
            }
            _ => {}
        }
        let (cache, permits, sources) = (
            self.cache.clone(),
            self.resize_permits.clone(),
            arts.clone(),
        );
        let flight_key = key.clone();
        let build = self
            .mosaics
            .run(&flight_key, move || async move {
                Ok(build_mosaic(cache, permits, key, sources, max / 2).await)
            })
            .await;
        match build.as_deref() {
            Ok(MosaicBuild::Built(mosaic)) => Some(CoverBytes {
                bytes: mosaic.bytes.clone(),
                content_type: mosaic.content_type.clone(),
                source: MOSAIC_SOURCE.to_owned(),
                origin: CoverOrigin::Local,
                hash: mosaic.hash.clone(),
                version: None,
            }),
            Ok(MosaicBuild::Single(index)) => {
                // Only one cover decodes: the mosaic key points at its
                // rendition, so the next request reads nothing again.
                let cover = self.serve_local(arts.get(*index)?, size).await?;
                if self.cache.has_blob(&cover.hash).await {
                    self.cache
                        .put_key(&flight_key, &cover.hash, &cover.content_type)
                        .await;
                }
                Some(cover)
            }
            Ok(MosaicBuild::Nothing) | Err(_) => self.serve_local(arts.first()?, size).await,
        }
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

    /// Archive cover through the cache, waiting up to `wait`. A 250 or 375
    /// is made from the 500 file, so the three sizes share one fetch and one
    /// "no art" answer. An original the archive sent but that cannot be
    /// used (too large, say) gives way to its 1200 rendition; a release
    /// with no front is already known for every size, so it costs no
    /// second call.
    async fn remote_cover(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: Option<&str>,
        wait: Duration,
        priority: RequestPriority,
    ) -> Result<CoverLookup, ArchiveUnavailable> {
        let (file, scaled) = archive_source(size);
        let mut found = self.archive_file(entity, mbid, file, wait, priority).await;
        if file == DownloadSize::Full && matches!(found, Ok(CoverLookup::Missing)) {
            found = self
                .archive_file(entity, mbid, DownloadSize::Size1200, wait, priority)
                .await;
        }
        Ok(match found? {
            CoverLookup::Found(cover) if scaled => {
                CoverLookup::Found(self.sized(cover, size).await)
            }
            other => other,
        })
    }

    /// One archive file (the original or a thumbnail width) through the
    /// cache: a stored copy, its "no art" answer, or a fetch shared with
    /// every request for that file. Fetches are coalesced per priority class,
    /// so a page never waits on a background fetch of the same cover.
    async fn archive_file(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: DownloadSize,
        wait: Duration,
        priority: RequestPriority,
    ) -> Result<CoverLookup, ArchiveUnavailable> {
        let remote = self.remote.clone();
        let key = caa_key(entity, mbid, size);
        let shared_miss = caa_miss_key(entity, mbid);
        match self.cache.key(&key).await {
            Some(KeyEntry::Hit { hash, content_type }) => {
                if let Some(bytes) = self.cache.blob(&hash).await {
                    return Ok(CoverLookup::Found(archive_cover(bytes, content_type, hash)));
                }
            }
            Some(KeyEntry::Miss { until }) if until > self.cache.unix_now() => {
                return Ok(CoverLookup::Missing);
            }
            Some(KeyEntry::Unreachable { until }) if until > self.cache.unix_now() => {
                return Err(ArchiveUnavailable);
            }
            _ => {}
        }
        if matches!(
            self.cache.key(&shared_miss).await,
            Some(KeyEntry::Miss { until }) if until > self.cache.unix_now()
        ) {
            return Ok(CoverLookup::Missing);
        }
        let flights = self.flights.clone();
        let cache = self.cache.clone();
        let mbid = mbid.to_owned();
        let class = if priority.is_user_facing() {
            "page"
        } else {
            "background"
        };
        // Generations move only when keys are forgotten or the cache is
        // cleared, so a fetch begun before that (whose answer the cache
        // turns away) is never joined after it.
        let key_gen = cache.key_generation(&key);
        let miss_gen = cache.key_generation(&shared_miss);
        let flight_key = format!("{class}:{key}:{key_gen}");
        let limit = if size == DownloadSize::Full {
            ORIGINAL_FLIGHT_LIMIT
        } else {
            FLIGHT_LIMIT
        };
        let turns = (size == DownloadSize::Full && !priority.is_user_facing())
            .then(|| self.original_permits.clone());
        // A page asking again (a poll) while its fetch runs is answered at
        // once rather than waiting out another `wait`. Only the web routes,
        // which poll a 202; compat callers wait and join the flight.
        if priority.is_user_facing() && wait <= WARM_WAIT && flights.is_running(&flight_key).await {
            return Ok(CoverLookup::Warming);
        }
        // Spawned so a fetch the caller stops waiting for still lands in
        // the cache for the next request.
        let flight = tokio::spawn(async move {
            flights
                .run(&flight_key, move || async move {
                    // The semaphore is never closed, so a turn always comes.
                    let _turn = match &turns {
                        Some(turns) => turns.acquire().await.ok(),
                        None => None,
                    };
                    // Forgotten or cleared while it waited: the cache would
                    // turn the answer away, so the archive is not asked.
                    if cache.key_generation(&key) != key_gen {
                        return Ok(Fetched::Unreachable);
                    }
                    let fetch = fetch_and_store(
                        remote.as_ref(),
                        &cache,
                        CoverFetch {
                            entity,
                            mbid: &mbid,
                            size,
                            priority,
                        },
                        &key,
                        key_gen,
                        miss_gen,
                    );
                    Ok(match tokio::time::timeout(limit, fetch).await {
                        Ok(fetched) => fetched,
                        Err(_) => {
                            tracing::debug!(mbid = %mbid, "cover fetch ran out of time");
                            cache
                                .put_unreachable_if_generation(&key, key_gen, OUTAGE_TTL_SECS)
                                .await;
                            Fetched::Unreachable
                        }
                    })
                })
                .await
        });
        match tokio::time::timeout(wait, flight).await {
            Ok(Ok(Ok(fetched))) => match fetched.as_ref() {
                Fetched::Unreachable => Err(ArchiveUnavailable),
                other => Ok(other.lookup()),
            },
            Ok(Ok(Err(error))) => {
                tracing::warn!(%error, "cover fetch failed");
                Ok(CoverLookup::Missing)
            }
            Ok(Err(error)) => {
                tracing::error!(%error, "cover fetch task failed");
                Ok(CoverLookup::Missing)
            }
            Err(_) => Ok(CoverLookup::Warming),
        }
    }
}

/// Scale art down to `max` under a resize permit and cache the rendition
/// under `key`. Art already small enough is stored as its own rendition
/// (written once, by its existing hash) so it is not decoded again. A
/// failed resize task caches nothing.
async fn resize_and_store(
    cache: ArtworkCache,
    permits: Arc<tokio::sync::Semaphore>,
    key: String,
    source: Vec<u8>,
    max: u32,
    original_hash: String,
    original_type: String,
) -> Option<Rendition> {
    let _permit = match permits.acquire_owned().await {
        Ok(permit) => permit,
        Err(error) => {
            tracing::error!(%error, "resize permits closed; serving the original");
            return None;
        }
    };
    let shrunk = tokio::task::spawn_blocking(move || {
        let shrunk = resize::shrink_to_fit(&source, max);
        (shrunk, source)
    })
    .await;
    match shrunk {
        Ok((Some((bytes, content_type)), _)) => {
            let hash = cache.put(Some(&key), bytes.clone(), content_type).await;
            Some(Rendition {
                bytes,
                content_type: content_type.to_owned(),
                hash,
            })
        }
        Ok((None, source)) => {
            if cache.has_blob(&original_hash).await {
                cache.put_key(&key, &original_hash, &original_type).await;
            } else {
                cache.put(Some(&key), source, &original_type).await;
            }
            None
        }
        Err(error) => {
            tracing::error!(%error, "art resize task failed; serving the original");
            None
        }
    }
}

/// Draw an artist's mosaic from the first four of `arts` whose art decodes,
/// each cut to a `side` pixel square, and cache it under `key`. Decoding
/// and drawing hold a resize permit; reading the files does not. Art that
/// cannot be read or decoded is passed over with a log line. When none
/// decodes, `key` remembers that for a while so the files are not read
/// again on every request.
async fn build_mosaic(
    cache: ArtworkCache,
    permits: Arc<tokio::sync::Semaphore>,
    key: String,
    arts: Vec<LocalArt>,
    side: u32,
) -> MosaicBuild {
    let mut tiles = Vec::new();
    for (index, art) in arts.iter().enumerate() {
        if tiles.len() == 4 {
            break;
        }
        let Some((bytes, _)) = read_local_art(art).await else {
            tracing::warn!(album = %art.album_id, "album art unreadable; left out of the artist mosaic");
            continue;
        };
        let Some(_permit) = resize_permit(&permits).await else {
            return MosaicBuild::Nothing;
        };
        match cache::blocking(move || resize::tile(&bytes, side)).await {
            Some(Ok(tile)) => tiles.push((index, tile)),
            Some(Err(error)) => {
                tracing::warn!(album = %art.album_id, %error, "album art did not decode; left out of the artist mosaic");
            }
            None => {}
        }
    }
    match tiles.as_slice() {
        [] => {
            cache.put_miss(&key, UNUSABLE_TTL_SECS).await;
            return MosaicBuild::Nothing;
        }
        [(index, _)] => return MosaicBuild::Single(*index),
        _ => {}
    }
    let tiles: Vec<_> = tiles.into_iter().map(|(_, tile)| tile).collect();
    let Some(_permit) = resize_permit(&permits).await else {
        return MosaicBuild::Nothing;
    };
    match cache::blocking(move || resize::mosaic(&tiles, side)).await {
        Some(Some(bytes)) => {
            let hash = cache.put(Some(&key), bytes.clone(), "image/jpeg").await;
            MosaicBuild::Built(Rendition {
                bytes,
                content_type: "image/jpeg".to_owned(),
                hash,
            })
        }
        Some(None) | None => MosaicBuild::Nothing,
    }
}

/// Draw a 2x2 playlist mosaic from four ordered covers under resize permits
/// and store the resulting JPEG in `cache` under `key`.
async fn build_playlist_mosaic(
    cache: ArtworkCache,
    permits: Arc<tokio::sync::Semaphore>,
    key: String,
    covers: Vec<(Vec<u8>, String)>,
    side: u32,
) -> MosaicBuild {
    let mut tiles = Vec::with_capacity(4);
    for (bytes, _) in covers.into_iter().take(4) {
        let Some(_permit) = resize_permit(&permits).await else {
            return MosaicBuild::Nothing;
        };
        match cache::blocking(move || resize::tile(&bytes, side)).await {
            Some(Ok(tile)) => tiles.push(tile),
            Some(Err(error)) => {
                tracing::debug!(%error, "playlist mosaic cover did not decode");
                return MosaicBuild::Nothing;
            }
            None => return MosaicBuild::Nothing,
        }
    }
    let Some(_permit) = resize_permit(&permits).await else {
        return MosaicBuild::Nothing;
    };
    match cache::blocking(move || resize::mosaic(&tiles, side)).await {
        Some(Some(bytes)) => {
            let hash = cache.put(Some(&key), bytes.clone(), "image/jpeg").await;
            MosaicBuild::Built(Rendition {
                bytes,
                content_type: "image/jpeg".to_owned(),
                hash,
            })
        }
        Some(None) | None => MosaicBuild::Nothing,
    }
}

/// One of the resize permits, or `None` (logged) if they are closed.
async fn resize_permit(
    permits: &Arc<tokio::sync::Semaphore>,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    match permits.clone().acquire_owned().await {
        Ok(permit) => Some(permit),
        Err(error) => {
            tracing::error!(%error, "resize permits closed; no artist mosaic");
            None
        }
    }
}

/// One archive fetch.
struct CoverFetch<'a> {
    entity: EntityKind,
    mbid: &'a str,
    size: DownloadSize,
    priority: RequestPriority,
}

/// One archive fetch: store the bytes, a miss marker, or an unreachable
/// marker, guarded by the key and shared-miss generations captured when the
/// fetch began so a stale flight never overwrites a refreshed entry.
async fn fetch_and_store(
    remote: &dyn RemoteCovers,
    cache: &ArtworkCache,
    fetch: CoverFetch<'_>,
    key: &str,
    key_gen: u64,
    miss_gen: u64,
) -> Fetched {
    let CoverFetch {
        entity,
        mbid,
        size,
        priority,
    } = fetch;
    match remote.front(entity, mbid, size, priority).await {
        Ok(Some(art)) => {
            let hash = match cache
                .put_if_generation(key, key_gen, art.bytes.clone(), &art.content_type)
                .await
            {
                Some(hash) => hash,
                None => sha256_hex(&art.bytes),
            };
            Fetched::Found(archive_cover(art.bytes, art.content_type, hash))
        }
        Ok(None) => {
            cache
                .put_miss_if_generation(key, key_gen, MISS_TTL_SECS)
                .await;
            cache
                .put_miss_if_generation(&caa_miss_key(entity, mbid), miss_gen, MISS_TTL_SECS)
                .await;
            Fetched::Missing
        }
        Err(error) => {
            tracing::warn!(%error, entity = entity.path(), mbid, "cover art archive fetch failed");
            match failure_marker(&error) {
                Marker::Unreachable(ttl) => {
                    cache.put_unreachable_if_generation(key, key_gen, ttl).await;
                    Fetched::Unreachable
                }
                Marker::Miss(ttl) => {
                    cache.put_miss_if_generation(key, key_gen, ttl).await;
                    Fetched::Missing
                }
            }
        }
    }
}

/// How a failed archive fetch is remembered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    /// Nothing was learned (an outage, a refusal, a rate limit, or our own
    /// limiter turning the call down): ask again after this many seconds.
    Unreachable(u64),
    /// The archive answered with something unusable: treat it as no art
    /// for this many seconds.
    Miss(u64),
}

/// How a failed archive fetch is remembered, and for how long. A wait the
/// archive or our limiter named is honoured up to [`OUTAGE_TTL_SECS`]; an
/// image too large to use is asked again after [`UNUSABLE_TTL_SECS`];
/// anything else (a refused redirect, bytes that are not an image, a
/// malformed MBID) is remembered like "no cover".
fn failure_marker(error: &ProviderError) -> Marker {
    let named = |wait: &Duration| {
        (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).clamp(1, OUTAGE_TTL_SECS)
    };
    match error {
        ProviderError::RateLimited {
            retry_after: Some(wait),
            ..
        }
        | ProviderError::Unavailable {
            retry_after: Some(wait),
            ..
        } => Marker::Unreachable(named(wait)),
        ProviderError::RateLimited { .. }
        | ProviderError::Unavailable { .. }
        | ProviderError::Server { .. }
        | ProviderError::Transport { .. } => Marker::Unreachable(OUTAGE_TTL_SECS),
        ProviderError::Payload {
            kind: PayloadKind::TooLarge,
            ..
        } => Marker::Miss(UNUSABLE_TTL_SECS),
        _ => Marker::Miss(MISS_TTL_SECS),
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
    if art.source == "embedded"
        && let Some(hash) = art.content_hash.as_deref().filter(|hash| !hash.is_empty())
    {
        return Some(format!("hash:{hash}"));
    }
    Some(stat)
}

/// Cache key of a local art rendition: embedded art keyed by content hash
/// omits the file path so renames and non-art tag edits stay warm; folder art
/// keeps path + stat so replaced images miss and re-encode.
fn local_rendition_key(art: &LocalArt, rev: &str, max: u32) -> String {
    if art.source == "embedded" && rev.starts_with("hash:") {
        return format!("local:{RENDITION_VERSION}:embedded:{rev}:{max}");
    }
    format!(
        "local:{RENDITION_VERSION}:{}:{}:{rev}:{max}",
        art.source,
        art.path.to_string_lossy()
    )
}

/// Cache key of an artist's mosaic at `max` pixels: every cover it may draw
/// on, with the stat its file had, in order.
fn mosaic_key(candidates: &[(LocalArt, String)], max: u32) -> String {
    let sources: Vec<String> = candidates
        .iter()
        .map(|(art, stamp)| {
            format!(
                "{}:{}:{}:{stamp}:{}:{}",
                art.album_id,
                art.source,
                art.path.to_string_lossy(),
                art.version,
                art.content_hash.as_deref().unwrap_or("")
            )
        })
        .collect();
    format!(
        "mosaic:{RENDITION_VERSION}:{}:{max}",
        sha256_hex(sources.join("\n").as_bytes())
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

/// Snap a requested artist image width to the renditions kept (250, 375,
/// 500); anything larger, or no width, is the stored image.
fn artist_size(size_px: Option<u32>) -> Option<&'static str> {
    match size_px? {
        0..=250 => Some("250"),
        251..=375 => Some("375"),
        376..=500 => Some("500"),
        _ => None,
    }
}

/// An artist image scaled down to [`ARTIST_STORED_MAX`], off the async
/// workers. Images already small enough, or that cannot be decoded, stay
/// as downloaded.
async fn shrink_artist_image(art: ArtworkBytes) -> ArtworkBytes {
    let source = art.bytes.clone();
    match tokio::task::spawn_blocking(move || resize::shrink_to_fit(&source, ARTIST_STORED_MAX))
        .await
    {
        Ok(Some((bytes, content_type))) => ArtworkBytes {
            bytes,
            content_type: content_type.to_owned(),
        },
        Ok(None) => art,
        Err(error) => {
            tracing::error!(%error, "artist image resize task failed; keeping the download");
            art
        }
    }
}

/// One artist image resolve: the first candidate that downloads is
/// cached. With none, a miss marker, or an unreachable marker when a
/// source could not answer.
async fn resolve_artist(
    (source, images): (&dyn ArtistImageSource, &dyn RemoteImages),
    cache: &ArtworkCache,
    mbid: &str,
    key: &str,
    priority: RequestPriority,
) -> Fetched {
    let candidates = source.candidates(mbid, priority).await;
    let mut failed = candidates.incomplete;
    for candidate in &candidates.images {
        match images.fetch(&candidate.url, priority).await {
            ImageFetch::Found(art) => {
                let art = shrink_artist_image(art).await;
                let hash = cache
                    .put_credited(
                        Some(key),
                        art.bytes.clone(),
                        &art.content_type,
                        candidate.credit.as_ref(),
                    )
                    .await;
                return Fetched::Found(CoverBytes {
                    bytes: art.bytes,
                    content_type: art.content_type,
                    source: ARTIST_SOURCE.to_owned(),
                    origin: CoverOrigin::Remote,
                    hash,
                    version: None,
                });
            }
            ImageFetch::Unusable => {}
            ImageFetch::Failed => failed = true,
        }
    }
    if failed {
        cache.put_unreachable(key, OUTAGE_TTL_SECS).await;
        Fetched::Unreachable
    } else {
        cache.put_miss(key, MISS_TTL_SECS).await;
        Fetched::Missing
    }
}

/// Cover Art Archive bytes as a cover.
fn archive_cover(bytes: Vec<u8>, content_type: String, hash: String) -> CoverBytes {
    CoverBytes {
        bytes,
        content_type,
        source: CAA_SOURCE.to_owned(),
        origin: CoverOrigin::Remote,
        hash,
        version: None,
    }
}

/// Cache key for one Cover Art Archive file.
fn caa_key(entity: EntityKind, mbid: &str, size: DownloadSize) -> String {
    format!("caa:{}:{mbid}:{}", entity.path(), size.label())
}

/// Shared size-independent Cover Art Archive miss key: a 404 means the entity
/// has no front cover at any resolution.
fn caa_miss_key(entity: EntityKind, mbid: &str) -> String {
    format!("caa:{}:{mbid}:miss", entity.path())
}

fn normalize_optional_mbid(
    value: Option<String>,
    field: &str,
) -> Result<Option<String>, RefreshCoverError> {
    let Some(raw) = value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let lower = raw.to_ascii_lowercase();
    if !is_valid_mbid(&lower) {
        return Err(RefreshCoverError::InvalidInput(format!(
            "{field} must be a valid MusicBrainz UUID."
        )));
    }
    Ok(Some(lower))
}

/// The archive file a validated size (`250`, `375`, `500`, `1200`, or
/// `None` for full size) is served from, and whether it is scaled down from
/// it. 250 and 375 are cut from the 500, so they cost no fetch of their own.
fn archive_source(size: Option<&str>) -> (DownloadSize, bool) {
    match size {
        Some("250" | "375") => (DownloadSize::Size500, true),
        Some("500") => (DownloadSize::Size500, false),
        Some("1200") => (DownloadSize::Size1200, false),
        _ => (DownloadSize::Full, false),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_kernel::db::Db;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_kernel::test_support::{ManualClock, ScratchDir};

    struct NoopRemoteCovers;
    impl RemoteCovers for NoopRemoteCovers {
        fn front<'a>(
            &'a self,
            _entity: EntityKind,
            _mbid: &'a str,
            _size: DownloadSize,
            _priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Option<ArtworkBytes>, ProviderError>> {
            Box::pin(async { Ok(None) })
        }
    }

    struct NoopRemoteImages;
    impl RemoteImages for NoopRemoteImages {
        fn fetch<'a>(
            &'a self,
            _url: &'a str,
            _priority: RequestPriority,
        ) -> BoxFuture<'a, ImageFetch> {
            Box::pin(async { ImageFetch::Unusable })
        }
    }

    struct NoopArtistImages;
    impl ArtistImageSource for NoopArtistImages {
        fn candidates<'a>(
            &'a self,
            _artist_mbid: &'a str,
            _priority: RequestPriority,
        ) -> BoxFuture<'a, ArtistImageCandidates> {
            Box::pin(async { ArtistImageCandidates::default() })
        }

        fn fill<'a>(&'a self, _artist_mbid: &'a str) -> BoxFuture<'a, bool> {
            Box::pin(async { false })
        }
    }

    #[tokio::test]
    async fn known_missing_release_group_cover_checks_shared_caa_miss_key() {
        const RG: &str = "b1392450-e666-3926-a536-22c65f834433";
        let dir = ScratchDir::new("artwork-known-missing").expect("scratch");
        let clock = Arc::new(ManualClock::at(1_000_000));
        let cache = ArtworkCache::new(dir.path().join("covers"), 1024 * 1024, clock);
        // Simulate a Size1200 404: writes Size1200 miss and shared caa_miss_key, not Size500.
        cache
            .put_miss(
                &caa_key(EntityKind::ReleaseGroup, RG, DownloadSize::Size1200),
                600,
            )
            .await;
        cache
            .put_miss(&caa_miss_key(EntityKind::ReleaseGroup, RG), 600)
            .await;

        assert!(
            KnownMissing::from_cache(&cache).release_group_cover(RG),
            "shared caa_miss_key must report release-group cover known missing"
        );

        // If an AudioDB cover stands in, release_group_cover must report false.
        cache
            .put(
                Some(&audiodb_cover_key(RG)),
                b"thumb".to_vec(),
                "image/jpeg",
            )
            .await;
        assert!(
            !KnownMissing::from_cache(&cache).release_group_cover(RG),
            "held AudioDB fallback must prevent known_missing"
        );

        // If Size500 is held (without AudioDB), release_group_cover must also report false.
        cache.forget_keys(&[audiodb_cover_key(RG)]).await;
        cache
            .put(
                Some(&caa_key(
                    EntityKind::ReleaseGroup,
                    RG,
                    DownloadSize::Size500,
                )),
                b"cover".to_vec(),
                "image/jpeg",
            )
            .await;
        assert!(
            !KnownMissing::from_cache(&cache).release_group_cover(RG),
            "held Size500 cover must prevent known_missing"
        );
    }

    #[tokio::test]
    async fn embedded_art_rendition_key_stays_warm_across_non_art_file_changes() {
        let dir = ScratchDir::new("artwork-embedded-hash-key").expect("scratch");
        let music_root = dir.path().join("music");
        std::fs::create_dir_all(&music_root).unwrap();
        let track = music_root.join("01.flac");
        let fixture = format!(
            "{}/../tests/fixtures/library/management_full.flac",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::copy(&fixture, &track).expect("copy flac fixture");

        let clock = Arc::new(ManualClock::at(1_000_000));
        let cache = ArtworkCache::new(dir.path().join("covers"), 8 * 1024 * 1024, clock);
        let db = Db::scratch("artwork-embedded-hash-key").expect("db");
        let crypto = Crypto::from_key_bytes(&[3u8; 32]).expect("crypto");
        let settings = ConfigStore::scratch(&dir.path().join("cfg"), crypto).expect("cfg");
        let service = ArtworkService::new(
            cache,
            LocalArtwork::new(db),
            Arc::new(NoopRemoteCovers),
            settings.live(),
            Arc::new(NoopRemoteImages),
            Arc::new(NoopArtistImages),
        );

        let art = LocalArt {
            album_id: "alb-1".to_owned(),
            source: "embedded".to_owned(),
            path: track.clone(),
            root: Some(music_root.clone()),
            content_hash: Some("deadbeef01234567".to_owned()),
            version: 1,
            stand_in_track: None,
        };
        let first = service
            .serve_local(&art, Some("250"))
            .await
            .expect("first embedded render");

        // Mutate the file's size and contents (simulating non-art tag rewrite)
        // while keeping the embedded art content_hash unchanged: if the cache
        // keys on file stat, it will miss and fail to decode the dummy bytes.
        std::fs::write(&track, b"not-audio-but-file-still-exists").unwrap();
        let second = service.serve_local(&art, Some("250")).await.expect(
            "embedded art must hit cached rendition by content_hash without re-reading audio",
        );
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(first.hash, second.hash);
    }

    #[tokio::test]
    async fn playlist_mosaic_caches_by_ordered_hashes_and_rejects_under_four_covers() {
        let dir = ScratchDir::new("artwork-playlist-mosaic-ordered").expect("scratch");
        let clock = Arc::new(ManualClock::at(1_000_000));
        let cache = ArtworkCache::new(dir.path().join("covers"), 8 * 1024 * 1024, clock);
        let db = Db::scratch("artwork-playlist-mosaic-ordered").expect("db");
        let crypto = Crypto::from_key_bytes(&[4u8; 32]).expect("crypto");
        let settings = ConfigStore::scratch(&dir.path().join("cfg"), crypto).expect("cfg");
        let service = ArtworkService::new(
            cache,
            LocalArtwork::new(db),
            Arc::new(NoopRemoteCovers),
            settings.live(),
            Arc::new(NoopRemoteImages),
            Arc::new(NoopArtistImages),
        );

        let solid_jpeg = |rgb: [u8; 3]| -> (Vec<u8>, String) {
            let img = image::RgbImage::from_pixel(64, 64, image::Rgb(rgb));
            let mut out = Vec::new();
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
            img.write_with_encoder(encoder).expect("encode jpeg");
            (out, "image/jpeg".to_owned())
        };

        let a = solid_jpeg([220, 20, 20]);
        let b = solid_jpeg([20, 220, 20]);
        let c = solid_jpeg([20, 20, 220]);
        let d = solid_jpeg([220, 220, 20]);

        // Fewer than 4 covers returns None.
        assert!(
            service
                .playlist_mosaic(vec![a.clone(), b.clone(), c.clone()], 64)
                .await
                .is_none()
        );

        let (ha, hb, hc, hd) = (
            sha256_hex(&a.0),
            sha256_hex(&b.0),
            sha256_hex(&c.0),
            sha256_hex(&d.0),
        );
        let key_abcd = format!("playlist-mosaic:{RENDITION_VERSION}:64:{ha}:{hb}:{hc}:{hd}");
        let key_bacd = format!("playlist-mosaic:{RENDITION_VERSION}:64:{hb}:{ha}:{hc}:{hd}");
        assert_ne!(key_abcd, key_bacd);

        let (bytes_abcd, ct_abcd) = service
            .playlist_mosaic(vec![a.clone(), b.clone(), c.clone(), d.clone()], 64)
            .await
            .expect("4-cover mosaic builds");
        assert_eq!(ct_abcd, "image/jpeg");
        assert!(
            matches!(
                service.cache().key(&key_abcd).await,
                Some(KeyEntry::Hit { .. })
            ),
            "ordered mosaic must populate disk cache under ordered key"
        );

        // Second call with identical order hits cache and returns identical bytes.
        let (cached_abcd, _) = service
            .playlist_mosaic(vec![a.clone(), b.clone(), c.clone(), d.clone()], 64)
            .await
            .expect("cached mosaic");
        assert_eq!(cached_abcd, bytes_abcd);

        // Swapping tiles [A, B] -> [B, A] must NOT alias the cached key and must
        // render distinct output bytes.
        let (bytes_bacd, ct_bacd) = service
            .playlist_mosaic(vec![b, a, c, d], 64)
            .await
            .expect("reordered mosaic builds");
        assert_eq!(ct_bacd, "image/jpeg");
        assert!(
            matches!(
                service.cache().key(&key_bacd).await,
                Some(KeyEntry::Hit { .. })
            ),
            "reordered mosaic must store under its own ordered cache key"
        );
        assert_ne!(
            bytes_bacd, bytes_abcd,
            "reordered covers must produce distinct mosaic output bytes"
        );
    }
}
