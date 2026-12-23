//! Rank Soulseek search results by folder against the tracklist being
//! fetched, before anything downloads.
//!
//! Results are grouped by peer and folder (a `CD1`/`Disc 2` subfolder
//! counts as its album folder). Each folder's files are paired with the
//! release's tracks from what the file names say: the leading track
//! number, the title words, and the advertised length. Folders are then
//! ordered the same way for album and single-track downloads:
//!
//! 1. completeness: how many of the release's tracks the folder holds, then,
//!    for a request that names tracks, how many of the named ones;
//! 2. title conflicts: how few paired files are named for another track;
//! 3. durations: how many paired files have a length off the release's;
//! 4. quality: folders whose quality the search shows first, then the
//!    worst file's place in the quality recipe;
//! 5. for a whole album with a tracklist, the fewest files to fetch;
//! 6. speed: a free upload slot, a short queue, a fast uploader.
//!
//! A folder whose files the search shows outside the band or the recipe, or
//! that holds none of the release's tracks, is left out of automatic picks
//! ([`rank_folders`]), so it is never fetched only to be refused or to be the
//! wrong album. A manual search lists it for a person to take on purpose
//! ([`rank_listing`]), with those outside the band after every other folder.
//!
//! This is soularr's folder check and Lidarr's import matching moved in
//! front of the download. A hard length miss never pairs. A numbered file
//! whose name gives another title is the weakest pairing: it needs the
//! number and the length to agree, and a file the title names, even at a
//! shifted number, pairs first. A folder paired only that way holds none of
//! the release, unless it holds nearly all of it and little else. For a single
//! track, a folder holding little of the album is a lone-track share: it only
//! ranks after every album folder.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use super::policy::{DownloadPolicy, search_tier};
use super::query::primary_artist;
use super::repository::SearchResult;
use crate::downloads::plan::{ExpectedTrack, TrackPosition};
use crate::edition::EditionMode;
use crate::landing::quality::{RecipeFit, worst};
use crate::landing::specs::{EditionMarkerSeverity, preflight_edition_marker};
use crate::search_jobs::candidates::CandidateRefusal;
use crate::settings::{has_ignored_term, missing_required_term};
use crate::usenet::policy::QualityTier;
use droppedneedle_library::matching::strings::{
    artist_subset, fold, string_dist, strip_edition_words, undecorated,
};
use droppedneedle_library::tags::{AudioFormat, format_for_extension};

/// Words that say nothing about which song a file is.
const FILLER_WORDS: [&str; 7] = [
    "track", "tracks", "audio", "unknown", "untitled", "song", "songs",
];

/// Tight length tiebreak for all modes (exact pressing timing).
const PINNED_CLOSE_LENGTH_SECONDS: f64 = 3.0;
/// Grace band aligned with `droppedneedle_library::matching::LENGTH_GRACE_SECS`.
const UNPINNED_GRACE_SECONDS: f64 = 10.0;
/// Soft-drift floor aligned with `lengths_agree()` so every paired track's
/// soft band is reachable without a dead gap.
const SOFT_DRIFT_FLOOR_SECONDS: f64 = 15.0;
/// Relative soft-drift ceiling per track (`(want * 0.10).max(15.0)`).
const SOFT_DRIFT_RATIO: f64 = 0.10;
/// Album-level total duration drift ceiling for soft-drift promotion.
const TOTAL_LENGTH_DRIFT_RATIO: f64 = 0.05;
/// Upload speed threshold (bytes/sec) distinguishing fast from slow peers.
const SLOW_UPLOAD_BPS: i64 = 50 * 1024;
/// Maximum peer queue length considered a short queue for fast uploaders.
const SHORT_QUEUE_MAX: i64 = 5;

/// What the ranking is asked for.
#[derive(Debug, Clone, Copy)]
pub struct RankRequest<'a> {
    /// The release's tracks. Empty when no release is known: folders are
    /// then judged on their audio file count.
    pub tracklist: &'a [ExpectedTrack],
    /// Positions to fetch. For a single track these must all be present;
    /// for an album, empty means the whole album, otherwise the folder
    /// gives whichever of them it holds (the tracks a short landing missed).
    pub wanted: &'a [TrackPosition],
    /// A single-track download: lone-track shares rank last.
    pub single_track: bool,
    /// Target artist name for folder edition-marker checks, artist-prefix
    /// stripping, and vinyl-side guards.
    pub artist_name: &'a str,
    /// Album title for folder matching and version agreement.
    pub album_title: &'a str,
    /// Whether this search accepts any edition of the release group or is
    /// pinned to one release.
    pub edition_mode: EditionMode,
    /// Lowercased Soulseek peer usernames currently in failure cooldown.
    pub cooled_down_peers: &'a HashSet<String>,
    /// Worst quality tier currently held in the library when upgrading;
    /// folders that cannot strictly beat it are flagged `not_an_upgrade`.
    pub held_tier: Option<QualityTier>,
}

/// One ranked folder.
#[derive(Debug, Clone)]
pub struct FolderPick {
    /// Peer.
    pub username: String,
    /// Folder path on the peer.
    pub folder: String,
    /// Files to enqueue from it.
    pub files: Vec<SearchResult>,
    /// Complete raw hits from the peer folder before `only_paired` trimming.
    pub folder_hits: Vec<SearchResult>,
    /// Release tracks the folder holds (audio files when no tracklist).
    pub coverage: usize,
    /// Tracks on the release (0 when unknown).
    pub total: usize,
    /// Paired files whose length exceeds the hard tolerance band.
    pub duration_misses: usize,
    /// Paired files within the album-level soft-drift band (AnyOfGroup only).
    pub soft_duration_drifts: usize,
    /// Paired files whose length differs by more than `PINNED_CLOSE_LENGTH_SECONDS`
    /// (tiebreak only).
    pub tight_duration_misses: usize,
    /// Paired files where either peer or MusicBrainz duration is unknown
    /// (tiebreak only; never a miss).
    pub unknown_durations: usize,
    /// 1-track single folder fit tiebreak (`0` for multi-track albums).
    pub single_folder_fit: u8,
    /// Paired files to fetch whose names give another title than their
    /// track's, in tracklist order.
    pub title_conflicts: Vec<TitleConflict>,
    /// Worst recipe rank of the files to fetch (`usize::MAX` when one
    /// is outside the recipe).
    pub quality: usize,
    /// The search does not show the quality of some files to fetch.
    pub unknown_quality: bool,
    /// Wanted tracks (single track or a subset of the album) asked of a
    /// folder that holds little of the album.
    pub lone_track: bool,
    /// Audio files to fetch from this folder.
    pub held: usize,
    /// What the search shows of a file to fetch is outside the band or the
    /// recipe.
    pub out_of_band: bool,
    /// Every policy rule this folder fails (quality band/recipe, size cap,
    /// ignored or required terms). Empty when allowed.
    pub refusals: Vec<CandidateRefusal>,
    /// On an upgrade, the folder's best possible tier cannot strictly beat the
    /// library copy's `held_tier`.
    pub not_an_upgrade: bool,
    /// Edition marker found on the leaf folder name (absent from the requested
    /// artist and album).
    pub(crate) edition_marker: Option<EditionMarkerSeverity>,
    /// Peer is currently in post-failure cooldown and demoted behind healthy peers.
    pub cooled_down: bool,
    folder_audio_count: usize,
    has_free_slot: bool,
    queue_length: i64,
    upload_speed: i64,
}

/// A paired file whose name gives another title than its track's.
#[derive(Debug, Clone)]
pub struct TitleConflict {
    /// The file's name, without its folder.
    pub file: String,
    /// The title of the release track it fills.
    pub title: String,
}

impl FolderPick {
    /// The release has a tracklist and none of its tracks is in this
    /// folder: nothing here is the album, so no automatic pick takes it.
    pub fn holds_nothing(&self) -> bool {
        self.total > 0 && self.coverage == 0
    }
}

fn edition_marker_rank(marker: Option<EditionMarkerSeverity>) -> u8 {
    match marker {
        None => 0,
        Some(EditionMarkerSeverity::Soft(_)) => 1,
        Some(EditionMarkerSeverity::Hard(_)) => 2,
    }
}

fn transferability_tier(has_free_slot: bool, queue_length: i64, upload_speed: i64) -> u8 {
    let fast = upload_speed >= SLOW_UPLOAD_BPS;
    match (
        has_free_slot,
        fast,
        upload_speed > 0,
        queue_length <= SHORT_QUEUE_MAX,
    ) {
        (true, true, _, _) => 0,
        (false, true, _, true) => 1,
        (true, false, true, _) => 2,
        (true, false, false, _) => 3,
        (false, true, _, false) => 4,
        _ => 5,
    }
}

pub(crate) fn max_possible_tier(
    format: &str,
    bitrate: Option<i32>,
    bit_depth: Option<i32>,
) -> QualityTier {
    let lower = format.to_ascii_lowercase();
    if matches!(lower.as_str(), "m4a" | "mp4" | "m4b")
        && bit_depth.is_none()
        && bitrate.is_none_or(|rate| rate > 320)
    {
        return QualityTier::Lossless;
    }
    if let Some(tier) = search_tier(format, bitrate, bit_depth).and_then(QualityTier::parse) {
        return tier;
    }
    match lower.as_str() {
        "flac" | "wav" | "ape" | "wv" | "aiff" | "aif" | "alac" | "m4a" | "mp4" | "m4b" => {
            QualityTier::Lossless
        }
        _ => QualityTier::Mp3_320,
    }
}

/// Leaf folder name plus audio file basenames, separated by newlines, so term
/// rules match what the release is called without bridging entries or tripping
/// on ancestor share directories such as `D:\Share\...`.
pub(crate) fn term_haystack<'a>(
    folder: &str,
    filenames: impl IntoIterator<Item = &'a str>,
) -> String {
    let leaf = folder
        .rsplit(['\\', '/'])
        .find(|part| !part.is_empty())
        .unwrap_or(folder);
    let mut haystack = String::from(leaf);
    for filename in filenames {
        if let Some(base) = filename.rsplit(['\\', '/']).find(|part| !part.is_empty()) {
            if !haystack.is_empty() {
                haystack.push('\n');
            }
            haystack.push_str(base);
        }
    }
    haystack
}

/// Rank folders best first for an automatic pick. Folders that cannot
/// serve the wanted positions, fail quality/size/term policy rules,
/// cannot beat `held_tier`, or carry a hard edition marker on the leaf
/// folder are left out.
pub fn rank_folders(
    hits: &[SearchResult],
    request: RankRequest<'_>,
    policy: &DownloadPolicy,
) -> Vec<FolderPick> {
    ranked(hits, request, policy)
        .into_iter()
        .filter(|pick| {
            !pick.out_of_band
                && pick.refusals.is_empty()
                && !pick.not_an_upgrade
                && !pick.holds_nothing()
                && !matches!(pick.edition_marker, Some(EditionMarkerSeverity::Hard(_)))
        })
        .collect()
}

/// Rank folders for a person to pick from: every folder that can serve the
/// wanted positions, best first, with refused folders after all the others.
pub fn rank_listing(
    hits: &[SearchResult],
    request: RankRequest<'_>,
    policy: &DownloadPolicy,
) -> Vec<FolderPick> {
    let (mut listing, outside): (Vec<_>, Vec<_>) = ranked(hits, request, policy)
        .into_iter()
        .partition(|pick| pick.refusals.is_empty());
    listing.extend(outside);
    listing
}

fn ranked(
    hits: &[SearchResult],
    request: RankRequest<'_>,
    policy: &DownloadPolicy,
) -> Vec<FolderPick> {
    let mut groups: HashMap<(String, String), Vec<&SearchResult>> = HashMap::new();
    for hit in hits {
        let folder = folder_of(&hit.filename).0;
        groups
            .entry((hit.username.clone(), folder))
            .or_default()
            .push(hit);
    }
    let multi_disc = request.tracklist.iter().any(|track| track.disc_number > 1);
    if multi_disc {
        join_disc_folders(
            &mut groups,
            request.tracklist,
            request.artist_name,
            request.album_title,
        );
    }
    let mut picks: Vec<FolderPick> = groups
        .into_iter()
        .filter_map(|((username, folder), files)| {
            judge(username, folder, &files, request, multi_disc, policy)
        })
        .collect();
    // A request that names tracks ranks on how many of them a folder holds.
    // At equal coverage and quality, prefer the whole-album folder with less
    // extra audio before comparing peer cooldown and transferability.
    let names_tracks = !request.wanted.is_empty();
    picks.sort_by(|a, b| {
        a.lone_track
            .cmp(&b.lone_track)
            .then(edition_marker_rank(a.edition_marker).cmp(&edition_marker_rank(b.edition_marker)))
            .then(b.coverage.cmp(&a.coverage))
            .then(if names_tracks {
                b.held.cmp(&a.held)
            } else {
                Ordering::Equal
            })
            .then(a.title_conflicts.len().cmp(&b.title_conflicts.len()))
            .then(a.single_folder_fit.cmp(&b.single_folder_fit))
            .then(a.duration_misses.cmp(&b.duration_misses))
            .then(a.unknown_quality.cmp(&b.unknown_quality))
            .then(a.quality.cmp(&b.quality))
            .then(a.soft_duration_drifts.cmp(&b.soft_duration_drifts))
            .then(a.tight_duration_misses.cmp(&b.tight_duration_misses))
            .then(a.unknown_durations.cmp(&b.unknown_durations))
            .then(if names_tracks {
                Ordering::Equal
            } else {
                a.held
                    .cmp(&b.held)
                    .then(a.folder_audio_count.cmp(&b.folder_audio_count))
            })
            .then(a.cooled_down.cmp(&b.cooled_down))
            .then(
                transferability_tier(a.has_free_slot, a.queue_length, a.upload_speed).cmp(
                    &transferability_tier(b.has_free_slot, b.queue_length, b.upload_speed),
                ),
            )
            .then(a.queue_length.cmp(&b.queue_length))
            .then(b.upload_speed.cmp(&a.upload_speed))
            .then(
                (a.username.as_str(), a.folder.as_str())
                    .cmp(&(b.username.as_str(), b.folder.as_str())),
            )
    });
    picks
}

/// Parent path (lowercased, normalized separators) and folded edition/disc-stripped
/// leaf folder stem for matching sibling disc folders of the same album.
fn folder_parent_and_stem(folder: &str) -> (String, String) {
    let normalized = folder.replace('/', "\\");
    let (parent, leaf) = match normalized.rsplit_once('\\') {
        Some((parent, leaf)) => (parent.to_lowercase(), leaf),
        None => (String::new(), normalized.as_str()),
    };
    let without_disc = strip_disc_marker(leaf);
    let stem = fold(&strip_edition_words(&without_disc));
    (parent, stem)
}

/// Dominant audio format and worst known search tier for a folder's usable audio files.
type FormatSignature = (&'static str, Option<&'static str>);

fn format_signature(files: &[&SearchResult]) -> Option<FormatSignature> {
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    let mut tiers: Vec<&'static str> = Vec::new();
    for hit in files {
        if !usable_audio(hit) {
            continue;
        }
        let Some(format) = landing_format(&hit.extension) else {
            continue;
        };
        *counts.entry(format).or_default() += 1;
        if let Some(tier) = search_tier(format, hit.bitrate, hit.bit_depth) {
            tiers.push(tier);
        }
    }
    let dominant = counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(format, _)| format)?;
    Some((dominant, worst(tiers)))
}

fn formats_compatible(left: Option<FormatSignature>, right: Option<FormatSignature>) -> bool {
    match (left, right) {
        (Some((fmt_a, tier_a)), Some((fmt_b, tier_b))) => {
            fmt_a == fmt_b && (tier_a == tier_b || tier_a.is_none() || tier_b.is_none())
        }
        _ => false,
    }
}

/// A peer often shares each disc of an album as its own folder
/// (`Album (Disc 1)`, `Album (Disc 2)`). When a folder pairs tracks on only
/// some of the release's discs, the same peer's sibling folders under the same
/// parent with a compatible non-empty stem, compatible audio format/quality,
/// and disjoint paired discs join it and are consumed so only one merged
/// folder remains.
fn join_disc_folders<'a>(
    groups: &mut HashMap<(String, String), Vec<&'a SearchResult>>,
    tracklist: &[ExpectedTrack],
    artist_name: &str,
    album_title: &str,
) {
    let all: BTreeSet<i64> = tracklist.iter().map(|track| track.disc_number).collect();
    if all.len() <= 1 {
        return;
    }
    // Only sibling folders from the same peer under the same parent with the
    // same non-empty stem can ever merge, so bucket first in O(G) and skip
    // singletons before paying for `paired_discs`.
    let mut buckets: HashMap<(String, String, String), Vec<(String, String)>> = HashMap::new();
    for key in groups.keys() {
        let (parent, stem) = folder_parent_and_stem(&key.1);
        if stem.is_empty() {
            continue;
        }
        buckets
            .entry((key.0.clone(), parent, stem))
            .or_default()
            .push(key.clone());
    }
    let mut absorbed: HashSet<(String, String)> = HashSet::new();
    let mut joined: Vec<((String, String), Vec<&'a SearchResult>)> = Vec::new();
    for mut bucket in buckets.into_values() {
        if bucket.len() < 2 {
            continue;
        }
        bucket.sort();
        let covered: Vec<BTreeSet<i64>> = bucket
            .iter()
            .map(|key| paired_discs(&groups[key], tracklist, artist_name, album_title))
            .collect();
        let sigs: Vec<Option<FormatSignature>> = bucket
            .iter()
            .map(|key| format_signature(&groups[key]))
            .collect();
        let mut absorbed_local = vec![false; bucket.len()];
        for i in 0..bucket.len() {
            if absorbed_local[i] {
                continue;
            }
            let mut have = covered[i].clone();
            if have.is_empty() || have == all {
                continue;
            }
            let sig_k = sigs[i];
            let mut extra: Vec<&'a SearchResult> = Vec::new();
            for j in 0..bucket.len() {
                if j == i || absorbed_local[j] {
                    continue;
                }
                let theirs = &covered[j];
                if theirs.is_empty() || !theirs.is_disjoint(&have) {
                    continue;
                }
                if !formats_compatible(sig_k, sigs[j]) {
                    continue;
                }
                have.extend(theirs.iter().copied());
                extra.extend(groups[&bucket[j]].iter().copied());
                absorbed_local[j] = true;
                absorbed.insert(bucket[j].clone());
            }
            if !extra.is_empty() {
                joined.push((bucket[i].clone(), extra));
            }
        }
    }
    for (key, extra) in joined {
        groups.entry(key).or_default().extend(extra);
    }
    groups.retain(|key, _| !absorbed.contains(key));
}

/// The release discs a set of files pairs at least one track on.
fn paired_discs(
    files: &[&SearchResult],
    tracklist: &[ExpectedTrack],
    artist_name: &str,
    album_title: &str,
) -> BTreeSet<i64> {
    let facts: Vec<FileFacts<'_>> = files
        .iter()
        .filter(|hit| usable_audio(hit))
        .map(|hit| FileFacts::read(hit, true, artist_name))
        .collect();
    assign(&facts, tracklist, artist_name, album_title, false)
        .keys()
        .map(|track| tracklist[*track].disc_number)
        .collect()
}

/// Score one folder, or `None` when it cannot serve the request.
fn judge(
    username: String,
    folder: String,
    files: &[&SearchResult],
    request: RankRequest<'_>,
    multi_disc: bool,
    policy: &DownloadPolicy,
) -> Option<FolderPick> {
    let audio: Vec<FileFacts<'_>> = files
        .iter()
        .filter(|hit| usable_audio(hit))
        .map(|hit| FileFacts::read(hit, multi_disc, request.artist_name))
        .collect();
    if audio.is_empty() {
        return None;
    }
    let conflicts = |track: usize, file: usize| {
        title_fit(
            &audio[file],
            request.tracklist[track].title.as_deref(),
            request.artist_name,
            request.album_title,
        ) == TitleFit::Conflict
    };
    let (
        coverage,
        total,
        mut duration_misses,
        mut soft_duration_drifts,
        tight_duration_misses,
        unknown_durations,
        known_have_sum,
        known_want_sum,
        assigned,
    ) = if request.tracklist.is_empty() {
        (audio.len(), 0, 0, 0, 0, 0, 0.0, 0.0, HashMap::new())
    } else {
        let mut assigned = assign(
            &audio,
            request.tracklist,
            request.artist_name,
            request.album_title,
            !request.single_track,
        );
        // Number and length alone fit some track of almost any other album.
        // When no pair's title agrees, the folder is the album under other
        // titles (another script, a translation) only if it holds all but
        // one in eight tracks and little else; otherwise it holds none of it.
        let missing = request.tracklist.len() - assigned.len();
        let whole = missing <= request.tracklist.len() / 8 && assigned.len() * 2 >= audio.len();
        if !whole
            && assigned
                .iter()
                .all(|(track, file)| conflicts(*track, *file))
        {
            assigned.clear();
        }
        let mut hard_misses = 0usize;
        let mut soft_drifts = 0usize;
        let mut tight_misses = 0usize;
        let mut unknown = 0usize;
        let mut have_sum = 0.0_f64;
        let mut want_sum = 0.0_f64;
        for (track, file) in &assigned {
            let expected = request.tracklist[*track].duration_seconds;
            match (audio[*file].hit.duration, expected) {
                (Some(have), Some(want)) if have > 0.0 && want > 0.0 => {
                    have_sum += have;
                    want_sum += want;
                    let delta = (have - want).abs();
                    if delta > PINNED_CLOSE_LENGTH_SECONDS {
                        tight_misses += 1;
                    }
                    match request.edition_mode {
                        EditionMode::AnyOfGroup => {
                            let soft_ceiling =
                                (want * SOFT_DRIFT_RATIO).max(SOFT_DRIFT_FLOOR_SECONDS);
                            if delta > soft_ceiling {
                                hard_misses += 1;
                            } else if delta > UNPINNED_GRACE_SECONDS {
                                soft_drifts += 1;
                            }
                        }
                        EditionMode::Pinned => {
                            if delta > UNPINNED_GRACE_SECONDS {
                                hard_misses += 1;
                            }
                        }
                    }
                }
                _ => {
                    unknown += 1;
                }
            }
        }
        (
            assigned.len(),
            request.tracklist.len(),
            hard_misses,
            soft_drifts,
            tight_misses,
            unknown,
            have_sum,
            want_sum,
            assigned,
        )
    };
    let mut conflicted: Vec<(usize, usize)> = assigned
        .iter()
        .map(|(track, file)| (*track, *file))
        .filter(|(track, file)| {
            let expected = &request.tracklist[*track];
            let wanted = request.wanted.is_empty()
                || request.wanted.iter().any(|position| {
                    expected.disc_number == i64::from(position.disc)
                        && expected.track_number == i64::from(position.track)
                });
            wanted && conflicts(*track, *file)
        })
        .collect();
    conflicted.sort_unstable();
    let title_conflicts: Vec<TitleConflict> = conflicted
        .into_iter()
        .map(|(track, file)| TitleConflict {
            file: audio[file]
                .hit
                .filename
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_owned(),
            title: request.tracklist[track].title.clone().unwrap_or_default(),
        })
        .collect();
    if soft_duration_drifts > 0 {
        let total_ok = known_want_sum <= 0.0
            || (known_have_sum - known_want_sum).abs() <= known_want_sum * TOTAL_LENGTH_DRIFT_RATIO;
        let promote = request.edition_mode == EditionMode::AnyOfGroup
            && total >= 2
            && coverage == total
            && title_conflicts.is_empty()
            && duration_misses == 0
            && soft_duration_drifts <= (total / 10).max(1)
            && total_ok;
        if !promote {
            duration_misses += soft_duration_drifts;
            soft_duration_drifts = 0;
        }
    }
    let wanted_files = request.wanted.iter().map(|position| {
        let track = request.tracklist.iter().position(|track| {
            track.disc_number == i64::from(position.disc)
                && track.track_number == i64::from(position.track)
        })?;
        assigned.get(&track).map(|file| audio[*file].hit.clone())
    });
    let to_fetch: Vec<SearchResult> = if request.wanted.is_empty() {
        // A bonus file the recipe does not list is no reason to refuse the
        // album it sits beside: with a tracklist to say which files are the
        // album, it is left behind. When a pinned release pairs every track
        // under its own title, the folder's other audio is left behind too;
        // pairing by name is a guess, so a folder short of a track, one where
        // a file fills a track under another title, or a release that is only
        // a preference, keeps it. Non-audio sidecars are never enqueued:
        // landings only import audio, and artwork comes from MusicBrainz/CAA.
        let only_paired = (request.edition_mode == EditionMode::Pinned
            || request.tracklist.len() == 1)
            && total > 0
            && coverage == total
            && title_conflicts.is_empty();
        let paired: BTreeSet<&str> = assigned
            .values()
            .map(|file| audio[*file].hit.filename.as_str())
            .collect();
        files
            .iter()
            .filter(|hit| {
                if !usable_audio(hit) {
                    return false;
                }
                let Some(format) = landing_format(&hit.extension) else {
                    return false;
                };
                request.tracklist.is_empty()
                    || paired.contains(hit.filename.as_str())
                    || (!only_paired
                        && policy.recipe_fit(format, hit.bitrate, hit.bit_depth, hit.sample_rate)
                            != RecipeFit::Outside)
            })
            .map(|hit| (*hit).clone())
            .collect()
    } else if request.single_track {
        wanted_files.collect::<Option<_>>()?
    } else {
        // Some tracks of the album (a refill after a short landing, or
        // "get missing tracks"): fetch whichever of them this folder holds.
        // Folders still rank on how much of the whole edition they hold,
        // so a complete album folder beats a few loose files.
        wanted_files.flatten().collect()
    };
    if to_fetch.is_empty() {
        return None;
    }
    let audio_to_fetch = || {
        to_fetch
            .iter()
            .filter_map(|hit| landing_format(&hit.extension).map(|format| (format, hit)))
    };
    let tiers: Vec<Option<&str>> = audio_to_fetch()
        .map(|(format, hit)| search_tier(format, hit.bitrate, hit.bit_depth))
        .collect();
    let out_of_band = worst(tiers.iter().flatten().copied())
        .is_some_and(|tier| !policy.in_band(tier))
        || audio_to_fetch().any(|(format, hit)| {
            policy.recipe_fit(format, hit.bitrate, hit.bit_depth, hit.sample_rate)
                == RecipeFit::Outside
        });
    let mut refusals = Vec::new();
    if out_of_band {
        refusals.push(CandidateRefusal::QualityOutsideRange);
    }
    if policy.max_size_mb > 0 {
        let size_bytes: u64 = to_fetch
            .iter()
            .filter_map(|hit| u64::try_from(hit.size).ok())
            .fold(0_u64, u64::saturating_add);
        if size_bytes > policy.max_size_mb.saturating_mul(1024 * 1024) {
            refusals.push(CandidateRefusal::OverSizeCap);
        }
    }
    if !policy.ignored_terms.is_empty() || !policy.required_terms.is_empty() {
        let haystack = term_haystack(&folder, to_fetch.iter().map(|hit| hit.filename.as_str()));
        if has_ignored_term(&haystack, &policy.ignored_terms) {
            refusals.push(CandidateRefusal::IgnoredTerm);
        }
        if missing_required_term(&haystack, &policy.required_terms) {
            refusals.push(CandidateRefusal::RequiredTermMissing);
        }
    }
    let worst_possible = audio_to_fetch()
        .map(|(format, hit)| max_possible_tier(format, hit.bitrate, hit.bit_depth))
        .min()
        .or_else(|| {
            audio
                .iter()
                .filter_map(|file| {
                    landing_format(&file.hit.extension).map(|format| {
                        max_possible_tier(format, file.hit.bitrate, file.hit.bit_depth)
                    })
                })
                .min()
        });
    let not_an_upgrade = request
        .held_tier
        .is_some_and(|held| worst_possible.is_some_and(|best_possible| best_possible <= held));
    let unknown_quality = tiers.iter().any(Option::is_none);
    let quality = audio_to_fetch()
        .map(|(format, hit)| {
            policy
                .recipe_rank(format, hit.bitrate, hit.bit_depth, hit.sample_rate)
                .unwrap_or(usize::MAX)
        })
        .max()
        .unwrap_or(usize::MAX);
    let held = audio_to_fetch().count();
    let lone_track =
        !request.wanted.is_empty() && total > 1 && coverage < (total.div_ceil(2)).max(2);
    let first = files.first()?;
    let folder_hits: Vec<SearchResult> = files.iter().map(|hit| (*hit).clone()).collect();
    let leaf_folder = folder
        .rsplit(['\\', '/'])
        .find(|s| !s.is_empty())
        .unwrap_or(&folder);
    let edition_marker =
        preflight_edition_marker(leaf_folder, request.artist_name, request.album_title);
    let cooled_down = !request.cooled_down_peers.is_empty()
        && (request.cooled_down_peers.contains(&username.to_lowercase())
            || request
                .cooled_down_peers
                .iter()
                .any(|peer| peer.eq_ignore_ascii_case(&username)));
    let single_folder_fit = if request.tracklist.len() == 1 && !request.single_track {
        single_folder_fit_tier(
            &folder,
            assigned.get(&0).map(|idx| &audio[*idx]),
            audio.len(),
            request.album_title,
        )
    } else {
        0
    };
    Some(FolderPick {
        username,
        folder,
        files: to_fetch,
        folder_hits,
        coverage,
        total,
        duration_misses,
        soft_duration_drifts,
        tight_duration_misses,
        unknown_durations,
        single_folder_fit,
        title_conflicts,
        quality,
        unknown_quality,
        lone_track,
        held,
        out_of_band,
        refusals,
        not_an_upgrade,
        edition_marker,
        cooled_down,
        folder_audio_count: audio.len(),
        has_free_slot: first.has_free_slot,
        queue_length: first.queue_length,
        upload_speed: first.upload_speed,
    })
}

/// Words stripped when comparing a leaf folder name against a 1-track
/// single's album title.
const FOLDER_NOISE_WORDS: &[&str] = &[
    "the",
    "a",
    "an",
    "of",
    "and",
    "single",
    "singles",
    "ep",
    "lp",
    "cd",
    "vinyl",
    "web",
    "flac",
    "mp3",
    "wav",
    "alac",
    "aac",
    "ogg",
    "opus",
    "lossless",
    "24bit",
    "16bit",
    "bit",
    "khz",
    "kbps",
    "320",
    "v0",
    "hi",
    "res",
    "hd",
    "deluxe",
    "edition",
    "remaster",
    "remastered",
    "bonus",
    "explicit",
    "clean",
    "version",
    "radio",
    "edit",
    "promo",
    "reissue",
];

fn raw_folded_words(text: &str) -> Vec<String> {
    let stripped = strip_edition_words(text);
    let cleaned: String = stripped
        .chars()
        .filter(|ch| !matches!(ch, '\'' | '\u{2019}'))
        .collect();
    cleaned
        .split(|ch: char| !ch.is_alphanumeric())
        .map(fold)
        .filter(|word| !word.is_empty())
        .collect()
}

fn folder_title_words(text: &str) -> Vec<String> {
    raw_folded_words(text)
        .into_iter()
        .filter(|word| !FOLDER_NOISE_WORDS.contains(&word.as_str()))
        .filter(|word| !(word.len() == 4 && word.chars().all(|ch| ch.is_ascii_digit())))
        .collect()
}

/// Rank tier for a 1-track single album download: `0` for a true standalone
/// single folder, `1` for a single-file folder matching either title or track
/// position, `2` for a parent album/EP fallback (still eligible and
/// Recommended).
fn single_folder_fit_tier(
    folder: &str,
    paired_file: Option<&FileFacts<'_>>,
    folder_audio_count: usize,
    album_title: &str,
) -> u8 {
    let Some(file) = paired_file else {
        return 2;
    };
    let is_track_one_or_unnumbered = matches!(file.number, None | Some(1));
    let no_extra_audio = folder_audio_count == 1;
    let leaf = folder
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let after_dash = leaf
        .split_once(" - ")
        .map(|(_, rhs)| rhs.trim())
        .filter(|rhs| !rhs.is_empty());
    let candidate_part = match after_dash {
        Some(rhs)
            if !folder_title_words(rhs).is_empty()
                || matches!(fold(rhs).as_str(), "singles" | "single") =>
        {
            rhs
        }
        _ => leaf,
    };
    let leaf_folded = fold(&strip_edition_words(candidate_part));
    let is_singles_folder = matches!(leaf_folded.as_str(), "singles" | "single")
        || matches!(fold(candidate_part).as_str(), "singles" | "single");
    let (title_words, folder_words) = {
        let filtered = folder_title_words(album_title);
        if filtered.is_empty() {
            let fallback_part = match after_dash {
                Some(rhs)
                    if !raw_folded_words(rhs).is_empty()
                        || matches!(fold(rhs).as_str(), "singles" | "single") =>
                {
                    rhs
                }
                _ => leaf,
            };
            (
                raw_folded_words(album_title),
                raw_folded_words(fallback_part),
            )
        } else {
            (filtered, folder_title_words(candidate_part))
        }
    };
    let shares_title_words = !title_words.is_empty()
        && title_words
            .iter()
            .any(|want| folder_words.iter().any(|have| have == want));
    let folder_matches_title =
        shares_title_words || (is_singles_folder && is_track_one_or_unnumbered);

    if folder_matches_title && is_track_one_or_unnumbered && no_extra_audio {
        0
    } else if (folder_matches_title || is_track_one_or_unnumbered) && no_extra_audio {
        1
    } else {
        2
    }
}

/// The container name the landing reads a file by (`wave` is `wav`), or
/// `None` when the landing cannot read it.
fn landing_format(extension: &str) -> Option<&'static str> {
    format_for_extension(&extension.to_ascii_lowercase()).map(AudioFormat::as_str)
}

/// A file is audio exactly when the landing can read it.
fn is_audio(extension: &str) -> bool {
    landing_format(extension).is_some()
}

/// Whether a search hit is a usable non-empty, non-sample audio file.
fn usable_audio(hit: &SearchResult) -> bool {
    if !is_audio(&hit.extension) || hit.size <= 0 {
        return false;
    }
    let basename = hit
        .filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&hit.filename);
    !crate::landing::probe::is_sample(Path::new(basename))
}

/// Whether `name` is a standalone disc subfolder (`CD1`, `Disc 2`,
/// `Disc 1 - Original`, `CD2 (Bonus)`) that should collapse into its parent.
pub(super) fn is_whole_disc_dir(name: &str) -> bool {
    matches!(disc_of(name), Some((_, true)))
}

/// The album folder of a remote path (a disc subfolder collapses into its
/// parent) and the disc number the subfolder names.
pub fn folder_of(path: &str) -> (String, Option<u32>) {
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    let dirs = &parts[..parts.len().saturating_sub(1)];
    let Some((last, parents)) = dirs.split_last() else {
        return (String::new(), None);
    };
    match disc_of(last) {
        // `CD2` alone is a disc of its parent album folder.
        Some((disc, true)) if !parents.is_empty() => (parents.join("\\"), Some(disc)),
        // `Album (Disc 2)` is its own folder; sibling discs join at ranking.
        Some((disc, _)) => (dirs.join("\\"), Some(disc)),
        None => (dirs.join("\\"), None),
    }
}

/// Number words a disc folder may spell out.
const DISC_WORDS: [&str; 10] = [
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

/// Consume optional `" of <denom>"` or `"/<denom>"` after a disc number
/// when `(disc..=50).contains(&denom)`, returning consumed byte count in `rest`.
fn consume_disc_denom(rest: &str, disc: u32) -> usize {
    let trimmed = rest.trim_start();
    let num_part = if let Some(after_of) = trimmed.strip_prefix("of")
        && after_of.chars().next().is_some_and(char::is_whitespace)
    {
        after_of.trim_start()
    } else if let Some(after_slash) = trimmed.strip_prefix('/') {
        after_slash.trim_start()
    } else {
        return 0;
    };
    let digits = num_part.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return 0;
    }
    let after_num = &num_part[digits..];
    if after_num.chars().next().is_some_and(char::is_alphanumeric) {
        return 0;
    }
    if num_part[..digits]
        .parse::<u32>()
        .is_ok_and(|denom| (disc..=50).contains(&denom))
    {
        rest.len() - after_num.len()
    } else {
        0
    }
}

/// Parse the disc marker span in a lowercased, trimmed folder name:
/// returns `(disc, whole, start_byte, end_byte)`.
fn disc_span_lower(lower: &str) -> Option<(u32, bool, usize, usize)> {
    for word in ["disc", "disk", "cd"] {
        let mut end = lower.len();
        while let Some(at) = lower[..end].rfind(word) {
            end = at;
            let before = &lower[..at];
            if before.chars().last().is_some_and(char::is_alphanumeric) {
                continue;
            }
            let after_word = &lower[at + word.len()..];
            let after = after_word.trim_start_matches([' ', '-', '_', '.', '#']);
            let digits = after.chars().take_while(char::is_ascii_digit).count();
            let (disc, rest) = if digits > 0 {
                (
                    after[..digits].parse::<u32>().unwrap_or(0),
                    &after[digits..],
                )
            } else if let Some((index, spelled)) = DISC_WORDS
                .iter()
                .enumerate()
                .find(|(_, spelled)| after.starts_with(**spelled))
            {
                (
                    u32::try_from(index + 1).unwrap_or(0),
                    &after[spelled.len()..],
                )
            } else {
                continue;
            };
            if !(1..=50).contains(&disc) {
                continue;
            }
            if rest.chars().next().is_some_and(char::is_alphanumeric) {
                continue;
            }
            // Bit-depth / sample-rate guard (before accepting disc or `/<denom>`).
            let rest_trimmed = rest.trim_start();
            if rest_trimmed.starts_with("bit")
                || rest_trimmed.starts_with("-bit")
                || rest_trimmed.starts_with("_bit")
                || rest_trimmed.starts_with("khz")
                || rest_trimmed.starts_with("hz")
            {
                continue;
            }
            if matches!(disc, 16 | 24 | 32) && rest_trimmed.starts_with(['-', '/', '_']) {
                let after_sep = rest_trimmed[1..].trim_start();
                let next_digits = after_sep.chars().take_while(char::is_ascii_digit).count();
                if next_digits > 0
                    && let Ok(next_num) = after_sep[..next_digits].parse::<u32>()
                    && matches!(next_num, 44 | 48 | 88 | 96 | 176 | 192 | 352 | 384)
                {
                    continue;
                }
            }
            let denom_len = consume_disc_denom(rest, disc);
            let span_end = lower.len() - rest.len() + denom_len;
            let whole = before
                .trim_end_matches([' ', '(', '[', '{', '-', '_'])
                .is_empty();
            return Some((disc, whole, at, span_end));
        }
    }
    None
}

/// The disc a folder name marks, and whether the name is only that marker:
/// `CD2`, `Disc 2`, `[CD2]`, `Disc One`, `Disc 1 - Original`, `CD2 (Bonus)`
/// are whole markers (true); `Album (Disc 2)`, `Album CD 2` carry a trailing
/// one (false). Rejects years (`CD 1994`) and bit-depth/sample-rate tags
/// (`[CD 24-96]`, `[CD 16/44.1]`, `[CD 24-bit]`).
fn disc_of(name: &str) -> Option<(u32, bool)> {
    let lower = name.trim().to_lowercase();
    disc_span_lower(&lower).map(|(disc, whole, _, _)| (disc, whole))
}

/// Strip the trailing disc marker from a folder leaf so sibling disc folders
/// (`Album (Disc 1 of 2)` and `Album (Disc 2 of 2)`) share one stem.
fn strip_disc_marker(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    if let Some((_, _, start, end)) = disc_span_lower(&lower) {
        format!("{} {}", &lower[..start], &lower[end..])
    } else {
        lower
    }
}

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

/// What a file name says about the track it holds.
struct FileFacts<'a> {
    hit: &'a SearchResult,
    disc: Option<u32>,
    number: Option<u32>,
    /// The name without its number, folded; empty when it names nothing.
    signal: String,
    /// The same words before folding, for the edit distance.
    raw: String,
}

impl<'a> FileFacts<'a> {
    fn read(hit: &'a SearchResult, multi_disc: bool, artist_name: &str) -> Self {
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
fn leading_number<'a>(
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
enum TitleFit {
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
    album_title: &str,
) -> TitleFit {
    if candidate_signal == wanted || string_dist(candidate_raw, title) <= 0.15 {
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
        && crate::deemix::pick::versions_agree(title, album_title, candidate_raw)
    {
        return TitleFit::Strong;
    }
    if wanted.chars().count() < 4 {
        let wanted_tokens = folded_word_tokens(title);
        if !wanted_tokens.is_empty() {
            let undec_cand_tokens = folded_word_tokens(&undec_cand);
            if wanted_tokens == undec_cand_tokens
                && crate::deemix::pick::versions_agree(title, album_title, candidate_raw)
            {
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

fn title_fit(
    file: &FileFacts<'_>,
    title: Option<&str>,
    artist_name: &str,
    album_title: &str,
) -> TitleFit {
    let Some(title) = title else {
        return TitleFit::Unknown;
    };
    let wanted = fold_title(title);
    if wanted.is_empty() || file.signal.is_empty() {
        return TitleFit::Unknown;
    }
    let mut best = title_fit_raw(&file.raw, &file.signal, title, &wanted, album_title);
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
                    title_fit_raw(tail_trimmed, &tail_signal, title, &wanted, album_title);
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

/// How strongly one file is one track; `0` is not at all.
fn pair_strength(
    file: &FileFacts<'_>,
    track: &ExpectedTrack,
    absolute: usize,
    multi_disc: bool,
    artist_name: &str,
    album_title: &str,
) -> u8 {
    let length = lengths_agree(file.hit.duration, track.duration_seconds);
    if length == Some(false) {
        return 0;
    }
    let disc_ok = file
        .disc
        .is_none_or(|disc| i64::from(disc) == track.disc_number);
    let number = file.number.map(|number| {
        let number = i64::from(number);
        (number == track.track_number && disc_ok)
            || (multi_disc && file.disc.is_none() && usize::try_from(number) == Ok(absolute))
    });
    match (
        number,
        title_fit(file, track.title.as_deref(), artist_name, album_title),
    ) {
        (Some(true), TitleFit::Strong | TitleFit::Loose) => 5,
        (Some(true), TitleFit::Unknown) | (None, TitleFit::Strong) => 4,
        (None, TitleFit::Loose) => 3,
        (Some(false), TitleFit::Strong) => 2,
        (Some(false), TitleFit::Loose) if length == Some(true) => 2,
        (Some(true), TitleFit::Conflict) if length == Some(true) => 1,
        _ => 0,
    }
}

mod assignment;
use assignment::assign;

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(user: &str, path: &str, duration: f64, free: bool) -> SearchResult {
        SearchResult {
            username: user.to_owned(),
            filename: path.to_owned(),
            parent_directory: String::new(),
            size: 1,
            extension: "flac".to_owned(),
            bitrate: None,
            bit_depth: Some(16),
            sample_rate: Some(44_100),
            duration: Some(duration),
            has_free_slot: free,
            upload_speed: 1,
            queue_length: 0,
        }
    }

    fn track(number: i64, title: &str, seconds: f64) -> ExpectedTrack {
        ExpectedTrack {
            track_number: number,
            disc_number: 1,
            duration_seconds: Some(seconds),
            recording_mbid: None,
            title: Some(title.to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        }
    }

    /// A whole album leaves extra audio in the recipe behind only when the
    /// release is pinned and every one of its tracks paired under its own
    /// title: a folder short of a track, or one filling a track with a file
    /// named for another song, may hold the real file under a name that did
    /// not pair, and a preferred release may land as another edition the
    /// extra files make whole. Non-audio sidecars are never enqueued.
    #[test]
    fn whole_album_leaves_unpaired_audio_only_for_a_fully_paired_pin() {
        let two = [track(1, "Alpha", 200.0), track(2, "Beta", 210.0)];
        let three = [
            track(1, "Alpha", 200.0),
            track(2, "Beta", 210.0),
            track(3, "Gamma", 220.0),
        ];
        let misnamed = [track(1, "Alpha", 200.0), track(2, "Gamma", 210.0)];
        let hits = [
            hit("peer", r"Share\Album\01 Alpha.flac", 200.0, true),
            hit("peer", r"Share\Album\02 Beta.flac", 210.0, true),
            hit("peer", r"Share\Album\03 Bonus Interview.flac", 300.0, true),
            SearchResult {
                extension: "jpg".to_owned(),
                ..hit("peer", r"Share\Album\cover.jpg", 0.0, true)
            },
        ];
        let paired = [r"Share\Album\01 Alpha.flac", r"Share\Album\02 Beta.flac"].as_slice();
        let everything = [
            r"Share\Album\01 Alpha.flac",
            r"Share\Album\02 Beta.flac",
            r"Share\Album\03 Bonus Interview.flac",
        ]
        .as_slice();
        let cases: [(&str, &[ExpectedTrack], EditionMode, &[&str]); 4] = [
            (
                "a pin every track paired",
                &two,
                EditionMode::Pinned,
                paired,
            ),
            (
                "a pin short of a track",
                &three,
                EditionMode::Pinned,
                everything,
            ),
            (
                "a preference every track paired",
                &two,
                EditionMode::AnyOfGroup,
                everything,
            ),
            (
                "a pin with a track filled by another title",
                &misnamed,
                EditionMode::Pinned,
                everything,
            ),
        ];
        let policy = DownloadPolicy::default();
        let no_cooldown = HashSet::new();
        for (case, tracklist, edition_mode, fetched) in cases {
            let request = RankRequest {
                tracklist,
                wanted: &[],
                single_track: false,
                artist_name: "Artist",
                album_title: "Album",
                edition_mode,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            };
            for picks in [
                rank_folders(&hits, request, &policy),
                rank_listing(&hits, request, &policy),
            ] {
                assert_eq!(picks.len(), 1, "{case}");
                let filenames: Vec<_> = picks[0]
                    .files
                    .iter()
                    .map(|file| file.filename.as_str())
                    .collect();
                assert_eq!(filenames, fetched, "{case}");
                assert_eq!(picks[0].held, fetched.len(), "{case}");
            }
        }
    }

    #[test]
    fn to_fetch_excludes_sidecars_lrc_log_cue_jpg() {
        let two = [track(1, "Alpha", 200.0), track(2, "Beta", 210.0)];
        let sidecar = |name: &str, ext: &str| SearchResult {
            extension: ext.to_owned(),
            ..hit("peer", name, 0.0, true)
        };
        let hits = [
            hit("peer", r"Share\Album\01 Alpha.flac", 200.0, true),
            hit("peer", r"Share\Album\02 Beta.flac", 210.0, true),
            sidecar(r"Share\Album\01 Alpha.lrc", "lrc"),
            sidecar(r"Share\Album\Album.log", "log"),
            sidecar(r"Share\Album\Album.cue", "cue"),
            sidecar(r"Share\Album\cover.jpg", "jpg"),
            sidecar(r"Share\Album\info.txt", "txt"),
        ];
        let policy = DownloadPolicy::default();
        let no_cooldown = HashSet::new();
        for (label, tracklist) in [("with tracklist", two.as_slice()), ("empty tracklist", &[])] {
            let request = RankRequest {
                tracklist,
                wanted: &[],
                single_track: false,
                artist_name: "Artist",
                album_title: "Album",
                edition_mode: EditionMode::Pinned,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            };
            for picks in [
                rank_folders(&hits, request, &policy),
                rank_listing(&hits, request, &policy),
            ] {
                assert_eq!(picks.len(), 1, "{label}");
                let filenames: Vec<_> = picks[0]
                    .files
                    .iter()
                    .map(|file| file.filename.as_str())
                    .collect();
                assert_eq!(
                    filenames,
                    [r"Share\Album\01 Alpha.flac", r"Share\Album\02 Beta.flac"],
                    "{label}: non-audio sidecars must never be enqueued"
                );
                assert_eq!(picks[0].held, 2, "{label}");
            }
        }
    }

    /// How `rank_folders` picks: an unlisted format refuses a folder only
    /// when it is a track, an album folder beats a lone track and fetches
    /// only the wanted file, a peer's separate disc folders join, and a folder
    /// holding none of the tracks is never picked. A whole album with a
    /// tracklist ranks on the tracks a folder holds, then prefers less extra
    /// audio; a request for named tracks ranks on how many of them a folder
    /// holds.
    #[test]
    fn rank_folders_cases() {
        // A format the recipe does not list refuses a folder only when it is
        // the album: a bonus file is left behind, a track never is.
        let tracklist = vec![
            track(1, "Safe From Harm", 331.0),
            track(2, "One Love", 288.0),
        ];
        let flac = |name: &str, seconds: f64| hit("p", &format!("M\\A\\{name}"), seconds, true);
        let other = |name: &str, seconds: f64, extension: &str| SearchResult {
            extension: extension.to_owned(),
            bitrate: Some(320),
            ..flac(name, seconds)
        };
        let album = [
            flac("01 Safe From Harm.flac", 331.0),
            flac("02 One Love.flac", 288.0),
        ];
        let no_cooldown = HashSet::new();
        let request = |tracklist| RankRequest {
            tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Massive Attack",
            album_title: "Blue Lines",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let policy = DownloadPolicy::default();

        for stray in [
            other("Bonus Interview.ogg", 90.0, "ogg"),
            other("Video Edit.mp4", 90.0, "mp4"),
        ] {
            let mut hits = album.to_vec();
            hits.push(stray);
            let picks = rank_folders(&hits, request(&tracklist), &policy);
            assert_eq!(picks.len(), 1, "unlisted bonus: the album is taken");
            assert_eq!(picks[0].files.len(), 2, "unlisted bonus: without the stray");
        }

        let half = [
            flac("01 Safe From Harm.flac", 331.0),
            other("02 One Love.ogg", 288.0, "ogg"),
        ];
        assert!(
            rank_folders(&half, request(&tracklist), &policy).is_empty(),
            "unlisted track: the folder is refused"
        );
        let listed = rank_listing(&half, request(&tracklist), &policy);
        assert!(
            listed[0].out_of_band,
            "unlisted track: a person may still take it"
        );

        let mut unknown = album.to_vec();
        unknown.push(other("Bonus Interview.ogg", 90.0, "ogg"));
        assert!(
            rank_folders(&unknown, request(&[]), &policy).is_empty(),
            "with no tracklist nothing says it is a stray"
        );

        // A folder that holds none of the tracks is listed for a person to
        // pick, but an automatic pick never takes it.
        let stranger = hit("stranger", "M\\Other\\Unrelated Song.flac", 500.0, true);
        let mut hits = album.to_vec();
        hits.push(stranger.clone());
        let listing = rank_listing(&hits, request(&tracklist), &policy);
        assert!(
            listing[1].holds_nothing() && !listing[0].holds_nothing(),
            "a folder with no track is listed last"
        );
        let picks = rank_folders(&hits, request(&tracklist), &policy);
        assert_eq!(picks.len(), 1, "never taken automatically");
        assert_eq!(picks[0].username, "p");
        assert!(
            rank_folders(&[stranger], request(&tracklist), &policy).is_empty(),
            "nothing else to take"
        );

        // An album folder beats a lone track, and only the wanted file is
        // fetched from it.
        let tracklist = vec![
            track(1, "Safe From Harm", 331.0),
            track(2, "One Love", 288.0),
            track(3, "Blue Lines", 261.0),
            track(4, "Be Thankful", 249.0),
        ];
        let hits = vec![
            hit(
                "lone",
                "Singles\\Massive Attack - One Love.flac",
                288.0,
                true,
            ),
            hit(
                "album",
                "Music\\Blue Lines\\01 Safe From Harm.flac",
                331.0,
                false,
            ),
            hit("album", "Music\\Blue Lines\\02 One Love.flac", 289.0, false),
            hit(
                "album",
                "Music\\Blue Lines\\03 Blue Lines.flac",
                261.0,
                false,
            ),
            hit(
                "album",
                "Music\\Blue Lines\\04 Be Thankful.flac",
                249.0,
                false,
            ),
            // A wrong-length "02" never pairs with track 2.
            hit("short", "x\\Blue Lines\\02 One Love.flac", 120.0, true),
        ];
        let wanted = [TrackPosition { disc: 1, track: 2 }];
        let picks = rank_folders(
            &hits,
            RankRequest {
                tracklist: &tracklist,
                wanted: &wanted,
                single_track: true,
                artist_name: "Massive Attack",
                album_title: "Blue Lines",
                edition_mode: EditionMode::Pinned,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            },
            &DownloadPolicy::default(),
        );
        let users: Vec<&str> = picks.iter().map(|pick| pick.username.as_str()).collect();
        assert_eq!(users, ["album", "lone"], "lone track");
        assert!(!picks[0].lone_track && picks[1].lone_track, "lone track");
        assert_eq!(picks[0].coverage, 4, "lone track");
        let names: Vec<&str> = picks[0].files.iter().map(|f| f.filename.as_str()).collect();
        assert_eq!(
            names,
            ["Music\\Blue Lines\\02 One Love.flac"],
            "lone track: only the wanted file"
        );

        // A peer's separate disc folders join into one album.
        let mut tracklist = vec![track(1, "Alpha", 200.0), track(2, "Beta", 210.0)];
        let mut second = vec![track(1, "Gamma", 220.0), track(2, "Delta", 230.0)];
        for track in &mut second {
            track.disc_number = 2;
        }
        tracklist.extend(second);
        let hits = vec![
            hit("p", "m\\Album (Disc 1)\\01 Alpha.flac", 200.0, true),
            hit("p", "m\\Album (Disc 1)\\02 Beta.flac", 210.0, true),
            hit("p", "m\\Album (Disc 2)\\01 Gamma.flac", 220.0, true),
            hit("p", "m\\Album (Disc 2)\\02 Delta.flac", 230.0, true),
            hit("q", "x\\Album\\01 Alpha.flac", 200.0, true),
            hit("q", "x\\Album\\02 Beta.flac", 210.0, true),
            hit("q", "x\\Album\\03 Gamma.flac", 220.0, true),
        ];
        let picks = rank_folders(
            &hits,
            RankRequest {
                tracklist: &tracklist,
                wanted: &[],
                single_track: false,
                artist_name: "Artist",
                album_title: "Album",
                edition_mode: EditionMode::Pinned,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            },
            &DownloadPolicy::default(),
        );
        assert_eq!(picks[0].username, "p", "disc folders");
        assert_eq!(picks[0].coverage, 4, "disc folders: both discs count");
        assert_eq!(
            picks[0].files.len(),
            4,
            "disc folders: every disc is fetched"
        );

        // A whole album ranks on the tracks a folder holds, then prefers less
        // extra audio. The single's folder and the album folder both hold
        // the one track, and both peers have the same upload slot.
        let tracklist = vec![track(1, "One Love", 200.0)];
        let mut hits = vec![hit("single", "M\\Single\\01 One Love.flac", 200.0, false)];
        hits.push(hit("album", "M\\Album\\05 One Love.flac", 200.0, false));
        for number in (1..=12).filter(|number| *number != 5) {
            hits.push(hit(
                "album",
                &format!("M\\Album\\{number:02} Bonus.flac"),
                45.0,
                false,
            ));
        }
        let picks = rank_folders(
            &hits,
            RankRequest {
                tracklist: &tracklist,
                wanted: &[],
                single_track: false,
                artist_name: "Artist",
                album_title: "Album",
                edition_mode: EditionMode::Pinned,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            },
            &DownloadPolicy::default(),
        );
        assert_eq!(picks.len(), 2, "whole album: both folders are candidates");
        assert_eq!(
            picks[0].username, "single",
            "whole album: less extra audio, at equal tracks"
        );
        assert!(picks.iter().all(|pick| pick.files.len() == 1));

        // A request for named tracks still ranks on how many of them a folder
        // holds, ahead of a free upload slot.
        let tracklist = vec![
            track(1, "One", 200.0),
            track(2, "Two", 210.0),
            track(3, "Three", 220.0),
            track(4, "Four", 230.0),
        ];
        let wanted = [
            TrackPosition { disc: 1, track: 2 },
            TrackPosition { disc: 1, track: 3 },
        ];
        let hits = vec![
            hit("more", "M\\More\\01 One.flac", 200.0, false),
            hit("more", "M\\More\\02 Two.flac", 210.0, false),
            hit("more", "M\\More\\03 Three.flac", 220.0, false),
            hit("fewer", "M\\Fewer\\01 One.flac", 200.0, true),
            hit("fewer", "M\\Fewer\\02 Two.flac", 210.0, true),
            hit("fewer", "M\\Fewer\\04 Four.flac", 230.0, true),
        ];
        let picks = rank_folders(
            &hits,
            RankRequest {
                tracklist: &tracklist,
                wanted: &wanted,
                single_track: false,
                artist_name: "Artist",
                album_title: "Album",
                edition_mode: EditionMode::Pinned,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            },
            &DownloadPolicy::default(),
        );
        assert_eq!(picks[0].username, "more", "get missing tracks: more held");
        assert_eq!(picks[0].held, 2, "get missing tracks: both wanted tracks");
    }

    /// A file named for another song pairs only when nothing better does:
    /// a title at a shifted number wins over number and length alone. A
    /// folder whose names fill tracks under other titles still ranks and can
    /// be picked, but after every folder holding as much whose names agree.
    /// When no name agrees, the folder is the album only if it holds nearly
    /// every track and little else: another album, whose numbers and lengths
    /// always fit some track, holds nothing.
    #[test]
    fn title_conflicts_pair_last_and_rank_after_clean_folders() {
        let titles = [
            "Northern Lights",
            "Blue Sky",
            "Harbour",
            "Long Road",
            "Candle",
            "Glass",
            "Morning",
            "Home",
        ];
        let tracklist: Vec<ExpectedTrack> = (1..)
            .zip(titles)
            .map(|(number, title)| track(number, title, 207.0 + 3.0 * number as f64))
            .collect();
        let mut hits = vec![
            hit(
                "a-conflict",
                "Music\\Album\\01 Paper Boats.flac",
                210.0,
                true,
            ),
            hit("a-conflict", "Music\\Album\\02 Blue Sky.flac", 213.0, true),
            hit("generic", "Music\\Album\\01 Track 1.flac", 210.0, true),
            hit("generic", "Music\\Album\\02.flac", 213.0, true),
            hit(
                "shifted",
                "Music\\Album\\02 Northern Lights.flac",
                210.0,
                true,
            ),
            hit("shifted", "Music\\Album\\03 Blue Sky.flac", 213.0, true),
            hit("stranger", "Music\\Other\\01 Paper Boats.flac", 210.0, true),
            hit("stranger", "Music\\Other\\02 Tin Roof.flac", 420.0, true),
        ];
        // All but the last track.
        let translated = [
            "Nordlys",
            "Himmel",
            "Havn",
            "Landevei",
            "Stearinlys",
            "Rute",
            "Gryning",
        ];
        for (track, title) in tracklist.iter().zip(translated) {
            hits.push(hit(
                "translated",
                &format!("Music\\Album\\{:02} {title}.flac", track.track_number),
                track.duration_seconds.expect("a length"),
                true,
            ));
        }
        let no_cooldown = HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let picks = rank_folders(&hits, request, &DownloadPolicy::default());
        let order: Vec<_> = picks
            .iter()
            .map(|pick| {
                (
                    pick.username.as_str(),
                    pick.coverage,
                    pick.title_conflicts.len(),
                )
            })
            .collect();
        assert_eq!(
            order,
            [
                ("translated", 7, 7),
                ("generic", 2, 0),
                ("shifted", 2, 0),
                ("a-conflict", 2, 1)
            ]
        );
        let conflict = &picks[3].title_conflicts[0];
        assert_eq!(
            (conflict.file.as_str(), conflict.title.as_str()),
            ("01 Paper Boats.flac", "Northern Lights")
        );

        // A single's one track fits by chance in an album of any size, so
        // only a folder that is little else is asked about.
        let single = RankRequest {
            tracklist: &tracklist[..1],
            ..request
        };
        let holding =
            |hits: &[SearchResult]| rank_folders(hits, single, &DownloadPolicy::default()).len();
        let mut shared = vec![hit("p", "Music\\Other\\01 Nordlys.flac", 210.0, true)];
        assert_eq!(holding(&shared), 1, "a lone file under another title");
        for number in 2..=9 {
            let name = format!("Music\\Other\\{number:02} Song {number}.flac");
            shared.push(hit("p", &name, 210.0, true));
        }
        assert_eq!(holding(&shared), 0, "the first song of another album");
    }

    #[test]
    fn names_and_disc_folders_read() {
        assert_eq!(
            folder_of("a\\Album\\CD2\\01.flac"),
            ("a\\Album".to_owned(), Some(2))
        );
        assert_eq!(
            leading_number("1-03 Title", true, ""),
            (Some(1), Some(3), " Title")
        );
        assert_eq!(leading_number("203 Title", true, "").0, Some(2));
        assert_eq!(leading_number("10cc - Song", false, "").1, None);
        assert_eq!(leading_number("1999 Mix", false, "").1, None);
        assert_eq!(folder_of("a\\Album\\[CD2]\\01.flac").1, Some(2));
        assert_eq!(folder_of("a\\Album\\Disc One\\01.flac").0, "a\\Album");
        assert_eq!(
            folder_of("a\\Album (Disc 2)\\01.flac"),
            ("a\\Album (Disc 2)".to_owned(), Some(2))
        );
        assert_eq!(folder_of("a\\Album CD 3\\01.flac").1, Some(3));
        assert_eq!(folder_of("a\\Abcd 2\\01.flac").1, None);
    }

    #[test]
    fn rumours_24bit_flac_with_one_soft_fadeout_drift_beats_mp3_and_stays_recommended() {
        use crate::search_jobs::candidates::{Candidate, CandidateTier};

        let mut tracklist: Vec<ExpectedTrack> = (1..=10)
            .map(|n| track(n, &format!("Track {n}"), 210.0))
            .collect();
        tracklist.push(track(11, "Gold Dust Woman", 301.0));

        let mut hits: Vec<SearchResult> = Vec::new();
        for n in 1..=11 {
            let title = if n == 11 {
                "Gold Dust Woman".to_owned()
            } else {
                format!("Track {n}")
            };
            let flac_dur = if n == 11 { 312.0 } else { 210.0 };
            let mp3_dur = if n == 11 { 301.0 } else { 210.0 };
            hits.push(SearchResult {
                bit_depth: Some(24),
                sample_rate: Some(96_000),
                ..hit(
                    "hi-res",
                    &format!("Music\\Rumours 24bit\\{n:02} {title}.flac"),
                    flac_dur,
                    true,
                )
            });
            hits.push(SearchResult {
                extension: "mp3".to_owned(),
                bitrate: Some(192),
                bit_depth: None,
                sample_rate: Some(44_100),
                ..hit(
                    "lossy",
                    &format!("Music\\Rumours MP3\\{n:02} {title}.mp3"),
                    mp3_dur,
                    true,
                )
            });
        }

        let no_cooldown = HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Fleetwood Mac",
            album_title: "Rumours",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let picks = rank_listing(&hits, request, &DownloadPolicy::default());
        assert_eq!(picks.len(), 2);
        assert_eq!(
            picks[0].username, "hi-res",
            "24-bit FLAC with one +11s fade-out drift must beat 192k MP3"
        );
        assert_eq!(picks[0].duration_misses, 0);
        assert_eq!(picks[0].soft_duration_drifts, 1);
        let candidate = Candidate::from_folder(picks[0].clone());
        assert_eq!(candidate.view.tier, CandidateTier::Recommended);
        assert_eq!(
            candidate.view.note.code,
            crate::search_jobs::candidates::CandidateNoteCode::MinorLengthDrift
        );
    }

    #[test]
    fn missing_peer_or_mb_duration_is_not_a_duration_miss() {
        use crate::search_jobs::candidates::{Candidate, CandidateTier};

        let tracklist = vec![
            ExpectedTrack {
                duration_seconds: None,
                ..track(1, "Alpha", 200.0)
            },
            track(2, "Beta", 210.0),
        ];
        let hits = vec![
            hit("peer", "Music\\Album\\01 Alpha.flac", 200.0, true),
            SearchResult {
                duration: None,
                ..hit("peer", "Music\\Album\\02 Beta.flac", 210.0, true)
            },
        ];
        let no_cooldown = HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let picks = rank_listing(&hits, request, &DownloadPolicy::default());
        assert_eq!(picks.len(), 1);
        assert_eq!(
            picks[0].duration_misses, 0,
            "missing peer or MB duration must never count as a duration miss"
        );
        let candidate = Candidate::from_folder(picks[0].clone());
        assert_eq!(candidate.view.tier, CandidateTier::Recommended);
    }

    #[test]
    fn single_search_prefers_standalone_folder_and_falls_back_to_parent_album_track_only_paired() {
        use crate::search_jobs::candidates::{Candidate, CandidateTier};

        let tracklist = vec![track(1, "Pray", 195.0)];
        let no_cooldown = HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Vana",
            album_title: "Pray",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let policy = DownloadPolicy::default();

        // Matching position and duration alone can admit an unrelated song.
        for (title, wrong, right) in [
            ("Low Tide", "Another Song", "Low Tide"),
            (
                "Low Tide (Night remix)",
                "Low Tide",
                "Vana - Low Tide [Night Remix]",
            ),
            (
                "Low Tide (Dawn mix)",
                "Low Tide (Other mix)",
                "Low Tide - Dawn Mix",
            ),
        ] {
            let tracks = [track(1, title, 195.0)];
            let hits = [
                hit("bad", &format!("Share/01 {wrong}.flac"), 195.0, true),
                hit("good", &format!("Share/01 {right}.flac"), 195.0, true),
            ];
            for mode in [EditionMode::Pinned, EditionMode::AnyOfGroup] {
                let req = RankRequest {
                    tracklist: &tracks,
                    album_title: title,
                    edition_mode: mode,
                    ..request
                };
                let ranked = rank_folders(&hits, req, &policy);
                assert_eq!(ranked.len(), 1, "{wrong}");
                assert_eq!(ranked[0].username, "good");
                let listed = rank_listing(&hits[..1], req, &policy);
                assert!(listed.iter().all(FolderPick::holds_nothing));
            }
        }

        // Part 1: Standalone single folder ranks ahead of a single-hit parent album folder
        // (even when the parent peer has a free slot and higher quality/speed) and a full
        // 12-track parent album folder.
        let mut parent_single_hit = hit(
            "parent-1hit",
            r"Share\Vana - Bleeding Heart (2026)\03 Pray.flac",
            195.0,
            true,
        );
        parent_single_hit.bit_depth = Some(24);
        parent_single_hit.sample_rate = Some(96_000);
        let standalone = hit(
            "standalone",
            r"Share\Vana - Pray (2025) [FLAC]\01 - Pray.flac",
            195.0,
            false,
        );
        let singles_dir = hit("singles-dir", r"Share\Vana\Singles\Pray.flac", 195.0, false);
        let middle = hit("middle", r"Share\Vana\01 - Pray.flac", 195.0, false);
        let mut parent_full = vec![hit(
            "parent-full",
            r"Share\Bleeding Heart (2026)\03 Pray.flac",
            195.0,
            true,
        )];
        for n in (1..=12).filter(|&n| n != 3) {
            parent_full.push(hit(
                "parent-full",
                &format!(r"Share\Bleeding Heart (2026)\{n:02} Other Track {n}.flac"),
                210.0,
                true,
            ));
        }

        let mut all_hits = vec![
            parent_single_hit.clone(),
            standalone.clone(),
            singles_dir.clone(),
            middle.clone(),
        ];
        all_hits.extend(parent_full.clone());

        let picks = rank_folders(&all_hits, request, &policy);
        assert_eq!(picks.len(), 5);
        assert_eq!(
            picks[0].single_folder_fit, 0,
            "standalone single folder must get tier 0"
        );
        assert!(
            matches!(picks[0].username.as_str(), "standalone" | "singles-dir")
                && matches!(picks[1].username.as_str(), "standalone" | "singles-dir"),
            "tier 0 folders must rank ahead of tier 1 and tier 2: {:?}",
            picks
                .iter()
                .map(|p| (&p.username, p.single_folder_fit))
                .collect::<Vec<_>>()
        );
        assert_eq!(picks[2].username, "middle");
        assert_eq!(picks[2].single_folder_fit, 1);
        assert_eq!(picks[3].single_folder_fit, 2);
        assert_eq!(picks[4].single_folder_fit, 2);

        // Part 2: When ONLY the 12-track parent album folder exists, it ranks #1,
        // enqueues ONLY `03 Pray.flac` (`files.len() == 1`), preserves all 12 hits in
        // `folder_hits` (so `fit_other_edition` is never starved), and scores Recommended.
        let fallback_picks = rank_folders(&parent_full, request, &policy);
        assert_eq!(fallback_picks.len(), 1);
        let pick = &fallback_picks[0];
        assert_eq!(pick.username, "parent-full");
        assert_eq!(pick.single_folder_fit, 2);
        assert_eq!(
            pick.files.len(),
            1,
            "1-track single must only enqueue the paired track in AnyOfGroup mode"
        );
        assert_eq!(
            pick.files[0].filename,
            r"Share\Bleeding Heart (2026)\03 Pray.flac"
        );
        assert_eq!(
            pick.folder_hits.len(),
            12,
            "folder_hits must retain all 12 raw hits for fit_other_edition"
        );
        let candidate = Candidate::from_folder(pick.clone());
        assert_eq!(
            candidate.view.tier,
            CandidateTier::Recommended,
            "parent-album fallback must still score Recommended"
        );

        // Part 3: Year-only / all-noise album title ("1989") still gets tier 0
        // for a matching standalone single folder.
        let year_tracklist = vec![track(1, "Style", 210.0)];
        let year_request = RankRequest {
            tracklist: &year_tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "1989",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let year_hits = vec![
            hit(
                "standalone-year",
                r"Share\Artist - 1989 [FLAC]\01 - Style.flac",
                210.0,
                false,
            ),
            hit(
                "parent-year",
                r"Share\Artist - Other Album (2024)\04 - Style.flac",
                210.0,
                true,
            ),
        ];
        let year_picks = rank_folders(&year_hits, year_request, &policy);
        assert_eq!(year_picks.len(), 2);
        assert_eq!(year_picks[0].username, "standalone-year");
        assert_eq!(year_picks[0].single_folder_fit, 0);
        assert_eq!(year_picks[1].single_folder_fit, 2);
    }

    #[test]
    fn folder_edition_markers_hard_vs_soft_and_miss_reason() {
        use crate::reason::Reason;
        use crate::search_jobs::candidates::{Candidate, CandidateNoteCode, CandidateTier};
        use crate::target::soulseek::{SoulseekMiss, miss};

        let tracklist = vec![track(1, "Dreams", 254.0), track(2, "The Chain", 268.0)];
        let no_cooldown = HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Fleetwood Mac",
            album_title: "Rumours",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let policy = DownloadPolicy::default();

        let live_hits = vec![
            hit(
                "live-peer",
                r"Music\Rumours (Live 1977)\01 Dreams.flac",
                254.0,
                true,
            ),
            hit(
                "live-peer",
                r"Music\Rumours (Live 1977)\02 The Chain.flac",
                268.0,
                true,
            ),
            hit(
                "karaoke-peer",
                r"Music\Rumours (Karaoke)\01 Dreams.flac",
                254.0,
                true,
            ),
            hit(
                "karaoke-peer",
                r"Music\Rumours (Karaoke)\02 The Chain.flac",
                268.0,
                true,
            ),
        ];
        // Hard-marked folders are excluded from automatic picks.
        assert!(rank_folders(&live_hits, request, &policy).is_empty());
        // Manual listing keeps them, demoted to Possible with TitleUnclear.
        let listed = rank_listing(&live_hits, request, &policy);
        assert_eq!(listed.len(), 2);
        for pick in &listed {
            assert!(matches!(
                pick.edition_marker,
                Some(EditionMarkerSeverity::Hard(_))
            ));
            let candidate = Candidate::from_folder(pick.clone());
            assert_eq!(candidate.view.tier, CandidateTier::Possible);
            assert_eq!(candidate.view.note.code, CandidateNoteCode::TitleUnclear);
            assert!(
                candidate
                    .view
                    .note
                    .text
                    .starts_with("Folder name looks like a "),
                "{}",
                candidate.view.note.text
            );
        }
        // When only Hard-marked folders exist, miss() keeps Reason::NoSource (not NothingAllowed).
        let SoulseekMiss::Nothing { reason, .. } =
            miss(&live_hits, request, &policy, Reason::NoSource, "none")
        else {
            panic!("expected miss");
        };
        assert_eq!(reason, Reason::NoSource);

        // Soft markers stay usable in rank_folders, ranked strictly below unmarked folders.
        // Ancestor-only "Discography" is NOT flagged.
        let mixed = vec![
            hit(
                "soft-definitive",
                r"Music\Rumours (Definitive Edition)\01 Dreams.flac",
                254.0,
                true,
            ),
            hit(
                "soft-definitive",
                r"Music\Rumours (Definitive Edition)\02 The Chain.flac",
                268.0,
                true,
            ),
            hit(
                "soft-demos",
                r"Music\Rumours (Bonus Demos)\01 Dreams.flac",
                254.0,
                true,
            ),
            hit(
                "soft-demos",
                r"Music\Rumours (Bonus Demos)\02 The Chain.flac",
                268.0,
                true,
            ),
            hit(
                "clean-ancestor",
                r"Music\Fleetwood Mac\Discography\Rumours\01 Dreams.flac",
                254.0,
                false,
            ),
            hit(
                "clean-ancestor",
                r"Music\Fleetwood Mac\Discography\Rumours\02 The Chain.flac",
                268.0,
                false,
            ),
        ];
        let picks = rank_folders(&mixed, request, &policy);
        assert_eq!(picks.len(), 3);
        assert_eq!(picks[0].username, "clean-ancestor");
        assert_eq!(picks[0].edition_marker, None);
        assert!(matches!(
            picks[1].edition_marker,
            Some(EditionMarkerSeverity::Soft(_))
        ));
        assert!(matches!(
            picks[2].edition_marker,
            Some(EditionMarkerSeverity::Soft(_))
        ));
        // Soft-marked complete folder keeps Recommended in manual listing.
        let soft_candidate = Candidate::from_folder(picks[1].clone());
        assert_eq!(soft_candidate.view.tier, CandidateTier::Recommended);

        // Legitimate live album ("Live at Leeds") is never flagged, including through fit_edition.
        let live_album_tracks = vec![
            track(1, "Young Man Blues", 285.0),
            track(2, "My Generation", 865.0),
        ];
        let live_album_hits = vec![
            hit(
                "who-peer",
                r"Music\The Who - Live at Leeds (1970)\01 Young Man Blues.flac",
                285.0,
                true,
            ),
            hit(
                "who-peer",
                r"Music\The Who - Live at Leeds (1970)\02 My Generation.flac",
                865.0,
                true,
            ),
        ];
        let live_req = RankRequest {
            tracklist: &live_album_tracks,
            wanted: &[],
            single_track: false,
            artist_name: "The Who",
            album_title: "Live at Leeds",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let mut live_picks = rank_folders(&live_album_hits, live_req, &policy);
        assert_eq!(live_picks.len(), 1);
        assert_eq!(live_picks[0].edition_marker, None);
        let mut pick = live_picks.remove(0);
        pick.total = 3;
        let mut cand =
            Candidate::from_listed_folder(pick, &policy, "The Who", "Live at Leeds", false, None);
        assert!(
            cand.fit_edition(&live_album_tracks, EditionMode::AnyOfGroup)
                .is_some(),
            "Live at Leeds must fit through ListedFolder::fit_edition without false Hard flag"
        );
        assert_eq!(cand.view.tier, CandidateTier::Recommended);
    }

    #[test]
    fn filters_sample_zero_byte_and_locked_files_including_to_fetch() {
        use super::super::models::SlskdUserSearchResponse;
        use super::super::repository::parse_search_responses;

        // parse_search_responses drops is_locked and size <= 0.
        let resp: SlskdUserSearchResponse = serde_json::from_value(serde_json::json!({
            "username": "peer",
            "hasFreeUploadSlot": true,
            "uploadSpeed": 200_000,
            "queueLength": 0,
            "files": [
                {"filename": "Music\\Album\\01 Sampler.flac", "size": 10_000, "bitDepth": 16, "sampleRate": 44100, "length": 200.0},
                {"filename": "Music\\Album\\02 Locked.flac", "size": 10_000, "isLocked": true, "bitDepth": 16, "sampleRate": 44100, "length": 210.0},
                {"filename": "Music\\Album\\03 Zero.flac", "size": 0, "bitDepth": 16, "sampleRate": 44100, "length": 210.0},
                {"filename": "Music\\Album\\00-sample.flac", "size": 5_000, "bitDepth": 16, "sampleRate": 44100, "length": 30.0},
            ]
        }))
        .expect("decodes");
        let parsed = parse_search_responses(&[resp]);
        let parsed_names: Vec<&str> = parsed.iter().map(|h| h.filename.as_str()).collect();
        assert_eq!(
            parsed_names,
            [
                r"Music\Album\01 Sampler.flac",
                r"Music\Album\00-sample.flac"
            ]
        );

        // Direct 0-byte and sample hits are excluded from BOTH audio and to_fetch
        // (including in AnyOfGroup mode where !only_paired); "01 Sampler.flac" is kept.
        let mut hits = parsed;
        hits.push(SearchResult {
            size: 0,
            ..hit("peer", r"Music\Album\04 Empty.flac", 180.0, true)
        });
        let tracklist = vec![track(1, "Sampler", 200.0), track(2, "Missing", 210.0)];
        let no_cooldown = HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let picks = rank_folders(&hits, request, &DownloadPolicy::default());
        assert_eq!(picks.len(), 1);
        let fetched: Vec<&str> = picks[0].files.iter().map(|f| f.filename.as_str()).collect();
        assert_eq!(fetched, [r"Music\Album\01 Sampler.flac"]);
        assert_eq!(picks[0].held, 1);
        assert_eq!(picks[0].folder_audio_count, 1);
    }

    #[test]
    fn title_fit_short_titles_ampersand_artist_prefix_and_mutual_parens() {
        let check = |path: &str, title: &str, artist: &str, album: &str| -> TitleFit {
            let h = hit("p", path, 200.0, true);
            let facts = FileFacts::read(&h, false, artist);
            title_fit(&facts, Some(title), artist, album)
        };
        // Artist prefix + short title "Go".
        assert_eq!(
            check(
                r"Share\Rumours\01 - Fleetwood Mac - Go.flac",
                "Go",
                "Fleetwood Mac",
                "Rumours",
            ),
            TitleFit::Strong
        );
        // Short title "One" with parenthetical suffix vs "Someone" vs unbracketed remastered.
        assert_eq!(
            check(
                r"Share\Album\02 One (2015 Remaster).flac",
                "One",
                "Artist",
                "Album"
            ),
            TitleFit::Strong
        );
        assert_eq!(
            check(r"Share\Album\03 Someone.flac", "One", "Artist", "Album"),
            TitleFit::Conflict
        );
        assert_eq!(
            check(
                r"Share\Album\02 One Remastered.flac",
                "One",
                "Artist",
                "Album"
            ),
            TitleFit::Loose
        );
        // Ampersand normalization on both sides.
        assert_eq!(
            check(
                r"Share\Album\01 Rock & Roll.flac",
                "Rock and Roll",
                "Led Zeppelin",
                "IV",
            ),
            TitleFit::Strong
        );
        // Mutual parenthetical suffixes with agreeing versions.
        assert_eq!(
            check(
                r"Share\Album\01 Song (feat. X).flac",
                "Song (2015 Remaster)",
                "Artist",
                "Album",
            ),
            TitleFit::Strong
        );
        // Live track on Live at Leeds passes versions_agree.
        assert_eq!(
            check(
                r"Share\Live at Leeds\01 My Generation (Live).flac",
                "My Generation",
                "The Who",
                "Live at Leeds",
            ),
            TitleFit::Strong
        );
    }

    #[test]
    fn leading_number_vinyl_sides_guards_short_titles_and_artists() {
        assert_eq!(
            leading_number("A1 - Song", false, "Pink Floyd"),
            (None, Some(1), " - Song")
        );
        assert_eq!(
            leading_number("B2 - Song", false, "Pink Floyd"),
            (None, None, " - Song")
        );
        assert_eq!(leading_number("A1", false, "Artist"), (None, None, "A1"));
        assert_eq!(leading_number("B2", false, "Artist"), (None, None, "B2"));
        assert_eq!(
            leading_number("D12 - Purple Pills", false, "Various Artists"),
            (None, None, "D12 - Purple Pills")
        );
        assert_eq!(
            leading_number("A1 - Caught in the Middle", false, "A1"),
            (None, None, "A1 - Caught in the Middle")
        );

        let tracklist = vec![track(1, "Speak to Me", 90.0), track(2, "Money", 382.0)];
        let hits = vec![
            hit("vinyl", r"Share\DSOTM\A1 - Speak to Me.flac", 90.0, true),
            hit("vinyl", r"Share\DSOTM\B2 - Money.flac", 382.0, true),
        ];
        let no_cooldown = HashSet::new();
        let picks = rank_folders(
            &hits,
            RankRequest {
                tracklist: &tracklist,
                wanted: &[],
                single_track: false,
                artist_name: "Pink Floyd",
                album_title: "The Dark Side of the Moon",
                edition_mode: EditionMode::AnyOfGroup,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            },
            &DownloadPolicy::default(),
        );
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].coverage, 2);
        assert!(picks[0].title_conflicts.is_empty());
    }

    #[test]
    fn disc_of_guards_bit_depth_sample_rate_and_join_disc_folders_dedupes() {
        for rejected in [
            "Album [CD 16-44]",
            "Album [CD 16/44.1]",
            "Album [CD 24-48]",
            "Album [CD 24/48]",
            "Album [CD 24 / 96]",
            "Album [CD 24 - 96]",
            "Album [CD 24-96]",
            "Album [CD 24/192]",
            "Album (CD 24-bit)",
            "Album [CD 24bit]",
            "Album [CD 48kHz]",
            "Album CD 1994",
        ] {
            assert_eq!(disc_of(rejected), None, "must reject {rejected}");
        }

        assert_eq!(disc_of("Disc 1 of 2"), Some((1, true)));
        assert_eq!(disc_of("Disc 1/2"), Some((1, true)));
        assert_eq!(disc_of("Disc 1 - Original"), Some((1, true)));
        assert_eq!(disc_of("CD2 (Bonus)"), Some((2, true)));
        assert_eq!(disc_of("Album (Disc 1 of 2)"), Some((1, false)));
        assert!(is_whole_disc_dir("Disc 1 - Original"));
        assert!(!is_whole_disc_dir("Album (Disc 1 of 2)"));
        assert!(!is_whole_disc_dir("Album [CD 24-96]"));

        let mut tracklist = vec![track(1, "Alpha", 200.0)];
        let mut d2 = track(1, "Beta", 210.0);
        d2.disc_number = 2;
        tracklist.push(d2);

        let no_cooldown = HashSet::new();
        let req = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let policy = DownloadPolicy::default();

        // Matching parent, stem, and format: emits 1 merged pick (not 2).
        let matching = vec![
            hit("p", r"Share\Album (Disc 1 of 2)\01 Alpha.flac", 200.0, true),
            hit("p", r"Share\Album (Disc 2 of 2)\01 Beta.flac", 210.0, true),
        ];
        let picks = rank_folders(&matching, req, &policy);
        assert_eq!(picks.len(), 1, "absorbed sibling folder must be consumed");
        assert_eq!(picks[0].coverage, 2);
        assert_eq!(picks[0].files.len(), 2);

        // Cross-format (FLAC + MP3) must NOT join.
        let cross_format = vec![
            hit("p", r"Share\Album (Disc 1)\01 Alpha.flac", 200.0, true),
            SearchResult {
                extension: "mp3".to_owned(),
                bitrate: Some(320),
                bit_depth: None,
                ..hit("p", r"Share\Album (Disc 2)\01 Beta.mp3", 210.0, true)
            },
        ];
        let picks = rank_folders(&cross_format, req, &policy);
        assert_eq!(picks.len(), 2, "cross-format disc folders must not join");
        assert!(picks.iter().all(|p| p.coverage == 1));

        // Unrelated parent folders must NOT join.
        let unrelated_parent = vec![
            hit(
                "p",
                r"Share\ParentA\Album (Disc 1)\01 Alpha.flac",
                200.0,
                true,
            ),
            hit(
                "p",
                r"Share\ParentB\Album (Disc 2)\01 Beta.flac",
                210.0,
                true,
            ),
        ];
        let picks = rank_folders(&unrelated_parent, req, &policy);
        assert_eq!(picks.len(), 2, "different parent dirs must not join");
        assert!(picks.iter().all(|p| p.coverage == 1));
    }

    #[test]
    fn peer_transferability_prefers_fast_short_queue_over_zero_speed_free_slot() {
        let tracklist = vec![track(1, "Alpha", 200.0)];
        let no_cooldown = HashSet::new();
        let req = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        let hits = vec![
            SearchResult {
                has_free_slot: true,
                queue_length: 0,
                upload_speed: 0,
                ..hit("zero-free", r"Share\Album\01 Alpha.flac", 200.0, true)
            },
            SearchResult {
                has_free_slot: false,
                queue_length: 2,
                upload_speed: 200_000,
                ..hit("fast-short-q", r"Share\Album\01 Alpha.flac", 200.0, false)
            },
            SearchResult {
                has_free_slot: true,
                queue_length: 0,
                upload_speed: 10_000,
                ..hit("slow-free", r"Share\Album\01 Alpha.flac", 200.0, true)
            },
            SearchResult {
                has_free_slot: true,
                queue_length: 0,
                upload_speed: 500_000,
                ..hit("fast-free", r"Share\Album\01 Alpha.flac", 200.0, true)
            },
        ];
        let picks = rank_folders(&hits, req, &DownloadPolicy::default());
        let order: Vec<&str> = picks.iter().map(|p| p.username.as_str()).collect();
        assert_eq!(
            order,
            ["fast-free", "fast-short-q", "slow-free", "zero-free"]
        );
    }

    #[test]
    fn peer_cooldown_demotes_failed_and_give_way_peers_until_expiry() {
        use super::super::client::SlskdClient;
        use super::super::http::{HttpFault, HttpReply, SlskdHttp};
        use super::super::repository::SlskdRepository;
        use droppedneedle_kernel::test_support::ManualClock;
        use std::sync::Arc;

        struct UnusedHttp;
        impl SlskdHttp for UnusedHttp {
            async fn get(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
                unreachable!()
            }
            async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
                unreachable!()
            }
            async fn delete(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
                unreachable!()
            }
        }

        let clock = Arc::new(ManualClock::at(1_000_000));
        let repo = SlskdRepository::new(
            SlskdClient::new(UnusedHttp),
            "http://slskd.invalid",
            "key",
            std::env::temp_dir().join("slskd-cooldown-test"),
            DownloadPolicy::default(),
            clock.clone(),
        );
        repo.record_peer_cooldown("FastFailed");
        assert!(repo.peer_in_cooldown("fastfailed"));
        assert!(repo.peer_in_cooldown("FastFailed"));

        let tracklist = vec![track(1, "Alpha", 200.0)];
        let hits = vec![
            SearchResult {
                has_free_slot: true,
                queue_length: 0,
                upload_speed: 500_000,
                ..hit("FastFailed", r"Share\Album\01 Alpha.flac", 200.0, true)
            },
            SearchResult {
                has_free_slot: false,
                queue_length: 10,
                upload_speed: 10_000,
                ..hit("SlowHealthy", r"Share\Album\01 Alpha.flac", 200.0, false)
            },
        ];

        let active = repo.active_cooldown_peers();
        let req = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &active,
            held_tier: None,
        };
        let picks = rank_folders(&hits, req, &DownloadPolicy::default());
        assert_eq!(picks[0].username, "SlowHealthy");
        assert!(!picks[0].cooled_down);
        assert_eq!(picks[1].username, "FastFailed");
        assert!(picks[1].cooled_down);

        // Advance past 30-minute cooldown -> FastFailed wins again.
        clock.advance(30 * 60 * 1_000 + 1);
        assert!(!repo.peer_in_cooldown("FastFailed"));
        let expired = repo.active_cooldown_peers();
        assert!(expired.is_empty());
        let req_after = RankRequest {
            cooled_down_peers: &expired,
            ..req
        };
        let picks_after = rank_folders(&hits, req_after, &DownloadPolicy::default());
        assert_eq!(picks_after[0].username, "FastFailed");
        assert!(!picks_after[0].cooled_down);
    }

    #[test]
    fn upgrade_refuses_equal_or_lower_and_unknown_mp3_over_mp3_320() {
        let tracklist = vec![ExpectedTrack {
            track_number: 1,
            disc_number: 1,
            duration_seconds: Some(200.0),
            recording_mbid: None,
            title: Some("Alpha".to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        }];
        let file =
            |peer: &str, ext: &str, bitrate: Option<i32>, bit_depth: Option<i32>| SearchResult {
                username: peer.to_owned(),
                filename: format!("Music\\Album\\01 Alpha.{ext}"),
                parent_directory: String::new(),
                size: 10_000_000,
                extension: ext.to_owned(),
                bitrate,
                bit_depth,
                sample_rate: Some(44_100),
                duration: Some(200.0),
                has_free_slot: true,
                upload_speed: 500_000,
                queue_length: 0,
            };
        let policy = DownloadPolicy {
            quality_min: "low".to_owned(),
            quality_max: "lossless".to_owned(),
            quality_recipe: droppedneedle_kernel::runtime_config::sections::recipe_for_range(
                "low",
                "lossless",
                &[],
            ),
            ..DownloadPolicy::default()
        };
        let no_cooldown = HashSet::new();
        let hits = vec![
            file("mp3-320", "mp3", Some(320), None),
            file("mp3-256", "mp3", Some(256), None),
            file("mp3-unknown", "mp3", None, None),
            file("flac-peer", "flac", None, Some(16)),
        ];
        let req_320 = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: Some(QualityTier::Mp3_320),
        };
        let listed = rank_listing(&hits, req_320, &policy);
        let flagged: HashMap<&str, bool> = listed
            .iter()
            .map(|pick| (pick.username.as_str(), pick.not_an_upgrade))
            .collect();
        assert!(flagged["mp3-320"]);
        assert!(flagged["mp3-256"]);
        assert!(flagged["mp3-unknown"]);
        assert!(!flagged["flac-peer"]);

        let auto = rank_folders(&hits, req_320, &policy);
        let auto_peers: Vec<&str> = auto.iter().map(|pick| pick.username.as_str()).collect();
        assert_eq!(auto_peers, ["flac-peer"]);

        // With held_tier = Mp3_192, known FLAC and MP3 320 outrank unknown-bitrate MP3,
        // while MP3 192 is excluded.
        let hits_192 = vec![
            file("mp3-unknown", "mp3", None, None),
            file("mp3-192", "mp3", Some(192), None),
            file("mp3-320", "mp3", Some(320), None),
            file("flac-peer", "flac", None, Some(16)),
        ];
        let req_192 = RankRequest {
            held_tier: Some(QualityTier::Mp3_192),
            ..req_320
        };
        let ranked_192 = rank_folders(&hits_192, req_192, &policy);
        let peers_192: Vec<&str> = ranked_192
            .iter()
            .map(|pick| pick.username.as_str())
            .collect();
        assert_eq!(peers_192, ["flac-peer", "mp3-320", "mp3-unknown"]);

        // Bit-depth-less ALAC .m4a (> 320 kbps) can still be lossless, while 256 kbps AAC .m4a cannot.
        assert_eq!(
            max_possible_tier("m4a", Some(900), None),
            QualityTier::Lossless
        );
        assert_eq!(
            max_possible_tier("m4a", Some(256), None),
            QualityTier::Mp3_256
        );
    }

    #[test]
    fn soulseek_enforces_max_size_mb_ignored_terms_and_required_terms_on_leaf_and_files() {
        use crate::reason::Reason;
        use crate::target::soulseek::{SoulseekMiss, miss};

        let tracklist = vec![ExpectedTrack {
            track_number: 1,
            disc_number: 1,
            duration_seconds: Some(200.0),
            recording_mbid: None,
            title: Some("Alpha".to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        }];
        let make = |peer: &str, path: &str, size: i64| SearchResult {
            username: peer.to_owned(),
            filename: path.to_owned(),
            parent_directory: String::new(),
            size,
            extension: "flac".to_owned(),
            bitrate: None,
            bit_depth: Some(16),
            sample_rate: Some(44_100),
            duration: Some(200.0),
            has_free_slot: true,
            upload_speed: 500_000,
            queue_length: 0,
        };
        let mb = 1024 * 1024_i64;
        let policy = DownloadPolicy {
            max_size_mb: 100,
            ignored_terms: vec!["vinyl".to_owned()],
            required_terms: vec!["web".to_owned()],
            ..DownloadPolicy::default()
        };
        let no_cooldown = HashSet::new();
        let req = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };

        // Ancestor share folder "Vinyl" must NOT trip ignored_terms; leaf "(WEB)"
        // satisfies required_terms; 30 MB fits inside the 100 MB cap.
        let clean = make(
            "clean",
            r"D:\Share\Vinyl\Artist\Album (WEB)\01 Alpha.flac",
            30 * mb,
        );
        let ignored_leaf = make(
            "ignored-leaf",
            r"D:\Share\Artist\Album (WEB) (Vinyl Rip)\01 Alpha.flac",
            30 * mb,
        );
        let ignored_file = make(
            "ignored-file",
            r"D:\Share\Artist\Album (WEB)\01 Alpha (Vinyl).flac",
            30 * mb,
        );
        // Ancestor share folder "WEB" must NOT satisfy required_terms when absent
        // from leaf folder and file basenames.
        let missing_req = make(
            "missing-req",
            r"D:\Share\WEB\Artist\Album (CD)\01 Alpha.flac",
            30 * mb,
        );
        let over_cap = make(
            "over-cap",
            r"D:\Share\Artist\Album (WEB)\01 Alpha.flac",
            150 * mb,
        );

        let all_hits = vec![
            over_cap.clone(),
            ignored_leaf.clone(),
            ignored_file.clone(),
            missing_req.clone(),
            clean.clone(),
        ];

        // Automatic picks exclude all refused folders and keep only the clean folder.
        let auto = rank_folders(&all_hits, req, &policy);
        let auto_peers: Vec<&str> = auto.iter().map(|pick| pick.username.as_str()).collect();
        assert_eq!(auto_peers, ["clean"]);

        // Manual listing keeps clean first and partitions refused folders to the end
        // with exact refusal codes.
        let listed = rank_listing(&all_hits, req, &policy);
        assert_eq!(listed[0].username, "clean");
        assert!(listed[0].refusals.is_empty());
        let refusal_map: HashMap<&str, Vec<CandidateRefusal>> = listed[1..]
            .iter()
            .map(|pick| (pick.username.as_str(), pick.refusals.clone()))
            .collect();
        assert_eq!(refusal_map["over-cap"], vec![CandidateRefusal::OverSizeCap]);
        assert_eq!(
            refusal_map["ignored-leaf"],
            vec![CandidateRefusal::IgnoredTerm]
        );
        assert_eq!(
            refusal_map["ignored-file"],
            vec![CandidateRefusal::IgnoredTerm]
        );
        assert_eq!(
            refusal_map["missing-req"],
            vec![CandidateRefusal::RequiredTermMissing]
        );

        // When only size-capped or term-refused folders exist, miss reports NothingAllowed.
        for only in [&over_cap, &ignored_leaf, &missing_req] {
            let SoulseekMiss::Nothing { reason, .. } = miss(
                std::slice::from_ref(only),
                req,
                &policy,
                Reason::NoSource,
                "none",
            ) else {
                panic!("expected miss");
            };
            assert_eq!(reason, Reason::NothingAllowed, "peer {}", only.username);
        }

        // u64::MAX max_size_mb does not overflow.
        let huge_cap = DownloadPolicy {
            max_size_mb: u64::MAX,
            ..DownloadPolicy::default()
        };
        let huge_picks = rank_folders(std::slice::from_ref(&over_cap), req, &huge_cap);
        assert_eq!(huge_picks.len(), 1);
        assert!(huge_picks[0].refusals.is_empty());
    }
}
