//! Confinement: a finished download is only read from inside the folder
//! its client downloads into.
//!
//! A download client or plugin names the files it finished. Those names
//! come from outside, so each one is resolved by name (never by following
//! it) and must sit under one of the client's downloads folders with no
//! link anywhere below that folder's root. The root is the admin's setting
//! and may be a link. A subfolder set below it (slskd's downloads
//! subfolder) lives in the volume the client writes, so it is checked like
//! anything the client reports.
//!
//! That check is made when the download lands. Whoever can write the
//! client's folder could swap a folder there for a link after it, so the
//! reads that move bytes out of the folder, check whether a file is still
//! there or remove a file or tree in it ([`open_beneath`],
//! [`exists_beneath`], [`remove_beneath`], [`remove_beneath_if_size`],
//! [`remove_dir_beneath`], [`remove_tree_beneath`]) open every component
//! again with `O_NOFOLLOW`, one directory at a time, and never follow a link
//! met on the way.

use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

use droppedneedle_kernel::beneath::{self, RootLinks};

use super::{Reported, lexical_absolute};

/// One folder a client downloads into: the admin's root, which is resolved
/// even through a link, and a subfolder below it, which may hold no link.
#[derive(Debug)]
pub struct DownloadsFolder {
    root: PathBuf,
    below: PathBuf,
    /// Whether [`place`] has warned that the subfolder is a link. A landing
    /// works on its own copy, so each landing warns once per folder, not
    /// once per file.
    link_warned: AtomicBool,
}

impl Clone for DownloadsFolder {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
            below: self.below.clone(),
            link_warned: AtomicBool::new(false),
        }
    }
}

impl PartialEq for DownloadsFolder {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root && self.below == other.below
    }
}

impl Eq for DownloadsFolder {}

/// Why a downloads folder has no usable real path right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderFault {
    /// The root or a subfolder is missing or unreadable.
    Unresolved,
    /// A subfolder below the root is a link.
    Link,
}

impl DownloadsFolder {
    /// The root itself, with no subfolder.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            below: PathBuf::new(),
            link_warned: AtomicBool::new(false),
        }
    }

    /// The root plus a subfolder from settings. Empty, `.` and `..` parts
    /// are dropped, so the subfolder never climbs out of the root.
    #[must_use]
    pub fn with_subpath(root: PathBuf, subpath: &str) -> Self {
        let below = subpath
            .split(['/', '\\'])
            .map(str::trim)
            .filter(|part| !part.is_empty() && *part != "." && *part != "..")
            .collect();
        Self {
            root,
            below,
            link_warned: AtomicBool::new(false),
        }
    }

    /// The folder as configured: the root joined with the subfolder.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        if self.below.as_os_str().is_empty() {
            return self.root.clone();
        }
        self.root.join(&self.below)
    }

    /// The folder's real path: the root resolved, then each subfolder part
    /// checked with `lstat`. Blocking.
    pub fn resolve(&self) -> Result<PathBuf, FolderFault> {
        let mut real = self
            .root
            .canonicalize()
            .map_err(|_| FolderFault::Unresolved)?;
        for part in self.below.components() {
            real.push(part);
            match std::fs::symlink_metadata(&real) {
                Ok(meta) if meta.file_type().is_symlink() => return Err(FolderFault::Link),
                Ok(meta) if meta.is_dir() => {}
                _ => return Err(FolderFault::Unresolved),
            }
        }
        Ok(real)
    }
}

impl From<PathBuf> for DownloadsFolder {
    fn from(root: PathBuf) -> Self {
        Self::new(root)
    }
}

/// What a finished download reports: its files, and the folders its
/// client downloads into.
#[derive(Debug, Clone, Default)]
pub struct Landed {
    /// The client's downloads folders. A file outside all of them is
    /// refused, so a client with none lands nothing.
    pub mounts: Vec<DownloadsFolder>,
    /// The files or job folders the client reported.
    pub files: Vec<Reported>,
}

/// Where a reported path sits against its client's downloads folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Inside a folder, as this link-free path.
    Inside(PathBuf),
    /// Outside every folder, or reached through a link.
    Outside,
    /// Not inside any folder that resolved, and at least one folder could
    /// not be resolved right now (a share that is not answering, a folder
    /// not created yet), so nothing can be said about the path.
    Unknown,
}

/// Place `path` against `mounts`.
///
/// `..` is resolved by name before anything is compared, the comparison is
/// by whole path components (`/downloads-other` is not under `/downloads`),
/// and every component below the folder's root, its subfolder included, is
/// checked with `lstat`. A path that does not exist yet is allowed: nothing
/// below a missing component can be a link, and the probe reports it
/// missing. A folder whose subfolder is a link holds nothing. Blocking.
pub fn place(path: &Path, mounts: &[DownloadsFolder]) -> Place {
    let Some(named) = lexical_absolute(path) else {
        return Place::Outside;
    };
    let mut unresolved = false;
    let inside = mounts.iter().find_map(|mount| {
        let real = match mount.resolve() {
            Ok(real) => real,
            Err(FolderFault::Unresolved) => {
                unresolved = true;
                return None;
            }
            Err(FolderFault::Link) => {
                if !mount.link_warned.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        folder = %mount.path().display(),
                        "a downloads subfolder is a link; nothing in it is read"
                    );
                }
                return None;
            }
        };
        // The client may name the folder as configured or as it resolves.
        let below = named.strip_prefix(&real).ok().or_else(|| {
            let configured = lexical_absolute(&mount.path())?;
            named.strip_prefix(&configured).ok()
        })?;
        let mut resolved = real;
        let mut parts = below.components();
        for part in parts.by_ref() {
            resolved.push(part);
            match std::fs::symlink_metadata(&resolved) {
                Ok(meta) if meta.file_type().is_symlink() => return None,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        resolved.extend(parts);
        Some(resolved)
    });
    match inside {
        Some(resolved) => Place::Inside(resolved),
        None if unresolved => Place::Unknown,
        None => Place::Outside,
    }
}

/// Open `path` for reading, beneath whichever of `folders` holds it.
///
/// `folders` are real paths, as [`DownloadsFolder::resolve`] gives them,
/// and `path` one that [`place`] kept. Each is opened again from `/`, one
/// component at a time with `O_NOFOLLOW`: a real path holds no link, so a
/// link met now was swapped in since the check, and the open fails. Only
/// a regular file opens. Blocking.
pub fn open_beneath(folders: &[PathBuf], path: &Path) -> io::Result<File> {
    beneath::open_file_beneath(holder(folders, path)?, path, RootLinks::Refuse)
}

/// Remove the file at `path`, beneath whichever of `folders` holds it,
/// with `unlinkat` on its folder opened as [`open_beneath`] opens it. A
/// link at `path` itself is removed, never what it points at. Blocking.
pub fn remove_beneath(folders: &[PathBuf], path: &Path) -> io::Result<()> {
    unlink_beneath(folders, path, 0)
}

/// A file as it was when its bytes were hashed: the hash, and what says it
/// is still that file (device, inode, size, change and modification times).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashed {
    /// Lower-case hex SHA-256 of its bytes.
    pub sha256: String,
    /// What says it is still the file that was hashed.
    pub identity: Identity,
}

/// What says a file is still the one first seen: device, inode, size,
/// change and modification times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Identity {
    pub(crate) fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// Hash the regular file at `path`, opened as [`open_beneath`] opens it. A
/// file that changes while it is read is an error. Blocking.
pub fn hash_beneath(folders: &[PathBuf], path: &Path) -> io::Result<Hashed> {
    let file = open_beneath(folders, path)?;
    let identity = Identity::of(&file.metadata()?);
    let (sha256, _) = droppedneedle_kernel::db::backup::read_sha256(&file)?;
    if Identity::of(&file.metadata()?) != identity {
        return Err(io::Error::other("the file changed while it was read"));
    }
    Ok(Hashed { sha256, identity })
}

/// The identity of the regular file at `path`, opened as [`open_beneath`]
/// opens it. Blocking.
pub fn identity_beneath(folders: &[PathBuf], path: &Path) -> io::Result<Identity> {
    Ok(Identity::of(&open_beneath(folders, path)?.metadata()?))
}

/// Remove the file at `path`, beneath whichever of `folders` holds it, only
/// while it is still the regular file `identity` names: its folder is opened
/// without following links, the name is looked at there without following a
/// link, and it is unlinked from that same folder.
///
/// Returns `Ok(true)` when it was removed, `Ok(false)` when it is already gone
/// (including a missing intermediate subfolder strictly below an existing root),
/// is not a regular file (symlink, directory, FIFO), or is another file now.
/// Fails closed on a missing or linked root, a linked ancestor, or a filesystem
/// error. Blocking.
pub fn remove_beneath_if_unchanged(
    folders: &[PathBuf],
    path: &Path,
    identity: &Identity,
) -> io::Result<bool> {
    let Some((dir, name)) = open_parent_beneath_if_present(folders, path)? else {
        return Ok(false);
    };
    // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated
    // string, both alive for the call; the answer is checked before use.
    let found = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if found < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(false);
        }
        return Err(error);
    }
    // SAFETY: `found` is a descriptor this call just opened and nothing
    // else owns.
    let found = std::fs::File::from(unsafe { std::os::fd::OwnedFd::from_raw_fd(found) });
    let meta = found.metadata()?;
    if !meta.file_type().is_file() || Identity::of(&meta) != *identity {
        return Ok(false);
    }
    // SAFETY: as above.
    let status = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
    if status == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Whether an entry exists at `path`, beneath whichever of `folders` holds
/// it, opening every component from `/` with `O_NOFOLLOW` and checking the
/// final name with `AT_SYMLINK_NOFOLLOW`.
///
/// Returns `Ok(true)` when the entry is present, `Ok(false)` when the entry
/// or an intermediate subfolder strictly below an existing root is absent,
/// and `Err` on a missing or linked root, a linked or non-directory
/// ancestor, a path outside `folders`, or any other filesystem error.
/// Blocking.
pub fn exists_beneath(folders: &[PathBuf], path: &Path) -> io::Result<bool> {
    let Some((dir, name)) = open_parent_beneath_if_present(folders, path)? else {
        return Ok(false);
    };

    // SAFETY: an all-zero `stat` is a valid buffer for `fstatat` to fill.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is an open directory descriptor and `name` is a
    // NUL-terminated string, both alive for the call.
    let status = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if status == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Remove the regular file at `path`, beneath whichever of `folders` holds it,
/// opening every component without following links and verifying that the entry
/// is a regular file whose byte size matches `expected_size` when known.
///
/// Returns `Ok(true)` when the file was removed, `Ok(false)` when it is already
/// gone (including a missing intermediate subfolder strictly below an existing
/// root), is not a regular file (symlink, directory, FIFO), or has a different
/// byte size. Fails closed on a missing or linked root, a linked ancestor, or
/// a filesystem error (`EACCES`, `EROFS`). Blocking.
pub fn remove_beneath_if_size(
    folders: &[PathBuf],
    path: &Path,
    expected_size: Option<u64>,
) -> io::Result<bool> {
    let Some((dir, name)) = open_parent_beneath_if_present(folders, path)? else {
        return Ok(false);
    };

    // SAFETY: an all-zero `stat` is a valid buffer for `fstatat` to fill.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is an open directory descriptor and `name` is a
    // NUL-terminated string, both alive for the call.
    let status = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if status != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(false);
        }
        return Err(error);
    }
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Ok(false);
    }
    if let Some(want) = expected_size
        && u64::try_from(stat.st_size).ok() != Some(want)
    {
        return Ok(false);
    }

    // SAFETY: `dir` is an open directory descriptor and `name` is a
    // NUL-terminated string, both alive for the call.
    let status = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
    if status == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Remove the empty folder at `path`, beneath whichever of `folders`
/// holds it, as [`remove_beneath`] removes a file. Blocking.
pub fn remove_dir_beneath(folders: &[PathBuf], path: &Path) -> io::Result<()> {
    unlink_beneath(folders, path, libc::AT_REMOVEDIR)
}

/// Remove the folder at `path`, beneath whichever of `folders` holds it, when
/// it holds nothing except regular files whose names are in `extras`.
///
/// Opens every component without following links, inspects every entry with
/// `fstatat(AT_SYMLINK_NOFOLLOW)` before unlinking anything, unlinks allowed
/// regular extras directly from the open directory descriptor, and removes the
/// folder from its parent descriptor with `AT_REMOVEDIR`.
///
/// Returns `Ok(true)` when the folder was removed or was already gone
/// (including a missing intermediate subfolder below an existing root),
/// `Ok(false)` when it stays (holds a non-extra entry, a non-regular/symlink
/// extra, or gained an entry before removal), and `Err` on a missing or linked
/// root, a linked or non-directory ancestor/target, the root itself, or any
/// other filesystem error. Blocking.
pub fn remove_dir_if_only_extras_beneath(
    folders: &[PathBuf],
    path: &Path,
    extras: &[&str],
) -> io::Result<bool> {
    let Some((parent, name)) = open_parent_beneath_if_present(folders, path)? else {
        return Ok(true);
    };
    let dir = match open_dir_nofollow(&parent, &name) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    let names = read_dir_names(&dir)?;
    for entry_name in &names {
        let allowed = extras
            .iter()
            .any(|extra| entry_name.to_bytes() == extra.as_bytes());
        if !allowed {
            return Ok(false);
        }
        // SAFETY: an all-zero `stat` is a valid buffer for `fstatat` to fill.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `dir` is an open directory descriptor and `entry_name` is a
        // NUL-terminated string, both alive for the call.
        let status = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                entry_name.as_ptr(),
                &mut stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if status != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(error);
        }
        if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Ok(false);
        }
    }
    for entry_name in &names {
        unlink_at_ignore_missing(&dir, entry_name, 0)?;
    }
    drop(dir);
    // SAFETY: `parent` is an open descriptor and `name` is a NUL-terminated
    // string, both alive for the call.
    let status = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
    if status == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(true)
    } else if matches!(error.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Maximum directory nesting depth removed by [`remove_tree_beneath`].
const MAX_REMOVE_TREE_DEPTH: usize = 64;

/// Remove the directory tree at `path`, beneath whichever of `folders`
/// holds it, opening every component without following links and never
/// touching anything outside `path`. A missing `path` or missing
/// intermediate subfolder strictly below an existing root succeeds; a
/// missing or linked root fails closed. Blocking.
pub fn remove_tree_beneath(folders: &[PathBuf], path: &Path) -> io::Result<()> {
    let Some((dir, name)) = open_parent_beneath_if_present(folders, path)? else {
        return Ok(());
    };

    let target = match open_dir_nofollow(&dir, &name) {
        Ok(target) => target,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    empty_dir(&target, 0)?;
    drop(target);
    unlink_at_ignore_missing(&dir, &name, libc::AT_REMOVEDIR)
}

/// Open the parent folder holding `path` beneath its holding root in `folders`
/// with `O_NOFOLLOW` on every component from `/`.
///
/// A missing or linked root fails closed (`Err`), as does a symlink (`ELOOP`),
/// non-directory (`ENOTDIR`), or permission error (`EACCES`) on any intermediate
/// folder. A missing intermediate subfolder strictly below an existing root
/// returns `Ok(None)`.
fn open_parent_beneath_if_present(
    folders: &[PathBuf],
    path: &Path,
) -> io::Result<Option<(OwnedFd, CString)>> {
    let refused = || io::Error::new(io::ErrorKind::InvalidInput, "not below its folder");
    let root = holder(folders, path)?;
    if !root.is_absolute() {
        return Err(refused());
    }
    let below = path.strip_prefix(root).map_err(|_| refused())?;
    let mut parts = plain_names(below).ok_or_else(refused)?;
    let name = c_name(parts.pop().ok_or_else(refused)?)?;

    // Open the holding root itself from `/` with `O_NOFOLLOW`: a missing or
    // linked root must fail closed rather than looking already cleaned.
    let dir_flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;
    let mut dir = open_at(None, c"/", dir_flags)?;
    for part in plain_names(root).ok_or_else(refused)? {
        dir = open_at(Some(&dir), &c_name(part)?, dir_flags | libc::O_NOFOLLOW)?;
    }

    // Walk intermediate subfolders strictly below `root`: if one is already
    // gone on a healthy mount, the target beneath it is gone too.
    for part in parts {
        dir = match open_at(Some(&dir), &c_name(part)?, dir_flags | libc::O_NOFOLLOW) {
            Ok(next) => next,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
    }

    Ok(Some((dir, name)))
}

fn plain_names(path: &Path) -> Option<Vec<&OsStr>> {
    path.components()
        .filter(|part| !matches!(part, Component::RootDir))
        .map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect()
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name holds a NUL byte"))
}

fn open_at(dir: Option<&OwnedFd>, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    let dir_fd = dir.map_or(libc::AT_FDCWD, OwnedFd::as_raw_fd);
    // SAFETY: `dir_fd` is an open descriptor or `AT_FDCWD`, and `name` is a
    // NUL-terminated string, both alive for the call.
    let fd = unsafe { libc::openat(dir_fd, name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was returned by a successful `openat` and nothing
    // else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_dir_nofollow(parent: &OwnedFd, name: &CStr) -> io::Result<OwnedFd> {
    open_at(
        Some(parent),
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
    )
}

fn empty_dir(dir: &OwnedFd, depth: usize) -> io::Result<()> {
    if depth > MAX_REMOVE_TREE_DEPTH {
        return Err(io::Error::other("directory tree is too deep to remove"));
    }
    let names = read_dir_names(dir)?;
    for name in names {
        // SAFETY: an all-zero `stat` is a valid buffer for `fstatat` to fill.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `dir` is an open directory descriptor and `name` is a
        // NUL-terminated string, both alive for the call.
        let status = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                &mut stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if status != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(error);
        }
        if (stat.st_mode & libc::S_IFMT) == libc::S_IFDIR {
            let child = match open_dir_nofollow(dir, &name) {
                Ok(child) => child,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            empty_dir(&child, depth + 1)?;
            drop(child);
            unlink_at_ignore_missing(dir, &name, libc::AT_REMOVEDIR)?;
        } else {
            unlink_at_ignore_missing(dir, &name, 0)?;
        }
    }
    Ok(())
}

/// Collect every entry name in `dir` (except `.` and `..`) before any
/// unlinking so directory mutations never skip entries on NFSv3 or htree.
fn read_dir_names(dir: &OwnedFd) -> io::Result<Vec<CString>> {
    // SAFETY: `dir` is an open directory descriptor alive for the call.
    let dup = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `dup` is a valid owned directory descriptor; `fdopendir`
    // takes ownership only when it returns non-null.
    let stream = unsafe { libc::fdopendir(dup) };
    let Some(stream) = NonNull::new(stream) else {
        let error = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so `dup` is still ours to close.
        drop(unsafe { OwnedFd::from_raw_fd(dup) });
        return Err(error);
    };
    struct DirStream(NonNull<libc::DIR>);
    impl Drop for DirStream {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an open directory stream closed once here.
            unsafe {
                libc::closedir(self.0.as_ptr());
            }
        }
    }
    let stream = DirStream(stream);
    let mut names = Vec::new();
    loop {
        set_errno(0);
        // SAFETY: `stream` is open; the returned entry is read before any
        // subsequent `readdir` call on the same stream.
        let entry = unsafe { libc::readdir(stream.0.as_ptr()) };
        if entry.is_null() {
            let err = get_errno();
            if err != 0 {
                return Err(io::Error::from_raw_os_error(err));
            }
            break;
        }
        // SAFETY: `readdir` returned a valid entry whose variable-length
        // `d_name` is NUL-terminated; raw pointer projection avoids forming
        // a reference across the trailing padding of `libc::dirent`.
        let name = unsafe { CStr::from_ptr((&raw const (*entry).d_name).cast::<libc::c_char>()) };
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn unlink_at_ignore_missing(parent: &OwnedFd, name: &CStr, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: `parent` is an open descriptor and `name` is a NUL-terminated
    // string, both alive for the call.
    let status = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if status == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

fn set_errno(value: libc::c_int) {
    // SAFETY: `__errno_location` returns a valid thread-local pointer to `errno`.
    unsafe {
        *libc::__errno_location() = value;
    }
}

fn get_errno() -> libc::c_int {
    // SAFETY: `__errno_location` returns a valid thread-local pointer to `errno`.
    unsafe { *libc::__errno_location() }
}

fn unlink_beneath(folders: &[PathBuf], path: &Path, flags: libc::c_int) -> io::Result<()> {
    let (dir, name) = beneath::parent_beneath(holder(folders, path)?, path, RootLinks::Refuse)?;
    // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated
    // string, both alive for the call.
    let status = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The one of `folders` that `path` lies below.
fn holder<'f>(folders: &'f [PathBuf], path: &Path) -> io::Result<&'f Path> {
    folders
        .iter()
        .find(|folder| path.strip_prefix(folder).is_ok())
        .map(PathBuf::as_path)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "path is not below a downloads folder",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_paths_inside_the_mount_without_a_link_are_kept() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("confine").expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let lookalike = scratch.join("downloads-other");
        let outside = scratch.join("elsewhere");
        for dir in [&mount.join("job"), &lookalike, &outside] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        std::fs::write(mount.join("job/01.flac"), b"x").expect("file");
        std::fs::write(outside.join("secret.flac"), b"x").expect("file");
        std::fs::write(lookalike.join("01.flac"), b"x").expect("file");
        std::os::unix::fs::symlink(&outside, mount.join("linked-dir")).expect("link");
        std::os::unix::fs::symlink(outside.join("secret.flac"), mount.join("linked.flac"))
            .expect("link");
        std::os::unix::fs::symlink(mount.join("job"), mount.join("inner-link")).expect("link");
        let alias = scratch.join("alias");
        std::os::unix::fs::symlink(&mount, &alias).expect("link");
        let mounts = vec![DownloadsFolder::new(alias.clone())];
        let check = |path: PathBuf| match place(&path, &mounts) {
            Place::Inside(resolved) => Some(resolved),
            Place::Outside => None,
            Place::Unknown => panic!("the mount resolves"),
        };

        let file = mount.join("job/01.flac");
        assert_eq!(check(file.clone()), Some(file.clone()));
        assert_eq!(check(alias.join("job/01.flac")), Some(file.clone()));
        assert_eq!(check(mount.join("job/")), Some(mount.join("job")));
        assert_eq!(check(mount.join("job/../job/./01.flac")), Some(file));
        assert_eq!(
            check(mount.join("job/not-yet.flac")),
            Some(mount.join("job/not-yet.flac"))
        );

        assert_eq!(check(outside.join("secret.flac")), None, "elsewhere");
        assert_eq!(check(mount.join("../elsewhere/secret.flac")), None, "..");
        assert_eq!(check(mount.join("job/../../elsewhere")), None, "..");
        assert_eq!(check(lookalike.join("01.flac")), None, "name prefix");
        assert_eq!(check(mount.join("linked.flac")), None, "top-level link");
        assert_eq!(check(mount.join("linked-dir")), None, "linked folder");
        assert_eq!(
            check(mount.join("linked-dir/secret.flac")),
            None,
            "linked parent"
        );
        assert_eq!(
            check(mount.join("inner-link/01.flac")),
            None,
            "a link is never followed, even to somewhere inside"
        );
        assert_eq!(check(PathBuf::from("job/01.flac")), None, "relative");
        assert_eq!(place(&mount.join("job/01.flac"), &[]), Place::Outside);
        assert_eq!(
            place(&outside.join("secret.flac"), &[scratch.join("gone").into()]),
            Place::Unknown,
            "a folder that does not resolve says nothing about the path"
        );
        assert_eq!(
            place(
                &outside.join("secret.flac"),
                &[scratch.join("gone").into(), alias.into()]
            ),
            Place::Unknown
        );
    }

    #[cfg(unix)]
    #[test]
    fn remove_tree_beneath_removes_nested_tree_and_is_idempotent() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("confine-tree").expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let category = mount.join("music");
        let job = category.join("droppedneedle-job");
        let sibling = category.join("other-album");
        std::fs::create_dir_all(job.join("disc1/extra")).expect("job tree");
        std::fs::create_dir_all(&sibling).expect("sibling");
        std::fs::write(job.join("cover.jpg"), b"jpg").expect("cover");
        std::fs::write(job.join("album.nfo"), b"nfo").expect("nfo");
        std::fs::write(job.join("disc1/01.flac"), b"flac").expect("track");
        std::fs::write(job.join("disc1/extra/notes.log"), b"log").expect("log");
        std::fs::write(sibling.join("keep.flac"), b"keep").expect("sibling file");

        remove_tree_beneath(std::slice::from_ref(&mount), &job).expect("removes nested tree");
        assert!(!job.exists(), "job folder removed");
        assert!(category.is_dir(), "category folder untouched");
        assert!(sibling.join("keep.flac").is_file(), "sibling untouched");

        remove_tree_beneath(&[mount], &job).expect("missing tree is idempotent");
    }

    #[cfg(unix)]
    #[test]
    fn remove_tree_beneath_unlinks_inner_symlinks_without_following() {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("confine-inner-link")
            .expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let outside = scratch.join("outside");
        let job = mount.join("droppedneedle-job");
        std::fs::create_dir_all(job.join("sub")).expect("job");
        std::fs::create_dir_all(outside.join("dir")).expect("outside");
        std::fs::write(outside.join("secret.txt"), b"secret").expect("secret");
        std::fs::write(outside.join("dir/keep.txt"), b"keep").expect("keep");
        std::fs::write(job.join("sub/file.txt"), b"inner").expect("inner");
        std::os::unix::fs::symlink(outside.join("secret.txt"), job.join("file-link"))
            .expect("file link");
        std::os::unix::fs::symlink(outside.join("dir"), job.join("dir-link")).expect("dir link");
        std::os::unix::fs::symlink(scratch.join("does-not-exist"), job.join("dangling"))
            .expect("dangling link");

        remove_tree_beneath(&[mount], &job).expect("removes job with symlinks");
        assert!(!job.exists(), "job folder removed");
        assert!(
            outside.join("secret.txt").is_file(),
            "outside file untouched"
        );
        assert!(
            outside.join("dir/keep.txt").is_file(),
            "outside directory untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remove_tree_beneath_refuses_symlinks_files_root_and_escapes() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("confine-refuse").expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let outside = scratch.join("outside");
        std::fs::create_dir_all(mount.join("real")).expect("real");
        std::fs::create_dir_all(outside.join("victim")).expect("victim");
        std::fs::write(mount.join("real/keep.txt"), b"real").expect("real file");
        std::fs::write(mount.join("plain.txt"), b"plain").expect("plain file");
        std::fs::write(outside.join("victim/keep.txt"), b"victim").expect("victim file");
        std::os::unix::fs::symlink(outside.join("victim"), mount.join("linked-job"))
            .expect("linked job");
        std::os::unix::fs::symlink(&outside, mount.join("linked-cat")).expect("linked cat");

        let err = remove_tree_beneath(std::slice::from_ref(&mount), &mount.join("linked-job"))
            .expect_err("symlink target refused");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got: {err:?}"
        );
        assert!(outside.join("victim/keep.txt").is_file());
        assert!(mount.join("linked-job").symlink_metadata().is_ok());

        let err = remove_tree_beneath(
            std::slice::from_ref(&mount),
            &mount.join("linked-cat/victim"),
        )
        .expect_err("symlink ancestor refused");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got: {err:?}"
        );
        assert!(outside.join("victim/keep.txt").is_file());

        let err = remove_tree_beneath(std::slice::from_ref(&mount), &mount.join("plain.txt"))
            .expect_err("non-directory refused");
        assert_eq!(err.raw_os_error(), Some(libc::ENOTDIR));
        assert!(mount.join("plain.txt").is_file());

        let err = remove_tree_beneath(std::slice::from_ref(&mount), &mount)
            .expect_err("mount root itself refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(mount.join("real/keep.txt").is_file());

        let err = remove_tree_beneath(std::slice::from_ref(&mount), &mount.join("real/../real"))
            .expect_err("parent traversal refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(mount.join("real/keep.txt").is_file());

        let err = remove_tree_beneath(&[mount], &outside.join("victim"))
            .expect_err("outside path refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(outside.join("victim/keep.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn remove_tree_beneath_missing_intermediate_ok_but_missing_root_fails() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("confine-missing-intermediate")
                .expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        std::fs::create_dir_all(&mount).expect("mount");

        // Missing intermediate category subfolder below an existing mount root succeeds.
        remove_tree_beneath(
            std::slice::from_ref(&mount),
            &mount.join("missing-category/droppedneedle-job"),
        )
        .expect("missing intermediate subfolder below mount root is idempotent");

        // Missing mount root itself fails closed with NotFound.
        let missing_mount = scratch.join("missing-mount");
        let err = remove_tree_beneath(
            std::slice::from_ref(&missing_mount),
            &missing_mount.join("music/droppedneedle-job"),
        )
        .expect_err("missing mount root must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn remove_beneath_if_size_deletes_matching_and_skips_mismatch() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("confine-size").expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let album = mount.join("Album");
        std::fs::create_dir_all(&album).expect("album");

        let exact = album.join("01.flac");
        let unknown = album.join("cover.jpg");
        let mismatched = album.join("02.flac");
        std::fs::write(&exact, b"123456").expect("exact");
        std::fs::write(&unknown, b"img").expect("unknown");
        std::fs::write(&mismatched, b"short").expect("mismatched");

        assert!(
            remove_beneath_if_size(std::slice::from_ref(&mount), &exact, Some(6))
                .expect("matching size removes"),
            "matching size returns true"
        );
        assert!(!exact.exists(), "matching file removed");

        assert!(
            remove_beneath_if_size(std::slice::from_ref(&mount), &unknown, None)
                .expect("unknown size removes"),
            "unknown size returns true"
        );
        assert!(!unknown.exists(), "unknown-size file removed");

        assert!(
            !remove_beneath_if_size(&[mount], &mismatched, Some(999))
                .expect("mismatched size returns Ok(false)"),
            "mismatched size returns false"
        );
        assert!(mismatched.is_file(), "mismatched file untouched");
    }

    #[cfg(unix)]
    #[test]
    fn remove_beneath_if_size_refuses_symlinks_directories_and_escapes() {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("confine-size-refuse")
            .expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let outside = scratch.join("outside");
        std::fs::create_dir_all(mount.join("subdir")).expect("subdir");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(outside.join("secret.flac"), b"secret").expect("secret");
        std::fs::write(mount.join("subdir/real.flac"), b"inside").expect("inside");
        std::os::unix::fs::symlink(outside.join("secret.flac"), mount.join("link-out.flac"))
            .expect("out link");
        std::os::unix::fs::symlink(mount.join("subdir/real.flac"), mount.join("link-in.flac"))
            .expect("in link");
        std::os::unix::fs::symlink(&outside, mount.join("linked-dir")).expect("linked dir");

        assert!(
            !remove_beneath_if_size(
                std::slice::from_ref(&mount),
                &mount.join("link-out.flac"),
                Some(6)
            )
            .expect("symlink returns Ok(false)"),
            "symlink to outside is not removed"
        );
        assert!(
            !remove_beneath_if_size(
                std::slice::from_ref(&mount),
                &mount.join("link-out.flac"),
                None
            )
            .expect("symlink with None size returns Ok(false)"),
            "symlink with unknown size is not removed"
        );
        assert!(mount.join("link-out.flac").symlink_metadata().is_ok());
        assert!(outside.join("secret.flac").is_file());

        assert!(
            !remove_beneath_if_size(
                std::slice::from_ref(&mount),
                &mount.join("link-in.flac"),
                Some(6)
            )
            .expect("inside symlink returns Ok(false)"),
            "symlink to inside is not removed"
        );
        assert!(mount.join("subdir/real.flac").is_file());

        assert!(
            !remove_beneath_if_size(std::slice::from_ref(&mount), &mount.join("subdir"), None)
                .expect("directory returns Ok(false)"),
            "directory is not removed"
        );
        assert!(mount.join("subdir").is_dir());

        let err = remove_beneath_if_size(
            std::slice::from_ref(&mount),
            &mount.join("linked-dir/secret.flac"),
            None,
        )
        .expect_err("linked ancestor fails closed");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got: {err:?}"
        );
        assert!(outside.join("secret.flac").is_file());

        let err = remove_beneath_if_size(std::slice::from_ref(&mount), &mount, None)
            .expect_err("mount root itself refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let err = remove_beneath_if_size(
            std::slice::from_ref(&mount),
            &mount.join("subdir/../subdir/real.flac"),
            None,
        )
        .expect_err("parent traversal refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let err = remove_beneath_if_size(&[mount], &outside.join("secret.flac"), None)
            .expect_err("outside path refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn remove_beneath_if_size_missing_vs_missing_root_and_permission_error() {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("confine-size-faults")
            .expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let album = mount.join("Album");
        std::fs::create_dir_all(&album).expect("album");

        // Missing file and missing intermediate folder below an existing root are idempotent.
        assert!(
            !remove_beneath_if_size(
                std::slice::from_ref(&mount),
                &album.join("gone.flac"),
                Some(10)
            )
            .expect("missing file is Ok(false)")
        );
        assert!(
            !remove_beneath_if_size(
                std::slice::from_ref(&mount),
                &mount.join("gone-album/01.flac"),
                Some(10),
            )
            .expect("missing intermediate folder is Ok(false)")
        );

        // Missing mount root fails closed.
        let missing_mount = scratch.join("missing-mount");
        let err = remove_beneath_if_size(
            std::slice::from_ref(&missing_mount),
            &missing_mount.join("Album/01.flac"),
            Some(10),
        )
        .expect_err("missing mount root must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        // Linked mount root fails closed.
        let linked_mount = scratch.join("linked-mount");
        std::os::unix::fs::symlink(&mount, &linked_mount).expect("linked mount");
        let err = remove_beneath_if_size(
            std::slice::from_ref(&linked_mount),
            &linked_mount.join("Album/01.flac"),
            Some(10),
        )
        .expect_err("linked mount root must fail closed");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got: {err:?}"
        );

        // Read-only parent directory fails closed with permission error.
        let ro_file = album.join("locked.flac");
        std::fs::write(&ro_file, b"locked").expect("locked file");
        let _guard = RestoreMode(album.clone());
        std::fs::set_permissions(&album, std::fs::Permissions::from_mode(0o555))
            .expect("chmod 555");
        let err = remove_beneath_if_size(&[mount], &ro_file, Some(6))
            .expect_err("read-only folder must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        drop(_guard);
        assert!(ro_file.is_file(), "locked file stays");
    }

    #[cfg(unix)]
    #[test]
    fn exists_beneath_checks_presence_without_following_links() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("confine-exists").expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let album = mount.join("Album");
        let outside = scratch.join("outside");
        std::fs::create_dir_all(&album).expect("album");
        std::fs::create_dir_all(&outside).expect("outside");

        let present = album.join("01.flac");
        std::fs::write(&present, b"flac").expect("present");
        std::fs::write(outside.join("secret.flac"), b"secret").expect("secret");
        std::os::unix::fs::symlink(&outside, mount.join("linked-dir")).expect("linked dir");

        assert!(
            exists_beneath(std::slice::from_ref(&mount), &present)
                .expect("present file returns Ok(true)")
        );
        assert!(
            !exists_beneath(std::slice::from_ref(&mount), &album.join("missing.flac"))
                .expect("missing file returns Ok(false)")
        );
        assert!(
            !exists_beneath(
                std::slice::from_ref(&mount),
                &mount.join("missing-album/01.flac"),
            )
            .expect("missing subfolder returns Ok(false)")
        );

        let err = exists_beneath(
            std::slice::from_ref(&mount),
            &mount.join("linked-dir/secret.flac"),
        )
        .expect_err("symlinked ancestor to existing file must fail closed");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got: {err:?}"
        );

        let err = exists_beneath(
            std::slice::from_ref(&mount),
            &mount.join("linked-dir/absent.flac"),
        )
        .expect_err("symlinked ancestor to absent file must fail closed");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got: {err:?}"
        );

        let missing_mount = scratch.join("missing-mount");
        let err = exists_beneath(
            std::slice::from_ref(&missing_mount),
            &missing_mount.join("Album/01.flac"),
        )
        .expect_err("missing mount root must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let linked_mount = scratch.join("linked-mount");
        std::os::unix::fs::symlink(&mount, &linked_mount).expect("linked mount");
        let err = exists_beneath(
            std::slice::from_ref(&linked_mount),
            &linked_mount.join("Album/01.flac"),
        )
        .expect_err("linked mount root must fail closed");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got: {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remove_beneath_if_unchanged_missing_vs_missing_root_and_non_regular() {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("confine-unchanged")
            .expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let album = mount.join("Album");
        let outside = scratch.join("outside");
        std::fs::create_dir_all(&album).expect("album");
        std::fs::create_dir_all(&outside).expect("outside");

        let track = album.join("01.flac");
        std::fs::write(&track, b"track-bytes").expect("track");
        let id = identity_beneath(std::slice::from_ref(&mount), &track).expect("identity");

        // Missing file and missing intermediate folder below an existing mount
        // root return Ok(false).
        assert!(
            !remove_beneath_if_unchanged(
                std::slice::from_ref(&mount),
                &album.join("gone.flac"),
                &id,
            )
            .expect("missing file below existing root is Ok(false)")
        );
        assert!(
            !remove_beneath_if_unchanged(
                std::slice::from_ref(&mount),
                &mount.join("gone-album/01.flac"),
                &id,
            )
            .expect("missing subfolder below existing root is Ok(false)")
        );

        // Missing mount root itself fails closed with NotFound.
        let missing_mount = scratch.join("missing-mount");
        let err = remove_beneath_if_unchanged(
            std::slice::from_ref(&missing_mount),
            &missing_mount.join("Album/01.flac"),
            &id,
        )
        .expect_err("missing mount root must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        // Non-regular entry (symlink or directory) is refused even if stamped.
        let link = album.join("link.flac");
        std::os::unix::fs::symlink(outside.join("secret.flac"), &link).expect("link");
        let link_id = Identity::of(&std::fs::symlink_metadata(&link).expect("link meta"));
        assert!(
            !remove_beneath_if_unchanged(std::slice::from_ref(&mount), &link, &link_id)
                .expect("symlink returns Ok(false)"),
            "symlink must not be removed"
        );
        assert!(link.symlink_metadata().is_ok(), "symlink stays");

        let sub = album.join("sub");
        std::fs::create_dir(&sub).expect("sub");
        let sub_id = Identity::of(&std::fs::symlink_metadata(&sub).expect("sub meta"));
        assert!(
            !remove_beneath_if_unchanged(std::slice::from_ref(&mount), &sub, &sub_id)
                .expect("directory returns Ok(false)"),
            "directory must not be removed"
        );
        assert!(sub.is_dir(), "directory stays");

        // Matching regular file is removed.
        assert!(
            remove_beneath_if_unchanged(std::slice::from_ref(&mount), &track, &id)
                .expect("matching file removes")
        );
        assert!(!track.exists(), "matching file removed");
    }

    #[cfg(unix)]
    #[test]
    fn remove_dir_if_only_extras_beneath_refuses_symlinks_non_extras_and_root() {
        let extras = ["cover.jpg", "cover.png", "errors.txt"];
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("confine-extras").expect("scratch");
        let scratch = scratch.path().canonicalize().expect("scratch path");
        let mount = scratch.join("downloads");
        let outside = scratch.join("outside");
        std::fs::create_dir_all(&mount).expect("mount");
        std::fs::create_dir_all(outside.join("victim")).expect("victim");
        std::fs::write(outside.join("secret.jpg"), b"secret").expect("secret");
        std::fs::write(outside.join("victim/cover.jpg"), b"victim").expect("victim cover");

        // Extras-only folder is removed.
        let clean = mount.join("Clean Album");
        std::fs::create_dir_all(&clean).expect("clean");
        std::fs::write(clean.join("cover.jpg"), b"jpg").expect("cover");
        std::fs::write(clean.join("errors.txt"), b"err").expect("errors");
        assert!(
            remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &clean, &extras)
                .expect("extras-only removed")
        );
        assert!(!clean.exists(), "extras-only folder removed");

        // Already-missing folder and missing intermediate below existing root return Ok(true).
        assert!(
            remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &clean, &extras)
                .expect("missing folder is Ok(true)")
        );
        assert!(
            remove_dir_if_only_extras_beneath(
                std::slice::from_ref(&mount),
                &mount.join("missing-artist/Album"),
                &extras,
            )
            .expect("missing intermediate is Ok(true)")
        );

        // Non-extra file keeps both itself and cover.jpg intact.
        let mixed = mount.join("Mixed Album");
        std::fs::create_dir_all(&mixed).expect("mixed");
        std::fs::write(mixed.join("cover.jpg"), b"jpg").expect("cover");
        std::fs::write(mixed.join("notes.txt"), b"notes").expect("notes");
        assert!(
            !remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &mixed, &extras)
                .expect("mixed folder returns Ok(false)")
        );
        assert!(mixed.join("cover.jpg").is_file(), "cover.jpg stays");
        assert!(mixed.join("notes.txt").is_file(), "notes.txt stays");

        // Symlinked extra is refused and untouched.
        let linked_extra = mount.join("Linked Extra");
        std::fs::create_dir_all(&linked_extra).expect("linked extra");
        std::os::unix::fs::symlink(outside.join("secret.jpg"), linked_extra.join("cover.jpg"))
            .expect("extra symlink");
        assert!(
            !remove_dir_if_only_extras_beneath(
                std::slice::from_ref(&mount),
                &linked_extra,
                &extras,
            )
            .expect("symlinked extra returns Ok(false)")
        );
        assert!(linked_extra.join("cover.jpg").symlink_metadata().is_ok());
        assert!(outside.join("secret.jpg").is_file());

        // Directory named like an extra is refused.
        let dir_extra = mount.join("Dir Extra");
        std::fs::create_dir_all(dir_extra.join("cover.jpg")).expect("dir extra");
        assert!(
            !remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &dir_extra, &extras)
                .expect("directory extra returns Ok(false)")
        );
        assert!(dir_extra.join("cover.jpg").is_dir());

        // Symlinked target folder fails closed.
        let linked_dir = mount.join("Linked Album");
        std::os::unix::fs::symlink(outside.join("victim"), &linked_dir).expect("linked album");
        let err =
            remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &linked_dir, &extras)
                .expect_err("symlinked dir fails closed");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got {err:?}"
        );
        assert!(outside.join("victim/cover.jpg").is_file());

        // Symlinked ancestor folder fails closed.
        let linked_parent = mount.join("Linked Artist");
        std::os::unix::fs::symlink(&outside, &linked_parent).expect("linked artist");
        let err = remove_dir_if_only_extras_beneath(
            std::slice::from_ref(&mount),
            &linked_parent.join("victim"),
            &extras,
        )
        .expect_err("symlinked ancestor fails closed");
        assert!(
            beneath::met_a_link(&err),
            "expected link error, got {err:?}"
        );
        assert!(outside.join("victim/cover.jpg").is_file());

        // Mount root itself is refused.
        let err = remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &mount, &extras)
            .expect_err("mount root refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Missing mount root fails closed.
        let missing_mount = scratch.join("missing-mount");
        let err = remove_dir_if_only_extras_beneath(
            std::slice::from_ref(&missing_mount),
            &missing_mount.join("Album"),
            &extras,
        )
        .expect_err("missing mount root fails closed");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
