//! Joining an emptied album to a live album in the same MusicBrainz release
//! group after a retag+rename across editions (`R_A != R_B`).
//!
//! Runs as Phase 2 of `EndPassName::ContinueMoved` (after `JoinReplaced` owns
//! same-release replacements and Phase 1 aliases same-title moved tracks, and
//! before `ConvergeArtists` merges emptied artist rows).
//!
//! Every rule is strict and conservative:
//! 1. Only live, accepted (`accepted!()`) albums participate, reading verified
//!    recordings exclusively from trigger-maintained `library_track_recordings`
//!    (so declined albums carrying `DETACHED_BY_PERSON` or
//!    `AUTOMATIC_EDITION_UNDONE`, guesses, custom editions, and raw file tags
//!    are strictly excluded).
//! 2. Cross-edition only (`R_A != R_B`); same-release pairs stay owned by
//!    [`super::release_join`].
//! 3. Group-wide ambiguity refusal: if more than one emptied album in the
//!    release group overlaps the live indexed albums, the whole group is
//!    refused; each `recording_mbid` must map strictly 1-to-1 across the
//!    emptied album and all live indexed albums in the group (duplicates on
//!    a deluxe/reprise or across two live copies produce no pair).
//! 4. Run-history proof: every candidate pair is judged by
//!    [`super::release_join::judge`]; any `Veto` or `Wait` aborts the album,
//!    and `Stayed` (e.g. Recycle Bin removal) never counts as replaced.
//! 5. No dismissal on `A`, no unreplaced row holding `A` in the latest scan,
//!    strict majority (`moved > stayed_non_excluded`), not waiting for the
//!    rest, and a single surviving target `B` (multi-disc splits across 2+
//!    targets record `TracksElsewhere` and move nothing).
//! 6. Atomic order: [`merge_retagged`] with [`JoinCause::SameGroup`] runs
//!    FIRST (preserving `MIN(created_at)` on `B`); track continuation via
//!    [`continue_same_group`] runs ONLY on [`MergeOutcome::Merged`].

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::{Connection, Transaction, params};

use super::continuation::{Pair, TrackRetargeter, continue_same_group};
use super::release_join::{Verdict, judge};
use super::retag_merge::{JoinCause, MergeOutcome, merge_retagged};
use crate::publish::HIDDEN_PREFIX;
use crate::scan::sqlite_store::retag_pairs::{RetagPairReason, RetagPairState};
use crate::scan::sqlite_store::{RetagPair, tried, waits_for_the_rest};
use droppedneedle_kernel::db::savepoint;

/// Lowered release-group MBIDs that currently hold an emptied accepted album
/// with verified missing tracks and a live accepted album on another release
/// of the same group. Reads only.
pub(crate) fn candidate_groups(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let replaced = format!("{HIDDEN_PREFIX}replaced/");
    conn.prepare_cached(crate::corrections::sql::SAME_GROUP_CANDIDATES.text())?
        .query_map(params![replaced], |row| row.get(0))?
        .collect()
}

/// Evaluate and settle one candidate release group in a savepoint of the
/// caller's transaction. Store errors roll back the savepoint and log once;
/// interruption errors propagate so the scan pass stops cleanly.
pub(crate) fn join_group(
    tx: &Transaction<'_>,
    group_mbid: &str,
    now: f64,
    retargeter: &dyn TrackRetargeter,
) -> rusqlite::Result<()> {
    match savepoint(tx, "join_same_group", || {
        decide_group(tx, group_mbid, now, retargeter)
    })? {
        Ok(()) => Ok(()),
        Err(error) if crate::scan::sqlite_store::is_interrupted(&error) => Err(error),
        Err(error) => {
            tracing::warn!(
                %error,
                release_group_mbid = group_mbid,
                "same-group retag continuation skipped; the next run end tries again"
            );
            Ok(())
        }
    }
}

fn decide_group(
    tx: &Transaction<'_>,
    group_mbid: &str,
    now: f64,
    retargeter: &dyn TrackRetargeter,
) -> rusqlite::Result<()> {
    let albums: Vec<crate::corrections::sql::SameGroupAlbum> = tx
        .prepare_cached(crate::corrections::sql::SAME_GROUP_ALBUMS_IN_GROUP.text())?
        .query_map(
            params![group_mbid],
            crate::corrections::sql::SameGroupAlbum::read,
        )?
        .collect::<rusqlite::Result<_>>()?;

    let mut emptied: BTreeSet<String> = BTreeSet::new();
    let mut live_indexed: BTreeSet<String> = BTreeSet::new();
    let mut release_of: HashMap<String, String> = HashMap::with_capacity(albums.len());
    for album in albums {
        if album.has_indexed {
            live_indexed.insert(album.id.clone());
        } else {
            emptied.insert(album.id.clone());
        }
        release_of.insert(album.id, album.release_mbid);
    }
    if emptied.is_empty() || live_indexed.is_empty() {
        return Ok(());
    }

    let all_album_ids: Vec<&str> = emptied
        .iter()
        .chain(live_indexed.iter())
        .map(String::as_str)
        .collect();
    let all_albums_json = serde_json::to_string(&all_album_ids)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let tracks: Vec<crate::corrections::sql::SameGroupTrack> = tx
        .prepare_cached(crate::corrections::sql::SAME_GROUP_TRACKS_IN_ALBUMS.text())?
        .query_map(
            params![all_albums_json],
            crate::corrections::sql::SameGroupTrack::read,
        )?
        .collect::<rusqlite::Result<_>>()?;

    let replaced_prefix = format!("{HIDDEN_PREFIX}replaced/");
    let mut indexed_by_rec: BTreeMap<&str, Vec<&crate::corrections::sql::SameGroupTrack>> =
        BTreeMap::new();
    let mut indexed_ids: BTreeSet<&str> = BTreeSet::new();
    for track in &tracks {
        if track.availability == "indexed" && live_indexed.contains(&track.local_album_id) {
            indexed_by_rec
                .entry(track.recording_mbid.as_str())
                .or_default()
                .push(track);
            indexed_ids.insert(track.id.as_str());
        }
    }
    if indexed_by_rec.is_empty() {
        return Ok(());
    }

    // Rule 3a: if more than one emptied album in the release group has a
    // verified missing track overlapping any live indexed album of the group,
    // refuse the entire group rather than guessing which history belongs to B.
    let mut overlapping_emptied: BTreeSet<&str> = BTreeSet::new();
    for track in &tracks {
        if track.availability == "missing"
            && emptied.contains(&track.local_album_id)
            && !track.relative_path.starts_with(&replaced_prefix)
            && track
                .alias_of
                .as_deref()
                .is_none_or(|target| indexed_ids.contains(target))
            && indexed_by_rec.contains_key(track.recording_mbid.as_str())
        {
            overlapping_emptied.insert(track.local_album_id.as_str());
        }
    }
    if overlapping_emptied.len() != 1 {
        return Ok(());
    }
    let Some(&old_album) = overlapping_emptied.iter().next() else {
        return Ok(());
    };
    let Some(old_release) = release_of.get(old_album) else {
        return Ok(());
    };

    // Rule 3b: strict 1-to-1 per `recording_mbid` across `old_album` and all
    // `live_indexed` albums in the group. Every pair runs through `judge()` and
    // records into `targets` so mixed same-release + cross-edition splits hit
    // `TracksElsewhere` and any `Veto`/`Wait` aborts `old_album`.
    let mut missing_on_old: BTreeMap<&str, Vec<&crate::corrections::sql::SameGroupTrack>> =
        BTreeMap::new();
    for track in &tracks {
        if track.local_album_id == old_album
            && track.availability == "missing"
            && !track.relative_path.starts_with(&replaced_prefix)
        {
            missing_on_old
                .entry(track.recording_mbid.as_str())
                .or_default()
                .push(track);
        }
    }

    let mut replaced_ids: Vec<String> = Vec::new();
    let mut unaliased_pairs: Vec<(String, String)> = Vec::new();
    let mut targets: BTreeSet<String> = BTreeSet::new();

    for (rec_mbid, old_rows) in missing_on_old {
        let [old_track] = old_rows.as_slice() else {
            continue;
        };
        let Some(new_rows) = indexed_by_rec.get(rec_mbid) else {
            continue;
        };
        let [new_track] = new_rows.as_slice() else {
            continue;
        };
        // Only unaliased rows, or rows Phase 1 already aliased onto this exact
        // new track, so a track aliased to a third row is never re-paired.
        let already_aliased = match old_track.alias_of.as_deref() {
            None => false,
            Some(target) if target == new_track.id => true,
            Some(_) => continue,
        };
        let pair = Pair {
            old: old_track.id.clone(),
            new: new_track.id.clone(),
            old_album: old_album.to_owned(),
            new_album: new_track.local_album_id.clone(),
        };
        match judge(tx, &pair, now)? {
            Verdict::Replaced => {
                replaced_ids.push(pair.old.clone());
                if !already_aliased {
                    unaliased_pairs.push((pair.old, pair.new));
                }
                targets.insert(pair.new_album);
            }
            Verdict::Stayed => {}
            Verdict::Veto | Verdict::Wait => return Ok(()),
        }
    }

    if replaced_ids.is_empty() {
        return Ok(());
    }

    // Rule 5: dismissal, latest-scan hold, strict majority >50% of non-excluded
    // tracks, and wait-for-the-rest guards.
    let dismissed: bool = tx
        .prepare_cached(crate::corrections::sql::REPLACED_BY.text())?
        .query_row(
            params![old_album, RetagPairState::Dismissed.as_str()],
            |row| row.get(0),
        )?;
    if dismissed {
        return Ok(());
    }

    let replaced_json = serde_json::to_string(&replaced_ids)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let (held, rows): (bool, i64) = tx
        .prepare_cached(crate::corrections::sql::ALBUM_STILL_HELD.text())?
        .query_row(params![old_album, replaced_json], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let non_excluded_rows: i64 = tx
        .prepare_cached(crate::corrections::sql::ALBUM_NON_EXCLUDED_COUNT.text())?
        .query_row(params![old_album], |row| row.get(0))?;
    let moved = replaced_ids.len() as i64;
    let stayed_non_excluded = non_excluded_rows - moved;
    if held
        || moved <= stayed_non_excluded
        || waits_for_the_rest(tx, old_album, moved, rows - moved, &replaced_ids, now)?
    {
        return Ok(());
    }

    // Single target B -> merge FIRST, continue tracks ONLY on Merged.
    // Multi-disc split (2+ targets) -> refuse merge & continuation, record TracksElsewhere.
    let mut targets_iter = targets.iter();
    match (targets_iter.next(), targets_iter.next()) {
        (Some(new_album), None) => {
            // Rule 2: pure same-release replacements stay owned by `JoinReplaced`.
            if release_of
                .get(new_album)
                .is_none_or(|new_release| new_release == old_release)
            {
                return Ok(());
            }
            if !tried(tx, old_album, new_album)? {
                return Ok(());
            }
            match merge_retagged(tx, old_album, new_album, None, now, JoinCause::SameGroup)? {
                MergeOutcome::Merged { .. } => {
                    tracing::info!(
                        album_id = old_album,
                        target = new_album,
                        "album joined to the album that replaced it in the same release group"
                    );
                    if !unaliased_pairs.is_empty() {
                        continue_same_group(tx, new_album, &unaliased_pairs, now, retargeter)?;
                    }
                }
                MergeOutcome::Refused { reason, error } => {
                    RetagPair {
                        old: old_album,
                        new: new_album,
                        now,
                    }
                    .leave_apart(tx, reason, error.as_ref())?;
                }
            }
        }
        (Some(first), Some(second)) => {
            for new_album in [first, second].into_iter().chain(targets_iter) {
                if tried(tx, old_album, new_album)? {
                    RetagPair {
                        old: old_album,
                        new: new_album,
                        now,
                    }
                    .leave_apart(tx, RetagPairReason::TracksElsewhere, None)?;
                }
            }
        }
        _ => {}
    }

    Ok(())
}
