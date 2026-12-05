//! On-disk locator for finished slskd transfers.
//!
//! slskd already knows its filenames (from the search/handle), so each one
//! resolves to its on-disk path via this locator; unresolved files are
//! skipped. Exact spelling is always tried before a normalized alias, and a
//! fuzzy track-number/title fallback runs last. Alias lookup is bounded and
//! fail-closed on purpose: confined to the resolved mount, regular files
//! only, and a hit only when exactly one matching file exists, or when every
//! matching file holds the same bytes (slskd files a repeated download of a
//! track under a numbered name).

use std::collections::HashSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::landing::DownloadsFolder;
use crate::landing::confine::{self, FolderFault, Place};

mod leftovers;
pub use leftovers::{ExtraCopies, ExtraCopy};
pub(crate) use leftovers::{same_folder_name, without_number_suffix};

/// Shared cap for all normalized fallback directory entries.
const MAX_WALK_ENTRIES: usize = 10_000;

/// Most candidates compared byte by byte to see whether they are copies of one
/// file; more stay ambiguous.
const MAX_IDENTICAL_CANDIDATES: usize = 8;

/// Largest file read for that comparison; a bigger one stays ambiguous.
const MAX_COMPARE_BYTES: u64 = 512 * 1024 * 1024;

/// Read size for that comparison.
const COMPARE_CHUNK: usize = 64 * 1024;

/// Locator bound to the configured mounts. Sync filesystem I/O only; the
/// repository offloads every call off the async runtime.
#[derive(Debug, Clone)]
pub struct Locator {
    downloads: DownloadsFolder,
    incomplete_mount: Option<PathBuf>,
}

impl Locator {
    #[must_use]
    pub fn new(downloads: impl Into<DownloadsFolder>, incomplete_mount: Option<PathBuf>) -> Self {
        Self {
            downloads: downloads.into(),
            incomplete_mount,
        }
    }

    /// Resolve a finished transfer inside the mounted slskd downloads
    /// directory.
    ///
    /// When the expected size is known, an exact-named hit whose bytes
    /// mismatch is a stale file from another peer's folder, not this
    /// transfer: steps 1/2/4 skip it (issue #397) and the walk fallbacks refuse
    /// it, falling through to the peer-scoped/size-aware steps or to `None`.
    /// A single non-exact normalized alias still resolves on a size mismatch
    /// (search-advertised sizes are unreliable across a Unicode drift);
    /// final size rejection for that case belongs to the verifier
    /// (`SIZE_MISMATCH`), not the locator. Unknown size keeps the old
    /// name-only behavior everywhere.
    ///
    /// Several candidates left by the alias and fuzzy lookups resolve only when
    /// every one holds the same bytes (slskd keeps a repeated download as a
    /// numbered copy): the first path in sorted order is taken. Copies that
    /// differ, cannot be read, or are too many stay ambiguous (issue #897).
    #[must_use]
    pub fn locate_file(
        &self,
        username: &str,
        remote_filename: &str,
        size: Option<i64>,
    ) -> Option<PathBuf> {
        self.locate_file_inner(username, remote_filename, size, false)
    }

    /// Resolve a finished transfer inside the mounted slskd downloads
    /// directory, strictly requiring a regular non-symlink file whose byte
    /// length matches `expected_size` exactly. Fails closed on non-positive
    /// sizes, metadata errors, symlinks, or truncated/size-mismatched files.
    #[must_use]
    pub fn locate_file_exact(
        &self,
        username: &str,
        remote_filename: &str,
        expected_size: i64,
    ) -> Option<PathBuf> {
        if expected_size <= 0 {
            return None;
        }
        let path = self.locate_file_inner(username, remote_filename, Some(expected_size), true)?;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_file()
            || meta.file_type().is_symlink()
            || meta.len() != expected_size as u64
        {
            return None;
        }
        Some(path)
    }

    fn locate_file_inner(
        &self,
        username: &str,
        remote_filename: &str,
        size: Option<i64>,
        require_exact_size: bool,
    ) -> Option<PathBuf> {
        let parts: Vec<&str> = remote_filename
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if parts.is_empty() || parts.contains(&"..") {
            return None;
        }
        // The admin's root may be a link; the downloads subfolder may not.
        let mount = self.downloads.resolve().ok()?;
        let basename = parts[parts.len() - 1];
        let normalised_basename = normalised_filename(basename);
        let expected_size = size.filter(|size| *size > 0);

        let within_mount = |candidate: &Path| -> Option<PathBuf> {
            // Never through a link, even one that stays inside the mount.
            if is_link(candidate) || candidate.parent().is_some_and(is_link) {
                return None;
            }
            let resolved = candidate.canonicalize().ok()?;
            if !resolved.starts_with(&mount) {
                tracing::warn!("slskd path escapes the downloads mount");
                return None;
            }
            Some(resolved)
        };
        let direct_hit_usable = |candidate: &Path| -> bool {
            // With a known expected size a byte-mismatched same-named file
            // is a stale leftover from another peer's folder (issue #397).
            // Unknown size keeps the old name-only behavior, as does an
            // unreadable size (fail open; the verifier owns that file), unless
            // exact-size verification is requested (which fails closed).
            match expected_size {
                None => !require_exact_size,
                Some(want) => candidate
                    .metadata()
                    .map(|meta| meta.len() as i64 == want)
                    .unwrap_or(!require_exact_size),
            }
        };
        let find_direct_exact = |directory: &Path| -> Option<PathBuf> {
            let candidate = within_mount(&directory.join(basename))?;
            candidate.is_file().then_some(candidate)
        };

        // 0. Parent + disc/sub folder: {mount}/{parts[len-3]}/{parts[len-2]}/{basename}.
        // Checked before leaf-only so `Box Set/Disc 1/01.flac` prefers
        // `{mount}/Box Set/Disc 1/` over an unrelated `{mount}/Disc 1/`.
        if parts.len() >= 3 {
            let grand = mount.join(parts[parts.len() - 3]);
            if !is_link(&grand)
                && let Some(nested) = find_direct_exact(&grand.join(parts[parts.len() - 2]))
                && direct_hit_usable(&nested)
            {
                return Some(nested);
            }
        }
        // 1. slskd's common layout: {mount}/{leaf remote folder}/{filename}.
        if parts.len() >= 2
            && let Some(leaf) = find_direct_exact(&mount.join(parts[parts.len() - 2]))
            && direct_hit_usable(&leaf)
        {
            return Some(leaf);
        }
        // 2. Flat layout: {mount}/{filename}.
        if let Some(flat) = find_direct_exact(&mount)
            && direct_hit_usable(&flat)
        {
            return Some(flat);
        }
        // 3. Peers that file by username: walk {mount}/{username}/ at any
        // depth (scoped so a same-named track from another peer cannot
        // be picked up), preferring candidates whose parent folders match
        // the remote path suffix before bare basename fallback.
        let user_root = if username.is_empty() {
            None
        } else {
            within_mount(&mount.join(username)).filter(|root| root.is_dir())
        };
        if let Some(root) = &user_root
            && let Some(hit) = walk_find_preferring_parents(root, &mount, &parts, &|entry| {
                if entry.file_name() != basename {
                    return false;
                }
                if require_exact_size {
                    expected_size.is_some_and(|want| {
                        entry
                            .metadata()
                            .is_ok_and(|meta| meta.is_file() && meta.len() as i64 == want)
                    })
                } else {
                    true
                }
            })
        {
            return Some(hit);
        }
        // 4. slskd may have sanitised the folder name; scan one level down
        // for it. A size-mismatched hit is skipped, not returned (issue #397).
        if let Ok(children) = sorted_children(&mount) {
            for child in children {
                let Some(child_root) = within_mount(&child) else {
                    continue;
                };
                if !child_root.is_dir() {
                    continue;
                }
                if let Some(candidate) = find_direct_exact(&child_root)
                    && direct_hit_usable(&candidate)
                {
                    return Some(candidate);
                }
            }
        }
        // 5. Last resort: slskd may have sanitised the filename. An exact
        // byte-size match under the peer's folder recovers it; this stays
        // peer-scoped because a size-only walk across peers is unsafe.
        if let (Some(want), Some(root)) = (expected_size, &user_root)
            && root.is_dir()
        {
            let hit = walk_find_preferring_parents(root, &mount, &parts, &|entry| {
                entry
                    .metadata()
                    .map(|meta| meta.len() as i64 == want)
                    .unwrap_or(false)
            });
            if hit.is_some() {
                return hit;
            }
        }
        // 6. Whole-mount exact-name fallback for a file nested deeper than
        // the cheap steps look. Validates byte size when known and prefers
        // candidates matching the remote parent folders.
        let hit = walk_find_preferring_parents(&mount, &mount, &parts, &|entry| {
            if entry.file_name() != basename {
                return false;
            }
            match expected_size {
                None => true,
                Some(want) => entry
                    .metadata()
                    .map(|meta| meta.len() as i64 == want)
                    .unwrap_or(false),
            }
        });
        if hit.is_some() {
            return hit;
        }

        // 7. NFC alias fallback. Every normalized phase shares one budget.
        // The peer scope runs before the whole mount so an alias cannot
        // cross peers merely because an unrelated same-sized file happens to
        // be encountered first.
        let mut budget = EntryBudget::new(MAX_WALK_ENTRIES);
        if parts.len() >= 3 {
            let grand = mount.join(parts[parts.len() - 3]);
            if !is_link(&grand) {
                match find_normalised_in_directory(
                    &grand.join(parts[parts.len() - 2]),
                    &mount,
                    &normalised_basename,
                    expected_size,
                    &mut budget,
                ) {
                    AliasOutcome::Hit(path) => return Some(path),
                    AliasOutcome::FailClosed(kind, count) => {
                        log_unlocatable(&mount, basename, size, kind, count);
                        return None;
                    }
                    AliasOutcome::NotFound => {}
                }
            }
        }
        if parts.len() >= 2 {
            match find_normalised_in_directory(
                &mount.join(parts[parts.len() - 2]),
                &mount,
                &normalised_basename,
                expected_size,
                &mut budget,
            ) {
                AliasOutcome::Hit(path) => return Some(path),
                AliasOutcome::FailClosed(kind, count) => {
                    log_unlocatable(&mount, basename, size, kind, count);
                    return None;
                }
                AliasOutcome::NotFound => {}
            }
        }
        match find_normalised_in_directory(
            &mount,
            &mount,
            &normalised_basename,
            expected_size,
            &mut budget,
        ) {
            AliasOutcome::Hit(path) => return Some(path),
            AliasOutcome::FailClosed(kind, count) => {
                log_unlocatable(&mount, basename, size, kind, count);
                return None;
            }
            AliasOutcome::NotFound => {}
        }
        if let Some(root) = &user_root
            && root.is_dir()
        {
            match walk_find_normalised(
                root,
                &mount,
                &parts,
                basename,
                &normalised_basename,
                expected_size,
                require_exact_size,
                &mut budget,
            ) {
                AliasOutcome::Hit(path) => return Some(path),
                AliasOutcome::FailClosed(kind, count) => {
                    log_unlocatable(&mount, basename, size, kind, count);
                    return None;
                }
                AliasOutcome::NotFound => {}
            }
        }
        match walk_find_normalised(
            &mount,
            &mount,
            &parts,
            basename,
            &normalised_basename,
            expected_size,
            require_exact_size,
            &mut budget,
        ) {
            AliasOutcome::Hit(path) => return Some(path),
            AliasOutcome::FailClosed(kind, count) => {
                log_unlocatable(&mount, basename, size, kind, count);
                return None;
            }
            AliasOutcome::NotFound => {}
        }

        // 8-9. Fuzzy basename fallback for peers that advertise a flat
        // "Artist - Album - NN - Title" name while slskd files the download
        // as "NN. Title" inside an album folder (issue #229).
        // Fail-closed like the NFC phases: confined to the mount, regular
        // files only, sharing the same budget, a hit only when exactly one
        // candidate matches or every candidate holds the same bytes. The peer
        // scope runs first; the mount-wide sweep stays behind a mandatory exact
        // byte-size gate.
        let expected_key = fuzzy_file_key(basename);
        if let Some(root) = &user_root
            && root.is_dir()
        {
            match walk_find_fuzzy(
                root,
                &mount,
                &expected_key,
                expected_size,
                require_exact_size,
                &mut budget,
            ) {
                AliasOutcome::Hit(path) => return Some(path),
                AliasOutcome::FailClosed(kind, count) => {
                    log_unlocatable(&mount, basename, size, kind, count);
                    return None;
                }
                AliasOutcome::NotFound => {}
            }
        }
        if expected_size.is_some() {
            match walk_find_fuzzy(
                &mount,
                &mount,
                &expected_key,
                expected_size,
                true,
                &mut budget,
            ) {
                AliasOutcome::Hit(path) => return Some(path),
                AliasOutcome::FailClosed(kind, count) => {
                    log_unlocatable(&mount, basename, size, kind, count);
                    return None;
                }
                AliasOutcome::NotFound => {}
            }
        }

        log_unlocatable(&mount, basename, size, FailKind::None, 0);
        None
    }

    /// Resolve an enqueued file inside the mounted slskd downloads directory
    /// for post-settle deletion.
    ///
    /// Strictly fail-closed: never uses loose whole-mount name-only or fuzzy
    /// walks, and surfaces non-`NotFound` filesystem errors (such as `EACCES`
    /// or `EIO`) so an unreadable folder never looks already cleaned. Every
    /// candidate must sit inside `self.downloads` via [`confine::place`] (no
    /// symlinks anywhere below the root), be a regular file, and match `size`
    /// whenever positive.
    pub fn locate_for_removal(
        &self,
        username: &str,
        remote_filename: &str,
        size: Option<i64>,
    ) -> std::io::Result<Option<PathBuf>> {
        let parts: Vec<&str> = remote_filename
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if parts.is_empty() || parts.contains(&"..") || parts.iter().any(|part| part.contains('\0'))
        {
            return Ok(None);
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
        let basename = parts[parts.len() - 1];
        let normalised_basename = normalised_filename(basename);
        let expected_size = size
            .filter(|size| *size > 0)
            .and_then(|size| u64::try_from(size).ok());
        let mounts = [self.downloads.clone()];
        let mut budget = EntryBudget::new(MAX_WALK_ENTRIES);

        // 1. Parent + disc/sub folder `{mount}/{parts[len-3]}/{parts[len-2]}/{basename}`
        // plus unique NFC alias in that folder (checked before leaf-only so
        // `Box Set/Disc 1/01.flac` prefers `{mount}/Box Set/Disc 1/` over an
        // unrelated `{mount}/Disc 1/`).
        if parts.len() >= 3
            && let Some(dir) = real_dir_beneath(
                &mount
                    .join(parts[parts.len() - 3])
                    .join(parts[parts.len() - 2]),
                &mounts,
            )?
        {
            match find_removal_in_real_directory(
                &dir,
                basename,
                &normalised_basename,
                expected_size,
                &mounts,
                &mut budget,
            )? {
                RemovalLookup::Hit(path) => return Ok(Some(path)),
                RemovalLookup::FailClosed => return Ok(None),
                RemovalLookup::NotFound => {}
            }
        }

        // 2. Exact leaf folder `{mount}/{parts[len-2]}/{basename}` plus unique
        // NFC alias inside that exact folder only.
        let exact_leaf = if parts.len() >= 2 {
            real_dir_beneath(&mount.join(parts[parts.len() - 2]), &mounts)?
        } else {
            None
        };
        if let Some(leaf_dir) = &exact_leaf {
            match find_removal_in_real_directory(
                leaf_dir,
                basename,
                &normalised_basename,
                expected_size,
                &mounts,
                &mut budget,
            )? {
                RemovalLookup::Hit(path) => return Ok(Some(path)),
                RemovalLookup::FailClosed => return Ok(None),
                RemovalLookup::NotFound => {}
            }
        }

        // 3. Peer-scoped probes under `{mount}/{username}/` when `username` is
        // a plain segment and a real directory beneath `mount`:
        //   - direct `{mount}/{username}/{parts[len-3]}/{parts[len-2]}/{basename}`
        //   - direct `{mount}/{username}/{parts[len-2]}/{basename}`
        //   - bounded walk ONLY when `expected_size.is_some()` and (when
        //     `parts.len() >= 2`) immediate parent matches `leaf` or its
        //     sanitized/NFC form, unique across exact and NFC.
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
                match find_removal_in_real_directory(
                    &dir,
                    basename,
                    &normalised_basename,
                    expected_size,
                    &mounts,
                    &mut budget,
                )? {
                    RemovalLookup::Hit(path) => return Ok(Some(path)),
                    RemovalLookup::FailClosed => return Ok(None),
                    RemovalLookup::NotFound => {}
                }
            }
            if parts.len() >= 2
                && let Some(dir) =
                    real_dir_beneath(&user_root.join(parts[parts.len() - 2]), &mounts)?
            {
                match find_removal_in_real_directory(
                    &dir,
                    basename,
                    &normalised_basename,
                    expected_size,
                    &mounts,
                    &mut budget,
                )? {
                    RemovalLookup::Hit(path) => return Ok(Some(path)),
                    RemovalLookup::FailClosed => return Ok(None),
                    RemovalLookup::NotFound => {}
                }
            }
            if expected_size.is_some() {
                let required_leaf = (parts.len() >= 2).then_some(parts[parts.len() - 2]);
                match walk_removal_peer(
                    &user_root,
                    required_leaf,
                    basename,
                    &normalised_basename,
                    expected_size,
                    &mounts,
                    &mut budget,
                )? {
                    RemovalLookup::Hit(path) => return Ok(Some(path)),
                    RemovalLookup::FailClosed => return Ok(None),
                    RemovalLookup::NotFound => {}
                }
            }
        }

        // 4. Flat layout `{mount}/{basename}` ONLY when `parts.len() == 1`.
        if parts.len() == 1
            && let Some(hit) =
                check_removal_candidate(&mount.join(basename), expected_size, &mounts)?
        {
            return Ok(Some(hit));
        }

        // 5. Sanitized top-level folder scan `{mount}/{child}/{basename}` ONLY
        // when `parts.len() >= 2`, `{mount}/{leaf}` does not exist as a real
        // directory, `expected_size.is_some()`, `child` matches a sanitized or
        // NFC form of `leaf`, and the hit is unique across the mount.
        if parts.len() >= 2 && exact_leaf.is_none() && expected_size.is_some() {
            let leaf = parts[parts.len() - 2];
            let mut children: Vec<PathBuf> = Vec::new();
            for entry in std::fs::read_dir(&mount)? {
                children.push(entry?.path());
            }
            children.sort();
            let mut matches: HashSet<PathBuf> = HashSet::new();
            for child in children {
                if !budget.take() {
                    return Ok(None);
                }
                let Some(child_name) = child.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if !matches_sanitised_folder(child_name, leaf) {
                    continue;
                }
                let meta = match std::fs::symlink_metadata(&child) {
                    Ok(meta) => meta,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                };
                if !meta.file_type().is_dir() {
                    continue;
                }
                if let Some(hit) =
                    check_removal_candidate(&child.join(basename), expected_size, &mounts)?
                {
                    matches.insert(hit);
                    if matches.len() > 1 {
                        return Ok(None);
                    }
                }
            }
            if matches.len() == 1 {
                return Ok(matches.into_iter().next());
            }
        }

        Ok(None)
    }

    /// Find stranded partial bytes by exact basename (then NFC alias at
    /// most) inside the incomplete mount.
    ///
    /// `username` is intentionally ignored: slskd's incomplete layout
    /// (`incomplete/<album>/<file>`) is not username-scoped, so the safe key
    /// is the basename plus exactly-one confinement. No fuzzy phase, no
    /// size-only phase. The expected size is recorded for the log line only:
    /// partial files are short by definition, so an equality gate would
    /// never hit. An unknown size still allows the direct probes but skips
    /// the recursive sweep.
    #[must_use]
    pub fn locate_partial(
        &self,
        _username: &str,
        remote_filename: &str,
        size: Option<i64>,
    ) -> Option<PathBuf> {
        let root_setting = self.incomplete_mount.as_ref()?;
        let parts: Vec<&str> = remote_filename
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if parts.is_empty() || parts.contains(&"..") {
            return None;
        }
        let incomplete = root_setting.canonicalize().ok()?;
        if !incomplete.is_dir() {
            return None;
        }
        let basename = parts[parts.len() - 1];
        let normalised_basename = normalised_filename(basename);

        let within_incomplete = |candidate: &Path| -> Option<PathBuf> {
            let resolved = candidate.canonicalize().ok()?;
            if !resolved.starts_with(&incomplete) {
                tracing::warn!("slskd path escapes the incomplete mount");
                return None;
            }
            Some(resolved)
        };

        // Direct probes: the flat file and the one-level album-dir layout
        // (incomplete/<album>/<file>) slskd most commonly produces.
        let mut direct: HashSet<PathBuf> = HashSet::new();
        if let Some(flat) = within_incomplete(&incomplete.join(basename))
            && flat.is_file()
        {
            direct.insert(flat);
        }
        if let Ok(children) = sorted_children(&incomplete) {
            for child in children {
                let Some(child_root) = within_incomplete(&child) else {
                    continue;
                };
                if !child_root.is_dir() {
                    continue;
                }
                if let Some(candidate) = within_incomplete(&child_root.join(basename))
                    && candidate.is_file()
                {
                    direct.insert(candidate);
                }
            }
        }
        if direct.len() > 1 {
            tracing::warn!(
                basename,
                candidates = direct.len(),
                "slskd partial file not usable from the incomplete mount: ambiguous, refusing to guess"
            );
            return None;
        }
        if let Some(hit) = direct.into_iter().next() {
            return Some(hit);
        }

        if size.is_none_or(|size| size <= 0) {
            return None;
        }

        // Recursive exact-then-NFC sweep with its own budget (never shared
        // with the complete-mount phases, which may already be exhausted).
        // Exactly one basename match resolves; several fail closed.
        let mut budget = EntryBudget::new(MAX_WALK_ENTRIES);
        let mut exact: HashSet<PathBuf> = HashSet::new();
        let mut aliased: HashSet<PathBuf> = HashSet::new();
        let mut stack = vec![incomplete.clone()];
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
        while let Some(current) = stack.pop() {
            let Some(current) = within_incomplete(&current) else {
                continue;
            };
            if !current.is_dir() || !seen_dirs.insert(current.clone()) {
                continue;
            }
            let entries = match std::fs::read_dir(&current) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                if !budget.take() {
                    tracing::warn!(
                        basename,
                        "slskd partial file not usable from the incomplete mount: entry budget exhausted, refusing to guess"
                    );
                    return None;
                }
                let Some(resolved) = within_incomplete(&entry.path()) else {
                    continue;
                };
                if resolved.is_dir() {
                    stack.push(resolved);
                    continue;
                }
                if !resolved.is_file() {
                    continue;
                }
                if entry.file_name() == basename {
                    exact.insert(resolved);
                    if exact.len() > 1 {
                        tracing::warn!(
                            basename,
                            candidates = exact.len(),
                            "slskd partial file not usable from the incomplete mount: ambiguous, refusing to guess"
                        );
                        return None;
                    }
                } else if normalised_filename(&entry.file_name().to_string_lossy())
                    == normalised_basename
                {
                    aliased.insert(resolved);
                }
            }
        }
        if let Some(hit) = exact.into_iter().next() {
            return Some(hit);
        }
        if aliased.len() > 1 {
            tracing::warn!(
                basename,
                candidates = aliased.len(),
                "slskd partial file not usable from the incomplete mount: ambiguous, refusing to guess"
            );
            return None;
        }
        aliased.into_iter().next()
    }
}

fn normalised_filename(value: &str) -> String {
    value.nfc().collect()
}

enum RemovalLookup {
    Hit(PathBuf),
    FailClosed,
    NotFound,
}

fn is_plain_segment(value: &str) -> bool {
    !value.is_empty() && value != "." && value != ".." && !value.contains(['/', '\\', '\0'])
}

fn is_illegal_dir_char(ch: char) -> bool {
    matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_control()
}

/// Whether an on-disk folder name matches a remote folder name directly,
/// after NFC normalization, or after illegal-character sanitization
/// (replacing `<>:"/\|?*` / ASCII control characters with `_` or removing
/// them, optionally trimming trailing dots and spaces).
fn matches_sanitised_folder(disk_name: &str, remote_leaf: &str) -> bool {
    let disk_nfc = normalised_filename(disk_name);
    let remote_nfc = normalised_filename(remote_leaf);
    if disk_nfc.is_empty() || remote_nfc.is_empty() {
        return false;
    }
    if disk_nfc == remote_nfc {
        return true;
    }
    let replaced: String = remote_nfc
        .chars()
        .map(|ch| if is_illegal_dir_char(ch) { '_' } else { ch })
        .collect();
    let stripped: String = remote_nfc
        .chars()
        .filter(|ch| !is_illegal_dir_char(*ch))
        .collect();
    let matches_trimmed = |value: &str| {
        let trimmed = value.trim_end_matches(['.', ' ']);
        !trimmed.is_empty() && disk_nfc == trimmed
    };
    disk_nfc == replaced
        || (!stripped.is_empty() && disk_nfc == stripped)
        || matches_trimmed(&remote_nfc)
        || matches_trimmed(&replaced)
        || matches_trimmed(&stripped)
}

fn real_dir_beneath(
    directory: &Path,
    mounts: &[DownloadsFolder],
) -> std::io::Result<Option<PathBuf>> {
    let Place::Inside(real_dir) = confine::place(directory, mounts) else {
        return Ok(None);
    };
    match std::fs::symlink_metadata(&real_dir) {
        Ok(meta) if meta.file_type().is_dir() => Ok(Some(real_dir)),
        Ok(_) => Ok(None),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ENOTDIR) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn check_removal_candidate(
    candidate: &Path,
    expected_size: Option<u64>,
    mounts: &[DownloadsFolder],
) -> std::io::Result<Option<PathBuf>> {
    let Place::Inside(resolved) = confine::place(candidate, mounts) else {
        return Ok(None);
    };
    let meta = match std::fs::symlink_metadata(&resolved) {
        Ok(meta) => meta,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ENOTDIR) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    if let Some(want) = expected_size
        && meta.len() != want
    {
        return Ok(None);
    }
    Ok(Some(resolved))
}

fn find_removal_in_real_directory(
    real_dir: &Path,
    basename: &str,
    normalised_basename: &str,
    expected_size: Option<u64>,
    mounts: &[DownloadsFolder],
    budget: &mut EntryBudget,
) -> std::io::Result<RemovalLookup> {
    if let Some(hit) = check_removal_candidate(&real_dir.join(basename), expected_size, mounts)? {
        return Ok(RemovalLookup::Hit(hit));
    }
    let entries = match std::fs::read_dir(real_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RemovalLookup::NotFound);
        }
        Err(error) => return Err(error),
    };
    let mut matches: HashSet<PathBuf> = HashSet::new();
    for entry in entries {
        let entry = entry?;
        if !budget.take() {
            return Ok(RemovalLookup::FailClosed);
        }
        if normalised_filename(&entry.file_name().to_string_lossy()) != normalised_basename {
            continue;
        }
        if let Some(hit) = check_removal_candidate(&entry.path(), expected_size, mounts)? {
            matches.insert(hit);
            if matches.len() > 1 {
                return Ok(RemovalLookup::FailClosed);
            }
        }
    }
    Ok(match matches.into_iter().next() {
        Some(hit) => RemovalLookup::Hit(hit),
        None => RemovalLookup::NotFound,
    })
}

fn walk_removal_peer(
    user_root: &Path,
    required_leaf: Option<&str>,
    basename: &str,
    normalised_basename: &str,
    expected_size: Option<u64>,
    mounts: &[DownloadsFolder],
    budget: &mut EntryBudget,
) -> std::io::Result<RemovalLookup> {
    let mut stack = vec![user_root.to_path_buf()];
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut matches: HashSet<PathBuf> = HashSet::new();
    while let Some(current) = stack.pop() {
        if !seen_dirs.insert(current.clone()) {
            continue;
        }
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let parent_matches = match required_leaf {
            None => true,
            Some(leaf) => {
                current != user_root
                    && current
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|dir_name| matches_sanitised_folder(dir_name, leaf))
            }
        };
        for entry in entries {
            let entry = entry?;
            if !budget.take() {
                return Ok(RemovalLookup::FailClosed);
            }
            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.file_type().is_dir() {
                stack.push(path);
                continue;
            }
            if !parent_matches || !meta.file_type().is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let name_matches = file_name == basename
                || normalised_filename(&file_name.to_string_lossy()) == normalised_basename;
            if !name_matches {
                continue;
            }
            if let Some(hit) = check_removal_candidate(&path, expected_size, mounts)? {
                matches.insert(hit);
                if matches.len() > 1 {
                    return Ok(RemovalLookup::FailClosed);
                }
            }
        }
    }
    Ok(match matches.into_iter().next() {
        Some(hit) => RemovalLookup::Hit(hit),
        None => RemovalLookup::NotFound,
    })
}

fn sorted_children(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut children: Vec<PathBuf> = std::fs::read_dir(dir)?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    children.sort();
    Ok(children)
}

/// Shared cap for normalized fallback directory entries.
struct EntryBudget {
    remaining: usize,
}

impl EntryBudget {
    fn new(limit: usize) -> Self {
        Self { remaining: limit }
    }

    fn take(&mut self) -> bool {
        if self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailKind {
    Ambiguous,
    Budget,
    None,
}

#[derive(Debug, PartialEq, Eq)]
enum AliasOutcome {
    Hit(PathBuf),
    FailClosed(FailKind, usize),
    NotFound,
}

/// How many trailing remote parent folders `candidate` matches (2 when both
/// grandparent and immediate parent match, 1 when immediate parent matches,
/// 0 otherwise).
fn parent_suffix_rank(candidate: &Path, parts: &[&str]) -> usize {
    if parts.len() < 2 {
        return 0;
    }
    let Some(parent_name) = candidate
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy())
    else {
        return 0;
    };
    if !matches_sanitised_folder(&parent_name, parts[parts.len() - 2]) {
        return 0;
    }
    if parts.len() >= 3
        && let Some(grand_name) = candidate
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy())
        && matches_sanitised_folder(&grand_name, parts[parts.len() - 3])
    {
        return 2;
    }
    1
}

/// Find the best matching regular file under `root`, preferring candidates
/// whose trailing parent folder(s) match `parts` over bare basename hits.
/// Bounded, confined to the resolved mount, and keyed by resolved directory
/// paths so in-mount symlink loops cannot revisit forever.
fn walk_find_preferring_parents(
    root: &Path,
    mount: &Path,
    parts: &[&str],
    predicate: &dyn Fn(&std::fs::DirEntry) -> bool,
) -> Option<PathBuf> {
    let mount = mount.canonicalize().ok()?;
    let root = root.canonicalize().ok()?;
    if !root.starts_with(&mount) || !root.is_dir() {
        return None;
    }
    let mut stack = vec![root];
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen = 0;
    let mut best: Option<(usize, PathBuf)> = None;
    let max_possible_rank = if parts.len() >= 3 {
        2
    } else if parts.len() >= 2 {
        1
    } else {
        0
    };
    while let Some(current) = stack.pop() {
        let current = current.canonicalize().ok()?;
        if !current.starts_with(&mount) || !current.is_dir() || !seen_dirs.insert(current.clone()) {
            continue;
        }
        let entries = std::fs::read_dir(&current).ok()?;
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_WALK_ENTRIES {
                return best.map(|(_, path)| path);
            }
            if is_link(&entry.path()) {
                continue;
            }
            let resolved = entry.path().canonicalize().ok()?;
            if !resolved.starts_with(&mount) {
                continue;
            }
            if resolved.is_dir() {
                stack.push(resolved);
                continue;
            }
            if !resolved.is_file() || !predicate(&entry) {
                continue;
            }
            let rank = parent_suffix_rank(&resolved, parts);
            if max_possible_rank == 0 {
                return Some(resolved);
            }
            let replace = match &best {
                None => true,
                Some((best_rank, best_path)) => {
                    rank > *best_rank || (rank == *best_rank && resolved < *best_path)
                }
            };
            if replace {
                best = Some((rank, resolved));
            }
        }
    }
    best.map(|(_, path)| path)
}

/// Whether `path` is itself a symbolic link. A finished download is never
/// read through one: the target could be another download's file.
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn confined_file(mount: &Path, candidate: &Path) -> Option<PathBuf> {
    if is_link(candidate) {
        return None;
    }
    let resolved = candidate.canonicalize().ok()?;
    if !resolved.starts_with(mount) || !resolved.is_file() {
        return None;
    }
    Some(resolved)
}

/// One immediate normalized alias in `directory`, or ambiguity/exhaustion.
fn find_normalised_in_directory(
    directory: &Path,
    mount: &Path,
    normalised_basename: &str,
    expected_size: Option<i64>,
    budget: &mut EntryBudget,
) -> AliasOutcome {
    let root = match directory.canonicalize() {
        Ok(resolved) if resolved.starts_with(mount) && resolved.is_dir() => resolved,
        _ => return AliasOutcome::NotFound,
    };
    let mut matches: HashSet<PathBuf> = HashSet::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(_) => return AliasOutcome::NotFound,
    };
    for entry in entries.flatten() {
        if !budget.take() {
            return AliasOutcome::FailClosed(FailKind::Budget, 0);
        }
        let Some(resolved) = confined_file(mount, &entry.path()) else {
            continue;
        };
        if normalised_filename(&entry.file_name().to_string_lossy()) != normalised_basename {
            continue;
        }
        if let Some(want) = expected_size
            && resolved.metadata().map(|meta| meta.len() as i64).ok() != Some(want)
        {
            continue;
        }
        matches.insert(resolved);
        if matches.len() > MAX_IDENTICAL_CANDIDATES {
            return AliasOutcome::FailClosed(FailKind::Ambiguous, matches.len());
        }
    }
    pick_identical(mount, matches)
}

/// One normalized alias under `root`, confined and loop-safe. When the
/// size-gated set is empty but the expected size is known, the
/// already-collected in-memory alias set is retried without the size gate:
/// exactly one alias resolves (size rejection is then the verifier's job), zero
/// stays not-found, several fail closed as ambiguous unless they hold the same
/// bytes. The ungated retry keeps
/// non-exact aliases only: an exact-named file whose bytes mismatch is a stale
/// file from another peer's folder (issue #397), never a Unicode-drift alias.
fn pick_unique_preferring_parents(
    mount: &Path,
    matches: HashSet<PathBuf>,
    parts: &[&str],
) -> AliasOutcome {
    let best_rank = matches
        .iter()
        .map(|path| parent_suffix_rank(path, parts))
        .max()
        .unwrap_or(0);
    if best_rank > 0 {
        let preferred: HashSet<PathBuf> = matches
            .into_iter()
            .filter(|path| parent_suffix_rank(path, parts) == best_rank)
            .collect();
        return pick_identical(mount, preferred);
    }
    pick_identical(mount, matches)
}

/// The outcome for candidates that all passed the same name and size tests.
/// One is a hit. Several are a hit only when every one holds exactly the same
/// bytes, as when slskd files a repeated download under a numbered name: the
/// first path in sorted order is then taken. Different bytes, an unreadable
/// file, a non-regular file or link, or too many candidates stay ambiguous.
fn pick_identical(mount: &Path, matches: HashSet<PathBuf>) -> AliasOutcome {
    let mut paths: Vec<PathBuf> = matches.into_iter().collect();
    paths.sort();
    let count = paths.len();
    if count > 1 && (count > MAX_IDENTICAL_CANDIDATES || !all_byte_identical(mount, &paths)) {
        return AliasOutcome::FailClosed(FailKind::Ambiguous, count);
    }
    match paths.into_iter().next() {
        Some(hit) => AliasOutcome::Hit(hit),
        None => AliasOutcome::NotFound,
    }
}

/// Whether every path beneath `mount` opens as a regular file with the same
/// bytes as the first. Opens every candidate through `confine::open_beneath`
/// (no-follow, non-blocking, regular files only), checks all lengths up front,
/// deduplicates hardlinks on Unix, and compares the remaining open handles in
/// lockstep chunks. Any I/O or confinement error is logged and answers `false`.
fn all_byte_identical(mount: &Path, paths: &[PathBuf]) -> bool {
    if paths.len() < 2 || paths.len() > MAX_IDENTICAL_CANDIDATES {
        return false;
    }
    let folders = [mount.to_path_buf()];
    let mut first_file: Option<std::fs::File> = None;
    let mut first_len = 0_u64;
    #[cfg(unix)]
    let mut seen_inodes: Vec<(u64, u64)> = Vec::with_capacity(paths.len());
    let mut others: Vec<std::fs::File> = Vec::with_capacity(paths.len() - 1);

    for path in paths {
        let file = match confine::open_beneath(&folders, path) {
            Ok(file) => file,
            Err(err) => {
                log_compare_io_error("open", &err);
                return false;
            }
        };
        let meta = match file.metadata() {
            Ok(meta) => meta,
            Err(err) => {
                log_compare_io_error("stat", &err);
                return false;
            }
        };
        let len = meta.len();
        if len > MAX_COMPARE_BYTES {
            return false;
        }
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt as _;
            (meta.dev(), meta.ino())
        };
        if first_file.is_none() {
            first_len = len;
            #[cfg(unix)]
            seen_inodes.push(inode);
            first_file = Some(file);
            continue;
        }
        if len != first_len {
            return false;
        }
        #[cfg(unix)]
        if seen_inodes.contains(&inode) {
            continue;
        } else {
            seen_inodes.push(inode);
        }
        others.push(file);
    }

    let Some(mut first) = first_file else {
        return false;
    };
    if others.is_empty() {
        return true;
    }

    let mut first_chunk = vec![0_u8; COMPARE_CHUNK];
    let mut other_chunk = vec![0_u8; COMPARE_CHUNK];
    let mut read_total = 0_u64;
    loop {
        let first_read = match fill_chunk(&mut first, &mut first_chunk) {
            Ok(read) => read,
            Err(err) => {
                log_compare_io_error("read", &err);
                return false;
            }
        };
        if first_read == 0 {
            if read_total != first_len {
                return false;
            }
            for other in &mut others {
                match fill_chunk(other, &mut other_chunk[..1]) {
                    Ok(0) => {}
                    Ok(_) => return false,
                    Err(err) => {
                        log_compare_io_error("read", &err);
                        return false;
                    }
                }
            }
            return true;
        }
        read_total = read_total.saturating_add(first_read as u64);
        if read_total > MAX_COMPARE_BYTES || read_total > first_len {
            return false;
        }
        for other in &mut others {
            let other_read = match fill_chunk(other, &mut other_chunk[..first_read]) {
                Ok(read) => read,
                Err(err) => {
                    log_compare_io_error("read", &err);
                    return false;
                }
            };
            if other_read != first_read || other_chunk[..other_read] != first_chunk[..first_read] {
                return false;
            }
        }
    }
}

/// Log an I/O or confinement failure from [`all_byte_identical`] without
/// exposing candidate paths, usernames, or raw error text.
fn log_compare_io_error(stage: &'static str, err: &std::io::Error) {
    if droppedneedle_kernel::beneath::met_a_link(err) {
        tracing::warn!(
            stage,
            "slskd identical-copy check met a link beneath the downloads mount; refusing candidate"
        );
    } else {
        tracing::debug!(
            stage,
            error_kind = ?err.kind(),
            "slskd identical-copy check could not read candidate"
        );
    }
}

/// Fill `chunk` from `file`, stopping early only at the end of the file.
fn fill_chunk(file: &mut std::fs::File, chunk: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < chunk.len() {
        match file.read(&mut chunk[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

#[allow(clippy::too_many_arguments)]
fn walk_find_normalised(
    root: &Path,
    mount: &Path,
    parts: &[&str],
    basename: &str,
    normalised_basename: &str,
    expected_size: Option<i64>,
    require_exact_size: bool,
    budget: &mut EntryBudget,
) -> AliasOutcome {
    let root = match root.canonicalize() {
        Ok(resolved) if resolved.starts_with(mount) && resolved.is_dir() => resolved,
        _ => return AliasOutcome::NotFound,
    };
    let mut stack = vec![root];
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut matches: HashSet<PathBuf> = HashSet::new();
    let mut ungated: HashSet<PathBuf> = HashSet::new();
    while let Some(current) = stack.pop() {
        let current = match current.canonicalize() {
            Ok(resolved) => resolved,
            Err(_) => continue,
        };
        if !current.starts_with(mount) || !current.is_dir() || !seen_dirs.insert(current.clone()) {
            continue;
        }
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if !budget.take() {
                return AliasOutcome::FailClosed(FailKind::Budget, 0);
            }
            let resolved = match entry.path().canonicalize() {
                Ok(resolved) if resolved.starts_with(mount) && !is_link(&entry.path()) => resolved,
                _ => continue,
            };
            if resolved.is_dir() {
                stack.push(resolved);
                continue;
            }
            if !resolved.is_file() {
                continue;
            }
            if normalised_filename(&entry.file_name().to_string_lossy()) != normalised_basename {
                continue;
            }
            if expected_size.is_none() {
                matches.insert(resolved);
            } else {
                let want = expected_size.unwrap_or(0);
                if entry.file_name() != basename {
                    ungated.insert(resolved.clone());
                }
                if resolved.metadata().map(|meta| meta.len() as i64).ok() != Some(want) {
                    continue;
                }
                matches.insert(resolved);
            }
        }
    }
    match pick_unique_preferring_parents(mount, matches, parts) {
        AliasOutcome::NotFound if expected_size.is_some() && !require_exact_size => {
            pick_unique_preferring_parents(mount, ungated, parts)
        }
        outcome => outcome,
    }
}

/// Log a fail-closed miss with the minimal shape:
/// basename, size (or "unknown"), and the top-level entry count only.
/// Never candidate paths, usernames, hosts, secrets, remote full paths, or
/// exception text.
fn log_unlocatable(mount: &Path, basename: &str, size: Option<i64>, kind: FailKind, count: usize) {
    let top_level = std::fs::read_dir(mount)
        .map(|entries| entries.count() as i64)
        .unwrap_or(-1);
    let size_label = size.unwrap_or(0);
    match kind {
        FailKind::Budget => tracing::warn!(
            basename,
            size_label,
            top_level,
            "slskd file not locatable on the downloads mount: entry budget exhausted, refusing to guess"
        ),
        FailKind::Ambiguous => tracing::warn!(
            basename,
            size_label,
            top_level,
            count,
            "slskd file not locatable on the downloads mount: ambiguous, refusing to guess"
        ),
        FailKind::None => tracing::warn!(
            basename,
            size_label,
            top_level,
            "slskd file not locatable on the downloads mount: the on-disk layout may nest deeper or sanitise names beyond what get_file_path handles"
        ),
    }
}

/// `(track_number, title_core, extension)` split of a download basename
/// (issue #229).
#[derive(Debug, Clone, PartialEq, Eq)]
struct FuzzyKey {
    track: Option<u32>,
    core: String,
    extension: String,
}

fn fuzzy_file_key(basename: &str) -> FuzzyKey {
    let normalised: String = basename.nfc().collect::<String>().to_lowercase();
    let (stem, extension) = match normalised.rfind('.') {
        Some(dot) if dot > 0 => (
            normalised[..dot].to_owned(),
            normalised[dot + 1..].to_owned(),
        ),
        _ => (normalised.clone(), String::new()),
    };
    // Split on dashes/underscores; strip an `Artist - Album` prefix up to a
    // standalone track-number segment, else from the first NN token.
    let segments: Vec<&str> = stem
        .split(['-', '\u{2013}', '\u{2014}', '_'])
        .map(str::trim)
        .collect();
    let mut remainder = stem.clone();
    let mut stripped = false;
    for (index, segment) in segments.iter().enumerate() {
        let trimmed = segment.trim_end_matches('.');
        if !trimmed.is_empty()
            && trimmed.len() <= 3
            && trimmed.chars().all(|ch| ch.is_ascii_digit())
        {
            remainder = stem
                .split(['-', '\u{2013}', '\u{2014}', '_'])
                .skip(index)
                .collect::<Vec<_>>()
                .join("-");
            stripped = true;
            break;
        }
    }
    if !stripped {
        // Fall back to the first NN token.
        let chars: Vec<char> = stem.chars().collect();
        let mut index = 0;
        while index < chars.len() {
            if chars[index].is_ascii_digit() {
                let mut end = index;
                while end < chars.len() && chars[end].is_ascii_digit() && end - index < 3 {
                    end += 1;
                }
                let before_ok = index == 0 || !chars[index - 1].is_alphanumeric();
                let after_ok = end >= chars.len() || !chars[end].is_alphanumeric();
                if before_ok && after_ok {
                    let byte: usize = chars[..index].iter().map(|ch| ch.len_utf8()).sum();
                    remainder = stem[byte..].to_owned();
                    break;
                }
                index = end;
            } else {
                index += 1;
            }
        }
    }
    let remainder = remainder.trim().to_owned();
    // Split a leading track token (`^\d{1,3}\b` over `[.-_\s]*`).
    let mut track = None;
    let mut title_part = remainder.as_str();
    let leading: String = remainder
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    if !leading.is_empty() && leading.len() <= 3 {
        let after_digits = &remainder[leading.len()..];
        let boundary_ok = after_digits
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_');
        if boundary_ok {
            track = leading.parse().ok();
            title_part = after_digits
                .trim_start_matches(['.', '-', '_'])
                .trim_start();
        }
    }
    let core: String = title_part
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect();
    FuzzyKey {
        track,
        core,
        extension,
    }
}

fn fuzzy_keys_match(expected: &FuzzyKey, candidate_name: &str) -> bool {
    let candidate = fuzzy_file_key(candidate_name);
    if expected.extension != candidate.extension {
        return false;
    }
    if let (Some(want), Some(have)) = (expected.track, candidate.track)
        && want != have
    {
        return false;
    }
    if expected.core.is_empty() || candidate.core.is_empty() {
        return false;
    }
    let (short, long) = if expected.core.len() <= candidate.core.len() {
        (&expected.core, &candidate.core)
    } else {
        (&candidate.core, &expected.core)
    };
    // Both cores non-trivial; the shorter contained in the longer.
    short.chars().count() >= 2 && long.contains(short)
}

/// Collect fuzzy basename matches under `root`, confined and loop-safe.
/// `require_size` gates the mount-wide sweep on a known expected size.
fn walk_find_fuzzy(
    root: &Path,
    mount: &Path,
    expected: &FuzzyKey,
    expected_size: Option<i64>,
    require_size: bool,
    budget: &mut EntryBudget,
) -> AliasOutcome {
    let root = match root.canonicalize() {
        Ok(resolved) if resolved.starts_with(mount) && resolved.is_dir() => resolved,
        _ => return AliasOutcome::NotFound,
    };
    let mut stack = vec![root];
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut matches: HashSet<PathBuf> = HashSet::new();
    while let Some(current) = stack.pop() {
        let current = match current.canonicalize() {
            Ok(resolved) => resolved,
            Err(_) => continue,
        };
        if !current.starts_with(mount) || !current.is_dir() || !seen_dirs.insert(current.clone()) {
            continue;
        }
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if !budget.take() {
                return AliasOutcome::FailClosed(FailKind::Budget, 0);
            }
            let resolved = match entry.path().canonicalize() {
                Ok(resolved) if resolved.starts_with(mount) && !is_link(&entry.path()) => resolved,
                _ => continue,
            };
            if resolved.is_dir() {
                stack.push(resolved);
                continue;
            }
            if !resolved.is_file() {
                continue;
            }
            if !fuzzy_keys_match(expected, &entry.file_name().to_string_lossy()) {
                continue;
            }
            if let Some(want) = expected_size {
                if resolved.metadata().map(|meta| meta.len() as i64).ok() != Some(want) {
                    continue;
                }
            } else if require_size {
                continue;
            }
            matches.insert(resolved);
            if matches.len() > MAX_IDENTICAL_CANDIDATES {
                return AliasOutcome::FailClosed(FailKind::Ambiguous, matches.len());
            }
        }
    }
    pick_identical(mount, matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn locate_for_removal_matches_exact_leaf_disc_peer_flat_and_unique_sanitized() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("locate-removal").expect("scratch");
        let mount = scratch
            .path()
            .canonicalize()
            .expect("scratch path")
            .join("downloads");
        std::fs::create_dir_all(mount.join("OK Computer")).expect("leaf dir");
        std::fs::create_dir_all(mount.join("Box Set/Disc 1")).expect("disc dir");
        std::fs::create_dir_all(mount.join("alice/nested/Vault")).expect("peer dir");
        std::fs::create_dir_all(mount.join("alice/Direct Album")).expect("peer direct dir");
        std::fs::create_dir_all(mount.join("Album_ Sanitised_")).expect("sanitized dir");
        std::fs::create_dir_all(mount.join("Other Album")).expect("other dir");

        let leaf_file = mount.join("OK Computer/01 Track.flac");
        let nfc_file = mount.join("OK Computer/caf\u{e9}.flac");
        let disc_file = mount.join("Box Set/Disc 1/01 Intro.flac");
        let peer_nested_file = mount.join("alice/nested/Vault/buried.flac");
        let peer_direct_file = mount.join("alice/Direct Album/01.flac");
        let flat_file = mount.join("flat.flac");
        let sanitized_file = mount.join("Album_ Sanitised_/cover.jpg");
        let other_cover = mount.join("Other Album/cover.jpg");

        std::fs::write(&leaf_file, b"leaf12").expect("leaf");
        std::fs::write(&nfc_file, b"nfc123").expect("nfc");
        std::fs::write(&disc_file, b"disc12").expect("disc");
        std::fs::write(&peer_nested_file, b"peer12").expect("peer nested");
        std::fs::write(&peer_direct_file, b"dir123").expect("peer direct");
        std::fs::write(&flat_file, b"flat12").expect("flat");
        std::fs::write(&sanitized_file, b"unique-cover-bytes").expect("sanitized");
        std::fs::write(&other_cover, b"different-size").expect("other cover");

        let locator = Locator::new(mount.clone(), None);

        // Step 1: parent + disc subfolder when parts.len() >= 3.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Box Set\Disc 1\01 Intro.flac", Some(6))
                .expect("locates"),
            Some(disc_file)
        );

        // Step 2: exact leaf folder + NFC alias inside that exact folder.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\OK Computer\01 Track.flac", Some(6))
                .expect("locates"),
            Some(leaf_file.clone())
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\OK Computer\01 Track.flac", None)
                .expect("locates"),
            Some(leaf_file)
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", "@@music\\OK Computer\\cafe\u{301}.flac", Some(6))
                .expect("locates"),
            Some(nfc_file)
        );

        // Step 3: peer-scoped direct folder (works even with unknown size) and bounded nested walk
        // requiring matching leaf folder + known size.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Direct Album\01.flac", None)
                .expect("locates"),
            Some(peer_direct_file)
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Vault\buried.flac", Some(6))
                .expect("locates"),
            Some(peer_nested_file)
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Unknown\buried.flac", Some(6))
                .expect("locates"),
            None,
            "peer walk must not match nested folder whose name does not match leaf"
        );

        // Step 4: flat layout ONLY when parts.len() == 1.
        assert_eq!(
            locator
                .locate_for_removal("alice", "flat.flac", None)
                .expect("locates"),
            Some(flat_file)
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Other\flat.flac", Some(6))
                .expect("locates"),
            None,
            "nested remote filename must never match flat mount file even with known size"
        );

        // Step 5: sanitized top-level folder scan only when size is known, leaf dir missing, and
        // child name matches sanitized/NFC leaf uniquely.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Album: Sanitised?\cover.jpg", Some(18))
                .expect("locates"),
            Some(sanitized_file)
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Album: Sanitised?\cover.jpg", None)
                .expect("locates"),
            None,
            "sanitized top-level scan requires known byte size"
        );
    }

    #[cfg(unix)]
    #[test]
    fn locate_for_removal_fails_closed_on_mismatch_ambiguity_symlinks_and_traversal() {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-removal-fail")
            .expect("scratch");
        let base = scratch.path().canonicalize().expect("scratch path");
        let mount = base.join("downloads");
        let outside = base.join("outside");
        std::fs::create_dir_all(mount.join("Album")).expect("album");
        std::fs::create_dir_all(mount.join("Album_ Sanitised_")).expect("sanitised a");
        std::fs::create_dir_all(mount.join("Album Sanitised")).expect("sanitised b");
        std::fs::create_dir_all(mount.join("bob/Sub1/Dup")).expect("bob sub1");
        std::fs::create_dir_all(mount.join("bob/Sub2/Dup")).expect("bob sub2");
        std::fs::create_dir_all(&outside).expect("outside");

        std::fs::write(mount.join("Album/01.flac"), b"actual").expect("track");
        std::fs::write(mount.join("Album/01. Track One.flac"), b"fuzzy!").expect("fuzzy");
        std::fs::write(mount.join("Album_ Sanitised_/cover.jpg"), b"same-size").expect("cover a");
        std::fs::write(mount.join("Album Sanitised/cover.jpg"), b"same-size").expect("cover b");
        std::fs::write(mount.join("bob/Sub1/Dup/dup.flac"), b"1234").expect("dup1");
        std::fs::write(mount.join("bob/Sub2/Dup/dup.flac"), b"1234").expect("dup2");
        std::fs::write(mount.join("bob/Sub1/Dup/deep.flac"), b"deep").expect("deep");
        std::fs::write(outside.join("secret.flac"), b"secret").expect("secret");

        std::os::unix::fs::symlink(outside.join("secret.flac"), mount.join("Album/linked.flac"))
            .expect("file link");
        std::os::unix::fs::symlink(&outside, mount.join("LinkedDir")).expect("dir link");
        std::os::unix::fs::symlink(&outside, mount.join("linked_peer")).expect("peer link");

        let locator = Locator::new(mount.clone(), None);

        // Size mismatch refused.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Album\01.flac", Some(999))
                .expect("locates"),
            None
        );

        // Ambiguous cover.jpg across two sanitized folders matching the same leaf refused.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Album: Sanitised?\cover.jpg", Some(9))
                .expect("locates"),
            None
        );

        // Ambiguous duplicate inside peer-scoped folder refused.
        assert_eq!(
            locator
                .locate_for_removal("bob", r"@@music\Dup\dup.flac", Some(4))
                .expect("locates"),
            None
        );

        // No fuzzy fallback for removal.
        assert_eq!(
            locator
                .locate_for_removal(
                    "alice",
                    r"@@music\Album\Artist - Album - 01 - Track One.flac",
                    Some(6),
                )
                .expect("locates"),
            None
        );

        // Symlinks (file, folder, peer dir) refused.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Album\linked.flac", Some(6))
                .expect("locates"),
            None
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\LinkedDir\secret.flac", Some(6))
                .expect("locates"),
            None
        );
        assert_eq!(
            locator
                .locate_for_removal("linked_peer", r"@@music\Missing\secret.flac", Some(6))
                .expect("locates"),
            None
        );

        // Traversal, empty name, NUL byte, and dot/slash usernames refused.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"..\..\outside\secret.flac", Some(6))
                .expect("locates"),
            None
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", "", Some(6))
                .expect("locates"),
            None
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", "@@music\\Album\\01\0.flac", Some(6))
                .expect("locates"),
            None
        );
        assert_eq!(
            locator
                .locate_for_removal(".", r"@@music\Dup\deep.flac", Some(4))
                .expect("locates"),
            None,
            "dot username must never find deeply nested files via peer walk"
        );
        assert_eq!(
            locator
                .locate_for_removal("..", r"@@music\Missing\secret.flac", Some(6))
                .expect("locates"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn locate_for_removal_prevents_cross_folder_flat_and_peer_false_matches() {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-removal-strict")
            .expect("scratch");
        let mount = scratch
            .path()
            .canonicalize()
            .expect("scratch path")
            .join("downloads");
        std::fs::create_dir_all(mount.join("Album")).expect("album");
        std::fs::create_dir_all(mount.join("Other Album")).expect("other album");
        std::fs::create_dir_all(mount.join("Album_ Sanitised_")).expect("sanitised");
        std::fs::create_dir_all(mount.join("bob/Album B")).expect("bob other");
        std::fs::create_dir_all(mount.join("Box Set/Disc 1")).expect("box disc");
        std::fs::create_dir_all(mount.join("Disc 1")).expect("top disc");
        std::fs::create_dir_all(mount.join("Locked")).expect("locked");

        // Already-removed Album/01.flac must never match Other Album/01.flac or flat 01.flac.
        std::fs::write(mount.join("Other Album/01.flac"), b"abcdef").expect("other track");
        std::fs::write(mount.join("01.flac"), b"abcdef").expect("flat track");
        std::fs::write(mount.join("Album_ Sanitised_/cover.jpg"), b"cover-123").expect("sanitised");
        std::fs::write(mount.join("bob/Album B/cover.jpg"), b"same-cover").expect("bob cover");
        let box_track = mount.join("Box Set/Disc 1/01.flac");
        std::fs::write(&box_track, b"disc-1").expect("box track");
        std::fs::write(mount.join("Disc 1/01.flac"), b"disc-1").expect("top disc track");
        std::fs::write(mount.join("Locked/01.flac"), b"locked").expect("locked file");

        let locator = Locator::new(mount.clone(), None);

        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Album\01.flac", Some(6))
                .expect("locates"),
            None,
            "missing file in existing Album must not match Other Album or flat 01.flac"
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Missing\01.flac", Some(6))
                .expect("locates"),
            None,
            "missing folder must not match unrelated Other Album or flat 01.flac"
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Album: Sanitised?\cover.jpg", Some(9))
                .expect("locates"),
            Some(mount.join("Album_ Sanitised_/cover.jpg")),
            "sanitised folder matching remote leaf still resolves"
        );
        assert_eq!(
            locator
                .locate_for_removal("bob", r"@@music\Album A\cover.jpg", None)
                .expect("locates"),
            None,
            "peer walk with unknown size must not cross to bob/Album B"
        );
        assert_eq!(
            locator
                .locate_for_removal("bob", r"@@music\Album A\cover.jpg", Some(10))
                .expect("locates"),
            None,
            "peer walk with known size must not cross to bob/Album B"
        );
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Box Set\Disc 1\01.flac", Some(6))
                .expect("locates"),
            Some(box_track),
            "Box Set/Disc 1 is preferred over unrelated top-level Disc 1"
        );

        // Unreadable (0o000) album folder fails closed with Err instead of returning Ok(None).
        let locked = mount.join("Locked");
        let _guard = RestoreMode(locked.clone());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
        let err = locator
            .locate_for_removal("alice", r"@@music\Locked\01.flac", Some(6))
            .expect_err("unreadable album folder must surface I/O error");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn locate_file_distinguishes_multidisc_parent_and_leaf_folders() {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-multidisc")
            .expect("scratch");
        let mount = scratch
            .path()
            .canonicalize()
            .expect("canon")
            .join("downloads");
        std::fs::create_dir_all(&mount).expect("mount");

        // Unrelated top-level Disc 1/01.flac plus Box Set/Disc 1 & Disc 2.
        let top_disc1 = mount.join("Disc 1/01.flac");
        let box_disc1 = mount.join("Box Set/Disc 1/01.flac");
        let box_disc2 = mount.join("Box Set/Disc 2/01.flac");
        for (path, bytes) in [
            (&top_disc1, b"top-11" as &[u8]),
            (&box_disc1, b"box-11"),
            (&box_disc2, b"box-22"),
        ] {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, bytes).expect("write");
        }

        // Deep peer layout with same-size files across Disc 1 and Disc 2.
        let peer_disc1 = mount.join("peer/Nested/Anthology/Disc 1/01.flac");
        let peer_disc2 = mount.join("peer/Nested/Anthology/Disc 2/01.flac");
        for path in [&peer_disc1, &peer_disc2] {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, b"same-size").expect("write");
        }

        // NFC alias across Disc 1 and Disc 2 under deep folder.
        let nfc_disc1 = mount.join("peer/Cafe/Disc 1/01 Cafe\u{0301}.flac");
        let nfc_disc2 = mount.join("peer/Cafe/Disc 2/01 Cafe\u{0301}.flac");
        for path in [&nfc_disc1, &nfc_disc2] {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, b"nfc-audio").expect("write");
        }

        let locator = Locator::new(mount.clone(), None);
        assert_eq!(
            locator.locate_file("alice", r"@@music\Box Set\Disc 1\01.flac", Some(6)),
            Some(box_disc1),
            "step 0 must prefer Box Set/Disc 1 over unrelated top-level Disc 1"
        );
        assert_eq!(
            locator.locate_file("alice", r"@@music\Box Set\Disc 2\01.flac", Some(6)),
            Some(box_disc2),
            "step 0 must resolve Box Set/Disc 2 directly"
        );
        assert_eq!(
            locator.locate_file("peer", r"@@share\Anthology\Disc 2\01.flac", Some(9)),
            Some(peer_disc2),
            "recursive peer walk must prefer Disc 2 parent suffix over Disc 1"
        );
        assert_eq!(
            locator.locate_file(
                "peer",
                "@@share\\Cafe\\Disc 2\\01 Caf\u{00e9}.flac",
                Some(9)
            ),
            Some(nfc_disc2),
            "NFC walk must disambiguate Disc 2 by parent suffix"
        );
    }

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

    // slskd files a repeated download as `{name}_{ticks}{ext}`; the plain name
    // is gone (imported earlier), so only the numbered copies are left.
    const FIRST_COPY: &str = "Album/Artist - Album - 02 - Track_639000000000000001.flac";
    const SECOND_COPY: &str = "Album/Artist - Album - 02 - Track_639000000000000002.flac";
    const WANTED_TRACK: &str = r"@@music\Album\Artist - Album - 02 - Track.flac";
    const WANTED_CAFE: &str = "@@share\\Cafe\\01 Caf\u{00e9}.flac";

    #[test]
    fn locate_file_takes_the_first_of_byte_identical_copies() {
        // Longer than one comparison chunk.
        let audio = vec![7_u8; 200_000];
        let (_scratch, mount) = mount_with(
            "locate-identical-fuzzy",
            &[(FIRST_COPY, &audio), (SECOND_COPY, &audio)],
        );
        assert_eq!(
            Locator::new(mount.clone(), None).locate_file("alice", WANTED_TRACK, Some(200_000)),
            Some(mount.join(FIRST_COPY)),
        );
    }

    #[test]
    fn locate_file_takes_the_first_identical_copy_in_the_peers_folder() {
        let audio = vec![7_u8; 200_000];
        let (_scratch, mount) = mount_with(
            "locate-identical-peer",
            &[
                (&format!("alice/{FIRST_COPY}"), &audio),
                (&format!("alice/{SECOND_COPY}"), &audio),
            ],
        );
        assert_eq!(
            Locator::new(mount.clone(), None).locate_file("alice", WANTED_TRACK, None),
            Some(mount.join(format!("alice/{FIRST_COPY}"))),
            "size unknown"
        );
    }

    #[test]
    fn locate_file_takes_the_first_identical_unicode_alias() {
        // The same name in two folders, neither matching the remote folder.
        let audio = vec![7_u8; 200_000];
        let (_scratch, mount) = mount_with(
            "locate-identical-nfc",
            &[
                ("A/01 Cafe\u{0301}.flac", &audio),
                ("B/01 Cafe\u{0301}.flac", &audio),
            ],
        );
        assert_eq!(
            Locator::new(mount.clone(), None).locate_file("bob", WANTED_CAFE, Some(200_000)),
            Some(mount.join("A/01 Cafe\u{0301}.flac")),
        );
    }

    #[test]
    fn locate_file_refuses_copies_that_differ_or_cannot_be_compared() {
        let audio = vec![7_u8; 200_000];
        let mut other_tail = audio.clone();
        other_tail[199_999] = 8;
        let shorter = &audio[..199_999];

        // Same size, bytes differ only in the last chunk.
        let (_scratch, mount) = mount_with(
            "locate-differ-bytes",
            &[(FIRST_COPY, &audio), (SECOND_COPY, &other_tail)],
        );
        assert_eq!(
            Locator::new(mount, None).locate_file("alice", WANTED_TRACK, Some(200_000)),
            None,
            "same size, different bytes"
        );

        // Different sizes (no expected size to filter them first).
        let (_scratch, mount) = mount_with(
            "locate-differ-size",
            &[
                (&format!("alice/{FIRST_COPY}"), &audio),
                (&format!("alice/{SECOND_COPY}"), shorter),
            ],
        );
        assert_eq!(
            Locator::new(mount, None).locate_file("alice", WANTED_TRACK, None),
            None,
            "different sizes"
        );

        // Unicode alias phase with different bytes.
        let (_scratch, mount) = mount_with(
            "locate-differ-nfc",
            &[
                ("A/01 Cafe\u{0301}.flac", &audio),
                ("B/01 Cafe\u{0301}.flac", &other_tail),
            ],
        );
        assert_eq!(
            Locator::new(mount, None).locate_file("bob", WANTED_CAFE, Some(200_000)),
            None,
            "alias with different bytes"
        );

        // Nine identical copies are one more than are compared.
        let names: Vec<String> = (1..=9)
            .map(|n| format!("Album/Artist - Album - 02 - Track_63900000000000000{n}.flac"))
            .collect();
        let files: Vec<(&str, &[u8])> = names
            .iter()
            .map(|name| (name.as_str(), audio.as_slice()))
            .collect();
        let (_scratch, mount) = mount_with("locate-too-many", &files);
        assert_eq!(
            Locator::new(mount, None).locate_file("alice", WANTED_TRACK, Some(200_000)),
            None,
            "too many copies"
        );
    }

    #[cfg(unix)]
    #[test]
    fn locate_file_refuses_identical_looking_copies_it_cannot_read() {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
            }
        }

        let audio = vec![7_u8; 200_000];
        let (_scratch, mount) = mount_with(
            "locate-unreadable",
            &[(FIRST_COPY, &audio), (SECOND_COPY, &audio)],
        );
        let locked = mount.join(SECOND_COPY);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let _guard = RestoreMode(locked.clone());
        if std::fs::File::open(&locked).is_ok() {
            // Running as root: the mode does not stop the read.
            return;
        }
        assert_eq!(
            Locator::new(mount, None).locate_file("alice", WANTED_TRACK, Some(200_000)),
            None,
        );
    }

    #[test]
    fn locate_for_removal_still_refuses_identical_copies() {
        let audio = vec![7_u8; 200_000];
        let (_scratch, mount) = mount_with(
            "locate-removal-identical",
            &[
                (FIRST_COPY, &audio),
                (SECOND_COPY, &audio),
                ("Album_ Sanitised_/01.flac", &audio),
                ("Album Sanitised/01.flac", &audio),
            ],
        );
        let locator = Locator::new(mount, None);
        // Numbered copies are not the file that was enqueued.
        assert_eq!(
            locator
                .locate_for_removal("alice", WANTED_TRACK, Some(200_000))
                .expect("locates"),
            None
        );
        // Two sanitised folders match the same remote folder.
        assert_eq!(
            locator
                .locate_for_removal("alice", r"@@music\Album: Sanitised?\01.flac", Some(200_000))
                .expect("locates"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn pick_identical_refuses_symlinks_and_non_regular_files() {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-pick-confine")
            .expect("scratch");
        let base = scratch.path().canonicalize().expect("canon");
        let mount = base.join("downloads");
        let outside = base.join("outside");
        std::fs::create_dir_all(&mount).expect("mount");
        std::fs::create_dir_all(&outside).expect("outside");

        let audio = vec![7_u8; 4096];
        let real = mount.join("01_a.flac");
        let secret = outside.join("secret.flac");
        std::fs::write(&real, &audio).expect("real");
        std::fs::write(&secret, &audio).expect("secret");

        let link = mount.join("01_b.flac");
        std::os::unix::fs::symlink(&secret, &link).expect("symlink");

        let matches = HashSet::from([real.clone(), link]);
        assert_eq!(
            pick_identical(&mount, matches),
            AliasOutcome::FailClosed(FailKind::Ambiguous, 2),
            "symlink to an outside file must not be followed"
        );

        // A FIFO alongside an empty regular file must fail closed immediately
        // without blocking on open.
        let empty = mount.join("02_a.flac");
        std::fs::write(&empty, b"").expect("empty");
        let fifo = mount.join("02_b.flac");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo failed");

        let fifo_matches = HashSet::from([empty, fifo]);
        assert_eq!(
            pick_identical(&mount, fifo_matches),
            AliasOutcome::FailClosed(FailKind::Ambiguous, 2),
            "FIFO must be rejected without blocking"
        );
    }

    #[cfg(unix)]
    #[test]
    fn pick_identical_accepts_hardlinks_in_sorted_order() {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-pick-hardlink")
            .expect("scratch");
        let base = scratch.path().canonicalize().expect("canon");
        let mount = base.join("downloads");
        std::fs::create_dir_all(&mount).expect("mount");

        let audio = vec![9_u8; 200_000];
        let first = mount.join("01_a.flac");
        let second = mount.join("01_b.flac");
        std::fs::write(&first, &audio).expect("first");
        std::fs::hard_link(&first, &second).expect("hardlink");

        let matches = HashSet::from([second.clone(), first.clone()]);
        assert_eq!(
            pick_identical(&mount, matches),
            AliasOutcome::Hit(first.clone()),
            "hardlinks beneath mount resolve to the first path in sorted order"
        );

        // A third distinct file with matching bytes still resolves to first.
        let copy = mount.join("01_c.flac");
        std::fs::write(&copy, &audio).expect("copy");
        let matches = HashSet::from([copy, second.clone(), first.clone()]);
        assert_eq!(
            pick_identical(&mount, matches),
            AliasOutcome::Hit(first.clone()),
            "hardlinks plus a byte-identical copy resolve to first"
        );

        // A third distinct file with different bytes stays ambiguous.
        let mut altered = audio;
        altered[199_999] = 10;
        let diff = mount.join("01_d.flac");
        std::fs::write(&diff, &altered).expect("diff");
        let matches = HashSet::from([diff, second, first]);
        assert_eq!(
            pick_identical(&mount, matches),
            AliasOutcome::FailClosed(FailKind::Ambiguous, 3),
            "hardlinks alongside a differing file stay ambiguous"
        );
    }
}
