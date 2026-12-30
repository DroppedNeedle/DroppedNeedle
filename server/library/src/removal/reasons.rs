//! Refusal reasons and recycle-bin wording for direct library removals and
//! put-backs.

use crate::publish::bin::BinsUnknown;
use crate::reasons::Reason;

pub(super) const fn reason(
    code: &'static str,
    message: &'static str,
    action: &'static str,
) -> Reason {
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
