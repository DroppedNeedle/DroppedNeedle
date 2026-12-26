//! Score one release against one local album.
//!
//! Every local track is compared with every release track (title,
//! position, length, and the MusicBrainz or AcoustID recording when
//! known), the optimal pairing is found, and the album distance adds the
//! album-level penalties plus one entry per paired, missing, and
//! unmatched track. Embedded ids are proof: a local recording MBID that
//! the release does not carry vetoes the release outright. So does a
//! release-track MBID the release the file names does not carry, unless
//! the file's recording MBID places it on that release: then the file's
//! release id outranks its track id, as in Picard, and the track id is set
//! aside as a tagging mistake (the file pairs as it would with no track
//! id, see [`Support::TrackIdElsewhere`]). A length more than 40 s off
//! vetoes a pair when nothing but the description ties it (v2's duration
//! conflict). A fingerprint helps a pair whose recording AcoustID heard,
//! and counts against one only when what it heard sits on a rival
//! candidate ([`heard_on_candidates`]). It never moves a file off a track
//! that clearly fits it (see [`ReleaseMatch::disputed`]): AcoustID holds
//! user-submitted mistakes, often a neighbouring track's recording. When
//! the file's measured length is that track's and not the heard one's,
//! the length settles it (see [`ReleaseMatch::overruled`]).
//!
//! [`match_release_by_isrc`] scores a second way, used only when the ids
//! rule every candidate out: a file whose recording and track ids are on
//! none of the release it names pairs by its ISRC with the tracks of that
//! release that carry it and fit its title and length (see
//! [`Support::Isrc`]).
//!
//! The album title and artist also pass v2's 0.20 gate: a release whose
//! title (edition words aside) or artist is further off than that never
//! identifies on its own, unless the files' own ids prove every track (for
//! the artist, only when one credit contains the other, so a tribute band
//! never passes for the band it covers).

use std::collections::HashMap;

use super::assign::assign;
use super::decide::COMPLETE_TRACK;
use super::distance::Distance;
use super::model::{LocalAlbum, LocalTrack, Release, ReleaseTrack, credit_text};
use super::strings::{
    artist_dist, artist_subset, basic_dist, extract_live_date, isrc_key, string_dist,
    strip_edition_words, strip_featuring_boundary, undecorated,
};
use droppedneedle_providers::musicbrainz::is_valid_mbid;

/// A pair worse than this is better left unmatched (v2's dummy cost).
pub const UNMATCHED_PAIR_COST: f64 = 0.65;
/// Penalties left out of the library distance (and its shares): holding
/// part of an album is normal for files already in the library.
pub const LIBRARY_EXCLUDED: &[&str] = &["missing_tracks"];
/// v2's album title and artist gate.
pub const NAME_GATE: f64 = 0.20;
/// Length differences inside this many seconds cost nothing...
pub const LENGTH_GRACE_SECS: f64 = 10.0;
/// ...and cost everything past this many more (beets and Lidarr).
pub const LENGTH_MAX_SECS: f64 = 30.0;
/// Two lengths within this many seconds can be the same master; further
/// apart they are different audio. The download landing uses the same
/// margin.
pub const SAME_MASTER_SECS: f64 = 3.0;
/// The evidence kind on a file whose fingerprint its length overruled.
pub const FINGERPRINT_OVERRULED: &str = "acoustid_overruled";
/// The evidence kind on a file whose audio names another track of the
/// release than the one its description fits.
pub const FINGERPRINT_DISPUTED: &str = "acoustid_disputed";

/// What ties a local track to its release track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// The embedded recording or release-track MBID.
    EmbeddedId,
    /// The recording MBID, on a file whose release id names this release
    /// and whose track id belongs to another edition. Weaker than
    /// `EmbeddedId`: never proof for the name gate or for credits.
    TrackIdElsewhere,
    /// The file's ISRC, on a file whose release id names this release and
    /// whose recording and track ids are on none of its tracks: the ids
    /// are left out as a tagging mistake. Weaker than `EmbeddedId`: never
    /// proof for the name gate or for credits.
    Isrc,
    /// The audio's AcoustID recordings include the release track's.
    Fingerprint,
    /// Title, position, and length only.
    Description,
}

impl Support {
    pub fn code(self) -> &'static str {
        match self {
            Support::EmbeddedId => "embedded_id",
            Support::TrackIdElsewhere => "track_id_elsewhere",
            Support::Isrc => "isrc",
            Support::Fingerprint => "acoustid",
            Support::Description => "title_position_length",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackPair {
    /// Index into the local tracks.
    pub local: usize,
    /// Index into the release tracks.
    pub track: usize,
    pub distance: f64,
    pub support: Support,
}

/// Why a release is vetoed for one local track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    /// The file's recording MBID is not on this release.
    Recording,
    /// The file names this release but a track id it does not carry.
    ReleaseTrack,
}

impl ConflictKind {
    pub fn code(self) -> &'static str {
        match self {
            ConflictKind::Recording => "recording_mbid_conflict",
            ConflictKind::ReleaseTrack => "release_track_mbid_conflict",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    pub local: usize,
    pub kind: ConflictKind,
}

/// One release scored against one local album.
#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseMatch {
    pub distance: Distance,
    pub pairs: Vec<TrackPair>,
    /// Local tracks left without a release track.
    pub unmatched: Vec<usize>,
    /// Release tracks no local track took.
    pub missing: Vec<usize>,
    pub conflicts: Vec<Conflict>,
    /// The album title and artist pass the name gate (see the module).
    pub names_agree: bool,
    /// Files whose audio names another track of this release than the one
    /// their title clearly fits (within [`COMPLETE_TRACK`] by `basic_dist`,
    /// in full or with bracketed parts and a "feat." tail left out) with
    /// its number or length also fitting. Their fingerprint is set aside
    /// here, so they pair by description, and the release never confirms
    /// by itself.
    pub disputed: Vec<usize>,
    /// Files that would be disputed, but whose measured length (from the
    /// audio header, never a length tag) is within [`SAME_MASTER_SECS`] of
    /// the clearly fitting track they pair with and further than that off
    /// every track their audio names. Their fingerprint is set aside too,
    /// and the release may confirm as if they had none.
    pub overruled: Vec<usize>,
}

impl ReleaseMatch {
    /// The full distance: what ranks editions against each other.
    pub fn album_distance(&self) -> f64 {
        self.distance.normalized()
    }

    /// The distance for files already in the library, where holding only
    /// part of an album is normal: missing tracks do not count.
    pub fn library_distance(&self) -> f64 {
        self.distance.normalized_excluding(LIBRARY_EXCLUDED)
    }

    /// The worst paired track's distance.
    pub fn worst_track(&self) -> f64 {
        self.pairs
            .iter()
            .map(|pair| pair.distance)
            .fold(0.0, f64::max)
    }

    pub fn pair_for(&self, local: usize) -> Option<&TrackPair> {
        self.pairs.iter().find(|pair| pair.local == local)
    }
}

/// Score `release` against `local`. `aliases` maps retired recording
/// MBIDs to the ones MusicBrainz merged them into.
pub fn match_release(
    local: &LocalAlbum,
    release: &Release,
    aliases: &HashMap<String, String>,
) -> ReleaseMatch {
    score(local, release, aliases, false)
}

/// [`match_release`], with a file's ISRC overruling its ids. A file whose
/// release id names `release`, whose recording id is on none of its tracks
/// (merges counted) and whose track id is absent or on none of them pairs
/// only with the tracks that carry one of its ISRCs and fit it: the title
/// within [`COMPLETE_TRACK`], and the length within [`LENGTH_GRACE_SECS`],
/// or the track number when a length is unknown. Its ids then veto
/// nothing. Any other file scores as [`match_release`] scores it, and a
/// file whose track id is on the release keeps its veto.
pub fn match_release_by_isrc(
    local: &LocalAlbum,
    release: &Release,
    aliases: &HashMap<String, String>,
) -> ReleaseMatch {
    score(local, release, aliases, true)
}

fn score(
    local: &LocalAlbum,
    release: &Release,
    aliases: &HashMap<String, String>,
    by_isrc: bool,
) -> ReleaseMatch {
    let various = local.is_compilation || release.is_various_artists();
    let recordings: Vec<Option<FileRecording>> = local
        .tracks
        .iter()
        .map(|track| file_recording(track, aliases))
        .collect();
    let claims_release = |track: &LocalTrack| {
        track
            .release_mbid
            .as_deref()
            .is_some_and(|mbid| release.answers_to(mbid))
    };
    let on_release = |recording: &FileRecording| {
        release
            .tracks
            .iter()
            .any(|candidate| recording.is(&candidate.recording_id))
    };
    // A track id the release the file names does not carry: a veto, unless
    // the file's recording is on the release, which sets the id aside.
    let foreign_track_id = |track: &LocalTrack| {
        track.release_track_mbid.as_deref().is_some_and(|id| {
            claims_release(track)
                && !release
                    .tracks
                    .iter()
                    .any(|candidate| candidate.id.eq_ignore_ascii_case(id))
        })
    };
    // A track id the release the file names does not carry: a veto, unless
    // the file's recording is on the release, OR the file has no recording id
    // and its title + duration closely match a unique track on this release
    // (waived only for that specific track column).
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TrackIdWaiver {
        None,
        AnyColumn,
        OnlyColumn(usize),
    }
    let unique_title_length_match = |track: &LocalTrack| -> Option<usize> {
        let mut matches = release.tracks.iter().enumerate().filter(|(_, candidate)| {
            let length_fits = match (track.measured_duration_secs(), candidate.length_ms) {
                (Some(seconds), Some(length_ms)) => {
                    (seconds - length_ms as f64 / 1000.0).abs() <= LENGTH_GRACE_SECS
                }
                _ => false,
            };
            title_fits(&track.title, &candidate.title) && length_fits
        });
        let (column, _) = matches.next()?;
        matches.next().is_none().then_some(column)
    };
    let set_aside: Vec<TrackIdWaiver> = local
        .tracks
        .iter()
        .zip(&recordings)
        .map(|(track, recording)| {
            if !foreign_track_id(track) {
                TrackIdWaiver::None
            } else if recording.as_ref().is_some_and(on_release) {
                TrackIdWaiver::AnyColumn
            } else if recording.is_none()
                && let Some(column) = unique_title_length_match(track)
            {
                TrackIdWaiver::OnlyColumn(column)
            } else {
                TrackIdWaiver::None
            }
        })
        .collect();
    // The tracks each file's ISRC places it on, where its ids are
    // overruled; empty for every other file.
    let isrc_tracks: Vec<Vec<usize>> = local
        .tracks
        .iter()
        .zip(&recordings)
        .map(|(track, recording)| {
            let overruled = by_isrc
                && claims_release(track)
                && recording.as_ref().is_some_and(|found| !on_release(found))
                && (track.release_track_mbid.is_none() || foreign_track_id(track));
            if overruled {
                tracks_by_isrc(track, release)
            } else {
                Vec::new()
            }
        })
        .collect();
    let unheard: Vec<usize> = local
        .tracks
        .iter()
        .zip(&recordings)
        .enumerate()
        .filter(|(_, (track, recording))| recording.is_none() && audio_disputes(track, release))
        .map(|(row, _)| row)
        .collect();
    let mut pair_costs: HashMap<(usize, usize), (f64, Support)> = HashMap::new();
    for (row, track) in local.tracks.iter().enumerate() {
        let heard: &[String] = if unheard.contains(&row) {
            &[]
        } else {
            &track.fingerprint_recordings
        };
        for (column, candidate) in release.tracks.iter().enumerate() {
            let file_recording = if !isrc_tracks[row].is_empty() {
                if !isrc_tracks[row].contains(&column) {
                    continue;
                }
                RecordingId::OverruledByIsrc
            } else {
                match recordings[row].as_ref() {
                    Some(recording) => RecordingId::Binding(recording),
                    None => RecordingId::Absent,
                }
            };
            let waived_here = match set_aside[row] {
                TrackIdWaiver::None => false,
                TrackIdWaiver::AnyColumn => true,
                TrackIdWaiver::OnlyColumn(target) => target == column,
            };
            let track_id = if waived_here || !isrc_tracks[row].is_empty() {
                TrackId::SetAside
            } else if claims_release(track) {
                TrackId::Binding
            } else {
                TrackId::Ignored
            };
            if let Some(scored) =
                track_distance(track, file_recording, heard, track_id, candidate, various)
            {
                pair_costs.insert((row, column), scored);
            }
        }
    }
    let assignment = assign(
        local.tracks.len(),
        release.tracks.len(),
        UNMATCHED_PAIR_COST,
        |row, column| pair_costs.get(&(row, column)).map(|(cost, _)| *cost),
    );

    let mut pairs = Vec::new();
    let mut unmatched = Vec::new();
    let mut taken = vec![false; release.tracks.len()];
    for (row, column) in assignment.into_iter().enumerate() {
        match column.and_then(|column| pair_costs.get(&(row, column)).map(|cost| (column, cost))) {
            Some((column, (cost, support))) => {
                taken[column] = true;
                pairs.push(TrackPair {
                    local: row,
                    track: column,
                    distance: *cost,
                    support: *support,
                });
            }
            None => unmatched.push(row),
        }
    }
    let missing: Vec<usize> = (0..release.tracks.len())
        .filter(|index| !taken[*index])
        .collect();
    let (overruled, disputed): (Vec<usize>, Vec<usize>) = unheard.into_iter().partition(|row| {
        let paired = pairs
            .iter()
            .find(|pair| pair.local == *row)
            .map(|pair| &release.tracks[pair.track]);
        length_overrules(&local.tracks[*row], release, paired)
    });

    let mut conflicts = Vec::new();
    for (row, track) in local.tracks.iter().enumerate() {
        // An overruled file sets its ids aside only on the track its ISRC
        // gave it; left without one, its ids veto as before.
        if !isrc_tracks[row].is_empty() && pairs.iter().any(|pair| pair.local == row) {
            continue;
        }
        if let Some(recording) = recordings[row].as_ref()
            && !on_release(recording)
        {
            conflicts.push(Conflict {
                local: row,
                kind: ConflictKind::Recording,
            });
        } else if foreign_track_id(track) {
            let waived = match set_aside[row] {
                TrackIdWaiver::None => false,
                TrackIdWaiver::AnyColumn => true,
                TrackIdWaiver::OnlyColumn(target) => pairs
                    .iter()
                    .any(|pair| pair.local == row && pair.track == target),
            };
            if !waived {
                conflicts.push(Conflict {
                    local: row,
                    kind: ConflictKind::ReleaseTrack,
                });
            }
        }
    }

    let mut distance = Distance::default();
    if !various && !local.artist.trim().is_empty() {
        distance.add("artist", artist_dist(&local.artist, &release.artist_text()));
    }
    if !local.title.trim().is_empty() {
        distance.add_string("album", &local.title, &release.title);
    }
    if let Some(year) = local.year
        && release.year().is_some()
    {
        let min_delta = [release.year(), release.original_year()]
            .into_iter()
            .flatten()
            .map(|candidate| year.abs_diff(candidate))
            .min();
        if let Some(delta) = min_delta {
            distance.add("year", (delta as f64 / 2.0).min(1.0));
        }
    }
    let local_live_date = extract_live_date(&local.title).or_else(|| {
        local.folder.as_deref().and_then(|folder| {
            let leaf = folder.rsplit(['/', '\\']).next().unwrap_or(folder);
            extract_live_date(leaf)
        })
    });
    let release_live_date = extract_live_date(&release.title).or_else(|| {
        release
            .disambiguation
            .as_deref()
            .and_then(extract_live_date)
    });
    if let (Some(local_date), Some(release_date)) = (local_live_date, release_live_date)
        && local_date != release_date
    {
        distance.add_bool("live_date", true);
    }
    if !release.media.is_empty() {
        let mismatch = local.max_disc() > release.media.len()
            || local
                .hints
                .total_discs
                .is_some_and(|total| total as usize != release.media.len());
        distance.add_bool("media_count", mismatch);
    }
    if let Some(tagged) = local.tagged_release() {
        distance.add_bool("album_id", !release.answers_to(&tagged));
    }
    for pair in &pairs {
        distance.add("tracks", pair.distance);
    }
    for _ in &missing {
        distance.add("missing_tracks", 1.0);
    }
    for _ in &unmatched {
        distance.add("unmatched_tracks", 1.0);
    }
    let names_agree = names_agree(local, release, various, &pairs);
    ReleaseMatch {
        distance,
        pairs,
        unmatched,
        missing,
        conflicts,
        names_agree,
        disputed,
        overruled,
    }
}

/// The file's description clearly fits a track of `release` its audio
/// does not name, and no track the audio names fits it as well: a title
/// at least as close, and the file's number wherever that track has it.
/// "Interlude 1" and "Interlude 2" both pass the title gate, so the
/// heard one must also match as closely as the other.
fn audio_disputes(local: &LocalTrack, release: &Release) -> bool {
    let (named, other): (Vec<&ReleaseTrack>, Vec<&ReleaseTrack>) = release
        .tracks
        .iter()
        .partition(|candidate| hears(local, candidate));
    let fitting: Vec<&ReleaseTrack> = other
        .into_iter()
        .filter(|candidate| clearly_fits(local, candidate))
        .collect();
    let fits_as_well = |heard: &ReleaseTrack| {
        clearly_fits(local, heard)
            && fitting.iter().all(|rival| {
                title_dist(&local.title, &heard.title) <= title_dist(&local.title, &rival.title)
                    && (index_fits(local, rival) != Some(true)
                        || index_fits(local, heard) == Some(true))
            })
    };
    !named.is_empty() && !fitting.is_empty() && !named.iter().any(|heard| fits_as_well(heard))
}

/// Whether the file's audio names `candidate`'s recording.
fn hears(local: &LocalTrack, candidate: &ReleaseTrack) -> bool {
    local
        .fingerprint_recordings
        .iter()
        .any(|id| id.eq_ignore_ascii_case(&candidate.recording_id))
}

/// A file its audio disputes, settled by its measured length: within
/// [`SAME_MASTER_SECS`] of the unheard track it pairs with, which clearly
/// fits it, and further than that off every track its audio names. An
/// unknown or estimated length on either side settles nothing.
fn length_overrules(local: &LocalTrack, release: &Release, paired: Option<&ReleaseTrack>) -> bool {
    let (Some(seconds), Some(own)) = (local.measured_duration_secs(), paired) else {
        return false;
    };
    let near = |track: &ReleaseTrack| {
        track
            .length_ms
            .map(|length_ms| (seconds - length_ms as f64 / 1000.0).abs() <= SAME_MASTER_SECS)
    };
    let mut heard = release
        .tracks
        .iter()
        .filter(|candidate| hears(local, candidate))
        .peekable();
    !hears(local, own)
        && clearly_fits(local, own)
        && near(own) == Some(true)
        && heard.peek().is_some()
        && heard.all(|candidate| near(candidate) == Some(false))
}

/// The file's title matches the track's within [`COMPLETE_TRACK`], in full
/// or without the decorations either side adds ("(Remaster)", "(LP
/// Version)", "feat. X"), and its number or length fits too. A prefix
/// such as "0101 Cluster One" is not a decoration: such a file stays for
/// its audio to settle.
fn clearly_fits(local: &LocalTrack, candidate: &ReleaseTrack) -> bool {
    let length_fits = match (local.measured_duration_secs(), candidate.length_ms) {
        (Some(seconds), Some(length_ms)) => {
            (seconds - length_ms as f64 / 1000.0).abs() <= LENGTH_GRACE_SECS
        }
        _ => false,
    };
    title_fits(&local.title, &candidate.title)
        && (index_fits(local, candidate) == Some(true) || length_fits)
}

/// The release tracks that carry one of the file's ISRCs and fit it: the
/// title as [`clearly_fits`] reads it, and the length within
/// [`LENGTH_GRACE_SECS`] when both are known, else the track number. An
/// ISRC MusicBrainz also put on an edit or a longer mix stays apart.
fn tracks_by_isrc(local: &LocalTrack, release: &Release) -> Vec<usize> {
    let keys: Vec<String> = local.isrcs.iter().filter_map(|raw| isrc_key(raw)).collect();
    if keys.is_empty() {
        return Vec::new();
    }
    release
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            candidate
                .isrcs
                .iter()
                .filter_map(|raw| isrc_key(raw))
                .any(|key| keys.contains(&key))
        })
        .filter(|(_, candidate)| {
            let length_fits = match (local.measured_duration_secs(), candidate.length_ms) {
                (Some(seconds), Some(length_ms)) => {
                    (seconds - length_ms as f64 / 1000.0).abs() <= LENGTH_GRACE_SECS
                }
                _ => index_fits(local, candidate) == Some(true),
            };
            title_fits(&local.title, &candidate.title) && length_fits
        })
        .map(|(column, _)| column)
        .collect()
}

fn title_fits(file: &str, track: &str) -> bool {
    if basic_dist(file, track) <= COMPLETE_TRACK {
        return true;
    }
    let (bare_file, bare_track) = (undecorated(file), undecorated(track));
    !bare_file.is_empty()
        && !bare_track.is_empty()
        && basic_dist(&bare_file, &bare_track) <= COMPLETE_TRACK
}

/// Whether the file's track number is the track's; `None` when the file
/// has none.
fn index_fits(local: &LocalTrack, candidate: &ReleaseTrack) -> Option<bool> {
    (local.track_number > 0).then(|| {
        let on_medium =
            local.disc_number.max(1) == candidate.disc && local.track_number == candidate.position;
        on_medium || local.track_number == candidate.absolute_position
    })
}

/// v2's title and artist gate, with its proof escapes.
fn names_agree(local: &LocalAlbum, release: &Release, various: bool, pairs: &[TrackPair]) -> bool {
    let proven = !local.tracks.is_empty()
        && (0..local.tracks.len()).all(|index| {
            pairs
                .iter()
                .any(|pair| pair.local == index && pair.support == Support::EmbeddedId)
        });
    let title_ok = string_dist(
        &strip_edition_words(&local.title),
        &strip_edition_words(&release.title),
    ) <= NAME_GATE
        || proven;
    let release_artist = release.artist_text();
    let artist_ok = various
        || local.artist.trim().is_empty()
        || artist_dist(&local.artist, &release_artist) <= NAME_GATE
        || (proven && artist_subset(&local.artist, &release_artist));
    title_ok && artist_ok
}

/// Most recording MBIDs looked up for merges per album: one per file of
/// the largest albums.
pub const MERGE_LOOKUPS: usize = 100;

/// The files' recording MBIDs to look up for merges, lowercased, each
/// once, in file order, at most [`MERGE_LOOKUPS`]: one no candidate in
/// `releases` carries, or one the release its file names (when fetched)
/// lacks. MusicBrainz may have merged it into a recording that release
/// carries, while another release still lists the old id; until that is
/// looked up each one vetoes the release. A tag that is not a MusicBrainz
/// id is left out: MusicBrainz would refuse it, and it stays a plain
/// conflict.
pub fn unknown_recordings(local: &LocalAlbum, releases: &[Release]) -> Vec<String> {
    if releases.is_empty() {
        return Vec::new();
    }
    let carries = |release: &Release, mbid: &str| {
        release
            .tracks
            .iter()
            .any(|candidate| candidate.recording_id.eq_ignore_ascii_case(mbid))
    };
    let mut unknown: Vec<String> = Vec::new();
    for track in &local.tracks {
        let Some(mbid) = file_recording(track, &HashMap::new()).map(|found| found.raw) else {
            continue;
        };
        let named_lacks = track.release_mbid.as_deref().is_some_and(|named| {
            releases
                .iter()
                .find(|release| release.answers_to(named))
                .is_some_and(|release| !carries(release, &mbid))
        });
        let carried = releases.iter().any(|release| carries(release, &mbid));
        if (!carried || named_lacks) && is_valid_mbid(&mbid) && !unknown.contains(&mbid) {
            unknown.push(mbid);
        }
    }
    unknown.truncate(MERGE_LOOKUPS);
    unknown
}

/// The AcoustID recordings heard per file (`heard`, keyed by local track
/// id) that some release in `releases` carries. A fingerprint confirms a
/// pair when it names the pair's recording, and counts against a pair only
/// when it names a recording a rival track carries. A recording no
/// candidate has says nothing: AcoustID links many reissues and remasters
/// to an older one.
pub fn heard_on_candidates(
    heard: &HashMap<String, Vec<String>>,
    releases: &[Release],
) -> HashMap<String, Vec<String>> {
    let carried = |recording: &str| {
        releases.iter().any(|release| {
            release
                .tracks
                .iter()
                .any(|track| track.recording_id.eq_ignore_ascii_case(recording))
        })
    };
    heard
        .iter()
        .filter_map(|(file, recordings)| {
            let placed: Vec<String> = recordings
                .iter()
                .filter(|recording| carried(recording))
                .cloned()
                .collect();
            (!placed.is_empty()).then(|| (file.clone(), placed))
        })
        .collect()
}

/// A file's recording id as tagged and the id MusicBrainz merged it into
/// (the same id when it was not merged), both lowercase.
#[derive(Debug, Clone)]
struct FileRecording {
    raw: String,
    canonical: String,
}

impl FileRecording {
    /// A release track agrees with the file when its recording is either.
    fn is(&self, recording_id: &str) -> bool {
        self.raw.eq_ignore_ascii_case(recording_id)
            || self.canonical.eq_ignore_ascii_case(recording_id)
    }
}

fn file_recording(track: &LocalTrack, aliases: &HashMap<String, String>) -> Option<FileRecording> {
    let raw = track.recording_mbid.as_deref()?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    let canonical = aliases.get(&raw).cloned().unwrap_or_else(|| raw.clone());
    Some(FileRecording { raw, canonical })
}

/// How a file's recording id counts against one release track.
#[derive(Debug, Clone, Copy)]
enum RecordingId<'a> {
    /// The track must carry it.
    Binding(&'a FileRecording),
    /// The file has none.
    Absent,
    /// It is on none of the release the file names, and the file's ISRC
    /// places it on this track: the id is left out.
    OverruledByIsrc,
}

/// How a file's release-track id counts against one release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackId {
    /// The file names this release: its track id picks the track.
    Binding,
    /// The file names this release, but its track id belongs to another
    /// edition while its recording is on this one: the id is left out.
    SetAside,
    /// The file names another release (or none): its track id says
    /// nothing here.
    Ignored,
}

/// What the movements a release names after its work's title cost, as a
/// share of their plain distance: the weight beets gives a bracketed
/// suffix.
const MOVEMENT_WEIGHT: f64 = 0.3;

/// A file's title against a release track's. MusicBrainz writes a
/// multi-part piece as "Work: I. Movement / II. Movement" ("Close to the
/// Edge: I. The Solid Time of Change / ..."), where a file often names the
/// work alone: the part before the colon is compared too, and the
/// movements cost [`MOVEMENT_WEIGHT`] of what they would.
fn title_dist(file: &str, track: &str) -> f64 {
    let full = string_dist(file, track);
    match track.split_once(':') {
        Some((work, _)) if !file.contains(':') && !work.trim().is_empty() => {
            let work_only = string_dist(file, work);
            full.min(work_only + MOVEMENT_WEIGHT * (full - work_only).max(0.0))
        }
        _ => full,
    }
}

/// One pair's normalized distance, or `None` when ids rule it out.
/// `heard` is the file's fingerprint recordings, or none when set aside.
fn track_distance(
    local: &LocalTrack,
    recording: RecordingId<'_>,
    heard: &[String],
    track_id: TrackId,
    candidate: &ReleaseTrack,
    various: bool,
) -> Option<(f64, Support)> {
    let mut distance = Distance::default();
    let mut support = Support::Description;
    if let Some(release_track) = local.release_track_mbid.as_deref()
        && track_id == TrackId::Binding
    {
        if !release_track.eq_ignore_ascii_case(&candidate.id) {
            return None;
        }
        support = Support::EmbeddedId;
    }
    match recording {
        RecordingId::Binding(recording) => {
            if !recording.is(&candidate.recording_id) {
                return None;
            }
            distance.add_bool("recording_id", false);
            support = if track_id == TrackId::SetAside {
                Support::TrackIdElsewhere
            } else {
                Support::EmbeddedId
            };
        }
        RecordingId::OverruledByIsrc => {
            distance.add_bool("recording_id", false);
            support = Support::Isrc;
        }
        RecordingId::Absent if !heard.is_empty() => {
            // Every heard recording sits on some candidate: one that is not
            // this track's is a rival's, and counts against the pair.
            let heard = heard
                .iter()
                .any(|id| id.eq_ignore_ascii_case(&candidate.recording_id));
            distance.add_bool("recording_id", !heard);
            if heard && support == Support::Description {
                support = Support::Fingerprint;
            } else if track_id == TrackId::SetAside && support == Support::Description {
                support = Support::TrackIdElsewhere;
            }
        }
        RecordingId::Absent => {
            if track_id == TrackId::SetAside {
                support = Support::TrackIdElsewhere;
            }
        }
    }
    distance.add("track_title", title_dist(&local.title, &candidate.title));
    if !local.artist.trim().is_empty() {
        let release_artist = credit_text(&candidate.artists);
        if various {
            distance.add("track_artist", artist_dist(&local.artist, &release_artist));
        } else if !release_artist.is_empty() {
            fn strip_the(name: &str) -> &str {
                let trimmed = name.trim();
                if trimmed
                    .as_bytes()
                    .get(..4)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"the "))
                {
                    trimmed[4..].trim()
                } else {
                    trimmed
                }
            }
            let solo_artist_dist = artist_dist(
                strip_the(strip_featuring_boundary(&local.artist)),
                strip_the(strip_featuring_boundary(&release_artist)),
            );
            if solo_artist_dist > 0.0 {
                distance.add("track_artist_solo", solo_artist_dist);
            }
        }
    }
    if let Some(fits) = index_fits(local, candidate) {
        distance.add_bool("track_index", !fits);
    }
    if let (Some(seconds), Some(length_ms)) = (local.measured_duration_secs(), candidate.length_ms)
    {
        let gap = (seconds - length_ms as f64 / 1000.0).abs();
        let enforce_length_veto = matches!(support, Support::Description | Support::Isrc)
            || (support == Support::TrackIdElsewhere && matches!(recording, RecordingId::Absent));
        if enforce_length_veto && gap > LENGTH_GRACE_SECS + LENGTH_MAX_SECS {
            return None;
        }
        distance.add_ratio(
            "track_length",
            (gap - LENGTH_GRACE_SECS).max(0.0),
            LENGTH_MAX_SECS,
        );
    }
    Some((distance.normalized(), support))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release_of(tracks: &[(&str, u64)]) -> Release {
        Release {
            id: "release".to_owned(),
            release_group_id: "group".to_owned(),
            title: "Night Shift".to_owned(),
            tracks: tracks
                .iter()
                .zip(1..)
                .map(|((title, seconds), position)| ReleaseTrack {
                    id: format!("track-{position}"),
                    recording_id: format!("recording-{position}"),
                    title: (*title).to_owned(),
                    disc: 1,
                    position,
                    absolute_position: position,
                    length_ms: Some(seconds * 1000),
                    ..ReleaseTrack::default()
                })
                .collect(),
            ..Release::default()
        }
    }

    /// One file against `release`: its title, number, measured length and
    /// the track position AcoustID heard.
    fn one_file(
        release: &Release,
        title: &str,
        number: u32,
        seconds: f64,
        heard: u32,
    ) -> ReleaseMatch {
        let local = LocalAlbum {
            title: "Night Shift".to_owned(),
            tracks: vec![LocalTrack {
                id: "t1".to_owned(),
                title: title.to_owned(),
                track_number: number,
                disc_number: 1,
                duration_secs: Some(seconds),
                duration_measured: true,
                fingerprint_recordings: vec![format!("recording-{heard}")],
                ..LocalTrack::default()
            }],
            ..LocalAlbum::default()
        };
        match_release(&local, release, &HashMap::new())
    }

    /// "(Remaster)", "(LP Version)" and "feat." do not stop a title from
    /// clearly fitting its plain track, so audio naming a neighbour of the
    /// same length never moves the file. A track whose title fits better,
    /// such as the remix, still wins over the plain one.
    #[test]
    fn a_decorated_title_still_holds_its_track() {
        let release = release_of(&[
            ("Night Drive", 200),
            ("Night Drive (Remix)", 200),
            ("Daybreak", 200),
        ]);
        for title in [
            "Night Drive (Remaster)",
            "Night Drive (LP Version)",
            "Night Drive (feat. Ana Lee)",
        ] {
            let matched = one_file(&release, title, 1, 200.0, 3);
            assert_eq!(matched.disputed, vec![0], "{title}");
            assert_eq!(matched.pair_for(0).map(|pair| pair.track), Some(0));
        }
        let remix = one_file(&release, "Night Drive (Remix)", 0, 200.0, 1);
        assert_eq!(remix.disputed, vec![0]);
        assert_eq!(remix.pair_for(0).map(|pair| pair.track), Some(1));
    }

    /// A file whose measured length is its own track's and more than
    /// [`SAME_MASTER_SECS`] off the track AcoustID heard overrules the
    /// fingerprint: it stays on its track without holding the release.
    /// When the heard track is as long, the dispute stands.
    #[test]
    fn the_measured_length_overrules_a_fingerprint() {
        let release = release_of(&[("Night Drive", 200), ("Daybreak", 240)]);
        let matched = one_file(&release, "Night Drive", 1, 200.5, 2);
        assert!(matched.disputed.is_empty());
        assert_eq!(matched.overruled, vec![0]);
        assert_eq!(matched.pair_for(0).map(|pair| pair.track), Some(0));

        let close = release_of(&[("Night Drive", 200), ("Daybreak", 202)]);
        let matched = one_file(&close, "Night Drive", 1, 200.5, 2);
        assert_eq!(matched.disputed, vec![0]);
        assert_eq!(matched.pair_for(0).map(|pair| pair.track), Some(0));
    }

    /// Two tracks whose titles differ by one digit both pass the title
    /// gate: audio naming the other one still never moves the file off
    /// the track its title and number match exactly.
    #[test]
    fn audio_never_moves_a_file_to_a_near_namesake() {
        let track = |position: u32, title: &str| ReleaseTrack {
            id: format!("track-{position}"),
            recording_id: format!("recording-{position}"),
            title: title.to_owned(),
            disc: 1,
            position,
            absolute_position: position,
            length_ms: Some(90_000),
            ..ReleaseTrack::default()
        };
        let release = Release {
            id: "release".to_owned(),
            release_group_id: "group".to_owned(),
            title: "Night Shift".to_owned(),
            tracks: vec![track(1, "Interlude 1"), track(2, "Interlude 2")],
            ..Release::default()
        };
        let local = LocalAlbum {
            title: "Night Shift".to_owned(),
            tracks: vec![LocalTrack {
                id: "t1".to_owned(),
                title: "Interlude 1".to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(90.0),
                duration_measured: true,
                fingerprint_recordings: vec!["recording-2".to_owned()],
                ..LocalTrack::default()
            }],
            ..LocalAlbum::default()
        };
        let matched = match_release(&local, &release, &HashMap::new());
        assert_eq!(matched.disputed, vec![0]);
        assert_eq!(matched.pair_for(0).map(|pair| pair.track), Some(0));
    }

    /// An album with no title passes the title gate only when an embedded
    /// id proves every file.
    #[test]
    fn an_empty_album_title_needs_proof() {
        let release = release_of(&[("Night Drive", 200)]);
        let album = |recording: Option<&str>| LocalAlbum {
            tracks: vec![LocalTrack {
                id: "t1".to_owned(),
                title: "Night Drive".to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(200.0),
                duration_measured: true,
                recording_mbid: recording.map(str::to_owned),
                ..LocalTrack::default()
            }],
            ..LocalAlbum::default()
        };
        assert!(!match_release(&album(None), &release, &HashMap::new()).names_agree);
        assert!(match_release(&album(Some("recording-1")), &release, &HashMap::new()).names_agree);
    }

    #[test]
    fn live_date_graded_year_symmetric_media_count_and_solo_track_artist() {
        use crate::matching::{CreditedArtist, EditionHints, ReleaseMedium};

        // 1. Live-show date disagreement adds heavy live_date penalty (weight 5.0).
        let mut live_release = release_of(&[("Opening", 240)]);
        live_release.title = "Live at Brixton 1995-03-15".to_owned();
        live_release.date = Some("1995-03-15".to_owned());
        live_release.media = vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 1,
        }];
        let mut live_local = LocalAlbum {
            title: "Live at Brixton".to_owned(),
            folder: Some("Band/1995-03-14 Brixton".to_owned()),
            tracks: vec![LocalTrack {
                id: "t1".to_owned(),
                title: "Opening".to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(240.0),
                duration_measured: true,
                ..LocalTrack::default()
            }],
            ..LocalAlbum::default()
        };
        let mismatched = match_release(&live_local, &live_release, &HashMap::new());
        assert!(
            mismatched
                .distance
                .shares_excluding(&[])
                .iter()
                .any(|s| s.name == "live_date"),
            "disagreeing live dates must trigger live_date penalty"
        );
        assert!(mismatched.library_distance() > 0.35);

        live_local.folder = Some("Band/1995-03-15 Brixton".to_owned());
        let matching_live = match_release(&live_local, &live_release, &HashMap::new());
        assert!(
            !matching_live
                .distance
                .shares_excluding(&[])
                .iter()
                .any(|s| s.name == "live_date"),
            "matching live dates must not penalize"
        );

        // 2. Graded year penalty softens 1-year release-date drift (0 -> 0.0,
        // 1 -> 0.5, >=2 -> 1.0) on dated releases while skipping undated ones.
        let mut dated = release_of(&[("Opening", 240)]);
        dated.date = Some("1990-01-01".to_owned());
        dated.original_date = Some("1990-01-01".to_owned());
        let year_local = |year: i32| LocalAlbum {
            title: "Night Shift".to_owned(),
            year: Some(year),
            tracks: vec![LocalTrack {
                id: "t1".to_owned(),
                title: "Opening".to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(240.0),
                duration_measured: true,
                ..LocalTrack::default()
            }],
            ..LocalAlbum::default()
        };
        let d0 = match_release(&year_local(1990), &dated, &HashMap::new()).library_distance();
        let d1 = match_release(&year_local(1991), &dated, &HashMap::new()).library_distance();
        let d2 = match_release(&year_local(1992), &dated, &HashMap::new()).library_distance();
        let d10 = match_release(&year_local(2000), &dated, &HashMap::new()).library_distance();
        assert_eq!(d0, 0.0);
        assert!(d1 > d0 && d1 < d2, "d0={d0} d1={d1} d2={d2}");
        assert!(
            (d2 - d10).abs() < 1e-9,
            "capped at 1.0 from 2 years onward: d2={d2} d10={d10}"
        );

        // 3. Symmetric media_count: penalizes 1-disc vs 2-disc ONLY when total_discs is Some.
        let mut two_disc = release_of(&[("Opening", 240)]);
        two_disc.media = vec![
            ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 1,
            },
            ReleaseMedium {
                position: 2,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 0,
            },
        ];
        let mut unknown_total = year_local(1990);
        unknown_total.year = None;
        let mut one_disc_tagged = unknown_total.clone();
        one_disc_tagged.hints = EditionHints::of_file(None, None, None, None, Some(1), 1);
        assert_eq!(one_disc_tagged.hints.total_discs, Some(1));
        assert!(
            !match_release(&unknown_total, &two_disc, &HashMap::new())
                .distance
                .shares_excluding(&[])
                .iter()
                .any(|s| s.name == "media_count")
        );
        assert!(
            match_release(&one_disc_tagged, &two_disc, &HashMap::new())
                .distance
                .shares_excluding(&[])
                .iter()
                .any(|s| s.name == "media_count")
        );

        // 4. Non-VA track_artist_solo strips featuring and lightly penalizes wrong artist.
        let mut solo_rel = release_of(&[("Opening", 240)]);
        solo_rel.artists = vec![CreditedArtist {
            id: "a1".to_owned(),
            name: "Alice".to_owned(),
            ..CreditedArtist::default()
        }];
        solo_rel.tracks[0].artists = solo_rel.artists.clone();
        let solo_local = |track_artist: &str| LocalAlbum {
            title: "Night Shift".to_owned(),
            artist: "Alice".to_owned(),
            tracks: vec![LocalTrack {
                id: "t1".to_owned(),
                title: "Opening".to_owned(),
                artist: track_artist.to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(240.0),
                duration_measured: true,
                ..LocalTrack::default()
            }],
            ..LocalAlbum::default()
        };
        let feat_pair = match_release(&solo_local("Alice feat. Guest"), &solo_rel, &HashMap::new())
            .pair_for(0)
            .expect("paired")
            .distance;
        let wrong_pair = match_release(&solo_local("Different Band"), &solo_rel, &HashMap::new())
            .pair_for(0)
            .expect("paired")
            .distance;
        assert_eq!(
            feat_pair, 0.0,
            "featuring variation must not penalize solo track"
        );
        let the_pair = match_release(&solo_local("The Alice"), &solo_rel, &HashMap::new())
            .pair_for(0)
            .expect("paired")
            .distance;
        assert_eq!(
            the_pair, 0.0,
            "leading 'The ' variation must not penalize solo track"
        );
        // Non-ASCII artist names whose byte offset 4 falls mid-character must not panic.
        let mut hangul_rel = solo_rel.clone();
        hangul_rel.tracks[0].artists[0].name = "볼빨간사춘기".to_owned();
        let hangul_pair = match_release(&solo_local("볼빨간사춘기"), &hangul_rel, &HashMap::new())
            .pair_for(0)
            .expect("paired")
            .distance;
        assert_eq!(hangul_pair, 0.0, "multi-byte UTF-8 artist matches cleanly");
        assert!(
            wrong_pair > 0.0 && wrong_pair < 0.2,
            "wrong track artist gets gentle solo penalty: {wrong_pair}"
        );
    }

    #[test]
    fn live_date_ignores_release_publication_date_and_dated_ancestor_folders() {
        use crate::matching::ReleaseMedium;

        // (a) Official live album published years after the concert date must
        // NOT trigger live_date when only release.date carries a later date.
        let mut official_live = release_of(&[("Opening", 240)]);
        official_live.title = "Live at Brixton".to_owned();
        official_live.disambiguation = None;
        official_live.date = Some("2005-11-01".to_owned());
        official_live.media = vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 1,
        }];
        let local_concert = LocalAlbum {
            title: "Live at Brixton 1995-03-14".to_owned(),
            tracks: vec![LocalTrack {
                id: "t1".to_owned(),
                title: "Opening".to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(240.0),
                duration_measured: true,
                ..LocalTrack::default()
            }],
            ..LocalAlbum::default()
        };
        let official_match = match_release(&local_concert, &official_live, &HashMap::new());
        assert!(
            !official_match
                .distance
                .shares_excluding(&[])
                .iter()
                .any(|s| s.name == "live_date"),
            "release.date must not be treated as a concert live_date"
        );

        // (b) A dated ancestor folder (e.g. 2024-01-15/Artist/Album) must NOT
        // inject a live date when the leaf album folder has no date.
        let mut show_release = release_of(&[("Opening", 240)]);
        show_release.title = "Live at Brixton 1995-03-15".to_owned();
        let dated_ancestor = LocalAlbum {
            title: "Live at Brixton".to_owned(),
            folder: Some("2024-01-15/Artist/Live at Brixton".to_owned()),
            tracks: vec![LocalTrack {
                id: "t1".to_owned(),
                title: "Opening".to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(240.0),
                duration_measured: true,
                ..LocalTrack::default()
            }],
            ..LocalAlbum::default()
        };
        let ancestor_match = match_release(&dated_ancestor, &show_release, &HashMap::new());
        assert!(
            !ancestor_match
                .distance
                .shares_excluding(&[])
                .iter()
                .any(|s| s.name == "live_date"),
            "dated ancestor folder must not trigger live_date"
        );

        // And evidence::local_album stores only the leaf folder name.
        let facts = crate::identify::models::LocalAlbumFacts {
            local_album_id: "a-leaf".to_owned(),
            title: "Live at Brixton".to_owned(),
            album_artist_name: "Artist".to_owned(),
            tracks: vec![crate::identify::models::LocalTrackFacts {
                local_track_id: "t1".to_owned(),
                title: "Opening".to_owned(),
                relative_path: "2024-01-15/Artist/Live at Brixton/01.flac".to_owned(),
                ..crate::identify::models::LocalTrackFacts::default()
            }],
            ..crate::identify::models::LocalAlbumFacts::default()
        };
        let built = crate::identify::evidence::local_album(&facts, &HashMap::new());
        assert_eq!(built.folder.as_deref(), Some("Live at Brixton"));
    }
}
