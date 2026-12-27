//! Symlink-free regular file reads, streaming SHA-256 hashing, and file identity checks.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::publish::PublishError;

use super::backup::{collision_key, create_hidden};
use super::sandbox::{Sandbox, message_name};

/// What one streamed read of a file found: its SHA-256 and size, and its
/// identity on disk while it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashed {
    pub sha256: String,
    pub size: u64,
    pub stat: FileStat,
}

/// The piece size of a streamed read.
pub(super) const CHUNK: usize = 1 << 17;

/// Open a symlink-free regular file for reading, never through a link. A
/// FIFO swapped in at the name does not block the open.
pub(crate) fn open_regular(path: &Path) -> Result<(std::fs::File, FileStat), PublishError> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let unsafe_path = || {
        PublishError::UnsafePath(
            format!("refusing to read through symlink: {}", message_name(path)).into(),
        )
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => {
                PublishError::Validation(format!("missing file: {}", message_name(path)).into())
            }
            _ if err.raw_os_error() == Some(libc::ELOOP) => unsafe_path(),
            _ => PublishError::Io(err.to_string().into()),
        })?;
    let meta = file.metadata().map_err(PublishError::from)?;
    if !meta.file_type().is_file() {
        return Err(PublishError::Validation(
            format!("not a regular file: {}", message_name(path)).into(),
        ));
    }
    Ok((file, FileStat::of(&meta)))
}

/// Stream `file` into `sink` in pieces, hashing it, and check it kept its
/// identity throughout. The size read must be the size it had.
pub(super) fn stream(
    path: &Path,
    file: &mut std::fs::File,
    stat: FileStat,
    mut sink: impl FnMut(&[u8]) -> Result<(), PublishError>,
) -> Result<Hashed, PublishError> {
    use sha2::Digest as _;
    use std::io::Read as _;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0_u8; CHUNK];
    let mut size = 0_u64;
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(PublishError::from(error)),
        };
        hasher.update(&buffer[..read]);
        sink(&buffer[..read])?;
        size += read as u64;
    }
    let changed = || {
        PublishError::Validation(format!("{} changed while it was read", message_name(path)).into())
    };
    let sha256 = crate::publish::snapshots::hex_digest(&hasher.finalize());
    let after = FileStat::of(&file.metadata().map_err(PublishError::from)?);
    if size != stat.size {
        return Err(changed());
    }
    if after == stat {
        return Ok(Hashed { sha256, size, stat });
    }
    // A network filesystem (SMB under FUSE) can swap the times of a file
    // written a moment ago for the server's, with no write: device, inode
    // and size stay. Read it once more: the same bytes under times that
    // now hold still prove the first read whole.
    if !after.same_but_times(&stat) || !reads_again_as(file, after, &sha256, &mut buffer)? {
        return Err(changed());
    }
    tracing::info!(
        file = message_name(path),
        "the times of a file moved while it was read, its bytes did not"
    );
    Ok(Hashed {
        sha256,
        size,
        stat: after,
    })
}

/// Whether `file`, read again from its start, holds `sha256` and keeps the
/// identity `stat` throughout.
fn reads_again_as(
    file: &mut std::fs::File,
    stat: FileStat,
    sha256: &str,
    buffer: &mut [u8],
) -> Result<bool, PublishError> {
    use sha2::Digest as _;
    use std::io::{Read as _, Seek as _};
    file.seek(std::io::SeekFrom::Start(0))
        .map_err(PublishError::from)?;
    let mut hasher = sha2::Sha256::new();
    let mut size = 0_u64;
    loop {
        let read = match file.read(buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(PublishError::from(error)),
        };
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    let after = FileStat::of(&file.metadata().map_err(PublishError::from)?);
    Ok(after == stat
        && size == stat.size
        && crate::publish::snapshots::hex_digest(&hasher.finalize()) == sha256)
}

/// Prove a path names a symlink-free regular file and return its byte size
/// without reading or hashing its contents.
pub fn stat_regular_file(path: &Path) -> Result<u64, PublishError> {
    open_regular(path).map(|(_, stat)| stat.size)
}

/// Prove a path names a symlink-free regular file and hash it, reading it
/// in pieces: no file is ever held whole in memory.
pub fn hash_regular_file(path: &Path) -> Result<Hashed, PublishError> {
    let (mut file, stat) = open_regular(path)?;
    stream(path, &mut file, stat, |_| Ok(()))
}

/// Read the symlink-free regular file at `path` whole, hashing it in the
/// same read. A file larger than `cap` bytes is refused before anything
/// is read, and so is one that grows past it while it is read.
pub fn read_regular_capped(path: &Path, cap: u64) -> Result<(Vec<u8>, Hashed), PublishError> {
    let (mut file, stat) = open_regular(path)?;
    let too_large =
        || PublishError::Validation(format!("{} is too large to keep", message_name(path)).into());
    if stat.size > cap {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(stat.size).unwrap_or_default());
    let hashed = stream(path, &mut file, stat, |piece| {
        if bytes.len() as u64 + piece.len() as u64 > cap {
            return Err(too_large());
        }
        bytes.extend_from_slice(piece);
        Ok(())
    })?;
    Ok((bytes, hashed))
}

/// Whether the symlink-free regular file at `path` holds `sha256`.
pub fn holds(path: &Path, sha256: &str) -> bool {
    hash_regular_file(path).is_ok_and(|hashed| hashed.sha256 == sha256)
}

/// Maximum source file size captured in memory during staging for a tag edit,
/// so the save wrapper can parse the pre-edit bytes without re-reading disk.
pub const TAG_EDIT_BUFFER_CAP: u64 = 64 * 1024 * 1024;

/// Copy the symlink-free regular file `source` into the new hidden file
/// `temp` for an immediate tag edit, hashing the bytes as they pass in one
/// read. Skips the pre-tag `fsync` because the tag writer will immediately
/// rewrite and sync `temp`. When the file is at most `buffer_cap` bytes,
/// also returns the captured bytes so the save wrapper skips a redundant
/// read from disk. A copy that fails part way is removed.
pub fn copy_hashed_for_tag_edit(
    source: &Path,
    temp: &Path,
    mode: Option<u32>,
    buffer_cap: u64,
) -> Result<(Hashed, Option<Vec<u8>>), PublishError> {
    let (mut file, stat) = open_regular(source)?;
    let copied = (|| {
        let mut out = create_hidden(temp).map_err(PublishError::from)?;
        let mut captured = if stat.size <= buffer_cap {
            Some(Vec::with_capacity(
                usize::try_from(stat.size).unwrap_or_default(),
            ))
        } else {
            None
        };
        let hashed = stream(source, &mut file, stat, |piece| {
            out.write_all(piece).map_err(PublishError::from)?;
            if let Some(buf) = captured.as_mut() {
                if (buf.len() as u64).saturating_add(piece.len() as u64) <= buffer_cap {
                    buf.extend_from_slice(piece);
                } else {
                    captured = None;
                }
            }
            Ok(())
        })?;
        lend_mode(&out, mode, temp);
        Ok((hashed, captured))
    })();
    if copied.is_err()
        && let Err(error) = std::fs::remove_file(temp)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(temp = %temp.display(), %error, "partial copy not removed");
    }
    copied
}

/// Copy the symlink-free regular file `source` into the new hidden file
/// `temp`, hashing the bytes as they pass, in one read. The copy gets
/// `mode` (else the default bits) and is on disk when this returns. What
/// comes back is the source's hash, size and identity; the caller checks
/// them against what it expects. A copy that fails part way is removed.
pub fn copy_hashed(source: &Path, temp: &Path, mode: Option<u32>) -> Result<Hashed, PublishError> {
    let (mut file, stat) = open_regular(source)?;
    let copied = (|| {
        let mut out = create_hidden(temp).map_err(PublishError::from)?;
        let hashed = stream(source, &mut file, stat, |piece| {
            out.write_all(piece).map_err(PublishError::from)
        })?;
        lend_mode(&out, mode, temp);
        crate::publish::journal::fsync_file(&out)?;
        Ok(hashed)
    })();
    if copied.is_err()
        && let Err(error) = std::fs::remove_file(temp)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(temp = %temp.display(), %error, "partial copy not removed");
    }
    copied
}

/// Give a staged file the permission bits of the file it stands in for.
/// The bits go on the open file, never on the name, so a link swapped in
/// at the name is not followed. A folder that refuses the change does not
/// fail the write: the file keeps the default bits.
pub(crate) fn lend_mode(file: &std::fs::File, mode: Option<u32>, temp: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(bits) = mode else {
        return;
    };
    if let Err(error) = file.set_permissions(std::fs::Permissions::from_mode(bits)) {
        tracing::warn!(temp = %temp.display(), %error, "staged file keeps the default permission bits");
    }
}

/// Hashes one publish worked out for files it read or wrote, each with the
/// whole identity the file had then. Between adjacent steps of that
/// publish a file whose identity is unchanged, change time included, holds
/// the bytes hashed, so it is not read again. Any write moves the change
/// time, and so does a rename or link, so a file the publisher itself
/// moved is read again. Recovery runs in a new process and starts empty:
/// it reads every file it checks.
#[derive(Debug, Default)]
pub struct Known(BTreeMap<FileStat, String>);

impl Known {
    /// Forget every file, at the start of a publish.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Note that the file with identity `stat` holds `sha256`.
    pub fn record(&mut self, stat: FileStat, sha256: &str) {
        self.0.insert(stat, sha256.to_owned());
    }

    /// The identity of the regular file at `path` when it is a file this
    /// publish knows to hold `sha256`.
    pub fn vouch(&self, path: &Path, sha256: &str) -> Option<FileStat> {
        let stat = FileStat::read(path).ok()?;
        (self.0.get(&stat).map(String::as_str) == Some(sha256)).then_some(stat)
    }

    /// The SHA-256 of the regular file at `path`: the one this publish
    /// knows for it, else read. `None` when it is not a readable regular
    /// file.
    pub fn hash(&self, path: &Path) -> Option<String> {
        let stat = FileStat::read(path).ok()?;
        if let Some(known) = self.0.get(&stat) {
            return Some(known.clone());
        }
        hash_regular_file(path).ok().map(|hashed| hashed.sha256)
    }

    /// Whether the regular file at `path` holds `sha256`.
    pub fn holds(&self, path: &Path, sha256: &str) -> bool {
        self.vouch(path, sha256).is_some() || holds(path, sha256)
    }
}

/// True when two paths name the same file on disk: a case-only rename
/// on a filesystem that folds case reaches its own source through the
/// new name. Missing files are never the same file.
pub fn same_file(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        match (
            std::fs::symlink_metadata(left),
            std::fs::symlink_metadata(right),
        ) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        left == right
    }
}

/// True when a move's destination is its own source under another letter
/// case: the names fold together and, where the destination exists, it is
/// the same file. A hard link of the source under an unrelated name is not
/// an alias: the names must fold together too.
pub fn case_alias(sandbox: &Sandbox, source: (&str, &str), dest: (&str, &str)) -> bool {
    if collision_key(source.0, source.1) != collision_key(dest.0, dest.1) {
        return false;
    }
    match (
        sandbox.resolve_no_symlink(source.0, source.1),
        sandbox.resolve_no_symlink(dest.0, dest.1),
    ) {
        (Ok(source), Ok(dest)) => source == dest || same_file(&source, &dest),
        _ => false,
    }
}

/// Where a set-aside original goes back to on an unwind: the source name
/// for a case-only rename, so the original letter case returns; the
/// destination otherwise (a same-path write).
pub fn backup_home(
    sandbox: &Sandbox,
    source: Option<&(String, String)>,
    dest_root: &str,
    dest_rel: &str,
) -> Result<PathBuf, PublishError> {
    match source {
        Some((root, rel)) if collision_key(root, rel) == collision_key(dest_root, dest_rel) => {
            sandbox.resolve_no_symlink(root, rel)
        }
        _ => sandbox.resolve_no_symlink(dest_root, dest_rel),
    }
}

/// A file's identity on disk: its device and inode, with its size,
/// modified time and change time. Before a file moves, all five must match
/// for it to count as the file that was read: any write or time change
/// moves the change time, which nothing can set back. A rename on one disk
/// moves the change time too, but keeps the other four, so after a move
/// [`FileStat::same_moved`] compares those.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct FileStat {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
}

impl FileStat {
    /// The identity in `meta`.
    pub fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime_ns: crate::scan::revision::mtime_ns_from_metadata(meta),
            ctime_ns: meta
                .ctime()
                .saturating_mul(1_000_000_000)
                .saturating_add(meta.ctime_nsec()),
        }
    }

    /// Whether `other` is this file with only its times moved.
    fn same_but_times(&self, other: &Self) -> bool {
        self.dev == other.dev && self.ino == other.ino && self.size == other.size
    }

    /// The identity of the regular file at `path`, never through a
    /// symlink.
    pub fn read(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        Ok(Self::of(&meta))
    }

    /// Whether `now` is this file after a rename on one disk: everything
    /// but the change time, which the rename moves.
    pub fn same_moved(&self, now: &Self) -> bool {
        self.dev == now.dev
            && self.ino == now.ino
            && self.size == now.size
            && self.mtime_ns == now.mtime_ns
    }
}
