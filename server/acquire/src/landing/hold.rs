//! Hold files for a person: copy each into the held folder and record it
//! in the download's entry of the held list, with the evidence that
//! stopped it. The copy lands and syncs before its
//! row, so a row never points at a missing file; a track (or unpaired
//! file) the entry already holds keeps its first copy, whichever candidate
//! or retry brought it.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use droppedneedle_kernel::db::DbError;

use crate::db::AcquireDb;
use crate::held::store::{HeldRows, NewEntry, NewFile};

/// One file to hold and what to record about it. `file.path` is filled
/// with the copy's name once it is made.
#[derive(Debug, Clone)]
pub struct HoldItem {
    pub source: PathBuf,
    pub file: NewFile,
}

/// Hold every item in `entry`, each source read beneath one of the
/// client's `downloads_folders` (real paths). Returns how many were
/// recorded (files the entry already holds count). A failed copy or row
/// is logged and skipped: the source stays where it is, so a reimport
/// can still find it.
pub async fn hold(
    db: &AcquireDb,
    held_dir: &Path,
    downloads_folders: &[PathBuf],
    entry: &NewEntry,
    items: Vec<HoldItem>,
) -> usize {
    if items.is_empty() {
        return 0;
    }
    // Check which files the entry already holds in one read so retries and
    // later candidates skip disk copies for already-held tracks.
    let probe_entry = entry.clone();
    let probe_files: Vec<NewFile> = items.iter().map(|item| item.file.clone()).collect();
    let known = db
        .db()
        .read("downloads.held_known", move |conn| {
            Ok::<_, DbError>(HeldRows::new(conn).already_held_files(&probe_entry, &probe_files)?)
        })
        .await
        .unwrap_or_else(|_| vec![false; items.len()]);
    let mut held = 0;
    let mut to_copy: Vec<HoldItem> = Vec::new();
    for (item, is_known) in items.into_iter().zip(known) {
        if is_known {
            held += 1;
        } else {
            to_copy.push(item);
        }
    }
    if to_copy.is_empty() {
        return held;
    }
    let dir = held_dir.to_path_buf();
    let folders = downloads_folders.to_vec();
    let copied = tokio::task::spawn_blocking(move || {
        let mut ready = Vec::with_capacity(to_copy.len());
        for mut item in to_copy {
            match copy_into(&dir, &folders, &item.source) {
                Ok(name) => {
                    item.file.path = name;
                    ready.push(item.file);
                }
                Err(error) => {
                    tracing::warn!(file = %item.file.original_name, %error, "held copy failed");
                }
            }
        }
        ready
    })
    .await;
    let files = match copied {
        Ok(files) => files,
        Err(error) => {
            tracing::warn!(%error, "held copy join failed");
            return held;
        }
    };
    if files.is_empty() {
        return held;
    }
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let entry = entry.clone();
    let clock = db.clock().clone();
    let notifications = db.notifications().clone();
    let recorded = db
        .write_background("downloads.hold_file", move |tx| {
            let (entry_id, recorded) = HeldRows::new(tx).hold(&entry, &files, clock.now_ms())?;
            crate::held::store::record_import_held(
                tx,
                notifications.as_ref(),
                entry_id,
                &entry,
                &files,
                &recorded,
            )?;
            Ok(recorded)
        })
        .await;
    match recorded {
        Ok(results) => {
            for (path, outcome) in paths.into_iter().zip(results) {
                held += 1;
                if outcome.is_none() {
                    remove_copy_async(&held_dir.join(path)).await;
                }
            }
        }
        Err(error) => {
            tracing::warn!(%error, "held rows not recorded; copies removed");
            for path in paths {
                remove_copy_async(&held_dir.join(path)).await;
            }
        }
    }
    held
}

/// Copy one file, read beneath `folders`, into the held folder under a
/// fresh name, synced. Answers the copy's name, which is its path below
/// the folder.
fn copy_into(dir: &Path, folders: &[PathBuf], source: &Path) -> std::io::Result<String> {
    let mut reader = super::confine::open_beneath(folders, source)?;
    std::fs::create_dir_all(dir)?;
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "held.bin".to_owned());
    let name = format!("{}_{name}", uuid::Uuid::new_v4().simple());
    let dest = dir.join(&name);
    let mut writer = std::fs::File::create_new(&dest)?;
    let written = std::io::copy(&mut reader, &mut writer)
        .and_then(|_| writer.flush())
        .and_then(|()| writer.sync_all());
    if let Err(error) = written {
        drop(writer);
        remove_copy(&dest);
        return Err(error);
    }
    Ok(name)
}

fn remove_copy(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %error, "held copy not removed");
    }
}

async fn remove_copy_async(path: &Path) {
    if let Err(error) = tokio::fs::remove_file(path).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %error, "held copy not removed");
    }
}
