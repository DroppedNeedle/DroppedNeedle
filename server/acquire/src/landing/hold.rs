//! Hold files for a person: copy each into the held folder and record it
//! in the download's entry of the held list, with the evidence that
//! stopped it. The copy lands and syncs before its
//! row, so a row never points at a missing file; a track (or unpaired
//! file) the entry already holds keeps its first copy, whichever candidate
//! or retry brought it.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use droppedneedle_kernel::beneath::{self, RootLinks};
use droppedneedle_kernel::db::DbError;

use crate::db::AcquireDb;
use crate::held::store::{EntryState, HeldRows, NewEntry, NewFile};

/// One file to hold and what to record about it. `file.path` is filled
/// with the copy's name once it is made.
#[derive(Debug, Clone)]
pub struct HoldItem {
    pub source: PathBuf,
    pub file: NewFile,
}

/// Hold every item in `entry`, each source read beneath one of the
/// client's `downloads_folders` (real paths). Returns how many were
/// durably held (files verified still held in a non-placing open entry
/// inside the write transaction count). A failed copy or row is logged
/// and skipped: the source stays where it is, so a reimport can still
/// find it.
pub async fn hold(
    db: &AcquireDb,
    held_dir: &Path,
    downloads_folders: &[PathBuf],
    entry: &NewEntry,
    items: Vec<HoldItem>,
) -> usize {
    let Some(prepared) = prepare_hold(db, held_dir, downloads_folders, entry, items).await else {
        return 0;
    };
    commit_hold(db, held_dir, downloads_folders, entry, prepared).await
}

pub(crate) struct PreparedHold {
    skipped_known: Vec<HoldItem>,
    copied_files: Vec<NewFile>,
}

pub(crate) async fn prepare_hold(
    db: &AcquireDb,
    held_dir: &Path,
    downloads_folders: &[PathBuf],
    entry: &NewEntry,
    items: Vec<HoldItem>,
) -> Option<PreparedHold> {
    if items.is_empty() {
        return None;
    }
    // Step 1: Read-pool pre-check only avoids unnecessary disk copies for
    // already-held tracks; it is never proof of post-write durability.
    let probe_entry = entry.clone();
    let probe_files: Vec<NewFile> = items.iter().map(|item| item.file.clone()).collect();
    let known = db
        .db()
        .read("downloads.held_known", move |conn| {
            Ok::<_, DbError>(
                HeldRows::new(conn)
                    .already_held_files_checked(&probe_entry, &probe_files)?
                    .flags,
            )
        })
        .await
        .unwrap_or_else(|_| vec![false; items.len()]);
    let mut skipped_known: Vec<HoldItem> = Vec::new();
    let mut to_copy: Vec<HoldItem> = Vec::new();
    for (item, is_known) in items.into_iter().zip(known) {
        if is_known {
            skipped_known.push(item);
        } else {
            to_copy.push(item);
        }
    }

    // Step 2: Copy unknown items into `held_dir` (skip spawn_blocking if empty).
    let copied_files = copy_batch(held_dir, downloads_folders, to_copy).await;
    if copied_files.is_empty() && skipped_known.is_empty() {
        return None;
    }
    Some(PreparedHold {
        skipped_known,
        copied_files,
    })
}

pub(crate) async fn commit_hold(
    db: &AcquireDb,
    held_dir: &Path,
    downloads_folders: &[PathBuf],
    entry: &NewEntry,
    prepared: PreparedHold,
) -> usize {
    let PreparedHold {
        skipped_known,
        copied_files,
    } = prepared;

    // Step 3: Pass 0 atomic write transaction - re-verify skipped_known and
    // commit copied_files together; never trust existing rows of a `placing`
    // entry that may be mid-discard or mid-expire.
    let copied_paths: Vec<String> = copied_files.iter().map(|file| file.path.clone()).collect();
    let skipped_files: Vec<NewFile> = skipped_known.iter().map(|item| item.file.clone()).collect();
    let tx_entry = entry.clone();
    let clock = db.clock().clone();
    let notifications = db.notifications().clone();
    let pass0 = db
        .write_background("downloads.hold_file", move |tx| {
            let rows = HeldRows::new(tx);
            let open = rows.open_entry_state(&tx_entry)?;
            let entry_placing = open.is_some_and(|entry| entry.state == EntryState::Placing);
            let mut confirmed_known = 0usize;
            let mut missing_indices = Vec::new();
            if !skipped_files.is_empty() {
                let still = rows.already_held_files_checked(&tx_entry, &skipped_files)?;
                for (index, is_still) in still.flags.into_iter().enumerate() {
                    if is_still {
                        if !still.placing {
                            confirmed_known += 1;
                        }
                    } else {
                        missing_indices.push(index);
                    }
                }
            }
            let now = clock.now_ms();
            let recorded = if copied_files.is_empty() {
                Vec::new()
            } else {
                let (entry_id, recorded) = rows.hold(&tx_entry, &copied_files, now)?;
                crate::held::store::record_import_held(
                    tx,
                    notifications.as_ref(),
                    entry_id,
                    &tx_entry,
                    &copied_files,
                    &recorded,
                )?;
                recorded
            };
            // When we confirmed existing rows without inserting new ones and the
            // entry has already reached expiry, extend expiry inside this write
            // transaction so `expire_due` cannot prune the entry immediately
            // after `hold` returns `held > 0`. Normal non-expired retries do
            // zero extra writes.
            let added = recorded.iter().any(Option::is_some);
            if !added
                && !entry_placing
                && (confirmed_known > 0 || !recorded.is_empty())
                && let Some(open) = open
                && open.expires_at.is_some_and(|exp| exp <= now)
            {
                rows.extend_expiry(open.id, now)?;
            }
            Ok((confirmed_known, missing_indices, recorded, entry_placing))
        })
        .await;

    let (mut held, missing_indices) = match pass0 {
        Ok((confirmed_known, missing_indices, results, entry_placing)) => {
            let mut held = confirmed_known;
            for (path, outcome) in copied_paths.into_iter().zip(results) {
                match outcome {
                    Some(_) => held += 1,
                    None => {
                        crate::held::remove_copy(held_dir, &path).await;
                        if !entry_placing {
                            held += 1;
                        }
                    }
                }
            }
            (held, missing_indices)
        }
        Err(error) => {
            tracing::warn!(%error, "held rows not recorded; copies removed");
            for path in copied_paths {
                crate::held::remove_copy(held_dir, &path).await;
            }
            return 0;
        }
    };

    // Step 4: Bounded 1-retry for any skipped_known rows that vanished between
    // the read-pool check and Pass 0. Any copy or commit failure excludes the
    // item from `held` so the caller preserves its source files.
    if missing_indices.is_empty() {
        return held;
    }
    let retry_items: Vec<HoldItem> = missing_indices
        .into_iter()
        .filter_map(|index| skipped_known.get(index).cloned())
        .collect();
    let retry_files = copy_batch(held_dir, downloads_folders, retry_items).await;
    if retry_files.is_empty() {
        return held;
    }
    let retry_paths: Vec<String> = retry_files.iter().map(|file| file.path.clone()).collect();
    let retry_entry = entry.clone();
    let clock = db.clock().clone();
    let notifications = db.notifications().clone();
    let retry_commit = db
        .write_background("downloads.hold_file_retry", move |tx| {
            let rows = HeldRows::new(tx);
            let entry_placing = rows
                .open_entry_state(&retry_entry)?
                .is_some_and(|entry| entry.state == EntryState::Placing);
            let (entry_id, recorded) = rows.hold(&retry_entry, &retry_files, clock.now_ms())?;
            crate::held::store::record_import_held(
                tx,
                notifications.as_ref(),
                entry_id,
                &retry_entry,
                &retry_files,
                &recorded,
            )?;
            Ok((recorded, entry_placing))
        })
        .await;
    match retry_commit {
        Ok((results, entry_placing)) => {
            for (path, outcome) in retry_paths.into_iter().zip(results) {
                match outcome {
                    Some(_) => held += 1,
                    None => {
                        crate::held::remove_copy(held_dir, &path).await;
                        if !entry_placing {
                            held += 1;
                        }
                    }
                }
            }
        }
        Err(error) => {
            tracing::warn!(%error, "retried held rows not recorded; copies removed");
            for path in retry_paths {
                crate::held::remove_copy(held_dir, &path).await;
            }
        }
    }
    held
}

async fn copy_batch(
    held_dir: &Path,
    downloads_folders: &[PathBuf],
    items: Vec<HoldItem>,
) -> Vec<NewFile> {
    if items.is_empty() {
        return Vec::new();
    }
    let dir = held_dir.to_path_buf();
    let folders = downloads_folders.to_vec();
    match tokio::task::spawn_blocking(move || {
        let mut ready = Vec::with_capacity(items.len());
        for mut item in items {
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
    .await
    {
        Ok(files) => files,
        Err(error) => {
            tracing::warn!(%error, "held copy join failed");
            Vec::new()
        }
    }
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
        if let Err(unlink_err) = beneath::unlink_beneath(dir, &dest, RootLinks::Follow)
            && unlink_err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(file = %name, error = %unlink_err, "held copy not removed");
        }
        return Err(error);
    }
    Ok(name)
}
