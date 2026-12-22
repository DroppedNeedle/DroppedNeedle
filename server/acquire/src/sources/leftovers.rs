//! The slskd leftover sweep: removing the numbered copies a finished
//! download left in the downloads folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{SlskdSource, remote_leaf_key};
use crate::downloads::sources::{LeftoverCheck, SourceHandle};
use crate::landing::DownloadsFolder;
use crate::slskd::locate::{ExtraCopy, FileStamp, LeftoverBudget};

/// Bytes one leftover sweep may read to compare copies, so a large backlog
/// is worked through over several hours: the sweep stops once comparisons
/// reach this budget (including mid-download once at least one copy has been
/// removed or an earlier download finished) and resumes an hour later.
pub(super) const LEFTOVER_READ_BUDGET: u64 = 2 * 1024 * 1024 * 1024;

/// One file of a finished attempt: peer, remote name, advertised size.
type SweepFile = (String, String, i64);

/// Cached result of checking one [`SweepFile`] during the current pass so
/// duplicate handles sharing a file avoid redundant disk reads while receiving
/// the exact outcome (`Done`, `Skipped`, or `Failed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileCheck {
    Done,
    Skipped,
    Failed,
}

impl SlskdSource {
    /// Remove the numbered copies (`01 Track_639….flac`) that finished
    /// downloads left in the downloads folder, when a copy with the same
    /// bytes stays. The cleanup of an attempt removes only the copy its
    /// landing read, so a repeated download leaves the others. Only files
    /// named by `settled` handles are looked at, and a handle that names a
    /// file any `claimed` attempt (still fetching, cleaning up, or holding
    /// files) also names is not read at all; any path listed in
    /// `claimed_paths` (a claiming attempt's materialized files) is also
    /// never removed. Only regular files beneath the downloads folder of the
    /// advertised size, last changed more than six hours ago, are removed.
    ///
    /// The handles are taken in order. Once comparisons reach the read budget,
    /// the sweep stops before the next handle or mid-handle (leaving that
    /// handle unanswered so it resumes next hour, while already-unlinked
    /// copies stay gone). Answers, for each handle it finished checking,
    /// whether it checked it through (`Done`). A handle that names a file
    /// another attempt holds, has a copy protected by `claimed_paths`, or hits
    /// a walk-budget / unreadable-before-read folder is `Skipped`, and so is
    /// any handle when the downloads folder is empty or cannot be read (an
    /// unmounted share looks like that). One whose copies were read and could
    /// not be removed or failed comparison/listing after reading is `Failed`.
    pub(super) async fn remove_leftover_copies(
        &self,
        settled: &[SourceHandle],
        claimed: &[SourceHandle],
        claimed_paths: &[PathBuf],
    ) -> Vec<LeftoverCheck> {
        // A held name also holds the name it repeats: a peer that shares
        // `01 Track_639….flac` has that file saved as such, and it equals
        // the plain `01 Track.flac` another download names.
        let mut held: HashMap<String, Vec<String>> = HashMap::new();
        for handle in claimed {
            for filename in &handle.filenames {
                if let Some((folder, name)) = remote_leaf_key(filename) {
                    if let Some(repeated) = crate::slskd::locate::without_number_suffix(&name) {
                        held.entry(repeated).or_default().push(folder.clone());
                    }
                    held.entry(name).or_default().push(folder);
                }
            }
        }
        // Per handle: its files, or `None` when another attempt holds any name
        // of it (checked before filtering positive sizes), which is then not
        // read at all.
        let mut work: Vec<Option<Vec<SweepFile>>> = Vec::with_capacity(settled.len());
        for handle in settled {
            let mut sized: Vec<SweepFile> = Vec::new();
            let mut held_any = false;
            for (index, filename) in handle.filenames.iter().enumerate() {
                let Some((folder, name)) = remote_leaf_key(filename) else {
                    continue;
                };
                held_any |= held.get(&name).is_some_and(|folders| {
                    folders.iter().any(|other| {
                        (folder.is_empty() && other.is_empty())
                            || crate::slskd::locate::same_folder_name(&folder, other)
                    })
                });
                let Some(size) = handle.sizes.get(index).copied().filter(|size| *size > 0) else {
                    continue;
                };
                sized.push((handle.username.clone(), filename.clone(), size));
            }
            work.push(if held_any { None } else { Some(sized) });
        }
        if work
            .iter()
            .all(|files| files.as_ref().is_none_or(Vec::is_empty))
        {
            return work
                .iter()
                .map(|files| {
                    if files.is_some() {
                        LeftoverCheck::Done
                    } else {
                        LeftoverCheck::Skipped
                    }
                })
                .collect();
        }

        let downloads_folder = self.repo.downloads_folder().clone();
        let budget_bytes = self.leftover_read_budget;
        let claimed_paths = claimed_paths.to_vec();
        let cutoff = std::time::UNIX_EPOCH
            + Duration::from_secs_f64(
                (self.journal.db().now_unix_f64()
                    - crate::downloads::orphans::ORPHAN_MIN_AGE_SECONDS)
                    .max(0.0),
            );
        let handles = work.len();
        let swept = tokio::task::spawn_blocking(move || {
            let real_mount = match downloads_folder.resolve() {
                Ok(real) => real,
                Err(error) => {
                    tracing::warn!(
                        ?error,
                        "slskd leftover sweep cannot use the downloads folder"
                    );
                    return vec![LeftoverCheck::Skipped; handles];
                }
            };
            // A share that is not mounted leaves an empty folder: nothing
            // was seen there, so nothing is checked.
            match std::fs::read_dir(&real_mount).map(|mut entries| entries.next()) {
                Ok(Some(Ok(_))) => {}
                Ok(None) => {
                    // Common once imports and cleanups have emptied it.
                    tracing::debug!("slskd leftover sweep found the downloads folder empty");
                    return vec![LeftoverCheck::Skipped; handles];
                }
                Ok(Some(Err(error))) | Err(error) => {
                    tracing::warn!(%error, "slskd leftover sweep cannot read the downloads folder");
                    return vec![LeftoverCheck::Skipped; handles];
                }
            }
            let locator = crate::slskd::Locator::new(downloads_folder.clone(), None);
            let mounts = [downloads_folder];
            let folders = [real_mount];
            let mut protected_paths: HashSet<PathBuf> = HashSet::with_capacity(claimed_paths.len());
            for path in claimed_paths {
                if let crate::landing::confine::Place::Inside(resolved) =
                    crate::landing::confine::place(&path, &mounts)
                {
                    protected_paths.insert(resolved);
                }
                protected_paths.insert(path);
            }

            let mut budget = LeftoverBudget {
                compared: 0,
                limit: Some(budget_bytes),
                progress_made: false,
                protected: Some(&protected_paths),
            };
            let mut file_outcomes: HashMap<SweepFile, FileCheck> = HashMap::new();
            let mut checks: Vec<LeftoverCheck> = Vec::with_capacity(handles);
            for files in work {
                let Some(files) = files else {
                    checks.push(LeftoverCheck::Skipped);
                    continue;
                };
                if !checks.is_empty() && budget.compared >= budget_bytes {
                    tracing::info!(
                        looked_at = checks.len(),
                        of = handles,
                        "slskd leftover sweep reached its read budget, goes on next hour"
                    );
                    break;
                }
                let mut handle_failed = false;
                let mut handle_skipped = false;
                let mut stopped_mid_handle = false;
                for file in files {
                    if let Some(&cached) = file_outcomes.get(&file) {
                        match cached {
                            FileCheck::Done => {}
                            FileCheck::Skipped => handle_skipped = true,
                            FileCheck::Failed => handle_failed = true,
                        }
                        continue;
                    }
                    if budget.compared > 0 && budget.compared >= budget_bytes && budget.progress_made
                    {
                        stopped_mid_handle = true;
                        break;
                    }
                    let Ok(want) = u64::try_from(file.2) else {
                        continue;
                    };
                    let compared_before = budget.compared;
                    let found = match locator.identical_extra_copies(
                        &file.0,
                        &file.1,
                        file.2,
                        cutoff,
                        &mut budget,
                    ) {
                        Ok(found) => found,
                        Err(error) => {
                            tracing::warn!(%error, "slskd leftover sweep could not look at a folder");
                            let outcome = if budget.compared > compared_before {
                                FileCheck::Failed
                            } else {
                                FileCheck::Skipped
                            };
                            file_outcomes.insert(file, outcome);
                            match outcome {
                                FileCheck::Failed => handle_failed = true,
                                FileCheck::Skipped => handle_skipped = true,
                                FileCheck::Done => {}
                            }
                            continue;
                        }
                    };
                    let mut file_failed = false;
                    let mut file_protected = false;
                    for copy in found.copies {
                        let is_protected = protected_paths.contains(&copy.extra)
                            || matches!(
                                crate::landing::confine::place(&copy.extra, &mounts),
                                crate::landing::confine::Place::Inside(ref resolved)
                                    if protected_paths.contains(resolved)
                            );
                        if is_protected {
                            file_protected = true;
                            continue;
                        }
                        match remove_extra_copy(&copy, want, &mounts, &folders) {
                            Removal::Removed => budget.progress_made = true,
                            Removal::Gone => {}
                            Removal::Refused => file_failed = true,
                        }
                    }
                    if found.budget_reached {
                        if file_failed {
                            handle_failed = true;
                        } else {
                            stopped_mid_handle = true;
                        }
                        break;
                    }
                    let outcome = if file_failed {
                        FileCheck::Failed
                    } else if found.left_out || file_protected {
                        FileCheck::Skipped
                    } else {
                        FileCheck::Done
                    };
                    file_outcomes.insert(file, outcome);
                    match outcome {
                        FileCheck::Done => {}
                        FileCheck::Skipped => handle_skipped = true,
                        FileCheck::Failed => handle_failed = true,
                    }
                }
                if stopped_mid_handle && !handle_failed {
                    tracing::info!(
                        looked_at = checks.len(),
                        of = handles,
                        "slskd leftover sweep reached its read budget mid-download, goes on next hour"
                    );
                    break;
                }
                checks.push(if handle_failed {
                    LeftoverCheck::Failed
                } else if handle_skipped {
                    LeftoverCheck::Skipped
                } else {
                    LeftoverCheck::Done
                });
                budget.progress_made = true;
            }
            checks
        })
        .await;
        match swept {
            Ok(checks) => checks,
            Err(error) => {
                tracing::warn!(%error, "slskd leftover sweep task failed");
                vec![LeftoverCheck::Skipped; settled.len()]
            }
        }
    }
}

/// How the removal of one numbered copy ended.
#[derive(Debug, PartialEq, Eq)]
enum Removal {
    Removed,
    /// Nothing to remove: the copy was gone, or no longer a regular file of
    /// the advertised size.
    Gone,
    /// Not removed, and not for want of a copy: a file changed since it was
    /// compared, or the removal/stat was refused.
    Refused,
}

/// Remove the numbered copy `copy.extra` of `size` bytes, which the
/// comparison found equal to `copy.kept`. Right before it goes, both files
/// are confined beneath `mounts` and checked against the metadata stamp
/// (`dev`, `ino`, `size`, `mtime`, `ctime` on Unix) captured at comparison
/// time, or nothing goes. Only `NotFound` maps to [`Removal::Gone`]; every
/// other stat error (`EACCES`, `EIO`, `ESTALE`, `ELOOP`) refuses removal so
/// the attempt is never permanently marked checked.
fn remove_extra_copy(
    copy: &ExtraCopy,
    size: u64,
    mounts: &[DownloadsFolder],
    folders: &[PathBuf],
) -> Removal {
    let unchanged = |path: &Path, stamp: FileStamp| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| {
            meta.file_type().is_file()
                && meta.len() == size
                && FileStamp::from_metadata(&meta) == Some(stamp)
        })
    };
    let crate::landing::confine::Place::Inside(resolved) =
        crate::landing::confine::place(&copy.extra, mounts)
    else {
        return Removal::Refused;
    };
    let crate::landing::confine::Place::Inside(kept_resolved) =
        crate::landing::confine::place(&copy.kept, mounts)
    else {
        return Removal::Refused;
    };
    if !unchanged(&kept_resolved, copy.kept_stamp) {
        return Removal::Refused;
    }
    if !unchanged(&resolved, copy.extra_stamp) {
        // Gone is not a change to the copy that stays; only NotFound is Gone,
        // while permission or I/O errors refuse so the attempt is not marked Done.
        return match std::fs::symlink_metadata(&resolved) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Removal::Gone,
            _ => Removal::Refused,
        };
    }
    match crate::landing::confine::remove_beneath_if_size(folders, &resolved, Some(size)) {
        Ok(true) => {
            tracing::info!(
                path = %resolved.display(),
                kept = %kept_resolved.display(),
                "removed a numbered copy of a finished slskd download"
            );
            Removal::Removed
        }
        Ok(false) => Removal::Gone,
        Err(error) => {
            tracing::warn!(
                path = %resolved.display(),
                %error,
                "could not remove a numbered copy of a finished slskd download"
            );
            Removal::Refused
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    const REMOTE: &str = r"@@music\Album\01 Track.flac";

    fn set_modified(path: &Path, at: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(at))
            .expect("time");
    }

    /// A downloads folder with two identical numbered copies of one file, the
    /// second of which the comparison lists for removal.
    fn listed(
        label: &str,
    ) -> (
        droppedneedle_kernel::test_support::ScratchDir,
        PathBuf,
        ExtraCopy,
    ) {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new(label).expect("scratch");
        let mount = scratch
            .path()
            .canonicalize()
            .expect("canon")
            .join("downloads");
        std::fs::create_dir_all(mount.join("Album")).expect("mkdir");
        let old = SystemTime::now() - Duration::from_secs(7 * 3600);
        for n in 1..=2 {
            let path = mount.join(format!("Album/01 Track_63900000000000000{n}.flac"));
            std::fs::write(&path, b"flac-data").expect("write");
            set_modified(&path, old);
        }
        let found = crate::slskd::Locator::new(mount.clone(), None)
            .identical_extra_copies(
                "alice",
                REMOTE,
                9,
                SystemTime::now(),
                &mut LeftoverBudget::default(),
            )
            .expect("looks");
        let [copy] = <[ExtraCopy; 1]>::try_from(found.copies).expect("one copy is listed");
        (scratch, mount, copy)
    }

    fn remove(copy: &ExtraCopy, mount: &Path) -> Removal {
        remove_extra_copy(
            copy,
            9,
            &[DownloadsFolder::from(mount.to_path_buf())],
            &[mount.to_path_buf()],
        )
    }

    #[test]
    fn a_copy_goes_when_both_files_are_as_they_were_compared() {
        let (_scratch, mount, copy) = listed("leftover-remove-same");
        assert_eq!(remove(&copy, &mount), Removal::Removed);
        assert!(!copy.extra.exists());
        assert!(copy.kept.is_file());
        // Gone already: nothing to remove, and nothing refused.
        assert_eq!(remove(&copy, &mount), Removal::Gone);
    }

    #[test]
    fn nothing_goes_when_the_copy_that_stays_was_written_to_after_the_comparison() {
        // Retagged in place: the same size, other bytes, a later time.
        let (_scratch, mount, copy) = listed("leftover-remove-retag");
        std::fs::write(&copy.kept, b"flac-DATA").expect("retag");
        assert_eq!(remove(&copy, &mount), Removal::Refused);
        assert!(copy.extra.is_file() && copy.kept.is_file());

        // Replaced with a new inode preserving the original mtime (cp -p / utimensat).
        #[cfg(unix)]
        {
            let (_scratch, mount, copy) = listed("leftover-remove-replace-same-mtime");
            let temp = mount.join("Album/replacement.flac");
            std::fs::write(&temp, b"flac-DATA").expect("write");
            set_modified(&temp, copy.kept_stamp.modified);
            std::fs::rename(&temp, &copy.kept).expect("replace");
            assert_eq!(remove(&copy, &mount), Removal::Refused);
            assert!(copy.extra.is_file() && copy.kept.is_file());
        }

        // Only its time moved.
        let (_scratch, mount, copy) = listed("leftover-remove-touch");
        set_modified(&copy.kept, SystemTime::now() - Duration::from_secs(3600));
        assert_eq!(remove(&copy, &mount), Removal::Refused);
        assert!(copy.extra.is_file() && copy.kept.is_file());

        // The copy that stays went, or is not a regular file any more.
        let (_scratch, mount, copy) = listed("leftover-remove-kept-gone");
        std::fs::remove_file(&copy.kept).expect("remove");
        assert_eq!(remove(&copy, &mount), Removal::Refused);
        assert!(copy.extra.is_file());
    }

    #[test]
    fn nothing_goes_when_the_copy_itself_was_written_to_after_the_comparison() {
        let (_scratch, mount, copy) = listed("leftover-remove-extra-changed");
        std::fs::write(&copy.extra, b"flac-DATA").expect("retag");
        assert_eq!(remove(&copy, &mount), Removal::Refused);
        assert!(copy.extra.is_file() && copy.kept.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn eacces_on_extra_copy_stat_is_refused_not_gone() {
        use std::os::unix::fs::PermissionsExt;

        let (_scratch, mount, mut copy) = listed("leftover-remove-eacces");
        let locked_dir = mount.join("Locked");
        std::fs::create_dir_all(&locked_dir).expect("mkdir");
        let extra_in_locked = locked_dir.join("01 Track_639000000000000002.flac");
        std::fs::copy(&copy.extra, &extra_in_locked).expect("copy");
        set_modified(&extra_in_locked, copy.extra_stamp.modified);
        copy.extra = extra_in_locked.clone();
        copy.extra_stamp =
            FileStamp::from_metadata(&std::fs::symlink_metadata(&extra_in_locked).expect("meta"))
                .expect("stamp");

        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o000))
            .expect("lock");
        let blocked = std::fs::symlink_metadata(&extra_in_locked).is_err();
        let outcome = remove(&copy, &mount);
        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o755))
            .expect("unlock");
        if !blocked {
            return;
        }
        assert_eq!(
            outcome,
            Removal::Refused,
            "EACCES on symlink_metadata must refuse, never report Gone"
        );
        assert!(extra_in_locked.is_file());
    }
}
