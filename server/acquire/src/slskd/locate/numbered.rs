//! Discard-time lookup for numbered copies (`{stem}_{ticks}{ext}`) that slskd
//! wrote when a plain filename already existed on disk.
//!
//! Ownership is proven strictly by matching the `.NET` UTC ticks embedded in
//! the filename against the transfer's `endedAt` timestamp (within a bounded
//! window) and the advertised file size, inside direct confined folders only.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::{
    EntryBudget, Locator, MAX_WALK_ENTRIES, check_removal_candidate, is_plain_segment,
    matches_sanitised_folder, normalised_filename, real_dir_beneath,
};
use crate::landing::DownloadsFolder;
use crate::landing::confine::FolderFault;

/// `.NET` UTC ticks at the Unix epoch (`1970-01-01T00:00:00Z`).
const DOTNET_UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
/// `.NET` ticks per millisecond (`100 ns` per tick).
const TICKS_PER_MS: i64 = 10_000;
/// Maximum allowed distance between a numbered copy's embedded ticks and the
/// transfer's `endedAt` timestamp.
const NUMBERED_COPY_WINDOW_MS: u64 = 5_000;

/// Outcome of locating one slskd numbered copy (`{stem}_{ticks}{ext}`) by
/// transfer end time and exact advertised size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NumberedCopyLookup {
    Hit(PathBuf),
    Ambiguous,
    NotFound,
}

/// Extract the raw ASCII-digit ticks suffix from an NFC-normalized filename
/// matching slskd's `{stem}_{ticks}{ext}` copy shape for an NFC-normalized
/// `basename_nfc`.
pub(super) fn split_numbered_copy_ticks<'a>(
    entry_name_nfc: &'a str,
    basename_nfc: &str,
) -> Option<&'a str> {
    let (stem, rest_after_ext) = match basename_nfc.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            let without_ext = entry_name_nfc.strip_suffix(ext)?.strip_suffix('.')?;
            (stem, without_ext)
        }
        _ => (basename_nfc, entry_name_nfc),
    };
    let ticks = rest_after_ext.strip_prefix(stem)?.strip_prefix('_')?;
    (!ticks.is_empty() && ticks.bytes().all(|byte| byte.is_ascii_digit())).then_some(ticks)
}

/// Parse `.NET` UTC ticks from `entry_name` when it matches slskd's
/// `{stem}_{ticks}{ext}` copy shape for an NFC-normalized `remote_basename_nfc`.
fn parse_numbered_copy_ticks(entry_name: &str, remote_basename_nfc: &str) -> Option<i64> {
    let entry_nfc = normalised_filename(entry_name);
    let ticks_str = split_numbered_copy_ticks(&entry_nfc, remote_basename_nfc)?;
    if ticks_str.starts_with('0') {
        return None;
    }
    let ticks: i64 = ticks_str.parse().ok()?;
    (ticks >= DOTNET_UNIX_EPOCH_TICKS).then_some(ticks)
}

impl Locator {
    /// Locate a unique numbered copy (`{stem}_{ticks}{ext}`) for one succeeded
    /// slskd transfer using its `endedAt` timestamp (epoch ms) and exact
    /// positive byte size.
    ///
    /// Strictly fail-closed: probes direct confined directories only (never
    /// walks the mount), short-circuiting on `Hit` or `Ambiguous` in priority
    /// order, and surfaces non-`NotFound` filesystem errors.
    pub fn locate_numbered_copy(
        &self,
        username: &str,
        remote_filename: &str,
        expected_size: i64,
        ended_at_ms: i64,
    ) -> std::io::Result<NumberedCopyLookup> {
        let parts: Vec<&str> = remote_filename
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        let Ok(want_size) = u64::try_from(expected_size) else {
            return Ok(NumberedCopyLookup::NotFound);
        };
        if parts.is_empty()
            || parts.contains(&"..")
            || parts.iter().any(|part| part.contains('\0'))
            || want_size == 0
            || ended_at_ms <= 0
        {
            return Ok(NumberedCopyLookup::NotFound);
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
        let basename_nfc = normalised_filename(parts[parts.len() - 1]);
        let mounts = [self.downloads.clone()];
        let mut budget = EntryBudget::new(MAX_WALK_ENTRIES);

        // 1. Parent + disc/sub folder `{mount}/{grand}/{leaf}`.
        if parts.len() >= 3
            && let Some(dir) = real_dir_beneath(
                &mount
                    .join(parts[parts.len() - 3])
                    .join(parts[parts.len() - 2]),
                &mounts,
            )?
        {
            match find_numbered_in_dir(
                &dir,
                &basename_nfc,
                want_size,
                ended_at_ms,
                &mounts,
                &mut budget,
            )? {
                NumberedCopyLookup::NotFound => {}
                found => return Ok(found),
            }
        }

        // 2. Exact leaf folder `{mount}/{leaf}`.
        let exact_leaf = if parts.len() >= 2 {
            real_dir_beneath(&mount.join(parts[parts.len() - 2]), &mounts)?
        } else {
            None
        };
        if let Some(leaf_dir) = &exact_leaf {
            match find_numbered_in_dir(
                leaf_dir,
                &basename_nfc,
                want_size,
                ended_at_ms,
                &mounts,
                &mut budget,
            )? {
                NumberedCopyLookup::NotFound => {}
                found => return Ok(found),
            }
        }

        // 3. Peer-scoped direct folders under `{mount}/{username}`.
        if is_plain_segment(username)
            && let Some(user_root) = real_dir_beneath(&mount.join(username), &mounts)?
        {
            if parts.len() >= 3
                && let Some(dir) = real_dir_beneath(
                    &user_root
                        .join(parts[parts.len() - 3])
                        .join(parts[parts.len() - 2]),
                    &mounts,
                )?
            {
                match find_numbered_in_dir(
                    &dir,
                    &basename_nfc,
                    want_size,
                    ended_at_ms,
                    &mounts,
                    &mut budget,
                )? {
                    NumberedCopyLookup::NotFound => {}
                    found => return Ok(found),
                }
            }
            if parts.len() >= 2
                && let Some(dir) =
                    real_dir_beneath(&user_root.join(parts[parts.len() - 2]), &mounts)?
            {
                match find_numbered_in_dir(
                    &dir,
                    &basename_nfc,
                    want_size,
                    ended_at_ms,
                    &mounts,
                    &mut budget,
                )? {
                    NumberedCopyLookup::NotFound => {}
                    found => return Ok(found),
                }
            }
            if parts.len() == 1 {
                match find_numbered_in_dir(
                    &user_root,
                    &basename_nfc,
                    want_size,
                    ended_at_ms,
                    &mounts,
                    &mut budget,
                )? {
                    NumberedCopyLookup::NotFound => {}
                    found => return Ok(found),
                }
            }
        }

        // 4. Flat layout `{mount}` only when `parts.len() == 1`.
        if parts.len() == 1 {
            match find_numbered_in_dir(
                &mount,
                &basename_nfc,
                want_size,
                ended_at_ms,
                &mounts,
                &mut budget,
            )? {
                NumberedCopyLookup::NotFound => {}
                found => return Ok(found),
            }
        }

        // 5. Top-level sanitized leaf `{mount}/{child}` only when
        // `parts.len() >= 2` and `{mount}/{leaf}` does not exist as a real dir.
        if parts.len() >= 2 && exact_leaf.is_none() {
            let leaf = parts[parts.len() - 2];
            let mut children: Vec<PathBuf> = Vec::new();
            for entry in std::fs::read_dir(&mount)? {
                children.push(entry?.path());
            }
            children.sort();
            let mut matches: HashSet<PathBuf> = HashSet::new();
            for child in children {
                if !budget.take() {
                    return Ok(NumberedCopyLookup::Ambiguous);
                }
                let Some(child_name) = child.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if !matches_sanitised_folder(child_name, leaf) {
                    continue;
                }
                let Some(real_dir) = real_dir_beneath(&child, &mounts)? else {
                    continue;
                };
                if !collect_numbered_in_dir(
                    &real_dir,
                    &basename_nfc,
                    want_size,
                    ended_at_ms,
                    &mounts,
                    &mut budget,
                    &mut matches,
                )? {
                    return Ok(NumberedCopyLookup::Ambiguous);
                }
            }
            if let Some(hit) = matches.into_iter().next() {
                return Ok(NumberedCopyLookup::Hit(hit));
            }
        }

        Ok(NumberedCopyLookup::NotFound)
    }
}

fn find_numbered_in_dir(
    real_dir: &Path,
    basename_nfc: &str,
    expected_size: u64,
    ended_at_ms: i64,
    mounts: &[DownloadsFolder],
    budget: &mut EntryBudget,
) -> std::io::Result<NumberedCopyLookup> {
    let mut matches: HashSet<PathBuf> = HashSet::new();
    if !collect_numbered_in_dir(
        real_dir,
        basename_nfc,
        expected_size,
        ended_at_ms,
        mounts,
        budget,
        &mut matches,
    )? {
        return Ok(NumberedCopyLookup::Ambiguous);
    }
    Ok(match matches.into_iter().next() {
        Some(hit) => NumberedCopyLookup::Hit(hit),
        None => NumberedCopyLookup::NotFound,
    })
}

/// Collect in-window numbered copies from `real_dir` into `matches`.
/// Returns `Ok(false)` when entry budget is exhausted or `matches` grows past
/// one entry (caller fails closed as `NumberedCopyLookup::Ambiguous`).
fn collect_numbered_in_dir(
    real_dir: &Path,
    basename_nfc: &str,
    expected_size: u64,
    ended_at_ms: i64,
    mounts: &[DownloadsFolder],
    budget: &mut EntryBudget,
    matches: &mut HashSet<PathBuf>,
) -> std::io::Result<bool> {
    let entries = match std::fs::read_dir(real_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if !budget.take() {
            return Ok(false);
        }
        let file_name = entry.file_name();
        let Some(entry_name) = file_name.to_str() else {
            continue;
        };
        let Some(ticks) = parse_numbered_copy_ticks(entry_name, basename_nfc) else {
            continue;
        };
        let ticks_ms = (ticks - DOTNET_UNIX_EPOCH_TICKS) / TICKS_PER_MS;
        if ticks_ms.abs_diff(ended_at_ms) > NUMBERED_COPY_WINDOW_MS {
            continue;
        }
        if let Some(hit) = check_removal_candidate(&entry.path(), Some(expected_size), mounts)? {
            matches.insert(hit);
            if matches.len() > 1 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_EPOCH_MS: i64 = 1_781_524_800_000;
    const DOTNET_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

    fn ticks_for(ms: i64) -> i64 {
        DOTNET_EPOCH_TICKS + ms * 10_000
    }

    #[cfg(unix)]
    #[test]
    fn locate_numbered_copy_matches_window_and_refuses_ambiguous_wrong_size_symlinks_and_outside_window()
     {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-numbered")
            .expect("scratch");
        let mount = scratch
            .path()
            .canonicalize()
            .expect("canon")
            .join("downloads");
        let outside = scratch
            .path()
            .canonicalize()
            .expect("canon")
            .join("outside");
        std::fs::create_dir_all(&mount).expect("mount");
        std::fs::create_dir_all(&outside).expect("outside");

        let locator = Locator::new(mount.clone(), None);

        // 1. Exact ticks math and ±4999ms / ±5000ms / ±5001ms window boundaries.
        let win_dir = mount.join("Window");
        std::fs::create_dir_all(&win_dir).expect("win dir");
        let exact_copy = win_dir.join(format!("01 Track_{}.flac", ticks_for(TEST_EPOCH_MS)));
        std::fs::write(&exact_copy, b"flac-data").expect("exact");
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\Window\01 Track.flac", 9, TEST_EPOCH_MS)
                .expect("locates"),
            NumberedCopyLookup::Hit(exact_copy.clone())
        );
        // Wrong size, non-positive size/timestamp, and traversal segments fail closed.
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\Window\01 Track.flac", 10, TEST_EPOCH_MS)
                .expect("wrong size"),
            NumberedCopyLookup::NotFound
        );
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\Window\01 Track.flac", 0, TEST_EPOCH_MS)
                .expect("zero size"),
            NumberedCopyLookup::NotFound
        );
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\Window\01 Track.flac", 9, 0)
                .expect("zero ended"),
            NumberedCopyLookup::NotFound
        );
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"..\Window\01 Track.flac", 9, TEST_EPOCH_MS)
                .expect("traversal"),
            NumberedCopyLookup::NotFound
        );
        assert_eq!(
            locator
                .locate_numbered_copy("peer", "Window/01\0Track.flac", 9, TEST_EPOCH_MS)
                .expect("nul"),
            NumberedCopyLookup::NotFound
        );

        // Inside window: +4999ms and -4999ms hit; +5001ms and -5001ms miss.
        assert_eq!(
            locator
                .locate_numbered_copy(
                    "peer",
                    r"@@music\Window\01 Track.flac",
                    9,
                    TEST_EPOCH_MS - 4_999,
                )
                .expect("+4999"),
            NumberedCopyLookup::Hit(exact_copy.clone())
        );
        assert_eq!(
            locator
                .locate_numbered_copy(
                    "peer",
                    r"@@music\Window\01 Track.flac",
                    9,
                    TEST_EPOCH_MS + 4_999,
                )
                .expect("-4999"),
            NumberedCopyLookup::Hit(exact_copy.clone())
        );
        assert_eq!(
            locator
                .locate_numbered_copy(
                    "peer",
                    r"@@music\Window\01 Track.flac",
                    9,
                    TEST_EPOCH_MS - 5_001,
                )
                .expect("+5001"),
            NumberedCopyLookup::NotFound
        );
        assert_eq!(
            locator
                .locate_numbered_copy(
                    "peer",
                    r"@@music\Window\01 Track.flac",
                    9,
                    TEST_EPOCH_MS + 5_001,
                )
                .expect("-5001"),
            NumberedCopyLookup::NotFound
        );

        // Leading-zero ticks and pre-Unix-epoch ticks are rejected.
        let bad_ticks_dir = mount.join("BadTicks");
        std::fs::create_dir_all(&bad_ticks_dir).expect("bad ticks");
        std::fs::write(
            bad_ticks_dir.join(format!("01_{:0>20}.flac", ticks_for(TEST_EPOCH_MS))),
            b"flac-data",
        )
        .expect("leading zero");
        std::fs::write(
            bad_ticks_dir.join(format!("01_{}.flac", DOTNET_EPOCH_TICKS - 1)),
            b"flac-data",
        )
        .expect("pre epoch");
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\BadTicks\01.flac", 9, TEST_EPOCH_MS)
                .expect("bad ticks"),
            NumberedCopyLookup::NotFound
        );

        // Extensionless and NFC-equivalent filenames match.
        let extless = win_dir.join(format!("Track_{}", ticks_for(TEST_EPOCH_MS)));
        std::fs::write(&extless, b"flac-data").expect("extless");
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\Window\Track", 9, TEST_EPOCH_MS)
                .expect("extless"),
            NumberedCopyLookup::Hit(extless)
        );
        let nfc_copy = win_dir.join(format!("Caf\u{00e9}_{}.flac", ticks_for(TEST_EPOCH_MS)));
        std::fs::write(&nfc_copy, b"flac-data").expect("nfc");
        assert_eq!(
            locator
                .locate_numbered_copy(
                    "peer",
                    "@@music\\Window\\Cafe\u{0301}.flac",
                    9,
                    TEST_EPOCH_MS,
                )
                .expect("nfc"),
            NumberedCopyLookup::Hit(nfc_copy)
        );

        // 2. Priority short-circuit: {mount}/{grand}/{leaf} wins over {mount}/{leaf},
        // and ambiguity in a higher-priority folder short-circuits instead of falling through.
        let grand_leaf = mount.join("Box Set").join("Disc 1");
        let bare_leaf = mount.join("Disc 1");
        let peer_leaf = mount.join("alice").join("Disc 1");
        std::fs::create_dir_all(&grand_leaf).expect("grand leaf");
        std::fs::create_dir_all(&bare_leaf).expect("bare leaf");
        std::fs::create_dir_all(&peer_leaf).expect("peer leaf");
        let grand_copy = grand_leaf.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS)));
        let bare_copy = bare_leaf.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS + 100)));
        let peer_copy = peer_leaf.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS + 200)));
        std::fs::write(&grand_copy, b"flac-data").expect("grand copy");
        std::fs::write(&bare_copy, b"flac-data").expect("bare copy");
        std::fs::write(&peer_copy, b"flac-data").expect("peer copy");
        assert_eq!(
            locator
                .locate_numbered_copy("alice", r"@@music\Box Set\Disc 1\01.flac", 9, TEST_EPOCH_MS,)
                .expect("grand wins"),
            NumberedCopyLookup::Hit(grand_copy)
        );
        // Add a second in-window copy to grand_leaf -> Ambiguous short-circuits (never falls to bare_leaf).
        let grand_copy_2 = grand_leaf.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS + 500)));
        std::fs::write(&grand_copy_2, b"flac-data").expect("grand copy 2");
        assert_eq!(
            locator
                .locate_numbered_copy("alice", r"@@music\Box Set\Disc 1\01.flac", 9, TEST_EPOCH_MS,)
                .expect("ambiguous short-circuits"),
            NumberedCopyLookup::Ambiguous
        );

        // Peer-scoped single-segment and flat single-segment layouts.
        let flat_copy = mount.join(format!("flat_{}.flac", ticks_for(TEST_EPOCH_MS)));
        let peer_flat_copy = mount
            .join("alice")
            .join(format!("peerflat_{}.flac", ticks_for(TEST_EPOCH_MS)));
        std::fs::write(&flat_copy, b"flac-data").expect("flat");
        std::fs::write(&peer_flat_copy, b"flac-data").expect("peer flat");
        assert_eq!(
            locator
                .locate_numbered_copy("alice", "peerflat.flac", 9, TEST_EPOCH_MS)
                .expect("peer flat"),
            NumberedCopyLookup::Hit(peer_flat_copy)
        );
        assert_eq!(
            locator
                .locate_numbered_copy("alice", "flat.flac", 9, TEST_EPOCH_MS)
                .expect("flat"),
            NumberedCopyLookup::Hit(flat_copy)
        );

        // 3. Symlinked file, symlinked leaf folder, and symlinked top-level sanitized folder are all refused.
        let outside_file = outside.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS)));
        std::fs::write(&outside_file, b"flac-data").expect("outside file");
        let symlink_file_dir = mount.join("SymFile");
        std::fs::create_dir_all(&symlink_file_dir).expect("sym file dir");
        std::os::unix::fs::symlink(
            &outside_file,
            symlink_file_dir.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS))),
        )
        .expect("symlink file");
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\SymFile\01.flac", 9, TEST_EPOCH_MS)
                .expect("symlink file refused"),
            NumberedCopyLookup::NotFound
        );

        let outside_album = outside.join("album");
        std::fs::create_dir_all(&outside_album).expect("outside album");
        std::fs::write(
            outside_album.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS))),
            b"flac-data",
        )
        .expect("outside album file");
        std::os::unix::fs::symlink(&outside_album, mount.join("SymLeaf")).expect("symlink leaf");
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\SymLeaf\01.flac", 9, TEST_EPOCH_MS)
                .expect("symlink leaf refused"),
            NumberedCopyLookup::NotFound
        );

        // Top-level sanitized folder symlink: remote `San:Link` matches `San_Link`,
        // which is a symlink to `outside_album` -> must be refused.
        std::os::unix::fs::symlink(&outside_album, mount.join("San_Link"))
            .expect("symlink sanitized");
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\San:Link\01.flac", 9, TEST_EPOCH_MS)
                .expect("symlink sanitized refused"),
            NumberedCopyLookup::NotFound
        );

        // Real top-level sanitized folder matches uniquely; two matching sanitized folders -> Ambiguous.
        let san_real_1 = mount.join("Part_One");
        std::fs::create_dir_all(&san_real_1).expect("san 1");
        let san_copy_1 = san_real_1.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS)));
        std::fs::write(&san_copy_1, b"flac-data").expect("san copy 1");
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\Part:One\01.flac", 9, TEST_EPOCH_MS)
                .expect("sanitized hit"),
            NumberedCopyLookup::Hit(san_copy_1)
        );
        let san_real_2 = mount.join("PartOne");
        std::fs::create_dir_all(&san_real_2).expect("san 2");
        let san_copy_2 = san_real_2.join(format!("01_{}.flac", ticks_for(TEST_EPOCH_MS + 100)));
        std::fs::write(&san_copy_2, b"flac-data").expect("san copy 2");
        assert_eq!(
            locator
                .locate_numbered_copy("peer", r"@@music\Part:One\01.flac", 9, TEST_EPOCH_MS)
                .expect("sanitized ambiguous"),
            NumberedCopyLookup::Ambiguous
        );

        // 4. EACCES error propagation on unreadable album folder.
        let locked = mount.join("Locked");
        std::fs::create_dir_all(&locked).expect("locked");
        let _guard = RestoreMode(locked.clone());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
        if std::fs::read_dir(&locked).is_err() {
            let err = locator
                .locate_numbered_copy("peer", r"@@music\Locked\01.flac", 9, TEST_EPOCH_MS)
                .expect_err("unreadable folder must surface I/O error");
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }
    }
}
