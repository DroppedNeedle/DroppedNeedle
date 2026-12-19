//! The files a Deezer attempt landed in Deemix's downloads folder: stamped
//! when they are first stored, removed when the attempt is discarded.
//!
//! A file goes only while it is still the file its landing stamped, so a
//! later fetch that wrote the same name keeps it. An album folder goes once
//! nothing but Deemix's own `cover.jpg`, `cover.png` or `errors.txt` is
//! left in it, climbing at most three levels and never the folder itself.
//! Every open and removal goes beneath the resolved folder without
//! following links. Blocking.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use crate::downloads::deezer_files::{DeezerFiles, Stamps};
use crate::landing::confine::{self, DownloadsFolder, Place};

/// What Deemix writes beside an album's tracks.
const EXTRAS: [&str; 3] = ["cover.jpg", "cover.png", "errors.txt"];

/// How many folders up from a file the pruning climbs.
const PRUNE_LEVELS: usize = 3;

/// The resolved downloads folder and the one-entry lists `confine` takes.
fn folders(mount: &Path) -> io::Result<(Vec<DownloadsFolder>, Vec<PathBuf>)> {
    let folder = DownloadsFolder::new(mount.to_path_buf());
    let real = folder.resolve().map_err(|_| {
        io::Error::new(io::ErrorKind::NotFound, "Deemix's folder can't be resolved")
    })?;
    Ok((vec![folder], vec![real]))
}

/// The stamp of each of `paths` that is a regular file beneath `mount`.
/// One that can't be read is left out, so it is never removed.
pub(super) fn stamp(mount: &Path, paths: &[PathBuf]) -> Stamps {
    let Ok((mounts, real)) = folders(mount) else {
        return Stamps::new();
    };
    paths
        .iter()
        .filter_map(|path| {
            let Place::Inside(resolved) = confine::place(path, &mounts) else {
                return None;
            };
            let identity = confine::identity_beneath(&real, &resolved).ok()?;
            Some((path.clone(), identity))
        })
        .collect()
}

/// Remove `files.own` beneath `mount`, except what `files.kept` names,
/// then the album folders left holding only Deemix's extras.
pub(super) fn remove_landed(mount: &Path, files: &DeezerFiles) -> io::Result<()> {
    let (mounts, real) = folders(mount)?;
    let mut parents = BTreeSet::new();
    for (path, identity) in &files.own {
        if files.kept.contains(path) {
            continue;
        }
        let Place::Inside(resolved) = confine::place(path, &mounts) else {
            continue;
        };
        match confine::remove_beneath_if_unchanged(&real, &resolved, identity) {
            Ok(true) => {}
            Ok(false) => continue,
            // Gone already: imported, or an earlier try removed it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if let Some(parent) = resolved.parent() {
            parents.insert(parent.to_path_buf());
        }
    }
    // Deepest first, so a parent is tried after its children.
    let mut parents: Vec<PathBuf> = parents.into_iter().collect();
    parents.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for parent in parents {
        let mut current = parent;
        for _ in 0..PRUNE_LEVELS {
            if !current.starts_with(&real[0]) || current == real[0] {
                break;
            }
            match prune(&real, &current) {
                Ok(true) => {}
                Ok(false) => break,
                // The tracks are gone; a folder left behind is only logged.
                Err(error) => {
                    tracing::warn!(%error, "a Deemix album folder was left in place");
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
}

/// Remove `folder` when it holds nothing but Deemix's extras. True when
/// it is gone.
fn prune(real: &[PathBuf], folder: &Path) -> io::Result<bool> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    let mut extras = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !entry.file_type()?.is_file() || !EXTRAS.iter().any(|extra| name == *extra) {
            return Ok(false);
        }
        extras.push(entry.path());
    }
    for extra in extras {
        match confine::remove_beneath(real, &extra) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    match confine::remove_dir_beneath(real, folder) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        // Something new arrived in it: it stays.
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}
