//! Seam implementations between the library modules.
//!
//! Each adapter is narrow by design: it translates at a module boundary
//! and owns no domain logic.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::publish::PublishError;
use super::publish::planner::{DeviceSpace, SpaceProbe};
use super::scan::seams::{ScannedTags, TagReadError, TagReader};
use super::tags::TrackFile;

// ---------------------------------------------------------------------------
// Scan -> tags: read-only tag access over the tags module.
// ---------------------------------------------------------------------------

/// Read-only tag reader over [`crate::tags`]. Never writes:
/// tags and stream properties come from the container headers (no audio
/// decode), and every failure maps onto the scan seam's two errors. A
/// parser panic on a malformed file is caught and reads as a fatal tag
/// failure for that file instead of taking the scan worker down.
pub struct LoftyTagReader;

impl TagReader for LoftyTagReader {
    fn read_tags(&self, file: TrackFile<'_>) -> Result<ScannedTags, TagReadError> {
        let path = file.path();
        let format = super::tags::format_for_path(path).map_err(|_| TagReadError::Fatal)?;
        let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::tags::read::read_scan_metadata(file, format)
        }));
        match read {
            Ok(Ok((tag, header))) => Ok(ScannedTags { tag, header }),
            Ok(Err(error)) => Err(map_tag_read_error(error)),
            Err(_) => {
                tracing::error!(path = %path.display(), "tag parser panicked; file skipped");
                Err(TagReadError::Fatal)
            }
        }
    }

    /// Reads only the first MPEG frame of an MP3, never its tags; every
    /// other format is measured.
    fn length_measured(&self, file: TrackFile<'_>) -> Result<bool, TagReadError> {
        let format = super::tags::format_for_path(file.path()).map_err(|_| TagReadError::Fatal)?;
        if format != super::tags::AudioFormat::Mp3 {
            return Ok(true);
        }
        super::tags::mpeg_length::length_measured(file).map_err(|_| TagReadError::Deferred)
    }
}

/// Map a tag failure onto the scan seam. I/O races (a file vanishing
/// mid-read, contended disk) defer with re-offer; unrecognized and
/// unparseable files are fatal for this file.
fn map_tag_read_error(error: super::tags::TagsError) -> TagReadError {
    match error {
        super::tags::TagsError::Io { .. } => TagReadError::Deferred,
        _ => TagReadError::Fatal,
    }
}

// ---------------------------------------------------------------------------
// Publish -> filesystem: free-space probe over statvfs.
// ---------------------------------------------------------------------------

/// Free-space probe over `statvfs` on each root directory, recycle bin target,
/// and undo directory. The root lookup re-reads the shared registry every
/// call, never a captured snapshot.
pub struct FsSpaceProbe {
    root_dirs: Arc<dyn Fn() -> HashMap<String, PathBuf> + Send + Sync>,
    undo_dir: Option<PathBuf>,
}

impl FsSpaceProbe {
    pub fn new(root_dirs: Arc<dyn Fn() -> HashMap<String, PathBuf> + Send + Sync>) -> Self {
        Self {
            root_dirs,
            undo_dir: None,
        }
    }

    pub fn for_library(
        root_dirs: Arc<dyn Fn() -> HashMap<String, PathBuf> + Send + Sync>,
        undo_dir: PathBuf,
    ) -> Self {
        Self {
            root_dirs,
            undo_dir: Some(undo_dir),
        }
    }
}

impl SpaceProbe for FsSpaceProbe {
    fn free_bytes(&self, root_id: &str) -> Result<u64, PublishError> {
        let dirs = (self.root_dirs)();
        let dir = dirs
            .get(root_id)
            .ok_or_else(|| PublishError::UnsafePath(format!("unknown root {root_id}").into()))?;
        free_bytes_for(dir)
    }

    fn root_space(&self, root_id: &str) -> Result<DeviceSpace, PublishError> {
        let dirs = (self.root_dirs)();
        let dir = dirs
            .get(root_id)
            .ok_or_else(|| PublishError::UnsafePath(format!("unknown root {root_id}").into()))?;
        space_for(dir)
    }

    fn path_space(&self, path: &Path) -> Result<Option<DeviceSpace>, PublishError> {
        let Some(existing) = nearest_existing_dir(path) else {
            return Ok(None);
        };
        space_for(&existing).map(Some)
    }

    fn undo_dir(&self) -> Option<PathBuf> {
        self.undo_dir.clone()
    }

    fn headroom_bytes(&self) -> u64 {
        droppedneedle_kernel::disk::DISK_FULL_BELOW
    }
}

/// Walk up from `path` until an existing directory is found (used for
/// not-yet-created recycle bins or undo directories).
pub fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut cursor = Some(path);
    while let Some(dir) = cursor {
        if std::fs::metadata(dir).is_ok_and(|meta| meta.is_dir()) {
            return Some(dir.to_path_buf());
        }
        cursor = dir.parent();
    }
    None
}

/// Device id and free bytes on the filesystem holding `dir`.
pub fn space_for(dir: &Path) -> Result<DeviceSpace, PublishError> {
    let space = droppedneedle_kernel::disk::read_space(dir).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidInput {
            PublishError::UnsafePath("root path holds a NUL byte".into())
        } else {
            PublishError::Io(format!("cannot stat free space under {}", dir.display()).into())
        }
    })?;
    Ok(DeviceSpace {
        device: Some(space.device),
        free: space.free,
    })
}

/// Free bytes on the filesystem holding `dir`, through the kernel's one
/// `statvfs` reader.
pub fn free_bytes_for(dir: &Path) -> Result<u64, PublishError> {
    droppedneedle_kernel::disk::free_bytes(dir).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidInput {
            PublishError::UnsafePath("root path holds a NUL byte".into())
        } else {
            PublishError::Io(format!("cannot stat free space under {}", dir.display()).into())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/library")
    }

    /// The scan reads the same tags the full read does, and its header
    /// duration agrees with the decode-counted probe, without decoding.
    #[test]
    fn scan_read_matches_full_read() {
        let reader = LoftyTagReader;
        for name in [
            "flac_full_01.flac",
            "flac_no_tags.flac",
            "mp3_full_01.mp3",
            "m4a_full_01.m4a",
            "management_full.ogg",
            "management_full.opus",
            "management_full.wav",
            "management_full.aac",
        ] {
            let (root, path) = (fixtures(), fixtures().join(name));
            let file = TrackFile::new(&root, &path);
            let format = super::super::tags::format_for_path(&path).expect("fixture format");
            let scanned = reader.read_tags(file).expect("scan read");
            let full = super::super::tags::read::read_tag_only(file, format).expect("full read");
            assert_eq!(scanned.tag, full, "fixture {name}");
            let probed = super::super::tags::probe(file)
                .expect("probe")
                .duration_seconds;
            let header = scanned.header.duration_seconds.expect("header duration");
            assert!(
                (header - probed).abs() < 0.5,
                "fixture {name}: {header} vs {probed}"
            );
        }
        let wma = fixtures().join("management_full.wma");
        assert_eq!(
            reader.read_tags(TrackFile::new(&fixtures(), &wma)),
            Err(TagReadError::Fatal)
        );
        // A vanished file is an I/O failure: deferred, offered again.
        assert_eq!(
            reader.read_tags(TrackFile::new(
                Path::new("/"),
                Path::new("/nonexistent-missing-file.mp3")
            )),
            Err(TagReadError::Deferred)
        );
    }
}
