//! ListenBrainz wire specifications, classification hooks, domain DTOs, and cache keys.

use std::time::Duration;

use crate::cache::{CacheKey, Source};
use crate::error::{ProviderError, retry_delay_from_headers};
use crate::executor::{Answer, Backoff, Reply, Spec, standard_classify};

use super::client::export_pending;
use super::history::HistoryListen;
use super::models::{ExportAnswer, ExportStatus};

/// Default API host.
pub const DEFAULT_BASE_URL: &str = "https://api.listenbrainz.org";
/// The labs host, which serves the scored similar-artist lists.
pub const LABS_BASE_URL: &str = "https://labs.api.listenbrainz.org";
/// The labs dataset similar artists are read from: co-listening within
/// listening sessions. ListenBrainz may retire a dataset; asked for one it
/// no longer has, labs answers 400 (see [`LABS_SPEC`]).
pub const SIMILAR_ARTISTS_ALGORITHM: &str =
    "session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30";
/// Local ceiling on artist ids per popularity POST: a local bound, not an
/// upstream limit.
pub const ARTIST_POPULARITY_BATCH: usize = 500;
/// Most release-group ids per popularity POST: the size recorded, 347 ids
/// answered in one call (tests/fixtures/listenbrainz/
/// popularity_release_group_radiohead_post.json, 2026-11-22). ListenBrainz
/// publishes no limit; raise it only after recording a larger call.
pub const RELEASE_GROUP_POPULARITY_BATCH: usize = 347;
/// Most recording ids per popularity POST. No recording call has been
/// recorded yet, so this reuses the size recorded for the release-group
/// popularity POST; raise it only after recording a larger recording call.
pub const RECORDING_POPULARITY_BATCH: usize = RELEASE_GROUP_POPULARITY_BATCH;
/// Local ceiling on release-group ids per metadata GET: a local safety
/// bound, not an upstream limit.
pub const RELEASE_GROUP_BATCH: usize = 25;
/// Local ceiling on recording ids per metadata POST. ListenBrainz takes
/// `MAX_ITEMS_PER_GET` ids a call, 1,000 (its API docs, "Metadata" and the
/// constants under "Core", read 2026-12-13); 300 is one Weekly Mix's lookup.
pub const RECORDING_BATCH: usize = 300;
/// Local ceiling on ids per genre-batch call.
pub const MAX_GENRE_IDS: usize = 500;
/// The provider name errors carry, and the ListenBrainz rate row.
pub const SOURCE: &str = "listenbrainz";
/// The provider name and health key of labs reads, so a labs failure never
/// counts against ListenBrainz's own service health. Labs paces on the
/// [`SOURCE`] row and shares its rests.
pub const LABS_SOURCE: &str = "listenbrainz-labs";
/// How long labs reads rest after a failed one. Labs shares the
/// `listenbrainz` row's run of failures and rests the row after five in a
/// row, so one failure stops every caller's labs reads for a while.
pub const LABS_REST: Duration = Duration::from_secs(10 * 60);
/// How long they rest once labs says it no longer offers the dataset.
pub const LABS_RETIRED_REST: Duration = Duration::from_secs(3_600);
/// How long ListenBrainz rests after it answered with a web page. The page
/// names no wait and came and went within minutes (seen 2026-12-13), so this
/// is our own pick. A minute is past the 30 seconds one background call
/// may take, so no call asks twice, and the row then sends at most one
/// request a minute while the page is up; asking again soon after it clears
/// works, since a background call waits the rest of the minute out.
const WEB_PAGE_REST: Duration = Duration::from_secs(60);
/// Largest labs answer read: a list holds at most 100 rows, 21 KB for
/// Radiohead (recorded 2026-11-22).
const MAX_LABS_BODY_BYTES: usize = 1024 * 1024;
/// Largest ListenBrainz answer read.
// The popularity lists take no limit: Radiohead's top recordings are 1.5 MB
// (recorded 2026-11-02). An answer over the cap fails and is asked for again.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// The [`ProviderError::Invalid`] reason when the API root is not a usable
/// URL, so a caller can tell it from a token that cannot be sent.
pub const UNUSABLE_ADDRESS: &str = "the ListenBrainz address is not usable";
/// The [`ProviderError::Invalid`] reason when the labs root is not a
/// usable URL.
pub const UNUSABLE_LABS_ADDRESS: &str = "the ListenBrainz labs address is not usable";

/// ListenBrainz on the wire. Popularity switched off for load is
/// [`ProviderError::Disabled`]; a read sent without a token to an endpoint
/// that needs one is [`ProviderError::NotConfigured`], never an outage;
/// a 429 waits for `X-RateLimit-Reset-In`, else `Retry-After`, and never
/// more than an hour. The rate-limit headers are described at
/// https://listenbrainz.readthedocs.io/en/latest/users/api/index.html (read
/// 2026-10-18). A 429 with neither comes from the MetaBrainz gateway in
/// front of the service (seen 2026-10-20: an HTML 429 from openresty with
/// `x-mb-gateway`, for every read from one address), which does not clear
/// in seconds: it rests the bucket from a minute, doubling while they keep
/// coming, up to fifteen minutes.
///
/// Since 2026-11 the service at times answers 200 with a web page that a
/// browser must pass ("Verifying your browser") in place of JSON, with or
/// without a token. Nothing was read or taken, so it is
/// [`ProviderError::Unavailable`] for [`WEB_PAGE_REST`], never an answer. The
/// API words its own refusals in JSON (listenbrainz-server
/// `webserver/errors.py`, read 2026-12-13), so a 4xx that is a web page says
/// nothing about the token or the listen and is read the same way.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Exponential {
        base: Duration::from_secs(60),
        max: Duration::from_secs(15 * 60),
    },
    retry_after_cap: Duration::from_secs(3600),
    classify,
};

/// The labs host on the wire: the ListenBrainz rules, under its own name
/// and health key. A 400 that names the `algorithm` field is a dataset
/// labs no longer offers, [`ProviderError::Disabled`], never "no similar
/// artists": asked for a made-up name on 2026-11-22, labs answered 400
/// with an HTML page listing the datasets it has
/// (tests/fixtures/listenbrainz/labs_unknown_algorithm.html).
pub static LABS_SPEC: Spec = Spec {
    source: LABS_SOURCE,
    health_key: LABS_SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_LABS_BODY_BYTES,
    retry_after_default: Backoff::Exponential {
        base: Duration::from_secs(60),
        max: Duration::from_secs(15 * 60),
    },
    retry_after_cap: Duration::from_secs(3600),
    classify: classify_labs,
};

/// The ListenBrainz hook over the standard rules.
fn classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    classify_as(SOURCE, answer)
}

/// The labs hook: a dataset labs no longer offers, else the ListenBrainz
/// rules.
fn classify_labs(answer: &Answer<'_>) -> Result<(), ProviderError> {
    let reply = answer.reply;
    if reply.status() == 400 && String::from_utf8_lossy(reply.bytes()).contains("algorithm") {
        tracing::warn!(
            algorithm = SIMILAR_ARTISTS_ALGORITHM,
            "ListenBrainz labs no longer offers this similar-artists dataset"
        );
        return Err(ProviderError::Disabled {
            provider: LABS_SOURCE,
            message: "ListenBrainz labs no longer offers this similar-artists dataset".to_owned(),
        });
    }
    classify_as(LABS_SOURCE, answer)
}

/// The ListenBrainz rules, with errors naming `provider`.
fn classify_as(provider: &'static str, answer: &Answer<'_>) -> Result<(), ProviderError> {
    let reply = answer.reply;
    let status = reply.status();
    // Passed back: the caller of the export request reads it.
    if export_pending(reply) {
        return Ok(());
    }
    // Labs words its own 400 as a web page.
    let refused = provider == SOURCE && (400..500).contains(&status) && status != 429;
    if reply.is_web_page() && ((200..300).contains(&status) || refused) {
        tracing::info!(
            provider,
            "ListenBrainz answered with a web page, not the API's answer"
        );
        return Err(ProviderError::Unavailable {
            provider,
            retry_after: Some(WEB_PAGE_REST),
        });
    }
    if status == 500 && String::from_utf8_lossy(reply.bytes()).contains("currently disabled") {
        return Err(ProviderError::Disabled {
            provider,
            message: format!("ListenBrainz switched this endpoint off upstream ({status})"),
        });
    }
    if status == 401 && wants_token(&String::from_utf8_lossy(reply.bytes())) {
        return Err(needs_account_at(provider));
    }
    if status == 429 {
        return Err(ProviderError::RateLimited {
            provider,
            retry_after: reset_in(reply, answer.now_unix).or_else(|| answer.retry_after()),
        });
    }
    // A refusal that also spends the window goes back to `send`, which
    // rests the bucket and then reads it as the refusal it is.
    if (400..500).contains(&status) && window_spent(reply).is_some() {
        return Ok(());
    }
    standard_classify(answer)
}

/// The wait an answer names when it says the rate window is spent
/// (`X-RateLimit-Remaining: 0` with a positive `X-RateLimit-Reset-In`).
pub(super) fn window_spent(reply: &Reply) -> Option<Duration> {
    if reply.header("x-ratelimit-remaining").map(str::trim) != Some("0") {
        return None;
    }
    reply
        .header("x-ratelimit-reset-in")
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
}

/// Whether a 401 asks for a token rather than refusing one. ListenBrainz
/// answers an anonymous read of an artist's top release groups or top
/// recordings this way, while the release-group popularity POST still
/// answers one (probed 2026-11-13: "Due to bad actors and AI
/// scrapers causing undue traffic on our sites, you need to provide an Auth
/// token for this endpoint."), so those two reads are never sent without a
/// token. Any other 401 is a refused token.
fn wants_token(body: &str) -> bool {
    body.contains("provide an Auth token") || body.contains("AI scrapers")
}

/// A read ListenBrainz answers only with a token, asked without one.
fn needs_account() -> ProviderError {
    needs_account_at(SOURCE)
}

/// [`needs_account`] naming `provider`.
fn needs_account_at(provider: &'static str) -> ProviderError {
    ProviderError::NotConfigured {
        provider,
        message: "ListenBrainz answers this read only with an account".to_owned(),
    }
}

/// `creds` when they carry a token, else [`needs_account`]: for the reads
/// ListenBrainz refuses without one, which are then not sent.
pub(super) fn with_token(
    creds: &ListenBrainzCredentials,
) -> Result<&ListenBrainzCredentials, ProviderError> {
    if creds
        .user_token
        .as_deref()
        .is_some_and(|token| !token.is_empty())
    {
        Ok(creds)
    } else {
        Err(needs_account())
    }
}

/// The positive `X-RateLimit-Reset-In` wait in seconds, read by the shared
/// delta-seconds parser.
fn reset_in(reply: &Reply, now_unix: i64) -> Option<Duration> {
    let value = reply.header("x-ratelimit-reset-in")?;
    retry_delay_from_headers([("ratelimit-reset", value)], now_unix).filter(|wait| !wait.is_zero())
}

/// One user's ListenBrainz identity. The username scopes reads; the token
/// authenticates them. Both are optional because the metadata reads need no
/// token, while submissions and validation do. Its debug form never shows
/// the token.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ListenBrainzCredentials {
    /// ListenBrainz username.
    pub username: Option<String>,
    /// User token, sent as `Authorization: Token <token>`.
    pub user_token: Option<String>,
}

impl std::fmt::Debug for ListenBrainzCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListenBrainzCredentials")
            .field("username", &self.username)
            .field(
                "user_token",
                &self.user_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// The most listens one listens read may ask for: the documented maximum.
pub const MAX_LISTENS_PAGE: u32 = 1000;

/// One page of a person's listens after a time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListensPage {
    /// The listens that passed the checks.
    pub listens: Vec<HistoryListen>,
    /// How many items the page held, listens or not: a page as long as
    /// asked for may have more after it.
    pub read: usize,
    /// The newest listen time on the page, unix seconds, whether or not
    /// that listen passed the checks.
    pub newest_at: Option<i64>,
    /// How many items were not kept: not a listen, or failing its checks.
    pub skipped: usize,
}

/// What asking for an export did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskedExport {
    /// This export was asked for.
    Asked(ListenBrainzExport),
    /// The account's one pending export already waits.
    AlreadyPending,
}

/// One export of a person's ListenBrainz data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenBrainzExport {
    /// Its id.
    pub id: i64,
    /// What it exports: `export_all_user_data`, the only kind there is.
    pub kind: Option<String>,
    /// Where it stands.
    pub status: ExportStatus,
    /// When it was asked for, unix seconds; `None` when the time does not
    /// read.
    pub created_at: Option<i64>,
    /// Until when a completed one can be downloaded, unix seconds.
    pub available_until: Option<i64>,
    /// The first listen time asked for, unix seconds; `None` for the start
    /// of the history.
    pub start_time: Option<i64>,
    /// The last listen time asked for; `None` for the end of the history.
    pub end_time: Option<i64>,
}

impl From<ExportAnswer> for ListenBrainzExport {
    fn from(answer: ExportAnswer) -> Self {
        Self {
            id: answer.export_id,
            kind: answer.kind,
            status: answer.status,
            created_at: answer.created.as_deref().and_then(iso_seconds),
            available_until: answer.available_until.as_deref().and_then(iso_seconds),
            start_time: answer.start_time,
            end_time: answer.end_time,
        }
    }
}

/// An ISO 8601 time with an offset, as ListenBrainz writes it, in unix
/// seconds.
pub(super) fn iso_seconds(text: &str) -> Option<i64> {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(time::OffsetDateTime::unix_timestamp)
}

/// A genre tag on a release group. Curated genre entries carry
/// `genre_mbid`; ordinary folksonomy entries omit it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GenreTag {
    /// Tag text (never blank).
    pub tag: String,
    /// Tag count.
    pub count: i64,
    /// Curated genre MBID, when the entry is a curated genre.
    pub genre_mbid: Option<String>,
}

/// Release-group metadata: the tags of the group and of its artists.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ReleaseGroupMetadata {
    /// Artist tags.
    pub artist_tags: Vec<GenreTag>,
    /// Release-group tags.
    pub release_group_tags: Vec<GenreTag>,
}

/// One top release-group row behind an artist popularity sum. The MBID is
/// identity; a row without a whole-number count is skipped (zero is a real
/// count); the display names are empty when the wire omits them, and the
/// other fields are `None` when it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopReleaseGroup {
    /// Release-group MBID.
    pub release_group_mbid: String,
    /// Release-group title, empty when the wire omits it.
    pub name: String,
    /// Credited artist name, empty when the wire omits it.
    pub artist_name: String,
    /// Total listen count.
    pub listen_count: i64,
    /// Distinct listeners.
    pub listeners: Option<i64>,
    /// MusicBrainz primary type, as sent (`Album`, `EP`, `Single`, ...).
    pub primary_type: Option<String>,
    /// First release date, as sent.
    pub first_release_date: Option<String>,
    /// MBIDs of the credited artists, in credit order; `None` when the
    /// wire names none.
    pub credited_artist_mbids: Option<Vec<String>>,
}

/// One of an artist's most played recordings.
/// The display fields tolerate absence; a row without a usable title is
/// skipped rather than shown as "Unknown".
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TopRecording {
    /// Recording title.
    pub title: String,
    /// Credited artist name.
    pub artist_name: String,
    /// Total listen count.
    pub listen_count: i64,
    /// Recording MBID, when the row has one.
    pub recording_mbid: Option<String>,
    /// Release the listens point at, when known.
    pub release_name: Option<String>,
    /// That release's MBID, when known.
    pub release_mbid: Option<String>,
}

/// One similar artist as the Weekly Mix reads it: its MBID, name and
/// total listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimilarArtist {
    /// Artist MBID.
    pub artist_mbid: String,
    /// Artist name, empty when ListenBrainz names none.
    pub artist_name: String,
    /// The artist's total listens, 0 when not counted.
    pub listen_count: i64,
}

/// One artist from the labs similar-artists list: how often its listening
/// shares a session with the asked artist's. The score is co-listening, not
/// fame divided out; callers weigh it against listener counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoredSimilarArtist {
    /// Artist MBID.
    pub artist_mbid: String,
    /// Artist name, when the row carries one.
    pub name: Option<String>,
    /// Co-listening score, highest first as answered.
    pub score: i64,
    /// The artist the score is measured from, when the row names one; null
    /// on some rows of earlier reads.
    pub reference_mbid: Option<String>,
}

/// One artist's popularity across ListenBrainz. Both counts are `None`
/// when ListenBrainz has none, as for an id it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ArtistPopularity {
    /// Total listens.
    pub listen_count: Option<i64>,
    /// Distinct listeners.
    pub listeners: Option<i64>,
}

/// One recording's public counts, kept under [`recording_counts_key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecordingCounts {
    /// Plays.
    pub listens: u64,
    /// Distinct listeners behind them; 0 when ListenBrainz gives none.
    pub listeners: u64,
}

/// The cache key of one recording's counts, read by search and album pages.
#[must_use]
pub fn recording_counts_key(recording_mbid: &str) -> CacheKey {
    CacheKey::new(
        Source::ListenBrainz,
        &["recording_counts", &recording_mbid.trim().to_lowercase()],
    )
}

/// One release group's popularity across ListenBrainz. Both counts are
/// `None` when ListenBrainz has none, as for an id it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReleaseGroupCounts {
    /// Total listens.
    pub listen_count: Option<i64>,
    /// Distinct listeners.
    pub listeners: Option<i64>,
}

/// The cache key of one recording's release group.
#[must_use]
pub fn recording_group_key(recording_mbid: &str) -> CacheKey {
    CacheKey::new(
        Source::ListenBrainz,
        &["recording_group", &recording_mbid.trim().to_lowercase()],
    )
}

/// The cache key of one artist's top recordings list, shared by catalog
/// top-songs, top-albums fallbacks, and weekly mix top-ups.
#[must_use]
pub fn artist_top_recordings_key(artist_mbid: &str) -> CacheKey {
    CacheKey::new(
        Source::ListenBrainz,
        &["artist_top_recordings", &artist_mbid.trim().to_lowercase()],
    )
}

/// The cache key of one release group's genre tags.
#[must_use]
pub fn release_group_genres_key(release_group_mbid: &str) -> CacheKey {
    CacheKey::new(
        Source::ListenBrainz,
        &[
            "release_group_genres",
            &release_group_mbid.trim().to_lowercase(),
        ],
    )
}
