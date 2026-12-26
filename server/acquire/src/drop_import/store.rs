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
use crate::target::SongAlbum;
use droppedneedle_library::holdings::Holder;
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
    /// The item's staged files while it is processed; empty once settled
    /// (files still waiting are in the held list). An import-folder item
    /// names them below the import folder, and keeps the ones that went in
    /// once settled, until they have left the folder.
    pub staging_paths: Vec<String>,
}

/// Part of an item's files, run as an item of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPart {
    /// Its files: below the import folder, or an upload's staged paths.
    pub files: Vec<String>,
    /// The album one song's sound proved it belongs on.
    pub album: Option<SongAlbum>,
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

    /// Queue item `item`, still to run, as one item for each of `parts`, in
    /// one transaction: it keeps the first part, and the others follow it.
    /// Answers each part's item.
    pub async fn split_item(
        &self,
        item: &ItemRecord,
        parts: Vec<FolderPart>,
    ) -> Result<Vec<i64>, StoreError> {
        let item = item.clone();
        let clock = self.db.clock().clone();
        self.db
            .write_background("drop_import.split_item", move |tx| {
                let at = clock.now_ms();
                let mut ids = Vec::with_capacity(parts.len());
                for (index, FolderPart { files, album }) in parts.iter().enumerate() {
                    let total = i64::try_from(files.len()).unwrap_or(i64::MAX);
                    let files = serde_json::to_string(files).unwrap_or_else(|_| "[]".to_owned());
                    let group = album.as_ref().map(|album| &album.release_group_mbid);
                    let title = album.as_ref().map(|album| &album.title);
                    let artist = album.as_ref().map(|album| &album.artist);
                    if index == 0 {
                        tx.execute(
                            sql::KEEP_PART.text(),
                            params![item.id, total, files, at, group, title, artist],
                        )?;
                        ids.push(item.id);
                    } else {
                        tx.execute(
                            sql::INSERT_PART.text(),
                            params![
                                item.job_id,
                                item.folder_name,
                                total,
                                files,
                                at,
                                group,
                                title,
                                artist
                            ],
                        )?;
                        ids.push(tx.last_insert_rowid());
                    }
                }
                Ok(ids)
            })
            .await
            .map_err(write_error)
    }

    /// Whether `item_id`'s folder was queued as several items, so its other
    /// files (covers, cue sheets) belong to none of them in particular.
    pub async fn shares_folder(&self, item_id: i64) -> Result<bool, StoreError> {
        self.db
            .db()
            .read("drop_import.shares_folder", move |conn| {
                Ok(
                    conn.query_row(sql::SHARES_FOLDER.text(), params![item_id], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .map_err(read_error)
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
                .prepare(sql::LIST_JOBS.text())?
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
                let mut select = tx.prepare(sql::CUT_OFF_ITEMS.text())?;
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
    /// it was listed is not the file a person was shown, and one left before
    /// folders were split gets one look by those rules: while nobody acts on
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
                let mut again: std::collections::BTreeMap<i64, Vec<i64>> =
                    std::collections::BTreeMap::new();
                {
                    let mut statement = tx.prepare(sql::FOLDER_TAKEN.text())?;
                    let rows =
                        statement.query_map(params![folder], |row| row.get::<_, String>(0))?;
                    for paths in rows {
                        taken.extend(
                            serde_json::from_str::<Vec<String>>(&paths?).unwrap_or_default(),
                        );
                    }
                    type Held = (i64, i64, String, Option<i64>, Option<i64>, bool, bool);
                    let mut statement = tx.prepare(crate::held::sql::IMPORT_FOLDER_HELD.text())?;
                    let rows = statement.query_map(params![folder], |row| {
                        Ok::<Held, _>((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    })?;
                    for row in rows {
                        let (file_id, entry_id, path, size, modified, waiting, look) = row?;
                        let differs = match (size, modified, listed.get(&path)) {
                            (Some(size), Some(modified), Some(now_is)) => {
                                (size, modified) != *now_is
                            }
                            _ => false,
                        };
                        if (differs || look) && waiting && listed.contains_key(&path) {
                            again.entry(entry_id).or_default().push(file_id);
                        } else {
                            taken.insert(path);
                        }
                    }
                }
                let rows = HeldRows::new(tx);
                for (entry_id, file_ids) in again {
                    rows.resolve(
                        entry_id,
                        &file_ids,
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
            conn.prepare(sql::FOLDER_PROCESSING.text())?
                .query_map(params![folder], ItemRecord::from_row)?
                .collect()
        })
        .await
    }

    /// The import folder's settled albums whose imported files still wait
    /// to leave the folder.
    pub async fn folder_removals(&self, folder: &str) -> Result<Vec<ItemRecord>, StoreError> {
        let folder = folder.to_owned();
        self.read("drop_import.folder_removals", move |conn| {
            conn.prepare(sql::FOLDER_REMOVALS.text())?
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

    /// A settled import-folder item is done with its files.
    pub async fn clear_removals(&self, item_id: i64) -> Result<(), StoreError> {
        let clock = self.db.clock().clone();
        self.db
            .write_background("drop_import.clear_removals", move |tx| {
                tx.execute(sql::CLEAR_REMOVALS.text(), params![item_id, clock.now_ms()])?;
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
            conn.prepare(sql::JOBS_WITHOUT_ITEMS.text())?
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
            conn.prepare(sql::STAGING_DIRS.text())?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
        .await
    }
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
