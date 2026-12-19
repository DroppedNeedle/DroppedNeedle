//! The slskd leftover sweep: removing the numbered copies a finished
//! download left in the downloads folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{SlskdSource, remote_leaf_key};
use crate::downloads::sources::{LeftoverCheck, SourceHandle};
use crate::landing::DownloadsFolder;
use crate::slskd::locate::ExtraCopy;

/// Bytes one leftover sweep may read to compare copies, so a large backlog
/// is worked through over several hours: the sweep stops after the attempt
/// that reaches it and goes on from there an hour later. The budget is
/// checked between attempts, so one attempt reads what its files take (for
/// each file, every extra copy is compared once, both files read).
pub(super) const LEFTOVER_READ_BUDGET: u64 = 2 * 1024 * 1024 * 1024;

/// One file of a finished attempt: peer, remote name, advertised size.
type SweepFile = (String, String, i64);

impl SlskdSource {
    /// Remove the numbered copies (`01 Track_639….flac`) that finished
    /// downloads left in the downloads folder, when a copy with the same
    /// bytes stays. The cleanup of an attempt removes only the copy its
    /// landing read, so a repeated download leaves the others. Only files
    /// named by `settled` handles are looked at, and a handle that names a
    /// file any `claimed` attempt (still fetching, cleaning up, or holding
    /// files) also names is not read at all. Only regular files beneath the
    /// downloads folder of the advertised size, last changed more than six
    /// hours ago, are removed.
    ///
    /// The handles are taken in order, each with all its files. Once the
    /// comparisons have read the read budget, the sweep stops before the next
    /// handle (one handle is always finished, so each pass moves on).
    /// Answers, for each handle it looked at, whether it checked it through
    /// (`Done`). A handle that names a file another attempt holds, a folder
    /// that cannot be listed or has more entries than the walk budget, is
    /// `Skipped`, and so is any handle when the
    /// downloads folder is empty or cannot be read (an unmounted share looks
    /// like that). One whose copies were compared and could not be removed is
    /// `Failed`: reading them again would change nothing.
    pub(super) async fn remove_leftover_copies(
        &self,
        settled: &[SourceHandle],
        claimed: &[SourceHandle],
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
        let mut seen: HashSet<SweepFile> = HashSet::new();
        // Per handle: its files, or `None` when another attempt holds a name
        // of it, which is then not read at all.
        let mut work: Vec<Option<Vec<SweepFile>>> = Vec::with_capacity(settled.len());
        for handle in settled {
            let mut sized: Vec<SweepFile> = Vec::new();
            let mut held_any = false;
            for (index, filename) in handle.filenames.iter().enumerate() {
                let Some(size) = handle.sizes.get(index).copied().filter(|size| *size > 0) else {
                    continue;
                };
                let Some((folder, name)) = remote_leaf_key(filename) else {
                    continue;
                };
                held_any |= held.get(&name).is_some_and(|folders| {
                    folders.iter().any(|other| {
                        (folder.is_empty() && other.is_empty())
                            || crate::slskd::locate::same_folder_name(&folder, other)
                    })
                });
                sized.push((handle.username.clone(), filename.clone(), size));
            }
            work.push(if held_any {
                None
            } else {
                sized.retain(|file| seen.insert(file.clone()));
                Some(sized)
            });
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
        let budget = self.leftover_read_budget;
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
            let mut compared = 0_u64;
            let mut checks: Vec<LeftoverCheck> = Vec::with_capacity(handles);
            for files in work {
                let Some(files) = files else {
                    checks.push(LeftoverCheck::Skipped);
                    continue;
                };
                if !checks.is_empty() && compared >= budget {
                    tracing::info!(
                        looked_at = checks.len(),
                        of = handles,
                        "slskd leftover sweep reached its read budget, goes on next hour"
                    );
                    break;
                }
                let mut through = true;
                let mut failed = false;
                let compared_before = compared;
                for (username, filename, size) in files {
                    let Ok(want) = u64::try_from(size) else {
                        continue;
                    };
                    let found = match locator.identical_extra_copies(
                        &username,
                        &filename,
                        size,
                        cutoff,
                        &mut compared,
                    ) {
                        Ok(found) => found,
                        Err(error) => {
                            tracing::warn!(%error, "slskd leftover sweep could not look at a folder");
                            through = false;
                            continue;
                        }
                    };
                    through &= !found.left_out;
                    for copy in found.copies {
                        if remove_extra_copy(&copy, want, &mounts, &folders) == Removal::Refused {
                            failed = true;
                        }
                    }
                }
                // A handle whose files were read and that then could not be
                // cleared (a removal refused, or a folder that could not be
                // looked at after another was compared) is not looked at
                // again before a restart; one that was only left out, with
                // nothing read for it, is.
                let read = compared > compared_before;
                checks.push(if failed || (!through && read) {
                    LeftoverCheck::Failed
                } else if through {
                    LeftoverCheck::Done
                } else {
                    LeftoverCheck::Skipped
                });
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
    /// compared, or the removal was refused.
    Refused,
}

/// Remove the numbered copy `copy.extra` of `size` bytes, which the
/// comparison found equal to `copy.kept`. Right before it goes, both files
/// are looked at again: each must still be a regular file of that size last
/// changed at the time it was listed, or nothing goes (a file that is being
/// written to is not looked at again before a restart). The time cannot be
/// read for a file that is not there, so a missing file does not pass either.
fn remove_extra_copy(
    copy: &ExtraCopy,
    size: u64,
    mounts: &[DownloadsFolder],
    folders: &[PathBuf],
) -> Removal {
    let unchanged = |path: &Path, modified: SystemTime| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| {
            meta.file_type().is_file()
                && meta.len() == size
                && meta.modified().is_ok_and(|at| at == modified)
        })
    };
    let crate::landing::confine::Place::Inside(resolved) =
        crate::landing::confine::place(&copy.extra, mounts)
    else {
        return Removal::Refused;
    };
    if !unchanged(&copy.kept, copy.kept_modified) {
        return Removal::Refused;
    }
    if !unchanged(&resolved, copy.extra_modified) {
        // Gone is not a change to the copy that stays.
        return if std::fs::symlink_metadata(&resolved).is_err() {
            Removal::Gone
        } else {
            Removal::Refused
        };
    }
    match crate::landing::confine::remove_beneath_if_size(folders, &resolved, Some(size)) {
        Ok(true) => {
            tracing::info!(
                path = %resolved.display(),
                kept = %copy.kept.display(),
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
            .identical_extra_copies("alice", REMOTE, 9, SystemTime::now(), &mut 0)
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
}
