//! Which Deezer album fills a task, and at which bitrate. Pure: no I/O.
//!
//! A Deezer tracklist is paired one to one with the release the task
//! fetches, in this order:
//!
//! 1. by ISRC: the Deezer track's ISRC is one of the target track's, the
//!    lengths agree (or one is unknown), and the position or the title
//!    agrees (every same-position pair is made before any by title);
//! 2. by position: same disc and position, lengths within 10 s, the title
//!    fits;
//! 3. with a length missing: same disc and position, the title fits.
//!
//! The pairs then give a verdict for a pinned edition, an edition the task
//! only prefers, or one song taken from its album ([`fit`]), and a
//! [`Score`] that orders the albums that fit. The barcode lookup that finds
//! a candidate is the caller's; a barcode hit still has to fit.
//!
//! The bitrate is chosen per add from the account's flags and the quality
//! settings ([`choose_bitrate`]), and stepped down when Deezer has no file
//! at the one asked for ([`step_down`]).

use std::cmp::Ordering;
use std::collections::HashSet;

use super::client::Bitrate;
use super::models::{Track, Tracklist};
use crate::downloads::plan::{ExpectedTrack, TrackPosition};
use crate::landing::quality::{RecipeFit, recipe_fit};
use crate::target::SearchTarget;
use crate::usenet::policy::{QualityTier, UsenetPolicy};
use droppedneedle_library::matching::strings::{
    artist_subset, fold, isrc_key, string_dist, strip_edition_words,
};

/// The title distance under which a name agrees, the bound slskd's folder
/// ranking uses for a strong title fit (`slskd/folders.rs`, `title_fit`).
pub(crate) const TITLE_BOUND: f64 = 0.15;

/// Words in an artist credit that mark a tribute, cover, or karaoke act
/// when absent from the target's artist credit.
const TRIBUTE_MARKERS: [&str; 4] = ["tribute", "karaoke", "cover", "covers"];

/// Words that never identify an artist on their own.
const NAME_STOP_WORDS: [&str; 7] = ["the", "a", "an", "and", "of", "feat", "ft"];

/// Lengths of a position pair agree within this.
const POSITION_LENGTH_SECONDS: f64 = 10.0;

/// Lengths of an ISRC pair agree within this: the ISRC already says it is
/// the recording, so the length only catches a wrong cut.
const ISRC_LENGTH_SECONDS: f64 = 10.0;

/// The same for an ISRC pair at its own place, where the position backs
/// the ISRC up. MusicBrainz and Deezer can time one recording over 10 s
/// apart (silence or a hidden track kept or cut); the landing's matcher
/// still places a track at this gap.
const ISRC_IN_PLACE_LENGTH_SECONDS: f64 = 30.0;

/// Lengths this close count toward `close_pairs` in the score.
const EXACT_LENGTH_SECONDS: f64 = 1.0;

/// Lengths this close count toward `tight_pairs` in the score.
const TIGHT_LENGTH_SECONDS: f64 = 3.0;

/// Version words that make a track another recording than the one asked
/// for: a title fits only when both titles name each as often, or the
/// target's album title names it. The first three match only as the word
/// itself (or its plural), the rest as a word's start.
const WHOLE_VERSION_WORDS: [&str; 3] = ["live", "edit", "demo"];
const STEM_VERSION_WORDS: [&str; 4] = ["remix", "acoustic", "instrumental", "karaoke"];

/// How the task judges an edition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A person, the library or a copy chose this edition: only it will do.
    Pin,
    /// No person chose the edition: another edition of the album may serve.
    Preferred,
    /// One song, taken from an album that serves under the preferred rule.
    Song,
}

impl Mode {
    /// The mode a target asks for.
    #[must_use]
    pub fn of(target: &SearchTarget) -> Mode {
        if target.track.is_some() {
            Mode::Song
        } else if target.edition_mode == crate::edition::EditionMode::AnyOfGroup {
            Mode::Preferred
        } else {
            Mode::Pin
        }
    }
}

/// Why a tracklist does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Misfit {
    /// The target has no tracklist to judge against.
    NoTargetTracks,
    /// A target track found no Deezer track.
    TargetTrackUnpaired,
    /// Deezer has tracks the target does not, and they may not be taken.
    ExtraTracks,
    /// A track the task needs is not served where Deemix runs.
    Unreadable,
    /// The disc counts differ and the pairing leaned on positions.
    DiscCount,
    /// Most of the target's ISRCs disagree with Deezer's.
    IsrcMismatch,
    /// No pair had a length or an ISRC to go on.
    NothingToGoOn,
    /// A song task's wanted track found no Deezer track.
    WantedUnpaired,
}

/// How well a fitting tracklist fits. Higher [`Score::ordering`] is better.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    /// Pairs made.
    pub pairs: usize,
    /// Pairs made by ISRC.
    pub isrc_pairs: usize,
    /// Pairs whose lengths agree within 1 s.
    pub close_pairs: usize,
    /// Pairs whose lengths agree within 3 s.
    pub tight_pairs: usize,
    /// Target tracks whose ISRCs the Deezer track at their position
    /// disagrees with.
    pub isrc_mismatches: usize,
    /// Deezer marks the album explicit.
    pub explicit: bool,
    /// How far Deezer's album title is from the target's.
    pub title_distance: f64,
}

impl Score {
    /// Order of preference: ISRC pairs, pairs within 1 s, pairs within 3 s,
    /// fewest ISRC mismatches, explicit over clean, then the closer album title.
    #[must_use]
    pub fn ordering(&self, other: &Score) -> Ordering {
        self.isrc_pairs
            .cmp(&other.isrc_pairs)
            .then(self.close_pairs.cmp(&other.close_pairs))
            .then(self.tight_pairs.cmp(&other.tight_pairs))
            .then(other.isrc_mismatches.cmp(&self.isrc_mismatches))
            .then(self.explicit.cmp(&other.explicit))
            .then(other.title_distance.total_cmp(&self.title_distance))
    }
}

/// How a pair was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairKind {
    Isrc,
    Length,
    Position,
}

/// One target track and the Deezer track it pairs with, by index.
#[derive(Debug, Clone, Copy)]
struct Pair {
    target: usize,
    deezer: usize,
    kind: PairKind,
}

/// Whether `album` fits `target` under the target's mode, and how well.
pub fn fit(target: &SearchTarget, album: &Tracklist) -> Result<Score, Misfit> {
    let mode = Mode::of(target);
    let expected = &target.tracklist;
    if expected.is_empty() {
        return Err(Misfit::NoTargetTracks);
    }
    let (pairs, allow_flattened) = pairs_of(target, album);
    if pairs.len() < expected.len() {
        if mode == Mode::Song {
            return fit_song_reissue(target, album, Misfit::TargetTrackUnpaired);
        }
        return Err(Misfit::TargetTrackUnpaired);
    }
    let deezer_of = |target_index: usize| {
        pairs
            .iter()
            .find(|pair| pair.target == target_index)
            .map(|pair| &album.tracks[pair.deezer])
    };
    if mode == Mode::Song {
        let wanted_paired = !target.wanted.is_empty()
            && target
                .wanted
                .iter()
                .all(|wanted| expected.iter().any(|track| at(track, *wanted)));
        if !wanted_paired {
            return Err(Misfit::WantedUnpaired);
        }
    }
    let needed_unreadable = expected.iter().enumerate().any(|(index, track)| {
        let needed =
            target.wanted.is_empty() || target.wanted.iter().any(|wanted| at(track, *wanted));
        needed && deezer_of(index).is_some_and(|deezer| !deezer.readable)
    });
    if needed_unreadable {
        return Err(Misfit::Unreadable);
    }
    let mismatches = isrc_mismatches(expected, &album.tracks, allow_flattened);
    let has_extras = pairs.len() < album.tracks.len();
    match mode {
        Mode::Pin => {
            if has_extras {
                return Err(Misfit::ExtraTracks);
            }
            let by_isrc_alone = pairs.iter().all(|pair| pair.kind == PairKind::Isrc);
            if !by_isrc_alone
                && disc_count(expected.iter().map(|track| track.disc_number))
                    != disc_count(
                        album
                            .tracks
                            .iter()
                            .map(|track| i64::from(track.disk_number)),
                    )
            {
                return Err(Misfit::DiscCount);
            }
            let with_isrcs = expected
                .iter()
                .filter(|track| !isrc_keys(track).is_empty())
                .count();
            if with_isrcs * 2 >= expected.len() && mismatches * 2 > with_isrcs {
                return Err(Misfit::IsrcMismatch);
            }
            if pairs.iter().all(|pair| pair.kind == PairKind::Position) {
                return Err(Misfit::NothingToGoOn);
            }
        }
        Mode::Preferred | Mode::Song => {
            if has_extras && !extras_allowed(target, album, &pairs, allow_flattened) {
                if mode == Mode::Song {
                    return fit_song_reissue(target, album, Misfit::ExtraTracks);
                }
                return Err(Misfit::ExtraTracks);
            }
        }
    }
    let close_pairs = pairs
        .iter()
        .filter(|pair| {
            length_gap(&expected[pair.target], &album.tracks[pair.deezer])
                .is_some_and(|gap| gap <= EXACT_LENGTH_SECONDS)
        })
        .count();
    let tight_pairs = pairs
        .iter()
        .filter(|pair| {
            length_gap(&expected[pair.target], &album.tracks[pair.deezer])
                .is_some_and(|gap| gap <= TIGHT_LENGTH_SECONDS)
        })
        .count();
    Ok(Score {
        pairs: pairs.len(),
        isrc_pairs: pairs
            .iter()
            .filter(|pair| pair.kind == PairKind::Isrc)
            .count(),
        close_pairs,
        tight_pairs,
        isrc_mismatches: mismatches,
        explicit: album.explicit_lyrics == Some(true),
        title_distance: string_dist(&album.title, &target.album_title),
    })
}

/// The Deezer track the pairing gives the target track at `position`, when
/// it pairs.
pub fn paired_track<'a>(
    target: &SearchTarget,
    album: &'a Tracklist,
    position: TrackPosition,
) -> Option<&'a Track> {
    let index = target
        .tracklist
        .iter()
        .position(|track| at(track, position))?;
    let (pairs, allow_flattened) = pairs_of(target, album);
    let full_edition = pairs.len() == target.tracklist.len()
        && (pairs.len() == album.tracks.len()
            || Mode::of(target) == Mode::Pin
            || extras_allowed(target, album, &pairs, allow_flattened));
    if full_edition {
        return pairs
            .into_iter()
            .find(|pair| pair.target == index)
            .map(|pair| &album.tracks[pair.deezer]);
    }
    if Mode::of(target) == Mode::Song
        && let Some(reissue_pairs) = pair_song_reissue(target, album)
        && let Some(matched) = reissue_pairs.into_iter().find(|pair| pair.target == index)
    {
        return Some(&album.tracks[matched.deezer]);
    }
    pairs
        .into_iter()
        .find(|pair| pair.target == index)
        .map(|pair| &album.tracks[pair.deezer])
}

/// The best fitting album among `albums`, with its score. On a tie the
/// earlier album wins, so the caller's order (a barcode hit first) holds.
pub fn best_fit<'a>(
    target: &SearchTarget,
    albums: &'a [Tracklist],
) -> Option<(&'a Tracklist, Score)> {
    let mut best: Option<(&Tracklist, Score)> = None;
    for album in albums {
        let Ok(score) = fit(target, album) else {
            continue;
        };
        let better = best
            .as_ref()
            .is_none_or(|(_, held)| score.ordering(held) == Ordering::Greater);
        if better {
            best = Some((album, score));
        }
    }
    best
}

/// How many of `target`'s tracks `album` holds: those [`fit`] pairs.
pub fn tracks_held(target: &SearchTarget, album: &Tracklist) -> usize {
    pairs_of(target, album).0.len()
}

/// The pairs `target`'s tracks make on `album`, and whether an album listing
/// every disc as one was let pair by running number.
fn pairs_of(target: &SearchTarget, album: &Tracklist) -> (Vec<Pair>, bool) {
    let allow_flattened =
        Mode::of(target) != Mode::Pin && is_flattened_multidisc(&target.tracklist, &album.tracks);
    let pairs = pair(
        &target.album_title,
        &target.tracklist,
        &album.tracks,
        allow_flattened,
    );
    (pairs, allow_flattened)
}

/// Pairs one to one: ISRC pairs at the same position for every target
/// first, then ISRC pairs whose title fits, then position pairs with
/// lengths, then position pairs where a length is missing. An ISRC pair at
/// the same position skips the title check: the ISRC names the recording.
fn pair(
    album_title: &str,
    expected: &[ExpectedTrack],
    tracks: &[Track],
    allow_flattened: bool,
) -> Vec<Pair> {
    let target_keys: Vec<Vec<String>> = expected.iter().map(isrc_keys).collect();
    let deezer_keys: Vec<Option<String>> = tracks
        .iter()
        .map(|track| track.isrc.as_deref().and_then(isrc_key))
        .collect();
    let ordinals = allow_flattened
        .then(|| canonical_ordinals(expected))
        .flatten();
    let mut pairs: Vec<Pair> = Vec::new();
    let mut taken = vec![false; tracks.len()];
    for at_position in [true, false] {
        for (target, track) in expected.iter().enumerate() {
            if pairs.iter().any(|pair| pair.target == target) {
                continue;
            }
            let bound = if at_position {
                ISRC_IN_PLACE_LENGTH_SECONDS
            } else {
                ISRC_LENGTH_SECONDS
            };
            let chosen = tracks.iter().enumerate().find(|(index, deezer)| {
                let same_recording = deezer_keys[*index]
                    .as_ref()
                    .is_some_and(|key| target_keys[target].contains(key));
                let placed = if at_position {
                    same_position(track, deezer)
                } else {
                    title_fits(track.title.as_deref(), album_title, deezer)
                };
                !taken[*index]
                    && same_recording
                    && length_gap(track, deezer).is_none_or(|gap| gap <= bound)
                    && placed
            });
            if let Some((deezer, _)) = chosen {
                taken[deezer] = true;
                pairs.push(Pair {
                    target,
                    deezer,
                    kind: PairKind::Isrc,
                });
            }
        }
    }
    for kind in [PairKind::Length, PairKind::Position] {
        for (target, track) in expected.iter().enumerate() {
            if pairs.iter().any(|pair| pair.target == target) {
                continue;
            }
            let chosen = tracks.iter().enumerate().find(|(index, deezer)| {
                let lengths = match (kind, length_gap(track, deezer)) {
                    (PairKind::Length, Some(gap)) => gap <= POSITION_LENGTH_SECONDS,
                    (PairKind::Position, None) => true,
                    _ => false,
                };
                !taken[*index]
                    && lengths
                    && matches_position(expected, target, deezer, ordinals.as_deref())
                    && title_fits(track.title.as_deref(), album_title, deezer)
            });
            if let Some((deezer, _)) = chosen {
                taken[deezer] = true;
                pairs.push(Pair {
                    target,
                    deezer,
                    kind,
                });
            }
        }
    }
    pairs
}

/// Fallback for `Mode::Song` when Deezer carries a reissued or reordered
/// edition of the same album: the album title and artist agree, every
/// wanted track pairs and is readable, and non-ISRC pairs are backed by at
/// least one other overlapping track on the album.
fn fit_song_reissue(
    target: &SearchTarget,
    album: &Tracklist,
    fallback_err: Misfit,
) -> Result<Score, Misfit> {
    let Some(wanted) = wanted_indices(target) else {
        return Err(Misfit::WantedUnpaired);
    };
    if !album_title_agrees(&album.title, &target.album_title)
        || !artists_agree(&album.artist.name, &target.artist)
    {
        return Err(fallback_err);
    }
    let Some(pairs) = pair_song_reissue(target, album) else {
        return Err(Misfit::WantedUnpaired);
    };
    if pairs.len() < wanted.len() {
        return Err(Misfit::TargetTrackUnpaired);
    }
    if pairs.iter().any(|pair| !album.tracks[pair.deezer].readable) {
        return Err(Misfit::Unreadable);
    }
    let all_by_isrc = pairs.iter().all(|pair| pair.kind == PairKind::Isrc);
    if !all_by_isrc
        && target.tracklist.len() > wanted.len()
        && !has_album_overlap(target, album, &pairs)
    {
        return Err(Misfit::TargetTrackUnpaired);
    }
    let close_pairs = pairs
        .iter()
        .filter(|pair| {
            length_gap(&target.tracklist[pair.target], &album.tracks[pair.deezer])
                .is_some_and(|gap| gap <= EXACT_LENGTH_SECONDS)
        })
        .count();
    let tight_pairs = pairs
        .iter()
        .filter(|pair| {
            length_gap(&target.tracklist[pair.target], &album.tracks[pair.deezer])
                .is_some_and(|gap| gap <= TIGHT_LENGTH_SECONDS)
        })
        .count();
    let isrc_pairs = pairs
        .iter()
        .filter(|pair| pair.kind == PairKind::Isrc)
        .count();
    Ok(Score {
        pairs: pairs.len(),
        isrc_pairs,
        close_pairs,
        tight_pairs,
        isrc_mismatches: 0,
        explicit: album.explicit_lyrics == Some(true),
        title_distance: string_dist(&album.title, &target.album_title),
    })
}

/// Indices into `target.tracklist` for `target.wanted`, or `None` when
/// `wanted` is empty or names a position the tracklist lacks.
fn wanted_indices(target: &SearchTarget) -> Option<Vec<usize>> {
    if target.wanted.is_empty() {
        return None;
    }
    let mut indices = Vec::with_capacity(target.wanted.len());
    for wanted in &target.wanted {
        let index = target
            .tracklist
            .iter()
            .position(|track| at(track, *wanted))?;
        if !indices.contains(&index) {
            indices.push(index);
        }
    }
    Some(indices)
}

/// Pair `target`'s wanted track(s) anywhere on `album.tracks` for a
/// reissued or reordered edition under `Mode::Song`: first by ISRC (same
/// position before title), else by title and length within 10 s (same
/// position before other positions, requiring known lengths on both sides).
fn pair_song_reissue(target: &SearchTarget, album: &Tracklist) -> Option<Vec<Pair>> {
    let wanted = wanted_indices(target)?;
    let expected = &target.tracklist;
    let tracks = &album.tracks;
    let deezer_keys: Vec<Option<String>> = tracks
        .iter()
        .map(|track| track.isrc.as_deref().and_then(isrc_key))
        .collect();
    let mut pairs: Vec<Pair> = Vec::with_capacity(wanted.len());
    let mut taken = vec![false; tracks.len()];

    for at_position in [true, false] {
        for &target_index in &wanted {
            if pairs.iter().any(|pair| pair.target == target_index) {
                continue;
            }
            let track = &expected[target_index];
            let keys = isrc_keys(track);
            if keys.is_empty() {
                continue;
            }
            let chosen = tracks.iter().enumerate().find(|(index, deezer)| {
                let same_recording = deezer_keys[*index]
                    .as_ref()
                    .is_some_and(|key| keys.contains(key));
                let placed = if at_position {
                    same_position(track, deezer)
                } else {
                    title_fits(track.title.as_deref(), &target.album_title, deezer)
                };
                !taken[*index]
                    && same_recording
                    && length_gap(track, deezer).is_none_or(|gap| gap <= ISRC_LENGTH_SECONDS)
                    && placed
            });
            if let Some((deezer, _)) = chosen {
                taken[deezer] = true;
                pairs.push(Pair {
                    target: target_index,
                    deezer,
                    kind: PairKind::Isrc,
                });
            }
        }
    }

    for at_position in [true, false] {
        for &target_index in &wanted {
            if pairs.iter().any(|pair| pair.target == target_index) {
                continue;
            }
            let track = &expected[target_index];
            let chosen = tracks.iter().enumerate().find(|(index, deezer)| {
                !taken[*index]
                    && (!at_position || same_position(track, deezer))
                    && title_fits(track.title.as_deref(), &target.album_title, deezer)
                    && length_gap(track, deezer).is_some_and(|gap| gap <= POSITION_LENGTH_SECONDS)
            });
            if let Some((deezer, _)) = chosen {
                taken[deezer] = true;
                pairs.push(Pair {
                    target: target_index,
                    deezer,
                    kind: PairKind::Length,
                });
            }
        }
    }

    Some(pairs)
}

/// Whether at least one other distinct target track also appears on
/// `album.tracks` (on a distinct Deezer track), by ISRC or by title and
/// length within 10 s.
fn has_album_overlap(target: &SearchTarget, album: &Tracklist, wanted_pairs: &[Pair]) -> bool {
    let deezer_keys: Vec<Option<String>> = album
        .tracks
        .iter()
        .map(|track| track.isrc.as_deref().and_then(isrc_key))
        .collect();
    target
        .tracklist
        .iter()
        .enumerate()
        .filter(|(target_index, _)| !wanted_pairs.iter().any(|pair| pair.target == *target_index))
        .any(|(_, track)| {
            let keys = isrc_keys(track);
            album
                .tracks
                .iter()
                .enumerate()
                .filter(|(deezer_index, _)| {
                    !wanted_pairs.iter().any(|pair| pair.deezer == *deezer_index)
                })
                .any(|(deezer_index, deezer)| {
                    let by_isrc = !keys.is_empty()
                        && deezer_keys[deezer_index]
                            .as_ref()
                            .is_some_and(|key| keys.contains(key))
                        && length_gap(track, deezer).is_none_or(|gap| gap <= ISRC_LENGTH_SECONDS)
                        && (same_position(track, deezer)
                            || title_fits(track.title.as_deref(), &target.album_title, deezer));
                    let by_title_and_length =
                        title_fits(track.title.as_deref(), &target.album_title, deezer)
                            && length_gap(track, deezer)
                                .is_some_and(|gap| gap <= POSITION_LENGTH_SECONDS);
                    by_isrc || by_title_and_length
                })
        })
}

/// Under a preference, Deezer's extra tracks are a bonus-track edition of
/// the same album only when its title holds the target's, the artist
/// agrees, every target track sits at its own place, and every extra comes
/// after them. A compilation fails the title or the artist.
fn extras_allowed(
    target: &SearchTarget,
    album: &Tracklist,
    pairs: &[Pair],
    allow_flattened: bool,
) -> bool {
    let wanted_title = fold(&target.album_title);
    if wanted_title.is_empty() || !fold(&album.title).contains(&wanted_title) {
        return false;
    }
    if !artists_agree(&album.artist.name, &target.artist) {
        return false;
    }
    let ordinals = allow_flattened
        .then(|| canonical_ordinals(&target.tracklist))
        .flatten();
    let in_place = pairs.iter().all(|pair| {
        matches_position(
            &target.tracklist,
            pair.target,
            &album.tracks[pair.deezer],
            ordinals.as_deref(),
        )
    });
    if !in_place {
        return false;
    }
    let place = |track: &Track| (track.disk_number, track.track_position);
    let Some(last_paired) = pairs
        .iter()
        .map(|pair| place(&album.tracks[pair.deezer]))
        .max()
    else {
        return false;
    };
    album
        .tracks
        .iter()
        .enumerate()
        .filter(|(index, _)| !pairs.iter().any(|pair| pair.deezer == *index))
        .all(|(_, track)| place(track) > last_paired)
}

/// Target tracks with ISRCs where the Deezer track at their position
/// carries an ISRC that is not one of them.
fn isrc_mismatches(expected: &[ExpectedTrack], tracks: &[Track], allow_flattened: bool) -> usize {
    let ordinals = allow_flattened
        .then(|| canonical_ordinals(expected))
        .flatten();
    expected
        .iter()
        .enumerate()
        .filter(|(index, track)| {
            let keys = isrc_keys(track);
            !keys.is_empty()
                && tracks
                    .iter()
                    .find(|deezer| matches_position(expected, *index, deezer, ordinals.as_deref()))
                    .and_then(|deezer| deezer.isrc.as_deref())
                    .and_then(isrc_key)
                    .is_some_and(|key| !keys.contains(&key))
        })
        .count()
}

/// A target track's ISRCs as matching compares them.
fn isrc_keys(track: &ExpectedTrack) -> Vec<String> {
    track
        .isrcs
        .iter()
        .filter_map(|isrc| isrc_key(isrc))
        .collect()
}

/// Whether a Deezer track's title agrees with the target's. Deezer splits
/// a version out into `title_version` or leaves it in `title_short`, while
/// MusicBrainz keeps it in the title. So the folded `title_short` or the
/// full title must be within the title bound, and the full title must name
/// each version word (live, remix and the like) as often as the target's
/// title does, unless the target's album title names that word.
fn title_fits(target: Option<&str>, album_title: &str, track: &Track) -> bool {
    let Some(target) = target else {
        return false;
    };
    let wanted = fold(target);
    if wanted.is_empty() {
        return false;
    }
    let full = if track.title_version.trim().is_empty() {
        track.title_short.clone()
    } else {
        format!("{} {}", track.title_short, track.title_version)
    };
    let close = |name: &str| {
        let folded = fold(name);
        !folded.is_empty() && (folded == wanted || string_dist(name, target) <= TITLE_BOUND)
    };
    (close(&track.title_short) || close(&full)) && versions_agree(target, album_title, &full)
}

/// Whether `deezer` names each version word as often as `target`, leaving
/// out the words `album_title` names ("Live at Leeds").
pub(crate) fn versions_agree(target: &str, album_title: &str, deezer: &str) -> bool {
    let album = version_words(album_title);
    let wanted = version_words(target);
    let seen = version_words(deezer);
    let count = |words: &[&str], term: &str| words.iter().filter(|word| **word == term).count();
    WHOLE_VERSION_WORDS
        .iter()
        .chain(STEM_VERSION_WORDS.iter())
        .all(|term| album.contains(term) || count(&wanted, term) == count(&seen, term))
}

/// The version words in `text`, one entry each time it names one.
fn version_words(text: &str) -> Vec<&'static str> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .filter_map(|word| version_word(&word.to_lowercase()))
        .collect()
}

/// The version word `word` is, if any.
fn version_word(word: &str) -> Option<&'static str> {
    WHOLE_VERSION_WORDS
        .iter()
        .find(|term| word == **term || word.strip_suffix('s') == Some(**term))
        .or_else(|| {
            STEM_VERSION_WORDS
                .iter()
                .find(|term| word.starts_with(**term))
        })
        .copied()
}

/// Whether Deezer's artist credit agrees with the target's: close by name,
/// or a shorter/related form of the credit with no tribute, cover, or
/// karaoke marker absent from the target's credit.
pub(crate) fn artists_agree(album_artist: &str, target_artist: &str) -> bool {
    if has_unwanted_tribute_marker(album_artist, target_artist) {
        return false;
    }
    names_agree(album_artist, target_artist)
        || artist_subset(album_artist, target_artist)
        || words_within(album_artist, target_artist)
}

fn has_unwanted_tribute_marker(album_artist: &str, target_artist: &str) -> bool {
    let album_words = folded_words(album_artist);
    let target_words = folded_words(target_artist);
    TRIBUTE_MARKERS.iter().any(|marker| {
        album_words.iter().any(|word| word == marker)
            && !target_words.iter().any(|word| word == marker)
    })
}

use crate::folded_words;

fn words_within(left: &str, right: &str) -> bool {
    let distinctive = |name: &str| -> HashSet<String> {
        folded_words(name)
            .into_iter()
            .filter(|word| !NAME_STOP_WORDS.contains(&word.as_str()))
            .collect()
    };
    let (left, right) = (distinctive(left), distinctive(right));
    !left.is_empty() && !right.is_empty() && (left.is_subset(&right) || right.is_subset(&left))
}

fn album_title_agrees(album_title: &str, target_title: &str) -> bool {
    let wanted = fold(target_title);
    if wanted.is_empty() {
        return false;
    }
    fold(album_title).contains(&wanted)
        || string_dist(
            &strip_edition_words(album_title),
            &strip_edition_words(target_title),
        ) <= TITLE_BOUND
}

fn names_agree(left: &str, right: &str) -> bool {
    let folded = fold(left);
    !folded.is_empty() && (folded == fold(right) || string_dist(left, right) <= TITLE_BOUND)
}

/// Canonical 1-based ordinal of each track in `expected` ordered by
/// `(disc_number, track_number)`, or `None` if `expected` has duplicate
/// `(disc_number, track_number)` positions.
fn canonical_ordinals(expected: &[ExpectedTrack]) -> Option<Vec<usize>> {
    let mut order: Vec<usize> = (0..expected.len()).collect();
    order.sort_by_key(|&i| (expected[i].disc_number, expected[i].track_number));
    if order.windows(2).any(|w| {
        (expected[w[0]].disc_number, expected[w[0]].track_number)
            == (expected[w[1]].disc_number, expected[w[1]].track_number)
    }) {
        return None;
    }
    let mut ordinals = vec![0; expected.len()];
    for (rank, index) in order.into_iter().enumerate() {
        ordinals[index] = rank + 1;
    }
    Some(ordinals)
}

/// Whether `expected` spans multiple discs while Deezer lists every track on
/// a single disc with at least as many tracks.
fn is_flattened_multidisc(expected: &[ExpectedTrack], tracks: &[Track]) -> bool {
    disc_count(expected.iter().map(|t| t.disc_number)) > 1
        && disc_count(tracks.iter().map(|t| i64::from(t.disk_number))) == 1
        && tracks.len() >= expected.len()
}

/// Whether `deezer` sits at `expected[target_index]`'s position, either
/// directly or at its flattened disc-1 ordinal when `ordinals` is given.
fn matches_position(
    expected: &[ExpectedTrack],
    target_index: usize,
    deezer: &Track,
    ordinals: Option<&[usize]>,
) -> bool {
    if same_position(&expected[target_index], deezer) {
        return true;
    }
    ordinals.is_some_and(|ordinals| {
        deezer.disk_number == 1
            && usize::try_from(deezer.track_position) == Ok(ordinals[target_index])
    })
}

fn same_position(track: &ExpectedTrack, deezer: &Track) -> bool {
    track.disc_number == i64::from(deezer.disk_number)
        && track.track_number == i64::from(deezer.track_position)
}

fn at(track: &ExpectedTrack, position: TrackPosition) -> bool {
    track.disc_number == i64::from(position.disc) && track.track_number == i64::from(position.track)
}

/// Seconds between the two lengths, when both are known.
fn length_gap(track: &ExpectedTrack, deezer: &Track) -> Option<f64> {
    let wanted = track.duration_seconds.filter(|seconds| *seconds > 0.0)?;
    let seen = deezer.duration.filter(|seconds| *seconds > 0)?;
    Some((wanted - f64::from(seen)).abs())
}

fn disc_count(discs: impl Iterator<Item = i64>) -> usize {
    let mut seen: Vec<i64> = discs.collect();
    seen.sort_unstable();
    seen.dedup();
    seen.len()
}

/// What Deemix says the signed-in account may download. `None` means not
/// known yet, never "cannot".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountFlags {
    pub can_stream_lossless: Option<bool>,
    pub can_stream_hq: Option<bool>,
}

impl AccountFlags {
    fn streams(self, bitrate: Bitrate) -> bool {
        match bitrate {
            Bitrate::Flac => self.can_stream_lossless != Some(false),
            Bitrate::Mp3At320 => self.can_stream_hq != Some(false),
            Bitrate::Mp3At128 => true,
        }
    }
}

/// Best first.
const BITRATES: [Bitrate; 3] = [Bitrate::Flac, Bitrate::Mp3At320, Bitrate::Mp3At128];

fn tier(bitrate: Bitrate) -> QualityTier {
    match bitrate {
        Bitrate::Flac => QualityTier::Lossless,
        Bitrate::Mp3At320 => QualityTier::Mp3_320,
        Bitrate::Mp3At128 => QualityTier::Low,
    }
}

/// The recipe step a bitrate's files take: Deezer's FLAC is 16-bit 44.1 kHz.
pub(crate) fn recipe_step(policy: &UsenetPolicy, bitrate: Bitrate) -> Option<usize> {
    let fit = match bitrate {
        Bitrate::Flac => recipe_fit(&policy.quality_recipe, "flac", None, Some(16), Some(44_100)),
        Bitrate::Mp3At320 => recipe_fit(&policy.quality_recipe, "mp3", Some(320), None, None),
        Bitrate::Mp3At128 => recipe_fit(&policy.quality_recipe, "mp3", Some(128), None, None),
    };
    match fit {
        RecipeFit::Step(step) => Some(step),
        RecipeFit::Unshown | RecipeFit::Outside => None,
    }
}

/// What an add is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AddFor {
    /// A person picked the album behind the confirm: the band and the
    /// recipe do not apply.
    pub waived: bool,
    /// The add upgrades a copy held below the cutoff: only a tier at or
    /// above `quality_cutoff` beats it.
    pub upgrade: bool,
    /// Worst tier held in the library for this album; an upgrade bitrate
    /// must strictly beat it (`tier(bitrate) > held`), even when waived.
    pub held_tier: Option<QualityTier>,
}

/// The bitrate to add among `candidates`. An upgrade keeps only tiers at
/// or above the cutoff and strictly above `held_tier`. Then a waived pick
/// takes the best the account can stream; any other add takes, of those
/// the account streams and the band and recipe allow, the earliest recipe
/// step, the higher tier on a tie.
fn best_of(
    candidates: impl Iterator<Item = Bitrate>,
    account: AccountFlags,
    policy: &UsenetPolicy,
    add: AddFor,
) -> Option<Bitrate> {
    let mut usable = candidates
        .filter(|bitrate| account.streams(*bitrate))
        .filter(|bitrate| !add.upgrade || tier(*bitrate) >= policy.quality_cutoff)
        .filter(|bitrate| add.held_tier.is_none_or(|held| tier(*bitrate) > held));
    if add.waived {
        return usable.next();
    }
    usable
        .filter(|bitrate| policy.accepts_tier(tier(*bitrate)))
        .filter_map(|bitrate| recipe_step(policy, bitrate).map(|step| (step, bitrate)))
        .min_by_key(|(step, bitrate)| (*step, std::cmp::Reverse(tier(*bitrate))))
        .map(|(_, bitrate)| bitrate)
}

/// The bitrate to add, or `None` when the account gives nothing the
/// settings allow.
#[must_use]
pub fn choose_bitrate(
    account: AccountFlags,
    policy: &UsenetPolicy,
    add: AddFor,
) -> Option<Bitrate> {
    best_of(BITRATES.into_iter(), account, policy, add)
}

/// The next bitrate below `current` to add after Deezer answered that the
/// album has no file at `current`, under the same rules as
/// [`choose_bitrate`]; `None` when none is left.
#[must_use]
pub fn step_down(
    current: Bitrate,
    account: AccountFlags,
    policy: &UsenetPolicy,
    add: AddFor,
) -> Option<Bitrate> {
    let below = BITRATES
        .into_iter()
        .filter(move |bitrate| tier(*bitrate) < tier(current));
    best_of(below, account, policy, add)
}

#[cfg(test)]
#[path = "pick_tests.rs"]
mod tests;
