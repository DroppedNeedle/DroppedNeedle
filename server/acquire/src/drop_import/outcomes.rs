//! Pure drop-import pairing, outcome summaries, staging, and directory cleanup helpers.

use std::path::{Path, PathBuf};

use super::store::{DropItemStatus, DropJobSource, DropStore, ItemRecord, JobRecord};
use super::{Counts, Fate, FileFate, extract, identify};
use crate::intake;
use crate::landing::matching::{FilePlan, FoundRelease, MatchSummary, plan};
use crate::landing::probe::Landing;
use crate::landing::specs::Target;
use crate::reason::Reason;

/// How `files` pair with the album a match found, as a batch for the
/// intake, with the plan behind it. An automatic match imports the close
/// files and holds those whose tags name another track. A person's match
/// imports every paired file of a track the library lacks (their choice of
/// album is the authority), but a far file never stands in for an owned
/// track. With `extras`, files the release does not list go with the album
/// (bonus files stay beside it). `None` when nothing was found.
pub(crate) fn album_pairing(
    summary: &MatchSummary,
    files: usize,
    manual: bool,
    extras: bool,
) -> Option<(&FoundRelease, FilePlan, intake::Pairing)> {
    let found = summary.best()?;
    let release = &found.release;
    let target = Target {
        release_group_mbid: release.release_group_id.clone(),
        ..Target::default()
    };
    let file_plan = plan(summary, &target, files);
    let owned_track = |file: usize| {
        found
            .scored
            .pair_for(file)
            .is_some_and(|pair| summary.owns(&release.tracks[pair.track]))
    };
    let (import, held) = if manual {
        let import: Vec<(usize, usize)> = file_plan
            .import
            .iter()
            .chain(file_plan.held.iter())
            .filter(|(file, _)| !owned_track(*file))
            .copied()
            .collect();
        let held: Vec<(usize, usize)> = file_plan
            .held
            .iter()
            .filter(|(file, _)| owned_track(*file))
            .copied()
            .collect();
        (import, held)
    } else {
        (file_plan.import.clone(), file_plan.held.clone())
    };
    let pairing = intake::Pairing {
        import,
        owned: file_plan
            .owned
            .iter()
            .filter_map(|file| Some((*file, found.scored.pair_for(*file)?.track)))
            .collect(),
        held: held
            .into_iter()
            .map(|(file, track)| intake::Hold {
                file,
                track: Some(track),
                reason: Reason::TagMismatch,
                detail: String::new(),
            })
            .collect(),
        extras: if extras {
            file_plan.extra.clone()
        } else {
            Vec::new()
        },
    };
    Some((found, file_plan, pairing))
}

/// The `source` plugins hear an import of a job's files came from.
pub(super) fn plugin_source(source: DropJobSource) -> &'static str {
    match source {
        DropJobSource::Upload => "drop_import",
        DropJobSource::ImportFolder => "import_folder",
    }
}

/// `path`'s place below `folder`, as stored.
pub(super) fn rel_below(folder: &Path, path: &Path) -> String {
    path.strip_prefix(folder)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// An item waiting for a person, named the way identification named the
/// files: the album and artist their tags give, else the folder's. Its held
/// entry and its Match search start from those names.
pub(super) fn named(item: ItemRecord, landing: &Landing, folder: &str) -> ItemRecord {
    let (album, artist) = identify::names(landing, folder);
    ItemRecord {
        album_title: (!album.is_empty()).then_some(album),
        artist_name: (!artist.is_empty()).then_some(artist),
        ..item
    }
}

/// An item settled with one reason: the sentence (plus specifics) as the
/// detail, the reason beside it.
pub(super) fn settled(
    item: ItemRecord,
    status: DropItemStatus,
    reason: Reason,
    specifics: Option<String>,
) -> ItemRecord {
    let detail = match specifics {
        Some(more) => format!("{} {more}", reason.message()),
        None => reason.message().to_owned(),
    };
    ItemRecord {
        status,
        detail: Some(detail),
        reason_code: Some(reason),
        ..item
    }
}

/// Note ignored unreadable files next to a review reason.
pub(super) fn with_unreadable(detail: Option<String>, unreadable: usize) -> Option<String> {
    if unreadable == 0 {
        return detail;
    }
    let noun = if unreadable == 1 {
        "file was"
    } else {
        "files were"
    };
    let note = format!("{unreadable} unreadable {noun} ignored.");
    Some(match detail {
        Some(detail) => format!("{detail} {note}"),
        None => note,
    })
}

/// Every file of an item waiting for `reason`: its audio, its samples as
/// samples, and in the import folder its unreadable files as unreadable (an
/// upload ignores files that do not read; in the import folder they are the
/// person's own and wait for them). The item waits with them.
pub(super) fn all_waiting(
    landing: &Landing,
    from_folder: bool,
    item: ItemRecord,
    reason: Reason,
    specifics: Option<String>,
) -> (ItemRecord, Vec<Fate>) {
    let detail = specifics.clone().unwrap_or_default();
    let fates: Vec<Fate> = landing
        .audio
        .iter()
        .map(|file| Fate::held_file(file, reason, &detail))
        .chain(
            landing
                .samples
                .iter()
                .map(|path| Fate::held(path.clone(), Reason::Samples, "")),
        )
        .chain(unreadable_fates(landing, from_folder))
        .collect();
    let mut review = settled(item, DropItemStatus::NeedsReview, reason, specifics);
    review.staging_paths = Vec::new();
    (review, fates)
}

/// The import folder's unreadable files, which wait for the person.
pub(super) fn unreadable_fates(landing: &Landing, from_folder: bool) -> Vec<Fate> {
    if !from_folder {
        return Vec::new();
    }
    landing
        .unreadable
        .iter()
        .map(|path| Fate::held(path.clone(), Reason::Corrupt, ""))
        .collect()
}

/// Where an item's files come from for the intake, with the album's sidecars
/// collected through the shared helper for both the import folder and uploads.
/// A folder split into several albums keeps its sidecars: nothing says which
/// album one belongs to.
pub(super) async fn batch_origin(
    store: &DropStore,
    job: &JobRecord,
    item: &ItemRecord,
    landing: &Landing,
) -> (intake::Origin, Vec<intake::SidecarFile>) {
    let base_root = PathBuf::from(&job.staging_dir);
    if job.source != DropJobSource::ImportFolder {
        let albums: Vec<String> = landing
            .audio
            .iter()
            .filter_map(|file| {
                let rel = file.path.strip_prefix(&base_root).ok()?;
                Some(crate::import_folder::walk::album_folder(
                    &rel.to_string_lossy(),
                ))
            })
            .collect();
        let sidecars = crate::import_folder::walk::collect_sidecars(base_root, albums).await;
        return (
            intake::Origin::Upload {
                drop_item_id: item.id,
            },
            sidecars,
        );
    }
    let shared = store.shares_folder(item.id).await.unwrap_or_else(|error| {
        tracing::warn!(item_id = item.id, %error, "import folder: whether the folder was split does not read; its sidecars stay");
        true
    });
    let sidecars = if shared {
        Vec::new()
    } else {
        crate::import_folder::walk::collect_sidecars(
            base_root.clone(),
            vec![item.folder_name.clone()],
        )
        .await
    };
    (
        intake::Origin::Folder {
            drop_item_id: item.id,
            folders: vec![base_root],
        },
        sidecars,
    )
}

/// Why an item waits when the library put its whole import off: the
/// reason its files are held for, the specifics, and what the caller is
/// told. A library that changed under the import twice keeps the
/// publisher's words.
pub(super) fn put_off(deferred: intake::Deferred) -> (Reason, Option<String>, Reason) {
    let (reason, specifics) = match deferred.reason {
        Reason::LibraryChanged => (Reason::LibraryChanged, Some(deferred.detail)),
        Reason::NamingScriptFailed => (Reason::NamingScriptFailed, None),
        Reason::LibraryFolderMissing => (Reason::LibraryFolderMissing, Some(deferred.detail)),
        Reason::LibraryOff => (Reason::LibraryOff, None),
        Reason::AcoustidUnavailable => (Reason::AcoustidUnavailable, None),
        Reason::TagsUnsupported => (
            Reason::TagsUnsupported,
            (!deferred.detail.is_empty()).then_some(deferred.detail),
        ),
        _ => (Reason::LibraryUnavailable, None),
    };
    let told = match deferred.reason {
        Reason::JournalUnreadable => Reason::JournalUnreadable,
        _ => reason,
    };
    (reason, specifics, told)
}

/// The settled item once its files' fates are known. Files still waiting
/// keep it waiting, with why the first one was held; a file nothing paired
/// waits as an album not worked out.
pub(super) fn item_outcome(
    item: ItemRecord,
    fates: &[Fate],
    first_held: Option<Reason>,
    done: &Counts,
    unreadable: usize,
    fulfills: bool,
) -> ItemRecord {
    let placed = done.imported + done.bonus;
    let summary_text = describe(done, unreadable, fulfills);
    if done.waiting > 0 {
        let reason = fates
            .iter()
            .filter_map(|fate| match fate.outcome {
                FileFate::Held(reason, _) if reason != Reason::Samples => Some(reason),
                _ => None,
            })
            .next()
            .or(first_held)
            .unwrap_or(Reason::NoAlbumMatch);
        ItemRecord {
            status: DropItemStatus::NeedsReview,
            detail: Some(if placed > 0 || done.owned > 0 {
                summary_text
            } else {
                reason.message().to_owned()
            }),
            reason_code: Some(reason),
            ..item
        }
    } else if placed > 0 {
        ItemRecord {
            status: DropItemStatus::Imported,
            detail: Some(summary_text),
            reason_code: None,
            ..item
        }
    } else {
        ItemRecord {
            status: DropItemStatus::Skipped,
            detail: Some(format!("{} {summary_text}", Reason::AlreadyOwned.message())),
            reason_code: Some(Reason::AlreadyOwned),
            ..item
        }
    }
}

/// The settled item's summary.
pub(super) fn describe(done: &Counts, unreadable: usize, complete: bool) -> String {
    let plural = |count: usize, one: &str, many: &str| {
        if count == 1 {
            format!("{count} {one}")
        } else {
            format!("{count} {many}")
        }
    };
    let mut parts = Vec::new();
    if done.local && done.imported > 0 {
        parts.push(format!(
            "Imported {} as a local album, not matched yet",
            plural(done.imported, "file", "files")
        ));
    } else if done.imported + done.bonus > 0 {
        parts.push(format!(
            "Imported {}",
            plural(done.imported, "file", "files")
        ));
    }
    if done.upgraded > 0 {
        parts.push(format!(
            "upgraded {}",
            plural(done.upgraded, "existing file", "existing files")
        ));
    }
    if done.bonus > 0 {
        parts.push(format!(
            "{} kept alongside the album",
            plural(done.bonus, "extra file", "extra files")
        ));
    }
    if done.owned > 0 {
        parts.push(format!(
            "{} already in your library",
            plural(done.owned, "track", "tracks")
        ));
    }
    if done.occupied > 0 {
        parts.push(format!(
            "{} skipped because a file is already in their place",
            plural(done.occupied, "file", "files")
        ));
    }
    if done.blocked > 0 {
        parts.push(format!(
            "{} kept because your copy couldn't be taken away",
            plural(done.blocked, "better file", "better files")
        ));
    }
    // Skipped and kept files wait in the held list too; each is counted
    // once, under why.
    let waiting = done
        .waiting
        .saturating_sub(done.occupied)
        .saturating_sub(done.blocked);
    if waiting > 0 {
        parts.push(format!(
            "{} left for review",
            plural(waiting, "file", "files")
        ));
    }
    if unreadable > 0 {
        parts.push(format!(
            "{} ignored",
            plural(unreadable, "unreadable file", "unreadable files")
        ));
    }
    if !complete && done.expected > 0 && done.covered < done.expected {
        parts.push(format!(
            "covers {} of {} album tracks",
            done.covered, done.expected
        ));
    }
    let mut text = parts.join(", ");
    if !text.is_empty() {
        text.push('.');
    }
    if done.tags_kept > 0 {
        text.push_str(" Tags kept as they came.");
    }
    text
}

/// Move uploads into a job folder as `NNN_<name>` (a copy when the
/// incoming file sits on another disk).
pub(super) fn stage(dir: &Path, uploads: &[(String, PathBuf)]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (index, (name, from)) in uploads.iter().enumerate() {
        let to = dir.join(format!("{index:03}_{}", extract::safe_component(name)));
        if std::fs::rename(from, &to).is_err() {
            std::fs::copy(from, &to)?;
            std::fs::remove_file(from)?;
        }
    }
    Ok(())
}

/// Remove empty folders under `root` (deepest first), then `root` itself
/// when empty. Folders still holding review files stay.
pub(super) fn remove_empty_dirs(root: &Path) {
    fn walk(dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                let path = entry.path();
                walk(&path);
                // Not empty means a review item still lives there.
                if std::fs::remove_dir(&path).is_err() {
                    tracing::debug!(dir = %path.display(), "drop folder kept: files remain");
                }
            }
        }
    }
    if !root.exists() {
        return;
    }
    walk(root);
    if std::fs::remove_dir(root).is_err() {
        tracing::debug!(dir = %root.display(), "drop staging folder kept: files remain");
    }
}
