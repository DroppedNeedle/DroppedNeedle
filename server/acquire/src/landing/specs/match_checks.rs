//! Phase-2 match checks: release presence, pinned edition, id agreement, closeness, artist and track checks.

use std::collections::HashSet;

use super::super::matching::{
    FoundRelease, MatchState, MatchSummary, SiblingCheck, SingleFromParent, is_various,
};
use super::super::probe::Landing;
use super::artist_proof::{
    ArtistProof, NAME_STOP_WORDS, album_version, artist_mismatch_proof, artist_proof,
};
use super::{Disposition, ImportSpec, Subject, Target, Verdict, folded_words};
use crate::downloads::quarantine::QuarantineReason;
use crate::edition::EditionMode;
use crate::reason::Reason;
use droppedneedle_library::matching::decide::{ACCEPT_ALBUM, ACCEPT_TRACK};
use droppedneedle_library::matching::model::credit_text;
use droppedneedle_library::matching::score::{NAME_GATE, Support, TrackPair};
use droppedneedle_library::matching::strings::{artist_subset, string_dist, strip_edition_words};

// ---------------------------------------------------------------------------
// Match checks.
// ---------------------------------------------------------------------------

/// A release of the requested group must be found to check against.
pub(super) struct ReleaseFound;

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
pub(super) struct PinnedEdition;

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
pub(super) struct IdsAgree;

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
pub(super) struct CloseAlbumMatch;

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

/// Untagged files import only with evidence of their artist
/// ([`artist_proof`]): without it a file named "01 - The Arrival.flac" by
/// anyone would pass for the requested single.
pub(super) struct ArtistEvidence;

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
pub(super) struct OwnArtist;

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
pub(in crate::landing) fn words_within(left: &str, right: &str) -> bool {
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
pub(super) struct CloseTrackMatch;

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
pub(super) struct FilesAccountedFor;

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
pub(super) struct RightTrack;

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
pub(super) fn wrong_track(
    found: &FoundRelease,
    pair: &TrackPair,
    landing: &Landing,
) -> Option<String> {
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
pub(super) struct NotAlreadyImported;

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
