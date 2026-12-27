//! String distance for titles and names, after beets' `string_dist`.
//!
//! Both sides are folded (compatibility decomposition, accents dropped,
//! a few Latin letters without a decomposition spelled out, lowercase,
//! letters and digits only) and compared by normalized Levenshtein
//! distance. CJK and kana stay as written: transliterating them loses
//! more than it gains. Parts that commonly differ between a file's tags
//! and MusicBrainz (a leading "The", "feat." tails, parenthesized and
//! bracketed suffixes, "Part 2" tails, "EP"/"single" markers) cost less
//! than the rest of the string, with beets' weights.

use std::borrow::Cow;

use unicode_normalization::UnicodeNormalization as _;
use unicode_normalization::char::is_combining_mark;

/// Comparable form: no accents, no punctuation, no spaces, lowercase.
pub fn fold(value: &str) -> String {
    if value.is_ascii() {
        let mut out = String::with_capacity(value.len());
        for &byte in value.as_bytes() {
            if byte.is_ascii_alphanumeric() {
                out.push(byte.to_ascii_lowercase() as char);
            }
        }
        return out;
    }
    let mut out = String::with_capacity(value.len());
    for character in value.nfkd() {
        if is_combining_mark(character) {
            continue;
        }
        match character {
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            'ø' | 'Ø' => out.push('o'),
            'ß' => out.push_str("ss"),
            'đ' | 'Đ' | 'ð' | 'Ð' => out.push('d'),
            'ł' | 'Ł' => out.push('l'),
            'þ' | 'Þ' => out.push_str("th"),
            'ı' => out.push('i'),
            other if other.is_alphanumeric() => out.extend(other.to_lowercase()),
            _ => {}
        }
    }
    out
}

/// Distance between two names in `[0, 1]`, plus small extra penalties
/// for the down-weighted parts (so the result can slightly exceed 1).
/// Two blanks are equal; one blank is as far as it gets.
pub fn string_dist(left: &str, right: &str) -> f64 {
    let mut left = prepare(left);
    let mut right = prepare(right);
    let mut base = basic_dist(&left, &right);
    if base == 0.0 {
        return 0.0;
    }
    let mut penalty = 0.0;
    for (strip, weight) in PATTERNS {
        let left_case = strip(&left);
        let right_case = strip(&right);
        if left_case.as_ref() == left && right_case.as_ref() == right {
            continue;
        }
        let case_dist = basic_dist(&left_case, &right_case);
        let delta = (base - case_dist).max(0.0);
        if delta == 0.0 {
            continue;
        }
        left = left_case.into_owned();
        right = right_case.into_owned();
        base = case_dist;
        penalty += weight * delta;
        if base == 0.0 {
            break;
        }
    }
    base + penalty
}

const TRAILING_ARTICLES: [(&str, &str); 3] = [(", the", "the"), (", a", "a"), (", an", "an")];

/// Lowercase, move a trailing ", The" (or "A", "An") to the front, and
/// spell `&` as "and".
fn prepare(value: &str) -> String {
    let mut lowered = value.trim().to_lowercase();
    for (suffix, article) in TRAILING_ARTICLES {
        if let Some(head) = lowered.strip_suffix(suffix) {
            let mut moved = String::with_capacity(article.len() + 1 + head.len());
            moved.push_str(article);
            moved.push(' ');
            moved.push_str(head);
            lowered = moved;
            break;
        }
    }
    if lowered.contains('&') {
        lowered.replace('&', "and")
    } else {
        lowered
    }
}

/// Plain normalized Levenshtein distance over the folded strings, with
/// none of beets' discounts: every bracketed part counts in full.
pub fn basic_dist(left: &str, right: &str) -> f64 {
    if left == right {
        return 0.0;
    }
    let left = fold(left);
    let right = fold(right);
    if left == right {
        return 0.0;
    }
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    levenshtein(&left, &right) as f64 / left.len().max(right.len()) as f64
}

fn levenshtein(left: &[char], right: &[char]) -> usize {
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0; right.len() + 1];
    for (row, left_char) in left.iter().enumerate() {
        current[0] = row + 1;
        for (column, right_char) in right.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_char != right_char);
            current[column + 1] = substitution
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

type Strip = fn(&str) -> Cow<'_, str>;

/// beets' `SD_PATTERNS`, in its order, with its weights.
const PATTERNS: [(Strip, f64); 6] = [
    (strip_leading_the, 0.1),
    (strip_release_kind, 0.0),
    (strip_featuring, 0.1),
    (strip_parenthesized, 0.3),
    (strip_bracketed, 0.3),
    (strip_part, 0.2),
];

fn strip_leading_the(value: &str) -> Cow<'_, str> {
    Cow::Borrowed(value.strip_prefix("the ").unwrap_or(value))
}

fn is_release_kind_word(word: &str) -> bool {
    let bare = word.trim_matches(|c| matches!(c, '(' | ')' | '[' | ']'));
    bare == "ep" || bare == "single"
}

/// Drop "EP" and "single" words, bare or in brackets.
fn strip_release_kind(value: &str) -> Cow<'_, str> {
    if !value.split(' ').any(is_release_kind_word) {
        return Cow::Borrowed(value);
    }
    Cow::Owned(
        value
            .split(' ')
            .filter(|word| !is_release_kind_word(word))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// A credit's text before a featured-artist marker, trimmed.
///
/// Splits at the earliest whitespace, `(` or `[` boundary followed by
/// `feat.`, `ft.`, `featuring`, `feat:`, `ft:`, `featuring:` (or bare
/// `feat`/`ft` inside parentheses/brackets) and a non-empty guest credit.
/// Returns `(prefix, guest, remainder)` with any matching closing bracket
/// stripped from `guest`. Never splits at offset 0 (`"Feat. C"`), never splits
/// when the marker is the last token (`"Little Feat"` and `"A feat."`), and
/// never splits a bare unbracketed `"feat"` or `"ft"` (`"A feat C"`).
#[must_use]
pub fn split_featuring_boundary(credit: &str) -> Option<(&str, &str, &str)> {
    let trimmed = credit.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let skip_ws = |start: usize| {
        let rest = &trimmed[start..];
        start + (rest.len() - rest.trim_start().len())
    };
    for (idx, ch) in trimmed.char_indices() {
        if idx == 0 {
            continue;
        }
        let (close_char, marker_start) = if ch == '(' || ch == '[' {
            (Some(if ch == '(' { ')' } else { ']' }), skip_ws(idx + 1))
        } else if ch.is_whitespace() {
            let next_start = skip_ws(idx + ch.len_utf8());
            if next_start >= trimmed.len() {
                break;
            }
            if matches!(bytes[next_start], b'(' | b'[') {
                (
                    Some(if bytes[next_start] == b'(' { ')' } else { ']' }),
                    skip_ws(next_start + 1),
                )
            } else {
                (None, next_start)
            }
        } else {
            continue;
        };
        let prefix = trimmed[..idx].trim_end();
        if prefix.is_empty() {
            continue;
        }
        let after_marker = &trimmed[marker_start..];
        let markers: &[&str] = if close_char.is_some() {
            &[
                "featuring:",
                "featuring",
                "feat.",
                "feat:",
                "feat",
                "ft.",
                "ft:",
                "ft",
            ]
        } else {
            &["featuring:", "featuring", "feat.", "feat:", "ft.", "ft:"]
        };
        for marker in markers {
            if after_marker.len() > marker.len()
                && after_marker
                    .get(..marker.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(marker))
            {
                let tail = &after_marker[marker.len()..];
                if let Some(first) = tail.chars().next()
                    && first.is_whitespace()
                    && tail
                        .trim()
                        .trim_end_matches([')', ']'])
                        .trim()
                        .chars()
                        .any(|c| !c.is_whitespace())
                {
                    let (guest, remainder) = if let Some(close) = close_char {
                        if let Some(pos) = tail.find(close) {
                            (tail[..pos].trim(), tail[pos + 1..].trim())
                        } else {
                            (tail.trim().trim_end_matches([')', ']']).trim(), "")
                        }
                    } else {
                        (tail.trim(), "")
                    };
                    if !guest.is_empty() {
                        return Some((prefix, guest, remainder));
                    }
                }
            }
        }
    }
    None
}

/// Cuts at the earliest whitespace, `(` or `[` boundary followed by
/// `feat.`, `ft.`, `featuring`, `feat:`, `ft:`, `featuring:` (or bare
/// `feat`/`ft` inside parentheses/brackets) and a non-empty guest credit.
/// Never cuts at offset 0 (`"Feat. C"` stays intact), never cuts when the
/// marker is the last token (`"Little Feat"` and `"A feat."` stay intact),
/// and never cuts a bare unbracketed `"feat"` or `"ft"` (`"A feat C"`).
#[must_use]
pub fn strip_featuring_boundary(credit: &str) -> &str {
    split_featuring_boundary(credit).map_or_else(|| credit.trim(), |(prefix, _, _)| prefix)
}

/// Drop everything from a "feat." / "ft." / "featuring" marker on.
fn strip_featuring(value: &str) -> Cow<'_, str> {
    Cow::Borrowed(strip_featuring_boundary(value))
}

fn strip_enclosed(value: &str, open: char, close: char) -> Cow<'_, str> {
    let Some(first_open) = value.find(open) else {
        return Cow::Borrowed(value);
    };
    let Some(first_len) = value[first_open..].find(close) else {
        return Cow::Borrowed(value);
    };
    let mut out = String::with_capacity(value.len());
    out.push_str(&value[..first_open]);
    let mut rest = &value[first_open + first_len + close.len_utf8()..];
    while let Some(start) = rest.find(open) {
        let Some(length) = rest[start..].find(close) else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[start + length + close.len_utf8()..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// A title without its parenthesized and bracketed parts, spaces
/// collapsed: "Moonchild (including The Dream)" is "Moonchild".
pub fn without_brackets(value: &str) -> String {
    strip_bracketed(&strip_parenthesized(value))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A title without its parenthesized and bracketed parts or a "feat."
/// tail, lowercased: the decorations [`string_dist`] discounts.
/// "Song (feat. X) [Remaster]" is "song".
pub fn undecorated(value: &str) -> String {
    without_brackets(&strip_featuring(&value.trim().to_lowercase()))
}

fn strip_parenthesized(value: &str) -> Cow<'_, str> {
    strip_enclosed(value, '(', ')')
}

fn strip_bracketed(value: &str) -> Cow<'_, str> {
    strip_enclosed(value, '[', ']')
}

/// Drop a trailing "Part ..." or "Pt. ..." (with an optional ", ").
fn strip_part(value: &str) -> Cow<'_, str> {
    let mut offset = 0;
    for word in value.split(' ') {
        if (word == "part" || word == "pt.") && offset + word.len() < value.len() {
            return Cow::Borrowed(value[..offset].trim_end().trim_end_matches(','));
        }
        offset += word.len() + 1;
    }
    Cow::Borrowed(value)
}

/// Words that name an edition rather than an album. Album titles drop them
/// before the title gate.
const EDITION_WORDS: [&str; 23] = [
    "deluxe",
    "remastered",
    "remaster",
    "edition",
    "anniversary",
    "special",
    "expanded",
    "complete",
    "bonus",
    "acoustic",
    "live",
    "demo",
    "extended",
    "instrumental",
    "mono",
    "stereo",
    "explicit",
    "clean",
    "version",
    "single",
    "promo",
    "radio edit",
    "reissue",
];

/// An album title without its edition suffix: bracketed parts that name
/// an edition ("Night Shift (Deluxe Edition)", "[Remastered]") and
/// edition words at the end ("Night Shift - Deluxe Edition"). Edition
/// words inside the title proper stay ("Live at Leeds", "Single Life").
/// A title made only of edition words ("Live", "(Remastered)") is kept
/// whole, so it still compares against other titles instead of turning
/// into an empty string that matches every other empty one.
pub fn strip_edition_words(title: &str) -> String {
    let lowered = title.to_lowercase();
    let mut kept = String::with_capacity(lowered.len());
    let mut rest = lowered.as_str();
    while let Some(start) = rest.find(['(', '[', '{']) {
        let close = match rest.as_bytes()[start] {
            b'(' => ')',
            b'[' => ']',
            _ => '}',
        };
        let Some(length) = rest[start..].find(close) else {
            break;
        };
        let inner = &rest[start + 1..start + length];
        kept.push_str(&rest[..start]);
        if !names_edition(inner) {
            kept.push(' ');
            kept.push_str(inner);
            kept.push(' ');
        }
        rest = &rest[start + length + 1..];
    }
    kept.push_str(rest);
    let mut words: Vec<&str> = kept.split_whitespace().collect();
    while let Some(last) = words.last() {
        let bare = last.trim_matches(|c: char| !c.is_alphanumeric());
        let pair = words.len() >= 2
            && bare == "edit"
            && words[words.len() - 2].trim_matches(|c: char| !c.is_alphanumeric()) == "radio";
        let numbered_disc = words.len() >= 2
            && is_number(bare)
            && is_disc_word(words[words.len() - 2].trim_matches(|c: char| !c.is_alphanumeric()));
        if pair || numbered_disc {
            words.truncate(words.len() - 2);
        } else if bare.is_empty() || EDITION_WORDS.contains(&bare) || is_fused_disc(bare) {
            words.pop();
        } else {
            break;
        }
    }
    if words.is_empty() {
        // Only edition words: keep the title proper ("Live (Deluxe)" is
        // "live"), or the whole title when even that is an edition.
        let proper = kept.split_whitespace().collect::<Vec<_>>().join(" ");
        if !proper.is_empty() {
            return proper;
        }
        return lowered
            .split(|c: char| c.is_whitespace() || "()[]{}".contains(c))
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    }
    words.join(" ")
}

/// True when a bracketed part names an edition: it holds an edition word
/// or a disc marker ("Disc 1", "CD2", "2 CD", "2CD").
fn names_edition(inner: &str) -> bool {
    let padded = format!(" {inner} ");
    let words: Vec<&str> = inner
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .collect();
    padded.contains(" radio edit ")
        || words
            .iter()
            .any(|word| EDITION_WORDS.contains(word) || is_fused_disc(word))
        || words.windows(2).any(|pair| {
            (is_disc_word(pair[0]) && is_number(pair[1]))
                || (is_number(pair[0]) && is_disc_count_word(pair[1]))
        })
}

/// The words that number a disc of a set: "cd", "disc", "disk".
fn is_disc_word(word: &str) -> bool {
    matches!(word, "cd" | "disc" | "disk")
}

/// Format words that follow a disc/record count in bracketed edition tags:
/// "[2 CD]", "(2 Discs)", "(3 LP)".
fn is_disc_count_word(word: &str) -> bool {
    matches!(
        word,
        "cd" | "cds" | "disc" | "discs" | "disk" | "disks" | "lp" | "lps"
    )
}

/// A disc marker written as one word: "cd1", "disc2", "2cd", "3lp".
fn is_fused_disc(word: &str) -> bool {
    ["cd", "disc", "disk"]
        .iter()
        .any(|marker| word.strip_prefix(marker).is_some_and(is_number))
        || ["cd", "cds", "disc", "discs", "disk", "disks", "lp", "lps"]
            .iter()
            .any(|marker| word.strip_suffix(marker).is_some_and(is_number))
}

fn is_number(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c.is_ascii_digit())
}

/// The artists in a credit string, split on collaboration separators
/// (`;`, `&`, `,`, `/`, `+`, `×`, and the words feat, ft, featuring, with,
/// vs), each folded, sorted, repeats kept. A name that folds to nothing
/// ("!!!") is kept as its trimmed, lowercased text.
fn artist_tokens(credit: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    for word in credit.split_whitespace() {
        let bare = word
            .trim_end_matches('.')
            .trim_matches(|c| c == '(' || c == ')')
            .to_lowercase();
        if matches!(bare.as_str(), "feat" | "ft" | "featuring" | "with" | "vs") {
            parts.push(String::new());
            continue;
        }
        for character in word.chars() {
            if matches!(character, ';' | '×' | '&' | '+' | ',' | '/') {
                parts.push(String::new());
            } else if let Some(last) = parts.last_mut() {
                last.push(character);
            }
        }
        if let Some(last) = parts.last_mut() {
            last.push(' ');
        }
    }
    let mut tokens: Vec<String> = parts
        .iter()
        .filter_map(|part| {
            let folded = fold(part);
            let trimmed = part.trim();
            if !folded.is_empty() {
                Some(folded)
            } else if !trimmed.is_empty() {
                Some(trimmed.to_lowercase())
            } else {
                None
            }
        })
        .collect();
    tokens.sort();
    tokens
}

/// A credit's text before a "feat." / "ft." / "featuring" marker, as
/// written: "X feat. Y" and "X (feat. Y)" are "X".
pub fn before_featuring(credit: &str) -> &str {
    strip_featuring_boundary(credit)
}

/// Distance between two artist credits: none when both name the same
/// artists, whatever joins them ("A; B" and "A & B"), else
/// [`string_dist`].
pub fn artist_dist(left: &str, right: &str) -> f64 {
    let tokens = artist_tokens(left);
    if !tokens.is_empty() && tokens == artist_tokens(right) {
        return 0.0;
    }
    string_dist(left, right)
}

/// True when one credit's artists contain the other's ("Iron Coast;
/// Vela" and "Iron Coast"), never for disjoint credits (a tribute band
/// and the band it covers). A repeated artist counts each time.
pub fn artist_subset(left: &str, right: &str) -> bool {
    let left = artist_tokens(left);
    let right = artist_tokens(right);
    !left.is_empty() && !right.is_empty() && (contains(&left, &right) || contains(&right, &left))
}

/// True when every token of `inner` is in `outer` at least as often.
fn contains(outer: &[String], inner: &[String]) -> bool {
    inner.iter().all(|token| {
        let wanted = inner.iter().filter(|other| *other == token).count();
        outer.iter().filter(|other| *other == token).count() >= wanted
    })
}

/// An ISRC as matching compares it: trimmed, uppercased and without
/// hyphens or spaces, when it has the ISRC shape (two letters, three
/// letters or digits, seven digits). Anything else is none.
pub fn isrc_key(raw: &str) -> Option<String> {
    let key: String = raw
        .trim()
        .chars()
        .filter(|character| *character != '-' && *character != ' ')
        .map(|character| character.to_ascii_uppercase())
        .collect();
    let bytes = key.as_bytes();
    let well_formed = bytes.len() == 12
        && bytes[..2].iter().all(u8::is_ascii_uppercase)
        && bytes[2..5]
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        && bytes[5..].iter().all(u8::is_ascii_digit);
    well_formed.then_some(key)
}

/// Extract a specific calendar date (`YYYY-MM-DD` or `YYYY.MM.DD`) from
/// a title, folder name, disambiguation, or ISO release date.
///
/// Used to separate live recordings from different shows whose titles
/// otherwise differ only by the date. Bare years and year-month strings
/// return `None`.
#[must_use]
pub fn extract_live_date(text: &str) -> Option<(u16, u8, u8)> {
    let bytes = text.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for start in 0..=bytes.len() - 10 {
        if start > 0 && bytes[start - 1].is_ascii_digit() {
            continue;
        }
        if start + 10 < bytes.len() && bytes[start + 10].is_ascii_digit() {
            continue;
        }
        let sep = bytes[start + 4];
        if (sep != b'-' && sep != b'.') || bytes[start + 7] != sep {
            continue;
        }
        let y = &bytes[start..start + 4];
        let m = &bytes[start + 5..start + 7];
        let d = &bytes[start + 8..start + 10];
        if !y.iter().all(u8::is_ascii_digit)
            || !m.iter().all(u8::is_ascii_digit)
            || !d.iter().all(u8::is_ascii_digit)
        {
            continue;
        }
        let Ok(year) = std::str::from_utf8(y)
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or(())
        else {
            continue;
        };
        let Ok(month) = std::str::from_utf8(m)
            .ok()
            .and_then(|s| s.parse::<u8>().ok())
            .ok_or(())
        else {
            continue;
        };
        let Ok(day) = std::str::from_utf8(d)
            .ok()
            .and_then(|s| s.parse::<u8>().ok())
            .ok_or(())
        else {
            continue;
        };
        if (1900..=2100).contains(&year)
            && (1..=12).contains(&month)
            && day >= 1
            && day <= max_day_for_month(year, month)
        {
            return Some((year, month, day));
        }
    }
    None
}

fn max_day_for_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_and_weighs_like_beets() {
        assert_eq!(string_dist("Sigur Rós", "sigur ros"), 0.0);
        assert_eq!(string_dist("Beatles, The", "The Beatles"), 0.0);
        assert_eq!(string_dist("Simon & Garfunkel", "Simon and Garfunkel"), 0.0);
        assert_eq!(string_dist("", ""), 0.0);
        assert_eq!(string_dist("Abbey Road", ""), 1.0);
        // A parenthesized suffix costs 0.3 of what it would otherwise.
        let suffixed = string_dist("Abbey Road", "Abbey Road (Remastered)");
        assert!(suffixed > 0.0 && suffixed < 0.2, "{suffixed}");
        assert!(string_dist("Abbey Road", "Let It Be") > 0.6);
        // CJK stays as written and still compares.
        assert_eq!(string_dist("東京", "東京"), 0.0);
        assert_eq!(string_dist("東京", "大阪"), 1.0);
        assert_eq!(
            strip_edition_words("Night Shift (Deluxe Edition) [Radio Edit]"),
            "night shift"
        );
        assert_eq!(
            strip_edition_words("Night Shift - Remastered"),
            "night shift"
        );
        assert_eq!(strip_edition_words("Live at Leeds"), "live at leeds");
        assert_eq!(strip_edition_words("Live"), "live");
        assert_eq!(strip_edition_words("Live (Deluxe Edition)"), "live");
        assert_eq!(
            strip_edition_words("(Remastered) [Live]"),
            "remastered live"
        );
        assert_eq!(
            strip_edition_words("Songs (From the Basement)"),
            "songs from the basement"
        );
        // Disc markers name a part of a set, not the album.
        assert_eq!(
            strip_edition_words("Back Street Crawler Deluxe CD1"),
            "back street crawler"
        );
        assert_eq!(strip_edition_words("Rumours - Disc 2"), "rumours");
        assert_eq!(strip_edition_words("Rumours (Disc 1 of 2)"), "rumours");
        assert_eq!(strip_edition_words("Rumours [CD2]"), "rumours");
        assert_eq!(strip_edition_words("Discovery"), "discovery");
        assert_eq!(strip_edition_words("Album 2"), "album 2");
        assert_eq!(artist_dist("Iron Coast; Vela", "Vela & Iron Coast"), 0.0);
        assert!(artist_dist("Iron Coast; Vela", "Iron Coast") > 0.2);
        assert!(artist_subset("Iron Coast feat. Vela", "Iron Coast"));
        assert!(!artist_subset("The Tribute Band", "Michael Jackson"));
        // A name of symbols only is an artist, and a repeat is not merged
        // into one.
        assert!(artist_dist("!!! & Foo", "Foo") > 0.0);
        assert!(artist_dist("Foo & Foo", "Foo") > 0.0);
        assert!(artist_subset("!!! & Foo", "Foo"));
        assert!(artist_subset("Foo & Foo", "Foo"));
        assert!(artist_subset("!!!", "!!!"));
    }

    #[test]
    fn strip_featuring_boundary_protects_edge_cases() {
        for (input, expected) in [
            ("Feat. C", "Feat. C"),
            ("  Feat. C  ", "Feat. C"),
            ("(feat. C)", "(feat. C)"),
            ("Little Feat", "Little Feat"),
            ("Little Feat feat. C", "Little Feat"),
            ("A feat.", "A feat."),
            ("A feat C", "A feat C"),
            ("A feat. B", "A"),
            ("A ft. B", "A"),
            ("A featuring B", "A"),
            ("A (feat. B)", "A"),
            ("A ( feat. B)", "A"),
            ("A [ ft. B ]", "A"),
            ("A (feat B)", "A"),
            ("A [ft B]", "A"),
            ("A(feat. B)", "A"),
            ("A[ft. B]", "A"),
            ("A feat: B", "A"),
            ("Sigur Rós feat. Guest", "Sigur Rós"),
        ] {
            assert_eq!(strip_featuring_boundary(input), expected, "{input}");
            assert_eq!(before_featuring(input), expected, "before: {input}");
        }
    }

    #[test]
    fn extract_live_date_reads_iso_and_dotted_dates() {
        assert_eq!(
            extract_live_date("Live at Brixton 1995-03-14"),
            Some((1995, 3, 14))
        );
        assert_eq!(
            extract_live_date("1977.05.08 Barton Hall"),
            Some((1977, 5, 8))
        );
        assert_eq!(extract_live_date("1995-1998 Anthology"), None);
        assert_eq!(extract_live_date("1995-03"), None);
        assert_eq!(extract_live_date("1995"), None);
        assert_eq!(extract_live_date("12345-01-02"), None);
        assert_eq!(extract_live_date("2020-13-01"), None);
        assert_eq!(extract_live_date("2020-02-29"), Some((2020, 2, 29)));
        assert_eq!(extract_live_date("2021-02-29"), None);
        assert_eq!(extract_live_date("2020-02-31"), None);
        assert_eq!(extract_live_date("2020-04-31"), None);
    }

    #[test]
    fn strip_edition_words_strips_bracketed_disc_counts_and_keeps_sequels() {
        assert_eq!(strip_edition_words("The Wall [2 CD]"), "the wall");
        assert_eq!(strip_edition_words("The Wall (2 Discs)"), "the wall");
        assert_eq!(strip_edition_words("The Wall (3 LP)"), "the wall");
        assert_eq!(strip_edition_words("The Wall [2CD]"), "the wall");
        assert_eq!(strip_edition_words("The Wall (Disc 2)"), "the wall");
        assert_eq!(strip_edition_words("The Wall (CD 2)"), "the wall");

        assert_eq!(strip_edition_words("Led Zeppelin II"), "led zeppelin ii");
        assert_eq!(strip_edition_words("Album 2"), "album 2");
        assert_eq!(strip_edition_words("Album Vol. 2"), "album vol. 2");
    }

    #[test]
    fn fold_ascii_fast_path_matches_unicode_for_all_128_bytes() {
        fn slow_fold(value: &str) -> String {
            let mut out = String::with_capacity(value.len());
            for character in value.nfkd() {
                if is_combining_mark(character) {
                    continue;
                }
                if character.is_alphanumeric() {
                    out.extend(character.to_lowercase());
                }
            }
            out
        }

        for byte in 0u8..=127 {
            let ch = byte as char;
            let sample = format!("A{ch}9!_{ch}z");
            assert_eq!(fold(&sample), slow_fold(&sample), "byte 0x{byte:02X}");
        }
    }
}
