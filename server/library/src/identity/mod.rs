//! Album and track identity: who decided an album's MusicBrainz match, and
//! the commands that write it.
//!
//! An album's match is its row in `local_album_external_identities`; its
//! files' matches are rows in `local_track_external_identities`. Beside
//! them sit the album's match state (`library_album_match_state`) and its
//! two undo rows (`library_automatic_edition_undo`,
//! `library_edition_choice_undo`). The commands here take the caller's
//! transaction and move the catalog revision when they change a row; the
//! import's seal runs in the publisher's commit, which moves it already.
//!
//! Who decided is a [`DecisionSource`]. A row identification wrote, or one
//! whose ids the files' tags carried, stays revisable: a later automatic
//! pass may replace it, and new evidence that contradicts it takes it
//! away. A person's choice, and one carried over from v2, is never touched
//! by automatic work, with one exception that can be undone: the catalog
//! repair that folds the stray half of an album a v2 import split in two
//! ([`fold_legacy`], [`undo_fold`]). The join of two copies of one
//! edition at a scan's end drops the joined copy's match the same way and
//! keeps it for its undo ([`record_copy`], [`undo_copy_join`]).
//!
//! Only this module writes these tables; a source gate holds it.
//!
//! Beside the five tables the module also writes what only means something
//! with a match: the queued placement of an album's files
//! (`library_edition_remap_queue`), the active custom edition and its
//! manifests, and the records of files matched by hand. A file's record
//! ends when anything but an undo replaces or clears the file's row, and
//! the edition undo brings it back with the row.

/// The album, a column holding its id, holds a guess its files' tags
/// contradict (flagged `NAMED_GROUP_DIFFERS`): its row names no copy of the
/// group it guessed.
#[macro_export]
macro_rules! named_group_guess {
    ($album_id:literal) => {
        $crate::identity::match_flag_reason!($album_id, "NAMED_GROUP_DIFFERS")
    };
}

/// The album's last identification found its files' own ids ruling out
/// every release MusicBrainz offered (`CONFLICTING_TRACK_EVIDENCE`): the
/// albums whose files' ISRCs the scan reads again.
#[macro_export]
macro_rules! stuck_on_ids {
    ($album_id:literal) => {
        $crate::identity::match_flag_reason!($album_id, "CONFLICTING_TRACK_EVIDENCE")
    };
}

/// The album, a column holding its id, is pinned to an edition that fits no
/// file on it (`CHOSEN_EDITION_FITS_NO_FILE`).
#[macro_export]
macro_rules! chosen_edition_unfitted {
    ($album_id:literal) => {
        $crate::identity::match_flag_reason!($album_id, "CHOSEN_EDITION_FITS_NO_FILE")
    };
}

pub use sql::match_flag_reason;

mod automatic;
mod copies;
mod custom;
mod fold;
pub(crate) mod follow;
mod import;
mod moves;
mod person;
pub mod reads;
mod release;
pub mod remap;
pub(crate) mod sql;
mod undo;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::catalog_revision::raise_catalog;

pub(crate) use automatic::write_match_flag;
pub use automatic::{
    Accepted, AutomaticOutcome, CARRIED_EDITION_FOUND, DeclinePolicy, Expected, Inputs, Placed,
    accept_automatic, fill_carried_edition, retract, seal_automatic,
};
pub use copies::{
    COPIES_JOIN_UNDONE_REASON, COPIES_JOINED_REASON, JoinedCopy, ReleaseCopy, SiblingCopy,
    copy_join_undoable, copy_on_release, undo_copy_join,
};
pub(crate) use copies::{
    copies_share, has_unplaced_file, record_copy, sibling_copies_for_groups,
    split_copies_for_release, split_releases,
};
pub use custom::{Custom, custom_edition};
pub(crate) use fold::fold_legacy;
pub use fold::{
    AlbumCredit, FOLD_REASON, FoldUndo, Folded, TakeoverMark, fold_undoable, fold_undone, undo_fold,
};
pub use import::{ImportedFile, adopt_import, import_album};
pub(crate) use import::{adopt_import_retargeting, save_album, save_track};
pub(crate) use moves::{
    Link, LinkedTrack, Spot, apply_decline_to_edition, clear_chosen_flag, link, move_edition,
    place_scanned, release_track, settle_tracks,
};
pub use person::{
    Approved, Chosen, Matched, Offer, Removal, approve, choose, confirm, hand_back, hand_match,
    leave_unmanaged, place, remove, unmatch,
};
pub(crate) use person::{TrackRow, drop_edition, upsert_track_identity};
pub(crate) use person::{choose_retargeting, hand_match_retargeting};
pub use release::ReleaseIdentity;
pub use sql::{asked_groups, owns_group_exists};
pub use undo::{AutomaticUndo, AutomaticUndone, undo, undo_automatic, undo_lifts_exclusion};
pub(crate) use undo::{forget_automatic_undo, forget_choice_undo};

/// Why a person's identity command wrote nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The album has no indexed file.
    AlbumNotFound,
    /// The edition has a track for none of the album's files.
    EditionFitsNoFile,
    /// The album has no match naming a release to confirm.
    NoMatchToConfirm,
    /// The album's match is not an unconfirmed best guess.
    NothingToConfirm,
    /// The album has no edition change to take back.
    NoEditionChoice,
    /// The album's identity changed since its last edition change.
    EditionChoiceStale,
    /// The album has no automatic edition to undo.
    NoAutomaticEdition,
    /// The album changed since its automatic edition.
    AutomaticUndoStale,
    /// The album's identity is not at the revision the person saw.
    EditionChanged,
    /// The custom edition's release belongs to another release group.
    CustomEditionGroupConflict,
    /// The files lack an album title or an album artist.
    CustomEditionNamesMissing,
    /// The album artist's match names another artist.
    CustomEditionArtistConflict,
    /// The files lack a unique disc and track number of their own.
    CustomEditionPositions,
}

/// A person's identity command failed: the store failed, or the command
/// refused and wrote nothing.
#[derive(Debug)]
pub enum IdentityError {
    Db(rusqlite::Error),
    Refused(Refusal),
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(error) => write!(f, "{error}"),
            Self::Refused(refusal) => write!(f, "refused: {refusal:?}"),
        }
    }
}

impl std::error::Error for IdentityError {}

impl From<rusqlite::Error> for IdentityError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error)
    }
}

impl From<Refusal> for IdentityError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// The provider every identity row here names.
pub(crate) const PROVIDER: &str = "musicbrainz";

/// Match-state reason left when a person explicitly takes an album's match off.
pub const DETACHED_BY_PERSON: &str = "DETACHED_BY_PERSON";
/// Match-state reason left when an admin undoes an automatic edition with no
/// earlier match to put back.
pub const AUTOMATIC_EDITION_UNDONE: &str = "AUTOMATIC_EDITION_UNDONE";

/// A person's decline, ordered by strength: an explicit detach outranks an
/// undone automatic edition awaiting review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum DeclineReason {
    AutomaticEditionUndone,
    DetachedByPerson,
}

impl DeclineReason {
    pub(crate) fn parse(code: &str) -> Option<Self> {
        match code {
            DETACHED_BY_PERSON => Some(Self::DetachedByPerson),
            AUTOMATIC_EDITION_UNDONE => Some(Self::AutomaticEditionUndone),
            _ => None,
        }
    }
}

/// Whether the album carries the flag a person's decline left.
pub(super) fn declined(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(sql::DECLINED.text())?
        .query_row(params![album_id], |row| row.get(0))
}

/// The person's decline on `album_id`, when its match-state row names one.
pub(crate) fn decline_reason(
    conn: &Connection,
    album_id: &str,
) -> rusqlite::Result<Option<DeclineReason>> {
    let reason: Option<String> = conn
        .prepare_cached(sql::DECLINE_REASON.text())?
        .query_row(params![album_id], |row| row.get(0))
        .optional()?;
    Ok(reason.as_deref().and_then(DeclineReason::parse))
}

/// Who last set an identity row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionSource {
    /// Identification chose it.
    Automatic,
    /// A person chose it.
    Manual,
    /// A person's choice carried over from v2.
    LegacyImport,
    /// v2 took it from the ids in the files' tags.
    Embedded,
}

impl DecisionSource {
    /// Every source, in the order the SQL sets list them.
    pub const ALL: [Self; 4] = [
        Self::Automatic,
        Self::Manual,
        Self::LegacyImport,
        Self::Embedded,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Manual => "manual",
            Self::LegacyImport => "legacy_import",
            Self::Embedded => "embedded",
        }
    }

    /// The source a stored value names; `None` for a value no source has.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.as_str() == raw)
    }

    /// Automatic work may replace this row, and contradicting evidence
    /// takes it away.
    pub fn is_revisable(self) -> bool {
        matches!(self, Self::Automatic | Self::Embedded)
    }

    /// A person decided it, now or in v2: nothing automatic replaces or
    /// removes it.
    pub fn is_persons_choice(self) -> bool {
        matches!(self, Self::Manual | Self::LegacyImport)
    }
}

impl FromSql for DecisionSource {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let raw = value.as_str()?;
        Self::parse(raw)
            .ok_or_else(|| FromSqlError::Other(format!("unknown decision source {raw:?}").into()))
    }
}

impl ToSql for DecisionSource {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

/// Which album row [`delete_album_row`] may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rows {
    /// Whoever decided it.
    Any,
    /// Only a revisable row; a person's stays.
    Revisable,
}

/// Delete the album's match row and both of its undo rows. The catalog
/// revision is raised to the row's revision, so a row inserted again starts
/// above every revision the album had; the undo rows still go, since they
/// name a match that is no longer there.
/// `Rows::Any` clears the undo rows whenever the album is left with no
/// match, so it also runs before another album's row is moved onto this
/// one. `Rows::Revisable` clears them only when it deleted a row: an album
/// a person took the match off keeps that change's undo. A retraction is
/// automatic work, so an undo carried through it (a hand back's) stays,
/// keyed to the album having no match. `true` when a match row went.
pub(crate) fn delete_album_row(
    tx: &Transaction<'_>,
    album_id: &str,
    rows: Rows,
) -> rusqlite::Result<bool> {
    match rows {
        Rows::Any => {
            raise_catalog(tx, reads::identity_revision(tx, album_id)?)?;
            let deleted = tx
                .prepare_cached(sql::DELETE_ALBUM_ROW.text())?
                .execute(params![album_id, PROVIDER])?;
            let matched: bool = tx
                .prepare_cached(sql::HAS_ALBUM_ROW.text())?
                .query_row(params![album_id, PROVIDER], |row| row.get(0))?;
            if !matched {
                for statement in [sql::FORGET_AUTOMATIC_UNDO, sql::FORGET_CHOICE_UNDO] {
                    tx.prepare_cached(statement.text())?
                        .execute(params![album_id])?;
                }
            }
            Ok(deleted > 0)
        }
        Rows::Revisable => {
            let revision = reads::identity_revision(tx, album_id)?;
            let deleted = tx
                .prepare_cached(sql::DELETE_REVISABLE_ALBUM_ROW.text())?
                .execute(params![album_id, PROVIDER])?;
            if deleted > 0 {
                raise_catalog(tx, revision)?;
                tx.prepare_cached(sql::FORGET_AUTOMATIC_UNDO.text())?
                    .execute(params![album_id])?;
                tx.prepare_cached(sql::FORGET_UNCARRIED_CHOICE_UNDO.text())?
                    .execute(params![album_id, revision])?;
                undo::carry_undo(tx, album_id, revision, 0)?;
            }
            Ok(deleted > 0)
        }
    }
}

/// Delete identity and custom-edition rows owned by forgotten albums and
/// tracks (`album_ids_json`, `track_ids_json`), raise the catalog revision
/// above their match revisions, and detach any surviving identity rows from
/// the forgotten identification attempts (`attempt_ids_json`).
pub(crate) fn forget_albums(
    tx: &Transaction<'_>,
    album_ids_json: &str,
    track_ids_json: &str,
    attempt_ids_json: &str,
) -> rusqlite::Result<()> {
    let max_rev: i64 = tx
        .prepare_cached(sql::FORGET_MAX_ALBUM_REVISION.text())?
        .query_row(params![album_ids_json], |row| row.get(0))?;
    raise_catalog(tx, max_rev)?;
    for statement in [
        sql::FORGET_CUSTOM_EDITION_ACTIVE,
        sql::FORGET_CUSTOM_EDITION_TRACKS,
        sql::FORGET_CUSTOM_EDITION_MANIFESTS,
    ] {
        tx.prepare_cached(statement.text())?
            .execute(params![album_ids_json])?;
    }
    tx.prepare_cached(sql::FORGET_TRACK_IDENTITIES.text())?
        .execute(params![track_ids_json])?;
    tx.prepare_cached(sql::FORGET_ALBUM_IDENTITIES.text())?
        .execute(params![album_ids_json])?;
    tx.prepare_cached(sql::FORGET_DETACH_ALBUM_ATTEMPTS.text())?
        .execute(params![attempt_ids_json])?;
    tx.prepare_cached(sql::FORGET_DETACH_TRACK_ATTEMPTS.text())?
        .execute(params![attempt_ids_json])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SQL set: `('a','b')` over the sources `keep` admits, in
    /// [`DecisionSource::ALL`] order.
    fn set(keep: fn(DecisionSource) -> bool) -> String {
        let names: Vec<String> = DecisionSource::ALL
            .into_iter()
            .filter(|source| keep(*source))
            .map(|source| format!("'{}'", source.as_str()))
            .collect();
        format!("({})", names.join(","))
    }

    /// Every source is revisable or a person's choice, never both, spells
    /// back to itself, and the SQL sets list exactly each side.
    #[test]
    fn decision_sources_split_and_match_the_sql() {
        assert_eq!(sql::REVISABLE, set(DecisionSource::is_revisable));
        assert_eq!(sql::PERSONS, set(DecisionSource::is_persons_choice));
        for source in DecisionSource::ALL {
            assert_ne!(
                source.is_revisable(),
                source.is_persons_choice(),
                "{source:?}"
            );
            assert_eq!(DecisionSource::parse(source.as_str()), Some(source));
        }
        assert_eq!(DecisionSource::parse("pinned"), None);
    }

    #[test]
    fn decline_reason_orders_detach_above_undo() {
        assert!(DeclineReason::DetachedByPerson > DeclineReason::AutomaticEditionUndone);
        assert_eq!(
            DeclineReason::parse(DETACHED_BY_PERSON),
            Some(DeclineReason::DetachedByPerson)
        );
        assert_eq!(
            DeclineReason::parse(AUTOMATIC_EDITION_UNDONE),
            Some(DeclineReason::AutomaticEditionUndone)
        );
        assert_eq!(DeclineReason::parse("NO_CANDIDATES"), None);
    }
}
