//! Where identification gets releases and fingerprints.
//!
//! [`ReleaseSource`] is the MusicBrainz side: release search, a release
//! with its full tracklist, and the canonical id of a merged recording or
//! artist.
//! Production binds it to the shared MusicBrainz client (which honors the
//! source setting, official or BrainzMash, and its rate limits); every
//! call runs identity-critical, so a dead provider defers the job rather
//! than letting it guess. [`FingerprintSource`] is the AcoustID side:
//! print the files on the blocking pool and look the prints up in
//! batches, with the API key read from the settings on every call.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};

use super::models::LocalTrackFacts;
use super::sqlite::SqliteIdentifyStore;
use crate::matching::model::{
    ArtistAlias, ArtistName, ArtistNames, RELATIONS_VERSION, RecordingRelations, ReleaseRelations,
    RoleCredit, WorkCredit,
};
use crate::matching::model::{VARIOUS_ARTISTS_MBID, credit_text};
use crate::matching::{CreditedArtist, Genre, Release, ReleaseMedium, ReleaseTrack};
use crate::scan::coordinator::{ResolverSource as _, SharedResolver};
use crate::scan::pool::BlockingPool;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::acoustid::{AcoustIdClient, BatchQuery};
use droppedneedle_providers::musicbrainz::models::Relation;
use droppedneedle_providers::musicbrainz::{
    ArtistCreditName, Criticality, LiveSource, MbRelease, MusicBrainzClient, MusicBrainzView,
    RecordingSearchHit, ReleaseSearchHit, build_recording_query, build_release_match_query,
    build_release_words_query, credit_names, escape_lucene_phrase, forgiving_term, hit_score,
    is_valid_mbid,
};
use droppedneedle_providers::{
    CacheKey, Fetched, PayloadKind, Policy, ProviderCacheStore, ProviderError,
    Source as CacheSource,
};

/// The provider could not answer; the job waits and retries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError(pub String);

/// What MusicBrainz says about one artist id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtistAnswer {
    /// The id names an artist MusicBrainz still has, with its
    /// disambiguation ("US singer"), when MusicBrainz gives one.
    Current { disambiguation: Option<String> },
    /// MusicBrainz merged the id into this one (lowercased).
    MergedInto(String),
    /// No artist has the id.
    Missing,
    /// MusicBrainz refused the id, or answered in a shape the client
    /// refuses. The reason is for the log.
    Refused(String),
}

/// The source could not answer about an artist id, so nothing is
/// learned: it was down, rate limited or not set up, or it cannot tell.
#[derive(Debug, Clone, PartialEq)]
pub struct Unanswered {
    pub error: SourceError,
    /// How long the service asked to be left alone, when it said.
    pub retry_after_secs: Option<f64>,
}

impl Unanswered {
    /// A source that has no way to look artists up.
    pub fn cannot_tell() -> Self {
        Self {
            error: SourceError("this source cannot tell".to_owned()),
            retry_after_secs: None,
        }
    }
}

/// One release search hit, before its tracklist is fetched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseHit {
    pub id: String,
    pub release_group_id: String,
    pub score: i64,
    /// Total tracks over all media, when the index knows every count.
    pub track_count: Option<u32>,
    /// Release title; blank when the index gave none.
    pub title: String,
}

/// A curator's release search: one page of editions for a title and
/// (unless blank) an artist, or every release of one release group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionQuery {
    pub title: String,
    pub artist: String,
    /// List this release group's releases instead of searching by name.
    pub release_group_mbid: Option<String>,
    pub limit: u32,
    pub offset: u32,
}

/// One MusicBrainz release as the edition finder lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edition {
    pub release_mbid: String,
    pub release_group_mbid: String,
    pub artist_name: String,
    pub title: String,
    pub date: Option<String>,
    pub country: Option<String>,
    pub status: Option<String>,
    pub packaging: Option<String>,
    pub media_formats: Vec<String>,
    pub disc_count: u32,
    pub track_count: u32,
    pub label: Option<String>,
    pub catalogue_number: Option<String>,
    pub barcode: Option<String>,
    pub disambiguation: Option<String>,
    pub score: i64,
}

/// One page of editions plus the index's total.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditionPage {
    pub items: Vec<Edition>,
    pub total: u64,
    pub offset: u64,
}

pub trait ReleaseSource: Send + Sync {
    /// Releases matching an album title and (unless blank) an artist.
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>;

    /// Releases matching a barcode or catalog number directly (Tier 0 recall).
    fn search_by_identifiers<'a>(
        &'a self,
        _barcode: Option<&'a str>,
        _catno: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Releases for identifying a local album. Sources with a search index
    /// rank releases with the local track count first, and Various Artists
    /// releases first for a compilation; the default is [`Self::search`].
    fn search_album<'a>(
        &'a self,
        query: AlbumQuery<'a>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        if query.words {
            return Box::pin(async { Ok(Vec::new()) });
        }
        self.search(query.title, query.artist)
    }

    /// Fuzzy/forgiving release search (Tier 3.5 recall) when exact and
    /// word queries find nothing.
    fn search_album_forgiving<'a>(
        &'a self,
        _query: AlbumQuery<'a>,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Targeted edition lookup within a large release group (`> 300` editions)
    /// filtered by local hints (barcode, catalog number, track count, format,
    /// country, date).
    fn search_group_editions_filtered<'a>(
        &'a self,
        _group: &'a str,
        _hints: &'a GroupEditionHints,
    ) -> BoxFuture<'a, Result<Vec<Edition>, SourceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Releases that carry a recording of this title by this artist,
    /// for when no album search finds anything. A source without a
    /// recording index finds none.
    fn search_recording<'a>(
        &'a self,
        _title: &'a str,
        _artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// One release with its tracklist; `None` when MusicBrainz has no
    /// such release. A redirected (merged) id comes back as the release
    /// it now names, with the requested id in [`Release::old_ids`].
    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>>;

    /// The id a recording MBID resolves to after merges.
    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>>;

    /// One page of releases for a curator choosing an exact edition. A
    /// source without a search index answers with an empty page.
    fn search_editions<'a>(
        &'a self,
        _query: &'a EditionQuery,
    ) -> BoxFuture<'a, Result<EditionPage, SourceError>> {
        Box::pin(async { Ok(EditionPage::default()) })
    }

    /// [`group_editions`] for the group the files name; `None` when
    /// MusicBrainz will not list this id. Outages, undecodable bodies, and
    /// auth or config failures are errors.
    fn named_group_editions<'a>(
        &'a self,
        group: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Edition>>, SourceError>> {
        Box::pin(async move { group_editions(self, group).await.map(Some) })
    }

    /// The release group id `mbid` is kept under after merges; `None`
    /// when MusicBrainz has no such group or will not answer for this id.
    /// Outages, undecodable bodies, and auth or config failures are errors.
    /// The default knows no merges.
    fn canonical_release_group<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        Box::pin(async move { Ok(Some(mbid.trim().to_ascii_lowercase())) })
    }

    /// What MusicBrainz says about artist id `mbid`: current, merged into
    /// another id, missing, or refused. The default cannot tell.
    fn canonical_artist<'a>(
        &'a self,
        _mbid: &'a str,
    ) -> BoxFuture<'a, Result<ArtistAnswer, Unanswered>> {
        Box::pin(async { Err(Unanswered::cannot_tell()) })
    }

    /// [`Self::release`], telling an answer that will never do (refused)
    /// from no answer this time. The default counts every failure as no
    /// answer.
    fn release_answer<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<ReleaseAnswer, Unanswered>> {
        Box::pin(async move {
            match self.release(mbid).await {
                Ok(Some(release)) => Ok(ReleaseAnswer::Found(Box::new(release))),
                Ok(None) => Ok(ReleaseAnswer::Missing),
                Err(error) => Err(Unanswered {
                    error,
                    retry_after_secs: None,
                }),
            }
        })
    }
}

/// What MusicBrainz says about one release id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ReleaseAnswer {
    /// The release, under the id it now has.
    Found(Box<Release>),
    /// MusicBrainz has no such release.
    Missing,
    /// An answer that asking again will not change: the id is refused,
    /// the redirect is not followed, or the document does not read.
    Refused(String),
}

/// Releases per page, and pages at most, when listing a group's editions.
const GROUP_PAGE: u32 = 100;
const GROUP_PAGES: u32 = 3;
/// Maximum editions returned by paginated release-group listing before a
/// targeted hint-filtered query supplements it.
pub(crate) const GROUP_EDITIONS_CAP: usize = (GROUP_PAGES * GROUP_PAGE) as usize;

/// Local file hints used to run a targeted edition search inside a release
/// group whose edition count exceeds the paginated listing window (300).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupEditionHints {
    pub barcode: Option<String>,
    pub catalog_number: Option<String>,
    pub track_count: Option<usize>,
    pub format: Option<String>,
    pub country: Option<String>,
    pub date: Option<String>,
}

impl GroupEditionHints {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.barcode.is_none()
            && self.catalog_number.is_none()
            && self.track_count.filter(|&c| c > 0).is_none()
            && self.format.is_none()
            && self.country.is_none()
            && self.date.is_none()
    }
}

/// Every edition of release group `group`, from the release index: pages
/// of [`GROUP_PAGE`] until an empty page or the index's total, at most
/// [`GROUP_PAGES`]. A larger group is listed in part, with one log line.
/// The source's own priority applies; nothing here throttles.
pub async fn group_editions(
    source: &(impl ReleaseSource + ?Sized),
    group: &str,
) -> Result<Vec<Edition>, SourceError> {
    let (editions, _) = list_pages(group, |offset| async move {
        source
            .search_editions(&EditionQuery {
                title: String::new(),
                artist: String::new(),
                release_group_mbid: Some(group.to_owned()),
                limit: GROUP_PAGE,
                offset,
            })
            .await
    })
    .await?;
    Ok(editions)
}

/// [`group_editions`], adding a targeted hint-filtered release query when the
/// release group has more than `GROUP_PAGES * GROUP_PAGE` (300) editions and
/// local files carry hints that narrow the search.
pub async fn group_editions_with_hints(
    source: &(impl ReleaseSource + ?Sized),
    group: &str,
    hints: &GroupEditionHints,
) -> Result<Vec<Edition>, SourceError> {
    let (mut editions, total) = list_pages(group, |offset| async move {
        source
            .search_editions(&EditionQuery {
                title: String::new(),
                artist: String::new(),
                release_group_mbid: Some(group.to_owned()),
                limit: GROUP_PAGE,
                offset,
            })
            .await
    })
    .await?;
    if total > GROUP_EDITIONS_CAP as u64 && !hints.is_empty() {
        let extra = source.search_group_editions_filtered(group, hints).await?;
        merge_unique_editions(&mut editions, extra);
    }
    Ok(editions)
}

/// Append editions whose release MBID is not already in `editions`.
pub(crate) fn merge_unique_editions(editions: &mut Vec<Edition>, extra: Vec<Edition>) {
    for edition in extra {
        if !editions.iter().any(|known| {
            known
                .release_mbid
                .eq_ignore_ascii_case(&edition.release_mbid)
        }) {
            editions.push(edition);
        }
    }
}

/// [`group_editions`]'s paging over `page`, which answers the page at an
/// offset, returning `(editions, total)`.
async fn list_pages<E, F, Fut>(group: &str, mut page: F) -> Result<(Vec<Edition>, u64), E>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<EditionPage, E>>,
{
    let mut editions = Vec::new();
    let mut total = 0;
    for number in 0..GROUP_PAGES {
        let found = page(number * GROUP_PAGE).await?;
        total = found.total;
        let got = found.items.len();
        editions.extend(found.items);
        if got == 0 || editions.len() as u64 >= total {
            break;
        }
    }
    if (editions.len() as u64) < total {
        tracing::info!(
            release_group = group,
            listed = editions.len(),
            total,
            "release group has more editions than are listed"
        );
    }
    Ok((editions, total))
}

/// Search hits that name their release group, with their track totals.
fn release_hits(items: Vec<ReleaseSearchHit>) -> Vec<ReleaseHit> {
    items
        .into_iter()
        .filter_map(|hit| {
            let group = hit.release_group.as_ref()?.id.clone();
            let counts: Option<Vec<u32>> =
                hit.media.iter().map(|medium| medium.track_count).collect();
            Some(ReleaseHit {
                score: hit_score(hit.score, hit.ext_score),
                track_count: counts
                    .filter(|counts| !counts.is_empty())
                    .map(|counts| counts.iter().sum()),
                id: hit.id.to_ascii_lowercase(),
                release_group_id: group.to_ascii_lowercase(),
                title: hit.title.unwrap_or_default(),
            })
        })
        .collect()
}

/// Each release a recording search lists, once, with the score of the
/// best recording that carries it and the release's total track count.
fn recording_release_hits(items: Vec<RecordingSearchHit>) -> Vec<ReleaseHit> {
    let mut hits: Vec<ReleaseHit> = Vec::new();
    for recording in items {
        let score = hit_score(recording.score, recording.ext_score);
        for release in recording.releases {
            let Some(group) = release.release_group else {
                continue;
            };
            let id = release.id.to_ascii_lowercase();
            if hits.iter().any(|hit| hit.id == id) {
                continue;
            }
            hits.push(ReleaseHit {
                id,
                release_group_id: group.id.to_ascii_lowercase(),
                score,
                track_count: release.track_count.filter(|count| *count > 0),
                title: String::new(),
            });
        }
    }
    hits
}

/// What identification searches for: the album title, the artist to
/// require (blank for compilations), and ranking hints.
#[derive(Debug, Clone, Copy)]
pub struct AlbumQuery<'a> {
    /// Album title.
    pub title: &'a str,
    /// Album artist to require; blank searches any artist.
    pub artist: &'a str,
    /// Number of local tracks.
    pub track_count: usize,
    /// The album is credited to Various Artists.
    pub various: bool,
    /// Search the title's words loosely rather than as a phrase. A
    /// source without a search index finds nothing this way.
    pub words: bool,
}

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

/// Build a Lucene query for barcode and/or catalog number lookup.
pub(crate) fn build_identifier_query(barcode: Option<&str>, catno: Option<&str>) -> Option<String> {
    let mut clauses = Vec::new();
    if let Some(raw) = barcode {
        let cleaned: String = raw.chars().filter(char::is_ascii_digit).collect();
        if !cleaned.is_empty() {
            clauses.push(format!(r#"barcode:"{}""#, escape_lucene_phrase(&cleaned)));
        }
    }
    if let Some(raw) = catno {
        let trimmed = raw.trim();
        let lowered = trimmed.to_ascii_lowercase();
        if !trimmed.is_empty() && lowered != "none" && lowered != "[none]" {
            clauses.push(format!(r#"catno:"{}""#, escape_lucene_phrase(trimmed)));
        }
    }
    (!clauses.is_empty()).then(|| clauses.join(" OR "))
}

/// Build a forgiving fuzzy Lucene query for release recall (Tier 3.5).
pub(crate) fn build_forgiving_release_query(query: AlbumQuery<'_>) -> Option<String> {
    let term = forgiving_term(query.title.trim())?;
    let title_clause = format!("release:{term}");
    let mut lucene = title_clause.clone();
    let artist = query.artist.trim();
    if !artist.is_empty() {
        for name in credit_names(artist) {
            if let Some(name_term) = forgiving_term(&name) {
                lucene.push_str(&format!(" AND artist:{name_term}"));
            } else {
                lucene.push_str(&format!(r#" AND artist:"{}""#, escape_lucene_phrase(&name)));
            }
        }
    }
    let mut boosts = Vec::new();
    if query.track_count > 0 {
        boosts.push(format!("tracks:{}^2", query.track_count));
    }
    if query.various {
        boosts.push(format!(
            r#"arid:"{}"^2"#,
            escape_lucene_phrase(VARIOUS_ARTISTS_MBID)
        ));
    }
    if !boosts.is_empty() {
        lucene = format!("{lucene} AND ({} OR {title_clause})", boosts.join(" OR "));
    }
    Some(lucene)
}

/// Build a targeted Lucene query scoped to `rgid:<group>` with local hints.
pub(crate) fn build_filtered_group_query(group: &str, hints: &GroupEditionHints) -> Option<String> {
    let group = group.trim().to_ascii_lowercase();
    if !is_valid_mbid(&group) {
        return None;
    }
    let mut clauses = Vec::new();
    if let Some(raw) = hints.barcode.as_deref() {
        let cleaned: String = raw.chars().filter(char::is_ascii_digit).collect();
        if !cleaned.is_empty() {
            clauses.push(format!(r#"barcode:"{}""#, escape_lucene_phrase(&cleaned)));
        }
    }
    if let Some(raw) = hints.catalog_number.as_deref() {
        let trimmed = raw.trim();
        let lowered = trimmed.to_ascii_lowercase();
        if !trimmed.is_empty() && lowered != "none" && lowered != "[none]" {
            clauses.push(format!(r#"catno:"{}""#, escape_lucene_phrase(trimmed)));
        }
    }
    if let Some(count) = hints.track_count.filter(|&c| c > 0) {
        clauses.push(format!("tracks:{count}"));
    }
    if let Some(format) = hints
        .format
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        clauses.push(format!(r#"format:"{}""#, escape_lucene_phrase(format)));
    }
    if let Some(country) = hints
        .country
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        clauses.push(format!(r#"country:"{}""#, escape_lucene_phrase(country)));
    }
    if let Some(date) = hints
        .date
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        clauses.push(format!(r#"date:"{}""#, escape_lucene_phrase(date)));
    }
    if clauses.is_empty() {
        return None;
    }
    Some(format!("rgid:{group} AND ({})", clauses.join(" OR ")))
}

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

/// A release source for each kind of caller: background work, and a
/// person waiting on the answer, who goes ahead of it at the limiter.
#[derive(Clone)]
pub struct Prioritised<R> {
    background: R,
    waiting: R,
}

impl<R> Prioritised<R> {
    pub fn new(background: R, waiting: R) -> Self {
        Self {
            background,
            waiting,
        }
    }

    /// The source for a caller at `priority`: a person waiting
    /// (`UserInitiated`) gets the waiting source, every other priority the
    /// background one.
    pub fn at(&self, priority: RequestPriority) -> &R {
        if priority == RequestPriority::UserInitiated {
            &self.waiting
        } else {
            &self.background
        }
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

/// An edition-finder row from a release search hit; hits without a
/// release group are skipped.
pub fn edition_from_hit(hit: ReleaseSearchHit) -> Option<Edition> {
    let release_group_mbid = hit.release_group.as_ref()?.id.to_ascii_lowercase();
    let label = hit.label_info.first();
    let mut media_formats: Vec<String> = Vec::new();
    for format in hit.media.iter().filter_map(|medium| medium.format.clone()) {
        if !media_formats.contains(&format) {
            media_formats.push(format);
        }
    }
    let blank_none = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
    Some(Edition {
        score: hit_score(hit.score, hit.ext_score),
        artist_name: credit_text(&credits(&hit.artist_credit)),
        title: hit.title.clone().unwrap_or_default(),
        date: blank_none(hit.date.clone()),
        country: blank_none(hit.country.clone()),
        status: blank_none(hit.status.clone()),
        packaging: blank_none(hit.packaging.clone()),
        disc_count: hit.media.len() as u32,
        track_count: hit
            .media
            .iter()
            .filter_map(|medium| medium.track_count)
            .sum(),
        media_formats,
        label: blank_none(label.and_then(|info| info.label.as_ref()?.name.clone())),
        catalogue_number: blank_none(label.and_then(|info| info.catalog_number.clone())),
        barcode: blank_none(hit.barcode.clone()),
        disambiguation: blank_none(hit.disambiguation.clone()),
        release_mbid: hit.id.to_ascii_lowercase(),
        release_group_mbid,
    })
}

/// The matcher's release from the MusicBrainz wire shape. A release
/// without its group, or a track without its recording, breaks the
/// provider contract for this include set.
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

pub fn release_from_wire(wire: MbRelease, old_ids: Vec<String>) -> Result<Release, SourceError> {
    let group = wire.release_group.ok_or_else(|| {
        SourceError(format!(
            "release {} arrived without its release group",
            wire.id
        ))
    })?;
    let mut media = wire.media;
    media.sort_by_key(|medium| medium.position.unwrap_or(u32::MAX));
    let mut tracks = Vec::new();
    let mut summary = Vec::with_capacity(media.len());
    let mut absolute = 0;
    for (medium_index, medium) in media.into_iter().enumerate() {
        let disc = medium.position.unwrap_or(medium_index as u32 + 1);
        summary.push(ReleaseMedium {
            position: disc,
            format: medium.format.clone(),
            title: medium.title.clone().filter(|title| !title.is_empty()),
            track_count: medium.track_count.unwrap_or(medium.tracks.len() as u32),
        });
        for (track_index, track) in medium.tracks.iter().enumerate() {
            let recording = track.recording.as_ref().ok_or_else(|| {
                SourceError(format!("track {} arrived without its recording", track.id))
            })?;
            absolute += 1;
            tracks.push(ReleaseTrack {
                id: track.id.to_ascii_lowercase(),
                recording_id: recording.id.to_ascii_lowercase(),
                title: track.display_title().unwrap_or_default().to_owned(),
                artists: credits(track.credit()),
                disc,
                position: track.position.unwrap_or(track_index as u32 + 1),
                absolute_position: absolute,
                length_ms: track.length_ms(),
                isrcs: recording
                    .isrcs
                    .iter()
                    .map(|isrc| isrc.trim().to_ascii_uppercase())
                    .filter(|isrc| !isrc.is_empty())
                    .collect(),
                genres: wire_genres(&recording.genres),
            });
        }
    }
    let labels: Vec<String> = wire
        .label_info
        .iter()
        .filter_map(|info| info.label.as_ref()?.name.clone())
        .filter(|name| !name.is_empty())
        .collect();
    let catalog_numbers: Vec<String> = wire
        .label_info
        .iter()
        .filter_map(|info| info.catalog_number.clone())
        .filter(|number| !number.is_empty())
        .collect();
    Ok(Release {
        id: wire.id.to_ascii_lowercase(),
        release_group_id: group.id.to_ascii_lowercase(),
        title: wire.title.unwrap_or_default(),
        artists: credits(&wire.artist_credit),
        date: wire.date.filter(|date| !date.is_empty()),
        original_date: group.first_release_date.filter(|date| !date.is_empty()),
        country: wire.country.filter(|country| !country.is_empty()),
        status: wire.status,
        barcode: wire.barcode.filter(|barcode| !barcode.is_empty()),
        asin: wire.asin.filter(|asin| !asin.is_empty()),
        primary_type: group.primary_type,
        secondary_types: group.secondary_types,
        labels: dedup(labels),
        catalog_numbers: dedup(catalog_numbers),
        media: summary,
        tracks,
        old_ids,
        disambiguation: wire.disambiguation.filter(|note| !note.trim().is_empty()),
        genres: {
            let mut genres = wire_genres(&wire.genres);
            for genre in wire_genres(&group.genres) {
                if !genres.iter().any(|known| known.name == genre.name) {
                    genres.push(genre);
                }
            }
            genres
        },
        recording_relations: None,
        artist_names: None,
    })
}

/// Includes for the credited artists' own names and aliases, asked for
/// on their own once a profile writes MusicBrainz or translated names.
pub const NAME_INCLUDES: [&str; 3] = ["aliases", "artist-credits", "recordings"];

/// The credited artists' own names and aliases a names lookup gave: the
/// release's credit and each release track's. An artist named twice
/// keeps the entry that came with its aliases.
pub fn names_from_wire(wire: &MbRelease, fetched_at_ms: i64) -> ArtistNames {
    let mut artists: std::collections::BTreeMap<String, ArtistName> =
        std::collections::BTreeMap::new();
    let credits = wire.artist_credit.iter().chain(
        wire.media
            .iter()
            .flat_map(|medium| &medium.tracks)
            .flat_map(|track| track.credit()),
    );
    for entry in credits {
        let artist = &entry.artist;
        let id = artist.id.to_ascii_lowercase();
        if artists
            .get(&id)
            .is_some_and(|known| known.aliases.is_some() || artist.aliases.is_none())
        {
            continue;
        }
        let aliases = artist.aliases.as_ref().map(|aliases| {
            aliases
                .iter()
                .filter(|alias| !alias.name.trim().is_empty())
                .map(|alias| ArtistAlias {
                    name: alias.name.clone(),
                    sort_name: alias
                        .sort_name
                        .clone()
                        .filter(|sort| !sort.trim().is_empty()),
                    locale: alias
                        .locale
                        .clone()
                        .filter(|locale| !locale.trim().is_empty()),
                    primary: alias.primary.unwrap_or(false),
                    type_id: alias.type_id.clone(),
                })
                .collect()
        });
        artists.insert(
            id,
            ArtistName {
                name: artist.name.clone(),
                sort_name: artist.sort_name.clone().filter(|sort| !sort.is_empty()),
                aliases,
                disambiguation: artist
                    .disambiguation
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned),
            },
        );
    }
    ArtistNames {
        fetched_at_ms,
        artists,
    }
}

/// Includes for a release's recording and work credits, asked for on
/// their own once a profile writes them.
pub const RELATION_INCLUDES: [&str; 5] = [
    "artist-rels",
    "recording-level-rels",
    "recordings",
    "work-level-rels",
    "work-rels",
];

/// The tag role a MusicBrainz artist relationship credits: Picard
/// 2.13.3's `_ARTIST_REL_TYPES` (`picard/mbjson.py:48-73`) plus v2's
/// `performer` and `vocal`. `mastering` and `recording` stay unmapped, as
/// in Picard; other types write no tag. A folded type (librettist,
/// orchestrator, chorus master and the rest) takes the main role it is
/// written under and keeps its own type in [`RoleCredit::relation_type`].
fn credit_role(relation_type: &str) -> Option<&'static str> {
    Some(match relation_type {
        "arranger" | "orchestrator" | "instrument arranger" | "vocal arranger" => "arranger",
        "composer" => "composer",
        "conductor" => "conductor",
        "instrument"
        | "performer"
        | "vocal"
        | "chorus master"
        | "concertmaster"
        | "performing orchestra" => "performer",
        "lyricist" | "librettist" => "lyricist",
        "producer" => "producer",
        "remixer" => "remixer",
        "audio" | "engineer" | "live sound" | "sound" => "engineer",
        "mix" => "mixer",
        "mix-DJ" => "dj_mixer",
        "writer" => "writer",
        "audio director" | "video director" => "director",
        _ => return None,
    })
}

/// The credits on one recording's (or work's) relationships.
fn role_credits(relations: &[Relation]) -> Vec<RoleCredit> {
    relations
        .iter()
        .filter_map(|relation| {
            let role = credit_role(&relation.rel_type)?;
            // A DJ-mix with attributes credits one disc, which Picard
            // reads from release relationships; those are not fetched.
            if role == "dj_mixer" && !relation.attributes.is_empty() {
                return None;
            }
            let artist = relation.artist.as_ref()?;
            let credited = relation
                .target_credit
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty());
            let name = Some(artist.name.trim())
                .filter(|name| !name.is_empty())
                .or(credited)?
                .to_owned();
            Some(RoleCredit {
                role: role.to_owned(),
                relation_type: relation.rel_type.clone(),
                sort_name: artist
                    .sort_name
                    .clone()
                    .filter(|sort| !sort.trim().is_empty()),
                artist_id: artist.id.to_ascii_lowercase(),
                attributes: relation.attributes.clone(),
                credited: credited
                    .filter(|credited| *credited != name)
                    .map(str::to_owned),
                name,
            })
        })
        .collect()
}

/// The credits a relation lookup gave, by release-track id. A recording,
/// or a work it performs, that came without its `relations` list is left
/// out: not fetched, never "no credits".
pub fn relations_from_wire(wire: &MbRelease, fetched_at_ms: i64) -> ReleaseRelations {
    let mut tracks = std::collections::BTreeMap::new();
    for track in wire.media.iter().flat_map(|medium| &medium.tracks) {
        let Some(recording) = track.recording.as_ref() else {
            continue;
        };
        let Some(relations) = recording.relations.as_ref() else {
            continue;
        };
        let mut credits = role_credits(relations);
        let mut works: Vec<WorkCredit> = Vec::new();
        let mut complete = true;
        for relation in relations
            .iter()
            .filter(|relation| relation.rel_type == "performance")
        {
            let Some(work) = relation.work.as_ref() else {
                continue;
            };
            match work.relations.as_ref() {
                Some(work_relations) => credits.extend(role_credits(work_relations)),
                None => complete = false,
            }
            let id = work.id.to_ascii_lowercase();
            if !works.iter().any(|known| known.id == id) {
                works.push(WorkCredit {
                    id,
                    title: work.title.clone().filter(|title| !title.trim().is_empty()),
                });
            }
        }
        if !complete {
            continue;
        }
        tracks.insert(
            track.id.to_ascii_lowercase(),
            RecordingRelations {
                recording_id: recording.id.to_ascii_lowercase(),
                credits,
                works,
            },
        );
    }
    ReleaseRelations {
        fetched_at_ms,
        version: RELATIONS_VERSION,
        tracks,
    }
}

fn wire_genres(genres: &[droppedneedle_providers::musicbrainz::models::MbGenre]) -> Vec<Genre> {
    genres
        .iter()
        .filter(|genre| !genre.name.trim().is_empty())
        .map(|genre| Genre {
            name: genre.name.clone(),
            count: genre.count,
        })
        .collect()
}

fn credits(credit: &[ArtistCreditName]) -> Vec<CreditedArtist> {
    credit
        .iter()
        .map(|entry| CreditedArtist {
            id: entry.artist.id.to_ascii_lowercase(),
            name: if entry.name.is_empty() {
                entry.artist.name.clone()
            } else {
                entry.name.clone()
            },
            sort_name: entry
                .artist
                .sort_name
                .clone()
                .filter(|name| !name.is_empty()),
            join: entry.joinphrase.clone(),
            disambiguation: entry
                .artist
                .disambiguation
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
        })
        .collect()
}

fn dedup(values: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(values.len());
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

/// What AcoustID heard, per local track id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioMatches {
    pub recordings: HashMap<String, Vec<String>>,
    pub releases: HashMap<String, Vec<String>>,
}

/// AcoustID's answer could not be had. Never the same as hearing nothing:
/// the work that asked waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcoustIdUnavailable {
    /// It was down, resting or asked for a pause: it ends by itself.
    Unreachable,
    /// It answered with an error code other than a refused key or an
    /// unreadable print, which may never change.
    Refused,
    /// The library settings holding its key do not read.
    SettingsUnreadable,
}

impl AcoustIdUnavailable {
    /// Whether waiting has a limit: an answer that may never change must
    /// not hold a download's slot for ever.
    #[must_use]
    pub fn may_never_end(self) -> bool {
        self == Self::Refused
    }
}

impl std::fmt::Display for AcoustIdUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unreachable => "AcoustID could not be reached",
            Self::Refused => "AcoustID answered with an error",
            Self::SettingsUnreadable => "The library settings could not be read",
        })
    }
}

impl From<droppedneedle_providers::acoustid::Unanswered> for AcoustIdUnavailable {
    fn from(why: droppedneedle_providers::acoustid::Unanswered) -> Self {
        use droppedneedle_providers::acoustid::Unanswered;
        match why {
            Unanswered::Code(_) => Self::Refused,
            Unanswered::Paused | Unanswered::Failed => Self::Unreachable,
        }
    }
}

/// What AcoustID heard in each file, by the caller's id.
pub type HeardFiles = Result<HashMap<String, Vec<String>>, AcoustIdUnavailable>;

pub trait FingerprintSource: Send + Sync {
    /// Print and look up the given tracks. A track it could not print, or
    /// that AcoustID does not know, is simply absent. No key, or one
    /// AcoustID refuses, hears nothing.
    fn identify<'a>(
        &'a self,
        tracks: &'a [LocalTrackFacts],
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>>;

    /// Print and look up files outside the library (a download being
    /// imported), keyed by the caller's ids: the recordings heard in each.
    /// Nothing is kept. Answers as [`Self::identify`] does.
    fn identify_files<'a>(
        &'a self,
        _files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    /// Like [`Self::identify_files`], but the releases the heard
    /// recordings appear on, for identifying an album nobody named.
    fn identify_file_releases<'a>(
        &'a self,
        _files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async { Ok(HashMap::new()) })
    }
}

/// No fingerprinting (tests, and wiring without a pool).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFingerprints;

impl FingerprintSource for NoFingerprints {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [LocalTrackFacts],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(async { Ok(AudioMatches::default()) })
    }
}

/// Chromaprint on the CPU pool plus batched AcoustID lookups, at the
/// caller's priority. Prints are kept per track and file revision, so a file is decoded once.
pub struct AcoustIdFingerprints {
    client: AcoustIdClient,
    library: Live<TypedLibrary>,
    roots: SharedResolver,
    pool: BlockingPool,
    store: Arc<SqliteIdentifyStore>,
}

impl AcoustIdFingerprints {
    /// Fingerprints with the AcoustID key in `library` and the files under
    /// the live `roots`, both read when a job needs them.
    pub fn new(
        client: AcoustIdClient,
        library: Live<TypedLibrary>,
        roots: SharedResolver,
        pool: BlockingPool,
        store: Arc<SqliteIdentifyStore>,
    ) -> Self {
        Self {
            client,
            library,
            roots,
            pool,
            store,
        }
    }

    /// The AcoustID application key and the user key (blank when not set)
    /// to look up with, read per job so a change applies without a
    /// restart. `None` means fingerprinting is off. Settings that
    /// do not read, or AcoustID resting after an outage, wait before any
    /// audio is decoded.
    fn lookup_key(&self) -> Result<Option<(String, String)>, AcoustIdUnavailable> {
        let settings = self
            .library
            .read()
            .ok_or(AcoustIdUnavailable::SettingsUnreadable)?;
        let key = settings.acoustid_api_key.expose().trim().to_owned();
        if key.is_empty() {
            return Ok(None);
        }
        if self.client.resting_after_failures() {
            return Err(AcoustIdUnavailable::Unreachable);
        }
        let user = settings.acoustid_user_key.expose().trim().to_owned();
        Ok(Some((key, user)))
    }

    async fn identify_tracks(
        &self,
        tracks: &[LocalTrackFacts],
        priority: RequestPriority,
    ) -> Result<AudioMatches, AcoustIdUnavailable> {
        let Some((key, user)) = self.lookup_key()? else {
            return Ok(AudioMatches::default());
        };
        // Prints already taken for these exact files come from the store.
        let wanted: Vec<(String, String)> = tracks
            .iter()
            .map(|track| (track.local_track_id.clone(), track.stat_revision.clone()))
            .collect();
        let store = self.store.clone();
        // A print that cannot be read is logged and the file decoded
        // again: that gives the same print.
        let stored: HashMap<String, (String, u32)> = tokio::task::spawn_blocking(move || {
            wanted
                .into_iter()
                .filter_map(|(id, revision)| match store.fingerprint(&id, &revision) {
                    Ok(print) => Some((id, print?)),
                    Err(error) => {
                        tracing::warn!(%error, track_id = id, "stored fingerprint unreadable");
                        None
                    }
                })
                .collect()
        })
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "reading stored fingerprints failed");
            HashMap::new()
        });
        let registry = self.roots.resolver().registry().clone();
        let jobs: Vec<PrintJob> = tracks
            .iter()
            .filter(|track| !stored.contains_key(&track.local_track_id))
            .filter_map(|track| {
                let root = registry.resolve(&track.root_id)?;
                Some((
                    track.local_track_id.clone(),
                    root.path.clone(),
                    root.path.join(&track.relative_path),
                ))
            })
            .collect();
        let mut prints: Vec<(String, String, u32)> = stored
            .into_iter()
            .map(|(id, (print, seconds))| (id, print, seconds))
            .collect();
        let already_kept = prints.len();
        prints.extend(self.print(jobs).await);
        let queries: Vec<BatchQuery<'_>> = prints
            .iter()
            .map(|(_, print, seconds)| BatchQuery {
                fingerprint: print,
                duration_secs: u64::from(*seconds),
            })
            .collect();
        let lookup = self
            .client
            .lookup_batch(&key, &user, &queries, priority)
            .await;
        let revisions: HashMap<String, String> = tracks
            .iter()
            .map(|track| (track.local_track_id.clone(), track.stat_revision.clone()))
            .collect();
        let found = match lookup {
            Ok(found) => found,
            Err(why) => {
                tracing::info!(?why, "AcoustID did not answer; the lookup waits");
                self.keep_unasked(&prints[already_kept..], &revisions).await;
                return Err(why.into());
            }
        };
        let mut matches = AudioMatches::default();
        for (index, heard) in &found {
            let Some((id, _, _)) = prints.get(*index) else {
                continue;
            };
            if !heard.recording_ids.is_empty() {
                matches
                    .recordings
                    .insert(id.clone(), heard.recording_ids.clone());
            }
            if !heard.release_ids.is_empty() {
                matches
                    .releases
                    .insert(id.clone(), heard.release_ids.clone());
            }
        }
        // Keep every print the lookup answered for, matched or not.
        let keep: Vec<(String, String, String, u32, bool)> = found
            .keys()
            .filter_map(|index| {
                let (id, print, seconds) = prints.get(*index)?;
                let revision = revisions.get(id)?.clone();
                let matched = matches.recordings.contains_key(id);
                Some((id.clone(), revision, print.clone(), *seconds, matched))
            })
            .collect();
        let store = self.store.clone();
        let kept = tokio::task::spawn_blocking(move || {
            for (id, revision, print, seconds, matched) in keep {
                if let Err(error) = store.save_fingerprint(&id, &revision, &print, seconds, matched)
                {
                    tracing::warn!(%error, track_id = id, "fingerprint not kept");
                }
            }
        })
        .await;
        if let Err(error) = kept {
            tracing::warn!(%error, "keeping fingerprints failed");
        }
        Ok(matches)
    }

    /// Keep prints AcoustID did not answer for, so the retry does not
    /// decode the audio again.
    async fn keep_unasked(
        &self,
        prints: &[(String, String, u32)],
        revisions: &HashMap<String, String>,
    ) {
        let keep: Vec<(String, String, String, u32)> = prints
            .iter()
            .filter_map(|(id, print, seconds)| {
                let revision = revisions.get(id)?.clone();
                Some((id.clone(), revision, print.clone(), *seconds))
            })
            .collect();
        let store = self.store.clone();
        let kept = tokio::task::spawn_blocking(move || {
            for (id, revision, print, seconds) in keep {
                if let Err(error) = store.keep_fingerprint(&id, &revision, &print, seconds) {
                    tracing::warn!(%error, track_id = id, "fingerprint not kept");
                }
            }
        })
        .await;
        if let Err(error) = kept {
            tracing::warn!(%error, "keeping fingerprints failed");
        }
    }
}

/// A file to print: caller id, the folder it is read beneath, its path.
type PrintJob = (String, PathBuf, PathBuf);

impl AcoustIdFingerprints {
    /// Chromaprint each file on the CPU pool: (id, print, seconds).
    async fn print(&self, jobs: Vec<PrintJob>) -> Vec<(String, String, u32)> {
        let printed = futures_util::future::join_all(jobs.into_iter().map(|(id, root, path)| {
            let pool = self.pool.clone();
            async move {
                let result = pool
                    .run(move || {
                        crate::tags::generate_fingerprint(crate::tags::TrackFile::new(&root, &path))
                    })
                    .await;
                (id, result)
            }
        }))
        .await;
        let mut prints = Vec::new();
        for (id, result) in printed {
            match result {
                // AcoustID cannot read a print of no items, whatever the wait.
                Ok(Ok(print)) if print.duration_seconds > 0 && print.raw_items > 0 => {
                    prints.push((id, print.fingerprint, print.duration_seconds));
                }
                Ok(Ok(_)) => tracing::debug!(track = id, "audio too short to fingerprint"),
                Ok(Err(error)) => tracing::info!(track = id, %error, "fingerprint failed"),
                Err(error) => tracing::warn!(track = id, %error, "fingerprint job failed"),
            }
        }
        prints
    }

    async fn identify_paths(
        &self,
        files: &[(String, PathBuf)],
        priority: RequestPriority,
    ) -> HeardFiles {
        Ok(self
            .heard_in_paths(files, priority)
            .await?
            .into_iter()
            .filter_map(|(id, heard)| {
                (!heard.recording_ids.is_empty()).then_some((id, heard.recording_ids))
            })
            .collect())
    }

    /// Print files outside the library and look them up, by caller id.
    /// They are not below a library folder: each is read beneath its own
    /// folder, as the landing that hands them over confines them.
    async fn heard_in_paths(
        &self,
        files: &[(String, PathBuf)],
        priority: RequestPriority,
    ) -> Result<HashMap<String, droppedneedle_providers::acoustid::BatchMatch>, AcoustIdUnavailable>
    {
        if files.is_empty() {
            return Ok(HashMap::new());
        }
        let Some((key, user)) = self.lookup_key()? else {
            return Ok(HashMap::new());
        };
        let jobs = files
            .iter()
            .filter_map(|(id, path)| Some((id.clone(), path.parent()?.to_path_buf(), path.clone())))
            .collect();
        let prints = self.print(jobs).await;
        let queries: Vec<BatchQuery<'_>> = prints
            .iter()
            .map(|(_, print, seconds)| BatchQuery {
                fingerprint: print,
                duration_secs: u64::from(*seconds),
            })
            .collect();
        let found = self
            .client
            .lookup_batch(&key, &user, &queries, priority)
            .await
            .map_err(|why| {
                tracing::info!(?why, "AcoustID did not answer; the lookup waits");
                AcoustIdUnavailable::from(why)
            })?;
        Ok(found
            .into_iter()
            .filter_map(|(index, heard)| {
                let (id, _, _) = prints.get(index)?;
                Some((id.clone(), heard))
            })
            .collect())
    }
}

impl FingerprintSource for AcoustIdFingerprints {
    fn identify<'a>(
        &'a self,
        tracks: &'a [LocalTrackFacts],
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(self.identify_tracks(tracks, priority))
    }

    fn identify_files<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(self.identify_paths(files, priority))
    }

    fn identify_file_releases<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async move {
            Ok(self
                .heard_in_paths(files, priority)
                .await?
                .into_iter()
                .filter_map(|(id, heard)| {
                    (!heard.release_ids.is_empty()).then_some((id, heard.release_ids))
                })
                .collect())
        })
    }
}
