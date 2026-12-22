//! Normalized alias, fuzzy basename, and byte-identical copy resolution for
//! finished slskd transfers.
//!
//! All helpers stay confined to the resolved downloads mount, refuse symbolic
//! links beneath the mount, and fail closed on ambiguity or entry-budget
//! exhaustion.

use std::collections::HashSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::landing::confine;

use super::{EntryBudget, matches_sanitised_folder, normalised_filename, parent_suffix_rank};

/// Most candidates compared byte by byte to see whether they are copies of one
/// file; more stay ambiguous.
pub(super) const MAX_IDENTICAL_CANDIDATES: usize = 8;

/// Largest file read for that comparison; a bigger one stays ambiguous.
pub(super) const MAX_COMPARE_BYTES: u64 = 512 * 1024 * 1024;

/// Read size for that comparison.
const COMPARE_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailKind {
    Ambiguous,
    Budget,
    None,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AliasOutcome {
    Hit(PathBuf),
    FailClosed(FailKind, usize),
    NotFound,
}

#[derive(Clone, Copy)]
pub(super) struct AliasQuery<'a> {
    pub(super) basename: &'a str,
    pub(super) normalised_basename: &'a str,
    pub(super) fuzzy: Option<(&'a FuzzyKey, bool)>,
    pub(super) expected_size: Option<i64>,
    pub(super) require_exact_size: bool,
}

impl AliasQuery<'_> {
    /// Whether `file_name` matches the NFC alias and/or fuzzy basename key.
    /// Returns `None` when neither matches so callers can skip confinement and
    /// metadata syscalls for unrelated files.
    fn match_flags(&self, file_name: &std::ffi::OsStr) -> Option<(bool, bool)> {
        let name_lossy = file_name.to_string_lossy();
        let is_nfc = normalised_filename(&name_lossy) == self.normalised_basename;
        let is_fuzzy = self
            .fuzzy
            .is_some_and(|(key, _)| fuzzy_keys_match(key, &name_lossy));
        (is_nfc || is_fuzzy).then_some((is_nfc, is_fuzzy))
    }

    #[allow(clippy::too_many_arguments)]
    fn record_match(
        &self,
        file_name: &std::ffi::OsStr,
        resolved: PathBuf,
        is_nfc: bool,
        is_fuzzy: bool,
        nfc: &mut HashSet<PathBuf>,
        mut nfc_ungated: Option<&mut HashSet<PathBuf>>,
        fuzzy: &mut FuzzyHits,
    ) {
        let file_len = self
            .expected_size
            .and_then(|_| resolved.metadata().map(|meta| meta.len() as i64).ok());
        if is_nfc {
            if let Some(want) = self.expected_size {
                if let Some(ungated) = nfc_ungated.as_deref_mut()
                    && file_name != self.basename
                {
                    ungated.insert(resolved.clone());
                }
                if file_len == Some(want) {
                    nfc.insert(resolved.clone());
                }
            } else {
                nfc.insert(resolved.clone());
            }
        }
        if is_fuzzy && let Some((_, require_size)) = self.fuzzy {
            let size_ok = match self.expected_size {
                Some(want) => file_len == Some(want),
                None => !require_size,
            };
            if size_ok {
                fuzzy.push(resolved);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct FuzzyHits {
    matches: HashSet<PathBuf>,
    overflow: Option<usize>,
}

impl FuzzyHits {
    fn push(&mut self, path: PathBuf) {
        if self.overflow.is_some() {
            return;
        }
        self.matches.insert(path);
        if self.matches.len() > MAX_IDENTICAL_CANDIDATES {
            self.overflow = Some(self.matches.len());
        }
    }

    pub(super) fn resolve(self, mount: &Path) -> AliasOutcome {
        if let Some(count) = self.overflow {
            return AliasOutcome::FailClosed(FailKind::Ambiguous, count);
        }
        pick_identical(mount, self.matches)
    }
}

pub(super) struct AliasScan {
    pub(super) nfc: AliasOutcome,
    pub(super) fuzzy: FuzzyHits,
    pub(super) budget_exhausted: bool,
}

impl AliasScan {
    fn not_found() -> Self {
        Self {
            nfc: AliasOutcome::NotFound,
            fuzzy: FuzzyHits::default(),
            budget_exhausted: false,
        }
    }

    fn budget() -> Self {
        Self {
            nfc: AliasOutcome::FailClosed(FailKind::Budget, 0),
            fuzzy: FuzzyHits::default(),
            budget_exhausted: true,
        }
    }
}

enum DirScanStop {
    Done,
    Ambiguous(usize),
    Budget,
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

/// Resolve `directory` as a real non-symlink directory confined to `mount`.
fn confined_dir(mount: &Path, directory: &Path) -> Option<PathBuf> {
    if is_link(directory) {
        return None;
    }
    directory
        .canonicalize()
        .ok()
        .filter(|resolved| resolved.starts_with(mount) && resolved.is_dir())
}

/// Scan immediate regular-file entries of an already-confined directory `root`,
/// accumulating NFC and optional fuzzy matches. Pre-checks entry type and
/// filename before calling `confined_file` so folders holding thousands of
/// subdirectories (such as flat `{mount}`) avoid `canonicalize()` on
/// non-matching entries while still verifying every matching candidate.
fn scan_directory_entries(
    root: &Path,
    mount: &Path,
    query: &AliasQuery<'_>,
    nfc_matches: &mut HashSet<PathBuf>,
    fuzzy_hits: &mut FuzzyHits,
    budget: &mut EntryBudget,
) -> DirScanStop {
    let Ok(entries) = std::fs::read_dir(root) else {
        return DirScanStop::Done;
    };
    for entry in entries.flatten() {
        if !budget.take() {
            return DirScanStop::Budget;
        }
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let file_name = entry.file_name();
        let Some((is_nfc, is_fuzzy)) = query.match_flags(&file_name) else {
            continue;
        };
        let Some(resolved) = confined_file(mount, &entry.path()) else {
            continue;
        };
        query.record_match(
            &file_name,
            resolved,
            is_nfc,
            is_fuzzy,
            nfc_matches,
            None,
            fuzzy_hits,
        );
        if nfc_matches.len() > MAX_IDENTICAL_CANDIDATES {
            return DirScanStop::Ambiguous(nfc_matches.len());
        }
    }
    DirScanStop::Done
}

/// Scan `directory` once for immediate NFC aliases and optional fuzzy matches.
/// Rejects symlinked directories before canonicalization and never follows
/// symlinked files.
pub(super) fn find_aliases_in_directory(
    directory: &Path,
    mount: &Path,
    query: &AliasQuery<'_>,
    budget: &mut EntryBudget,
) -> AliasScan {
    let Some(root) = confined_dir(mount, directory) else {
        return AliasScan::not_found();
    };
    let mut nfc_matches = HashSet::new();
    let mut fuzzy_hits = FuzzyHits::default();
    match scan_directory_entries(
        &root,
        mount,
        query,
        &mut nfc_matches,
        &mut fuzzy_hits,
        budget,
    ) {
        DirScanStop::Budget => AliasScan::budget(),
        DirScanStop::Ambiguous(count) => AliasScan {
            nfc: AliasOutcome::FailClosed(FailKind::Ambiguous, count),
            fuzzy: FuzzyHits::default(),
            budget_exhausted: false,
        },
        DirScanStop::Done => AliasScan {
            nfc: pick_identical(mount, nfc_matches),
            fuzzy: fuzzy_hits,
            budget_exhausted: false,
        },
    }
}

/// Scan one-level top-level folders `{mount}/{child}` whose name matches
/// `matches_sanitised_folder(child_name, leaf)`, collecting matches across all
/// matching folders into one `pick_identical` call (NFC before fuzzy).
pub(super) fn find_sanitised_leaf_aliases(
    mount: &Path,
    leaf: &str,
    query: &AliasQuery<'_>,
    budget: &mut EntryBudget,
) -> AliasOutcome {
    let Ok(entries) = std::fs::read_dir(mount) else {
        return AliasOutcome::NotFound;
    };
    let mut nfc_matches = HashSet::new();
    let mut fuzzy_hits = FuzzyHits::default();
    for entry in entries.flatten() {
        if !budget.take() {
            return AliasOutcome::FailClosed(FailKind::Budget, 0);
        }
        let child_name = entry.file_name();
        let child_lossy = child_name.to_string_lossy();
        if child_lossy == leaf || !matches_sanitised_folder(&child_lossy, leaf) {
            continue;
        }
        let Some(resolved_dir) = confined_dir(mount, &entry.path()) else {
            continue;
        };
        match scan_directory_entries(
            &resolved_dir,
            mount,
            query,
            &mut nfc_matches,
            &mut fuzzy_hits,
            budget,
        ) {
            DirScanStop::Budget => return AliasOutcome::FailClosed(FailKind::Budget, 0),
            DirScanStop::Ambiguous(count) => {
                return AliasOutcome::FailClosed(FailKind::Ambiguous, count);
            }
            DirScanStop::Done => {}
        }
    }
    match pick_identical(mount, nfc_matches) {
        AliasOutcome::NotFound => fuzzy_hits.resolve(mount),
        outcome => outcome,
    }
}

/// Single-pass DFS under `root` collecting NFC aliases (`nfc_matches` and
/// size-ungated non-exact aliases) and optional fuzzy matches simultaneously.
/// Records fuzzy candidate overflow without aborting early so NFC is never cut
/// off.
pub(super) fn walk_find_aliases(
    root: &Path,
    mount: &Path,
    parts: &[&str],
    query: &AliasQuery<'_>,
    budget: &mut EntryBudget,
) -> AliasScan {
    let Some(root) = confined_dir(mount, root) else {
        return AliasScan::not_found();
    };
    let mut stack = vec![root];
    let mut seen_dirs = HashSet::new();
    let mut nfc_matches = HashSet::new();
    let mut nfc_ungated = HashSet::new();
    let mut fuzzy_hits = FuzzyHits::default();
    while let Some(current) = stack.pop() {
        let Ok(current) = current.canonicalize() else {
            continue;
        };
        if !current.starts_with(mount) || !current.is_dir() || !seen_dirs.insert(current.clone()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            if !budget.take() {
                return AliasScan::budget();
            }
            let path = entry.path();
            if is_link(&path) {
                continue;
            }
            let Ok(resolved) = path.canonicalize() else {
                continue;
            };
            if !resolved.starts_with(mount) {
                continue;
            }
            if resolved.is_dir() {
                stack.push(resolved);
                continue;
            }
            if resolved.is_file() {
                let file_name = entry.file_name();
                if let Some((is_nfc, is_fuzzy)) = query.match_flags(&file_name) {
                    query.record_match(
                        &file_name,
                        resolved,
                        is_nfc,
                        is_fuzzy,
                        &mut nfc_matches,
                        Some(&mut nfc_ungated),
                        &mut fuzzy_hits,
                    );
                }
            }
        }
    }
    let nfc = match pick_unique_preferring_parents(mount, nfc_matches, parts) {
        AliasOutcome::NotFound if query.expected_size.is_some() && !query.require_exact_size => {
            pick_unique_preferring_parents(mount, nfc_ungated, parts)
        }
        outcome => outcome,
    };
    AliasScan {
        nfc,
        fuzzy: fuzzy_hits,
        budget_exhausted: false,
    }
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
pub(super) fn pick_identical(mount: &Path, matches: HashSet<PathBuf>) -> AliasOutcome {
    let mut paths: Vec<PathBuf> = matches.into_iter().collect();
    paths.sort();
    let count = paths.len();
    if count > 1
        && (count > MAX_IDENTICAL_CANDIDATES
            || !matches!(
                compare_byte_identical(mount, &paths),
                ByteCompare::Identical { .. }
            ))
    {
        return AliasOutcome::FailClosed(FailKind::Ambiguous, count);
    }
    match paths.into_iter().next() {
        Some(hit) => AliasOutcome::Hit(hit),
        None => AliasOutcome::NotFound,
    }
}

/// Result of comparing candidate regular files beneath the downloads mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ByteCompare {
    /// Every file opened as a regular file beneath the mount with identical bytes.
    Identical { bytes_read: u64 },
    /// Files differed in size or bytes, or exceeded comparison limits.
    Different { bytes_read: u64 },
    /// An I/O or confinement error stopped comparison before an answer was reached.
    Unreadable { bytes_read: u64 },
}

/// Compare candidate regular files beneath `mount` for identical bytes.
/// Opens every candidate through `confine::open_beneath` (no-follow,
/// non-blocking, regular files only), checks all lengths up front, deduplicates
/// hardlinks on Unix, and compares the remaining open handles in lockstep
/// chunks while tracking actual bytes read. Any I/O or confinement error is
/// logged and returned as [`ByteCompare::Unreadable`].
pub(super) fn compare_byte_identical(mount: &Path, paths: &[PathBuf]) -> ByteCompare {
    if paths.len() < 2 || paths.len() > MAX_IDENTICAL_CANDIDATES {
        return ByteCompare::Different { bytes_read: 0 };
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
                return ByteCompare::Unreadable { bytes_read: 0 };
            }
        };
        let meta = match file.metadata() {
            Ok(meta) => meta,
            Err(err) => {
                log_compare_io_error("stat", &err);
                return ByteCompare::Unreadable { bytes_read: 0 };
            }
        };
        let len = meta.len();
        if len > MAX_COMPARE_BYTES {
            return ByteCompare::Different { bytes_read: 0 };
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
            return ByteCompare::Different { bytes_read: 0 };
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
        return ByteCompare::Different { bytes_read: 0 };
    };
    if others.is_empty() {
        return ByteCompare::Identical { bytes_read: 0 };
    }

    let mut first_chunk = vec![0_u8; COMPARE_CHUNK];
    let mut other_chunk = vec![0_u8; COMPARE_CHUNK];
    let mut read_total = 0_u64;
    let mut bytes_read = 0_u64;
    loop {
        let first_read = match fill_chunk(&mut first, &mut first_chunk) {
            Ok(read) => read,
            Err(err) => {
                log_compare_io_error("read", &err);
                return ByteCompare::Unreadable { bytes_read };
            }
        };
        bytes_read = bytes_read.saturating_add(first_read as u64);
        if first_read == 0 {
            if read_total != first_len {
                return ByteCompare::Different { bytes_read };
            }
            for other in &mut others {
                match fill_chunk(other, &mut other_chunk[..1]) {
                    Ok(0) => {}
                    Ok(n) => {
                        bytes_read = bytes_read.saturating_add(n as u64);
                        return ByteCompare::Different { bytes_read };
                    }
                    Err(err) => {
                        log_compare_io_error("read", &err);
                        return ByteCompare::Unreadable { bytes_read };
                    }
                }
            }
            return ByteCompare::Identical { bytes_read };
        }
        read_total = read_total.saturating_add(first_read as u64);
        if read_total > MAX_COMPARE_BYTES || read_total > first_len {
            return ByteCompare::Different { bytes_read };
        }
        for other in &mut others {
            let other_read = match fill_chunk(other, &mut other_chunk[..first_read]) {
                Ok(read) => read,
                Err(err) => {
                    log_compare_io_error("read", &err);
                    return ByteCompare::Unreadable { bytes_read };
                }
            };
            bytes_read = bytes_read.saturating_add(other_read as u64);
            if other_read != first_read || other_chunk[..other_read] != first_chunk[..first_read] {
                return ByteCompare::Different { bytes_read };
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

/// Whether `path` is itself a symbolic link. A finished download is never
/// read through one: the target could be another download's file.
pub(super) fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Log a fail-closed miss with the minimal shape:
/// basename, size (or "unknown"), and the top-level entry count only.
/// Never candidate paths, usernames, hosts, secrets, remote full paths, or
/// exception text.
pub(super) fn log_unlocatable(
    mount: &Path,
    basename: &str,
    size: Option<i64>,
    kind: FailKind,
    count: usize,
) {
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
pub(super) struct FuzzyKey {
    track: Option<u32>,
    core: String,
    extension: String,
}

pub(super) fn fuzzy_file_key(basename: &str) -> FuzzyKey {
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
