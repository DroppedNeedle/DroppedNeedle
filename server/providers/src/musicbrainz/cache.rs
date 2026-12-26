//! Canonical cross-crate MusicBrainz cache helpers.
//!
//! Catalog pages, acquisition lookups, library identification, and follow
//! polling all read overlapping MusicBrainz entities (`release`, `rg`,
//! `artist`, `artist_rgs`). Sharing one canonical key, one canonical include
//! superset, and fixed `(T, ProviderError)` types inside
//! [`ProviderCacheStore::get_or_fetch`] guarantees both cross-crate cache hits
//! and cross-crate singleflight coalescing (where `downcast_ref` requires
//! identical `(T, E)` types).

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::client::{Lookup, MusicBrainzView};
use super::models::{ArtistCreditName, MbArtist, MbRelease, MbReleaseGroup, ReleaseGroupRef};
use super::redirects::RedirectHop;
use super::{Criticality, MAX_PAGE_LIMIT, normalize_mb_id};
use crate::cache::{CacheKey, Fetched, Policy, ProviderCacheStore, Source};
use crate::error::ProviderError;

/// Canonical 7-include superset for `musicbrainz:<ns>:release:<mbid>`.
/// Covers catalog (`ReleaseDetail` including release-level `url-rels`),
/// acquisition (`AlbumRelease`), library identification (`Release`), and
/// Spotify proof releases in one wire shape.
pub const CANONICAL_RELEASE_INCLUDES: [&str; 7] = [
    "artist-credits",
    "genres",
    "isrcs",
    "labels",
    "recordings",
    "release-groups",
    "url-rels",
];

/// Canonical 6-include superset for `musicbrainz:<ns>:rg:<mbid>`.
/// Covers catalog (`GroupDetail`), library genre enrichment (`genres` +
/// `tags`), acquisition (`first_release_date`), and identification merge
/// checks in one wire shape.
pub const CANONICAL_RELEASE_GROUP_INCLUDES: [&str; 6] = [
    "artist-credits",
    "genres",
    "media",
    "releases",
    "tags",
    "url-rels",
];

/// Canonical 3-include superset for `musicbrainz:<ns>:artist:<mbid>`.
/// Covers catalog (`ArtistDetail`) and library identification canonical
/// checks without pulling heavy `artist-rels` onto interactive artist pages.
pub const CANONICAL_ARTIST_INCLUDES: [&str; 3] = ["aliases", "tags", "url-rels"];

/// Cached canonical MusicBrainz entity lookup, preserving redirect hops so
/// identification can populate `old_ids` on merged releases.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CachedLookup<T> {
    /// Decoded wire entity (canonical id after any redirects).
    pub entity: T,
    /// Redirect hops followed while resolving the lookup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirects: Vec<RedirectHop>,
}

impl<T> From<Lookup<T>> for CachedLookup<T> {
    fn from(lookup: Lookup<T>) -> Self {
        Self {
            entity: lookup.entity,
            redirects: lookup.redirects,
        }
    }
}

/// Result of a canonical cached lookup, reporting whether the answer was
/// served without issuing a live MusicBrainz request from this caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedOutcome<T> {
    /// The cached or fetched value, or `None` for a definitive miss.
    pub value: Option<T>,
    /// `true` on a cache hit or when coalesced onto another caller's flight.
    pub from_cache: bool,
}

/// One release group entry in a cached artist discography (`artist_rgs`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CachedReleaseGroupItem {
    /// Release-group MBID.
    pub id: String,
    /// Title.
    pub title: Option<String>,
    /// Primary type.
    pub primary_type: Option<String>,
    /// Secondary types.
    pub secondary_types: Vec<String>,
    /// First release date.
    pub first_release_date: Option<String>,
    /// First credited artist name, for "more by" rows.
    pub artist_name: Option<String>,
    /// MusicBrainz ids of every credited artist, in credit order.
    #[serde(default)]
    pub credited_artist_mbids: Vec<String>,
}

impl CachedReleaseGroupItem {
    /// Project a MusicBrainz browse release-group item into its cached shape.
    #[must_use]
    pub fn from_wire(group: ReleaseGroupRef) -> Self {
        let artist_name = group.artist_credit.first().map(|entry| {
            let name = if entry.name.is_empty() {
                entry.artist.name.as_str()
            } else {
                entry.name.as_str()
            };
            if name.is_empty() {
                "Unknown Artist".to_owned()
            } else {
                name.to_owned()
            }
        });
        let credited_artist_mbids = group
            .artist_credit
            .iter()
            .map(|credit| credit.artist.id.to_ascii_lowercase())
            .collect();
        Self {
            id: group.id,
            title: group.title,
            primary_type: group.primary_type,
            secondary_types: group.secondary_types,
            first_release_date: group.first_release_date,
            artist_name,
            credited_artist_mbids,
        }
    }
}

/// Cached artist release-group browse shared by catalog discographies and
/// followed-artist release polling.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CachedArtistReleaseGroups {
    /// Release groups in MusicBrainz order, deduplicated by lowercase id.
    pub items: Vec<CachedReleaseGroupItem>,
    /// Whether every browse page was read.
    pub complete: bool,
    /// Total count reported by MusicBrainz before filtering.
    #[serde(default)]
    pub total: u64,
    /// Canonical artist name matching the queried artist MBID in
    /// `artist_credit` (used by follow polling on collaborations).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_name: Option<String>,
    /// True once an empty `/release-group` browse ran the `/release` fallback.
    #[serde(default)]
    pub release_fallback_checked: bool,
}

/// Canonical artist name matching `artist_mbid` within a credit list.
#[must_use]
pub fn credited_artist_name(credit: &[ArtistCreditName], artist_mbid: &str) -> Option<String> {
    credit
        .iter()
        .find(|entry| {
            entry.artist.id.eq_ignore_ascii_case(artist_mbid)
                && !entry.artist.name.trim().is_empty()
        })
        .map(|entry| entry.artist.name.trim().to_owned())
}

/// Canonical cache key for a release lookup.
#[must_use]
pub fn release_key(namespace: &str, mbid: &str) -> CacheKey {
    CacheKey::new(
        Source::MusicBrainz,
        &[namespace, "release", &normalize_mb_id(mbid)],
    )
}

/// Canonical cache key for a release-group lookup.
#[must_use]
pub fn release_group_key(namespace: &str, mbid: &str) -> CacheKey {
    CacheKey::new(
        Source::MusicBrainz,
        &[namespace, "rg", &normalize_mb_id(mbid)],
    )
}

/// Canonical cache key for an artist lookup.
#[must_use]
pub fn artist_key(namespace: &str, mbid: &str) -> CacheKey {
    CacheKey::new(
        Source::MusicBrainz,
        &[namespace, "artist", &normalize_mb_id(mbid)],
    )
}

/// Canonical cache key for an artist's release groups. Does not gate on UUID
/// syntax so non-UUID ids used in tests keep consistent keying.
#[must_use]
pub fn artist_release_groups_key(namespace: &str, artist_mbid: &str) -> CacheKey {
    CacheKey::new(
        Source::MusicBrainz,
        &[namespace, "artist_rgs", &normalize_mb_id(artist_mbid)],
    )
}

fn is_unsent(error: &ProviderError) -> bool {
    matches!(
        error,
        ProviderError::Invalid { .. } | ProviderError::NotConfigured { .. }
    )
}

/// Read or fetch a canonical release (`CANONICAL_RELEASE_INCLUDES`) under
/// `musicbrainz:<namespace>:release:<mbid>`.
///
/// Does not fail closed when `release_group` is absent: callers that require
/// a release group (`acquire`, `identify`) check it on the returned entity.
///
/// # Errors
///
/// The typed [`ProviderError`] from MusicBrainz.
pub async fn cached_release(
    cache: &ProviderCacheStore,
    view: &MusicBrainzView,
    namespace: &str,
    mbid: &str,
) -> Result<CachedOutcome<CachedLookup<MbRelease>>, ProviderError> {
    let id = normalize_mb_id(mbid);
    let key = release_key(namespace, &id);
    let view = view.clone();
    let priority = view.priority();
    let fetched_live = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&fetched_live);
    let value = cache
        .get_or_fetch(
            &key,
            Policy::MUSICBRAINZ_ENTITY,
            priority,
            move |_| async move {
                let found = view
                    .lookup_release(
                        &id,
                        &CANONICAL_RELEASE_INCLUDES,
                        Criticality::IdentityCritical,
                    )
                    .await;
                if !found.as_ref().is_err_and(is_unsent) {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok(match found? {
                    None => Fetched::Missing,
                    Some(lookup) => Fetched::Found(CachedLookup::from(lookup)),
                })
            },
        )
        .await?;
    Ok(CachedOutcome {
        value,
        from_cache: !fetched_live.load(Ordering::Relaxed),
    })
}

/// Read or fetch a canonical release group (`CANONICAL_RELEASE_GROUP_INCLUDES`)
/// under `musicbrainz:<namespace>:rg:<mbid>`.
///
/// # Errors
///
/// The typed [`ProviderError`] from MusicBrainz.
pub async fn cached_release_group(
    cache: &ProviderCacheStore,
    view: &MusicBrainzView,
    namespace: &str,
    mbid: &str,
) -> Result<CachedOutcome<CachedLookup<MbReleaseGroup>>, ProviderError> {
    let id = normalize_mb_id(mbid);
    let key = release_group_key(namespace, &id);
    let view = view.clone();
    let priority = view.priority();
    let fetched_live = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&fetched_live);
    let value = cache
        .get_or_fetch(
            &key,
            Policy::MUSICBRAINZ_ENTITY,
            priority,
            move |_| async move {
                let found = view
                    .lookup_release_group(
                        &id,
                        &CANONICAL_RELEASE_GROUP_INCLUDES,
                        Criticality::IdentityCritical,
                    )
                    .await;
                if !found.as_ref().is_err_and(is_unsent) {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok(match found? {
                    None => Fetched::Missing,
                    Some(lookup) => Fetched::Found(CachedLookup::from(lookup)),
                })
            },
        )
        .await?;
    Ok(CachedOutcome {
        value,
        from_cache: !fetched_live.load(Ordering::Relaxed),
    })
}

/// Read or fetch a canonical artist (`CANONICAL_ARTIST_INCLUDES`) under
/// `musicbrainz:<namespace>:artist:<mbid>`.
///
/// # Errors
///
/// The typed [`ProviderError`] from MusicBrainz.
pub async fn cached_artist(
    cache: &ProviderCacheStore,
    view: &MusicBrainzView,
    namespace: &str,
    mbid: &str,
) -> Result<CachedOutcome<CachedLookup<MbArtist>>, ProviderError> {
    let id = normalize_mb_id(mbid);
    let key = artist_key(namespace, &id);
    let view = view.clone();
    let priority = view.priority();
    let fetched_live = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&fetched_live);
    let value = cache
        .get_or_fetch(
            &key,
            Policy::MUSICBRAINZ_ENTITY,
            priority,
            move |_| async move {
                let found = view
                    .lookup_artist(
                        &id,
                        &CANONICAL_ARTIST_INCLUDES,
                        Criticality::IdentityCritical,
                    )
                    .await;
                if !found.as_ref().is_err_and(is_unsent) {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok(match found? {
                    None => Fetched::Missing,
                    Some(lookup) => Fetched::Found(CachedLookup::from(lookup)),
                })
            },
        )
        .await?;
    Ok(CachedOutcome {
        value,
        from_cache: !fetched_live.load(Ordering::Relaxed),
    })
}

/// Read an artist's canonical release groups if held within `max_age` (0
/// MusicBrainz calls, `from_cache == true`), else fetch up to `max_pages`
/// browse pages and store under `Policy::DISCOGRAPHY` so catalog pages and
/// follow polling share one cache row and singleflight.
///
/// # Errors
///
/// The typed [`ProviderError`] from MusicBrainz.
pub async fn cached_artist_release_groups_within(
    cache: &ProviderCacheStore,
    view: &MusicBrainzView,
    namespace: &str,
    artist_mbid: &str,
    max_age: Duration,
    max_pages: u32,
) -> Result<CachedOutcome<CachedArtistReleaseGroups>, ProviderError> {
    let key = artist_release_groups_key(namespace, artist_mbid);
    if let Some(cached) = cache
        .peek_within::<CachedArtistReleaseGroups>(&key, max_age)
        .await
    {
        return Ok(CachedOutcome {
            value: cached,
            from_cache: true,
        });
    }
    let view = view.clone();
    let priority = view.priority();
    let mbid = artist_mbid.trim().to_owned();
    let followed = normalize_mb_id(artist_mbid);
    let fetched_live = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&fetched_live);
    let value = cache
        .get_or_fetch(&key, Policy::DISCOGRAPHY, priority, move |_| async move {
            let mut items = Vec::new();
            let mut seen = HashSet::new();
            let mut artist_name = None;
            let mut total = 0_u64;
            let mut complete = false;
            for page in 0..max_pages.max(1) {
                let offset = page * MAX_PAGE_LIMIT;
                let found = view
                    .browse_artist_release_groups(
                        &mbid,
                        MAX_PAGE_LIMIT,
                        offset,
                        Criticality::IdentityCritical,
                    )
                    .await;
                if !found.as_ref().is_err_and(is_unsent) {
                    flag.store(true, Ordering::Relaxed);
                }
                let found = found?;
                total = found.count;
                let read = found.items.len();
                for group in found.items {
                    if artist_name.is_none() {
                        artist_name = credited_artist_name(&group.artist_credit, &followed);
                    }
                    if seen.insert(group.id.to_ascii_lowercase()) {
                        items.push(CachedReleaseGroupItem::from_wire(group));
                    }
                }
                if read == 0 || u64::from(offset) + read as u64 >= found.count {
                    complete = true;
                    break;
                }
            }
            Ok(Fetched::Found(CachedArtistReleaseGroups {
                items,
                complete,
                total,
                artist_name,
                release_fallback_checked: false,
            }))
        })
        .await?;
    Ok(CachedOutcome {
        value,
        from_cache: !fetched_live.load(Ordering::Relaxed),
    })
}
