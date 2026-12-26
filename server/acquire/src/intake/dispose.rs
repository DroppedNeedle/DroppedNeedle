//! Removing what a batch consumed, after the door's own record of it is
//! durable.

use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};

use droppedneedle_kernel::beneath::{self, RootLinks};

use crate::landing::confine;

/// Remove consumed source files from one of the app's own folders (a
/// drop's staging root), then each folder they leave empty, but only a
/// folder strictly beneath one of `roots`. Every unlink walks from the
/// holding root with `O_NOFOLLOW` so intermediate and leaf symlinks are
/// refused. Best effort: a leftover is the orphan sweep's.
pub async fn remove_sources(paths: Vec<PathBuf>, roots: Vec<PathBuf>) {
    remove_with(paths, roots, |roots, path, dir| {
        let root = roots
            .iter()
            .find(|root| path.strip_prefix(root).is_ok())
            .map(PathBuf::as_path)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "path is not below its staging folder",
                )
            })?;
        if dir {
            let (parent, name) = beneath::parent_beneath(root, path, RootLinks::Follow)?;
            // SAFETY: `parent` is an open directory descriptor and `name` is a
            // NUL-terminated C string, both alive for the call.
            let status =
                unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
            if status == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        } else {
            beneath::unlink_beneath(root, path, RootLinks::Follow)
        }
    })
    .await;
}

/// Remove a finished download's consumed files from the client's
/// `folders` (real paths) as [`remove_sources`] does, each removal made
/// beneath its folder, never through a link swapped in below it.
pub async fn remove_downloaded(paths: Vec<PathBuf>, folders: Vec<PathBuf>) {
    remove_with(paths, folders, |folders, path, dir| {
        if dir {
            confine::remove_dir_beneath(folders, path)
        } else {
            confine::remove_beneath(folders, path)
        }
    })
    .await;
}

/// `remove(roots, path, is_folder)` removes one file or empty folder.
async fn remove_with(
    paths: Vec<PathBuf>,
    roots: Vec<PathBuf>,
    remove: fn(&[PathBuf], &Path, bool) -> std::io::Result<()>,
) {
    if paths.is_empty() {
        return;
    }
    if let Err(error) =
        tokio::task::spawn_blocking(move || remove_blocking(&paths, &roots, remove)).await
    {
        tracing::warn!(%error, "consumed source cleanup did not run");
    }
}

fn remove_blocking(
    paths: &[PathBuf],
    roots: &[PathBuf],
    remove: fn(&[PathBuf], &Path, bool) -> std::io::Result<()>,
) {
    let mut parents: Vec<&Path> = Vec::new();
    for path in paths {
        if let Err(error) = remove(roots, path, false)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::info!(file = %path.display(), %error, "consumed source file kept");
        }
        if let Some(parent) = path.parent()
            && !parents.contains(&parent)
        {
            parents.push(parent);
        }
    }
    for parent in parents {
        let beneath = roots
            .iter()
            .any(|root| parent != root.as_path() && parent.starts_with(root));
        if !beneath {
            continue;
        }
        // Succeeds only once the folder is empty; a folder still holding
        // other files (held ones, extras) is meant to stay.
        if remove(roots, parent, true).is_err() {
            tracing::debug!(dir = %parent.display(), "source folder kept: not empty");
        }
    }
}
