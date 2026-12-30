//! Why a file in a management preview is left alone, or why applying it
//! failed: a stable code, one plain sentence, and what to do about it.
//!
//! Codes match the ones v2 stored, so migrated history and the web app's
//! labels keep working. Script faults carry the script's own sentence,
//! which is why the text here is owned rather than static.

use serde::{Deserialize, Serialize};

use crate::publish::undo::UndoBlock;
use crate::publish::{Detail, PublishError};
use crate::reasons::Reason;

/// True when `path` is a clean, normalized library-relative path safe to show
/// to users (no leading slashes, backslashes, Windows drive letters, NUL or
/// control characters, or traversal segments).
pub(crate) fn is_safe_relative_display(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed != path {
        return false;
    }
    let bytes = path.as_bytes();
    if bytes[0] == b'/' || bytes[0] == b'\\' {
        return false;
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    if path.contains('\\') || path.chars().any(char::is_control) {
        return false;
    }
    !path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
}

/// Extract a strictly validated library-relative path from a publisher
/// [`Detail`], preferring its structured `file.rel` and otherwise stripping
/// known internal prefixes (`<kind>:<root_id>:`, `late occupier at <root_id>:`,
/// `destination is a symlink: <root_id>:`, `dir rename ... collision: `).
/// Never returns raw diagnostics, host paths, or internal UUIDs.
pub(crate) fn extract_safe_rel_path(detail: &Detail) -> Option<String> {
    if let Some(file) = detail.file.as_ref()
        && is_safe_relative_display(&file.rel)
    {
        return Some(file.rel.clone());
    }
    let msg = detail.message.trim();
    let candidate = if let Some(rest) = msg
        .find("occupied destination(s): ")
        .map(|idx| &msg[idx + "occupied destination(s): ".len()..])
    {
        let first = rest.split(", ").next().unwrap_or(rest);
        let mut parts = first.splitn(3, ':');
        let subject = parts.next()?;
        let _root_id = parts.next()?;
        let rel = parts.next()?;
        matches!(subject, "audio" | "sidecar" | "artwork" | "lyrics").then_some(rel)
    } else if let Some(rest) = msg.strip_prefix("late occupier at ") {
        rest.split_once(':').map(|(_, rel)| rel)
    } else if let Some(rest) = msg.strip_prefix("destination is a symlink: ") {
        rest.split_once(':').map(|(_, rel)| rel)
    } else {
        msg.strip_prefix("dir rename dest collision: ")
            .or_else(|| msg.strip_prefix("dir rename temp collision: "))
    };
    candidate
        .filter(|rel| is_safe_relative_display(rel))
        .map(str::to_owned)
}

/// Why a sidecar file or folder could not be handled safely during planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarUnreadableKind {
    Symlink,
    Unreadable,
    Unresolvable,
    TooManyEntries,
    TooManySidecars,
}

/// One reason, as the user reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemReason {
    pub code: String,
    pub message: String,
    pub action: String,
}

impl ItemReason {
    fn new(code: &str, message: impl Into<String>, action: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            action: action.to_owned(),
        }
    }
}

impl From<Reason> for ItemReason {
    fn from(reason: Reason) -> Self {
        Self::new(reason.code, reason.message, reason.action)
    }
}

/// The naming script reads the artists' MusicBrainz disambiguation, and
/// the lookup that has it for this album could not be had.
pub fn disambiguation_unavailable() -> ItemReason {
    ItemReason::new(
        "METADATA_UNAVAILABLE",
        "The naming script reads the artist's MusicBrainz disambiguation, which could not be \
         read for this album, so its path is not planned.",
        "Make a new preview later; automatic management looks again by itself.",
    )
}

/// The naming script reads the album's main artist, whose MusicBrainz
/// name the profile's artist naming needs and could not be had.
pub fn primary_album_artist_unavailable() -> ItemReason {
    ItemReason::new(
        "METADATA_UNAVAILABLE",
        "The naming script reads the album's main artist, whose MusicBrainz name could not be \
         read for this album, so its path is not planned.",
        "Make a new preview later; automatic management looks again by itself.",
    )
}

/// Lyrics or ReplayGain the profile requires could not be had.
pub fn metadata_unavailable(what: &str) -> ItemReason {
    ItemReason {
        code: "METADATA_UNAVAILABLE".to_owned(),
        message: format!(
            "The profile requires {what} for every file, and none could be found for this one."
        ),
        action: format!(
            "Make a new preview later, or turn off \"required\" for {what} in the profile."
        ),
    }
}

pub fn identity_not_accepted() -> ItemReason {
    ItemReason::new(
        "IDENTITY_NOT_ACCEPTED",
        "This album is not matched to MusicBrainz yet, so there is nothing to tag or name it from.",
        "Wait for identification to run, or pick the album's edition on its page.",
    )
}

pub fn release_not_selected() -> ItemReason {
    ItemReason::new(
        "RELEASE_NOT_SELECTED",
        "This album is kept as your own edition, so it has no exact MusicBrainz release to copy tags from.",
        "Pick an exact edition on the album page if you want its files managed.",
    )
}

pub fn unconfirmed_match() -> ItemReason {
    ItemReason::new(
        "UNCONFIRMED_MATCH",
        "This album's edition is a best guess nobody has confirmed yet, so its files are left alone.",
        "Confirm the match on the album page, or turn on \"Also organize best-guess matches\" in Library Management > Rules.",
    )
}

pub fn unmatched_album() -> ItemReason {
    ItemReason::new(
        "UNMATCHED_ALBUM",
        "Nothing on MusicBrainz fits this album, so it keeps its own tags.",
        "Pick its edition on the album page first.",
    )
}

/// The album's chosen edition is still being placed. The wording changes
/// once MusicBrainz has failed to answer, since the wait can then be long.
pub fn edition_remap_pending(attempts: i64) -> ItemReason {
    let action = if attempts > 0 {
        "MusicBrainz is not answering, so this waits until it does."
    } else {
        "Try again in a moment."
    };
    ItemReason::new(
        "EDITION_REMAP_PENDING",
        "Still matching this album to the edition you chose.",
        action,
    )
}

pub fn release_unavailable() -> ItemReason {
    ItemReason::new(
        "METADATA_UNAVAILABLE",
        "The details of this album's edition are not saved on this server yet.",
        "Open the album page so its edition is fetched again, then make a new preview.",
    )
}

pub fn track_not_mapped() -> ItemReason {
    ItemReason::new(
        "TRACK_NOT_MAPPED",
        "This file is not tied to a track of the album's edition.",
        "Open the album page and check the tracklist, or pick an edition that has this track.",
    )
}

pub fn format_unsupported(format: &str) -> ItemReason {
    ItemReason::new(
        "FORMAT_UNSUPPORTED",
        format!("Tags cannot be written to {} files.", format.to_uppercase()),
        "Turn off tag writing for this run, or convert the file to a supported format.",
    )
}

pub fn match_unreadable() -> ItemReason {
    ItemReason::new(
        "MATCH_UNREADABLE",
        "The file's MusicBrainz match could not be read.",
        "Make a new preview. If it keeps happening, check the server log.",
    )
}

pub fn file_unreadable(path: Option<&str>) -> ItemReason {
    let path = path.filter(|p| is_safe_relative_display(p));
    let message = match path {
        Some(p) => format!("The file {p} could not be read, so its tags are unknown."),
        None => "The file could not be read, so its tags are unknown.".to_owned(),
    };
    ItemReason::new(
        "FILE_UNREADABLE",
        message,
        "Check that the file exists and the server can read it, then rescan the library.",
    )
}

pub fn root_unavailable() -> ItemReason {
    ItemReason::new(
        "ROOT_UNAVAILABLE",
        "The library folder this file lives in is not available or is excluded.",
        "Check the folder in Settings > Library, then make a new preview.",
    )
}

/// An album in a folder set to Local metadata: its files keep their own
/// tags and names, whatever asked for them to be managed.
pub const KEEPS_OWN_TAGS: Reason = Reason {
    code: "LOCAL_METADATA",
    message: "This album's folder keeps its own tags, so its files are left alone.",
    action: "To have them managed, change the folder's policy, or the path rule that covers them, in Settings > Library. The tag editor still works here.",
};

pub fn keeps_own_tags() -> ItemReason {
    KEEPS_OWN_TAGS.into()
}

pub fn symlink_unsupported(path: Option<&str>) -> ItemReason {
    let path = path.filter(|p| is_safe_relative_display(p));
    let message = match path {
        Some(p) => format!(
            "The path {p} is or passes through a symbolic link, and links are never written through."
        ),
        None => {
            "This file or its destination is a symbolic link, and links are never written through."
                .to_owned()
        }
    };
    ItemReason::new(
        "SYMLINK_UNSUPPORTED",
        message,
        "Replace the link with the real file, or exclude it from the library.",
    )
}

pub fn recovery_needs_attention() -> ItemReason {
    ItemReason::new(
        "RECOVERY_NEEDS_ATTENTION",
        "An earlier change to this file did not finish, so it takes no new changes until that is sorted out.",
        "Wait for the next maintenance pass to finish the earlier change, then make a new preview.",
    )
}

pub fn script_failed(script_name: &str, fault: &str) -> ItemReason {
    ItemReason::new(
        "SCRIPT_VALIDATION_FAILED",
        format!("The script \"{script_name}\" could not handle this file: {fault}"),
        "Fix the script in its profile, on the Automation tab of Library Management, then make a new preview.",
    )
}

pub fn path_too_long() -> ItemReason {
    ItemReason::new(
        "PATH_TOO_LONG",
        "The path this file would get is longer than the profile allows.",
        "Shorten the naming script or raise the path length limit in the profile.",
    )
}

pub fn path_collision(identical: bool, path: Option<&str>) -> ItemReason {
    let path = path.filter(|p| is_safe_relative_display(p));
    if identical {
        let message = match path {
            Some(p) => format!("A copy of this exact file already sits at {p}."),
            None => "A copy of this exact file already sits where it would go.".to_owned(),
        };
        ItemReason::new(
            "PATH_COLLISION_IDENTICAL",
            message,
            "Remove one of the copies, then make a new preview.",
        )
    } else {
        let message = match path {
            Some(p) => {
                format!("Another file already sits at {p}, and files are never overwritten.")
            }
            None => "Another file already sits where this file would go, and files are never overwritten."
                .to_owned(),
        };
        ItemReason::new(
            "PATH_COLLISION_DIFFERENT",
            message,
            "Move or remove the other file, or change the naming script, then make a new preview.",
        )
    }
}

pub fn position_collision(path: Option<&str>) -> ItemReason {
    let path = path.filter(|p| is_safe_relative_display(p));
    let message = match path {
        Some(p) => format!("Two files in this run would end up at {p}."),
        None => "Two files in this run would end up at the same path.".to_owned(),
    };
    ItemReason::new(
        "POSITION_COLLISION",
        message,
        "Check the album for duplicate tracks, or add the disc or track number to the naming script.",
    )
}

pub fn sidecar_collision(path: Option<&str>) -> ItemReason {
    let path = path.filter(|p| is_safe_relative_display(p));
    let message = match path {
        Some(p) => format!(
            "A file that travels with this album already exists at {p}, and files are never overwritten."
        ),
        None => "A file that travels with this album (such as cover.jpg or a .cue sheet) already exists where the album would go, and files are never overwritten."
            .to_owned(),
    };
    ItemReason::new(
        "SIDECAR_COLLISION",
        message,
        "Move or remove the file at the destination, or turn off moving sidecar files in the profile, then make a new preview.",
    )
}

/// Two folders in one publish would differ only in letter case.
pub fn folder_case_collision(wanted: &str, existing: &str) -> ItemReason {
    let message = if is_safe_relative_display(wanted) && is_safe_relative_display(existing) {
        format!("Folder {wanted} differs only in letter case from {existing}.")
    } else {
        "This album's folder differs only in letter case from another folder.".to_owned()
    };
    ItemReason::new(
        "FOLDER_CASE_COLLISION",
        message,
        "Review the album's folder names or start a new preview to use one spelling.",
    )
}

pub fn sidecar_unreadable_path(path: Option<&str>, kind: SidecarUnreadableKind) -> ItemReason {
    let path = path.filter(|p| is_safe_relative_display(p));
    let message = match (kind, path) {
        (SidecarUnreadableKind::Symlink, Some(p)) => format!(
            "The sidecar path {p} is or passes through a symbolic link, and links are never moved or written through."
        ),
        (SidecarUnreadableKind::Symlink, None) => {
            "A file that travels with this album is a symbolic link, and links are never moved or written through."
                .to_owned()
        }
        (SidecarUnreadableKind::Unreadable, Some(p)) => {
            format!("The sidecar file {p} could not be read.")
        }
        (SidecarUnreadableKind::Unreadable, None) => {
            "A file that travels with this album could not be read.".to_owned()
        }
        (SidecarUnreadableKind::Unresolvable, Some(p)) => format!(
            "The sidecar path {p} could not be resolved safely inside the library folder."
        ),
        (SidecarUnreadableKind::Unresolvable, None) => {
            "A sidecar path could not be resolved safely inside the library folder.".to_owned()
        }
        (SidecarUnreadableKind::TooManyEntries, Some(p)) => {
            format!("The folder {p} has too many files to scan for sidecars safely.")
        }
        (SidecarUnreadableKind::TooManyEntries, None) => {
            "The album folder has too many files to scan for sidecars safely.".to_owned()
        }
        (SidecarUnreadableKind::TooManySidecars, Some(p)) => {
            format!("The folder {p} has too many sidecar files to move safely.")
        }
        (SidecarUnreadableKind::TooManySidecars, None) => {
            "This album has too many sidecar files to move safely.".to_owned()
        }
    };
    ItemReason::new(
        "SIDECAR_UNREADABLE",
        message,
        "Check the album folder, or turn off moving sidecar files in the profile, then make a new preview.",
    )
}

pub fn album_changed() -> ItemReason {
    ItemReason::new(
        "ALBUM_CHANGED",
        "Files were added to, removed from or regrouped in this album after the preview was made, so it was left alone.",
        "Make a new preview.",
    )
}

/// Why a run that would replace an album's cover with its edition's
/// archive cover left the album alone at apply.
pub fn edition_cover_withdrawn() -> ItemReason {
    ItemReason::new(
        "MATCH_CHANGED",
        "This album's match was changed, or marked as looking wrong, after the preview was made, so its cover was left alone.",
        "Make a new preview.",
    )
}

/// What a person's preview of a taken-over album says on each file.
pub const TAKEN_OVER_WARNING: &str = "This album is left unmanaged because its files were changed outside DroppedNeedle. Applying this preview overwrites those changes.";

pub fn taken_over() -> ItemReason {
    ItemReason::new(
        super::takeover::TAKEN_OVER,
        "This album is left unmanaged because its files were changed outside DroppedNeedle.",
        "Preview the album by itself to see what would change, or choose \"Manage it again\" on its page.",
    )
}

pub fn bundle_blocked() -> ItemReason {
    ItemReason::new(
        "BUNDLE_BLOCKED",
        "Another file in this album can't be managed, and an album is always changed as a whole so it never ends up half moved.",
        "Fix the other file's problem (its own reason says how), then make a new preview.",
    )
}

pub fn bundle_too_large(limit: usize) -> ItemReason {
    ItemReason::new(
        "BUNDLE_TOO_LARGE",
        format!("This album has more than {limit} files, the most one change can hold."),
        "Split the album into smaller albums on the album page, then make a new preview.",
    )
}

pub fn insufficient_space() -> ItemReason {
    ItemReason::new(
        "INSUFFICIENT_SPACE",
        "There is not enough free disk space to write this album safely.",
        "Free up space in the library folder, then try again.",
    )
}

pub fn file_changed() -> ItemReason {
    file_changed_at(None)
}

pub fn file_changed_at(path: Option<&str>) -> ItemReason {
    let path = path.filter(|p| is_safe_relative_display(p));
    let message = match path {
        Some(p) => format!(
            "The file {p}, its match or its place in the library changed after this preview was made."
        ),
        None => {
            "The file, its match or its place in the library changed after this preview was made."
                .to_owned()
        }
    };
    ItemReason::new("FILE_CHANGED", message, "Make a new preview.")
}

pub fn catalog_changed() -> ItemReason {
    ItemReason::new(
        "CATALOG_CHANGED",
        "The library changed while this album was being saved, so nothing was written.",
        "Make a new preview.",
    )
}

pub fn write_failed() -> ItemReason {
    ItemReason::new(
        "WRITE_FAILED",
        "The files could not be written; the album was left as it was.",
        "Check that the library folder is writable and has free space, then try again. The server log has the details.",
    )
}

/// The folder has no way to add a file that cannot replace another one.
/// `message` is the publisher's sentence.
pub fn no_safe_placement(message: &str) -> ItemReason {
    ItemReason::new(
        "WRITE_FAILED",
        message,
        "Move this library to a disk that supports hard links, such as ext4 or an NFS share, then make a new preview.",
    )
}

/// A file that could be set aside but not put back, so it was left alone.
/// `message` is the publisher's sentence, which names the file.
pub fn file_not_linkable(message: &str) -> ItemReason {
    ItemReason::new(
        "WRITE_FAILED",
        message,
        "Make the server's user the owner of the file and remove any lock on it, or move the library to a disk that supports hard links, then make a new preview.",
    )
}

/// A tag the writer cannot keep whole, so its file is left alone.
/// `message` is the tag reader's sentence.
pub fn tags_not_kept(message: &str) -> ItemReason {
    ItemReason::new(
        "WRITE_FAILED",
        message,
        "Remove or fix the tag it names with a tag editor, then make a new preview.",
    )
}

pub fn root_read_only() -> ItemReason {
    ItemReason::new(
        "ROOT_READ_ONLY",
        "The destination library folder does not exist or is excluded.",
        "Pick another destination folder, or check it in Settings > Library.",
    )
}

pub fn not_scheduled() -> ItemReason {
    ItemReason::new(
        "NOT_SCHEDULED",
        "This file was not part of the apply because it had nothing to change or was blocked.",
        "Nothing to do for files with no changes; for blocked files, see the reason in the preview.",
    )
}

pub fn undo_nothing() -> ItemReason {
    ItemReason::new(
        "UNDO_EXPIRED",
        "There is nothing left to undo for this album: its before-state was not kept or has expired.",
        "Restore the files from a backup if you need the old state back.",
    )
}

/// Why undo leaves one file alone.
pub fn undo_block(block: &UndoBlock) -> ItemReason {
    match block {
        UndoBlock::ExternallyChanged => ItemReason::new(
            "FILE_CHANGED",
            "The file changed after the change being undone, so undoing it would lose those edits.",
            "Undo by hand, or restore the original from a backup.",
        ),
        UndoBlock::Moved => ItemReason::new(
            "FILE_CHANGED",
            "The file moved after the change being undone.",
            "Move it back, or rescan the library, then make a new undo preview.",
        ),
        UndoBlock::IdentityChanged => ItemReason::new(
            "FILE_CHANGED",
            "The album's match changed after the change being undone.",
            "Run a new management preview with the current match instead.",
        ),
        UndoBlock::OverrideChanged => ItemReason::new(
            "OVERRIDE_CHANGED",
            "The folder's management overrides changed after the change being undone.",
            "Run a new management preview instead.",
        ),
        UndoBlock::SnapshotExpired => ItemReason::new(
            "UNDO_EXPIRED",
            "This file's before-state was kept for the undo period, which has passed.",
            "Restore the original from a backup if you need it.",
        ),
        UndoBlock::RestoreOccupied => ItemReason::new(
            "PATH_COLLISION_DIFFERENT",
            "Another file now sits at this file's old path, and files are never overwritten.",
            "Move the other file away, then make a new undo preview.",
        ),
    }
}

/// Post-write verification found an unexpected change outside the planned tags,
/// so the file was left untouched.
pub fn tag_verify_mismatch(path: Option<&str>) -> ItemReason {
    let path = path.filter(|p| is_safe_relative_display(p));
    let message = match path {
        Some(p) => format!(
            "The file {p} was left untouched because post-write verification detected an unexpected change outside the planned tags."
        ),
        None => "The file was left untouched because post-write verification detected an unexpected change outside the planned tags.".to_owned(),
    };
    ItemReason::new(
        "TAG_VERIFY_MISMATCH",
        message,
        "Check the server log for verification details, or turn off tag writing for this run.",
    )
}

/// Map a failed [`crate::publish::session::Publishing::publish_sandbox`] call
/// onto a scrubbed [`super::models::ManagementError`], logging the raw cause.
pub fn sandbox_conflict(error: PublishError) -> super::models::ManagementError {
    tracing::warn!(%error, "management publish sandbox unavailable");
    match error {
        PublishError::Interrupted(cause) => super::models::ManagementError::Busy(cause),
        PublishError::BinsUnknown(cause) => super::models::ManagementError::BinsUnknown(
            crate::removal::bins_unknown(cause, crate::removal::BinUse::Run),
        ),
        PublishError::Journal(ref detail)
            if detail.message == "no usable library root is configured" =>
        {
            super::models::ManagementError::Conflict(
                "No usable library folder is available right now. Check Settings > Library."
                    .to_owned(),
            )
        }
        other => super::models::ManagementError::Conflict(from_publish(&other).message),
    }
}

/// A publish failure as the reason for every file in its album.
/// Never echoes raw upstream diagnostics, host paths, or internal IDs.
pub fn from_publish(error: &PublishError) -> ItemReason {
    match error {
        PublishError::Capability(_) => ItemReason::new(
            "FORMAT_UNSUPPORTED",
            "One of the album's files is in a format that cannot be changed this way.",
            "Turn off tag writing for this run, or convert the file to a supported format.",
        ),
        PublishError::TagRefused(detail) => {
            let message = match extract_safe_rel_path(detail) {
                Some(p) => format!(
                    "Tags on {p} could not be written safely, so the file was left alone."
                ),
                None => "Tags on one of the album's files could not be written safely, so the file was left alone."
                    .to_owned(),
            };
            tags_not_kept(&message)
        }
        PublishError::VerifyMismatch(detail) => {
            tag_verify_mismatch(extract_safe_rel_path(detail).as_deref())
        }
        PublishError::Collision(detail) => {
            if let Some(folder) = &detail.folder_case {
                return folder_case_collision(&folder.wanted, &folder.existing);
            }
            let rel = extract_safe_rel_path(detail);
            if detail.message.contains("occupied destination(s): sidecar:") {
                sidecar_collision(rel.as_deref())
            } else {
                path_collision(false, rel.as_deref())
            }
        }
        PublishError::Validation(detail) => {
            file_changed_at(extract_safe_rel_path(detail).as_deref())
        }
        PublishError::Space { .. } => insufficient_space(),
        PublishError::Catalog(_) | PublishError::JoinChanged(_) => catalog_changed(),
        PublishError::Journal(_) => recovery_needs_attention(),
        PublishError::Snapshot(_) => ItemReason::new(
            "BASELINE_UNAVAILABLE",
            "This file's original state from v2 did not come across with the migration.",
            "Restore the v2 library-management cache from a backup and migrate again before managing it.",
        ),
        PublishError::UnsafePath(detail) => {
            symlink_unsupported(extract_safe_rel_path(detail).as_deref())
        }
        PublishError::FolderMissing => root_unavailable(),
        PublishError::NoSafePlacement(detail) => no_safe_placement(&detail.message),
        PublishError::NotLinkable(detail) => file_not_linkable(&detail.message),
        PublishError::Cleanup(_)
        | PublishError::Archive(_)
        | PublishError::Store(_)
        | PublishError::Interrupted(_)
        | PublishError::BinsUnknown(_)
        | PublishError::TimedOut(_)
        | PublishError::Io(_)
        | PublishError::InjectedCrash(_) => write_failed(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publish::FileAt;

    #[test]
    fn safe_relative_display_rejects_host_paths_and_traversal() {
        assert!(is_safe_relative_display("Artist/Album/01.lrc"));
        assert!(is_safe_relative_display("cover.jpg"));
        assert!(!is_safe_relative_display(""));
        assert!(!is_safe_relative_display("/srv/music/Artist/01.flac"));
        assert!(!is_safe_relative_display("\\srv\\music\\01.flac"));
        assert!(!is_safe_relative_display("C:/Music/01.flac"));
        assert!(!is_safe_relative_display("Artist/../escape.lrc"));
        assert!(!is_safe_relative_display("Artist/./01.lrc"));
        assert!(!is_safe_relative_display("Artist//01.lrc"));
        assert!(!is_safe_relative_display("Artist/01.lrc\n"));
    }

    #[test]
    fn from_publish_extracts_relative_path_and_never_leaks_internal_ids_or_raw_errors() {
        let collision = PublishError::Collision(
            "1 occupied destination(s): sidecar:root-uuid-1234:Artist/Album/01 - Track.lrc".into(),
        )
        .file("root-uuid-1234", "Artist/Album/01 - Track.lrc");
        let reason = from_publish(&collision);
        assert_eq!(reason.code, "SIDECAR_COLLISION");
        assert!(reason.message.contains("Artist/Album/01 - Track.lrc"));
        assert!(!reason.message.contains("root-uuid-1234"));

        let late =
            PublishError::Collision("late occupier at root-uuid-9999:Artist/Album/02.flac".into());
        let late_reason = from_publish(&late);
        assert_eq!(late_reason.code, "PATH_COLLISION_DIFFERENT");
        assert!(late_reason.message.contains("Artist/Album/02.flac"));
        assert!(!late_reason.message.contains("root-uuid-9999"));

        let folder_case = PublishError::Collision(Detail {
            message: "folder Artist/Live At X differs only in letter case from Artist/Live at X"
                .to_owned(),
            track_id: None,
            file: Some(FileAt {
                root_id: "root-uuid-1234".to_owned(),
                rel: "Artist/Live At X/01.flac".to_owned(),
            }),
            folder_case: Some(Box::new(crate::publish::FolderCase {
                wanted: "Artist/Live At X".to_owned(),
                existing: "Artist/Live at X".to_owned(),
            })),
        });
        let folder_reason = from_publish(&folder_case);
        assert_eq!(folder_reason.code, "FOLDER_CASE_COLLISION");
        assert!(folder_reason.message.contains("Artist/Live At X"));
        assert!(folder_reason.message.contains("Artist/Live at X"));
        assert!(!folder_reason.message.contains("root-uuid-1234"));

        let tag_refused = PublishError::TagRefused(Detail {
            message: "tag write refused for '.droppedneedle-management-abc': lofty error at /srv/secret/file.mp3"
                .to_owned(),
            track_id: Some("track-uuid-1".to_owned()),
            file: Some(FileAt {
                root_id: "root-uuid-1".to_owned(),
                rel: "Artist/Album/01.mp3".to_owned(),
            }),
            folder_case: None,
        });
        let tag_reason = from_publish(&tag_refused);
        assert_eq!(tag_reason.code, "WRITE_FAILED");
        assert!(tag_reason.message.contains("Artist/Album/01.mp3"));
        assert!(!tag_reason.message.contains("lofty"));
        assert!(!tag_reason.message.contains("/srv/secret"));
        assert!(!tag_reason.message.contains(".droppedneedle-management"));
        assert!(!tag_reason.message.contains("root-uuid-1"));

        let unsafe_host = PublishError::UnsafePath(Detail {
            message: "destination is a symlink: root-uuid-1:/etc/passwd".to_owned(),
            track_id: None,
            file: Some(FileAt {
                root_id: "root-uuid-1".to_owned(),
                rel: "/etc/passwd".to_owned(),
            }),
            folder_case: None,
        });
        let unsafe_reason = from_publish(&unsafe_host);
        assert_eq!(unsafe_reason.code, "SYMLINK_UNSUPPORTED");
        assert!(!unsafe_reason.message.contains("/etc/passwd"));
        assert!(!unsafe_reason.message.contains("root-uuid-1"));
    }
}
