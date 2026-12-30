//! Provider answers kept in the cache file, behind one helper.
//!
//! Every key starts with its [`Source`] and carries every value that
//! changes the answer (the MusicBrainz source, the user, a setting that
//! picks a different answer), so nothing ever needs clearing when settings
//! change: a changed value is a different key, and the old rows age out.
//! Keys are made only by [`CacheKey`].
//!
//! [`ProviderCacheStore::get_or_fetch`] returns a fresh row as it is. A
//! missing or stale row is fetched once for every caller of the same key
//! and class: a page and an image wait only on a fetch made for their own
//! kind of caller, so neither inherits the other's time budget, and
//! background work joins whatever is already on its way. A page or image
//! caller holding a stale row waits at most a second, then gets the row as
//! it is while the fetch finishes and stores on its own. When the fetch
//! fails, a row still inside its keep time is served and its source is
//! marked degraded; it is also served over a "nothing there" the fetch
//! found past a failure, and a kept found row over a partial answer. A
//! fetch during which any provider call failed stores nothing, so an
//! outage is never kept as "nothing there".

use std::any::Any;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::cache::{CacheDb, CacheError, CacheKind, CacheRow, StoredRow};
use futures_util::FutureExt as _;
use futures_util::future::{BoxFuture, Shared};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};

use crate::degradation::{self, DegradationContext, IntegrationStatus};
use crate::limiter::RequestPriority;

/// Where a cached answer came from. Every key starts with one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ProviderDataSource)]
pub enum Source {
    /// MusicBrainz entities, discographies, searches and tag lists.
    #[serde(rename = "musicbrainz")]
    MusicBrainz,
    /// ListenBrainz statistics and recommendations.
    #[serde(rename = "listenbrainz")]
    ListenBrainz,
    /// TheAudioDB artist and album art.
    #[serde(rename = "audiodb")]
    AudioDb,
    /// Wikidata and Wikipedia biographies.
    Wikidata,
    /// Purchase links.
    Purchase,
    /// Plugin answers.
    Plugins,
    /// YouTube preview searches.
    #[serde(rename = "youtube")]
    YouTube,
    /// LRCLIB lyrics.
    Lrclib,
    /// iTunes 30-second previews and keyless top songs (titles only, never the
    /// short-lived preview links).
    Previews,
    /// What a song link's service (Apple Music, Spotify, YouTube) says
    /// about its song.
    SongLinks,
    /// Cover Art Archive on-demand image listings for the cover picker.
    #[serde(rename = "cover_art_archive")]
    CoverArtArchive,
    /// AcoustID fingerprint lookups.
    #[serde(rename = "acoustid")]
    AcoustId,
}

impl Source {
    /// Every source.
    pub const ALL: [Self; 12] = [
        Self::MusicBrainz,
        Self::ListenBrainz,
        Self::AudioDb,
        Self::Wikidata,
        Self::Purchase,
        Self::Plugins,
        Self::YouTube,
        Self::Lrclib,
        Self::Previews,
        Self::SongLinks,
        Self::CoverArtArchive,
        Self::AcoustId,
    ];

    /// The name keys start with and stats report.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MusicBrainz => "musicbrainz",
            Self::ListenBrainz => "listenbrainz",
            Self::AudioDb => "audiodb",
            Self::Wikidata => "wikidata",
            Self::Purchase => "purchase",
            Self::Plugins => "plugins",
            Self::YouTube => "youtube",
            Self::Lrclib => "lrclib",
            Self::Previews => "previews",
            Self::SongLinks => "song_links",
            Self::CoverArtArchive => "cover_art_archive",
            Self::AcoustId => "acoustid",
        }
    }

    /// The source a stored name stands for.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.as_str() == name)
    }
}

/// A cache key: its source, then the parts that pick the answer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    source: Source,
    text: String,
    personal: bool,
}

impl CacheKey {
    /// `source:part:part`. Parts are joined as given.
    #[must_use]
    pub fn new(source: Source, parts: &[&str]) -> Self {
        let mut text = source.as_str().to_owned();
        for part in parts {
            text.push(':');
            text.push_str(part);
        }
        Self {
            source,
            text,
            personal: false,
        }
    }

    /// `source:kind:<hash of parts>`, for free text that would make keys
    /// unbounded. Parts are whitespace-collapsed and lowercased first.
    #[must_use]
    pub fn hashed(source: Source, kind: &str, parts: &[&str]) -> Self {
        let mut hasher = Sha256::new();
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                hasher.update(b"\x00");
            }
            let collapsed = part.split_whitespace().collect::<Vec<_>>().join(" ");
            hasher.update(collapsed.to_lowercase().as_bytes());
        }
        Self::new(source, &[kind, &hex::encode(hasher.finalize())])
    }

    /// A short tag of a secret that picks the answer (an API key), for a
    /// key part: a changed secret is a new key, and the secret itself is
    /// never written to the file.
    #[must_use]
    pub fn secret_tag(secret: &str) -> String {
        let digest = Sha256::digest(secret.as_bytes());
        digest
            .iter()
            .take(6)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Mark a user's own listening data: kept one day at most, so it does
    /// not sit on disk long after an unlink or an account deletion.
    #[must_use]
    pub fn personal(mut self) -> Self {
        self.personal = true;
        self
    }

    /// The key's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The key's source.
    #[must_use]
    pub const fn source(&self) -> Source {
        self.source
    }

    fn keep(&self) -> Duration {
        if self.personal { PERSONAL_KEEP } else { KEEP }
    }
}

/// How long a row is served without asking again, and kept to serve when
/// the provider fails.
pub const KEEP: Duration = Duration::from_secs(30 * 86_400);
/// The keep time of a user's own listening data.
pub const PERSONAL_KEEP: Duration = Duration::from_secs(86_400);
/// How long a page or image caller with a stale row waits for the refresh.
pub const STALE_WAIT: Duration = Duration::from_secs(1);

/// How long one kind of answer stays fresh, found and not found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// A found answer.
    pub fresh: Duration,
    /// A "nothing there" answer.
    pub miss: Duration,
}

const HOUR: u64 = 3_600;
/// A row fresh this long or longer has its fresh time cut by up to
/// [`SPREAD`], so rows read together are not all asked for again together.
const SPREAD_FROM: Duration = Duration::from_secs(14 * 24 * HOUR);
const SPREAD: Duration = Duration::from_secs(3 * 24 * HOUR);
const MB_MISS: Duration = Duration::from_secs(600);
const MB_ENTITY_MISS: Duration = Duration::from_secs(6 * HOUR);

impl Policy {
    /// A MusicBrainz artist, release group or release.
    pub const MUSICBRAINZ_ENTITY: Self = Self {
        fresh: Duration::from_secs(7 * 24 * HOUR),
        miss: MB_ENTITY_MISS,
    };
    /// An artist's discography.
    pub const DISCOGRAPHY: Self = Self {
        fresh: Duration::from_secs(3 * 24 * HOUR),
        miss: MB_ENTITY_MISS,
    };
    /// The release group of a release: it barely changes.
    pub const RELEASE_TO_GROUP: Self = Self {
        fresh: Duration::from_secs(7 * 24 * HOUR),
        miss: MB_MISS,
    };
    /// The album a popular song is shown with, found by a recording lookup
    /// and a search: a week, and a day for a song nothing places, so a page
    /// visit does not ask again.
    pub const SONG_TO_GROUP: Self = Self {
        fresh: Duration::from_secs(7 * 24 * HOUR),
        miss: Duration::from_secs(24 * HOUR),
    };
    /// Where a merged MusicBrainz id now points: merges are rare and
    /// final.
    pub const MERGED_ID: Self = Self::RELEASE_TO_GROUP;
    /// A search: a day, so every view of a query shares one answer; a
    /// search that found nothing is asked again sooner.
    pub const SEARCH: Self = Self {
        fresh: Duration::from_secs(24 * HOUR),
        miss: MB_MISS,
    };
    /// A song link's MusicBrainz lookup: a day for both hits and misses,
    /// so a fallback-matched link does not re-ask a missing ISRC after
    /// ten minutes or lose its cached match during an outage.
    pub const SONG_LINK: Self = Self {
        fresh: Duration::from_secs(24 * HOUR),
        miss: Duration::from_secs(24 * HOUR),
    };
    /// ListenBrainz's lists about one artist (similar artists, top albums
    /// and recordings, popularity): they move over weeks, and every install
    /// reading them daily adds up at MetaBrainz. A "nothing there" is asked
    /// again sooner, since a new artist may gain listens.
    pub const LISTENBRAINZ_ARTIST: Self = Self {
        fresh: Duration::from_secs(14 * 24 * HOUR),
        miss: Duration::from_secs(24 * HOUR),
    };
    /// A release group's genre tags: kept as long as an artist's lists.
    pub const LISTENBRAINZ_RELEASE_GROUP: Self = Self::LISTENBRAINZ_ARTIST;
    /// A recording's listen count: kept as long as a group's.
    pub const LISTENBRAINZ_RECORDING: Self = Self::LISTENBRAINZ_ARTIST;
    /// The release group of a recording: it barely changes.
    pub const RECORDING_TO_GROUP: Self = Self {
        fresh: Duration::from_secs(30 * 24 * HOUR),
        miss: Duration::from_secs(24 * HOUR),
    };
    /// TheAudioDB art.
    pub const AUDIODB: Self = Self {
        fresh: Duration::from_secs(7 * 24 * HOUR),
        miss: Duration::from_secs(24 * HOUR),
    };
    /// Keyless iTunes artist top songs: cached for a week to stay gentle on
    /// Apple's rate budget, with misses re-checked after a day.
    pub const ITUNES_TOP_SONGS: Self = Self {
        fresh: Duration::from_secs(7 * 24 * HOUR),
        miss: Duration::from_secs(24 * HOUR),
    };
    /// Cover Art Archive image listings, fetched on demand when a curator opens
    /// the cover picker: 24 hours fresh, 7 days negative cache on 404.
    pub const COVER_ART_INDEX: Self = Self {
        fresh: Duration::from_secs(24 * HOUR),
        miss: Duration::from_secs(7 * 24 * HOUR),
    };
    /// AcoustID fingerprint lookups: 7 days fresh, 24 hours negative cache on
    /// confirmed empty answers (never cached on missing/refused keys or errors).
    pub const ACOUSTID: Self = Self {
        fresh: Duration::from_secs(7 * 24 * HOUR),
        miss: Duration::from_secs(24 * HOUR),
    };
}

/// What a fetch found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched<T> {
    /// An answer, stored.
    Found(T),
    /// The provider has nothing there, stored as such.
    Missing,
    /// An incomplete answer: returned, never stored.
    Partial(T),
}

/// Rows and bytes one source holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceStats {
    /// The source.
    pub source: Source,
    /// Rows.
    pub rows: u64,
    /// Bytes of keys and values.
    pub bytes: u64,
}

/// Which callers share a fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Class {
    Page,
    Image,
    Background,
}

impl Class {
    const fn of(priority: RequestPriority) -> Self {
        match priority {
            RequestPriority::UserInitiated => Self::Page,
            RequestPriority::ImageFetch => Self::Image,
            _ => Self::Background,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Note {
    source: &'static str,
    status: IntegrationStatus,
    deterministic: bool,
}

/// What a finished fetch left: its answer (none if it panicked) and what
/// the provider calls inside it recorded.
struct Landed {
    outcome: Option<Box<dyn Any + Send + Sync>>,
    notes: Vec<Note>,
}

type Flight = Shared<BoxFuture<'static, Arc<Landed>>>;
type Flights = HashMap<(String, Class), (u64, Flight)>;
type BatchValue = Option<Option<Vec<u8>>>;
type BatchSender = tokio::sync::watch::Sender<BatchValue>;
type BatchWaiter = tokio::sync::watch::Receiver<BatchValue>;
type BatchFlights = HashMap<String, BatchWaiter>;

struct OwnedBatchKey {
    id: String,
    key: CacheKey,
    tx: BatchSender,
}

/// The provider answers in the cache file. Cloning shares it.
#[derive(Clone)]
pub struct ProviderCacheStore {
    db: CacheDb,
    clock: Arc<dyn Clock>,
    flights: Arc<Mutex<Flights>>,
    batch_flights: Arc<Mutex<BatchFlights>>,
    #[cfg(test)]
    batch_joined_keys: Arc<Mutex<std::collections::HashSet<String>>>,
    #[cfg(test)]
    batch_joined: Arc<tokio::sync::Notify>,
    next: Arc<AtomicU64>,
    /// Differs per start, so installs that upgrade together do not spread
    /// their rows the same way.
    salt: i64,
}

impl std::fmt::Debug for ProviderCacheStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderCacheStore")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

fn lock(flights: &Mutex<Flights>) -> MutexGuard<'_, Flights> {
    flights
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn decode<T: DeserializeOwned>(row: &StoredRow) -> Option<Option<T>> {
    match row.kind {
        CacheKind::Missing => Some(None),
        CacheKind::Found => serde_json::from_slice(row.value.as_deref()?).ok().map(Some),
    }
}

fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Record a fetch's notes in the caller's own request, with failures
/// lowered to "degraded" when a kept row was served in their place.
fn relay(notes: &[Note], lowered: bool) {
    for note in notes {
        let status = if lowered && note.status == IntegrationStatus::Error {
            IntegrationStatus::Degraded
        } else {
            note.status
        };
        degradation::record_current(note.source, status, note.deterministic);
    }
}

fn notes_of(context: &DegradationContext) -> Vec<Note> {
    let deterministic = context.deterministic_sources();
    context
        .summary()
        .into_iter()
        .map(|(source, status)| Note {
            source,
            status,
            deterministic: deterministic.contains(source),
        })
        .collect()
}

impl ProviderCacheStore {
    /// The store over `db`, with times from `clock`.
    #[must_use]
    pub fn new(db: CacheDb, clock: Arc<dyn Clock>) -> Self {
        Self {
            db,
            salt: clock.now_ms(),
            clock,
            flights: Arc::new(Mutex::new(HashMap::new())),
            batch_flights: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(test)]
            batch_joined_keys: Arc::new(Mutex::new(std::collections::HashSet::new())),
            #[cfg(test)]
            batch_joined: Arc::new(tokio::sync::Notify::new()),
            next: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Whether the cache file is working.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.db.is_on()
    }

    /// The clock backing this cache store's expiry checks.
    #[must_use]
    pub fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    async fn kept(&self, key: &CacheKey) -> Option<StoredRow> {
        let now = self.clock.now_ms();
        self.db
            .get(key.as_str())
            .await
            .filter(|row| row.keep_until > now)
    }

    /// The answer under `key`, fetched with `fetch` at `priority` when no
    /// fresh row is held. `None` is "the provider has nothing there".
    /// `fetch` is cloned so a caller can still answer when the shared fetch
    /// ends without one.
    pub async fn get_or_fetch<T, E, F, Fut>(
        &self,
        key: &CacheKey,
        policy: Policy,
        priority: RequestPriority,
        fetch: F,
    ) -> Result<Option<T>, E>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        E: Clone + Send + Sync + 'static,
        F: FnOnce(RequestPriority) -> Fut + Clone + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, E>> + Send + 'static,
    {
        let kept = self.kept(key).await;
        if let Some(row) = &kept
            && row.fresh_until > self.clock.now_ms()
            && let Some(answer) = decode::<T>(row)
        {
            return Ok(answer);
        }
        let stale = kept.as_ref().and_then(decode::<T>);
        let class = Class::of(priority);
        // A spare copy answers this caller on its own if the shared fetch
        // ends without an answer (a panic, or the runtime shutting down).
        let spare = fetch.clone();
        let flight = self.flight(key, policy, class, priority, fetch);
        let landed = match (&stale, class) {
            (Some(answer), Class::Page | Class::Image) => {
                match tokio::time::timeout(STALE_WAIT, flight).await {
                    Ok(landed) => landed,
                    Err(_) => return Ok(answer.clone()),
                }
            }
            _ => flight.await,
        };
        let outcome = landed
            .outcome
            .as_ref()
            .and_then(|outcome| outcome.downcast_ref::<Result<Fetched<T>, E>>());
        let Some(outcome) = outcome else {
            // The shared fetch ended without an answer, or another site
            // shares the key with another type: answer on our own, uncached.
            if let Some(answer) = stale {
                return Ok(answer);
            }
            return spare(priority).await.map(|fetched| match fetched {
                Fetched::Found(value) | Fetched::Partial(value) => Some(value),
                Fetched::Missing => None,
            });
        };
        let clean = landed
            .notes
            .iter()
            .all(|note| note.status == IntegrationStatus::Ok);
        match (outcome, stale) {
            // A kept answer beats one the fetch could not finish: a
            // "nothing there" made past a failure, or a part of the answer
            // where a whole one was kept.
            (Ok(Fetched::Missing), Some(Some(answer))) if !clean => {
                relay(&landed.notes, true);
                Ok(Some(answer))
            }
            (Ok(Fetched::Partial(_)), Some(Some(answer))) => {
                relay(&landed.notes, true);
                Ok(Some(answer))
            }
            (Ok(fetched), _) => {
                relay(&landed.notes, false);
                Ok(match fetched {
                    Fetched::Found(value) | Fetched::Partial(value) => Some(value.clone()),
                    Fetched::Missing => None,
                })
            }
            (Err(_), Some(Some(answer))) => {
                relay(&landed.notes, true);
                if clean {
                    degradation::record_current(
                        key.source().as_str(),
                        IntegrationStatus::Degraded,
                        false,
                    );
                }
                Ok(Some(answer))
            }
            (Err(error), None | Some(None)) => {
                relay(&landed.notes, false);
                Err(error.clone())
            }
        }
    }

    /// Join the fetch already on its way for `key` that this class may
    /// share, or start one with `fetch`.
    fn flight<T, E, F, Fut>(
        &self,
        key: &CacheKey,
        policy: Policy,
        class: Class,
        priority: RequestPriority,
        fetch: F,
    ) -> Flight
    where
        T: Serialize + Send + Sync + 'static,
        E: Send + Sync + 'static,
        F: FnOnce(RequestPriority) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, E>> + Send + 'static,
    {
        let mut flights = lock(&self.flights);
        let joinable: &[Class] = match class {
            Class::Page => &[Class::Page],
            Class::Image => &[Class::Image],
            Class::Background => &[Class::Page, Class::Image, Class::Background],
        };
        for joined in joinable {
            if let Some((_, flight)) = flights.get(&(key.as_str().to_owned(), *joined)) {
                return flight.clone();
            }
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let store = self.clone();
        let owned = key.clone();
        let task = async move {
            let (outcome, context) =
                degradation::scoped(AssertUnwindSafe(fetch(priority)).catch_unwind()).await;
            let notes = notes_of(&context);
            let outcome = match outcome {
                Ok(result) => {
                    if notes
                        .iter()
                        .all(|note| note.status == IntegrationStatus::Ok)
                    {
                        store.keep_answer(&owned, policy, &result);
                    }
                    Some(Box::new(result) as Box<dyn Any + Send + Sync>)
                }
                Err(_) => {
                    tracing::error!(key = owned.as_str(), "a provider cache fetch panicked");
                    None
                }
            };
            let mut flights = lock(&store.flights);
            let slot = (owned.as_str().to_owned(), class);
            if flights.get(&slot).is_some_and(|(held, _)| *held == id) {
                flights.remove(&slot);
            }
            Arc::new(Landed { outcome, notes })
        };
        // One task per fetch, so a caller that stops waiting (a page served
        // its stale row) never cancels the refresh the others share.
        let handle = tokio::spawn(task);
        let flight = async move {
            handle.await.unwrap_or_else(|_| {
                Arc::new(Landed {
                    outcome: None,
                    notes: Vec::new(),
                })
            })
        }
        .boxed()
        .shared();
        flights.insert((key.as_str().to_owned(), class), (id, flight.clone()));
        flight
    }

    /// Store a settled answer (`Found` or `Missing`) directly under `key`
    /// with `policy`. Partial answers are ignored.
    pub fn keep<T: Serialize>(&self, key: &CacheKey, policy: Policy, fetched: &Fetched<T>) {
        let (kind, value, fresh) = match fetched {
            Fetched::Found(value) => match serde_json::to_vec(value) {
                Ok(bytes) => (CacheKind::Found, Some(bytes), policy.fresh),
                Err(error) => {
                    tracing::warn!(%error, key = key.as_str(), "provider answer did not encode; not stored");
                    return;
                }
            },
            Fetched::Missing => (CacheKind::Missing, None, policy.miss),
            Fetched::Partial(_) => return,
        };
        self.store(key, kind, value, fresh);
    }

    fn keep_answer<T: Serialize, E>(
        &self,
        key: &CacheKey,
        policy: Policy,
        result: &Result<Fetched<T>, E>,
    ) {
        if let Ok(fetched) = result {
            self.keep(key, policy, fetched);
        }
    }

    fn store(&self, key: &CacheKey, kind: CacheKind, value: Option<Vec<u8>>, fresh: Duration) {
        let now = self.clock.now_ms();
        let keep_until = now.saturating_add(duration_ms(key.keep()));
        let fresh = self.spread(key, fresh);
        let fresh_until = now.saturating_add(duration_ms(fresh)).min(keep_until);
        self.db.put(CacheRow {
            key: key.as_str().to_owned(),
            source: key.source().as_str(),
            kind,
            fetched_at: now,
            fresh_until,
            keep_until,
            value,
        });
    }

    /// The fresh answers held for `ids`, each under `key_of(id)`, and the
    /// ids that need asking. An id with a fresh "nothing there" is in
    /// neither. Never dials out. Reads chunk at 500 keys per SQLite turn.
    pub async fn held_each<T: DeserializeOwned>(
        &self,
        ids: &[String],
        key_of: impl Fn(&str) -> CacheKey,
    ) -> (HashMap<String, T>, Vec<String>) {
        const BATCH_CHUNK: usize = 500;
        if ids.is_empty() {
            return (HashMap::new(), Vec::new());
        }
        let now = self.clock.now_ms();
        let mut held = HashMap::new();
        let mut missing = Vec::new();
        for chunk in ids.chunks(BATCH_CHUNK) {
            let keys: Vec<CacheKey> = chunk.iter().map(|id| key_of(id)).collect();
            let names: Vec<&str> = keys.iter().map(CacheKey::as_str).collect();
            let rows = self.db.get_many(&names).await;
            for (id, row) in chunk.iter().zip(rows) {
                let fresh = row.filter(|row| row.keep_until > now && row.fresh_until > now);
                match fresh.as_ref().and_then(decode::<T>) {
                    Some(Some(value)) => {
                        held.insert(id.clone(), value);
                    }
                    Some(None) => {}
                    None => missing.push(id.clone()),
                }
            }
        }
        (held, missing)
    }

    /// One answer per id, for a read that takes many ids at once: fresh
    /// rows as they are, and the rest fetched in one call and kept row by
    /// row under `key_of(id)`. Concurrent callers asking for overlapping
    /// ids coalesce onto the in-flight batch instead of duplicating calls.
    /// An id the answer leaves out is kept as "nothing there", unless a
    /// provider call behind the answer failed. The map is keyed by the ids
    /// as given; an answer's ids match ignoring case.
    ///
    /// # Errors
    ///
    /// The fetch's own failure, which stores nothing.
    pub async fn fetch_each<T, E, F, Fut>(
        &self,
        ids: &[String],
        key_of: impl Fn(&str) -> CacheKey,
        policy: Policy,
        fetch: F,
    ) -> Result<HashMap<String, T>, E>
    where
        T: Serialize + DeserializeOwned + Clone,
        F: FnOnce(Vec<String>) -> Fut,
        Fut: Future<Output = Result<HashMap<String, T>, E>>,
    {
        struct BatchGuard {
            flights: Arc<Mutex<BatchFlights>>,
            keys: Vec<String>,
        }
        impl Drop for BatchGuard {
            fn drop(&mut self) {
                let mut map = self
                    .flights
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for key in &self.keys {
                    map.remove(key);
                }
            }
        }

        let (mut found, mut missing) = self.held_each(ids, &key_of).await;
        missing.sort();
        missing.dedup();
        if missing.is_empty() {
            return Ok(found);
        }

        // Wait on any keys already being fetched by another `fetch_each` before
        // registering our own keys, which prevents any wait cycle.
        let mut owned_senders: Vec<OwnedBatchKey>;
        let guard: BatchGuard;
        loop {
            let waiting: Vec<(String, BatchWaiter)> = {
                let mut map = self
                    .batch_flights
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut in_flight = Vec::new();
                for id in &missing {
                    let key = key_of(id);
                    if let Some(rx) = map.get(key.as_str()) {
                        in_flight.push((id.clone(), rx.clone()));
                    }
                }
                #[cfg(test)]
                if !in_flight.is_empty() {
                    let mut joined = self
                        .batch_joined_keys
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (id, _) in &in_flight {
                        joined.insert(key_of(id).as_str().to_owned());
                    }
                    self.batch_joined.notify_waiters();
                }
                if in_flight.is_empty() {
                    let mut keys = Vec::with_capacity(missing.len());
                    owned_senders = Vec::with_capacity(missing.len());
                    for id in &missing {
                        let key = key_of(id);
                        let (tx, rx) = tokio::sync::watch::channel(None);
                        map.insert(key.as_str().to_owned(), rx);
                        keys.push(key.as_str().to_owned());
                        owned_senders.push(OwnedBatchKey {
                            id: id.clone(),
                            key,
                            tx,
                        });
                    }
                    guard = BatchGuard {
                        flights: Arc::clone(&self.batch_flights),
                        keys,
                    };
                    break;
                }
                in_flight
            };

            let mut resolved = std::collections::HashSet::new();
            for (id, mut rx) in waiting {
                if let Ok(value) = rx.wait_for(|slot| slot.is_some()).await {
                    match value.as_ref() {
                        Some(Some(bytes)) => {
                            if let Ok(decoded) = serde_json::from_slice::<T>(bytes) {
                                found.insert(id.clone(), decoded);
                                resolved.insert(id);
                            }
                        }
                        Some(None) => {
                            resolved.insert(id);
                        }
                        None => {}
                    }
                }
            }
            missing.retain(|id| !resolved.contains(id));
            if missing.is_empty() {
                return Ok(found);
            }
        }

        let (answer, context) = degradation::scoped(fetch(missing)).await;
        let notes = notes_of(&context);
        relay(&notes, false);
        let clean = notes
            .iter()
            .all(|note| note.status == IntegrationStatus::Ok);
        let answer: HashMap<String, T> = answer?
            .into_iter()
            .map(|(id, value)| (id.to_lowercase(), value))
            .collect();
        for OwnedBatchKey { id, key, tx } in owned_senders {
            match answer.get(&id.to_lowercase()) {
                Some(value) => {
                    if let Ok(bytes) = serde_json::to_vec(value) {
                        self.store(&key, CacheKind::Found, Some(bytes.clone()), policy.fresh);
                        let _ = tx.send(Some(Some(bytes)));
                    }
                    found.insert(id, value.clone());
                }
                None if clean => {
                    self.store(&key, CacheKind::Missing, None, policy.miss);
                    let _ = tx.send(Some(None));
                }
                None => {}
            }
        }
        drop(guard);
        Ok(found)
    }

    /// `fresh`, less a part of [`SPREAD`] fixed by the key and this start,
    /// when it is long enough to be spread.
    fn spread(&self, key: &CacheKey, fresh: Duration) -> Duration {
        if fresh < SPREAD_FROM {
            return fresh;
        }
        let mut hasher = Sha256::new();
        hasher.update(self.salt.to_le_bytes());
        hasher.update(key.as_str().as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0_u8; 8];
        bytes.copy_from_slice(&digest[..8]);
        fresh.saturating_sub(Duration::from_secs(
            u64::from_le_bytes(bytes) % SPREAD.as_secs(),
        ))
    }

    /// Any answer held for `key` inside its keep time, fresh or stale.
    /// Never dials out. `Some(None)` is a stored "nothing there".
    pub async fn peek<T: DeserializeOwned>(&self, key: &CacheKey) -> Option<Option<T>> {
        self.kept(key).await.as_ref().and_then(decode)
    }

    /// Any fresh answer held for `key`, found or "nothing there". Never dials out.
    pub async fn peek_fresh<T: DeserializeOwned>(&self, key: &CacheKey) -> Option<Option<T>> {
        let now = self.clock.now_ms();
        self.kept(key)
            .await
            .filter(|row| row.fresh_until > now)
            .as_ref()
            .and_then(decode)
    }

    /// Any answer held for `key` whose age fits within `max_age` (for found
    /// rows) or whose own miss TTL is still fresh (so short negative caches
    /// never stretch to a longer caller window). Never dials out.
    pub async fn peek_within<T: DeserializeOwned>(
        &self,
        key: &CacheKey,
        max_age: Duration,
    ) -> Option<Option<T>> {
        let now = self.clock.now_ms();
        let max_age_ms = duration_ms(max_age);
        self.kept(key)
            .await
            .filter(|row| match row.kind {
                CacheKind::Found => now.saturating_sub(row.fetched_at) < max_age_ms,
                CacheKind::Missing => row.fresh_until > now,
            })
            .as_ref()
            .and_then(decode)
    }

    /// Whether a lookup of `key` is settled without asking: a found row
    /// inside its keep time that reads as `T`, or a fresh "nothing there".
    /// A stale "nothing there", and a row that does not read, are asked
    /// again. Never dials out.
    pub async fn settled<T: DeserializeOwned>(&self, key: &CacheKey) -> bool {
        let now = self.clock.now_ms();
        self.kept(key).await.is_some_and(|row| match row.kind {
            CacheKind::Found => decode::<T>(&row).is_some(),
            CacheKind::Missing => row.fresh_until > now,
        })
    }

    /// [`Self::peek`] for each of `keys`, in order, chunked at 500 keys per
    /// SQLite read turn.
    pub async fn peek_many<T: DeserializeOwned>(
        &self,
        keys: &[CacheKey],
    ) -> Vec<Option<Option<T>>> {
        const BATCH_CHUNK: usize = 500;
        let now = self.clock.now_ms();
        let mut out = Vec::with_capacity(keys.len());
        for chunk in keys.chunks(BATCH_CHUNK) {
            let names: Vec<&str> = chunk.iter().map(CacheKey::as_str).collect();
            for row in self.db.get_many(&names).await {
                out.push(
                    row.filter(|row| row.keep_until > now)
                        .as_ref()
                        .and_then(decode),
                );
            }
        }
        out
    }

    /// Whether a row under `key`, found or "nothing there", is inside its
    /// fresh time, so a fetch would not ask again. Never dials out.
    pub async fn fresh(&self, key: &CacheKey) -> bool {
        let now = self.clock.now_ms();
        self.kept(key)
            .await
            .is_some_and(|row| row.fresh_until > now)
    }

    /// The bytes of a fresh found row.
    pub async fn get_bytes(&self, key: &CacheKey) -> Option<Vec<u8>> {
        let now = self.clock.now_ms();
        self.kept(key)
            .await
            .filter(|row| row.fresh_until > now && row.kind == CacheKind::Found)
            .and_then(|row| row.value)
    }

    /// Store bytes as a found row, fresh for `ttl`. A zero `ttl` stores
    /// nothing.
    pub fn set_bytes(&self, key: &CacheKey, bytes: Vec<u8>, ttl: Duration) {
        if !ttl.is_zero() {
            self.store(key, CacheKind::Found, Some(bytes), ttl);
        }
    }

    /// Delete the rows under `keys` and wait for the commit, so a read
    /// right after fetches again.
    pub async fn forget(&self, keys: &[CacheKey]) {
        let keys = keys.iter().map(|key| key.as_str().to_owned()).collect();
        if let Err(error) = self.db.delete(keys).await {
            tracing::warn!(%error, "cached provider answers were not deleted");
        }
    }

    /// Delete every row. Answers how many went.
    pub async fn clear(&self) -> Result<u64, CacheError> {
        self.db.clear().await
    }

    /// Delete rows past their keep time.
    pub async fn sweep(&self) -> Result<u64, CacheError> {
        self.db.sweep(self.clock.now_ms()).await
    }

    /// Rows and bytes per source.
    pub async fn stats(&self) -> Vec<SourceStats> {
        self.db
            .stats()
            .await
            .into_iter()
            .filter_map(|usage| {
                Some(SourceStats {
                    source: Source::parse(&usage.source)?,
                    rows: usage.rows,
                    bytes: usage.bytes,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_kernel::test_support::ManualClock;

    fn store() -> (ProviderCacheStore, ManualClock) {
        let clock = ManualClock::at(1_000_000);
        (
            ProviderCacheStore::new(CacheDb::scratch(), Arc::new(clock.clone())),
            clock,
        )
    }

    async fn settle(store: &ProviderCacheStore) {
        store.forget(&[]).await;
    }

    fn key() -> CacheKey {
        CacheKey::new(Source::MusicBrainz, &["ns", "artist", "a"])
    }

    /// The same id twice, in any case, is kept as found: its second turn
    /// never writes "nothing there" over the first.
    #[tokio::test]
    async fn a_repeated_id_keeps_its_answer() {
        let (store, _) = store();
        let key_of = |id: &str| CacheKey::new(Source::ListenBrainz, &[&id.to_lowercase()]);
        let ids = ["AB".to_owned(), "ab".to_owned(), "ab".to_owned()];
        let found = store
            .fetch_each(&ids, key_of, Policy::SEARCH, |_| async {
                Ok::<_, String>(HashMap::from([("ab".to_owned(), 7_i64)]))
            })
            .await
            .unwrap();
        assert_eq!(found.get("ab"), Some(&7));
        settle(&store).await;
        let (held, missing) = store.held_each::<i64>(&ids, key_of).await;
        assert_eq!(held.get("ab"), Some(&7));
        assert!(missing.is_empty());
    }

    /// A fetch during which a provider call failed stores nothing, so an
    /// outage is never kept as "nothing there"; a clean answer is kept.
    #[tokio::test]
    async fn a_fetch_that_met_a_failure_stores_nothing() {
        let (store, _) = store();
        let failed = store
            .get_or_fetch(
                &key(),
                Policy::MUSICBRAINZ_ENTITY,
                RequestPriority::BackgroundSync,
                |_| async {
                    degradation::record_current("musicbrainz", IntegrationStatus::Error, false);
                    Ok::<_, String>(Fetched::<String>::Missing)
                },
            )
            .await;
        assert_eq!(failed, Ok(None));
        settle(&store).await;
        assert_eq!(store.peek::<String>(&key()).await, None);

        let found = store
            .get_or_fetch(
                &key(),
                Policy::MUSICBRAINZ_ENTITY,
                RequestPriority::BackgroundSync,
                |_| async { Ok::<_, String>(Fetched::Found("answer".to_owned())) },
            )
            .await;
        assert_eq!(found, Ok(Some("answer".to_owned())));
        settle(&store).await;
        assert_eq!(
            store.peek::<String>(&key()).await,
            Some(Some("answer".to_owned()))
        );
    }

    /// A found row settles a lookup only when it reads as the caller's
    /// type: one that does not is asked again, as a fetch would.
    #[tokio::test]
    async fn a_row_that_does_not_read_is_not_settled() {
        let (store, _) = store();
        let found = store
            .get_or_fetch(
                &key(),
                Policy::MUSICBRAINZ_ENTITY,
                RequestPriority::BackgroundSync,
                |_| async { Ok::<_, String>(Fetched::Found("answer".to_owned())) },
            )
            .await;
        assert_eq!(found, Ok(Some("answer".to_owned())));
        settle(&store).await;
        assert!(store.settled::<String>(&key()).await);
        assert!(!store.settled::<i64>(&key()).await);
    }

    /// A kept answer beats one the refresh could not finish: a "nothing
    /// there" found past a failure, and a part of the answer where the
    /// whole was kept, so an outage or a first page never blanks a page.
    #[tokio::test]
    async fn a_kept_row_beats_an_unfinished_refresh() {
        let (store, clock) = store();
        let ask = |fetched: Fetched<String>, fails: bool| {
            let store = store.clone();
            async move {
                store
                    .get_or_fetch(
                        &key(),
                        Policy::MUSICBRAINZ_ENTITY,
                        RequestPriority::BackgroundSync,
                        move |_| async move {
                            if fails {
                                degradation::record_current(
                                    "musicbrainz",
                                    IntegrationStatus::Error,
                                    false,
                                );
                            }
                            Ok::<_, String>(fetched)
                        },
                    )
                    .await
            }
        };
        let kept = Some("whole".to_owned());
        assert_eq!(
            ask(Fetched::Found("whole".to_owned()), false).await,
            Ok(kept.clone())
        );
        settle(&store).await;
        clock.advance(duration_ms(Policy::MUSICBRAINZ_ENTITY.fresh) + 1);

        assert_eq!(ask(Fetched::Missing, true).await, Ok(kept.clone()));
        assert_eq!(
            ask(Fetched::Partial("part".to_owned()), false).await,
            Ok(kept.clone())
        );
        settle(&store).await;
        assert_eq!(store.peek::<String>(&key()).await, Some(kept));
    }

    /// Two concurrent `fetch_each` calls with overlapping ids coalesce on the
    /// in-flight batch so each id is only asked from the upstream once.
    #[tokio::test]
    async fn fetch_each_coalesces_concurrent_overlapping_ids() {
        use std::sync::atomic::AtomicUsize;

        struct ReleaseOnDrop(Arc<tokio::sync::Notify>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                self.0.notify_waiters();
            }
        }

        let (store, _) = store();
        let calls = Arc::new(AtomicUsize::new(0));
        let asked_a = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        let _release_gate = ReleaseOnDrop(Arc::clone(&gate));
        let entered = Arc::new(tokio::sync::Notify::new());

        let s1 = store.clone();
        let c1 = Arc::clone(&calls);
        let a1 = Arc::clone(&asked_a);
        let g1 = Arc::clone(&gate);
        let e1 = Arc::clone(&entered);
        let first = tokio::spawn(async move {
            let ids = vec!["a".to_owned(), "b".to_owned()];
            s1.fetch_each(
                &ids,
                |id| CacheKey::new(Source::ListenBrainz, &["batch_test", id]),
                Policy::LISTENBRAINZ_ARTIST,
                move |missing| async move {
                    c1.fetch_add(1, Ordering::SeqCst);
                    if missing.iter().any(|id| id == "a") {
                        a1.fetch_add(1, Ordering::SeqCst);
                    }
                    let released = g1.notified();
                    tokio::pin!(released);
                    released.as_mut().enable();
                    e1.notify_one();
                    tokio::time::timeout(Duration::from_secs(5), released)
                        .await
                        .expect("test released first batch fetch");
                    let map: HashMap<String, u32> = missing
                        .into_iter()
                        .map(|id| (id.clone(), if id == "a" { 10 } else { 20 }))
                        .collect();
                    Ok::<_, String>(map)
                },
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("first batch fetch entered");

        let s2 = store.clone();
        let c2 = Arc::clone(&calls);
        let a2 = Arc::clone(&asked_a);
        let second = tokio::spawn(async move {
            let ids = vec!["a".to_owned(), "c".to_owned()];
            s2.fetch_each(
                &ids,
                |id| CacheKey::new(Source::ListenBrainz, &["batch_test", id]),
                Policy::LISTENBRAINZ_ARTIST,
                move |missing| async move {
                    c2.fetch_add(1, Ordering::SeqCst);
                    if missing.iter().any(|id| id == "a") {
                        a2.fetch_add(1, Ordering::SeqCst);
                    }
                    let map: HashMap<String, u32> =
                        missing.into_iter().map(|id| (id.clone(), 30)).collect();
                    Ok::<_, String>(map)
                },
            )
            .await
        });

        let key_a = CacheKey::new(Source::ListenBrainz, &["batch_test", "a"]);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let notified = store.batch_joined.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let joined = store
                    .batch_joined_keys
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains(key_a.as_str());
                if joined {
                    break;
                }
                notified.await;
            }
        })
        .await
        .expect("second batch coalesced onto overlapping id 'a'");
        gate.notify_waiters();

        let r1 = first.await.unwrap().unwrap();
        let r2 = second.await.unwrap().unwrap();
        assert_eq!(r1.get("a"), Some(&10));
        assert_eq!(r1.get("b"), Some(&20));
        assert_eq!(r2.get("a"), Some(&10));
        assert_eq!(r2.get("c"), Some(&30));
        assert_eq!(
            asked_a.load(Ordering::SeqCst),
            1,
            "overlapping id 'a' must only be fetched once"
        );
    }

    /// An expired "nothing there" row inside the keep window never masks an
    /// upstream error as a fresh miss.
    #[tokio::test]
    async fn an_expired_missing_row_does_not_swallow_upstream_errors() {
        let (store, clock) = store();
        let initial = store
            .get_or_fetch(
                &key(),
                Policy::MUSICBRAINZ_ENTITY,
                RequestPriority::BackgroundSync,
                |_| async { Ok::<_, String>(Fetched::<String>::Missing) },
            )
            .await;
        assert_eq!(initial, Ok(None));
        settle(&store).await;
        assert_eq!(store.peek::<String>(&key()).await, Some(None));

        // Advance past the miss fresh TTL while still inside the keep window.
        clock.advance(duration_ms(Policy::MUSICBRAINZ_ENTITY.miss) + 1);
        let outage = store
            .get_or_fetch(
                &key(),
                Policy::MUSICBRAINZ_ENTITY,
                RequestPriority::BackgroundSync,
                |_| async { Err::<Fetched<String>, _>("503 unavailable".to_owned()) },
            )
            .await;
        assert_eq!(outage, Err("503 unavailable".to_owned()));
    }

    #[tokio::test]
    async fn peek_within_and_chunked_batch_reads() {
        let (store, clock) = store();
        let found_key = CacheKey::new(Source::MusicBrainz, &["ns", "artist_rgs", "found"]);
        let miss_key = CacheKey::new(Source::MusicBrainz, &["ns", "artist_rgs", "miss"]);
        store.keep(
            &found_key,
            Policy::DISCOGRAPHY,
            &Fetched::Found("ok".to_owned()),
        );
        store.keep(&miss_key, Policy::DISCOGRAPHY, &Fetched::<String>::Missing);
        settle(&store).await;

        let seven_days = Duration::from_secs(7 * 24 * 3_600);
        // Advance 4 days: past 3-day DISCOGRAPHY fresh TTL, inside 7-day window.
        clock.advance(4 * 24 * 3_600 * 1_000);
        assert_eq!(
            store.peek_within::<String>(&found_key, seven_days).await,
            Some(Some("ok".to_owned())),
            "found row inside max_age is accepted past its 3d fresh TTL"
        );
        assert_eq!(
            store.peek_within::<String>(&miss_key, seven_days).await,
            None,
            "6h miss must not stretch to 7d max_age"
        );

        // Advance past 7 days total: found row is now outside max_age.
        clock.advance(4 * 24 * 3_600 * 1_000);
        assert_eq!(
            store.peek_within::<String>(&found_key, seven_days).await,
            None,
            "found row older than max_age must miss"
        );

        // > 500 keys chunk cleanly in both peek_many and held_each.
        let ids: Vec<String> = (0..525).map(|i| format!("id-{i:04}")).collect();
        let keys: Vec<CacheKey> = ids
            .iter()
            .map(|id| CacheKey::new(Source::MusicBrainz, &["batch", id]))
            .collect();
        for (i, key) in keys.iter().enumerate() {
            if i % 3 == 0 {
                store.keep(key, Policy::RECORDING_TO_GROUP, &Fetched::Found(i as u32));
            } else if i % 3 == 1 {
                store.keep(key, Policy::RECORDING_TO_GROUP, &Fetched::<u32>::Missing);
            }
        }
        settle(&store).await;

        let peeked = store.peek_many::<u32>(&keys).await;
        assert_eq!(peeked.len(), 525);
        assert_eq!(peeked[0], Some(Some(0)));
        assert_eq!(peeked[1], Some(None));
        assert_eq!(peeked[2], None);
        assert_eq!(peeked[522], Some(Some(522)));

        let (held, missing) = store
            .held_each::<u32>(&ids, |id| {
                CacheKey::new(Source::MusicBrainz, &["batch", id])
            })
            .await;
        assert_eq!(held.len(), 175);
        assert_eq!(missing.len(), 175);
        assert_eq!(held.get("id-0522"), Some(&522));
        assert!(missing.iter().any(|id| id == "id-0524"));
    }
}
