//! Tag save helpers for tests and fixtures: write a verified copy beside
//! the file and rename it into place. Production tag mutations always go
//! through `publish::Publisher` and `tags::save::save_in_place_with_bytes`.

use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::tags::save::{
    PictureSpec, SaveReport, TagEdit, check_writable, save_in_place_with_bytes,
};
use crate::tags::{TagsError, format_for_path};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Apply `edits` to `path` through the full wrapper pipeline, on a copy
/// beside it that replaces it only once verified.
pub fn save_tags(path: &Path, edits: &[TagEdit]) -> Result<SaveReport, TagsError> {
    save_tags_with_pictures(path, edits, None)
}

/// [`save_tags`], also replacing the file's embedded pictures with
/// `pictures` (in order) when given; `Some(&[])` removes them all. The
/// verify then expects exactly those picture bytes.
pub fn save_tags_with_pictures(
    path: &Path,
    edits: &[TagEdit],
    pictures: Option<&[PictureSpec]>,
) -> Result<SaveReport, TagsError> {
    let format = format_for_path(path)?;
    check_writable(format).map_err(|refusal| TagsError::SaveRefused {
        path: path.display().to_string(),
        refusal,
    })?;
    if edits.is_empty() && pictures.is_none() {
        return Ok(SaveReport {
            format,
            id3_version: None,
            edits_applied: 0,
        });
    }
    let temp = sibling_copy(path)?;
    let saved = save_in_place_with_bytes(&temp, edits, pictures, None).and_then(|saved| {
        fs::rename(&temp, path).map_err(|source| TagsError::Io {
            path: path.display().to_string(),
            source,
        })?;
        if let Some(dir) = path.parent()
            && let Ok(handle) = File::open(dir)
        {
            let _ = handle.sync_all();
        }
        Ok(saved.report)
    });
    if saved.is_err() {
        let _ = fs::remove_file(&temp);
    }
    saved
}

/// A hidden copy of `original` in its own folder, with its extension, for
/// [`save_tags_with_pictures`] to save in and rename over it.
fn sibling_copy(original: &Path) -> Result<PathBuf, TagsError> {
    let dir = original.parent().filter(|dir| !dir.as_os_str().is_empty());
    let dir = dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let extension = original
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("tmp");
    let io = |path: &Path, source| TagsError::Io {
        path: path.display().to_string(),
        source,
    };
    for _ in 0..100 {
        let count = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(
            ".dn-tagtmp-{}-{count}.{extension}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(_) => {
                return match fs::copy(original, &temp) {
                    Ok(_) => Ok(temp),
                    Err(source) => {
                        let _ = fs::remove_file(&temp);
                        Err(io(&temp, source))
                    }
                };
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(source) => return Err(io(&temp, source)),
        }
    }
    Err(io(
        original,
        std::io::Error::new(ErrorKind::AlreadyExists, "could not pick a temp name"),
    ))
}
