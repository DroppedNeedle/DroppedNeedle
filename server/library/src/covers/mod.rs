//! Curator Cover Picker service backed by `ArtworkSource::Manual`.
//!
//! Lets curators compare embedded file art, unshared folder images, Cover Art
//! Archive candidates, and custom uploads for any local album, and pin the
//! chosen bytes into `<db_dir>/manual-covers/` without modifying audio files
//! on disk. Every manual cover is immune to subsequent library scans, survives
//! database backup and restore, and resets cleanly back to automatic artwork
//! precedence with monotonic `version` bumps.

pub mod sql;
pub mod validate;

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::manual_covers::{ManualCoversDir, parse_locator};
use droppedneedle_kernel::db::undo_dir::shard_names;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_providers::cache::ProviderCacheStore;
use droppedneedle_providers::coverart::{CaaClient, CaaImage, EntityKind, MAX_INDEX_IMAGES};
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::{ProviderError, RequestPriority};
use rusqlite::{OptionalExtension as _, params};
use thiserror::Error;

use crate::scan::sqlite_store::SqliteScanStore;
use crate::scan::sqlite_store::artwork::{
    COVER_EXTENSIONS, COVER_MAX_BYTES, COVER_STEMS, TrackFile, album_dirs, content_hash,
    read_listed_image, read_track_art,
};
use validate::{
    CoverValidationError, MAX_UPLOAD_BYTES, probe_candidate_meta, validate_upload_image,
};

/// Maximum distinct embedded pictures surfaced per album.
const MAX_EMBEDDED_CANDIDATES: usize = 8;
/// Maximum distinct folder images surfaced per album.
const MAX_FOLDER_CANDIDATES: usize = 8;
/// Maximum directory image files probed per album folder.
const MAX_FOLDER_FILES_PROBED: usize = 16;

/// Which artwork source currently provides an album's cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveCoverSource {
    /// Curator-selected manual cover pinned under `manual-covers/`.
    Manual,
    /// Folder image discovered during scan.
    Folder,
    /// Embedded track picture discovered during scan.
    Embedded,
    /// No local art row, but album is linked to MusicBrainz (served from archive).
    Remote,
    /// No local art row and album is unlinked.
    None,
}

impl ActiveCoverSource {
    fn from_db(source: Option<&str>, has_mbid: bool) -> Self {
        match source {
            Some("manual") => Self::Manual,
            Some("folder") => Self::Folder,
            Some("embedded") => Self::Embedded,
            _ if has_mbid => Self::Remote,
            _ => Self::None,
        }
    }
}

/// Active cover summary shown at the top of the cover picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveCoverSummary {
    /// Which source currently provides the cover.
    pub source: ActiveCoverSource,
    /// True when the active cover is a curator manual pin (`source = 'manual'`).
    pub is_manual: bool,
    /// Local artwork version for `?v=` cache busting, when present.
    pub cover_version: Option<i64>,
    /// Content hash of the stored local/manual cover, when present.
    pub content_hash: Option<String>,
    /// Probed width in pixels, when readable locally.
    pub width: Option<u32>,
    /// Probed height in pixels, when readable locally.
    pub height: Option<u32>,
    /// Probed format label (`JPEG`, `PNG`, `WebP`), when readable locally.
    pub format: Option<String>,
    /// Exact byte size of the cover file, when readable locally.
    pub byte_size: Option<u64>,
    /// Safe display label (never a host path), when applicable.
    pub locator_label: Option<String>,
}

/// One local candidate (embedded picture or unshared album folder image).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCoverCandidate {
    /// Safe server-issued candidate identifier (`track_id` or `"{dir_idx}:{filename}"`).
    pub id: String,
    /// Human-readable label (`"cover.jpg"`, `"Track 1 · Intro"`, etc.).
    pub label: String,
    /// Number of album tracks sharing this embedded picture (`0` for folder images).
    pub track_count: usize,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Display format (`JPEG`, `PNG`, `WebP`).
    pub format: String,
    /// Byte length.
    pub byte_size: u64,
    /// Lowercase SHA-256 hex digest.
    pub content_hash: String,
    /// True when this candidate matches the currently active cover.
    pub is_active: bool,
}

/// Status of Cover Art Archive candidate loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveCandidateStatus {
    /// One or more archive images loaded.
    Loaded,
    /// Archive answered cleanly with zero images for this album.
    Empty,
    /// Album has no linked MusicBrainz release or release-group MBID.
    Unlinked,
    /// Cover Art Archive could not be reached or failed; local art remains usable.
    Unavailable,
    /// Caller did not request archive candidates (`include_archive = false`).
    Skipped,
}

/// One Cover Art Archive candidate image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveCoverCandidate {
    /// Whether this image belongs to the exact release or the release group.
    pub entity: EntityKind,
    /// Archive image id.
    pub image_id: String,
    /// Verified `https://` archive thumbnail URL.
    pub thumbnail_url: String,
    /// Marked as front cover.
    pub front: bool,
    /// Marked as back cover.
    pub back: bool,
    /// Archive type labels (`Front`, `Back`, `Booklet`, ...).
    pub types: Vec<String>,
    /// Optional uploader comment.
    pub comment: String,
}

/// Full cover candidate listing for one local album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverCandidates {
    /// Local album id.
    pub album_id: String,
    /// Current active cover summary.
    pub active: ActiveCoverSummary,
    /// Distinct embedded track pictures.
    pub embedded: Vec<LocalCoverCandidate>,
    /// Distinct unshared folder image files.
    pub folder: Vec<LocalCoverCandidate>,
    /// Status of Cover Art Archive lookup.
    pub archive_status: ArchiveCandidateStatus,
    /// Cover Art Archive candidates.
    pub archive: Vec<ArchiveCoverCandidate>,
}

/// Which local candidate group a preview request addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalCoverKind {
    /// Embedded picture inside an album track (`locator = track_id`).
    Embedded,
    /// Image file inside an unshared album folder (`locator = "{dir_idx}:{filename}"`).
    Folder,
}

/// Preview image bytes returned to the curator modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPreviewBytes {
    /// Raw image bytes.
    pub bytes: Vec<u8>,
    /// Sniffed MIME type (`image/jpeg`, `image/png`, or `image/webp`).
    pub content_type: &'static str,
    /// Lowercase SHA-256 hex digest (used as `ETag`).
    pub content_hash: String,
}

/// What a curator selected via `PUT /api/v3/library/albums/{id}/cover`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverPick {
    /// Pin an embedded picture from one of this album's indexed tracks.
    Embedded { track_id: String },
    /// Pin an image file from one of this album's unshared folders.
    Folder { candidate_id: String },
    /// Download and pin one verified Cover Art Archive image for this album's MBID.
    Archive {
        entity: EntityKind,
        image_id: String,
    },
}

/// Result of setting, uploading, or resetting an album cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumCoverState {
    /// Local album id.
    pub album_id: String,
    /// Active source after the operation.
    pub source: ActiveCoverSource,
    /// True when the active cover is pinned manually.
    pub is_manual: bool,
    /// Updated local artwork version, if any.
    pub cover_version: Option<i64>,
    /// Updated local artwork content hash, if any.
    pub content_hash: Option<String>,
}

/// Service errors mapped onto HTTP responses in `http/cover.rs`.
#[derive(Debug, Error)]
pub enum CoverError {
    /// Album or requested candidate does not exist.
    #[error("not found")]
    NotFound,
    /// Invalid request input or image validation failure (user-safe message).
    #[error("{0}")]
    InvalidInput(String),
    /// Cover Art Archive could not answer (cause kept for logs only).
    #[error("cover art archive unavailable: {0}")]
    ArchiveUnavailable(String),
    /// Database busy.
    #[error("database busy: {0}")]
    Busy(String),
    /// Unexpected internal failure.
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<CoverValidationError> for CoverError {
    fn from(error: CoverValidationError) -> Self {
        Self::InvalidInput(error.to_string())
    }
}

impl From<DbError> for CoverError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { .. } => Self::Busy(error.to_string()),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for CoverError {
    fn from(error: rusqlite::Error) -> Self {
        Self::from(DbError::from(error))
    }
}

/// Curator cover inspection, selection, upload, reset, and orphan pruning.
#[derive(Clone)]
pub struct AlbumCovers {
    db: Db,
    scan_store: Arc<SqliteScanStore>,
    manual_covers: ManualCoversDir,
    coverart: CaaClient,
    cache: ProviderCacheStore,
    clock: Arc<dyn Clock>,
}

struct AlbumSnapshot {
    context: sql::AlbumCoverContextRow,
    tracks: Vec<AlbumTrack>,
    all_dirs: Vec<PathBuf>,
    unshared_dirs: Vec<PathBuf>,
    shared_dirs: Vec<PathBuf>,
}

struct AlbumTrack {
    title: String,
    track_number: Option<i64>,
    file: TrackFile,
}

impl AlbumCovers {
    /// Wire the curator cover service over the library database, scan store,
    /// confined `manual-covers/` store, and Cover Art Archive client.
    pub fn new(
        db: Db,
        scan_store: Arc<SqliteScanStore>,
        manual_covers_dir: PathBuf,
        coverart: CaaClient,
        cache: ProviderCacheStore,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            db,
            scan_store,
            manual_covers: ManualCoversDir::new(manual_covers_dir),
            coverart,
            cache,
            clock,
        }
    }

    /// List active cover metadata, local embedded/folder candidates, and
    /// optionally Cover Art Archive candidates for `album_id`.
    pub async fn list_candidates(
        &self,
        album_id: &str,
        include_archive: bool,
    ) -> Result<CoverCandidates, CoverError> {
        let snapshot = self.load_album_snapshot(album_id).await?;
        let release_mbid = normalized_mbid(snapshot.context.release_mbid.as_deref());
        let release_group_mbid = normalized_mbid(snapshot.context.release_group_mbid.as_deref());
        let has_mbid = release_mbid.is_some() || release_group_mbid.is_some();

        let manual_covers = self.manual_covers.clone();
        let (active, embedded, folder) = tokio::task::spawn_blocking(move || {
            inspect_local_candidates(&snapshot, &manual_covers, has_mbid)
        })
        .await
        .map_err(|err| CoverError::Internal(format!("candidate inspection panicked: {err}")))?;

        let (archive_status, archive) = if !include_archive {
            (ArchiveCandidateStatus::Skipped, Vec::new())
        } else if !has_mbid {
            (ArchiveCandidateStatus::Unlinked, Vec::new())
        } else {
            self.load_archive_candidates(release_mbid.as_deref(), release_group_mbid.as_deref())
                .await
        };

        Ok(CoverCandidates {
            album_id: album_id.to_owned(),
            active,
            embedded,
            folder,
            archive_status,
            archive,
        })
    }

    /// Read a validated local candidate's raw image bytes for in-modal preview.
    pub async fn preview_local_candidate(
        &self,
        album_id: &str,
        kind: LocalCoverKind,
        locator: &str,
    ) -> Result<LocalPreviewBytes, CoverError> {
        let snapshot = self.load_album_snapshot(album_id).await?;
        let locator = locator.to_owned();
        tokio::task::spawn_blocking(move || read_local_candidate(&snapshot, kind, &locator))
            .await
            .map_err(|err| CoverError::Internal(format!("preview task failed: {err}")))?
    }

    /// Pin an existing local or Cover Art Archive candidate as the album's
    /// manual cover (`ArtworkSource::Manual`).
    pub async fn pick_candidate(
        &self,
        album_id: &str,
        choice: CoverPick,
    ) -> Result<AlbumCoverState, CoverError> {
        let bytes = match choice {
            CoverPick::Embedded { track_id } => {
                let preview = self
                    .preview_local_candidate(album_id, LocalCoverKind::Embedded, &track_id)
                    .await?;
                preview.bytes
            }
            CoverPick::Folder { candidate_id } => {
                let preview = self
                    .preview_local_candidate(album_id, LocalCoverKind::Folder, &candidate_id)
                    .await?;
                preview.bytes
            }
            CoverPick::Archive { entity, image_id } => {
                self.download_archive_candidate(album_id, entity, &image_id)
                    .await?
            }
        };
        self.pin_manual_bytes(album_id, bytes).await
    }

    /// Validate and pin uploaded image bytes as the album's manual cover.
    pub async fn upload_cover(
        &self,
        album_id: &str,
        bytes: Vec<u8>,
    ) -> Result<AlbumCoverState, CoverError> {
        self.pin_manual_bytes(album_id, bytes).await
    }

    /// Clear `source = 'manual'`, re-sweep automatic local art for this single
    /// album with a monotonic version bump, and opportunistically prune orphan
    /// manual cover blobs.
    pub async fn reset_to_automatic(&self, album_id: &str) -> Result<AlbumCoverState, CoverError> {
        let snapshot = self.load_album_snapshot(album_id).await?;
        let has_mbid = normalized_mbid(snapshot.context.release_mbid.as_deref()).is_some()
            || normalized_mbid(snapshot.context.release_group_mbid.as_deref()).is_some();
        let now_ms = crate::clock::ms(self.clock.now_secs());
        let id = album_id.to_owned();

        let deleted_manual = self
            .db
            .write(Lane::Foreground, "reset_manual_album_cover", move |tx| {
                let exists: bool =
                    tx.query_row(sql::LIVE_ALBUM_EXISTS.text(), params![&id], |r| r.get(0))?;
                if !exists {
                    return Err(CoverError::NotFound);
                }
                tx.execute(sql::BUMP_ARTWORK_CHECK_VERSION.text(), params![&id, now_ms])?;
                let deleted = tx.execute(sql::DELETE_MANUAL_ARTWORK.text(), params![&id])?;
                Ok(deleted > 0)
            })
            .await?;

        let scan_store = Arc::clone(&self.scan_store);
        let manual_covers = self.manual_covers.clone();
        let db = self.db.clone();
        let album_id_owned = album_id.to_owned();
        let refreshed = tokio::task::spawn_blocking(move || {
            let track_files: Vec<TrackFile> = snapshot.tracks.into_iter().map(|t| t.file).collect();
            let unshared_refs: Vec<&Path> = snapshot
                .unshared_dirs
                .iter()
                .map(PathBuf::as_path)
                .collect();
            let shared_refs: Vec<&Path> =
                snapshot.shared_dirs.iter().map(PathBuf::as_path).collect();
            let resweep = scan_store.refresh_single_album_artwork(
                &album_id_owned,
                &track_files,
                &unshared_refs,
                &snapshot.all_dirs,
                &shared_refs,
            );
            if deleted_manual && let Err(error) = prune_orphans_blocking(&db, &manual_covers) {
                tracing::warn!(%error, "manual cover orphan prune skipped after reset");
            }
            resweep
        })
        .await
        .map_err(|err| CoverError::Internal(format!("reset resweep panicked: {err}")))?
        .map_err(|err| CoverError::Internal(format!("reset resweep failed: {err}")))?;

        Ok(match refreshed {
            Some(row) => AlbumCoverState {
                album_id: album_id.to_owned(),
                source: ActiveCoverSource::from_db(Some(row.source.as_str()), has_mbid),
                is_manual: row.source == "manual",
                cover_version: Some(row.version),
                content_hash: row.content_hash,
            },
            None => AlbumCoverState {
                album_id: album_id.to_owned(),
                source: if has_mbid {
                    ActiveCoverSource::Remote
                } else {
                    ActiveCoverSource::None
                },
                is_manual: false,
                cover_version: None,
                content_hash: None,
            },
        })
    }

    async fn pin_manual_bytes(
        &self,
        album_id: &str,
        bytes: Vec<u8>,
    ) -> Result<AlbumCoverState, CoverError> {
        let db = self.db.clone();
        let manual_covers = self.manual_covers.clone();
        let now_ms = crate::clock::ms(self.clock.now_secs());
        let id = album_id.to_owned();

        tokio::task::spawn_blocking(move || {
            // Validate strictly before touching disk or database.
            let _validated = validate_upload_image(&bytes)?;

            // Confirm the album exists before writing any blob so 404 requests
            // never leave unreferenced files on disk; the write transaction
            // re-checks existence for TOCTOU safety.
            let album_exists: bool = db.read_blocking("manual_cover_album_exists", |conn| {
                Ok::<_, DbError>(conn.query_row(
                    sql::LIVE_ALBUM_EXISTS.text(),
                    params![&id],
                    |row| row.get(0),
                )?)
            })?;
            if !album_exists {
                return Err(CoverError::NotFound);
            }

            // Hold shared lock across blob put AND DB commit so an orphan sweep
            // cannot delete the new blob before its referencing row commits.
            let hold = manual_covers
                .hold_shared()
                .map_err(|err| CoverError::Internal(format!("manual covers lock: {err}")))?;
            let (locator, sha256) = manual_covers
                .put(&hold, &bytes)
                .map_err(|err| CoverError::Internal(format!("manual covers put: {err}")))?;

            let (version, replaced_old_manual) =
                db.write_blocking(Lane::Foreground, "set_manual_album_cover", |tx| {
                    let exists: bool =
                        tx.query_row(sql::LIVE_ALBUM_EXISTS.text(), params![&id], |row| {
                            row.get(0)
                        })?;
                    if !exists {
                        return Err(CoverError::NotFound);
                    }
                    let prior: Option<sql::ArtworkRowBrief> = tx
                        .prepare_cached(sql::ARTWORK_ROW_BRIEF.text())?
                        .query_row(params![&id], sql::ArtworkRowBrief::read)
                        .optional()?;
                    let replaced_old = prior.as_ref().is_some_and(|row| {
                        row.source == "manual"
                            && row.content_hash.as_deref() != Some(sha256.as_str())
                    });
                    tx.execute(
                        sql::SET_MANUAL_ARTWORK.text(),
                        params![&id, &locator, &sha256, now_ms],
                    )?;
                    tx.execute(sql::BUMP_ARTWORK_CHECK_VERSION.text(), params![&id, now_ms])?;
                    let updated: sql::ArtworkRowBrief = tx
                        .prepare_cached(sql::ARTWORK_ROW_BRIEF.text())?
                        .query_row(params![&id], sql::ArtworkRowBrief::read)?;
                    Ok((updated.version, replaced_old))
                })?;

            drop(hold);
            if replaced_old_manual && let Err(error) = prune_orphans_blocking(&db, &manual_covers) {
                tracing::warn!(%error, "manual cover orphan prune skipped after replace");
            }
            Ok(AlbumCoverState {
                album_id: id,
                source: ActiveCoverSource::Manual,
                is_manual: true,
                cover_version: Some(version),
                content_hash: Some(sha256),
            })
        })
        .await
        .map_err(|err| CoverError::Internal(format!("pin manual cover panicked: {err}")))?
    }

    async fn load_album_snapshot(&self, album_id: &str) -> Result<AlbumSnapshot, CoverError> {
        let id = album_id.to_owned();
        self.db
            .read("cover_picker_album_snapshot", move |conn| {
                // Read album context, tracks, and indexed folder sharing on one WAL snapshot.
                let Some(context) = conn
                    .prepare_cached(sql::ALBUM_COVER_CONTEXT.text())?
                    .query_row(params![&id], sql::AlbumCoverContextRow::read)
                    .optional()?
                else {
                    return Err(CoverError::NotFound);
                };
                let track_rows = conn
                    .prepare_cached(sql::ALBUM_INDEXED_TRACKS.text())?
                    .query_map(params![&id], sql::AlbumIndexedTrackRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;

                let mut tracks = Vec::with_capacity(track_rows.len());
                let mut dir_keys: HashMap<PathBuf, (String, String)> = HashMap::new();
                for row in track_rows {
                    let path = PathBuf::from(&row.file_path);
                    if let Some(parent) = path.parent() {
                        let rel_parent = Path::new(&row.relative_path)
                            .parent()
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default();
                        dir_keys
                            .entry(parent.to_path_buf())
                            .or_insert_with(|| (row.root_id.clone(), rel_parent));
                    }
                    tracks.push(AlbumTrack {
                        title: row.title,
                        track_number: row.track_number,
                        file: TrackFile {
                            id: row.id,
                            path,
                            relative_path: row.relative_path,
                            stat_revision: row.stat_revision,
                            size_bytes: row.file_size_bytes,
                        },
                    });
                }

                let raw_files: Vec<TrackFile> = tracks
                    .iter()
                    .map(|t| TrackFile {
                        id: t.file.id.clone(),
                        path: t.file.path.clone(),
                        relative_path: t.file.relative_path.clone(),
                        stat_revision: t.file.stat_revision.clone(),
                        size_bytes: t.file.size_bytes,
                    })
                    .collect();
                let all_dirs = album_dirs(&raw_files);
                // If album_dirs appended a shared disc parent (e.g. `Album` above `Album/CD1`),
                // derive its `(root_id, rel)` from one of its child dirs.
                for dir in &all_dirs {
                    if !dir_keys.contains_key(dir)
                        && let Some((root_id, child_rel)) = dir_keys
                            .iter()
                            .find(|(child, _)| child.parent() == Some(dir.as_path()))
                            .map(|(_, key)| key.clone())
                    {
                        let parent_rel = Path::new(&child_rel)
                            .parent()
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default();
                        dir_keys.insert(dir.clone(), (root_id, parent_rel));
                    }
                }

                let mut unshared_dirs = Vec::new();
                let mut shared_dirs = Vec::new();
                for dir in &all_dirs {
                    let is_shared = match dir_keys.get(dir) {
                        Some((root_id, rel)) if rel.is_empty() => conn.query_row(
                            sql::DIR_ROOT_HAS_OTHER_ALBUM.text(),
                            params![root_id, &context.title_folded],
                            |r| r.get::<_, bool>(0),
                        )?,
                        Some((root_id, rel)) => conn.query_row(
                            sql::DIR_HAS_OTHER_ALBUM.text(),
                            params![root_id, rel, &context.title_folded],
                            |r| r.get::<_, bool>(0),
                        )?,
                        None => true,
                    };
                    if is_shared {
                        shared_dirs.push(dir.clone());
                    } else {
                        unshared_dirs.push(dir.clone());
                    }
                }

                Ok(AlbumSnapshot {
                    context,
                    tracks,
                    all_dirs,
                    unshared_dirs,
                    shared_dirs,
                })
            })
            .await
    }

    async fn load_archive_candidates(
        &self,
        release_mbid: Option<&str>,
        release_group_mbid: Option<&str>,
    ) -> (ArchiveCandidateStatus, Vec<ArchiveCoverCandidate>) {
        let mut combined: Vec<ArchiveCoverCandidate> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut any_failed = false;

        let targets = [
            (EntityKind::Release, release_mbid),
            (EntityKind::ReleaseGroup, release_group_mbid),
        ];
        for (entity, maybe_mbid) in targets {
            let Some(mbid) = maybe_mbid else {
                continue;
            };
            match self
                .coverart
                .list_images_cached(&self.cache, entity, mbid, RequestPriority::UserInitiated)
                .await
            {
                Ok(images) => {
                    for img in images {
                        if seen_ids.insert(img.id.clone()) {
                            combined.push(ArchiveCoverCandidate {
                                entity,
                                image_id: img.id,
                                thumbnail_url: img.thumbnail_url,
                                front: img.front,
                                back: img.back,
                                types: img.types,
                                comment: img.comment,
                            });
                            if combined.len() >= MAX_INDEX_IMAGES {
                                break;
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, entity = entity.path(), "cover art archive image listing failed");
                    any_failed = true;
                }
            }
            if combined.len() >= MAX_INDEX_IMAGES {
                break;
            }
        }

        let status = if !combined.is_empty() {
            ArchiveCandidateStatus::Loaded
        } else if any_failed {
            ArchiveCandidateStatus::Unavailable
        } else {
            ArchiveCandidateStatus::Empty
        };
        (status, combined)
    }

    async fn download_archive_candidate(
        &self,
        album_id: &str,
        entity: EntityKind,
        image_id: &str,
    ) -> Result<Vec<u8>, CoverError> {
        let trimmed_id = image_id.trim();
        if trimmed_id.is_empty() {
            return Err(CoverError::InvalidInput(
                "Choose a valid Cover Art Archive image.".to_owned(),
            ));
        }
        let snapshot = self.load_album_snapshot(album_id).await?;
        let mbid = match entity {
            EntityKind::Release => normalized_mbid(snapshot.context.release_mbid.as_deref()),
            EntityKind::ReleaseGroup => {
                normalized_mbid(snapshot.context.release_group_mbid.as_deref())
            }
        }
        .ok_or_else(|| {
            CoverError::InvalidInput(
                "This album is not linked to that MusicBrainz entity.".to_owned(),
            )
        })?;

        let images: Vec<CaaImage> = self
            .coverart
            .list_images_cached(&self.cache, entity, &mbid, RequestPriority::UserInitiated)
            .await
            .map_err(|err| CoverError::ArchiveUnavailable(err.to_string()))?;
        let chosen = images
            .into_iter()
            .find(|img| img.id == trimmed_id)
            .ok_or(CoverError::NotFound)?;

        let fetched = self
            .coverart
            .fetch_image_url(
                &chosen.image_url,
                MAX_UPLOAD_BYTES,
                RequestPriority::UserInitiated,
            )
            .await
            .map_err(|err| match err {
                ProviderError::Payload { .. } => {
                    CoverError::InvalidInput("Selected archive image could not be used.".to_owned())
                }
                other => CoverError::ArchiveUnavailable(other.to_string()),
            })?
            .ok_or(CoverError::NotFound)?;

        Ok(fetched.bytes)
    }
}

fn normalized_mbid(raw: Option<&str>) -> Option<String> {
    raw.map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_valid_mbid(s))
}

fn inspect_local_candidates(
    snapshot: &AlbumSnapshot,
    manual_covers: &ManualCoversDir,
    has_mbid: bool,
) -> (
    ActiveCoverSummary,
    Vec<LocalCoverCandidate>,
    Vec<LocalCoverCandidate>,
) {
    let active_source =
        ActiveCoverSource::from_db(snapshot.context.art_source.as_deref(), has_mbid);
    let active_hash = snapshot.context.art_content_hash.as_deref();
    let active_locator = snapshot.context.art_locator.as_deref();

    // 1. Discover distinct embedded pictures in track order.
    let mut embedded: Vec<LocalCoverCandidate> = Vec::new();
    let mut embedded_by_hash: HashMap<String, usize> = HashMap::new();
    for track in &snapshot.tracks {
        let Ok(Some(bytes)) = read_track_art(&track.file) else {
            continue;
        };
        if bytes.len() as u64 > COVER_MAX_BYTES {
            continue;
        }
        let Some(meta) = probe_candidate_meta(&bytes) else {
            continue;
        };
        let hash = content_hash(&bytes);
        if let Some(&idx) = embedded_by_hash.get(&hash) {
            embedded[idx].track_count += 1;
            continue;
        }
        if embedded.len() >= MAX_EMBEDDED_CANDIDATES {
            continue;
        }
        let label = match track.track_number {
            Some(num) if !track.title.is_empty() => format!("Track {num} - {}", track.title),
            _ if !track.title.is_empty() => track.title.clone(),
            _ => "Embedded track cover".to_owned(),
        };
        let is_active = match active_source {
            ActiveCoverSource::Embedded => {
                active_locator == Some(track.file.id.as_str()) || active_hash == Some(hash.as_str())
            }
            ActiveCoverSource::Manual => active_hash == Some(hash.as_str()),
            _ => false,
        };
        embedded_by_hash.insert(hash.clone(), embedded.len());
        embedded.push(LocalCoverCandidate {
            id: track.file.id.clone(),
            label,
            track_count: 1,
            width: meta.width,
            height: meta.height,
            format: meta.format.to_owned(),
            byte_size: meta.byte_size,
            content_hash: hash,
            is_active,
        });
    }
    for cand in &mut embedded {
        if cand.track_count > 1 {
            cand.label = format!("{} tracks", cand.track_count);
        }
    }

    // 2. Discover distinct unshared folder images (prioritizing COVER_STEMS).
    let mut folder: Vec<LocalCoverCandidate> = Vec::new();
    let mut folder_hashes: HashSet<String> = HashSet::new();
    for (dir_idx, dir) in snapshot.unshared_dirs.iter().enumerate() {
        let Some(root) = library_root_for_dir(&snapshot.tracks, dir) else {
            continue;
        };
        let files = list_dir_image_files(dir);
        for (file_name, path) in files.into_iter().take(MAX_FOLDER_FILES_PROBED) {
            if folder.len() >= MAX_FOLDER_CANDIDATES {
                break;
            }
            let Ok(Some(bytes)) = read_listed_image(&root, &path) else {
                continue;
            };
            let Some(meta) = probe_candidate_meta(&bytes) else {
                continue;
            };
            let hash = content_hash(&bytes);
            if !folder_hashes.insert(hash.clone()) {
                continue;
            }
            let is_active = match active_source {
                ActiveCoverSource::Folder => {
                    active_locator == path.to_str() || active_hash == Some(hash.as_str())
                }
                ActiveCoverSource::Manual => active_hash == Some(hash.as_str()),
                _ => false,
            };
            folder.push(LocalCoverCandidate {
                id: format!("{dir_idx}:{file_name}"),
                label: file_name,
                track_count: 0,
                width: meta.width,
                height: meta.height,
                format: meta.format.to_owned(),
                byte_size: meta.byte_size,
                content_hash: hash,
                is_active,
            });
        }
    }

    // 3. Build active cover metadata (probing manual blob on disk when manual).
    let mut active = ActiveCoverSummary {
        source: active_source,
        is_manual: active_source == ActiveCoverSource::Manual,
        cover_version: snapshot.context.art_version,
        content_hash: snapshot.context.art_content_hash.clone(),
        width: None,
        height: None,
        format: None,
        byte_size: None,
        locator_label: None,
    };

    match active_source {
        ActiveCoverSource::Manual => {
            if let Some(locator) = active_locator.filter(|l| parse_locator(l).is_some())
                && let Ok(file) = manual_covers.open_beneath(locator)
            {
                let mut bytes = Vec::new();
                if file
                    .take((MAX_UPLOAD_BYTES as u64) + 1)
                    .read_to_end(&mut bytes)
                    .is_ok()
                    && bytes.len() <= MAX_UPLOAD_BYTES
                    && let Some(meta) = probe_candidate_meta(&bytes)
                {
                    active.width = Some(meta.width);
                    active.height = Some(meta.height);
                    active.format = Some(meta.format.to_owned());
                    active.byte_size = Some(meta.byte_size);
                }
            }
        }
        ActiveCoverSource::Folder => {
            if let Some(cand) = folder.iter().find(|c| c.is_active) {
                active.width = Some(cand.width);
                active.height = Some(cand.height);
                active.format = Some(cand.format.clone());
                active.byte_size = Some(cand.byte_size);
                active.locator_label = Some(cand.label.clone());
            } else if let Some(locator) = active_locator {
                active.locator_label = Path::new(locator)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToOwned::to_owned);
            }
        }
        ActiveCoverSource::Embedded => {
            if let Some(cand) = embedded.iter().find(|c| c.is_active) {
                active.width = Some(cand.width);
                active.height = Some(cand.height);
                active.format = Some(cand.format.clone());
                active.byte_size = Some(cand.byte_size);
                active.locator_label = Some(cand.label.clone());
            }
        }
        ActiveCoverSource::Remote | ActiveCoverSource::None => {}
    }

    (active, embedded, folder)
}

fn read_local_candidate(
    snapshot: &AlbumSnapshot,
    kind: LocalCoverKind,
    locator: &str,
) -> Result<LocalPreviewBytes, CoverError> {
    let bytes = match kind {
        LocalCoverKind::Embedded => {
            let track = snapshot
                .tracks
                .iter()
                .find(|t| t.file.id == locator)
                .ok_or(CoverError::NotFound)?;
            read_track_art(&track.file)
                .map_err(|_| CoverError::NotFound)?
                .filter(|b| b.len() as u64 <= COVER_MAX_BYTES)
                .ok_or(CoverError::NotFound)?
        }
        LocalCoverKind::Folder => {
            let (idx_raw, file_name) = locator.split_once(':').ok_or_else(|| {
                CoverError::InvalidInput("Invalid folder candidate id.".to_owned())
            })?;
            let dir_idx: usize = idx_raw
                .parse()
                .map_err(|_| CoverError::InvalidInput("Invalid folder candidate id.".to_owned()))?;
            if file_name.is_empty() || file_name.contains('/') || file_name.contains('\\') {
                return Err(CoverError::InvalidInput(
                    "Invalid folder candidate id.".to_owned(),
                ));
            }
            let dir = snapshot
                .unshared_dirs
                .get(dir_idx)
                .ok_or(CoverError::NotFound)?;
            let root = library_root_for_dir(&snapshot.tracks, dir).ok_or(CoverError::NotFound)?;
            // Match strictly against live regular directory entries (never join raw client text).
            let (_, matched_path) = list_dir_image_files(dir)
                .into_iter()
                .find(|(name, _)| name == file_name)
                .ok_or(CoverError::NotFound)?;
            read_listed_image(&root, &matched_path)
                .map_err(|_| CoverError::NotFound)?
                .ok_or(CoverError::NotFound)?
        }
    };

    let meta = probe_candidate_meta(&bytes)
        .ok_or_else(|| CoverError::InvalidInput("Unsupported or unreadable image.".to_owned()))?;
    let hash = content_hash(&bytes);
    Ok(LocalPreviewBytes {
        bytes,
        content_type: meta.mime,
        content_hash: hash,
    })
}

fn library_root_for_dir(tracks: &[AlbumTrack], dir: &Path) -> Option<PathBuf> {
    tracks
        .iter()
        .filter_map(|t| t.file.file())
        .map(|f| f.root().to_path_buf())
        .find(|root| dir.starts_with(root))
}

fn list_dir_image_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(usize, usize, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() {
            continue;
        }
        let path = entry.path();
        let Some(file_name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let Some(ext_rank) = ext
            .as_deref()
            .and_then(|e| COVER_EXTENSIONS.iter().position(|allowed| *allowed == e))
        else {
            continue;
        };
        let stem_lower = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let stem_rank = COVER_STEMS
            .iter()
            .position(|stem| *stem == stem_lower)
            .unwrap_or(COVER_STEMS.len());
        found.push((stem_rank, ext_rank, file_name, path));
    }
    found.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.to_ascii_lowercase().cmp(&b.2.to_ascii_lowercase()))
    });
    found
        .into_iter()
        .map(|(_, _, name, path)| (name, path))
        .collect()
}

fn prune_orphans_blocking(db: &Db, manual_covers: &ManualCoversDir) -> Result<usize, CoverError> {
    let Some(hold) = manual_covers
        .try_hold_exclusive()
        .map_err(|err| CoverError::Internal(format!("manual covers exclusive lock: {err}")))?
    else {
        return Ok(0);
    };
    let referenced: HashSet<String> = db.read_blocking("manual_cover_hashes", |conn| {
        let mut stmt = conn.prepare_cached(sql::ALL_MANUAL_COVER_HASHES.text())?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        Ok::<_, DbError>(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
    })?;

    let mut removed = 0usize;
    for shard in shard_names() {
        let entries = manual_covers
            .shard(&shard)
            .map_err(|err| CoverError::Internal(format!("manual covers shard read: {err}")))?;
        for temp in &entries.temps {
            let _ = manual_covers.remove_temp(&hold, temp);
        }
        for sha256 in entries.blobs {
            if !referenced.contains(&sha256)
                && manual_covers
                    .remove(&hold, &sha256)
                    .map_err(|err| CoverError::Internal(format!("manual cover remove: {err}")))?
            {
                removed += 1;
            }
        }
    }
    Ok(removed)
}
