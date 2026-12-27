//! Artist discography loading, background release-group walking, owned
//! releases, and artist store links.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use droppedneedle_kernel::runtime_config::sections::MbSourceMode;
use droppedneedle_providers::degradation::scoped;
use droppedneedle_providers::musicbrainz::{
    Criticality, MAX_PAGE_LIMIT,
    cache::{CachedArtistReleaseGroups, credited_artist_name},
};
use droppedneedle_providers::{CacheKey, Fetched, Policy, ProviderError, RequestPriority};

use super::super::error::CatalogError;
use super::super::mapping;
use super::super::models::{
    ArtistPurchaseOptionsResponse, ArtistReleases, CatalogSource, OwnedRelease, OwnedReleases,
    ReleaseItem, ReleaseType,
};
use super::super::{Answer, Catalog, mb_search_error};
use super::{
    Discography, MAX_RELEASE_GROUP_PAGES, MAX_WARMING_DISCOGRAPHIES, ReleaseGroupItem,
    ReleaseGroupList, WARMING_FAILURE_COOLDOWN_MS, WarmingDiscography,
};
use crate::discover::facts::MeteredSource;
use crate::local::models::LibraryPlace;
use crate::local::view::LibraryView;

/// Removes a discography's `Running` entry if the walker panics or is dropped
/// before polling to completion.
struct WarmingGuard {
    catalog: Catalog,
    key: String,
    armed: bool,
}

impl WarmingGuard {
    /// Clear the entry after `walk_discography` has already queued the
    /// complete row in `CacheDb`.
    fn complete(mut self) {
        self.armed = false;
        self.catalog
            .inner
            .warming_discographies
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&self.key);
    }

    /// Transition `Running(list)` to a cooldown `Failed` entry in place so
    /// polls keep reusing page 0 until `until_ms`.
    fn fail(mut self, now_ms: i64) {
        self.armed = false;
        let until_ms = now_ms.saturating_add(WARMING_FAILURE_COOLDOWN_MS);
        let mut warming = self
            .catalog
            .inner
            .warming_discographies
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(entry) = warming.get_mut(&self.key)
            && let WarmingDiscography::Running(list) = entry
        {
            let list = std::mem::take(list);
            *entry = WarmingDiscography::Failed { list, until_ms };
        }
    }
}

impl Drop for WarmingGuard {
    fn drop(&mut self) {
        if self.armed {
            self.catalog
                .inner
                .warming_discographies
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .remove(&self.key);
        }
    }
}

impl Catalog {
    /// An artist's release groups at `priority`: the first page right away,
    /// the rest by a background walker (cached when complete).
    pub(crate) async fn release_groups(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<ReleaseGroupList, CatalogError> {
        let key = self.release_groups_key(mbid);
        let catalog = self.clone();
        let artist = mbid.to_owned();
        let store_key = key.clone();
        let returned_partial = Arc::new(AtomicBool::new(false));
        let partial_flag = Arc::clone(&returned_partial);
        let cached = self
            .upstream()
            .cache()
            .get_or_fetch::<CachedArtistReleaseGroups, ProviderError, _, _>(
                &key,
                Policy::DISCOGRAPHY,
                priority,
                move |priority| async move {
                    if let Some(list) = catalog.warming_discography(&store_key) {
                        partial_flag.store(true, Ordering::Relaxed);
                        return Ok(Fetched::Partial(CachedArtistReleaseGroups::from(list)));
                    }
                    // A walker may finish and queue the complete row between
                    // `get_or_fetch`'s cache read and this spawned flight running.
                    if let Some(bytes) = catalog.upstream().cache().get_bytes(&store_key).await
                        && let Ok(list) =
                            serde_json::from_slice::<CachedArtistReleaseGroups>(&bytes)
                    {
                        return Ok(Fetched::Found(list));
                    }
                    let (client, _) = catalog.upstream().musicbrainz(priority);
                    let page = client
                        .browse_artist_release_groups(
                            &artist,
                            MAX_PAGE_LIMIT,
                            0,
                            Criticality::IdentityCritical,
                        )
                        .await;
                    catalog.count_page(priority).await;
                    let page = page?;
                    if page.count == 0 && page.items.is_empty() {
                        return catalog.release_groups_of_releases(&artist, priority).await;
                    }
                    let total = page.count;
                    let mut seen = HashSet::new();
                    let mut artist_name = None;
                    let mut items = Vec::with_capacity(page.items.len());
                    for group in page.items {
                        if artist_name.is_none() {
                            artist_name = credited_artist_name(&group.artist_credit, &artist);
                        }
                        if seen.insert(group.id.to_ascii_lowercase()) {
                            items.push(ReleaseGroupItem::from_wire(group));
                        }
                    }
                    if total <= items.len() as u64 {
                        return Ok(Fetched::Found(CachedArtistReleaseGroups {
                            items,
                            complete: true,
                            total,
                            artist_name,
                            release_fallback_checked: false,
                        }));
                    }
                    // The first page stands in, unstored, until the walker
                    // stores the whole list.
                    let page0 = ReleaseGroupList {
                        items,
                        complete: false,
                        total,
                        artist_name,
                        release_fallback_checked: false,
                        walking: true,
                    };
                    catalog.spawn_discography_walker(artist, store_key, page0.clone());
                    partial_flag.store(true, Ordering::Relaxed);
                    Ok(Fetched::Partial(CachedArtistReleaseGroups::from(page0)))
                },
            )
            .await
            .map_err(mb_search_error)?;
        let Some(cached) = cached else {
            return Ok(ReleaseGroupList::default());
        };
        // If another caller (such as follow polling) cached an empty browse
        // without checking release-level credits, run the release fallback now.
        if cached.items.is_empty()
            && cached.complete
            && !cached.release_fallback_checked
            && let Fetched::Found(updated) = self
                .release_groups_of_releases(mbid, priority)
                .await
                .map_err(mb_search_error)?
        {
            self.upstream().cache().keep(
                &key,
                Policy::DISCOGRAPHY,
                &Fetched::Found(updated.clone()),
            );
            return Ok(ReleaseGroupList::from(updated));
        }
        // Only in-memory partial fetches or an active warming/cooldown entry
        // count as walking; stored rows with `complete: false` (e.g. a
        // follow-poll browse that hit the page cap) have no walker running.
        let walking =
            returned_partial.load(Ordering::Relaxed) || self.warming_discography(&key).is_some();
        let mut list = ReleaseGroupList::from(cached);
        list.walking = walking;
        Ok(list)
    }

    /// An artist's discography at `priority`, through the row the artist
    /// page reads; `None` while the walker is still fetching a large one.
    /// One found through the artist's releases answers its first page of
    /// releases: no walker reads more of them.
    pub(crate) async fn complete_release_groups(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<Option<Vec<ReleaseGroupItem>>, CatalogError> {
        let list = self.release_groups(mbid, priority).await?;
        Ok((!list.walking).then_some(list.items))
    }

    /// The discography of an artist credited on no release group: the
    /// distinct groups of the releases it is credited on, as MusicBrainz's
    /// own artist page lists them (a band whose album MusicBrainz credits
    /// to its singer). The first page of releases is read; a longer list
    /// stands in unstored, so the next visit reads it again.
    async fn release_groups_of_releases(
        &self,
        artist: &str,
        priority: RequestPriority,
    ) -> Result<Fetched<CachedArtistReleaseGroups>, ProviderError> {
        let (client, _) = self.upstream().musicbrainz(priority);
        let page = client
            .browse_artist_releases(artist, MAX_PAGE_LIMIT, 0, Criticality::IdentityCritical)
            .await;
        self.count_page(priority).await;
        let page = page?;
        let complete = page.count <= page.releases.len() as u64;
        let mut seen = HashSet::new();
        let items: Vec<ReleaseGroupItem> = page
            .releases
            .into_iter()
            .filter_map(|release| release.release_group)
            .filter(|group| seen.insert(group.id.to_ascii_lowercase()))
            .map(ReleaseGroupItem::from_wire)
            // The artist is credited on the release, not on its group, so
            // the group's credit reads as not known.
            .map(|item| ReleaseGroupItem {
                credited_artist_mbids: Vec::new(),
                ..item
            })
            .collect();
        let list = CachedArtistReleaseGroups {
            total: items.len() as u64,
            items,
            complete,
            artist_name: None,
            release_fallback_checked: true,
        };
        // Cache the first page even when the artist has >100 release-level
        // credits (no walker runs for releases, so leaving it unstored would
        // re-fetch MusicBrainz on every visit).
        Ok(Fetched::Found(list))
    }

    /// Count one background MusicBrainz read at `priority` against Discover's
    /// daily ceiling on background reads, while the official MusicBrainz
    /// service answers them. A page a person waits on is not counted.
    pub(in crate::metadata) async fn count_page(&self, priority: RequestPriority) {
        let official = self
            .upstream()
            .settings()
            .musicbrainz()
            .is_some_and(|settings| settings.source_mode == MbSourceMode::Official);
        if official && !priority.is_user_facing() {
            self.facts().count_read(MeteredSource::MusicBrainz, 1).await;
        }
    }

    /// In-memory page 0 for an active walk or unexpired failure cooldown.
    /// Expired `Failed` entries are removed on sight.
    fn warming_discography(&self, key: &CacheKey) -> Option<ReleaseGroupList> {
        let now_ms = self.upstream().cache().clock().now_ms();
        let mut warming = self
            .inner
            .warming_discographies
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match warming.get(key.as_str()) {
            Some(WarmingDiscography::Running(list)) => Some(list.clone()),
            Some(WarmingDiscography::Failed { list, until_ms }) if now_ms < *until_ms => {
                Some(list.clone())
            }
            Some(WarmingDiscography::Failed { .. }) => {
                warming.remove(key.as_str());
                None
            }
            None => None,
        }
    }

    /// Fetch the rest of a large discography at background priority and
    /// cache the whole list. One walker per artist; page 0 stays in memory
    /// for the life of the walk and across a short cooldown after failure.
    /// Each page is counted against Discover's daily ceiling.
    fn spawn_discography_walker(&self, artist: String, key: CacheKey, page0: ReleaseGroupList) {
        let now_ms = self.upstream().cache().clock().now_ms();
        let (seed, total, artist_name) = {
            let mut warming = self
                .inner
                .warming_discographies
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            match warming.get(key.as_str()) {
                Some(WarmingDiscography::Running(_)) => return,
                Some(WarmingDiscography::Failed { until_ms, .. }) if now_ms < *until_ms => return,
                Some(WarmingDiscography::Failed { .. }) | None => {}
            }
            warming.retain(|_, entry| {
                !matches!(entry, WarmingDiscography::Failed { until_ms, .. } if *until_ms <= now_ms)
            });
            if warming.len() >= MAX_WARMING_DISCOGRAPHIES {
                let oldest_failed = warming
                    .iter()
                    .filter_map(|(entry_key, entry)| match entry {
                        WarmingDiscography::Failed { until_ms, .. } => Some((*until_ms, entry_key)),
                        WarmingDiscography::Running(_) => None,
                    })
                    .min_by_key(|(until_ms, _)| *until_ms)
                    .map(|(_, entry_key)| entry_key.clone());
                if let Some(evicted) = oldest_failed {
                    warming.remove(&evicted);
                } else {
                    tracing::debug!(artist = %artist, "warming discographies full; skipping walk");
                    return;
                }
            }
            let seed = page0.items.clone();
            let total = page0.total;
            let artist_name = page0.artist_name.clone();
            warming.insert(key.as_str().to_owned(), WarmingDiscography::Running(page0));
            (seed, total, artist_name)
        };
        let guard = WarmingGuard {
            catalog: self.clone(),
            key: key.as_str().to_owned(),
            armed: true,
        };
        let catalog = self.clone();
        tokio::spawn(async move {
            match catalog
                .walk_discography(&artist, &key, seed, total, artist_name)
                .await
            {
                Ok(()) => guard.complete(),
                Err(error) => {
                    tracing::warn!(artist = %artist, %error, "discography walk failed; nothing stored");
                    guard.fail(catalog.upstream().cache().clock().now_ms());
                }
            }
        });
    }

    async fn walk_discography(
        &self,
        artist: &str,
        key: &CacheKey,
        mut items: Vec<ReleaseGroupItem>,
        total: u64,
        mut artist_name: Option<String>,
    ) -> Result<(), CatalogError> {
        let (client, _) = self.upstream().musicbrainz(RequestPriority::BackgroundSync);
        let mut seen: HashSet<String> = items
            .iter()
            .map(|item| item.id.to_ascii_lowercase())
            .collect();
        let mut offset = MAX_PAGE_LIMIT;
        for _ in 1..MAX_RELEASE_GROUP_PAGES {
            if u64::from(offset) >= total {
                break;
            }
            let page = client
                .browse_artist_release_groups(
                    artist,
                    MAX_PAGE_LIMIT,
                    offset,
                    Criticality::IdentityCritical,
                )
                .await;
            self.count_page(RequestPriority::BackgroundSync).await;
            let page = page.map_err(mb_search_error)?;
            if page.items.is_empty() {
                break;
            }
            for group in page.items {
                if artist_name.is_none() {
                    artist_name = credited_artist_name(&group.artist_credit, artist);
                }
                if seen.insert(group.id.to_ascii_lowercase()) {
                    items.push(ReleaseGroupItem::from_wire(group));
                }
            }
            offset += MAX_PAGE_LIMIT;
        }
        let list = CachedArtistReleaseGroups {
            items,
            complete: true,
            total,
            artist_name,
            release_fallback_checked: false,
        };
        self.upstream()
            .cache()
            .keep(key, Policy::DISCOGRAPHY, &Fetched::Found(list));
        Ok(())
    }

    /// `GET /artists/{artist_mbid}/releases`: one filtered page of the
    /// discography. A dead MusicBrainz falls back to the library's albums.
    pub async fn artist_releases(
        &self,
        view: &LibraryView,
        raw_mbid: &str,
        offset: u32,
        limit: u32,
    ) -> Result<ArtistReleases, CatalogError> {
        let mbid = self.checked_artist_mbid(raw_mbid).await?;
        let (result, context) = scoped(self.build_releases(&mbid, offset, limit)).await;
        let mut page = result?;
        page.service_status = mapping::service_status(&context);
        let sections = [&mut page.albums, &mut page.singles, &mut page.eps];
        self.flag_releases(view, sections).await;
        Ok(page)
    }

    async fn build_releases(
        &self,
        mbid: &str,
        offset: u32,
        limit: u32,
    ) -> Result<ArtistReleases, CatalogError> {
        let listed = self
            .release_groups(mbid, RequestPriority::UserInitiated)
            .await
            .map(Some);
        let answer = self
            .musicbrainz_or_library(listed, || self.local_discography(mbid))
            .await?;
        let list = match answer {
            Answer::MusicBrainz(list) => list,
            Answer::Library(local) => {
                tracing::warn!(artist = %mbid, "musicbrainz unavailable; discography from the library");
                return Ok(paged(local, offset, limit, true, CatalogSource::Library));
            }
        };
        let discography = self.discography(&list);
        Ok(paged(
            discography,
            offset,
            limit,
            list.complete,
            CatalogSource::Musicbrainz,
        ))
    }

    /// `GET /artists/{artist_mbid}/owned-releases`: the release groups of
    /// the whole discography that the library holds, unfiltered by the
    /// release-type preferences. Without MusicBrainz the list is empty and
    /// not complete.
    pub async fn owned_releases(
        &self,
        view: &LibraryView,
        raw_mbid: &str,
    ) -> Result<OwnedReleases, CatalogError> {
        let mbid = self.checked_artist_mbid(raw_mbid).await?;
        let (listed, context) =
            scoped(self.release_groups(&mbid, RequestPriority::UserInitiated)).await;
        let Ok(list) = listed else {
            return Ok(OwnedReleases {
                items: Vec::new(),
                complete: false,
                service_status: mapping::service_status(&context),
            });
        };
        let ids: Vec<String> = list.items.iter().map(|item| item.id.clone()).collect();
        let (owned, _) = self.album_flags(view, &ids).await;
        let mut items: Vec<OwnedRelease> = list
            .items
            .iter()
            .filter_map(|item| {
                let held = owned.get(&item.id.to_ascii_lowercase())?;
                Some(OwnedRelease {
                    local_album_id: held.local_id.clone(),
                    id: item.id.clone(),
                    title: item.title.clone(),
                    primary_type: item.primary_type.clone(),
                    secondary_types: item.secondary_types.clone(),
                    year: mapping::year_of(item.first_release_date.as_deref()),
                    place: held.place,
                })
            })
            .collect();
        items.sort_by_key(|item| (item.year.is_none(), std::cmp::Reverse(item.year)));
        Ok(OwnedReleases {
            items,
            complete: list.complete,
            service_status: mapping::service_status(&context),
        })
    }

    /// Split a release-group list into sections, filtered by the
    /// release-type preferences; [`Self::flag_releases`] marks them. Only
    /// EP and Single have a section of their own; every other kept primary
    /// type is album-like.
    pub(in crate::metadata) fn discography(&self, list: &ReleaseGroupList) -> Discography {
        let preferences = self.upstream().settings().preferences();
        let primary = mapping::type_set(&preferences.primary_types);
        let secondary = mapping::type_set(&preferences.secondary_types);
        if primary.is_empty() {
            return Discography::default();
        }
        let kept: Vec<&ReleaseGroupItem> = list
            .items
            .iter()
            .filter(|item| {
                mapping::should_include_release(
                    item.primary_type.as_deref(),
                    &item.secondary_types,
                    Some(&primary),
                    Some(&secondary),
                    false,
                )
            })
            .collect();
        let mut sections = Discography::default();
        for item in kept {
            let release = ReleaseItem {
                id: item.id.clone(),
                title: item.title.clone(),
                release_type: item.primary_type.clone(),
                first_release_date: item.first_release_date.clone(),
                year: mapping::year_of(item.first_release_date.as_deref()),
                in_library: false,
                place: LibraryPlace::NotHeld,
                local_album_id: None,
                requested: false,
            };
            match ReleaseType::from_primary_type(item.primary_type.as_deref()) {
                Some(ReleaseType::Ep) => sections.eps.push(release),
                Some(ReleaseType::Single) => sections.singles.push(release),
                // Everything else the preference filter kept is album-like:
                // Album, and Broadcast/Other (both selectable in Settings),
                // which have no section of their own. The item keeps its real
                // MusicBrainz type.
                Some(ReleaseType::Album | ReleaseType::Other) | None => {
                    sections.albums.push(release)
                }
            }
        }
        for section in [
            &mut sections.albums,
            &mut sections.eps,
            &mut sections.singles,
        ] {
            section.sort_by_key(|item| (item.year.is_none(), std::cmp::Reverse(item.year)));
        }
        sections
    }

    /// The library's identified albums by an artist, as a discography,
    /// for when MusicBrainz is down. `None` when the library has none.
    pub(super) async fn local_discography(
        &self,
        mbid: &str,
    ) -> Result<Option<Discography>, CatalogError> {
        let local = self
            .local()
            .artist_albums(mbid)
            .await
            .map_err(CatalogError::database)?;
        if local.is_empty() {
            return Ok(None);
        }
        Ok(Some(Discography {
            albums: local
                .into_iter()
                .map(|album| ReleaseItem {
                    id: album.release_group_mbid,
                    title: Some(album.title),
                    release_type: None,
                    first_release_date: None,
                    year: album.year,
                    in_library: true,
                    place: LibraryPlace::NotHeld,
                    local_album_id: None,
                    requested: false,
                })
                .collect(),
            ..Discography::default()
        }))
    }

    /// `GET /artists/{artist_mbid}/purchase-options`: the artist's own
    /// store pages from MusicBrainz, plus a Bandcamp search. A dead
    /// MusicBrainz leaves only the search.
    pub async fn artist_purchase_options(
        &self,
        raw_mbid: &str,
        fallback_name: &str,
    ) -> Result<ArtistPurchaseOptionsResponse, CatalogError> {
        let mbid = self.checked_artist_mbid(raw_mbid).await?;
        let detail = match self
            .artist_detail(&mbid, RequestPriority::UserInitiated)
            .await
        {
            Ok(detail) => detail,
            Err(error) => {
                tracing::warn!(artist = %mbid, %error, "artist store links unavailable");
                None
            }
        };
        let name = detail
            .as_ref()
            .map_or(fallback_name, |detail| detail.name.as_str())
            .trim()
            .to_owned();
        Ok(ArtistPurchaseOptionsResponse {
            links: detail.map(|detail| detail.store_links).unwrap_or_default(),
            bandcamp_search_url: if name.is_empty() {
                String::new()
            } else {
                format!(
                    "https://bandcamp.com/search?q={}&item_type=b",
                    mapping::quote_plus(&name)
                )
            },
        })
    }
}

/// Which discography section an item belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Album,
    Ep,
    Single,
}

/// Slice one page out of the discography, running albums, then EPs, then
/// singles.
fn paged(
    discography: Discography,
    offset: u32,
    limit: u32,
    complete: bool,
    source: CatalogSource,
) -> ArtistReleases {
    let tagged: Vec<(Section, ReleaseItem)> = discography
        .albums
        .into_iter()
        .map(|item| (Section::Album, item))
        .chain(discography.eps.into_iter().map(|item| (Section::Ep, item)))
        .chain(
            discography
                .singles
                .into_iter()
                .map(|item| (Section::Single, item)),
        )
        .collect();
    let total = u32::try_from(tagged.len()).unwrap_or(u32::MAX);
    let mut albums = Vec::new();
    let mut eps = Vec::new();
    let mut singles = Vec::new();
    let page: Vec<(Section, ReleaseItem)> = tagged
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    let returned = u32::try_from(page.len()).unwrap_or(u32::MAX);
    for (section, item) in page {
        match section {
            Section::Album => albums.push(item),
            Section::Ep => eps.push(item),
            Section::Single => singles.push(item),
        }
    }
    let next_offset = offset.checked_add(limit).filter(|next| *next < total);
    ArtistReleases {
        albums,
        singles,
        eps,
        offset,
        limit,
        returned_count: returned,
        next_offset,
        has_more: next_offset.is_some(),
        source_total_count: complete.then_some(total),
        warming: !complete,
        source,
        service_status: None,
    }
}
