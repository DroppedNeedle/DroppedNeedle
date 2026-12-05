//! The numbered copies a finished slskd download left behind: which of them
//! can go without losing a byte (see [`Locator::identical_extra_copies`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::aliases::{MAX_IDENTICAL_CANDIDATES, all_byte_identical};
use super::{
    EntryBudget, Locator, MAX_WALK_ENTRIES, is_plain_segment, matches_sanitised_folder,
    normalised_filename, real_dir_beneath,
};
use crate::landing::confine::FolderFault;

impl Locator {
    /// The numbered copies of one downloaded file that can go without losing
    /// a byte, each with the copy that stays.
    ///
    /// Looks only in the folders the removal lookup uses (the remote path's
    /// folders, plain or under the peer's name) and never walks the mount.
    /// In each folder the candidates are regular files, no links, of exactly
    /// `size` bytes, named as the file or as slskd files a repeated download
    /// of it (`{stem}_{ticks}{ext}`). The file's own name always stays, and
    /// a numbered copy is listed only when it was last changed at or before
    /// `cutoff` and holds the same bytes as a copy that stays. A copy is
    /// compared with the first eight copies that stay, one pair at a time, so
    /// a folder of any number of copies is cleared. A folder with more
    /// entries than the walk budget is left alone and said so (`left_out`);
    /// a copy that cannot be read stays, and a folder that cannot be listed
    /// is an error. `compared` grows by the bytes the comparisons may read
    /// (both files of each, at most).
    pub fn identical_extra_copies(
        &self,
        username: &str,
        remote_filename: &str,
        size: i64,
        cutoff: SystemTime,
        compared: &mut u64,
    ) -> std::io::Result<ExtraCopies> {
        let parts: Vec<&str> = remote_filename
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        let Ok(want) = u64::try_from(size) else {
            return Ok(ExtraCopies::default());
        };
        if want == 0
            || parts.is_empty()
            || parts.contains(&"..")
            || parts.iter().any(|part| part.contains('\0'))
        {
            return Ok(ExtraCopies::default());
        }
        let mount = match self.downloads.resolve() {
            Ok(real) => real,
            Err(FolderFault::Unresolved) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "slskd downloads folder could not be resolved",
                ));
            }
            Err(FolderFault::Link) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "slskd downloads subfolder is a symbolic link",
                ));
            }
        };
        let mounts = [self.downloads.clone()];
        let name = normalised_filename(parts[parts.len() - 1]);
        let last = parts.len();

        let mut folders: Vec<PathBuf> = Vec::new();
        let mut add_under = |base: &Path| {
            if last >= 3 {
                folders.push(base.join(parts[last - 3]).join(parts[last - 2]));
            }
            if last >= 2 {
                folders.push(base.join(parts[last - 2]));
            }
        };
        add_under(&mount);
        if is_plain_segment(username) {
            add_under(&mount.join(username));
        }
        if last == 1 {
            folders.push(mount.clone());
        }

        let mut budget = EntryBudget::new(MAX_WALK_ENTRIES);
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut found = ExtraCopies::default();
        for folder in folders {
            let Some(real) = real_dir_beneath(&folder, &mounts)? else {
                continue;
            };
            if seen.insert(real.clone()) {
                match extra_copies_in(&real, &mount, &name, want, cutoff, &mut budget, compared)? {
                    Some(copies) => found.copies.extend(copies),
                    None => found.left_out = true,
                }
            }
        }
        Ok(found)
    }
}

/// A numbered copy that can be removed, and the copy with the same bytes
/// that stays, each with the time it was last changed when it was listed,
/// so the removal can tell that neither was written to since the comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraCopy {
    pub extra: PathBuf,
    pub extra_modified: SystemTime,
    pub kept: PathBuf,
    pub kept_modified: SystemTime,
}

/// What looking for the removable copies of one file found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ExtraCopies {
    /// The numbered copies that can go.
    pub copies: Vec<ExtraCopy>,
    /// A folder was not looked at: it holds more entries than the walk
    /// budget allows.
    pub left_out: bool,
}

/// Whether two remote folder names are one folder on disk, as slskd saves
/// it (the same name, or the same after the characters a file system
/// refuses are replaced).
pub(crate) fn same_folder_name(left: &str, right: &str) -> bool {
    matches_sanitised_folder(left, right) || matches_sanitised_folder(right, left)
}

/// Whether `name` is `basename` as slskd files a repeated download of it:
/// `{stem}_{ticks}{ext}`, the ticks 15 digits or more. Both are NFC.
fn numbered_copy_of(name: &str, basename: &str) -> bool {
    let (stem, extension) = match basename.rfind('.') {
        Some(dot) if dot > 0 => basename.split_at(dot),
        _ => (basename, ""),
    };
    name.strip_prefix(stem)
        .and_then(|rest| rest.strip_prefix('_'))
        .and_then(|rest| rest.strip_suffix(extension))
        .is_some_and(|ticks| ticks.len() >= 15 && ticks.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `name` without the ticks of a numbered copy (`01 track_639….flac` is
/// `01 track.flac`), `None` when it is not one. The same rule as
/// [`numbered_copy_of`], for a name that stands for the file the copy repeats.
pub(crate) fn without_number_suffix(name: &str) -> Option<String> {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    let (base, ticks) = stem.rsplit_once('_')?;
    (!base.is_empty() && ticks.len() >= 15 && ticks.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| format!("{base}{extension}"))
}

/// The removable numbered copies in one real folder (see
/// [`Locator::identical_extra_copies`]), `None` when it is left out. The
/// file's own name goes first, then the numbered copies in name order; each
/// numbered copy that is old enough and equals one of the first eight
/// already staying is extra, any other stays. The files are opened two at a
/// time, so the number of copies does not matter.
fn extra_copies_in(
    folder: &Path,
    mount: &Path,
    name: &str,
    size: u64,
    cutoff: SystemTime,
    budget: &mut EntryBudget,
    compared: &mut u64,
) -> std::io::Result<Option<Vec<ExtraCopy>>> {
    struct Candidate {
        own_name: bool,
        path: PathBuf,
        modified: Option<SystemTime>,
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if !budget.take() {
            return Ok(None);
        }
        let Some(entry_name) = entry.file_name().to_str().map(normalised_filename) else {
            continue;
        };
        let own_name = entry_name == name;
        if !own_name && !numbered_copy_of(&entry_name, name) {
            continue;
        }
        let meta = match std::fs::symlink_metadata(entry.path()) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if !meta.file_type().is_file() || meta.len() != size {
            continue;
        }
        candidates.push(Candidate {
            own_name,
            path: entry.path(),
            modified: meta.modified().ok(),
        });
    }
    candidates.sort_by(|left, right| {
        right
            .own_name
            .cmp(&left.own_name)
            .then_with(|| left.path.cmp(&right.path))
    });

    // The copies that stay, with the time each was last changed. A file
    // whose time cannot be read stays, and no copy is compared with it: a
    // removal that cannot tell the file was left alone cannot be allowed.
    let mut staying: Vec<(PathBuf, SystemTime)> = Vec::new();
    let mut extra = Vec::new();
    for candidate in candidates {
        let same = candidate
            .modified
            .filter(|at| !candidate.own_name && *at <= cutoff)
            .and_then(|extra_modified| {
                staying
                    .iter()
                    .take(MAX_IDENTICAL_CANDIDATES)
                    .find(|entry| {
                        *compared = compared.saturating_add(size.saturating_mul(2));
                        all_byte_identical(mount, &[entry.0.clone(), candidate.path.clone()])
                    })
                    .map(|entry| (extra_modified, entry.0.clone(), entry.1))
            });
        match same {
            Some((extra_modified, kept, kept_modified)) => extra.push(ExtraCopy {
                extra: candidate.path,
                extra_modified,
                kept,
                kept_modified,
            }),
            None => {
                if let Some(at) = candidate.modified {
                    staying.push((candidate.path, at));
                }
            }
        }
    }
    Ok(Some(extra))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scratch downloads mount holding the given files (relative path, bytes).
    fn mount_with(
        label: &str,
        files: &[(&str, &[u8])],
    ) -> (droppedneedle_kernel::test_support::ScratchDir, PathBuf) {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new(label).expect("scratch");
        let mount = scratch
            .path()
            .canonicalize()
            .expect("canon")
            .join("downloads");
        for (relative, bytes) in files {
            let path = mount.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, bytes).expect("write");
        }
        (scratch, mount)
    }

    const FIRST_COPY: &str = "Album/Artist - Album - 02 - Track_639000000000000001.flac";
    const SECOND_COPY: &str = "Album/Artist - Album - 02 - Track_639000000000000002.flac";
    const WANTED_TRACK: &str = r"@@music\Album\Artist - Album - 02 - Track.flac";

    #[test]
    fn a_numbered_name_gives_the_name_it_repeats() {
        assert_eq!(
            without_number_suffix("01 track_639000000000000001.flac").as_deref(),
            Some("01 track.flac")
        );
        assert_eq!(
            without_number_suffix("track_639000000000000001").as_deref(),
            Some("track")
        );
        assert_eq!(without_number_suffix("01 track.flac"), None);
        assert_eq!(without_number_suffix("01 track_63900000000000.flac"), None);
        assert_eq!(without_number_suffix("_639000000000000001.flac"), None);
    }

    #[test]
    fn numbered_copy_of_wants_the_name_ticks_and_extension() {
        assert!(numbered_copy_of(
            "01 Track_639000000000000001.flac",
            "01 Track.flac"
        ));
        assert!(numbered_copy_of("Track_639000000000000001", "Track"));
        // Fewer than 15 digits, other characters, another extension or stem.
        assert!(!numbered_copy_of(
            "01 Track_63900000000000.flac",
            "01 Track.flac"
        ));
        assert!(!numbered_copy_of(
            "01 Track_63900000000000a1.flac",
            "01 Track.flac"
        ));
        assert!(!numbered_copy_of(
            "01 Track_639000000000000001.mp3",
            "01 Track.flac"
        ));
        assert!(!numbered_copy_of(
            "01 Track 2_639000000000000001.flac",
            "01 Track.flac"
        ));
        assert!(!numbered_copy_of("01 Track.flac", "01 Track.flac"));
        assert!(!numbered_copy_of(
            "01 Track__639000000000000001.flac",
            "01 Track.flac"
        ));
    }

    /// The (extra, kept) paths of each copy.
    fn pairs(copies: &[ExtraCopy]) -> Vec<(PathBuf, PathBuf)> {
        copies
            .iter()
            .map(|copy| (copy.extra.clone(), copy.kept.clone()))
            .collect()
    }

    fn long_ago() -> SystemTime {
        SystemTime::now() - std::time::Duration::from_secs(7 * 3600)
    }

    #[test]
    fn identical_extra_copies_lists_only_old_copies_equal_to_one_that_stays() {
        let audio = vec![7_u8; 200_000];
        let mut other = audio.clone();
        other[199_999] = 8;
        let (_scratch, mount) = mount_with(
            "locate-extra-copies",
            &[
                (FIRST_COPY, &audio),
                (SECOND_COPY, &audio),
                (
                    "Album/Artist - Album - 02 - Track_639000000000000003.flac",
                    &other,
                ),
                // Not a copy of the file: another name, another size.
                (
                    "Album/Artist - Album - 02 - Other_639000000000000001.flac",
                    &audio,
                ),
                (
                    "Album/Artist - Album - 02 - Track_639000000000000005.flac",
                    b"short",
                ),
            ],
        );
        let locator = Locator::new(mount.clone(), None);
        let extra = |cutoff: SystemTime| {
            locator
                .identical_extra_copies("alice", WANTED_TRACK, 200_000, cutoff, &mut 0)
                .expect("looks")
                .copies
        };
        // The first of the equal copies stays; the other copy and the
        // differing one are each compared with what stays.
        let listed = extra(long_ago() + std::time::Duration::from_secs(8 * 3600));
        assert_eq!(
            pairs(&listed),
            [(mount.join(SECOND_COPY), mount.join(FIRST_COPY))]
        );
        // Each is listed with the time it was last changed, for the removal.
        let changed = |path: &Path| std::fs::metadata(path).and_then(|meta| meta.modified());
        assert_eq!(
            listed[0].extra_modified,
            changed(&listed[0].extra).expect("time")
        );
        assert_eq!(
            listed[0].kept_modified,
            changed(&listed[0].kept).expect("time")
        );
        // Two comparisons, each of which may read both files; nothing is
        // compared when nothing is old enough.
        let mut compared = 0;
        locator
            .identical_extra_copies(
                "alice",
                WANTED_TRACK,
                200_000,
                SystemTime::UNIX_EPOCH,
                &mut compared,
            )
            .expect("looks");
        assert_eq!(compared, 0, "copies that are too young are not compared");
        locator
            .identical_extra_copies(
                "alice",
                WANTED_TRACK,
                200_000,
                long_ago() + std::time::Duration::from_secs(8 * 3600),
                &mut compared,
            )
            .expect("looks");
        assert_eq!(compared, 800_000);
        // Nothing is as old as the cutoff asks.
        assert!(extra(SystemTime::UNIX_EPOCH).is_empty());
        // Size unknown or wrong: nothing is listed.
        for size in [0, -1, 199_999] {
            assert!(
                locator
                    .identical_extra_copies("alice", WANTED_TRACK, size, SystemTime::now(), &mut 0)
                    .expect("looks")
                    == ExtraCopies::default(),
                "size {size}"
            );
        }
    }

    #[test]
    fn identical_extra_copies_keeps_the_own_name_and_a_lone_copy() {
        let audio = vec![7_u8; 1_000];
        let (_scratch, mount) = mount_with(
            "locate-extra-plain",
            &[
                ("Album/Artist - Album - 02 - Track.flac", &audio),
                (FIRST_COPY, &audio),
                (
                    "Lone/Artist - Album - 02 - Track_639000000000000001.flac",
                    &audio,
                ),
            ],
        );
        let locator = Locator::new(mount.clone(), None);
        let found = locator
            .identical_extra_copies("alice", WANTED_TRACK, 1_000, SystemTime::now(), &mut 0)
            .expect("looks");
        assert_eq!(
            pairs(&found.copies),
            [(
                mount.join(FIRST_COPY),
                mount.join("Album/Artist - Album - 02 - Track.flac")
            )]
        );
        // A folder the remote path does not name is not looked at.
        let lone = locator
            .identical_extra_copies(
                "alice",
                r"@@music\Lone\Artist - Album - 02 - Track.flac",
                1_000,
                SystemTime::now(),
                &mut 0,
            )
            .expect("looks");
        assert_eq!(lone, ExtraCopies::default(), "the only copy stays");
    }

    #[cfg(unix)]
    #[test]
    fn identical_extra_copies_never_lists_a_link() {
        let audio = vec![7_u8; 1_000];
        let (_scratch, mount) = mount_with(
            "locate-extra-links",
            &[(FIRST_COPY, &audio), ("elsewhere/target.flac", &audio)],
        );
        std::os::unix::fs::symlink(mount.join("elsewhere/target.flac"), mount.join(SECOND_COPY))
            .expect("link");
        let found = Locator::new(mount, None)
            .identical_extra_copies("alice", WANTED_TRACK, 1_000, SystemTime::now(), &mut 0)
            .expect("looks");
        assert_eq!(found, ExtraCopies::default());
    }

    /// `count` numbered copies of one file (the ticks `63900000000000000nn`,
    /// in name order), the content of copy `n` (from 1) given by `bytes`.
    fn numbered_copies(count: u8, bytes: impl Fn(u8) -> Vec<u8>) -> Vec<(String, Vec<u8>)> {
        (1..=count)
            .map(|n| {
                (
                    format!("Album/Artist - Album - 02 - Track_639000000000000{n:02}.flac"),
                    bytes(n),
                )
            })
            .collect()
    }

    fn mount_with_owned(
        label: &str,
        files: &[(String, Vec<u8>)],
    ) -> (droppedneedle_kernel::test_support::ScratchDir, PathBuf) {
        let files: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        mount_with(label, &files)
    }

    #[test]
    fn identical_extra_copies_clears_a_folder_of_any_number_of_copies() {
        let (_scratch, mount) = mount_with_owned(
            "locate-extra-many",
            &numbered_copies(30, |_| vec![7_u8; 1_000]),
        );
        let found = Locator::new(mount.clone(), None)
            .identical_extra_copies("alice", WANTED_TRACK, 1_000, SystemTime::now(), &mut 0)
            .expect("looks");
        assert!(!found.left_out, "the folder is looked at through");
        assert_eq!(found.copies.len(), 29, "all but the first copy go");
        let first = mount.join("Album/Artist - Album - 02 - Track_63900000000000001.flac");
        assert!(
            found.copies.iter().all(|copy| copy.kept == first),
            "each is compared with the copy that stays"
        );
    }

    #[test]
    fn identical_extra_copies_compares_with_the_first_eight_copies_that_stay() {
        // Ten copies, each with other bytes, then one equal to the ninth
        // that stays (not compared: only the first eight are) and one equal
        // to the first (which goes).
        let mut files = numbered_copies(10, |n| vec![n; 1_000]);
        files.push((
            "Album/Artist - Album - 02 - Track_63900000000000011.flac".to_owned(),
            vec![9_u8; 1_000],
        ));
        files.push((
            "Album/Artist - Album - 02 - Track_63900000000000012.flac".to_owned(),
            vec![1_u8; 1_000],
        ));
        let (_scratch, mount) = mount_with_owned("locate-extra-eight", &files);
        let found = Locator::new(mount.clone(), None)
            .identical_extra_copies("alice", WANTED_TRACK, 1_000, SystemTime::now(), &mut 0)
            .expect("looks");
        assert!(!found.left_out);
        assert_eq!(
            pairs(&found.copies),
            [(
                mount.join("Album/Artist - Album - 02 - Track_63900000000000012.flac"),
                mount.join("Album/Artist - Album - 02 - Track_63900000000000001.flac")
            )]
        );
    }

    #[test]
    fn a_folder_with_more_entries_than_the_walk_budget_is_left_out() {
        let (_scratch, mount) = mount_with_owned(
            "locate-extra-budget",
            &numbered_copies(4, |_| vec![7_u8; 1_000]),
        );
        let folder = mount.join("Album");
        let name = normalised_filename("Artist - Album - 02 - Track.flac");
        let mut compared = 0;
        let looked = extra_copies_in(
            &folder,
            &mount,
            &name,
            1_000,
            SystemTime::now(),
            &mut EntryBudget::new(3),
            &mut compared,
        )
        .expect("looks");
        assert_eq!(looked, None, "four entries, a budget of three");
        assert_eq!(compared, 0, "nothing was compared");
    }

    /// A folder that cannot be listed after another was read fails the whole
    /// look, and the finds of the first are not handed back; what it read is
    /// still counted, so the caller can tell that files were read.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_listed_after_one_was_read_still_counts_the_reading() {
        use std::os::unix::fs::PermissionsExt;

        let (_scratch, mount) = mount_with_owned(
            "locate-extra-unreadable",
            &numbered_copies(2, |_| vec![7_u8; 1_000]),
        );
        // The folders are looked at in this order: `Album`, then the same
        // under the peer's name.
        let second = mount.join("alice/Album");
        std::fs::create_dir_all(&second).expect("second folder");
        std::fs::set_permissions(&second, std::fs::Permissions::from_mode(0o000)).expect("mode");
        let locked = std::fs::read_dir(&second).is_err();
        let mut compared = 0;
        let looked = Locator::new(mount.clone(), None).identical_extra_copies(
            "alice",
            WANTED_TRACK,
            1_000,
            SystemTime::now(),
            &mut compared,
        );
        std::fs::set_permissions(&second, std::fs::Permissions::from_mode(0o755)).expect("mode");
        if !locked {
            // Running as root: the folder can be read whatever its mode says.
            return;
        }
        assert!(looked.is_err(), "the second folder cannot be listed");
        assert_eq!(compared, 2_000, "the first was compared before that");
    }
}
