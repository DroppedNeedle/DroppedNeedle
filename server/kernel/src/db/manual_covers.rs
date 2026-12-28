//! The folder of manually chosen album covers beside the database.
//!
//! Curator-picked and uploaded covers live here rather than inside music
//! folders or as SQLite blobs, each file named by the SHA-256 of its bytes:
//! `manual-covers/<first two hex digits>/<64 hex digits>`. The storage
//! layout, atomic temp-file write, fsync discipline, and OS file locking
//! reuse [`UndoDir`] directly so writers, artwork readers, orphan sweeps,
//! and database backups share one confined protocol.
//!
//! Reads validate the exact `<2 hex>/<64 hex>` locator shape and open the
//! file through [`open_file_beneath`] with `O_NOFOLLOW` on every component
//! beneath `manual-covers/`.

use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

use super::undo_dir::{Copied, Hold, ShardEntries, Stored, UndoDir, is_blob_name};
use crate::beneath::{RootLinks, open_file_beneath};

/// The folder's name beside the database file.
pub const MANUAL_COVERS_DIR_NAME: &str = "manual-covers";

/// The manual-covers folder that belongs to the database at `db_path`.
pub fn beside(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(MANUAL_COVERS_DIR_NAME)
}

/// Format the relative locator `<hash[0..2]>/<sha256>` for a validated
/// 64-character lowercase hex SHA-256 digest.
#[must_use]
pub fn locator_for_hash(sha256: &str) -> Option<String> {
    is_blob_name(sha256).then(|| format!("{}/{sha256}", &sha256[..2]))
}

/// Validate a manual-cover `source_locator` (`<2 hex>/<64 hex>` with
/// matching shard prefix) and return the 64-char SHA-256 digest.
#[must_use]
pub fn parse_locator(locator: &str) -> Option<&str> {
    let (shard, sha256) = locator.split_once('/')?;
    if shard.len() != 2 || sha256.contains('/') || !is_blob_name(sha256) {
        return None;
    }
    (shard == &sha256[..2]).then_some(sha256)
}

/// One manual-covers folder (the live store, a backup pool, or restore staging).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualCoversDir {
    inner: UndoDir,
}

impl ManualCoversDir {
    /// The folder at `root`. Nothing is created until the first hold.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            inner: UndoDir::new(root),
        }
    }

    /// The folder's path.
    pub fn path(&self) -> &Path {
        self.inner.path()
    }

    /// Wait for the shared lock: puts and backups.
    pub fn hold_shared(&self) -> io::Result<Hold> {
        self.inner.hold_shared()
    }

    /// Wait for the exclusive lock: pool cleanup.
    pub fn hold_exclusive(&self) -> io::Result<Hold> {
        self.inner.hold_exclusive()
    }

    /// The exclusive lock if nobody holds the folder now, else `None`.
    pub fn try_hold_exclusive(&self) -> io::Result<Option<Hold>> {
        self.inner.try_hold_exclusive()
    }

    /// Store `bytes` under their SHA-256 and return `(locator, sha256)`.
    pub fn put(&self, hold: &Hold, bytes: &[u8]) -> io::Result<(String, String)> {
        let sha256 = self.inner.put(hold, bytes)?;
        let locator = format!("{}/{sha256}", &sha256[..2]);
        Ok((locator, sha256))
    }

    /// Where `sha256` lives, or `None` for a name that is not a hash.
    pub fn file_path(&self, sha256: &str) -> Option<PathBuf> {
        self.inner.file_path(sha256)
    }

    /// Open a manual cover by validated `<shard>/<sha256>` locator strictly
    /// beneath this folder, refusing symlinks and non-regular files beneath it.
    pub fn open_beneath(&self, locator: &str) -> io::Result<File> {
        let _sha256 = parse_locator(locator).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid manual cover locator")
        })?;
        // Canonicalize the server-owned root when possible so `RootLinks::Refuse`
        // succeeds even if a host/container data directory sits behind a symlinked
        // ancestor mount; every component beneath `manual-covers/` still enforces
        // `O_NOFOLLOW` and regular-file checks.
        let (root, links) = match std::fs::canonicalize(self.path()) {
            Ok(canon) => (canon, RootLinks::Refuse),
            Err(_) => (self.path().to_path_buf(), RootLinks::Follow),
        };
        open_file_beneath(&root, &root.join(locator), links)
    }

    /// Read `sha256`, checked against its name.
    pub fn read(&self, sha256: &str) -> io::Result<Stored> {
        self.inner.read(sha256)
    }

    /// True when a file by that name is there (its bytes are not read).
    pub fn contains(&self, sha256: &str) -> bool {
        self.inner.contains(sha256)
    }

    /// Size of the file under `sha256`, when there is one.
    pub fn size_of(&self, sha256: &str) -> Option<u64> {
        self.inner.size_of(sha256)
    }

    /// Copy `sha256` from this folder into `dest`, checked on the way.
    pub fn copy_to(
        &self,
        dest: &ManualCoversDir,
        dest_hold: &Hold,
        sha256: &str,
    ) -> io::Result<Copied> {
        self.inner.copy_to(&dest.inner, dest_hold, sha256)
    }

    /// Remove the file under `sha256` and sync its folder. Callers hold
    /// the folder exclusively.
    pub fn remove(&self, hold: &Hold, sha256: &str) -> io::Result<bool> {
        self.inner.remove(hold, sha256)
    }

    /// Remove a file left mid-write. Callers hold the folder exclusively.
    pub fn remove_temp(&self, hold: &Hold, path: &Path) -> io::Result<()> {
        self.inner.remove_temp(hold, path)
    }

    /// The blobs and leftover temporary files in one shard folder.
    pub fn shard(&self, shard: &str) -> io::Result<ShardEntries> {
        self.inner.shard(shard)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;

    #[test]
    fn parse_locator_enforces_exact_shard_and_hash() {
        let valid_hash = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
        let valid = format!("a1/{valid_hash}");
        assert_eq!(parse_locator(&valid), Some(valid_hash));
        assert_eq!(locator_for_hash(valid_hash), Some(valid));

        for bad in [
            "",
            valid_hash,
            &format!("ff/{valid_hash}"),
            &format!("a1/{valid_hash}.jpg"),
            &format!("a1/{valid_hash}/extra"),
            &format!("../a1/{valid_hash}"),
            &format!("a1\\{valid_hash}"),
            &format!("A1/{valid_hash}"),
            "a1/not-a-hash",
        ] {
            assert_eq!(parse_locator(bad), None, "{bad:?} must be rejected");
        }
    }

    #[test]
    fn put_and_open_beneath_refuses_symlinks_below_root() {
        let scratch = crate::test_support::ScratchDir::new("manual-covers").expect("scratch");
        let dir = ManualCoversDir::new(scratch.join(MANUAL_COVERS_DIR_NAME));
        let hold = dir.hold_shared().expect("hold");
        let (locator, sha256) = dir.put(&hold, b"cover-bytes").expect("put");
        assert_eq!(locator, format!("{}/{sha256}", &sha256[..2]));
        drop(hold);

        let mut bytes = Vec::new();
        dir.open_beneath(&locator)
            .expect("open regular")
            .read_to_end(&mut bytes)
            .expect("read");
        assert_eq!(bytes, b"cover-bytes");

        // Replace blob with a symlink to an outside file: must be refused.
        let outside = scratch.join("secret.bin");
        std::fs::write(&outside, b"secret").expect("outside");
        let blob_path = dir.file_path(&sha256).expect("path");
        std::fs::remove_file(&blob_path).expect("remove");
        std::os::unix::fs::symlink(&outside, &blob_path).expect("symlink");
        assert!(
            dir.open_beneath(&locator).is_err(),
            "symlinked blob must be refused"
        );
    }
}
