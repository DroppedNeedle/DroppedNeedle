//! Streaming 200-file pre-probe for oversized import-folder items (bypassing
//! `probe.rs::MAX_FILES = 2_000`) and artist-sorted loose chunk splitting.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use droppedneedle_kernel::jobs::CancellationToken;

use super::is_scanning;
use super::proof::{LOOSE_CHUNK_SIZE, loose_artist_sort_key};
use crate::drop_import::identify::explicit_album_artist_from_tag;
use crate::drop_import::outcomes::rel_below;
use crate::drop_import::store::{ItemRecord, SplitPart, StoreError};
use crate::drop_import::{DropImports, FolderRun};
use crate::landing::probe::Landing;

/// Number of files probed per blocking batch during streaming pre-probe of
/// oversized import-folder items (bypasses `probe.rs::MAX_FILES = 2_000`).
const PREPROBE_BATCH_SIZE: usize = 200;

/// Slice artist-sorted loose audio paths plus optional non-audio leftovers
/// (unreadable files and samples) into `LOOSE_CHUNK_SIZE`-file `SplitPart`s.
pub(super) fn chunk_loose_parts(
    mut loose_audio: Vec<(String, String)>,
    non_audio: Vec<String>,
) -> Vec<SplitPart> {
    loose_audio.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut chunks: Vec<Vec<String>> = loose_audio
        .chunks(LOOSE_CHUNK_SIZE)
        .map(|chunk| chunk.iter().map(|(_, rel)| rel.clone()).collect())
        .collect();
    if !non_audio.is_empty() {
        if let Some(last) = chunks.last_mut()
            && last.len().saturating_add(non_audio.len()) <= LOOSE_CHUNK_SIZE
        {
            last.extend(non_audio);
        } else {
            for slice in non_audio.chunks(LOOSE_CHUNK_SIZE) {
                chunks.push(slice.to_vec());
            }
        }
    }
    chunks
        .into_iter()
        .map(|files| SplitPart {
            files,
            folder_name: None,
        })
        .collect()
}

/// Partition `rest` paths from `identify::parts_by_album` into artist-sorted
/// `LOOSE_CHUNK_SIZE`-file loose `SplitPart`s using tags already read in
/// `landing`.
pub(in crate::drop_import) fn chunk_loose_rest(
    folder: &Path,
    landing: &Landing,
    rest: Vec<&Path>,
) -> Vec<SplitPart> {
    let audio_keys: HashMap<&Path, String> = landing
        .audio
        .iter()
        .map(|file| (file.path.as_path(), loose_artist_sort_key(&file.tag)))
        .collect();
    let mut loose_audio = Vec::new();
    let mut non_audio = Vec::new();
    for path in rest {
        let rel = rel_below(folder, path);
        if let Some(key) = audio_keys.get(path) {
            loose_audio.push((key.clone(), rel));
        } else {
            non_audio.push(rel);
        }
    }
    chunk_loose_parts(loose_audio, non_audio)
}

impl DropImports {
    /// Stream-probe an oversized import-folder item (`paths.len() > MAX_FILES_PER_UNIT`)
    /// in bounded 200-file batches directly off disk (bypassing `probe.rs::MAX_FILES = 2_000`),
    /// emitting tagged-album parts AND artist-sorted `LOOSE_CHUNK_SIZE`-file loose
    /// chunks via `split_item`. Returns `None` when fewer than 2 parts result
    /// (for example >60 files sharing a single album tag), so the caller falls
    /// through to normal `TooManyFiles` handling.
    pub(in crate::drop_import) async fn stream_preprobe_and_split(
        &self,
        folder: &Path,
        item: &ItemRecord,
        paths: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Option<FolderRun> {
        let library = self.library.clone();
        let library_dirs = library.library_dirs();
        let libraries = match tokio::task::spawn_blocking(move || {
            crate::landing::canonical_dirs(&library_dirs)
        })
        .await
        {
            Ok(dirs) => dirs,
            Err(error) => {
                tracing::error!(%error, "loose pre-probe library dirs check did not run");
                return Some(FolderRun::Waits);
            }
        };

        let mut tagged_albums: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        let mut loose_audio: Vec<(String, String)> = Vec::new();
        let mut non_audio: Vec<String> = Vec::new();

        for batch in paths.chunks(PREPROBE_BATCH_SIZE) {
            if cancel.is_cancelled() {
                return Some(FolderRun::Stopped);
            }
            if is_scanning(&library).await {
                return Some(FolderRun::Waits);
            }
            let batch_paths = batch.to_vec();
            let scan_root = folder.to_path_buf();
            let skip_dirs = libraries.clone();
            let batch_result = tokio::task::spawn_blocking(move || {
                use droppedneedle_kernel::db::fold_text;
                use droppedneedle_library::tags::read::read_scan_metadata;
                use droppedneedle_library::tags::{TrackFile, format_for_path};

                let mut tagged: Vec<((String, String), String)> = Vec::new();
                let mut loose: Vec<(String, String)> = Vec::new();
                let mut other_rest: Vec<String> = Vec::new();

                for path in batch_paths {
                    if !path.starts_with(&scan_root)
                        || skip_dirs.iter().any(|dir| path.starts_with(dir))
                    {
                        continue;
                    }
                    let Ok(meta) = std::fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if meta.file_type().is_symlink() || !meta.is_file() {
                        continue;
                    }
                    let Ok(format) = format_for_path(&path) else {
                        continue;
                    };
                    let rel = rel_below(&scan_root, &path);
                    if crate::landing::probe::is_sample(&path) {
                        other_rest.push(rel);
                        continue;
                    }
                    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        read_scan_metadata(TrackFile::beneath_real(&scan_root, &path), format)
                    }));
                    match read {
                        Ok(Ok((tag, _))) => {
                            let album =
                                fold_text(crate::landing::matching::album_tag_str(&tag.album));
                            if album.is_empty() {
                                loose.push((loose_artist_sort_key(&tag), rel));
                            } else {
                                let artist = fold_text(explicit_album_artist_from_tag(&tag));
                                tagged.push(((album, artist), rel));
                            }
                        }
                        Ok(Err(_)) | Err(_) => other_rest.push(rel),
                    }
                }
                (tagged, loose, other_rest)
            })
            .await;

            let (tagged, loose, other_rest) = match batch_result {
                Ok(res) => res,
                Err(error) => {
                    tracing::error!(%error, "loose streaming pre-probe batch failed");
                    return Some(FolderRun::Waits);
                }
            };
            for (key, rel) in tagged {
                tagged_albums.entry(key).or_default().push(rel);
            }
            loose_audio.extend(loose);
            non_audio.extend(other_rest);
        }

        let mut parts: Vec<SplitPart> = tagged_albums
            .into_values()
            .map(|files| SplitPart {
                files,
                folder_name: None,
            })
            .collect();
        parts.extend(chunk_loose_parts(loose_audio, non_audio));
        if parts.len() < 2 {
            return None;
        }
        let total_parts = parts.len();
        match self.store.split_item(item.id, &parts).await {
            Ok(Some(_)) => {
                tracing::info!(
                    item_id = item.id,
                    parts = total_parts,
                    "import folder: oversized item split via streaming pre-probe"
                );
                Some(FolderRun::Split)
            }
            Ok(None) => Some(FolderRun::PassOver),
            Err(StoreError::Busy { .. }) => Some(FolderRun::Busy),
            Err(error) => {
                tracing::warn!(item_id = item.id, %error, "import folder: streaming pre-probe split failed");
                Some(FolderRun::Waits)
            }
        }
    }

    /// Split a probed loose item with `> LOOSE_CHUNK_SIZE` files into
    /// artist-sorted `LOOSE_CHUNK_SIZE`-file chunks.
    pub(in crate::drop_import) async fn split_loose_landing(
        &self,
        folder: &Path,
        item: &ItemRecord,
        landing: &Landing,
    ) -> FolderRun {
        let loose_audio: Vec<(String, String)> = landing
            .audio
            .iter()
            .map(|file| {
                (
                    loose_artist_sort_key(&file.tag),
                    rel_below(folder, &file.path),
                )
            })
            .collect();
        let non_audio: Vec<String> = landing
            .unreadable
            .iter()
            .chain(&landing.samples)
            .map(|path| rel_below(folder, path))
            .collect();
        let parts = chunk_loose_parts(loose_audio, non_audio);
        if parts.len() < 2 {
            return FolderRun::PassOver;
        }
        let total_parts = parts.len();
        match self.store.split_item(item.id, &parts).await {
            Ok(Some(_)) => {
                tracing::info!(
                    item_id = item.id,
                    parts = total_parts,
                    "import folder: loose folder split into chunks"
                );
                FolderRun::Split
            }
            Ok(None) => FolderRun::PassOver,
            Err(StoreError::Busy { .. }) => FolderRun::Busy,
            Err(error) => {
                tracing::warn!(item_id = item.id, %error, "import folder: loose chunk split failed");
                FolderRun::Waits
            }
        }
    }
}
