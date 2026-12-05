//! The index-window commit: catalog rows built from tags, the inventory
//! marks for every row the window covered, the run counters, and the
//! identify offers for the albums it touched, all in one transaction. A
//! crash either lands the whole window or none of it, so a resumed run
//! picks up at the first unprocessed row with nothing counted twice.
//!
//! Catalog rows: display names come from tags, then
//! the path parse, then placeholders, each with its provenance; artists
//! key by name and sort name.
//!
//! Ids survive moves (the Navidrome approach). An album carries a
//! persistent key (release MBID, else the tagged album artist and title),
//! so when its files move or are organized the album row follows them
//! with its identity and reviews. Copies of one album in different
//! folders still stay separate albums. A file that appears where a
//! track's file just went away continues that track (same album names,
//! disc and track number, plus the same recording MBID or the same title
//! and duration), so
//! favorites, history and playlists follow a moved file. A file read before
//! its old copy went (its new folder scanned first) continues the old
//! track at a later run end instead. When every track
//! of an album is retagged into a new album in one run, the old row takes
//! the new name instead of being left behind. When the retag is seen by
//! more than one run, the end of the run that sees the rest merges the old
//! row into the new one. Other music at a track's path (a length more than
//! five seconds off, and a recording id or tagged title that differs) is a
//! new track: the old row stays on its album, missing, with its history.
//! A new FLAC copy of the same recording at a track's path (same album,
//! disc and track, and another sample rate, bit depth, channel count or a
//! length more than a second off) makes the app forget its record of the
//! old file, so the copy is managed as a file the app never wrote.

use std::collections::BTreeMap;

use super::artists::{self, Credit, Own, upsert_artist};
use super::retag_pairs::{self, RetagPairReason, RetagPairState};
use super::*;
use crate::catalog_actions::ActionKind;
use crate::catalog_actions::CatalogAction;
use crate::catalog_actions::record_action;
use crate::catalog_revision::bump_catalog;
use crate::corrections::artist_convergence::record_move;
use crate::corrections::continuation::Pair;
use crate::corrections::release_join::{Verdict, judge};
use crate::corrections::retag_merge::{JoinCause, MergeOutcome, album_has_record, merge_retagged};
use crate::identify::artist_links::{mark_stale, placeholder};
use crate::identify::queue::offer_again;
use crate::identify::relook::backlog_room;
use crate::identify::sqlite::{
    chosen_matches_differ, match_chosen, offer_album, release_chosen, retarget_references,
    settle_followed_match,
};
use crate::identity::follow::copy_decline_to_first_half;
use crate::management::{automatic, takeover};
use crate::matching::model::EditionHints;
use crate::matching::strings::strip_featuring_boundary;
use crate::publish::HIDDEN_PREFIX;
use crate::scan::models::{
    Availability, EndPassName, GenreSource, GroupingSource, InventoryState, Phase, TagProvenance,
};
use crate::scan::naming::{
    VARIOUS_ARTISTS, album_folder, album_grouping_key, album_name_key, artist_name_key,
    disc_number_from_path, grouping_directory, parse_names_for_row, untagged_album_artist,
    without_featured,
};
use crate::scan::store::{EditionFill, IndexWindow, LengthFill, WindowOutcome};
use crate::tags::{AudioArtistCredit, AudioTag};
use droppedneedle_kernel::db::savepoint;

pub(super) use crate::scan::naming::{UNKNOWN_ARTIST, UNKNOWN_ARTIST_ID, stable_id};

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// How one file names its album.
struct AlbumNames<'a> {
    release_mbid: Option<&'a str>,
    /// Both the album title and the album artist came from tags.
    from_tags: bool,
    directory: &'a str,
    title_folded: String,
    artist_folded: String,
}

impl AlbumNames<'_> {
    /// The album's persistent key (see [`album_grouping_key`]).
    fn key(&self) -> String {
        album_grouping_key(
            self.release_mbid,
            self.from_tags,
            self.directory,
            &self.title_folded,
            &self.artist_folded,
        )
    }

    fn name_key(&self) -> String {
        album_name_key(
            self.from_tags,
            self.directory,
            &self.title_folded,
            &self.artist_folded,
        )
    }
}

/// Where a track's group lives: its root and grouping directory. Without
/// a run (an import adding files), nothing counts as walked this run.
struct Place<'a> {
    run_id: Option<&'a str>,
    root_id: &'a str,
    directory: &'a str,
    /// For a file named by its tags or release id, the [`album_folder`]
    /// an album's tracks are compared against, so a disc folder with a
    /// subtitle sits in its album's folder; `None` compares grouping
    /// directories.
    folder: Option<&'a str>,
}

impl<'a> Place<'a> {
    fn new(
        run_id: Option<&'a str>,
        root_id: &'a str,
        directory: &'a str,
        names: &AlbumNames<'_>,
        folder: &'a str,
    ) -> Self {
        let by_tags = names.from_tags || names.release_mbid.is_some();
        Self {
            run_id,
            root_id,
            directory,
            folder: by_tags.then_some(folder),
        }
    }

    /// Whether a track at `relative_path` in this root sits in this place.
    fn holds(&self, relative_path: &str) -> bool {
        match self.folder {
            Some(folder) => album_folder(relative_path) == folder,
            None => grouping_directory(relative_path) == self.directory,
        }
    }
}

/// Where an album's tracks are, seen from one folder.
#[derive(Default)]
struct Presence {
    /// Some present tracks are in this folder.
    here: bool,
    /// Some present tracks are in this grouping directory itself, not only
    /// in a disc folder the place's folder takes in.
    strict: bool,
    /// Some present tracks are anywhere else.
    elsewhere: bool,
    /// Some tracks this run found gone (not ones missing since earlier).
    gone_this_run: bool,
}

fn album_presence(
    tx: &Connection,
    place: &Place<'_>,
    album_id: &str,
) -> rusqlite::Result<Presence> {
    let mut stmt = tx.prepare_cached(crate::scan::sql::ALBUM_PRESENCE.text())?;
    let mut rows = stmt.query(params![place.run_id, album_id])?;
    let mut presence = Presence::default();
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::AlbumPresenceRow::read(row)?;
        if !row.present {
            presence.gone_this_run = true;
        } else if row.root_id == place.root_id
            && grouping_directory(&row.relative_path) == place.directory
        {
            presence.here = true;
            presence.strict = true;
        } else if row.root_id == place.root_id && place.holds(&row.relative_path) {
            presence.here = true;
        } else {
            presence.elsewhere = true;
        }
    }
    Ok(presence)
}

/// The album a track files under. Copies of one album in different
/// folders stay different albums (duplicate resolution depends on it),
/// so the persistent key only carries an album along when it moved or
/// was retagged:
///
/// 1. the album the track was in, while it still answers to the key and
///    has no present tracks outside this folder;
/// 2. an album with the key that already has present tracks in this
///    folder (for tagged names, also a same-named album where only some
///    files carry the release MBID, so a partly tagged album stays
///    whole);
/// 3. an album with the key that has no present tracks anywhere and
///    whose files this run found gone, so they moved here (the oldest
///    first);
/// 4. else a new album.
///
/// A track whose grouping came from an earlier DroppedNeedle version
/// (`legacy`: v2 grouped it, and v3 has not moved it since) first stays in
/// the album it was in while the file still names that album, wherever the
/// album's other tracks sit. Album ids must not change under the people
/// using them.
///
/// `earlier` are the names the file had under the earlier rule for a file
/// with no album artist tag (its own artist as the album artist). They
/// keep a v2 pin and, before a new album is made, find an album filed that
/// way where step 2 or 3 would. The answer says whether they did, so the
/// caller writes the file under them.
fn resolve_album(
    tx: &Connection,
    names: &AlbumNames<'_>,
    place: &Place<'_>,
    previous: Option<&str>,
    legacy: bool,
    earlier: &[AlbumNames<'_>],
) -> rusqlite::Result<(String, Option<usize>)> {
    if legacy && let Some(previous) = previous {
        let named: bool = tx
            .prepare_cached(crate::scan::sql::PINNED_ALBUM_STILL_FITS.text())?
            .query_row(
                params![previous, names.title_folded, names.artist_folded],
                |row| row.get(0),
            )?;
        if named {
            return Ok((previous.to_owned(), None));
        }
        for (index, tried) in earlier.iter().enumerate() {
            let named: bool = tx
                .prepare_cached(crate::scan::sql::PINNED_ALBUM_STILL_FITS.text())?
                .query_row(
                    params![previous, tried.title_folded, tried.artist_folded],
                    |row| row.get(0),
                )?;
            if named {
                return Ok((previous.to_owned(), Some(index)));
            }
        }
    }
    let key = names.key();
    if let Some(previous) = previous {
        let same: bool = tx
            .prepare_cached(crate::scan::sql::ALBUM_HAS_GROUPING_KEY.text())?
            .query_row(params![previous, key], |row| row.get(0))?;
        if same && !album_presence(tx, place, previous)?.elsewhere {
            return Ok((previous.to_owned(), None));
        }
    }
    if let Some(id) = grouping_candidate(tx, names, place)? {
        return Ok((id, None));
    }
    for (index, candidate) in earlier.iter().enumerate() {
        if let Some(id) = grouping_candidate(tx, candidate, place)? {
            return Ok((id, Some(index)));
        }
    }
    for seed in [
        format!("album:{key}"),
        format!("album:{key}:{}:{}", place.root_id, place.directory),
    ] {
        let stable = stable_id(&seed);
        let taken: bool = tx
            .prepare_cached(crate::scan::sql::ALBUM_EXISTS.text())?
            .query_row(params![stable], |row| row.get(0))?;
        if !taken {
            return Ok((stable, None));
        }
    }
    Ok((uuid::Uuid::new_v4().to_string(), None))
}

/// Steps 2 and 3 of [`resolve_album`]: an album with the names' key here,
/// else one this run emptied.
fn grouping_candidate(
    tx: &Connection,
    names: &AlbumNames<'_>,
    place: &Place<'_>,
) -> rusqlite::Result<Option<String>> {
    let key = names.key();
    // Tagged names: with an MBID, a same-named album nobody tagged yet;
    // without one, a same-named album known by its MBID. Same folder only.
    let same_folder_only = names.from_tags.then(|| {
        if names.release_mbid.is_some() {
            names.name_key()
        } else {
            "mbid:".to_owned()
        }
    });
    let candidates: Vec<(String, bool)> = {
        let mut stmt = tx.prepare_cached(crate::scan::sql::ALBUMS_FOR_GROUPING.text())?;
        stmt.query_map(
            params![
                key,
                same_folder_only,
                names.title_folded,
                names.artist_folded
            ],
            |row| {
                let row = crate::scan::sql::GroupingCandidate::read(row)?;
                Ok((row.id, row.exact))
            },
        )?
        .collect::<rusqlite::Result<_>>()?
    };
    // An album with tracks in this very directory wins over one that is
    // here only through a disc folder, so a split made earlier stays split.
    let mut folded: Option<String> = None;
    let mut takeover: Option<String> = None;
    for (id, exact) in candidates {
        let presence = album_presence(tx, place, &id)?;
        if presence.strict {
            return Ok(Some(id));
        }
        if presence.here {
            folded.get_or_insert(id);
            continue;
        }
        // An album missing since an earlier run may be a different
        // release that happens to share the names; only one this run
        // emptied is taken over.
        if exact && !presence.elsewhere && presence.gone_this_run && takeover.is_none() {
            takeover = Some(id);
        }
    }
    Ok(folded.or(takeover))
}

/// What a newly seen file is matched on against tracks whose files went
/// away.
struct TrackKey<'a> {
    recording_mbid: Option<&'a str>,
    album_title_folded: &'a str,
    album_artist_folded: &'a str,
    /// The album artist the earlier rule gave a file with no album artist
    /// tag, when it differs.
    earlier_album_artist_folded: Option<&'a str>,
    title_folded: &'a str,
    disc_number: i64,
    track_number: i64,
    duration_seconds: Option<f64>,
}

/// Durations closer than this are the same recording.
pub(super) const DURATION_TOLERANCE_SECONDS: f64 = 1.0;

/// A file at a track's path whose length moved by more than this may be
/// other music. A retag or re-encode moves it by less than the tolerance
/// above; a re-rip by the gap between tracks the ripper put on one side or
/// the other, 2 seconds on most discs.
const OTHER_MUSIC_SECONDS: f64 = 5.0;

/// The row at a file's path, as read before the file is written.
struct AtPath {
    id: String,
    album_id: String,
    availability: Availability,
    duration_seconds: Option<f64>,
    recording_mbid: Option<String>,
    title_folded: String,
    title_provenance: TagProvenance,
    disc_number: i64,
    track_number: i64,
    sample_rate: Option<i64>,
    bit_depth: Option<i64>,
    channels: Option<i64>,
    tag_album_title: Option<String>,
    tag_album_artist_name: Option<String>,
    release_mbid: Option<String>,
    release_group_mbid: Option<String>,
    release_track_mbid: Option<String>,
    /// The row has an edition hints row; the hints below are its values.
    has_edition_tags: bool,
    media: Option<String>,
    barcode: Option<String>,
    catalog_number: Option<String>,
    release_country: Option<String>,
    total_discs: Option<i64>,
    /// The stored ISRCs, joined; `None` when the row was stored before
    /// they were read.
    isrcs: Option<String>,
}

/// A file's length and stream properties, as stored or as read.
#[derive(Clone, Copy)]
struct Sound {
    seconds: Option<f64>,
    sample_rate: Option<i64>,
    bit_depth: Option<i64>,
    channels: Option<i64>,
}

impl Sound {
    fn of_row(row: &AtPath) -> Self {
        Self {
            seconds: row.duration_seconds,
            sample_rate: row.sample_rate,
            bit_depth: row.bit_depth,
            channels: row.channels,
        }
    }

    fn of_file(item: &CommitIndexedItem) -> Self {
        let header = &item.tags.header;
        Self {
            seconds: header.duration_seconds,
            sample_rate: header.sample_rate.map(i64::from),
            bit_depth: header.bit_depth.map(i64::from),
            channels: header.channels.map(i64::from),
        }
    }

    fn json(self) -> serde_json::Value {
        serde_json::json!({
            "seconds": self.seconds,
            "sample_rate": self.sample_rate,
            "bit_depth": self.bit_depth,
            "channels": self.channels,
        })
    }
}

/// A track whose file was replaced by a new copy of its recording.
struct NewCopy {
    track_id: String,
    album_id: String,
    before: Sound,
    after: Sound,
}

/// A track whose path now holds other music, and the track that took it.
struct OtherMusic {
    old_track_id: String,
    old_album_id: String,
    new_track_id: String,
    old_seconds: Option<f64>,
    new_seconds: Option<f64>,
}

/// What writing one file did.
struct Written {
    track_id: String,
    album_id: String,
    /// The album the track left, if it changed albums.
    moved_from: Option<String>,
    /// The track whose path the file took, when it is other music.
    other_music: Option<OtherMusic>,
    /// The track whose record the scan forgot, when the file is a new
    /// copy of its recording.
    new_copy: Option<NewCopy>,
    /// The row is locked to its album and its tags no longer give the
    /// album's key: the album's other files may have been retagged with it,
    /// so the album is tried as a follow even when none of them was read in
    /// this window.
    locked_off_key: bool,
    /// The file changed and stayed on its album, its album title or album
    /// artist tag no longer the one it had: a retag that kept the album's
    /// key (its release id) renamed it, and no follow sees that.
    renamed: bool,
    /// The file's tags no longer say what the row it continues said about
    /// the fields identification reads, or it continues no row.
    reread_changed: bool,
    /// The unsettled album to look up again because this read stored the
    /// first edition hints of a file unchanged on disk, as the scan's
    /// fill of those hints does.
    relook: Option<String>,
    /// The album whose files' ids ruled every candidate out, when this
    /// read of a file unchanged on disk stored its first ISRCs.
    stuck: Option<String>,
}

/// Whether the file now at `row`'s path is other music, not the track the
/// row describes: the row is indexed or missing, both lengths are known and
/// differ by more than [`OTHER_MUSIC_SECONDS`], and the file contradicts the
/// row. It does when both carry a recording id and the ids differ, or, when
/// either has none, both titles came from tags and they differ. A title
/// read from a path or a file name is never a contradiction, and nothing
/// else counts: not album names, artists, numbers, format or a match.
fn other_music(row: &AtPath, item: &CommitIndexedItem) -> bool {
    if row.availability == Availability::Excluded {
        return false;
    }
    let lengths_apart = match (row.duration_seconds, item.tags.header.duration_seconds) {
        (Some(old), Some(new)) if old > 0.0 && new > 0.0 => (old - new).abs() > OTHER_MUSIC_SECONDS,
        _ => false,
    };
    if !lengths_apart {
        return false;
    }
    let recording = |mbid: Option<&str>| {
        mbid.map(|mbid| mbid.trim().to_lowercase())
            .filter(|mbid| !mbid.is_empty())
    };
    let tag = &item.tags.tag;
    match (
        recording(row.recording_mbid.as_deref()),
        recording(tag.musicbrainz_recording_id.as_deref()),
    ) {
        (Some(old), Some(new)) => old != new,
        _ => {
            let title = tag.title.trim();
            row.title_provenance == TagProvenance::Tag
                && !title.is_empty()
                && row.title_folded != fold_text(title)
        }
    }
}

/// Whether the file a scan just wrote over `row` is a new copy of the
/// row's recording, not a hand edit: the row was indexed or missing, the
/// file is a FLAC, it stayed on the row's album with the row's disc and
/// track number, it is the same recording, and its audio changed. The same
/// recording is the same recording id on both sides or, when either has
/// none, the same title read from both files' tags with lengths within
/// [`OTHER_MUSIC_SECONDS`] (other music's contradiction turned around).
/// The audio changed when the sample rate, bit depth or channel count is
/// known on both sides and differs, or the length moved by more than
/// [`DURATION_TOLERANCE_SECONDS`].
///
/// FLAC only: its length and stream properties come from STREAMINFO,
/// which every reader reads alike and no tag write touches. Verified
/// 2026-10-17 on lofty 0.25.4: the scan's reader gave 44100 Hz, 16 bits,
/// 2 channels and 0.3 s for copies of `management_full.flac` and
/// `flac_full_01.flac`, and the same four values after `save_tags` wrote a
/// title and a 783 KB front cover.
fn new_copy(
    row: &AtPath,
    item: &CommitIndexedItem,
    stored_album: &str,
    disc_number: i64,
    track_number: i64,
) -> bool {
    if row.availability == Availability::Excluded {
        return false;
    }
    let flac = matches!(
        crate::tags::format_for_path(std::path::Path::new(&item.relative_path)),
        Ok(crate::tags::AudioFormat::Flac)
    );
    if !flac
        || stored_album != row.album_id
        || disc_number != row.disc_number
        || track_number != row.track_number
    {
        return false;
    }
    let (old, new) = (Sound::of_row(row), Sound::of_file(item));
    let lengths = match (old.seconds, new.seconds) {
        (Some(old), Some(new)) if old > 0.0 && new > 0.0 => Some((old - new).abs()),
        _ => None,
    };
    let recording = |mbid: Option<&str>| {
        mbid.map(|mbid| mbid.trim().to_lowercase())
            .filter(|mbid| !mbid.is_empty())
    };
    let tag = &item.tags.tag;
    let same_recording = match (
        recording(row.recording_mbid.as_deref()),
        recording(tag.musicbrainz_recording_id.as_deref()),
    ) {
        (Some(old), Some(new)) => old == new,
        _ => {
            let title = tag.title.trim();
            row.title_provenance == TagProvenance::Tag
                && !title.is_empty()
                && row.title_folded == fold_text(title)
                && lengths.is_some_and(|apart| apart <= OTHER_MUSIC_SECONDS)
        }
    };
    if !same_recording {
        return false;
    }
    let differs = |old: Option<i64>, new: Option<i64>| match (old, new) {
        (Some(old), Some(new)) if old > 0 && new > 0 => old != new,
        _ => false,
    };
    differs(old.sample_rate, new.sample_rate)
        || differs(old.bit_depth, new.bit_depth)
        || differs(old.channels, new.channels)
        || lengths.is_some_and(|apart| apart > DURATION_TOLERANCE_SECONDS)
}

/// Retire the track whose path now holds other music. It is missing from
/// the file's read time, or keeps the time it went missing, and gives its
/// path up for the hidden name the publisher gives a row whose file is
/// gone (`gone/{id}/{path}`), so the file can take the real one. Its album,
/// matches, history and management record stay on it.
fn give_up_path(tx: &Connection, track_id: &str, item: &CommitIndexedItem) -> rusqlite::Result<()> {
    let hidden = format!("{HIDDEN_PREFIX}gone/{track_id}/{}", item.relative_path);
    let depth = std::path::Path::new(&item.relative_path)
        .components()
        .count();
    let root_dir = std::path::Path::new(&item.absolute_path)
        .ancestors()
        .nth(depth)
        .ok_or_else(|| rusqlite::Error::InvalidPath(item.absolute_path.clone().into()))?;
    let file_path = root_dir.join(&hidden).to_string_lossy().into_owned();
    tx.prepare_cached(crate::scan::sql::GIVE_UP_PATH.text())?
        .execute(params![
            track_id,
            crate::clock::ms(item.tags_read_at),
            hidden,
            file_path,
            sha256_hex(&hidden)
        ])?;
    Ok(())
}

/// The gone track a newly seen file continues, as (track id, album id):
/// the same album names, disc and track number, plus the same recording
/// MBID, or else the same title and duration. Only an unambiguous match
/// counts.
fn find_moved_track(
    tx: &Connection,
    run_id: &str,
    key: &TrackKey<'_>,
) -> rusqlite::Result<Option<(String, String)>> {
    struct Candidate {
        id: String,
        album_id: String,
        same_place: bool,
    }

    let sql = match key.recording_mbid {
        Some(_) => crate::scan::sql::FIND_MOVED_BY_RECORDING.text(),
        None => crate::scan::sql::FIND_MOVED_BY_TITLE.text(),
    };
    let first = key.recording_mbid.unwrap_or(key.title_folded);
    let mut candidates = Vec::new();
    let mut stmt = tx.prepare_cached(sql)?;
    let mut rows = stmt.query(params![
        run_id,
        first,
        key.album_title_folded,
        key.album_artist_folded,
        key.disc_number,
        key.track_number,
        key.earlier_album_artist_folded
    ])?;
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::MovedCandidate::read(row)?;
        let same_length = match (row.duration_seconds, key.duration_seconds) {
            (Some(old), Some(new)) => (old - new).abs() < DURATION_TOLERANCE_SECONDS,
            (None, None) => true,
            _ => false,
        };
        if key.recording_mbid.is_none() && !same_length {
            continue;
        }
        candidates.push(Candidate {
            id: row.id,
            album_id: row.local_album_id,
            same_place: row.same_place,
        });
    }
    // The same recording on another album (or disc, or track number) is
    // another release's track: its release-specific identity must not
    // follow, so it never matches.
    candidates.retain(|candidate| candidate.same_place);
    Ok(match candidates.as_slice() {
        [only] => Some((only.id.clone(), only.album_id.clone())),
        _ => None,
    })
}

/// The album facts one file gives, beyond its credits.
struct AlbumRow<'a> {
    grouping_key: &'a str,
    album_title: &'a str,
    album_artist: &'a str,
    raw_album: &'a str,
    year: Option<i32>,
    now: f64,
}

/// Which side of a file's credits [`credit_rows`] reads.
#[derive(Clone, Copy)]
enum CreditSide {
    Album,
    Track,
}

/// Each credit of an album or a track as its artist links read it: the
/// position, the artist row, the name it is credited as and the id its
/// file holds. When they change, the album's artist links are worked out
/// again ([`mark_stale`]): its proofs name the rows the credits pointed at
/// and rest on those names and ids.
type CreditRow = (i64, String, Option<String>, Option<String>);

fn credit_rows(
    tx: &Connection,
    side: CreditSide,
    subject: &str,
) -> rusqlite::Result<Vec<CreditRow>> {
    let sql = match side {
        CreditSide::Album => crate::scan::sql::ALBUM_CREDIT_ROWS.text(),
        CreditSide::Track => crate::scan::sql::TRACK_CREDIT_ROWS.text(),
    };
    tx.prepare_cached(sql)?
        .query_map(params![subject], |row| {
            let row = crate::scan::sql::CreditRead::read(row)?;
            Ok((
                row.position,
                row.local_artist_id,
                row.credited_name,
                row.artist_mbid,
            ))
        })?
        .collect()
}

/// The credits of a subject that moved to another artist row, as pairs of
/// (index in `before`, index in `after`). A row credited on both sides is
/// unchanged and is never a move's source or target, so a reorder records
/// nothing. The removed and added credits left pair one to one by folded
/// credited name, where that name is credited once on each side; then by
/// position. A removed credit still unpaired moved to every added credit
/// still unpaired, and with none left it was dropped, which is no move.
fn credit_moves(before: &[CreditRow], after: &[CreditRow]) -> Vec<(usize, usize)> {
    let credited = |rows: &[CreditRow], id: &str| rows.iter().any(|row| row.1 == id);
    let mut removed: Vec<usize> = (0..before.len())
        .filter(|&index| !credited(after, &before[index].1))
        .collect();
    let mut added: Vec<usize> = (0..after.len())
        .filter(|&index| !credited(before, &after[index].1))
        .collect();
    let mut moves = Vec::new();

    let name = |row: &CreditRow| {
        row.2
            .as_deref()
            .map(fold_text)
            .filter(|folded| !folded.is_empty())
    };
    let once = |rows: &[CreditRow], left: &[usize], folded: &str| {
        left.iter()
            .filter(|&&index| name(&rows[index]).as_deref() == Some(folded))
            .count()
            == 1
    };
    let by_name: Vec<(usize, usize)> = removed
        .iter()
        .filter_map(|&from| {
            let folded = name(&before[from])?;
            if !once(before, &removed, &folded) || !once(after, &added, &folded) {
                return None;
            }
            let to = added
                .iter()
                .copied()
                .find(|&to| name(&after[to]).as_deref() == Some(folded.as_str()))?;
            Some((from, to))
        })
        .collect();
    for (from, to) in by_name {
        removed.retain(|&index| index != from);
        added.retain(|&index| index != to);
        moves.push((from, to));
    }

    removed.retain(|&from| {
        let Some(slot) = added.iter().position(|&to| after[to].0 == before[from].0) else {
            return true;
        };
        moves.push((from, added.remove(slot)));
        false
    });

    for &from in &removed {
        moves.extend(added.iter().map(|&to| (from, to)));
    }
    moves
}

/// Record each credit of `subject` that moved to another artist row
/// ([`credit_moves`], [`record_move`]). A move involves an id when the
/// file held one before or after, or a proof sat at the old credit.
fn record_moves(
    tx: &Connection,
    side: CreditSide,
    subject: &str,
    before: &[CreditRow],
    after: &[CreditRow],
    now: f64,
) -> rusqlite::Result<()> {
    let kind = match side {
        CreditSide::Album => "album",
        CreditSide::Track => "track",
    };
    for (from, to) in credit_moves(before, after) {
        let (position, from, _, from_mbid) = &before[from];
        let (_, to, _, to_mbid) = &after[to];
        let with_id = from_mbid.is_some()
            || to_mbid.is_some()
            || tx
                .prepare_cached(crate::scan::sql::RECORD_MOVES.text())?
                .query_row(params![kind, subject, position, from], |row| row.get(0))?;
        record_move(tx, from, to, with_id, now)?;
    }
    Ok(())
}

/// Insert or refresh the album row and its artist credits from one file.
fn write_album(
    tx: &Connection,
    album_id: &str,
    item: &CommitIndexedItem,
    album_credits: &[Credit],
    album_artist_ids: &[String],
    row: &AlbumRow<'_>,
) -> rusqlite::Result<()> {
    let tag = &item.tags.tag;
    let (grouping_key, album_title, album_artist, raw_album, year, now) = (
        row.grouping_key,
        row.album_title,
        row.album_artist,
        row.raw_album,
        row.year,
        row.now,
    );
    let primary_artist = album_artist_ids
        .first()
        .cloned()
        .unwrap_or_else(|| UNKNOWN_ARTIST_ID.to_owned());
    tx.prepare_cached(crate::scan::sql::WRITE_ALBUM_ROW.text())?
        .execute(params![
            album_id,
            item.root_id,
            grouping_key,
            album_title,
            fold_text(album_title),
            album_artist,
            fold_text(album_artist),
            raw_album,
            tag.album_artist.as_deref().unwrap_or("").trim(),
            primary_artist,
            tag.album_artist_sort,
            year,
            tag.original_release_date,
            tag.genre,
            tag.compilation,
            crate::clock::ms(now),
        ])?;
    let rows_before = credit_rows(tx, CreditSide::Album, album_id)?;
    let mut album_artist_rows = tx.prepare_cached(crate::scan::sql::WRITE_ALBUM_CREDIT.text())?;
    let mut written = 0i64;
    for (position, (credit, id)) in album_credits.iter().zip(album_artist_ids).enumerate() {
        album_artist_rows.execute(params![
            album_id,
            position as i64,
            id,
            credit.credited_name,
            credit.join_phrase,
            credit.mbid,
        ])?;
        written += 1;
    }
    tx.prepare_cached(crate::scan::sql::DROP_ALBUM_CREDITS_FROM.text())?
        .execute(params![album_id, written])?;
    let rows_after = credit_rows(tx, CreditSide::Album, album_id)?;
    if rows_after != rows_before {
        mark_stale(tx, album_id)?;
        record_moves(
            tx,
            CreditSide::Album,
            album_id,
            &rows_before,
            &rows_after,
            now,
        )?;
    }

    Ok(())
}

/// How an import adds its file: the track id its plan pinned, and the
/// album it joins, if any.
pub(crate) struct Adopted<'a> {
    pub track_id: &'a str,
    /// The album the file was fetched for. The file joins it as it is:
    /// the album row keeps its own names and key.
    pub album_id: Option<&'a str>,
}

/// A file's tag revision: a digest of its tag values, each under its name
/// in a fixed order. Pending contributions, previews and edition decisions
/// compare it to see a tag change. An absent value (no text, zero, an
/// empty list, an unset flag) adds nothing, so a field added here later
/// moves only the revisions of files that carry it. Edition hints are kept
/// beside the row and left out, so reading them is never a tag change.
fn tag_revision(tag: &AudioTag) -> String {
    let AudioTag {
        title,
        artist,
        album,
        track_number,
        album_artist,
        disc_number,
        disc_number_tagged: _,
        year,
        genre,
        musicbrainz_release_group_id,
        musicbrainz_release_id,
        musicbrainz_recording_id,
        musicbrainz_release_track_id,
        musicbrainz_artist_id,
        musicbrainz_album_artist_id,
        acoustid_id,
        compilation,
        release_type,
        title_sort,
        artist_sort,
        album_sort,
        album_artist_sort,
        disc_subtitle,
        original_release_date,
        replaygain_track_gain,
        replaygain_album_gain,
        replaygain_track_peak,
        replaygain_album_peak,
        genres,
        artists,
        album_artists,
        musicbrainz_artist_ids,
        musicbrainz_album_artist_ids,
        artists_listed,
        album_artists_listed,
        edition: _,
    } = tag;
    let mut fields = TagFields::default();
    fields.text("title", title);
    fields.text("artist", artist);
    fields.text("album", album);
    fields.number("track_number", *track_number);
    fields.optional("album_artist", album_artist);
    fields.number("disc_number", *disc_number);
    if let Some(year) = year {
        fields.put("year", &year.to_le_bytes());
    }
    fields.optional("genre", genre);
    fields.optional("musicbrainz_release_group_id", musicbrainz_release_group_id);
    fields.optional("musicbrainz_release_id", musicbrainz_release_id);
    fields.optional("musicbrainz_recording_id", musicbrainz_recording_id);
    fields.optional("musicbrainz_release_track_id", musicbrainz_release_track_id);
    fields.optional("musicbrainz_artist_id", musicbrainz_artist_id);
    fields.optional("musicbrainz_album_artist_id", musicbrainz_album_artist_id);
    fields.optional("acoustid_id", acoustid_id);
    fields.flag("compilation", *compilation);
    fields.optional("release_type", release_type);
    fields.optional("title_sort", title_sort);
    fields.optional("artist_sort", artist_sort);
    fields.optional("album_sort", album_sort);
    fields.optional("album_artist_sort", album_artist_sort);
    fields.optional("disc_subtitle", disc_subtitle);
    fields.optional("original_release_date", original_release_date);
    fields.real("replaygain_track_gain", *replaygain_track_gain);
    fields.real("replaygain_album_gain", *replaygain_album_gain);
    fields.real("replaygain_track_peak", *replaygain_track_peak);
    fields.real("replaygain_album_peak", *replaygain_album_peak);
    fields.texts("genres", genres);
    fields.credits("artists", artists);
    fields.credits("album_artists", album_artists);
    fields.texts("musicbrainz_artist_ids", musicbrainz_artist_ids);
    fields.texts("musicbrainz_album_artist_ids", musicbrainz_album_artist_ids);
    fields.flag("artists_listed", *artists_listed);
    fields.flag("album_artists_listed", *album_artists_listed);
    Sha256::digest(&fields.0)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Named, length-prefixed values, the input of a tag revision.
#[derive(Default)]
struct TagFields(Vec<u8>);

impl TagFields {
    fn put(&mut self, name: &str, value: &[u8]) {
        self.0.extend_from_slice(name.as_bytes());
        self.0.push(0);
        self.0
            .extend_from_slice(&(value.len() as u64).to_le_bytes());
        self.0.extend_from_slice(value);
    }

    fn text(&mut self, name: &str, value: &str) {
        if !value.is_empty() {
            self.put(name, value.as_bytes());
        }
    }

    fn optional(&mut self, name: &str, value: &Option<String>) {
        if let Some(value) = value {
            self.put(name, value.as_bytes());
        }
    }

    fn number(&mut self, name: &str, value: u32) {
        if value != 0 {
            self.put(name, &value.to_le_bytes());
        }
    }

    fn real(&mut self, name: &str, value: Option<f64>) {
        if let Some(value) = value {
            self.put(name, &value.to_bits().to_le_bytes());
        }
    }

    fn flag(&mut self, name: &str, value: bool) {
        if value {
            self.put(name, &[1]);
        }
    }

    fn texts(&mut self, name: &str, values: &[String]) {
        if values.is_empty() {
            return;
        }
        let mut list = TagFields::default();
        for value in values {
            list.put("", value.as_bytes());
        }
        self.put(name, &list.0);
    }

    fn credits(&mut self, name: &str, credits: &[AudioArtistCredit]) {
        if credits.is_empty() {
            return;
        }
        let mut list = TagFields::default();
        for credit in credits {
            let AudioArtistCredit {
                name,
                credited_name,
                sort_name,
                musicbrainz_artist_id,
                join_phrase,
            } = credit;
            let mut one = TagFields::default();
            one.text("name", name);
            one.optional("credited_name", credited_name);
            one.optional("sort_name", sort_name);
            one.optional("musicbrainz_artist_id", musicbrainz_artist_id);
            one.text("join_phrase", join_phrase);
            list.put("", &one.0);
        }
        self.put(name, &list.0);
    }
}

/// Metadata resolved from tags, parsed file names and fallback placeholders
/// for one scanned file.
struct ResolvedTags<'a> {
    directory: String,
    raw_album: &'a str,
    earlier_album_artists: Vec<&'a str>,
    title: String,
    title_folded: String,
    title_provenance: TagProvenance,
    album_title: String,
    album_title_provenance: TagProvenance,
    album_artist: String,
    album_artist_provenance: TagProvenance,
    track_artist: String,
    track_number: u32,
    disc_number: i64,
    year: Option<i32>,
    release_mbid: Option<&'a str>,
}

fn resolve_item_tags(item: &CommitIndexedItem, inferred_compilation: bool) -> ResolvedTags<'_> {
    resolve_tags_for_path(&item.relative_path, &item.tags.tag, inferred_compilation)
}

fn resolve_tags_for_path<'a>(
    relative_path: &str,
    tag: &'a crate::tags::AudioTag,
    inferred_compilation: bool,
) -> ResolvedTags<'a> {
    let directory = grouping_directory(relative_path);
    let raw_album = tag.album.trim();
    let tagged_album_artist = tag
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let raw_album_artist = tagged_album_artist.unwrap_or_else(|| {
        if inferred_compilation {
            VARIOUS_ARTISTS
        } else {
            untagged_album_artist(tag.compilation, &tag.artist)
        }
    });
    // The album artists earlier rules gave a file with no album artist tag
    // (its own artist, and its featured-stripped artist when promoted to
    // Various Artists). Existing albums filed under either keep their files.
    let raw_folded = fold_text(raw_album_artist);
    let mut earlier_album_artists: Vec<&'a str> = Vec::new();
    if tagged_album_artist.is_none() {
        let mut push_earlier = |candidate: &'a str| {
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                return;
            }
            let folded = fold_text(trimmed);
            if folded != raw_folded
                && !earlier_album_artists
                    .iter()
                    .any(|seen| fold_text(seen) == folded)
            {
                earlier_album_artists.push(trimmed);
            }
        };
        push_earlier(&tag.artist);
        if inferred_compilation || tag.compilation {
            push_earlier(without_featured(&tag.artist));
        }
    }
    let raw_title = tag.title.trim();
    let parsed = (raw_album.is_empty() || raw_album_artist.is_empty() || raw_title.is_empty())
        .then(|| parse_names_for_row(relative_path));
    let file_stem = std::path::Path::new(relative_path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_owned();
    let parsed_title = parsed
        .as_ref()
        .and_then(|names| names.title.clone())
        .filter(|title| *title != file_stem);
    let (title, title_provenance) = if !raw_title.is_empty() {
        (raw_title.to_owned(), TagProvenance::Tag)
    } else if let Some(parsed) = parsed_title {
        (parsed, TagProvenance::Parsed)
    } else {
        (file_stem.clone(), TagProvenance::Placeholder)
    };
    let (album_title, album_title_provenance) = if !raw_album.is_empty() {
        (raw_album.to_owned(), TagProvenance::Tag)
    } else if let Some(album) = parsed
        .as_ref()
        .and_then(|names| names.album.clone())
        .filter(|album| *album != file_stem)
    {
        (album, TagProvenance::Parsed)
    } else {
        (file_stem, TagProvenance::Placeholder)
    };
    let (album_artist, album_artist_provenance) = if !raw_album_artist.is_empty() {
        (raw_album_artist.to_owned(), TagProvenance::Tag)
    } else if let Some(artist) = parsed.as_ref().and_then(|names| names.artist.clone()) {
        (artist, TagProvenance::Parsed)
    } else {
        (UNKNOWN_ARTIST.to_owned(), TagProvenance::Placeholder)
    };
    let track_artist = non_empty(&tag.artist).unwrap_or_else(|| album_artist.clone());
    let track_number = if tag.track_number > 0 {
        tag.track_number
    } else {
        parsed
            .as_ref()
            .and_then(|names| names.track_number)
            .unwrap_or(0)
    };
    let disc_number = if tag.disc_number_tagged || tag.disc_number > 1 {
        i64::from(tag.disc_number.max(1))
    } else {
        let from_folder = parsed
            .as_ref()
            .and_then(|names| names.disc_number)
            .or_else(|| disc_number_from_path(relative_path));
        i64::from(from_folder.unwrap_or(1))
    };
    let year = tag
        .year
        .or_else(|| parsed.as_ref().and_then(|names| names.year));
    let release_mbid = tag
        .musicbrainz_release_id
        .as_deref()
        .map(str::trim)
        .filter(|mbid| !mbid.is_empty());
    let title_folded = fold_text(&title);
    ResolvedTags {
        directory,
        raw_album,
        earlier_album_artists,
        title,
        title_folded,
        title_provenance,
        album_title,
        album_title_provenance,
        album_artist,
        album_artist_provenance,
        track_artist,
        track_number,
        disc_number,
        year,
        release_mbid,
    }
}

/// Comparable projection of one credit row (`position`, `local_artist_id`,
/// `role`, `credited_name`, `join_phrase`, `artist_mbid`) for diffing child
/// artist credit tables without triggering redundant delete+insert churn.
type CreditDiffRow = (i64, String, String, Option<String>, String, Option<String>);

/// Album-level facts captured while refreshing one published track inline, used
/// after Pass 2 of `commit_bundle` to keep `local_albums.grouping_key` and
/// display metadata aligned with `local_tracks` without waiting for a scan.
pub(crate) struct PublishedAlbumTrack {
    pub album_id: String,
    pub track_id: String,
    pub locked: bool,
    pub grouping_key: String,
    pub album_title: String,
    pub album_title_folded: String,
    pub album_artist: String,
    pub album_artist_folded: String,
    pub raw_album: String,
    pub raw_album_artist: String,
    pub album_artist_sort: Option<String>,
    pub year: Option<i32>,
    pub original_release_date: Option<String>,
    pub genre: Option<String>,
    pub compilation: bool,
    pub album_artists: Vec<AudioArtistCredit>,
    pub musicbrainz_album_artist_ids: Vec<String>,
    pub album_artists_listed: bool,
}

/// Inline refresh of an existing track row inside `publish::commit_bundle`
/// after a tag-editing write. Updates `local_tracks` without touching
/// `local_album_id`, `availability`, `file_format`, or `bit_depth`, guards
/// `genre`/`genre_folded` so unguarded genre-artwork triggers stay silent on
/// non-genre edits, and diffs `local_track_edition_tags`, `local_track_artists`,
/// and `local_track_genres` before modifying them.
///
/// Returns `Ok(None)` when `track_id` is not in the catalog, or
/// `Ok(Some(PublishedAlbumTrack))` when the row was updated.
#[allow(clippy::too_many_arguments)]
pub(crate) fn refresh_published_track(
    tx: &Connection,
    track_id: &str,
    root_id: &str,
    relative_path: &str,
    file_path: &str,
    path_hash: &str,
    stat: Option<crate::publish::paths::FileStat>,
    tag: &crate::tags::AudioTag,
    header: &crate::tags::HeaderInfo,
    now: f64,
) -> rusqlite::Result<Option<PublishedAlbumTrack>> {
    let mut resolved = resolve_tags_for_path(relative_path, tag, false);
    let membership: Option<crate::scan::sql::TrackMembership> = tx
        .prepare_cached(crate::scan::sql::TRACK_MEMBERSHIP.text())?
        .query_row(params![track_id], crate::scan::sql::TrackMembership::read)
        .optional()?;
    let locked = membership
        .as_ref()
        .is_some_and(|row| row.locked || row.album_grouping_locked);
    if let Some(earlier) = resolved
        .earlier_album_artists
        .iter()
        .copied()
        .find(|earlier| {
            membership
                .as_ref()
                .is_some_and(|row| row.album_artist_folded == fold_text(earlier))
        })
    {
        resolved.album_artist = earlier.to_owned();
    }
    let Some(album_id): Option<String> = tx
        .prepare_cached(crate::scan::sql::ALBUM_OF_TRACK.text())?
        .query_row(params![track_id], |row| row.get(0))
        .optional()?
    else {
        return Ok(None);
    };
    let tag_rev = tag_revision(tag);
    let tags_read_ms = crate::clock::ms(now);
    let track_artist_folded = fold_text(&resolved.track_artist);
    let album_title_folded = fold_text(&resolved.album_title);
    let album_artist_folded = fold_text(&resolved.album_artist);
    let raw_album_artist = tag.album_artist.as_deref().unwrap_or("").trim();

    let updated = if let Some(stat) = stat {
        let stat_rev = exact_stat_revision(stat.size, stat.mtime_ns);
        tx.prepare_cached(crate::scan::sql::REFRESH_PUBLISHED_TRACK.text())?
            .execute(params![
                track_id,
                root_id,
                relative_path,
                file_path,
                path_hash,
                stat.size as i64,
                stat.mtime_ns,
                stat_rev,
                tag_rev,
                tags_read_ms,
                resolved.title,
                resolved.title_folded,
                resolved.track_artist,
                track_artist_folded,
                resolved.album_title,
                album_title_folded,
                resolved.album_artist,
                album_artist_folded,
                resolved.raw_album,
                raw_album_artist,
                resolved.disc_number,
                i64::from(resolved.track_number),
                resolved.year,
                tag.release_type,
                tag.title_sort,
                tag.artist_sort,
                tag.album_sort,
                tag.album_artist_sort,
                tag.disc_subtitle,
                tag.compilation,
                tag.musicbrainz_release_group_id,
                tag.musicbrainz_release_id,
                tag.musicbrainz_recording_id,
                tag.musicbrainz_release_track_id,
                tag.musicbrainz_artist_id,
                tag.musicbrainz_album_artist_id,
                header.duration_seconds,
                header.duration_measured,
                header.bitrate_kbps,
                header.sample_rate,
                header.channels,
                tag.replaygain_track_gain,
                tag.replaygain_album_gain,
                tag.replaygain_track_peak,
                tag.replaygain_album_peak,
                resolved.title_provenance,
                resolved.album_title_provenance,
                resolved.album_artist_provenance,
            ])?
    } else {
        tx.prepare_cached(crate::scan::sql::REFRESH_PUBLISHED_TRACK_NO_STAT.text())?
            .execute(params![
                track_id,
                root_id,
                relative_path,
                file_path,
                path_hash,
                tag_rev,
                tags_read_ms,
                resolved.title,
                resolved.title_folded,
                resolved.track_artist,
                track_artist_folded,
                resolved.album_title,
                album_title_folded,
                resolved.album_artist,
                album_artist_folded,
                resolved.raw_album,
                raw_album_artist,
                resolved.disc_number,
                i64::from(resolved.track_number),
                resolved.year,
                tag.release_type,
                tag.title_sort,
                tag.artist_sort,
                tag.album_sort,
                tag.album_artist_sort,
                tag.disc_subtitle,
                tag.compilation,
                tag.musicbrainz_release_group_id,
                tag.musicbrainz_release_id,
                tag.musicbrainz_recording_id,
                tag.musicbrainz_release_track_id,
                tag.musicbrainz_artist_id,
                tag.musicbrainz_album_artist_id,
                header.duration_seconds,
                header.duration_measured,
                header.bitrate_kbps,
                header.sample_rate,
                header.channels,
                tag.replaygain_track_gain,
                tag.replaygain_album_gain,
                tag.replaygain_track_peak,
                tag.replaygain_album_peak,
                resolved.title_provenance,
                resolved.album_title_provenance,
                resolved.album_artist_provenance,
            ])?
    };
    if updated != 1 {
        return Ok(None);
    }

    // Guarded genre scalar update: executes 0 row writes (and 0 triggers) when
    // genre and genre_folded did not change. Runs before child-table diff so
    // `trg_normalized_genres_legacy_scalar_update` cannot overwrite our list.
    let genre_folded = tag.genre.as_deref().map(fold_text);
    tx.prepare_cached(crate::scan::sql::REFRESH_PUBLISHED_TRACK_GENRE.text())?
        .execute(params![track_id, tag.genre, genre_folded])?;

    // Diff `local_track_edition_tags`.
    let edition = &tag.edition;
    let blank = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let desired_edition = (
        blank(&edition.media),
        blank(&edition.barcode),
        blank(&edition.catalog_number),
        blank(&edition.release_country),
        edition.total_discs.map(i64::from),
        edition.release_date.clone(),
        Some(i64::from(track_total(edition))),
        Some(edition.isrcs.join(",")),
    );
    let existing_edition = tx
        .prepare_cached(crate::scan::sql::READ_EDITION_TAGS.text())?
        .query_row(params![track_id], |row| {
            let row = crate::scan::sql::EditionTagsRow::read(row)?;
            Ok((
                row.media,
                row.barcode,
                row.catalog_number,
                row.release_country,
                row.total_discs,
                row.release_date,
                row.total_tracks,
                row.isrcs,
            ))
        })
        .optional()?;
    if existing_edition.as_ref() != Some(&desired_edition) {
        tx.prepare_cached(crate::scan::sql::WRITE_EDITION_TAGS.text())?
            .execute(params![
                track_id,
                desired_edition.0,
                desired_edition.1,
                desired_edition.2,
                desired_edition.3,
                edition.total_discs,
                desired_edition.5,
                track_total(edition),
                desired_edition.7,
            ])?;
    }

    // Diff `local_track_artists`.
    let track_credits = artists::credits(
        tx,
        &tag.artists,
        &tag.musicbrainz_artist_ids,
        tag.artists_listed,
        &resolved.track_artist,
        tag.artist_sort.as_deref(),
    )?;
    let (_, track_artist_ids) = artists::resolve(
        tx,
        &[],
        &track_credits,
        Own {
            run_id: None,
            track_id: Some(track_id),
            album_id: &album_id,
        },
        now,
    )?;
    let desired_credits: Vec<CreditDiffRow> = track_credits
        .iter()
        .zip(&track_artist_ids)
        .enumerate()
        .map(|(position, (credit, id))| {
            (
                position as i64,
                id.clone(),
                "main".to_owned(),
                Some(credit.credited_name.clone()),
                credit.join_phrase.clone(),
                credit.mbid.clone(),
            )
        })
        .collect();
    let existing_credits: Vec<CreditDiffRow> = {
        let mut stmt = tx.prepare_cached(crate::scan::sql::READ_TRACK_CREDITS.text())?;
        stmt.query_map(params![track_id], |row| {
            let row = crate::scan::sql::TrackCreditRow::read(row)?;
            Ok((
                row.position,
                row.local_artist_id,
                row.role,
                row.credited_name,
                row.join_phrase,
                row.artist_mbid,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    if existing_credits != desired_credits {
        let rows_before = credit_rows(tx, CreditSide::Track, track_id)?;
        tx.prepare_cached(crate::scan::sql::DROP_TRACK_CREDITS.text())?
            .execute(params![track_id])?;
        let mut stmt = tx.prepare_cached(crate::scan::sql::WRITE_TRACK_CREDIT.text())?;
        for (position, (credit, id)) in track_credits.iter().zip(&track_artist_ids).enumerate() {
            stmt.execute(params![
                track_id,
                position as i64,
                id,
                credit.credited_name,
                credit.join_phrase,
                credit.mbid,
            ])?;
        }
        let rows_after = credit_rows(tx, CreditSide::Track, track_id)?;
        if rows_after != rows_before {
            mark_stale(tx, &album_id)?;
            record_moves(
                tx,
                CreditSide::Track,
                track_id,
                &rows_before,
                &rows_after,
                now,
            )?;
        }
    }

    // Diff `local_track_genres` (local source only, respecting non-local rows).
    let existing_all_genres: Vec<(i64, String, String, GenreSource)> = {
        let mut stmt = tx.prepare_cached(crate::scan::sql::READ_TRACK_GENRES.text())?;
        stmt.query_map(params![track_id], |row| {
            let row = crate::scan::sql::TrackGenreRow::read(row)?;
            Ok((row.position, row.name, row.folded_name, row.source))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut occupied_folded: HashSet<String> = existing_all_genres
        .iter()
        .filter(|(_, _, _, source)| *source != GenreSource::Local)
        .map(|(_, _, folded, _)| folded.clone())
        .collect();
    let existing_local_genres: Vec<(i64, String, String)> = existing_all_genres
        .into_iter()
        .filter(|(_, _, _, source)| *source == GenreSource::Local)
        .map(|(pos, name, folded, _)| (pos, name, folded))
        .collect();
    let raw_genres: Vec<&String> = if tag.genres.is_empty() {
        tag.genre.iter().collect()
    } else {
        tag.genres.iter().collect()
    };
    let mut desired_local_genres: Vec<(i64, String, String)> = Vec::new();
    for (position, genre) in raw_genres
        .iter()
        .copied()
        .filter(|genre| !genre.trim().is_empty())
        .enumerate()
    {
        let trimmed = genre.trim();
        let folded = fold_text(genre);
        if occupied_folded.insert(folded.clone()) {
            desired_local_genres.push((position as i64, trimmed.to_owned(), folded));
        }
    }
    if existing_local_genres != desired_local_genres {
        tx.prepare_cached(crate::scan::sql::DROP_LOCAL_GENRES.text())?
            .execute(params![track_id, GenreSource::Local])?;
        let mut stmt = tx.prepare_cached(crate::scan::sql::WRITE_LOCAL_GENRE.text())?;
        for (position, genre) in raw_genres
            .into_iter()
            .filter(|genre| !genre.trim().is_empty())
            .enumerate()
        {
            stmt.execute(params![
                track_id,
                position as i64,
                genre.trim(),
                fold_text(genre),
                tag_rev,
                GenreSource::Local,
            ])?;
        }
    }

    let from_tags = resolved.album_title_provenance == TagProvenance::Tag
        && resolved.album_artist_provenance == TagProvenance::Tag;
    let grouping_key = album_grouping_key(
        resolved.release_mbid,
        from_tags,
        &resolved.directory,
        &album_title_folded,
        &album_artist_folded,
    );

    Ok(Some(PublishedAlbumTrack {
        album_id,
        track_id: track_id.to_owned(),
        locked,
        grouping_key,
        album_title: resolved.album_title,
        album_title_folded,
        album_artist: resolved.album_artist,
        album_artist_folded,
        raw_album: resolved.raw_album.to_owned(),
        raw_album_artist: raw_album_artist.to_owned(),
        album_artist_sort: tag.album_artist_sort.clone(),
        year: resolved.year,
        original_release_date: tag.original_release_date.clone(),
        genre: tag.genre.clone(),
        compilation: tag.compilation,
        album_artists: tag.album_artists.clone(),
        musicbrainz_album_artist_ids: tag.musicbrainz_album_artist_ids.clone(),
        album_artists_listed: tag.album_artists_listed,
    }))
}

/// Keep `local_albums` (`grouping_key`, title/artist/year, and `local_album_artists`)
/// aligned with inline-refreshed tracks when a `from_match` bundle updates all
/// indexed tracks of an automatic-grouped album to a shared grouping key.
/// Skips manual albums, partial-album updates, and no-op refreshes so no extra
/// triggers fire when album-level fields did not change.
pub(crate) fn sync_published_album_groupings(
    tx: &Connection,
    refreshed: &[PublishedAlbumTrack],
    now: f64,
) -> rusqlite::Result<()> {
    if refreshed.is_empty() {
        return Ok(());
    }
    let mut by_album: std::collections::BTreeMap<&str, Vec<&PublishedAlbumTrack>> =
        std::collections::BTreeMap::new();
    for track in refreshed {
        by_album
            .entry(track.album_id.as_str())
            .or_default()
            .push(track);
    }
    for (album_id, tracks) in by_album {
        if tracks.iter().any(|track| track.locked) {
            continue;
        }
        let Some(first) = tracks.first() else {
            continue;
        };
        if !tracks
            .iter()
            .all(|track| track.grouping_key == first.grouping_key)
        {
            continue;
        }
        let Some(current) = tx
            .prepare_cached(crate::scan::sql::READ_ALBUM_FOR_PUBLISH_SYNC.text())?
            .query_row(
                params![album_id],
                crate::scan::sql::AlbumPublishSyncRow::read,
            )
            .optional()?
        else {
            continue;
        };
        if current.retired_into_album_id.is_some()
            || current.grouping_source == GroupingSource::Manual
        {
            continue;
        }
        let track_ids_json = serde_json::to_string(
            &tracks
                .iter()
                .map(|track| track.track_id.as_str())
                .collect::<Vec<_>>(),
        )
        .unwrap_or_else(|_| "[]".to_owned());
        let other_indexed: i64 = tx
            .prepare_cached(crate::scan::sql::COUNT_OTHER_INDEXED_ALBUM_TRACKS.text())?
            .query_row(params![album_id, track_ids_json], |row| row.get(0))?;
        if other_indexed > 0 {
            continue;
        }

        let album_credits = artists::credits(
            tx,
            &first.album_artists,
            &first.musicbrainz_album_artist_ids,
            first.album_artists_listed,
            &first.album_artist,
            first.album_artist_sort.as_deref(),
        )?;
        let (album_artist_ids, _) = artists::resolve(
            tx,
            &album_credits,
            &[],
            Own {
                run_id: None,
                track_id: None,
                album_id,
            },
            now,
        )?;
        let primary_artist = album_artist_ids
            .first()
            .cloned()
            .unwrap_or_else(|| UNKNOWN_ARTIST_ID.to_owned());

        let effective_year = first.year.or(current.year);
        let effective_orig_date = first
            .original_release_date
            .as_deref()
            .or(current.original_release_date.as_deref());
        let effective_genre = first.genre.as_deref().or(current.primary_genre.as_deref());
        let album_row_changed = current.grouping_key != first.grouping_key
            || current.title != first.album_title
            || current.album_artist_name.as_deref() != Some(first.album_artist.as_str())
            || current.tag_album_title.as_deref() != Some(first.raw_album.as_str())
            || current.tag_album_artist_name.as_deref() != Some(first.raw_album_artist.as_str())
            || current.album_artist_id.as_deref() != Some(primary_artist.as_str())
            || current.album_artist_sort_name != first.album_artist_sort
            || current.year != effective_year
            || current.original_release_date.as_deref() != effective_orig_date
            || current.primary_genre.as_deref() != effective_genre
            || current.is_compilation != first.compilation;
        if album_row_changed {
            tx.prepare_cached(crate::scan::sql::SYNC_PUBLISHED_ALBUM.text())?
                .execute(params![
                    album_id,
                    first.grouping_key,
                    first.album_title,
                    first.album_title_folded,
                    first.album_artist,
                    first.album_artist_folded,
                    first.raw_album,
                    first.raw_album_artist,
                    primary_artist,
                    first.album_artist_sort,
                    first.year,
                    first.original_release_date,
                    first.genre,
                    first.compilation,
                    crate::clock::ms(now),
                ])?;
        }

        let desired_album_credits: Vec<CreditDiffRow> = album_credits
            .iter()
            .zip(&album_artist_ids)
            .enumerate()
            .map(|(position, (credit, id))| {
                (
                    position as i64,
                    id.clone(),
                    "main".to_owned(),
                    Some(credit.credited_name.clone()),
                    credit.join_phrase.clone(),
                    credit.mbid.clone(),
                )
            })
            .collect();
        let existing_album_credits: Vec<CreditDiffRow> = {
            let mut stmt = tx.prepare_cached(crate::scan::sql::READ_ALBUM_CREDITS.text())?;
            stmt.query_map(params![album_id], |row| {
                let row = crate::scan::sql::AlbumCreditRow::read(row)?;
                Ok((
                    row.position,
                    row.local_artist_id,
                    row.role,
                    row.credited_name,
                    row.join_phrase,
                    row.artist_mbid,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        if existing_album_credits != desired_album_credits {
            let rows_before = credit_rows(tx, CreditSide::Album, album_id)?;
            let mut stmt = tx.prepare_cached(crate::scan::sql::WRITE_ALBUM_CREDIT.text())?;
            let mut written = 0i64;
            for (position, (credit, id)) in album_credits.iter().zip(&album_artist_ids).enumerate()
            {
                stmt.execute(params![
                    album_id,
                    position as i64,
                    id,
                    credit.credited_name,
                    credit.join_phrase,
                    credit.mbid,
                ])?;
                written += 1;
            }
            tx.prepare_cached(crate::scan::sql::DROP_ALBUM_CREDITS_FROM.text())?
                .execute(params![album_id, written])?;
            let rows_after = credit_rows(tx, CreditSide::Album, album_id)?;
            if rows_after != rows_before {
                mark_stale(tx, album_id)?;
                record_moves(
                    tx,
                    CreditSide::Album,
                    album_id,
                    &rows_before,
                    &rows_after,
                    now,
                )?;
            }
        }
    }
    Ok(())
}

/// Existing track row matched at the path or relocated from a moved path.
struct PathReconciliation {
    previous: Option<(String, String)>,
    replaced: Option<AtPath>,
    continued: Option<AtPath>,
}

fn reconcile_track_at_path(
    tx: &Connection,
    run_id: Option<&str>,
    item: &CommitIndexedItem,
    adopted: Option<&Adopted<'_>>,
    names: &AlbumNames<'_>,
    earlier_names: &[AlbumNames<'_>],
    resolved: &ResolvedTags<'_>,
) -> rusqlite::Result<PathReconciliation> {
    let at_path: Option<AtPath> = tx
        .prepare_cached(crate::scan::sql::TRACK_AT_PATH_FACTS.text())?
        .query_row(params![item.root_id, item.relative_path], |row| {
            let row = crate::scan::sql::TrackFacts::read(row)?;
            Ok(AtPath {
                id: row.id,
                album_id: row.local_album_id,
                availability: row.availability,
                duration_seconds: row.duration_seconds,
                recording_mbid: row.embedded_recording_mbid,
                title_folded: row.title_folded,
                title_provenance: row.title_provenance,
                disc_number: row.disc_number,
                track_number: row.track_number,
                sample_rate: row.sample_rate,
                bit_depth: row.bit_depth,
                channels: row.channels,
                tag_album_title: row.tag_album_title,
                tag_album_artist_name: row.tag_album_artist_name,
                release_mbid: row.embedded_release_mbid,
                release_group_mbid: row.embedded_release_group_mbid,
                release_track_mbid: row.embedded_release_track_mbid,
                has_edition_tags: row.has_edition_tags,
                media: row.media,
                barcode: row.barcode,
                catalog_number: row.catalog_number,
                release_country: row.release_country,
                total_discs: row.total_discs,
                isrcs: row.isrcs,
            })
        })
        .optional()?;
    let mut replaced: Option<AtPath> = None;
    let mut continued: Option<AtPath> = None;
    let mut previous: Option<(String, String)> = match at_path {
        Some(row) if run_id.is_some() && adopted.is_none() && other_music(&row, item) => {
            give_up_path(tx, &row.id, item)?;
            replaced = Some(row);
            None
        }
        Some(row) => {
            let previous = Some((row.id.clone(), row.album_id.clone()));
            continued = Some(row);
            previous
        }
        None => None,
    };
    if previous.is_none()
        && let Some(run_id) = run_id
    {
        let recording = item
            .tags
            .tag
            .musicbrainz_recording_id
            .as_deref()
            .map(str::trim)
            .filter(|mbid| !mbid.is_empty());
        let mut moved = None;
        let candidates: Vec<Option<&str>> = if earlier_names.is_empty() {
            vec![None]
        } else {
            earlier_names
                .iter()
                .map(|earlier| Some(earlier.artist_folded.as_str()))
                .collect()
        };
        for earlier_artist in candidates {
            let key = TrackKey {
                recording_mbid: recording,
                album_title_folded: &names.title_folded,
                album_artist_folded: &names.artist_folded,
                earlier_album_artist_folded: earlier_artist,
                title_folded: &resolved.title_folded,
                disc_number: resolved.disc_number,
                track_number: i64::from(resolved.track_number),
                duration_seconds: item.tags.header.duration_seconds,
            };
            if let Some(found) = find_moved_track(tx, run_id, &key)? {
                moved = Some(found);
                break;
            }
        }
        if let Some((moved_id, moved_album)) = moved {
            tx.prepare_cached(crate::scan::sql::MOVE_TRACK_PATH.text())?
                .execute(params![
                    moved_id,
                    item.root_id,
                    item.relative_path,
                    sha256_hex(&item.relative_path),
                    item.absolute_path,
                ])?;
            previous = Some((moved_id, moved_album));
        }
    }
    Ok(PathReconciliation {
        previous,
        replaced,
        continued,
    })
}

fn allocate_track_id(
    tx: &Connection,
    item: &CommitIndexedItem,
    previous: Option<&(String, String)>,
    adopted: Option<&Adopted<'_>>,
) -> rusqlite::Result<String> {
    match (previous, adopted) {
        (Some((id, _)), _) => Ok(id.clone()),
        (None, Some(adopted)) => Ok(adopted.track_id.to_owned()),
        (None, None) => {
            let stable = stable_id(&format!("track:{}:{}", item.root_id, item.relative_path));
            let taken: bool = tx
                .prepare_cached(crate::scan::sql::TRACK_EXISTS.text())?
                .query_row(params![stable], |row| row.get(0))?;
            Ok(if taken {
                uuid::Uuid::new_v4().to_string()
            } else {
                stable
            })
        }
    }
}

fn upsert_track_row(
    tx: &Connection,
    item: &CommitIndexedItem,
    track_id: &str,
    album_id: &str,
    resolved: &ResolvedTags<'_>,
    tag_revision: &str,
) -> rusqlite::Result<(String, String)> {
    let tag = &item.tags.tag;
    let header = &item.tags.header;
    let file_format = crate::tags::format_for_path(std::path::Path::new(&item.relative_path))
        .map(|format| format.as_str().to_owned())
        .unwrap_or_else(|_| "unknown".to_owned());
    let policy = item.effective_policy.as_str();
    tx.prepare_cached(crate::scan::sql::WRITE_TRACK_ROW.text())?
        .execute(params![
            track_id,
            album_id,
            item.root_id,
            item.absolute_path,
            item.relative_path,
            sha256_hex(&item.relative_path),
            item.size_bytes as i64,
            item.mtime_ns,
            exact_stat_revision(item.size_bytes, item.mtime_ns),
            tag_revision,
            crate::clock::ms(item.tags_read_at),
            resolved.title,
            resolved.title_folded,
            resolved.track_artist,
            fold_text(&resolved.track_artist),
            resolved.album_title,
            fold_text(&resolved.album_title),
            resolved.album_artist,
            fold_text(&resolved.album_artist),
            resolved.raw_album,
            tag.album_artist.as_deref().unwrap_or("").trim(),
            resolved.disc_number,
            i64::from(resolved.track_number),
            resolved.year,
            tag.genre,
            tag.genre.as_deref().map(fold_text),
            tag.release_type,
            tag.title_sort,
            tag.artist_sort,
            tag.album_sort,
            tag.album_artist_sort,
            tag.disc_subtitle,
            tag.compilation,
            tag.musicbrainz_release_group_id,
            tag.musicbrainz_release_id,
            tag.musicbrainz_recording_id,
            tag.musicbrainz_release_track_id,
            tag.musicbrainz_artist_id,
            tag.musicbrainz_album_artist_id,
            header.duration_seconds,
            file_format,
            header.bitrate_kbps,
            header.sample_rate,
            header.bit_depth,
            header.channels,
            tag.replaygain_track_gain,
            tag.replaygain_album_gain,
            tag.replaygain_track_peak,
            tag.replaygain_album_peak,
            item.policy_revision,
            policy,
            resolved.title_provenance,
            resolved.album_title_provenance,
            resolved.album_artist_provenance,
            header.duration_measured,
        ])?;
    tx.prepare_cached(crate::scan::sql::TRACK_AND_ALBUM_AT_PATH.text())?
        .query_row(params![item.root_id, item.relative_path], |row| {
            let row = crate::scan::sql::TrackAndAlbum::read(row)?;
            Ok((row.id, row.local_album_id))
        })
}

struct RereadOutcome {
    new_copy: Option<NewCopy>,
    renamed: bool,
    reread_changed: bool,
    first_hints: bool,
    first_isrcs: bool,
    isrcs: String,
}

#[allow(clippy::too_many_arguments)]
fn evaluate_reread_and_copy(
    tx: &Connection,
    run_id: Option<&str>,
    item: &CommitIndexedItem,
    adopted: Option<&Adopted<'_>>,
    locked: bool,
    continued: Option<AtPath>,
    stored_album: &str,
    resolved: &ResolvedTags<'_>,
) -> rusqlite::Result<RereadOutcome> {
    let tag = &item.tags.tag;
    let retagged = |read: &str, stored: &Option<String>| {
        stored
            .as_deref()
            .map(str::trim)
            .is_some_and(|stored| !stored.is_empty() && fold_text(stored) != fold_text(read))
    };
    let read_album_artist = tag.album_artist.as_deref().unwrap_or("").trim();
    let retagged_tags = continued.as_ref().is_some_and(|row| {
        run_id.is_some()
            && adopted.is_none()
            && !locked
            && item.verdict_counter == Counter::Changed.column()
            && row.album_id == stored_album
            && (retagged(resolved.raw_album, &row.tag_album_title)
                || (!read_album_artist.is_empty()
                    && retagged(read_album_artist, &row.tag_album_artist_name)))
    });
    let id = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    };
    let edition = &tag.edition;
    let isrcs = edition.isrcs.join(",");
    let hints_differ = |row: &AtPath| {
        row.has_edition_tags
            && (id(&row.media) != id(&edition.media)
                || id(&row.barcode) != id(&edition.barcode)
                || id(&row.catalog_number) != id(&edition.catalog_number)
                || id(&row.release_country) != id(&edition.release_country)
                || row.total_discs != edition.total_discs.map(i64::from)
                || row.isrcs.as_deref().is_some_and(|stored| stored != isrcs))
    };
    let first_isrcs = continued
        .as_ref()
        .is_some_and(|row| row.has_edition_tags && row.isrcs.is_none())
        && run_id.is_some()
        && item.verdict_counter == Counter::Unchanged.column()
        && item.effective_policy == EffectivePolicy::Automatic
        && !edition.isrcs.is_empty();
    let first_hints = continued.as_ref().is_some_and(|row| !row.has_edition_tags)
        && run_id.is_some()
        && item.verdict_counter == Counter::Unchanged.column()
        && item.effective_policy == EffectivePolicy::Automatic
        && !EditionHints::of_file(
            edition.media.as_deref(),
            edition.barcode.as_deref(),
            edition.catalog_number.as_deref(),
            edition.release_country.as_deref(),
            edition.total_discs.filter(|total| *total >= 2),
            tag.disc_number,
        )
        .is_empty();
    let reread_changed = continued.as_ref().is_none_or(|row| {
        id(&row.recording_mbid) != id(&tag.musicbrainz_recording_id)
            || id(&row.release_mbid) != id(&tag.musicbrainz_release_id)
            || id(&row.release_group_mbid) != id(&tag.musicbrainz_release_group_id)
            || id(&row.release_track_mbid) != id(&tag.musicbrainz_release_track_id)
            || row.title_folded != resolved.title_folded
            || row.disc_number != resolved.disc_number
            || row.track_number != i64::from(resolved.track_number)
            || retagged(resolved.raw_album, &row.tag_album_title)
            || (!read_album_artist.is_empty()
                && retagged(read_album_artist, &row.tag_album_artist_name))
            || hints_differ(row)
    });
    let new_copy = match continued {
        Some(row)
            if run_id.is_some()
                && adopted.is_none()
                && new_copy(
                    &row,
                    item,
                    stored_album,
                    resolved.disc_number,
                    i64::from(resolved.track_number),
                )
                && crate::publish::record::record(tx, &row.id)?.exists()
                && !takeover::is_marked(tx, &row.album_id)?
                && crate::publish::record::forget(tx, &row.id)? =>
        {
            Some(NewCopy {
                before: Sound::of_row(&row),
                after: Sound::of_file(item),
                track_id: row.id,
                album_id: row.album_id,
            })
        }
        _ => None,
    };
    let renamed = retagged_tags && new_copy.is_none();
    Ok(RereadOutcome {
        new_copy,
        renamed,
        reread_changed,
        first_hints,
        first_isrcs,
        isrcs,
    })
}

#[allow(clippy::too_many_arguments)]
fn sync_edition_credits_and_genres(
    tx: &Connection,
    track_id: &str,
    tag: &crate::tags::AudioTag,
    track_credits: &[artists::Credit],
    track_artist_ids: &[String],
    tag_revision: &str,
    now: f64,
    reread: &RereadOutcome,
) -> rusqlite::Result<(Option<String>, Option<String>)> {
    let edition = &tag.edition;
    let blank = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    tx.prepare_cached(crate::scan::sql::WRITE_EDITION_TAGS.text())?
        .execute(params![
            track_id,
            blank(&edition.media),
            blank(&edition.barcode),
            blank(&edition.catalog_number),
            blank(&edition.release_country),
            edition.total_discs,
            edition.release_date,
            track_total(edition),
            reread.isrcs,
        ])?;
    let relook = if reread.first_hints {
        tx.prepare_cached(crate::scan::sql::UNSETTLED_ALBUM_OF_TRACK.text())?
            .query_row(params![track_id], |row| row.get::<_, String>(0))
            .optional()?
    } else {
        None
    };
    let stuck = if reread.first_isrcs {
        tx.prepare_cached(crate::scan::sql::STUCK_ALBUM_OF_TRACK.text())?
            .query_row(params![track_id], |row| row.get::<_, String>(0))
            .optional()?
    } else {
        None
    };
    let rows_before = credit_rows(tx, CreditSide::Track, track_id)?;
    tx.prepare_cached(crate::scan::sql::DROP_TRACK_CREDITS.text())?
        .execute(params![track_id])?;
    let mut track_artist_rows = tx.prepare_cached(crate::scan::sql::WRITE_TRACK_CREDIT.text())?;
    for (position, (credit, id)) in track_credits.iter().zip(track_artist_ids).enumerate() {
        track_artist_rows.execute(params![
            track_id,
            position as i64,
            id,
            credit.credited_name,
            credit.join_phrase,
            credit.mbid,
        ])?;
    }
    let rows_after = credit_rows(tx, CreditSide::Track, track_id)?;
    if rows_after != rows_before {
        let album: String = tx
            .prepare_cached(crate::scan::sql::ALBUM_OF_TRACK.text())?
            .query_row(params![track_id], |row| row.get(0))?;
        mark_stale(tx, &album)?;
        record_moves(
            tx,
            CreditSide::Track,
            track_id,
            &rows_before,
            &rows_after,
            now,
        )?;
    }
    tx.prepare_cached(crate::scan::sql::DROP_LOCAL_GENRES.text())?
        .execute(params![track_id, GenreSource::Local])?;
    let genres: Vec<&String> = if tag.genres.is_empty() {
        tag.genre.iter().collect()
    } else {
        tag.genres.iter().collect()
    };
    let mut genre_rows = tx.prepare_cached(crate::scan::sql::WRITE_LOCAL_GENRE.text())?;
    for (position, genre) in genres
        .into_iter()
        .filter(|genre| !genre.trim().is_empty())
        .enumerate()
    {
        genre_rows.execute(params![
            track_id,
            position as i64,
            genre.trim(),
            fold_text(genre),
            tag_revision,
            GenreSource::Local,
        ])?;
    }
    Ok((relook, stuck))
}

/// Write one file's catalog rows.
fn write_item(
    tx: &Connection,
    run_id: Option<&str>,
    item: &CommitIndexedItem,
    adopted: Option<&Adopted<'_>>,
    inferred_compilation: bool,
) -> rusqlite::Result<Written> {
    let tag = &item.tags.tag;
    let header = &item.tags.header;
    let now = item.tags_read_at;
    let mut resolved = resolve_item_tags(item, inferred_compilation);

    let track_credits = artists::credits(
        tx,
        &tag.artists,
        &tag.musicbrainz_artist_ids,
        tag.artists_listed,
        &resolved.track_artist,
        tag.artist_sort.as_deref(),
    )?;

    fn names_by<'a>(artist: &str, resolved: &'a ResolvedTags<'a>) -> AlbumNames<'a> {
        AlbumNames {
            release_mbid: resolved.release_mbid,
            from_tags: resolved.album_title_provenance == TagProvenance::Tag
                && resolved.album_artist_provenance == TagProvenance::Tag,
            directory: &resolved.directory,
            title_folded: fold_text(&resolved.album_title),
            artist_folded: fold_text(artist),
        }
    }
    let names = names_by(&resolved.album_artist, &resolved);
    let earlier_names: Vec<AlbumNames<'_>> = resolved
        .earlier_album_artists
        .iter()
        .map(|artist| names_by(artist, &resolved))
        .collect();

    let PathReconciliation {
        previous,
        replaced,
        continued,
    } = reconcile_track_at_path(tx, run_id, item, adopted, &names, &earlier_names, &resolved)?;

    let membership: Option<crate::scan::sql::TrackMembership> = match &previous {
        Some((id, _)) => tx
            .prepare_cached(crate::scan::sql::TRACK_MEMBERSHIP.text())?
            .query_row(params![id], crate::scan::sql::TrackMembership::read)
            .optional()?,
        None => None,
    };
    let locked = membership
        .as_ref()
        .is_some_and(|row| row.locked || row.album_grouping_locked);
    let legacy = membership
        .as_ref()
        .is_some_and(|row| row.membership_source == GroupingSource::LegacyImport);
    let (names, earlier_names) = if let Some(pos) = earlier_names.iter().position(|earlier| {
        membership
            .as_ref()
            .is_some_and(|row| row.album_artist_folded == earlier.artist_folded)
    }) {
        let mut list = earlier_names;
        let chosen = list.swap_remove(pos);
        (chosen, Vec::new())
    } else {
        (names, earlier_names)
    };
    let joined = adopted.and_then(|adopted| adopted.album_id);
    let (album_id, names) = match (&previous, locked, joined) {
        (_, _, Some(joined)) => (joined.to_owned(), names),
        (Some((_, album)), true, None) => (album.clone(), names),
        _ => {
            let (album_id, by_earlier) = resolve_album(
                tx,
                &names,
                &Place::new(
                    run_id,
                    &item.root_id,
                    &resolved.directory,
                    &names,
                    &album_folder(&item.relative_path),
                ),
                previous.as_ref().map(|(_, album)| album.as_str()),
                legacy,
                &earlier_names,
            )?;
            match by_earlier {
                Some(index) => {
                    let mut list = earlier_names;
                    (album_id, list.swap_remove(index))
                }
                None => (album_id, names),
            }
        }
    };
    let grouping_key = names.key();
    let matched_earlier = resolved
        .earlier_album_artists
        .iter()
        .copied()
        .find(|earlier| names.artist_folded == fold_text(earlier))
        .map(str::to_owned);
    if let Some(earlier) = matched_earlier {
        resolved.album_artist = earlier;
    }

    let album_credits = artists::credits(
        tx,
        &tag.album_artists,
        &tag.musicbrainz_album_artist_ids,
        tag.album_artists_listed,
        &resolved.album_artist,
        tag.album_artist_sort.as_deref(),
    )?;
    let locked_off_key = locked
        && run_id.is_some()
        && adopted.is_none()
        && !tx
            .prepare_cached(crate::scan::sql::ALBUM_HAS_GROUPING_KEY.text())?
            .query_row(params![album_id, grouping_key], |row| row.get::<_, bool>(0))?;
    let (album_artist_ids, track_artist_ids) = artists::resolve(
        tx,
        &album_credits,
        &track_credits,
        Own {
            run_id,
            track_id: previous.as_ref().map(|(id, _)| id.as_str()),
            album_id: &album_id,
        },
        now,
    )?;
    if !locked && joined.is_none() {
        write_album(
            tx,
            &album_id,
            item,
            &album_credits,
            &album_artist_ids,
            &AlbumRow {
                grouping_key: &grouping_key,
                album_title: &resolved.album_title,
                album_artist: &resolved.album_artist,
                raw_album: resolved.raw_album,
                year: resolved.year,
                now,
            },
        )?;
    }

    let track_id = allocate_track_id(tx, item, previous.as_ref(), adopted)?;
    let tag_revision = tag_revision(tag);
    let (track_id, stored_album) =
        upsert_track_row(tx, item, &track_id, &album_id, &resolved, &tag_revision)?;
    let reread = evaluate_reread_and_copy(
        tx,
        run_id,
        item,
        adopted,
        locked,
        continued,
        &stored_album,
        &resolved,
    )?;
    let (relook, stuck) = sync_edition_credits_and_genres(
        tx,
        &track_id,
        tag,
        &track_credits,
        &track_artist_ids,
        &tag_revision,
        now,
        &reread,
    )?;

    let moved_from = previous
        .map(|(_, album)| album)
        .filter(|album| *album != stored_album);
    if let Some(left) = &moved_from
        && let Some(run_id) = run_id
    {
        tx.prepare_cached(crate::scan::sql::RECORD_ALBUM_MOVE.text())?
            .execute(params![
                run_id,
                item.root_id,
                item.relative_path,
                track_id,
                left
            ])?;
    }
    let other_music = replaced.map(|row| OtherMusic {
        old_track_id: row.id,
        old_album_id: row.album_id,
        new_track_id: track_id.clone(),
        old_seconds: row.duration_seconds,
        new_seconds: header.duration_seconds,
    });
    Ok(Written {
        track_id,
        album_id: stored_album,
        moved_from,
        other_music,
        new_copy: reread.new_copy,
        locked_off_key,
        renamed: reread.renamed,
        reread_changed: reread.reread_changed,
        relook,
        stuck,
    })
}

/// How long the rows a retag left behind must have been missing, when
/// they are half the album or more, before the album is followed. A share that drops out for a few scans
/// must not hand the album's row and chosen edition to the few files that
/// were retagged meanwhile. A missing row with no time counts as long
/// gone.
const LONG_GONE_SECONDS: f64 = 86_400.0;

/// An album a track left in this run. It is followed when its files were
/// retagged together:
///
/// - no track row holds it any more (`holds!`), but rows locked to it whose
///   own tags were retagged with the rest ([`locked_rows_following`]):
///   they stay on it, locked, and count as moved;
/// - no track that left it in an earlier run sits on a piece of it
///   ([`has_counted_departure`]): an album retagged over two runs, or split
///   over two, is settled when the run ends ([`join_across_scans`]);
/// - every track that left it in this run sits on one album;
/// - that album holds no other track row, or only rows this run first
///   indexed on a row this run made: files added with the retag, which
///   come along;
/// - when no more of its tracks moved than stayed behind (moved counts
///   the tracks that left it in this run, never the added files), each
///   row that stayed is excluded or has been missing a day
///   ([`LONG_GONE_SECONDS`]). Until then nothing is done and nothing is
///   recorded.
///
/// The old row then takes over the new name and key, keeping its id,
/// reviews and pins, and the new row goes, its tracks, plays, favorites
/// and playlist entries passing to the old one. Rows left behind (missing
/// or excluded tracks) are not written: they stay on the old row with
/// their ids, plays and track matches. An album with an edition someone
/// chose and no file the app wrote is stamped for automatic management
/// to leave alone ([`stamp_if_retagged_by_hand`]). Returns the album that
/// went.
///
/// A match or a review that landed on the new row while the scan was half
/// way through the album is settled by `settle_followed_match`: a
/// person's match is never replaced, and two people's different choices
/// leave both rows as they are. Work a person started on the new row (a
/// preview, a draft, an override, anything the audit log names) is never
/// rewritten to name another row: it keeps the new row from being
/// deleted, so both rows stay.
///
/// When the two rows look like one retagged album and both stay, the pair
/// is recorded with the reason and the log names the two, once
/// ([`RetagPair::leave_apart`]): two chosen matches differ, or the new row
/// could not be deleted. A pair on record is left as it is here, unless
/// the store failed the last time and the pair is still open: one a
/// person joined or dismissed is theirs. The end of the run tries the
/// open pairs again as a merge that keeps the new row
/// ([`join_across_scans`]): after a store error, live work, or work on the
/// new row. Nothing is recorded when the
/// tracks went to an album that was there before or that holds tracks
/// from elsewhere (a person joining albums), or to more than one album
/// (a split).
fn follow_regrouped(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<Option<String>> {
    if has_counted_departure(tx, run_id, album_id, now)? {
        return Ok(None);
    }
    let destinations: Vec<String> = tx
        .prepare_cached(crate::scan::sql::ALBUMS_TRACKS_MOVED_TO.text())?
        .query_map(params![run_id, album_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let [target] = destinations.as_slice() else {
        return Ok(None);
    };
    if target == album_id {
        return Ok(None);
    }
    let Some(locked) = locked_rows_following(tx, run_id, album_id, target)? else {
        return Ok(None);
    };
    let pair = RetagPair {
        old: album_id,
        new: target,
        now,
    };
    // A pair on record is left as it is. Only one the store failed on,
    // and that no person has settled since, is tried again.
    let retry = (RetagPairReason::StoreError, RetagPairState::Open);
    if retag_pairs::recorded(tx, album_id, target)?.is_some_and(|recorded| recorded != retry) {
        return Ok(None);
    }
    // The new row holds tracks that did not come from this album. When
    // the row or one of those tracks was there before this run, a person
    // retagged the album into another one: nothing to say about it. When
    // this run made the row and first indexed every one of those tracks,
    // files were added along with the retag, and they come along.
    if !holds_only_its_retag(tx, run_id, target, album_id)? {
        return Ok(None);
    }
    // Files added with the retag never left the album: only the tracks
    // that moved from it count against those that stayed.
    let (moved, stayed): (i64, i64) = tx
        .prepare_cached(crate::scan::sql::REGROUPED_COUNTS.text())?
        .query_row(params![run_id, album_id, target], |row| {
            let row = crate::scan::sql::RegroupedCounts::read(row)?;
            Ok((row.moved, row.stayed))
        })?;
    let following = locked.len() as i64;
    if waits_for_the_rest(
        tx,
        album_id,
        moved + following,
        stayed - following,
        &locked,
        now,
    )? {
        return Ok(None);
    }
    if chosen_matches_differ(tx, target, album_id)? {
        pair.leave_apart(tx, RetagPairReason::ChosenMatchesDiffer, None)?;
        return Ok(None);
    }
    let followed = savepoint(tx, "follow_album", || {
        tx.execute(
            crate::scan::sql::COPY_ALBUM_GROUPING.text(),
            params![album_id, target],
        )?;
        tx.execute(
            crate::scan::sql::MOVE_ALBUM_TRACKS.text(),
            params![album_id, target],
        )?;
        tx.execute(
            crate::scan::sql::DROP_ALBUM_CREDITS.text(),
            params![album_id],
        )?;
        tx.execute(
            crate::scan::sql::MOVE_ALBUM_CREDITS.text(),
            params![album_id, target],
        )?;
        mark_stale(tx, album_id)?;
        tx.execute(crate::scan::sql::DROP_ALBUM_ARTWORK.text(), params![target])?;
        tx.execute(crate::scan::sql::DROP_ALBUM_JOBS.text(), params![target])?;
        settle_followed_match(tx, target, album_id, now)?;
        // What people made of the new row since an earlier window of this
        // run created it. Every play filed under the new row names one of
        // the tracks moved above, or no track, so each lands on the kept
        // row. Written by track all the same: a play must never be parted
        // from its track should the new row ever hold another album's.
        tx.execute(
            crate::scan::sql::MOVE_ALBUM_PLAYS.text(),
            params![album_id, target],
        )?;
        retarget_references(tx, "album", target, album_id)?;
        tx.execute(
            crate::scan::sql::MOVE_ALBUM_PLAYLIST_TRACKS.text(),
            params![album_id, target],
        )?;
        tx.execute(crate::scan::sql::DROP_ALBUM.text(), params![target])?;
        stamp_if_retagged_by_hand(tx, album_id, album_id, now)
    })?;
    match followed {
        Ok(_) => Ok(Some(target.clone())),
        Err(error) => {
            let reason = if foreign_key_refused(&error) {
                RetagPairReason::WorkOnNewRow
            } else {
                RetagPairReason::StoreError
            };
            pair.leave_apart(tx, reason, Some(&error))?;
            Ok(None)
        }
    }
}

/// After a follow, and for the half of an album retagged in a first
/// sitting: when `edition_of` has an edition someone chose (a release a
/// person picked or v2 carried, or a custom edition) and the app has no
/// record of any file on `album_id`, stamp `album_id` for automatic
/// management, which then leaves it unmanaged instead of writing the old
/// edition's name back over the retag. An album with a file the app wrote
/// is left to the check of those bytes, which tells the app's own retag
/// from a person's. Returns whether it stamped.
fn stamp_if_retagged_by_hand(
    tx: &rusqlite::Transaction<'_>,
    edition_of: &str,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    let custom: bool = tx
        .prepare_cached(crate::scan::sql::STAMP_IF_RETAGGED_BY_HAND.text())?
        .query_row(params![edition_of], |row| row.get(0))?;
    if !custom && !release_chosen(tx, edition_of)? {
        return Ok(false);
    }
    if album_has_record(tx, album_id)? {
        return Ok(false);
    }
    automatic::stamp_retag_followed(tx, album_id, now)?;
    Ok(true)
}

/// Whether `target` holds only the tracks that left `album_id` in this
/// run, or besides them only rows this run first indexed on a row this run
/// made: files added with the retag. Rows that were there before the run,
/// or a row made earlier, mean a person put the tracks into another album.
fn holds_only_its_retag(
    tx: &Connection,
    run_id: &str,
    target: &str,
    album_id: &str,
) -> rusqlite::Result<bool> {
    let (foreign, older): (bool, bool) = tx
        .prepare_cached(crate::scan::sql::HOLDS_ONLY_ITS_RETAG.text())?
        .query_row(params![run_id, target, album_id], |row| {
            let row = crate::scan::sql::RetagHolds::read(row)?;
            Ok((row.foreign_rows, row.older))
        })?;
    Ok(!(foreign && older))
}

/// Whether joining an album to the row its tracks moved to waits for the
/// rest of it: when no more of its tracks `moved` than `stayed` on it,
/// every row that stayed must be excluded or have been missing a day
/// ([`LONG_GONE_SECONDS`]; a missing row with no time counts as long gone).
/// The rows in `moved_ids` moved but still sit on the album, and are not
/// read.
///
/// A row whose path other music took stays behind for good: an
/// `other_music_at_path` action of the album names it, and it is still at
/// its hidden name. It is never read as excluded or long gone, so the
/// album goes ahead only when more of its tracks moved than stayed or were
/// replaced by other music. A row put back at a real path since no longer
/// counts.
pub(crate) fn waits_for_the_rest(
    tx: &Connection,
    album_id: &str,
    moved: i64,
    stayed: i64,
    moved_ids: &[String],
    now: f64,
) -> rusqlite::Result<bool> {
    if moved > stayed {
        return Ok(false);
    }
    let moved_ids = serde_json::to_string(moved_ids)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    tx.prepare_cached(crate::scan::sql::WAITS_FOR_THE_REST.text())?
        .query_row(
            params![
                album_id,
                crate::clock::ms(now - LONG_GONE_SECONDS),
                moved_ids,
                format!("{HIDDEN_PREFIX}gone/")
            ],
            |row| row.get(0),
        )
}

/// Whether a statement failed because a row elsewhere still names the row
/// it would delete or re-point. SQLite reports a plain foreign key as
/// `SQLITE_CONSTRAINT_FOREIGNKEY` and one with `ON DELETE RESTRICT` as
/// `SQLITE_CONSTRAINT_TRIGGER` with the message "FOREIGN KEY constraint
/// failed". Probed on SQLite 3.46.1; the build bundles 3.46.0, where the
/// brief with a plan on the new row sees the same.
fn foreign_key_refused(error: &rusqlite::Error) -> bool {
    let rusqlite::Error::SqliteFailure(failure, message) = error else {
        return false;
    };
    failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
        || (failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
            && message
                .as_deref()
                .is_some_and(|message| message.contains("FOREIGN KEY")))
}

/// An album's old row and the new row its retagged files sit on, when the
/// two are not joined.
pub(crate) struct RetagPair<'a> {
    pub(crate) old: &'a str,
    pub(crate) new: &'a str,
    pub(crate) now: f64,
}

impl RetagPair<'_> {
    /// Record the pair with the reason both rows stay, and say so in the
    /// log, once: a pair already on record is neither written nor logged
    /// again. Runs in the window's transaction, outside the follow's
    /// savepoint, so it lands with the rows it describes.
    pub(crate) fn leave_apart(
        &self,
        tx: &Connection,
        reason: RetagPairReason,
        error: Option<&rusqlite::Error>,
    ) -> rusqlite::Result<()> {
        let now_ms = (self.now * 1000.0) as i64;
        if retag_pairs::record(tx, self.old, self.new, reason, now_ms)? {
            tracing::warn!(
                album_id = self.old,
                target = self.new,
                reason = reason.as_str(),
                error = error.map(tracing::field::display),
                "retagged album was not joined with its new row; both kept"
            );
        }
        Ok(())
    }
}

/// Drop an album left with no tracks, with its scan-owned joins. Rows that
/// reference the album elsewhere (identities, reviews) keep it, and so do
/// a favorite, a rating and a playlist entry, which name it without a
/// foreign key:
/// the album may be the old half of a retag that a later scan joins, and
/// they go with it then.
fn drop_if_empty(tx: &Connection, album_id: &str) -> rusqlite::Result<()> {
    let kept: bool = tx
        .prepare_cached(crate::scan::sql::ALBUM_STILL_HELD.text())?
        .query_row(params![album_id], |row| row.get(0))?;
    if kept {
        return Ok(());
    }
    let dropped = savepoint(tx, "drop_album", || {
        tx.execute(
            crate::scan::sql::DROP_ALBUM_CREDITS.text(),
            params![album_id],
        )?;
        tx.execute(
            crate::scan::sql::DROP_ALBUM_ARTWORK.text(),
            params![album_id],
        )?;
        tx.execute(crate::scan::sql::DROP_ALBUM.text(), params![album_id])
    })?;
    if let Err(error) = dropped {
        tracing::debug!(%error, album_id, "emptied album still referenced; kept");
    }
    Ok(())
}

/// An album that received tracks in this run from an album a track still
/// holds (`holds!`) may be half of a retag the scan has not finished
/// reading. It is not offered for identification yet: a job would judge
/// half an album, and a match written on this row keeps the old row from
/// taking it over. Read from the run's move rows, so a resumed run holds
/// the same albums.
fn held_back(tx: &Connection, run_id: &str, album_id: &str) -> rusqlite::Result<bool> {
    tx.prepare_cached(crate::scan::sql::ALBUM_HELD_BACK_IN_RUN.text())?
        .query_row(params![run_id, album_id], |row| row.get(0))
}

/// Whether a scan that has not ended moved a track onto this album from
/// another album that a track still holds (`holds!`): the album may be
/// the new row of a retag the scan is half way through, which the old row
/// takes over when the retag has been read to the end. Catalog cleanup
/// asks before it retires a row into the album, which would stop that.
/// The surviving row of a retag already followed answers no.
pub(crate) fn awaits_retag(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        crate::scan::sql::ALBUM_AWAITS_RETAG.text(),
        params![album_id],
        |row| row.get(0),
    )
}

/// The automatic-policy albums this run moved tracks to from one album,
/// when no track holds that album any more (`holds!`): nothing more can
/// arrive from it, so they are due their offer.
fn released_by(tx: &Connection, run_id: &str, album_id: &str) -> rusqlite::Result<Vec<String>> {
    tx.prepare_cached(crate::scan::sql::ALBUMS_RELEASED_BY.text())?
        .query_map(params![run_id, album_id], |row| row.get(0))?
        .collect()
}

/// One pass of what a run settles once it has ended: its name, which is
/// also its lane turns' name. `SqliteScanStore::end_pass` knows its work.
pub(super) struct EndPass {
    pub(super) name: EndPassName,
}

/// Albums the run moved tracks off that are still live.
pub(super) fn albums_left(conn: &Connection, run_id: &str) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(crate::scan::sql::ALBUMS_LEFT.text())?
        .query_map(params![run_id], |row| row.get(0))?
        .collect()
}

/// What a run settles once it has ended, however it ended, while its move
/// and inventory rows are still there. Each pass is its own write after
/// the run's state has changed, so a slow or failing pass never keeps the
/// run from ending; `SqliteScanStore::settle_ended_runs` runs them. In
/// order:
///
/// 1. albums retagged across scans (`join_across_scans_album`);
/// 2. the half of an album retagged in a first sitting takes the old
///    album's "leave unmanaged", its taken-over mark and the stamp
///    (`carry_run_pair`);
/// 3. albums whose files were replaced by another album's on the same
///    edition are joined to it (`join_replaced_album`), and copies of one
///    edition with no track in common join into one
///    (`join_copies_for_release`);
/// 4. the tracks that left an album are kept on record past the run
///    ([`keep_departures_of`], [`tidy_departures`]);
/// 5. files filed onto an album with an edition are placed on its tracks
///    by their own ids (`place_album_scanned`);
/// 6. missing tracks continue into the tracks that took their place
///    (`continue_albums`, `sweep_aliases`);
/// 7. missing tracks continue into a file moved to another folder that an
///    earlier scan read first (`moved_track_pair`, `continue_moved_chunk`);
/// 8. artist rows MusicBrainz proves to be one artist are merged, and a
///    row a retag emptied follows its credits where the rule allows
///    (`converge_ids`, `follow_waiting_rows`, `join_namesakes_of`);
/// 9. new files that took the place of a hands-off album's are left
///    alone (`settle_replacement`);
/// 10. the albums the run held back are offered (`offer_held_back_album`);
/// 11. the folders the mass-missing guard held back are recorded, and
///     those the run walked as expected are let go (`held_scopes`).
pub(super) const END_PASSES: [EndPass; 11] = [
    EndPass {
        name: EndPassName::JoinAcrossScans,
    },
    EndPass {
        name: EndPassName::CarryToFirstHalf,
    },
    EndPass {
        name: EndPassName::JoinReplaced,
    },
    EndPass {
        name: EndPassName::KeepDepartures,
    },
    EndPass {
        name: EndPassName::PlaceScanned,
    },
    EndPass {
        name: EndPassName::ContinueTracks,
    },
    EndPass {
        name: EndPassName::ContinueMoved,
    },
    EndPass {
        name: EndPassName::ConvergeArtists,
    },
    EndPass {
        name: EndPassName::HoldReplacements,
    },
    EndPass {
        name: EndPassName::OfferHeldBack,
    },
    EndPass {
        name: EndPassName::HeldScopes,
    },
];

/// Mark a run that just ended as owing every end pass. Written in the
/// same transaction as the run's terminal state.
pub(super) fn owe_end_passes(tx: &Connection, run_id: &str) -> rusqlite::Result<()> {
    tx.prepare_cached(crate::scan::sql::OWE_END_PASSES.text())?
        .execute(params![run_id, END_PASSES[0].name])?;
    Ok(())
}

/// One row [`MOVED_COLUMNS`] reads.
struct MovedRow {
    old: String,
    old_album: String,
    new: String,
    new_album: String,
}

/// Whether two lengths count as one recording's: within the tolerance,
/// or both unknown.
fn same_length(old: Option<f64>, new: Option<f64>) -> bool {
    match (old, new) {
        (Some(old), Some(new)) => (old - new).abs() < DURATION_TOLERANCE_SECONDS,
        (None, None) => true,
        _ => false,
    }
}

/// The pairs one statement over [`MOVED_MATCH`] answers for `id`, lengths
/// compared.
fn moved_rows(conn: &Connection, sql: &str, id: &str) -> rusqlite::Result<Vec<MovedRow>> {
    let mut rows = Vec::new();
    let mut stmt = conn.prepare_cached(sql)?;
    let mut found = stmt.query(params![id])?;
    while let Some(row) = found.next()? {
        let row = crate::scan::sql::MovedPair::read(row)?;
        if row.recording || same_length(row.old_seconds, row.new_seconds) {
            rows.push(MovedRow {
                old: row.old_id,
                old_album: row.old_album_id,
                new: row.new_id,
                new_album: row.new_album_id,
            });
        }
    }
    Ok(rows)
}

/// The gone track IDs of a run end's moved-track pass
/// ([`moved_track_pair`]): rows missing since the oldest run on record, not
/// an alias and not a file the publisher replaced, that the whole rule
/// pairs with exactly one moved file. Only matched IDs enter the write
/// list, so pure deletions produce no chunks. Reads only.
///
/// The rule, for a gone track O and the file it may have moved to N:
///
/// - N is the file [`find_moved_track`] would have continued O into had it
///   read N after O went ([`MOVED_MATCH`], lengths compared without a
///   recording id);
/// - N matches no other missing row (of any age, alias or not) and O no
///   other indexed row;
/// - nobody dismissed the pair of their albums;
/// - the run history shows a move, not two copies ([`judge`]); a pair
///   that waits is looked at again at the next run end.
pub(super) fn moved_track_candidates(conn: &Connection, now: f64) -> rusqlite::Result<Vec<String>> {
    let replaced = format!("{HIDDEN_PREFIX}replaced/");
    let olds: Vec<String> = conn
        .prepare_cached(crate::scan::sql::RECENTLY_MISSING_TRACKS.text())?
        .query_map(params![replaced], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut matched = Vec::new();
    for old in olds {
        if moved_track_match(conn, &old, now)?.is_some() {
            matched.push(old);
        }
    }
    Ok(matched)
}

/// Whether the rule in [`moved_track_candidates`] pairs gone track `old`
/// with the file it moved to. Reads only.
fn moved_track_match(conn: &Connection, old: &str, now: f64) -> rusqlite::Result<Option<Pair>> {
    let into = crate::scan::sql::MOVED_PAIRS_OF_GONE_TRACK.text();
    let from = crate::scan::sql::MOVED_PAIRS_OF_NEW_TRACK.text();
    let mut matched = moved_rows(conn, into, old)?;
    let (Some(pair), true) = (matched.pop(), matched.is_empty()) else {
        return Ok(None);
    };
    if moved_rows(conn, from, &pair.new)?.len() != 1 {
        return Ok(None);
    }
    let dismissed: bool = conn
        .prepare_cached(crate::scan::sql::RETAG_PAIR_IN_STATE.text())?
        .query_row(
            params![
                pair.old_album,
                pair.new_album,
                RetagPairState::Dismissed.as_str()
            ],
            |row| row.get(0),
        )?;
    if dismissed {
        return Ok(None);
    }
    let judged = Pair {
        old: pair.old,
        new: pair.new,
        old_album: pair.old_album,
        new_album: pair.new_album,
    };
    // A concurrent write may have aliased the row, restored its file or
    // excluded it since discovery: only a pair that still continues counts.
    if !crate::corrections::continuation::continues(conn, &judged.old, &judged.new)? {
        return Ok(None);
    }
    if !matches!(judge(conn, &judged, now)?, Verdict::Replaced) {
        return Ok(None);
    }
    Ok(Some(judged))
}

/// O's track credits become N's when [`moved_track_candidates`]'s rule
/// pairs them, recording each credit that moved as a retag does; answers
/// the pair. The rule is checked again on the write's own state, so a pair
/// that changed since discovery writes nothing. O continues into N in
/// [`continuation::continue_moved_chunk`]: what people made on it moves and
/// its id opens N. Track and album identity stay on O.
///
/// [`continuation::continue_moved_chunk`]: crate::corrections::continuation::continue_moved_chunk
pub(super) fn moved_track_pair(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    now: f64,
) -> rusqlite::Result<Option<(String, String)>> {
    let Some(judged) = moved_track_match(tx, old, now)? else {
        return Ok(None);
    };
    let before = credit_rows(tx, CreditSide::Track, &judged.old)?;
    let after = credit_rows(tx, CreditSide::Track, &judged.new)?;
    if before != after {
        tx.prepare_cached(crate::scan::sql::DROP_TRACK_CREDITS.text())?
            .execute(params![judged.old])?;
        tx.prepare_cached(crate::scan::sql::COPY_TRACK_CREDITS.text())?
            .execute(params![judged.old, judged.new])?;
        mark_stale(tx, &judged.old_album)?;
        record_moves(tx, CreditSide::Track, &judged.old, &before, &after, now)?;
    }
    Ok(Some((judged.old, judged.new)))
}

/// A track that left an album, by an earlier run (a departure on record)
/// or by this one, and sits on another album now.
struct Departed {
    track_id: String,
    /// The album it sits on.
    album_id: String,
    /// When the scan that saw it reach that album began, in milliseconds.
    arrived_ms: i64,
    /// It left the album in the run now ending.
    this_run: bool,
}

/// The tracks that left `album_id` and sit on another album now.
fn departed_from(
    tx: &Connection,
    run_id: &str,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<Vec<Departed>> {
    tx.prepare_cached(crate::scan::sql::DEPARTED_FROM.text())?
        .query_map(params![run_id, album_id, crate::clock::ms(now)], |row| {
            let row = crate::scan::sql::DepartedRow::read(row)?;
            Ok(Departed {
                track_id: row.id,
                album_id: row.local_album_id,
                arrived_ms: row.arrived_ms,
                this_run: row.this_run,
            })
        })?
        .collect()
}

/// The tracks that left `album_id` and sit on a piece of it, by the piece.
/// A row is a piece of the album when every other track row on it left
/// the album too, or is a file first indexed after the first of them
/// arrived there: the album split off, with files added since. A track
/// that went into an album with tracks of its own has changed albums and
/// says nothing about this one, so it is left out, for good. A track is
/// judged by when it reached the row it sits on, not by when it left the
/// album: one that moved on again does not make an older album look new.
fn pieces(
    tx: &Connection,
    run_id: &str,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<BTreeMap<String, Vec<Departed>>> {
    let mut by_album: BTreeMap<String, Vec<Departed>> = BTreeMap::new();
    for track in departed_from(tx, run_id, album_id, now)? {
        by_album
            .entry(track.album_id.clone())
            .or_default()
            .push(track);
    }
    let mut kept = BTreeMap::new();
    for (piece, tracks) in by_album {
        let first_ms = tracks.iter().map(|track| track.arrived_ms).min();
        let foreign: bool = tx
            .prepare_cached(crate::scan::sql::PIECES.text())?
            .query_row(params![run_id, album_id, piece, first_ms], |row| row.get(0))?;
        if !foreign {
            kept.insert(piece, tracks);
        }
    }
    Ok(kept)
}

/// Whether a track that left the album in an earlier run sits on a piece
/// of it ([`pieces`]). The follow within a run leaves such an album to the
/// end of the run: the album was split over two runs, or is being retagged
/// in two sittings.
fn has_counted_departure(
    tx: &Connection,
    run_id: &str,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    let earlier: bool = tx
        .prepare_cached(crate::scan::sql::HAS_COUNTED_DEPARTURE.text())?
        .query_row(params![album_id], |row| row.get(0))?;
    Ok(earlier
        && pieces(tx, run_id, album_id, now)?
            .values()
            .flatten()
            .any(|track| !track.this_run))
}

/// Whether a track row still holds the album in the run now ending.
fn held(tx: &Connection, run_id: &str, album_id: &str) -> rusqlite::Result<bool> {
    tx.prepare_cached(crate::scan::sql::ALBUM_HELD_IN_RUN.text())?
        .query_row(params![run_id, album_id], |row| row.get(0))
}

/// The rows locked to `album_id` that hold it in the run, when they were
/// all retagged with the album's other files: each one's own tags give
/// `target`'s key. A locked row never leaves its album, so it counts as
/// moved and the album follows. `None` while any other row holds the
/// album, or a locked one whose tags give another key (it was not
/// retagged, or not yet read in this run).
fn locked_rows_following(
    tx: &Connection,
    run_id: &str,
    album_id: &str,
    target: &str,
) -> rusqlite::Result<Option<Vec<String>>> {
    let unlocked: bool = tx
        .prepare_cached(crate::scan::sql::ALBUM_HELD_UNLOCKED_IN_RUN.text())?
        .query_row(params![run_id, album_id], |row| row.get(0))?;
    if unlocked {
        return Ok(None);
    }
    let locked: Vec<String> = tx
        .prepare_cached(crate::scan::sql::LOCKED_HOLDERS_IN_RUN.text())?
        .query_map(params![run_id, album_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for track_id in &locked {
        let Some(key) = stored_key(tx, track_id)? else {
            return Ok(None);
        };
        let follows: bool = tx
            .prepare_cached(crate::scan::sql::ALBUM_HAS_GROUPING_KEY.text())?
            .query_row(params![target, key], |row| row.get(0))?;
        if !follows {
            return Ok(None);
        }
    }
    Ok(Some(locked))
}

fn retired(tx: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    tx.prepare_cached(crate::scan::sql::RETIRED.text())?
        .query_row(params![album_id], |row| row.get(0))
}

/// Albums retagged across scans, decided once when a run ends: every album
/// a departure on record or a move of this run names, that is not retired
/// and that no track row holds (`holds!`) but rows locked to it, read in
/// one query. An album held by locked rows goes on only to a merge into
/// one piece whose key every locked row's own tags give
/// ([`locked_rows_following`]); the locked rows go with it.
///
/// - A pair already on record is left as it is, unless it is still open
///   and waiting to be tried again (a store error, live work, work on the
///   new row): a merge that succeeds removes it, a refusal gives it the
///   merge's reason.
/// - No track that left the album sits on a piece of it ([`pieces`]):
///   nothing.
/// - They all sit on one piece: the album is merged into it
///   ([`merge_retagged`]), files indexed there since coming along, and so
///   are the rows its tracks passed through on the way
///   ([`join_passed_through`]). When no more of them moved than stayed
///   behind, the merge waits until the rest are excluded or long gone
///   ([`waits_for_the_rest`]), and nothing is done or recorded until then.
///   A refusal is recorded and said once.
/// - They sit on more than one piece: when every track that left it in
///   this run sits on one of them, the album and that piece are recorded
///   as a pair (`tracks_elsewhere`); a set split in two over two scans, or
///   one track taken out and the rest renamed later. Otherwise nothing.
///
/// Returns how many albums the merges offered for identification.
/// The albums a run's end weighs for a retag join ([`join_across_scans_album`]):
/// every album a departure on record or a move of the run names, that is not
/// retired and that no track row holds (`holds!`) but rows locked to it.
pub(super) fn join_across_scans_albums(
    conn: &Connection,
    run_id: &str,
) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(crate::scan::sql::ALBUMS_NO_ROW_HOLDS.text())?
        .query_map(params![run_id], |row| row.get(0))?
        .collect()
}

/// Decide one album a run's end weighs for a retag join
/// ([`join_across_scans_albums`]), with the rule above. Returns how many
/// albums its merges offered for identification.
pub(super) fn join_across_scans_album(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<i64> {
    let mut offered = 0;
    if retired(tx, album_id)? {
        return Ok(0);
    }
    let pieces = pieces(tx, run_id, album_id, now)?;
    let (target, merge) = match pieces.len() {
        0 => return Ok(0),
        1 => {
            let Some((piece, tracks)) = pieces.iter().next() else {
                return Ok(0);
            };
            let Some(locked) = locked_rows_following(tx, run_id, album_id, piece)? else {
                return Ok(0);
            };
            let stayed: i64 = tx
                .prepare_cached(crate::scan::sql::JOIN_ACROSS_SCANS.text())?
                .query_row(params![album_id], |row| row.get(0))?;
            let following = locked.len() as i64;
            if waits_for_the_rest(
                tx,
                album_id,
                tracks.len() as i64 + following,
                stayed - following,
                &locked,
                now,
            )? {
                return Ok(0);
            }
            (piece.clone(), true)
        }
        // Rows locked to the album hold it unless it went whole to one piece.
        _ if held(tx, run_id, album_id)? => return Ok(0),
        _ => {
            let mut left_now = pieces
                .iter()
                .filter(|(_, tracks)| tracks.iter().any(|track| track.this_run))
                .map(|(piece, _)| piece);
            match (left_now.next(), left_now.next()) {
                (Some(piece), None) => (piece.clone(), false),
                _ => return Ok(0),
            }
        }
    };
    if !merge {
        if tried(tx, album_id, &target)? {
            RetagPair {
                old: album_id,
                new: &target,
                now,
            }
            .leave_apart(tx, RetagPairReason::TracksElsewhere, None)?;
        }
        return Ok(0);
    }
    if join_one(tx, album_id, &target, now, &mut offered)? {
        let tracks: Vec<&str> = pieces
            .values()
            .flatten()
            .map(|track| track.track_id.as_str())
            .collect();
        join_passed_through(tx, run_id, album_id, &target, &tracks, now, &mut offered)?;
    }
    Ok(offered)
}

/// Whether the pair may be decided: it is not on record, or it is still
/// open and waiting to be tried again.
pub(crate) fn tried(tx: &Connection, old: &str, new: &str) -> rusqlite::Result<bool> {
    Ok(match retag_pairs::recorded(tx, old, new)? {
        None => true,
        Some((reason, state)) => state == RetagPairState::Open && reason.tried_again(),
    })
}

/// Merge `old` into `new` unless the pair is settled already, recording a
/// refusal. An album a person said is not the same as another (a pair they
/// dismissed) is merged nowhere by itself: a later rename of the other
/// album must not get round their answer. Returns whether it merged.
fn join_one(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    new: &str,
    now: f64,
    offered: &mut i64,
) -> rusqlite::Result<bool> {
    let dismissed: bool = tx
        .prepare_cached(crate::scan::sql::JOIN_ONE.text())?
        .query_row(params![old, RetagPairState::Dismissed.as_str()], |row| {
            row.get(0)
        })?;
    if dismissed || !tried(tx, old, new)? {
        return Ok(false);
    }
    match merge_retagged(tx, old, new, None, now, JoinCause::AcrossScans)? {
        MergeOutcome::Merged { offered: queued } => {
            *offered += i64::from(queued);
            Ok(true)
        }
        MergeOutcome::Refused { reason, error } => {
            RetagPair { old, new, now }.leave_apart(tx, reason, error.as_ref())?;
            Ok(false)
        }
    }
}

/// After `album_id` was merged into `piece`: the rows its tracks passed
/// through on the way there (the half of a retag seen by an earlier scan,
/// which then went on with the rest to a third name) are merged into
/// `piece` too, when they hold no track row at all and every track that
/// left them is one of `tracks`, sits on `piece` and had left `album_id`
/// before it left them. Otherwise such a row would stay behind empty, with
/// what was set on it between the sittings. An album the tracks were on
/// before they joined `album_id` is another album, and stays as it is.
fn join_passed_through(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    album_id: &str,
    piece: &str,
    tracks: &[&str],
    now: f64,
    offered: &mut i64,
) -> rusqlite::Result<()> {
    let mut rows = std::collections::BTreeSet::new();
    for track in tracks {
        let passed: Vec<String> = tx
            .prepare_cached(crate::scan::sql::ALBUMS_TRACK_LEFT.text())?
            .query_map(params![run_id, track], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        rows.extend(passed);
    }
    for row in rows {
        if row == album_id || row == piece || retired(tx, &row)? {
            continue;
        }
        let empty: bool = tx
            .prepare_cached(crate::scan::sql::ALBUM_IS_EMPTY.text())?
            .query_row(params![row], |found| found.get(0))?;
        if !empty {
            continue;
        }
        let mut passed_through = true;
        for track in departed_from(tx, run_id, &row, now)? {
            let left_album = left_at(tx, run_id, &track.track_id, album_id, now)?;
            let left_row = left_at(tx, run_id, &track.track_id, &row, now)?;
            passed_through &= track.album_id == piece
                && tracks.contains(&track.track_id.as_str())
                && matches!((left_album, left_row), (Some(first), Some(then)) if first < then);
        }
        if passed_through {
            join_one(tx, &row, piece, now, offered)?;
        }
    }
    Ok(())
}

/// When the scan that saw the track leave `album_id` began, in
/// milliseconds: this run, or a departure on record.
fn left_at(
    tx: &Connection,
    run_id: &str,
    track_id: &str,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<Option<i64>> {
    tx.prepare_cached(crate::scan::sql::LEFT_AT.text())?
        .query_row(
            params![run_id, track_id, album_id, crate::clock::ms(now)],
            |row| row.get(0),
        )
}

/// An `(old_album_id, new_album_id)` pair waiting for [`carry_one`].
pub(super) type AlbumPair = (String, String);

/// The half of an album retagged in a first sitting, while the rest still
/// holds the old album, is left the way the old album is until the second
/// sitting joins the two: it takes the old album's taken-over mark, and,
/// unless a person chose a match for it, the old album's "leave unmanaged",
/// a person's decline ([`copy_decline_to_first_half`]) and the stamp when
/// the old album has an edition someone chose and the app has no record of
/// its files ([`stamp_if_retagged_by_hand`]).
/// Otherwise automatic management could identify and write half an album
/// while it is being retagged by hand. A match a person chose for the new
/// half is their word for those files.
///
/// Once per pair, read before this run's departures are kept: for an album
/// that took tracks from an old album in this run, holds no track that
/// left that album in an earlier run, and holds nothing else but files this
/// run first indexed on a row this run made ([`holds_only_its_retag`]).
/// Lifted or handed back there, it is not put back. One audit action on
/// the receiving album says what it took.
///
/// A store error is recorded as a pair (`store_error`) and said once; the
/// end of each later run tries the pair again while the old album is still
/// held, and removes the pair when it lands. Once the old album is no
/// longer held, the merge decides the stamp instead. [`carry_one`] does
/// one pair's work, so a pair already recorded is never applied twice.
///
/// [`carry_pairs`] lists the pairs still to settle: the store-error pairs
/// still waiting, then this run's moves. Pairs already recorded in
/// `library_catalog_actions` are left out, so a retry after a partial pass
/// settles only what is left.
pub(super) fn carry_pairs(
    conn: &Connection,
    run_id: &str,
) -> rusqlite::Result<(Vec<AlbumPair>, Vec<AlbumPair>)> {
    let recorded = |old: &str, new: &str| -> rusqlite::Result<bool> {
        Ok(conn
            .prepare_cached(crate::scan::sql::CARRY_ALREADY_RECORDED.text())?
            .query_row(params![old, new], |row| row.get::<_, i64>(0))
            .optional()?
            .is_some())
    };
    let mut failed = Vec::new();
    for row in conn
        .prepare_cached(crate::scan::sql::CHAINED_RETAG_PAIRS.text())?
        .query_map(
            params![
                RetagPairState::Open.as_str(),
                RetagPairReason::StoreError.as_str()
            ],
            |row| {
                let row = crate::scan::sql::RetagAlbums::read(row)?;
                Ok((row.old_album_id, row.new_album_id))
            },
        )?
    {
        let (old, new) = row?;
        if !recorded(&old, &new)? {
            failed.push((old, new));
        }
    }
    let mut pairs = Vec::new();
    for row in conn
        .prepare_cached(crate::scan::sql::RUN_ALBUM_MOVES.text())?
        .query_map(params![run_id], |row| {
            let row = crate::scan::sql::AlbumMove::read(row)?;
            Ok((row.previous_album_id, row.local_album_id))
        })?
    {
        let (old, new) = row?;
        if !recorded(&old, &new)? {
            pairs.push((old, new));
        }
    }
    Ok((failed, pairs))
}

/// Retry one failed first half ([`carry_pairs`]): while the old album is
/// still held, give the new one what the old one had, and drop the pair
/// once it lands.
pub(super) fn carry_failed_pair(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    old: &str,
    new: &str,
    now: f64,
) -> rusqlite::Result<()> {
    if held(tx, run_id, old)? && carry_in_savepoint(tx, old, new, now)?.is_none() {
        tx.execute(crate::scan::sql::DROP_RETAG_PAIR.text(), params![old, new])?;
    }
    Ok(())
}

/// Settle one of this run's moves ([`carry_pairs`]): the receiving half
/// takes what the old album had, and a store error is recorded to try again
/// at the end of a later run.
pub(super) fn carry_run_pair(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    old: &str,
    new: &str,
    now: f64,
) -> rusqlite::Result<()> {
    if !holds_only_its_retag(tx, run_id, new, old)? {
        return Ok(());
    }
    if let Some(error) = carry_in_savepoint(tx, old, new, now)?
        && retag_pairs::record(
            tx,
            old,
            new,
            RetagPairReason::StoreError,
            (now * 1000.0) as i64,
        )?
    {
        tracing::warn!(
            album_id = old,
            target = new,
            %error,
            "first half of a retagged album not yet left as the old album was; \
             tried again when a scan ends"
        );
    }
    Ok(())
}

/// [`carry_one`] in a savepoint: the store's error, with nothing written,
/// or `None` when it landed. A run stopped by its progress handler is
/// answered as an error, since the lane has aborted the transaction and
/// the pass must stop.
fn carry_in_savepoint(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    new: &str,
    now: f64,
) -> rusqlite::Result<Option<rusqlite::Error>> {
    Ok(
        match savepoint(tx, "first_half", || carry_one(tx, old, new, now))? {
            Ok(()) => None,
            Err(error) if super::is_interrupted(&error) => return Err(error),
            Err(error) => Some(error),
        },
    )
}

/// Give `new` what [`carry_pairs`] says, with one audit action for what it
/// took. A pair already recorded there is left as it is, so a retry after
/// a partial pass neither repeats the audit row nor puts back an exclusion
/// a person lifted since.
fn carry_one(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    new: &str,
    now: f64,
) -> rusqlite::Result<()> {
    let recorded: bool = tx
        .prepare_cached(crate::scan::sql::CARRY_ALREADY_RECORDED.text())?
        .query_row(params![old, new], |row| row.get::<_, i64>(0))
        .optional()?
        .is_some();
    if recorded {
        return Ok(());
    }
    let chosen_there = match_chosen(tx, new)?;
    let excluded =
        !chosen_there && tx.execute(crate::scan::sql::CARRY_ONE.text(), params![old, new])? > 0;
    let unmarked = !takeover::is_marked(tx, new)?;
    takeover::copy_mark(tx, old, new)?;
    let marked = unmarked && takeover::is_marked(tx, new)?;
    let stamped = !chosen_there && stamp_if_retagged_by_hand(tx, old, new, now)?;
    let declined = !chosen_there && copy_decline_to_first_half(tx, old, new, now)?;
    if excluded || marked || stamped || declined {
        record_action(
            tx,
            CatalogAction {
                actor: "system",
                kind: ActionKind::RetagFirstHalf,
                album_id: new,
                job_id: None,
                before: serde_json::json!({ "from_album_id": old }),
                after: serde_json::json!({
                    "excluded": excluded,
                    "taken_over": marked,
                    "stamped_unmanaged": stamped,
                    "decline_copied": declined,
                }),
                reason: "RETAG_FIRST_HALF_LEFT_AS_IT_WAS",
            },
            now,
        )?;
        bump_catalog(tx)?;
    }
    Ok(())
}

/// Keep on record, past the run, each track this run moved off
/// `album_id` (an album still there, [`albums_left`]), when it sits on a
/// piece of that album ([`pieces`]); a row already on record keeps the
/// time it left. Whether the row a track arrived on is a piece can only be
/// told now: a track that went into an album with tracks of its own has
/// changed albums and never counts for the album it left again, and once
/// it moves on, the next scan can no longer see that it did.
pub(super) fn keep_departures_of(
    tx: &Connection,
    run_id: &str,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<()> {
    for track in pieces(tx, run_id, album_id, now)?.values().flatten() {
        if track.this_run {
            tx.prepare_cached(crate::scan::sql::KEEP_DEPARTURES_OF.text())?
                .execute(params![
                    run_id,
                    track.track_id,
                    album_id,
                    crate::clock::ms(now)
                ])?;
        }
    }
    Ok(())
}

/// After [`keep_departures_of`] for every album: every row of a track this
/// run moved takes this run as the time it arrived where it is. Then, in
/// one statement, drop the rows whose track is back on the album it left,
/// and those of an album merged into another.
pub(super) fn tidy_departures(tx: &Connection, run_id: &str, now: f64) -> rusqlite::Result<()> {
    tx.prepare_cached(crate::scan::sql::STAMP_DEPARTURE_ARRIVALS.text())?
        .execute(params![run_id, crate::clock::ms(now)])?;
    tx.prepare_cached(crate::scan::sql::DROP_RETURNED_DEPARTURES.text())?
        .execute([])?;
    Ok(())
}

/// The albums a run was still holding back when it ended, however it
/// ended: the retag was partial, the run stopped half way through it, or a
/// person emptied the old album by hand in between. Every album that took
/// a track from another in this run is listed; [`offer_held_back_album`]
/// offers each.
pub(super) fn offer_held_back_albums(
    conn: &Connection,
    run_id: &str,
) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(crate::scan::sql::OFFER_HELD_BACK.text())?
        .query_map(params![run_id], |row| row.get(0))?
        .collect()
}

/// Offer one album [`offer_held_back_albums`] names; an album offered
/// already is not queued twice. Answers whether it was queued.
pub(super) fn offer_held_back_album(
    tx: &rusqlite::Transaction<'_>,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    offer_album(tx, album_id, (now * 1000.0) as i64)
}

/// Inventory and counter part of a window: specific marks for the rows
/// the window wrote or failed, then every other pending row in the
/// window's key range marks skipped. Counter deltas land with the marks.
fn mark_window(
    tx: &Connection,
    window: &IndexWindow,
    indexed: &[(String, String, String)],
    failed: &[(String, String, InventoryState)],
    extra_counters: &[(Counter, i64)],
) -> rusqlite::Result<()> {
    let mut mark_indexed = tx.prepare_cached(crate::scan::sql::MARK_INVENTORY_INDEXED.text())?;
    for (root, path, track_id) in indexed {
        mark_indexed.execute(params![window.run_id, root, path, track_id])?;
    }
    let mut mark_failed = tx.prepare_cached(crate::scan::sql::MARK_INVENTORY_STATE.text())?;
    for (root, path, state) in failed {
        mark_failed.execute(params![window.run_id, root, path, state])?;
    }
    let (after_root, after_path) = window
        .after
        .as_ref()
        .map(|(root, path)| (root.as_str(), path.as_str()))
        .unwrap_or(("", ""));
    tx.prepare_cached(crate::scan::sql::SKIP_PENDING_INVENTORY.text())?
        .execute(params![
            window.run_id,
            after_root,
            after_path,
            window.through.0,
            window.through.1
        ])?;
    let mut summed: HashMap<Counter, i64> = HashMap::new();
    let window_counters = window
        .counters
        .iter()
        .map(|(_, counter, delta)| (counter, delta));
    for (counter, delta) in window_counters.chain(
        extra_counters
            .iter()
            .map(|(counter, delta)| (counter, delta)),
    ) {
        *summed.entry(*counter).or_insert(0) += delta;
    }
    for (counter, delta) in summed {
        if delta != 0 {
            tx.execute(
                &crate::scan::sql::add_to_counter(counter),
                params![delta, window.run_id],
            )?;
        }
    }
    Ok(())
}

/// Record the tracks of one album whose paths now hold other music: one
/// audit action naming each old track and the new track at its path, and
/// one log line.
fn record_other_music(
    tx: &rusqlite::Transaction<'_>,
    album_id: &str,
    pairs: &[OtherMusic],
    now: f64,
) -> rusqlite::Result<()> {
    let listed: Vec<serde_json::Value> = pairs
        .iter()
        .map(|pair| {
            serde_json::json!({
                "old_track_id": pair.old_track_id,
                "new_track_id": pair.new_track_id,
                "old_seconds": pair.old_seconds,
                "new_seconds": pair.new_seconds,
            })
        })
        .collect();
    record_action(
        tx,
        CatalogAction {
            actor: "system",
            kind: ActionKind::OtherMusicAtPath,
            album_id,
            job_id: None,
            before: serde_json::json!({}),
            after: serde_json::json!({ "pairs": listed }),
            reason: "OTHER_MUSIC_AT_PATH",
        },
        now,
    )?;
    tracing::info!(
        album_id,
        tracks = pairs.len(),
        "other music took the paths of an album's tracks; they stay on it as missing"
    );
    Ok(())
}

/// Record the tracks of one album whose files were replaced by new copies
/// of the same recordings: one audit action naming each track with its
/// length and stream before and after, and one log line.
fn record_new_copies(
    tx: &rusqlite::Transaction<'_>,
    album_id: &str,
    copies: &[NewCopy],
    now: f64,
) -> rusqlite::Result<()> {
    let listed: Vec<serde_json::Value> = copies
        .iter()
        .map(|copy| {
            serde_json::json!({
                "track_id": copy.track_id,
                "before": copy.before.json(),
                "after": copy.after.json(),
            })
        })
        .collect();
    record_action(
        tx,
        CatalogAction {
            actor: "system",
            kind: ActionKind::NewCopyAtPath,
            album_id,
            job_id: None,
            before: serde_json::json!({}),
            after: serde_json::json!({ "tracks": listed }),
            reason: "NEW_COPY_AT_PATH",
        },
        now,
    )?;
    tracing::info!(
        album_id,
        tracks = copies.len(),
        "new copies of the same recordings replaced files the app wrote; it forgot its record of them"
    );
    Ok(())
}

/// Whether a changed file the window read is exactly as a profile run last
/// placed it from the album's match, with the app's record still those
/// bytes. Its tags are what the app wrote from the match over the file as
/// it was, so its album is not offered to identification for it.
fn as_the_app_placed_it(
    tx: &Connection,
    track_id: &str,
    item: &CommitIndexedItem,
) -> rusqlite::Result<bool> {
    tx.prepare_cached(crate::scan::sql::AS_THE_APP_PLACED_IT.text())?
        .query_row(
            params![
                track_id,
                exact_stat_revision(item.size_bytes, item.mtime_ns)
            ],
            |row| row.get(0),
        )
}

fn fenced_paths(tx: &Connection, run_id: &str) -> rusqlite::Result<HashSet<(String, String)>> {
    let mut statement = tx.prepare_cached(crate::scan::sql::FENCED_PATHS.text())?;
    let rows = statement.query_map(params![run_id], |row| {
        let row = crate::scan::sql::FencedPath::read(row)?;
        Ok((row.root_id, row.relative_path))
    })?;
    rows.collect()
}

/// Write items, offer albums, and mark the window. With `isolate`, each
/// item runs in its own savepoint and a failing one is reported instead of
/// failing the window.
///
/// A file at a fenced path (`fenced_paths`) is left as it is: no row is
/// written for it, its inventory row ends `skipped`, and it counts as
/// inspected only, neither indexed nor errored. The next scan reads it
/// again.
#[derive(Clone)]
struct DirectoryCompTrack {
    album_folded: String,
    has_album_artist: bool,
    artist_key: String,
    release_mbid: Option<String>,
    release_group_mbid: Option<String>,
}

fn is_sentinel_album(folded: &str) -> bool {
    folded.is_empty() || matches!(folded, "unknown album" | "unknown")
}

/// DB-aware compilation pre-pass over the directories touched by `items`.
///
/// Combines already-indexed unlocked tracks in each `(root_id, grouping_directory)`
/// (skipping tracks with `membership_locked = 1` or on a `grouping_locked = 1`
/// album) with the incoming non-fenced items in the window.
fn infer_compilation_directories(
    tx: &Connection,
    items: &[CommitIndexedItem],
    fenced: &HashSet<(String, String)>,
) -> rusqlite::Result<HashSet<(String, String)>> {
    let mut by_dir: BTreeMap<(String, String), Vec<&CommitIndexedItem>> = BTreeMap::new();
    for item in items {
        if fenced.contains(&(item.root_id.clone(), item.relative_path.clone())) {
            continue;
        }
        let dir = grouping_directory(&item.relative_path);
        by_dir
            .entry((item.root_id.clone(), dir))
            .or_default()
            .push(item);
    }
    let mut inferred = HashSet::new();
    let unknown_key = artist_name_key(UNKNOWN_ARTIST);
    for ((root_id, dir), incoming) in by_dir {
        let mut locked_paths: HashSet<String> = HashSet::new();
        let mut entries: BTreeMap<String, DirectoryCompTrack> = BTreeMap::new();
        let mut handle_db_row = |row: crate::scan::sql::DirectoryTrackRow| {
            if grouping_directory(&row.relative_path) != dir {
                return;
            }
            if row.locked || row.album_grouping_locked {
                locked_paths.insert(row.relative_path);
                return;
            }
            let album = row.tag_album_title.as_deref().unwrap_or("").trim();
            let has_album_artist = row
                .tag_album_artist_name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty());
            let base = strip_featuring_boundary(&row.artist_name);
            let artist_key = artist_name_key(base);
            let release_mbid = row
                .embedded_release_mbid
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase);
            let release_group_mbid = row
                .embedded_release_group_mbid
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase);
            entries.insert(
                row.relative_path,
                DirectoryCompTrack {
                    album_folded: fold_text(album),
                    has_album_artist,
                    artist_key,
                    release_mbid,
                    release_group_mbid,
                },
            );
        };
        if dir == "." {
            let mut stmt = tx.prepare_cached(crate::scan::sql::DIRECTORY_TRACKS_ROOT.text())?;
            let mut rows = stmt.query(params![root_id])?;
            while let Some(row) = rows.next()? {
                handle_db_row(crate::scan::sql::DirectoryTrackRow::read(row)?);
            }
        } else {
            let start = format!("{dir}/");
            let end = format!("{dir}0");
            let mut stmt = tx.prepare_cached(crate::scan::sql::DIRECTORY_TRACKS_BELOW.text())?;
            let mut rows = stmt.query(params![root_id, start, end])?;
            while let Some(row) = rows.next()? {
                handle_db_row(crate::scan::sql::DirectoryTrackRow::read(row)?);
            }
        }
        for item in incoming {
            if locked_paths.contains(&item.relative_path) {
                continue;
            }
            let tag = &item.tags.tag;
            let album = tag.album.trim();
            let has_album_artist = tag
                .album_artist
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty());
            let base = strip_featuring_boundary(&tag.artist);
            let artist_key = artist_name_key(base);
            let release_mbid = tag
                .musicbrainz_release_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase);
            let release_group_mbid = tag
                .musicbrainz_release_group_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase);
            entries.insert(
                item.relative_path.clone(),
                DirectoryCompTrack {
                    album_folded: fold_text(album),
                    has_album_artist,
                    artist_key,
                    release_mbid,
                    release_group_mbid,
                },
            );
        }
        if directory_is_compilation(&entries, &unknown_key) {
            inferred.insert((root_id, dir));
        }
    }
    Ok(inferred)
}

fn directory_is_compilation(
    entries: &BTreeMap<String, DirectoryCompTrack>,
    unknown_key: &str,
) -> bool {
    let total = entries.len();
    if total < 3 {
        return false;
    }
    let mut shared_album: Option<&str> = None;
    let mut release_mbid: Option<&str> = None;
    let mut release_group_mbid: Option<&str> = None;
    let mut artist_counts: HashMap<&str, usize> = HashMap::new();
    for entry in entries.values() {
        if entry.has_album_artist || is_sentinel_album(&entry.album_folded) {
            return false;
        }
        match shared_album {
            Some(album) if album != entry.album_folded => return false,
            None => shared_album = Some(&entry.album_folded),
            _ => {}
        }
        if let Some(mbid) = entry.release_mbid.as_deref() {
            match release_mbid {
                Some(seen) if seen != mbid => return false,
                None => release_mbid = Some(mbid),
                _ => {}
            }
        }
        if let Some(rg) = entry.release_group_mbid.as_deref() {
            match release_group_mbid {
                Some(seen) if seen != rg => return false,
                None => release_group_mbid = Some(rg),
                _ => {}
            }
        }
        if !entry.artist_key.is_empty() && entry.artist_key != unknown_key {
            *artist_counts.entry(entry.artist_key.as_str()).or_insert(0) += 1;
        }
    }
    if artist_counts.len() < 3 {
        return false;
    }
    let max_count = artist_counts.values().copied().max().unwrap_or(0);
    max_count * 5 <= total * 3
}

fn write_window(
    tx: &rusqlite::Transaction<'_>,
    window: &IndexWindow,
    isolate: bool,
) -> rusqlite::Result<WindowOutcome> {
    let fenced = if window.items.is_empty()
        && window.edition_fills.is_empty()
        && window.length_fills.is_empty()
    {
        HashSet::new()
    } else {
        fenced_paths(tx, &window.run_id)?
    };
    let is_fenced = |root: &str, path: &str| fenced.contains(&(root.to_owned(), path.to_owned()));
    let inferred_compilations = if window.items.is_empty() {
        HashSet::new()
    } else {
        infer_compilation_directories(tx, &window.items, &fenced)?
    };
    let mut outcome = WindowOutcome::default();
    let mut indexed: Vec<(String, String, String)> = Vec::new();
    let mut failed: Vec<(String, String, InventoryState)> = window
        .failed
        .iter()
        .map(|(root, path, state)| (root.clone(), path.clone(), *state))
        .collect();
    let mut adjust: Vec<(Counter, i64)> = Vec::new();
    let mut offered: Vec<String> = Vec::new();
    let mut relooked: Vec<String> = Vec::new();
    let mut stuck_read: Vec<String> = Vec::new();
    // Albums with a changed file the app has a record of: automatic
    // management looks at them soon, to see who changed it.
    let mut changed: Vec<String> = Vec::new();
    let mut emptied: Vec<String> = Vec::new();
    // Albums a retag renamed without moving a file.
    let mut renamed: Vec<String> = Vec::new();
    let mut other_music: BTreeMap<String, Vec<OtherMusic>> = BTreeMap::new();
    let mut new_copies: BTreeMap<String, Vec<NewCopy>> = BTreeMap::new();
    for item in &window.items {
        if is_fenced(&item.root_id, &item.relative_path) {
            // The coordinator counted this file as indexed; it was not.
            adjust.push((Counter::Indexed, -1));
            adjust.extend(Counter::parse(item.verdict_counter).map(|verdict| (verdict, -1)));
            continue;
        }
        let inferred_compilation = inferred_compilations.contains(&(
            item.root_id.clone(),
            grouping_directory(&item.relative_path),
        ));
        let written = if isolate {
            savepoint(tx, "item", || {
                write_item(tx, Some(&window.run_id), item, None, inferred_compilation)
            })?
        } else {
            write_item(tx, Some(&window.run_id), item, None, inferred_compilation)
        };
        match written {
            Ok(Written {
                track_id,
                album_id,
                moved_from,
                other_music: replaced,
                new_copy,
                locked_off_key,
                renamed: renamed_by_retag,
                reread_changed,
                relook: first_hints,
                stuck: first_isrcs,
            }) => {
                let changed_on_record = item.verdict_counter == Counter::Changed.column()
                    && takeover::has_record(tx, &track_id)?;
                // Other music on the album of a track the app wrote: the
                // album's files changed, as when the file itself changed.
                let replaced_on_record = match &replaced {
                    Some(old) => {
                        old.old_album_id == album_id && takeover::has_record(tx, &old.old_track_id)?
                    }
                    None => false,
                };
                if changed_on_record || replaced_on_record {
                    changed.push(album_id.clone());
                }
                if let Some(old) = replaced {
                    other_music
                        .entry(old.old_album_id.clone())
                        .or_default()
                        .push(old);
                }
                if let Some(copy) = new_copy {
                    new_copies
                        .entry(copy.album_id.clone())
                        .or_default()
                        .push(copy);
                }
                // A file as the app placed it is not offered, even when its
                // new tags moved it to another album: an album that took it
                // is offered at the run's end, unless the album it left
                // follows it back. A file read again unchanged on disk (a
                // rescan) is offered only when what its tags say changed.
                let offer = item.effective_policy == EffectivePolicy::Automatic
                    && (item.verdict_counter != Counter::Unchanged.column()
                        || reread_changed
                        || moved_from.is_some())
                    && !(item.verdict_counter == Counter::Changed.column()
                        && as_the_app_placed_it(tx, &track_id, item)?);
                indexed.push((item.root_id.clone(), item.relative_path.clone(), track_id));
                if locked_off_key {
                    emptied.push(album_id.clone());
                }
                if renamed_by_retag {
                    renamed.push(album_id.clone());
                }
                if offer {
                    offered.push(album_id);
                }
                relooked.extend(first_hints);
                stuck_read.extend(first_isrcs);
                emptied.extend(moved_from);
                outcome.committed += 1;
            }
            Err(error) if isolate => {
                // The coordinator counted this file as indexed; it was not.
                adjust.push((Counter::Indexed, -1));
                adjust.extend(Counter::parse(item.verdict_counter).map(|verdict| (verdict, -1)));
                adjust.push((Counter::Errored, 1));
                failed.push((
                    item.root_id.clone(),
                    item.relative_path.clone(),
                    InventoryState::Failed,
                ));
                outcome.failed.push((
                    item.root_id.clone(),
                    item.relative_path.clone(),
                    error.to_string(),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    // Written before the follow below, so it and the join at the run end
    // read the same marker (`waits_for_the_rest`).
    for (album_id, pairs) in &other_music {
        record_other_music(tx, album_id, pairs, window.now)?;
    }
    // The record that would have queued these albums is gone.
    for (album_id, copies) in new_copies {
        record_new_copies(tx, &album_id, &copies, window.now)?;
        changed.push(album_id);
    }
    emptied.sort();
    emptied.dedup();
    for album_id in emptied {
        for (old, new) in retag_pairs::end_dismissed_returned(tx, &window.run_id, &album_id)? {
            record_action(
                tx,
                CatalogAction {
                    actor: "system",
                    kind: ActionKind::RetagDismissalEnded,
                    album_id: &old,
                    job_id: None,
                    before: serde_json::json!({ "from_album_id": new }),
                    after: serde_json::json!({}),
                    reason: "RETAG_DISMISSAL_ENDED",
                },
                window.now,
            )?;
        }
        match follow_regrouped(tx, &window.run_id, &album_id, window.now)? {
            Some(gone) => {
                for offer in offered
                    .iter_mut()
                    .chain(changed.iter_mut())
                    .chain(renamed.iter_mut())
                    .filter(|offer| **offer == gone)
                {
                    offer.clone_from(&album_id);
                }
            }
            None => {
                drop_if_empty(tx, &album_id)?;
                offered.extend(released_by(tx, &window.run_id, &album_id)?);
            }
        }
    }
    // Stamped on the first file renamed, as the first half of a retag
    // that moved files is.
    renamed.sort();
    renamed.dedup();
    for album_id in &renamed {
        stamp_if_retagged_by_hand(tx, album_id, album_id, window.now)?;
    }
    offered.sort();
    offered.dedup();
    let now_ms = (window.now * 1000.0) as i64;
    for album_id in &offered {
        if !held_back(tx, &window.run_id, album_id)? && offer_album(tx, album_id, now_ms)? {
            outcome.enqueued += 1;
        }
    }
    let edition_fills: Vec<EditionFill> = window
        .edition_fills
        .iter()
        .filter(|fill| !is_fenced(&fill.root_id, &fill.relative_path))
        .cloned()
        .collect();
    let length_fills: Vec<LengthFill> = window
        .length_fills
        .iter()
        .filter(|fill| !is_fenced(&fill.root_id, &fill.relative_path))
        .cloned()
        .collect();
    let EditionFilled {
        filled,
        mut relook,
        mut stuck,
    } = fill_edition_tags(tx, &edition_fills)?;
    stuck.append(&mut stuck_read);
    stuck.sort();
    stuck.dedup();
    relook.append(&mut relooked);
    relook.sort();
    relook.dedup();
    let measured = fill_length_measured(tx, &length_fills)?;
    for album_id in &relook {
        if !held_back(tx, &window.run_id, album_id)? && offer_again(tx, album_id, now_ms)? {
            outcome.enqueued += 1;
        }
    }
    // A stuck album whose files' ISRCs were just read takes one of the
    // day's backlog looks; past the day's limit the look-again sweep
    // reaches it.
    let mut room = backlog_room(tx, now_ms)?;
    for album_id in stuck.iter().filter(|album_id| !relook.contains(album_id)) {
        if room <= 0 {
            break;
        }
        if !held_back(tx, &window.run_id, album_id)? && offer_again(tx, album_id, now_ms)? {
            room -= 1;
            outcome.enqueued += 1;
        }
    }
    adjust.push((Counter::IdentificationEnqueued, outcome.enqueued as i64));
    // Every file the catalog did not take is on the run's failure list
    // with the window that gave it up, so a stop cannot lose the row.
    outcome.failed.extend(window.refused.iter().cloned());
    let mut record = tx.prepare_cached(crate::scan::sql::RECORD_FAILURE.text())?;
    for (root, path, error) in &outcome.failed {
        record.execute(params![
            window.run_id,
            root,
            path,
            FailureCode::CatalogCommitFailed,
            format!("The catalog could not store this file: {error}"),
            Phase::Indexing,
            crate::clock::ms(window.now),
            None::<i64>,
            None::<i64>,
        ])?;
    }
    changed.sort();
    changed.dedup();
    for album_id in &changed {
        automatic::queue(tx, album_id, window.now)?;
    }
    // New music shows as the scan goes: a window that wrote a catalog row
    // moves the revision with it.
    if outcome.committed > 0 || filled > 0 || measured > 0 {
        bump_catalog(tx)?;
    }
    mark_window(tx, window, &indexed, &failed, &adjust)?;
    Ok(outcome)
}

/// Commit one window: all rows in one bulk turn, or, when that fails on
/// a row, row by row so one bad file costs that file only. A turn the
/// database was too busy for is tried again until the run is asked to
/// stop.
pub(super) fn commit_window(
    db: &Db,
    stop: &RunStop,
    window: &IndexWindow,
) -> Result<WindowOutcome, ScanStoreError> {
    let write = |isolate: bool, name: &'static str| {
        retry_busy(stop, name, || {
            db.write_blocking(Lane::Bulk, name, |tx| {
                Ok::<_, ScanStoreError>(write_window(tx, window, isolate)?)
            })
        })
    };
    match write(false, "scan_index_window") {
        Err(ScanStoreError::Internal { message }) => {
            tracing::warn!(
                error = message,
                "index window failed whole; committing row by row"
            );
            write(true, "scan_index_window_rows")
        }
        other => other,
    }
}

/// The track total an edition row stores: the file's, or 0 for a file read
/// that names none, so a row from before totals were kept (NULL) is told
/// apart and filled once.
fn track_total(edition: &crate::tags::read::EditionTags) -> u32 {
    edition.total_tracks.unwrap_or(0)
}

/// What [`fill_edition_tags`] stored.
struct EditionFilled {
    /// How many writes stored something.
    filled: usize,
    /// Albums without a settled match that gained a hint, which
    /// identification looks at again.
    relook: Vec<String>,
    /// Albums whose files' ids ruled every candidate out that gained a
    /// file's ISRCs, which identification looks at again within the day's
    /// backlog looks.
    stuck: Vec<String>,
}

/// Store the edition hints read from unchanged files whose rows held none,
/// or held no track total or no ISRCs.
/// Only those rows are written: the rest of a carried row stays as it is.
fn fill_edition_tags(tx: &Connection, fills: &[EditionFill]) -> rusqlite::Result<EditionFilled> {
    let blank = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let mut filled = 0;
    let mut relook: Vec<String> = Vec::new();
    let mut stuck: Vec<String> = Vec::new();
    for fill in fills {
        let edition = &fill.edition;
        let isrcs = edition.isrcs.join(",");
        let (media, barcode, catalog_number, release_country) = (
            blank(&edition.media),
            blank(&edition.barcode),
            blank(&edition.catalog_number),
            blank(&edition.release_country),
        );
        let stored = tx
            .prepare_cached(crate::scan::sql::FILL_EDITION_TAGS.text())?
            .execute(params![
                fill.track_id,
                fill.stat_revision,
                media,
                barcode,
                catalog_number,
                release_country,
                edition.total_discs,
                edition.release_date,
                track_total(edition),
                isrcs,
            ])?;
        filled += stored;
        let mut isrcs_stored = stored;
        if stored == 0 {
            filled += tx
                .prepare_cached(crate::scan::sql::FILL_TRACK_TOTAL.text())?
                .execute(params![
                    fill.track_id,
                    fill.stat_revision,
                    track_total(edition)
                ])?;
            isrcs_stored = tx
                .prepare_cached(crate::scan::sql::FILL_ISRCS.text())?
                .execute(params![fill.track_id, fill.stat_revision, isrcs])?;
            filled += isrcs_stored;
        }
        if isrcs_stored > 0
            && !edition.isrcs.is_empty()
            && fill.effective_policy == EffectivePolicy::Automatic
            && let Some(album_id) = tx
                .prepare_cached(crate::scan::sql::STUCK_ALBUM_OF_TRACK.text())?
                .query_row(params![fill.track_id], |row| row.get::<_, String>(0))
                .optional()?
        {
            stuck.push(album_id);
        }
        // Only what edition matching reads counts: it takes no release
        // date, and a disc total only when there is more than one disc.
        let hinted = !EditionHints::of_file(
            media.as_deref(),
            barcode.as_deref(),
            catalog_number.as_deref(),
            release_country.as_deref(),
            edition.total_discs.filter(|total| *total >= 2),
            fill.disc_number,
        )
        .is_empty();
        if stored == 0 || !hinted || fill.effective_policy != EffectivePolicy::Automatic {
            continue;
        }
        if let Some(album_id) = tx
            .prepare_cached(crate::scan::sql::UNSETTLED_ALBUM_OF_TRACK.text())?
            .query_row(params![fill.track_id], |row| row.get::<_, String>(0))
            .optional()?
        {
            relook.push(album_id);
        }
    }
    relook.sort();
    relook.dedup();
    stuck.sort();
    stuck.dedup();
    Ok(EditionFilled {
        filled,
        relook,
        stuck,
    })
}

/// Record whether each unchanged file's length was measured, on rows
/// that did not say. Nothing is offered to identification for it: the
/// flag only takes an estimated length out of the rules that settle on a
/// length alone. Returns how many rows were written.
fn fill_length_measured(tx: &Connection, fills: &[LengthFill]) -> rusqlite::Result<usize> {
    let mut fill_row = tx.prepare_cached(crate::scan::sql::FILL_LENGTH_MEASURED.text())?;
    let mut filled = 0;
    for fill in fills {
        filled += fill_row.execute(params![fill.track_id, fill.stat_revision, fill.measured])?;
    }
    Ok(filled)
}

/// The two halves of a window, split by path: each carries only its own
/// rows, their items, failed marks and counters, and its own range. `None`
/// for a window of one row.
pub(super) fn split_window(window: &IndexWindow) -> Option<(IndexWindow, IndexWindow)> {
    let mut rows: Vec<&(String, String)> = window.counters.iter().map(|(row, _, _)| row).collect();
    rows.sort_unstable();
    rows.dedup();
    if rows.len() < 2 {
        return None;
    }
    let mid = rows.len() / 2;
    let split_index = (1..rows.len())
        .filter(|&i| {
            rows[i - 1].0 != rows[i].0
                || grouping_directory(&rows[i - 1].1) != grouping_directory(&rows[i].1)
        })
        .min_by_key(|&i| i.abs_diff(mid))
        .unwrap_or(mid);
    let middle = rows[split_index - 1].clone();
    let first_half = |root: &String, path: &String| (root, path) <= (&middle.0, &middle.1);
    let half = |first: bool| IndexWindow {
        run_id: window.run_id.clone(),
        after: if first {
            window.after.clone()
        } else {
            Some(middle.clone())
        },
        through: if first {
            middle.clone()
        } else {
            window.through.clone()
        },
        items: window
            .items
            .iter()
            .filter(|item| first_half(&item.root_id, &item.relative_path) == first)
            .cloned()
            .collect(),
        failed: window
            .failed
            .iter()
            .filter(|(root, path, _)| first_half(root, path) == first)
            .cloned()
            .collect(),
        refused: window
            .refused
            .iter()
            .filter(|(root, path, _)| first_half(root, path) == first)
            .cloned()
            .collect(),
        counters: window
            .counters
            .iter()
            .filter(|((root, path), _, _)| first_half(root, path) == first)
            .cloned()
            .collect(),
        edition_fills: window
            .edition_fills
            .iter()
            .filter(|fill| first_half(&fill.root_id, &fill.relative_path) == first)
            .cloned()
            .collect(),
        length_fills: window
            .length_fills
            .iter()
            .filter(|fill| first_half(&fill.root_id, &fill.relative_path) == first)
            .cloned()
            .collect(),
        now: window.now,
    };
    Some((half(true), half(false)))
}

/// A window of one file whose catalog write ran out of time, given up:
/// it writes no catalog row, marks the file's inventory row failed and
/// moves its counts from indexed to errored, as a refused row does.
/// `None` when the window holds no file to give up.
pub(super) fn give_up_window(window: &IndexWindow) -> Option<IndexWindow> {
    let item = window.items.first()?;
    let row = (item.root_id.clone(), item.relative_path.clone());
    let mut given_up = IndexWindow {
        items: Vec::new(),
        ..window.clone()
    };
    given_up
        .failed
        .push((row.0.clone(), row.1.clone(), InventoryState::Failed));
    given_up.refused.push((
        row.0.clone(),
        row.1.clone(),
        "the catalog write ran past its time budget".to_owned(),
    ));
    given_up.counters.push((row.clone(), Counter::Indexed, -1));
    if let Some(verdict) = Counter::parse(item.verdict_counter) {
        given_up.counters.push((row.clone(), verdict, -1));
    }
    given_up.counters.push((row, Counter::Errored, 1));
    Some(given_up)
}

/// The album names a track row carries. A scan keeps them current on
/// every read, a locked row's included, so they give the key the file's
/// tags give now.
struct StoredAlbumTags {
    album_id: String,
    root_id: String,
    relative_path: String,
    release_mbid: Option<String>,
    album_title: String,
    album_artist: String,
    from_tags: bool,
    album_artist_sort: Option<String>,
    year: Option<i64>,
    genre: Option<String>,
    is_compilation: i64,
}

impl StoredAlbumTags {
    fn names<'a>(&'a self, directory: &'a str) -> AlbumNames<'a> {
        AlbumNames {
            release_mbid: self
                .release_mbid
                .as_deref()
                .map(str::trim)
                .filter(|mbid| !mbid.is_empty()),
            from_tags: self.from_tags,
            directory,
            title_folded: fold_text(&self.album_title),
            artist_folded: fold_text(&self.album_artist),
        }
    }
}

fn stored_album_tags(tx: &Connection, track_id: &str) -> rusqlite::Result<Option<StoredAlbumTags>> {
    tx.prepare_cached(crate::scan::sql::TRACK_ALBUM_TAGS.text())?
        .query_row(params![track_id, UNKNOWN_ARTIST], |row| {
            let row = crate::scan::sql::TrackAlbumTags::read(row)?;
            Ok(StoredAlbumTags {
                album_id: row.local_album_id,
                root_id: row.root_id,
                relative_path: row.relative_path,
                release_mbid: row.embedded_release_mbid,
                album_title: row.album_title,
                album_artist: row.album_artist,
                from_tags: row.from_tags,
                album_artist_sort: row.album_artist_sort,
                year: row.year,
                genre: row.genre,
                is_compilation: row.is_compilation,
            })
        })
        .optional()
}

/// The grouping key a stored track's names give ([`AlbumNames::key`]);
/// `None` for an unknown track.
fn stored_key(tx: &Connection, track_id: &str) -> rusqlite::Result<Option<String>> {
    Ok(stored_album_tags(tx, track_id)?.map(|stored| {
        let directory = grouping_directory(&stored.relative_path);
        stored.names(&directory).key()
    }))
}

/// Where a scan would file a stored track if no manual grouping held it,
/// read from the names the catalog row already carries. Used to reset a
/// manual grouping. Returns the album id and whether that album was
/// created here; `None` for an unknown track.
///
/// The album is found the way a scan finds it ([`resolve_album`]). When no
/// live album fits, an album with the track's key that a manual change
/// retired into the track's current album comes back (so a split followed
/// by a reset restores the original album id); otherwise a new album row
/// is made from the track's names, which the next scan refreshes.
pub(crate) fn automatic_album_for(
    tx: &Connection,
    track_id: &str,
    now: f64,
) -> rusqlite::Result<Option<(String, bool)>> {
    let Some(stored) = stored_album_tags(tx, track_id)? else {
        return Ok(None);
    };
    let directory = grouping_directory(&stored.relative_path);
    let names = stored.names(&directory);
    let folder = album_folder(&stored.relative_path);
    let place = Place::new(None, &stored.root_id, &directory, &names, &folder);
    let (album_id, _) = resolve_album(tx, &names, &place, Some(&stored.album_id), false, &[])?;
    let exists: bool = tx
        .prepare_cached(crate::scan::sql::ALBUM_EXISTS.text())?
        .query_row(params![album_id], |row| row.get(0))?;
    if exists {
        return Ok(Some((album_id, false)));
    }
    let key = names.key();
    let retired: Option<String> = tx
        .query_row(
            crate::scan::sql::RETIRED_ALBUM_WITH_KEY.text(),
            params![key, stored.album_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(revived) = retired {
        tx.execute(
            crate::scan::sql::REVIVE_ALBUM.text(),
            params![revived, crate::clock::ms(now)],
        )?;
        tx.execute(
            crate::scan::sql::DROP_MERGED_ALBUM_ALIAS.text(),
            params![revived],
        )?;
        return Ok(Some((revived, false)));
    }
    // No artist id: the stored one is only the file's first album artist
    // id, which for a joined credit names one artist of it. The next scan
    // writes the ids the file holds.
    let credit = Credit {
        name: stored.album_artist.clone(),
        sort_name: stored.album_artist_sort.clone(),
        credited_name: stored.album_artist.clone(),
        join_phrase: String::new(),
        mbid: None,
    };
    let artist_id = album_artist_row(tx, track_id, &credit, now)?;
    tx.execute(
        crate::scan::sql::ADD_AUTOMATIC_ALBUM.text(),
        params![
            album_id,
            stored.root_id,
            key,
            stored.album_title,
            fold_text(&stored.album_title),
            stored.album_artist,
            fold_text(&stored.album_artist),
            artist_id,
            stored.album_artist_sort,
            stored.year,
            stored.genre,
            stored.is_compilation,
            crate::clock::ms(now),
        ],
    )?;
    tx.execute(
        crate::scan::sql::ADD_AUTOMATIC_ALBUM_CREDIT.text(),
        params![album_id, artist_id, stored.album_artist],
    )?;
    Ok(Some((album_id, true)))
}

/// The row a reset album's credit, which carries no id, lands on, as a
/// scan of the track's file would key it ([`artists::resolve`]): the row
/// of a credit of the track holding an id under the same name key, else
/// the name row.
fn album_artist_row(
    tx: &Connection,
    track_id: &str,
    credit: &Credit,
    now: f64,
) -> rusqlite::Result<String> {
    let key = artist_name_key(&credit.name);
    let shared = tx
        .prepare_cached(crate::scan::sql::ALBUM_ARTIST_ROW.text())?
        .query_map(params![track_id], |row| {
            let row = crate::scan::sql::AlbumArtistRow::read(row)?;
            Ok((row.local_artist_id, row.artist_mbid, row.credited_name))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .find(|(_, mbid, name)| !placeholder(mbid) && artist_name_key(name) == key);
    match shared {
        Some((row, _, _)) => Ok(row),
        None => upsert_artist(tx, credit, now),
    }
}

/// The track id a file imported to `(root, relative path)` will get: the
/// row already at that path (a track whose file went missing) when
/// `reuse` allows it, else the stable id a scan would give a new path.
/// `None` when that stable id is taken by another row: the row at the
/// path when it is not reused, otherwise only a hash collision.
pub(crate) fn adoptable_track_id(
    conn: &Connection,
    root_id: &str,
    relative_path: &str,
    reuse: bool,
) -> rusqlite::Result<Option<String>> {
    let existing: Option<String> = conn
        .query_row(
            crate::scan::sql::TRACK_ID_AT_PATH.text(),
            params![root_id, relative_path],
            |row| row.get(0),
        )
        .optional()?;
    if reuse && existing.is_some() {
        return Ok(existing);
    }
    let stable = stable_id(&format!("track:{root_id}:{relative_path}"));
    let taken: bool = conn.query_row(
        crate::scan::sql::TRACK_EXISTS.text(),
        params![stable],
        |row| row.get(0),
    )?;
    Ok((!taken).then_some(stable))
}

/// Index one file an import just published, inside the publisher's
/// catalog transaction: the same rows a scan writes for a new file, so
/// the next scan finds nothing to change. A new row takes the id the plan
/// pinned; a row still at the path keeps its own, which the caller
/// checks. A file with a joined album goes there, not where its tags
/// point. Returns the track id.
pub(crate) fn adopt_file(
    tx: &Connection,
    item: &CommitIndexedItem,
    adopted: &Adopted<'_>,
) -> rusqlite::Result<String> {
    write_item(tx, None, item, Some(adopted), false).map(|written| written.track_id)
}

#[cfg(test)]
mod tests {
    use super::{CreditRow, credit_moves};

    /// The moves between two credit lists, each credit keyed to a row of
    /// its own exact name, as (from, to) names.
    fn moves(before: &[&str], after: &[&str]) -> Vec<(String, String)> {
        let rows = |names: &[&str]| -> Vec<CreditRow> {
            (0i64..)
                .zip(names)
                .map(|(position, name)| {
                    (position, (*name).to_owned(), Some((*name).to_owned()), None)
                })
                .collect()
        };
        let (before, after) = (rows(before), rows(after));
        credit_moves(&before, &after)
            .into_iter()
            .map(|(from, to)| (before[from].1.clone(), after[to].1.clone()))
            .collect()
    }

    fn moved(from: &str, to: &str) -> (String, String) {
        (from.to_owned(), to.to_owned())
    }

    /// A row on both sides never moves; what is left pairs by name, then
    /// by position, then to every credit added; a drop alone is no move.
    #[test]
    fn credits_pair_by_name_then_position_and_a_drop_is_no_move() {
        assert_eq!(moves(&["A", "B"], &["B", "C"]), vec![moved("A", "C")]);
        assert_eq!(moves(&["B", "A"], &["A", "B"]), Vec::new());
        assert_eq!(moves(&["X", "Oh"], &["OH"]), vec![moved("Oh", "OH")]);
        assert_eq!(moves(&["Oh", "Y"], &["Y", "Z"]), vec![moved("Oh", "Z")]);
        assert_eq!(moves(&["Oh", "Y"], &["Y"]), Vec::new());
        assert_eq!(moves(&["Oh"], &["OH", "Y"]), vec![moved("Oh", "OH")]);
        assert_eq!(moves(&["Oh"], &["Ox", "Y"]), vec![moved("Oh", "Ox")]);
    }

    #[test]
    fn compilation_prepass_rule_and_folder_disc_and_split_window() {
        use std::collections::BTreeMap;

        let unknown = super::artist_name_key(super::UNKNOWN_ARTIST);
        let mk =
            |album: &str, aa: bool, artist: &str, mbid: Option<&str>| super::DirectoryCompTrack {
                album_folded: super::fold_text(album),
                has_album_artist: aa,
                artist_key: super::artist_name_key(super::strip_featuring_boundary(artist)),
                release_mbid: mbid.map(str::to_owned),
                release_group_mbid: None,
            };

        // 3 distinct base artists, same album, no ALBUMARTIST -> compilation.
        let mut entries = BTreeMap::new();
        entries.insert(
            "01.flac".to_owned(),
            mk("Summer Mix", false, "Alice feat. Bob", None),
        );
        entries.insert(
            "02.flac".to_owned(),
            mk("Summer Mix", false, "Charlie", None),
        );
        entries.insert("03.flac".to_owned(), mk("Summer Mix", false, "Dana", None));
        assert!(super::directory_is_compilation(&entries, &unknown));

        // Single artist > 60% (4 of 6) -> NOT compilation.
        let mut dominated = BTreeMap::new();
        for i in 0..4 {
            dominated.insert(format!("{i}.flac"), mk("Mix", false, "Alice", None));
        }
        dominated.insert("4.flac".to_owned(), mk("Mix", false, "Bob", None));
        dominated.insert("5.flac".to_owned(), mk("Mix", false, "Charlie", None));
        assert!(!super::directory_is_compilation(&dominated, &unknown));

        // ALBUMARTIST present -> NOT compilation.
        let mut with_aa = entries.clone();
        with_aa.insert("01.flac".to_owned(), mk("Summer Mix", true, "Alice", None));
        assert!(!super::directory_is_compilation(&with_aa, &unknown));

        // Conflicting release_mbid -> NOT compilation.
        let mut conflict = entries.clone();
        conflict.insert(
            "01.flac".to_owned(),
            mk("Summer Mix", false, "Alice", Some("r1")),
        );
        conflict.insert(
            "02.flac".to_owned(),
            mk("Summer Mix", false, "Charlie", Some("r2")),
        );
        assert!(!super::directory_is_compilation(&conflict, &unknown));

        // Sentinel album -> NOT compilation.
        let mut sentinel = BTreeMap::new();
        sentinel.insert(
            "01.flac".to_owned(),
            mk("Unknown Album", false, "Alice", None),
        );
        sentinel.insert(
            "02.flac".to_owned(),
            mk("Unknown Album", false, "Bob", None),
        );
        sentinel.insert(
            "03.flac".to_owned(),
            mk("Unknown Album", false, "Charlie", None),
        );
        assert!(!super::directory_is_compilation(&sentinel, &unknown));

        // Folder disc_number extraction works even when all text tags are present.
        let tag = crate::tags::AudioTag {
            title: "Song".to_owned(),
            artist: "Alice feat. Bob".to_owned(),
            album: "Double Album".to_owned(),
            disc_number: 1,
            disc_number_tagged: false,
            ..crate::tags::AudioTag::default()
        };
        let resolved =
            super::resolve_tags_for_path("Artist/Double Album/Disc 2/01 - Song.flac", &tag, true);
        assert_eq!(resolved.disc_number, 2);
        assert_eq!(resolved.album_artist, super::VARIOUS_ARTISTS);
        assert_eq!(
            resolved.earlier_album_artists,
            vec!["Alice feat. Bob", "Alice"]
        );

        // Explicit DISCNUMBER tag wins over folder name.
        let tagged = crate::tags::AudioTag {
            disc_number: 1,
            disc_number_tagged: true,
            ..tag
        };
        let resolved_tagged = super::resolve_tags_for_path(
            "Artist/Double Album/Disc 2/01 - Song.flac",
            &tagged,
            false,
        );
        assert_eq!(resolved_tagged.disc_number, 1);

        // split_window prefers the nearest directory boundary over midpoint.
        let mut window = super::IndexWindow {
            run_id: "run-1".to_owned(),
            through: ("r1".to_owned(), "B/Album2/02.flac".to_owned()),
            ..super::IndexWindow::default()
        };
        for path in [
            "A/Album1/01.flac",
            "A/Album1/02.flac",
            "B/Album2/01.flac",
            "B/Album2/02.flac",
            "B/Album2/03.flac",
            "B/Album2/04.flac",
        ] {
            window.counters.push((
                ("r1".to_owned(), path.to_owned()),
                super::Counter::Inspected,
                1,
            ));
        }
        let (first, second) = super::split_window(&window).expect("splits");
        assert_eq!(first.through.1, "A/Album1/02.flac");
        assert_eq!(
            second.after.as_ref().map(|(_, p)| p.as_str()),
            Some("A/Album1/02.flac")
        );
    }
}
