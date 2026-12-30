//! Local album art: the rows the library scan records, and the files
//! behind them.
//!
//! The scan stores a reference per album in `local_album_artwork`: the path
//! of a folder image, or the id of the track whose tags hold the picture,
//! plus the hash of the image bytes and a version that goes up when the
//! hash changes. This module looks those rows up, stats the files behind
//! them and reads the bytes back.
//! Only `folder`, `embedded`, and `manual` rows are served from here; other
//! sources (including legacy remote rows) have no local bytes to read.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension as _, params};

use droppedneedle_kernel::beneath::{RootLinks, open_file_beneath};
use droppedneedle_kernel::db::manual_covers::{ManualCoversDir, parse_locator};
use droppedneedle_kernel::db::statement::Statement;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_library::scan::{exact_stat_revision, mtime_ns_from_metadata};
use droppedneedle_library::tags::read_cover_art_from;
use droppedneedle_providers::coverart::sniff_image_content_type;

use super::sql;

pub(crate) use super::sql::art_tracks_column;

/// Folder images and embedded pictures larger than this are not served
/// (the scan uses the same bound).
const MAX_LOCAL_BYTES: u64 = 25 * 1024 * 1024;

/// One album's recorded local art.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalArt {
    /// Local album id.
    pub album_id: String,
    /// `folder` or `embedded`.
    pub source: String,
    /// Folder image path, or the file of the track holding the picture.
    pub path: PathBuf,
    /// The library folder the path was scanned under. Nothing is read
    /// without one.
    pub root: Option<PathBuf>,
    /// Hash of the bytes when the scan last read them.
    pub content_hash: Option<String>,
    /// Art version, bumped when the hash changes.
    pub version: i64,
    /// For a folder image, the indexed track of the album that placed it in
    /// its library folder (see [`LocalArt::stand_in`]).
    pub stand_in_track: Option<PathBuf>,
}

impl LocalArt {
    /// The embedded picture standing in for a folder image that cannot be
    /// read, as when it was deleted after the scan recorded it: the
    /// picture in the tags of [`Self::stand_in_track`]. One track is read,
    /// not every one, so a stale row costs one file open until the scan
    /// records the album again.
    pub fn stand_in(&self) -> Option<LocalArt> {
        Some(LocalArt {
            source: "embedded".to_owned(),
            path: self.stand_in_track.clone()?,
            content_hash: None,
            stand_in_track: None,
            ..self.clone()
        })
    }
}

/// What an album knows about its art and identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumArtContext {
    /// Release group the album is identified as, if any.
    pub release_group_mbid: Option<String>,
    /// Local art the scan recorded, if any.
    pub local: Option<LocalArt>,
}

/// A live local album's MusicBrainz identities and whether it has servable
/// local art (folder image or embedded art on an indexed track).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumCoverIdentities {
    /// Release MBID linked to the album, if any.
    pub release_mbid: Option<String>,
    /// Release-group MBID linked to the album, if any.
    pub release_group_mbid: Option<String>,
    /// Whether the album has servable local art.
    pub has_local_art: bool,
}

/// Lookups over the catalog tables.
#[derive(Debug, Clone)]
pub struct LocalArtwork {
    db: Db,
    manual_covers: ManualCoversDir,
}

/// The library folder `path` was scanned under, with the track that says
/// so: the first track in `tracks` (from [`art_tracks_column`]) whose
/// folder holds it. A track's folder is its file less as many components
/// as its relative path has, as the scan works it out: the two can be
/// spelled in different Unicode forms, so their lengths say nothing.
pub(crate) fn library_folder(path: &Path, tracks: Option<&str>) -> Option<(PathBuf, PathBuf)> {
    let tracks: Vec<(Option<String>, Option<String>)> =
        match serde_json::from_str(tracks.unwrap_or("[]")) {
            Ok(tracks) => tracks,
            Err(error) => {
                tracing::warn!(%error, "local art tracks unreadable");
                return None;
            }
        };
    tracks.into_iter().find_map(|track| {
        let (Some(file), Some(relative)) = track else {
            return None;
        };
        let depth = Path::new(&relative).components().count();
        let folder = Path::new(&file).ancestors().nth(depth)?;
        (depth > 0 && path.starts_with(folder))
            .then(|| (folder.to_path_buf(), PathBuf::from(&file)))
    })
}

impl LocalArtwork {
    /// Lookups over the database and its companion manual-covers directory.
    pub fn new(db: Db, manual_covers_dir: PathBuf) -> Self {
        Self {
            db,
            manual_covers: ManualCoversDir::new(manual_covers_dir),
        }
    }

    /// The album's identity and local art.
    pub async fn album(&self, album_id: &str) -> Result<Option<AlbumArtContext>, DbError> {
        let id = album_id.to_owned();
        let found = self
            .db
            .read("album art", move |conn| {
                // Read identity and artwork on one snapshot so both agree on
                // the same live album row and avoid a second pool checkout.
                let group: Option<Option<String>> = conn
                    .query_row(sql::ALBUM_GROUP.text(), params![&id], |row| row.get(0))
                    .optional()?;
                let Some(release_group_mbid) = group else {
                    return Ok::<_, DbError>(None);
                };
                let rows = conn
                    .prepare_cached(sql::ART_OF_ALBUM.text())?
                    .query_map(params![&id], sql::ArtColumns::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Some((release_group_mbid, rows)))
            })
            .await?;
        Ok(found.map(|(release_group_mbid, rows)| AlbumArtContext {
            release_group_mbid,
            local: self.servable_arts(rows).into_iter().next(),
        }))
    }

    /// A live album's MusicBrainz identities and whether it has servable local
    /// art. `Ok(None)` when the album does not exist or has been retired.
    pub async fn album_cover_identities(
        &self,
        album_id: &str,
    ) -> Result<Option<AlbumCoverIdentities>, DbError> {
        let id = album_id.to_owned();
        let row = self
            .db
            .read("album cover identities", move |conn| {
                let row = conn
                    .prepare_cached(sql::ALBUM_COVER_IDENTITIES.text())?
                    .query_row(params![id], sql::AlbumCoverIdentityRow::read)
                    .optional()?;
                Ok::<_, DbError>(row)
            })
            .await?;
        Ok(row.map(|row| AlbumCoverIdentities {
            release_mbid: row.release_mbid,
            release_group_mbid: row.release_group_mbid,
            has_local_art: row.has_local_art,
        }))
    }

    /// Local art of any album identified as this release group.
    pub async fn by_release_group(&self, mbid: &str) -> Result<Option<LocalArt>, DbError> {
        self.first("release group art", sql::ART_OF_GROUP, mbid)
            .await
    }

    /// Local art of any album identified as this exact release.
    pub async fn by_release(&self, mbid: &str) -> Result<Option<LocalArt>, DbError> {
        self.first("release art", sql::ART_OF_RELEASE, mbid).await
    }

    /// The art of a library artist's albums, which stands in for the
    /// artist's own picture: at most `limit` albums, one per distinct
    /// image, in [`sql::ART_OF_ARTIST`]'s order.
    pub async fn by_artist(&self, artist_id: &str, limit: usize) -> Result<Vec<LocalArt>, DbError> {
        let mut arts = self
            .servable("artist art", sql::ART_OF_ARTIST, artist_id)
            .await?;
        let mut seen = std::collections::HashSet::new();
        arts.retain(|art| {
            art.content_hash
                .as_ref()
                .is_none_or(|hash| seen.insert(hash.clone()))
        });
        arts.truncate(limit);
        Ok(arts)
    }

    /// First servable row of a lookup.
    async fn first(
        &self,
        name: &'static str,
        statement: Statement,
        value: &str,
    ) -> Result<Option<LocalArt>, DbError> {
        Ok(self
            .servable(name, statement, value)
            .await?
            .into_iter()
            .next())
    }

    /// The servable rows of a lookup, in its order: a local source with a
    /// path.
    async fn servable(
        &self,
        name: &'static str,
        statement: Statement,
        value: &str,
    ) -> Result<Vec<LocalArt>, DbError> {
        let value = value.to_owned();
        let rows = self
            .db
            .read(name, move |conn| {
                let rows = conn
                    .prepare_cached(statement.text())?
                    .query_map(params![value], sql::ArtColumns::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>(rows)
            })
            .await?;
        Ok(self.servable_arts(rows))
    }

    /// Filter SQL rows down to servable local art entries (`manual`, `folder`,
    /// or `embedded` with a path) and compute each row's confined root.
    fn servable_arts(&self, rows: Vec<sql::ArtColumns>) -> Vec<LocalArt> {
        let mut arts = Vec::new();
        for row in rows {
            if row.source == "manual" {
                let Some(locator) = row
                    .path
                    .as_deref()
                    .filter(|loc| parse_locator(loc).is_some())
                else {
                    continue;
                };
                arts.push(LocalArt {
                    album_id: row.album_id,
                    source: row.source,
                    path: self.manual_covers.path().join(locator),
                    root: Some(self.manual_covers.path().to_path_buf()),
                    content_hash: row.content_hash,
                    version: row.version,
                    stand_in_track: None,
                });
                continue;
            }
            let (true, Some(path)) = (row.source == "folder" || row.source == "embedded", row.path)
            else {
                continue;
            };
            let path = PathBuf::from(path);
            let (root, track) = library_folder(&path, row.tracks.as_deref()).unzip();
            arts.push(LocalArt {
                album_id: row.album_id,
                stand_in_track: track.filter(|_| row.source == "folder"),
                source: row.source,
                root,
                path,
                content_hash: row.content_hash,
                version: row.version,
            });
        }
        arts
    }
}

/// Open the file behind a local art row beneath its confined root. Manual
/// covers validate their `<shard>/<sha256>` locator via `ManualCoversDir::open_beneath`;
/// folder and embedded art open beneath their library folder (`RootLinks::Follow`).
/// `None`, logged, when there is no root or the open fails. Blocking.
fn open_art(source: &str, root: Option<&Path>, path: &Path) -> Option<File> {
    if source == "manual" {
        let root = root?;
        let locator = path.strip_prefix(root).ok()?.to_str()?;
        return match ManualCoversDir::new(root).open_beneath(locator) {
            Ok(file) => Some(file),
            Err(error) => {
                tracing::debug!(%error, path = %path.display(), "manual cover art not read");
                None
            }
        };
    }
    match open_file_beneath(root?, path, RootLinks::Follow) {
        Ok(file) => Some(file),
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "local art not read");
            None
        }
    }
}

/// The first picture in the tags of the open audio file `file`.
fn embedded_picture(file: &File, path: &Path) -> Option<Vec<u8>> {
    match read_cover_art_from(file, path) {
        Ok(picture) => picture,
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "embedded art unreadable");
            None
        }
    }
}

/// The stat of the file behind a local art row (the folder image, or the
/// track holding the picture) in the scan's `size:mtime_ns` form, read
/// without following a link below the library folder. `None` when the
/// path is not a regular file.
pub async fn local_art_stamp(art: &LocalArt) -> Option<String> {
    let (source, root, path) = (art.source.clone(), art.root.clone(), art.path.clone());
    let stamp = tokio::task::spawn_blocking(move || {
        let meta = open_art(&source, root.as_deref(), &path)?.metadata().ok()?;
        Some(exact_stat_revision(
            meta.len(),
            mtime_ns_from_metadata(&meta),
        ))
    })
    .await;
    match stamp {
        Ok(stamp) => stamp,
        Err(error) => {
            tracing::error!(%error, "local art stat task failed");
            None
        }
    }
}

/// Read the image behind a local art row, on a blocking thread. `None`
/// when the file is gone, too large, not a raster image, or reached through
/// a link below its library folder.
pub async fn read_local_art(art: &LocalArt) -> Option<(Vec<u8>, &'static str)> {
    let (source, root, path) = (art.source.clone(), art.root.clone(), art.path.clone());
    let embedded = source == "embedded";
    let read = tokio::task::spawn_blocking(move || -> Option<Vec<u8>> {
        let file = open_art(&source, root.as_deref(), &path)?;
        if embedded {
            return embedded_picture(&file, &path)
                .filter(|bytes| bytes.len() as u64 <= MAX_LOCAL_BYTES);
        }
        let size = file.metadata().ok()?.len();
        if size == 0 || size > MAX_LOCAL_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(MAX_LOCAL_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() as u64 <= MAX_LOCAL_BYTES).then_some(bytes)
    })
    .await;
    let bytes = match read {
        Ok(bytes) => bytes?,
        Err(error) => {
            tracing::error!(%error, "local art read task failed");
            return None;
        }
    };
    let content_type = sniff_image_content_type(&bytes)?;
    Some((bytes, content_type))
}
