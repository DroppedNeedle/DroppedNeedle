//! What the folder watcher last saw of each folder (`library_folder_digests`).
//!
//! The watcher compares each walk with these rows and asks for a scan of
//! the folders that moved; it writes the rows when it first sees a root and
//! after a scan it asked for has settled. Each call is tried once: a busy
//! database answers an error, and the watcher tries again on its next poll.

use super::super::walk::FolderDigest;
use super::*;

/// Rows a digest write commits per turn. Each row is a complete change: a
/// write cut short leaves rows the next poll compares against as they are.
const DIGEST_CHUNK: usize = 1000;

impl SqliteScanStore {
    /// The recorded digests of root `root_id`, by folder. Empty when the
    /// watcher has not seen the root.
    pub fn folder_digests(
        &self,
        root_id: &str,
    ) -> Result<HashMap<String, FolderDigest>, ScanStoreError> {
        self.read_long(&RunStop::never(), "scan_folder_digests", |conn| {
            let mut stmt = conn.prepare_cached(crate::scan::sql::FOLDER_DIGESTS.text())?;
            let rows = stmt
                .query_map(params![root_id], |row| {
                    let row = crate::scan::sql::FolderDigestRow::read(row)?;
                    Ok((
                        row.relative_path,
                        FolderDigest {
                            digest: row.digest,
                            audio_files: row.audio_files,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            Ok(rows)
        })
    }

    /// Record `changes` for root `root_id`: a digest is written for its
    /// folder, `None` deletes the folder's row.
    pub fn record_folder_digests(
        &self,
        root_id: &str,
        changes: &[(String, Option<FolderDigest>)],
    ) -> Result<(), ScanStoreError> {
        let written = self.db.write_chunked_blocking(
            "scan_record_folder_digests",
            changes,
            DIGEST_CHUNK,
            RunStop::never().flag(),
            |rows: &[(String, Option<FolderDigest>)], tx| -> Result<(), ScanStoreError> {
                for (folder, digest) in rows {
                    match digest {
                        Some(digest) => tx.execute(
                            crate::scan::sql::WRITE_FOLDER_DIGEST.text(),
                            params![root_id, folder, digest.digest, digest.audio_files],
                        )?,
                        None => tx.execute(
                            crate::scan::sql::DROP_FOLDER_DIGEST.text(),
                            params![root_id, folder],
                        )?,
                    };
                }
                Ok(())
            },
        );
        match written {
            Ok(_) => Ok(()),
            Err(ChunkedError::Cancelled { .. }) => Err(ScanStoreError::Stopped),
            Err(ChunkedError::Failed { error, .. }) => Err(error),
        }
    }
}

/// Apply targeted folder digest updates for `root_id` ONLY when the folder
/// watcher has already baselined at least one row for `root_id` in
/// `library_folder_digests`. Never seeds partial rows for an unbaselined root.
pub(crate) fn patch_folder_digests_if_baselined(
    db: &Db,
    root_id: &str,
    updates: &[(String, Option<FolderDigest>)],
) -> Result<bool, droppedneedle_kernel::db::DbError> {
    if updates.is_empty() {
        return Ok(false);
    }
    db.write_blocking(Lane::Background, "publish.patch_folder_digests", |tx| {
        let baselined: bool = tx
            .prepare_cached(crate::scan::sql::HAS_FOLDER_DIGESTS.text())?
            .query_row(params![root_id], |row| row.get(0))?;
        if !baselined {
            return Ok(false);
        }
        for (folder, digest) in updates {
            match digest {
                Some(digest) => tx
                    .prepare_cached(crate::scan::sql::WRITE_FOLDER_DIGEST.text())?
                    .execute(params![root_id, folder, digest.digest, digest.audio_files])?,
                None => tx
                    .prepare_cached(crate::scan::sql::DROP_FOLDER_DIGEST.text())?
                    .execute(params![root_id, folder])?,
            };
        }
        Ok(true)
    })
}
