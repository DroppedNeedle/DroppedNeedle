//! Unpack an upload and split it into album-shaped units.
//!
//! Every `.zip` in the job's staging folder is unpacked (audio only, no
//! path escapes, no zip bombs), then the audio is grouped: one unit per
//! folder holding audio (disc folders folded into their album), plus one
//! for loose files. Blocking file work: callers run it on a blocking
//! thread.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// More entries than this in one archive is not a purchase.
const MAX_ARCHIVE_ENTRIES: usize = 4096;
/// Far above any real purchase, far below a zip bomb.
const MAX_ARCHIVE_BYTES: u64 = 64 * (1 << 30);
/// Disk kept free beyond an archive's unpacked size.
const FREE_SPACE_MARGIN: u64 = 512 * (1 << 20);
/// The unit name for audio dropped without a folder.
pub const LOOSE_UNIT_NAME: &str = "Loose tracks";

/// One album-shaped unit: a folder name and its audio files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub folder_name: String,
    pub files: Vec<PathBuf>,
}

/// Whether a file name is audio the library imports.
pub fn is_audio(path: &Path) -> bool {
    droppedneedle_library::tags::format_for_path(path).is_ok()
}

/// Whether an archive entry is a safe non-hidden sidecar (artwork, cue, log,
/// lyrics, playlist, booklet) unpacked alongside audio for library sidecar
/// pattern filtering.
pub(crate) fn is_archive_sidecar(path: &Path) -> bool {
    let hidden = path.components().any(
        |part| matches!(part, Component::Normal(name) if name.to_string_lossy().starts_with('.')),
    );
    if hidden {
        return false;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg"
                    | "jpeg"
                    | "png"
                    | "webp"
                    | "gif"
                    | "cue"
                    | "log"
                    | "lrc"
                    | "ttml"
                    | "m3u"
                    | "m3u8"
                    | "pls"
                    | "pdf"
                    | "txt"
                    | "nfo"
                    | "md5"
                    | "sfv"
                    | "accurip"
            )
        })
}

/// Whether an upload's file name is something a drop accepts: an archive
/// or audio.
pub fn accepted_upload(name: &str) -> bool {
    let path = Path::new(name);
    let zip = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
    zip || is_audio(path)
}

/// A file-system-safe single path component for staging (never for the
/// library: the naming template owns that).
pub fn safe_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|ch: char| ch == ' ' || ch == '.');
    if trimmed.is_empty() {
        "upload".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// The user's own name for a staged upload: `003_Album.zip` -> `Album`.
fn display_stem(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bytes = stem.as_bytes();
    if bytes.len() > 4 && bytes[..3].iter().all(u8::is_ascii_digit) && bytes[3] == b'_' {
        stem[4..].to_owned()
    } else {
        stem
    }
}

/// Marks a working folder; see [`working_folder`].
const WORKING_SUFFIX: &str = ".unpacking";

/// The working folder an archive unpacks into before it takes its own
/// name: `.003_Album.zip.unpacking` for `003_Album.zip`. Grouping skips
/// dot folders, so a half-unpacked archive is never imported.
fn working_folder(archive: &Path) -> Option<PathBuf> {
    let name = archive.file_name()?.to_string_lossy();
    Some(archive.with_file_name(format!(".{name}{WORKING_SUFFIX}")))
}

/// The archive a working folder belongs to.
fn archive_of(working: &Path) -> Option<PathBuf> {
    let name = working.file_name()?.to_str()?;
    let archive = name.strip_prefix('.')?.strip_suffix(WORKING_SUFFIX)?;
    (!archive.is_empty()).then(|| working.with_file_name(archive))
}

/// Give an unpacked archive's folder the user's own name for it, or the
/// staged name when another archive took that one.
fn move_into_place(staging_dir: &Path, archive: &Path, working: &Path) -> std::io::Result<()> {
    let display = safe_component(&display_stem(archive));
    let raw = safe_component(&display_stem_raw(archive));
    let mut names = vec![display, raw.clone()];
    names.extend((2..100).map(|n| format!("{raw} ({n})")));
    let target = names
        .into_iter()
        .map(|name| staging_dir.join(name))
        .find(|path| std::fs::symlink_metadata(path).is_err())
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::AlreadyExists))?;
    std::fs::rename(working, target)
}

/// The note for an archive whose unpacked folder could take no name, so
/// its files stay out of the import.
fn unnamed(archive: &Path, error: &std::io::Error) -> String {
    let label = display_stem(archive);
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        format!("Skipped {label}.zip: too many folders here already have its name.")
    } else {
        format!("Skipped {label}.zip: its unpacked files could not be moved into place.")
    }
}

/// Settle the working folders a stopped run left. One whose archive is
/// still there was cut off mid-unpack and goes; the archive unpacks again.
/// One whose archive is gone was finished, and takes its name; when no
/// name is free, a note says so.
fn settle_working_folders(staging_dir: &Path, notes: &mut Vec<String>) -> std::io::Result<()> {
    for child in sorted_children(staging_dir)? {
        let Some(archive) = archive_of(&child) else {
            continue;
        };
        if !std::fs::symlink_metadata(&child)?.is_dir() {
            continue;
        }
        let settled = if archive.is_file() {
            std::fs::remove_dir_all(&child)
        } else {
            move_into_place(staging_dir, &archive, &child)
                .inspect_err(|error| notes.push(unnamed(&archive, error)))
        };
        if let Err(error) = settled {
            tracing::warn!(path = %child.display(), %error, "unpacking folder left by a stop not settled");
        }
    }
    Ok(())
}

/// Unpack every archive in `staging_dir`, then group the audio into
/// units. Notes say what was skipped and why, in plain words. Safe to run
/// again after a stop: each archive unpacks into a working folder that
/// takes its name only once the archive is gone.
pub fn extract_and_group(staging_dir: &Path) -> std::io::Result<(Vec<Unit>, Vec<String>)> {
    let mut notes = Vec::new();
    settle_working_folders(staging_dir, &mut notes)?;
    for child in sorted_children(staging_dir)? {
        let is_zip = child.is_file()
            && child
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        if !is_zip {
            continue;
        }
        let Some(working) = working_folder(&child) else {
            continue;
        };
        let label = format!("{}.zip", display_stem(&child));
        let unpacked = safe_extract(&child, &working, &label, &mut notes);
        if let Err(note) = &unpacked {
            notes.push(note.clone());
        }
        // While a failed archive's working folder is still there, the
        // archive stays: without it, the next run would take the partial
        // folder for a finished one.
        let leftover = unpacked.is_err() && std::fs::symlink_metadata(&working).is_ok();
        if !leftover && let Err(error) = std::fs::remove_file(&child) {
            tracing::warn!(path = %child.display(), %error, "unpacked archive not removed");
        }
        if unpacked.is_ok()
            && let Err(error) = move_into_place(staging_dir, &child, &working)
        {
            tracing::warn!(path = %working.display(), %error, "unpacked archive not named");
            notes.push(unnamed(&child, &error));
        }
    }

    // One unit per folder that holds audio, with disc folders ("CD1",
    // "Disc 2") folded into their album folder, the way beets groups an
    // import. A zip holding several album folders gives one unit each.
    let mut units: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut loose = Vec::new();
    for child in sorted_children(staging_dir)? {
        let kind = std::fs::symlink_metadata(&child)?.file_type();
        let hidden = child
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'));
        if kind.is_dir() && !hidden {
            let mut audio = Vec::new();
            walk_audio(&child, 0, &mut audio);
            for file in audio {
                let album_dir = album_folder(&file, staging_dir);
                units.entry(album_dir).or_default().push(file);
            }
        } else if kind.is_file() && is_audio(&child) {
            loose.push(child);
        }
    }
    let mut out: Vec<Unit> = units
        .into_iter()
        .map(|(dir, mut files)| {
            files.sort();
            let folder_name = dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            Unit { folder_name, files }
        })
        .collect();
    if !loose.is_empty() {
        out.push(Unit {
            folder_name: LOOSE_UNIT_NAME.to_owned(),
            files: loose,
        });
    }
    Ok((out, notes))
}

/// Whether a folder name is only a disc marker: `CD1`, `Disc 2`, `disk-3`.
pub(crate) fn is_disc_folder(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    ["cd", "disc", "disk"].iter().any(|prefix| {
        lower.strip_prefix(prefix).is_some_and(|rest| {
            let digits = rest.trim_start_matches([' ', '-', '_', '.']);
            !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit())
        })
    })
}

/// The album folder an audio file belongs to: its own folder, or the one
/// above when its own is a disc folder (never above `staging_dir`).
fn album_folder(file: &Path, staging_dir: &Path) -> PathBuf {
    let Some(dir) = file.parent() else {
        return staging_dir.to_path_buf();
    };
    let is_disc = dir
        .file_name()
        .is_some_and(|name| is_disc_folder(&name.to_string_lossy()));
    match dir.parent() {
        Some(up) if is_disc && up != staging_dir && up.starts_with(staging_dir) => up.to_path_buf(),
        _ => dir.to_path_buf(),
    }
}

/// The stem with its staging prefix kept, for a second zip of one name.
fn display_stem_raw(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn sorted_children(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut children: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    children.sort();
    Ok(children)
}

/// Audio under one folder, never following symlinks.
fn walk_audio(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk_audio(&path, depth + 1, out);
        } else if kind.is_file() && is_audio(&path) {
            out.push(path);
        }
    }
}

/// Extract only audio entries into a fresh `target_dir`, refusing
/// traversal, absolute paths and archives that unpack far larger than
/// they claim. An entry holding more than its header declares fails to
/// read, so the archive is refused as damaged; the cap on bytes written
/// is our own bound on top. An `Err` is a note for the person: the
/// archive was not usable, and nothing from it stays.
fn safe_extract(
    archive: &Path,
    target_dir: &Path,
    label: &str,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    discard(target_dir);
    let result = unpack(archive, target_dir, label, notes);
    if result.is_err() {
        discard(target_dir);
    }
    result
}

/// Remove an archive's working folder and everything in it.
fn discard(target_dir: &Path) {
    if let Err(error) = std::fs::remove_dir_all(target_dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %target_dir.display(), %error, "failed archive's files not removed");
    }
}

/// Unpack `archive` into `target_dir`. Of two entries whose names come
/// out the same, the first is kept and a note counts the rest.
fn unpack(
    archive: &Path,
    target_dir: &Path,
    label: &str,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let corrupt = || format!("Couldn't read {label}: the archive is damaged.");
    let file = std::fs::File::open(archive).map_err(|_| corrupt())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| corrupt())?;
    if zip.len() > MAX_ARCHIVE_ENTRIES {
        return Err(format!("Skipped {label}: it holds too many files."));
    }
    let mut declared: u64 = 0;
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(|_| corrupt())?;
        declared = declared.saturating_add(entry.size());
    }
    if declared > MAX_ARCHIVE_BYTES {
        return Err(format!("Skipped {label}: the archive is too large."));
    }
    // Room to unpack it, with some to spare for the library copy step.
    match droppedneedle_library::adapters::free_bytes_for(target_dir.parent().unwrap_or(target_dir))
    {
        Ok(free) if free < declared.saturating_add(FREE_SPACE_MARGIN) => {
            return Err(format!(
                "Skipped {label}: there isn't enough free disk space to unpack it."
            ));
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "free space unknown; unpacking anyway"),
    }
    // Headers can lie. zip already fails a read past an entry's declared
    // size; this cap keeps the limit ours whatever the reader does.
    let cap = declared
        .saturating_add(declared / 10)
        .saturating_add(1 << 20)
        .min(MAX_ARCHIVE_BYTES);
    let mut skipped = 0usize;
    let mut same_name = 0usize;
    let mut written: u64 = 0;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|_| corrupt())?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let raw = PathBuf::from(entry.name().map_err(|_| corrupt())?.as_ref());
        let escapes = raw.is_absolute()
            || raw
                .components()
                .any(|part| !matches!(part, Component::Normal(_)));
        if escapes || (!is_audio(&raw) && !is_archive_sidecar(&raw)) {
            skipped += 1;
            continue;
        }
        let mut dest = target_dir.to_path_buf();
        for part in raw.components() {
            dest.push(safe_component(&part.as_os_str().to_string_lossy()));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|_| corrupt())?;
        }
        let mut out = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
        {
            Ok(out) => out,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                same_name += 1;
                continue;
            }
            Err(_) => return Err(corrupt()),
        };
        let copied = copy_entry(&mut entry, &mut out, cap, &mut written);
        drop(out);
        let name = raw.to_string_lossy();
        match copied {
            Copied::Done => {}
            Copied::OverCap => {
                return Err(format!(
                    "Skipped {label}: {name} unpacks far larger than it claims, so nothing from it was imported."
                ));
            }
            Copied::Failed => {
                return Err(format!(
                    "Couldn't read {label}: {name} is damaged, so nothing from it was imported."
                ));
            }
        }
    }
    if skipped > 0 {
        let noun = if skipped == 1 { "file" } else { "files" };
        notes.push(format!("{label}: ignored {skipped} non-audio {noun}."));
    }
    if same_name > 0 {
        let noun = if same_name == 1 { "file" } else { "files" };
        notes.push(format!(
            "{label}: skipped {same_name} {noun} named the same as another."
        ));
    }
    Ok(())
}

/// How copying one archive entry ended.
#[derive(Debug, PartialEq, Eq)]
enum Copied {
    Done,
    /// The bytes written passed the archive's cap.
    OverCap,
    /// A read or write failed: a damaged entry, one longer than its
    /// header says, or a full disk.
    Failed,
}

/// Copy one entry to `out`, adding what it writes to `written`.
fn copy_entry(
    entry: &mut impl std::io::Read,
    out: &mut impl std::io::Write,
    cap: u64,
    written: &mut u64,
) -> Copied {
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let Ok(read) = entry.read(&mut buffer) else {
            return Copied::Failed;
        };
        if read == 0 {
            return Copied::Done;
        }
        *written = written.saturating_add(read as u64);
        if *written > cap {
            return Copied::OverCap;
        }
        if out.write_all(&buffer[..read]).is_err() {
            return Copied::Failed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An upload's name stays one safe component of staging and reads as
    /// the user's own, and disc folders fold into their album.
    #[test]
    fn upload_names_and_folders() {
        assert_eq!(display_stem(Path::new("/s/003_My Album.zip")), "My Album");
        assert_eq!(display_stem(Path::new("/s/Album.zip")), "Album");
        assert_eq!(safe_component("a/b:c?. "), "a_b_c_");
        assert_eq!(safe_component(" .. "), "upload");
        assert!(accepted_upload("x.ZIP"));
        assert!(accepted_upload("01 Song.flac"));
        assert!(!accepted_upload("cover.jpg"));

        let staging = Path::new("/s/job");
        assert!(is_disc_folder("CD1") && is_disc_folder("Disc 2") && is_disc_folder("disk-3"));
        assert!(!is_disc_folder("Discovery") && !is_disc_folder("CD"));
        assert_eq!(
            album_folder(Path::new("/s/job/Shop/Album/CD2/01.flac"), staging),
            PathBuf::from("/s/job/Shop/Album")
        );
        assert_eq!(
            album_folder(Path::new("/s/job/Shop/Other/01.flac"), staging),
            PathBuf::from("/s/job/Shop/Other")
        );
    }
}
