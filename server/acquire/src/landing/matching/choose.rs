//! Candidate recall, edition selection, file planning, and filename parsing.

use std::collections::{HashMap, HashSet};

use super::super::ports::{LandingLibrary, OwnedTracks};
use super::super::probe::{LandedFile, Landing};
use super::super::specs::{Target, album_version};
use super::{
    FoundRelease, MatchState, MatchSummary, PER_GROUP, PRIORITY, SiblingCheck, SingleFromParent,
    TaggedReleaseLookup,
};
use crate::edition::EditionMode;
use droppedneedle_library::identify::providers::GROUP_FETCH;
use droppedneedle_library::identify::sources::ReleaseHit;
use droppedneedle_library::matching::decide::{ACCEPT_TRACK, EDITION_COHORT};
use droppedneedle_library::matching::score::NAME_GATE;
use droppedneedle_library::matching::strings::{
    artist_subset, fold, string_dist, strip_edition_words,
};
use droppedneedle_library::matching::{
    LocalAlbum, Release, ReleaseMatch, match_release, unknown_recordings, usable_mbid,
};
use droppedneedle_providers::RequestPriority;

/// A song request's file from another edition of `release`'s album, as
/// its own tags say: tagged with the album's group and another release,
/// carrying its own recording id, in a format whose tags the import
/// writes. An upgrade replaces a library file and keeps to the album's
/// edition. Answers the release the file's tags name. The landing and a
/// held file's import both read it, so the album's match is left alone
/// either way.
pub fn song_from_another_edition(
    target: &Target,
    file: &LandedFile,
    release: &Release,
) -> Option<String> {
    if !target.is_track || target.origin == crate::dispatch::DispatchOrigin::Upgrade.as_str() {
        return None;
    }
    let tag = &file.tag;
    let same_group = tag
        .musicbrainz_release_group_id
        .as_deref()
        .is_some_and(|tagged| {
            tagged
                .trim()
                .eq_ignore_ascii_case(&release.release_group_id)
        });
    let has_recording = usable_mbid(tag.musicbrainz_recording_id.as_deref(), &mut 0).is_some();
    let tagged = usable_mbid(tag.musicbrainz_release_id.as_deref(), &mut 0)?;
    (same_group
        && has_recording
        && droppedneedle_library::tags::save::writable(file.format)
        && !release.answers_to(&tagged))
    .then_some(tagged)
}

/// For a single the person chose to take from its album: files tagged as
/// a track of the release their tags name, when that release belongs to
/// another group and the track's title agrees with the requested song's,
/// are that album's copy of the song. A recording MusicBrainz has since
/// retired is found by the file's release track id. Their MusicBrainz ids
/// are set aside so they pair with the single by title and length, and the
/// album track's recordings are answered by file index.
pub(super) async fn take_album_copies(
    library: &dyn LandingLibrary,
    target: &Target,
    local: &mut LocalAlbum,
    releases: &[Release],
) -> Result<HashMap<usize, String>, String> {
    let mut copies = HashMap::new();
    if !target.is_track || !target.album_version || target.release_group_mbid.is_empty() {
        return Ok(copies);
    }
    let Some(tagged) = local.tagged_release() else {
        return Ok(copies);
    };
    if releases.iter().any(|release| release.answers_to(&tagged)) {
        return Ok(copies);
    }
    let Some(album) = library
        .release(&tagged, PRIORITY)
        .await
        .map_err(|error| error.0)?
    else {
        return Ok(copies);
    };
    let requested = target.track_title.as_deref().or_else(|| {
        let recording = target.recording_mbid.as_deref()?;
        releases
            .iter()
            .flat_map(|release| &release.tracks)
            .find(|track| track.recording_id.eq_ignore_ascii_case(recording))
            .map(|track| track.title.as_str())
    });
    let Some(requested) = requested else {
        return Ok(copies);
    };
    if album
        .release_group_id
        .eq_ignore_ascii_case(&target.release_group_mbid)
    {
        return Ok(copies);
    }
    for (index, track) in local.tracks.iter_mut().enumerate() {
        let on_album = track
            .release_mbid
            .as_deref()
            .is_some_and(|id| album.answers_to(id));
        let tagged = |id: Option<&str>, on: &str| id.is_some_and(|id| on.eq_ignore_ascii_case(id));
        let recording = album
            .tracks
            .iter()
            .find(|on| tagged(track.recording_mbid.as_deref(), &on.recording_id))
            .or_else(|| {
                album
                    .tracks
                    .iter()
                    .find(|on| tagged(track.release_track_mbid.as_deref(), &on.id))
            })
            .filter(|on| same_song_title(&on.title, requested))
            .map(|on| on.recording_id.to_ascii_lowercase());
        let (true, Some(recording)) = (on_album, recording) else {
            continue;
        };
        track.recording_mbid = None;
        track.release_track_mbid = None;
        track.release_mbid = None;
        copies.insert(index, recording);
    }
    Ok(copies)
}

/// Whether two titles name one song, whatever edition words they carry.
fn same_song_title(a: &str, b: &str) -> bool {
    string_dist(&strip_edition_words(a), &strip_edition_words(b)) <= NAME_GATE
}

/// Whether a single's file that looks like its album's copy
/// ([`album_version`]) is shown to be one by more than its album tag: its
/// own MusicBrainz release group or release names another group, or
/// MusicBrainz lists an album of that title by the requested artist with
/// a track of the file's title. A lookup that fails shows nothing.
pub async fn album_copy_proven(
    library: &dyn LandingLibrary,
    target: &Target,
    landing: &Landing,
    matched: &MatchSummary,
) -> bool {
    let group = target.release_group_mbid.as_str();
    if !target.is_track || target.album_version || group.is_empty() {
        return false;
    }
    let Some(found) = matched.best() else {
        return false;
    };
    let (Some(album), Some(pair)) = (
        album_version(target, landing, found),
        found.requested_pair(target),
    ) else {
        return false;
    };
    let Some(file) = landing.audio.get(pair.local) else {
        return false;
    };
    let other_group =
        |id: &str| usable_mbid(Some(id), &mut 0).is_some_and(|id| !id.eq_ignore_ascii_case(group));
    let tag = &file.tag;
    if tag
        .musicbrainz_release_group_id
        .as_deref()
        .is_some_and(other_group)
    {
        return true;
    }
    if let Some(tagged) = tag
        .musicbrainz_release_id
        .as_deref()
        .and_then(|id| usable_mbid(Some(id), &mut 0))
        .filter(|id| !found.release.answers_to(id))
    {
        match library.release(&tagged, PRIORITY).await {
            Ok(Some(release)) if other_group(&release.release_group_id) => return true,
            Ok(_) => {}
            Err(error) => {
                tracing::debug!(
                    error = error.0,
                    "tagged release unreadable; not proof of an album copy"
                );
            }
        }
    }
    let various = is_various(&target.artist_name);
    let artist = if various {
        ""
    } else {
        target.artist_name.as_str()
    };
    let hits = match library.search(&album, artist, PRIORITY).await {
        Ok(hits) => hits,
        Err(error) => {
            tracing::debug!(
                error = error.0,
                "album search failed; not proof of an album copy"
            );
            return false;
        }
    };
    let Some(hit) = hits
        .iter()
        .filter(|hit| other_group(&hit.release_group_id) && same_song_title(&hit.title, &album))
        .max_by_key(|hit| hit.score)
    else {
        return false;
    };
    let release = match library.release(&hit.id, PRIORITY).await {
        Ok(Some(release)) => release,
        Ok(None) => return false,
        Err(error) => {
            tracing::debug!(
                error = error.0,
                "album release unreadable; not proof of an album copy"
            );
            return false;
        }
    };
    let credit = release.artist_text();
    let same_artist = various
        || string_dist(&credit, &target.artist_name) <= NAME_GATE
        || artist_subset(&target.artist_name, &credit);
    let title = match tag.title.trim() {
        "" => file_name_parts(file).2,
        tagged => tagged.to_owned(),
    };
    same_artist
        && release
            .tracks
            .iter()
            .any(|track| same_song_title(&track.title, &title))
}

/// Whether the person chose the single's album copy for this file, or a
/// 1-track single was proven from its parent album, and AcoustID heard the
/// recording its own tags name.
pub fn heard_own_album_recording(summary: &MatchSummary, file: usize, heard: &[String]) -> bool {
    let from_album_copy = summary.album_copies.get(&file).is_some_and(|own| {
        heard
            .iter()
            .any(|recording| recording.eq_ignore_ascii_case(own))
    });
    let from_single_retag = file == 0
        && matches!(
            &summary.single_from_parent,
            Some(SingleFromParent::Retag {
                parent_recording_id: Some(parent_rec),
                ..
            }) if heard
                .iter()
                .any(|recording| recording.eq_ignore_ascii_case(parent_rec))
        );
    from_album_copy || from_single_retag
}

/// Album tags taggers write when they know none, read as no album tag.
const PLACEHOLDER_ALBUMS: [&str; 2] = ["unknown album", "unknown"];

/// The file's album tag, empty when it is blank or a placeholder.
pub fn album_tag_str(album: &str) -> &str {
    let album = album.trim();
    if PLACEHOLDER_ALBUMS
        .iter()
        .any(|placeholder| album.eq_ignore_ascii_case(placeholder))
    {
        ""
    } else {
        album
    }
}

pub fn album_tag(file: &LandedFile) -> &str {
    album_tag_str(&file.tag.album)
}

/// The ids MusicBrainz merged the files' recording MBIDs into, for every
/// one no candidate carries: a single retired id left unresolved vetoes
/// the release the files are. MusicBrainz is asked at `priority`.
pub async fn merged_recordings(
    library: &dyn LandingLibrary,
    local: &LocalAlbum,
    releases: &[Release],
    priority: RequestPriority,
) -> Result<HashMap<String, String>, String> {
    let mut aliases = HashMap::new();
    for mbid in unknown_recordings(local, releases) {
        if let Some(canonical) = library
            .canonical_recording(&mbid, priority)
            .await
            .map_err(|error| error.0)?
            && canonical != mbid
        {
            aliases.insert(mbid, canonical);
        }
    }
    Ok(aliases)
}

/// What [`recall`] found: the candidates, and for a preferred edition the
/// tagged release MusicBrainz places in another group.
pub(super) struct Recalled {
    pub(super) releases: Vec<Release>,
    pub(super) other_album: Option<String>,
    pub(super) tagged_release: TaggedReleaseLookup,
    pub(super) preferred_group: Option<String>,
}

/// Candidate releases of the requested group. A pinned edition is the
/// only candidate: the files are judged against its tracklist and nothing
/// else. A preferred edition comes first, and its own group counts as the
/// requested one (MusicBrainz may have merged the group asked for). Then
/// the release the files' tags name: when MusicBrainz places it in the
/// group the two are the candidates, and when it places it in another
/// group only the preferred one is, with that release recorded. Files
/// the tags do not settle that make up the preferred edition whole have
/// it as their only candidate. Otherwise: the tagged release, then the
/// group's editions from its listing (closest track count first), else
/// from a title search.
pub(super) async fn recall(
    library: &dyn LandingLibrary,
    target: &Target,
    local: &LocalAlbum,
) -> Result<Recalled, String> {
    let mut releases: Vec<Release> = Vec::new();
    let error = |error: droppedneedle_library::identify::sources::SourceError| error.0;
    let mut preferred_group: Option<String> = None;
    let in_group = |release: &Release, preferred_group: &Option<String>| {
        target.release_group_mbid.is_empty()
            || release
                .release_group_id
                .eq_ignore_ascii_case(&target.release_group_mbid)
            || preferred_group
                .as_deref()
                .is_some_and(|group| release.release_group_id.eq_ignore_ascii_case(group))
    };
    let mut tagged_release = TaggedReleaseLookup::NotChecked;
    if let Some(pinned) = target.release_mbid.as_deref() {
        fetch(
            library.release(pinned, PRIORITY).await.map_err(error)?,
            &mut releases,
        );
        if target.edition_mode == EditionMode::Pinned {
            return Ok(Recalled {
                releases,
                other_album: None,
                tagged_release: TaggedReleaseLookup::NotChecked,
                preferred_group: None,
            });
        }
        preferred_group = releases
            .first()
            .map(|preferred| preferred.release_group_id.clone());
        let only = |releases: Vec<Release>,
                    other_album: Option<String>,
                    tagged_release: TaggedReleaseLookup,
                    preferred_group: Option<String>|
         -> Result<Recalled, String> {
            Ok(Recalled {
                releases,
                other_album,
                tagged_release,
                preferred_group,
            })
        };
        if let Some(tagged) = local.tagged_release() {
            if let Some(known) = releases.iter().find(|known| known.answers_to(&tagged)) {
                let known = known.clone();
                return only(
                    releases,
                    None,
                    TaggedReleaseLookup::checked(Some(known)),
                    preferred_group,
                );
            }
            // A preferred release MusicBrainz did not know is not asked
            // for twice.
            if tagged.eq_ignore_ascii_case(pinned) {
                tagged_release = TaggedReleaseLookup::Checked(None);
            } else {
                match library.release(&tagged, PRIORITY).await.map_err(error)? {
                    Some(found) if in_group(&found, &preferred_group) => {
                        let checked = found.clone();
                        fetch(Some(found), &mut releases);
                        return only(
                            releases,
                            None,
                            TaggedReleaseLookup::checked(Some(checked)),
                            preferred_group,
                        );
                    }
                    Some(found) => {
                        return only(
                            releases,
                            Some(tagged),
                            TaggedReleaseLookup::checked(Some(found)),
                            preferred_group,
                        );
                    }
                    // A release MusicBrainz does not know is no evidence.
                    None => {
                        tagged_release = TaggedReleaseLookup::Checked(None);
                    }
                }
            }
        }
        if releases
            .first()
            .is_some_and(|preferred| makes_up_whole(local, preferred))
        {
            return only(releases, None, tagged_release, preferred_group);
        }
    } else if let Some(tagged) = local.tagged_release() {
        match library.release(&tagged, PRIORITY).await.map_err(error)? {
            Some(found) => {
                if in_group(&found, &preferred_group) {
                    let checked = found.clone();
                    fetch(Some(found), &mut releases);
                    tagged_release = TaggedReleaseLookup::checked(Some(checked));
                } else {
                    tagged_release = TaggedReleaseLookup::checked(Some(found));
                }
            }
            None => {
                tagged_release = TaggedReleaseLookup::Checked(None);
            }
        }
    }
    releases.retain(|release| in_group(release, &preferred_group));
    let mut hits = Vec::new();
    if !target.release_group_mbid.is_empty() {
        hits = library
            .group_releases(&target.release_group_mbid, PRIORITY)
            .await
            .map_err(error)?;
    }
    let listed = !hits.is_empty();
    if !listed && !target.album_title.trim().is_empty() {
        let artist = if is_various(&target.artist_name) {
            ""
        } else {
            target.artist_name.as_str()
        };
        hits = library
            .search(&target.album_title, artist, PRIORITY)
            .await
            .map_err(error)?;
    }
    for id in pick_hits(&hits, target, local.tracks.len(), &releases, listed) {
        fetch(
            library.release(&id, PRIORITY).await.map_err(error)?,
            &mut releases,
        );
    }
    releases.retain(|release| in_group(release, &preferred_group));
    Ok(Recalled {
        releases,
        other_album: None,
        tagged_release,
        preferred_group,
    })
}

/// Whether the files make up `release` whole: every file pairs with one
/// of its tracks, none of its tracks is left over and no file's ids
/// contradict it.
fn makes_up_whole(local: &LocalAlbum, release: &Release) -> bool {
    let scored = match_release(local, release, &HashMap::new());
    scored.unmatched.is_empty() && scored.missing.is_empty() && scored.conflicts.is_empty()
}

/// Keep a fetched release unless it is already in the list.
fn fetch(found: Option<Release>, releases: &mut Vec<Release>) {
    if let Some(release) = found
        && !releases.iter().any(|known| known.id == release.id)
    {
        releases.push(release);
    }
}

/// Group editions worth a tracklist fetch. From the group's listing
/// (`listed`), the closest track count first, then the best score; from a
/// title search, the best score first.
fn pick_hits(
    hits: &[ReleaseHit],
    target: &Target,
    local_tracks: usize,
    known: &[Release],
    listed: bool,
) -> Vec<String> {
    let mut ranked: Vec<&ReleaseHit> = hits
        .iter()
        .filter(|hit| {
            target.release_group_mbid.is_empty()
                || hit
                    .release_group_id
                    .eq_ignore_ascii_case(&target.release_group_mbid)
        })
        .filter(|hit| !known.iter().any(|release| release.answers_to(&hit.id)))
        .collect();
    let gap = |hit: &ReleaseHit| {
        hit.track_count
            .map_or(usize::MAX, |count| (count as usize).abs_diff(local_tracks))
    };
    ranked.sort_by(|a, b| {
        let score = b.score.cmp(&a.score);
        if listed {
            gap(a).cmp(&gap(b)).then(score)
        } else {
            score.then_with(|| gap(a).cmp(&gap(b)))
        }
    });
    ranked
        .into_iter()
        .take(if listed { GROUP_FETCH } else { PER_GROUP })
        .map(|hit| hit.id.clone())
        .collect()
}

/// Score every candidate and pick the edition: the closest conflict-free
/// release by library distance, and among editions within
/// [`EDITION_COHORT`] of it the pinned one, then the one the tags name,
/// then the closest full tracklist (the matching engine's edition rule).
/// A preferred edition gives way to the one the tags name and to one the
/// files make up whole.
/// `aliases` maps retired recording MBIDs to the ones they were merged
/// into.
pub fn choose(
    local: &LocalAlbum,
    releases: Vec<Release>,
    aliases: &HashMap<String, String>,
    target: &Target,
) -> MatchSummary {
    if releases.is_empty() {
        return MatchSummary {
            state: MatchState::NoCandidate,
            found: None,
            considered: Vec::new(),
            owned: OwnedTracks::default(),
            album_copies: HashMap::new(),
            set_aside: HashMap::new(),
            other_album: None,
            preferred_group: None,
            sibling_check: SiblingCheck::None,
            single_from_parent: None,
        };
    }
    let scored: Vec<ReleaseMatch> = releases
        .iter()
        .map(|release| match_release(local, release, aliases))
        .collect();
    let considered = releases
        .iter()
        .zip(&scored)
        .map(|(release, scored)| (release.id.clone(), scored.library_distance()))
        .collect();
    let eligible: Vec<usize> = (0..releases.len())
        .filter(|index| scored[*index].conflicts.is_empty())
        .collect();
    let Some(best) = eligible
        .iter()
        .map(|index| scored[*index].library_distance())
        .min_by(f64::total_cmp)
    else {
        return MatchSummary {
            state: MatchState::Contradictory,
            found: None,
            considered,
            owned: OwnedTracks::default(),
            album_copies: HashMap::new(),
            set_aside: HashMap::new(),
            other_album: None,
            preferred_group: None,
            sibling_check: SiblingCheck::None,
            single_from_parent: None,
        };
    };
    let tagged = local.tagged_release();
    let rank = |index: usize| {
        let release = &releases[index];
        let pinned = target
            .release_mbid
            .as_deref()
            .is_some_and(|pin| release.answers_to(pin));
        let named = tagged.as_deref().is_some_and(|id| release.answers_to(id));
        if target.edition_mode == EditionMode::AnyOfGroup {
            // The tags' release first, then an edition the files make up
            // whole, then the preferred one.
            let complete = scored[index].missing.is_empty();
            (!named, !complete, !pinned)
        } else {
            (!pinned, !named, false)
        }
    };
    let Some(chosen) = eligible
        .iter()
        .copied()
        .filter(|index| scored[*index].library_distance() <= best + EDITION_COHORT)
        .min_by(|a, b| {
            rank(*a)
                .cmp(&rank(*b))
                .then_with(|| {
                    scored[*a]
                        .album_distance()
                        .total_cmp(&scored[*b].album_distance())
                })
                .then_with(|| releases[*a].id.cmp(&releases[*b].id))
        })
    else {
        return MatchSummary {
            state: MatchState::Contradictory,
            found: None,
            considered,
            owned: OwnedTracks::default(),
            album_copies: HashMap::new(),
            set_aside: HashMap::new(),
            other_album: None,
            preferred_group: None,
            sibling_check: SiblingCheck::None,
            single_from_parent: None,
        };
    };
    let mut releases = releases;
    let mut scored = scored;
    MatchSummary {
        state: MatchState::Matched,
        found: Some(FoundRelease {
            release: releases.swap_remove(chosen),
            scored: scored.swap_remove(chosen),
        }),
        considered,
        owned: OwnedTracks::default(),
        album_copies: HashMap::new(),
        set_aside: HashMap::new(),
        other_album: None,
        preferred_group: None,
        sibling_check: SiblingCheck::None,
        single_from_parent: None,
    }
}

/// What happens to each landed file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilePlan {
    /// (landed file, release track) pairs to publish.
    pub import: Vec<(usize, usize)>,
    /// Landed files whose release track the library already holds.
    pub owned: Vec<usize>,
    /// (landed file, release track) pairs too far apart: their tags name
    /// another track. Held for a person.
    pub held: Vec<(usize, usize)>,
    /// Landed files the release does not account for; left out.
    pub extra: Vec<usize>,
    /// Every requested track is now in the library (imported or held
    /// before).
    pub complete: bool,
}

/// Plan the files against the chosen release.
pub fn plan(summary: &MatchSummary, target: &Target, files: usize) -> FilePlan {
    plan_holding(summary, target, files, &HashSet::new())
}

/// [`plan`], holding the paired files in `hold` as well, wherever they
/// would have gone.
pub fn plan_holding(
    summary: &MatchSummary,
    target: &Target,
    files: usize,
    hold: &HashSet<usize>,
) -> FilePlan {
    let Some(found) = summary.best() else {
        return FilePlan {
            extra: (0..files).collect(),
            ..FilePlan::default()
        };
    };
    let mut out = FilePlan::default();
    let requested = if target.is_track {
        found.requested_pair(target).map(|pair| pair.local)
    } else {
        None
    };
    let mut paired = HashSet::new();
    for pair in &found.scored.pairs {
        paired.insert(pair.local);
        if target.is_track && Some(pair.local) != requested {
            out.extra.push(pair.local);
            continue;
        }
        let track = &found.release.tracks[pair.track];
        // A file too far from its track is held even when the library
        // owns that track: it may be another song, and an upgrade must
        // never replace the owned copy with it. An album upgrade adds no
        // track the library lacks, so a mismatched unowned track stays out
        // instead of landing in Held files.
        if pair.distance > ACCEPT_TRACK || hold.contains(&pair.local) {
            if !target.is_track && target.origin == "upgrade" && !summary.owns(track) {
                out.extra.push(pair.local);
            } else {
                out.held.push((pair.local, pair.track));
            }
        } else if summary.owns(track) {
            out.owned.push(pair.local);
        } else {
            out.import.push((pair.local, pair.track));
        }
    }
    out.extra
        .extend((0..files).filter(|index| !paired.contains(index)));
    out.extra.sort_unstable();
    let covered: HashSet<usize> = found
        .scored
        .pairs
        .iter()
        .filter(|pair| {
            out.import.contains(&(pair.local, pair.track)) || out.owned.contains(&pair.local)
        })
        .map(|pair| pair.track)
        .collect();
    out.complete = if target.is_track {
        requested.is_some_and(|local| {
            out.import.iter().any(|(file, _)| *file == local) || out.owned.contains(&local)
        })
    } else {
        let mut audio = found.release.audio_tracks().peekable();
        audio.peek().is_some()
            && audio.all(|(index, track)| covered.contains(&index) || summary.owns(track))
    };
    out
}

/// "03 - Title.flac" -> (None, 3, "Title"); "203 Title.flac" -> disc 2,
/// track 3; a name without a number keeps its whole stem as the title.
pub(in crate::landing) fn file_name_parts(file: &LandedFile) -> (Option<u32>, Option<u32>, String) {
    let stem = file
        .path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    number_and_title(&stem)
}

/// The leading number of a file name as `(disc, track)` plus the title
/// after it. Three digits are disc then track, as older naming wrote
/// them ("101 Title" is disc 1, track 1); a leading zero disc means none.
fn number_and_title(stem: &str) -> (Option<u32>, Option<u32>, String) {
    let trimmed = stem.trim_start();
    let digits: String = trimmed.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || digits.len() > 3 {
        return (None, None, stem.trim().to_owned());
    }
    let rest = trimmed[digits.len()..]
        .trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '.' | '-' | '_' | ')'))
        .trim()
        .to_owned();
    if digits.len() == 3 {
        let disc = digits[..1].parse().ok().filter(|disc| *disc > 0);
        let track = digits[1..].parse().ok().filter(|track| *track > 0);
        // "100" names no track 0: read it as one plain number.
        if track.is_some() {
            return (disc, track, rest);
        }
    }
    (None, digits.parse().ok(), rest)
}

/// A disc number from the containing folder ("CD2", "Disc 3").
pub(super) fn disc_folder(file: &LandedFile) -> Option<u32> {
    disc_in_folder(&file.path.parent()?.file_name()?.to_string_lossy())
}

fn disc_in_folder(folder: &str) -> Option<u32> {
    let words = super::super::specs::words(&folder.to_lowercase());
    for (index, word) in words.iter().enumerate() {
        for prefix in ["cd", "disc", "disk"] {
            if let Some(number) = word.strip_prefix(prefix)
                && !number.is_empty()
            {
                return number.parse().ok();
            }
            if word == prefix {
                return words.get(index + 1).and_then(|next| next.parse().ok());
            }
        }
    }
    None
}

/// The `(disc, track)` a client file name gives, from its leading number
/// and a disc folder: `Album\CD2\03 - Title.flac` is `(2, 3)`. `None`
/// when the name carries no track number.
pub fn position_in_name(filename: &str) -> Option<(u32, u32)> {
    let normalized = filename.replace('\\', "/");
    let path = std::path::Path::new(&normalized);
    let (name_disc, track, _) = number_and_title(&path.file_stem()?.to_string_lossy());
    let disc = name_disc
        .or_else(|| {
            path.parent()
                .and_then(std::path::Path::file_name)
                .and_then(|name| disc_in_folder(&name.to_string_lossy()))
        })
        .unwrap_or(1);
    Some((disc, track?))
}

/// The most common non-empty value.
pub(super) fn most_common<'a>(values: impl Iterator<Item = &'a str>) -> Option<String> {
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

pub(crate) fn is_various(name: &str) -> bool {
    matches!(fold(name).as_str(), "variousartists" | "various" | "va")
}

#[cfg(test)]
mod tests {
    use super::position_in_name;

    #[test]
    fn positions_come_from_names_and_disc_folders() {
        assert_eq!(
            position_in_name(r"@@peer\Album\CD2\03 - Title.flac"),
            Some((2, 3))
        );
        assert_eq!(position_in_name("Album/07. Song.mp3"), Some((1, 7)));
        assert_eq!(position_in_name("Album/cover.jpg"), None);
        assert_eq!(position_in_name("Album/101 Title.flac"), Some((1, 1)));
        assert_eq!(position_in_name("Album/214 - Title.flac"), Some((2, 14)));
    }
}
