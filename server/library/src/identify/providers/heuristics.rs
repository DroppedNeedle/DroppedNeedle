//! Pure recall heuristics: artist/title cleanup, hit selection, and fingerprint consensus.

use std::collections::{HashMap, HashSet};

use super::{FETCH_LIMIT, MUSICBRAINZ_UNAVAILABLE, PER_GROUP, Scored};
use crate::identify::models::{LocalAlbumFacts, LocalTrackFacts, RecallResult};
use crate::identify::sources::{GroupEditionHints, ReleaseHit};
use crate::matching::strings::{before_featuring, fold, without_brackets};
use crate::matching::{LocalAlbum, Release, ReleaseMatch};

/// Releases nominated by fingerprints fetched per album.
const FINGERPRINT_RELEASES: usize = 2;
/// Share of printed tracks that must point at a release to nominate it
/// (beets' chroma plugin).
const COMMON_RELEASE_SHARE: f64 = 0.6;

/// The recall answer when MusicBrainz could not be reached.
pub(super) fn deferred() -> RecallResult {
    RecallResult {
        provider_deferred: true,
        failure_code: Some(MUSICBRAINZ_UNAVAILABLE.to_owned()),
        ..RecallResult::default()
    }
}

/// Recall's matches by release id, scored under `aliases`.
pub(super) fn keyed(
    releases: &[Release],
    scored: Vec<ReleaseMatch>,
    aliases: HashMap<String, String>,
) -> Scored {
    Scored {
        aliases,
        matches: releases
            .iter()
            .map(|release| release.id.clone())
            .zip(scored)
            .collect(),
    }
}

/// The release group the files fit best: the closest release that
/// nothing vetoes and whose names agree. `matches` are the releases'
/// matches, in order.
pub(super) fn best_group(releases: &[Release], matches: &[ReleaseMatch]) -> Option<String> {
    releases
        .iter()
        .zip(matches)
        .filter(|(_, matched)| matched.conflicts.is_empty() && matched.names_agree)
        .min_by(|a, b| a.1.library_distance().total_cmp(&b.1.library_distance()))
        .map(|(release, _)| release.release_group_id.to_ascii_lowercase())
}

pub(super) fn push_new(releases: &mut Vec<Release>, release: Release) {
    if !releases.iter().any(|known| known.id == release.id) {
        releases.push(release);
    }
}

pub(super) fn is_various(name: &str) -> bool {
    matches!(fold(name).as_str(), "variousartists" | "various" | "va")
}

/// An artist name that stands for no artist: blank, "Unknown Artist",
/// MusicBrainz's "[unknown]", or junk a tagger left ("?", "????", "-",
/// "...", "_"). Any other name of symbols only ("!!!", "†††", "+/-") is
/// an artist: an artist phrase of `\!\!\!` finds the band's releases
/// (verified 2026-10-29 against the BrainzMash mirror,
/// api.brainzmash.cc/ws/2). That probe's title may be unique, so it shows
/// "!!!" works, not how the index treats every symbol.
pub(super) fn is_placeholder(name: &str) -> bool {
    let folded = fold(name);
    if folded.is_empty() {
        return name.chars().all(|character| {
            character.is_whitespace()
                || matches!(
                    character,
                    '?' | '-' | '–' | '—' | '_' | '.' | '…' | '*' | '/' | '\\'
                )
        });
    }
    matches!(folded.as_str(), "unknownartist" | "unknown")
}

/// Whom an album's searches name.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SearchArtist<'a> {
    /// The artist phrase for the album searches; empty for none.
    pub(super) artist: &'a str,
    /// Rank Various Artists releases first. A search filter only, never
    /// proof of anything.
    pub(super) various: bool,
    /// The recording search names the first track's own artist.
    pub(super) per_track: bool,
}

/// The artist to search with: none for a compilation, the album artist,
/// or, when the album row names a placeholder, the artist more than half
/// the tracks name, counted by the credit before any "feat." tail. With
/// several artists and none over half, the album searches as Various
/// Artists. Searching for a placeholder finds nothing, or only other
/// placeholder albums.
pub(super) fn search_artist(facts: &LocalAlbumFacts) -> SearchArtist<'_> {
    let named_various = is_various(&facts.album_artist_name);
    let none = |various: bool, per_track: bool| SearchArtist {
        artist: "",
        various,
        per_track,
    };
    if facts.is_compilation || named_various {
        return none(named_various, false);
    }
    if !is_placeholder(&facts.album_artist_name) {
        return SearchArtist {
            artist: facts.album_artist_name.as_str(),
            various: false,
            per_track: false,
        };
    }
    let mut counts: Vec<(String, usize, &str)> = Vec::new();
    for track in &facts.tracks {
        let name = before_featuring(track.artist_name.trim());
        if is_placeholder(name) {
            continue;
        }
        let key = fold(name);
        match counts.iter_mut().find(|(known, _, _)| *known == key) {
            Some((_, count, _)) => *count += 1,
            None => counts.push((key, 1, name)),
        }
    }
    let mut best: Option<(usize, &str)> = None;
    for (_, count, name) in &counts {
        if best.is_none_or(|(most, _)| *count > most) {
            best = Some((*count, name));
        }
    }
    match best {
        None => none(false, false),
        Some((_, name)) if is_various(name) => none(true, true),
        Some((count, name)) if counts.len() == 1 || count * 2 > facts.tracks.len() => {
            SearchArtist {
                artist: name,
                various: false,
                per_track: false,
            }
        }
        Some(_) => none(true, true),
    }
}

/// Extract the most common raw digit-only barcode (preserving leading zeros)
/// and raw trimmed catalog number (preserving punctuation) across tracks.
pub(super) fn raw_barcode_and_catno(facts: &LocalAlbumFacts) -> (Option<String>, Option<String>) {
    fn common(values: impl Iterator<Item = Option<String>>) -> Option<String> {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for value in values.flatten() {
            match counts.iter_mut().find(|(seen, _)| *seen == value) {
                Some((_, count)) => *count += 1,
                None => counts.push((value, 1)),
            }
        }
        counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(value, _)| value)
    }
    let barcode = common(facts.tracks.iter().map(|track| {
        let digits: String = track
            .barcode
            .as_deref()?
            .chars()
            .filter(char::is_ascii_digit)
            .collect();
        (!digits.is_empty()).then_some(digits)
    }));
    let catalog_number = common(facts.tracks.iter().map(|track| {
        let trimmed = track.catalog_number.as_deref()?.trim();
        let lowered = trimmed.to_ascii_lowercase();
        (!trimmed.is_empty() && lowered != "none" && lowered != "[none]")
            .then(|| trimmed.to_owned())
    }));
    (barcode, catalog_number)
}

/// Build targeted release-group search hints for groups exceeding the
/// paginated listing window (300 editions).
pub(super) fn group_edition_hints(
    local: &LocalAlbum,
    facts: &LocalAlbumFacts,
) -> GroupEditionHints {
    let (barcode, catalog_number) = raw_barcode_and_catno(facts);
    GroupEditionHints {
        barcode,
        catalog_number,
        track_count: (!local.tracks.is_empty()).then_some(local.tracks.len()),
        format: local.hints.media.clone(),
        country: local.hints.country.clone(),
        date: facts.year.map(|year| year.to_string()),
    }
}

/// True for generic track titles that match thousands of unrelated releases.
pub(crate) fn is_generic_track_title(title: &str) -> bool {
    let normalized = title
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        return true;
    }
    if matches!(
        normalized.as_str(),
        "intro"
            | "outro"
            | "interlude"
            | "skit"
            | "untitled"
            | "prelude"
            | "postlude"
            | "overture"
            | "finale"
            | "reprise"
            | "hidden track"
            | "bonus track"
    ) {
        return true;
    }
    if let Some(rest) = normalized.strip_prefix("track ") {
        let rest = rest.trim();
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

/// Pick up to two tracks for Tier 4 recording recall: skip generic titles
/// (and, in per-track mode, placeholder or Various Artists track credits),
/// take the first non-generic track in `(disc_number, track_number)` order,
/// then the longest distinct remaining non-generic track (without brackets).
pub(crate) fn pick_distinctive_tracks(
    tracks: &[LocalTrackFacts],
    per_track: bool,
) -> Vec<(String, &LocalTrackFacts)> {
    let mut cleaned: Vec<(String, &LocalTrackFacts)> = tracks
        .iter()
        .filter(|track| {
            if !per_track {
                return true;
            }
            let own = before_featuring(track.artist_name.trim());
            !is_placeholder(own) && !is_various(own)
        })
        .filter_map(|track| {
            let clean = without_brackets(&track.title);
            (!clean.is_empty()).then_some((clean, track))
        })
        .collect();
    if cleaned.is_empty() {
        return Vec::new();
    }
    fn dedup_take_two(items: Vec<(String, &LocalTrackFacts)>) -> Vec<(String, &LocalTrackFacts)> {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(2);
        for (clean, track) in items {
            if seen.insert(fold(&clean)) {
                out.push((clean, track));
                if out.len() == 2 {
                    break;
                }
            }
        }
        out
    }
    let mut distinctive: Vec<(String, &LocalTrackFacts)> = cleaned
        .iter()
        .filter(|(clean, _)| !is_generic_track_title(clean))
        .cloned()
        .collect();
    if distinctive.is_empty() {
        cleaned.sort_by_key(|(_, track)| (track.disc_number, track.track_number));
        return dedup_take_two(cleaned);
    }
    distinctive.sort_by_key(|(_, track)| (track.disc_number, track.track_number));
    let first = distinctive.remove(0);
    let first_folded = fold(&first.0);
    let mut out = vec![first];
    distinctive.sort_by(|(a_title, a_track), (b_title, b_track)| {
        b_title
            .chars()
            .count()
            .cmp(&a_title.chars().count())
            .then_with(|| {
                (a_track.disc_number, a_track.track_number)
                    .cmp(&(b_track.disc_number, b_track.track_number))
            })
    });
    if let Some(second) = distinctive
        .into_iter()
        .find(|(clean, _)| fold(clean) != first_folded)
    {
        out.push(second);
    }
    out
}

/// The title before a trailing "(...)" or "[...]", when something is left.
pub(super) fn without_trailing_bracket(title: &str) -> &str {
    let trimmed = title.trim_end();
    let open = match trimmed.chars().last() {
        Some(')') => '(',
        Some(']') => '[',
        _ => return trimmed,
    };
    match trimmed.rfind(open) {
        Some(start) if !trimmed[..start].trim().is_empty() => trimmed[..start].trim_end(),
        _ => trimmed,
    }
}

/// The hits worth a tracklist fetch: big enough to hold the files, best
/// search score first, then the closest track count. When `count_known_groups`
/// is `false` (used for exact barcode/catno fallback), `PER_GROUP` caps only
/// the new hits so earlier text-search releases in the same group do not drop
/// an exact identifier hit.
pub(super) fn pick_hits<'a>(
    hits: &'a [ReleaseHit],
    local_tracks: usize,
    known: &[Release],
    count_known_groups: bool,
) -> Vec<&'a ReleaseHit> {
    let mut ranked: Vec<&ReleaseHit> = hits
        .iter()
        .filter(|hit| {
            hit.track_count
                .is_none_or(|count| count as usize + 2 >= local_tracks)
        })
        .filter(|hit| !known.iter().any(|release| release.answers_to(&hit.id)))
        .collect();
    ranked.sort_by(|a, b| {
        b.score.cmp(&a.score).then_with(|| {
            let gap = |hit: &ReleaseHit| {
                hit.track_count
                    .map_or(usize::MAX, |count| (count as usize).abs_diff(local_tracks))
            };
            gap(a).cmp(&gap(b))
        })
    });
    let mut per_group: HashMap<&str, usize> = HashMap::new();
    if count_known_groups {
        for release in known {
            *per_group
                .entry(release.release_group_id.as_str())
                .or_default() += 1;
        }
    }
    let mut picked = Vec::new();
    for hit in ranked {
        if picked.len() >= FETCH_LIMIT {
            break;
        }
        let taken = per_group.entry(hit.release_group_id.as_str()).or_default();
        if *taken >= PER_GROUP {
            continue;
        }
        *taken += 1;
        picked.push(hit);
    }
    picked
}

/// Releases most printed tracks point at, most common first.
pub(super) fn common_releases(heard: &HashMap<String, Vec<String>>, printed: usize) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for releases in heard.values() {
        for release in releases {
            *counts.entry(release.as_str()).or_default() += 1;
        }
    }
    let mut common: Vec<(&str, usize)> = counts
        .into_iter()
        .filter(|(_, count)| *count as f64 > COMMON_RELEASE_SHARE * printed as f64)
        .collect();
    common.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    common
        .into_iter()
        .take(FINGERPRINT_RELEASES)
        .map(|(id, _)| id.to_owned())
        .collect()
}
