//! Direct library edits an admin (or a curator, for single tracks) asks
//! for: remove an album or a track, rescan one album's folders, and let
//! management touch an album again after it was excluded.
//!
//! Removing never deletes audio. Without `delete_files` the tracks only
//! leave the catalog (marked missing, rows and references kept).
//! With it, the removal goes through the publisher as one bundle
//! (`publish::remove`): each file is set aside under the journal, the
//! catalog marks the tracks missing in one commit, and only then does each
//! file move into its own `<stamp>-<id>` recycle bin entry, so equal names
//! never collide. A removal that stops before its commit puts every file
//! back; one that stops after it finishes on restart. This module decides
//! what to remove and never moves a file itself. The bin is Library
//! Management's `recycle_bin_path` (the one upgrades use, pruned on the
//! same retention window) when it overlaps no library or download folder,
//! else `.recycle` at the top of the file's library root, which the
//! scanner skips and which keeps the move a rename on the same filesystem.
//!
//! Every refusal carries one [`Reason`]: a stable code, a plain sentence
//! and what to do next. All functions here block; callers run them off
//! the async workers.

pub mod forget;
pub mod recycle_bin;
pub(crate) mod sql;

pub use forget::ForgottenAlbum;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::jobs::queue::JobError;
use rusqlite::{OptionalExtension, Transaction, params};

use crate::catalog_actions::ActionKind;
use crate::catalog_revision::bump_catalog;
use crate::holdings;
use crate::management::takeover;
use crate::publish::PublishError;
use crate::publish::bin::{BinsUnknown, fresh_entry, serving};
use crate::publish::paths::Root;
use crate::publish::planner::UndoRecord;
pub use crate::publish::planner::{ALBUM_REMOVED, AlbumRemoved, AlbumRemovedJob};
use crate::publish::put_back::Refusal as PutBackRefusal;
pub use crate::publish::put_back::{Listed as AlbumRemoval, RemovalKind};
use crate::publish::remove::{self, Guard, Refusal, Target};
use crate::publish::session::{RemovalDone, RemovalEntry};
use crate::reasons::Reason;
use crate::scan::coordinator::ScanRequestError;
use crate::scan::models::{ScanKind, ScanRequest, ScanRequestResult, ScanScope, ScanTrigger};
use crate::scan::roots::RootRegistry;
use crate::wiring::LibrarySetup;

/// Most hops followed through merged (retired) albums.
const MAX_RETIRED_HOPS: usize = 8;

const fn reason(code: &'static str, message: &'static str, action: &'static str) -> Reason {
    Reason {
        code,
        message,
        action,
    }
}

pub const ALBUM_NOT_FOUND: Reason = reason(
    "ALBUM_NOT_FOUND",
    "This album is not in the library.",
    "Rescan the library, then open the album again.",
);
pub const TRACK_NOT_FOUND: Reason = reason(
    "TRACK_NOT_FOUND",
    "This track is not in the library any more.",
    "Refresh the album page; it may already have been removed.",
);
pub const ALBUM_HAS_NO_FILES: Reason = reason(
    "ALBUM_HAS_NO_FILES",
    "None of this album's files are in the library, so there is nothing to rescan.",
    "Run a full library scan to pick the files up again.",
);
pub const FILE_OUTSIDE_ROOT: Reason = reason(
    "FILE_OUTSIDE_ROOT",
    "A file of this album is not inside a configured library folder, so it was left alone.",
    "Check the library folders under Settings > Library, then rescan.",
);
pub const LIBRARY_FOLDER_MISSING: Reason = reason(
    "LIBRARY_FOLDER_MISSING",
    "The library folder isn't there, so nothing was removed.",
    "Check that its drive or share is mounted, then try again.",
);
pub const LIBRARY_FOLDER_LEFT_OUT: Reason = reason(
    "LIBRARY_FOLDER_LEFT_OUT",
    "This library folder links into another library folder, so it takes no file changes.",
    "Point the library folder at its own folder under Settings > Library.",
);
pub const RECYCLE_FAILED: Reason = reason(
    "RECYCLE_FAILED",
    "A file could not be moved into the recycle bin, so nothing was removed.",
    "Check that the server can write to the library folder and the recycle bin, then try again.",
);
pub const RESTORE_FAILED: Reason = reason(
    "RESTORE_FAILED",
    "A file could not be moved into the recycle bin, and another could not be put back. It is kept under a hidden name beside where it was.",
    "Look for a hidden .droppedneedle-management file in the album's folder, move it back by hand, then rescan.",
);
pub const REMOVAL_CHANGED: Reason = reason(
    "REMOVAL_CHANGED",
    "A file or its track changed while it was being removed, so nothing was removed.",
    "Reload the page and try again.",
);
pub const FILE_NOT_LINKABLE: Reason = reason(
    "FILE_NOT_LINKABLE",
    "A file could not be moved safely, so nothing was removed: the server can't link it to keep a way back.",
    "Check the file's owner and permissions, or that its disk supports hard links, then try again.",
);
pub const NO_RECYCLE_BIN: Reason = reason(
    "NO_RECYCLE_BIN",
    "This library folder has no usable recycle bin, so nothing was removed: its .recycle links somewhere it may not.",
    "Make .recycle a plain folder, or set a recycle bin in Library Management.",
);
/// The code of every refusal while no recycle bin is known.
pub const RECYCLE_BIN_UNKNOWN: &str = "RECYCLE_BIN_UNKNOWN";

/// What was being done when no recycle bin was known, for its wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinUse {
    /// Removing files into the bin.
    Removal,
    /// Putting removed files back from the bin.
    PutBack,
    /// Applying a change by hand.
    Change,
    /// An incoming file waiting to replace a library copy.
    Wait,
    /// A management job, which goes back to the queue by itself.
    Run,
}

/// The wordings, in [`BinUse`] order, for one cause.
macro_rules! bin_reasons {
    ($lead:literal, $fix:literal) => {
        [
            reason(
                RECYCLE_BIN_UNKNOWN,
                concat!($lead, ", so nothing was removed."),
                concat!($fix, ", then try again."),
            ),
            reason(
                RECYCLE_BIN_UNKNOWN,
                concat!($lead, ", so nothing was put back."),
                concat!($fix, ", then try again."),
            ),
            reason(
                RECYCLE_BIN_UNKNOWN,
                concat!($lead, ", so nothing was changed."),
                concat!($fix, ", then try again."),
            ),
            reason(
                RECYCLE_BIN_UNKNOWN,
                concat!($lead, ", so this file waits."),
                concat!($fix, ". It goes ahead by itself."),
            ),
            reason(
                RECYCLE_BIN_UNKNOWN,
                concat!($lead, ", so this run waits."),
                concat!($fix, ". It carries on by itself."),
            ),
        ]
    };
}

const SETTINGS_UNREAD: [Reason; 5] = bin_reasons!(
    "No recycle bin is known while the Library Management settings can't be read",
    "Open the Automation tab of Library Management and save it"
);
const DOWNLOADS_UNREAD: [Reason; 5] = bin_reasons!(
    "No recycle bin is known while the slskd, SABnzbd or download plugin settings can't be read",
    "Open those settings and save them again"
);
const BIN_UNREACHABLE: [Reason; 5] = bin_reasons!(
    "The recycle bin folder can't be reached",
    "Check that its drive or share is mounted and the server can open it"
);
const BIN_UNMARKED: [Reason; 5] = bin_reasons!(
    "DroppedNeedle can't tell the recycle bin folder is the one used before",
    "If its share isn't mounted, mount it (and restart DroppedNeedle if it started while the share was down); otherwise choose Use this folder under Library Management"
);

/// The saved recycle bin path is not the one an admin chose to use.
pub const BIN_PATH_CHANGED: Reason = reason(
    "STALE_REVISION",
    "The recycle bin path changed, so nothing was marked.",
    "Reload the page and try again.",
);
/// The saved settings would not use the folder an admin chose as the bin.
pub const BIN_NOT_USED: Reason = reason(
    RECYCLE_BIN_UNKNOWN,
    "The saved recycle bin folder can't be used right now, so nothing was marked.",
    "Check the recycle bin warning under Library Management.",
);
/// The marker could not be made in the folder an admin chose as the bin.
pub const BIN_UNWRITABLE: Reason = reason(
    RECYCLE_BIN_UNKNOWN,
    "The recycle bin folder can't be written to, so nothing was marked.",
    "Check that the server can write to it, then try again.",
);

/// What a person reads while no recycle bin is known because `cause`,
/// worded for what was being done.
pub fn bins_unknown(cause: BinsUnknown, during: BinUse) -> Reason {
    tracing::debug!(%cause, "no recycle bin is known");
    let wordings = match cause {
        BinsUnknown::SettingsUnread => &SETTINGS_UNREAD,
        BinsUnknown::DownloadsUnread => &DOWNLOADS_UNREAD,
        BinsUnknown::Unreachable => &BIN_UNREACHABLE,
        BinsUnknown::Unmarked => &BIN_UNMARKED,
    };
    wordings[during as usize]
}
pub const LIBRARY_BUSY: Reason = reason(
    "LIBRARY_BUSY",
    "A scan or a management run is working in this library folder right now.",
    "Wait for it to finish, then try again.",
);
pub const STALE_EXCLUSION: Reason = reason(
    "STALE_REVISION",
    "The album's management exclusion changed before it could be removed.",
    "Reload the album page and try again.",
);
pub const OTHERS_HAVE_IT: Reason = reason(
    "OTHERS_HAVE_IT",
    "Someone else has this music in their library, so nothing was removed.",
    "Take it out of your own library instead. An admin can remove it for everyone.",
);
pub const STALE_ALBUM_REMOVAL: Reason = reason(
    "STALE_REVISION",
    "This album changed after you opened it, so nothing was removed.",
    "Check the album, then remove it again.",
);
pub const STALE_TRACK_REMOVAL: Reason = reason(
    "STALE_REVISION",
    "This track changed after you opened it, so nothing was removed.",
    "Check the album page, then remove it again.",
);
pub const SCAN_REFUSED: Reason = reason(
    "SCAN_REFUSED",
    "The library folders changed while the rescan was being set up.",
    "Reload the album page and try again.",
);
macro_rules! library_off_message {
    () => {
        "The local library is switched off, so no files can be changed."
    };
}
macro_rules! library_off_action {
    () => {
        "Turn it on under Settings > Library."
    };
}

/// The library-wide switch is off. Its code is the `CONFLICT` a scan and
/// Library Management answer with while the library is off.
pub const LIBRARY_DISABLED: Reason = reason(
    "CONFLICT",
    "The local library is switched off, so nothing can be rescanned.",
    "Turn the library on under Settings > Library, then try again.",
);
/// A file change refused while the library-wide switch is off, in the
/// words Library Management uses.
pub const LIBRARY_OFF: Reason = reason("CONFLICT", library_off_message!(), library_off_action!());
/// [`LIBRARY_OFF`] as one text, for answers that carry no action.
pub const LIBRARY_OFF_TEXT: &str = concat!(library_off_message!(), " ", library_off_action!());

pub const HAND_BACK_UNREADABLE: Reason = reason(
    "HAND_BACK_UNREADABLE",
    "The album's files could not be read, so it was not handed back and stays unmanaged.",
    "Check that the library folder is mounted and readable, then try again.",
);

pub const NOTHING_TO_RESTORE: Reason = reason(
    "NOTHING_TO_RESTORE",
    "This removal was already put back, or its files have left the recycle bin.",
    "The album page shows what can still be put back.",
);
pub const RESTORE_PATH_OCCUPIED: Reason = reason(
    "RESTORE_PATH_OCCUPIED",
    "Another file now sits where a removed file was, so nothing was put back.",
    "Move or rename the file that is in the way, then put the files back again. The removed files are still in the recycle bin.",
);
pub const RESTORE_CHANGED: Reason = reason(
    "RESTORE_CHANGED",
    "A removed file or its track changed while it was being put back, so nothing was put back.",
    "Reload the page and try again.",
);
pub const RECYCLED_FILES_GONE: Reason = reason(
    "RECYCLED_FILES_GONE",
    "None of the removed files are in the recycle bin as they were, so nothing was put back.",
    "If you moved them back by hand, rescan the album.",
);
pub const RESTORE_FOLDER_EXCLUDED: Reason = reason(
    "RESTORE_FOLDER_EXCLUDED",
    "The folder these files came from is now excluded from the library, so nothing was put back.",
    "Include the folder again under Settings > Library, or move the files back by hand.",
);
pub const RESTORE_TRACK_ELSEWHERE: Reason = reason(
    "RESTORE_TRACK_ELSEWHERE",
    "A removed file's track is listed somewhere else in the library now, so nothing was put back.",
    "Remove that copy of the track first, or move the files back by hand.",
);
pub const RESTORE_NEEDS_ATTENTION: Reason = reason(
    "RESTORE_NEEDS_ATTENTION",
    "The removal of these files needs an admin's look first, so nothing was put back.",
    "Settle it under \"Some file writes need you\" on the Library Management page, then try again.",
);
pub const RESTORE_REMOVAL_UNDONE: Reason = reason(
    "RESTORE_REMOVAL_UNDONE",
    "A file's removal was undone part way, so it has no copy to put back.",
    "Rescan the album. If a file is still missing, move it back from the recycle bin by hand.",
);
pub const RECYCLED_COPY_UNREADABLE: Reason = reason(
    "RECYCLED_COPY_UNREADABLE",
    "A removed file's copy in the recycle bin can't be read, so nothing was put back.",
    "Check that the server can read the recycle bin, then try again.",
);
pub const PUT_BACK_FAILED: Reason = reason(
    "PUT_BACK_FAILED",
    "The files could not be put back. They are still in the recycle bin.",
    "Check that the server can write to the library folder, then try again.",
);

/// What a person is about to remove from the server.
#[derive(Debug, Clone, Copy)]
pub enum Doomed<'a> {
    /// A live album, by its local id.
    Album(&'a str),
    /// Single songs.
    Tracks(&'a [String]),
}

/// Why a mutation did not happen.
#[derive(Debug)]
pub enum MutationError {
    /// The album or track is unknown.
    NotFound(Reason),
    /// The request cannot run against the current state.
    Conflict(Reason),
    /// A file move failed; nothing in the catalog changed.
    Files(Reason),
    /// A store fault (logged by the handler).
    Store(String),
    /// The database was too busy to answer, or is shutting down; the
    /// cause is for the log.
    Busy(String),
}

impl std::fmt::Display for MutationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(reason) | Self::Conflict(reason) | Self::Files(reason) => {
                write!(f, "{}: {}", reason.code, reason.message)
            }
            Self::Store(cause) | Self::Busy(cause) => write!(f, "{cause}"),
        }
    }
}

impl From<droppedneedle_kernel::db::DbError> for MutationError {
    fn from(error: droppedneedle_kernel::db::DbError) -> Self {
        use droppedneedle_kernel::db::DbError;
        match error {
            DbError::Busy { .. } | DbError::LaneClosed => Self::Busy(error.to_string()),
            other => Self::Store(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for MutationError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.to_string())
    }
}

/// Why a removal of an album's extra files did not happen.
#[derive(Debug)]
pub enum ExtrasError {
    /// Nothing was picked, a picked file keeps its place on the edition,
    /// or the edition plan could not be read.
    Plan(crate::jobs::models::OperationError),
    /// The removal itself was refused or failed.
    Remove(MutationError),
}

/// One album or track removal's result: the track ids that left the
/// catalog.
#[derive(Debug, Clone, Default)]
pub struct Removed {
    /// The canonical local album or the track id.
    pub id: String,
    /// Track ids now marked missing.
    pub track_ids: Vec<String>,
    /// The removed album's release group, when it was identified.
    pub release_group_mbid: Option<String>,
    /// Files moved into the recycle bin.
    pub recycled: Recycled,
    /// The removal's id, which Put back names, when a file moved.
    pub removal_id: Option<String>,
}

/// Files moved into the recycle bin, as (where it was, where it is now).
pub type Recycled = Vec<(PathBuf, PathBuf)>;

/// One track row a removal or rescan works on.
#[derive(Debug, Clone)]
struct TrackFile {
    id: String,
    album_id: String,
    root_id: String,
    relative_path: String,
}

/// Library mutations over the setup's store, roots and scan coordinator,
/// with the operations service that plans an album's edition.
#[derive(Clone)]
pub struct Mutations {
    db: droppedneedle_kernel::db::Db,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    core: crate::wiring::LibraryCore,
    coordinator: Arc<crate::wiring::ScanCoordinator>,
    jobs: droppedneedle_kernel::jobs::queue::JobQueue,
    publishing: crate::publish::session::Publishing,
    operations: crate::jobs::service::Operations,
    /// Library Management's settings: the sidecars a removal takes along.
    management: droppedneedle_kernel::runtime_config::Live<
        droppedneedle_kernel::runtime_config::sections::LibraryManagement,
    >,
}

impl Mutations {
    /// Mutations over the setup's publisher, roots and store.
    pub fn new(setup: &LibrarySetup) -> Self {
        Self {
            db: setup.db.clone(),
            clock: setup.clock.clone(),
            core: setup.core.clone(),
            coordinator: setup.coordinator.clone(),
            jobs: setup.jobs.clone(),
            publishing: setup.publishing.clone(),
            operations: crate::wiring::operations(setup),
            management: setup.settings.management.clone(),
        }
    }

    /// Remove an album from the catalog, moving its files into the
    /// recycle bin when `delete_files` is set. `album_id` is a local album
    /// id or a release-group MBID. An identified album's download and
    /// wanted clean-up is queued in the removal's own commit; `stop_wanted`
    /// stops its wanted watch, otherwise a fulfilled watch looks again.
    /// For a batch removal, which names the albums the batch caused rather
    /// than a revision anyone saw: the album as read here is what it
    /// removes, and a rename or a track that joins or leaves before its
    /// commit refuses it. It waits for a write in flight instead of
    /// answering busy.
    pub fn remove_album(
        &self,
        album_id: &str,
        delete_files: bool,
        stop_wanted: bool,
        actor: &str,
    ) -> Result<Removed, MutationError> {
        self.remove_album_with(
            album_id,
            None,
            delete_files,
            stop_wanted,
            actor,
            RemovalEntry::Wait,
        )
    }

    /// [`Self::remove_album`] for a person waiting on the answer, who names
    /// the live album row they saw and its revision: anything else is
    /// refused and nothing moves. A write in flight answers busy at once.
    pub fn remove_album_now(
        &self,
        album_id: &str,
        seen: SeenAlbum,
        delete_files: bool,
        stop_wanted: bool,
        actor: &str,
    ) -> Result<Removed, MutationError> {
        self.remove_album_with(
            album_id,
            Some(seen),
            delete_files,
            stop_wanted,
            actor,
            RemovalEntry::Now,
        )
    }

    /// Refuse removing songs from the server that someone but `actor` added
    /// to their library, unless `for_everyone`: an admin said so.
    pub fn check_others(
        &self,
        what: Doomed<'_>,
        actor: &str,
        for_everyone: bool,
    ) -> Result<(), MutationError> {
        if for_everyone {
            return Ok(());
        }
        let others = self.db.read_blocking("mutations.others_have", |conn| {
            Ok::<_, MutationError>(match what {
                Doomed::Album(album) => {
                    let songs = holdings::album_songs(conn, album)?;
                    holdings::others_have(conn, actor, &songs)?
                }
                Doomed::Tracks(songs) => holdings::others_have(conn, actor, songs)?,
            })
        })?;
        if others {
            return Err(MutationError::Conflict(OTHERS_HAVE_IT));
        }
        Ok(())
    }

    fn remove_album_with(
        &self,
        album_id: &str,
        expected: Option<SeenAlbum>,
        delete_files: bool,
        stop_wanted: bool,
        actor: &str,
        entry: RemovalEntry,
    ) -> Result<Removed, MutationError> {
        let canonical = self
            .canonical_album(album_id)?
            .ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
        // A revision belongs to one row, so an id that led to another album
        // (a merge, a release group's copy) cannot be checked by it.
        if expected.is_some() && canonical != album_id {
            return Err(MutationError::Conflict(STALE_ALBUM_REMOVAL));
        }
        let (revisions, tracks) = self.album_with_tracks(&canonical)?;
        let (revision, listing_revision) =
            revisions.ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
        let seen = expected.map(|album| Seen::Album {
            id: &canonical,
            album,
        });
        self.check_seen(seen)?;
        // The revisions read with the tracks, so the commit removes exactly
        // these: any track joining or leaving since moves the listing one.
        let guard = Guard::Album {
            album_id: canonical.clone(),
            revision,
            listing_revision,
        };
        let reason_code = if delete_files {
            "ALBUM_FILES_RECYCLED"
        } else {
            "CATALOG_REMOVAL"
        };
        let release_group_mbid = self.db.read_blocking("mutations.remove_album", |conn| {
            conn.query_row(
                crate::sql::RELEASE_GROUP_OF_ALBUM.text(),
                [&canonical],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(MutationError::from)
        })?;
        let removal = Removal {
            reason_code,
            actor,
            entry,
            expect_sha256: None,
            undo_album: Some(&canonical),
            seen,
            guard: Some(guard),
            album_removed: release_group_mbid
                .clone()
                .map(|release_group_mbid| AlbumRemoved {
                    release_group_mbid,
                    local_album_id: Some(canonical.clone()),
                    stop_wanted,
                }),
            bundle_id: None,
        };
        let done = self.remove_tracks(&tracks, delete_files, &removal)?;
        Ok(Removed {
            id: canonical,
            track_ids: done.track_ids,
            release_group_mbid,
            recycled: done.recycled,
            removal_id: done.removal_id,
        })
    }

    /// Remove one track, moving its file into the recycle bin when
    /// `delete_file` is set. A person waits on the answer, having seen the
    /// track at `expected_revision`: another revision is refused and
    /// nothing moves, and a write in flight answers busy at once.
    pub fn remove_track_now(
        &self,
        track_id: &str,
        expected_revision: i64,
        delete_file: bool,
        actor: &str,
    ) -> Result<Removed, MutationError> {
        self.remove_track_with(
            track_id,
            expected_revision,
            delete_file,
            actor,
            RemovalEntry::Now,
        )
    }

    /// Move songs `track_ids` into the recycle bin for upkeep nobody waits
    /// on: like [`Self::remove_album`], it waits for a write in flight. All
    /// of an album's songs go as the album, which also stops its wanted
    /// watch; anything else song by song. Answers how many went.
    pub fn recycle_songs(
        &self,
        album: &str,
        track_ids: &[String],
        actor: &str,
    ) -> Result<usize, MutationError> {
        let songs = self.db.read_blocking("mutations.recycle_songs", |conn| {
            Ok::<_, MutationError>(holdings::album_songs(conn, album)?)
        })?;
        if songs.iter().all(|song| track_ids.contains(song)) {
            return Ok(self.remove_album(album, true, true, actor)?.track_ids.len());
        }
        let mut gone = 0;
        for track in songs.iter().filter(|song| track_ids.contains(song)) {
            let revision = self
                .db
                .read_blocking("mutations.song_revision", |conn| {
                    conn.query_row(crate::sql::TRACK_ROW_REVISION.text(), [track], |row| {
                        row.get(0)
                    })
                    .optional()
                    .map_err(MutationError::from)
                })?
                .ok_or(MutationError::NotFound(TRACK_NOT_FOUND))?;
            gone += self
                .remove_track_with(track, revision, true, actor, RemovalEntry::Wait)?
                .track_ids
                .len();
        }
        Ok(gone)
    }

    fn remove_track_with(
        &self,
        track_id: &str,
        expected_revision: i64,
        delete_file: bool,
        actor: &str,
        entry: RemovalEntry,
    ) -> Result<Removed, MutationError> {
        let track = self.indexed_track(track_id, None)?;
        let seen = Some(Seen::Track {
            id: track_id,
            revision: expected_revision,
        });
        self.check_seen(seen)?;
        let reason_code = if delete_file {
            "FILE_RECYCLED"
        } else {
            "CATALOG_REMOVAL"
        };
        let album_id = track.album_id.clone();
        let removal = Removal {
            reason_code,
            actor,
            entry,
            expect_sha256: None,
            undo_album: Some(&album_id),
            album_removed: None,
            seen,
            guard: Some(Guard::Track {
                track_id: track_id.to_owned(),
                revision: expected_revision,
            }),
            bundle_id: None,
        };
        let done = self.remove_tracks(&[track], delete_file, &removal)?;
        Ok(Removed {
            id: track_id.to_owned(),
            track_ids: done.track_ids,
            release_group_mbid: None,
            recycled: done.recycled,
            removal_id: done.removal_id,
        })
    }

    /// Move the file a duplicate resolution sends to the recycle bin under the
    /// management worker's pre-recorded `bundle_id`, and take its track out of
    /// the catalog. The track must still be at `root_id:relative_path` and its
    /// file must still hold `sha256`, the bytes the preview read; otherwise
    /// nothing is removed.
    pub(crate) fn recycle_duplicate_bundle(
        &self,
        track_id: &str,
        (root_id, relative_path): (&str, &str),
        sha256: &str,
        actor: &str,
        bundle_id: &str,
    ) -> Result<Removed, MutationError> {
        let track = self.indexed_track(track_id, None)?;
        if track.root_id != root_id || track.relative_path != relative_path {
            return Err(MutationError::Conflict(REMOVAL_CHANGED));
        }
        let album_id = track.album_id.clone();
        let removal = Removal {
            reason_code: "FILE_RECYCLED",
            actor,
            entry: RemovalEntry::Wait,
            expect_sha256: Some(sha256),
            undo_album: Some(&album_id),
            album_removed: None,
            seen: None,
            guard: None,
            bundle_id: Some(bundle_id),
        };
        let done = self.remove_tracks(&[track], true, &removal)?;
        Ok(Removed {
            id: track_id.to_owned(),
            track_ids: done.track_ids,
            release_group_mbid: None,
            recycled: done.recycled,
            removal_id: done.removal_id,
        })
    }

    /// Whoever had song `track_id`, whose file a duplicate resolution
    /// recycled, has the copy that stayed at `root_id:relative_path`.
    pub(crate) fn holders_follow_copy(
        &self,
        track_id: &str,
        (root_id, relative_path): (&str, &str),
    ) -> Result<(), MutationError> {
        self.db
            .write_blocking(Lane::Background, "mutations.holders_follow_copy", |tx| {
                if let Some(kept) =
                    crate::management::store::lookup_track_at_path(tx, root_id, relative_path)?
                {
                    holdings::songs::follow_track(tx, track_id, &kept, true)?;
                    bump_catalog(tx)?;
                }
                Ok::<_, MutationError>(())
            })
    }

    /// Move files the album's edition has no place for, which a person
    /// picked, into the recycle bin. Refused when nothing is picked, when
    /// the album's identity moved since `expected_identity_revision` (the
    /// plan the person read), or when the album's current edition plan
    /// keeps a place for any picked file. Answers the track ids that left
    /// the catalog and the removal's id.
    pub async fn remove_extras(
        &self,
        album_id: &str,
        track_ids: Vec<String>,
        expected_identity_revision: i64,
        actor: &str,
    ) -> Result<Removed, ExtrasError> {
        use crate::edition::plan::FileFate;
        use crate::jobs::models::OperationError;
        use crate::reasons;
        if track_ids.is_empty() {
            return Err(ExtrasError::Plan(OperationError::Invalid(
                reasons::NOTHING_PICKED,
            )));
        }
        let reading = self
            .operations
            .read_edition_plan(album_id, None)
            .await
            .map_err(ExtrasError::Plan)?;
        if reading.identity_revision != expected_identity_revision {
            return Err(ExtrasError::Plan(OperationError::Conflict(
                reasons::EDITION_CHANGED,
            )));
        }
        let plan = reading.plan;
        let spare = |id: &String| {
            plan.files
                .iter()
                .any(|file| file.local_track_id == *id && file.fate != FileFate::Keep)
        };
        if !track_ids.iter().all(spare) {
            return Err(ExtrasError::Plan(OperationError::Invalid(
                reasons::FILE_KEEPS_ITS_PLACE,
            )));
        }
        let mutations = self.clone();
        let (album_id, actor) = (album_id.to_owned(), actor.to_owned());
        tokio::task::spawn_blocking(move || mutations.recycle_extras(&album_id, &track_ids, &actor))
            .await
            .map_err(|error| ExtrasError::Remove(MutationError::Store(error.to_string())))?
            .map_err(ExtrasError::Remove)
    }

    /// Move some of one album's files into the recycle bin. The undo
    /// record is written in the same commit that takes the tracks out, so
    /// [`Self::put_back`] can put them back.
    pub(crate) fn recycle_extras(
        &self,
        album_id: &str,
        track_ids: &[String],
        actor: &str,
    ) -> Result<Removed, MutationError> {
        let mut tracks = Vec::with_capacity(track_ids.len());
        for track_id in track_ids {
            tracks.push(self.indexed_track(track_id, Some(album_id))?);
        }
        let removal = Removal {
            reason_code: "EDITION_EXTRA_RECYCLED",
            actor,
            entry: RemovalEntry::Now,
            expect_sha256: None,
            undo_album: Some(album_id),
            album_removed: None,
            seen: None,
            guard: None,
            bundle_id: None,
        };
        let done = self.remove_tracks(&tracks, true, &removal)?;
        Ok(Removed {
            id: album_id.to_owned(),
            track_ids: done.track_ids,
            release_group_mbid: None,
            recycled: done.recycled,
            removal_id: done.removal_id,
        })
    }

    /// The indexed track `track_id`, on `album_id` when one is given.
    fn indexed_track(
        &self,
        track_id: &str,
        album_id: Option<&str>,
    ) -> Result<TrackFile, MutationError> {
        self.db
            .read_blocking("mutations.indexed_track", |conn| {
                conn.query_row(
                    crate::sql::INDEXED_TRACK.text(),
                    params![track_id, album_id],
                    track_row,
                )
                .optional()
                .map_err(MutationError::from)
            })?
            .ok_or(MutationError::NotFound(TRACK_NOT_FOUND))
    }

    /// The removals of an album (a local album id or a release-group MBID)
    /// whose files can still be put back, newest first.
    pub fn album_removals(&self, album_id: &str) -> Result<Vec<AlbumRemoval>, MutationError> {
        let canonical = self
            .canonical_album(album_id)?
            .ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
        crate::publish::put_back::removals(&self.db, &canonical)
            .map_err(|error| MutationError::Store(error.to_string()))
    }

    /// Put back the files the removal `removal_id` moved from an album (a
    /// local album id or a release-group MBID), through the publisher.
    /// Their tracks are indexed again in the same commit. A file whose copy
    /// is gone from the recycle bin, or changed there, stays out; the rest
    /// come back, and the answer names the ones that did not (paths
    /// relative to their library folder). Refused as a whole, and still
    /// there to take back later, when another file now sits where a removed
    /// file was and its copy is still in the bin.
    pub fn put_back(
        &self,
        album_id: &str,
        removal_id: &str,
        actor: &str,
    ) -> Result<Vec<String>, MutationError> {
        let canonical = self
            .canonical_album(album_id)?
            .ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
        let missing = self
            .publishing
            .publish_put_back(removal_id, &canonical, actor)
            .map_err(put_back_refusal)?;
        tracing::info!(missing = missing.len(), "removed files put back");
        Ok(missing)
    }

    /// The recycle bin a file of this library folder goes to: the
    /// configured bin when it passes its checks, else the folder's own
    /// `.recycle`. None while no bin is known (a setting it comes from
    /// does not read, or the configured folder can't be reached) or the
    /// folder has no usable one, so nothing is recycled.
    pub fn bin_for(&self, root_id: &str) -> Option<PathBuf> {
        let bins = self.bins(&self.core.live_registry()).ok()?;
        bin_dir(&bins, root_id).ok()
    }

    /// A fresh recycle-bin entry for a file named `name` from this
    /// library folder: `<bin>/<stamp>-<id>/<name>`, not created yet.
    /// `None` for a name that cannot be one. `Err` while no bin is known
    /// ([`bins_unknown`]) or the folder has no usable one
    /// ([`NO_RECYCLE_BIN`]).
    pub fn recycle_entry(
        &self,
        root_id: &str,
        name: &str,
    ) -> Result<Option<PathBuf>, MutationError> {
        let bins = self.bins(&self.core.live_registry())?;
        Ok(fresh_entry(
            &bin_dir(&bins, root_id)?,
            name,
            self.clock.now_system(),
        ))
    }

    /// Queue a file rescan over the folders holding the album's files.
    pub fn rescan_album(
        &self,
        album_id: &str,
        actor: &str,
    ) -> Result<ScanRequestResult, MutationError> {
        let canonical = self
            .canonical_album(album_id)?
            .ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
        let registry = self.core.live_registry();
        let scopes = rescan_scopes(&canonical, &self.album_tracks(&canonical)?, &registry);
        if scopes.is_empty() {
            return Err(MutationError::NotFound(ALBUM_HAS_NO_FILES));
        }
        self.coordinator
            .request_run(&ScanRequest {
                kind: ScanKind::RescanFiles,
                trigger: ScanTrigger::Manual,
                scopes,
                requested_by_user_id: Some(actor.to_owned()),
                policy_revision: registry.fingerprint().to_owned(),
            })
            .map_err(|error| match error {
                ScanRequestError::Disabled => MutationError::Conflict(LIBRARY_DISABLED),
                ScanRequestError::StalePolicy | ScanRequestError::UnknownRoots => {
                    MutationError::Conflict(SCAN_REFUSED)
                }
                other => MutationError::Store(other.to_string()),
            })
    }

    /// Clear an album's management exclusion if it still has
    /// `expected_revision`. False when the album was not excluded.
    pub fn reenable_management(
        &self,
        album_id: &str,
        expected_revision: i64,
        actor: &str,
    ) -> Result<bool, MutationError> {
        let canonical = self
            .canonical_album(album_id)?
            .ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
        self.db
            .write_blocking(Lane::Foreground, "mutations.reenable_management", |tx| {
                let removed: Option<(String, Option<String>, f64, i64)> = tx
                    .query_row(
                        crate::sql::LIFT_EXCLUSION.text(),
                        params![canonical, expected_revision],
                        |row| {
                            let row = crate::sql::LiftedExclusion::read(row)?;
                            Ok((
                                row.reason,
                                row.excluded_by_user_id,
                                crate::clock::at_secs(row.excluded_at),
                                row.row_revision,
                            ))
                        },
                    )
                    .optional()?;
                let Some((reason, by, at, revision)) = removed else {
                    let exists: Option<i64> = tx
                        .query_row(crate::sql::EXCLUSION_REVISION.text(), [&canonical], |row| {
                            row.get(0)
                        })
                        .optional()?;
                    return match exists {
                        Some(_) => Err(MutationError::Conflict(STALE_EXCLUSION)),
                        None => Ok(false),
                    };
                };
                let before = serde_json::json!({
                    "local_album_id": canonical,
                    "reason": reason,
                    "excluded_by_user_id": by,
                    "excluded_at": at,
                    "row_revision": revision,
                });
                record_action(
                    tx,
                    actor,
                    ActionKind::ManagementReenabled,
                    &canonical,
                    None,
                    &before,
                    &serde_json::json!({}),
                    "MANAGEMENT_REENABLED",
                    self.clock.now_secs(),
                )?;
                bump_catalog(tx)?;
                Ok(true)
            })
    }

    /// Hand an album the app stepped back from to automatic management
    /// again: its files are recorded as they are now, and the next
    /// automatic run writes them from the album's edition. False when the
    /// album is not marked. Reads the album's files.
    pub fn hand_back_management(&self, album_id: &str, actor: &str) -> Result<bool, MutationError> {
        let canonical = self
            .canonical_album(album_id)?
            .ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
        takeover::hand_back(&self.publishing, &canonical, Some(actor)).map_err(
            |error| match error {
                crate::management::models::ManagementError::Conflict(_) => {
                    MutationError::Conflict(HAND_BACK_UNREADABLE)
                }
                crate::management::models::ManagementError::Busy(cause) => {
                    MutationError::Busy(cause)
                }
                other => MutationError::Store(other.to_string()),
            },
        )
    }

    /// Ask for every album the app stepped back from to be handed back.
    /// The management worker does it, one album at a time. Returns how
    /// many albums now wait for their turn. Reads no file.
    pub fn hand_back_all(&self, actor: &str) -> Result<usize, MutationError> {
        self.db
            .write_blocking(Lane::Foreground, "mutations.hand_back_all", |tx| {
                Ok(takeover::stamp_all(tx, actor, self.clock.now_secs())?)
            })
    }

    /// Take `tracks` out of the catalog. Without `recycle` this is one
    /// catalog write. With it, each file is read once here, before the
    /// publish lock, and the removal is published as one bundle: files
    /// already gone from disk are not a failure, and their rows still leave
    /// the catalog.
    fn remove_tracks(
        &self,
        tracks: &[TrackFile],
        recycle: bool,
        removal: &Removal<'_>,
    ) -> Result<RemovalDone, MutationError> {
        if !recycle {
            let jobs = &self.jobs;
            let changed =
                self.db
                    .write_blocking(Lane::Foreground, "mutations.remove_tracks", |tx| {
                        removal.still_asked(tx)?;
                        let now = self.clock.now_secs();
                        let changed =
                            mark_missing(tx, tracks, removal.reason_code, removal.actor, now)?;
                        if let Some(removed) = &removal.album_removed {
                            let removal_id = uuid::Uuid::new_v4().to_string();
                            AlbumRemovedJob::enqueue(tx, jobs, &removal_id, removed, now).map_err(
                                |error| match error {
                                    JobError::Db(db) => MutationError::from(db),
                                    other => MutationError::Store(other.to_string()),
                                },
                            )?;
                        }
                        Ok::<_, MutationError>(changed)
                    })?;
            tracing::info!(tracks = changed.len(), "library removal");
            return Ok(RemovalDone {
                track_ids: changed,
                ..RemovalDone::default()
            });
        }
        let registry = self.core.live_registry();
        let left_out = crate::publish::session::left_out_now(&registry);
        if tracks.iter().any(|track| left_out.contains(&track.root_id)) {
            return Err(MutationError::Conflict(LIBRARY_FOLDER_LEFT_OUT));
        }
        let mut targets = Vec::with_capacity(tracks.len());
        for track in tracks {
            let target = probed_target(
                &registry,
                &track.id,
                &track.root_id,
                &track.relative_path,
                removal.expect_sha256,
            )
            .map_err(|fault| match fault {
                TargetFault::OutsideRoot => MutationError::Conflict(FILE_OUTSIDE_ROOT),
                TargetFault::Unreadable(error) => refusal(Refusal::from(error)),
            })?;
            targets.push(target);
        }
        let sidecars = self.sidecars(tracks, &registry);
        // Reading the files above takes time on a large album.
        self.still_asked(removal)?;
        let done = self
            .publishing
            .publish_removal(
                &targets,
                &sidecars,
                removal.reason_code,
                Some(removal.actor),
                removal.undo_album.map(|album_id| UndoRecord {
                    album_id: album_id.to_owned(),
                }),
                removal.album_removed.clone(),
                removal.guard.clone(),
                removal.entry,
                removal.bundle_id,
            )
            .map_err(|refused| {
                // The commit refuses rows that changed since the check
                // above; say so as that check would have.
                let changed = matches!(
                    &refused,
                    Refusal::Publish {
                        error: PublishError::Catalog(_),
                        kept: false
                    }
                );
                match self.still_asked(removal) {
                    Err(stale @ MutationError::Conflict(_)) if changed => stale,
                    _ => refusal(refused),
                }
            })?;
        tracing::info!(
            tracks = done.track_ids.len(),
            recycled = done.recycled.len(),
            "library removal"
        );
        Ok(done)
    }

    /// The sidecars that go with removing `tracks` (see
    /// [`remove::sidecars`]), read before the publish lock. None for a
    /// library folder whose sidecar patterns don't read.
    fn sidecars(
        &self,
        tracks: &[TrackFile],
        registry: &RootRegistry,
    ) -> Vec<remove::SidecarTarget> {
        let mut by_root: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for track in tracks {
            by_root
                .entry(track.root_id.as_str())
                .or_default()
                .push(track.relative_path.as_str());
        }
        let mut found = Vec::new();
        for (root_id, removed) in by_root {
            let Some(root) = registry.resolve(root_id) else {
                continue;
            };
            let patterns = self.sidecar_patterns(root_id);
            if patterns.is_empty() {
                continue;
            }
            let listed_below = |folder: &str| {
                let prefix = format!("{folder}/");
                let removed_below = removed
                    .iter()
                    .filter(|rel| rel.starts_with(&prefix))
                    .count() as u64;
                self.db
                    .read_blocking("mutations.sidecar_folder", |conn| {
                        Ok::<_, MutationError>(remove::tracks_listed_below(conn, root_id, folder)?)
                    })
                    .map_or(true, |listed| listed > removed_below)
            };
            let listed_named = |folder: &str, stem: &str| {
                self.db
                    .read_blocking("mutations.sidecar_stem", |conn| {
                        Ok::<_, MutationError>(remove::tracks_named(conn, root_id, folder, stem)?)
                    })
                    .map_or(true, |listed| {
                        listed.iter().any(|path| !removed.contains(&path.as_str()))
                    })
            };
            found.extend(remove::sidecars(&remove::SidecarScope {
                root_id,
                root: &root.path,
                removed: &removed,
                patterns: &patterns,
                listed_below: &listed_below,
                listed_named: &listed_named,
            }));
        }
        found
    }

    /// The library folder's sidecar patterns (see
    /// [`crate::management::profile::sidecar_patterns`]).
    fn sidecar_patterns(&self, root_id: &str) -> Vec<Vec<char>> {
        super::management::profile::sidecar_patterns(&self.management, root_id)
    }

    /// The recycle bins now, chosen as the publisher's sessions choose
    /// them. `Err` while a setting they come from does not read: removals
    /// then wait rather than pick another bin.
    fn bins(&self, registry: &RootRegistry) -> Result<Vec<Root>, MutationError> {
        self.core
            .bins
            .current(registry)
            .map(|choice| choice.roots)
            .map_err(|cause| MutationError::Conflict(bins_unknown(cause, BinUse::Run)))
    }
    /// Resolve a local album id (following merges) or a release-group
    /// MBID to the live local album.
    fn canonical_album(&self, album_id: &str) -> Result<Option<String>, MutationError> {
        self.db.read_blocking("mutations.canonical_album", |conn| {
            let mut current = album_id.to_owned();
            for _ in 0..MAX_RETIRED_HOPS {
                let row: Option<Option<String>> = conn
                    .query_row(crate::sql::ALBUM_RETIRED_INTO.text(), [&current], |row| {
                        row.get(0)
                    })
                    .optional()?;
                match row {
                    Some(None) => return Ok(Some(current)),
                    Some(Some(next)) => current = next,
                    None => break,
                }
            }
            conn.query_row(
                crate::sql::LIVE_ALBUM_OF_RELEASE_GROUP.text(),
                [album_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(MutationError::from)
        })
    }

    /// Refuse a removal whose row moved on from what the person saw. Read
    /// after the removal's tracks, so a write between the two is refused.
    fn check_seen(&self, seen: Option<Seen<'_>>) -> Result<(), MutationError> {
        let Some(seen) = seen else {
            return Ok(());
        };
        self.db
            .read_blocking("mutations.check_seen", |conn| seen.check(conn))
    }

    /// [`Removal::still_asked`] on a read connection.
    fn still_asked(&self, removal: &Removal<'_>) -> Result<(), MutationError> {
        self.db
            .read_blocking("mutations.still_asked", |conn| removal.still_asked(conn))
    }

    fn album_tracks(&self, album_id: &str) -> Result<Vec<TrackFile>, MutationError> {
        self.album_with_tracks(album_id).map(|(_, tracks)| tracks)
    }

    /// The album's row and listing revisions, `None` when there is no such
    /// row, and its listed tracks. One snapshot, so the revisions belong to
    /// these tracks.
    fn album_with_tracks(
        &self,
        album_id: &str,
    ) -> Result<(Option<AlbumRevisions>, Vec<TrackFile>), MutationError> {
        self.db.read_blocking("mutations.album_tracks", |conn| {
            let revision = remove::album_revisions(conn, album_id)?;
            let mut statement = conn.prepare(crate::sql::ALBUM_TRACKS.text())?;
            let rows = statement.query_map([album_id], track_row)?;
            Ok::<_, MutationError>((revision, rows.collect::<rusqlite::Result<_>>()?))
        })
    }
}

fn track_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TrackFile> {
    let row = crate::sql::IndexedTrackFile::read(row)?;
    Ok(TrackFile {
        id: row.id,
        album_id: row.local_album_id,
        root_id: row.root_id,
        relative_path: row.relative_path,
    })
}

/// One scope per (root, folder) holding the album's files.
fn rescan_scopes(album_id: &str, tracks: &[TrackFile], registry: &RootRegistry) -> Vec<ScanScope> {
    let mut scopes: BTreeMap<(String, String), ScanScope> = BTreeMap::new();
    for track in tracks {
        let Some(root) = registry.resolve(&track.root_id) else {
            continue;
        };
        let parent = Path::new(&track.relative_path)
            .parent()
            .map(|parent| parent.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let relative = if parent.is_empty() || parent == "." {
            ".".to_owned()
        } else {
            parent
        };
        let full = root.path.join(&relative);
        scopes
            .entry((track.root_id.clone(), relative.clone()))
            .or_insert_with(|| ScanScope {
                root_id: track.root_id.clone(),
                scope_id: Some(format!("album:{album_id}:{relative}")),
                relative_path: relative,
                root_path: Some(root.path.to_string_lossy().into_owned()),
                effective_policy: root.policy_for(&full),
                policy_revision: registry.fingerprint().to_owned(),
                estimated_count: None,
            });
    }
    scopes.into_values().collect()
}

/// Why a track's file cannot be taken away.
pub(crate) enum TargetFault {
    /// The file's path does not lie inside a known library folder.
    OutsideRoot,
    /// The file could not be read.
    Unreadable(PublishError),
}

/// The removal target for one track's file: placed inside its library
/// folder and read once, before the publish lock (see [`remove::probe`]).
pub(crate) fn probed_target(
    registry: &RootRegistry,
    track_id: &str,
    root_id: &str,
    relative_path: &str,
    expect_sha256: Option<&str>,
) -> Result<Target, TargetFault> {
    let root = registry.resolve(root_id).ok_or(TargetFault::OutsideRoot)?;
    let path = join_inside(&root.path, relative_path).ok_or(TargetFault::OutsideRoot)?;
    let probe = remove::probe(&root.path, &path).map_err(TargetFault::Unreadable)?;
    Ok(Target {
        track_id: track_id.to_owned(),
        root_id: root_id.to_owned(),
        relative_path: relative_path.to_owned(),
        probe,
        expect_sha256: expect_sha256.map(str::to_owned),
    })
}

/// Join a stored relative path under its root, refusing anything that
/// could step outside it.
pub(crate) fn join_inside(root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    Some(root.join(relative))
}

/// The folder of the bin that serves library root `root_id`. A root whose
/// `.recycle` failed its checks has none: its removals wait rather than
/// pick another bin.
fn bin_dir(bins: &[Root], root_id: &str) -> Result<PathBuf, MutationError> {
    serving(bins, root_id)
        .map(|bin| bin.dir.clone())
        .ok_or(MutationError::Conflict(NO_RECYCLE_BIN))
}

/// What one removal is, besides its tracks.
struct Removal<'a> {
    reason_code: &'a str,
    actor: &'a str,
    entry: RemovalEntry,
    /// The bytes every file must still hold (a duplicate resolution).
    expect_sha256: Option<&'a str>,
    /// The album the removal's undo record is listed on, written when a
    /// file moves.
    undo_album: Option<&'a str>,
    /// The removed album's clean-up, queued in the removal's commit.
    album_removed: Option<AlbumRemoved>,
    /// The row a person saw when they asked for the removal.
    seen: Option<Seen<'a>>,
    /// The rows the removal was asked against, checked again in its
    /// commit.
    guard: Option<Guard>,
    /// Caller-provided publish bundle id (used by management apply work so
    /// the work row and publish journal share one bundle id).
    bundle_id: Option<&'a str>,
}

impl Removal<'_> {
    /// Refuse a removal whose rows moved on from what it was asked against:
    /// what the person saw, then the row's revision as read when it was
    /// asked.
    fn still_asked(&self, conn: &rusqlite::Connection) -> Result<(), MutationError> {
        if let Some(seen) = self.seen {
            seen.check(conn)?;
        }
        match &self.guard {
            Some(guard) if !guard.holds(conn)? => Err(MutationError::Conflict(match self.seen {
                Some(Seen::Album { .. }) => STALE_ALBUM_REMOVAL,
                Some(Seen::Track { .. }) => STALE_TRACK_REMOVAL,
                None => REMOVAL_CHANGED,
            })),
            _ => Ok(()),
        }
    }
}

/// An album's row revision and listing revision.
type AlbumRevisions = (i64, i64);

/// An album as a person saw it when they asked to remove it. Its listing
/// revision moves when it is renamed and when a track joins or leaves its
/// list.
#[derive(Debug, Clone, Copy)]
pub struct SeenAlbum {
    pub revision: i64,
    pub listing_revision: i64,
}

/// A catalog row as a person saw it.
#[derive(Debug, Clone, Copy)]
enum Seen<'a> {
    Album { id: &'a str, album: SeenAlbum },
    Track { id: &'a str, revision: i64 },
}

impl Seen<'_> {
    fn check(self, conn: &rusqlite::Connection) -> Result<(), MutationError> {
        let read = |statement: &str, id: &str| -> Result<Option<i64>, MutationError> {
            Ok(conn
                .query_row(statement, [id], |row| row.get(0))
                .optional()?)
        };
        match self {
            Seen::Album { id, album } => {
                if remove::album_revisions(conn, id)?
                    != Some((album.revision, album.listing_revision))
                {
                    return Err(MutationError::Conflict(STALE_ALBUM_REMOVAL));
                }
            }
            Seen::Track { id, revision } => {
                if read(crate::sql::TRACK_ROW_REVISION.text(), id)? != Some(revision) {
                    return Err(MutationError::Conflict(STALE_TRACK_REMOVAL));
                }
            }
        }
        Ok(())
    }
}

/// A removal's refusal as the page reads it.
fn refusal(refused: Refusal) -> MutationError {
    match refused {
        Refusal::Busy => MutationError::Conflict(LIBRARY_BUSY),
        Refusal::LibraryOff => MutationError::Conflict(LIBRARY_OFF),
        Refusal::Changed => MutationError::Conflict(REMOVAL_CHANGED),
        Refusal::OutsideRoot => MutationError::Conflict(FILE_OUTSIDE_ROOT),
        Refusal::BinsUnknown(cause) => {
            MutationError::Conflict(bins_unknown(cause, BinUse::Removal))
        }
        Refusal::NoBin(root) => {
            tracing::warn!(root, "a removal found no usable recycle bin");
            MutationError::Conflict(NO_RECYCLE_BIN)
        }
        Refusal::Publish { error, kept: true } => {
            tracing::error!(%error, "a removal unwound and kept a file under a hidden name");
            MutationError::Files(RESTORE_FAILED)
        }
        Refusal::Publish { error, kept: false } => match error {
            PublishError::Interrupted(cause) => MutationError::Busy(cause),
            PublishError::BinsUnknown(cause) => {
                MutationError::Conflict(bins_unknown(cause, BinUse::Removal))
            }
            PublishError::Validation(_)
            | PublishError::JoinChanged(_)
            | PublishError::Catalog(_)
            | PublishError::Collision(_) => {
                tracing::info!(%error, "a removal found its files or tracks changed");
                MutationError::Conflict(REMOVAL_CHANGED)
            }
            PublishError::UnsafePath(_) => {
                tracing::warn!(%error, "a removal refused a path");
                MutationError::Conflict(FILE_OUTSIDE_ROOT)
            }
            PublishError::FolderMissing => {
                tracing::warn!("a removal found its library folder missing");
                MutationError::Conflict(LIBRARY_FOLDER_MISSING)
            }
            PublishError::NotLinkable(_) => {
                tracing::warn!(%error, "a removal could not keep a way back");
                MutationError::Files(FILE_NOT_LINKABLE)
            }
            PublishError::NoSafePlacement(_)
            | PublishError::Cleanup(_)
            | PublishError::Space { .. }
            | PublishError::Capability(_)
            | PublishError::TagRefused(_)
            | PublishError::Snapshot(_)
            | PublishError::Archive(_)
            | PublishError::Io(_) => {
                tracing::warn!(%error, "a removal moved nothing");
                MutationError::Files(RECYCLE_FAILED)
            }
            // The plan already waited out other writes on these tracks,
            // and each removal's hidden names are new, so a journal refusal
            // here is an internal fault.
            PublishError::Journal(_)
            | PublishError::Store(_)
            | PublishError::TimedOut(_)
            | PublishError::InjectedCrash(_) => MutationError::Store(error.to_string()),
        },
    }
}

/// A put-back's refusal as the page reads it.
fn put_back_refusal(refused: PutBackRefusal) -> MutationError {
    match refused {
        PutBackRefusal::Busy => MutationError::Conflict(LIBRARY_BUSY),
        PutBackRefusal::LibraryOff => MutationError::Conflict(LIBRARY_OFF),
        PutBackRefusal::NothingToRestore => MutationError::NotFound(NOTHING_TO_RESTORE),
        PutBackRefusal::Changed => MutationError::Conflict(RESTORE_CHANGED),
        PutBackRefusal::OutsideRoot => MutationError::Conflict(FILE_OUTSIDE_ROOT),
        PutBackRefusal::FolderMissing => MutationError::Conflict(LIBRARY_FOLDER_MISSING),
        PutBackRefusal::Excluded => MutationError::Conflict(RESTORE_FOLDER_EXCLUDED),
        PutBackRefusal::BinsUnknown(cause) => {
            MutationError::Conflict(bins_unknown(cause, BinUse::PutBack))
        }
        PutBackRefusal::Occupied => MutationError::Conflict(RESTORE_PATH_OCCUPIED),
        PutBackRefusal::AllGone => MutationError::Conflict(RECYCLED_FILES_GONE),
        PutBackRefusal::TrackElsewhere => MutationError::Conflict(RESTORE_TRACK_ELSEWHERE),
        PutBackRefusal::RemovalNeedsAttention => MutationError::Conflict(RESTORE_NEEDS_ATTENTION),
        PutBackRefusal::RemovalUndone => MutationError::Conflict(RESTORE_REMOVAL_UNDONE),
        PutBackRefusal::CopyUnreadable => MutationError::Files(RECYCLED_COPY_UNREADABLE),
        PutBackRefusal::Publish(error) => match error {
            PublishError::Interrupted(cause) => MutationError::Busy(cause),
            PublishError::BinsUnknown(cause) => {
                MutationError::Conflict(bins_unknown(cause, BinUse::PutBack))
            }
            PublishError::Collision(_) => {
                tracing::info!(%error, "a file took a removed file's place during its put-back");
                MutationError::Conflict(RESTORE_PATH_OCCUPIED)
            }
            PublishError::Validation(_)
            | PublishError::JoinChanged(_)
            | PublishError::Catalog(_) => {
                tracing::info!(%error, "a put-back found its files or tracks changed");
                MutationError::Conflict(RESTORE_CHANGED)
            }
            PublishError::UnsafePath(_) => {
                tracing::warn!(%error, "a put-back refused a path");
                MutationError::Conflict(FILE_OUTSIDE_ROOT)
            }
            PublishError::FolderMissing => MutationError::Conflict(LIBRARY_FOLDER_MISSING),
            PublishError::NoSafePlacement(_)
            | PublishError::NotLinkable(_)
            | PublishError::Cleanup(_)
            | PublishError::Space { .. }
            | PublishError::Capability(_)
            | PublishError::TagRefused(_)
            | PublishError::Snapshot(_)
            | PublishError::Archive(_)
            | PublishError::Io(_) => {
                tracing::warn!(%error, "a put-back placed nothing");
                MutationError::Files(PUT_BACK_FAILED)
            }
            // The plan already waited out other writes on these tracks, so
            // a journal refusal here is an internal fault.
            PublishError::Journal(_)
            | PublishError::Store(_)
            | PublishError::TimedOut(_)
            | PublishError::InjectedCrash(_) => MutationError::Store(error.to_string()),
        },
    }
}

/// Mark indexed tracks missing, one catalog action each; rows and
/// references stay.
fn mark_missing(
    tx: &Transaction<'_>,
    tracks: &[TrackFile],
    reason_code: &str,
    actor: &str,
    now: f64,
) -> Result<Vec<String>, MutationError> {
    let mut changed = Vec::new();
    for track in tracks {
        if remove::mark_removed(
            tx,
            &track.id,
            &track.album_id,
            reason_code,
            Some(actor),
            now,
        )? {
            changed.push(track.id.clone());
        }
    }
    if !changed.is_empty() {
        bump_catalog(tx)?;
    }
    Ok(changed)
}

#[allow(clippy::too_many_arguments)]
fn record_action(
    tx: &Transaction<'_>,
    actor: &str,
    kind: ActionKind,
    album_id: &str,
    track_id: Option<&str>,
    before: &serde_json::Value,
    after: &serde_json::Value,
    reason_code: &str,
    now: f64,
) -> rusqlite::Result<()> {
    // The actor column references auth_users; an unknown id stays NULL.
    tx.execute(
        crate::catalog_actions::sql::RECORD_TRACK_ACTION.text(),
        params![
            uuid::Uuid::new_v4().to_string(),
            actor,
            kind,
            album_id,
            track_id,
            before.to_string(),
            after.to_string(),
            reason_code,
            crate::clock::ms(now),
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publish::bin::{entry_stamp, utc_stamp};

    #[test]
    fn stamp_and_path_guard() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        assert_eq!(utc_stamp(at), "20231114T221320");
        assert_eq!(entry_stamp("20231114T221320-0123abcd"), Some(1_700_000_000));
        assert_eq!(entry_stamp("20230230T221320-0123abcd"), None);
        assert!(join_inside(Path::new("/lib"), "a/../../etc").is_none());
        assert!(join_inside(Path::new("/lib"), "/etc/passwd").is_none());
        assert_eq!(
            join_inside(Path::new("/lib"), "A/B/01.flac"),
            Some(PathBuf::from("/lib/A/B/01.flac"))
        );
    }
}
