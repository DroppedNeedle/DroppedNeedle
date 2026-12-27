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

mod aliases;
mod leftovers;
mod numbered;
pub use leftovers::{ExtraCopies, ExtraCopy, LeftoverBudget};
pub(crate) use leftovers::{FileStamp, same_folder_name, without_number_suffix};
pub use numbered::NumberedCopyLookup;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::normalised_filename;
use crate::landing::DownloadsFolder;
use crate::landing::confine::{self, FolderFault, Place};

use aliases::{
    AliasOutcome, AliasQuery, FailKind, FuzzyHits, find_aliases_in_directory,
    find_sanitised_leaf_aliases, fuzzy_file_key, is_link, log_unlocatable, walk_find_aliases,
};

/// Shared cap for normalized fallback directory entries.
const MAX_WALK_ENTRIES: usize = 10_000;

/// Outcome of resolving one finished transfer on the downloads mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocateOutcome {
    Found(PathBuf),
    Ambiguous(usize),
    BudgetExhausted,
    NotFound,
}

impl LocateOutcome {
    fn into_path(self) -> Option<PathBuf> {
        match self {
            Self::Found(path) => Some(path),
            Self::Ambiguous(_) | Self::BudgetExhausted | Self::NotFound => None,
        }
    }
}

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
        self.locate_file_inner(username, remote_filename, size, false, true, true)
            .into_path()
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
        let path = self
            .locate_file_inner(
                username,
                remote_filename,
                Some(expected_size),
                true,
                true,
                true,
            )
            .into_path()?;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_file()
            || meta.file_type().is_symlink()
            || meta.len() != expected_size as u64
        {
            return None;
        }
        Some(path)
    }

    /// Probe whether one finished transfer is visible on the downloads mount
    /// without emitting `WARN` logs on misses.
    #[must_use]
    pub(crate) fn diagnose_file(
        &self,
        username: &str,
        remote_filename: &str,
        expected_size: Option<i64>,
        allow_whole_mount_walk: bool,
    ) -> LocateOutcome {
        self.locate_file_inner(
            username,
            remote_filename,
            expected_size,
            false,
            allow_whole_mount_walk,
            false,
        )
    }

    fn locate_file_inner(
        &self,
        username: &str,
        remote_filename: &str,
        size: Option<i64>,
        require_exact_size: bool,
        allow_whole_mount_walk: bool,
        log_miss: bool,
    ) -> LocateOutcome {
        let parts: Vec<&str> = remote_filename
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if parts.is_empty() || parts.contains(&"..") {
            return LocateOutcome::NotFound;
        }
        // The admin's root may be a link; the downloads subfolder may not.
        let Ok(mount) = self.downloads.resolve() else {
            return LocateOutcome::NotFound;
        };
        let basename = parts[parts.len() - 1];
        let outcome = self.locate_under_mount(
            &mount,
            username,
            &parts,
            basename,
            size,
            require_exact_size,
            allow_whole_mount_walk,
        );
        if log_miss {
            match &outcome {
                LocateOutcome::Found(_) => {}
                LocateOutcome::Ambiguous(count) => {
                    log_unlocatable(&mount, basename, size, FailKind::Ambiguous, *count);
                }
                LocateOutcome::BudgetExhausted => {
                    log_unlocatable(&mount, basename, size, FailKind::Budget, 0);
                }
                LocateOutcome::NotFound => {
                    log_unlocatable(&mount, basename, size, FailKind::None, 0);
                }
            }
        }
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn locate_under_mount(
        &self,
        mount: &Path,
        username: &str,
        parts: &[&str],
        basename: &str,
        size: Option<i64>,
        require_exact_size: bool,
        allow_whole_mount_walk: bool,
    ) -> LocateOutcome {
        let normalised_basename = normalised_filename(basename);
        let expected_size = size.filter(|size| *size > 0);

        let within_mount = |candidate: &Path| -> Option<PathBuf> {
            // Never through a link, even one that stays inside the mount.
            if is_link(candidate) || candidate.parent().is_some_and(is_link) {
                return None;
            }
            let resolved = candidate.canonicalize().ok()?;
            if !resolved.starts_with(mount) {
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
                return LocateOutcome::Found(nested);
            }
        }
        // 1. slskd's common layout: {mount}/{leaf remote folder}/{filename}.
        if parts.len() >= 2
            && let Some(leaf) = find_direct_exact(&mount.join(parts[parts.len() - 2]))
            && direct_hit_usable(&leaf)
        {
            return LocateOutcome::Found(leaf);
        }
        // 2. Flat layout: {mount}/{filename}.
        if let Some(flat) = find_direct_exact(mount)
            && direct_hit_usable(&flat)
        {
            return LocateOutcome::Found(flat);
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
            && let Some(hit) = walk_find_preferring_parents(root, mount, parts, &|entry| {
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
            return LocateOutcome::Found(hit);
        }
        // 4. slskd may have sanitised the folder name; scan one level down
        // for it. A size-mismatched hit is skipped, not returned (issue #397).
        if let Ok(children) = sorted_children(mount) {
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
                    return LocateOutcome::Found(candidate);
                }
            }
        }
        // 5. Last resort: slskd may have sanitised the filename. An exact
        // byte-size match under the peer's folder recovers it; this stays
        // peer-scoped because a size-only walk across peers is unsafe.
        if let (Some(want), Some(root)) = (expected_size, &user_root)
            && root.is_dir()
            && let Some(hit) = walk_find_preferring_parents(root, mount, parts, &|entry| {
                entry
                    .metadata()
                    .map(|meta| meta.len() as i64 == want)
                    .unwrap_or(false)
            })
        {
            return LocateOutcome::Found(hit);
        }
        // 6. Whole-mount exact-name fallback for a file nested deeper than
        // the cheap steps look. Validates byte size when known and prefers
        // candidates matching the remote parent folders.
        if allow_whole_mount_walk
            && let Some(hit) = walk_find_preferring_parents(mount, mount, parts, &|entry| {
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
            })
        {
            return LocateOutcome::Found(hit);
        }

        // 7. Targeted / folder-scoped NFC and fuzzy probes run BEFORE any
        // whole-mount walk, each with a fresh entry budget so large mounts
        // never starve expected album folders.
        let expected_key = fuzzy_file_key(basename);
        let mount_query = AliasQuery {
            basename,
            normalised_basename: &normalised_basename,
            fuzzy: expected_size.map(|_| (&expected_key, true)),
            expected_size,
            require_exact_size,
        };
        let peer_query = AliasQuery {
            fuzzy: Some((&expected_key, require_exact_size)),
            ..mount_query
        };
        let nfc_only = AliasQuery {
            fuzzy: None,
            ..mount_query
        };
        let mut direct_fuzzy: Vec<FuzzyHits> = Vec::new();
        let mut budget_exhausted = false;
        let mut check_alias = |outcome: AliasOutcome| -> Option<LocateOutcome> {
            match outcome {
                AliasOutcome::Hit(path) => Some(LocateOutcome::Found(path)),
                AliasOutcome::FailClosed(FailKind::Ambiguous, count) => {
                    Some(LocateOutcome::Ambiguous(count))
                }
                AliasOutcome::FailClosed(FailKind::Budget, _) => {
                    budget_exhausted = true;
                    None
                }
                AliasOutcome::FailClosed(FailKind::None, _) | AliasOutcome::NotFound => None,
            }
        };

        let mut probe_dirs: Vec<(PathBuf, AliasQuery<'_>)> = Vec::with_capacity(4);
        if parts.len() >= 3 {
            let grand = mount.join(parts[parts.len() - 3]);
            if !is_link(&grand) {
                probe_dirs.push((grand.join(parts[parts.len() - 2]), mount_query));
            }
        }
        if parts.len() >= 2 {
            probe_dirs.push((mount.join(parts[parts.len() - 2]), mount_query));
        }
        if let Some(root) = &user_root {
            if parts.len() >= 3 {
                let grand = root.join(parts[parts.len() - 3]);
                if !is_link(&grand) {
                    probe_dirs.push((grand.join(parts[parts.len() - 2]), peer_query));
                }
            }
            if parts.len() >= 2 {
                probe_dirs.push((root.join(parts[parts.len() - 2]), peer_query));
            }
        }
        for (dir, query) in probe_dirs {
            let scanned = find_aliases_in_directory(
                &dir,
                mount,
                &query,
                &mut EntryBudget::new(MAX_WALK_ENTRIES),
            );
            if let Some(out) = check_alias(scanned.nfc) {
                return out;
            }
            if !scanned.budget_exhausted {
                direct_fuzzy.push(scanned.fuzzy);
            }
        }
        let flat = find_aliases_in_directory(
            mount,
            mount,
            &nfc_only,
            &mut EntryBudget::new(MAX_WALK_ENTRIES),
        );
        if let Some(out) = check_alias(flat.nfc) {
            return out;
        }
        let mut peer_walk_fuzzy: Option<FuzzyHits> = None;
        if let Some(root) = &user_root
            && root.is_dir()
        {
            let walked = walk_find_aliases(
                root,
                mount,
                parts,
                &peer_query,
                &mut EntryBudget::new(MAX_WALK_ENTRIES),
            );
            if let Some(out) = check_alias(walked.nfc) {
                return out;
            }
            if !walked.budget_exhausted {
                peer_walk_fuzzy = Some(walked.fuzzy);
            }
        }
        for fuzzy_hits in direct_fuzzy {
            if let Some(out) = check_alias(fuzzy_hits.resolve(mount)) {
                return out;
            }
        }
        if parts.len() >= 2 && expected_size.is_some() {
            let outcome = find_sanitised_leaf_aliases(
                mount,
                parts[parts.len() - 2],
                &mount_query,
                &mut EntryBudget::new(MAX_WALK_ENTRIES),
            );
            if let Some(out) = check_alias(outcome) {
                return out;
            }
        }
        if let Some(fuzzy_hits) = peer_walk_fuzzy
            && let Some(out) = check_alias(fuzzy_hits.resolve(mount))
        {
            return out;
        }

        // 8. Unified whole-mount NFC + fuzzy fallback on a fresh budget so NFC
        // never starves fuzzy matching.
        if allow_whole_mount_walk {
            let walked = walk_find_aliases(
                mount,
                mount,
                parts,
                &mount_query,
                &mut EntryBudget::new(MAX_WALK_ENTRIES),
            );
            if walked.budget_exhausted {
                return LocateOutcome::BudgetExhausted;
            }
            if let Some(out) = check_alias(walked.nfc) {
                return out;
            }
            if let Some(out) = check_alias(walked.fuzzy.resolve(mount)) {
                return out;
            }
        }

        if budget_exhausted {
            LocateOutcome::BudgetExhausted
        } else {
            LocateOutcome::NotFound
        }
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

#[cfg(test)]
#[path = "locate_tests.rs"]
mod tests;
