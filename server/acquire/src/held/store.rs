//! Rows of the held list: entries and their files, read and written on
//! a connection the caller holds, so a file's resolution and its entry's
//! commit in one transaction.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::sql;
pub use super::types::{
    Entry, EntryOrigin, EntryState, FileState, ForensicEvidence, GroupKey, HeldFile, HeldRoot,
    NewEntry, NewFile, Pairing,
};
use crate::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
    NotificationSink,
};
use crate::reason::Reason;

/// How long an entry is kept after it was made, or after its newest file
/// arrived: 90 days.
pub const KEEP_MS: i64 = 90 * 86_400_000;

/// Tasks asked about held files per statement, well under SQLite's limit
/// on bound values.
const ASKS_CHUNK: usize = 500;

/// The gaps between automatic retries of an entry whose files our side
/// could not take: 5 and 15 minutes, half an hour, then 1, 2, 4, 8 and 24
/// hours, then daily until the entry expires.
const RETRY_GAPS_MS: [i64; 8] = [
    5 * 60_000,
    15 * 60_000,
    30 * 60_000,
    3_600_000,
    2 * 3_600_000,
    4 * 3_600_000,
    8 * 3_600_000,
    24 * 3_600_000,
];

/// The reasons drop import's local-only rule holds an upload or an
/// import-folder album for: nothing names one album to place it as, the
/// library has it already, or its tags name an album the library has.
pub fn local_only_reason(reason: Reason) -> bool {
    matches!(reason, Reason::NoAlbumMatch | Reason::TagsDisagree)
}

/// The gap before the next retry, after `tries` retries in a row.
pub fn retry_gap(tries: i64) -> i64 {
    let step = usize::try_from(tries).unwrap_or(0);
    RETRY_GAPS_MS[step.min(RETRY_GAPS_MS.len() - 1)]
}

/// The held list over one connection: a transaction for writes, any
/// connection for reads.
pub struct HeldRows<'c> {
    conn: &'c Connection,
}

/// Maximum held files stored on one `GroupKey::ImportLoose` bucket entry before
/// rolling over to the next bucket index.
pub const LOOSE_BUCKET_CAP: usize = 100;

/// Identity, claim state, expiry, and owning drop item of an existing open held entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenEntry {
    pub id: i64,
    pub state: EntryState,
    pub expires_at: Option<i64>,
    pub drop_item_id: Option<i64>,
}

/// Result of [`HeldRows::hold_detailed`].
#[derive(Debug, Clone)]
pub struct HoldOutcome {
    pub entry_id: i64,
    pub recorded: Vec<Option<i64>>,
    /// True when the files joined an existing open entry owned by a different
    /// `drop_item_id` (for example a second loose chunk appending into an
    /// earlier chunk's `ImportLoose` bucket).
    pub joined_other_owner: bool,
}

/// Result of checking which files are already held in an open entry.
#[derive(Debug, Clone)]
pub struct AlreadyHeld {
    pub flags: Vec<bool>,
    /// True when the open entry is currently claimed (`state = 'placing'`).
    pub placing: bool,
}

/// An open held entry that blocks a download task, and the account that
/// owns it (`None` for import-folder work).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldEntryRef {
    pub entry_id: i64,
    pub owner_user_id: Option<String>,
}

/// A held file a removed-album clean-up claimed: file id, entry id and path.
pub type ClaimedFile = (i64, i64, String);

/// What a removed-album clean-up claimed.
#[derive(Debug, Default)]
pub struct RemovedAlbumClaim {
    /// The entries claimed.
    pub claimed: Vec<i64>,
    /// Their held files.
    pub files: Vec<ClaimedFile>,
    /// Open entries of the album something else holds, left alone.
    pub in_use: usize,
}

/// Filter and cursor window for [`HeldRows::list_page`].
#[derive(Debug, Clone)]
pub struct ListPageQuery {
    /// Narrow to entries for this release-group MBID.
    pub release_group_mbid: Option<String>,
    /// Narrow to entries for this download task id.
    pub task_id: Option<String>,
    /// Narrow to one open entry id.
    pub entry_id: Option<i64>,
    /// Keyset cursor `(created_at, id)` to read strictly after.
    pub after: Option<(i64, i64)>,
    /// Maximum number of entries to return.
    pub limit: usize,
}

impl<'c> HeldRows<'c> {
    pub fn new(conn: &'c Connection) -> Self {
        Self { conn }
    }

    /// Hold `files` in the open entry `entry` names, made if there is
    /// none. A file whose track (or, unpaired, whose name; or full relative
    /// path for import-folder / loose entries) the entry already holds is not
    /// held again: its answer is `None` and the caller keeps no copy of it.
    /// Every file held pushes the entry's expiry to 90 days after `now`,
    /// never earlier than it was.
    pub fn hold(
        &self,
        entry: &NewEntry,
        files: &[NewFile],
        now: i64,
    ) -> rusqlite::Result<(i64, Vec<Option<i64>>)> {
        let out = self.hold_detailed(entry, files, now)?;
        Ok((out.entry_id, out.recorded))
    }

    /// Like [`Self::hold`], returning [`HoldOutcome`] with atomic loose-bucket
    /// rollover (skipping `'placing'` entries and rolling past [`LOOSE_BUCKET_CAP`])
    /// and reporting whether the files joined an entry owned by another
    /// `drop_item_id`.
    pub fn hold_detailed(
        &self,
        entry: &NewEntry,
        files: &[NewFile],
        now: i64,
    ) -> rusqlite::Result<HoldOutcome> {
        let (key, found_open) = match &entry.key {
            GroupKey::ImportLoose {
                job_id,
                folder,
                bucket,
            } => {
                let mut current = *bucket;
                loop {
                    let candidate_key = GroupKey::ImportLoose {
                        job_id: job_id.clone(),
                        folder: folder.clone(),
                        bucket: current,
                    }
                    .text();
                    let open = self.open_entry_by_key(entry.user_id.as_deref(), &candidate_key)?;
                    let Some(open) = open else {
                        break (candidate_key, None);
                    };
                    if open.state == EntryState::Placing {
                        current = current.saturating_add(1);
                        continue;
                    }
                    let existing_count: i64 = self.conn.query_row(
                        sql::HELD_FILE_COUNT.text(),
                        params![open.id],
                        |row| row.get(0),
                    )?;
                    let count = usize::try_from(existing_count.max(0)).unwrap_or(usize::MAX);
                    if count.saturating_add(files.len()) > LOOSE_BUCKET_CAP {
                        current = current.saturating_add(1);
                        continue;
                    }
                    break (candidate_key, Some(open));
                }
            }
            _ => {
                let candidate_key = entry.key.text();
                let open = self.open_entry_by_key(entry.user_id.as_deref(), &candidate_key)?;
                (candidate_key, open)
            }
        };
        let joined_other_owner = found_open.is_some_and(|open| {
            open.drop_item_id.is_some() && open.drop_item_id != entry.drop_item_id
        });
        let found: Option<i64> = found_open.map(|open| open.id);
        // The import folder's files are a person's own copies: no expiry.
        let expires = (entry.origin != EntryOrigin::ImportFolder).then_some(now + KEEP_MS);
        let group = entry
            .release_group_mbid
            .as_deref()
            .filter(|group| !group.is_empty())
            .map(str::to_ascii_lowercase);
        let entry_id = match found {
            Some(id) => id,
            None => {
                self.conn.execute(
                    sql::INSERT_ENTRY.text(),
                    params![
                        entry.user_id,
                        entry.origin.as_str(),
                        key,
                        group,
                        entry.recording_mbid.as_deref().map(str::to_ascii_lowercase),
                        entry.drop_item_id,
                        entry.artist_name,
                        entry.album_title,
                        now,
                        expires,
                    ],
                )?;
                self.conn.last_insert_rowid()
            }
        };
        let dedup_by_path = entry.origin == EntryOrigin::ImportFolder
            || matches!(entry.key, GroupKey::ImportLoose { .. });
        let mut held = Vec::with_capacity(files.len());
        for file in files {
            let same: Option<i64> = if dedup_by_path {
                self.conn
                    .query_row(
                        sql::SAME_FILE_BY_PATH.text(),
                        params![entry_id, file.path],
                        |row| row.get(0),
                    )
                    .optional()?
            } else {
                self.conn
                    .query_row(
                        sql::SAME_FILE.text(),
                        params![
                            entry_id,
                            file.pairing
                                .release_track_mbid
                                .as_deref()
                                .filter(|id| !id.is_empty()),
                            file.original_name
                        ],
                        |row| row.get(0),
                    )
                    .optional()?
            };
            if same.is_some() {
                tracing::info!(
                    entry_id,
                    file = %file.original_name,
                    "the entry already holds this track or file; not held twice"
                );
                held.push(None);
                continue;
            }
            self.conn.execute(
                sql::INSERT_FILE.text(),
                params![
                    entry_id,
                    file.root.as_str(),
                    file.path,
                    file.original_name,
                    file.pairing.release_mbid,
                    file.pairing.release_track_mbid,
                    file.pairing
                        .recording_mbid
                        .as_deref()
                        .map(str::to_ascii_lowercase),
                    file.pairing.disc_number,
                    file.pairing.track_number,
                    file.pairing.track_title,
                    file.file_format,
                    file.duration_seconds,
                    file.pairing.expected_duration_seconds,
                    file.evidence_title,
                    file.evidence_artist,
                    file.evidence_score,
                    file.source,
                    file.source_task_id,
                    file.reason.code(),
                    file.reason_detail,
                    now,
                    file.file_size,
                    file.file_modified_at,
                    file.sample_rate,
                    file.bit_depth,
                    file.bit_rate,
                    file.forensics.dr_score,
                    file.forensics.existing_dr_score,
                    file.forensics.cutoff_hz,
                    file.forensics.confidence,
                    file.forensics.md5_mismatch.map(i64::from),
                    file.forensics
                        .spectral_profile
                        .as_deref()
                        .filter(|p| !p.is_empty()),
                ],
            )?;
            held.push(Some(self.conn.last_insert_rowid()));
        }
        if held.iter().any(Option::is_some) || found.is_none() {
            self.conn.execute(
                sql::EXTEND_ENTRY.text(),
                params![
                    entry_id,
                    expires,
                    group,
                    entry.artist_name,
                    entry.album_title
                ],
            )?;
        }
        // Drop import's local-only rule made this hold, or a file joined an
        // entry holding one: it is never looked at again by itself.
        if self.holds_local_only(entry_id)? {
            self.conn
                .execute(sql::MARK_LOOKED.text(), params![entry_id])?;
        }
        Ok(HoldOutcome {
            entry_id,
            recorded: held,
            joined_other_owner,
        })
    }

    fn open_entry_by_key(
        &self,
        user_id: Option<&str>,
        key: &str,
    ) -> rusqlite::Result<Option<OpenEntry>> {
        self.conn
            .query_row(sql::OPEN_ENTRY.text(), params![user_id, key], |row| {
                Ok(OpenEntry {
                    id: row.get(0)?,
                    state: row.get(1)?,
                    expires_at: row.get(2)?,
                    drop_item_id: row.get(3)?,
                })
            })
            .optional()
    }

    /// The open entry id, state (`held` or `placing`), expiry, and owning
    /// drop item for `entry`.
    pub fn open_entry_state(&self, entry: &NewEntry) -> rusqlite::Result<Option<OpenEntry>> {
        self.open_entry_by_key(entry.user_id.as_deref(), &entry.key.text())
    }

    /// Push `entry_id`'s expiry to 90 days after `now` without resetting retry
    /// counters.
    pub fn extend_expiry(&self, entry_id: i64, now: i64) -> rusqlite::Result<()> {
        self.conn
            .execute(sql::EXTEND_EXPIRY.text(), params![entry_id, now + KEEP_MS])?;
        Ok(())
    }

    /// For each file in `files`, whether the open entry `entry` names already
    /// holds its track (or, unpaired, a file of its name), plus whether that
    /// entry is currently claimed (`placing`), using one entry lookup.
    pub fn already_held_files_checked(
        &self,
        entry: &NewEntry,
        files: &[NewFile],
    ) -> rusqlite::Result<AlreadyHeld> {
        let Some(open) = self.open_entry_state(entry)? else {
            return Ok(AlreadyHeld {
                flags: vec![false; files.len()],
                placing: false,
            });
        };
        let entry_id = open.id;
        let state = open.state;
        let dedup_by_path = entry.origin == EntryOrigin::ImportFolder
            || matches!(entry.key, GroupKey::ImportLoose { .. });
        let mut flags = Vec::with_capacity(files.len());
        if dedup_by_path {
            let mut same = self.conn.prepare_cached(sql::SAME_FILE_BY_PATH.text())?;
            for file in files {
                let exists = same
                    .query_row(params![entry_id, file.path], |row| row.get::<_, i64>(0))
                    .optional()?
                    .is_some();
                flags.push(exists);
            }
        } else {
            let mut same = self.conn.prepare_cached(sql::SAME_FILE.text())?;
            for file in files {
                let exists = same
                    .query_row(
                        params![
                            entry_id,
                            file.pairing
                                .release_track_mbid
                                .as_deref()
                                .filter(|id| !id.is_empty()),
                            file.original_name
                        ],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                    .is_some();
                flags.push(exists);
            }
        }
        Ok(AlreadyHeld {
            flags,
            placing: state == EntryState::Placing,
        })
    }

    /// Open entries with their held files, newest first: one owner's (or
    /// everyone's), one album's, one download's. With `admin`, entries
    /// that belong to no user (the import folder's) are listed too.
    pub fn list(
        &self,
        owner: Option<&str>,
        admin: bool,
        release_group_mbid: Option<&str>,
        task_id: Option<&str>,
    ) -> rusqlite::Result<Vec<Entry>> {
        let mut statement = self.conn.prepare_cached(sql::LIST_ENTRIES.text())?;
        let entries = statement
            .query_map(
                params![owner, release_group_mbid, task_id, admin],
                Entry::from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        entries
            .into_iter()
            .map(|entry| self.with_files(entry))
            .collect()
    }

    /// One page of open entries with their held files, newest first, plus the
    /// total number of matching open entries. `query.entry_id` narrows to one
    /// open entry by primary key (still subject to the owner/admin filters).
    /// Reads up to `query.limit` rows strictly after `query.after`
    /// (`(created_at, id)`).
    pub fn list_page(
        &self,
        owner: Option<&str>,
        admin: bool,
        query: &ListPageQuery,
    ) -> rusqlite::Result<(Vec<Entry>, u64)> {
        let release_group_mbid = query.release_group_mbid.as_deref();
        let task_id = query.task_id.as_deref();
        let (after_created_at, after_id) = match query.after {
            Some((created_at, id)) => (Some(created_at), Some(id)),
            None => (None, None),
        };
        let limit = i64::try_from(query.limit).unwrap_or(i64::MAX);
        let (total, entries) = if let Some(entry_id) = query.entry_id {
            let total: i64 = self.conn.query_row(
                sql::COUNT_ENTRY_BY_ID.text(),
                params![entry_id, owner, admin, release_group_mbid, task_id],
                |row| row.get(0),
            )?;
            let mut statement = self
                .conn
                .prepare_cached(sql::LIST_ENTRY_PAGE_BY_ID.text())?;
            let entries = statement
                .query_map(
                    params![
                        entry_id,
                        owner,
                        admin,
                        release_group_mbid,
                        task_id,
                        after_created_at,
                        after_id,
                        limit,
                    ],
                    Entry::from_row,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            (total, entries)
        } else {
            let total: i64 = self.conn.query_row(
                sql::COUNT_LIST_ENTRIES.text(),
                params![owner, release_group_mbid, task_id, admin],
                |row| row.get(0),
            )?;
            let mut statement = self.conn.prepare_cached(sql::LIST_ENTRIES_PAGE.text())?;
            let entries = statement
                .query_map(
                    params![
                        owner,
                        release_group_mbid,
                        task_id,
                        admin,
                        after_created_at,
                        after_id,
                        limit,
                    ],
                    Entry::from_row,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            (total, entries)
        };
        let entries = entries
            .into_iter()
            .map(|entry| self.with_files(entry))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((entries, u64::try_from(total.max(0)).unwrap_or(0)))
    }

    /// One entry with its held files, whatever its state.
    pub fn entry(&self, id: i64) -> rusqlite::Result<Option<Entry>> {
        let entry = self
            .conn
            .query_row(sql::ENTRY_BY_ID.text(), params![id], Entry::from_row)
            .optional()?;
        entry.map(|entry| self.with_files(entry)).transpose()
    }

    /// The open entry of a drop item.
    pub fn entry_of_item(&self, item_id: i64) -> rusqlite::Result<Option<Entry>> {
        let entry = self
            .conn
            .query_row(sql::ENTRY_OF_ITEM.text(), params![item_id], Entry::from_row)
            .optional()?;
        entry.map(|entry| self.with_files(entry)).transpose()
    }

    fn with_files(&self, mut entry: Entry) -> rusqlite::Result<Entry> {
        let mut statement = self.conn.prepare_cached(sql::HELD_FILES_OF.text())?;
        entry.files = statement
            .query_map(params![entry.id], HeldFile::from_row)?
            .collect::<Result<_, _>>()?;
        Ok(entry)
    }

    /// One held file.
    pub fn file(&self, id: i64) -> rusqlite::Result<Option<HeldFile>> {
        self.conn
            .query_row(sql::FILE_BY_ID.text(), params![id], HeldFile::from_row)
            .optional()
    }

    /// Claim an entry waiting for a person for one action. False when it
    /// is already being acted on or decided.
    pub fn claim(&self, entry_id: i64) -> rusqlite::Result<bool> {
        Ok(self.conn.execute(sql::CLAIM.text(), params![entry_id])? == 1)
    }

    /// Give a claimed entry back: waiting again, or resolved when none of
    /// its files is held any more.
    pub fn release(&self, entry_id: i64, now: i64) -> rusqlite::Result<()> {
        self.conn.execute(sql::RELEASE.text(), params![entry_id])?;
        self.settle(entry_id, now)
    }

    /// Decide held files of one entry, and resolve the entry when none is
    /// left held. Answers how many files moved.
    pub fn resolve(
        &self,
        entry_id: i64,
        file_ids: &[i64],
        state: FileState,
        now: i64,
    ) -> rusqlite::Result<usize> {
        let mut moved = 0;
        for id in file_ids {
            moved += self
                .conn
                .execute(sql::RESOLVE_FILE.text(), params![id, state.as_str(), now])?;
        }
        self.settle(entry_id, now)?;
        Ok(moved)
    }

    /// Resolve an open entry none of whose files is held any more; its
    /// drop item, if any, is settled with it.
    fn settle(&self, entry_id: i64, now: i64) -> rusqlite::Result<()> {
        if self
            .conn
            .execute(sql::SETTLE_ENTRY.text(), params![entry_id, now])?
            == 0
        {
            return Ok(());
        }
        let item: Option<i64> = self
            .conn
            .query_row(sql::ENTRY_BY_ID.text(), params![entry_id], |row| row.get(6))
            .optional()?
            .flatten();
        if let Some(item) = item {
            self.settle_item(item, "Discarded.", now)?;
        }
        Ok(())
    }

    /// A drop item whose entry is decided takes its final status.
    fn settle_item(&self, item_id: i64, discarded: &str, now: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            sql::SETTLE_ITEM.text(),
            params![item_id, discarded, now, Reason::AlreadyOwned.message()],
        )?;
        Ok(())
    }

    /// Count files a drop item now has in the library.
    pub fn add_item_imports(&self, item_id: i64, imported: usize) -> rusqlite::Result<()> {
        if imported > 0 {
            self.conn.execute(
                sql::ITEM_IMPORTED.text(),
                params![item_id, i64::try_from(imported).unwrap_or(i64::MAX)],
            )?;
        }
        Ok(())
    }

    /// Update an entry's album identity after a person's Match leaves files held.
    pub fn update_entry_identity(
        &self,
        entry_id: i64,
        group: Option<&str>,
        artist: Option<&str>,
        album: Option<&str>,
    ) -> rusqlite::Result<()> {
        let group = group.filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
        let artist = artist.filter(|s| !s.is_empty());
        let album = album.filter(|s| !s.is_empty());
        self.conn.execute(
            sql::UPDATE_ENTRY_MATCH.text(),
            params![entry_id, group, artist, album],
        )?;
        Ok(())
    }

    /// The reason of the first file still held in `entry_id`, if any.
    pub fn first_held_reason(&self, entry_id: i64) -> rusqlite::Result<Option<Reason>> {
        self.conn
            .query_row(sql::FIRST_HELD_REASON.text(), params![entry_id], |row| {
                Ok(Reason::from_stored(&row.get::<_, String>(0)?))
            })
            .optional()
    }

    /// Append deduplicated pending import-folder removal paths onto `item_id`
    /// inside the caller's write transaction.
    pub fn append_item_removals(
        &self,
        item_id: i64,
        paths: &[String],
        now: i64,
    ) -> rusqlite::Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let Some(raw): Option<String> = self
            .conn
            .query_row(sql::ITEM_STAGING_PATHS.text(), params![item_id], |row| {
                row.get(0)
            })
            .optional()?
        else {
            return Ok(());
        };
        let mut merged: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
        for path in paths {
            if !merged.contains(path) {
                merged.push(path.clone());
            }
        }
        let json = serde_json::to_string(&merged).unwrap_or_else(|_| "[]".to_owned());
        self.conn.execute(
            sql::SET_ITEM_STAGING_PATHS.text(),
            params![item_id, json, now],
        )?;
        Ok(())
    }

    /// Keep a held file held for another reason, in place.
    pub fn rehold(
        &self,
        file_id: i64,
        reason: Reason,
        detail: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            sql::REHOLD.text(),
            params![
                file_id,
                reason.code(),
                detail.filter(|detail| !detail.is_empty())
            ],
        )?;
        if local_only_reason(reason) {
            self.conn
                .execute(sql::MARK_FILE_LOOKED.text(), params![file_id])?;
        }
        Ok(())
    }

    /// Update a held file's heard evidence columns in place.
    pub fn set_evidence(
        &self,
        file_id: i64,
        title: Option<&str>,
        artist: Option<&str>,
        score: Option<f64>,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            sql::SET_EVIDENCE.text(),
            params![file_id, title, artist, score],
        )?;
        Ok(())
    }

    /// Update a held file's forensic evidence columns in place.
    pub fn set_forensics(
        &self,
        file_id: i64,
        forensics: &ForensicEvidence,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            sql::SET_FORENSICS.text(),
            params![
                file_id,
                forensics.dr_score,
                forensics.existing_dr_score,
                forensics.cutoff_hz,
                forensics.confidence,
                forensics.md5_mismatch.map(i64::from),
                forensics
                    .spectral_profile
                    .as_deref()
                    .filter(|p| !p.is_empty()),
            ],
        )?;
        Ok(())
    }

    /// Keep a held file held for another reason, updating AcoustID heard
    /// evidence and forensic evidence in place.
    pub fn rehold_with_evidence(
        &self,
        file_id: i64,
        reason: Reason,
        detail: Option<&str>,
        evidence: Option<&droppedneedle_providers::acoustid::AcoustIdEvidence>,
        forensics: Option<&ForensicEvidence>,
    ) -> rusqlite::Result<()> {
        self.rehold(file_id, reason, detail)?;
        if matches!(
            reason,
            Reason::FingerprintMismatch | Reason::FingerprintUnconfirmed
        ) {
            match evidence {
                Some(heard) => self.set_evidence(
                    file_id,
                    heard.title.as_deref(),
                    heard.artist.as_deref(),
                    Some(heard.score),
                )?,
                None => self.set_evidence(file_id, None, None, None)?,
            }
        }
        match forensics.filter(|f| !f.is_empty()) {
            Some(forensics) => self.set_forensics(file_id, forensics)?,
            None if !matches!(
                reason,
                Reason::SuspectTranscode | Reason::LowerDynamicRange | Reason::Corrupt
            ) =>
            {
                self.set_forensics(file_id, &ForensicEvidence::default())?;
            }
            None => {}
        }
        Ok(())
    }

    /// Pair a held file with the release track a person's album gave it.
    pub fn pair(&self, file_id: i64, pairing: &Pairing) -> rusqlite::Result<()> {
        self.conn.execute(
            sql::PAIR_FILE.text(),
            params![
                file_id,
                pairing.release_mbid,
                pairing.release_track_mbid,
                pairing
                    .recording_mbid
                    .as_deref()
                    .map(str::to_ascii_lowercase),
                pairing.disc_number,
                pairing.track_number,
                pairing.track_title,
                pairing.expected_duration_seconds,
            ],
        )?;
        Ok(())
    }

    /// Whether a download task has a file of its own held in an open entry.
    /// For questions about that task's own files: whether its verdict or its
    /// failure can be closed.
    pub fn holds_own_file(&self, task_id: &str) -> rusqlite::Result<bool> {
        self.conn
            .query_row(sql::TASK_HOLDS.text(), params![task_id], |row| row.get(0))
    }

    /// Whether a download task waits on a file held in an open entry: its
    /// own, or, once it settled failed or partial, another task's for the
    /// same ask. Its automatic retry and Wanted wait while it does, and it
    /// reads as held for review.
    pub fn ask_holds(&self, task_id: &str) -> rusqlite::Result<bool> {
        self.conn
            .query_row(sql::ASK_HOLDS.text(), params![task_id], |row| row.get(0))
    }

    /// The tasks among `task_ids` that [`Self::ask_holds`] holds, for a
    /// list of tasks.
    pub fn asks_holding(&self, task_ids: &[String]) -> rusqlite::Result<HashSet<String>> {
        let mut holding = HashSet::new();
        for chunk in task_ids.chunks(ASKS_CHUNK) {
            let mut statement = self
                .conn
                .prepare_cached(&sql::asks_holding(ListLen::new(chunk.len())))?;
            for id in statement.query_map(rusqlite::params_from_iter(chunk), |row| row.get(0))? {
                holding.insert(id?);
            }
        }
        Ok(holding)
    }

    /// The open held entry each of `task_ids` waits on, its own file's or
    /// another task's for the same ask, with the entry's owner (`None` for
    /// no user's). A task's own entry wins over a twin's; among several the
    /// highest entry id is picked deterministically.
    pub fn asks_holding_entries(
        &self,
        task_ids: &[String],
    ) -> rusqlite::Result<HashMap<String, HeldEntryRef>> {
        let mut held = HashMap::new();
        for chunk in task_ids.chunks(ASKS_CHUNK) {
            let mut statement = self
                .conn
                .prepare_cached(&sql::asks_holding_entries(ListLen::new(chunk.len())))?;
            let mut rows = statement.query(rusqlite::params_from_iter(chunk))?;
            while let Some(row) = rows.next()? {
                let task_id: String = row.get(0)?;
                let entry_id: i64 = row.get(1)?;
                let owner_user_id: Option<String> = row.get(2)?;
                held.insert(
                    task_id,
                    HeldEntryRef {
                        entry_id,
                        owner_user_id,
                    },
                );
            }
        }
        Ok(held)
    }

    /// The owner (`None` for no user) and lowercased release group of
    /// every open entry that names a group. The background sweeps leave
    /// these albums alone until a person decides on their files.
    pub fn open_albums(&self) -> rusqlite::Result<Vec<(Option<String>, String)>> {
        let mut statement = self.conn.prepare_cached(sql::OPEN_ALBUMS.text())?;
        let rows = statement.query_map([], sql::OpenAlbumRow::read)?;
        rows.map(|row| row.map(|row| (row.user_id, row.release_group_mbid)))
            .collect()
    }

    /// Open entries of one owner, or of everyone; with `admin`, those of
    /// no user too.
    pub fn count_open(&self, owner: Option<&str>, admin: bool) -> rusqlite::Result<i64> {
        self.conn
            .query_row(sql::COUNT_OPEN.text(), params![owner, admin], |row| {
                row.get(0)
            })
    }

    /// Claim the entries holding files of a removed album (release group
    /// `release_group_mbid`, held at or before `before`) that still wait
    /// for a person: `held` to `placing`, so no action runs on them while
    /// their copies go. Answers each claimed entry and its held files
    /// (`(file, entry, path)`). An entry a person is acting on, or one a
    /// stopped run left claimed, is skipped and counted.
    pub fn claim_removed_album(
        &self,
        release_group_mbid: &str,
        before: i64,
    ) -> rusqlite::Result<RemovedAlbumClaim> {
        let mut statement = self.conn.prepare_cached(sql::REMOVED_ALBUM_FILES.text())?;
        let files: Vec<ClaimedFile> = statement
            .query_map(params![release_group_mbid, before], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<_, _>>()?;
        drop(statement);
        let mut claimed: Vec<i64> = Vec::new();
        let mut skipped: Vec<i64> = Vec::new();
        for (_, entry, _) in &files {
            if claimed.contains(entry) || skipped.contains(entry) {
                continue;
            }
            if self.claim(*entry)? {
                claimed.push(*entry);
            } else {
                skipped.push(*entry);
            }
        }
        let files = files
            .into_iter()
            .filter(|(_, entry, _)| claimed.contains(entry))
            .collect();
        Ok(RemovedAlbumClaim {
            claimed,
            files,
            in_use: skipped.len(),
        })
    }

    /// Decide one held file of an entry the caller claimed, leaving the
    /// entry claimed for the caller to give back. Answers how many files moved.
    pub fn resolve_claimed(
        &self,
        file_id: i64,
        state: FileState,
        now: i64,
    ) -> rusqlite::Result<usize> {
        self.conn.execute(
            sql::RESOLVE_FILE.text(),
            params![file_id, state.as_str(), now],
        )
    }

    /// Owner `user_id`'s files held as only the album version by their
    /// other track downloads (not `task_id`) of one recording.
    pub fn album_version_files(
        &self,
        user_id: &str,
        recording_mbid: &str,
        task_id: &str,
    ) -> rusqlite::Result<Vec<HeldFile>> {
        let mut statement = self.conn.prepare_cached(sql::ALBUM_VERSION_FILES.text())?;
        let rows = statement
            .query_map(
                params![user_id, recording_mbid, task_id],
                HeldFile::from_row,
            )?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// The files `user_id` holds under `group_key` because the recipe does
    /// not list them: the one set an album keeps.
    pub fn format_set_files(
        &self,
        user_id: &str,
        group_key: &str,
    ) -> rusqlite::Result<Vec<HeldFile>> {
        let mut statement = self.conn.prepare_cached(sql::FORMAT_SET_FILES.text())?;
        let rows = statement
            .query_map(params![user_id, group_key], HeldFile::from_row)?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Entries past their expiry at `now`, oldest first.
    pub fn due(&self, now: i64, limit: i64) -> rusqlite::Result<Vec<i64>> {
        let mut statement = self.conn.prepare_cached(sql::DUE_ENTRIES.text())?;
        let rows = statement
            .query_map(params![now, limit], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Claim an entry past its expiry for the prune (`held` to `placing`,
    /// so one being acted on is skipped). Answers its held files' copies,
    /// `None` when the claim was lost or it is not due.
    pub fn claim_expired(
        &self,
        entry_id: i64,
        now: i64,
    ) -> rusqlite::Result<Option<Vec<(i64, HeldRoot, String)>>> {
        let due = self.entry(entry_id)?.is_some_and(|entry| {
            entry.state == EntryState::Held && entry.expires_at.is_some_and(|at| at <= now)
        });
        if !due || !self.claim(entry_id)? {
            return Ok(None);
        }
        let copies = self
            .entry(entry_id)?
            .map(|entry| {
                entry
                    .files
                    .into_iter()
                    .map(|file| (file.id, file.root, file.path))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Some(copies))
    }

    /// Finish the prune of claimed entry `entry_id`: the files in `gone`
    /// (their copies removed) are discarded and the entry is given back.
    /// With no held file left it expires and a drop item it held settles;
    /// otherwise it waits, still listed, for the next prune. True when it
    /// expired.
    pub fn expire(&self, entry_id: i64, gone: &[i64], now: i64) -> rusqlite::Result<bool> {
        for id in gone {
            self.conn.execute(
                sql::RESOLVE_FILE.text(),
                params![id, FileState::Discarded.as_str(), now],
            )?;
        }
        self.conn.execute(sql::RELEASE.text(), params![entry_id])?;
        if self
            .conn
            .execute(sql::EXPIRE_ENTRY.text(), params![entry_id, now])?
            == 0
        {
            return Ok(false);
        }
        let item: Option<i64> = self
            .conn
            .query_row(sql::ENTRY_BY_ID.text(), params![entry_id], |row| row.get(6))
            .optional()?
            .flatten();
        if let Some(item) = item {
            self.settle_item(item, "Removed after 90 days.", now)?;
        }
        Ok(true)
    }

    /// Entries waiting for a person whose automatic retry is due at `now`,
    /// longest waiting first: id and owner (`None` for no user's).
    pub fn due_retries(
        &self,
        now: i64,
        limit: i64,
    ) -> rusqlite::Result<Vec<(i64, Option<String>)>> {
        let mut statement = self.conn.prepare_cached(sql::DUE_RETRIES.text())?;
        let rows = statement
            .query_map(params![now, limit], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Whether entry `entry_id` waits for its one look by drop import's
    /// local-only rule: an upload or import-folder album held as no album
    /// match before that rule existed, never retried or looked at since.
    pub fn look_due(&self, entry_id: i64) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .query_row(sql::ENTRY_LOOK_DUE.text(), params![entry_id], |row| {
                row.get(0)
            })
            .optional()?
            .unwrap_or(false))
    }

    /// Whether entry `entry_id` holds a file for a reason drop import's
    /// local-only rule holds files for.
    fn holds_local_only(&self, entry_id: i64) -> rusqlite::Result<bool> {
        self.conn.query_row(
            sql::ENTRY_HOLDS_LOCAL_ONLY.text(),
            params![entry_id],
            |row| row.get(0),
        )
    }

    /// After an automatic retry: an entry that still has a file it
    /// retries by itself counts one more try and waits for the next gap;
    /// one with none left starts again from the first try, unless it had
    /// its look, which it keeps. Answers when the next try is.
    pub fn schedule_retry(&self, entry_id: i64, now: i64) -> rusqlite::Result<Option<i64>> {
        let state: Option<(bool, i64)> = self
            .conn
            .query_row(sql::RETRY_STATE.text(), params![entry_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        let (tries, at) = match state {
            None => return Ok(None),
            Some((true, tries)) => (tries + 1, Some(now + retry_gap(tries))),
            // An entry still holding a file the local-only rule could have
            // looked at has had its look.
            Some((false, _)) if self.holds_local_only(entry_id)? => (1, None),
            Some((false, _)) => (0, None),
        };
        self.conn
            .execute(sql::SET_RETRY.text(), params![entry_id, tries, at])?;
        Ok(at)
    }

    /// Entries an action had claimed.
    pub fn placing(&self) -> rusqlite::Result<Vec<Entry>> {
        let mut statement = self.conn.prepare_cached(sql::PLACING_ENTRIES.text())?;
        let entries = statement
            .query_map([], Entry::from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        entries
            .into_iter()
            .map(|entry| self.with_files(entry))
            .collect()
    }

    /// Every copy in the held folder an open entry still names.
    pub fn held_folder_paths(&self) -> rusqlite::Result<HashSet<String>> {
        let mut statement = self.conn.prepare_cached(sql::HELD_FOLDER_PATHS.text())?;
        let rows = statement
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }
}

/// Emit one admin `import_held` alert inside the same transaction whenever
/// [`HeldRows::hold`] added at least one newly held file row.
pub fn record_import_held(
    tx: &Transaction<'_>,
    notifications: &dyn NotificationSink,
    entry_id: i64,
    entry: &NewEntry,
    files: &[NewFile],
    recorded: &[Option<i64>],
) -> Result<(), DbError> {
    let newly_held: Vec<&NewFile> = files
        .iter()
        .zip(recorded)
        .filter_map(|(file, rec)| rec.map(|_| file))
        .collect();
    let added_count = newly_held.len();
    if added_count == 0 || !notifications.accepts(NotificationEventKind::ImportHeld) {
        return Ok(());
    }
    let representative = newly_held
        .iter()
        .copied()
        .find(|f| {
            matches!(
                f.reason,
                Reason::SuspectTranscode | Reason::LowerDynamicRange | Reason::Corrupt
            ) && (f.forensics.cutoff_hz.is_some()
                || f.forensics.md5_mismatch == Some(true)
                || f.forensics.existing_dr_score.is_some())
        })
        .or_else(|| {
            newly_held.iter().copied().find(|f| {
                matches!(
                    f.reason,
                    Reason::SuspectTranscode | Reason::LowerDynamicRange | Reason::Corrupt
                )
            })
        })
        .or_else(|| newly_held.first().copied());
    notifications.record(
        tx,
        NotificationEvent {
            kind: NotificationEventKind::ImportHeld,
            audience: NotificationAudience::Admins,
            dedupe_key: format!("import_held:{entry_id}"),
            payload: NotificationPayload {
                artist: entry.artist_name.clone(),
                title: entry.album_title.clone(),
                release_group_mbid: entry.release_group_mbid.clone(),
                count: Some(u32::try_from(added_count).unwrap_or(u32::MAX)),
                reason: representative.map(|f| f.reason.code().to_owned()),
                detail: representative.and_then(|f| f.reason_detail.clone()),
                ..Default::default()
            },
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_written_by_one_rule() {
        let key = |kind, recording, group| GroupKey::for_download(kind, recording, group, "t1");
        assert_eq!(key("track", Some("REC"), Some("rg")).text(), "track:rec");
        assert_eq!(key("album", Some("rec"), Some("RG")).text(), "album:rg");
        assert_eq!(key("album", None, Some(" ")).text(), "task:t1");
        assert_eq!(GroupKey::Upload(7).text(), "upload:7");
        assert_eq!(
            GroupKey::ImportLoose {
                job_id: "job1".to_owned(),
                folder: "Loose".to_owned(),
                bucket: 2,
            }
            .text(),
            "import-loose:job1:Loose:2"
        );
    }

    #[test]
    fn the_library_reasons_in_sql_are_the_library_kind() {
        let listed: Vec<&str> = sql::LIBRARY_REASONS
            .trim_matches(|c| c == '(' || c == ')')
            .split(',')
            .map(|code| code.trim().trim_matches('\''))
            .collect();
        let library: Vec<&str> = Reason::ALL
            .iter()
            .filter(|reason| reason.kind() == crate::reason::ReasonKind::Library)
            .map(|reason| reason.code())
            .collect();
        assert_eq!(listed, library);
    }
}
