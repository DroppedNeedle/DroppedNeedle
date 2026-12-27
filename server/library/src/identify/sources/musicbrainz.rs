//! MusicBrainz release source adapters: live views and provider-cached lookups.

use futures_util::future::BoxFuture;

use super::wire::{edition_from_hit, recording_release_hits, release_from_wire, release_hits};
use super::{
    AlbumQuery, ArtistAnswer, Edition, EditionPage, EditionQuery, GROUP_PAGE, GroupEditionHints,
    ReleaseAnswer, ReleaseHit, ReleaseSource, SourceError, Unanswered, build_filtered_group_query,
    build_forgiving_release_query, build_identifier_query, list_pages,
};
use crate::matching::Release;
use crate::matching::model::VARIOUS_ARTISTS_MBID;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::musicbrainz::{
    Criticality, LiveSource, MusicBrainzClient, MusicBrainzView, build_recording_query,
    build_release_match_query, build_release_words_query, is_valid_mbid,
};
use droppedneedle_providers::{
    CacheKey, Fetched, PayloadKind, Policy, ProviderCacheStore, ProviderError,
    Source as CacheSource,
};

/// Search hits per query.
const SEARCH_LIMIT: u32 = 25;
/// Recordings per recording search; each lists the releases carrying it.
const RECORDING_LIMIT: u32 = 5;
/// Includes for a release fetched for matching and tagging.
const RELEASE_INCLUDES: [&str; 6] = [
    "artist-credits",
    "genres",
    "isrcs",
    "labels",
    "recordings",
    "release-groups",
];

impl ReleaseSource for MusicBrainzView {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let page = self
                .search_releases(title, artist, SEARCH_LIMIT, Criticality::IdentityCritical)
                .await
                .map_err(|error| SourceError(error.to_string()))?;
            Ok(release_hits(page.items))
        })
    }

    fn search_by_identifiers<'a>(
        &'a self,
        barcode: Option<&'a str>,
        catno: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let Some(lucene) = build_identifier_query(barcode, catno) else {
                return Ok(Vec::new());
            };
            let page = self
                .search_releases_query(&lucene, SEARCH_LIMIT, Criticality::IdentityCritical)
                .await
                .map_err(|error| SourceError(error.to_string()))?;
            Ok(release_hits(page.items))
        })
    }

    fn search_album<'a>(
        &'a self,
        query: AlbumQuery<'a>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let tracks = Some(query.track_count);
            let various = query.various.then_some(VARIOUS_ARTISTS_MBID);
            let lucene = if query.words {
                match build_release_words_query(query.title, query.artist, tracks, various) {
                    Some(lucene) => lucene,
                    None => return Ok(Vec::new()),
                }
            } else {
                build_release_match_query(query.title, query.artist, tracks, various)
            };
            let page = self
                .search_releases_query(&lucene, SEARCH_LIMIT, Criticality::IdentityCritical)
                .await
                .map_err(|error| SourceError(error.to_string()))?;
            Ok(release_hits(page.items))
        })
    }

    fn search_album_forgiving<'a>(
        &'a self,
        query: AlbumQuery<'a>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let Some(lucene) = build_forgiving_release_query(query) else {
                return Ok(Vec::new());
            };
            match self
                .search_releases_query(&lucene, SEARCH_LIMIT, Criticality::IdentityCritical)
                .await
            {
                Ok(page) => Ok(release_hits(page.items)),
                Err(ProviderError::BadRequest { status: 400, .. }) => Ok(Vec::new()),
                Err(error) => Err(SourceError(error.to_string())),
            }
        })
    }

    fn search_group_editions_filtered<'a>(
        &'a self,
        group: &'a str,
        hints: &'a GroupEditionHints,
    ) -> BoxFuture<'a, Result<Vec<Edition>, SourceError>> {
        Box::pin(async move {
            let Some(lucene) = build_filtered_group_query(group, hints) else {
                return Ok(Vec::new());
            };
            match self
                .search_releases_query(&lucene, GROUP_PAGE, Criticality::IdentityCritical)
                .await
            {
                Ok(page) => Ok(page
                    .items
                    .into_iter()
                    .filter_map(edition_from_hit)
                    .collect()),
                Err(ProviderError::BadRequest { status: 400, .. }) => Ok(Vec::new()),
                Err(error) => Err(SourceError(error.to_string())),
            }
        })
    }

    fn search_recording<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let query = build_recording_query(title, artist);
            let page = self
                .search_recordings_query(&query, RECORDING_LIMIT, Criticality::IdentityCritical)
                .await
                .map_err(|error| SourceError(error.to_string()))?;
            Ok(recording_release_hits(page.items))
        })
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        Box::pin(async move {
            fetch_release(self, mbid)
                .await
                .map_err(|failure| match failure {
                    ReleaseFailure::Provider(error) => SourceError(error.to_string()),
                    ReleaseFailure::Wire(error) => error,
                })
        })
    }

    /// A 400 refusal, a redirect that is not followed, a contract-breaking or
    /// oversized payload, and a document that does not convert are refused:
    /// the same id fails the same way next time. An undecodable body (such as
    /// a headerless HTML page or a truncated transfer) is unanswered so it is
    /// retried and never cached as refused.
    fn release_answer<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<ReleaseAnswer, Unanswered>> {
        Box::pin(async move {
            match fetch_release(self, mbid).await {
                Ok(Some(release)) => Ok(ReleaseAnswer::Found(Box::new(release))),
                Ok(None) => Ok(ReleaseAnswer::Missing),
                Err(ReleaseFailure::Wire(error)) => Ok(ReleaseAnswer::Refused(error.0)),
                Err(ReleaseFailure::Provider(
                    error @ (ProviderError::BadRequest { status: 400, .. }
                    | ProviderError::Redirect { .. }
                    | ProviderError::Payload {
                        kind: PayloadKind::Contract | PayloadKind::TooLarge,
                        ..
                    }),
                )) => Ok(ReleaseAnswer::Refused(error.to_string())),
                Err(ReleaseFailure::Provider(error)) => {
                    let retry_after_secs = match &error {
                        ProviderError::RateLimited { retry_after, .. }
                        | ProviderError::Unavailable { retry_after, .. } => {
                            retry_after.map(|wait| wait.as_secs_f64())
                        }
                        _ => None,
                    };
                    Err(Unanswered {
                        error: SourceError(error.to_string()),
                        retry_after_secs,
                    })
                }
            }
        })
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        Box::pin(async move {
            self.resolve_recording_mbid(mbid, Criticality::IdentityCritical)
                .await
                .map(|found| found.map(|id| id.to_ascii_lowercase()))
                .map_err(|error| SourceError(error.to_string()))
        })
    }

    fn named_group_editions<'a>(
        &'a self,
        group: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Edition>>, SourceError>> {
        Box::pin(async move {
            let listed = list_pages(group, |offset| async move {
                let page = self
                    .search_release_group_editions(
                        group,
                        GROUP_PAGE,
                        offset,
                        Criticality::IdentityCritical,
                    )
                    .await?;
                Ok::<_, ProviderError>(EditionPage {
                    total: page.count,
                    offset: page.offset,
                    items: page
                        .items
                        .into_iter()
                        .filter_map(edition_from_hit)
                        .collect(),
                })
            })
            .await;
            match listed {
                Ok((editions, _)) => Ok(Some(editions)),
                Err(error) if unanswered_group_error(&error) => Err(SourceError(error.to_string())),
                Err(error) => {
                    tracing::info!(
                        release_group = group,
                        %error,
                        "MusicBrainz refused to list a release group; the files' group is set aside"
                    );
                    Ok(None)
                }
            }
        })
    }

    /// Not probed for release groups: no merged release group id was at
    /// hand on 2026-10-22. The lookup follows redirects the same way as
    /// the artist one verified below, which this assumes.
    fn canonical_release_group<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        Box::pin(async move {
            let asked = mbid.trim().to_ascii_lowercase();
            match self
                .lookup_release_group(&asked, &[], Criticality::IdentityCritical)
                .await
            {
                Ok(found) => Ok(found
                    .map(|lookup| lookup.entity.id.trim().to_ascii_lowercase())
                    .filter(|id| is_valid_mbid(id))),
                Err(error) if unanswered_group_error(&error) => Err(SourceError(error.to_string())),
                Err(error) => {
                    tracing::info!(
                        release_group = asked,
                        %error,
                        "MusicBrainz refused a release group lookup; the files' group is set aside"
                    );
                    Ok(None)
                }
            }
        })
    }

    /// Verified 2026-10-17 against BrainzMash (`api.brainzmash.cc/ws/2`):
    /// a merged artist id answers 301 with an absolute same-origin
    /// `Location` ending `?fmt=json`, whose 200 names the kept id; an
    /// unknown id answers 404. The official service refused this host.
    fn canonical_artist<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<ArtistAnswer, Unanswered>> {
        Box::pin(async move {
            let asked = mbid.trim().to_ascii_lowercase();
            let unanswered = |error: ProviderError, retry_after_secs| Unanswered {
                error: SourceError(error.to_string()),
                retry_after_secs,
            };
            match self
                .lookup_artist(&asked, &[], Criticality::IdentityCritical)
                .await
            {
                Ok(Some(lookup)) => {
                    let id = lookup.entity.id.trim().to_ascii_lowercase();
                    Ok(if id == asked {
                        ArtistAnswer::Current {
                            disambiguation: lookup
                                .entity
                                .disambiguation
                                .map(|text| text.trim().to_owned())
                                .filter(|text| !text.is_empty()),
                        }
                    } else if is_valid_mbid(&id) {
                        ArtistAnswer::MergedInto(id)
                    } else {
                        ArtistAnswer::Refused(format!("the answer names {id:?}"))
                    })
                }
                Ok(None) => Ok(ArtistAnswer::Missing),
                // A 400 is MusicBrainz's "Invalid mbid." answer. A request
                // refused before sending, an undecodable body, or an answer
                // too large to read says nothing about the id, so the check
                // stays pending.
                Err(
                    error @ (ProviderError::BadRequest { status: 400, .. }
                    | ProviderError::Redirect { .. }
                    | ProviderError::Payload {
                        kind: PayloadKind::Contract,
                        ..
                    }),
                ) => Ok(ArtistAnswer::Refused(error.to_string())),
                Err(error) => {
                    let retry_after = match &error {
                        ProviderError::RateLimited { retry_after, .. }
                        | ProviderError::Unavailable { retry_after, .. } => {
                            retry_after.map(|wait| wait.as_secs_f64())
                        }
                        _ => None,
                    };
                    Err(unanswered(error, retry_after))
                }
            }
        })
    }

    fn search_editions<'a>(
        &'a self,
        query: &'a EditionQuery,
    ) -> BoxFuture<'a, Result<EditionPage, SourceError>> {
        Box::pin(async move {
            // A dead index is an error the curator sees, not an empty list.
            let page = match query.release_group_mbid.as_deref() {
                Some(group) => {
                    self.search_release_group_editions(
                        group,
                        query.limit,
                        query.offset,
                        Criticality::IdentityCritical,
                    )
                    .await
                }
                None => {
                    self.search_release_editions(
                        &query.title,
                        &query.artist,
                        query.limit,
                        query.offset,
                        Criticality::IdentityCritical,
                    )
                    .await
                }
            }
            .map_err(|error| SourceError(error.to_string()))?;
            Ok(EditionPage {
                total: page.count,
                offset: page.offset,
                items: page
                    .items
                    .into_iter()
                    .filter_map(edition_from_hit)
                    .collect(),
            })
        })
    }
}

/// MusicBrainz for identification and imports: the live source at one
/// priority, with the id each retired recording id was merged into kept
/// in the provider cache. An album's files can carry one retired id per
/// track, and every pass over the album asks the same ones again. Sources
/// at different priorities share one cache: priority does not change the
/// answer.
#[derive(Clone)]
pub struct CachedMusicBrainz {
    view: MusicBrainzView,
    source: LiveSource,
    cache: ProviderCacheStore,
    priority: RequestPriority,
}

impl CachedMusicBrainz {
    /// Reads against the source the settings name, every request at
    /// `priority`, merges kept in `cache`.
    pub fn new(
        client: &MusicBrainzClient,
        source: LiveSource,
        cache: ProviderCacheStore,
        priority: RequestPriority,
    ) -> Self {
        Self {
            view: client.live(source.clone(), priority),
            source,
            cache,
            priority,
        }
    }
}

impl ReleaseSource for CachedMusicBrainz {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let Some(namespace) = self.source.cache_namespace() else {
                return ReleaseSource::search(&self.view, title, artist).await;
            };
            let key = CacheKey::hashed(
                CacheSource::MusicBrainz,
                "identify_search",
                &[&namespace, title, artist],
            );
            let view = self.view.clone();
            let (title, artist) = (title.to_owned(), artist.to_owned());
            let cached = self
                .cache
                .get_or_fetch(&key, Policy::SEARCH, self.priority, move |_| async move {
                    let hits = ReleaseSource::search(&view, &title, &artist).await?;
                    Ok(if hits.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(hits)
                    })
                })
                .await?;
            Ok(cached.unwrap_or_default())
        })
    }

    fn search_by_identifiers<'a>(
        &'a self,
        barcode: Option<&'a str>,
        catno: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let Some(namespace) = self.source.cache_namespace() else {
                return self.view.search_by_identifiers(barcode, catno).await;
            };
            let limit = SEARCH_LIMIT.to_string();
            let key = CacheKey::hashed(
                CacheSource::MusicBrainz,
                "identify_search_identifiers",
                &[
                    &namespace,
                    barcode.unwrap_or(""),
                    catno.unwrap_or(""),
                    &limit,
                ],
            );
            let view = self.view.clone();
            let barcode = barcode.map(str::to_owned);
            let catno = catno.map(str::to_owned);
            let cached = self
                .cache
                .get_or_fetch(&key, Policy::SEARCH, self.priority, move |_| async move {
                    let hits = view
                        .search_by_identifiers(barcode.as_deref(), catno.as_deref())
                        .await?;
                    Ok(if hits.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(hits)
                    })
                })
                .await?;
            Ok(cached.unwrap_or_default())
        })
    }

    fn search_album<'a>(
        &'a self,
        query: AlbumQuery<'a>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let Some(namespace) = self.source.cache_namespace() else {
                return self.view.search_album(query).await;
            };
            let tracks = query.track_count.to_string();
            let various = if query.various { "1" } else { "0" };
            let words = if query.words { "1" } else { "0" };
            let key = CacheKey::hashed(
                CacheSource::MusicBrainz,
                "identify_search_album",
                &[
                    &namespace,
                    query.title,
                    query.artist,
                    &tracks,
                    various,
                    words,
                ],
            );
            let view = self.view.clone();
            let title = query.title.to_owned();
            let artist = query.artist.to_owned();
            let track_count = query.track_count;
            let is_various = query.various;
            let is_words = query.words;
            let cached = self
                .cache
                .get_or_fetch(&key, Policy::SEARCH, self.priority, move |_| async move {
                    let hits = view
                        .search_album(AlbumQuery {
                            title: &title,
                            artist: &artist,
                            track_count,
                            various: is_various,
                            words: is_words,
                        })
                        .await?;
                    Ok(if hits.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(hits)
                    })
                })
                .await?;
            Ok(cached.unwrap_or_default())
        })
    }

    fn search_album_forgiving<'a>(
        &'a self,
        query: AlbumQuery<'a>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let Some(namespace) = self.source.cache_namespace() else {
                return self.view.search_album_forgiving(query).await;
            };
            let tracks = query.track_count.to_string();
            let various = if query.various { "1" } else { "0" };
            let limit = SEARCH_LIMIT.to_string();
            let key = CacheKey::hashed(
                CacheSource::MusicBrainz,
                "identify_search_album_forgiving",
                &[
                    &namespace,
                    query.title,
                    query.artist,
                    &tracks,
                    various,
                    &limit,
                ],
            );
            let view = self.view.clone();
            let title = query.title.to_owned();
            let artist = query.artist.to_owned();
            let track_count = query.track_count;
            let is_various = query.various;
            let cached = self
                .cache
                .get_or_fetch(&key, Policy::SEARCH, self.priority, move |_| async move {
                    let hits = view
                        .search_album_forgiving(AlbumQuery {
                            title: &title,
                            artist: &artist,
                            track_count,
                            various: is_various,
                            words: false,
                        })
                        .await?;
                    Ok(if hits.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(hits)
                    })
                })
                .await?;
            Ok(cached.unwrap_or_default())
        })
    }

    fn search_group_editions_filtered<'a>(
        &'a self,
        group: &'a str,
        hints: &'a GroupEditionHints,
    ) -> BoxFuture<'a, Result<Vec<Edition>, SourceError>> {
        Box::pin(async move {
            let asked = group.trim().to_ascii_lowercase();
            let Some(namespace) = self
                .source
                .cache_namespace()
                .filter(|_| is_valid_mbid(&asked))
            else {
                return self
                    .view
                    .search_group_editions_filtered(&asked, hints)
                    .await;
            };
            let tracks = hints
                .track_count
                .map(|count| count.to_string())
                .unwrap_or_default();
            let limit = GROUP_PAGE.to_string();
            let key = CacheKey::hashed(
                CacheSource::MusicBrainz,
                "identify_group_editions_filtered",
                &[
                    &namespace,
                    &asked,
                    hints.barcode.as_deref().unwrap_or(""),
                    hints.catalog_number.as_deref().unwrap_or(""),
                    &tracks,
                    hints.format.as_deref().unwrap_or(""),
                    hints.country.as_deref().unwrap_or(""),
                    hints.date.as_deref().unwrap_or(""),
                    &limit,
                ],
            );
            let view = self.view.clone();
            let hints = hints.clone();
            let cached = self
                .cache
                .get_or_fetch(&key, Policy::SEARCH, self.priority, move |_| async move {
                    let editions = view.search_group_editions_filtered(&asked, &hints).await?;
                    Ok(if editions.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(editions)
                    })
                })
                .await?;
            Ok(cached.unwrap_or_default())
        })
    }

    fn search_recording<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            let Some(namespace) = self.source.cache_namespace() else {
                return self.view.search_recording(title, artist).await;
            };
            let key = CacheKey::hashed(
                CacheSource::MusicBrainz,
                "identify_search_recording",
                &[&namespace, title, artist],
            );
            let view = self.view.clone();
            let (title, artist) = (title.to_owned(), artist.to_owned());
            let cached = self
                .cache
                .get_or_fetch(&key, Policy::SEARCH, self.priority, move |_| async move {
                    let hits = view.search_recording(&title, &artist).await?;
                    Ok(if hits.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(hits)
                    })
                })
                .await?;
            Ok(cached.unwrap_or_default())
        })
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        Box::pin(async move {
            match self.release_answer(mbid).await {
                Ok(ReleaseAnswer::Found(release)) => Ok(Some(*release)),
                Ok(ReleaseAnswer::Missing) => Ok(None),
                Ok(ReleaseAnswer::Refused(reason)) => Err(SourceError(reason)),
                Err(unanswered) => Err(unanswered.error),
            }
        })
    }

    /// The key carries the source, its generation and the asked id, so a
    /// source switch asks again. A lookup that failed stores nothing; "no
    /// such recording" is kept briefly.
    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        Box::pin(async move {
            let asked = mbid.trim().to_ascii_lowercase();
            let namespace = self.source.cache_namespace();
            let Some(namespace) = namespace.filter(|_| is_valid_mbid(&asked)) else {
                return self.view.canonical_recording(&asked).await;
            };
            let key = CacheKey::new(
                CacheSource::MusicBrainz,
                &[&namespace, "recording_merge", &asked],
            );
            let view = self.view.clone();
            self.cache
                .get_or_fetch(
                    &key,
                    Policy::MERGED_ID,
                    self.priority,
                    move |_| async move {
                        Ok(match view.canonical_recording(&asked).await? {
                            Some(canonical) => Fetched::Found(canonical),
                            None => Fetched::Missing,
                        })
                    },
                )
                .await
        })
    }

    fn search_editions<'a>(
        &'a self,
        query: &'a EditionQuery,
    ) -> BoxFuture<'a, Result<EditionPage, SourceError>> {
        Box::pin(async move {
            let Some(namespace) = self.source.cache_namespace() else {
                return ReleaseSource::search_editions(&self.view, query).await;
            };
            let limit = query.limit.to_string();
            let offset = query.offset.to_string();
            let group_tag = match &query.release_group_mbid {
                Some(id) => format!("g:{id}"),
                None => "none".to_owned(),
            };
            let key = CacheKey::hashed(
                CacheSource::MusicBrainz,
                "identify_search_editions",
                &[
                    &namespace,
                    &group_tag,
                    &query.title,
                    &query.artist,
                    &limit,
                    &offset,
                ],
            );
            let view = self.view.clone();
            let owned = query.clone();
            let cached = self
                .cache
                .get_or_fetch(&key, Policy::SEARCH, self.priority, move |_| async move {
                    let page = ReleaseSource::search_editions(&view, &owned).await?;
                    Ok(if page.items.is_empty() && page.total == 0 {
                        Fetched::Missing
                    } else {
                        Fetched::Found(page)
                    })
                })
                .await?;
            Ok(cached.unwrap_or_else(|| EditionPage {
                items: Vec::new(),
                total: 0,
                offset: u64::from(query.offset),
            }))
        })
    }

    fn named_group_editions<'a>(
        &'a self,
        group: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Edition>>, SourceError>> {
        Box::pin(async move {
            let asked = group.trim().to_ascii_lowercase();
            let Some(namespace) = self
                .source
                .cache_namespace()
                .filter(|_| is_valid_mbid(&asked))
            else {
                return self.view.named_group_editions(&asked).await;
            };
            let key = CacheKey::new(
                CacheSource::MusicBrainz,
                &[&namespace, "identify_group_editions", &asked],
            );
            let view = self.view.clone();
            self.cache
                .get_or_fetch(
                    &key,
                    Policy::DISCOGRAPHY,
                    self.priority,
                    move |_| async move {
                        Ok(match view.named_group_editions(&asked).await? {
                            Some(editions) => Fetched::Found(editions),
                            None => Fetched::Missing,
                        })
                    },
                )
                .await
        })
    }

    fn canonical_release_group<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        Box::pin(async move {
            let asked = mbid.trim().to_ascii_lowercase();
            let Some(namespace) = self
                .source
                .cache_namespace()
                .filter(|_| is_valid_mbid(&asked))
            else {
                return self.view.canonical_release_group(&asked).await;
            };
            match droppedneedle_providers::musicbrainz::cache::cached_release_group(
                &self.cache,
                &self.view,
                &namespace,
                &asked,
            )
            .await
            {
                Ok(outcome) => Ok(outcome
                    .value
                    .map(|lookup| lookup.entity.id.trim().to_ascii_lowercase())
                    .filter(|id| is_valid_mbid(id))),
                Err(error) if unanswered_group_error(&error) => Err(SourceError(error.to_string())),
                Err(error) => {
                    tracing::info!(
                        release_group = asked,
                        %error,
                        "MusicBrainz refused a release group lookup; the files' group is set aside"
                    );
                    Ok(None)
                }
            }
        })
    }

    fn canonical_artist<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<ArtistAnswer, Unanswered>> {
        Box::pin(async move {
            let asked = mbid.trim().to_ascii_lowercase();
            let Some(namespace) = self
                .source
                .cache_namespace()
                .filter(|_| is_valid_mbid(&asked))
            else {
                return self.view.canonical_artist(&asked).await;
            };
            match droppedneedle_providers::musicbrainz::cache::cached_artist(
                &self.cache,
                &self.view,
                &namespace,
                &asked,
            )
            .await
            {
                Ok(outcome) => Ok(match outcome.value {
                    Some(lookup) => {
                        let id = lookup.entity.id.trim().to_ascii_lowercase();
                        if id == asked {
                            ArtistAnswer::Current {
                                disambiguation: lookup
                                    .entity
                                    .disambiguation
                                    .map(|text| text.trim().to_owned())
                                    .filter(|text| !text.is_empty()),
                            }
                        } else if is_valid_mbid(&id) {
                            ArtistAnswer::MergedInto(id)
                        } else {
                            ArtistAnswer::Refused(format!("the answer names {id:?}"))
                        }
                    }
                    None => ArtistAnswer::Missing,
                }),
                Err(
                    error @ (ProviderError::BadRequest { status: 400, .. }
                    | ProviderError::Redirect { .. }
                    | ProviderError::Payload {
                        kind: PayloadKind::Contract,
                        ..
                    }),
                ) => Ok(ArtistAnswer::Refused(error.to_string())),
                Err(error) => Err(unanswered_from_provider(error)),
            }
        })
    }

    fn release_answer<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<ReleaseAnswer, Unanswered>> {
        Box::pin(async move {
            let asked = mbid.trim().to_ascii_lowercase();
            let Some(namespace) = self
                .source
                .cache_namespace()
                .filter(|_| is_valid_mbid(&asked))
            else {
                return self.view.release_answer(&asked).await;
            };
            match droppedneedle_providers::musicbrainz::cache::cached_release(
                &self.cache,
                &self.view,
                &namespace,
                &asked,
            )
            .await
            {
                Ok(outcome) => match outcome.value {
                    None => Ok(ReleaseAnswer::Missing),
                    Some(lookup) => {
                        let old_ids = release_old_ids(&asked, &lookup.entity.id, &lookup.redirects);
                        match release_from_wire(lookup.entity, old_ids) {
                            Ok(release) => Ok(ReleaseAnswer::Found(Box::new(release))),
                            Err(error) => Ok(ReleaseAnswer::Refused(error.0)),
                        }
                    }
                },
                Err(
                    error @ (ProviderError::BadRequest { status: 400, .. }
                    | ProviderError::Redirect { .. }
                    | ProviderError::Payload {
                        kind: PayloadKind::Contract | PayloadKind::TooLarge,
                        ..
                    }),
                ) => Ok(ReleaseAnswer::Refused(error.to_string())),
                Err(error) => Err(unanswered_from_provider(error)),
            }
        })
    }
}

fn unanswered_from_provider(error: ProviderError) -> Unanswered {
    let retry_after_secs = match &error {
        ProviderError::RateLimited { retry_after, .. }
        | ProviderError::Unavailable { retry_after, .. } => {
            retry_after.map(|wait| wait.as_secs_f64())
        }
        _ => None,
    };
    Unanswered {
        error: SourceError(error.to_string()),
        retry_after_secs,
    }
}

fn release_old_ids(
    requested: &str,
    canonical_id: &str,
    redirects: &[droppedneedle_providers::musicbrainz::RedirectHop],
) -> Vec<String> {
    let mut old_ids: Vec<String> = redirects
        .iter()
        .filter(|hop| hop.entity == "release")
        .map(|hop| hop.from_mbid.to_ascii_lowercase())
        .collect();
    let requested = requested.trim().to_ascii_lowercase();
    if !requested.eq_ignore_ascii_case(canonical_id) && !old_ids.contains(&requested) {
        old_ids.push(requested);
    }
    old_ids
}

/// An error that says nothing about whether a named release group exists:
/// transient outages, undecodable bodies (e.g. headerless HTML), and
/// mirror/key auth or configuration failures propagate so identification waits
/// instead of setting the files' tagged group aside.
fn unanswered_group_error(error: &ProviderError) -> bool {
    error.is_retriable()
        || matches!(
            error,
            ProviderError::Payload {
                kind: PayloadKind::Decode,
                ..
            } | ProviderError::Forbidden { .. }
                | ProviderError::Unauthorized { .. }
                | ProviderError::NotConfigured { .. }
        )
}

/// Why one release lookup gave no document.
enum ReleaseFailure {
    /// MusicBrainz did not answer, or refused.
    Provider(ProviderError),
    /// The answer did not convert to a release.
    Wire(SourceError),
}

/// Release `mbid` with its tracklist; `None` when MusicBrainz has no such
/// release. A redirected (merged) id comes back as the release it now
/// names, with the requested id among its old ids.
async fn fetch_release(
    view: &MusicBrainzView,
    mbid: &str,
) -> Result<Option<Release>, ReleaseFailure> {
    let found = view
        .lookup_release(mbid, &RELEASE_INCLUDES, Criticality::IdentityCritical)
        .await
        .map_err(ReleaseFailure::Provider)?;
    let Some(lookup) = found else {
        return Ok(None);
    };
    let old_ids = release_old_ids(mbid, &lookup.entity.id, &lookup.redirects);
    release_from_wire(lookup.entity, old_ids)
        .map(Some)
        .map_err(ReleaseFailure::Wire)
}
