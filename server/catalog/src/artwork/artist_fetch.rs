//! Artist image resolution, artist and playlist mosaics, and bounded image
//! resizing helpers.

use std::sync::Arc;
use std::time::Duration;

use crate::artwork::covers::{CoverBytes, CoverLookup, CoverOrigin};
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::coverart::ArtworkBytes;
use droppedneedle_providers::images::ImageClient;
use droppedneedle_providers::musicbrainz::is_valid_mbid;

use super::cache::{self, ArtworkCache, ImageCredit, KeyEntry, sha256_hex};
use super::local::{LocalArt, read_local_art};
use super::remote::{ImageFetch, fetch_image};
use super::resize;
use super::{
    ARTIST_FLIGHT_LIMIT, ARTIST_SOURCE, ARTIST_STORED_MAX, ArtistImageSource, ArtworkService,
    Fetched, MISS_TTL_SECS, MOSAIC_SOURCE, MosaicBuild, OUTAGE_TTL_SECS, PRECACHE_WAIT,
    RENDITION_VERSION, Rendition, UNUSABLE_TTL_SECS, WARM_WAIT, artist_key, local_art_revision,
};

impl ArtworkService {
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

    /// The artist's image at full size: from the cache, or resolved in the
    /// background while the caller waits up to `wait`, asking the
    /// providers at `priority`. Resolves are coalesced per priority class,
    /// so a page never waits on a background resolve of the same artist.
    pub(super) async fn artist_original(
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

    /// A library artist's picture from their albums' art (`arts`, in
    /// order) at `size`: a mosaic when two or more covers decode, else the
    /// one cover as an album shows it. Full size is drawn at
    /// [`ARTIST_STORED_MAX`]. The mosaic is cached under the identities and
    /// file stats of the covers it may use, so a changed or added cover
    /// draws a new one.
    pub(super) async fn artist_mosaic(
        &self,
        arts: Vec<LocalArt>,
        size: Option<&str>,
    ) -> Option<CoverBytes> {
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
}

/// Scale art down to `max` under a resize permit and cache the rendition
/// under `key`. Art already small enough is stored as its own rendition
/// (written once, by its existing hash) so it is not decoded again. A
/// failed resize task caches nothing.
pub(super) async fn resize_and_store(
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

/// Snap a requested artist image width to the renditions kept (250, 375,
/// 500); anything larger, or no width, is the stored image.
pub(super) fn artist_size(size_px: Option<u32>) -> Option<&'static str> {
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
    (source, images): (&dyn ArtistImageSource, &ImageClient),
    cache: &ArtworkCache,
    mbid: &str,
    key: &str,
    priority: RequestPriority,
) -> Fetched {
    let candidates = source.candidates(mbid, priority).await;
    let mut failed = candidates.incomplete;
    for candidate in &candidates.images {
        match fetch_image(images, &candidate.url, priority).await {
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
