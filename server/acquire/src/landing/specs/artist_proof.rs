//! Artist-tag mismatch proof, album-version checks, and untagged artist evidence.

use std::collections::{HashMap, HashSet};

use super::super::matching::{FoundRelease, album_tag, file_name_parts, is_various};
use super::super::probe::{LandedFile, Landing};
use super::match_checks::{artist_conflicts, words_within, wrong_track};
use super::{Target, folded_words};
use droppedneedle_library::matching::decide::{ACCEPT_ALBUM, ACCEPT_TRACK};
use droppedneedle_library::matching::score::{
    LENGTH_GRACE_SECS, LIBRARY_EXCLUDED, NAME_GATE, Support, TrackPair,
};
use droppedneedle_library::matching::strings::{
    artist_dist, artist_subset, fold, isrc_key, string_dist, strip_edition_words,
};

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
    pub(super) fn note(self) -> &'static str {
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

pub(in crate::landing) fn file_artist_tag(file: &LandedFile) -> &str {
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

pub(in crate::landing) fn has_unwanted_tribute_marker(
    text: &str,
    release_artist_words: &[String],
) -> bool {
    let text_words = folded_words(text);
    TRIBUTE_MARKERS.iter().any(|marker| {
        text_words.iter().any(|word| word == marker)
            && !release_artist_words.iter().any(|word| word == marker)
    })
}

pub(in crate::landing) fn normalized_isrcs(raw: &[String]) -> HashSet<String> {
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
    pub(super) fn note(self) -> &'static str {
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
pub(super) fn remote_folders(remote_names: &[String], file: &str) -> Vec<String> {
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

/// The pieces of one folder or file name that can each be a name, as
/// folded words: split at brackets and at " - " (and, separately, at every
/// hyphen and dot, for `Artist-Album-WEB-FLAC` scene names). A piece led
/// by a number ("01 Title", "1994 Album") is also kept without it.
pub(super) fn segments(part: &str) -> Vec<Vec<String>> {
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
pub(super) const NAME_STOP_WORDS: &[&str] = &["the", "a", "an", "and", "of", "feat", "ft"];

/// Whether one piece of the folder names (or, unless the name is only a
/// number, of the file name) is `name`. A name of up to two distinctive
/// words must be a whole piece, or its start ("Daft Punk feat. Pharrell"),
/// with or without a leading "The"; "Punk Goes Pop" is not Daft Punk and
/// "Air Supply" is not Air. A longer name needs most of its distinctive
/// words in one piece ("Tom Petty" for Tom Petty and the Heartbreakers).
pub(super) fn segments_name(folders: &[Vec<String>], stem: &[Vec<String>], name: &str) -> bool {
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
