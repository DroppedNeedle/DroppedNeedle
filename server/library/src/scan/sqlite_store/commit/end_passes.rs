//! What a run settles once it has ended: the end passes and their work.

use super::*;

/// One pass of what a run settles once it has ended: its name, which is
/// also its lane turns' name. `SqliteScanStore::end_pass` knows its work.
pub(in crate::scan::sqlite_store) struct EndPass {
    pub(in crate::scan::sqlite_store) name: EndPassName,
}

/// Albums the run moved tracks off that are still live.
pub(in crate::scan::sqlite_store) fn albums_left(
    conn: &Connection,
    run_id: &str,
) -> rusqlite::Result<Vec<String>> {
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
///    ([`keep_departures_of`], [`SqliteScanStore::tidy_departures`]);
/// 5. files filed onto an album with an edition are placed on its tracks
///    by their own ids (`place_album_scanned`);
/// 6. missing tracks continue into the tracks that took their place
///    (`continue_albums`, `sweep_aliases`);
/// 7. missing tracks continue into a file moved to another folder that an
///    earlier scan read first (`moved_track_pair`, `continue_moved_chunk`),
///    and emptied accepted albums retagged+renamed onto another edition in the
///    same release group merge and continue (`same_group_join::join_group`);
/// 8. artist rows MusicBrainz proves to be one artist are merged, and a
///    row a retag emptied follows its credits where the rule allows
///    (`converge_ids`, `follow_waiting_rows`, `join_namesakes_of`);
/// 9. new files that took the place of a hands-off album's are left
///    alone (`settle_replacement`);
/// 10. the albums the run held back are offered (`offer_held_back_album`);
/// 11. the folders the mass-missing guard held back are recorded, and
///     those the run walked as expected are let go (`held_scopes`).
pub(in crate::scan::sqlite_store) const END_PASSES: [EndPass; 11] = [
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
pub(in crate::scan::sqlite_store) fn owe_end_passes(
    tx: &Connection,
    run_id: &str,
) -> rusqlite::Result<()> {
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
pub(in crate::scan::sqlite_store) fn moved_track_candidates(
    conn: &Connection,
    now: f64,
) -> rusqlite::Result<Vec<String>> {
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
pub(in crate::scan::sqlite_store) fn moved_track_pair(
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
pub(in crate::scan::sqlite_store) fn join_across_scans_albums(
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
pub(in crate::scan::sqlite_store) fn join_across_scans_album(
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
pub(in crate::scan::sqlite_store) type AlbumPair = (String, String);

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
pub(in crate::scan::sqlite_store) fn carry_pairs(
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
pub(in crate::scan::sqlite_store) fn carry_failed_pair(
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
pub(in crate::scan::sqlite_store) fn carry_run_pair(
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
    // Defer copying a decline while a person or live job is actively working
    // on `new`; skipping the audit row lets a later scan or merge carry the
    // decline once the work ends.
    if !chosen_there && merge_carried_decline(tx, old, new)?.is_some() && live_work(tx, new, now)? {
        return Ok(());
    }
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
pub(in crate::scan::sqlite_store) fn keep_departures_of(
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

impl SqliteScanStore {
    /// After [`keep_departures_of`] for every album: every row of a track
    /// this run moved takes this run as the time it arrived where it is, and
    /// the rows whose track is back on the album it left, or of an album
    /// merged into another, go. The rows are listed first and each is
    /// re-checked by key in the write, so no write reads the whole table or
    /// every move of the run. The list reads each departure on record with
    /// up to three key seeks: on a cold HDD about 20 ms a row, so a thousand
    /// rows take some 20 s on the read pool. The table holds only retag
    /// leftovers, usually a handful.
    pub(in crate::scan::sqlite_store) fn tidy_departures(
        &self,
        stop: &RunStop,
        name: &'static str,
        run_id: &str,
        now: f64,
    ) -> Result<(), ScanStoreError> {
        let listed = self.read_long(stop, name, |conn| {
            let mut statement = conn.prepare_cached(crate::scan::sql::DEPARTURES_TO_TIDY.text())?;
            let rows = statement.query_map(params![run_id], |row| {
                crate::scan::sql::DepartureToTidy::read(row)
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        if listed.is_empty() {
            return Ok(());
        }
        let at = crate::clock::ms(now);
        self.write_chunked(stop, name, &listed, |chunk, tx| {
            for row in chunk {
                tx.prepare_cached(crate::scan::sql::STAMP_DEPARTURE_ARRIVAL.text())?
                    .execute(params![
                        run_id,
                        at,
                        row.local_track_id,
                        row.previous_album_id
                    ])?;
                tx.prepare_cached(crate::scan::sql::DROP_RETURNED_DEPARTURE.text())?
                    .execute(params![row.local_track_id, row.previous_album_id])?;
            }
            Ok(chunk.len())
        })?;
        Ok(())
    }
}

/// The albums a run was still holding back when it ended, however it
/// ended: the retag was partial, the run stopped half way through it, or a
/// person emptied the old album by hand in between. Every album that took
/// a track from another in this run is listed; [`offer_held_back_album`]
/// offers each.
pub(in crate::scan::sqlite_store) fn offer_held_back_albums(
    conn: &Connection,
    run_id: &str,
) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(crate::scan::sql::OFFER_HELD_BACK.text())?
        .query_map(params![run_id], |row| row.get(0))?
        .collect()
}

/// Offer one album [`offer_held_back_albums`] names; an album offered
/// already is not queued twice. Answers whether it was queued.
pub(in crate::scan::sqlite_store) fn offer_held_back_album(
    tx: &rusqlite::Transaction<'_>,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    offer_album(tx, album_id, (now * 1000.0) as i64)
}
