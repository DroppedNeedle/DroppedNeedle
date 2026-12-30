//! Low-level backup I/O: SQLite Online Backup stepping, staging verification,
//! gzip packing, undo pool bookkeeping, file placement, hashing, and rotation.

use std::{
    collections::HashSet,
    ffi::OsString,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use flate2::{Compression as Level, read::GzDecoder, write::GzEncoder};
use rusqlite::{Connection, OpenFlags, backup::Backup};
use sha2::{Digest as _, Sha256};

use super::{
    AHEAD_TOLERANCE_MS, BACKUP_STEP_PAGES, BACKUP_STEP_PAUSE, BackupKind, BackupManifest,
    BackupProgress, DAY_MS, MANIFEST_FORMAT, MANIFEST_SUFFIX, PACKED_SUFFIX, PLAIN_SUFFIX,
    Placement, RESTORE_MARKER, ROOM_MARGIN_BYTES, Retention,
};
use crate::db::{
    datalock::{self, DataLock},
    error::DbError,
    factory::sqlite_uri_path,
    manual_covers::MANUAL_COVERS_DIR_NAME,
    migrate::{SchemaError, Stamp},
    sql,
    undo_dir::{self, Copied, Hold, UNDO_DIR_NAME, UndoDir, shard_names, sync_dir},
    writer::CancelFlag,
};

/// The undo copies a database file names that live in the undo folder
/// rather than in its own table. A database from before the undo tables
/// names none. The file is opened read-only and immutable, so nothing is
/// written beside it.
pub fn named_undo_copies(path: &Path) -> Result<Vec<String>, DbError> {
    named_in(&open_immutable(path)?)
}

/// The undo copies a kept backup names: a gzip backup's from its
/// manifest, a plain one's from its database. A gzip backup whose manifest
/// is missing, unreadable or lists none fails, so nothing is guessed.
pub fn backup_undo_names(backup: &Path) -> Result<Vec<String>, DbError> {
    if !is_packed_name(backup) {
        return named_undo_copies(backup);
    }
    let manifest: BackupManifest = serde_json::from_slice(&std::fs::read(manifest_path(backup))?)?;
    manifest.undo_named.ok_or_else(|| DbError::Unreadable {
        path: manifest_path(backup),
        reason: io::Error::new(
            io::ErrorKind::InvalidData,
            "the manifest does not list the undo copies",
        ),
    })
}

pub(super) fn named_in(connection: &Connection) -> Result<Vec<String>, DbError> {
    let tables: i64 =
        connection.query_row(sql::UNDO_TABLES_PRESENT.text(), [], |row| row.get(0))?;
    if tables < 2 {
        return Ok(Vec::new());
    }
    let mut stmt = connection.prepare_cached(sql::UNDO_NAMED_IN_FOLDER.text())?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Open a file nothing writes any more: read-only and immutable, so no
/// sidecar is made beside it.
pub fn open_immutable(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        format!("file:{}?immutable=1", sqlite_uri_path(path)),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
}

/// The bytes a backup needs free in the backups folder: 2.5 times the
/// live database's pages, the undo copies it names that the pool lacks,
/// and a margin.
pub(super) fn room_needed(db_path: &Path, backup_dir: &Path) -> Result<u64, DbError> {
    let source = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let pages: i64 = source.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let page_size: i64 = source.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    let named = named_in(&source)?;
    let manual = super::manual_covers::manual_covers_room(&source, db_path, backup_dir)?;
    drop(source);
    let page_bytes = u64::try_from(pages.saturating_mul(page_size)).unwrap_or(0);
    let live = UndoDir::new(undo_dir::beside(db_path));
    let pool = UndoDir::new(backup_dir.join(UNDO_DIR_NAME));
    let undo: u64 = named
        .iter()
        .filter(|sha256| !pool.contains(sha256))
        .filter_map(|sha256| live.size_of(sha256))
        .sum();
    Ok(page_bytes
        .saturating_mul(5)
        .div_ceil(2)
        .saturating_add(undo)
        .saturating_add(manual)
        .saturating_add(ROOM_MARGIN_BYTES))
}

/// What a backup's copy of the undo folder holds.
#[derive(Debug, Default)]
pub(super) struct UndoCopied {
    pub(super) blobs: u64,
    pub(super) bytes: u64,
    pub(super) missing: Vec<String>,
    /// Every copy the database names.
    pub(super) named: Vec<String>,
}

/// Copy every undo copy the staged database names into the pool. One
/// missing or damaged in the live folder is listed, not fatal: the
/// database matters more than one undo.
pub(super) fn copy_undo(
    staging: &Path,
    live: &UndoDir,
    pool: &UndoDir,
    pool_hold: &Hold,
    cancel: &CancelFlag,
) -> Result<UndoCopied, DbError> {
    let mut copied = UndoCopied {
        named: named_undo_copies(staging)?,
        ..UndoCopied::default()
    };
    for sha256 in &copied.named {
        if cancel.is_cancelled() {
            return Err(DbError::Cancelled {
                operation: "backup".to_owned(),
                chunks: copied.blobs as usize,
            });
        }
        match live.copy_to(pool, pool_hold, sha256)? {
            Copied::Copied(size) | Copied::Already(size) => {
                copied.blobs += 1;
                copied.bytes += size;
            }
            outcome @ (Copied::Missing | Copied::Corrupt) => {
                tracing::warn!(
                    blob = %sha256,
                    damaged = outcome == Copied::Corrupt,
                    "an undo copy the database names is not in the undo folder; the backup goes on without it"
                );
                copied.missing.push(sha256.clone());
            }
        }
    }
    Ok(copied)
}

/// Remove from the pool what no kept backup names, and files a copy left
/// mid-write. Fails before removing anything when a kept backup's names
/// cannot be read: they are unknown, so nothing is guessed away.
pub(super) fn clean_pool(backup_dir: &Path, pool: &UndoDir, hold: &Hold) -> Result<(), DbError> {
    let mut keep = HashSet::new();
    for backup in finished_backups(backup_dir)? {
        keep.extend(backup_undo_names(&backup)?);
    }
    for shard in shard_names() {
        let entries = pool.shard(&shard)?;
        for temp in &entries.temps {
            pool.remove_temp(hold, temp)?;
        }
        for sha256 in entries.blobs {
            if !keep.contains(&sha256) {
                pool.remove(hold, &sha256)?;
            }
        }
    }
    Ok(())
}

/// What a restore target holds, judged from its listing.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Target {
    /// Nothing, or only the restore's own locks.
    Empty,
    /// Only what an interrupted restore left: these names, marker included.
    Unfinished(Vec<OsString>),
}

/// Judge a restore target from the entries of its listing. The locks of
/// a database named `db_name` are the restore's own. The marker, the
/// `.restore-` files and `undo` are an interrupted restore's own only
/// while the marker is there and no `db_name` sits beside them; a marker
/// beside a database is stale and clears nothing. Anything else is
/// occupied, and so is an entry the listing could not read: what it is
/// cannot be known.
pub(super) fn judge_target(
    target_dir: &Path,
    db_name: &str,
    listing: impl IntoIterator<Item = io::Result<OsString>>,
) -> Result<Target, DbError> {
    let locks = [
        datalock::lock_file_name(db_name),
        datalock::server_lock_file_name(db_name),
    ];
    let mut names = Vec::new();
    for entry in listing {
        let name = entry.map_err(|reason| DbError::Unreadable {
            path: target_dir.to_owned(),
            reason,
        })?;
        if !locks.iter().any(|lock| name == lock.as_str()) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return Ok(Target::Empty);
    }
    let leftover = |name: &OsString| {
        name.to_str().is_some_and(|name| {
            name != db_name
                && (name == RESTORE_MARKER
                    || name == UNDO_DIR_NAME
                    || name == MANUAL_COVERS_DIR_NAME
                    || name.starts_with(".restore-"))
        })
    };
    if names.iter().any(|name| name == RESTORE_MARKER) && names.iter().all(leftover) {
        Ok(Target::Unfinished(names))
    } else {
        Err(DbError::RestoreTargetNotEmpty {
            path: target_dir.to_owned(),
        })
    }
}

/// Clear what an interrupted restore left in `target_dir`, or refuse a
/// target that holds anything else (see [`judge_target`]). A target that
/// is not there is empty; one that cannot be listed is refused.
pub(super) fn clear_unfinished_restore(target_dir: &Path, db_name: &str) -> Result<(), DbError> {
    let listing = match std::fs::read_dir(target_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(reason) => {
            return Err(DbError::Unreadable {
                path: target_dir.to_owned(),
                reason,
            });
        }
    };
    let listing = listing.map(|entry| entry.map(|entry| entry.file_name()));
    let Target::Unfinished(names) = judge_target(target_dir, db_name, listing)? else {
        return Ok(());
    };
    for name in names
        .iter()
        .filter(|name| name.as_os_str() != RESTORE_MARKER)
    {
        let path = target_dir.join(name);
        if std::fs::symlink_metadata(&path)?.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    std::fs::remove_file(target_dir.join(RESTORE_MARKER))?;
    sync_dir(target_dir)?;
    Ok(())
}

/// Give the file at `temp` the name `target` without ever replacing a
/// file there: a hard link, which fails with `AlreadyExists` on a taken
/// name. The caller syncs the folder and, after a link, removes `temp`.
///
/// A filesystem with no hard links (vfat, exFAT) gets a rename that
/// refuses a taken name where the platform has one, else a plain rename
/// made after checking the name is free. The held `_lock` is what makes
/// that check hold: no server or other restore uses the folder meanwhile.
pub(super) fn place_new(temp: &Path, target: &Path, _lock: &DataLock) -> io::Result<Placement> {
    let refused = match std::fs::hard_link(temp, target) {
        Ok(()) => return Ok(Placement::HardLink),
        Err(error) if error.raw_os_error().is_some_and(no_link_support) => error,
        Err(error) => return Err(error),
    };
    tracing::info!(%refused, "the restore target has no hard links; placing by rename");
    match rename_noreplace(temp, target) {
        Some(Ok(())) => return Ok(Placement::RenameNoReplace),
        Some(Err(error))
            if !error
                .raw_os_error()
                .is_some_and(|code| code == libc::EINVAL || code == libc::ENOSYS) =>
        {
            return Err(error);
        }
        _ => {}
    }
    match std::fs::symlink_metadata(target) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is already there", target.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::rename(temp, target)?;
            Ok(Placement::RenameAfterCheck)
        }
        Err(error) => Err(error),
    }
}

/// Error codes `link(2)` answers on a filesystem without hard links.
fn no_link_support(code: i32) -> bool {
    code == libc::EPERM || code == libc::EOPNOTSUPP || code == libc::ENOSYS
}

/// `renameat2(RENAME_NOREPLACE)`, or `None` where the platform has no
/// such call. Called through `syscall` because not every libc wraps it.
#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> Option<io::Result<()>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    let call = || {
        let from = CString::new(from.as_os_str().as_bytes())?;
        let to = CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: both paths are NUL-terminated strings that outlive the
        // call, and the descriptors are AT_FDCWD.
        let status = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };
    Some(call())
}

#[cfg(not(target_os = "linux"))]
fn rename_noreplace(_from: &Path, _to: &Path) -> Option<io::Result<()>> {
    None
}

/// Best-effort manifest read beside a backup.
pub(super) fn read_manifest(backup: &Path) -> Option<BackupManifest> {
    let bytes = std::fs::read(manifest_path(backup)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Step the live database into the staging file with the backup API.
/// Returns the pages copied. A tripped `cancel` stops the loop between
/// steps; the caller removes the staging file.
pub(super) fn copy_live(
    source_path: &Path,
    staging: &Path,
    progress: Option<BackupProgress>,
    cancel: &CancelFlag,
) -> Result<u64, DbError> {
    let _ = std::fs::remove_file(staging);
    let source = Connection::open_with_flags(source_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut target = Connection::open(staging)?;
    let backup = Backup::new(&source, &mut target)?;
    let mut copied = 0;
    loop {
        if cancel.is_cancelled() {
            return Err(DbError::Cancelled {
                operation: "backup".to_owned(),
                chunks: copied as usize,
            });
        }
        match backup.step(BACKUP_STEP_PAGES)? {
            rusqlite::backup::StepResult::Done => break,
            rusqlite::backup::StepResult::More
            | rusqlite::backup::StepResult::Busy
            | rusqlite::backup::StepResult::Locked
            | _ => {
                let state = backup.progress();
                let total = state.pagecount.max(0) as u64;
                copied = total.saturating_sub(state.remaining.max(0) as u64);
                if let Some(report) = &progress {
                    report(copied, total);
                }
                std::thread::sleep(BACKUP_STEP_PAUSE);
            }
        }
    }
    let state = backup.progress();
    let total = state.pagecount.max(0) as u64;
    if let Some(report) = &progress {
        report(total, total);
    }
    Ok(total)
}

/// Fold any staging WAL frames into the main image, then drop the
/// sidecars. The backup target inherits WAL mode from the live database,
/// so without this the rename detaches a `-wal`/`-shm` pair that litters
/// the backups directory; folding first also keeps the renamed file
/// self-contained.
pub(super) fn fold_staging(staging: &Path) -> Result<(), DbError> {
    let connection = Connection::open(staging)?;
    connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    drop(connection);
    remove_staging_sidecars(staging);
    Ok(())
}

/// Rewrite the staging copy without its free pages when more than a
/// quarter of it is free, as it is once after the undo copies move out
/// of the database. Only the copy is rewritten, never the live database.
pub(super) fn compact_staging(staging: &Path) -> Result<(), DbError> {
    let connection = Connection::open(staging)?;
    let free: i64 = connection.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    let pages: i64 = connection.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    if free.saturating_mul(4) <= pages {
        return Ok(());
    }
    let compact = suffixed(staging, ".compact");
    remove_staging_tree(&compact);
    connection.execute("VACUUM INTO ?1", [compact.to_string_lossy()])?;
    drop(connection);
    remove_staging_sidecars(staging);
    std::fs::rename(&compact, staging)?;
    remove_staging_sidecars(&compact);
    Ok(())
}

/// Store the staging copy in rollback-journal mode, so a read-only open of
/// the backup, or of what it unpacks to, makes no `-wal` or `-shm` file
/// beside it. The server turns WAL mode back on when it opens a restored
/// database.
pub(super) fn leave_wal(staging: &Path) -> Result<(), DbError> {
    let connection = Connection::open(staging)?;
    let mode: String = connection.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    drop(connection);
    remove_staging_sidecars(staging);
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(DbError::Io(io::Error::other(format!(
            "the backup copy stayed in {mode} journal mode"
        ))));
    }
    Ok(())
}

/// Remove a staging file, its sidecars, its compacted and compressed
/// copies and its manifest. Best effort.
pub(super) fn remove_staging_tree(staging: &Path) {
    for path in [
        staging.to_owned(),
        manifest_path(staging),
        suffixed(staging, ".gz"),
        suffixed(staging, ".compact"),
    ] {
        let _ = std::fs::remove_file(path);
    }
    remove_staging_sidecars(staging);
}

/// A new file at `temp`, made by the call that creates it, so a link or
/// a file someone placed there is never written through. A leftover of an
/// earlier run is removed first; removing a link removes only the link.
pub(super) fn create_fresh(temp: &Path) -> io::Result<std::fs::File> {
    match std::fs::remove_file(temp) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    std::fs::File::create_new(temp)
}

/// Write `bytes` to `temp`, sync it, rename it to `path`. The caller
/// syncs the folder.
pub(super) fn write_synced(temp: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = create_fresh(temp)
        .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
        .and_then(|()| std::fs::rename(temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    written
}

/// Remove the `-wal`/`-shm`/`-journal` sidecars of a staging file.
pub(super) fn remove_staging_sidecars(staging: &Path) {
    for suffix in SIDECARS {
        let _ = std::fs::remove_file(suffixed(staging, suffix));
    }
}

/// The files SQLite may leave beside a database.
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// What the integrity check passed.
pub(super) struct Checked {
    pub(super) user_version: i64,
    /// Hex SHA-256 of the checked database file.
    pub(super) sha256: String,
    pub(super) size_bytes: u64,
}

/// Verify a staging copy: integrity plus foreign keys, then identity.
pub(super) fn verify_staging(staging: &Path) -> Result<Checked, DbError> {
    let connection = Connection::open_with_flags(staging, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if check_clean(&connection).is_err() {
        drop(connection);
        let _ = std::fs::remove_file(staging);
        return Err(DbError::IntegrityFailed);
    }
    let user_version = user_version(&connection)?;
    drop(connection);
    let (sha256, size_bytes) = file_sha256(staging)?;
    Ok(Checked {
        user_version,
        sha256,
        size_bytes,
    })
}

/// The compressed copy of a staging file, as stored.
pub(super) struct Packed {
    pub(super) path: PathBuf,
    /// Hex SHA-256 of the compressed bytes.
    pub(super) sha256: String,
    pub(super) size_bytes: u64,
}

/// Compress the checked staging copy to `<staging>.gz`, sync it, then read
/// the stored file back: it must unpack to exactly the bytes the integrity
/// check passed (`checked_sha256`), or nothing is published.
pub(super) fn pack_staging(staging: &Path, checked_sha256: &str) -> Result<Packed, DbError> {
    let path = suffixed(staging, ".gz");
    let written = (|| -> io::Result<()> {
        let mut input = io::BufReader::with_capacity(64 * 1024, std::fs::File::open(staging)?);
        let output = io::BufWriter::with_capacity(64 * 1024, std::fs::File::create(&path)?);
        let mut encoder = GzEncoder::new(output, Level::default());
        io::copy(&mut input, &mut encoder)?;
        let file = encoder
            .finish()?
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        file.sync_all()
    })();
    written?;
    let (unpacked, _) = read_sha256(GzDecoder::new(std::fs::File::open(&path)?))?;
    if unpacked != checked_sha256 {
        return Err(DbError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "the compressed backup does not unpack to the checked copy",
        )));
    }
    let (sha256, size_bytes) = file_sha256(&path)?;
    Ok(Packed {
        path,
        sha256,
        size_bytes,
    })
}

/// Unpack the gzip file at `packed` into a new file at `target`, which
/// must not exist. Returns the bytes written; the caller syncs them. A
/// damaged or cut-short file fails (gzip carries its own checksum).
pub(super) fn unpack_to(packed: &Path, target: &Path) -> Result<u64, DbError> {
    let mut decoder = GzDecoder::new(io::BufReader::with_capacity(
        64 * 1024,
        std::fs::File::open(packed)?,
    ));
    let mut output = io::BufWriter::with_capacity(64 * 1024, std::fs::File::create_new(target)?);
    let bytes = io::copy(&mut decoder, &mut output)?;
    output
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    Ok(bytes)
}

/// True when the file starts with the gzip magic bytes.
pub(super) fn is_gzip(path: &Path) -> Result<bool, DbError> {
    let mut magic = [0_u8; 2];
    match std::fs::File::open(path)?.read_exact(&mut magic) {
        Ok(()) => Ok(magic == [0x1f, 0x8b]),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// True for a backup named as this build stores them, `*.db.gz`.
#[must_use]
pub fn is_packed_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(PACKED_SUFFIX))
}

/// Lowercase hex SHA-256 and byte length of a file, read in 64 KiB chunks
/// so a catalog-sized database never sits in memory whole. Blocking: call
/// from a blocking thread.
pub fn file_sha256(path: &Path) -> std::io::Result<(String, u64)> {
    read_sha256(std::fs::File::open(path)?)
}

/// The SHA-256 (lower-case hex) of everything `reader` holds, and its
/// length.
pub fn read_sha256(mut reader: impl std::io::Read) -> std::io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                hasher.update(&buffer[..read]);
                total += read as u64;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok((hex_digest(&hasher.finalize()), total))
}

/// `integrity_check` must read `ok` and `foreign_key_check` must be empty.
pub(super) fn check_clean(connection: &Connection) -> Result<(), DbError> {
    let integrity: String = connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|_| DbError::IntegrityFailed)?;
    if integrity != "ok" {
        return Err(DbError::IntegrityFailed);
    }
    let violations: i64 = connection
        .query_row(sql::FOREIGN_KEY_VIOLATIONS.text(), [], |row| row.get(0))
        .map_err(|_| DbError::IntegrityFailed)?;
    if violations != 0 {
        return Err(DbError::IntegrityFailed);
    }
    Ok(())
}

/// Refuse a backup the schema runner would refuse at boot, and one newer
/// than this binary unless `allow_downgrade`.
pub(super) fn check_schema(connection: &Connection, allow_downgrade: bool) -> Result<(), DbError> {
    match crate::schema::CHAIN.plan(Stamp::read(connection)?) {
        Ok(_) => Ok(()),
        Err(SchemaError::TooNew { .. }) if allow_downgrade => Ok(()),
        Err(SchemaError::TooNew { found, latest }) => Err(DbError::BackupTooNew {
            found,
            expected: latest,
        }),
        Err(refused) => Err(DbError::BackupRefused(refused)),
    }
}

/// `user_version` stamped in a database file.
pub(super) fn user_version(connection: &Connection) -> rusqlite::Result<i64> {
    connection.query_row("PRAGMA user_version", [], |row| row.get(0))
}

/// One of the app's own backups, as rotation weighs it.
#[derive(Debug, Clone)]
pub(super) struct Listed {
    pub(super) path: PathBuf,
    /// When it was taken, from its name.
    pub(super) millis: i64,
    pub(super) kind: BackupKind,
    user_version: Option<i64>,
    /// Made before backups recorded their kind: no manifest, or one older
    /// than format 3.
    kindless: bool,
}

/// Whether rotation leaves kindless backups alone: counted in no kind and
/// never removed, so the backups an older version kept stay until an admin
/// deletes them. With `false` they rotate as manual backups.
const ROTATION_SPARES_KINDLESS: bool = true;

/// The app's own `library-<ms>[-<seq>]` backups in `backup_dir`, oldest
/// first, each with the kind its manifest gives (manual without one).
pub(super) fn listed_backups(backup_dir: &Path) -> Result<Vec<Listed>, DbError> {
    let mut listed = Vec::new();
    for path in finished_backups(backup_dir)? {
        let Some(millis) = backup_order(&path)
            .0
            .and_then(|(millis, _)| i64::try_from(millis).ok())
        else {
            continue;
        };
        let manifest = read_manifest(&path);
        listed.push(Listed {
            kind: manifest
                .as_ref()
                .map(|found| found.kind)
                .unwrap_or_default(),
            user_version: manifest.as_ref().map(|found| found.user_version),
            kindless: manifest
                .as_ref()
                .is_none_or(|found| found.format_version < MANIFEST_FORMAT),
            path,
            millis,
        });
    }
    Ok(listed)
}

/// Which of `listed` (oldest first) rotation keeps: per kind, by
/// `retention`. Scheduled: the newest of each of the newest days and the
/// newest of each of the newest ISO weeks that hold one (UTC, by the name's
/// millisecond; 1970-01-01 was a Thursday). Before an upgrade: the newest
/// for each of the newest schema versions. Manual: the newest. A backup
/// dated more than [`AHEAD_TOLERANCE_MS`] ahead of `now_ms` is kept and
/// counted in no slot.
pub(super) fn kept(listed: &[Listed], now_ms: i64, retention: Retention) -> Vec<bool> {
    let mut keep = vec![false; listed.len()];
    let ahead = now_ms.saturating_add(AHEAD_TOLERANCE_MS);
    let (mut days, mut weeks, mut versions) = (HashSet::new(), HashSet::new(), HashSet::new());
    let mut manual = 0;
    for (index, entry) in listed.iter().enumerate().rev() {
        if entry.millis > ahead {
            tracing::warn!(
                backup = %entry.path.display(),
                "a backup is dated ahead of the clock; it is kept and rotates once the clock passes it"
            );
            keep[index] = true;
            continue;
        }
        if entry.kindless && ROTATION_SPARES_KINDLESS {
            keep[index] = true;
            continue;
        }
        keep[index] = match entry.kind {
            BackupKind::Scheduled => {
                let day = entry.millis.div_euclid(DAY_MS);
                let week = (day + 3).div_euclid(7);
                let daily = days.len() < retention.daily && days.insert(day);
                let weekly = weeks.len() < retention.weekly && weeks.insert(week);
                daily || weekly
            }
            BackupKind::PreUpgrade => {
                versions.len() < retention.pre_upgrade && versions.insert(entry.user_version)
            }
            BackupKind::Manual => {
                manual += 1;
                manual <= retention.manual
            }
        };
    }
    keep
}

/// Remove the backups `retention` does not keep, each with its manifest
/// and sidecars, and sidecars whose backup is gone. Runs only after the
/// new backup verified. Only files under the app's own
/// `library-<ms>[-<seq>]` names are weighed, and a file someone placed
/// under such a name counts as one of the app's: with no manifest it is
/// kindless, so [`ROTATION_SPARES_KINDLESS`] keeps it. A file under any
/// other name is never counted or deleted.
/// The backup goes before its manifest, so no finished backup is left
/// without one.
pub(super) fn rotate_backups(
    backup_dir: &Path,
    now_ms: i64,
    retention: Retention,
) -> Result<(), DbError> {
    let listed = listed_backups(backup_dir)?;
    let keep = kept(&listed, now_ms, retention);
    for (entry, keep) in listed.iter().zip(keep) {
        if keep {
            continue;
        }
        let paths = [entry.path.clone(), manifest_path(&entry.path)]
            .into_iter()
            .chain(SIDECARS.map(|suffix| suffixed(&entry.path, suffix)));
        for path in paths {
            match std::fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    tracing::warn!(file = %path.display(), %error, "an old backup could not be rotated out");
                }
                _ => {}
            }
        }
    }
    remove_orphan_sidecars(backup_dir)
}

/// Remove `-wal`, `-shm` and `-journal` files left beside one of the app's
/// own backup names after the backup itself is gone.
fn remove_orphan_sidecars(backup_dir: &Path) -> Result<(), DbError> {
    for entry in std::fs::read_dir(backup_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(base) = SIDECARS.iter().find_map(|suffix| name.strip_suffix(suffix)) else {
            continue;
        };
        let backup = backup_dir.join(base);
        if backup_order(&backup).0.is_none() {
            continue;
        }
        match std::fs::symlink_metadata(&backup) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if let Err(error) = std::fs::remove_file(entry.path()) {
                    tracing::debug!(file = name, %error, "a stray backup sidecar stays for the next rotation");
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The finished backup files in `backup_dir`, oldest first: `.db` and
/// `.db.gz`, never staging or restore temp files. [`backup_order`] says
/// what oldest means.
pub(super) fn finished_backups(backup_dir: &Path) -> Result<Vec<PathBuf>, DbError> {
    let mut backups: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(backup_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_backup_name(&name) {
            backups.push(entry.path());
        }
    }
    backups.sort_by_cached_key(|path| backup_order(path));
    Ok(backups)
}

/// Folder entries that count as backups: finished `.db` and `.db.gz`
/// files, never staging or restore temp files.
#[must_use]
pub fn is_backup_name(name: &str) -> bool {
    (name.ends_with(PLAIN_SUFFIX) || name.ends_with(PACKED_SUFFIX))
        && !name.starts_with(".staging-")
        && !name.starts_with(".restore-")
}

/// Where a backup sorts: by the millisecond and then the sequence its
/// [`backup_file_name`] holds, read as numbers, so `-10` comes after `-9`.
/// `.db.gz` and `.db` names sort together. A name of another shape sorts
/// first, by name.
pub fn backup_order(path: &Path) -> (Option<(u128, u64)>, PathBuf) {
    let stamp = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("library-"))
        .and_then(|rest| {
            rest.strip_suffix(PACKED_SUFFIX)
                .or_else(|| rest.strip_suffix(PLAIN_SUFFIX))
        })
        .and_then(|stamp| {
            let (millis, seq) = stamp.split_once('-').unwrap_or((stamp, "0"));
            Some((millis.parse().ok()?, seq.parse().ok()?))
        });
    (stamp, path.to_owned())
}

/// `path` with `suffix` added to its file name.
fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Manifest sidecar path for a backup file.
#[must_use]
pub fn manifest_path(backup: &Path) -> PathBuf {
    suffixed(backup, MANIFEST_SUFFIX)
}

/// Sortable backup file name from wall-clock milliseconds plus the staging
/// sequence, so two backups in the same millisecond never collide.
pub(super) fn backup_file_name(now: SystemTime, seq: u64) -> String {
    let millis = now
        .duration_since(UNIX_EPOCH)
        .map(|span| span.as_millis())
        .unwrap_or(0);
    format!("library-{millis}-{seq}{PACKED_SUFFIX}")
}

/// Lowercase hex of a SHA-256 digest.
pub(super) fn hex_digest(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        text.push(HEX[(byte >> 4) as usize] as char);
        text.push(HEX[(byte & 0x0f) as usize] as char);
    }
    text
}
