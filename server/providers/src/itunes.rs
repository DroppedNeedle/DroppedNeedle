//! iTunes Search API: the "Get it" purchase-link fallback.
//!
//! A Rust port of v2's iTunes repository. The keyless Search API returns hits
//! by other artists, tribute albums and the artist's other records too, so a
//! result is only trusted when its artist fuzzy-matches the requested one and
//! its title names the requested album. The wire shapes, and the dates
//! they were verified on, are in `itunes/models.rs`.
//!
//! Requests go through the executor at the `itunes` row (about 20 calls a
//! minute), which purchase links and the iTunes preview leg share.
//! `Ok(None)` is absence; every failure is a typed [`ProviderError`].

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::RequestPriority;
use crate::client::{decode, parse_base, unusable_base};
use crate::degradation::{IntegrationStatus, record_current};
use crate::error::{MAX_RETRY_AFTER, ProviderError};
use crate::executor::{Backoff, Executor, Reply, Request, Spec, Url, standard_classify};

pub(crate) mod models;

pub use self::models::SongHit;
use self::models::{AlbumHit, AlbumSearch, ArtistLookupRow, ArtistLookupSearch, SongSearch};

/// The Search API endpoint the client sends to.
pub const SEARCH_URL: &str = "https://itunes.apple.com/search";
/// The provider name errors carry, and its rate row.
pub const SOURCE: &str = "itunes";
/// Largest search page read.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// The iTunes Search API on the wire: the standard rules, and a 429 that
/// names no wait rests a minute (v2's default).
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Fixed(Duration::from_secs(60)),
    retry_after_cap: MAX_RETRY_AFTER,
    classify: standard_classify,
};
/// Page size v2 requests.
pub const SEARCH_LIMIT: u32 = 10;
/// Minimum token-set score (0-100) between the requested artist and the
/// hit's artist. Below this the hit is assumed to be a tribute or cover
/// album that outranked the real record.
pub const ARTIST_MATCH_THRESHOLD: f64 = 80.0;

// ---------------------------------------------------------------------------
// Normalized model
// ---------------------------------------------------------------------------

/// Parse a positive Apple Music artist id from a store artist URL
/// (`music.apple.com`, `itunes.apple.com`, or `geo.music.apple.com`).
#[must_use]
pub fn artist_id_from_url(raw: &str) -> Option<u64> {
    let url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if !matches!(
        url.host_str(),
        Some("music.apple.com" | "itunes.apple.com" | "geo.music.apple.com")
    ) {
        return None;
    }
    let segments: Vec<&str> = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    let tail = match segments.as_slice() {
        ["artist", id] | ["artist", _, id] => *id,
        [country, "artist", id] | [country, "artist", _, id]
            if country.len() == 2 && country.bytes().all(|b| b.is_ascii_alphabetic()) =>
        {
            *id
        }
        _ => return None,
    };
    let digits = tail.strip_prefix("id").unwrap_or(tail);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|id| *id > 0)
}

/// One matched album on the iTunes/Apple Music store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumResult {
    /// Store page URL.
    pub url: String,
    /// Album title, as the store names it.
    pub collection_name: String,
    /// Album artist.
    pub artist_name: String,
}

// ---------------------------------------------------------------------------
// Pure matching (ports of the v2 selection rules)
// ---------------------------------------------------------------------------

/// Split a name into lowercase alphanumeric tokens.
pub fn tokens(value: &str) -> Vec<String> {
    value
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Levenshtein distance over characters.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Length-normalized similarity in 0..=100, rapidfuzz-ratio style.
pub fn similarity(a: &str, b: &str) -> f64 {
    let a_len: usize = a.chars().count();
    let b_len: usize = b.chars().count();
    if a_len == 0 && b_len == 0 {
        return 100.0;
    }
    let total = a_len + b_len;
    if total == 0 {
        return 100.0;
    }
    let distance = levenshtein(a, b);
    100.0 * (total.saturating_sub(distance)) as f64 / total as f64
}

/// Token-set similarity in 0..=100, a compatible port of the
/// `rapidfuzz.fuzz.token_set_ratio` behavior v2 relies on: the shared
/// tokens are compared against each side's shared-plus-remainder string,
/// and the best pairing wins. Word order stops mattering, and a name
/// whose tokens are a subset of the other scores high; names with no
/// token in common score 0. That is exactly the tribute boundary v2
/// draws: "Piano Tribute Players" shares no token with "Nirvana" and is
/// rejected, while the real artist's own spellings match.
pub fn token_set_ratio(a: &str, b: &str) -> f64 {
    let mut tokens_a = tokens(a);
    let mut tokens_b = tokens(b);
    tokens_a.sort();
    tokens_b.sort();
    let mut common: Vec<String> = Vec::new();
    let mut rest_a: Vec<String> = Vec::new();
    let mut rest_b: Vec<String> = tokens_b;
    for token in tokens_a {
        if let Some(pos) = rest_b.iter().position(|other| *other == token) {
            rest_b.remove(pos);
            common.push(token);
        } else {
            rest_a.push(token);
        }
    }
    if common.is_empty() {
        return 0.0;
    }
    common.sort();
    let mut full_a = common.clone();
    full_a.extend(rest_a);
    let mut full_b = common.clone();
    full_b.extend(rest_b);
    let common = common.join(" ");
    let full_a = full_a.join(" ");
    let full_b = full_b.join(" ");
    similarity(&common, &full_a)
        .max(similarity(&common, &full_b))
        .max(similarity(&full_a, &full_b))
}

/// `text` without `suffix`, compared ignoring ASCII case.
fn strip_suffix_ignore_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(suffix.len())?;
    text.get(at..)
        .filter(|tail| tail.eq_ignore_ascii_case(suffix))
        .and_then(|_| text.get(..at))
}

/// A title's words without its trailing edition notes: a bracketed part
/// ("(Remastered)", "[Deluxe Edition]") or the store's " - Single" and
/// " - EP" suffixes. A note is kept when nothing would be left without it.
fn title_words(title: &str) -> Vec<String> {
    let mut base = title.trim();
    loop {
        let shorter = if let Some(rest) = base.strip_suffix(')') {
            rest.rfind('(').map(|at| &rest[..at])
        } else if let Some(rest) = base.strip_suffix(']') {
            rest.rfind('[').map(|at| &rest[..at])
        } else {
            strip_suffix_ignore_case(base, " - Single")
                .or_else(|| strip_suffix_ignore_case(base, " - EP"))
        };
        match shorter.map(str::trim_end) {
            Some(rest) if !tokens(rest).is_empty() => base = rest,
            _ => return tokens(base),
        }
    }
}

/// True when a hit's title names the album asked for: the same words, case
/// and punctuation aside, or the same words once edition notes are dropped
/// from both. "Nevermind (Remastered)" is Nevermind; "MTV Unplugged In New
/// York" and "Greatest Hits Vol. 2" for "Greatest Hits" are not.
fn titles_match(wanted: &str, got: &str) -> bool {
    let words = tokens(wanted);
    !words.is_empty() && (words == tokens(got) || title_words(wanted) == title_words(got))
}

/// Pick the first trustworthy album hit: the row must be a `collection` with
/// a store URL, an artist and a title, the artist must fuzzy-match the
/// requested one and the title must name the requested album. No such hit is
/// no link.
pub fn select_album(
    results: &[AlbumHit],
    artist_name: &str,
    album_title: &str,
) -> Option<AlbumResult> {
    for hit in results {
        if hit.wrapper_type != "collection" {
            continue;
        }
        let Some(url) = hit.collection_view_url.as_ref() else {
            continue;
        };
        if hit.artist_name.is_empty() || hit.collection_name.is_empty() {
            continue;
        }
        if token_set_ratio(artist_name, &hit.artist_name) < ARTIST_MATCH_THRESHOLD {
            continue;
        }
        if !titles_match(album_title, &hit.collection_name) {
            continue;
        }
        return Some(AlbumResult {
            url: url.to_string(),
            collection_name: hit.collection_name.clone(),
            artist_name: hit.artist_name.clone(),
        });
    }
    None
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// iTunes Search API client: purchase links here, and the preview leg of
/// [`PreviewClient`](crate::preview::PreviewClient) through [`search`](Self::search).
/// Built once with the providers; cheap to clone.
#[derive(Debug, Clone)]
pub struct ITunesClient {
    executor: Executor,
    search_url: Option<Url>,
    lookup_url: Option<Url>,
}

impl ITunesClient {
    /// The client sending through `executor` to the search endpoint at
    /// `search_url`, and to the lookup endpoint beside it.
    #[must_use]
    pub fn new(executor: Executor, search_url: &str) -> Self {
        let search_url = parse_base(search_url, SOURCE);
        Self {
            executor,
            lookup_url: search_url.as_ref().and_then(|url| url.join("lookup").ok()),
            search_url,
        }
    }

    /// The store page for an album, or `Ok(None)` when no trustworthy hit
    /// exists. A blank term makes no request at all.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn find_album(
        &self,
        artist_name: &str,
        album_title: &str,
        country: &str,
        priority: RequestPriority,
    ) -> Result<Option<AlbumResult>, ProviderError> {
        let term = format!("{artist_name} {album_title}");
        if term.trim().is_empty() {
            return Ok(None);
        }
        let limit = SEARCH_LIMIT.to_string();
        let Some(reply) = self
            .search(
                &[
                    ("term", term.trim()),
                    ("entity", "album"),
                    ("country", country),
                    ("limit", limit.as_str()),
                ],
                priority,
            )
            .await?
        else {
            return Ok(None);
        };
        let page: AlbumSearch = decode(&reply)?;
        Ok(select_album(&page.results, artist_name, album_title))
    }

    /// One search with `query`, or `None` on a 404.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn search(
        &self,
        query: &[(&str, &str)],
        priority: RequestPriority,
    ) -> Result<Option<Reply>, ProviderError> {
        self.get(self.search_url.as_ref(), query, priority).await
    }

    /// The song with store id `track_id` in the `country` store, `None`
    /// when the store does not hold it.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer; an id that names
    /// an album or an artist does not decode.
    pub async fn lookup_song(
        &self,
        track_id: u64,
        country: &str,
        priority: RequestPriority,
    ) -> Result<Option<SongHit>, ProviderError> {
        let id = track_id.to_string();
        let query = [("id", id.as_str()), ("country", country)];
        let Some(reply) = self.get(self.lookup_url.as_ref(), &query, priority).await? else {
            return Ok(None);
        };
        let page: SongSearch = decode(&reply)?;
        Ok(page
            .results
            .into_iter()
            .find(|hit| u64::try_from(hit.track_id).ok() == Some(track_id)))
    }

    /// An artist's popular songs by store artist id
    /// (`GET /lookup?id={artist_id}&entity=song&limit={limit}`). Returns an
    /// empty list when the store has no matching artist header row or answers
    /// a different artist id.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn lookup_artist_songs(
        &self,
        artist_id: u64,
        limit: usize,
        priority: RequestPriority,
    ) -> Result<Vec<SongHit>, ProviderError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let id = artist_id.to_string();
        let limit_s = limit.to_string();
        let query = [
            ("id", id.as_str()),
            ("entity", "song"),
            ("limit", limit_s.as_str()),
        ];
        let Some(reply) = self.get(self.lookup_url.as_ref(), &query, priority).await? else {
            return Ok(Vec::new());
        };
        let page: ArtistLookupSearch = decode(&reply)?;
        let mut matched_artist = false;
        let mut tracks = Vec::new();
        for row in page.results {
            match row {
                ArtistLookupRow::Artist { artist_id: got } => {
                    if u64::try_from(got).ok() == Some(artist_id) {
                        matched_artist = true;
                    }
                }
                ArtistLookupRow::Track(hit) => tracks.push(hit),
                ArtistLookupRow::Other => {}
            }
        }
        Ok(if matched_artist { tracks } else { Vec::new() })
    }

    /// One GET of `url` with `query`, or `None` on a 404.
    async fn get(
        &self,
        url: Option<&Url>,
        query: &[(&str, &str)],
        priority: RequestPriority,
    ) -> Result<Option<Reply>, ProviderError> {
        let base = url.ok_or_else(|| unusable_base(SOURCE))?;
        let request = Request::get(base, &[], query).map_err(|_| unusable_base(SOURCE))?;
        match self.executor.send(request, priority).await {
            Ok(reply) => Ok(Some(reply)),
            Err(ProviderError::NotFound { .. }) => Ok(None),
            // Apple documents a limit of about 20 calls a minute but not the
            // answer past it (performance-partners.apple.com/search-api, read
            // 2026-11-04); a 403 is a refusal of us, so the page shows it.
            Err(error @ ProviderError::Forbidden { .. }) => {
                record_current(SOURCE, IntegrationStatus::Error, false);
                Err(error)
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::artist_id_from_url;

    #[test]
    fn artist_id_from_url_parses_supported_apple_hosts_and_rejects_invalid() {
        let cases = [
            (
                "https://music.apple.com/us/artist/radiohead/657515?uo=4",
                Some(657_515),
            ),
            (
                "https://music.apple.com/gb/artist/low/id4055318/",
                Some(4_055_318),
            ),
            ("https://itunes.apple.com/artist/657515", Some(657_515)),
            (
                "https://geo.music.apple.com/us/artist/id657515",
                Some(657_515),
            ),
            (
                "http://music.apple.com/us/artist/radiohead/657515",
                Some(657_515),
            ),
            (
                "https://music.apple.com/us/album/ok-computer/1097861387",
                None,
            ),
            ("https://music.apple.com/us/album/artist/1085156540", None),
            ("https://music.apple.com/usa/artist/radiohead/657515", None),
            (
                "https://music.apple.com/us/artist/radiohead/657515/extra",
                None,
            ),
            ("https://music.apple.com/us/artist/radiohead/0", None),
            ("https://music.apple.com/us/artist/radiohead/id", None),
            ("https://music.apple.com/us/artist/radiohead/65ab", None),
            ("https://evil.example/us/artist/radiohead/657515", None),
            ("ftp://music.apple.com/us/artist/radiohead/657515", None),
            ("not a url", None),
        ];
        for (raw, expected) in cases {
            assert_eq!(artist_id_from_url(raw), expected, "{raw}");
        }
    }
}
