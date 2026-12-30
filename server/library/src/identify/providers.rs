//! Recall: gather candidate releases, with their tracklists, for one album.
//!
//! The live recall follows beets and Lidarr:
//!
//! 1. When most files name one release MBID, fetch that release first. If
//!    it matches closely ([`STRONG`]) recall stops there: one request.
//!    When the files also name a release group (see
//!    [`named_group`](super::evidence::named_group)) and the release now
//!    sits in another group, the release's group is the one they name.
//! 2. When the files name a release group and step 1 found no release
//!    they name, list the group's editions and fetch those that could
//!    hold the files, as in step 5. A group id MusicBrainz merged lists
//!    nothing: it is looked up, and the group it was kept under is listed
//!    instead. One MusicBrainz no longer has, or will not list, is set
//!    aside.
//! 3. Search by album title and album artist (no artist for
//!    compilations), looser each time nothing comes back: without edition
//!    and disc words, then the title's words, then the first track as a
//!    recording.
//! 4. Fetch the tracklists of the best few hits, skipping releases too
//!    small to hold the files, at most [`PER_GROUP`] editions of one
//!    release group and [`FETCH_LIMIT`] in all. Fetched releases are
//!    kept in the release store and reused for a week.
//! 5. List every edition of the release group the files fit best (unless
//!    step 2 listed it) and
//!    fetch the ones that could hold the files, best agreeing with the
//!    tags' barcode and catalog number, disc count, track count and media first, at most
//!    [`GROUP_FETCH`]. Search alone often misses the edition that fits.
//! 6. Resolve file recording MBIDs no candidate carries, in case
//!    MusicBrainz merged them: every one, up to one per file.
//! 7. When the tags are weak, fingerprint the files and add the releases
//!    most of the prints point at.
//!
//! Every MusicBrainz call is identity-critical: an outage defers the job.
//! A release MusicBrainz answers in a form asking again will not change
//! (refused, or a document that does not read) is dropped from the
//! candidates and not asked for again in the same recall. The result says
//! so through its failure code ([`RELEASES_UNREADABLE`], or
//! [`TAGGED_RELEASE_UNREADABLE`] when the refused one is the files'
//! tagged release). When that leaves no candidate the job defers as for
//! an outage, and the service defers too when what is left matches
//! nothing: a source that refuses lookups is a setup problem, never
//! evidence that the album is unmatched.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use super::evidence::local_album;
use super::models::{LocalAlbumFacts, LocalTrackFacts, RecallResult};
use super::sources::{
    AlbumQuery, ArtistAnswer, Edition, EditionPage, EditionQuery, FingerprintSource,
    GroupEditionHints, Prioritised, ReleaseAnswer, ReleaseHit, ReleaseSource, SourceError,
    Unanswered, group_editions_with_hints,
};
use super::sqlite::SqliteIdentifyStore;
use super::stores::fresh_release;
use crate::matching::decide::STRONG;
use crate::matching::score::NAME_GATE;
use crate::matching::strings::{
    before_featuring, fold, string_dist, strip_edition_words, without_brackets,
};
use crate::matching::{
    LocalAlbum, Release, ReleaseMatch, match_release, should_fingerprint, unknown_recordings,
};
use crate::scan::pool::BlockingPool;
use droppedneedle_providers::RequestPriority;

/// Tracklists fetched per album after a search.
pub const FETCH_LIMIT: usize = 5;
/// Editions of one release group fetched per album.
pub const PER_GROUP: usize = 3;
/// Further editions of the best release group fetched per album.
pub const GROUP_FETCH: usize = 6;
/// Releases nominated by fingerprints fetched per album.
const FINGERPRINT_RELEASES: usize = 2;
/// Share of printed tracks that must point at a release to nominate it
/// (beets' chroma plugin).
const COMMON_RELEASE_SHARE: f64 = 0.6;

/// What the identify service needs from providers. The live adapter owns
/// provider clients; the fake answers from scripts. No live network in tests.
/// Recall and edition search ask MusicBrainz at the caller's `priority`:
/// user priority when a person waits on the answer, background otherwise.
pub trait IdentifyProviders: Send + Sync {
    /// Recall candidate releases for the album facts. `named_group` is
    /// the release group the files name, weighed first.
    fn recall_candidates(
        &self,
        facts: &LocalAlbumFacts,
        named_group: Option<&str>,
        priority: RequestPriority,
    ) -> std::pin::Pin<Box<dyn Future<Output = RecallOutcome> + Send + '_>>;

    /// Recall the one release an administrator named for the album. The
    /// default finds nothing, so a provider without this lane reads as "no
    /// such release".
    fn recall_release(
        &self,
        _facts: &LocalAlbumFacts,
        _release_mbid: &str,
        _priority: RequestPriority,
    ) -> std::pin::Pin<Box<dyn Future<Output = RecallOutcome> + Send + '_>> {
        Box::pin(async { RecallOutcome::default() })
    }

    /// One page of releases for a curator looking for an exact edition.
    /// The default lists nothing.
    fn search_editions(
        &self,
        _query: EditionQuery,
        _priority: RequestPriority,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<EditionPage, SourceError>> + Send + '_>> {
        Box::pin(async { Ok(EditionPage::default()) })
    }

    /// What MusicBrainz says about one artist id. The default cannot
    /// tell, so nothing is learned.
    fn canonical_artist(
        &self,
        _mbid: &str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ArtistAnswer, Unanswered>> + Send + '_>> {
        Box::pin(async { Err(Unanswered::cannot_tell()) })
    }

    /// The document of one release, asked of MusicBrainz. The default
    /// cannot tell, so nothing is learned.
    fn release_document(
        &self,
        _release_mbid: &str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ReleaseAnswer, Unanswered>> + Send + '_>>
    {
        Box::pin(async { Err(Unanswered::cannot_tell()) })
    }
}

/// The failure code of an exact recall whose release MusicBrainz answers
/// in a form that will not change by asking again: refused, or a document
/// that does not decode.
pub const RELEASE_UNREADABLE: &str = "release_unreadable";

/// The failure code of a recall in which MusicBrainz refused, in a form
/// asking again will not change, a release it was asked for. With no
/// readable candidate left the recall defers; otherwise it goes on, and
/// an attempt that would end matching nothing defers with this code.
pub const RELEASES_UNREADABLE: &str = "releases_unreadable";
/// MusicBrainz could not be reached: the job waits, as for any outage.
pub const MUSICBRAINZ_UNAVAILABLE: &str = "musicbrainz_unavailable";
/// The files want their audio heard and AcoustID could not be reached: the
/// job waits, since deciding without audio would not be the same decision.
pub const ACOUSTID_UNAVAILABLE: &str = "acoustid_unavailable";

/// The failure code of a recall that went on without the release the
/// files' tags name, because MusicBrainz refused it. Nothing can be
/// confirmed against the files' strongest edition evidence, so whatever
/// the recall picks stays an unconfirmed guess. It also says, as
/// [`RELEASES_UNREADABLE`] does, that a release was refused.
pub const TAGGED_RELEASE_UNREADABLE: &str = "TAGGED_RELEASE_UNREADABLE";

/// The failure code of a recall whose release matching failed (a job on
/// the CPU pool panicked). The job waits and retries, as for an outage.
pub const MATCHING_FAILED: &str = "matching_failed";

/// Why a recall stopped before it could answer.
#[derive(Debug)]
enum Stopped {
    /// A provider could not answer.
    Provider(SourceError),
    /// Matching the releases against the files failed.
    Matching,
}

impl From<SourceError> for Stopped {
    fn from(error: SourceError) -> Self {
        Self::Provider(error)
    }
}

/// Recall result, with the matches recall scored on the way.
#[derive(Debug, Clone, Default)]
pub struct RecallOutcome {
    pub result: RecallResult,
    /// Releases recall already matched against the files, so they are not
    /// scored again.
    pub scored: Scored,
}

/// Matches recall worked out, by release id, against the files with no
/// fingerprint support and under `aliases`. One stands in only for a
/// scoring with those same inputs.
#[derive(Debug, Clone, Default)]
pub struct Scored {
    aliases: HashMap<String, String>,
    matches: HashMap<String, ReleaseMatch>,
}

impl Scored {
    /// Take recall's match for `release` when the scoring asked for has
    /// recall's inputs: no fingerprint support and the same aliases.
    pub fn take(
        &mut self,
        release: &Release,
        fingerprints: &HashMap<String, Vec<String>>,
        aliases: &HashMap<String, String>,
    ) -> Option<ReleaseMatch> {
        if !fingerprints.is_empty() || *aliases != self.aliases {
            return None;
        }
        self.matches.remove(&release.id)
    }
}

/// Live recall over a release source for each priority, the release
/// store, a fingerprint source, and the CPU pool releases are matched on.
pub struct LiveProviders<R, F> {
    releases: Prioritised<R>,
    store: Arc<SqliteIdentifyStore>,
    audio: F,
    cpu: BlockingPool,
}

impl<R: ReleaseSource, F: FingerprintSource> LiveProviders<R, F> {
    pub fn new(
        releases: Prioritised<R>,
        store: Arc<SqliteIdentifyStore>,
        audio: F,
        cpu: BlockingPool,
    ) -> Self {
        Self {
            releases,
            store,
            audio,
            cpu,
        }
    }

    /// Recall for `album`, asking MusicBrainz at `priority`.
    fn at<'a>(&'a self, album: &'a str, priority: RequestPriority) -> Recall<'a, R, F> {
        Recall {
            album,
            releases: self.releases.at(priority),
            store: &self.store,
            audio: &self.audio,
            cpu: &self.cpu,
            priority,
            refused: Mutex::new(HashSet::new()),
        }
    }
}

/// One recall's view of the providers: the release source at the
/// caller's priority, and the releases MusicBrainz refused so far.
struct Recall<'a, R, F> {
    album: &'a str,
    releases: &'a R,
    store: &'a Arc<SqliteIdentifyStore>,
    audio: &'a F,
    cpu: &'a BlockingPool,
    priority: RequestPriority,
    /// Release ids (lowercase) MusicBrainz refused in this recall.
    refused: Mutex<HashSet<String>>,
}

impl<R: ReleaseSource, F: FingerprintSource> Recall<'_, R, F> {
    async fn recall(
        &self,
        facts: &LocalAlbumFacts,
        named: Option<&str>,
    ) -> Result<RecallOutcome, Stopped> {
        let local = local_album(facts, &HashMap::new());
        let mut named = named.map(|group| group.trim().to_ascii_lowercase());
        let mut releases: Vec<Release> = Vec::new();
        // Matches of `releases`, in order, scored without aliases until
        // the aliases are known.
        let mut scored: Vec<ReleaseMatch> = Vec::new();
        let no_aliases = HashMap::new();
        let tagged = local.tagged_release();
        if let Some(tagged) = tagged.as_deref()
            && let Some(release) = self.release(tagged, None).await?
        {
            // A release MusicBrainz moved leaves a stale group tag behind.
            if let Some(group) = named.as_mut()
                && !release.release_group_id.eq_ignore_ascii_case(group)
            {
                *group = release.release_group_id.to_ascii_lowercase();
            }
            releases.push(release);
            self.score_new(&local, &releases, &mut scored, &no_aliases)
                .await?;
            let strong = scored.first().is_some_and(|matched| {
                matched.conflicts.is_empty() && matched.library_distance() <= STRONG
            });
            if strong {
                let scored = keyed(&releases, scored, no_aliases);
                return Ok(RecallOutcome {
                    result: RecallResult {
                        releases,
                        named_group: named,
                        ..RecallResult::default()
                    },
                    scored,
                });
            }
        }

        // A release the files name outranks the group they name: its
        // group is weighed through the usual recall.
        let mut listed = None;
        if releases.is_empty()
            && let Some(group) = named.take()
        {
            named = self
                .named_editions(&local, facts, &mut releases, group)
                .await?;
            listed.clone_from(&named);
        }

        let hits = self.search(facts, local.tracks.len()).await?;
        let hits = pick_hits(&hits, local.tracks.len(), &releases, true);
        let wanted: Vec<_> = hits
            .iter()
            .map(|hit| (hit.id.as_str(), hit.release_group_id.as_str()))
            .collect();
        for release in self.fetch_releases(&wanted).await? {
            if let Some(release) = release {
                push_new(&mut releases, release);
            }
        }
        self.score_new(&local, &releases, &mut scored, &no_aliases)
            .await?;

        if let Some(group) = best_group(&releases, &scored)
            && listed.as_deref() != Some(group.as_str())
        {
            let hints = group_edition_hints(&local, facts);
            let editions = group_editions_with_hints(self.releases, &group, &hints).await?;
            self.fetch_editions(&local, &mut releases, &group, &editions)
                .await?;
            listed = Some(group);
        }
        let mut recording_aliases = HashMap::new();
        let mut checked_aliases = HashSet::new();
        if self
            .resolve_more_aliases(
                &local,
                &releases,
                &mut recording_aliases,
                &mut checked_aliases,
            )
            .await?
        {
            scored.clear();
        }
        self.score_new(&local, &releases, &mut scored, &recording_aliases)
            .await?;

        // Identifier fallback: when title/artist search and group expansion did
        // not yield a strong match, try direct barcode / catalog number lookup
        // before falling back to audio fingerprinting.
        let strong_match = scored.iter().any(|matched| {
            matched.conflicts.is_empty()
                && matched.names_agree
                && matched.library_distance() <= STRONG
        });
        if !strong_match {
            let (raw_barcode, raw_catno) = raw_barcode_and_catno(facts);
            if raw_barcode.is_some() || raw_catno.is_some() {
                let id_hits = self
                    .releases
                    .search_by_identifiers(raw_barcode.as_deref(), raw_catno.as_deref())
                    .await?;
                let before = releases.len();
                let id_hits = pick_hits(&id_hits, local.tracks.len(), &releases, false);
                let wanted: Vec<_> = id_hits
                    .iter()
                    .map(|hit| (hit.id.as_str(), hit.release_group_id.as_str()))
                    .collect();
                for release in self.fetch_releases(&wanted).await? {
                    if let Some(release) = release {
                        push_new(&mut releases, release);
                    }
                }
                if releases.len() > before {
                    if self
                        .resolve_more_aliases(
                            &local,
                            &releases,
                            &mut recording_aliases,
                            &mut checked_aliases,
                        )
                        .await?
                    {
                        scored.clear();
                    }
                    self.score_new(&local, &releases, &mut scored, &recording_aliases)
                        .await?;
                    if let Some(group) = best_group(&releases, &scored)
                        && listed.as_deref() != Some(group.as_str())
                    {
                        let hints = group_edition_hints(&local, facts);
                        let editions =
                            group_editions_with_hints(self.releases, &group, &hints).await?;
                        let before_editions = releases.len();
                        self.fetch_editions(&local, &mut releases, &group, &editions)
                            .await?;
                        if releases.len() > before_editions
                            && self
                                .resolve_more_aliases(
                                    &local,
                                    &releases,
                                    &mut recording_aliases,
                                    &mut checked_aliases,
                                )
                                .await?
                        {
                            scored.clear();
                        }
                        self.score_new(&local, &releases, &mut scored, &recording_aliases)
                            .await?;
                    }
                }
            }
        }
        let mut fingerprint_support = HashMap::new();
        if should_fingerprint(&local, &scored) {
            let Ok(heard) = self.audio.identify(&facts.tracks, self.priority).await else {
                tracing::info!(
                    album = self.album,
                    "AcoustID could not be reached; identification waits"
                );
                return Ok(RecallOutcome {
                    result: RecallResult {
                        provider_deferred: true,
                        failure_code: Some(ACOUSTID_UNAVAILABLE.to_owned()),
                        ..RecallResult::default()
                    },
                    scored: Scored::default(),
                });
            };
            for id in common_releases(&heard.releases, heard.recordings.len().max(1)) {
                if releases.iter().any(|release| release.answers_to(&id)) {
                    continue;
                }
                if let Some(release) = self.release(&id, None).await? {
                    push_new(&mut releases, release);
                }
            }
            fingerprint_support = heard.recordings;
        }
        if releases.is_empty() && self.refused_any() {
            tracing::info!(
                album = self.album,
                "MusicBrainz refused every candidate release; identification waits"
            );
            return Ok(RecallOutcome {
                result: RecallResult {
                    provider_deferred: true,
                    failure_code: Some(RELEASES_UNREADABLE.to_owned()),
                    ..RecallResult::default()
                },
                scored: Scored::default(),
            });
        }
        let failure_code = if tagged.is_some_and(|tagged| self.was_refused(&tagged)) {
            Some(TAGGED_RELEASE_UNREADABLE.to_owned())
        } else if self.refused_any() {
            Some(RELEASES_UNREADABLE.to_owned())
        } else {
            None
        };
        let scored = keyed(&releases, scored, recording_aliases.clone());
        Ok(RecallOutcome {
            result: RecallResult {
                releases,
                fingerprint_support,
                recording_aliases,
                named_group: named,
                failure_code,
                ..RecallResult::default()
            },
            scored,
        })
    }

    /// Match the releases past the end of `scored` against `local` under
    /// `aliases`, on the CPU pool, and add their matches to `scored`. A
    /// matching job that panicked stops the recall.
    async fn score_new(
        &self,
        local: &LocalAlbum,
        releases: &[Release],
        scored: &mut Vec<ReleaseMatch>,
        aliases: &HashMap<String, String>,
    ) -> Result<(), Stopped> {
        let fresh: Vec<Release> = releases.iter().skip(scored.len()).cloned().collect();
        if fresh.is_empty() {
            return Ok(());
        }
        let local = local.clone();
        let aliases = aliases.clone();
        let matches = self
            .cpu
            .run(move || {
                fresh
                    .iter()
                    .map(|release| match_release(&local, release, &aliases))
                    .collect::<Vec<_>>()
            })
            .await
            .map_err(|_| Stopped::Matching)?;
        scored.extend(matches);
        Ok(())
    }

    /// Fetch the editions of the group the files name, and say which group
    /// that is now. A group whose listing is empty is looked up: one
    /// MusicBrainz merged is followed to the group it was kept under, one
    /// it no longer has, or will not list, is set aside (`None`). When
    /// every edition fetched reports one other group, the search index lags
    /// a merge, and that group is the one named.
    async fn named_editions(
        &self,
        local: &LocalAlbum,
        facts: &LocalAlbumFacts,
        releases: &mut Vec<Release>,
        mut group: String,
    ) -> Result<Option<String>, SourceError> {
        let Some(mut editions) = self.releases.named_group_editions(&group).await? else {
            return Ok(None);
        };
        if editions.is_empty() {
            match self.releases.canonical_release_group(&group).await? {
                Some(kept) if kept != group => {
                    let Some(listed) = self.releases.named_group_editions(&kept).await? else {
                        return Ok(None);
                    };
                    editions = listed;
                    group = kept;
                }
                Some(_) => {}
                None => {
                    tracing::debug!(
                        release_group = group,
                        "MusicBrainz has no release group the files name; it is set aside"
                    );
                    return Ok(None);
                }
            }
        }
        if editions.len() >= super::sources::GROUP_EDITIONS_CAP {
            let hints = group_edition_hints(local, facts);
            if !hints.is_empty() {
                let extra = self
                    .releases
                    .search_group_editions_filtered(&group, &hints)
                    .await?;
                super::sources::merge_unique_editions(&mut editions, extra);
            }
        }
        let fetched = self
            .fetch_editions(local, releases, &group, &editions)
            .await?;
        if let Some(first) = fetched.first()
            && *first != group
            && fetched.iter().all(|other| other == first)
        {
            group = first.clone();
        }
        Ok(Some(group))
    }

    /// Search hits for the album, each tier asked only when the ones
    /// before it found nothing:
    ///
    /// 1. the title as a phrase;
    /// 2. the title without edition and disc words ("Deluxe", "CD1"), when
    ///    that changes it;
    /// 3. the title's words, any trailing bracket dropped, matched loosely;
    ///    the index ORs words, so only hits whose title passes the album
    ///    title gate count;
    /// 4. the first track's title as a recording, with the artist, which
    ///    finds the releases that carry it.
    ///
    /// The artist is the album artist, none for a compilation, and, when
    /// the album row names a placeholder, the artist more than half the
    /// tracks name. Tracks of several artists with none over half search
    /// as Various Artists: no artist, and the various flag, which only
    /// ranks Various Artists releases first. The last tier needs an
    /// artist: for such an album, the first track's own. An album no tier
    /// finds costs at most four searches and no release lookups; each
    /// search goes through the source's own client and priority.
    async fn search(
        &self,
        facts: &LocalAlbumFacts,
        track_count: usize,
    ) -> Result<Vec<ReleaseHit>, SourceError> {
        let SearchArtist {
            artist,
            various,
            per_track,
        } = search_artist(facts);
        let query = |title, words| AlbumQuery {
            title,
            artist,
            track_count,
            various,
            words,
        };
        let title = facts.title.trim();
        if !title.is_empty() {
            let hits = self.releases.search_album(query(title, false)).await?;
            if !hits.is_empty() {
                return Ok(hits);
            }
            let stripped = strip_edition_words(title);
            if fold(&stripped) != fold(title) {
                let hits = self.releases.search_album(query(&stripped, false)).await?;
                if !hits.is_empty() {
                    return Ok(hits);
                }
            }
            let loose = strip_edition_words(without_trailing_bracket(title));
            let near: Vec<ReleaseHit> = self
                .releases
                .search_album(query(&loose, true))
                .await?
                .into_iter()
                .filter(|hit| {
                    let found = strip_edition_words(&hit.title);
                    [&stripped, &loose]
                        .iter()
                        .any(|wanted| string_dist(wanted, &found) <= NAME_GATE)
                })
                .collect();
            if !near.is_empty() {
                return Ok(near);
            }
            // Tier 3.5: forgiving fuzzy search when Tiers 1-3 found nothing.
            let fuzzy_title = if loose.is_empty() { title } else { &loose };
            let fuzzy_hits: Vec<ReleaseHit> = self
                .releases
                .search_album_forgiving(query(fuzzy_title, false))
                .await?
                .into_iter()
                .filter(|hit| {
                    let found = strip_edition_words(&hit.title);
                    [&stripped, &loose]
                        .iter()
                        .any(|wanted| string_dist(wanted, &found) <= NAME_GATE)
                })
                .collect();
            if !fuzzy_hits.is_empty() {
                return Ok(fuzzy_hits);
            }
        }
        if artist.is_empty() && !per_track {
            return Ok(Vec::new());
        }
        // Tier 4: probe up to two non-generic tracks (first track in disc/track
        // order, then the longest distinct remaining track). Probe the second
        // track only if the first returns 0 hits or more than 20 noisy hits.
        let candidates = pick_distinctive_tracks(&facts.tracks, per_track);
        let mut first_hits: Option<Vec<ReleaseHit>> = None;
        for (recording, track) in candidates {
            let track_artist = if per_track {
                let own = before_featuring(track.artist_name.trim());
                if is_placeholder(own) || is_various(own) {
                    continue;
                }
                own
            } else {
                artist
            };
            let hits = self
                .releases
                .search_recording(&recording, track_artist)
                .await?;
            match first_hits {
                None => {
                    if !hits.is_empty() && hits.len() <= 20 {
                        return Ok(hits);
                    }
                    first_hits = Some(hits);
                }
                Some(prev) => {
                    if prev.is_empty() {
                        return Ok(hits);
                    }
                    if hits.is_empty() {
                        return Ok(prev);
                    }
                    // Prefer releases appearing in both probes when the first
                    // probe was broad (> 20 hits).
                    let second_ids: HashSet<&str> = hits.iter().map(|h| h.id.as_str()).collect();
                    let (mut shared, rest): (Vec<_>, Vec<_>) = prev
                        .into_iter()
                        .partition(|hit| second_ids.contains(hit.id.as_str()));
                    shared.extend(rest);
                    return Ok(shared);
                }
            }
        }
        Ok(first_hits.unwrap_or_default())
    }

    /// Weigh more editions of `group` than search recall fetches (a few
    /// per group): the edition that fits the files is often not among
    /// them. Of `editions`, the group's editions as the release index
    /// lists them, those big enough to hold the files are fetched, the
    /// ones whose barcode, catalog number, disc count, track count and format agree with
    /// the files first, at most [`GROUP_FETCH`]. Returns the group each
    /// fetched release reports, lowercase.
    async fn fetch_editions(
        &self,
        local: &LocalAlbum,
        releases: &mut Vec<Release>,
        group: &str,
        editions: &[Edition],
    ) -> Result<Vec<String>, SourceError> {
        let files = local.tracks.len();
        let hints = &local.hints;
        let mut wanted: Vec<_> = editions
            .iter()
            .filter(|edition| edition.release_group_mbid.eq_ignore_ascii_case(group))
            .filter(|edition| {
                !releases
                    .iter()
                    .any(|known| known.answers_to(&edition.release_mbid))
            })
            .filter(|edition| edition.track_count == 0 || edition.track_count as usize + 2 >= files)
            .collect();
        wanted.sort_by_key(|edition| {
            let barcode = hints.barcode.as_deref().is_some_and(|wanted| {
                edition
                    .barcode
                    .as_deref()
                    .and_then(crate::matching::EditionHints::barcode_key)
                    .is_some_and(|key| key == wanted)
            });
            let catalog = hints.catalog_number.as_deref().is_some_and(|wanted| {
                edition
                    .catalogue_number
                    .as_deref()
                    .and_then(crate::matching::EditionHints::catalog_key)
                    .is_some_and(|key| key == wanted)
            });
            let discs = hints
                .total_discs
                .is_some_and(|total| total == edition.disc_count);
            let media = hints.media.as_deref().is_some_and(|media| {
                let media = media.to_lowercase();
                edition
                    .media_formats
                    .iter()
                    .any(|format| format.to_lowercase().contains(&media))
            });
            (
                !(barcode && catalog),
                !(barcode || catalog),
                !discs,
                (edition.track_count as usize).abs_diff(files),
                !media,
                edition.release_mbid.clone(),
            )
        });
        let wanted: Vec<_> = wanted
            .into_iter()
            .take(GROUP_FETCH)
            .map(|edition| (edition.release_mbid.as_str(), edition.release_group_mbid.as_str()))
            .collect();
        let fetched = self.fetch_releases(&wanted).await?;
        let mut groups = Vec::new();
        for release in fetched {
            if let Some(release) = release {
                groups.push(release.release_group_id.to_ascii_lowercase());
                push_new(releases, release);
            }
        }
        Ok(groups)
    }

    /// Recall for an exact release: that release alone, plus the merged
    /// recording ids its files need. No search and no fingerprints. An
    /// answer asking again will not change (a 400 or a broken contract,
    /// say) recalls nothing, with [`RELEASE_UNREADABLE`] as its failure
    /// code.
    async fn recall_exact(
        &self,
        facts: &LocalAlbumFacts,
        release_mbid: &str,
    ) -> Result<RecallResult, SourceError> {
        let local = local_album(facts, &HashMap::new());
        let answer = match fresh_release(self.store, release_mbid).await {
            Ok(Some(stored)) => ReleaseAnswer::Found(Box::new(stored)),
            Ok(None) => self.release_answer(release_mbid).await?,
            Err(error) => {
                tracing::warn!(
                    %error,
                    release_mbid,
                    "stored release document unreadable; asking MusicBrainz"
                );
                self.release_answer(release_mbid).await?
            }
        };
        let release = match answer {
            ReleaseAnswer::Found(release) => *release,
            ReleaseAnswer::Missing => return Ok(RecallResult::default()),
            ReleaseAnswer::Refused(reason) => {
                tracing::info!(
                    album = self.album,
                    release_mbid,
                    reason,
                    "MusicBrainz refused a release document"
                );
                return Ok(RecallResult {
                    failure_code: Some(RELEASE_UNREADABLE.to_owned()),
                    ..RecallResult::default()
                });
            }
        };
        let releases = vec![release];
        let recording_aliases = self.resolve_aliases(&local, &releases).await?;
        Ok(RecallResult {
            releases,
            recording_aliases,
            ..RecallResult::default()
        })
    }

    /// What MusicBrainz answers for release `mbid`; an error only when it
    /// gave no answer this time.
    async fn release_answer(&self, mbid: &str) -> Result<ReleaseAnswer, SourceError> {
        self.releases
            .release_answer(mbid)
            .await
            .map_err(|unanswered| unanswered.error)
    }

    /// A release from the store when fresh, else from the source. The
    /// caller keeps what recall fetched, on its own lane. A store that
    /// cannot be read is logged and the source asked: it answers the same
    /// document. One MusicBrainz refuses is dropped (`None`) and not asked
    /// for again in this recall; `group` is the release group the caller
    /// knows it by, for the log. An error only when MusicBrainz gave no
    /// answer this time.
    /// Fetch candidate releases for `wanted` (release id, group id) pairs,
    /// in input order. Background recalls fetch in parallel (the first
    /// error cancels the rest); user-facing recalls stay sequential so a
    /// 1 req/s source is never asked for tokens it cannot grant inside
    /// the caller's wait budget.
    async fn fetch_releases(
        &self,
        wanted: &[(&str, &str)],
    ) -> Result<Vec<Option<Release>>, SourceError> {
        if self.priority.is_user_facing() {
            let mut fetched = Vec::with_capacity(wanted.len());
            for (mbid, group) in wanted {
                fetched.push(self.release(mbid, Some(group)).await?);
            }
            Ok(fetched)
        } else {
            futures_util::future::try_join_all(
                wanted
                    .iter()
                    .map(|(mbid, group)| self.release(mbid, Some(group))),
            )
            .await
        }
    }

    async fn release(
        &self,
        mbid: &str,
        group: Option<&str>,
    ) -> Result<Option<Release>, SourceError> {
        match fresh_release(self.store, mbid).await {
            Ok(Some(stored)) => return Ok(Some(stored)),
            Ok(None) => {}
            Err(error) => tracing::warn!(
                %error,
                release_mbid = mbid,
                "stored release document unreadable; asking MusicBrainz"
            ),
        }
        if self.was_refused(mbid) {
            return Ok(None);
        }
        match self.release_answer(mbid).await? {
            ReleaseAnswer::Found(release) => Ok(Some(*release)),
            ReleaseAnswer::Missing => Ok(None),
            ReleaseAnswer::Refused(reason) => {
                tracing::info!(
                    album = self.album,
                    release_mbid = mbid,
                    release_group = group,
                    reason,
                    "MusicBrainz refused a candidate release; recall goes on without it"
                );
                self.refused_ids().insert(mbid.to_ascii_lowercase());
                Ok(None)
            }
        }
    }

    /// The ids refused so far; a poisoned lock still holds them.
    fn refused_ids(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn was_refused(&self, mbid: &str) -> bool {
        self.refused_ids().contains(&mbid.to_ascii_lowercase())
    }

    fn refused_any(&self) -> bool {
        !self.refused_ids().is_empty()
    }

    /// Map file recording MBIDs to the ids MusicBrainz merged them into,
    /// when it did. An id is looked up when no candidate carries it, or
    /// when the release its file names was fetched and lacks it (another
    /// release may still list the old id). Every such id is looked up (at
    /// most [`MERGE_LOOKUPS`](crate::matching::score::MERGE_LOOKUPS)): one
    /// left out would veto the release the files are.
    async fn resolve_aliases(
        &self,
        local: &LocalAlbum,
        releases: &[Release],
    ) -> Result<HashMap<String, String>, SourceError> {
        let mut aliases = HashMap::new();
        let mut checked = HashSet::new();
        self.resolve_more_aliases(local, releases, &mut aliases, &mut checked)
            .await?;
        Ok(aliases)
    }

    /// Resolve any still-unknown file recording MBIDs against `releases`,
    /// skipping ids already checked in `checked`. Returns `true` when at least
    /// one new alias was inserted into `aliases`.
    async fn resolve_more_aliases(
        &self,
        local: &LocalAlbum,
        releases: &[Release],
        aliases: &mut HashMap<String, String>,
        checked: &mut HashSet<String>,
    ) -> Result<bool, SourceError> {
        let mut added = false;
        for mbid in unknown_recordings(local, releases) {
            if !checked.insert(mbid.clone()) {
                continue;
            }
            if let Some(canonical) = self.releases.canonical_recording(&mbid).await?
                && canonical != mbid
            {
                aliases.insert(mbid, canonical);
                added = true;
            }
        }
        Ok(added)
    }
}

impl<R: ReleaseSource, F: FingerprintSource> IdentifyProviders for LiveProviders<R, F> {
    fn recall_candidates(
        &self,
        facts: &LocalAlbumFacts,
        named_group: Option<&str>,
        priority: RequestPriority,
    ) -> std::pin::Pin<Box<dyn Future<Output = RecallOutcome> + Send + '_>> {
        let facts = facts.clone();
        let named_group = named_group.map(str::to_owned);
        Box::pin(async move {
            let source = self.at(&facts.local_album_id, priority);
            let result = match source.recall(&facts, named_group.as_deref()).await {
                Ok(outcome) => return outcome,
                Err(Stopped::Provider(SourceError(error))) => {
                    tracing::info!(album = facts.local_album_id, %error, "identify recall deferred");
                    deferred()
                }
                Err(Stopped::Matching) => {
                    tracing::warn!(
                        album = facts.local_album_id,
                        "release matching failed; identification waits"
                    );
                    RecallResult {
                        provider_deferred: true,
                        failure_code: Some(MATCHING_FAILED.to_owned()),
                        ..RecallResult::default()
                    }
                }
            };
            RecallOutcome {
                result,
                scored: Scored::default(),
            }
        })
    }

    fn recall_release(
        &self,
        facts: &LocalAlbumFacts,
        release_mbid: &str,
        priority: RequestPriority,
    ) -> std::pin::Pin<Box<dyn Future<Output = RecallOutcome> + Send + '_>> {
        let facts = facts.clone();
        let release_mbid = release_mbid.to_owned();
        Box::pin(async move {
            let source = self.at(&facts.local_album_id, priority);
            let result = match source.recall_exact(&facts, &release_mbid).await {
                Ok(result) => result,
                Err(SourceError(error)) => {
                    tracing::info!(album = facts.local_album_id, %error, "exact release recall deferred");
                    deferred()
                }
            };
            RecallOutcome {
                result,
                scored: Scored::default(),
            }
        })
    }

    fn search_editions(
        &self,
        query: EditionQuery,
        priority: RequestPriority,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<EditionPage, SourceError>> + Send + '_>> {
        Box::pin(async move { self.releases.at(priority).search_editions(&query).await })
    }

    fn canonical_artist(
        &self,
        mbid: &str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ArtistAnswer, Unanswered>> + Send + '_>> {
        let mbid = mbid.to_owned();
        let releases = self.releases.at(RequestPriority::BackgroundSync);
        Box::pin(async move { releases.canonical_artist(&mbid).await })
    }

    fn release_document(
        &self,
        release_mbid: &str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ReleaseAnswer, Unanswered>> + Send + '_>>
    {
        let release_mbid = release_mbid.to_owned();
        let releases = self.releases.at(RequestPriority::BackgroundSync);
        Box::pin(async move { releases.release_answer(&release_mbid).await })
    }
}

/// The recall answer when MusicBrainz could not be reached.
fn deferred() -> RecallResult {
    RecallResult {
        provider_deferred: true,
        failure_code: Some(MUSICBRAINZ_UNAVAILABLE.to_owned()),
        ..RecallResult::default()
    }
}

/// Recall's matches by release id, scored under `aliases`.
fn keyed(
    releases: &[Release],
    scored: Vec<ReleaseMatch>,
    aliases: HashMap<String, String>,
) -> Scored {
    Scored {
        aliases,
        matches: releases
            .iter()
            .map(|release| release.id.clone())
            .zip(scored)
            .collect(),
    }
}

/// The release group the files fit best: the closest release that
/// nothing vetoes and whose names agree. `matches` are the releases'
/// matches, in order.
fn best_group(releases: &[Release], matches: &[ReleaseMatch]) -> Option<String> {
    releases
        .iter()
        .zip(matches)
        .filter(|(_, matched)| matched.conflicts.is_empty() && matched.names_agree)
        .min_by(|a, b| a.1.library_distance().total_cmp(&b.1.library_distance()))
        .map(|(release, _)| release.release_group_id.to_ascii_lowercase())
}

fn push_new(releases: &mut Vec<Release>, release: Release) {
    if !releases.iter().any(|known| known.id == release.id) {
        releases.push(release);
    }
}

fn is_various(name: &str) -> bool {
    matches!(fold(name).as_str(), "variousartists" | "various" | "va")
}

/// An artist name that stands for no artist: blank, "Unknown Artist",
/// MusicBrainz's "[unknown]", or junk a tagger left ("?", "????", "-",
/// "...", "_"). Any other name of symbols only ("!!!", "†††", "+/-") is
/// an artist: an artist phrase of `\!\!\!` finds the band's releases
/// (verified 2026-10-29 against the BrainzMash mirror,
/// api.brainzmash.cc/ws/2). That probe's title may be unique, so it shows
/// "!!!" works, not how the index treats every symbol.
fn is_placeholder(name: &str) -> bool {
    let folded = fold(name);
    if folded.is_empty() {
        return name.chars().all(|character| {
            character.is_whitespace()
                || matches!(
                    character,
                    '?' | '-' | '–' | '—' | '_' | '.' | '…' | '*' | '/' | '\\'
                )
        });
    }
    matches!(folded.as_str(), "unknownartist" | "unknown")
}

/// Whom an album's searches name.
#[derive(Debug, PartialEq, Eq)]
struct SearchArtist<'a> {
    /// The artist phrase for the album searches; empty for none.
    artist: &'a str,
    /// Rank Various Artists releases first. A search filter only, never
    /// proof of anything.
    various: bool,
    /// The recording search names the first track's own artist.
    per_track: bool,
}

/// The artist to search with: none for a compilation, the album artist,
/// or, when the album row names a placeholder, the artist more than half
/// the tracks name, counted by the credit before any "feat." tail. With
/// several artists and none over half, the album searches as Various
/// Artists. Searching for a placeholder finds nothing, or only other
/// placeholder albums.
fn search_artist(facts: &LocalAlbumFacts) -> SearchArtist<'_> {
    let named_various = is_various(&facts.album_artist_name);
    let none = |various: bool, per_track: bool| SearchArtist {
        artist: "",
        various,
        per_track,
    };
    if facts.is_compilation || named_various {
        return none(named_various, false);
    }
    if !is_placeholder(&facts.album_artist_name) {
        return SearchArtist {
            artist: facts.album_artist_name.as_str(),
            various: false,
            per_track: false,
        };
    }
    let mut counts: Vec<(String, usize, &str)> = Vec::new();
    for track in &facts.tracks {
        let name = before_featuring(track.artist_name.trim());
        if is_placeholder(name) {
            continue;
        }
        let key = fold(name);
        match counts.iter_mut().find(|(known, _, _)| *known == key) {
            Some((_, count, _)) => *count += 1,
            None => counts.push((key, 1, name)),
        }
    }
    let mut best: Option<(usize, &str)> = None;
    for (_, count, name) in &counts {
        if best.is_none_or(|(most, _)| *count > most) {
            best = Some((*count, name));
        }
    }
    match best {
        None => none(false, false),
        Some((_, name)) if is_various(name) => none(true, true),
        Some((count, name)) if counts.len() == 1 || count * 2 > facts.tracks.len() => {
            SearchArtist {
                artist: name,
                various: false,
                per_track: false,
            }
        }
        Some(_) => none(true, true),
    }
}

/// Extract the most common raw digit-only barcode (preserving leading zeros)
/// and raw trimmed catalog number (preserving punctuation) across tracks.
fn raw_barcode_and_catno(facts: &LocalAlbumFacts) -> (Option<String>, Option<String>) {
    fn common(values: impl Iterator<Item = Option<String>>) -> Option<String> {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for value in values.flatten() {
            match counts.iter_mut().find(|(seen, _)| *seen == value) {
                Some((_, count)) => *count += 1,
                None => counts.push((value, 1)),
            }
        }
        counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(value, _)| value)
    }
    let barcode = common(facts.tracks.iter().map(|track| {
        let digits: String = track
            .barcode
            .as_deref()?
            .chars()
            .filter(char::is_ascii_digit)
            .collect();
        (!digits.is_empty()).then_some(digits)
    }));
    let catalog_number = common(facts.tracks.iter().map(|track| {
        let trimmed = track.catalog_number.as_deref()?.trim();
        let lowered = trimmed.to_ascii_lowercase();
        (!trimmed.is_empty() && lowered != "none" && lowered != "[none]")
            .then(|| trimmed.to_owned())
    }));
    (barcode, catalog_number)
}

/// Build targeted release-group search hints for groups exceeding the
/// paginated listing window (300 editions).
fn group_edition_hints(local: &LocalAlbum, facts: &LocalAlbumFacts) -> GroupEditionHints {
    let (barcode, catalog_number) = raw_barcode_and_catno(facts);
    GroupEditionHints {
        barcode,
        catalog_number,
        track_count: (!local.tracks.is_empty()).then_some(local.tracks.len()),
        format: local.hints.media.clone(),
        country: local.hints.country.clone(),
        date: facts.year.map(|year| year.to_string()),
    }
}

/// True for generic track titles that match thousands of unrelated releases.
pub(crate) fn is_generic_track_title(title: &str) -> bool {
    let normalized = title
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        return true;
    }
    if matches!(
        normalized.as_str(),
        "intro"
            | "outro"
            | "interlude"
            | "skit"
            | "untitled"
            | "prelude"
            | "postlude"
            | "overture"
            | "finale"
            | "reprise"
            | "hidden track"
            | "bonus track"
    ) {
        return true;
    }
    if let Some(rest) = normalized.strip_prefix("track ") {
        let rest = rest.trim();
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

/// Pick up to two tracks for Tier 4 recording recall: skip generic titles
/// (and, in per-track mode, placeholder or Various Artists track credits),
/// take the first non-generic track in `(disc_number, track_number)` order,
/// then the longest distinct remaining non-generic track (without brackets).
pub(crate) fn pick_distinctive_tracks(
    tracks: &[LocalTrackFacts],
    per_track: bool,
) -> Vec<(String, &LocalTrackFacts)> {
    let mut cleaned: Vec<(String, &LocalTrackFacts)> = tracks
        .iter()
        .filter(|track| {
            if !per_track {
                return true;
            }
            let own = before_featuring(track.artist_name.trim());
            !is_placeholder(own) && !is_various(own)
        })
        .filter_map(|track| {
            let clean = without_brackets(&track.title);
            (!clean.is_empty()).then_some((clean, track))
        })
        .collect();
    if cleaned.is_empty() {
        return Vec::new();
    }
    fn dedup_take_two(items: Vec<(String, &LocalTrackFacts)>) -> Vec<(String, &LocalTrackFacts)> {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(2);
        for (clean, track) in items {
            if seen.insert(fold(&clean)) {
                out.push((clean, track));
                if out.len() == 2 {
                    break;
                }
            }
        }
        out
    }
    let mut distinctive: Vec<(String, &LocalTrackFacts)> = cleaned
        .iter()
        .filter(|(clean, _)| !is_generic_track_title(clean))
        .cloned()
        .collect();
    if distinctive.is_empty() {
        cleaned.sort_by_key(|(_, track)| (track.disc_number, track.track_number));
        return dedup_take_two(cleaned);
    }
    distinctive.sort_by_key(|(_, track)| (track.disc_number, track.track_number));
    let first = distinctive.remove(0);
    let first_folded = fold(&first.0);
    let mut out = vec![first];
    distinctive.sort_by(|(a_title, a_track), (b_title, b_track)| {
        b_title
            .chars()
            .count()
            .cmp(&a_title.chars().count())
            .then_with(|| {
                (a_track.disc_number, a_track.track_number)
                    .cmp(&(b_track.disc_number, b_track.track_number))
            })
    });
    if let Some(second) = distinctive
        .into_iter()
        .find(|(clean, _)| fold(clean) != first_folded)
    {
        out.push(second);
    }
    out
}

/// The title before a trailing "(...)" or "[...]", when something is left.
fn without_trailing_bracket(title: &str) -> &str {
    let trimmed = title.trim_end();
    let open = match trimmed.chars().last() {
        Some(')') => '(',
        Some(']') => '[',
        _ => return trimmed,
    };
    match trimmed.rfind(open) {
        Some(start) if !trimmed[..start].trim().is_empty() => trimmed[..start].trim_end(),
        _ => trimmed,
    }
}

/// The hits worth a tracklist fetch: big enough to hold the files, best
/// search score first, then the closest track count. When `count_known_groups`
/// is `false` (used for exact barcode/catno fallback), `PER_GROUP` caps only
/// the new hits so earlier text-search releases in the same group do not drop
/// an exact identifier hit.
fn pick_hits<'a>(
    hits: &'a [ReleaseHit],
    local_tracks: usize,
    known: &[Release],
    count_known_groups: bool,
) -> Vec<&'a ReleaseHit> {
    let mut ranked: Vec<&ReleaseHit> = hits
        .iter()
        .filter(|hit| {
            hit.track_count
                .is_none_or(|count| count as usize + 2 >= local_tracks)
        })
        .filter(|hit| !known.iter().any(|release| release.answers_to(&hit.id)))
        .collect();
    ranked.sort_by(|a, b| {
        b.score.cmp(&a.score).then_with(|| {
            let gap = |hit: &ReleaseHit| {
                hit.track_count
                    .map_or(usize::MAX, |count| (count as usize).abs_diff(local_tracks))
            };
            gap(a).cmp(&gap(b))
        })
    });
    let mut per_group: HashMap<&str, usize> = HashMap::new();
    if count_known_groups {
        for release in known {
            *per_group
                .entry(release.release_group_id.as_str())
                .or_default() += 1;
        }
    }
    let mut picked = Vec::new();
    for hit in ranked {
        if picked.len() >= FETCH_LIMIT {
            break;
        }
        let taken = per_group.entry(hit.release_group_id.as_str()).or_default();
        if *taken >= PER_GROUP {
            continue;
        }
        *taken += 1;
        picked.push(hit);
    }
    picked
}

/// Releases most printed tracks point at, most common first.
fn common_releases(heard: &HashMap<String, Vec<String>>, printed: usize) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for releases in heard.values() {
        for release in releases {
            *counts.entry(release.as_str()).or_default() += 1;
        }
    }
    let mut common: Vec<(&str, usize)> = counts
        .into_iter()
        .filter(|(_, count)| *count as f64 > COMMON_RELEASE_SHARE * printed as f64)
        .collect();
    common.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    common
        .into_iter()
        .take(FINGERPRINT_RELEASES)
        .map(|(id, _)| id.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stored match stands in only for a scoring with recall's inputs:
    /// fingerprint support or other aliases would change the score.
    #[test]
    fn scored_matches_are_reused_only_for_the_same_inputs() {
        let release = Release {
            id: "release-1".to_owned(),
            ..Release::default()
        };
        let local = LocalAlbum::default();
        let aliases = HashMap::from([("old".to_owned(), "new".to_owned())]);
        let matched = match_release(&local, &release, &aliases);
        let scored = keyed(
            std::slice::from_ref(&release),
            vec![matched.clone()],
            aliases.clone(),
        );
        let none = HashMap::new();
        let no_aliases = HashMap::new();
        let heard = HashMap::from([("t1".to_owned(), vec!["rec".to_owned()])]);

        assert_eq!(scored.clone().take(&release, &heard, &aliases), None);
        assert_eq!(scored.clone().take(&release, &none, &no_aliases), None);
        assert_eq!(
            scored.clone().take(&release, &none, &aliases),
            Some(matched)
        );
        // Junk symbols stand for no artist; a band's symbols do not.
        assert!(is_placeholder("????"));
        assert!(!is_placeholder("!!!"));
    }

    #[test]
    fn distinctive_tracks_pick_first_non_generic_then_longest() {
        let track = |n: u32, title: &str| LocalTrackFacts {
            local_track_id: format!("t{n}"),
            title: title.to_owned(),
            artist_name: "Artist".to_owned(),
            track_number: n,
            disc_number: 1,
            ..LocalTrackFacts::default()
        };
        let tracks = vec![
            track(1, "Intro"),
            track(2, "Track 02"),
            track(3, "Short"),
            track(4, "The Longest Distinctive Title (Remastered)"),
            track(5, "The Longest Distinctive Title (Live)"),
            track(6, "Another Very Distinctive Track"),
        ];
        let picked = pick_distinctive_tracks(&tracks, false);
        assert_eq!(picked.len(), 2);
        assert_eq!(picked[0].0, "Short");
        assert_eq!(picked[1].0, "Another Very Distinctive Track");

        // All generic falls back to ordered non-empty tracks.
        let generic_only = vec![track(1, "Intro"), track(2, "Outro")];
        let fallback = pick_distinctive_tracks(&generic_only, false);
        assert_eq!(fallback.len(), 2);
        assert_eq!(fallback[0].0, "Intro");

        // In per_track mode, skip placeholder / VA artists before truncating.
        let mut va_track = track(1, "Very Long Compilation Track Without Real Artist");
        va_track.artist_name = "Various Artists".to_owned();
        let mut real_a = track(2, "Real Artist Track One");
        real_a.artist_name = "Artist A".to_owned();
        let mut real_b = track(3, "Real Artist Track Two");
        real_b.artist_name = "Artist B".to_owned();
        let per_track_items = [va_track, real_a, real_b];
        let per_track_picked = pick_distinctive_tracks(&per_track_items, true);
        assert_eq!(per_track_picked.len(), 2);
        assert_eq!(per_track_picked[0].0, "Real Artist Track One");
        assert_eq!(per_track_picked[1].0, "Real Artist Track Two");
    }

    #[test]
    fn recall_query_builders_cover_identifiers_forgiving_and_filtered_group() {
        let id_q =
            super::super::sources::build_identifier_query(Some("0-12345 67890-5"), Some("CAT-001"))
                .expect("identifier query");
        assert!(id_q.contains(r#"barcode:"012345678905""#));
        assert!(id_q.contains(r#"catno:"CAT\-001""#));
        assert_eq!(
            super::super::sources::build_identifier_query(None, Some("[none]")),
            None
        );
        assert_eq!(
            super::super::sources::build_identifier_query(Some("none"), None),
            None
        );
        assert_eq!(
            super::super::sources::build_identifier_query(Some("N/A"), None),
            None
        );
        let upc_q =
            super::super::sources::build_identifier_query(Some("00602478153457"), Some("CAT-001"))
                .expect("upc query");
        assert!(
            upc_q.contains(r#"barcode:"00602478153457""#),
            "leading zeros must be preserved: {upc_q}"
        );
        assert!(upc_q.contains(r#"catno:"CAT\-001""#));

        let facts_with_upc = LocalAlbumFacts {
            local_album_id: "a-upc".to_owned(),
            title: "Album".to_owned(),
            album_artist_name: "Artist".to_owned(),
            tracks: vec![LocalTrackFacts {
                local_track_id: "t1".to_owned(),
                title: "Song".to_owned(),
                artist_name: "Artist".to_owned(),
                barcode: Some("00602478153457".to_owned()),
                catalog_number: Some("CAT-001".to_owned()),
                ..LocalTrackFacts::default()
            }],
            ..LocalAlbumFacts::default()
        };
        let local_upc = local_album(&facts_with_upc, &HashMap::new());
        let hints_upc = group_edition_hints(&local_upc, &facts_with_upc);
        assert_eq!(hints_upc.barcode.as_deref(), Some("00602478153457"));
        assert_eq!(hints_upc.catalog_number.as_deref(), Some("CAT-001"));

        let placeholder_filtered = super::super::sources::build_filtered_group_query(
            "11111111-1111-1111-1111-111111111111",
            &GroupEditionHints {
                barcode: Some("none".to_owned()),
                ..GroupEditionHints::default()
            },
        );
        assert_eq!(placeholder_filtered, None);

        let fuzzy = super::super::sources::build_forgiving_release_query(AlbumQuery {
            title: "Sunflwer",
            artist: "Post Malne",
            track_count: 10,
            various: false,
            words: false,
        })
        .expect("forgiving query");
        assert!(fuzzy.contains("release:"));
        assert!(fuzzy.contains("Sunflwer~"));
        assert!(fuzzy.contains("artist:"));
        let joined = super::super::sources::build_forgiving_release_query(AlbumQuery {
            title: "Single",
            artist: "Artist A x Artist B",
            track_count: 1,
            various: false,
            words: false,
        })
        .expect("forgiving query");
        assert_eq!(joined.matches("artist:").count(), 2, "{joined}");

        let filtered = super::super::sources::build_filtered_group_query(
            "11111111-1111-1111-1111-111111111111",
            &GroupEditionHints {
                barcode: Some("5099902987620".to_owned()),
                catalog_number: Some("EMI 001".to_owned()),
                track_count: Some(12),
                format: Some("CD".to_owned()),
                country: Some("GB".to_owned()),
                date: Some("1997".to_owned()),
            },
        )
        .expect("filtered group query");
        assert!(filtered.starts_with("rgid:11111111-1111-1111-1111-111111111111 AND ("));
        assert!(filtered.contains("tracks:12"));
        assert!(filtered.contains(r#"country:"GB""#));
    }

    #[tokio::test]
    async fn recall_tiers_and_large_group_filter_orchestrate_correctly() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FakeSource {
            id_calls: AtomicUsize,
            album_calls: AtomicUsize,
            forgiving_calls: AtomicUsize,
            recording_calls: AtomicUsize,
            filtered_group_calls: AtomicUsize,
            mode: &'static str,
        }

        impl ReleaseSource for FakeSource {
            fn search<'a>(
                &'a self,
                _title: &'a str,
                _artist: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                Box::pin(async { Ok(Vec::new()) })
            }

            fn search_by_identifiers<'a>(
                &'a self,
                _barcode: Option<&'a str>,
                _catno: Option<&'a str>,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                self.id_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(Vec::new()) })
            }

            fn search_album<'a>(
                &'a self,
                _query: AlbumQuery<'a>,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                self.album_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(Vec::new()) })
            }

            fn search_album_forgiving<'a>(
                &'a self,
                _query: AlbumQuery<'a>,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                self.forgiving_calls.fetch_add(1, Ordering::SeqCst);
                let mode = self.mode;
                Box::pin(async move {
                    if mode == "tier35" {
                        Ok(vec![ReleaseHit {
                            id: "rel-fuzzy".to_owned(),
                            release_group_id: "rg-fuzzy".to_owned(),
                            score: 90,
                            track_count: Some(1),
                            title: "Target Album".to_owned(),
                        }])
                    } else {
                        Ok(Vec::new())
                    }
                })
            }

            fn search_recording<'a>(
                &'a self,
                title: &'a str,
                _artist: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                let call = self.recording_calls.fetch_add(1, Ordering::SeqCst);
                let mode = self.mode;
                let title = title.to_owned();
                Box::pin(async move {
                    if mode == "tier4_noisy" {
                        if call == 0 {
                            // 21 hits triggers second-track probe and intersection ranking.
                            let mut hits: Vec<ReleaseHit> = (0..21)
                                .map(|i| ReleaseHit {
                                    id: format!("noise-{i}"),
                                    release_group_id: format!("rg-noise-{i}"),
                                    score: 80,
                                    track_count: Some(2),
                                    title: String::new(),
                                })
                                .collect();
                            hits[15].id = "shared-rel".to_owned();
                            Ok(hits)
                        } else {
                            assert_ne!(title, "Intro");
                            Ok(vec![ReleaseHit {
                                id: "shared-rel".to_owned(),
                                release_group_id: "rg-shared".to_owned(),
                                score: 95,
                                track_count: Some(2),
                                title: String::new(),
                            }])
                        }
                    } else {
                        Ok(Vec::new())
                    }
                })
            }

            fn search_editions<'a>(
                &'a self,
                query: &'a EditionQuery,
            ) -> futures_util::future::BoxFuture<'a, Result<EditionPage, SourceError>> {
                let offset = query.offset;
                Box::pin(async move {
                    Ok(EditionPage {
                        total: 350,
                        offset: u64::from(offset),
                        items: vec![Edition {
                            release_mbid: format!("page-{offset}"),
                            release_group_mbid: "rg-huge".to_owned(),
                            title: "Huge".to_owned(),
                            artist_name: "Artist".to_owned(),
                            date: None,
                            country: None,
                            status: None,
                            media_formats: Vec::new(),
                            track_count: 1,
                            disc_count: 1,
                            barcode: None,
                            catalogue_number: None,
                            label: None,
                            packaging: None,
                            disambiguation: None,
                            score: 100,
                        }],
                    })
                })
            }

            fn search_group_editions_filtered<'a>(
                &'a self,
                _group: &'a str,
                _hints: &'a GroupEditionHints,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<Edition>, SourceError>>
            {
                self.filtered_group_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    Ok(vec![Edition {
                        release_mbid: "filtered-hit".to_owned(),
                        release_group_mbid: "rg-huge".to_owned(),
                        title: "Huge".to_owned(),
                        artist_name: "Artist".to_owned(),
                        date: None,
                        country: Some("JP".to_owned()),
                        status: None,
                        media_formats: vec!["CD".to_owned()],
                        track_count: 1,
                        disc_count: 1,
                        barcode: Some("123456".to_owned()),
                        catalogue_number: None,
                        label: None,
                        packaging: None,
                        disambiguation: None,
                        score: 100,
                    }])
                })
            }

            fn release<'a>(
                &'a self,
                _mbid: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Option<Release>, SourceError>>
            {
                Box::pin(async { Ok(None) })
            }

            fn canonical_recording<'a>(
                &'a self,
                _mbid: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, SourceError>>
            {
                Box::pin(async { Ok(None) })
            }
        }

        // >300-edition group triggers filtered search and merges deduped result.
        let source = FakeSource {
            id_calls: AtomicUsize::new(0),
            album_calls: AtomicUsize::new(0),
            forgiving_calls: AtomicUsize::new(0),
            recording_calls: AtomicUsize::new(0),
            filtered_group_calls: AtomicUsize::new(0),
            mode: "large",
        };
        let hints = GroupEditionHints {
            country: Some("JP".to_owned()),
            ..GroupEditionHints::default()
        };
        let editions = group_editions_with_hints(&source, "rg-huge", &hints)
            .await
            .expect("group editions");
        assert_eq!(source.filtered_group_calls.load(Ordering::SeqCst), 1);
        assert!(editions.iter().any(|e| e.release_mbid == "filtered-hit"));

        // Tier 3.5 & Tier 4 intersection via Recall::search.
        let db = droppedneedle_kernel::db::Db::scratch("recall-tiers").expect("db");
        let store = Arc::new(SqliteIdentifyStore::new(
            db,
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ));
        let cpu = BlockingPool::new(1);
        struct NoAudio;
        impl FingerprintSource for NoAudio {
            fn identify<'a>(
                &'a self,
                _tracks: &'a [LocalTrackFacts],
                _priority: RequestPriority,
            ) -> futures_util::future::BoxFuture<
                'a,
                Result<
                    super::super::sources::AudioMatches,
                    super::super::sources::AcoustIdUnavailable,
                >,
            > {
                Box::pin(async { Ok(super::super::sources::AudioMatches::default()) })
            }
        }

        let fuzzy_src = FakeSource {
            id_calls: AtomicUsize::new(0),
            album_calls: AtomicUsize::new(0),
            forgiving_calls: AtomicUsize::new(0),
            recording_calls: AtomicUsize::new(0),
            filtered_group_calls: AtomicUsize::new(0),
            mode: "tier35",
        };
        let recall_fuzzy = Recall {
            album: "a1",
            releases: &fuzzy_src,
            store: &store,
            audio: &NoAudio,
            cpu: &cpu,
            priority: RequestPriority::BackgroundSync,
            refused: Mutex::new(HashSet::new()),
        };
        let facts = LocalAlbumFacts {
            local_album_id: "a1".to_owned(),
            title: "Targt Album".to_owned(),
            album_artist_name: "Artist".to_owned(),
            tracks: vec![
                LocalTrackFacts {
                    local_track_id: "t1".to_owned(),
                    title: "Intro".to_owned(),
                    artist_name: "Artist".to_owned(),
                    track_number: 1,
                    disc_number: 1,
                    ..LocalTrackFacts::default()
                },
                LocalTrackFacts {
                    local_track_id: "t2".to_owned(),
                    title: "Very Distinctive Track One".to_owned(),
                    artist_name: "Artist".to_owned(),
                    track_number: 2,
                    disc_number: 1,
                    ..LocalTrackFacts::default()
                },
                LocalTrackFacts {
                    local_track_id: "t3".to_owned(),
                    title: "Second Distinctive Track Title".to_owned(),
                    artist_name: "Artist".to_owned(),
                    track_number: 3,
                    disc_number: 1,
                    ..LocalTrackFacts::default()
                },
            ],
            ..LocalAlbumFacts::default()
        };
        let fuzzy_hits = recall_fuzzy.search(&facts, 3).await.expect("fuzzy search");
        assert_eq!(fuzzy_src.forgiving_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fuzzy_src.recording_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fuzzy_hits[0].id, "rel-fuzzy");

        let tier4_src = FakeSource {
            id_calls: AtomicUsize::new(0),
            album_calls: AtomicUsize::new(0),
            forgiving_calls: AtomicUsize::new(0),
            recording_calls: AtomicUsize::new(0),
            filtered_group_calls: AtomicUsize::new(0),
            mode: "tier4_noisy",
        };
        let recall_t4 = Recall {
            album: "a1",
            releases: &tier4_src,
            store: &store,
            audio: &NoAudio,
            cpu: &cpu,
            priority: RequestPriority::BackgroundSync,
            refused: Mutex::new(HashSet::new()),
        };
        let t4_hits = recall_t4.search(&facts, 3).await.expect("tier4 search");
        assert_eq!(tier4_src.recording_calls.load(Ordering::SeqCst), 2);
        assert_eq!(t4_hits[0].id, "shared-rel", "intersection ranks first");
    }

    #[tokio::test]
    async fn identifier_fallback_skips_strong_match_resolves_aliases_and_ignores_text_per_group_cap()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::matching::{CreditedArtist, ReleaseMedium, ReleaseTrack};

        const OLD_REC: &str = "11111111-1111-4111-8111-111111111111";
        const NEW_REC: &str = "22222222-2222-4222-8222-222222222222";

        fn make_release(
            id: &str,
            group: &str,
            album_title: &str,
            track_title: &str,
            recording_id: &str,
            length_ms: u64,
        ) -> Release {
            Release {
                id: id.to_owned(),
                release_group_id: group.to_owned(),
                title: album_title.to_owned(),
                artists: vec![CreditedArtist {
                    id: "art-1".to_owned(),
                    name: "Exact Artist".to_owned(),
                    ..CreditedArtist::default()
                }],
                status: Some("Official".to_owned()),
                media: vec![ReleaseMedium {
                    position: 1,
                    format: Some("CD".to_owned()),
                    title: None,
                    track_count: 1,
                }],
                tracks: vec![ReleaseTrack {
                    id: format!("trk-{id}"),
                    recording_id: recording_id.to_owned(),
                    title: track_title.to_owned(),
                    artists: vec![CreditedArtist {
                        id: "art-1".to_owned(),
                        name: "Exact Artist".to_owned(),
                        ..CreditedArtist::default()
                    }],
                    disc: 1,
                    position: 1,
                    absolute_position: 1,
                    length_ms: Some(length_ms),
                    ..ReleaseTrack::default()
                }],
                ..Release::default()
            }
        }

        struct FallbackSource {
            text_hits: Vec<ReleaseHit>,
            id_hits: Vec<ReleaseHit>,
            releases: HashMap<String, Release>,
            aliases: HashMap<String, String>,
            id_calls: AtomicUsize,
            canonical_calls: AtomicUsize,
        }

        impl ReleaseSource for FallbackSource {
            fn search<'a>(
                &'a self,
                _title: &'a str,
                _artist: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                let hits = self.text_hits.clone();
                Box::pin(async move { Ok(hits) })
            }

            fn search_by_identifiers<'a>(
                &'a self,
                _barcode: Option<&'a str>,
                _catno: Option<&'a str>,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                self.id_calls.fetch_add(1, Ordering::SeqCst);
                let hits = self.id_hits.clone();
                Box::pin(async move { Ok(hits) })
            }

            fn search_album<'a>(
                &'a self,
                _query: AlbumQuery<'a>,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                let hits = self.text_hits.clone();
                Box::pin(async move { Ok(hits) })
            }

            fn search_recording<'a>(
                &'a self,
                _title: &'a str,
                _artist: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                Box::pin(async { Ok(Vec::new()) })
            }

            fn search_editions<'a>(
                &'a self,
                _query: &'a EditionQuery,
            ) -> futures_util::future::BoxFuture<'a, Result<EditionPage, SourceError>> {
                Box::pin(async {
                    Ok(EditionPage {
                        total: 0,
                        offset: 0,
                        items: Vec::new(),
                    })
                })
            }

            fn release<'a>(
                &'a self,
                mbid: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Option<Release>, SourceError>>
            {
                let found = self.releases.get(mbid).cloned();
                Box::pin(async move { Ok(found) })
            }

            fn canonical_recording<'a>(
                &'a self,
                mbid: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, SourceError>>
            {
                self.canonical_calls.fetch_add(1, Ordering::SeqCst);
                let found = self.aliases.get(mbid).cloned();
                Box::pin(async move { Ok(found) })
            }
        }

        struct NoAudio;
        impl FingerprintSource for NoAudio {
            fn identify<'a>(
                &'a self,
                _tracks: &'a [LocalTrackFacts],
                _priority: RequestPriority,
            ) -> futures_util::future::BoxFuture<
                'a,
                Result<
                    super::super::sources::AudioMatches,
                    super::super::sources::AcoustIdUnavailable,
                >,
            > {
                Box::pin(async { Ok(super::super::sources::AudioMatches::default()) })
            }
        }

        let db = droppedneedle_kernel::db::Db::scratch("recall-id-fallback").expect("db");
        let store = Arc::new(SqliteIdentifyStore::new(
            db,
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ));
        let cpu = BlockingPool::new(1);

        let facts_with_barcode = |recording_mbid: Option<&str>| LocalAlbumFacts {
            local_album_id: "alb-1".to_owned(),
            title: "Exact Album".to_owned(),
            album_artist_name: "Exact Artist".to_owned(),
            tracks: vec![LocalTrackFacts {
                local_track_id: "t1".to_owned(),
                title: "Exact Song".to_owned(),
                artist_name: "Exact Artist".to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(240),
                duration_exact: Some(240.0),
                duration_measured: true,
                recording_mbid: recording_mbid.map(str::to_owned),
                barcode: Some("012345678905".to_owned()),
                ..LocalTrackFacts::default()
            }],
            ..LocalAlbumFacts::default()
        };

        // 1. A strong title/artist match skips search_by_identifiers completely.
        let strong_rel = make_release(
            "rel-strong",
            "rg-strong",
            "Exact Album",
            "Exact Song",
            NEW_REC,
            240_000,
        );
        let strong_src = FallbackSource {
            text_hits: vec![ReleaseHit {
                id: "rel-strong".to_owned(),
                release_group_id: "rg-strong".to_owned(),
                score: 100,
                track_count: Some(1),
                title: "Exact Album".to_owned(),
            }],
            id_hits: Vec::new(),
            releases: HashMap::from([("rel-strong".to_owned(), strong_rel)]),
            aliases: HashMap::new(),
            id_calls: AtomicUsize::new(0),
            canonical_calls: AtomicUsize::new(0),
        };
        let recall_strong = Recall {
            album: "alb-strong",
            releases: &strong_src,
            store: &store,
            audio: &NoAudio,
            cpu: &cpu,
            priority: RequestPriority::BackgroundSync,
            refused: Mutex::new(HashSet::new()),
        };
        let strong_out = recall_strong
            .recall(&facts_with_barcode(None), None)
            .await
            .expect("strong recall");
        assert_eq!(
            strong_src.id_calls.load(Ordering::SeqCst),
            0,
            "strong text match must skip barcode/catno lookup"
        );
        assert_eq!(strong_out.result.releases.len(), 1);

        // 2. When text search finds nothing, identifier fallback runs, resolves
        //    merged recording aliases against the newly fetched release, and
        //    re-scores it without a Recording conflict.
        let fallback_rel = make_release(
            "rel-id-only",
            "rg-id-only",
            "Exact Album",
            "Exact Song",
            NEW_REC,
            240_000,
        );
        let empty_text_src = FallbackSource {
            text_hits: Vec::new(),
            id_hits: vec![ReleaseHit {
                id: "rel-id-only".to_owned(),
                release_group_id: "rg-id-only".to_owned(),
                score: 100,
                track_count: Some(1),
                title: "Exact Album".to_owned(),
            }],
            releases: HashMap::from([("rel-id-only".to_owned(), fallback_rel.clone())]),
            aliases: HashMap::from([(OLD_REC.to_owned(), NEW_REC.to_owned())]),
            id_calls: AtomicUsize::new(0),
            canonical_calls: AtomicUsize::new(0),
        };
        let recall_empty = Recall {
            album: "alb-empty-text",
            releases: &empty_text_src,
            store: &store,
            audio: &NoAudio,
            cpu: &cpu,
            priority: RequestPriority::BackgroundSync,
            refused: Mutex::new(HashSet::new()),
        };
        let mut empty_out = recall_empty
            .recall(&facts_with_barcode(Some(OLD_REC)), None)
            .await
            .expect("fallback recall");
        assert_eq!(empty_text_src.id_calls.load(Ordering::SeqCst), 1);
        assert_eq!(empty_text_src.canonical_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            empty_out
                .result
                .recording_aliases
                .get(OLD_REC)
                .map(String::as_str),
            Some(NEW_REC),
            "merged recording alias must be resolved for identifier-fallback release"
        );
        let fallback_match = empty_out
            .scored
            .take(
                &fallback_rel,
                &empty_out.result.fingerprint_support,
                &empty_out.result.recording_aliases,
            )
            .expect("identifier-fallback release scored with resolved aliases");
        assert!(
            fallback_match.conflicts.is_empty(),
            "resolved alias must clear Recording conflict on identifier-fallback release: {:?}",
            fallback_match.conflicts
        );

        // 3. When earlier text search already loaded >= PER_GROUP (3) weak
        //    releases in group `rg-same`, an exact barcode/catno hit in
        //    `rg-same` is still fetched and scored (not dropped by PER_GROUP),
        //    and already-checked aliases are not re-queried.
        let mut group_releases = HashMap::new();
        let mut weak_hits = Vec::new();
        for idx in 1..=PER_GROUP {
            let id = format!("rel-weak-{idx}");
            weak_hits.push(ReleaseHit {
                id: id.clone(),
                release_group_id: "rg-same".to_owned(),
                score: 90,
                track_count: Some(1),
                title: "Exact Album".to_owned(),
            });
            // Different track title & duration so text candidates fail STRONG.
            group_releases.insert(
                id.clone(),
                make_release(
                    &id,
                    "rg-same",
                    "Exact Album",
                    "Completely Different Track",
                    "33333333-3333-4333-8333-333333333333",
                    480_000,
                ),
            );
        }
        let exact_id_rel = make_release(
            "rel-exact-barcode",
            "rg-same",
            "Exact Album",
            "Exact Song",
            NEW_REC,
            240_000,
        );
        group_releases.insert("rel-exact-barcode".to_owned(), exact_id_rel.clone());
        let saturated_src = FallbackSource {
            text_hits: weak_hits,
            id_hits: vec![ReleaseHit {
                id: "rel-exact-barcode".to_owned(),
                release_group_id: "rg-same".to_owned(),
                score: 100,
                track_count: Some(1),
                title: "Exact Album".to_owned(),
            }],
            releases: group_releases,
            aliases: HashMap::from([(OLD_REC.to_owned(), NEW_REC.to_owned())]),
            id_calls: AtomicUsize::new(0),
            canonical_calls: AtomicUsize::new(0),
        };
        let recall_sat = Recall {
            album: "alb-saturated",
            releases: &saturated_src,
            store: &store,
            audio: &NoAudio,
            cpu: &cpu,
            priority: RequestPriority::BackgroundSync,
            refused: Mutex::new(HashSet::new()),
        };
        let mut sat_out = recall_sat
            .recall(&facts_with_barcode(Some(OLD_REC)), None)
            .await
            .expect("saturated group recall");
        assert_eq!(saturated_src.id_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            saturated_src.canonical_calls.load(Ordering::SeqCst),
            1,
            "already-resolved alias must not be queried twice"
        );
        assert!(
            sat_out
                .result
                .releases
                .iter()
                .any(|release| release.id == "rel-exact-barcode"),
            "exact barcode hit in already-saturated group must not be dropped by PER_GROUP"
        );
        let exact_match = sat_out
            .scored
            .take(
                &exact_id_rel,
                &sat_out.result.fingerprint_support,
                &sat_out.result.recording_aliases,
            )
            .expect("barcode hit scored");
        assert!(
            exact_match.conflicts.is_empty(),
            "barcode hit scored cleanly with resolved alias: {:?}",
            exact_match.conflicts
        );
    }
}
