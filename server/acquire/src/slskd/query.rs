//! Soulseek query construction: sanitizing, diacritic folding, artist wildcards, ladders.
//!
//! Soulseek ANDs every query word, so a specific query sometimes returns
//! nothing when a broader one returns thousands (verified live), so the
//! ladders escalate from most-specific to broadest, and the scorer narrows
//! back down.

use std::collections::HashSet;

use droppedneedle_library::matching::strings::{strip_edition_words, strip_featuring_boundary};
use unicode_normalization::UnicodeNormalization as _;

/// A letter of the Latin script, by its Unicode blocks.
fn is_latin_letter(ch: char) -> bool {
    ch.is_alphabetic()
        && matches!(
            ch,
            'A'..='Z'
                | 'a'..='z'
                | '\u{aa}'
                | '\u{ba}'
                | '\u{c0}'..='\u{24f}'
                | '\u{250}'..='\u{2af}'
                | '\u{1d00}'..='\u{1dbf}'
                | '\u{1e00}'..='\u{1eff}'
                | '\u{2c60}'..='\u{2c7f}'
                | '\u{a720}'..='\u{a7ff}'
                | '\u{ab30}'..='\u{ab6f}'
                | '\u{ff21}'..='\u{ff3a}'
                | '\u{ff41}'..='\u{ff5a}'
        )
}

/// Fold Latin diacritics and non-decomposing Latin characters to ASCII
/// equivalents while preserving case and non-Latin scripts (Cyrillic `Й`/`И`,
/// Japanese kana dakuten, CJK).
#[must_use]
pub fn fold_latin_diacritics(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut after_latin = false;
    for ch in text.nfd() {
        if ('\u{0300}'..='\u{036f}').contains(&ch) {
            if !after_latin {
                kept.push(ch);
            }
            continue;
        }
        after_latin = is_latin_letter(ch);
        match ch {
            'ø' => kept.push('o'),
            'Ø' => kept.push('O'),
            'æ' => kept.push_str("ae"),
            'Æ' => kept.push_str("Ae"),
            'œ' => kept.push_str("oe"),
            'Œ' => kept.push_str("Oe"),
            'ß' => kept.push_str("ss"),
            'ẞ' => kept.push_str("SS"),
            'đ' | 'ð' => kept.push('d'),
            'Đ' | 'Ð' => kept.push('D'),
            'ł' => kept.push('l'),
            'Ł' => kept.push('L'),
            'þ' => kept.push_str("th"),
            'Þ' => kept.push_str("Th"),
            'ı' => kept.push('i'),
            other => kept.push(other),
        }
    }
    kept.nfc().collect()
}

/// Strip Soulseek operators (space-surrounded hyphens, parentheses) that
/// confuse the search, while preserving hyphens inside names like `AC-DC` /
/// `Jay-Z`. Typographic apostrophes are normalised
/// to the straight ASCII form: MusicBrainz metadata uses ' but shared files
/// are almost always named with `'`.
#[must_use]
pub fn sanitize_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for ch in query.chars() {
        match ch {
            '\u{2018}' | '\u{2019}' | '\u{201B}' | '\u{02BC}' => out.push('\''),
            '(' | ')' => out.push(' '),
            _ => out.push(ch),
        }
    }
    // Collapse space-surrounded hyphens without touching in-word hyphens.
    let mut collapsed = String::with_capacity(out.len());
    let chars: Vec<char> = out.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let is_spaced_hyphen = chars[index] == '-'
            && index > 0
            && chars[index - 1].is_whitespace()
            && index + 1 < chars.len()
            && chars[index + 1].is_whitespace();
        if is_spaced_hyphen {
            collapsed.push(' ');
            index += 1;
        } else {
            collapsed.push(chars[index]);
            index += 1;
        }
    }
    collapsed.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Earliest byte index of a case-insensitive spaced `" with "` separator.
fn find_spaced_with(text: &str) -> Option<usize> {
    for (idx, ch) in text.char_indices() {
        if ch == ' '
            && text[idx..]
                .get(..6)
                .is_some_and(|slice| slice.eq_ignore_ascii_case(" with "))
        {
            return Some(idx);
        }
    }
    None
}

/// First credited artist of a joined credit string.
/// MusicBrainz joins multi-artist credits (`"YMO, ..."`) and featured guests,
/// but Soulseek ANDs every query word, so each extra credit is another term no
/// peer path contains (issue #373). Preserves `" & "` so duos and bands like
/// `"Simon & Garfunkel"` stay intact on the first rung; see
/// [`artist_before_ampersand`] for the collaboration fallback.
#[must_use]
pub fn primary_artist(artist: &str) -> &str {
    let base = strip_featuring_boundary(artist);
    let cut = [
        base.find([',', ';', '×']),
        base.find(" / "),
        find_spaced_with(base),
    ]
    .into_iter()
    .flatten()
    .min();
    let first = cut.map_or(base, |idx| &base[..idx]).trim();
    if !first.is_empty() {
        first
    } else if !base.is_empty() {
        base
    } else {
        artist
    }
}

/// Text before `" & "` when both sides are non-empty, for collaboration
/// fallbacks such as `"Fred again.. & Brian Eno"` -> `"Fred again.."`.
#[must_use]
pub fn artist_before_ampersand(artist: &str) -> Option<&str> {
    let (left, right) = artist.split_once(" & ")?;
    let (left, right) = (left.trim(), right.trim());
    (!left.is_empty() && !right.is_empty()).then_some(left)
}

/// Album title without edition parentheticals or a subtitle tail.
/// `Euphoria (International Edition)` -> `Euphoria`;
/// `Devil May Cry: Season 2 (Soundtrack ...)` -> `Devil May Cry`.
/// Last-resort rungs only: the scorer still narrows the broader result set
/// back down.
#[must_use]
pub fn stripped_album_title(album: &str) -> String {
    let no_parens = strip_balanced(album, '(', ')');
    let no_brackets = strip_balanced(&no_parens, '[', ']');
    let no_subtitle = no_brackets.split(':').next().unwrap_or("").to_owned();
    no_subtitle.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_balanced(text: &str, open: char, close: char) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0;
    for ch in text.chars() {
        if ch == open {
            depth += 1;
            out.push(' ');
        } else if ch == close {
            if depth > 0 {
                depth -= 1;
            }
            out.push(' ');
        } else if depth == 0 {
            out.push(ch);
        } else {
            out.push(' ');
        }
    }
    out
}

/// Edition-stripped and subtitle-stripped album variants distinct from `album`.
fn stripped_album_variants(album: &str) -> Vec<String> {
    let exact_lower = sanitize_query(album).to_lowercase();
    let edition_only = sanitize_query(&strip_edition_words(album));
    let paren_and_sub = sanitize_query(&stripped_album_title(album));
    let both = sanitize_query(&strip_edition_words(&paren_and_sub));
    let candidates = if edition_only.eq_ignore_ascii_case(&paren_and_sub) {
        [paren_and_sub, both, edition_only]
    } else {
        [edition_only, paren_and_sub, both]
    };
    let mut seen = HashSet::new();
    seen.insert(exact_lower);
    let mut out = Vec::new();
    for cand in candidates {
        let key = cand.to_lowercase();
        if !cand.is_empty() && seen.insert(key) {
            out.push(cand);
        }
    }
    out
}

/// Blocked-artist workaround: Soulseek's server
/// filters searches containing certain artist terms (DMCA), returning 0
/// results no matter what else is in the query ("Enter Shikari" ->
/// nothing). Replacing the first letter of each word with Soulseek's
/// leading wildcard defeats the filter while matching the same files
/// ("*nter *hikari" -> lots). An apostrophe right after the first letter is
/// absorbed into the wildcard (D'Angelo -> *Angelo) so matching no longer
/// depends on the peer's apostrophe form.
#[must_use]
pub fn wildcard_artist(artist: &str) -> String {
    artist
        .split_whitespace()
        .map(wildcard_word)
        .collect::<Vec<_>>()
        .join(" ")
}

fn wildcard_word(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if !first.is_alphabetic() {
        return word.to_owned();
    }
    let mut rest: String = chars.collect();
    if rest.starts_with('\'') || rest.starts_with('\u{2019}') {
        rest = rest.chars().skip(1).collect();
    }
    // Keep short words exact: "*" plus a lone char matches far too much.
    if rest.chars().count() >= 2 {
        format!("*{rest}")
    } else {
        word.to_owned()
    }
}

fn dedupe_queries(queries: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for query in queries {
        if !query.is_empty() && seen.insert(query.to_lowercase()) {
            out.push(query);
        }
    }
    out
}

fn dedupe_rungs(rungs: Vec<QueryRung>) -> Vec<QueryRung> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for rung in rungs {
        if !rung.query.is_empty() && seen.insert(rung.query.to_lowercase()) {
            out.push(rung);
        }
    }
    out
}

fn build_album_query(artist: &str, album: &str, year: Option<i32>) -> String {
    let mut parts = vec![artist.to_owned(), album.to_owned()];
    if let Some(year) = year {
        parts.push(year.to_string());
    }
    sanitize_query(&parts.join(" - "))
}

fn build_track_query(artist: &str, track: &str, album: Option<&str>) -> String {
    let mut parts = vec![artist.to_owned(), track.to_owned()];
    if let Some(album) = album {
        parts.push(album.to_owned());
    }
    sanitize_query(&parts.join(" - "))
}

/// Collapse a dot-separated single-letter acronym (`R.E.M.` -> `REM`,
/// `N.W.A.` -> `NWA`) so Soulseek does not drop 1-character tokens.
fn collapse_acronym(token: &str) -> Option<String> {
    let core = token.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '.');
    if !core.contains('.') || core.contains("..") {
        return None;
    }
    let trimmed = core.strip_suffix('.').unwrap_or(core);
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() >= 2
        && parts
            .iter()
            .all(|part| part.chars().count() == 1 && part.chars().all(char::is_alphabetic))
    {
        Some(parts.concat())
    } else {
        None
    }
}

/// Produce a punctuation-neutral form of an artist name or title:
/// collapses dot-separated acronyms (`R.E.M.` -> `REM`), drops intra-word
/// non-separator punctuation (`P!nk` -> `Pnk`), replaces separator punctuation
/// with spaces (`AC/DC` -> `AC DC`, `BEG!` -> `BEG`), and keeps apostrophes.
fn punctuation_neutral(text: &str) -> Option<String> {
    let exact = sanitize_query(text);
    let mut out_tokens: Vec<String> = Vec::new();
    for token in exact.split_whitespace() {
        if let Some(acronym) = collapse_acronym(token) {
            out_tokens.push(acronym);
            continue;
        }
        let chars: Vec<char> = token.chars().collect();
        let mut cleaned = String::with_capacity(token.len());
        for (i, &ch) in chars.iter().enumerate() {
            let is_unicode_sep = matches!(
                ch,
                '\u{2010}'..='\u{2015}' | '−' | '…' | '“' | '”' | '：' | '／' | '、'
            );
            if is_unicode_sep {
                cleaned.push(' ');
            } else if ch.is_ascii_punctuation() && ch != '\'' {
                let is_separator = matches!(ch, '/' | '-' | '&' | ':');
                let flanked = i > 0
                    && i + 1 < chars.len()
                    && chars[i - 1].is_ascii_alphanumeric()
                    && chars[i + 1].is_ascii_alphanumeric();
                if !is_separator && flanked {
                    // Drop intra-word punctuation cleanly (e.g. `P!nk` -> `Pnk`).
                } else {
                    cleaned.push(' ');
                }
            } else {
                cleaned.push(ch);
            }
        }
        for part in cleaned.split_whitespace() {
            out_tokens.push(part.to_owned());
        }
    }
    let neutral = out_tokens.join(" ");
    (!neutral.is_empty() && neutral != exact).then_some(neutral)
}

/// Whether the album title adds no distinct word beyond the primary artist
/// (self-titled albums like `Weezer - Weezer` or `Metallica - Metallica`).
fn is_self_titled(primary: &str, album: &str) -> bool {
    let words_of = |s: &str| -> Vec<String> {
        fold_latin_diacritics(s)
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let artist_words = words_of(primary);
    let album_words = words_of(album);
    !album_words.is_empty()
        && (artist_words == album_words || album_words.iter().all(|w| artist_words.contains(w)))
}

/// Which stage of the album ladder a rung belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LadderStage {
    /// Names the album (or artist + album + year for self-titled releases).
    Specific,
    /// Broad fallback (artist-only or un-yeared self-titled): gated on
    /// specific rungs finding nothing viable.
    ArtistOnly,
}

/// One rung of the album query ladder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryRung {
    pub query: String,
    pub stage: LadderStage,
    /// Ask slskd for bounded response/file limits (artist-only and un-yeared
    /// self-titled rungs, #735).
    pub bounded: bool,
}

/// Structured album query rungs with stage and slskd limit metadata.
///
/// Non-self-titled albums lead with un-yeared `artist album` (finding original
/// pressings, remasters, reissues, and undated folders on rung 0), followed by
/// its blocked-artist wildcard sibling, punctuation-neutral and
/// diacritic-folded variants, yeared disambiguation rungs, edition-stripped
/// rungs, ampersand-split collaboration fallbacks, and bounded artist-only
/// rungs.
///
/// Self-titled albums keep `year` on rung 0 when known (and mark all un-yeared
/// fallbacks `ArtistOnly` + `bounded: true`); when `year` is unknown, every
/// rung is marked `bounded: true` so slskd never runs an unbounded self-titled
/// query (#735).
#[must_use]
pub fn album_query_rungs(artist: &str, album: &str, year: Option<i32>) -> Vec<QueryRung> {
    let primary = primary_artist(artist);
    let primary_sanitized = sanitize_query(primary);
    let wildcard = wildcard_artist(&primary_sanitized);
    let neutral_artist = punctuation_neutral(primary);
    let neutral_album = punctuation_neutral(album);
    let folded_artist = fold_latin_diacritics(primary);
    let folded_album = fold_latin_diacritics(album);
    let has_neutral = neutral_artist.is_some() || neutral_album.is_some();
    let has_folded = folded_artist != primary || folded_album != album;

    let mut specific: Vec<QueryRung> = Vec::new();
    let mut artist_only: Vec<QueryRung> = Vec::new();

    let push_specific = |list: &mut Vec<QueryRung>, query: String, bounded: bool| {
        list.push(QueryRung {
            query,
            stage: LadderStage::Specific,
            bounded,
        });
    };
    let push_artist_only = |list: &mut Vec<QueryRung>, query: String| {
        list.push(QueryRung {
            query,
            stage: LadderStage::ArtistOnly,
            bounded: true,
        });
    };

    if is_self_titled(primary, album) {
        if let Some(year) = year {
            push_specific(
                &mut specific,
                build_album_query(primary, album, Some(year)),
                false,
            );
            push_specific(
                &mut specific,
                build_album_query(&wildcard, album, Some(year)),
                false,
            );
            if has_neutral {
                push_specific(
                    &mut specific,
                    build_album_query(
                        neutral_artist.as_deref().unwrap_or(primary),
                        neutral_album.as_deref().unwrap_or(album),
                        Some(year),
                    ),
                    false,
                );
            }
            if has_folded {
                push_specific(
                    &mut specific,
                    build_album_query(&folded_artist, &folded_album, Some(year)),
                    false,
                );
            }
            push_artist_only(&mut artist_only, build_album_query(primary, album, None));
            push_artist_only(&mut artist_only, build_album_query(&wildcard, album, None));
            if has_neutral {
                push_artist_only(
                    &mut artist_only,
                    build_album_query(
                        neutral_artist.as_deref().unwrap_or(primary),
                        neutral_album.as_deref().unwrap_or(album),
                        None,
                    ),
                );
            }
            if has_folded {
                push_artist_only(
                    &mut artist_only,
                    build_album_query(&folded_artist, &folded_album, None),
                );
            }
        } else {
            push_specific(&mut specific, build_album_query(primary, album, None), true);
            push_specific(
                &mut specific,
                build_album_query(&wildcard, album, None),
                true,
            );
            if has_neutral {
                push_specific(
                    &mut specific,
                    build_album_query(
                        neutral_artist.as_deref().unwrap_or(primary),
                        neutral_album.as_deref().unwrap_or(album),
                        None,
                    ),
                    true,
                );
            }
            if has_folded {
                push_specific(
                    &mut specific,
                    build_album_query(&folded_artist, &folded_album, None),
                    true,
                );
            }
        }
    } else {
        push_specific(
            &mut specific,
            build_album_query(primary, album, None),
            false,
        );
        push_specific(
            &mut specific,
            build_album_query(&wildcard, album, None),
            false,
        );
        if has_neutral {
            push_specific(
                &mut specific,
                build_album_query(
                    neutral_artist.as_deref().unwrap_or(primary),
                    neutral_album.as_deref().unwrap_or(album),
                    None,
                ),
                false,
            );
        }
        if has_folded {
            push_specific(
                &mut specific,
                build_album_query(&folded_artist, &folded_album, None),
                false,
            );
        }
        if let Some(year) = year {
            push_specific(
                &mut specific,
                build_album_query(primary, album, Some(year)),
                false,
            );
            push_specific(
                &mut specific,
                build_album_query(&wildcard, album, Some(year)),
                false,
            );
        }

        let stripped_variants = stripped_album_variants(album);
        for stripped in &stripped_variants {
            let folded_stripped = fold_latin_diacritics(stripped);
            let stripped_has_folded = folded_artist != primary || folded_stripped != *stripped;
            if is_self_titled(primary, stripped) {
                if let Some(year) = year {
                    push_specific(
                        &mut specific,
                        build_album_query(primary, stripped, Some(year)),
                        false,
                    );
                    push_specific(
                        &mut specific,
                        build_album_query(&wildcard, stripped, Some(year)),
                        false,
                    );
                    if stripped_has_folded {
                        push_specific(
                            &mut specific,
                            build_album_query(&folded_artist, &folded_stripped, Some(year)),
                            false,
                        );
                    }
                }
                push_artist_only(&mut artist_only, build_album_query(primary, stripped, None));
                push_artist_only(
                    &mut artist_only,
                    build_album_query(&wildcard, stripped, None),
                );
                if stripped_has_folded {
                    push_artist_only(
                        &mut artist_only,
                        build_album_query(&folded_artist, &folded_stripped, None),
                    );
                }
            } else {
                push_specific(
                    &mut specific,
                    build_album_query(primary, stripped, None),
                    false,
                );
                push_specific(
                    &mut specific,
                    build_album_query(&wildcard, stripped, None),
                    false,
                );
                if stripped_has_folded {
                    push_specific(
                        &mut specific,
                        build_album_query(&folded_artist, &folded_stripped, None),
                        false,
                    );
                }
                if let Some(year) = year {
                    push_specific(
                        &mut specific,
                        build_album_query(primary, stripped, Some(year)),
                        false,
                    );
                    push_specific(
                        &mut specific,
                        build_album_query(&wildcard, stripped, Some(year)),
                        false,
                    );
                }
            }
        }

        if let Some(before_amp) = artist_before_ampersand(primary) {
            let amp_self = is_self_titled(before_amp, album);
            if amp_self {
                if let Some(year) = year {
                    push_specific(
                        &mut specific,
                        build_album_query(before_amp, album, Some(year)),
                        false,
                    );
                }
                push_artist_only(&mut artist_only, build_album_query(before_amp, album, None));
            } else {
                push_specific(
                    &mut specific,
                    build_album_query(before_amp, album, None),
                    false,
                );
            }
            for stripped in &stripped_variants {
                if is_self_titled(before_amp, stripped) {
                    push_artist_only(
                        &mut artist_only,
                        build_album_query(before_amp, stripped, None),
                    );
                } else {
                    push_specific(
                        &mut specific,
                        build_album_query(before_amp, stripped, None),
                        false,
                    );
                }
            }
        }
    }

    for query in artist_only_queries(artist) {
        push_artist_only(&mut artist_only, query);
    }

    specific.extend(artist_only);
    dedupe_rungs(specific)
}

/// Most-specific-first album queries, delegating to [`album_query_rungs`].
#[must_use]
pub fn album_query_ladder(artist: &str, album: &str, year: Option<i32>) -> Vec<String> {
    album_query_rungs(artist, album, year)
        .into_iter()
        .map(|rung| rung.query)
        .collect()
}

/// The album ladder's last rungs: the primary artist alone, its wildcard, and
/// its Latin-diacritic-folded form when different. They only need to find one
/// folder, so they ask slskd for bounded limits (#735).
#[must_use]
pub fn artist_only_queries(artist: &str) -> Vec<String> {
    let primary = sanitize_query(primary_artist(artist));
    let wildcard = wildcard_artist(&primary);
    let folded = sanitize_query(&fold_latin_diacritics(&primary));
    dedupe_queries(vec![primary, wildcard, folded])
}

/// Most-specific-first track queries:
/// artist+track+album (with neutral, folded, and stripped-album fallbacks) ->
/// artist+track (with wildcard, neutral, folded, and ampersand-split fallbacks).
/// Keeps the track title at every rung so the track matcher can match.
#[must_use]
pub fn track_query_ladder(artist: &str, track: &str, album: Option<&str>) -> Vec<String> {
    let primary = primary_artist(artist);
    let wildcard = wildcard_artist(&sanitize_query(primary));
    let neutral_artist = punctuation_neutral(primary);
    let neutral_track = punctuation_neutral(track);
    let folded_artist = fold_latin_diacritics(primary);
    let folded_track = fold_latin_diacritics(track);
    let mut queries = Vec::new();

    if let Some(album_title) = album {
        queries.push(build_track_query(primary, track, Some(album_title)));
        queries.push(build_track_query(&wildcard, track, Some(album_title)));
        let neutral_album = punctuation_neutral(album_title);
        if neutral_artist.is_some() || neutral_track.is_some() || neutral_album.is_some() {
            queries.push(build_track_query(
                neutral_artist.as_deref().unwrap_or(primary),
                neutral_track.as_deref().unwrap_or(track),
                Some(neutral_album.as_deref().unwrap_or(album_title)),
            ));
        }
        let folded_album = fold_latin_diacritics(album_title);
        if folded_artist != primary || folded_track != track || folded_album != album_title {
            queries.push(build_track_query(
                &folded_artist,
                &folded_track,
                Some(&folded_album),
            ));
        }
        for stripped in stripped_album_variants(album_title) {
            queries.push(build_track_query(primary, track, Some(&stripped)));
            queries.push(build_track_query(&wildcard, track, Some(&stripped)));
        }
    }

    queries.push(build_track_query(primary, track, None));
    queries.push(build_track_query(&wildcard, track, None));
    if neutral_artist.is_some() || neutral_track.is_some() {
        queries.push(build_track_query(
            neutral_artist.as_deref().unwrap_or(primary),
            neutral_track.as_deref().unwrap_or(track),
            None,
        ));
    }
    if folded_artist != primary || folded_track != track {
        queries.push(build_track_query(&folded_artist, &folded_track, None));
    }
    if let Some(before_amp) = artist_before_ampersand(primary) {
        queries.push(build_track_query(before_amp, track, None));
    }

    dedupe_queries(queries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_titled_album_keeps_year_at_rung_zero_and_bounds_unyeared_fallback() {
        let rungs = album_query_rungs("Weezer", "Weezer", Some(2016));
        assert_eq!(
            rungs[0],
            QueryRung {
                query: "Weezer Weezer 2016".to_owned(),
                stage: LadderStage::Specific,
                bounded: false,
            }
        );
        assert_eq!(
            rungs[1],
            QueryRung {
                query: "*eezer Weezer 2016".to_owned(),
                stage: LadderStage::Specific,
                bounded: false,
            }
        );
        let unyeared = rungs
            .iter()
            .find(|r| r.query == "Weezer Weezer")
            .expect("un-yeared self-titled fallback present");
        assert_eq!(unyeared.stage, LadderStage::ArtistOnly);
        assert!(unyeared.bounded);
        assert!(
            rungs
                .iter()
                .filter(|r| !r.query.contains("2016"))
                .all(|r| r.stage == LadderStage::ArtistOnly && r.bounded),
            "every un-yeared self-titled rung must be ArtistOnly and bounded: {rungs:?}"
        );

        let no_year = album_query_rungs("Weezer", "Weezer", None);
        assert!(!no_year.is_empty());
        assert!(
            no_year.iter().all(|r| r.bounded),
            "self-titled album with no year must bound every rung: {no_year:?}"
        );

        // Edition-stripped self-titled album ("Weezer (Deluxe Edition)") keeps
        // yeared stripped rung unbounded and bounds un-yeared stripped rung.
        let deluxe = album_query_rungs("Weezer", "Weezer (Deluxe Edition)", Some(2016));
        let deluxe_yeared = deluxe
            .iter()
            .find(|r| r.query == "Weezer Weezer 2016")
            .expect("yeared stripped self-titled present");
        assert_eq!(deluxe_yeared.stage, LadderStage::Specific);
        assert!(!deluxe_yeared.bounded);
        let deluxe_unyeared = deluxe
            .iter()
            .find(|r| r.query == "Weezer Weezer")
            .expect("un-yeared stripped self-titled present");
        assert_eq!(deluxe_unyeared.stage, LadderStage::ArtistOnly);
        assert!(deluxe_unyeared.bounded);
    }

    #[test]
    fn query_normalization_diacritics_primary_artist_punctuation_and_stripped() {
        // Latin diacritic folding preserves case and non-Latin scripts.
        assert_eq!(fold_latin_diacritics("Sigur Rós"), "Sigur Ros");
        assert_eq!(fold_latin_diacritics("Björk"), "Bjork");
        assert_eq!(fold_latin_diacritics("Mötley Crüe"), "Motley Crue");
        assert_eq!(fold_latin_diacritics("Röyksopp"), "Royksopp");
        assert_eq!(
            fold_latin_diacritics("Æon Œuvre Straße ẞ"),
            "Aeon Oeuvre Strasse SS"
        );
        assert_eq!(
            fold_latin_diacritics("Łódź Ðorđe Þór ı"),
            "Lodz Dorde Thor i"
        );
        assert_eq!(fold_latin_diacritics("Йода"), "Йода");
        assert_eq!(fold_latin_diacritics("ガゼット"), "ガゼット");

        // primary_artist: featuring, unambiguous separators, AC/DC, Simon & Garfunkel, Little Feat.
        assert_eq!(primary_artist("Artist feat. Guest"), "Artist");
        assert_eq!(primary_artist("Artist (ft. Guest)"), "Artist");
        assert_eq!(primary_artist("Little Feat"), "Little Feat");
        assert_eq!(primary_artist("Feat. C"), "Feat. C");
        assert_eq!(primary_artist("YMO, Some Guest"), "YMO");
        assert_eq!(primary_artist("Alpha; Beta"), "Alpha");
        assert_eq!(primary_artist("Alpha × Beta"), "Alpha");
        assert_eq!(primary_artist("Alpha / Beta"), "Alpha");
        assert_eq!(primary_artist("AC/DC"), "AC/DC");
        assert_eq!(
            primary_artist("Miles Davis with John Coltrane"),
            "Miles Davis"
        );
        assert_eq!(primary_artist("Simon & Garfunkel"), "Simon & Garfunkel");
        assert_eq!(artist_before_ampersand("Simon & Garfunkel"), Some("Simon"));
        assert_eq!(
            artist_before_ampersand("Fred again.. & Brian Eno"),
            Some("Fred again..")
        );
        assert_eq!(artist_before_ampersand("Solo Artist"), None);

        // Punctuation neutralization on single-word titles, acronyms, intra-word punct, separators.
        let vana = album_query_ladder("Vana", "BEG!", None);
        assert_eq!(vana[0], "Vana BEG!");
        assert!(vana.contains(&"Vana BEG".to_owned()), "{vana:?}");

        let pink = album_query_ladder("P!nk", "Funhouse", None);
        assert_eq!(pink[0], "P!nk Funhouse");
        assert!(pink.contains(&"Pnk Funhouse".to_owned()), "{pink:?}");

        let rem = album_query_ladder("R.E.M.", "Automatic for the People", None);
        assert!(
            rem.contains(&"REM Automatic for the People".to_owned()),
            "{rem:?}"
        );

        let nwa = album_query_ladder("N.W.A.", "Straight Outta Compton", None);
        assert!(
            nwa.contains(&"NWA Straight Outta Compton".to_owned()),
            "{nwa:?}"
        );

        let acdc = album_query_ladder("AC/DC", "Back in Black", None);
        assert_eq!(acdc[0], "AC/DC Back in Black");
        assert!(acdc.contains(&"AC DC Back in Black".to_owned()), "{acdc:?}");

        let panic = album_query_ladder("Panic! at the Disco", "Pretty. Odd.", None);
        assert!(
            panic.contains(&"Panic at the Disco Pretty Odd".to_owned()),
            "{panic:?}"
        );

        // Preserves "Simon & Garfunkel" on Rung 0, emits ampersand-split fallback.
        let sg = album_query_ladder("Simon & Garfunkel", "Bridge Over Troubled Water", None);
        assert_eq!(sg[0], "Simon & Garfunkel Bridge Over Troubled Water");
        assert!(
            sg.contains(&"Simon Bridge Over Troubled Water".to_owned()),
            "{sg:?}"
        );

        // Diacritics in artist & album emit folded rung and folded artist-only query.
        let sigur = album_query_ladder("Sigur Rós", "Ágætis byrjun", Some(1999));
        assert_eq!(sigur[0], "Sigur Rós Ágætis byrjun");
        assert!(
            sigur.contains(&"Sigur Ros Agaetis byrjun".to_owned()),
            "{sigur:?}"
        );
        assert!(
            artist_only_queries("Björk").contains(&"Bjork".to_owned()),
            "artist_only_queries includes folded form"
        );

        // Edition-stripped rungs combine strip_edition_words and stripped_album_title.
        let edition = album_query_ladder("Artist", "Night Shift - Deluxe Edition", None);
        assert!(
            edition
                .iter()
                .any(|q| q.eq_ignore_ascii_case("Artist Night Shift")),
            "{edition:?}"
        );
        let subtitle = album_query_ladder("Artist", "Devil May Cry: Season 2 (Soundtrack)", None);
        assert!(
            subtitle.contains(&"Artist Devil May Cry".to_owned()),
            "{subtitle:?}"
        );

        // Upgraded track_query_ladder uses primary_artist, neutral, diacritic fold, stripped album.
        let track = track_query_ladder(
            "Mötley Crüe feat. Guest",
            "Kickstart My Heart!",
            Some("Dr. Feelgood (Deluxe Edition)"),
        );
        assert_eq!(
            track[0],
            "Mötley Crüe Kickstart My Heart! Dr. Feelgood Deluxe Edition"
        );
        assert!(
            !track.iter().any(|q| q.contains("Guest")),
            "featuring stripped from track ladder: {track:?}"
        );
        assert!(
            track.contains(&"Motley Crue Kickstart My Heart!".to_owned()),
            "diacritic fold in track ladder: {track:?}"
        );
        assert!(
            track.contains(&"Mötley Crüe Kickstart My Heart".to_owned()),
            "punctuation neutral in track ladder: {track:?}"
        );
        assert!(
            track.contains(&"Mötley Crüe Kickstart My Heart! Dr. Feelgood".to_owned()),
            "stripped album in track ladder: {track:?}"
        );
    }
}
