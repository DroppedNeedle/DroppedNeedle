//! Joining an album retagged outside the app to the row its files sit on
//! now: across two scans, or to the album that replaced it on the same
//! edition; and joining two copies of one edition split across folders.
//! The old row is merged into the new one, which keeps its id, name and
//! work. The old id stays as an alias. No file is touched.

use rusqlite::{Connection, Transaction, params};

use super::edition::drop_edition;
use super::membership::retire;
use crate::catalog_actions::ActionKind;
use crate::catalog_actions::CatalogAction;
use crate::catalog_actions::record_action;
use crate::catalog_revision::bump_catalog;
use crate::identify::sqlite::{
    chosen_matches_differ, match_chosen, merge_moves_match, offer_album, release_chosen,
    settle_merged_match,
};
use crate::identity::follow::merge_carried_decline;
use crate::management::automatic;
use crate::scan::sqlite_store::retag_pairs::RetagPairReason;
use droppedneedle_kernel::db::savepoint;

/// Why two rows are joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JoinCause {
    /// The files left the old row in an earlier scan and sit on the new
    /// one, or a person joined a pair. The new row is offered for
    /// identification.
    AcrossScans,
    /// The new row's files replaced the old row's on the same edition
    /// ([`join_replaced`](super::release_join::join_replaced)). The new row
    /// was identified for these files already and is not offered again.
    SameRelease,
    /// Two copies on one accepted release with no track in common
    /// ([`join_copies`](super::copy_join::join_copies)). The joined copy's
    /// match and its files' matches are kept for its undo, and nothing is
    /// offered for identification.
    SameEditionCopies,
    /// The new row's files replaced the old row's on a different accepted
    /// edition in the same release group
    /// ([`join_group`](super::same_group_join::join_group)). Preserves the
    /// earlier `created_at` on `new`, and does not re-offer `new`.
    SameGroup,
}

impl JoinCause {
    /// Reason code of the audit action the merge records.
    fn reason(self) -> &'static str {
        match self {
            Self::AcrossScans => "RETAG_JOINED_ACROSS_SCANS",
            Self::SameRelease => "RETAG_JOINED_SAME_RELEASE",
            Self::SameEditionCopies => crate::identity::COPIES_JOINED_REASON,
            Self::SameGroup => "RETAG_JOINED_SAME_GROUP",
        }
    }
}

/// What became of a merge.
#[derive(Debug)]
pub(crate) enum MergeOutcome {
    /// The old row is retired into the new one.
    Merged {
        /// The new row was offered for identification.
        offered: bool,
    },
    /// Both rows are as they were.
    Refused {
        reason: RetagPairReason,
        /// The store's error, for a refusal on one.
        error: Option<rusqlite::Error>,
    },
}

/// Merge `old` into `new`, in a savepoint of the caller's transaction.
///
/// Refused, with both rows left as they are, when the two rows hold
/// different chosen matches, when the old row holds a custom edition, when
/// a draft or a plan of a live job is open on the old row (or on the new
/// row, when the merge would change or drop its match), and on a store
/// error.
///
/// Otherwise, in order:
/// - the match is settled ([`settle_merged_match`]): a person's match is
///   never replaced or dropped except by an equal one, and a person's
///   decline on the old row follows the files, dropping an automatic
///   match on the new row;
/// - what was made for the old row's match is cleared from it, with its
///   place in the automatic management queue;
/// - the track rows left on the old row (missing or excluded files) move
///   to the new one; a joined copy's files, all of them, are locked to it;
///   when an indexed file moves onto the new row, its edition undos (the
///   person's choice and the automatic edition) go, as they know nothing
///   of it;
/// - the old row's "leave unmanaged" goes first when the new row holds a
///   person's match of its own; otherwise it is carried, like the rest
///   [`retire`] carries (the alias, favorites, plays, the taken-over mark,
///   album overrides the new row has none of);
/// - playlist entries naming the old row name the new one;
/// - for a join of two copies, what the old row's undo needs is read
///   first and kept in the audit action ([`crate::identity::record_copy`]);
/// - when the old row's match was a release someone chose, the new row
///   holds no match a person chose and the app has no record of any file
///   now on it, the new row is stamped so automatic management leaves it
///   unmanaged ([`automatic::stamp_retag_followed`]): the old edition must
///   not be written over a retag done by hand. A match a person chose on
///   the new row, equal or not, was chosen for the retagged files. Two
///   copies joined are not a retag and are never stamped;
/// - an audit action with the reason `cause` gives, the catalog revision,
///   and, for a join across scans, the offer for identification where the
///   files are managed automatically.
///
/// `actor` is the person who asked, recorded on the audit action; `None`
/// is the app.
pub(crate) fn merge_retagged(
    tx: &Transaction<'_>,
    old: &str,
    new: &str,
    actor: Option<&str>,
    now: f64,
    cause: JoinCause,
) -> rusqlite::Result<MergeOutcome> {
    let refused = |reason| {
        Ok(MergeOutcome::Refused {
            reason,
            error: None,
        })
    };
    let chosen_release = release_chosen(tx, old)?;
    if chosen_matches_differ(tx, old, new)? || (cause == JoinCause::SameGroup && chosen_release) {
        return refused(RetagPairReason::ChosenMatchesDiffer);
    }
    let custom: bool = tx
        .prepare_cached(crate::corrections::sql::ALBUM_HAS_CUSTOM_EDITION.text())?
        .query_row(params![old], |row| row.get(0))?;
    if custom {
        return refused(RetagPairReason::CustomEdition);
    }
    let carried = merge_carried_decline(tx, old, new)?;
    let dropped = carried
        .as_ref()
        .and_then(|carried| carried.dropped.as_ref());
    let dst_standing_changes = merge_moves_match(tx, old, new)? || carried.is_some();
    if live_work(tx, old, now)? || (dst_standing_changes && live_work(tx, new, now)?) {
        return refused(RetagPairReason::LiveWork);
    }
    let new_chosen = match_chosen(tx, new)?;
    let merged = savepoint(tx, "merge_album", || {
        let kept = match cause {
            JoinCause::SameEditionCopies => Some(crate::identity::record_copy(tx, old, new)?),
            JoinCause::AcrossScans | JoinCause::SameRelease | JoinCause::SameGroup => None,
        };
        settle_merged_match(tx, old, new, now)?;
        drop_edition(tx, old)?;
        tx.prepare_cached(crate::corrections::sql::DROP_AUTOMATIC_QUEUE_ROW.text())?
            .execute(params![old])?;
        // A joined copy's files sit in another folder than the album's
        // own, which a later scan would file apart again: they are locked
        // to it, as an import's joined files are.
        if kept.is_some() {
            tx.prepare_cached(crate::corrections::sql::LOCK_ALBUM_FILES.text())?
                .execute(params![old])?;
        }
        let joins_files = !crate::identity::reads::indexed_track_ids(tx, old)?.is_empty();
        tx.prepare_cached(crate::corrections::sql::MOVE_ALBUM_TRACKS.text())?
            .execute(params![old, new])?;
        if joins_files {
            crate::identity::forget_choice_undo(tx, new)?;
            crate::identity::forget_automatic_undo(tx, new)?;
        }
        if new_chosen {
            tx.prepare_cached(crate::corrections::sql::DROP_EXCLUSION.text())?
                .execute(params![old])?;
        }
        retire(tx, old, new, now)?;
        if cause == JoinCause::SameGroup {
            tx.prepare_cached(crate::corrections::sql::PRESERVE_EARLIER_CREATED_AT.text())?
                .execute(params![old, new])?;
        }
        let stamped = kept.is_none()
            && chosen_release
            && !new_chosen
            && !album_has_record(tx, new)?
            && automatic::stamp_retag_followed(tx, new, now)?;
        record_action(
            tx,
            CatalogAction {
                actor: actor.unwrap_or("system"),
                kind: ActionKind::MergeAlbum,
                album_id: new,
                job_id: None,
                before: match &kept {
                    Some(kept) => serde_json::to_value(kept).map_err(|error| {
                        rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                    })?,
                    None => serde_json::json!({ "retired_album_id": old }),
                },
                after: serde_json::json!({
                    "kind": if kept.is_some() {
                        "join_same_edition_copies"
                    } else {
                        "join_retagged_album"
                    },
                    "surviving_album_id": new,
                    "retired_album_ids": [old],
                    "stamped_unmanaged": stamped,
                    "decline_carried": carried.is_some(),
                    "dropped_match": dropped,
                    "filesystem_writes": 0,
                }),
                reason: cause.reason(),
            },
            now,
        )?;
        bump_catalog(tx)?;
        // The join retires an album the identification queue or review
        // list may name, so open identification views read again.
        crate::identify::queue::bump_identification_stream(tx)?;
        if matches!(
            cause,
            JoinCause::SameRelease | JoinCause::SameEditionCopies | JoinCause::SameGroup
        ) {
            return Ok(MergeOutcome::Merged { offered: false });
        }
        let automatic: bool = tx
            .prepare_cached(crate::corrections::sql::ALBUM_IS_AUTOMATIC.text())?
            .query_row(params![new], |row| row.get(0))?;
        let offered = automatic && offer_album(tx, new, (now * 1000.0) as i64)?;
        Ok(MergeOutcome::Merged { offered })
    })?;
    match merged {
        Ok(outcome) => Ok(outcome),
        Err(error) if crate::scan::sqlite_store::is_interrupted(&error) => Err(error),
        Err(error) => Ok(MergeOutcome::Refused {
            reason: RetagPairReason::StoreError,
            error: Some(error),
        }),
    }
}

/// Work a person or a job is doing on the album: an open draft, or a plan
/// item of a job that is queued, running, paused, or ready and not past
/// its expiry. An album field override is not.
pub(crate) fn live_work(conn: &Connection, album_id: &str, now: f64) -> rusqlite::Result<bool> {
    conn.prepare_cached(crate::corrections::sql::LIVE_WORK_ON_ALBUM.text())?
        .query_row(params![album_id, crate::clock::ms(now)], |row| row.get(0))
}

/// Whether the app has a record of the bytes of any file on the album,
/// whatever its availability: one it wrote, or one v2 wrote.
pub(crate) fn album_has_record(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(crate::corrections::sql::ALBUM_HAS_RECORD.text())?
        .query_row(params![album_id], |row| row.get(0))
}
