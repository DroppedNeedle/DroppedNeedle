//! A file a scan adds to an album with an edition is placed on the
//! edition's track by its own MusicBrainz ids.
//!
//! An album A is looked at when its match names a release R (any decision
//! source), it has no custom edition, no files queued to be placed, and no
//! match state but `CHOSEN_EDITION_FITS_NO_FILE`. A candidate is an
//! indexed row N of A whose identity names no release track, and is not a
//! person's while A's match is the app's. The edition's tracks are R's
//! stored document, or else the release tracks the album's own identities
//! name. The evidence is N's embedded ids only, never names:
//!
//! - E0: N's release id, when set, answers to R, or nothing is placed;
//! - E1: N's release-track id is a track X of R. N is placed on X when its
//!   recording id is empty, equal to X's, or N's disc and track number are
//!   X's (MusicBrainz merges recordings); otherwise N is not placed;
//! - E2: otherwise, N's release id answers to R and exactly one track X of
//!   R sits at N's disc and track number with N's recording id.
//!
//! A track an indexed row of A holds is not taken, and a track two
//! candidates claim is given to neither. A placement writes the track
//! identity only, never a file; the run end's continuation then pairs the
//! missing row that held X with N.
//!
//! Placing a row is what lets automatic management write it. On an album
//! whose edition a person chose and that the app never wrote, nothing
//! would read a placed file as changed by hand, so A is marked taken over
//! in the same savepoint when a placed row N took the place of a missing
//! row O of A on its track and
//! 1. the edition was chosen before N was first indexed;
//! 2. O was replaced by N (the album join's test, [`judge`]), or N was
//!    indexed before O went missing and N's album title, album artist,
//!    disc or track number differ from O's (a copy retagged while the
//!    original was still there);
//! 3. neither N nor any missing row of A has a record of its bytes (where
//!    one has, the check of those bytes tells the hand edit).
//!
//! A pair the join's test says to wait on holds the album's placements
//! back to a later run end.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, Transaction, params};

use super::continuation::Pair;
use super::release_join::{Verdict, judge};
use crate::identify::sqlite::{release_chosen, stored_release};
use crate::identity;
use crate::management::{automatic, takeover};
use crate::matching::Release;
use droppedneedle_kernel::db::savepoint;

use crate::corrections::sql::CANDIDATES;

/// One candidate row and what the scan read from its file.
struct Candidate {
    id: String,
    release_track: String,
    recording: String,
    release: String,
    disc: i64,
    track: i64,
    imported_at: Option<f64>,
    album_title: String,
    album_artist: String,
}

/// One track of the edition. Keys are lowercased; `id` and `recording`
/// keep their spelling for the write.
struct EditionTrack {
    key: String,
    id: String,
    recording: String,
    disc: Option<u32>,
    position: Option<u32>,
}

/// The edition an album is matched to, as far as the database knows it.
struct Edition {
    document: Option<Release>,
    release: String,
    tracks: Vec<EditionTrack>,
}

impl Edition {
    fn answers_to(&self, mbid: &str) -> bool {
        match &self.document {
            Some(document) => document.answers_to(mbid),
            None => self.release.trim().eq_ignore_ascii_case(mbid),
        }
    }

    fn by_key(&self, key: &str) -> Option<&EditionTrack> {
        self.tracks.iter().find(|track| track.key == key)
    }

    /// The track the candidate's own ids name, if they name one.
    fn evidence(&self, row: &Candidate) -> Option<&EditionTrack> {
        if !row.release.is_empty() && !self.answers_to(&row.release) {
            return None;
        }
        let disc = u32::try_from(row.disc.max(1)).ok();
        let position = u32::try_from(row.track).ok().filter(|&n| n > 0);
        if let Some(track) = self.by_key(&row.release_track) {
            let same_place = disc.is_some()
                && position.is_some()
                && track.disc == disc
                && track.position == position;
            let same_recording =
                row.recording.is_empty() || row.recording == track.recording.to_ascii_lowercase();
            return (same_recording || same_place).then_some(track);
        }
        if row.release.is_empty() || row.recording.is_empty() || position.is_none() {
            return None;
        }
        let mut there = self
            .tracks
            .iter()
            .filter(|track| track.disc == disc && track.position == position);
        match (there.next(), there.next()) {
            (Some(track), None) if track.recording.eq_ignore_ascii_case(&row.recording) => {
                Some(track)
            }
            _ => None,
        }
    }
}

/// The albums a run end weighs for a placement: each album with at least
/// one candidate row, as [`CANDIDATES`] lists them.
pub(crate) fn placement_candidate_albums(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut albums: BTreeSet<String> = BTreeSet::new();
    let mut statement = conn.prepare_cached(CANDIDATES.text())?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    for album in rows {
        albums.insert(album?);
    }
    Ok(albums.into_iter().collect())
}

/// Place the files a scan filed onto `album` whose own ids put them on one
/// of its edition's tracks, in a savepoint of the caller's transaction. A
/// store error in the album rolls it back with one warning; the next run
/// end tries again. A run stopped by its progress handler is answered as
/// an error so the pass stops. Answers whether anything was placed.
pub(crate) fn place_album_scanned(
    tx: &Transaction<'_>,
    album: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    let mut candidates = Vec::new();
    {
        let mut statement =
            tx.prepare_cached(crate::corrections::sql::CANDIDATES_OF_ALBUM.text())?;
        let rows = statement.query_map(params![album], |row| {
            let row = crate::corrections::sql::PlacementCandidate::read(row)?;
            Ok(Candidate {
                id: row.id,
                release_track: row.release_track,
                recording: row.recording,
                release: row.release,
                disc: row.disc_number,
                track: row.track_number,
                imported_at: row.imported_at.map(crate::clock::at_secs),
                album_title: row.album_title_folded,
                album_artist: row.album_artist,
            })
        })?;
        for row in rows {
            candidates.push(row?);
        }
    }
    if candidates.is_empty() {
        return Ok(false);
    }
    match savepoint(tx, "place_scanned", || {
        place_album(tx, album, &candidates, now)
    })? {
        Ok(placed) => Ok(placed),
        Err(error) if crate::scan::sqlite_store::is_interrupted(&error) => Err(error),
        Err(error) => {
            tracing::warn!(
                %error,
                album_id = album,
                "scanned files not placed on the album's edition; the next run end tries again"
            );
            Ok(false)
        }
    }
}

/// Place one album's candidates; whether anything was placed.
fn place_album(
    tx: &Transaction<'_>,
    album: &str,
    candidates: &[Candidate],
    now: f64,
) -> rusqlite::Result<bool> {
    let (release, chosen_at): (String, f64) = tx
        .prepare_cached(crate::corrections::sql::PLACE_ALBUM.text())?
        .query_row(params![album], |row| {
            let row = crate::corrections::sql::PlaceAlbum::read(row)?;
            Ok((row.release_mbid, crate::clock::at_secs(row.selected_at)))
        })?;
    let edition = edition(tx, album, &release)?;
    let held = held_tracks(tx, album)?;

    let mut claims: BTreeMap<&str, Vec<&Candidate>> = BTreeMap::new();
    let mut held_count = 0usize;
    for row in candidates {
        let Some(track) = edition.evidence(row) else {
            continue;
        };
        if held.contains(&track.key) {
            held_count += 1;
            continue;
        }
        claims.entry(track.key.as_str()).or_default().push(row);
    }
    let claimed_twice = claims.values().filter(|rows| rows.len() > 1).count();
    let placements: Vec<(&EditionTrack, &Candidate)> = claims
        .iter()
        .filter_map(|(key, rows)| match rows.as_slice() {
            [only] => edition.by_key(key).map(|track| (track, *only)),
            _ => None,
        })
        .collect();
    if placements.is_empty() {
        return Ok(false);
    }

    let mut mark = false;
    if release_chosen(tx, album)? && !missing_rows_have_record(tx, album)? {
        for (track, row) in &placements {
            match retagged_by_hand(tx, album, track, row, chosen_at, now)? {
                Retag::Yes => mark = true,
                Retag::No => {}
                Retag::Wait => return Ok(false),
            }
        }
    }

    if mark {
        takeover::mark(tx, album, takeover::Cause::RetagFollowed, &[], None, now)?;
    }
    let spots: Vec<identity::Spot<'_>> = placements
        .iter()
        .map(|(track, row)| identity::Spot {
            local_track_id: &row.id,
            recording_mbid: &track.recording,
            release_track_mbid: &track.id,
            disc: track.disc,
            position: track.position,
        })
        .collect();
    identity::place_scanned(tx, album, &release, &spots, now)?;
    if !mark {
        automatic::queue(tx, album, now)?;
    }
    tracing::info!(
        album_id = album,
        placed = placements.len(),
        held = held_count,
        claimed_twice,
        marked = mark,
        "scanned files placed on the album's edition by their own ids"
    );
    Ok(true)
}

/// The edition's tracks: the stored release document, or else the release
/// tracks the album's own identities name (naming R or no release). A
/// release track two of them give different recordings is left out.
fn edition(tx: &Connection, album: &str, release: &str) -> rusqlite::Result<Edition> {
    if let Some(document) = stored_release(tx, release, 0.0)? {
        let tracks = document
            .tracks
            .iter()
            .map(|track| EditionTrack {
                key: track.id.trim().to_ascii_lowercase(),
                id: track.id.clone(),
                recording: track.recording_id.clone(),
                disc: Some(track.disc),
                position: Some(track.position),
            })
            .collect();
        return Ok(Edition {
            document: Some(document),
            release: release.to_owned(),
            tracks,
        });
    }
    let mut tracks: Vec<EditionTrack> = Vec::new();
    let mut conflicting = BTreeSet::new();
    let mut statement = tx.prepare_cached(crate::corrections::sql::EDITION.text())?;
    let rows = statement.query_map(params![album, release], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<u32>>(2)?,
            row.get::<_, Option<u32>>(3)?,
        ))
    })?;
    for row in rows {
        let (id, recording, disc, position) = row?;
        let key = id.trim().to_ascii_lowercase();
        match tracks.iter_mut().find(|track| track.key == key) {
            Some(known) => {
                if !known.recording.eq_ignore_ascii_case(recording.trim()) {
                    conflicting.insert(key);
                }
                if known.disc.is_none() || known.position.is_none() {
                    known.disc = known.disc.or(disc);
                    known.position = known.position.or(position);
                }
            }
            None => tracks.push(EditionTrack {
                key,
                id: id.trim().to_owned(),
                recording: recording.trim().to_owned(),
                disc,
                position,
            }),
        }
    }
    tracks.retain(|track| !conflicting.contains(&track.key));
    Ok(Edition {
        document: None,
        release: release.to_owned(),
        tracks,
    })
}

/// The release tracks indexed rows of the album hold, lowercased.
fn held_tracks(tx: &Connection, album: &str) -> rusqlite::Result<BTreeSet<String>> {
    tx.prepare_cached(crate::corrections::sql::HELD_TRACKS.text())?
        .query_map(params![album], |row| row.get(0))?
        .collect()
}

/// Whether a missing row of the album has a record of its bytes.
fn missing_rows_have_record(tx: &Connection, album: &str) -> rusqlite::Result<bool> {
    tx.prepare_cached(crate::corrections::sql::MISSING_ROW_HAS_RECORD.text())?
        .query_row(params![album], |row| row.get(0))
}

/// Whether one placement is a person's retag the app must not write over.
enum Retag {
    Yes,
    No,
    /// The join's test waits a scan: so does the album.
    Wait,
}

/// Rule 1 to 3 of the module doc for a row placed on `track`, on an album
/// whose edition a person chose at `chosen_at` and whose missing rows have
/// no record.
fn retagged_by_hand(
    tx: &Transaction<'_>,
    album: &str,
    track: &EditionTrack,
    row: &Candidate,
    chosen_at: f64,
    now: f64,
) -> rusqlite::Result<Retag> {
    let Some(arrived) = row.imported_at else {
        return Ok(Retag::No);
    };
    if chosen_at >= arrived {
        return Ok(Retag::No);
    }
    let has_record: bool = tx
        .prepare_cached(crate::corrections::sql::TRACK_HAS_RECORD.text())?
        .query_row(params![row.id], |r| r.get(0))?;
    if has_record {
        return Ok(Retag::No);
    }
    let olds: Vec<(String, Option<f64>, String, String, i64, i64)> = tx
        .prepare_cached(crate::corrections::sql::RETAGGED_BY_HAND.text())?
        .query_map(params![album, track.key], |row| {
            let row = crate::corrections::sql::Retagged::read(row)?;
            Ok((
                row.id,
                row.missing_at.map(crate::clock::at_secs),
                row.album_title_folded,
                row.album_artist,
                row.disc_number,
                row.track_number,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut waits = false;
    for (old, missing_at, title, artist, disc, number) in olds {
        let retitled_copy = missing_at.is_some_and(|gone| arrived < gone)
            && (title != row.album_title
                || artist != row.album_artist
                || disc != row.disc
                || number != row.track);
        if retitled_copy {
            return Ok(Retag::Yes);
        }
        let pair = Pair {
            old,
            old_album: album.to_owned(),
            new: row.id.clone(),
            new_album: album.to_owned(),
        };
        match judge(tx, &pair, now)? {
            Verdict::Replaced => return Ok(Retag::Yes),
            Verdict::Wait => waits = true,
            Verdict::Stayed | Verdict::Veto => {}
        }
    }
    Ok(if waits { Retag::Wait } else { Retag::No })
}
