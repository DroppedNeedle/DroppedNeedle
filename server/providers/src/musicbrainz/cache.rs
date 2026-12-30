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
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::client::{Lookup, MusicBrainzView};
use super::models::{ArtistCreditName, MbArtist, MbRelease, MbReleaseGroup, ReleaseGroupRef};
use super::redirects::RedirectHop;
use super::{Criticality, MAX_PAGE_LIMIT, SOURCE, normalize_mb_id};
use crate::RequestPriority;
use crate::cache::{CacheKey, Fetched, Policy, ProviderCacheStore, Source};
use crate::degradation::{self, DegradationContext, IntegrationStatus};
use crate::error::{PayloadKind, ProviderError};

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

/// Deterministic MusicBrainz refusal cached alongside positive lookups so
/// repeated requests for bad or unparseable MBIDs replay the matching
/// [`ProviderError`] without re-dialing MusicBrainz.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "refusal", rename_all = "snake_case")]
enum CachedRefusal {
    BadRequest400,
    Redirect { status: u16 },
    Contract { message: String },
    TooLarge { message: String },
}

impl CachedRefusal {
    fn from_error(error: &ProviderError, cache_too_large: bool) -> Option<Self> {
        match error {
            ProviderError::BadRequest { status: 400, .. } => Some(Self::BadRequest400),
            ProviderError::Redirect { status, .. } => Some(Self::Redirect { status: *status }),
            ProviderError::Payload {
                kind: PayloadKind::Contract,
                message,
                ..
            } => Some(Self::Contract {
                message: message.clone(),
            }),
            ProviderError::Payload {
                kind: PayloadKind::TooLarge,
                message,
                ..
            } if cache_too_large => Some(Self::TooLarge {
                message: message.clone(),
            }),
            _ => None,
        }
    }

    fn into_provider_error(self) -> ProviderError {
        match self {
            Self::BadRequest400 => ProviderError::BadRequest {
                provider: SOURCE,
                status: 400,
            },
            Self::Redirect { status } => ProviderError::Redirect {
                provider: SOURCE,
                status,
            },
            Self::Contract { message } => ProviderError::Payload {
                provider: SOURCE,
                kind: PayloadKind::Contract,
                message,
            },
            Self::TooLarge { message } => ProviderError::Payload {
                provider: SOURCE,
                kind: PayloadKind::TooLarge,
                message,
            },
        }
    }
}

/// Backwards-compatible wire envelope stored under canonical release and
/// artist keys: positive rows keep the exact [`CachedLookup`] JSON shape so
/// direct `peek::<CachedLookup<T>>` readers keep working unchanged.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum CachedWire<T> {
    Found(CachedLookup<T>),
    Refused(CachedRefusal),
}

fn relay_context(context: &DegradationContext) {
    let deterministic = context.deterministic_sources();
    for (source, status) in context.summary() {
        degradation::record_current(source, status, deterministic.contains(source));
    }
}

async fn cached_entity<T, F, Fut>(
    cache: &ProviderCacheStore,
    key: &CacheKey,
    priority: RequestPriority,
    cache_too_large: bool,
    lookup: F,
) -> Result<CachedOutcome<CachedLookup<T>>, ProviderError>
where
    T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
    F: FnOnce() -> Fut + Clone + Send + 'static,
    Fut: Future<Output = Result<Option<Lookup<T>>, ProviderError>> + Send + 'static,
{
    let fetched_live = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&fetched_live);
    let value = cache
        .get_or_fetch(
            key,
            Policy::MUSICBRAINZ_ENTITY,
            priority,
            move |_| async move {
                let (found, context) = degradation::scoped(lookup()).await;
                if !found.as_ref().is_err_and(is_unsent) {
                    flag.store(true, Ordering::Relaxed);
                }
                match found {
                    Ok(None) => {
                        relay_context(&context);
                        Ok(Fetched::Missing)
                    }
                    Ok(Some(lookup)) => {
                        relay_context(&context);
                        Ok(Fetched::Found(CachedWire::Found(CachedLookup::from(
                            lookup,
                        ))))
                    }
                    Err(error) => match CachedRefusal::from_error(&error, cache_too_large) {
                        Some(refusal) => Ok(Fetched::Found(CachedWire::Refused(refusal))),
                        None => {
                            relay_context(&context);
                            Err(error)
                        }
                    },
                }
            },
        )
        .await?;
    match value {
        Some(CachedWire::Refused(refusal)) => {
            if matches!(refusal, CachedRefusal::TooLarge { .. }) {
                degradation::record_current(SOURCE, IntegrationStatus::Error, true);
            }
            Err(refusal.into_provider_error())
        }
        Some(CachedWire::Found(lookup)) => Ok(CachedOutcome {
            value: Some(lookup),
            from_cache: !fetched_live.load(Ordering::Relaxed),
        }),
        None => Ok(CachedOutcome {
            value: None,
            from_cache: !fetched_live.load(Ordering::Relaxed),
        }),
    }
}

/// Read or fetch a canonical release (`CANONICAL_RELEASE_INCLUDES`) under
/// `musicbrainz:<namespace>:release:<mbid>`.
///
/// Does not fail closed when `release_group` is absent: callers that require
/// a release group (`acquire`, `identify`) check it on the returned entity.
/// Deterministic refusals (`BadRequest(400)`, `Redirect`, `Payload(Contract |
/// TooLarge)`) are cached under the same key and replayed as matching
/// [`ProviderError`] variants without re-dialing MusicBrainz.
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
    cached_entity(cache, &key, priority, true, move || async move {
        view.lookup_release(
            &id,
            &CANONICAL_RELEASE_INCLUDES,
            Criticality::IdentityCritical,
        )
        .await
    })
    .await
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
/// Deterministic refusals (`BadRequest(400)`, `Redirect`, `Payload(Contract)`)
/// are cached under the same key and replayed as matching [`ProviderError`]
/// variants without re-dialing MusicBrainz; oversized answers (`TooLarge`)
/// stay uncached.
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
    cached_entity(cache, &key, priority, false, move || async move {
        view.lookup_artist(
            &id,
            &CANONICAL_ARTIST_INCLUDES,
            Criticality::IdentityCritical,
        )
        .await
    })
    .await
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::Providers;
    use crate::musicbrainz::{MAX_BODY_BYTES, MbSource};
    use crate::test_support::ScriptedWire;

    const MB: &str = "http://127.0.0.1:9/musicbrainz/ws/2";
    const NS: &str = "test:g1";
    const JSON: &[(&str, &str)] = &[("content-type", "application/json")];

    fn setup(wire: Arc<ScriptedWire>) -> (ProviderCacheStore, MusicBrainzView) {
        let providers = Providers::unpaced(wire);
        let view = providers.musicbrainz.fixed(
            MbSource::Official {
                base_url: MB.to_owned(),
            },
            RequestPriority::BackgroundSync,
        );
        (providers.cache, view)
    }

    async fn settle(cache: &ProviderCacheStore) {
        cache.forget(&[]).await;
    }

    #[tokio::test]
    async fn deterministic_refusals_are_cached_and_transient_or_auth_errors_are_not() {
        let wire = Arc::new(ScriptedWire::new());
        let (cache, view) = setup(wire.clone());

        // 1. Positive release lookup still decodes via direct peek::<CachedLookup<MbRelease>>.
        const REL_OK: &str = "11111111-1111-4111-8111-111111111111";
        wire.answer(
            &format!("{MB}/release/{REL_OK}"),
            200,
            JSON,
            format!(r#"{{"id":"{REL_OK}","title":"OK Computer"}}"#),
        );
        let ok = cached_release(&cache, &view, NS, REL_OK).await.unwrap();
        assert!(!ok.from_cache);
        assert_eq!(
            ok.value.as_ref().unwrap().entity.title.as_deref(),
            Some("OK Computer")
        );
        settle(&cache).await;
        let peeked = cache
            .peek::<CachedLookup<MbRelease>>(&release_key(NS, REL_OK))
            .await;
        assert_eq!(
            peeked.flatten().and_then(|lookup| lookup.entity.title),
            Some("OK Computer".to_owned()),
            "Found rows stay wire-compatible with CachedLookup<T>"
        );

        // 2. Deterministic release refusals: 400, unfollowed redirect, Contract, TooLarge.
        const REL_400: &str = "22222222-2222-4222-8222-222222222222";
        const REL_REDIRECT: &str = "33333333-3333-4333-8333-333333333333";
        const REL_CONTRACT: &str = "44444444-4444-4444-8444-444444444444";
        const REL_TOO_LARGE: &str = "55555555-5555-4555-8555-555555555555";
        wire.answer(
            &format!("{MB}/release/{REL_400}"),
            400,
            JSON,
            r#"{"error":"Invalid mbid."}"#,
        );
        wire.answer(
            &format!("{MB}/release/{REL_REDIRECT}"),
            302,
            &[("location", "https://evil.example/elsewhere")],
            "",
        );
        wire.answer(
            &format!("{MB}/release/{REL_CONTRACT}"),
            200,
            JSON,
            format!(r#"{{"id":"{REL_CONTRACT}","media":"not-a-list"}}"#),
        );
        wire.answer(
            &format!("{MB}/release/{REL_TOO_LARGE}"),
            200,
            JSON,
            "x".repeat(MAX_BODY_BYTES + 1),
        );

        let e400 = cached_release(&cache, &view, NS, REL_400)
            .await
            .unwrap_err();
        assert!(matches!(
            e400,
            ProviderError::BadRequest { status: 400, .. }
        ));
        let eredir = cached_release(&cache, &view, NS, REL_REDIRECT)
            .await
            .unwrap_err();
        assert!(matches!(
            eredir,
            ProviderError::Redirect { status: 302, .. }
        ));
        let econtract = cached_release(&cache, &view, NS, REL_CONTRACT)
            .await
            .unwrap_err();
        assert!(matches!(
            econtract,
            ProviderError::Payload {
                kind: PayloadKind::Contract,
                ..
            }
        ));
        let elarge = cached_release(&cache, &view, NS, REL_TOO_LARGE)
            .await
            .unwrap_err();
        assert!(matches!(
            elarge,
            ProviderError::Payload {
                kind: PayloadKind::TooLarge,
                ..
            }
        ));

        settle(&cache).await;
        let sent_after_release_refusals = wire.sent().len();
        assert_eq!(
            cached_release(&cache, &view, NS, REL_400)
                .await
                .unwrap_err(),
            e400
        );
        assert_eq!(
            cached_release(&cache, &view, NS, REL_REDIRECT)
                .await
                .unwrap_err(),
            eredir
        );
        assert_eq!(
            cached_release(&cache, &view, NS, REL_CONTRACT)
                .await
                .unwrap_err(),
            econtract
        );
        assert_eq!(
            cached_release(&cache, &view, NS, REL_TOO_LARGE)
                .await
                .unwrap_err(),
            elarge
        );
        assert_eq!(
            wire.sent().len(),
            sent_after_release_refusals,
            "release refusals must replay from cache without dialing MusicBrainz"
        );

        // 3. Deterministic artist refusals: 400, Redirect, Contract are cached; TooLarge stays uncached.
        const ART_400: &str = "66666666-6666-4666-8666-666666666666";
        const ART_REDIRECT: &str = "77777777-7777-4777-8777-777777777777";
        const ART_CONTRACT: &str = "88888888-8888-4888-8888-888888888888";
        const ART_TOO_LARGE: &str = "99999999-9999-4999-8999-999999999999";
        wire.answer(
            &format!("{MB}/artist/{ART_400}"),
            400,
            JSON,
            r#"{"error":"Invalid mbid."}"#,
        );
        wire.answer(
            &format!("{MB}/artist/{ART_REDIRECT}"),
            301,
            &[("location", "https://evil.example/elsewhere")],
            "",
        );
        wire.answer(
            &format!("{MB}/artist/{ART_CONTRACT}"),
            200,
            JSON,
            r#"{"id":123,"name":"Wrong"}"#,
        );
        wire.answer(
            &format!("{MB}/artist/{ART_TOO_LARGE}"),
            200,
            JSON,
            "x".repeat(MAX_BODY_BYTES + 1),
        );
        wire.answer(
            &format!("{MB}/artist/{ART_TOO_LARGE}"),
            200,
            JSON,
            format!(r#"{{"id":"{ART_TOO_LARGE}","name":"Radiohead"}}"#),
        );

        let a400 = cached_artist(&cache, &view, NS, ART_400).await.unwrap_err();
        assert!(matches!(
            a400,
            ProviderError::BadRequest { status: 400, .. }
        ));
        let aredir = cached_artist(&cache, &view, NS, ART_REDIRECT)
            .await
            .unwrap_err();
        assert!(matches!(
            aredir,
            ProviderError::Redirect { status: 301, .. }
        ));
        let acontract = cached_artist(&cache, &view, NS, ART_CONTRACT)
            .await
            .unwrap_err();
        assert!(matches!(
            acontract,
            ProviderError::Payload {
                kind: PayloadKind::Contract,
                ..
            }
        ));
        let alarge = cached_artist(&cache, &view, NS, ART_TOO_LARGE)
            .await
            .unwrap_err();
        assert!(matches!(
            alarge,
            ProviderError::Payload {
                kind: PayloadKind::TooLarge,
                ..
            }
        ));

        settle(&cache).await;
        let sent_after_artist_refusals = wire.sent().len();
        assert_eq!(
            cached_artist(&cache, &view, NS, ART_400).await.unwrap_err(),
            a400
        );
        assert_eq!(
            cached_artist(&cache, &view, NS, ART_REDIRECT)
                .await
                .unwrap_err(),
            aredir
        );
        assert_eq!(
            cached_artist(&cache, &view, NS, ART_CONTRACT)
                .await
                .unwrap_err(),
            acontract
        );
        assert_eq!(
            wire.sent().len(),
            sent_after_artist_refusals,
            "artist 400/Redirect/Contract refusals must replay from cache"
        );
        let recovered = cached_artist(&cache, &view, NS, ART_TOO_LARGE)
            .await
            .unwrap();
        assert_eq!(
            recovered.value.as_ref().unwrap().entity.name.as_deref(),
            Some("Radiohead")
        );

        // 4. Decode, Forbidden, Unauthorized, and 503 are never cached.
        for (id, status, body) in [
            ("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", 200, "not json"),
            (
                "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
                403,
                r#"{"error":"forbidden"}"#,
            ),
            (
                "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
                401,
                r#"{"error":"unauthorized"}"#,
            ),
            (
                "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
                503,
                r#"{"error":"busy"}"#,
            ),
        ] {
            let err_wire = Arc::new(ScriptedWire::new());
            // Queue enough error replies to outlast executor retries on 503.
            for _ in 0..4 {
                err_wire.answer(&format!("{MB}/release/{id}"), status, &[], body);
                err_wire.answer(&format!("{MB}/artist/{id}"), status, &[], body);
            }
            let err_providers = Providers::unpaced(err_wire);
            let err_view = err_providers.musicbrainz.fixed(
                MbSource::Mirror {
                    base_url: MB.to_owned(),
                    rate_per_sec: 0.0,
                },
                RequestPriority::BackgroundSync,
            );
            assert!(
                cached_release(&cache, &err_view, NS, id).await.is_err(),
                "release must error on status {status}"
            );
            assert!(
                cached_artist(&cache, &err_view, NS, id).await.is_err(),
                "artist must error on status {status}"
            );
            settle(&cache).await;

            let ok_wire = Arc::new(ScriptedWire::new());
            ok_wire.answer(
                &format!("{MB}/release/{id}"),
                200,
                JSON,
                format!(r#"{{"id":"{id}","title":"Recovered"}}"#),
            );
            ok_wire.answer(
                &format!("{MB}/artist/{id}"),
                200,
                JSON,
                format!(r#"{{"id":"{id}","name":"Recovered"}}"#),
            );
            let ok_providers = Providers::unpaced(ok_wire);
            let ok_view = ok_providers.musicbrainz.fixed(
                MbSource::Mirror {
                    base_url: MB.to_owned(),
                    rate_per_sec: 0.0,
                },
                RequestPriority::BackgroundSync,
            );
            let rel = cached_release(&cache, &ok_view, NS, id).await.unwrap();
            assert_eq!(
                rel.value.as_ref().unwrap().entity.title.as_deref(),
                Some("Recovered")
            );
            let art = cached_artist(&cache, &ok_view, NS, id).await.unwrap();
            assert_eq!(
                art.value.as_ref().unwrap().entity.name.as_deref(),
                Some("Recovered")
            );
        }
    }
}
