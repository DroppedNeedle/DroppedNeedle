//! The files a Deezer attempt landed in Deemix's downloads folder: stamped
//! when they are first stored, removed when the attempt is discarded.
//!
//! A file goes only while it is still the regular file its landing stamped,
//! so a later fetch that wrote the same name keeps it (if a container restart
//! or NFS/FUSE remount changes `st_dev`, the check fails closed and leaves the
//! file untouched). An album folder goes once nothing but Deemix's own
//! `cover.jpg`, `cover.png` or `errors.txt` is left in it, climbing at most
//! three levels and never the folder itself. Every open, inspection, and
//! removal goes beneath the resolved folder without following links.

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use super::client::QueueUuid;
use super::local_path;
use super::models::ItemFile;
use super::source::{DeemixSource, local, unavailable};
use crate::downloads::deezer_files::{DeezerFiles, Stamps};
use crate::downloads::sources::SourceError;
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

fn unresolved_mount() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "Deemix's folder can't be resolved")
}

/// The stamp of each of `paths` that is a regular file beneath `mount`.
/// One that can't be read is left out, so it is never removed. Blocking.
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
/// then the album folders left holding only Deemix's extras. Blocking.
pub(super) fn remove_landed(mount: &Path, files: &DeezerFiles) -> io::Result<()> {
    let (mounts, real) = folders(mount)?;
    // Canonicalize `kept` paths through `confine::place` so a symlinked mount
    // alias and its real path match the same entry.
    let mut kept_resolved = HashSet::with_capacity(files.kept.len());
    for path in &files.kept {
        match confine::place(path, &mounts) {
            Place::Inside(resolved) => {
                kept_resolved.insert(resolved);
            }
            Place::Outside => {}
            Place::Unknown => return Err(unresolved_mount()),
        }
    }
    let mut parents = BTreeSet::new();
    for (path, identity) in &files.own {
        if files.kept.contains(path) {
            continue;
        }
        let resolved = match confine::place(path, &mounts) {
            Place::Inside(resolved) => resolved,
            Place::Outside => continue,
            Place::Unknown => return Err(unresolved_mount()),
        };
        if kept_resolved.contains(&resolved) {
            continue;
        }
        match confine::remove_beneath_if_unchanged(&real, &resolved, identity) {
            Ok(true) => {}
            Ok(false) => {
                // Either already gone (imported or removed earlier) or replaced
                // by another file/non-regular entry; only prune the parent when
                // the path is actually gone.
                if confine::exists_beneath(&real, &resolved)? {
                    continue;
                }
            }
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
            match confine::remove_dir_if_only_extras_beneath(&real, &current, &EXTRAS) {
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

/// Map Deemix-reported `files` for `uuid` under `mount` using Deemix's
/// `download_location`. Entries outside Deemix's folder are left out.
fn map_local_files<'a>(
    uuid: &str,
    location: &str,
    mount: &Path,
    files: impl Iterator<Item = &'a ItemFile>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for file in files {
        match local_path(&file.path, location, mount) {
            Some(path) => paths.push(path),
            None => tracing::warn!(
                uuid,
                "a file Deemix listed is outside its downloads folder; left out"
            ),
        }
    }
    paths
}

impl DeemixSource {
    /// Merge newly discovered `new_paths` and their stamps onto the attempt
    /// `job_name`. Existing stamps are never overwritten. The caller holds the
    /// files lock and has checked the folder.
    pub(super) async fn store_new_files(
        &self,
        job_name: &str,
        new_paths: Vec<PathBuf>,
    ) -> Result<(), SourceError> {
        let (mount, listed) = (self.parts.downloads_mount.clone(), new_paths.clone());
        let stamps = tokio::task::spawn_blocking(move || stamp(&mount, &listed))
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))?;
        let job = job_name.to_owned();
        let journal = &self.parts.journal;
        let now = journal.db().now_unix_f64();
        journal
            .run("deemix.store_paths", move |store| {
                store.store_new_files_and_stamps(&job, &new_paths, &stamps, now)
            })
            .await
            .map_err(local)?;
        Ok(())
    }

    /// The files Deemix lists for the item, mapped under the downloads
    /// folder.
    pub(super) async fn map_files(&self, uuid: &QueueUuid) -> Result<Vec<PathBuf>, SourceError> {
        let queue = self.queue_now().await.map_err(|e| self.failed(&e))?;
        let item = queue
            .item(uuid)
            .ok_or_else(|| unavailable("Deemix no longer lists this download's files."))?;
        let paths = self
            .local_files(uuid.as_str(), item.files.iter().flatten())
            .await?;
        if paths.is_empty() {
            return Err(unavailable(
                "Deemix listed no file inside its downloads folder.",
            ));
        }
        Ok(paths)
    }

    /// `files`, as Deemix lists them for `uuid`, mapped under the downloads
    /// folder. One outside Deemix's folder is left out.
    async fn local_files(
        &self,
        uuid: &str,
        files: impl Iterator<Item = &ItemFile>,
    ) -> Result<Vec<PathBuf>, SourceError> {
        let connect = self.connect_now().await.map_err(|e| self.failed(&e))?;
        let location = &connect.settings().download_location;
        Ok(map_local_files(
            uuid,
            location,
            &self.parts.downloads_mount,
            files,
        ))
    }

    /// Every file Deemix lists for an item other than `uuid`, finished or
    /// still downloading: another download may not have stored them yet.
    async fn listed_elsewhere(&self, uuid: &QueueUuid) -> Result<Vec<PathBuf>, SourceError> {
        let queue = self.queue_now().await.map_err(|e| self.failed(&e))?;
        let mut files: Vec<(&str, &ItemFile)> = Vec::new();
        for item in queue
            .items()
            .filter(|item| item.uuid.as_str() != uuid.as_str())
        {
            files.extend(
                item.files
                    .iter()
                    .flatten()
                    .map(|file| (item.uuid.as_str(), file)),
            );
        }
        if let Some(current) = queue
            .current()
            .filter(|current| current.uuid != uuid.as_str())
            && let Some(progress) = &current.progress
        {
            files.extend(
                progress
                    .files
                    .iter()
                    .map(|file| (current.uuid.as_str(), file)),
            );
        }
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let connect = self.connect_now().await.map_err(|e| self.failed(&e))?;
        let location = &connect.settings().download_location;
        let mut paths = Vec::with_capacity(files.len());
        for (owner, file) in files {
            match local_path(&file.path, location, &self.parts.downloads_mount) {
                Some(path) => paths.push(path),
                None => tracing::warn!(
                    uuid = owner,
                    "a file Deemix listed is outside its downloads folder; left out"
                ),
            }
        }
        Ok(paths)
    }

    /// Store and stamp the files a download given up or cancelled before it
    /// landed left: those Deemix lists for the item, or, while it is still
    /// downloading or winding down, those finished so far, added to on each
    /// pass without re-stamping earlier paths. True while Deemix still names
    /// the item as the one it downloads.
    ///
    /// Leaves ineligible attempts (`Preserved`, `never_started`, etc.) untouched.
    pub(super) async fn note_unlanded(
        &self,
        uuid: &QueueUuid,
        job_name: &str,
    ) -> Result<bool, SourceError> {
        let job = job_name.to_owned();
        let Some(stored) = self
            .parts
            .journal
            .read("deemix.discard_paths", move |store| {
                store.deezer_discard_paths(&job)
            })
            .await
            .map_err(local)?
        else {
            return Ok(false);
        };
        let queue = self.queue_now().await.map_err(|e| self.failed(&e))?;
        let current = queue.naming(uuid);
        let listed: Vec<&ItemFile> = match (current, stored.is_empty()) {
            (Some(current), _) => current.progress.iter().flat_map(|p| &p.files).collect(),
            (None, true) => queue
                .item(uuid)
                .into_iter()
                .flat_map(|item| item.files.iter().flatten())
                .collect(),
            (None, false) => return Ok(false),
        };
        let mapped = if listed.is_empty() {
            Vec::new()
        } else {
            self.local_files(uuid.as_str(), listed.into_iter()).await?
        };
        if !mapped.is_empty() {
            let _files = self.parts.memory.1.lock().await;
            let job = job_name.to_owned();
            let Some(fresh_stored) = self
                .parts
                .journal
                .read("deemix.discard_paths", move |store| {
                    store.deezer_discard_paths(&job)
                })
                .await
                .map_err(local)?
            else {
                return Ok(false);
            };
            let mut added = Vec::new();
            for path in mapped {
                if !fresh_stored.contains(&path) && !added.contains(&path) {
                    added.push(path);
                }
            }
            if !added.is_empty() {
                // An unreadable folder stores nothing, so a later pass stamps them.
                self.mount().await.map_err(SourceError::LocalFault)?;
                self.store_new_files(job_name, added).await?;
            }
        }
        Ok(current.is_some())
    }

    /// Remove the files the attempt `job_name` landed, when it stamped any
    /// and keeps none. The folder is checked first, as for a landing, so a
    /// folder that overlaps the library is never touched.
    pub(super) async fn remove_landed(
        &self,
        uuid: &QueueUuid,
        job_name: &str,
    ) -> Result<(), SourceError> {
        let job = job_name.to_owned();
        let initial = self
            .parts
            .journal
            .read("deemix.landed_files", move |store| store.deezer_files(&job))
            .await
            .map_err(local)?;
        if initial.own.is_empty() {
            return Ok(());
        }
        // Fetch Deemix's live queue outside the local files lock so slow HTTP
        // never stalls concurrent landings/discards; re-read DB inside the lock
        // so any attempt that stored paths and left Deemix's queue in between is
        // still seen in `kept`.
        let elsewhere = self.listed_elsewhere(uuid).await?;
        let _files = self.parts.memory.1.lock().await;
        let job = job_name.to_owned();
        let mut files = self
            .parts
            .journal
            .read("deemix.landed_files", move |store| store.deezer_files(&job))
            .await
            .map_err(local)?;
        if files.own.is_empty() {
            return Ok(());
        }
        files.kept.extend(elsewhere);
        self.mount().await.map_err(SourceError::LocalFault)?;
        let mount = self.parts.downloads_mount.clone();
        tokio::task::spawn_blocking(move || remove_landed(&mount, &files))
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))?
            .map_err(|error| {
                SourceError::LocalFault(format!("Deemix's files weren't removed: {error}"))
            })
    }
}
