//! Phase-1 file checks: disk presence, integrity, edition/album guards, quality, and upgrade floor.

use super::super::matching::{MatchSummary, album_tag, file_name_parts, is_various};
use super::super::probe::LandedFile;
use super::super::quality::{RecipeFit, names_format, recipe_fit};
use super::artist_proof::{file_artist_tag, has_unwanted_tribute_marker};
use super::match_checks::words_within;
use super::{
    Disposition, ImportSpec, Subject, Target, Verdict, content_words, folded_words, has_phrase,
    same_word, words,
};
use crate::downloads::quarantine::QuarantineReason;
use crate::reason::Reason;
use droppedneedle_library::matching::score::NAME_GATE;
use droppedneedle_library::matching::strings::{
    artist_dist, artist_subset, string_dist, strip_edition_words,
};

// ---------------------------------------------------------------------------
// File checks.
// ---------------------------------------------------------------------------

/// The client said files landed; something must be there (a local
/// fault: the peer delivered).
pub(super) struct FilesPresent;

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
pub(super) struct SizesMatch;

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
pub(super) struct WalkFinished;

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
pub(super) struct HasAudio;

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
pub(super) struct NotSample;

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
pub(super) struct WrongEdition;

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
pub(super) struct WrongAlbum;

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
pub(super) struct QualityAllowed;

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
        let Some(tier) = super::super::quality::worst(listed) else {
            return Verdict::accept();
        };
        if subject.target.quality_waived
            || super::super::quality::in_range(tier, &policy.quality_min, &policy.quality_max)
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
pub(super) struct RecipeListed;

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
pub(super) struct UpgradeFloor;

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
            super::super::quality::worst(subject.landing.audio.iter().map(|f| f.tier())),
        ) else {
            return Verdict::accept();
        };
        if super::super::quality::beats(tier, held)
            || (subject.policy.has_corrupt_owned && tier == held)
        {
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
