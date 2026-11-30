//! Joining copies of one edition that sit apart as two albums.
//!
//! A scan files copies of one album in different folders as different
//! albums. When two of them are on the same release and share no track,
//! they are one album split in two (tracks added later, landed under
//! another folder), and the end of a scan joins the later copy C into the
//! survivor S, the copy the library shows first (a person's choice, then
//! the oldest). All of this holds for both:
//!
//! 1. live, with an indexed file;
//! 2. a match on the same release, accepted (no match flag, no custom
//!    edition), automatic or a person's, and not two different choices;
//! 3. no track in both: every indexed file of either is placed on a track
//!    of the release, and no indexed file of either shares a release track
//!    or a recording with one of the other (files in the recycle bin are not
//!    counted);
//! 4. neither grouped by a curator;
//! 5. not kept apart by a person ("Keep them apart" on a retag pair of the
//!    two) and neither brought back out of a join by an undo;
//! 6. both hands-off (left unmanaged, taken over, or stamped after a retag
//!    by hand), or neither;
//! 7. no live work, no retag waiting to be read to its end, and no open
//!    retag pair on either;
//! 8. no album-level edit from the tag editor on either: the join would
//!    carry it onto the other copy's files, and its undo could not take
//!    it back.
//!
//! Copies the survivor cannot take are tried against each other the same
//! way, the first of them as survivor. A pair that fails waits, with
//! nothing recorded, and is tried again at the next run end. The join is
//! the retag merge's ([`merge_retagged`],
//! [`JoinCause::SameEditionCopies`]): catalog rows only, with an undo in
//! the album's history. The copy's files are locked to the survivor, so
//! later scans keep them there. No file is read or written; the survivor
//! is queued for automatic management, which moves files where the
//! folder's management moves them.

use rusqlite::{Connection, Transaction, params};
use serde::Serialize;
use utoipa::ToSchema;

use super::retag_merge::{JoinCause, MergeOutcome, live_work, merge_retagged};
use crate::scan::sqlite_store::awaits_retag;
use crate::scan::sqlite_store::retag_pairs::RetagPairReason;
use droppedneedle_kernel::db::savepoint;

/// Why another live accepted copy on the same release was kept apart by a
/// safety guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CopyJoinBlock {
    OverlappingTracks,
    UnplacedFiles,
    GroupedByHand,
    KeptApart,
    HandsOffMismatch,
    AlbumOverride,
    Busy,
}

/// What one pass of [`join_copies_for_release`] merged and kept apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CopyJoinReport {
    /// `(retired_copy_id, survivor_album_id)` pairs merged in this pass.
    pub merges: Vec<(String, String)>,
    /// `(survivor_album_id, copy_album_id, reason)` pairs kept apart.
    pub blocked: Vec<(String, String, CopyJoinBlock)>,
}

/// How [`join_copies_for_release`] affected one album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AlbumCopyJoin {
    pub survivor_album_id: String,
    pub joined_copy_count: usize,
    pub blocked: Option<CopyJoinBlock>,
}

impl AlbumCopyJoin {
    pub(crate) fn unchanged(album_id: &str) -> Self {
        Self {
            survivor_album_id: album_id.to_owned(),
            joined_copy_count: 0,
            blocked: None,
        }
    }
}

impl CopyJoinReport {
    /// Resolve the surviving album id, how many copies joined into it, and
    /// whether another live accepted copy on that release stayed apart.
    pub(crate) fn for_album(&self, album_id: &str) -> AlbumCopyJoin {
        let mut survivor = album_id.to_owned();
        while let Some((_, target)) = self.merges.iter().find(|(copy, _)| copy == &survivor) {
            survivor = target.clone();
        }
        let joined_copy_count = self
            .merges
            .iter()
            .filter(|(_, target)| target == &survivor)
            .count();
        let blocked = self
            .blocked
            .iter()
            .find(|(a, b, _)| a == &survivor || b == &survivor || a == album_id || b == album_id)
            .map(|(_, _, reason)| *reason);
        AlbumCopyJoin {
            survivor_album_id: survivor,
            joined_copy_count,
            blocked,
        }
    }
}

/// Join every pair of copies of `release` the rule above allows, in a
/// savepoint of the caller's transaction. A store error rolls the release
/// back with one warning and leaves the caller's work to commit; the next
/// run end tries again. A run stopped by its progress handler is answered
/// as an error so the pass stops.
pub(crate) fn join_copies_for_release(
    tx: &Transaction<'_>,
    release: &str,
    now: f64,
) -> rusqlite::Result<CopyJoinReport> {
    let release = release.trim().to_ascii_lowercase();
    if release.is_empty() {
        return Ok(CopyJoinReport::default());
    }
    let copies = match crate::identity::split_copies_for_release(tx, &release) {
        Ok(copies) => copies,
        Err(error) if crate::scan::sqlite_store::is_interrupted(&error) => return Err(error),
        Err(error) => {
            tracing::warn!(
                %error,
                release,
                "copies of one edition could not be listed; the next run end tries again"
            );
            return Ok(CopyJoinReport::default());
        }
    };
    if copies.len() < 2 {
        return Ok(CopyJoinReport::default());
    }
    let mut at: Option<(String, String)> = None;
    match savepoint(tx, "join_copies", || {
        pass(tx, &release, copies, now, &mut at)
    })? {
        Ok(report) => Ok(report),
        Err(error) if crate::scan::sqlite_store::is_interrupted(&error) => Err(error),
        Err(error) => {
            let (copy, survivor) = at.unwrap_or_default();
            tracing::warn!(
                %error,
                album_id = copy,
                target = survivor,
                "copies of one edition not joined; the next run end tries again"
            );
            Ok(CopyJoinReport::default())
        }
    }
}

fn pass(
    tx: &Transaction<'_>,
    release: &str,
    copies: Vec<String>,
    now: f64,
    at: &mut Option<(String, String)>,
) -> rusqlite::Result<CopyJoinReport> {
    // Each round takes the first copy left as survivor; the copies it
    // refused are tried against each other in the next, in the same order.
    // A round removes its survivor, so a release with n copies takes at
    // most n rounds.
    let mut report = CopyJoinReport::default();
    let mut left = copies;
    while let Some((survivor, others)) = left.split_first() {
        let mut refused = Vec::new();
        for copy in others {
            *at = Some((copy.clone(), survivor.clone()));
            if let Some(block) = joinable(tx, survivor, copy, release, now)? {
                report.blocked.push((survivor.clone(), copy.clone(), block));
                refused.push(copy.clone());
                continue;
            }
            match merge_retagged(tx, copy, survivor, None, now, JoinCause::SameEditionCopies)? {
                MergeOutcome::Merged { .. } => {
                    crate::management::automatic::queue(tx, survivor, now)?;
                    report.merges.push((copy.clone(), survivor.clone()));
                    tracing::info!(
                        album_id = %copy,
                        target = %survivor,
                        "copy of one edition joined into the album that kept the edition"
                    );
                }
                MergeOutcome::Refused { reason, error } => {
                    tracing::info!(
                        album_id = %copy,
                        target = %survivor,
                        ?reason,
                        error = error.map(|error| error.to_string()),
                        "copy of one edition not joined; the next run end tries again"
                    );
                    if matches!(
                        reason,
                        RetagPairReason::LiveWork | RetagPairReason::StoreError
                    ) {
                        report
                            .blocked
                            .push((survivor.clone(), copy.clone(), CopyJoinBlock::Busy));
                    }
                    refused.push(copy.clone());
                }
            }
        }
        left = refused;
    }
    Ok(report)
}

/// Whether `copy` may join `survivor` on `release` now: rules 3 to 8.
/// Rules 1 and 2 are the read that paired them. Returns `None` when
/// joinable, else the first guard that kept them apart.
fn joinable(
    conn: &Connection,
    survivor: &str,
    copy: &str,
    release: &str,
    now: f64,
) -> rusqlite::Result<Option<CopyJoinBlock>> {
    // Check shared tracks/recordings before unplaced files so overlapping
    // copies that also carry extra files report OverlappingTracks.
    if crate::identity::copies_share(conn, survivor, copy)? {
        return Ok(Some(CopyJoinBlock::OverlappingTracks));
    }
    for album in [survivor, copy] {
        if crate::identity::has_unplaced_file(conn, album, release)? {
            return Ok(Some(CopyJoinBlock::UnplacedFiles));
        }
    }
    let kept_apart: bool = conn
        .prepare_cached(crate::corrections::sql::PAIR_KEPT_APART.text())?
        .query_row(params![survivor, copy], |row| row.get(0))?;
    if kept_apart {
        return Ok(Some(CopyJoinBlock::KeptApart));
    }
    let asks = |sql: &str, album: &str| -> rusqlite::Result<bool> {
        conn.prepare_cached(sql)?
            .query_row(params![album], |row| row.get(0))
    };
    for album in [survivor, copy] {
        if asks(crate::corrections::sql::GROUPED_BY_HAND.text(), album)? {
            return Ok(Some(CopyJoinBlock::GroupedByHand));
        }
        if crate::identity::fold_undone(conn, album)? {
            return Ok(Some(CopyJoinBlock::KeptApart));
        }
        if live_work(conn, album, now)?
            || awaits_retag(conn, album)?
            || asks(crate::corrections::sql::IN_OPEN_RETAG_PAIR.text(), album)?
        {
            return Ok(Some(CopyJoinBlock::Busy));
        }
        if asks(crate::corrections::sql::ALBUM_HAS_OVERRIDE.text(), album)? {
            return Ok(Some(CopyJoinBlock::AlbumOverride));
        }
    }
    let hands_off = crate::corrections::sql::ALBUM_HANDS_OFF.text();
    if asks(hands_off, survivor)? != asks(hands_off, copy)? {
        return Ok(Some(CopyJoinBlock::HandsOffMismatch));
    }
    Ok(None)
}
