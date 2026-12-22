//! The production enrichment port Library Management plans through: the
//! catalog's ListenBrainz client, the online lyrics, the shared
//! artwork cache and AcoustID, behind the library's [`EnrichmentPort`]. A person's
//! own preview asks at user priority, an automatic run at background
//! priority.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::time::Instant;

use crate::artwork::{ArtworkService, CoverPending};
use crate::lyrics::{LyricsError, OnlineLyrics};
use crate::metadata::upstream::Upstream;
use droppedneedle_library::management::enrich::{
    AcoustIdAnswer, AcoustIdPrint, CachePeek, Cover, EnrichmentPort, ExtrasWanted, GenreAnswer,
    LyricsFound, LyricsQuery, normalize_lrc,
};
use droppedneedle_library::management::genre::Candidate;
use droppedneedle_library::matching::Release;
use droppedneedle_library::matching::model::ReleaseExtras;
use droppedneedle_providers::acoustid::BatchResult;
use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
use droppedneedle_providers::musicbrainz::Criticality;
use droppedneedle_providers::{CacheKey, Policy, RequestPriority, Source};
use serde::{Deserialize, Serialize};

/// The priority a call asks at: background for automatic runs, user for a
/// person's own preview.
fn priority(background: bool) -> RequestPriority {
    if background {
        RequestPriority::BackgroundSync
    } else {
        RequestPriority::UserInitiated
    }
}

/// How long an AcoustID answer is reused: long enough for an automatic
/// look's answer to serve the plan that follows it.
const ACOUSTID_ANSWER_LIFE: Duration = Duration::from_secs(10 * 60);
/// Most AcoustID answers kept; the oldest goes first.
const ACOUSTID_ANSWERS_KEPT: usize = 1_000;

/// One print as asked: the print and its length in seconds. The metadata
/// asked for is fixed, so it is not part of the key.
type PrintKey = (String, u32);

/// The production port: the catalog's ListenBrainz client,
/// the online lyrics the player shares, the shared artwork cache, and
/// AcoustID on identification's rate limit.
pub struct LiveEnrichment {
    upstream: Upstream,
    artwork: ArtworkService,
    lyrics: OnlineLyrics,
    acoustid: droppedneedle_providers::acoustid::AcoustIdClient,
    /// The library settings the AcoustID key is read from, per lookup.
    library: droppedneedle_kernel::runtime_config::Live<
        droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary,
    >,
    /// Recent AcoustID answers by print, with when each came.
    answers: Mutex<HashMap<PrintKey, (Instant, Vec<BatchResult>)>>,
}

impl LiveEnrichment {
    /// The port over these sources, with no AcoustID answers kept yet.
    #[must_use]
    pub fn new(
        upstream: Upstream,
        artwork: ArtworkService,
        lyrics: OnlineLyrics,
        acoustid: droppedneedle_providers::acoustid::AcoustIdClient,
        library: droppedneedle_kernel::runtime_config::Live<
            droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary,
        >,
    ) -> Self {
        Self {
            upstream,
            artwork,
            lyrics,
            acoustid,
            library,
            answers: Mutex::new(HashMap::new()),
        }
    }

    /// The kept answer for a print, while it is fresh.
    fn kept_answer(&self, key: &PrintKey) -> Option<Vec<BatchResult>> {
        let answers = self
            .answers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        answers
            .get(key)
            .filter(|(at, _)| at.elapsed() < ACOUSTID_ANSWER_LIFE)
            .map(|(_, results)| results.clone())
    }

    /// Keep the answers AcoustID gave, dropping stale ones and then the
    /// oldest past the limit.
    fn keep_answers(&self, fresh: Vec<(PrintKey, Vec<BatchResult>)>) {
        let mut answers = self
            .answers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let now = Instant::now();
        answers.retain(|_, (at, _)| now.duration_since(*at) < ACOUSTID_ANSWER_LIFE);
        for (key, results) in fresh {
            answers.insert(key, (now, results));
        }
        while answers.len() > ACOUSTID_ANSWERS_KEPT {
            let Some(oldest) = answers
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            answers.remove(&oldest);
        }
    }

    /// The AcoustID application key and user key from the settings, each
    /// blank when not set; `None` when the settings do not read, which is
    /// never "no key".
    fn acoustid_key(&self) -> Option<(String, String)> {
        self.library.read().map(|settings| {
            (
                settings.acoustid_api_key.expose().trim().to_owned(),
                settings.acoustid_user_key.expose().trim().to_owned(),
            )
        })
    }
}

/// Cached MusicBrainz release-group genre candidate stored in `metadata-cache.db`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedReleaseGroupGenre {
    name: String,
    count: Option<i64>,
    curated: bool,
}

impl From<CachedReleaseGroupGenre> for Candidate {
    fn from(value: CachedReleaseGroupGenre) -> Self {
        Self {
            name: value.name,
            count: value.count,
            curated: value.curated,
        }
    }
}

/// What a planner reads while LRCLIB rests after a 429 or an outage.
const LRCLIB_RESTING: &str = "LRCLIB asked for a pause, so lyrics wait for the next run";

impl EnrichmentPort for LiveEnrichment {
    fn listenbrainz_genres<'a>(
        &'a self,
        release_group_mbid: &'a str,
        background: bool,
    ) -> BoxFuture<'a, Result<GenreAnswer, String>> {
        Box::pin(async move {
            if self.upstream.listenbrainz_switched_off() {
                return Ok(GenreAnswer::Off);
            }
            let client = self
                .upstream
                .listenbrainz()
                .ok_or_else(|| "the ListenBrainz setting could not be read".to_owned())?;
            let groups = client
                .cached_release_group_genres(
                    self.upstream.cache(),
                    &[release_group_mbid.to_owned()],
                    &ListenBrainzCredentials::default(),
                    priority(background),
                )
                .await
                .map_err(|error| error.to_string())?;
            Ok(GenreAnswer::Genres(
                groups
                    .get(release_group_mbid)
                    .map(|metadata| {
                        metadata
                            .release_group_tags
                            .iter()
                            .map(|tag| Candidate {
                                name: tag.tag.clone(),
                                count: Some(tag.count),
                                curated: tag.genre_mbid.is_some(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            ))
        })
    }

    fn peek_listenbrainz_genres<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> BoxFuture<'a, CachePeek<Vec<Candidate>>> {
        Box::pin(async move {
            if self.upstream.listenbrainz_switched_off() {
                return CachePeek::Off;
            }
            let key =
                droppedneedle_providers::listenbrainz::release_group_genres_key(release_group_mbid);
            match self
                .upstream
                .cache()
                .peek::<droppedneedle_providers::listenbrainz::ReleaseGroupMetadata>(&key)
                .await
            {
                Some(Some(metadata)) => CachePeek::Hit(
                    metadata
                        .release_group_tags
                        .iter()
                        .map(|tag| Candidate {
                            name: tag.tag.clone(),
                            count: Some(tag.count),
                            curated: tag.genre_mbid.is_some(),
                        })
                        .collect(),
                ),
                Some(None) => CachePeek::Hit(Vec::new()),
                None => CachePeek::Uncached,
            }
        })
    }

    fn peek_musicbrainz_release_group_tags<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> BoxFuture<'a, CachePeek<Vec<Candidate>>> {
        Box::pin(async move {
            let (_, namespace) = self.upstream.musicbrainz(RequestPriority::UserInitiated);
            let rg_lower = release_group_mbid.to_ascii_lowercase();
            let genres_key =
                CacheKey::new(Source::MusicBrainz, &[&namespace, "rg_genres", &rg_lower]);
            match self
                .upstream
                .cache()
                .peek::<Vec<CachedReleaseGroupGenre>>(&genres_key)
                .await
            {
                Some(Some(genres)) => {
                    return CachePeek::Hit(genres.into_iter().map(Into::into).collect());
                }
                Some(None) => return CachePeek::Hit(Vec::new()),
                None => {}
            }
            let group_key = CacheKey::new(Source::MusicBrainz, &[&namespace, "rg", &rg_lower]);
            match self
                .upstream
                .cache()
                .peek::<crate::metadata::album::GroupDetail>(&group_key)
                .await
            {
                Some(Some(detail)) if !detail.tags.is_empty() => CachePeek::Hit(
                    detail
                        .tags
                        .into_iter()
                        .map(|name| Candidate {
                            name,
                            count: None,
                            curated: false,
                        })
                        .collect(),
                ),
                _ => CachePeek::Uncached,
            }
        })
    }

    fn fetch_musicbrainz_release_group_genres<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Candidate>, String>> {
        Box::pin(async move {
            let (mb, namespace) = self.upstream.musicbrainz(RequestPriority::UserInitiated);
            let rg_lower = release_group_mbid.to_ascii_lowercase();
            let key_namespace = namespace.clone();
            let mut results = self
                .upstream
                .cache()
                .fetch_each(
                    std::slice::from_ref(&rg_lower),
                    move |id| {
                        CacheKey::new(Source::MusicBrainz, &[&key_namespace, "rg_genres", id])
                    },
                    Policy::MUSICBRAINZ_ENTITY,
                    move |ids| async move {
                        let mut out: HashMap<String, Vec<CachedReleaseGroupGenre>> = HashMap::new();
                        for id in ids {
                            let group = mb
                                .lookup_release_group(
                                    &id,
                                    &["genres"],
                                    Criticality::IdentityCritical,
                                )
                                .await
                                .map_err(|error| error.to_string())?;
                            if let Some(group) = group {
                                let genres = group
                                    .entity
                                    .genres
                                    .into_iter()
                                    .map(|genre| CachedReleaseGroupGenre {
                                        name: genre.name,
                                        count: genre.count.map(i64::from),
                                        curated: true,
                                    })
                                    .collect();
                                out.insert(id, genres);
                            }
                        }
                        Ok::<_, String>(out)
                    },
                )
                .await?;
            Ok(results
                .remove(&rg_lower)
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect())
        })
    }

    fn lyrics<'a>(
        &'a self,
        query: &'a LyricsQuery,
        background: bool,
    ) -> BoxFuture<'a, Result<Option<LyricsFound>, String>> {
        Box::pin(async move {
            let lookup = crate::lyrics::LyricsQuery {
                title: &query.title,
                artist: &query.artist,
                album: &query.album,
                duration_secs: query.duration_seconds,
            };
            match self.lyrics.lookup(lookup, priority(background)).await {
                Ok(candidate) => {
                    Ok(candidate.and_then(|candidate| lyrics_answer(query, candidate)))
                }
                Err(LyricsError::Resting) => Err(LRCLIB_RESTING.to_owned()),
                Err(LyricsError::Failed(error)) => Err(format!("LRCLIB did not answer: {error}")),
            }
        })
    }

    fn peek_lyrics<'a>(
        &'a self,
        query: &'a LyricsQuery,
    ) -> BoxFuture<'a, CachePeek<Option<LyricsFound>>> {
        Box::pin(async move {
            let lookup = crate::lyrics::LyricsQuery {
                title: &query.title,
                artist: &query.artist,
                album: &query.album,
                duration_secs: query.duration_seconds,
            };
            match self.lyrics.kept(lookup).await {
                Some(candidate) => {
                    CachePeek::Hit(candidate.and_then(|candidate| lyrics_answer(query, candidate)))
                }
                None => CachePeek::Uncached,
            }
        })
    }

    fn front_cover<'a>(
        &'a self,
        release: &'a Release,
        background: bool,
    ) -> BoxFuture<'a, Result<Option<Cover>, String>> {
        Box::pin(async move {
            match self
                .artwork
                .front_cover(
                    &release.id,
                    &release.release_group_id,
                    None,
                    if background {
                        RequestPriority::BackgroundSync
                    } else {
                        RequestPriority::ImageFetch
                    },
                )
                .await
            {
                Ok(found) => Ok(found.map(|cover| Cover {
                    bytes: cover.bytes,
                    mime: cover.content_type,
                })),
                Err(CoverPending) => Err("the cover is still being fetched".to_owned()),
            }
        })
    }

    fn peek_front_cover<'a>(
        &'a self,
        release: &'a Release,
    ) -> BoxFuture<'a, CachePeek<Option<Cover>>> {
        Box::pin(async move {
            match self
                .artwork
                .peek_front_cover(&release.id, &release.release_group_id)
                .await
            {
                Some(found) => CachePeek::Hit(found.map(|cover| Cover {
                    bytes: cover.bytes,
                    mime: cover.content_type,
                })),
                None => CachePeek::Uncached,
            }
        })
    }

    fn edition_cover<'a>(
        &'a self,
        release_mbid: &'a str,
        background: bool,
    ) -> BoxFuture<'a, Result<Option<Cover>, String>> {
        Box::pin(async move {
            match self
                .artwork
                .edition_front_cover(
                    release_mbid,
                    if background {
                        RequestPriority::BackgroundSync
                    } else {
                        RequestPriority::ImageFetch
                    },
                )
                .await
            {
                Ok(found) => Ok(found.map(|cover| Cover {
                    bytes: cover.bytes,
                    mime: cover.content_type,
                })),
                Err(CoverPending) => Err("the cover is still being fetched".to_owned()),
            }
        })
    }

    fn peek_edition_cover<'a>(
        &'a self,
        release_mbid: &'a str,
    ) -> BoxFuture<'a, CachePeek<Option<Cover>>> {
        Box::pin(async move {
            match self.artwork.peek_edition_front_cover(release_mbid).await {
                Some(found) => CachePeek::Hit(found.map(|cover| Cover {
                    bytes: cover.bytes,
                    mime: cover.content_type,
                })),
                None => CachePeek::Uncached,
            }
        })
    }

    fn release_extras<'a>(
        &'a self,
        release_mbid: &'a str,
        wants: ExtrasWanted,
        background: bool,
    ) -> BoxFuture<'a, Result<ReleaseExtras, String>> {
        use droppedneedle_library::identify::sources::{
            NAME_INCLUDES, RELATION_INCLUDES, names_from_wire, relations_from_wire,
        };
        use droppedneedle_providers::musicbrainz::Criticality;
        Box::pin(async move {
            let mut includes: Vec<&str> = Vec::new();
            if wants.relations {
                includes.extend(RELATION_INCLUDES);
            }
            if wants.names {
                includes.extend(NAME_INCLUDES);
            }
            includes.sort_unstable();
            includes.dedup();
            if includes.is_empty() {
                return Ok(ReleaseExtras::default());
            }
            let (client, _) = self.upstream.musicbrainz(priority(background));
            // Identity-critical: a best-effort lookup turns an outage into
            // "not found", which must never read as "none".
            let found = client
                .lookup_release(release_mbid, &includes, Criticality::IdentityCritical)
                .await
                .map_err(|error| format!("MusicBrainz could not be read: {error}"))?;
            let lookup =
                found.ok_or_else(|| "MusicBrainz no longer has this release".to_owned())?;
            Ok(ReleaseExtras {
                relations: wants
                    .relations
                    .then(|| relations_from_wire(&lookup.entity, 0)),
                names: wants.names.then(|| names_from_wire(&lookup.entity, 0)),
            })
        })
    }

    fn acoustid_lookup<'a>(
        &'a self,
        prints: &'a [AcoustIdPrint],
        background: bool,
    ) -> BoxFuture<'a, AcoustIdAnswer> {
        use droppedneedle_providers::acoustid::{BatchOutcome, BatchQuery, Unanswered};
        Box::pin(async move {
            // Settings that do not read make the work wait.
            let Some((key, user)) = self.acoustid_key() else {
                return AcoustIdAnswer::SettingsUnreadable;
            };
            if key.is_empty() {
                return AcoustIdAnswer::NoKey;
            }
            let mut out: Vec<Vec<BatchResult>> = vec![Vec::new(); prints.len()];
            // (slot in `out`, the print's key) for prints not answered lately.
            let mut asking: Vec<(usize, PrintKey)> = Vec::new();
            for (slot, print) in prints.iter().enumerate() {
                let print_key = (print.print.clone(), print.duration_seconds);
                match self.kept_answer(&print_key) {
                    Some(results) => out[slot] = results,
                    None => asking.push((slot, print_key)),
                }
            }
            if asking.is_empty() {
                return AcoustIdAnswer::Answered(out);
            }
            let queries: Vec<BatchQuery<'_>> = asking
                .iter()
                .map(|(_, (print, seconds))| BatchQuery {
                    fingerprint: print,
                    duration_secs: u64::from(*seconds),
                })
                .collect();
            match self
                .acoustid
                .lookup_batch_request(&key, &user, &queries, priority(background))
                .await
            {
                BatchOutcome::Answered(entries) => {
                    let mut fresh = Vec::with_capacity(entries.len());
                    for (index, results) in entries {
                        if let Some((slot, print_key)) = asking.get(index) {
                            out[*slot].clone_from(&results);
                            fresh.push((print_key.clone(), results));
                        }
                    }
                    // A print AcoustID left out of its answer is not a
                    // "no match": the listed ones are kept, and the
                    // lookup waits.
                    let listed = fresh.len();
                    self.keep_answers(fresh);
                    if listed < asking.len() {
                        tracing::info!(
                            provider = "acoustid",
                            asked = asking.len(),
                            listed,
                            "AcoustID left prints out of its answer"
                        );
                        return AcoustIdAnswer::Unavailable(Unanswered::Failed);
                    }
                    AcoustIdAnswer::Answered(out)
                }
                BatchOutcome::NoKey => AcoustIdAnswer::NoKey,
                BatchOutcome::KeyRefused => {
                    tracing::warn!("AcoustID refused the key; AcoustID IDs are left out");
                    AcoustIdAnswer::KeyRefused
                }
                BatchOutcome::Unavailable(why) => AcoustIdAnswer::Unavailable(why),
            }
        })
    }
}

/// Accuracy gate on an exact LRCLIB answer: the same recording signature,
/// within two seconds, and not instrumental.
fn lyrics_answer(
    query: &LyricsQuery,
    candidate: droppedneedle_providers::lrclib::LyricsCandidate,
) -> Option<LyricsFound> {
    use droppedneedle_providers::lrclib::signature_matches;
    let same = signature_matches(&candidate.track_name, &query.title)
        && signature_matches(&candidate.artist_name, &query.artist)
        && signature_matches(&candidate.album_name, &query.album)
        && (candidate.duration_seconds - query.duration_seconds).abs() <= 2.0;
    if !same || candidate.instrumental {
        return None;
    }
    Some(LyricsFound {
        plain: candidate
            .plain_lyrics
            .filter(|text| !text.trim().is_empty()),
        synced: candidate
            .synced_lyrics
            .filter(|text| !text.trim().is_empty())
            .map(|text| normalize_lrc(&text)),
    })
}
