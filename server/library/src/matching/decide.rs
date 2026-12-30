//! From scored releases to one verdict.
//!
//! Thresholds, and where they come from:
//!
//! - Accept at a library distance of at most [`ACCEPT_ALBUM`] (0.20) with
//!   no paired track worse than [`ACCEPT_TRACK`] (0.40): Lidarr's
//!   `CloseAlbumMatch` and `CloseTrackMatch`.
//! - Show a curator anything up to [`REVIEW_CEILING`] (0.35), the album
//!   distance ceiling; past it the album has no plausible candidate.
//! - The best release group must beat every other group by
//!   [`GROUP_MARGIN`] (0.05), the margin floor. Editions of one group
//!   are not rivals: they go through edition choice instead. Within the
//!   margin, a group still wins when the files make up one of its
//!   releases completely and closely (see below) and that release's full
//!   distance, missing tracks counted, beats every other group's by more
//!   than the margin: a one-file "Night Shift" goes to the single, not to
//!   the ten-track album it also fits. When groups the files complete
//!   closely are within the margin of each other on that distance, a
//!   group with an Official release beats groups whose every recalled
//!   release has another status (a promotional copy filed as its own
//!   group); a release with no status is never counted as another status.
//! - Edition choice looks at the group's editions within
//!   [`EDITION_COHORT`] (0.10, the consensus epsilon) of the best and
//!   prefers the release the tags name, then one whose barcode or catalog
//!   number the tags carry, then a live accepted complementary sibling
//!   copy's release in the same release group, then the closest full
//!   tracklist (missing tracks count here), then the fewest contradicted
//!   tag hints (media, country, disc count), then the length grace band
//!   (tied within [`EDITION_LENGTH_GRACE_SECS`] mean and
//!   [`crate::matching::score::SAME_MASTER_SECS`] max per track), then the
//!   saved edition preferences (the order without them: Official status,
//!   earliest date, worldwide country), then raw exact track lengths, then
//!   MBID.
//! - A lone candidate (no other release group plausible) needs a
//!   quorum: two tracks paired within 0.40, or a recording or
//!   release-track MBID on any file. A complete close fit also passes:
//!   no missing or unmatched tracks, a non-blank album title and artist
//!   that pass the name gate, and every pair within [`COMPLETE_TRACK`]
//!   (0.10) with titles that agree in full. On an untagged pair 0.10
//!   allows a length up to about 19 s off with the track number right; a
//!   wrong track number alone is 0.17. The titles are compared with their
//!   bracketed parts kept and no discounts, also within 0.10, so "Song"
//!   never completes "Song (Acoustic)" or "Song (Instrumental)", while a
//!   remix named on both sides still does. Without either there is too
//!   little to go on and the verdict is insufficient evidence.
//! - A release that fails the album title or artist gate (see `score`)
//!   goes to review however close its tracks are.
//! - Files the accepted release leaves unpaired send it to review past
//!   one (two from 21 files on). There is no outside source for that
//!   count: beets lets no unpaired file through automatically (`max_rec`
//!   caps `unmatched_tracks` at medium), and Lidarr's weight table counts
//!   them in the distance. When every track of the release is paired, the extra
//!   files are bonus files the edition lacks, and one per
//!   [`BONUS_SHARE`] (4) paired files is allowed: two bonus files on an
//!   eight-track album pass, two extra files around a two-track single do
//!   not. Each one still counts in the distance.
//! - Live releases, and compilations the tags do not call compilations,
//!   need confirmation: unless every file carries its release-track
//!   id, only the release group is pinned. A track id set aside as
//!   another edition's (see `score`) does not name its track. Untagged
//!   files still confirm one when the group won clearly (no rival group
//!   within the margin) and the fit is very close: a complete close fit
//!   (above), a full distance within [`CONFIRM_ALBUM`] (0.05), and every
//!   file's length known and within [`CONFIRM_LENGTH_SECS`] (3 s) of its
//!   track. Length is the real guard here: 0.05 still lets a different
//!   year through on an album of six tracks or more. Two releases of one
//!   live group can be different nights of the same songs, so when
//!   another release of the group pairs any file with another recording,
//!   at least one file it pairs must have a known length more than 3 s
//!   off its track there, or the edition stays unconfirmed.
//!
//! - When the files name a release group (see `identify::evidence`), a
//!   tie within the margin goes to that group when it has a candidate
//!   in the tie, before the rules above are asked. The tie still counts
//!   as contested, so it never confirms a live release or compilation by
//!   itself. A release outside that group is only ever a guess: it comes
//!   back as [`Verdict::OutsideNamedGroup`], never identified.
//!
//! - A file whose audio names another track of the chosen release than
//!   the one its title clearly fits (see `ReleaseMatch::disputed`) pairs
//!   by its description, and the release comes back as
//!   [`Verdict::AudioDisagrees`], a guess, never identified: AcoustID
//!   holds user-submitted mistakes, and only a person can tell which side
//!   is wrong. The one case the files settle: the file's measured length
//!   is its title's track's and not the heard track's (see
//!   `ReleaseMatch::overruled`). Its fingerprint is set aside without
//!   holding the release.
//!
//! - When the files' own ids rule every candidate out
//!   ([`Verdict::Contradictory`]), the releases the files name are scored
//!   again with a file's ISRC overruling ids that are on none of its
//!   tracks (see `score::match_release_by_isrc`), and the decision is
//!   taken on that, by the same rules ([`decide_overruling_ids`]). An
//!   album some release fits without it is decided exactly as before.
//!
//! "Library distance" leaves missing tracks out, as Lidarr does for files
//! already on disk: holding part of an album is normal.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use super::model::{EditionHints, LocalAlbum, Release};
use super::score::{ReleaseMatch, TrackPair, match_release_by_isrc};
use super::strings::basic_dist;
use crate::edition_prefs::{EditionFacts, Preferences};

pub const ACCEPT_ALBUM: f64 = 0.20;
pub const ACCEPT_TRACK: f64 = 0.40;
pub const REVIEW_CEILING: f64 = 0.35;
pub const GROUP_MARGIN: f64 = 0.05;
pub const EDITION_COHORT: f64 = 0.10;
/// Mean track-length variance within which pressings tie on the length
/// grace band before saved edition preferences break the tie (typical CD
/// DiscID/TOC variance).
pub const EDITION_LENGTH_GRACE_SECS: f64 = 2.0;
/// Every pair of a complete close fit is at most this far off.
pub const COMPLETE_TRACK: f64 = 0.10;
/// The full distance under which untagged files confirm a live release or
/// an unflagged compilation.
pub const CONFIRM_ALBUM: f64 = 0.05;
/// How far each file's length may be off its track for that confirmation.
pub const CONFIRM_LENGTH_SECS: f64 = 3.0;
/// A release the files complete may leave one unpaired file per this
/// many paired ones.
pub const BONUS_SHARE: usize = 4;
/// A tagged release this close needs no search (beets' "strong" match).
pub const STRONG: f64 = 0.04;
/// Weak tags past this distance call for fingerprints (Lidarr).
pub const FINGERPRINT_ABOVE: f64 = 0.15;

/// Why an album goes to a curator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewReason {
    /// Two release groups are about equally close.
    Ambiguous,
    /// The best release is plausible but not close enough to accept.
    WeakMatch,
}

impl ReviewReason {
    pub fn code(self) -> &'static str {
        match self {
            ReviewReason::Ambiguous => "AMBIGUOUS_CANDIDATES",
            ReviewReason::WeakMatch => "WEAK_MATCH",
        }
    }
}

/// The verdict; indexes point into the scored releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    NoCandidate,
    Identified(usize),
    /// The release group is clear; the exact edition needs confirmation.
    EditionUncertain(usize),
    Review(ReviewReason),
    /// Nothing plausible, and the files' own ids rule candidates out.
    Contradictory,
    /// Nothing plausible.
    Insufficient,
    /// The best release is outside the release group the files name: a
    /// guess to confirm, never confirmed by itself.
    OutsideNamedGroup(usize),
    /// The best release, with some file's audio naming another of its
    /// tracks than the one the file's title clearly fits: a guess to
    /// confirm, never confirmed by itself.
    AudioDisagrees(usize),
}

/// A live accepted copy in the same release group whose tracks and
/// recordings a complementary partial copy can join onto the same edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingCopy {
    pub release_mbid: String,
    pub held_tracks: HashSet<String>,
    pub held_recordings: HashSet<String>,
}

/// Edition hints: the release the tags name, and the saved edition
/// preferences for the last tie-break. A person's choice never reaches the
/// matcher: a chosen album is not identified automatically.
#[derive(Debug, Clone, Copy, Default)]
pub struct EditionPrefs<'a> {
    pub tagged: Option<&'a str>,
    /// `None` falls back to the default order: Official, earliest, worldwide.
    pub preferences: Option<&'a Preferences>,
    /// The release group the files name, lowercase.
    pub named_group: Option<&'a str>,
    /// Live accepted sibling copies in the same release group, in survivor
    /// preference order (person's choice first, then oldest).
    pub sibling_copies: &'a [SiblingCopy],
    /// Merged recording MBIDs (retired -> canonical, lowercase).
    pub recording_aliases: Option<&'a HashMap<String, String>>,
}

pub fn eligible(matched: &ReleaseMatch) -> bool {
    matched.conflicts.is_empty() && matched.library_distance() <= REVIEW_CEILING
}

pub fn decide(
    local: &LocalAlbum,
    releases: &[Release],
    matches: &[ReleaseMatch],
    prefs: EditionPrefs<'_>,
) -> Verdict {
    let verdict = decide_group(local, releases, matches, prefs);
    match (verdict, prefs.named_group) {
        (Verdict::Identified(index) | Verdict::EditionUncertain(index), Some(named))
            if !same_group(&releases[index], named) =>
        {
            Verdict::OutsideNamedGroup(index)
        }
        (Verdict::Identified(index) | Verdict::EditionUncertain(index), _)
            if !matches[index].disputed.is_empty() =>
        {
            Verdict::AudioDisagrees(index)
        }
        _ => verdict,
    }
}

/// [`decide`], and when the files' ids rule every candidate out, decide
/// again with each release a file names scored by
/// [`match_release_by_isrc`]. The second scoring replaces `matches` only
/// when it leaves a candidate standing; otherwise the first verdict and
/// matches stand. `aliases` are the recording merges the first scoring
/// used.
pub fn decide_overruling_ids<'a>(
    local: &LocalAlbum,
    releases: &[Release],
    matches: &mut Vec<ReleaseMatch>,
    aliases: &'a HashMap<String, String>,
    mut prefs: EditionPrefs<'a>,
) -> Verdict {
    if prefs.recording_aliases.is_none() {
        prefs.recording_aliases = Some(aliases);
    }
    let verdict = decide(local, releases, matches, prefs);
    if verdict != Verdict::Contradictory || local.tracks.iter().all(|track| track.isrcs.is_empty())
    {
        return verdict;
    }
    let named = |release: &Release| {
        local.tracks.iter().any(|track| {
            track
                .release_mbid
                .as_deref()
                .is_some_and(|mbid| release.answers_to(mbid))
        })
    };
    let rescored: Vec<ReleaseMatch> = releases
        .iter()
        .zip(matches.iter())
        .map(|(release, matched)| {
            if named(release) {
                match_release_by_isrc(local, release, aliases)
            } else {
                matched.clone()
            }
        })
        .collect();
    let second = decide(local, releases, &rescored, prefs);
    if second == Verdict::Contradictory {
        return verdict;
    }
    *matches = rescored;
    second
}

/// True when `named` has an eligible release inside the tie band: within
/// the margin of the closest eligible release.
pub fn named_in_tie(matches: &[ReleaseMatch], releases: &[Release], named: &str) -> bool {
    let best = matches
        .iter()
        .filter(|matched| eligible(matched))
        .map(ReleaseMatch::library_distance)
        .fold(f64::INFINITY, f64::min);
    releases.iter().zip(matches).any(|(release, matched)| {
        eligible(matched)
            && same_group(release, named)
            && matched.library_distance() < best + GROUP_MARGIN
    })
}

fn decide_group(
    local: &LocalAlbum,
    releases: &[Release],
    matches: &[ReleaseMatch],
    prefs: EditionPrefs<'_>,
) -> Verdict {
    if releases.is_empty() {
        return Verdict::NoCandidate;
    }
    let candidates: Vec<usize> = (0..releases.len())
        .filter(|index| eligible(&matches[*index]))
        .collect();
    let Some(&best) = candidates
        .iter()
        .min_by(|a, b| candidate_order(**a, **b, local, releases, matches, prefs))
    else {
        return if matches.iter().any(|matched| !matched.conflicts.is_empty()) {
            Verdict::Contradictory
        } else {
            Verdict::Insufficient
        };
    };
    let best_distance = matches[best].library_distance();
    let in_group =
        |index: usize, group: &str| releases[index].release_group_id.eq_ignore_ascii_case(group);
    let mut group = releases[best].release_group_id.as_str();
    let rival = candidates
        .iter()
        .filter(|index| !in_group(**index, group))
        .map(|index| matches[*index].library_distance())
        .fold(f64::INFINITY, f64::min);
    let contested = rival - best_distance < GROUP_MARGIN;
    if contested {
        let named = prefs
            .named_group
            .filter(|named| named_in_tie(matches, releases, named));
        let decided = match named {
            Some(named) => Some(named),
            None => completed_group(&candidates, best_distance, local, releases, matches, prefs),
        };
        match decided {
            Some(completed) => group = completed,
            None => return Verdict::Review(ReviewReason::Ambiguous),
        }
    }
    let group_best = candidates
        .iter()
        .filter(|index| in_group(**index, group))
        .map(|index| matches[*index].library_distance())
        .fold(f64::INFINITY, f64::min);
    let Some(&chosen) = candidates
        .iter()
        .filter(|index| in_group(**index, group))
        .filter(|index| matches[**index].library_distance() <= group_best + EDITION_COHORT)
        .min_by(|a, b| edition_order(**a, **b, local, releases, matches, prefs))
    else {
        return Verdict::Insufficient;
    };
    let matched = &matches[chosen];
    if rival.is_infinite()
        && !quorum(local, matched)
        && !complete_fit(local, &releases[chosen], matched)
    {
        return Verdict::Insufficient;
    }
    if matched.pairs.is_empty()
        || !matched.names_agree
        || matched.library_distance() > ACCEPT_ALBUM
        || matched.worst_track() > ACCEPT_TRACK
        || matched.unmatched.len() > unmatched_limit(local, matched)
    {
        return Verdict::Review(ReviewReason::WeakMatch);
    }
    if needs_type_confirmation(local, &releases[chosen])
        && !every_file_names_its_track(local, &releases[chosen], matched)
        && (contested || !very_close_fit(local, releases, matches, &candidates, chosen))
    {
        return Verdict::EditionUncertain(chosen);
    }
    Verdict::Identified(chosen)
}

/// Files the accepted release may leave unpaired (see the module notes).
fn unmatched_limit(local: &LocalAlbum, matched: &ReleaseMatch) -> usize {
    let base = if local.tracks.len() <= 20 { 1 } else { 2 };
    if matched.missing.is_empty() {
        base.max(matched.pairs.len() / BONUS_SHARE)
    } else {
        base
    }
}

/// Lidarr's rule for when fingerprints are worth taking: nothing close,
/// local files left over, or a bad pair. Files whose tags already carry
/// recording MBIDs have nothing to gain.
pub fn should_fingerprint(local: &LocalAlbum, matches: &[ReleaseMatch]) -> bool {
    if local
        .tracks
        .iter()
        .all(|track| track.recording_mbid.is_some())
    {
        return false;
    }
    let best = matches
        .iter()
        .filter(|matched| matched.conflicts.is_empty())
        .min_by(|a, b| a.library_distance().total_cmp(&b.library_distance()));
    match best {
        None => true,
        Some(best) => {
            best.library_distance() > FINGERPRINT_ABOVE
                || !best.unmatched.is_empty()
                || best.worst_track() > ACCEPT_TRACK
        }
    }
}

/// Candidate order: the closest library distance, then edition order,
/// which counts missing tracks. The best guess follows it too.
pub fn candidate_order(
    a: usize,
    b: usize,
    local: &LocalAlbum,
    releases: &[Release],
    matches: &[ReleaseMatch],
    prefs: EditionPrefs<'_>,
) -> Ordering {
    matches[a]
        .library_distance()
        .total_cmp(&matches[b].library_distance())
        .then_with(|| edition_order(a, b, local, releases, matches, prefs))
}

/// The files make up the whole release closely: nothing missing or left
/// over, a real album title and artist that pass the name gate, and every
/// pair within [`COMPLETE_TRACK`] with titles that agree in full,
/// bracketed parts included.
fn complete_fit(local: &LocalAlbum, release: &Release, matched: &ReleaseMatch) -> bool {
    !local.title.trim().is_empty()
        && !local.artist.trim().is_empty()
        && !matched.pairs.is_empty()
        && matched.missing.is_empty()
        && matched.unmatched.is_empty()
        && matched.names_agree
        && matched.pairs.iter().all(|pair| {
            pair.distance <= COMPLETE_TRACK
                && local.tracks.get(pair.local).is_some_and(|file| {
                    release.tracks.get(pair.track).is_some_and(|track| {
                        basic_dist(&file.title, &track.title) <= COMPLETE_TRACK
                    })
                })
        })
}

/// The files fit the chosen release almost exactly (see the module
/// notes), and every other release of its group that hears a file as
/// another recording is ruled out by a track length.
fn very_close_fit(
    local: &LocalAlbum,
    releases: &[Release],
    matches: &[ReleaseMatch],
    candidates: &[usize],
    chosen: usize,
) -> bool {
    let (release, matched) = (&releases[chosen], &matches[chosen]);
    let lengths_close = matched
        .pairs
        .iter()
        .all(|pair| length_off(local, release, pair).is_some_and(|gap| gap <= CONFIRM_LENGTH_SECS));
    if !lengths_close
        || matched.album_distance() > CONFIRM_ALBUM
        || !complete_fit(local, release, matched)
    {
        return false;
    }
    let recording = |release: &Release, matched: &ReleaseMatch, file: usize| {
        matched
            .pair_for(file)
            .and_then(|pair| release.tracks.get(pair.track))
            .map(|track| track.recording_id.to_ascii_lowercase())
    };
    candidates
        .iter()
        .copied()
        .filter(|index| {
            *index != chosen && same_group(&releases[*index], &release.release_group_id)
        })
        .filter(|index| {
            let (other, other_match) = (&releases[*index], &matches[*index]);
            other_match.pairs.iter().any(|pair| {
                recording(other, other_match, pair.local) != recording(release, matched, pair.local)
            })
        })
        .all(|index| {
            matches[index]
                .pairs
                .iter()
                .filter_map(|pair| length_off(local, &releases[index], pair))
                .any(|gap| gap > CONFIRM_LENGTH_SECS)
        })
}

/// How many seconds a paired file is off its track; `None` when either
/// length is unknown or the file's is an estimate.
fn length_off(local: &LocalAlbum, release: &Release, pair: &TrackPair) -> Option<f64> {
    let file = local.tracks.get(pair.local)?.measured_duration_secs()?;
    let track = release.tracks.get(pair.track)?.length_ms?;
    Some((file - track as f64 / 1000.0).abs())
}

/// For release groups tied within the margin: the group of the release
/// the files complete closely, when its full distance beats every other
/// group's releases by more than the margin. Among groups the files
/// complete about equally well, the one group with an Official release
/// wins when every recalled release of the others has another status.
fn completed_group<'a>(
    candidates: &[usize],
    best_distance: f64,
    local: &LocalAlbum,
    releases: &'a [Release],
    matches: &[ReleaseMatch],
    prefs: EditionPrefs<'_>,
) -> Option<&'a str> {
    let complete: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|index| matches[*index].library_distance() < best_distance + GROUP_MARGIN)
        .filter(|index| complete_fit(local, &releases[*index], &matches[*index]))
        .collect();
    let completed = complete.iter().copied().min_by(|a, b| {
        matches[*a]
            .album_distance()
            .total_cmp(&matches[*b].album_distance())
            .then_with(|| edition_order(*a, *b, local, releases, matches, prefs))
    })?;
    let group = releases[completed].release_group_id.as_str();
    let distance = matches[completed].album_distance();
    let close = |index: &usize| matches[*index].album_distance() - distance <= GROUP_MARGIN;
    let rivals: Vec<&str> = candidates
        .iter()
        .filter(|index| !same_group(&releases[**index], group) && close(index))
        .map(|index| releases[*index].release_group_id.as_str())
        .collect();
    if rivals.is_empty() {
        return Some(group);
    }
    // Every group in the tie must be complete closely within the margin.
    let mut tied: Vec<&str> = vec![group];
    for rival in rivals {
        if !tied.iter().any(|seen| seen.eq_ignore_ascii_case(rival)) {
            tied.push(rival);
        }
    }
    let completes = |group: &str| {
        complete
            .iter()
            .any(|index| same_group(&releases[*index], group) && close(index))
    };
    if !tied.iter().all(|group| completes(group)) {
        return None;
    }
    let with_official: Vec<&str> = tied
        .iter()
        .copied()
        .filter(|group| releases.iter().any(|r| same_group(r, group) && official(r)))
        .collect();
    let [winner] = with_official[..] else {
        return None;
    };
    tied.iter()
        .filter(|group| !group.eq_ignore_ascii_case(winner))
        .all(|group| {
            releases
                .iter()
                .filter(|release| same_group(release, group))
                .all(other_status)
        })
        .then_some(winner)
}

fn same_group(release: &Release, group: &str) -> bool {
    release.release_group_id.eq_ignore_ascii_case(group)
}

/// A status that is stated and is not Official (Promotion, Bootleg, ...).
fn other_status(release: &Release) -> bool {
    release
        .status
        .as_deref()
        .is_some_and(|status| !status.trim().is_empty())
        && !official(release)
}

/// The lone-candidate quorum.
fn quorum(local: &LocalAlbum, matched: &ReleaseMatch) -> bool {
    let close = matched
        .pairs
        .iter()
        .filter(|pair| pair.distance <= ACCEPT_TRACK)
        .count();
    close >= 2
        || local
            .tracks
            .iter()
            .any(|track| track.recording_mbid.is_some() || track.release_track_mbid.is_some())
}

fn needs_type_confirmation(local: &LocalAlbum, release: &Release) -> bool {
    release.secondary_types.iter().any(|kind| {
        kind.eq_ignore_ascii_case("live")
            || (kind.eq_ignore_ascii_case("compilation") && !local.is_compilation)
    })
}

fn every_file_names_its_track(
    local: &LocalAlbum,
    release: &Release,
    matched: &ReleaseMatch,
) -> bool {
    local.tracks.iter().enumerate().all(|(index, track)| {
        let Some(pair) = matched.pair_for(index) else {
            return false;
        };
        track
            .release_track_mbid
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&release.tracks[pair.track].id))
    })
}

/// Edition order among releases of one group (see the module notes).
fn edition_order(
    a: usize,
    b: usize,
    local: &LocalAlbum,
    releases: &[Release],
    matches: &[ReleaseMatch],
    prefs: EditionPrefs<'_>,
) -> Ordering {
    let (left, right) = (&releases[a], &releases[b]);
    let named = |release: &Release, mbid: Option<&str>| -> bool {
        mbid.is_some_and(|mbid| release.answers_to(mbid))
    };
    let preferred = match prefs.preferences {
        Some(preferences) => preferences
            .key(&release_facts(left))
            .cmp(&preferences.key(&release_facts(right))),
        None => official(right)
            .cmp(&official(left))
            .then_with(|| date_key(left.date.as_deref()).cmp(&date_key(right.date.as_deref())))
            .then_with(|| worldwide(right).cmp(&worldwide(left))),
    };
    named(right, prefs.tagged)
        .cmp(&named(left, prefs.tagged))
        .then_with(|| same_id(right, &local.hints).cmp(&same_id(left, &local.hints)))
        .then_with(|| {
            complementary_sibling_rank(local, left, &matches[a], prefs).cmp(
                &complementary_sibling_rank(local, right, &matches[b], prefs),
            )
        })
        .then_with(|| {
            rounded(matches[a].album_distance()).cmp(&rounded(matches[b].album_distance()))
        })
        .then_with(|| hint_misses(left, &local.hints).cmp(&hint_misses(right, &local.hints)))
        .then_with(|| {
            length_gap_band(local, left, &matches[a]).cmp(&length_gap_band(
                local,
                right,
                &matches[b],
            ))
        })
        .then(preferred)
        .then_with(|| {
            length_gap(local, left, &matches[a]).cmp(&length_gap(local, right, &matches[b]))
        })
        .then_with(|| left.id.cmp(&right.id))
}

/// Normalize a recording MBID through `aliases` when present.
fn canonical_recording(raw: &str, aliases: Option<&HashMap<String, String>>) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    aliases
        .and_then(|map| map.get(&lower))
        .map(|mapped| mapped.trim().to_ascii_lowercase())
        .unwrap_or(lower)
}

/// Rank of the first live accepted sibling copy in `prefs.sibling_copies`
/// that `release` complements cleanly (`0 < 1 < ... < usize::MAX`).
///
/// Qualifies only when the files fit `release` cleanly with no conflicts,
/// no unmatched files, agreeing names, no contradicted tag hints or
/// barcode/catalog/release ids, every known paired length within
/// [`EDITION_LENGTH_GRACE_SECS`], and strictly disjoint release tracks
/// and recordings from the sibling.
fn complementary_sibling_rank(
    local: &LocalAlbum,
    release: &Release,
    matched: &ReleaseMatch,
    prefs: EditionPrefs<'_>,
) -> usize {
    if prefs.sibling_copies.is_empty()
        || matched.pairs.is_empty()
        || !matched.conflicts.is_empty()
        || !matched.unmatched.is_empty()
        || !matched.names_agree
        || hint_misses(release, &local.hints) != 0
        || id_stance(release, &local.hints) == IdStance::Contradicts
        || prefs
            .tagged
            .is_some_and(|tagged| !release.answers_to(tagged))
    {
        return usize::MAX;
    }
    let lengths_fit = matched.pairs.iter().all(|pair| {
        let Some(file_secs) = local
            .tracks
            .get(pair.local)
            .and_then(|t| t.measured_duration_secs())
        else {
            return true;
        };
        let Some(track_ms) = release.tracks.get(pair.track).and_then(|t| t.length_ms) else {
            return true;
        };
        (file_secs - track_ms as f64 / 1000.0).abs() <= EDITION_LENGTH_GRACE_SECS
    });
    if !lengths_fit {
        return usize::MAX;
    }
    let matches_held_recording = |sibling: &SiblingCopy, raw: &str| -> bool {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return false;
        }
        let canon = canonical_recording(&lower, prefs.recording_aliases);
        sibling.held_recordings.contains(&lower)
            || sibling.held_recordings.contains(&canon)
            || prefs.recording_aliases.is_some_and(|aliases| {
                sibling
                    .held_recordings
                    .iter()
                    .any(|held| canonical_recording(held, Some(aliases)) == canon)
            })
    };
    prefs
        .sibling_copies
        .iter()
        .position(|sibling| {
            release.answers_to(&sibling.release_mbid)
                && matched.pairs.iter().all(|pair| {
                    let Some(track) = release.tracks.get(pair.track) else {
                        return false;
                    };
                    let track_id = track.id.trim().to_ascii_lowercase();
                    if !track_id.is_empty() && sibling.held_tracks.contains(&track_id) {
                        return false;
                    }
                    if matches_held_recording(sibling, &track.recording_id) {
                        return false;
                    }
                    if let Some(embedded) = local
                        .tracks
                        .get(pair.local)
                        .and_then(|file| file.recording_mbid.as_deref())
                        && matches_held_recording(sibling, embedded)
                    {
                        return false;
                    }
                    true
                })
        })
        .unwrap_or(usize::MAX)
}

/// The tags' barcode or catalog number names this release: as strong as
/// a release id for telling pressings apart.
fn same_id(release: &Release, hints: &EditionHints) -> bool {
    barcode_agrees(release, hints) == Some(true) || catalog_agrees(release, hints) == Some(true)
}

/// Whether the release's barcode is the one the hints hold; `None` when
/// either side has none.
fn barcode_agrees(release: &Release, hints: &EditionHints) -> Option<bool> {
    let wanted = hints.barcode.as_deref()?;
    let own = release
        .barcode
        .as_deref()
        .and_then(EditionHints::barcode_key)?;
    Some(own == wanted)
}

/// Whether one of the release's catalog numbers is the one the hints
/// hold; `None` when either side has none.
fn catalog_agrees(release: &Release, hints: &EditionHints) -> Option<bool> {
    let wanted = hints.catalog_number.as_deref()?;
    let own: Vec<String> = release
        .catalog_numbers
        .iter()
        .filter_map(|raw| EditionHints::catalog_key(raw))
        .collect();
    (!own.is_empty()).then(|| own.iter().any(|key| key == wanted))
}

/// How a release's barcode and catalog numbers stand to the ones the files
/// carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdStance {
    /// It states one the files carry and contradicts neither.
    Names,
    /// It states another value for one the files carry and agrees with
    /// neither.
    Contradicts,
    /// It is silent on both, or agrees on one and differs on the other.
    Neither,
}

/// How `release` stands to the barcode and catalog number in `ids`.
pub fn id_stance(release: &Release, ids: &EditionHints) -> IdStance {
    let answers = [barcode_agrees(release, ids), catalog_agrees(release, ids)];
    let agrees = answers.contains(&Some(true));
    let differs = answers.contains(&Some(false));
    match (agrees, differs) {
        (true, false) => IdStance::Names,
        (false, true) => IdStance::Contradicts,
        _ => IdStance::Neither,
    }
}

/// Soft tag hints the release contradicts: media format, country, and the
/// number of discs (which tells a partial two-disc set from one disc).
pub fn hint_misses(release: &Release, hints: &EditionHints) -> usize {
    let media = hints.media.as_deref().is_some_and(|media| {
        let media = media.to_lowercase();
        !release.media.iter().any(|medium| {
            medium.format.as_deref().is_some_and(|format| {
                let format = format.to_lowercase();
                format.contains(&media) || media.contains(&format)
            })
        })
    });
    let country = hints.country.as_deref().is_some_and(|country| {
        !release
            .country
            .as_deref()
            .is_some_and(|own| own.eq_ignore_ascii_case(country))
    });
    let discs = hints
        .total_discs
        .is_some_and(|total| !release.media.is_empty() && release.media.len() != total as usize);
    usize::from(media) + usize::from(country) + usize::from(discs)
}

/// Grace-banded mean gap between the files' lengths and the release's
/// track lengths, in tenths of a second. Pressings whose mean gap is
/// within [`EDITION_LENGTH_GRACE_SECS`] and whose worst track is within
/// [`crate::matching::score::SAME_MASTER_SECS`] tie at 0 so saved edition
/// preferences decide; real duration differences (extended cuts,
/// remasters) stay above 0.
fn length_gap_band(local: &LocalAlbum, release: &Release, matched: &ReleaseMatch) -> u64 {
    let gaps: Vec<f64> = matched
        .pairs
        .iter()
        .filter_map(|pair| {
            let file = local.tracks.get(pair.local)?.measured_duration_secs()?;
            let track = release.tracks.get(pair.track)?.length_ms? as f64 / 1000.0;
            Some((file - track).abs())
        })
        .collect();
    if gaps.is_empty() {
        return u64::MAX;
    }
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    let max_gap = gaps.iter().copied().fold(0.0_f64, f64::max);
    if mean <= EDITION_LENGTH_GRACE_SECS && max_gap <= crate::matching::score::SAME_MASTER_SECS {
        return 0;
    }
    ((mean * 10.0).round() as u64).max(1)
}

/// Mean gap between the files' exact lengths and the release's track
/// lengths, in tenths of a second, with no grace: final tie-break after
/// saved edition preferences when pressings tie.
fn length_gap(local: &LocalAlbum, release: &Release, matched: &ReleaseMatch) -> u64 {
    let gaps: Vec<f64> = matched
        .pairs
        .iter()
        .filter_map(|pair| {
            let file = local.tracks.get(pair.local)?.measured_duration_secs()?;
            let track = release.tracks.get(pair.track)?.length_ms? as f64 / 1000.0;
            Some((file - track).abs())
        })
        .collect();
    if gaps.is_empty() {
        return u64::MAX;
    }
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    (mean * 10.0).round() as u64
}

/// What the edition preferences read on one release.
fn release_facts(release: &Release) -> EditionFacts<'_> {
    let mut text = vec![release.title.as_str()];
    if let Some(disambiguation) = release
        .disambiguation
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        text.push(disambiguation);
    }
    EditionFacts {
        status: release.status.as_deref(),
        formats: release
            .media
            .iter()
            .filter_map(|medium| medium.format.as_deref())
            .collect(),
        country: release.country.as_deref(),
        date: release.date.as_deref(),
        text,
        types: release.secondary_types.iter().map(String::as_str).collect(),
    }
}

/// Distances equal to six places tie, so float noise never picks an
/// edition.
fn rounded(distance: f64) -> i64 {
    (distance * 1_000_000.0).round() as i64
}

fn official(release: &Release) -> bool {
    release
        .status
        .as_deref()
        .is_some_and(|status| status.eq_ignore_ascii_case("official"))
}

fn worldwide(release: &Release) -> bool {
    release.country.as_deref() == Some("XW")
}

/// Mixed-precision date order: earlier first, a more precise date
/// before a vaguer one of the same prefix, no date last.
fn date_key(date: Option<&str>) -> (u32, u32, u32) {
    const UNKNOWN: u32 = 100;
    let Some(date) = date.map(str::trim) else {
        return (10_000, UNKNOWN, UNKNOWN);
    };
    let mut parts = date.split('-');
    let number = |part: Option<&str>, width: usize| -> Option<u32> {
        let part = part?;
        (part.len() == width && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    let Some(year) = number(parts.next(), 4) else {
        return (10_000, UNKNOWN, UNKNOWN);
    };
    let month = number(parts.next(), 2).unwrap_or(UNKNOWN);
    let day = number(parts.next(), 2).unwrap_or(UNKNOWN);
    (year, month, day)
}

#[cfg(test)]
#[path = "decide_tests.rs"]
mod tests;
