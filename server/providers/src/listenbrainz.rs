//! ListenBrainz client.
//!
//! The core reads (listens, recording and release-group metadata,
//! popularity), the credential check behind Settings and account
//! linking, and listen submission for scrobble forwarding. The wire shapes
//! are in [`models`], each noting what it was checked against.
//!
//! Every request goes through the one ListenBrainz [`Executor`], which
//! paces at the `listenbrainz` row of the rate table: reads and scrobble
//! forwarding share that bucket, so one install never sends more than one
//! request a second. The labs host's scored similar-artist lists go
//! through an executor of their own on that same row, and never carry a
//! token. Each call names its priority.
//!
//! Every call sends `Accept: application/json`, plus
//! `Authorization: Token <token>` whenever a token is given, and every
//! token is header-safety checked before it goes near the wire.
//! A token that fails the check is
//! refused before sending.
//!
//! Failures are typed [`ProviderError`]s. A 204 (ListenBrainz is still
//! computing) reads as an empty result; a body that does not decode is a
//! [`ProviderError::Payload`], so a changed answer never reads as "zero
//! listens".

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::RequestPriority;
use crate::cache::{CacheKey, Fetched, Policy, ProviderCacheStore, Source};
use crate::client::header_safe_token;
use crate::degradation::{IntegrationStatus, record_current};
use crate::error::{PayloadKind, ProviderError, TransportKind, retry_delay_from_headers};
use crate::executor::{
    Answer, Backoff, DownloadError, Executor, Reply, Request, Spec, USER_COOLDOWN_WAIT, Url,
    standard_classify,
};

use self::history::HistoryListen;
pub use self::models::ExportStatus;
use self::models::{
    ArtistPopularityAnswer, ExportAnswer, ExportListAnswer, ListenCountAnswer, ListensPageAnswer,
    ListensPageItem, RecordingPopularityAnswer, ReleaseGroupEntry, ReleaseGroupMetadataAnswer,
    ReleaseGroupPopularityAnswer, ScoredSimilarArtistsAnswer, SubmitAnswer, SubmitStatus, TagItem,
    TopRecordingRow, TopRecordingsAnswer, TopReleaseGroupRow, TopReleaseGroupsAnswer,
    ValidateTokenAnswer,
};

pub mod history;
pub mod models;
pub mod playlists;
pub mod stats;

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
fn window_spent(reply: &Reply) -> Option<Duration> {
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
fn with_token(creds: &ListenBrainzCredentials) -> Result<&ListenBrainzCredentials, ProviderError> {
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
fn iso_seconds(text: &str) -> Option<i64> {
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

/// ListenBrainz client over the ListenBrainz executor, and the labs
/// executor beside it. Built once with the providers; every call names its
/// priority. Clones share the labs rest.
#[derive(Debug, Clone)]
pub struct ListenBrainzClient {
    executor: Executor,
    base: Option<Url>,
    labs: Executor,
    labs_base: Option<Url>,
    /// Until when labs reads rest after a failed one, in milliseconds.
    labs_rests_until: Arc<Mutex<Option<i64>>>,
}

impl ListenBrainzClient {
    /// The client sending through `executor` to the API root at `base_url`,
    /// and through `labs` to the labs root at `labs_url`.
    #[must_use]
    pub fn new(executor: Executor, base_url: &str, labs: Executor, labs_url: &str) -> Self {
        let base = web_root(base_url);
        if base.is_none() {
            tracing::error!("the ListenBrainz address is not an http or https URL");
        }
        let labs_base = web_root(labs_url);
        if labs_base.is_none() {
            tracing::error!("the ListenBrainz labs address is not an http or https URL");
        }
        Self {
            executor,
            base,
            labs,
            labs_base,
            labs_rests_until: Arc::default(),
        }
    }

    /// The executor every ListenBrainz request goes through.
    #[must_use]
    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    /// The listens of `username` after `min_ts` (unix seconds, not
    /// including it), at most `count` of them and never more than
    /// [`MAX_LISTENS_PAGE`]: the oldest ones after it, answered newest
    /// first (`GET /1/user/{user}/listens` with `min_ts`). Each is checked
    /// as an export line is. A page as long as asked for may have more
    /// after [`ListensPage::newest_at`].
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for an empty username or a `min_ts` that
    /// is not positive (ListenBrainz reads a zero as none and answers the
    /// newest listens), nothing sent; [`ProviderError::Payload`] for a page
    /// with items of which none is a listen to keep, a changed answer and
    /// never "no listens"; otherwise the typed failure of the call.
    pub async fn listens_after(
        &self,
        username: &str,
        min_ts: i64,
        count: u32,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<ListensPage, ProviderError> {
        if username.is_empty() {
            return Err(invalid("a listens read needs a username"));
        }
        if min_ts <= 0 {
            return Err(invalid("a listens read needs a positive min_ts"));
        }
        let (count, min_ts) = (count.min(MAX_LISTENS_PAGE).to_string(), min_ts.to_string());
        let request = self.get(
            &["1", "user", username, "listens"],
            &[("min_ts", &min_ts), ("count", &count)],
            creds,
        )?;
        let reply = self.send(request, priority).await?;
        let answer: ListensPageAnswer = decode(&reply)?;
        let mut page = ListensPage {
            read: answer.payload.listens.len(),
            ..ListensPage::default()
        };
        for item in answer.payload.listens {
            let ListensPageItem::Listen(line) = item else {
                page.skipped += 1;
                continue;
            };
            page.newest_at = page.newest_at.max(Some(line.listened_at));
            match line.listen() {
                Ok(listen) => page.listens.push(listen),
                Err(_) => page.skipped += 1,
            }
        }
        // A page that holds items but no listen to keep would move the
        // cursor past what it never kept.
        if page.read > 0 && page.listens.is_empty() {
            note_shape(SOURCE, "no item on a listens page reads as a listen");
            return Err(ProviderError::Payload {
                provider: SOURCE,
                kind: PayloadKind::Contract,
                message: "no item on the page reads as a listen".to_owned(),
            });
        }
        Ok(page)
    }

    /// The token's account's exports, newest first (`GET /1/export/list`).
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a token, nothing sent;
    /// otherwise the typed failure of the call.
    pub async fn exports(
        &self,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<ListenBrainzExport>, ProviderError> {
        let request = self.get(&["1", "export", "list"], &[], with_token(creds)?)?;
        let reply = self.send(request, priority).await?;
        let answer: ExportListAnswer = decode(&reply)?;
        Ok(answer.into_iter().map(ListenBrainzExport::from).collect())
    }

    /// Ask for an export of the token's account (`POST /1/export/`): its
    /// whole history, or its listens from `start_time` (unix seconds) on.
    /// A state-changing call, sent once. ListenBrainz keeps one pending
    /// export an account and, while one waits, answers
    /// [`AskedExport::AlreadyPending`]: the caller lists them and takes
    /// that one.
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a token, nothing sent;
    /// [`ProviderError::BadRequest`] for a range or body ListenBrainz
    /// refused; otherwise the typed failure of the call.
    pub async fn create_export(
        &self,
        start_time: Option<i64>,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<AskedExport, ProviderError> {
        let body = match start_time {
            Some(start) => serde_json::json!({ "start_time": start }),
            None => serde_json::json!({}),
        };
        let request = self
            .post(&["1", "export"], &body, with_token(creds)?)?
            .trailing_slash();
        let reply = self.send(request, priority).await?;
        if export_pending(&reply) {
            return Ok(AskedExport::AlreadyPending);
        }
        let answer: ExportAnswer = decode(&reply)?;
        Ok(AskedExport::Asked(answer.into()))
    }

    /// Where one export stands (`GET /1/export/{id}`). An id that is not
    /// the token's account's, or no longer kept, is
    /// [`ProviderError::NotFound`].
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a token, nothing sent;
    /// otherwise the typed failure of the call.
    pub async fn export(
        &self,
        export_id: i64,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<ListenBrainzExport, ProviderError> {
        let id = export_id.to_string();
        let request = self.get(&["1", "export", &id], &[], with_token(creds)?)?;
        let reply = self.send(request, priority).await?;
        let answer: ExportAnswer = decode(&reply)?;
        Ok(answer.into())
    }

    /// Download a completed export's ZIP (`GET /1/export/{id}/download`) to
    /// `to`, streamed, under `cap` bytes and within `deadline`. One not
    /// completed, gone or not the token's account's is
    /// [`ProviderError::NotFound`].
    ///
    /// # Errors
    ///
    /// [`DownloadError::Provider`] with [`ProviderError::NotConfigured`]
    /// without a token (nothing sent) or the typed failure of the call;
    /// [`DownloadError::Write`] when the file could not be written.
    pub async fn download_export(
        &self,
        export_id: i64,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
        to: &std::path::Path,
        (cap, deadline): (u64, Duration),
    ) -> Result<u64, DownloadError> {
        let id = export_id.to_string();
        let request = Request::get(self.base()?, &["1", "export", &id, "download"], &[])
            .map_err(|_| invalid(UNUSABLE_ADDRESS))?
            .header("accept", "application/zip");
        let request = with_headers(request, with_token(creds)?.user_token.as_deref())?;
        let written = self
            .executor
            .download(request, priority, to, (cap, deadline), window_spent)
            .await?;
        Ok(written)
    }

    /// Resolve recording MBIDs to release-group MBIDs (`POST
    /// /1/metadata/recording/` with `inc=release`). MBIDs absent from the
    /// answer are left out.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn recording_release_groups(
        &self,
        recording_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, String>, ProviderError> {
        Ok(self
            .recording_metadata(recording_mbids, "release", creds, priority)
            .await?
            .into_iter()
            .filter_map(|(mbid, metadata)| Some((mbid, metadata.release?.release_group_mbid)))
            .collect())
    }

    /// [`recording_release_groups`](Self::recording_release_groups) through
    /// `cache`, each recording kept on its own under
    /// [`recording_group_key`], so only recordings never seen go out.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn cached_recording_groups(
        &self,
        cache: &ProviderCacheStore,
        recording_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, String>, ProviderError> {
        cache
            .fetch_each(
                recording_mbids,
                recording_group_key,
                Policy::RECORDING_TO_GROUP,
                |missing| async move {
                    self.recording_release_groups(&missing, creds, priority)
                        .await
                },
            )
            .await
    }

    /// Genre tags for release-group MBIDs (`GET /1/metadata/release_group/`
    /// with comma-separated ids and `inc=artist tag release`). Calls batch
    /// at 25 ids; an MBID ListenBrainz does not know is left out of its
    /// answer and gets an empty tag list. This endpoint is GET only: unlike
    /// the recording endpoint it answered a POST with 405 (seen 2026-07-21).
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for more than [`MAX_GENRE_IDS`] ids
    /// (nothing is sent), a payload error when a batch answers 204 or does
    /// not decode, otherwise the typed failure of the call.
    pub async fn release_group_genres(
        &self,
        release_group_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ReleaseGroupMetadata>, ProviderError> {
        let unique = unique_trimmed(release_group_mbids);
        let mut known = self.known_genres(&unique, creds, priority).await?;
        Ok(unique
            .into_iter()
            .map(|mbid| {
                let metadata = known.remove(&mbid).unwrap_or_default();
                (mbid, metadata)
            })
            .collect())
    }

    /// [`release_group_genres`](Self::release_group_genres) through
    /// `cache`, each release group kept on its own under
    /// [`release_group_genres_key`], so only groups not held go out. An id
    /// the answer leaves out is kept as "nothing there", for the miss time,
    /// rather than as a group with no tags.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn cached_release_group_genres(
        &self,
        cache: &ProviderCacheStore,
        release_group_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ReleaseGroupMetadata>, ProviderError> {
        cache
            .fetch_each(
                release_group_mbids,
                release_group_genres_key,
                Policy::LISTENBRAINZ_RELEASE_GROUP,
                |missing| async move {
                    self.known_genres(&unique_trimmed(&missing), creds, priority)
                        .await
                },
            )
            .await
    }

    /// Genre tags of the release groups ListenBrainz knows among `unique`;
    /// the ones it left out are absent from the map.
    async fn known_genres(
        &self,
        unique: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ReleaseGroupMetadata>, ProviderError> {
        if unique.len() > MAX_GENRE_IDS {
            return Err(invalid("too many release groups for one genre lookup"));
        }
        let mut resolved: HashMap<String, ReleaseGroupMetadata> = HashMap::new();
        let mut sorted = unique.to_vec();
        sorted.sort();
        for batch in sorted.chunks(RELEASE_GROUP_BATCH) {
            let ids = batch.join(",");
            let request = self
                .get(
                    &["1", "metadata", "release_group"],
                    &[
                        ("release_group_mbids", ids.as_str()),
                        ("inc", "artist tag release"),
                    ],
                    creds,
                )?
                .trailing_slash();
            // No payload at all is an upstream failure, not an empty answer.
            let Some(mut answer) = self
                .read::<ReleaseGroupMetadataAnswer>(request, priority)
                .await?
            else {
                return Err(ProviderError::Payload {
                    provider: SOURCE,
                    kind: crate::PayloadKind::Contract,
                    message: "ListenBrainz returned no release-group metadata".to_owned(),
                });
            };
            for mbid in batch {
                if let Some(entry) = answer.remove(mbid) {
                    resolved.insert(mbid.clone(), release_group_metadata(entry));
                }
            }
        }
        Ok(resolved)
    }

    /// Listen counts for release-group MBIDs, read as
    /// [`Self::release_group_counts`] reads them; an id without a
    /// whole-number count is left out, and a zero count is kept.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn release_group_popularity(
        &self,
        release_group_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, i64>, ProviderError> {
        Ok(self
            .release_group_counts(release_group_mbids, creds, priority)
            .await?
            .into_iter()
            .filter_map(|(mbid, counts)| Some((mbid, counts.listen_count?)))
            .collect())
    }

    /// Listen and listener counts for release-group MBIDs (`POST
    /// /1/popularity/release-group`). ListenBrainz answers it without a
    /// token. The ids go once each, sorted, at most
    /// [`RELEASE_GROUP_POPULARITY_BATCH`] a call. An id ListenBrainz does
    /// not know is in the map with no counts; an id missing from the answer
    /// is not in it. A 204 yields no rows with a note, and a malformed
    /// answer is a payload error, never "zero listens".
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn release_group_counts(
        &self,
        release_group_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ReleaseGroupCounts>, ProviderError> {
        let mut unique = unique_trimmed(release_group_mbids);
        unique.sort_unstable();
        let mut counts = HashMap::new();
        for batch in unique.chunks(RELEASE_GROUP_POPULARITY_BATCH) {
            let body = serde_json::json!({"release_group_mbids": batch});
            // A read sent as POST: sending it twice is safe.
            let request = self
                .post(&["1", "popularity", "release-group"], &body, creds)?
                .idempotent(true);
            let rows = self
                .read_unconfirmed::<ReleaseGroupPopularityAnswer>(request, priority)
                .await?
                .unwrap_or_default();
            for row in rows {
                let mbid = row.release_group_mbid.trim();
                if mbid.is_empty() {
                    continue;
                }
                counts.insert(
                    mbid.to_owned(),
                    ReleaseGroupCounts {
                        listen_count: row.total_listen_count,
                        listeners: row.total_user_count,
                    },
                );
            }
        }
        Ok(counts)
    }

    /// Public listen and listener counts for recording MBIDs (`POST
    /// /1/popularity/recording`), anonymous, at most
    /// [`RECORDING_POPULARITY_BATCH`] a call. Rows with no listen count are
    /// omitted.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn recording_popularity(
        &self,
        recording_mbids: &[String],
        priority: RequestPriority,
    ) -> Result<HashMap<String, RecordingCounts>, ProviderError> {
        let mut unique = unique_trimmed(recording_mbids);
        unique.sort_unstable();
        let mut counts = HashMap::new();
        for batch in unique.chunks(RECORDING_POPULARITY_BATCH) {
            let rows = self.fetch_recording_popularity(batch, priority).await?;
            counts.extend(rows.into_iter().filter_map(|row| {
                let listens = u64::try_from(row.total_listen_count?).ok()?;
                // ListenBrainz answers both counts or neither.
                let listeners = row
                    .total_user_count
                    .and_then(|count| u64::try_from(count).ok())
                    .unwrap_or(0);
                Some((row.recording_mbid, RecordingCounts { listens, listeners }))
            }));
        }
        Ok(counts)
    }

    /// Public listen and listener counts for recording MBIDs (`POST
    /// /1/popularity/recording`), anonymous, kept row by row under
    /// [`recording_counts_key`]: search and album pages read the same rows,
    /// so a recording is read once whichever asks first. Only the ids with
    /// no row are sent, [`RECORDING_POPULARITY_BATCH`] a call. A row with
    /// no listen count is kept as "nothing there".
    ///
    /// # Errors
    ///
    /// The typed failure of a call, which keeps nothing.
    pub async fn cached_recording_popularity(
        &self,
        cache: &ProviderCacheStore,
        recording_mbids: &[String],
        priority: RequestPriority,
    ) -> Result<HashMap<String, RecordingCounts>, ProviderError> {
        cache
            .fetch_each(
                recording_mbids,
                recording_counts_key,
                Policy::LISTENBRAINZ_RECORDING,
                |missing| async move { self.recording_popularity(&missing, priority).await },
            )
            .await
    }

    async fn fetch_recording_popularity(
        &self,
        ids: &[String],
        priority: RequestPriority,
    ) -> Result<RecordingPopularityAnswer, ProviderError> {
        // A read sent as POST: sending it twice is safe.
        let request = self
            .post(
                &["1", "popularity", "recording"],
                &serde_json::json!({ "recording_mbids": ids }),
                &ListenBrainzCredentials::default(),
            )?
            .idempotent(true);
        let mut rows = self
            .read_unconfirmed::<RecordingPopularityAnswer>(request, priority)
            .await?
            .unwrap_or_default();
        rows.retain(|row| !row.recording_mbid.trim().is_empty());
        Ok(rows)
    }

    /// Top release groups behind one artist's popularity sum (`GET
    /// /1/popularity/top-release-groups-for-artist/{mbid}`). Rows whose count
    /// is null are skipped; a malformed answer is a payload error, and a 204
    /// reads as empty with a note, so neither is kept as "nothing there".
    ///
    /// # Errors
    ///
    /// The typed failure of the call; [`ProviderError::NotConfigured`],
    /// with nothing sent, when `creds` carry no token.
    pub async fn artist_top_release_groups(
        &self,
        artist_mbid: &str,
        count: usize,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<TopReleaseGroup>, ProviderError> {
        let artist_mbid = artist_mbid.trim();
        if artist_mbid.is_empty() || count == 0 {
            return Ok(Vec::new());
        }
        let request = self.get(
            &[
                "1",
                "popularity",
                "top-release-groups-for-artist",
                artist_mbid,
            ],
            &[],
            with_token(creds)?,
        )?;
        Ok(self
            .read_unconfirmed::<TopReleaseGroupsAnswer>(request, priority)
            .await?
            .unwrap_or_default()
            .into_iter()
            .take(count)
            .filter_map(top_release_group)
            .collect())
    }

    /// An artist's most played recordings
    /// (`GET /1/popularity/top-recordings-for-artist/{mbid}`), most played
    /// first. Rows whose title or count is null are skipped; a malformed
    /// answer is a payload error, never "zero listens" rows.
    ///
    /// # Errors
    ///
    /// The typed failure of the call; [`ProviderError::NotConfigured`],
    /// with nothing sent, when `creds` carry no token.
    pub async fn artist_top_recordings(
        &self,
        artist_mbid: &str,
        count: usize,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<TopRecording>, ProviderError> {
        let artist_mbid = artist_mbid.trim();
        if artist_mbid.is_empty() || count == 0 {
            return Ok(Vec::new());
        }
        let request = self.get(
            &["1", "popularity", "top-recordings-for-artist", artist_mbid],
            &[],
            with_token(creds)?,
        )?;
        Ok(self
            .read_unconfirmed::<TopRecordingsAnswer>(request, priority)
            .await?
            .unwrap_or_default()
            .into_iter()
            .filter_map(top_recording)
            .take(count)
            .collect())
    }

    /// [`Self::artist_top_recordings`] through `cache` under
    /// [`artist_top_recordings_key`] with `usize::MAX` rows so every caller
    /// shares one ListenBrainz call and one singleflight. Returns the cached
    /// or fetched list and whether this call issued a live request.
    ///
    /// # Errors
    ///
    /// The typed failure of the call; [`ProviderError::NotConfigured`] when
    /// `creds` carry no token and no fresh row is held.
    pub async fn cached_artist_top_recordings(
        &self,
        cache: &ProviderCacheStore,
        artist_mbid: &str,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<(Vec<TopRecording>, bool), ProviderError> {
        let key = artist_top_recordings_key(artist_mbid);
        let client = self.clone();
        let creds = creds.clone();
        let mbid = artist_mbid.trim().to_owned();
        let fetched_live = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fetched_live);
        let rows = cache
            .get_or_fetch(
                &key,
                Policy::LISTENBRAINZ_ARTIST,
                priority,
                move |priority| async move {
                    let rows = client
                        .artist_top_recordings(&mbid, usize::MAX, &creds, priority)
                        .await;
                    if !matches!(
                        rows,
                        Err(ProviderError::NotConfigured { .. } | ProviderError::Invalid { .. })
                    ) {
                        flag.store(true, Ordering::Relaxed);
                    }
                    let rows = rows?;
                    Ok(if rows.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(rows)
                    })
                },
            )
            .await?;
        Ok((
            rows.unwrap_or_default(),
            fetched_live.load(Ordering::Relaxed),
        ))
    }

    /// Artists whose listening shares sessions with one artist's, scored,
    /// from labs (`GET /similar-artists/json` over
    /// [`SIMILAR_ARTISTS_ALGORITHM`]), in the order answered. The id is sent
    /// in lower case. Rows without
    /// a score, without a usable id, or naming the asked artist are
    /// skipped. An artist labs does not know answers an empty list. No
    /// token is sent: labs answered without one on 2026-11-22.
    ///
    /// A failed read rests every labs read for [`LABS_REST`], or
    /// [`LABS_RETIRED_REST`] once labs no longer offers the dataset, and
    /// nothing is sent while they rest.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for an id that is not an MBID (nothing is
    /// sent); [`ProviderError::Unavailable`] with the wait while labs reads
    /// rest (nothing is sent); [`ProviderError::Disabled`] when labs no
    /// longer offers the dataset; otherwise the typed failure of the call.
    pub async fn scored_similar_artists(
        &self,
        artist_mbid: &str,
        priority: RequestPriority,
    ) -> Result<Vec<ScoredSimilarArtist>, ProviderError> {
        let artist_mbid = artist_mbid.trim().to_ascii_lowercase();
        let artist_mbid = artist_mbid.as_str();
        if !super::musicbrainz::is_valid_mbid(artist_mbid) {
            return Err(labs_invalid("not an artist MBID"));
        }
        if let Some(wait) = self.labs_rest() {
            return Err(ProviderError::Unavailable {
                provider: LABS_SOURCE,
                retry_after: Some(wait),
            });
        }
        let read = self.read_scored_similar(artist_mbid, priority).await;
        if let Err(error) = &read {
            self.rest_labs_after(error, priority);
        }
        read
    }

    /// Whether ListenBrainz rests for longer than a person would wait, so a
    /// background call sent now would first wait the rest out.
    #[must_use]
    pub fn resting(&self) -> bool {
        self.executor.limiter().cooling_for() > USER_COOLDOWN_WAIT
    }

    /// How long labs reads still rest, if they do.
    pub fn labs_rest(&self) -> Option<Duration> {
        let until = (*self
            .labs_rests_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner))?;
        let left = until.saturating_sub(self.labs.now_ms());
        (left > 0).then(|| Duration::from_millis(u64::try_from(left).unwrap_or(0)))
    }

    /// Rest labs reads after `error`. A read our own pace turned down for a
    /// person says nothing about labs; a retired dataset rests longer, and
    /// lengthens a rest already running.
    fn rest_labs_after(&self, error: &ProviderError, priority: RequestPriority) {
        let rest = match error {
            ProviderError::Invalid { .. } => return,
            ProviderError::RateLimited { .. } if priority.is_user_facing() => return,
            ProviderError::Disabled { .. } => LABS_RETIRED_REST,
            _ => LABS_REST,
        };
        let until = self
            .labs
            .now_ms()
            .saturating_add(i64::try_from(rest.as_millis()).unwrap_or(i64::MAX));
        let mut rests = self
            .labs_rests_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if rests.is_some_and(|current| current >= until) {
            return;
        }
        *rests = Some(until);
        tracing::warn!(%error, rest_secs = rest.as_secs(), "ListenBrainz labs reads rest after a failed read");
    }

    /// One labs read, as [`Self::scored_similar_artists`] sends it.
    async fn read_scored_similar(
        &self,
        artist_mbid: &str,
        priority: RequestPriority,
    ) -> Result<Vec<ScoredSimilarArtist>, ProviderError> {
        let base = self
            .labs_base
            .as_ref()
            .ok_or_else(|| labs_invalid(UNUSABLE_LABS_ADDRESS))?;
        let request = Request::get(
            base,
            &["similar-artists", "json"],
            &[
                ("artist_mbids", artist_mbid),
                ("algorithm", SIMILAR_ARTISTS_ALGORITHM),
            ],
        )
        .map_err(|_| labs_invalid(UNUSABLE_LABS_ADDRESS))?
        .header("accept", "application/json");
        let reply = send_on(&self.labs, request, priority).await?;
        let rows = decode_from::<ScoredSimilarArtistsAnswer>(&reply, LABS_SOURCE)?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let mbid = row.artist_mbid.trim();
                if !super::musicbrainz::is_valid_mbid(mbid)
                    || mbid.eq_ignore_ascii_case(artist_mbid)
                {
                    return None;
                }
                Some(ScoredSimilarArtist {
                    artist_mbid: mbid.to_owned(),
                    name: row.name,
                    score: row.score?,
                    reference_mbid: row.reference_mbid,
                })
            })
            .collect())
    }

    /// Listen and listener counts for artist MBIDs (`POST
    /// /1/popularity/artist`). The ids go once each, sorted, at most
    /// [`ARTIST_POPULARITY_BATCH`] a call. An id ListenBrainz does not know
    /// is in the map with no counts; an id missing from the answer is not
    /// in it. A 204 yields no rows with a note, and a malformed answer is a
    /// payload error, never "zero listeners".
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn artist_popularity(
        &self,
        artist_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ArtistPopularity>, ProviderError> {
        let mut unique = unique_trimmed(artist_mbids);
        unique.sort_unstable();
        let mut counts: HashMap<String, ArtistPopularity> = HashMap::new();
        for batch in unique.chunks(ARTIST_POPULARITY_BATCH) {
            let body = serde_json::json!({"artist_mbids": batch});
            // A read sent as POST: sending it twice is safe.
            let request = self
                .post(&["1", "popularity", "artist"], &body, creds)?
                .idempotent(true);
            let rows = self
                .read_unconfirmed::<ArtistPopularityAnswer>(request, priority)
                .await?
                .unwrap_or_default();
            for row in rows {
                let mbid = row.artist_mbid.trim();
                if mbid.is_empty() {
                    continue;
                }
                counts.insert(
                    mbid.to_owned(),
                    ArtistPopularity {
                        listen_count: row.total_listen_count,
                        listeners: row.total_user_count,
                    },
                );
            }
        }
        Ok(counts)
    }

    /// Submit listens for the token's account (`POST /1/submit-listens`).
    /// `listens` is the JSON document. Sent once: a submission is never
    /// repeated here, the caller's queue decides about another try. It
    /// counts as taken only when the answer says so.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for a token that cannot ride in a header
    /// (nothing is sent), [`ProviderError::Payload`] for a success that does
    /// not say the listens were taken, otherwise the typed failure of the
    /// call.
    pub async fn submit_listens(
        &self,
        token: &str,
        listens: Vec<u8>,
        priority: RequestPriority,
    ) -> Result<(), ProviderError> {
        let request = Request::post_json(self.base()?, &["1", "submit-listens"], listens)
            .map_err(|_| invalid(UNUSABLE_ADDRESS))?;
        if token.is_empty() {
            return Err(invalid("a submission needs a token"));
        }
        let request = with_headers(request.header("accept", "application/json"), Some(token))?;
        let reply = self.send(request, priority).await?;
        let SubmitAnswer {
            status: SubmitStatus::Ok,
        } = decode(&reply)?;
        Ok(())
    }

    /// Check one username and token pair: with a token, the token
    /// (`GET /1/validate-token`); without one, that the username exists
    /// (`GET /1/user/{user}/listen-count`). 401 and 403 mean an invalid
    /// token, 404 an unknown user, and a rate limit asks the caller to back
    /// off. An answer that does not decode gives no verdict.
    pub async fn verify(
        &self,
        username: &str,
        token: &str,
        priority: RequestPriority,
    ) -> VerifyOutcome {
        if token.is_empty() {
            self.verify_username(username, priority).await
        } else {
            self.verify_token(token, username, priority).await
        }
    }

    async fn verify_token(
        &self,
        token: &str,
        username: &str,
        priority: RequestPriority,
    ) -> VerifyOutcome {
        let invalid_token = || VerifyOutcome::invalid("Token invalid or expired".to_owned());
        if !header_safe_token(token) {
            return invalid_token();
        }
        let creds = ListenBrainzCredentials {
            username: None,
            user_token: Some(token.to_owned()),
        };
        let reply = match self.get(&["1", "validate-token"], &[], &creds) {
            Ok(request) => self.send(request, priority).await,
            Err(error) => Err(error),
        };
        let answer = match reply.and_then(|reply| decode::<ValidateTokenAnswer>(&reply)) {
            Ok(answer) => answer,
            Err(ProviderError::Unauthorized { .. } | ProviderError::Forbidden { .. }) => {
                return invalid_token();
            }
            Err(error) => return VerifyOutcome::failed(&error),
        };
        if !answer.valid {
            return invalid_token();
        }
        let who = answer.user_name.as_deref().unwrap_or(username);
        VerifyOutcome {
            valid: true,
            message: format!("Successfully connected as '{who}'"),
            rate_limited: false,
        }
    }

    async fn verify_username(&self, username: &str, priority: RequestPriority) -> VerifyOutcome {
        if username.is_empty() {
            return VerifyOutcome::invalid("No username provided".to_owned());
        }
        let reply = match self.get(
            &["1", "user", username, "listen-count"],
            &[],
            &ListenBrainzCredentials::default(),
        ) {
            Ok(request) => self.send(request, priority).await,
            Err(error) => Err(error),
        };
        let count = match reply.and_then(|reply| decode::<ListenCountAnswer>(&reply)) {
            Ok(answer) => answer.payload.count,
            Err(ProviderError::NotFound { .. }) => {
                return VerifyOutcome::invalid(format!("User '{username}' not found"));
            }
            Err(error) => return VerifyOutcome::failed(&error),
        };
        VerifyOutcome {
            valid: true,
            message: format!("User found with {} listens", grouped_count(count)),
            rate_limited: false,
        }
    }

    /// A GET of `segments` under the API root, with the headers every call
    /// carries.
    fn get(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        creds: &ListenBrainzCredentials,
    ) -> Result<Request, ProviderError> {
        let request = Request::get(self.base()?, segments, query)
            .map_err(|_| invalid(UNUSABLE_ADDRESS))?
            .header("accept", "application/json")
            .header("content-type", "application/json");
        with_headers(request, creds.user_token.as_deref())
    }

    /// A POST of a JSON document under the API root, with the headers
    /// every call carries.
    fn post(
        &self,
        segments: &[&str],
        body: &impl serde::Serialize,
        creds: &ListenBrainzCredentials,
    ) -> Result<Request, ProviderError> {
        let json = serde_json::to_vec(body).map_err(|_| invalid("the request did not encode"))?;
        let request = Request::post_json(self.base()?, segments, json)
            .map_err(|_| invalid(UNUSABLE_ADDRESS))?
            .header("accept", "application/json");
        with_headers(request, creds.user_token.as_deref())
    }

    /// Send one request to the API root, through [`send_on`].
    async fn send(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Reply, ProviderError> {
        send_on(&self.executor, request, priority).await
    }

    /// Send one read and decode its body as `T`. `None` is a 204:
    /// ListenBrainz is still computing.
    async fn read<T: DeserializeOwned>(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Option<T>, ProviderError> {
        let reply = self.send(request, priority).await?;
        if reply.status() == 204 {
            return Ok(None);
        }
        decode(&reply).map(Some)
    }

    /// [`read`](Self::read) for an answer whose emptiness gets kept. A 204
    /// carries a note, so nothing is stored.
    async fn read_unconfirmed<T: DeserializeOwned>(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Option<T>, ProviderError> {
        let answer = self.read(request, priority).await?;
        if answer.is_none() {
            record_current(SOURCE, IntegrationStatus::Degraded, false);
        }
        Ok(answer)
    }

    fn base(&self) -> Result<&Url, ProviderError> {
        self.base.as_ref().ok_or_else(|| invalid(UNUSABLE_ADDRESS))
    }
}

/// `address` as an API root: an http or https URL that can carry a path.
fn web_root(address: &str) -> Option<Url> {
    Url::parse(address.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && !url.cannot_be_a_base())
}

/// Send one request through `executor`. An answer that says the rate
/// window is spent, a refusal included, rests the bucket until the window
/// resets, as the API docs ask.
async fn send_on(
    executor: &Executor,
    request: Request,
    priority: RequestPriority,
) -> Result<Reply, ProviderError> {
    let reply = executor.send(request, priority).await?;
    if let Some(wait) = window_spent(&reply) {
        executor.limiter().cool_down(wait.min(SPEC.retry_after_cap));
    }
    // A refusal `classify` passed back for its headers (no other 4xx
    // gets here). The standard rules read the time only for 429 and
    // 503, and neither is passed back.
    if (400..500).contains(&reply.status()) && !export_pending(&reply) {
        standard_classify(&Answer {
            reply: &reply,
            now_unix: 0,
        })?;
    }
    Ok(reply)
}

/// Whether `reply` is the 400 an export request gets while the account's
/// one pending export waits. ListenBrainz words it "Data export already
/// requested." (`webserver/views/export_api.py`, read at
/// listenbrainz-server 6a2ea2a24 on 2026-11-23); any other 400 to the
/// request is a body or range it refused.
fn export_pending(reply: &Reply) -> bool {
    reply.status() == 400
        && String::from_utf8_lossy(reply.bytes()).contains("Data export already requested")
}

/// `request` with `Authorization: Token <token>` when a token is given.
/// A token that cannot ride in a header is refused before sending.
fn with_headers(request: Request, token: Option<&str>) -> Result<Request, ProviderError> {
    match token.filter(|token| !token.is_empty()) {
        None => Ok(request),
        Some(token) if header_safe_token(token) => {
            Ok(request.header("authorization", format!("Token {token}")))
        }
        Some(_) => Err(invalid("the token cannot be sent in a header")),
    }
}

/// Decode `reply` as `T`. A body that does not decode is a payload error,
/// noted for the request.
fn decode<T: DeserializeOwned>(reply: &Reply) -> Result<T, ProviderError> {
    decode_from(reply, SOURCE)
}

/// [`decode`] for an answer from `provider`.
fn decode_from<T: DeserializeOwned>(
    reply: &Reply,
    provider: &'static str,
) -> Result<T, ProviderError> {
    reply
        .json::<T>()
        .inspect_err(|error| note_shape(provider, &error.to_string()))
}

/// An answer that did not have the expected shape: the service answered,
/// so it is noted for the request but never counted as an outage.
fn note_shape(provider: &'static str, cause: &str) {
    tracing::debug!(provider, cause, "ListenBrainz answer had no usable shape");
    record_current(provider, IntegrationStatus::Error, true);
}

fn invalid(reason: &'static str) -> ProviderError {
    ProviderError::Invalid {
        provider: SOURCE,
        reason,
    }
}

fn labs_invalid(reason: &'static str) -> ProviderError {
    ProviderError::Invalid {
        provider: LABS_SOURCE,
        reason,
    }
}

/// Non-blank trimmed text, or `None`.
fn non_blank(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// One artist top-release-group row: a blank MBID or a missing count skips
/// it; the display names tolerate absence.
fn top_release_group(row: TopReleaseGroupRow) -> Option<TopReleaseGroup> {
    let mbid = row.release_group_mbid.trim();
    if mbid.is_empty() {
        return None;
    }
    let group = row.release_group.unwrap_or_default();
    let artist = row.artist.unwrap_or_default();
    Some(TopReleaseGroup {
        release_group_mbid: mbid.to_owned(),
        name: group.name.unwrap_or_default(),
        artist_name: artist.name.unwrap_or_default(),
        listen_count: row.total_listen_count?,
        listeners: row.total_user_count,
        primary_type: group.primary_type,
        first_release_date: group.date,
        credited_artist_mbids: artist
            .artists
            .map(|artists| {
                artists
                    .into_iter()
                    .filter_map(|credited| credited.artist_mbid)
                    .collect::<Vec<_>>()
            })
            // A credit that names no id says nothing about who is on it.
            .filter(|ids| !ids.is_empty()),
    })
}

/// One top-recording row: a non-blank title and a count are needed,
/// everything else is optional display data.
fn top_recording(row: TopRecordingRow) -> Option<TopRecording> {
    Some(TopRecording {
        title: row.recording_name?,
        artist_name: non_blank(row.artist_name).unwrap_or_default(),
        listen_count: row.total_listen_count?,
        recording_mbid: non_blank(row.recording_mbid),
        release_name: non_blank(row.release_name),
        release_mbid: non_blank(row.release_mbid),
    })
}

/// One genre tag; a blank tag is skipped.
fn genre_tag(item: TagItem) -> Option<GenreTag> {
    if item.tag.trim().is_empty() {
        return None;
    }
    Some(GenreTag {
        tag: item.tag,
        count: item.count,
        genre_mbid: non_blank(item.genre_mbid),
    })
}

/// The tags of one release group and its artists.
/// The ids once each, trimmed, blanks dropped, in first-seen order.
fn unique_trimmed(ids: &[String]) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for mbid in ids {
        let trimmed = mbid.trim();
        if !trimmed.is_empty() && !unique.iter().any(|known| known == trimmed) {
            unique.push(trimmed.to_owned());
        }
    }
    unique
}

fn release_group_metadata(entry: ReleaseGroupEntry) -> ReleaseGroupMetadata {
    let tags = entry.tag.unwrap_or_default();
    ReleaseGroupMetadata {
        artist_tags: tags.artist.into_iter().filter_map(genre_tag).collect(),
        release_group_tags: tags
            .release_group
            .into_iter()
            .filter_map(genre_tag)
            .collect(),
    }
}

// --- credential verification ---------------------------------------------------
//
// The settings Verify button and the per-user link flow both check a
// username/token pair against the live API, through the one client.

/// Answer from a ListenBrainz credential check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOutcome {
    /// Whether the credential checked out.
    pub valid: bool,
    /// Short human-readable detail.
    pub message: String,
    /// The upstream is rate-limiting; the caller should answer 429.
    pub rate_limited: bool,
}

impl VerifyOutcome {
    fn invalid(message: String) -> Self {
        Self {
            valid: false,
            message,
            rate_limited: false,
        }
    }

    /// A check that got no verdict: rate limited, unreachable or failing.
    fn failed(error: &ProviderError) -> Self {
        match error {
            ProviderError::RateLimited { .. } => Self {
                valid: false,
                message:
                    "ListenBrainz is temporarily rate-limiting this server. Try again shortly."
                        .to_owned(),
                rate_limited: true,
            },
            ProviderError::Transport {
                kind: TransportKind::Timeout,
                ..
            } => Self::invalid("Connection timed out".to_owned()),
            ProviderError::Transport {
                kind: TransportKind::Connect,
                ..
            } => Self::invalid("Could not connect to ListenBrainz".to_owned()),
            _ => Self::invalid(
                "ListenBrainz is temporarily unavailable. Try again shortly.".to_owned(),
            ),
        }
    }
}

/// Credential checks against ListenBrainz. With a token this validates the
/// token; without one it validates that the username exists.
pub trait ListenBrainzVerifier: Send + Sync {
    /// Check one username/token pair.
    fn verify<'a>(
        &'a self,
        username: &'a str,
        token: &'a str,
    ) -> futures_util::future::BoxFuture<'a, VerifyOutcome>;
}

/// A person waits on every check: linking an account or the Settings
/// Verify button.
impl ListenBrainzVerifier for ListenBrainzClient {
    fn verify<'a>(
        &'a self,
        username: &'a str,
        token: &'a str,
    ) -> futures_util::future::BoxFuture<'a, VerifyOutcome> {
        Box::pin(ListenBrainzClient::verify(
            self,
            username,
            token,
            RequestPriority::UserInitiated,
        ))
    }
}

/// Render a count with thousands separators.
fn grouped_count(count: i64) -> String {
    let digits = count.max(0).to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out.chars().rev().collect()
}
