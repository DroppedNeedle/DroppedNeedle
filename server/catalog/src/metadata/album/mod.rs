//! Album pages: header, tracklist, editions, artwork and store links.

mod editions_about;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use droppedneedle_providers::degradation::scoped;
use droppedneedle_providers::musicbrainz::{
    MbRelease, MbReleaseGroup,
    cache::{CachedLookup, cached_release, cached_release_group, release_group_key, release_key},
};
use droppedneedle_providers::{CacheKey, RequestPriority, Source};

use super::artist::checked_mbid;
use super::error::CatalogError;
use super::library::LocalAlbum;
use super::mapping;
use super::models::{
    AlbumBasicInfo, AlbumEditionItem, AlbumInfo, AlbumTrack, AlbumTracksInfo, CatalogSource,
    PurchaseLink, audio_track_count,
};
use super::{Answer, Catalog, is_mbid, mb_error, record_mb_down};
use crate::local::models::LibraryPlace;
use crate::local::view::LibraryView;

/// Maximum tags kept on an album's about section.
const MAX_ABOUT_TAGS: usize = 10;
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
    /// Exact-edition label identities.
    #[serde(default)]
    pub labels: Vec<super::labels::ReleaseLabel>,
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
            labels: super::labels::release_labels(&release),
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
pub(super) const GROUP_LOOKUP_RELEASE_CAP: usize = 25;

/// Page 0 of a release group's editions from MusicBrainz's release index,
/// shared between `select_edition_with` and `every_edition`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct EditionsPage {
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
}

use self::editions_about::{
    edition_facts_from_item, edition_facts_from_summary, local_tracks, tracks_info_from_release,
};
