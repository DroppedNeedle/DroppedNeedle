//! Lyrics for the web player, the player apps and Library Management.
//!
//! [`LyricsService`] answers the player route and both compat APIs: the
//! lyrics a track's file carries first, then, while the lyrics switch is
//! on, the online answer. [`OnlineLyrics`] is that online answer, and
//! Library Management asks it directly: LRCLIB's answer kept in the
//! metadata cache (found 30 days, missing a day; separate entries per custom
//! self-hosted origin), else LRCLIB through its executor. Self-hosted servers
//! configured in Settings run unpaced under `lrclib-custom` (up to 4 in flight,
//! still respecting `429 Retry-After` pauses). A 429 cools that row's limiter,
//! and every caller is held until the wait it named has passed. A lookup that
//! failed stores nothing. An answer with word timings is served with them
//! ([`candidate_lyrics`]); Library Management reads only its text.
//!
//! A player app asks for lyrics once per track whenever it syncs (Music
//! Assistant every 12 hours), so on `lrclib.net` the lookups an app starts are
//! capped per person ([`APP_LOOKUPS_PER_HOUR`]): an answer the cache keeps is
//! used as it is, and past the cap a track with neither has none until the
//! hour turns. At most 1,440 LRCLIB calls a day per person from the apps.
//! Self-hosted servers and the web player are not capped.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{
    LyricsSettings, is_public_lrclib_host, normalize_lrclib_base_url,
};
use droppedneedle_library::tags::lyrics::{LineInput, Lyrics, LyricsRefused, Piece, parse_lyrics};
use droppedneedle_media::stream::local_files::LibraryFiles;
use droppedneedle_providers::degradation::{IntegrationStatus, record_current};
use droppedneedle_providers::lrclib::{LrclibClient, LyricsCandidate, WordSynced, signature_text};
use droppedneedle_providers::{
    CacheKey, Fetched, Policy, ProviderCacheStore, ProviderError, Providers, RequestPriority,
    Source,
};

use crate::local::file_lyrics;
use crate::local::store::LocalCatalog;
use crate::local::stores::{BoxFuture, LyricsPort, StoreError};

/// Source name for logs and the degradation registry.
const LRCLIB: &str = "lrclib";

/// How long LRCLIB's answer is kept: lyrics found 30 days, none a day.
const LYRICS_POLICY: Policy = Policy {
    fresh: Duration::from_secs(30 * 24 * 3_600),
    miss: Duration::from_secs(24 * 3_600),
};

/// Online lookups a player app may start for one person in an hour.
pub const APP_LOOKUPS_PER_HOUR: u32 = 60;

/// The window [`APP_LOOKUPS_PER_HOUR`] counts in, milliseconds.
const APP_LOOKUP_WINDOW_MS: i64 = 3_600_000;

/// Why an online lookup gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LyricsError {
    /// LRCLIB asked for a pause and it has not passed; nothing was sent.
    Resting,
    /// LRCLIB failed.
    Failed(ProviderError),
}

/// One track as LRCLIB matches it.
#[derive(Debug, Clone, Copy)]
pub struct LyricsQuery<'a> {
    /// Track title.
    pub title: &'a str,
    /// Track artist.
    pub artist: &'a str,
    /// Album title.
    pub album: &'a str,
    /// Track length in seconds.
    pub duration_secs: f64,
}

/// LRCLIB's answers, through the metadata cache.
#[derive(Debug, Clone)]
pub struct OnlineLyrics {
    lrclib: LrclibClient,
    cache: ProviderCacheStore,
    switch: Live<LyricsSettings>,
}

impl OnlineLyrics {
    /// LRCLIB through the providers' client and cache. `switch` is the
    /// player's lyrics setting, read per call by [`LyricsService`].
    #[must_use]
    pub fn new(providers: &Providers, switch: Live<LyricsSettings>) -> Self {
        Self {
            lrclib: providers.lrclib.clone(),
            cache: providers.cache.clone(),
            switch,
        }
    }

    /// Whether the configured LRCLIB server is a self-hosted host (not
    /// `lrclib.net`).
    #[must_use]
    pub fn is_self_hosted(&self) -> bool {
        let Ok(settings) = self.switch.get() else {
            return false;
        };
        settings
            .base_url
            .as_deref()
            .and_then(|raw| normalize_lrclib_base_url(raw).ok().flatten())
            .is_some_and(|normalized| custom_origin(Some(&normalized)).is_some())
    }

    fn custom_base(&self) -> Result<Option<String>, LyricsError> {
        let settings = self.switch.get().map_err(|error| {
            tracing::warn!(%error, "cannot read lyrics settings; online lyrics unavailable");
            LyricsError::Failed(ProviderError::Invalid {
                provider: LRCLIB,
                reason: "lyrics settings could not be read",
            })
        })?;
        match settings.base_url.as_deref() {
            Some(raw) => normalize_lrclib_base_url(raw).map_err(|_| {
                LyricsError::Failed(ProviderError::Invalid {
                    provider: LRCLIB,
                    reason: "the provider address is not usable",
                })
            }),
            None => Ok(None),
        }
    }

    /// LRCLIB's exact match for `query` at `priority`. `None` when LRCLIB
    /// has none, and without asking when the length rounds to nothing or
    /// the title or artist is blank: the length is a required match key.
    ///
    /// # Errors
    ///
    /// [`LyricsError`] when settings are unreadable or invalid, or when
    /// LRCLIB is resting or failed and no kept answer stands in.
    pub async fn lookup(
        &self,
        query: LyricsQuery<'_>,
        priority: RequestPriority,
    ) -> Result<Option<LyricsCandidate>, LyricsError> {
        let custom_base = self.custom_base()?;
        let Some((key, duration)) = cache_key(query, custom_base.as_deref()) else {
            return Ok(None);
        };
        let client = self.lrclib.clone();
        let (title, artist, album) = (
            query.title.to_owned(),
            query.artist.to_owned(),
            query.album.to_owned(),
        );
        self.cache
            .get_or_fetch(&key, LYRICS_POLICY, priority, move |priority| async move {
                // A resting LRCLIB is not waited out.
                if !client
                    .limiter_for(custom_base.as_deref())
                    .cooling_for()
                    .is_zero()
                {
                    return Err(LyricsError::Resting);
                }
                match client
                    .get_exact_lyrics_at(
                        custom_base.as_deref(),
                        &title,
                        &artist,
                        &album,
                        duration,
                        priority,
                    )
                    .await
                {
                    Ok(found) => Ok(match found.candidate.filter(|_| found.found) {
                        Some(candidate) => Fetched::Found(candidate),
                        None => Fetched::Missing,
                    }),
                    Err(ProviderError::RateLimited { .. }) => Err(LyricsError::Resting),
                    Err(error) => Err(LyricsError::Failed(error)),
                }
            })
            .await
    }

    /// The answer the cache keeps for `query`, found or "nothing there",
    /// fresh or stale; `None` when it keeps none or settings cannot be read.
    /// Never dials out.
    pub async fn kept(&self, query: LyricsQuery<'_>) -> Option<Option<LyricsCandidate>> {
        let custom_base = self.custom_base().ok()?;
        let Some((key, _)) = cache_key(query, custom_base.as_deref()) else {
            return Some(None);
        };
        self.cache.peek(&key).await
    }
}

/// The custom origin string to isolate cache keys by, or `None` when using
/// the default/public `lrclib.net` host (preserving existing cache keys).
fn custom_origin(base: Option<&str>) -> Option<&str> {
    let raw = base?.trim();
    let parsed = reqwest::Url::parse(raw).ok()?;
    (!is_public_lrclib_host(&parsed)).then_some(raw)
}

/// The cache key and whole-second length LRCLIB matches `query` by;
/// `None` when the length rounds to nothing or the title or artist is
/// blank, so there is nothing to ask.
fn cache_key(query: LyricsQuery<'_>, custom_base: Option<&str>) -> Option<(CacheKey, u32)> {
    let duration = query.duration_secs.round();
    if !duration.is_finite()
        || duration < 1.0
        || query.title.trim().is_empty()
        || query.artist.trim().is_empty()
    {
        return None;
    }
    let duration = duration as u32;
    let title = signature_text(query.title);
    let artist = signature_text(query.artist);
    let album = signature_text(query.album);
    let duration_str = duration.to_string();
    let key = match custom_origin(custom_base) {
        Some(origin) => CacheKey::hashed(
            Source::Lrclib,
            "get",
            &[origin, &title, &artist, &album, &duration_str],
        ),
        None => CacheKey::hashed(
            Source::Lrclib,
            "get",
            &[&title, &artist, &album, &duration_str],
        ),
    };
    Some((key, duration))
}

/// The online answer [`LyricsService`] falls back to: [`OnlineLyrics`] in
/// the app. A trait because LRCLIB is an outside service, which a test
/// rig that never reaches it leaves out.
pub trait OnlineLyricsSource: Send + Sync {
    /// Whether online lookups are on now.
    fn switched_on(&self) -> bool;

    /// Whether lookups target a self-hosted server instead of `lrclib.net`.
    fn is_self_hosted(&self) -> bool {
        false
    }

    /// The match for `query` at `priority` (see [`OnlineLyrics::lookup`]).
    fn lookup<'a>(
        &'a self,
        query: LyricsQuery<'a>,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<LyricsCandidate>, LyricsError>>;

    /// The answer kept for `query` without asking (see
    /// [`OnlineLyrics::kept`]). A source that keeps nothing has none.
    fn kept<'a>(
        &'a self,
        _query: LyricsQuery<'a>,
    ) -> BoxFuture<'a, Option<Option<LyricsCandidate>>> {
        Box::pin(async { None })
    }
}

impl OnlineLyricsSource for OnlineLyrics {
    /// The player's lyrics switch. Off when the section cannot be read.
    fn switched_on(&self) -> bool {
        self.switch
            .get()
            .map(|settings| settings.enabled)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "cannot read lyrics settings; online lyrics off");
                false
            })
    }

    fn is_self_hosted(&self) -> bool {
        OnlineLyrics::is_self_hosted(self)
    }

    fn lookup<'a>(
        &'a self,
        query: LyricsQuery<'a>,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<LyricsCandidate>, LyricsError>> {
        Box::pin(OnlineLyrics::lookup(self, query, priority))
    }

    fn kept<'a>(
        &'a self,
        query: LyricsQuery<'a>,
    ) -> BoxFuture<'a, Option<Option<LyricsCandidate>>> {
        Box::pin(OnlineLyrics::kept(self, query))
    }
}

/// How many online lookups each person's apps started in the current
/// hour, from its first one. Held in memory, so a restart starts afresh.
struct AppLookups {
    clock: Arc<dyn Clock>,
    taken: Mutex<HashMap<String, (i64, u32)>>,
}

impl AppLookups {
    fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            taken: Mutex::new(HashMap::new()),
        }
    }

    /// Spend one of `user_id`'s lookups; false once the hour's are spent.
    fn take(&self, user_id: &str) -> bool {
        let now = self.clock.now_ms();
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        taken.retain(|_, (since, _)| now - *since < APP_LOOKUP_WINDOW_MS);
        let (_, count) = taken.entry(user_id.to_owned()).or_insert((now, 0));
        if *count >= APP_LOOKUPS_PER_HOUR {
            return false;
        }
        *count += 1;
        true
    }
}

/// The lyrics behind the player route and the compat APIs.
///
/// A track the lyrics sweep marked is read from its file. Otherwise, while
/// the switch is on, the catalog's title, artist, album and length are
/// looked up online at user priority. A failed or resting lookup reads as
/// absent with the cause logged; a database error is an error. A player
/// app's lookups are capped per person (see the module notes).
pub struct LyricsService {
    catalog: LocalCatalog,
    files: LibraryFiles,
    online: Arc<dyn OnlineLyricsSource>,
    app_lookups: AppLookups,
}

impl LyricsService {
    /// File lyrics over `catalog` and `files`, then `online`, the apps'
    /// lookups counted on `clock`.
    #[must_use]
    pub fn new(
        catalog: LocalCatalog,
        files: LibraryFiles,
        online: Arc<dyn OnlineLyricsSource>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            catalog,
            files,
            online,
            app_lookups: AppLookups::new(clock),
        }
    }

    /// The file's lyrics, else, while the switch is on, the online answer;
    /// for a player app (`app_user`), only a kept answer or one of the
    /// person's capped lookups.
    async fn read(
        &self,
        track_id: &str,
        app_user: Option<&str>,
    ) -> Result<Option<Lyrics>, StoreError> {
        if let Some(doc) = file_lyrics::read(&self.catalog, &self.files, track_id).await? {
            return Ok(Some(doc));
        }
        if !self.online.switched_on() {
            return Ok(None);
        }
        self.online(track_id, app_user).await
    }

    async fn online(
        &self,
        track_id: &str,
        app_user: Option<&str>,
    ) -> Result<Option<Lyrics>, StoreError> {
        let track = self
            .catalog
            .get_track(track_id)
            .await
            .map_err(|error| StoreError::Internal(error.to_string()))?;
        let Some(track) = track else {
            return Ok(None);
        };
        let Some(duration_secs) = track.duration_seconds else {
            return Ok(None);
        };
        let query = LyricsQuery {
            title: &track.title,
            artist: &track.artist_name,
            album: &track.album_title,
            duration_secs,
        };
        let answer = match app_user {
            None => {
                self.online
                    .lookup(query, RequestPriority::UserInitiated)
                    .await
            }
            Some(user_id) => match self.online.kept(query).await {
                Some(kept) => Ok(kept),
                None if self.online.is_self_hosted() || self.app_lookups.take(user_id) => {
                    self.online
                        .lookup(query, RequestPriority::UserInitiated)
                        .await
                }
                None => Ok(None),
            },
        };
        let candidate = match answer {
            Ok(Some(candidate)) => candidate,
            Ok(None) => return Ok(None),
            Err(error) => {
                tracing::debug!(?error, "online lyrics degraded to absence");
                record_current(LRCLIB, IntegrationStatus::Error, false);
                return Ok(None);
            }
        };
        match candidate_lyrics(&candidate) {
            Ok(parsed) => Ok(parsed),
            Err(refused) => {
                tracing::debug!(cause = %refused, "online lyrics unusable; reading as absent");
                record_current(LRCLIB, IntegrationStatus::Error, false);
                Ok(None)
            }
        }
    }
}

/// The lyrics an LRCLIB answer gives: its word timings when it has them,
/// else its plain and synced text. A line's words are its pieces, joined
/// as they are (each word carries the space after it), as LRCLIB joins
/// them; a line without words is its text at its start.
///
/// # Errors
///
/// [`LyricsRefused`] when the plain or synced text is refused.
pub fn candidate_lyrics(candidate: &LyricsCandidate) -> Result<Option<Lyrics>, LyricsRefused> {
    if let Some(lyrics) = candidate.word_synced.as_ref().and_then(word_synced_lyrics) {
        return Ok(Some(lyrics));
    }
    parse_lyrics(
        candidate.plain_lyrics.as_deref(),
        candidate.synced_lyrics.as_deref(),
    )
}

/// Word-synced lines through the line builder. `None` when they give no
/// text or pass the size limit.
fn word_synced_lyrics(word_synced: &WordSynced) -> Option<Lyrics> {
    let lines = word_synced
        .lines
        .iter()
        .map(|line| {
            let last_word_end = line
                .words
                .iter()
                .rev()
                .find(|word| !word.text.trim().is_empty())
                .and_then(|word| word.end_ms);
            LineInput {
                start_ms: Some(line.start_ms),
                end_ms: line.end_ms.or(last_word_end),
                pieces: if line.words.is_empty() {
                    vec![Piece::plain(line.text.as_str())]
                } else {
                    line.words
                        .iter()
                        .map(|word| Piece::timed(word.text.as_str(), word.start_ms, word.end_ms))
                        .collect()
                },
            }
        })
        .collect();
    Lyrics::from_lines(lines)
}

impl LyricsPort for LyricsService {
    fn get<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<Option<Lyrics>, StoreError>> {
        Box::pin(self.read(track_id, None))
    }

    fn get_for_app<'a>(
        &'a self,
        track_id: &'a str,
        user_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Lyrics>, StoreError>> {
        Box::pin(self.read(track_id, Some(user_id)))
    }
}

#[cfg(test)]
mod tests {
    use droppedneedle_providers::lrclib::{
        LyricsCandidate, SyncedWord, WordSynced, WordSyncedLine,
    };

    use super::candidate_lyrics;

    #[test]
    fn word_synced_candidate_preserves_cue_and_line_end_times() {
        let candidate = LyricsCandidate {
            provider_id: 42,
            track_name: "Demo".to_owned(),
            artist_name: "Artist".to_owned(),
            album_name: "Album".to_owned(),
            duration_seconds: 120.0,
            instrumental: false,
            plain_lyrics: Some("hello world".to_owned()),
            synced_lyrics: Some("[00:01.00] hello world".to_owned()),
            word_synced: Some(WordSynced {
                lines: vec![
                    WordSyncedLine {
                        text: "hello world".to_owned(),
                        start_ms: 1_000,
                        end_ms: Some(2_500),
                        words: vec![
                            SyncedWord {
                                text: "hello ".to_owned(),
                                start_ms: 1_000,
                                end_ms: None,
                            },
                            SyncedWord {
                                text: "world".to_owned(),
                                start_ms: 1_600,
                                end_ms: None,
                            },
                        ],
                    },
                    WordSyncedLine {
                        text: "final beat".to_owned(),
                        start_ms: 3_000,
                        end_ms: None,
                        words: vec![
                            SyncedWord {
                                text: "final ".to_owned(),
                                start_ms: 3_000,
                                end_ms: Some(3_400),
                            },
                            SyncedWord {
                                text: "beat".to_owned(),
                                start_ms: 3_500,
                                end_ms: Some(4_100),
                            },
                        ],
                    },
                ],
            }),
            provider_revision: "rev".to_owned(),
        };

        let lyrics = candidate_lyrics(&candidate)
            .expect("valid candidate")
            .expect("word-synced lyrics");
        let lines = lyrics.main.lines();
        assert_eq!(lines.len(), 2);

        assert_eq!(lines[0].start_ms(), Some(1_000));
        assert_eq!(lines[0].end_ms(), Some(2_500));
        let cues0 = lines[0].cue_lines()[0].cues();
        assert_eq!(cues0.len(), 2);
        assert_eq!((cues0[0].start_ms(), cues0[0].end_ms()), (1_000, 1_600));
        assert_eq!((cues0[1].start_ms(), cues0[1].end_ms()), (1_600, 2_500));

        assert_eq!(lines[1].start_ms(), Some(3_000));
        assert_eq!(lines[1].end_ms(), Some(4_100));
        let cues1 = lines[1].cue_lines()[0].cues();
        assert_eq!(cues1.len(), 2);
        assert_eq!((cues1[0].start_ms(), cues1[0].end_ms()), (3_000, 3_400));
        assert_eq!((cues1[1].start_ms(), cues1[1].end_ms()), (3_500, 4_100));
    }

    #[test]
    fn word_synced_candidate_does_not_invert_end_ms_when_final_word_lacks_end() {
        let candidate = LyricsCandidate {
            provider_id: 43,
            track_name: "Demo".to_owned(),
            artist_name: "Artist".to_owned(),
            album_name: "Album".to_owned(),
            duration_seconds: 120.0,
            instrumental: false,
            plain_lyrics: Some("first second\nnext line".to_owned()),
            synced_lyrics: Some("[00:01.00] first second\n[00:03.00] next line".to_owned()),
            word_synced: Some(WordSynced {
                lines: vec![
                    WordSyncedLine {
                        text: "first second".to_owned(),
                        start_ms: 1_000,
                        end_ms: None,
                        words: vec![
                            SyncedWord {
                                text: "first ".to_owned(),
                                start_ms: 1_000,
                                end_ms: Some(1_500),
                            },
                            SyncedWord {
                                text: "second".to_owned(),
                                start_ms: 1_600,
                                end_ms: None,
                            },
                        ],
                    },
                    WordSyncedLine {
                        text: "next line".to_owned(),
                        start_ms: 3_000,
                        end_ms: Some(4_000),
                        words: vec![
                            SyncedWord {
                                text: "next ".to_owned(),
                                start_ms: 3_000,
                                end_ms: Some(3_400),
                            },
                            SyncedWord {
                                text: "line".to_owned(),
                                start_ms: 3_500,
                                end_ms: Some(4_000),
                            },
                        ],
                    },
                ],
            }),
            provider_revision: "rev".to_owned(),
        };

        let lyrics = candidate_lyrics(&candidate)
            .expect("valid candidate")
            .expect("word-synced lyrics");
        let lines = lyrics.main.lines();
        assert_eq!(lines.len(), 2);
        // Must NOT grab word[0].end_ms (1_500) before word[1].start_ms (1_600).
        assert_eq!(lines[0].end_ms(), None);
        let cues0 = lines[0].cue_lines()[0].cues();
        assert_eq!(cues0.len(), 2);
        assert_eq!((cues0[0].start_ms(), cues0[0].end_ms()), (1_000, 1_500));
        assert_eq!((cues0[1].start_ms(), cues0[1].end_ms()), (1_600, 3_000));
    }
}
