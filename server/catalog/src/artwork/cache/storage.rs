//! Disk storage, atomic key/blob writes, index scanning, orphan cleanup, and
//! size-bounded LRU eviction for [`ArtworkCache`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::local::view::LibraryView;

use super::{
    AUDIODB_KEY_PREFIX, AUDIODB_KEYS_DIR, ArtworkCache, BOUND_EVERY_MS, BlobUse, CREDIT_LINE,
    Digest, ImageCredit, Index, KEY_LOCK_SHARDS, KEYS_DIR, KeyDir, KeyEntry, KeyGenerations, KeyId,
    Limit, Snapshot, UNLINK_BATCH, automatic_bound, parse_hex, sha256, to_hex,
};

impl ArtworkCache {
    /// Delete every image and key record (the admin "clear covers"). Art
    /// is fetched or read again on the next request. Returns how many
    /// images went.
    pub async fn clear(&self) -> u64 {
        self.ensure_index().await;
        lock_generations(&self.generations).bump_all();
        let cleared = {
            let mut guard = self.lock();
            let count = guard.as_ref().map_or(0, |index| index.blobs.len() as u64);
            *guard = Some(Index {
                last_full_clean: Some(Instant::now()),
                ..Index::default()
            });
            count
        };
        let root = self.root.clone();
        let removed = blocking(move || {
            for dir in ["blobs", KEYS_DIR, AUDIODB_KEYS_DIR] {
                let path = root.join(dir);
                if let Err(error) = std::fs::remove_dir_all(&path)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(%error, path = %path.display(), "cover cache clear incomplete");
                }
            }
        })
        .await;
        if removed.is_none() {
            tracing::warn!("cover cache clear task failed");
        }
        cleared
    }

    /// Load the blob index from disk once, by scanning the blob folders.
    pub(crate) async fn ensure_index(&self) {
        if self.lock().is_some() {
            return;
        }
        let blobs_dir = self.root.join("blobs");
        let scanned = blocking(move || scan_blobs(&blobs_dir))
            .await
            .unwrap_or_default();
        {
            let mut guard = self.lock();
            if guard.is_some() {
                return;
            }
            let total = scanned.values().map(|entry| entry.size).sum();
            let clock = scanned.len() as u64;
            *guard = Some(Index {
                blobs: scanned,
                total,
                clock,
                ..Index::default()
            });
        }
        self.work_out_bound().await;
        self.full_clean().await;
    }

    /// One pass over every key record: drop those whose blob is gone, miss
    /// markers past their time, and unreadable records, and rebuild the
    /// index's view of the rest. When every record read cleanly, the images
    /// no record names go too.
    pub(super) async fn full_clean(&self) {
        if self.pass_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let _running = ClearOnDrop(&self.pass_running);
        if let Some(snapshot) = self.pass_snapshot()
            && let Some(walk) = self.walk_keys(snapshot).await
            && walk.clean
        {
            self.remove_orphans(walk.snapshot, walk.named).await;
        }
    }

    /// Every image in the index with its last use, sorted by hash. `None`
    /// while the index is not loaded.
    pub(super) fn pass_snapshot(&self) -> Option<Snapshot> {
        let guard = self.lock();
        let index = guard.as_ref()?;
        let mut snapshot: Snapshot = index
            .blobs
            .iter()
            .map(|(digest, entry)| (*digest, entry.last_used))
            .collect();
        snapshot.sort_unstable();
        Some(snapshot)
    }

    /// Walk both key folders against `snapshot` and merge what they hold
    /// into the index. The pass counts as done only from here: one dropped
    /// mid-walk leaves the next write to run it again, so a first pass's
    /// held images and misses are never left out of the index for an hour.
    /// `None` if the walk's task failed.
    pub(super) async fn walk_keys(&self, snapshot: Snapshot) -> Option<Walk> {
        let known = {
            let mut guard = self.lock();
            if let Some(index) = guard.as_mut() {
                index.forgotten_during_clean.clear();
                KnownKeys {
                    held: index.held.clone(),
                    misses: index.misses.clone(),
                    unreachables: index.unreachables.clone(),
                }
            } else {
                KnownKeys::default()
            }
        };
        let root = self.root.clone();
        let now = self.unix_now();
        let index_arc = Arc::clone(&self.index);
        let key_io = Arc::clone(&self.key_io);
        let walked = blocking(move || {
            let mut pass = KeyPass::default();
            for dir in KeyDir::ALL {
                clean_key_files(
                    &root, dir, &snapshot, &known, &index_arc, &key_io, now, &mut pass,
                );
            }
            (snapshot, pass)
        })
        .await;
        let Some((snapshot, mut pass)) = walked else {
            if let Some(index) = self.lock().as_mut() {
                index.last_full_clean = Some(Instant::now());
                index.forgotten_during_clean.clear();
            }
            return None;
        };
        if let Some(index) = self.lock().as_mut() {
            index.last_full_clean = Some(Instant::now());
            // Merged, never replaced: a write made while the pass ran has
            // already updated the index, an image it stored wins, and any key
            // explicitly forgotten during the walk is never resurrected from
            // the stale disk read.
            let forgotten = std::mem::take(&mut index.forgotten_during_clean);
            index.misses.retain(|_, until| *until > now);
            index.unreachables.retain(|_, until| *until > now);
            for (id, until) in pass.misses {
                if !forgotten.contains(&id) && !index.held.contains_key(&id) {
                    index.misses.entry(id).or_insert(until);
                }
            }
            for (id, until) in pass.unreachables {
                if !forgotten.contains(&id)
                    && !index.held.contains_key(&id)
                    && !index.misses.contains_key(&id)
                {
                    index.unreachables.entry(id).or_insert(until);
                }
            }
            for (id, digest) in &pass.held {
                if !forgotten.contains(id) {
                    index.held.entry(*id).or_insert(*digest);
                }
            }
        }
        let named = std::mem::take(&mut pass.held)
            .into_iter()
            .map(|(_, digest)| digest)
            .collect();
        if pass.removed > 0 {
            tracing::debug!(
                removed = pass.removed,
                "cover cache dropped stale key records"
            );
        }
        let clean = pass.errors == 0;
        if clean {
            self.walk_error_logged.store(false, Ordering::Release);
        } else if !self.walk_error_logged.swap(true, Ordering::AcqRel) {
            tracing::warn!(
                errors = pass.errors,
                error = pass.first_error.as_deref().unwrap_or(""),
                "cover cache could not read every key record; no unnamed image is removed"
            );
        }
        Some(Walk {
            snapshot,
            named,
            clean,
        })
    }

    /// Delete the images of `snapshot` that no key record names, on disk
    /// as the walk read it (`walked`) or in the index, and that nobody used
    /// since the snapshot. They are worked through a batch at a time, the
    /// index lock released between batches: under the lock each is chosen
    /// again, taken out of the index and unlinked, so a write that names it
    /// either comes first and keeps it, or comes after and stores it again.
    /// One window stays open: a second server sharing the cache folder that
    /// writes a record between this pass's walk and its removal can lose
    /// the image it names; that record then reads as a miss and the art is
    /// fetched again.
    pub(super) async fn remove_orphans(&self, snapshot: Snapshot, walked: HashSet<Digest>) {
        let index = Arc::clone(&self.index);
        let root = self.root.clone();
        let removed = blocking(move || {
            let (named, candidates) = {
                let guard = lock_index(&index);
                let Some(index) = guard.as_ref() else {
                    return 0usize;
                };
                let named = named_images(walked, index);
                let chosen: HashSet<Digest> = choose_orphans(&snapshot, &named, index)
                    .into_iter()
                    .collect();
                let candidates: Snapshot = snapshot
                    .into_iter()
                    .filter(|(digest, _)| chosen.contains(digest))
                    .collect();
                (named, candidates)
            };
            let mut removed = 0;
            for batch in candidates.chunks(UNLINK_BATCH) {
                let mut guard = lock_index(&index);
                let Some(index) = guard.as_mut() else {
                    break;
                };
                for digest in choose_orphans(batch, &named, index) {
                    if remove_blob(index, &root, &digest) {
                        removed += 1;
                    }
                }
            }
            removed
        })
        .await
        .unwrap_or(0);
        if removed > 0 {
            tracing::debug!(removed, "cover cache removed images no key names");
        }
    }

    /// Work out an automatic bound again when the last time was an hour
    /// ago or more, then evict down to 90% of the bound.
    pub(super) async fn make_room(&self, keep: Digest) {
        if let Limit::Automatic(auto) = &self.limit {
            let last = auto.worked_out_at.load(Ordering::Acquire);
            if self.clock.now_ms().saturating_sub(last) >= BOUND_EVERY_MS {
                self.work_out_bound().await;
            }
        }
        self.evict(keep, self.limit().bytes).await;
    }

    /// Work out an automatic bound from the album count and the volume's
    /// room. One worker at a time; a read that fails keeps the bound as it
    /// was.
    async fn work_out_bound(&self) {
        let Limit::Automatic(auto) = &self.limit else {
            return;
        };
        if auto.working.swap(true, Ordering::AcqRel) {
            return;
        }
        let _working = ClearOnDrop(&auto.working);
        auto.worked_out_at
            .store(self.clock.now_ms(), Ordering::Release);
        let albums = auto
            .albums
            .stats(&LibraryView::everything())
            .await
            .map(|stats| stats.total_albums);
        let volume = auto.volume.clone();
        let free = blocking(move || {
            droppedneedle_library::adapters::free_bytes_for(&volume)
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_else(|| Err("free space task failed".to_owned()));
        let cached = self.lock().as_ref().map_or(0, |index| index.total);
        match (albums, free) {
            (Ok(albums), Ok(free)) => {
                let bytes = automatic_bound(albums, free, cached);
                auto.bytes.store(bytes, Ordering::Release);
                auto.failure_logged.store(false, Ordering::Release);
                tracing::debug!(bytes, albums, free, "cover cache bound worked out");
            }
            (albums, free) => {
                if !auto.failure_logged.swap(true, Ordering::AcqRel) {
                    let albums = albums.err().map(|error| error.to_string());
                    let free = free.err();
                    tracing::warn!(
                        albums = albums.as_deref().unwrap_or(""),
                        free = free.as_deref().unwrap_or(""),
                        bytes = auto.bytes.load(Ordering::Acquire),
                        "cover cache bound not worked out; keeping the last one"
                    );
                }
            }
        }
    }

    /// When the cache is over `bound`, delete least recently used blobs
    /// until it fills 90% of it, never the one just written or one a write
    /// is storing or naming. The order is taken once; the blobs then go a
    /// batch at a time, the index lock released between batches, each
    /// checked again (still unused since the order was taken), taken out
    /// of the index and unlinked under the lock. The key records that
    /// pointed at them go after.
    async fn evict(&self, keep: Digest, bound: u64) {
        let index = Arc::clone(&self.index);
        let root = self.root.clone();
        let Some(victims) = blocking(move || {
            let mut order: Vec<(u64, Digest)> = {
                let guard = lock_index(&index);
                let Some(index) = guard.as_ref() else {
                    return Vec::new();
                };
                if index.total <= bound {
                    return Vec::new();
                }
                index
                    .blobs
                    .iter()
                    .filter(|(digest, _)| **digest != keep)
                    .map(|(digest, entry)| (entry.last_used, *digest))
                    .collect()
            };
            order.sort_unstable();
            let target = bound - bound / 10;
            let mut gone = HashSet::new();
            'batches: for batch in order.chunks(UNLINK_BATCH) {
                let mut guard = lock_index(&index);
                let Some(index) = guard.as_mut() else {
                    break;
                };
                for (used, digest) in batch {
                    if index.total <= target {
                        break 'batches;
                    }
                    let unused = index
                        .blobs
                        .get(digest)
                        .is_some_and(|entry| entry.last_used == *used);
                    if unused
                        && !index.writing.contains_key(digest)
                        && remove_blob(index, &root, digest)
                    {
                        gone.insert(*digest);
                    }
                }
            }
            let mut guard = lock_index(&index);
            let Some(index) = guard.as_mut() else {
                return Vec::new();
            };
            let mut keys = Vec::new();
            index.held.retain(|id, digest| {
                let evicted = gone.contains(digest);
                if evicted {
                    keys.push((*id, *digest));
                }
                !evicted
            });
            tracing::debug!(count = gone.len(), "cover cache evicted old images");
            keys
        })
        .await
        else {
            return;
        };
        if victims.is_empty() {
            return;
        }
        let root = self.root.clone();
        let key_io = Arc::clone(&self.key_io);
        let done = blocking(move || {
            // Only records still pointing at their evicted blob go; a key
            // may have moved on to newer art since.
            for (id, digest) in victims {
                let _io = lock_key_io(&key_io, &id);
                let path = key_file(&root, &id);
                let points_here = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| parse_key(&text))
                    .is_some_and(|entry| {
                        matches!(entry, KeyEntry::Hit { hash, .. } if parse_hex(&hash) == Some(digest))
                    });
                if points_here
                    && let Err(error) = std::fs::remove_file(&path)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::debug!(%error, path = %path.display(), "cover cache key record kept");
                }
            }
        })
        .await;
        if done.is_none() {
            tracing::warn!("cover cache key cleanup task failed");
        }
    }

    pub(super) fn key_path(&self, key: &str) -> PathBuf {
        key_file(&self.root, &key_id(key))
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Option<Index>> {
        lock_index(&self.index)
    }
}

/// Take `digest` out of `index` and unlink its file, under the caller's
/// hold of the index lock. A file that would not go is put back in the
/// index. True when the image is gone.
pub(super) fn remove_blob(index: &mut Index, root: &Path, digest: &Digest) -> bool {
    let Some(entry) = index.blobs.remove(digest) else {
        return false;
    };
    index.total = index.total.saturating_sub(entry.size);
    let path = blob_path(root, digest);
    match std::fs::remove_file(&path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "cover cache image not removed");
            index.blobs.insert(*digest, entry);
            index.total += entry.size;
            false
        }
    }
}

/// Clears its flag when dropped, so a caller that stops waiting midway (a
/// cancelled request) never leaves the flag set.
struct ClearOnDrop<'a>(&'a AtomicBool);

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) fn lock_index(index: &Mutex<Option<Index>>) -> MutexGuard<'_, Option<Index>> {
    index
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn lock_generations(
    generations: &Mutex<KeyGenerations>,
) -> MutexGuard<'_, KeyGenerations> {
    generations
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn lock_key_io<'a>(
    shards: &'a [Mutex<()>; KEY_LOCK_SHARDS],
    id: &KeyId,
) -> MutexGuard<'a, ()> {
    let shard = (id.name[0] as usize) & (KEY_LOCK_SHARDS - 1);
    shards[shard]
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Every image a key record names: the ones the pass's walk read on disk
/// (`walked`) and the ones the index holds. Both count, so an index entry
/// a later write left behind never hides what the disk says.
pub(super) fn named_images(mut walked: HashSet<Digest>, index: &Index) -> HashSet<Digest> {
    walked.extend(index.held.values().copied());
    walked
}

/// The images of `snapshot` that `index` still holds with the same last
/// use, that are not in `named` and that no write is storing or naming.
pub(super) fn choose_orphans(
    snapshot: &[(Digest, u64)],
    named: &HashSet<Digest>,
    index: &Index,
) -> Vec<Digest> {
    snapshot
        .iter()
        .filter(|(digest, used)| {
            !named.contains(digest)
                && !index.writing.contains_key(digest)
                && index
                    .blobs
                    .get(digest)
                    .is_some_and(|entry| entry.last_used == *used)
        })
        .map(|(digest, _)| *digest)
        .collect()
}

/// The record a lookup key is stored under.
pub(super) fn key_id(key: &str) -> KeyId {
    let dir = if key.starts_with(AUDIODB_KEY_PREFIX) {
        KeyDir::AudioDb
    } else {
        KeyDir::Art
    };
    KeyId {
        dir,
        name: sha256(key.as_bytes()),
    }
}

pub(super) fn key_file(root: &Path, id: &KeyId) -> PathBuf {
    let name = to_hex(&id.name);
    let shard = name.get(..2).unwrap_or("00").to_owned();
    root.join(id.dir.name()).join(shard).join(name)
}

pub(super) fn blob_path(root: &Path, digest: &Digest) -> PathBuf {
    let hash = to_hex(digest);
    let shard = hash.get(..2).unwrap_or("00").to_owned();
    root.join("blobs").join(shard).join(hash)
}

/// Run blocking file or image work off the async workers. `None` if the
/// task panicked, which is logged.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::error!(%error, "cover blocking task failed");
            None
        }
    }
}

pub(super) fn parse_key(text: &str) -> Option<KeyEntry> {
    let mut lines = text.lines();
    match lines.next()? {
        "hit" => {
            let hash = lines.next()?.to_owned();
            let content_type = lines.next()?.to_owned();
            is_hash(&hash).then_some(KeyEntry::Hit { hash, content_type })
        }
        "miss" => Some(KeyEntry::Miss {
            until: lines.next()?.parse().ok()?,
        }),
        "unreachable" => Some(KeyEntry::Unreachable {
            until: lines.next()?.parse().ok()?,
        }),
        _ => None,
    }
}

/// A key record pointing at a blob, with the image's credit on a line of its
/// own when it has one.
pub(super) fn hit_record(hash: &str, content_type: &str, credit: Option<&ImageCredit>) -> String {
    let mut record = format!("hit\n{hash}\n{content_type}\n");
    match credit.map(serde_json::to_string) {
        Some(Ok(json)) => {
            record.push_str(CREDIT_LINE);
            record.push_str(&json);
            record.push('\n');
        }
        Some(Err(error)) => tracing::warn!(%error, "image credit not stored"),
        None => {}
    }
    record
}

/// The credit line of a key record. A record without one, or with one that
/// does not read, has no credit.
pub(super) fn parse_credit(text: &str) -> Option<ImageCredit> {
    let json = text
        .lines()
        .skip(3)
        .find_map(|line| line.strip_prefix(CREDIT_LINE))?;
    serde_json::from_str(json).ok()
}

pub(super) fn is_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_with(path, |temp| std::fs::write(temp, bytes))
}

pub(super) fn write_atomic_with(
    path: &Path,
    write_temp: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let Some(dir) = path.parent() else {
        return Err(std::io::Error::other("cache path has no parent"));
    };
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Unique per write, so two writers of the same blob never share a
    // temporary file.
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    write_temp(&temp).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })?;
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// Snapshot of known in-memory key records cloned before a key-walk pass so
/// unchanged keys skip `fs::read` completely.
#[derive(Default)]
pub(super) struct KnownKeys {
    held: HashMap<KeyId, Digest>,
    misses: HashMap<KeyId, u64>,
    unreachables: HashMap<KeyId, u64>,
}

/// What a full pass's walk of the key records leaves for its removal step.
pub(super) struct Walk {
    /// The images the pass started from.
    pub(super) snapshot: Snapshot,
    /// The images the records it read name.
    pub(super) named: HashSet<Digest>,
    /// Whether every folder and record read cleanly.
    pub(super) clean: bool,
}

/// What one pass over the key records found.
#[derive(Default)]
pub(super) struct KeyPass {
    /// Records deleted.
    removed: usize,
    /// Every record kept that points at a blob, with the blob.
    held: Vec<(KeyId, Digest)>,
    /// Every "no art" marker kept, with its expiry.
    misses: Vec<(KeyId, u64)>,
    /// Every "unreachable" marker kept, with its expiry.
    unreachables: Vec<(KeyId, u64)>,
    /// Folders and records that could not be read. The top folder not
    /// existing is not one.
    errors: usize,
    /// The first of them, for the log.
    first_error: Option<String>,
}

impl KeyPass {
    fn failed(&mut self, path: &Path, error: &std::io::Error) {
        self.errors += 1;
        if self.first_error.is_none() {
            self.first_error = Some(format!("{}: {error}", path.display()));
        }
    }
}

/// Delete the key records in `dir` that point at a blob neither in
/// `snapshot` (sorted by hash) nor on disk, expired markers, and records
/// that do not parse, and list what is kept in `pass`. Already-indexed keys
/// skip `fs::read` completely; expired known markers re-check under
/// `key_io -> index` before unlinking.
#[allow(clippy::too_many_arguments)]
pub(super) fn clean_key_files(
    root: &Path,
    dir: KeyDir,
    snapshot: &[(Digest, u64)],
    known: &KnownKeys,
    index_arc: &Mutex<Option<Index>>,
    key_io: &[Mutex<()>; KEY_LOCK_SHARDS],
    now: u64,
    pass: &mut KeyPass,
) {
    let top = root.join(dir.name());
    let shards = match std::fs::read_dir(&top) {
        Ok(shards) => shards,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            pass.failed(&top, &error);
            return;
        }
    };
    for shard in shards {
        let shard = match shard {
            Ok(shard) => match shard.file_type() {
                Ok(kind) if kind.is_dir() => shard.path(),
                // Not one of ours, such as a file a share's client leaves.
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    pass.failed(&shard.path(), &error);
                    continue;
                }
            },
            Err(error) => {
                pass.failed(&top, &error);
                continue;
            }
        };
        let files = match std::fs::read_dir(&shard) {
            Ok(files) => files,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                pass.failed(&shard, &error);
                continue;
            }
        };
        for file in files {
            let file = match file {
                Ok(file) => file,
                Err(error) => {
                    pass.failed(&shard, &error);
                    continue;
                }
            };
            let name = file.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let Some(key_hash) = parse_hex(&name) else {
                continue;
            };
            let id = KeyId {
                dir,
                name: key_hash,
            };
            let path = file.path();
            if let Some(&digest) = known.held.get(&id)
                && snapshot
                    .binary_search_by(|(held, _)| held.cmp(&digest))
                    .is_ok()
            {
                pass.held.push((id, digest));
                continue;
            }
            if let Some(&until) = known.misses.get(&id) {
                if until > now {
                    pass.misses.push((id, until));
                } else {
                    expire_known_marker(id, &path, index_arc, key_io, now, pass);
                }
                continue;
            }
            if let Some(&until) = known.unreachables.get(&id) {
                if until > now {
                    pass.unreachables.push((id, until));
                } else {
                    expire_known_marker(id, &path, index_arc, key_io, now, pass);
                }
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    pass.failed(&path, &error);
                    continue;
                }
            };
            let entry = std::str::from_utf8(&bytes).ok().and_then(parse_key);
            let stale = match entry {
                Some(KeyEntry::Hit { hash, .. }) => match parse_hex(&hash) {
                    Some(digest)
                        if snapshot
                            .binary_search_by(|(held, _)| held.cmp(&digest))
                            .is_ok()
                            || blob_path(root, &digest).is_file() =>
                    {
                        pass.held.push((id, digest));
                        false
                    }
                    _ => true,
                },
                Some(KeyEntry::Miss { until }) => {
                    if until > now {
                        pass.misses.push((id, until));
                    }
                    until <= now
                }
                Some(KeyEntry::Unreachable { until }) => {
                    if until > now {
                        pass.unreachables.push((id, until));
                    }
                    until <= now
                }
                None => true,
            };
            if stale && std::fs::remove_file(&path).is_ok() {
                pass.removed += 1;
            }
        }
    }
}

/// Re-verify under `key_io -> index` that an expired in-memory marker was not
/// replaced with a hit or refreshed while the walk ran, then remove it from
/// the index and unlink its file without reading it.
pub(super) fn expire_known_marker(
    id: KeyId,
    path: &Path,
    index_arc: &Mutex<Option<Index>>,
    key_io: &[Mutex<()>; KEY_LOCK_SHARDS],
    now: u64,
    pass: &mut KeyPass,
) {
    let _io = lock_key_io(key_io, &id);
    {
        let mut guard = lock_index(index_arc);
        if let Some(index) = guard.as_mut() {
            if let Some(&digest) = index.held.get(&id) {
                pass.held.push((id, digest));
                return;
            }
            if let Some(&until) = index.misses.get(&id)
                && until > now
            {
                pass.misses.push((id, until));
                return;
            }
            if let Some(&until) = index.unreachables.get(&id)
                && until > now
            {
                pass.unreachables.push((id, until));
                return;
            }
            index.misses.remove(&id);
            index.unreachables.remove(&id);
        }
    }
    if std::fs::remove_file(path).is_ok() {
        pass.removed += 1;
    }
}

/// Every blob on disk with its size; older files count as less recently
/// used, so a restart keeps a sensible eviction order.
pub(super) fn scan_blobs(dir: &Path) -> HashMap<Digest, BlobUse> {
    let mut found: Vec<(SystemTime, Digest, u64)> = Vec::new();
    let Ok(shards) = std::fs::read_dir(dir) else {
        return HashMap::new();
    };
    for shard in shards.flatten() {
        let Ok(files) = std::fs::read_dir(shard.path()) else {
            continue;
        };
        for file in files.flatten() {
            let Some(digest) = parse_hex(&file.file_name().to_string_lossy()) else {
                continue;
            };
            if let Ok(meta) = file.metadata() {
                let modified = meta.modified().unwrap_or(UNIX_EPOCH);
                found.push((modified, digest, meta.len()));
            }
        }
    }
    found.sort();
    found
        .into_iter()
        .enumerate()
        .map(|(order, (_, digest, size))| {
            (
                digest,
                BlobUse {
                    size,
                    last_used: order as u64,
                },
            )
        })
        .collect()
}
