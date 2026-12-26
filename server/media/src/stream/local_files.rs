//! Which local files playback and downloads may serve, and where they live
//! on disk.
//!
//! Local stream keys and download ids are catalog track ids. Only files the
//! library catalog knows are ever served: a track row that is currently
//! streamable (`availability = 'indexed'`). The row's
//! root id and relative path are joined onto that root's configured
//! directory, and every read opens the file beneath that directory without
//! following a link below it (the directory itself is the admin's and may
//! be one). Nothing a caller sends ever becomes part of a path; ids only
//! select catalog rows.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rusqlite::{OptionalExtension as _, Row};

use droppedneedle_kernel::beneath::{RootLinks, met_a_link, open_file_beneath};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_library::scan::coordinator::{ResolverSource as _, SharedResolver};
use droppedneedle_library::scan::roots::RootRegistry;

use super::sql;

/// One catalog file playback or a download may serve.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogFile {
    /// Local track id.
    pub track_id: String,
    /// Library root the file was scanned under.
    pub root_id: String,
    /// Path relative to that root.
    pub relative_path: String,
    /// Absolute path recorded at scan time; used only when the root id is
    /// no longer configured.
    pub file_path: String,
    /// Track title, for the archive entry name.
    pub title: String,
    /// Disc number.
    pub disc_number: i64,
    /// Track number within the disc.
    pub track_number: i64,
    /// Audio format the scan read, e.g. `flac`.
    pub file_format: String,
    /// Source bitrate in kbps, when the scan read one.
    pub bitrate_kbps: Option<i64>,
    /// Length in seconds, when the scan read one.
    pub duration_seconds: Option<f64>,
}

/// An album and its streamable files, disc and track order.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumFiles {
    /// Album title.
    pub title: String,
    /// Album artist display name.
    pub artist_name: String,
    /// Streamable files.
    pub files: Vec<CatalogFile>,
}

/// Why a catalog file cannot be served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathRefusal {
    /// The file is gone from disk, or its root is not configured.
    Missing,
    /// The path leaves every library root, or meets a link below one.
    Outside,
    /// The file exists or could not be opened/stat'd due to an OS/FS fault
    /// (`EACCES`, `EIO`, `EMFILE`, etc.). Carries only the OS error kind,
    /// never a path.
    Unreadable(String),
}

/// A file on disk and the folder it is read beneath. Every read opens it
/// with [`LocatedFile::open`], which follows no link below the folder, so
/// a folder swapped for a link after the lookup is refused at the read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedFile {
    /// The folder the file is read beneath.
    pub root: PathBuf,
    /// The file, below `root`.
    pub path: PathBuf,
    /// Whether `root` itself may be reached through a link. Library reads
    /// follow it (a library folder as configured may be a link); plugin file
    /// streams and held playback refuse it, their roots being canonical paths
    /// they already resolved.
    pub links: RootLinks,
}

impl LocatedFile {
    /// Open the regular file for reading. Blocking.
    pub fn open(&self) -> std::io::Result<std::fs::File> {
        open_file_beneath(&self.root, &self.path, self.links)
    }
}

impl CatalogFile {
    /// A row read by `sql::TRACK_FILE` or `sql::ALBUM_FILES`.
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            track_id: row.get(0)?,
            root_id: row.get(1)?,
            relative_path: row.get(2)?,
            file_path: row.get(3)?,
            title: row.get(4)?,
            disc_number: row.get(5)?,
            track_number: row.get(6)?,
            file_format: row.get(7)?,
            bitrate_kbps: row.get(8)?,
            duration_seconds: row.get(9)?,
        })
    }
}

/// Catalog reads over the database's read pool.
#[derive(Clone)]
pub struct FileCatalog {
    db: Db,
}

/// Outcome of looking up and gating a local track for a restricted caller in
/// one pooled read.
#[derive(Debug, Clone, PartialEq)]
pub enum RestrictedTrack {
    /// The caller may play this streamable track.
    Allowed(CatalogFile),
    /// A local track the playback rule does not let the caller play.
    Refused,
    /// No local track has the id, or the caller may play the track but its
    /// file is not indexed.
    NotFound,
}

impl FileCatalog {
    /// Read from this database.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// One streamable track's file; the old id of a track that continued
    /// into another answers with that track's file. None for unknown,
    /// missing or excluded tracks.
    pub async fn track(&self, track_id: &str) -> Result<Option<CatalogFile>, DbError> {
        let track_id = track_id.to_owned();
        self.db
            .read("stream-track-file", move |conn| {
                Ok(conn
                    .prepare_cached(sql::TRACK_FILE.text())?
                    .query_row([track_id], CatalogFile::from_row)
                    .optional()?)
            })
            .await
    }

    /// Look up one track and enforce the playback rule for restricted person
    /// `user_id` at `now` (ms) in a single pooled read, resolving the track id
    /// once.
    pub async fn track_for_restricted(
        &self,
        user_id: &str,
        track_id: &str,
        now: i64,
    ) -> Result<RestrictedTrack, DbError> {
        let (user_id, track_id) = (user_id.to_owned(), track_id.to_owned());
        self.db
            .read("stream-track-restricted", move |conn| {
                Ok(track_for_restricted_on(conn, &user_id, &track_id, now)?)
            })
            .await
    }

    /// Look up one indexed track across candidate `(root_id, relative_path)`
    /// pairs and enforce the playback rule for restricted person `user_id` at
    /// `now` (ms) in a single pooled read. Unindexed, excluded, missing, or
    /// unknown paths return `Ok(None)`.
    pub async fn track_by_path_for_restricted(
        &self,
        user_id: &str,
        candidates: Vec<(String, String)>,
        now: i64,
    ) -> Result<Option<CatalogFile>, DbError> {
        if candidates.is_empty() {
            return Ok(None);
        }
        let user_id = user_id.to_owned();
        self.db
            .read("stream-plugin-track-restricted", move |conn| {
                // Share one WAL snapshot across the path lookup and playback
                // rule check so both observe the same catalog state.
                Ok(track_by_path_for_restricted_on(
                    conn,
                    &user_id,
                    &candidates,
                    now,
                )?)
            })
            .await
    }

    /// One album (a merged album answers for the album it merged into)
    /// with its streamable files. None when the album is unknown.
    pub async fn album(&self, album_id: &str) -> Result<Option<AlbumFiles>, DbError> {
        let album_id = album_id.to_owned();
        self.db
            .read("stream-album-files", move |conn| {
                Ok(album_with_id_on(conn, &album_id)?.map(|(_, album)| album))
            })
            .await
    }

    /// Like [`Self::album`], keeping only the tracks restricted person
    /// `user_id` may play at `now` (ms), in a single pooled read.
    pub async fn album_for_restricted(
        &self,
        user_id: &str,
        album_id: &str,
        now: i64,
    ) -> Result<Option<AlbumFiles>, DbError> {
        let (user_id, album_id) = (user_id.to_owned(), album_id.to_owned());
        self.db
            .read("stream-album-restricted", move |conn| {
                let Some((resolved_album_id, mut album)) = album_with_id_on(conn, &album_id)?
                else {
                    return Ok(None);
                };
                if !album.files.is_empty() && !owns_added_album(conn, &user_id, &resolved_album_id)?
                {
                    let ids: Vec<String> = album
                        .files
                        .iter()
                        .map(|file| file.track_id.clone())
                        .collect();
                    let allowed = may_play_on(conn, &user_id, &ids, now)?;
                    album.files.retain(|file| allowed.contains(&file.track_id));
                }
                Ok(Some(album))
            })
            .await
    }

    /// The keys among `keys` (stream keys or track ids) that person
    /// `user_id`, whose library is restricted, may play at `now` (ms): the
    /// playback rule, in one read ([`sql::MAY_PLAY`]).
    pub async fn may_play(
        &self,
        user_id: &str,
        keys: &[String],
        now: i64,
    ) -> Result<HashSet<String>, DbError> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        let (user_id, keys) = (user_id.to_owned(), keys.to_vec());
        self.db
            .read("stream-may-play", move |conn| {
                Ok(may_play_on(conn, &user_id, &keys, now)?)
            })
            .await
    }

    /// The album a MusicBrainz release group opens when it has a streamable
    /// track (the one the pages show), else the oldest live album with one
    /// identified as the release. Ids compare case-insensitively.
    pub async fn album_by_mbid(&self, mbid: &str) -> Result<Option<String>, DbError> {
        let needle = mbid.trim().to_lowercase();
        self.db
            .read("stream-album-by-mbid", move |conn| {
                for statement in [sql::ALBUM_BY_RELEASE_GROUP, sql::ALBUM_BY_RELEASE] {
                    let found = conn
                        .prepare_cached(statement.text())?
                        .query_row([&needle], |row| row.get::<_, String>(0))
                        .optional()?;
                    if found.is_some() {
                        return Ok(found);
                    }
                }
                Ok(None)
            })
            .await
    }
}

fn album_with_id_on(
    conn: &rusqlite::Connection,
    album_id: &str,
) -> rusqlite::Result<Option<(String, AlbumFiles)>> {
    let album = conn
        .prepare_cached(sql::ALBUM.text())?
        .query_row([album_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .optional()?;
    let Some((id, title, artist_name)) = album else {
        return Ok(None);
    };
    let mut query = conn.prepare_cached(sql::ALBUM_FILES.text())?;
    let files = query
        .query_map([&id], CatalogFile::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some((
        id,
        AlbumFiles {
            title,
            artist_name,
            files,
        },
    )))
}

fn owns_added_album(
    conn: &rusqlite::Connection,
    user_id: &str,
    album_id: &str,
) -> rusqlite::Result<bool> {
    Ok(conn
        .prepare_cached(sql::MAY_PLAY_OWN_ALBUM.text())?
        .query_row(rusqlite::params![user_id, album_id], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Evaluate the playback rule for an already-resolved track (`track_id`,
/// `album_id`, `indexed`) using three short-circuiting indexed statements so
/// the common own-library case opens only one B-tree cursor.
fn may_play_resolved_on(
    conn: &rusqlite::Connection,
    user_id: &str,
    track_id: &str,
    album_id: &str,
    indexed: bool,
    now: i64,
) -> rusqlite::Result<bool> {
    // Arm 1: the track's album is `added` in the caller's own library.
    if owns_added_album(conn, user_id, album_id)? {
        return Ok(true);
    }
    // Arm 2: placed in the queue of the live Jam the caller is currently in.
    if let Some(jam_id) = conn
        .prepare_cached(sql::USER_LIVE_JAM.text())?
        .query_row(rusqlite::params![user_id, now], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
    {
        let in_jam = conn
            .prepare_cached(sql::JAM_HAS_TRACK.text())?
            .query_row(
                rusqlite::params![jam_id, track_id, i64::from(indexed)],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if in_jam {
            return Ok(true);
        }
    }
    // Arm 3: in a readable playlist owned by someone else who may play it.
    // Fast covering check avoids opening 4 extra cursors when the track is not
    // in any playlist.
    let in_any_playlist = conn
        .prepare_cached(sql::TRACK_IN_ANY_PLAYLIST.text())?
        .query_row([track_id], |_| Ok(()))
        .optional()?
        .is_some();
    if !in_any_playlist {
        return Ok(false);
    }
    Ok(conn
        .prepare_cached(sql::MAY_PLAY_PLAYLIST.text())?
        .query_row(rusqlite::params![user_id, track_id, album_id], |_| Ok(()))
        .optional()?
        .is_some())
}

fn track_by_path_for_restricted_on(
    conn: &rusqlite::Connection,
    user_id: &str,
    candidates: &[(String, String)],
    now: i64,
) -> rusqlite::Result<Option<CatalogFile>> {
    let mut stmt = conn.prepare_cached(sql::TRACK_FILE_BY_PATH.text())?;
    for (root_id, relative_path) in candidates {
        let found = stmt
            .query_row(rusqlite::params![root_id, relative_path], |row| {
                Ok((CatalogFile::from_row(row)?, row.get::<_, String>(10)?))
            })
            .optional()?;
        if let Some((file, album_id)) = found {
            return if may_play_resolved_on(conn, user_id, &file.track_id, &album_id, true, now)? {
                Ok(Some(file))
            } else {
                Ok(None)
            };
        }
    }
    Ok(None)
}

fn path_candidates(registry: &RootRegistry, canonical_path: &Path) -> Vec<(String, String)> {
    let mut matched: Vec<(usize, String, PathBuf)> = registry
        .roots()
        .iter()
        .filter_map(|root| {
            let canonical_root = root.path.canonicalize().ok()?;
            let below = canonical_path.strip_prefix(&canonical_root).ok()?;
            if below.as_os_str().is_empty() {
                return None;
            }
            Some((
                canonical_root.components().count(),
                root.id.clone(),
                canonical_root,
            ))
        })
        .collect();
    matched.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let mut candidates = Vec::new();
    for (_, root_id, canonical_root) in matched {
        let nfc = droppedneedle_library::scan::inventory_key(canonical_path, &canonical_root);
        if !nfc.is_empty() {
            candidates.push((root_id.clone(), nfc.clone()));
        }
        if let Ok(below) = canonical_path.strip_prefix(&canonical_root) {
            let raw = droppedneedle_library::scan::text_safe_posix(below);
            if !raw.is_empty() && raw != nfc {
                candidates.push((root_id, raw));
            }
        }
    }
    candidates
}

fn track_for_restricted_on(
    conn: &rusqlite::Connection,
    user_id: &str,
    track_id: &str,
    now: i64,
) -> rusqlite::Result<RestrictedTrack> {
    let direct = conn
        .prepare_cached(sql::TRACK_FILE_BY_ID.text())?
        .query_row([track_id], |row| {
            Ok((
                CatalogFile::from_row(row)?,
                row.get::<_, String>(10)?,
                row.get::<_, String>(11)?,
            ))
        })
        .optional()?;
    let Some((file, album_id, availability)) = direct else {
        return Ok(RestrictedTrack::NotFound);
    };
    if availability == "indexed" {
        return if may_play_resolved_on(conn, user_id, &file.track_id, &album_id, true, now)? {
            Ok(RestrictedTrack::Allowed(file))
        } else {
            Ok(RestrictedTrack::Refused)
        };
    }
    if let Some((target_file, target_album_id)) = conn
        .prepare_cached(sql::TRACK_ALIAS_FILE.text())?
        .query_row([track_id], |row| {
            Ok((CatalogFile::from_row(row)?, row.get::<_, String>(10)?))
        })
        .optional()?
    {
        return if may_play_resolved_on(
            conn,
            user_id,
            &target_file.track_id,
            &target_album_id,
            true,
            now,
        )? {
            Ok(RestrictedTrack::Allowed(target_file))
        } else {
            Ok(RestrictedTrack::Refused)
        };
    }
    // Non-indexed track with no indexed continuation target: judge the
    // resolved row (alias target if any, else the row itself) so an allowed
    // missing track still reports NotFound while an unallowed one is Refused.
    let (resolved_id, resolved_album_id, resolved_indexed) = match conn
        .prepare_cached(sql::TRACK_ALIAS_PLAY_INFO.text())?
        .query_row([track_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)? == "indexed",
            ))
        })
        .optional()?
    {
        Some(target) => target,
        None => (file.track_id, album_id, false),
    };
    if may_play_resolved_on(
        conn,
        user_id,
        &resolved_id,
        &resolved_album_id,
        resolved_indexed,
        now,
    )? {
        Ok(RestrictedTrack::NotFound)
    } else {
        Ok(RestrictedTrack::Refused)
    }
}

/// Whether person `user_id` (restricted) may play one track key `key` at
/// `now` (ms), read in `conn`'s snapshot without JSON serialization or
/// `json_each`.
pub fn may_play_one_on(
    conn: &rusqlite::Connection,
    user_id: &str,
    key: &str,
    now: i64,
) -> rusqlite::Result<bool> {
    let direct = conn
        .prepare_cached(sql::TRACK_PLAY_INFO.text())?
        .query_row([key], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .optional()?;
    let Some((id, album_id, availability)) = direct else {
        return Ok(false);
    };
    if availability == "indexed" {
        return may_play_resolved_on(conn, user_id, &id, &album_id, true, now);
    }
    let (resolved_id, resolved_album_id, resolved_indexed) = match conn
        .prepare_cached(sql::TRACK_ALIAS_PLAY_INFO.text())?
        .query_row([key], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)? == "indexed",
            ))
        })
        .optional()?
    {
        Some(target) => target,
        None => (id, album_id, false),
    };
    may_play_resolved_on(
        conn,
        user_id,
        &resolved_id,
        &resolved_album_id,
        resolved_indexed,
        now,
    )
}

/// [`FileCatalog::may_play`] in `conn`'s snapshot: for a write that adds
/// songs for a restricted person, inside its own transaction.
pub fn may_play_on(
    conn: &rusqlite::Connection,
    user_id: &str,
    keys: &[String],
    now: i64,
) -> rusqlite::Result<HashSet<String>> {
    match keys {
        [] => Ok(HashSet::new()),
        [one] => {
            if may_play_one_on(conn, user_id, one, now)? {
                let mut set = HashSet::with_capacity(1);
                set.insert(one.clone());
                Ok(set)
            } else {
                Ok(HashSet::new())
            }
        }
        many => {
            let keys = serde_json::to_string(many)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?;
            conn.prepare_cached(sql::MAY_PLAY.text())?
                .query_map(rusqlite::params![user_id, keys, now], |row| row.get(0))?
                .collect()
        }
    }
}

/// `relative` joined onto `root`, refusing anything but plain components.
fn join_relative(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    let mut parts = 0;
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => {
                path.push(part);
                parts += 1;
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    (parts > 0).then_some(path)
}

/// A catalog file together with its already-opened regular-file handle and
/// `fstat` metadata from the confined open, so callers avoid re-opening the
/// path a second time.
#[derive(Debug)]
pub struct OpenedLocalFile {
    /// Catalog facts for the track.
    pub catalog: CatalogFile,
    /// Root and path beneath it.
    pub located: LocatedFile,
    /// Open regular-file handle verified beneath `located.root`.
    pub file: std::fs::File,
    /// `fstat` metadata read from `file`.
    pub metadata: std::fs::Metadata,
}

/// A catalog file and the library folder it is read beneath, proven to
/// open there as a regular file, together with the opened handle and its
/// `fstat` metadata. Blocking: touches the filesystem, so callers run it
/// off the async workers.
pub fn resolve_opened(
    registry: &RootRegistry,
    file: &CatalogFile,
) -> Result<(LocatedFile, std::fs::File, std::fs::Metadata), PathRefusal> {
    let located = match registry.resolve(&file.root_id) {
        Some(root) => LocatedFile {
            path: join_relative(&root.path, &file.relative_path).ok_or(PathRefusal::Outside)?,
            root: root.path.clone(),
            links: RootLinks::Follow,
        },
        // A root removed from settings keeps its rows until the next scan;
        // the recorded path still serves while it lies below a configured
        // library folder, and is read beneath that folder, so no link below
        // it is followed.
        None => {
            let path = PathBuf::from(&file.file_path);
            let root = registry
                .roots()
                .iter()
                .map(|root| root.path.clone())
                .find(|root| path.starts_with(root) && path != *root)
                .ok_or(PathRefusal::Outside)?;
            LocatedFile {
                root,
                path,
                links: RootLinks::Follow,
            }
        }
    };
    let opened = match located.open() {
        Ok(opened) => opened,
        Err(error) if met_a_link(&error) => return Err(PathRefusal::Outside),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
            ) =>
        {
            return Err(PathRefusal::Missing);
        }
        Err(error) => {
            tracing::warn!(
                track_id = %file.track_id,
                error_kind = %error.kind(),
                raw_os_error = ?error.raw_os_error(),
                "catalog file unreadable"
            );
            return Err(PathRefusal::Unreadable(error.kind().to_string()));
        }
    };
    let metadata = match opened.metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(PathRefusal::Missing);
        }
        Err(error) => {
            tracing::warn!(
                track_id = %file.track_id,
                error_kind = %error.kind(),
                raw_os_error = ?error.raw_os_error(),
                "catalog file metadata unreadable"
            );
            return Err(PathRefusal::Unreadable(error.kind().to_string()));
        }
    };
    Ok((located, opened, metadata))
}

/// A catalog file and the library folder it is read beneath, proven to
/// open there as a regular file. Blocking: touches the filesystem, so
/// callers run it off the async workers.
pub fn resolve(registry: &RootRegistry, file: &CatalogFile) -> Result<LocatedFile, PathRefusal> {
    resolve_opened(registry, file).map(|(located, _, _)| located)
}

/// Why a track id cannot be served from disk.
#[derive(Debug)]
pub enum LocateError {
    /// No streamable catalog track has this id.
    Unknown,
    /// The catalog knows the track, but its file cannot be served.
    Refused(PathRefusal),
    /// The database was busy or shutting down. Log-only text.
    Busy(String),
    /// The catalog read or the blocking task failed. Log-only text.
    Internal(String),
}

/// The library catalog plus the live root registry: everything needed to
/// turn a track id into a file on disk. Playback and downloads both go
/// through here, so the two can never disagree about which files are
/// reachable.
#[derive(Clone)]
pub struct LibraryFiles {
    catalog: FileCatalog,
    clock: Arc<dyn Clock>,
    roots: SharedResolver,
}

impl LibraryFiles {
    /// Catalog reads over `db`, paths resolved against `roots`, which is
    /// read again on every lookup so root changes apply without a restart.
    /// `clock` tells which Jams are live for the playback rule.
    pub fn new(db: Db, clock: Arc<dyn Clock>, roots: SharedResolver) -> Self {
        Self {
            catalog: FileCatalog::new(db),
            clock,
            roots,
        }
    }

    /// The keys among `keys` that `user_id` may play now (see
    /// [`FileCatalog::may_play`]): asked only for a person whose library
    /// is restricted.
    pub async fn may_play(
        &self,
        user_id: &str,
        keys: &[String],
    ) -> Result<HashSet<String>, DbError> {
        self.catalog
            .may_play(user_id, keys, self.clock.now_ms())
            .await
    }

    /// Look up one track and enforce the playback rule for restricted person
    /// `user_id` in one pooled read.
    pub async fn track_for_restricted(
        &self,
        user_id: &str,
        track_id: &str,
    ) -> Result<RestrictedTrack, DbError> {
        self.catalog
            .track_for_restricted(user_id, track_id, self.clock.now_ms())
            .await
    }

    /// Look up one canonical file path inside the live library roots and
    /// enforce the playback rule for restricted person `user_id`. Returns
    /// `Ok(None)` when the file is unindexed, excluded, missing, outside all
    /// configured roots, or refused by `MAY_PLAY`.
    pub async fn track_by_path_for_restricted(
        &self,
        user_id: &str,
        canonical_path: &Path,
    ) -> Result<Option<CatalogFile>, DbError> {
        let registry = self.registry();
        let canonical_path = canonical_path.to_path_buf();
        let candidates =
            tokio::task::spawn_blocking(move || path_candidates(&registry, &canonical_path))
                .await
                .map_err(|_| DbError::ReadPanicked {
                    operation: "stream-plugin-track-restricted".to_owned(),
                })?;
        self.catalog
            .track_by_path_for_restricted(user_id, candidates, self.clock.now_ms())
            .await
    }

    /// One album with only the streamable files restricted person `user_id`
    /// may play, in one pooled read.
    pub async fn album_for_restricted(
        &self,
        user_id: &str,
        album_id: &str,
    ) -> Result<Option<AlbumFiles>, DbError> {
        self.catalog
            .album_for_restricted(user_id, album_id, self.clock.now_ms())
            .await
    }

    /// The catalog reads.
    pub fn catalog(&self) -> &FileCatalog {
        &self.catalog
    }

    /// The root registry as configured right now.
    pub fn registry(&self) -> RootRegistry {
        self.roots.resolver().registry().clone()
    }

    /// Open a catalog file already read from the database, confined to the
    /// live library roots.
    pub async fn open_catalog_file(
        &self,
        catalog: CatalogFile,
    ) -> Result<OpenedLocalFile, LocateError> {
        let roots = self.roots.clone();
        tokio::task::spawn_blocking(move || {
            let registry = roots.resolver().registry().clone();
            resolve_opened(&registry, &catalog).map(|(located, file, metadata)| OpenedLocalFile {
                catalog,
                located,
                file,
                metadata,
            })
        })
        .await
        .map_err(|error| LocateError::Internal(error.to_string()))?
        .map_err(LocateError::Refused)
    }

    /// The file of one streamable catalog track, confined to the library
    /// roots and already opened, with the format, bitrate and length the
    /// scan read from it.
    pub async fn locate_track(&self, track_id: &str) -> Result<OpenedLocalFile, LocateError> {
        let catalog = self
            .catalog
            .track(track_id)
            .await
            .map_err(|error| match error {
                DbError::Busy { operation } => LocateError::Busy(operation),
                DbError::LaneClosed => LocateError::Busy("database closing".to_owned()),
                other => LocateError::Internal(other.to_string()),
            })?
            .ok_or(LocateError::Unknown)?;
        self.open_catalog_file(catalog).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_library::scan::models::EffectivePolicy;
    use droppedneedle_library::scan::roots::LibraryRoot;

    fn file(root_id: &str, relative: &str, absolute: &str) -> CatalogFile {
        CatalogFile {
            track_id: "t1".to_owned(),
            root_id: root_id.to_owned(),
            relative_path: relative.to_owned(),
            file_path: absolute.to_owned(),
            title: "Song".to_owned(),
            disc_number: 1,
            track_number: 1,
            file_format: "flac".to_owned(),
            bitrate_kbps: None,
            duration_seconds: None,
        }
    }

    #[test]
    fn only_files_inside_a_root_resolve() {
        let music = droppedneedle_kernel::test_support::ScratchDir::new("download-root")
            .expect("music dir");
        let elsewhere = droppedneedle_kernel::test_support::ScratchDir::new("download-other")
            .expect("other dir");
        std::fs::create_dir_all(music.path().join("Artist")).expect("album dir");
        std::fs::write(music.path().join("Artist/song.flac"), b"x").expect("song");
        std::fs::write(elsewhere.path().join("secret.flac"), b"x").expect("secret");
        let registry = RootRegistry::new(
            vec![LibraryRoot::new(
                "r1",
                music.path().to_path_buf(),
                EffectivePolicy::Automatic,
            )],
            true,
            "rev",
        );
        let outside = elsewhere.path().join("secret.flac");
        let outside = outside.to_string_lossy();

        assert!(resolve(&registry, &file("r1", "Artist/song.flac", "")).is_ok());
        assert_eq!(
            resolve(&registry, &file("r1", "../secret.flac", "")),
            Err(PathRefusal::Outside)
        );
        assert_eq!(
            resolve(&registry, &file("r1", "Artist/gone.flac", "")),
            Err(PathRefusal::Missing)
        );
        assert_eq!(
            resolve(&registry, &file("gone-root", "x", &outside)),
            Err(PathRefusal::Outside)
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                elsewhere.path().join("secret.flac"),
                music.path().join("Artist/link.flac"),
            )
            .expect("symlink");
            assert_eq!(
                resolve(&registry, &file("r1", "Artist/link.flac", "")),
                Err(PathRefusal::Outside),
                "a symlink out of the root is refused"
            );
        }
    }

    /// Nothing below a library folder is followed, even a link that stays
    /// inside it, and a folder swapped for a link after the lookup is
    /// refused when the file is read. The folder itself may be a link.
    #[test]
    fn a_linked_folder_below_a_root_is_never_served() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("download-linked").expect("dir");
        let base = scratch.path();
        let music = base.join("music");
        std::fs::create_dir_all(music.join("Artist/Album")).expect("album dir");
        std::fs::write(music.join("Artist/Album/song.flac"), b"x").expect("song");
        std::os::unix::fs::symlink(&music, base.join("alias")).expect("root link");
        let registry = RootRegistry::new(
            vec![LibraryRoot::new(
                "r1",
                base.join("alias"),
                EffectivePolicy::Automatic,
            )],
            true,
            "rev",
        );

        let located = resolve(&registry, &file("r1", "Artist/Album/song.flac", ""))
            .expect("a real folder, under a linked root, serves");
        std::os::unix::fs::symlink(music.join("Artist"), music.join("Linked")).expect("link");
        assert_eq!(
            resolve(&registry, &file("r1", "Linked/Album/song.flac", "")),
            Err(PathRefusal::Outside),
            "a link that stays inside the root is not followed"
        );
        let removed_root = base.join("alias/Linked");
        let removed_file = removed_root.join("Album/song.flac");
        assert_eq!(
            resolve(
                &registry,
                &file(
                    "gone-root",
                    "Album/song.flac",
                    &removed_file.to_string_lossy()
                )
            ),
            Err(PathRefusal::Outside),
            "a removed root's row is read beneath the configured folder, not through a link"
        );
        let kept_file = base.join("alias/Artist/Album/song.flac");
        assert!(
            resolve(
                &registry,
                &file("gone-root", "Album/song.flac", &kept_file.to_string_lossy())
            )
            .is_ok(),
            "a removed root's row under a real folder still serves"
        );

        std::fs::rename(music.join("Artist"), base.join("held")).expect("folder moves");
        std::os::unix::fs::symlink(base.join("held"), music.join("Artist")).expect("swap");
        assert!(
            located.open().is_err(),
            "a folder swapped for a link after the lookup is refused at the read"
        );
    }
}
