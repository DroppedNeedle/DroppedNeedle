//! slskd attempt cleanup, active-transfer abort, and sibling-leaf protection.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization as _;

use super::{SlskdSource, client_error};
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{SourceError, SourceHandle};

impl SlskdSource {
    pub(super) async fn discard_records(&self, handle: &SourceHandle) -> Result<bool, SourceError> {
        let repo_handle =
            crate::slskd::repository::TaskHandle::new(&handle.username, handle.filenames.clone())
                .with_enqueued_at_ms(handle.enqueued_at_ms);
        if handle.filenames.is_empty() {
            return self
                .repo
                .discard_client_artifacts(&repo_handle)
                .await
                .map_err(client_error);
        }

        let status = self
            .repo
            .get_status(&repo_handle)
            .await
            .map_err(client_error)?;
        if status.has_active_transfer {
            self.repo
                .abort_active(&repo_handle)
                .await
                .map_err(client_error)?;
        }
        if status.matched_transfers > 0 && status.succeeded_filenames.is_empty() {
            return self
                .repo
                .discard_client_artifacts(&repo_handle)
                .await
                .map_err(client_error);
        }

        let downloads_folder = self.repo.downloads_folder().clone();
        let username = handle.username.clone();
        let filter_to_succeeded = status.matched_transfers > 0 && !status.has_active_transfer;
        let files = slskd_cleanup_files(
            handle,
            filter_to_succeeded,
            &status.succeeded_filenames,
            &status.succeeded_endings,
        );
        // The paths this attempt's landing read, by filename. Empty entries
        // (files landing failed to locate) are omitted so discard can still
        // clean up a uniquely attributed numbered copy without guessing plain
        // files.
        let read: Option<HashMap<String, PathBuf>> = if handle.job_name.is_empty() {
            None
        } else {
            self.journal
                .read_stored_paths(&SourceTag::Soulseek, &handle.job_name)
                .await
                .map_err(|error| SourceError::LocalFault(error.to_string()))?
                .map(|paths| {
                    handle
                        .filenames
                        .iter()
                        .cloned()
                        .zip(paths)
                        .filter(|(_, path)| !path.as_os_str().is_empty())
                        .collect()
                })
        };

        // Always protect files referenced by active or preserved sibling
        // Soulseek attempts (exact peer+path, shared `{mount}/{leaf_dir}/{basename}`
        // layout, and any exact materialized path recorded by a sibling), while
        // still allowing this attempt to delete a uniquely attributed slskd
        // numbered copy (`{stem}_{ticks}{ext}`) that no live sibling recorded.
        let mut protected_exact: HashSet<(String, String)> = HashSet::new();
        let mut protected_leaf: HashMap<String, HashSet<String>> = HashMap::new();
        let mut sibling_paths: Vec<PathBuf> = Vec::new();
        let mut sibling_paths_unreadable = false;
        let siblings = self
            .journal
            .read_active_slskd_handles(&handle.job_name)
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))?;
        for (json, paths_json) in siblings {
            match serde_json::from_str::<SourceHandle>(&json) {
                Ok(sib) => {
                    let sib_user = sib.username.trim().to_lowercase();
                    for f in &sib.filenames {
                        protected_exact.insert((
                            sib_user.clone(),
                            crate::slskd::repository::exact_transfer_path(f),
                        ));
                        if let Some((leaf_dir, basename)) = remote_leaf_key(f) {
                            protected_leaf.entry(basename).or_default().insert(leaf_dir);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "active slskd sibling handle does not decode");
                }
            }
            if !paths_json.is_empty() && paths_json != "[]" {
                match serde_json::from_str::<Vec<PathBuf>>(&paths_json) {
                    Ok(paths) => {
                        sibling_paths.extend(
                            paths
                                .into_iter()
                                .filter(|path| !path.as_os_str().is_empty()),
                        );
                    }
                    Err(error) => {
                        sibling_paths_unreadable = true;
                        tracing::warn!(
                            %error,
                            "active slskd sibling materialized paths do not decode"
                        );
                    }
                }
            }
        }
        let username_lower = username.trim().to_lowercase();

        let removed = tokio::task::spawn_blocking(move || -> Result<(), std::io::Error> {
            let real_mount = match downloads_folder.resolve() {
                Ok(real) => real,
                Err(crate::landing::confine::FolderFault::Unresolved) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "slskd downloads folder could not be resolved",
                    ));
                }
                Err(crate::landing::confine::FolderFault::Link) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "slskd downloads subfolder is a symbolic link",
                    ));
                }
            };
            let locator = crate::slskd::Locator::new(downloads_folder.clone(), None);
            let mounts = [downloads_folder];
            let folders = [real_mount.clone()];
            let mut protected_paths: HashSet<PathBuf> = HashSet::with_capacity(sibling_paths.len());
            for path in sibling_paths {
                if let crate::landing::confine::Place::Inside(resolved) =
                    crate::landing::confine::place(&path, &mounts)
                {
                    protected_paths.insert(resolved);
                }
                protected_paths.insert(path);
            }
            let mut parents: HashSet<PathBuf> = HashSet::new();

            for (filename, size, ending) in &files {
                let owned_by_sibling = protected_exact.contains(&(
                    username_lower.clone(),
                    crate::slskd::repository::exact_transfer_path(filename),
                )) || remote_leaf_key(filename)
                    .is_some_and(|key| is_leaf_protected(&protected_leaf, &key));
                let located = if let Some(path) = read.as_ref().and_then(|map| map.get(filename)) {
                    if protected_paths.contains(path) {
                        continue;
                    }
                    let is_numbered_copy = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .and_then(crate::slskd::locate::without_number_suffix)
                        .is_some();
                    if owned_by_sibling && (sibling_paths_unreadable || !is_numbered_copy) {
                        continue;
                    }
                    Some(path.clone())
                } else {
                    if owned_by_sibling {
                        continue;
                    }
                    match (*ending, *size) {
                        (Some(crate::slskd::repository::EndingState::AmbiguousOrStale), _) => None,
                        (
                            Some(crate::slskd::repository::EndingState::Unique(ended_at_ms)),
                            Some(bytes),
                        ) => match locator.locate_numbered_copy(
                            &username,
                            filename,
                            bytes,
                            ended_at_ms,
                        )? {
                            crate::slskd::locate::NumberedCopyLookup::Hit(path) => Some(path),
                            crate::slskd::locate::NumberedCopyLookup::Ambiguous => None,
                            crate::slskd::locate::NumberedCopyLookup::NotFound => {
                                if read.is_none() {
                                    locator.locate_for_removal(&username, filename, *size)?
                                } else {
                                    None
                                }
                            }
                        },
                        (Some(crate::slskd::repository::EndingState::Unique(_)), None)
                        | (None, _) => {
                            if read.is_none() {
                                locator.locate_for_removal(&username, filename, *size)?
                            } else {
                                None
                            }
                        }
                    }
                };
                let Some(located) = located else {
                    continue;
                };
                let crate::landing::confine::Place::Inside(resolved) =
                    crate::landing::confine::place(&located, &mounts)
                else {
                    continue;
                };
                if protected_paths.contains(&resolved) {
                    continue;
                }
                if disk_leaf_key(&resolved, &real_mount)
                    .is_some_and(|key| is_leaf_protected(&protected_leaf, &key))
                {
                    continue;
                }
                let expected_size = size.and_then(|bytes| u64::try_from(bytes).ok());
                if crate::landing::confine::remove_beneath_if_size(
                    &folders,
                    &resolved,
                    expected_size,
                )? && let Some(parent) = resolved.parent()
                {
                    parents.insert(parent.to_path_buf());
                }
            }

            let mut parent_dirs: Vec<PathBuf> = parents.into_iter().collect();
            parent_dirs.sort_by(|left, right| {
                right
                    .components()
                    .count()
                    .cmp(&left.components().count())
                    .then_with(|| left.cmp(right))
            });
            for parent in parent_dirs {
                let mut current = parent;
                for _ in 0..3 {
                    if current == real_mount || !current.starts_with(&real_mount) {
                        break;
                    }
                    match crate::landing::confine::remove_dir_beneath(&folders, &current) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error)
                            if error.kind() == std::io::ErrorKind::DirectoryNotEmpty
                                || matches!(
                                    error.raw_os_error(),
                                    Some(libc::ENOTEMPTY | libc::EEXIST)
                                ) =>
                        {
                            break;
                        }
                        Err(error) => {
                            tracing::debug!(
                                path = %current.display(),
                                %error,
                                "could not remove empty slskd parent folder"
                            );
                            break;
                        }
                    }
                    let Some(next) = current.parent() else {
                        break;
                    };
                    current = next.to_path_buf();
                }
            }
            Ok(())
        })
        .await;

        match removed {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return Err(SourceError::LocalFault(format!(
                    "failed to remove completed slskd files: {error}"
                )));
            }
            Err(error) => {
                return Err(SourceError::LocalFault(format!(
                    "slskd file cleanup task failed: {error}"
                )));
            }
        }

        self.repo
            .discard_client_artifacts(&repo_handle)
            .await
            .map_err(client_error)
    }

    pub(super) async fn abort_job(&self, handle: &SourceHandle) -> Result<bool, SourceError> {
        let repo_handle =
            crate::slskd::repository::TaskHandle::new(&handle.username, handle.filenames.clone());
        self.repo
            .abort_active(&repo_handle)
            .await
            .map_err(client_error)
    }
}

/// Normalized `(leaf_dir, basename)` key for cross-peer sibling protection
/// under slskd's default `{mount}/{leaf_dir}/{basename}` layout.
pub(super) fn remote_leaf_key(remote_filename: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = remote_filename
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let basename = *parts.last()?;
    let leaf_dir = if parts.len() >= 2 {
        parts[parts.len() - 2]
    } else {
        ""
    };
    Some((
        leaf_dir.nfc().collect::<String>().to_lowercase(),
        basename.nfc().collect::<String>().to_lowercase(),
    ))
}

/// Normalized `(leaf_dir, basename)` key for a resolved on-disk path beneath
/// `mount`.
fn disk_leaf_key(resolved: &Path, mount: &Path) -> Option<(String, String)> {
    let basename = resolved.file_name()?.to_str()?;
    let leaf_dir = resolved
        .parent()
        .filter(|parent| *parent != mount)
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("");
    Some((
        leaf_dir.nfc().collect::<String>().to_lowercase(),
        basename.nfc().collect::<String>().to_lowercase(),
    ))
}

/// True when `(leaf_dir, basename)` matches any protected sibling under the
/// same basename, including slskd illegal-character folder sanitization.
fn is_leaf_protected(
    protected_leaf: &HashMap<String, HashSet<String>>,
    (leaf_dir, basename): &(String, String),
) -> bool {
    let Some(folders) = protected_leaf.get(basename) else {
        return false;
    };
    folders.contains(leaf_dir)
        || (!leaf_dir.is_empty()
            && folders.iter().any(|sib| {
                !sib.is_empty() && crate::slskd::locate::same_folder_name(leaf_dir, sib)
            }))
}

/// Each file as its name in the folder (after the last `\` or `/`) and its
/// advertised size, leaving out files with no size.
pub(super) fn file_keys<'a>(
    files: impl Iterator<Item = (&'a String, i64)>,
) -> HashSet<(String, i64)> {
    files
        .filter(|(_, size)| *size > 0)
        .map(|(name, size)| {
            let base = name.rsplit(['\\', '/']).next().unwrap_or(name);
            (base.to_owned(), size)
        })
        .collect()
}

/// Build the deduplicated `(filename, positive_size, ending)` list to clean up
/// from disk for a slskd handle. When `filter_to_succeeded` is true (a
/// non-active batch whose transfers are still present in slskd), only files
/// confirmed as succeeded are kept so never-downloaded files in a partial
/// batch are never hunted on disk.
fn slskd_cleanup_files(
    handle: &SourceHandle,
    filter_to_succeeded: bool,
    succeeded_filenames: &[String],
    succeeded_endings: &HashMap<String, crate::slskd::repository::EndingState>,
) -> Vec<(
    String,
    Option<i64>,
    Option<crate::slskd::repository::EndingState>,
)> {
    use crate::slskd::repository::EndingState;
    use unicode_normalization::UnicodeNormalization as _;

    let exact_key = |value: &str| value.replace('\\', "/");
    let nfc_key = |value: &str| exact_key(value).nfc().collect::<String>();

    let mut deduped: Vec<(String, Option<i64>)> = Vec::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    for (index, filename) in handle.filenames.iter().enumerate() {
        let size = handle.sizes.get(index).copied().filter(|size| *size > 0);
        if let Some(&existing) = index_by_name.get(filename) {
            if deduped[existing].1.is_none() && size.is_some() {
                deduped[existing].1 = size;
            }
        } else {
            index_by_name.insert(filename.clone(), deduped.len());
            deduped.push((filename.clone(), size));
        }
    }

    let succeeded_exact: HashSet<String> = succeeded_filenames
        .iter()
        .map(|name| exact_key(name))
        .collect();
    let mut succeeded_nfc: HashMap<String, HashSet<String>> = HashMap::new();
    for name in succeeded_filenames {
        let exact = exact_key(name);
        succeeded_nfc
            .entry(nfc_key(name))
            .or_default()
            .insert(exact);
    }
    let mut ending_nfc = succeeded_nfc.clone();
    for exact in succeeded_endings.keys() {
        ending_nfc
            .entry(exact.nfc().collect::<String>())
            .or_default()
            .insert(exact.clone());
    }

    deduped
        .into_iter()
        .filter(|(filename, _)| {
            if !filter_to_succeeded {
                return true;
            }
            let exact = exact_key(filename);
            if succeeded_exact.contains(&exact) {
                return true;
            }
            succeeded_nfc
                .get(&nfc_key(filename))
                .is_some_and(|spellings| spellings.len() == 1)
        })
        .map(|(filename, size)| {
            let exact = exact_key(&filename);
            let nfc = nfc_key(&filename);
            let ending = if ending_nfc.get(&nfc).is_some_and(|s| s.len() > 1) {
                Some(EndingState::AmbiguousOrStale)
            } else if let Some(&state) = succeeded_endings.get(&exact) {
                Some(state)
            } else {
                ending_nfc
                    .get(&nfc)
                    .and_then(|spellings| spellings.iter().next())
                    .and_then(|only| succeeded_endings.get(only).copied())
            };
            (filename, size, ending)
        })
        .collect()
}
