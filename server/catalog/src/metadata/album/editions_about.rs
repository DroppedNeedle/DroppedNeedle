//! Album editions, edition tracklists, refresh, purchase links, plugin
//! details, and about/biography sections.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use droppedneedle_providers::listenbrainz::{ListenBrainzCredentials, release_group_genres_key};
use droppedneedle_providers::musicbrainz::{
    Criticality, MbRelease, MbReleaseGroup, cache::CachedLookup,
};
use droppedneedle_providers::{
    CacheKey, Fetched, Policy, ProviderError, RequestPriority, Source, WebAddress, wikidata,
};

use super::super::artist::checked_mbid;
use super::super::error::CatalogError;
use super::super::library::LocalTrack;
use super::super::mapping;
use super::super::models::{
    AlbumAboutResponse, AlbumBasicInfo, AlbumEditionItem, AlbumEditionsResponse, AlbumImages,
    AlbumTrack, AlbumTracksInfo, PluginDetails, PurchaseKind, PurchaseLink,
    PurchaseOptionsResponse, audio_track_count, track_formats, video_discs,
};
use super::super::ports::PurchaseQuery;
use super::super::{BIOGRAPHY, Catalog, PURCHASE, mb_search_error};
use super::{
    EDITION_PAGE, EDITION_PAGES, EditionsPage, GroupCore, GroupDetail, MAX_ABOUT_TAGS,
    ReleaseDetail, ReleaseSummary,
};
use crate::local::view::LibraryView;

/// Wikipedia edition for album summaries.
const BIO_LANGUAGE: &str = "en";
/// Releases consulted for store links.
const MAX_PURCHASE_LOOKUPS: usize = 2;

impl Catalog {
    /// TheAudioDB images already held, fresh or stale; never dials out.
    pub(super) async fn cached_album_images(&self, mbid: &str) -> Option<AlbumImages> {
        self.upstream()
            .cache()
            .peek(&self.audiodb_album_key(mbid))
            .await
            .flatten()
    }

    /// TheAudioDB images as a settled answer: `Some(None)` when AudioDB has
    /// none (or is off), `None` when it could not answer. AudioDB is asked
    /// at `priority`.
    pub(in crate::metadata) async fn album_images_lookup(
        &self,
        group: &GroupDetail,
        priority: RequestPriority,
    ) -> Option<Option<AlbumImages>> {
        let advanced = self.upstream().settings().advanced();
        let Some(client) = self.upstream().audiodb(&advanced) else {
            return Some(None);
        };
        let fallback = advanced.audiodb_name_search_fallback;
        let (mbid, artist, title) = (
            group.mbid.clone(),
            group.artist_name.clone(),
            group.title.clone(),
        );
        let answer = self
            .upstream()
            .cache()
            .get_or_fetch(
                &self.audiodb_album_key(&group.mbid),
                Policy::AUDIODB,
                priority,
                move |priority| async move {
                    let mut found = client.album_by_mbid(&mbid, priority).await?;
                    if found.is_none() && fallback {
                        found = client.search_album(&artist, &title, priority).await?;
                    }
                    Ok::<_, ProviderError>(match found {
                        Some(album) => Fetched::Found(AlbumImages {
                            album_thumb_url: album.thumb,
                            album_back_url: album.back,
                            album_cdart_url: album.cdart,
                            album_spine_url: album.spine,
                            album_3d_case_url: album.case_3d,
                            album_3d_flat_url: album.flat_3d,
                            album_3d_face_url: album.face_3d,
                            album_3d_thumb_url: album.thumb_3d,
                        }),
                        None => Fetched::Missing,
                    })
                },
            )
            .await;
        // A failure is recorded where it happened and stores nothing, so
        // the next visit tries again.
        answer.ok()
    }

    /// `GET /albums/{album_id}/editions`: every MusicBrainz release of the
    /// album (paged through the release index, so groups with more than 25
    /// editions list them all), flagged owned and chosen, with the one the
    /// page shows.
    pub async fn album_editions(
        &self,
        raw_id: &str,
    ) -> Result<AlbumEditionsResponse, CatalogError> {
        self.album_editions_at(raw_id, RequestPriority::UserInitiated)
            .await
    }

    /// [`Self::album_editions`] with MusicBrainz asked at `priority` for
    /// what the cache does not hold.
    pub async fn album_editions_at(
        &self,
        raw_id: &str,
        priority: RequestPriority,
    ) -> Result<AlbumEditionsResponse, CatalogError> {
        let id = self.album_id(raw_id).await?;
        let group = self
            .group_detail_at(&id, priority)
            .await?
            .ok_or(CatalogError::NotFound)?;
        let mut items = match self.every_edition(&group.mbid, priority).await {
            Ok(items) if !items.is_empty() => items,
            Ok(_) => listed_editions(&group),
            Err(error) => {
                tracing::info!(album = %group.mbid, %error, "edition index unavailable; listing the group lookup's editions");
                listed_editions(&group)
            }
        };
        if let Some(prefs) = self.upstream().settings().edition_preferences() {
            items.sort_by(|a, b| {
                let key_a = prefs.key(&edition_facts_from_item(a));
                let key_b = prefs.key(&edition_facts_from_item(b));
                key_a
                    .cmp(&key_b)
                    .then_with(|| a.release_mbid.cmp(&b.release_mbid))
            });
        }
        let selection = self
            .select_edition_with(&group, priority, Some(&items))
            .await?;
        let matches = |wanted: &Option<String>, id: &str| {
            wanted
                .as_deref()
                .is_some_and(|wanted| wanted.eq_ignore_ascii_case(id))
        };
        for item in &mut items {
            item.is_owned = matches(&selection.owned, &item.release_mbid);
            item.is_pinned = matches(&selection.chosen, &item.release_mbid);
        }
        Ok(AlbumEditionsResponse {
            items,
            pinned_release_mbid: selection.chosen,
            owned_release_mbid: selection.owned,
            selected_release_mbid: selection.selected,
            selected_basis: selection.basis.map(str::to_owned),
        })
    }

    pub(super) fn editions_key(&self, mbid: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        CacheKey::new(
            Source::MusicBrainz,
            &[&namespace, "rg_editions", &mbid.to_ascii_lowercase()],
        )
    }

    fn editions_page_one_key(&self, mbid: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        CacheKey::new(
            Source::MusicBrainz,
            &[&namespace, "rg_editions_p1", &mbid.to_ascii_lowercase()],
        )
    }

    /// Page 0 (`offset = 0`, `limit = EDITION_PAGE`) of one group's releases
    /// from MusicBrainz's release index, cached under `rg_editions_p1` and
    /// shared by `select_edition_with` and `every_edition`.
    pub(super) async fn editions_page_one(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<EditionsPage, CatalogError> {
        let catalog = self.clone();
        let group = mbid.to_owned();
        let page = self
            .cached(
                &self.editions_page_one_key(mbid),
                Policy::MUSICBRAINZ_ENTITY,
                priority,
                move |priority| async move {
                    let (client, _) = catalog.upstream().musicbrainz(priority);
                    let found = client
                        .search_release_group_editions(
                            &group,
                            EDITION_PAGE,
                            0,
                            Criticality::IdentityCritical,
                        )
                        .await
                        .map_err(mb_search_error)?;
                    let total = found.count;
                    let items = found
                        .items
                        .into_iter()
                        .filter_map(droppedneedle_library::identify::sources::edition_from_hit)
                        .filter(|edition| edition.release_group_mbid.eq_ignore_ascii_case(&group))
                        .map(edition_item)
                        .collect();
                    Ok(Fetched::Found(EditionsPage { items, total }))
                },
            )
            .await?;
        Ok(page.unwrap_or(EditionsPage {
            items: Vec::new(),
            total: 0,
        }))
    }

    /// Every release of one group from MusicBrainz's release index, cached
    /// like the group detail, fetched at `priority` on a miss. Reuses the
    /// shared page-1 cache (`rg_editions_p1`) so page 0 is never fetched twice.
    async fn every_edition(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<Vec<AlbumEditionItem>, CatalogError> {
        let catalog = self.clone();
        let group = mbid.to_owned();
        let items = self
            .cached(
                &self.editions_key(mbid),
                Policy::MUSICBRAINZ_ENTITY,
                priority,
                move |priority| async move {
                    let page1 = catalog.editions_page_one(&group, priority).await?;
                    let mut items = page1.items;
                    if page1.total <= u64::from(EDITION_PAGE) {
                        return Ok(Fetched::Found(items));
                    }
                    let (client, _) = catalog.upstream().musicbrainz(priority);
                    for page in 1..EDITION_PAGES {
                        let offset = page * EDITION_PAGE;
                        let found = client
                            .search_release_group_editions(
                                &group,
                                EDITION_PAGE,
                                offset,
                                Criticality::IdentityCritical,
                            )
                            .await
                            .map_err(mb_search_error)?;
                        let total = found.count;
                        let got = found.items.len();
                        items.extend(
                            found
                                .items
                                .into_iter()
                                .filter_map(
                                    droppedneedle_library::identify::sources::edition_from_hit,
                                )
                                .filter(|edition| {
                                    edition.release_group_mbid.eq_ignore_ascii_case(&group)
                                })
                                .map(edition_item),
                        );
                        if got == 0 || u64::from(offset) + got as u64 >= total {
                            break;
                        }
                    }
                    Ok(Fetched::Found(items))
                },
            )
            .await?;
        Ok(items.unwrap_or_default())
    }

    /// `GET /albums/{album_id}/editions/{release_mbid}/tracks`: one
    /// release's tracklist (cached like every release lookup).
    pub async fn edition_tracks(&self, raw_release: &str) -> Result<AlbumTracksInfo, CatalogError> {
        self.edition_tracks_at(raw_release, RequestPriority::UserInitiated)
            .await
    }

    /// [`Self::edition_tracks`] with MusicBrainz asked at `priority` on a
    /// miss.
    pub async fn edition_tracks_at(
        &self,
        raw_release: &str,
        priority: RequestPriority,
    ) -> Result<AlbumTracksInfo, CatalogError> {
        let id = checked_mbid(raw_release, "release")?;
        let release = self
            .release_detail_at(&id, priority)
            .await?
            .ok_or(CatalogError::NotFound)?;
        Ok(tracks_info_from_release(release, id, None))
    }

    /// Cached tracklist for one release, fresh or stale; never dials out.
    pub async fn cached_edition_tracks(&self, raw_release: &str) -> Option<AlbumTracksInfo> {
        let id = checked_mbid(raw_release, "release").ok()?;
        let release = self.cached_release_detail(&id).await?;
        Some(tracks_info_from_release(release, id, None))
    }

    /// `POST /albums/{album_id}/refresh`: drop the album's cached
    /// MusicBrainz, artwork and store answers, then rebuild the header.
    pub async fn album_refresh(
        &self,
        view: &LibraryView,
        raw_id: &str,
    ) -> Result<AlbumBasicInfo, CatalogError> {
        let id = self.album_id(raw_id).await?;
        let region = self.upstream().settings().store_region();
        let mut keys = vec![
            self.group_key(&id),
            self.release_key(&id),
            self.editions_key(&id),
            self.editions_page_one_key(&id),
            self.audiodb_album_key(&id),
            self.album_bio_key(&id),
            release_group_genres_key(&id),
        ];
        keys.extend(region.iter().map(|region| self.purchase_key(&id, region)));
        let cache = self.upstream().cache();
        let mut cached_group = cache
            .peek::<CachedLookup<MbReleaseGroup>>(&self.group_key(&id))
            .await
            .flatten()
            .map(|lookup| lookup.entity);
        if cached_group.is_none()
            && let Some(group_id) = cache
                .peek::<CachedLookup<MbRelease>>(&self.release_key(&id))
                .await
                .flatten()
                .and_then(|lookup| lookup.entity.release_group.map(|group| group.id))
        {
            keys.push(self.group_key(&group_id));
            cached_group = cache
                .peek::<CachedLookup<MbReleaseGroup>>(&self.group_key(&group_id))
                .await
                .flatten()
                .map(|lookup| lookup.entity);
        }
        if let Some(group) = cached_group {
            keys.push(self.group_key(&group.id));
            keys.push(self.editions_key(&group.id));
            keys.push(self.editions_page_one_key(&group.id));
            keys.push(self.audiodb_album_key(&group.id));
            keys.push(self.album_bio_key(&group.id));
            keys.push(release_group_genres_key(&group.id));
            keys.extend(
                group
                    .releases
                    .iter()
                    .map(|release| self.release_key(&release.id)),
            );
            keys.extend(
                region
                    .iter()
                    .map(|region| self.purchase_key(&group.id, region)),
            );
        }
        self.forget(&keys).await;
        self.album_basic(view, &id).await
    }

    /// The purchase cache key: per MusicBrainz source, store region and set
    /// of extra link providers.
    fn purchase_key(&self, mbid: &str, region: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        CacheKey::hashed(
            Source::Purchase,
            "links",
            &[
                &namespace,
                &mbid.to_ascii_lowercase(),
                &region.to_ascii_uppercase(),
                &self.purchase_links.token(),
            ],
        )
    }

    /// `GET /albums/{album_id}/purchase-options`: store links from
    /// MusicBrainz (group first, then up to two releases, official first),
    /// extra links from purchase-link providers, an iTunes match when
    /// nothing so far is a download store, and a Bandcamp search as the
    /// floor. Kept a week; an answer missing iTunes because iTunes failed
    /// is not kept.
    pub async fn album_purchase_options(
        &self,
        raw_id: &str,
    ) -> Result<PurchaseOptionsResponse, CatalogError> {
        let id = self.album_id(raw_id).await?;
        // Keyed by the resolved group, so refresh and pin changes (which
        // drop the group's key) reach answers asked for by a release id.
        let group = self.group_detail(&id).await?;
        let region = self
            .upstream()
            .settings()
            .store_region()
            .ok_or_else(|| CatalogError::Internal("store region cannot be read".to_owned()))?;
        let catalog = self.clone();
        let key = self.purchase_key(
            group.as_ref().map_or(id.as_str(), |group| &group.mbid),
            &region,
        );
        let options = self
            .cached(
                &key,
                PURCHASE,
                RequestPriority::UserInitiated,
                move |_| async move {
                    let (options, complete) =
                        catalog.build_purchase_options(group, &region).await?;
                    Ok(if complete {
                        Fetched::Found(options)
                    } else {
                        Fetched::Partial(options)
                    })
                },
            )
            .await?;
        Ok(options.unwrap_or_default())
    }

    /// The options plus whether every source answered (only then cached).
    async fn build_purchase_options(
        &self,
        group: GroupCore,
        region: &str,
    ) -> Result<(PurchaseOptionsResponse, bool), CatalogError> {
        let Some(group) = group else {
            return Ok((
                PurchaseOptionsResponse {
                    bandcamp_search_url: bandcamp_album_search(""),
                    ..PurchaseOptionsResponse::default()
                },
                true,
            ));
        };
        let mut links = group.store_links.clone();
        let mut candidates: Vec<&ReleaseSummary> = group.releases.iter().collect();
        candidates.sort_by_key(|release| release.status.as_deref() != Some("Official"));
        for release in candidates.into_iter().take(MAX_PURCHASE_LOOKUPS) {
            if links.iter().any(|link| link.kind == PurchaseKind::Digital) {
                break;
            }
            if let Some(detail) = self.release_detail(&release.id).await? {
                for link in detail.store_links {
                    if !links.iter().any(|known| known.url == link.url) {
                        links.push(link);
                    }
                }
            }
        }
        let artist = group.credit.as_str();
        let mut complete = true;
        if !artist.is_empty() || !group.title.is_empty() {
            let query = PurchaseQuery {
                artist: artist.to_owned(),
                title: group.title.clone(),
                release_group_mbid: group.mbid.clone(),
            };
            let extras = self.purchase_links.links(&query).await;
            complete &= extras.complete;
            for extra in extras.value {
                let Some(address) = WebAddress::parse(&extra.url) else {
                    continue;
                };
                let url = address.as_str();
                if links.iter().any(|known| known.url == url) {
                    continue;
                }
                let store = mapping::store_for(url);
                links.push(PurchaseLink {
                    store: store.to_owned(),
                    label: extra
                        .label
                        .filter(|label| !label.trim().is_empty())
                        .or_else(|| mapping::store_label(store).map(str::to_owned))
                        .unwrap_or_else(|| mapping::host_of(url)),
                    url: url.to_owned(),
                    kind: extra.kind.unwrap_or(PurchaseKind::Digital),
                });
            }
        }
        let has_digital = links.iter().any(|link| link.kind == PurchaseKind::Digital);
        if !has_digital && !artist.is_empty() && !group.title.is_empty() {
            match self
                .upstream()
                .itunes()
                .find_album(artist, &group.title, region, RequestPriority::UserInitiated)
                .await
            {
                Ok(Some(found)) => links.push(PurchaseLink {
                    store: "itunes".to_owned(),
                    label: mapping::store_label("itunes")
                        .unwrap_or("iTunes")
                        .to_owned(),
                    url: found.url,
                    kind: PurchaseKind::Digital,
                }),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(album = %group.mbid, %error, "itunes lookup failed");
                    complete = false;
                }
            }
        }
        let split = |kind: PurchaseKind| {
            let mut chosen: Vec<PurchaseLink> = links
                .iter()
                .filter(|link| link.kind == kind)
                .cloned()
                .collect();
            mapping::sort_links(&mut chosen);
            chosen
        };
        Ok((
            PurchaseOptionsResponse {
                digital: split(PurchaseKind::Digital),
                physical: split(PurchaseKind::Physical),
                free: split(PurchaseKind::Free),
                bandcamp_search_url: bandcamp_album_search(&format!("{artist} {}", group.title)),
            },
            complete,
        ))
    }

    /// `GET /albums/{album_id}/plugin-details`: what metadata plugins add
    /// about the album, kept for an hour per set of plugins. With no
    /// plugin installed it answers empty at once.
    pub async fn album_plugin_details(&self, raw_id: &str) -> Result<PluginDetails, CatalogError> {
        if self.details.token().is_empty() {
            return Ok(PluginDetails::default());
        }
        let id = self.album_id(raw_id).await?;
        let Some(group) = self.group_detail(&id).await? else {
            return Ok(PluginDetails::default());
        };
        let (artist, title, mbid) = (
            group.credit.clone(),
            group.title.clone(),
            group.mbid.clone(),
        );
        self.plugin_details("album", &group.mbid, move |catalog| async move {
            catalog.details.album(&artist, &title, &mbid).await
        })
        .await
    }

    /// `GET /albums/{album_id}/about`: keyless Wikipedia summary and merged
    /// MusicBrainz/ListenBrainz tags. Returns empty when MusicBrainz does not
    /// know the group or is unavailable; never calls TheAudioDB.
    pub async fn album_about(&self, raw_id: &str) -> Result<AlbumAboutResponse, CatalogError> {
        let id = self.album_id(raw_id).await?;
        let group = match self
            .group_detail_at(&id, RequestPriority::UserInitiated)
            .await
        {
            Ok(Some(group)) => group,
            Ok(None) => return Ok(AlbumAboutResponse::default()),
            Err(error) => {
                tracing::warn!(album = %id, %error, "album about unavailable");
                return Ok(AlbumAboutResponse::default());
            }
        };
        let (bio, tags) = tokio::join!(self.album_bio(&group), self.album_about_tags(&group));
        let summary = bio.summary.filter(|text| !text.trim().is_empty());
        let source_url = summary.as_ref().and(bio.source_url);
        Ok(AlbumAboutResponse {
            summary,
            source_url,
            tags,
        })
    }

    /// Cached Wikipedia summary and source URL for an album.
    async fn album_bio(&self, group: &GroupDetail) -> AlbumBio {
        if group.wiki_url.is_none() && group.wikidata_id.is_none() {
            return AlbumBio::default();
        }
        let key = self.album_bio_key(&group.mbid);
        let catalog = self.clone();
        let wiki_url = group.wiki_url.clone();
        let wikidata_id = group.wikidata_id.clone();
        let fetched = self
            .cached(
                &key,
                BIOGRAPHY,
                RequestPriority::UserInitiated,
                move |priority| async move {
                    let wiki = catalog.upstream().wikidata();
                    let mut summary: Option<String> = None;
                    let mut source_url: Option<String> = None;
                    if let Some(title) = wiki_url
                        .as_deref()
                        .and_then(|url| direct_wikipedia_title(url, BIO_LANGUAGE))
                    {
                        let found = wiki
                            .wikipedia_extract(&title, BIO_LANGUAGE, priority)
                            .await
                            .map_err(CatalogError::Unavailable)?;
                        if found.as_deref().is_some_and(|text| !text.trim().is_empty()) {
                            summary = found;
                            source_url = canonical_wikipedia_url(BIO_LANGUAGE, &title);
                        }
                    }
                    if summary.is_none()
                        && let Some(qid) = wikidata_id
                            .or_else(|| wiki_url.as_deref().and_then(wikidata::extract_wikidata_id))
                    {
                        let title = wiki
                            .wikipedia_title_from_wikidata(&qid, BIO_LANGUAGE, priority)
                            .await
                            .map_err(CatalogError::Unavailable)?;
                        if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
                            let found = wiki
                                .wikipedia_extract(&title, BIO_LANGUAGE, priority)
                                .await
                                .map_err(CatalogError::Unavailable)?;
                            if found.as_deref().is_some_and(|text| !text.trim().is_empty()) {
                                summary = found;
                                source_url = canonical_wikipedia_url(BIO_LANGUAGE, &title);
                            }
                        }
                    }
                    let summary = summary
                        .map(|text| text.trim().to_owned())
                        .filter(|text| !text.is_empty());
                    Ok(match summary {
                        Some(summary) => Fetched::Found(AlbumBio {
                            summary: Some(summary),
                            source_url,
                        }),
                        None => Fetched::Missing,
                    })
                },
            )
            .await;
        if let Err(error) = &fetched {
            tracing::debug!(album = %group.mbid, %error, "album Wikipedia summary unavailable");
        }
        fetched.ok().flatten().unwrap_or_default()
    }

    /// Merge MusicBrainz release-group tags with anonymous ListenBrainz
    /// release-group genres when ListenBrainz reads are enabled.
    async fn album_about_tags(&self, group: &GroupDetail) -> Vec<String> {
        let mut lb_curated: Vec<(i64, String)> = Vec::new();
        let mut lb_community: Vec<(i64, String)> = Vec::new();
        if let Some(lb) = self.upstream().listenbrainz() {
            let mbid = group.mbid.to_ascii_lowercase();
            match lb
                .cached_release_group_genres(
                    self.upstream().cache(),
                    std::slice::from_ref(&mbid),
                    &ListenBrainzCredentials::default(),
                    RequestPriority::UserInitiated,
                )
                .await
            {
                Ok(genres) => {
                    if let Some(meta) = genres.get(&mbid) {
                        for tag in &meta.release_group_tags {
                            let trimmed = tag.tag.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if tag.genre_mbid.is_some() {
                                lb_curated.push((tag.count, trimmed.to_owned()));
                            } else {
                                lb_community.push((tag.count, trimmed.to_owned()));
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::debug!(
                        album = %group.mbid,
                        %error,
                        "listenbrainz release-group genres unavailable"
                    );
                }
            }
        }
        lb_curated.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
        lb_community.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
        let mut merged = Vec::new();
        let mut seen = HashSet::new();
        for candidate in lb_curated
            .into_iter()
            .map(|(_, tag)| tag)
            .chain(group.tags.iter().cloned())
            .chain(lb_community.into_iter().map(|(_, tag)| tag))
        {
            let trimmed = candidate.trim();
            if trimmed.is_empty() || !seen.insert(trimmed.to_lowercase()) {
                continue;
            }
            merged.push(trimmed.to_owned());
            if merged.len() >= MAX_ABOUT_TAGS {
                break;
            }
        }
        merged
    }
}

/// Cached Wikipedia summary and source URL for one album.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AlbumBio {
    summary: Option<String>,
    source_url: Option<String>,
}

/// Extract a Wikipedia page title only when `url` is an `http(s)` address on
/// `{lang}.wikipedia.org`, rejecting any other host or scheme.
fn direct_wikipedia_title(url: &str, lang: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let expected_host = format!("{lang}.wikipedia.org");
    if !parsed.host_str()?.eq_ignore_ascii_case(&expected_host) {
        return None;
    }
    wikidata::extract_wikipedia_title(parsed.path())
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())
}

/// Build a canonical Wikipedia article URL from a language code and title.
fn canonical_wikipedia_url(lang: &str, title: &str) -> Option<String> {
    let slug = title.trim().replace(' ', "_");
    if slug.is_empty() {
        return None;
    }
    let mut url = url::Url::parse(&format!("https://{lang}.wikipedia.org/wiki/")).ok()?;
    url.path_segments_mut().ok()?.pop_if_empty().push(&slug);
    WebAddress::parse(url.as_str()).map(String::from)
}

/// Edition facts from a group lookup's release summary.
pub(super) fn edition_facts_from_summary(
    release: &ReleaseSummary,
) -> droppedneedle_library::edition_prefs::EditionFacts<'_> {
    droppedneedle_library::edition_prefs::EditionFacts {
        status: release.status.as_deref(),
        formats: release.formats.iter().map(String::as_str).collect(),
        country: release.country.as_deref(),
        date: release.date.as_deref(),
        text: release
            .title
            .iter()
            .chain(release.disambiguation.iter())
            .map(String::as_str)
            .collect(),
        types: Vec::new(),
    }
}

/// Edition facts from an edition-list item.
pub(super) fn edition_facts_from_item(
    item: &AlbumEditionItem,
) -> droppedneedle_library::edition_prefs::EditionFacts<'_> {
    droppedneedle_library::edition_prefs::EditionFacts {
        status: item.status.as_deref(),
        formats: item.media_formats.iter().map(String::as_str).collect(),
        country: item.country.as_deref(),
        date: item.date.as_deref(),
        text: item
            .title
            .iter()
            .chain(item.disambiguation.iter())
            .map(String::as_str)
            .collect(),
        types: Vec::new(),
    }
}

/// Build an [`AlbumTracksInfo`] from a cached or fetched [`ReleaseDetail`].
pub(super) fn tracks_info_from_release(
    release: ReleaseDetail,
    release_mbid: String,
    basis: Option<&str>,
) -> AlbumTracksInfo {
    AlbumTracksInfo {
        total_tracks: audio_track_count(track_formats(&release.tracks)),
        video_discs: video_discs(&release.tracks),
        total_length: (release.total_length > 0).then_some(release.total_length),
        tracks: release.tracks,
        label: release.label,
        labels: release.labels,
        barcode: release.barcode,
        country: release.country,
        selected_release_mbid: Some(release_mbid),
        pick_basis: basis.map(str::to_owned),
    }
}

/// The library's tracks as a tracklist.
pub(super) fn local_tracks(tracks: Vec<LocalTrack>) -> AlbumTracksInfo {
    let tracks: Vec<AlbumTrack> = tracks
        .into_iter()
        .map(|track| AlbumTrack {
            position: track.track_number,
            title: track.title,
            disc_number: track.disc_number,
            length: track.length_ms,
            recording_id: track.recording_mbid,
            release_track_id: None,
            media_format: None,
        })
        .collect();
    let total: u64 = tracks.iter().filter_map(|track| track.length).sum();
    AlbumTracksInfo {
        total_tracks: u32::try_from(tracks.len()).unwrap_or(u32::MAX),
        total_length: (total > 0).then_some(total),
        tracks,
        ..AlbumTracksInfo::default()
    }
}

fn bandcamp_album_search(term: &str) -> String {
    format!(
        "https://bandcamp.com/search?q={}&item_type=a",
        mapping::quote_plus(term.trim())
    )
}

/// The editions the group lookup itself lists.
fn listed_editions(group: &GroupDetail) -> Vec<AlbumEditionItem> {
    group
        .releases
        .iter()
        .map(|release| AlbumEditionItem {
            release_mbid: release.id.clone(),
            track_count: release.track_count,
            title: release.title.clone(),
            disambiguation: release.disambiguation.clone(),
            date: release.date.clone(),
            country: release.country.clone(),
            packaging: release.packaging.clone(),
            status: release.status.clone(),
            media_formats: release.formats.clone(),
            ..AlbumEditionItem::default()
        })
        .collect()
}

/// One release from the release index as an edition row.
fn edition_item(edition: droppedneedle_library::identify::sources::Edition) -> AlbumEditionItem {
    AlbumEditionItem {
        release_mbid: edition.release_mbid,
        track_count: edition.track_count,
        title: Some(edition.title).filter(|title| !title.is_empty()),
        disambiguation: edition.disambiguation,
        date: edition.date,
        country: edition.country,
        packaging: edition.packaging,
        status: edition.status,
        media_formats: edition.media_formats,
        disc_count: edition.disc_count,
        barcode: edition.barcode,
        label: edition.label,
        catalog_number: edition.catalogue_number,
        is_owned: false,
        is_pinned: false,
    }
}
