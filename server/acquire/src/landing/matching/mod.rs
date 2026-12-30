//! Match landed files to the requested release.
//!
//! The library's matching engine does the scoring; this module feeds it
//! the way Lidarr's import does for a grabbed album: candidates restricted
//! to the requested release group (the pinned edition first, then the
//! release the files' tags name, then the group's editions from its
//! listing, or from a title search when the group cannot be listed), and
//! the closest conflict-free edition wins. Recording ids on
//! the files that no candidate carries are looked up first, in case
//! MusicBrainz merged them. Then it plans the files: what imports, what is
//! already in the library, what is held because its tags name another
//! track, and what the release does not account for at all.

use std::collections::{HashMap, HashSet};

use super::ports::{LandingLibrary, OwnedTracks};
use super::probe::{LandedFile, Landing};
use super::specs::{
    Target, file_artist_tag, folded_words, has_unwanted_tribute_marker, normalized_isrcs,
    words_within,
};
use crate::edition::EditionMode;
use droppedneedle_library::matching::decide::{ACCEPT_ALBUM, ACCEPT_TRACK};
use droppedneedle_library::matching::model::credit_text;
use droppedneedle_library::matching::score::{LENGTH_GRACE_SECS, NAME_GATE, TrackPair};
use droppedneedle_library::matching::strings::{
    artist_dist, artist_subset, string_dist, strip_edition_words,
};
use droppedneedle_library::matching::{
    LocalAlbum, LocalTrack, Release, ReleaseMatch, ReleaseTrack, match_release, usable_mbid,
};
use droppedneedle_providers::RequestPriority;

mod choose;

pub(super) use self::choose::file_name_parts;
pub(crate) use self::choose::is_various;
pub use self::choose::{
    FilePlan, album_copy_proven, album_tag, album_tag_str, choose, heard_own_album_recording,
    merged_recordings, plan, plan_holding, position_in_name, song_from_another_edition,
};
use self::choose::{Recalled, disc_folder, most_common, recall, take_album_copies};

/// The landing is background work: nobody waits on it.
const PRIORITY: RequestPriority = RequestPriority::BackgroundSync;

/// Editions of the requested group fetched after a title search, used
/// when the group's own listing is empty.
const PER_GROUP: usize = 3;

/// How the lookup went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchState {
    /// A conflict-free release was scored.
    Matched,
    /// MusicBrainz knows no release of the requested group to compare.
    NoCandidate,
    /// Every candidate is vetoed by the files' own MusicBrainz ids.
    Contradictory,
    /// MusicBrainz could not answer; try again later.
    Unavailable(String),
}

/// The chosen release and how the files scored against it.
#[derive(Debug, Clone)]
pub struct FoundRelease {
    pub release: Release,
    pub scored: ReleaseMatch,
}

/// Outcome of checking whether landed files tagged with another pressing of
/// the same release group are content-equivalent to the pinned edition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SiblingCheck {
    #[default]
    None,
    /// Files are tagged with another pressing of the same release group,
    /// `tagged_release.tracks` has identical track count and canonical
    /// `recording_id`s as `pinned.tracks`, and files will be retagged to `pinned`.
    EquivalentRetag { source_release_id: String },
    /// Same release group and identical tracklist/recordings, but global
    /// `import_write_tags` is off or an audio format is not writable.
    EquivalentReadOnlyTags { source_release_id: String },
    /// Same release group, but tracklist or recordings genuinely differ
    /// (e.g., Standard vs Deluxe, or 1977 Original vs 2011 Remaster).
    TracklistDiffers { source_release_id: String },
}

/// Outcome of checking whether a 1-track single album download landed as
/// the matching song sitting on the artist's non-compilation parent album or EP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SingleFromParent {
    /// Proven by recording MBID, ISRC+length, or clean untagged metadata;
    /// global tag writing is on and format is writable.
    Retag {
        parent_album: String,
        parent_recording_id: Option<String>,
    },
    /// Parent album/EP track by the same artist with matching title and length
    /// (<= 10s), awaiting AcoustID confirmation in `decide_hearing`.
    NeedsHearing {
        parent_album: String,
        parent_recording_id: Option<String>,
    },
    /// Matched parent album/EP track, but `import_write_tags` is off or
    /// format is not writable (must Hold as AlbumVersionOnly, never Reject).
    ReadOnlyTags { parent_album: String },
}

/// The matching outcome the specs read.
#[derive(Debug, Clone)]
pub struct MatchSummary {
    pub state: MatchState,
    pub found: Option<FoundRelease>,
    /// Releases considered and their library distance, for the record.
    pub considered: Vec<(String, f64)>,
    /// Tracks of the group the library already holds.
    pub owned: OwnedTracks,
    /// For a single the person chose to take from its album: files tagged
    /// as a track of another group's release, by file index, with the
    /// recording their tags name. Matched without their ids.
    pub album_copies: HashMap<usize, String>,
    /// For a song request: files of another edition of the album, by file
    /// index, with the release their tags name ([`set_aside_editions`]).
    pub set_aside: HashMap<usize, String>,
    /// For a preferred or pinned edition: the release the files' tags name,
    /// when MusicBrainz places it in another release group.
    pub other_album: Option<String>,
    /// For a preferred edition: the release group MusicBrainz currently places
    /// that preferred edition in (may differ from `target.release_group_mbid`
    /// when the requested group was merged).
    pub preferred_group: Option<String>,
    /// For a pinned album edition: outcome of comparing a majority-tagged
    /// sibling pressing against the pinned release tracklist.
    pub sibling_check: SiblingCheck,
    /// For a 1-track single album download: outcome of accepting the song
    /// from the artist's non-compilation parent album or EP.
    pub single_from_parent: Option<SingleFromParent>,
}

impl MatchSummary {
    /// The scored release, when one was found.
    pub fn best(&self) -> Option<&FoundRelease> {
        self.found.as_ref()
    }

    /// Whether the library already holds this release track.
    pub fn owns(&self, track: &ReleaseTrack) -> bool {
        self.owned
            .release_tracks
            .contains(&track.id.to_ascii_lowercase())
            || self
                .owned
                .recordings
                .contains(&track.recording_id.to_ascii_lowercase())
    }
}

impl FoundRelease {
    /// For a track download, the pair that is the requested track: by
    /// recording MBID, else (on the release acquisition resolved the track
    /// to) by its position there, else by title, else the only pair there
    /// is.
    pub fn requested_pair(&self, target: &Target) -> Option<&TrackPair> {
        let track_of = |pair: &&TrackPair| &self.release.tracks[pair.track];
        let by_position = || {
            let (release, wanted) = target.album_positions.as_ref()?;
            if !self.release.answers_to(release) {
                return None;
            }
            self.scored.pairs.iter().find(|pair| {
                let track = track_of(pair);
                wanted
                    .iter()
                    .any(|at| at.disc == track.disc && at.track == track.position)
            })
        };
        if let Some(recording) = target.recording_mbid.as_deref() {
            return self
                .scored
                .pairs
                .iter()
                .find(|pair| track_of(pair).recording_id.eq_ignore_ascii_case(recording))
                .or_else(by_position);
        }
        if let Some(pair) = by_position() {
            return Some(pair);
        }
        if let Some(title) = target.track_title.as_deref() {
            return self
                .scored
                .pairs
                .iter()
                .filter(|pair| string_dist(&track_of(pair).title, title) <= 0.2)
                .min_by(|a, b| a.distance.total_cmp(&b.distance));
        }
        match self.scored.pairs.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }
}

/// The files as the matching engine sees them. Untagged files fall back
/// to the file name ("03 - Title.flac") and the disc folder ("CD2"), and
/// an untagged album takes the requested names.
/// Those names prove nothing: a download's untagged files import only with
/// other evidence of their artist (`specs::artist_proof`).
pub fn local_album(files: &[LandedFile], target: &Target) -> LocalAlbum {
    let mut dropped = 0;
    let tracks: Vec<LocalTrack> = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let (name_disc, number, name_title) = file_name_parts(file);
            let tag = &file.tag;
            LocalTrack {
                id: index.to_string(),
                title: if tag.title.trim().is_empty() {
                    name_title
                } else {
                    tag.title.trim().to_owned()
                },
                artist: tag.artist.trim().to_owned(),
                track_number: if tag.track_number > 0 {
                    tag.track_number
                } else {
                    number.unwrap_or(0)
                },
                disc_number: if tag.disc_number > 0 {
                    tag.disc_number
                } else {
                    name_disc.or_else(|| disc_folder(file)).unwrap_or(1)
                },
                duration_secs: file.header.duration_seconds,
                duration_measured: file.header.duration_measured,
                recording_mbid: usable_mbid(tag.musicbrainz_recording_id.as_deref(), &mut dropped),
                release_track_mbid: usable_mbid(
                    tag.musicbrainz_release_track_id.as_deref(),
                    &mut dropped,
                ),
                release_mbid: usable_mbid(tag.musicbrainz_release_id.as_deref(), &mut dropped),
                fingerprint_recordings: Vec::new(),
                // Only library identification lets an ISRC overrule ids.
                isrcs: Vec::new(),
            }
        })
        .collect();
    if dropped > 0 {
        tracing::debug!(
            dropped,
            "malformed MusicBrainz ids in tags left out of matching"
        );
    }
    let album_name = most_common(files.iter().map(album_tag));
    let artist_tag = most_common(files.iter().map(|file| {
        file.tag
            .album_artist
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(file.tag.artist.trim())
    }));
    let folder = files.iter().find_map(|file| {
        file.path
            .parent()
            .and_then(|dir| dir.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
    });
    LocalAlbum {
        title: album_name.unwrap_or_else(|| target.album_title.clone()),
        artist: artist_tag.unwrap_or_else(|| target.artist_name.clone()),
        year: files.iter().find_map(|file| file.tag.year).or(target.year),
        is_compilation: files.iter().any(|file| file.tag.compilation),
        tracks,
        folder,
        ..LocalAlbum::default()
    }
}

/// Gather the candidates and score them. MusicBrainz failures come back
/// as [`MatchState::Unavailable`] so the landing waits instead of
/// guessing.
pub async fn find(
    library: &dyn LandingLibrary,
    target: &Target,
    landing: &Landing,
) -> MatchSummary {
    let mut local = local_album(&landing.audio, target);
    let owned = if target.release_group_mbid.is_empty() {
        OwnedTracks::default()
    } else {
        library
            .owned(&target.release_group_mbid, target.planned_album_id())
            .await
    };
    let recalled = async {
        let Recalled {
            releases,
            other_album,
            tagged_release,
            preferred_group,
        } = recall(library, target, &local).await?;
        let album_copies = take_album_copies(library, target, &mut local, &releases).await?;
        let set_aside = set_aside_editions(target, &landing.audio, &mut local, &releases);
        let aliases = merged_recordings(library, &local, &releases, PRIORITY).await?;
        Ok::<_, String>((
            releases,
            aliases,
            album_copies,
            set_aside,
            other_album,
            tagged_release,
            preferred_group,
        ))
    };
    let (
        releases,
        aliases,
        album_copies,
        set_aside,
        other_album,
        recalled_tagged_release,
        preferred_group,
    ) = match recalled.await {
        Ok(recalled) => recalled,
        Err(detail) => {
            return MatchSummary {
                state: MatchState::Unavailable(detail),
                found: None,
                considered: Vec::new(),
                owned,
                album_copies: HashMap::new(),
                set_aside: HashMap::new(),
                other_album: None,
                preferred_group: None,
                sibling_check: SiblingCheck::None,
                single_from_parent: None,
            };
        }
    };
    let pinned_release = (target.edition_mode == EditionMode::Pinned
        && !target.is_track
        && target.release_mbid.is_some())
    .then(|| releases.first().cloned())
    .flatten();
    let recalled_releases: Vec<Release> = if !target.is_track
        && landing.audio.len() == 1
        && releases.iter().any(|release| release.tracks.len() == 1)
    {
        releases.clone()
    } else {
        Vec::new()
    };
    let mut summary = choose(&local, releases, &aliases, target);
    summary.owned = owned;
    summary.album_copies = album_copies;
    summary.set_aside = set_aside;
    summary.other_album = other_album;
    summary.preferred_group = preferred_group;
    let sibling_tagged_release = if let Some(pinned) = pinned_release
        && let Some(tagged) = local.tagged_release()
        && !pinned.answers_to(&tagged)
    {
        check_pinned_sibling(
            library,
            target,
            landing,
            &local,
            pinned,
            &tagged,
            &aliases,
            &mut summary,
        )
        .await
    } else {
        TaggedReleaseLookup::NotChecked
    };
    if !target.is_track
        && landing.audio.len() == 1
        && !recalled_releases.is_empty()
        && !matches!(summary.state, MatchState::Unavailable(_))
        && summary.sibling_check == SiblingCheck::None
    {
        check_single_from_parent(
            library,
            target,
            landing,
            &local,
            &recalled_releases,
            recalled_tagged_release.or(sibling_tagged_release),
            &aliases,
            &mut summary,
        )
        .await;
    }
    summary
}

/// Result of looking up `local.tagged_release()` during [`recall`] or
/// [`check_pinned_sibling`], distinguishing an unchecked MBID from one that
/// already returned `Ok(None)`.
enum TaggedReleaseLookup {
    NotChecked,
    Checked(Option<Box<Release>>),
}

impl TaggedReleaseLookup {
    fn checked(found: Option<Release>) -> Self {
        Self::Checked(found.map(Box::new))
    }

    fn or(self, other: Self) -> Self {
        match self {
            Self::Checked(found) => Self::Checked(found),
            Self::NotChecked => other,
        }
    }
}

/// Check whether a 1-track single album download landed as the same song from
/// the artist's non-compilation parent album or EP across the 4 proof paths
/// (recording MBID, ISRC + length, clean untagged metadata + length, or
/// AcoustID confirmation via `decide_hearing`).
#[allow(clippy::too_many_arguments)]
async fn check_single_from_parent(
    library: &dyn LandingLibrary,
    target: &Target,
    landing: &Landing,
    local: &LocalAlbum,
    recalled_releases: &[Release],
    tagged_release_lookup: TaggedReleaseLookup,
    aliases: &HashMap<String, String>,
    summary: &mut MatchSummary,
) {
    let Some(file) = landing.audio.first() else {
        return;
    };
    let file_artist = file_artist_tag(file);
    if file.tag.compilation || is_various(file_artist) || is_various(&file.tag.artist) {
        return;
    }
    let in_target_group = |group_id: &str| {
        if group_id.is_empty() {
            return false;
        }
        (!target.release_group_mbid.is_empty()
            && group_id.eq_ignore_ascii_case(&target.release_group_mbid))
            || summary
                .preferred_group
                .as_deref()
                .filter(|group| !group.is_empty())
                .is_some_and(|group| group_id.eq_ignore_ascii_case(group))
    };

    // Inspect the file's tagged release (if any) once, reusing any lookup
    // already performed by `recall()` or `check_pinned_sibling()`. If the
    // file is already tagged as a release in the target release group, it is
    // not a parent-album copy and must never activate `SingleFromParent`.
    let mut loaded_tagged_release: Option<Release> = None;
    let mut tagged_in_other_group = false;
    if let Some(tagged) = local.tagged_release() {
        if recalled_releases
            .iter()
            .any(|release| release.answers_to(&tagged))
        {
            return;
        }
        let found = match tagged_release_lookup {
            TaggedReleaseLookup::Checked(found) => found.map(|release| *release),
            TaggedReleaseLookup::NotChecked => match library.release(&tagged, PRIORITY).await {
                Ok(found) => found,
                Err(error) => {
                    summary.state = MatchState::Unavailable(error.0);
                    summary.found = None;
                    summary.single_from_parent = None;
                    return;
                }
            },
        };
        if let Some(release) = found {
            if in_target_group(&release.release_group_id) {
                return;
            }
            if release.is_various_artists()
                || release
                    .secondary_types
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case("compilation"))
            {
                return;
            }
            tagged_in_other_group = true;
            loaded_tagged_release = Some(release);
        }
    }

    let tagged_group_mbid = file
        .tag
        .musicbrainz_release_group_id
        .as_deref()
        .and_then(|id| usable_mbid(Some(id), &mut 0));
    if !tagged_in_other_group && tagged_group_mbid.as_deref().is_some_and(&in_target_group) {
        return;
    }
    let group_tag_in_other_group = tagged_group_mbid
        .as_deref()
        .is_some_and(|group| !target.release_group_mbid.is_empty() && !in_target_group(group));

    let album = album_tag(file);
    let file_title = match file.tag.title.trim() {
        "" => file_name_parts(file).2,
        tagged => tagged.to_owned(),
    };
    if file_title.trim().is_empty() || file_artist.is_empty() {
        return;
    }

    let raw_file_rec = usable_mbid(file.tag.musicbrainz_recording_id.as_deref(), &mut 0);
    let mut resolved_aliases = aliases.clone();
    let file_rec = raw_file_rec.as_ref().map(|id| {
        resolved_aliases
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.clone())
    });
    let file_isrcs = normalized_isrcs(&file.tag.edition.isrcs);
    let writable = target.writes_tags && droppedneedle_library::tags::save::writable(file.format);
    let parent_album_name = if !album.is_empty() {
        album.to_owned()
    } else if let Some(rel) = loaded_tagged_release
        .as_ref()
        .filter(|rel| !rel.title.trim().is_empty())
    {
        rel.title.clone()
    } else {
        "parent album".to_owned()
    };

    let mut looked_up_single_recs: HashSet<String> = HashSet::new();
    let mut best_match: Option<(u8, f64, Release, ReleaseMatch, SingleFromParent)> = None;
    let artists_agree = |have: &str, want: &str| {
        artist_dist(have, want) <= NAME_GATE
            || words_within(have, want)
            || artist_subset(have, want)
    };

    for release in recalled_releases
        .iter()
        .filter(|release| release.tracks.len() == 1)
    {
        if !target.release_group_mbid.is_empty() && !in_target_group(&release.release_group_id) {
            continue;
        }
        let Some(single_track) = release.tracks.first() else {
            continue;
        };
        let album_differs = !album.is_empty()
            && string_dist(
                &strip_edition_words(album),
                &strip_edition_words(&release.title),
            ) > NAME_GATE;
        if !(album_differs || tagged_in_other_group || group_tag_in_other_group) {
            continue;
        }

        let release_artist = release.artist_text();
        let expected_artist = if release_artist.trim().is_empty() {
            target.artist_name.as_str()
        } else {
            release_artist.as_str()
        };
        if expected_artist.trim().is_empty() {
            continue;
        }
        let artist_words = folded_words(expected_artist);
        let has_tribute = has_unwanted_tribute_marker(file_artist, &artist_words)
            || has_unwanted_tribute_marker(&file.tag.artist, &artist_words)
            || file
                .tag
                .album_artist
                .as_deref()
                .is_some_and(|aa| has_unwanted_tribute_marker(aa, &artist_words));
        if has_tribute {
            continue;
        }
        if !artists_agree(file_artist, expected_artist) {
            continue;
        }
        let track_artist = file.tag.artist.trim();
        if !track_artist.is_empty() {
            let single_track_credit = credit_text(&single_track.artists);
            let track_artist_agrees = artists_agree(track_artist, expected_artist)
                || (!single_track_credit.trim().is_empty()
                    && artists_agree(track_artist, &single_track_credit));
            if !track_artist_agrees {
                continue;
            }
        }

        let title_dist = string_dist(
            &strip_edition_words(&file_title),
            &strip_edition_words(&single_track.title),
        );
        if title_dist > NAME_GATE {
            continue;
        }

        let raw_single_rec = single_track.recording_id.trim().to_ascii_lowercase();
        let mut single_rec = resolved_aliases
            .get(&raw_single_rec)
            .cloned()
            .unwrap_or_else(|| raw_single_rec.clone());
        if let Some(f_rec) = file_rec.as_deref()
            && !single_rec.is_empty()
            && !f_rec.eq_ignore_ascii_case(&single_rec)
            && looked_up_single_recs.insert(raw_single_rec.clone())
        {
            match library.canonical_recording(&raw_single_rec, PRIORITY).await {
                Ok(Some(canon)) => {
                    let canon = canon.trim().to_ascii_lowercase();
                    if !canon.is_empty() && canon != raw_single_rec {
                        resolved_aliases.insert(raw_single_rec.clone(), canon.clone());
                        single_rec = canon;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    summary.state = MatchState::Unavailable(error.0);
                    summary.found = None;
                    summary.single_from_parent = None;
                    return;
                }
            }
        }

        let file_dur = file.header.measured_duration_seconds();
        let track_dur = single_track
            .length_ms
            .filter(|ms| *ms > 0)
            .map(|ms| ms as f64 / 1000.0);
        let duration_within_grace = match (file_dur, track_dur) {
            (Some(have), Some(want)) => (have - want).abs() <= LENGTH_GRACE_SECS,
            _ => true,
        };
        let both_known_within_grace = match (file_dur, track_dur) {
            (Some(have), Some(want)) => (have - want).abs() <= LENGTH_GRACE_SECS,
            _ => false,
        };

        let proof1 = file_rec
            .as_deref()
            .is_some_and(|f| !single_rec.is_empty() && f.eq_ignore_ascii_case(&single_rec));
        let track_isrcs = normalized_isrcs(&single_track.isrcs);
        let proof2 = !proof1
            && !file_isrcs.is_empty()
            && !file_isrcs.is_disjoint(&track_isrcs)
            && duration_within_grace;
        let proof4 = file_rec.is_none()
            && (both_known_within_grace || (track_dur.is_none() && title_dist <= 0.15));
        let proof3 = !proof1 && !proof2 && file_rec.is_some() && duration_within_grace;

        let (rank, outcome) = if proof1 {
            let parent_recording_id = raw_file_rec
                .as_ref()
                .filter(|id| !id.eq_ignore_ascii_case(&single_track.recording_id))
                .cloned();
            (
                0u8,
                if writable {
                    SingleFromParent::Retag {
                        parent_album: parent_album_name.clone(),
                        parent_recording_id,
                    }
                } else {
                    SingleFromParent::ReadOnlyTags {
                        parent_album: parent_album_name.clone(),
                    }
                },
            )
        } else if proof2 {
            (
                1u8,
                if writable {
                    SingleFromParent::Retag {
                        parent_album: parent_album_name.clone(),
                        parent_recording_id: file_rec.clone(),
                    }
                } else {
                    SingleFromParent::ReadOnlyTags {
                        parent_album: parent_album_name.clone(),
                    }
                },
            )
        } else if proof4 {
            (
                2u8,
                if writable {
                    SingleFromParent::Retag {
                        parent_album: parent_album_name.clone(),
                        parent_recording_id: None,
                    }
                } else {
                    SingleFromParent::ReadOnlyTags {
                        parent_album: parent_album_name.clone(),
                    }
                },
            )
        } else if proof3 {
            (
                3u8,
                if writable {
                    SingleFromParent::NeedsHearing {
                        parent_album: parent_album_name.clone(),
                        parent_recording_id: file_rec.clone(),
                    }
                } else {
                    SingleFromParent::ReadOnlyTags {
                        parent_album: parent_album_name.clone(),
                    }
                },
            )
        } else {
            continue;
        };

        let mut as_single = local.clone();
        as_single.title = release.title.clone();
        if !release_artist.trim().is_empty() {
            as_single.artist = release_artist;
        }
        as_single.is_compilation = false;
        if let Some(track) = as_single.tracks.first_mut() {
            track.release_mbid = None;
            track.release_track_mbid = None;
            track.recording_mbid = None;
            track.track_number = 1;
            track.disc_number = 1;
        }
        let scored = match_release(&as_single, release, &resolved_aliases);
        let dist = scored.library_distance();
        if dist <= ACCEPT_ALBUM
            && scored.pairs.len() == 1
            && scored.pairs[0].distance <= ACCEPT_TRACK
        {
            let better = best_match
                .as_ref()
                .is_none_or(|(best_rank, best_dist, ..)| {
                    rank < *best_rank || (rank == *best_rank && dist < *best_dist)
                });
            if better {
                best_match = Some((rank, dist, release.clone(), scored, outcome));
            }
        }
    }

    if let Some((_, _, release, scored, outcome)) = best_match {
        summary.state = MatchState::Matched;
        summary.found = Some(FoundRelease { release, scored });
        summary.other_album = None;
        summary.single_from_parent = Some(outcome);
    }
}

/// Compare a majority-tagged sibling pressing directly against `pinned` by
/// track count and canonical MusicBrainz `recording_id` at every position.
#[allow(clippy::too_many_arguments)]
async fn check_pinned_sibling(
    library: &dyn LandingLibrary,
    target: &Target,
    landing: &Landing,
    local: &LocalAlbum,
    pinned: Release,
    tagged: &str,
    aliases: &HashMap<String, String>,
    summary: &mut MatchSummary,
) -> TaggedReleaseLookup {
    let tagged_release = match library.release(tagged, PRIORITY).await {
        Ok(Some(release)) => release,
        Ok(None) => return TaggedReleaseLookup::Checked(None),
        Err(error) => {
            summary.state = MatchState::Unavailable(error.0);
            summary.found = None;
            summary.sibling_check = SiblingCheck::None;
            return TaggedReleaseLookup::Checked(None);
        }
    };
    let same_group = !tagged_release.release_group_id.is_empty()
        && ((!pinned.release_group_id.is_empty()
            && tagged_release
                .release_group_id
                .eq_ignore_ascii_case(&pinned.release_group_id))
            || (!target.release_group_mbid.is_empty()
                && tagged_release
                    .release_group_id
                    .eq_ignore_ascii_case(&target.release_group_mbid)));
    if !same_group {
        summary.other_album = Some(tagged.to_owned());
        return TaggedReleaseLookup::checked(Some(tagged_release));
    }
    let (equivalent, resolved) =
        match releases_content_equivalent(library, &pinned, &tagged_release, aliases).await {
            Ok(outcome) => outcome,
            Err(detail) => {
                summary.state = MatchState::Unavailable(detail);
                summary.found = None;
                summary.sibling_check = SiblingCheck::None;
                return TaggedReleaseLookup::checked(Some(tagged_release));
            }
        };
    if !equivalent {
        summary.sibling_check = SiblingCheck::TracklistDiffers {
            source_release_id: tagged.to_owned(),
        };
        return TaggedReleaseLookup::checked(Some(tagged_release));
    }
    let mut stripped = local.clone();
    for track in &mut stripped.tracks {
        track.release_mbid = None;
        track.release_track_mbid = None;
    }
    let scored = match_release(&stripped, &pinned, &resolved);
    let fits = scored.conflicts.is_empty()
        && scored.missing.is_empty()
        && scored.unmatched.is_empty()
        && scored.library_distance() <= ACCEPT_ALBUM
        && scored
            .pairs
            .iter()
            .all(|pair| pair.distance <= ACCEPT_TRACK);
    if !fits {
        summary.sibling_check = SiblingCheck::TracklistDiffers {
            source_release_id: tagged.to_owned(),
        };
        return TaggedReleaseLookup::checked(Some(tagged_release));
    }
    let all_writable = target.writes_tags
        && landing
            .audio
            .iter()
            .all(|file| droppedneedle_library::tags::save::writable(file.format));
    summary.state = MatchState::Matched;
    summary.found = Some(FoundRelease {
        release: pinned,
        scored,
    });
    summary.other_album = None;
    summary.sibling_check = if all_writable {
        SiblingCheck::EquivalentRetag {
            source_release_id: tagged.to_owned(),
        }
    } else {
        SiblingCheck::EquivalentReadOnlyTags {
            source_release_id: tagged.to_owned(),
        }
    };
    TaggedReleaseLookup::checked(Some(tagged_release))
}

/// Maximum number of `canonical_recording` lookups performed while checking
/// whether two sibling pressings share identical canonical recordings.
const MAX_SIBLING_MERGE_LOOKUPS: usize = 30;

/// Whether `pinned` and `tagged` have the exact same non-empty track count
/// and identical canonical MusicBrainz `recording_id` at every `(disc, position)`.
async fn releases_content_equivalent(
    library: &dyn LandingLibrary,
    pinned: &Release,
    tagged: &Release,
    aliases: &HashMap<String, String>,
) -> Result<(bool, HashMap<String, String>), String> {
    let mut resolved = aliases.clone();
    if pinned.tracks.is_empty() || pinned.tracks.len() != tagged.tracks.len() {
        return Ok((false, resolved));
    }
    let mut pinned_tracks: Vec<&ReleaseTrack> = pinned.tracks.iter().collect();
    let mut tagged_tracks: Vec<&ReleaseTrack> = tagged.tracks.iter().collect();
    pinned_tracks.sort_by_key(|track| (track.disc, track.position));
    tagged_tracks.sort_by_key(|track| (track.disc, track.position));

    let mut looked_up: HashSet<String> = resolved.keys().cloned().collect();
    let mut lookups = 0usize;
    for (p_track, t_track) in pinned_tracks.iter().zip(tagged_tracks.iter()) {
        let p_id = p_track.recording_id.trim().to_ascii_lowercase();
        let t_id = t_track.recording_id.trim().to_ascii_lowercase();
        if p_id.is_empty() || t_id.is_empty() {
            return Ok((false, resolved));
        }
        let mut p_canon = resolved.get(&p_id).cloned().unwrap_or_else(|| p_id.clone());
        let mut t_canon = resolved.get(&t_id).cloned().unwrap_or_else(|| t_id.clone());
        if p_canon == t_canon {
            continue;
        }
        if looked_up.insert(t_id.clone()) {
            if lookups >= MAX_SIBLING_MERGE_LOOKUPS {
                return Ok((false, resolved));
            }
            lookups += 1;
            if let Some(canonical) = library
                .canonical_recording(&t_id, PRIORITY)
                .await
                .map_err(|error| error.0)?
            {
                let canonical = canonical.trim().to_ascii_lowercase();
                if !canonical.is_empty() && canonical != t_id {
                    resolved.insert(t_id.clone(), canonical.clone());
                    t_canon = canonical;
                }
            }
        }
        if p_canon == t_canon {
            continue;
        }
        if looked_up.insert(p_id.clone()) {
            if lookups >= MAX_SIBLING_MERGE_LOOKUPS {
                return Ok((false, resolved));
            }
            lookups += 1;
            if let Some(canonical) = library
                .canonical_recording(&p_id, PRIORITY)
                .await
                .map_err(|error| error.0)?
            {
                let canonical = canonical.trim().to_ascii_lowercase();
                if !canonical.is_empty() && canonical != p_id {
                    resolved.insert(p_id.clone(), canonical.clone());
                    p_canon = canonical;
                }
            }
        }
        if p_canon != t_canon {
            return Ok((false, resolved));
        }
    }
    Ok((true, resolved))
}

/// For a song request with a pinned edition: the files that are the song
/// from another edition of its album ([`song_from_another_edition`]).
/// Their release ids are set aside, so they pair with the pinned release
/// like untagged files, and are filed and tagged as it. Answers each
/// one's release id. Nothing is set aside while the pin did not load.
fn set_aside_editions(
    target: &Target,
    files: &[LandedFile],
    local: &mut LocalAlbum,
    releases: &[Release],
) -> HashMap<usize, String> {
    let mut set_aside = HashMap::new();
    let (Some(_), Some(pinned)) = (target.release_mbid.as_deref(), releases.first()) else {
        return set_aside;
    };
    for (index, (file, track)) in files.iter().zip(local.tracks.iter_mut()).enumerate() {
        if let Some(release) = song_from_another_edition(target, file, pinned) {
            track.release_mbid = None;
            track.release_track_mbid = None;
            set_aside.insert(index, release);
        }
    }
    set_aside
}
