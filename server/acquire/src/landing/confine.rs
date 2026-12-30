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
#[path = "confine_tests.rs"]
mod tests;
