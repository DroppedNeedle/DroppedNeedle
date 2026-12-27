//! Artist pages: header, biography, discography and store links.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use droppedneedle_library::scan::naming::{UNKNOWN_ARTIST_ID, VARIOUS_ARTISTS_ID};
use droppedneedle_providers::audiodb;
use droppedneedle_providers::degradation::scoped;
use droppedneedle_providers::musicbrainz::{
    Criticality, MAX_PAGE_LIMIT, MbArtist,
    cache::{
        CachedArtistReleaseGroups, CachedReleaseGroupItem, artist_key, artist_release_groups_key,
        cached_artist, credited_artist_name,
    },
};
use droppedneedle_providers::wikidata::ArtistPictureIds;
use droppedneedle_providers::{CacheKey, Fetched, Policy, ProviderError, RequestPriority, Source};

use super::error::CatalogError;
use super::mapping;
use super::models::{
    ArtistExtendedInfo, ArtistImages, ArtistInfo, ArtistPurchaseOptionsResponse, ArtistReleases,
    CatalogSource, ExternalLink, LifeSpan, OwnedRelease, OwnedReleases, PluginDetails,
    PurchaseLink, ReleaseItem, ReleaseType,
};
use super::{Answer, BIOGRAPHY, Catalog, is_mbid, mb_error, mb_search_error, record_mb_down};
use crate::artwork::ArtistImageCandidate;
use crate::artwork::cache::ImageCredit;
use crate::artwork::warm::WarmTargets;
use crate::collections::state::AutoDownloadState;
use crate::discover::facts::MeteredSource;
use crate::local::models::LibraryPlace;
use crate::local::view::LibraryView;
use droppedneedle_kernel::runtime_config::sections::MbSourceMode;

/// Most discography pages fetched per artist.
const MAX_RELEASE_GROUP_PAGES: u32 = 10;
/// Wikipedia edition for biographies.
const BIO_LANGUAGE: &str = "en";
/// Most tags and most aliases shown on the header.
const MAX_TAGS: usize = 10;
/// How long a failed discography walk keeps serving page 0 before retrying.
const WARMING_FAILURE_COOLDOWN_MS: i64 = 30_000;
/// Most in-memory warming or cooling-down discographies held at once.
const MAX_WARMING_DISCOGRAPHIES: usize = 64;

/// The cached projection of one MusicBrainz artist lookup. `None` is a
/// definitive miss.
pub type ArtistCore = Option<ArtistDetail>;

/// What the artist pages keep from MusicBrainz.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtistDetail {
    /// Canonical MBID (after any merge redirect).
    pub mbid: String,
    /// Name.
    pub name: String,
    /// Disambiguation comment.
    pub disambiguation: Option<String>,
    /// Artist type.
    pub artist_type: Option<String>,
    /// Country code.
    pub country: Option<String>,
    /// Life span.
    pub life_span: Option<LifeSpan>,
    /// Tags, most voted first.
    pub tags: Vec<String>,
    /// Aliases.
    pub aliases: Vec<String>,
    /// Known links.
    pub external_links: Vec<ExternalLink>,
    /// The artist's own store pages.
    pub store_links: Vec<PurchaseLink>,
    /// Wikidata id, for the portrait.
    pub wikidata_id: Option<String>,
    /// Wikipedia or Wikidata URL, for the biography.
    pub wiki_url: Option<String>,
}

impl ArtistDetail {
    fn from_wire(artist: MbArtist) -> Self {
        let mut tags: Vec<_> = artist.tags.iter().collect();
        tags.sort_by_key(|left| std::cmp::Reverse(left.count.unwrap_or(0)));
        let mut seen = HashSet::new();
        let tags = tags
            .into_iter()
            .map(|tag| tag.name.clone())
            .filter(|name| !name.is_empty() && seen.insert(name.clone()))
            .take(MAX_TAGS)
            .collect();
        let aliases = artist
            .aliases
            .iter()
            .map(|alias| alias.name.clone())
            .filter(|name| !name.is_empty())
            .take(MAX_TAGS)
            .collect();
        let (wikidata_id, wiki_url) = mapping::wiki_info(&artist.relations);
        let mut store_links: Vec<PurchaseLink> = Vec::new();
        for relation in &artist.relations {
            if let Some(link) = mapping::purchase_link(relation, &mapping::ARTIST_STORE_RELATIONS)
                && !store_links.iter().any(|known| known.url == link.url)
            {
                store_links.push(link);
            }
        }
        mapping::sort_links(&mut store_links);
        Self {
            name: artist
                .name
                .clone()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "Unknown Artist".to_owned()),
            disambiguation: artist
                .disambiguation
                .clone()
                .filter(|text| !text.is_empty()),
            artist_type: artist.artist_type.clone(),
            country: artist.country.clone(),
            life_span: artist.life_span.as_ref().map(|span| LifeSpan {
                begin: span.begin.clone(),
                end: span.end.clone(),
                ended: span.ended,
            }),
            tags,
            aliases,
            external_links: mapping::external_links(&artist.relations),
            store_links,
            wikidata_id,
            wiki_url,
            mbid: artist.id,
        }
    }
}

/// One release group kept for discography pages (shared canonical wire shape).
pub type ReleaseGroupItem = CachedReleaseGroupItem;

/// An artist's release groups. `complete` is false while the rest of a
/// large discography is still being fetched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReleaseGroupList {
    /// Release groups in MusicBrainz order, duplicates dropped.
    pub items: Vec<ReleaseGroupItem>,
    /// Whether every page has been fetched.
    pub complete: bool,
    /// Release groups MusicBrainz lists for the artist, before filtering.
    #[serde(default)]
    pub total: u64,
    /// Canonical artist name matching the queried artist MBID in credits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_name: Option<String>,
    /// True once an empty `/release-group` browse ran the `/release` fallback.
    #[serde(default)]
    pub release_fallback_checked: bool,
    /// Whether the walker is still fetching the rest (or cooling down after a
    /// failure). True for in-memory warming page 0, which is never stored.
    #[serde(skip)]
    pub walking: bool,
}

impl From<CachedArtistReleaseGroups> for ReleaseGroupList {
    fn from(cached: CachedArtistReleaseGroups) -> Self {
        Self {
            items: cached.items,
            complete: cached.complete,
            total: cached.total,
            artist_name: cached.artist_name,
            release_fallback_checked: cached.release_fallback_checked,
            walking: false,
        }
    }
}

impl From<ReleaseGroupList> for CachedArtistReleaseGroups {
    fn from(list: ReleaseGroupList) -> Self {
        Self {
            items: list.items,
            complete: list.complete,
            total: list.total,
            artist_name: list.artist_name,
            release_fallback_checked: list.release_fallback_checked,
        }
    }
}

/// In-memory page 0 held while a large discography walks or cools down after a
/// failure. Both variants carry `complete: false, walking: true` so
/// `complete_release_groups` returns `Ok(None)` and Discover never stores a
/// partial page-0 list as complete.
pub(super) enum WarmingDiscography {
    Running(ReleaseGroupList),
    Failed {
        list: ReleaseGroupList,
        until_ms: i64,
    },
}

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

/// A discography split into the three sections the pages show, each
/// newest first, filtered by the release-type preferences and flagged
/// against the library. `albums` is the album-like section: every kept
/// primary type but EP and Single lands there, Broadcast and Other
/// included.
#[derive(Debug, Clone, Default)]
pub struct Discography {
    /// Albums, and every other kept primary type but EP and Single
    /// (Broadcast, Other).
    pub albums: Vec<ReleaseItem>,
    /// EPs.
    pub eps: Vec<ReleaseItem>,
    /// Singles.
    pub singles: Vec<ReleaseItem>,
}

/// The cached biography and portrait.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Biography {
    /// Wikipedia introduction.
    pub description: Option<String>,
    /// Wikidata/Commons portrait.
    pub image: Option<String>,
    /// The portrait's Commons credit. Absent in an answer cached before
    /// credits were kept.
    #[serde(default)]
    pub image_credit: Option<ImageCredit>,
    /// The portrait lookup failed, so "no image" is not an answer. Never
    /// cached: a failed fetch is not stored.
    #[serde(skip)]
    pub image_failed: bool,
}

/// The artist's own image and the discography's covers, as the page
/// lists them.
fn artist_targets(info: &ArtistInfo) -> WarmTargets {
    let mut targets = WarmTargets::default();
    targets.artist(Some(&info.musicbrainz_id));
    for release in info.albums.iter().chain(&info.eps).chain(&info.singles) {
        targets.cover(Some(&release.id));
    }
    targets
}

/// Validate and lowercase an MBID from a path.
pub(super) fn checked_mbid(raw: &str, what: &str) -> Result<String, CatalogError> {
    let mbid = raw.trim().to_ascii_lowercase();
    if is_mbid(&mbid) {
        Ok(mbid)
    } else {
        Err(CatalogError::Invalid(format!(
            "Invalid or unknown {what} ID: {raw}"
        )))
    }
}

impl Catalog {
    /// Cache key of the MusicBrainz artist detail.
    pub(super) fn artist_detail_key(&self, mbid: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        artist_key(&namespace, mbid)
    }

    /// Cache key of the artist's release-group list.
    pub(super) fn release_groups_key(&self, mbid: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        artist_release_groups_key(&namespace, mbid)
    }

    /// Cache key for Wikidata artist ids (`P18` + `P2850`).
    pub(super) fn artist_picture_ids_key(qid: &str) -> CacheKey {
        CacheKey::new(Source::Wikidata, &["artist_wikidata_ids", qid])
    }

    /// Cached Wikidata `P18` (Commons filename) and `P2850` (Apple Music
    /// artist id) for `qid`, shared between biography, top-songs, and artwork
    /// lookup.
    pub(super) async fn wikidata_picture_ids(
        &self,
        qid: &str,
        priority: RequestPriority,
    ) -> Result<Option<ArtistPictureIds>, CatalogError> {
        let key = Self::artist_picture_ids_key(qid);
        let catalog = self.clone();
        let qid = qid.to_owned();
        self.cached(&key, BIOGRAPHY, priority, move |priority| async move {
            let ids = catalog
                .upstream()
                .wikidata()
                .artist_picture_ids(&qid, priority)
                .await
                .map_err(CatalogError::Unavailable)?;
            Ok(match ids {
                Some(ids) => Fetched::Found(ids),
                None => Fetched::Missing,
            })
        })
        .await
    }

    /// Cached Wikidata item id (`Q...`) matched by MusicBrainz artist id (`P434`).
    pub(super) async fn wikidata_item_for_mbid(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<Option<String>, CatalogError> {
        let normalized = mbid.to_ascii_lowercase();
        let key = CacheKey::new(Source::Wikidata, &["p434_item", &normalized]);
        let catalog = self.clone();
        self.cached(&key, BIOGRAPHY, priority, move |priority| async move {
            let item = catalog
                .upstream()
                .wikidata()
                .item_for_musicbrainz_artist(&normalized, priority)
                .await
                .map_err(CatalogError::Unavailable)?;
            Ok(match item {
                Some(qid) => Fetched::Found(qid),
                None => Fetched::Missing,
            })
        })
        .await
    }

    /// Cache key of TheAudioDB's artist art.
    pub(super) fn audiodb_artist_key(&self, mbid: &str) -> CacheKey {
        self.audiodb_key("artist", mbid)
    }

    /// Cache key of one TheAudioDB answer. A name match may be another
    /// artist's or album's art, so whether the name search is on is in the
    /// key; so is a tag of the saved API key, since the free key answers
    /// less than a premium one and a mistyped key answers nothing.
    pub(super) fn audiodb_key(&self, kind: &str, mbid: &str) -> CacheKey {
        let advanced = self.upstream().settings().advanced();
        let api_key = advanced.audiodb_api_key.expose().trim();
        let api_key = if api_key.is_empty() {
            audiodb::FREE_API_KEY
        } else {
            api_key
        };
        CacheKey::new(
            Source::AudioDb,
            &[
                if advanced.audiodb_name_search_fallback {
                    "by_name"
                } else {
                    "by_id"
                },
                &CacheKey::secret_tag(api_key),
                kind,
                &mbid.to_ascii_lowercase(),
            ],
        )
    }

    /// The cached MusicBrainz artist detail at `priority`, `None` for a
    /// definitive miss. A page joins only a fetch a page started, so it
    /// never waits behind an image resolve or a warm-up queued at a lower
    /// priority.
    pub(super) async fn artist_detail(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<ArtistCore, CatalogError> {
        let (client, namespace) = self.upstream().musicbrainz(priority);
        let outcome = cached_artist(self.upstream().cache(), &client, &namespace, mbid).await;
        match &outcome {
            Ok(outcome) if !outcome.from_cache => self.count_page(priority).await,
            Err(error) if !crate::discover::facts::unsent(error) => self.count_page(priority).await,
            _ => {}
        }
        let outcome = outcome.map_err(mb_error)?;
        Ok(outcome
            .value
            .map(|lookup| ArtistDetail::from_wire(lookup.entity)))
    }

    /// Validate an artist MBID and reject local-artist UUIDs and sentinel
    /// placeholder ids (`VARIOUS_ARTISTS_ID`, `UNKNOWN_ARTIST_ID`) before
    /// dialing MusicBrainz.
    pub(super) async fn checked_artist_mbid(&self, raw_mbid: &str) -> Result<String, CatalogError> {
        let mbid = checked_mbid(raw_mbid, "artist")?;
        if mbid == VARIOUS_ARTISTS_ID
            || mbid == UNKNOWN_ARTIST_ID
            || self
                .local()
                .is_local_artist_id(&mbid)
                .await
                .map_err(CatalogError::database)?
        {
            return Err(CatalogError::NotFound);
        }
        Ok(mbid)
    }

    /// `GET /artists/{artist_mbid}`: the header, the discography in three
    /// sections, and the caller's follow state.
    /// A dead MusicBrainz falls back to the library's own rows.
    pub async fn artist(
        &self,
        view: &LibraryView,
        raw_mbid: &str,
    ) -> Result<ArtistInfo, CatalogError> {
        let mbid = self.checked_artist_mbid(raw_mbid).await?;
        let (result, context) =
            scoped(self.build_artist(&mbid, RequestPriority::UserInitiated)).await;
        let mut info = result?;
        self.warm_covers("artist", artist_targets(&info));
        info.service_status = mapping::service_status(&context);
        (info.in_library, info.appears_in_library, info.place) =
            self.artist_relationship(view, &info.musicbrainz_id).await;
        let sections = [&mut info.albums, &mut info.singles, &mut info.eps];
        self.flag_releases(view, sections).await;
        if let Some(follow) = self
            .follows()
            .status(view.user_id(), &info.musicbrainz_id)
            .await
        {
            info.followed = follow.followed;
            info.auto_download = follow.auto_download;
            info.auto_download_state = follow.auto_download_state;
        }
        Ok(info)
    }

    /// The artist page as MusicBrainz or the library has it, with no
    /// library marks: [`Self::artist`] adds the reader's.
    pub(super) async fn build_artist(
        &self,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<ArtistInfo, CatalogError> {
        let (detail, list) = tokio::join!(
            self.artist_detail(mbid, priority),
            self.release_groups(mbid, priority)
        );
        let answer = self
            .musicbrainz_or_library(detail, || async {
                self.local()
                    .artist(mbid)
                    .await
                    .map_err(CatalogError::database)
            })
            .await?;
        let detail = match answer {
            Answer::MusicBrainz(detail) => detail,
            Answer::Library(local) => {
                tracing::warn!(artist = %mbid, "musicbrainz unavailable; artist page from the library");
                let discography = self.local_discography(mbid).await?.unwrap_or_default();
                return Ok(ArtistInfo {
                    name: local.name,
                    musicbrainz_id: mbid.to_owned(),
                    disambiguation: None,
                    artist_type: None,
                    country: None,
                    life_span: None,
                    tags: Vec::new(),
                    aliases: Vec::new(),
                    external_links: Vec::new(),
                    images: self.cached_artist_images(mbid).await.unwrap_or_default(),
                    in_library: false,
                    appears_in_library: false,
                    place: LibraryPlace::NotHeld,
                    release_group_count: discography.albums.len() as u64,
                    albums: discography.albums,
                    singles: discography.singles,
                    eps: discography.eps,
                    followed: false,
                    auto_download: false,
                    auto_download_state: AutoDownloadState::None,
                    source: CatalogSource::Library,
                    service_status: None,
                });
            }
        };
        let images = self
            .cached_artist_images(&detail.mbid)
            .await
            .unwrap_or_default();
        // The discography decorates the header; a failed browse leaves the
        // sections empty with the outage noted, never fails the header.
        let (discography, release_group_count) = match list {
            Ok(list) => (self.discography(&list), list.total),
            Err(error) => {
                record_mb_down(&error);
                tracing::warn!(artist = %mbid, %error, "artist discography unavailable");
                (Discography::default(), 0)
            }
        };
        Ok(ArtistInfo {
            name: detail.name,
            musicbrainz_id: detail.mbid,
            disambiguation: detail.disambiguation,
            artist_type: detail.artist_type,
            country: detail.country,
            life_span: detail.life_span,
            tags: detail.tags,
            aliases: detail.aliases,
            external_links: detail.external_links,
            images,
            in_library: false,
            appears_in_library: false,
            place: LibraryPlace::NotHeld,
            albums: discography.albums,
            singles: discography.singles,
            eps: discography.eps,
            release_group_count,
            followed: false,
            auto_download: false,
            auto_download_state: AutoDownloadState::None,
            source: CatalogSource::Musicbrainz,
            service_status: None,
        })
    }

    /// The artist's library relationship: (leads an album, appears on an
    /// album led by someone else, where they stand for `view`). A failed
    /// read logs and reads as neither.
    async fn artist_relationship(
        &self,
        view: &LibraryView,
        mbid: &str,
    ) -> (bool, bool, LibraryPlace) {
        let place = self
            .artist_flags(view, &[mbid.to_owned()])
            .await
            .into_values()
            .next();
        let appears = self
            .local()
            .artist_appears(mbid)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "library appearance read failed; showing none");
                false
            });
        (place.is_some(), appears, place.unwrap_or_default())
    }

    /// TheAudioDB images already in the cache; never dials out, so the
    /// header stays fast.
    pub(super) async fn cached_artist_images(&self, mbid: &str) -> Option<ArtistImages> {
        self.cached_audiodb_answer(&self.audiodb_artist_key(mbid))
            .await
            .flatten()
    }

    /// TheAudioDB's held answer under `key`, fresh or stale: `Some(None)`
    /// for a remembered miss, `None` when nothing is held.
    async fn cached_audiodb_answer(&self, key: &CacheKey) -> Option<Option<ArtistImages>> {
        self.upstream().cache().peek(key).await
    }

    /// TheAudioDB images for a page, from the cache only: the free key
    /// allows one call every two seconds, too slow for a page to wait on.
    /// With nothing cached, a background fill for `queue_for` (the artist
    /// as the page asked for it) is queued and the answer reads as none.
    /// Off reads as none and queues nothing.
    pub(super) async fn page_artist_images(
        &self,
        mbid: &str,
        queue_for: &str,
    ) -> Option<ArtistImages> {
        let advanced = self.upstream().settings().advanced();
        self.upstream().audiodb(&advanced)?;
        let cached = self
            .cached_audiodb_answer(&self.audiodb_artist_key(mbid))
            .await;
        if cached.is_none() {
            let mut targets = WarmTargets::default();
            targets.audiodb_artist(Some(queue_for));
            self.warm_covers("audiodb", targets);
        }
        cached.flatten()
    }

    /// Whether TheAudioDB's answer for the artist is held, fresh or stale.
    pub(super) async fn artist_images_known(&self, mbid: &str) -> bool {
        self.held::<ArtistImages>(&self.audiodb_artist_key(mbid))
            .await
    }

    /// Whether background MusicBrainz reads still have room under today's
    /// ceiling. Unreadable MusicBrainz settings fail closed; mirrors and
    /// BrainzMash always have room; only official MusicBrainz is metered.
    pub(super) async fn has_background_mb_budget(&self) -> bool {
        let Some(settings) = self.upstream().settings().musicbrainz() else {
            return false;
        };
        if settings.source_mode != MbSourceMode::Official {
            return true;
        }
        match crate::discover::facts::plan::room(self.facts()).await {
            Ok(room) => room > 0,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "the day's reads unreadable; skipping background MusicBrainz read"
                );
                false
            }
        }
    }

    /// TheAudioDB images as a settled answer: `Some(None)` when AudioDB has
    /// none (or is off), `None` when it could not answer, so nothing was
    /// cached and the caller may ask again soon. AudioDB is asked at
    /// `priority`.
    pub(super) async fn artist_images_lookup(
        &self,
        mbid: &str,
        name: &str,
        priority: RequestPriority,
    ) -> Option<Option<ArtistImages>> {
        let advanced = self.upstream().settings().advanced();
        let Some(client) = self.upstream().audiodb(&advanced) else {
            return Some(None);
        };
        let fallback = advanced.audiodb_name_search_fallback;
        let catalog = self.clone();
        let (mbid, name) = (mbid.to_owned(), name.to_owned());
        let answer = self
            .upstream()
            .cache()
            .get_or_fetch(
                &self.audiodb_artist_key(&mbid),
                Policy::AUDIODB,
                priority,
                move |priority| async move {
                    let mut found = client.artist_by_mbid(&mbid, priority).await?;
                    if found.is_none() && fallback {
                        let resolved_name = if !name.is_empty() {
                            Some(name)
                        } else if priority.is_user_facing()
                            || catalog.has_background_mb_budget().await
                        {
                            match catalog.artist_detail(&mbid, priority).await {
                                Ok(Some(detail)) if !detail.name.is_empty() => Some(detail.name),
                                Ok(_) => None,
                                Err(_) => {
                                    return Err(ProviderError::Unavailable {
                                        provider: droppedneedle_providers::audiodb::SOURCE,
                                        retry_after: None,
                                    });
                                }
                            }
                        } else {
                            return Err(ProviderError::Unavailable {
                                provider: droppedneedle_providers::audiodb::SOURCE,
                                retry_after: None,
                            });
                        };
                        if let Some(resolved_name) = resolved_name {
                            found = client.search_artist(&resolved_name, priority).await?;
                        }
                    }
                    Ok::<_, ProviderError>(match found {
                        Some(artist) => Fetched::Found(ArtistImages {
                            thumb_url: artist.thumb,
                            fanart_url: artist.fanart,
                            fanart_url_2: artist.fanart_2,
                            fanart_url_3: artist.fanart_3,
                            fanart_url_4: artist.fanart_4,
                            wide_thumb_url: artist.wide_thumb,
                            banner_url: artist.banner,
                            logo_url: artist.logo,
                            clearart_url: artist.clearart,
                            cutout_url: artist.cutout,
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

    /// `GET /artists/{artist_mbid}/extended`: biography and portrait from
    /// Wikipedia/Wikidata, plus TheAudioDB images from the cache only (a
    /// miss queues a background fill). Every failure reads as absent
    /// fields (v2 answered empty rather than erroring).
    pub async fn artist_extended(
        &self,
        raw_mbid: &str,
    ) -> Result<ArtistExtendedInfo, CatalogError> {
        let mbid = self.checked_artist_mbid(raw_mbid).await?;
        let detail = match self
            .artist_detail(&mbid, RequestPriority::UserInitiated)
            .await
        {
            Ok(Some(detail)) => detail,
            Ok(None) => return Ok(ArtistExtendedInfo::default()),
            Err(error) => {
                tracing::warn!(artist = %mbid, %error, "extended artist info unavailable");
                return Ok(ArtistExtendedInfo::default());
            }
        };
        let (biography, images, plugins) = tokio::join!(
            self.biography(&detail, RequestPriority::UserInitiated),
            self.page_artist_images(&detail.mbid, &mbid),
            self.artist_plugin_details(&detail.name, &detail.mbid)
        );
        // Plugin details sit below Wikipedia and Wikidata: they only fill
        // what those left empty.
        let filled = |first: Option<String>, plugin: Option<String>| {
            first
                .filter(|text| !text.trim().is_empty())
                .or(plugin.filter(|text| !text.trim().is_empty()))
        };
        Ok(ArtistExtendedInfo {
            description: filled(biography.description, plugins.biography),
            image: filled(biography.image, plugins.image_url),
            images: images.unwrap_or_default(),
        })
    }

    /// Plugin details for the artist; a failure reads as none.
    async fn artist_plugin_details(&self, name: &str, mbid: &str) -> PluginDetails {
        let (name, owned_mbid) = (name.to_owned(), mbid.to_owned());
        self.plugin_details("artist", mbid, move |catalog| async move {
            catalog.details.artist(&name, &owned_mbid).await
        })
        .await
        .unwrap_or_default()
    }

    /// The artist's Wikipedia intro and Wikidata portrait at `priority`. A
    /// page joins only a flight a page started, so it never waits on a
    /// background fetch. A failed fetch is not kept; the wiki call that
    /// met it noted it for the request.
    pub(super) async fn biography(
        &self,
        detail: &ArtistDetail,
        priority: RequestPriority,
    ) -> Biography {
        if detail.wiki_url.is_none() && detail.wikidata_id.is_none() {
            return Biography::default();
        }
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        let key = CacheKey::new(
            Source::Wikidata,
            &[&namespace, "bio", &detail.mbid.to_ascii_lowercase()],
        );
        let catalog = self.clone();
        let detail = detail.clone();
        let fetched = self
            .cached(&key, BIOGRAPHY, priority, move |priority| async move {
                let wiki = catalog.upstream().wikidata();
                // When wiki_url points at the same Wikidata entity as wikidata_id,
                // read sitelink, P18 and P2850 in one narrowed wbgetentities call.
                let shared_qid = detail
                    .wiki_url
                    .as_deref()
                    .and_then(droppedneedle_providers::wikidata::extract_wikidata_id)
                    .filter(|qid| detail.wikidata_id.as_deref() == Some(qid.as_str()));
                let (description, image, image_failed_override) = if let Some(qid) = shared_qid {
                    match wiki
                        .entity_sitelink_and_image(&qid, BIO_LANGUAGE, priority)
                        .await
                    {
                        Ok(Some((title, ids))) => {
                            let description = match title {
                                Some(title) => {
                                    wiki.wikipedia_extract(&title, BIO_LANGUAGE, priority).await
                                }
                                None => Ok(None),
                            };
                            catalog.upstream().cache().keep(
                                &Self::artist_picture_ids_key(&qid),
                                BIOGRAPHY,
                                &Fetched::Found(ids.clone()),
                            );
                            let image = match ids.commons_file {
                                Some(filename) => wiki.commons_image(&filename, priority).await,
                                None => Ok(None),
                            };
                            (description, image, false)
                        }
                        Ok(None) => {
                            catalog.upstream().cache().keep::<ArtistPictureIds>(
                                &Self::artist_picture_ids_key(&qid),
                                BIOGRAPHY,
                                &Fetched::Missing,
                            );
                            (Ok(None), Ok(None), false)
                        }
                        Err(error) => (Err(error), Ok(None), true),
                    }
                } else {
                    let description = match &detail.wiki_url {
                        Some(url) => wiki.get_bio_extract(url, BIO_LANGUAGE, priority).await,
                        None => Ok(None),
                    };
                    let image = match &detail.wikidata_id {
                        Some(id) => wiki.get_artist_image(id, priority).await,
                        None => Ok(None),
                    };
                    (description, image, false)
                };
                let failed = description.is_err() || image.is_err() || image_failed_override;
                if let Some(error) = description.as_ref().err().or(image.as_ref().err()) {
                    tracing::debug!(artist = %detail.mbid, %error, "artist biography incomplete");
                }
                let image_failed = image.is_err() || image_failed_override;
                let portrait = image.ok().flatten().map(ArtistImageCandidate::commons);
                let biography = Biography {
                    description: description.ok().flatten().filter(|text| !text.is_empty()),
                    image_failed,
                    image_credit: portrait.as_ref().and_then(|found| found.credit.clone()),
                    image: portrait.map(|found| found.url),
                };
                Ok(if failed {
                    Fetched::Partial(biography)
                } else {
                    Fetched::Found(biography)
                })
            })
            .await;
        fetched.ok().flatten().unwrap_or_default()
    }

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
    pub(super) async fn count_page(&self, priority: RequestPriority) {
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
    pub(super) fn discography(&self, list: &ReleaseGroupList) -> Discography {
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
    async fn local_discography(&self, mbid: &str) -> Result<Option<Discography>, CatalogError> {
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
