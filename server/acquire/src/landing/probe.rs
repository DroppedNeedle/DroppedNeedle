//! Probe: what actually landed on disk.
//!
//! The download client reports files or a job folder; the probe walks
//! them (never following symlinks), sorts audio from everything else, and
//! reads each audio file's tags and stream header the way the library
//! scan does: container headers only, no decode. A file is read beneath
//! the reported path it was found under, following no link below it; a
//! download's paths are real ones, and its files follow no link at all.
//! Blocking work: callers run it on a blocking thread.

use std::path::{Path, PathBuf};

use droppedneedle_library::tags::read::{HeaderInfo, read_scan_metadata};
use droppedneedle_library::tags::{AudioFormat, AudioTag, TrackFile, format_for_path};

/// How deep the probe walks a job folder (`Album/CD1/track.flac` is 2).
const MAX_DEPTH: usize = 4;
/// More files than this in one landing is not an album download.
const MAX_FILES: usize = 2_000;

/// One readable audio file.
#[derive(Debug, Clone)]
pub struct LandedFile {
    pub path: PathBuf,
    pub format: AudioFormat,
    pub tag: AudioTag,
    pub header: HeaderInfo,
    pub size_bytes: u64,
}

impl LandedFile {
    /// File name for logs and held rows (never the full peer path).
    pub fn file_name(&self) -> String {
        file_name(&self.path)
    }

    /// The file's quality tier.
    pub fn tier(&self) -> &'static str {
        super::quality::tier_for(
            self.format.as_str(),
            self.header.bitrate_kbps,
            self.header.bit_depth,
        )
    }
}

/// Everything the probe saw.
#[derive(Debug, Clone, Default)]
pub struct Landing {
    /// Readable audio, in path order.
    pub audio: Vec<LandedFile>,
    /// Audio files whose tags or header could not be read.
    pub unreadable: Vec<PathBuf>,
    /// Audio files named as samples (teaser clips, not tracks).
    pub samples: Vec<PathBuf>,
    /// Paths the client reported that do not exist.
    pub missing: Vec<PathBuf>,
    /// Any other file (cover art, cue sheets, logs).
    pub other: Vec<PathBuf>,
    /// The walk stopped at [`MAX_FILES`].
    pub truncated: bool,
    /// The client's downloads folders, resolved. The part of a file's path
    /// below one of them is the only part read as evidence of what the
    /// files are.
    pub downloads_folders: Vec<PathBuf>,
    /// The file names the download client reported, as it named them
    /// (a Soulseek share path such as `@@music\Artist\Album\01.flac`).
    /// Text only: what they say about the files, never where to read.
    pub remote_names: Vec<String>,
}

impl LandedFile {
    /// The folders below the downloads folder the file sits in, as text:
    /// `["Artist - Album", "CD1"]` for
    /// `<downloads>/Artist - Album/CD1/01 - Title.flac`. Empty when the
    /// file is in none of them, or directly in one.
    pub fn folders_below(&self, folders: &[PathBuf]) -> Vec<String> {
        let Some(below) = folders
            .iter()
            .filter_map(|folder| self.path.strip_prefix(folder).ok())
            .min_by_key(|below| below.components().count())
        else {
            return Vec::new();
        };
        below
            .parent()
            .into_iter()
            .flat_map(Path::components)
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect()
    }
}

impl Landing {
    /// Nothing at all exists where the client said the files are.
    pub fn nothing_found(&self) -> bool {
        self.audio.is_empty()
            && self.unreadable.is_empty()
            && self.samples.is_empty()
            && self.other.is_empty()
    }
}

/// Where the probe reads each file from.
#[derive(Clone, Copy)]
enum ReadFrom<'a> {
    /// Beneath the reported path it was found under, which may itself be
    /// reached through a link: one of the app's own folders.
    Reported,
    /// The same, but the reported paths are real paths, as confinement
    /// places a download's: no link is followed anywhere on the way.
    ReportedReal,
    /// Beneath this real folder, with no link anywhere on the way.
    Real(&'a Path),
}

/// Walk and read the reported paths in one of the app's own folders (a
/// held copy, an upload), never entering `skipped` (canonical folders,
/// such as the library folders): a job folder that contains the library
/// must not pull library files into an import. Blocking.
pub fn probe(paths: &[PathBuf], skipped: &[PathBuf]) -> Landing {
    probe_from(paths, skipped, ReadFrom::Reported)
}

/// [`probe`] for a finished download, whose reported paths are the real
/// paths confinement placed below its client's folders: a folder swapped
/// for a link since then fails the read instead of leading outside.
/// Blocking.
pub fn probe_landed(paths: &[PathBuf], skipped: &[PathBuf]) -> Landing {
    probe_from(paths, skipped, ReadFrom::ReportedReal)
}

/// [`probe`], with every file read beneath `beneath` (a real folder path,
/// such as the import folder's), with no link followed anywhere on the
/// way, instead of beneath the path it was found under. Blocking.
pub fn probe_beneath(paths: &[PathBuf], skipped: &[PathBuf], beneath: Option<&Path>) -> Landing {
    let from = beneath.map_or(ReadFrom::Reported, ReadFrom::Real);
    probe_from(paths, skipped, from)
}

fn probe_from(paths: &[PathBuf], skipped: &[PathBuf], from: ReadFrom<'_>) -> Landing {
    let mut files = Vec::new();
    let mut landing = Landing::default();
    for path in paths {
        collect(path, path, 0, skipped, &mut files, &mut landing);
    }
    if let ReadFrom::Real(beneath) = from {
        files.retain(|(_, path)| path.starts_with(beneath));
        for (root, _) in &mut files {
            *root = beneath.to_path_buf();
        }
    }
    let real = !matches!(from, ReadFrom::Reported);
    files.sort_by(|left, right| left.1.cmp(&right.1));
    files.dedup_by(|left, right| left.1 == right.1);
    for (root, path) in files {
        if landing.audio.len() + landing.unreadable.len() >= MAX_FILES {
            landing.truncated = true;
            break;
        }
        let Ok(format) = format_for_path(&path) else {
            landing.other.push(path);
            continue;
        };
        if is_sample(&path) {
            landing.samples.push(path);
            continue;
        }
        let file = if real {
            TrackFile::beneath_real(&root, &path)
        } else {
            TrackFile::new(&root, &path)
        };
        match read_one(file, format) {
            Some(file) => landing.audio.push(file),
            None => landing.unreadable.push(path),
        }
    }
    landing
}

/// Gather the files below reported path `top`, each with the folder it is
/// read beneath: `top` itself, or its parent when it is a file.
fn collect(
    top: &Path,
    path: &Path,
    depth: usize,
    skipped: &[PathBuf],
    files: &mut Vec<(PathBuf, PathBuf)>,
    landing: &mut Landing,
) {
    if skipped.iter().any(|dir| path.starts_with(dir)) {
        tracing::warn!(path = %path.display(), "landing probe skips a folder it never reads");
        return;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) => {
            if depth == 0 {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "landing probe reported path not found or unreadable"
                );
                landing.missing.push(path.to_path_buf());
            }
            return;
        }
    };
    if meta.file_type().is_symlink() {
        tracing::info!(file = %file_name(path), "landing probe skips a symlink");
        return;
    }
    if meta.is_file() {
        let root = if depth == 0 { top.parent() } else { Some(top) };
        if let Some(root) = root {
            files.push((root.to_path_buf(), path.to_path_buf()));
        }
        return;
    }
    if !meta.is_dir() || depth >= MAX_DEPTH || files.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        tracing::warn!(dir = %file_name(path), "landing probe cannot read a folder");
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        collect(top, &entry.path(), depth + 1, skipped, files, landing);
    }
}

/// Tags and header for one file. A parser panic on a malformed file
/// counts as unreadable instead of taking the worker down.
fn read_one(file: TrackFile<'_>, format: AudioFormat) -> Option<LandedFile> {
    let path = file.path();
    let size_bytes = std::fs::metadata(path).map(|meta| meta.len()).ok()?;
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        read_scan_metadata(file, format)
    }));
    match read {
        Ok(Ok((tag, header))) => Some(LandedFile {
            path: path.to_path_buf(),
            format,
            tag,
            header,
            size_bytes,
        }),
        Ok(Err(error)) => {
            tracing::info!(file = %file_name(path), %error, "landed file is unreadable");
            None
        }
        Err(_) => {
            tracing::warn!(file = %file_name(path), "tag parser panicked on a landed file");
            None
        }
    }
}

/// A file named with the standalone word "sample" (not "sampler",
/// not "sample rate"), as Lidarr's `NotSample`.
pub fn is_sample(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let words = super::specs::words(&stem);
    words.iter().enumerate().any(|(index, word)| {
        word == "sample" && words.get(index + 1).map(String::as_str) != Some("rate")
    })
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host path never counts as evidence, and a real track named
    /// "Sampler" is kept.
    #[test]
    fn probe_reads_only_what_it_should() {
        let file = |path: &str| LandedFile {
            path: PathBuf::from(path),
            format: AudioFormat::Flac,
            tag: AudioTag::default(),
            header: HeaderInfo::default(),
            size_bytes: 0,
        };
        let folders = [PathBuf::from("/srv/Portishead/downloads")];
        assert_eq!(
            file("/srv/Portishead/downloads/rips/CD1/01 - Intro.flac").folders_below(&folders),
            vec!["rips", "CD1"]
        );
        assert!(
            file("/srv/Portishead/other/01.flac")
                .folders_below(&folders)
                .is_empty()
        );

        assert!(is_sample(Path::new("/d/album-sample.flac")));
        assert!(is_sample(Path::new("/d/Sample.mp3")));
        assert!(!is_sample(Path::new("/d/01 Sampler.flac")));
        assert!(!is_sample(Path::new("/d/sample rate test.flac")));
    }
}
