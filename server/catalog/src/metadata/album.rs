//! Album pages: header, tracklist, editions, artwork and store links.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use droppedneedle_providers::degradation::scoped;
use droppedneedle_providers::listenbrainz::{ListenBrainzCredentials, release_group_genres_key};
use droppedneedle_providers::musicbrainz::{
    Criticality, MbRelease, MbReleaseGroup,
    cache::{CachedLookup, cached_release, cached_release_group, release_group_key, release_key},
};
use droppedneedle_providers::{
    CacheKey, Fetched, Policy, ProviderError, RequestPriority, Source, WebAddress, wikidata,
};

use super::artist::checked_mbid;
use super::error::CatalogError;
use super::library::{LocalAlbum, LocalTrack};
use super::mapping;
use super::models::{
    AlbumAboutResponse, AlbumBasicInfo, AlbumEditionItem, AlbumEditionsResponse, AlbumImages,
    AlbumInfo, AlbumTrack, AlbumTracksInfo, CatalogSource, PluginDetails, PurchaseKind,
    PurchaseLink, PurchaseOptionsResponse, audio_track_count, track_formats, video_discs,
};
use super::ports::PurchaseQuery;
use super::{
    Answer, BIOGRAPHY, Catalog, PURCHASE, is_mbid, mb_error, mb_search_error, record_mb_down,
};
use crate::local::models::LibraryPlace;
use crate::local::view::LibraryView;

/// Wikipedia edition for album summaries.
const BIO_LANGUAGE: &str = "en";
/// Maximum tags kept on an album's about section.
const MAX_ABOUT_TAGS: usize = 10;
/// Releases consulted for store links.
const MAX_PURCHASE_LOOKUPS: usize = 2;
/// Ranked editions tried when the chosen one has no tracklist.
const TRACKLIST_CANDIDATES: usize = 3;

/// The cached projection of one release-group lookup. `None` is a miss.
pub type GroupCore = Option<GroupDetail>;

/// What album pages keep from a release group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupDetail {
    /// Canonical release-group MBID.
    pub mbid: String,
    /// Title.
    pub title: String,
    /// First credited artist.
    pub artist_name: String,
    /// That artist's MBID.
    pub artist_id: String,
    /// The whole credit as printed, for store searches.
    pub credit: String,
    /// First release date.
    pub first_release_date: Option<String>,
    /// Primary type.
    pub primary_type: Option<String>,
    /// Disambiguation.
    pub disambiguation: Option<String>,
    /// Every release (edition).
    pub releases: Vec<ReleaseSummary>,
    /// Store links on the group itself.
    pub store_links: Vec<PurchaseLink>,
    /// Top tags from MusicBrainz, most voted first.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Wikipedia or Wikidata URL, for the album summary.
    #[serde(default)]
    pub wiki_url: Option<String>,
    /// Wikidata id, for the album summary.
    #[serde(default)]
    pub wikidata_id: Option<String>,
}

/// One edition as the group lookup lists it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseSummary {
    /// Release MBID.
    pub id: String,
    /// Title.
    pub title: Option<String>,
    /// Disambiguation.
    pub disambiguation: Option<String>,
    /// Date.
    pub date: Option<String>,
    /// Country.
    pub country: Option<String>,
    /// Packaging.
    pub packaging: Option<String>,
    /// Status.
    pub status: Option<String>,
    /// Tracks across all media.
    pub track_count: u32,
    /// Media formats, in disc order, without repeats.
    #[serde(default)]
    pub formats: Vec<String>,
    /// Rank among the group's releases, best first.
    pub rank: usize,
}

impl GroupDetail {
    pub(super) fn from_wire(group: MbReleaseGroup) -> Self {
        let ranked: Vec<String> = mapping::ranked_releases(&group.releases)
            .into_iter()
            .map(|release| release.id.clone())
            .collect();
        let releases = group
            .releases
            .iter()
            .map(|release| ReleaseSummary {
                id: release.id.clone(),
                title: release.title.clone(),
                disambiguation: release
                    .disambiguation
                    .clone()
                    .filter(|text| !text.is_empty()),
                date: release.date.clone().filter(|text| !text.is_empty()),
                country: release.country.clone(),
                packaging: release.packaging.clone(),
                status: release.status.clone(),
                track_count: mapping::media_track_count(release),
                formats: release
                    .media
                    .iter()
                    .fold(Vec::new(), |mut formats, medium| {
                        if let Some(format) = medium.format.clone()
                            && !formats.contains(&format)
                        {
                            formats.push(format);
                        }
                        formats
                    }),
                rank: ranked
                    .iter()
                    .position(|id| *id == release.id)
                    .unwrap_or(usize::MAX),
            })
            .collect();
        let mut store_links = Vec::new();
        collect_links(&group.relations, &mut store_links);
        let mut wire_tags: Vec<_> = group.tags.iter().collect();
        wire_tags.sort_by_key(|tag| std::cmp::Reverse(tag.count.unwrap_or(0)));
        let mut seen_tags = HashSet::new();
        let tags = wire_tags
            .into_iter()
            .map(|tag| tag.name.trim())
            .filter(|name| !name.is_empty() && seen_tags.insert(name.to_lowercase()))
            .take(MAX_ABOUT_TAGS)
            .map(str::to_owned)
            .collect();
        let (wikidata_id, wiki_url) = mapping::wiki_info(&group.relations);
        let (artist_name, artist_id) = mapping::first_credit(&group.artist_credit);
        Self {
            title: group
                .title
                .clone()
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| "Unknown Album".to_owned()),
            credit: mapping::full_credit(&group.artist_credit),
            artist_name,
            artist_id,
            first_release_date: group
                .first_release_date
                .clone()
                .filter(|date| !date.is_empty()),
            primary_type: group.primary_type.clone(),
            disambiguation: group.disambiguation.clone().filter(|text| !text.is_empty()),
            releases,
            store_links,
            tags,
            wiki_url,
            wikidata_id,
            mbid: group.id,
        }
    }

    /// Releases in rank order.
    fn ranked(&self) -> Vec<&ReleaseSummary> {
        let mut ranked: Vec<&ReleaseSummary> = self
            .releases
            .iter()
            .filter(|release| release.rank != usize::MAX)
            .collect();
        ranked.sort_by_key(|release| release.rank);
        ranked
    }
}

/// The cached projection of one release lookup. `None` is a miss.
pub type ReleaseCore = Option<ReleaseDetail>;

/// What album pages keep from one release.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseDetail {
    /// Release MBID.
    pub id: String,
    /// Tracklist.
    pub tracks: Vec<AlbumTrack>,
    /// Total length in milliseconds.
    pub total_length: u64,
    /// First label.
    pub label: Option<String>,
    /// Barcode.
    pub barcode: Option<String>,
    /// Country.
    pub country: Option<String>,
    /// Store links on this release.
    pub store_links: Vec<PurchaseLink>,
}

impl ReleaseDetail {
    fn from_wire(release: MbRelease) -> Self {
        let (tracks, total_length) = mapping::extract_tracks(&release);
        let mut store_links = Vec::new();
        collect_links(&release.relations, &mut store_links);
        Self {
            label: mapping::first_label(&release),
            barcode: release.barcode.clone().filter(|code| !code.is_empty()),
            country: release.country.clone(),
            tracks,
            total_length,
            store_links,
            id: release.id,
        }
    }
}

fn collect_links(
    relations: &[droppedneedle_providers::musicbrainz::Relation],
    into: &mut Vec<PurchaseLink>,
) {
    for relation in relations {
        if let Some(link) = mapping::purchase_link(relation, &mapping::RELEASE_STORE_RELATIONS)
            && !into.iter().any(|known| known.url == link.url)
        {
            into.push(link);
        }
    }
}

/// Short edition summary (`1998 · US · CD` or `2018 · GB · 2×CD · 20th anniversary`)
/// matching the edition sheet's facts line.
pub(crate) fn format_edition_label(
    date: Option<&str>,
    country: Option<&str>,
    formats: &[String],
    disambiguation: Option<&str>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(year) = date.map(str::trim).and_then(|d| d.get(..4))
        && year.bytes().all(|b| b.is_ascii_digit())
    {
        parts.push(year.to_owned());
    }
    if let Some(code) = country.map(str::trim).filter(|c| !c.is_empty()) {
        let label = match code.to_ascii_uppercase().as_str() {
            "XW" => "Worldwide",
            "XE" => "Europe",
            "XU" => "Unknown country",
            _ => code,
        };
        parts.push(label.to_owned());
    }
    let mut runs: Vec<(&str, usize)> = Vec::new();
    for format in formats.iter().map(|f| f.trim()).filter(|f| !f.is_empty()) {
        if let Some((last, count)) = runs.last_mut()
            && *last == format
        {
            *count += 1;
        } else {
            runs.push((format, 1));
        }
    }
    if !runs.is_empty() {
        let joined = runs
            .into_iter()
            .map(|(format, count)| {
                if count > 1 {
                    format!("{count}×{format}")
                } else {
                    format.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" + ");
        parts.push(joined);
    }
    if let Some(note) = disambiguation.map(str::trim).filter(|n| !n.is_empty()) {
        parts.push(note.to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The edition an album page shows and why.
struct Selection {
    selected: Option<String>,
    basis: Option<&'static str>,
    owned: Option<String>,
    /// The edition a person chose for the library's copy.
    chosen: Option<String>,
}

/// Releases read per page when listing every edition of a group.
const EDITION_PAGE: u32 = 100;
/// Pages read at most when listing every edition (500 editions).
const EDITION_PAGES: u32 = 5;
/// MusicBrainz caps `lookup_release_group` at 25 releases; groups at or above
/// this count consult the shared page-1 release index cache when choosing a
/// preferred edition.
const GROUP_LOOKUP_RELEASE_CAP: usize = 25;

/// Page 0 of a release group's editions from MusicBrainz's release index,
/// shared between `select_edition_with` and `every_edition`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct EditionsPage {
    items: Vec<AlbumEditionItem>,
    total: u64,
}

impl Catalog {
    pub(super) fn group_key(&self, mbid: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        release_group_key(&namespace, mbid)
    }

    pub(super) fn release_key(&self, mbid: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        release_key(&namespace, mbid)
    }

    /// Cache key of TheAudioDB's album art.
    pub(super) fn audiodb_album_key(&self, mbid: &str) -> CacheKey {
        self.audiodb_key("album", mbid)
    }

    /// Cache key of the album's Wikipedia summary.
    fn album_bio_key(&self, mbid: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        CacheKey::new(
            Source::Wikidata,
            &[&namespace, "album_bio", &mbid.to_ascii_lowercase()],
        )
    }

    /// The cached release-group detail. Sources that hand over a release
    /// MBID where a group belongs resolve through the canonical release cache
    /// before the miss is final.
    pub(super) async fn group_detail(&self, mbid: &str) -> Result<GroupCore, CatalogError> {
        self.group_detail_at(mbid, RequestPriority::UserInitiated)
            .await
    }

    /// The cached release-group detail, fetching at `priority` when none
    /// is fresh.
    pub(super) async fn group_detail_at(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<GroupCore, CatalogError> {
        let (client, namespace) = self.upstream().musicbrainz(priority);
        let cache = self.upstream().cache();
        let outcome = cached_release_group(cache, &client, &namespace, mbid)
            .await
            .map_err(mb_error)?;
        if let Some(lookup) = outcome.value {
            return Ok(Some(GroupDetail::from_wire(lookup.entity)));
        }
        // Fallback for callers that pass a release MBID where a group belongs:
        // resolve via canonical `release:<mbid>`, then read `rg:<group_id>`.
        let release_outcome = cached_release(cache, &client, &namespace, mbid)
            .await
            .map_err(mb_error)?;
        let Some(group_id) = release_outcome
            .value
            .and_then(|lookup| lookup.entity.release_group.map(|group| group.id))
            .filter(|group_id| !group_id.eq_ignore_ascii_case(mbid))
        else {
            return Ok(None);
        };
        let resolved = cached_release_group(cache, &client, &namespace, &group_id)
            .await
            .map_err(mb_error)?;
        Ok(resolved
            .value
            .map(|lookup| GroupDetail::from_wire(lookup.entity)))
    }

    /// The cached release detail.
    async fn release_detail(&self, mbid: &str) -> Result<ReleaseCore, CatalogError> {
        self.release_detail_at(mbid, RequestPriority::UserInitiated)
            .await
    }

    /// The cached release detail, fetching at `priority` on a miss. A page
    /// never joins a background fetch of the same release: it would wait
    /// behind every user request in the queue.
    pub(super) async fn release_detail_at(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<ReleaseCore, CatalogError> {
        let (client, namespace) = self.upstream().musicbrainz(priority);
        let outcome = cached_release(self.upstream().cache(), &client, &namespace, mbid).await;
        match &outcome {
            Ok(outcome) if !outcome.from_cache => self.count_page(priority).await,
            Err(error) if !crate::discover::facts::unsent(error) => self.count_page(priority).await,
            _ => {}
        }
        let outcome = outcome.map_err(mb_error)?;
        Ok(outcome
            .value
            .map(|lookup| ReleaseDetail::from_wire(lookup.entity)))
    }

    /// A release detail already held, fresh or stale; never dials out.
    pub(super) async fn cached_release_detail(&self, mbid: &str) -> Option<ReleaseDetail> {
        self.upstream()
            .cache()
            .peek::<CachedLookup<MbRelease>>(&self.release_key(mbid))
            .await
            .flatten()
            .map(|lookup| ReleaseDetail::from_wire(lookup.entity))
    }

    /// The audio track count ([`audio_track_count`]) of each of
    /// `release_mbids` whose detail is held, fresh or stale; never dials
    /// out. A release not held, or held with no audio tracks, is absent.
    /// Only each medium's format and track count are decoded, so a page of
    /// player albums stays cheap.
    pub async fn held_release_track_counts(
        &self,
        release_mbids: &[String],
    ) -> HashMap<String, u32> {
        #[derive(Deserialize)]
        struct CachedReleaseMedia {
            entity: ReleaseMedia,
        }
        #[derive(Deserialize)]
        struct ReleaseMedia {
            #[serde(default)]
            media: Vec<MediumTracks>,
        }
        #[derive(Deserialize)]
        struct MediumTracks {
            #[serde(default)]
            format: Option<String>,
            #[serde(default)]
            tracks: Vec<serde::de::IgnoredAny>,
        }
        let keys: Vec<CacheKey> = release_mbids
            .iter()
            .map(|mbid| self.release_key(&mbid.to_ascii_lowercase()))
            .collect();
        let held: Vec<Option<Option<CachedReleaseMedia>>> =
            self.upstream().cache().peek_many(&keys).await;
        release_mbids
            .iter()
            .zip(held)
            .filter_map(|(mbid, held)| {
                let media = held.flatten()?.entity.media;
                let count = audio_track_count(media.iter().flat_map(|medium| {
                    std::iter::repeat_n(medium.format.as_deref(), medium.tracks.len())
                }));
                (count > 0).then(|| (mbid.clone(), count))
            })
            .collect()
    }

    /// Short edition labels for releases whose group is already held in the
    /// metadata cache (keyed by lowercased release MBID); never dials out.
    pub async fn held_edition_labels(
        &self,
        group_and_releases: &[(String, String)],
    ) -> HashMap<String, String> {
        #[derive(Deserialize)]
        struct CachedGroupReleases {
            entity: GroupReleases,
        }
        #[derive(Deserialize)]
        struct GroupReleases {
            #[serde(default)]
            releases: Vec<ReleaseEdition>,
        }
        #[derive(Deserialize)]
        struct ReleaseEdition {
            id: String,
            #[serde(default)]
            date: Option<String>,
            #[serde(default)]
            country: Option<String>,
            #[serde(default)]
            disambiguation: Option<String>,
            #[serde(default)]
            media: Vec<EditionMedium>,
        }
        #[derive(Deserialize)]
        struct EditionMedium {
            #[serde(default)]
            format: Option<String>,
        }
        let mut group_mbids: Vec<String> = group_and_releases
            .iter()
            .map(|(group, _)| group.to_ascii_lowercase())
            .collect();
        group_mbids.sort_unstable();
        group_mbids.dedup();
        if group_mbids.is_empty() {
            return HashMap::new();
        }
        let keys: Vec<CacheKey> = group_mbids
            .iter()
            .map(|mbid| self.group_key(mbid))
            .collect();
        let held: Vec<Option<Option<CachedGroupReleases>>> =
            self.upstream().cache().peek_many(&keys).await;
        let groups: HashMap<String, GroupReleases> = group_mbids
            .into_iter()
            .zip(held)
            .filter_map(|(mbid, detail)| Some((mbid, detail.flatten()?.entity)))
            .collect();
        let mut labels = HashMap::new();
        for (group_mbid, release_mbid) in group_and_releases {
            let release_key = release_mbid.to_ascii_lowercase();
            let Some(group) = groups.get(&group_mbid.to_ascii_lowercase()) else {
                continue;
            };
            let Some(release) = group
                .releases
                .iter()
                .find(|release| release.id.eq_ignore_ascii_case(&release_key))
            else {
                continue;
            };
            let formats =
                release
                    .media
                    .iter()
                    .fold(Vec::new(), |mut formats: Vec<String>, medium| {
                        if let Some(format) = medium.format.clone()
                            && !formats.contains(&format)
                        {
                            formats.push(format);
                        }
                        formats
                    });
            if let Some(label) = format_edition_label(
                release.date.as_deref(),
                release.country.as_deref(),
                &formats,
                release.disambiguation.as_deref(),
            ) {
                labels.insert(release_key, label);
            }
        }
        labels
    }

    /// The release-group MBID a route's album id names. A library album
    /// id, alias or merged-away id resolves to the group the album holding
    /// it now is identified as; anything else that is not an MBID is
    /// rejected. Library ids are shaped like MBIDs, so the library is asked
    /// first: one keyed read, and MusicBrainz is never asked for them.
    async fn album_id(&self, raw_id: &str) -> Result<String, CatalogError> {
        let local = raw_id.trim();
        if !local.is_empty() && local.len() <= 128 {
            let local_lookup = if is_mbid(local) {
                std::borrow::Cow::Owned(local.to_ascii_lowercase())
            } else {
                std::borrow::Cow::Borrowed(local)
            };
            match self
                .local()
                .group_for_album(local_lookup.as_ref())
                .await
                .map_err(CatalogError::database)?
            {
                super::library::LocalAlbumLookup::Matched(group) if is_mbid(&group) => {
                    return Ok(group.to_ascii_lowercase());
                }
                super::library::LocalAlbumLookup::Matched(_)
                | super::library::LocalAlbumLookup::Unmatched
                    if is_mbid(local) =>
                {
                    return Err(CatalogError::NotFound);
                }
                super::library::LocalAlbumLookup::Matched(_)
                | super::library::LocalAlbumLookup::Unmatched
                | super::library::LocalAlbumLookup::NotLocal => {}
            }
        }
        checked_mbid(raw_id, "album")
    }

    /// `GET /albums/{album_id}/basic`: the header. A dead MusicBrainz falls
    /// back to the library's copy.
    pub async fn album_basic(
        &self,
        view: &LibraryView,
        raw_id: &str,
    ) -> Result<AlbumBasicInfo, CatalogError> {
        let id = self.album_id(raw_id).await?;
        let (result, context) = scoped(self.build_basic(view, &id)).await;
        result.map(|mut basic| {
            basic.service_status = mapping::service_status(&context);
            basic
        })
    }

    async fn build_basic(
        &self,
        view: &LibraryView,
        id: &str,
    ) -> Result<AlbumBasicInfo, CatalogError> {
        let answer = self
            .musicbrainz_or_library(self.group_detail(id).await, || self.local_album(id))
            .await?;
        let (owned, requested) = self.album_flags(view, &[id.to_owned()]).await;
        let held = owned.get(&id.to_ascii_lowercase());
        let mut basic = match answer {
            Answer::MusicBrainz(group) => self.basic_from_group(&group).await,
            Answer::Library(local) => self.basic_from_local(id, &local).await,
        };
        basic.in_library = held.is_some();
        basic.place = held.map_or(LibraryPlace::NotHeld, |held| held.place);
        basic.local_album_id = held.map(|held| held.local_id.clone());
        basic.requested = !basic.in_library && requested.contains(&id.to_ascii_lowercase());
        Ok(basic)
    }

    /// The header MusicBrainz has, with no library marks.
    async fn basic_from_group(&self, group: &GroupDetail) -> AlbumBasicInfo {
        AlbumBasicInfo {
            title: group.title.clone(),
            musicbrainz_id: group.mbid.clone(),
            artist_name: group.artist_name.clone(),
            artist_id: group.artist_id.clone(),
            release_date: group.first_release_date.clone(),
            year: mapping::year_of(group.first_release_date.as_deref()),
            album_type: group.primary_type.clone(),
            disambiguation: group.disambiguation.clone(),
            in_library: false,
            place: LibraryPlace::NotHeld,
            local_album_id: None,
            requested: false,
            cover_url: mapping::release_group_cover_url(&group.mbid),
            album_thumb_url: self
                .cached_album_images(&group.mbid)
                .await
                .and_then(|images| images.album_thumb_url),
            source: CatalogSource::Musicbrainz,
            service_status: None,
        }
    }

    /// The library's copy of an album, read once per page while
    /// MusicBrainz is down.
    async fn local_album(&self, id: &str) -> Result<Option<LocalAlbum>, CatalogError> {
        let found = self
            .local()
            .album(id)
            .await
            .map_err(CatalogError::database)?;
        if found.is_some() {
            tracing::warn!(album = %id, "musicbrainz unavailable; album page from the library");
        }
        Ok(found)
    }

    async fn basic_from_local(&self, id: &str, local: &LocalAlbum) -> AlbumBasicInfo {
        AlbumBasicInfo {
            title: local.title.clone(),
            musicbrainz_id: id.to_owned(),
            artist_name: local.artist_name.clone(),
            artist_id: local.artist_mbid.clone().unwrap_or_default(),
            release_date: local.release_date.clone(),
            year: mapping::year_of(local.release_date.as_deref()),
            album_type: None,
            disambiguation: None,
            in_library: false,
            place: LibraryPlace::NotHeld,
            local_album_id: None,
            requested: false,
            cover_url: mapping::release_group_cover_url(id),
            album_thumb_url: self
                .cached_album_images(id)
                .await
                .and_then(|images| images.album_thumb_url),
            source: CatalogSource::Library,
            service_status: None,
        }
    }

    /// Pick the edition: the library copy's edition (a person's choice or
    /// the matcher's best fit for the files; the identity row is the one
    /// record of it), then the release closest to the library's file count,
    /// then the saved edition preferences. The library's edition stands even when the
    /// group lookup does not list it (MusicBrainz lists at most 25).
    async fn select_edition(
        &self,
        group: &GroupDetail,
        priority: RequestPriority,
    ) -> Result<Selection, CatalogError> {
        self.select_edition_with(group, priority, None).await
    }

    /// [`Self::select_edition`], optionally reusing already-loaded editions
    /// from [`Self::every_edition`] so `album_editions_at` never duplicates a
    /// page-1 lookup.
    async fn select_edition_with(
        &self,
        group: &GroupDetail,
        priority: RequestPriority,
        preloaded_editions: Option<&[AlbumEditionItem]>,
    ) -> Result<Selection, CatalogError> {
        let evidence = self
            .local()
            .edition_evidence(&group.mbid)
            .await
            .map_err(CatalogError::database)?;
        let ranked = group.ranked();
        let (selected, basis) = if let Some(chosen) = evidence.chosen_release.clone() {
            (Some(chosen), Some("chosen"))
        } else if let Some(owned) = evidence.owned_release.clone() {
            (Some(owned), Some("owned"))
        } else if let Some(closest) = evidence.file_count.and_then(|files| {
            ranked
                .iter()
                .enumerate()
                .filter(|(_, release)| release.track_count > 0)
                .min_by_key(|(rank, release)| (release.track_count.abs_diff(files), *rank))
                .map(|(_, release)| release.id.clone())
        }) {
            (Some(closest), Some("file_count"))
        } else if group.releases.len() < GROUP_LOOKUP_RELEASE_CAP {
            match self.preferred(&ranked) {
                Some(first) => (Some(first), Some("preferred")),
                None => (None, None),
            }
        } else {
            match self
                .preferred_with_page_one(group, &ranked, priority, preloaded_editions)
                .await
            {
                Some(first) => (Some(first), Some("preferred")),
                None => (None, None),
            }
        };
        Ok(Selection {
            selected,
            basis,
            owned: evidence.owned_release,
            chosen: evidence.chosen_release,
        })
    }

    /// The edition the album page shows for `group` when only the saved
    /// edition preferences chose it, for a download no person picked an
    /// edition for. `None` when the library's files or a person decide
    /// the page's edition, when the preferences do not read, or when
    /// MusicBrainz does not know the group. The group is read from the
    /// cache, else fetched at `priority`.
    pub async fn request_edition(
        &self,
        group: &str,
        priority: RequestPriority,
    ) -> Result<Option<String>, CatalogError> {
        let Some(detail) = self.group_detail_at(group, priority).await? else {
            return Ok(None);
        };
        let selection = self.select_edition(&detail, priority).await?;
        Ok(selection
            .selected
            .filter(|_| selection.basis == Some("preferred")))
    }

    /// The edition the saved edition preferences pick, MusicBrainz's rank
    /// breaking ties: what the page shows, and what a request fetches, for
    /// an album the library does not hold.
    fn preferred(&self, ranked: &[&ReleaseSummary]) -> Option<String> {
        // No pick while the preferences do not read: a default pick is
        // not the admin's choice.
        let prefs = self.upstream().settings().edition_preferences()?;
        ranked
            .iter()
            .enumerate()
            .min_by_key(|(rank, release)| {
                let facts = edition_facts_from_summary(release);
                (prefs.key(&facts), *rank)
            })
            .map(|(_, release)| release.id.clone())
    }

    /// [`Self::preferred`] for release groups at or above MusicBrainz's
    /// 25-release group-lookup cap: ranks the union of `ranked` and page 0
    /// of the release index (reusing `preloaded_editions`, cached `rg_editions`,
    /// or `rg_editions_p1`). On a MusicBrainz error, falls back to `ranked`.
    async fn preferred_with_page_one(
        &self,
        group: &GroupDetail,
        ranked: &[&ReleaseSummary],
        priority: RequestPriority,
        preloaded_editions: Option<&[AlbumEditionItem]>,
    ) -> Option<String> {
        let prefs = self.upstream().settings().edition_preferences()?;
        let extra: Vec<AlbumEditionItem> = if let Some(preloaded) = preloaded_editions {
            preloaded.to_vec()
        } else if let Some(cached) = self
            .upstream()
            .cache()
            .peek::<Vec<AlbumEditionItem>>(&self.editions_key(&group.mbid))
            .await
            .flatten()
        {
            cached
        } else {
            match self.editions_page_one(&group.mbid, priority).await {
                Ok(page) => page.items,
                Err(error) => {
                    tracing::info!(
                        album = %group.mbid,
                        %error,
                        "page-1 edition lookup unavailable; selecting from group releases"
                    );
                    Vec::new()
                }
            }
        };
        let mut seen: HashSet<String> = HashSet::new();
        let mut best: Option<(
            droppedneedle_library::edition_prefs::PreferenceKey,
            usize,
            String,
        )> = None;
        let mut consider =
            |id: &str, key: droppedneedle_library::edition_prefs::PreferenceKey, rank: usize| {
                let lower = id.to_ascii_lowercase();
                if !seen.insert(lower) {
                    return;
                }
                let replace = match &best {
                    None => true,
                    Some((best_key, best_rank, best_id)) => {
                        (key, rank, id) < (*best_key, *best_rank, best_id.as_str())
                    }
                };
                if replace {
                    best = Some((key, rank, id.to_owned()));
                }
            };
        for (rank, release) in ranked.iter().enumerate() {
            let facts = edition_facts_from_summary(release);
            consider(&release.id, prefs.key(&facts), rank);
        }
        for item in &extra {
            let facts = edition_facts_from_item(item);
            consider(&item.release_mbid, prefs.key(&facts), usize::MAX);
        }
        best.map(|(_, _, id)| id)
    }

    async fn tracks_for_group(
        &self,
        group: &GroupDetail,
        priority: RequestPriority,
    ) -> Result<AlbumTracksInfo, CatalogError> {
        let selection = self.select_edition(group, priority).await?;
        let mut candidates: Vec<String> = selection.selected.iter().cloned().collect();
        for release in group.ranked().into_iter().take(TRACKLIST_CANDIDATES) {
            if !candidates.contains(&release.id) {
                candidates.push(release.id.clone());
            }
        }
        for candidate in candidates {
            let Some(release) = self.release_detail_at(&candidate, priority).await? else {
                continue;
            };
            if release.tracks.is_empty() {
                continue;
            }
            let basis = if Some(&candidate) == selection.selected.as_ref() {
                selection.basis
            } else {
                Some("ranked")
            };
            return Ok(tracks_info_from_release(release, candidate, basis));
        }
        Ok(AlbumTracksInfo::default())
    }

    /// `GET /albums/{album_id}/tracks`: the shown edition's tracklist. A
    /// dead MusicBrainz falls back to the library's tracks.
    pub async fn album_tracks(&self, raw_id: &str) -> Result<AlbumTracksInfo, CatalogError> {
        self.album_tracks_at(raw_id, RequestPriority::UserInitiated)
            .await
    }

    /// [`Catalog::album_tracks`] with MusicBrainz asked at `priority`.
    pub async fn album_tracks_at(
        &self,
        raw_id: &str,
        priority: RequestPriority,
    ) -> Result<AlbumTracksInfo, CatalogError> {
        let id = self.album_id(raw_id).await?;
        let answer = self
            .musicbrainz_or_library(self.group_detail_at(&id, priority).await, || {
                self.local_album(&id)
            })
            .await?;
        match answer {
            Answer::MusicBrainz(group) => self.tracks_for_group(&group, priority).await,
            Answer::Library(local) => Ok(local_tracks(local.tracks)),
        }
    }

    /// The album page with its providers asked at `priority`.
    pub(super) async fn build_album(
        &self,
        id: &str,
        priority: RequestPriority,
    ) -> Result<AlbumInfo, CatalogError> {
        let answer = self
            .musicbrainz_or_library(self.group_detail_at(id, priority).await, || {
                self.local_album(id)
            })
            .await?;
        let group = match answer {
            Answer::MusicBrainz(group) => group,
            Answer::Library(local) => {
                let basic = self.basic_from_local(id, &local).await;
                let images = self.cached_album_images(id).await.unwrap_or_default();
                return Ok(AlbumInfo {
                    basic,
                    tracks: local_tracks(local.tracks),
                    images,
                });
            }
        };
        let (basic, tracks, images) = tokio::join!(
            self.basic_from_group(&group),
            self.tracks_for_group(&group, priority),
            self.album_images_lookup(&group, priority)
        );
        let images = images.flatten();
        let tracks = match tracks {
            Ok(tracks) => tracks,
            Err(error) => {
                record_mb_down(&error);
                tracing::warn!(album = %group.mbid, %error, "tracklist unavailable; header only");
                AlbumTracksInfo::default()
            }
        };
        let mut basic = basic;
        if basic.album_thumb_url.is_none() {
            basic.album_thumb_url = images
                .as_ref()
                .and_then(|images| images.album_thumb_url.clone());
        }
        Ok(AlbumInfo {
            basic,
            tracks,
            images: images.unwrap_or_default(),
        })
    }

    /// TheAudioDB images already held, fresh or stale; never dials out.
    async fn cached_album_images(&self, mbid: &str) -> Option<AlbumImages> {
        self.upstream()
            .cache()
            .peek(&self.audiodb_album_key(mbid))
            .await
            .flatten()
    }

    /// TheAudioDB images as a settled answer: `Some(None)` when AudioDB has
    /// none (or is off), `None` when it could not answer. AudioDB is asked
    /// at `priority`.
    pub(super) async fn album_images_lookup(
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

    fn editions_key(&self, mbid: &str) -> CacheKey {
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
    async fn editions_page_one(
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
fn edition_facts_from_summary(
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
fn edition_facts_from_item(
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
fn tracks_info_from_release(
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
        barcode: release.barcode,
        country: release.country,
        selected_release_mbid: Some(release_mbid),
        pick_basis: basis.map(str::to_owned),
    }
}

/// The library's tracks as a tracklist.
fn local_tracks(tracks: Vec<LocalTrack>) -> AlbumTracksInfo {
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::{Path, State};
    use axum::http::{StatusCode, Uri};
    use axum::routing::get;
    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::config::AppConfig;
    use droppedneedle_kernel::db::Db;
    use droppedneedle_kernel::db::cache::CacheDb;
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::ids::UuidGenerator;
    use droppedneedle_kernel::jobs::Supervisor;
    use droppedneedle_kernel::jobs::queue::JobQueue;
    use droppedneedle_kernel::platform::{Platform, PlatformParts};
    use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
    use droppedneedle_kernel::runtime_config::sections::{
        MbSourceMode, MusicBrainzSettings, UserPreferences,
    };
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_media::playback::listening::ListeningStore;
    use droppedneedle_providers::{ProviderEndpoints, Providers, RequestPriority};
    use serde_json::json;

    use crate::artwork::warm::CoverWarm;
    use crate::discover::facts::KeptFacts;
    use crate::metadata::library::LocalCatalog;
    use crate::metadata::ports::{NoDetails, NoFollows, NoPurchaseLinks};
    use crate::metadata::upstream::{CatalogSettings, Upstream};
    use crate::metadata::{Catalog, PageSources};

    struct TestSettings {
        api_url: String,
    }

    impl CatalogSettings for TestSettings {
        fn musicbrainz(&self) -> Option<MusicBrainzSettings> {
            Some(MusicBrainzSettings {
                source_mode: MbSourceMode::Mirror,
                api_url: self.api_url.clone(),
                rate_limit: 0.0,
                source_id: "test-mirror".to_owned(),
                ..MusicBrainzSettings::default()
            })
        }
        fn preferences(&self) -> UserPreferences {
            UserPreferences::default()
        }
        fn advanced(&self) -> AdvancedSettings {
            AdvancedSettings::default()
        }
        fn listenbrainz_enabled(&self) -> bool {
            false
        }
        fn store_region(&self) -> Option<String> {
            Some("US".to_owned())
        }
    }

    fn test_endpoints(base: &str) -> ProviderEndpoints {
        let unused = "http://127.0.0.1:1".to_owned();
        ProviderEndpoints {
            musicbrainz: format!("{base}/ws/2"),
            brainzmash: unused.clone(),
            coverart: unused.clone(),
            listenbrainz: unused.clone(),
            listenbrainz_labs: unused.clone(),
            lastfm: unused.clone(),
            audiodb: unused.clone(),
            acoustid: unused.clone(),
            discogs: unused.clone(),
            itunes: unused.clone(),
            lrclib: unused.clone(),
            wikidata: unused.clone(),
            wikipedia: "http://127.0.0.1:1/{lang}".to_owned(),
            commons: unused.clone(),
            ticketmaster: unused.clone(),
            skiddle: unused.clone(),
            jambase: unused.clone(),
            geocoding: unused.clone(),
            youtube: unused.clone(),
            youtube_oembed: unused.clone(),
            github_releases: unused.clone(),
            github_api: unused.clone(),
            github_codeload: unused.clone(),
            spotify_api: unused.clone(),
            spotify_links: unused.clone(),
            spotify_accounts: unused.clone(),
            spotify_cover_cdn: None,
            plex_tv: unused.clone(),
            pwned_passwords: unused,
        }
    }

    type MockCallLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

    #[derive(Clone, Default)]
    struct MockState {
        calls: MockCallLog,
        groups: Arc<HashMap<String, serde_json::Value>>,
        search_pages: Arc<HashMap<(String, u32), serde_json::Value>>,
    }

    async fn mock_rg(
        State(state): State<MockState>,
        Path(id): Path<String>,
    ) -> (StatusCode, String) {
        state
            .calls
            .lock()
            .unwrap()
            .push((format!("/ws/2/release-group/{id}"), None));
        match state.groups.get(&id) {
            Some(body) => (StatusCode::OK, body.to_string()),
            None => (StatusCode::NOT_FOUND, r#"{"error":"not found"}"#.to_owned()),
        }
    }

    async fn mock_release_search(State(state): State<MockState>, uri: Uri) -> (StatusCode, String) {
        let params: HashMap<String, String> =
            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        let query = params.get("query").cloned().unwrap_or_default();
        let offset: u32 = params
            .get("offset")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        state.calls.lock().unwrap().push((
            "/ws/2/release".to_owned(),
            Some(format!("{query}@{offset}")),
        ));
        let rg = query
            .strip_prefix("rgid:")
            .unwrap_or(query.as_str())
            .to_owned();
        match state.search_pages.get(&(rg, offset)) {
            Some(body) => (StatusCode::OK, body.to_string()),
            None => (
                StatusCode::OK,
                json!({"count": 0, "offset": offset, "releases": []}).to_string(),
            ),
        }
    }

    fn release_json(
        id: &str,
        rg: &str,
        title: &str,
        status: &str,
        format: &str,
        country: &str,
        date: &str,
    ) -> serde_json::Value {
        json!({
            "id": id,
            "title": title,
            "status": status,
            "country": country,
            "date": date,
            "release-group": {"id": rg},
            "media": [{"position": 1, "format": format, "track-count": 11}]
        })
    }

    #[tokio::test]
    async fn select_edition_and_album_editions_share_page1_cache_and_sort_by_preferences() {
        const SMALL_RG: &str = "11111111-1111-4111-8111-111111111111";
        const LARGE_RG: &str = "22222222-2222-4222-8222-222222222222";
        const COLD_RG: &str = "33333333-3333-4333-8333-333333333333";

        const REL_BOOTLEG: &str = "aaaaaaaa-0000-4000-8000-000000000001";
        const REL_VINYL: &str = "aaaaaaaa-0000-4000-8000-000000000002";
        const REL_CASSETTE: &str = "aaaaaaaa-0000-4000-8000-000000000003";
        const REL_DIGITAL: &str = "aaaaaaaa-0000-4000-8000-000000000004";
        const REL_CD: &str = "aaaaaaaa-0000-4000-8000-000000000005";
        const REL_PAGE2: &str = "aaaaaaaa-0000-4000-8000-000000000099";

        let mut groups = HashMap::new();
        let mut search_pages = HashMap::new();

        // Small group (< 25 releases): Lucene order puts Bootleg/Vinyl/Cassette before Official US Digital/CD.
        let small_items = vec![
            release_json(
                REL_BOOTLEG,
                SMALL_RG,
                "Rumours",
                "Bootleg",
                "CD",
                "JP",
                "1980",
            ),
            release_json(
                REL_VINYL,
                SMALL_RG,
                "Rumours",
                "Official",
                "12\" Vinyl",
                "GB",
                "1977",
            ),
            release_json(
                REL_CASSETTE,
                SMALL_RG,
                "Rumours",
                "Official",
                "Cassette",
                "JP",
                "1977",
            ),
            release_json(
                REL_DIGITAL,
                SMALL_RG,
                "Rumours",
                "Official",
                "Digital Media",
                "US",
                "2004",
            ),
            release_json(REL_CD, SMALL_RG, "Rumours", "Official", "CD", "US", "1987"),
        ];
        groups.insert(
            SMALL_RG.to_owned(),
            json!({"id": SMALL_RG, "title": "Rumours", "primary-type": "Album", "releases": small_items}),
        );
        search_pages.insert(
            (SMALL_RG.to_owned(), 0),
            json!({"count": 5, "offset": 0, "releases": small_items}),
        );

        // Large group (>= 25 releases): the 25 group-lookup releases are all JP Cassettes;
        // page 0 of search has Official US Digital, and total = 120 with a page 1 release.
        let twenty_five_cassettes: Vec<_> = (0..25)
            .map(|i| {
                release_json(
                    &format!("bbbbbbbb-0000-4000-8000-0000000000{i:02}"),
                    LARGE_RG,
                    "Rumours",
                    "Official",
                    "Cassette",
                    "JP",
                    "1985",
                )
            })
            .collect();
        groups.insert(
            LARGE_RG.to_owned(),
            json!({"id": LARGE_RG, "title": "Rumours", "primary-type": "Album", "releases": twenty_five_cassettes}),
        );
        let mut large_page0 = twenty_five_cassettes.clone();
        large_page0.push(release_json(
            REL_DIGITAL,
            LARGE_RG,
            "Rumours",
            "Official",
            "Digital Media",
            "US",
            "2004",
        ));
        search_pages.insert(
            (LARGE_RG.to_owned(), 0),
            json!({"count": 120, "offset": 0, "releases": large_page0}),
        );
        search_pages.insert(
            (LARGE_RG.to_owned(), 100),
            json!({
                "count": 120,
                "offset": 100,
                "releases": [release_json(REL_PAGE2, LARGE_RG, "Rumours", "Official", "12\" Vinyl", "DE", "1977")]
            }),
        );

        // Cold large group (>= 25 releases) where album_editions_at runs FIRST.
        let cold_cassettes: Vec<_> = (0..25)
            .map(|i| {
                release_json(
                    &format!("cccccccc-0000-4000-8000-0000000000{i:02}"),
                    COLD_RG,
                    "Rumours",
                    "Official",
                    "Cassette",
                    "JP",
                    "1985",
                )
            })
            .collect();
        groups.insert(
            COLD_RG.to_owned(),
            json!({"id": COLD_RG, "title": "Rumours", "primary-type": "Album", "releases": cold_cassettes}),
        );
        let mut cold_page0 = cold_cassettes;
        cold_page0.push(release_json(
            REL_CD, COLD_RG, "Rumours", "Official", "CD", "US", "1987",
        ));
        search_pages.insert(
            (COLD_RG.to_owned(), 0),
            json!({"count": 26, "offset": 0, "releases": cold_page0}),
        );

        let state = MockState {
            calls: Arc::new(Mutex::new(Vec::new())),
            groups: Arc::new(groups),
            search_pages: Arc::new(search_pages),
        };
        let app = Router::new()
            .route("/ws/2/release-group/{id}", get(mock_rg))
            .route("/ws/2/release", get(mock_release_search))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let db = Db::scratch("album-editions-test").unwrap();
        let data_dir = db.path().parent().unwrap().to_path_buf();
        let clock = Arc::new(SystemClock);
        let crypto = Arc::new(Crypto::from_key_bytes(&[3u8; 32]).unwrap());
        let settings_store = Arc::new(
            ConfigStore::scratch(
                &data_dir.join("settings"),
                Crypto::from_key_bytes(&[3u8; 32]).unwrap(),
            )
            .unwrap(),
        );
        let platform = Platform::new(PlatformParts {
            config: AppConfig::with_root(0, &data_dir),
            db: db.clone(),
            settings: settings_store,
            crypto: crypto.clone(),
            http: HttpClientFactory::new().unwrap(),
            ids: Arc::new(UuidGenerator),
            supervisor: Supervisor::new(clock.clone(), Default::default()),
        });
        let base = format!("http://{addr}");
        let cache = CacheDb::open(&data_dir.join("cache"), db.path()).await;
        let providers = Arc::new(Providers::build(&platform, test_endpoints(&base), cache));
        let settings = Arc::new(TestSettings {
            api_url: format!("{base}/ws/2"),
        });
        let listening = ListeningStore::new(db.clone(), crypto, clock.clone());
        let queue = JobQueue::new(db.clone(), clock.clone());
        let catalog = Catalog::new(
            Upstream::new(providers, settings, listening),
            LocalCatalog::new(db.clone()),
            PageSources {
                follows: Arc::new(NoFollows),
                purchase_links: Arc::new(NoPurchaseLinks),
                details: Arc::new(NoDetails),
                cover_warm: CoverWarm::new(db.clone(), queue),
                facts: KeptFacts::new(db.clone(), clock),
            },
        );

        let search_calls = |rg: &str, offset: u32| -> usize {
            let needle = format!("rgid:{rg}@{offset}");
            state
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(path, q)| {
                    path == "/ws/2/release" && q.as_deref() == Some(needle.as_str())
                })
                .count()
        };

        // 1. Small group (< 25 releases): request_edition makes 0 search calls.
        let small_pick = catalog
            .request_edition(SMALL_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert_eq!(
            search_calls(SMALL_RG, 0),
            0,
            "<25 group must not fetch page 1"
        );
        assert!(
            matches!(small_pick.as_deref(), Some(REL_DIGITAL | REL_CD)),
            "expected Official Digital/CD, got {small_pick:?}"
        );

        // 2. album_editions_at sorts Lucene-order results with Official Digital/CD first, Bootleg last.
        let small_editions = catalog
            .album_editions_at(SMALL_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        let ids: Vec<&str> = small_editions
            .items
            .iter()
            .map(|e| e.release_mbid.as_str())
            .collect();
        assert!(
            matches!(ids[0], REL_DIGITAL | REL_CD) && matches!(ids[1], REL_DIGITAL | REL_CD),
            "Official Digital/CD must sort before Vinyl/Cassette/Bootleg: {ids:?}"
        );
        assert_eq!(
            *ids.last().unwrap(),
            REL_BOOTLEG,
            "Bootleg must sort last: {ids:?}"
        );

        // 3. Large group (>= 25 releases): request_edition fetches page 0 once and finds Official US Digital.
        let large_pick = catalog
            .request_edition(LARGE_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert_eq!(
            large_pick.as_deref(),
            Some(REL_DIGITAL),
            ">=25 group must fall back to page-1 search and pick Official US Digital"
        );
        assert_eq!(search_calls(LARGE_RG, 0), 1, "page 0 fetched once");
        assert_eq!(
            search_calls(LARGE_RG, 100),
            0,
            "page 1 not fetched by select_edition"
        );

        // 4. every_edition / album_editions_at reuses rg_editions_p1 (0 duplicate page-0 calls)
        //    and fetches page 1 without truncating.
        let large_editions = catalog
            .album_editions_at(LARGE_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert_eq!(
            search_calls(LARGE_RG, 0),
            1,
            "every_edition must reuse cached rg_editions_p1 without re-fetching page 0"
        );
        assert_eq!(
            search_calls(LARGE_RG, 100),
            1,
            "every_edition must fetch page 1 when total > 100"
        );
        assert!(
            large_editions
                .items
                .iter()
                .any(|e| e.release_mbid == REL_PAGE2),
            "page 1 release must not be truncated"
        );
        assert_eq!(
            large_editions.items[0].release_mbid, REL_DIGITAL,
            "Official US Digital must sort first"
        );

        // 5. Cold album_editions_at on >=25 group calls every_edition before select_edition: only 1 page-0 call.
        let cold_editions = catalog
            .album_editions_at(COLD_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert_eq!(
            search_calls(COLD_RG, 0),
            1,
            "album_editions_at on cold cache must make only 1 page-0 call total"
        );
        assert_eq!(cold_editions.selected_release_mbid.as_deref(), Some(REL_CD));

        server.abort();
    }

    #[tokio::test]
    async fn album_plugin_details_short_circuits_with_zero_plugins() {
        const RG: &str = "44444444-4444-4444-8444-444444444444";

        let state = MockState::default();
        let app = Router::new()
            .route("/ws/2/release-group/{id}", get(mock_rg))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let db = Db::scratch("album-plugin-details-zero").unwrap();
        let data_dir = db.path().parent().unwrap().to_path_buf();
        let clock = Arc::new(SystemClock);
        let crypto = Arc::new(Crypto::from_key_bytes(&[7u8; 32]).unwrap());
        let settings_store = Arc::new(
            ConfigStore::scratch(
                &data_dir.join("settings"),
                Crypto::from_key_bytes(&[7u8; 32]).unwrap(),
            )
            .unwrap(),
        );
        let platform = Platform::new(PlatformParts {
            config: AppConfig::with_root(0, &data_dir),
            db: db.clone(),
            settings: settings_store,
            crypto: crypto.clone(),
            http: HttpClientFactory::new().unwrap(),
            ids: Arc::new(UuidGenerator),
            supervisor: Supervisor::new(clock.clone(), Default::default()),
        });
        let base = format!("http://{addr}");
        let cache = CacheDb::open(&data_dir.join("cache"), db.path()).await;
        let providers = Arc::new(Providers::build(&platform, test_endpoints(&base), cache));
        let settings = Arc::new(TestSettings {
            api_url: format!("{base}/ws/2"),
        });
        let listening = ListeningStore::new(db.clone(), crypto, clock.clone());
        let queue = JobQueue::new(db.clone(), clock.clone());
        let catalog = Catalog::new(
            Upstream::new(providers, settings, listening),
            LocalCatalog::new(db.clone()),
            PageSources {
                follows: Arc::new(NoFollows),
                purchase_links: Arc::new(NoPurchaseLinks),
                details: Arc::new(NoDetails),
                cover_warm: CoverWarm::new(db.clone(), queue),
                facts: KeptFacts::new(db.clone(), clock),
            },
        );

        let details = catalog.album_plugin_details(RG).await.unwrap();
        assert_eq!(details, super::PluginDetails::default());
        assert!(
            state.calls.lock().unwrap().is_empty(),
            "album_plugin_details must make 0 MusicBrainz calls when no metadata plugins are installed"
        );
        server.abort();
    }

    #[tokio::test]
    async fn stored_incomplete_artist_rgs_is_not_walking() {
        use droppedneedle_providers::musicbrainz::cache::{
            CachedArtistReleaseGroups, CachedReleaseGroupItem, artist_release_groups_key,
        };
        use droppedneedle_providers::{Fetched, Policy};

        const ARTIST: &str = "55555555-5555-4555-8555-555555555555";
        const RG: &str = "66666666-6666-4666-8666-666666666666";

        let db = Db::scratch("stored-incomplete-artist-rgs").unwrap();
        let data_dir = db.path().parent().unwrap().to_path_buf();
        let clock = Arc::new(SystemClock);
        let crypto = Arc::new(Crypto::from_key_bytes(&[8u8; 32]).unwrap());
        let settings_store = Arc::new(
            ConfigStore::scratch(
                &data_dir.join("settings"),
                Crypto::from_key_bytes(&[8u8; 32]).unwrap(),
            )
            .unwrap(),
        );
        let platform = Platform::new(PlatformParts {
            config: AppConfig::with_root(0, &data_dir),
            db: db.clone(),
            settings: settings_store,
            crypto: crypto.clone(),
            http: HttpClientFactory::new().unwrap(),
            ids: Arc::new(UuidGenerator),
            supervisor: Supervisor::new(clock.clone(), Default::default()),
        });
        let base = "http://127.0.0.1:9";
        let cache = CacheDb::open(&data_dir.join("cache"), db.path()).await;
        let providers = Arc::new(Providers::build(&platform, test_endpoints(base), cache));
        let settings = Arc::new(TestSettings {
            api_url: format!("{base}/ws/2"),
        });
        let listening = ListeningStore::new(db.clone(), crypto, clock.clone());
        let queue = JobQueue::new(db.clone(), clock.clone());
        let catalog = Catalog::new(
            Upstream::new(providers.clone(), settings, listening),
            LocalCatalog::new(db.clone()),
            PageSources {
                follows: Arc::new(NoFollows),
                purchase_links: Arc::new(NoPurchaseLinks),
                details: Arc::new(NoDetails),
                cover_warm: CoverWarm::new(db.clone(), queue),
                facts: KeptFacts::new(db.clone(), clock),
            },
        );
        let (_, ns) = catalog
            .upstream()
            .musicbrainz(RequestPriority::UserInitiated);
        let key = artist_release_groups_key(&ns, ARTIST);
        providers.cache.keep(
            &key,
            Policy::DISCOGRAPHY,
            &Fetched::Found(CachedArtistReleaseGroups {
                items: vec![CachedReleaseGroupItem {
                    id: RG.to_owned(),
                    title: Some("Cap Album".to_owned()),
                    primary_type: Some("Album".to_owned()),
                    secondary_types: Vec::new(),
                    first_release_date: Some("2005-01-01".to_owned()),
                    artist_name: Some("Cap Band".to_owned()),
                    credited_artist_mbids: vec![ARTIST.to_owned()],
                }],
                complete: false,
                total: 1_200,
                artist_name: Some("Cap Band".to_owned()),
                release_fallback_checked: false,
            }),
        );
        let _ = providers.cache.fresh(&key).await;

        let list = catalog
            .release_groups(ARTIST, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert!(
            !list.walking,
            "stored incomplete follow_poll row must have walking == false"
        );
        assert!(!list.complete);
        assert_eq!(list.items.len(), 1);

        let complete = catalog
            .complete_release_groups(ARTIST, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert!(
            matches!(complete, Some(ref items) if items.len() == 1 && items[0].id == RG),
            "complete_release_groups must return Ok(Some(..)) for stored follow_poll row: {complete:?}"
        );
    }
}
