//! Track-to-file pairing and title matching for Soulseek folder ranking.
//!
//! Reads a remote filename into [`FileFacts`] (disc, track number, folded
//! title signal), compares candidate filenames against expected track titles
//! via [`title_fit`] (enforcing version and mix/remix qualifier agreement),
//! and pairs files to tracks one-to-one with [`assign`].

use std::collections::HashMap;

use super::super::query::primary_artist;
use super::super::repository::SearchResult;
use super::{SOFT_DRIFT_FLOOR_SECONDS, SOFT_DRIFT_RATIO, folder_of};
use crate::downloads::plan::ExpectedTrack;
use droppedneedle_library::matching::strings::{
    artist_subset, fold, string_dist, undecorated, without_brackets,
};

/// Words that say nothing about which song a file is.
const FILLER_WORDS: [&str; 7] = [
    "track", "tracks", "audio", "unknown", "untitled", "song", "songs",
];

/// Fold a title with `&` normalised to `" and "` so both sides match.
fn fold_title(text: &str) -> String {
    fold(&text.replace('&', " and "))
}

/// Folded whole-word tokens (with `&` normalised to `" and "`).
fn folded_word_tokens(text: &str) -> Vec<String> {
    text.replace('&', " and ")
        .split(|ch: char| !ch.is_alphanumeric())
        .map(fold)
        .filter(|word| !word.is_empty())
        .collect()
}

/// Folded whole-word tokens with apostrophes dropped (`DJ Foo's` -> `dj foos`).
fn qualifier_tokens(text: &str) -> Vec<String> {
    let cleaned: String = text
        .chars()
        .filter(|ch| !matches!(ch, '\'' | '\u{2019}'))
        .collect();
    folded_word_tokens(&cleaned)
}

/// Whether a folded word marks a mix or remix version qualifier.
fn is_mix_token(word: &str) -> bool {
    word == "mixes" || word.ends_with("mix") || word.starts_with("remix")
}

/// Top-level segments enclosed by `open` and `close` (handling nesting).
fn enclosed_segments(text: &str, open: char, close: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if ch == open {
            if depth == 0 {
                start = idx + ch.len_utf8();
            }
            depth += 1;
        } else if ch == close && depth > 0 {
            depth -= 1;
            if depth == 0 {
                out.push(&text[start..idx]);
            }
        }
    }
    out
}

/// Whether `tokens` names a non-default mix/remix qualifier (excluding plain
/// `(Original Mix)`, which is treated symmetrically as the unmarked track).
fn is_distinct_mix_qualifier(tokens: &[String]) -> bool {
    tokens != ["original", "mix"] && tokens.iter().any(|word| is_mix_token(word))
}

/// Whether `haystack` contains `needle` as a contiguous token slice.
fn contains_tokens(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Mix/remix qualifier token sequences found in `(...)`, `[...]`, or trailing
/// `" - ..."` segments of `text` (never firing on base titles like `"Mix Tape"`).
fn mix_qualifiers(text: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    if text.contains('(') {
        for segment in enclosed_segments(text, '(', ')') {
            let tokens = qualifier_tokens(segment);
            if is_distinct_mix_qualifier(&tokens) {
                out.push(tokens);
            }
        }
    }
    if text.contains('[') {
        for segment in enclosed_segments(text, '[', ']') {
            let tokens = qualifier_tokens(segment);
            if is_distinct_mix_qualifier(&tokens) {
                out.push(tokens);
            }
        }
    }
    if text.contains(" - ") {
        let bare = without_brackets(text);
        for segment in bare.split(" - ").skip(1) {
            let tokens = qualifier_tokens(segment);
            if is_distinct_mix_qualifier(&tokens) {
                out.push(tokens);
            }
        }
    }
    out
}

/// Whether `candidate_raw` agrees with `title` on named mix/remix qualifiers.
///
/// When `title` names a mix/remix qualifier (`(Night remix)`, `[Dawn Mix]`,
/// `- Dawn Mix`), every qualifier's folded tokens must appear in order in
/// `candidate_raw`, or the candidate must carry no conflicting mix qualifier
/// while `album_context` names that same qualifier (multi-track mix editions
/// where files omit the repeated suffix; `assign` clears `album_context` on
/// one-track releases). When `title` names no mix/remix qualifier, an added
/// mix qualifier on `candidate_raw` conflicts unless it came from `title`
/// itself (e.g. an unstripped `"Artist - Mix Tape"` prefix) or `album_context`
/// names a mix/remix token.
fn mix_qualifiers_agree(title: &str, album_context: &str, candidate_raw: &str) -> bool {
    let wanted = mix_qualifiers(title);
    if !wanted.is_empty() {
        let candidate_tokens = qualifier_tokens(candidate_raw);
        let mut candidate_has_mix: Option<bool> = None;
        let mut album_tokens: Option<Vec<String>> = None;
        return wanted.iter().all(|qualifier| {
            if contains_tokens(&candidate_tokens, qualifier) {
                return true;
            }
            if album_context.is_empty() {
                return false;
            }
            let has_mix =
                *candidate_has_mix.get_or_insert_with(|| !mix_qualifiers(candidate_raw).is_empty());
            if has_mix {
                return false;
            }
            let album = album_tokens.get_or_insert_with(|| qualifier_tokens(album_context));
            contains_tokens(album, qualifier)
        });
    }
    let candidate = mix_qualifiers(candidate_raw);
    if candidate.is_empty() {
        return true;
    }
    if !album_context.is_empty()
        && qualifier_tokens(album_context)
            .iter()
            .any(|word| is_mix_token(word))
    {
        return true;
    }
    let title_tokens = qualifier_tokens(title);
    candidate
        .iter()
        .all(|qualifier| contains_tokens(&title_tokens, qualifier))
}

/// What a file name says about the track it holds.
pub(super) struct FileFacts<'a> {
    pub(super) hit: &'a SearchResult,
    pub(super) disc: Option<u32>,
    pub(super) number: Option<u32>,
    /// The name without its number, folded; empty when it names nothing.
    pub(super) signal: String,
    /// The same words before folding, for the edit distance.
    pub(super) raw: String,
}

impl<'a> FileFacts<'a> {
    pub(super) fn read(hit: &'a SearchResult, multi_disc: bool, artist_name: &str) -> Self {
        let (_, folder_disc) = folder_of(&hit.filename);
        let name = hit.filename.rsplit(['/', '\\']).next().unwrap_or("");
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let (disc, number, rest) = leading_number(stem, multi_disc, artist_name);
        let raw = rest
            .trim_start_matches([' ', '.', '-', '_', ')', ']'])
            .trim()
            .to_owned();
        let meaningful = raw
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .any(|word| {
                !word.chars().all(|ch| ch.is_ascii_digit())
                    && !FILLER_WORDS.contains(&word.to_lowercase().as_str())
            });
        Self {
            hit,
            disc: disc.or(folder_disc),
            number,
            signal: if meaningful {
                fold_title(&raw)
            } else {
                String::new()
            },
            raw,
        }
    }
}

/// Leading `03`, `1-03` (disc 1, track 3), on a multi-disc release `103`, or a
/// guarded vinyl side prefix (`A1 - Title`, `B2 - Title`). Four digits read as
/// a year, never a number.
pub(super) fn leading_number<'a>(
    stem: &'a str,
    multi_disc: bool,
    artist_name: &str,
) -> (Option<u32>, Option<u32>, &'a str) {
    let trimmed = stem.trim_start();
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        // Guarded vinyl side prefix: `[A-H][1-10]` followed by an explicit
        // separator and a non-empty remainder, skipping when the token matches
        // the artist's first word (e.g. `A1 - Caught in the Middle`).
        let mut chars = trimmed.chars();
        if let Some(side) = chars.next()
            && side.is_ascii_alphabetic()
            && matches!(side.to_ascii_uppercase(), 'A'..='H')
        {
            let after_side = &trimmed[1..];
            let track_digits = after_side.chars().take_while(char::is_ascii_digit).count();
            if (1..=2).contains(&track_digits)
                && let Ok(track) = after_side[..track_digits].parse::<u32>()
                && (1..=10).contains(&track)
            {
                let after_digits = &after_side[track_digits..];
                if after_digits
                    .chars()
                    .next()
                    .is_some_and(|ch| matches!(ch, ' ' | '.' | '-' | '_' | ')'))
                {
                    let remainder = after_digits
                        .trim_start_matches([' ', '.', '-', '_', ')', ']'])
                        .trim();
                    let token = &trimmed[..1 + track_digits];
                    let matches_artist = !artist_name.is_empty()
                        && artist_name
                            .split(|ch: char| !ch.is_alphanumeric())
                            .find(|word| !word.is_empty())
                            .is_some_and(|first| first.eq_ignore_ascii_case(token));
                    if !remainder.is_empty() && !matches_artist {
                        let track_number = side.eq_ignore_ascii_case(&'a').then_some(track);
                        return (None, track_number, after_digits);
                    }
                }
            }
        }
        return (None, None, trimmed);
    }
    if digits > 3 {
        return (None, None, trimmed);
    }
    let (head, rest) = trimmed.split_at(digits);
    let Ok(value) = head.parse::<u32>() else {
        return (None, None, trimmed);
    };
    // `1-03`: a disc, a dash, then the track.
    if let Some(after) = rest.strip_prefix('-') {
        let track_digits = after.chars().take_while(char::is_ascii_digit).count();
        if (1..=3).contains(&track_digits)
            && let Ok(track) = after[..track_digits].parse::<u32>()
        {
            return (Some(value), Some(track), &after[track_digits..]);
        }
    }
    // The number must stand alone (`10cc` is a name).
    if rest.chars().next().is_some_and(char::is_alphanumeric) {
        return (None, None, trimmed);
    }
    if multi_disc && value > 100 && value % 100 > 0 {
        return (Some(value / 100), Some(value % 100), rest);
    }
    (None, Some(value), rest)
}

/// How a file's name compares with a track title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TitleFit {
    Strong,
    Loose,
    Unknown,
    Conflict,
}

fn title_fit_rank(fit: TitleFit) -> u8 {
    match fit {
        TitleFit::Conflict => 0,
        TitleFit::Unknown => 1,
        TitleFit::Loose => 2,
        TitleFit::Strong => 3,
    }
}

fn title_fit_raw(
    candidate_raw: &str,
    candidate_signal: &str,
    title: &str,
    wanted: &str,
    album_context: &str,
) -> TitleFit {
    if candidate_signal == wanted {
        return TitleFit::Strong;
    }
    if !crate::deemix::pick::versions_agree(title, album_context, candidate_raw)
        || !mix_qualifiers_agree(title, album_context, candidate_raw)
    {
        return TitleFit::Conflict;
    }
    if string_dist(candidate_raw, title) <= 0.15 {
        return TitleFit::Strong;
    }
    let undec_cand = undecorated(candidate_raw);
    let undec_title = undecorated(title);
    let folded_undec_cand = fold_title(&undec_cand);
    let folded_undec_title = fold_title(&undec_title);
    if !folded_undec_cand.is_empty()
        && !folded_undec_title.is_empty()
        && (folded_undec_cand == folded_undec_title
            || string_dist(&undec_cand, &undec_title) <= 0.15)
    {
        return TitleFit::Strong;
    }
    if wanted.chars().count() < 4 {
        let wanted_tokens = folded_word_tokens(title);
        if !wanted_tokens.is_empty() {
            let undec_cand_tokens = folded_word_tokens(&undec_cand);
            if wanted_tokens == undec_cand_tokens {
                return TitleFit::Strong;
            }
            let cand_tokens = folded_word_tokens(candidate_raw);
            if cand_tokens
                .windows(wanted_tokens.len())
                .any(|window| window == wanted_tokens.as_slice())
            {
                return TitleFit::Loose;
            }
        }
        return TitleFit::Conflict;
    }
    let contains = (wanted.chars().count() >= 4 && candidate_signal.contains(wanted))
        || (candidate_signal.chars().count() >= 4 && wanted.contains(candidate_signal));
    if contains {
        TitleFit::Loose
    } else {
        TitleFit::Conflict
    }
}

pub(super) fn title_fit(
    file: &FileFacts<'_>,
    title: Option<&str>,
    artist_name: &str,
    album_context: &str,
) -> TitleFit {
    let Some(title) = title else {
        return TitleFit::Unknown;
    };
    let wanted = fold_title(title);
    if wanted.is_empty() || file.signal.is_empty() {
        return TitleFit::Unknown;
    }
    let mut best = title_fit_raw(&file.raw, &file.signal, title, &wanted, album_context);
    if !artist_name.is_empty()
        && let Some((head, tail)) = file.raw.split_once(" - ")
    {
        let head_trimmed = head.trim();
        let tail_trimmed = tail.trim();
        if !tail_trimmed.is_empty()
            && (artist_subset(head_trimmed, artist_name)
                || fold_title(head_trimmed) == fold_title(primary_artist(artist_name)))
        {
            let tail_signal = fold_title(tail_trimmed);
            if !tail_signal.is_empty() {
                let tail_fit =
                    title_fit_raw(tail_trimmed, &tail_signal, title, &wanted, album_context);
                if title_fit_rank(tail_fit) > title_fit_rank(best) {
                    best = tail_fit;
                }
            }
        }
    }
    best
}

/// Whether two lengths agree: `Some(false)` is a hard miss (more than
/// 15 s or 10% apart), `None` when either is unknown.
fn lengths_agree(have: Option<f64>, want: Option<f64>) -> Option<bool> {
    let (have, want) = (have?, want?);
    if have <= 0.0 || want <= 0.0 {
        return None;
    }
    Some((have - want).abs() <= (want * SOFT_DRIFT_RATIO).max(SOFT_DRIFT_FLOOR_SECONDS))
}

/// How strongly one file is one track (`0` is not at all) together with its
/// [`TitleFit`].
fn pair_strength(
    file: &FileFacts<'_>,
    track: &ExpectedTrack,
    absolute: usize,
    multi_disc: bool,
    artist_name: &str,
    album_context: &str,
) -> (u8, TitleFit) {
    let length = lengths_agree(file.hit.duration, track.duration_seconds);
    if length == Some(false) {
        return (0, TitleFit::Conflict);
    }
    let disc_ok = file
        .disc
        .is_none_or(|disc| i64::from(disc) == track.disc_number);
    let number = file.number.map(|number| {
        let number = i64::from(number);
        (number == track.track_number && disc_ok)
            || (multi_disc && file.disc.is_none() && usize::try_from(number) == Ok(absolute))
    });
    let fit = title_fit(file, track.title.as_deref(), artist_name, album_context);
    let strength = match (number, fit) {
        (Some(true), TitleFit::Strong | TitleFit::Loose) => 5,
        (Some(true), TitleFit::Unknown) | (None, TitleFit::Strong) => 4,
        (None, TitleFit::Loose) => 3,
        (Some(false), TitleFit::Strong) => 2,
        (Some(false), TitleFit::Loose) if length == Some(true) => 2,
        (Some(true), TitleFit::Conflict) if length == Some(true) => 1,
        _ => 0,
    };
    (strength, fit)
}

/// Pair files with tracks one to one, strongest pairs first. Answers
/// track index to `(file_index, TitleFit)`.
///
/// One-track releases pass an empty album context so version/mix words shared
/// with the single's own title are never exempted.
pub(super) fn assign(
    files: &[FileFacts<'_>],
    tracklist: &[ExpectedTrack],
    artist_name: &str,
    album_title: &str,
) -> HashMap<usize, (usize, TitleFit)> {
    let multi_disc = tracklist.iter().any(|track| track.disc_number > 1);
    let album_context = if tracklist.len() == 1 {
        ""
    } else {
        album_title
    };
    let mut pairs: Vec<(u8, usize, usize, TitleFit)> = Vec::new();
    for (track_index, track) in tracklist.iter().enumerate() {
        for (file_index, file) in files.iter().enumerate() {
            let (strength, fit) = pair_strength(
                file,
                track,
                track_index + 1,
                multi_disc,
                artist_name,
                album_context,
            );
            if strength > 0 {
                pairs.push((strength, track_index, file_index, fit));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut by_track = HashMap::new();
    let mut used = vec![false; files.len()];
    for (_, track, file, fit) in pairs {
        if by_track.contains_key(&track) || used[file] {
            continue;
        }
        used[file] = true;
        by_track.insert(track, (file, fit));
    }
    by_track
}
