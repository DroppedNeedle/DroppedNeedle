//! Newznab indexer search: fan-out across the configured indexers, the
//! query ladder and the result pool.
//!
//! Each indexer is called through its client in the providers crate
//! ([`NewznabClient`]), which paces it, honours its `Retry-After` and
//! "limit reached" answers and holds it to the daily caps it reports.
//! [`NewznabIndexer`] fans one logical search across the configured
//! indexers: caps-gated query strategy, the 202 `t=music` → `t=search`
//! fallback, the punctuation-normalized retry ladder (#259), search
//! caching, and cross-indexer dedup by the (title, size) identity. Every
//! search names its priority: a person's search is user priority, the
//! download worker's background.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppedneedle_library::matching::strings::strip_edition_words;
use futures_util::future::{BoxFuture, join_all};
use unicode_normalization::UnicodeNormalization;

use super::indexer::{Indexer, IndexerQuery};
use crate::downloads::source_tag::SourceTag;
use crate::slskd::query::{fold_latin_diacritics, primary_artist, stripped_album_title};
use droppedneedle_providers::{ProviderError, RequestPriority, Singleflight};

pub use droppedneedle_providers::newznab::{
    NewznabApiLimits, NewznabCaps, NewznabCategory, NewznabClient, NewznabError,
    NewznabSubcategory, UsenetRelease, days_from_civil, parse_rfc2822_date,
};

/// One tagged search hit from any [`Indexer`](super::indexer::Indexer).
#[derive(Debug, Clone)]
pub struct IndexerResult {
    /// Always [`SourceTag::Usenet`]: every indexer feeds SABnzbd.
    pub source: SourceTag,
    /// The release.
    pub usenet: UsenetRelease,
}

/// Cross-indexer release identity: normalised title + size bucketed to the
/// MB, joined by the unit separator. Trivial
/// spacing/case differences dedup together; a byte or two of size jitter
/// doesn't split the identity.
pub fn usenet_identity(title: &str, size_bytes: u64) -> String {
    let mut norm = String::with_capacity(title.len());
    let mut gap = false;
    for word in title.split_whitespace() {
        if gap {
            norm.push(' ');
        }
        gap = true;
        norm.push_str(&word.to_ascii_lowercase());
    }
    format!("{norm}\u{1f}{}", size_bytes / (1024 * 1024))
}

// ---------------------------------------------------------------------------
// Query normalization (issue #259).
// ---------------------------------------------------------------------------

/// Characters a scene release name never carries. A canonical MusicBrainz
/// title like "Honestly, Nevermind" must also be searchable without them:
/// live-verified NZBGeek behavior returns 0 releases for the comma query
/// and 3 lossless for the stripped one. Survivors are removed (not
/// spaced), so "Man's" becomes "Mans" exactly the way scene names drop
/// the apostrophe.
const QUERY_STRIP: [char; 8] = [',', '\'', '"', '?', '!', ';', ':', '&'];

/// Fold one typographic quote to ASCII.
fn fold_quote(ch: char) -> char {
    match ch {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' | '\u{2035}' | '`'
        | '\u{00B4}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{00AB}' | '\u{00BB}' | '\u{201E}' | '\u{201F}' => '"',
        _ => ch,
    }
}

/// Punctuation-normalized free-text query rung. Outbound-query-only: the
/// canonical title still flows untouched to the scorer/import and to the
/// structured `t=music` params. Idempotent, no-op on clean input.
pub fn normalize_newznab_query(query: &str) -> String {
    let folded: String = query.chars().map(fold_quote).collect();
    let stripped: String = folded
        .chars()
        .filter(|ch| !QUERY_STRIP.contains(ch))
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Spell one German letter the way a scene release name does. Returns
/// false for every other character.
fn fold_german(ch: char, out: &mut String) -> bool {
    let spelled = match ch {
        'ä' => "ae",
        'ö' => "oe",
        'ü' => "ue",
        'ß' => "ss",
        'Ä' => "Ae",
        'Ö' => "Oe",
        'Ü' => "Ue",
        'ẞ' => "SS",
        _ => return false,
    };
    out.push_str(spelled);
    true
}

/// German umlaut/ß spelling fold for the retry ladder (#711): the indexer
/// answers a search for `Zum Glueck in die Zukunft` and returns nothing for
/// the diacritic form `Glück`. Composes NFD input first so decomposed
/// umlauts fold too. Idempotent, no-op when no German letter is present.
pub(crate) fn fold_german_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut changed = false;
    for ch in query.nfc() {
        if fold_german(ch, &mut out) {
            changed = true;
        } else {
            out.push(ch);
        }
    }
    if changed { out } else { query.to_owned() }
}

/// Deduplicated retry rungs after the canonical query:
/// 1. punctuation-stripped (#259),
/// 2. general ASCII diacritic fold (`Sigur Rós` -> `Sigur Ros`),
/// 3. German umlaut/ß spelling fold (#711, `Zum Glück` -> `Zum Glueck`),
/// 4. edition- and subtitle-stripped album title (when `is_album`), plus its
///    punctuation/diacritic folds if distinct.
pub(crate) fn newznab_retry_queries(primary: &str, subject: &str, is_album: bool) -> Vec<String> {
    let canonical = format!("{primary} {subject}");
    let canonical = canonical.trim();
    if canonical.is_empty() {
        return Vec::new();
    }
    let mut rungs = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(canonical.to_lowercase());
    let push = |rungs: &mut Vec<String>, seen: &mut HashSet<String>, candidate: &str| {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
            rungs.push(trimmed.to_owned());
        }
    };

    let punctuation = normalize_newznab_query(canonical);
    push(&mut rungs, &mut seen, &punctuation);

    let ascii = fold_latin_diacritics(&punctuation);
    push(&mut rungs, &mut seen, &ascii);

    let german = fold_german_query(&punctuation);
    push(&mut rungs, &mut seen, &german);

    if is_album {
        let paren_and_sub = stripped_album_title(subject);
        let edition_only = strip_edition_words(subject);
        let both = strip_edition_words(&paren_and_sub);
        let norm_paren = normalize_newznab_query(&paren_and_sub).to_lowercase();
        let norm_edition = normalize_newznab_query(&edition_only).to_lowercase();
        let candidates = if norm_edition == norm_paren {
            [paren_and_sub, both, edition_only]
        } else {
            [edition_only, paren_and_sub, both]
        };
        for variant in candidates {
            if variant.is_empty() {
                continue;
            }
            let joined = format!("{primary} {variant}");
            let norm = normalize_newznab_query(joined.trim());
            if !norm.is_empty() {
                push(&mut rungs, &mut seen, &norm);
                let folded = fold_latin_diacritics(&norm);
                push(&mut rungs, &mut seen, &folded);
                let german_folded = fold_german_query(&norm);
                push(&mut rungs, &mut seen, &german_folded);
            }
        }
    }
    rungs
}

// ---------------------------------------------------------------------------
// Fan-out indexer.
// ---------------------------------------------------------------------------

/// Newznab "No such function": fall back `t=music` → `t=search`.
const UNKNOWN_FUNCTION: i32 = 202;
/// `(indexer id, query, effective year, effective use_music)` → expiry + pooled releases.
type SearchCacheKey = (String, String, Option<i32>, bool);
type SearchCache = Mutex<HashMap<SearchCacheKey, (Instant, Vec<UsenetRelease>)>>;

#[derive(Debug, Clone, Copy)]
struct FanOutMeta {
    clean: bool,
    used_music: bool,
    sent_year: bool,
}

struct SearchOneResult {
    releases: Vec<UsenetRelease>,
    clean: bool,
    used_music: bool,
    sent_year: bool,
}

/// One configured indexer paired with its client. A runtime holder the
/// wiring builds from settings; never serialised.
pub struct NewznabIndexerEntry {
    /// The indexer's client.
    pub client: NewznabClient,
    /// Indexer id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Categories to search.
    pub categories: Vec<i32>,
    /// Disabled indexers never search.
    pub enabled: bool,
    /// Lower wins dedup ties.
    pub priority: u32,
    /// Page limit requested (clamped to caps).
    pub limit: u32,
}

/// Fans one logical search across the N configured Newznab indexers.
///
/// Per indexer: caps-gated query strategy (structured `t=music` only when
/// caps advertises audio-search with artist/album params, else free-text
/// `t=search`) and a short-TTL search cache so fan-out + failover +
/// auto-retry don't each re-hit the daily API budget. Pacing, rate limits
/// and the daily caps are the client's. Results pool and dedup by the
/// normalised (title, size) identity, the higher-priority indexer's copy
/// winning. One indexer erroring never fails the fan-out.
pub struct NewznabIndexer {
    entries: Vec<NewznabIndexerEntry>,
    search_cache_ttl: Duration,
    caps_cache_ttl: Duration,
    caps_cache: Arc<Mutex<HashMap<String, (Instant, NewznabCaps)>>>,
    search_cache: SearchCache,
    /// Searches on the wire, by cache key: identical ones share a call.
    searches: Singleflight<(Vec<UsenetRelease>, bool), NewznabError>,
}

impl NewznabIndexer {
    /// Build over the configured entries (sorted: higher priority first,
    /// so dedup keeps the preferred copy).
    pub fn new(
        mut entries: Vec<NewznabIndexerEntry>,
        search_cache_ttl: Duration,
        caps_cache_ttl: Duration,
    ) -> Self {
        entries.sort_by_key(|entry| entry.priority);
        NewznabIndexer {
            entries,
            search_cache_ttl,
            caps_cache_ttl,
            caps_cache: Arc::new(Mutex::new(HashMap::new())),
            search_cache: Mutex::new(HashMap::new()),
            searches: Singleflight::new(),
        }
    }

    /// Configured means at least one entry is enabled.
    pub fn is_configured(&self) -> bool {
        self.entries.iter().any(|entry| entry.enabled)
    }

    /// The shortest wait any enabled indexer's grabs ask for, when one is
    /// at its grab cap or resting. Read-only: asking spends no grab.
    #[must_use]
    pub fn grab_wait(&self) -> Option<Duration> {
        self.entries
            .iter()
            .filter(|entry| entry.enabled)
            .filter_map(|entry| entry.client.grab_wait())
            .min()
    }

    /// Album search: `primary_artist album` free text, structured `t=music`
    /// when caps allows it.
    pub async fn search_album(
        &self,
        artist_name: &str,
        album_title: &str,
        year: Option<i32>,
        priority: RequestPriority,
    ) -> Vec<IndexerResult> {
        let primary = primary_artist(artist_name);
        let query = format!("{primary} {album_title}");
        let query = query.trim().to_owned();
        self.search_with_ladder(
            &query,
            primary,
            Some(album_title),
            album_title,
            year,
            priority,
        )
        .await
        .into_iter()
        .map(|usenet| IndexerResult {
            source: SourceTag::Usenet,
            usenet,
        })
        .collect()
    }

    /// Track search: free-text `primary_artist track` only. There is no
    /// reliable single-track Usenet search; the orchestrator resolves a track
    /// to the album, and `album=None` keeps the structured path off here.
    pub async fn search_track(
        &self,
        artist_name: &str,
        track_title: &str,
        priority: RequestPriority,
    ) -> Vec<IndexerResult> {
        let primary = primary_artist(artist_name);
        let query = format!("{primary} {track_title}");
        let query = query.trim().to_owned();
        self.search_with_ladder(&query, primary, None, track_title, None, priority)
            .await
            .into_iter()
            .map(|usenet| IndexerResult {
                source: SourceTag::Usenet,
                usenet,
            })
            .collect()
    }

    /// Canonical query first; on a clean empty, drop `year` from structured
    /// `t=music`, then drop to free-text `t=search`, then normalized retry
    /// rungs (punctuation, ASCII diacritics, German spelling, edition-stripped
    /// album title). Each escalation fires only when every enabled indexer
    /// answered cleanly.
    async fn search_with_ladder(
        &self,
        query: &str,
        artist: &str,
        album: Option<&str>,
        subject: &str,
        year: Option<i32>,
        priority: RequestPriority,
    ) -> Vec<UsenetRelease> {
        let (mut releases, mut meta) = self
            .fan_out(query, artist, album, year, priority, false)
            .await;
        if !releases.is_empty() || !meta.clean {
            return releases;
        }
        if meta.sent_year {
            (releases, meta) = self
                .fan_out(query, artist, album, None, priority, false)
                .await;
            if !releases.is_empty() || !meta.clean {
                return releases;
            }
        }
        if meta.used_music {
            (releases, meta) = self
                .fan_out(query, artist, album, None, priority, true)
                .await;
            if !releases.is_empty() || !meta.clean {
                return releases;
            }
        }
        for retry in newznab_retry_queries(artist, subject, album.is_some()) {
            tracing::info!(
                query = query,
                normalized_query = retry.as_str(),
                "newznab.query_normalized_retry"
            );
            (releases, meta) = self
                .fan_out(&retry, artist, album, None, priority, true)
                .await;
            if !releases.is_empty() || !meta.clean {
                break;
            }
        }
        releases
    }

    /// Fan one logical search out across the enabled indexers. Returns
    /// `(pooled, meta)` where `meta.clean` holds only when every enabled
    /// indexer returned a successful response (even an empty one).
    async fn fan_out(
        &self,
        query: &str,
        artist: &str,
        album: Option<&str>,
        year: Option<i32>,
        priority: RequestPriority,
        text_only: bool,
    ) -> (Vec<UsenetRelease>, FanOutMeta) {
        let enabled: Vec<&NewznabIndexerEntry> =
            self.entries.iter().filter(|entry| entry.enabled).collect();
        if enabled.is_empty() {
            return (
                Vec::new(),
                FanOutMeta {
                    clean: false,
                    used_music: false,
                    sent_year: false,
                },
            );
        }
        let results =
            join_all(enabled.iter().map(|entry| {
                self.search_one(entry, query, artist, album, year, priority, text_only)
            }))
            .await;
        let mut pooled = Vec::new();
        let mut meta = FanOutMeta {
            clean: true,
            used_music: false,
            sent_year: false,
        };
        for (entry, result) in enabled.iter().zip(results) {
            match result {
                Ok(outcome) => {
                    if !outcome.clean {
                        meta.clean = false;
                    }
                    meta.used_music |= outcome.used_music;
                    meta.sent_year |= outcome.sent_year;
                    pooled.extend(outcome.releases);
                }
                Err(err) => {
                    tracing::warn!(
                        indexer = entry.name.as_str(),
                        error = err.to_string().as_str(),
                        "newznab indexer search failed"
                    );
                    meta.clean = false;
                }
            }
        }
        (dedup_releases(pooled), meta)
    }

    /// One indexer's search. Resolves caps first so the cache key reflects the
    /// effective `(use_music, effective_year)` request sent on the wire: a
    /// `t=search`-only indexer hits its own cache across year-drop and
    /// text-only rungs with zero duplicate HTTP calls. Cache hits preserve
    /// `used_music` and `sent_year` so repeat searches still escalate past a
    /// cached empty rung.
    #[allow(clippy::too_many_arguments)]
    async fn search_one(
        &self,
        entry: &NewznabIndexerEntry,
        query: &str,
        artist: &str,
        album: Option<&str>,
        year: Option<i32>,
        priority: RequestPriority,
        text_only: bool,
    ) -> Result<SearchOneResult, NewznabError> {
        if entry.client.grab_wait().is_some() {
            tracing::debug!(
                indexer = entry.name.as_str(),
                "newznab indexer at its grab cap; search skipped"
            );
            return Ok(SearchOneResult {
                releases: Vec::new(),
                clean: false,
                used_music: false,
                sent_year: false,
            });
        }
        let caps = self.caps_for(entry, priority).await;
        let entry_limit = if entry.limit == 0 {
            caps.limit_max
        } else {
            entry.limit
        };
        let limit = entry_limit.min(caps.limit_max);
        let audio_params: HashSet<&str> = caps
            .audio_search_params
            .iter()
            .map(String::as_str)
            .collect();
        let use_music = !text_only
            && album.is_some_and(|album| !album.is_empty())
            && caps.supports_audio_search
            && audio_params.contains("artist")
            && audio_params.contains("album");
        // Only send year when the indexer advertises it (Lidarr/Prowlarr
        // send only advertised params); an unadvertised param can be
        // rejected or silently widen.
        let year_param = if audio_params.contains("year") {
            year
        } else {
            None
        };
        let effective_year = if use_music { year_param } else { None };
        let now = Instant::now();
        let normalized_query = query.trim().to_lowercase();
        let cache_key = (
            entry.id.clone(),
            normalized_query.clone(),
            effective_year,
            use_music,
        );
        if let Ok(guard) = self.search_cache.lock()
            && let Some((until, releases)) = guard.get(&cache_key)
            && *until > now
        {
            return Ok(SearchOneResult {
                releases: releases.clone(),
                clean: true,
                used_music: use_music,
                sent_year: effective_year.is_some(),
            });
        }
        // Songs of one album looked up side by side search alike: an
        // identical search already on the wire is joined, not sent again.
        let flight = format!(
            "{}\n{normalized_query}\n{effective_year:?}\n{use_music}",
            entry.id
        );
        let (client, categories) = (entry.client.clone(), entry.categories.clone());
        let (artist, album) = (artist.to_owned(), album.unwrap_or("").to_owned());
        let query = query.to_owned();
        let (caps_cache, caps_ttl) = (Arc::clone(&self.caps_cache), self.caps_cache_ttl);
        let (indexer_id, indexer_name) = (entry.id.clone(), entry.name.clone());
        let outcome = self
            .searches
            .run(&flight, move || async move {
                if use_music {
                    // Caps may advertise audio search while `t=music` still
                    // answers 202 (a real quirk): note it at once, so later
                    // searches go straight to `t=search`, and fall back.
                    match client
                        .music_search(&artist, &album, &categories, year_param, 0, limit, priority)
                        .await
                    {
                        Ok((releases, _)) => return Ok((releases, true)),
                        Err(err) if err.code() == Some(UNKNOWN_FUNCTION) => {
                            tracing::info!(
                                indexer = indexer_name.as_str(),
                                "newznab indexer lacks t=music; falling back to t=search"
                            );
                            if let Ok(mut guard) = caps_cache.lock() {
                                let cached = guard.entry(indexer_id).or_insert_with(|| {
                                    (Instant::now() + caps_ttl, NewznabCaps::default())
                                });
                                cached.1.supports_audio_search = false;
                            }
                        }
                        Err(err) => return Err(err),
                    }
                }
                client
                    .search(&query, &categories, 0, limit, priority)
                    .await
                    .map(|(releases, _)| (releases, false))
            })
            .await
            .map(|found| (*found).clone())
            .map_err(|error| (*error).clone());
        let (releases, actually_used_music) = match outcome {
            Ok(pair) => pair,
            Err(NewznabError::Provider(ProviderError::RateLimited { retry_after, .. })) => {
                tracing::warn!(
                    indexer = entry.name.as_str(),
                    wait_secs = retry_after.map(|wait| wait.as_secs()),
                    "newznab indexer rate-limited; skipping"
                );
                return Ok(SearchOneResult {
                    releases: Vec::new(),
                    clean: false,
                    used_music: false,
                    sent_year: false,
                });
            }
            Err(
                err @ NewznabError::Provider(
                    ProviderError::Unauthorized { .. } | ProviderError::Forbidden { .. },
                ),
            ) => {
                tracing::warn!(
                    indexer = entry.name.as_str(),
                    error = err.to_string().as_str(),
                    "newznab indexer auth failed"
                );
                return Ok(SearchOneResult {
                    releases: Vec::new(),
                    clean: false,
                    used_music: false,
                    sent_year: false,
                });
            }
            Err(err) => return Err(err),
        };
        let actual_year = if actually_used_music {
            effective_year
        } else {
            None
        };
        let store_key = (
            entry.id.clone(),
            normalized_query,
            actual_year,
            actually_used_music,
        );
        if let Ok(mut guard) = self.search_cache.lock() {
            let stored_at = Instant::now();
            super::cache_insert(
                &mut guard,
                store_key,
                stored_at + self.search_cache_ttl,
                stored_at,
                releases.clone(),
            );
        }
        Ok(SearchOneResult {
            releases,
            clean: true,
            used_music: actually_used_music,
            sent_year: actual_year.is_some(),
        })
    }

    /// Cached caps with the permissive default: a fetch failure keeps the
    /// indexer enabled on working-indexer defaults.
    async fn caps_for(
        &self,
        entry: &NewznabIndexerEntry,
        priority: RequestPriority,
    ) -> NewznabCaps {
        let now = Instant::now();
        if let Ok(guard) = self.caps_cache.lock()
            && let Some((until, caps)) = guard.get(&entry.id)
            && *until > now
        {
            return caps.clone();
        }
        match entry.client.caps(priority).await {
            Ok(caps) => {
                if let Ok(mut guard) = self.caps_cache.lock() {
                    guard.insert(entry.id.clone(), (now + self.caps_cache_ttl, caps.clone()));
                }
                caps
            }
            Err(err) => {
                tracing::warn!(
                    indexer = entry.name.as_str(),
                    error = err.to_string().as_str(),
                    "newznab caps fetch failed"
                );
                NewznabCaps::default()
            }
        }
    }
}

impl Indexer for NewznabIndexer {
    fn grab_client(&self, indexer_id: &str) -> Option<NewznabClient> {
        self.entries
            .iter()
            .find(|entry| entry.id == indexer_id)
            .map(|entry| entry.client.clone())
    }

    fn grab_wait(&self) -> Option<Duration> {
        NewznabIndexer::grab_wait(self)
    }

    fn search<'a>(
        &'a self,
        query: &'a IndexerQuery<'a>,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Vec<IndexerResult>> {
        Box::pin(async move {
            match query {
                IndexerQuery::Album(target) => {
                    self.search_album(&target.artist, &target.album_title, target.year, priority)
                        .await
                }
                IndexerQuery::Track { artist, title } => {
                    self.search_track(artist, title, priority).await
                }
            }
        })
    }
}

/// Pool to one list, deduped by the cross-indexer (title, size) identity.
/// Higher-priority indexers come first, so first-seen-wins keeps the
/// preferred copy.
fn dedup_releases(releases: Vec<UsenetRelease>) -> Vec<UsenetRelease> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(releases.len());
    let mut dropped = 0;
    for release in releases {
        if seen.insert(usenet_identity(&release.title, release.size_bytes)) {
            out.push(release);
        } else {
            dropped += 1;
        }
    }
    if dropped > 0 {
        tracing::info!(
            dropped,
            "newznab fan-out deduped cross-indexer duplicate(s)"
        );
    }
    out
}
