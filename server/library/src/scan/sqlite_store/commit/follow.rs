//! Following an album whose files were retagged together in one window,
//! and the departures it reads.

use super::*;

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
pub(super) fn follow_regrouped(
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
        tx.prepare_cached(crate::scan::sql::COPY_ALBUM_GROUPING.text())?
            .execute(params![album_id, target])?;
        tx.prepare_cached(crate::scan::sql::MOVE_ALBUM_TRACKS.text())?
            .execute(params![album_id, target])?;
        tx.prepare_cached(crate::scan::sql::DROP_ALBUM_CREDITS.text())?
            .execute(params![album_id])?;
        tx.prepare_cached(crate::scan::sql::MOVE_ALBUM_CREDITS.text())?
            .execute(params![album_id, target])?;
        mark_stale(tx, album_id)?;
        tx.prepare_cached(crate::scan::sql::DROP_ALBUM_ARTWORK.text())?
            .execute(params![target])?;
        tx.prepare_cached(crate::scan::sql::DROP_ALBUM_JOBS.text())?
            .execute(params![target])?;
        settle_followed_match(tx, target, album_id, now)?;
        // What people made of the new row since an earlier window of this
        // run created it. Every play filed under the new row names one of
        // the tracks moved above, or no track, so each lands on the kept
        // row. Written by track all the same: a play must never be parted
        // from its track should the new row ever hold another album's.
        tx.prepare_cached(crate::scan::sql::MOVE_ALBUM_PLAYS.text())?
            .execute(params![album_id, target])?;
        retarget_references(tx, "album", target, album_id)?;
        tx.prepare_cached(crate::scan::sql::MOVE_ALBUM_PLAYLIST_TRACKS.text())?
            .execute(params![album_id, target])?;
        tx.prepare_cached(crate::scan::sql::DROP_ALBUM.text())?
            .execute(params![target])?;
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
pub(super) fn stamp_if_retagged_by_hand(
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
pub(super) fn holds_only_its_retag(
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
pub(super) fn drop_if_empty(tx: &Connection, album_id: &str) -> rusqlite::Result<()> {
    let kept: bool = tx
        .prepare_cached(crate::scan::sql::ALBUM_STILL_HELD.text())?
        .query_row(params![album_id], |row| row.get(0))?;
    if kept {
        return Ok(());
    }
    let dropped = savepoint(tx, "drop_album", || {
        tx.prepare_cached(crate::scan::sql::DROP_ALBUM_CREDITS.text())?
            .execute(params![album_id])?;
        tx.prepare_cached(crate::scan::sql::DROP_ALBUM_ARTWORK.text())?
            .execute(params![album_id])?;
        tx.prepare_cached(crate::scan::sql::DROP_ALBUM.text())?
            .execute(params![album_id])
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
pub(super) fn held_back(tx: &Connection, run_id: &str, album_id: &str) -> rusqlite::Result<bool> {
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
pub(super) fn released_by(
    tx: &Connection,
    run_id: &str,
    album_id: &str,
) -> rusqlite::Result<Vec<String>> {
    tx.prepare_cached(crate::scan::sql::ALBUMS_RELEASED_BY.text())?
        .query_map(params![run_id, album_id], |row| row.get(0))?
        .collect()
}

/// A track that left an album, by an earlier run (a departure on record)
/// or by this one, and sits on another album now.
pub(super) struct Departed {
    pub(super) track_id: String,
    /// The album it sits on.
    pub(super) album_id: String,
    /// When the scan that saw it reach that album began, in milliseconds.
    pub(super) arrived_ms: i64,
    /// It left the album in the run now ending.
    pub(super) this_run: bool,
}

/// The tracks that left `album_id` and sit on another album now.
pub(super) fn departed_from(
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
pub(super) fn pieces(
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
pub(super) fn held(tx: &Connection, run_id: &str, album_id: &str) -> rusqlite::Result<bool> {
    tx.prepare_cached(crate::scan::sql::ALBUM_HELD_IN_RUN.text())?
        .query_row(params![run_id, album_id], |row| row.get(0))
}

/// The rows locked to `album_id` that hold it in the run, when they were
/// all retagged with the album's other files: each one's own tags give
/// `target`'s key. A locked row never leaves its album, so it counts as
/// moved and the album follows. `None` while any other row holds the
/// album, or a locked one whose tags give another key (it was not
/// retagged, or not yet read in this run).
pub(super) fn locked_rows_following(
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

pub(super) fn retired(tx: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    tx.prepare_cached(crate::scan::sql::RETIRED.text())?
        .query_row(params![album_id], |row| row.get(0))
}
