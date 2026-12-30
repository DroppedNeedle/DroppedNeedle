//! Drop-import jobs and items in SQLite (`drop_import_jobs`,
//! `drop_import_items`). An item's files waiting for a person live in its
//! entry of the held list.
//!
//! Reads go through the reader pool, writes through the writer lane. Item
//! transitions name the status they expect, so the background run and a
//! person's match or discard never both act on one item.

use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};

use droppedneedle_kernel::db::DbError;

use super::sql;
use crate::db::{AcquireDb, ms_from_secs_f64 as ms, secs_f64_from_ms as secs};
use crate::held::store::{EntryOrigin, GroupKey, HeldRows, NewEntry, NewFile};
use crate::reason::Reason;
use droppedneedle_library::holdings::{Holder, Wants};
use serde::Serialize;
use utoipa::ToSchema;

/// Job lifecycle. The `drop_import_jobs.status` CHECK lists exactly these
/// values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DropJobStatus {
    /// Its items are being sorted and imported.
    Processing,
    /// Every item settled.
    Completed,
    /// The upload could not be read.
    Failed,
}

droppedneedle_kernel::spelled!(DropJobStatus {
    Processing => "processing",
    Completed => "completed",
    Failed => "failed",
});

/// Item lifecycle. The `drop_import_items.status` CHECK lists exactly these
/// values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DropItemStatus {
    /// Being matched or imported.
    Processing,
    /// Its files are in the library.
    Imported,
    /// Nothing in it was imported, and nothing waits.
    Skipped,
    /// Its files wait for a person in the held list.
    NeedsReview,
    /// The import failed.
    Failed,
    /// A person discarded its files.
    Discarded,
}

droppedneedle_kernel::spelled!(DropItemStatus {
    Processing => "processing",
    Imported => "imported",
    Skipped => "skipped",
    NeedsReview => "needs_review",
    Failed => "failed",
    Discarded => "discarded",
});

/// Where a job's files came from. The `drop_import_jobs.source` CHECK lists
/// exactly these values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropJobSource {
    /// A person's upload, staged in the app's own folder.
    Upload,
    /// Albums taken from the import folder, read where they are. The job
    /// belongs to no user.
    ImportFolder,
}

droppedneedle_kernel::spelled!(DropJobSource {
    Upload => "upload",
    ImportFolder => "import_folder",
});

/// One upload gesture, or one pass of the import folder.
#[derive(Debug, Clone, PartialEq)]
pub struct JobRecord {
    pub id: String,
    /// `None` for the import folder's jobs.
    pub user_id: Option<String>,
    pub user_name: String,
    pub status: DropJobStatus,
    pub created_at: f64,
    pub upload_name: String,
    pub staging_dir: String,
    pub error: Option<String>,
    pub source: DropJobSource,
    pub items: Vec<ItemRecord>,
}

/// One album-shaped folder of a job.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemRecord {
    pub id: i64,
    pub job_id: String,
    pub folder_name: String,
    pub status: DropItemStatus,
    pub updated_at: f64,
    pub release_group_mbid: Option<String>,
    pub album_title: Option<String>,
    pub artist_name: Option<String>,
    pub files_total: i64,
    pub files_imported: i64,
    /// The reason or summary, as one plain sentence.
    pub detail: Option<String>,
    /// Why the item stopped short, when it did.
    pub reason_code: Option<Reason>,
    /// The item's staged files: kept on upload items so sibling split items
    /// can be told apart from same-leaf subfolders across held actions and
    /// restarts (files still waiting are in the held list). An import-folder
    /// item names them below the import folder, and keeps the ones that went
    /// in once settled, until they have left the folder.
    pub staging_paths: Vec<String>,
}

/// Store failure: the database could not be read or written. The text
/// goes to the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The database was busy during `operation`; the call can run again.
    Busy { operation: String },
    /// Any other failure.
    Failed(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { operation } => write!(f, "database busy during {operation}"),
            Self::Failed(text) => f.write_str(text),
        }
    }
}

fn store_error(what: &str, error: DbError) -> StoreError {
    match error {
        DbError::Busy { operation } => StoreError::Busy { operation },
        other => StoreError::Failed(format!("drop import {what}: {other}")),
    }
}

fn read_error(error: DbError) -> StoreError {
    store_error("read", error)
}

fn write_error(error: DbError) -> StoreError {
    store_error("write", error)
}

impl JobRecord {
    /// The uploader, whose library the album joins once the files land. An
    /// upload is a curator's, so it never waits for approval; the import
    /// folder's albums belong to nobody.
    pub(crate) fn uploader(&self) -> Vec<Holder> {
        match (&self.user_id, self.source) {
            (Some(user_id), DropJobSource::Upload) => vec![Holder {
                user_id: user_id.clone(),
                approval: false,
                asked_at: (self.created_at * 1000.0).round() as i64,
                wants: Wants::Songs,
                pressed_at: None,
            }],
            _ => Vec::new(),
        }
    }

    /// One row of [`sql::JOB_ROW`], without its items.
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            user_id: row.get(1)?,
            user_name: row.get(2)?,
            status: row.get(3)?,
            created_at: secs(row.get(4)?),
            upload_name: row.get(5)?,
            staging_dir: row.get(6)?,
            error: row.get(7)?,
            source: row.get(8)?,
            items: Vec::new(),
        })
    }
}

impl ItemRecord {
    /// One row of [`sql::ITEM_ROW`].
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let paths: String = row.get(12)?;
        Ok(Self {
            id: row.get(0)?,
            job_id: row.get(1)?,
            folder_name: row.get(2)?,
            status: row.get(3)?,
            updated_at: secs(row.get(4)?),
            release_group_mbid: row.get(5)?,
            album_title: row.get(6)?,
            artist_name: row.get(7)?,
            files_total: row.get(8)?,
            files_imported: row.get(9)?,
            detail: row.get(10)?,
            reason_code: row
                .get::<_, Option<String>>(11)?
                .map(|code| Reason::from_stored(&code)),
            staging_paths: serde_json::from_str(&paths).unwrap_or_default(),
        })
    }
}

/// `job` with its items, read on the same connection.
fn with_items(conn: &rusqlite::Connection, mut job: JobRecord) -> rusqlite::Result<JobRecord> {
    job.items = conn
        .prepare_cached(sql::ITEMS_OF_JOB.text())?
        .query_map(params![job.id], ItemRecord::from_row)?
        .collect::<Result<_, _>>()?;
    Ok(job)
}

/// Maximum sibling inserts per writer-lane turn when splitting an item:
/// 1 UPDATE on the parent item plus at most 199 INSERTs = 200 rows/turn.
const SPLIT_CHUNK_INSERTS: usize = 199;

/// One part produced when splitting a multi-album drop-import item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitPart {
    pub files: Vec<String>,
    /// Optional replacement `folder_name` for this part (`None` keeps the
    /// parent item's `folder_name`).
    pub folder_name: Option<String>,
}

/// Drop-import rows over the application database.
#[derive(Clone)]
pub struct DropStore {
    db: AcquireDb,
}

impl DropStore {
    pub fn new(db: AcquireDb) -> Self {
        Self { db }
    }

    /// The database the rows live in, and its clock.
    pub fn db(&self) -> &AcquireDb {
        &self.db
    }

    /// Register an upload as processing.
    pub async fn create_job(
        &self,
        id: &str,
        user_id: &str,
        user_name: &str,
        upload_name: &str,
        staging_dir: &str,
    ) -> Result<(), StoreError> {
        let values = (
            id.to_owned(),
            user_id.to_owned(),
            user_name.to_owned(),
            upload_name.to_owned(),
            staging_dir.to_owned(),
            self.db.now_unix_f64(),
        );
        self.db
            .write("drop_import.create_job", move |tx| {
                let (id, user_id, user_name, upload_name, staging_dir, at) = values;
                tx.execute(
                    sql::INSERT_JOB.text(),
                    params![id, user_id, user_name, ms(at), upload_name, staging_dir],
                )?;
                Ok(())
            })
            .await
            .map_err(write_error)
    }

    /// Settle a job: completed or failed, with an optional note.
    pub async fn set_job_status(
        &self,
        id: &str,
        status: DropJobStatus,
        error: Option<String>,
    ) -> Result<(), StoreError> {
        let id = id.to_owned();
        self.db
            .write_background("drop_import.job_status", move |tx| {
                tx.execute(sql::SET_JOB_STATUS.text(), params![id, status, error])?;
                Ok(())
            })
            .await
            .map_err(write_error)
    }

    /// Add a job's processing items, one per `(folder name, paths)`, in one
    /// transaction, and answer their ids in order. A job either has every
    /// item or none, so a cut-off job is grouped again whole.
    pub async fn add_items(
        &self,
        job_id: &str,
        units: Vec<(String, Vec<String>)>,
    ) -> Result<Vec<i64>, StoreError> {
        let job_id = job_id.to_owned();
        let at = ms(self.db.now_unix_f64());
        self.db
            .write_background("drop_import.add_items", move |tx| {
                let mut ids = Vec::with_capacity(units.len());
                for (folder_name, paths) in units {
                    let total = i64::try_from(paths.len()).unwrap_or(i64::MAX);
                    let paths = serde_json::to_string(&paths).unwrap_or_else(|_| "[]".to_owned());
                    tx.execute(
                        sql::INSERT_ITEM.text(),
                        params![job_id, folder_name, total, paths, at],
                    )?;
                    ids.push(tx.last_insert_rowid());
                }
                Ok(ids)
            })
            .await
            .map_err(write_error)
    }

    /// Write an item's settled state, but only while it is still in
    /// `expected` status. Answers whether the write landed.
    pub async fn save_item(
        &self,
        item: &ItemRecord,
        expected: DropItemStatus,
    ) -> Result<bool, StoreError> {
        let item = item.clone();
        let clock = self.db.clock().clone();
        self.db
            .write_background("drop_import.save_item", move |tx| {
                Ok(write_item(
                    tx,
                    &item,
                    expected,
                    crate::db::unix_secs_f64(clock.as_ref()),
                )?)
            })
            .await
            .map_err(write_error)
    }

    /// Split processing item `item_id` into `parts`, returning their item IDs
    /// 1:1 with `parts` (with `item_id` keeping `parts[0]`). Runs internally in
    /// bounded chunks of at most 200 rows per writer-lane turn (1 UPDATE on
    /// `item_id` + up to 199 sibling INSERTs), keeping every intermediate
    /// committed prefix 100% disjoint and crash-safe. Returns `Ok(None)` if
    /// `item_id` is no longer queued/processing (e.g. cancelled by a concurrent
    /// import-folder switch).
    pub async fn split_item(
        &self,
        item_id: i64,
        parts: &[SplitPart],
    ) -> Result<Option<Vec<i64>>, StoreError> {
        let Some(first) = parts.first() else {
            return Ok(Some(Vec::new()));
        };
        let siblings = &parts[1..];
        let mut ids = Vec::with_capacity(parts.len());
        ids.push(item_id);
        let mut parent_meta: Option<(String, String)> = None;

        let mut offset = 0usize;
        loop {
            let end = (offset + SPLIT_CHUNK_INSERTS).min(siblings.len());
            let is_final = end == siblings.len();
            let chunk: Vec<SplitPart> = siblings[offset..end].to_vec();

            let parent_files: Vec<String> = if is_final {
                first.files.clone()
            } else {
                let tail_len: usize = siblings[end..].iter().map(|part| part.files.len()).sum();
                let mut remaining = Vec::with_capacity(first.files.len() + tail_len);
                remaining.extend(first.files.iter().cloned());
                for part in &siblings[end..] {
                    remaining.extend(part.files.iter().cloned());
                }
                remaining
            };
            let parent_folder_override = if is_final {
                first.folder_name.clone()
            } else {
                None
            };
            let known_meta = parent_meta.clone();
            let clock = self.db.clock().clone();
            let turn = self
                .db
                .write_background("drop_import.split_item", move |tx| {
                    let (job_id, parent_folder) = match known_meta {
                        Some(meta) => meta,
                        None => {
                            let Some(item) = tx
                                .query_row(
                                    sql::ITEM_BY_ID.text(),
                                    params![item_id],
                                    ItemRecord::from_row,
                                )
                                .optional()?
                            else {
                                return Ok(None);
                            };
                            (item.job_id, item.folder_name)
                        }
                    };
                    let at = clock.now_ms();
                    let parent_total = i64::try_from(parent_files.len()).unwrap_or(i64::MAX);
                    let parent_json =
                        serde_json::to_string(&parent_files).unwrap_or_else(|_| "[]".to_owned());
                    let changed = tx.execute(
                        sql::KEEP_FILES.text(),
                        params![
                            item_id,
                            parent_total,
                            parent_json,
                            at,
                            parent_folder_override
                        ],
                    )?;
                    if changed != 1 {
                        return Ok(None);
                    }
                    let mut chunk_ids = Vec::with_capacity(chunk.len());
                    for part in &chunk {
                        let total = i64::try_from(part.files.len()).unwrap_or(i64::MAX);
                        let files =
                            serde_json::to_string(&part.files).unwrap_or_else(|_| "[]".to_owned());
                        let folder = part.folder_name.as_deref().unwrap_or(&parent_folder);
                        tx.execute(
                            sql::INSERT_ITEM.text(),
                            params![job_id, folder, total, files, at],
                        )?;
                        chunk_ids.push(tx.last_insert_rowid());
                    }
                    Ok(Some(((job_id, parent_folder), chunk_ids)))
                })
                .await
                .map_err(write_error)?;

            let Some((meta, chunk_ids)) = turn else {
                return Ok(None);
            };
            parent_meta = Some(meta);
            ids.extend(chunk_ids);
            if is_final {
                break;
            }
            offset = end;
        }

        Ok(Some(ids))
    }

    /// Folders of `job_id` shared by more than one item (split multi-album
    /// folders whose sidecars stay untouched).
    pub async fn shared_folders_of_job(
        &self,
        job_id: &str,
    ) -> Result<std::collections::HashSet<String>, StoreError> {
        let job_id = job_id.to_owned();
        self.read("drop_import.shared_folders_of_job", move |conn| {
            conn.prepare_cached(sql::SHARED_FOLDERS_OF_JOB.text())?
                .query_map(params![job_id], |row| row.get::<_, String>(0))?
                .collect()
        })
        .await
    }

    /// Whether `item_id`'s folder was queued as several items, so its other
    /// files (covers, cue sheets) belong to none of them in particular.
    pub async fn shares_folder(&self, item_id: i64) -> Result<bool, StoreError> {
        self.read("drop_import.shares_folder", move |conn| {
            conn.query_row(sql::SHARES_FOLDER.text(), params![item_id], |row| {
                row.get(0)
            })
        })
        .await
    }

    /// Whether upload item `item_id` was split from a shared staging album
    /// folder (or is a loose-tracks unit): compares folded staging album
    /// directories beneath the job's `staging_dir` rather than leaf
    /// `folder_name` alone, so unsplit zips with same-leaf subfolders
    /// (`ArtistA/Greatest Hits` and `ArtistB/Greatest Hits`) do not collide.
    pub async fn upload_shares_staging_dir(&self, item_id: i64) -> Result<bool, StoreError> {
        let rows: Vec<(String, i64, String, String)> = self
            .read("drop_import.upload_shares_staging_dir", move |conn| {
                conn.prepare_cached(sql::UPLOAD_SIBLING_STAGING_PATHS.text())?
                    .query_map(params![item_id], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect()
            })
            .await?;
        let Some((staging_dir, _, _, _)) = rows.first() else {
            return Ok(false);
        };
        let staging_root = Path::new(staging_dir);
        let album_dirs = |raw_paths: &str| -> std::collections::HashSet<String> {
            serde_json::from_str::<Vec<String>>(raw_paths)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|path| {
                    let rel = Path::new(&path).strip_prefix(staging_root).ok()?;
                    let album = crate::import_folder::walk::album_folder(&rel.to_string_lossy());
                    (!album.is_empty()).then_some(album)
                })
                .collect()
        };
        let Some((_, _, own_folder, own_paths)) = rows.iter().find(|(_, id, _, _)| *id == item_id)
        else {
            return Ok(false);
        };
        if own_folder == super::extract::LOOSE_UNIT_NAME {
            return Ok(true);
        }
        let own_dirs = album_dirs(own_paths);
        if own_dirs.is_empty() {
            return Ok(false);
        }
        Ok(rows
            .iter()
            .filter(|(_, id, _, _)| *id != item_id)
            .any(|(_, _, _, paths)| {
                album_dirs(paths)
                    .iter()
                    .any(|album| own_dirs.contains(album))
            }))
    }

    /// Whether upload job `job_id` still has processing work or an open held
    /// entry needing its staging folder. When `closing` is true (called as the
    /// job loop finishes), `drop_import_jobs.status = 'processing'` is ignored
    /// so staging can be removed before `set_job_status(Completed)` runs.
    /// Returns `true` if the job is absent (fail-closed before deleting staging).
    pub async fn job_still_open(&self, job_id: &str, closing: bool) -> Result<bool, StoreError> {
        let job_id = job_id.to_owned();
        let open: Option<bool> = self
            .read("drop_import.job_still_open", move |conn| {
                conn.query_row(
                    sql::JOB_STILL_OPEN.text(),
                    params![job_id, closing],
                    |row| row.get(0),
                )
                .optional()
            })
            .await?;
        Ok(open.unwrap_or(true))
    }

    /// Claim a review item for a person's match: `needs_review` to
    /// `processing`, so a second click or a discard cannot race it.
    pub async fn claim_review(&self, item_id: i64) -> Result<bool, StoreError> {
        let clock = self.db.clock().clone();
        self.db
            .write("drop_import.claim_review", move |tx| {
                let changed =
                    tx.execute(sql::CLAIM_REVIEW.text(), params![item_id, clock.now_ms()])?;
                Ok(changed == 1)
            })
            .await
            .map_err(write_error)
    }

    /// One job with its items.
    pub async fn get_job(&self, id: &str) -> Result<Option<JobRecord>, StoreError> {
        let id = id.to_owned();
        self.read("drop_import.get_job", move |conn| {
            conn.query_row(sql::JOB_BY_ID.text(), params![id], JobRecord::from_row)
                .optional()?
                .map(|job| with_items(conn, job))
                .transpose()
        })
        .await
    }

    /// Newest jobs first, one user's or everyone's.
    pub async fn list_jobs(
        &self,
        user_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<JobRecord>, StoreError> {
        let user_id = user_id.map(str::to_owned);
        self.read("drop_import.list_jobs", move |conn| {
            let jobs: Vec<JobRecord> = conn
                .prepare_cached(sql::LIST_JOBS.text())?
                .query_map(params![user_id, limit], JobRecord::from_row)?
                .collect::<Result<_, _>>()?;
            jobs.into_iter().map(|job| with_items(conn, job)).collect()
        })
        .await
    }

    /// One item.
    pub async fn get_item(&self, id: i64) -> Result<Option<ItemRecord>, StoreError> {
        self.read("drop_import.get_item", move |conn| {
            conn.query_row(sql::ITEM_BY_ID.text(), params![id], ItemRecord::from_row)
                .optional()
        })
        .await
    }

    /// One read on the read pool.
    async fn read<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        F: FnOnce(&rusqlite::Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.db
            .db()
            .read(name, move |conn| op(conn).map_err(DbError::from))
            .await
            .map_err(read_error)
    }

    /// Startup: undo what a restart cut off. A hand match that was
    /// running (an item with a reason, or of a finished job) goes back to
    /// review; items of a job that was still being worked on wait with
    /// `reason`, and the job fails. An item back in review with no open
    /// entry gets one for its staged files below `root`, so its upload
    /// waits in the held list and is never lost to a restart. Answers how
    /// many jobs failed.
    pub async fn fail_stale_processing(
        &self,
        reason: Reason,
        root: &Path,
    ) -> Result<usize, StoreError> {
        let root = root.to_path_buf();
        let clock = self.db.clock().clone();
        let notifications = self.db.notifications().clone();
        self.db
            .write_background("drop_import.fail_stale", move |tx| {
                let now = clock.now_ms();
                let mut select = tx.prepare_cached(sql::CUT_OFF_ITEMS.text())?;
                type Cut = (
                    i64,
                    String,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    bool,
                    bool,
                );
                let cut: Vec<Cut> = select
                    .query_map([], |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                            row.get(7)?,
                            row.get(8)?,
                        ))
                    })?
                    .collect::<Result<_, _>>()?;
                drop(select);
                let rows = HeldRows::new(tx);
                for (id, staged, code, group, artist, album, user_id, job_live, user_known) in cut {
                    // A hand match keeps its own reason; an item of a job
                    // still being worked on was cut off part way.
                    let kept = code
                        .filter(|_| !job_live)
                        .map(|code| Reason::from_stored(&code));
                    let waits = kept.unwrap_or(reason);
                    tx.execute(
                        sql::RETURN_TO_REVIEW.text(),
                        params![waits.message(), waits.code(), now, kept.is_some(), id],
                    )?;
                    if !user_known || rows.entry_of_item(id)?.is_some() {
                        continue;
                    }
                    let files: Vec<NewFile> = serde_json::from_str::<Vec<String>>(&staged)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|path| {
                            let path = PathBuf::from(path);
                            let rel = path
                                .strip_prefix(&root)
                                .ok()?
                                .to_string_lossy()
                                .into_owned();
                            // A code an older build stored may name a
                            // reason no held file carries.
                            Some(NewFile::upload(&rel, waits.held()))
                        })
                        .collect();
                    if files.is_empty() {
                        continue;
                    }
                    let entry = NewEntry {
                        user_id,
                        origin: EntryOrigin::Upload,
                        key: GroupKey::Upload(id),
                        release_group_mbid: group,
                        recording_mbid: None,
                        drop_item_id: Some(id),
                        artist_name: artist,
                        album_title: album,
                    };
                    let (entry_id, recorded) = rows.hold(&entry, &files, now)?;
                    crate::held::store::record_import_held(
                        tx,
                        notifications.as_ref(),
                        entry_id,
                        &entry,
                        &files,
                        &recorded,
                    )?;
                }
                let jobs =
                    tx.execute(sql::FAIL_PROCESSING_JOBS.text(), params![reason.message()])?;
                Ok(jobs)
            })
            .await
            .map_err(write_error)
    }

    /// One pass of the import folder `folder`: the albums found ready
    /// (`(folder name, files below the folder)`, `listed` giving each file's
    /// size and modification time now), less every file an item is still
    /// working on or has still to remove and every file an open entry of the
    /// held list holds there, become one job, read and written in one
    /// transaction so nothing is queued twice. A held file that changed since
    /// it was listed is not the file a person was shown: while nobody acts on
    /// its entry, its row goes and the file is new work. Answers how many
    /// albums were queued.
    pub async fn queue_folder(
        &self,
        id: &str,
        folder: &str,
        units: Vec<(String, Vec<String>)>,
        listed: std::collections::HashMap<String, (i64, i64)>,
    ) -> Result<usize, StoreError> {
        let (id, folder) = (id.to_owned(), folder.to_owned());
        let clock = self.db.clock().clone();
        self.db
            .write_background("drop_import.queue_folder", move |tx| {
                let now = clock.now_ms();
                let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
                let mut changed: Vec<(i64, i64)> = Vec::new();
                {
                    let mut statement = tx.prepare_cached(sql::FOLDER_TAKEN.text())?;
                    let rows =
                        statement.query_map(params![folder], |row| row.get::<_, String>(0))?;
                    for paths in rows {
                        taken.extend(
                            serde_json::from_str::<Vec<String>>(&paths?).unwrap_or_default(),
                        );
                    }
                    type Held = (i64, i64, String, Option<i64>, Option<i64>, bool);
                    let mut statement =
                        tx.prepare_cached(crate::held::sql::IMPORT_FOLDER_HELD.text())?;
                    let rows = statement.query_map(params![folder], |row| {
                        Ok::<Held, _>((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    })?;
                    for row in rows {
                        let (file_id, entry_id, path, size, modified, waiting) = row?;
                        let differs = match (size, modified, listed.get(&path)) {
                            (Some(size), Some(modified), Some(now_is)) => {
                                (size, modified) != *now_is
                            }
                            _ => false,
                        };
                        if differs && waiting {
                            changed.push((entry_id, file_id));
                        } else {
                            taken.insert(path);
                        }
                    }
                }
                let rows = HeldRows::new(tx);
                for (entry_id, file_id) in changed {
                    rows.resolve(
                        entry_id,
                        &[file_id],
                        crate::held::store::FileState::Discarded,
                        now,
                    )?;
                }
                let units: Vec<(String, Vec<String>)> = units
                    .into_iter()
                    .map(|(name, files)| {
                        let files: Vec<String> = files
                            .into_iter()
                            .filter(|file| !taken.contains(file))
                            .collect();
                        (name, files)
                    })
                    .filter(|(_, files)| !files.is_empty())
                    .collect();
                if units.is_empty() {
                    return Ok(0);
                }
                let at = now;
                tx.execute(sql::INSERT_FOLDER_JOB.text(), params![id, at, folder])?;
                for (folder_name, paths) in &units {
                    let total = i64::try_from(paths.len()).unwrap_or(i64::MAX);
                    let paths = serde_json::to_string(paths).unwrap_or_else(|_| "[]".to_owned());
                    tx.execute(
                        sql::INSERT_ITEM.text(),
                        params![id, folder_name, total, paths, at],
                    )?;
                }
                Ok(units.len())
            })
            .await
            .map_err(write_error)
    }

    /// The import folder's albums still to run, oldest first.
    pub async fn folder_items(&self, folder: &str) -> Result<Vec<ItemRecord>, StoreError> {
        let folder = folder.to_owned();
        self.read("drop_import.folder_items", move |conn| {
            conn.prepare_cached(sql::FOLDER_PROCESSING.text())?
                .query_map(params![folder], ItemRecord::from_row)?
                .collect()
        })
        .await
    }

    /// The next import-folder item of `folder` still to run strictly after
    /// `after_id` (`ORDER BY id LIMIT 1`).
    pub async fn next_folder_item(
        &self,
        folder: &str,
        after_id: i64,
    ) -> Result<Option<ItemRecord>, StoreError> {
        let folder = folder.to_owned();
        self.read("drop_import.next_folder_item", move |conn| {
            conn.prepare_cached(sql::FOLDER_NEXT_PROCESSING.text())?
                .query_row(params![folder, after_id], ItemRecord::from_row)
                .optional()
        })
        .await
    }

    /// The import folder's settled albums whose imported files still wait
    /// to leave the folder.
    pub async fn folder_removals(&self, folder: &str) -> Result<Vec<ItemRecord>, StoreError> {
        let folder = folder.to_owned();
        self.read("drop_import.folder_removals", move |conn| {
            conn.prepare_cached(sql::FOLDER_REMOVALS.text())?
                .query_map(params![folder], ItemRecord::from_row)?
                .collect()
        })
        .await
    }

    /// How many of the import folder's albums are still to run.
    pub async fn folder_waiting(&self, folder: &str) -> Result<i64, StoreError> {
        let folder = folder.to_owned();
        self.read("drop_import.folder_waiting", move |conn| {
            conn.query_row(sql::FOLDER_WAITING.text(), params![folder], |row| {
                row.get(0)
            })
        })
        .await
    }

    /// Remove confirmed-settled paths from a settled import-folder item's
    /// pending `staging_paths`, preserving any concurrent appends or paths
    /// whose unlink transiently failed, then settle finished folder jobs.
    pub async fn prune_removals(
        &self,
        item_id: i64,
        confirmed: &[String],
    ) -> Result<(), StoreError> {
        if confirmed.is_empty() {
            return Ok(());
        }
        let confirmed: std::collections::HashSet<String> = confirmed.iter().cloned().collect();
        let clock = self.db.clock().clone();
        self.db
            .write_background("drop_import.prune_removals", move |tx| {
                let row: Option<(DropItemStatus, String)> = tx
                    .query_row(sql::ITEM_STATUS_AND_PATHS.text(), params![item_id], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .optional()?;
                if let Some((status, raw)) = row
                    && status != DropItemStatus::Processing
                {
                    let mut paths: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
                    paths.retain(|path| !confirmed.contains(path));
                    let json = serde_json::to_string(&paths).unwrap_or_else(|_| "[]".to_owned());
                    tx.execute(
                        sql::SET_REMOVALS.text(),
                        params![item_id, json, clock.now_ms()],
                    )?;
                }
                tx.execute(sql::SETTLE_FOLDER_JOBS.text(), [])?;
                Ok(())
            })
            .await
            .map_err(write_error)
    }

    /// Import-folder jobs with nothing left to run complete.
    pub async fn settle_folder_jobs(&self) -> Result<(), StoreError> {
        self.db
            .write_background("drop_import.settle_folder_jobs", |tx| {
                tx.execute(sql::SETTLE_FOLDER_JOBS.text(), [])?;
                Ok(())
            })
            .await
            .map_err(write_error)
    }

    /// The import folder is now `folder` (`None`: off). Albums of any other
    /// folder not yet started fail with that reason, and no file there is
    /// touched. Its leftovers stay listed and its imported files still wait
    /// to leave it, should it be the import folder again. Answers how many
    /// albums it let go.
    pub async fn leave_other_folders(&self, folder: Option<&str>) -> Result<usize, StoreError> {
        let folder = folder.map(str::to_owned);
        let clock = self.db.clock().clone();
        self.db
            .write_background("drop_import.leave_other_folders", move |tx| {
                let now = clock.now_ms();
                let note = "The import folder was changed; its files were left where they were.";
                let left = tx.execute(
                    sql::FAIL_OTHER_FOLDER_ITEMS.text(),
                    params![folder, note, Reason::Interrupted.code(), now],
                )?;
                tx.execute(sql::FAIL_OTHER_FOLDER_JOBS.text(), params![folder, note])?;
                Ok(left)
            })
            .await
            .map_err(write_error)
    }

    /// Jobs still processing that have no items yet (cut off while their
    /// upload was being unpacked), with their staging folders.
    pub async fn processing_jobs_without_items(&self) -> Result<Vec<(String, String)>, StoreError> {
        self.read("drop_import.jobs_without_items", |conn| {
            conn.prepare_cached(sql::JOBS_WITHOUT_ITEMS.text())?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
        .await
    }

    /// Every job's staging folder, and whether it is kept: the job is
    /// still being worked on, or one of its items is, or waits in an open
    /// entry of the held list.
    pub async fn staging_dirs(&self) -> Result<Vec<(String, bool)>, StoreError> {
        self.read("drop_import.staging_dirs", |conn| {
            conn.prepare_cached(sql::STAGING_DIRS.text())?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
        .await
    }
}

/// SQL statement for [`DropStore::next_folder_item`] (exposed for
/// `EXPLAIN QUERY PLAN` schema tests).
pub fn folder_next_processing_sql() -> &'static str {
    sql::FOLDER_NEXT_PROCESSING.text()
}

/// Write an item's settled state on `conn`, but only while it is still in
/// `expected` status. Answers whether the write landed.
pub(crate) fn write_item(
    conn: &rusqlite::Connection,
    item: &ItemRecord,
    expected: DropItemStatus,
    at: f64,
) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        sql::SAVE_ITEM.text(),
        params![
            item.id,
            expected,
            item.status,
            item.release_group_mbid,
            item.album_title,
            item.artist_name,
            item.files_total,
            item.files_imported,
            item.detail,
            item.reason_code.map(Reason::code),
            serde_json::to_string(&item.staging_paths).unwrap_or_else(|_| "[]".to_owned()),
            ms(at),
        ],
    )?;
    Ok(changed == 1)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;

    #[tokio::test]
    async fn split_item_chunks_past_500_rows_disjointly_and_aborts_when_cancelled() {
        let db = AcquireDb::scratch().expect("scratch db");
        let store = DropStore::new(db.clone());
        let queued = store
            .queue_folder(
                "job-big-split",
                "/import",
                vec![(
                    "HugeMixed".to_owned(),
                    vec!["HugeMixed/placeholder.flac".to_owned()],
                )],
                HashMap::new(),
            )
            .await
            .expect("queue");
        assert_eq!(queued, 1);
        let items = store.folder_items("/import").await.expect("items");
        let item_id = items[0].id;

        // 520 parts forces 3 writer-lane turns (199 + 199 + 121 sibling inserts).
        let parts: Vec<SplitPart> = (0..520)
            .map(|idx| SplitPart {
                files: vec![format!("HugeMixed/album_{idx:03}_t1.flac")],
                folder_name: (idx == 519).then(|| "CustomRest".to_owned()),
            })
            .collect();

        let ids = store
            .split_item(item_id, &parts)
            .await
            .expect("split succeeds")
            .expect("item was still processing");
        assert_eq!(ids.len(), 520);
        assert_eq!(ids[0], item_id);

        let all_items = store.folder_items("/import").await.expect("split items");
        assert_eq!(all_items.len(), 520);
        let by_id: HashMap<i64, ItemRecord> =
            all_items.into_iter().map(|item| (item.id, item)).collect();
        let mut seen_files = HashSet::new();
        for (idx, (id, part)) in ids.iter().zip(&parts).enumerate() {
            let row = by_id.get(id).expect("returned id exists");
            assert_eq!(row.staging_paths, part.files, "1:1 file match at {idx}");
            assert_eq!(row.files_total, 1);
            let expected_folder = part.folder_name.as_deref().unwrap_or("HugeMixed");
            assert_eq!(row.folder_name, expected_folder);
            for path in &row.staging_paths {
                assert!(seen_files.insert(path.clone()), "disjoint file {path}");
            }
        }
        assert_eq!(seen_files.len(), 520);

        // Concurrent cancel (`leave_other_folders`) makes KEEP_FILES return changed == 0 -> Ok(None).
        let left = store
            .leave_other_folders(Some("/other-import"))
            .await
            .expect("leave other folders");
        assert_eq!(left, 520);

        let extra_parts = vec![
            SplitPart {
                files: vec!["HugeMixed/x1.flac".to_owned()],
                folder_name: None,
            },
            SplitPart {
                files: vec!["HugeMixed/x2.flac".to_owned()],
                folder_name: None,
            },
        ];
        let cancelled = store
            .split_item(item_id, &extra_parts)
            .await
            .expect("cancelled split does not error");
        assert_eq!(cancelled, None, "non-processing item must return Ok(None)");

        let total_rows: i64 = db
            .db()
            .read("test.count_items", |conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM drop_import_items WHERE job_id = 'job-big-split'",
                    [],
                    |row| row.get(0),
                )
                .map_err(DbError::from)
            })
            .await
            .expect("count items");
        assert_eq!(
            total_rows, 520,
            "cancelled split must insert zero sibling rows"
        );
    }

    #[tokio::test]
    async fn shared_folders_of_job_uses_job_index_with_and_without_sqlite_stat1() {
        let db = AcquireDb::scratch().expect("scratch db");
        let store = DropStore::new(db.clone());
        store
            .queue_folder(
                "job-plan",
                "/import",
                vec![
                    (
                        "SharedA".to_owned(),
                        vec!["SharedA/1.flac".to_owned(), "SharedA/2.flac".to_owned()],
                    ),
                    ("SoloB".to_owned(), vec!["SoloB/1.flac".to_owned()]),
                ],
                HashMap::new(),
            )
            .await
            .expect("queue");
        let items = store.folder_items("/import").await.expect("items");
        let shared_item = items
            .iter()
            .find(|item| item.folder_name == "SharedA")
            .expect("SharedA")
            .id;
        store
            .split_item(
                shared_item,
                &[
                    SplitPart {
                        files: vec!["SharedA/1.flac".to_owned()],
                        folder_name: None,
                    },
                    SplitPart {
                        files: vec!["SharedA/2.flac".to_owned()],
                        folder_name: None,
                    },
                ],
            )
            .await
            .expect("split")
            .expect("split ids");

        let shared = store
            .shared_folders_of_job("job-plan")
            .await
            .expect("shared folders");
        assert_eq!(shared, HashSet::from(["SharedA".to_owned()]));

        assert!(store.shares_folder(shared_item).await.expect("shares"));
        let solo_item = items
            .iter()
            .find(|item| item.folder_name == "SoloB")
            .expect("SoloB")
            .id;
        assert!(!store.shares_folder(solo_item).await.expect("solo"));

        async fn explain(
            db: &AcquireDb,
            sql_text: &'static str,
            job_or_id: Option<i64>,
        ) -> Vec<String> {
            db.db()
                .read("test.explain_shared_folders", move |conn| {
                    let sql = format!("EXPLAIN QUERY PLAN {sql_text}");
                    let mut stmt = conn.prepare(&sql).map_err(DbError::from)?;
                    let lines: Vec<String> = match job_or_id {
                        Some(id) => stmt
                            .query_map(params![id], |row| row.get::<_, String>(3))
                            .map_err(DbError::from)?
                            .collect::<Result<_, _>>()
                            .map_err(DbError::from)?,
                        None => stmt
                            .query_map(params!["job-plan"], |row| row.get::<_, String>(3))
                            .map_err(DbError::from)?
                            .collect::<Result<_, _>>()
                            .map_err(DbError::from)?,
                    };
                    Ok::<_, DbError>(lines)
                })
                .await
                .expect("explain")
        }

        async fn check_plans(db: &AcquireDb, shared_item: i64, phase: &str) {
            let job_plan = explain(db, sql::SHARED_FOLDERS_OF_JOB.text(), None)
                .await
                .join(" | ");
            assert!(
                job_plan.contains("USING INDEX idx_drop_import_items_job"),
                "SHARED_FOLDERS_OF_JOB ({phase}) must use idx_drop_import_items_job: {job_plan}"
            );
            assert!(
                !job_plan.contains("SCAN drop_import_items"),
                "SHARED_FOLDERS_OF_JOB ({phase}) must not table-scan: {job_plan}"
            );

            let item_plan = explain(db, sql::SHARES_FOLDER.text(), Some(shared_item))
                .await
                .join(" | ");
            assert!(
                item_plan.contains("SEARCH i USING INTEGER PRIMARY KEY")
                    && item_plan.contains("SEARCH o USING INDEX idx_drop_import_items_job"),
                "SHARES_FOLDER ({phase}) must search i by pk and o via idx_drop_import_items_job: {item_plan}"
            );
            assert!(
                !item_plan.contains("SCAN drop_import_items")
                    && !item_plan.contains("SCAN i")
                    && !item_plan.contains("SCAN o"),
                "SHARES_FOLDER ({phase}) must not table-scan: {item_plan}"
            );
        }

        check_plans(&db, shared_item, "without sqlite_stat1").await;

        db.write("test.analyze", |tx| {
            tx.execute_batch("ANALYZE;")?;
            Ok(())
        })
        .await
        .expect("analyze");

        check_plans(&db, shared_item, "with sqlite_stat1").await;
    }

    #[tokio::test]
    async fn upload_split_and_tidy_queries_use_indexes_with_and_without_sqlite_stat1() {
        let db = AcquireDb::scratch().expect("scratch db");
        db.add_user("u-1", "Cora", "user").await.expect("add user");
        let store = DropStore::new(db.clone());
        let staging = "/staging/job-upload-split";
        store
            .create_job("job-upload-split", "u-1", "Cora", "Mixed.zip", staging)
            .await
            .expect("create job");
        let ids = store
            .add_items(
                "job-upload-split",
                vec![
                    (
                        "Bought".to_owned(),
                        vec![
                            format!("{staging}/Mixed/Bought/CD1/01.flac"),
                            format!("{staging}/Mixed/Bought/CD2/02.flac"),
                        ],
                    ),
                    (
                        "Greatest Hits".to_owned(),
                        vec![format!("{staging}/Mixed/ArtistA/Greatest Hits/01.flac")],
                    ),
                    (
                        "Greatest Hits".to_owned(),
                        vec![format!("{staging}/Mixed/ArtistB/Greatest Hits/01.flac")],
                    ),
                ],
            )
            .await
            .expect("add items");
        let [bought_id, gh_a_id, gh_b_id] = ids.as_slice() else {
            panic!("expected 3 items");
        };
        let split_ids = store
            .split_item(
                *bought_id,
                &[
                    SplitPart {
                        files: vec![format!("{staging}/Mixed/Bought/CD1/01.flac")],
                        folder_name: None,
                    },
                    SplitPart {
                        files: vec![format!("{staging}/Mixed/Bought/CD2/02.flac")],
                        folder_name: None,
                    },
                    SplitPart {
                        files: vec![format!("{staging}/Mixed/Bought/03_untagged.flac")],
                        folder_name: Some(super::super::extract::LOOSE_UNIT_NAME.to_owned()),
                    },
                ],
            )
            .await
            .expect("split upload")
            .expect("split ids");
        let &[part_cd1, part_cd2, part_loose] = split_ids.as_slice() else {
            panic!("expected 3 split parts");
        };

        assert!(
            store
                .upload_shares_staging_dir(part_cd1)
                .await
                .expect("cd1 shares"),
            "split parts under CD1/CD2 of the same album dir must share staging dir"
        );
        assert!(
            store
                .upload_shares_staging_dir(part_cd2)
                .await
                .expect("cd2 shares")
        );
        assert!(
            store
                .upload_shares_staging_dir(part_loose)
                .await
                .expect("loose shares"),
            "LOOSE_UNIT_NAME split part must report shared"
        );
        assert!(
            !store
                .upload_shares_staging_dir(*gh_a_id)
                .await
                .expect("gh_a solo"),
            "unsplit ArtistA/Greatest Hits must not collide with ArtistB/Greatest Hits"
        );
        assert!(
            !store
                .upload_shares_staging_dir(*gh_b_id)
                .await
                .expect("gh_b solo")
        );

        // `job_still_open`: true while job processing, true while any item processing,
        // false for `closing = true` once all items settled with no open holds while
        // `j.status = 'processing'`, true while an open held entry exists, false once
        // all settled and closed.
        assert!(
            store
                .job_still_open("job-upload-split", false)
                .await
                .expect("job processing")
        );
        assert!(
            store
                .job_still_open("job-upload-split", true)
                .await
                .expect("processing item keeps closing job open")
        );
        assert!(
            store
                .job_still_open("missing-job", false)
                .await
                .expect("missing fails closed")
        );
        db.write("test.settle_items_while_job_processing", |tx| {
            tx.execute(
                "UPDATE drop_import_items SET status = 'imported' WHERE job_id = 'job-upload-split'",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("settle items while job processing");
        assert!(
            store
                .job_still_open("job-upload-split", false)
                .await
                .expect("j.status = processing keeps non-closing job open"),
            "non-closing check must treat processing job as open even when all items settled"
        );
        assert!(
            !store.job_still_open("job-upload-split", true).await.expect(
                "closing check ignores j.status = processing when items settled and no holds"
            ),
            "closing check must treat processing job as ready to clean once items settled with no holds"
        );
        db.write("test.reopen_one_item", move |tx| {
            tx.execute(
                "UPDATE drop_import_items SET status = 'processing' WHERE id = ?1",
                params![part_loose],
            )?;
            Ok(())
        })
        .await
        .expect("reopen one item");
        store
            .set_job_status("job-upload-split", DropJobStatus::Completed, None)
            .await
            .expect("complete job");
        assert!(
            store
                .job_still_open("job-upload-split", false)
                .await
                .expect("processing item keeps job open")
        );
        db.write("test.settle_items_and_hold", move |tx| {
            tx.execute(
                "UPDATE drop_import_items SET status = 'imported' WHERE job_id = 'job-upload-split'",
                [],
            )?;
            tx.execute(
                "INSERT INTO acquire_held_entries (user_id, origin, group_key, drop_item_id, \
                 state, created_at, expires_at) VALUES ('u-1', 'upload', 'upload:hold', ?1, \
                 'held', 1, 9999999999999)",
                params![part_loose],
            )?;
            Ok(())
        })
        .await
        .expect("hold entry");
        assert!(
            store
                .job_still_open("job-upload-split", false)
                .await
                .expect("open held entry keeps job open")
        );
        db.write("test.resolve_hold", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET state = 'resolved' WHERE drop_item_id = ?1",
                params![part_loose],
            )?;
            Ok(())
        })
        .await
        .expect("resolve hold");
        assert!(
            !store
                .job_still_open("job-upload-split", false)
                .await
                .expect("closed job with no open holds is not open")
        );

        async fn check_upload_plans(db: &AcquireDb, item_id: i64, phase: &str) {
            let still_open_plan: String = db
                .db()
                .read("test.explain_job_still_open", |conn| {
                    let sql = format!("EXPLAIN QUERY PLAN {}", sql::JOB_STILL_OPEN.text());
                    let mut stmt = conn.prepare(&sql).map_err(DbError::from)?;
                    let lines: Vec<String> = stmt
                        .query_map(params!["job-upload-split", false], |row| {
                            row.get::<_, String>(3)
                        })
                        .map_err(DbError::from)?
                        .collect::<Result<_, _>>()
                        .map_err(DbError::from)?;
                    Ok::<_, DbError>(lines.join(" | "))
                })
                .await
                .expect("explain JOB_STILL_OPEN");
            assert!(
                still_open_plan
                    .contains("SEARCH j USING INDEX sqlite_autoindex_drop_import_jobs_1")
                    && still_open_plan.contains("SEARCH i USING INDEX idx_drop_import_items_job")
                    && still_open_plan
                        .contains("SEARCH e USING INDEX idx_acquire_held_entries_drop_item"),
                "JOB_STILL_OPEN ({phase}) must use PK + idx_drop_import_items_job + idx_acquire_held_entries_drop_item: {still_open_plan}"
            );
            assert!(
                !still_open_plan.contains("SCAN "),
                "JOB_STILL_OPEN ({phase}) must not table-scan: {still_open_plan}"
            );

            let sibling_plan: String = db
                .db()
                .read("test.explain_upload_siblings", move |conn| {
                    let sql = format!(
                        "EXPLAIN QUERY PLAN {}",
                        sql::UPLOAD_SIBLING_STAGING_PATHS.text()
                    );
                    let mut stmt = conn.prepare(&sql).map_err(DbError::from)?;
                    let lines: Vec<String> = stmt
                        .query_map(params![item_id], |row| row.get::<_, String>(3))
                        .map_err(DbError::from)?
                        .collect::<Result<_, _>>()
                        .map_err(DbError::from)?;
                    Ok::<_, DbError>(lines.join(" | "))
                })
                .await
                .expect("explain UPLOAD_SIBLING_STAGING_PATHS");
            assert!(
                sibling_plan.contains("SEARCH i USING INTEGER PRIMARY KEY")
                    && sibling_plan
                        .contains("SEARCH j USING INDEX sqlite_autoindex_drop_import_jobs_1")
                    && sibling_plan.contains("SEARCH o USING INDEX idx_drop_import_items_job"),
                "UPLOAD_SIBLING_STAGING_PATHS ({phase}) must use PKs + idx_drop_import_items_job: {sibling_plan}"
            );
            assert!(
                !sibling_plan.contains("SCAN "),
                "UPLOAD_SIBLING_STAGING_PATHS ({phase}) must not table-scan: {sibling_plan}"
            );
        }

        check_upload_plans(&db, part_cd1, "without sqlite_stat1").await;

        db.write("test.analyze_upload", |tx| {
            tx.execute_batch("ANALYZE;")?;
            Ok(())
        })
        .await
        .expect("analyze");

        check_upload_plans(&db, part_cd1, "with sqlite_stat1").await;
    }
}
