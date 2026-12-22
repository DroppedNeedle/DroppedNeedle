//! The numbered copies a finished slskd download left behind: which of them
//! can go without losing a byte (see [`Locator::identical_extra_copies`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::aliases::{
    ByteCompare, MAX_COMPARE_BYTES, MAX_IDENTICAL_CANDIDATES, compare_byte_identical,
};
use super::{
    EntryBudget, Locator, MAX_WALK_ENTRIES, is_plain_segment, matches_sanitised_folder,
    normalised_filename, real_dir_beneath,
};
use crate::landing::confine::FolderFault;

/// Read-budget and protection state shared across one leftover sweep pass.
#[derive(Default)]
pub struct LeftoverBudget<'a> {
    /// Actual bytes read by comparisons so far in this pass.
    pub compared: u64,
    /// Stop comparing once `compared` reaches this byte limit (when `Some`).
    pub limit: Option<u64>,
    /// Whether stopping mid-file already guarantees forward progress for this
    /// pass (an earlier handle finished, or an earlier copy was removed).
    pub progress_made: bool,
    /// Resolved paths materialized by claiming attempts; never listed as
    /// removable.
    pub protected: Option<&'a HashSet<PathBuf>>,
}

impl Locator {
    /// The numbered copies of one downloaded file that can go without losing
    /// a byte, each with the copy that stays.
    ///
    /// Looks only in the folders the removal lookup uses (the remote path's
    /// folders, plain or under the peer's name) and never walks the mount.
    /// In each folder the candidates are regular files, no links, of exactly
    /// `size` bytes, named as the file or as slskd files a repeated download
    /// of it (`{stem}_{ticks}{ext}`). Files larger than `MAX_COMPARE_BYTES`
    /// are skipped without reading. The file's own name always stays, and a
    /// numbered copy is listed only when it was last changed at or before
    /// `cutoff`, is not in `budget.protected`, and holds the same bytes as a
    /// copy that stays. A copy is compared with the first eight copies that
    /// stay, one pair at a time, so a folder of any number of copies is
    /// cleared. A folder with more entries than the walk budget (or with a
    /// protected copy) sets `left_out`; an unreadable candidate or folder
    /// returns an error so the attempt is never marked checked. `budget.compared`
    /// grows by the actual bytes read.
    pub fn identical_extra_copies(
        &self,
        username: &str,
        remote_filename: &str,
        size: i64,
        cutoff: SystemTime,
        budget: &mut LeftoverBudget<'_>,
    ) -> std::io::Result<ExtraCopies> {
        let parts: Vec<&str> = remote_filename
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        let Ok(want) = u64::try_from(size) else {
            return Ok(ExtraCopies::default());
        };
        if want == 0
            || want > MAX_COMPARE_BYTES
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

        let mut entry_budget = EntryBudget::new(MAX_WALK_ENTRIES);
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut found = ExtraCopies::default();
        for folder in folders {
            let Some(real) = real_dir_beneath(&folder, &mounts)? else {
                continue;
            };
            if seen.insert(real.clone()) {
                match extra_copies_in(
                    &real,
                    &mount,
                    &name,
                    want,
                    cutoff,
                    &mut entry_budget,
                    budget,
                )? {
                    Some(in_folder) => {
                        found.copies.extend(in_folder.copies);
                        found.left_out |= in_folder.left_out;
                        if in_folder.budget_reached {
                            found.budget_reached = true;
                            break;
                        }
                    }
                    None => found.left_out = true,
                }
            }
        }
        Ok(found)
    }
}

/// Snapshot of a regular file's identity when it was compared, matching
/// `confine::Identity` (`dev`, `ino`, `size`, `mtime`, `ctime` on Unix) so
/// in-place replacements that preserve mtime are caught before unlinking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: SystemTime,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    size: u64,
    #[cfg(unix)]
    mtime: (i64, i64),
    #[cfg(unix)]
    ctime: (i64, i64),
}

impl FileStamp {
    pub(crate) fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Some(Self {
                modified,
                dev: meta.dev(),
                ino: meta.ino(),
                size: meta.size(),
                mtime: (meta.mtime(), meta.mtime_nsec()),
                ctime: (meta.ctime(), meta.ctime_nsec()),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self { modified })
        }
    }
}

/// A numbered copy that can be removed, and the copy with the same bytes
/// that stays, each with the metadata stamp captured when it was listed so
/// removal can verify neither file changed or was replaced since comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraCopy {
    pub extra: PathBuf,
    pub extra_stamp: FileStamp,
    pub kept: PathBuf,
    pub kept_stamp: FileStamp,
}

/// What looking for the removable copies of one file found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ExtraCopies {
    /// The numbered copies that can go.
    pub copies: Vec<ExtraCopy>,
    /// A folder was not looked at (exceeded walk budget) or a copy was
    /// protected by a claiming attempt's materialized path.
    pub left_out: bool,
    /// Stopped early because the pass read budget was reached mid-file.
    pub budget_reached: bool,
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

/// Result of inspecting one resolved folder in [`extra_copies_in`].
#[derive(Debug, Default, PartialEq, Eq)]
struct FolderCopies {
    copies: Vec<ExtraCopy>,
    left_out: bool,
    budget_reached: bool,
}

/// The removable numbered copies in one real folder (see
/// [`Locator::identical_extra_copies`]), `None` when the folder exceeds the
/// walk entry budget. The file's own name goes first, then numbered copies in
/// name order; each numbered copy that is old enough, unprotected, and equals
/// one of the first eight already staying is extra, any other stays. Files are
/// opened two at a time, stopping early when `budget.limit` is reached and
/// forward progress has already been made.
fn extra_copies_in(
    folder: &Path,
    mount: &Path,
    name: &str,
    size: u64,
    cutoff: SystemTime,
    entry_budget: &mut EntryBudget,
    budget: &mut LeftoverBudget<'_>,
) -> std::io::Result<Option<FolderCopies>> {
    struct Candidate {
        own_name: bool,
        path: PathBuf,
        stamp: Option<FileStamp>,
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if !entry_budget.take() {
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
            stamp: FileStamp::from_metadata(&meta),
        });
    }
    candidates.sort_by(|left, right| {
        right
            .own_name
            .cmp(&left.own_name)
            .then_with(|| left.path.cmp(&right.path))
    });

    // The copies that stay, with each file's metadata stamp. A file whose
    // metadata cannot be read stays, and no copy is compared with it: a
    // removal that cannot tell the file was left alone cannot be allowed.
    let mut staying: Vec<(PathBuf, FileStamp)> = Vec::new();
    let mut out = FolderCopies::default();
    'candidates: for candidate in candidates {
        if !candidate.own_name
            && budget
                .protected
                .is_some_and(|protected| protected.contains(&candidate.path))
        {
            out.left_out = true;
            if let Some(stamp) = candidate.stamp {
                staying.push((candidate.path, stamp));
            }
            continue;
        }
        let eligible = candidate
            .stamp
            .filter(|stamp| !candidate.own_name && stamp.modified <= cutoff);
        if let Some(extra_stamp) = eligible {
            let mut matched: Option<(PathBuf, FileStamp)> = None;
            for (kept_path, kept_stamp) in staying.iter().take(MAX_IDENTICAL_CANDIDATES) {
                if budget
                    .limit
                    .is_some_and(|limit| budget.compared > 0 && budget.compared >= limit)
                    && (budget.progress_made || !out.copies.is_empty())
                {
                    out.budget_reached = true;
                    break 'candidates;
                }
                match compare_byte_identical(mount, &[kept_path.clone(), candidate.path.clone()]) {
                    ByteCompare::Identical { bytes_read } => {
                        budget.compared = budget.compared.saturating_add(bytes_read);
                        matched = Some((kept_path.clone(), *kept_stamp));
                        break;
                    }
                    ByteCompare::Different { bytes_read } => {
                        budget.compared = budget.compared.saturating_add(bytes_read);
                    }
                    ByteCompare::Unreadable { bytes_read } => {
                        budget.compared = budget.compared.saturating_add(bytes_read);
                        return Err(std::io::Error::other(
                            "slskd leftover sweep could not read candidate for comparison",
                        ));
                    }
                }
            }
            if let Some((kept, kept_stamp)) = matched {
                out.copies.push(ExtraCopy {
                    extra: candidate.path,
                    extra_stamp,
                    kept,
                    kept_stamp,
                });
                continue;
            }
        }
        if let Some(stamp) = candidate.stamp {
            staying.push((candidate.path, stamp));
        }
    }
    Ok(Some(out))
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
        // Inverse suffix stripper follows the same rule.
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
    fn identical_extra_copies_lists_only_old_copies_equal_to_one_that_stays() {
        let audio = vec![7_u8; 200_000];
        let mut other = audio.clone();
        other[0] = 8;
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
                .identical_extra_copies(
                    "alice",
                    WANTED_TRACK,
                    200_000,
                    cutoff,
                    &mut LeftoverBudget::default(),
                )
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
        // Each is listed with its metadata stamp, for the removal.
        let stamp_of = |path: &Path| {
            FileStamp::from_metadata(&std::fs::symlink_metadata(path).expect("meta"))
                .expect("stamp")
        };
        assert_eq!(listed[0].extra_stamp, stamp_of(&listed[0].extra));
        assert_eq!(listed[0].kept_stamp, stamp_of(&listed[0].kept));

        // Nothing is compared when nothing is old enough.
        let mut young_budget = LeftoverBudget::default();
        locator
            .identical_extra_copies(
                "alice",
                WANTED_TRACK,
                200_000,
                SystemTime::UNIX_EPOCH,
                &mut young_budget,
            )
            .expect("looks");
        assert_eq!(
            young_budget.compared, 0,
            "copies that are too young are not compared"
        );

        // Actual bytes read are charged: identical pair reads 400_000 bytes,
        // and the pair differing at byte 0 stops after the first 64 KiB chunk
        // of each file (131_072 bytes) rather than charging the full 400_000.
        let mut read_budget = LeftoverBudget::default();
        locator
            .identical_extra_copies(
                "alice",
                WANTED_TRACK,
                200_000,
                long_ago() + std::time::Duration::from_secs(8 * 3600),
                &mut read_budget,
            )
            .expect("looks");
        assert_eq!(read_budget.compared, 400_000 + 2 * 64 * 1024);

        // Nothing is as old as the cutoff asks.
        assert!(extra(SystemTime::UNIX_EPOCH).is_empty());
        // Size unknown, wrong, or over MAX_COMPARE_BYTES: nothing listed and 0 read.
        for size in [0, -1, 199_999, (MAX_COMPARE_BYTES + 1) as i64] {
            let mut size_budget = LeftoverBudget::default();
            assert_eq!(
                locator
                    .identical_extra_copies(
                        "alice",
                        WANTED_TRACK,
                        size,
                        SystemTime::now(),
                        &mut size_budget,
                    )
                    .expect("looks"),
                ExtraCopies::default(),
                "size {size}"
            );
            assert_eq!(size_budget.compared, 0, "size {size} charges nothing");
        }

        // A folder of many copies (30) is cleared two files at a time.
        let (_many_scratch, many_mount) = mount_with_owned(
            "locate-extra-many",
            &numbered_copies(30, |_| vec![7_u8; 1_000]),
        );
        let many = Locator::new(many_mount.clone(), None)
            .identical_extra_copies(
                "alice",
                WANTED_TRACK,
                1_000,
                SystemTime::now(),
                &mut LeftoverBudget::default(),
            )
            .expect("looks");
        assert!(!many.left_out && !many.budget_reached);
        assert_eq!(many.copies.len(), 29, "all but the first copy go");
        let first_many =
            many_mount.join("Album/Artist - Album - 02 - Track_63900000000000001.flac");
        assert!(many.copies.iter().all(|copy| copy.kept == first_many));

        // An unreadable candidate propagates an error instead of returning Ok
        // so the attempt is never permanently marked checked.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let unreadable = mount.join(SECOND_COPY);
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000))
                .expect("chmod 000");
            let blocked = std::fs::File::open(&unreadable).is_err();
            let err_result = locator.identical_extra_copies(
                "alice",
                WANTED_TRACK,
                200_000,
                long_ago() + std::time::Duration::from_secs(8 * 3600),
                &mut LeftoverBudget::default(),
            );
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644))
                .expect("chmod 644");
            if blocked {
                assert!(
                    err_result.is_err(),
                    "unreadable candidate must fail comparison instead of answering different"
                );
            }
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
            .identical_extra_copies(
                "alice",
                WANTED_TRACK,
                1_000,
                SystemTime::now(),
                &mut LeftoverBudget::default(),
            )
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
                &mut LeftoverBudget::default(),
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
            .identical_extra_copies(
                "alice",
                WANTED_TRACK,
                1_000,
                SystemTime::now(),
                &mut LeftoverBudget::default(),
            )
            .expect("looks");
        assert_eq!(found, ExtraCopies::default());
    }

    #[test]
    fn a_folder_with_more_entries_than_the_walk_budget_is_left_out() {
        let (_scratch, mount) = mount_with_owned(
            "locate-extra-budget",
            &numbered_copies(4, |_| vec![7_u8; 1_000]),
        );
        let folder = mount.join("Album");
        let name = normalised_filename("Artist - Album - 02 - Track.flac");
        let mut budget = LeftoverBudget::default();
        let looked = extra_copies_in(
            &folder,
            &mount,
            &name,
            1_000,
            SystemTime::now(),
            &mut EntryBudget::new(3),
            &mut budget,
        )
        .expect("looks");
        assert_eq!(looked, None, "four entries, a budget of three");
        assert_eq!(budget.compared, 0, "nothing was compared");
    }
}
