//! Advisory locks on a data folder: the server and the offline tool, and
//! two servers.
//!
//! The server holds a shared lock on `<db>.lock` for as long as it runs.
//! The offline import and restore take the same lock exclusively before
//! they touch the database and keep it for the whole run, so they refuse a
//! live server (even an idle one) and a server refuses to start mid-run.
//! The server also holds an exclusive lock on `<db>.server.lock`, so a
//! second server on the same folder refuses to start. A server started on
//! v2 data holds only that one while it waits for its upgrade, so the
//! upgrade it runs as a child process can take the exclusive lock; it takes
//! the shared lock once the upgrade is done, before the normal app opens
//! the database. The locks are OS file locks: they go away with the
//! process, so a crash never leaves a stale lock behind.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Why the lock could not be taken.
#[derive(Debug, Error)]
pub enum DataLockError {
    /// Another process holds the lock in a conflicting mode.
    #[error("{} is held by another process (a running server or an offline import)", .path.display())]
    Held {
        /// The lock file.
        path: PathBuf,
    },
    /// The lock file cannot be opened or locked.
    #[error("cannot lock {}: {reason}", .path.display())]
    Io {
        /// The lock file.
        path: PathBuf,
        /// OS reason.
        reason: String,
    },
}

/// A held lock; released on drop.
#[derive(Debug)]
pub struct DataLock {
    _files: Vec<File>,
    path: PathBuf,
}

impl DataLock {
    /// Take the server's shared lock next to `db_path`. Several server
    /// handles in one process may hold it at once.
    pub fn shared(db_path: &Path) -> Result<Self, DataLockError> {
        Self::take(lock_path(db_path), false)
    }

    /// Take the offline tool's exclusive lock next to `db_path`.
    pub fn exclusive(db_path: &Path) -> Result<Self, DataLockError> {
        Self::take(lock_path(db_path), true)
    }

    /// Take a server's locks next to `db_path`: the exclusive server lock,
    /// which refuses a second server, then the shared lock, which refuses
    /// the offline tool. Both are held until the value drops.
    pub fn server(db_path: &Path) -> Result<Self, DataLockError> {
        Self::server_only(db_path)?.with_shared(db_path)
    }

    /// Take the exclusive server lock next to `db_path` alone. It refuses a
    /// second server and leaves the offline tool free to run.
    pub fn server_only(db_path: &Path) -> Result<Self, DataLockError> {
        Self::take(server_lock_path(db_path), true)
    }

    /// These locks and the shared lock next to `db_path`. On a refusal the
    /// locks already held are let go.
    pub fn with_shared(self, db_path: &Path) -> Result<Self, DataLockError> {
        Ok(self.joined(Self::shared(db_path)?))
    }

    /// These locks and `other`'s, held as one.
    #[must_use]
    pub fn joined(mut self, other: Self) -> Self {
        self._files.extend(other._files);
        self
    }

    /// The path of the first lock taken.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn take(path: PathBuf, exclusive: bool) -> Result<Self, DataLockError> {
        let io = |error: std::io::Error| DataLockError::Io {
            path: path.clone(),
            reason: error.to_string(),
        };
        if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(io)?;
        let taken = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match taken {
            Ok(()) => Ok(Self {
                _files: vec![file],
                path,
            }),
            Err(TryLockError::WouldBlock) => Err(DataLockError::Held { path }),
            Err(TryLockError::Error(error)) => Err(io(error)),
        }
    }
}

/// File name of the lock beside a database named `db_name`.
#[must_use]
pub fn lock_file_name(db_name: &str) -> String {
    format!("{db_name}.lock")
}

/// File name of the server's lock beside a database named `db_name`.
#[must_use]
pub fn server_lock_file_name(db_name: &str) -> String {
    format!("{db_name}.server.lock")
}

/// `<db>.lock` beside the database file.
#[must_use]
pub fn lock_path(db_path: &Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// `<db>.server.lock` beside the database file.
#[must_use]
pub fn server_lock_path(db_path: &Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_owned();
    name.push(".server.lock");
    PathBuf::from(name)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    /// Lock file descriptors carry `FD_CLOEXEC` so a child process spawned
    /// concurrently never inherits the flock past `exec`.
    #[test]
    fn lock_files_set_cloexec() {
        let dir = crate::test_support::ScratchDir::new("datalock-cloexec").expect("scratch dir");
        let lock = DataLock::server(&dir.path().join("library.db")).expect("server locks");
        assert_eq!(lock._files.len(), 2);
        for file in &lock._files {
            // SAFETY: `file` is an open descriptor owned by `lock`; `F_GETFD` only reads flags.
            let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
            assert!(flags >= 0, "fcntl(F_GETFD) failed");
            assert_ne!(flags & libc::FD_CLOEXEC, 0, "lock fd must have FD_CLOEXEC");
        }
    }
}
