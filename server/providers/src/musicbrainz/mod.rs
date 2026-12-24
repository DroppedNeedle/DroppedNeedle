//! MusicBrainz provider client: search, browse, lookups, and the BrainzMash
//! mirror.
//!
//! Every behavior first observed against the live service keeps its
//! citation inline. Tolerant where the wire is sparse (unknown fields
//! ignored, display fields optional), strict where identity is at stake
//! (missing entity ids fail decoding; a retired MBID counts as its target
//! only after a lookup proves the redirect).
//!
//! Layout:
//! - [`client`]: the [`MusicBrainzClient`] with its three executors
//!   (official, BrainzMash, a self-hosted mirror) and the
//!   [`MusicBrainzView`] callers read through (status semantics,
//!   criticality routing, redirect walking).
//! - [`redirects`]: redirect-hop and BrainzMash URL validation.
//! - [`models`]: the wire shapes.
//!
//! Every request goes through the provider executor, which paces, retries,
//! cools down and records health. Redirect hops are returned to the
//! caller, never persisted here.

pub mod client;
pub mod models;
pub mod redirects;

pub use client::{Lookup, MusicBrainzClient, MusicBrainzView};
pub use models::*;
pub use redirects::{
    BRAINZMASH_HOST, RedirectHop, brainzmash_redirect_path, lookup_redirect_pair,
    official_redirect_hop, validate_brainzmash_path, validate_brainzmash_request_url,
};

/// The provider name MusicBrainz failures carry.
pub const SOURCE: &str = "musicbrainz";

/// Official MusicBrainz web-service root.
pub const MB_API_BASE: &str = "https://musicbrainz.org/ws/2";
/// The one server-owned BrainzMash origin.
pub const BRAINZMASH_API_BASE: &str = "https://api.brainzmash.cc/ws/2";
/// Redirect follows per logical lookup.
pub const MAX_REDIRECT_HOPS: usize = 2;
/// BrainzMash cooldown ceiling.
pub const BRAINZMASH_MAX_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);
/// Largest MusicBrainz answer read. A box-set release with every medium,
/// track and credit comes back whole and can pass 4 MiB.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Largest page MusicBrainz serves for search and browse requests.
pub const MAX_PAGE_LIMIT: u32 = 100;
/// Largest number of `resource=` URLs sent in one multi-resource `/ws/2/url`
/// lookup. Live-verified against `api.brainzmash.cc/ws/2/url` (returns
/// `{"urls": [...]}`); keeps query strings comfortably under proxy URL limits.
pub const MAX_URL_BATCH: usize = 25;

/// Which upstream answers: official MusicBrainz or a BrainzMash binding.
#[derive(Debug, Clone)]
pub enum MbSource {
    /// Official service (paced at its 1 req/s rule). A base other than
    /// [`MB_API_BASE`] serves public-host aliases and test instances.
    Official {
        /// API root; production uses [`MB_API_BASE`].
        base_url: String,
    },
    /// A self-hosted or community mirror, paced at the rate its owner set.
    Mirror {
        /// API root, ending in `/ws/2`.
        base_url: String,
        /// Requests per second; zero or less means unpaced.
        rate_per_sec: f64,
    },
    /// Community mirror behind the pinned endpoint and lifecycle gate.
    BrainzMash {
        /// API root; production uses [`BRAINZMASH_API_BASE`].
        base_url: String,
        /// False until the active binding validates; requests fail closed.
        binding_valid: bool,
    },
    /// The saved MusicBrainz settings do not read. Never a default source:
    /// every request fails as misconfigured and nothing is sent.
    Unreadable,
}

impl MbSource {
    /// The official production source.
    pub fn official() -> Self {
        Self::Official {
            base_url: MB_API_BASE.to_owned(),
        }
    }

    /// API root for request building.
    pub fn base_url(&self) -> &str {
        match self {
            Self::Official { base_url }
            | Self::Mirror { base_url, .. }
            | Self::BrainzMash { base_url, .. } => base_url,
            Self::Unreadable => "",
        }
    }

    pub(crate) fn is_brainzmash(&self) -> bool {
        matches!(self, Self::BrainzMash { .. })
    }

    /// The source the saved settings select. A "mirror" on a public
    /// MusicBrainz host still obeys the official 1 req/s rule, whatever
    /// rate was typed in. `official` and `brainzmash` are the roots of the
    /// two built-in sources.
    pub fn from_settings(
        settings: &droppedneedle_kernel::runtime_config::sections::MusicBrainzSettings,
        official: &str,
        brainzmash: &str,
    ) -> Self {
        use droppedneedle_kernel::runtime_config::sections::{
            MbSourceMode, is_mb_rate_policy_public_host,
        };
        match settings.source_mode {
            MbSourceMode::Brainzmash => Self::BrainzMash {
                base_url: brainzmash.to_owned(),
                binding_valid: settings.brainzmash_binding_valid(),
            },
            MbSourceMode::Official => Self::Official {
                base_url: official.to_owned(),
            },
            MbSourceMode::Mirror | MbSourceMode::Community
                if is_mb_rate_policy_public_host(&settings.api_url) =>
            {
                Self::Official {
                    base_url: settings.api_url.clone(),
                }
            }
            MbSourceMode::Mirror | MbSourceMode::Community => Self::Mirror {
                base_url: settings.api_url.clone(),
                rate_per_sec: settings.rate_limit,
            },
        }
    }
}

/// The source the saved settings select, read at each request so a source
/// switch reaches long-lived clients without a restart.
#[derive(Clone)]
pub struct LiveSource {
    settings: droppedneedle_kernel::runtime_config::Live<
        droppedneedle_kernel::runtime_config::sections::MusicBrainzSettings,
    >,
    official: String,
    brainzmash: String,
}

impl LiveSource {
    /// The source `settings` selects, with `official` and `brainzmash` as
    /// the roots of the two built-in sources.
    pub fn new(
        settings: droppedneedle_kernel::runtime_config::Live<
            droppedneedle_kernel::runtime_config::sections::MusicBrainzSettings,
        >,
        official: &str,
        brainzmash: &str,
    ) -> Self {
        Self {
            settings,
            official: official.to_owned(),
            brainzmash: brainzmash.to_owned(),
        }
    }

    /// The source now; [`MbSource::Unreadable`] while the settings do not
    /// read.
    pub fn current(&self) -> MbSource {
        self.settings
            .read()
            .map_or(MbSource::Unreadable, |settings| {
                MbSource::from_settings(&settings, &self.official, &self.brainzmash)
            })
    }

    /// What the cache key of an answer from this source carries: the
    /// saved source and its generation. `None` while the settings do not
    /// read.
    pub fn cache_namespace(&self) -> Option<String> {
        self.settings
            .read()
            .map(|settings| format!("{}:g{}", settings.source_id, settings.generation))
    }
}

/// Operation class from the degradation matrix. A dead MusicBrainz fails
/// identity-critical work with a typed error and degrades everything else
/// to a recorded absence (a dead MusicBrainz fails identity-critical work
/// only; v2 grouped search kept the same bucket isolation by returning
/// empty results plus a failure record per dead bucket).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Criticality {
    /// Identity proof: provider death is a typed failure, never silence.
    IdentityCritical,
    /// Display, search acceleration, optional enrichment: provider death
    /// records a degradation and resolves to absence.
    BestEffort,
}

/// True for the `8-4-4-4-12` hex MBID shape. `unknown_*` sentinels are not
/// this shape, so they are not valid.
pub fn is_valid_mbid(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.len() != 36 {
        return false;
    }
    for (index, byte) in trimmed.bytes().enumerate() {
        let is_dash_slot = matches!(index, 8 | 13 | 18 | 23);
        if is_dash_slot != (byte == b'-') {
            return false;
        }
        if !is_dash_slot && !byte.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Lowercase-and-trim identity key for MBIDs.
pub fn normalize_mb_id(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

/// Escape user text before placing it inside a Lucene field phrase.
pub fn escape_lucene_phrase(value: &str) -> String {
    const RESERVED: [char; 19] = [
        '+', '-', '&', '|', '!', '(', ')', '{', '}', '[', ']', '^', '"', '~', '*', '?', ':', '\\',
        '/',
    ];
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if RESERVED.contains(&character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// The names in an artist credit, for searching. A credit splits at a
/// joining word standing on its own (`&`, `×`, `+`, `/`, `;`, `x`, feat.,
/// ft., featuring, with, vs) and after a word ending in `,` or `;`, so
/// files joined differently from MusicBrainz still find the release. A
/// joiner inside a word stays ("AB/CD" is one name), and a credit that
/// gives fewer than two names comes back whole.
pub fn credit_names(credit: &str) -> Vec<String> {
    let mut names = vec![String::new()];
    for word in credit.split_whitespace() {
        let bare = word
            .trim_matches(|c| c == '(' || c == ')')
            .trim_end_matches('.')
            .to_lowercase();
        if matches!(
            bare.as_str(),
            "&" | "×" | "+" | "/" | ";" | "x" | "feat" | "ft" | "featuring" | "with" | "vs"
        ) {
            names.push(String::new());
            continue;
        }
        let head = word.strip_suffix([',', ';']);
        if let Some(name) = names.last_mut() {
            if !name.is_empty() {
                name.push(' ');
            }
            name.push_str(head.unwrap_or(word));
        }
        if head.is_some() {
            names.push(String::new());
        }
    }
    names.retain(|name| !name.is_empty());
    if names.len() < 2 {
        return vec![credit.to_owned()];
    }
    names
}

/// ` AND artist:"…"` for each of the credit's [`credit_names`]; nothing
/// for a blank credit. Each name is required, so this finds every release
/// the whole credit as one phrase would.
fn artist_clauses(artist: &str) -> String {
    if artist.is_empty() {
        return String::new();
    }
    credit_names(artist)
        .iter()
        .map(|name| format!(r#" AND artist:"{}""#, escape_lucene_phrase(name)))
        .collect()
}

/// Release query, live-verified against MusicBrainz WS/2 on 2026-08-13.
pub fn build_release_search_query(title: &str, artist: &str) -> String {
    let mut query = format!(r#"release:"{}""#, escape_lucene_phrase(title));
    query.push_str(&artist_clauses(artist));
    query
}

/// Release query for identifying an album: [`build_release_search_query`]
/// plus optional boosts for the local track count and an artist id (the
/// Various Artists id for compilations). The boosts only reorder hits:
/// each sits in an OR with the required title clause, so a release with
/// bonus tracks or another credit still comes back.
pub fn build_release_match_query(
    title: &str,
    artist: &str,
    track_count: Option<usize>,
    artist_id: Option<&str>,
) -> String {
    let clause = format!(r#"release:"{}""#, escape_lucene_phrase(title));
    match_query(&clause, artist, track_count, artist_id)
}

/// [`build_release_match_query`] with the title as loose words rather
/// than a phrase: the index ORs words by default, so a release whose
/// title lacks a word or orders them differently still ranks. The words
/// "and", "or" and "not" are left out in any case, so none reads as an
/// operator. `None` when no word is left.
pub fn build_release_words_query(
    title: &str,
    artist: &str,
    track_count: Option<usize>,
    artist_id: Option<&str>,
) -> Option<String> {
    let words: Vec<String> = title
        .split_whitespace()
        .filter(|word| !matches!(word.to_lowercase().as_str(), "and" | "or" | "not"))
        .map(escape_lucene_phrase)
        .collect();
    if words.is_empty() {
        return None;
    }
    let clause = format!("release:({})", words.join(" "));
    Some(match_query(&clause, artist, track_count, artist_id))
}

/// The title clause, the artist's names when there are any, and the boosts
/// ORed with the title clause.
fn match_query(
    title_clause: &str,
    artist: &str,
    track_count: Option<usize>,
    artist_id: Option<&str>,
) -> String {
    let mut query = title_clause.to_owned();
    query.push_str(&artist_clauses(artist));
    let mut boosts = Vec::new();
    if let Some(count) = track_count.filter(|count| *count > 0) {
        boosts.push(format!("tracks:{count}^2"));
    }
    if let Some(id) = artist_id.map(str::trim).filter(|id| !id.is_empty()) {
        boosts.push(format!(r#"arid:"{}"^2"#, escape_lucene_phrase(id)));
    }
    if boosts.is_empty() {
        return query;
    }
    format!("{query} AND ({} OR {title_clause})", boosts.join(" OR "))
}

/// Whether a text search that MusicBrainz answers with no match at all asks
/// once more with a [`forgiving_term`]. Typeahead stops: it runs on every
/// keystroke, and the full search behind it asks again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnEmpty {
    /// Ask again forgivingly.
    AskAgain,
    /// Answer the empty page.
    Stop,
}

/// Which words a text search sends: as typed, or the [`forgiving_term`]
/// a caller asks with once the words as typed matched nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTerm {
    /// The escaped text as a phrase and as words.
    Typed,
    /// The forgiving term in both places.
    Forgiving,
}

/// Longest lone word whose two-word splits are tried: each split is a
/// phrase as long as the word, so the term grows with the square of it.
const MAX_SPLIT_LETTERS: usize = 24;

/// One typed word for a Lucene query: escaped, and quoted when it is one of
/// the operators `AND`, `OR` and `NOT`, which a bare word would turn into.
fn lucene_word(word: &str) -> String {
    let escaped = escape_lucene_phrase(word);
    if matches!(word, "AND" | "OR" | "NOT") {
        format!("\"{escaped}\"")
    } else {
        escaped
    }
}

/// One fuzzy word for a forgiving Lucene query: operators and words under
/// four letters stay exact through [`lucene_word`], 4-5 letters allow one
/// edit (`~1`), and longer words allow two (`~`).
fn fuzzy_lucene_word(word: &str) -> String {
    let letters = word.chars().count();
    if matches!(word, "AND" | "OR" | "NOT") || letters < 4 {
        lucene_word(word)
    } else if letters < 6 {
        format!("{}~1", escape_lucene_phrase(word))
    } else {
        format!("{}~", escape_lucene_phrase(word))
    }
}

/// Whitespace-split tokens carrying at least one alphanumeric character
/// (dropping standalone separators like `-` in `"Hans Zimmer - Live!"`),
/// falling back to all whitespace-split tokens when the entire query is
/// punctuation (e.g. `"!!!"`).
fn search_word_tokens(text: &str) -> Vec<&str> {
    let all: Vec<&str> = text.split_whitespace().collect();
    let words: Vec<&str> = all
        .iter()
        .copied()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .collect();
    if words.is_empty() { all } else { words }
}

/// The typed words of a text search for a query's free clause, each
/// through [`lucene_word`].
pub fn lucene_words(text: &str) -> String {
    text.split_whitespace()
        .map(lucene_word)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The term a text search retries with when the words as typed found
/// nothing, or `None` when there is no second guess. A word of four or
/// five letters may hold one typo, a longer one two ("beatels"), so it
/// goes fuzzy by that many edits; one alone of six to
/// [`MAX_SPLIT_LETTERS`] letters may also be two words run together
/// ("spiderverse"), so every split into halves of two letters or more
/// joins it, each a phrase. Several words are ANDed, and an operator word
/// is quoted, never fuzzed. The term stands where the phrase stood.
///
/// The change's author checked this against musicbrainz.org/ws/2 on
/// 2026-11-14: the split query found the Spider-Verse soundtracks and
/// `sunflwer~` found Sunflower. Not yet checked against BrainzMash.
pub fn forgiving_term(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    match words.as_slice() {
        [] => None,
        [word] => {
            let letters: Vec<char> = word.chars().collect();
            if letters.len() < 4 {
                return None;
            }
            let mut guesses = vec![fuzzy_lucene_word(word)];
            if (6..=MAX_SPLIT_LETTERS).contains(&letters.len())
                && letters.iter().all(|letter| letter.is_alphanumeric())
            {
                guesses.extend((2..=letters.len() - 2).map(|at| {
                    let (head, tail) = letters.split_at(at);
                    format!(
                        "\"{} {}\"",
                        head.iter().collect::<String>(),
                        tail.iter().collect::<String>()
                    )
                }));
            }
            Some(format!("({})", guesses.join(" OR ")))
        }
        words => {
            if words.iter().all(|word| word.chars().count() < 4) {
                return None;
            }
            Some(format!(
                "({})",
                words
                    .iter()
                    .map(|word| fuzzy_lucene_word(word))
                    .collect::<Vec<_>>()
                    .join(" AND ")
            ))
        }
    }
}

/// Free-text release-group search query matching both album titles and
/// artist credits across words (#807). On `/ws/2/release-group`,
/// unqualified words search only the default title field and never
/// `artist`, so queries mixing artist and title (e.g. `"Live! Hans Zimmer"`
/// or `"Hans Zimmer - Live!"`) missed unless each word could match either
/// `releasegroup` (boosted) or `artist`.
///
/// Verified on 2026-11-21 against both `musicbrainz.org/ws/2/release-group`
/// and `api.brainzmash.cc/ws/2/release-group` (`"Live! Hans Zimmer"`,
/// `"Hans Zimmer Live"`, `"Hans Zimmer - Live!"`, `"OK Computer Radiohead"`,
/// `"Hans Zimmer"`, `"Future"`, `"Live"`, and forgiving `"Live! Hans Zimer"`).
pub fn build_release_group_search_query(text: &str, term: SearchTerm) -> Option<String> {
    let text = text.trim();
    let words = search_word_tokens(text);
    match term {
        SearchTerm::Typed => {
            let phrase = format!("\"{}\"", escape_lucene_phrase(text));
            if words.is_empty() {
                return Some(format!("releasegroup:{phrase}^3 OR release:{phrase}^2"));
            }
            let per_word = words
                .iter()
                .map(|word| {
                    let lw = lucene_word(word);
                    format!("(releasegroup:{lw}^2 OR artist:{lw}^0.5)")
                })
                .collect::<Vec<_>>()
                .join(" AND ");
            Some(format!(
                "releasegroup:{phrase}^3 OR release:{phrase}^2 OR ({per_word})"
            ))
        }
        SearchTerm::Forgiving => match words.as_slice() {
            [] => None,
            [word] => {
                let term = forgiving_term(word)?;
                Some(format!(
                    "releasegroup:{term}^3 OR release:{term}^2 OR artist:{term}^0.5"
                ))
            }
            multi => {
                if multi.iter().all(|word| word.chars().count() < 4) {
                    return None;
                }
                let fuzzy_words: Vec<String> =
                    multi.iter().map(|word| fuzzy_lucene_word(word)).collect();
                let joined_and = fuzzy_words.join(" AND ");
                let per_word = fuzzy_words
                    .iter()
                    .map(|fw| format!("(releasegroup:{fw}^2 OR artist:{fw}^0.5)"))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                Some(format!(
                    "releasegroup:({joined_and})^3 OR release:({joined_and})^2 OR ({per_word})"
                ))
            }
        },
    }
}

/// Recording query: the recording title as a phrase and, unless blank,
/// each of the artist's names as a phrase.
pub fn build_recording_query(title: &str, artist: &str) -> String {
    let mut query = format!(r#"recording:"{}""#, escape_lucene_phrase(title));
    query.push_str(&artist_clauses(artist));
    query
}

/// Release-group tag query: the tag as
/// written, boosted, OR'd with its common spelling variants (hyphen and
/// space swapped, `&` and `and` swapped), each a quoted `tag:` phrase.
pub fn build_tag_query(tag: &str) -> String {
    let normalize = |value: &str| {
        value
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let base = normalize(tag);
    if base.is_empty() {
        return r#"tag:""^3"#.to_owned();
    }
    let mut variants = vec![base.clone()];
    let mut add = |value: String| {
        let value = normalize(&value);
        if !value.is_empty() && !variants.contains(&value) {
            variants.push(value);
        }
    };
    add(base.replace('-', " "));
    add(base.replace(' ', "-"));
    if base.contains('&') {
        add(base.replace('&', " and "));
        add(base.replace('&', " "));
    }
    if base.contains(" and ") {
        add(base.replace(" and ", " & "));
        add(base.replace(" and ", " "));
    }
    variants
        .iter()
        .enumerate()
        .map(|(index, variant)| {
            let escaped = variant.replace('\\', "\\\\").replace('"', "\\\"");
            let boost = if index == 0 { "^3" } else { "^2" };
            format!(r#"tag:"{escaped}"{boost}"#)
        })
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Search-result score from either observed key:
/// `score` first, then `ext:score`, defaulting to zero.
pub fn hit_score(score: Option<i64>, ext_score: Option<i64>) -> i64 {
    score.or(ext_score).unwrap_or(0)
}

/// First artist-credit display name: credited name, then the artist's
/// canonical name.
pub fn credit_display_name(credit: &[ArtistCreditName]) -> Option<&str> {
    credit.first().and_then(|entry| {
        if !entry.name.is_empty() {
            Some(entry.name.as_str())
        } else if !entry.artist.name.is_empty() {
            Some(entry.artist.name.as_str())
        } else {
            None
        }
    })
}

/// Leading year of an MB date, tolerating partial dates.
pub fn parse_year(date: Option<&str>) -> Option<i32> {
    let year = date?.split('-').next()?;
    if !year.is_empty() && year.bytes().all(|byte| byte.is_ascii_digit()) {
        year.parse().ok()
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Ranking: same-recording release-group choice. Ranking never substitutes
// one recording MBID for another; it only orders the release groups already
// attached to that recording (seen live on 2026-07-20).
// ---------------------------------------------------------------------------

/// Secondary types that change the version enough to deprioritize.
const VERSION_CHANGING_TYPES: [&str; 5] = ["live", "remix", "dj-mix", "mixtape/street", "demo"];

/// Same-recording release-group rank, lower winning: Official flag,
/// version-change flag, primary-type order, secondary-type penalty, date,
/// then MBID for determinism.
pub type ReleaseGroupRank = (u8, u8, u8, u8, String, String);

/// Stable same-recording rank where lower values win:
/// Official first, then version-keeping,
/// then Album > EP > Single > other, then type-less, then earliest date,
/// then MBID for determinism.
pub fn recording_release_group_rank(
    release_status: Option<&str>,
    secondary_types: &[String],
    primary_type: Option<&str>,
    release_date: Option<&str>,
    release_group_mbid: &str,
) -> ReleaseGroupRank {
    let official =
        u8::from(!release_status.is_some_and(|status| status.eq_ignore_ascii_case("official")));
    let lowered: Vec<String> = secondary_types
        .iter()
        .map(|entry| entry.to_ascii_lowercase())
        .collect();
    let version_changed = u8::from(
        lowered
            .iter()
            .any(|entry| VERSION_CHANGING_TYPES.contains(&entry.as_str())),
    );
    let primary = match primary_type.unwrap_or("").to_ascii_lowercase().as_str() {
        "album" => 0,
        "ep" => 1,
        "single" => 2,
        _ => 3,
    };
    let secondary_penalty = u8::from(!secondary_types.is_empty());
    (
        official,
        version_changed,
        primary,
        secondary_penalty,
        release_date.unwrap_or("9999-99-99").to_owned(),
        release_group_mbid.to_owned(),
    )
}

/// Best release group attached to one recording, plus its rank. Returns
/// `None` when the recording carries no usable group. Never looks beyond
/// this recording's own releases: cross-recording substitution is the
/// caller's bug, and this signature makes it unwritable.
pub fn best_release_group_for_recording(
    releases: &[RecordingRelease],
) -> Option<(&ReleaseGroupRef, ReleaseGroupRank)> {
    releases
        .iter()
        .filter_map(|release| {
            let group = release.release_group.as_ref()?;
            if group.id.is_empty() {
                return None;
            }
            let rank = recording_release_group_rank(
                release.status.as_deref(),
                &group.secondary_types,
                group.primary_type.as_deref(),
                release.date.as_deref(),
                &group.id,
            );
            Some((group, rank))
        })
        .min_by(|left, right| left.1.cmp(&right.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_query_boosts_without_filtering() {
        assert_eq!(
            build_release_match_query("Hits", "", None, None),
            r#"release:"Hits""#
        );
        assert_eq!(
            build_release_match_query("Hits", "", Some(12), Some("va-id")),
            r#"release:"Hits" AND (tracks:12^2 OR arid:"va\-id"^2 OR release:"Hits")"#
        );
        assert_eq!(
            build_release_words_query("Court  AND (Crimson)", "King Crimson", Some(5), None)
                .as_deref(),
            Some(
                r#"release:(Court \(Crimson\)) AND artist:"King Crimson" AND (tracks:5^2 OR release:(Court \(Crimson\)))"#
            )
        );
        assert_eq!(build_release_words_query(" and ", "", None, None), None);
        assert_eq!(
            build_recording_query("Tuesday Morning", "Paul Kossoff"),
            r#"recording:"Tuesday Morning" AND artist:"Paul Kossoff""#
        );
    }

    #[test]
    fn a_joined_credit_searches_each_name() {
        for (credit, names) in [
            ("Artist A x Artist B", &["Artist A", "Artist B"][..]),
            ("Artist A & Artist B", &["Artist A", "Artist B"]),
            ("Artist A, Artist B", &["Artist A", "Artist B"]),
            (
                "Artist A × Artist B feat. Artist C",
                &["Artist A", "Artist B", "Artist C"],
            ),
            ("AB/CD", &["AB/CD"]),
            ("Artist A and Artist B", &["Artist A and Artist B"]),
            ("Group X", &["Group X"]),
            ("X Group", &["X Group"]),
            ("With Band", &["With Band"]),
        ] {
            assert_eq!(credit_names(credit), names, "{credit}");
        }
        assert_eq!(
            build_release_match_query("Single", "Artist A x Artist B", None, None),
            r#"release:"Single" AND artist:"Artist A" AND artist:"Artist B""#
        );
        assert_eq!(
            build_release_search_query("Single", "Artist A, Artist B"),
            r#"release:"Single" AND artist:"Artist A" AND artist:"Artist B""#
        );
        assert_eq!(
            build_recording_query("Song", "Artist A & Artist B"),
            r#"recording:"Song" AND artist:"Artist A" AND artist:"Artist B""#
        );
    }

    #[test]
    fn forgiving_term_fuzzes_words_and_splits_one_run_together() {
        assert_eq!(
            forgiving_term("spiderverse").as_deref(),
            Some(
                r#"(spiderverse~ OR "sp iderverse" OR "spi derverse" OR "spid erverse" OR "spide rverse" OR "spider verse" OR "spiderv erse" OR "spiderve rse" OR "spiderver se")"#
            )
        );
        assert_eq!(
            forgiving_term("beatels").as_deref(),
            Some(r#"(beatels~ OR "be atels" OR "bea tels" OR "beat els" OR "beate ls")"#)
        );
        assert_eq!(
            forgiving_term("queen").as_deref(),
            Some("(queen~1)"),
            "one edit under six letters, and no split"
        );
        assert_eq!(
            forgiving_term("AC/DC").as_deref(),
            Some(r"(AC\/DC~1)"),
            "punctuation is not a join"
        );
        assert_eq!(
            forgiving_term("sunflwer post malone").as_deref(),
            Some("(sunflwer~ AND post~1 AND malone~)")
        );
        assert_eq!(
            forgiving_term("rock AND roll").as_deref(),
            Some(r#"(rock~1 AND "AND" AND roll~1)"#),
            "an operator word is quoted, never fuzzed"
        );
        assert_eq!(
            forgiving_term("supercalifragilisticexpialidocious").as_deref(),
            Some("(supercalifragilisticexpialidocious~)"),
            "a long word is not split"
        );
        assert_eq!(lucene_words("rock AND roll"), r#"rock "AND" roll"#);
        assert_eq!(
            forgiving_term("the xx"),
            None,
            "nothing long enough to be wrong"
        );
        assert_eq!(forgiving_term("u2"), None);
        assert_eq!(forgiving_term("  "), None);
    }

    #[test]
    fn release_group_search_query_matches_artist_and_title_words() {
        // Single words keep phrase boosts ahead of title-over-artist cross-field match.
        assert_eq!(
            build_release_group_search_query("Future", SearchTerm::Typed).as_deref(),
            Some(
                r#"releasegroup:"Future"^3 OR release:"Future"^2 OR ((releasegroup:Future^2 OR artist:Future^0.5))"#
            )
        );
        assert_eq!(
            build_release_group_search_query("Live", SearchTerm::Typed).as_deref(),
            Some(
                r#"releasegroup:"Live"^3 OR release:"Live"^2 OR ((releasegroup:Live^2 OR artist:Live^0.5))"#
            )
        );

        // Mixed artist + title queries match every word across releasegroup or artist,
        // escaping punctuation and dropping standalone separators like `-`.
        assert_eq!(
            build_release_group_search_query("Live! Hans Zimmer", SearchTerm::Typed).as_deref(),
            Some(
                r#"releasegroup:"Live\! Hans Zimmer"^3 OR release:"Live\! Hans Zimmer"^2 OR ((releasegroup:Live\!^2 OR artist:Live\!^0.5) AND (releasegroup:Hans^2 OR artist:Hans^0.5) AND (releasegroup:Zimmer^2 OR artist:Zimmer^0.5))"#
            )
        );
        assert_eq!(
            build_release_group_search_query("Hans Zimmer Live", SearchTerm::Typed).as_deref(),
            Some(
                r#"releasegroup:"Hans Zimmer Live"^3 OR release:"Hans Zimmer Live"^2 OR ((releasegroup:Hans^2 OR artist:Hans^0.5) AND (releasegroup:Zimmer^2 OR artist:Zimmer^0.5) AND (releasegroup:Live^2 OR artist:Live^0.5))"#
            )
        );
        assert_eq!(
            build_release_group_search_query("Hans Zimmer - Live!", SearchTerm::Typed).as_deref(),
            Some(
                r#"releasegroup:"Hans Zimmer \- Live\!"^3 OR release:"Hans Zimmer \- Live\!"^2 OR ((releasegroup:Hans^2 OR artist:Hans^0.5) AND (releasegroup:Zimmer^2 OR artist:Zimmer^0.5) AND (releasegroup:Live\!^2 OR artist:Live\!^0.5))"#
            )
        );

        // Operator words are quoted as literals.
        assert_eq!(
            build_release_group_search_query("Simon AND Garfunkel", SearchTerm::Typed).as_deref(),
            Some(
                r#"releasegroup:"Simon AND Garfunkel"^3 OR release:"Simon AND Garfunkel"^2 OR ((releasegroup:Simon^2 OR artist:Simon^0.5) AND (releasegroup:"AND"^2 OR artist:"AND"^0.5) AND (releasegroup:Garfunkel^2 OR artist:Garfunkel^0.5))"#
            )
        );

        // Punctuation-only band name falls back to its token instead of dropping everything.
        assert_eq!(
            build_release_group_search_query("!!!", SearchTerm::Typed).as_deref(),
            Some(
                r#"releasegroup:"\!\!\!"^3 OR release:"\!\!\!"^2 OR ((releasegroup:\!\!\!^2 OR artist:\!\!\!^0.5))"#
            )
        );

        // Blank input stays valid in typed mode and skips forgiving mode.
        assert_eq!(
            build_release_group_search_query("  ", SearchTerm::Typed).as_deref(),
            Some(r#"releasegroup:""^3 OR release:""^2"#)
        );
        assert_eq!(
            build_release_group_search_query("  ", SearchTerm::Forgiving),
            None
        );

        // Forgiving mode: multi-word typo (with separator dropped), single-word split,
        // and short words only -> None.
        assert_eq!(
            build_release_group_search_query("Live! Hans Zimer", SearchTerm::Forgiving).as_deref(),
            Some(
                r#"releasegroup:(Live\!~1 AND Hans~1 AND Zimer~1)^3 OR release:(Live\!~1 AND Hans~1 AND Zimer~1)^2 OR ((releasegroup:Live\!~1^2 OR artist:Live\!~1^0.5) AND (releasegroup:Hans~1^2 OR artist:Hans~1^0.5) AND (releasegroup:Zimer~1^2 OR artist:Zimer~1^0.5))"#
            )
        );
        assert_eq!(
            build_release_group_search_query("Hans Zimer - Live!", SearchTerm::Forgiving)
                .as_deref(),
            Some(
                r#"releasegroup:(Hans~1 AND Zimer~1 AND Live\!~1)^3 OR release:(Hans~1 AND Zimer~1 AND Live\!~1)^2 OR ((releasegroup:Hans~1^2 OR artist:Hans~1^0.5) AND (releasegroup:Zimer~1^2 OR artist:Zimer~1^0.5) AND (releasegroup:Live\!~1^2 OR artist:Live\!~1^0.5))"#
            )
        );
        let split_term = forgiving_term("spiderverse").expect("spiderverse splits");
        assert_eq!(
            build_release_group_search_query("spiderverse", SearchTerm::Forgiving).as_deref(),
            Some(
                format!(
                    "releasegroup:{split_term}^3 OR release:{split_term}^2 OR artist:{split_term}^0.5"
                )
                .as_str()
            )
        );
        assert_eq!(
            build_release_group_search_query("a b", SearchTerm::Forgiving),
            None
        );
        assert_eq!(
            build_release_group_search_query("u2", SearchTerm::Forgiving),
            None
        );
    }
}
