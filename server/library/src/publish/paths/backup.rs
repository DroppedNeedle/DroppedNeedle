//! Recycle-bin backups, hidden staging names, collision folding, and ancestor casing cache.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use crate::publish::place::{self, PlaceError, PlacementMode, Seams};
use crate::publish::{HIDDEN_PREFIX, PublishError};
use crate::scan::fs::RECYCLE_BIN_DIRECTORY_NAME;

use super::io::{FileStat, copy_hashed, hash_regular_file};
use super::sandbox::message_name;

/// Move a set-aside file into its recycle bin entry after commit. The
/// file must still hold `sha256`, unless `known` (its identity when it was
/// hashed) still matches: then it is the file that was set aside, a move
/// on one disk does not read it again, and bytes changed in place since
/// (an edit that kept its size and modified time) go to the bin as they
/// are now, logged, rather than holding the move for good. A bin path
/// that already holds those bytes (an earlier attempt copied it there)
/// only drops the set-aside file, and a bin path holding anything else is
/// refused, never overwritten. The file goes in through
/// [`place::place_from_hidden`], so an entry that turns up after those
/// checks is not replaced either. On another filesystem the bytes are
/// copied under a temporary name with the file's permission bits, synced,
/// read back and checked against the bytes read, placed the same way, and
/// only then, with the folders above the copy on disk, is the set-aside
/// file removed. A copy that fails part way is removed. The folders
/// between `base`, which must already be there, and `recycle_to` are made
/// one level at a time, each a new folder or one that is not a link.
/// `mode` is the placement mode where `recycle_to` is; the caller has
/// checked that `recycle_to` is a place the file may go. True when the file is there
/// now; false when there was nothing left to move. Cheap checks come
/// first, so a retry while the bin cannot take the file reads nothing.
pub fn recycle_backup(
    mode: PlacementMode,
    seams: Seams,
    base: &Path,
    backup: &Path,
    recycle_to: &Path,
    sha256: &str,
    known: Option<FileStat>,
) -> Result<bool, PublishError> {
    let hash_of = |path: &Path| hash_regular_file(path).ok().map(|hashed| hashed.sha256);
    let changed = || {
        PublishError::Validation(
            format!(
                "set-aside file {} changed; it stays where it is",
                message_name(backup)
            )
            .into(),
        )
    };
    let backup_meta = match std::fs::symlink_metadata(backup) {
        Ok(meta) => meta,
        // An earlier attempt moved it in: the file set aside, by identity
        // (an edit before the move keeps it so), or the bytes read.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let moved_in = known.is_some_and(|known| {
                FileStat::read(recycle_to).is_ok_and(|now| known.same_moved(&now))
            });
            return Ok(moved_in || hash_of(recycle_to).as_deref() == Some(sha256));
        }
        Err(error) => return Err(PublishError::Io(error.to_string().into())),
    };
    if !backup_meta.file_type().is_file() {
        return Err(changed());
    }
    // The set-aside file itself, by identity: what it holds now is what
    // goes to the bin.
    let trusted = known.is_some_and(|known| known.same_moved(&FileStat::of(&backup_meta)));
    let parent = recycle_to
        .parent()
        .ok_or_else(|| PublishError::UnsafePath("recycle bin path has no folder".into()))?;
    if std::fs::symlink_metadata(recycle_to).is_ok() {
        // An earlier attempt copied it there. The set-aside file goes only
        // once the copy's folder and the one above it are synced.
        let held = hash_of(backup);
        let copied = hash_of(recycle_to);
        if held.is_some() && held == copied && (trusted || held.as_deref() == Some(sha256)) {
            crate::publish::journal::fsync_dir(parent)?;
            if let Some(above) = parent.parent() {
                crate::publish::journal::fsync_dir(above)?;
            }
            std::fs::remove_file(backup).map_err(PublishError::from)?;
            return Ok(true);
        }
        return Err(taken(recycle_to));
    }
    let made = make_below(base, parent).map_err(PublishError::from)?;
    let made_synced = sync_made(&made);
    // Whether the bytes read are the ones expected: a trusted file that
    // changed in place goes as it is now, logged.
    let check = |actual: &str| -> Result<(), PublishError> {
        if actual != sha256 {
            if !trusted {
                return Err(changed());
            }
            tracing::warn!(
                file = %message_name(backup),
                "a removed file changed in place after it was read; it goes to the recycle bin as it is now"
            );
        }
        Ok(())
    };
    if !trusted {
        check(&hash_regular_file(backup)?.sha256)?;
    }
    match place::place_with(mode, backup, recycle_to, seams) {
        Ok(_) => {}
        Err(PlaceError::Unsynced(error)) => {
            tracing::warn!(%error, "recycle bin folder sync failed");
        }
        // Another disk: the one case that copies. A failed sync keeps the
        // set-aside file, and the row stays pending.
        Err(PlaceError::CrossDevice) => {
            made_synced?;
            let bits = {
                use std::os::unix::fs::PermissionsExt as _;
                backup_meta.permissions().mode() & 0o777
            };
            copy_verified(backup, recycle_to, &check, bits, mode, seams)?;
            std::fs::remove_file(backup).map_err(PublishError::from)?;
            return Ok(true);
        }
        Err(error) => return Err(refused(error, recycle_to)),
    }
    if let Err(error) = made_synced {
        tracing::warn!(%error, "recycle bin folder sync failed");
    }
    Ok(true)
}

fn taken(recycle_to: &Path) -> PublishError {
    PublishError::Collision(
        format!("recycle bin entry {} is taken", message_name(recycle_to)).into(),
    )
}

fn refused(error: PlaceError, recycle_to: &Path) -> PublishError {
    match error {
        PlaceError::Collision => taken(recycle_to),
        PlaceError::Unavailable(_) | PlaceError::CrossDevice => PublishError::Cleanup(
            format!(
                "the recycle bin folder has no safe way to add {} without risking an overwrite",
                message_name(recycle_to)
            )
            .into(),
        ),
        other => PublishError::Io(other.to_string().into()),
    }
}

/// Copy `backup` to `recycle_to` on another disk in one streamed read:
/// under a hidden temporary name with permission bits `bits`, the bytes
/// read passed by `check`, synced and read back, then placed. A temp that
/// did not end up placed is ours, and goes.
fn copy_verified(
    backup: &Path,
    recycle_to: &Path,
    check: &dyn Fn(&str) -> Result<(), PublishError>,
    bits: u32,
    mode: PlacementMode,
    seams: Seams,
) -> Result<(), PublishError> {
    let temp = incoming_temp(recycle_to)
        .ok_or_else(|| PublishError::UnsafePath("recycle bin path has no folder".into()))?;
    let copied = (|| -> Result<(), PublishError> {
        let read = copy_hashed(backup, &temp, Some(bits))?;
        if seams.short_write {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&temp)
                .and_then(|file| file.set_len(read.size / 2))
                .map_err(PublishError::from)?;
            return Err(PublishError::Io("the copy stopped part way".into()));
        }
        check(&read.sha256)?;
        if hash_regular_file(&temp)?.sha256 != read.sha256 {
            return Err(PublishError::Cleanup(
                format!(
                    "the copy of {} did not read back the same",
                    message_name(recycle_to)
                )
                .into(),
            ));
        }
        let within = Seams {
            cross_device: false,
            ..seams
        };
        place::place_with(mode, &temp, recycle_to, within)
            .map(|_| ())
            .map_err(|error| refused(error, recycle_to))
    })();
    if copied.is_err()
        && let Err(error) = std::fs::remove_file(&temp)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(temp = %temp.display(), %error, "unfinished copy not removed");
    }
    copied
}

/// The hidden temp a copy into the bin across disks is written under,
/// beside `recycle_to`.
pub(crate) fn incoming_temp(recycle_to: &Path) -> Option<PathBuf> {
    Some(recycle_to.parent()?.join(format!(
        "{HIDDEN_PREFIX}incoming-{}",
        short_hash(&recycle_to.to_string_lossy())
    )))
}

/// Probe placement in `dir` through a handle on the folder itself, opened
/// without following a link: a folder that turned into a link after its
/// check is refused, not probed through.
#[cfg(target_os = "linux")]
pub(super) fn probe_held_dir(dir: &Path) -> std::io::Result<PlacementMode> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let held = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)?;
    let through = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
    Ok(place::probe(&through))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn probe_held_dir(dir: &Path) -> std::io::Result<PlacementMode> {
    Ok(place::probe(dir))
}

/// Make each missing folder from `base` down to `dir`, one level at a
/// time. `base` itself is never made: it must already be a folder. A name
/// already there must be a folder and not a link, so no part can turn
/// into a link and be followed. Answers the folders made, top first.
pub(super) fn make_below(base: &Path, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let below = dir.strip_prefix(base).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "folder is not inside its recycle bin",
        )
    })?;
    if !std::fs::metadata(base)?.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            "the recycle bin's folder is not a folder",
        ));
    }
    let mut cursor = base.to_path_buf();
    let mut made = Vec::new();
    for part in below.components() {
        let Component::Normal(name) = part else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "folder path is not plain names",
            ));
        };
        cursor.push(name);
        match std::fs::create_dir(&cursor) {
            Ok(()) => made.push(cursor.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = std::fs::symlink_metadata(&cursor)?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "something other than a folder holds a recycle bin folder's place",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(made)
}

/// Put each made folder's own entry on disk, by syncing the folder that
/// holds it.
pub(super) fn sync_made(made: &[PathBuf]) -> Result<(), PublishError> {
    for dir in made {
        if let Some(parent) = dir.parent() {
            crate::publish::journal::fsync_dir(parent)?;
        }
    }
    Ok(())
}

/// Fold a path component or relative path with Unicode NFC normalization
/// followed by full Unicode case-folding, so canonically equivalent or
/// differently cased names always compare equal across preview and apply.
pub fn fold_component(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let normalized: String = name.nfc().collect();
    caseless::default_case_fold_str(&normalized)
}

/// Unicode/case-fold collision key: NFC normalization plus full
/// casefold, so names that differ only by case or by canonically
/// equivalent sequences can never publish side by side.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CollisionKey(String);

/// Build the collision key for one root-relative destination.
pub fn collision_key(root_id: &str, relative: &str) -> CollisionKey {
    let folded = fold_component(relative);
    CollisionKey(format!("{root_id}\u{1f}{folded}"))
}

/// Bytes of a file's own name a hidden name carries.
const KEPT_NAME_MAX: usize = 64;

/// Worst-case UTF-8 byte length of a hidden staging temp filename created
/// beside `leaf` by `hidden_path` (`{HIDDEN_PREFIX}{hash}.{kept}.tmp.<ext>`),
/// always clamped to `<= 255` bytes.
pub fn worst_case_hidden_leaf_len(leaf: &str) -> usize {
    let ext_len = Path::new(leaf)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty())
        .map_or(3, |ext| 4 + ext.len());
    let max_ending = 255usize.saturating_sub(HIDDEN_PREFIX.len() + 16 + 1);
    let ending_len = ext_len.min(max_ending);
    let fixed = HIDDEN_PREFIX.len() + 16 + 2 + ending_len;
    let room = 255usize.saturating_sub(fixed);
    let kept = leaf.len().min(KEPT_NAME_MAX).min(room);
    if kept == 0 {
        HIDDEN_PREFIX.len() + 16 + 1 + ending_len
    } else {
        fixed + kept
    }
}

/// A hidden name beside `dest` for one journal: the reserved prefix, 16
/// hex characters hashed from the journal id, the start of the file's own
/// name, and the ending. The kept part lets a person tell which file a
/// leftover belongs to; it is cut at [`KEPT_NAME_MAX`] bytes and further
/// shortened (along with `ending` if unusually long) so the hidden filename
/// never exceeds the 255-byte component ceiling. A name that is not UTF-8
/// is carried lossily. A retry of the same journal finds the same name.
pub(super) fn hidden_path(
    dest: &Path,
    journal_id: &str,
    ending: &str,
) -> Result<PathBuf, PublishError> {
    let parent = dest
        .parent()
        .ok_or_else(|| PublishError::UnsafePath("destination has no parent directory".into()))?;
    let name = dest
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    let hash = short_hash(journal_id);
    let max_ending = 255usize.saturating_sub(HIDDEN_PREFIX.len() + hash.len() + 1);
    let mut ending_cut = ending.len().min(max_ending);
    while !ending.is_char_boundary(ending_cut) {
        ending_cut -= 1;
    }
    let ending = &ending[..ending_cut];
    // "{HIDDEN_PREFIX}{hash}.{kept}.{ending}" (or without kept if ending fills the budget).
    let fixed = HIDDEN_PREFIX.len() + hash.len() + 2 + ending.len();
    let room = 255usize.saturating_sub(fixed);
    let mut cut = name.len().min(KEPT_NAME_MAX).min(room);
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    let filename = if cut == 0 {
        format!("{HIDDEN_PREFIX}{hash}.{ending}")
    } else {
        format!("{HIDDEN_PREFIX}{hash}.{}.{ending}", &name[..cut])
    };
    Ok(parent.join(filename))
}

/// The first 16 hex characters of a SHA-256, for a hidden name.
fn short_hash(text: &str) -> String {
    let mut hash = crate::publish::snapshots::sha256_hex(text.as_bytes());
    hash.truncate(16);
    hash
}

/// Create a hidden working file that must be new. Whatever an earlier
/// attempt left under the name is removed first, by name: a symlink put
/// there is unlinked, never written through.
pub fn create_hidden(path: &Path) -> std::io::Result<std::fs::File> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Permission bits of the file a staged copy stands in for.
pub fn permission_bits(path: &Path) -> Result<u32, PublishError> {
    use std::os::unix::fs::PermissionsExt as _;
    let meta = std::fs::symlink_metadata(path).map_err(PublishError::from)?;
    Ok(meta.permissions().mode() & 0o777)
}

/// True when `dir` holds at least one file in `freed_paths` and every
/// non-directory entry recursively inside `dir` is in `freed_paths` (with
/// no symlinks), so moving this bundle's files empties `dir`.
pub(crate) fn dir_emptied_by_freed(dir: &Path, freed_paths: &HashSet<PathBuf>) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    let mut saw_freed = false;
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                return false;
            };
            if meta.file_type().is_symlink() {
                return false;
            }
            if meta.file_type().is_dir() {
                stack.push(path);
            } else if freed_paths.contains(&path) {
                saw_freed = true;
            } else {
                return false;
            }
        }
    }
    saw_freed
}

/// Cached directory listings and settled folder spellings for one planning
/// batch. Existing on-disk folders always win; brand-new folders settle to
/// the first decided spelling across the batch (and imports), while
/// per-album case-only renames stay in `settled_album` until
/// [`Self::begin_album`] starts the next album.
#[derive(Debug, Default)]
pub struct AncestorDirCache {
    entries: HashMap<PathBuf, Vec<(String, String)>>,
    settled_new: HashMap<PathBuf, String>,
    settled_album: HashMap<PathBuf, String>,
}

impl AncestorDirCache {
    /// Forget the previous album's deliberate case-only rename spellings so
    /// one album's rename never leaks into another.
    pub fn begin_album(&mut self) {
        self.settled_album.clear();
    }

    fn entries_for(&mut self, dir: &Path) -> Option<&[(String, String)]> {
        if !self.entries.contains_key(dir) {
            let read = std::fs::read_dir(dir).ok()?;
            let mut listed = Vec::new();
            for entry in read {
                let entry = entry.ok()?;
                let name = entry.file_name();
                let Some(text) = name.to_str() else {
                    continue;
                };
                let folded = fold_component(text);
                listed.push((text.to_owned(), folded));
            }
            self.entries.insert(dir.to_path_buf(), listed);
        }
        self.entries.get(dir).map(Vec::as_slice)
    }
}

fn is_forbidden_ancestor(name: &str) -> bool {
    let folded = fold_component(name);
    folded == fold_component(RECYCLE_BIN_DIRECTORY_NAME)
        || folded.starts_with(&fold_component(HIDDEN_PREFIX))
}

/// Rewrite existing ancestor directory components of `dest_rel` under
/// `root_dir` to match unambiguous existing case/Unicode-folded directories
/// on disk, and settle brand-new ancestor folders to one spelling across the
/// batch. Never rewrites the leaf filename. On-disk folders always win;
/// brand-new folders record their first spelling in the shared cache, and a
/// deliberate per-album case-only rename (folded folder completely emptied by
/// `freed_paths`) stays scoped to the current album via
/// [`AncestorDirCache::begin_album`]. Fails closed (appends remaining
/// components from that level downward unchanged) on symlinks, non-directory
/// blockers, I/O errors, forbidden directories (`.recycle`,
/// `.droppedneedle-*`), ambiguous twin folders (>1 folded match), or an
/// unreadable listing.
pub fn canonicalize_existing_ancestors(
    root_dir: &Path,
    dest_rel: &str,
    freed_paths: &HashSet<PathBuf>,
    cache: &mut AncestorDirCache,
) -> String {
    let path = Path::new(dest_rel);
    let (Some(parent_rel), Some(leaf)) = (
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty()),
        path.file_name().and_then(|name| name.to_str()),
    ) else {
        return dest_rel.to_owned();
    };
    let mut components = Vec::new();
    for part in parent_rel.components() {
        let Component::Normal(os_name) = part else {
            return dest_rel.to_owned();
        };
        let Some(name) = os_name.to_str() else {
            return dest_rel.to_owned();
        };
        components.push(name);
    }
    if components.is_empty() {
        return dest_rel.to_owned();
    }

    let finish = |mut rewritten: Vec<String>, rest: &[&str], leaf: &str| -> String {
        rewritten.extend(rest.iter().map(|part| (*part).to_owned()));
        rewritten.push(leaf.to_owned());
        rewritten.join("/")
    };

    let mut current = root_dir.to_path_buf();
    let mut rewritten: Vec<String> = Vec::with_capacity(components.len() + 1);
    // Once a folder is brand-new (or inside an album-scoped rename), deeper
    // components have no on-disk parent to check.
    let mut fresh = false;
    // True inside a deliberate per-album case-only rename: spellings stay in
    // `settled_album`, never the shared `settled_new`.
    let mut album_scoped = false;
    for (index, &wanted) in components.iter().enumerate() {
        let key = current.join(fold_component(wanted));
        if let Some(spelling) = cache.settled_album.get(&key).cloned() {
            fresh = true;
            album_scoped = true;
            rewritten.push(spelling.clone());
            current = current.join(spelling);
            continue;
        }
        if !album_scoped && let Some(spelling) = cache.settled_new.get(&key).cloned() {
            fresh = true;
            rewritten.push(spelling.clone());
            current = current.join(spelling);
            continue;
        }
        if fresh {
            let spelling = wanted.to_owned();
            if album_scoped {
                cache.settled_album.insert(key, spelling.clone());
            } else {
                cache.settled_new.insert(key, spelling.clone());
            }
            rewritten.push(spelling.clone());
            current = current.join(spelling);
            continue;
        }

        let exact = current.join(wanted);
        match std::fs::symlink_metadata(&exact) {
            Ok(meta) => {
                if !meta.file_type().is_dir()
                    || meta.file_type().is_symlink()
                    || is_forbidden_ancestor(wanted)
                {
                    return finish(rewritten, &components[index..], leaf);
                }
                let Some(entries) = cache.entries_for(&current) else {
                    return finish(rewritten, &components[index..], leaf);
                };
                if entries.iter().any(|(entry_name, _)| entry_name == wanted) {
                    rewritten.push(wanted.to_owned());
                    current = exact;
                    continue;
                }
            }
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return finish(rewritten, &components[index..], leaf);
            }
            Err(_) => {}
        }

        let Some(entries) = cache.entries_for(&current) else {
            return finish(rewritten, &components[index..], leaf);
        };
        let wanted_folded = fold_component(wanted);
        let mut matches = entries.iter().filter_map(|(other, folded)| {
            (*folded == wanted_folded && other != wanted).then_some(other.as_str())
        });
        let Some(other) = matches.next() else {
            // Brand-new plain folder: settle its spelling for the whole batch.
            fresh = true;
            rewritten.push(wanted.to_owned());
            cache.settled_new.insert(key, wanted.to_owned());
            current = exact;
            continue;
        };
        if matches.next().is_some() {
            return finish(rewritten, &components[index..], leaf);
        }
        let other = other.to_owned();
        let existing = current.join(&other);
        let is_plain_dir = std::fs::symlink_metadata(&existing)
            .is_ok_and(|meta| meta.file_type().is_dir() && !meta.file_type().is_symlink());
        if !is_plain_dir || is_forbidden_ancestor(&other) {
            return finish(rewritten, &components[index..], leaf);
        }
        if !freed_paths.is_empty() && dir_emptied_by_freed(&existing, freed_paths) {
            // Deliberate per-album case-only rename: keep `wanted` and scope
            // this album's settled spellings until the next album.
            fresh = true;
            album_scoped = true;
            rewritten.push(wanted.to_owned());
            cache.settled_album.insert(key, wanted.to_owned());
            current = exact;
            continue;
        }
        rewritten.push(other.clone());
        current = existing;
    }

    finish(rewritten, &[], leaf)
}
