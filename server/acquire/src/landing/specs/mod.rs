//! Import specifications: the checks a landed download must pass.
//!
//! Lidarr's import decision engine is a list of specifications, each
//! answering accept or a reason. This is that list for the import side,
//! with typed reject codes and a disposition that decides what a
//! rejection means for failover, as pure functions over a [`Subject`]:
//!
//! - file checks run on what the probe read, before any lookup, cheapest
//!   and most decisive first: files present and whole on disk, audio
//!   present, a walk that finished, samples, wrong edition, wrong album,
//!   quality range, upgrade floor;
//! - match checks run on the closest release the matching engine found:
//!   a release found, ids that agree, a close album match, evidence of
//!   the artist for untagged files, files whose own artist agrees, files
//!   the release accounts for, the right track for a track download.
//!
//! Every check is recorded (accept, hold, or reject with its reason), so
//! the views can say why a download was held or failed over.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::Serialize;

use super::matching::MatchSummary;
use super::probe::Landing;
use crate::downloads::quarantine::QuarantineReason;
use crate::edition::EditionMode;
use crate::reason::Reason;
use droppedneedle_kernel::runtime_config::sections::{QualityRecipeEntry, recipe_for_range};
use droppedneedle_library::matching::score::{NAME_GATE, SAME_MASTER_SECS};
use droppedneedle_library::matching::strings::{basic_dist, fold, strip_edition_words};

mod artist_proof;
mod file_checks;
mod match_checks;
#[cfg(test)]
mod tests;

pub(crate) use self::artist_proof::has_unwanted_tribute_marker;
pub use self::artist_proof::{
    ArtistMismatchProof, ArtistProof, album_version, artist_mismatch_proof, artist_only_mismatch,
    artist_proof, checked_pairs,
};
pub(super) use self::artist_proof::{file_artist_tag, normalized_isrcs};
pub(crate) use self::file_checks::{EditionMarkerSeverity, preflight_edition_marker};
use self::file_checks::{
    FilesPresent, HasAudio, NotSample, QualityAllowed, RecipeListed, SizesMatch, UpgradeFloor,
    WalkFinished, WrongAlbum, WrongEdition,
};
pub(crate) use self::match_checks::words_within;
use self::match_checks::{
    ArtistEvidence, CloseAlbumMatch, CloseTrackMatch, FilesAccountedFor, IdsAgree,
    NotAlreadyImported, OwnArtist, PinnedEdition, ReleaseFound, RightTrack,
};
pub use self::match_checks::{artist_conflict, artist_conflicts};
/// Lowercase, folded words.
pub(super) use crate::folded_words;

/// What a rejection means for retry and failover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// This release can never pass: fail over to the next candidate.
    Permanent,
    /// It could pass later (files still settling, MusicBrainz down).
    Temporary,
    /// A service outage says nothing about the files and can outlast every
    /// wait: it never uses them up.
    Outage,
    /// Our side failed (mount, disk): never blame or blocklist the source.
    LocalFault,
}

/// One rejection: a machine code, what it means, and the blocklist reason
/// when the source itself is at fault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rejection {
    pub code: Reason,
    pub disposition: Disposition,
    #[serde(skip)]
    pub quarantine: Option<QuarantineReason>,
    pub detail: String,
}

/// One check's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// Passed; the note says what was left out along the way, if anything.
    Accept { note: Option<String> },
    /// Not confident enough to import: keep the files for a person.
    Hold { code: Reason, detail: String },
    /// Not importable.
    Reject(Rejection),
}

impl Verdict {
    fn accept() -> Self {
        Verdict::Accept { note: None }
    }

    fn note(text: String) -> Self {
        Verdict::Accept { note: Some(text) }
    }

    fn hold(code: Reason, detail: impl Into<String>) -> Self {
        Verdict::Hold {
            code,
            detail: detail.into(),
        }
    }

    fn reject(
        code: Reason,
        disposition: Disposition,
        quarantine: Option<QuarantineReason>,
        detail: impl Into<String>,
    ) -> Self {
        Verdict::Reject(Rejection {
            code,
            disposition,
            quarantine,
            detail: detail.into(),
        })
    }
}

/// One recorded check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub spec: &'static str,
    #[serde(flatten)]
    pub verdict: Verdict,
}

/// What the download was for.
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub artist_name: String,
    pub album_title: String,
    pub release_group_mbid: String,
    /// The pinned or preferred edition, when known.
    pub release_mbid: Option<String>,
    /// Whether `release_mbid` is a hard pin or only a preferred reference in the group.
    pub edition_mode: EditionMode,
    pub year: Option<i32>,
    /// A single-track download.
    pub is_track: bool,
    /// The requested recording, for a track download.
    pub recording_mbid: Option<String>,
    pub track_title: Option<String>,
    /// The task's origin (a `DispatchOrigin` as stored text).
    pub origin: String,
    /// For a track download: the person chose to take the song from its
    /// album, so the album's track stands for the requested recording
    /// when it is the right track.
    pub album_version: bool,
    /// For a track download whose file looks like its album's copy of the
    /// song ([`album_version`]): something other than the album tag shows
    /// it is (the file's own MusicBrainz tags, or MusicBrainz listing the
    /// song on an album of that name by the artist). Without it the file
    /// is a weak match and the next source is tried.
    pub album_copy_proven: bool,
    /// For a track download: the album release acquisition resolved the
    /// track to and the track's (disc, track) position on it.
    pub album_positions: Option<(String, Vec<crate::downloads::TrackPosition>)>,
    /// Byte sizes the client advertised, by the exact reported path.
    pub expected_sizes: HashMap<PathBuf, u64>,
    /// Files may still appear: a missing file is worth another pass.
    pub wait_for_files: bool,
    /// For "get missing tracks" of an edition: the (disc, position) tracks
    /// asked for. An owned track among them is replaced when the new file
    /// is strictly better, as an upgrade would.
    pub album_wanted: Vec<(u32, u32)>,
    /// The library copy the download was fetched for: its release is the
    /// one matched, the library's holdings are read from that copy only,
    /// and the files join it.
    pub planned_album: Option<crate::downloads::plan::PlannedAlbum>,
    /// A person confirmed this attempt's candidate outside the quality
    /// band: its files are kept whatever their quality.
    pub quality_waived: bool,
    /// A person explicitly picked this attempt (`task.picked_by_person &&
    /// attempt_pinned`), so a same-group edition mismatch holds for them
    /// instead of automatically rejecting.
    pub picked_by_person: bool,
    /// Whether `import_write_tags` is enabled in library settings for this
    /// landing (resolved fail-closed before matching).
    pub writes_tags: bool,
    /// Expected track count from the download plan when known.
    pub expected_track_count: Option<usize>,
    /// Expected track title when the download plan holds a single expected track.
    pub expected_single_title: Option<String>,
    /// Library tracks targeted by an Audio Health replacement plan.
    pub health_replace_ids: HashSet<String>,
}

impl Target {
    /// The library copy the download was fetched for, by album id.
    pub fn planned_album_id(&self) -> Option<&str> {
        self.planned_album
            .as_ref()
            .map(|planned| planned.album_id.as_str())
    }

    /// Whether this landing carries targeted Audio Health replacements.
    pub fn is_health_replace(&self) -> bool {
        !self.health_replace_ids.is_empty()
    }
}

/// The quality policy a landing is judged against.
#[derive(Debug, Clone)]
pub struct QualityPolicy {
    pub quality_min: String,
    pub quality_max: String,
    /// The saved recipe: what may be kept without a person.
    pub quality_recipe: Vec<QualityRecipeEntry>,
    /// For an upgrade: the tier the library holds, which the download
    /// must strictly beat.
    pub held_tier: Option<String>,
    /// True when the owned album has a corrupt FLAC MD5 or unmeasurable track,
    /// allowing an equal-tier clean copy to pass the upgrade floor.
    pub has_corrupt_owned: bool,
}

impl Default for QualityPolicy {
    fn default() -> Self {
        Self {
            quality_min: "low".to_owned(),
            quality_max: "lossless".to_owned(),
            quality_recipe: recipe_for_range("low", "lossless", &[]),
            held_tier: None,
            has_corrupt_owned: false,
        }
    }
}

/// Everything the checks read.
pub struct Subject<'a> {
    pub target: &'a Target,
    pub landing: &'a Landing,
    pub policy: &'a QualityPolicy,
    pub matched: Option<&'a MatchSummary>,
    /// AcoustID recordings heard in each paired file, by file index, when
    /// AcoustID was asked.
    pub heard: Option<&'a HashMap<String, Vec<String>>>,
}

/// One named specification.
pub trait ImportSpec: Send + Sync {
    fn name(&self) -> &'static str;
    fn check(&self, subject: &Subject<'_>) -> Verdict;
}

/// The file checks, in order.
pub fn file_specs() -> Vec<Box<dyn ImportSpec>> {
    vec![
        Box::new(FilesPresent),
        Box::new(SizesMatch),
        Box::new(HasAudio),
        Box::new(WalkFinished),
        Box::new(NotSample),
        Box::new(WrongEdition),
        Box::new(WrongAlbum),
        Box::new(QualityAllowed),
        Box::new(UpgradeFloor),
    ]
}

/// The match checks, in order.
pub fn match_specs() -> Vec<Box<dyn ImportSpec>> {
    vec![
        Box::new(ReleaseFound),
        Box::new(PinnedEdition),
        Box::new(IdsAgree),
        Box::new(CloseAlbumMatch),
        Box::new(ArtistEvidence),
        Box::new(OwnArtist),
        Box::new(CloseTrackMatch),
        Box::new(RecipeListed),
        Box::new(FilesAccountedFor),
        Box::new(RightTrack),
        Box::new(NotAlreadyImported),
    ]
}

/// Run a list of specs, recording every answer.
pub fn run(specs: &[Box<dyn ImportSpec>], subject: &Subject<'_>) -> Vec<Check> {
    specs
        .iter()
        .map(|spec| Check {
            spec: spec.name(),
            verdict: spec.check(subject),
        })
        .collect()
}

/// The first rejection, else the first hold.
pub fn worst(checks: &[Check]) -> Option<&Verdict> {
    checks
        .iter()
        .map(|check| &check.verdict)
        .find(|verdict| matches!(verdict, Verdict::Reject(_)))
        .or_else(|| {
            checks
                .iter()
                .map(|check| &check.verdict)
                .find(|verdict| matches!(verdict, Verdict::Hold { .. }))
        })
}

// ---------------------------------------------------------------------------
// Fingerprints.
// ---------------------------------------------------------------------------

/// For the ids our lookup returns: AcoustID
/// confidently heard recordings, none of them the expected one, and the
/// file's measured length is not within [`SAME_MASTER_SECS`] of the
/// expected track's. A measured length that agrees outranks a conflicting
/// fingerprint, and no answer never holds anything. Callers pass `None`
/// for a length the container only estimated (an MP3 with no frame
/// count), which can be off by far more than the margin.
///
/// That margin is how far a file's length may be off its track and still
/// vouch for it against a fingerprint that names another recording.
/// Copies of one master differ by a second or two (pregap, encoder
/// padding, MusicBrainz rounding to the second), while another recording
/// of a song is rarely within 3 s of it: a `max(15 s, 10%)` window lets
/// most same-length pop songs through whatever AcoustID heard.
pub fn fingerprint_disagrees(
    heard: &[String],
    expected_recording: &str,
    measured_seconds: Option<f64>,
    expected_seconds: Option<f64>,
) -> bool {
    if heard.is_empty() || expected_recording.is_empty() {
        return false;
    }
    if heard
        .iter()
        .any(|recording| recording.eq_ignore_ascii_case(expected_recording))
    {
        return false;
    }
    let length_agrees = match (measured_seconds, expected_seconds) {
        (Some(file), Some(expected)) if expected > 0.0 => {
            (file - expected).abs() <= SAME_MASTER_SECS
        }
        _ => false,
    };
    !length_agrees
}

// ---------------------------------------------------------------------------
// Text helpers.
// ---------------------------------------------------------------------------

/// Lowercase words, splitting on anything that is not a letter or digit
/// (underscores and dots included, so `Live_EP` and `Box.Set` read right).
pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether `phrase` (one or more words) appears as consecutive words.
fn has_phrase(text: &[String], phrase: &str) -> bool {
    let wanted: Vec<&str> = phrase.split(' ').collect();
    text.windows(wanted.len())
        .any(|window| window.iter().zip(&wanted).all(|(have, want)| have == want))
}

/// Words that never make an album title different.
const NOISE_WORDS: &[&str] = &[
    "the",
    "a",
    "an",
    "of",
    "and",
    "disc",
    "disk",
    "cd",
    "lp",
    "ep",
    "single",
    "vinyl",
    "web",
    "flac",
    "mp3",
    "remaster",
    "remastered",
    "edition",
    "deluxe",
    "expanded",
    "bonus",
    "version",
    "reissue",
    "anniversary",
    "special",
    "mono",
    "stereo",
    "hd",
    "hi",
    "res",
    "bit",
    "khz",
    "vol",
    "volume",
];

/// The words that make an album title itself: apostrophes inside words
/// dropped ("What's" is "whats"), edition suffixes, artist words, numbers
/// and noise removed, each word folded.
fn content_words(title: &str, artist_words: &[String]) -> Vec<String> {
    let title: String = title
        .chars()
        .filter(|ch| !matches!(ch, '\'' | '\u{2019}'))
        .collect();
    words(&strip_edition_words(&title))
        .into_iter()
        .filter(|word| !artist_words.contains(word))
        .filter(|word| !NOISE_WORDS.contains(&word.as_str()))
        .filter(|word| !word.chars().all(|ch| ch.is_ascii_digit()))
        .map(|word| fold(&word))
        .filter(|word| !word.is_empty())
        .collect()
}

/// Two content words are one word when equal, or when both have five
/// letters or more and are spelled within matching's name gate.
fn same_word(left: &str, right: &str) -> bool {
    left == right
        || (left.chars().count() >= 5
            && right.chars().count() >= 5
            && basic_dist(left, right) <= NAME_GATE)
}
