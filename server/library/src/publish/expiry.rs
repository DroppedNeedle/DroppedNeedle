//! Recycle-bin expiry: a recycled copy is deleted once its retention is
//! up, and only the copy a journal row names, as it was binned. Emptying
//! the bin from its page is the same pass with no retention.
//!
//! A pass reads every row whose copy reached the bin before the cutoff
//! and whose own write is done; a row whose copy a put-back uses waits.
//! Each copy is checked outside the publish lock: it must be the
//! `<bin>/<entry>/<name>` its row names, under a bin set now, with no link
//! at or below the bin's folder, a regular file that is still exactly the
//! copy that landed (its recorded identity, change time included) or holds
//! the bytes the removal read. Then, under the lock, taken a chunk of rows
//! at a time so other writes get their turn, each one is checked again
//! (its file unchanged since it was looked at) and deleted with its emptied entry
//! folder, and its row is marked. A copy whose bytes changed, in a bin no
//! longer set, or behind a link is kept and logged once. A copy already
//! gone is marked, but only where the bin shows it is there to look in
//! (its entry folder, or another entry, still in it): an empty folder may
//! be a share that is not mounted. Every gone copy is decided before the
//! pass deletes anything, so its own deletes never take that proof away.
//! One pass runs at a time. A deleted copy's entry folder is removed only
//! once its row is marked, so a crash or a failed write between the two
//! leaves the folder that proves the copy gone to the next pass.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};

use droppedneedle_kernel::db::{CancelFlag, Db, Lane};
use rusqlite::params;
use sha2::{Digest as _, Sha256};

use super::journal::{JournalKind, JournalState};
use super::paths::{FileStat, Root, Sandbox, incoming_temp};
use super::{PublishError, sql};

/// What expiry remembers between passes: what it last logged about each
/// thing, so a warning repeats only when it changes, and the copies found
/// changed, so an unchanged one is not read again every pass.
#[derive(Default)]
pub struct ExpiryMemory {
    logged: Mutex<HashMap<String, String>>,
    changed: Mutex<HashMap<String, FileStat>>,
    /// Held by the pass that is running.
    pass: Mutex<()>,
}

impl ExpiryMemory {
    /// Wait for a running pass to end, and hold off others until the
    /// guard drops.
    pub fn one_pass(&self) -> MutexGuard<'_, ()> {
        self.pass.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hold off other passes, or `None` while one runs.
    pub fn try_one_pass(&self) -> Option<MutexGuard<'_, ()>> {
        match self.pass.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Log `text` about `key` once, until it changes; `None` clears it.
    pub fn note(&self, key: &str, text: Option<String>) {
        let mut logged = self.logged.lock().unwrap_or_else(PoisonError::into_inner);
        match text {
            Some(text) => {
                if logged.get(key) != Some(&text) {
                    tracing::warn!("{text}");
                    logged.insert(key.to_owned(), text);
                }
            }
            None => {
                logged.remove(key);
            }
        }
    }

    fn known_changed(&self, journal_id: &str, now: &FileStat) -> bool {
        self.changed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(journal_id)
            == Some(now)
    }

    fn remember_changed(&self, journal_id: &str, stat: FileStat) {
        self.changed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(journal_id.to_owned(), stat);
    }
}

/// Why a due copy was kept.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum KeptWhy {
    /// Its bytes are no longer the ones recycled.
    Changed,
    /// It is not where a bin that may be emptied holds it, or a link
    /// stands on the way.
    NotInBin,
    /// It is not a plain file.
    NotPlainFile,
    /// It could not be read.
    Unreadable,
}

/// A due copy a pass kept, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptCopy {
    /// The row that names it.
    pub journal_id: String,
    /// The copy.
    pub path: PathBuf,
    pub why: KeptWhy,
}

/// What one pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExpiryReport {
    /// Copies deleted.
    pub deleted: usize,
    /// Their bytes.
    pub deleted_bytes: u64,
    /// Copies found already gone, their rows marked.
    pub gone: usize,
    /// Copies kept because their bytes changed in the bin.
    pub changed: usize,
    /// Copies kept because they are not where a bin set now holds them,
    /// sit behind a link, are no plain file, or could not be read.
    pub kept: usize,
    /// Each copy counted in `changed` or `kept`, with why.
    pub kept_copies: Vec<KeptCopy>,
    /// Copies left for a later pass: a put-back holds them, their bin may
    /// not be mounted, or they changed while the pass ran.
    pub waited: usize,
    /// Old entry folders no row names, emptied and removed.
    pub legacy_deleted: usize,
    /// False when the pass stopped early (asked to, or the bins could no
    /// longer be told): what it did is counted, the rest waits.
    pub finished: bool,
}

impl ExpiryReport {
    /// Whether the pass took anything out of the bin. What it kept or
    /// left waiting is logged once per change, not every pass.
    pub fn did_anything(&self) -> bool {
        self.deleted + self.gone + self.legacy_deleted > 0
    }

    fn keep(&mut self, row: &DueRow, why: KeptWhy) {
        match why {
            KeptWhy::Changed => self.changed += 1,
            KeptWhy::NotInBin | KeptWhy::NotPlainFile | KeptWhy::Unreadable => self.kept += 1,
        }
        self.kept_copies.push(KeptCopy {
            journal_id: row.journal_id.clone(),
            path: row.recycle_to.clone(),
            why,
        });
    }
}

/// One pass's settings.
#[derive(Debug, Clone, Copy)]
pub struct ExpiryPass {
    /// Days a copy stays in the bin; below zero counts as zero.
    pub retention_days: i64,
    /// Now, in unix milliseconds.
    pub now_ms: i64,
    /// Rows read at a time.
    pub page: usize,
    /// When set, only copies that reached the bin before this (unix
    /// milliseconds), and old entries stamped before it, are due, however
    /// short the retention.
    pub due_before_ms: Option<i64>,
}

impl ExpiryPass {
    /// Copies that reached the bin before this, in unix seconds, are due.
    pub(crate) fn cutoff_secs(&self) -> f64 {
        let aged = self.now_ms as f64 / 1000.0 - self.retention_days.max(0) as f64 * 86_400.0;
        match self.due_before_ms {
            Some(before) => aged.min(before as f64 / 1000.0),
            None => aged,
        }
    }
}

/// Rows the locked part of a pass takes at a time: the publish lock is
/// let go between chunks.
const CHUNK: usize = 100;

struct DueRow {
    journal_id: String,
    recycle_to: PathBuf,
    sha256: String,
    track_id: Option<String>,
    /// The copy's identity when it landed in the bin: `None` for rows
    /// from before it was recorded, `Some(Err)` when it does not read.
    binned: Option<Result<FileStat, serde_json::Error>>,
}

/// What the check outside the lock found a copy to be.
enum Found {
    /// It holds the recycled bytes, with this identity when it was read.
    Due(FileStat),
    /// It is gone, and the bin shows it.
    Gone,
}

/// Run one expiry pass. `bins` builds the sandbox of the library folders
/// and the bins that may be pruned now (`None`: the pass waits); it is
/// prepared lock-free before each `hold`, which the caller makes the publish
/// lock. The lock is taken a chunk of rows at a time: first every copy
/// found gone is decided and marked, then the due copies are deleted, then
/// old entries no row names are emptied under a hold of their own. A row
/// whose copy a put-back uses waits, before and under the lock. `go_on`
/// is asked between rows; false ends the pass unfinished.
pub fn expire<G>(
    db: &Db,
    pass: &ExpiryPass,
    memory: &ExpiryMemory,
    bins: &dyn Fn() -> Option<Sandbox>,
    hold: impl Fn() -> G,
    go_on: &dyn Fn() -> bool,
) -> Result<ExpiryReport, PublishError> {
    expire_prepared(
        db,
        pass,
        memory,
        bins,
        || {
            let sandbox = bins()?;
            let held = hold();
            Some((sandbox, held))
        },
        go_on,
    )
}

/// Like [`expire`], letting the caller prepare the expiry [`Sandbox`]
/// completely outside the publish write lock and atomically validate revisions
/// once the lock is held.
pub(crate) fn expire_prepared<G>(
    db: &Db,
    pass: &ExpiryPass,
    memory: &ExpiryMemory,
    initial_bins: &dyn Fn() -> Option<Sandbox>,
    prepare_and_hold: impl Fn() -> Option<(Sandbox, G)>,
    go_on: &dyn Fn() -> bool,
) -> Result<ExpiryReport, PublishError> {
    let mut report = ExpiryReport::default();
    let Some(sandbox) = initial_bins() else {
        return Ok(report);
    };
    let cutoff = pass.cutoff_secs();
    let mut empty_bins: HashSet<String> = HashSet::new();
    let mut due: Vec<(DueRow, FileStat)> = Vec::new();
    let mut gone: Vec<DueRow> = Vec::new();
    let held = held_copies(db)?;
    for row in due_rows(db, cutoff, pass.page.max(1))? {
        if !go_on() {
            return Ok(report);
        }
        if is_held(&held, &row) {
            report.waited += 1;
            continue;
        }
        match examine(&sandbox, &row, memory, &mut report, &mut empty_bins) {
            Some(Found::Due(stat)) => due.push((row, stat)),
            Some(Found::Gone) => gone.push(row),
            None => {}
        }
    }
    drop(sandbox);

    // Gone copies first: their proof is the bin's other entries, which
    // this pass's deletes may take away.
    let mut emptied: Vec<PathBuf> = Vec::new();
    for chunk in gone.chunks(CHUNK) {
        if !go_on() {
            return Ok(report);
        }
        let Some((sandbox, _held)) = prepare_and_hold() else {
            return Ok(report);
        };
        let held = held_copies(db)?;
        let mut marked = Vec::new();
        for row in chunk {
            if is_held(&held, row) {
                report.waited += 1;
                continue;
            }
            let Ok(bin) = sandbox.ensure_under_bin(&row.recycle_to) else {
                report.waited += 1;
                continue;
            };
            let missing = matches!(
                std::fs::symlink_metadata(&row.recycle_to),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            );
            if !missing || !gone_for_sure(&bin.dir, entry_of(&row.recycle_to)) {
                report.waited += 1;
                continue;
            }
            report.gone += 1;
            marked.push(row.journal_id.clone());
            emptied.push(row.recycle_to.clone());
        }
        mark(db, &marked, pass.now_ms)?;
    }

    for chunk in due.chunks(CHUNK) {
        if !go_on() {
            return Ok(report);
        }
        let Some((sandbox, _held)) = prepare_and_hold() else {
            return Ok(report);
        };
        let held = held_copies(db)?;
        let mut marked = Vec::new();
        let mut deleted = Vec::new();
        for (row, stat) in chunk {
            if is_held(&held, row) {
                report.waited += 1;
                continue;
            }
            let Ok(bin) = sandbox.ensure_under_bin(&row.recycle_to) else {
                report.waited += 1;
                continue;
            };
            if FileStat::read(&row.recycle_to).ok() != Some(*stat) {
                report.waited += 1;
                continue;
            }
            if let Err(error) = std::fs::remove_file(&row.recycle_to) {
                tracing::warn!(journal_id = %row.journal_id, %error, "a recycled copy was not deleted");
                report.waited += 1;
                continue;
            }
            report.deleted += 1;
            report.deleted_bytes += stat.size;
            deleted.push((row.recycle_to.as_path(), bin.dir.clone()));
            marked.push(row.journal_id.clone());
        }
        // The entry folders stay until the marks are on disk: an entry
        // folder with its copy gone is what proves the copy gone to a
        // later pass, after a crash or a failed write here.
        mark(db, &marked, pass.now_ms)?;
        let mut touched = HashSet::new();
        for (copy, bin) in deleted {
            drop_entry(copy);
            touched.insert(bin);
        }
        sync_dirs(&touched);
    }

    if !go_on() {
        return Ok(report);
    }
    let Some((sandbox, _held)) = prepare_and_hold() else {
        return Ok(report);
    };
    let mut touched = HashSet::new();
    for copy in &emptied {
        if let Ok(bin) = sandbox.ensure_under_bin(copy) {
            drop_entry(copy);
            touched.insert(bin.dir.clone());
        }
    }
    sync_dirs(&touched);
    report.legacy_deleted = legacy(db, &sandbox, cutoff, memory)?;
    for bin in sandbox.bins()? {
        if !empty_bins.contains(&bin.id) {
            memory.note(&empty_key(&bin.id), None);
        }
    }
    memory.note(
        "waiting",
        (report.waited > 0).then(|| {
            format!(
                "recycle bin expiry leaves {} due copies for a later pass",
                report.waited
            )
        }),
    );
    report.finished = true;
    Ok(report)
}

/// Record that the copies of rows `ids` left the bin at `now_ms`.
pub(super) fn mark<S: AsRef<str>>(db: &Db, ids: &[S], now_ms: i64) -> Result<(), PublishError> {
    if ids.is_empty() {
        return Ok(());
    }
    db.write_blocking(Lane::Background, "publish.expiry_mark", |tx| {
        let mut mark = tx.prepare_cached(sql::EXPIRY_MARK.text())?;
        for id in ids {
            mark.execute(params![id.as_ref(), now_ms])?;
        }
        Ok::<_, PublishError>(())
    })
}

/// The log key for a bin that looks empty.
fn empty_key(bin: &str) -> String {
    format!("empty:{bin}")
}

fn sync_dirs(dirs: &HashSet<PathBuf>) {
    for dir in dirs {
        if let Err(error) = super::journal::fsync_dir(dir) {
            tracing::warn!(%error, "directory sync failed");
        }
    }
}

/// The bin copies a put-back not done yet uses: each stays in the bin
/// until that put-back settles.
#[derive(Debug, Default)]
pub(super) struct HeldCopies {
    /// Removal rows a put-back's plan names.
    rows: HashSet<String>,
    /// Tracks of put-back rows whose plan can't name a removal row (one
    /// recorded before plans named them, or that does not read): every
    /// copy of the track stays.
    tracks: HashSet<String>,
    /// A put-back row with no track whose plan can't name a removal row:
    /// every copy with no track stays.
    trackless: bool,
}

impl HeldCopies {
    /// Whether removal row `journal_id`, of `track_id`, is held.
    pub(super) fn holds(&self, journal_id: &str, track_id: Option<&str>) -> bool {
        self.rows.contains(journal_id)
            || match track_id {
                Some(track) => self.tracks.contains(track),
                None => self.trackless,
            }
    }
}

/// What the put-backs not settled yet hold. Each unsettled put-back row
/// holds just the removal row its planned file comes from, a sidecar's as
/// much as a track's. A row whose plan can't tell (none recorded, one that
/// does not read, or one recorded before plans named removal rows) holds
/// every copy it might use: its track's, or with no track every copy with
/// none. The rest of the bin keeps expiring. Few rows: only put-backs not
/// settled yet.
pub(super) fn held_copies(db: &Db) -> Result<HeldCopies, PublishError> {
    db.read_long("publish.expiry_held", &CancelFlag::never(), |conn| {
        let rows = conn
            .prepare_cached(sql::EXPIRY_HELD_PUT_BACKS.text())?
            .query_map(
                params![
                    JournalState::Prepared,
                    JournalState::Staged,
                    JournalState::Published,
                    JournalState::Committed,
                    JournalState::CleanupPending,
                    JournalState::NeedsAttention,
                    JournalKind::PutBack,
                ],
                |row| {
                    let row = sql::ExpiryHeldRow::read(row)?;
                    Ok((row.id, row.bundle_id, row.track_id))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let mut bundles: HashMap<String, Option<super::planner::PlanBundle>> = HashMap::new();
        let mut held = HeldCopies::default();
        for (id, bundle_id, track_id) in rows {
            let bundle = match bundles.entry(bundle_id.clone()) {
                std::collections::hash_map::Entry::Occupied(known) => known.into_mut(),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    let json = super::operations::operation_json(conn, &bundle_id)?;
                    slot.insert(json.and_then(|json| {
                        serde_json::from_str::<super::planner::PlanBundle>(&json)
                            .inspect_err(|error| {
                                tracing::warn!(bundle_id = %bundle_id, %error, "a put-back's plan does not read; the bin keeps every copy it might use");
                            })
                            .ok()
                    }))
                }
            };
            let removal_row = bundle
                .as_ref()
                .and_then(|bundle| bundle.put_back.as_ref())
                .and_then(|put_back| super::put_back::item_by_id(put_back, &bundle_id, &id))
                .map(|item| item.removal_row.as_str())
                .filter(|row| !row.is_empty());
            match (removal_row, track_id) {
                (Some(row), _) => {
                    held.rows.insert(row.to_owned());
                }
                (None, Some(track)) => {
                    held.tracks.insert(track);
                }
                (None, None) => {
                    tracing::warn!(journal_id = %id, "a put-back names no removal row; the bin keeps every copy with no track");
                    held.trackless = true;
                }
            }
        }
        Ok::<_, PublishError>(held)
    })
}

fn is_held(held: &HeldCopies, row: &DueRow) -> bool {
    held.holds(&row.journal_id, row.track_id.as_deref())
}

/// Every row due at `cutoff`, read `page` at a time in the order they
/// reached the bin, so a row kept for good never holds up the rows behind
/// it.
fn due_rows(db: &Db, cutoff: f64, page: usize) -> Result<Vec<DueRow>, PublishError> {
    type Due = (String, String, String, i64, Option<String>, Option<String>);
    let mut rows = Vec::new();
    let mut cursor = (i64::MIN, String::new());
    loop {
        let found: Vec<Due> = db.read_long("publish.expiry_due", &CancelFlag::never(), |conn| {
            let mut statement = conn.prepare_cached(sql::EXPIRY_DUE.text())?;
            let found = statement
                .query_map(
                    params![
                        crate::clock::ms(cutoff),
                        cursor.0,
                        cursor.1,
                        page as i64,
                        JournalState::Cleaned,
                    ],
                    |row| {
                        let row = sql::ExpiryDueRow::read(row)?;
                        Ok((
                            row.journal_id,
                            row.recycle_to,
                            row.replaced_sha256,
                            row.recycled_at,
                            row.replaced_track_id,
                            row.binned_stat_json,
                        ))
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, PublishError>(found)
        })?;
        let last = found.len() < page;
        for (journal_id, recycle_to, sha256, recycled_at, track_id, binned) in found {
            cursor = (recycled_at, journal_id.clone());
            rows.push(DueRow {
                journal_id,
                recycle_to: PathBuf::from(recycle_to),
                sha256,
                track_id,
                binned: binned.map(|json| serde_json::from_str(&json)),
            });
        }
        if last {
            return Ok(rows);
        }
    }
}

/// Check one row's copy where it is, without the lock. `None` keeps it
/// for now; the report says why.
fn examine(
    sandbox: &Sandbox,
    row: &DueRow,
    memory: &ExpiryMemory,
    report: &mut ExpiryReport,
    empty_bins: &mut HashSet<String>,
) -> Option<Found> {
    let key = row.journal_id.as_str();
    let keep = |report: &mut ExpiryReport, why: KeptWhy, text: String| {
        memory.note(key, Some(text));
        report.keep(row, why);
        None
    };
    let name = row
        .recycle_to
        .file_name()
        .map(|name| name.to_string_lossy());
    let entry = entry_of(&row.recycle_to);
    let shaped = entry
        .and_then(|entry| entry.file_name())
        .is_some_and(|entry| super::bin::entry_name(&entry.to_string_lossy()));
    // Logged once per folder and reason, and forgotten once the folder is
    // fine again: a bin no longer set holds many copies.
    let folder = entry
        .and_then(Path::parent)
        .map_or_else(String::new, |dir| dir.display().to_string());
    let outside = format!("outside:{folder}");
    let bin = match sandbox.ensure_under_bin(&row.recycle_to) {
        Ok(bin) => {
            memory.note(&outside, None);
            bin
        }
        Err(error) => {
            memory.note(
                &outside,
                Some(format!(
                    "recycle bin expiry keeps the copies in {folder}: {error}"
                )),
            );
            report.keep(row, KeptWhy::NotInBin);
            return None;
        }
    };
    if !shaped || name.is_none() || entry.and_then(Path::parent) != Some(bin.dir.as_path()) {
        return keep(
            report,
            KeptWhy::NotInBin,
            format!("recycle bin expiry keeps the copy of journal {key}: it is not a bin entry"),
        );
    }
    let meta = match std::fs::symlink_metadata(&row.recycle_to) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if gone_for_sure(&bin.dir, entry) {
                return Some(Found::Gone);
            }
            empty_bins.insert(bin.id.clone());
            memory.note(
                &empty_key(&bin.id),
                Some(format!(
                    "recycle bin expiry waits for the copies missing from recycle bin {}: it looks empty",
                    bin.id
                )),
            );
            report.waited += 1;
            return None;
        }
        Err(error) => {
            return keep(
                report,
                KeptWhy::Unreadable,
                format!("recycle bin expiry can't look at the copy of journal {key}: {error}"),
            );
        }
    };
    if !meta.file_type().is_file() {
        return keep(
            report,
            KeptWhy::NotPlainFile,
            format!("recycle bin expiry keeps the copy of journal {key}: it is not a plain file"),
        );
    }
    let stat = FileStat::of(&meta);
    // Still exactly the copy that landed: any write since moves its change
    // time. It goes whatever bytes it was given, an edit made before it
    // reached the bin included. FAT, exFAT and some FUSE mounts keep no
    // real change time, so there an edit that keeps size and mtime passes.
    match &row.binned {
        Some(Ok(binned)) if *binned == stat => return Some(Found::Due(stat)),
        Some(Err(error)) => {
            return keep(
                report,
                KeptWhy::Unreadable,
                format!(
                    "recycle bin expiry keeps the copy of journal {key}: its recorded identity does not read: {error}"
                ),
            );
        }
        Some(Ok(_)) | None => {}
    }
    if memory.known_changed(key, &stat) {
        report.keep(row, KeptWhy::Changed);
        return None;
    }
    match hash_file(&row.recycle_to, &stat) {
        Ok(Some(sha)) if sha == row.sha256 => Some(Found::Due(stat)),
        Ok(Some(_)) => {
            memory.remember_changed(key, stat);
            keep(
                report,
                KeptWhy::Changed,
                format!(
                    "recycle bin expiry keeps the copy of journal {key}: its bytes changed in the bin"
                ),
            )
        }
        Ok(None) => {
            report.waited += 1;
            None
        }
        Err(error) => keep(
            report,
            KeptWhy::Unreadable,
            format!("recycle bin expiry can't read the copy of journal {key}: {error}"),
        ),
    }
}

/// Whether a copy missing from `entry` is really gone: its entry folder
/// is still in the bin, or the bin holds another entry folder (named
/// `<stamp>-<hex>`). An empty bin folder may be a share that is not
/// mounted, so it proves nothing, and nor does a stray file such as a
/// `.DS_Store` beside it.
pub(super) fn gone_for_sure(bin: &Path, entry: Option<&Path>) -> bool {
    if entry.is_some_and(|entry| {
        std::fs::symlink_metadata(entry).is_ok_and(|meta| meta.file_type().is_dir())
    }) {
        return true;
    }
    std::fs::read_dir(bin).is_ok_and(|children| {
        children.flatten().any(|child| {
            super::bin::entry_name(&child.file_name().to_string_lossy())
                && child.file_type().is_ok_and(|kind| kind.is_dir())
        })
    })
}

/// The SHA-256 of the file at `path`, read in pieces. `None` when the
/// file opened is not the one `stat` describes (it was swapped since).
fn hash_file(path: &Path, stat: &FileStat) -> std::io::Result<Option<String>> {
    let mut file = std::fs::File::open(path)?;
    if FileStat::of(&file.metadata()?) != *stat {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(Some(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    ))
}

fn entry_of(copy: &Path) -> Option<&Path> {
    copy.parent()
}

/// After a copy went: the hidden temp a copy across disks may have left
/// beside it, then its entry folder when that is empty. The caller syncs
/// the bin's folder.
pub(super) fn drop_entry(copy: &Path) {
    if let Some(temp) = incoming_temp(copy)
        && let Err(error) = std::fs::remove_file(&temp)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "an unfinished recycle bin copy was not removed");
    }
    let Some(entry) = entry_of(copy) else {
        return;
    };
    match std::fs::remove_dir(entry) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) => {}
        Err(error) => tracing::debug!(%error, "recycle bin entry folder kept"),
    }
}

/// Entries no row names, in every bin of the pass whose old entries may
/// go ([`super::bin::prunes_old_entries`]): a top-level folder named like
/// ours (any release's `<stamp>-<hex>`) whose stamp is past the retention
/// loses its plain files, then itself. A folder holding anything else is
/// kept and logged; a name not like ours is never touched (a `.recycle`
/// may be a Samba share's). Answers how many went. An empty entry folder
/// whose rows are all marked goes too, in every bin.
///
/// Every entry made since removals went through the publisher has a row,
/// recorded before the file moves, and rows are never purged, so this
/// only ever meets entries from before. Were journal rows ever purged,
/// their replacement rows would go with them (the foreign key cascades)
/// and this rule would then delete those entries by name and age alone,
/// unchecked: a purge must keep the replacement rows, or mark them,
/// first.
fn legacy(
    db: &Db,
    sandbox: &Sandbox,
    cutoff: f64,
    memory: &ExpiryMemory,
) -> Result<usize, PublishError> {
    let names = entry_names(db)?;
    drop_spent_entries(sandbox, &names)?;
    let mut deleted = 0;
    for path in legacy_from(sandbox, cutoff, &names)? {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match empty_of_plain_files(&path, memory) {
            Ok(true) => deleted += 1,
            Ok(false) => {}
            Err(error) => memory.note(
                &path.to_string_lossy(),
                Some(format!(
                    "recycle bin expiry skips the old entry {name}: {error}"
                )),
            ),
        }
    }
    Ok(deleted)
}

/// The old entry folders no row names, stamped before `cutoff`, at the top
/// of every bin of `sandbox` whose old entries may go. Only names are read.
pub(crate) fn legacy_entries(
    db: &Db,
    sandbox: &Sandbox,
    cutoff: f64,
) -> Result<Vec<PathBuf>, PublishError> {
    legacy_from(sandbox, cutoff, &entry_names(db)?)
}

fn legacy_from(
    sandbox: &Sandbox,
    cutoff: f64,
    names: &HashMap<String, bool>,
) -> Result<Vec<PathBuf>, PublishError> {
    Ok(entry_folders(sandbox, super::bin::prunes_old_entries)?
        .into_iter()
        .filter(|(name, _)| {
            !names.contains_key(name)
                && super::bin::entry_stamp(name).is_some_and(|stamp| (stamp as f64) < cutoff)
        })
        .map(|(_, path)| path)
        .collect())
}

/// The folders at the top of every bin of `sandbox` that `from` takes
/// with an entry's name (`<stamp>-<hex>`), with that name. Only names are
/// read.
fn entry_folders(
    sandbox: &Sandbox,
    from: fn(&Root) -> bool,
) -> Result<Vec<(String, PathBuf)>, PublishError> {
    let mut found = Vec::new();
    for bin in sandbox.bins()? {
        if !from(bin) || sandbox.ensure_bin_dir(bin).is_err() {
            continue;
        }
        let Ok(children) = std::fs::read_dir(&bin.dir) else {
            continue;
        };
        for child in children.flatten() {
            let name = child.file_name().to_string_lossy().into_owned();
            if super::bin::entry_stamp(&name).is_some()
                && child.file_type().is_ok_and(|kind| kind.is_dir())
            {
                found.push((name, child.path()));
            }
        }
    }
    Ok(found)
}

/// Remove each entry folder whose rows are all marked as having left the
/// bin, while it is empty: a stop between a mark and the folder's removal
/// leaves one behind.
fn drop_spent_entries(
    sandbox: &Sandbox,
    names: &HashMap<String, bool>,
) -> Result<(), PublishError> {
    let mut touched = HashSet::new();
    for (name, path) in entry_folders(sandbox, |_| true)? {
        if names.get(&name) != Some(&true) {
            continue;
        }
        match std::fs::remove_dir(&path) {
            Ok(()) => {
                if let Some(bin) = path.parent() {
                    touched.insert(bin.to_path_buf());
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => tracing::debug!(%error, "a spent recycle bin entry folder was kept"),
        }
    }
    sync_dirs(&touched);
    Ok(())
}

/// Delete the plain files in `entry`, then `entry`, when it holds nothing
/// else. True when it went.
fn empty_of_plain_files(entry: &Path, memory: &ExpiryMemory) -> Result<bool, PublishError> {
    let key = entry.to_string_lossy();
    let mut files = Vec::new();
    for child in std::fs::read_dir(entry)? {
        let child = child?;
        if !child.file_type()?.is_file() {
            memory.note(
                &key,
                Some(format!(
                    "recycle bin expiry keeps the old entry {}: it holds more than plain files",
                    child
                        .path()
                        .parent()
                        .and_then(Path::file_name)
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
                )),
            );
            return Ok(false);
        }
        files.push(child.path());
    }
    for file in &files {
        std::fs::remove_file(file)?;
    }
    std::fs::remove_dir(entry)?;
    if let Some(bin) = entry.parent()
        && let Err(error) = super::journal::fsync_dir(bin)
    {
        tracing::warn!(%error, "directory sync failed");
    }
    Ok(true)
}

/// The entry folder name of every bin entry a row names, each true when
/// every row naming it is marked as having left the bin.
fn entry_names(db: &Db) -> Result<HashMap<String, bool>, PublishError> {
    db.read_long("publish.expiry_entries", &CancelFlag::never(), |conn| {
        let mut statement = conn.prepare_cached(sql::EXPIRY_ENTRIES.text())?;
        let rows = statement
            .query_map([], |row| {
                let row = sql::BinEntry::read(row)?;
                Ok((row.recycle_to, row.left_bin))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut names: HashMap<String, bool> = HashMap::new();
        for (path, left) in rows {
            let Some(entry) = Path::new(&path).parent().and_then(Path::file_name) else {
                continue;
            };
            let spent = names
                .entry(entry.to_string_lossy().into_owned())
                .or_insert(true);
            *spent &= left;
        }
        Ok::<_, PublishError>(names)
    })
}
