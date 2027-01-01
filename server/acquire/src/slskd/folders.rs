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
//! the release, unless it is a multi-track release holding nearly all of it
//! and little else. For a single track, a folder holding little of the album
//! is a lone-track share: it only ranks after every album folder.

mod pairing;

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use self::pairing::{FileFacts, TitleFit, assign};
use super::policy::{DownloadPolicy, search_tier};
use super::repository::SearchResult;
use crate::downloads::plan::{ExpectedTrack, TrackPosition};
use crate::edition::EditionMode;
use crate::landing::quality::{RecipeFit, worst};
use crate::landing::specs::{EditionMarkerSeverity, preflight_edition_marker};
use crate::search_jobs::candidates::CandidateRefusal;
use crate::settings::{has_ignored_term, missing_required_term};
use crate::usenet::policy::QualityTier;
use droppedneedle_library::matching::strings::{fold, strip_edition_words};
use droppedneedle_library::tags::{AudioFormat, format_for_extension};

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
    /// Wanted positions the request asked for (empty when whole album).
    pub wanted: Vec<TrackPosition>,
    /// Number of wanted positions requested (0 when none).
    pub wanted_total: usize,
    /// Wanted positions this folder pairs.
    pub wanted_matched: usize,
    /// The TrackPosition each kept file fills, parallel to `files`.
    pub file_positions: Vec<Option<TrackPosition>>,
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
    assign(&facts, tracklist, artist_name, album_title)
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
        );
        // Number and length alone fit some track of almost any other album.
        // When no pair's title agrees, a multi-track folder is the album under
        // other titles (another script, a translation) only if it holds all
        // but one in eight tracks and little else; a one-track release never
        // uses this fallback so unrelated songs or wrong mixes cannot fill it.
        let missing = request.tracklist.len() - assigned.len();
        let whole = request.tracklist.len() >= 2
            && missing <= request.tracklist.len() / 8
            && assigned.len() * 2 >= audio.len();
        if !whole && assigned.values().all(|(_, fit)| *fit == TitleFit::Conflict) {
            assigned.clear();
        }
        let mut hard_misses = 0usize;
        let mut soft_drifts = 0usize;
        let mut tight_misses = 0usize;
        let mut unknown = 0usize;
        let mut have_sum = 0.0_f64;
        let mut want_sum = 0.0_f64;
        for (track, (file, _)) in &assigned {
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
        .filter_map(|(track, (file, fit))| {
            let expected = &request.tracklist[*track];
            let wanted = request.wanted.is_empty()
                || request.wanted.iter().any(|position| {
                    expected.disc_number == i64::from(position.disc)
                        && expected.track_number == i64::from(position.track)
                });
            (wanted && *fit == TitleFit::Conflict).then_some((*track, *file))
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
    let wanted_total = if request.wanted.is_empty() {
        0
    } else {
        request.wanted.len()
    };
    let (to_fetch, file_positions): (Vec<SearchResult>, Vec<Option<TrackPosition>>) = if request
        .wanted
        .is_empty()
    {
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
            .map(|(file, _)| audio[*file].hit.filename.as_str())
            .collect();
        let kept: Vec<SearchResult> = files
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
            .collect();
        let positions = vec![None; kept.len()];
        (kept, positions)
    } else {
        // Some tracks of the album (a refill after a short landing, "get
        // missing tracks", or targeted Audio Health replacement): fetch
        // whichever of them this folder holds, paired with their positions.
        // Folders still rank on how much of the whole edition they hold,
        // so a complete album folder beats a few loose files.
        let mut wanted_hits: Vec<(SearchResult, TrackPosition)> = Vec::new();
        for position in request.wanted {
            let track = request.tracklist.iter().position(|track| {
                track.disc_number == i64::from(position.disc)
                    && track.track_number == i64::from(position.track)
            });
            let Some(track) = track else {
                if request.single_track {
                    return None;
                }
                continue;
            };
            let Some((file, _)) = assigned.get(&track) else {
                if request.single_track {
                    return None;
                }
                continue;
            };
            wanted_hits.push((audio[*file].hit.clone(), *position));
        }
        if request.single_track && wanted_hits.len() != request.wanted.len() {
            return None;
        }
        let positions: Vec<Option<TrackPosition>> = wanted_hits
            .iter()
            .map(|(_, position)| Some(*position))
            .collect();
        let kept: Vec<SearchResult> = wanted_hits.into_iter().map(|(hit, _)| hit).collect();
        (kept, positions)
    };
    if to_fetch.is_empty() {
        return None;
    }
    let wanted_matched = if wanted_total == 0 { 0 } else { to_fetch.len() };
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
            assigned.get(&0).map(|(idx, _)| &audio[*idx]),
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
        wanted: request.wanted.to_vec(),
        wanted_total,
        wanted_matched,
        file_positions,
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
    crate::folded_words(&cleaned)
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

#[cfg(test)]
#[path = "folders_tests.rs"]
mod tests;
