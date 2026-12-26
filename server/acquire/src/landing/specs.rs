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

use super::matching::{
    FoundRelease, MatchState, MatchSummary, SiblingCheck, SingleFromParent, album_tag,
    file_name_parts, is_various,
};
use super::probe::{LandedFile, Landing};
use super::quality::{RecipeFit, names_format, recipe_fit};
use crate::downloads::quarantine::QuarantineReason;
use crate::edition::EditionMode;
use crate::reason::Reason;
use droppedneedle_kernel::runtime_config::sections::{QualityRecipeEntry, recipe_for_range};
use droppedneedle_library::matching::decide::{ACCEPT_ALBUM, ACCEPT_TRACK};
use droppedneedle_library::matching::model::credit_text;
use droppedneedle_library::matching::score::{
    LENGTH_GRACE_SECS, LIBRARY_EXCLUDED, NAME_GATE, SAME_MASTER_SECS, Support, TrackPair,
};
use droppedneedle_library::matching::strings::{
    artist_dist, artist_subset, basic_dist, fold, isrc_key, string_dist, strip_edition_words,
};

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
}

impl Target {
    /// The library copy the download was fetched for, by album id.
    pub fn planned_album_id(&self) -> Option<&str> {
        self.planned_album
            .as_ref()
            .map(|planned| planned.album_id.as_str())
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
}

impl Default for QualityPolicy {
    fn default() -> Self {
        Self {
            quality_min: "low".to_owned(),
            quality_max: "lossless".to_owned(),
            quality_recipe: recipe_for_range("low", "lossless", &[]),
            held_tier: None,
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
// File checks.
// ---------------------------------------------------------------------------

/// The client said files landed; something must be there (a local
/// fault: the peer delivered).
struct FilesPresent;

impl ImportSpec for FilesPresent {
    fn name(&self) -> &'static str {
        "files_present"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let landing = subject.landing;
        let patient = subject.target.wait_for_files;
        if landing.nothing_found() {
            return Verdict::reject(
                Reason::FilesMissing,
                if patient {
                    Disposition::Temporary
                } else {
                    Disposition::LocalFault
                },
                None,
                "downloaded files not found on the downloads mount",
            );
        }
        if !landing.missing.is_empty() {
            if patient {
                return Verdict::reject(
                    Reason::FilesMissing,
                    Disposition::Temporary,
                    None,
                    format!(
                        "{} reported file(s) not on the mount yet",
                        landing.missing.len()
                    ),
                );
            }
            return Verdict::note(format!(
                "{} reported file(s) not found",
                landing.missing.len()
            ));
        }
        Verdict::accept()
    }
}

/// Each file holds the bytes the client advertised:
/// a short file is a partial write or a stale copy on our side, so it is
/// a local fault that never blocklists the peer.
struct SizesMatch;

impl ImportSpec for SizesMatch {
    fn name(&self) -> &'static str {
        "sizes_match"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let sizes = &subject.target.expected_sizes;
        if sizes.is_empty() {
            return Verdict::accept();
        }
        let wrong = subject.landing.audio.iter().find(|file| {
            sizes
                .get(&file.path)
                .is_some_and(|expected| *expected != file.size_bytes)
        });
        match wrong {
            Some(file) => Verdict::reject(
                Reason::SizeMismatch,
                Disposition::LocalFault,
                None,
                format!(
                    "{} has {} bytes on disk, not the {} advertised",
                    file.file_name(),
                    file.size_bytes,
                    sizes.get(&file.path).copied().unwrap_or_default()
                ),
            ),
            None => Verdict::accept(),
        }
    }
}

/// The probe stops at a few thousand files; a landing that big is not one
/// album. It is a local fault: the decision is recorded and the files stay
/// where they are for a person (never copied into the held area), and the
/// source is not blocklisted.
struct WalkFinished;

impl ImportSpec for WalkFinished {
    fn name(&self) -> &'static str {
        "walk_finished"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        if subject.landing.truncated {
            return Verdict::reject(
                Reason::TooManyFiles,
                Disposition::LocalFault,
                None,
                "the download holds more files than one release can; left in place for review",
            );
        }
        Verdict::accept()
    }
}

/// At least one readable audio track. Unreadable audio is corrupt and
/// blocklists the source when nothing else is usable.
struct HasAudio;

impl ImportSpec for HasAudio {
    fn name(&self) -> &'static str {
        "has_audio"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let landing = subject.landing;
        if landing.audio.is_empty() {
            if !landing.unreadable.is_empty() {
                return Verdict::reject(
                    Reason::Corrupt,
                    Disposition::Permanent,
                    Some(QuarantineReason::Corrupt),
                    "no audio file could be read",
                );
            }
            if landing.nothing_found() {
                return Verdict::accept();
            }
            return Verdict::reject(
                Reason::NoAudio,
                Disposition::Permanent,
                Some(QuarantineReason::VerifyFailed),
                "the download holds no audio tracks",
            );
        }
        if !landing.unreadable.is_empty() {
            return Verdict::note(format!(
                "{} unreadable file(s) left out",
                landing.unreadable.len()
            ));
        }
        Verdict::accept()
    }
}

/// Sample clips are never tracks (Lidarr `NotSample`); a download of
/// nothing but samples is not the album.
struct NotSample;

impl ImportSpec for NotSample {
    fn name(&self) -> &'static str {
        "not_sample"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let samples = subject.landing.samples.len();
        if samples == 0 {
            return Verdict::accept();
        }
        if subject.landing.audio.is_empty() && subject.landing.unreadable.is_empty() {
            return Verdict::reject(
                Reason::Sample,
                Disposition::Permanent,
                Some(QuarantineReason::VerifyFailed),
                "the download is a sample, not the release",
            );
        }
        Verdict::note(format!("{samples} sample file(s) left out"))
    }
}

/// Severity of a product/edition marker found in a candidate folder or release
/// name before download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditionMarkerSeverity {
    /// Unambiguously a different product than a studio album: excluded from
    /// automatic picks and demoted to Possible in manual listings.
    Hard(&'static str),
    /// Common on valid studio reissues and deluxe folders ("Definitive Edition",
    /// "Bonus Demos", "Collection", "Box Set"): demoted below unmarked folders
    /// without hard-rejecting studio copies.
    Soft(&'static str),
}

const PREFLIGHT_HARD_MARKERS: &[&str] = &[
    "live",
    "bootleg",
    "discography",
    "discographie",
    "anthology",
    "compilation",
    "greatest hits",
    "best of",
    "karaoke",
    "tribute",
    "instrumental",
    "a cappella",
    "acappella",
    "acapella",
    "outtake",
    "outtakes",
    "rehearsal",
    "rehearsals",
    "complete recordings",
    "complete works",
    "complete albums",
    "complete studio recordings",
];

const PREFLIGHT_SOFT_MARKERS: &[&str] = &[
    "definitive",
    "collection",
    "box set",
    "boxset",
    "demo",
    "demos",
];

/// Classify a candidate's leaf folder or release name for edition markers that
/// are absent from the requested artist and album title.
pub(crate) fn preflight_edition_marker(
    candidate_text: &str,
    target_artist: &str,
    target_album: &str,
) -> Option<EditionMarkerSeverity> {
    let text = words(candidate_text);
    if text.is_empty() {
        return None;
    }
    let wanted = words(&format!("{target_album} {target_artist}"));
    if let Some(&marker) = PREFLIGHT_HARD_MARKERS
        .iter()
        .find(|marker| has_phrase(&text, marker) && !has_phrase(&wanted, marker))
    {
        return Some(EditionMarkerSeverity::Hard(marker));
    }
    if let Some(&marker) = PREFLIGHT_SOFT_MARKERS
        .iter()
        .find(|marker| has_phrase(&text, marker) && !has_phrase(&wanted, marker))
    {
        return Some(EditionMarkerSeverity::Soft(marker));
    }
    None
}

/// Product markers that mean a different release than a studio album.
/// Remasters and deluxe editions are the same album.
const EDITION_MARKERS: &[&str] = &[
    "live",
    "bootleg",
    "box set",
    "boxset",
    "discography",
    "discographie",
    "anthology",
    "compilation",
    "collection",
    "definitive",
    "greatest hits",
    "best of",
    "karaoke",
    "tribute",
    "instrumental",
    "a cappella",
    "acappella",
    "acapella",
    "outtake",
    "outtakes",
    "rehearsal",
    "rehearsals",
    "complete recordings",
    "complete works",
    "complete albums",
    "complete studio recordings",
];

/// The files' album tags (or, untagged, their folder) name a different
/// product than the requested album: live, bootleg, box set and the like.
/// Judged by most files, so one odd tag does not sink an album.
struct WrongEdition;

impl ImportSpec for WrongEdition {
    fn name(&self) -> &'static str {
        "wrong_edition"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let target = subject.target;
        let wanted = words(&format!("{} {}", target.album_title, target.artist_name));
        let audio = &subject.landing.audio;
        if audio.is_empty() {
            return Verdict::accept();
        }
        let mut marked = 0;
        let mut seen: Option<&'static str> = None;
        for file in audio {
            // The album tag when there is one: a peer's folder layout
            // ("Artist/Discography/...") says nothing about the files.
            let text = if album_tag(file).is_empty() {
                file.path
                    .parent()
                    .and_then(|dir| dir.file_name())
                    .map(|name| words(&name.to_string_lossy()))
                    .unwrap_or_default()
            } else {
                words(album_tag(file))
            };
            if let Some(marker) = EDITION_MARKERS
                .iter()
                .find(|marker| has_phrase(&text, marker) && !has_phrase(&wanted, marker))
            {
                marked += 1;
                seen.get_or_insert(marker);
            }
        }
        if marked * 2 > audio.len() {
            return Verdict::reject(
                Reason::WrongEdition,
                Disposition::Permanent,
                Some(QuarantineReason::VerifyFailed),
                format!(
                    "edition marker '{}' is not in the requested album",
                    seen.unwrap_or_default()
                ),
            );
        }
        Verdict::accept()
    }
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

/// Tokens that identify a numbered or named sequel (extracted after edition/disc
/// markers are stripped, before `content_words` removes digits and noise words).
const SEQUEL_MARKERS: &[&str] = &[
    "ii", "iii", "iv", "v", "vi", "2", "3", "4", "vol", "volume", "part", "pt",
];

fn sequel_markers(title: &str) -> Vec<&'static str> {
    words(&strip_edition_words(title))
        .into_iter()
        .filter_map(|word| match word.as_str() {
            "vol" | "volume" => Some("vol"),
            "part" | "pt" => Some("part"),
            other => SEQUEL_MARKERS.iter().copied().find(|&m| m == other),
        })
        .collect()
}

/// Phase 1 bypass for a 1-track single album download whose single file comes
/// from the artist's non-compilation parent album or EP: lets Phase 2 load the
/// MusicBrainz release and enforce `release.tracks.len() == 1` + recording/ISRC/
/// AcoustID/length proof.
fn single_from_parent_phase1_bypass(target: &Target, file: &LandedFile) -> bool {
    let file_artist = file_artist_tag(file);
    if file.tag.compilation || is_various(file_artist) || is_various(&file.tag.artist) {
        return false;
    }
    if file_artist.is_empty() || target.artist_name.trim().is_empty() {
        return false;
    }
    let title = match file.tag.title.trim() {
        "" => file_name_parts(file).2,
        tagged => tagged.to_owned(),
    };
    let want_title = target
        .expected_single_title
        .as_deref()
        .unwrap_or(&target.album_title);
    if title.trim().is_empty()
        || string_dist(
            &strip_edition_words(&title),
            &strip_edition_words(want_title),
        ) > NAME_GATE
    {
        return false;
    }
    let target_artist_words = folded_words(&target.artist_name);
    let has_tribute = has_unwanted_tribute_marker(file_artist, &target_artist_words)
        || has_unwanted_tribute_marker(&file.tag.artist, &target_artist_words)
        || file
            .tag
            .album_artist
            .as_deref()
            .is_some_and(|aa| has_unwanted_tribute_marker(aa, &target_artist_words));
    if has_tribute {
        return false;
    }
    artist_dist(file_artist, &target.artist_name) <= NAME_GATE
        || words_within(file_artist, &target.artist_name)
        || artist_subset(file_artist, &target.artist_name)
}

/// Most tagged files name another album by the same artist: their album
/// titles carry a word the requested title does not. A word of five
/// letters or more spelled close to one of the requested title's
/// ("Rumors" for "Rumours") is not another word; shorter words and
/// numerals must match exactly, so "II" is not "I". A file tagged with the
/// requested release group is never a different album. Untagged files
/// never count, so an untagged rip falls through to matching.
struct WrongAlbum;

impl ImportSpec for WrongAlbum {
    fn name(&self) -> &'static str {
        "wrong_album"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let target = subject.target;
        if target.is_track || target.album_title.trim().is_empty() {
            return Verdict::accept();
        }
        if subject.landing.audio.len() == 1
            && target.expected_track_count.is_none_or(|n| n == 1)
            && single_from_parent_phase1_bypass(target, &subject.landing.audio[0])
        {
            return Verdict::accept();
        }
        let artist_words = words(&target.artist_name);
        let wanted = content_words(&target.album_title, &artist_words);
        let target_sequels = sequel_markers(&target.album_title);
        let tagged: Vec<_> = subject
            .landing
            .audio
            .iter()
            .filter(|file| !album_tag(file).is_empty())
            .collect();
        if tagged.is_empty() {
            return Verdict::accept();
        }
        let wrong = tagged
            .iter()
            .filter(|file| {
                let own_group = file
                    .tag
                    .musicbrainz_release_group_id
                    .as_deref()
                    .is_some_and(|group| {
                        !target.release_group_mbid.is_empty()
                            && group
                                .trim()
                                .eq_ignore_ascii_case(&target.release_group_mbid)
                    });
                if own_group {
                    return false;
                }
                let artist = file
                    .tag
                    .album_artist
                    .as_deref()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or(&file.tag.artist);
                let same_artist = artist.trim().is_empty()
                    || words(artist).iter().any(|word| artist_words.contains(word));
                let file_sequels = sequel_markers(album_tag(file));
                let sequel_differs = file_sequels != target_sequels;
                let album_words = content_words(album_tag(file), &artist_words);
                let title_differs = if wanted.is_empty() {
                    !album_words.is_empty()
                } else {
                    !album_words.is_empty()
                        && album_words
                            .iter()
                            .all(|w| !wanted.iter().any(|want| same_word(w, want)))
                };
                same_artist && (sequel_differs || title_differs)
            })
            .count();
        if wrong * 2 > tagged.len() {
            return Verdict::reject(
                Reason::WrongAlbum,
                Disposition::Permanent,
                Some(QuarantineReason::VerifyFailed),
                format!(
                    "the files' tags name a different album than '{}'",
                    target.album_title
                ),
            );
        }
        Verdict::accept()
    }
}

/// The files in a format the recipe lists must sit inside its band, unless a
/// person confirmed the candidate this attempt fetched outside it. The
/// release is blocklisted, since the same files measure the same again;
/// retrying the album by hand lifts that, for a wider range. Files in other
/// formats are judged once matching says which are the album's
/// ([`RecipeListed`]).
struct QualityAllowed;

impl ImportSpec for QualityAllowed {
    fn name(&self) -> &'static str {
        "quality_allowed"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let policy = subject.policy;
        let listed = subject
            .landing
            .audio
            .iter()
            .filter(|file| names_format(&policy.quality_recipe, file.format.as_str()))
            .map(|file| file.tier());
        let Some(tier) = super::quality::worst(listed) else {
            return Verdict::accept();
        };
        if subject.target.quality_waived
            || super::quality::in_range(tier, &policy.quality_min, &policy.quality_max)
        {
            return Verdict::accept();
        }
        Verdict::reject(
            Reason::QualityRejected,
            Disposition::Permanent,
            Some(QuarantineReason::VerifyFailed),
            format!(
                "files are {tier}, outside {} to {}",
                policy.quality_min, policy.quality_max
            ),
        )
    }
}

/// Every file that is one of the release's tracks must be what the quality
/// recipe lists, unless a person confirmed the candidate this attempt
/// fetched outside it. A file that pairs with no track is left out as an
/// extra, whatever it is. Otherwise the download is held for a person, and
/// the release is blocklisted so the next source is tried.
struct RecipeListed;

impl ImportSpec for RecipeListed {
    fn name(&self) -> &'static str {
        "recipe_listed"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        if subject.target.quality_waived {
            return Verdict::accept();
        }
        let Some(found) = subject.matched.and_then(MatchSummary::best) else {
            return Verdict::accept();
        };
        let recipe = &subject.policy.quality_recipe;
        let requested = subject
            .target
            .is_track
            .then(|| found.requested_pair(subject.target).map(|pair| pair.local));
        for pair in &found.scored.pairs {
            if requested.is_some_and(|wanted| wanted != Some(pair.local)) {
                continue;
            }
            let Some(file) = subject.landing.audio.get(pair.local) else {
                continue;
            };
            let format = file.format.as_str();
            if !names_format(recipe, format) {
                return Verdict::hold(
                    Reason::FormatNotListed,
                    format!("{} isn't in your quality settings", format.to_uppercase()),
                );
            }
            let fit = recipe_fit(
                recipe,
                format,
                file.header
                    .bitrate_kbps
                    .and_then(|rate| i32::try_from(rate).ok()),
                file.header.bit_depth.map(i32::from),
                file.header
                    .sample_rate
                    .and_then(|rate| i32::try_from(rate).ok()),
            );
            if fit == RecipeFit::Outside {
                return Verdict::hold(
                    Reason::FormatNotListed,
                    format!(
                        "{} at this quality isn't in your quality settings",
                        format.to_uppercase()
                    ),
                );
            }
        }
        Verdict::accept()
    }
}

/// An upgrade must strictly beat what the library holds; equal
/// or worse is never an upgrade.
struct UpgradeFloor;

impl ImportSpec for UpgradeFloor {
    fn name(&self) -> &'static str {
        "upgrade_floor"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        if subject.target.origin != "upgrade" {
            return Verdict::accept();
        }
        let (Some(held), Some(tier)) = (
            subject.policy.held_tier.as_deref(),
            super::quality::worst(subject.landing.audio.iter().map(|f| f.tier())),
        ) else {
            return Verdict::accept();
        };
        if super::quality::beats(tier, held) {
            return Verdict::accept();
        }
        Verdict::reject(
            Reason::NotAnUpgrade,
            Disposition::Permanent,
            None,
            format!("files are {tier}, which does not beat the held {held}"),
        )
    }
}

// ---------------------------------------------------------------------------
// Match checks.
// ---------------------------------------------------------------------------

/// A release of the requested group must be found to check against.
struct ReleaseFound;

impl ImportSpec for ReleaseFound {
    fn name(&self) -> &'static str {
        "release_found"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        match subject.matched.map(|matched| &matched.state) {
            None | Some(MatchState::Matched) | Some(MatchState::Contradictory) => Verdict::accept(),
            Some(MatchState::NoCandidate) => Verdict::hold(
                Reason::NoRelease,
                "MusicBrainz has no release of the requested album to check the files against",
            ),
            Some(MatchState::Unavailable(detail)) => Verdict::reject(
                Reason::MusicbrainzUnavailable,
                Disposition::Temporary,
                None,
                format!("MusicBrainz could not be reached: {detail}"),
            ),
        }
    }
}

/// With a pinned edition, files whose own tags name another release are
/// another edition: rejected, so the next source is tried. Untagged files
/// are judged by the pinned tracklist alone, and so is a song's file from
/// another edition of its album, which the accept notes
/// ([`super::matching::MatchSummary::set_aside`]). A preferred edition
/// takes any release of its group; files tagged as another group's
/// release are another album.
struct PinnedEdition;

impl ImportSpec for PinnedEdition {
    fn name(&self) -> &'static str {
        "pinned_edition"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        if matches!(
            subject.matched.map(|matched| &matched.state),
            Some(MatchState::Unavailable(_))
        ) {
            return Verdict::accept();
        }
        if let Some(single) = subject
            .matched
            .and_then(|matched| matched.single_from_parent.as_ref())
        {
            return match single {
                SingleFromParent::Retag { parent_album, .. } => Verdict::note(format!(
                    "taken from '{parent_album}' and tagged as this single"
                )),
                SingleFromParent::NeedsHearing { .. } => Verdict::accept(),
                SingleFromParent::ReadOnlyTags { parent_album } => Verdict::hold(
                    Reason::AlbumVersionOnly,
                    format!(
                        "file is tagged as '{parent_album}' and tag writing is off or format is not writable, so it cannot be retagged as this single"
                    ),
                ),
            };
        }
        let Some(pin) = subject.target.release_mbid.as_deref() else {
            return Verdict::accept();
        };
        if subject.target.edition_mode == EditionMode::AnyOfGroup {
            if let Some(other) = subject
                .matched
                .and_then(|matched| matched.other_album.as_deref())
            {
                return Verdict::reject(
                    Reason::WrongAlbum,
                    Disposition::Permanent,
                    Some(QuarantineReason::VerifyFailed),
                    format!(
                        "the files are tagged as release {other}, which belongs to another album"
                    ),
                );
            }
            if !subject.target.release_group_mbid.is_empty()
                && let Some(found) = subject.matched.and_then(MatchSummary::best)
                && !found.release.release_group_id.is_empty()
            {
                let in_expected_group = found
                    .release
                    .release_group_id
                    .eq_ignore_ascii_case(&subject.target.release_group_mbid)
                    || subject
                        .matched
                        .and_then(|matched| matched.preferred_group.as_deref())
                        .filter(|group| !group.is_empty())
                        .is_some_and(|group| {
                            found.release.release_group_id.eq_ignore_ascii_case(group)
                        });
                if !in_expected_group {
                    return Verdict::reject(
                        Reason::WrongAlbum,
                        Disposition::Permanent,
                        Some(QuarantineReason::VerifyFailed),
                        format!(
                            "matched release {} belongs to another album",
                            found.release.id
                        ),
                    );
                }
            }
            return Verdict::accept();
        }
        if let Some(other) = subject
            .matched
            .and_then(|matched| matched.other_album.as_deref())
        {
            return Verdict::reject(
                Reason::WrongAlbum,
                Disposition::Permanent,
                Some(QuarantineReason::VerifyFailed),
                format!("the files are tagged as release {other}, which belongs to another album"),
            );
        }
        if let Some(sibling) = subject.matched.map(|matched| &matched.sibling_check) {
            match sibling {
                SiblingCheck::EquivalentRetag { source_release_id } => {
                    return Verdict::note(format!(
                        "accepted equivalent pressing {source_release_id} and retagged to pinned edition"
                    ));
                }
                SiblingCheck::EquivalentReadOnlyTags { source_release_id } => {
                    return Verdict::hold(
                        Reason::NotChosenEdition,
                        format!(
                            "matches pinned edition tracks, but tag writing is off or format is not writable, so pressing {source_release_id} tags would remain on disk"
                        ),
                    );
                }
                SiblingCheck::TracklistDiffers { source_release_id } => {
                    let detail = format!(
                        "the files are tagged as release {source_release_id}, whose tracklist or recordings differ from the pinned edition {pin}"
                    );
                    if subject.target.picked_by_person {
                        return Verdict::hold(Reason::NotChosenEdition, detail);
                    }
                    return Verdict::reject(
                        Reason::NotPinnedEdition,
                        Disposition::Permanent,
                        None,
                        detail,
                    );
                }
                SiblingCheck::None => {}
            }
        }
        let pinned = subject
            .matched
            .and_then(|matched| matched.best())
            .map(|found| &found.release);
        let is_pin = |id: &str| match pinned {
            Some(release) => release.answers_to(id),
            None => id.eq_ignore_ascii_case(pin),
        };
        // The album copy of a single the person chose to take from its
        // album names the album's release, not another edition.
        let album_copy = |index: &usize| {
            subject.matched.is_some_and(|matched| {
                matched.album_copies.contains_key(index) || matched.set_aside.contains_key(index)
            })
        };
        let tagged: Vec<&str> = subject
            .landing
            .audio
            .iter()
            .enumerate()
            .filter(|(index, _)| !album_copy(index))
            .filter_map(|(_, file)| file.tag.musicbrainz_release_id.as_deref())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .collect();
        let other: Vec<&str> = tagged.iter().copied().filter(|id| !is_pin(id)).collect();
        if !tagged.is_empty() && other.len() * 2 > tagged.len() {
            let detail = format!(
                "the files are tagged as release {}, not the pinned edition {pin}",
                other[0]
            );
            if subject.target.picked_by_person {
                return Verdict::hold(Reason::NotChosenEdition, detail);
            }
            return Verdict::reject(
                Reason::NotPinnedEdition,
                Disposition::Permanent,
                None,
                detail,
            );
        }
        let set_aside = subject
            .matched
            .and_then(|matched| matched.set_aside.values().min());
        match set_aside {
            Some(release) => Verdict::note(format!(
                "the song is taken from release {release}, another edition of the album"
            )),
            None => Verdict::accept(),
        }
    }
}

/// The files' own MusicBrainz ids must not contradict every
/// candidate.
struct IdsAgree;

impl ImportSpec for IdsAgree {
    fn name(&self) -> &'static str {
        "ids_agree"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        match subject.matched {
            // Files of another edition taken for a song: what contradicts
            // the pinned release is that edition, refused as one.
            Some(matched)
                if matched.state == MatchState::Contradictory
                    && subject.target.is_track
                    && !matched.set_aside.is_empty() =>
            {
                Verdict::reject(
                    Reason::NotPinnedEdition,
                    Disposition::Permanent,
                    Some(QuarantineReason::VerifyFailed),
                    "the files' MusicBrainz ids name recordings the pinned edition lacks",
                )
            }
            Some(matched) if matched.state == MatchState::Contradictory => Verdict::hold(
                Reason::TagMismatch,
                "the files' MusicBrainz ids name a different release",
            ),
            _ => Verdict::accept(),
        }
    }
}

/// Lidarr's `CloseAlbumMatch`: the album as a whole must be close, and
/// its title and artist must agree with the release. A single found only
/// as its album's track, shown to be that album's copy, is held with its
/// own reason, and passes once the person chose to take it from the
/// album.
struct CloseAlbumMatch;

impl ImportSpec for CloseAlbumMatch {
    fn name(&self) -> &'static str {
        "close_album_match"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let Some(found) = subject.matched.and_then(MatchSummary::best) else {
            return Verdict::accept();
        };
        if found.scored.pairs.is_empty() {
            return Verdict::hold(
                Reason::WeakMatch,
                "no file pairs with a track of the release",
            );
        }
        if let Some(SingleFromParent::NeedsHearing { parent_album, .. }) = subject
            .matched
            .and_then(|matched| matched.single_from_parent.as_ref())
        {
            let Some(heard) = subject.heard else {
                return Verdict::hold(
                    Reason::WeakMatch,
                    "waiting for AcoustID confirmation of single track from parent album",
                );
            };
            let confirmed = found
                .release
                .tracks
                .first()
                .filter(|track| !track.recording_id.is_empty())
                .is_some_and(|track| {
                    heard.get("0").is_some_and(|recordings| {
                        recordings
                            .iter()
                            .any(|recording| recording.eq_ignore_ascii_case(&track.recording_id))
                    })
                });
            if confirmed {
                return Verdict::note(format!(
                    "AcoustID confirmed '{parent_album}' track as this single"
                ));
            }
            return Verdict::hold(
                Reason::AlbumVersionOnly,
                format!("AcoustID did not confirm '{parent_album}' track as this single"),
            );
        }
        let distance = found.scored.library_distance();
        let weak = if !found.scored.names_agree {
            "the album title or artist does not agree with the release".to_owned()
        } else if distance > ACCEPT_ALBUM {
            format!("album distance {distance:.2} is above {ACCEPT_ALBUM:.2}")
        } else {
            return Verdict::accept();
        };
        // A single whose only copy is its album's track waits for the
        // person, who can choose to take it from the album. An album tag
        // alone ("Singles 2020") does not show that: the next source is
        // tried.
        if let Some(album) = album_version(subject.target, subject.landing, found) {
            if subject.target.album_version {
                return Verdict::note(format!("the track from '{album}', taken as this song"));
            }
            if subject.target.album_copy_proven {
                return Verdict::hold(
                    Reason::AlbumVersionOnly,
                    format!("the only copy found is the track on '{album}'"),
                );
            }
        }
        if let Some(proof) =
            artist_mismatch_proof(subject.target, subject.landing, found, subject.heard)
        {
            return Verdict::note(proof.note().to_owned());
        }
        Verdict::hold(Reason::WeakMatch, weak)
    }
}

/// Words in an artist tag that mark a tribute, cover, or karaoke release
/// when absent from the release's own artist credit.
const TRIBUTE_MARKERS: &[&str] = &["tribute", "karaoke", "cover", "covers"];

/// What confirmed a download whose artist tag disagreed with the release's
/// artist credit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtistMismatchProof {
    /// The files' ISRCs matched the release's tracks.
    Isrc,
    /// AcoustID heard the release's recordings.
    Audio,
}

impl ArtistMismatchProof {
    fn note(self) -> &'static str {
        match self {
            ArtistMismatchProof::Isrc => {
                "artist tag differed from the release credit, confirmed by ISRC"
            }
            ArtistMismatchProof::Audio => {
                "artist tag differed from the release credit, confirmed by AcoustID"
            }
        }
    }
}

/// The paired tracks that count toward artist-mismatch checks and proofs.
/// For a track download, only the requested track's pair counts so extra
/// files in the folder can never vouch for an unverified track. For an
/// album download, only close, non-conflicting pairs count toward quorum.
pub fn checked_pairs<'a>(
    target: &Target,
    landing: &Landing,
    found: &'a FoundRelease,
) -> Vec<&'a TrackPair> {
    let conflicts = artist_conflicts(target, landing, found);
    if target.is_track {
        return found
            .requested_pair(target)
            .filter(|pair| pair.distance <= ACCEPT_TRACK && !conflicts.contains(&pair.local))
            .into_iter()
            .collect();
    }
    found
        .scored
        .pairs
        .iter()
        .filter(|pair| pair.distance <= ACCEPT_TRACK && !conflicts.contains(&pair.local))
        .collect()
}

struct ArtistMismatch<'a> {
    tagged_artist: String,
    release_artist: String,
    checked: Vec<&'a TrackPair>,
}

/// Whether a failed [`CloseAlbumMatch`] failed only because the checked files'
/// artist tag disagrees with the release's artist credit, with a matching
/// album title, no tribute/cover/karaoke marker, and distance within
/// [`ACCEPT_ALBUM`] once the artist penalty share is removed.
pub fn artist_only_mismatch(target: &Target, landing: &Landing, found: &FoundRelease) -> bool {
    artist_mismatch(target, landing, found).is_some()
}

/// Evidence confirming an artist-only mismatch: first ISRC tags (zero
/// network calls), else AcoustID recordings in `heard` (strict majority).
pub fn artist_mismatch_proof(
    target: &Target,
    landing: &Landing,
    found: &FoundRelease,
    heard: Option<&HashMap<String, Vec<String>>>,
) -> Option<ArtistMismatchProof> {
    let mismatch = artist_mismatch(target, landing, found)?;
    if isrc_confirms(&mismatch, landing, found) {
        return Some(ArtistMismatchProof::Isrc);
    }
    let heard = heard?;
    let (answered, agreed) =
        mismatch
            .checked
            .iter()
            .fold((0usize, 0usize), |(answered, agreed), pair| {
                match heard.get(&pair.local.to_string()) {
                    Some(recordings) if !recordings.is_empty() => {
                        let wanted = found
                            .release
                            .tracks
                            .get(pair.track)
                            .map(|track| track.recording_id.as_str())
                            .unwrap_or_default();
                        let same = !wanted.is_empty()
                            && recordings
                                .iter()
                                .any(|recording| recording.eq_ignore_ascii_case(wanted));
                        (answered + 1, agreed + usize::from(same))
                    }
                    _ => (answered, agreed),
                }
            });
    (agreed > 0 && agreed * 2 > answered).then_some(ArtistMismatchProof::Audio)
}

fn artist_mismatch<'a>(
    target: &Target,
    landing: &Landing,
    found: &'a FoundRelease,
) -> Option<ArtistMismatch<'a>> {
    if found.scored.names_agree && found.scored.library_distance() <= ACCEPT_ALBUM {
        return None;
    }
    let checked = checked_pairs(target, landing, found);
    if checked.is_empty() {
        return None;
    }
    let is_compilation = landing.audio.iter().any(|file| file.tag.compilation);
    if is_compilation || found.release.is_various_artists() {
        return None;
    }
    let release_artist = found.release.artist_text();
    if release_artist.trim().is_empty() {
        return None;
    }
    let tagged_artist = most_common(
        checked
            .iter()
            .filter_map(|pair| landing.audio.get(pair.local))
            .map(file_artist_tag),
    )?;
    if artist_dist(&tagged_artist, &release_artist) <= NAME_GATE {
        return None;
    }
    let release_artist_words = folded_words(&release_artist);
    let has_tribute =
        has_unwanted_tribute_marker(&tagged_artist, &release_artist_words)
            || checked.iter().any(|pair| {
                landing.audio.get(pair.local).is_some_and(|file| {
                    has_unwanted_tribute_marker(&file.tag.artist, &release_artist_words)
                        || file.tag.album_artist.as_deref().is_some_and(|aa| {
                            has_unwanted_tribute_marker(aa, &release_artist_words)
                        })
                })
            });
    if has_tribute {
        return None;
    }
    let album_agrees = if target.is_track {
        let file = landing.audio.get(checked[0].local)?;
        let album = album_tag(file);
        album.is_empty()
            || string_dist(
                &strip_edition_words(album),
                &strip_edition_words(&found.release.title),
            ) <= NAME_GATE
    } else {
        let local_title = most_common(landing.audio.iter().map(album_tag))
            .unwrap_or_else(|| target.album_title.clone());
        string_dist(
            &strip_edition_words(&local_title),
            &strip_edition_words(&found.release.title),
        ) <= NAME_GATE
    };
    if !album_agrees {
        return None;
    }
    let artist_share = found
        .scored
        .distance
        .shares_excluding(LIBRARY_EXCLUDED)
        .into_iter()
        .find(|share| share.name == "artist")
        .map_or(0.0, |share| share.share);
    if found.scored.library_distance() - artist_share > ACCEPT_ALBUM {
        return None;
    }
    Some(ArtistMismatch {
        tagged_artist,
        release_artist,
        checked,
    })
}

fn isrc_confirms(mismatch: &ArtistMismatch<'_>, landing: &Landing, found: &FoundRelease) -> bool {
    if !(words_within(&mismatch.tagged_artist, &mismatch.release_artist)
        || artist_subset(&mismatch.tagged_artist, &mismatch.release_artist))
    {
        return false;
    }
    let has_conflict = found.scored.pairs.iter().any(|pair| {
        let (Some(file), Some(track)) = (
            landing.audio.get(pair.local),
            found.release.tracks.get(pair.track),
        ) else {
            return false;
        };
        let file_isrcs = normalized_isrcs(&file.tag.edition.isrcs);
        let track_isrcs = normalized_isrcs(&track.isrcs);
        !file_isrcs.is_empty() && !track_isrcs.is_empty() && file_isrcs.is_disjoint(&track_isrcs)
    });
    if has_conflict {
        return false;
    }
    let mut matched = 0usize;
    for pair in &mismatch.checked {
        let (Some(file), Some(track)) = (
            landing.audio.get(pair.local),
            found.release.tracks.get(pair.track),
        ) else {
            continue;
        };
        let file_isrcs = normalized_isrcs(&file.tag.edition.isrcs);
        let track_isrcs = normalized_isrcs(&track.isrcs);
        if !file_isrcs.is_empty() && !file_isrcs.is_disjoint(&track_isrcs) {
            if let (Some(seconds), Some(length_ms)) =
                (file.header.measured_duration_seconds(), track.length_ms)
                && (seconds - length_ms as f64 / 1000.0).abs() > LENGTH_GRACE_SECS
            {
                return false;
            }
            matched += 1;
        }
    }
    matched > 0 && matched * 2 >= mismatch.checked.len()
}

pub(super) fn file_artist_tag(file: &LandedFile) -> &str {
    file.tag
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(file.tag.artist.trim())
}

fn most_common<'a>(values: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for value in values.filter(|value| !value.is_empty()) {
        match counts.iter_mut().find(|(seen, _)| *seen == value) {
            Some((_, count)) => *count += 1,
            None => counts.push((value, 1)),
        }
    }
    counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(value, _)| value.to_owned())
}

pub(super) fn has_unwanted_tribute_marker(text: &str, release_artist_words: &[String]) -> bool {
    let text_words = folded_words(text);
    TRIBUTE_MARKERS.iter().any(|marker| {
        text_words.iter().any(|word| word == marker)
            && !release_artist_words.iter().any(|word| word == marker)
    })
}

pub(super) fn normalized_isrcs(raw: &[String]) -> HashSet<String> {
    raw.iter().filter_map(|value| isrc_key(value)).collect()
}

/// For a track download whose files miss the release only because they
/// come from another one: the requested track is there, close to its
/// track, named as it (the title tag, else the file name, within the name
/// gate once edition words are set aside, so "Love Me Do" for "Love Me"
/// does not pass) and at its length ([`wrong_track`] finds nothing; a
/// track with no known length leaves the title as the guard), the files'
/// artist is the release's, and their album tag names a different
/// release (a placeholder such as "Unknown Album" names none). Answers
/// that album's name.
pub fn album_version(target: &Target, landing: &Landing, found: &FoundRelease) -> Option<String> {
    if !target.is_track {
        return None;
    }
    let pair = found.requested_pair(target)?;
    if pair.distance > ACCEPT_TRACK || wrong_track(found, pair, landing).is_some() {
        return None;
    }
    let file = landing.audio.get(pair.local)?;
    let track = found.release.tracks.get(pair.track)?;
    let title = match file.tag.title.trim() {
        "" => file_name_parts(file).2,
        tagged => tagged.to_owned(),
    };
    if string_dist(
        &strip_edition_words(&title),
        &strip_edition_words(&track.title),
    ) > NAME_GATE
    {
        return None;
    }
    let tag = &file.tag;
    let album = album_tag(file);
    if album.is_empty()
        || string_dist(
            &strip_edition_words(album),
            &strip_edition_words(&found.release.title),
        ) <= NAME_GATE
    {
        return None;
    }
    let artist = tag
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(tag.artist.trim());
    let release_artist = found.release.artist_text();
    let same_artist = !artist.is_empty()
        && (string_dist(artist, &release_artist) <= NAME_GATE
            || artist_subset(artist, &release_artist));
    same_artist.then(|| album.to_owned())
}

/// A pair at most this far is a close fit for [`ArtistProof::Tracklist`].
const CLOSE_PAIR: f64 = 0.10;
/// Files and share of the release's tracks a close tracklist needs.
const CLOSE_FILES: usize = 3;
const CLOSE_SHARE: f64 = 0.8;

/// What shows that a download's files are by the requested artist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtistProof {
    /// A file carries an artist tag, which the album gate compared.
    Tags,
    /// Every file pairs by its own MusicBrainz ids.
    Ids,
    /// The folders or file names below the downloads folder name the
    /// artist (the usual "Artist - Album" folder).
    Path,
    /// At least [`CLOSE_FILES`] files, and [`CLOSE_SHARE`] of the
    /// release's tracks paired at [`CLOSE_PAIR`] or closer.
    Tracklist,
    /// AcoustID heard the paired recording in most files it knew.
    Audio,
}

impl ArtistProof {
    fn note(self) -> &'static str {
        match self {
            ArtistProof::Tags => "the files' artist tags were compared",
            ArtistProof::Ids => "untagged, but every file carries its MusicBrainz ids",
            ArtistProof::Path => "untagged, but the folder names the artist",
            ArtistProof::Tracklist => "untagged, but the tracklist fits closely",
            ArtistProof::Audio => "untagged, but AcoustID heard the release's recordings",
        }
    }
}

/// The evidence that `found`'s files are by the requested artist, if any.
/// Untagged files take the requested names (`matching::local_album`), so
/// the album gate alone proves nothing for them. Only the paired files
/// count: a tagged extra the release does not list proves nothing about
/// the rest. `heard` is AcoustID's answer by file index, when it was asked.
pub fn artist_proof(
    target: &Target,
    landing: &Landing,
    found: &FoundRelease,
    heard: Option<&HashMap<String, Vec<String>>>,
) -> Option<ArtistProof> {
    let pairs = &found.scored.pairs;
    if pairs.is_empty() {
        return None;
    }
    let tagged = pairs.iter().any(|pair| {
        let tag = &landing.audio[pair.local].tag;
        !tag.artist.trim().is_empty()
            || tag
                .album_artist
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty())
    });
    if tagged {
        return Some(ArtistProof::Tags);
    }
    if pairs.iter().all(|pair| pair.support == Support::EmbeddedId) {
        return Some(ArtistProof::Ids);
    }
    if path_names_artist(target, found, landing) {
        return Some(ArtistProof::Path);
    }
    let close = pairs
        .iter()
        .filter(|pair| pair.distance <= CLOSE_PAIR)
        .count();
    let audio_tracks = found.release.audio_tracks().count();
    if landing.audio.len() >= CLOSE_FILES
        && close >= CLOSE_FILES
        && audio_tracks > 0
        && close as f64 >= CLOSE_SHARE * audio_tracks as f64
    {
        return Some(ArtistProof::Tracklist);
    }
    let heard = heard?;
    let (answered, agreed) = pairs.iter().fold((0, 0), |(answered, agreed), pair| {
        match heard.get(&pair.local.to_string()) {
            Some(recordings) if !recordings.is_empty() => {
                let wanted = &found.release.tracks[pair.track].recording_id;
                let same = recordings
                    .iter()
                    .any(|recording| recording.eq_ignore_ascii_case(wanted));
                (answered + 1, agreed + usize::from(same))
            }
            _ => (answered, agreed),
        }
    });
    (agreed > 0 && agreed * 2 >= answered).then_some(ArtistProof::Audio)
}

/// Whether at least half the paired files' paths name the requested
/// artist (or the album, for a various-artists release). A file's path is read
/// as text only, never from disk: its folders below the client's downloads
/// folder, the folders of the remote name the client reported for it (a
/// Soulseek share's `Music\Artist\Album`, of which only `Album` is kept on
/// disk), and its file name without the paired track's title words, so a
/// self-titled song does not name itself.
fn path_names_artist(target: &Target, found: &FoundRelease, landing: &Landing) -> bool {
    let release = &found.release;
    let various = is_various(&target.artist_name) || is_various(&release.artist_text());
    let names: Vec<String> = if various {
        vec![target.album_title.clone(), release.title.clone()]
    } else {
        vec![target.artist_name.clone(), release.artist_text()]
    };
    let pairs = &found.scored.pairs;
    let named = pairs
        .iter()
        .filter(|pair| {
            let file = &landing.audio[pair.local];
            let mut folders: Vec<Vec<String>> = file
                .folders_below(&landing.downloads_folders)
                .iter()
                .chain(&remote_folders(&landing.remote_names, &file.file_name()))
                .flat_map(|part| segments(part))
                .collect();
            folders.dedup();
            let title: HashSet<String> = folded_words(&release.tracks[pair.track].title)
                .into_iter()
                .collect();
            let stem: Vec<Vec<String>> = file
                .path
                .file_stem()
                .map(|stem| segments(&stem.to_string_lossy()))
                .unwrap_or_default()
                .into_iter()
                .map(|segment| {
                    segment
                        .into_iter()
                        .filter(|word| !title.contains(word))
                        .collect::<Vec<_>>()
                })
                .filter(|segment| !segment.is_empty())
                .collect();
            names
                .iter()
                .any(|name| segments_name(&folders, &stem, name))
        })
        .count();
    named > 0 && named * 2 >= pairs.len()
}

/// The folders of each reported remote name whose file name is `file`
/// (compared folded, as the client may normalise it), without the
/// Soulseek share root (`@@music`). A name that is a path on this server
/// is left out: its folders below the downloads folder are read already,
/// and nothing above it is.
fn remote_folders(remote_names: &[String], file: &str) -> Vec<String> {
    let file = fold(file);
    remote_names
        .iter()
        .filter(|name| !std::path::Path::new(name.as_str()).has_root())
        .flat_map(|name| {
            let parts: Vec<&str> = name
                .split(['/', '\\'])
                .filter(|part| !part.is_empty())
                .collect();
            match parts.split_last() {
                Some((last, folders)) if fold(last) == file => folders
                    .iter()
                    .filter(|part| !part.starts_with("@@"))
                    .map(|part| (*part).to_owned())
                    .collect(),
                _ => Vec::new(),
            }
        })
        .collect()
}

/// Lowercase, folded words.
pub(super) fn folded_words(text: &str) -> Vec<String> {
    words(text)
        .iter()
        .map(|word| fold(word))
        .filter(|word| !word.is_empty())
        .collect()
}

/// The pieces of one folder or file name that can each be a name, as
/// folded words: split at brackets and at " - " (and, separately, at every
/// hyphen and dot, for `Artist-Album-WEB-FLAC` scene names). A piece led
/// by a number ("01 Title", "1994 Album") is also kept without it.
fn segments(part: &str) -> Vec<Vec<String>> {
    let text = part
        .replace('_', " ")
        .replace(['\u{2013}', '\u{2014}'], "-");
    let mut out: Vec<Vec<String>> = Vec::new();
    for chunk in text.split(['[', ']', '(', ')', '{', '}']) {
        for piece in chunk.split(" - ").chain(chunk.split(['-', '.'])) {
            let words = folded_words(piece);
            let unnumbered: Vec<String> = words
                .iter()
                .skip_while(|word| word.chars().all(|ch| ch.is_ascii_digit()))
                .cloned()
                .collect();
            for segment in [words, unnumbered] {
                if !segment.is_empty() && !out.contains(&segment) {
                    out.push(segment);
                }
            }
        }
    }
    out
}

/// Words that never identify an artist on their own.
const NAME_STOP_WORDS: &[&str] = &["the", "a", "an", "and", "of", "feat", "ft"];

/// Whether one piece of the folder names (or, unless the name is only a
/// number, of the file name) is `name`. A name of up to two distinctive
/// words must be a whole piece, or its start ("Daft Punk feat. Pharrell"),
/// with or without a leading "The"; "Punk Goes Pop" is not Daft Punk and
/// "Air Supply" is not Air. A longer name needs most of its distinctive
/// words in one piece ("Tom Petty" for Tom Petty and the Heartbreakers).
fn segments_name(folders: &[Vec<String>], stem: &[Vec<String>], name: &str) -> bool {
    let all = folded_words(name);
    if all.is_empty() {
        return false;
    }
    let number = all
        .iter()
        .all(|word| word.chars().all(|ch| ch.is_ascii_digit()));
    let pieces: Vec<&Vec<String>> = if number {
        folders.iter().collect()
    } else {
        folders.iter().chain(stem).collect()
    };
    let distinctive: Vec<&String> = all
        .iter()
        .filter(|word| word.chars().count() >= 2 && !NAME_STOP_WORDS.contains(&word.as_str()))
        .collect();
    if distinctive.len() >= 3 {
        return pieces.iter().any(|piece| {
            let present = distinctive
                .iter()
                .filter(|word| piece.contains(word))
                .count();
            present * 2 > distinctive.len()
        });
    }
    let mut phrases = vec![all.as_slice()];
    if all.len() > 1 && ["the", "a", "an"].contains(&all[0].as_str()) {
        phrases.push(&all[1..]);
    }
    pieces.iter().any(|piece| {
        phrases.iter().any(|phrase| {
            piece.as_slice() == *phrase || (phrase.len() >= 2 && piece.starts_with(phrase))
        })
    })
}

/// Untagged files import only with evidence of their artist
/// ([`artist_proof`]): without it a file named "01 - The Arrival.flac" by
/// anyone would pass for the requested single.
struct ArtistEvidence;

impl ImportSpec for ArtistEvidence {
    fn name(&self) -> &'static str {
        "artist_evidence"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let Some(found) = subject.matched.and_then(MatchSummary::best) else {
            return Verdict::accept();
        };
        if found.scored.pairs.is_empty() {
            return Verdict::accept();
        }
        match artist_proof(subject.target, subject.landing, found, subject.heard) {
            Some(ArtistProof::Tags) => Verdict::accept(),
            Some(proof) => Verdict::note(proof.note().to_owned()),
            None => Verdict::hold(
                Reason::NoArtistEvidence,
                format!(
                    "no artist tags, no '{}' in the folder names, no AcoustID match, \
                     and too few tracks fit closely",
                    subject.target.artist_name
                ),
            ),
        }
    }
}

/// A file whose own artist tag names someone
/// other than the release's artist, while its title does not name the
/// track or its length does not fit, is another song. Held on its own.
/// An artist conflict alone holds nothing: classical files often credit
/// the composer where the release credits the performer.
struct OwnArtist;

impl ImportSpec for OwnArtist {
    fn name(&self) -> &'static str {
        "own_artist"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let Some(found) = subject.matched.and_then(MatchSummary::best) else {
            return Verdict::accept();
        };
        let conflicting = artist_conflicts(subject.target, subject.landing, found).len();
        if conflicting == 0 {
            return Verdict::accept();
        }
        if conflicting == found.scored.pairs.len() {
            return Verdict::hold(
                Reason::TagMismatch,
                "every file's artist tag names someone else",
            );
        }
        Verdict::note(format!(
            "{conflicting} file(s) held: their artist tag names someone else"
        ))
    }
}

/// The paired files [`artist_conflict`] holds, by landed file index.
pub fn artist_conflicts(
    target: &Target,
    landing: &Landing,
    found: &FoundRelease,
) -> HashSet<usize> {
    found
        .scored
        .pairs
        .iter()
        .filter(|pair| artist_conflict(target, landing, found, pair).is_some())
        .map(|pair| pair.local)
        .collect()
}

/// Why the file of `pair` is another song by someone else: its artist tag
/// shares no words with the requested artist, the release's artist or the
/// track's own credit (one side's words must hold the other's, so
/// "Beethoven" agrees with "Ludwig van Beethoven"), and its title tag is
/// further than the name gate from the track's or its length is off by
/// more than `max(15 s, 10%)`. Untagged fields never conflict, and a file
/// that pairs by its own MusicBrainz ids is never judged by its text.
pub fn artist_conflict(
    target: &Target,
    landing: &Landing,
    found: &FoundRelease,
    pair: &TrackPair,
) -> Option<String> {
    if pair.support == Support::EmbeddedId {
        return None;
    }
    let file = landing.audio.get(pair.local)?;
    let release = &found.release;
    let track = release.tracks.get(pair.track)?;
    let tagged = file.tag.artist.trim();
    if tagged.is_empty() {
        return None;
    }
    let credits = [
        target.artist_name.clone(),
        release.artist_text(),
        credit_text(&track.artists),
    ];
    let known: Vec<&String> = credits
        .iter()
        .filter(|name| !name.trim().is_empty() && !is_various(name))
        .collect();
    let agrees = known.iter().any(|name| {
        string_dist(tagged, name) <= NAME_GATE
            || artist_subset(tagged, name)
            || words_within(tagged, name)
    });
    if known.is_empty() || agrees {
        return None;
    }
    let title = file.tag.title.trim();
    let title_weak = !title.is_empty()
        && string_dist(
            &strip_edition_words(title),
            &strip_edition_words(&track.title),
        ) > NAME_GATE;
    let length_off = match (file.header.measured_duration_seconds(), track.length_ms) {
        (Some(seconds), Some(ms)) => {
            let expected = ms as f64 / 1000.0;
            (seconds - expected).abs() > (0.10 * expected).max(15.0)
        }
        _ => false,
    };
    (title_weak || length_off)
        .then(|| format!("the file's artist tag names {tagged}, not {}", known[0]))
}

/// Whether one name's distinctive words all appear in the other's.
pub(super) fn words_within(left: &str, right: &str) -> bool {
    let distinctive = |name: &str| -> HashSet<String> {
        folded_words(name)
            .into_iter()
            .filter(|word| !NAME_STOP_WORDS.contains(&word.as_str()))
            .collect()
    };
    let (left, right) = (distinctive(left), distinctive(right));
    !left.is_empty() && !right.is_empty() && (left.is_subset(&right) || right.is_subset(&left))
}

/// Lidarr's `CloseTrackMatch`, per file: a file whose pair is too far
/// (its tags name another song) is held on its own and the rest
/// import.
struct CloseTrackMatch;

impl ImportSpec for CloseTrackMatch {
    fn name(&self) -> &'static str {
        "close_track_match"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let Some(found) = subject.matched.and_then(MatchSummary::best) else {
            return Verdict::accept();
        };
        let far = found
            .scored
            .pairs
            .iter()
            .filter(|pair| pair.distance > ACCEPT_TRACK)
            .count();
        if far == 0 {
            return Verdict::accept();
        }
        if far == found.scored.pairs.len() {
            return Verdict::hold(Reason::TagMismatch, "no file is close to its track");
        }
        Verdict::note(format!("{far} file(s) held: their tags name other tracks"))
    }
}

/// Files the release does not account for (bonus tracks MusicBrainz
/// lacks, scene extras) are left out; a download that is
/// mostly such files is not this release, unless it is the album a
/// single was taken from, as the person chose.
struct FilesAccountedFor;

impl ImportSpec for FilesAccountedFor {
    fn name(&self) -> &'static str {
        "files_accounted_for"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let Some(found) = subject.matched.and_then(MatchSummary::best) else {
            return Verdict::accept();
        };
        let extra = found.scored.unmatched.len();
        if extra == 0 {
            return Verdict::accept();
        }
        let from_album = subject.target.album_version
            && album_version(subject.target, subject.landing, found).is_some();
        if extra > found.scored.pairs.len() && !from_album {
            return Verdict::hold(
                Reason::MostlyUnmatched,
                format!("{extra} of the files match no track of the release"),
            );
        }
        Verdict::note(format!("{extra} extra file(s) not imported"))
    }
}

/// A track download must have landed the requested recording, at the
/// requested length (fail over, never blocklist).
struct RightTrack;

impl ImportSpec for RightTrack {
    fn name(&self) -> &'static str {
        "right_track"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let target = subject.target;
        if !target.is_track {
            return Verdict::accept();
        }
        let Some(found) = subject.matched.and_then(MatchSummary::best) else {
            return Verdict::accept();
        };
        let wrong = |detail: String| {
            Verdict::reject(Reason::WrongTrack, Disposition::Permanent, None, detail)
        };
        let Some(pair) = found.requested_pair(target) else {
            return wrong("no landed file is the requested track".to_owned());
        };
        match wrong_track(found, pair, subject.landing) {
            Some(detail) => wrong(detail),
            None => Verdict::accept(),
        }
    }
}

/// Why the file of `pair` is not the requested track: its length is off
/// by more than `max(15 s, 10%)`.
fn wrong_track(found: &FoundRelease, pair: &TrackPair, landing: &Landing) -> Option<String> {
    let track = found.release.tracks.get(pair.track)?;
    let file = landing.audio.get(pair.local)?;
    let (Some(length_ms), Some(seconds)) =
        (track.length_ms, file.header.measured_duration_seconds())
    else {
        return None;
    };
    let expected = length_ms as f64 / 1000.0;
    ((seconds - expected).abs() > (0.10 * expected).max(15.0))
        .then(|| format!("the file is {seconds:.0}s, the requested track {expected:.0}s"))
}

/// Tracks the library already holds are not imported twice.
struct NotAlreadyImported;

impl ImportSpec for NotAlreadyImported {
    fn name(&self) -> &'static str {
        "not_already_imported"
    }

    fn check(&self, subject: &Subject<'_>) -> Verdict {
        let Some(matched) = subject.matched else {
            return Verdict::accept();
        };
        let Some(found) = matched.best() else {
            return Verdict::accept();
        };
        let owned = found
            .scored
            .pairs
            .iter()
            .filter(|pair| matched.owns(&found.release.tracks[pair.track]))
            .count();
        if owned == 0 {
            return Verdict::accept();
        }
        Verdict::note(format!("{owned} track(s) already in the library"))
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The word helpers that feed match evidence: edition phrases are whole
    /// words, remote folders skip the share root and local paths, an artist
    /// tag agrees word for word, and content words drop editions and noise.
    #[test]
    fn landing_evidence_words() {
        let text = words("Led_Zeppelin-Live_EP Box.Set");
        assert!(has_phrase(&text, "live"), "edition phrase");
        assert!(has_phrase(&text, "box set"), "edition phrase");
        assert!(!has_phrase(&words("Alive"), "live"), "edition phrase");

        let names = vec![
            r"@@x\Music\Portishead\Singles\01 - Glory Box.flac".to_owned(),
            "/srv/Portishead/downloads/Singles/01 - Glory Box.flac".to_owned(),
        ];
        assert_eq!(
            remote_folders(&names, "01 - Glory Box.flac"),
            vec!["Music", "Portishead", "Singles"],
            "remote folders"
        );
        assert!(
            remote_folders(&names, "02 - Roads.flac").is_empty(),
            "remote folders"
        );

        assert!(
            words_within("Beethoven", "Ludwig van Beethoven"),
            "artist tag"
        );
        assert!(!words_within("Dan Romer", "Yan Qing"), "artist tag");

        let artist = words("Led Zeppelin");
        assert!(
            content_words("Led Zeppelin (Remastered) [Disc 1]", &artist).is_empty(),
            "content words"
        );
        assert_eq!(
            content_words("Led Zeppelin II", &artist),
            vec!["ii"],
            "content words"
        );
    }

    #[test]
    fn fingerprints_hold_only_a_confident_other_recording() {
        let other = vec!["b".to_owned()];
        assert!(fingerprint_disagrees(&other, "a", Some(200.0), Some(260.0)));
        assert!(fingerprint_disagrees(&other, "a", Some(255.0), Some(260.0)));
        assert!(!fingerprint_disagrees(
            &other,
            "a",
            Some(258.0),
            Some(260.0)
        ));
        assert!(!fingerprint_disagrees(&["A".to_owned()], "a", None, None));
        assert!(!fingerprint_disagrees(&[], "a", Some(1.0), Some(260.0)));
    }

    /// Whether a file at `folder/stem`, paired with a track titled
    /// `title`, is named as by `name`.
    fn named(name: &str, folder: &str, stem: &str, title: &str) -> bool {
        let title = folded_words(title);
        let stem: Vec<Vec<String>> = segments(stem)
            .into_iter()
            .map(|segment| segment.into_iter().filter(|w| !title.contains(w)).collect())
            .filter(|segment: &Vec<String>| !segment.is_empty())
            .collect();
        segments_name(&segments(folder), &stem, name)
    }

    #[test]
    fn a_path_names_the_artist_only_as_a_whole_piece() {
        let rows = [
            ("Daft Punk", "Punk Goes Pop Vol. 6", "05 - Get Lucky", false),
            (
                "Daft Punk",
                "Daft Punk - Discovery",
                "01 - One More Time",
                true,
            ),
            (
                "Daft Punk",
                "singles",
                "Daft Punk feat. Pharrell - Get Lucky",
                true,
            ),
            ("Pink Floyd", "Pink - Funhouse", "01 - So What", false),
            ("La Roux", "La Boheme", "01 - Aria", false),
            ("Air", "Air Supply - Greatest", "01 - Lost in Love", false),
            (
                "Air",
                "Air - Moon Safari (1998) [FLAC]",
                "01 - La Femme",
                true,
            ),
            ("Yes", "1971 Yes - Fragile", "01 - Roundabout", true),
            (
                "Tom Petty and the Heartbreakers",
                "Tom Petty - Damn the Torpedoes",
                "01 - Refugee",
                true,
            ),
            ("311", "311 - Grassroots", "01 - Lucky", true),
            ("311", "rips", "311 Lucky", false),
            (
                "Blink-182",
                "blink-182 - Enema of the State",
                "01 - Dumpweed",
                true,
            ),
            ("Sum 41", "Sum_41_-_Chuck", "01 - No Reason", true),
            (
                "The The",
                "The The - Soul Mining",
                "01 - I've Been Waitin'",
                true,
            ),
            (
                "Portishead",
                "Portishead-Dummy-WEB-FLAC-1994",
                "01-mysterons",
                true,
            ),
            ("Black Sabbath", "rips", "01 - Black Sabbath", false),
            (
                "Yan Qing",
                "Dan Romer - Original Score",
                "01 - The Arrival",
                false,
            ),
        ];
        for (name, folder, stem, expected) in rows {
            let title = stem.split(" - ").last().unwrap_or(stem);
            assert_eq!(
                named(name, folder, stem, title),
                expected,
                "{name} in {folder}/{stem}"
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn landed_track(
        path: &str,
        artist: &str,
        album_artist: Option<&str>,
        album: &str,
        title: &str,
        track_number: u32,
        year: Option<i32>,
        duration_seconds: Option<f64>,
        isrcs: &[&str],
    ) -> super::super::probe::LandedFile {
        use droppedneedle_library::tags::read::{EditionTags, HeaderInfo};
        use droppedneedle_library::tags::{AudioFormat, AudioTag};
        super::super::probe::LandedFile {
            path: PathBuf::from(path),
            format: AudioFormat::Flac,
            tag: AudioTag {
                title: title.to_owned(),
                artist: artist.to_owned(),
                album: album.to_owned(),
                album_artist: album_artist.map(str::to_owned),
                track_number,
                disc_number: 1,
                year,
                edition: EditionTags {
                    isrcs: isrcs.iter().map(|value| (*value).to_owned()).collect(),
                    ..EditionTags::default()
                },
                ..AudioTag::default()
            },
            header: HeaderInfo {
                duration_seconds,
                duration_measured: duration_seconds.is_some(),
                ..HeaderInfo::default()
            },
            size_bytes: 1_000,
        }
    }

    type TestReleaseTrack<'a> = (&'a str, &'a str, u32, Option<u64>, &'a [&'a str]);

    fn test_release(
        artist: &str,
        title: &str,
        date: Option<&str>,
        tracks: &[TestReleaseTrack<'_>],
    ) -> droppedneedle_library::matching::Release {
        use droppedneedle_library::matching::{
            CreditedArtist, Release, ReleaseMedium, ReleaseTrack,
        };
        Release {
            id: "rel-1".to_owned(),
            release_group_id: "rg-1".to_owned(),
            title: title.to_owned(),
            artists: vec![CreditedArtist {
                id: "art-1".to_owned(),
                name: artist.to_owned(),
                sort_name: None,
                join: String::new(),
                disambiguation: None,
            }],
            date: date.map(str::to_owned),
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: tracks.len() as u32,
            }],
            tracks: tracks
                .iter()
                .map(|(rec, track_title, pos, length_ms, isrcs)| ReleaseTrack {
                    id: format!("trk-{pos}"),
                    recording_id: (*rec).to_owned(),
                    title: (*track_title).to_owned(),
                    artists: Vec::new(),
                    disc: 1,
                    position: *pos,
                    absolute_position: *pos,
                    length_ms: *length_ms,
                    isrcs: isrcs.iter().map(|value| (*value).to_owned()).collect(),
                    genres: Vec::new(),
                })
                .collect(),
            ..Release::default()
        }
    }

    fn close_album_verdict(
        target: &Target,
        landing: &Landing,
        release: droppedneedle_library::matching::Release,
        heard: Option<&HashMap<String, Vec<String>>>,
    ) -> (Verdict, MatchSummary) {
        let local = super::super::matching::local_album(&landing.audio, target);
        let summary =
            super::super::matching::choose(&local, vec![release], &HashMap::new(), target);
        let policy = QualityPolicy::default();
        let subject = Subject {
            target,
            landing,
            policy: &policy,
            matched: Some(&summary),
            heard,
        };
        let verdict = CloseAlbumMatch.check(&subject);
        (verdict, summary)
    }

    #[test]
    fn artist_credit_mismatch_isrc_proof_and_denominator() {
        let target = Target {
            artist_name: "The Jimi Hendrix Experience".to_owned(),
            album_title: "Electric Ladyland".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            is_track: true,
            recording_mbid: Some("rec-6".to_owned()),
            track_title: Some("All Along the Watchtower".to_owned()),
            ..Target::default()
        };
        let rel = test_release(
            "The Jimi Hendrix Experience",
            "Electric Ladyland",
            Some("1968-10-16"),
            &[
                (
                    "rec-1",
                    "And the Gods Made Love",
                    1,
                    Some(81_000),
                    &["USQX90900099"],
                ),
                (
                    "rec-6",
                    "All Along the Watchtower",
                    6,
                    Some(242_000),
                    &["USQX90900001"],
                ),
            ],
        );

        // Matching ISRC with reissue year + remaster album suffix: fails both
        // names_agree and library_distance(), and normalized_excluding("artist")
        // would exceed ACCEPT_ALBUM without preserving the denominator.
        let landing = Landing {
            audio: vec![landed_track(
                "/dl/06 - All Along the Watchtower.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland (50th Anniversary Deluxe Edition)",
                "All Along the Watchtower",
                6,
                Some(2010),
                Some(241.0),
                &["US-QX9-09-00001"],
            )],
            ..Landing::default()
        };
        let (verdict, summary) = close_album_verdict(&target, &landing, rel.clone(), None);
        let found = summary.best().expect("release matched");
        assert!(!found.scored.names_agree, "artist fails name gate");
        assert!(
            found.scored.library_distance() > ACCEPT_ALBUM,
            "artist + reissue year + remaster pushes library_distance above ACCEPT_ALBUM"
        );
        assert!(
            found
                .scored
                .distance
                .normalized_excluding(&["missing_tracks", "artist"])
                > ACCEPT_ALBUM,
            "dropping artist from denominator would falsely exceed ACCEPT_ALBUM"
        );
        assert!(
            matches!(&verdict, Verdict::Accept { note: Some(note) } if note.contains("ISRC")),
            "expected ISRC confirmation note, got {verdict:?}"
        );

        // Length gap > 10s (LENGTH_GRACE_SECS) blocks ISRC proof.
        let long_gap = Landing {
            audio: vec![landed_track(
                "/dl/06 - All Along the Watchtower.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some(1968),
                Some(255.0),
                &["USQX90900001"],
            )],
            ..Landing::default()
        };
        let (verdict, _) = close_album_verdict(&target, &long_gap, rel.clone(), None);
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::WeakMatch,
                    ..
                }
            ),
            "length gap > 10s must not confirm by ISRC: {verdict:?}"
        );

        // Unrelated artist name cannot pass by ISRC, but can pass by AcoustID.
        let other_artist = Landing {
            audio: vec![landed_track(
                "/dl/06 - All Along the Watchtower.flac",
                "Some Other Credit",
                Some("Some Other Credit"),
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some(1968),
                Some(241.0),
                &["USQX90900001"],
            )],
            ..Landing::default()
        };
        let (verdict, _) = close_album_verdict(&target, &other_artist, rel.clone(), None);
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::WeakMatch,
                    ..
                }
            ),
            "unrelated artist must not pass by ISRC: {verdict:?}"
        );
        let heard = HashMap::from([("0".to_owned(), vec!["rec-6".to_owned()])]);
        let (verdict, _) = close_album_verdict(&target, &other_artist, rel, Some(&heard));
        assert!(
            matches!(&verdict, Verdict::Accept { note: Some(note) } if note.contains("AcoustID")),
            "AcoustID confirms recording: {verdict:?}"
        );

        // Strict majority on Audio proof: 1/2 tie fails, 2/2 passes.
        let album_target = Target {
            artist_name: "The Jimi Hendrix Experience".to_owned(),
            album_title: "Electric Ladyland".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            is_track: false,
            ..Target::default()
        };
        let album_rel = test_release(
            "The Jimi Hendrix Experience",
            "Electric Ladyland",
            Some("1968-10-16"),
            &[
                ("rec-1", "And the Gods Made Love", 1, Some(81_000), &[]),
                ("rec-2", "Have You Ever Been", 2, Some(132_000), &[]),
            ],
        );
        let album_landing = Landing {
            audio: vec![
                landed_track(
                    "/dl/01.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "And the Gods Made Love",
                    1,
                    Some(1968),
                    Some(81.0),
                    &[],
                ),
                landed_track(
                    "/dl/02.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "Have You Ever Been",
                    2,
                    Some(1968),
                    Some(132.0),
                    &[],
                ),
            ],
            ..Landing::default()
        };
        let tie = HashMap::from([
            ("0".to_owned(), vec!["rec-1".to_owned()]),
            ("1".to_owned(), vec!["rec-wrong".to_owned()]),
        ]);
        let (verdict, _) =
            close_album_verdict(&album_target, &album_landing, album_rel.clone(), Some(&tie));
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::WeakMatch,
                    ..
                }
            ),
            "1/2 tie must stay held: {verdict:?}"
        );
        let both = HashMap::from([
            ("0".to_owned(), vec!["rec-1".to_owned()]),
            ("1".to_owned(), vec!["rec-2".to_owned()]),
        ]);
        let (verdict, _) =
            close_album_verdict(&album_target, &album_landing, album_rel, Some(&both));
        assert!(
            matches!(&verdict, Verdict::Accept { note: Some(note) } if note.contains("AcoustID")),
            "2/2 strict majority passes: {verdict:?}"
        );
    }

    #[test]
    fn artist_credit_mismatch_tribute_and_multi_isrc_guards() {
        let heard = HashMap::from([("0".to_owned(), vec!["rec-1".to_owned()])]);

        // Tribute, cover, and karaoke markers are rejected even with copied ISRCs
        // and AcoustID audio matches.
        for (release_artist, tagged_artist) in [
            (
                "The Jimi Hendrix Experience",
                "The Jimi Hendrix Tribute Band",
            ),
            ("Pink Floyd", "Pink Floyd Tribute Band"),
            ("Pink Floyd", "Pink Floyd Karaoke"),
            ("Pink Floyd", "Pink Floyd Covers"),
        ] {
            let target = Target {
                artist_name: release_artist.to_owned(),
                album_title: "Album".to_owned(),
                release_group_mbid: "rg-1".to_owned(),
                is_track: true,
                recording_mbid: Some("rec-1".to_owned()),
                track_title: Some("Song".to_owned()),
                ..Target::default()
            };
            let rel = test_release(
                release_artist,
                "Album",
                Some("1973"),
                &[("rec-1", "Song", 1, Some(200_000), &["GBAYE7300001"])],
            );
            let landing = Landing {
                audio: vec![landed_track(
                    "/dl/01.flac",
                    tagged_artist,
                    Some(tagged_artist),
                    "Album",
                    "Song",
                    1,
                    Some(1973),
                    Some(200.0),
                    &["GBAYE7300001"],
                )],
                ..Landing::default()
            };
            let (verdict, _) = close_album_verdict(&target, &landing, rel, Some(&heard));
            assert!(
                matches!(
                    verdict,
                    Verdict::Hold {
                        code: Reason::WeakMatch,
                        ..
                    }
                ),
                "{tagged_artist} must stay held: {verdict:?}"
            );
        }

        // Multi-ISRC sets: intersecting matches; disjoint on any paired file blocks.
        let album_target = Target {
            artist_name: "The Jimi Hendrix Experience".to_owned(),
            album_title: "Electric Ladyland".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            is_track: false,
            ..Target::default()
        };
        let rel = test_release(
            "The Jimi Hendrix Experience",
            "Electric Ladyland",
            Some("1968"),
            &[
                (
                    "rec-1",
                    "And the Gods Made Love",
                    1,
                    Some(81_000),
                    &["USQX90900001", "GBAYE6800101"],
                ),
                (
                    "rec-2",
                    "Have You Ever Been",
                    2,
                    Some(132_000),
                    &["GBAYE6800102", "GBAYE6800103"],
                ),
            ],
        );
        let intersecting = Landing {
            audio: vec![
                landed_track(
                    "/dl/01.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "And the Gods Made Love",
                    1,
                    Some(1968),
                    Some(81.0),
                    &["USQX90900099", "US-QX9-09-00001"],
                ),
                landed_track(
                    "/dl/02.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "Have You Ever Been",
                    2,
                    Some(1968),
                    Some(132.0),
                    &[],
                ),
            ],
            ..Landing::default()
        };
        let (verdict, _) = close_album_verdict(&album_target, &intersecting, rel.clone(), None);
        assert!(
            matches!(&verdict, Verdict::Accept { note: Some(note) } if note.contains("ISRC")),
            "intersecting multi-ISRC set passes: {verdict:?}"
        );

        let disjoint = Landing {
            audio: vec![
                landed_track(
                    "/dl/01.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "And the Gods Made Love",
                    1,
                    Some(1968),
                    Some(81.0),
                    &["USQX90900001"],
                ),
                landed_track(
                    "/dl/02.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "Have You Ever Been",
                    2,
                    Some(1968),
                    Some(132.0),
                    &["USQX90900098", "USQX90900099"],
                ),
            ],
            ..Landing::default()
        };
        let (verdict, _) = close_album_verdict(&album_target, &disjoint, rel, None);
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::WeakMatch,
                    ..
                }
            ),
            "disjoint ISRC on track 2 must block ISRC proof: {verdict:?}"
        );
    }

    #[test]
    fn artist_credit_mismatch_scopes_track_downloads_and_preserves_album_version() {
        let rel = test_release(
            "The Jimi Hendrix Experience",
            "Electric Ladyland",
            Some("1968"),
            &[
                (
                    "rec-1",
                    "And the Gods Made Love",
                    1,
                    Some(81_000),
                    &["USQX90900001"],
                ),
                (
                    "rec-6",
                    "All Along the Watchtower",
                    6,
                    Some(242_000),
                    &["USQX90900006"],
                ),
            ],
        );
        let target = Target {
            artist_name: "The Jimi Hendrix Experience".to_owned(),
            album_title: "Electric Ladyland".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            is_track: true,
            recording_mbid: Some("rec-6".to_owned()),
            track_title: Some("All Along the Watchtower".to_owned()),
            ..Target::default()
        };

        // Extra file (track 1) with matching ISRC + AcoustID cannot vouch for
        // unverified requested track (track 6).
        let extra_only = Landing {
            audio: vec![
                landed_track(
                    "/dl/01.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "And the Gods Made Love",
                    1,
                    Some(1968),
                    Some(81.0),
                    &["USQX90900001"],
                ),
                landed_track(
                    "/dl/06.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "All Along the Watchtower",
                    6,
                    Some(1968),
                    Some(241.0),
                    &[],
                ),
            ],
            ..Landing::default()
        };
        let heard_extra = HashMap::from([("0".to_owned(), vec!["rec-1".to_owned()])]);
        let (verdict, _) =
            close_album_verdict(&target, &extra_only, rel.clone(), Some(&heard_extra));
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::WeakMatch,
                    ..
                }
            ),
            "extra file must not vouch for requested track: {verdict:?}"
        );

        // Extra paired file with a disjoint ISRC still blocks ISRC proof.
        let extra_disjoint = Landing {
            audio: vec![
                landed_track(
                    "/dl/01.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "And the Gods Made Love",
                    1,
                    Some(1968),
                    Some(81.0),
                    &["GBAYE9999999"],
                ),
                landed_track(
                    "/dl/06.flac",
                    "Jimi Hendrix",
                    Some("Jimi Hendrix"),
                    "Electric Ladyland",
                    "All Along the Watchtower",
                    6,
                    Some(1968),
                    Some(241.0),
                    &["USQX90900006"],
                ),
            ],
            ..Landing::default()
        };
        let (verdict, _) = close_album_verdict(&target, &extra_disjoint, rel, None);
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::WeakMatch,
                    ..
                }
            ),
            "disjoint ISRC on extra paired file must block ISRC proof: {verdict:?}"
        );

        // Single-from-album: album_version runs before artist_mismatch_proof,
        // and extra files with matching album tags cannot bypass AlbumVersionOnly.
        let single_rel = test_release(
            "Prince",
            "When Doves Cry",
            Some("1984"),
            &[
                (
                    "rec-a",
                    "When Doves Cry",
                    1,
                    Some(228_000),
                    &["USWB18400001"],
                ),
                ("rec-b", "17 Days", 2, Some(234_000), &["USWB18400002"]),
                (
                    "rec-c",
                    "When Doves Cry (7\" Edit)",
                    3,
                    Some(220_000),
                    &["USWB18400003"],
                ),
            ],
        );
        let single_target = Target {
            artist_name: "Prince".to_owned(),
            album_title: "When Doves Cry".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            is_track: true,
            recording_mbid: Some("rec-a".to_owned()),
            track_title: Some("When Doves Cry".to_owned()),
            album_copy_proven: true,
            ..Target::default()
        };
        let single_landing = Landing {
            audio: vec![
                landed_track(
                    "/dl/01.flac",
                    "Prince & The Revolution",
                    Some("Prince & The Revolution"),
                    "Purple Rain",
                    "When Doves Cry",
                    1,
                    Some(1984),
                    Some(228.0),
                    &["USWB18400001"],
                ),
                landed_track(
                    "/dl/02.flac",
                    "Prince & The Revolution",
                    Some("Prince & The Revolution"),
                    "When Doves Cry",
                    "17 Days",
                    2,
                    Some(1984),
                    Some(234.0),
                    &["USWB18400002"],
                ),
                landed_track(
                    "/dl/03.flac",
                    "Prince & The Revolution",
                    Some("Prince & The Revolution"),
                    "When Doves Cry",
                    "When Doves Cry (7\" Edit)",
                    3,
                    Some(1984),
                    Some(220.0),
                    &["USWB18400003"],
                ),
            ],
            ..Landing::default()
        };
        let heard_a = HashMap::from([("0".to_owned(), vec!["rec-a".to_owned()])]);
        let (verdict, _) = close_album_verdict(
            &single_target,
            &single_landing,
            single_rel.clone(),
            Some(&heard_a),
        );
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::AlbumVersionOnly,
                    ..
                }
            ),
            "AlbumVersionOnly must not be bypassed: {verdict:?}"
        );

        // Even with album_copy_proven = false, extra files' matching album tags
        // cannot sway the requested file's own album tag check.
        let unproven_target = Target {
            album_copy_proven: false,
            ..single_target
        };
        let (verdict, _) = close_album_verdict(
            &unproven_target,
            &single_landing,
            single_rel,
            Some(&heard_a),
        );
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::WeakMatch,
                    ..
                }
            ),
            "requested file's own mismatched album tag must stay held: {verdict:?}"
        );
    }

    #[test]
    fn upgrade_release_preferred_accepts_same_group_and_rejects_other_group() {
        let target = Target {
            artist_name: "Artist".to_owned(),
            album_title: "Album".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            release_mbid: Some("rel-a".to_owned()),
            edition_mode: EditionMode::AnyOfGroup,
            origin: "upgrade".to_owned(),
            ..Target::default()
        };
        let landing = Landing::default();
        let policy = QualityPolicy::default();

        // Another release in the SAME release group passes PinnedEdition.
        let same_release = droppedneedle_library::matching::Release {
            id: "rel-b".to_owned(),
            release_group_id: "rg-1".to_owned(),
            title: "Album".to_owned(),
            ..droppedneedle_library::matching::Release::default()
        };
        let same_scored = droppedneedle_library::matching::match_release(
            &droppedneedle_library::matching::LocalAlbum::default(),
            &same_release,
            &HashMap::new(),
        );
        let same_group = MatchSummary {
            state: MatchState::Matched,
            found: Some(FoundRelease {
                release: same_release,
                scored: same_scored,
            }),
            considered: vec![("rel-b".to_owned(), 0.0)],
            owned: crate::landing::ports::OwnedTracks::default(),
            album_copies: HashMap::new(),
            set_aside: HashMap::new(),
            other_album: None,
            preferred_group: None,
            sibling_check: SiblingCheck::None,
            single_from_parent: None,
        };
        let subject_same = Subject {
            target: &target,
            landing: &landing,
            policy: &policy,
            matched: Some(&same_group),
            heard: None,
        };
        assert!(matches!(
            PinnedEdition.check(&subject_same),
            Verdict::Accept { .. }
        ));

        // A release from a DIFFERENT release group is rejected as WrongAlbum.
        let other_release = droppedneedle_library::matching::Release {
            id: "rel-other".to_owned(),
            release_group_id: "rg-other".to_owned(),
            title: "Album".to_owned(),
            ..droppedneedle_library::matching::Release::default()
        };
        let other_scored = droppedneedle_library::matching::match_release(
            &droppedneedle_library::matching::LocalAlbum::default(),
            &other_release,
            &HashMap::new(),
        );
        let other_group = MatchSummary {
            found: Some(FoundRelease {
                release: other_release,
                scored: other_scored,
            }),
            ..same_group
        };
        let subject_other = Subject {
            target: &target,
            landing: &landing,
            policy: &policy,
            matched: Some(&other_group),
            heard: None,
        };
        assert!(matches!(
            PinnedEdition.check(&subject_other),
            Verdict::Reject(Rejection {
                code: Reason::WrongAlbum,
                ..
            })
        ));
    }

    #[test]
    fn pinned_tracklist_mismatch_holds_only_on_person_pinned_attempt_and_fails_over_without_quarantine()
     {
        let base_target = Target {
            artist_name: "Artist".to_owned(),
            album_title: "Album (Deluxe)".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            release_mbid: Some("rel-deluxe".to_owned()),
            edition_mode: EditionMode::Pinned,
            origin: "user".to_owned(),
            ..Target::default()
        };
        let landing = Landing::default();
        let policy = QualityPolicy::default();
        let summary = MatchSummary {
            state: MatchState::Contradictory,
            found: None,
            considered: vec![("rel-deluxe".to_owned(), 1.0)],
            owned: crate::landing::ports::OwnedTracks::default(),
            album_copies: HashMap::new(),
            set_aside: HashMap::new(),
            other_album: None,
            preferred_group: None,
            sibling_check: SiblingCheck::TracklistDiffers {
                source_release_id: "rel-standard".to_owned(),
            },
            single_from_parent: None,
        };

        // Person-picked attempt holds with Reason::NotChosenEdition.
        let picked_target = Target {
            picked_by_person: true,
            ..base_target.clone()
        };
        let picked_subject = Subject {
            target: &picked_target,
            landing: &landing,
            policy: &policy,
            matched: Some(&summary),
            heard: None,
        };
        assert!(
            matches!(
                PinnedEdition.check(&picked_subject),
                Verdict::Hold {
                    code: Reason::NotChosenEdition,
                    ..
                }
            ),
            "person-picked tracklist mismatch must hold as NotChosenEdition"
        );

        // Automatic download or failover rejects as NotPinnedEdition with NO quarantine.
        let auto_subject = Subject {
            target: &base_target,
            landing: &landing,
            policy: &policy,
            matched: Some(&summary),
            heard: None,
        };
        assert!(
            matches!(
                PinnedEdition.check(&auto_subject),
                Verdict::Reject(Rejection {
                    code: Reason::NotPinnedEdition,
                    disposition: Disposition::Permanent,
                    quarantine: None,
                    ..
                })
            ),
            "automatic tracklist mismatch must reject without VerifyFailed quarantine"
        );
    }

    #[test]
    fn pinned_different_release_group_still_rejects_and_quarantines() {
        let target = Target {
            artist_name: "Artist".to_owned(),
            album_title: "Album".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            release_mbid: Some("rel-pin".to_owned()),
            edition_mode: EditionMode::Pinned,
            picked_by_person: true,
            origin: "user".to_owned(),
            ..Target::default()
        };
        let landing = Landing::default();
        let policy = QualityPolicy::default();
        let summary = MatchSummary {
            state: MatchState::Contradictory,
            found: None,
            considered: vec![("rel-pin".to_owned(), 1.0)],
            owned: crate::landing::ports::OwnedTracks::default(),
            album_copies: HashMap::new(),
            set_aside: HashMap::new(),
            other_album: Some("rel-wrong-album".to_owned()),
            preferred_group: None,
            sibling_check: SiblingCheck::None,
            single_from_parent: None,
        };
        let subject = Subject {
            target: &target,
            landing: &landing,
            policy: &policy,
            matched: Some(&summary),
            heard: None,
        };
        assert!(
            matches!(
                PinnedEdition.check(&subject),
                Verdict::Reject(Rejection {
                    code: Reason::WrongAlbum,
                    disposition: Disposition::Permanent,
                    quarantine: Some(QuarantineReason::VerifyFailed),
                    ..
                })
            ),
            "different release group on pinned album must still reject as WrongAlbum and quarantine"
        );
    }

    #[test]
    fn wrong_album_handles_self_titled_subtitled_multidisc_and_sequels() {
        let policy = QualityPolicy::default();
        let check = |artist: &str, wanted_album: &str, tagged_album: &str| -> Verdict {
            let target = Target {
                artist_name: artist.to_owned(),
                album_title: wanted_album.to_owned(),
                release_group_mbid: "rg-target".to_owned(),
                ..Target::default()
            };
            let landing = Landing {
                audio: vec![
                    landed_track(
                        "/dl/01.flac",
                        artist,
                        Some(artist),
                        tagged_album,
                        "Track One",
                        1,
                        Some(1975),
                        Some(210.0),
                        &[],
                    ),
                    landed_track(
                        "/dl/02.flac",
                        artist,
                        Some(artist),
                        tagged_album,
                        "Track Two",
                        2,
                        Some(1975),
                        Some(220.0),
                        &[],
                    ),
                ],
                ..Landing::default()
            };
            let subject = Subject {
                target: &target,
                landing: &landing,
                policy: &policy,
                matched: None,
                heard: None,
            };
            WrongAlbum.check(&subject)
        };

        let is_accept = |verdict: &Verdict| matches!(verdict, Verdict::Accept { .. });
        let is_wrong_album = |verdict: &Verdict| {
            matches!(
                verdict,
                Verdict::Reject(Rejection {
                    code: Reason::WrongAlbum,
                    disposition: Disposition::Permanent,
                    quarantine: Some(QuarantineReason::VerifyFailed),
                    ..
                })
            )
        };

        // Self-titled cases
        let v = check("Led Zeppelin", "Led Zeppelin", "Led Zeppelin");
        assert!(is_accept(&v), "self-titled exact match must pass: {v:?}");
        let v = check("Led Zeppelin", "Led Zeppelin", "Led Zeppelin II");
        assert!(
            is_wrong_album(&v),
            "self-titled sequel II must reject: {v:?}"
        );
        let v = check("Led Zeppelin", "Led Zeppelin", "Houses of the Holy");
        assert!(
            is_wrong_album(&v),
            "self-titled different album must reject: {v:?}"
        );

        // Subtitled album passes Phase 1 to Phase 2
        let v = check("Artist", "Album", "Album: The Complete Story");
        assert!(is_accept(&v), "subtitled album must pass Phase 1: {v:?}");

        // Multi-disc markers pass with zero false quarantine
        for disc_tag in ["The Wall (Disc 2)", "The Wall (CD 2)", "The Wall [2 CD]"] {
            let v = check("Pink Floyd", "The Wall", disc_tag);
            assert!(
                is_accept(&v),
                "multi-disc tag '{disc_tag}' must pass without false quarantine: {v:?}"
            );
        }

        // Numbered / Vol. sequels reject
        for sequel in ["Album 2", "Album Vol. 2"] {
            let v = check("Artist", "Album", sequel);
            assert!(
                is_wrong_album(&v),
                "sequel '{sequel}' must reject as WrongAlbum: {v:?}"
            );
        }

        // "Single" noise word folds cleanly
        let v = check("Vana", "Pray", "Pray - Single");
        assert!(is_accept(&v), "Pray - Single must pass: {v:?}");
    }
}
