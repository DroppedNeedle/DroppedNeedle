//! Album and edition cover resolution, local cover serving, Cover Art Archive
//! fetching, and TheAudioDB album cover storage.

use std::time::Duration;

use crate::artwork::covers::{
    CoverBytes, CoverLookup, CoverOrigin, CoverRefreshOutcome, RefreshCoverError,
    RefreshCoverResult, RefreshCoverTarget,
};
use crate::local::stores::StoreError;
use droppedneedle_providers::coverart::{DownloadSize, EntityKind};
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::{PayloadKind, ProviderError, RequestPriority};

use super::cache::{ArtworkCache, KeyEntry, sha256_hex};
use super::local::{LocalArt, read_local_art};
use super::remote::{ImageFetch, RemoteCovers, fetch_image};
use super::{
    AUDIODB_SOURCE, ArchiveUnavailable, ArtworkService, CAA_SOURCE, COMPAT_WAIT, CoverPending,
    FLIGHT_LIMIT, Fetched, LocalArtScope, MISS_TTL_SECS, ORIGINAL_FLIGHT_LIMIT, OUTAGE_TTL_SECS,
    PRECACHE_WAIT, REFRESH_WAIT, UNUSABLE_TTL_SECS, WARM_WAIT, audiodb_cover_key, caa_key,
    caa_miss_key, local_art_revision, local_rendition_key, prefers_local,
};

impl ArtworkService {
    /// Whether a release group's 500 px cover is settled: the album's own
    /// art (when preferred), or an archive answer that has not expired.
    pub async fn release_group_cover_cached(&self, mbid: &str) -> bool {
        let mbid = mbid.trim().to_ascii_lowercase();
        let prefer_local = prefers_local(&self.settings);
        if let Ok(Some(art)) = self.local.by_release_group(&mbid).await
            && (prefer_local || art.source == "manual")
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
            let local_art = match entity {
                EntityKind::ReleaseGroup => self.local.by_release_group(&mbid).await.ok().flatten(),
                EntityKind::Release => self.local.by_release(&mbid).await.ok().flatten(),
            };
            if let Some(art) = local_art
                .as_ref()
                .filter(|art| prefer_local || art.source == "manual")
                && let Some(cover) = self.serve_local(art, None).await
            {
                return Some(Some(cover));
            }
            match self.peek_remote_cover(entity, &mbid).await {
                Some(Some(cover)) => return Some(Some(cover)),
                Some(None) => {}
                None => return None,
            }
            if !prefer_local
                && let Some(art) = local_art.as_ref().filter(|art| art.source != "manual")
                && let Some(cover) = self.serve_local(art, None).await
            {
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
        match fetch_image(&self.images, url, RequestPriority::BackgroundSync).await {
            ImageFetch::Found(art) => {
                self.cache
                    .put(Some(&key), art.bytes, &art.content_type)
                    .await;
            }
            ImageFetch::Unusable => self.cache.put_miss(&key, MISS_TTL_SECS).await,
            ImageFetch::Failed => self.cache.put_unreachable(&key, OUTAGE_TTL_SECS).await,
        }
    }

    /// Release or release-group cover by MBID, the archive asked at
    /// `priority`.
    pub(super) async fn mbid_cover(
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
        if let Some(cover) = self
            .manual_local_cover(entity, &mbid, size, local_scope)
            .await
        {
            return CoverLookup::Found(cover);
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

    async fn manual_local_cover(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: Option<&str>,
        local_scope: LocalArtScope<'_>,
    ) -> Option<CoverBytes> {
        match local_scope {
            LocalArtScope::Exact(Some(art)) if art.source == "manual" => {
                self.serve_local(art, size).await
            }
            LocalArtScope::ByMbid => {
                let found = match entity {
                    EntityKind::ReleaseGroup => self.local.by_release_group(mbid).await,
                    EntityKind::Release => self.local.by_release(mbid).await,
                };
                match found {
                    Ok(Some(art)) if art.source == "manual" => self.serve_local(&art, size).await,
                    _ => None,
                }
            }
            _ => None,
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

    pub(super) async fn album_cover_lookup(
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
        if let Some(art) = context.local.as_ref().filter(|art| art.source == "manual")
            && let Some(cover) = self.serve_local(art, size).await
        {
            return Ok(CoverLookup::Found(cover));
        }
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
    pub(super) async fn serve_local(
        &self,
        art: &LocalArt,
        size: Option<&str>,
    ) -> Option<CoverBytes> {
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

fn normalize_optional_mbid(
    value: Option<String>,
    field: &str,
) -> Result<Option<String>, RefreshCoverError> {
    let Some(raw) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    droppedneedle_kernel::text::normalize_mbid(raw)
        .map(Some)
        .ok_or_else(|| {
            RefreshCoverError::InvalidInput(format!("{field} must be a valid MusicBrainz UUID."))
        })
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
