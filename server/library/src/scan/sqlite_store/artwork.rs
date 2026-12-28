//! Album art found on disk, recorded after each scan.
//!
//! [`SqliteScanStore::refresh_album_artwork`] walks the indexed albums and
//! records the cover each one has in `local_album_artwork`: an image in the
//! album folder first (`cover.jpg`, `folder.png`, ...), else the first
//! picture embedded in one of its tracks. Navidrome uses the same order. An
//! image in a folder holding tracks of albums with more than one title is
//! used for none of them.
//!
//! Only the reference is stored (the folder image path, or the id of the
//! track holding the picture) plus a hash of the image bytes. The hash is
//! the art's identity: the row's `version` goes up only when it changes, and
//! the cover URLs and compat ids carry that version so clients refetch new
//! art and keep caching unchanged art.
//!
//! Each album also gets a check row holding a signature of what was looked
//! at: its tracks' stat revisions, the modification times of its folders,
//! and the folder image's own size and time. Albums whose signature is
//! unchanged are skipped, so a scan that changed nothing costs one stat per
//! folder. Adding or replacing a folder image changes the folder's
//! modification time, which brings the album back in. An album whose folder
//! is shared with albums of another title also signs that folder's path, so
//! it is looked at again when the folder starts or stops being shared.
//!
//! An album with a track file that cannot be reached (its folder is away,
//! a share is unmounted, or a read fails) is left as it is, with no new
//! check row: only a file that was read says an album has no art. The scan
//! is what judges a track gone, and then the album comes back without it.
//!
//! Manual art is never touched. Provider rows (Cover Art Archive art kept
//! from v2) are replaced only when local art turns up.
//!
//! Versions never go backwards: the check row keeps the highest version
//! ever issued, so art that disappears and later comes back gets a new
//! version rather than one a client may still hold for older art.
//!
//! A sweep is a background chore and gives way to scans: it stops between
//! albums when `stop` says so (shutdown, or a scan was requested) and after
//! [`SWEEP_SLICE`] of reading (at least 50 albums), and reports itself
//! incomplete. Finished albums are
//! already saved, so the next sweep carries on from there.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{OptionalExtension as _, params};
use sha2::{Digest as _, Sha256};

use super::{Lane, RunStop, ScanStoreError, SqliteScanStore};
use crate::scan::models::ArtworkSource;
use crate::tags::TagsError;
use droppedneedle_providers::coverart::sniff_image_content_type;

/// Folder image names, most deliberate first, matched case-insensitively.
pub(crate) const COVER_STEMS: [&str; 5] = ["cover", "folder", "front", "album", "artwork"];
/// Folder image extensions.
pub(crate) const COVER_EXTENSIONS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
/// Folder images and embedded pictures larger than this are ignored.
pub(crate) const COVER_MAX_BYTES: u64 = 25 * 1024 * 1024;
/// Longest stretch one sweep runs before handing back to the scan loop.
pub const SWEEP_SLICE: std::time::Duration = std::time::Duration::from_secs(30);
/// Albums read per sweep at least before the slice may end it.
pub(super) const MIN_PER_SLICE: usize = 50;
/// Albums written per transaction, so the store lock is held briefly.
pub(super) const WRITE_BATCH: usize = 200;

/// What one sweep did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ArtworkSweep {
    /// Albums whose files changed and were looked at again.
    pub checked: usize,
    /// Albums whose recorded art was added or changed.
    pub changed: usize,
    /// Albums whose local art disappeared.
    pub cleared: usize,
    /// Albums left as they are because a file could not be reached or read.
    pub unreachable: usize,
    /// False when the sweep stopped early; run it again to finish.
    pub complete: bool,
}

/// One indexed track of an album, in album order.
pub(crate) struct TrackFile {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
    /// The path below the library folder the scan found it in.
    pub(crate) relative_path: String,
    pub(crate) stat_revision: String,
    /// The size the scan read.
    pub(crate) size_bytes: i64,
}

impl TrackFile {
    /// The track's file, read beneath its library folder.
    pub(crate) fn file(&self) -> Option<crate::tags::TrackFile<'_>> {
        crate::tags::TrackFile::in_library(&self.path, &self.relative_path)
    }
}

/// The art row an album has now.
struct CurrentArt {
    source: ArtworkSource,
    locator: Option<String>,
    content_hash: Option<String>,
}

/// Local art found for an album.
struct FoundArt {
    source: ArtworkSource,
    locator: String,
    content_hash: String,
    folder_image: Option<PathBuf>,
}

/// What looking for an album's art came to.
struct ArtSearch {
    found: Option<FoundArt>,
    /// A folder or file could not be read, so the answer may be incomplete.
    unread: bool,
}

/// One album's result, waiting to be written.
struct Checked {
    album_id: String,
    /// `None` when a file could not be read: the album is looked at again.
    signature: Option<String>,
    found: Option<FoundArt>,
}

/// Everything the art and lyrics sweeps read from the database up front,
/// in one read they share.
#[derive(Default)]
pub(super) struct Snapshot {
    /// Each album's id, folded title and tracks, in album order.
    pub(super) albums: Vec<(String, String, Vec<TrackFile>)>,
    current: HashMap<String, CurrentArt>,
    checks: HashMap<String, String>,
    pub(super) lyrics_checks: HashMap<String, String>,
}

impl SqliteScanStore {
    /// Record local album art for every album whose files changed since the
    /// last sweep. File reads happen outside the store lock; writes go in
    /// small transactions. `stop` is polled between albums so neither
    /// shutdown nor a requested scan waits for a large first sweep. A
    /// catalog that cannot be read is an error; a batch that cannot be
    /// written is logged and its albums are looked at again next sweep.
    pub fn refresh_album_artwork(
        &self,
        stop: &dyn Fn() -> bool,
    ) -> Result<ArtworkSweep, ScanStoreError> {
        Ok(self.sweep_artwork(&self.sweep_snapshot()?, stop))
    }

    /// The album art sweep over a snapshot already read.
    pub(super) fn sweep_artwork(
        &self,
        snapshot: &Snapshot,
        stop: &dyn Fn() -> bool,
    ) -> ArtworkSweep {
        // The slice clock starts at the first album that needs reading, so
        // the signature pass over unchanged albums never uses it up.
        let mut started: Option<std::time::Instant> = None;
        let mut sweep = ArtworkSweep {
            complete: true,
            ..ArtworkSweep::default()
        };
        let owners = FolderOwners::new(&snapshot.albums);
        let mut pending = Vec::new();
        for (album_id, title_folded, tracks) in &snapshot.albums {
            let slice_spent = started.is_some_and(|at| at.elapsed() >= SWEEP_SLICE)
                && sweep.checked + sweep.unreachable >= MIN_PER_SLICE;
            if stop() || slice_spent {
                sweep.complete = false;
                break;
            }
            let current = snapshot.current.get(album_id);
            if current.is_some_and(|art| art.source == ArtworkSource::Manual) {
                continue;
            }
            let dirs = album_dirs(tracks);
            // A folder holding albums of another title gives this album no image.
            let (shared, unshared): (Vec<&Path>, Vec<&Path>) = dirs
                .iter()
                .map(PathBuf::as_path)
                .partition(|dir| owners.is_shared(title_folded, dir));
            let current_folder = current
                .filter(|art| art.source == ArtworkSource::Folder)
                .and_then(|art| art.locator.as_deref())
                .map(Path::new);
            let signature = art_signature(tracks, &dirs, current_folder.as_slice(), &shared);
            if snapshot.checks.get(album_id) == Some(&signature) {
                continue;
            }
            started.get_or_insert_with(std::time::Instant::now);
            if any_file_away(tracks) {
                sweep.unreachable += 1;
                continue;
            }
            sweep.checked += 1;
            let ArtSearch { found, unread } = find_art(tracks, &unshared);
            // A failed read only stands aside for art that adds to an album
            // with none: an unreadable cover must not cost the embedded one.
            // The album is still looked at again, as fixing a file's
            // permissions leaves every time the signature reads alone.
            if unread {
                sweep.unreachable += 1;
                if found.is_none() || current.is_some() {
                    continue;
                }
            }
            // Sign with the image actually found, so the next sweep (which
            // signs with the stored folder image) sees the same value.
            let signature = (!unread)
                .then(|| art_signature(tracks, &dirs, found_folder(&found).as_slice(), &shared));
            pending.push(Checked {
                album_id: album_id.clone(),
                signature,
                found,
            });
            if pending.len() >= WRITE_BATCH {
                self.write_artwork(&mut pending, &snapshot.current, &mut sweep);
            }
        }
        self.write_artwork(&mut pending, &snapshot.current, &mut sweep);
        if sweep.checked > 0 {
            tracing::info!(
                checked = sweep.checked,
                changed = sweep.changed,
                cleared = sweep.cleared,
                complete = sweep.complete,
                "album art sweep finished"
            );
        }
        if sweep.unreachable > 0 {
            tracing::warn!(
                albums = sweep.unreachable,
                "album art sweep cleared nothing for albums with files it could not reach"
            );
        }
        sweep
    }

    pub(super) fn sweep_snapshot(&self) -> Result<Snapshot, ScanStoreError> {
        self.read_long(&RunStop::never(), "scan_sweep_snapshot", |conn| {
            Ok(sweep_snapshot(conn)?)
        })
    }

    /// Re-sweep automatic local art (`folder` then `embedded`) for one single
    /// album immediately after clearing a manual cover override. Always writes
    /// a version strictly greater than `local_album_artwork_checks.art_version`
    /// and returns whatever row is actually stored afterwards.
    pub(crate) fn refresh_single_album_artwork(
        &self,
        album_id: &str,
        tracks: &[TrackFile],
        unshared_dirs: &[&Path],
        all_dirs: &[PathBuf],
        shared_dirs: &[&Path],
    ) -> Result<Option<crate::covers::sql::ArtworkRowBrief>, ScanStoreError> {
        let read_current = |conn: &rusqlite::Connection| -> rusqlite::Result<
            Option<crate::covers::sql::ArtworkRowBrief>,
        > {
            conn.prepare_cached(crate::covers::sql::ARTWORK_ROW_BRIEF.text())?
                .query_row(params![album_id], crate::covers::sql::ArtworkRowBrief::read)
                .optional()
        };
        if tracks.is_empty() || any_file_away(tracks) {
            return self.read_long(&RunStop::never(), "cover_reset_read_current", |conn| {
                Ok(read_current(conn)?)
            });
        }
        let ArtSearch { found, unread } = find_art(tracks, unshared_dirs);
        if unread && found.is_none() {
            return self.read_long(&RunStop::never(), "cover_reset_read_current", |conn| {
                Ok(read_current(conn)?)
            });
        }
        let signature = (!unread).then(|| {
            art_signature(
                tracks,
                all_dirs,
                found_folder(&found).as_slice(),
                shared_dirs,
            )
        });
        let now = self.clock.now_secs();
        let now_ms = crate::clock::ms(now);
        self.write_once(Lane::Foreground, "cover_reset_resweep", |tx| {
            if let Some(found) = &found {
                tx.execute(
                    crate::scan::sql::WRITE_ARTWORK_ROW.text(),
                    params![
                        album_id,
                        found.source,
                        found.locator,
                        found.content_hash,
                        now_ms
                    ],
                )?;
            } else {
                tx.execute(
                    crate::scan::sql::DROP_FILE_ARTWORK.text(),
                    params![album_id],
                )?;
            }
            if let Some(sig) = &signature {
                tx.execute(
                    crate::scan::sql::WRITE_ARTWORK_CHECK.text(),
                    params![album_id, sig, now_ms],
                )?;
            }
            Ok(read_current(tx)?)
        })
    }

    /// Write one batch of results and clear it. A failed batch is logged
    /// and dropped; its albums carry no new check row, so the next sweep
    /// looks at them again.
    fn write_artwork(
        &self,
        pending: &mut Vec<Checked>,
        current: &HashMap<String, CurrentArt>,
        sweep: &mut ArtworkSweep,
    ) {
        if pending.is_empty() {
            return;
        }
        let now = self.clock.now_secs();
        let written = self.write_once(Lane::Background, "scan_album_art", |tx| {
            let mut changed = 0;
            let mut cleared = 0;
            for checked in pending.iter() {
                let existing = current.get(&checked.album_id);
                match &checked.found {
                    Some(found) => {
                        let same = existing.is_some_and(|art| {
                            art.source == found.source
                                && art.locator.as_deref() == Some(found.locator.as_str())
                                && art.content_hash.as_deref() == Some(found.content_hash.as_str())
                        });
                        if !same {
                            changed += tx.execute(
                                crate::scan::sql::WRITE_ARTWORK_ROW.text(),
                                params![
                                    checked.album_id,
                                    found.source,
                                    found.locator,
                                    found.content_hash,
                                    crate::clock::ms(now)
                                ],
                            )?;
                        }
                    }
                    None => {
                        cleared += tx.execute(
                            crate::scan::sql::DROP_FILE_ARTWORK.text(),
                            params![checked.album_id],
                        )?;
                    }
                }
                if let Some(signature) = &checked.signature {
                    tx.execute(
                        crate::scan::sql::WRITE_ARTWORK_CHECK.text(),
                        params![checked.album_id, signature, crate::clock::ms(now)],
                    )?;
                }
            }
            Ok((changed, cleared))
        });
        match written {
            Ok((changed, cleared)) => {
                sweep.changed += changed;
                sweep.cleared += cleared;
            }
            Err(error) => {
                tracing::warn!(%error, albums = pending.len(), "album art batch not saved; retried next sweep");
            }
        }
        pending.clear();
    }
}

/// Every live album's id, folded title and indexed tracks, in album order.
pub(super) fn album_tracks(
    conn: &rusqlite::Connection,
) -> rusqlite::Result<Vec<(String, String, Vec<TrackFile>)>> {
    let mut albums: Vec<(String, String, Vec<TrackFile>)> = Vec::new();
    let mut tracks = conn.prepare_cached(crate::scan::sql::ALBUM_TRACKS.text())?;
    let mut rows = tracks.query([])?;
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::AlbumTrackFile::read(row)?;
        let album_id = row.local_album_id;
        let title_folded = row.title_folded;
        let track = TrackFile {
            id: row.id,
            path: PathBuf::from(row.file_path),
            relative_path: row.relative_path,
            stat_revision: row.stat_revision,
            size_bytes: row.file_size_bytes,
        };
        match albums.last_mut() {
            Some((last, _, files)) if *last == album_id => files.push(track),
            _ => albums.push((album_id, title_folded, vec![track])),
        }
    }
    Ok(albums)
}

/// True when any of an album's indexed track files cannot be reached. A
/// missing file counts: a share that is down reads as an empty folder or
/// no folder at all, and only the scan judges a track gone. So does an
/// empty file where the scan read a size: a share can leave stubs behind.
pub(super) fn any_file_away(tracks: &[TrackFile]) -> bool {
    tracks
        .iter()
        .any(|track| match std::fs::symlink_metadata(&track.path) {
            Ok(meta) => meta.len() == 0 && track.size_bytes > 0,
            Err(_) => true,
        })
}

/// Folders an album's tracks live in, in track order. Disc folders
/// (`Album/CD1/...`) keep their art one level up, so when every track
/// folder shares one parent, that parent is probed last.
pub(crate) fn album_dirs(tracks: &[TrackFile]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for track in tracks {
        if let Some(parent) = track.path.parent()
            && !dirs.iter().any(|dir| dir == parent)
        {
            dirs.push(parent.to_path_buf());
        }
    }
    if dirs.len() > 1 {
        let mut parents = dirs.iter().filter_map(|dir| dir.parent());
        if let Some(first) = parents.next()
            && parents.all(|other| other == first)
            && first.file_name().is_some()
            && !dirs.iter().any(|dir| dir == first)
        {
            dirs.push(first.to_path_buf());
        }
    }
    dirs
}

/// The album title a folder's tracks belong to, or several titles sharing it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner<'a> {
    Title(&'a str),
    Shared,
}

impl<'a> Owner<'a> {
    /// The owner once `other` holds tracks in the same folder too.
    fn merge(self, other: Self) -> Self {
        if self == other { self } else { Self::Shared }
    }
}

/// Which album titles hold the tracks in each folder, and in each folder's
/// direct subfolders. Each map has one entry per folder, not per track.
struct FolderOwners<'a> {
    in_folder: HashMap<&'a Path, Owner<'a>>,
    in_subfolders: HashMap<&'a Path, Owner<'a>>,
}

impl<'a> FolderOwners<'a> {
    fn new(albums: &'a [(String, String, Vec<TrackFile>)]) -> Self {
        let mut in_folder = HashMap::new();
        for (_, title_folded, tracks) in albums {
            for folder in tracks.iter().filter_map(|track| track.path.parent()) {
                claim(&mut in_folder, folder, Owner::Title(title_folded.as_str()));
            }
        }
        let mut in_subfolders = HashMap::new();
        for (&folder, &owner) in &in_folder {
            if let Some(parent) = folder.parent() {
                claim(&mut in_subfolders, parent, owner);
            }
        }
        Self {
            in_folder,
            in_subfolders,
        }
    }

    /// True when albums with another title have tracks in `folder` or in one
    /// of its direct subfolders, so the folder's image is not
    /// `title_folded`'s alone.
    fn is_shared(&self, title_folded: &str, folder: &Path) -> bool {
        [self.in_folder.get(folder), self.in_subfolders.get(folder)]
            .into_iter()
            .flatten()
            .any(|owner| *owner != Owner::Title(title_folded))
    }
}

/// Records that `owner` holds tracks in `folder`, which makes the folder
/// shared when another owner already does.
fn claim<'a>(owners: &mut HashMap<&'a Path, Owner<'a>>, folder: &'a Path, owner: Owner<'a>) {
    owners
        .entry(folder)
        .and_modify(|seen| *seen = seen.merge(owner))
        .or_insert(owner);
}

/// Hash of what decides an album's art or lyrics: track ids and stat
/// revisions, folder modification times, and the size and time of each of
/// `files` (the folder image, or the `.lrc` files beside the tracks).
pub(super) fn album_signature(tracks: &[TrackFile], dirs: &[PathBuf], files: &[&Path]) -> String {
    let mut hasher = Sha256::new();
    for track in tracks {
        hasher.update(track.id.as_bytes());
        hasher.update([0]);
        hasher.update(track.stat_revision.as_bytes());
        hasher.update([0]);
    }
    for dir in dirs {
        hasher.update(dir.to_string_lossy().as_bytes());
        hasher.update(stat_stamp(dir).as_bytes());
    }
    for file in files {
        hasher.update(file.to_string_lossy().as_bytes());
        hasher.update(stat_stamp(file).as_bytes());
    }
    hex(&hasher.finalize())
}

/// The art signature: `album_signature`, plus the folders the album shares
/// with albums of another title. An album with no shared folder keeps
/// `album_signature`'s value, so an album that shares no folder is never
/// read again because of this rule.
fn art_signature(
    tracks: &[TrackFile],
    dirs: &[PathBuf],
    files: &[&Path],
    shared: &[&Path],
) -> String {
    let signature = album_signature(tracks, dirs, files);
    if shared.is_empty() {
        return signature;
    }
    let mut hasher = Sha256::new();
    hasher.update(signature.as_bytes());
    for folder in shared {
        hasher.update([0]);
        hasher.update(folder.to_string_lossy().as_bytes());
    }
    hex(&hasher.finalize())
}

/// `size:mtime_ns` of a path, or `missing`.
fn stat_stamp(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(meta) => {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |elapsed| elapsed.as_nanos());
            format!("{}:{mtime}", meta.len())
        }
        Err(_) => "missing".to_owned(),
    }
}

fn found_folder(found: &Option<FoundArt>) -> Option<&Path> {
    found.as_ref().and_then(|art| art.folder_image.as_deref())
}

/// Folder image from `dirs` first, then the first embedded picture.
fn find_art(tracks: &[TrackFile], dirs: &[&Path]) -> ArtSearch {
    let mut unread = false;
    if let Some((path, bytes)) = folder_image(tracks, dirs, &mut unread) {
        return ArtSearch {
            found: Some(FoundArt {
                source: ArtworkSource::Folder,
                locator: path.to_string_lossy().into_owned(),
                content_hash: content_hash(&bytes),
                folder_image: Some(path),
            }),
            unread,
        };
    }
    for track in tracks {
        match read_track_art(track) {
            Ok(Some(bytes))
                if bytes.len() as u64 <= COVER_MAX_BYTES
                    && sniff_image_content_type(&bytes).is_some() =>
            {
                return ArtSearch {
                    found: Some(FoundArt {
                        source: ArtworkSource::Embedded,
                        locator: track.id.clone(),
                        content_hash: content_hash(&bytes),
                        folder_image: None,
                    }),
                    unread,
                };
            }
            Ok(_) => {}
            Err(error) => {
                unread |= matches!(error, TagsError::Io { .. });
                tracing::debug!(%error, path = %track.path.display(), "embedded art read failed");
            }
        }
    }
    ArtSearch {
        found: None,
        unread,
    }
}

/// The first picture in a track file, opened beneath its library folder
/// without following a link. A FIFO or device fails rather than hanging
/// the sweep.
pub(crate) fn read_track_art(track: &TrackFile) -> Result<Option<Vec<u8>>, TagsError> {
    let path = track.path.as_path();
    let file = track
        .file()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
        .and_then(crate::tags::TrackFile::open)
        .map_err(|source| TagsError::Io {
            path: path.display().to_string(),
            source,
        })?;
    crate::tags::read_cover_art_from(&file, path)
}

/// The first readable raster image named like a cover in the folders.
/// `unread` is set when a folder or image could not be read. A folder no
/// track's library folder holds (above two library folders an album
/// spans) is not looked in. A folder that holds tracks of albums with more
/// than one title gives none of them its image, so callers pass only the
/// folders an album does not share.
fn folder_image(
    tracks: &[TrackFile],
    dirs: &[&Path],
    unread: &mut bool,
) -> Option<(PathBuf, Vec<u8>)> {
    for dir in dirs {
        let Some(root) = tracks
            .iter()
            .filter_map(TrackFile::file)
            .map(crate::tags::TrackFile::root)
            .find(|root| dir.starts_with(root))
        else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            *unread = true;
            continue;
        };
        let mut by_name: HashMap<String, PathBuf> = HashMap::new();
        for entry in entries {
            // Symlinks are never followed, as in the walk.
            match entry.and_then(|entry| Ok((entry.file_type()?, entry))) {
                Ok((kind, entry)) if kind.is_file() => {
                    by_name.insert(
                        entry.file_name().to_string_lossy().to_lowercase(),
                        entry.path(),
                    );
                }
                Ok(_) => {}
                Err(_) => *unread = true,
            }
        }
        for stem in COVER_STEMS {
            for extension in COVER_EXTENSIONS {
                let Some(path) = by_name.get(&format!("{stem}.{extension}")) else {
                    continue;
                };
                match read_listed_image(root, path) {
                    Ok(Some(bytes)) if sniff_image_content_type(&bytes).is_some() => {
                        return Some((path.clone(), bytes));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::debug!(%error, path = %path.display(), "folder art read failed");
                        *unread = true;
                    }
                }
            }
        }
    }
    None
}

/// The bytes of image `path`, listed as a regular file, opened beneath
/// library folder `root`. The open follows no link below it, so a file or
/// folder swapped for one after the listing is not read. `None` when it is
/// empty or too large, an error when it does not open or read.
pub(crate) fn read_listed_image(root: &Path, path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let file = crate::tags::TrackFile::new(root, path).open()?;
    let size = file.metadata()?.len();
    if size == 0 || size > COVER_MAX_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(COVER_MAX_BYTES + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= COVER_MAX_BYTES).then_some(bytes))
}

/// Hex SHA-256 of image bytes: the art's identity and cache key.
pub(crate) fn content_hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(digest: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// What the sweeps read up front, in one read.
fn sweep_snapshot(conn: &rusqlite::Connection) -> rusqlite::Result<Snapshot> {
    let mut snapshot = Snapshot {
        albums: album_tracks(conn)?,
        ..Snapshot::default()
    };
    let mut current = conn.prepare_cached(crate::scan::sql::ALL_ARTWORK.text())?;
    let mut rows = current.query([])?;
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::ArtworkRow::read(row)?;
        snapshot.current.insert(
            row.local_album_id,
            CurrentArt {
                source: row.source,
                locator: row.source_locator,
                content_hash: row.content_hash,
            },
        );
    }
    let mut checks = conn.prepare_cached(crate::scan::sql::ALL_ARTWORK_CHECKS.text())?;
    let mut rows = checks.query([])?;
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::AlbumCheck::read(row)?;
        snapshot.checks.insert(row.local_album_id, row.signature);
    }
    let mut checks = conn.prepare_cached(crate::scan::sql::ALL_LYRICS_CHECKS.text())?;
    let mut rows = checks.query([])?;
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::AlbumCheck::read(row)?;
        snapshot
            .lyrics_checks
            .insert(row.local_album_id, row.signature);
    }
    Ok(snapshot)
}
