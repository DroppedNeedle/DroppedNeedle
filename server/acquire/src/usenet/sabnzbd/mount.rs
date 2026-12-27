//! Usenet downloads mount health, diagnosis, path remapping, and safe folder probing.

use std::path::{Path, PathBuf};

use super::queue::MountDiagnosis;
use crate::landing::DownloadsFolder;
use crate::landing::confine::{Place, place};
use crate::usenet::sabnzbd_models::Category;

/// Failure-path-only bound for the suffix walk.
const REMAP_WALK_BUDGET: usize = 10_000;
/// Bound for the mount-has-files probe.
const MOUNT_PROBE_BUDGET: usize = 5_000;
/// History sample for mount diagnosis.
const DIAGNOSIS_SAMPLE: usize = 3;

/// Whether the downloads mount itself is usable. False only when the mount
/// root is missing or unreadable (a real environment fault). A healthy mount
/// whose per-job folder is merely empty is a release problem, not a mount
/// fault.
pub(in crate::usenet) async fn mount_healthy(mount: &Path) -> bool {
    let mount = mount.to_path_buf();
    tokio::task::spawn_blocking(move || {
        if !mount.is_dir() {
            return false;
        }
        // Force a readdir; raises when unreadable.
        std::fs::read_dir(&mount).is_ok()
    })
    .await
    .unwrap_or(false)
}

/// The mount cross-check shared by SABnzbd and NZBGet over the client's
/// completed job folders (`storage`, newest first). A sampled job folder
/// still under the mount proves the mount maps; one that is gone was most
/// likely moved after import, so it is not sampled. Whether the mount root
/// itself reads is checked even with no completions.
pub(in crate::usenet) async fn diagnose_mount(
    mount: &Path,
    client_dir: String,
    completed: &[&str],
    client: &'static str,
) -> MountDiagnosis {
    let mount_readable = mount_healthy(mount).await;
    let (mut sampled, mut resolvable) = (0, 0);
    for storage in completed.iter().take(DIAGNOSIS_SAMPLE) {
        let Some(local) = local_storage(mount, &client_dir, storage, client).await else {
            continue;
        };
        let probe = mount.to_path_buf();
        if let Some(found) = tokio::task::spawn_blocking(move || dir_has_file(&probe, &local))
            .await
            .unwrap_or(None)
        {
            sampled += 1;
            resolvable += usize::from(found);
        }
    }
    let mount_has_files = if completed.is_empty() {
        true
    } else {
        let probe = mount.to_path_buf();
        tokio::task::spawn_blocking(move || mount_has_any_file(&probe))
            .await
            .unwrap_or(false)
    };
    MountDiagnosis {
        supported: true,
        completed_downloads: completed.len(),
        mount_has_files,
        mount_readable,
        resolvable_downloads: resolvable,
        sampled_downloads: sampled,
        client_downloads_dir: non_empty(client_dir),
    }
}

/// Remap a client's job folder (its namespace) onto the DroppedNeedle mount
/// by stripping the client's `complete_dir` prefix, basename fallback when
/// the prefix doesn't match. Repairs two deterministic breakages first
/// (issue #245): backslash paths from a Windows-native client, and a mount
/// pointed at a category subfolder via a bounded suffix walk. A storage that
/// names no folder below `complete_dir` (the complete folder itself, or
/// nothing at all) maps to nothing: the whole downloads folder is never one
/// job's output.
async fn local_storage(
    mount: &Path,
    complete_dir: &str,
    storage: &str,
    client: &'static str,
) -> Option<PathBuf> {
    let remote = posix_parts(storage);
    if !complete_dir.is_empty() {
        let complete = posix_parts(complete_dir);
        if let Some(relative) = strip_prefix(&remote, &complete) {
            if relative.is_empty() {
                return None;
            }
            let direct: PathBuf = mount.join(relative.join("/"));
            if tokio::fs::metadata(&direct)
                .await
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
            {
                return Some(direct);
            }
            let walk_mount = mount.to_path_buf();
            let owned: Vec<String> = relative.to_vec();
            let walked = tokio::task::spawn_blocking(move || suffix_walk(&walk_mount, &owned))
                .await
                .unwrap_or(None);
            if walked.is_some() {
                return walked;
            }
        }
        tracing::warn!(
            client,
            storage,
            complete_dir,
            mount = mount.display().to_string().as_str(),
            fallback = remote.last().unwrap_or(&String::new()).as_str(),
            "download client storage remap failed; falling back to basename"
        );
    }
    remote.last().map(|name| mount.join(name))
}

/// Cleanup-evidence mapping only when the client's complete root is known
/// exactly. The complete folder itself is never one job's storage, so an
/// empty remainder maps to nothing.
pub(super) fn exact_local_storage(
    mount: &Path,
    complete_dir: &str,
    storage: &str,
) -> Option<PathBuf> {
    if mount.as_os_str().is_empty()
        || complete_dir.is_empty()
        || has_parent_segment(complete_dir)
        || has_parent_segment(storage)
    {
        return None;
    }
    let complete = posix_parts(complete_dir);
    if complete.is_empty() {
        return None;
    }
    let remote = posix_parts(storage);
    let relative = strip_prefix(&remote, &complete).filter(|rest| !rest.is_empty())?;
    Some(mount.join(relative.join("/")))
}

/// Cleanup-evidence mapping when the client's complete root is known exactly,
/// falling back to a bounded suffix walk under `mount` when the direct join
/// is not an existing directory on disk (such as a mount pointed at a category
/// subfolder). Preserves `exact_local_storage`'s `..` traversal refusal and
/// returns the direct path if the folder is already absent from disk.
pub(in crate::usenet) async fn resolve_exact_local_storage(
    mount: &Path,
    complete_dir: &str,
    storage: &str,
) -> Option<PathBuf> {
    let direct = exact_local_storage(mount, complete_dir, storage)?;
    if tokio::fs::symlink_metadata(&direct)
        .await
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
    {
        return Some(direct);
    }
    let complete = posix_parts(complete_dir);
    let remote = posix_parts(storage);
    let relative = strip_prefix(&remote, &complete).filter(|rest| !rest.is_empty())?;
    let walk_mount = mount.to_path_buf();
    let owned: Vec<String> = relative.to_vec();
    let walked = tokio::task::spawn_blocking(move || suffix_walk(&walk_mount, &owned))
        .await
        .unwrap_or(None);
    Some(walked.unwrap_or(direct))
}

/// The absolute folder of one category, when SABnzbd keeps its jobs outside
/// the complete folder. Prefers an exact name match over ASCII case folding;
/// a relative folder lies below the complete folder, which `complete_dir`
/// already covers.
pub(super) fn category_dir<'a>(categories: &'a [Category], category: &str) -> Option<&'a str> {
    if category.is_empty() {
        return None;
    }
    let row = categories
        .iter()
        .find(|row| row.name == category)
        .or_else(|| {
            categories
                .iter()
                .find(|row| row.name.eq_ignore_ascii_case(category))
        })?;
    is_absolute_dir(&row.dir).then_some(row.dir.as_str())
}

fn has_parent_segment(path: &str) -> bool {
    path.split(['/', '\\']).any(|part| part == "..")
}

/// Whether a client-side folder is a safe absolute path, POSIX or Windows
/// (drive or UNC), with at least one real path component.
pub(in crate::usenet) fn is_absolute_dir(dir: &str) -> bool {
    // SABnzbd's trailing `*` unpacks files flat into the category folder
    // with no per-job subfolder, so the folder can never map to one job.
    if dir.ends_with('*') || has_parent_segment(dir) {
        return false;
    }
    if let Some(rest) = dir.strip_prefix("\\\\").or_else(|| dir.strip_prefix("//")) {
        let mut parts = rest.split(['\\', '/']);
        let Some(host) = parts.next() else {
            return false;
        };
        let Some(share) = parts.next() else {
            return false;
        };
        return !host.is_empty() && host != "." && !share.is_empty() && share != ".";
    }
    if dir.starts_with('/') {
        return !posix_parts(dir).is_empty();
    }
    matches!(
        dir.as_bytes(),
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()
    )
}

pub(in crate::usenet) fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

/// Fold separators to posix before any remap: a
/// Windows-native SAB reports backslash paths.
/// `.` and `..` segments are dropped, so a storage path joined onto the
/// mount can never climb out of it.
pub(super) fn posix_parts(value: &str) -> Vec<String> {
    value
        .replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .map(str::to_owned)
        .collect()
}

fn strip_prefix<'a>(remote: &'a [String], complete: &[String]) -> Option<&'a [String]> {
    if remote.len() < complete.len() {
        return None;
    }
    if remote[..complete.len()] == complete[..] {
        Some(&remote[complete.len()..])
    } else {
        None
    }
}

/// Bounded walk for a directory under the mount whose path ends with the
/// storage-relative suffix (the category-subfolder mount: the mount IS
/// `complete_dir/<cat>`, so the stripped remainder still carries the
/// category component). Longest suffix wins; failure-path only; sync I/O
/// the caller offloads.
fn suffix_walk(mount: &Path, relative: &[String]) -> Option<PathBuf> {
    let mount = mount.canonicalize().unwrap_or_else(|_| mount.to_path_buf());
    let suffixes: Vec<String> = (0..relative.len())
        .map(|index| relative[index..].join("/"))
        .collect();
    let mut best: Option<PathBuf> = None;
    let mut best_len = 0;
    let mut seen_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut stack = vec![mount.clone()];
    let mut seen = 0usize;
    while let Some(current) = stack.pop() {
        let current = current.canonicalize().unwrap_or(current);
        if !current.starts_with(&mount) || !seen_dirs.insert(current.clone()) {
            continue;
        }
        let relative_posix = current
            .strip_prefix(&mount)
            .unwrap_or_else(|_| Path::new(""))
            .to_string_lossy()
            .replace('\\', "/");
        for suffix in &suffixes {
            if relative_posix == *suffix || relative_posix.ends_with(&format!("/{suffix}")) {
                if suffix.len() >= best_len {
                    best_len = suffix.len();
                    best = Some(current.clone());
                }
                break;
            }
        }
        let entries = std::fs::read_dir(&current).map(|entries| entries.collect::<Vec<_>>());
        let Ok(entries) = entries else { continue };
        for entry in entries {
            seen += 1;
            if seen > REMAP_WALK_BUDGET {
                return best;
            }
            let Ok(entry) = entry else { continue };
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                stack.push(entry.path());
            }
        }
    }
    best
}

/// Whether the job folder holds a file at any depth, or `None` when the
/// folder is not there. The folder is placed against the mount first, so a
/// job folder that is (or sits under) a link is never read, and a link
/// inside it is neither followed nor counted. A folder that exists but
/// cannot be read still proves the mount maps, so it reads as no file.
/// Blocking.
fn dir_has_file(mount: &Path, folder: &Path) -> Option<bool> {
    let Place::Inside(real) = place(folder, &[DownloadsFolder::new(mount.to_path_buf())]) else {
        return None;
    };
    match std::fs::symlink_metadata(&real) {
        Ok(meta) if meta.is_dir() => Some(mount_has_any_file(&real)),
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::debug!(%error, folder = %real.display(), "job folder unreadable");
            Some(false)
        }
    }
}

fn mount_has_any_file(mount: &Path) -> bool {
    let mut stack = vec![mount.to_path_buf()];
    let mut seen = 0usize;
    while let Some(current) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => return false,
        };
        for entry in entries {
            seen += 1;
            if seen > MOUNT_PROBE_BUDGET {
                return true;
            }
            let Ok(entry) = entry else { continue };
            // The entry's own type: a link is neither followed nor counted.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() {
                return true;
            }
            if kind.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    false
}
