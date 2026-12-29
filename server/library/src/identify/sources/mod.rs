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

mod acoustid;
mod musicbrainz;
mod wire;

pub use acoustid::{
    AcoustIdFingerprints, AcoustIdKeyState, AcoustIdUnavailable, AudioMatches, FingerprintSource,
    HeardAudio, HeardFiles, HeardFilesDetailed, HeardFilesFull, NoFingerprints, StopCheck,
};
pub use musicbrainz::CachedMusicBrainz;
pub use wire::{
    NAME_INCLUDES, RELATION_INCLUDES, edition_from_hit, names_from_wire, relations_from_wire,
    release_from_wire,
};

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::matching::Release;
use crate::matching::model::VARIOUS_ARTISTS_MBID;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::musicbrainz::{
    credit_names, escape_lucene_phrase, forgiving_term, is_valid_mbid,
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
